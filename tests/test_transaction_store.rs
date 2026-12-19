//! Port of the single-threaded parts of `org.h2.test.store.TestTransactionStore` (H2 2.3.230). H2's tests use
//! in-memory stores and `ObjectDataType`; here stores are temporary files (committed only when the test says
//! so, as an in-memory store never writes) and keys and values go through `ValueDataType` (`INTEGER`,
//! `VARCHAR`), which orders them the same way. `testHCLFKey` runs as upstream (`LongDataType` keys and values). `testTwoPhaseCommit` runs with `VARCHAR` keys and values in the user map; the
//! prepared-transactions map is H2's own (`ObjectDataType`: `Integer` keys, `Object[]` values). The tests that run
//! threads on one store (`testConcurrentAdd`, `testConcurrentAddRemove`, `testStoreMultiThreadedReads`,
//! `testDeadLock`) go through `SharedTransactionStore` (the store behind a mutex, with H2's lock waits and deadlock
//! detection) over an in-memory store (`MVStore.open(null)`); `Task` is a thread with a stop flag as H2's
//! `org.h2.util.Task`. Not ported: `testCompareWithPostgreSQL` (needs a server).

mod common;

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use common::JavaRandom;
use h2database::mvstore::error::ERROR_TRANSACTIONS_DEADLOCK;
use h2database::mvstore::error::{ERROR_TOO_MANY_OPEN_TRANSACTIONS, ERROR_TRANSACTION_LOCKED};
use h2database::mvstore::tx::{STATUS_OPEN, STATUS_PREPARED, SharedTransactionStore, TransactionStore, TxMap};
use h2database::mvstore::{DataType, Datum, JavaObject, MvStore, StoreConfig};
use h2database::value::Value;

fn int(x: i32) -> Datum {
    Datum::Value(Value::Integer(x))
}

fn s(x: &str) -> Datum {
    Datum::Value(Value::Varchar(x.to_string()))
}

fn new_store(dir: &tempfile::TempDir) -> TransactionStore {
    let store = MvStore::open(dir.path().join("test.mv.db")).unwrap();
    let mut ts = TransactionStore::new(store, DataType::Value, 0).unwrap();
    ts.auto_commit = false;
    ts.init().unwrap();
    ts
}

fn open(ts: &mut TransactionStore, tx: h2database::mvstore::tx::Tx, name: &str) -> TxMap {
    ts.open_map(tx, name, None, None).unwrap()
}

fn keys(ts: &TransactionStore, m: TxMap) -> Vec<Datum> {
    ts.entries(m, None, None, false).unwrap().into_iter().map(|(k, _)| k).collect()
}

#[test]
fn test_count_with_open_transactions() {
    let dir = tempfile::tempdir().unwrap();
    let mut ts = new_store(&dir);
    let tx1 = ts.begin().unwrap();
    let map1 = open(&mut ts, tx1, "data");
    let size = 150;
    for i in 0..size {
        ts.put(map1, int(i), int(i * 10)).unwrap();
    }
    ts.commit(tx1).unwrap();
    let tx1 = ts.begin().unwrap();
    let map1 = open(&mut ts, tx1, "data");
    let tx2 = ts.begin().unwrap();
    let map2 = open(&mut ts, tx2, "data");
    let mut r = JavaRandom::new(1);
    for i in 0..size * 3 {
        assert_eq!(ts.size(map1).unwrap(), size as i64, "op: {i}");
        // keep the first 10%, and add 10%
        let k = size / 10 + r.next_int(size);
        if r.next_boolean() {
            ts.remove(map2, int(k)).unwrap();
        } else {
            ts.put(map2, int(k), int(i)).unwrap();
        }
    }
}

#[test]
fn test_concurrent_update() {
    let dir = tempfile::tempdir().unwrap();
    let mut ts = new_store(&dir);
    let tx1 = ts.begin().unwrap();
    let map1 = open(&mut ts, tx1, "data");
    ts.put(map1, int(1), int(10)).unwrap();
    let tx2 = ts.begin().unwrap();
    let map2 = open(&mut ts, tx2, "data");
    assert_eq!(ts.put(map2, int(1), int(20)).unwrap_err().code, ERROR_TRANSACTION_LOCKED);
    assert_eq!(ts.get(map1, &int(1)).unwrap(), Some(int(10)));
    assert_eq!(ts.get(map2, &int(1)).unwrap(), None);
    ts.commit(tx1).unwrap();
    assert_eq!(ts.get(map2, &int(1)).unwrap(), Some(int(10)));
}

#[test]
fn test_repeated_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut ts = new_store(&dir);
    let tx0 = ts.begin().unwrap();
    let map0 = open(&mut ts, tx0, "data");
    ts.put(map0, int(1), int(-1)).unwrap();
    ts.commit(tx0).unwrap();
    let tx = ts.begin().unwrap();
    let map = open(&mut ts, tx, "data");
    for i in 0..2000 {
        ts.put(map, int(1), int(i)).unwrap();
    }
    let tx2 = ts.begin().unwrap();
    let map2 = open(&mut ts, tx2, "data");
    assert_eq!(ts.get(map2, &int(1)).unwrap(), Some(int(-1)));
}

#[test]
fn test_transaction_age() {
    let dir = tempfile::tempdir().unwrap();
    let mut ts = new_store(&dir);
    ts.set_max_transaction_id(16).unwrap();
    let mut open_list = std::collections::VecDeque::new();
    let mut j = 1;
    for _ in 0..64 {
        let t = ts.begin().unwrap();
        open_list.push_back(t);
        assert_eq!(t.id, j);
        j += 1;
        if j > 16 {
            j = 1;
        }
        if open_list.len() >= 16 {
            let t = open_list.pop_front().unwrap();
            ts.commit(t).unwrap();
        }
    }

    let dir2 = tempfile::tempdir().unwrap();
    let mut ts2 = new_store(&dir2);
    ts2.set_max_transaction_id(16).unwrap();
    let mut fifo = std::collections::VecDeque::new();
    let mut open_count = 0;
    for i in 0..64 {
        if open_count >= 16 {
            assert_eq!(ts2.begin().unwrap_err().code, ERROR_TOO_MANY_OPEN_TRANSACTIONS);
            let first = fifo.pop_front().unwrap();
            ts2.commit(first).unwrap();
            open_count -= 1;
        }
        let t = ts2.begin().unwrap();
        let m = open(&mut ts2, t, "data");
        ts2.put(m, int(i), int(i)).unwrap();
        fifo.push_back(t);
        open_count += 1;
    }
}

#[test]
fn test_get_modified_maps() {
    let dir = tempfile::tempdir().unwrap();
    let mut ts = new_store(&dir);
    let tx = ts.begin().unwrap();
    open(&mut ts, tx, "m1");
    open(&mut ts, tx, "m2");
    open(&mut ts, tx, "m3");
    assert!(ts.changes(tx, 0).unwrap().is_empty());
    ts.commit(tx).unwrap();

    let tx = ts.begin().unwrap();
    let m1 = open(&mut ts, tx, "m1");
    let m2 = open(&mut ts, tx, "m2");
    let m3 = open(&mut ts, tx, "m3");
    ts.put(m1, s("1"), s("100")).unwrap();
    let sp = ts.set_savepoint(tx).unwrap();
    ts.put(m2, s("1"), s("100")).unwrap();
    ts.put(m3, s("1"), s("100")).unwrap();
    let names = |c: Vec<(String, Datum, Option<Datum>)>| -> Vec<String> {
        c.into_iter()
            .map(|(n, k, v)| {
                assert_eq!(k, s("1"));
                assert_eq!(v, None);
                n
            })
            .collect()
    };
    assert_eq!(names(ts.changes(tx, sp).unwrap()), ["m3", "m2"]);
    assert_eq!(names(ts.changes(tx, 0).unwrap()), ["m3", "m2", "m1"]);
    ts.rollback_to_savepoint(tx, sp).unwrap();
    assert_eq!(names(ts.changes(tx, 0).unwrap()), ["m1"]);
    ts.commit(tx).unwrap();
}

#[test]
fn test_key_iterator() {
    let dir = tempfile::tempdir().unwrap();
    let mut ts = new_store(&dir);
    let tx = ts.begin().unwrap();
    let m = open(&mut ts, tx, "test");
    ts.put(m, s("1"), s("Hello")).unwrap();
    ts.put(m, s("2"), s("World")).unwrap();
    ts.put(m, s("3"), s(".")).unwrap();
    ts.commit(tx).unwrap();

    let tx2 = ts.begin().unwrap();
    let m2 = open(&mut ts, tx2, "test");
    ts.remove(m2, s("2")).unwrap();
    ts.put(m2, s("3"), s("!")).unwrap();
    ts.put(m2, s("4"), s("?")).unwrap();

    let tx = ts.begin().unwrap();
    let m = open(&mut ts, tx, "test");
    assert_eq!(keys(&ts, m), [s("1"), s("2"), s("3")]);
    assert_eq!(keys(&ts, m2), [s("1"), s("3"), s("4")]);
}

#[test]
fn test_savepoint() {
    let dir = tempfile::tempdir().unwrap();
    let mut ts = new_store(&dir);
    let tx = ts.begin().unwrap();
    let m = open(&mut ts, tx, "test");
    ts.put(m, s("1"), s("Hello")).unwrap();
    ts.put(m, s("2"), s("World")).unwrap();
    ts.put(m, s("1"), s("Hallo")).unwrap();
    ts.remove(m, s("2")).unwrap();
    ts.put(m, s("3"), s("!")).unwrap();
    let log_id = ts.set_savepoint(tx).unwrap();
    ts.put(m, s("1"), s("Hi")).unwrap();
    ts.put(m, s("2"), s(".")).unwrap();
    ts.remove(m, s("3")).unwrap();
    ts.rollback_to_savepoint(tx, log_id).unwrap();
    assert_eq!(ts.get(m, &s("1")).unwrap(), Some(s("Hallo")));
    assert_eq!(ts.get(m, &s("2")).unwrap(), None);
    assert_eq!(ts.get(m, &s("3")).unwrap(), Some(s("!")));
    ts.rollback(tx).unwrap();

    let tx = ts.begin().unwrap();
    let m = open(&mut ts, tx, "test");
    assert_eq!(ts.get(m, &s("1")).unwrap(), None);
    assert_eq!(ts.get(m, &s("2")).unwrap(), None);
    assert_eq!(ts.get(m, &s("3")).unwrap(), None);
}

#[test]
fn test_concurrent_transactions_read_committed() {
    let dir = tempfile::tempdir().unwrap();
    let mut ts = new_store(&dir);
    let tx1 = ts.begin().unwrap();
    let m1 = open(&mut ts, tx1, "test");
    ts.put(m1, s("1"), s("Hi")).unwrap();
    ts.put(m1, s("3"), s(".")).unwrap();
    ts.commit(tx1).unwrap();

    let tx1 = ts.begin().unwrap();
    let m1 = open(&mut ts, tx1, "test");
    ts.put(m1, s("1"), s("Hello")).unwrap();
    ts.put(m1, s("2"), s("World")).unwrap();
    ts.remove(m1, s("3")).unwrap();
    ts.commit(tx1).unwrap();

    // start new transaction to read old data
    let tx2 = ts.begin().unwrap();
    let m2 = open(&mut ts, tx2, "test");

    // start transaction tx1, update/delete/add
    let tx1 = ts.begin().unwrap();
    let m1 = open(&mut ts, tx1, "test");
    ts.put(m1, s("1"), s("Hallo")).unwrap();
    ts.remove(m1, s("2")).unwrap();
    ts.put(m1, s("3"), s("!")).unwrap();

    assert_eq!(ts.get(m2, &s("1")).unwrap(), Some(s("Hello")));
    assert_eq!(ts.get(m2, &s("2")).unwrap(), Some(s("World")));
    assert_eq!(ts.get(m2, &s("3")).unwrap(), None);

    ts.commit(tx1).unwrap();

    assert_eq!(ts.get(m2, &s("1")).unwrap(), Some(s("Hallo")));
    assert_eq!(ts.get(m2, &s("2")).unwrap(), None);
    assert_eq!(ts.get(m2, &s("3")).unwrap(), Some(s("!")));

    let tx1 = ts.begin().unwrap();
    let m1 = open(&mut ts, tx1, "test");
    ts.put(m1, s("2"), s("World")).unwrap();

    assert_eq!(ts.get(m2, &s("2")).unwrap(), None);
    assert!(!ts.try_set(m2, s("2"), None).unwrap());
    assert!(!ts.try_set(m2, s("2"), Some(s("Welt"))).unwrap());

    let tx2 = ts.begin().unwrap();
    let m2 = open(&mut ts, tx2, "test");
    assert_eq!(ts.get(m2, &s("2")).unwrap(), None);
    ts.remove(m1, s("2")).unwrap();
    assert_eq!(ts.get(m2, &s("2")).unwrap(), None);
    ts.commit(tx1).unwrap();

    let tx1 = ts.begin().unwrap();
    let m1 = open(&mut ts, tx1, "test");
    assert_eq!(ts.get(m1, &s("2")).unwrap(), None);
    ts.put(m1, s("2"), s("World")).unwrap();
    ts.put(m1, s("2"), s("Welt")).unwrap();
    ts.rollback(tx1).unwrap();

    let tx1 = ts.begin().unwrap();
    let m1 = open(&mut ts, tx1, "test");
    assert_eq!(ts.get(m1, &s("2")).unwrap(), None);
}

#[test]
fn test_single_connection() {
    let dir = tempfile::tempdir().unwrap();
    let mut ts = new_store(&dir);

    // add, rollback
    let tx = ts.begin().unwrap();
    let m = open(&mut ts, tx, "test");
    ts.put(m, s("1"), s("Hello")).unwrap();
    assert_eq!(ts.get(m, &s("1")).unwrap(), Some(s("Hello")));
    ts.put(m, s("2"), s("World")).unwrap();
    assert_eq!(ts.get(m, &s("2")).unwrap(), Some(s("World")));
    ts.rollback(tx).unwrap();
    let tx = ts.begin().unwrap();
    let m = open(&mut ts, tx, "test");
    assert_eq!(ts.get(m, &s("1")).unwrap(), None);
    assert_eq!(ts.get(m, &s("2")).unwrap(), None);

    // add, commit
    let tx = ts.begin().unwrap();
    let m = open(&mut ts, tx, "test");
    ts.put(m, s("1"), s("Hello")).unwrap();
    ts.put(m, s("2"), s("World")).unwrap();
    assert_eq!(ts.get(m, &s("1")).unwrap(), Some(s("Hello")));
    assert_eq!(ts.get(m, &s("2")).unwrap(), Some(s("World")));
    ts.commit(tx).unwrap();
    let tx = ts.begin().unwrap();
    let m = open(&mut ts, tx, "test");
    assert_eq!(ts.get(m, &s("1")).unwrap(), Some(s("Hello")));
    assert_eq!(ts.get(m, &s("2")).unwrap(), Some(s("World")));

    // update+delete+insert, rollback
    let tx = ts.begin().unwrap();
    let m = open(&mut ts, tx, "test");
    ts.put(m, s("1"), s("Hallo")).unwrap();
    ts.remove(m, s("2")).unwrap();
    ts.put(m, s("3"), s("!")).unwrap();
    assert_eq!(ts.get(m, &s("1")).unwrap(), Some(s("Hallo")));
    assert_eq!(ts.get(m, &s("2")).unwrap(), None);
    assert_eq!(ts.get(m, &s("3")).unwrap(), Some(s("!")));
    ts.rollback(tx).unwrap();
    let tx = ts.begin().unwrap();
    let m = open(&mut ts, tx, "test");
    assert_eq!(ts.get(m, &s("1")).unwrap(), Some(s("Hello")));
    assert_eq!(ts.get(m, &s("2")).unwrap(), Some(s("World")));
    assert_eq!(ts.get(m, &s("3")).unwrap(), None);

    // update+delete+insert, commit
    let tx = ts.begin().unwrap();
    let m = open(&mut ts, tx, "test");
    ts.put(m, s("1"), s("Hallo")).unwrap();
    ts.remove(m, s("2")).unwrap();
    ts.put(m, s("3"), s("!")).unwrap();
    assert_eq!(ts.get(m, &s("1")).unwrap(), Some(s("Hallo")));
    assert_eq!(ts.get(m, &s("2")).unwrap(), None);
    assert_eq!(ts.get(m, &s("3")).unwrap(), Some(s("!")));
    ts.commit(tx).unwrap();
    let tx = ts.begin().unwrap();
    let m = open(&mut ts, tx, "test");
    assert_eq!(ts.get(m, &s("1")).unwrap(), Some(s("Hallo")));
    assert_eq!(ts.get(m, &s("2")).unwrap(), None);
    assert_eq!(ts.get(m, &s("3")).unwrap(), Some(s("!")));
}

#[test]
fn test_commit_after_map_removal() {
    let dir = tempfile::tempdir().unwrap();
    let mut ts = new_store(&dir);
    let t = ts.begin().unwrap();
    let map = ts.open_map(t, "test", Some(DataType::Long), Some(DataType::String)).unwrap();
    ts.put(map, Datum::Long(1), Datum::Str("A".into())).unwrap();
    ts.store_mut().remove_map(map.map).unwrap();
    ts.commit(t).unwrap();
    assert!(ts.open_transactions().unwrap().is_empty());
    assert!(ts.store().map_id("test").unwrap().is_none());
    let t = ts.begin().unwrap();
    let map = ts.open_map(t, "test", Some(DataType::Long), Some(DataType::String)).unwrap();
    assert_eq!(ts.size(map).unwrap(), 0);
    ts.put(map, Datum::Long(2), Datum::Str("B".into())).unwrap();
}

/// The open-transaction bookkeeping `testTwoPhaseCommit` checks, without names: a transaction left open in a
/// committed store comes back open after reopening, with its changes invisible, and is rolled back by
/// `endLeftoverTransactions`.
#[test]
fn open_transaction_survives_reopen_and_is_rolled_back() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut ts = new_store(&dir);
        let tx = ts.begin().unwrap();
        assert_eq!(tx.id, 1);
        assert_eq!(ts.status(tx).unwrap(), STATUS_OPEN);
        let m = open(&mut ts, tx, "test");
        ts.put(m, s("1"), s("Hello")).unwrap();
        assert_eq!(ts.open_transactions().unwrap(), [tx]);
        let store = ts.close().unwrap();
        store.close().unwrap();
    }
    {
        let mut ts = new_store(&dir);
        let tx = ts.begin().unwrap();
        assert_eq!(tx.id, 2);
        let m = open(&mut ts, tx, "test");
        assert_eq!(ts.get(m, &s("1")).unwrap(), None);
        let list = ts.open_transactions().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, 1);
        assert_eq!(ts.status(list[0]).unwrap(), STATUS_OPEN);
        ts.rollback(tx).unwrap();
        ts.end_leftover_transactions().unwrap();
        assert!(ts.open_transactions().unwrap().is_empty());
        let tx = ts.begin().unwrap();
        let m = open(&mut ts, tx, "test");
        assert_eq!(ts.get(m, &s("1")).unwrap(), None);
        assert_eq!(ts.size_max(m).unwrap(), 0);
    }
}

fn open_file(path: &std::path::Path) -> TransactionStore {
    let store = MvStore::open(path).unwrap();
    let mut ts = TransactionStore::new(store, DataType::Value, 0).unwrap();
    ts.auto_commit = false;
    ts.init().unwrap();
    ts
}

fn close(ts: TransactionStore) {
    ts.close().unwrap().close().unwrap();
}

/// `testTwoPhaseCommit`: a named transaction and a prepared one survive closing the store.
#[test]
fn test_two_phase_commit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("testTwoPhaseCommit.h3");

    {
        let mut ts = open_file(&path);
        let tx = ts.begin().unwrap();
        assert_eq!(ts.name(tx).unwrap(), None);
        ts.set_name(tx, Some("first transaction")).unwrap();
        assert_eq!(ts.name(tx).unwrap().as_deref(), Some("first transaction"));
        assert_eq!(tx.id, 1);
        assert_eq!(ts.status(tx).unwrap(), STATUS_OPEN);
        let m = open(&mut ts, tx, "test");
        ts.put(m, s("1"), s("Hello")).unwrap();
        let list = ts.open_transactions().unwrap();
        assert_eq!(list.len(), 1);
        let tx_old = list[0];
        assert_eq!(tx.id, tx_old.id);
        assert_eq!(ts.name(tx_old).unwrap().as_deref(), Some("first transaction"));
        ts.store_mut().commit().unwrap();
        close(ts);
    }

    {
        let mut ts = open_file(&path);
        let tx = ts.begin().unwrap();
        assert_eq!(tx.id, 2);
        let m = open(&mut ts, tx, "test");
        assert_eq!(ts.get(m, &s("1")).unwrap(), None);
        ts.put(m, s("2"), s("Hello")).unwrap();
        let list = ts.open_transactions().unwrap();
        assert_eq!(list.len(), 2);
        let tx_old = list[0];
        assert_eq!(tx_old.id, 1);
        assert_eq!(ts.status(tx_old).unwrap(), STATUS_OPEN);
        assert_eq!(ts.name(tx_old).unwrap().as_deref(), Some("first transaction"));
        ts.prepare(tx_old).unwrap();
        assert_eq!(ts.status(tx_old).unwrap(), STATUS_PREPARED);
        let tx_old = list[1];
        ts.commit(tx_old).unwrap();
        ts.store_mut().commit().unwrap();
        close(ts);
    }

    {
        let mut ts = open_file(&path);
        let tx = ts.begin().unwrap();
        let m = open(&mut ts, tx, "test");
        ts.put(m, s("3"), s("Test")).unwrap();
        assert_eq!(tx.id, 2);
        let list = ts.open_transactions().unwrap();
        assert_eq!(list.len(), 2);
        let tx_old = list[1];
        assert_eq!(tx_old.id, 2);
        assert_eq!(ts.status(tx_old).unwrap(), STATUS_OPEN);
        assert_eq!(ts.name(tx_old).unwrap(), None);
        ts.rollback(tx_old).unwrap();
        let tx_old = list[0];
        assert_eq!(tx_old.id, 1);
        assert_eq!(ts.status(tx_old).unwrap(), STATUS_PREPARED);
        assert_eq!(ts.name(tx_old).unwrap().as_deref(), Some("first transaction"));
        ts.commit(tx_old).unwrap();
        assert_eq!(ts.get(m, &s("1")).unwrap(), Some(s("Hello")));
        close(ts);
    }
}

fn obj(x: i32) -> Datum {
    Datum::Object(JavaObject::Integer(x))
}

fn long(x: i64) -> Datum {
    Datum::Long(x)
}

/// `testHCLFKey`: first, last, higher, ceiling, lower and floor entries and keys, in the same and in another
/// transaction.
#[test]
fn test_hclf_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut ts = new_store(&dir);
    let t = ts.begin().unwrap();
    let map = ts.open_map(t, "test", Some(DataType::Long), Some(DataType::Long)).unwrap();
    // firstEntry() & firstKey(), lastEntry() & lastKey()
    assert_eq!(ts.first_entry(map).unwrap(), None);
    assert_eq!(ts.last_entry(map).unwrap(), None);
    for k in [10, 20, 30, 40] {
        ts.put(map, long(k), long(k * 10)).unwrap();
    }
    ts.commit(t).unwrap();
    let t = ts.begin().unwrap();
    let map = ts.open_map(t, "test", Some(DataType::Long), Some(DataType::Long)).unwrap();
    ts.put(map, long(15), long(150)).unwrap();
    // The same transaction
    assert_eq!(ts.higher_entry(map, &long(10)).unwrap(), Some((long(15), long(150))));

    let t = ts.begin().unwrap();
    let map = ts.open_map(t, "test", Some(DataType::Long), Some(DataType::Long)).unwrap();
    // Another transaction: each entry call, and the key it carries (firstKey() etc. are the entry's key)
    let e = |k: i64| Some((long(k), long(k * 10)));
    let key = |r: Option<(Datum, Datum)>| r.map(|(k, _)| k);
    assert_eq!(ts.first_entry(map).unwrap(), e(10));
    assert_eq!(key(ts.first_entry(map).unwrap()), Some(long(10)));
    assert_eq!(ts.last_entry(map).unwrap(), e(40));
    assert_eq!(key(ts.last_entry(map).unwrap()), Some(long(40)));
    for (from, want) in [(10, Some(20)), (15, Some(20)), (40, None), (45, None)] {
        assert_eq!(ts.higher_entry(map, &long(from)).unwrap(), want.and_then(e), "higher {from}");
        assert_eq!(key(ts.higher_entry(map, &long(from)).unwrap()), want.map(long), "higherKey {from}");
    }
    for (from, want) in [(10, Some(10)), (15, Some(20)), (40, Some(40))] {
        assert_eq!(ts.ceiling_entry(map, &long(from)).unwrap(), want.and_then(e), "ceiling {from}");
        assert_eq!(key(ts.ceiling_entry(map, &long(from)).unwrap()), want.map(long), "ceilingKey {from}");
    }
    for (from, want) in [(10, None), (15, Some(10)), (20, Some(10)), (25, Some(20))] {
        assert_eq!(ts.lower_entry(map, &long(from)).unwrap(), want.and_then(e), "lower {from}");
        assert_eq!(key(ts.lower_entry(map, &long(from)).unwrap()), want.map(long), "lowerKey {from}");
    }
    for (from, want) in [(5, None), (10, Some(10)), (15, Some(10)), (35, Some(30))] {
        assert_eq!(ts.floor_entry(map, &long(from)).unwrap(), want.and_then(e), "floor {from}");
        assert_eq!(key(ts.floor_entry(map, &long(from)).unwrap()), want.map(long), "floorKey {from}");
    }
}

// ----------------------------------------------------------------------------------------------------------
// Tests that run threads on one store

/// `org.h2.util.Task`: a thread running `call` until `stop` is set; `get` stops it and returns its result.
struct Task {
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<Result<(), h2database::mvstore::error::MvStoreError>>,
}

impl Task {
    fn execute(
        call: impl FnOnce(&AtomicBool) -> Result<(), h2database::mvstore::error::MvStoreError> + Send + 'static,
    ) -> Task {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        Task { stop, handle: std::thread::spawn(move || call(&flag)) }
    }

    /// `Task.getException()`: waits for the task to end by itself.
    fn get_exception(self) -> Option<h2database::mvstore::error::MvStoreError> {
        self.handle.join().expect("task panicked").err()
    }

    /// `Task.get()`: stops the task, rethrows what it failed with.
    fn get(self) {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().expect("task panicked").unwrap();
    }
}

fn open_shared(timeout: i32, auto_commit: bool) -> SharedTransactionStore {
    let store = MvStore::open_in_memory("tx", StoreConfig::default()).unwrap();
    let mut ts = TransactionStore::new(store, DataType::Object, timeout).unwrap();
    ts.auto_commit = auto_commit;
    ts.init().unwrap();
    SharedTransactionStore::new(ts)
}

#[test]
fn test_concurrent_add_remove() {
    let ts = open_shared(0, false);
    let thread_count = 3;
    let key_count = 2;
    let r = Arc::new(Mutex::new(JavaRandom::new(1)));
    let tasks: Vec<Task> = (0..thread_count)
        .map(|_| {
            let (ts, r) = (ts.clone(), r.clone());
            Task::execute(move |stop| {
                while !stop.load(Ordering::SeqCst) {
                    let tx = ts.begin()?;
                    let map = ts.open_map(tx, "data", Some(DataType::Object), Some(DataType::Object))?;
                    let k = r.lock().unwrap().next_int(key_count);
                    // MVStoreException: ignore and retry
                    let _ = ts.remove(map, obj(k)).and_then(|_| {
                        let v = r.lock().unwrap().next_int_unbounded();
                        ts.put(map, obj(k), obj(v))
                    });
                    ts.commit(tx)?;
                }
                Ok(())
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(1000));
    for t in tasks {
        t.get();
    }
}

#[test]
fn test_concurrent_add() {
    let ts = open_shared(0, false);
    let r = Arc::new(Mutex::new(JavaRandom::new(1)));
    let key = Arc::new(AtomicI32::new(0));
    let fail_count = Arc::new(AtomicI32::new(0));
    let task = {
        let (ts, r, key, fail_count) = (ts.clone(), r.clone(), key.clone(), fail_count.clone());
        Task::execute(move |stop| {
            while !stop.load(Ordering::SeqCst) {
                let k = key.load(Ordering::SeqCst);
                let tx = ts.begin()?;
                let map = ts.open_map(tx, "data", Some(DataType::Object), Some(DataType::Object))?;
                let v = r.lock().unwrap().next_int_unbounded();
                if ts.put(map, obj(k), obj(v)).is_err() {
                    fail_count.fetch_add(1, Ordering::SeqCst);
                    // ignore and retry
                }
                ts.commit(tx)?;
            }
            Ok(())
        })
    };
    let mut count = 100000;
    for i in 0..count {
        key.store(i, Ordering::SeqCst);
        let tx = ts.begin().unwrap();
        let map = ts.open_map(tx, "data", Some(DataType::Object), Some(DataType::Object)).unwrap();
        let v = r.lock().unwrap().next_int_unbounded();
        if ts.put(map, obj(i), obj(v)).is_err() {
            fail_count.fetch_add(1, Ordering::SeqCst);
        }
        ts.commit(tx).unwrap();
        if fail_count.load(Ordering::SeqCst) > 0 && i > 4000 {
            // stop earlier, if possible
            count = i;
            break;
        }
    }
    task.get();
    let failed = fail_count.load(Ordering::SeqCst);
    // we expect at least 10% the operations were successful
    assert!((failed as f64) < count as f64 * 0.9, "{failed} >= {}", count as f64 * 0.9);
    // we expect at least a few failures
    assert!(failed > 0, "{failed}");
}

#[test]
fn test_store_multi_threaded_reads() {
    let ts = open_shared(0, false);
    let t = ts.begin().unwrap();
    let map_a = ts.open_map(t, "a", Some(DataType::Object), Some(DataType::Object)).unwrap();
    ts.put(map_a, obj(1), obj(0)).unwrap();
    ts.commit(t).unwrap();

    let task = {
        let ts = ts.clone();
        Task::execute(move |stop| {
            let mut i = 0;
            while !stop.load(Ordering::SeqCst) {
                let tx = ts.begin()?;
                let map_a = ts.open_map(tx, "a", Some(DataType::Object), Some(DataType::Object))?;
                while !ts.try_set(map_a, obj(1), Some(obj(i)))? {
                    // repeat
                }
                ts.commit(tx)?;

                // map B transaction: the other thread will get a map A uncommitted value, but by the time it tries
                // to walk back to the committed value, the undoLog has changed
                let tx = ts.begin()?;
                let map_b = ts.open_map(tx, "b", Some(DataType::Object), Some(DataType::Object))?;
                // put a new value to the map; this will cause a map B undoLog entry to be created with a null
                // pre-image value
                ts.try_set(map_b, obj(i), Some(obj(-i)))?;
                // this is where the real race condition occurs: some other thread might get the B log entry for
                // this transaction rather than the uncommitted A log entry it is expecting
                ts.commit(tx)?;
                i += 1;
            }
            Ok(())
        })
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for _ in 0..10000 {
            let tx = ts.begin().unwrap();
            let map_a = ts.open_map(tx, "a", Some(DataType::Object), Some(DataType::Object)).unwrap();
            if ts.get(map_a, &obj(1)).unwrap().is_none() {
                panic!("key not found");
            }
            ts.commit(tx).unwrap();
        }
    }));
    task.get();
    result.unwrap();
}

#[test]
fn test_dead_lock() {
    let thread_count = 2;
    for step_count in 1..thread_count {
        dead_lock(thread_count, step_count);
    }
}

fn dead_lock(thread_count: i64, step_count: i64) {
    let ts = open_shared(10000, true);
    let t = ts.begin().unwrap();
    let m = ts.open_map(t, "test", Some(DataType::Long), Some(DataType::Long)).unwrap();
    for i in 0..thread_count {
        ts.put(m, long(i), long(0)).unwrap();
    }
    ts.commit(t).unwrap();

    let latch = Arc::new(Barrier::new(thread_count as usize));
    let tasks: Vec<Task> = (0..thread_count)
        .map(|i| {
            let (ts, latch) = (ts.clone(), latch.clone());
            Task::execute(move |_| {
                let tx = ts.begin()?;
                let run = || -> Result<(), h2database::mvstore::error::MvStoreError> {
                    let map = ts.open_map(tx, "test", Some(DataType::Long), Some(DataType::Long))?;
                    let mut key = i;
                    // computeIfPresent(key, (k, v) -> v + 1)
                    ts.lock(map, long(key), -1)?;
                    let Some(Datum::Long(v)) = ts.get(map, &long(key))? else { panic!("key {key} absent") };
                    ts.put(map, long(key), long(v + 1))?;
                    latch.wait();
                    for _ in 0..step_count {
                        key = (key + 1) % thread_count;
                        ts.lock(map, long(key), -1)?;
                        let Some(Datum::Long(v)) = ts.get(map, &long(key))? else { panic!("key {key} absent") };
                        ts.put(map, long(key), long(v + 1))?;
                    }
                    ts.commit(tx)
                };
                match run() {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        ts.rollback(tx)?;
                        Err(e)
                    }
                }
            })
        })
        .collect();
    let mut failure_count = 0;
    for task in tasks {
        if let Some(e) = task.get_exception() {
            failure_count += 1;
            assert_eq!(e.code, ERROR_TRANSACTIONS_DEADLOCK, "{e:?}");
        }
    }
    assert_eq!(failure_count, step_count, " {step_count}");
    let t = ts.begin().unwrap();
    let m = ts.open_map(t, "test", Some(DataType::Long), Some(DataType::Long)).unwrap();
    let mut count = 0;
    for i in 0..thread_count {
        let Some(Datum::Long(v)) = ts.get(m, &long(i)).unwrap() else { panic!("Key {i}") };
        count += v;
    }
    ts.commit(t).unwrap();
    assert_eq!(count, (step_count + 1) * (thread_count - failure_count), " {step_count}");
}

/// Not an upstream method: a write that meets another transaction's entry waits for it to end within the timeout
/// (`Transaction.waitFor`), and gives up with `ERROR_TRANSACTION_LOCKED` when the timeout passes first.
#[test]
fn shared_store_waits_for_the_blocking_transaction() {
    let ts = open_shared(10000, false);
    let tx1 = ts.begin().unwrap();
    let m1 = ts.open_map(tx1, "data", Some(DataType::Object), Some(DataType::Object)).unwrap();
    ts.put(m1, obj(1), obj(10)).unwrap();
    let waiter = {
        let ts = ts.clone();
        std::thread::spawn(move || {
            let tx2 = ts.begin().unwrap();
            let m2 = ts.open_map(tx2, "data", Some(DataType::Object), Some(DataType::Object)).unwrap();
            let old = ts.put(m2, obj(1), obj(20)).unwrap();
            ts.commit(tx2).unwrap();
            old
        })
    };
    std::thread::sleep(Duration::from_millis(200));
    ts.commit(tx1).unwrap();
    assert_eq!(waiter.join().unwrap(), Some(obj(10)));

    let tx1 = ts.begin().unwrap();
    let m1 = ts.open_map(tx1, "data", Some(DataType::Object), Some(DataType::Object)).unwrap();
    ts.put(m1, obj(1), obj(11)).unwrap();
    let tx2 = ts.begin().unwrap();
    let m2 = ts.open_map(tx2, "data", Some(DataType::Object), Some(DataType::Object)).unwrap();
    let start = std::time::Instant::now();
    let err = ts.lock(m2, obj(1), 300).unwrap_err();
    assert_eq!(err.code, ERROR_TRANSACTION_LOCKED);
    assert!(start.elapsed() >= Duration::from_millis(300));
    assert_eq!(ts.lock(m2, obj(1), -2).unwrap(), None);
    ts.rollback(tx2).unwrap();
    ts.rollback(tx1).unwrap();
}

/// h2-rs only (no upstream method): a store driven by one thread fails a write on another transaction's entry at
/// once and keeps what `Transaction.waitFor` would wait for, so a caller serving several sessions on that thread
/// (the TCP server) can park the statement, see the wait end, and detect a deadlock among parked waiters.
#[test]
fn lock_conflict_wait_and_deadlock_on_a_single_threaded_store() {
    use h2database::mvstore::error::ERROR_TRANSACTIONS_DEADLOCK;
    let dir = tempfile::tempdir().unwrap();
    let mut ts = new_store(&dir);
    let tx1 = ts.begin().unwrap();
    let m1 = open(&mut ts, tx1, "data");
    ts.put(m1, int(1), int(10)).unwrap();
    ts.put(m1, int(2), int(20)).unwrap();
    let tx2 = ts.begin().unwrap();
    let m2 = open(&mut ts, tx2, "data");
    ts.put(m2, int(3), int(30)).unwrap();
    assert!(ts.take_conflict().is_none());

    // tx2 meets tx1's entry: the conflict names both, the map and the key
    assert_eq!(ts.put(m2, int(1), int(11)).unwrap_err().code, ERROR_TRANSACTION_LOCKED);
    let c = ts.take_conflict().expect("conflict");
    assert!(ts.take_conflict().is_none(), "taking clears it");
    assert_eq!((c.waiter, c.blocker, c.map_name.as_str(), &c.key), (tx2, tx1, "data", &int(1)));
    ts.begin_wait(&c).unwrap();
    assert!(!ts.wait_over(&c).unwrap());

    // tx1 now meets tx2's entry: a cycle; tx2 is the younger, so tx2 is the victim and learns it while it waits
    assert_eq!(ts.put(m1, int(3), int(31)).unwrap_err().code, ERROR_TRANSACTION_LOCKED);
    let c1 = ts.take_conflict().unwrap();
    assert_eq!((c1.waiter, c1.blocker), (tx1, tx2));
    ts.begin_wait(&c1).unwrap();
    assert_eq!(ts.wait_over(&c).unwrap_err().code, ERROR_TRANSACTIONS_DEADLOCK);
    ts.end_wait(tx2);
    ts.rollback(tx2).unwrap();
    assert!(ts.wait_over(&c1).unwrap(), "the victim's rollback ends tx1's wait");
    ts.end_wait(tx1);
    ts.put(m1, int(3), int(31)).unwrap();

    // a rollback to a savepoint of the blocker ends a wait too (H2's hasRollback)
    let tx3 = ts.begin().unwrap();
    let m3 = open(&mut ts, tx3, "data");
    assert!(ts.put(m3, int(2), int(22)).is_err());
    let c3 = ts.take_conflict().unwrap();
    ts.begin_wait(&c3).unwrap();
    let sp = ts.set_savepoint(tx1).unwrap();
    ts.put(m1, int(4), int(40)).unwrap();
    assert!(!ts.wait_over(&c3).unwrap());
    ts.rollback_to_savepoint(tx1, sp).unwrap();
    assert!(ts.wait_over(&c3).unwrap());
    ts.end_wait(tx3);
    ts.commit(tx1).unwrap();
    assert_eq!(ts.put(m3, int(2), int(22)).unwrap(), Some(int(20)));

    // a write that does not wait (lock timeout 0, NOWAIT) records nothing
    let tx4 = ts.begin().unwrap();
    let m4 = open(&mut ts, tx4, "data");
    assert!(ts.lock(m4, int(2), 0).is_err());
    assert!(ts.take_conflict().is_none());
}
