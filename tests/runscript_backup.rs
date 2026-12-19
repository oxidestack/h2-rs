//! `RUNSCRIPT FROM` and `BACKUP TO`. The counts and error codes are the ones H2 2.3.230
//! answered in a probe over the same files; H2's own `Restore` reads our archive in `TestBackup` (tests/h2_junit.rs).

use std::io::Read;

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
fn runscript_runs_every_statement_and_counts_them() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().display().to_string();
    std::fs::write(
        format!("{base}/s.sql"),
        "create table t(id int primary key, v varchar);\ninsert into t values(1,'a;b');\n-- c;d\ninsert into t values(2, 'x');\n",
    )
    .unwrap();
    let mut c = JdbcConnection::connect(&format!("jdbc:h2:{base}/db"), "", "").unwrap();
    let mut st = c.create_statement();
    // the three statements and the empty text after the last `;`: 4, as H2 counts them
    assert_eq!(st.execute_update(&format!("runscript from '{base}/s.sql'")).unwrap(), 4);
    assert_eq!(rows(&mut c, "select count(*), max(v) from t"), [["2", "x"]]);
    // a failing statement stops the script; the ones before it stay (42001: the syntax error of `bogus`)
    std::fs::write(format!("{base}/bad.sql"), "insert into t values(3,'c');\nbogus;\ninsert into t values(4,'d');")
        .unwrap();
    let mut st = c.create_statement();
    assert_eq!(st.execute(&format!("runscript from '{base}/bad.sql'")).err().unwrap().error_code, 42001);
    assert_eq!(rows(&mut c, "select count(*) from t"), [["3"]]);
    // a missing file: IO_EXCEPTION_2
    let mut st = c.create_statement();
    assert_eq!(st.execute(&format!("runscript from '{base}/nonexist.sql'")).err().unwrap().error_code, 90031);
}

#[test]
fn backup_writes_the_database_file_as_one_zip_entry() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().display().to_string();
    let mut c = JdbcConnection::connect(&format!("jdbc:h2:{base}/db"), "", "").unwrap();
    let mut st = c.create_statement();
    st.execute_update("create table t(id int primary key)").unwrap();
    st.execute_update("insert into t values(1), (2)").unwrap();
    st.execute_update(&format!("backup to '{base}/b.zip'")).unwrap();
    let zip = std::fs::read(format!("{base}/b.zip")).unwrap();
    assert_eq!(&zip[..4], b"PK\x03\x04");
    let name_len = u16::from_le_bytes([zip[26], zip[27]]) as usize;
    assert_eq!(&zip[30..30 + name_len], b"db.mv.db");
    let packed_len = u32::from_le_bytes([zip[18], zip[19], zip[20], zip[21]]) as usize;
    let mut file = Vec::new();
    flate2::read::DeflateDecoder::new(&zip[30 + name_len..30 + name_len + packed_len]).read_to_end(&mut file).unwrap();
    // the archive holds the file as it is on disk: a store header at the start
    assert_eq!(file, std::fs::read(format!("{base}/db.mv.db")).unwrap());
    assert!(file.starts_with(b"H:2,"));
    // a memory database has no file (90126 DATABASE_IS_NOT_PERSISTENT)
    let mut m = JdbcConnection::connect("jdbc:h2:mem:backup_not_persistent", "", "").unwrap();
    let mut st = m.create_statement();
    assert_eq!(st.execute(&format!("backup to '{base}/m.zip'")).err().unwrap().error_code, 90126);
}

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/runscript/{name}", env!("CARGO_MANIFEST_DIR"))
}

/// `RUNSCRIPT ... COMPRESSION GZIP | DEFLATE` reads the files H2 2.3.230 wrote with `SCRIPT ... COMPRESSION` (the
/// fixtures: `create table t(id int primary key, v varchar)` with the rows (1, 'a;b') and (2, 'café')), and
/// `SCRIPT` writes what the same `RUNSCRIPT` reads back. An unknown algorithm is 90103 (probe).
#[test]
fn runscript_and_script_compression() {
    for (file, algorithm) in [("script.gz", "gzip"), ("script.zlib", "deflate")] {
        let mut c = JdbcConnection::connect(&format!("jdbc:h2:mem:runscript_compression_{algorithm}"), "", "").unwrap();
        let mut st = c.create_statement();
        st.execute_update(&format!("runscript from '{}' compression {algorithm}", fixture(file))).unwrap();
        assert_eq!(rows(&mut c, "select id, v from t order by id"), [["1", "a;b"], ["2", "café"]], "{file}");
        let dir = tempfile::tempdir().unwrap();
        let out = format!("{}/out.{algorithm}", dir.path().display());
        let mut st = c.create_statement();
        assert!(st.execute(&format!("script nopasswords nosettings to '{out}' compression {algorithm}")).unwrap());
        let mut d = JdbcConnection::connect(&format!("jdbc:h2:mem:runscript_compression_back_{algorithm}"), "", "").unwrap();
        let mut st = d.create_statement();
        st.execute_update(&format!("runscript from '{out}' compression {algorithm}")).unwrap();
        assert_eq!(rows(&mut d, "select id, v from t order by id"), [["1", "a;b"], ["2", "café"]], "{file} again");
    }
    let mut c = JdbcConnection::connect("jdbc:h2:mem:runscript_compression_bad", "", "").unwrap();
    let mut st = c.create_statement();
    let e = st.execute(&format!("runscript from '{}' compression foo", fixture("script.gz"))).err().unwrap();
    assert_eq!(e.error_code, 90103);
}

/// `RUNSCRIPT ... FROM_1X`: the comment line before a statement goes, a statement of only a comment is skipped (and
/// counted: 3), BINARY is parsed as VARBINARY (`BINARY VARYING`), as H2 2.3.230 answered for the same file.
#[test]
fn runscript_from_1x() {
    let mut c = JdbcConnection::connect("jdbc:h2:mem:runscript_from_1x", "", "").unwrap();
    let mut st = c.create_statement();
    assert_eq!(st.execute_update(&format!("runscript from '{}' from_1x", fixture("one.sql"))).unwrap(), 3);
    assert_eq!(rows(&mut c, "select id, b = X'0a0b0c', c from t"), [["1", "TRUE", "x"]]);
    assert_eq!(
        rows(&mut c, "select data_type from information_schema.columns where table_name = 'T' and column_name = 'B'"),
        [["BINARY VARYING"]]
    );
}
