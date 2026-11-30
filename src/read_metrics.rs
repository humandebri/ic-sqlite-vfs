//! Debug read metrics for SQLite VFS performance probes.
//!
//! Counters are process-local diagnostics. They are compiled out of release
//! builds unless `bench-profile` or `query-metrics` is enabled. Counters never
//! change the stable data layout.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static METRICS_ENABLED: AtomicBool = AtomicBool::new(false);

macro_rules! define_metrics {
    ($($field:ident => $static_name:ident),* $(,)?) => {
        #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
        pub struct ReadMetrics {
            $(pub $field: u64,)*
        }

        $(static $static_name: AtomicU64 = AtomicU64::new(0);)*

        #[doc(hidden)]
        #[inline(always)]
        #[cfg(any(test, debug_assertions, feature = "bench-profile"))]
        pub fn reset_read_metrics() {
            $($static_name.store(0, Ordering::Relaxed);)*
            METRICS_ENABLED.store(true, Ordering::Relaxed);
        }

        #[doc(hidden)]
        #[inline(always)]
        pub fn read_metrics_snapshot() -> ReadMetrics {
            ReadMetrics {
                $($field: $static_name.load(Ordering::Relaxed),)*
            }
        }
    };
}

define_metrics! {
    x_read_calls => X_READ_CALLS,
    x_read_bytes => X_READ_BYTES,
    x_write_calls => X_WRITE_CALLS,
    x_write_bytes => X_WRITE_BYTES,
    x_file_size_calls => X_FILE_SIZE_CALLS,
    x_lock_calls => X_LOCK_CALLS,
    x_unlock_calls => X_UNLOCK_CALLS,
    x_check_reserved_lock_calls => X_CHECK_RESERVED_LOCK_CALLS,
    x_file_control_calls => X_FILE_CONTROL_CALLS,
    x_device_characteristics_calls => X_DEVICE_CHARACTERISTICS_CALLS,
    stable_data_read_calls => STABLE_DATA_READ_CALLS,
    stable_data_read_bytes => STABLE_DATA_READ_BYTES,
    stable_data_write_calls => STABLE_DATA_WRITE_CALLS,
    stable_data_write_bytes => STABLE_DATA_WRITE_BYTES,
    stable_grow_calls => STABLE_GROW_CALLS,
    stable_grow_pages => STABLE_GROW_PAGES,
    superblock_loads => SUPERBLOCK_LOADS,
    commit_load => COMMIT_LOAD,
    commit_capacity => COMMIT_CAPACITY,
    commit_page_write => COMMIT_PAGE_WRITE,
    commit_superblock_store => COMMIT_SUPERBLOCK_STORE,
}

#[doc(hidden)]
#[inline(always)]
#[cfg(any(test, debug_assertions, feature = "bench-profile"))]
pub fn disable_read_metrics() {
    METRICS_ENABLED.store(false, Ordering::Relaxed);
}

#[inline(always)]
fn add(counter: &AtomicU64, value: u64) {
    if metrics_enabled() {
        counter.fetch_add(value, Ordering::Relaxed);
    }
}

#[inline(always)]
fn record_pair(calls: &AtomicU64, amount: &AtomicU64, value: u64) {
    if metrics_enabled() {
        calls.fetch_add(1, Ordering::Relaxed);
        amount.fetch_add(value, Ordering::Relaxed);
    }
}

#[inline(always)]
pub(crate) fn record_x_read(bytes: usize) {
    record_pair(&X_READ_CALLS, &X_READ_BYTES, bytes as u64);
}
#[inline(always)]
pub(crate) fn record_x_write(bytes: usize) {
    record_pair(&X_WRITE_CALLS, &X_WRITE_BYTES, bytes as u64);
}
#[inline(always)]
pub(crate) fn record_x_file_size() {
    add(&X_FILE_SIZE_CALLS, 1);
}
#[inline(always)]
pub(crate) fn record_x_lock() {
    add(&X_LOCK_CALLS, 1);
}
#[inline(always)]
pub(crate) fn record_x_unlock() {
    add(&X_UNLOCK_CALLS, 1);
}
#[inline(always)]
pub(crate) fn record_x_check_reserved_lock() {
    add(&X_CHECK_RESERVED_LOCK_CALLS, 1);
}
#[inline(always)]
pub(crate) fn record_x_file_control() {
    add(&X_FILE_CONTROL_CALLS, 1);
}
#[inline(always)]
pub(crate) fn record_x_device_characteristics() {
    add(&X_DEVICE_CHARACTERISTICS_CALLS, 1);
}
#[inline(always)]
pub(crate) fn record_stable_data_read(bytes: usize) {
    record_pair(
        &STABLE_DATA_READ_CALLS,
        &STABLE_DATA_READ_BYTES,
        bytes as u64,
    );
}
#[inline(always)]
pub(crate) fn record_stable_data_write(bytes: usize) {
    record_pair(
        &STABLE_DATA_WRITE_CALLS,
        &STABLE_DATA_WRITE_BYTES,
        bytes as u64,
    );
}
#[inline(always)]
pub(crate) fn record_stable_grow(pages: u64) {
    record_pair(&STABLE_GROW_CALLS, &STABLE_GROW_PAGES, pages);
}
#[inline(always)]
pub(crate) fn record_superblock_load() {
    add(&SUPERBLOCK_LOADS, 1);
}
#[inline(always)]
#[allow(dead_code)]
pub(crate) fn record_commit_load(instructions: u64) {
    add(&COMMIT_LOAD, instructions);
}
#[inline(always)]
pub(crate) fn record_commit_capacity(instructions: u64) {
    add(&COMMIT_CAPACITY, instructions);
}
#[inline(always)]
pub(crate) fn record_commit_page_write(instructions: u64) {
    add(&COMMIT_PAGE_WRITE, instructions);
}
#[inline(always)]
pub(crate) fn record_commit_superblock_store(instructions: u64) {
    add(&COMMIT_SUPERBLOCK_STORE, instructions);
}

#[inline(always)]
#[cfg(feature = "query-metrics")]
pub(crate) fn set_metrics_enabled(enabled: bool) -> bool {
    METRICS_ENABLED.swap(enabled, Ordering::Relaxed)
}

#[inline(always)]
pub(crate) fn metrics_enabled() -> bool {
    METRICS_ENABLED.load(Ordering::Relaxed)
}

#[inline(always)]
pub(crate) fn instruction_counter() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        ic_cdk::api::performance_counter(0)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        0
    }
}
