//! A database whose `SYS` holds `SET TRACE_MAX_FILE_SIZE`: Keycloak 26.5.3 `start-dev
//! --db-url-properties=;TRACE_MAX_FILE_SIZE=4` leaves one (H2 runs the URL setting through `Set.update`, which
//! persists it with `addOrUpdateSetting`). Here the oracle fixture is opened once by the real H2 2.3.230 with that
//! URL setting, which writes the same record, and the SQL engine then opens it, reads it and writes it as H2 does.

mod common;

use common::{h2_tool, oracle_fixture, path_str};
use h2database::jdbc::JdbcConnection;

const SETTINGS: &str = "SELECT SETTING_NAME, SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS \
                        WHERE SETTING_NAME IN ('CREATE_BUILD', 'DB_CLOSE_DELAY', 'TRACE_MAX_FILE_SIZE') ORDER BY 1";
const SCRIPT_SETTINGS: &str = "SCRIPT NODATA NOPASSWORDS";

/// The oracle fixture under `dir` as `<name>.mv.db`, with `SET TRACE_MAX_FILE_SIZE 4` persisted by H2.
fn traced(dir: &tempfile::TempDir, name: &str) -> String {
    std::fs::copy(oracle_fixture(), dir.path().join(format!("{name}.mv.db"))).unwrap();
    let db = path_str(&dir.path().join(name)).to_string();
    h2_tool(&["sqlrw", &format!("{db};TRACE_MAX_FILE_SIZE=4"), "", "", "VALUES 1"]);
    db
}

/// Rows as `tools/H2Tool.java sql` prints them; `SCRIPT` rows reduced to its `SET` statements.
fn ours(db: &str, sql: &str) -> String {
    let mut c = JdbcConnection::connect(&format!("jdbc:h2:{db}"), "", "").unwrap();
    let mut st = c.create_statement();
    let rs = st.execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    let mut out = String::new();
    for r in 0..rs.row_count() {
        let row: Vec<String> =
            (0..rs.columns().len()).map(|i| rs.get_string(r, i).unwrap_or_else(|| "null".into())).collect();
        out.push_str(&row.join("\t"));
        out.push('\n');
    }
    drop(st);
    c.close().unwrap();
    out
}

/// The `SET` statements of a `SCRIPT`, sorted: H2 scripts `Database.getAllSettings()`, a `HashMap`'s values.
fn sets(script: &str) -> String {
    let mut sets: Vec<&str> = script.lines().filter(|l| l.starts_with("SET ")).collect();
    sets.sort_unstable();
    sets.iter().map(|l| format!("{l}\n")).collect()
}

#[test]
fn a_database_with_a_stored_trace_max_file_size_opens_and_reads_as_h2_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = traced(&dir, "kc");
    let expected = h2_tool(&["sqlrw", &db, "", "", SETTINGS]);
    assert_eq!(expected, "CREATE_BUILD\t230\nDB_CLOSE_DELAY\t0\nTRACE_MAX_FILE_SIZE\t4\n");
    assert_eq!(ours(&db, SETTINGS), expected);
    let expected = sets(&h2_tool(&["sqlrw", &db, "", "", SCRIPT_SETTINGS]));
    assert_eq!(expected, "SET DB_CLOSE_DELAY 0;\nSET TRACE_MAX_FILE_SIZE 4;\n");
    assert_eq!(sets(&ours(&db, SCRIPT_SETTINGS)), expected);
    let realms = "SELECT NAME FROM REALM ORDER BY NAME";
    assert_eq!(ours(&db, realms), h2_tool(&["sqlrw", &db, "", "", realms]));
}

/// `Set.update` TRACE_MAX_FILE_SIZE: a negative size is an invalid value; another size replaces the stored record,
/// which H2 then reads.
#[test]
fn set_trace_max_file_size_updates_the_stored_setting_as_h2_does() {
    let dir = tempfile::tempdir().unwrap();
    let db = traced(&dir, "kc");
    {
        let mut c = JdbcConnection::connect(&format!("jdbc:h2:{db}"), "", "").unwrap();
        let mut st = c.create_statement();
        let e = st.execute("SET TRACE_MAX_FILE_SIZE -1").unwrap_err();
        assert_eq!(e.error_code, 90008);
        assert_eq!(h2_tool(&["exec", &format!("{db}x"), "", "", "SET TRACE_MAX_FILE_SIZE -1"]), "error 90008\n");
        st.execute("SET TRACE_MAX_FILE_SIZE 16").unwrap();
        drop(st);
        c.close().unwrap();
    }
    assert_eq!(
        h2_tool(&["sqlrw", &db, "", "", SETTINGS]),
        "CREATE_BUILD\t230\nDB_CLOSE_DELAY\t0\nTRACE_MAX_FILE_SIZE\t16\n"
    );
    // a URL setting on a database the SQL engine creates is stored the same way (DB_CLOSE_DELAY=0 releases the
    // file at close, for H2 to open it)
    let fresh = path_str(&dir.path().join("fresh")).to_string();
    JdbcConnection::connect(&format!("jdbc:h2:{fresh};TRACE_MAX_FILE_SIZE=2;DB_CLOSE_DELAY=0"), "", "")
        .unwrap()
        .close()
        .unwrap();
    let fresh_h2 = path_str(&dir.path().join("fresh-h2")).to_string();
    h2_tool(&["sqlrw", &format!("{fresh_h2};TRACE_MAX_FILE_SIZE=2;DB_CLOSE_DELAY=0"), "", "", "VALUES 1"]);
    assert_eq!(h2_tool(&["sqlrw", &fresh, "", "", SETTINGS]), h2_tool(&["sqlrw", &fresh_h2, "", "", SETTINGS]));
}
