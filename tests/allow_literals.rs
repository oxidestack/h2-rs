//! `SET ALLOW_LITERALS` (`Set.update` ALLOW_LITERALS, `ParserBase.checkLiterals`), as H2 2.3.230 answers it (checked
//! against tools/h2-2.3.230.jar): NONE refuses every literal of a statement (90116), NUMBERS the string and binary
//! ones; the keywords ALL, NONE and NUMBERS and `?` stay usable; a number is 0..=2 (90008); the setting is stored.
//! TestMetaData.testAllowLiteralsNone sets NONE and reads the metadata.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn code(st: &mut JdbcStatement, sql: &str) -> i32 {
    match st.execute(sql) {
        Ok(_) => 0,
        Err(e) => e.error_code,
    }
}

fn setting(st: &mut JdbcStatement) -> String {
    assert!(st.execute("SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'ALLOW_LITERALS'").unwrap());
    let rs = st.get_result_set().unwrap();
    if rs.row_count() == 0 { "none".into() } else { rs.get_string(0, 0).unwrap() }
}

#[test]
fn literals_are_refused_as_h2_refuses_them() {
    let c = JdbcConnection::connect("jdbc:h2:mem:allow_literals", "sa", "").unwrap();
    let mut st = c.create_statement();
    assert_eq!(code(&mut st, "SET ALLOW_LITERALS NONE"), 0);
    for sql in ["select 1", "select 'x'", "select X'ab'", "select 5"] {
        assert_eq!(code(&mut st, sql), 90116, "{sql}");
    }
    assert_eq!(code(&mut st, "SET ALLOW_LITERALS NUMBERS"), 0);
    assert_eq!(code(&mut st, "select 1"), 0);
    assert_eq!(code(&mut st, "select 'x'"), 90116);
    assert_eq!(code(&mut st, "select X'ab'"), 90116);
    // the number is a literal too
    assert_eq!(code(&mut st, "SET ALLOW_LITERALS 3"), 90008);
    assert_eq!(code(&mut st, "SET ALLOW_LITERALS -1"), 90008);
    let e = st.execute("SET ALLOW_LITERALS 3").unwrap_err();
    assert!(e.message().contains("Invalid value \"3\" for parameter \"ALLOW_LITERALS\""), "{}", e.message());
    let e = st.execute("SET ALLOW_LITERALS -1").unwrap_err();
    assert!(e.message().contains("Invalid value \"-1\" for parameter \"non-negative integer\""), "{}", e.message());
    assert_eq!(code(&mut st, "set allow_literals = all"), 0);
    assert_eq!(code(&mut st, "select 'x'"), 0);
    assert_eq!(setting(&mut st), "2");
    assert_eq!(code(&mut st, "SET ALLOW_LITERALS 0"), 0);
    assert_eq!(code(&mut st, "SET ALLOW_LITERALS 2"), 90116);
    assert_eq!(code(&mut st, "set allow_literals to all"), 0);
}

#[test]
fn the_setting_is_stored_and_kept_across_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/lit", dir.path().display());
    let mut c = JdbcConnection::connect(&url, "sa", "").unwrap();
    let mut st = c.create_statement();
    assert_eq!(code(&mut st, "CREATE TABLE T(ID INT DEFAULT 7, S VARCHAR DEFAULT 'a')"), 0);
    assert_eq!(code(&mut st, "SET ALLOW_LITERALS NUMBERS"), 0);
    c.close().unwrap();
    // the database starts with every literal allowed: the stored SQL (the default 'a') is read back
    let c = JdbcConnection::connect(&url, "sa", "").unwrap();
    let mut st = c.create_statement();
    assert_eq!(code(&mut st, "select 'x'"), 90116);
    assert_eq!(code(&mut st, "select 1"), 0);
    assert_eq!(code(&mut st, "SET ALLOW_LITERALS ALL"), 0);
    assert_eq!(setting(&mut st), "2");
}

#[test]
fn url_settings_and_init_run_with_literals_allowed() {
    // TestSQLInjection reopens a file database whose ALLOW_LITERALS is NONE with TestBase's `;LOCK_TIMEOUT=50`:
    // Engine.createSession runs those `SET` statements with the session's allowLiterals on (H2 2.3.230 opens it)
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/lit2", dir.path().display());
    let mut c = JdbcConnection::connect(&url, "sa", "").unwrap();
    let mut st = c.create_statement();
    assert_eq!(code(&mut st, "SET ALLOW_LITERALS NONE"), 0);
    c.close().unwrap();
    let c = JdbcConnection::connect(&format!("{url};LOCK_TIMEOUT=50;INIT=SET MAX_MEMORY_ROWS 5"), "sa", "").unwrap();
    let mut st = c.create_statement();
    // afterwards the session refuses literals again
    assert_eq!(code(&mut st, "select 1"), 90116);
    assert_eq!(code(&mut st, "SET LOCK_TIMEOUT 50"), 90116);
}
