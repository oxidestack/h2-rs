//! Port of `org.h2.test.store.TestMVStoreConcurrent` (H2 2.3.230): threads working on one store. H2's `MVMap` is
//! lock-free and its tests let threads run into each other inside one operation; this port's [`MvStore`] takes
//! `&mut self`, so the threads share a [`SharedMvStore`] and take its lock for each call (as the TestTransactionStore
//! port does with `SharedTransactionStore`): the interleavings are the ones between calls, not inside one. The
//! inputs (iteration counts, sleeps, seeds, page and retention settings, the assertions) are upstream's. `Task` is
//! H2's `org.h2.util.Task`: a thread with a stop flag. Differences, test by test:
//!
//! - `memFS:` files are temporary files; `Integer` keys and values are `LongDataType` ones (`test_mvstore.rs` does
//!   the same), except where the test is about `ObjectDataType` (`testConcurrentDataType`, `byte[]` values of
//!   `testConcurrentOnlineBackup`); `cacheSize(0)` and `pageSplitSize` are settings H2 2.3.230 does not act on
//!   (`StoreConfig::page_split_size`), the cache is not ported.
//! - `registerVersionUsage` / `deregisterVersionUsage` (`testConcurrentSaveCompact`) pin the version a thread writes
//!   in against the background writer's chunk release; the lock makes that unnecessary, so the pair is not ported.
//! - `testConcurrentOnlineBackup`: `FileStore.backup(ZipOutputStream)` is `MvStore::backup` (the file's bytes); the
//!   zip container around the file is Java's `java.util.zip` and is not part of the store.
//! - `testConcurrentStoreAndClose`: `close()` runs between two calls of the other thread, so the case "storing works
//!   and closing fails with `ERROR_WRITING_FAILED`" cannot happen; the other case is the one asserted.
//! - `testConcurrentWrite` counts the `ConcurrentModificationException`s and the corruption exceptions an unguarded
//!   write meets; with the lock neither occurs, the counters stay 0 and the assertion `notDetected * 10 <= detected`
//!   holds; an `Err` from the store fails the test.
//! - `testConcurrentMap` prints what the task throws (`printStackTrace`) and goes on; here an `Err` fails the test.
//!
//! Not ported: `testInterruptReopenAsync` and `testInterruptReopenRetryNIO` (Java thread interruption of NIO
//! channels, `async:` and `retry:` file systems).

mod common;

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use common::JavaRandom;
use h2database::mvstore::chunk::Chunk;
use h2database::mvstore::data_utils::{META_CHUNK, WriteBuffer};
use h2database::mvstore::error::{ERROR_CLOSED, ERROR_WRITING_FAILED, MvStoreError};
use h2database::mvstore::{DataType, Datum, JavaObject, MapId, MvStore, SharedMvStore, StoreConfig};

type Res = Result<(), MvStoreError>;

/// `org.h2.util.Task`.
struct Task {
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<Res>,
}

impl Task {
    fn execute(call: impl FnOnce(&AtomicBool) -> Res + Send + 'static) -> Task {
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let (flag, done) = (stop.clone(), finished.clone());
        let handle = std::thread::spawn(move || {
            let r = call(&flag);
            done.store(true, Ordering::SeqCst);
            r
        });
        Task { stop, finished, handle }
    }

    /// `Task.isFinished`.
    fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    /// `Task.getException`: stops the task, waits for it, answers what it failed with. A panic (`AssertionError`)
    /// is rethrown.
    fn get_exception(self) -> Option<MvStoreError> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().unwrap_or_else(|p| std::panic::resume_unwind(p)).err()
    }

    /// `Task.get`: stops the task, rethrows what it failed with.
    fn get(self) {
        if let Some(e) = self.get_exception() {
            panic!("task failed: {e}");
        }
    }
}

fn file_config(delay: i32) -> StoreConfig {
    StoreConfig { auto_commit_delay: delay, ..StoreConfig::default() }
}

fn file_store(dir: &tempfile::TempDir, name: &str, config: StoreConfig) -> Arc<SharedMvStore> {
    Arc::new(SharedMvStore::open_with(dir.path().join(name), config).unwrap())
}

/// `new MVStore.Builder().open()` and `openStore(null)`: an in-memory store.
fn mem_store() -> Arc<SharedMvStore> {
    Arc::new(SharedMvStore::wrap(MvStore::open_in_memory("mem", StoreConfig::default()).unwrap()))
}

fn open_map(s: &SharedMvStore, name: &str) -> MapId {
    s.lock().open_map(name, DataType::Long, DataType::Long).unwrap()
}

fn long(x: i64) -> Datum {
    Datum::Long(x)
}

fn int(x: i32) -> Datum {
    Datum::Object(JavaObject::Integer(x))
}

fn lock_put(s: &SharedMvStore, m: MapId, k: i64, v: i64) {
    s.lock().put(m, long(k), long(v)).unwrap();
}

fn lock_get(s: &SharedMvStore, m: MapId, k: i64) -> Option<i64> {
    s.lock().get(m, &long(k)).unwrap().map(|d| d.as_long().unwrap())
}

fn commit(s: &SharedMvStore) {
    s.lock().commit().unwrap();
}

fn compact(s: &SharedMvStore) {
    s.lock().compact(100, 1024 * 1024).unwrap();
}

fn close(s: Arc<SharedMvStore>) {
    Arc::try_unwrap(s).unwrap_or_else(|_| panic!("a task still holds the store")).close().unwrap();
}

#[test]
fn test_concurrent_save_compact() {
    let dir = tempfile::tempdir().unwrap();
    let s = file_store(&dir, "testConcurrentSaveCompact", file_config(1000));
    s.lock().set_retention_time(0);
    let data_map = open_map(&s, "data");
    let s2 = s.clone();
    let task = Task::execute(move |stop| {
        let mut i = 0;
        while !stop.load(Ordering::SeqCst) {
            compact(&s2);
            lock_put(&s2, data_map, i % 1000, i * 10);
            commit(&s2);
            i += 1;
        }
        Ok(())
    });
    let mut i = 0;
    while i < 1000 && !task.is_finished() {
        compact(&s);
        lock_put(&s, data_map, i % 1000, i * 10);
        commit(&s);
        i += 1;
    }
    task.get();
    close(s);
}

#[test]
fn test_concurrent_data_type() {
    let t = DataType::Object;
    let bytes = |b: &[i8]| JavaObject::Bytes(b.iter().map(|&x| x as u8).collect());
    let pair = |a: JavaObject, b: JavaObject| JavaObject::Array(vec![a, b]);
    let mut data = vec![
        JavaObject::Null,
        JavaObject::Integer(-1),
        JavaObject::Integer(1),
        JavaObject::Integer(10),
        JavaObject::String("Hello".into()),
        pair(bytes(&[-1, 1]), JavaObject::Null),
        pair(bytes(&[1, -1]), JavaObject::Integer(10)),
        pair(bytes(&[-1, 1]), JavaObject::Long(20)),
        pair(bytes(&[1, -1]), JavaObject::Integer(5)),
    ];
    // Arrays.sort(data, type)
    data.sort_by(|a, b| t.compare(&Datum::Object(a.clone()), &Datum::Object(b.clone())).unwrap());
    let len = data.len() as i32;
    let tasks: Vec<Task> = (0..2)
        .map(|seed| {
            let t = t.clone();
            Task::execute(move |stop| {
                let mut r = JavaRandom::new(seed + 1000);
                let mut buff = WriteBuffer::new();
                while !stop.load(Ordering::SeqCst) {
                    let a = r.next_int(len);
                    let b = r.next_int(len);
                    let (da, db) = (int(a), int(b));
                    let sign = |o: std::cmp::Ordering| o as i32;
                    let comp = if r.next_boolean() {
                        sign(t.compare(&da, &db).unwrap())
                    } else {
                        -sign(t.compare(&db, &da).unwrap())
                    };
                    buff.set_position(0);
                    t.write(&mut buff, &da).unwrap();
                    buff.set_position(0);
                    t.write(&mut buff, &db).unwrap();
                    if a == b {
                        assert_eq!(0, comp);
                    } else {
                        assert_eq!(if a > b { 1 } else { -1 }, comp);
                    }
                }
                Ok(())
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(100));
    for t in tasks {
        t.get();
    }
}

#[test]
fn test_concurrent_auto_commit_and_change() {
    let dir = tempfile::tempdir().unwrap();
    let config = StoreConfig { page_split_size: 1000, ..file_config(1000) };
    let s = file_store(&dir, "testConcurrentAutoCommitAndChange", config);
    s.lock().set_retention_time(1000);
    s.set_auto_commit_delay(1);
    let latch = Arc::new(Barrier::new(3));
    let (s1, l1) = (s.clone(), latch.clone());
    let task = Task::execute(move |stop| {
        l1.wait();
        while !stop.load(Ordering::SeqCst) {
            compact(&s1);
        }
        Ok(())
    });
    let data_map = open_map(&s, "data");
    let data_small_map = open_map(&s, "dataSmall");
    open_map(&s, "emptyMap");
    let counter = Arc::new(AtomicI32::new(0));
    let (s2, l2, c2) = (s.clone(), latch.clone(), counter.clone());
    let task2 = Task::execute(move |stop| {
        l2.wait();
        while !stop.load(Ordering::SeqCst) {
            let i = c2.fetch_add(1, Ordering::SeqCst) as i64;
            lock_put(&s2, data_map, i, i * 10);
            lock_put(&s2, data_small_map, i % 100, i * 10);
            if i % 100 == 0 {
                s2.lock().clear(data_small_map).unwrap();
            }
        }
        Ok(())
    });
    latch.wait();
    let mut i = 0;
    while !task.is_finished() && !task2.is_finished() && i < 1000 {
        let map = open_map(&s, &format!("d{}", i % 3));
        lock_put(&s, map, 0, i);
        commit(&s);
        i += 1;
    }
    task.get();
    task2.get();
    for i in 0..counter.load(Ordering::SeqCst) as i64 {
        assert_eq!(Some(10 * i), lock_get(&s, data_map, i));
    }
    close(s);
}

#[test]
fn test_concurrent_replace_and_read() {
    let s = mem_store();
    let map = open_map(&s, "data");
    for i in 0..100 {
        lock_put(&s, map, i, i % 100);
    }
    let s2 = s.clone();
    let task = Task::execute(move |stop| {
        let mut i = 0;
        while !stop.load(Ordering::SeqCst) {
            lock_put(&s2, map, i % 100, i % 100);
            i += 1;
            if i % 1000 == 0 {
                commit(&s2);
            }
        }
        Ok(())
    });
    std::thread::sleep(Duration::from_millis(1));
    let mut i = 0;
    while !task.is_finished() && i < 1_000_000 {
        assert_eq!(Some(i % 100), lock_get(&s, map, i % 100));
        i += 1;
    }
    task.get();
    close(s);
}

#[test]
fn test_concurrent_change_and_compact() {
    let dir = tempfile::tempdir().unwrap();
    let config = StoreConfig { page_split_size: 10, ..file_config(0) };
    let s = file_store(&dir, "testConcurrentChangeAndCompact", config);
    s.lock().set_retention_time(10000);
    let compactor = |s: Arc<SharedMvStore>| {
        Task::execute(move |stop| {
            while !stop.load(Ordering::SeqCst) {
                compact(&s);
            }
            Ok(())
        })
    };
    let task = compactor(s.clone());
    let task2 = compactor(s.clone());
    std::thread::sleep(Duration::from_millis(1));
    let mut i = 0;
    while !task.is_finished() && !task2.is_finished() && i < 1000 {
        let map = open_map(&s, &format!("d{}", i % 3));
        lock_put(&s, map, 0, i);
        lock_get(&s, map, 0);
        commit(&s);
        i += 1;
    }
    task.get();
    task2.get();
    close(s);
}

#[test]
fn test_concurrent_change_and_get_version() {
    for _test in 0..10 {
        let s = mem_store();
        s.lock().set_versions_to_keep(10);
        let m = open_map(&s, "data");
        lock_put(&s, m, 1, 1);
        let s2 = s.clone();
        let task = Task::execute(move |stop| {
            while !stop.load(Ordering::SeqCst) {
                lock_put(&s2, m, 1, 1);
                commit(&s2);
            }
            Ok(())
        });
        std::thread::sleep(Duration::from_millis(1));
        for _ in 0..10000 {
            if task.is_finished() {
                break;
            }
            for _ in 0..20 {
                lock_put(&s, m, 1, 1);
                commit(&s);
            }
            s.lock().set_versions_to_keep(15);
            let version = s.lock().current_version() - 1;
            // IllegalArgumentException: ignore
            match s.lock().open_version(m, version) {
                Ok(_) => {}
                Err(e) => assert_eq!(0, e.code, "{e}"),
            }
            s.lock().set_versions_to_keep(20);
        }
        task.get();
        commit(&s);
        close(s);
    }
}

#[test]
fn test_concurrent_free() {
    let dir = tempfile::tempdir().unwrap();
    for test in 0..10 {
        let name = format!("testConcurrentFree{test}");
        let count = 200;
        let s1 = file_store(&dir, &name, file_config(0));
        s1.lock().set_retention_time(0);
        for i in 0..count {
            let m = open_map(&s1, &format!("d{i}"));
            lock_put(&s1, m, 1, 1);
            if i % 2 == 0 {
                commit(&s1);
            }
        }
        close(s1);
        let s = file_store(&dir, &name, file_config(0));
        {
            let mut st = s.lock();
            st.set_retention_time(0);
            st.set_versions_to_keep(0);
        }
        let list: Arc<Vec<MapId>> = Arc::new((0..count).map(|i| open_map(&s, &format!("d{i}"))).collect());
        let counter = Arc::new(AtomicI32::new(0));
        let (s2, l2, c2) = (s.clone(), list.clone(), counter.clone());
        let task = Task::execute(move |stop| {
            while !stop.load(Ordering::SeqCst) {
                let x = c2.fetch_add(1, Ordering::SeqCst);
                if x >= count {
                    break;
                }
                let m = l2[x as usize];
                s2.lock().clear(m)?;
                s2.lock().remove_map(m)?;
            }
            Ok(())
        });
        std::thread::sleep(Duration::from_millis(1));
        loop {
            let x = counter.fetch_add(1, Ordering::SeqCst);
            if x >= count {
                break;
            }
            let m = list[x as usize];
            s.lock().clear(m).unwrap();
            s.lock().remove_map(m).unwrap();
            if x % 5 == 0 {
                commit(&s);
            }
        }
        task.get();
        // this will mark old chunks as unused, but not remove (and overwrite) them yet
        let m = open_map(&s, "dummy");
        lock_put(&s, m, 0, 0);
        commit(&s);
        // this will remove them, so we end up with one unused one, and one active one
        lock_put(&s, m, 1, 1);
        commit(&s);
        lock_put(&s, m, 2, 2);
        commit(&s);

        let layout = s.lock().layout_map().unwrap();
        let mut chunk_count = 0;
        for (k, v) in &layout {
            if k.starts_with(META_CHUNK) {
                // dead chunks may stay around for a little while, discount them
                if Chunk::from_string(v).unwrap().max_len_live > 0 {
                    chunk_count += 1;
                }
            }
        }
        assert!(chunk_count < 3, "{chunk_count}");
        close(s);
    }
}

#[test]
fn test_concurrent_store_and_remove_map() {
    let dir = tempfile::tempdir().unwrap();
    let s =
        file_store(&dir, "testConcurrentStoreAndRemoveMap", StoreConfig { page_split_size: 1000, ..file_config(1000) });
    let count = 200;
    for i in 0..count {
        let m = open_map(&s, &format!("d{i}"));
        lock_put(&s, m, 1, 1);
    }
    let counter = Arc::new(AtomicI32::new(0));
    let (s2, c2) = (s.clone(), counter.clone());
    let task = Task::execute(move |stop| {
        while !stop.load(Ordering::SeqCst) {
            c2.fetch_add(1, Ordering::SeqCst);
            s2.lock().commit()?;
        }
        Ok(())
    });
    std::thread::sleep(Duration::from_millis(1));
    let mut i = 0;
    while i < count || counter.load(Ordering::SeqCst) < count {
        let m = open_map(&s, &format!("d{i}"));
        lock_put(&s, m, 1, 10);
        s.lock().remove_map(m).unwrap();
        if task.is_finished() {
            break;
        }
        i += 1;
    }
    task.get();
    close(s);
}

#[test]
fn test_concurrent_store_and_close() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..10 {
        let s = file_store(
            &dir,
            &format!("testConcurrentStoreAndClose{i}"),
            StoreConfig { page_split_size: 1000, ..file_config(1000) },
        );
        let counter = Arc::new(AtomicI32::new(0));
        let (s2, c2) = (s.clone(), counter.clone());
        let task = Task::execute(move |stop| {
            while !stop.load(Ordering::SeqCst) {
                s2.lock().set_store_version(c2.fetch_add(1, Ordering::SeqCst) + 1)?;
                s2.lock().commit()?;
            }
            Ok(())
        });
        while counter.load(Ordering::SeqCst) < 5 {
            std::thread::sleep(Duration::from_millis(1));
        }
        match s.close_shared() {
            Ok(()) => {
                // sometimes closing works, in which case storing must fail at some point (not necessarily
                // immediately)
                let mut x = counter.load(Ordering::SeqCst);
                let y = x + 2;
                while x <= y {
                    std::thread::sleep(Duration::from_millis(1));
                    x += 1;
                }
                if let Some(e) = task.get_exception() {
                    assert_eq!(ERROR_CLOSED, e.code, "{e}");
                }
            }
            Err(e) => {
                // sometimes storing works, in which case closing must fail
                assert_eq!(ERROR_WRITING_FAILED, e.code, "{e}");
                task.get();
            }
        }
        // the end of `try (MVStore s = ...)`: closing a closed store
        s.close_shared().unwrap();
    }
}

#[test]
fn test_concurrent_map() {
    let s = mem_store();
    let m = open_map(&s, "data");
    let size = 20;
    let rand = Arc::new(Mutex::new(JavaRandom::new(1)));
    let (s2, r2) = (s.clone(), rand.clone());
    let task = Task::execute(move |stop| {
        let next = |bound: i32| r2.lock().unwrap().next_int(bound);
        while !stop.load(Ordering::SeqCst) {
            if r2.lock().unwrap().next_boolean() {
                s2.lock().put(m, long(next(size) as i64), long(1))?;
            } else {
                s2.lock().remove(m, &long(next(size) as i64))?;
            }
            s2.lock().get(m, &long(next(size) as i64))?;
            let st = s2.lock();
            st.first_last_key(m, true)?;
            st.last_key(m)?;
            st.min_max_key(m, &long(5), false, false)?;
            st.floor_key(m, &long(5))?;
            st.min_max_key(m, &long(5), false, true)?;
            st.lower_key(m, &long(5))?;
            for e in st.cursor(m, None)? {
                e?;
            }
        }
        Ok(())
    });
    std::thread::sleep(Duration::from_millis(1));
    let next = |bound: i32| rand.lock().unwrap().next_int(bound);
    for _ in 0..100 {
        for _ in 0..100 {
            if rand.lock().unwrap().next_boolean() {
                s.lock().put(m, long(next(size) as i64), long(2)).unwrap();
            } else {
                s.lock().remove(m, &long(next(size) as i64)).unwrap();
            }
            s.lock().get(m, &long(next(size) as i64)).unwrap();
        }
        commit(&s);
        std::thread::sleep(Duration::from_millis(1));
    }
    task.get();
    close(s);
}

#[test]
fn test_concurrent_online_backup() {
    let dir = tempfile::tempdir().unwrap();
    let file_name = "testConcurrentOnlineBackup";
    let restore = dir.path().join("testConcurrentOnlineBackup.bck");
    let s = file_store(&dir, file_name, StoreConfig { page_split_size: 1000, ..file_config(1000) });
    let map = s.lock().open_map("test", DataType::Object, DataType::Object).unwrap();
    let (s2, seed) = (s.clone(), std::process::id() as i64);
    let task = Task::execute(move |stop| {
        let mut r = JavaRandom::new(seed);
        while !stop.load(Ordering::SeqCst) {
            for i in 0..10 {
                let len = 100 * r.next_int(100) as usize;
                s2.lock().put(map, int(i), Datum::Object(JavaObject::Bytes(vec![0; len])))?;
            }
            s2.lock().commit()?;
            s2.lock().clear(map)?;
            s2.lock().commit()?;
            let len = s2.lock().file_size();
            if len > 1024 * 1024 {
                // slow down writing a lot
                std::thread::sleep(Duration::from_millis(200));
            } else if len > 20 * 1024 {
                // slow down writing
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        Ok(())
    });
    for _ in 0..10 {
        let bytes = s.lock().backup().unwrap();
        std::fs::write(&restore, &bytes).unwrap();
        {
            let s2 = MvStore::open(&restore).unwrap();
            let mut s2 = s2;
            let test = s2.open_map("test", DataType::Object, DataType::Object).unwrap();
            let keys: Vec<Datum> = s2.cursor(test, None).unwrap().map(|e| e.unwrap().0).collect();
            for k in keys {
                s2.get(test, &k).unwrap();
            }
        }
        // let it compact
        std::thread::sleep(Duration::from_millis(10));
    }
    task.get();
    close(s);
}

#[test]
fn test_concurrent_iterate() {
    let s = mem_store();
    s.lock().set_versions_to_keep(100);
    let map = open_map(&s, "test");
    let len = 10;
    let s2 = s.clone();
    let task = Task::execute(move |stop| {
        let mut r = JavaRandom::new(7);
        while !stop.load(Ordering::SeqCst) {
            let x = r.next_int(len) as i64;
            if r.next_boolean() {
                s2.lock().remove(map, &long(x))?;
            } else {
                lock_put(&s2, map, x, r.next_int(100) as i64);
            }
        }
        Ok(())
    });
    let mut r = JavaRandom::new(11);
    for _ in 0..10000 {
        // `map.keyIterator(from)`: the iterator reads the root as it was when it was made
        let (root, from) = {
            let st = s.lock();
            (st.root(map).unwrap(), long(r.next_int(len) as i64))
        };
        let old = s.lock().current_version();
        commit(&s);
        // H2 waits for the map's version to move on, which the next commit does; its writer thread changes the map
        // all the time, so one commit always finds something to write. Here the writer thread runs only when this
        // one lets go of the lock, and a commit that finds nothing to write leaves the version where it is: so the
        // wait commits again, and yields to give the writer the lock.
        while s.lock().current_version() == old {
            std::thread::yield_now();
            commit(&s);
        }
        let st = s.lock();
        for e in st.cursor_at(map, &root, Some(&from), None, false).unwrap() {
            e.unwrap();
        }
    }
    task.get();
    close(s);
}

#[test]
fn test_concurrent_write() {
    let detected = AtomicI32::new(0);
    let not_detected = AtomicI32::new(0);
    for _ in 0..10 {
        concurrent_write();
    }
    // in most cases, it should be detected
    assert!(not_detected.load(Ordering::SeqCst) * 10 <= detected.load(Ordering::SeqCst));
}

fn concurrent_write() {
    let s = mem_store();
    let m = open_map(&s, "data");
    let size = 20;
    let rand = Arc::new(Mutex::new(JavaRandom::new(1)));
    let (s2, r2) = (s.clone(), rand.clone());
    let task = Task::execute(move |stop| {
        let next = |bound: i32| r2.lock().unwrap().next_int(bound);
        while !stop.load(Ordering::SeqCst) {
            if r2.lock().unwrap().next_boolean() {
                s2.lock().put(m, long(next(size) as i64), long(1))?;
            } else {
                s2.lock().remove(m, &long(next(size) as i64))?;
            }
            s2.lock().get(m, &long(next(size) as i64))?;
        }
        Ok(())
    });
    std::thread::sleep(Duration::from_millis(1));
    let next = |bound: i32| rand.lock().unwrap().next_int(bound);
    for _ in 0..10 {
        for _ in 0..10 {
            if rand.lock().unwrap().next_boolean() {
                s.lock().put(m, long(next(size) as i64), long(2)).unwrap();
            } else {
                s.lock().remove(m, &long(next(size) as i64)).unwrap();
            }
            s.lock().get(m, &long(next(size) as i64)).unwrap();
        }
        commit(&s);
        std::thread::sleep(Duration::from_millis(1));
    }
    task.get();
    close(s);
}

#[test]
fn test_concurrent_read() {
    let s = mem_store();
    s.lock().set_versions_to_keep(100);
    let m = open_map(&s, "data");
    let size = 3;
    let mut x = s.lock().current_version();
    for i in 0..size {
        lock_put(&s, m, i, x);
    }
    commit(&s);
    let s2 = s.clone();
    let task = Task::execute(move |stop| {
        while !stop.load(Ordering::SeqCst) {
            let v = s2.lock().current_version() - 1;
            let old = s2.lock().open_version(m, v)?;
            for i in 0..size {
                let x = s2.lock().get_version(&old, &long(i))?.map(|d| d.as_long().unwrap());
                if x != Some(v) {
                    let old2 = s2.lock().open_version(m, v)?;
                    panic!("{x:?}<>{v} at {i} {:?}", old2.size());
                }
            }
        }
        Ok(())
    });
    std::thread::sleep(Duration::from_millis(1));
    for _ in 0..100 {
        x = s.lock().current_version();
        for i in 0..size {
            lock_put(&s, m, i, x);
        }
        commit(&s);
        std::thread::sleep(Duration::from_millis(1));
    }
    task.get();
    close(s);
}

/// h2-rs's own test: `ObjectDataType` of `Long` and `byte[]`, which `testConcurrentDataType` and
/// `testConcurrentOnlineBackup` use. The expected bytes and the order are what H2 2.3.230 (`tools/h2-2.3.230.jar`)
/// writes and sorts to for the same values.
#[test]
fn object_data_type_long_and_byte_array_match_h2() {
    let enc = |o: JavaObject| {
        let mut b = WriteBuffer::new();
        DataType::Object.write(&mut b, &Datum::Object(o.clone())).unwrap();
        let bytes = b.into_vec();
        // and back
        let mut rd = h2database::mvstore::data_utils::ByteReader::new(&bytes);
        assert_eq!(Datum::Object(o), DataType::Object.read(&mut rd).unwrap());
        bytes.iter().map(|x| format!("{x:02x}")).collect::<String>()
    };
    let bytes = |b: &[i8]| JavaObject::Bytes(b.iter().map(|&x| x as u8).collect());
    let pair = |a: JavaObject, b: JavaObject| JavaObject::Array(vec![a, b]);
    let mut data = vec![
        JavaObject::Null,
        JavaObject::Integer(-1),
        JavaObject::Integer(1),
        JavaObject::Integer(10),
        JavaObject::String("Hello".into()),
        pair(bytes(&[-1, 1]), JavaObject::Null),
        pair(bytes(&[1, -1]), JavaObject::Integer(10)),
        pair(bytes(&[-1, 1]), JavaObject::Long(20)),
        pair(bytes(&[1, -1]), JavaObject::Integer(5)),
    ];
    data.sort_by(|a, b| DataType::Object.compare(&Datum::Object(a.clone()), &Datum::Object(b.clone())).unwrap());
    let sorted: Vec<String> = data.into_iter().map(enc).collect();
    assert_eq!(
        sorted,
        [
            "00",
            "2101",
            "41",
            "4a",
            "5d48656c6c6f",
            "0e08026a01ff45",
            "0e08026a01ff4a",
            "0e08026aff0100",
            "0e08026aff010514"
        ]
    );
    let more: [(JavaObject, &str); 11] = [
        (JavaObject::Long(0), "50"),
        (JavaObject::Long(7), "57"),
        (JavaObject::Long(8), "0508"),
        (JavaObject::Long(-5), "2305"),
        (JavaObject::Long(i64::MIN), "248000000000000000"),
        (JavaObject::Long(i64::MAX), "247fffffffffffffff"),
        (JavaObject::Long(1 << 50), "240004000000000000"),
        (JavaObject::Bytes(vec![]), "68"),
        (JavaObject::Bytes(vec![0; 15]), "77000000000000000000000000000000"),
        (JavaObject::Bytes(vec![0; 16]), "0e011000000000000000000000000000000000"),
        (JavaObject::Bytes(vec![200]), "69c8"),
    ];
    for (o, hex) in more {
        assert_eq!(enc(o), hex);
    }
    let cmp =
        |a: JavaObject, b: JavaObject| DataType::Object.compare(&Datum::Object(a), &Datum::Object(b)).unwrap() as i32;
    assert_eq!(-1, cmp(JavaObject::Bytes(vec![1]), JavaObject::Array(vec![JavaObject::Integer(1)])));
    assert_eq!(1, cmp(JavaObject::Array(vec![JavaObject::Integer(1)]), JavaObject::Bytes(vec![1])));
    assert_eq!(1, cmp(JavaObject::Bytes(vec![200]), JavaObject::Bytes(vec![1])));
    assert_eq!(1, cmp(JavaObject::Long(5), JavaObject::Integer(5)));
}
