//! `MemoryManager` and `WideMemoryManager` load-time consistency checks.
//!
//! Corrupt or unsupported images are rejected before they can become in-memory
//! state. Metadata is streamed in small fixed chunks and stored lazily up to
//! the highest active memory ID so wide layouts do not eagerly allocate full
//! 32,768-slot tables on heap.

use crate::config::STABLE_PAGE_SIZE;
use crate::stable::memory_layout::{read_u64, BucketId, LayoutSpec, HEADER_PREFIX_SIZE};
use crate::stable::raw_memory::Memory;

const STREAM_CHUNK_BYTES: usize = 16_384;
const STREAM_CHUNK_U64S: usize = STREAM_CHUNK_BYTES / 8;

pub(super) struct LoadedMemoryManager {
    pub(super) allocated_buckets: u16,
    pub(super) bucket_size_in_pages: u16,
    pub(super) memory_sizes_in_pages: Vec<u64>,
    pub(super) memory_buckets: Vec<Vec<BucketId>>,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum MemoryManagerLayoutError {
    #[error("invalid memory manager header: allocated buckets exceeds maximum")]
    AllocatedBucketsExceedsMaximum,
    #[error("invalid memory manager header: bucket size is zero")]
    BucketSizeIsZero,
    #[error("invalid memory manager header: bucket range overflows")]
    BucketRangeOverflows,
    #[error("invalid memory manager layout: backing memory truncated")]
    BackingMemoryTruncated,
    #[error("invalid memory manager header: memory {0} size overflows bytes")]
    MemorySizeOverflowsBytes(usize),
    #[error("invalid memory manager allocation table: allocated bucket has no owner")]
    AllocatedBucketHasNoOwner,
    #[error("invalid memory manager allocation table: allocated bucket has reserved owner {0}")]
    AllocatedBucketHasReservedOwner(u16),
    #[error("invalid memory manager allocation table: unallocated bucket has owner")]
    UnallocatedBucketHasOwner,
    #[error("invalid memory manager layout: memory {0} size and buckets mismatch")]
    MemorySizeAndBucketsMismatch(usize),
}

pub(super) fn load_validated_layout<M: Memory>(
    memory: &M,
    spec: LayoutSpec,
    prefix: &[u8; 8],
) -> LoadedMemoryManager {
    try_load_validated_layout(memory, spec, prefix).unwrap_or_else(|error| panic!("{error}"))
}

pub(super) fn try_load_validated_layout<M: Memory>(
    memory: &M,
    spec: LayoutSpec,
    prefix: &[u8; 8],
) -> Result<LoadedMemoryManager, MemoryManagerLayoutError> {
    let allocated_buckets = u16::from_le_bytes([prefix[4], prefix[5]]);
    let bucket_size_in_pages = u16::from_le_bytes([prefix[6], prefix[7]]);
    if u64::from(allocated_buckets) > spec.max_num_buckets {
        return Err(MemoryManagerLayoutError::AllocatedBucketsExceedsMaximum);
    }
    if bucket_size_in_pages == 0 {
        return Err(MemoryManagerLayoutError::BucketSizeIsZero);
    }

    validate_metadata_pages_present(memory, spec)?;
    let (mut memory_sizes_in_pages, mut memory_buckets) =
        read_and_validate_memory_sizes(memory, spec)?;
    read_validated_buckets(memory, spec, allocated_buckets, &mut memory_buckets)?;
    if memory_sizes_in_pages.len() < memory_buckets.len() {
        memory_sizes_in_pages.resize(memory_buckets.len(), 0);
    }
    if memory_buckets.len() < memory_sizes_in_pages.len() {
        memory_buckets.resize_with(memory_sizes_in_pages.len(), Vec::new);
    }
    validate_bucket_counts(
        bucket_size_in_pages,
        &memory_sizes_in_pages,
        &memory_buckets,
    )?;
    validate_backing_memory_size(memory, spec, allocated_buckets, bucket_size_in_pages)?;

    Ok(LoadedMemoryManager {
        allocated_buckets,
        bucket_size_in_pages,
        memory_sizes_in_pages,
        memory_buckets,
    })
}

fn validate_metadata_pages_present<M: Memory>(
    memory: &M,
    spec: LayoutSpec,
) -> Result<(), MemoryManagerLayoutError> {
    if memory.size() < spec.buckets_offset_in_pages {
        return Err(MemoryManagerLayoutError::BackingMemoryTruncated);
    }
    Ok(())
}

fn validate_backing_memory_size<M: Memory>(
    memory: &M,
    spec: LayoutSpec,
    allocated_buckets: u16,
    bucket_size_in_pages: u16,
) -> Result<(), MemoryManagerLayoutError> {
    let required_data_pages = u64::from(bucket_size_in_pages)
        .checked_mul(u64::from(allocated_buckets))
        .ok_or(MemoryManagerLayoutError::BucketRangeOverflows)?;
    let required_pages = spec
        .buckets_offset_in_pages
        .checked_add(required_data_pages)
        .ok_or(MemoryManagerLayoutError::BucketRangeOverflows)?;
    if memory.size() < required_pages {
        return Err(MemoryManagerLayoutError::BackingMemoryTruncated);
    }
    Ok(())
}

fn read_and_validate_memory_sizes<M: Memory>(
    memory: &M,
    spec: LayoutSpec,
) -> Result<(Vec<u64>, Vec<Vec<BucketId>>), MemoryManagerLayoutError> {
    let mut sizes = Vec::new();
    let mut buf = [0_u8; STREAM_CHUNK_BYTES];
    let mut id = 0_usize;
    while id < spec.max_num_memories {
        let count = (spec.max_num_memories - id).min(STREAM_CHUNK_U64S);
        let byte_len = count * 8;
        let offset = HEADER_PREFIX_SIZE + (id as u64) * 8;
        memory.read(offset, &mut buf[..byte_len]);
        for (i, chunk) in buf[..byte_len].chunks_exact(8).enumerate() {
            let pages = read_u64(chunk);
            if pages != 0 {
                let current_id = id + i;
                if pages.checked_mul(STABLE_PAGE_SIZE).is_none() {
                    return Err(MemoryManagerLayoutError::MemorySizeOverflowsBytes(
                        current_id,
                    ));
                }
                if sizes.len() <= current_id {
                    sizes.resize(current_id + 1, 0);
                }
                sizes[current_id] = pages;
            }
        }
        id += count;
    }
    let buckets = vec![Vec::new(); sizes.len()];
    Ok((sizes, buckets))
}

fn read_validated_buckets<M: Memory>(
    memory: &M,
    spec: LayoutSpec,
    allocated_buckets: u16,
    memory_buckets: &mut Vec<Vec<BucketId>>,
) -> Result<(), MemoryManagerLayoutError> {
    let owner_size = usize::try_from(spec.owner_size).expect("owner size fits usize");
    let entries_per_chunk = STREAM_CHUNK_BYTES / owner_size;
    let total_buckets = usize::try_from(spec.max_num_buckets).expect("max buckets fits usize");
    let allocated = usize::from(allocated_buckets);
    let mut buf = [0_u8; STREAM_CHUNK_BYTES];

    let mut bucket = 0_usize;
    while bucket < total_buckets {
        let count = (total_buckets - bucket).min(entries_per_chunk);
        let byte_len = count * owner_size;
        let offset = spec.bucket_allocations_address(BucketId(
            u16::try_from(bucket).expect("bucket index fits u16"),
        ));
        memory.read(offset, &mut buf[..byte_len]);

        let alloc_in_chunk = allocated.saturating_sub(bucket).min(count);
        for (i, owner_bytes) in buf[..alloc_in_chunk * owner_size]
            .chunks_exact(owner_size)
            .enumerate()
        {
            let owner = spec.decode_owner(owner_bytes);
            if owner == spec.unallocated_marker {
                return Err(MemoryManagerLayoutError::AllocatedBucketHasNoOwner);
            }
            let owner_index = usize::from(owner);
            if owner_index >= spec.max_num_memories {
                return Err(MemoryManagerLayoutError::AllocatedBucketHasReservedOwner(
                    owner,
                ));
            }
            if memory_buckets.len() <= owner_index {
                memory_buckets.resize_with(owner_index + 1, Vec::new);
            }
            memory_buckets[owner_index].push(BucketId(
                u16::try_from(bucket + i).expect("bucket index fits u16"),
            ));
        }

        // Fast-path validate the unallocated tail: both V1 (0xFF) and Wide (0xFFFF)
        // fill every byte with 0xFF, so 8-byte words must equal u64::MAX.
        let tail = &buf[alloc_in_chunk * owner_size..byte_len];
        let words = tail.chunks_exact(8);
        let rem = words.remainder();
        for word in words {
            if u64::from_ne_bytes(word.try_into().expect("8-byte word")) != u64::MAX {
                return Err(MemoryManagerLayoutError::UnallocatedBucketHasOwner);
            }
        }
        if rem.iter().any(|&b| b != 0xFF) {
            return Err(MemoryManagerLayoutError::UnallocatedBucketHasOwner);
        }

        bucket += count;
    }
    Ok(())
}

fn validate_bucket_counts(
    bucket_size_in_pages: u16,
    memory_sizes_in_pages: &[u64],
    memory_buckets: &[Vec<BucketId>],
) -> Result<(), MemoryManagerLayoutError> {
    let bucket_size = u64::from(bucket_size_in_pages);
    for (id, size) in memory_sizes_in_pages.iter().enumerate() {
        let expected = size.div_ceil(bucket_size);
        if expected != memory_buckets[id].len() as u64 {
            return Err(MemoryManagerLayoutError::MemorySizeAndBucketsMismatch(id));
        }
    }
    Ok(())
}
