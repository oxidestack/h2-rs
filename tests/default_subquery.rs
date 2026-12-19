//! A column DEFAULT or ON UPDATE expression with a subquery: H2 resolves it with the session that
//! runs the statement, so INSERT, MERGE and UPDATE evaluate it like any other default. Every expected answer here was
//! taken from H2 2.3.230 (tools/h2-2.3.230.jar).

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

#[test]
fn a_plain_subquery_default_inserts_its_value() {
    let c = conn("default_subquery_plain");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE B(Y INT DEFAULT (SELECT 2))");
    assert_eq!(rows(&mut st, "SELECT COLUMN_DEFAULT FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME='B'"), ["2"]);
    ok(&mut st, "INSERT INTO B VALUES DEFAULT");
    ok(&mut st, "INSERT INTO B VALUES (DEFAULT)");
    ok(&mut st, "INSERT INTO B(Y) VALUES (DEFAULT)");
    assert_eq!(rows(&mut st, "SELECT * FROM B"), ["2", "2", "2"]);
}

#[test]
fn a_with_subquery_default_inserts_its_value() {
    let c = conn("default_subquery_with");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE B(Y INT DEFAULT (WITH T AS (SELECT 2 X) SELECT X FROM T))");
    assert_eq!(
        rows(&mut st, "SELECT COLUMN_DEFAULT FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME='B'"),
        ["(WITH \"T\"(\"X\") AS (\n    SELECT\n        2 AS \"X\"\n)\nSELECT\n    \"X\"\nFROM \"T\" \"T\")"]
    );
    ok(&mut st, "INSERT INTO B VALUES DEFAULT");
    assert_eq!(rows(&mut st, "SELECT * FROM B"), ["2"]);
}

#[test]
fn a_default_reading_a_table_sees_its_rows_at_each_statement() {
    let c = conn("default_subquery_table");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "INSERT INTO A VALUES 5");
    ok(&mut st, "CREATE TABLE B(K INT, Y INT DEFAULT (SELECT MAX(X) FROM A))");
    ok(&mut st, "INSERT INTO B(K) VALUES 1");
    ok(&mut st, "INSERT INTO A VALUES 7");
    ok(&mut st, "INSERT INTO B(K) VALUES 2");
    assert_eq!(rows(&mut st, "SELECT * FROM B ORDER BY K"), ["1 | 5", "2 | 7"]);
    ok(&mut st, "MERGE INTO B(K) KEY(K) VALUES 3");
    assert_eq!(rows(&mut st, "SELECT * FROM B ORDER BY K"), ["1 | 5", "2 | 7", "3 | 7"]);
    ok(&mut st, "UPDATE B SET Y = DEFAULT WHERE K = 1");
    assert_eq!(rows(&mut st, "SELECT * FROM B ORDER BY K"), ["1 | 7", "2 | 7", "3 | 7"]);
    let e = st.execute_update("DROP TABLE A").expect_err("DROP TABLE A");
    assert_eq!(e.error_code, 90107, "{}", e.message());
}

#[test]
fn on_update_subqueries_and_scalar_subquery_errors() {
    let c = conn("default_subquery_on_update");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "CREATE TABLE B(K INT, Y INT DEFAULT (SELECT X FROM A) ON UPDATE (SELECT 9))");
    ok(&mut st, "INSERT INTO B(K) VALUES 1");
    assert_eq!(rows(&mut st, "SELECT * FROM B"), ["1 | null"]);
    ok(&mut st, "UPDATE B SET K = 2");
    assert_eq!(rows(&mut st, "SELECT * FROM B"), ["2 | 9"]);
    ok(&mut st, "INSERT INTO A VALUES 1");
    ok(&mut st, "INSERT INTO A VALUES 2");
    let sql = "INSERT INTO B(K) VALUES 3";
    let e = st.execute_update(sql).expect_err(sql);
    assert_eq!(e.error_code, 90053, "{}", e.message());
    assert_eq!(e.message(), format!("Scalar subquery contains more than one row; SQL statement:\n{sql} [90053-230]"));
}

#[test]
fn insert_select_and_add_column_evaluate_subquery_defaults() {
    let c = conn("default_subquery_select");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE B(K INT, Y INT DEFAULT (SELECT 2))");
    ok(&mut st, "INSERT INTO B(K) SELECT 1");
    assert_eq!(rows(&mut st, "SELECT * FROM B"), ["1 | 2"]);
    ok(&mut st, "ALTER TABLE B ADD COLUMN Z INT DEFAULT (SELECT 4)");
    assert_eq!(rows(&mut st, "SELECT * FROM B"), ["1 | 2 | 4"]);
}

#[test]
fn merge_evaluates_subquery_defaults_when_it_updates_and_when_it_inserts() {
    let c = conn("default_subquery_merge");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE A(X INT)");
    ok(&mut st, "INSERT INTO A VALUES 5");
    ok(&mut st, "CREATE TABLE B(K INT, Y INT DEFAULT (SELECT MAX(X) FROM A))");
    ok(&mut st, "INSERT INTO B VALUES (1, 0)");
    ok(&mut st, "MERGE INTO B(K, Y) KEY(K) VALUES (1, DEFAULT)");
    assert_eq!(rows(&mut st, "SELECT * FROM B ORDER BY K"), ["1 | 5"]);
    ok(&mut st, "INSERT INTO A VALUES 8");
    ok(&mut st, "MERGE INTO B(K, Y) KEY(K) VALUES (2, DEFAULT)");
    ok(&mut st, "MERGE INTO B KEY(K) SELECT 1, 3");
    assert_eq!(rows(&mut st, "SELECT * FROM B ORDER BY K"), ["1 | 3", "2 | 8"]);
    ok(&mut st, "MERGE INTO B USING (SELECT 4 K) S ON B.K = S.K WHEN NOT MATCHED THEN INSERT (K) VALUES (S.K)");
    ok(&mut st, "MERGE INTO B USING (SELECT 1 K) S ON B.K = S.K WHEN MATCHED THEN UPDATE SET Y = DEFAULT");
    assert_eq!(rows(&mut st, "SELECT * FROM B ORDER BY K"), ["1 | 8", "2 | 8", "4 | 8"]);
}
