//! `TestTriggersConstraints` (test:db/TestTriggersConstraints.java), the methods ported so far: `testTriggers`, whose
//! AFTER triggers check that they may neither commit nor run DDL (`checkCommit`). The trigger class
//! is h2-rs's port in `tools::script_triggers`, registered under its Java name.
//!
//! h2-rs's own tests below it: when a trigger may end the transaction of the statement that fired it. H2 refuses
//! (`COMMIT_ROLLBACK_NOT_ALLOWED`) only while the session holds a table lock (`SessionLocal.beforeCommitOrRollback`).
//! Every expected answer was taken from H2 2.3.230 (tools/h2-2.3.230.jar; the probe and its output are in keycloak-rs
//! a private probe).

use std::sync::Once;
use std::sync::atomic::Ordering;

use h2database::jdbc::JdbcConnection;
use h2database::message::COMMIT_ROLLBACK_NOT_ALLOWED;
use h2database::schema::trigger_object::{Trigger, TriggerConnection, TriggerError, register_trigger_class};
use h2database::tools::script_triggers::{self, MUST_NOT_CALL_TRIGGER};
use h2database::value::Value;

const TEST_CLASS: &str = "org.h2.test.db.TestTriggersConstraints";

fn connect(dir: &tempfile::TempDir, name: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:{}/{name}", dir.path().display()), "sa", "sa").unwrap()
}

fn exec(conn: &JdbcConnection, sql: &str) {
    conn.create_statement().execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn error_code(conn: &JdbcConnection, sql: &str) -> i32 {
    match conn.create_statement().execute(sql) {
        Ok(_) => panic!("{sql}: no error"),
        Err(e) => e.error_code,
    }
}

fn query(conn: &JdbcConnection, sql: &str) -> Vec<String> {
    let rs = conn.create_statement().execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    (0..rs.row_count()).map(|r| rs.get_string(r, 0).unwrap_or_default()).collect()
}

fn count(conn: &JdbcConnection, table: &str) -> String {
    query(conn, &format!("SELECT COUNT(*) FROM {table}")).remove(0)
}

/// `testTriggers`.
#[test]
fn test_triggers() {
    script_triggers::register();
    let dir = tempfile::tempdir().unwrap();
    MUST_NOT_CALL_TRIGGER.store(false, Ordering::SeqCst);
    let mut conn = connect(&dir, "trigger");
    exec(&conn, "DROP TABLE IF EXISTS TEST");
    exec(&conn, "CREATE TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR(255))");
    for _ in 0..2 {
        exec(
            &conn,
            &format!(
                "CREATE TRIGGER IF NOT EXISTS INS_BEFORE BEFORE INSERT ON TEST FOR EACH ROW NOWAIT CALL '{TEST_CLASS}'"
            ),
        );
    }
    exec(&conn, &format!("CREATE TRIGGER INS_AFTER AFTER INSERT ON TEST FOR EACH ROW NOWAIT CALL '{TEST_CLASS}'"));
    exec(&conn, &format!("CREATE TRIGGER UPD_BEFORE BEFORE UPDATE ON TEST FOR EACH ROW NOWAIT CALL '{TEST_CLASS}'"));
    exec(
        &conn,
        &format!(
            "CREATE TRIGGER INS_AFTER_ROLLBACK AFTER INSERT, ROLLBACK ON TEST FOR EACH ROW NOWAIT CALL '{TEST_CLASS}'"
        ),
    );
    exec(&conn, "INSERT INTO TEST VALUES(1, 'Hello')");
    let script = query(&conn, "SCRIPT");
    for expected in [
        format!(
            "CREATE FORCE TRIGGER \"PUBLIC\".\"INS_BEFORE\" BEFORE INSERT ON \"PUBLIC\".\"TEST\" FOR EACH ROW NOWAIT CALL '{TEST_CLASS}';"
        ),
        format!(
            "CREATE FORCE TRIGGER \"PUBLIC\".\"INS_AFTER\" AFTER INSERT ON \"PUBLIC\".\"TEST\" FOR EACH ROW NOWAIT CALL '{TEST_CLASS}';"
        ),
        format!(
            "CREATE FORCE TRIGGER \"PUBLIC\".\"UPD_BEFORE\" BEFORE UPDATE ON \"PUBLIC\".\"TEST\" FOR EACH ROW NOWAIT CALL '{TEST_CLASS}';"
        ),
        format!(
            "CREATE FORCE TRIGGER \"PUBLIC\".\"INS_AFTER_ROLLBACK\" AFTER INSERT, ROLLBACK ON \"PUBLIC\".\"TEST\" FOR EACH ROW NOWAIT CALL '{TEST_CLASS}';"
        ),
    ] {
        assert!(script.contains(&expected), "set should be empty: [{expected}]");
    }

    let rs = conn.create_statement().execute_query("SELECT * FROM TEST").unwrap();
    assert_eq!(rs.row_count(), 1);
    assert_eq!(rs.get_string(0, 1).as_deref(), Some("Hello-updated"));
    exec(&conn, "UPDATE TEST SET NAME=NAME||'-upd'");
    let rs = conn.create_statement().execute_query("SELECT * FROM TEST").unwrap();
    assert_eq!(rs.row_count(), 1);
    assert_eq!(rs.get_string(0, 1).as_deref(), Some("Hello-updated-upd-updated2"));

    MUST_NOT_CALL_TRIGGER.store(true, Ordering::SeqCst);
    exec(&conn, "DROP TRIGGER IF EXISTS INS_BEFORE");
    exec(&conn, "DROP TRIGGER IF EXISTS INS_BEFORE");
    exec(&conn, "DROP TRIGGER IF EXISTS INS_AFTER_ROLLBACK");
    assert_eq!(error_code(&conn, "DROP TRIGGER INS_BEFORE"), h2database::message::TRIGGER_NOT_FOUND_1);
    exec(&conn, "DROP TRIGGER  INS_AFTER");
    exec(&conn, "DROP TRIGGER  UPD_BEFORE");
    exec(&conn, "UPDATE TEST SET NAME=NAME||'-upd-no_trigger'");
    exec(&conn, "INSERT INTO TEST VALUES(100, 'Insert-no_trigger')");
    conn.close().unwrap();

    let mut conn = connect(&dir, "trigger");
    MUST_NOT_CALL_TRIGGER.store(false, Ordering::SeqCst);
    conn.close().unwrap();
}

// ---------------------------------------------------------------------------------------------------
// h2-rs's own: the probe's trigger and cases

/// The probe's trigger (`Probe$T`): runs what its name's suffix says, `_C` commit, `_R` rollback, `_D` DDL, `_I` an
/// INSERT into LOG, `_S` a SELECT, `_SC` a SELECT then a commit.
#[derive(Default)]
struct Probe(String);

impl Trigger for Probe {
    fn init(
        &mut self,
        _conn: &mut dyn TriggerConnection,
        _schema: &str,
        trigger: &str,
        _table: &str,
        _before: bool,
        _type_mask: i32,
    ) -> Result<(), TriggerError> {
        self.0 = trigger.to_string();
        Ok(())
    }

    fn fire(
        &mut self,
        conn: &mut dyn TriggerConnection,
        _old: Option<&[Value]>,
        _new: Option<&mut [Value]>,
    ) -> Result<(), TriggerError> {
        let name = self.0.clone();
        if name.ends_with("_SC") {
            conn.query("SELECT COUNT(*) FROM A", &[])?;
            conn.commit()?;
        } else if name.ends_with("_C") {
            conn.commit()?;
        } else if name.ends_with("_R") {
            conn.rollback()?;
        } else if name.ends_with("_D") {
            conn.update("CREATE TABLE X(A INT)", &[])?;
        } else if name.ends_with("_I") {
            conn.update("INSERT INTO LOG VALUES 1", &[])?;
        } else if name.ends_with("_S") {
            conn.query("SELECT COUNT(*) FROM A", &[])?;
        }
        Ok(())
    }
}

/// Two connections `a`, `b` to a new database with tables L (one row, 100), A and LOG, and `trigger` created.
fn setup(dir: &tempfile::TempDir, name: &str, trigger: &str) -> (JdbcConnection, JdbcConnection) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| register_trigger_class("Probe$T", || Box::new(Probe::default())));
    let a = connect(dir, name);
    let b = connect(dir, name);
    exec(&a, "CREATE TABLE L(ID INT PRIMARY KEY)");
    exec(&a, "CREATE TABLE A(ID INT)");
    exec(&a, "CREATE TABLE LOG(ID INT)");
    exec(&a, "INSERT INTO L VALUES 100");
    if !trigger.is_empty() {
        exec(&a, &format!("{trigger} CALL 'Probe$T'"));
    }
    (a, b)
}

/// A BEFORE INSERT row trigger on the first row of a transaction that has written nothing may commit: the row is
/// inserted in the session's next transaction.
#[test]
fn commit_in_before_insert_row_trigger_on_the_first_row() {
    let dir = tempfile::tempdir().unwrap();
    let (mut a, b) = setup(&dir, "p1", "CREATE TRIGGER TR_C BEFORE INSERT ON L FOR EACH ROW");
    a.set_auto_commit(false).unwrap();
    assert_eq!(count(&a, "A"), "0");
    exec(&a, "INSERT INTO L VALUES 1");
    assert_eq!(count(&b, "L"), "1");
    exec(&a, "ROLLBACK");
    assert_eq!(count(&b, "L"), "1");
    assert_eq!(count(&a, "L"), "1");

    // what the trigger commits is committed
    let (mut a, b) = setup(&dir, "p1b", "CREATE TRIGGER TR_C BEFORE INSERT ON L FOR EACH ROW");
    a.set_auto_commit(false).unwrap();
    exec(&a, "INSERT INTO A VALUES 1");
    exec(&a, "COMMIT");
    exec(&a, "INSERT INTO L VALUES 1");
    assert_eq!(count(&b, "L"), "1");
    exec(&a, "COMMIT");
    assert_eq!(count(&b, "L"), "2");

    // in autocommit mode
    let (a, b) = setup(&dir, "p1c", "CREATE TRIGGER TR_C BEFORE INSERT ON L FOR EACH ROW");
    exec(&a, "INSERT INTO L VALUES 1");
    assert_eq!(count(&b, "L"), "2");
    assert_eq!(query(&a, "SELECT ID FROM FINAL TABLE (INSERT INTO L VALUES 2)"), ["2"]);
    assert_eq!(count(&b, "L"), "3");
}

/// A ROLLBACK there ends the transaction too: the work before it is undone, the row goes on.
#[test]
fn rollback_in_before_insert_row_trigger_on_the_first_row() {
    let dir = tempfile::tempdir().unwrap();
    let (mut a, b) = setup(&dir, "p4", "CREATE TRIGGER TR_R BEFORE INSERT ON L FOR EACH ROW");
    a.set_auto_commit(false).unwrap();
    exec(&a, "SELECT * FROM A FOR UPDATE");
    exec(&a, "INSERT INTO L VALUES 1");
    assert_eq!(count(&b, "L"), "1");
    exec(&a, "COMMIT");
    assert_eq!(count(&b, "L"), "2");
}

/// Once the session locked a table (an earlier row, earlier DML of the transaction, UPDATE/DELETE/INSERT ... SELECT
/// and MERGE before their first row, AFTER triggers), the trigger may not commit.
#[test]
fn commit_refused_while_a_table_is_locked() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = setup(&dir, "p2", "CREATE TRIGGER TR_C BEFORE INSERT ON L FOR EACH ROW");
    assert_eq!(error_code(&a, "INSERT INTO L VALUES 1, 2"), COMMIT_ROLLBACK_NOT_ALLOWED);
    assert_eq!(count(&b, "L"), "1");
    assert_eq!(count(&a, "L"), "1");
    assert_eq!(error_code(&a, "INSERT INTO L SELECT 1"), COMMIT_ROLLBACK_NOT_ALLOWED);
    assert_eq!(error_code(&a, "MERGE INTO L KEY(ID) VALUES 2"), COMMIT_ROLLBACK_NOT_ALLOWED);
    assert_eq!(error_code(&a, "MERGE INTO L VALUES 3"), COMMIT_ROLLBACK_NOT_ALLOWED);
    assert_eq!(count(&b, "L"), "1");
    // the first row's trigger commits; a query (executeQuery) has no statement rollback, so that row stays
    assert_eq!(error_code(&a, "SELECT ID FROM FINAL TABLE (INSERT INTO L VALUES 2, 3)"), COMMIT_ROLLBACK_NOT_ALLOWED);
    assert_eq!(count(&b, "L"), "2");

    let (mut a, b) = setup(&dir, "p3", "CREATE TRIGGER TR_C BEFORE INSERT ON L FOR EACH ROW");
    a.set_auto_commit(false).unwrap();
    exec(&a, "INSERT INTO A VALUES 1");
    assert_eq!(error_code(&a, "INSERT INTO L VALUES 1"), COMMIT_ROLLBACK_NOT_ALLOWED);
    exec(&a, "ROLLBACK");
    assert_eq!(count(&b, "A"), "0");

    for (i, trigger) in [
        "CREATE TRIGGER TR_C AFTER INSERT ON L FOR EACH ROW",
        "CREATE TRIGGER TR_C AFTER INSERT ON L",
        "CREATE TRIGGER TR_R AFTER INSERT ON L FOR EACH ROW",
    ]
    .into_iter()
    .enumerate()
    {
        let (a, _b) = setup(&dir, &format!("p5{i}"), trigger);
        assert_eq!(error_code(&a, "INSERT INTO L VALUES 1"), COMMIT_ROLLBACK_NOT_ALLOWED, "{trigger}");
    }
    let (a, _b) = setup(&dir, "p6u", "CREATE TRIGGER TR_C BEFORE UPDATE ON L FOR EACH ROW");
    assert_eq!(error_code(&a, "UPDATE L SET ID = 101"), COMMIT_ROLLBACK_NOT_ALLOWED);
    let (a, _b) = setup(&dir, "p6d", "CREATE TRIGGER TR_C BEFORE DELETE ON L FOR EACH ROW");
    assert_eq!(error_code(&a, "DELETE FROM L"), COMMIT_ROLLBACK_NOT_ALLOWED);
}

/// DDL locks the `SYS` table before it commits: refused even on the first row.
#[test]
fn ddl_in_before_insert_row_trigger_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _b) = setup(&dir, "p9", "CREATE TRIGGER TR_D BEFORE INSERT ON L FOR EACH ROW");
    assert_eq!(error_code(&a, "INSERT INTO L VALUES 1"), COMMIT_ROLLBACK_NOT_ALLOWED);
    // H2 creates the table before its commit fails
    assert_eq!(count(&a, "INFORMATION_SCHEMA.TABLES WHERE TABLE_NAME = 'X'"), "1");
}

/// Statement BEFORE triggers run before the lock: they may commit.
#[test]
fn commit_in_before_statement_trigger() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = setup(&dir, "p7i", "CREATE TRIGGER TR_C BEFORE INSERT ON L");
    exec(&a, "INSERT INTO L VALUES 1");
    assert_eq!(count(&b, "L"), "2");
    let (a, b) = setup(&dir, "p7u", "CREATE TRIGGER TR_C BEFORE UPDATE ON L");
    exec(&a, "UPDATE L SET ID = 101");
    assert_eq!(query(&b, "SELECT ID FROM L"), ["101"]);
    let (a, b) = setup(&dir, "p7d", "CREATE TRIGGER TR_C BEFORE DELETE ON L");
    exec(&a, "DELETE FROM L");
    assert_eq!(count(&b, "L"), "0");

    // a second statement in a transaction that has written: refused
    let (mut a, _b) = setup(&dir, "p7c", "CREATE TRIGGER TR_C BEFORE INSERT ON L");
    a.set_auto_commit(false).unwrap();
    exec(&a, "INSERT INTO L VALUES 2");
    assert_eq!(error_code(&a, "INSERT INTO L VALUES 3"), COMMIT_ROLLBACK_NOT_ALLOWED);
}

/// A statement trigger's statements keep the session's autocommit (`TriggerObject.fire`), so in autocommit mode they
/// commit: allowed before the table is locked, refused after.
#[test]
fn statement_trigger_statements_autocommit() {
    let dir = tempfile::tempdir().unwrap();
    let (mut a, b) = setup(&dir, "p10", "CREATE TRIGGER TR_I BEFORE INSERT ON L");
    // the trigger's INSERT locked LOG
    assert_eq!(error_code(&a, "INSERT INTO L VALUES 1"), COMMIT_ROLLBACK_NOT_ALLOWED);
    assert_eq!(count(&b, "LOG"), "0");
    a.set_auto_commit(false).unwrap();
    exec(&a, "INSERT INTO L VALUES 2");
    exec(&a, "INSERT INTO L VALUES 3");
    assert_eq!(count(&a, "LOG"), "2");
    exec(&a, "ROLLBACK");
    assert_eq!(count(&b, "LOG"), "0");
    assert_eq!(count(&b, "L"), "1");

    let (a, b) = setup(&dir, "p10s", "CREATE TRIGGER TR_S AFTER INSERT ON L");
    assert_eq!(error_code(&a, "INSERT INTO L VALUES 1"), COMMIT_ROLLBACK_NOT_ALLOWED);
    assert_eq!(count(&b, "L"), "1");
    let (mut a, b) = setup(&dir, "p10b", "CREATE TRIGGER TR_S BEFORE INSERT ON L");
    exec(&a, "INSERT INTO L VALUES 1");
    assert_eq!(count(&b, "L"), "2");
    a.set_auto_commit(false).unwrap();
    exec(&a, "INSERT INTO L VALUES 2");
    exec(&a, "INSERT INTO L VALUES 3");
    exec(&a, "ROLLBACK");
    assert_eq!(count(&b, "L"), "2");
    // a row trigger's statements never autocommit
    let (a, b) = setup(&dir, "p10r", "CREATE TRIGGER TR_S AFTER INSERT ON L FOR EACH ROW");
    exec(&a, "INSERT INTO L VALUES 1");
    assert_eq!(count(&b, "L"), "2");
}

/// A view locks nothing: its INSTEAD OF trigger may commit on every row.
#[test]
fn commit_in_instead_of_trigger_on_a_view() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _b) = setup(&dir, "p11", "");
    exec(&a, "CREATE VIEW V AS SELECT * FROM L");
    exec(&a, "CREATE TRIGGER TR_C INSTEAD OF INSERT ON V FOR EACH ROW CALL 'Probe$T'");
    assert_eq!(a.create_statement().execute_update("INSERT INTO V VALUES 1, 2").unwrap(), 2);
}

fn autocommit(conn: &JdbcConnection) -> String {
    query(conn, "SELECT AUTOCOMMIT()").remove(0)
}

/// A trigger's COMMIT or ROLLBACK after BEGIN ends `autoCommitAtTransactionEnd` (`SessionLocal.commit` / `rollback`
/// turn autocommit back on): a row trigger (`TriggerObject.fireRow`) then restores the autocommit it found, so the
/// session stays in manual-commit mode past the next COMMIT; a statement trigger (`fire`) leaves it on, so the
/// statement and the ones after it autocommit (probe in a private probe).
#[test]
fn trigger_commit_after_begin() {
    let dir = tempfile::tempdir().unwrap();
    // row trigger commits
    let (a, b) = setup(&dir, "a1", "CREATE TRIGGER TR_C BEFORE INSERT ON L FOR EACH ROW");
    exec(&a, "BEGIN");
    assert_eq!(autocommit(&a), "FALSE");
    exec(&a, "INSERT INTO L VALUES 1");
    assert_eq!(autocommit(&a), "FALSE");
    assert_eq!(count(&b, "L"), "1");
    exec(&a, "INSERT INTO A VALUES 1");
    exec(&a, "COMMIT");
    assert_eq!(autocommit(&a), "FALSE");
    exec(&a, "INSERT INTO A VALUES 2");
    assert_eq!(count(&b, "A"), "1");
    exec(&a, "ROLLBACK");
    assert_eq!(count(&b, "A"), "1");

    // row trigger rolls back
    let (a, b) = setup(&dir, "a2", "CREATE TRIGGER TR_R BEFORE INSERT ON L FOR EACH ROW");
    exec(&a, "BEGIN");
    exec(&a, "INSERT INTO L VALUES 1");
    assert_eq!(autocommit(&a), "FALSE");
    exec(&a, "ROLLBACK");
    assert_eq!(autocommit(&a), "FALSE");
    assert_eq!(count(&b, "L"), "1");

    // statement trigger commits: the statement autocommits
    let (a, b) = setup(&dir, "a3", "CREATE TRIGGER TR_C BEFORE INSERT ON L");
    exec(&a, "BEGIN");
    exec(&a, "INSERT INTO L VALUES 1");
    assert_eq!(autocommit(&a), "TRUE");
    assert_eq!(count(&b, "L"), "2");
    exec(&a, "INSERT INTO A VALUES 1");
    assert_eq!(count(&b, "A"), "1");
    let (a, b) = setup(&dir, "a5", "CREATE TRIGGER TR_C BEFORE UPDATE ON L");
    exec(&a, "BEGIN");
    exec(&a, "UPDATE L SET ID = 101");
    assert_eq!(autocommit(&a), "TRUE");
    assert_eq!(query(&b, "SELECT ID FROM L"), ["101"]);

    // a statement trigger refused (A locked): nothing changes
    let (a, b) = setup(&dir, "a4", "CREATE TRIGGER TR_R BEFORE INSERT ON L");
    exec(&a, "BEGIN");
    exec(&a, "INSERT INTO A VALUES 5");
    assert_eq!(error_code(&a, "INSERT INTO L VALUES 1"), COMMIT_ROLLBACK_NOT_ALLOWED);
    assert_eq!(autocommit(&a), "FALSE");
    assert_eq!(count(&b, "L"), "1");
    assert_eq!(count(&b, "A"), "0");

    // setAutoCommit(false) then BEGIN
    let (mut a, _b) = setup(&dir, "a6", "CREATE TRIGGER TR_C BEFORE INSERT ON L FOR EACH ROW");
    a.set_auto_commit(false).unwrap();
    exec(&a, "BEGIN");
    exec(&a, "INSERT INTO L VALUES 1");
    exec(&a, "COMMIT");
    assert_eq!(autocommit(&a), "FALSE");

    // an INSTEAD OF trigger committing on every row
    let (a, _b) = setup(&dir, "a7", "");
    exec(&a, "CREATE VIEW V AS SELECT * FROM L");
    exec(&a, "CREATE TRIGGER TR_C INSTEAD OF INSERT ON V FOR EACH ROW CALL 'Probe$T'");
    exec(&a, "BEGIN");
    assert_eq!(a.create_statement().execute_update("INSERT INTO V VALUES 1, 2").unwrap(), 2);
    assert_eq!(autocommit(&a), "FALSE");
    exec(&a, "ROLLBACK");
    assert_eq!(autocommit(&a), "FALSE");
}

/// `SET LOCK_MODE 0`: every table lock, READ included (a query's tables), registers the table in the session's
/// locks (`MVTable.lock` → `registerTableAsUpdated`), so a trigger may no longer commit after a SELECT of a table in
/// the transaction. In the default mode (3) a READ lock registers nothing. Views, `SELECT` without a table and
/// INFORMATION_SCHEMA tables lock nothing in either mode.
#[test]
fn lock_mode_0_registers_read_locks() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _b) = setup(&dir, "b0", "");
    assert_eq!(query(&a, "SELECT LOCK_MODE()"), ["3"]);
    exec(&a, "SET LOCK_MODE 1");
    assert_eq!(query(&a, "SELECT LOCK_MODE()"), ["3"]);
    exec(&a, "SET LOCK_MODE 0");
    assert_eq!(query(&a, "SELECT LOCK_MODE()"), ["0"]);
    let e = a.create_statement().execute("SET LOCK_MODE 4").unwrap_err();
    assert_eq!(e.error_code, h2database::message::INVALID_VALUE_2);
    assert!(e.message().starts_with("Invalid value \"4\" for parameter \"lock mode\""), "{}", e.message());

    for mode in [3, 0] {
        let refused = mode == 0;
        let check = |a: &JdbcConnection, sql: &str| {
            if refused {
                assert_eq!(error_code(a, sql), COMMIT_ROLLBACK_NOT_ALLOWED, "mode {mode}: {sql}");
            } else {
                exec(a, sql);
            }
        };
        // a SELECT before the INSERT whose row trigger commits
        let (mut a, b) = setup(&dir, &format!("b1{mode}"), "CREATE TRIGGER TR_C BEFORE INSERT ON L FOR EACH ROW");
        exec(&a, &format!("SET LOCK_MODE {mode}"));
        a.set_auto_commit(false).unwrap();
        assert_eq!(count(&a, "A"), "0");
        check(&a, "INSERT INTO L VALUES 1");
        exec(&a, "ROLLBACK");
        // the row went into the transaction after the trigger's commit, which the ROLLBACK undid
        assert_eq!(count(&b, "L"), "1");

        // the trigger's own SELECT, row and statement triggers
        let (a, b) = setup(&dir, &format!("b2{mode}"), "CREATE TRIGGER TR_SC BEFORE INSERT ON L FOR EACH ROW");
        exec(&a, &format!("SET LOCK_MODE {mode}"));
        check(&a, "INSERT INTO L VALUES 1");
        assert_eq!(count(&b, "L"), if refused { "1" } else { "2" });
        let (a, _b) = setup(&dir, &format!("b3{mode}"), "CREATE TRIGGER TR_SC BEFORE INSERT ON L");
        exec(&a, &format!("SET LOCK_MODE {mode}"));
        check(&a, "INSERT INTO L VALUES 1");

        // a statement trigger after a SELECT
        let (mut a, _b) = setup(&dir, &format!("b6{mode}"), "CREATE TRIGGER TR_C BEFORE INSERT ON L");
        exec(&a, &format!("SET LOCK_MODE {mode}"));
        a.set_auto_commit(false).unwrap();
        assert_eq!(count(&a, "A"), "0");
        check(&a, "INSERT INTO L VALUES 1");
        exec(&a, "ROLLBACK");

        // queries that lock no table
        let (mut a, b) = setup(&dir, &format!("b4{mode}"), "CREATE TRIGGER TR_C BEFORE INSERT ON L FOR EACH ROW");
        exec(&a, &format!("SET LOCK_MODE {mode}"));
        exec(&a, "CREATE VIEW VA AS SELECT 1 X");
        a.set_auto_commit(false).unwrap();
        for (i, sql) in ["SELECT * FROM VA", "SELECT 1", "VALUES 1", "SELECT * FROM INFORMATION_SCHEMA.USERS"]
            .into_iter()
            .enumerate()
        {
            query(&a, sql);
            exec(&a, &format!("INSERT INTO L VALUES {}", i + 1));
            exec(&a, "ROLLBACK");
        }
        assert_eq!(count(&b, "L"), "1");
    }
}
