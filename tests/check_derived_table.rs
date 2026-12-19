//! A check constraint whose subquery reads a derived table: H2 stores and renders it
//! (`DerivedTable.getSQL`: the inner query's plan SQL, indented, then the alias and any derived column list), and
//! the tables in the derived table's FROM keep their own dependencies (`QueryExpressionTable.addDependencies`): a
//! table read there cannot be dropped, nor a table that table's own expressions read; a view or a subquery in the
//! derived table's WHERE does not count. Every expected answer here was taken from H2 2.3.230
//! (tools/h2-2.3.230.jar).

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

fn rows(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    let cols = rs.columns().len();
    (0..rs.row_count())
        .map(|r| (0..cols).map(|c| rs.get_string(r, c).unwrap_or_default()).collect::<Vec<_>>().join(" | "))
        .collect()
}

fn check_clauses(st: &mut JdbcStatement) -> Vec<String> {
    rows(st, "SELECT CONSTRAINT_NAME, CHECK_CLAUSE FROM INFORMATION_SCHEMA.CHECK_CONSTRAINTS ORDER BY 2")
}

fn tables(st: &mut JdbcStatement) -> Vec<String> {
    rows(st, "SELECT TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1")
}

#[test]
fn a_check_over_a_derived_table_is_stored_and_keeps_its_table() {
    let c = conn("check_derived_basic");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE TABLE B(Y INT CHECK Y < (SELECT MAX(X) FROM (SELECT X FROM A) T))");
    let clause =
        "\"Y\" < (SELECT\n    MAX(\"X\")\nFROM (\n    SELECT\n        \"X\"\n    FROM \"PUBLIC\".\"A\"\n) \"T\")";
    assert_eq!(check_clauses(&mut st), [format!("CONSTRAINT_4 | {clause}")]);
    let script = rows(&mut st, "SCRIPT NODATA NOPASSWORDS NOSETTINGS");
    assert_eq!(
        script.last().unwrap(),
        &format!("ALTER TABLE \"PUBLIC\".\"B\" ADD CONSTRAINT \"PUBLIC\".\"CONSTRAINT_4\" CHECK({clause}) NOCHECK;")
    );
    cannot_drop(&mut st, "DROP TABLE A", "PUBLIC.A", "PUBLIC.B");
    // the check runs: MAX over an empty table is NULL, so anything passes until A has rows
    ok(&mut st, "INSERT INTO B VALUES 1");
    ok(&mut st, "INSERT INTO A VALUES 5");
    ok(&mut st, "INSERT INTO B VALUES 1");
    let e = st.execute_update("INSERT INTO B VALUES 7").unwrap_err();
    assert_eq!(e.error_code, 23513, "{}", e.message());
    ok(&mut st, "DROP TABLE B, A");
    assert!(tables(&mut st).is_empty());
}

#[test]
fn derived_aliases_column_lists_nesting_and_unions_render_as_h2_does() {
    let c = conn("check_derived_render");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE TABLE A2(X INT)");
    ok(&mut st, "CREATE TABLE B(Y INT CHECK Y < (SELECT MAX(X) FROM (SELECT X FROM A)))");
    ok(&mut st, "CREATE TABLE B2(Y INT CHECK Y < (SELECT MAX(Z) FROM (SELECT X FROM A) T(Z)))");
    ok(
        &mut st,
        "CREATE TABLE B3(Y INT, CONSTRAINT K3 CHECK (Y < (SELECT COUNT(*) FROM (SELECT X FROM A) AS T WHERE T.X > Y)))",
    );
    ok(
        &mut st,
        "CREATE TABLE B4(Y INT, CONSTRAINT K4 CHECK Y < (SELECT MAX(X) FROM \
         (SELECT X FROM (SELECT X FROM PUBLIC.A WHERE X > 0) U) T))",
    );
    ok(
        &mut st,
        "CREATE TABLE B5(Y INT, CONSTRAINT K5 CHECK Y < (SELECT MAX(X) FROM (SELECT X FROM A UNION SELECT X FROM A2) T))",
    );
    let derived_a = "FROM (\n    SELECT\n        \"X\"\n    FROM \"PUBLIC\".\"A\"\n)";
    assert_eq!(
        check_clauses(&mut st),
        [
            format!("K3 | \"Y\" < (SELECT\n    COUNT(*)\n{derived_a} \"T\"\nWHERE \"T\".\"X\" > \"Y\")"),
            "K5 | \"Y\" < (SELECT\n    MAX(\"X\")\nFROM (\n    (SELECT\n        \"X\"\n    FROM \"PUBLIC\".\"A\")\n    UNION\n    \
             (SELECT\n        \"X\"\n    FROM \"PUBLIC\".\"A2\")\n) \"T\")"
                .to_string(),
            format!("CONSTRAINT_4 | \"Y\" < (SELECT\n    MAX(\"X\")\n{derived_a} \"_0\")"),
            "K4 | \"Y\" < (SELECT\n    MAX(\"X\")\nFROM (\n    SELECT\n        \"X\"\n    FROM (\n        SELECT\n            \
             \"X\"\n        FROM \"PUBLIC\".\"A\"\n        WHERE \"X\" > 0\n    ) \"U\"\n) \"T\")"
                .to_string(),
            format!("CONSTRAINT_8 | \"Y\" < (SELECT\n    MAX(\"Z\")\n{derived_a} \"T\"(\"Z\"))"),
        ]
    );
    cannot_drop(&mut st, "DROP TABLE A2", "PUBLIC.A2", "PUBLIC.B5");
}

#[test]
fn tables_a_derived_table_reads_bring_their_own_dependencies() {
    let c = conn("check_derived_transitive");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE TABLE C(Z INT CHECK Z < (SELECT MAX(X) FROM A))");
    ok(&mut st, "CREATE TABLE B(Y INT CHECK Y < (SELECT MAX(Z) FROM (SELECT Z FROM C) T))");
    // B reads C through a derived table, so A, which C's check reads, is B's dependency as well; a plain subquery
    // over C would leave A to C alone (drop_dependent_table.rs, only_direct_reads_count_between_tables)
    cannot_drop(&mut st, "DROP TABLE A", "PUBLIC.A", "PUBLIC.B");
    cannot_drop(&mut st, "DROP TABLE C", "PUBLIC.C", "PUBLIC.B");
}

#[test]
fn views_and_where_subqueries_inside_a_derived_table_are_not_dependencies() {
    let c = conn("check_derived_not_deps");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE TABLE D(W INT)");
    ok(
        &mut st,
        "CREATE TABLE B(Y INT CHECK Y < (SELECT MAX(X) FROM (SELECT X FROM A WHERE X IN (SELECT W FROM D)) T))",
    );
    ok(&mut st, "DROP TABLE D");
    assert_eq!(tables(&mut st), ["A", "B"]);

    let c = conn("check_derived_view");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE VIEW V AS SELECT X FROM A");
    ok(&mut st, "CREATE TABLE B(Y INT CHECK Y < (SELECT MAX(X) FROM (SELECT X FROM V) T))");
    ok(&mut st, "DROP VIEW V");
    ok(&mut st, "DROP TABLE A");
    assert_eq!(tables(&mut st), ["B"]);
}

#[test]
fn subqueries_and_subquery_predicates_render_as_h2_does() {
    // Subquery.getUnenclosedSQL appends the plan SQL as is; PredicateWithSubquery (EXISTS, UNIQUE, IN) indents it
    // without a line break; ConditionInQuery's plan reads SELECT DISTINCT
    let c = conn("check_derived_predicates");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE TABLE B(Y INT, CONSTRAINT K1 CHECK Y < (SELECT MAX(X) FROM A))");
    ok(&mut st, "CREATE TABLE B2(Y INT, CONSTRAINT K2 CHECK EXISTS(SELECT 1 FROM A WHERE X = Y))");
    ok(&mut st, "CREATE TABLE B3(Y INT, CONSTRAINT K3 CHECK UNIQUE(SELECT X FROM A WHERE X = Y))");
    ok(&mut st, "CREATE TABLE B4(Y INT, CONSTRAINT K4 CHECK Y NOT IN(SELECT X FROM A))");
    ok(
        &mut st,
        "CREATE TABLE B5(Y INT, CONSTRAINT K5 CHECK Y < (SELECT MAX(X) FROM (SELECT X FROM A WHERE X IN (SELECT X FROM A)) T))",
    );
    assert_eq!(
        rows(&mut st, "SELECT CONSTRAINT_NAME, CHECK_CLAUSE FROM INFORMATION_SCHEMA.CHECK_CONSTRAINTS ORDER BY 1"),
        [
            "K1 | \"Y\" < (SELECT\n    MAX(\"X\")\nFROM \"PUBLIC\".\"A\")",
            "K2 | EXISTS(    SELECT\n        1\n    FROM \"PUBLIC\".\"A\"\n    WHERE \"X\" = \"Y\")",
            "K3 | UNIQUE(    SELECT\n        \"X\"\n    FROM \"PUBLIC\".\"A\"\n    WHERE \"X\" = \"Y\")",
            "K4 | \"Y\" NOT IN(    SELECT DISTINCT\n        \"X\"\n    FROM \"PUBLIC\".\"A\")",
            "K5 | \"Y\" < (SELECT\n    MAX(\"X\")\nFROM (\n    SELECT\n        \"X\"\n    FROM \"PUBLIC\".\"A\"\n    WHERE \"X\" \
             IN(    SELECT DISTINCT\n            \"X\"\n        FROM \"PUBLIC\".\"A\")\n) \"T\")",
        ]
    );
}
