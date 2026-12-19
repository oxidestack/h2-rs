//! Reading the H2 database Keycloak 26.5.3 `start-dev` wrote (`data/h2/keycloakdb.mv.db`, captured from the
//! oracle image after a clean shutdown) and comparing with what the real H2 2.3.230 reads from it.

mod common;

use h2database::mvstore::{MvStore, StoreConfig};

fn open_fixture() -> (tempfile::TempDir, MvStore) {
    let dir = tempfile::tempdir().unwrap();
    let copy = common::oracle_copy(&dir);
    let store = MvStore::open_with(copy, StoreConfig { read_only: true, ..Default::default() }).unwrap();
    (dir, store)
}

/// Layout and meta maps, as `tools/H2Tool.java meta` prints them.
fn dump(store: &MvStore) -> String {
    let mut out = String::new();
    for (k, v) in store.layout_map().unwrap() {
        out.push_str(&format!("layout {k} = {v}\n"));
    }
    for (k, v) in store.meta_map().unwrap() {
        out.push_str(&format!("meta {k} = {v}\n"));
    }
    out
}

#[test]
fn store_header_of_the_oracle_file() {
    let (_dir, store) = open_fixture();
    let h = store.store_header();
    assert_eq!("2", h["H"]);
    assert_eq!("1000", h["blockSize"]);
    assert_eq!("3", h["format"]);
    assert_eq!("1", h["clean"]);
    let last = store.last_chunk().unwrap();
    assert_eq!(h["chunk"], format!("{:x}", last.id));
}

#[test]
fn layout_and_meta_maps_equal_h2s() {
    let (_dir, store) = open_fixture();
    // H2 reads a copy, so the fixture is never opened by Java
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("k.mv.db");
    std::fs::copy(common::oracle_fixture(), &copy).unwrap();
    let expected = common::h2_tool(&["meta", common::path_str(&copy)]);
    assert_eq!(expected, dump(&store));
}

#[test]
fn map_names_include_keycloak_tables() {
    let (_dir, store) = open_fixture();
    let names = store.map_names().unwrap();
    for n in ["_", "lobData", "lobMap", "lobRef", "openTransactions", "table.0", "tempLobMap"] {
        assert!(names.iter().any(|x| x == n), "missing {n} in {names:?}");
    }
    assert!(names.iter().filter(|n| n.starts_with("table.")).count() > 90);
}
