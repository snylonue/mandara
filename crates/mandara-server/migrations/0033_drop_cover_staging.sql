-- Never drop the only copy of a cover if a previous import was interrupted.
CREATE TEMP TABLE cover_import_guard (
    pending INTEGER CONSTRAINT finish_cover_import_before_upgrade CHECK (pending = 0)
);
INSERT INTO cover_import_guard SELECT EXISTS (SELECT 1 FROM legacy_book_covers);
DROP TABLE cover_import_guard;
DROP TABLE legacy_book_covers;
