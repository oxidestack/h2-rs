//! `INFORMATION_SCHEMA.LOCKS` (`InformationSchemaTable.locks`): one row per table a session holds
//! locked (`SessionLocal.getLocks`) until its transaction ends, with LOCK_TYPE `WRITE` when the session holds the
//! table exclusively (`isLockedExclusivelyBy`) and `READ` otherwise. An admin sees every session's locks, another
//! user only its own. Under `LOCK_MODE 0` `getLocks` is empty although the tables are still registered.
//!
//! Data changes take a shared WRITE_LOCK (READ here); a plain SELECT, also FOR UPDATE, registers nothing in the
//! default mode. DDL takes exclusive locks, but a non-transactional command commits around itself, so only the
//! transactional ones leave a lock behind: `ALTER TABLE .. SET REFERENTIAL_INTEGRITY` (the table) and
//! `CREATE SEQUENCE` (the `SYS` table, `lockMeta`). Every expected answer here was taken from H2 2.3.230
//! (tools/h2-2.3.230.jar; the). The order
//! of the sessions is the database's session set's (not contract), so rows are compared per session.

use h2database::jdbc::JdbcConnection;

const Q: &str = "SELECT * FROM INFORMATION_SCHEMA.LOCKS";

fn connect(dir: &tempfile::TempDir, name: &str, user: &str, password: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:{}/{name}", dir.path().display()), user, password).unwrap()
}

fn exec(conn: &JdbcConnection, sql: &str) {
    conn.create_statement().execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

/// The rows of `sql`, each as its columns joined by `,`.
fn rows(conn: &JdbcConnection, sql: &str) -> Vec<String> {
    let rs = conn.create_statement().execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    (0..rs.row_count())
        .map(|r| (0..rs.columns().len()).map(|c| rs.get_string(r, c).unwrap_or_default()).collect::<Vec<_>>().join(","))
        .collect()
}

fn session_id(conn: &JdbcConnection) -> String {
    rows(conn, "SELECT SESSION_ID()").remove(0)
}

/// LOCKS as `conn` sees it, sorted by session id (the order within a session is kept).
fn locks(conn: &JdbcConnection) -> Vec<String> {
    let mut r = rows(conn, Q);
    r.sort_by_key(|row| row.split(',').nth(2).unwrap().parse::<i32>().unwrap());
    r
}

/// Two sessions of a new database with tables A, B and S.C; A has autocommit off.
fn setup(dir: &tempfile::TempDir, name: &str, mode: i32) -> (JdbcConnection, JdbcConnection) {
    let mut a = connect(dir, name, "sa", "sa");
    let b = connect(dir, name, "sa", "sa");
    exec(&a, &format!("SET LOCK_MODE {mode}"));
    exec(&a, "CREATE TABLE A(ID INT PRIMARY KEY, V INT)");
    exec(&a, "CREATE TABLE B(ID INT PRIMARY KEY)");
    exec(&a, "CREATE SCHEMA S");
    exec(&a, "CREATE TABLE S.C(ID INT)");
    exec(&a, "INSERT INTO A VALUES (1, 1)");
    exec(&a, "INSERT INTO B VALUES 1");
    a.set_auto_commit(false).unwrap();
    (a, b)
}

/// After one statement with autocommit off: what both sessions see, then nothing after COMMIT.
#[test]
fn statements_lock_tables_until_the_transaction_ends() {
    let dir = tempfile::tempdir().unwrap();
    let cases: &[(&str, Option<(&str, &str, &str)>)] = &[
        ("INSERT INTO A VALUES (2, 2)", Some(("PUBLIC", "A", "READ"))),
        ("UPDATE A SET V = 3", Some(("PUBLIC", "A", "READ"))),
        ("DELETE FROM A WHERE ID = 5", Some(("PUBLIC", "A", "READ"))),
        ("MERGE INTO A KEY(ID) VALUES (1, 9)", Some(("PUBLIC", "A", "READ"))),
        ("MERGE INTO A USING B ON A.ID = B.ID WHEN MATCHED THEN UPDATE SET V = 4", Some(("PUBLIC", "A", "READ"))),
        ("SELECT * FROM A", None),
        ("SELECT * FROM A FOR UPDATE", None),
        ("SELECT * FROM A WHERE ID = 1 FOR UPDATE", None),
        ("INSERT INTO S.C VALUES 1", Some(("S", "C", "READ"))),
        ("TRUNCATE TABLE B", None),
        ("ALTER TABLE A ADD COLUMN W INT", None),
        ("ALTER TABLE A ALTER COLUMN V SET DEFAULT 5", None),
        ("CREATE INDEX IA ON A(V)", None),
        ("ALTER TABLE A ADD CONSTRAINT CA CHECK (V > 0)", None),
        ("ALTER TABLE B SET REFERENTIAL_INTEGRITY FALSE", Some(("PUBLIC", "B", "WRITE"))),
        ("CREATE TABLE D(X INT)", None),
        ("DROP TABLE B", None),
        ("CREATE VIEW V AS SELECT * FROM A", None),
        ("CREATE SEQUENCE SQ", Some(("PUBLIC", "SYS", "WRITE"))),
        ("COMMENT ON TABLE A IS 'x'", None),
    ];
    for mode in [3, 0] {
        for (i, (sql, lock)) in cases.iter().enumerate() {
            let (a, b) = setup(&dir, &format!("s{mode}_{i}"), mode);
            let id = session_id(&a);
            exec(&a, sql);
            let expected: Vec<String> = match lock {
                Some((schema, table, ty)) if mode == 3 => vec![format!("{schema},{table},{id},{ty}")],
                _ => vec![],
            };
            assert_eq!(locks(&a), expected, "mode {mode}: {sql}");
            assert_eq!(locks(&b), expected, "mode {mode}: {sql}, the other session");
            exec(&a, "COMMIT");
            assert_eq!(locks(&a), Vec::<String>::new(), "mode {mode}: {sql}, after COMMIT");
        }
    }
}

/// A session's tables in the order it locked them; a non-transactional command's commit releases them all.
#[test]
fn locks_in_lock_order_until_a_ddl_commits() {
    let dir = tempfile::tempdir().unwrap();
    for mode in [3, 0] {
        let (a, b) = setup(&dir, &format!("o{mode}"), mode);
        let id = session_id(&a);
        exec(&a, "INSERT INTO B VALUES 2");
        exec(&a, "INSERT INTO A VALUES (2, 2)");
        exec(&a, "UPDATE B SET ID = 3 WHERE ID = 2");
        let expected =
            if mode == 3 { vec![format!("PUBLIC,B,{id},READ"), format!("PUBLIC,A,{id},READ")] } else { vec![] };
        assert_eq!(rows(&a, Q), expected, "mode {mode}");
        exec(&a, "TRUNCATE TABLE A");
        assert_eq!(locks(&a), Vec::<String>::new(), "mode {mode}");
        assert_eq!(locks(&b), Vec::<String>::new(), "mode {mode}");
    }
}

/// Both sessions' locks; ROLLBACK releases a session's own.
#[test]
fn every_session_and_rollback() {
    let dir = tempfile::tempdir().unwrap();
    for mode in [3, 0] {
        let (a, mut b) = setup(&dir, &format!("b{mode}"), mode);
        b.set_auto_commit(false).unwrap();
        let (ia, ib) = (session_id(&a), session_id(&b));
        exec(&a, "INSERT INTO A VALUES (2, 2)");
        exec(&b, "INSERT INTO B VALUES 2");
        let both = if mode == 3 { vec![format!("PUBLIC,A,{ia},READ"), format!("PUBLIC,B,{ib},READ")] } else { vec![] };
        assert_eq!(locks(&a), both, "mode {mode}");
        assert_eq!(locks(&b), both, "mode {mode}");
        exec(&a, "ROLLBACK");
        let b_only = if mode == 3 { vec![format!("PUBLIC,B,{ib},READ")] } else { vec![] };
        assert_eq!(locks(&a), b_only, "mode {mode}");
        exec(&b, "ROLLBACK");
        assert_eq!(locks(&b), Vec::<String>::new(), "mode {mode}");
    }
}

/// A user who is not an admin sees only its own session's locks; an admin sees every session's.
#[test]
fn non_admin_sees_its_own_locks() {
    let dir = tempfile::tempdir().unwrap();
    let (mut a, _b) = setup(&dir, "u", 3);
    a.set_auto_commit(true).unwrap();
    exec(&a, "CREATE USER U PASSWORD 'p'");
    exec(&a, "GRANT ALL ON A TO U");
    a.set_auto_commit(false).unwrap();
    exec(&a, "INSERT INTO B VALUES 2");
    let mut u = connect(&dir, "u", "U", "p");
    u.set_auto_commit(false).unwrap();
    exec(&u, "INSERT INTO A VALUES (3, 3)");
    let (ia, iu) = (session_id(&a), session_id(&u));
    assert_eq!(locks(&u), [format!("PUBLIC,A,{iu},READ")]);
    let mut all = vec![(ia.clone(), format!("PUBLIC,B,{ia},READ")), (iu.clone(), format!("PUBLIC,A,{iu},READ"))];
    all.sort_by_key(|(id, _)| id.parse::<i32>().unwrap());
    assert_eq!(locks(&a), all.into_iter().map(|(_, r)| r).collect::<Vec<_>>());
    exec(&a, "ROLLBACK");
    exec(&u, "ROLLBACK");
}

/// The columns, and a filtered query.
#[test]
fn columns_and_filter() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _b) = setup(&dir, "c", 3);
    assert_eq!(
        rows(
            &a,
            "SELECT COLUMN_NAME || ' ' || DATA_TYPE FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = 'LOCKS' \
             ORDER BY ORDINAL_POSITION"
        ),
        [
            "TABLE_SCHEMA CHARACTER VARYING",
            "TABLE_NAME CHARACTER VARYING",
            "SESSION_ID INTEGER",
            "LOCK_TYPE CHARACTER VARYING"
        ]
    );
    exec(&a, "INSERT INTO A VALUES (2, 2)");
    assert_eq!(
        rows(&a, "SELECT TABLE_NAME, LOCK_TYPE FROM INFORMATION_SCHEMA.LOCKS WHERE SESSION_ID = SESSION_ID()"),
        ["A,READ"]
    );
    exec(&a, "ROLLBACK");
    assert_eq!(rows(&a, Q), Vec::<String>::new());
}

/// `AlterTableSet` is transactional: it does not commit the rows written before it (probe2).
#[test]
fn set_referential_integrity_does_not_commit() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _b) = setup(&dir, "r", 3);
    exec(&a, "INSERT INTO B VALUES 2");
    exec(&a, "ALTER TABLE B SET REFERENTIAL_INTEGRITY FALSE");
    exec(&a, "ROLLBACK");
    assert_eq!(rows(&a, "SELECT COUNT(*) FROM B"), ["1"]);
    exec(&a, "INSERT INTO B VALUES 2");
    exec(&a, "CREATE SEQUENCE SQ");
    exec(&a, "ROLLBACK");
    assert_eq!(rows(&a, "SELECT COUNT(*) FROM B"), ["1"]);
}
