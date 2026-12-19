//! `CREATE LOCAL TEMPORARY TABLE ... ON COMMIT DROP | DELETE ROWS`. Every expected answer below is
//! the transcript of H2 2.3.230 itself (tools/h2-2.3.230.jar, embedded, one connection, auto-commit as stated).
//! `SessionLocal.commit(ddl = false)` and `rollback()` run `cleanTempTables(false)`: a local table with ON COMMIT DROP
//! is dropped, one with ON COMMIT DELETE ROWS is truncated (commit only when the session has a transaction; rollback
//! always). GLOBAL temporary tables accept the clause and ignore it (COMMIT_ACTION stays PRESERVE).

use h2database::jdbc::{JdbcConnection, JdbcStatement};

/// `ok`, `ERR <code>` or the rows (`a|b ; c|d ;`), as the transcript's Java driver printed them.
fn run(st: &mut JdbcStatement, sql: &str) -> String {
    match st.execute(sql) {
        Err(e) => format!("ERR {}", e.error_code),
        Ok(false) => "ok".into(),
        Ok(true) => {
            let rs = st.get_result_set().unwrap();
            let n = rs.columns().len();
            (0..rs.row_count())
                .map(|r| {
                    (0..n).map(|c| rs.get_string(r, c).unwrap_or_else(|| "null".into())).collect::<Vec<_>>().join("|")
                        + " ; "
                })
                .collect()
        }
    }
}

fn check(st: &mut JdbcStatement, steps: &[(&str, &str)]) {
    for (sql, want) in steps {
        assert_eq!(run(st, sql), *want, "{sql}");
    }
}

const CA: &str =
    "SELECT TABLE_NAME,TABLE_TYPE,COMMIT_ACTION FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA='PUBLIC' ORDER BY 1";
const DROP_NF: &str = "ERR 42102";

#[test]
fn the_clause_parses_as_h2_does_and_commit_action_shows_it() {
    let c = JdbcConnection::connect("jdbc:h2:mem:on_commit_parse", "sa", "").unwrap();
    let mut st = c.create_statement();
    check(
        &mut st,
        &[
            ("CREATE LOCAL TEMPORARY TABLE D(ID INT) ON COMMIT DROP", "ok"),
            ("CREATE LOCAL TEMPORARY TABLE R(ID INT) ON COMMIT DELETE ROWS", "ok"),
            ("CREATE LOCAL TEMPORARY TABLE P(ID INT) ON COMMIT PRESERVE ROWS", "ERR 42000"),
            ("CREATE LOCAL TEMPORARY TABLE X(ID INT)", "ok"),
            ("CREATE GLOBAL TEMPORARY TABLE GD(ID INT) ON COMMIT DROP", "ok"),
            ("CREATE GLOBAL TEMPORARY TABLE GR(ID INT) ON COMMIT DELETE ROWS", "ok"),
            ("CREATE GLOBAL TEMPORARY TABLE GP(ID INT) ON COMMIT PRESERVE ROWS", "ERR 42000"),
            ("CREATE TEMPORARY TABLE TD(ID INT) ON COMMIT DROP", "ok"),
            ("CREATE LOCAL TEMPORARY TABLE E1(ID INT) ON COMMIT", "ok"),
            ("CREATE LOCAL TEMPORARY TABLE E2(ID INT) ON COMMIT FOO", "ERR 42000"),
            ("CREATE LOCAL TEMPORARY TABLE E3(ID INT) ON COMMIT DELETE", "ERR 42001"),
            ("CREATE LOCAL TEMPORARY TABLE E4(ID INT) ON COMMIT PRESERVE", "ERR 42000"),
            ("CREATE TABLE E5(ID INT) ON COMMIT DROP", "ERR 42000"),
            ("CREATE LOCAL TEMPORARY TABLE E6(ID INT) ON COMMIT DROP NOT PERSISTENT", "ERR 42000"),
            ("CREATE LOCAL TEMPORARY TABLE E7(ID INT) NOT PERSISTENT ON COMMIT DROP", "ERR 42000"),
            ("CREATE LOCAL TEMPORARY TABLE E8(ID INT) ON COMMIT DROP AS SELECT 1", "ok"),
            ("CREATE LOCAL TEMPORARY TABLE E9 ON COMMIT DROP AS SELECT 1 ID", "ok"),
            ("CREATE LOCAL TEMPORARY TABLE E10(ID INT) AS SELECT 1 ON COMMIT DROP", "ERR 42000"),
            ("DROP TABLE E8", "ok"),
            ("DROP TABLE E9", "ok"),
            ("DROP TABLE E6", DROP_NF),
            (
                CA,
                "D|LOCAL TEMPORARY|DROP ; E1|LOCAL TEMPORARY|PRESERVE ; GD|GLOBAL TEMPORARY|PRESERVE ; \
                 GR|GLOBAL TEMPORARY|PRESERVE ; R|LOCAL TEMPORARY|DELETE ; TD|GLOBAL TEMPORARY|PRESERVE ; \
                 X|LOCAL TEMPORARY|PRESERVE ; ",
            ),
        ],
    );
}

#[test]
fn auto_commit_applies_the_action_after_a_statement_with_a_transaction() {
    let c = JdbcConnection::connect("jdbc:h2:mem:on_commit_auto", "sa", "").unwrap();
    let mut st = c.create_statement();
    check(
        &mut st,
        &[
            ("CREATE LOCAL TEMPORARY TABLE D(ID INT) ON COMMIT DROP", "ok"),
            // a SELECT of a table begins a transaction and its auto-commit ends it after the answer: the first one
            // still sees D, the second does not
            ("SELECT * FROM D", ""),
            ("SELECT * FROM D", "ERR 42104"),
            ("CREATE LOCAL TEMPORARY TABLE R(ID INT) ON COMMIT DELETE ROWS", "ok"),
            ("CREATE GLOBAL TEMPORARY TABLE GR(ID INT) ON COMMIT DELETE ROWS", "ok"),
            ("CREATE LOCAL TEMPORARY TABLE D2(ID INT) ON COMMIT DROP", "ok"),
            ("SELECT * FROM D2", ""),
            // the INSERT's commit drops D2 and empties R; the global table keeps its rows
            ("INSERT INTO R VALUES 1", "ok"),
            ("SELECT * FROM D2", DROP_NF),
            ("SELECT COUNT(*) FROM R", "0 ; "),
            ("INSERT INTO GR VALUES 1", "ok"),
            ("SELECT COUNT(*) FROM GR", "1 ; "),
        ],
    );
}

#[test]
fn commit_and_rollback_drop_and_truncate() {
    let mut c = JdbcConnection::connect("jdbc:h2:mem:on_commit_tx", "sa", "").unwrap();
    let mut st = c.create_statement();
    check(
        &mut st,
        &[
            ("CREATE LOCAL TEMPORARY TABLE R(ID INT) ON COMMIT DELETE ROWS", "ok"),
            ("CREATE LOCAL TEMPORARY TABLE X(ID INT)", "ok"),
            ("CREATE GLOBAL TEMPORARY TABLE GR(ID INT) ON COMMIT DELETE ROWS", "ok"),
        ],
    );
    c.set_auto_commit(false).unwrap();
    check(
        &mut st,
        &[
            ("CREATE LOCAL TEMPORARY TABLE D(ID INT) ON COMMIT DROP", "ok"),
            // a DDL commit does not clean
            ("SELECT * FROM D", ""),
            ("COMMIT", "ok"),
            ("SELECT * FROM D", DROP_NF),
            ("INSERT INTO R VALUES 1,2", "ok"),
            ("INSERT INTO GR VALUES 1,2", "ok"),
            ("INSERT INTO X VALUES 1,2", "ok"),
            ("COMMIT", "ok"),
            ("SELECT COUNT(*) FROM R", "0 ; "),
            ("SELECT COUNT(*) FROM GR", "2 ; "),
            ("SELECT COUNT(*) FROM X", "2 ; "),
            // rollback
            ("INSERT INTO R VALUES 1,2", "ok"),
            ("ROLLBACK", "ok"),
            ("SELECT COUNT(*) FROM R", "0 ; "),
            ("CREATE LOCAL TEMPORARY TABLE D(ID INT) ON COMMIT DROP", "ok"),
            ("INSERT INTO D VALUES 1", "ok"),
            ("ROLLBACK", "ok"),
            ("SELECT * FROM D", DROP_NF),
            // a COMMIT right after the CREATE, with no statement in between
            ("CREATE LOCAL TEMPORARY TABLE D(ID INT) ON COMMIT DROP", "ok"),
            ("COMMIT", "ok"),
            ("SELECT * FROM D", DROP_NF),
            // rows then DDL: the DDL's commit does not truncate, the next one does
            ("INSERT INTO R VALUES 5", "ok"),
            ("CREATE TABLE ZZ(ID INT)", "ok"),
            ("SELECT COUNT(*) FROM R", "1 ; "),
            ("COMMIT", "ok"),
            ("SELECT COUNT(*) FROM R", "0 ; "),
            ("DROP TABLE ZZ", "ok"),
            // indexes and constraints go with the table
            ("CREATE LOCAL TEMPORARY TABLE D(ID INT PRIMARY KEY, V INT UNIQUE) ON COMMIT DROP", "ok"),
            ("CREATE INDEX DI ON D(V)", "ok"),
            ("INSERT INTO D VALUES (1,1)", "ok"),
            ("COMMIT", "ok"),
            ("SELECT * FROM D", DROP_NF),
            ("CREATE LOCAL TEMPORARY TABLE D(ID INT PRIMARY KEY, V INT UNIQUE) ON COMMIT DROP", "ok"),
            ("INSERT INTO D VALUES (1,1)", "ok"),
            ("COMMIT", "ok"),
            ("SELECT COUNT(*) FROM INFORMATION_SCHEMA.INDEXES WHERE TABLE_NAME = 'D'", "0 ; "),
            // explicit DROP before the commit
            ("CREATE LOCAL TEMPORARY TABLE D(ID INT) ON COMMIT DROP", "ok"),
            ("INSERT INTO D VALUES 1", "ok"),
            ("DROP TABLE D", "ok"),
            ("COMMIT", "ok"),
            ("SELECT * FROM D", DROP_NF),
            // TRUNCATE and the clause
            ("TRUNCATE TABLE R", "ok"),
            ("COMMIT", "ok"),
            (CA, "GR|GLOBAL TEMPORARY|PRESERVE ; R|LOCAL TEMPORARY|DELETE ; X|LOCAL TEMPORARY|PRESERVE ; "),
        ],
    );
}

#[test]
fn transactional_keeps_the_create_from_committing_the_open_transaction() {
    let c = JdbcConnection::connect("jdbc:h2:mem:on_commit_transactional", "sa", "").unwrap();
    let mut conn = c;
    let mut st = conn.create_statement();
    conn.set_auto_commit(false).unwrap();
    check(
        &mut st,
        &[
            ("CREATE TABLE TT(ID INT PRIMARY KEY)", "ok"),
            ("INSERT INTO TT VALUES 1", "ok"),
            ("COMMIT", "ok"),
            ("INSERT INTO TT VALUES 2", "ok"),
            (
                "CREATE LOCAL TEMPORARY TABLE TMP(ID INT PRIMARY KEY, NAME VARCHAR, CONSTRAINT X UNIQUE(NAME)) TRANSACTIONAL",
                "ok",
            ),
            ("INSERT INTO TMP VALUES(3, 'test')", "ok"),
            ("ROLLBACK", "ok"),
            ("SELECT COUNT(*) FROM TT", "1 ; "),
            ("INSERT INTO TT VALUES 2", "ok"),
            ("CREATE LOCAL TEMPORARY TABLE TMP2(ID INT)", "ok"),
            ("ROLLBACK", "ok"),
            ("SELECT COUNT(*) FROM TT", "2 ; "),
            ("CREATE LOCAL TEMPORARY TABLE TMP3(ID INT) ON COMMIT DROP TRANSACTIONAL", "ok"),
            ("CREATE LOCAL TEMPORARY TABLE TMP4(ID INT) TRANSACTIONAL TRANSACTIONAL", "ERR 42000"),
        ],
    );
}
