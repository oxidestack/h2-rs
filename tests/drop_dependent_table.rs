//! `Database.removeSchemaObject` refuses to drop an object that a table depends on (`Database.getDependentTable`,
//! `Table.addDependencies`): a table, view or sequence that another table's column expressions or check constraints
//! read answers CANNOT_DROP_2 with both trace SQLs. Every expected answer here was taken from H2 2.3.230
//! (tools/h2-2.3.230.jar), including the objects a failed multi-object drop leaves behind.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn conn(name: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap()
}

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn cannot_drop(st: &mut JdbcStatement, sql: &str, object: &str, dependent: &str) {
    let e = st.execute_update(sql).expect_err(sql);
    assert_eq!(e.error_code, 90107, "{sql}: {}", e.message());
    assert_eq!(
        e.message(),
        format!("Cannot drop \"{object}\" because \"{dependent}\" depends on it; SQL statement:\n{sql} [90107-230]")
    );
}

fn tables(st: &mut JdbcStatement) -> Vec<String> {
    assert!(
        st.execute("SELECT TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1")
            .unwrap()
    );
    let rs = st.get_result_set().unwrap();
    (0..rs.row_count()).map(|r| rs.get_string(r, 0).unwrap()).collect()
}

#[test]
fn a_check_subquery_keeps_the_table_it_reads() {
    let c = conn("drop_dependent_check");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE COUNT(X INT)");
    ok(&mut st, "CREATE TABLE ITEMS(ID INT CHECK ID < SELECT MAX(X) FROM COUNT)");
    ok(&mut st, "CREATE TABLE X(I INT)");
    cannot_drop(&mut st, "DROP TABLE COUNT", "PUBLIC.COUNT", "PUBLIC.ITEMS");
    cannot_drop(&mut st, "DROP TABLE COUNT CASCADE", "PUBLIC.COUNT", "PUBLIC.ITEMS");
    // the tables go in the order named: X is gone when COUNT fails
    cannot_drop(&mut st, "DROP TABLE X, COUNT", "PUBLIC.COUNT", "PUBLIC.ITEMS");
    assert_eq!(tables(&mut st), ["COUNT", "ITEMS"]);
    ok(&mut st, "DROP TABLE ITEMS, COUNT");
    assert!(tables(&mut st).is_empty());
}

#[test]
fn defaults_on_update_and_exists_keep_what_they_read() {
    let c = conn("drop_dependent_columns");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE TABLE B(Y INT DEFAULT (SELECT MAX(X) FROM A))");
    cannot_drop(&mut st, "DROP TABLE A", "PUBLIC.A", "PUBLIC.B");
    ok(&mut st, "CREATE TABLE A5(X INT)");
    ok(&mut st, "CREATE TABLE B5(Y INT ON UPDATE (SELECT MAX(X) FROM A5))");
    cannot_drop(&mut st, "DROP TABLE A5", "PUBLIC.A5", "PUBLIC.B5");
    ok(&mut st, "CREATE TABLE A4(X INT)");
    ok(&mut st, "CREATE TABLE B4(Y INT, CHECK EXISTS(SELECT 1 FROM A4 WHERE X = Y))");
    cannot_drop(&mut st, "DROP TABLE A4", "PUBLIC.A4", "PUBLIC.B4");
    ok(&mut st, "CREATE SEQUENCE SQ");
    ok(&mut st, "CREATE TABLE B3(Y INT DEFAULT NEXT VALUE FOR SQ)");
    cannot_drop(&mut st, "DROP SEQUENCE SQ", "PUBLIC.SQ", "PUBLIC.B3");
}

#[test]
fn only_direct_reads_count_between_tables() {
    let c = conn("drop_dependent_chain");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE TABLE B(Y INT CHECK Y < (SELECT MAX(X) FROM A))");
    ok(&mut st, "CREATE TABLE C(Z INT CHECK Z < (SELECT MAX(Y) FROM B))");
    cannot_drop(&mut st, "DROP TABLE A", "PUBLIC.A", "PUBLIC.B");
    cannot_drop(&mut st, "DROP TABLE B, A", "PUBLIC.B", "PUBLIC.C");
    ok(&mut st, "DROP TABLE C, B, A");
}

#[test]
fn a_view_read_by_a_check_brings_its_tables_along() {
    let c = conn("drop_dependent_view");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE VIEW V AS SELECT * FROM A");
    ok(&mut st, "CREATE TABLE B(Y INT CHECK Y < (SELECT MAX(X) FROM V))");
    cannot_drop(&mut st, "DROP VIEW V", "PUBLIC.V", "PUBLIC.B");
    cannot_drop(&mut st, "DROP TABLE V", "PUBLIC.V", "PUBLIC.B");
    // RESTRICT's dependent-view check comes first and names plain names
    let e = st.execute_update("DROP TABLE A").unwrap_err();
    assert_eq!(e.message(), "Cannot drop \"A\" because \"V\" depends on it; SQL statement:\nDROP TABLE A [90107-230]");
    cannot_drop(&mut st, "DROP TABLE A CASCADE", "PUBLIC.A", "PUBLIC.B");
    assert_eq!(tables(&mut st), ["A", "B", "V"]);
    ok(&mut st, "DROP TABLE B");
    ok(&mut st, "DROP TABLE A CASCADE");
    assert!(tables(&mut st).is_empty());
}

#[test]
fn a_cascaded_view_drop_fails_after_its_parents_are_gone() {
    let c = conn("drop_dependent_cascade");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE VIEW V1 AS SELECT * FROM A");
    ok(&mut st, "CREATE VIEW V2 AS SELECT * FROM V1");
    ok(&mut st, "CREATE TABLE B(Y INT CHECK Y < (SELECT MAX(X) FROM V2))");
    cannot_drop(&mut st, "DROP TABLE A CASCADE", "PUBLIC.V2", "PUBLIC.B");
    assert_eq!(tables(&mut st), ["B", "V2"]);
}

#[test]
fn drop_schema_names_the_dependent_table_of_another_schema() {
    let c = conn("drop_dependent_schema");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE SCHEMA O");
    ok(&mut st, "CREATE TABLE O.A(X INT)");
    ok(&mut st, "CREATE TABLE B(Y INT CHECK Y < (SELECT MAX(X) FROM O.A))");
    cannot_drop(&mut st, "DROP TABLE O.A", "O.A", "PUBLIC.B");
    cannot_drop(&mut st, "DROP SCHEMA O CASCADE", "O.A", "PUBLIC.B");
    ok(&mut st, "DROP TABLE B");
    ok(&mut st, "DROP SCHEMA O CASCADE");
}
