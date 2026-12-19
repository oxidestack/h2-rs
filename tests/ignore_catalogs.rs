//! `TestIgnoreCatalogs.canAllCombined`: the statements of the method, verbatim, run on h2-rs and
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
    assert_eq!(actual, expected, "{settings}: {statements:?}");
}

#[test]
fn can_all_combined() {
    compare(
        ";MODE=MSSQLSERVER;IGNORE_CATALOGS=TRUE",
        &[
            "drop all objects",
            "create schema dbo",
            "set schema dbo",
            "create table dbo.test(id int primary key, name varchar(255))",
            "create table catalog1.dbo.test2(id int primary key, name varchar(255))",
            "insert into dbo.test values(1, 'Hello')",
            "insert into dbo.test2 values(1, 'Hello2')",
            "set ignore_catalogs=false",
            "alter table xxx.dbo.test add column (a varchar(200))",
            "alter table xxx..test add column (b varchar(200))",
            "alter table test add column (c varchar(200))",
            "drop table if exists xxx.dbo.test",
            "drop table if exists xxx2..test",
            "set ignore_catalogs=true",
            "alter table xxx.dbo.test add column (a varchar(200))",
            "alter table xxx..test add column (b varchar(200))",
            "alter table test add column (c varchar(200))",
            "drop table xxx.dbo.test",
            "drop table catalog1.dbo.test2",
            "drop table if exists xxx.dbo.test",
            "drop table if exists catalog1.dbo.test2",
            "set ignore_catalogs=false",
            "alter table xxx.dbo.test add column (a varchar(200))",
            "alter table xxx..test add column (b varchar(200))",
            "alter table test add column (c varchar(200))",
            "drop table if exists xxx.dbo.test",
            "drop table if exists xxx2..test",
        ],
    );
}
