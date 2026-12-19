//! `CREATE GLOBAL TEMPORARY TABLE` / `DECLARE GLOBAL TEMPORARY TABLE`: a table of the schema that
//! every session sees, shows as temporary, has no `SYS` row (`Database.addMeta` skips temporary objects) and so is
//! gone when the database is reopened. The script side is `testScript.sql` (tests/h2_scripts.rs).

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn rows(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    (0..rs.row_count()).map(|r| rs.get_string(r, 0).unwrap_or_else(|| "null".into())).collect()
}

#[test]
fn a_global_temporary_table_is_shared_and_shows_as_temporary() {
    let a = JdbcConnection::connect("jdbc:h2:mem:global_temp_shared", "", "").unwrap();
    let b = JdbcConnection::connect("jdbc:h2:mem:global_temp_shared", "", "").unwrap();
    let (mut sa, mut sb) = (a.create_statement(), b.create_statement());
    ok(&mut sa, "DECLARE GLOBAL TEMPORARY TABLE TEST(ID INT PRIMARY KEY)");
    ok(&mut sa, "INSERT INTO TEST VALUES (1)");
    ok(&mut sa, "COMMIT");
    assert_eq!(rows(&mut sb, "SELECT ID FROM TEST"), ["1"]);
    // SESSION is the current schema while no schema of that name exists
    assert_eq!(rows(&mut sb, "SELECT ID FROM SESSION.TEST"), ["1"]);
    assert_eq!(
        rows(&mut sb, "SELECT TABLE_TYPE || ' ' || STORAGE_TYPE || ' ' || COMMIT_ACTION FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_NAME = 'TEST'"),
        ["GLOBAL TEMPORARY GLOBAL TEMPORARY PRESERVE"]
    );
    ok(&mut sb, "DROP TABLE TEST");
    assert_eq!(sa.execute("SELECT * FROM TEST").err().unwrap().error_code, 42104);
}

#[test]
fn a_global_temporary_table_is_gone_after_a_reopen() {
    let dir = std::env::temp_dir().join(format!("h2rs-global-temp-{}", std::process::id()));
    let url = format!("jdbc:h2:{}/db", dir.display());
    {
        let mut c = JdbcConnection::connect(&url, "sa", "sa").unwrap();
        let mut st = c.create_statement();
        // the last session closes the database, as it does for a file database of H2
        ok(&mut st, "SET DB_CLOSE_DELAY 0");
        ok(&mut st, "CREATE GLOBAL TEMPORARY TABLE GONE(ID INT PRIMARY KEY)");
        ok(&mut st, "CREATE TABLE KEPT(ID INT)");
        ok(&mut st, "INSERT INTO GONE VALUES (1)");
        c.close().unwrap();
    }
    {
        let c = JdbcConnection::connect(&url, "sa", "sa").unwrap();
        let mut st = c.create_statement();
        assert_eq!(st.execute("SELECT * FROM GONE").err().unwrap().error_code, 42102);
        assert_eq!(rows(&mut st, "SELECT COUNT(*) FROM KEPT"), ["0"]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
