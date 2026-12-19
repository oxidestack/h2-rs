//! The SQL engine opening the H2 database Keycloak 26.5.3 `start-dev` wrote (`Database.open`: the `SYS` records
//! replayed with their persisted ids over the existing maps), answering as the real H2 2.3.230 does, and writing
//! to it so that H2 reads the change.

mod common;

use common::{h2_tool, oracle_fixture, path_str};
use h2database::jdbc::JdbcConnection;

/// A copy of the oracle fixture under `dir` as `<name>.mv.db`; returns the database path (without `.mv.db`).
fn copy(dir: &tempfile::TempDir, name: &str) -> String {
    let file = dir.path().join(format!("{name}.mv.db"));
    std::fs::copy(oracle_fixture(), &file).unwrap();
    path_str(&dir.path().join(name)).to_string()
}

/// Every row of every result, tab-separated with `null`, as `tools/H2Tool.java sql` prints them.
fn query(db: &str, statements: &[String]) -> String {
    let mut c = JdbcConnection::connect(&format!("jdbc:h2:{db}"), "", "").unwrap();
    let mut st = c.create_statement();
    let mut out = String::new();
    for sql in statements {
        let rs = st.execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
        for r in 0..rs.row_count() {
            let row: Vec<String> =
                (0..rs.columns().len()).map(|i| rs.get_string(r, i).unwrap_or_else(|| "null".into())).collect();
            out.push_str(&row.join("\t"));
            out.push('\n');
        }
    }
    drop(st);
    c.close().unwrap();
    out
}

fn h2(db: &str, statements: &[String]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("queries.sql");
    std::fs::write(&file, statements.join("\n")).unwrap();
    h2_tool(&["sqlrw", db, "", "", &format!("@{}", path_str(&file))])
}

/// The queries over the oracle's schema and data: every table's rows, then the schema as INFORMATION_SCHEMA shows
/// it.
fn oracle_queries() -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let db = copy(&dir, "tables");
    let tables = h2(&db, &["SELECT TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1".into()]);
    let mut out: Vec<String> = tables.lines().map(|t| format!("SELECT * FROM \"PUBLIC\".\"{t}\"")).collect();
    assert_eq!(out.len(), 90);
    out.extend(
        [
            "SELECT TABLE_NAME, COLUMN_NAME, ORDINAL_POSITION, DATA_TYPE, CHARACTER_MAXIMUM_LENGTH, IS_NULLABLE, \
             COLUMN_DEFAULT FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1, 3",
            "SELECT CONSTRAINT_NAME, CONSTRAINT_TYPE, TABLE_NAME, INDEX_NAME FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS \
             WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1",
            "SELECT INDEX_NAME, TABLE_NAME, INDEX_TYPE_NAME, IS_GENERATED FROM INFORMATION_SCHEMA.INDEXES \
             WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1",
            "SELECT INDEX_NAME, COLUMN_NAME, ORDINAL_POSITION, ORDERING_SPECIFICATION, NULL_ORDERING, IS_UNIQUE \
             FROM INFORMATION_SCHEMA.INDEX_COLUMNS WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1, 3",
            "SELECT CONSTRAINT_NAME, UNIQUE_CONSTRAINT_NAME, UPDATE_RULE, DELETE_RULE \
             FROM INFORMATION_SCHEMA.REFERENTIAL_CONSTRAINTS ORDER BY 1",
            "SELECT USER_NAME, IS_ADMIN FROM INFORMATION_SCHEMA.USERS",
            "SELECT SETTING_NAME, SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS \
             WHERE SETTING_NAME IN ('CREATE_BUILD', 'DB_CLOSE_DELAY', 'MODE') ORDER BY 1",
        ]
        .map(String::from),
    );
    out
}

#[test]
fn sql_engine_reads_the_oracle_database_as_h2_does() {
    let queries = oracle_queries();
    let dir = tempfile::tempdir().unwrap();
    let expected = h2(&copy(&dir, "h2"), &queries);
    let got = query(&copy(&dir, "rs"), &queries);
    assert!(expected.lines().count() > 2000, "{}", expected.lines().count());
    if got != expected {
        let first = got.lines().zip(expected.lines()).position(|(a, b)| a != b);
        panic!("differs at line {first:?}:\n ours: {:?}\n H2:   {:?}", first.and_then(|i| got.lines().nth(i)), first.and_then(|i| expected.lines().nth(i)));
    }
}

#[test]
fn h2_reads_what_the_sql_engine_wrote_into_the_oracle_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = copy(&dir, "rw");
    {
        let mut c = JdbcConnection::connect(&format!("jdbc:h2:{db}"), "", "").unwrap();
        let mut st = c.create_statement();
        st.execute("INSERT INTO DATABASECHANGELOGLOCK VALUES (2, TRUE, TIMESTAMP '2026-10-10 12:00:00', 'h2-rs')").unwrap();
        st.execute("UPDATE REALM SET LOGIN_THEME = 'opened-by-h2-rs' WHERE NAME = 'master'").unwrap();
        // the constraints replayed from SYS are enforced
        let e = st.execute("INSERT INTO DATABASECHANGELOGLOCK VALUES (2, FALSE, NULL, NULL)").unwrap_err();
        assert_eq!(e.error_code, 23505);
        let e = st.execute("DELETE FROM REALM WHERE NAME = 'master'").unwrap_err();
        assert_eq!(e.error_code, 23503);
        drop(st);
        c.close().unwrap();
    }
    let queries = [
        "SELECT ID, LOCKED, LOCKEDBY FROM DATABASECHANGELOGLOCK ORDER BY ID".to_string(),
        "SELECT LOGIN_THEME FROM REALM WHERE NAME = 'master'".to_string(),
    ];
    let expected = "1\tFALSE\tnull\n2\tTRUE\th2-rs\n1000\tFALSE\tnull\nopened-by-h2-rs\n";
    // reopened here, then by H2
    assert_eq!(query(&db, &queries), expected);
    assert_eq!(h2(&db, &queries), expected);
}

/// `SCRIPT` of a database written here equals its `SCRIPT` after the SQL engine reopened it (the `SYS` records it
/// wrote replay into the same objects), and the reopened database keeps working.
#[test]
fn sql_engine_reopens_databases_it_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}", path_str(&dir.path().join("reopen")));
    let script = |c: &mut JdbcConnection| -> String {
        let mut st = c.create_statement();
        let rs = st.execute_query("SCRIPT NOPASSWORDS NOSETTINGS NOVERSION").unwrap();
        (0..rs.row_count()).map(|r| rs.get_string(r, 0).unwrap() + "\n").collect()
    };
    let before = {
        let mut c = JdbcConnection::connect(&url, "sa", "pw").unwrap();
        let mut st = c.create_statement();
        for sql in [
            "CREATE SCHEMA S",
            "CREATE DOMAIN S.D AS VARCHAR(10) CHECK (VALUE <> '')",
            "CREATE SEQUENCE S.Q START WITH 10 INCREMENT BY 5",
            "CREATE TABLE S.P(ID BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, CODE S.D UNIQUE, \
             E ENUM('x', 'y'), A INT ARRAY, CREATED TIMESTAMP DEFAULT CURRENT_TIMESTAMP)",
            "CREATE TABLE S.C(ID INT PRIMARY KEY, P BIGINT REFERENCES S.P(ID) ON DELETE CASCADE, \
             V NUMERIC(10, 2) CHECK (V > 0), T CLOB)",
            "CREATE INDEX S.IDX_C ON S.C(V DESC, P)",
            "CREATE VIEW S.V AS SELECT P.CODE, SUM(C.V) S FROM S.P JOIN S.C ON C.P = P.ID GROUP BY P.CODE",
            "INSERT INTO S.P(CODE, E, A) VALUES ('a', 'x', ARRAY[1, 2]), ('b', 'y', NULL)",
            "INSERT INTO S.C VALUES (1, 1, 2.5, 'text'), (2, 1, 3, NULL), (3, 2, 1, NULL)",
            "VALUES NEXT VALUE FOR S.Q",
            "CREATE USER U PASSWORD 'u'",
            "CREATE ROLE R",
            "GRANT SELECT ON S.V TO R",
            "GRANT R TO U",
            "COMMENT ON TABLE S.P IS 'parents'",
            "COMMENT ON SCHEMA S IS 'schema'",
            "SET DB_CLOSE_DELAY 0",
        ] {
            st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
        }
        drop(st);
        let s = script(&mut c);
        c.close().unwrap();
        s
    };
    let mut c = JdbcConnection::connect(&url, "sa", "pw").unwrap();
    assert_eq!(script(&mut c), before);
    let mut st = c.create_statement();
    st.execute("INSERT INTO S.P(CODE) VALUES ('c')").unwrap();
    let rs = st.execute_query("SELECT ID, NEXT VALUE FOR S.Q FROM S.P WHERE CODE = 'c'").unwrap();
    assert_eq!((rs.get_string(0, 0).unwrap(), rs.get_string(0, 1).unwrap()), ("3".into(), "15".into()));
    let e = st.execute("INSERT INTO S.C VALUES (4, 1, -1, NULL)").unwrap_err();
    assert_eq!(e.error_code, 23513);
    st.execute("DELETE FROM S.P WHERE CODE = 'a'").unwrap();
    let rs = st.execute_query("SELECT * FROM S.V").unwrap();
    assert_eq!((rs.get_string(0, 0).unwrap(), rs.get_string(0, 1).unwrap()), ("b".into(), "1.00".into()));
    drop(st);
    c.close().unwrap();
    // and H2 opens the file the reopened engine closed
    let out = h2_tool(&["sqlrw", path_str(&dir.path().join("reopen")), "sa", "pw", "SELECT ID, CODE FROM S.P ORDER BY ID"]);
    assert_eq!(out, "2\tb\n3\tc\n");
}
