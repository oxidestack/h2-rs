//! `TestGeneralCommonTableQueries.testSimple3RowRecursiveQueryWithLazyEval` of H2 2.3.230. TestBase
//! ran embedded against tools/h2-2.3.230.jar passes it.

use h2database::jdbc::JdbcConnection;

/// `TestGeneralCommonTableQueries.testSimple3RowRecursiveQueryWithLazyEval` (the harness runs it in the client JVM,
/// where H2's own engine answers: engine guard): `config = new TestAll()` with `lazy` and `memory`, so the database is
/// `mem:commonTableExpressionQueries` with `LAZY_QUERY_EXECUTION=1` (TestBase.getURL); ten runs of the query, the
/// connection closed and reopened on the ninth (`testRepeatedQueryWithSetup`, `setupSQL` is a comment).
#[test]
fn test_simple3_row_recursive_query_with_lazy_eval() {
    let url = "jdbc:h2:mem:commonTableExpressionQueries;LAZY_QUERY_EXECUTION=1";
    let with_query = "select sum(n) from (\n    with recursive r(n) as (\n        (select 1) union all (select n+1 from r where n < 3) \n    )\n    select n from r \n)\n";
    let max_retries = 10;
    let mut conn = JdbcConnection::connect(url, "", "").unwrap();
    for tries in 1..=max_retries {
        let mut stat = conn.create_statement();
        stat.execute("--no config set").unwrap();
        stat.close();
        if tries == max_retries - 1 {
            conn.close().unwrap();
            conn = JdbcConnection::connect(url, "", "").unwrap();
        }
        let mut prep = conn.prepare_statement(with_query).unwrap();
        let rs = prep.execute_query().unwrap();
        assert_eq!(rs.columns().len(), 1);
        assert_eq!(rs.columns()[0].0, "SUM(N)", "iteration #{tries}");
        assert_eq!(rs.columns()[0].1, "BIGINT", "wrong type of column on iteration #{tries}");
        assert_eq!(rs.row_count(), 1);
        assert_eq!(rs.get_string(0, 0).as_deref(), Some("6"));
        prep.close();
    }
    conn.close().unwrap();
}
