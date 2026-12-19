//! Port of the file-store parts of `org.h2.test.store.TestMVStore` (H2 2.3.230) that this port's API covers.
//! H2's tests open `Integer` maps through `ObjectDataType`, which is not ported; they use `LongDataType` here,
//! which orders and stores the same keys.

mod common;

use h2database::mvstore::error::{ERROR_FILE_LOCKED, ERROR_UNSUPPORTED_FORMAT};
use h2database::mvstore::{DataType, Datum, MapId, MvStore, StoreConfig};

const CURRENT_FORMAT: i32 = 3;

fn open_store(file: &std::path::Path) -> MvStore {
    MvStore::open(file).unwrap()
}

fn s(x: &str) -> Datum {
    Datum::Str(x.to_string())
}

fn l(x: i64) -> Datum {
    Datum::Long(x)
}

fn data_map(store: &mut MvStore) -> MapId {
    store.open_map("data", DataType::Long, DataType::String).unwrap()
}

/// `TestMVStore.forceWriteStoreHeader`.
fn force_write_store_header(store: &mut MvStore) {
    let map = store.open_map("dummy", DataType::Long, DataType::Long).unwrap();
    store.put(map, l(10), l(100)).unwrap();
    // the header is written at least every 20 commits
    for i in 0..30 {
        if i > 5 {
            store.set_retention_time(0);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        store.put(map, l(10), l(110)).unwrap();
        store.commit().unwrap();
    }
    store.remove_map(map).unwrap();
    store.commit().unwrap();
}

#[test]
fn test_file_header() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testFileHeader");
    {
        let mut store = open_store(&file);
        store.set_retention_time(i32::MAX as i64);
        let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let m = store.store_header();
        assert_eq!(format!("{CURRENT_FORMAT:x}"), m["format"]);
        let creation_time = i64::from_str_radix(&m["created"], 16).unwrap();
        assert!((time - creation_time).abs() < 100);
        store.store_header_put("test", "123");
        force_write_store_header(&mut store);
        store.close().unwrap();
    }
    let store = open_store(&file);
    assert_eq!("123", store.store_header()["test"]);
    store.close().unwrap();
}

#[test]
fn test_newer_write_version() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testNewerWriteVersion");
    let mut store = open_store(&file);
    store.set_retention_time(i32::MAX as i64);
    assert_eq!(format!("{CURRENT_FORMAT:x}"), store.store_header()["format"]);
    store.store_header_put("formatRead", &CURRENT_FORMAT.to_string());
    store.store_header_put("format", &(CURRENT_FORMAT + 1).to_string());
    force_write_store_header(&mut store);
    let m = data_map(&mut store);
    force_write_store_header(&mut store);
    store.put(m, l(0), s("Hello World")).unwrap();
    store.close().unwrap();

    let err = MvStore::open(&file).err().expect("newer write format must be refused");
    assert_eq!(ERROR_UNSUPPORTED_FORMAT, err.code);

    let mut store = MvStore::open_with(&file, StoreConfig { read_only: true, ..Default::default() }).unwrap();
    assert!(store.is_read_only());
    let m = data_map(&mut store);
    assert_eq!(Some(s("Hello World")), store.get(m, &l(0)).unwrap());
    store.close().unwrap();

    let mut perms = std::fs::metadata(&file).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&file, perms).unwrap();
    let mut store = MvStore::open(&file).unwrap();
    assert!(store.is_read_only());
    let m = data_map(&mut store);
    assert_eq!(Some(s("Hello World")), store.get(m, &l(0)).unwrap());
    store.close().unwrap();
}

#[test]
fn test_file_format_change() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testFileFormatChange");
    let mut store = open_store(&file);
    store.set_retention_time(i32::MAX as i64);
    let m = store.open_map("test", DataType::Long, DataType::Long).unwrap();
    store.put(m, l(1), l(1)).unwrap();
    let format = i32::from_str_radix(&store.store_header()["format"], 16).unwrap();
    assert_eq!(CURRENT_FORMAT, format);
    store.store_header_put("format", &(format + 1).to_string());
    force_write_store_header(&mut store);
    store.close().unwrap();
    assert_eq!(ERROR_UNSUPPORTED_FORMAT, MvStore::open(&file).err().unwrap().code);
}

#[test]
fn test_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let mut store =
        MvStore::open_with(dir.path().join("testIsEmpty"), StoreConfig { page_split_size: 50, ..Default::default() })
            .unwrap();
    let m = store.open_map("data", DataType::Long, DataType::ByteArray).unwrap();
    for i in 1..=3 {
        store.put(m, l(i), Datum::Bytes(vec![0; 50])).unwrap();
    }
    for i in 1..=3 {
        store.remove(m, &l(i)).unwrap();
    }
    assert_eq!(0, store.size_of(m).unwrap());
    store.close().unwrap();
}

#[test]
fn test_simple() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testSimple");
    {
        let mut store = open_store(&file);
        let m = data_map(&mut store);
        for i in 0..3 {
            store.put(m, l(i), s(&format!("hello {i}"))).unwrap();
        }
        store.commit().unwrap();
        assert_eq!(Some(s("hello 0")), store.remove(m, &l(0)).unwrap());
        assert_eq!(None, store.get(m, &l(0)).unwrap());
        for i in 1..3 {
            assert_eq!(Some(s(&format!("hello {i}"))), store.get(m, &l(i)).unwrap());
        }
        store.close().unwrap();
    }
    let mut store = open_store(&file);
    let m = data_map(&mut store);
    assert_eq!(None, store.get(m, &l(0)).unwrap());
    for i in 1..3 {
        assert_eq!(Some(s(&format!("hello {i}"))), store.get(m, &l(i)).unwrap());
    }
    store.close().unwrap();
}

#[test]
fn test_btree_store() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testBtreeStore");
    open_store(&file).close().unwrap();
    let count = 2000;
    {
        let mut store = open_store(&file);
        let m = data_map(&mut store);
        for i in 0..count {
            assert_eq!(None, store.put(m, l(i), s(&format!("hello {i}"))).unwrap());
            assert_eq!(Some(s(&format!("hello {i}"))), store.get(m, &l(i)).unwrap());
        }
        store.commit().unwrap();
        assert_eq!(Some(s("hello 0")), store.remove(m, &l(0)).unwrap());
        assert_eq!(None, store.get(m, &l(0)).unwrap());
        for i in 1..count {
            assert_eq!(Some(s(&format!("hello {i}"))), store.get(m, &l(i)).unwrap());
        }
        store.close().unwrap();
    }
    let mut store = open_store(&file);
    let m = data_map(&mut store);
    assert_eq!(None, store.get(m, &l(0)).unwrap());
    for i in 1..count {
        assert_eq!(Some(s(&format!("hello {i}"))), store.get(m, &l(i)).unwrap());
    }
    for i in 1..count {
        store.remove(m, &l(i)).unwrap();
    }
    store.commit().unwrap();
    for i in 0..count {
        assert_eq!(None, store.get(m, &l(i)).unwrap());
    }
    store.close().unwrap();
}

#[test]
fn test_concurrent_open() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testConcurrentOpen");
    {
        let store = open_store(&file);
        assert_eq!(ERROR_FILE_LOCKED, MvStore::open(&file).err().unwrap().code);
        assert_eq!(
            ERROR_FILE_LOCKED,
            MvStore::open_with(&file, StoreConfig { read_only: true, ..Default::default() }).err().unwrap().code
        );
        assert!(!store.is_read_only());
        store.close().unwrap();
    }
    let store = MvStore::open_with(&file, StoreConfig { read_only: true, ..Default::default() }).unwrap();
    assert!(store.is_read_only());
    store.close().unwrap();
}

#[test]
fn test_meta() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testMeta");
    let mut store = open_store(&file);
    store.set_retention_time(i32::MAX as i64);
    assert!(store.map_names().unwrap().is_empty());
    let data = store.open_map("data", DataType::String, DataType::String).unwrap();
    store.put(data, s("1"), s("Hello")).unwrap();
    store.put(data, s("2"), s("World")).unwrap();
    store.commit().unwrap();
    assert_eq!(1, store.current_version());
    assert_eq!(vec!["data".to_string()], store.map_names().unwrap());
    assert_eq!(Some("data".to_string()), store.map_name(data.0).unwrap());
    assert_eq!(None, store.map_name(data.0 + 1).unwrap());

    let meta = store.meta_map().unwrap();
    let id = meta["name.data"].clone();
    assert_eq!("name:data", meta[&format!("map.{id}")]);
    assert_eq!(Some(s("Hello")), store.put(data, s("1"), s("Hallo")).unwrap());
    store.commit().unwrap();
    assert_eq!("name:data", store.meta_map().unwrap()[&format!("map.{id}")]);
    let layout = store.layout_map().unwrap();
    assert!(!layout[&format!("root.{id}")].is_empty());
    assert!(layout.contains_key("chunk.1"));
    assert_eq!(2, store.current_version());
    store.close().unwrap();
}

// ---------------------------------------------------------------------------------------------------------------
// wave 76: further methods of TestMVStore

/// `TestMVStore.openStore(fileName, pageSplitSize)`; `None` for in-memory.
fn open_store_split(file: Option<&std::path::Path>, page_split_size: usize) -> MvStore {
    let config = StoreConfig { page_split_size, ..Default::default() };
    match file {
        Some(f) => MvStore::open_with(f, config).unwrap(),
        None => MvStore::open_in_memory("", config).unwrap(),
    }
}

/// `TestMVStore.openStore(fileName)`: page split size 1000.
fn open_store_1000(file: Option<&std::path::Path>) -> MvStore {
    open_store_split(file, 1000)
}

fn keys_of(cursor: h2database::mvstore::store::Cursor<'_>) -> Vec<i64> {
    cursor.map(|e| e.unwrap().0.as_long().unwrap()).collect()
}

#[test]
fn test_entry_set() {
    let mut s = MvStore::open_in_memory("", StoreConfig::default()).unwrap();
    let map = s.open_map("data", DataType::Long, DataType::Long).unwrap();
    for i in 0..20 {
        s.put(map, l(i), l(i * 10)).unwrap();
    }
    let mut next = 0;
    for (k, v) in s.entries(map).unwrap() {
        assert_eq!(l(next), k);
        assert_eq!(l(next * 10), v);
        next += 1;
    }
    s.close().unwrap();
}

#[test]
fn test_compress_empty_page() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testCompressEmptyPage");
    // cacheSize(100) and autoCommitBufferSize(10 * 1024) have no counterpart; neither changes the file here
    let mut store = MvStore::open_with(&file, StoreConfig { compression_level: 1, ..Default::default() }).unwrap();
    let map = store.open_map("test", DataType::String, DataType::String).unwrap();
    store.remove_map(map).unwrap();
    store.commit().unwrap();
    store.close().unwrap();
    let store = MvStore::open_in_memory("", StoreConfig { compression_level: 1, ..Default::default() }).unwrap();
    store.close().unwrap();
}

#[test]
fn test_compressed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testCompressed");
    let data = "x".repeat(1000);
    let mut last_size = 0;
    for level in 0..=2 {
        let _ = std::fs::remove_file(&file);
        {
            let mut s =
                MvStore::open_with(&file, StoreConfig { compression_level: level, ..Default::default() }).unwrap();
            let map = s.open_map("data", DataType::String, DataType::String).unwrap();
            for i in 0..400 {
                s.put(map, s_(&format!("{data}{i}")), s_(&data)).unwrap();
            }
            s.close().unwrap();
        }
        let size = std::fs::metadata(&file).unwrap().len();
        if level > 0 {
            assert!(size < last_size, "level {level}: {size} >= {last_size}");
        }
        last_size = size;
        let mut s = open_store(&file);
        let map = s.open_map("data", DataType::String, DataType::String).unwrap();
        for i in 0..400 {
            assert_eq!(Some(s_(&data)), s.get(map, &s_(&format!("{data}{i}"))).unwrap());
        }
        s.close().unwrap();
    }
}

fn s_(x: &str) -> Datum {
    s(x)
}

#[test]
fn test_file_format_example() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_store(&dir.path().join("testFileFormatExample"));
    let map = data_map(&mut s);
    for i in 0..400 {
        s.put(map, l(i), s_("Hello")).unwrap();
    }
    s.commit().unwrap();
    for _ in 0..100 {
        s.put(map, l(0), s_("Hi")).unwrap();
    }
    s.commit().unwrap();
    s.close().unwrap();
}

#[test]
fn test_max_chunk_length() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_store(&dir.path().join("testMaxChunkLength"));
    let map = s.open_map("data", DataType::Long, DataType::ByteArray).unwrap();
    s.put(map, l(0), Datum::Bytes(vec![0; 2 * 1024 * 1024])).unwrap();
    s.commit().unwrap();
    s.put(map, l(1), Datum::Bytes(vec![0; 10 * 1024])).unwrap();
    s.commit().unwrap();
    let layout = s.layout_map().unwrap();
    let c = h2database::mvstore::chunk::Chunk::from_string(&layout["chunk.1"]).unwrap();
    assert!(c.max_len < i32::MAX as i64);
    assert!(c.max_len_live < i32::MAX as i64);
    s.close().unwrap();
}

#[test]
fn test_remove_map() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_store(&dir.path().join("testRemoveMap"));
    let map = s.open_map("data", DataType::Long, DataType::Long).unwrap();
    s.put(map, l(1), l(1)).unwrap();
    assert_eq!(Some(l(1)), s.get(map, &l(1)).unwrap());
    s.commit().unwrap();

    s.remove_map(map).unwrap();
    s.commit().unwrap();

    let map = s.open_map("data", DataType::Long, DataType::Long).unwrap();
    assert_eq!(0, s.size_of(map).unwrap());
    s.put(map, l(2), l(2)).unwrap();
    s.close().unwrap();
}

#[test]
fn test_recreate_map() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testRecreateMap");
    {
        let mut s = open_store_1000(Some(&file));
        let m = s.open_map("test", DataType::Long, DataType::Long).unwrap();
        s.put(m, l(1), l(1)).unwrap();
        s.commit().unwrap();
        s.remove_map(m).unwrap();
        s.close().unwrap();
    }
    let mut s = open_store_1000(Some(&file));
    let m = s.open_map("test", DataType::Long, DataType::Long).unwrap();
    assert_eq!(None, s.get(m, &l(1)).unwrap());
    s.close().unwrap();
}

#[test]
fn test_example() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testExample");
    {
        // open the store (in-memory if fileName is null)
        let mut s = open_store(&file);
        // create/get the map named "data"
        let map = data_map(&mut s);
        // add and read some data
        s.put(map, l(1), s_("Hello World")).unwrap();
        s.close().unwrap();
    }
    let mut s = open_store(&file);
    let map = data_map(&mut s);
    assert_eq!(Some(s_("Hello World")), s.get(map, &l(1)).unwrap());
    s.close().unwrap();
}

#[test]
fn test_open_store_close_loop() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testOpenStoreCloseLoop");
    for _j in 0..3 {
        let mut s = open_store_1000(Some(&file));
        let m = s.open_map("data", DataType::String, DataType::Long).unwrap();
        for _i in 0..3 {
            let x = s.get(m, &s_("value")).unwrap();
            s.put(m, s_("value"), l(x.map_or(0, |x| x.as_long().unwrap() + 1))).unwrap();
            s.commit().unwrap();
        }
        s.close().unwrap();
    }
}

#[test]
fn test_in_memory() {
    let mut s = open_store_1000(None);
    let len = 100;
    let m = data_map(&mut s);
    for i in 0..len {
        assert_eq!(None, s.put(m, l(i), s_("Hello World")).unwrap());
    }
    for i in 0..len {
        assert_eq!(Some(s_("Hello World")), s.get(m, &l(i)).unwrap());
    }
    for i in 0..len {
        assert_eq!(Some(s_("Hello World")), s.remove(m, &l(i)).unwrap());
    }
    assert_eq!(None, s.get(m, &l(0)).unwrap());
    assert_eq!(0, s.size_of(m).unwrap());
    s.close().unwrap();
}

#[test]
fn test_random() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_store_1000(Some(&dir.path().join("testRandom")));
    let m = s.open_map("data", DataType::Long, DataType::Long).unwrap();
    let mut map = std::collections::BTreeMap::<i64, i64>::new();
    let mut r = common::JavaRandom::new(1);
    let operation_count = 1000;
    let max_value = 30;
    for _ in 0..operation_count {
        let k = r.next_int(max_value) as i64;
        let v = r.next_int_unbounded() as i64;
        let compare_all = match r.next_int(3) {
            0 => {
                let expected = map.insert(k, v);
                let got = s.put(m, l(k), l(v)).unwrap();
                assert_eq!(expected.map(l), got);
                true
            }
            1 => {
                let expected = map.remove(&k);
                let got = s.remove(m, &l(k)).unwrap();
                assert_eq!(expected.map(l), got);
                true
            }
            _ => {
                assert_eq!(map.get(&k).copied().map(l), s.get(m, &l(k)).unwrap());
                false
            }
        };
        if compare_all {
            let expected: Vec<i64> = map.keys().copied().collect();
            assert_eq!(expected, keys_of(s.cursor(m, None).unwrap()));
        }
    }
    s.close().unwrap();
}

#[test]
fn test_key_value_classes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testKeyValueClasses");
    {
        let mut s = open_store_1000(Some(&file));
        let is = s.open_map("intString", DataType::Long, DataType::String).unwrap();
        s.put(is, l(1), s_("Hello")).unwrap();
        let ii = s.open_map("intInt", DataType::Long, DataType::Long).unwrap();
        s.put(ii, l(1), l(10)).unwrap();
        let si = s.open_map("stringInt", DataType::String, DataType::Long).unwrap();
        s.put(si, s_("Test"), l(10)).unwrap();
        let ss = s.open_map("stringString", DataType::String, DataType::String).unwrap();
        s.put(ss, s_("Hello"), s_("World")).unwrap();
        s.close().unwrap();
    }
    let mut s = open_store_1000(Some(&file));
    let is = s.open_map("intString", DataType::Long, DataType::String).unwrap();
    assert_eq!(Some(s_("Hello")), s.get(is, &l(1)).unwrap());
    let ii = s.open_map("intInt", DataType::Long, DataType::Long).unwrap();
    assert_eq!(Some(l(10)), s.get(ii, &l(1)).unwrap());
    let si = s.open_map("stringInt", DataType::String, DataType::Long).unwrap();
    assert_eq!(Some(l(10)), s.get(si, &s_("Test")).unwrap());
    let ss = s.open_map("stringString", DataType::String, DataType::String).unwrap();
    assert_eq!(Some(s_("World")), s.get(ss, &s_("Hello")).unwrap());
    s.close().unwrap();
}

/// `config.big` is false in TestAll's ci run: size 10. A Rust iterator has no `remove()` (H2's throws
/// `UnsupportedOperationException`) and ends with `None` where H2's `next()` throws `NoSuchElementException`.
#[test]
fn test_iterate() {
    let size = 10;
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_store_1000(Some(&dir.path().join("testIterate")));
    let m = data_map(&mut s);
    assert!(s.cursor(m, None).unwrap().next().is_none());
    for i in 0..size {
        s.put(m, l(i), s_(&format!("hello {i}"))).unwrap();
    }
    s.commit().unwrap();
    let mut it = s.cursor(m, None).unwrap();
    for i in 0..size {
        assert_eq!(l(i), it.next().unwrap().unwrap().0);
    }
    assert!(it.next().is_none());
    for j in 0..size {
        assert_eq!((j..size).collect::<Vec<_>>(), keys_of(s.cursor(m, Some(&l(j))).unwrap()));
    }
    s.close().unwrap();
}

/// See [`test_iterate`].
#[test]
fn test_iterate_reverse() {
    let size = 10;
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_store_1000(Some(&dir.path().join("testIterateReverse")));
    let m = data_map(&mut s);
    for i in 0..size {
        s.put(m, l(i), s_(&format!("hello {i}"))).unwrap();
    }
    s.commit().unwrap();
    let root = s.root(m).unwrap();
    let mut it = s.cursor_at(m, &root, None, None, true).unwrap();
    for i in (0..size).rev() {
        assert_eq!(l(i), it.next().unwrap().unwrap().0);
    }
    assert!(it.next().is_none());
    for j in 0..size {
        let expected: Vec<i64> = (0..=j).rev().collect();
        assert_eq!(expected, keys_of(s.cursor_at(m, &root, Some(&l(j)), None, true).unwrap()));
    }
    s.close().unwrap();
}

/// `testReuseSpace`: H2's background writer is not ported; the pages that kept a chunk alive here were the layout
/// pages whose replacement was accounted a version too late (see `layout_version_lags` in `store.rs`).
#[test]
fn test_reuse_space() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testReuseSpace");
    let mut initial_length = 0;
    for j in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(2));
        {
            let mut s = open_store_1000(Some(&file));
            s.set_retention_time(0);
            s.set_versions_to_keep(0);
            let m = s.open_map("data", DataType::Long, DataType::String).unwrap();
            for i in 0..10 {
                s.put(m, l(i), s_("Hello")).unwrap();
            }
            s.commit().unwrap();
            for i in 0..10 {
                assert_eq!(Some(s_("Hello")), s.get(m, &l(i)).unwrap());
                assert_eq!(Some(s_("Hello")), s.remove(m, &l(i)).unwrap());
            }
            s.close().unwrap();
        }
        let len = std::fs::metadata(&file).unwrap().len();
        if initial_length == 0 {
            initial_length = len;
        } else {
            assert!(len <= initial_length * 3, "len: {len} initial: {initial_length} j: {j}");
        }
    }
}

/// H2's key iterator holds the root it started on (`registerVersionUsage` keeps that version's pages); here the
/// cursor reads the snapshot root taken where H2 creates the iterator.
#[test]
fn test_iterate_old_version() {
    let mut s = MvStore::open_in_memory("", StoreConfig::default()).unwrap();
    let map = s.open_map("test", DataType::Long, DataType::Long).unwrap();
    let len = 100;
    for i in 0..len {
        s.put(map, l(i), l(10 * i)).unwrap();
    }
    let root = s.root(map).unwrap();
    s.commit().unwrap();
    for i in (0..len).step_by(2) {
        s.remove(map, &l(i)).unwrap();
    }
    let count = s.cursor_at(map, &root, None, None, false).unwrap().count() as i64;
    assert_eq!(len, count);
    s.close().unwrap();
}

#[test]
fn test_atomic_operations() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_store(&dir.path().join("testAtomicOperations"));
    let m = s.open_map("data", DataType::Long, DataType::ByteArray).unwrap();
    let b = |n: usize| Datum::Bytes(vec![0; n]);
    let len = |d: Option<Datum>| match d {
        Some(Datum::Bytes(v)) => v.len(),
        other => panic!("{other:?}"),
    };

    // putIfAbsent
    assert_eq!(None, s.put_if_absent(m, l(1), b(1)).unwrap());
    assert_eq!(1, len(s.put_if_absent(m, l(1), b(2)).unwrap()));
    assert_eq!(1, len(s.get(m, &l(1)).unwrap()));

    // replace
    assert_eq!(None, s.replace(m, l(2), b(2)).unwrap());
    assert_eq!(None, s.get(m, &l(2)).unwrap());
    assert_eq!(1, len(s.replace(m, l(1), b(2)).unwrap()));
    assert_eq!(2, len(s.replace(m, l(1), b(3)).unwrap()));
    assert_eq!(3, len(s.replace(m, l(1), b(1)).unwrap()));

    // replace with oldValue
    assert!(!s.replace_if(m, l(1), &b(2), b(10)).unwrap());
    assert!(s.replace_if(m, l(1), &b(1), b(2)).unwrap());
    assert!(s.replace_if(m, l(1), &b(2), b(1)).unwrap());

    // remove
    assert!(!s.remove_if(m, &l(1), &b(2)).unwrap());
    assert!(s.remove_if(m, &l(1), &b(1)).unwrap());
    s.close().unwrap();
}

#[test]
fn test_index_skip() {
    let mut s = open_store_split(None, 4);
    let map = s.open_map("test", DataType::Long, DataType::Long).unwrap();
    for i in (0..100).step_by(2) {
        s.put(map, l(i), l(10 * i)).unwrap();
    }

    let mut c = s.cursor(map, Some(&l(50))).unwrap();
    // skip must reset the root of the cursor
    c.skip_ahead(10).unwrap();
    for i in (70..100).step_by(2) {
        assert_eq!(l(i), c.next().unwrap().unwrap().0);
    }
    assert!(c.next().is_none());

    for i in -1..100 {
        let index = s.key_index(map, &l(i)).unwrap();
        if i < 0 || (i % 2) != 0 {
            assert_eq!(if i < 0 { -1 } else { -(i / 2) - 2 }, index);
        } else {
            assert_eq!(i / 2, index);
        }
    }
    for i in -1..60 {
        let k = s.key_at(map, i).unwrap();
        if !(0..50).contains(&i) {
            assert_eq!(None, k);
        } else {
            assert_eq!(Some(l(i * 2)), k);
        }
    }
    // skip
    let mut c = s.cursor(map, Some(&l(0))).unwrap();
    assert_eq!(l(0), c.next().unwrap().unwrap().0);
    c.skip_ahead(0).unwrap();
    assert_eq!(l(2), c.next().unwrap().unwrap().0);
    c.skip_ahead(1).unwrap();
    assert_eq!(l(6), c.next().unwrap().unwrap().0);
    c.skip_ahead(20).unwrap();
    assert_eq!(l(48), c.next().unwrap().unwrap().0);

    let mut c = s.cursor(map, Some(&l(0))).unwrap();
    c.skip_ahead(20).unwrap();
    assert_eq!(l(40), c.next().unwrap().unwrap().0);

    let mut c = s.cursor(map, Some(&l(0))).unwrap();
    assert_eq!(l(0), c.next().unwrap().unwrap().0);

    // keyList(): indexOf is getKeyIndex, get is getKey, size is the map's
    assert_eq!(12, s.key_index(map, &l(24)).unwrap());
    assert_eq!(Some(l(24)), s.key_at(map, 12).unwrap());
    assert_eq!(-14, s.key_index(map, &l(25)).unwrap());
    assert_eq!(50, s.size_of(map).unwrap());
}

#[test]
fn test_index_skip_reverse() {
    let mut s = open_store_split(None, 4);
    let map = s.open_map("test", DataType::Long, DataType::Long).unwrap();
    for i in (0..100).step_by(2) {
        s.put(map, l(i), l(10 * i)).unwrap();
    }
    let root = s.root(map).unwrap();
    let mut c = s.cursor_at(map, &root, Some(&l(50)), None, true).unwrap();
    // skip must reset the root of the cursor
    c.skip_ahead(10).unwrap();
    for i in (0..=30).rev().step_by(2) {
        assert_eq!(l(i), c.next().unwrap().unwrap().0);
    }
    assert!(c.next().is_none());
}

#[test]
fn test_min_max_next_key() {
    {
        let mut s = open_store_1000(None);
        let map = s.open_map("test", DataType::Long, DataType::Long).unwrap();
        s.put(map, l(10), l(100)).unwrap();
        s.put(map, l(20), l(200)).unwrap();

        assert_eq!(Some(l(10)), s.first_last_key(map, true).unwrap());
        assert_eq!(Some(l(20)), s.last_key(map).unwrap());

        let ceiling = |s: &MvStore, k: Option<i64>| s.min_max_key_opt(map, k.map(l).as_ref(), false, false).unwrap();
        let higher = |s: &MvStore, k: Option<i64>| s.min_max_key_opt(map, k.map(l).as_ref(), false, true).unwrap();
        let floor = |s: &MvStore, k: Option<i64>| s.min_max_key_opt(map, k.map(l).as_ref(), true, false).unwrap();
        let lower = |s: &MvStore, k: Option<i64>| s.min_max_key_opt(map, k.map(l).as_ref(), true, true).unwrap();
        assert_eq!(Some(l(20)), ceiling(&s, Some(15)));
        assert_eq!(Some(l(20)), ceiling(&s, Some(20)));
        assert_eq!(Some(l(10)), floor(&s, Some(15)));
        assert_eq!(Some(l(10)), floor(&s, Some(10)));
        assert_eq!(Some(l(20)), higher(&s, Some(10)));
        assert_eq!(Some(l(10)), lower(&s, Some(20)));

        assert_eq!(Some(l(10)), ceiling(&s, None));
        assert_eq!(Some(l(10)), higher(&s, None));
        assert_eq!(None, lower(&s, None));
        assert_eq!(None, floor(&s, None));
        s.close().unwrap();
    }

    for i in 3..20i64 {
        let mut s = open_store_split(None, 4);
        let map = s.open_map("test", DataType::Long, DataType::Long).unwrap();
        for j in 3..i {
            s.put(map, l(j * 2), l(j * 20)).unwrap();
        }
        if i == 3 {
            assert_eq!(None, s.first_last_key(map, true).unwrap());
            assert_eq!(None, s.last_key(map).unwrap());
        } else {
            assert_eq!(Some(l(6)), s.first_last_key(map, true).unwrap());
            let max = (i - 1) * 2;
            assert_eq!(Some(l(max)), s.last_key(map).unwrap());

            for j in 0..i * 2 + 2 {
                if j > max {
                    assert_eq!(None, s.min_max_key(map, &l(j), false, false).unwrap());
                } else {
                    let ceiling = ((j + 1) / 2 * 2).max(6);
                    assert_eq!(Some(l(ceiling)), s.min_max_key(map, &l(j), false, false).unwrap());
                }

                let floor = max.min((j / 2 * 2).max(4));
                if floor < 6 {
                    assert_eq!(None, s.floor_key(map, &l(j)).unwrap());
                } else {
                    s.floor_key(map, &l(j)).unwrap();
                }

                let lower = max.min(((j - 1) / 2 * 2).max(4));
                if lower < 6 {
                    assert_eq!(None, s.lower_key(map, &l(j)).unwrap());
                } else {
                    assert_eq!(Some(l(lower)), s.lower_key(map, &l(j)).unwrap());
                }

                let higher = ((j + 2) / 2 * 2).max(6);
                if higher > max {
                    assert_eq!(None, s.min_max_key(map, &l(j), false, true).unwrap());
                } else {
                    assert_eq!(Some(l(higher)), s.min_max_key(map, &l(j), false, true).unwrap());
                }
            }
        }
        s.close().unwrap();
    }
}

#[test]
fn test_store_version() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testStoreVersion");
    let mut store = open_store(&file);
    assert_eq!(0, store.current_version());
    assert_eq!(0, store.store_version().unwrap());
    store.set_store_version(0).unwrap();
    store.commit().unwrap();
    store.set_store_version(1).unwrap();
    store.close_immediately();

    {
        let mut s = open_store(&file);
        assert_eq!(1, s.current_version());
        assert_eq!(0, s.store_version().unwrap());
        s.set_store_version(1).unwrap();
        s.close().unwrap();
    }

    let s = open_store(&file);
    assert_eq!(2, s.current_version());
    assert_eq!(1, s.store_version().unwrap());
    s.close().unwrap();
}

// ---------------------------------------------------------------------------------------------------------------
// an earlier change: version history, rollback and map version views

use h2database::mvstore::error::MvStoreError;

/// `assertThrows(IllegalArgumentException.class, ...)`: `MvStoreError` code 0.
fn assert_illegal_argument<T: std::fmt::Debug>(r: Result<T, MvStoreError>) {
    match r {
        Err(e) => assert_eq!(0, e.code, "{e}"),
        Ok(v) => panic!("expected IllegalArgumentException, got {v:?}"),
    }
}

/// The map type `Map<String, String>` of H2's tests.
fn string_map(store: &mut MvStore, name: &str) -> MapId {
    store.open_map(name, DataType::String, DataType::String).unwrap()
}

fn long_map(store: &mut MvStore, name: &str) -> MapId {
    store.open_map(name, DataType::Long, DataType::Long).unwrap()
}

/// `META_NAME + name` lookup in the meta map (`MVMap<String, String> meta = s.getMetaMap()`).
fn meta_get(store: &MvStore, key: &str) -> Option<String> {
    store.meta_map().unwrap().get(key).cloned()
}

#[test]
fn test_remove_map_rollback() {
    {
        let mut store = MvStore::open_in_memory("", StoreConfig::default()).unwrap();
        let map = string_map(&mut store, "test");
        store.put(map, s("1"), s("Hello")).unwrap();
        store.commit().unwrap();
        store.remove_map(map).unwrap();
        store.rollback().unwrap();
        assert!(store.has_map("test").unwrap());
        let map = string_map(&mut store, "test");
        assert_eq!(Some(s("Hello")), store.get(map, &s("1")).unwrap());
        store.close().unwrap();
    }

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testRemoveMapRollback");
    let mut store = MvStore::open_with(&file, StoreConfig::default()).unwrap();
    let map = string_map(&mut store, "test");
    store.put(map, s("1"), s("Hello")).unwrap();
    store.commit().unwrap();
    store.remove_map(map).unwrap();
    store.rollback().unwrap();
    assert!(store.has_map("test").unwrap());
    let map = string_map(&mut store, "test");
    // the data will get back alive
    assert_eq!(Some(s("Hello")), store.get(map, &s("1")).unwrap());
    store.close().unwrap();
}

#[test]
fn test_versions_to_keep() {
    let mut st = MvStore::open_in_memory("", StoreConfig::default()).unwrap();
    assert_eq!(5, st.versions_to_keep());
    let map = long_map(&mut st, "data");
    for i in 0..20 {
        st.put(map, l(i), l(i)).unwrap();
        st.commit().unwrap();
        let version = st.current_version();
        if version >= 6 {
            st.open_version(map, version - 5).unwrap();
            assert_illegal_argument(st.open_version(map, version - 6));
        }
    }
    st.close().unwrap();
}

#[test]
fn test_versions_to_keep2() {
    let mut st = MvStore::open_in_memory("", StoreConfig::default()).unwrap();
    st.set_versions_to_keep(2);
    let m = st.open_map("data", DataType::Long, DataType::String).unwrap();
    st.commit().unwrap();
    assert_eq!(1, st.current_version());
    st.put(m, l(1), s("version 1")).unwrap();
    st.commit().unwrap();
    assert_eq!(2, st.current_version());
    st.put(m, l(1), s("version 2")).unwrap();
    st.commit().unwrap();
    assert_eq!(3, st.current_version());
    st.put(m, l(1), s("version 3")).unwrap();
    st.commit().unwrap();
    st.put(m, l(1), s("version 4")).unwrap();
    let v4 = st.open_version(m, 4).unwrap();
    assert_eq!(Some(s("version 4")), st.get_version(&v4, &l(1)).unwrap());
    let v3 = st.open_version(m, 3).unwrap();
    assert_eq!(Some(s("version 3")), st.get_version(&v3, &l(1)).unwrap());
    let v2 = st.open_version(m, 2).unwrap();
    assert_eq!(Some(s("version 2")), st.get_version(&v2, &l(1)).unwrap());
    assert_illegal_argument(st.open_version(m, 1));
    st.close().unwrap();
}

#[test]
fn test_rename_map_rollback() {
    let mut st = open_store_split(None, 1000);
    let map = long_map(&mut st, "hello");
    st.put(map, l(1), l(10)).unwrap();
    let old = st.commit().unwrap();
    st.rename_map(map, "world").unwrap();
    st.put(map, l(2), l(20)).unwrap();
    assert_eq!(Some("world".to_string()), st.map_name(map.0).unwrap());
    st.rollback_to(old).unwrap();
    assert_eq!(Some("hello".to_string()), st.map_name(map.0).unwrap());
    st.rollback_to(0).unwrap();
    assert!(st.is_map_closed(map));
    st.close().unwrap();
}

#[test]
fn test_example_mvcc() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testExampleMvcc");

    // open the store (in-memory if fileName is null)
    let mut st = MvStore::open(&file).unwrap();

    // create/get the map named "data"
    let map = st.open_map("data", DataType::Long, DataType::String).unwrap();

    // add some data
    st.put(map, l(1), s("Hello")).unwrap();
    st.put(map, l(2), s("World")).unwrap();

    // get the current version, for later use
    let old_version = st.current_version();

    // from now on, the old version is read-only
    st.commit().unwrap();

    // more changes, in the new version
    // changes can be rolled back if required
    // changes always go into "head" (the newest version)
    st.put(map, l(1), s("Hi")).unwrap();
    st.remove(map, &l(2)).unwrap();

    // access the old data (before the commit)
    let old_map = st.open_version(map, old_version).unwrap();

    // print the old version (can be done
    // concurrently with further modifications)
    // this will print "Hello" and "World":
    assert_eq!(Some(s("Hello")), st.get_version(&old_map, &l(1)).unwrap());
    assert_eq!(Some(s("World")), st.get_version(&old_map, &l(2)).unwrap());

    // print the newest version ("Hi")
    assert_eq!(Some(s("Hi")), st.get(map, &l(1)).unwrap());
    st.close().unwrap();
}

#[test]
fn test_old_version() {
    for op in 0..=1 {
        for _ in 0..5 {
            let mut st = open_store_split(None, 1000);
            st.set_versions_to_keep(i32::MAX as i64);
            let m = string_map(&mut st, "data");
            for _ in 0..5 {
                if op == 1 {
                    let v = st.current_version().to_string();
                    st.put(m, s("1"), s(&v)).unwrap();
                }
                st.commit().unwrap();
            }
            for j in 0..st.current_version() {
                let old = st.open_version(m, j).unwrap();
                if op == 1 {
                    assert_eq!(Some(s(&j.to_string())), st.get_version(&old, &s("1")).unwrap());
                }
            }
            st.close().unwrap();
        }
    }
}

#[test]
fn test_version() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testVersion");
    let mut st = open_store_split(Some(&file), 1000);
    st.set_versions_to_keep(100);
    // setAutoCommitDelay(0): this port never commits by itself
    st.set_retention_time(i32::MAX as i64);
    let m = string_map(&mut st, "data");
    st.commit().unwrap();
    let first = st.current_version();
    assert_eq!(1, first);
    st.put(m, s("0"), s("test")).unwrap();
    st.commit().unwrap();
    st.put(m, s("1"), s("Hello")).unwrap();
    st.put(m, s("2"), s("World")).unwrap();
    for i in 10..20 {
        st.put(m, s(&i.to_string()), s("data")).unwrap();
    }
    let old = st.current_version();
    st.commit().unwrap();
    st.put(m, s("1"), s("Hallo")).unwrap();
    st.put(m, s("2"), s("Welt")).unwrap();
    let m_first = st.open_version(m, first).unwrap();
    // openVersion() should restore map at last known state of the version specified
    // not at the first known state, as it was before
    assert_eq!(1, m_first.size());
    assert_eq!(Some(s("Hallo")), st.get(m, &s("1")).unwrap());
    assert_eq!(Some(s("Welt")), st.get(m, &s("2")).unwrap());
    let mut m_old = st.open_version(m, old).unwrap();
    assert_eq!(Some(s("Hello")), st.get_version(&m_old, &s("1")).unwrap());
    assert_eq!(Some(s("World")), st.get_version(&m_old, &s("2")).unwrap());
    assert!(m_old.is_read_only());
    let old3 = st.current_version();
    assert_eq!(3, old3);
    st.commit().unwrap();

    // the old version is still available
    assert_eq!(Some(s("Hello")), st.get_version(&m_old, &s("1")).unwrap());
    assert_eq!(Some(s("World")), st.get_version(&m_old, &s("2")).unwrap());

    m_old = st.open_version(m, old3).unwrap();
    assert_eq!(Some(s("Hallo")), st.get_version(&m_old, &s("1")).unwrap());
    assert_eq!(Some(s("Welt")), st.get_version(&m_old, &s("2")).unwrap());

    st.put(m, s("1"), s("Hi")).unwrap();
    assert_eq!(Some(s("Welt")), st.remove(m, &s("2")).unwrap());
    st.close().unwrap();

    let mut st = open_store_1000(Some(&file));
    let m = string_map(&mut st, "data");
    assert_eq!(Some(s("Hi")), st.get(m, &s("1")).unwrap());
    assert_eq!(None, st.get(m, &s("2")).unwrap());
    assert_illegal_argument(st.open_version(m, -3));
    st.close().unwrap();
}

#[test]
fn test_rollback() {
    let mut st = MvStore::open_in_memory("", StoreConfig::default()).unwrap();
    let m = long_map(&mut st, "m");
    st.put(m, l(1), l(-1)).unwrap();
    st.commit().unwrap();
    for i in 0..10 {
        st.put(m, l(1), l(i)).unwrap();
        st.rollback().unwrap();
        assert_eq!(Some(l(i - 1)), st.get(m, &l(1)).unwrap());
        st.put(m, l(1), l(i)).unwrap();
        st.commit().unwrap();
    }
    st.close().unwrap();
}

#[test]
fn test_rollback_stored() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testRollbackStored");
    let v2;
    {
        let mut st = open_store_1000(Some(&file));
        assert_eq!(45000, st.retention_time());
        st.set_retention_time(0);
        assert_eq!(0, st.retention_time());
        st.set_retention_time(45000);
        assert_eq!(45000, st.retention_time());
        assert_eq!(0, st.current_version());
        assert!(!st.has_unsaved_changes());
        let m = string_map(&mut st, "data");
        assert!(st.has_unsaved_changes());
        let _m0 = string_map(&mut st, "data0");
        st.put(m, s("1"), s("Hello")).unwrap();
        assert_eq!(1, st.commit().unwrap());
        st.rollback_to(1).unwrap();
        assert_eq!(1, st.current_version());
        assert_eq!(Some(s("Hello")), st.get(m, &s("1")).unwrap());
        // so a new version is created
        st.put(m, s("1"), s("Hello")).unwrap();

        v2 = st.commit().unwrap();
        assert_eq!(2, v2);
        assert_eq!(2, st.current_version());
        assert!(!st.has_unsaved_changes());
        assert_eq!(Some(s("Hello")), st.get(m, &s("1")).unwrap());
        st.close().unwrap();
    }

    {
        let mut st = open_store_1000(Some(&file));
        st.set_retention_time(45000);
        assert_eq!(2, st.current_version());
        let m = string_map(&mut st, "data");
        assert!(!st.has_unsaved_changes());
        assert_eq!(Some(s("Hello")), st.get(m, &s("1")).unwrap());
        let m0 = string_map(&mut st, "data0");
        let m1 = string_map(&mut st, "data1");
        st.put(m, s("1"), s("Hallo")).unwrap();
        st.put(m0, s("1"), s("Hallo")).unwrap();
        st.put(m1, s("1"), s("Hallo")).unwrap();
        assert_eq!(Some(s("Hallo")), st.get(m, &s("1")).unwrap());
        assert_eq!(Some(s("Hallo")), st.get(m1, &s("1")).unwrap());
        assert!(st.has_unsaved_changes());
        st.rollback_to(v2).unwrap();
        assert!(!st.has_unsaved_changes());
        assert_eq!(None, meta_get(&st, "name.data1"));
        assert_eq!(None, st.get(m0, &s("1")).unwrap());
        assert_eq!(Some(s("Hello")), st.get(m, &s("1")).unwrap());
        // no changes - no real commit here
        assert_eq!(-1, st.commit().unwrap());
        st.close().unwrap();
    }

    let v3;
    {
        let mut st = open_store_1000(Some(&file));
        st.set_retention_time(45000);
        assert_eq!(2, st.current_version());
        assert!(meta_get(&st, "name.data").is_some());
        assert!(meta_get(&st, "name.data0").is_some());
        assert_eq!(None, meta_get(&st, "name.data1"));
        let m = string_map(&mut st, "data");
        let m0 = string_map(&mut st, "data0");
        assert_eq!(None, st.get(m0, &s("1")).unwrap());
        assert_eq!(Some(s("Hello")), st.get(m, &s("1")).unwrap());
        assert!(!st.is_map_read_only(m0));
        st.put(m, s("1"), s("Hallo")).unwrap();
        st.commit().unwrap();
        v3 = st.current_version();
        assert_eq!(3, v3);
        st.close().unwrap();
    }

    {
        let mut st = open_store_1000(Some(&file));
        st.set_retention_time(45000);
        assert_eq!(3, st.current_version());
        let m = string_map(&mut st, "data");
        st.put(m, s("1"), s("Hi")).unwrap();
        st.close().unwrap();
    }

    {
        let mut st = open_store_1000(Some(&file));
        st.set_retention_time(45000);
        let m = string_map(&mut st, "data");
        assert_eq!(Some(s("Hi")), st.get(m, &s("1")).unwrap());
        st.rollback_to(v3).unwrap();
        assert_eq!(Some(s("Hallo")), st.get(m, &s("1")).unwrap());
        st.close().unwrap();
    }

    let mut st = open_store_1000(Some(&file));
    st.set_retention_time(45000);
    let m = string_map(&mut st, "data");
    assert_eq!(Some(s("Hallo")), st.get(m, &s("1")).unwrap());
    st.close().unwrap();
}

#[test]
fn test_rollback_in_memory() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testRollbackInMemory");
    let mut st = open_store_split(Some(&file), 5);
    // setAutoCommitDelay(0): this port never commits by itself
    assert_eq!(0, st.current_version());
    let m = string_map(&mut st, "data");
    st.rollback_to(0).unwrap();
    assert!(st.is_map_closed(m));
    assert_eq!(0, st.current_version());
    let m = string_map(&mut st, "data");

    let m0 = string_map(&mut st, "data0");
    let m2 = string_map(&mut st, "data2");
    st.put(m, s("1"), s("Hello")).unwrap();
    for i in 0..10 {
        st.put(m2, s(&i.to_string()), s("Test")).unwrap();
    }
    let v1 = st.commit().unwrap();
    assert_eq!(1, v1);
    assert_eq!(1, st.current_version());
    let m1 = string_map(&mut st, "data1");
    assert_eq!(Some(s("Test")), st.get(m2, &s("1")).unwrap());
    st.put(m, s("1"), s("Hallo")).unwrap();
    st.put(m0, s("1"), s("Hallo")).unwrap();
    st.put(m1, s("1"), s("Hallo")).unwrap();
    st.clear(m2).unwrap();
    assert_eq!(Some(s("Hallo")), st.get(m, &s("1")).unwrap());
    assert_eq!(Some(s("Hallo")), st.get(m1, &s("1")).unwrap());
    st.rollback_to(v1).unwrap();
    assert_eq!(1, st.current_version());
    for i in 0..10 {
        assert_eq!(Some(s("Test")), st.get(m2, &s(&i.to_string())).unwrap());
    }
    assert_eq!(Some(s("Hello")), st.get(m, &s("1")).unwrap());
    assert_eq!(None, st.get(m0, &s("1")).unwrap());
    assert!(st.is_map_closed(m1));
    assert!(!st.is_map_read_only(m0));
    st.close().unwrap();
}

// ---------------------------------------------------------------------------------------------------------------
// Compaction and chunk rewrite. H2's `openStore` leaves auto-commit on; h2-rs has no background
// writer, so these tests drive `compact`, `compactMoveChunks` and `commit` themselves, as the Java tests do.

/// `TestMVStore.compactMoveChunks`.
fn compact_move_chunks(s: &mut MvStore) {
    s.compact_move_chunks(100, i64::MAX).unwrap();
}

/// `TestMVStore.getChunkCount`.
fn get_chunk_count(s: &MvStore) -> usize {
    s.layout_map().unwrap().keys().filter(|k| k.starts_with(h2database::mvstore::data_utils::META_CHUNK)).count()
}

fn file_size(file: &std::path::Path) -> i64 {
    std::fs::metadata(file).unwrap().len() as i64
}

#[test]
fn test_compact_fully() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testCompactFully");
    let mut s = open_store_split(Some(&file), 1000);
    s.set_retention_time(0);
    s.set_versions_to_keep(0);
    for i in 0..100 {
        let m = s.open_map(&format!("data{i}"), DataType::Long, DataType::String).unwrap();
        s.put(m, l(0), self::s("Hello World")).unwrap();
        s.commit().unwrap();
    }
    for i in (0..100).step_by(2) {
        let m = s.open_map(&format!("data{i}"), DataType::Long, DataType::String).unwrap();
        s.remove_map(m).unwrap();
        s.commit().unwrap();
    }
    let size_old = s.file_size();
    compact_move_chunks(&mut s);
    s.close().unwrap();
    let size_new = file_size(&file);
    assert!(size_new < size_old, "old: {size_old} new: {size_new}");
}

#[test]
fn test_compact_map_not_open() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testCompactMapNotOpen");
    let factor = 100;
    {
        let mut s = open_store_split(Some(&file), 1000);
        let m = s.open_map("data", DataType::Long, DataType::String).unwrap();
        for j in 0..10 {
            for i in j * factor..10 * factor {
                s.put(m, l(i), self::s(&format!("Hello{j}"))).unwrap();
            }
            s.commit().unwrap();
        }
        s.close().unwrap();
    }
    let mut s = open_store_split(Some(&file), 1000);
    s.set_retention_time(0);
    s.set_versions_to_keep(0);

    let chunk_count1 = get_chunk_count(&s);
    s.compact(80, 1).unwrap();
    s.compact(80, 1).unwrap();

    let chunk_count2 = get_chunk_count(&s);
    assert!(chunk_count2 >= chunk_count1);

    let m = s.open_map("data", DataType::Long, DataType::String).unwrap();
    for _ in 0..10 {
        let result = s.compact(50, 50 * 1024).unwrap();
        s.commit().unwrap();
        if !result {
            break;
        }
    }
    assert!(!s.compact(50, 1024).unwrap());
    compact_move_chunks(&mut s);

    let chunk_count3 = get_chunk_count(&s);
    assert!(chunk_count3 < chunk_count1, "{chunk_count1} >= {chunk_count2} > {chunk_count3}");

    for i in 0..10 * factor {
        assert_eq!(Some(self::s(&format!("Hello{}", i / factor))), s.get(m, &l(i)).unwrap(), "x{i}");
    }
    s.close().unwrap();
}

#[test]
fn test_compact() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testCompact");
    let mut initial_length = 0;
    for j in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(2));
        {
            let mut s = open_store_1000(Some(&file));
            s.set_retention_time(0);
            s.set_versions_to_keep(0);
            let m = data_map(&mut s);
            for i in 0..100 {
                s.put(m, l(j + i), self::s(&format!("Hello {j}"))).unwrap();
            }
            s.compact(80, 2048).unwrap();
            compact_move_chunks(&mut s);
            s.close().unwrap();
        }
        let len = file_size(&file);
        if initial_length == 0 {
            initial_length = len;
        } else {
            assert!(len <= initial_length * 3, "initial: {initial_length} len: {len}");
        }
    }
    {
        let mut s = open_store_1000(Some(&file));
        let m = data_map(&mut s);
        for i in 0..100 {
            s.remove(m, &l(i)).unwrap();
        }
        s.compact(80, 1024).unwrap();
        s.close().unwrap();
    }
    {
        let mut s = open_store_1000(Some(&file));
        let _ = data_map(&mut s);
        s.compact(80, 1024).unwrap();
        s.close().unwrap();
    }
}

#[test]
fn test_truncate_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testTruncateFile");
    {
        let mut s = open_store_1000(Some(&file));
        let m = data_map(&mut s);
        let data = "x".repeat(10000);
        for i in 1..10 {
            s.put(m, l(i), self::s(&data)).unwrap();
            s.commit().unwrap();
        }
        s.close().unwrap();
    }
    let len = file_size(&file);
    {
        let mut s = open_store_1000(Some(&file));
        s.set_retention_time(0);
        s.set_versions_to_keep(0);
        // remove 75%
        let m = data_map(&mut s);
        for i in 0..10 {
            if i % 4 != 0 {
                std::thread::sleep(std::time::Duration::from_millis(2));
                s.remove(m, &l(i)).unwrap();
                s.commit().unwrap();
            }
        }
        assert!(s.compact(100, 50 * 1024).unwrap());
        // compaction alone will not guarantee file size reduction
        compact_move_chunks(&mut s);
        s.close().unwrap();
    }
    let len2 = file_size(&file);
    assert!(len2 < len, "len2: {len2} len: {len}");
}

#[test]
fn test_file_header_corruption() {
    use std::os::unix::fs::FileExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testFileHeaderCorruption");
    {
        let mut s = open_store_1000(Some(&file));
        s.set_retention_time(0);
        let map = s.open_map("test", DataType::Long, DataType::ByteArray).unwrap();
        s.put(map, l(0), Datum::Bytes(vec![0; 100])).unwrap();
        for i in 0..10 {
            let map = s.open_map(&format!("test{i}"), DataType::Long, DataType::ByteArray).unwrap();
            s.put(map, l(0), Datum::Bytes(vec![0; 1000])).unwrap();
            s.commit().unwrap();
        }
        let size = s.file_size();
        for i in 0..100 {
            let map = s.open_map(&format!("test{i}"), DataType::Long, DataType::ByteArray).unwrap();
            s.remove_map(map).unwrap();
            s.commit().unwrap();
            s.compact(100, 1).unwrap();
            if s.file_size() <= size {
                break;
            }
        }
        // the last chunk is at the end
        s.set_reuse_space(false);
        let map = s.open_map("test2", DataType::Long, DataType::ByteArray).unwrap();
        s.put(map, l(1), Datum::Bytes(vec![0; 1000])).unwrap();
        s.close().unwrap();
    }

    let block_size = 4 * 1024u64;
    // test corrupt file headers
    for i in [0, block_size] {
        {
            let fc = std::fs::OpenOptions::new().read(true).write(true).open(&file).unwrap();
            if i == 0 {
                // corrupt the last block (the end header)
                let len = fc.metadata().unwrap().len();
                fc.write_all_at(&[0u8; 256], len - 256).unwrap();
            }
            let mut buff = vec![0u8; 4 * 1024];
            fc.read_exact_at(&mut buff, i).unwrap();
            let h = String::from_utf8_lossy(&buff).trim().to_string();
            let idx = h.find("fletcher:").unwrap();
            let old = h.as_bytes()[idx + "fletcher:".len()] as char;
            let old = old.to_digit(16).unwrap();
            let bad = (old + 1) & 15;
            buff[idx + "fletcher:".len()] = char::from_digit(bad, 16).unwrap() as u8;

            // now intentionally corrupt first or both headers
            // note that headers may be overwritten upon successfull opening
            let mut b = 0;
            while b <= i {
                fc.write_all_at(&buff, b).unwrap();
                b += block_size;
            }
        }

        if i == 0 {
            // if the first header is corrupt, the second header should be used
            let mut s = open_store_1000(Some(&file));
            let map = s.open_map("test", DataType::Long, DataType::ByteArray).unwrap();
            match s.get(map, &l(0)).unwrap() {
                Some(Datum::Bytes(v)) => assert_eq!(100, v.len()),
                other => panic!("{other:?}"),
            }
            let map = s.open_map("test2", DataType::Long, DataType::ByteArray).unwrap();
            assert_eq!(None, s.get(map, &l(1)).unwrap());
            s.close().unwrap();
        } else {
            // both headers are corrupt
            assert!(MvStore::open_with(&file, StoreConfig { page_split_size: 1000, ..Default::default() }).is_err());
        }
    }
}

fn password(p: &str) -> Vec<u16> {
    p.encode_utf16().collect()
}

fn assert_password_erased(p: &[u16]) {
    assert!(p.iter().all(|c| *c == 0), "the password must be erased: {p:?}");
}

#[test]
fn test_encrypted_file() {
    use h2database::mvstore::error::ERROR_FILE_CORRUPT;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testEncryptedFile");

    let mut chars = password("007");
    {
        let mut s = MvStore::open_encrypted(&file, StoreConfig::default(), &mut chars).unwrap();
        assert_password_erased(&chars);
        assert!(file.exists());
        let m = s.open_map("test", DataType::Long, DataType::String).unwrap();
        s.put(m, l(1), self::s("Hello")).unwrap();
        assert_eq!(Some(self::s("Hello")), s.get(m, &l(1)).unwrap());
        s.close().unwrap();
    }

    let mut chars2 = password("008");
    let err = MvStore::open_encrypted(&file, StoreConfig::default(), &mut chars2).err().unwrap();
    assert_eq!(ERROR_FILE_CORRUPT, err.code);
    assert_password_erased(&chars2);

    chars = password("007");
    {
        let mut s = MvStore::open_encrypted(&file, StoreConfig::default(), &mut chars).unwrap();
        assert_password_erased(&chars);
        let m = s.open_map("test", DataType::Long, DataType::String).unwrap();
        assert_eq!(Some(self::s("Hello")), s.get(m, &l(1)).unwrap());
        s.close().unwrap();
    }

    let mut perms = std::fs::metadata(&file).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&file, perms).unwrap();
    chars = password("007");
    {
        let s = MvStore::open_encrypted(&file, StoreConfig::default(), &mut chars).unwrap();
        assert!(s.is_read_only());
        s.close().unwrap();
    }
    let mut perms = std::fs::metadata(&file).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(&file, perms).unwrap();
}

#[test]
fn test_volatile_map() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testVolatileMap");
    {
        let mut store = MvStore::open(&file).unwrap();
        let map = store.open_map("test", DataType::String, DataType::String).unwrap();
        assert!(!store.is_volatile(map).unwrap());
        store.set_volatile(map, true).unwrap();
        assert!(store.is_volatile(map).unwrap());
        store.put(map, s("1"), s("Hello")).unwrap();
        assert_eq!(Some(s("Hello")), store.get(map, &s("1")).unwrap());
        assert_eq!(1, store.size_of(map).unwrap());
        store.close().unwrap();
    }
    {
        let mut store = MvStore::open(&file).unwrap();
        assert!(store.has_map("test").unwrap());
        let map = store.open_map("test", DataType::String, DataType::String).unwrap();
        assert_eq!(0, store.size_of(map).unwrap());
        store.close().unwrap();
    }
}

#[test]
fn test_write_buffer() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testWriteBuffer");
    let data = vec![0u8; 1000];
    let mut last_size = 0;
    for bs in 0..=1 {
        let config = StoreConfig { auto_commit_buffer_size: Some(bs), ..Default::default() };
        let mut store = MvStore::open_with(&file, config).unwrap();
        let m = store.open_map("data", DataType::Long, DataType::ByteArray).unwrap();
        for i in 0..1000 {
            store.put(m, l(i), Datum::Bytes(data.clone())).unwrap();
        }
        let size = store.file_size();
        assert!(size > last_size, "last:{last_size} now: {size}");
        last_size = size;
        store.close().unwrap();
    }

    let mut store = MvStore::open(&file).unwrap();
    let m = store.open_map("data", DataType::Long, DataType::ByteArray).unwrap();
    assert!(store.get(m, &l(1)).unwrap().is_some());
    store.put(m, l(-1), Datum::Bytes(data.clone())).unwrap();
    store.commit().unwrap();
    store.put(m, l(-2), Datum::Bytes(data.clone())).unwrap();
    store.close().unwrap();

    let mut store = MvStore::open(&file).unwrap();
    let m = store.open_map("data", DataType::Long, DataType::ByteArray).unwrap();
    assert!(store.get(m, &l(-1)).unwrap().is_some());
    assert!(store.get(m, &l(-2)).unwrap().is_some());
    store.close().unwrap();
}

#[test]
fn test_write_delay() {
    use h2database::mvstore::SharedMvStore;
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testWriteDelay");
    let disabled = || StoreConfig { auto_commit_delay: 0, ..Default::default() };

    let s = SharedMvStore::open_with(&file, disabled()).unwrap();
    {
        let mut st = s.lock();
        let m = st.open_map("data", DataType::Long, DataType::String).unwrap();
        st.put(m, l(1), self::s("1")).unwrap();
        st.commit().unwrap();
    }
    s.close().unwrap();
    let s = SharedMvStore::open_with(&file, disabled()).unwrap();
    {
        let mut st = s.lock();
        let m = st.open_map("data", DataType::Long, DataType::String).unwrap();
        assert_eq!(1, st.size_of(m).unwrap());
    }
    s.close().unwrap();

    std::fs::remove_file(&file).unwrap();
    let s = SharedMvStore::open_with(&file, StoreConfig::default()).unwrap();
    {
        let mut st = s.lock();
        let m = st.open_map("data", DataType::Long, DataType::String).unwrap();
        st.put(m, l(1), self::s("Hello")).unwrap();
        st.put(m, l(2), self::s("World.")).unwrap();
        st.commit().unwrap();
    }
    s.close().unwrap();

    let s = SharedMvStore::open_with(&file, StoreConfig::default()).unwrap();
    s.set_auto_commit_delay(2);
    let (m, v, time);
    {
        let mut st = s.lock();
        m = st.open_map("data", DataType::Long, DataType::String).unwrap();
        assert_eq!(Some(self::s("World.")), st.get(m, &l(2)).unwrap());
        st.put(m, l(2), self::s("World")).unwrap();
        st.commit().unwrap();
        v = st.current_version();
        time = Instant::now();
        st.put(m, l(3), self::s("!")).unwrap();
    }
    loop {
        if s.lock().current_version() > v {
            break;
        }
        assert!(time.elapsed() <= Duration::from_secs(1), "diff={:?}", time.elapsed());
        std::thread::sleep(Duration::from_millis(10));
    }
    s.close_immediately();

    let mut store = MvStore::open(&file).unwrap();
    let m = store.open_map("data", DataType::Long, DataType::String).unwrap();
    assert_eq!(Some(self::s("Hello")), store.get(m, &l(1)).unwrap());
    assert_eq!(Some(self::s("World")), store.get(m, &l(2)).unwrap());
    assert_eq!(Some(self::s("!")), store.get(m, &l(3)).unwrap());
    store.close().unwrap();
}

#[test]
fn test_background_exception_listener() {
    use h2database::mvstore::error::ERROR_CLOSED;
    use h2database::mvstore::{BackgroundExceptionHandler, SharedMvStore};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testBackgroundExceptionListener");
    let ex_ref: Arc<Mutex<Option<i32>>> = Arc::new(Mutex::new(None));
    let handler_ref = ex_ref.clone();
    let config = StoreConfig {
        background_exception_handler: Some(BackgroundExceptionHandler::new(move |e| {
            *handler_ref.lock().unwrap() = Some(e.code);
        })),
        ..Default::default()
    };
    let s = SharedMvStore::open_with(&file, config).unwrap();
    s.set_auto_commit_delay(10);
    let m = s.lock().open_map("data", DataType::Long, DataType::String).unwrap();
    s.lock().close_file_store();
    let put = s.lock().put(m, l(1), self::s("Hello"));
    match put {
        Ok(_) => {
            for _ in 0..200 {
                if ex_ref.lock().unwrap().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(Some(ERROR_CLOSED), *ex_ref.lock().unwrap());
        }
        // sometimes it is detected right away
        Err(e) => assert_eq!(ERROR_CLOSED, e.code),
    }
    s.close_immediately();
}

/// `ObjectDataType` keys and values; the unsaved memory is H2's `Page.getMemory` accounting, the `MemoryEstimator`
/// averages included (checked against H2's jar put by put: 193 after open, 486 after openMap, 685 after the first
/// put, 93832 after 1000).
#[test]
fn test_fast_delete() {
    use h2database::mvstore::JavaObject;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testFastDelete");
    let int = |i: i32| Datum::Object(JavaObject::Integer(i));
    {
        let mut s = open_store_1000_pss(&file, 700);
        let m = s.open_map("data", DataType::Object, DataType::Object).unwrap();
        let counters = s.io_counters();
        for i in 0..1000 {
            s.put(m, int(i), Datum::Object(JavaObject::String("Hello World".into()))).unwrap();
            assert_eq!(i as i64 + 1, s.size_of(m).unwrap());
        }
        assert_eq!(1000, s.size_of(m).unwrap());
        // memory calculations were adjusted, so as this out-of-the-thin-air number
        assert_eq!(93832, s.unsaved_memory());
        s.commit().unwrap();
        assert_eq!(2, counters.write_count());
        s.close().unwrap();
    }
    let mut s = open_store(&file);
    let counters = s.io_counters();
    let m = s.open_map("data", DataType::Object, DataType::Object).unwrap();
    s.clear(m).unwrap();
    assert_eq!(0, s.size_of(m).unwrap());
    s.commit().unwrap();
    // ensure only nodes are read, but not leaves
    assert_eq!(7, counters.read_count());
    assert!(counters.write_count() < 5);
    s.close().unwrap();
}

fn open_store_1000_pss(file: &std::path::Path, page_split_size: usize) -> MvStore {
    open_store_split(Some(file), page_split_size)
}
