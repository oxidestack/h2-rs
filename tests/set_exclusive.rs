//! `SET EXCLUSIVE 0|1|2` (`Set.update` EXCLUSIVE, `Database.setExclusiveSession`), as H2 2.3.230 answers it (checked
//! against tools/h2-2.3.230.jar): 1 gives the database to the session, so no other session can open (90135) and the
//! others' statements wait until it gives the database back (`SET EXCLUSIVE 0`) or closes; 2 also closes the other
//! sessions; any other value is 90008. TestLob.testCommitOnExclusiveConnection opens its connection with
//! `;EXCLUSIVE=1`. The waiting of the other sessions' statements is the TCP server's (tests/tcp_server.rs, scenario
//! `exclusive`): the embedded API keeps each thread's databases to itself, so a second session of one thread that
//! waited would wait for ever.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn err(st: &mut JdbcStatement, sql: &str) -> (i32, String) {
    let e = st.execute(sql).err().unwrap_or_else(|| panic!("{sql}: no error"));
    (e.error_code, e.message())
}

fn exclusive(st: &mut JdbcStatement) -> String {
    assert!(
        st.execute("SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'EXCLUSIVE'").unwrap()
    );
    st.get_result_set().unwrap().get_string(0, 0).unwrap()
}

fn connect_code(url: &str, password: &str) -> i32 {
    JdbcConnection::connect(url, "sa", password).err().expect("the connection opened").error_code
}

#[test]
fn set_answers_as_h2() {
    let c = JdbcConnection::connect("jdbc:h2:mem:set_exclusive_answers", "sa", "").unwrap();
    let mut s = c.create_statement();
    assert_eq!(exclusive(&mut s), "FALSE");
    for sql in [
        "SET EXCLUSIVE 1",
        "SET EXCLUSIVE 1",
        "SET EXCLUSIVE 2",
        "SET EXCLUSIVE TRUE",
        "SET EXCLUSIVE = 1",
        "SET EXCLUSIVE TO 2",
    ] {
        assert_eq!(s.execute_update(sql).unwrap(), 0, "{sql}");
    }
    assert_eq!(exclusive(&mut s), "TRUE");
    for v in ["3", "-1"] {
        let (code, msg) = err(&mut s, &format!("SET EXCLUSIVE {v}"));
        assert_eq!(code, 90008, "{msg}");
        assert!(msg.contains(&format!("Invalid value \"{v}\" for parameter \"EXCLUSIVE\"")), "{msg}");
    }
    let (code, msg) = err(&mut s, "SET EXCLUSIVE 'x'");
    assert_eq!(code, 22018, "{msg}");
    assert!(msg.contains("Data conversion error converting \"x\""), "{msg}");
    let (code, msg) = err(&mut s, "SET EXCLUSIVE");
    assert_eq!(code, 42001, "{msg}");
    assert!(msg.contains("SET EXCLUSIVE[*]"), "{msg}");
    assert!(msg.contains("expected \"=, TO, INTERSECTS ("), "{msg}");
    for _ in 0..3 {
        assert_eq!(s.execute_update("SET EXCLUSIVE 0").unwrap(), 0);
    }
    assert_eq!(exclusive(&mut s), "FALSE");
}

#[test]
fn an_exclusive_session_keeps_new_sessions_out_until_it_gives_the_database_back_or_closes() {
    let url = "jdbc:h2:mem:set_exclusive_open";
    let mut a = JdbcConnection::connect(url, "sa", "").unwrap();
    let mut sa = a.create_statement();
    ok(&mut sa, "SET EXCLUSIVE 1");
    assert_eq!(connect_code(url, ""), 90135);
    // the password is checked first
    assert_eq!(connect_code(url, "bad"), 28000);
    ok(&mut sa, "SET EXCLUSIVE 0");
    let mut b = JdbcConnection::connect(url, "sa", "").unwrap();
    let mut sb = b.create_statement();
    // no session holds the database: giving it back is a no-op; taking it twice is fine
    ok(&mut sb, "SET EXCLUSIVE 0");
    ok(&mut sb, "SET EXCLUSIVE 1");
    ok(&mut sb, "SET EXCLUSIVE 1");
    assert_eq!(connect_code(url, ""), 90135);
    // a session that closes gives the database back
    b.close().unwrap();
    assert_eq!(exclusive(&mut sa), "FALSE");
    a.close().unwrap();
}

#[test]
fn the_url_option_takes_the_database_and_the_connection_that_set_it_is_the_only_one() {
    for mode in ["1", "2"] {
        let url = format!("jdbc:h2:mem:set_exclusive_url{mode};EXCLUSIVE={mode}");
        let c = JdbcConnection::connect(&url, "sa", "").unwrap();
        let mut s = c.create_statement();
        assert_eq!(exclusive(&mut s), "TRUE");
        assert_eq!(connect_code(&url, ""), 90135);
        assert_eq!(connect_code(&format!("jdbc:h2:mem:set_exclusive_url{mode}"), ""), 90135);
    }
}

#[test]
fn only_an_administrator_may_set_it_and_two_closes_the_other_sessions() {
    let url = "jdbc:h2:mem:set_exclusive_admin";
    let a = JdbcConnection::connect(url, "sa", "").unwrap();
    let mut sa = a.create_statement();
    ok(&mut sa, "CREATE USER U PASSWORD 'x'");
    let u = JdbcConnection::connect(url, "U", "x").unwrap();
    let mut su = u.create_statement();
    for v in [1, 0] {
        assert_eq!(err(&mut su, &format!("SET EXCLUSIVE {v}")).0, 90040);
    }
    ok(&mut sa, "CREATE TABLE T(ID INT)");
    let c = JdbcConnection::connect(url, "sa", "").unwrap();
    let mut sc = c.create_statement();
    sc.execute_update("SET AUTOCOMMIT FALSE").unwrap();
    ok(&mut sc, "INSERT INTO T VALUES 1");
    ok(&mut sa, "SET EXCLUSIVE 2");
    // the others are closed and their open transaction rolled back (H2 answers 90121 where h2-rs answers the
    // closed session as ABORT_SESSION leaves it, 90067)
    assert_eq!(err(&mut su, "SELECT 1").0, 90067);
    assert_eq!(err(&mut sc, "SELECT 1").0, 90067);
    assert!(sa.execute("SELECT COUNT(*) FROM INFORMATION_SCHEMA.SESSIONS").unwrap());
    assert_eq!(sa.get_result_set().unwrap().get_string(0, 0).unwrap(), "1");
    assert!(sa.execute("SELECT COUNT(*) FROM T").unwrap());
    assert_eq!(sa.get_result_set().unwrap().get_string(0, 0).unwrap(), "0");
}

/// TestLob.testCommitOnExclusiveConnection: a file database opened with `;EXCLUSIVE=1`, a CLOB row inserted and
/// updated in a transaction, which commits.
#[test]
fn commit_on_an_exclusive_connection() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/lob;EXCLUSIVE=1", dir.path().display());
    let mut c = JdbcConnection::connect(&url, "sa", "").unwrap();
    let mut s = c.create_statement();
    ok(&mut s, "DROP TABLE IF EXISTS TEST");
    ok(&mut s, "CREATE TABLE TEST (COL INTEGER, LOB CLOB)");
    c.set_auto_commit(false).unwrap();
    ok(&mut s, &format!("INSERT INTO TEST (COL, LOB) VALUES (1, '{}')", "x".repeat(200)));
    ok(&mut s, "UPDATE TEST SET COL = 2");
    c.commit().unwrap();
    c.close().unwrap();
}
