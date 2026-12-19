//! Port of `org.h2.test.synth.TestKillRestart` (H2 2.3.230): a child process runs random statements against a file
//! database and is killed once it reports `#Running...`; the next child reopens the same database (it runs the
//! recovery) and the loop goes on. Upstream's inputs are kept: the child's statements and its `Random(0)` choices, the
//! `#` protocol, `getSize(2, 15)` = 2 rounds (`config.big` off), a 100 ms pause before the kill. Differences: the
//! child is this test binary (`tests/common/child_process.rs`), killed with SIGKILL where Java's `destroy()` is
//! SIGTERM (a harder crash, the database is surely not closed).

#[path = "common/child_process.rs"]
mod child_process;
mod common;

use child_process::{CHILD_URL, ChildProcess};
use common::JavaRandom;
use h2database::jdbc::JdbcConnection;
use std::time::Duration;

const TEST: &str = "kill_restart_child";

#[test]
fn test_kill_restart() {
    let dir = std::env::temp_dir().join(format!("h2rs-killrestart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("jdbc:h2:{}/killRestart", dir.display());
    let mut killed = vec![];
    for i in 0..2 {
        let mut p = ChildProcess::start(TEST, &url);
        loop {
            let s = p.read_line(Duration::from_secs(60)).expect("No reply from process");
            assert!(s.starts_with('#'), "Expected: #..., got: {s}");
            if s.starts_with("#Running") {
                std::thread::sleep(Duration::from_millis(100));
                eprintln!("killing: {i}");
                killed.push(p.kill());
                break;
            }
            assert!(!s.starts_with("#Fail"), "Failed: {s}");
        }
    }
    // a killed child is gone (confirmed by the wait in kill); the database is still there to open
    // (h2-rs's own check: the killed child's work is what reopens, not an empty database)
    let mut c = JdbcConnection::connect(&url, "sa", "").unwrap();
    let mut st = c.create_statement();
    let rs = st.execute_query("SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_NAME = 'TEST_META'").unwrap();
    assert_eq!(rs.get_string(0, 0).as_deref(), Some("1"), "the table the killed child created");
    c.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(killed.len(), 2);
}

/// The child process (`TestKillRestart.main`); does nothing unless started by `test_kill_restart`.
#[test]
fn kill_restart_child() {
    let Ok(url) = std::env::var(CHILD_URL) else { return };
    let (user, password) = ("sa", "");
    println!("#Started; driver: org.h2.Driver url: {url} user: {user} password: {password}");
    if let Err(e) = child(&url, user, password) {
        println!("#Fail: {e}");
    }
}

fn child(url: &str, user: &str, password: &str) -> Result<(), String> {
    let e = |e: h2database::message::DbException| e.to_string();
    println!("#Opening...");
    let mut conn = JdbcConnection::connect(url, user, password).map_err(e)?;
    let mut stat = conn.create_statement();
    stat.execute("CREATE TABLE IF NOT EXISTS TEST(ID IDENTITY, NAME VARCHAR)").map_err(e)?;
    stat.execute("CREATE TABLE IF NOT EXISTS TEST2(ID IDENTITY, NAME VARCHAR)").map_err(e)?;
    for t in ["TEST", "TEST2"] {
        let rs = stat.execute_query(&format!("SELECT * FROM {t}")).map_err(e)?;
        for r in 0..rs.row_count() {
            rs.try_get_string(r, 0).map_err(e)?;
            rs.try_get_string(r, 1).map_err(e)?;
        }
    }
    stat.execute("DROP ALL OBJECTS DELETE FILES").map_err(e)?;
    println!("#Closing with delete...");
    conn.close().map_err(e)?;
    println!("#Starting...");
    let conn = JdbcConnection::connect(url, user, password).map_err(e)?;
    let mut stat = conn.create_statement();
    stat.execute("DROP ALL OBJECTS").map_err(e)?;
    stat.execute("CREATE TABLE TEST(ID IDENTITY, NAME VARCHAR)").map_err(e)?;
    stat.execute("CREATE TABLE TEST2(ID IDENTITY, NAME VARCHAR)").map_err(e)?;
    stat.execute("CREATE TABLE TEST_META(ID INT)").map_err(e)?;
    let mut prep = conn.prepare_statement("INSERT INTO TEST(NAME) VALUES(?)").map_err(e)?;
    let mut prep2 = conn.prepare_statement("INSERT INTO TEST2(NAME) VALUES(?)").map_err(e)?;
    let mut r = JavaRandom::new(0);
    for i in 0..2000 {
        if i == 100 {
            println!("#Running...");
        }
        if r.next_int(100) < 10 {
            conn.create_statement().execute("ALTER TABLE TEST_META ALTER COLUMN ID INT DEFAULT 10").map_err(e)?;
        }
        if r.next_boolean() {
            if r.next_boolean() {
                let n = r.next_int(30) as usize * 10;
                // new String(new char[n]) is n NUL characters
                prep.set_string(1, Some("\0".repeat(n))).map_err(e)?;
                prep.execute().map_err(e)?;
            } else {
                let n = r.next_int(30) as usize * 10;
                prep2.set_string(1, Some("\0".repeat(n))).map_err(e)?;
                prep2.execute().map_err(e)?;
            }
        } else if r.next_boolean() {
            conn.create_statement().execute("UPDATE TEST SET NAME = NULL").map_err(e)?;
        } else {
            conn.create_statement().execute("UPDATE TEST2 SET NAME = NULL").map_err(e)?;
        }
    }
    Ok(())
}
