# Source identity and deletion in SQLite

[Migration 0030](<../crates/mandara-server/migrations/0030_source_foreign_keys.sql>)
replaces `plugin_instances` with `sources`. SQLite enforces both directions:
a referenced source cannot be deleted, and a deleted source cannot acquire new
references. The HTTP contract is unchanged.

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

## Schema

A `CHECK` binds each source kind to its ID and allowed fields. Only the
permanent `local` row has a null `wasm_file`. Triggers prevent deleting,
replacing or modifying that row, or changing any source ID or kind. Plugin
queries filter by kind before treating `wasm_file` as non-null.

Indexes beginning with `book_files.source` and `books.meta_source` complement
the existing series provenance index and plugin state primary key. The
book-first file index still serves lookups of content within a book.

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
- **Import:** resolve guest calls, parse files and prepare content-addressed
  blobs before taking the write lock. Write metadata, series, files and the
  initial chapter cache on one connection in an immediate transaction. Queue
  downloads only after commit. A series import commits all selected members
  together. Plugin state and prepared blobs are independent of the library
  transaction.
- **Races:** if the reference commits first, deletion is blocked. If deletion
  commits first, the stale insert fails. Only a foreign-key violation followed
  by confirmation of the missing plugin in the same transaction becomes a
  missing-source response. Other constraint and busy errors remain distinct.
- **Locking:** the registry lock protects in-memory instance changes, not
  library writes. Both the migration runner and every pooled connection enable
  `PRAGMA foreign_keys`. This protects persisted references, not cross-process
  synchronization of compiled plugins.

## Upgrade from migration 0029

1. Stop other writers and allow space for a backup, the temporary table copies
   and SQLite's journal. On startup the server uses `VACUUM INTO` to snapshot
   an existing database containing `plugin_instances` beside the database as
   `<database>.pre-0030-<sha256>.bak`. Identical snapshots share a filename
   across retries. This includes committed WAL data but not external blobs.
   Protect the backup like the original database.
2. The migration checks every non-local file source, non-null metadata source
   and state owner against registrations, not the Wasm directory. It aborts
   with affected child and source IDs on invalid references. Restore the
   original registrations from a trusted backup before retrying. Do not guess
   by display name, erase provenance or reclassify a file as a local upload.
3. In one transaction, copy registrations without changing IDs and snapshot
   the dependent graph. Empty unchanged child tables leaf-first before dropping
   the four referencing tables. Restore parents first, including original-file
   references, covers, cached chapters, progress, shares and membership. Keep
   foreign keys enabled throughout. Recreate the automatic share membership
   trigger only after restoring explicit memberships.
4. Compare counts and complete rows, including IDs, against the snapshots.
   Any mismatch or `foreign_key_check` result rolls back the migration.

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
