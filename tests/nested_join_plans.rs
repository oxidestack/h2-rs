//! Plans and answers of the join cases of H2's `TestOuterJoins.testCases` and `TestNestedJoins.testCases`
//!, verbatim statements, run on h2-rs and on H2 2.3.230 (`tools/h2-2.3.230.jar`)
//! and compared exactly, plans included. `PLANNER_DUMP=<dir>` writes both answers of a failing `compare` there.

mod common;

use common::{h2_tool, path_str};
use h2database::jdbc::JdbcConnection;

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

/// `TestOuterJoins.testCases` and `TestNestedJoins.testCases`, the last case: an inner join before an outer join
/// whose ON is `1=1`: H2 moves the inner-joined table after the nested join.
#[test]
fn outer_join_with_constant_on_after_inner_join() {
    compare(&[
        "create table a(pk int, val varchar(255))",
        "create table b(pk int, val varchar(255))",
        "create table base(pk int, deleted int)",
        "insert into base values(1, 0)",
        "insert into base values(2, 1)",
        "insert into base values(3, 0)",
        "insert into a values(1, 'a')",
        "insert into b values(2, 'a')",
        "insert into b values(3, 'a')",
        "explain select a.pk, a_base.pk, b.pk, b_base.pk from a inner join base a_base on a.pk = a_base.pk \
         left outer join (b inner join base b_base on b.pk = b_base.pk and b_base.deleted = 0) on 1=1",
        "select a.pk, a_base.pk, b.pk, b_base.pk from a inner join base a_base on a.pk = a_base.pk \
         left outer join (b inner join base b_base on b.pk = b_base.pk and b_base.deleted = 0) on 1=1",
    ]);
}

#[test]
fn constant_join_conditions_in_plans() {
    compare(&[
        "create table a(x int)",
        "create table b(x int)",
        "create table c(x int)",
        "explain select * from a left outer join b on 1=1",
        "explain select * from a left outer join b on true",
        "explain select * from a left outer join b on 1=0",
        "explain select * from a inner join b on 1=1",
        "explain select * from a left outer join (b inner join c on b.x = c.x) on 1=1",
        "explain select * from a left outer join (b inner join c on b.x = c.x) on true",
        "explain select * from a left outer join (b inner join c on b.x = c.x) on 2>1",
        "explain select * from a left outer join (b inner join c on b.x = c.x) on a.x = 1",
        "explain select * from a left outer join (b inner join c on b.x = c.x) on a.x = a.x",
    ]);
}

/// `TestNestedJoins.testCases2` (verbatim; H2's `test()` has the call commented out, so the harness never reaches it).
#[test]
fn nested_join_followed_by_a_comma_join() {
    compare(&[
        "create table a(id int primary key)",
        "create table b(id int primary key)",
        "create table c(id int primary key)",
        "insert into a(id) values(1)",
        "insert into c(id) values(1)",
        "insert into b(id) values(1)",
        "select 1  from a left outer join (a t0 join b t1 on 1 = 1) on t1.id = 1, c",
        "explain select 1  from a left outer join (a t0 join b t1 on 1 = 1) on t1.id = 1, c",
    ]);
}

/// `TestRandomCompare.testCases` up to the linked table (:266-:289): NULL through a derived table and a UNION ALL.
/// The tail (a direct `jdbc:h2:mem:temp` URL and `CREATE LINKED TABLE`) waits for an earlier change.
#[test]
fn random_compare_null_through_derived_tables() {
    compare(&[
        "create table test(x int)",
        "insert into test values(null)",
        "select * from (select x from test union all select x from test) where x is null",
        "select * from (select x from test) where x is null",
        "explain select * from (select x from test union all select x from test) where x is null",
        "explain select * from (select x from test) where x is null",
    ]);
}

/// Outer-join `ON FALSE` inside a nested join: H2 prints `: FALSE` on the nested first table's scan.
#[test]
fn nested_outer_join_on_false_plan() {
    compare(&[
        "create table a(x int)",
        "create table b(x int)",
        "create table c(x int)",
        "create table bi(x int primary key)",
        "explain select * from a left outer join (bi inner join c on bi.x = c.x) on a.x = bi.x",
        "explain select * from a left outer join (bi inner join c on bi.x = c.x) on bi.x = 1",
        "explain select * from a left outer join b on 1=0",
        "explain select * from a left outer join (b inner join c on b.x = c.x) on 1=0",
        "explain select * from a left outer join (b left outer join c on 1=0) on a.x = b.x",
        "explain select * from a left outer join (b left outer join c on 1=0) on 1=0",
        "explain select * from a inner join (b left outer join c on false) on a.x = b.x",
        "explain select * from a left outer join (b inner join c on 1=0) on a.x = b.x",
        "explain select * from a left outer join b on a.x = b.x and 1=0",
        "explain select * from a left outer join (b inner join c on b.x = c.x and 1=0) on a.x = b.x",
    ]);
}
