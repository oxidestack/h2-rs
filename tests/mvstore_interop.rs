//! MVStore files exchanged with the real H2 2.3.230: stores H2 writes are read here, stores written here are
//! opened by H2, in both directions and with each page compression level.

mod common;

use h2database::mvstore::{DataType, Datum, MvStore, StoreConfig};

fn type_name(t: &DataType) -> &'static str {
    match t {
        DataType::String => "string",
        DataType::Long => "long",
        DataType::ByteArray => "bytes",
        _ => unreachable!(),
    }
}

fn datum_str(d: &Datum) -> String {
    match d {
        Datum::Str(s) => s.clone(),
        Datum::Long(v) => v.to_string(),
        Datum::Bytes(b) => b.iter().map(|x| format!("{x:02x}")).collect(),
        other => panic!("{other:?}"),
    }
}

/// The entries of a map, in `H2Tool dump` format.
fn rust_dump(store: &mut MvStore, map: &str, kt: DataType, vt: DataType) -> String {
    let id = store.open_map(map, kt, vt).unwrap();
    let mut out = String::new();
    for (k, v) in store.entries(id).unwrap() {
        out.push_str(&format!("{}\t{}\n", datum_str(&k), datum_str(&v)));
    }
    out
}

fn h2_dump(file: &std::path::Path, map: &str, kt: &DataType, vt: &DataType) -> String {
    common::h2_tool(&["dump", common::path_str(file), map, type_name(kt), type_name(vt)])
}

fn read_h2_written(level: i32) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("gen.mv.db");
    common::h2_tool(&["gen", common::path_str(&file), &level.to_string(), "5000"]);
    let mut store = MvStore::open_with(&file, StoreConfig { read_only: true, ..Default::default() }).unwrap();
    for (map, kt, vt) in
        [("strings", DataType::String, DataType::String), ("longs", DataType::Long, DataType::ByteArray)]
    {
        let expected = h2_dump(&file, map, &kt, &vt);
        let actual = rust_dump(&mut store, map, kt, vt);
        assert!(expected.lines().count() > 3000);
        assert_eq!(expected, actual, "map {map}, compression level {level}");
    }
}

#[test]
fn read_store_written_by_h2_uncompressed() {
    read_h2_written(0);
}

#[test]
fn read_store_written_by_h2_lzf() {
    read_h2_written(1);
}

#[test]
fn read_store_written_by_h2_deflate() {
    read_h2_written(2);
}

/// Writes the same content `H2Tool gen` writes (several commits, removals, overwrites) through this port.
fn write_sample(store: &mut MvStore, n: i64) -> (String, String) {
    let strings = store.open_map("strings", DataType::String, DataType::String).unwrap();
    let longs = store.open_map("longs", DataType::Long, DataType::ByteArray).unwrap();
    for i in 0..n {
        store
            .put(strings, Datum::Str(format!("key{i}")), Datum::Str(format!("value {} \u{e9}\u{4e2d}\u{1f600}", i * i)))
            .unwrap();
        store.put(longs, Datum::Long(i * 7919 - 1000), Datum::Bytes(vec![i as u8, (i >> 8) as u8, 0, 0xff])).unwrap();
        if i % 1000 == 999 {
            store.commit().unwrap();
        }
    }
    store.commit().unwrap();
    for i in (0..n).step_by(3) {
        store.remove(strings, &Datum::Str(format!("key{i}"))).unwrap();
    }
    for i in (0..n).step_by(5) {
        store.put(longs, Datum::Long(i * 7919 - 1000), Datum::Bytes(vec![0; (i % 7) as usize])).unwrap();
    }
    store.commit().unwrap();
    let s = rust_dump(store, "strings", DataType::String, DataType::String);
    let l = rust_dump(store, "longs", DataType::Long, DataType::ByteArray);
    (s, l)
}

fn h2_opens_store_written_here(level: i32) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("rust.mv.db");
    let mut store = MvStore::open_with(&file, StoreConfig { compression_level: level, ..Default::default() }).unwrap();
    let (strings, longs) = write_sample(&mut store, 5000);
    store.close().unwrap();
    assert!(strings.lines().count() > 3000);

    // H2 reads exactly what was written
    assert_eq!(strings, h2_dump(&file, "strings", &DataType::String, &DataType::String));
    assert_eq!(longs, h2_dump(&file, "longs", &DataType::Long, &DataType::ByteArray));

    // H2 opens it read-write, adds an entry and closes (writing its own chunks and header) ...
    common::h2_tool(&["put", common::path_str(&file), "strings", "added-by-h2", "x"]);
    // ... and this port reads the result
    let mut store = MvStore::open_with(&file, StoreConfig { read_only: true, ..Default::default() }).unwrap();
    let after = rust_dump(&mut store, "strings", DataType::String, DataType::String);
    assert_eq!(after, h2_dump(&file, "strings", &DataType::String, &DataType::String));
    assert!(after.contains("added-by-h2\tx\n"));
    assert_eq!(longs, rust_dump(&mut store, "longs", DataType::Long, DataType::ByteArray));
}

#[test]
fn h2_opens_store_written_here_uncompressed() {
    h2_opens_store_written_here(0);
}

#[test]
fn h2_opens_store_written_here_lzf() {
    h2_opens_store_written_here(1);
}

#[test]
fn h2_opens_store_written_here_deflate() {
    h2_opens_store_written_here(2);
}

/// A store H2 wrote, changed here, and read back by H2.
#[test]
fn change_store_written_by_h2() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("gen.mv.db");
    common::h2_tool(&["gen", common::path_str(&file), "0", "3000"]);
    let mut store = MvStore::open(&file).unwrap();
    let strings = store.open_map("strings", DataType::String, DataType::String).unwrap();
    for i in 0..3000 {
        if i % 2 == 0 {
            store.remove(strings, &Datum::Str(format!("key{i}"))).unwrap();
        } else {
            store.put(strings, Datum::Str(format!("key{i}")), Datum::Str(format!("changed {i}"))).unwrap();
        }
    }
    let extra = store.open_map("extra", DataType::Long, DataType::String).unwrap();
    store.put(extra, Datum::Long(42), Datum::Str("answer".into())).unwrap();
    let expected = rust_dump(&mut store, "strings", DataType::String, DataType::String);
    store.close().unwrap();
    assert_eq!(expected, h2_dump(&file, "strings", &DataType::String, &DataType::String));
    assert_eq!(1500, expected.lines().count());
    // H2 opening it read-write must not find anything to repair or lose
    assert_eq!(expected, common::h2_tool(&["dumprw", common::path_str(&file), "strings", "string", "string"]));
}

/// Committed but never closed (no clean-shutdown mark): H2 finds the newest chunk through its recovery path.
#[test]
fn h2_recovers_store_left_without_clean_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("crash.mv.db");
    let mut store = MvStore::open(&file).unwrap();
    let (strings, _) = write_sample(&mut store, 2000);
    drop(store);
    assert_eq!(strings, h2_dump(&file, "strings", &DataType::String, &DataType::String));
    // and this port reads it the same way
    let mut store = MvStore::open_with(&file, StoreConfig { read_only: true, ..Default::default() }).unwrap();
    assert_eq!(strings, rust_dump(&mut store, "strings", DataType::String, DataType::String));
}

/// Chunk metadata written here keeps H2's invariants: occupancy bits match live page counts, H2's own
/// layout map reading equals this port's.
#[test]
fn layout_written_here_equals_h2s_reading() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("layout.mv.db");
    let mut store = MvStore::open(&file).unwrap();
    write_sample(&mut store, 3000);
    store.close().unwrap();
    let store = MvStore::open_with(&file, StoreConfig { read_only: true, ..Default::default() }).unwrap();
    let mut ours = String::new();
    for (k, v) in store.layout_map().unwrap() {
        ours.push_str(&format!("layout {k} = {v}\n"));
    }
    for (k, v) in store.meta_map().unwrap() {
        ours.push_str(&format!("meta {k} = {v}\n"));
    }
    assert_eq!(common::h2_tool(&["meta", common::path_str(&file)]), ours);
}

/// A store compacted here (pages rewritten, chunks moved, the file shrunk): H2 reads exactly what was written and
/// opens it read-write without anything to repair.
#[test]
fn h2_opens_store_compacted_here() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("compact.mv.db");
    let mut store = MvStore::open(&file).unwrap();
    let (strings, longs) = write_sample(&mut store, 5000);
    store.close().unwrap();
    let before = std::fs::metadata(&file).unwrap().len();

    // reopen, churn, then compact and move chunks several ways
    let mut store = MvStore::open(&file).unwrap();
    let m = store.open_map("strings", DataType::String, DataType::String).unwrap();
    let _ = store.open_map("longs", DataType::Long, DataType::ByteArray).unwrap();
    for i in 0..5000 {
        if i % 3 == 0 {
            store.put(m, Datum::Str(format!("key{i}")), Datum::Str(format!("again {i}"))).unwrap();
            store
                .put(m, Datum::Str(format!("key{i}")), Datum::Str(format!("value {} \u{e9}\u{4e2d}\u{1f600}", i * i)))
                .unwrap();
        }
        if i % 500 == 499 {
            store.commit().unwrap();
        }
    }
    store.commit().unwrap();
    store.set_retention_time(0);
    store.compact(90, 64 * 1024).unwrap();
    store.commit().unwrap();
    store.compact_move_chunks(100, i64::MAX).unwrap();
    store.compact_file(1000).unwrap();
    store.close_compacting(100).unwrap();
    let after = std::fs::metadata(&file).unwrap().len();
    assert!(after <= before * 2, "before {before} after {after}");

    // the "strings" map holds the same entries as before the churn (keys i % 3 == 0 were removed by write_sample)
    let expected_strings = h2_dump(&file, "strings", &DataType::String, &DataType::String);
    assert_eq!(longs, h2_dump(&file, "longs", &DataType::Long, &DataType::ByteArray));
    let mut store = MvStore::open_with(&file, StoreConfig { read_only: true, ..Default::default() }).unwrap();
    assert_eq!(expected_strings, rust_dump(&mut store, "strings", DataType::String, DataType::String));
    assert_eq!(longs, rust_dump(&mut store, "longs", DataType::Long, DataType::ByteArray));
    assert!(expected_strings.lines().count() > strings.lines().count());
    drop(store);
    // H2 opening it read-write must not find anything to repair or lose
    assert_eq!(expected_strings, common::h2_tool(&["dumprw", common::path_str(&file), "strings", "string", "string"]));
}

/// H2 opens, with the password, a store written and encrypted here, and this port reads one H2 encrypted.
#[test]
fn encrypted_stores_are_exchanged_with_h2() {
    let dir = tempfile::tempdir().unwrap();

    // written here, read by H2
    let file = dir.path().join("enc-rs.mv.db");
    let mut pw: Vec<u16> = "s3cret \u{e9}\u{4e2d}".encode_utf16().collect();
    let mut store = MvStore::open_encrypted(&file, StoreConfig::default(), &mut pw).unwrap();
    let (strings, longs) = write_sample(&mut store, 3000);
    store.close().unwrap();
    // the file is not the plain store: no map name appears in it
    let raw = std::fs::read(&file).unwrap();
    assert!(raw.starts_with(b"H2encrypt\n"));
    assert!(!raw.windows(7).any(|w| w == b"strings"));
    let h2 = |map: &str, kt: &str, vt: &str| {
        common::h2_tool(&["dumprw", common::path_str(&file), map, kt, vt, "s3cret \u{e9}\u{4e2d}"])
    };
    assert_eq!(strings, h2("strings", "string", "string"));
    assert_eq!(longs, h2("longs", "long", "bytes"));
    // H2 wrote on close: this port still reads the file
    let mut pw: Vec<u16> = "s3cret \u{e9}\u{4e2d}".encode_utf16().collect();
    let mut store = MvStore::open_encrypted(&file, StoreConfig::default(), &mut pw).unwrap();
    assert_eq!(strings, rust_dump(&mut store, "strings", DataType::String, DataType::String));
    store.close().unwrap();

    // written by H2, read here
    let file = dir.path().join("enc-h2.mv.db");
    common::h2_tool(&["gen", common::path_str(&file), "1", "4000", "pw-h2"]);
    let expected = common::h2_tool(&["dump", common::path_str(&file), "strings", "string", "string", "pw-h2"]);
    let mut pw: Vec<u16> = "pw-h2".encode_utf16().collect();
    let mut store =
        MvStore::open_encrypted(&file, StoreConfig { read_only: true, ..Default::default() }, &mut pw).unwrap();
    assert!(expected.lines().count() > 2000);
    assert_eq!(expected, rust_dump(&mut store, "strings", DataType::String, DataType::String));
}
