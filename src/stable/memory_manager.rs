//! Bundled V1 (`ic-stable-structures` 0.7 compatible) and opt-in Wide (`MGW` v1)
//! MemoryManager layouts.
//!
//! V1 keeps exact on-stable-memory compatibility with `ic-stable-structures` 0.7
//! (`MemoryId` `0..=254`). `WideMemoryManager` is an opt-in layout (`WideMemoryId`
//! `0..=32767`) using a distinct `MGW` magic so it never collides with V1 or
//! upstream layouts while returning the same `VirtualMemory<M>` (`DbMemory`).

use crate::config::STABLE_PAGE_SIZE;
use crate::stable::memory_layout::{
    write_growing, BucketCache, BucketId, LayoutSpec, MemoryLayoutKind, VirtualSegment,
    BUCKET_SIZE_IN_PAGES, HEADER_PREFIX_SIZE, V1_LAYOUT, WIDE_LAYOUT,
};
pub use crate::stable::memory_layout::{MemoryId, WideMemoryId};
use crate::stable::memory_manager_validation::{load_validated_layout, try_load_validated_layout};
use crate::stable::raw_memory::{Memory, MemoryBackendIdentity};
use std::cell::RefCell;
use std::rc::Rc;

const INIT_CHUNK_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MemoryIdentity {
    backend: MemoryBackendIdentity,
    layout: MemoryLayoutKind,
    id: u16,
}

#[derive(Clone)]
pub struct MemoryManager<M: Memory> {
    inner: Rc<RefCell<MemoryManagerInner<M>>>,
}

#[derive(Clone)]
pub struct WideMemoryManager<M: Memory> {
    inner: Rc<RefCell<MemoryManagerInner<M>>>,
}

#[derive(Debug, thiserror::Error)]
pub enum MemoryManagerInitError {
    #[error("bucket size must be greater than zero")]
    BucketSizeIsZero,
    #[error("non-empty memory does not contain a MemoryManager layout")]
    NonMemoryManagerLayout,
    #[error("{0}")]
    InvalidLayout(String),
}

impl<M: Memory> MemoryManager<M> {
    pub fn init(memory: M) -> Self {
        Self::init_with_bucket_size(memory, BUCKET_SIZE_IN_PAGES as u16)
    }

    pub fn init_strict(memory: M) -> Result<Self, MemoryManagerInitError> {
        Self::init_strict_with_bucket_size(memory, BUCKET_SIZE_IN_PAGES as u16)
    }

    pub fn init_with_bucket_size(memory: M, bucket_size_in_pages: u16) -> Self {
        if bucket_size_in_pages == 0 {
            panic!("bucket size must be greater than zero");
        }
        Self {
            inner: Rc::new(RefCell::new(MemoryManagerInner::init(
                memory,
                V1_LAYOUT,
                bucket_size_in_pages,
            ))),
        }
    }

    pub fn init_strict_with_bucket_size(
        memory: M,
        bucket_size_in_pages: u16,
    ) -> Result<Self, MemoryManagerInitError> {
        if bucket_size_in_pages == 0 {
            return Err(MemoryManagerInitError::BucketSizeIsZero);
        }
        Ok(Self {
            inner: Rc::new(RefCell::new(MemoryManagerInner::init_strict(
                memory,
                V1_LAYOUT,
                bucket_size_in_pages,
            )?)),
        })
    }

    pub fn get(&self, id: MemoryId) -> VirtualMemory<M> {
        VirtualMemory {
            id: u16::from(id.0),
            memory_manager: Rc::clone(&self.inner),
            cache: BucketCache::new(),
        }
    }
}

impl<M: Memory> WideMemoryManager<M> {
    pub fn init(memory: M) -> Self {
        Self::init_with_bucket_size(memory, BUCKET_SIZE_IN_PAGES as u16)
    }

    pub fn init_strict(memory: M) -> Result<Self, MemoryManagerInitError> {
        Self::init_strict_with_bucket_size(memory, BUCKET_SIZE_IN_PAGES as u16)
    }

    pub fn init_with_bucket_size(memory: M, bucket_size_in_pages: u16) -> Self {
        if bucket_size_in_pages == 0 {
            panic!("bucket size must be greater than zero");
        }
        Self {
            inner: Rc::new(RefCell::new(MemoryManagerInner::init(
                memory,
                WIDE_LAYOUT,
                bucket_size_in_pages,
            ))),
        }
    }

    pub fn init_strict_with_bucket_size(
        memory: M,
        bucket_size_in_pages: u16,
    ) -> Result<Self, MemoryManagerInitError> {
        if bucket_size_in_pages == 0 {
            return Err(MemoryManagerInitError::BucketSizeIsZero);
        }
        Ok(Self {
            inner: Rc::new(RefCell::new(MemoryManagerInner::init_strict(
                memory,
                WIDE_LAYOUT,
                bucket_size_in_pages,
            )?)),
        })
    }

    pub fn get(&self, id: WideMemoryId) -> VirtualMemory<M> {
        VirtualMemory {
            id: id.0,
            memory_manager: Rc::clone(&self.inner),
            cache: BucketCache::new(),
        }
    }
}

#[derive(Clone)]
pub struct VirtualMemory<M: Memory> {
    id: u16,
    memory_manager: Rc<RefCell<MemoryManagerInner<M>>>,
    cache: BucketCache,
}

impl<M: Memory> VirtualMemory<M> {
    pub(crate) fn identity(&self) -> MemoryIdentity {
        let inner = self.memory_manager.borrow();
        MemoryIdentity {
            backend: inner.memory.identity(),
            layout: inner.spec.kind,
            id: self.id,
        }
    }
}

impl<M: Memory> Memory for VirtualMemory<M> {
    fn size(&self) -> u64 {
        self.memory_manager.borrow().memory_size(self.id)
    }

    fn grow(&self, pages: u64) -> i64 {
        self.memory_manager.borrow_mut().grow(self.id, pages)
    }

    fn read(&self, offset: u64, dst: &mut [u8]) {
        self.memory_manager
            .borrow()
            .read(self.id, offset, dst, &self.cache);
    }

    unsafe fn read_unsafe(&self, offset: u64, dst: *mut u8, count: usize) {
        self.memory_manager
            .borrow()
            .read_unsafe(self.id, offset, dst, count, &self.cache);
    }

    fn write(&self, offset: u64, src: &[u8]) {
        self.memory_manager
            .borrow()
            .write(self.id, offset, src, &self.cache);
    }
}

#[derive(Clone)]
struct MemoryManagerInner<M: Memory> {
    spec: LayoutSpec,
    memory: M,
    allocated_buckets: u16,
    bucket_size_in_pages: u16,
    memory_sizes_in_pages: Vec<u64>,
    memory_buckets: Vec<Vec<BucketId>>,
}

impl<M: Memory> MemoryManagerInner<M> {
    fn init(memory: M, spec: LayoutSpec, bucket_size_in_pages: u16) -> Self {
        if memory.size() == 0 {
            return Self::new(memory, spec, bucket_size_in_pages);
        }

        let mut magic = [0_u8; 3];
        memory.read(0, &mut magic);
        if &magic == spec.magic {
            Self::load(memory, spec)
        } else if &magic == spec.other_magic() {
            panic!("incompatible MemoryManager layout magic on existing backing memory");
        } else {
            Self::new(memory, spec, bucket_size_in_pages)
        }
    }

    fn init_strict(
        memory: M,
        spec: LayoutSpec,
        bucket_size_in_pages: u16,
    ) -> Result<Self, MemoryManagerInitError> {
        if memory.size() == 0 {
            return Self::try_new(memory, spec, bucket_size_in_pages);
        }

        let mut magic = [0_u8; 3];
        memory.read(0, &mut magic);
        if &magic != spec.magic {
            return Err(MemoryManagerInitError::NonMemoryManagerLayout);
        }
        Self::try_load(memory, spec)
    }

    fn new(memory: M, spec: LayoutSpec, bucket_size_in_pages: u16) -> Self {
        Self::try_new(memory, spec, bucket_size_in_pages).unwrap_or_else(|error| panic!("{error}"))
    }

    fn try_new(
        memory: M,
        spec: LayoutSpec,
        bucket_size_in_pages: u16,
    ) -> Result<Self, MemoryManagerInitError> {
        let current_pages = memory.size();
        if current_pages < spec.buckets_offset_in_pages {
            let needed = spec.buckets_offset_in_pages - current_pages;
            if memory.grow(needed) < 0 {
                return Err(MemoryManagerInitError::InvalidLayout(
                    "backing memory grow failed".to_string(),
                ));
            }
        }
        let manager = Self {
            spec,
            memory,
            allocated_buckets: 0,
            bucket_size_in_pages,
            memory_sizes_in_pages: Vec::new(),
            memory_buckets: Vec::new(),
        };
        manager.initialize_backing_metadata();
        Ok(manager)
    }

    fn initialize_backing_metadata(&self) {
        let owner_size = usize::try_from(self.spec.owner_size).expect("owner size fits usize");
        let mut marker_chunk = [0_u8; INIT_CHUNK_BYTES];
        let mut marker_bytes = [0_u8; 2];
        let marker_len = self
            .spec
            .encode_owner(self.spec.unallocated_marker, &mut marker_bytes);
        for slot in marker_chunk.chunks_exact_mut(marker_len) {
            slot.copy_from_slice(&marker_bytes[..marker_len]);
        }

        let mut remaining_alloc_bytes = self.spec.bucket_allocations_size;
        let mut alloc_offset = self.spec.bucket_allocations_address(BucketId(0));
        while remaining_alloc_bytes > 0 {
            let chunk_len = usize::try_from(remaining_alloc_bytes.min(INIT_CHUNK_BYTES as u64))
                .expect("chunk length fits usize");
            let aligned_len = chunk_len - (chunk_len % owner_size);
            write_growing(&self.memory, alloc_offset, &marker_chunk[..aligned_len]);
            alloc_offset += aligned_len as u64;
            remaining_alloc_bytes -= aligned_len as u64;
        }

        let zero_chunk = [0_u8; INIT_CHUNK_BYTES];
        let mut remaining_size_bytes = self.spec.header_size - HEADER_PREFIX_SIZE;
        let mut size_offset = HEADER_PREFIX_SIZE;
        while remaining_size_bytes > 0 {
            let chunk_len = usize::try_from(remaining_size_bytes.min(INIT_CHUNK_BYTES as u64))
                .expect("chunk length fits usize");
            write_growing(&self.memory, size_offset, &zero_chunk[..chunk_len]);
            size_offset += chunk_len as u64;
            remaining_size_bytes -= chunk_len as u64;
        }

        // Write header fields after offset 4 first, then publish magic+version last.
        let mut header_tail = [0_u8; HEADER_PREFIX_SIZE as usize - 4];
        header_tail[0..2].copy_from_slice(&self.allocated_buckets.to_le_bytes());
        header_tail[2..4].copy_from_slice(&self.bucket_size_in_pages.to_le_bytes());
        write_growing(&self.memory, 4, &header_tail);

        let mut magic_and_version = [0_u8; 4];
        magic_and_version[0..3].copy_from_slice(self.spec.magic);
        magic_and_version[3] = self.spec.layout_version;
        write_growing(&self.memory, 0, &magic_and_version);
    }

    fn load(memory: M, spec: LayoutSpec) -> Self {
        let mut prefix = [0_u8; 8];
        memory.read(0, &mut prefix);
        assert_eq!(&prefix[0..3], spec.magic, "Bad magic.");
        assert_eq!(prefix[3], spec.layout_version, "Unsupported version.");
        let layout = load_validated_layout(&memory, spec, &prefix);
        Self::from_loaded(memory, spec, layout)
    }

    fn try_load(memory: M, spec: LayoutSpec) -> Result<Self, MemoryManagerInitError> {
        let mut prefix = [0_u8; 8];
        memory.read(0, &mut prefix);
        if &prefix[0..3] != spec.magic {
            return Err(MemoryManagerInitError::NonMemoryManagerLayout);
        }
        if prefix[3] != spec.layout_version {
            return Err(MemoryManagerInitError::InvalidLayout(
                "Unsupported version.".to_string(),
            ));
        }
        let layout = try_load_validated_layout(&memory, spec, &prefix)
            .map_err(|error| MemoryManagerInitError::InvalidLayout(error.to_string()))?;
        Ok(Self::from_loaded(memory, spec, layout))
    }

    fn from_loaded(
        memory: M,
        spec: LayoutSpec,
        layout: crate::stable::memory_manager_validation::LoadedMemoryManager,
    ) -> Self {
        Self {
            spec,
            memory,
            allocated_buckets: layout.allocated_buckets,
            bucket_size_in_pages: layout.bucket_size_in_pages,
            memory_sizes_in_pages: layout.memory_sizes_in_pages,
            memory_buckets: layout.memory_buckets,
        }
    }

    fn memory_size(&self, id: u16) -> u64 {
        self.memory_sizes_in_pages
            .get(usize::from(id))
            .copied()
            .unwrap_or(0)
    }

    fn ensure_slot(&mut self, id: u16) -> Result<(), ()> {
        let required_len = usize::from(id) + 1;
        if self.memory_sizes_in_pages.len() < required_len {
            let add = required_len - self.memory_sizes_in_pages.len();
            self.memory_sizes_in_pages
                .try_reserve(add)
                .map_err(|_| ())?;
            self.memory_buckets.try_reserve(add).map_err(|_| ())?;
            self.memory_sizes_in_pages.resize(required_len, 0);
            self.memory_buckets.resize_with(required_len, Vec::new);
        }
        Ok(())
    }

    fn grow(&mut self, id: u16, pages: u64) -> i64 {
        let old_size = self.memory_size(id);
        if pages == 0 {
            return old_size as i64;
        }
        let Some(new_size) = old_size.checked_add(pages) else {
            return -1;
        };
        let current_buckets = self.num_buckets_needed(old_size);
        let required_buckets = self.num_buckets_needed(new_size);
        let new_buckets = required_buckets - current_buckets;
        let Some(target_allocated_buckets) =
            new_buckets.checked_add(u64::from(self.allocated_buckets))
        else {
            return -1;
        };
        if target_allocated_buckets > self.spec.max_num_buckets {
            return -1;
        }
        let Ok(new_buckets_len) = usize::try_from(new_buckets) else {
            return -1;
        };
        if self.ensure_slot(id).is_err() {
            return -1;
        }
        let id_index = usize::from(id);
        let memory_bucket = &mut self.memory_buckets[id_index];
        if memory_bucket.try_reserve(new_buckets_len).is_err() {
            return -1;
        }
        let mut rollback_buckets = Vec::new();
        if rollback_buckets.try_reserve(new_buckets_len).is_err() {
            return -1;
        }

        let Some(data_pages) =
            u64::from(self.bucket_size_in_pages).checked_mul(target_allocated_buckets)
        else {
            return -1;
        };
        let Some(pages_needed) = self.spec.buckets_offset_in_pages.checked_add(data_pages) else {
            return -1;
        };
        let current_pages = self.memory.size();
        if pages_needed > current_pages {
            let previous = self.memory.grow(pages_needed - current_pages);
            if previous < 0 {
                return -1;
            }
        }

        let old_allocated = self.allocated_buckets;
        let target_allocated =
            u16::try_from(target_allocated_buckets).expect("allocated bucket count fits u16");
        let mut rollback = AllocationRollback {
            spec: self.spec,
            memory: &self.memory,
            id,
            old_allocated,
            old_size,
            buckets: rollback_buckets,
            size_written: false,
            allocated_written: false,
            committed: false,
        };
        let mut owner_bytes = [0_u8; 2];
        let owner_len = self.spec.encode_owner(id, &mut owner_bytes);
        let mut next_bucket = old_allocated;
        for _ in 0..new_buckets {
            let bucket = BucketId(next_bucket);
            rollback.buckets.push(bucket);
            write_growing(
                &self.memory,
                self.spec.bucket_allocations_address(bucket),
                &owner_bytes[..owner_len],
            );
            next_bucket = next_bucket
                .checked_add(1)
                .expect("allocated bucket count overflow");
        }

        rollback.size_written = true;
        write_growing(
            &self.memory,
            self.spec.memory_size_offset(id),
            &new_size.to_le_bytes(),
        );
        if new_buckets > 0 {
            rollback.allocated_written = true;
            write_growing(&self.memory, 4, &target_allocated.to_le_bytes());
        }

        // All persistent metadata writes succeeded; commit in-memory state infallibly.
        rollback.committed = true;
        let committed_buckets = std::mem::take(&mut rollback.buckets);
        drop(rollback);
        self.memory_buckets[id_index].extend(committed_buckets);
        self.allocated_buckets = target_allocated;
        self.memory_sizes_in_pages[id_index] = new_size;
        old_size as i64
    }

    fn read(&self, id: u16, offset: u64, dst: &mut [u8], cache: &BucketCache) {
        unsafe { self.read_unsafe(id, offset, dst.as_mut_ptr(), dst.len(), cache) }
    }

    unsafe fn read_unsafe(
        &self,
        id: u16,
        offset: u64,
        dst: *mut u8,
        count: usize,
        cache: &BucketCache,
    ) {
        if count == 0 {
            return;
        }
        self.assert_bounds(id, offset, count as u64, "read");
        if let Some(real) = cache.get(VirtualSegment::new(offset, count as u64)) {
            self.memory.read_unsafe(real, dst, count);
            return;
        }
        let mut bytes_read = 0_u64;
        self.for_each_bucket(id, offset, count as u64, cache, |address, len| {
            self.memory
                .read_unsafe(address, dst.add(bytes_read as usize), len as usize);
            bytes_read += len;
        });
    }

    fn write(&self, id: u16, offset: u64, src: &[u8], cache: &BucketCache) {
        if src.is_empty() {
            return;
        }
        self.assert_bounds(id, offset, src.len() as u64, "write");
        if let Some(real) = cache.get(VirtualSegment::new(offset, src.len() as u64)) {
            self.memory.write(real, src);
            return;
        }
        let mut written = 0_u64;
        self.for_each_bucket(id, offset, src.len() as u64, cache, |address, len| {
            self.memory
                .write(address, &src[written as usize..(written + len) as usize]);
            written += len;
        });
    }

    fn for_each_bucket(
        &self,
        id: u16,
        offset: u64,
        mut len: u64,
        cache: &BucketCache,
        mut f: impl FnMut(u64, u64),
    ) {
        let bucket_size = self.bucket_size_in_bytes();
        let buckets = self.memory_buckets[usize::from(id)].as_slice();
        let (mut bucket_idx, mut bucket_offset) = if bucket_size.is_power_of_two() {
            let shift = bucket_size.trailing_zeros();
            ((offset >> shift) as usize, offset & (bucket_size - 1))
        } else {
            ((offset / bucket_size) as usize, offset % bucket_size)
        };
        while len > 0 {
            let bucket = buckets.get(bucket_idx).expect("bucket idx out of bounds");
            let bucket_address = self.bucket_address(*bucket);
            let segment_len = (bucket_size - bucket_offset).min(len);
            cache.store(
                VirtualSegment::new(bucket_idx as u64 * bucket_size, bucket_size),
                bucket_address,
            );
            f(bucket_address + bucket_offset, segment_len);
            len -= segment_len;
            bucket_idx += 1;
            bucket_offset = 0;
        }
    }

    fn assert_bounds(&self, id: u16, offset: u64, len: u64, operation: &str) {
        let end = offset
            .checked_add(len)
            .unwrap_or_else(|| panic!("MemoryId({id}): {operation} out of bounds"));
        let capacity = self
            .memory_size(id)
            .checked_mul(STABLE_PAGE_SIZE)
            .unwrap_or_else(|| panic!("MemoryId({id}): {operation} out of bounds"));
        assert!(end <= capacity, "MemoryId({id}): {operation} out of bounds");
    }

    fn bucket_size_in_bytes(&self) -> u64 {
        u64::from(self.bucket_size_in_pages) * STABLE_PAGE_SIZE
    }

    fn num_buckets_needed(&self, pages: u64) -> u64 {
        pages.div_ceil(u64::from(self.bucket_size_in_pages))
    }

    fn bucket_address(&self, id: BucketId) -> u64 {
        self.spec.buckets_offset_in_bytes() + self.bucket_size_in_bytes() * u64::from(id.0)
    }
}

struct AllocationRollback<'memory, M: Memory> {
    spec: LayoutSpec,
    memory: &'memory M,
    id: u16,
    old_allocated: u16,
    old_size: u64,
    buckets: Vec<BucketId>,
    size_written: bool,
    allocated_written: bool,
    committed: bool,
}

impl<M: Memory> Drop for AllocationRollback<'_, M> {
    fn drop(&mut self) {
        if self.committed || !std::thread::panicking() {
            return;
        }
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if self.allocated_written {
                write_growing(self.memory, 4, &self.old_allocated.to_le_bytes());
            }
            if self.size_written {
                write_growing(
                    self.memory,
                    self.spec.memory_size_offset(self.id),
                    &self.old_size.to_le_bytes(),
                );
            }
            let mut marker_bytes = [0_u8; 2];
            let marker_len = self
                .spec
                .encode_owner(self.spec.unallocated_marker, &mut marker_bytes);
            for bucket in self.buckets.iter().copied() {
                write_growing(
                    self.memory,
                    self.spec.bucket_allocations_address(bucket),
                    &marker_bytes[..marker_len],
                );
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stable::raw_memory::VectorMemory;
    use std::cell::Cell;

    #[derive(Clone)]
    struct FailHeaderWriteMemory {
        inner: VectorMemory,
        fail_header_write: Rc<Cell<bool>>,
    }

    impl Memory for FailHeaderWriteMemory {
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
            if offset == 4 && self.fail_header_write.replace(false) {
                panic!("injected header write failure");
            }
            self.inner.write(offset, src);
        }
    }

    #[test]
    fn grow_rolls_back_virtual_size_on_header_write_panic() {
        let fail_header_write = Rc::new(Cell::new(false));
        let raw = FailHeaderWriteMemory {
            inner: VectorMemory::default(),
            fail_header_write: Rc::clone(&fail_header_write),
        };
        let manager = MemoryManager::init_with_bucket_size(raw, 2);
        let mem = manager.get(MemoryId::new(1));

        assert_eq!(mem.grow(1), 0);
        assert_eq!(mem.size(), 1);

        fail_header_write.set(true);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = mem.grow(3);
        }))
        .is_err();
        assert!(panicked, "expected injected header write panic");

        // Virtual size must be restored so bounds checks cannot outlive rolled-back buckets.
        assert_eq!(mem.size(), 1);

        assert_eq!(mem.grow(3), 1);
        assert_eq!(mem.size(), 4);

        let payload = [0x5A_u8; 16];
        mem.write(3 * STABLE_PAGE_SIZE, &payload);
        let mut out = [0_u8; 16];
        mem.read(3 * STABLE_PAGE_SIZE, &mut out);
        assert_eq!(out, payload);
    }
}
