//! Port of `org.h2.test.poweroff.TestReorderWrites.testMVStore` (H2 2.3.230): the MVStore recovers from a power
//! failure although the file system re-ordered the writes, and (second run) wrote only part of some of them. The
//! file layer is `FilePathReorderWrites` (`tests/common/fault_fs.rs`, over `MvStore::open_on_file`, cargo feature
//! `fault-injection`); the inputs (100 rounds, `Random(i)` choosing the stop, the keys and the lengths, the
//! operations) are upstream's. `testFileSystem` tests `FilePathReorderWrites` itself, a Java class of the test
//! tree: out of scope (docs/upstream-tests.md section 4.8).
//!
//! The Java `Map<Integer, byte[]>` opens with `ObjectDataType`; as in `test_mvstore.rs`, `Integer` keys are
//! `LongDataType` keys and `byte[]` values `ByteArrayDataType`.

mod common;
#[path = "common/fault_fs.rs"]
mod fault_fs;

use common::JavaRandom;
use fault_fs::{Faults, MemFs, ReorderFile};
use h2database::mvstore::{DataType, Datum, MvStore, Result, StoreConfig};

const FILE: &str = "test.mv";

fn open(fs: &MemFs, faults: &Faults) -> Result<MvStore> {
    let file = ReorderFile::open(fs, faults, FILE);
    let size = fs.len(&format!("{FILE}.copy")) as i64;
    // new MVStore.Builder().fileName(fileName).autoCommitDisabled().open()
    MvStore::open_on_file(
        "reorder:memFS:test.mv",
        file,
        size,
        StoreConfig { auto_commit_delay: 0, ..Default::default() },
    )
}

fn l(v: i64) -> Datum {
    Datum::Long(v)
}

/// The operations between `setPowerOffCountdown(stop, i)` and the failure: `Err` is the expected `MVStoreException`.
fn run_until_failure(store: &mut MvStore, r: &mut JavaRandom) -> Result<()> {
    let map = store.open_map("data", DataType::Long, DataType::ByteArray)?;
    for j in 1..100 {
        let new_map = store.open_map(&format!("d{j}"), DataType::Long, DataType::Long)?;
        store.put(new_map, l(j), l(j * 10))?;
        let key = r.next_int(10) as i64;
        let len = 10 * r.next_int(1000) as usize;
        if r.next_boolean() {
            store.remove(map, &l(key))?;
        } else {
            store.put(map, l(key), Datum::Bytes(vec![0; len]))?;
        }
        store.commit()?;
        match r.next_int(10) {
            0 => {
                store.compact(100, 10 * 1024)?;
            }
            _ => store.compact_move_chunks(100, 1000)?,
        }
    }
    Ok(())
}

fn test_mv_store(partial_write: bool) {
    let fs = MemFs::new();
    let faults = Faults::new();
    faults.set_partial_writes(partial_write);
    for i in 0..100i64 {
        // this test is not interested in power off failures during initial creation
        faults.set_count(0, 0);
        ReorderFile::delete(&fs, FILE);
        let mut store = open(&fs, &faults).unwrap();
        let map = store.open_map("data", DataType::Long, DataType::ByteArray).unwrap();
        store.put(map, l(-1), Datum::Bytes(vec![0; 1])).unwrap();
        store.commit().unwrap();
        store.sync_file().unwrap();
        let mut r = JavaRandom::new(i);
        let stop = 4 + r.next_int(20);
        faults.set_count(stop, i);
        // write has to fail at some point
        let failure = run_until_failure(&mut store, &mut r);
        assert!(failure.is_err(), "i={i}: the writes did not fail");
        if store.close().is_err() {
            // closeImmediately: the store was consumed by close()
        }
        faults.set_count(100, 0);
        let mut store = open(&fs, &faults).unwrap();
        let map = store.open_map("data", DataType::Long, DataType::ByteArray).unwrap();
        match store.get(map, &l(-1)).unwrap() {
            Some(Datum::Bytes(b)) => assert_eq!(1, b.len(), "i={i}"),
            other => panic!("key not found, size={} i={i} ({other:?})", store.size_of(map).unwrap()),
        }
        for j in 0..100 {
            let new_map = store.open_map(&format!("d{j}"), DataType::Long, DataType::Long).unwrap();
            store.get(new_map, &l(j)).unwrap();
        }
        store.close().unwrap();
    }
    ReorderFile::delete(&fs, FILE);
}

#[test]
fn test_mv_store_without_partial_writes() {
    test_mv_store(false);
}

#[test]
fn test_mv_store_with_partial_writes() {
    test_mv_store(true);
}
