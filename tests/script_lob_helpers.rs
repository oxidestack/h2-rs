//! `SYSTEM_COMBINE_CLOB` / `SYSTEM_COMBINE_BLOB` (`ScriptCommand.combineClob` / `combineBlob`): the aliases a script
//! of a LOB longer than its block size creates, which read the session's `SYSTEM_LOB_STREAM` temporary table
//!. The values are the ones H2 2.3.230 answered in a probe over the same script
//! (`SCRIPT BLOCKSIZE 1000`: the CLOB of 4100 spaces in 5 parts, the BLOB of 6000 bytes in 6).

use h2database::jdbc::JdbcConnection;

fn rows(c: &mut JdbcConnection, sql: &str) -> Vec<Vec<String>> {
    let mut st = c.create_statement();
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    (0..rs.row_count())
        .map(|r| (0..rs.columns().len()).map(|i| rs.get_string(r, i).unwrap_or_else(|| "null".into())).collect())
        .collect()
}

#[test]
fn a_script_with_long_lobs_runs_back() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().display().to_string();
    let c = JdbcConnection::connect("jdbc:h2:mem:script_lob_helpers_a", "", "").unwrap();
    let mut st = c.create_statement();
    st.execute_update("create table t(id int primary key, c clob, b blob)").unwrap();
    st.execute_update("insert into t select 1, space(4100), cast(repeat('ab', 3000) as varbinary)").unwrap();
    st.execute_update("insert into t values(2, null, null)").unwrap();
    st.execute_update("insert into t values(3, 'small', X'0102')").unwrap();
    st.execute(&format!("script blocksize 1000 to '{base}/b.sql'")).unwrap();
    let script = std::fs::read_to_string(format!("{base}/b.sql")).unwrap();
    // H2 writes the helper in 5 lines: the two CREATE ALIAS, the row with both calls, the two DROP ALIAS
    assert_eq!(script.lines().filter(|l| l.contains("SYSTEM_COMBINE")).count(), 5);

    let mut d = JdbcConnection::connect("jdbc:h2:mem:script_lob_helpers_b", "", "").unwrap();
    let mut st = d.create_statement();
    st.execute_update(&format!("runscript from '{base}/b.sql'")).unwrap();
    assert_eq!(
        rows(
            &mut d,
            &format!("select id, length(c), length(b), left(c, 3), cast(b as varbinary) = X'{}' from t order by id", "6162".repeat(3000)),
        ),
        [
            ["1", "4100", "6000", "   ", "TRUE"],
            ["2", "null", "null", "null", "null"],
            ["3", "5", "2", "sma", "FALSE"],
        ]
    );
    // the script drops its helpers again
    assert_eq!(rows(&mut d, "select count(*) from information_schema.tables where table_name = 'SYSTEM_LOB_STREAM'"), [["0"]]);
    assert_eq!(rows(&mut d, "select count(*) from information_schema.routines where routine_name like 'SYSTEM_COMBINE%'"), [["0"]]);
}
