//! `ACCESS_MODE_DATA=r`, `INIT`, `OPEN_NEW`, `SET RETENTION_TIME` and `SET MAX_LOG_SIZE`.
//! The error codes are the ones H2 2.3.230 answered in a probe over the same statements (tools/h2-2.3.230.jar).

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn code(st: &mut JdbcStatement, sql: &str) -> i32 {
    match st.execute(sql) {
        Ok(_) => 0,
        Err(e) => e.error_code,
    }
}

fn first(st: &mut JdbcStatement, sql: &str) -> String {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    rs.get_string(0, 0).unwrap_or_else(|| "null".into())
}

fn open_code(url: &str) -> i32 {
    JdbcConnection::connect(url, "", "").err().expect("the open must fail").error_code
}

#[test]
fn read_only_database_refuses_changes_with_90097() {
    let dir = tempfile::tempdir().unwrap();
    let url = |extra: &str| format!("jdbc:h2:{}/ro{extra}", dir.path().display());
    let mut c = JdbcConnection::connect(&url(""), "", "").unwrap();
    let mut s = c.create_statement();
    assert_eq!(code(&mut s, "create table test(id int primary key, name varchar)"), 0);
    assert_eq!(code(&mut s, "insert into test values(1, 'x')"), 0);
    // SET RETENTION_TIME / MAX_LOG_SIZE: a negative value is INVALID_VALUE_2 (90008)
    assert_eq!(code(&mut s, "set retention_time -1"), 90008);
    assert_eq!(code(&mut s, "set retention_time 0"), 0);
    assert_eq!(code(&mut s, "set max_log_size -1"), 90008);
    assert_eq!(code(&mut s, "set max_log_size 1"), 0);
    assert_eq!(first(&mut s, "select readonly()"), "FALSE");
    c.close().unwrap();

    let mut r = JdbcConnection::connect(&url(";ACCESS_MODE_DATA=r"), "", "").unwrap();
    let mut s = r.create_statement();
    assert_eq!(first(&mut s, "select readonly()"), "TRUE");
    assert_eq!(first(&mut s, "select name from test"), "x");
    for (sql, expected) in [
        ("update test set name='y'", 90097),
        ("insert into test values(2, 'z')", 90097),
        ("merge into test values(1, 'q')", 90097),
        ("alter table test add column z int", 90097),
        ("create index i on test(name)", 90097),
        ("truncate table test", 90097),
        ("create schema sc", 90097),
        ("create role r", 90097),
        ("create sequence if not exists sq", 90097),
        ("create view v as select 1", 90097),
        ("grant all on test to public", 90097),
        ("create table t2(id int)", 90097),
        ("drop table test", 90097),
        // nothing to write
        ("drop table if exists nonex", 0),
        ("create table if not exists test(id int)", 0),
        ("set retention_time 5", 0),
        ("analyze", 0),
        ("comment on table test is 'x'", 0),
        ("create local temporary table tt(id int)", 0),
        // a change of a local temporary table is refused too (User.hasTableRight)
        ("insert into tt values(1)", 90097),
    ] {
        let got = s.execute(sql).err();
        assert_eq!(got.as_ref().map_or(0, |e| e.error_code), expected, "{sql}: {:?}", got.map(|e| e.message()));
    }
    r.close().unwrap();
    // the data are as they were
    let mut c = JdbcConnection::connect(&url(""), "", "").unwrap();
    let mut s = c.create_statement();
    assert_eq!(first(&mut s, "select count(*) from test"), "1");
    assert_eq!(first(&mut s, "select name from test"), "x");
    c.close().unwrap();
}

#[test]
fn read_only_database_without_a_file_is_an_io_exception() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(open_code(&format!("jdbc:h2:{}/nonexist;ACCESS_MODE_DATA=r", dir.path().display())), 90028);
}

#[test]
fn open_new_of_an_open_file_is_database_already_open() {
    let dir = tempfile::tempdir().unwrap();
    let url = |extra: &str| format!("jdbc:h2:{}/ro{extra}", dir.path().display());
    let _first = JdbcConnection::connect(&url(""), "", "").unwrap();
    for extra in [";ACCESS_MODE_DATA=r;OPEN_NEW=TRUE", ";OPEN_NEW=TRUE"] {
        assert_eq!(open_code(&url(extra)), 90020, "{extra}");
    }
}

#[test]
fn init_runs_after_the_session_opens() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().display();
    let mut c = JdbcConnection::connect(
        &format!("jdbc:h2:{base}/ini;INIT=create table a(x int)\\;insert into a values(7)"),
        "",
        "",
    )
    .unwrap();
    let mut s = c.create_statement();
    assert_eq!(first(&mut s, "select x from a"), "7");
    c.close().unwrap();
    // a failing INIT closes the session and fails the open (42001), unless IGNORE_UNKNOWN_SETTINGS
    assert_eq!(open_code(&format!("jdbc:h2:{base}/ini2;INIT=bogus statement")), 42001);
    JdbcConnection::connect(&format!("jdbc:h2:{base}/ini3;IGNORE_UNKNOWN_SETTINGS=TRUE;INIT=bogus statement"), "", "")
        .unwrap()
        .close()
        .unwrap();
}
