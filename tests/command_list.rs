//! `CommandList` (several statements in one command) and the parameters of a command. Every expected
//! answer below was taken from H2 2.3.230 (tools/h2-2.3.230.jar) with the same statements: for each pair of
//! statements, each of execute / executeQuery / executeUpdate, on a Statement and on a PreparedStatement, the answer
//! and the rows of `t` afterwards.
//!
//! H2's `CommandList.executeRemaining` runs a following *query* through `this.executeQuery(0, false)` (not the
//! statement's own container): with a query first that recurses until the stack overflows (GeneralError, 50000), with
//! an update first it asks the first statement's `query()` (90002 after the first has run). A DDL first leaves the rest
//! as text parsed when its turn comes, which runs properly.

use h2database::jdbc::JdbcConnection;
use std::sync::atomic::{AtomicU32, Ordering};

static N: AtomicU32 = AtomicU32::new(0);

fn fresh() -> JdbcConnection {
    let c = JdbcConnection::connect(&format!("jdbc:h2:mem:command_list{}", N.fetch_add(1, Ordering::Relaxed)), "", "")
        .unwrap();
    c.create_statement().execute("create table t(a int)").unwrap();
    c
}

fn rows(c: &JdbcConnection) -> String {
    let mut st = c.create_statement();
    let rs = st.execute_query("select count(*) from t").unwrap();
    rs.get_string(0, 0).unwrap()
}

#[derive(Clone, Copy)]
enum Mode {
    Execute,
    Query,
    Update,
}

fn answer(r: Result<String, h2database::message::DbException>) -> String {
    match r {
        Ok(s) => s,
        Err(e) => format!("err {}", e.error_code),
    }
}

fn on_statement(sql: &str, mode: Mode) -> String {
    let c = fresh();
    let mut st = c.create_statement();
    let a = answer(match mode {
        Mode::Execute => st.execute(sql).map(|b| format!("ok {b}")),
        Mode::Query => st.execute_query(sql).map(|_| "ok rs".to_string()),
        Mode::Update => st.execute_update(sql).map(|n| format!("ok {n}")),
    });
    format!("{a} rows={}", rows(&c))
}

fn on_prepared(sql: &str, mode: Mode) -> String {
    let c = fresh();
    let a = answer(c.prepare_statement(sql).and_then(|mut p| match mode {
        Mode::Execute => p.execute().map(|b| format!("ok {b}")),
        Mode::Query => p.execute_query().map(|_| "ok rs".to_string()),
        Mode::Update => p.execute_update().map(|n| format!("ok {n}")),
    }));
    format!("{a} rows={}", rows(&c))
}

const CASES: [(&str, &str, [&str; 3]); 6] = [
    ("select 1", "select 2", ["err 50000 rows=0", "err 50000 rows=0", "err 90001 rows=0"]),
    ("select 1", "insert into t values(9)", ["ok true rows=1", "ok rs rows=1", "err 90001 rows=0"]),
    ("insert into t values(9)", "select 2", ["err 90002 rows=1", "err 90002 rows=0", "err 90002 rows=1"]),
    ("insert into t values(9)", "insert into t values(8)", ["ok false rows=2", "err 90002 rows=0", "ok 1 rows=2"]),
    ("create table z(a int)", "select 2", ["ok false rows=0", "err 90002 rows=0", "ok 0 rows=0"]),
    ("select 1", "create table z2(a int)", ["ok true rows=0", "ok rs rows=0", "err 90001 rows=0"]),
];

#[test]
fn a_following_query_is_run_as_h2_runs_it() {
    let mut bad = Vec::new();
    for (first, rest, expected) in CASES {
        let sql = format!("{first}; {rest}");
        for (i, mode) in [Mode::Execute, Mode::Query, Mode::Update].into_iter().enumerate() {
            for (kind, got) in [("statement", on_statement(&sql, mode)), ("prepared", on_prepared(&sql, mode))] {
                if got != expected[i] {
                    bad.push(format!("{sql} | mode {i} {kind}: got `{got}`, H2 `{}`", expected[i]));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn a_parameter_of_a_later_statement_is_not_set() {
    // the parameters of every statement of the list belong to the command (`CommandList.getParameters`)
    for mode in [Mode::Execute, Mode::Query, Mode::Update] {
        assert_eq!(on_prepared("select 1; select ?", mode), "err 90012 rows=0");
    }
}

fn code(st: &mut h2database::jdbc::JdbcStatement, sql: &str) -> (i32, String) {
    let e = st.execute(sql).err().unwrap_or_else(|| panic!("{sql}: no error"));
    (e.error_code, e.message())
}

#[test]
fn unset_parameters_answer_90012_before_anything_else() {
    let c = fresh();
    let mut st = c.create_statement();
    // a plain Statement has no parameter values: 90012 comes before the view parameter refusal (50100)
    let (n, m) = code(&mut st, "create view v as select * from t where a=?");
    assert_eq!(n, 90012, "{m}");
    assert!(m.contains("Parameter \"#1\" is not set; SQL statement:\ncreate view v") && m.contains("[90012-230]"), "{m}");
    assert_eq!(code(&mut st, "select * from t where a=?").0, 90012);
    assert_eq!(code(&mut st, "insert into t values(?)").0, 90012);
    assert_eq!(code(&mut st, "select 1; select ?").0, 90012);
    assert_eq!(code(&mut st, "select ?; select 1").0, 90012);
    // no view was made
    assert_eq!(code(&mut st, "drop view v").0, 90037);
}
