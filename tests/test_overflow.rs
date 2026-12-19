//! `TestOverflow` (H2 2.3.230 `org.h2.test.unit.TestOverflow`), ported. Upstream converts decimal strings to a `Value` of
//! each integer type and calls `negate`, `add`, `subtract` and `multiply` on the `Value` objects, expecting an exception
//! exactly where the `BigInteger` result is out of the type's range; here the same operations are SQL (`-CAST(x AS T)`,
//! `CAST(x AS T) <op> CAST(y AS T)`). The values are upstream's (`java.util.Random(1)` as upstream seeds it). The same
//! matrix over the same SQL was run against tools/h2-2.3.230.jar first: 35344 statements, every one as `BigInteger`
//! predicts.

mod common;

use common::JavaRandom;
use h2database::jdbc::JdbcConnection;

fn check(conn: &JdbcConnection, sql: &str, expected: i128, min: i128, max: i128) {
    let in_range = expected >= min && expected <= max;
    let mut stat = conn.create_statement();
    match stat.execute_query(sql) {
        Ok(rs) => {
            assert!(in_range, "{sql}: succeeded with {:?}, expected an overflow", rs.get_string(0, 0));
            assert_eq!(rs.get_string(0, 0).unwrap(), expected.to_string(), "{sql}");
        }
        Err(e) => assert!(!in_range, "{sql}: {} (expected {expected})", e.message()),
    }
}

fn test(conn: &JdbcConnection, type_name: &str, min: i64, max: i64) {
    let mut values = vec![0, min, max, max - 1, min + 1, 1, -1];
    let mut random = JavaRandom::new(1);
    for _ in 0..40 {
        if max > i32::MAX as i64 {
            values.push(random.next_long());
        } else {
            let sign = if random.next_boolean() { 1 } else { -1 };
            values.push(sign * random.next_int(max as i32) as i64);
        }
    }
    let (min, max) = (min as i128, max as i128);
    for &a in &values {
        for &b in &values {
            let (x, y) = (a as i128, b as i128);
            check(conn, &format!("SELECT -CAST({a} AS {type_name})"), -x, min, max);
            for (op, expected) in [("+", x + y), ("-", x - y), ("*", x * y)] {
                check(
                    conn,
                    &format!("SELECT CAST({a} AS {type_name}) {op} CAST({b} AS {type_name})"),
                    expected,
                    min,
                    max,
                );
            }
        }
    }
}

#[test]
fn test_overflow() {
    let conn = JdbcConnection::connect("jdbc:h2:mem:testOverflow", "", "").unwrap();
    test(&conn, "TINYINT", i8::MIN as i64, i8::MAX as i64);
    test(&conn, "INTEGER", i32::MIN as i64, i32::MAX as i64);
    test(&conn, "BIGINT", i64::MIN, i64::MAX);
    test(&conn, "SMALLINT", i16::MIN as i64, i16::MAX as i64);
}
