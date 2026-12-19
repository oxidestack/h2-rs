//! How a failed write of the database file and a failing CREATE TABLE are answered on the fault layer
//! (`docs/upstream-tests.md` area 11). Expected values come from H2 2.3.230 itself: a Java
//! probe of tools/h2-2.3.230.jar with a `FilePathWrapper` that fails the n-th write ("Disk full"), and with
//! `Database.setPowerOffCount(1000)` before each statement (`Database.getPowerOffCount` read back).
//!
//! The jar's rules, as the probe found them (`Store.convertMVStoreException`, which only `Store.<init>`,
//! `Store.createTable`, `Store.removeTable` and `MVTable.convertException` apply): a write that fails while the store
//! opens is IO_EXCEPTION_1 (90028) naming the file; a commit that fails inside a statement (`checkpoint`, an insert
//! that commits, `close`) is GENERAL_ERROR_1 (50000), unconverted.

mod common;
#[path = "common/fault_fs.rs"]
mod fault_fs;

use std::sync::Mutex;

#[allow(unused_imports)]
use common::JavaRandom;
use fault_fs::{Faults, MemFs, MemLayer};
use h2database::engine::file_layer;
use h2database::jdbc::JdbcConnection;
use h2database::message;

/// The registry is process-wide: the tests of this binary take turns.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const URL_OPTIONS: &str = ";FILE_LOCK=NO;TRACE_LEVEL_FILE=0;WRITE_DELAY=10;LOCK_TIMEOUT=100";

/// Jar: `jdbc:h2:failfs:memFS:t1` with the first write failing: `IO Exception: "failfs:memFS:/t1.mv.db"`,
/// 90028. `FilePathMem` names its files `memFS:/t1.mv.db`.
#[test]
fn a_write_that_fails_while_the_store_opens_is_io_exception_with_the_file_name() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let fs = MemFs::new();
    let faults = Faults::new();
    file_layer::register("unstable:memFS:", MemLayer::unstable(&fs, &faults));
    fs.delete_all();
    faults.set_count(1, 0);
    let e = JdbcConnection::connect(&format!("jdbc:h2:unstable:memFS:t1{URL_OPTIONS}"), "", "").err().expect("fails");
    faults.set_count(0, 0);
    file_layer::unregister("unstable:memFS:");
    assert_eq!(e.error_code, message::IO_EXCEPTION_1);
    assert_eq!(e.message(), "IO Exception: \"unstable:memFS:/t1.mv.db\" [90028-230]");
}

/// Jar, the n-th write failing while the store opens (`jdbc:h2:failfs:memFS:o<n>`): n=2 is
/// `General error: "org.h2.mvstore.MVStoreException: Writing to memFS:/o2.mv.db failed; length 4096 at 8192 [2.3.230/2]"`
/// (the class name H2's `getMessage` of the cause carries, no suffix naming the `IOException`). n=3 is a write that
/// fails in the store's own thread and is thrown by the next commit as `Database.throwLastBackgroundException`, wrapped
/// twice.
#[test]
fn a_general_error_names_the_store_exception_class_and_no_cause_suffix() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let want = [
        (2, "General error: \"org.h2.mvstore.MVStoreException: Writing to unstable:memFS:/o2.mv.db failed; length 4096 at 8192 [2.3.230/2]\" [50000-230]"),
        // the write fails in the store's own thread; the next commit rethrows it (`Database.throwLastBackgroundException`)
        (3, "General error: \"General error: \"\"org.h2.mvstore.MVStoreException: Writing to unstable:memFS:/o3.mv.db failed; length 4096 at 12288 [2.3.230/2]\"\" [50000-230]\" [50000-230]"),
    ];
    for (n, text) in want {
        let fs = MemFs::new();
        let faults = Faults::new();
        file_layer::register("unstable:memFS:", MemLayer::unstable(&fs, &faults));
        fs.delete_all();
        faults.set_count(n, 0);
        let e = JdbcConnection::connect(&format!("jdbc:h2:unstable:memFS:o{n}{URL_OPTIONS}"), "", "").err();
        faults.set_count(0, 0);
        file_layer::unregister("unstable:memFS:");
        let e = e.expect("fails");
        assert_eq!(e.error_code, message::GENERAL_ERROR_1, "n={n}");
        assert_eq!(e.message(), text, "n={n}");
    }
}

/// Jar: with the countdown armed after the connection opened, the failing `checkpoint` / insert answers 50000
/// (`General error: "org.h2.mvstore.MVStoreException: Writing to ... failed; length .. at .. [2.3.230/2]"`).
#[test]
fn a_commit_that_fails_inside_a_statement_stays_a_general_error() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let fs = MemFs::new();
    let faults = Faults::new();
    file_layer::register("unstable:memFS:", MemLayer::unstable(&fs, &faults));
    fs.delete_all();
    let mut conn = JdbcConnection::connect(&format!("jdbc:h2:unstable:memFS:t2{URL_OPTIONS}"), "", "").unwrap();
    faults.set_count(1, 0);
    let mut st = conn.create_statement();
    let mut failure = None;
    for q in [
        "create table test(id int primary key, name varchar)",
        "insert into test values(1, 'Hello')",
        "insert into test values(3, space(10000))",
        "checkpoint",
        "update test set name='H' where id=3",
    ] {
        if let Err(e) = st.execute(q) {
            failure = Some(e);
            break;
        }
    }
    faults.set_count(0, 0);
    let _ = st.execute("shutdown immediately");
    drop(st);
    let _ = conn.close();
    file_layer::unregister("unstable:memFS:");
    let e = failure.expect("the countdown fails a write");
    assert_eq!(e.error_code, message::GENERAL_ERROR_1, "{}", e.message());
    assert!(e.message().contains("Writing to unstable:memFS:/t2.mv.db failed"), "{}", e.message());
}

/// Jar, power-off count 1000 before each statement, count read back after it: the counter drops once for the
/// statement, and a failing CREATE TABLE that had added the table drops it twice more (`Command.executeUpdate`'s
/// error path and `CreateTable.update`'s `db.checkPowerOff()` before it removes the table).
#[test]
fn a_failing_create_table_checks_the_power_off_counter_in_its_failure_path() {
    let conn = JdbcConnection::connect("jdbc:h2:mem:fault_errors_create_table", "", "").unwrap();
    let mut st = conn.create_statement();
    // (statement, error code or 0, counter after)
    let cases: &[(&str, i32, i32)] = &[
        ("create table ok(a int)", 0, 999),
        ("create table bad6(a int) as select 1/x from (select 0 x)", message::DIVISION_BY_ZERO_1, 997),
        ("create table bad7(a int primary key) as select 1 union all select 1", message::DUPLICATE_KEY_1, 997),
        ("create table bad8(a int check (a>5)) as select 1", message::CHECK_CONSTRAINT_VIOLATED_1, 997),
        (
            "create table bad3(a int, constraint fk foreign key (a) references nonexist(x))",
            message::TABLE_OR_VIEW_NOT_FOUND_1,
            997,
        ),
        (
            "create table bad4(a int, b int, primary key(a), constraint fk foreign key (b) references ok(zz))",
            message::COLUMN_NOT_FOUND_1,
            997,
        ),
        (
            "create table bad10(a int, constraint fk foreign key (a) references ok(a))",
            message::CONSTRAINT_NOT_FOUND_1,
            997,
        ),
        (
            "create table bad11(a int unique, b int, constraint u2 unique(a), constraint u2 unique(b))",
            message::CONSTRAINT_ALREADY_EXISTS_1,
            997,
        ),
        ("create table ok(a int)", message::TABLE_OR_VIEW_ALREADY_EXISTS_1, 998),
        // Refused while preparing, so the counter is untouched (jar, probe).
        ("create table bad2(a int default (1/0))", message::DIVISION_BY_ZERO_1, 1000),
        ("create table bad5 as select * from nonexist", message::TABLE_OR_VIEW_NOT_FOUND_1, 1000),
    ];
    for (sql, code, after) in cases {
        conn.session().borrow().set_power_off_count(1000);
        let r = st.execute(sql);
        let got = r.as_ref().err().map_or(0, |e| e.error_code);
        assert_eq!(got, *code, "{sql}");
        assert_eq!(conn.session().borrow().power_off_count(), *after, "{sql}");
    }
}

/// Jar (`MVTable.addRow` -> `convertException` -> `Store.convertMVStoreException`): a page read that fails while a row
/// is added answers IO_EXCEPTION_1 naming the file, `IO Exception: "failfs:memFS:/r1.mv.db"; SQL statement:
/// insert into t1 values(1000, 'x') [90028-230]`; reading rows for a delete, update, select, truncate, drop table or
/// create index answers 50000 (`General error: "org.h2.mvstore.MVStoreException: Reading from file ..."`) in the jar.
#[test]
fn a_page_read_that_fails_while_a_row_is_added_is_io_exception_with_the_file_name() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let fs = MemFs::new();
    let faults = Faults::new();
    file_layer::register("unstable:memFS:", MemLayer::unstable(&fs, &faults));
    fs.delete_all();
    let url = format!("jdbc:h2:unstable:memFS:r1{URL_OPTIONS}");
    let mut conn = JdbcConnection::connect(&url, "", "").unwrap();
    let mut st = conn.create_statement();
    st.execute("create table t1(a int primary key, b varchar)").unwrap();
    st.execute("insert into t1 select x, space(200) from system_range(1, 2000)").unwrap();
    drop(st);
    conn.close().unwrap();
    let mut conn = JdbcConnection::connect(&url, "", "").unwrap();
    let mut st = conn.create_statement();
    faults.set_read_count(1);
    let added = st.execute("insert into t1 values(1000, 'x')").err();
    faults.set_read_count(0);
    let deleted = {
        faults.set_read_count(1);
        let e = st.execute("delete from t1 where a=1234").err();
        faults.set_read_count(0);
        e
    };
    let _ = st.execute("shutdown immediately");
    drop(st);
    let _ = conn.close();
    file_layer::unregister("unstable:memFS:");
    let e = added.expect("the read fails");
    assert_eq!(e.error_code, message::IO_EXCEPTION_1, "{}", e.message());
    assert_eq!(
        e.message(),
        "IO Exception: \"unstable:memFS:/r1.mv.db\"; SQL statement:\ninsert into t1 values(1000, 'x') [90028-230]"
    );
    let e = deleted.expect("the read fails");
    assert_eq!(e.error_code, message::GENERAL_ERROR_1, "{}", e.message());
    assert!(e.message().contains("MVStoreException: Reading from file unstable:memFS:/r1.mv.db failed"), "{}", e.message());
}
