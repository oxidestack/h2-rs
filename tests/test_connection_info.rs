//! `TestConnectionInfo` (H2 2.3.230 `org.h2.test.unit.TestConnectionInfo`), ported. `testImplicitRelativePath`,
//! `testConnectInitError` and `testConnectionInfo` are here (error codes and values as upstream asserts them; the
//! probes of the same URLs on tools/h2-2.3.230.jar answered 90011, 42001, 90031 and the INIT text with its escaped `;`
//! restored). `testName` builds `new ConnectionInfo("./test\\subDir")` and reads its canonical path
//! (`FileUtils.toRealPath` of a name with the other file separator), an object of H2's JDBC layer that h2-rs's
//! `ConnectionInfo` (the parts `Engine` reads) does not model: out of scope, see tests/upstream-methods.txt.

use h2database::engine::session::ConnectionInfo;
use h2database::jdbc::JdbcConnection;

fn error_code(url: &str) -> i32 {
    JdbcConnection::connect(url, "", "").err().unwrap_or_else(|| panic!("{url} must fail")).error_code
}

#[test]
fn test_implicit_relative_path() {
    // URL_RELATIVE_TO_CWD
    assert_eq!(error_code("jdbc:h2:testConnectionInfoRelative"), 90011);
    assert_eq!(error_code("jdbc:h2:data/testConnectionInfoRelative"), 90011);

    let dir = tempfile::tempdir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();
    JdbcConnection::connect("jdbc:h2:./data/testConnectionInfo", "", "").unwrap().close().unwrap();
    assert!(dir.path().join("data/testConnectionInfo.mv.db").exists());
}

#[test]
fn test_connect_init_error() {
    // SYNTAX_ERROR_2
    assert_eq!(error_code("jdbc:h2:mem:;init=error"), 42001);
    // IO_EXCEPTION_2
    assert_eq!(error_code("jdbc:h2:mem:;init=runscript from 'wrong.file'"), 90031);
}

#[test]
fn test_connection_info() {
    let ci = ConnectionInfo::parse(
        r"jdbc:h2:mem:testConnectionInfo;ACCESS_MODE_DATA=rws;INIT=CREATE this...\;INSERT that...;IFEXISTS=TRUE",
    )
    .unwrap();
    assert_eq!(ci.get_url(), "jdbc:h2:mem:testConnectionInfo");
    assert_eq!(ci.get_property("ACCESS_MODE_DATA", ""), "rws");
    assert_eq!(ci.get_property("INIT", ""), "CREATE this...;INSERT that...");
    assert_eq!(ci.get_property("IFEXISTS", ""), "TRUE");
    assert_eq!(ci.get_property("CACHE_TYPE", "undefined"), "undefined");
}
