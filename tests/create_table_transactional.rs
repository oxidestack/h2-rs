//! `CREATE [GLOBAL | LOCAL] TEMPORARY TABLE ... TRANSACTIONAL`. Every expected answer is the
//! transcript of H2 2.3.230 itself (tools/h2-2.3.230.jar, embedded, one connection; a test sets auto-commit off
//! where H2's transcript did). `CreateTable.update`: a table outside the session's temporary ones locks `SYS`
//! (`lockMeta`) and a transactional statement keeps it until the transaction ends; `CREATE .. AS` unlocks it for the
//! insert; a failure commits only when the statement is not transactional. `Table.setColumns` rejects a column name
//! given twice (42121). TRANSACTIONAL is accepted for temporary tables only (a plain table: 42000).

use h2database::jdbc::{JdbcConnection, JdbcStatement};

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

#[test]
fn global_temporary_transactional_keeps_sys_and_the_transaction() {
    let mut conn = JdbcConnection::connect("jdbc:h2:mem:create_table_transactional_1", "sa", "").unwrap();
    let mut st = conn.create_statement();
    conn.set_auto_commit(false).unwrap();
    let steps: &[(&str, &str)] = &[
        ("CREATE TABLE TT(ID INT PRIMARY KEY)", "ok"),
        ("INSERT INTO TT VALUES 1", "ok"),
        ("COMMIT", "ok"),
        ("INSERT INTO TT VALUES 2", "ok"),
        ("CREATE GLOBAL TEMPORARY TABLE G1(ID INT PRIMARY KEY) TRANSACTIONAL", "ok"),
        ("SELECT TABLE_NAME FROM INFORMATION_SCHEMA.LOCKS ORDER BY 1", "G1 ; SYS ; TT ; "),
        ("ROLLBACK", "ok"),
        ("SELECT COUNT(*) FROM TT", "1 ; "),
        ("SELECT TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA='PUBLIC' ORDER BY 1", "G1 ; TT ; "),
        ("INSERT INTO TT VALUES 2", "ok"),
        ("CREATE GLOBAL TEMPORARY TABLE G2(ID INT) NOT PERSISTENT TRANSACTIONAL", "ok"),
        ("CREATE GLOBAL TEMPORARY TABLE G3(ID INT) ON COMMIT DELETE ROWS TRANSACTIONAL", "ok"),
        ("CREATE GLOBAL TEMPORARY TABLE G4(ID INT, X INT, CONSTRAINT U UNIQUE(X)) TRANSACTIONAL", "ok"),
        ("CREATE GLOBAL TEMPORARY TABLE G5 TRANSACTIONAL AS SELECT 1 ID", "ok"),
        ("CREATE GLOBAL TEMPORARY TABLE G5(ID INT) AS SELECT 1 TRANSACTIONAL", "ERR 42101"),
        ("CREATE GLOBAL TEMPORARY TABLE G6(ID INT) TRANSACTIONAL AS SELECT 1", "ok"),
        ("SELECT TABLE_NAME FROM INFORMATION_SCHEMA.LOCKS ORDER BY 1", "G6 ; "),
        ("ROLLBACK", "ok"),
        ("SELECT COUNT(*) FROM TT", "2 ; "),
        (
            "SELECT TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA='PUBLIC' ORDER BY 1",
            "G1 ; G2 ; G3 ; G4 ; G5 ; G6 ; TT ; ",
        ),
        ("CREATE TABLE N1(ID INT) TRANSACTIONAL", "ERR 42000"),
        ("CREATE CACHED TABLE N2(ID INT) TRANSACTIONAL", "ERR 42000"),
        ("CREATE MEMORY TABLE N3(ID INT) TRANSACTIONAL", "ERR 42000"),
        ("CREATE TEMPORARY TABLE G7(ID INT) TRANSACTIONAL", "ok"),
        ("CREATE LOCAL TEMPORARY TABLE L1(ID INT) TRANSACTIONAL", "ok"),
        ("SELECT TABLE_NAME FROM INFORMATION_SCHEMA.LOCKS ORDER BY 1", "SYS ; "),
        ("COMMIT", "ok"),
        ("INSERT INTO TT VALUES 5", "ok"),
        ("CREATE GLOBAL TEMPORARY TABLE G1(ID INT) TRANSACTIONAL", "ERR 42101"),
        ("CREATE GLOBAL TEMPORARY TABLE G1(ID INT) NOT PERSISTENT TRANSACTIONAL", "ERR 42101"),
        ("CREATE GLOBAL TEMPORARY TABLE G8(ID INT, ID INT) TRANSACTIONAL", "ERR 42121"),
        (
            "CREATE GLOBAL TEMPORARY TABLE G9(ID INT, CONSTRAINT F FOREIGN KEY(ID) REFERENCES NOPE(ID)) TRANSACTIONAL",
            "ERR 42102",
        ),
        ("ROLLBACK", "ok"),
        ("SELECT COUNT(*) FROM TT", "2 ; "),
        ("DROP TABLE G1", "ok"),
        (
            "CREATE GLOBAL TEMPORARY TABLE G1(ID INT, X INT, CONSTRAINT F FOREIGN KEY(ID) REFERENCES TT(ID)) TRANSACTIONAL",
            "ok",
        ),
    ];
    for (sql, want) in steps {
        assert_eq!(run(&mut st, sql), *want, "{sql}");
    }
}

#[test]
fn auto_commit_transactional_create() {
    let mut conn = JdbcConnection::connect("jdbc:h2:mem:create_table_transactional_2", "sa", "").unwrap();
    let mut st = conn.create_statement();
    let steps: &[(&str, &str)] = &[
        ("CREATE TABLE TT(ID INT PRIMARY KEY)", "ok"),
        ("INSERT INTO TT VALUES 1", "ok"),
        ("CREATE GLOBAL TEMPORARY TABLE G1(ID INT) TRANSACTIONAL", "ok"),
        ("SELECT COUNT(*) FROM TT", "1 ; "),
        ("CREATE LOCAL TEMPORARY TABLE L1(ID INT) TRANSACTIONAL", "ok"),
        ("CREATE GLOBAL TEMPORARY TABLE G1(ID INT) TRANSACTIONAL", "ERR 42101"),
        ("SELECT TABLE_NAME FROM INFORMATION_SCHEMA.LOCKS ORDER BY 1", ""),
    ];
    for (sql, want) in steps {
        assert_eq!(run(&mut st, sql), *want, "{sql}");
    }
}

#[test]
fn duplicate_column_names_fail_before_anything_is_created() {
    let mut conn = JdbcConnection::connect("jdbc:h2:mem:create_table_transactional_3", "sa", "").unwrap();
    let mut st = conn.create_statement();
    let steps: &[(&str, &str)] = &[
        ("CREATE TABLE A1(ID INT, ID INT)", "ERR 42121"),
        ("CREATE LOCAL TEMPORARY TABLE A2(ID INT, ID INT)", "ERR 42121"),
        ("CREATE GLOBAL TEMPORARY TABLE A3(ID INT, ID INT)", "ERR 42121"),
        ("CREATE GLOBAL TEMPORARY TABLE A4(ID INT, id INT) TRANSACTIONAL", "ERR 42121"),
        ("CREATE LOCAL TEMPORARY TABLE A5(ID INT, ID INT) TRANSACTIONAL", "ERR 42121"),
        ("SELECT TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA='PUBLIC' ORDER BY 1", ""),
    ];
    for (sql, want) in steps {
        assert_eq!(run(&mut st, sql), *want, "{sql}");
    }
}

#[test]
fn failed_transactional_create_does_not_commit() {
    let mut conn = JdbcConnection::connect("jdbc:h2:mem:create_table_transactional_4", "sa", "").unwrap();
    let mut st = conn.create_statement();
    conn.set_auto_commit(false).unwrap();
    let steps: &[(&str, &str)] = &[
        ("CREATE TABLE TT(ID INT PRIMARY KEY)", "ok"),
        ("COMMIT", "ok"),
        ("INSERT INTO TT VALUES 1", "ok"),
        ("CREATE GLOBAL TEMPORARY TABLE K1(ID INT, CONSTRAINT C UNIQUE(NOPE)) TRANSACTIONAL", "ERR 42122"),
        ("ROLLBACK", "ok"),
        ("SELECT COUNT(*) FROM TT", "0 ; "),
        ("INSERT INTO TT VALUES 1", "ok"),
        ("CREATE GLOBAL TEMPORARY TABLE K2(ID INT, CONSTRAINT C UNIQUE(NOPE))", "ERR 42122"),
        ("ROLLBACK", "ok"),
        ("SELECT COUNT(*) FROM TT", "1 ; "),
        ("INSERT INTO TT VALUES 2", "ok"),
        ("CREATE LOCAL TEMPORARY TABLE K3(ID INT, CONSTRAINT C UNIQUE(NOPE)) TRANSACTIONAL", "ERR 42122"),
        ("ROLLBACK", "ok"),
        ("SELECT COUNT(*) FROM TT", "1 ; "),
        ("INSERT INTO TT VALUES 2", "ok"),
        ("CREATE GLOBAL TEMPORARY TABLE K5(ID INT) TRANSACTIONAL AS SELECT 5 ID, 6 X", "ERR 21002"),
        ("ROLLBACK", "ok"),
        ("SELECT COUNT(*) FROM TT", "1 ; "),
        ("SELECT TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA='PUBLIC' ORDER BY 1", "TT ; "),
        ("SELECT TABLE_NAME FROM INFORMATION_SCHEMA.LOCKS ORDER BY 1", ""),
    ];
    for (sql, want) in steps {
        assert_eq!(run(&mut st, sql), *want, "{sql}");
    }
}
