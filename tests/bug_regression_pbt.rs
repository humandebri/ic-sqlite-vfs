//! Property-based regression suite covering every bug class fixed in git history,
//! plus newly discovered implicit invariant counterexamples.

use ic_sqlite_vfs::config::{SQLITE_PAGE_SIZE, STABLE_PAGE_SIZE, SUPERBLOCK_SIZE};
use ic_sqlite_vfs::db::migrate::Migration;
use ic_sqlite_vfs::test_support::{
    lock, memory, meta, Memory, StableMemoryError, Superblock, VectorMemory,
};
use ic_sqlite_vfs::{
    params, DbError, DbHandle, DefaultMemoryImpl, MemoryId, MemoryManager, MemoryManagerInitError,
};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serial_test::serial;
use std::collections::BTreeMap;

fn fresh_handle() -> DbHandle {
    let mem = MemoryManager::init(DefaultMemoryImpl::default()).get(MemoryId::new(1));
    DbHandle::init(mem).unwrap()
}

/// Regression for commits `bc979e3` & `cb43bee`:
/// Nested read queries must track reentrancy depth accurately even on errors,
/// and any write/refresh attempted while a read connection is active must fail
/// with `DbError::ReadConnectionInUse`.
#[test]
#[serial]
fn pbt_read_connection_reentrancy_and_nested_queries() {
    let mut runner = TestRunner::new(Config {
        cases: 32,
        ..Config::default()
    });
    let strategy = (1_usize..=5, 0_u8..=2, any::<bool>());
    runner
        .run(&strategy, |(depth, write_kind, fail_inner)| {
            let h = fresh_handle();
            h.update(|c| c.execute_batch("CREATE TABLE t(k INT PRIMARY KEY, v INT)"))
                .unwrap();
            h.update(|c| c.execute("INSERT INTO t VALUES (1, 10)", params![]))
                .unwrap();

            fn recurse(
                h: DbHandle,
                remaining: usize,
                write_kind: u8,
                fail_inner: bool,
            ) -> Result<i64, DbError> {
                h.query(|conn| {
                    let v = conn.query_scalar::<i64>("SELECT v FROM t WHERE k = 1", params![])?;
                    // Any mutation attempt inside active query must be rejected.
                    let mutation_res = match write_kind {
                        0 => h.update(|_| Ok(())).map(|_| ()),
                        1 => h.refresh_checksum().map(|_| ()),
                        _ => h.refresh_checksum_chunk(16_384).map(|_| ()),
                    };
                    assert!(matches!(mutation_res, Err(DbError::ReadConnectionInUse)));

                    if remaining > 1 {
                        recurse(h, remaining - 1, write_kind, fail_inner)
                    } else if fail_inner {
                        Err(DbError::NotFound)
                    } else {
                        Ok(v)
                    }
                })
            }

            let res = recurse(h, depth, write_kind, fail_inner);
            if fail_inner {
                prop_assert!(matches!(res, Err(DbError::NotFound)));
            } else {
                prop_assert_eq!(res.unwrap(), 10);
            }

            // After all nested read guards drop, update MUST succeed again.
            h.update(|c| c.execute("UPDATE t SET v = 20 WHERE k = 1", params![]))
                .unwrap();
            let after = h
                .query(|c| c.query_scalar::<i64>("SELECT v FROM t WHERE k = 1", params![]))
                .unwrap();
            prop_assert_eq!(after, 20);
            Ok(())
        })
        .unwrap();
}

/// Regression for commits `3548521` & `4fa91a4`:
/// MemoryManager grow/read/write across arbitrary bucket sizes and interleaved
/// memories must match a reference Vec<u8> model, reject bucket_size=0, and
/// leave state unchanged on failed overflow grows.
#[test]
fn pbt_memory_manager_bucket_cache_and_bounds_no_overflow() {
    let mut runner = TestRunner::new(Config {
        cases: 32,
        ..Config::default()
    });
    let strategy = (
        prop::sample::select(vec![1_u16, 2, 3, 4, 8, 16, 128]),
        proptest::collection::vec((0_u8..3, 1_u64..=4, any::<u8>()), 1..=16),
    );
    runner
        .run(&strategy, |(bucket_size, ops)| {
            // bucket_size == 0 must be rejected by init_strict_with_bucket_size.
            let zero_err = MemoryManager::init_strict_with_bucket_size(VectorMemory::default(), 0);
            prop_assert!(matches!(
                zero_err,
                Err(MemoryManagerInitError::BucketSizeIsZero)
            ));

            let backing = VectorMemory::default();
            let mm = MemoryManager::init_strict_with_bucket_size(backing.clone(), bucket_size)
                .unwrap();
            let mut models: [Vec<u8>; 3] = [Vec::new(), Vec::new(), Vec::new()];
            let mems = [
                mm.get(MemoryId::new(0)),
                mm.get(MemoryId::new(1)),
                mm.get(MemoryId::new(2)),
            ];

            for (idx, grow_pages, fill) in ops {
                let i = idx as usize;
                let old_pages = mems[i].size();
                // Overflow grow must return -1 without mutating size.
                prop_assert_eq!(mems[i].grow(u64::MAX), -1);
                prop_assert_eq!(mems[i].size(), old_pages);

                let prev = mems[i].grow(grow_pages);
                prop_assert_eq!(prev, old_pages as i64);
                let old_len = models[i].len();
                let new_len = old_len + (grow_pages * STABLE_PAGE_SIZE) as usize;
                models[i].resize(new_len, 0);

                // Write across boundary of old_len if possible.
                let write_off = old_len.saturating_sub(17);
                let payload = [fill; 64];
                mems[i].write(write_off as u64, &payload);
                models[i][write_off..write_off + payload.len()].copy_from_slice(&payload);
            }

            // Reload from backing memory and verify full equivalence.
            let reloaded = MemoryManager::init_strict(backing).unwrap();
            for i in 0..3 {
                let vm = reloaded.get(MemoryId::new(i as u8));
                prop_assert_eq!(vm.size() * STABLE_PAGE_SIZE, models[i].len() as u64);
                if !models[i].is_empty() {
                    let mut buf = vec![0_u8; models[i].len()];
                    vm.read(0, &mut buf);
                    prop_assert_eq!(buf, models[i].as_slice());
                }
            }
            Ok(())
        })
        .unwrap();
}

/// Regression for commits `9e73747` & `88cf44c`:
/// Corrupt MemoryManager headers, allocation tables, and truncated backing
/// memory must always return Err from `init_strict` without panicking.
#[test]
fn pbt_memory_manager_corrupt_header_and_truncated_backing_rejected() {
    let mut runner = TestRunner::new(Config {
        cases: 64,
        ..Config::default()
    });
    let strategy = (1_u16..=8, 0_u8..7);
    runner
        .run(&strategy, |(bucket_size, fault)| {
            let backing = VectorMemory::default();
            let mm =
                MemoryManager::init_strict_with_bucket_size(backing.clone(), bucket_size).unwrap();
            let m0 = mm.get(MemoryId::new(0));
            prop_assert!(m0.grow(u64::from(bucket_size) + 1) >= 0);

            let mut raw = backing.borrow().clone();
            match fault {
                0 => raw[0] ^= 0xFF, // bad magic
                1 => raw[3] = 99,    // unsupported version
                2 => {
                    // allocated_buckets > MAX_NUM_BUCKETS (32768)
                    raw[4..6].copy_from_slice(&32_769_u16.to_le_bytes());
                }
                3 => {
                    // bucket_size_in_pages == 0
                    raw[6..8].copy_from_slice(&0_u16.to_le_bytes());
                }
                4 => {
                    // allocated bucket 0 has no owner (255)
                    let alloc_off = 3 + 1 + 2 + 2 + 32 + 255 * 8;
                    raw[alloc_off] = 255;
                }
                5 => {
                    // unallocated bucket 100 has an owner (0)
                    let alloc_off = 3 + 1 + 2 + 2 + 32 + 255 * 8 + 100;
                    raw[alloc_off] = 0;
                }
                _ => {
                    // truncated backing memory (drop last page)
                    let new_len = raw.len() - STABLE_PAGE_SIZE as usize;
                    raw.truncate(new_len);
                }
            }
            let corrupt = VectorMemory::new(std::cell::RefCell::new(raw));
            prop_assert!(MemoryManager::init_strict(corrupt).is_err());
            Ok(())
        })
        .unwrap();
}

/// Regression for commit `3548521`:
/// Cached statements must remain reusable after constraint errors and match
/// an independent BTreeMap model.
#[test]
#[serial]
fn pbt_cached_statement_reuse_after_errors() {
    let mut runner = TestRunner::new(Config {
        cases: 24,
        ..Config::default()
    });
    let strategy = proptest::collection::vec((0_u8..3, 0_u8..8, 0_i64..100), 1..=30);
    runner
        .run(&strategy, |ops| {
            let h = fresh_handle();
            h.update(|c| c.execute_batch("CREATE TABLE kv(k TEXT PRIMARY KEY, v INT NOT NULL)"))
                .unwrap();
            let mut model: BTreeMap<String, i64> = BTreeMap::new();

            h.update(|c| {
                for (kind, key_id, val) in ops {
                    let k = format!("k{key_id}");
                    match kind {
                        0 => {
                            let mut s =
                                c.prepare_cached("INSERT INTO kv(k, v) VALUES (?1, ?2)")?;
                            let res = s.execute(params![k.as_str(), val]);
                            if model.contains_key(&k) {
                                assert!(matches!(res, Err(DbError::Constraint(_))));
                            } else {
                                res?;
                                model.insert(k, val);
                            }
                        }
                        1 => {
                            let mut s = c.prepare_cached("UPDATE kv SET v = ?1 WHERE k = ?2")?;
                            s.execute(params![val, k.as_str()])?;
                            if let Some(entry) = model.get_mut(&k) {
                                *entry = val;
                            }
                        }
                        _ => {
                            let mut s = c.prepare_cached("SELECT v FROM kv WHERE k = ?1")?;
                            let got = s.query_optional_scalar::<i64>(params![k.as_str()])?;
                            assert_eq!(got, model.get(&k).copied());
                        }
                    }
                }
                Ok(())
            })
            .unwrap();

            for (k, v) in &model {
                let got = h
                    .query(|c| {
                        c.query_optional_scalar::<i64>(
                            "SELECT v FROM kv WHERE k = ?1",
                            params![k.as_str()],
                        )
                    })
                    .unwrap();
                prop_assert_eq!(got, Some(*v));
            }
            Ok(())
        })
        .unwrap();
}

/// Borrowed-binding fast path (`execute_text_text`) must clean up and remain
/// reusable on the same prepared statement after a duplicate-key constraint error.
#[test]
#[serial]
fn pbt_prepared_statement_execute_text_text_reuse_after_constraint_error() {
    let mut runner = TestRunner::new(Config {
        cases: 24,
        ..Config::default()
    });
    let strategy = proptest::collection::vec((0_u8..6, "[a-z0-9_-]{1,24}"), 2..=24);
    runner
        .run(&strategy, |ops| {
            let h = fresh_handle();
            h.update(|c| {
                c.execute_batch("CREATE TABLE kv_text(k TEXT PRIMARY KEY, v TEXT NOT NULL)")
            })
            .unwrap();
            let mut model: BTreeMap<String, String> = BTreeMap::new();

            h.update(|c| {
                let mut stmt = c.prepare("INSERT INTO kv_text(k, v) VALUES (?1, ?2)")?;
                for (key_id, val) in ops {
                    let k = format!("k{key_id}");
                    let res = stmt.execute_text_text(&k, &val);
                    if model.contains_key(&k) {
                        assert!(matches!(res, Err(DbError::Constraint(_))));
                    } else {
                        res?;
                        model.insert(k, val);
                    }
                }
                // Explicit sequence: insert fresh key, duplicate-key error, then another fresh key.
                stmt.execute_text_text("fresh_a", "val_a")?;
                model.insert("fresh_a".to_string(), "val_a".to_string());
                let dup = stmt.execute_text_text("fresh_a", "val_dup");
                assert!(matches!(dup, Err(DbError::Constraint(_))));
                stmt.execute_text_text("fresh_b", "val_b")?;
                model.insert("fresh_b".to_string(), "val_b".to_string());
                Ok(())
            })
            .unwrap();

            h.query(|c| {
                let mut q = c.prepare("SELECT v FROM kv_text WHERE k = ?1")?;
                for (k, v) in &model {
                    assert_eq!(q.query_optional_string_text(k)?, Some(v.clone()));
                }
                Ok(())
            })
            .unwrap();
            Ok(())
        })
        .unwrap();
}

/// Regression for commits `5a7af00`, `0432376`, `4e41f22` + FNV-1a zero-page folding:
/// Random sequences of page deltas (sparse writes, truncates, re-extends) must
/// never expose stale bytes and `db_checksum()` must match brute-force bytewise FNV-1a.
#[test]
#[serial]
fn pbt_v8_sparse_delta_and_fast_checksum_match_model() {
    let mut runner = TestRunner::new(Config {
        cases: 24,
        ..Config::default()
    });
    let strategy = proptest::collection::vec(
        (
            1_u32..=24,
            proptest::collection::vec((1_u32..=24, any::<u8>()), 0..=8),
        ),
        1..=10,
    );
    runner
        .run(&strategy, |steps| {
            let h = fresh_handle();
            let ps = SQLITE_PAGE_SIZE as usize;
            let mut model: Vec<u8> = Vec::new();

            for (commit_pages, writes) in steps {
                let mut bufs: Vec<(u32, Vec<u8>)> = Vec::new();
                for (pgno, byte) in writes {
                    if pgno <= commit_pages {
                        bufs.push((pgno, vec![byte; ps]));
                    }
                }
                let refs: Vec<(u32, &[u8])> = bufs
                    .iter()
                    .map(|(p, b)| (*p, b.as_slice()))
                    .collect();

                // Update reference model: writes first, then truncate/extend to commit_pages.
                for (pgno, buf) in &bufs {
                    let start = (*pgno as usize - 1) * ps;
                    let end = start + ps;
                    if model.len() < end {
                        model.resize(end, 0);
                    }
                    model[start..end].copy_from_slice(buf);
                }
                model.resize(commit_pages as usize * ps, 0);

                let got_cs = h
                    .apply_page_delta(SQLITE_PAGE_SIZE, commit_pages, &refs)
                    .unwrap();
                let expected_cs = meta::fnv1a64(&model);
                prop_assert_eq!(got_cs, expected_cs);
                prop_assert_eq!(h.db_checksum().unwrap(), expected_cs);
                prop_assert_eq!(h.page_count().unwrap(), commit_pages);

                // Spot-check first and last page contents.
                prop_assert_eq!(h.read_raw_page(1).unwrap(), &model[0..ps]);
                let last_start = (commit_pages as usize - 1) * ps;
                prop_assert_eq!(
                    h.read_raw_page(commit_pages).unwrap(),
                    &model[last_start..last_start + ps]
                );
            }
            Ok(())
        })
        .unwrap();
}

/// Regression for commit `e94cd4e` + newly discovered implicit invariant Counterexample A:
/// Superblock::load() must reject invalid sqlite_page_size, db_base_offset < SUPERBLOCK_SIZE,
/// mismatched page_count, import_written_until > import_total_size, and
/// checksum_refresh_offset > db_size even if meta_checksum is recomputed validly.
#[test]
#[serial]
fn pbt_superblock_implicit_invariants_enforced_on_load() {
    let mut runner = TestRunner::new(Config {
        cases: 32,
        ..Config::default()
    });
    let strategy = 0_u8..5;
    runner
        .run(&strategy, |kind| {
            memory::reset_for_tests();
            lock::reset_for_tests();
            memory::init(memory::memory_for_tests()).unwrap();

            let mut block = Superblock::fresh();
            block.store().unwrap();

            match kind {
                0 => block.sqlite_page_size = 4096,
                1 => block.db_base_offset = SUPERBLOCK_SIZE - 1,
                2 => {
                    block.db_size = u64::from(SQLITE_PAGE_SIZE);
                    block.page_count = 0; // mismatch
                }
                3 => {
                    block.flags = 1; // FLAG_IMPORTING
                    block.import_total_size = 100;
                    block.import_written_until = 101;
                }
                _ => {
                    block.flags = 1 << 2; // FLAG_CHECKSUM_REFRESHING
                    block.db_size = 100;
                    block.page_count = 1;
                    block.checksum_refresh_offset = 101;
                }
            }
            // Store writes a valid meta_checksum over the mutated fields.
            block.store().unwrap();
            // Clear cache by resetting and restoring raw bytes.
            let snap = memory::snapshot_for_tests();
            let restored = memory::restore_for_tests(snap);
            memory::init(restored).unwrap();

            let res = Superblock::load();
            prop_assert!(matches!(res, Err(StableMemoryError::MetaChecksumMismatch)));
            Ok(())
        })
        .unwrap();
}

/// Regression for commit `94571c4`:
/// Migration SQL checksums must detect any 1-byte mutation of an applied
/// migration while remaining idempotent for identical SQL.
#[test]
#[serial]
fn pbt_migration_checksum_detects_any_mutation() {
    let mut runner = TestRunner::new(Config {
        cases: 24,
        ..Config::default()
    });
    let strategy = (1_u64..=10, "[a-z]{3,10}");
    runner
        .run(&strategy, |(v1, suffix)| {
            let h = fresh_handle();
            let sql1: &'static str =
                Box::leak(format!("CREATE TABLE t_{suffix}(id INT PRIMARY KEY);").into_boxed_str());
            let sql1_mut: &'static str = Box::leak(
                format!("CREATE TABLE t_{suffix}(id INT PRIMARY KEY );").into_boxed_str(),
            );
            let m1 = [Migration {
                version: v1,
                sql: sql1,
            }];
            h.migrate(&m1).unwrap();
            // Re-running exact same migration is idempotent.
            h.migrate(&m1).unwrap();
            // Mutating even 1 space must fail checksum validation.
            let m1_mut = [Migration {
                version: v1,
                sql: sql1_mut,
            }];
            prop_assert!(h.migrate(&m1_mut).is_err());
            Ok(())
        })
        .unwrap();
}

/// Regression for newly discovered implicit invariant Counterexample 9:
/// A caught panic inside `UpdateConnection::savepoint` must roll back and release
/// the savepoint so partial mutations never leak into the outer committed transaction.
#[test]
#[serial]
fn pbt_savepoint_rolls_back_on_caught_panic() {
    let mut runner = TestRunner::new(Config {
        cases: 24,
        ..Config::default()
    });
    let strategy = (1_i64..1000, 1_i64..1000);
    runner
        .run(&strategy, |(outer_val, inner_val)| {
            let h = fresh_handle();
            h.update(|c| c.execute_batch("CREATE TABLE sp(v INT NOT NULL)"))
                .unwrap();
            h.update(|c| {
                c.execute("INSERT INTO sp VALUES (?1)", params![outer_val])?;
                let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _: Result<(), _> = c.savepoint(|inner| {
                        inner.execute("INSERT INTO sp VALUES (?1)", params![inner_val])?;
                        panic!("boom inside savepoint");
                    });
                }));
                assert!(caught.is_err());
                Ok(())
            })
            .unwrap();

            let rows = h
                .query(|c| c.query_column::<i64>("SELECT v FROM sp", params![]))
                .unwrap();
            prop_assert_eq!(rows, vec![outer_val]);
            Ok(())
        })
        .unwrap();
}
