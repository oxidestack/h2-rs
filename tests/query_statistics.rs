//! `SET QUERY_STATISTICS` and `INFORMATION_SCHEMA.QUERY_STATISTICS` (`QueryStatisticsData`), as H2 2.3.230 answers
//! them (checked against tools/h2-2.3.230.jar): nothing is counted until it is on, the statement that turns it on is
//! not counted, a statement is counted by its text, the table lists at most QUERY_STATISTICS_MAX_ENTRIES entries.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn rows(st: &mut JdbcStatement, sql: &str) -> Vec<Vec<String>> {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    (0..rs.row_count()).map(|r| (0..rs.columns().len()).map(|c| rs.get_string(r, c).unwrap_or_default()).collect()).collect()
}

#[test]
fn statements_are_counted_by_text_while_it_is_on() {
    let c = JdbcConnection::connect("jdbc:h2:mem:query_stats", "sa", "").unwrap();
    let mut st = c.create_statement();
    st.execute_update("create table test(id int primary key, name varchar) as select x, space(10) from system_range(1, 50)")
        .unwrap();
    assert!(rows(&mut st, "select * from INFORMATION_SCHEMA.QUERY_STATISTICS").is_empty());
    st.execute_update("SET QUERY_STATISTICS TRUE").unwrap();
    for _ in 0..7 {
        rows(&mut st, "select * from test limit 10");
    }
    let r = rows(
        &mut st,
        "select SQL_STATEMENT, EXECUTION_COUNT, MIN_ROW_COUNT, MAX_ROW_COUNT, CUMULATIVE_ROW_COUNT, AVERAGE_ROW_COUNT, STD_DEV_ROW_COUNT, MIN_EXECUTION_TIME from INFORMATION_SCHEMA.QUERY_STATISTICS ORDER BY EXECUTION_COUNT desc",
    );
    assert_eq!(r[0], ["select * from test limit 10", "7", "0", "10", "70", "10.0", "0.0", "0.0"]);
    // the statements of this test are the only ones: SET ... TRUE was not counted, and the statistics query is
    // counted once it is over
    assert!(r.iter().all(|e| e[0] != "SET QUERY_STATISTICS TRUE"), "{r:?}");
    assert!(rows(&mut st, "select SQL_STATEMENT from INFORMATION_SCHEMA.QUERY_STATISTICS").iter().any(|e| e[0].starts_with("select SQL_STATEMENT, EXECUTION_COUNT")));
    st.execute_update("SET QUERY_STATISTICS FALSE").unwrap();
    assert!(rows(&mut st, "select * from INFORMATION_SCHEMA.QUERY_STATISTICS").is_empty());
}

#[test]
fn the_table_lists_at_most_the_maximum() {
    let c = JdbcConnection::connect("jdbc:h2:mem:query_stats_limit", "sa", "").unwrap();
    let mut st = c.create_statement();
    st.execute_update("create table test(id int primary key)").unwrap();
    st.execute_update("SET QUERY_STATISTICS_MAX_ENTRIES 200").unwrap();
    st.execute_update("SET QUERY_STATISTICS TRUE").unwrap();
    for i in 0..400 {
        rows(&mut st, &format!("select * from test where id = {i}"));
    }
    assert_eq!(rows(&mut st, "select count(*) from INFORMATION_SCHEMA.QUERY_STATISTICS"), [["200"]]);
    st.execute_update("SET QUERY_STATISTICS_MAX_ENTRIES 50").unwrap();
    for i in 0..100 {
        rows(&mut st, &format!("select * from test where id = {i}"));
    }
    assert_eq!(rows(&mut st, "select count(*) from INFORMATION_SCHEMA.QUERY_STATISTICS"), [["50"]]);
    assert_eq!(st.execute("SET QUERY_STATISTICS_MAX_ENTRIES 0").unwrap_err().error_code, 90008);
    assert_eq!(st.execute("SET QUERY_STATISTICS 2").unwrap_err().error_code, 90008);
}
