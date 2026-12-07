use ic_sqlite_vfs::config::STABLE_PAGE_SIZE;
use ic_sqlite_vfs::test_support::Memory;
use ic_sqlite_vfs::{
    DbHandle, DefaultMemoryImpl, MemoryId, MemoryManager, MemoryManagerInitError, WideMemoryId,
    WideMemoryManager,
};
use proptest::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

const WIDE_MAGIC: &[u8; 3] = b"MGW";
const WIDE_LAYOUT_VERSION: u8 = 1;
const MAX_MEMORY_ID: u16 = 32_767;
const MAX_NUM_MEMORIES: usize = 32_768;
const MAX_NUM_BUCKETS: usize = 32_768;
const UNALLOCATED_BUCKET_MARKER: u16 = u16::MAX;
const HEADER_PREFIX_SIZE: usize = 3 + 1 + 2 + 2 + 32;
const HEADER_SIZE: usize = HEADER_PREFIX_SIZE + MAX_NUM_MEMORIES * 8;
const BUCKET_OWNER_SIZE: usize = 2;
const BUCKET_ALLOCATIONS_SIZE: usize = MAX_NUM_BUCKETS * BUCKET_OWNER_SIZE;
const METADATA_PAGES: u64 = 6;
const FIRST_BUCKET_OFFSET: u64 = METADATA_PAGES * STABLE_PAGE_SIZE;

fn build_wide_image(
    total_pages: u64,
    allocated_buckets: u16,
    bucket_size_in_pages: u16,
    memory_sizes: &[(u16, u64)],
    owners: &[(usize, u16)],
) -> DefaultMemoryImpl {
    let backing = DefaultMemoryImpl::default();
    assert_eq!(Memory::grow(&backing, total_pages), 0);

    let mut prefix = [0_u8; HEADER_PREFIX_SIZE];
    prefix[0..3].copy_from_slice(WIDE_MAGIC);
    prefix[3] = WIDE_LAYOUT_VERSION;
    prefix[4..6].copy_from_slice(&allocated_buckets.to_le_bytes());
    prefix[6..8].copy_from_slice(&bucket_size_in_pages.to_le_bytes());
    backing.write(0, &prefix);

    for &(id, pages) in memory_sizes {
        let offset = HEADER_PREFIX_SIZE as u64 + u64::from(id) * 8;
        backing.write(offset, &pages.to_le_bytes());
    }

    if total_pages >= METADATA_PAGES {
        let mut table = vec![0_u8; BUCKET_ALLOCATIONS_SIZE];
        for slot in table.chunks_exact_mut(BUCKET_OWNER_SIZE) {
            slot.copy_from_slice(&UNALLOCATED_BUCKET_MARKER.to_le_bytes());
        }
        for &(bucket, owner) in owners {
            let offset = bucket * BUCKET_OWNER_SIZE;
            table[offset..offset + BUCKET_OWNER_SIZE].copy_from_slice(&owner.to_le_bytes());
        }
        backing.write(HEADER_SIZE as u64, &table);
    }

    backing
}

#[test]
fn wide_layout_exact_byte_representation_and_endianness() {
    let backing = DefaultMemoryImpl::default();
    let manager = WideMemoryManager::init_with_bucket_size(backing.clone(), 1);

    let m_low = manager.get(WideMemoryId::new(0x0100));
    let m_high = manager.get(WideMemoryId::new(MAX_MEMORY_ID));

    assert_eq!(m_low.grow(1), 0);
    assert_eq!(m_high.grow(1), 0);
    m_low.write(0, b"LOW!");
    m_high.write(STABLE_PAGE_SIZE - 4, b"HIGH");

    // 6 metadata pages + 2 data buckets (1 page each).
    assert_eq!(backing.size(), METADATA_PAGES + 2);

    // Verify independent header bytes.
    let mut prefix = [0_u8; HEADER_PREFIX_SIZE];
    backing.read(0, &mut prefix);
    assert_eq!(&prefix[0..3], b"MGW");
    assert_eq!(prefix[3], 1);
    assert_eq!(u16::from_le_bytes([prefix[4], prefix[5]]), 2);
    assert_eq!(u16::from_le_bytes([prefix[6], prefix[7]]), 1);
    assert_eq!(&prefix[8..40], &[0_u8; 32]);

    // Verify memory size slots at exact little-endian offsets.
    let mut size_bytes = [0_u8; 8];
    backing.read(HEADER_PREFIX_SIZE as u64 + 0x0100 * 8, &mut size_bytes);
    assert_eq!(u64::from_le_bytes(size_bytes), 1);
    backing.read(
        HEADER_PREFIX_SIZE as u64 + u64::from(MAX_MEMORY_ID) * 8,
        &mut size_bytes,
    );
    assert_eq!(u64::from_le_bytes(size_bytes), 1);

    // Verify owner table entries (0x0100, 0x7fff, 0xffff, last bucket 0xffff).
    let mut owner_bytes = [0_u8; 2];
    backing.read(HEADER_SIZE as u64, &mut owner_bytes);
    assert_eq!(u16::from_le_bytes(owner_bytes), 0x0100);
    backing.read(HEADER_SIZE as u64 + 2, &mut owner_bytes);
    assert_eq!(u16::from_le_bytes(owner_bytes), 0x7fff);
    backing.read(HEADER_SIZE as u64 + 4, &mut owner_bytes);
    assert_eq!(u16::from_le_bytes(owner_bytes), 0xffff);
    backing.read(
        HEADER_SIZE as u64 + (MAX_NUM_BUCKETS as u64 - 1) * 2,
        &mut owner_bytes,
    );
    assert_eq!(u16::from_le_bytes(owner_bytes), 0xffff);

    // Verify data starts at exact page 6 (393,216 bytes).
    let mut data = [0_u8; 4];
    backing.read(FIRST_BUCKET_OFFSET, &mut data);
    assert_eq!(&data, b"LOW!");
    backing.read(FIRST_BUCKET_OFFSET + 2 * STABLE_PAGE_SIZE - 4, &mut data);
    assert_eq!(&data, b"HIGH");

    // Reload and verify.
    let reloaded = WideMemoryManager::init_strict(backing).expect("valid wide layout");
    let mut out = [0_u8; 4];
    reloaded.get(WideMemoryId::new(0x0100)).read(0, &mut out);
    assert_eq!(&out, b"LOW!");
    reloaded
        .get(WideMemoryId::new(MAX_MEMORY_ID))
        .read(STABLE_PAGE_SIZE - 4, &mut out);
    assert_eq!(&out, b"HIGH");
}

fn snapshot_bytes(backing: &DefaultMemoryImpl) -> Vec<u8> {
    let mut bytes = vec![0_u8; (backing.size() * STABLE_PAGE_SIZE) as usize];
    backing.read(0, &mut bytes);
    bytes
}

#[test]
fn v1_and_wide_init_and_strict_init_reject_each_other_without_mutation() {
    let v1_backing = DefaultMemoryImpl::default();
    let v1_mgr = MemoryManager::init_with_bucket_size(v1_backing.clone(), 1);
    assert_eq!(v1_mgr.get(MemoryId::new(0)).grow(1), 0);
    v1_mgr.get(MemoryId::new(0)).write(0, b"v1-data");
    let v1_before = snapshot_bytes(&v1_backing);

    assert!(matches!(
        WideMemoryManager::init_strict(v1_backing.clone()),
        Err(MemoryManagerInitError::NonMemoryManagerLayout)
    ));
    assert_eq!(snapshot_bytes(&v1_backing), v1_before);

    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = WideMemoryManager::init(v1_backing.clone());
    }))
    .is_err());
    assert_eq!(snapshot_bytes(&v1_backing), v1_before);

    let wide_backing = DefaultMemoryImpl::default();
    let wide_mgr = WideMemoryManager::init_with_bucket_size(wide_backing.clone(), 1);
    assert_eq!(wide_mgr.get(WideMemoryId::new(300)).grow(1), 0);
    wide_mgr.get(WideMemoryId::new(300)).write(0, b"wide-data");
    let wide_before = snapshot_bytes(&wide_backing);

    assert!(matches!(
        MemoryManager::init_strict(wide_backing.clone()),
        Err(MemoryManagerInitError::NonMemoryManagerLayout)
    ));
    assert_eq!(snapshot_bytes(&wide_backing), wide_before);

    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = MemoryManager::init(wide_backing.clone());
    }))
    .is_err());
    assert_eq!(snapshot_bytes(&wide_backing), wide_before);
}

#[derive(Clone)]
struct CappedMemory {
    inner: DefaultMemoryImpl,
    max_pages: Rc<Cell<u64>>,
}

impl Memory for CappedMemory {
    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn grow(&self, pages: u64) -> i64 {
        let current = self.inner.size();
        if current.saturating_add(pages) > self.max_pages.get() {
            return -1;
        }
        self.inner.grow(pages)
    }

    fn read(&self, offset: u64, dst: &mut [u8]) {
        self.inner.read(offset, dst);
    }

    fn write(&self, offset: u64, src: &[u8]) {
        self.inner.write(offset, src);
    }
}

#[test]
fn wide_strict_init_returns_error_when_backing_cannot_grow_and_retries_cleanly() {
    let max_pages = Rc::new(Cell::new(5));
    let raw = CappedMemory {
        inner: DefaultMemoryImpl::default(),
        max_pages: Rc::clone(&max_pages),
    };

    let err = match WideMemoryManager::init_strict(raw.clone()) {
        Ok(_) => panic!("expected grow failure on 5-page cap"),
        Err(err) => err,
    };
    assert!(matches!(
        err,
        MemoryManagerInitError::InvalidLayout(message) if message.contains("grow failed")
    ));
    assert_eq!(raw.size(), 0);

    max_pages.set(16);
    let mgr = WideMemoryManager::init_strict(raw).expect("retry strict init after raising cap");
    assert_eq!(mgr.get(WideMemoryId::new(1000)).size(), 0);
}

#[derive(Clone)]
struct PanicAfterWriteMemory {
    inner: DefaultMemoryImpl,
    panic_after_offset: Rc<Cell<Option<u64>>>,
}

impl Memory for PanicAfterWriteMemory {
    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn grow(&self, pages: u64) -> i64 {
        self.inner.grow(pages)
    }

    fn read(&self, offset: u64, dst: &mut [u8]) {
        self.inner.read(offset, dst);
    }

    fn write(&self, offset: u64, src: &[u8]) {
        self.inner.write(offset, src);
        if self.panic_after_offset.get() == Some(offset) {
            self.panic_after_offset.set(None);
            panic!("injected panic after write at offset {offset}");
        }
    }
}

#[test]
fn wide_grow_post_write_panic_on_allocated_buckets_rolls_back_to_reloadable_image() {
    let panic_after_offset = Rc::new(Cell::new(None));
    let raw = PanicAfterWriteMemory {
        inner: DefaultMemoryImpl::default(),
        panic_after_offset: Rc::clone(&panic_after_offset),
    };
    let manager = WideMemoryManager::init_with_bucket_size(raw.clone(), 2);
    let mem = manager.get(WideMemoryId::new(500));

    assert_eq!(mem.grow(1), 0);
    mem.write(0, b"before");

    // Panic AFTER offset 4 (allocated_buckets) has already been written.
    panic_after_offset.set(Some(4));
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = mem.grow(3);
    }))
    .is_err());

    // In-memory size and persistent image must both remain valid and reloadable.
    assert_eq!(mem.size(), 1);
    let reloaded =
        WideMemoryManager::init_strict(raw.inner.clone()).expect("image must remain valid");
    let reloaded_mem = reloaded.get(WideMemoryId::new(500));
    assert_eq!(reloaded_mem.size(), 1);
    let mut out = [0_u8; 6];
    reloaded_mem.read(0, &mut out);
    assert_eq!(&out, b"before");
}

#[derive(Clone)]
struct AlwaysPanicAfterOffsetMemory {
    inner: DefaultMemoryImpl,
    panic_after_offset: Rc<Cell<Option<u64>>>,
}

impl Memory for AlwaysPanicAfterOffsetMemory {
    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn grow(&self, pages: u64) -> i64 {
        self.inner.grow(pages)
    }

    fn read(&self, offset: u64, dst: &mut [u8]) {
        self.inner.read(offset, dst);
    }

    fn write(&self, offset: u64, src: &[u8]) {
        self.inner.write(offset, src);
        if self.panic_after_offset.get() == Some(offset) {
            panic!("persistent panic after write at offset {offset}");
        }
    }
}

#[test]
fn wide_grow_rollback_continues_restoring_size_and_owners_if_allocated_restore_panics() {
    let panic_after_offset = Rc::new(Cell::new(None));
    let raw = AlwaysPanicAfterOffsetMemory {
        inner: DefaultMemoryImpl::default(),
        panic_after_offset: Rc::clone(&panic_after_offset),
    };
    let manager = WideMemoryManager::init_with_bucket_size(raw.clone(), 2);
    let mem = manager.get(WideMemoryId::new(501));

    assert_eq!(mem.grow(1), 0);
    mem.write(0, b"stable");

    // Panic after BOTH the initial offset-4 write AND the rollback offset-4 restore.
    panic_after_offset.set(Some(4));
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = mem.grow(3);
    }))
    .is_err());
    panic_after_offset.set(None);

    let reloaded = WideMemoryManager::init_strict(raw.inner.clone())
        .expect("rollback must still restore size and owners when offset-4 restore panics");
    let reloaded_mem = reloaded.get(WideMemoryId::new(501));
    assert_eq!(reloaded_mem.size(), 1);
    let mut out = [0_u8; 6];
    reloaded_mem.read(0, &mut out);
    assert_eq!(&out, b"stable");
}

#[test]
fn wide_rejects_last_size_slot_overflow_and_last_owner_chunk_corruption() {
    let overflow_backing =
        build_wide_image(METADATA_PAGES, 0, 1, &[(MAX_MEMORY_ID, u64::MAX)], &[]);
    let err = match WideMemoryManager::init_strict(overflow_backing) {
        Ok(_) => panic!("expected size overflow error on last ID"),
        Err(err) => err,
    };
    assert!(matches!(
        err,
        MemoryManagerInitError::InvalidLayout(message) if message.contains("size overflows bytes")
    ));

    let corrupt_tail = build_wide_image(METADATA_PAGES, 0, 1, &[], &[(MAX_NUM_BUCKETS - 1, 0)]);
    let err = match WideMemoryManager::init_strict(corrupt_tail) {
        Ok(_) => panic!("expected unallocated bucket owner error on last bucket"),
        Err(err) => err,
    };
    assert!(matches!(
        err,
        MemoryManagerInitError::InvalidLayout(message)
            if message.contains("unallocated bucket has owner")
    ));
}

#[test]
fn wide_cross_bucket_writes_with_interleaved_owners_survive_reload() {
    let backing = DefaultMemoryImpl::default();
    let manager = WideMemoryManager::init_with_bucket_size(backing.clone(), 1);
    let a = manager.get(WideMemoryId::new(256));
    let b = manager.get(WideMemoryId::new(MAX_MEMORY_ID));

    // Interleave bucket allocations: A(bucket 0), B(bucket 1), A(bucket 2), B(bucket 3).
    assert_eq!(a.grow(1), 0);
    assert_eq!(b.grow(1), 0);
    assert_eq!(a.grow(1), 1);
    assert_eq!(b.grow(1), 1);

    // Write across bucket boundary on both memories.
    let cross_a: Vec<u8> = (0..128_u8).collect();
    let cross_b: Vec<u8> = (128..=255_u8).collect();
    let boundary_off = STABLE_PAGE_SIZE - 64;
    a.write(boundary_off, &cross_a);
    b.write(boundary_off, &cross_b);

    let reloaded = WideMemoryManager::init_strict(backing).expect("reload interleaved wide");
    let mut out_a = vec![0_u8; 128];
    let mut out_b = vec![0_u8; 128];
    reloaded
        .get(WideMemoryId::new(256))
        .read(boundary_off, &mut out_a);
    reloaded
        .get(WideMemoryId::new(MAX_MEMORY_ID))
        .read(boundary_off, &mut out_b);
    assert_eq!(out_a, cross_a);
    assert_eq!(out_b, cross_b);
}

#[test]
fn wide_reports_unsupported_version_even_on_single_page_image() {
    let backing = DefaultMemoryImpl::default();
    assert_eq!(Memory::grow(&backing, 1), 0);
    backing.write(0, &[b'M', b'G', b'W', 2, 0, 0, 1, 0]);

    let err = match WideMemoryManager::init_strict(backing) {
        Ok(_) => panic!("expected unsupported version error"),
        Err(err) => err,
    };
    assert!(matches!(
        err,
        MemoryManagerInitError::InvalidLayout(message) if message.contains("Unsupported version")
    ));
}

#[test]
fn wide_metadata_page_truncation_boundaries_with_zero_allocated_buckets() {
    for truncated_pages in [4_u64, 5_u64] {
        let backing = build_wide_image(truncated_pages, 0, 1, &[], &[]);
        let err = match WideMemoryManager::init_strict(backing) {
            Ok(_) => panic!("expected truncated error for {truncated_pages} pages"),
            Err(err) => err,
        };
        assert!(matches!(
            err,
            MemoryManagerInitError::InvalidLayout(message)
                if message.contains("backing memory truncated")
        ));
    }

    let valid_backing = build_wide_image(METADATA_PAGES, 0, 1, &[], &[]);
    assert!(WideMemoryManager::init_strict(valid_backing).is_ok());
}

#[test]
fn wide_rejects_reserved_owner_in_strict_and_non_strict_init() {
    let backing = build_wide_image(METADATA_PAGES + 1, 1, 1, &[(0, 1)], &[(0, 32_768)]);
    let err = match WideMemoryManager::init_strict(backing.clone()) {
        Ok(_) => panic!("expected reserved owner error"),
        Err(err) => err,
    };
    assert!(matches!(
        err,
        MemoryManagerInitError::InvalidLayout(message) if message.contains("reserved owner")
    ));

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = WideMemoryManager::init(backing);
    }))
    .is_err();
    assert!(panicked);
}

#[test]
#[should_panic(expected = "WideMemoryId must be in 0..=32767")]
fn wide_memory_id_rejects_reserved_value() {
    let _ = WideMemoryId::new(32_768);
}

#[derive(Clone)]
struct CountingMemory {
    inner: DefaultMemoryImpl,
    write_calls: Rc<Cell<usize>>,
    write_bytes: Rc<Cell<usize>>,
}

impl Memory for CountingMemory {
    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn grow(&self, pages: u64) -> i64 {
        self.inner.grow(pages)
    }

    fn read(&self, offset: u64, dst: &mut [u8]) {
        self.inner.read(offset, dst);
    }

    fn write(&self, offset: u64, src: &[u8]) {
        self.write_calls.set(self.write_calls.get() + 1);
        self.write_bytes.set(self.write_bytes.get() + src.len());
        self.inner.write(offset, src);
    }
}

#[test]
fn wide_grow_zero_is_noop_and_grow_uses_targeted_partial_writes() {
    let write_calls = Rc::new(Cell::new(0));
    let write_bytes = Rc::new(Cell::new(0));
    let raw = CountingMemory {
        inner: DefaultMemoryImpl::default(),
        write_calls: Rc::clone(&write_calls),
        write_bytes: Rc::clone(&write_bytes),
    };
    let manager = WideMemoryManager::init_with_bucket_size(raw, 4);
    let mem = manager.get(WideMemoryId::new(1024));

    // Reset counters after initialization.
    write_calls.set(0);
    write_bytes.set(0);

    // grow(0) must do zero writes.
    assert_eq!(mem.grow(0), 0);
    assert_eq!(write_calls.get(), 0);
    assert_eq!(write_bytes.get(), 0);

    // First bucket-allocating grow: 2B owner + 8B size + 2B allocated_buckets = 12 bytes total.
    assert_eq!(mem.grow(1), 0);
    assert_eq!(write_bytes.get(), 12);

    // In-bucket grow (1 -> 2 pages within 4-page bucket): only 8B size write!
    write_calls.set(0);
    write_bytes.set(0);
    assert_eq!(mem.grow(1), 1);
    assert_eq!(write_calls.get(), 1);
    assert_eq!(write_bytes.get(), 8);
}

#[derive(Clone, Default)]
struct SparseMemory {
    pages: Rc<RefCell<u64>>,
    chunks: Rc<RefCell<BTreeMap<u64, Vec<u8>>>>,
}

impl SparseMemory {
    const CHUNK_SIZE: u64 = 4096;
}

impl Memory for SparseMemory {
    fn size(&self) -> u64 {
        *self.pages.borrow()
    }

    fn grow(&self, pages: u64) -> i64 {
        let mut current = self.pages.borrow_mut();
        let prev = *current;
        let Some(next) = prev.checked_add(pages) else {
            return -1;
        };
        *current = next;
        prev as i64
    }

    fn read(&self, offset: u64, dst: &mut [u8]) {
        let chunks = self.chunks.borrow();
        let mut remaining = dst.len();
        let mut cursor = offset;
        let mut dst_off = 0;
        while remaining > 0 {
            let chunk_idx = cursor / Self::CHUNK_SIZE;
            let chunk_off = (cursor % Self::CHUNK_SIZE) as usize;
            let take = remaining.min(Self::CHUNK_SIZE as usize - chunk_off);
            if let Some(chunk) = chunks.get(&chunk_idx) {
                dst[dst_off..dst_off + take].copy_from_slice(&chunk[chunk_off..chunk_off + take]);
            } else {
                dst[dst_off..dst_off + take].fill(0);
            }
            cursor += take as u64;
            dst_off += take;
            remaining -= take;
        }
    }

    fn write(&self, offset: u64, src: &[u8]) {
        let mut chunks = self.chunks.borrow_mut();
        let mut remaining = src.len();
        let mut cursor = offset;
        let mut src_off = 0;
        while remaining > 0 {
            let chunk_idx = cursor / Self::CHUNK_SIZE;
            let chunk_off = (cursor % Self::CHUNK_SIZE) as usize;
            let take = remaining.min(Self::CHUNK_SIZE as usize - chunk_off);
            let chunk = chunks
                .entry(chunk_idx)
                .or_insert_with(|| vec![0_u8; Self::CHUNK_SIZE as usize]);
            chunk[chunk_off..chunk_off + take].copy_from_slice(&src[src_off..src_off + take]);
            cursor += take as u64;
            src_off += take;
            remaining -= take;
        }
    }
}

#[test]
fn wide_allocates_exact_32768th_bucket_and_rejects_32769th_without_side_effects() {
    let sparse = SparseMemory::default();
    let manager = WideMemoryManager::init_with_bucket_size(sparse.clone(), 1);

    // Allocate 32,767 buckets on ID 0, then the 32,768th bucket on ID 32,767.
    let first = manager.get(WideMemoryId::new(0));
    assert_eq!(first.grow(32_767), 0);

    let last = manager.get(WideMemoryId::new(MAX_MEMORY_ID));
    assert_eq!(last.grow(1), 0);
    last.write(0, b"LAST");

    let pages_at_limit = sparse.size();
    // 32,769th bucket must fail with -1 and leave state intact.
    assert_eq!(last.grow(1), -1);
    assert_eq!(last.size(), 1);
    assert_eq!(sparse.size(), pages_at_limit);

    // Reload from sparse backing and verify.
    let reloaded = WideMemoryManager::init_strict(sparse).expect("reload at max buckets");
    let mut out = [0_u8; 4];
    reloaded
        .get(WideMemoryId::new(MAX_MEMORY_ID))
        .read(0, &mut out);
    assert_eq!(&out, b"LAST");
}

#[test]
fn db_handle_works_with_wide_memory_manager() {
    let backing = DefaultMemoryImpl::default();
    let manager = WideMemoryManager::init_strict_with_bucket_size(backing, 4)
        .expect("init wide memory manager");
    let mem_a = manager.get(WideMemoryId::new(300));
    let mem_b = manager.get(WideMemoryId::new(MAX_MEMORY_ID));

    let db_a = DbHandle::init(mem_a).expect("init db_a on wide id 300");
    let db_b = DbHandle::init(mem_b).expect("init db_b on wide id 32767");

    db_a.update(|conn| {
        conn.execute_batch("CREATE TABLE t (v TEXT); INSERT INTO t VALUES ('from-300');")
    })
    .expect("write db_a");
    db_b.update(|conn| {
        conn.execute_batch("CREATE TABLE t (v TEXT); INSERT INTO t VALUES ('from-32767');")
    })
    .expect("write db_b");

    let val_a: String = db_a
        .query(|conn| conn.query_row("SELECT v FROM t", &[], |row| row.get(0)))
        .expect("read db_a");
    let val_b: String = db_b
        .query(|conn| conn.query_row("SELECT v FROM t", &[], |row| row.get(0)))
        .expect("read db_b");

    assert_eq!(val_a, "from-300");
    assert_eq!(val_b, "from-32767");
}

#[derive(Clone, Debug)]
enum WideOp {
    Grow {
        slot: usize,
        pages: u64,
    },
    Write {
        slot: usize,
        offset: u64,
        data: Vec<u8>,
    },
    Read {
        slot: usize,
        offset: u64,
        len: usize,
    },
}

fn wide_op_strategy() -> impl Strategy<Value = WideOp> {
    prop_oneof![
        (0usize..4, 0u64..=3).prop_map(|(slot, pages)| WideOp::Grow { slot, pages }),
        (
            0usize..4,
            0u64..(4 * STABLE_PAGE_SIZE),
            prop::collection::vec(any::<u8>(), 0..=128)
        )
            .prop_map(|(slot, offset, data)| WideOp::Write { slot, offset, data }),
        (0usize..4, 0u64..(4 * STABLE_PAGE_SIZE), 0usize..=128)
            .prop_map(|(slot, offset, len)| WideOp::Read { slot, offset, len }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn pbt_wide_memory_manager_matches_flat_byte_model_and_reloads(
        bucket_size in 1u16..=4,
        ops in prop::collection::vec(wide_op_strategy(), 1..60),
    ) {
        let ids = [0_u16, 1, 256, MAX_MEMORY_ID];
        let backing = DefaultMemoryImpl::default();
        let manager = WideMemoryManager::init_with_bucket_size(backing.clone(), bucket_size);
        let vms: Vec<_> = ids.iter().map(|&id| manager.get(WideMemoryId::new(id))).collect();
        let mut models: Vec<Vec<u8>> = vec![Vec::new(); ids.len()];

        for op in ops {
            match op {
                WideOp::Grow { slot, pages } => {
                    let prev = vms[slot].grow(pages);
                    let expected_prev = (models[slot].len() as u64 / STABLE_PAGE_SIZE) as i64;
                    prop_assert_eq!(prev, expected_prev);
                    let new_len = models[slot].len() + (pages * STABLE_PAGE_SIZE) as usize;
                    models[slot].resize(new_len, 0);
                }
                WideOp::Write { slot, offset, data } => {
                    let cap = models[slot].len() as u64;
                    if cap == 0 || data.is_empty() {
                        continue;
                    }
                    let off = offset % cap;
                    let len = data.len().min((cap - off) as usize);
                    vms[slot].write(off, &data[..len]);
                    models[slot][off as usize..off as usize + len].copy_from_slice(&data[..len]);
                }
                WideOp::Read { slot, offset, len } => {
                    let cap = models[slot].len() as u64;
                    if cap == 0 || len == 0 {
                        continue;
                    }
                    let off = offset % cap;
                    let actual_len = len.min((cap - off) as usize);
                    let mut buf = vec![0_u8; actual_len];
                    vms[slot].read(off, &mut buf);
                    prop_assert_eq!(&buf[..], &models[slot][off as usize..off as usize + actual_len]);
                }
            }
        }

        let reloaded = WideMemoryManager::init_strict(backing).expect("reload wide manager");
        for (slot, &id) in ids.iter().enumerate() {
            let vm = reloaded.get(WideMemoryId::new(id));
            prop_assert_eq!(vm.size() * STABLE_PAGE_SIZE, models[slot].len() as u64);
            if !models[slot].is_empty() {
                let mut buf = vec![0_u8; models[slot].len()];
                vm.read(0, &mut buf);
                prop_assert_eq!(&buf[..], &models[slot][..]);
            }
        }
    }

    #[test]
    fn pbt_bug_cross_format_init_and_strict_init_preserve_all_bytes(
        bucket_size in 1u16..=4,
        v1_id in 0u8..=254,
        wide_id in 0u16..=MAX_MEMORY_ID,
        pages in 1u64..=3,
    ) {
        let v1_backing = DefaultMemoryImpl::default();
        let v1_mgr = MemoryManager::init_with_bucket_size(v1_backing.clone(), bucket_size);
        prop_assert_eq!(v1_mgr.get(MemoryId::new(v1_id)).grow(pages), 0);
        let v1_before = snapshot_bytes(&v1_backing);

        prop_assert!(matches!(
            WideMemoryManager::init_strict(v1_backing.clone()),
            Err(MemoryManagerInitError::NonMemoryManagerLayout)
        ));
        let wide_panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = WideMemoryManager::init(v1_backing.clone());
        }))
        .is_err();
        prop_assert!(wide_panicked);
        prop_assert_eq!(snapshot_bytes(&v1_backing), v1_before);

        let wide_backing = DefaultMemoryImpl::default();
        let wide_mgr = WideMemoryManager::init_with_bucket_size(wide_backing.clone(), bucket_size);
        prop_assert_eq!(wide_mgr.get(WideMemoryId::new(wide_id)).grow(pages), 0);
        let wide_before = snapshot_bytes(&wide_backing);

        prop_assert!(matches!(
            MemoryManager::init_strict(wide_backing.clone()),
            Err(MemoryManagerInitError::NonMemoryManagerLayout)
        ));
        let v1_panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = MemoryManager::init(wide_backing.clone());
        }))
        .is_err();
        prop_assert!(v1_panicked);
        prop_assert_eq!(snapshot_bytes(&wide_backing), wide_before);
    }

    #[test]
    fn pbt_bug_version_check_precedes_truncation_check(
        version in 0u8..=255,
        pages in 1u64..=6,
    ) {
        let backing = DefaultMemoryImpl::default();
        prop_assert_eq!(Memory::grow(&backing, pages), 0);
        backing.write(0, &[b'M', b'G', b'W', version, 0, 0, 1, 0]);

        if version != WIDE_LAYOUT_VERSION {
            let err = WideMemoryManager::init_strict(backing).err().expect("must fail");
            prop_assert!(matches!(
                err,
                MemoryManagerInitError::InvalidLayout(m) if m.contains("Unsupported version")
            ));
        } else if pages < METADATA_PAGES {
            let err = WideMemoryManager::init_strict(backing).err().expect("must fail");
            prop_assert!(matches!(
                err,
                MemoryManagerInitError::InvalidLayout(m) if m.contains("backing memory truncated")
            ));
        }
    }

    #[test]
    fn pbt_bug_post_write_panic_rollback_leaves_strictly_reloadable_image(
        bucket_size in 1u16..=4,
        wide_id in 0u16..=MAX_MEMORY_ID,
        initial_pages in 1u64..=3,
        extra_pages in 1u64..=6,
        fail_kind in 0u8..3,
    ) {
        let panic_after_offset = Rc::new(Cell::new(None));
        let raw = PanicAfterWriteMemory {
            inner: DefaultMemoryImpl::default(),
            panic_after_offset: Rc::clone(&panic_after_offset),
        };
        let mgr = WideMemoryManager::init_with_bucket_size(raw.clone(), bucket_size);
        let vm = mgr.get(WideMemoryId::new(wide_id));
        prop_assert_eq!(vm.grow(initial_pages), 0);
        vm.write(0, b"keep");

        let old_buckets = initial_pages.div_ceil(u64::from(bucket_size));
        let new_buckets = (initial_pages + extra_pages).div_ceil(u64::from(bucket_size)) - old_buckets;
        let target_offset = match fail_kind {
            0 if new_buckets > 0 => HEADER_SIZE as u64 + old_buckets * 2,
            1 => HEADER_PREFIX_SIZE as u64 + u64::from(wide_id) * 8,
            _ if new_buckets > 0 => 4,
            _ => HEADER_PREFIX_SIZE as u64 + u64::from(wide_id) * 8,
        };

        panic_after_offset.set(Some(target_offset));
        let grow_panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = vm.grow(extra_pages);
        }))
        .is_err();
        prop_assert!(grow_panicked);

        prop_assert_eq!(vm.size(), initial_pages);
        let reloaded = WideMemoryManager::init_strict(raw.inner.clone()).expect("must reload");
        let rvm = reloaded.get(WideMemoryId::new(wide_id));
        prop_assert_eq!(rvm.size(), initial_pages);
        let mut out = [0_u8; 4];
        rvm.read(0, &mut out);
        prop_assert_eq!(&out, b"keep");
    }

    #[test]
    fn pbt_bug_capped_empty_backend_strict_init_fails_cleanly_and_retries(
        max_pages in 0u64..METADATA_PAGES,
        bucket_size in 1u16..=8,
    ) {
        let cap = Rc::new(Cell::new(max_pages));
        let raw = CappedMemory {
            inner: DefaultMemoryImpl::default(),
            max_pages: Rc::clone(&cap),
        };
        prop_assert!(WideMemoryManager::init_strict_with_bucket_size(raw.clone(), bucket_size).is_err());
        prop_assert_eq!(raw.size(), 0);

        cap.set(METADATA_PAGES + u64::from(bucket_size));
        let mgr = WideMemoryManager::init_strict_with_bucket_size(raw, bucket_size)
            .expect("retry after raising cap");
        prop_assert_eq!(mgr.get(WideMemoryId::new(0)).grow(1), 0);
    }

    #[test]
    fn pbt_bug_grow_zero_noop_and_exact_partial_write_bytes(
        bucket_size in 2u16..=8,
        wide_id in 0u16..=MAX_MEMORY_ID,
        new_buckets in 1u64..=4,
    ) {
        let write_calls = Rc::new(Cell::new(0));
        let write_bytes = Rc::new(Cell::new(0));
        let raw = CountingMemory {
            inner: DefaultMemoryImpl::default(),
            write_calls: Rc::clone(&write_calls),
            write_bytes: Rc::clone(&write_bytes),
        };
        let mgr = WideMemoryManager::init_with_bucket_size(raw, bucket_size);
        let vm = mgr.get(WideMemoryId::new(wide_id));

        write_calls.set(0);
        write_bytes.set(0);
        prop_assert_eq!(vm.grow(0), 0);
        prop_assert_eq!(write_calls.get(), 0);
        prop_assert_eq!(write_bytes.get(), 0);

        // Allocate `new_buckets` buckets in one batched owner write + 8B size + 2B allocated_buckets.
        let pages = (new_buckets - 1) * u64::from(bucket_size) + 1;
        prop_assert_eq!(vm.grow(pages), 0);
        prop_assert_eq!(write_calls.get(), 3);
        prop_assert_eq!(write_bytes.get(), (new_buckets as usize) * 2 + 8 + 2);

        // In-bucket grow (+1 page within same bucket): 1 write call, 8 bytes.
        write_calls.set(0);
        write_bytes.set(0);
        prop_assert_eq!(vm.grow(1), pages as i64);
        prop_assert_eq!(write_calls.get(), 1);
        prop_assert_eq!(write_bytes.get(), 8);
    }

    #[test]
    fn pbt_bug_wide_corruption_always_rejected(
        corruption in 0u8..5,
        wide_id in 0u16..=MAX_MEMORY_ID,
        reserved_owner in 32_768u16..=65_534,
        unalloc_bucket in 1usize..MAX_NUM_BUCKETS,
    ) {
        let backing = match corruption {
            0 => build_wide_image(METADATA_PAGES + 1, 1, 1, &[(wide_id, 1)], &[(0, reserved_owner)]),
            1 => build_wide_image(METADATA_PAGES + 1, 1, 1, &[(wide_id, 1)], &[(0, UNALLOCATED_BUCKET_MARKER)]),
            2 => build_wide_image(METADATA_PAGES + 1, 1, 1, &[(wide_id, 1)], &[(0, wide_id), (unalloc_bucket, wide_id)]),
            3 => build_wide_image(METADATA_PAGES, 0, 1, &[(wide_id, u64::MAX)], &[]),
            _ => build_wide_image(METADATA_PAGES, 1, 1, &[(wide_id, 1)], &[(0, wide_id)]),
        };
        prop_assert!(WideMemoryManager::init_strict(backing).is_err());
    }
}
