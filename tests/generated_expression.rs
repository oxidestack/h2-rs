//! A generated column's expression: `CreateTable.update` calls `Column.prepareExpressions`, which
//! maps the expression's columns through a `GeneratedColumnResolver` (the table's non-generated columns, no table
//! alias) and optimizes it, so `GENERATION_EXPRESSION` and `SCRIPT` show the optimized expression and an error the
//! optimization raises fails the DDL statement. ALTER TABLE copies the table through CREATE TABLE, so added and
//! changed generated columns are optimized too. Every expected answer here was taken from H2 2.3.230
//! (tools/h2-2.3.230.jar).

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn conn(name: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap()
}

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn rows(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    let cols = rs.columns().len();
    (0..rs.row_count())
        .map(|r| {
            (0..cols).map(|c| rs.get_string(r, c).unwrap_or_else(|| "null".into())).collect::<Vec<_>>().join(" | ")
        })
        .collect()
}

fn error(st: &mut JdbcStatement, sql: &str) -> (i32, String) {
    match st.execute(sql) {
        Ok(_) => panic!("{sql}: no error"),
        Err(e) => (e.error_code, e.message().lines().next().unwrap_or_default().to_string()),
    }
}

fn generation_expressions(st: &mut JdbcStatement, table: &str) -> Vec<String> {
    rows(
        st,
        &format!(
            "SELECT COLUMN_NAME, GENERATION_EXPRESSION FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = '{table}' \
             ORDER BY ORDINAL_POSITION"
        ),
    )
}

#[test]
fn generated_expressions_are_optimized_with_the_table_columns() {
    let c = conn("generated_expression_create");
    let mut st = c.create_statement();
    ok(
        &mut st,
        "CREATE TABLE T(A INT, D VARCHAR(10), B INT GENERATED ALWAYS AS (1 + 1), \
         C INT GENERATED ALWAYS AS (A + 1 * 2), E INT GENERATED ALWAYS AS (A * (2 + 3) - A), \
         F VARCHAR(20) GENERATED ALWAYS AS (UPPER(D) || 'x' || 'y'), G INT GENERATED ALWAYS AS (CAST('5' AS INT) + A), \
         H BIGINT GENERATED ALWAYS AS (A + CAST(1 AS BIGINT)), I INT GENERATED ALWAYS AS (ABS(-3) + A), \
         J BOOLEAN GENERATED ALWAYS AS (A > 1 + 1 AND TRUE), K INT GENERATED ALWAYS AS (CASE WHEN 1 = 1 THEN A ELSE 0 END), \
         L INT GENERATED ALWAYS AS (COALESCE(NULL, A, 1 + 1)), M INT GENERATED ALWAYS AS (-(-A)), \
         N INT GENERATED ALWAYS AS ((SELECT 1 + 1) + A), P INT GENERATED ALWAYS AS (A + 0))",
    );
    assert_eq!(
        generation_expressions(&mut st, "T"),
        [
            "A | null",
            "D | null",
            "B | 2",
            "C | \"A\" + 2",
            "E | (\"A\" * 5) - \"A\"",
            "F | UPPER(\"D\") || 'xy'",
            "G | 5 + \"A\"",
            "H | \"A\" + CAST(1 AS BIGINT)",
            "I | 3 + \"A\"",
            "J | \"A\" > 2",
            "K | \"A\"",
            "L | COALESCE(NULL, \"A\", 2)",
            "M | - (- \"A\")",
            "N | 2 + \"A\"",
            "P | \"A\" + 0",
        ]
    );
    ok(&mut st, "INSERT INTO T(A, D) VALUES (4, 'ab')");
    assert_eq!(rows(&mut st, "SELECT * FROM T"), ["4 | ab | 2 | 6 | 16 | ABxy | 9 | 5 | 7 | TRUE | 4 | 4 | 4 | 6 | 4"]);
    assert_eq!(
        rows(&mut st, "SCRIPT NOPASSWORDS NOSETTINGS NOVERSION")[1],
        "CREATE MEMORY TABLE \"PUBLIC\".\"T\"(\n    \"A\" INTEGER,\n    \"D\" CHARACTER VARYING(10),\n    \
         \"B\" INTEGER GENERATED ALWAYS AS (2),\n    \"C\" INTEGER GENERATED ALWAYS AS (\"A\" + 2),\n    \
         \"E\" INTEGER GENERATED ALWAYS AS ((\"A\" * 5) - \"A\"),\n    \
         \"F\" CHARACTER VARYING(20) GENERATED ALWAYS AS (UPPER(\"D\") || 'xy'),\n    \
         \"G\" INTEGER GENERATED ALWAYS AS (5 + \"A\"),\n    \"H\" BIGINT GENERATED ALWAYS AS (\"A\" + CAST(1 AS BIGINT)),\n    \
         \"I\" INTEGER GENERATED ALWAYS AS (3 + \"A\"),\n    \"J\" BOOLEAN GENERATED ALWAYS AS (\"A\" > 2),\n    \
         \"K\" INTEGER GENERATED ALWAYS AS (\"A\"),\n    \"L\" INTEGER GENERATED ALWAYS AS (COALESCE(NULL, \"A\", 2)),\n    \
         \"M\" INTEGER GENERATED ALWAYS AS (- (- \"A\")),\n    \"N\" INTEGER GENERATED ALWAYS AS (2 + \"A\"),\n    \
         \"P\" INTEGER GENERATED ALWAYS AS (\"A\" + 0)\n);"
    );
}

#[test]
fn added_and_altered_generated_columns_are_optimized() {
    let c = conn("generated_expression_alter");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE T(A INT)");
    ok(&mut st, "ALTER TABLE T ADD COLUMN B INT GENERATED ALWAYS AS (A + 1 * 2)");
    ok(&mut st, "ALTER TABLE T ADD COLUMN C INT GENERATED ALWAYS AS (2 * 3)");
    assert_eq!(generation_expressions(&mut st, "T"), ["A | null", "B | \"A\" + 2", "C | 6"]);
    ok(&mut st, "CREATE TABLE U(A INT, B INT)");
    ok(&mut st, "ALTER TABLE U ALTER COLUMN B SET GENERATED ALWAYS");
    ok(&mut st, "ALTER TABLE U ALTER COLUMN B INT GENERATED ALWAYS AS (A + 1 * 2)");
    assert_eq!(generation_expressions(&mut st, "U"), ["A | null", "B | \"A\" + 2"]);
    ok(&mut st, "CREATE TABLE V(A INT, B INT GENERATED ALWAYS AS (A + 1 * 2))");
    ok(&mut st, "ALTER TABLE V ADD COLUMN C INT");
    ok(&mut st, "ALTER TABLE V ALTER COLUMN A SET DATA TYPE BIGINT");
    assert_eq!(generation_expressions(&mut st, "V"), ["A | null", "B | \"A\" + 2", "C | null"]);
}

#[test]
fn an_error_while_optimizing_fails_the_statement() {
    let c = conn("generated_expression_errors");
    let mut st = c.create_statement();
    assert_eq!(
        error(&mut st, "CREATE TABLE T(A INT, B INT GENERATED ALWAYS AS (A + 1 / 0))"),
        (22012, "Division by zero: \"1\"; SQL statement:".to_string())
    );
    assert_eq!(error(&mut st, "CREATE TABLE T(A INT, B INT GENERATED ALWAYS AS (A + CAST('x' AS INT)))").0, 22018);
    // GeneratedColumnResolver has no table alias: a qualified column is not found
    assert_eq!(
        error(&mut st, "CREATE TABLE T(A INT, B INT GENERATED ALWAYS AS (T.A + 1 * 2))"),
        (42122, "Column \"T.A\" not found; SQL statement:".to_string())
    );
    assert_eq!(
        error(&mut st, "CREATE TABLE T2(A INT, B INT GENERATED ALWAYS AS (PUBLIC.T2.A + 1))"),
        (42122, "Column \"PUBLIC.T2.A\" not found; SQL statement:".to_string())
    );
    assert_eq!(rows(&mut st, "SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = 'PUBLIC'"), ["0"]);
    // a type mismatch with a column is found only when a row is computed
    ok(&mut st, "CREATE TABLE X(A INT, B INT GENERATED ALWAYS AS (A + 'x'))");
    ok(&mut st, "CREATE TABLE T(A VARCHAR, B INT GENERATED ALWAYS AS (A + 1))");
    assert_eq!(generation_expressions(&mut st, "T"), ["A | null", "B | \"A\" + 1"]);
    ok(&mut st, "CREATE TABLE W(A INT)");
    assert_eq!(error(&mut st, "ALTER TABLE W ADD COLUMN B INT GENERATED ALWAYS AS (A + 1 / 0)").0, 22012);
    assert_eq!(generation_expressions(&mut st, "W"), ["A | null"]);
}
