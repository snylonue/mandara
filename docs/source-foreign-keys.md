# Source identity and deletion in SQLite

**Design proposal for review.** Replace `plugin_instances` with one `sources`
table. Give local uploads a permanent source with ID `local`. Let SQLite reject
both deleting a referenced source and creating a reference to a deleted one.
Keep the existing HTTP contract and remove `pin_registration` from imports.

## Why a source is not necessarily a plugin

A book can get its metadata from plugin A and its content from plugin B or a
local upload. A series can retain its source even with no member books. Checking
only files misses both cases. Re-registering A under the same display name does
not restore its UUID, so it cannot repair a broken reference.

`local` means **known content origin**. A `NULL` metadata source means **no
plugin to refresh from**. These are different: a locally uploaded file can
belong to a book with plugin metadata. Do not infer either source from the other.

| Child column | Allowed values | When the source is deleted |
| --- | --- | --- |
| `book_files.source` | `local` or a plugin UUID, never `NULL` | `RESTRICT` |
| `books.meta_source` | Plugin UUID or `NULL` | `RESTRICT` |
| `series.meta_source` | Plugin UUID or `NULL` | `RESTRICT` |
| `plugin_state.instance_id` | Plugin UUID, never `NULL` | `CASCADE` |

Only plugin-owned state should disappear on deletion. Library records must
neither disappear nor silently lose provenance. Disabling a source keeps all
references, configuration and state intact.

## Proposed schema

Illustrative target DDL, not an executable upgrade. Keep the existing plugin
columns and defaults. The built-in row has no Wasm file or editable name.

```sql
CREATE TABLE sources (
    id         TEXT PRIMARY KEY NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN ('local', 'plugin')),
    name       TEXT NOT NULL DEFAULT '',
    wasm_file  TEXT,
    config     TEXT NOT NULL DEFAULT '{}',
    enabled    INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    CHECK (
        (kind = 'local' AND id = 'local' AND wasm_file IS NULL
         AND name = '' AND config = '{}' AND enabled = 1)
        OR
        (kind = 'plugin' AND id <> 'local' AND wasm_file IS NOT NULL)
    )
);

INSERT INTO sources (id, kind) VALUES ('local', 'local');

CREATE TRIGGER sources_keep_local BEFORE DELETE ON sources
WHEN OLD.kind = 'local'
BEGIN SELECT RAISE(ABORT, 'cannot delete the local source'); END;

CREATE TRIGGER sources_keep_identity BEFORE UPDATE OF id, kind ON sources
WHEN NEW.id <> OLD.id OR NEW.kind <> OLD.kind
BEGIN SELECT RAISE(ABORT, 'source identity is immutable'); END;
```

The primary key and `CHECK` permit only one local row. The delete trigger
protects it even in an empty library. The following are column definitions
for the respective child tables; preserve their other constraints.

```sql
-- book_files
source TEXT NOT NULL REFERENCES sources(id) ON DELETE RESTRICT

-- books and series, each independently
meta_source TEXT REFERENCES sources(id) ON DELETE RESTRICT
    CHECK (meta_source IS NULL OR meta_source <> 'local')

-- plugin_state
instance_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE
    CHECK (instance_id <> 'local')
```

Add indexes starting with `book_files.source` and `books.meta_source` for
reference checks. The existing file index starts with `book_id`. The series
provenance index and plugin state primary key already start with the relevant
source column.

## Runtime behavior

A registry lock covers only writers in one process. A transaction without
foreign keys still relies on every writer remembering to recheck the parent.
Use foreign keys for the invariant and transactions for operations that need
a consistent result across statements.

- **Registration and lookup:** insert `kind = 'plugin'` with a fresh UUID.
  Scope every plugin query and mutation to that kind, including registry
  restoration. Never expose `local` as a configurable or deletable plugin.
  Names remain editable and non-unique. A missing Wasm file does not invalidate
  a source row.
- **Deletion:** keep the admin endpoint and its [409 response](<api/openapi.yaml>).
  Use `BEGIN IMMEDIATE` on one connection. Check the plugin exists, collect
  referring IDs, then delete only if all three lists are empty.
  Return `404` for a non-plugin or missing ID, `409` with `files`, `books` and
  `series` for a conflict, or `204` after commit. Evict the runtime instance
  only after successful commit. The queries explain a conflict; the foreign
  keys enforce the rule even if another writer skips the queries.
- **Import:** run guest calls outside the write transaction. If the reference
  commits first, deletion is blocked. If deletion commits first, the stale
  insert fails. Report a missing source only after confirming which parent
  disappeared; do not translate every constraint or busy error to `404`/`409`.
  Foreign keys do not make a multi-step import atomic: group writes that must
  succeed together in a transaction.
- **Locking:** remove the registry read guards around library inserts. Keep
  synchronization for in-memory instance changes. Set `PRAGMA foreign_keys = ON`
  on every writing connection. This protects persisted references, not
  cross-process synchronization of compiled plugins.

## Upgrade from migration 0029

1. Back up the database. Preflight every non-local content source and every
   non-null metadata source against the plugin rows, not the Wasm directory.
   **Proposed policy:** abort with affected IDs if a parent is missing. Never
   guess by name, erase provenance or reclassify a file as a local upload.
2. Create `sources`, seed `local`, and copy all registrations as plugins
   without regenerating IDs. Preserve names, configuration, enabled flags,
   timestamps, external IDs and binary state. Rebuild the referencing tables
   with the new constraints in a single migration transaction.
3. Protect dependent data during table replacement. With foreign keys enabled,
   dropping a parent can cascade deletes. Copy the dependent graph before
   dropping old tables, drop children first and restore parents first. Include
   chapters, original-file references, covers, reading progress, shares and
   share membership. Recreate indexes and triggers, especially plugin visibility
   and original-file consistency checks. Do not toggle `foreign_keys` inside
   the transaction.
4. Fail the upgrade on any `PRAGMA foreign_key_check` result or data mismatch.
   Compare child IDs and counts as well: a cascade can remove rows without
   leaving broken references. Regenerate the Diesel schema and verify the
   nullable Wasm column is handled only at the plugin query boundary.

## Decisions for review

- **One table or two?** One table avoids managing two rows per registration.
  A separate `sources` parent and `plugin_instances` child would isolate
  plugin-only fields and may be preferable if another source kind is planned.
  In that model deletion must target the parent, not just the plugin child.
- **Orphan policy:** blocking the upgrade protects data but can prevent startup.
  If uninterrupted upgrades are required, design an explicit unresolved-source
  representation rather than inventing runnable registrations.

## Acceptance cases

- With metadata from A and content from B, deleting either returns the correct
  reference IDs. Both instances retain state and the book can still refresh.
- An empty series alone blocks removal, even for a disabled or unloaded plugin.
  Removing the last reference permits deletion and clears only its state.
- Local uploads retain visibility and labels. An empty library still has one
  immutable `local` row; plugin management cannot mutate it.
- Exercise both import/delete orders on separate connections, including writes
  that bypass the registry. No committed row may point to a missing source.
- Upgrade populated and orphaned databases. Verify successful preservation and
  clean rollback respectively, including cached chapters and shared progress.
