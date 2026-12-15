-- All authenticated readers now share the library, including formerly
-- private files. Personal reading sessions and share grants remain intact.
DROP TRIGGER book_files_plugin_public_insert;
DROP TRIGGER book_files_plugin_public_update;
DROP INDEX idx_book_files_owner;
ALTER TABLE book_files DROP COLUMN visibility;
ALTER TABLE book_files DROP COLUMN owner_id;
ALTER TABLE books DROP COLUMN created_by;
ALTER TABLE series DROP COLUMN created_by;
