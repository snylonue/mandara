# Application resource ownership

The HTTP state is a composition root, not an object graph of owning services.

```text
main
├── Arc<AppState>                         HTTP lifetime
│   ├── Config, AuthService
│   ├── DieselDb                         pool handle (already internally shared)
│   ├── Arc<PluginRegistry>               runtime, compiled code, instance snapshots
│   ├── FileStorage                      retained-original and image paths
│   └── DownloadHandle                   bounded admission and shared completions
└── DownloadRuntime                      supervised task, explicitly joined
    └── LoadResources                    worker lifetime, no AppState or Library
```

## Borrowed operations

- `AppState::library()` constructs a short-lived `Library<'_>` use-case
  context. It borrows resources; it is not cloned into tasks or stored in state.
- `AppState::plugins()` constructs a `PluginService<'_>` borrowing the pool
  and registry. Plugin administration never traverses the library.
- `Content<'_>` provides shared content loading and persistence for acquisition
  and background work. It knows neither the metadata catalog nor HTTP state.
- `FileStorage` knows paths and bytes, not SQL or plugins. Image ingestion
  combines this resource with database persistence directly; plugin image imports
  do not depend on the library use-case layer.

The database expresses the data relationships: a series groups metadata books;
metadata books have independently identified content files; chapters, per-file
progress and selected share memberships refer to those files. Metadata provenance
and content source identity remain independent. These relationships do not imply
service ownership. No HTTP, OpenAPI, WIT, or schema changes are required.

## Sharing that has a lifetime reason

The registry is shared between HTTP and background loading. Plugin calls retain
owned immutable instance/configuration snapshots and a runtime while executing
on blocking threads. Synchronous plugin host callbacks retain pool handles and a
Tokio runtime handle because their lifetime extends beyond a request borrow.
The worker shares its narrow resources only with its active loaders; admission
handles share completion state. There is no owning Library-to-PluginService chain.

## File content transaction boundary

Parsed file metadata, retained-original metadata, and the complete chapter set
are committed on one connection. SQL helpers take a mutable SQLite connection,
not a pool, and never choose their own transaction. Upload insertion returns its
file row from that same connection instead of checking out a second connection.
A failed replacement preserves the previous metadata, directory and cached bodies;
a failed upload leaves neither a file row nor a partial chapter set.

Parsing, image ingestion and original-file writes happen before the write
transaction. The async connection wrapper runs the complete synchronous SQLite
transaction in one blocking closure. Cancellation of the awaiting caller does
not split its BEGIN/COMMIT/ROLLBACK, but also does not prove that a started write
was cancelled: the closure can still commit. Disk bytes and image rows can
remain unused after a failed content commit; SQL does not roll filesystem writes
back. File replacement revalidates the immutable content identity inside the
transaction and cannot recreate a deleted file.

The boundary above is per file, not a transaction spanning an entire metadata
import, series update, and content attachment. Those are separate application
operations; borrowing a common pool does not make them one transaction.

## Concurrent refresh and deletion

Started loads hold a per-file shared lease through persistence and delivery.
Acquisition materialization uses the same lease; refresh and deletion take its
exclusive side. These operations wait for existing work instead of aborting
blocking provider calls. Gate entries are weak and idle entries are discarded;
there is no permanent lock or generation counter per historical file.

A queued writer rereads its file after obtaining the lease and validates its
immutable source identity. Chapter writers require an existing declared row and
update it instead of upserting a removed chapter. Directory refresh fetches its
source before changing stored bodies, then atomically applies invalidation,
placeholder titles, stale-row deletion and the chapter count on one connection.
Failed source lookups and failed directory commits preserve the previous cache.
The edit lease is released before waiting for bounded download admission.

## Download admission and shutdown

There are separate bounded queues (32 entries each) for file prefetches and
content writers. At most two prefetch workflows and two content writers execute
at once. A workflow lazily admits chapters rather than spawning one task per
chapter or storing a complete chapter queue in memory. Loads coalesce by file in
whole-file mode and by file/chapter otherwise. Ordinary reads only use persisted
content; acquisition, refresh and explicit retry are the admission boundaries.

A caller reserves a writer slot before registering a completion; registration
and sending contain no intervening await. Cancellation during admission cannot
strand a key. An admitted writer owns a completion guard, so a dropped queue or
panicking writer releases waiters with an error. Successful waiters receive the
loaded result only after persistence, without a second racy cache read.

Shutdown first stops accepting prefetches, drains accepted workflows, closes
writer admission, then drains and joins writers. HTTP graceful shutdown finishes
before this worker drain. Running blocking Wasm calls are awaited, not aborted.
Dropping the supervisor requests the same shutdown, but callers must explicitly
await `shutdown()` to know that all work has finished.

These are in-memory queues, not durable delivery. Shutdown has no artificial
abort deadline: timing out an async wrapper cannot safely terminate a started
blocking plugin call, and cancelling a Diesel transaction future is not proof of
rollback. Filesystem writes and SQL commits are also separate failure domains;
retained bytes are not made transactional by resource ownership.
