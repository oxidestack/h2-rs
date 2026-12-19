//! Port of `org.h2.test.store.TestMVStoreStopCompact` (H2 2.3.230): the MVStore eventually stops optimizing. With a
//! background writer (`autoCommitDelay` 100), a store filled with random puts for `timeout` ms must stop writing to
//! its file within a few seconds, and the compaction in between must not cause many writes (fewer than 90 file
//! writes in total). The values (retention times 10 and 100, timeouts 100 and 1000, `Random(1)`, key bound
//! 10_000_000, `"Hello World " + i * 10`, the limit 90) are upstream's. `Integer` keys are `LongDataType` keys, as in
//! `test_mvstore.rs`.

mod common;

use std::time::{Duration, Instant};

use common::JavaRandom;
use h2database::mvstore::{DataType, Datum, SharedMvStore, StoreConfig};

fn stop_compact(retention_time: i64, timeout: u64) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("testStopCompact.h3");
    let s = SharedMvStore::open_with(&file, StoreConfig::default()).unwrap();
    let map = {
        let mut st = s.lock();
        st.set_retention_time(retention_time);
        st.set_versions_to_keep(0);
        st.open_map("data", DataType::Long, DataType::String).unwrap()
    };
    let start = Instant::now();
    let mut r = JavaRandom::new(1);
    for i in 0..4_000_000i64 {
        if start.elapsed().as_millis() as u64 > timeout {
            break;
        }
        let x = r.next_int(10_000_000) as i64;
        s.lock().put(map, Datum::Long(x), Datum::Str(format!("Hello World {}", i * 10))).unwrap();
    }
    s.set_auto_commit_delay(100);
    let counters = s.lock().io_counters();
    let mut old_write_count = counters.write_count();
    let mut total_writes = 0;
    // expect background write to stop after a few seconds
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(200));
        let new_write_count = counters.write_count();
        let delta = new_write_count - old_write_count;
        if delta == 0 {
            break;
        }
        total_writes += delta;
        old_write_count = new_write_count;
    }
    // expect that compaction didn't cause many writes
    assert!(total_writes < 90, "writeCount diff: {retention_time}/{timeout} {total_writes}");
    s.close().unwrap();
}

#[test]
fn test_stop_compact() {
    // test(): retentionTime 10, 100 x timeout 100, 1000
    let mut retention_time = 10;
    while retention_time < 1000 {
        let mut timeout = 100;
        while timeout <= 1000 {
            stop_compact(retention_time, timeout);
            timeout *= 10;
        }
        retention_time *= 10;
    }
}
