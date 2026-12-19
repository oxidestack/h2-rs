//! Methods of H2 2.3.230's `org.h2.test.db.TestCases` that return before their body under the
//! networked harness (tests/h2_junit.rs). Statements, inputs and assertions are the Java's. The
//! expected values were checked by running the Java embedded against tools/h2-2.3.230.jar (`TestBase.runTest` with
//! `networked` false: TestCases passes there).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use h2database::engine::cancel::with_cancel_flag;
use h2database::jdbc::JdbcConnection;

/// `TestCases.testDoubleRecovery` (`:1353`, returns for `config.networked`). `crash(conn)` is `setPowerOffCount(1)`
/// and a statement that finds the database powered off: the store is closed without writing (`closeImmediately`),
/// which is what `SHUTDOWN IMMEDIATELY` does in h2-rs (no power-off counter). The session's uncommitted row is lost,
/// the committed ones (`WRITE_DELAY 0`) are kept, across two crashes.
#[test]
fn test_double_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/cases", dir.path().display());
    let crash = |mut conn: JdbcConnection| {
        conn.create_statement().execute("SHUTDOWN IMMEDIATELY").unwrap();
        let _ = conn.close();
    };
    let mut conn = JdbcConnection::connect(&url, "", "").unwrap();
    let mut stat = conn.create_statement();
    stat.execute("SET WRITE_DELAY 0").unwrap();
    stat.execute("DROP TABLE IF EXISTS TEST").unwrap();
    stat.execute("CREATE TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR(255))").unwrap();
    stat.execute("INSERT INTO TEST VALUES(1, 'Hello')").unwrap();
    conn.set_auto_commit(false).unwrap();
    stat.execute("INSERT INTO TEST VALUES(2, 'World')").unwrap();
    crash(conn);

    let conn = JdbcConnection::connect(&url, "", "").unwrap();
    let mut stat = conn.create_statement();
    stat.execute("SET WRITE_DELAY 0").unwrap();
    stat.execute("INSERT INTO TEST VALUES(3, 'Break')").unwrap();
    crash(conn);

    let mut conn = JdbcConnection::connect(&url, "", "").unwrap();
    let mut stat = conn.create_statement();
    let rs = stat.execute_query("SELECT * FROM TEST ORDER BY ID").unwrap();
    assert_eq!(rs.row_count(), 2);
    assert_eq!((rs.get_string(0, 0).as_deref(), rs.get_string(0, 1).as_deref()), (Some("1"), Some("Hello")));
    assert_eq!((rs.get_string(1, 0).as_deref(), rs.get_string(1, 1).as_deref()), (Some("3"), Some("Break")));
    conn.close().unwrap();
}

/// `TestCases.testDisconnect` (`:825`, returns for `config.networked`): a statement running a self join of eleven
/// tables of 1000 rows is ended by the connection closing in another thread (embedded H2: `JdbcConnection.close`
/// cancels the session's command first; the query's thread got 57014 within 17 ms of the close on the jar). h2-rs's
/// embedded connection is not shareable between threads, so the other thread's part is the cancel request the
/// command honours (`Command.cancel`, the flag the TCP server sets), and the close follows in the query's own thread.
#[test]
fn test_disconnect() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/cases", dir.path().display());
    let flag = Arc::new(AtomicBool::new(false));
    let (started, wait_started) = std::sync::mpsc::channel();
    let worker = {
        let flag = flag.clone();
        std::thread::spawn(move || {
            let mut conn = JdbcConnection::connect(&url, "", "").unwrap();
            let mut stat = conn.create_statement();
            stat.execute("CREATE TABLE TEST(ID IDENTITY)").unwrap();
            for _ in 0..1000 {
                stat.execute("INSERT INTO TEST() VALUES()").unwrap();
            }
            started.send(()).unwrap();
            let r = with_cancel_flag(flag, || {
                stat.execute_query(
                    "SELECT MAX(T.ID) FROM TEST T, TEST, TEST, TEST, TEST, TEST, TEST, TEST, TEST, TEST, TEST",
                )
                .map(|rs| rs.row_count())
            });
            let closing = Instant::now();
            conn.close().unwrap();
            (r, closing.elapsed())
        })
    };
    wait_started.recv().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let cancelled = Instant::now();
    flag.store(true, Ordering::SeqCst);
    let (r, close_time) = worker.join().unwrap();
    let e = r.err().expect("query still running / was too quick");
    assert_eq!(e.error_code, 57014, "{}", e.message()); // STATEMENT_WAS_CANCELED
    assert!(cancelled.elapsed() < Duration::from_secs(5), "closing took {:?}", cancelled.elapsed());
    assert!(close_time < Duration::from_secs(5));
}
