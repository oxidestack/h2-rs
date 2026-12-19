//! `CREATE LOCAL TEMPORARY TABLE`: `Session.addLocalTempTable` keeps the table in its own session,
//! outside the schema and the `SYS` meta map, and `SessionLocal.close` drops it. The script side is
//! `datatypes/row.sql` (tests/h2_scripts.rs).

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn rows(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    (0..rs.row_count()).map(|r| rs.get_string(r, 0).unwrap_or_else(|| "null".into())).collect()
}

fn error_code(st: &mut JdbcStatement, sql: &str) -> i32 {
    st.execute(sql).err().unwrap_or_else(|| panic!("{sql}: no error")).error_code
}

#[test]
fn a_local_temporary_table_belongs_to_its_session() {
    let mut a = JdbcConnection::connect("jdbc:h2:mem:local_temp_isolation", "", "").unwrap();
    let b = JdbcConnection::connect("jdbc:h2:mem:local_temp_isolation", "", "").unwrap();
    let (mut sa, mut sb) = (a.create_statement(), b.create_statement());
    ok(&mut sa, "CREATE LOCAL TEMPORARY TABLE TEST(ID INT PRIMARY KEY, V VARCHAR)");
    ok(&mut sa, "INSERT INTO TEST VALUES (1, 'a'), (2, 'b')");
    ok(&mut sa, "CREATE INDEX IDX_V ON TEST(V)");
    assert_eq!(rows(&mut sa, "SELECT V FROM TEST ORDER BY ID"), ["a", "b"]);
    // 42104 TABLE_OR_VIEW_NOT_FOUND_DATABASE_EMPTY_1 (no table in any schema): the other session does not see it
    assert_eq!(error_code(&mut sb, "SELECT * FROM TEST"), 42104);
    // the same name is free there
    ok(&mut sb, "CREATE LOCAL TEMPORARY TABLE TEST(ID INT)");
    ok(&mut sb, "INSERT INTO TEST VALUES (7)");
    assert_eq!(rows(&mut sb, "SELECT ID FROM TEST"), ["7"]);
    assert_eq!(rows(&mut sa, "SELECT COUNT(*) FROM TEST"), ["2"]);
    // 42101 TABLE_OR_VIEW_ALREADY_EXISTS_1
    assert_eq!(error_code(&mut sa, "CREATE LOCAL TEMPORARY TABLE TEST(ID INT)"), 42101);
    // the session closes: its table is gone, the name is free for a persistent table
    a.close().unwrap();
    let c = JdbcConnection::connect("jdbc:h2:mem:local_temp_isolation", "", "").unwrap();
    let mut sc = c.create_statement();
    assert_eq!(error_code(&mut sc, "SELECT * FROM TEST"), 42104);
    ok(&mut sc, "CREATE TABLE TEST(ID INT)");
    assert_eq!(rows(&mut sc, "SELECT COUNT(*) FROM TEST"), ["0"]);
    ok(&mut sc, "DROP TABLE TEST");
    // DROP TABLE on one's own temporary table
    ok(&mut sb, "DROP TABLE TEST");
    assert_eq!(error_code(&mut sb, "SELECT * FROM TEST"), 42104);
}

#[test]
fn a_local_temporary_table_leaves_no_trace_in_the_file() {
    let dir = std::env::temp_dir().join(format!("h2rs-local-temp-{}", std::process::id()));
    let url = format!("jdbc:h2:{}/db", dir.display());
    {
        let mut c = JdbcConnection::connect(&url, "sa", "sa").unwrap();
        let mut st = c.create_statement();
        ok(&mut st, "CREATE LOCAL TEMPORARY TABLE TEMP_ONE(ID INT PRIMARY KEY, V INT UNIQUE)");
        ok(&mut st, "INSERT INTO TEMP_ONE VALUES (1, 1)");
        ok(&mut st, "CREATE TABLE KEPT(ID INT)");
        let script = rows(&mut st, "SCRIPT NODATA");
        assert!(script.iter().all(|l| !l.contains("TEMP_ONE")), "{script:?}");
        c.close().unwrap();
    }
    let c = JdbcConnection::connect(&url, "sa", "sa").unwrap();
    let mut st = c.create_statement();
    assert_eq!(error_code(&mut st, "SELECT * FROM TEMP_ONE"), 42102);
    ok(&mut st, "CREATE TABLE TEMP_ONE(ID INT)");
    assert_eq!(rows(&mut st, "SELECT COUNT(*) FROM KEPT"), ["0"]);
    drop(st);
    drop(c);
    let _ = std::fs::remove_dir_all(&dir);
}
