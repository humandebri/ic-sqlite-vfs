# ic-sqlite-vfs 2.3.0

## Added

- Opt-in `WideMemoryManager<M>` and `WideMemoryId(u16)` (`0..=32767`) re-exported
  from the crate root for multi-database canisters that need more than 255
  virtual memories.
- `WideMemoryManager` uses a dedicated `MGW` v1 stable-memory layout (6 metadata
  pages = 384 KiB) so it never collides with V1 (`MGR` v1) or future upstream
  `ic-stable-structures` layouts.
- `WideMemoryManager::get` returns the same `VirtualMemory<M>` (`DbMemory`) type
  as `MemoryManager::get`, so `Db::init` and `DbHandle::init` work unchanged.

## Performance and correctness

- `grow(0)` is an immediate no-op with zero writes; in-bucket `grow()` writes
  only the 8-byte memory size slot instead of rewriting the full header, and
  multi-bucket `grow()` batches contiguous bucket owner writes in 4 KiB chunks.
- `load` / `try_load` inspect the 8-byte prefix (`magic`, `version`,
  `allocated_buckets`, `bucket_size_in_pages`) before checking full metadata
  length, stream metadata in 16 KiB chunks, fast-path validate unallocated
  bucket tails in 8-byte `u64::MAX` words, and grow in-memory tables lazily up
  to the highest active ID.
- `AllocationRollback` commits in-memory state only after all persistent writes
  succeed (removing all `unsafe` raw pointers) and isolates each rollback
  restore write with `catch_unwind`.
- Non-strict `init` and strict `init_strict` both reject cross-format V1/Wide
  images without mutating backing memory.
- Added 21 Wide unit/integration/property-based tests (`tests/wide_memory_manager.rs`)
  and 10 Verus proofs (`proofs/verus/wide_memory_manager_layout.rs`).

## Upgrade requirements

Existing `2.x` canisters using `MemoryManager` (`MGR` v1 / `MemoryId(u8)`)
upgrade in place with zero layout or API changes. V1 (`MGR`) and Wide (`MGW`)
layouts are mutually incompatible and cannot be converted in place; switching
to `WideMemoryManager` requires a fresh canister or empty backing memory. For
`thread_local!`-initialized managers, force `init_strict` in `post_upgrade` so
a layout mismatch fails the upgrade cleanly.

See the [API stability contract](API_STABILITY.md) for the compatibility surface.
