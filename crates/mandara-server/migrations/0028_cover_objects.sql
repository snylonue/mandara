-- The server imports these pending covers into the filesystem object store
-- before serving requests. Keeping them until then makes upgrades resumable.
CREATE TABLE legacy_book_covers (
    book_id TEXT PRIMARY KEY NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    bytes BLOB NOT NULL
);

INSERT INTO legacy_book_covers (book_id, bytes)
SELECT id, cover FROM books WHERE cover IS NOT NULL;

ALTER TABLE books DROP COLUMN cover;
ALTER TABLE books ADD COLUMN cover_sha256 TEXT;
