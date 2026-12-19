//! `TestCompoundIndexSearch`: the statements of the class, verbatim, run on h2-rs and
//! on H2 2.3.230 (`tools/h2-2.3.230.jar`) and compared answer for answer (rows, update counts, error codes).

mod common;

use common::{h2_tool, path_str};
use h2database::jdbc::JdbcConnection;

/// The answers of `statements` on h2-rs, in the format of `H2Tool exec`.
fn run_rs(url: &str, statements: &[&str]) -> String {
    let mut c = JdbcConnection::connect(url, "", "").unwrap();
    let mut st = c.create_statement();
    let mut out = String::new();
    for sql in statements {
        match st.execute(sql) {
            Ok(true) => {
                let rs = st.get_result_set().unwrap();
                let n = rs.columns().len();
                for r in 0..rs.row_count() {
                    let vals: Vec<String> =
                        (0..n).map(|c| rs.get_string(r, c).unwrap_or_else(|| "null".into())).collect();
                    out.push_str(&vals.join("\t"));
                    out.push('\n');
                }
            }
            Ok(false) => out.push_str(&format!("count {}\n", st.get_update_count())),
            Err(e) => out.push_str(&format!("error {}\n", e.error_code)),
        }
    }
    drop(st);
    c.close().unwrap();
    out
}

fn compare(settings: &str, statements: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let h2 = path_str(&dir.path().join("h2")).to_string();
    let rs = path_str(&dir.path().join("rs")).to_string();
    let args: Vec<String> = ["exec".to_string(), format!("{h2}{settings}"), String::new(), String::new()]
        .into_iter()
        .chain(statements.iter().map(|s| s.to_string()))
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let expected = h2_tool(&args);
    let actual = run_rs(&format!("jdbc:h2:{rs}{settings};DB_CLOSE_DELAY=0"), statements);
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(norm(&actual), norm(&expected), "{settings}: {statements:?}");
}

#[test]
fn compound_index_search() {
    compare(
        "",
        &[
            "CREATE TABLE test (a INT, b INT, c CHAR, d INT);",
            "CREATE INDEX idx_a ON test(a);",
            "CREATE INDEX idx_b_c ON test(b, c);",
            "INSERT INTO test (a, b, c, d) VALUES (1, 1, '1', 1), (1, 1, '2', 2), (1, 3, '3', 3), (2, 2, '1', 4), (2, 3, '2', 1), (2, 3, '3', 2), (3, 2, '1', 3), (3, 2, '2', 4), (3, 3, '3', 1), (4, 1, '1', 2);",
            "EXPLAIN ANALYZE SELECT b, c FROM test WHERE (a) IN (1, 4)",
            "EXPLAIN ANALYZE SELECT b, c FROM test WHERE b IN (1, 2)",
            "EXPLAIN ANALYZE SELECT b, c FROM test WHERE c IN ('1', '2')",
            "CREATE TABLE TEST_NULL(A INT, B INT) AS (VALUES (1, 1), (1, 2), (2, 1), (2, NULL));",
            "EXPLAIN ANALYZE SELECT * FROM TEST_NULL WHERE (A, B) IN ((1, 1), (2, 1), (2, 2), (2, NULL))",
            "DROP TABLE TEST_NULL;",
            "EXPLAIN ANALYZE SELECT b, c FROM test WHERE (b, c) IN ((2, '1'), (3, '2'))",
            "EXPLAIN ANALYZE SELECT b, c FROM test WHERE (c, b) IN (('1', 2), ('2', 3))",
            "EXPLAIN ANALYZE SELECT a, d FROM test WHERE (a, d) IN ((1, 3), (2, 4))",
            "EXPLAIN ANALYZE SELECT b, c FROM test WHERE (b, c) = (1, '1')",
            "EXPLAIN ANALYZE SELECT b, c FROM test WHERE b=1 AND c='1'",
            "EXPLAIN ANALYZE SELECT b, c FROM test WHERE (b, c) IN ((2, '1'), (3, '2')) AND a = 2",
            "EXPLAIN ANALYZE SELECT b, c FROM test WHERE c = '1' AND (b, c) IN ((2, '1'), (1, '1'))",
            "SELECT b, c FROM test WHERE (c, b) IN (('1', 2), ('2', 3), ('9', NULL)) ORDER BY b, c, d",
            "EXPLAIN ANALYZE SELECT b, c FROM test WHERE b = 1 AND c IN ('1', '2')",
            "SELECT d FROM test WHERE (b, c) IN ((1, '1'), (3, '3')) ORDER BY d",
            "CREATE TABLE PK(A INT, B INT, PRIMARY KEY(A, B))",
            "INSERT INTO PK VALUES (1,1),(1,2),(2,1)",
            "EXPLAIN ANALYZE SELECT * FROM PK WHERE (B, A) IN ((1, 1), (1, 2))",
            "SELECT * FROM PK WHERE (B, A) IN ((1, 1), (1, 2)) ORDER BY A, B",
        ],
    );
}
