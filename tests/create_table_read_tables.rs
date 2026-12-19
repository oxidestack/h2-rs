//! H2's parser resolves the tables that a CREATE TABLE's column expressions (DEFAULT, ON UPDATE, generated) and
//! check constraints read in their subqueries while it parses the statement (`Parser.readTableFilter`), before
//! `CreateTable.update` creates the table: a subquery on the table being created answers TABLE_OR_VIEW_NOT_FOUND_1
//! (`..._DATABASE_EMPTY_1` in an empty database), and a missing table wins over "already exists". Every expected answer
//! here was taken from H2 2.3.230 (tools/h2-2.3.230.jar).

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn conn(name: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap()
}

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn fails(st: &mut JdbcStatement, sql: &str, code: i32, text: &str) {
    let e = st.execute_update(sql).expect_err(sql);
    assert_eq!(e.error_code, code, "{sql}: {}", e.message());
    assert_eq!(e.message(), format!("{text}; SQL statement:\n{sql} [{code}-230]"));
}

fn not_found(st: &mut JdbcStatement, sql: &str, table: &str) {
    fails(st, sql, 42102, &format!("Table \"{table}\" not found"));
}

fn not_found_empty(st: &mut JdbcStatement, sql: &str, table: &str) {
    fails(st, sql, 42104, &format!("Table \"{table}\" not found (this database is empty)"));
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
fn a_subquery_on_the_table_being_created_in_an_empty_database() {
    let c = conn("create_read_tables_empty");
    let mut st = c.create_statement();
    for sql in [
        "CREATE TABLE S(X INT CHECK X < (SELECT COUNT(*) FROM S))",
        "CREATE TABLE S(X INT, CHECK X < (SELECT COUNT(*) FROM S))",
        "CREATE TABLE S(X INT, CONSTRAINT C CHECK (X < (SELECT COUNT(*) FROM S)))",
        "CREATE TABLE S(X INT DEFAULT (SELECT COUNT(*) FROM S))",
        "CREATE TABLE S(X INT ON UPDATE (SELECT COUNT(*) FROM S))",
        "CREATE TABLE S(X INT GENERATED ALWAYS AS ((SELECT COUNT(*) FROM S)))",
        "CREATE TABLE S(X INT CHECK EXISTS (SELECT 1 FROM S))",
        "CREATE TABLE PUBLIC.S(X INT CHECK X < (SELECT COUNT(*) FROM PUBLIC.S))",
    ] {
        not_found_empty(&mut st, sql, "S");
    }
    not_found_empty(&mut st, "CREATE TABLE S(X INT CHECK X < (SELECT COUNT(*) FROM NOPE))", "NOPE");
    fails(
        &mut st,
        "CREATE TABLE S(X INT CHECK X < (SELECT COUNT(*) FROM NOSCHEMA.T))",
        90079,
        "Schema \"NOSCHEMA\" not found",
    );
    assert!(tables(&mut st).is_empty());
    ok(&mut st, "CREATE TABLE S(X INT CHECK X < (SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES))");
    assert_eq!(tables(&mut st), ["S"]);
}

#[test]
fn a_subquery_on_the_table_being_created() {
    let c = conn("create_read_tables");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE Z(I INT)");
    not_found(&mut st, "CREATE TABLE S(X INT CHECK X < (SELECT COUNT(*) FROM S))", "S");
    not_found(&mut st, "CREATE TABLE S(X INT DEFAULT (SELECT COUNT(*) FROM NOPE))", "NOPE");
    not_found(&mut st, "CREATE TABLE IF NOT EXISTS T(X INT CHECK X < (SELECT COUNT(*) FROM T))", "T");
    not_found(&mut st, "CREATE TABLE S4(X INT CHECK X IN (SELECT X FROM S4))", "S4");
    // nested in another subquery, joined, with a generated column, with AS query
    not_found(&mut st, "CREATE TABLE S6(X INT CHECK X < (SELECT COUNT(*) FROM Z WHERE I IN (SELECT 1 FROM S6)))", "S6");
    not_found(&mut st, "CREATE TABLE S7(X INT CHECK X < (SELECT COUNT(*) FROM Z JOIN S7 ON TRUE))", "S7");
    not_found(&mut st, "CREATE TABLE S10(X INT, Y INT AS (X + 1), CHECK Y < (SELECT COUNT(*) FROM S10))", "S10");
    not_found(&mut st, "CREATE TABLE S12(X INT CHECK X < (SELECT COUNT(*) FROM S12)) AS SELECT 1", "S12");
    // the parser fails before CreateTable.update finds the table already there
    not_found(&mut st, "CREATE TABLE Z(I INT CHECK I < (SELECT COUNT(*) FROM NOPE))", "NOPE");
    fails(&mut st, "CREATE TABLE Z(I INT)", 42101, "Table \"Z\" already exists");
    assert_eq!(tables(&mut st), ["Z"]);
    // tables and views that exist, and a correlated column of the new table
    ok(&mut st, "CREATE VIEW V AS SELECT * FROM Z");
    ok(&mut st, "CREATE TABLE S8(X INT CHECK X < (SELECT COUNT(*) FROM V))");
    ok(&mut st, "CREATE TABLE S9(X INT CHECK X < (SELECT COUNT(*) FROM Z WHERE I = X))");
    assert_eq!(tables(&mut st), ["S8", "S9", "V", "Z"]);
}

#[test]
fn the_table_exists_already() {
    let c = conn("create_read_tables_exists");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE S(X INT)");
    ok(&mut st, "CREATE TABLE IF NOT EXISTS S(X INT CHECK X < (SELECT COUNT(*) FROM S))");
    fails(&mut st, "CREATE TABLE S(X INT CHECK X < (SELECT COUNT(*) FROM S))", 42101, "Table \"S\" already exists");
    not_found(&mut st, "CREATE TABLE IF NOT EXISTS S(X INT DEFAULT (SELECT COUNT(*) FROM NOPE))", "NOPE");
    ok(&mut st, "ALTER TABLE S ADD CHECK X < (SELECT COUNT(*) FROM S)");
}
