//! `USE INDEX (...)` table hints, as H2 2.3.230's TestIndexHints exercises them (the statements and expected plan
//! fragments are verbatim from that class; the full plans below were read from the oracle jar): the hint limits the
//! planner to the listed indexes (`Table.isIndexExcludedByHints`), the plan prints it after the table and alias
//! (`TableFilter.getPlanSQL`), and a name that is no index of the table is `INDEX_NOT_FOUND_1` (42112) when the
//! statement is parsed (`Parser.parseIndexHints`).

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn db(name: &str) -> JdbcStatement {
    let c = JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap();
    let mut st = c.create_statement();
    for s in [
        "create table test (x int, y int)",
        "create index idx1 on test (x)",
        "create index idx2 on test (x, y)",
        "create index \"Idx3\" on test (y, x)",
    ] {
        st.execute_update(s).unwrap();
    }
    st
}

fn plan(st: &mut JdbcStatement, sql: &str) -> String {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    rs.get_string(0, 0).unwrap()
}

#[test]
fn quoted_identifier_hint_round_trips() {
    let mut st = db("index_hints_quoted");
    let p = plan(&mut st, "explain analyze select * from test use index(\"Idx3\") where x=1 and y=1");
    assert!(p.contains("/* PUBLIC.Idx3:"), "{p}");
    assert!(p.contains("USE INDEX (\"Idx3\")"), "{p}");
    let p = plan(&mut st, &format!("EXPLAIN ANALYZE {p}"));
    assert!(p.contains("/* PUBLIC.Idx3:"), "{p}");
    assert!(p.contains("USE INDEX (\"Idx3\")"), "{p}");
}

#[test]
fn single_name_and_alias() {
    let mut st = db("index_hints_single");
    let p = plan(&mut st, "explain select * from test use index(idx1) where x=1 and y=1");
    assert_eq!(
        p,
        "SELECT\n    \"PUBLIC\".\"TEST\".\"X\",\n    \"PUBLIC\".\"TEST\".\"Y\"\nFROM \"PUBLIC\".\"TEST\" USE INDEX (\"IDX1\")\n    \
         /* PUBLIC.IDX1: X = 1 */\nWHERE (\"X\" = 1)\n    AND (\"Y\" = 1)"
    );
    let p = plan(&mut st, "explain analyze select * from test t use index(idx2) where x=1 and y=1");
    assert!(p.contains("FROM \"PUBLIC\".\"TEST\" \"T\" USE INDEX (\"IDX2\")"), "{p}");
    assert!(p.contains("/* PUBLIC.IDX2:"), "{p}");
    // a schema qualified name is the index name
    let p = plan(&mut st, "explain select * from test use index(public.idx1) where x=1 and y=1");
    assert!(p.contains("USE INDEX (\"IDX1\")") && p.contains("/* PUBLIC.IDX1: X = 1 */"), "{p}");
}

#[test]
fn plan_lists_indexes_in_the_order_given() {
    let mut st = db("index_hints_order");
    let p = plan(&mut st, "explain analyze select * from test use index(idx1, idx2) where x=1 and y=1");
    assert!(p.contains("USE INDEX (\"IDX1\", \"IDX2\")"), "{p}");
    assert!(p.contains("/* PUBLIC.IDX2:"), "{p}");
    let p = plan(&mut st, "explain analyze select * from test use index(idx2, idx1) where x=1 and y=1");
    assert!(p.contains("USE INDEX (\"IDX2\", \"IDX1\")"), "{p}");
}

#[test]
fn empty_list_scans_the_table() {
    let mut st = db("index_hints_empty");
    let p = plan(&mut st, "explain analyze select * from test use index () where x=1 and y=1");
    assert!(p.contains("/* PUBLIC.TEST.tableScan"), "{p}");
    assert!(p.contains("USE INDEX ()"), "{p}");
    assert!(p.contains("/* scanCount: 1 */"), "{p}");
}

#[test]
fn unknown_index_is_42112() {
    let mut st = db("index_hints_unknown");
    let e = st.execute("explain analyze select * from test use index(idx_doesnt_exist) where x=1 and y=1").unwrap_err();
    assert_eq!(e.error_code, 42112);
    assert!(e.message().starts_with("Index \"IDX_DOESNT_EXIST\" not found; SQL statement:"), "{}", e.message());
}
