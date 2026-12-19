//! A check constraint or column default whose subquery has a WITH clause: H2 stores and renders
//! it (`Query.writeWithList`: each common table expression's name, column names and indented query SQL, then the
//! query; a CTE in a FROM gets its name as alias, a recursive CTE's reference to itself none), and the tables a CTE
//! reads keep their own dependencies as a derived table's do (`CTE` is a `QueryExpressionTable`). Every expected
//! answer here was taken from H2 2.3.230 (tools/h2-2.3.230.jar; probes in keycloak-rs
//! a private probe).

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

fn check_violation(st: &mut JdbcStatement, sql: &str, constraint: &str) {
    let e = st.execute_update(sql).expect_err(sql);
    assert_eq!(e.error_code, 23513, "{sql}: {}", e.message());
    assert_eq!(
        e.message(),
        format!("Check constraint violation: \"{constraint}: \"; SQL statement:\n{sql} [23513-230]")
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
fn a_check_with_a_cte_named_as_its_table_is_stored_and_runs() {
    let c = conn("check_with_ticket");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE S(X INT CHECK X < (WITH S AS (SELECT 1 X) SELECT COUNT(*) FROM S))");
    let clause =
        "\"X\" < (WITH \"S\"(\"X\") AS (\n    SELECT\n        1 AS \"X\"\n)\nSELECT\n    COUNT(*)\nFROM \"S\" \"S\")";
    assert_eq!(check_clauses(&mut st), [format!("CONSTRAINT_5 | {clause}")]);
    let script = rows(&mut st, "SCRIPT NODATA NOPASSWORDS NOSETTINGS");
    assert_eq!(
        script.last().unwrap(),
        &format!("ALTER TABLE \"PUBLIC\".\"S\" ADD CONSTRAINT \"PUBLIC\".\"CONSTRAINT_5\" CHECK({clause}) NOCHECK;")
    );
    ok(&mut st, "INSERT INTO S VALUES 0");
    check_violation(&mut st, "INSERT INTO S VALUES 1", "CONSTRAINT_5");
}

#[test]
fn a_cte_over_a_table_keeps_the_table() {
    let c = conn("check_with_table");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE TABLE B(Y INT CHECK Y < (WITH T AS (SELECT X FROM A) SELECT MAX(X) FROM T))");
    let clause = "\"Y\" < (WITH \"T\"(\"X\") AS (\n    SELECT\n        \"X\"\n    FROM \"PUBLIC\".\"A\"\n)\nSELECT\n    \
                  MAX(\"X\")\nFROM \"T\" \"T\")";
    assert_eq!(check_clauses(&mut st), [format!("CONSTRAINT_4 | {clause}")]);
    let script = rows(&mut st, "SCRIPT NODATA NOPASSWORDS NOSETTINGS");
    assert_eq!(
        script.last().unwrap(),
        &format!("ALTER TABLE \"PUBLIC\".\"B\" ADD CONSTRAINT \"PUBLIC\".\"CONSTRAINT_4\" CHECK({clause}) NOCHECK;")
    );
    cannot_drop(&mut st, "DROP TABLE A", "PUBLIC.A", "PUBLIC.B");
    // MAX over an empty table is NULL, so anything passes until A has rows
    ok(&mut st, "INSERT INTO B VALUES 1");
    ok(&mut st, "INSERT INTO A VALUES 5");
    ok(&mut st, "INSERT INTO B VALUES 1");
    check_violation(&mut st, "INSERT INTO B VALUES 7", "CONSTRAINT_4");
}

#[test]
fn column_lists_later_ctes_and_given_aliases_render_as_h2_does() {
    let c = conn("check_with_lists");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(
        &mut st,
        "CREATE TABLE B(Y INT, CONSTRAINT K1 CHECK Y < (WITH T(Z) AS (SELECT X FROM A), \
         U AS (SELECT Z FROM T WHERE Z > 0) SELECT COUNT(*) FROM U))",
    );
    ok(
        &mut st,
        "CREATE TABLE B2(Y INT, CONSTRAINT K2 CHECK Y < (WITH T AS (SELECT X FROM A) SELECT MAX(Q.X) FROM T Q))",
    );
    // a CTE shadows a table only for a name without schema
    ok(
        &mut st,
        "CREATE TABLE B3(Y INT, CONSTRAINT K3 CHECK Y < (WITH A AS (SELECT 1 X) SELECT COUNT(*) FROM PUBLIC.A))",
    );
    // RECURSIVE is written only for a CTE that reads itself
    ok(
        &mut st,
        "CREATE TABLE B4(Y INT, CONSTRAINT K4 CHECK Y < (WITH RECURSIVE T(N) AS (SELECT 2) SELECT MAX(N) FROM T))",
    );
    assert_eq!(
        rows(&mut st, "SELECT CONSTRAINT_NAME, CHECK_CLAUSE FROM INFORMATION_SCHEMA.CHECK_CONSTRAINTS ORDER BY 1"),
        [
            "K1 | \"Y\" < (WITH \"T\"(\"Z\") AS (\n    SELECT\n        \"X\"\n    FROM \"PUBLIC\".\"A\"\n),\n\"U\"(\"Z\") AS \
             (\n    SELECT\n        \"Z\"\n    FROM \"T\" \"T\"\n    WHERE \"Z\" > 0\n)\nSELECT\n    COUNT(*)\nFROM \"U\" \"U\")",
            "K2 | \"Y\" < (WITH \"T\"(\"X\") AS (\n    SELECT\n        \"X\"\n    FROM \"PUBLIC\".\"A\"\n)\nSELECT\n    \
             MAX(\"Q\".\"X\")\nFROM \"T\" \"Q\")",
            "K3 | \"Y\" < (WITH \"A\"(\"X\") AS (\n    SELECT\n        1 AS \"X\"\n)\nSELECT\n    COUNT(*)\nFROM \
             \"PUBLIC\".\"A\")",
            "K4 | \"Y\" < (WITH \"T\"(\"N\") AS (\n    SELECT\n        2\n)\nSELECT\n    MAX(\"N\")\nFROM \"T\" \"T\")",
        ]
    );
    cannot_drop(&mut st, "DROP TABLE A", "PUBLIC.A", "PUBLIC.B");
}

#[test]
fn a_recursive_cte_renders_and_runs() {
    let c = conn("check_with_recursive");
    let mut st = c.create_statement();
    ok(
        &mut st,
        "CREATE TABLE B(Y INT CHECK Y < (WITH RECURSIVE T(N) AS (SELECT 1 UNION ALL SELECT N + 1 FROM T WHERE N < 3) \
         SELECT SUM(N) FROM T))",
    );
    // Query.writeWithList appends "WITH " and then " RECURSIVE "; the step reads its CTE without an alias
    assert_eq!(
        check_clauses(&mut st),
        ["CONSTRAINT_4 | \"Y\" < (WITH  RECURSIVE \"T\"(\"N\") AS (\n    (SELECT\n        1)\n    UNION ALL\n    \
          (SELECT\n        \"N\" + 1\n    FROM \"T\"\n    WHERE \"N\" < 3)\n)\nSELECT\n    SUM(\"N\")\nFROM \"T\" \"T\")"]
    );
    ok(&mut st, "INSERT INTO B VALUES 5");
    check_violation(&mut st, "INSERT INTO B VALUES 6", "CONSTRAINT_4");

    // a table the recursive CTE's anchor reads is a dependency
    let c = conn("check_with_recursive_table");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(
        &mut st,
        "CREATE TABLE B(Y INT CHECK Y < (WITH RECURSIVE T(N) AS (SELECT MAX(X) FROM A UNION ALL SELECT N + 1 FROM T \
         WHERE N < 3) SELECT SUM(N) FROM T))",
    );
    assert_eq!(
        check_clauses(&mut st),
        ["CONSTRAINT_4 | \"Y\" < (WITH  RECURSIVE \"T\"(\"N\") AS (\n    (SELECT\n        MAX(\"X\")\n    FROM \
          \"PUBLIC\".\"A\")\n    UNION ALL\n    (SELECT\n        \"N\" + 1\n    FROM \"T\"\n    WHERE \"N\" < 3)\n)\n\
          SELECT\n    SUM(\"N\")\nFROM \"T\" \"T\")"]
    );
    cannot_drop(&mut st, "DROP TABLE A", "PUBLIC.A", "PUBLIC.B");
}

#[test]
fn subquery_predicates_with_a_cte_render_as_h2_does() {
    let c = conn("check_with_predicates");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(
        &mut st,
        "CREATE TABLE B(Y INT, CONSTRAINT K1 CHECK EXISTS(WITH T AS (SELECT X FROM A) SELECT 1 FROM T WHERE X = Y))",
    );
    // the CTE is in scope in the subqueries of its query; IN's SELECT DISTINCT goes on the query after the WITH list
    ok(
        &mut st,
        "CREATE TABLE B2(Y INT, CONSTRAINT K2 CHECK Y IN (WITH T AS (SELECT X FROM A) SELECT X FROM T \
         WHERE X IN (SELECT X FROM T)))",
    );
    assert_eq!(
        rows(&mut st, "SELECT CONSTRAINT_NAME, CHECK_CLAUSE FROM INFORMATION_SCHEMA.CHECK_CONSTRAINTS ORDER BY 1"),
        [
            "K1 | EXISTS(    WITH \"T\"(\"X\") AS (\n        SELECT\n            \"X\"\n        FROM \"PUBLIC\".\"A\"\n    )\n    \
             SELECT\n        1\n    FROM \"T\" \"T\"\n    WHERE \"X\" = \"Y\")",
            "K2 | \"Y\" IN(    WITH \"T\"(\"X\") AS (\n        SELECT\n            \"X\"\n        FROM \"PUBLIC\".\"A\"\n    \
             )\n    SELECT DISTINCT\n        \"X\"\n    FROM \"T\" \"T\"\n    WHERE \"X\" IN(    SELECT DISTINCT\n            \
             \"X\"\n        FROM \"T\" \"T\"))",
        ]
    );
    cannot_drop(&mut st, "DROP TABLE A", "PUBLIC.A", "PUBLIC.B");
}

#[test]
fn tables_a_cte_reads_bring_their_own_dependencies_and_views_do_not_count() {
    let c = conn("check_with_transitive");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE TABLE C(Z INT CHECK Z < (SELECT MAX(X) FROM A))");
    ok(&mut st, "CREATE TABLE B(Y INT CHECK Y < (WITH T AS (SELECT Z FROM C) SELECT MAX(Z) FROM T))");
    cannot_drop(&mut st, "DROP TABLE A", "PUBLIC.A", "PUBLIC.B");
    cannot_drop(&mut st, "DROP TABLE C", "PUBLIC.C", "PUBLIC.B");

    let c = conn("check_with_view");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE VIEW V AS SELECT X FROM A");
    ok(&mut st, "CREATE TABLE B(Y INT CHECK Y < (WITH T AS (SELECT X FROM V) SELECT MAX(X) FROM T))");
    assert_eq!(
        check_clauses(&mut st),
        ["CONSTRAINT_4 | \"Y\" < (WITH \"T\"(\"X\") AS (\n    SELECT\n        \"X\"\n    FROM \"PUBLIC\".\"V\"\n)\n\
          SELECT\n    MAX(\"X\")\nFROM \"T\" \"T\")"]
    );
    ok(&mut st, "DROP VIEW V");
    ok(&mut st, "DROP TABLE A");
    assert_eq!(tables(&mut st), ["B"]);
}

#[test]
fn a_column_default_with_a_cte_is_stored() {
    let c = conn("check_with_default");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE B(Y INT DEFAULT (WITH T AS (SELECT 2 X) SELECT X FROM T))");
    assert_eq!(
        rows(&mut st, "SELECT COLUMN_DEFAULT FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = 'B'"),
        ["(WITH \"T\"(\"X\") AS (\n    SELECT\n        2 AS \"X\"\n)\nSELECT\n    \"X\"\nFROM \"T\" \"T\")"]
    );
    // H2 inserts 2 for INSERT INTO B VALUES DEFAULT; h2-rs evaluates no subquery in a column default yet (a plain
    // DEFAULT (SELECT 2) fails the same way), which is not this test's subject
}
