//! an earlier change: a statement without a table in auto-commit. The ticket assumed H2 2.3.230 keeps an ON COMMIT DROP
//! table across `SELECT 1`; its jar (tools/h2-2.3.230.jar, embedded, auto-commit on) does not: `startStatementWithinTransaction`
//! begins a transaction for every query, so the auto-commit after `SELECT 1` / `VALUES 1` / `SELECT 1 FROM DUAL` cleans
//! the temp tables. Every answer below is that jar's transcript; h2-rs already matches it.

use h2database::jdbc::JdbcConnection;

fn run(sql: &str, seq: &[&str]) -> Vec<String> {
    let name = format!("jdbc:h2:mem:tableless_{}", sql.len() + seq.len());
    let c = JdbcConnection::connect(&name, "sa", "").unwrap();
    let mut st = c.create_statement();
    seq.iter()
        .map(|s| match st.execute(s) {
            Err(e) => format!("ERR {}", e.error_code),
            Ok(_) => "ok".into(),
        })
        .collect()
}

const D: &str = "CREATE LOCAL TEMPORARY TABLE D(ID INT) ON COMMIT DROP";

#[test]
fn a_tableless_select_ends_the_local_temporary_table_as_h2_does() {
    for first in ["SELECT 1", "VALUES 1", "SELECT 1 FROM DUAL", "SELECT * FROM INFORMATION_SCHEMA.SCHEMATA"] {
        assert_eq!(
            run(first, &[D, first, "SELECT * FROM D", "SELECT * FROM D"]),
            ["ok", "ok", "ERR 42104", "ERR 42104"],
            "{first}"
        );
    }
    assert_eq!(run("two", &[D, "SELECT 1", "SELECT 1", "SELECT * FROM D"]), ["ok", "ok", "ok", "ERR 42104"]);
    // control, the 1180 pin: a SELECT of the table itself still sees it once
    assert_eq!(run("ctl", &[D, "SELECT * FROM D", "SELECT * FROM D"]), ["ok", "ok", "ERR 42104"]);
}
