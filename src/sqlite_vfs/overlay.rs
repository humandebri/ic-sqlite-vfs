//! Per-message page overlay for the main SQLite database image.
//!
//! SQLite may write dirty pages before it knows whether a transaction will
//! commit. The overlay keeps full logical pages in heap memory so failed
//! transactions can discard them without publishing a new stable image.

use crate::config::SQLITE_PAGE_SIZE;
use crate::sqlite_vfs::stable_blob;
use crate::stable::memory::{self, ContextId, StableMemoryError};
use crate::stable::meta::ZeroExtent;
use std::cell::RefCell;
use std::collections::BTreeMap;

const CLEAN_PAGE_CACHE_CAPACITY: usize = 8;

#[derive(Debug)]
pub struct Overlay {
    write_budget: Option<WriteBudget>,
    base_size: u64,
    size: u64,
    pages: BTreeMap<u64, Vec<u8>>,
    clean_pages: Vec<(u64, Vec<u8>)>,
    zero_extents: Vec<ZeroExtent>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WriteStats {
    pub dirty_pages: u64,
    pub peak_bytes: u64,
    pub exceeded: Option<bool>, // false = pages, true = bytes
}

#[derive(Debug)]
struct WriteBudget {
    max_pages: u64,
    max_bytes: u64,
    stats: WriteStats,
}

thread_local! {
    static OVERLAY: RefCell<Vec<(ContextId, Overlay)>> = const { RefCell::new(Vec::new()) };
}

impl Overlay {
    pub fn new(base_size: u64) -> Self {
        Self {
            write_budget: None,
            base_size,
            size: base_size,
            pages: BTreeMap::new(),
            clean_pages: Vec::new(),
            zero_extents: Vec::new(),
        }
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn dirty_pages(&self) -> &BTreeMap<u64, Vec<u8>> {
        &self.pages
    }

    pub fn zero_extents(&self) -> &[ZeroExtent] {
        &self.zero_extents
    }

    pub fn is_empty(&self) -> bool {
        self.size == self.base_size && self.pages.is_empty() && self.zero_extents.is_empty()
    }

    pub fn read_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<bool, StableMemoryError> {
        if dst.is_empty() {
            return Ok(true);
        }
        if offset >= self.size {
            dst.fill(0);
            return Ok(false);
        }

        let requested = u64::try_from(dst.len()).map_err(|_| StableMemoryError::OffsetOverflow)?;
        let copied = requested.min(self.size - offset);
        let copied_len = usize::try_from(copied).map_err(|_| StableMemoryError::OffsetOverflow)?;
        self.read_range(offset, &mut dst[..copied_len])?;
        if copied_len < dst.len() {
            dst[copied_len..].fill(0);
        }
        Ok(copied == requested)
    }

    pub fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), StableMemoryError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let len = u64::try_from(bytes.len()).map_err(|_| StableMemoryError::OffsetOverflow)?;
        let end = checked_add(offset, len)?;
        let old_size = self.size;
        if end > old_size {
            self.record_zero_range(old_size, end)?;
            self.zero_newly_active_partial_pages(old_size, end)?;
        }
        let full_page_no = page_no(offset);
        if bytes.len() == page_len() && offset.is_multiple_of(page_size()) {
            self.write_full_page(full_page_no, bytes)?;
            self.size = self.size.max(end);
            return Ok(());
        }
        let mut written = 0_usize;
        while written < bytes.len() {
            let absolute = checked_add(
                offset,
                u64::try_from(written).map_err(|_| StableMemoryError::OffsetOverflow)?,
            )?;
            let page_no = page_no(absolute);
            let page_offset = page_offset(absolute)?;
            let copied = (page_len() - page_offset).min(bytes.len() - written);
            let page = self.load_dirty_page(page_no)?;
            page[page_offset..page_offset + copied]
                .copy_from_slice(&bytes[written..written + copied]);
            written += copied;
        }
        self.size = self.size.max(end);
        Ok(())
    }

    pub fn truncate(&mut self, size: u64) -> Result<(), StableMemoryError> {
        let old_size = self.size;
        if size > old_size {
            self.record_zero_range(old_size, size)?;
            self.zero_newly_active_partial_pages(old_size, size)?;
        } else if size < old_size {
            self.record_zero_range(size, old_size)?;
        }
        self.size = size;
        let keep_pages = stable_blob::page_count_for_size(size)?;
        let _ = self.pages.split_off(&keep_pages);
        self.clean_pages
            .retain(|(page_no, _)| *page_no < keep_pages);

        if size == 0 || size.is_multiple_of(page_size()) {
            return Ok(());
        }

        let last_page = page_no(size);
        let tail = page_offset(size)?;
        let page = self.load_dirty_page(last_page)?;
        page[tail..].fill(0);
        Ok(())
    }

    fn record_zero_range(&mut self, low: u64, high: u64) -> Result<(), StableMemoryError> {
        let start_page = stable_blob::page_count_for_size(low)?;
        let end_page = stable_blob::page_count_for_size(high)?;
        if start_page < end_page {
            // Fast-path merge with last extent when growing sequentially.
            if let Some(last) = self.zero_extents.last_mut() {
                if start_page <= last.end_page && end_page >= last.start_page {
                    last.start_page = last.start_page.min(start_page);
                    last.end_page = last.end_page.max(end_page);
                    return Ok(());
                }
            }
            self.zero_extents.push(ZeroExtent {
                start_page,
                end_page,
            });
        }
        Ok(())
    }

    fn zero_newly_active_partial_pages(
        &mut self,
        old_size: u64,
        new_size: u64,
    ) -> Result<(), StableMemoryError> {
        if old_size >= new_size {
            return Ok(());
        }
        let old_page_no = page_no(old_size);
        if !old_size.is_multiple_of(page_size()) {
            let old_page_start = old_page_no
                .checked_mul(page_size())
                .ok_or(StableMemoryError::OffsetOverflow)?;
            let old_page_end = checked_add(old_page_start, page_size())?;
            let start = page_offset(old_size)?;
            let end_absolute = new_size.min(old_page_end);
            let end = if end_absolute == old_page_end {
                page_len()
            } else {
                page_offset(end_absolute)?
            };
            let page = self.load_dirty_page(old_page_no)?;
            page[start..end].fill(0);
        }
        if !new_size.is_multiple_of(page_size()) {
            let new_page_no = page_no(new_size);
            if new_page_no != old_page_no {
                let end = page_offset(new_size)?;
                let page = self.load_dirty_page(new_page_no)?;
                page[..end].fill(0);
            }
        }
        Ok(())
    }

    fn load_dirty_page(&mut self, page_no: u64) -> Result<&mut Vec<u8>, StableMemoryError> {
        if self.pages.contains_key(&page_no) {
            return Ok(self.pages.get_mut(&page_no).unwrap());
        }
        self.admit_dirty_page()?;
        let page = if self.page_is_zero_masked(page_no) {
            vec![0_u8; page_len()]
        } else {
            match self.take_clean_page(page_no) {
                Some(page) => page,
                None => stable_blob::read_base_page(page_no)?,
            }
        };
        Ok(self.pages.entry(page_no).or_insert(page))
    }

    fn write_full_page(&mut self, page_no: u64, bytes: &[u8]) -> Result<(), StableMemoryError> {
        if let Some(existing) = self.pages.get_mut(&page_no) {
            existing.copy_from_slice(bytes);
            return Ok(());
        }
        self.admit_dirty_page()?;
        let _ = self.take_clean_page(page_no);
        self.pages.insert(page_no, bytes.to_vec());
        Ok(())
    }

    fn admit_dirty_page(&mut self) -> Result<(), StableMemoryError> {
        let Some(budget) = &mut self.write_budget else {
            return Ok(());
        };
        let pages = self.pages.len() as u64 + 1;
        let bytes = pages.saturating_mul(page_size());
        if budget.stats.exceeded.is_some() || pages > budget.max_pages || bytes > budget.max_bytes {
            if budget.stats.exceeded.is_none() {
                budget.stats.exceeded = Some(pages <= budget.max_pages);
            }
            return Err(StableMemoryError::Failpoint(
                "overlay write budget exceeded",
            ));
        }
        budget.stats.dirty_pages = budget.stats.dirty_pages.max(pages);
        budget.stats.peak_bytes = budget.stats.peak_bytes.max(bytes);
        Ok(())
    }

    fn page_is_zero_masked(&self, page_no: u64) -> bool {
        self.zero_extents
            .iter()
            .any(|extent| page_no >= extent.start_page && page_no < extent.end_page)
    }

    fn take_clean_page(&mut self, page_no: u64) -> Option<Vec<u8>> {
        let index = self.clean_pages.iter().position(|(p, _)| *p == page_no)?;
        Some(self.clean_pages.remove(index).1)
    }

    fn insert_clean_page(&mut self, page_no: u64, page: Vec<u8>) {
        if self.pages.contains_key(&page_no)
            || self.clean_pages.iter().any(|(p, _)| *p == page_no)
        {
            return;
        }
        if self.clean_pages.len() == CLEAN_PAGE_CACHE_CAPACITY {
            self.clean_pages.remove(0);
        }
        self.clean_pages.push((page_no, page));
    }

    fn read_range(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), StableMemoryError> {
        let mut copied_total = 0_usize;
        while copied_total < dst.len() {
            let absolute = checked_add(
                offset,
                u64::try_from(copied_total).map_err(|_| StableMemoryError::OffsetOverflow)?,
            )?;
            let page_no = page_no(absolute);
            let page_offset = page_offset(absolute)?;
            let copied = (page_len() - page_offset).min(dst.len() - copied_total);
            let out = &mut dst[copied_total..copied_total + copied];
            if let Some(page) = self.pages.get(&page_no) {
                out.copy_from_slice(&page[page_offset..page_offset + copied]);
            } else if self.page_is_zero_masked(page_no) {
                out.fill(0);
            } else if let Some((_, page)) = self.clean_pages.iter().find(|(p, _)| *p == page_no) {
                out.copy_from_slice(&page[page_offset..page_offset + copied]);
            } else {
                let page = stable_blob::read_base_page(page_no)?;
                out.copy_from_slice(&page[page_offset..page_offset + copied]);
                self.insert_clean_page(page_no, page);
            }
            copied_total += copied;
        }
        Ok(())
    }
}

fn with_active_overlay<R>(
    f: impl FnOnce(&mut Overlay) -> Result<R, StableMemoryError>,
) -> Option<Result<R, StableMemoryError>> {
    let context = match memory::active_context_id() {
        Ok(context) => context,
        Err(error) => return Some(Err(error)),
    };
    OVERLAY.with(|slot| {
        let mut slot = slot.borrow_mut();
        let index = overlay_index(&slot, context)?;
        Some(f(&mut slot[index].1))
    })
}

pub fn begin(base_size: u64) -> Result<(), StableMemoryError> {
    let context = memory::active_context_id()?;
    OVERLAY.with(|slot| {
        let mut slot = slot.borrow_mut();
        if overlay_index(&slot, context).is_some() {
            return Err(StableMemoryError::Failpoint("overlay already active"));
        }
        slot.push((context, Overlay::new(base_size)));
        Ok(())
    })
}

pub fn rollback() {
    let Ok(context) = memory::active_context_id() else {
        return;
    };
    let _ = OVERLAY.try_with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(index) = overlay_index(&slot, context) {
            slot.swap_remove(index);
        }
    });
}

pub fn is_active() -> bool {
    let Ok(context) = memory::active_context_id() else {
        return false;
    };
    OVERLAY.with(|slot| overlay_index(&slot.borrow(), context).is_some())
}

pub fn take() -> Option<Overlay> {
    let context = memory::active_context_id().ok()?;
    OVERLAY.with(|slot| {
        let mut slot = slot.borrow_mut();
        let index = overlay_index(&slot, context)?;
        Some(slot.swap_remove(index).1)
    })
}

pub(crate) fn dirty_page_count() -> u64 {
    let Ok(context) = memory::active_context_id() else {
        return 0;
    };
    OVERLAY.with(|slot| {
        let slot = slot.borrow();
        overlay_index(&slot, context)
            .map(|index| slot[index].1.pages.len() as u64)
            .unwrap_or(0)
    })
}

pub(crate) fn set_write_budget(max_pages: u64, max_bytes: u64) {
    let context = memory::active_context_id().expect("active update context");
    OVERLAY.with(|slot| {
        let mut slot = slot.borrow_mut();
        let index = overlay_index(&slot, context).expect("active update overlay");
        slot[index].1.write_budget = Some(WriteBudget {
            max_pages,
            max_bytes,
            stats: WriteStats::default(),
        });
    });
}

pub(crate) fn write_stats() -> WriteStats {
    let Ok(context) = memory::active_context_id() else {
        return WriteStats::default();
    };
    OVERLAY.with(|slot| {
        let slot = slot.borrow();
        overlay_index(&slot, context)
            .and_then(|index| slot[index].1.write_budget.as_ref())
            .map(|budget| budget.stats)
            .unwrap_or_default()
    })
}

pub fn read_at(offset: u64, dst: &mut [u8]) -> Option<Result<bool, StableMemoryError>> {
    with_active_overlay(|o| o.read_at(offset, dst))
}

pub fn write_at(offset: u64, bytes: &[u8]) -> Option<Result<(), StableMemoryError>> {
    with_active_overlay(|o| o.write_at(offset, bytes))
}

pub fn truncate(size: u64) -> Option<Result<(), StableMemoryError>> {
    with_active_overlay(|o| o.truncate(size))
}

pub fn file_size() -> Option<u64> {
    let context = memory::active_context_id().ok()?;
    OVERLAY.with(|slot| {
        let slot = slot.borrow();
        let index = overlay_index(&slot, context)?;
        Some(slot[index].1.size())
    })
}

fn overlay_index(overlays: &[(ContextId, Overlay)], context: ContextId) -> Option<usize> {
    overlays
        .iter()
        .position(|(stored_context, _)| *stored_context == context)
}

fn page_size() -> u64 {
    u64::from(SQLITE_PAGE_SIZE)
}

fn page_len() -> usize {
    SQLITE_PAGE_SIZE as usize
}

fn page_no(offset: u64) -> u64 {
    offset / page_size()
}

fn page_offset(offset: u64) -> Result<usize, StableMemoryError> {
    usize::try_from(offset % page_size()).map_err(|_| StableMemoryError::OffsetOverflow)
}

fn checked_add(left: u64, right: u64) -> Result<u64, StableMemoryError> {
    left.checked_add(right)
        .ok_or(StableMemoryError::OffsetOverflow)
}

#[cfg(test)]
mod tests {
    use super::{page_len, page_size, Overlay};
    use crate::sqlite_vfs::stable_blob;
    use crate::stable::memory;

    #[test]
    fn later_overlapping_write_wins_regardless_of_offset_order() {
        memory::reset_for_tests();
        memory::init(memory::memory_for_tests()).unwrap();
        let mut overlay = Overlay::new(0);

        overlay.write_at(4, b"AAAA").unwrap();
        overlay.write_at(2, b"bbbbbb").unwrap();

        let mut out = vec![0; 8];
        assert!(overlay.read_at(0, &mut out).unwrap());
        assert_eq!(out.as_slice(), b"\0\0bbbbbb");
    }

    #[test]
    fn truncate_then_sparse_extend_zero_fills_gap() {
        memory::reset_for_tests();
        memory::init(memory::memory_for_tests()).unwrap();
        let mut overlay = Overlay::new(0);

        overlay.write_at(0, b"abcd").unwrap();
        overlay.truncate(1).unwrap();
        overlay.write_at(3, b"z").unwrap();

        let mut out = vec![0; 4];
        assert!(overlay.read_at(0, &mut out).unwrap());
        assert_eq!(out.as_slice(), b"a\0\0z");
    }

    #[test]
    #[serial_test::serial]
    fn full_page_append_does_not_read_base_page() {
        memory::reset_for_tests();
        memory::init(memory::memory_for_tests()).unwrap();
        let mut overlay = Overlay::new(0);
        let page = vec![5_u8; page_len()];

        crate::read_metrics::reset_read_metrics();
        overlay.write_at(0, &page).unwrap();
        let metrics = crate::read_metrics::read_metrics_snapshot();

        let mut out = vec![0_u8; page_len()];
        assert!(overlay.read_at(0, &mut out).unwrap());
        assert_eq!(out, page);
        assert_eq!(metrics.stable_data_read_calls, 0);
        assert_eq!(metrics.stable_data_read_bytes, 0);
    }

    #[test]
    #[serial_test::serial]
    fn full_page_overwrite_does_not_read_base_page() {
        memory::reset_for_tests();
        memory::init(memory::memory_for_tests()).unwrap();
        stable_blob::write_at(0, &vec![3_u8; page_len()]).unwrap();
        let mut overlay = Overlay::new(page_size());
        let page = vec![9_u8; page_len()];

        crate::read_metrics::reset_read_metrics();
        overlay.write_at(0, &page).unwrap();
        let metrics = crate::read_metrics::read_metrics_snapshot();

        let mut out = vec![0_u8; page_len()];
        assert!(overlay.read_at(0, &mut out).unwrap());
        assert_eq!(out, page);
        assert_eq!(metrics.stable_data_read_calls, 0);
        assert_eq!(metrics.stable_data_read_bytes, 0);
    }

    #[test]
    #[serial_test::serial]
    fn repeated_clean_base_reads_reuse_overlay_cache() {
        memory::reset_for_tests();
        memory::init(memory::memory_for_tests()).unwrap();
        let page = vec![7_u8; page_len()];
        stable_blob::write_at(0, &page).unwrap();
        let mut overlay = Overlay::new(page_size());
        let mut first = [0_u8; 16];
        let mut second = [0_u8; 16];

        crate::read_metrics::reset_read_metrics();
        assert!(overlay.read_at(0, &mut first).unwrap());
        assert!(overlay.read_at(8, &mut second).unwrap());
        let metrics = crate::read_metrics::read_metrics_snapshot();

        assert_eq!(first, [7_u8; 16]);
        assert_eq!(second, [7_u8; 16]);
        assert_eq!(metrics.stable_data_read_calls, 1);
        assert_eq!(metrics.stable_data_read_bytes, page_size());
    }
}
