"""One-time offline switch from Mandara 0032 or 0033 to the SQLx baseline."""

import argparse
import hashlib
import sqlite3
from contextlib import closing
from pathlib import Path

BASELINE = Path(__file__).resolve().parents[1] / "crates/mandara-server/migrations/0034_baseline.sql"
# SHA-256 of the concatenated SQLx checksums in ascending version order.
HISTORY = {
    32: "3b01aa9c56a3e7c68159b2a25653a77cb9783199375a43373c2838d130599980",
    33: "00616c6a941533fdada90b7d967bba640bb2db04455d33bb19dfde3c23622b3d",
}


def schema(db):
    # SQLite's ALTER TABLE adds identifier quotes and changes spacing.
    rows = db.execute("""
        SELECT type, name, sql FROM sqlite_schema
        WHERE sql IS NOT NULL AND name NOT GLOB 'sqlite_*' AND name != '_sqlx_migrations'
    """)
    result = {}
    for kind, name, sql in rows:
        if kind == "table":
            sql = sql.replace(f'CREATE TABLE "{name}"', f'CREATE TABLE {name}', 1)
        result[kind, name] = " ".join(sql.split()).replace(" ,", ",").replace(" )", ")")
    return result


def rebaseline(db):
    sql = BASELINE.read_bytes()
    checksum = hashlib.sha384(sql).digest()
    db.execute("PRAGMA foreign_keys = ON")
    db.execute("BEGIN IMMEDIATE")
    rows = db.execute("SELECT version, success, checksum FROM _sqlx_migrations ORDER BY version").fetchall()
    current = rows == [(34, 1, checksum)]
    version = len(rows)
    if not current:
        if version not in HISTORY or any(
            v != i or ok != 1 or not isinstance(digest, bytes) or len(digest) != 48
            for i, (v, ok, digest) in enumerate(rows, 1)
        ):
            raise ValueError("expected a complete, successful history through 0032 or 0033")
        if hashlib.sha256(b"".join(row[2] for row in rows)).hexdigest() != HISTORY[version]:
            raise ValueError("migration checksums do not match the released history")

    if version == 32:
        if db.execute("SELECT 1 FROM legacy_book_covers LIMIT 1").fetchone():
            raise ValueError("finish importing staged covers with the previous server first")
        db.execute("DROP TABLE legacy_book_covers")

    # Only run the baseline DDL on an empty scratch database, never on library data.
    with closing(sqlite3.connect(":memory:")) as reference:
        reference.executescript(sql.decode())
        if schema(db) != schema(reference):
            raise ValueError("library schema differs from baseline 0034")
    if not db.execute("SELECT 1 FROM sources WHERE id = 'local' AND kind = 'local'").fetchone():
        raise ValueError("missing local source")
    if db.execute("PRAGMA foreign_key_check").fetchone():
        raise ValueError("foreign key violation in library")

    if current:
        return "Already at baseline 0034."
    db.execute("DELETE FROM _sqlx_migrations")
    db.execute("""
        INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
        VALUES (34, 'baseline', 1, ?, 0)
    """, (checksum,))
    return f"Switched migration history from {version:04} to baseline 0034."


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("database", type=Path, help="existing SQLite library (stop the server and back up first)")
    args = parser.parse_args()
    try:
        uri = args.database.resolve().as_uri() + "?mode=rw"
        with closing(sqlite3.connect(uri, uri=True)) as db, db:
            message = rebaseline(db)
    except (sqlite3.Error, OSError, ValueError) as error:
        parser.exit(1, f"Cannot switch migration history: {error}\n")
    print(message)
