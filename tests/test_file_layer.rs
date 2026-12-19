//! The file-layer seam of the SQL engine (`h2database::engine::file_layer`, cargo feature `fault-injection`): a
//! database whose name starts with a registered prefix keeps its `<name>.mv.db` store on that layer, as H2 does for
//! `memFS:` and `unstable:memFS:` names (`FilePath.get`). Own tests: the seam is what `TestDiskFull` and
//! `TestPowerOff` (docs/upstream-tests.md area 11) stand on.

mod common;
#[path = "common/fault_fs.rs"]
mod fault_fs;

use std::sync::Mutex;

#[allow(unused_imports)]
use common::JavaRandom;
use fault_fs::{Faults, MemFs, MemLayer};
use h2database::engine::file_layer;
use h2database::jdbc::JdbcConnection;

/// The registry is process-wide: the tests of this binary take turns.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

#[test]
fn memfs_database_survives_close_and_reopen_without_touching_the_disk() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let fs = MemFs::new();
    file_layer::register("memFS:", MemLayer::plain(&fs));
    let url = "jdbc:h2:memFS:/seam_reopen;FILE_LOCK=NO;TRACE_LEVEL_FILE=0";
    let mut conn = JdbcConnection::connect(url, "", "").unwrap();
    {
        let mut st = conn.create_statement();
        st.execute_update("create table test(id int primary key, name varchar)").unwrap();
        st.execute_update("insert into test values(1, 'Hello')").unwrap();
    }
    conn.close().unwrap();
    assert!(fs.exists("memFS:/seam_reopen.mv.db"));
    assert!(fs.len("memFS:/seam_reopen.mv.db") > 0);
    assert!(!std::path::Path::new("memFS:/seam_reopen.mv.db").exists());

    let mut conn = JdbcConnection::connect(url, "", "").unwrap();
    {
        let mut st = conn.create_statement();
        let rs = st.execute_query("select name from test where id = 1").unwrap();
        assert_eq!(rs.row_count(), 1);
        assert_eq!(rs.get_string(0, 0).as_deref(), Some("Hello"));
    }
    conn.close().unwrap();

    // deleted from the layer: the next connection creates a new, empty database
    fs.delete("memFS:/seam_reopen.mv.db");
    let mut conn = JdbcConnection::connect(url, "", "").unwrap();
    let err = conn.create_statement().execute_query("select * from test").unwrap_err();
    assert_eq!(err.error_code, h2database::message::TABLE_OR_VIEW_NOT_FOUND_DATABASE_EMPTY_1);
    conn.close().unwrap();
    file_layer::unregister("memFS:");
}

#[test]
fn unstable_prefix_reaches_the_countdown_and_names_the_same_memory_files() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let fs = MemFs::new();
    let faults = Faults::new();
    file_layer::register("unstable:memFS:", MemLayer::unstable(&fs, &faults));
    faults.set_count(i32::MAX, 0);
    let url = "jdbc:h2:unstable:memFS:seam_unstable;FILE_LOCK=NO;TRACE_LEVEL_FILE=0";
    let mut conn = JdbcConnection::connect(url, "", "").unwrap();
    let mut st = conn.create_statement();
    st.execute_update("create table test(id int primary key, name varchar)").unwrap();
    st.execute_update("insert into test values(1, 'Hello')").unwrap();
    st.execute_update("checkpoint").unwrap();
    drop(st);
    // the store wrote through the counting layer
    assert!(faults.count() < i32::MAX, "no write reached the layer");
    conn.close().unwrap();
    // `unstable:` is a wrapper, the file is memFS:seam_unstable.mv.db
    assert!(fs.exists("memFS:seam_unstable.mv.db"));

    // a countdown that runs out fails a write with "Disk full"
    faults.set_count(1, 0);
    let mut conn = JdbcConnection::connect(url, "", "").unwrap();
    let mut st = conn.create_statement();
    let mut failed = false;
    for i in 0..50 {
        if st.execute_update(&format!("insert into test values({}, space(5000))", i + 10)).is_err() {
            failed = true;
            break;
        }
        if st.execute_update("checkpoint").is_err() {
            failed = true;
            break;
        }
    }
    assert!(failed, "the countdown never failed a write");
    faults.set_count(0, 0);
    let _ = st.execute_update("shutdown immediately");
    drop(st);
    let _ = conn.close();
    file_layer::unregister("unstable:memFS:");
}
