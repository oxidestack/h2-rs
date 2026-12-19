//! Window operations over columns outside GROUP BY in a group query. H2 does not check a
//! window's columns when the query is prepared: the group stage updates them per row like any other column outside
//! an aggregate (`DataAnalysisOperation.updateAggregate` -> `updateGroupAggregates` -> `ExpressionColumn
//! .updateAggregate`), so a group whose rows agree on them is answered and one whose rows differ fails with 90016;
//! an empty implicit group fails on the first such column the window stage reads (`ExpressionColumn.getValue` in
//! `isGroupWindowStage2`). A view over such a query is therefore created. Every expected answer here was taken from
//! H2 2.3.230 (tools/h2-2.3.230.jar, p1-p3).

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

/// Asserts 90016 naming `column`.
fn not_grouped(st: &mut JdbcStatement, sql: &str, column: &str) {
    match st.execute(sql) {
        Ok(_) => panic!("{sql}: no error"),
        Err(e) => {
            assert_eq!(e.error_code, 90016, "{sql}: {}", e.message());
            let expected = format!("Column \"{column}\" must be in the GROUP BY list");
            assert!(e.message().starts_with(&expected), "{sql}: {}", e.message());
        }
    }
}

const QUERY: &str = "SELECT COUNT(A) X, MAX(A) OVER (PARTITION BY B) Z FROM T";

#[test]
fn view_over_window_on_ungrouped_columns_is_created() {
    let c = conn("window_ungrouped_view");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE T(A INT, B INT)");
    ok(&mut st, &format!("CREATE VIEW V AS {QUERY}"));
    assert_eq!(
        rows(&mut st, "SELECT VIEW_DEFINITION FROM INFORMATION_SCHEMA.VIEWS WHERE TABLE_NAME = 'V'"),
        [
            "SELECT\n    COUNT(\"A\") AS \"X\",\n    MAX(\"A\") OVER (PARTITION BY \"B\") AS \"Z\"\nFROM \"PUBLIC\".\"T\"\nGROUP BY ()"
        ]
    );
    // the empty group: the window stage reads PARTITION BY first
    not_grouped(&mut st, "SELECT * FROM V", "B");
    ok(&mut st, "INSERT INTO T VALUES (1, 1)");
    assert_eq!(rows(&mut st, "SELECT * FROM V"), ["1 | 1"]);
    ok(&mut st, "INSERT INTO T VALUES (2, 1), (3, 2)");
    not_grouped(&mut st, "SELECT * FROM V", "A");
    not_grouped(&mut st, QUERY, "A");
    // views over other queries that fail per group only
    ok(&mut st, "CREATE VIEW V2 AS SELECT COUNT(A) X, A FROM T");
    ok(&mut st, "CREATE VIEW V3 AS SELECT B, MAX(A) OVER (PARTITION BY B) Z FROM T GROUP BY B");
    not_grouped(&mut st, "SELECT * FROM V3", "A");
}

#[test]
fn window_parts_are_checked_per_group() {
    let c = conn("window_ungrouped_rows");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE T(A INT, B INT, C INT)");
    ok(&mut st, "INSERT INTO T VALUES (1, 1, 5)");
    assert_eq!(rows(&mut st, QUERY), ["1 | 1"]);
    assert_eq!(rows(&mut st, "SELECT COUNT(A) X, LAG(A) OVER (ORDER BY B) Z FROM T"), ["1 | null"]);
    assert_eq!(
        rows(
            &mut st,
            "SELECT COUNT(*) X, SUM(A) FILTER (WHERE C > 0) OVER (ORDER BY B ROWS BETWEEN C PRECEDING AND CURRENT ROW) Z \
             FROM T"
        ),
        ["1 | 1"]
    );
    ok(&mut st, "INSERT INTO T VALUES (2, 1, 5)");
    for sql in [
        QUERY,
        "SELECT COUNT(A) X, MAX(B) OVER (PARTITION BY A) Z FROM T",
        "SELECT COUNT(A) X, LAG(A) OVER (ORDER BY B) Z FROM T",
        "SELECT COUNT(A) X, LAG(B) OVER (ORDER BY A) Z FROM T",
        "SELECT COUNT(A) X, MAX(B) FILTER (WHERE A > 0) OVER () Z FROM T",
        "SELECT COUNT(A) X, MAX(B) OVER (ORDER BY A) Z FROM T",
        "SELECT C, MAX(B) OVER (ORDER BY A) Z FROM T GROUP BY C",
        "SELECT C, A, MAX(B) OVER (PARTITION BY A) Z FROM T GROUP BY C",
        "SELECT C, MAX(B) OVER (PARTITION BY C) Z FROM T GROUP BY C HAVING MAX(A) OVER () > 0",
        "SELECT C, COUNT(*) Z FROM T GROUP BY C QUALIFY MAX(A) OVER () > 0",
    ] {
        not_grouped(&mut st, sql, "A");
    }
    assert_eq!(rows(&mut st, "SELECT C, MAX(B) OVER (PARTITION BY C) Z FROM T GROUP BY C"), ["5 | 1"]);
    assert_eq!(rows(&mut st, "SELECT C, COUNT(*) Z FROM T GROUP BY C QUALIFY MAX(B) OVER () > 0"), ["5 | 2"]);
    ok(&mut st, "INSERT INTO T VALUES (3, 2, 6)");
    assert_eq!(
        rows(&mut st, "SELECT B, MAX(B) OVER (PARTITION BY B) Z FROM T GROUP BY B ORDER BY B"),
        ["1 | 1", "2 | 2"]
    );
    assert_eq!(rows(&mut st, "SELECT B, SUM(COUNT(A)) OVER (ORDER BY B) Z FROM T GROUP BY B"), ["1 | 2", "2 | 3"]);
}

#[test]
fn empty_group_fails_on_the_column_the_window_stage_reads_first() {
    let c = conn("window_ungrouped_empty");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE T(A INT, B INT, C INT)");
    not_grouped(&mut st, "SELECT COUNT(A) X, MAX(B) OVER (PARTITION BY A) Z FROM T", "A");
    not_grouped(&mut st, "SELECT COUNT(A) X, LAG(A) OVER (ORDER BY B) Z FROM T", "A");
    not_grouped(&mut st, "SELECT COUNT(A) X, MAX(B) FILTER (WHERE A > 0) OVER () Z FROM T", "A");
    not_grouped(&mut st, "SELECT COUNT(A) X, MAX(B) OVER () Z FROM T", "B");
    not_grouped(&mut st, "SELECT COUNT(A) X, A FROM T", "A");
    assert!(rows(&mut st, "SELECT C, MAX(B) OVER (PARTITION BY C) Z FROM T GROUP BY C").is_empty());
    assert_eq!(rows(&mut st, "SELECT COUNT(*) X, ROW_NUMBER() OVER () Z FROM T"), ["0 | 1"]);
    // the column's trace SQL: its qualifier as written, quoted only when required
    not_grouped(&mut st, "SELECT COUNT(T.A) X, T.A FROM T", "T.A");
    not_grouped(&mut st, "SELECT COUNT(*) X, MAX(T.B) OVER () FROM T", "T.B");
    ok(&mut st, "CREATE TABLE \"lo\"(\"x\" INT)");
    not_grouped(&mut st, "SELECT COUNT(*), \"x\" FROM \"lo\"", "x");
}
