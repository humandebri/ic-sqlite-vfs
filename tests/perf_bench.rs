use ic_sqlite_vfs::config::SQLITE_PAGE_SIZE;
use ic_sqlite_vfs::db::migrate::Migration;
use ic_sqlite_vfs::{DbHandle, DefaultMemoryImpl, MemoryId, MemoryManager};
use serial_test::serial;
use std::time::Instant;

const MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    sql: "CREATE TABLE bench(k TEXT PRIMARY KEY NOT NULL, v TEXT NOT NULL);",
}];

fn fresh_handle() -> DbHandle {
    let mem = MemoryManager::init(DefaultMemoryImpl::default()).get(MemoryId::new(1));
    DbHandle::init(mem).unwrap()
}

#[test]
#[ignore]
#[serial]
fn bench_hot_paths() {
    let page_len = SQLITE_PAGE_SIZE as usize;
    let page_buf = vec![0xAB_u8; page_len];

    // 1. End-to-end bulk page delta write + checksum refresh (2000 pages via apply_page_delta)
    let h = fresh_handle();
    let pages: Vec<(u32, &[u8])> = (1..=2000_u32).map(|p| (p, page_buf.as_slice())).collect();
    let t0 = Instant::now();
    let _cs = h.apply_page_delta(SQLITE_PAGE_SIZE, 2000, &pages).unwrap();
    println!(
        "BENCH end_to_end_apply_delta_2000_pages: {:?}",
        t0.elapsed()
    );

    // 1b. Overlay-backed SQLite write transaction (many dirty pages buffered in overlay)
    let h = fresh_handle();
    h.migrate(MIGRATIONS).unwrap();
    let blob = "x".repeat(3000);
    let t0 = Instant::now();
    h.update(|conn| {
        let mut stmt = conn.prepare("INSERT INTO bench(k, v) VALUES (?1, ?2)")?;
        for i in 0..500_u64 {
            let k = format!("ov{i:06}");
            stmt.execute_text_text(&k, &blob)?;
        }
        Ok(())
    })
    .unwrap();
    println!("BENCH overlay_tx_500_large_rows: {:?}", t0.elapsed());

    // 2. Sparse/zero-masked checksum (2000 pages, only page 1 and 2000 non-zero)
    let h = fresh_handle();
    let sparse_pages: Vec<(u32, &[u8])> =
        vec![(1, page_buf.as_slice()), (2000, page_buf.as_slice())];
    h.apply_page_delta(SQLITE_PAGE_SIZE, 2000, &sparse_pages)
        .unwrap();
    let t0 = Instant::now();
    let mut acc = 0_u64;
    for _ in 0..20 {
        acc ^= h.db_checksum().unwrap();
    }
    println!(
        "BENCH sparse_2000_pages_checksum_x20: {:?} (acc={acc})",
        t0.elapsed()
    );

    // 3. Zero-extent heavy commit: 500 disjoint zero extents + 500 dirty pages overwriting them
    let h = fresh_handle();
    let even_pages: Vec<(u32, &[u8])> = (0..500_u32)
        .map(|i| (i * 2 + 1, page_buf.as_slice()))
        .collect();
    h.apply_page_delta(SQLITE_PAGE_SIZE, 1000, &even_pages)
        .unwrap();
    let odd_pages: Vec<(u32, &[u8])> = (0..500_u32)
        .map(|i| (i * 2 + 2, page_buf.as_slice()))
        .collect();
    let t0 = Instant::now();
    h.apply_page_delta(SQLITE_PAGE_SIZE, 1000, &odd_pages)
        .unwrap();
    println!("BENCH zero_extent_500_dirty_500_commit: {:?}", t0.elapsed());

    // 4. SQLite batch insert 10,000 rows + 10,000 point reads
    let h = fresh_handle();
    h.migrate(MIGRATIONS).unwrap();
    let t0 = Instant::now();
    h.update(|conn| {
        let mut stmt = conn.prepare("INSERT INTO bench(k, v) VALUES (?1, ?2)")?;
        for i in 0..10_000_u64 {
            let k = format!("k{i:08}");
            let v = format!("value-{i:08}-stable-vfs");
            stmt.execute_text_text(&k, &v)?;
        }
        Ok(())
    })
    .unwrap();
    println!("BENCH sqlite_batch_insert_10k: {:?}", t0.elapsed());

    let t0 = Instant::now();
    h.query(|conn| {
        let mut stmt = conn.prepare("SELECT v FROM bench WHERE k = ?1")?;
        for i in 0..10_000_u64 {
            let k = format!("k{i:08}");
            assert!(stmt.query_optional_string_text(&k)?.is_some());
        }
        Ok(())
    })
    .unwrap();
    println!("BENCH sqlite_point_read_10k: {:?}", t0.elapsed());
}
