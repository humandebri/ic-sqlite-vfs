//! Superblock encoding for the stable-memory SQLite image.
//!
//! The format is deliberately fixed-width little-endian data so upgrades can
//! inspect and migrate it without deserializing a Rust-specific structure.

use crate::config::{SQLITE_PAGE_SIZE, SUPERBLOCK_OFFSET};
use crate::stable::memory::{self, ContextId, StableMemoryError};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

const MAGIC: [u8; 8] = *b"ICSQLITE";
const VERSION: u32 = 8;
pub const MAX_ZERO_EXTENTS: usize = 1024;
const ZERO_EXTENT_BYTES: usize = 16;
const EXTENTS_OFFSET: usize = 160;
const META_CHECKSUM_OFFSET: usize = 152;
#[cfg(test)]
const ENCODED_LEN: usize = EXTENTS_OFFSET + MAX_ZERO_EXTENTS * ZERO_EXTENT_BYTES;
pub const CURRENT_LAYOUT_VERSION: u64 = 8;
pub const FLAG_IMPORTING: u64 = 1;
pub const FLAG_CHECKSUM_STALE: u64 = 1 << 1;
pub const FLAG_CHECKSUM_REFRESHING: u64 = 1 << 2;

thread_local! {
    static SUPERBLOCK_CACHE: RefCell<BTreeMap<ContextId, Rc<Superblock>>> = const { RefCell::new(BTreeMap::new()) };
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ZeroExtent {
    pub(crate) start_page: u64,
    pub(crate) end_page: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Superblock {
    pub magic: [u8; 8],
    pub version: u32,
    pub sqlite_page_size: u32,
    pub db_size: u64,
    pub schema_version: u64,
    pub last_tx_id: u64,
    pub flags: u64,
    pub checksum: u64,
    pub import_expected_checksum: u64,
    pub import_written_until: u64,
    pub import_total_size: u64,
    pub import_base_offset: u64,
    pub checksum_refresh_offset: u64,
    pub checksum_refresh_hash: u64,
    pub checksum_refresh_tx_id: u64,
    pub db_base_offset: u64,
    pub page_table_offset: u64,
    pub page_count: u64,
    pub layout_version: u64,
    pub(crate) zero_extents: Vec<ZeroExtent>,
    pub meta_checksum: u64,
}

impl Superblock {
    pub fn fresh() -> Self {
        let mut block = Self {
            magic: MAGIC,
            version: VERSION,
            sqlite_page_size: SQLITE_PAGE_SIZE,
            db_size: 0,
            schema_version: 0,
            last_tx_id: 0,
            flags: 0,
            checksum: 0,
            import_expected_checksum: 0,
            import_written_until: 0,
            import_total_size: 0,
            import_base_offset: 0,
            checksum_refresh_offset: 0,
            checksum_refresh_hash: 0,
            checksum_refresh_tx_id: 0,
            db_base_offset: crate::config::DB_REGION_OFFSET,
            page_table_offset: 0,
            page_count: 0,
            layout_version: CURRENT_LAYOUT_VERSION,
            zero_extents: Vec::new(),
            meta_checksum: 0,
        };
        block.meta_checksum = block.compute_meta_checksum();
        block
    }

    pub fn load() -> Result<Self, StableMemoryError> {
        Ok((*Self::load_cached()?).clone())
    }

    pub(crate) fn load_cached() -> Result<Rc<Self>, StableMemoryError> {
        let context = memory::active_context_id()?;
        if let Some(block) = SUPERBLOCK_CACHE.with(|cache| cache.borrow().get(&context).cloned()) {
            return Ok(block);
        }
        #[cfg(any(
            test,
            debug_assertions,
            feature = "bench-profile",
            feature = "query-metrics"
        ))]
        crate::read_metrics::record_superblock_load();
        if memory::size_pages() == 0 {
            let fresh = Self::fresh();
            fresh.store()?;
            return SUPERBLOCK_CACHE
                .with(|cache| cache.borrow().get(&context).cloned())
                .ok_or(StableMemoryError::NotInitialized);
        }
        // Read only the 160-byte fixed header first; read extent bytes only when present.
        let mut header = [0_u8; EXTENTS_OFFSET];
        memory::read_preallocated(SUPERBLOCK_OFFSET, &mut header)?;
        if header[0..8] != MAGIC {
            return Err(StableMemoryError::ForeignStableMemoryImage);
        }
        let version = u32::from_le_bytes(four_slice(&header, 8));
        if version != VERSION {
            return Err(StableMemoryError::UnsupportedLayoutVersion(u64::from(
                version,
            )));
        }
        let layout_version = u64::from_le_bytes(eight_slice(&header, 136));
        if layout_version != CURRENT_LAYOUT_VERSION {
            return Err(StableMemoryError::UnsupportedLayoutVersion(layout_version));
        }
        let Ok(zero_extent_count) = usize::try_from(u64::from_le_bytes(eight_slice(&header, 144)))
        else {
            return Err(StableMemoryError::MetaChecksumMismatch);
        };
        if zero_extent_count > MAX_ZERO_EXTENTS {
            return Err(StableMemoryError::MetaChecksumMismatch);
        }
        let mut extent_bytes = Vec::new();
        if zero_extent_count > 0 {
            extent_bytes.resize(zero_extent_count * ZERO_EXTENT_BYTES, 0);
            memory::read_preallocated(
                SUPERBLOCK_OFFSET + EXTENTS_OFFSET as u64,
                &mut extent_bytes,
            )?;
        }
        let block = Self::decode_parts(&header, &extent_bytes, zero_extent_count);
        if !block.verify_checksum()
            || !block.has_normalized_zero_extents()
            || block.sqlite_page_size != SQLITE_PAGE_SIZE
            || block.db_base_offset < crate::config::SUPERBLOCK_SIZE
            || block.page_count != page_count_for_size(block.db_size)
            || (block.is_importing() && block.import_written_until > block.import_total_size)
            || (block.is_checksum_refreshing() && block.checksum_refresh_offset > block.db_size)
        {
            return Err(StableMemoryError::MetaChecksumMismatch);
        }
        let rc = Rc::new(block);
        cache_superblock_rc(Rc::clone(&rc));
        Ok(rc)
    }

    pub fn store(&self) -> Result<(), StableMemoryError> {
        self.store_inner(false)
    }

    fn store_preallocated(&self) -> Result<(), StableMemoryError> {
        self.store_inner(true)
    }

    fn store_inner(&self, preallocated: bool) -> Result<(), StableMemoryError> {
        self.validate_zero_extents()?;
        let mut block = self.clone();
        block.version = VERSION;
        let len = block.encoded_len();
        let mut buf = [0_u8; EXTENTS_OFFSET];
        block.encode_header(&mut buf, 0);
        let mut hash = fold_fnv1a64_raw(0xcbf2_9ce4_8422_2325_u64, &buf);
        let mut extent_buf = Vec::new();
        if !block.zero_extents.is_empty() {
            extent_buf.resize(len - EXTENTS_OFFSET, 0);
            block.encode_extents(&mut extent_buf);
            hash = fold_fnv1a64_raw(hash, &extent_buf);
        }
        block.meta_checksum = hash;
        buf[META_CHECKSUM_OFFSET..META_CHECKSUM_OFFSET + 8].copy_from_slice(&hash.to_le_bytes());

        if extent_buf.is_empty() {
            if preallocated {
                memory::write_prechecked(SUPERBLOCK_OFFSET, &buf)?;
            } else {
                memory::write(SUPERBLOCK_OFFSET, &buf)?;
            }
        } else {
            let mut full = Vec::with_capacity(len);
            full.extend_from_slice(&buf);
            full.extend_from_slice(&extent_buf);
            if preallocated {
                memory::write_prechecked(SUPERBLOCK_OFFSET, &full)?;
            } else {
                memory::write(SUPERBLOCK_OFFSET, &full)?;
            }
        }
        cache_superblock_owned(block);
        Ok(())
    }

    #[allow(dead_code)]
    pub fn set_db_size(size: u64) -> Result<(), StableMemoryError> {
        let mut block = Self::load()?;
        block.db_size = size;
        block.page_count = page_count_for_size(size);
        block.store_preallocated()
    }

    #[allow(dead_code)]
    pub fn record_committed_tx() -> Result<(), StableMemoryError> {
        let mut block = Self::load()?;
        block.last_tx_id = block.last_tx_id.saturating_add(1);
        block.flags |= FLAG_CHECKSUM_STALE;
        block.clear_checksum_refresh();
        block.store_preallocated()
    }

    pub(crate) fn commit_db_image(
        db_base_offset: u64,
        db_size: u64,
        zero_extents: Vec<ZeroExtent>,
    ) -> Result<(), StableMemoryError> {
        Self::store_db_image(db_base_offset, db_size, zero_extents, true)
    }

    pub(crate) fn store_db_image_without_tx(
        db_base_offset: u64,
        db_size: u64,
        zero_extents: Vec<ZeroExtent>,
    ) -> Result<(), StableMemoryError> {
        Self::store_db_image(db_base_offset, db_size, zero_extents, false)
    }

    fn store_db_image(
        db_base_offset: u64,
        db_size: u64,
        zero_extents: Vec<ZeroExtent>,
        advance_tx: bool,
    ) -> Result<(), StableMemoryError> {
        let mut block = Self::load()?;
        block.db_base_offset = db_base_offset;
        block.db_size = db_size;
        block.page_table_offset = 0;
        block.page_count = page_count_for_size(db_size);
        block.layout_version = CURRENT_LAYOUT_VERSION;
        block.zero_extents = zero_extents;
        if advance_tx {
            block.last_tx_id = block.last_tx_id.saturating_add(1);
            block.flags |= FLAG_CHECKSUM_STALE;
            block.clear_checksum_refresh();
        }
        block.store_preallocated()
    }

    pub fn verify_checksum(&self) -> bool {
        self.meta_checksum == self.compute_meta_checksum()
    }

    pub fn is_importing(&self) -> bool {
        self.flags & FLAG_IMPORTING != 0
    }

    #[allow(dead_code)]
    pub fn is_checksum_stale(&self) -> bool {
        self.flags & FLAG_CHECKSUM_STALE != 0
    }

    pub fn is_checksum_refreshing(&self) -> bool {
        self.flags & FLAG_CHECKSUM_REFRESHING != 0
    }

    pub(crate) fn zero_extents(&self) -> &[ZeroExtent] {
        &self.zero_extents
    }

    #[allow(dead_code)]
    pub(crate) fn zero_extent_count(&self) -> usize {
        self.zero_extents.len()
    }

    #[allow(dead_code)]
    pub(crate) fn clear_zero_extents(&mut self) {
        self.zero_extents.clear();
    }

    pub fn clear_checksum_refresh(&mut self) {
        self.flags &= !FLAG_CHECKSUM_REFRESHING;
        self.checksum_refresh_offset = 0;
        self.checksum_refresh_hash = 0;
        self.checksum_refresh_tx_id = 0;
    }

    fn encode_header(&self, out: &mut [u8; EXTENTS_OFFSET], meta_checksum: u64) {
        out[0..8].copy_from_slice(&self.magic);
        out[8..12].copy_from_slice(&self.version.to_le_bytes());
        out[12..16].copy_from_slice(&self.sqlite_page_size.to_le_bytes());
        out[16..24].copy_from_slice(&self.db_size.to_le_bytes());
        out[24..32].copy_from_slice(&self.schema_version.to_le_bytes());
        out[32..40].copy_from_slice(&self.last_tx_id.to_le_bytes());
        out[40..48].copy_from_slice(&self.flags.to_le_bytes());
        out[48..56].copy_from_slice(&self.checksum.to_le_bytes());
        out[56..64].copy_from_slice(&self.import_expected_checksum.to_le_bytes());
        out[64..72].copy_from_slice(&self.import_written_until.to_le_bytes());
        out[72..80].copy_from_slice(&self.import_total_size.to_le_bytes());
        out[80..88].copy_from_slice(&self.import_base_offset.to_le_bytes());
        out[88..96].copy_from_slice(&self.checksum_refresh_offset.to_le_bytes());
        out[96..104].copy_from_slice(&self.checksum_refresh_hash.to_le_bytes());
        out[104..112].copy_from_slice(&self.checksum_refresh_tx_id.to_le_bytes());
        out[112..120].copy_from_slice(&self.db_base_offset.to_le_bytes());
        out[120..128].copy_from_slice(&self.page_table_offset.to_le_bytes());
        out[128..136].copy_from_slice(&self.page_count.to_le_bytes());
        out[136..144].copy_from_slice(&self.layout_version.to_le_bytes());
        out[144..152].copy_from_slice(
            &u64::try_from(self.zero_extents.len())
                .unwrap_or(u64::MAX)
                .to_le_bytes(),
        );
        out[152..160].copy_from_slice(&meta_checksum.to_le_bytes());
    }

    fn encode_extents(&self, out: &mut [u8]) {
        for (index, extent) in self.zero_extents.iter().take(MAX_ZERO_EXTENTS).enumerate() {
            let offset = index * ZERO_EXTENT_BYTES;
            out[offset..offset + 8].copy_from_slice(&extent.start_page.to_le_bytes());
            out[offset + 8..offset + 16].copy_from_slice(&extent.end_page.to_le_bytes());
        }
    }

    #[cfg(test)]
    fn encode(&self) -> [u8; ENCODED_LEN] {
        let mut out = [0_u8; ENCODED_LEN];
        let mut header = [0_u8; EXTENTS_OFFSET];
        self.encode_header(&mut header, self.meta_checksum);
        out[..EXTENTS_OFFSET].copy_from_slice(&header);
        self.encode_extents(&mut out[EXTENTS_OFFSET..]);
        out
    }

    #[cfg(test)]
    fn decode(bytes: &[u8; ENCODED_LEN]) -> Self {
        let zero_extent_count = u64::from_le_bytes(eight_slice(bytes, 144));
        let count = usize::try_from(zero_extent_count)
            .ok()
            .filter(|&c| c <= MAX_ZERO_EXTENTS)
            .unwrap_or(0);
        Self::decode_parts(
            bytes[..EXTENTS_OFFSET].try_into().unwrap(),
            &bytes[EXTENTS_OFFSET..EXTENTS_OFFSET + count * ZERO_EXTENT_BYTES],
            count,
        )
    }

    fn decode_parts(
        header: &[u8; EXTENTS_OFFSET],
        extent_bytes: &[u8],
        count: usize,
    ) -> Self {
        let mut zero_extents = Vec::with_capacity(count);
        for index in 0..count {
            let offset = index * ZERO_EXTENT_BYTES;
            zero_extents.push(ZeroExtent {
                start_page: u64::from_le_bytes(eight_slice(extent_bytes, offset)),
                end_page: u64::from_le_bytes(eight_slice(extent_bytes, offset + 8)),
            });
        }
        Self {
            magic: eight_slice(header, 0),
            version: u32::from_le_bytes(four_slice(header, 8)),
            sqlite_page_size: u32::from_le_bytes(four_slice(header, 12)),
            db_size: u64::from_le_bytes(eight_slice(header, 16)),
            schema_version: u64::from_le_bytes(eight_slice(header, 24)),
            last_tx_id: u64::from_le_bytes(eight_slice(header, 32)),
            flags: u64::from_le_bytes(eight_slice(header, 40)),
            checksum: u64::from_le_bytes(eight_slice(header, 48)),
            import_expected_checksum: u64::from_le_bytes(eight_slice(header, 56)),
            import_written_until: u64::from_le_bytes(eight_slice(header, 64)),
            import_total_size: u64::from_le_bytes(eight_slice(header, 72)),
            import_base_offset: u64::from_le_bytes(eight_slice(header, 80)),
            checksum_refresh_offset: u64::from_le_bytes(eight_slice(header, 88)),
            checksum_refresh_hash: u64::from_le_bytes(eight_slice(header, 96)),
            checksum_refresh_tx_id: u64::from_le_bytes(eight_slice(header, 104)),
            db_base_offset: u64::from_le_bytes(eight_slice(header, 112)),
            page_table_offset: u64::from_le_bytes(eight_slice(header, 120)),
            page_count: u64::from_le_bytes(eight_slice(header, 128)),
            layout_version: u64::from_le_bytes(eight_slice(header, 136)),
            zero_extents,
            meta_checksum: u64::from_le_bytes(eight_slice(header, META_CHECKSUM_OFFSET)),
        }
    }

    fn compute_meta_checksum(&self) -> u64 {
        let mut header = [0_u8; EXTENTS_OFFSET];
        self.encode_header(&mut header, 0);
        let mut hash = fold_fnv1a64_raw(0xcbf2_9ce4_8422_2325_u64, &header);
        for extent in self.zero_extents.iter().take(MAX_ZERO_EXTENTS) {
            hash = fold_fnv1a64_raw(hash, &extent.start_page.to_le_bytes());
            hash = fold_fnv1a64_raw(hash, &extent.end_page.to_le_bytes());
        }
        hash
    }

    fn has_normalized_zero_extents(&self) -> bool {
        self.validate_zero_extents().is_ok()
    }

    fn validate_zero_extents(&self) -> Result<(), StableMemoryError> {
        if self.zero_extents.len() > MAX_ZERO_EXTENTS {
            return Err(StableMemoryError::ZeroExtentLimitExceeded {
                limit: MAX_ZERO_EXTENTS,
            });
        }
        let mut previous_end = None;
        for extent in &self.zero_extents {
            if extent.start_page >= extent.end_page {
                return Err(StableMemoryError::MetaChecksumMismatch);
            }
            if previous_end.is_some_and(|end| extent.start_page <= end) {
                return Err(StableMemoryError::MetaChecksumMismatch);
            }
            previous_end = Some(extent.end_page);
        }
        Ok(())
    }

    fn encoded_len(&self) -> usize {
        EXTENTS_OFFSET + self.zero_extents.len().min(MAX_ZERO_EXTENTS) * ZERO_EXTENT_BYTES
    }
}

#[doc(hidden)]
pub fn clear_superblock_cache() {
    let _ = SUPERBLOCK_CACHE.try_with(|cache| cache.borrow_mut().clear());
}

fn cache_superblock_owned(block: Superblock) {
    cache_superblock_rc(Rc::new(block));
}

fn cache_superblock_rc(block: Rc<Superblock>) {
    if let Ok(context) = memory::active_context_id() {
        let _ = SUPERBLOCK_CACHE.try_with(|cache| {
            cache.borrow_mut().insert(context, block);
        });
    }
}

fn four_slice(bytes: &[u8], start: usize) -> [u8; 4] {
    bytes[start..start + 4].try_into().unwrap()
}

fn eight_slice(bytes: &[u8], start: usize) -> [u8; 8] {
    bytes[start..start + 8].try_into().unwrap()
}

pub fn fnv1a64(bytes: &[u8]) -> u64 {
    fold_fnv1a64_raw(0xcbf2_9ce4_8422_2325_u64, bytes)
}

#[inline(always)]
pub(crate) fn fold_fnv1a64_raw(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn page_count_for_size(size: u64) -> u64 {
    size.div_ceil(u64::from(SQLITE_PAGE_SIZE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};

    fn sample_block() -> Superblock {
        let mut block = Superblock::fresh();
        block.db_size = 0x0102_0304_0506_0708;
        block.schema_version = 0x1112_1314_1516_1718;
        block.last_tx_id = 0x2122_2324_2526_2728;
        block.flags = FLAG_IMPORTING | FLAG_CHECKSUM_STALE | FLAG_CHECKSUM_REFRESHING;
        block.checksum = 0x3132_3334_3536_3738;
        block.import_expected_checksum = 0x4142_4344_4546_4748;
        block.import_written_until = 0x5152_5354_5556_5758;
        block.import_total_size = 0x6162_6364_6566_6768;
        block.import_base_offset = 0x7172_7374_7576_7778;
        block.checksum_refresh_offset = 0x8182_8384_8586_8788;
        block.checksum_refresh_hash = 0x9192_9394_9596_9798;
        block.checksum_refresh_tx_id = 0xa1a2_a3a4_a5a6_a7a8;
        block.db_base_offset = 0xb1b2_b3b4_b5b6_b7b8;
        block.page_table_offset = 0xc1c2_c3c4_c5c6_c7c8;
        block.page_count = 0xd1d2_d3d4_d5d6_d7d8;
        block.layout_version = CURRENT_LAYOUT_VERSION;
        block.zero_extents = vec![
            ZeroExtent {
                start_page: 2,
                end_page: 5,
            },
            ZeroExtent {
                start_page: 9,
                end_page: 11,
            },
        ];
        block.meta_checksum = block.compute_meta_checksum();
        block
    }

    #[test]
    fn superblock_encode_decode_uses_fixed_little_endian_offsets() {
        let block = sample_block();
        let encoded = block.encode();

        assert_eq!(&encoded[0..8], b"ICSQLITE");
        assert_eq!(&encoded[8..12], &VERSION.to_le_bytes());
        assert_eq!(&encoded[12..16], &SQLITE_PAGE_SIZE.to_le_bytes());
        assert_eq!(&encoded[16..24], &block.db_size.to_le_bytes());
        assert_eq!(&encoded[80..88], &block.import_base_offset.to_le_bytes());
        assert_eq!(&encoded[120..128], &block.page_table_offset.to_le_bytes());
        assert_eq!(&encoded[144..152], &2_u64.to_le_bytes());
        assert_eq!(&encoded[152..160], &block.meta_checksum.to_le_bytes());
        assert_eq!(&encoded[160..168], &2_u64.to_le_bytes());
        assert_eq!(&encoded[168..176], &5_u64.to_le_bytes());
        assert_eq!(&encoded[176..184], &9_u64.to_le_bytes());
        assert_eq!(&encoded[184..192], &11_u64.to_le_bytes());
        assert_eq!(Superblock::decode(&encoded), block);
    }

    #[test]
    fn superblock_meta_digest_zeroes_only_meta_field() {
        let block = sample_block();
        let mut checksum_input = block.encode();
        checksum_input[152..160].copy_from_slice(&0_u64.to_le_bytes());

        let mut changed_checksum = block.clone();
        changed_checksum.meta_checksum ^= u64::MAX;

        let mut changed_field = block.clone();
        changed_field.last_tx_id = changed_field.last_tx_id.wrapping_add(1);

        let mut changed_extent = block.clone();
        changed_extent.zero_extents[0].end_page += 1;
        changed_extent.meta_checksum = changed_extent.compute_meta_checksum();

        assert_eq!(
            block.compute_meta_checksum(),
            fnv1a64(&checksum_input[..block.encoded_len()])
        );
        assert_eq!(
            changed_checksum.compute_meta_checksum(),
            block.compute_meta_checksum()
        );
        assert_ne!(
            changed_field.compute_meta_checksum(),
            block.compute_meta_checksum()
        );
        assert_ne!(changed_extent.meta_checksum, block.compute_meta_checksum());
    }

    #[test]
    fn pbt_superblock_encoding_matches_fixed_field_model() {
        let mut runner = TestRunner::new(Config {
            cases: 256,
            ..Config::default()
        });

        runner
            .run(&any::<[u64; 16]>(), |fields| {
                let block = block_from_fields(fields);
                let encoded = block.encode();

                prop_assert_eq!(encoded.len(), ENCODED_LEN);
                prop_assert_eq!(&encoded[0..8], b"ICSQLITE");
                prop_assert_eq!(&encoded[8..12], &VERSION.to_le_bytes());
                prop_assert_eq!(&encoded[12..16], &SQLITE_PAGE_SIZE.to_le_bytes());
                assert_u64_field_offsets(&encoded, &block)?;
                prop_assert_eq!(Superblock::decode(&encoded), block.clone());

                let mut changed_meta = block.clone();
                changed_meta.meta_checksum ^= u64::MAX;
                prop_assert_eq!(
                    changed_meta.compute_meta_checksum(),
                    block.compute_meta_checksum()
                );

                let mut checksum_input = encoded;
                checksum_input[152..160].copy_from_slice(&0_u64.to_le_bytes());
                prop_assert_eq!(
                    block.compute_meta_checksum(),
                    fnv1a64(&checksum_input[..block.encoded_len()])
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    #[serial_test::serial]
    fn load_rejects_raw_zero_extent_count_above_limit() {
        crate::stable::memory::reset_for_tests();
        crate::stable::memory::init(crate::stable::memory::memory_for_tests()).unwrap();

        let block = Superblock::fresh();
        let mut encoded = block.encode();
        encoded[144..152].copy_from_slice(&((MAX_ZERO_EXTENTS as u64) + 1).to_le_bytes());
        crate::stable::memory::write(SUPERBLOCK_OFFSET, &encoded).unwrap();
        clear_superblock_cache();

        assert!(matches!(
            Superblock::load(),
            Err(StableMemoryError::MetaChecksumMismatch)
        ));
    }

    #[test]
    #[serial_test::serial]
    fn load_classifies_foreign_magic_before_v8_zero_extent_count() {
        crate::stable::memory::reset_for_tests();
        crate::stable::memory::init(crate::stable::memory::memory_for_tests()).unwrap();

        let block = Superblock::fresh();
        let mut encoded = block.encode();
        encoded[0..8].copy_from_slice(b"NOTSQLIT");
        encoded[144..152].copy_from_slice(&((MAX_ZERO_EXTENTS as u64) + 1).to_le_bytes());
        crate::stable::memory::write(SUPERBLOCK_OFFSET, &encoded).unwrap();
        clear_superblock_cache();

        assert!(matches!(
            Superblock::load(),
            Err(StableMemoryError::ForeignStableMemoryImage)
        ));
    }

    #[test]
    #[serial_test::serial]
    fn load_classifies_older_layout_before_v8_zero_extent_count() {
        crate::stable::memory::reset_for_tests();
        crate::stable::memory::init(crate::stable::memory::memory_for_tests()).unwrap();

        let mut block = Superblock::fresh();
        block.layout_version = 6;
        block.meta_checksum = block.compute_meta_checksum();
        let mut encoded = block.encode();
        encoded[144..152].copy_from_slice(&0xDEAD_BEEF_DEAD_BEEFu64.to_le_bytes());
        crate::stable::memory::write(SUPERBLOCK_OFFSET, &encoded).unwrap();
        clear_superblock_cache();

        assert!(matches!(
            Superblock::load(),
            Err(StableMemoryError::UnsupportedLayoutVersion(6))
        ));
    }

    #[test]
    #[serial_test::serial]
    fn load_rejects_older_superblock_version() {
        assert_rejects_superblock_version(7);
    }

    #[test]
    #[serial_test::serial]
    fn load_rejects_newer_superblock_version() {
        assert_rejects_superblock_version(9);
    }

    #[test]
    #[serial_test::serial]
    fn commit_db_image_rejects_over_limit_zero_extents_without_publish() {
        crate::stable::memory::reset_for_tests();
        crate::stable::memory::init(crate::stable::memory::memory_for_tests()).unwrap();

        let before = Superblock::load().unwrap();
        let mut next_start = 0_u64;
        let extents = (0..=MAX_ZERO_EXTENTS)
            .map(|_| {
                let extent = ZeroExtent {
                    start_page: next_start,
                    end_page: next_start + 1,
                };
                next_start += 2;
                extent
            })
            .collect::<Vec<_>>();

        let result = Superblock::commit_db_image(before.db_base_offset, before.db_size, extents);

        assert!(matches!(
            result,
            Err(StableMemoryError::ZeroExtentLimitExceeded {
                limit: MAX_ZERO_EXTENTS
            })
        ));
        clear_superblock_cache();
        assert_eq!(Superblock::load().unwrap(), before);
    }

    #[test]
    #[serial_test::serial]
    fn store_db_image_without_tx_rejects_unnormalized_zero_extents_without_publish() {
        crate::stable::memory::reset_for_tests();
        crate::stable::memory::init(crate::stable::memory::memory_for_tests()).unwrap();

        let before = Superblock::load().unwrap();
        let extents = vec![
            ZeroExtent {
                start_page: 2,
                end_page: 3,
            },
            ZeroExtent {
                start_page: 1,
                end_page: 2,
            },
        ];

        let result =
            Superblock::store_db_image_without_tx(before.db_base_offset, before.db_size, extents);

        assert!(matches!(
            result,
            Err(StableMemoryError::MetaChecksumMismatch)
        ));
        clear_superblock_cache();
        assert_eq!(Superblock::load().unwrap(), before);
    }

    fn assert_u64_field_offsets(
        encoded: &[u8; ENCODED_LEN],
        block: &Superblock,
    ) -> Result<(), TestCaseError> {
        let fields = [
            (16, block.db_size),
            (24, block.schema_version),
            (32, block.last_tx_id),
            (40, block.flags),
            (48, block.checksum),
            (56, block.import_expected_checksum),
            (64, block.import_written_until),
            (72, block.import_total_size),
            (80, block.import_base_offset),
            (88, block.checksum_refresh_offset),
            (96, block.checksum_refresh_hash),
            (104, block.checksum_refresh_tx_id),
            (112, block.db_base_offset),
            (120, block.page_table_offset),
            (128, block.page_count),
            (136, block.layout_version),
            (144, block.zero_extents.len() as u64),
            (152, block.meta_checksum),
        ];

        for (offset, expected) in fields {
            let actual = u64::from_le_bytes(eight_slice(encoded, offset));
            prop_assert_eq!(actual, expected);
        }
        Ok(())
    }

    fn assert_rejects_superblock_version(version: u32) {
        crate::stable::memory::reset_for_tests();
        crate::stable::memory::init(crate::stable::memory::memory_for_tests()).unwrap();

        let mut block = Superblock::fresh();
        block.version = version;
        block.meta_checksum = block.compute_meta_checksum();
        let encoded = block.encode();
        crate::stable::memory::write(SUPERBLOCK_OFFSET, &encoded[..block.encoded_len()]).unwrap();
        clear_superblock_cache();

        assert!(matches!(
            Superblock::load(),
            Err(StableMemoryError::UnsupportedLayoutVersion(found)) if found == u64::from(version)
        ));
    }

    fn block_from_fields(fields: [u64; 16]) -> Superblock {
        let mut block = Superblock::fresh();
        block.db_size = fields[0];
        block.schema_version = fields[1];
        block.last_tx_id = fields[2];
        block.flags = fields[3];
        block.checksum = fields[4];
        block.import_expected_checksum = fields[5];
        block.import_written_until = fields[6];
        block.import_total_size = fields[7];
        block.import_base_offset = fields[8];
        block.checksum_refresh_offset = fields[9];
        block.checksum_refresh_hash = fields[10];
        block.checksum_refresh_tx_id = fields[11];
        block.db_base_offset = fields[12];
        block.page_table_offset = fields[13];
        block.page_count = fields[14];
        block.layout_version = fields[15];
        block.meta_checksum = block.compute_meta_checksum();
        block
    }
}
