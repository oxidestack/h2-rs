//! Port of `org.h2.test.store.TestMVStoreTool` (H2 2.3.230): `testCompact` and `testRollback` (`testDump` is the
//! tool's text output and stays out). Values are upstream's: 20_000 entries (the size when `config.big` is off),
//! `"Hello World " + i * 10`, 20 extra maps `data0..data19` of `i * i` entries, 3000-character strings of `c` and
//! `H`, 20_000 entries rewritten once. `Integer` keys and `String` values are `ObjectDataType` (`JavaObject`)
//! values, as H2's generic maps read them.
//!
//! Differences, each forced by this port:
//! - `testCompact`'s `MVRTreeMap` named `rtree` (ten `SpatialKey`s) is an R-tree map with `ObjectDataType` values
//!; `MVStoreTool.compact` copies pages as raw bytes, this port decodes them, so the compactions
//!   are given the map's types (`compact_with_types`, `compact_in_place_with_types`).
//! - H2's `assertEquals(MVStore a, MVStore b)` opens both maps from `a` (`mb = a.openMap(mapName)`), so it compares
//!   `a` with itself; here `mb` comes from `b`, which is the check the test means.
//! - `pageSplitSize(1000)` is accepted and has no effect (H2 2.3.230 reads it nowhere).

mod common;

use std::collections::HashMap;
use std::path::Path;

use h2database::mvstore::rtree::{SpatialDataType, SpatialKey};
use h2database::mvstore::tool;
use h2database::mvstore::{DataType, Datum, JavaObject, MvStore, StoreConfig};

fn int(x: i64) -> Datum {
    Datum::Object(JavaObject::Integer(x as i32))
}

fn string(x: &str) -> Datum {
    Datum::Object(JavaObject::String(x.to_string()))
}

fn open_new(file: &Path) -> MvStore {
    let config = StoreConfig { page_split_size: 1000, auto_commit_delay: 0, ..StoreConfig::default() };
    MvStore::open_with(file, config).unwrap()
}

fn open_read_only(file: &Path) -> MvStore {
    MvStore::open_with(file, StoreConfig { read_only: true, ..StoreConfig::default() }).unwrap()
}

fn size(file: &Path) -> i64 {
    std::fs::metadata(file).unwrap().len() as i64
}

fn assert_same_stores(a: &mut MvStore, b: &mut MvStore) {
    let names = a.map_names().unwrap();
    assert_eq!(names.len(), b.map_names().unwrap().len());
    for name in names {
        let (ma, mb) = if name.starts_with("rtree") {
            (a.open_rtree_map(&name, 2, DataType::Object).unwrap(), b.open_rtree_map(&name, 2, DataType::Object).unwrap())
        } else {
            (
                a.open_map(&name, DataType::Object, DataType::Object).unwrap(),
                b.open_map(&name, DataType::Object, DataType::Object).unwrap(),
            )
        };
        assert_eq!(a.size_of(ma).unwrap(), b.size_of(mb).unwrap(), "{name}");
        for (k, v) in a.entries(ma).unwrap() {
            let x = b.get(mb, &k).unwrap().unwrap_or_else(|| panic!("{name}: {k:?} missing"));
            assert_eq!(v, x, "{name}");
        }
    }
}

#[test]
fn test_compact() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testCompact.h3");
    let file_new = dir.path().join("testCompact.h3.new");
    let file_compressed = dir.path().join("testCompact.h3.new.compress");

    let mut s = open_new(&file);
    s.set_retention_time(0);
    let map = s.open_map("data", DataType::Object, DataType::Object).unwrap();
    let size_n = 20_000;
    for i in 0..size_n {
        s.put(map, int(i), string(&format!("Hello World {}", i * 10))).unwrap();
        if i % 10000 == 0 {
            s.commit().unwrap();
        }
    }
    let mut i = 0;
    while i < size_n {
        s.remove(map, &int(i)).unwrap();
        if i % 10000 == 0 {
            s.commit().unwrap();
        }
        i += 2;
    }
    for i in 0..20 {
        let map = s.open_map(&format!("data{i}"), DataType::Object, DataType::Object).unwrap();
        for j in 0..i * i {
            s.put(map, int(j), string(&format!("Hello World {}", j * 10))).unwrap();
        }
        s.commit().unwrap();
    }
    let r_tree = s.open_rtree_map("rtree", 2, DataType::Object).unwrap();
    let mut r = common::JavaRandom::new(1);
    for i in 0..10 {
        let x = r.next_float();
        let y = r.next_float();
        let width = r.next_float() / 10.0;
        let height = r.next_float() / 10.0;
        let k = SpatialKey::new(i, &[x, x + width, y, y + height]);
        s.put(r_tree, Datum::Spatial(k), string(&format!("Hello World {}", i * 10))).unwrap();
        if i % 3 == 0 {
            s.commit().unwrap();
        }
    }
    s.close().unwrap();

    let types: HashMap<String, (DataType, DataType)> =
        HashMap::from([("rtree".to_string(), (DataType::Spatial(SpatialDataType::new(2).unwrap()), DataType::Object))]);
    tool::compact_with_types(&file, &file_new, false, &types).unwrap();
    tool::compact_with_types(&file, &file_compressed, true, &types).unwrap();
    let (size1, size2, size3) = (size(&file), size(&file_new), size(&file_compressed));
    assert!(size2 < size1 && size3 < size2, "size1: {size1} size2: {size2} size3: {size3}");

    tool::compact_in_place_with_types(&file_new, false, &types).unwrap();
    assert!(100 * (size2 - size(&file_new)).abs() / size2 < 1);
    tool::compact_in_place_with_types(&file_compressed, true, &types).unwrap();
    assert_eq!(size3, size(&file_compressed));

    let mut s1 = open_read_only(&file);
    let mut s2 = open_read_only(&file_new);
    let mut s3 = open_read_only(&file_compressed);
    assert_same_stores(&mut s1, &mut s2);
    assert_same_stores(&mut s1, &mut s3);
    s1.close().unwrap();
    s2.close().unwrap();
    s3.close().unwrap();
}

#[test]
fn test_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testDump.h4");
    let big_c = "c".repeat(3000);
    let big_h = "H".repeat(3000);
    let mut s = open_new(&file);
    s.set_retention_time(0);
    let map = s.open_map("data", DataType::Object, DataType::Object).unwrap();
    // Insert some data. Using big strings with "H" and "c" to validate the fix of #3931
    let nb_entries = 20_000;
    for i in 0..nb_entries {
        s.put(map, int(i), string(if i % 2 == 0 { &big_c } else { &big_h })).unwrap();
    }
    s.commit().unwrap();
    // Let's rewrite the data to trigger some chunk compaction & drop
    for i in 0..nb_entries {
        s.put(map, int(i), string(if i % 2 == 0 { &big_h } else { &big_c })).unwrap();
    }
    s.commit().unwrap();
    s.close().unwrap();
    let mut log = Vec::new();
    // no panic (H2: no NullPointerException), nothing logged
    let version = tool::rollback(&file, i64::MAX, &mut log);
    assert!(log.is_empty(), "{}", String::from_utf8_lossy(&log));
    assert!(version > 0, "{version}");
}

/// Not in upstream: the files the tool writes are read by H2 2.3.230 itself (`H2Tool dump`), with the entries a
/// Rust read of the source gives; `rollback` to the first version leaves that version's data.
#[test]
fn files_written_by_the_tool_are_read_by_h2() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("src.mv");
    let mut s = open_new(&file);
    s.set_retention_time(0);
    let map = s.open_map("data", DataType::Long, DataType::String).unwrap();
    for i in 0..3000 {
        s.put(map, Datum::Long(i), Datum::Str(format!("v1 {i}"))).unwrap();
    }
    s.commit().unwrap();
    let v1 = s.current_version();
    let dump_v1 = {
        let mut out = String::new();
        for (k, v) in s.entries(map).unwrap() {
            out.push_str(&format!("{}\t{}\n", k.as_long().unwrap(), v.as_str().unwrap()));
        }
        out
    };
    for i in 0..3000 {
        s.put(map, Datum::Long(i), Datum::Str(format!("v2 {i}"))).unwrap();
    }
    s.commit().unwrap();
    let mut dump_v2 = String::new();
    for (k, v) in s.entries(map).unwrap() {
        dump_v2.push_str(&format!("{}\t{}\n", k.as_long().unwrap(), v.as_str().unwrap()));
    }
    s.close().unwrap();

    let types = HashMap::from([("data".to_string(), (DataType::Long, DataType::String))]);
    let compacted = dir.path().join("compacted.mv");
    tool::compact_with_types(&file, &compacted, true, &types).unwrap();
    let h2 = |f: &Path| common::h2_tool(&["dump", common::path_str(f), "data", "long", "string"]);
    assert_eq!(h2(&compacted), dump_v2);

    let mut log = Vec::new();
    let version = tool::rollback(&file, v1, &mut log);
    assert!(log.is_empty());
    assert_eq!(version, v1);
    let temp = dir.path().join("src.mv.temp");
    assert_eq!(h2(&temp), dump_v1);
}
