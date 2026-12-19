//! Two answers TestMetaData reads, as H2 2.3.230 gives them (checked against tools/h2-2.3.230.jar):
//! `CREATE TEMP TABLE` and `CREATE TEMPORARY TABLE` make a GLOBAL TEMPORARY table (only `LOCAL TEMPORARY` is
//! local), and `java.lang.System.getProperty(java.lang.String)` / `exit` are aliasable statics.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn rows(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    (0..rs.row_count()).map(|r| rs.get_string(r, 0).unwrap_or_else(|| "null".into())).collect()
}

#[test]
fn temp_and_temporary_tables_are_global_temporary() {
    let c = JdbcConnection::connect("jdbc:h2:mem:temp_is_global", "sa", "").unwrap();
    let mut st = c.create_statement();
    for sql in ["CREATE TEMP TABLE A(ID INT)", "CREATE TEMPORARY TABLE B(ID INT)"] {
        st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    }
    assert_eq!(
        rows(&mut st, "SELECT TABLE_NAME||' '||TABLE_TYPE||' '||STORAGE_TYPE FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_NAME IN ('A','B') ORDER BY 1"),
        ["A GLOBAL TEMPORARY GLOBAL TEMPORARY", "B GLOBAL TEMPORARY GLOBAL TEMPORARY"]
    );
}

#[test]
fn system_get_property_and_exit_can_be_aliased() {
    let c = JdbcConnection::connect("jdbc:h2:mem:system_alias", "sa", "").unwrap();
    let mut st = c.create_statement();
    for sql in [
        "CREATE ALIAS PROP FOR 'java.lang.System.getProperty(java.lang.String)'",
        "CREATE ALIAS EXIT FOR 'java.lang.System.exit'",
        "CREATE ALIAS GP FOR 'java.lang.System.getProperty'",
    ] {
        st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    }
    assert_eq!(rows(&mut st, "SELECT PROP('file.separator')"), ["/"]);
    assert_eq!(rows(&mut st, "SELECT PROP('no.such.prop') IS NULL"), ["TRUE"]);
    assert_eq!(
        rows(&mut st, "SELECT ROUTINE_NAME || ' ' || EXTERNAL_NAME FROM INFORMATION_SCHEMA.ROUTINES WHERE ROUTINE_NAME IN ('EXIT', 'PROP') ORDER BY 1"),
        ["EXIT java.lang.System.exit", "PROP java.lang.System.getProperty(java.lang.String)"]
    );
}
