//! `TestBinaryOperation` (H2 2.3.230 `org.h2.test.unit.TestBinaryOperation`), ported. Upstream builds a
//! `BinaryOperation` over two typed `Operation0` stubs and reads the optimized expression's `TypeInfo`; h2-rs has no
//! expression objects in its API, so each case is a table with `NUMERIC(p, s)` / `DECFLOAT(p)` columns and the type is
//! read from the result column of `SELECT A op B, C op D`. Inputs and expected values are upstream's (probed against
//! tools/h2-2.3.230.jar over the same statements: the same precision and scale came back).

use h2database::jdbc::JdbcConnection;

const PLUS: &str = "+";
const MINUS: &str = "-";
const MULTIPLY: &str = "*";
const DIVIDE: &str = "/";

#[allow(clippy::too_many_arguments)]
fn assert_precision_scale(
    conn: &JdbcConnection,
    n: &mut u32,
    expected_precision: i64,
    expected_scale: i32,
    expected_decfloat_precision: i64,
    op: &str,
    precision1: i32,
    scale1: i32,
    precision2: i32,
    scale2: i32,
) {
    *n += 1;
    let mut stat = conn.create_statement();
    stat.execute(&format!(
        "CREATE TABLE T{n}(A NUMERIC({precision1}, {scale1}), B NUMERIC({precision2}, {scale2}), \
         C DECFLOAT({precision1}), D DECFLOAT({precision2}))"
    ))
    .unwrap();
    let rs = stat.execute_query(&format!("SELECT A {op} B, C {op} D FROM T{n}")).unwrap();
    let numeric = rs.type_info(0);
    let ctx = format!("{op} NUMERIC({precision1},{scale1}) NUMERIC({precision2},{scale2})");
    assert_eq!(rs.columns()[0].1, "NUMERIC", "{ctx}");
    assert_eq!(numeric.get_precision(), expected_precision, "{ctx}");
    assert_eq!(numeric.get_scale(), expected_scale, "{ctx}");
    let decfloat = rs.type_info(1);
    assert_eq!(rs.columns()[1].1, "DECFLOAT", "{ctx}");
    assert_eq!(decfloat.get_precision(), expected_decfloat_precision, "{ctx}");
}

fn connection() -> JdbcConnection {
    JdbcConnection::connect("jdbc:h2:mem:testBinaryOperation", "", "").unwrap()
}

#[test]
fn test_plus_minus() {
    let conn = connection();
    let mut n = 0;
    for op in [PLUS, MINUS] {
        assert_precision_scale(&conn, &mut n, 2, 0, 2, op, 1, 0, 1, 0);
        assert_precision_scale(&conn, &mut n, 3, 1, 2, op, 1, 1, 1, 0);
        assert_precision_scale(&conn, &mut n, 3, 1, 2, op, 1, 0, 1, 1);
    }
}

#[test]
fn test_multiply() {
    let conn = connection();
    let mut n = 0;
    assert_precision_scale(&conn, &mut n, 2, 0, 2, MULTIPLY, 1, 0, 1, 0);
    assert_precision_scale(&conn, &mut n, 2, 1, 2, MULTIPLY, 1, 1, 1, 0);
    assert_precision_scale(&conn, &mut n, 2, 1, 2, MULTIPLY, 1, 0, 1, 1);
}

#[test]
fn test_divide() {
    let conn = connection();
    let mut n = 0;
    assert_precision_scale(&conn, &mut n, 3, 2, 2, DIVIDE, 1, 0, 1, 0);
    assert_precision_scale(&conn, &mut n, 3, 3, 2, DIVIDE, 1, 1, 1, 0);
    assert_precision_scale(&conn, &mut n, 3, 1, 2, DIVIDE, 1, 0, 1, 1);
    assert_precision_scale(&conn, &mut n, 25, 0, 10, DIVIDE, 1, 3, 9, 27);
}
