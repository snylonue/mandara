-- SQLx runs this whole migration in one transaction with foreign keys enabled.
-- Report all bad references before replacing anything. A missing Wasm file is
-- not a missing registration, and local is never a metadata source.
CREATE TEMP TABLE source_errors (message TEXT NOT NULL);
CREATE TEMP TRIGGER reject_source_errors BEFORE INSERT ON source_errors
BEGIN
    SELECT RAISE(ABORT, 'Invalid source references: ' || NEW.message);
END;
INSERT INTO source_errors
SELECT group_concat(child || ' -> ' || source, ', ') FROM (
    SELECT 'book_files:' || id AS child, source FROM book_files WHERE source <> 'local'
    UNION ALL SELECT 'books:' || id, meta_source FROM books WHERE meta_source IS NOT NULL
    UNION ALL SELECT 'series:' || id, meta_source FROM series WHERE meta_source IS NOT NULL
    UNION ALL SELECT DISTINCT 'plugin_state:' || instance_id, instance_id FROM plugin_state
    UNION ALL SELECT 'plugin_instances:local', id FROM plugin_instances WHERE id = 'local'
) WHERE source = 'local' OR source NOT IN (SELECT id FROM plugin_instances)
HAVING count(*) > 0;
DROP TABLE source_errors;

CREATE TABLE sources (
    id         TEXT PRIMARY KEY NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN ('local', 'plugin')),
    name       TEXT NOT NULL DEFAULT '',
    wasm_file  TEXT,
    config     TEXT NOT NULL DEFAULT '{}',
    enabled    INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    CHECK ((kind = 'local' AND id = 'local' AND wasm_file IS NULL
            AND name = '' AND config = '{}' AND enabled = 1)
        OR (kind = 'plugin' AND id <> 'local' AND wasm_file IS NOT NULL))
);
INSERT INTO sources (id, kind) VALUES ('local', 'local');
INSERT INTO sources (id, kind, name, wasm_file, config, enabled, created_at)
SELECT id, 'plugin', name, wasm_file, config, enabled, created_at FROM plugin_instances;

CREATE TRIGGER sources_keep_local BEFORE DELETE ON sources WHEN OLD.kind = 'local'
BEGIN SELECT RAISE(ABORT, 'cannot delete the local source'); END;
-- REPLACE can bypass the delete trigger when recursive triggers are off.
CREATE TRIGGER sources_no_replace_local BEFORE INSERT ON sources WHEN NEW.id = 'local'
BEGIN SELECT RAISE(ABORT, 'cannot replace the local source'); END;
CREATE TRIGGER sources_keep_identity BEFORE UPDATE ON sources
WHEN OLD.kind = 'local' OR NEW.id <> OLD.id OR NEW.kind <> OLD.kind
BEGIN SELECT RAISE(ABORT, 'source identity is immutable'); END;

-- Snapshot the entire affected graph. Empty the unchanged child tables in
-- leaf-first order so dropping parents cannot cascade through their data.
CREATE TEMP TABLE old_series AS SELECT * FROM series;
CREATE TEMP TABLE old_books AS SELECT * FROM books;
CREATE TEMP TABLE old_files AS SELECT * FROM book_files;
CREATE TEMP TABLE old_state AS SELECT * FROM plugin_state;
CREATE TEMP TABLE old_covers AS SELECT * FROM legacy_book_covers;
CREATE TEMP TABLE old_chapters AS SELECT * FROM chapters;
CREATE TEMP TABLE old_sessions AS SELECT * FROM sessions;
CREATE TEMP TABLE old_shares AS SELECT * FROM shares;
CREATE TEMP TABLE old_members AS SELECT * FROM share_files;

DROP TRIGGER share_default_file;
DELETE FROM share_files;
DELETE FROM shares;
DELETE FROM sessions;
DELETE FROM chapters;
DELETE FROM legacy_book_covers;
DROP TABLE book_files;
DROP TABLE books;
DROP TABLE series;
DROP TABLE plugin_state;

-- Keep the column order of 0029 for the copies and row comparisons below.
CREATE TABLE series (
    id TEXT PRIMARY KEY NOT NULL,
    title TEXT NOT NULL,
    authors TEXT NOT NULL DEFAULT '[]',
    description TEXT,
    cover_url TEXT,
    created_by TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    ext TEXT NOT NULL DEFAULT '{}',
    meta_source TEXT REFERENCES sources(id) ON DELETE RESTRICT CHECK (meta_source <> 'local'),
    meta_external_id TEXT
);
CREATE UNIQUE INDEX idx_series_provenance ON series(meta_source, meta_external_id);

CREATE TABLE books (
    id TEXT PRIMARY KEY NOT NULL,
    title TEXT NOT NULL,
    authors TEXT NOT NULL DEFAULT '[]',
    description TEXT,
    cover_url TEXT,
    created_by TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    cover_mime TEXT,
    series_id TEXT REFERENCES series(id) ON DELETE SET NULL,
    volume_no INTEGER NOT NULL DEFAULT 0,
    ext TEXT NOT NULL DEFAULT '{}',
    meta_source TEXT REFERENCES sources(id) ON DELETE RESTRICT CHECK (meta_source <> 'local'),
    meta_external_id TEXT,
    cover_sha256 TEXT
);
CREATE INDEX idx_books_series ON books(series_id);
CREATE INDEX idx_books_title ON books(title);
CREATE INDEX idx_books_meta_source ON books(meta_source, meta_external_id);

CREATE TABLE book_files (
    id TEXT PRIMARY KEY NOT NULL,
    book_id TEXT NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    source TEXT NOT NULL REFERENCES sources(id) ON DELETE RESTRICT,
    external_id TEXT NOT NULL,
    format TEXT NOT NULL DEFAULT 'epub',
    label TEXT NOT NULL DEFAULT '',
    visibility TEXT NOT NULL DEFAULT 'private' CHECK (visibility IN ('private', 'public')),
    owner_id TEXT REFERENCES users(id) ON DELETE SET NULL,
    chapter_count INTEGER NOT NULL DEFAULT 0,
    toc TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    orig_ext TEXT,
    orig_sha256 TEXT,
    orig_size INTEGER,
    content_mode TEXT NOT NULL DEFAULT 'chapters' CHECK (content_mode IN ('chapters', 'file'))
);
CREATE INDEX idx_book_files_book ON book_files(book_id);
CREATE INDEX idx_book_files_owner ON book_files(owner_id);
CREATE INDEX idx_book_files_source_ext ON book_files(book_id, source, external_id);
CREATE INDEX idx_book_files_source ON book_files(source);

CREATE TRIGGER book_files_original_insert BEFORE INSERT ON book_files
WHEN ((NEW.orig_ext IS NULL) + (NEW.orig_sha256 IS NULL) + (NEW.orig_size IS NULL)) NOT IN (0, 3)
BEGIN SELECT RAISE(ABORT, 'original metadata must be all NULL or all non-NULL'); END;
CREATE TRIGGER book_files_original_update BEFORE UPDATE OF orig_ext, orig_sha256, orig_size ON book_files
WHEN ((NEW.orig_ext IS NULL) + (NEW.orig_sha256 IS NULL) + (NEW.orig_size IS NULL)) NOT IN (0, 3)
BEGIN SELECT RAISE(ABORT, 'original metadata must be all NULL or all non-NULL'); END;
CREATE TRIGGER book_files_plugin_public_insert BEFORE INSERT ON book_files
WHEN NEW.source <> 'local' AND NEW.visibility <> 'public'
BEGIN SELECT RAISE(ABORT, 'plugin content must be public'); END;
CREATE TRIGGER book_files_plugin_public_update BEFORE UPDATE OF source, visibility ON book_files
WHEN NEW.source <> 'local' AND NEW.visibility <> 'public'
BEGIN SELECT RAISE(ABORT, 'plugin content must be public'); END;

CREATE TABLE plugin_state (
    instance_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE CHECK (instance_id <> 'local'),
    key TEXT NOT NULL,
    value BLOB NOT NULL CHECK (length(value) <= 262144),
    PRIMARY KEY (instance_id, key)
);

INSERT INTO plugin_state SELECT * FROM old_state;
INSERT INTO series SELECT * FROM old_series;
INSERT INTO books SELECT * FROM old_books;
INSERT INTO book_files SELECT * FROM old_files;
INSERT INTO legacy_book_covers SELECT * FROM old_covers;
INSERT INTO chapters SELECT * FROM old_chapters;
INSERT INTO sessions SELECT * FROM old_sessions;
INSERT INTO shares SELECT * FROM old_shares;
INSERT INTO share_files SELECT * FROM old_members;
CREATE TRIGGER share_default_file AFTER INSERT ON shares BEGIN
    INSERT INTO share_files (token, file_id) VALUES (NEW.token, NEW.file_id);
END;

-- Equal counts plus inclusion of every original row (including its primary
-- key) detect silent cascades as well as changed values. Compare large bodies
-- by indexed lookup instead of sorting a second copy of the chapter cache.
CREATE TEMP TABLE migration_checks (ok INTEGER NOT NULL CHECK (ok = 1));
INSERT INTO migration_checks VALUES
    ((SELECT count(*) FROM sources) = 1 + (SELECT count(*) FROM plugin_instances)
     AND NOT EXISTS (SELECT * FROM plugin_instances EXCEPT
        SELECT id, wasm_file, config, enabled, created_at, name FROM sources WHERE kind = 'plugin')),
    ((SELECT count(*) FROM old_state) = (SELECT count(*) FROM plugin_state)
     AND NOT EXISTS (SELECT * FROM old_state EXCEPT SELECT * FROM plugin_state)),
    ((SELECT count(*) FROM old_series) = (SELECT count(*) FROM series)
     AND NOT EXISTS (SELECT * FROM old_series EXCEPT SELECT * FROM series)),
    ((SELECT count(*) FROM old_books) = (SELECT count(*) FROM books)
     AND NOT EXISTS (SELECT * FROM old_books EXCEPT SELECT * FROM books)),
    ((SELECT count(*) FROM old_files) = (SELECT count(*) FROM book_files)
     AND NOT EXISTS (SELECT * FROM old_files EXCEPT SELECT * FROM book_files)),
    ((SELECT count(*) FROM old_covers) = (SELECT count(*) FROM legacy_book_covers)
     AND NOT EXISTS (SELECT * FROM old_covers EXCEPT SELECT * FROM legacy_book_covers)),
    ((SELECT count(*) FROM old_chapters) = (SELECT count(*) FROM chapters)
     AND NOT EXISTS (SELECT 1 FROM old_chapters o LEFT JOIN chapters c USING (file_id, idx)
                     WHERE c.file_id IS NULL OR c.title IS NOT o.title
                        OR c.content IS NOT o.content OR c.linear IS NOT o.linear)),
    ((SELECT count(*) FROM old_sessions) = (SELECT count(*) FROM sessions)
     AND NOT EXISTS (SELECT * FROM old_sessions EXCEPT SELECT * FROM sessions)),
    ((SELECT count(*) FROM old_shares) = (SELECT count(*) FROM shares)
     AND NOT EXISTS (SELECT * FROM old_shares EXCEPT SELECT * FROM shares)),
    ((SELECT count(*) FROM old_members) = (SELECT count(*) FROM share_files)
     AND NOT EXISTS (SELECT * FROM old_members EXCEPT SELECT * FROM share_files));
DROP TABLE plugin_instances;
INSERT INTO migration_checks SELECT NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check);
DROP TABLE migration_checks;
DROP TABLE old_members;
DROP TABLE old_shares;
DROP TABLE old_sessions;
DROP TABLE old_chapters;
DROP TABLE old_covers;
DROP TABLE old_state;
DROP TABLE old_files;
DROP TABLE old_books;
DROP TABLE old_series;
