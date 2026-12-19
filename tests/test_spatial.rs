//! `TestSpatial` (test:db/TestSpatial.java): the statements of the methods that call the test class's own Java
//! aliases (`testJavaAlias`, `testJavaAliasTableFunction`, `testValueConversion`, `testTableFunctionGeometry`,
//! `testAggregateWithGeometry`), with the Java inputs. The aliases (`geomFromText`, `getRandomGeometryTable`,
//! `getObjectString`, `pointTable`, `TableEnvelope`) are ported in `tools::junit_classes` and registered under
//! `org.h2.test.db.TestSpatial`. Expected values are the Java asserts, confirmed by the networked harness running
//! the unmodified class against H2's client (`tests/h2_junit.rs`, docs/upstream-tests.md section 10j).

use std::sync::Once;

use h2database::jdbc::{JdbcConnection, JdbcStatement};
use h2database::tools::junit_classes;

const CLASS: &str = "org.h2.test.db.TestSpatial";

fn connect(name: &str) -> JdbcConnection {
    static ONCE: Once = Once::new();
    ONCE.call_once(junit_classes::register);
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap()
}

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn rows(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    let rs = st.execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    let cols = rs.columns().len();
    (0..rs.row_count())
        .map(|r| {
            (0..cols).map(|c| rs.get_string(r, c).unwrap_or_else(|| "null".into())).collect::<Vec<_>>().join(" | ")
        })
        .collect()
}

#[test]
fn test_java_alias() {
    let mut st = connect("spatial_alias").create_statement();
    ok(&mut st, &format!("CREATE ALIAS T_GEOM_FROM_TEXT FOR '{CLASS}.geomFromText'"));
    ok(&mut st, "create table test(id int primary key auto_increment, the_geom geometry)");
    ok(
        &mut st,
        "insert into test(the_geom) values(T_GEOM_FROM_TEXT('POLYGON ((62 48, 84 48, 84 42, 56 34, 62 48))',1488))",
    );
    ok(&mut st, "DROP ALIAS T_GEOM_FROM_TEXT");
    // the JTS Geometry's toString is its WKT; the value's own string carries the SRID
    assert_eq!(rows(&mut st, "select the_geom from test"), ["SRID=1488;POLYGON ((62 48, 84 48, 84 42, 56 34, 62 48))"]);
}

#[test]
fn test_java_alias_table_function() {
    let mut st = connect("spatial_random").create_statement();
    ok(&mut st, &format!("CREATE ALIAS T_RANDOM_GEOM_TABLE FOR '{CLASS}.getRandomGeometryTable'"));
    ok(&mut st, "create table test as select * from T_RANDOM_GEOM_TABLE(42,20,-100,100,-100,100,4)");
    ok(&mut st, "DROP ALIAS T_RANDOM_GEOM_TABLE");
    assert_eq!(rows(&mut st, "select count(*) from test"), ["20"]);
    // every row is a two-point line inside the box widened by maxLength
    assert_eq!(
        rows(&mut st, "select count(*) from test where \"the_geom\" && 'LINESTRING(-104 -104, 104 104)'::geometry"),
        ["20"]
    );
}

#[test]
fn test_value_conversion() {
    let mut st = connect("spatial_obj").create_statement();
    ok(&mut st, &format!("CREATE ALIAS OBJ_STRING FOR '{CLASS}.getObjectString'"));
    assert_eq!(rows(&mut st, "select OBJ_STRING('POINT( 15 25 )'::geometry)"), ["POINT (15 25)"]);
}

#[test]
fn test_table_function_geometry() {
    let mut st = connect("spatial_point").create_statement();
    ok(&mut st, &format!("CREATE ALIAS POINT_TABLE FOR '{CLASS}.pointTable'"));
    ok(&mut st, "create table test as select * from point_table(1, 1)");
    assert_eq!(
        rows(
            &mut st,
            "select DATA_TYPE from INFORMATION_SCHEMA.COLUMNS where TABLE_NAME = 'TEST' and COLUMN_NAME = 'THE_GEOM'"
        ),
        ["GEOMETRY"]
    );
    assert_eq!(rows(&mut st, "select the_geom from test"), ["POINT (1 1)"]);
}

#[test]
fn test_aggregate_with_geometry() {
    let mut st = connect("spatial_agg").create_statement();
    ok(&mut st, &format!("CREATE AGGREGATE TABLE_ENVELOPE FOR '{CLASS}$TableEnvelope'"));
    ok(&mut st, "CREATE TABLE test(the_geom GEOMETRY)");
    ok(&mut st, "INSERT INTO test VALUES ('POINT(1 1)'), (null), (null), ('POINT(10 5)')");
    let rs = st.execute_query("select TABLE_ENVELOPE(the_geom) from test").unwrap();
    assert_eq!(rs.type_info(0).sql(), "GEOMETRY");
    assert_eq!(rs.row_count(), 1);
    // new Envelope(1, 10, 1, 5): the JTS polygon of the envelope
    assert_eq!(rs.get_string(0, 0).unwrap(), "POLYGON ((1 1, 1 5, 10 5, 10 1, 1 1))");
}
