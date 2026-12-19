//! `TransactionStore` against the real H2 2.3.230: undo logs and versioned entries written by one are read,
//! recovered and rolled back by the other.

mod common;

use common::{h2_tool, path_str};
use h2database::mvstore::tx::{TransactionStore, Tx, TxMap};
use h2database::mvstore::{DataType, Datum, MvStore};

fn s(x: &str) -> Datum {
    Datum::Str(x.to_string())
}

fn open_ts(file: &std::path::Path) -> TransactionStore {
    let store = MvStore::open(file).unwrap();
    // H2's `new TransactionStore(store)` defaults to ObjectDataType; every map here names its types
    let mut ts = TransactionStore::new(store, DataType::String, 0).unwrap();
    ts.init().unwrap();
    ts
}

fn data(ts: &mut TransactionStore, tx: Tx) -> TxMap {
    ts.open_map(tx, "data", Some(DataType::String), Some(DataType::String)).unwrap()
}

/// What `H2Tool txdump` prints, computed here.
fn dump(file: &std::path::Path) -> String {
    let mut ts = open_ts(file);
    let mut out = String::new();
    for t in ts.open_transactions().unwrap() {
        out.push_str(&format!("open {} {}\n", t.id, ts.status(t).unwrap()));
    }
    let entries = |ts: &mut TransactionStore, label: &str, out: &mut String| {
        let t = ts.begin().unwrap();
        let m = data(ts, t);
        for (k, v) in ts.entries(m, None, None, false).unwrap() {
            out.push_str(&format!("{label} {}={}\n", k.as_str().unwrap(), v.as_str().unwrap()));
        }
        (t, m)
    };
    let (t, _) = entries(&mut ts, "before", &mut out);
    ts.commit(t).unwrap();
    ts.end_leftover_transactions().unwrap();
    let (t, m) = entries(&mut ts, "after", &mut out);
    out.push_str(&format!("raw {}\n", ts.size_max(m).unwrap()));
    ts.commit(t).unwrap();
    ts.close().unwrap().close().unwrap();
    out
}

const EXPECTED: &str = "open 1 1\nbefore a=1\nbefore b=2\nbefore c=3\nafter a=1\nafter b=2\nafter c=3\nraw 3\n";

#[test]
fn open_transaction_written_by_h2_is_rolled_back_here() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("tx.mv.db");
    h2_tool(&["txgen", path_str(&file)]);
    // H2's ids: the committed transaction was 1 and is gone; the open one reused slot 1
    let ours = dump(&file);
    assert_eq!(ours, EXPECTED);
    // and H2 agrees with the store this left behind
    assert_eq!(
        h2_tool(&["txdump", path_str(&file)]),
        "before a=1\nbefore b=2\nbefore c=3\nafter a=1\nafter b=2\nafter c=3\nraw 3\n"
    );
}

#[test]
fn h2_reads_the_same_store_as_we_do() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mv.db");
    let b = dir.path().join("b.mv.db");
    h2_tool(&["txgen", path_str(&a)]);
    std::fs::copy(&a, &b).unwrap();
    assert_eq!(h2_tool(&["txdump", path_str(&a)]), EXPECTED);
    assert_eq!(dump(&b), EXPECTED);
}

fn write_here(file: &std::path::Path) {
    let store = MvStore::open(file).unwrap();
    let mut ts = TransactionStore::new(store, DataType::String, 0).unwrap();
    ts.init().unwrap();
    let t1 = ts.begin().unwrap();
    let m1 = data(&mut ts, t1);
    ts.put(m1, s("a"), s("1")).unwrap();
    ts.put(m1, s("b"), s("2")).unwrap();
    ts.put(m1, s("c"), s("3")).unwrap();
    ts.commit(t1).unwrap();
    let t2 = ts.begin().unwrap();
    let m2 = data(&mut ts, t2);
    ts.put(m2, s("b"), s("20")).unwrap();
    ts.remove(m2, s("c")).unwrap();
    ts.put(m2, s("d"), s("4")).unwrap();
    assert_eq!(ts.get(m2, &s("b")).unwrap(), Some(s("20")));
    ts.close().unwrap().close().unwrap();
}

#[test]
fn open_transaction_written_here_is_rolled_back_by_h2() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("tx.mv.db");
    write_here(&file);
    assert_eq!(h2_tool(&["txdump", path_str(&file)]), EXPECTED);
    // after H2's rollback and close, the store reads the same here
    assert_eq!(dump(&file), "before a=1\nbefore b=2\nbefore c=3\nafter a=1\nafter b=2\nafter c=3\nraw 3\n");
}

#[test]
fn transaction_committed_here_is_committed_for_h2() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("tx.mv.db");
    {
        let store = MvStore::open(&file).unwrap();
        let mut ts = TransactionStore::new(store, DataType::String, 0).unwrap();
        ts.init().unwrap();
        let t = ts.begin().unwrap();
        let m = data(&mut ts, t);
        ts.put(m, s("x"), s("1")).unwrap();
        ts.put(m, s("y"), s("2")).unwrap();
        ts.commit(t).unwrap();
        let t = ts.begin().unwrap();
        let m = data(&mut ts, t);
        ts.put(m, s("x"), s("10")).unwrap();
        ts.remove(m, s("y")).unwrap();
        ts.commit(t).unwrap();
        ts.close().unwrap().close().unwrap();
    }
    assert_eq!(h2_tool(&["txdump", path_str(&file)]), "before x=10\nafter x=10\nraw 1\n");
}

/// A store left without a clean shutdown in the middle of an open transaction: H2 recovers the last stored
/// version and rolls the transaction back; the undo log written here is what it reads.
#[test]
fn unclean_shutdown_with_open_transaction_recovers_in_h2() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("tx.mv.db");
    {
        let store = MvStore::open(&file).unwrap();
        let mut ts = TransactionStore::new(store, DataType::String, 0).unwrap();
        ts.init().unwrap();
        let t = ts.begin().unwrap();
        let m = data(&mut ts, t);
        ts.put(m, s("k"), s("committed")).unwrap();
        ts.commit(t).unwrap();
        let t = ts.begin().unwrap();
        let m = data(&mut ts, t);
        ts.put(m, s("k"), s("open")).unwrap();
        ts.put(m, s("n"), s("new")).unwrap();
        ts.store_mut().commit().unwrap();
        ts.into_store().close_immediately();
    }
    assert_eq!(h2_tool(&["txdump", path_str(&file)]), "open 1 1\nbefore k=committed\nafter k=committed\nraw 1\n");
}

/// The oracle's database file through `TransactionStore` (as H2's SQL `Store` opens it): no leftover
/// transactions, and a table read through a transaction equals the committed rows.
#[test]
fn oracle_database_opens_as_a_transaction_store() {
    use h2database::db::Database;
    use h2database::mvstore::StoreConfig;
    let dir = tempfile::tempdir().unwrap();
    let copy = common::oracle_copy(&dir);
    let realm_id = {
        let mut db = Database::open(&copy, StoreConfig { read_only: true, ..Default::default() }).unwrap();
        let (t, rows) = db.rows_of("REALM").unwrap().unwrap();
        let expected = rows.len();
        db.close().unwrap();
        (t.id, expected)
    };
    let store = MvStore::open(&copy).unwrap();
    let mut ts = TransactionStore::new(store, DataType::Value, 10_000).unwrap();
    ts.init().unwrap();
    assert!(ts.open_transactions().unwrap().is_empty());
    let t = ts.begin().unwrap();
    let m = ts.open_map(t, &format!("table.{}", realm_id.0), None, None).unwrap();
    assert_eq!(ts.size(m).unwrap(), realm_id.1 as i64);
    assert_eq!(ts.entries(m, None, None, false).unwrap().len(), realm_id.1);
    ts.commit(t).unwrap();
    ts.close().unwrap().close().unwrap();
}
