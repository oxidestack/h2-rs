//! The skipped methods of `TestOpenClose` (H2 2.3.230 `org.h2.test.db.TestOpenClose`; the others run unmodified in
//! tests/h2_junit.rs). Inputs are the upstream ones; the expected values are what tools/h2-2.3.230.jar answered in a
//! probe (90020 with "Database may be already in use", 90048 with "Old database: ...db.data.db - please convert ...").
//!
//! `testReconnectFast` needs a `DatabaseEventListener` (a Java class named in the URL), and h2-rs's embedded API has
//! no listener seam; `testErrorMessageWrongSplit` needs the `split:` file system. See tests/upstream-methods.txt.

use h2database::jdbc::JdbcConnection;

/// `testErrorMessageLocked`: the second open with `FILE_LOCK=FS;OPEN_NEW=TRUE` is `DATABASE_ALREADY_OPEN_1`.
#[test]
fn test_error_message_locked() {
    let dir = tempfile::tempdir().unwrap();
    let base = format!("jdbc:h2:{}/openClose", dir.path().display());
    let mut conn = JdbcConnection::connect(&format!("{base};FILE_LOCK=FS"), "", "").unwrap();
    let err = JdbcConnection::connect(&format!("{base};FILE_LOCK=FS;OPEN_NEW=TRUE"), "", "")
        .err()
        .expect("the second open must fail");
    assert_eq!(err.error_code, 90020, "{}", err.message());
    assert!(err.message().contains("Database may be already in use"), "{}", err.message());
    conn.close().unwrap();
}

/// `test1_1`: an empty `db.data.db` (the 1.x file name) next to the database is `FILE_VERSION_ERROR_1`.
#[test]
fn test1_1() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("db.data.db");
    std::fs::File::create(&old).unwrap();
    let err = JdbcConnection::connect(&format!("jdbc:h2:{}/db", dir.path().display()), "", "")
        .err()
        .expect("an old-format file must fail the open");
    assert_eq!(err.error_code, 90048, "{}", err.message());
    assert!(err.message().contains("Old database: "), "{}", err.message());
    assert!(
        err.message().contains("db.data.db - please convert the database to a SQL script and re-create it."),
        "{}",
        err.message()
    );
}

/// h2-rs's own: the statements and the three connections of `testReconnectFast`, without its listener (which the
/// embedded API cannot take): the database file survives the closes and `SHUTDOWN` ends it.
#[test]
fn reconnect_fast_statements() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/openClose", dir.path().display());
    let mut conn = JdbcConnection::connect(&url, "", "").unwrap();
    let mut stat = conn.create_statement();
    stat.execute("CREATE TABLE TEST(ID IDENTITY, NAME VARCHAR)").unwrap();
    stat.execute("SET MAX_MEMORY_UNDO 100000").unwrap();
    stat.execute("CREATE INDEX IDXNAME ON TEST(NAME)").unwrap();
    stat.execute("INSERT INTO TEST SELECT X, X || ' Data' FROM SYSTEM_RANGE(1, 1000)").unwrap();
    stat.close();
    conn.close().unwrap();
    let mut conn = JdbcConnection::connect(&url, "", "").unwrap();
    let mut stat = conn.create_statement();
    let rs = stat.execute_query("SELECT * FROM SYSTEM_RANGE(1, 1)").unwrap();
    assert_eq!(rs.get_string(0, 0).unwrap(), "1");
    stat.close();
    conn.close().unwrap();
    let mut conn = JdbcConnection::connect(&url, "", "").unwrap();
    let mut stat = conn.create_statement();
    let rs = stat.execute_query("SELECT COUNT(*) FROM TEST").unwrap();
    assert_eq!(rs.get_string(0, 0).unwrap(), "1000");
    stat.execute_update("SHUTDOWN").unwrap();
    stat.close();
    conn.close().unwrap();
}

/// h2-rs's own: `SET MAX_MEMORY_UNDO` as H2 2.3.230 answered it: stored (and in `INFORMATION_SCHEMA.SETTINGS`), a
/// negative value is 90008, a user without admin rights gets 90040.
#[test]
fn max_memory_undo() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/undo", dir.path().display());
    let mut conn = JdbcConnection::connect(&url, "", "").unwrap();
    let mut stat = conn.create_statement();
    stat.execute("SET MAX_MEMORY_UNDO 100000").unwrap();
    assert_eq!(stat.execute("SET MAX_MEMORY_UNDO -1").unwrap_err().error_code, 90008);
    let rs = stat
        .execute_query("SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'MAX_MEMORY_UNDO'")
        .unwrap();
    assert_eq!(rs.get_string(0, 0).unwrap(), "100000");
    stat.execute("CREATE USER U PASSWORD 'p'").unwrap();
    let mut user = JdbcConnection::connect(&url, "U", "p").unwrap();
    assert_eq!(user.create_statement().execute("SET MAX_MEMORY_UNDO 5").unwrap_err().error_code, 90040);
    user.close().unwrap();
    conn.close().unwrap();
}
