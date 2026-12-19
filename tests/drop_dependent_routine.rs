//! `Database.removeSchemaObject` refuses to drop a function alias or user aggregate that a table's column
//! expressions or check constraints call (`Database.getDependentTable`; `JavaFunction` and `JavaAggregate` add
//! their alias / aggregate under `ExpressionVisitor.GET_DEPENDENCIES`). Every expected answer here was taken from
//! H2 2.3.230 (tools/h2-2.3.230.jar; the probe, its aggregate class `CountAgg` and its output are in keycloak-rs
//! a private probe; probe5 for the subquery clauses).

use std::sync::Once;

use h2database::jdbc::{JdbcConnection, JdbcStatement};
use h2database::schema::trigger_object::TriggerError;
use h2database::schema::user_aggregate::{Aggregate, register_aggregate_class};
use h2database::value::Value;
use h2database::value::type_info::vt;

/// The probe's `CountAgg`: the row count as a `Long` for an INTEGER result, `null` for no rows.
#[derive(Default)]
struct CountAgg(i64);

impl Aggregate for CountAgg {
    fn get_internal_type(&mut self, _input_types: &[i32]) -> Result<i32, TriggerError> {
        Ok(vt::INTEGER)
    }

    fn add(&mut self, _value: Value) -> Result<(), TriggerError> {
        self.0 += 1;
        Ok(())
    }

    fn get_result(&mut self) -> Result<Value, TriggerError> {
        Ok(if self.0 == 0 { Value::Null } else { Value::Bigint(self.0) })
    }
}

fn conn(name: &str) -> JdbcConnection {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| register_aggregate_class("CountAgg", || Box::<CountAgg>::default()));
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap()
}

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn cannot_drop(st: &mut JdbcStatement, sql: &str, object: &str, dependent: &str) {
    let e = st.execute_update(sql).expect_err(sql);
    assert_eq!(e.error_code, 90107, "{sql}: {}", e.message());
    assert_eq!(
        e.message(),
        format!("Cannot drop \"{object}\" because \"{dependent}\" depends on it; SQL statement:\n{sql} [90107-230]")
    );
}

fn routines(st: &mut JdbcStatement, schema: &str) -> Vec<String> {
    let sql =
        format!("SELECT ROUTINE_NAME FROM INFORMATION_SCHEMA.ROUTINES WHERE ROUTINE_SCHEMA = '{schema}' ORDER BY 1");
    assert!(st.execute(&sql).unwrap());
    let rs = st.get_result_set().unwrap();
    (0..rs.row_count()).map(|r| rs.get_string(r, 0).unwrap()).collect()
}

const MYFLOOR: &str = "CREATE ALIAS MYFLOOR FOR 'java.lang.Math.floor'";

#[test]
fn an_alias_called_by_a_column_or_check_cannot_be_dropped() {
    let c = conn("drop_routine_alias");
    let mut st = c.create_statement();
    ok(&mut st, MYFLOOR);
    ok(&mut st, "CREATE TABLE S(Y INT)");
    for table in [
        "T1(X INT CHECK MYFLOOR(X) < 10)",
        "T2(X INT DEFAULT MYFLOOR(-1))",
        "T3(X INT ON UPDATE MYFLOOR(-1))",
        "T4(X INT, Y INT GENERATED ALWAYS AS (MYFLOOR(X)))",
        "T5(X INT, CONSTRAINT C5 CHECK X < (SELECT MYFLOOR(-5)))",
        "T6(X INT CHECK X < (SELECT MAX(MYFLOOR(Y)) FROM S))",
        "T7(X INT CHECK X < (SELECT MAX(Y) FROM S WHERE MYFLOOR(Y) > 0))",
        "T10(X INT CHECK X < (SELECT Y FROM S WHERE Y = MYFLOOR(X)))",
        "T11(X INT CHECK X IN (SELECT MYFLOOR(Y) FROM S))",
        // an aggregate's FILTER and ORDER BY count, and a subquery's ORDER BY, GROUP BY and JOIN ... ON
        "T8(X INT DEFAULT (SELECT MAX(Y) FILTER (WHERE MYFLOOR(Y) > 0) FROM S))",
        "T9(X INT DEFAULT (SELECT LISTAGG(Y) WITHIN GROUP (ORDER BY MYFLOOR(Y)) FROM S))",
        "T14(X INT DEFAULT (SELECT MAX(Y) FROM S ORDER BY MYFLOOR(1)))",
        "T15(X INT DEFAULT (SELECT MAX(Y) FROM S GROUP BY MYFLOOR(Y)))",
        "T16(X INT DEFAULT (SELECT MAX(A.Y) FROM S A JOIN S B ON MYFLOOR(A.Y) = B.Y))",
    ] {
        ok(&mut st, &format!("CREATE TABLE {table}"));
        let name = &table[..table.find('(').unwrap()];
        let dependent = format!("PUBLIC.{name}");
        cannot_drop(&mut st, "DROP ALIAS MYFLOOR", "PUBLIC.MYFLOOR", &dependent);
        cannot_drop(&mut st, "DROP ALIAS IF EXISTS MYFLOOR", "PUBLIC.MYFLOOR", &dependent);
        ok(&mut st, &format!("DROP TABLE {name}"));
    }
    // the first dependent table by name
    ok(&mut st, "CREATE TABLE ZB(X INT CHECK MYFLOOR(X) < 10)");
    ok(&mut st, "CREATE TABLE ZA(X INT DEFAULT MYFLOOR(-1))");
    cannot_drop(&mut st, "DROP ALIAS MYFLOOR", "PUBLIC.MYFLOOR", "PUBLIC.ZA");
    ok(&mut st, "DROP TABLE ZA");
    cannot_drop(&mut st, "DROP ALIAS MYFLOOR", "PUBLIC.MYFLOOR", "PUBLIC.ZB");
    ok(&mut st, "DROP TABLE ZB");
    ok(&mut st, "DROP ALIAS MYFLOOR");
    assert!(routines(&mut st, "PUBLIC").is_empty());
}

#[test]
fn what_does_not_keep_an_alias() {
    let c = conn("drop_routine_alias_not");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE S(Y INT)");
    // a derived table's expressions, a window's PARTITION BY, a view a check reads, a domain's check
    for (setup, table) in [
        (None, "T12(X INT CHECK X < (SELECT MAX(Y) FROM (SELECT MYFLOOR(Y) Y FROM S)))"),
        (None, "T17(X INT CHECK X < (SELECT MAX(Y) OVER (PARTITION BY MYFLOOR(Y)) FROM S))"),
        (None, "T18(X INT DEFAULT (SELECT MAX(Y) OVER (PARTITION BY MYFLOOR(Y)) FROM S))"),
        (Some("CREATE VIEW W AS SELECT MYFLOOR(Y) Y FROM S"), "T13(X INT CHECK X < (SELECT MAX(Y) FROM W))"),
        (Some("CREATE DOMAIN D INT CHECK MYFLOOR(VALUE) < 5"), "T9(X D)"),
    ] {
        ok(&mut st, MYFLOOR);
        if let Some(sql) = setup {
            ok(&mut st, sql);
        }
        ok(&mut st, &format!("CREATE TABLE {table}"));
        ok(&mut st, "DROP ALIAS MYFLOOR");
        ok(&mut st, &format!("DROP TABLE {}", &table[..table.find('(').unwrap()]));
    }
}

#[test]
fn an_aggregate_called_by_a_check_or_default_cannot_be_dropped() {
    let c = conn("drop_routine_aggregate");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE AGGREGATE CNT FOR 'CountAgg'");
    ok(&mut st, "CREATE TABLE S(Y INT)");
    for table in [
        "T1(X INT CHECK X < (SELECT CNT(Y) FROM S))",
        "T2(X INT DEFAULT (SELECT CNT(Y) FROM S))",
        // a window aggregate too (its window does not count)
        "T5(X INT DEFAULT (SELECT CNT(Y) OVER () FROM S))",
        "T6(X INT DEFAULT (SELECT CNT(Y) FILTER (WHERE Y > 0) FROM S))",
        // and in HAVING, also inside a subquery of it
        "T4(X INT DEFAULT (SELECT MAX(Y) FROM S HAVING CNT(Y) > 0))",
        "T7(X INT DEFAULT (SELECT COUNT(*) FROM S HAVING MAX(Y) > (SELECT CNT(Y) FROM S)))",
    ] {
        ok(&mut st, &format!("CREATE TABLE {table}"));
        let name = &table[..table.find('(').unwrap()];
        let dependent = format!("PUBLIC.{name}");
        cannot_drop(&mut st, "DROP AGGREGATE CNT", "PUBLIC.CNT", &dependent);
        cannot_drop(&mut st, "DROP AGGREGATE IF EXISTS CNT", "PUBLIC.CNT", &dependent);
        ok(&mut st, &format!("DROP TABLE {name}"));
    }
    ok(&mut st, "DROP AGGREGATE CNT");
    assert!(routines(&mut st, "PUBLIC").is_empty());
}

#[test]
fn drop_schema_cascade_stops_at_a_routine_a_table_calls() {
    let c = conn("drop_routine_schema");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE S(Y INT)");
    ok(&mut st, "CREATE SCHEMA S2");
    ok(&mut st, "CREATE ALIAS S2.F FOR 'java.lang.Math.floor'");
    ok(&mut st, "CREATE AGGREGATE S2.G FOR 'CountAgg'");
    ok(&mut st, "CREATE TABLE T8(X INT CHECK S2.F(X) < 10)");
    cannot_drop(&mut st, "DROP SCHEMA S2 CASCADE", "S2.F", "PUBLIC.T8");
    assert_eq!(routines(&mut st, "S2"), ["F", "G"]);
    ok(&mut st, "DROP TABLE T8");
    // F goes before G fails, and stays gone
    ok(&mut st, "CREATE TABLE T9(X INT CHECK X < (SELECT S2.G(Y) FROM S))");
    cannot_drop(&mut st, "DROP SCHEMA S2 CASCADE", "S2.G", "PUBLIC.T9");
    assert_eq!(routines(&mut st, "S2"), ["G"]);
    ok(&mut st, "DROP TABLE T9");
    ok(&mut st, "CREATE ALIAS S2.F FOR 'java.lang.Math.floor'");
    ok(&mut st, "CREATE TABLE T10(X INT CHECK S2.F(X) < 10)");
    // tables go first
    ok(&mut st, "DROP ALL OBJECTS");
    assert!(routines(&mut st, "S2").is_empty());
}
