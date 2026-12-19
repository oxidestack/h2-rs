//! `CREATE` / `REFRESH` / `DROP MATERIALIZED VIEW` (`TestMaterializedView`): every expected answer
//! below was taken from H2 2.3.230 (tools/h2-2.3.230.jar) with the same statements.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn conn(name: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap()
}

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn code(st: &mut JdbcStatement, sql: &str) -> i32 {
    st.execute(sql).err().unwrap_or_else(|| panic!("{sql}: no error")).error_code
}

fn rows(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    (0..rs.row_count()).map(|r| rs.get_string(r, 0).unwrap_or_else(|| "null".into())).collect()
}

fn script(st: &mut JdbcStatement) -> String {
    rows(st, "script nodata nopasswords nosettings").join("\n")
}

#[test]
fn refresh_refills_the_underlying_table_and_dependents_keep_it() {
    let c = conn("matview_refresh");
    let mut st = c.create_statement();
    ok(&mut st, "create table test(a int primary key, b int)");
    ok(&mut st, "insert into test values(1, 1)");
    ok(&mut st, "create materialized view test_view as select a, b from test");
    assert_eq!(rows(&mut st, "select a from test_view"), ["1"]);
    ok(&mut st, "insert into test values(2, 2)");
    assert_eq!(rows(&mut st, "select a from test_view"), ["1"]);
    ok(&mut st, "refresh materialized view test_view");
    assert_eq!(rows(&mut st, "select a from test_view order by a"), ["1", "2"]);
    assert_eq!(rows(&mut st, "select a from \"TEST_VIEW$1\" order by a"), ["1", "2"]);
    // the source table and the underlying table are kept by the view
    let e = st.execute("drop table test").unwrap_err();
    assert_eq!(e.error_code, 90107);
    assert!(e.message().starts_with("Cannot drop \"TEST\" because \"TEST_VIEW\" depends on it"), "{}", e.message());
    let e = st.execute("drop table \"TEST_VIEW$1\"").unwrap_err();
    assert_eq!(e.error_code, 90107);
    assert!(
        e.message().starts_with("Cannot drop \"PUBLIC.\"\"TEST_VIEW$1\"\"\" because \"PUBLIC.TEST_VIEW\" depends on it"),
        "{}",
        e.message()
    );
    // the view takes part of the namespace of tables and views
    assert_eq!(code(&mut st, "create table test_view(x int)"), 42101);
    assert_eq!(code(&mut st, "create view test_view as select 1"), 90038);
    assert_eq!(code(&mut st, "create materialized view test_view as select a from test"), 90038);
    ok(&mut st, "create materialized view if not exists test_view as select a from test");
    assert_eq!(code(&mut st, "create or replace materialized view test_view as select a from test"), 42101);
    assert_eq!(code(&mut st, "drop synonym test_view"), 42102);
    assert_eq!(code(&mut st, "drop view test_view"), 90037);
    assert_eq!(code(&mut st, "refresh materialized view nope"), 42102);
    assert_eq!(code(&mut st, "refresh materialized view test"), 90037);
    assert_eq!(code(&mut st, "drop materialized view nope"), 90037);
    assert_eq!(code(&mut st, "drop materialized view test"), 90037);
    ok(&mut st, "drop materialized view if exists nope");
    // the tables
    assert_eq!(
        rows(&mut st, "select table_name || ' ' || table_type from information_schema.tables where table_schema = 'PUBLIC' order by table_name"),
        ["TEST BASE TABLE", "TEST_VIEW VIEW", "TEST_VIEW$1 BASE TABLE"]
    );
    assert_eq!(rows(&mut st, "select table_name from information_schema.views where table_schema = 'PUBLIC'"), ["TEST_VIEW"]);
    assert_eq!(rows(&mut st, "select count(*) from information_schema.synonyms"), ["0"]);
    // DROP drops the view and its table, and the views that read it
    ok(&mut st, "create view v as select * from test_view");
    ok(&mut st, "drop materialized view test_view");
    assert_eq!(rows(&mut st, "select count(*) from information_schema.tables where table_name like 'TEST_V%' or table_name = 'V'"), ["0"]);
    ok(&mut st, "drop table test");
}

#[test]
fn script_lists_the_view_before_its_table() {
    let c = conn("matview_script");
    let mut st = c.create_statement();
    ok(&mut st, "create table test(a int, b int)");
    ok(&mut st, "insert into test values(1, 1)");
    ok(&mut st, "create materialized view test_view as select a, b from test");
    ok(&mut st, "create schema s2");
    ok(&mut st, "create materialized view s2.mv as select * from test");
    let sc = script(&mut st);
    assert!(
        sc.contains(
            "CREATE FORCE MATERIALIZED VIEW \"PUBLIC\".\"TEST_VIEW\" AS\nselect a, b from test;\nCREATE MEMORY TABLE \"PUBLIC\".\"TEST_VIEW$1\"(\n    \"A\" INTEGER,\n    \"B\" INTEGER\n);\n-- 1 +/- SELECT COUNT(*) FROM PUBLIC.\"TEST_VIEW$1\";"
        ),
        "{sc}"
    );
    assert!(sc.contains("CREATE FORCE MATERIALIZED VIEW \"S2\".\"MV\" AS\nselect * from test;"), "{sc}");
    // the schema keeps its view and the view's table
    let e = st.execute("drop schema s2 restrict").unwrap_err();
    assert_eq!(e.error_code, 90107);
    assert!(e.message().starts_with("Cannot drop \"S2\" because \"MV$1, MV\" depends on it"), "{}", e.message());
    // dropping the source with CASCADE leaves the view
    ok(&mut st, "drop table test cascade");
    assert_eq!(rows(&mut st, "select count(*) from test_view"), ["1"]);
}

#[test]
fn the_view_survives_reopening_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/db", dir.path().display());
    {
        let mut c = JdbcConnection::connect(&url, "sa", "").unwrap();
        let mut st = c.create_statement();
        ok(&mut st, "create table test(a int, b int)");
        ok(&mut st, "insert into test values(1, 1)");
        ok(&mut st, "create materialized view test_view as select a, b from test");
        ok(&mut st, "insert into test values(2, 2)");
        c.close().unwrap();
    }
    let mut c = JdbcConnection::connect(&url, "sa", "").unwrap();
    let mut st = c.create_statement();
    assert_eq!(rows(&mut st, "select a from test_view"), ["1"]);
    ok(&mut st, "refresh materialized view test_view");
    assert_eq!(rows(&mut st, "select a from test_view order by a"), ["1", "2"]);
    assert!(script(&mut st).contains("CREATE FORCE MATERIALIZED VIEW \"PUBLIC\".\"TEST_VIEW\" AS\nselect a, b from test;"));
    assert_eq!(code(&mut st, "drop table test"), 90107);
    ok(&mut st, "drop materialized view test_view");
    ok(&mut st, "drop table test");
    c.close().unwrap();
}
