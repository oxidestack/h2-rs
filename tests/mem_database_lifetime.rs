//! A named in-memory database ends with its last session, as H2 2.3.230's default `DB_CLOSE_DELAY 0` has it
//!: reconnecting finds an empty database with default settings. `DB_CLOSE_DELAY=-1` in the first
//! URL (or `SET DB_CLOSE_DELAY -1`) keeps it for the process, until `SET DB_CLOSE_DELAY 0` and the close of the last
//! session. The expected answers are the transcript of `memreopen` in tests/fixtures/tcp/TcpDriver.java run against
//! H2's own TCP server (`tests/tcp_server.rs` pins the same over h2-rs's), repeated against embedded H2 2.3.230.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn run(st: &mut JdbcStatement, sql: &str) -> String {
    match st.execute(sql) {
        Err(e) => format!("ERR {}", e.error_code),
        Ok(false) => "ok".into(),
        Ok(true) => {
            let rs = st.get_result_set().unwrap();
            (0..rs.row_count())
                .map(|r| rs.get_string(r, 0).unwrap_or_else(|| "null".into()))
                .collect::<Vec<_>>()
                .join(",")
        }
    }
}

fn open(name: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "sa", "").unwrap()
}

#[test]
fn a_named_memory_database_ends_with_its_last_session() {
    let mut c = open("life_m1");
    let mut st = c.create_statement();
    assert_eq!(run(&mut st, "CREATE TABLE T(ID INT)"), "ok");
    assert_eq!(run(&mut st, "SET IGNORECASE TRUE"), "ok");
    c.close().unwrap();
    let c = open("life_m1");
    let mut st = c.create_statement();
    assert_eq!(run(&mut st, "SELECT COUNT(*) FROM T"), "ERR 42104");
    assert_eq!(
        run(&mut st, "SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'IGNORECASE'"),
        ""
    );
}

#[test]
fn db_close_delay_in_the_url_keeps_the_database_until_it_is_set_to_zero() {
    let mut c = JdbcConnection::connect("jdbc:h2:mem:life_m2;DB_CLOSE_DELAY=-1", "sa", "").unwrap();
    let mut st = c.create_statement();
    assert_eq!(run(&mut st, "CREATE TABLE T(ID INT)"), "ok");
    assert_eq!(run(&mut st, "INSERT INTO T VALUES 1"), "ok");
    c.close().unwrap();
    let mut c = open("life_m2");
    let mut st = c.create_statement();
    assert_eq!(run(&mut st, "SELECT COUNT(*) FROM T"), "1");
    assert_eq!(run(&mut st, "SET DB_CLOSE_DELAY 0"), "ok");
    c.close().unwrap();
    let mut c = open("life_m2");
    let mut st = c.create_statement();
    assert_eq!(run(&mut st, "SELECT COUNT(*) FROM T"), "ERR 42104");
    // a second session keeps the database open meanwhile
    let mut d = open("life_m2");
    c.close().unwrap();
    let mut sd = d.create_statement();
    assert_eq!(run(&mut sd, "CREATE TABLE U(ID INT)"), "ok");
    assert_eq!(run(&mut sd, "SELECT COUNT(*) FROM U"), "0");
    d.close().unwrap();
    let c = open("life_m2");
    let mut st = c.create_statement();
    assert_eq!(run(&mut st, "SELECT COUNT(*) FROM U"), "ERR 42104");
}

#[test]
fn set_db_close_delay_minus_one_keeps_a_database_that_was_opened_without_it() {
    let mut c = open("life_m3");
    let mut st = c.create_statement();
    assert_eq!(run(&mut st, "CREATE TABLE T(ID INT)"), "ok");
    assert_eq!(run(&mut st, "SET DB_CLOSE_DELAY -1"), "ok");
    c.close().unwrap();
    let c = open("life_m3");
    let mut st = c.create_statement();
    assert_eq!(run(&mut st, "SELECT COUNT(*) FROM T"), "0");
}
