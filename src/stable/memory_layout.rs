//! Shared constants and helpers for the V1 (`ic-stable-structures` 0.7) and
//! opt-in Wide (`MGW` v1) MemoryManager layouts.
//!
//! Kept separate so the manager stays small and both byte formats remain
//! visible in one place.

use crate::config::STABLE_PAGE_SIZE;
use crate::stable::raw_memory::Memory;
use std::cell::Cell;

pub(super) const MAGIC: &[u8; 3] = b"MGR";
pub(super) const LAYOUT_VERSION: u8 = 1;
pub(super) const MAX_NUM_MEMORIES: u8 = 255;
pub(super) const MAX_NUM_BUCKETS: u64 = 32_768;
pub(super) const BUCKET_SIZE_IN_PAGES: u64 = 128;
pub(super) const UNALLOCATED_BUCKET_MARKER: u8 = MAX_NUM_MEMORIES;
pub(super) const BUCKETS_OFFSET_IN_PAGES: u64 = 1;
pub(super) const HEADER_RESERVED_BYTES: usize = 32;
pub(super) const HEADER_PREFIX_SIZE: u64 = 3 + 1 + 2 + 2 + HEADER_RESERVED_BYTES as u64;
pub(super) const HEADER_SIZE: u64 = HEADER_PREFIX_SIZE + 255 * 8;

pub(super) const WIDE_MAGIC: &[u8; 3] = b"MGW";
pub(super) const WIDE_LAYOUT_VERSION: u8 = 1;
pub(super) const WIDE_MAX_MEMORY_ID: u16 = 32_767;
pub(super) const WIDE_MAX_NUM_MEMORIES: usize = 32_768;
pub(super) const WIDE_UNALLOCATED_BUCKET_MARKER: u16 = u16::MAX;
pub(super) const WIDE_HEADER_SIZE: u64 = HEADER_PREFIX_SIZE + (WIDE_MAX_NUM_MEMORIES as u64) * 8;
pub(super) const WIDE_BUCKET_ALLOCATIONS_SIZE: u64 = MAX_NUM_BUCKETS * 2;
pub(super) const WIDE_BUCKETS_OFFSET_IN_PAGES: u64 =
    (WIDE_HEADER_SIZE + WIDE_BUCKET_ALLOCATIONS_SIZE).div_ceil(STABLE_PAGE_SIZE);

const FILL_CHUNK_BYTES: usize = 16_384;
const ZERO_FILL_CHUNK: [u8; FILL_CHUNK_BYTES] = [0x00; FILL_CHUNK_BYTES];
const UNALLOCATED_FILL_CHUNK: [u8; FILL_CHUNK_BYTES] = [0xFF; FILL_CHUNK_BYTES];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MemoryLayoutKind {
    V1,
    Wide,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct LayoutSpec {
    pub(super) kind: MemoryLayoutKind,
    pub(super) magic: &'static [u8; 3],
    pub(super) layout_version: u8,
    pub(super) max_num_memories: usize,
    pub(super) max_num_buckets: u64,
    pub(super) owner_size: u64,
    pub(super) unallocated_marker: u16,
    pub(super) header_size: u64,
    pub(super) bucket_allocations_size: u64,
    pub(super) buckets_offset_in_pages: u64,
}

pub(super) const V1_LAYOUT: LayoutSpec = LayoutSpec {
    kind: MemoryLayoutKind::V1,
    magic: MAGIC,
    layout_version: LAYOUT_VERSION,
    max_num_memories: MAX_NUM_MEMORIES as usize,
    max_num_buckets: MAX_NUM_BUCKETS,
    owner_size: 1,
    unallocated_marker: UNALLOCATED_BUCKET_MARKER as u16,
    header_size: HEADER_SIZE,
    bucket_allocations_size: MAX_NUM_BUCKETS,
    buckets_offset_in_pages: BUCKETS_OFFSET_IN_PAGES,
};

pub(super) const WIDE_LAYOUT: LayoutSpec = LayoutSpec {
    kind: MemoryLayoutKind::Wide,
    magic: WIDE_MAGIC,
    layout_version: WIDE_LAYOUT_VERSION,
    max_num_memories: WIDE_MAX_NUM_MEMORIES,
    max_num_buckets: MAX_NUM_BUCKETS,
    owner_size: 2,
    unallocated_marker: WIDE_UNALLOCATED_BUCKET_MARKER,
    header_size: WIDE_HEADER_SIZE,
    bucket_allocations_size: WIDE_BUCKET_ALLOCATIONS_SIZE,
    buckets_offset_in_pages: WIDE_BUCKETS_OFFSET_IN_PAGES,
};

impl LayoutSpec {
    pub(super) const fn other_magic(self) -> &'static [u8; 3] {
        match self.kind {
            MemoryLayoutKind::V1 => WIDE_MAGIC,
            MemoryLayoutKind::Wide => MAGIC,
        }
    }

    pub(super) const fn buckets_offset_in_bytes(self) -> u64 {
        self.buckets_offset_in_pages * STABLE_PAGE_SIZE
    }

    pub(super) const fn memory_size_offset(self, id: u16) -> u64 {
        HEADER_PREFIX_SIZE + (id as u64) * 8
    }

    pub(super) const fn bucket_allocations_address(self, id: BucketId) -> u64 {
        self.header_size + (id.0 as u64) * self.owner_size
    }

    pub(super) fn encode_owner(self, owner: u16, dst: &mut [u8; 2]) -> usize {
        if self.owner_size == 1 {
            dst[0] = u8::try_from(owner).expect("v1 bucket owner fits u8");
            1
        } else {
            *dst = owner.to_le_bytes();
            2
        }
    }

    pub(super) fn decode_owner(self, bytes: &[u8]) -> u16 {
        if self.owner_size == 1 {
            u16::from(bytes[0])
        } else {
            u16::from_le_bytes(
                bytes
                    .try_into()
                    .expect("wide bucket owner field has 2 bytes"),
            )
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct MemoryId(pub(super) u8);

impl MemoryId {
    pub const fn new(id: u8) -> Self {
        assert!(id != UNALLOCATED_BUCKET_MARKER);
        Self(id)
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct WideMemoryId(pub(super) u16);

impl WideMemoryId {
    pub const fn new(id: u16) -> Self {
        assert!(
            id <= WIDE_MAX_MEMORY_ID,
            "WideMemoryId must be in 0..=32767"
        );
        Self(id)
    }

    pub const fn get(self) -> u16 {
        self.0
    }
}

#[derive(Clone, Copy)]
pub(super) struct BucketId(pub(super) u16);

#[derive(Clone, Copy)]
pub(super) struct VirtualSegment {
    address: u64,
    length: u64,
}

impl VirtualSegment {
    pub(super) fn new(address: u64, length: u64) -> Self {
        Self { address, length }
    }

    fn contains(self, other: Self) -> bool {
        virtual_segment_contains(self.address, self.length, other.address, other.length)
    }

    fn address(self) -> u64 {
        self.address
    }
}

#[derive(Clone)]
pub(super) struct BucketCache {
    bucket: Cell<VirtualSegment>,
    real_address: Cell<u64>,
}

impl BucketCache {
    pub(super) fn new() -> Self {
        Self {
            bucket: Cell::new(VirtualSegment::new(0, 0)),
            real_address: Cell::new(0),
        }
    }

    pub(super) fn get(&self, segment: VirtualSegment) -> Option<u64> {
        let bucket = self.bucket.get();
        bucket
            .contains(segment)
            .then(|| self.real_address.get() + (segment.address() - bucket.address()))
    }

    pub(super) fn store(&self, bucket: VirtualSegment, real_address: u64) {
        self.bucket.set(bucket);
        self.real_address.set(real_address);
    }
}

pub(super) fn virtual_segment_contains(
    address: u64,
    length: u64,
    other_address: u64,
    other_length: u64,
) -> bool {
    if length > u64::MAX - address {
        return false;
    }
    if other_length > u64::MAX - other_address {
        return false;
    }
    let end = address + length;
    let other_end = other_address + other_length;
    address <= other_address && other_end <= end
}

pub(super) fn write_growing<M: Memory>(memory: &M, offset: u64, bytes: &[u8]) {
    let end = offset
        .checked_add(bytes.len() as u64)
        .expect("offset overflow");
    let size_bytes = memory
        .size()
        .checked_mul(STABLE_PAGE_SIZE)
        .expect("memory size overflow");
    if end > size_bytes {
        let pages = (end - size_bytes).div_ceil(STABLE_PAGE_SIZE);
        assert!(memory.grow(pages) >= 0, "stable memory grow failed");
    }
    memory.write(offset, bytes);
}

pub(super) fn write_fill_bytes<M: Memory>(
    memory: &M,
    mut offset: u64,
    mut len: u64,
    fill_ff: bool,
) {
    let chunk = if fill_ff {
        &UNALLOCATED_FILL_CHUNK
    } else {
        &ZERO_FILL_CHUNK
    };
    while len > 0 {
        let take = usize::try_from(len.min(FILL_CHUNK_BYTES as u64)).expect("chunk fits usize");
        write_growing(memory, offset, &chunk[..take]);
        offset += take as u64;
        len -= take as u64;
    }
}

pub(super) fn write_contiguous_owners<M: Memory>(
    memory: &M,
    spec: LayoutSpec,
    start_bucket: u16,
    count: u16,
    owner: u16,
) {
    if count == 0 {
        return;
    }
    let mut owner_bytes = [0_u8; 2];
    let owner_len = spec.encode_owner(owner, &mut owner_bytes);
    let mut batch = [0_u8; 4096];
    let max_entries = batch.len() / owner_len;
    let first_batch = usize::from(count).min(max_entries);
    for slot in batch[..first_batch * owner_len].chunks_exact_mut(owner_len) {
        slot.copy_from_slice(&owner_bytes[..owner_len]);
    }
    let mut remaining = usize::from(count);
    let mut bucket = start_bucket;
    while remaining > 0 {
        let take = remaining.min(max_entries);
        write_growing(
            memory,
            spec.bucket_allocations_address(BucketId(bucket)),
            &batch[..take * owner_len],
        );
        bucket = bucket.wrapping_add(take as u16);
        remaining -= take;
    }
}

pub(super) fn read_u64(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().expect("u64 field has 8 bytes"))
}

#[cfg(test)]
mod tests {
    use super::{virtual_segment_contains, BucketCache, VirtualSegment};

    #[test]
    fn virtual_segment_contains_rejects_overflowing_ranges() {
        let segment = VirtualSegment::new(100, 50);

        assert!(segment.contains(VirtualSegment::new(120, 10)));
        assert!(!segment.contains(VirtualSegment::new(u64::MAX - 4, 8)));
        assert!(
            !VirtualSegment::new(u64::MAX - 4, 8).contains(VirtualSegment::new(u64::MAX - 3, 1))
        );
        assert_eq!(
            segment.contains(VirtualSegment::new(120, 10)),
            virtual_segment_contains(100, 50, 120, 10)
        );
    }

    #[test]
    fn bucket_cache_rejects_overflowing_segment_hit() {
        let cache = BucketCache::new();

        cache.store(VirtualSegment::new(0, 128), 1_000);

        assert_eq!(cache.get(VirtualSegment::new(8, 8)), Some(1_008));
        assert_eq!(cache.get(VirtualSegment::new(u64::MAX - 4, 8)), None);
    }
}
