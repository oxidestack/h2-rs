//! A constant column DEFAULT or ON UPDATE expression: `Column.setDefaultExpression` /
//! `setOnUpdateExpression` optimize the expression with the session and store a constant one as its value
//! (`ValueExpression.get(getValue(session))`), so `COLUMN_DEFAULT`, `COLUMN_ON_UPDATE` and `SCRIPT` show the value,
//! and an error the folding raises fails the DDL statement. Every expected answer here was taken from H2 2.3.230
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

fn error_code(st: &mut JdbcStatement, sql: &str) -> i32 {
    match st.execute(sql) {
        Ok(_) => panic!("{sql}: no error"),
        Err(e) => e.error_code,
    }
}

#[test]
fn constant_defaults_are_stored_as_their_values() {
    let c = conn("default_constant_create");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE SEQUENCE S");
    ok(
        &mut st,
        "CREATE TABLE T(A INT DEFAULT 1 + 1, B BIGINT DEFAULT (SELECT 1 + 1), C BIGINT DEFAULT CAST(2 AS BIGINT), \
         D VARCHAR DEFAULT 'a' || 'b', E INT DEFAULT -5, F INT DEFAULT ABS(-3), G TIMESTAMP DEFAULT CURRENT_TIMESTAMP, \
         H DOUBLE DEFAULT RAND(), I INT DEFAULT NEXT VALUE FOR S, J INT DEFAULT CAST(NULL AS INT), \
         K VARCHAR DEFAULT CASE WHEN 1 = 1 THEN 'y' END, L INT ARRAY DEFAULT ARRAY[1, 2], M DATE DEFAULT DATE '2020-01-01', \
         N NUMERIC(10,2) DEFAULT 1.5 * 2, O BOOLEAN DEFAULT 1 < 2, P INT DEFAULT (SELECT 3), \
         Q SMALLINT DEFAULT CAST(7 AS SMALLINT), R VARCHAR DEFAULT UPPER('x'), U INT DEFAULT NULL, V INT DEFAULT (1), \
         W INT DEFAULT 2 + NULL, X BIGINT DEFAULT 5000000000 + 1, Y INT DEFAULT ROUND(2.5), Z VARCHAR DEFAULT CURRENT_USER)",
    );
    assert_eq!(
        rows(
            &mut st,
            "SELECT COLUMN_NAME, COLUMN_DEFAULT FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = 'T' \
             ORDER BY ORDINAL_POSITION"
        ),
        [
            "A | 2",
            "B | 2",
            "C | CAST(2 AS BIGINT)",
            "D | 'ab'",
            "E | -5",
            "F | 3",
            "G | CURRENT_TIMESTAMP",
            "H | RAND()",
            "I | NEXT VALUE FOR \"PUBLIC\".\"S\"",
            "J | NULL",
            "K | 'y'",
            "L | ARRAY [1, 2]",
            "M | DATE '2020-01-01'",
            "N | 3.0",
            "O | TRUE",
            "P | 3",
            "Q | CAST(7 AS SMALLINT)",
            "R | 'X'",
            "U | NULL",
            "V | 1",
            "W | NULL",
            "X | 5000000001",
            "Y | CAST(3 AS NUMERIC(1))",
            "Z | CURRENT_USER",
        ]
    );
    ok(&mut st, "INSERT INTO T(A) VALUES DEFAULT");
    assert_eq!(
        rows(&mut st, "SELECT A, B, C, D, E, F, I, J, K, L, M, N, O, P, Q, R, U, V, W, X, Y FROM T"),
        [
            "2 | 2 | 2 | ab | -5 | 3 | 1 | null | y | [1, 2] | 2020-01-01 | 3.00 | TRUE | 3 | 7 | X | null | 1 | null | 5000000001 | 3"
        ]
    );
    assert_eq!(
        rows(&mut st, "SCRIPT NODATA TABLE T")[3],
        "CREATE MEMORY TABLE \"PUBLIC\".\"T\"(\n    \"A\" INTEGER DEFAULT 2,\n    \"B\" BIGINT DEFAULT 2,\n    \
         \"C\" BIGINT DEFAULT CAST(2 AS BIGINT),\n    \"D\" CHARACTER VARYING DEFAULT 'ab',\n    \
         \"E\" INTEGER DEFAULT -5,\n    \"F\" INTEGER DEFAULT 3,\n    \"G\" TIMESTAMP DEFAULT CURRENT_TIMESTAMP,\n    \
         \"H\" DOUBLE PRECISION DEFAULT RAND(),\n    \"I\" INTEGER DEFAULT NEXT VALUE FOR \"PUBLIC\".\"S\",\n    \
         \"J\" INTEGER DEFAULT NULL,\n    \"K\" CHARACTER VARYING DEFAULT 'y',\n    \
         \"L\" INTEGER ARRAY DEFAULT ARRAY [1, 2],\n    \"M\" DATE DEFAULT DATE '2020-01-01',\n    \
         \"N\" NUMERIC(10, 2) DEFAULT 3.0,\n    \"O\" BOOLEAN DEFAULT TRUE,\n    \"P\" INTEGER DEFAULT 3,\n    \
         \"Q\" SMALLINT DEFAULT CAST(7 AS SMALLINT),\n    \"R\" CHARACTER VARYING DEFAULT 'X',\n    \
         \"U\" INTEGER DEFAULT NULL,\n    \"V\" INTEGER DEFAULT 1,\n    \"W\" INTEGER DEFAULT NULL,\n    \
         \"X\" BIGINT DEFAULT 5000000001,\n    \"Y\" INTEGER DEFAULT CAST(3 AS NUMERIC(1)),\n    \
         \"Z\" CHARACTER VARYING DEFAULT CURRENT_USER\n);"
    );
}

#[test]
fn on_update_and_altered_defaults_are_folded_too() {
    let c = conn("default_constant_alter");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE T(A INT, B INT ON UPDATE 2 * 3)");
    ok(&mut st, "ALTER TABLE T ALTER COLUMN A SET DEFAULT 3 * 3");
    ok(&mut st, "ALTER TABLE T ALTER COLUMN A SET ON UPDATE (SELECT 4 + 4)");
    ok(&mut st, "ALTER TABLE T ADD COLUMN C INT DEFAULT 10 - 1 ON UPDATE 5 + 5");
    ok(&mut st, "ALTER TABLE T ADD COLUMN D INT DEFAULT CAST('12' AS INT)");
    assert_eq!(
        rows(
            &mut st,
            "SELECT COLUMN_NAME, COLUMN_DEFAULT, COLUMN_ON_UPDATE FROM INFORMATION_SCHEMA.COLUMNS \
             WHERE TABLE_NAME = 'T' ORDER BY ORDINAL_POSITION"
        ),
        ["A | 9 | 8", "B | null | 6", "C | 9 | 10", "D | 12 | null"]
    );
    assert_eq!(
        rows(&mut st, "SCRIPT NODATA TABLE T")[2],
        "CREATE MEMORY TABLE \"PUBLIC\".\"T\"(\n    \"A\" INTEGER DEFAULT 9 ON UPDATE 8,\n    \
         \"B\" INTEGER ON UPDATE 6,\n    \"C\" INTEGER DEFAULT 9 ON UPDATE 10,\n    \"D\" INTEGER DEFAULT 12\n);"
    );
}

#[test]
fn an_error_while_folding_fails_the_statement() {
    let c = conn("default_constant_errors");
    let mut st = c.create_statement();
    assert_eq!(error_code(&mut st, "CREATE TABLE T(A INT DEFAULT 1 / 0)"), 22012);
    assert_eq!(error_code(&mut st, "CREATE TABLE T(A INT DEFAULT CAST('x' AS INT))"), 22018);
    assert_eq!(error_code(&mut st, "CREATE TABLE T(A INT DEFAULT 2147483647 + 1)"), 22003);
    assert_eq!(error_code(&mut st, "CREATE TABLE T(A INT DEFAULT B + 1, B INT)"), 42122);
    assert_eq!(error_code(&mut st, "CREATE TABLE T(A INT DEFAULT (SELECT 1 / 0))"), 22012);
    ok(&mut st, "CREATE TABLE T(A INT)");
    assert_eq!(error_code(&mut st, "ALTER TABLE T ALTER COLUMN A SET DEFAULT 1 / 0"), 22012);
    assert_eq!(error_code(&mut st, "ALTER TABLE T ALTER COLUMN A SET ON UPDATE 1 / 0"), 22012);
    assert_eq!(
        rows(&mut st, "SELECT COLUMN_NAME, COLUMN_DEFAULT FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = 'T'"),
        ["A | null"]
    );
}

#[test]
fn typed_constants_keep_their_sql() {
    let c = conn("default_constant_typed");
    let mut st = c.create_statement();
    ok(
        &mut st,
        "CREATE TABLE T(A INT, C VARCHAR(3) DEFAULT 'ab' || 'c', D INT DEFAULT CAST(1 + 1 AS INT), \
         E TIME DEFAULT TIME '10:00:00', \
         F TIMESTAMP WITH TIME ZONE DEFAULT CAST(TIMESTAMP '2020-01-01 00:00:00' AS TIMESTAMP WITH TIME ZONE))",
    );
    assert_eq!(
        rows(
            &mut st,
            "SELECT COLUMN_NAME, COLUMN_DEFAULT FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = 'T' \
             ORDER BY ORDINAL_POSITION"
        ),
        [
            "A | null",
            "C | 'abc'",
            "D | 2",
            "E | TIME '10:00:00'",
            "F | CAST(TIMESTAMP '2020-01-01 00:00:00' AS TIMESTAMP WITH TIME ZONE)",
        ]
    );
}
