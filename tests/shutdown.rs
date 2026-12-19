//! `SHUTDOWN` through the embedded API (keycloak-rs uses it): the database and every session of it close, other
//! sessions answer `CONNECTION_BROKEN_1` "session closed", and the file opens again with what was committed. The
//! networked side is `tests/tcp_server.rs` (`shutdown`, compared with H2 2.3.230's own server).

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn ids(st: &mut JdbcStatement) -> Vec<String> {
    assert!(st.execute("SELECT ID FROM T ORDER BY ID").unwrap());
    let rs = st.get_result_set().unwrap();
    (0..rs.row_count()).map(|r| rs.get_string(r, 0).unwrap()).collect()
}

#[test]
fn shutdown_closes_the_database_and_every_session_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/db", dir.path().display());
    let mut a = JdbcConnection::connect(&url, "sa", "sa").unwrap();
    let mut b = JdbcConnection::connect(&url, "sa", "sa").unwrap();
    let mut sa = a.create_statement();
    ok(&mut sa, "CREATE TABLE T(ID INT PRIMARY KEY)");
    ok(&mut sa, "INSERT INTO T VALUES (1)");
    b.set_auto_commit(false).unwrap();
    let mut sb = b.create_statement();
    ok(&mut sb, "INSERT INTO T VALUES (2)");
    a.set_auto_commit(false).unwrap();
    ok(&mut sa, "INSERT INTO T VALUES (3)");
    // SHUTDOWN commits this session's transaction, rolls back the other's
    ok(&mut sa, "SHUTDOWN");
    for st in [&mut sa, &mut sb] {
        let e = st.execute("SELECT 1").unwrap_err();
        assert_eq!(e.error_code, 90067, "{}", e.message());
    }
    a.close().unwrap();
    b.close().unwrap();

    let mut c = JdbcConnection::connect(&url, "sa", "sa").unwrap();
    let mut sc = c.create_statement();
    assert_eq!(ids(&mut sc), ["1", "3"]);
    c.set_auto_commit(false).unwrap();
    ok(&mut sc, "INSERT INTO T VALUES (4)");
    ok(&mut sc, "SHUTDOWN IMMEDIATELY");
    c.close().unwrap();

    let c = JdbcConnection::connect(&url, "sa", "sa").unwrap();
    assert_eq!(ids(&mut c.create_statement()), ["1", "3"]);
}

#[test]
fn a_named_memory_database_is_gone_after_shutdown() {
    let url = "jdbc:h2:mem:shutdown-embedded;DB_CLOSE_DELAY=-1";
    let mut a = JdbcConnection::connect(url, "sa", "").unwrap();
    ok(&mut a.create_statement(), "CREATE TABLE M(ID INT)");
    ok(&mut a.create_statement(), "SHUTDOWN");
    a.close().unwrap();
    let b = JdbcConnection::connect(url, "sa", "").unwrap();
    let e = b.create_statement().execute("SELECT * FROM M").unwrap_err();
    assert_eq!(e.error_code, 42104, "{}", e.message());
}
