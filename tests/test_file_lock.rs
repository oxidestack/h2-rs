//! `TestFileLock.testFsFileLock` (H2 2.3.230 `org.h2.test.unit.TestFileLock`): a database opened with
//! `FILE_LOCK=FS;OPEN_NEW=TRUE` cannot be opened a second time (90020, `DATABASE_ALREADY_OPEN_1`) while the first
//! connection is open. The expected code is the one tools/h2-2.3.230.jar answered in a probe.
//!
//! The other methods drive `org.h2.store.FileLock`'s `.lock` file protocol (`FILE`, `SOCKET`), which only
//! `AUTO_SERVER` or an explicit lock method selects; h2-rs has no such class (tests/upstream-methods.txt).

use h2database::jdbc::JdbcConnection;

#[test]
fn test_fs_file_lock() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/fileLock;FILE_LOCK=FS;OPEN_NEW=TRUE", dir.path().display());
    let mut conn = JdbcConnection::connect(&url, "", "").unwrap();
    let err = JdbcConnection::connect(&url, "", "").err().expect("the second open must fail");
    assert_eq!(err.error_code, 90020, "{}", err.message());
    assert!(err.message().contains("Database may be already in use"), "{}", err.message());
    conn.close().unwrap();
    // closed: the file is free again
    let mut again = JdbcConnection::connect(&url, "", "").unwrap();
    again.close().unwrap();
}
