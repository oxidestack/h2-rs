//! `INFORMATION_SCHEMA.TABLES` and the views over a table's parts list a session's `LOCAL TEMPORARY` tables, to that
//! session only (`Schema.getAllTablesAndViews(session)` adds `session.getLocalTempTables()`), as H2 2.3.230 answers
//! (checked against tools/h2-2.3.230.jar): `TABLE_TYPE` and `STORAGE_TYPE` are `LOCAL TEMPORARY`, `COMMIT_ACTION`
//! is `PRESERVE`, `ROW_COUNT_ESTIMATE` the rows. `LAST_MODIFICATION` is not tracked by h2-rs and is left out of the comparison.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn rows(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    let n = rs.columns().len();
    (0..rs.row_count())
        .map(|r| (0..n).map(|c| rs.get_string(r, c).unwrap_or_else(|| "null".into())).collect::<Vec<_>>().join("|"))
        .collect()
}

const TABLES: &str = "SELECT TABLE_CATALOG, TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE, IS_INSERTABLE_INTO, COMMIT_ACTION, \
    STORAGE_TYPE, REMARKS, TABLE_CLASS, ROW_COUNT_ESTIMATE FROM INFORMATION_SCHEMA.TABLES \
    WHERE TABLE_SCHEMA <> 'INFORMATION_SCHEMA' ORDER BY TABLE_SCHEMA, TABLE_NAME";

#[test]
fn tables_lists_the_own_local_temporary_tables_only() {
    let a = JdbcConnection::connect("jdbc:h2:mem:is_local_temp", "sa", "").unwrap();
    let mut b = JdbcConnection::connect("jdbc:h2:mem:is_local_temp", "sa", "").unwrap();
    let (mut sa, mut sb) = (a.create_statement(), b.create_statement());
    ok(&mut sa, "CREATE LOCAL TEMPORARY TABLE C(ID INT)");
    ok(&mut sa, "INSERT INTO C VALUES 1, 2");
    ok(&mut sa, "CREATE GLOBAL TEMPORARY TABLE G(ID INT)");
    ok(&mut sb, "CREATE LOCAL TEMPORARY TABLE C2(ID INT)");
    assert_eq!(
        rows(&mut sa, TABLES),
        [
            "IS_LOCAL_TEMP|PUBLIC|C|LOCAL TEMPORARY|YES|PRESERVE|LOCAL TEMPORARY|null|org.h2.mvstore.db.MVTable|2",
            "IS_LOCAL_TEMP|PUBLIC|G|GLOBAL TEMPORARY|YES|PRESERVE|GLOBAL TEMPORARY|null|org.h2.mvstore.db.MVTable|0",
        ]
    );
    assert_eq!(
        rows(&mut sb, TABLES),
        [
            "IS_LOCAL_TEMP|PUBLIC|C2|LOCAL TEMPORARY|YES|PRESERVE|LOCAL TEMPORARY|null|org.h2.mvstore.db.MVTable|0",
            "IS_LOCAL_TEMP|PUBLIC|G|GLOBAL TEMPORARY|YES|PRESERVE|GLOBAL TEMPORARY|null|org.h2.mvstore.db.MVTable|0",
        ]
    );
    assert_eq!(
        rows(
            &mut sa,
            "SELECT TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_TYPE = 'LOCAL TEMPORARY' ORDER BY 1"
        ),
        ["C"]
    );
    assert_eq!(rows(&mut sa, "SELECT TABLE_NAME FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = 'C'"), ["C"]);
    // a closed session's tables are gone
    b.close().unwrap();
    let c = JdbcConnection::connect("jdbc:h2:mem:is_local_temp", "sa", "").unwrap();
    let mut sc = c.create_statement();
    assert_eq!(
        rows(&mut sc, "SELECT TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_TYPE = 'LOCAL TEMPORARY'"),
        Vec::<String>::new()
    );
}

#[test]
fn views_over_a_table_list_the_local_temporary_ones_in_other_schemas_too() {
    let c = JdbcConnection::connect("jdbc:h2:mem:is_local_temp2", "sa", "").unwrap();
    let mut s = c.create_statement();
    ok(&mut s, "CREATE SCHEMA S1");
    ok(&mut s, "CREATE TABLE PUBLIC.B(ID INT)");
    ok(&mut s, "CREATE LOCAL TEMPORARY TABLE S1.Z(ID INT)");
    ok(&mut s, "CREATE LOCAL TEMPORARY TABLE ZZ(ID INT PRIMARY KEY, X INT UNIQUE)");
    assert_eq!(
        rows(
            &mut s,
            "SELECT TABLE_SCHEMA||'.'||TABLE_NAME||' '||TABLE_TYPE FROM INFORMATION_SCHEMA.TABLES \
             WHERE TABLE_SCHEMA <> 'INFORMATION_SCHEMA' ORDER BY 1"
        ),
        ["PUBLIC.B BASE TABLE", "PUBLIC.ZZ LOCAL TEMPORARY", "S1.Z LOCAL TEMPORARY"]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT TABLE_SCHEMA||'.'||TABLE_NAME FROM INFORMATION_SCHEMA.COLUMNS \
             WHERE TABLE_SCHEMA <> 'INFORMATION_SCHEMA' ORDER BY 1"
        ),
        ["PUBLIC.B", "PUBLIC.ZZ", "PUBLIC.ZZ", "S1.Z"]
    );
    assert_eq!(
        rows(
            &mut s,
            "SELECT TABLE_NAME||'.'||CONSTRAINT_TYPE FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS \
             WHERE TABLE_SCHEMA <> 'INFORMATION_SCHEMA' ORDER BY 1"
        ),
        ["ZZ.PRIMARY KEY", "ZZ.UNIQUE"]
    );
}
