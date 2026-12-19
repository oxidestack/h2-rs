//! Planner leftovers of an earlier change: the plan of `_ROWID_ = const` on a scan plan, and a `&&`
//! condition pushed into a view. Statements run on h2-rs and on H2 2.3.230 (`tools/h2-2.3.230.jar`) and the answers
//! (plans included) are compared exactly. `PLANNER_DUMP=<dir>` writes both answers of a failing `compare` there.

mod common;

use common::{h2_tool, path_str};
use h2database::jdbc::JdbcConnection;

fn run_rs(url: &str, statements: &[&str]) -> String {
    let mut c = JdbcConnection::connect(url, "", "").unwrap();
    let mut st = c.create_statement();
    let mut out = String::new();
    for sql in statements {
        // `--SLEEP <ms>`: a pause in the session (H2Tool does the same), for time-dependent caches
        if let Some(ms) = sql.strip_prefix("--SLEEP ") {
            std::thread::sleep(std::time::Duration::from_millis(ms.parse().unwrap()));
            continue;
        }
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

fn compare(statements: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let h2 = path_str(&dir.path().join("h2")).to_string();
    let rs = path_str(&dir.path().join("rs")).to_string();
    let args: Vec<String> = ["exec".to_string(), format!("{h2};DB_CLOSE_DELAY=0"), String::new(), String::new()]
        .into_iter()
        .chain(statements.iter().map(|s| s.to_string()))
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let expected = h2_tool(&args);
    let actual = run_rs(&format!("jdbc:h2:{rs};DB_CLOSE_DELAY=0"), statements);
    if let Ok(d) = std::env::var("PLANNER_DUMP") {
        std::fs::write(format!("{d}/rs.txt"), &actual).unwrap();
        std::fs::write(format!("{d}/h2.txt"), &expected).unwrap();
    }
    assert_eq!(actual, expected, "h2-rs (left) and H2 (right) answer differently");
}

#[test]
fn rowid_equals_constant_on_a_scan_plan() {
    compare(&[
        "CREATE TABLE T(ID INT, V INT)",
        "INSERT INTO T VALUES (1, 1), (2, 2), (5, 5)",
        "EXPLAIN SELECT * FROM T WHERE _ROWID_ = 5",
        "EXPLAIN SELECT * FROM T WHERE 5 = _ROWID_",
        "EXPLAIN SELECT * FROM T WHERE _ROWID_ > 2",
        "EXPLAIN SELECT * FROM T WHERE _ROWID_ BETWEEN 1 AND 2",
        "SELECT * FROM T WHERE _ROWID_ = 5",
        "CREATE TABLE P(ID INT PRIMARY KEY, V INT)",
        "INSERT INTO P VALUES (1, 1), (5, 5)",
        "EXPLAIN SELECT * FROM P WHERE _ROWID_ = 5",
        "CREATE TABLE S(ID INT, G GEOMETRY)",
        "CREATE SPATIAL INDEX ON S(G)",
        "INSERT INTO S VALUES (1, 'POINT(1 1)'), (5, 'POINT(2 2)')",
        "EXPLAIN SELECT * FROM S WHERE _ROWID_ = 5",
        "EXPLAIN SELECT * FROM S WHERE _ROWID_ = 5 AND G && 'POINT(2 2)'",
        "SELECT ID FROM S WHERE _ROWID_ = 5",
    ]);
}

/// `ViewIndex` (`RegularQueryExpressionIndex`): the outer filter's index conditions become `?n` parameters of a copy of
/// the view's query (`Query.addGlobalCondition`), which is planned again and printed.
#[test]
fn spatial_condition_pushed_into_a_view() {
    compare(&[
        "CREATE TABLE TEST(ID INT, POLY GEOMETRY)",
        "CREATE SPATIAL INDEX IDX ON TEST(POLY)",
        "INSERT INTO TEST VALUES (1, 'POLYGON((0 0, 2 0, 2 2, 0 2, 0 0))'), (2, 'POLYGON((5 5, 7 5, 7 7, 5 7, 5 5))')",
        "CREATE VIEW TEST_VIEW AS SELECT * FROM TEST",
        "EXPLAIN SELECT * FROM TEST_VIEW WHERE POLY && 'POINT(1 1)'",
        "SELECT ID FROM TEST_VIEW WHERE POLY && 'POINT(1 1)'",
        "EXPLAIN SELECT * FROM TEST_VIEW WHERE ID = 1",
        "EXPLAIN SELECT * FROM (SELECT * FROM TEST) WHERE POLY && 'POINT(1 1)'",
    ]);
}

const VIEW_SETUP: [&str; 7] = [
    "CREATE TABLE T(ID INT, A INT, B INT)",
    "CREATE INDEX TA ON T(A)",
    "INSERT INTO T VALUES (1, 1, 1), (2, 2, 2), (3, 2, 0)",
    "CREATE TABLE U(ID INT, A INT)",
    "CREATE VIEW V AS SELECT * FROM T WHERE B > 0",
    "CREATE VIEW V2 AS SELECT ID, A FROM V",
    "INSERT INTO U VALUES (1, 1), (2, 2)",
];

fn compare_with_setup(statements: &[&str]) {
    let all: Vec<&str> = VIEW_SETUP.iter().copied().chain(statements.iter().copied()).collect();
    compare(&all);
}

#[test]
fn view_conditions_equality_range_in() {
    compare_with_setup(&[
        "EXPLAIN SELECT * FROM V WHERE A = 1",
        "EXPLAIN SELECT * FROM V WHERE A BETWEEN 1 AND 2",
        "EXPLAIN SELECT * FROM V WHERE A = 1 AND ID > 3",
        "EXPLAIN SELECT * FROM V WHERE A IN (1, 2)",
        "EXPLAIN SELECT * FROM V WHERE A IN (1, 2) AND ID = 3",
        "EXPLAIN SELECT * FROM V WHERE A > 1 AND A < 5 AND A = 3",
        "EXPLAIN SELECT * FROM V WHERE A = 1 AND A = 2 AND ID = 3",
        "EXPLAIN SELECT * FROM V WHERE A = 1 OR A = 2",
        "EXPLAIN SELECT * FROM V WHERE A IS NULL",
        "EXPLAIN SELECT * FROM V WHERE A = 1 AND 1 = 0",
        "EXPLAIN SELECT * FROM V",
        // last: a view index is cached by its masks and keeps the scan counts of its runs (class (c))
        "SELECT * FROM V WHERE A = 1",
    ]);
}

#[test]
fn view_conditions_in_joins_and_nested_views() {
    compare_with_setup(&[
        "EXPLAIN SELECT * FROM U JOIN V ON U.A = V.A",
        "EXPLAIN SELECT * FROM V2 WHERE A = 1",
        "EXPLAIN SELECT * FROM V X, V Y WHERE X.A = Y.A AND X.ID = 1",
        "SELECT U.ID, V.ID FROM U JOIN V ON U.A = V.A ORDER BY 1, 2",
    ]);
}

#[test]
fn derived_table_conditions() {
    compare_with_setup(&[
        "EXPLAIN SELECT * FROM (SELECT ID, A + 1 X FROM T) WHERE X = 1",
        "EXPLAIN SELECT * FROM (SELECT ID, A FROM T WHERE B = ?) WHERE A = ?",
        "EXPLAIN SELECT * FROM (SELECT DISTINCT A FROM T) WHERE A = 1",
        "EXPLAIN SELECT * FROM (SELECT A FROM T LIMIT 5) WHERE A = 1",
        "EXPLAIN SELECT * FROM (SELECT ID, ROWNUM() R FROM T) WHERE R = 1",
    ]);
}

#[test]
fn group_and_window_view_conditions() {
    compare_with_setup(&[
        "EXPLAIN SELECT * FROM (SELECT A, COUNT(*) C FROM T GROUP BY A) WHERE A = 1 AND C > 1",
        "EXPLAIN SELECT * FROM (SELECT A, COUNT(*) C FROM T GROUP BY A) WHERE C > 1",
        "EXPLAIN SELECT * FROM (SELECT A, COUNT(*) C FROM T GROUP BY A HAVING COUNT(*) > 0) WHERE C > 1 AND A = 2",
        "EXPLAIN SELECT * FROM (SELECT COUNT(*) C FROM T) WHERE C > 1",
        "EXPLAIN SELECT * FROM (SELECT ID, ROW_NUMBER() OVER () R FROM T) WHERE R = 1",
        "EXPLAIN SELECT * FROM (SELECT ID, ROW_NUMBER() OVER () R FROM T) WHERE ID = 1",
        "SELECT * FROM (SELECT A, COUNT(*) C FROM T GROUP BY A) WHERE C > 1",
    ]);
}

#[test]
fn view_conditions_more_view_shapes() {
    compare(&[
        "CREATE TABLE T(ID INT, A INT, B INT, S VARCHAR(10))",
        "CREATE INDEX TA ON T(A)",
        "CREATE TABLE U(ID INT, A INT)",
        "CREATE VIEW VJ AS SELECT T.ID, T.A, T.B, U.ID UID FROM T JOIN U ON T.A = U.A",
        "CREATE VIEW VO AS SELECT * FROM T ORDER BY A",
        "CREATE VIEW VS AS SELECT ID, (SELECT MAX(A) FROM U) M FROM T",
        "EXPLAIN SELECT * FROM VJ WHERE A = 1",
        "EXPLAIN SELECT * FROM VO WHERE A = 1",
        "EXPLAIN SELECT * FROM VS WHERE M = 1",
        "EXPLAIN SELECT * FROM U LEFT JOIN VO ON U.A = VO.A",
        "EXPLAIN SELECT * FROM VO WHERE S = 'x'",
        "EXPLAIN SELECT * FROM VO WHERE A = '1'",
        "EXPLAIN SELECT * FROM VO WHERE S LIKE 'x%'",
        "EXPLAIN SELECT * FROM VO WHERE A IN (SELECT ID FROM U)",
        "EXPLAIN SELECT * FROM VO WHERE A = (SELECT MAX(ID) FROM U)",
        "EXPLAIN SELECT * FROM VO WHERE A IS NOT DISTINCT FROM 3",
        "EXPLAIN SELECT * FROM VO WHERE ID = 1 AND B = 2",
        "EXPLAIN SELECT * FROM VO WHERE ID = ?",
        "EXPLAIN SELECT * FROM VO WHERE ID = ? AND A = ? AND B > ?",
        "EXPLAIN SELECT * FROM (SELECT * FROM VO WHERE B = ?) WHERE ID = ?",
        "EXPLAIN SELECT * FROM VO V1 WHERE EXISTS(SELECT 1 FROM VO V2 WHERE V2.A = V1.A)",
        "EXPLAIN SELECT * FROM T WHERE A IN (SELECT A FROM VO WHERE ID = 1)",
        "EXPLAIN SELECT * FROM (SELECT A, SUM(B) SB FROM T GROUP BY A, S) WHERE SB = 1",
        "EXPLAIN SELECT * FROM (SELECT DISTINCT ON(A) A, ID FROM T) WHERE ID = 1",
        "EXPLAIN SELECT * FROM (SELECT A FROM T) X WHERE X.A = 1 AND X.A > 0",
        "EXPLAIN SELECT * FROM (SELECT A, A AS A2 FROM T) X WHERE X.A2 = 1",
        "EXPLAIN SELECT * FROM (SELECT 1 AS X, A FROM T) WHERE X = 1",
        "EXPLAIN SELECT * FROM (SELECT * FROM T) WHERE ID = 1 ORDER BY A",
    ]);
}

const UNION_SETUP: [&str; 9] = [
    "CREATE TABLE T(ID INT, A INT, B INT)",
    "CREATE INDEX TA ON T(A)",
    "INSERT INTO T VALUES (1, 1, 1), (2, 2, 2), (3, 2, 0)",
    "CREATE TABLE U(ID INT, A INT)",
    "INSERT INTO U VALUES (1, 1), (2, 2)",
    "CREATE VIEW VU AS SELECT ID, A FROM T UNION ALL SELECT ID, A FROM U",
    "CREATE VIEW VD AS SELECT ID, A FROM T WHERE B > 0 UNION SELECT ID, A FROM U",
    "CREATE VIEW VI AS SELECT ID, A FROM T INTERSECT SELECT ID, A FROM U",
    "CREATE VIEW VX AS SELECT ID, A FROM T EXCEPT SELECT ID, A FROM U",
];

fn compare_with_union_setup(statements: &[&str]) {
    let all: Vec<&str> = UNION_SETUP.iter().copied().chain(statements.iter().copied()).collect();
    compare(&all);
}

/// `SelectUnion.addGlobalCondition` / `allowGlobalConditions`: a view over a set operation adds the
/// conditions to both sides.
#[test]
fn union_view_conditions() {
    compare_with_union_setup(&[
        "EXPLAIN SELECT * FROM VU WHERE A = 1",
        "EXPLAIN SELECT * FROM VU WHERE A BETWEEN 1 AND 2",
        "EXPLAIN SELECT * FROM VU WHERE A = 1 AND ID > 3",
        "EXPLAIN SELECT * FROM VU WHERE A IN (1, 2)",
        "EXPLAIN SELECT * FROM VU WHERE A IN (1, 2) AND ID = 3",
        "EXPLAIN SELECT * FROM VU WHERE A = 1 OR A = 2",
        "EXPLAIN SELECT * FROM VU WHERE A IS NULL",
        "EXPLAIN SELECT * FROM VU WHERE A = 1 AND 1 = 0",
        "EXPLAIN SELECT * FROM VU",
        "EXPLAIN SELECT * FROM VD WHERE A = 1",
        "EXPLAIN SELECT * FROM VI WHERE A = 1 AND ID = 2",
        "EXPLAIN SELECT * FROM VX WHERE A > 1",
        "EXPLAIN SELECT * FROM VU WHERE A = ?",
        "EXPLAIN SELECT * FROM VU X, U WHERE X.A = U.A",
        "SELECT * FROM VU WHERE A = 1 ORDER BY 1, 2",
    ]);
}

#[test]
fn union_and_values_view_shapes() {
    compare_with_union_setup(&[
        "CREATE VIEW V3 AS SELECT ID, A FROM T UNION ALL SELECT ID, A FROM U UNION SELECT ID, B FROM T",
        "CREATE VIEW VN AS SELECT ID, A FROM T EXCEPT (SELECT ID, A FROM U INTERSECT SELECT ID, A FROM T)",
        "CREATE VIEW VL AS SELECT ID, A FROM T UNION ALL SELECT ID, A FROM U LIMIT 2",
        "CREATE VIEW VO AS SELECT ID, A FROM T UNION ALL SELECT ID, A FROM U ORDER BY 2",
        "CREATE VIEW VS AS SELECT ID, A FROM T UNION ALL (SELECT ID, A FROM U LIMIT 1)",
        "CREATE VIEW VG AS SELECT A, COUNT(*) C FROM T GROUP BY A UNION ALL SELECT A, ID FROM U",
        "CREATE VIEW VR AS SELECT ID, ROWNUM() R FROM T UNION ALL SELECT ID, A FROM U",
        "CREATE VIEW VW AS SELECT ID, ROW_NUMBER() OVER () R FROM T UNION ALL SELECT ID, A FROM U",
        "CREATE VIEW VV AS VALUES (1, 2), (3, 4)",
        "CREATE VIEW VVU AS VALUES (1, 2) UNION ALL SELECT ID, A FROM U",
        "CREATE VIEW VE AS SELECT ID, A FROM T WHERE B = 1 UNION ALL SELECT ID, A FROM U WHERE ID = 1",
        "EXPLAIN SELECT * FROM V3 WHERE A = 1",
        "EXPLAIN SELECT * FROM V3 WHERE ID > 1 AND A < 3",
        "EXPLAIN SELECT * FROM VN WHERE A = 1",
        "EXPLAIN SELECT * FROM VL WHERE A = 1",
        "EXPLAIN SELECT * FROM VO WHERE A = 1",
        "EXPLAIN SELECT * FROM VS WHERE A = 1",
        "EXPLAIN SELECT * FROM VG WHERE A = 1 AND C > 1",
        "EXPLAIN SELECT * FROM VR WHERE R = 1",
        "EXPLAIN SELECT * FROM VW WHERE R = 1 AND ID = 2",
        "EXPLAIN SELECT * FROM VV WHERE C1 = 1",
        "EXPLAIN SELECT * FROM VV WHERE C1 = 1 AND 1 = 0",
        "EXPLAIN SELECT * FROM VVU WHERE C1 = 1",
        "EXPLAIN SELECT * FROM VE WHERE A = 1 AND ID = 2",
        "EXPLAIN SELECT * FROM (VALUES (1, 2), (3, 4)) X(P, Q) WHERE P = 1",
        "EXPLAIN SELECT * FROM (VALUES (1, 2), (3, 4)) X WHERE C1 = 1 AND C2 > 0",
        "EXPLAIN SELECT * FROM (VALUES (1, 2), (3, 4)) X(P, Q) WHERE Q > 1 AND Q < 5 AND P IN (1, 2)",
        "EXPLAIN SELECT * FROM (VALUES (1, 2), (3, 4)) X(P, Q) WHERE Q IN (1, 2) AND P = 1",
        "EXPLAIN SELECT * FROM (VALUES (1, 2)) X(P, Q), (VALUES (1)) Y WHERE X.P = Y.C1",
        "EXPLAIN SELECT * FROM (VALUES (1, 2), (3, 4)) X(P, Q) WHERE P = 1 AND 1 = 0",
        "EXPLAIN SELECT * FROM (VALUES (1, 2), (3, 4)) X(P, Q) WHERE P = ?",
        "EXPLAIN SELECT * FROM (VALUES (1, 2), (3, 4) ORDER BY 1) X(P, Q) WHERE P = 1",
        "EXPLAIN SELECT * FROM (VALUES (1, 2) UNION ALL VALUES (3, 4)) X(P, Q) WHERE P = 1",
        "EXPLAIN SELECT * FROM (SELECT 1, 2) X(P, Q) WHERE P = 1",
        "EXPLAIN SELECT * FROM (SELECT ID, A FROM T UNION SELECT ID, A FROM U) WHERE A IN (1, 2)",
        "EXPLAIN SELECT * FROM (SELECT ID, A FROM T WHERE B = ? UNION ALL SELECT ID, A FROM U WHERE ID = ?) WHERE A = ?",
        "EXPLAIN SELECT * FROM VU WHERE A = (SELECT MAX(ID) FROM U)",
        "EXPLAIN SELECT * FROM T WHERE A IN (SELECT A FROM VU WHERE ID = 1)",
        "EXPLAIN SELECT * FROM VU V1 JOIN VD V2 ON V1.A = V2.A WHERE V1.ID = 1",
        "SELECT * FROM VO WHERE A = 1 ORDER BY 1",
    ]);
}

/// H2 adds the conditions to both sides of a union view even when the union has its own LIMIT (`SelectUnion.
/// allowGlobalConditions` does not look at it), so the limit applies to the filtered rows: a result, not a plan, that
/// h2-rs still gets differently (it filters the limited rows). Proposed as its own ticket.
#[test]
fn limited_union_view_filters_before_the_limit() {
    compare_with_union_setup(&[
        "CREATE VIEW VL AS SELECT ID, A FROM T UNION ALL SELECT ID, A FROM U LIMIT 2",
        "SELECT * FROM VL WHERE A = 1 ORDER BY 1",
        "SELECT * FROM (SELECT ID, A FROM T UNION ALL SELECT ID, A FROM U LIMIT 2) WHERE A = 1 ORDER BY 1",
        "SELECT * FROM VL WHERE A >= 1 AND ID < 100 ORDER BY 1, 2",
        "SELECT * FROM VL WHERE A IN (1, 2) ORDER BY 1, 2",
        "SELECT * FROM VL WHERE A = 1 AND A = 2",
        "SELECT * FROM VL WHERE ID = 2",
        "SELECT * FROM (SELECT ID, SUM(A) S FROM T GROUP BY ID UNION ALL SELECT ID, A FROM U LIMIT 2) WHERE S = 2 ORDER BY 1",
        "SELECT * FROM (SELECT ID, A FROM T WHERE B > 0 UNION ALL SELECT ID, A FROM U LIMIT 2) WHERE ID = 2 ORDER BY 1",
        "SELECT * FROM VL WHERE A IN (2, 1, 2, NULL) ORDER BY 1, 2",
        "SELECT * FROM VL WHERE A IN (2, 1) AND ID >= 1 ORDER BY 1, 2",
        "SELECT * FROM VL WHERE ID = 1 AND A IN (2, 1) ORDER BY 1, 2",
        "SELECT * FROM VL WHERE A IN (1, 2) AND A IN (2, 3) ORDER BY 1, 2",
        "SELECT * FROM VL WHERE A IS NULL",
        "SELECT * FROM (SELECT ID, A FROM T UNION SELECT ID, A FROM U OFFSET 1 ROW FETCH FIRST 2 ROWS ONLY) WHERE A = 1 ORDER BY 1",
    ]);
}

const COST_SETUP: [&str; 8] = [
    "CREATE TABLE BIG(ID INT PRIMARY KEY, A INT)",
    "CREATE TABLE SMALL(ID INT PRIMARY KEY, A INT)",
    "CREATE TABLE MID(ID INT PRIMARY KEY, A INT, B INT)",
    "INSERT INTO BIG SELECT X, X FROM SYSTEM_RANGE(1, 1000)",
    "INSERT INTO SMALL SELECT X, X FROM SYSTEM_RANGE(1, 3)",
    "INSERT INTO MID SELECT X, X, X FROM SYSTEM_RANGE(1, 50)",
    "CREATE VIEW VB AS SELECT * FROM BIG",
    "CREATE VIEW VS AS SELECT * FROM SMALL",
];

fn compare_with_cost_setup(statements: &[&str]) {
    let all: Vec<&str> = COST_SETUP.iter().copied().chain(statements.iter().copied()).collect();
    compare(&all);
}

/// A view costs what its query costs (`RegularQueryExpressionIndex.getCost` = `query.getCost()`), so the join order
/// puts the cheap view first whatever the order in the FROM list.
#[test]
fn join_order_follows_the_costs_of_views() {
    compare_with_cost_setup(&[
        "EXPLAIN SELECT * FROM VB, VS WHERE VB.A = VS.A",
        "EXPLAIN SELECT * FROM VS, VB WHERE VB.A = VS.A",
        "EXPLAIN SELECT * FROM VB, VS",
        "EXPLAIN SELECT * FROM VS, VB",
        "CREATE VIEW VM AS SELECT * FROM MID WHERE B > 5",
        "EXPLAIN SELECT * FROM VB, VM, VS WHERE VB.A = VM.A AND VM.A = VS.A",
        "EXPLAIN SELECT * FROM VM, VB, VS",
        "EXPLAIN SELECT * FROM VB, MID, VS",
        "EXPLAIN SELECT * FROM MID, VB, SMALL",
        "EXPLAIN SELECT * FROM VB JOIN VS ON VB.A = VS.A",
        "EXPLAIN SELECT * FROM (SELECT * FROM BIG) D1, (SELECT * FROM SMALL) D2",
        "EXPLAIN SELECT * FROM (SELECT * FROM SMALL) D2, (SELECT * FROM BIG) D1",
        "CREATE VIEW VN AS SELECT * FROM VB WHERE A < 10",
        "EXPLAIN SELECT * FROM VN, VS",
        "EXPLAIN SELECT * FROM VB, VN",
        "EXPLAIN SELECT * FROM VB, VS WHERE VB.ID = 5",
        "EXPLAIN SELECT * FROM VB, VS WHERE VB.ID = 5 AND VS.ID = VB.A",
    ]);
}

/// H2 keeps a `ViewIndex` per (view, masks) in the session: a plan after a run of the same view with the same masks
/// shows that run's `scanCount` inside the pushed query, and the cached plan outlives DML.
#[test]
fn view_index_cache_shows_the_scan_counts_of_earlier_runs() {
    compare_with_setup(&[
        "SELECT * FROM V WHERE A = 1",
        "EXPLAIN SELECT * FROM V WHERE A = 1",
        "EXPLAIN SELECT * FROM V WHERE A IN (1, 2)",
        "SELECT * FROM V WHERE A = 2",
        "EXPLAIN SELECT * FROM V WHERE A = 1",
        "INSERT INTO T SELECT X, X, X FROM SYSTEM_RANGE(10, 30)",
        "SELECT * FROM V WHERE A = 2",
        "EXPLAIN SELECT * FROM V WHERE A = 1",
        "EXPLAIN SELECT * FROM V WHERE ID = 1",
        "SELECT * FROM V WHERE ID > 1",
        "EXPLAIN SELECT * FROM V WHERE ID > 1",
        "EXPLAIN SELECT * FROM V",
        "SELECT * FROM V",
        "EXPLAIN SELECT * FROM V",
        "EXPLAIN ANALYZE SELECT * FROM V WHERE A = 2",
        "EXPLAIN ANALYZE SELECT * FROM (SELECT * FROM T WHERE B > 0) WHERE A = 2",
        "DROP VIEW V2",
        "DROP VIEW V",
        "CREATE VIEW V AS SELECT * FROM T WHERE B > 0",
        "EXPLAIN SELECT * FROM V WHERE A = 1",
    ]);
}

const NESTED_SETUP: [&str; 9] = [
    "CREATE TABLE T(ID INT, A INT, B INT)",
    "CREATE INDEX TA ON T(A)",
    "INSERT INTO T VALUES (1, 1, 1), (2, 2, 2), (3, NULL, 1)",
    "CREATE TABLE U(ID INT, A INT)",
    "INSERT INTO U VALUES (1, NULL), (2, NULL)",
    "CREATE VIEW V AS SELECT * FROM T WHERE B > 0",
    "CREATE VIEW VN AS SELECT * FROM V WHERE ID > 0",
    "CREATE VIEW VD AS SELECT * FROM (SELECT * FROM T WHERE B > 0) WHERE ID > 0",
    "CREATE VIEW VX AS SELECT * FROM V UNION ALL SELECT * FROM V",
];

fn compare_with_nested_setup(statements: &[&str]) {
    let all: Vec<&str> = NESTED_SETUP.iter().copied().chain(statements.iter().copied()).collect();
    compare(&all);
}

/// A view inside a pushed view keeps its own `ViewIndex` per masks and the `scanCount`s of its last run.
#[test]
fn nested_views_keep_their_scan_counts() {
    compare_with_nested_setup(&[
        "SELECT * FROM VN WHERE A = 1",
        "EXPLAIN SELECT * FROM VN WHERE A = 1",
        "EXPLAIN SELECT * FROM VN WHERE ID = 2",
        "SELECT * FROM VN WHERE ID = 2",
        "EXPLAIN SELECT * FROM VN WHERE ID = 2",
        "SELECT * FROM VD WHERE A = 2",
        "EXPLAIN SELECT * FROM VD WHERE A = 2",
        "SELECT * FROM VX WHERE A = 2",
        "EXPLAIN SELECT * FROM VX WHERE A = 2",
        "SELECT * FROM VN",
        "EXPLAIN SELECT * FROM VN",
        "EXPLAIN SELECT * FROM V WHERE A = 1",
    ]);
}

/// A NULL value for an index condition of a view (a join row with a NULL column).
#[test]
fn null_values_of_view_conditions() {
    compare_with_nested_setup(&[
        "SELECT * FROM U JOIN V ON U.A = V.A",
        "EXPLAIN SELECT * FROM U JOIN V ON U.A = V.A",
        "SELECT * FROM U JOIN VN ON U.A = VN.A",
        "EXPLAIN SELECT * FROM U JOIN VN ON U.A = VN.A",
        "SELECT * FROM U JOIN V ON U.A > V.A",
        "EXPLAIN SELECT * FROM U JOIN V ON U.A > V.A",
        "SELECT * FROM U JOIN V ON U.A IS NOT DISTINCT FROM V.A",
        "EXPLAIN SELECT * FROM U JOIN V ON U.A IS NOT DISTINCT FROM V.A",
        "SELECT * FROM V WHERE A = NULL",
        "EXPLAIN SELECT * FROM V WHERE A = NULL",
        "SELECT * FROM V WHERE A IN (NULL, 1)",
        "EXPLAIN SELECT * FROM V WHERE A IN (NULL, 1)",
        "SELECT * FROM V WHERE A BETWEEN NULL AND 3",
        "EXPLAIN SELECT * FROM V WHERE A BETWEEN NULL AND 3",
    ]);
}

/// `Table.isQueryComparable`: a view or derived table with a ROWNUM / window column takes no index condition in a plan
///.
#[test]
fn explain_of_non_comparable_views() {
    compare_with_nested_setup(&[
        "CREATE VIEW VR AS SELECT ID, A, ROWNUM() R FROM T",
        "CREATE VIEW VW AS SELECT ID, A, ROW_NUMBER() OVER (ORDER BY ID) R FROM T",
        "EXPLAIN SELECT * FROM VR WHERE A = 1",
        "EXPLAIN SELECT * FROM VR WHERE R = 1",
        "EXPLAIN SELECT * FROM VW WHERE A = 1",
        "EXPLAIN SELECT * FROM VW WHERE R = 1",
        "SELECT * FROM VR WHERE A = 2",
        "EXPLAIN SELECT * FROM VR WHERE A = 2",
        "EXPLAIN SELECT * FROM (SELECT ID, A, ROWNUM() R FROM T) WHERE A = 1",
        "EXPLAIN SELECT * FROM (SELECT ID, A, ROW_NUMBER() OVER () R FROM T) WHERE A = 1",
        "EXPLAIN SELECT * FROM U JOIN VR ON U.A = VR.A",
        "EXPLAIN SELECT * FROM U JOIN VW ON U.A = VW.A",
        "EXPLAIN SELECT * FROM (SELECT ID, A, @X := 1 Y FROM T) WHERE A = 1",
        // a derived table of a query with a ROWNUM / window column takes no comparison, a view over one neither (the
        // top query of `DerivedTable.isQueryComparable`); IN lists still make conditions
        "SELECT NR FROM (SELECT ROWNUM() AS NR, D.ID AS ID FROM (SELECT ID FROM T ORDER BY A) AS D) AS B WHERE B.ID = 2",
        "EXPLAIN SELECT NR FROM (SELECT ROWNUM() AS NR, D.ID AS ID FROM (SELECT ID FROM T ORDER BY A) AS D) AS B WHERE B.ID = 2",
        "SELECT NR FROM (SELECT ROW_NUMBER() OVER () AS NR, D.ID AS ID FROM (SELECT ID FROM T ORDER BY A) AS D) AS B WHERE B.ID = 2",
        "SELECT NR FROM (SELECT ROWNUM() AS NR, D.ID AS ID FROM (SELECT ID FROM T ORDER BY A) AS D) AS B WHERE B.ID IN (1, 2)",
        "EXPLAIN SELECT NR FROM (SELECT ROWNUM() AS NR, D.ID AS ID FROM (SELECT ID FROM T ORDER BY A) AS D) AS B WHERE B.ID IN (1, 2)",
        "CREATE VIEW VQ AS SELECT ROWNUM() AS NR, D.ID AS ID FROM (SELECT ID FROM T ORDER BY A) AS D",
        "SELECT * FROM VQ WHERE ID = 2",
        "EXPLAIN SELECT * FROM VQ WHERE ID = 2",
        "SELECT * FROM VR WHERE A IN (2, 3)",
        "EXPLAIN SELECT * FROM VR WHERE A IN (2, 3)",
        "EXPLAIN SELECT * FROM (SELECT * FROM T) WHERE A = 2 AND ROWNUM() < 5",
        "EXPLAIN SELECT ROWNUM(), * FROM (SELECT * FROM T) WHERE A = 2",
    ]);
}

/// The view index cache entry expires after `VIEW_COST_CACHE_MAX_AGE` (10 s): a plan shows the scan counts of a run
/// only while the entry lives.
#[test]
fn view_index_expires_after_ten_seconds() {
    compare_with_nested_setup(&[
        "SELECT * FROM V WHERE A = 1",
        "EXPLAIN SELECT * FROM V WHERE A = 1",
        "SELECT * FROM VN WHERE A = 2",
        "--SLEEP 9000",
        "EXPLAIN SELECT * FROM V WHERE A = 1",
        "--SLEEP 2500",
        "EXPLAIN SELECT * FROM V WHERE A = 1",
        "EXPLAIN SELECT * FROM VN WHERE A = 2",
        "SELECT * FROM V WHERE A = 2",
        "EXPLAIN SELECT * FROM V WHERE A = 2",
    ]);
}

/// The same NULL bounds on a plain table with an index, which IndexCursor handles for every table.
#[test]
fn null_bounds_on_a_table_index() {
    compare_with_nested_setup(&[
        "SELECT * FROM U JOIN T ON U.A > T.A",
        "EXPLAIN SELECT * FROM U JOIN T ON U.A > T.A",
        "SELECT * FROM U JOIN T ON U.A < T.A",
        "EXPLAIN SELECT * FROM U JOIN T ON U.A < T.A",
        "EXPLAIN SELECT * FROM T WHERE A BETWEEN NULL AND 3",
        "SELECT * FROM T WHERE A BETWEEN NULL AND 3",
        "EXPLAIN SELECT * FROM T WHERE A BETWEEN NULL AND 3",
    ]);
}
