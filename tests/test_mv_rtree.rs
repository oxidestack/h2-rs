//! Port of `org.h2.test.store.TestMVRTree` (H2 2.3.230): the R-tree map (`org.h2.mvstore.rtree.MVRTreeMap`) with the
//! test's inputs and its `Random` seeds, and (own tests) R-tree map files exchanged with the real H2, in both
//! directions. `render` (a PNG of the tree) is a debugging aid that never runs with the test's sizes.
//!
//! `MVRTreeMap.Builder<>()` without a value type stores values with `ObjectDataType`, `Integer` and `String` here;
//! `valueType(StringDataType.INSTANCE)` is [`DataType::String`].

mod common;

use std::collections::HashMap;

use common::JavaRandom;
use h2database::mvstore::rtree::SpatialKey;
use h2database::mvstore::store::RTreeCursor;
use h2database::mvstore::types::JavaObject;
use h2database::mvstore::{DataType, Datum, MapId, MvStore, StoreConfig};

fn obj_str(s: &str) -> Datum {
    Datum::Object(JavaObject::String(s.to_string()))
}

fn obj_int(i: i32) -> Datum {
    Datum::Object(JavaObject::Integer(i))
}

fn key(id: i64, min_max: [f32; 4]) -> SpatialKey {
    SpatialKey::new(id, &min_max)
}

fn open_store(file: Option<&std::path::Path>, page_split_size: usize) -> MvStore {
    let config = StoreConfig { page_split_size, ..Default::default() };
    match file {
        Some(f) => MvStore::open_with(f, config).unwrap(),
        None => MvStore::open_in_memory("", config).unwrap(),
    }
}

fn keys(cursor: RTreeCursor<'_>) -> Vec<SpatialKey> {
    cursor.map(|k| k.unwrap()).collect()
}

/// `for (Spatial k : r.keySet())`.
fn key_set(s: &MvStore, map: MapId) -> Vec<SpatialKey> {
    s.entries(map)
        .unwrap()
        .into_iter()
        .map(|(k, _)| match k {
            Datum::Spatial(k) => k,
            other => panic!("{other:?}"),
        })
        .collect()
}

/// `MVMap.put` / `MVRTreeMap.add` with a `String` value.
fn put(s: &mut MvStore, map: MapId, k: &SpatialKey, v: &str, object_values: bool) {
    let v = if object_values { obj_str(v) } else { Datum::Str(v.to_string()) };
    s.put(map, Datum::Spatial(k.clone()), v).unwrap();
}

fn get(s: &MvStore, map: MapId, k: &SpatialKey) -> Option<Datum> {
    s.get(map, &Datum::Spatial(k.clone())).unwrap()
}

#[test]
fn test_remove_all() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_store(Some(&dir.path().join("testRemoveAll")), 100);
    let map = s.open_rtree_map("data", 2, DataType::Object).unwrap();
    let mut r = JavaRandom::new(1);
    for i in 0..1000 {
        let x = r.next_float() * 50.0;
        let y = r.next_float() * 50.0;
        let k = key((i % 100) as i64, [x, x + 2.0, y, y + 1.0]);
        put(&mut s, map, &k, &format!("i:{i}"), true);
    }
    s.commit().unwrap();
    s.clear(map).unwrap();
    assert_eq!(0, s.size_of(map).unwrap());
    s.close().unwrap();
}

#[test]
fn test_random_insert() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_store(Some(&dir.path().join("testRandomInsert")), 100);
    let map = s.open_rtree_map("data", 2, DataType::Object).unwrap();
    let mut r = JavaRandom::new(1);
    for i in 0..1000 {
        if i % 100 == 0 {
            r.set_seed(1);
        }
        let x = r.next_float() * 50.0;
        let y = r.next_float() * 50.0;
        let k = key((i % 100) as i64, [x, x + 2.0, y, y + 1.0]);
        put(&mut s, map, &k, &format!("i:{i}"), true);
        if i % 10 == 0 {
            s.commit().unwrap();
        }
    }
    // ids repeat every 100 puts with the same rectangles: 100 entries are left
    assert_eq!(100, s.size_of(map).unwrap());
    s.close().unwrap();
}

#[test]
fn test_spatial_key() {
    let a0 = key(0, [1.0, 2.0, 3.0, 4.0]);
    let a1 = key(0, [1.0, 2.0, 3.0, 4.0]);
    let b0 = key(1, [1.0, 2.0, 3.0, 4.0]);
    let c0 = key(1, [1.1, 2.2, 3.3, 4.4]);
    assert_eq!(0, a0.hash_code());
    assert_eq!(1, b0.hash_code());
    assert!(a0 == a0);
    assert!(a0 == a1);
    assert!(a0 != b0);
    assert!(a0.equals_ignoring_id(&b0));
    assert!(b0 != c0);
    assert!(!b0.equals_ignoring_id(&c0));
    assert_eq!("0: (1.0/2.0, 3.0/4.0)", a0.to_java_string());
    assert_eq!("1: (1.0/2.0, 3.0/4.0)", b0.to_java_string());
    assert_eq!("1: (1.1/2.2, 3.3/4.4)", c0.to_java_string());
}

#[test]
fn test_example() {
    // an in-memory store with an R-tree map
    let mut s = open_store(None, 16 * 1024);
    let r = s.open_rtree_map("data", 2, DataType::Object).unwrap();
    // two key-value pairs: the key id (to make the key unique), then the min x, max x, min y, max y
    s.rtree_add(r, key(0, [-3.0, -2.0, 2.0, 3.0]), obj_str("left")).unwrap();
    s.rtree_add(r, key(1, [3.0, 4.0, 4.0, 5.0]), obj_str("right")).unwrap();
    let found = keys(s.rtree_find_intersecting_keys(r, &key(0, [0.0, 9.0, 3.0, 6.0])).unwrap());
    // `right` overlaps the window (x 3..4 within 0..9, y 4..5 within 3..6); `left` does not (x -3..-2)
    assert_eq!(vec![key(1, [3.0, 4.0, 4.0, 5.0])], found);
    s.close().unwrap();
}

/// `TestMVRTree.testMany`'s keys: `new SpatialKey(i, x - p, x + p, y - p, y + p)` from one `Random(1)`.
fn many_key(rand: &mut JavaRandom, i: i64) -> SpatialKey {
    let x = rand.next_float();
    let y = rand.next_float();
    let p = (rand.next_float() as f64 * 0.000001) as f32;
    key(i, [x - p, x + p, y - p, y + p])
}

#[test]
fn test_many() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testMany");
    let len = 1000i64;
    {
        let mut s = open_store(Some(&file), 1000);
        let r = s.open_rtree_map("data", 2, DataType::String).unwrap();
        let mut rand = JavaRandom::new(1);
        for i in 0..len {
            let k = many_key(&mut rand, i);
            s.rtree_add(r, k, Datum::Str(i.to_string())).unwrap();
            if i > 0 && (i % len / 10) == 0 {
                s.commit().unwrap();
            }
        }
        s.close().unwrap();
    }
    let mut s = open_store(Some(&file), 1000);
    let r = s.open_rtree_map("data", 2, DataType::String).unwrap();
    let mut rand = JavaRandom::new(1);
    for i in 0..len {
        let k = many_key(&mut rand, i);
        assert_eq!(Some(Datum::Str(i.to_string())), get(&s, r, &k));
    }
    assert_eq!(len, s.size_of(r).unwrap());
    let mut count = 0;
    for k in key_set(&s, r) {
        assert!(get(&s, r, &k).is_some());
        count += 1;
    }
    assert_eq!(len, count);
    let mut rand = JavaRandom::new(1);
    for i in 0..len {
        let k = many_key(&mut rand, i);
        s.remove(r, &Datum::Spatial(k)).unwrap();
    }
    assert_eq!(0, s.size_of(r).unwrap());
    s.close().unwrap();
}

/// `TestMVRTree.key(id, y, x, population)`.
fn city(id: i64, y: f64, x: f64, population: i32) -> SpatialKey {
    let a = ((x as i32) as f64 + (x - (x as i32) as f64) * 5.0 / 3.0) as f32;
    let b = 50.0f32 - ((y as i32) as f64 + (y - (y as i32) as f64) * 5.0 / 3.0) as f32;
    let s = (population as f64 / 10000000.0).sqrt() as f32;
    key(id, [a - s, a + s, b - s, b + s])
}

fn strings(s: &MvStore, map: MapId, ks: &[SpatialKey]) -> Vec<String> {
    ks.iter()
        .map(|k| match get(s, map, k) {
            Some(Datum::Str(v)) => v,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn test_simple() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_store(Some(&dir.path().join("testSimple")), 1000);
    let r = s.open_rtree_map("data", 2, DataType::String).unwrap();
    let cities = [
        ("Bern", city(0, 46.57, 7.27, 124381)),
        ("Basel", city(1, 47.34, 7.36, 170903)),
        ("Zurich", city(2, 47.22, 8.33, 376008)),
        ("Lucerne", city(3, 47.03, 8.18, 77491)),
        ("Geneva", city(4, 46.12, 6.09, 191803)),
        ("Lausanne", city(5, 46.31, 6.38, 127821)),
        ("Winterthur", city(6, 47.30, 8.45, 102966)),
        ("St. Gallen", city(7, 47.25, 9.22, 73500)),
        ("Biel/Bienne", city(8, 47.08, 7.15, 51203)),
        ("Lugano", city(9, 46.00, 8.57, 54667)),
        ("Thun", city(10, 46.46, 7.38, 42623)),
        ("Bellinzona", city(11, 46.12, 9.01, 17373)),
        ("Chur", city(12, 46.51, 9.32, 33756)),
    ];
    for (name, k) in &cities {
        s.put(r, Datum::Spatial(k.clone()), Datum::Str(name.to_string())).unwrap();
    }
    let mut list = strings(&s, r, &key_set(&s, r));
    assert_eq!(13, list.len());
    list.sort();
    assert_eq!(
        "[Basel, Bellinzona, Bern, Biel/Bienne, Chur, Geneva, Lausanne, Lucerne, Lugano, St. Gallen, Thun, Winterthur, Zurich]",
        format!("[{}]", list.join(", "))
    );

    // intersection
    let k = city(0, 47.34, 7.36, 0);
    let mut list = strings(&s, r, &keys(s.rtree_find_intersecting_keys(r, &k).unwrap()));
    list.sort();
    assert_eq!(vec!["Basel".to_string()], list);

    // contains
    let k = city(0, 47.34, 7.36, 0);
    assert_eq!(0, keys(s.rtree_find_contained_keys(r, &k).unwrap()).len());
    let k = city(0, 47.34, 7.36, 171000);
    let list = strings(&s, r, &keys(s.rtree_find_contained_keys(r, &k).unwrap()));
    assert_eq!(vec!["Basel".to_string()], list);
    s.close().unwrap();
}

#[test]
fn test_random() {
    random(true);
    random(false);
}

fn random(quadratic_split: bool) {
    let dir = tempfile::tempdir().unwrap();
    let mut s = open_store(Some(&dir.path().join("testRandom")), 1000);
    let m = s.open_rtree_map("data", 2, DataType::Object).unwrap();
    s.rtree_set_quadratic_split(m, quadratic_split).unwrap();
    assert_eq!(quadratic_split, s.rtree_is_quadratic_split(m).unwrap());
    // HashMap<Spatial, String>: the key's id and rectangle (as `SpatialKey.equals`)
    let ident = |k: &SpatialKey| (k.id, k.min_max.iter().map(|f| f.to_bits()).collect::<Vec<_>>());
    let mut map: HashMap<(i64, Vec<u32>), String> = HashMap::new();
    let mut rand = JavaRandom::new(1);
    let operation_count = 10000;
    let max_value = 300;
    for _ in 0..operation_count {
        let id = rand.next_int(max_value);
        let mut rk = JavaRandom::new(id as i64);
        let x = rk.next_float();
        let y = rk.next_float();
        let mut p = (rk.next_float() as f64 * 0.000001) as f32;
        let mut k = key(id as i64, [x - p, x + p, y - p, y + p]);
        let v = rand.next_int_unbounded().to_string();
        match rand.next_int(5) {
            0 => {
                s.put(m, Datum::Spatial(k.clone()), obj_str(&v)).unwrap();
                map.insert(ident(&k), v);
            }
            1 => {
                s.remove(m, &Datum::Spatial(k.clone())).unwrap();
                map.remove(&ident(&k));
            }
            2 => {
                p = (rk.next_float() as f64 * 0.01) as f32;
                k = key(id as i64, [x - p, x + p, y - p, y + p]);
                for n in keys(s.rtree_find_intersecting_keys(m, &k).unwrap()) {
                    assert!(map.get(&ident(&n)).is_some());
                }
            }
            3 => {
                p = (rk.next_float() as f64 * 0.01) as f32;
                k = key(id as i64, [x - p, x + p, y - p, y + p]);
                for n in keys(s.rtree_find_contained_keys(m, &k).unwrap()) {
                    assert!(map.get(&ident(&n)).is_some());
                }
            }
            _ => {
                let a = map.get(&ident(&k)).map(|v| obj_str(v));
                let b = get(&s, m, &k);
                assert_eq!(a, b);
            }
        }
        assert_eq!(map.len() as i64, s.size_of(m).unwrap());
    }
    s.close().unwrap();
}

#[test]
fn test_random_find() {
    let mut s = open_store(None, 1000);
    let m = s.open_rtree_map("data", 2, DataType::Object).unwrap();
    let max = 100i32;
    for x in 0..max {
        for y in 0..max {
            let id = x * max + y;
            let k = key(id as i64, [x as f32, x as f32, y as f32, y as f32]);
            s.put(m, Datum::Spatial(k), obj_int(id)).unwrap();
        }
    }
    let mut rand = JavaRandom::new(1);
    let operation_count = 1000;
    for _ in 0..operation_count {
        let x1 = rand.next_int(max);
        let y1 = rand.next_int(10);
        let x2 = rand.next_int(10);
        let y2 = rand.next_int(10);
        let intersecting = 0.max(x2 - x1 + 1) * 0.max(y2 - y1 + 1);
        let contained = 0.max(x2 - x1 - 1) * 0.max(y2 - y1 - 1);
        let k = key(0, [x1 as f32, x2 as f32, y1 as f32, y2 as f32]);
        let mut count = 0;
        for t in keys(s.rtree_find_contained_keys(m, &k).unwrap()) {
            assert!(t.min(0) > x1 as f32);
            assert!(t.min(1) > y1 as f32);
            assert!(t.max(0) < x2 as f32);
            assert!(t.max(1) < y2 as f32);
            count += 1;
        }
        assert_eq!(contained, count);
        let mut count = 0;
        for t in keys(s.rtree_find_intersecting_keys(m, &k).unwrap()) {
            assert!(t.min(0) >= x1 as f32);
            assert!(t.min(1) >= y1 as f32);
            assert!(t.max(0) <= x2 as f32);
            assert!(t.max(1) <= y2 as f32);
            count += 1;
        }
        assert_eq!(intersecting, count);
    }
    s.close().unwrap();
}

// ---------------------------------------------------------------------------------------------------------------
// R-tree map files exchanged with the real H2 (`H2Tool rtgen|rtdump|rtadd`)

/// The entries `H2Tool rtgen` writes: from `Random(7)`, `n` rectangles, a point in y for every fifth.
fn gen_entry(rand: &mut JavaRandom, i: i64) -> SpatialKey {
    let x = rand.next_float() * 100.0;
    let y = rand.next_float() * 100.0;
    let w = rand.next_float() * 3.0;
    let h = if i % 5 == 0 { 0.0 } else { rand.next_float() * 3.0 };
    key(i, [x, x + w, y, y + h])
}

/// What `H2Tool rtgen <file> <level> <n>` does, through this port.
fn rust_gen(file: &std::path::Path, level: i32, n: i64) {
    let mut s = MvStore::open_with(file, StoreConfig { compression_level: level, ..Default::default() }).unwrap();
    let r = s.open_rtree_map("rt", 2, DataType::String).unwrap();
    let mut rand = JavaRandom::new(7);
    for i in 0..n {
        let k = gen_entry(&mut rand, i);
        s.rtree_add(r, k, Datum::Str(format!("v{i}"))).unwrap();
        if i % 400 == 399 {
            s.commit().unwrap();
        }
    }
    s.commit().unwrap();
    for k in key_set(&s, r) {
        if k.id % 3 == 0 {
            s.remove(r, &Datum::Spatial(k)).unwrap();
        }
    }
    s.commit().unwrap();
    s.close().unwrap();
}

fn f(x: f32) -> String {
    h2database::util::big_decimal::java_float_to_string(x)
}

/// `H2Tool rtdump` over this port: the entries sorted by id, the size and the answers to three windows.
fn rust_dump(file: &std::path::Path, read_only: bool) -> String {
    let mut s = MvStore::open_with(file, StoreConfig { read_only, ..Default::default() }).unwrap();
    let r = s.open_rtree_map("rt", 2, DataType::String).unwrap();
    let mut all = std::collections::BTreeMap::new();
    for (k, v) in s.entries(r).unwrap() {
        let (Datum::Spatial(k), Datum::Str(v)) = (k, v) else { panic!() };
        all.insert(k.id, format!("{}\t{} {} {} {}\t{}", k.id, f(k.min(0)), f(k.max(0)), f(k.min(1)), f(k.max(1)), v));
    }
    let mut out = String::new();
    for line in all.values() {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(&format!("size {}\n", s.size_of(r).unwrap()));
    let windows: [[f32; 4]; 3] = [[10.0, 30.0, 10.0, 30.0], [0.0, 100.0, 50.0, 60.0], [90.0, 120.0, 90.0, 120.0]];
    for w in windows {
        for mode in 0..2 {
            let q = key(0, w);
            let found = if mode == 0 {
                s.rtree_find_intersecting_keys(r, &q).unwrap()
            } else {
                s.rtree_find_contained_keys(r, &q).unwrap()
            };
            let mut ids: Vec<i64> = found.map(|k| k.unwrap().id).collect();
            ids.sort();
            let ids: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
            let w: Vec<String> = w.iter().map(|x| f(*x)).collect();
            out.push_str(&format!(
                "{} [{}] [{}]\n",
                if mode == 0 { "intersect" } else { "contained" },
                w.join(", "),
                ids.join(", ")
            ));
        }
    }
    s.close().unwrap();
    out
}

fn h2_dump(file: &std::path::Path) -> String {
    common::h2_tool(&["rtdump", common::path_str(file), "rt"])
}

fn read_h2_written(level: i32) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("rt.mv.db");
    common::h2_tool(&["rtgen", common::path_str(&file), &level.to_string(), "1500"]);
    let expected = h2_dump(&file);
    assert!(expected.lines().count() > 900, "{expected}");
    assert_eq!(expected, rust_dump(&file, true), "compression level {level}");
}

#[test]
fn read_r_tree_written_by_h2() {
    read_h2_written(0);
}

#[test]
fn read_r_tree_written_by_h2_lzf() {
    read_h2_written(1);
}

#[test]
fn read_r_tree_written_by_h2_deflate() {
    read_h2_written(2);
}

#[test]
fn h2_reads_r_tree_written_here() {
    for level in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rt.mv.db");
        rust_gen(&file, level, 1500);
        let from_h2 = h2_dump(&file);
        assert!(from_h2.lines().count() > 900, "{from_h2}");
        assert_eq!(from_h2, rust_dump(&file, true), "compression level {level}");
    }
}

#[test]
fn files_written_by_either_side_are_extended_by_the_other() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("rt.mv.db");
    // H2's file, then an entry added here, then one added by H2, each read back by the other
    common::h2_tool(&["rtgen", common::path_str(&file), "0", "600"]);
    {
        let mut s = MvStore::open(&file).unwrap();
        let r = s.open_rtree_map("rt", 2, DataType::String).unwrap();
        s.rtree_add(r, key(10_000, [1.0, 2.0, 3.0, 4.0]), Datum::Str("from-rs".into())).unwrap();
        s.close().unwrap();
    }
    common::h2_tool(&["rtadd", common::path_str(&file), "rt", "10001", "5.5", "6.5", "7.5", "8.5", "from-h2"]);
    let expected = h2_dump(&file);
    assert!(expected.contains("10000\t1.0 2.0 3.0 4.0\tfrom-rs"), "{expected}");
    assert!(expected.contains("10001\t5.5 6.5 7.5 8.5\tfrom-h2"), "{expected}");
    assert_eq!(expected, rust_dump(&file, true));
}

/// `H2Tool rtnodes` over this port: the node pages' bounding boxes depth first, then the ids in tree order.
fn rust_nodes(file: &std::path::Path) -> String {
    let mut s = MvStore::open_with(file, StoreConfig { read_only: true, ..Default::default() }).unwrap();
    let r = s.open_rtree_map("rt", 2, DataType::String).unwrap();
    let mut out = String::new();
    for k in s.rtree_node_keys(r).unwrap() {
        out.push_str(&format!("node {} {} {} {}\n", f(k.min(0)), f(k.max(0)), f(k.min(1)), f(k.max(1))));
    }
    out.push_str("ids");
    for k in key_set(&s, r) {
        out.push_str(&format!(" {}", k.id));
    }
    out.push('\n');
    s.close().unwrap();
    out
}

/// The same inputs build the same tree: the linear split, the choice of subtree and the bounds are H2's, so the
/// node boxes and the order of the entries equal those of the file H2 writes.
#[test]
fn tree_shape_equals_the_one_h2_builds() {
    let dir = tempfile::tempdir().unwrap();
    let h2_file = dir.path().join("h2.mv.db");
    let rs_file = dir.path().join("rs.mv.db");
    common::h2_tool(&["rtgen", common::path_str(&h2_file), "0", "1500"]);
    rust_gen(&rs_file, 0, 1500);
    let expected = common::h2_tool(&["rtnodes", common::path_str(&h2_file), "rt"]);
    assert!(expected.lines().count() > 20, "{expected}");
    assert_eq!(expected, rust_nodes(&h2_file), "H2's file read here");
    assert_eq!(
        expected,
        common::h2_tool(&["rtnodes", common::path_str(&rs_file), "rt"]),
        "this port's file read by H2"
    );
    assert_eq!(expected, rust_nodes(&rs_file), "this port's tree");
}
