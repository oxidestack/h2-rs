//! Auto-analyze: `MVTable.analyzeIfRequired` marks a table after `ANALYZE_AUTO` (2000) row changes,
//! the doubled count after that, and `SessionLocal.analyzeTables` analyzes it on commit with a sample of
//! `ANALYZE_SAMPLE / 10` rows (`Analyze.analyzeTable(manual = false)`), storing SELECTIVITY in the SYS row, from where
//! the planner reads it. The statements run on h2-rs and on H2 2.3.230 (`tools/h2-2.3.230.jar`) and the answers are
//! compared one by one.

mod common;

use common::{h2_tool, path_str};
use h2database::jdbc::JdbcConnection;

/// The answers of `statements` on h2-rs, in the format of `H2Tool exec`.
fn run_rs(url: &str, statements: &[String]) -> String {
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

fn compare(settings: &str, statements: &[String]) {
    let dir = tempfile::tempdir().unwrap();
    let h2 = path_str(&dir.path().join("h2")).to_string();
    let rs = path_str(&dir.path().join("rs")).to_string();
    let args: Vec<String> = ["exec".to_string(), format!("{h2}{settings}"), String::new(), String::new()]
        .into_iter()
        .chain(statements.iter().cloned())
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let expected = h2_tool(&args);
    let actual = run_rs(&format!("jdbc:h2:{rs}{settings};DB_CLOSE_DELAY=0"), statements);
    assert_eq!(actual, expected, "{settings}: h2-rs on the left, H2 on the right");
}

const SELECTIVITY: &str = "SELECT COLUMN_NAME, SELECTIVITY FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = 'T' \
                           ORDER BY ORDINAL_POSITION";

fn setup() -> Vec<String> {
    vec![
        "CREATE TABLE T(ID INT PRIMARY KEY, A INT, B INT, C VARCHAR(20))".into(),
        "CREATE INDEX IA ON T(A)".into(),
        "CREATE INDEX IB ON T(B)".into(),
    ]
}

/// One statement of 2000 rows: analyzed when the statement's transaction commits.
#[test]
fn one_statement_of_2000_rows_is_analyzed_on_commit() {
    let mut s = setup();
    s.push("INSERT INTO T SELECT X, MOD(X, 2), MOD(X, 100), 'c' || MOD(X, 7) FROM SYSTEM_RANGE(1, 2000)".into());
    s.push(SELECTIVITY.into());
    s.push("SCRIPT NODATA NOPASSWORDS NOSETTINGS".into());
    s.push("EXPLAIN SELECT * FROM T WHERE A = 1 AND B = 1".into());
    s.push("EXPLAIN SELECT * FROM T WHERE B = 1 AND A = 1 AND C = 'c1'".into());
    compare("", &s);
}

/// 1999 single-row changes do not analyze; the 2000th does; the next analysis waits for 4000 more.
#[test]
fn single_row_changes_count_up_to_the_threshold() {
    let mut s = setup();
    for i in 1..=1999 {
        s.push(format!("INSERT INTO T VALUES({i}, MOD({i}, 2), MOD({i}, 100), 'c')"));
    }
    s.push(SELECTIVITY.into());
    s.push("INSERT INTO T VALUES(2000, 0, 0, 'c')".into());
    s.push(SELECTIVITY.into());
    s.push("EXPLAIN SELECT * FROM T WHERE A = 1 AND B = 1".into());
    // 3999 more changes (updates count too): still the first analysis
    s.push("UPDATE T SET A = ID".into());
    s.push("UPDATE T SET B = ID WHERE ID <= 1999".into());
    s.push(SELECTIVITY.into());
    s.push("UPDATE T SET B = ID WHERE ID = 1".into());
    s.push(SELECTIVITY.into());
    s.push("EXPLAIN SELECT * FROM T WHERE A = 1 AND B = 1".into());
    // deletes count, TRUNCATE resets the count
    s.push("DELETE FROM T WHERE ID > 10".into());
    s.push("TRUNCATE TABLE T".into());
    s.push("INSERT INTO T SELECT X, 1, X, 'c' FROM SYSTEM_RANGE(1, 1999)".into());
    s.push(SELECTIVITY.into());
    s.push("INSERT INTO T VALUES(5000, 1, 5000, 'c')".into());
    s.push(SELECTIVITY.into());
    compare("", &s);
}

/// A transaction of many rows is analyzed once, at its commit, from the rows it wrote (a sample of 1000 rows).
#[test]
fn explicit_transaction_is_analyzed_at_commit() {
    let mut s = setup();
    s.push("SET AUTOCOMMIT FALSE".into());
    s.push("INSERT INTO T SELECT X, MOD(X, 3), X, 'c' FROM SYSTEM_RANGE(1, 2500)".into());
    s.push(SELECTIVITY.into());
    s.push("ROLLBACK".into());
    s.push(SELECTIVITY.into());
    s.push("INSERT INTO T SELECT X, MOD(X, 3), MOD(X, 1500), 'c' FROM SYSTEM_RANGE(1, 10)".into());
    s.push("COMMIT".into());
    s.push(SELECTIVITY.into());
    compare("", &s);
}

/// `ANALYZE_AUTO 0` switches it off; a smaller value brings it forward.
#[test]
fn analyze_auto_setting() {
    let ins = "INSERT INTO T SELECT X, MOD(X, 2), X, 'c' FROM SYSTEM_RANGE(1, 2500)";
    let mut s = setup();
    s.push(ins.into());
    s.push(SELECTIVITY.into());
    compare(";ANALYZE_AUTO=0", &s);
    let mut s = setup();
    s.push("INSERT INTO T SELECT X, MOD(X, 2), X, 'c' FROM SYSTEM_RANGE(1, 100)".into());
    s.push(SELECTIVITY.into());
    compare(";ANALYZE_AUTO=50;ANALYZE_SAMPLE=30", &s);
}
