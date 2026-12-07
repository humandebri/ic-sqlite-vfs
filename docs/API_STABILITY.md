# API Stability

This file defines the active `2.x` compatibility contract. The repository
version is `2.2.0`. Production deployments should pin exact versions.

## Stability Contract

Starting with `2.0.0`, all rustdoc-visible public items under `src/` are part
of the `2.x` source compatibility contract. Additive public APIs are allowed.
Removing public items, changing public signatures, or changing documented
semantics requires a breaking major release.

`canister-api` is a reference canister implementation used by examples and
PocketIC tests. Its management method names are reference-only except for the
resource observation fields documented below: `db_meta.allocated_bytes`,
`db_meta.orphan_bytes_estimate`, `db_meta.page_table_bytes`,
and `db_meta.zero_extent_count` remain stable monitoring semantics for `2.x`.
Generated DID compatibility for unrelated reference methods and the
`canister-api-test-failpoints` feature are outside the stable contract.

The public Rust surface, including additive APIs, is tracked by
`docs/PUBLIC_API_2_0.snapshot` and checked by
`scripts/check-public-api-snapshot.sh`.

## Release Notes

`2.0.0` is a breaking stable-layout release:

- stable layout version `8` stores the SQLite image in place after
  `db_base_offset`
- v6 segmented page-map images are not opened by direct upgrade; export with
  the old version and import into a fresh v8 canister instead
- public Rust constant `PAGE_MAP_LAYOUT_VERSION` was removed and replaced by
  `CURRENT_LAYOUT_VERSION`
- `stable_blob::invalidate_read_cache()` was removed because v8 no longer has
  a page-table read cache
- import/export/compact are not exposed by the Rust facade or reference
  canister in the current release

Applications initialize a `MemoryManager<DefaultMemoryImpl>` from this crate,
choose a dedicated `MemoryId`, and pass the resulting
`VirtualMemory<DefaultMemoryImpl>` to `Db::init(memory)`.
The crate does not reserve a `MemoryId`; the application must choose one,
persist that choice across upgrades, and never reuse it for another stable
structure.

`Db::update`, `Db::query`, migration, and checksum APIs
require successful `Db::init(memory)` first. Calling them before initialization
returns `DbError::StableMemoryNotInitialized`. Calling `Db::init(memory)` twice
in the same Wasm instance returns `DbError::StableMemoryAlreadyInitialized`.
`DbHandle::init(memory)` is the multi-database API for advanced users that need
several independent SQLite images in one Wasm instance. Each handle must use a
dedicated `MemoryId`; `DbHandle` does not provide a mount-id namespace inside a
single SQLite image. Registering the same `MemoryId` twice in one Wasm instance
returns `StableMemoryError::MemoryAlreadyRegistered`.

Fresh initialization only occurs when the selected MemoryManager virtual memory
has size `0`. Non-empty selected virtual memory without the `ICSQLITE`
superblock returns `StableMemoryError::ForeignStableMemoryImage` and is not
rewritten. This protection is scoped to the selected virtual memory; raw backing
memory that is not already a MemoryManager image should use strict
MemoryManager initialization in upgrade-sensitive code. The guard protects
existing `ic-rusqlite` raw SQLite images whose first bytes are
`SQLite format 3\0`; this release has no direct migration path for those images.

The bundled MemoryManager-compatible `MemoryId` is `u8`-backed. Values
`0..=254` are usable by applications. `MemoryId::new(255)` is invalid because
`255` is the internal unallocated-bucket marker. This crate keeps the
`ic-stable-structures` 0.7 MemoryManager stable-memory layout. If an existing
MemoryManager-compatible image is corrupt, internally inconsistent, or
physically truncated, initialization rejects it by panic/trap rather than a
recoverable DB migration.

`MemoryManager::init_strict(memory)` is the safe initializer for callers that
want non-empty / non-MemoryManager memory and invalid layouts as typed errors
instead of implicit new-layout initialization or panic. In canisters that store
`MemoryManager` or `WideMemoryManager` in `thread_local!`, force strict
initialization in `post_upgrade` so an incompatible layout fails the upgrade
instead of trapping on the first call after upgrade.

For canisters that need more than 255 virtual memories, `WideMemoryManager` and
`WideMemoryId` (`0..=32767`) provide an opt-in wide layout with a distinct
`MGW` magic (version `1`, 6 metadata pages = `384 KiB`). `WideMemoryManager::get`
returns the same `VirtualMemory<M>` (`DbMemory`) type so `Db::init` and
`DbHandle::init` work unchanged. V1 (`MGR`) and Wide (`MGW`) images are
mutually incompatible; strict initializers reject the other format with
`MemoryManagerInitError::NonMemoryManagerLayout` without mutating backing
memory. Switching from V1 to Wide requires a fresh canister or empty backing
memory (no in-place V1-to-Wide conversion is provided).

## Upgrade Contract

`2.0.0` is a breaking stable-layout release. It does not read `1.x` / v6
page-map images in place. Cross-version import is not available in the current
release. Direct upgrade success from `0.2.x` or `1.x` stable memory is not a
`2.x` requirement.

## Stable Layout

The `2.0` stable-memory image uses:

```text
selected virtual memory:
  offset 0..64KiB      superblock
  offset 64KiB..       fresh/normal in-place SQLite image bytes
```

The superblock stores logical size, transaction id, last verified checksum,
import state, and flags. Page-table fields remain encoded for metadata
compatibility, but normal v8 operation sets `page_table_offset = 0`.
The resource state exposed through `db_meta` is part of the layout contract:
`db_size` is the logical image length, `db_base_offset` is the current physical
base, `active_bytes` is the logical active payload size
`SUPERBLOCK_SIZE + db_size`, `allocated_bytes` is the selected virtual-memory
high-water mark, `orphan_bytes_estimate` is high-water slack outside
`active_bytes`, and `page_table_bytes` is always `0` for v8.

`stable_pages` is the selected VirtualMemory's size in 64 KiB pages, and
`stable_bytes` is that size in bytes. These fields, including `allocated_bytes`,
do not measure total raw stable-memory allocation or MemoryManager bucket slack.
The default MemoryManager acquires 128-page (8 MiB) raw buckets plus metadata.
Virtual growth within a bucket can leave raw allocation unchanged; crossing
bucket boundaries can allocate another bucket. Raw `stable64_size` and canister
resource metrics are required for physical-capacity and storage-cost analysis.

Logical SQLite page `n` lives at:

```text
db_base_offset + n * SQLITE_PAGE_SIZE
```

`checksum` is last verified checksum metadata. It is not a durability boundary.
Update commits use a heap write overlay, write dirty logical pages to fixed
stable-memory offsets, advance `last_tx_id`, and may set `checksum_stale`.
Normal commits must not allocate a fresh append base, must keep
`db_base_offset` stable, must write dirty page `n` at
`db_base_offset + n * SQLITE_PAGE_SIZE`, and must publish `page_table_offset = 0`.
The in-place atomicity contract depends on IC message execution atomicity and
trap rollback. Dirty pages are written before the superblock is published; if a
panic/trap occurs after those writes, the implementation relies on IC-compatible
rollback of all stable-memory writes from the current message execution. A
normal commit must therefore perform no inter-canister call, `await`, or
`ic0.call_perform`. The grep-based runtime-contract CI check is a guard for this
contract, not a standalone proof.
When the final image fits in existing virtual-memory capacity, repeated normal
commits must not increase `allocated_bytes` or the high-water mark. When a
normal commit exceeds current capacity, it may grow the selected virtual memory only to the
stable-page-rounded end required by the final image and dirty page writes.
Truncate stores whole-page tail ranges as v8 zero-mask extents. Dirty writes
materialize pages by removing those ranges. Non-page-boundary truncate marks the
boundary page dirty, zero-fills its tail, and physically publishes that page at
commit. This prevents stale physical bytes from becoming logical data without
reintroducing page tables. Pathological
truncate sequences that exceed the fixed zero-extent metadata limit fail with a
zero-extent-limit error; they must not fall back to append-only rewriting.
`db_refresh_checksum` and `db_refresh_checksum_chunk` are the only public
operations that persistently update the stored checksum after a normal commit.
Stable memory does not shrink. `orphan_bytes_estimate` is monitoring data, not
a promise that a public reclaim operation exists.

The v8 resource proof obligations are:

| Operation | Forbidden behavior | Required resource state |
| --- | --- | --- |
| normal commit within existing capacity | allocate a fresh append base or call the append-base path | `db_base_offset` stable, `allocated_bytes` stable, high-water mark stable |
| normal commit requiring growth | grow beyond the stable-page-rounded required end | `db_base_offset` stable; growth is bounded by the computed physical write end |
| dirty page write | write dirty page data to a newly appended image copy | physical offset is `db_base_offset + page_no * SQLITE_PAGE_SIZE` |
| truncate | make truncated tail pages logically readable as stale physical data or fall back to append-only rewriting when zero extents are exhausted | inactive tail pages are masked by zero extents until a future write materializes them; zero-extent exhaustion returns an error |
| failed write/grow step | publish partially updated layout metadata as committed state | committed superblock remains the authority; `page_table_offset == 0` for v8 committed state |

Design-review coverage for capacity-sensitive terms:

| Term | Contract location | Proof or regression coverage |
| --- | --- | --- |
| `append-only` | normal commit must not allocate a fresh append base | Verus in-place resource proof, repeated-update Rust/PocketIC/local guard |
| `compact` / `reclaim` | no public reclaim operation exists in the current release | resource monitoring and repeated-update guards |
| `orphan` | high-water slack observation only | operations monitoring spec, compact non-reclaim regression |
| `fallback` | no alternate append path for normal commit | normal commit negative spec and capacity guard |
| `page_table` | v8 committed state publishes no page table | Verus current-layout proof and resource-shape tests |
| `base_offset` | normal commit preserves `db_base_offset` | Verus offset proof and local canister capacity guard |

These obligations do not prove the absence of all bugs. They define the finite
resource invariants that a `2.x` implementation must keep satisfying.
`docs/CAPACITY_GROWTH_PROOF.md` gives the HackMD-style proof that connects
these obligations to the Verus abstract models and the Rust/PocketIC/local
capacity guards.

Fresh images normally use `64KiB` as `db_base_offset`. Superblock import fields
remain encoded for stable-layout compatibility, but no public import API uses
them in the current release.

## 2.0 Compatibility Contract

The `2.0` line freezes these surfaces for all `2.x` releases:

- stable memory superblock magic `ICSQLITE`, superblock version `8`, encoded
  little-endian field offsets, and meta-checksum semantics
- layout version `8`: selected virtual memory offset `0..64KiB` is the
  superblock, and logical SQLite pages live at fixed offsets after
  `db_base_offset`
- v8 zero-extent metadata masks truncated whole pages until a future write
  makes them logical data again
- v6 direct initialization returns
  `StableMemoryError::UnsupportedLayoutVersion(6)`
- bundled MemoryManager-compatible layout for `MemoryId` values `0..=254`,
  matching the `ic-stable-structures` 0.7 memory-manager layout
- public Rust API: top-level re-exports, `config`, `db`, and documented
  `Db`/`DbHandle` facade types. Low-level `read_metrics`, `sqlite_vfs`, and
  `stable` modules are not public compatibility surface
- downstream build path: `default-features = false` with `sqlite-precompiled`

`2.x` releases may add APIs and metadata fields, but must keep existing `2.0`
stable-memory images readable. A future layout change must either keep reading
version `8` in place or provide a documented migration that reads version `8`
and publishes the new layout atomically.

## Measured query APIs (additive)

`Db` and `DbHandle` provide `query_profiled` and `query_with_budget` for one
read-only SQL statement with positional parameters and typed row mapping.
Both return a `QueryReport<T>` whose `result` contains all rows or a
`QueryError`; metrics remain available on execution errors. The existing
`DbError` enum and existing query/update signatures are unchanged.

Instruction budgets use the IC performance counter, not SQLite VM steps, and
are soft limits. Host builds reject instruction budgets explicitly and return
`None` for IC instruction measurements. Row and payload-byte limits are checked
before invoking the mapper; payload bytes exclude mapper allocations and Candid
encoding. No partial result is returned on failure. SQL and value limits use
SQLite limits, scoped to the call, and never raise pre-existing limits.

An observed query owns its connection's progress handler when an instruction
budget is enabled. Applications must not install an independent progress handler
on that connection through `Connection::raw`. Observed queries cannot nest on
the same connection. Cleanup restores SQLite limits and removes the installed
handler on errors or Rust unwinding. IC traps retain their normal message
rollback semantics; this API cannot prevent every instruction-limit trap.

`Statement::metrics` exposes SQLite statement counters. Counters accumulate
across repeated executions, including cached statement reuse;
`Statement::reset_metrics` reads and resets execution counters. Statement memory
is a current allocation estimate and is not reset. SQLite's 32-bit counters can
overflow during very long executions.

The optional `query-metrics` feature includes VFS and stable data read counters
in `QueryMetrics::vfs`, including connection acquisition. Without the feature
that field is `None`, and release builds do not retain detailed instrumentation
unless another diagnostic feature such as `bench-profile` enables it. Counters
are transient; no stable layout or MemoryId ownership changes are required.

## Budgeted update APIs

`Db`/`DbHandle::update_with_budget` executes one SQL write with positional
parameters in an isolated transaction. `UpdateReport.result` returns a direct
SQLite affected-row count (zero for ordinary DDL) or `UpdateError`; metrics
remain available on SQL and budget failures. The existing `Db::update` API and
`DbError` are unchanged. `StableMemoryError` adds `WriteBudgetExceeded` for the
internal overlay-to-VFS error path; handle that additive error variant when
matching the public enum exhaustively.

Instruction limits reserve `commit_reserve_instructions` from the configured
total. An execution or page-budget failure before stable publication discards
the full transaction and invalidates the write connection. Final publication
runs uninterrupted under the existing IC trap/rollback contract. A successful
publication over the soft total remains success and sets
`committed_over_soft_limit`; callers must size the reserve and message headroom.
No result encoding or caller work after return is included in metrics.

Page and byte limits bound peak resident dirty-page payloads in the overlay,
not SQLite's own cache, total process memory or byte-level SQL changes.
Temporary databases, PRAGMAs, transaction-control and ATTACH/DETACH statements
are rejected by SQLite's authorizer; no custom SQL parser is introduced.
All budget state is transient and scoped to the existing database context.

Budget limits do not add variants to the existing `StableMemoryError` enum.
The budgeted facade classifies the transient overlay failure as
`UpdateError::BudgetExceeded`. On a caught host panic during parameter binding,
RAII cleanup rolls back SQLite and invalidates the write connection before
removing the overlay; the first subsequent update can execute normally.
This does not provide crash atomicity for native stable-memory publication.

## Migration SQL checksums (additive)

`Db::migrate` and `DbHandle::migrate` preserve their signatures and verify
SHA-256 over each supplied migration's exact UTF-8 SQL. Newly applied versions
receive 32-byte BLOB checksums in `__ic_sqlite_migration_checksums`; the original
`__ic_sqlite_migrations(version)` table and stable layout remain unchanged.
All known checksums are verified before executing pending SQL. Mismatches use
the existing `DbError::Sqlite(SQLITE_CONSTRAINT, message)` with the version in
the message; no variants are added to the existing exhaustive error enum.
The facade rolls back SQL, version entries and checksum records together.

Version-only legacy records remain unknown and are skipped for compatibility.
`Db::adopt_migration_checksums` and `DbHandle::adopt_migration_checksums` explicitly
trust caller-supplied SQL for already-applied versions, without executing it or
changing a recorded checksum. Validate the full supplied list before recording
any missing hashes. Adoption cannot establish historical SQL identity. The
low-level `migrate::apply` and `migrate::adopt_checksums` require the caller to
provide a transaction; use the facade for atomicity.

Keep the complete migration list to check all versions. Old library versions
will not verify these checksums and may add further unverified entries. SQL is
trusted application input, and direct manipulation of either history table is
outside this check's protection. The algorithm is SHA-256 (no normalization),
independent of database-image checksum verification.

## Raw pages and row values (additive)

`Db` and `DbHandle` expose `page_count` and `read_raw_page` for the published
SQLite image. `apply_page_delta` publishes a batch of page replacements and
returns the image checksum. Page numbers are one-based. Callers must supply
pages of `config::SQLITE_PAGE_SIZE` and a consistent SQLite image. Publication
uses the existing IC message rollback contract and invalidates cached SQLite
connections.

`db::row::Row::column_count` reports the number of result columns.
`Row::get_value` returns an owned `db::row::ColumnValue` for a zero-based column
index, preserving SQLite's storage class. The crate root re-exports `Memory`,
the backing-memory trait used by `MemoryManager`.
