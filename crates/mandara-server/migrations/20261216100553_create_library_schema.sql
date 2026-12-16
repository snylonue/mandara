-- Library schema. Keep the column order stable for existing databases.
CREATE TABLE users (
    id TEXT PRIMARY KEY NOT NULL,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'user' CHECK (role IN ('admin', 'user')),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

-- The permanent local source and independently configured plugin instances.
CREATE TABLE sources (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('local', 'plugin')),
    name TEXT NOT NULL DEFAULT '',
    wasm_file TEXT,
    config TEXT NOT NULL DEFAULT '{}',
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    CHECK ((kind = 'local' AND id = 'local' AND wasm_file IS NULL
            AND name = '' AND config = '{}' AND enabled = 1)
        OR (kind = 'plugin' AND id <> 'local' AND wasm_file IS NOT NULL))
);

INSERT INTO sources (id, kind) VALUES ('local', 'local');

CREATE TRIGGER sources_keep_local BEFORE DELETE ON sources WHEN OLD.kind = 'local'
BEGIN SELECT RAISE(ABORT, 'cannot delete the local source'); END;
CREATE TRIGGER sources_no_replace_local BEFORE INSERT ON sources WHEN NEW.id = 'local'
BEGIN SELECT RAISE(ABORT, 'cannot replace the local source'); END;
CREATE TRIGGER sources_keep_identity BEFORE UPDATE ON sources
WHEN OLD.kind = 'local' OR NEW.id <> OLD.id OR NEW.kind <> OLD.kind
BEGIN SELECT RAISE(ABORT, 'source identity is immutable'); END;

CREATE TABLE plugin_state (
    instance_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE CHECK (instance_id <> 'local'),
    key TEXT NOT NULL,
    value BLOB NOT NULL,
    PRIMARY KEY (instance_id, key)
);

-- Shared metadata and independently addressable editions.
CREATE TABLE series (
    id TEXT PRIMARY KEY NOT NULL,
    title TEXT NOT NULL,
    authors TEXT NOT NULL DEFAULT '[]',
    description TEXT,
    cover_url TEXT,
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
    chapter_count INTEGER NOT NULL DEFAULT 0,
    toc TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    orig_ext TEXT,
    orig_sha256 TEXT,
    orig_size INTEGER,
    content_mode TEXT NOT NULL DEFAULT 'chapters' CHECK (content_mode IN ('chapters', 'file'))
);
CREATE INDEX idx_book_files_book ON book_files(book_id);
CREATE INDEX idx_book_files_source_ext ON book_files(book_id, source, external_id);
CREATE INDEX idx_book_files_source ON book_files(source);

CREATE TRIGGER book_files_original_insert BEFORE INSERT ON book_files
WHEN ((NEW.orig_ext IS NULL) + (NEW.orig_sha256 IS NULL) + (NEW.orig_size IS NULL)) NOT IN (0, 3)
BEGIN SELECT RAISE(ABORT, 'original metadata must be all NULL or all non-NULL'); END;
CREATE TRIGGER book_files_original_update BEFORE UPDATE OF orig_ext, orig_sha256, orig_size ON book_files
WHEN ((NEW.orig_ext IS NULL) + (NEW.orig_sha256 IS NULL) + (NEW.orig_size IS NULL)) NOT IN (0, 3)
BEGIN SELECT RAISE(ABORT, 'original metadata must be all NULL or all non-NULL'); END;

-- NULL content means not cached. An empty string is a cached, empty chapter.
CREATE TABLE chapters (
    file_id TEXT NOT NULL REFERENCES book_files(id) ON DELETE CASCADE,
    idx INTEGER NOT NULL,
    title TEXT NOT NULL,
    content TEXT,
    linear INTEGER NOT NULL DEFAULT 1 CHECK (linear IN (0, 1)),
    PRIMARY KEY (file_id, idx)
);

CREATE TABLE images (
    id TEXT PRIMARY KEY NOT NULL, -- sha256 of the bytes (hex)
    mime TEXT NOT NULL,
    size INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    width INTEGER,
    height INTEGER
);

-- User-wide reading contexts and their per-file positions.
CREATE TABLE reading_sessions (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    label TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    UNIQUE (user_id, label)
);

CREATE TRIGGER users_initial_session AFTER INSERT ON users BEGIN
    INSERT INTO reading_sessions (id, user_id, label, created_at)
    VALUES (lower(hex(randomblob(16))), NEW.id, 'default', NEW.created_at);
END;

CREATE TABLE sessions (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    file_id TEXT NOT NULL REFERENCES book_files(id) ON DELETE CASCADE,
    label TEXT NOT NULL DEFAULT 'default',
    chapter_idx INTEGER NOT NULL DEFAULT 0,
    offset INTEGER NOT NULL DEFAULT 0,
    fraction REAL NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    reading_session_id TEXT REFERENCES reading_sessions(id) ON DELETE CASCADE,
    position_kind TEXT NOT NULL DEFAULT 'fraction' CHECK (position_kind IN ('fraction', 'offset')),
    UNIQUE (user_id, file_id, label)
);
CREATE INDEX idx_sessions_user_file ON sessions(user_id, file_id);
CREATE INDEX idx_sessions_updated ON sessions(updated_at);
CREATE UNIQUE INDEX idx_sessions_context_file ON sessions(reading_session_id, file_id);

CREATE TRIGGER sessions_require_context BEFORE INSERT ON sessions
WHEN NEW.reading_session_id IS NULL OR NOT EXISTS (
    SELECT 1 FROM reading_sessions WHERE id = NEW.reading_session_id AND user_id = NEW.user_id AND label = NEW.label
) BEGIN SELECT RAISE(ABORT, 'invalid reading context'); END;
CREATE TRIGGER sessions_preserve_context BEFORE UPDATE OF reading_session_id, user_id, label ON sessions
WHEN NEW.reading_session_id IS NULL OR NOT EXISTS (
    SELECT 1 FROM reading_sessions WHERE id = NEW.reading_session_id AND user_id = NEW.user_id AND label = NEW.label
) BEGIN SELECT RAISE(ABORT, 'invalid reading context'); END;

-- A share always includes its default edition and may include additional ones.
CREATE TABLE shares (
    token TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('book', 'session')),
    file_id TEXT NOT NULL REFERENCES book_files(id) ON DELETE CASCADE,
    session_id TEXT REFERENCES sessions(id) ON DELETE CASCADE,
    created_by TEXT REFERENCES users(id) ON DELETE SET NULL,
    expires_at TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX idx_shares_file ON shares(file_id);
CREATE INDEX idx_shares_created_by ON shares(created_by);

CREATE TABLE share_files (
    token TEXT NOT NULL REFERENCES shares(token) ON DELETE CASCADE,
    file_id TEXT NOT NULL REFERENCES book_files(id) ON DELETE CASCADE,
    PRIMARY KEY (token, file_id)
);
CREATE INDEX share_files_file_id ON share_files(file_id);

CREATE TRIGGER share_default_file AFTER INSERT ON shares BEGIN
    INSERT INTO share_files (token, file_id) VALUES (NEW.token, NEW.file_id);
END;
