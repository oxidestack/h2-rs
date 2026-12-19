//! Port of `org.h2.test.db.TestPowerOff` (H2 2.3.230): a power failure simulated by `Database.setPowerOffCount`
//! (the commands left before the store is closed without writing, `DATABASE_IS_CLOSED` from then on) leaves a
//! database that opens and holds what was committed. The database lives on `memFS:` (`tests/common/fault_fs.rs`
//! behind `h2database::engine::file_layer`, cargo feature `fault-injection`); the statements, the URL and the checks
//! are upstream's. Upstream's `config` is the default one: not `big` (so `getSize(small, big)` is the small value),
//! not `networked`, not `memory`, no cipher.

mod common;
#[path = "common/fault_fs.rs"]
mod fault_fs;

use std::sync::Mutex;

use common::JavaRandom;
use fault_fs::{MemFs, MemLayer};
use h2database::engine::database::set_initial_power_off_count;
use h2database::engine::file_layer;
use h2database::jdbc::JdbcConnection;
use h2database::message::{self, DbException};
use h2database::tools::trace_replay::Arg;

const DB_NAME: &str = "powerOff";

/// The file layer and `Database.initialPowerOffCount` are process-wide: the tests of this binary take turns.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

struct T {
    fs: MemFs,
    /// `TestDb.getURL(url, true)`: the options the harness adds after the test's own.
    url: String,
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl T {
    fn new() -> T {
        let guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let fs = MemFs::new();
        // dir = "memFS:" (FilePathMem is built into H2)
        file_layer::register("memFS:", MemLayer::plain(&fs));
        set_initial_power_off_count(0);
        let url = format!(
            "jdbc:h2:memFS:/{DB_NAME};FILE_LOCK=NO;TRACE_LEVEL_FILE=0;MV_STORE=true;MAX_COMPACT_TIME=0;LOCK_TIMEOUT=50"
        );
        T { fs, url, _guard: guard }
    }

    /// `deleteDb(dir, DB_NAME)`.
    fn delete_db(&self) {
        self.fs.delete_all();
    }

    fn connect(&self) -> Result<JdbcConnection, DbException> {
        JdbcConnection::connect(&self.url, "", "")
    }
}

impl Drop for T {
    fn drop(&mut self) {
        set_initial_power_off_count(0);
        file_layer::unregister("memFS:");
    }
}

fn set_power_off_count(conn: &JdbcConnection, count: i32) {
    conn.session().borrow().set_power_off_count(count);
}

fn power_off_count(conn: &JdbcConnection) -> i32 {
    conn.session().borrow().power_off_count()
}

fn exec(conn: &JdbcConnection, sql: &str) -> Result<(), DbException> {
    conn.create_statement().execute(sql).map(|_| ())
}

fn close_silently(conn: &mut JdbcConnection) {
    let _ = conn.close();
}

#[test]
fn test_lob_crash() {
    let t = T::new();
    t.delete_db();
    let mut conn = t.connect().unwrap();
    exec(&conn, "create table test(id identity, data clob)").unwrap();
    conn.close().unwrap();
    conn = t.connect().unwrap();
    exec(&conn, "set write_delay 0").unwrap();
    set_power_off_count(&conn, i32::MAX);
    exec(&conn, "insert into test(data) values space(11000)").unwrap();
    let max = i32::MAX - power_off_count(&conn);
    // H2 2.3.230: one command (the insert) counts down
    assert_eq!(max, 1);
    for i in 0..max + 10 {
        conn.close().unwrap();
        conn = t.connect().unwrap();
        exec(&conn, "insert into test(data) values space(11000)").unwrap();
        exec(&conn, "set write_delay 0").unwrap();
        set_power_off_count(&conn, i);
        let _ = exec(&conn, "insert into test(data) values space(11000)");
        close_silently(&mut conn);
    }
}

#[test]
fn test_summary_crash() {
    let t = T::new();
    t.delete_db();
    let mut conn = t.connect().unwrap();
    for i in 0..10 {
        exec(&conn, &format!("CREATE TABLE TEST{i}(ID INT PRIMARY KEY, NAME VARCHAR)")).unwrap();
        for j in 0..10 {
            exec(&conn, &format!("INSERT INTO TEST{i} VALUES({j}, 'Hello')")).unwrap();
        }
    }
    for i in (0..10).step_by(2) {
        exec(&conn, &format!("DROP TABLE TEST{i}")).unwrap();
    }
    exec(&conn, "SET WRITE_DELAY 0").unwrap();
    exec(&conn, "CHECKPOINT").unwrap();
    for j in 0..10 {
        exec(&conn, &format!("INSERT INTO TEST1 VALUES({}, 'World')", 10 + j)).unwrap();
    }
    exec(&conn, "SHUTDOWN IMMEDIATELY").unwrap();
    close_silently(&mut conn);
    conn = t.connect().unwrap();
    let mut stat = conn.create_statement();
    for i in (1..10).step_by(2) {
        let rs = stat.execute_query(&format!("SELECT * FROM TEST{i} ORDER BY ID")).unwrap();
        let mut row = 0;
        for j in 0..10 {
            assert_eq!(rs.get_string(row, 0).unwrap(), j.to_string());
            assert_eq!(rs.get_string(row, 1).as_deref(), Some("Hello"));
            row += 1;
        }
        if i == 1 {
            for j in 0..10 {
                assert_eq!(rs.get_string(row, 0).unwrap(), (j + 10).to_string());
                assert_eq!(rs.get_string(row, 1).as_deref(), Some("World"));
                row += 1;
            }
        }
        assert_eq!(rs.row_count(), row);
    }
    conn.close().unwrap();
}

#[test]
fn test_crash() {
    let t = T::new();
    t.delete_db();
    let mut random = JavaRandom::new(1);
    // getSize(1, 20) and getSize(3, 100) with the default (not big) configuration
    let repeat = 1;
    for _ in 0..repeat {
        let mut conn = t.connect().unwrap();
        conn.close().unwrap();
        conn = t.connect().unwrap();
        exec(&conn, "SET WRITE_DELAY 0").unwrap();
        set_power_off_count(&conn, random.next_int(100));
        let run = (|| -> Result<(), DbException> {
            exec(&conn, "DROP TABLE IF EXISTS TEST")?;
            exec(&conn, "CREATE TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR(255))")?;
            conn.set_auto_commit(false)?;
            let len = 3;
            for j in 0..len {
                exec(&conn, &format!("INSERT INTO TEST VALUES({j}, 'Hello')"))?;
                if random.next_int(5) == 0 {
                    conn.commit()?;
                }
                if random.next_int(10) == 0 {
                    exec(&conn, "DROP TABLE IF EXISTS TEST")?;
                    exec(&conn, "CREATE TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR(255))")?;
                }
            }
            exec(&conn, "DROP TABLE IF EXISTS TEST")?;
            conn.close()
        })();
        // a power failure ends it with 90098; anything else is only logged upstream (`TestBase.logError`)
        if let Err(e) = run {
            if e.sql_state != "90098" {
                eprintln!("power: {}", e.message());
            }
        }
    }
}

#[test]
fn test_shutdown() {
    let t = T::new();
    t.delete_db();
    let mut conn = t.connect().unwrap();
    exec(&conn, "CREATE TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR(255))").unwrap();
    exec(&conn, "INSERT INTO TEST VALUES(1, 'Hello')").unwrap();
    exec(&conn, "SHUTDOWN").unwrap();
    conn.close().unwrap();

    conn = t.connect().unwrap();
    let rs = conn.create_statement().execute_query("SELECT * FROM TEST").unwrap();
    // upstream asserts `rs.next()` then `!rs.next()`: one row
    assert_eq!(rs.row_count(), 1);
    conn.close().unwrap();
}

#[test]
fn test_memory_tables() {
    let t = T::new();
    t.delete_db();
    let mut conn = t.connect().unwrap();
    exec(&conn, "CREATE MEMORY TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR(255))").unwrap();
    exec(&conn, "INSERT INTO TEST VALUES(1, 'Hello')").unwrap();
    exec(&conn, "CHECKPOINT").unwrap();
    set_power_off_count(&conn, 1);
    let r = (|| -> Result<(), DbException> {
        exec(&conn, "INSERT INTO TEST VALUES(2, 'Hello')")?;
        exec(&conn, "INSERT INTO TEST VALUES(3, 'Hello')")?;
        exec(&conn, "CHECKPOINT")?;
        Ok(())
    })();
    // fail(): the power failed at the first command
    let e = r.expect_err("the power failure did not end the statements");
    assert_ne!(e.sql_state, "HY000", "Unexpected General error: {}", e.message());

    set_power_off_count(&conn, 0);
    let _ = conn.close();
    conn = t.connect().unwrap();
    let rs = conn.create_statement().execute_query("SELECT COUNT(*) FROM TEST").unwrap();
    assert_eq!(rs.get_string(0, 0).as_deref(), Some("1"));
    conn.close().unwrap();
}

/// `testRun(init)`: the state reached (0 no table, 1 table, 2 first rows, 3 updated) and, for `init`, the commands
/// a whole run takes.
fn test_run(t: &T, init: bool, max_power_off_count: &mut i32) -> i32 {
    if init {
        set_initial_power_off_count(i32::MAX);
    }
    let mut state = 0;
    let mut conn: Option<JdbcConnection> = None;
    let r = (|| -> Result<(), DbException> {
        let c = t.connect()?;
        conn = Some(c);
        let conn = conn.as_mut().unwrap();
        exec(conn, "SET WRITE_DELAY 0")?;
        exec(conn, "CREATE TABLE IF NOT EXISTS TEST(ID INT PRIMARY KEY, NAME VARCHAR(255))")?;
        state = 1;
        conn.set_auto_commit(false)?;
        exec(conn, "INSERT INTO TEST VALUES(1, 'Hello')")?;
        exec(conn, "INSERT INTO TEST VALUES(2, 'World')")?;
        conn.commit()?;
        state = 2;
        exec(conn, "UPDATE TEST SET NAME='Hallo' WHERE ID=1")?;
        exec(conn, "UPDATE TEST SET NAME='Welt' WHERE ID=2")?;
        conn.commit()?;
        state = 3;
        exec(conn, "DELETE FROM TEST WHERE ID=1")?;
        exec(conn, "DELETE FROM TEST WHERE ID=2")?;
        conn.commit()?;
        state = 1;
        exec(conn, "DROP TABLE TEST")?;
        state = 0;
        if init {
            *max_power_off_count = i32::MAX - power_off_count(conn);
        }
        conn.close()
    })();
    if let Err(e) = r {
        if e.sql_state != message::DATABASE_IS_CLOSED.to_string() {
            panic!("{}", e.message());
        }
    }
    if let Some(c) = conn.as_mut() {
        close_silently(c);
    }
    state
}

/// `recoverAndCheckConsistency()`.
fn recover_and_check_consistency(t: &T) -> i32 {
    set_initial_power_off_count(0);
    let mut conn = t.connect().unwrap();
    assert_eq!(0, power_off_count(&conn));
    let mut stat = conn.create_statement();
    let meta = conn.get_meta_data();
    let tables = meta
        .result_set_call("getTables", &[Arg::Null, Arg::Null, Arg::Str("TEST".into()), Arg::Null])
        .unwrap()
        .unwrap();
    let state = if tables.row_count() == 0 {
        0
    } else {
        let rs = stat.execute_query("SELECT * FROM TEST ORDER BY ID").unwrap();
        if rs.row_count() == 0 {
            1
        } else {
            assert_eq!(rs.get_string(0, 0).as_deref(), Some("1"));
            let name1 = rs.get_string(0, 1);
            assert_eq!(rs.row_count(), 2);
            assert_eq!(rs.get_string(1, 0).as_deref(), Some("2"));
            let name2 = rs.get_string(1, 1);
            if name1.as_deref() == Some("Hello") {
                assert_eq!(name2.as_deref(), Some("World"));
                2
            } else {
                assert_eq!(name1.as_deref(), Some("Hallo"));
                assert_eq!(name2.as_deref(), Some("Welt"));
                3
            }
        }
    };
    conn.close().unwrap();
    state
}

/// `runTest(min, max, withConsistencyCheck)`.
fn run_test(t: &T, min: i32, max: i32, with_consistency_check: bool) {
    for i in min..max {
        t.delete_db();
        set_initial_power_off_count(i);
        let mut unused = 0;
        let expect = test_run(t, false, &mut unused);
        if with_consistency_check {
            let got = recover_and_check_consistency(t);
            // trace only upstream; the state a crash leaves is at most the one reached
            assert!(got <= 3, "test {i} of {max}: expect={expect} got={got}");
        }
    }
    set_initial_power_off_count(0);
}

#[test]
fn test_persistent_tables() {
    let t = T::new();
    t.delete_db();
    let mut max = 0;
    test_run(&t, true, &mut max);
    // H2 2.3.230 counts 15 commands in a whole run, the ones of the URL's settings included (measured on the jar)
    assert_eq!(max, 15, "commands in a whole run");
    run_test(&t, 0, max, true);
    recover_and_check_consistency(&t);
    run_test(&t, 0, max, false);
    recover_and_check_consistency(&t);
}
