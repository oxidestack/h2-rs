//! `NOT PERSISTENT` tables: the maps of a table that keeps no data on disk are volatile
//! (`MVPrimaryIndex`, `MVSecondaryIndex`: `setVolatile(!table.isPersistData() || ...)`), so the rows are gone
//! when the database is reopened while the table stays. The script side is `testSimple.sql` (tests/h2_scripts.rs).

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn count(st: &mut JdbcStatement, table: &str) -> String {
    assert!(st.execute(&format!("SELECT COUNT(*) FROM {table}")).unwrap());
    st.get_result_set().unwrap().get_string(0, 0).unwrap()
}

#[test]
fn the_rows_of_a_not_persistent_table_are_gone_after_a_reopen() {
    let dir = std::env::temp_dir().join(format!("h2rs-not-persistent-{}", std::process::id()));
    let url = format!("jdbc:h2:{}/db", dir.display());
    {
        let mut c = JdbcConnection::connect(&url, "sa", "sa").unwrap();
        let mut st = c.create_statement();
        ok(&mut st, "CREATE MEMORY TABLE VOL(ID INT PRIMARY KEY, V INT) NOT PERSISTENT");
        ok(&mut st, "CREATE INDEX VOL_V ON VOL(V)");
        ok(&mut st, "CREATE MEMORY TABLE VOL2(ID INT) NOT PERSISTENT AS SELECT 1 FROM DUAL");
        ok(&mut st, "INSERT INTO VOL2 VALUES (1)");
        ok(&mut st, "CREATE CACHED TABLE KEPT(ID INT PRIMARY KEY, V INT)");
        ok(&mut st, "INSERT INTO VOL VALUES (1, 10), (2, 20)");
        ok(&mut st, "INSERT INTO KEPT VALUES (1, 10)");
        assert_eq!(count(&mut st, "VOL"), "2");
        c.close().unwrap();
    }
    {
        let c = JdbcConnection::connect(&url, "sa", "sa").unwrap();
        let mut st = c.create_statement();
        assert_eq!(count(&mut st, "VOL"), "0");
        assert_eq!(count(&mut st, "VOL2"), "0");
        assert_eq!(count(&mut st, "KEPT"), "1");
        // the table and its index still work
        ok(&mut st, "INSERT INTO VOL VALUES (3, 30)");
        assert_eq!(count(&mut st, "VOL WHERE V = 30"), "1");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn not_persistent_and_not_logged_are_read_after_a_temporary_table() {
    let c = JdbcConnection::connect("jdbc:h2:mem:not_persistent_temp", "", "").unwrap();
    let mut st = c.create_statement();
    ok(&mut st, "CREATE CACHED TEMP TABLE A(ID IDENTITY) NOT PERSISTENT");
    ok(&mut st, "CREATE TEMPORARY TABLE B(ID INT) NOT LOGGED");
    assert_eq!(st.execute("CREATE TEMPORARY TABLE C(ID INT) NOT FOO").err().unwrap().error_code, 42001);
    assert_eq!(count(&mut st, "A"), "0");
}
