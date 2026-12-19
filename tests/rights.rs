//! Access rights of non-admin users: the statements of H2's `TestRights` that need no Java class
//! of the test; every expected answer was taken from H2 2.3.230 (tools/h2-2.3.230.jar) with the same statements.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn admin(name: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "SA", "").unwrap()
}

fn user(name: &str, user: &str, password: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), user, password).unwrap()
}

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn code(st: &mut JdbcStatement, sql: &str) -> i32 {
    st.execute(sql).err().unwrap_or_else(|| panic!("{sql}: no error")).error_code
}

fn rows(st: &mut JdbcStatement, sql: &str) -> usize {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    st.get_result_set().unwrap().row_count()
}

const NOT_ENOUGH_RIGHTS: i32 = 90096;
const ADMIN_REQUIRED: i32 = 90040;

#[test]
fn disallowed_tables_and_metadata_for_a_non_admin() {
    let c = admin("rights_disallowed");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE USER IF NOT EXISTS TEST PASSWORD 'TEST'");
    ok(&mut st, "CREATE ROLE TEST_ROLE");
    ok(&mut st, "CREATE TABLE ADMIN_ONLY(ID INT)");
    ok(&mut st, "CREATE TABLE TEST(ID INT)");
    ok(&mut st, "GRANT ALL ON TEST TO TEST");
    let c2 = user("rights_disallowed", "TEST", "TEST");
    let mut st2 = c2.create_statement();
    let sql = "select * from admin_only where 1=0";
    ok(&mut st, sql);
    assert_eq!(code(&mut st2, sql), NOT_ENOUGH_RIGHTS);
    for s in [
        "information_schema.settings where setting_name='property.java.runtime.version'",
        "information_schema.users where user_name='SA'",
        "information_schema.roles",
        "information_schema.rights",
        "information_schema.sessions where user_name='SA'",
    ] {
        let sql = format!("select * from {s}");
        assert_eq!(rows(&mut st2, &sql), 0, "{s}");
        assert!(rows(&mut st, &sql) > 0, "{s}");
    }
}

fn success_error(success: &mut JdbcStatement, error: &mut JdbcStatement, sql: &str, expected: i32) {
    assert_eq!(code(error, sql), expected, "{sql}");
    ok(success, sql);
}

/// `TestRights.testSchemaOwner` without the statements that load the test's Java classes (CREATE AGGREGATE, CREATE
/// TRIGGER, DROP AGGREGATE, DROP TRIGGER): the schema owner, directly or through a role, and ALTER ANY SCHEMA.
#[test]
fn schema_owner_and_alter_any_schema() {
    let a = admin("rights_schema_owner");
    let mut st_admin = a.create_statement();
    ok(&mut st_admin, "CREATE USER SCHEMA_ADMIN PASSWORD '1'");
    ok(&mut st_admin, "GRANT ALTER ANY SCHEMA TO SCHEMA_ADMIN");
    let c_admin = user("rights_schema_owner", "SCHEMA_ADMIN", "1");
    let mut st_schema_admin = c_admin.create_statement();
    ok(&mut st_admin, "CREATE USER SCHEMA_OWNER PASSWORD '1'");
    let c_owner = user("rights_schema_owner", "SCHEMA_OWNER", "1");
    let mut st_owner = c_owner.create_statement();
    ok(&mut st_admin, "CREATE USER OTHER PASSWORD '1'");
    let c_other = user("rights_schema_owner", "OTHER", "1");
    let mut st_other = c_other.create_statement();
    for authorization in ["SCHEMA_OWNER", "SCHEMA_OWNER_ROLE"] {
        if authorization == "SCHEMA_OWNER_ROLE" {
            ok(&mut st_admin, "CREATE ROLE SCHEMA_OWNER_ROLE");
            ok(&mut st_admin, "GRANT SCHEMA_OWNER_ROLE TO SCHEMA_OWNER");
        }
        success_error(
            &mut st_schema_admin,
            &mut st_owner,
            &format!("CREATE SCHEMA S AUTHORIZATION {authorization}"),
            ADMIN_REQUIRED,
        );
        for sql in [
            "CREATE DOMAIN S.D INT",
            "ALTER DOMAIN S.D ADD CONSTRAINT S.D_C CHECK (VALUE > 0)",
            "ALTER DOMAIN S.D DROP CONSTRAINT S.D_C",
            "ALTER DOMAIN S.D RENAME TO S.D2",
            "DROP DOMAIN S.D2",
            "CREATE CONSTANT S.C VALUE 1",
            "DROP CONSTANT S.C",
        ] {
            success_error(&mut st_owner, &mut st_other, sql, NOT_ENOUGH_RIGHTS);
        }
        success_error(
            &mut st_admin,
            &mut st_schema_admin,
            "CREATE ALIAS S.F FOR 'java.lang.Math.max(long,long)'",
            ADMIN_REQUIRED,
        );
        for sql in [
            "DROP ALIAS S.F",
            "CREATE SEQUENCE S.S",
            "ALTER SEQUENCE S.S RESTART WITH 2",
            "DROP SEQUENCE S.S",
            "CREATE VIEW S.V AS SELECT 1",
            "ALTER VIEW S.V RECOMPILE",
            "ALTER VIEW S.V RENAME TO S.V2",
            "DROP VIEW S.V2",
            "CREATE TABLE S.T(ID INT)",
            "ALTER TABLE S.T ADD V INT",
            "ALTER TABLE S.T ADD CONSTRAINT S.T_C UNIQUE(V)",
            "ALTER TABLE S.T DROP CONSTRAINT S.T_C",
            "CREATE UNIQUE INDEX S.I ON S.T(V)",
            "ALTER INDEX S.I RENAME TO S.I2",
            "DROP INDEX S.I2",
            "GRANT SELECT ON S.T TO OTHER",
            "REVOKE SELECT ON S.T FROM OTHER",
            "ALTER TABLE S.T RENAME TO S.T2",
            "DROP TABLE S.T2",
            "DROP SCHEMA S",
        ] {
            success_error(&mut st_owner, &mut st_other, sql, NOT_ENOUGH_RIGHTS);
        }
    }
    for sql in [
        "GRANT ALTER ANY SCHEMA TO OTHER",
        "REVOKE ALTER ANY SCHEMA FROM OTHER",
        "CREATE USER U PASSWORD '1'",
        "CREATE ROLE R",
        "GRANT R TO U",
        "REVOKE R FROM U",
        "DROP USER U",
        "DROP ROLE R",
    ] {
        success_error(&mut st_admin, &mut st_schema_admin, sql, ADMIN_REQUIRED);
    }
}
