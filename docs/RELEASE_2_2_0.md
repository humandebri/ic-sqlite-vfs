# ic-sqlite-vfs 2.2.0

## Added

- `Db` and `DbHandle` expose `page_count`, `read_raw_page`, and
  `apply_page_delta` for the published SQLite image. Page numbers are one-based.
  Delta callers supply fixed-size page data and are responsible for the
  consistency of the resulting SQLite image.
- `Row::column_count` and `Row::get_value` let callers read result columns
  dynamically. `get_value` returns an owned `ColumnValue` in the column's
  SQLite storage class.
- The crate root re-exports the `Memory` trait for `MemoryManager` backends.

## Performance and correctness

- Sparse image checksums fold contiguous zero bytes in logarithmic time and
  preserve the existing FNV-1a result. In the native macOS arm64 benchmark,
  20 checksum passes over a 2,000-page image with two nonzero pages went from
  582.97 ms to 750.21 µs. The 10,000-point-read workload measured 2.78 ms in
  both runs.
- Indexed dirty pages and cached superblock reads reduce storage bookkeeping.
  Direct page delta application avoids copying pages through the SQL overlay.
- Regression tests cover statement reuse after errors, savepoint panic
  rollback, memory-manager bounds, and sparse image contents and checksums.
  The Verus models prove zero-extent properties and checksum folding.

## Upgrade requirements

The stable-memory layout remains version 8. Keep the same `MemoryId` when
upgrading an existing 2.x deployment. Opening a 1.x or v6 image requires a
separate migration. Raw page delta publication relies on IC message rollback
for atomicity when stable-memory writes trap.

See the [API stability contract](API_STABILITY.md) for the compatibility surface.
