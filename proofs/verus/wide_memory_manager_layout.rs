//! Verus model for the opt-in Wide (`MGW` v1) MemoryManager layout.
//!
//! Verifies that the Wide layout's header + 2-byte owner allocation table fit
//! strictly before bucket 0 (`6` pages = `393_216` bytes), that reserved owner
//! values (`32_768..=65_534`) and the unallocated marker (`65_535`) are
//! disjoint from valid `WideMemoryId` values (`0..=32_767`), and that bucket
//! counts and byte addresses never overflow their implementation integer types.

use vstd::prelude::*;

verus! {

spec fn wasm_page_size() -> nat {
    65_536
}

spec fn header_prefix_size() -> nat {
    40
}

spec fn wide_max_num_memories() -> nat {
    32_768
}

spec fn wide_max_memory_id() -> nat {
    32_767
}

spec fn wide_max_num_buckets() -> nat {
    32_768
}

spec fn wide_owner_size() -> nat {
    2
}

spec fn wide_unallocated_marker() -> nat {
    65_535
}

spec fn wide_header_size() -> nat {
    header_prefix_size() + wide_max_num_memories() * 8
}

spec fn wide_bucket_allocations_size() -> nat {
    wide_max_num_buckets() * wide_owner_size()
}

spec fn wide_bucket_allocations_end() -> nat {
    wide_header_size() + wide_bucket_allocations_size()
}

spec fn wide_buckets_offset_in_pages() -> nat {
    6
}

spec fn wide_buckets_offset_in_bytes() -> nat {
    wide_buckets_offset_in_pages() * wasm_page_size()
}

spec fn u16_max() -> nat {
    65_535
}

spec fn i64_max() -> nat {
    9_223_372_036_854_775_807
}

spec fn u64_max() -> nat {
    18_446_744_073_709_551_615
}

spec fn wide_bucket_address(bucket_id: nat, bucket_size_in_pages: nat) -> nat {
    wide_buckets_offset_in_bytes() + bucket_size_in_pages * wasm_page_size() * bucket_id
}

spec fn wide_pages_needed(target_buckets: nat, bucket_size_in_pages: nat) -> nat {
    wide_buckets_offset_in_pages() + bucket_size_in_pages * target_buckets
}

proof fn wide_header_and_owner_table_fit_before_bucket_zero()
    ensures
        wide_header_size() == 262_184,
        wide_bucket_allocations_size() == 65_536,
        wide_bucket_allocations_end() == 327_720,
        wide_bucket_allocations_end() <= wide_buckets_offset_in_bytes(),
        wide_bucket_allocations_end() > (wide_buckets_offset_in_pages() - 1) * wasm_page_size(),
{
}

proof fn wide_valid_ids_disjoint_from_reserved_and_marker(id: nat)
    requires
        id <= wide_max_memory_id(),
    ensures
        id < wide_max_num_memories(),
        id != wide_unallocated_marker(),
        id <= u16_max(),
{
}

proof fn wide_max_allocated_buckets_fits_u16()
    ensures
        wide_max_num_buckets() <= u16_max(),
        wide_max_num_buckets() - 1 == 32_767,
{
}

proof fn wide_pages_needed_fit_u64(target_buckets: nat, bucket_size_in_pages: nat)
    by (nonlinear_arith)
    requires
        target_buckets <= wide_max_num_buckets(),
        0 < bucket_size_in_pages <= u16_max(),
    ensures
        wide_pages_needed(target_buckets, bucket_size_in_pages) < u64_max(),
{
}

proof fn wide_pages_needed_bytes_fit_u64(target_buckets: nat, bucket_size_in_pages: nat)
    by (nonlinear_arith)
    requires
        target_buckets <= wide_max_num_buckets(),
        0 < bucket_size_in_pages <= u16_max(),
    ensures
        wide_pages_needed(target_buckets, bucket_size_in_pages) * wasm_page_size() < u64_max(),
{
}

proof fn wide_bucket_address_fits_u64(bucket_id: nat, bucket_size_in_pages: nat)
    by (nonlinear_arith)
    requires
        bucket_id < wide_max_num_buckets(),
        0 < bucket_size_in_pages <= u16_max(),
    ensures
        wide_bucket_address(bucket_id, bucket_size_in_pages) < u64_max(),
{
}

proof fn unallocated_marker_all_0xff_bytes()
    ensures
        wide_unallocated_marker() == 0xFF * 256 + 0xFF,
{
}

proof fn valid_memory_size_fits_i64_and_bytes_fit_u64(
    pages: nat,
    bucket_count: nat,
    bucket_size_in_pages: nat,
)
    by (nonlinear_arith)
    requires
        bucket_count <= wide_max_num_buckets(),
        0 < bucket_size_in_pages <= u16_max(),
        pages <= bucket_count * bucket_size_in_pages,
    ensures
        pages <= i64_max(),
        pages * wasm_page_size() < u64_max(),
{
}

proof fn contiguous_owner_write_stays_before_bucket_zero(old_allocated: nat, new_buckets: nat)
    by (nonlinear_arith)
    requires
        old_allocated + new_buckets <= wide_max_num_buckets(),
    ensures
        wide_header_size() + (old_allocated + new_buckets) * wide_owner_size()
            <= wide_buckets_offset_in_bytes(),
{
}

proof fn in_bounds_access_bucket_index_within_allocated(
    offset: nat,
    len: nat,
    size_pages: nat,
    bucket_count: nat,
    bucket_size_in_pages: nat,
)
    by (nonlinear_arith)
    requires
        len > 0,
        0 < bucket_size_in_pages <= u16_max(),
        size_pages <= bucket_count * bucket_size_in_pages,
        offset + len <= size_pages * wasm_page_size(),
    ensures
        ((offset + len - 1) as nat) / (bucket_size_in_pages * wasm_page_size()) < bucket_count,
{
}

}
