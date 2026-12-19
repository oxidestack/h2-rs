//! Port of `org.h2.test.store.TestRandomMapOps` (H2 2.3.230): random operations on an `MVMap` checked against a
//! `TreeMap`, with the same `Random` seeds (the first is 0, each next one `r.nextLong()` of the same generator).
//! H2 runs it on `memFS:` (its in-memory file system); here the store file is a temporary file, which exercises the
//! same file-store code. `Integer` keys are `LongDataType` keys, as in `test_mvstore.rs`.

mod common;

use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Included, Unbounded};

use common::JavaRandom;
use h2database::mvstore::{DataType, Datum, MapId, MvStore, StoreConfig};

fn l(x: i64) -> Datum {
    Datum::Long(x)
}

fn st(x: &str) -> Datum {
    Datum::Str(x.to_string())
}

fn long(d: Option<Datum>) -> Option<i64> {
    d.map(|d| d.as_long().unwrap())
}

const KEYS_PER_PAGE: i64 = 7;

/// `TestRandomMapOps.openStore`: `keysPerPage(7).autoCommitDisabled()`, retention time 1000.
fn open_store(file: &std::path::Path) -> MvStore {
    let mut s =
        MvStore::open_with(file, StoreConfig { keys_per_page: KEYS_PER_PAGE as usize, ..Default::default() }).unwrap();
    s.set_retention_time(1000);
    s
}

fn data(s: &mut MvStore) -> MapId {
    s.open_map("data", DataType::Long, DataType::String).unwrap()
}

type Reference = BTreeMap<i64, String>;

/// `TestRandomMapOps.assertEquals(msg, entrySet, cursor)`.
fn check_cursor(msg: &str, expected: Vec<(i64, String)>, cursor: h2database::mvstore::store::Cursor<'_>) {
    let mut cursor = cursor;
    for (cnt, (k, v)) in expected.into_iter().enumerate() {
        let (ck, cv) = cursor.next().unwrap_or_else(|| panic!("{msg} {cnt}")).unwrap();
        assert_eq!(l(k), ck, "{msg} {cnt}");
        assert_eq!(st(&v), cv, "{msg} {cnt}");
    }
    assert!(cursor.next().is_none(), "{msg}");
}

fn entries(map: &Reference, from: std::ops::Bound<i64>, to: std::ops::Bound<i64>) -> Vec<(i64, String)> {
    map.range((from, to)).map(|(k, v)| (*k, v.clone())).collect()
}

fn run_ops(file: &std::path::Path, loop_count: i64, seed: i64, r: &mut JavaRandom) {
    *r = JavaRandom::new(seed);
    let mut op = 0i64;
    let mut s = open_store(file);
    let keys_per_page = KEYS_PER_PAGE as i32;
    let key_range = 2000;
    let mut m = data(&mut s);
    let mut map = Reference::new();
    let mut recent_keys = vec![0i64; 2 * keys_per_page as usize];
    while op < loop_count {
        let mut k = r.next_int(3 * key_range / 2) as i64;
        if k >= key_range as i64 {
            k = recent_keys[k as usize % recent_keys.len()];
        } else {
            let n = recent_keys.len();
            recent_keys[op as usize % n] = k;
        }
        let mut v = format!("{k}_Value_{op}");
        let ty = r.next_int(15);
        match ty {
            0..=3 => {
                s.put(m, l(k), st(&v)).unwrap();
                map.insert(k, v.clone());
            }
            4 | 5 => {
                s.remove(m, &l(k)).unwrap();
                map.remove(&k);
            }
            6 => {
                s.compact(90, 1024).unwrap();
            }
            7 => {
                if op % 64 == 0 {
                    s.clear(m).unwrap();
                    map.clear();
                }
            }
            8 => {
                s.commit().unwrap();
            }
            9 => {
                s.commit().unwrap();
                s.close().unwrap();
                s = open_store(file);
                m = data(&mut s);
            }
            10 => {
                s.commit().unwrap();
                s.compact_file(0).unwrap();
            }
            11 => {
                let range_size = r.next_int(2 * keys_per_page);
                let step = if r.next_boolean() { 1 } else { -1 };
                for _ in 0..range_size {
                    s.put(m, l(k), st(&v)).unwrap();
                    map.insert(k, v.clone());
                    k += step;
                    v = format!("{k}_Value_{op}");
                }
            }
            12 => {
                let range_size = r.next_int(2 * keys_per_page);
                let step = if r.next_boolean() { 1 } else { -1 };
                for _ in 0..range_size {
                    s.remove(m, &l(k)).unwrap();
                    map.remove(&k);
                    k += step;
                }
            }
            _ => {
                let key_list: Vec<i64> = map.keys().copied().collect();
                let index = match key_list.binary_search(&k) {
                    Ok(i) => i as i64,
                    Err(i) => -(i as i64) - 1,
                };
                let index2 = s.key_index(m, &l(k)).unwrap();
                assert_eq!(index, index2);
                if index >= 0 {
                    let k2 = long(s.key_at(m, index).unwrap()).unwrap();
                    assert_eq!(k2, k);
                }
            }
        }
        let mm = |s: &MvStore, min: bool, excl: bool| long(s.min_max_key(m, &l(k), min, excl).unwrap());
        assert_eq!(map.get(&k).map(|x| st(x)), s.get(m, &l(k)).unwrap());
        assert_eq!(map.range(k..).next().map(|(x, _)| *x), mm(&s, false, false));
        assert_eq!(map.range(..=k).next_back().map(|(x, _)| *x), mm(&s, true, false));
        assert_eq!(map.range((Excluded(k), Unbounded)).next().map(|(x, _)| *x), mm(&s, false, true));
        assert_eq!(map.range(..k).next_back().map(|(x, _)| *x), mm(&s, true, true));
        assert_eq!(map.is_empty(), s.size_of(m).unwrap() == 0);
        assert_eq!(map.len() as i64, s.size_of(m).unwrap());
        if !map.is_empty() {
            assert_eq!(map.keys().next().copied(), long(s.first_last_key(m, true).unwrap()));
            assert_eq!(map.keys().next_back().copied(), long(s.last_key(m).unwrap()));
        }

        let from = if r.next_boolean() {
            r.next_int(key_range) as i64
        } else {
            k + r.next_int(2 * keys_per_page) as i64 - keys_per_page as i64
        };
        let to = if r.next_boolean() {
            r.next_int(key_range) as i64
        } else {
            from + r.next_int(2 * keys_per_page) as i64 - keys_per_page as i64
        };

        let root = s.root(m).unwrap();
        let cur = |f: Option<i64>, t: Option<i64>, rev: bool| {
            s.cursor_at(m, &root, f.map(l).as_ref(), t.map(l).as_ref(), rev).unwrap()
        };
        if from <= to {
            check_cursor(
                &format!("({from}, null)"),
                entries(&map, Included(from), Unbounded),
                cur(Some(from), None, false),
            );
            check_cursor(
                &format!("(null, {from})"),
                entries(&map, Unbounded, Included(from)),
                cur(None, Some(from), false),
            );
            check_cursor(
                &format!("({from}, {to})"),
                entries(&map, Included(from), Included(to)),
                cur(Some(from), Some(to), false),
            );
        }
        if from >= to {
            let rev = |mut v: Vec<(i64, String)>| {
                v.reverse();
                v
            };
            check_cursor(
                &format!("rev ({from}, null)"),
                rev(entries(&map, Unbounded, Included(from))),
                cur(Some(from), None, true),
            );
            check_cursor(
                &format!("rev (null, {from})"),
                rev(entries(&map, Included(from), Unbounded)),
                cur(None, Some(from), true),
            );
            check_cursor(
                &format!("rev ({from}, {to})"),
                rev(entries(&map, Included(to), Included(from))),
                cur(Some(from), Some(to), true),
            );
        }
        op += 1;
    }
    s.close().unwrap();
}

/// `TestRandomMapOps.testOps`, the first of `testMap`'s runs (seed 0).
#[test]
fn test_ops() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = JavaRandom::new(0);
    run_ops(&dir.path().join("testRandomMapOps"), 500, 0, &mut r);
}

/// `TestRandomMapOps.testMap`: 100 runs, each seeded by the previous generator's `nextLong()`.
#[test]
fn test_map() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testRandomMapOps");
    let size = 500;
    let mut seed = 0;
    let mut r = JavaRandom::new(0);
    for _ in 0..100 {
        run_ops(&file, size, seed, &mut r);
        let _ = std::fs::remove_file(&file);
        seed = r.next_long();
    }
}
