//! `TestFunctions` (test:db/TestFunctions.java), the methods ported so far: calls of user-defined aggregates
//! (`JavaAggregate`). The upstream fixtures `MedianString` and `MedianStringType` are ported as
//! Rust `Aggregate`s registered under their Java class names; h2-rs's own tests below them use two more fixtures.
//! Every expected answer was taken from H2 2.3.230 (tools/h2-2.3.230.jar; the probe and its output are in
//!.

use std::sync::Once;

use h2database::jdbc::{JdbcConnection, JdbcStatement};
use h2database::message::DbException;
use h2database::schema::trigger_object::TriggerError;
use h2database::schema::user_aggregate::{Aggregate, register_aggregate_class};
use h2database::tools::junit_classes::{self, MEDIAN_STRING, MEDIAN_STRING_TYPE, java_object};
use h2database::tools::trace_replay::Arg;
use h2database::value::Value;
use h2database::value::ops;
use h2database::value::type_info::vt;

const SHAPES: &str = "org.h2.test.db.TestFunctions$Shapes";
const COUNT_INT: &str = "org.h2.test.db.TestFunctions$CountInt";

/// h2-rs's own probe fixture: what `getInternalType` was given on this instance (`null`: it never is, the type
/// comes from another instance) and the class and value of every object `add` received, `[...]` for an `Object[]`.
#[derive(Default)]
struct Shapes {
    added: Vec<String>,
    types: Option<String>,
}

impl Aggregate for Shapes {
    fn get_internal_type(&mut self, input_types: &[i32]) -> Result<i32, TriggerError> {
        self.types = Some(format!("{input_types:?}"));
        Ok(vt::VARCHAR)
    }

    fn add(&mut self, value: Value) -> Result<(), TriggerError> {
        let one = |v: &Value| match v {
            Value::Null => "null".to_string(),
            v => {
                let (class, s) = java_object(v);
                format!("{class}:{s}")
            }
        };
        self.added.push(match &value {
            Value::Array(list) => format!("[{}]", list.iter().map(one).collect::<Vec<_>>().join(",")),
            v => one(v),
        });
        Ok(())
    }

    fn get_result(&mut self) -> Result<Value, TriggerError> {
        Ok(Value::Varchar(format!("{}/{}", self.types.as_deref().unwrap_or("null"), self.added.join(";"))))
    }
}

/// h2-rs's own probe fixture: the row count as a `Long` for an INTEGER result, `null` for no rows.
#[derive(Default)]
struct CountInt(i64);

impl Aggregate for CountInt {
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

fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        junit_classes::register();
        register_aggregate_class(SHAPES, || Box::<Shapes>::default());
        register_aggregate_class(COUNT_INT, || Box::<CountInt>::default());
    });
}

/// `getConnection("functions")` in TestAll's file configuration: a file database in `dir`.
fn connect(dir: &tempfile::TempDir) -> JdbcConnection {
    register();
    let db = dir.path().join("functions");
    JdbcConnection::connect(&format!("jdbc:h2:{}", db.to_str().unwrap()), "sa", "sa").unwrap()
}

fn mem(name: &str) -> JdbcConnection {
    register();
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap()
}

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

/// The rows of a query, columns joined with ` | `, `null` for NULL.
fn rows(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    let rs = st.execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    let cols = rs.columns().len();
    (0..rs.row_count())
        .map(|r| {
            (0..cols).map(|c| rs.get_string(r, c).unwrap_or_else(|| "null".into())).collect::<Vec<_>>().join(" | ")
        })
        .collect()
}

/// The labels and type names of a query's columns.
fn labels(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    let rs = st.execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    (0..rs.columns().len()).map(|c| format!("{}:{}", rs.columns()[c].0, rs.type_info(c).sql())).collect()
}

fn error(st: &mut JdbcStatement, sql: &str) -> DbException {
    match st.execute(sql) {
        Ok(_) => panic!("{sql}: no error"),
        Err(e) => e,
    }
}

/// `meta.getProcedures(null, null, pattern)`: (PROCEDURE_SCHEM, PROCEDURE_NAME, PROCEDURE_TYPE, SPECIFIC_NAME).
fn procedures(c: &JdbcConnection, pattern: &str) -> Vec<String> {
    let rs = c
        .get_meta_data()
        .result_set_call("getProcedures", &[Arg::Null, Arg::Null, Arg::Str(pattern.to_string())])
        .unwrap()
        .unwrap();
    let col = |name: &str| rs.columns().iter().position(|(n, _)| n == name).unwrap();
    let (schema, name, ty, specific) =
        (col("PROCEDURE_SCHEM"), col("PROCEDURE_NAME"), col("PROCEDURE_TYPE"), col("SPECIFIC_NAME"));
    (0..rs.row_count())
        .map(|r| {
            [schema, name, ty, specific]
                .iter()
                .map(|&c| rs.get_string(r, c).unwrap_or_else(|| "null".into()))
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect()
}

/// The statements of `SCRIPT` that contain `needle`.
fn script_lines(st: &mut JdbcStatement, needle: &str) -> Vec<String> {
    rows(st, "SCRIPT").into_iter().filter(|l| l.contains(needle)).collect()
}

#[test]
fn test_aggregate() {
    let dir = tempfile::tempdir().unwrap();
    let mut conn = connect(&dir);
    let mut stat = conn.create_statement();
    ok(&mut stat, &format!("CREATE AGGREGATE SIMPLE_MEDIAN FOR '{MEDIAN_STRING}'"));
    ok(&mut stat, &format!("CREATE AGGREGATE IF NOT EXISTS SIMPLE_MEDIAN FOR '{MEDIAN_STRING}'"));
    ok(&mut stat, "CREATE SCHEMA S1");
    ok(&mut stat, &format!("CREATE AGGREGATE S1.MEDIAN2 FOR '{MEDIAN_STRING}'"));
    assert_eq!(rows(&mut stat, "SELECT SIMPLE_MEDIAN(X) FROM SYSTEM_RANGE(1, 9)"), ["5"]);
    let e = error(&mut stat, "SELECT MEDIAN2(X) FROM SYSTEM_RANGE(1, 9)");
    assert_eq!(e.error_code, h2database::message::FUNCTION_NOT_FOUND_1, "{}", e.message());
    assert_eq!(rows(&mut stat, "SELECT S1.MEDIAN2(X) FROM SYSTEM_RANGE(1, 9)"), ["5"]);

    ok(&mut stat, "CREATE TABLE DATA(V INT)");
    ok(&mut stat, "INSERT INTO DATA VALUES (1), (3), (2), (1), (1), (2), (1), (1), (1), (1), (1)");
    assert_eq!(rows(&mut stat, "SELECT SIMPLE_MEDIAN(V), SIMPLE_MEDIAN(DISTINCT V) FROM DATA"), ["1 | 2"]);
    drop(stat);
    conn.close().unwrap();

    // not config.memory: reopened
    let mut conn = connect(&dir);
    let mut stat = conn.create_statement();
    rows(&mut stat, "SELECT SIMPLE_MEDIAN(X) FROM SYSTEM_RANGE(1, 9)");
    assert_eq!(procedures(&conn, "SIMPLE_MEDIAN"), ["PUBLIC | SIMPLE_MEDIAN | 2 | SIMPLE_MEDIAN"]);
    assert_eq!(procedures(&conn, "MEDIAN2"), ["S1 | MEDIAN2 | 2 | MEDIAN2"]);
    assert!(!script_lines(&mut stat, "\"PUBLIC\".\"SIMPLE_MEDIAN\"").is_empty());
    assert!(!script_lines(&mut stat, "\"S1\".\"MEDIAN2\"").is_empty());
    ok(&mut stat, "DROP AGGREGATE SIMPLE_MEDIAN");
    ok(&mut stat, "DROP AGGREGATE IF EXISTS SIMPLE_MEDIAN");
    ok(&mut stat, "DROP AGGREGATE S1.MEDIAN2");
    ok(&mut stat, "DROP SCHEMA S1");
    drop(stat);
    conn.close().unwrap();
}

#[test]
fn test_aggregate_type() {
    let dir = tempfile::tempdir().unwrap();
    let mut conn = connect(&dir);
    let mut stat = conn.create_statement();
    ok(&mut stat, &format!("CREATE AGGREGATE SIMPLE_MEDIAN FOR '{MEDIAN_STRING_TYPE}'"));
    ok(&mut stat, &format!("CREATE AGGREGATE IF NOT EXISTS SIMPLE_MEDIAN FOR '{MEDIAN_STRING_TYPE}'"));
    assert_eq!(rows(&mut stat, "SELECT SIMPLE_MEDIAN(X) FROM SYSTEM_RANGE(1, 9)"), ["5"]);
    assert_eq!(rows(&mut stat, "SELECT SIMPLE_MEDIAN(X) FILTER (WHERE X > 2) FROM SYSTEM_RANGE(1, 9)"), ["6"]);
    // upstream checks the first 8 of the 9 rows
    let r = rows(&mut stat, "SELECT SIMPLE_MEDIAN(X) OVER () FROM SYSTEM_RANGE(1, 9)");
    assert!(r.len() >= 8);
    for v in &r[..8] {
        assert_eq!(v, "5");
    }
    let r = rows(&mut stat, "SELECT SIMPLE_MEDIAN(X) OVER (PARTITION BY X) FROM SYSTEM_RANGE(1, 9)");
    assert!(r.len() >= 8);
    for i in 1..9 {
        assert_eq!(r[i - 1], i.to_string());
    }
    drop(stat);
    conn.close().unwrap();

    // not config.memory: reopened
    let mut conn = connect(&dir);
    let mut stat = conn.create_statement();
    rows(&mut stat, "SELECT SIMPLE_MEDIAN(X) FROM SYSTEM_RANGE(1, 9)");
    assert_eq!(procedures(&conn, "SIMPLE_MEDIAN").len(), 1);
    assert!(!script_lines(&mut stat, "SIMPLE_MEDIAN").is_empty());
    ok(&mut stat, "DROP AGGREGATE SIMPLE_MEDIAN");
    ok(&mut stat, "DROP AGGREGATE IF EXISTS SIMPLE_MEDIAN");
    drop(stat);
    conn.close().unwrap();
}

// ---------------------------------------------------------------------------------------------------------------
// h2-rs's own: the rest of the jar probe (p1.txt)

#[test]
fn result_types_and_labels() {
    let c = mem("functions_labels");
    let mut st = c.create_statement();
    ok(&mut st, &format!("CREATE AGGREGATE SIMPLE_MEDIAN FOR '{MEDIAN_STRING}'"));
    ok(&mut st, "CREATE TABLE DATA(V INT)");
    ok(&mut st, "INSERT INTO DATA VALUES 1");
    assert_eq!(
        labels(&mut st, "SELECT SIMPLE_MEDIAN(V), SIMPLE_MEDIAN(DISTINCT V) FROM DATA"),
        ["SIMPLE_MEDIAN(V):CHARACTER VARYING", "SIMPLE_MEDIAN(V):CHARACTER VARYING"]
    );
    ok(&mut st, &format!("CREATE AGGREGATE MS FOR '{MEDIAN_STRING_TYPE}'"));
    assert_eq!(
        labels(&mut st, "SELECT MS(X) FILTER (WHERE X > 2) FROM SYSTEM_RANGE(1, 9)"),
        ["MS(X) FILTER (WHERE X > 2):CHARACTER VARYING"]
    );
}

#[test]
fn ordered_windows_and_frames() {
    let c = mem("functions_windows");
    let mut st = c.create_statement();
    ok(&mut st, &format!("CREATE AGGREGATE SIMPLE_MEDIAN FOR '{MEDIAN_STRING_TYPE}'"));
    assert_eq!(
        rows(&mut st, "SELECT X, SIMPLE_MEDIAN(X) OVER (ORDER BY X) FROM SYSTEM_RANGE(1, 5)"),
        ["1 | 1", "2 | 2", "3 | 2", "4 | 3", "5 | 3"]
    );
    assert_eq!(
        rows(
            &mut st,
            "SELECT X, SIMPLE_MEDIAN(X) FILTER (WHERE X <> 2) OVER (ORDER BY X ROWS BETWEEN 1 PRECEDING AND 1 \
             FOLLOWING) FROM SYSTEM_RANGE(1, 5)"
        ),
        ["1 | 1", "2 | 3", "3 | 4", "4 | 4", "5 | 5"]
    );
}

fn shapes_table(st: &mut JdbcStatement) {
    ok(st, &format!("CREATE AGGREGATE SH FOR '{SHAPES}'"));
    ok(st, &format!("CREATE AGGREGATE CI FOR '{COUNT_INT}'"));
    ok(st, &format!("CREATE AGGREGATE MS FOR '{MEDIAN_STRING_TYPE}'"));
    ok(st, "CREATE TABLE T(A INT, B VARCHAR, C DOUBLE, D DATE, E BOOLEAN, F NUMERIC(10,2), G BIGINT)");
    ok(
        st,
        "INSERT INTO T VALUES (1, 'x', 1.5, DATE '2020-01-02', TRUE, 1.25, 7), (NULL, NULL, NULL, NULL, NULL, NULL, \
         NULL), (1, 'x', 1.5, DATE '2020-01-02', TRUE, 1.25, 7), (2, 'a', 0.5, DATE '2019-01-01', FALSE, 3, -1)",
    );
}

#[test]
fn add_receives_default_objects_and_arrays() {
    let c = mem("functions_shapes");
    let mut st = c.create_statement();
    shapes_table(&mut st);
    assert_eq!(rows(&mut st, "SELECT SH(A) FROM T"), ["null/Integer:1;null;Integer:1;Integer:2"]);
    assert_eq!(
        rows(&mut st, "SELECT SH(B), SH(C), SH(D), SH(E), SH(F), SH(G) FROM T"),
        ["null/String:x;null;String:x;String:a | null/Double:1.5;null;Double:1.5;Double:0.5 | \
          null/LocalDate:2020-01-02;null;LocalDate:2020-01-02;LocalDate:2019-01-01 | \
          null/Boolean:true;null;Boolean:true;Boolean:false | \
          null/BigDecimal:1.25;null;BigDecimal:1.25;BigDecimal:3.00 | null/Long:7;null;Long:7;Long:-1"]
    );
    assert_eq!(
        rows(&mut st, "SELECT SH(A, B) FROM T"),
        ["null/[Integer:1,String:x];[null,null];[Integer:1,String:x];[Integer:2,String:a]"]
    );
    assert_eq!(
        rows(&mut st, "SELECT SH(A) FROM T GROUP BY A ORDER BY 1"),
        ["null/Integer:1;Integer:1", "null/Integer:2", "null/null"]
    );
}

#[test]
fn distinct_collects_sorted_values_without_nulls() {
    let c = mem("functions_distinct");
    let mut st = c.create_statement();
    shapes_table(&mut st);
    assert_eq!(rows(&mut st, "SELECT SH(DISTINCT A) FROM T"), ["null/Integer:1;Integer:2"]);
    assert_eq!(rows(&mut st, "SELECT SH(DISTINCT B) FROM T"), ["null/String:a;String:x"]);
    // a row of NULLs is no NULL
    assert_eq!(
        rows(&mut st, "SELECT SH(DISTINCT A, B) FROM T"),
        ["null/[null,null];[Integer:1,String:x];[Integer:2,String:a]"]
    );
    assert_eq!(rows(&mut st, "SELECT CI(DISTINCT A) FROM T"), ["2"]);
}

#[test]
fn results_convert_to_the_internal_type_and_empty_input_asks_a_new_instance() {
    let c = mem("functions_results");
    let mut st = c.create_statement();
    shapes_table(&mut st);
    assert_eq!(rows(&mut st, "SELECT SH(A) FROM T WHERE 1 = 0"), ["null/"]);
    assert_eq!(rows(&mut st, "SELECT SH(DISTINCT A) FROM T WHERE 1 = 0"), ["null/"]);
    assert_eq!(labels(&mut st, "SELECT CI(A) FROM T"), ["CI(A):INTEGER"]);
    assert_eq!(rows(&mut st, "SELECT CI(A) FROM T"), ["4"]);
    assert_eq!(rows(&mut st, "SELECT CI(A) FROM T WHERE 1 = 0"), ["null"]);
    assert_eq!(rows(&mut st, "SELECT B, CI(A) FROM T GROUP BY B ORDER BY B"), ["null | 1", "a | 1", "x | 2"]);
    assert_eq!(rows(&mut st, "SELECT CI(A) + 1 FROM T"), ["5"]);
    assert_eq!(rows(&mut st, "SELECT A FROM T GROUP BY A HAVING CI(A) > 1"), ["1"]);
}

#[test]
fn sql_names_the_aggregate_without_schema_or_distinct() {
    let c = mem("functions_sql");
    let mut st = c.create_statement();
    shapes_table(&mut st);
    // keycloak-rs a private probe (one view each: h2-rs refuses a window aggregate over
    // ungrouped columns in a group query that H2 accepts, for built-in aggregates alike)
    ok(&mut st, "CREATE VIEW V AS SELECT SH(DISTINCT A) X, CI(A) FILTER (WHERE A > 1) Y FROM T");
    ok(&mut st, "CREATE VIEW W AS SELECT SH(A, B) OVER (PARTITION BY B) Z FROM T");
    assert_eq!(
        rows(
            &mut st,
            "SELECT TABLE_NAME, VIEW_DEFINITION FROM INFORMATION_SCHEMA.VIEWS WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1"
        ),
        [
            "V | SELECT\n    \"SH\"(\"A\") AS \"X\",\n    \"CI\"(\"A\") FILTER (WHERE \"A\" > 1) AS \"Y\"\nFROM \"PUBLIC\".\"T\"\nGROUP BY ()",
            "W | SELECT\n    \"SH\"(\"A\", \"B\") OVER (PARTITION BY \"B\") AS \"Z\"\nFROM \"PUBLIC\".\"T\""
        ]
    );
    let plan = ["SELECT\n    \"CI\"(\"A\")\nFROM \"PUBLIC\".\"T\"\n    /* PUBLIC.T.tableScan */"];
    assert_eq!(rows(&mut st, "EXPLAIN SELECT CI(A) FROM T"), plan);
    assert_eq!(rows(&mut st, "EXPLAIN SELECT PUBLIC.CI(A) FROM T"), plan);
}

#[test]
fn errors() {
    let c = mem("functions_errors");
    let mut st = c.create_statement();
    shapes_table(&mut st);
    let general = |st: &mut JdbcStatement, sql: &str, text: &str| {
        let e = error(st, sql);
        assert_eq!(e.error_code, h2database::message::GENERAL_ERROR_1, "{sql}: {}", e.message());
        assert!(e.message().starts_with(&format!("General error: \"{text}\"")), "{sql}: {}", e.message());
    };
    general(
        &mut st,
        "SELECT MS(A) FROM T WHERE 1 = 0",
        "java.lang.IndexOutOfBoundsException: Index 0 out of bounds for length 0",
    );
    general(
        &mut st,
        "SELECT MS(A) FROM T",
        "java.lang.NullPointerException: Cannot invoke \"\"Object.toString()\"\" because \"\"<parameter1>\"\" is null",
    );
    general(
        &mut st,
        "CALL CI(1)",
        "java.lang.NullPointerException: Cannot invoke \"\"org.h2.command.query.Select.setGroupQuery()\"\" because \
         \"\"this.currentSelect\"\" is null",
    );
    let syntax = |st: &mut JdbcStatement, sql: &str, marked: &str| {
        let e = error(st, sql);
        assert_eq!(e.error_code, h2database::message::SYNTAX_ERROR_2, "{sql}: {}", e.message());
        assert!(e.message().starts_with(&format!("Syntax error in SQL statement \"{marked}\"")), "{}", e.message());
    };
    syntax(&mut st, "SELECT CI(*) FROM T", "SELECT CI([*]*) FROM T");
    syntax(&mut st, "SELECT CI() FROM T", "SELECT CI([*]) FROM T");
    syntax(&mut st, "SELECT SH(A ORDER BY A) FROM T", "SELECT SH(A [*]ORDER BY A) FROM T");
    let e = error(&mut st, "SELECT CI(CI(A)) FROM T");
    assert_eq!(e.error_code, h2database::message::INVALID_USE_OF_AGGREGATE_FUNCTION_1, "{}", e.message());
    ok(&mut st, "CREATE FORCE AGGREGATE MISSING FOR 'no.such.Clazz'");
    let e = error(&mut st, "SELECT MISSING(A) FROM T");
    assert_eq!(e.error_code, h2database::message::CLASS_NOT_FOUND_1, "{}", e.message());
}

/// `assertResult(expected, stat, sql)` and `assertThrows(ErrorCode.INVALID_TO_CHAR_FORMAT, stat, sql)`: `Ok` is the
/// first column of the first row, `Err` the error code.
fn assert_to_char(st: &mut JdbcStatement, cases: &[(Result<&str, i32>, &str)]) {
    for (expected, sql) in cases {
        match expected {
            Ok(want) => {
                let rs = st.execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
                assert_eq!(rs.get_string(0, 0).as_deref(), Some(*want), "{sql}");
            }
            Err(code) => assert_eq!(error(st, sql).error_code, *code, "{sql}"),
        }
    }
}

const INVALID_TO_CHAR_FORMAT: i32 = h2database::message::INVALID_TO_CHAR_FORMAT;

/// `TestFunctions.testToCharFromDateTime`, assertion by assertion with the statements verbatim. The JVM's default
/// time zone and locale are UTC and English here: the session's time zone is set to UTC (it is what `TZR` and `TZD`
/// read), so `tzLongName` and `tzShortName` are `UTC`, and the `Locale`-dependent expectations (`%tb`, `%tA`, `%tB`,
/// `%1$tA, %1$tB %1$te, %1$tY`, `h:mm:ss aa`, `%f`, `%,d`) are written out in English. Every answer was checked
/// against H2 2.3.230 (tools/h2-2.3.230.jar) except `FF4`: see the comment there.
#[test]
fn test_to_char_from_date_time() {
    let conn = mem("to_char_date_time");
    let mut st = conn.create_statement();
    ok(&mut st, "SET TIME ZONE 'UTC'");
    ok(&mut st, "CREATE TABLE T (X TIMESTAMP(6))");
    ok(&mut st, "INSERT INTO T VALUES (TIMESTAMP '1979-11-12 08:12:34.560')");
    ok(&mut st, "CREATE TABLE U (X TIMESTAMP(6))");
    ok(&mut st, "INSERT INTO U VALUES (TIMESTAMP '-100-01-15 14:04:02.120')");
    // FF4: the Java expects 08:12:34.5600. `(int) (nanos * Math.pow(10, x - 9))` is 5599 on a JVM whose
    // Math.pow(10, -5) is 9.999999999999999E-6 (the aarch64 one: the oracle image run on an arm64 Mac answers
    // 08:12:34.5599) and 5600 on one where it is 1.0E-5 (x86-64, where H2's CI runs); h2-rs truncates exactly.
    assert_to_char(
        &mut st,
        &[
            (Ok("1979-11-12 08:12:34.56"), "SELECT X FROM T"),
            (Ok("-0100-01-15 14:04:02.12"), "SELECT X FROM U"),
            (Ok("12-NOV-79 08.12.34.560000000 AM"), "SELECT TO_CHAR(X) FROM T"),
            (Ok("1979-11-12"), "SELECT TO_CHAR(X, 'YYYY-MM-DD') FROM T"),
            (Ok("1979/11/12"), "SELECT TO_CHAR(X, 'YYYY/MM/DD') FROM T"),
            (Ok("1979,11,12"), "SELECT TO_CHAR(X, 'YYYY,MM,DD') FROM T"),
            (Ok("1979.11.12"), "SELECT TO_CHAR(X, 'YYYY.MM.DD') FROM T"),
            (Ok("1979:11:12"), "SELECT TO_CHAR(X, 'YYYY:MM:DD') FROM T"),
            (Ok("year 1979!"), "SELECT TO_CHAR(X, '\"year \"YYYY\"!\"') FROM T"),
            (Ok("1979 AD"), "SELECT TO_CHAR(X, 'YYYY AD') FROM T"),
            (Ok("1979 A.D."), "SELECT TO_CHAR(X, 'YYYY A.D.') FROM T"),
            (Ok("0100 B.C."), "SELECT TO_CHAR(X, 'YYYY A.D.') FROM U"),
            (Ok("1979 AD"), "SELECT TO_CHAR(X, 'YYYY BC') FROM T"),
            (Ok("100 BC"), "SELECT TO_CHAR(X, 'YYY BC') FROM U"),
            (Ok("00 BC"), "SELECT TO_CHAR(X, 'YY BC') FROM U"),
            (Ok("0 BC"), "SELECT TO_CHAR(X, 'Y BC') FROM U"),
            (Ok("1979 A.D."), "SELECT TO_CHAR(X, 'YYYY B.C.') FROM T"),
            (Ok("2013"), "SELECT TO_CHAR(DATE '2013-12-30', 'YYYY') FROM DUAL"),
            (Ok("013"), "SELECT TO_CHAR(DATE '2013-12-30', 'YYY') FROM DUAL"),
            (Ok("13"), "SELECT TO_CHAR(DATE '2013-12-30', 'YY') FROM DUAL"),
            (Ok("3"), "SELECT TO_CHAR(DATE '2013-12-30', 'Y') FROM DUAL"),
            (Ok("2014"), "SELECT TO_CHAR(DATE '2013-12-30', 'IYYY') FROM DUAL"),
            (Ok("014"), "SELECT TO_CHAR(DATE '2013-12-30', 'IYY') FROM DUAL"),
            (Ok("14"), "SELECT TO_CHAR(DATE '2013-12-30', 'IY') FROM DUAL"),
            (Ok("4"), "SELECT TO_CHAR(DATE '2013-12-30', 'I') FROM DUAL"),
            (Ok("0002"), "SELECT TO_CHAR(DATE '-0001-01-01', 'IYYY') FROM DUAL"),
            (Ok("0001"), "SELECT TO_CHAR(DATE '-0001-01-04', 'IYYY') FROM DUAL"),
            (Ok("0004"), "SELECT TO_CHAR(DATE '-0004-01-01', 'IYYY') FROM DUAL"),
            (Ok("08:12 AM"), "SELECT TO_CHAR(X, 'HH:MI AM') FROM T"),
            (Ok("08:12 A.M."), "SELECT TO_CHAR(X, 'HH:MI A.M.') FROM T"),
            (Ok("02:04 P.M."), "SELECT TO_CHAR(X, 'HH:MI A.M.') FROM U"),
            (Ok("08:12 AM"), "SELECT TO_CHAR(X, 'HH:MI PM') FROM T"),
            (Ok("02:04 PM"), "SELECT TO_CHAR(X, 'HH:MI PM') FROM U"),
            (Ok("08:12 A.M."), "SELECT TO_CHAR(X, 'HH:MI P.M.') FROM T"),
            (Ok("12 PM"), "SELECT TO_CHAR(TIME '12:00:00', 'HH AM')"),
            (Ok("12 AM"), "SELECT TO_CHAR(TIME '00:00:00', 'HH AM')"),
            (Ok("A.M."), "SELECT TO_CHAR(X, 'P.M.') FROM T"),
            (Ok("a.m."), "SELECT TO_CHAR(X, 'p.M.') FROM T"),
            (Ok("a.m."), "SELECT TO_CHAR(X, 'p.m.') FROM T"),
            (Ok("AM"), "SELECT TO_CHAR(X, 'PM') FROM T"),
            (Ok("Am"), "SELECT TO_CHAR(X, 'Pm') FROM T"),
            (Ok("am"), "SELECT TO_CHAR(X, 'pM') FROM T"),
            (Ok("am"), "SELECT TO_CHAR(X, 'pm') FROM T"),
            (Ok("2"), "SELECT TO_CHAR(X, 'D') FROM T"),
            (Ok("2"), "SELECT TO_CHAR(X, 'd') FROM T"),
            (Ok("MONDAY   "), "SELECT TO_CHAR(X, 'DAY') FROM T"),
            (Ok("Monday   "), "SELECT TO_CHAR(X, 'Day') FROM T"),
            (Ok("monday   "), "SELECT TO_CHAR(X, 'day') FROM T"),
            (Ok("monday   "), "SELECT TO_CHAR(X, 'dAY') FROM T"),
            (Ok("Monday"), "SELECT TO_CHAR(X, 'fmDay') FROM T"),
            (Ok("12"), "SELECT TO_CHAR(X, 'DD') FROM T"),
            (Ok("316"), "SELECT TO_CHAR(X, 'DDD') FROM T"),
            (Ok("316"), "SELECT TO_CHAR(X, 'DdD') FROM T"),
            (Ok("316"), "SELECT TO_CHAR(X, 'dDD') FROM T"),
            (Ok("316"), "SELECT TO_CHAR(X, 'ddd') FROM T"),
            (Ok("Monday, November 12, 1979"), "SELECT TO_CHAR(X, 'DL') FROM T"),
            (Ok("11/12/1979"), "SELECT TO_CHAR(X, 'DS') FROM T"),
            (Ok("11/12/1979"), "SELECT TO_CHAR(X, 'Ds') FROM T"),
            (Ok("11/12/1979"), "SELECT TO_CHAR(X, 'dS') FROM T"),
            (Ok("11/12/1979"), "SELECT TO_CHAR(X, 'ds') FROM T"),
            (Ok("MON"), "SELECT TO_CHAR(X, 'DY') FROM T"),
            (Ok("Mon"), "SELECT TO_CHAR(X, 'Dy') FROM T"),
            (Ok("mon"), "SELECT TO_CHAR(X, 'dy') FROM T"),
            (Ok("mon"), "SELECT TO_CHAR(X, 'dY') FROM T"),
            (Ok("08:12:34.560000000"), "SELECT TO_CHAR(X, 'HH:MI:SS.FF') FROM T"),
            (Ok("08:12:34.5"), "SELECT TO_CHAR(X, 'HH:MI:SS.FF1') FROM T"),
            (Ok("08:12:34.56"), "SELECT TO_CHAR(X, 'HH:MI:SS.FF2') FROM T"),
            (Ok("08:12:34.560"), "SELECT TO_CHAR(X, 'HH:MI:SS.FF3') FROM T"),
            (Ok("08:12:34.5600"), "SELECT TO_CHAR(X, 'HH:MI:SS.FF4') FROM T"),
            (Ok("08:12:34.56000"), "SELECT TO_CHAR(X, 'HH:MI:SS.FF5') FROM T"),
            (Ok("08:12:34.560000"), "SELECT TO_CHAR(X, 'HH:MI:SS.FF6') FROM T"),
            (Ok("08:12:34.5600000"), "SELECT TO_CHAR(X, 'HH:MI:SS.FF7') FROM T"),
            (Ok("08:12:34.56000000"), "SELECT TO_CHAR(X, 'HH:MI:SS.FF8') FROM T"),
            (Ok("08:12:34.560000000"), "SELECT TO_CHAR(X, 'HH:MI:SS.FF9') FROM T"),
            (Ok("012345678"), "SELECT TO_CHAR(TIME '0:00:00.012345678', 'FF') FROM T"),
            (Ok("00"), "SELECT TO_CHAR(TIME '0:00:00.000', 'FF2') FROM T"),
            (Ok("08:12"), "SELECT TO_CHAR(X, 'HH:MI') FROM T"),
            (Ok("08:12"), "SELECT TO_CHAR(X, 'HH12:MI') FROM T"),
            (Ok("08:12"), "SELECT TO_CHAR(X, 'HH24:MI') FROM T"),
            (Ok("46"), "SELECT TO_CHAR(X, 'IW') FROM T"),
            (Ok("46"), "SELECT TO_CHAR(X, 'WW') FROM T"),
            (Ok("2"), "SELECT TO_CHAR(X, 'W') FROM T"),
            (Ok("9"), "SELECT TO_CHAR(X, 'I') FROM T"),
            (Ok("79"), "SELECT TO_CHAR(X, 'IY') FROM T"),
            (Ok("979"), "SELECT TO_CHAR(X, 'IYY') FROM T"),
            (Ok("1979"), "SELECT TO_CHAR(X, 'IYYY') FROM T"),
            (Ok("2444190"), "SELECT TO_CHAR(X, 'J') FROM T"),
            (Ok("12"), "SELECT TO_CHAR(X, 'MI') FROM T"),
            (Ok("11"), "SELECT TO_CHAR(X, 'MM') FROM T"),
            (Ok("11"), "SELECT TO_CHAR(X, 'Mm') FROM T"),
            (Ok("11"), "SELECT TO_CHAR(X, 'mM') FROM T"),
            (Ok("11"), "SELECT TO_CHAR(X, 'mm') FROM T"),
            (Ok("NOV"), "SELECT TO_CHAR(X, 'MON') FROM T"),
            (Ok("Nov"), "SELECT TO_CHAR(X, 'Mon') FROM T"),
            (Ok("nov"), "SELECT TO_CHAR(X, 'mon') FROM T"),
            (Ok("NOVEMBER "), "SELECT TO_CHAR(X, 'MONTH') FROM T"),
            (Ok("November "), "SELECT TO_CHAR(X, 'Month') FROM T"),
            (Ok("november "), "SELECT TO_CHAR(X, 'month') FROM T"),
            (Ok("November"), "SELECT TO_CHAR(X, 'fmMonth') FROM T"),
            (Ok("4"), "SELECT TO_CHAR(X, 'Q') FROM T"),
            (Ok("XI"), "SELECT TO_CHAR(X, 'RM') FROM T"),
            (Ok("xi"), "SELECT TO_CHAR(X, 'rm') FROM T"),
            (Ok("Xi"), "SELECT TO_CHAR(X, 'Rm') FROM T"),
            (Ok("79"), "SELECT TO_CHAR(X, 'RR') FROM T"),
            (Ok("1979"), "SELECT TO_CHAR(X, 'RRRR') FROM T"),
            (Ok("34"), "SELECT TO_CHAR(X, 'SS') FROM T"),
            (Ok("29554"), "SELECT TO_CHAR(X, 'SSSSS') FROM T"),
            (Ok("8:12:34 AM"), "SELECT TO_CHAR(X, 'TS') FROM T"),
            (Ok("UTC"), "SELECT TO_CHAR(X, 'TZR') FROM T"),
            (Ok("UTC"), "SELECT TO_CHAR(X, 'TZD') FROM T"),
            (Ok("GMT+10:30"), "SELECT TO_CHAR(TIMESTAMP WITH TIME ZONE '2010-01-01 0:00:00+10:30', 'TZR')"),
            (Ok("GMT+10:30"), "SELECT TO_CHAR(TIMESTAMP WITH TIME ZONE '2010-01-01 0:00:00+10:30', 'TZD')"),
            (Ok("-10"), "SELECT TO_CHAR(TIMESTAMP WITH TIME ZONE '2010-01-01 0:00:00-10:00', 'TZH')"),
            (Ok("+10"), "SELECT TO_CHAR(TIMESTAMP WITH TIME ZONE '2010-01-01 0:00:00+10:00', 'TZH')"),
            (Ok("+00"), "SELECT TO_CHAR(TIMESTAMP WITH TIME ZONE '2010-01-01 0:00:00+00:00', 'TZH')"),
            (Ok("50"), "SELECT TO_CHAR(TIMESTAMP WITH TIME ZONE '2010-01-01 0:00:00+00:50', 'TZM')"),
            (Ok("00"), "SELECT TO_CHAR(TIMESTAMP WITH TIME ZONE '2010-01-01 0:00:00+00:00', 'TZM')"),
            (Ok("-10:50"), "SELECT TO_CHAR(TIMESTAMP WITH TIME ZONE '2010-01-01 0:00:00-10:50', 'TZH:TZM')"),
            (Ok("+10:50"), "SELECT TO_CHAR(TIMESTAMP WITH TIME ZONE '2010-01-01 0:00:00+10:50', 'TZH:TZM')"),
            (Ok("+00:00"), "SELECT TO_CHAR(TIMESTAMP WITH TIME ZONE '2010-01-01 0:00:00+00:00', 'TZH:TZM')"),
            (Ok("."), "SELECT TO_CHAR(X, 'X') FROM T"),
            (Ok("1,979"), "SELECT TO_CHAR(X, 'Y,YYY') FROM T"),
            (Ok("1979"), "SELECT TO_CHAR(X, 'YYYY') FROM T"),
            (Ok("1979"), "SELECT TO_CHAR(X, 'SYYYY') FROM T"),
            (Ok("-0100"), "SELECT TO_CHAR(X, 'SYYYY') FROM U"),
            (Ok("979"), "SELECT TO_CHAR(X, 'YYY') FROM T"),
            (Ok("79"), "SELECT TO_CHAR(X, 'YY') FROM T"),
            (Ok("9"), "SELECT TO_CHAR(X, 'Y') FROM T"),
            (Ok("7979"), "SELECT TO_CHAR(X, 'yyfxyy') FROM T"),
            (Err(INVALID_TO_CHAR_FORMAT), "SELECT TO_CHAR(X, 'A') FROM T"),
            (Ok("01-1 2000-01 1999-52"), "SELECT TO_CHAR(DATE '2000-01-01', 'MM-W YYYY-WW IYYY-IW')"),
            (Ok("01-1 2000-01 1999-52"), "SELECT TO_CHAR(DATE '2000-01-02', 'MM-W YYYY-WW IYYY-IW')"),
            (Ok("01-1 2000-01 2000-01"), "SELECT TO_CHAR(DATE '2000-01-03', 'MM-W YYYY-WW IYYY-IW')"),
            (Ok("01-1 2000-01 2000-01"), "SELECT TO_CHAR(DATE '2000-01-04', 'MM-W YYYY-WW IYYY-IW')"),
            (Ok("01-1 2000-01 2000-01"), "SELECT TO_CHAR(DATE '2000-01-05', 'MM-W YYYY-WW IYYY-IW')"),
            (Ok("01-1 2000-01 2000-01"), "SELECT TO_CHAR(DATE '2000-01-06', 'MM-W YYYY-WW IYYY-IW')"),
            (Ok("01-1 2000-01 2000-01"), "SELECT TO_CHAR(DATE '2000-01-07', 'MM-W YYYY-WW IYYY-IW')"),
            (Ok("01-2 2000-02 2000-01"), "SELECT TO_CHAR(DATE '2000-01-08', 'MM-W YYYY-WW IYYY-IW')"),
            (Ok("02-1 2000-05 2000-05"), "SELECT TO_CHAR(DATE '2000-02-01', 'MM-W YYYY-WW IYYY-IW')"),
            (Ok("12-5 2000-53 2000-52"), "SELECT TO_CHAR(DATE '2000-12-31', 'MM-W YYYY-WW IYYY-IW')"),
        ],
    );
    // check a bug we had when the month or day of the month is 1 digit
    ok(&mut st, "TRUNCATE TABLE T");
    ok(&mut st, "INSERT INTO T VALUES (TIMESTAMP '1985-01-01 08:12:34.560')");
    assert_to_char(&mut st, &[(Ok("19850101"), "SELECT TO_CHAR(X, 'YYYYMMDD') FROM T")]);
}

/// `TestFunctions.testToCharFromNumber`, assertion by assertion with the statements verbatim, the default locale
/// English with the currency USD (`cc` is `USD`, `cs` is `$`). Upstream guards the currency elements `L`, `U`, `$`
/// and the `String.format` ones with `locale == Locale.ENGLISH`, which `Locale.setDefault(new Locale("en"))` makes
/// false, so the Java never runs them; their expected answers here are the oracle's (H2 2.3.230), which for
/// `'$99g999g999'` is one column wider than the Java's `%5s%s`.
#[test]
fn test_to_char_from_number() {
    let conn = mem("to_char_number");
    let mut st = conn.create_statement();
    assert_to_char(
        &mut st,
        &[
            (Ok(".45"), "SELECT TO_CHAR(0.45) FROM DUAL"),
            (Ok("12923"), "SELECT TO_CHAR(12923) FROM DUAL"),
            (Ok(" 12923.00"), "SELECT TO_CHAR(12923, '99999.99', 'NLS_CURRENCY = BTC') FROM DUAL"),
            (Ok("12923."), "SELECT TO_CHAR(12923, 'FM99999.99', 'NLS_CURRENCY = BTC') FROM DUAL"),
            (Ok("######"), "SELECT TO_CHAR(12345, '9,999') FROM DUAL"),
            (Ok("######"), "SELECT TO_CHAR(1234567, '9,999') FROM DUAL"),
            (Ok(" 12,345"), "SELECT TO_CHAR(12345, '99,999') FROM DUAL"),
            (Ok(" 123,45"), "SELECT TO_CHAR(12345, '999,99') FROM DUAL"),
            (Ok("######"), "SELECT TO_CHAR(12345, '9.999') FROM DUAL"),
            (Ok("#######"), "SELECT TO_CHAR(12345, '99.999') FROM DUAL"),
            (Ok("########"), "SELECT TO_CHAR(12345, '999.999') FROM DUAL"),
            (Ok("#########"), "SELECT TO_CHAR(12345, '9999.999') FROM DUAL"),
            (Ok(" 12345.000"), "SELECT TO_CHAR(12345, '99999.999') FROM DUAL"),
            (Ok("###"), "SELECT TO_CHAR(12345, '$9') FROM DUAL"),
            (Ok("#####"), "SELECT TO_CHAR(12345, '$999') FROM DUAL"),
            (Ok("######"), "SELECT TO_CHAR(12345, '$9999') FROM DUAL"),
            (Ok("    $12345"), "SELECT TO_CHAR(12345, '$99999999') FROM DUAL"),
            (Ok("     $12,345.35"), "SELECT TO_CHAR(12345.345, '$99,999,999.99') FROM DUAL"),
            (Ok("     $12,345"), "SELECT TO_CHAR(12345.345, '$99g999g999') FROM DUAL"),
            (Ok("          $123.45"), "SELECT TO_CHAR(123.45, 'L999.99') FROM DUAL"),
            (Ok("         -$123.45"), "SELECT TO_CHAR(-123.45, 'L999.99') FROM DUAL"),
            (Ok("$123.45"), "SELECT TO_CHAR(123.45, 'FML999.99') FROM DUAL"),
            (Ok("          $123.45"), "SELECT TO_CHAR(123.45, 'U999.99') FROM DUAL"),
            (Ok("          $123.45"), "SELECT TO_CHAR(123.45, 'u999.99') FROM DUAL"),
            (Ok("     12,345.35"), "SELECT TO_CHAR(12345.345, '99,999,999.99') FROM DUAL"),
            (Ok("12,345.35"), "SELECT TO_CHAR(12345.345, 'FM99,999,999.99') FROM DUAL"),
            (Ok(" 00,012,345.35"), "SELECT TO_CHAR(12345.345, '00,000,000.00') FROM DUAL"),
            (Ok("00,012,345.35"), "SELECT TO_CHAR(12345.345, 'FM00,000,000.00') FROM DUAL"),
            (Ok("###"), "SELECT TO_CHAR(12345, '09') FROM DUAL"),
            (Ok("#####"), "SELECT TO_CHAR(12345, '0999') FROM DUAL"),
            (Ok(" 00012345"), "SELECT TO_CHAR(12345, '09999999') FROM DUAL"),
            (Ok(" 0000012345"), "SELECT TO_CHAR(12345, '0009999999') FROM DUAL"),
            (Ok("###"), "SELECT TO_CHAR(12345, '90') FROM DUAL"),
            (Ok("#####"), "SELECT TO_CHAR(12345, '9990') FROM DUAL"),
            (Ok("    12345"), "SELECT TO_CHAR(12345, '99999990') FROM DUAL"),
            (Ok("      12345"), "SELECT TO_CHAR(12345, '9999999000') FROM DUAL"),
            (Ok("      12345"), "SELECT TO_CHAR(12345, '9999999990') FROM DUAL"),
            (Ok("12345"), "SELECT TO_CHAR(12345, 'FM9999999990') FROM DUAL"),
            (Ok("   12345.2300"), "SELECT TO_CHAR(12345.23, '9999999.9000') FROM DUAL"),
            (Ok("   12345"), "SELECT TO_CHAR(12345, '9999999') FROM DUAL"),
            (Ok("  12345"), "SELECT TO_CHAR(12345, '999999') FROM DUAL"),
            (Ok(" 12345"), "SELECT TO_CHAR(12345, '99999') FROM DUAL"),
            (Ok(" 12345"), "SELECT TO_CHAR(12345, '00000') FROM DUAL"),
            (Ok("#####"), "SELECT TO_CHAR(12345, '9999') FROM DUAL"),
            (Ok("#####"), "SELECT TO_CHAR(12345, '0000') FROM DUAL"),
            (Ok("   -12345"), "SELECT TO_CHAR(-12345, '99999999') FROM DUAL"),
            (Ok("  -12345"), "SELECT TO_CHAR(-12345, '9999999') FROM DUAL"),
            (Ok(" -12345"), "SELECT TO_CHAR(-12345, '999999') FROM DUAL"),
            (Ok("-12345"), "SELECT TO_CHAR(-12345, '99999') FROM DUAL"),
            (Ok("#####"), "SELECT TO_CHAR(-12345, '9999') FROM DUAL"),
            (Ok("####"), "SELECT TO_CHAR(-12345, '999') FROM DUAL"),
            (Ok("       0"), "SELECT TO_CHAR(0, '9999999') FROM DUAL"),
            (Ok(" 00.30"), "SELECT TO_CHAR(0.3, '00.99') FROM DUAL"),
            (Ok("00.3"), "SELECT TO_CHAR(0.3, 'FM00.99') FROM DUAL"),
            (Ok(" 00.30"), "SELECT TO_CHAR(0.3, '00.00') FROM DUAL"),
            (Ok("   .30000"), "SELECT TO_CHAR(0.3, '99.00000') FROM DUAL"),
            (Ok(".30000"), "SELECT TO_CHAR(0.3, 'FM99.00000') FROM DUAL"),
            (Ok(" 00.30"), "SELECT TO_CHAR(0.3, 'B00.99') FROM DUAL"),
            (Ok("   .30"), "SELECT TO_CHAR(0.3, 'B99.99') FROM DUAL"),
            (Ok("   .30"), "SELECT TO_CHAR(0.3, '99.99') FROM DUAL"),
            (Ok(".3"), "SELECT TO_CHAR(0.3, 'FMB99.99') FROM DUAL"),
            (Ok(" 00.30"), "SELECT TO_CHAR(0.3, 'B09.99') FROM DUAL"),
            (Ok(" 00.30"), "SELECT TO_CHAR(0.3, 'B00.00') FROM DUAL"),
            (Ok("     USD123.45"), "SELECT TO_CHAR(123.45, 'C999.99') FROM DUAL"),
            (Ok("    -USD123.45"), "SELECT TO_CHAR(-123.45, 'C999.99') FROM DUAL"),
            (Ok("         USD123.45"), "SELECT TO_CHAR(123.45, 'C999,999.99') FROM DUAL"),
            (Ok("         USD123"), "SELECT TO_CHAR(123.45, 'C999g999') FROM DUAL"),
            (Ok("USD123.45"), "SELECT TO_CHAR(123.45, 'FMC999,999.99') FROM DUAL"),
            (Ok("   .33"), "SELECT TO_CHAR(0.326, '99D99') FROM DUAL"),
            (Ok("  1.2E+02"), "SELECT TO_CHAR(123.456, '9.9EEEE') FROM DUAL"),
            (Ok("  1.2E+14"), "SELECT TO_CHAR(123456789012345, '9.9EEEE') FROM DUAL"),
            (Ok("  1E+02"), "SELECT TO_CHAR(123.456, '9EEEE') FROM DUAL"),
            (Ok("  1E+02"), "SELECT TO_CHAR(123.456, '999EEEE') FROM DUAL"),
            (Ok("  1E-03"), "SELECT TO_CHAR(.00123456, '999EEEE') FROM DUAL"),
            (Ok("  1E+00"), "SELECT TO_CHAR(1, '999EEEE') FROM DUAL"),
            (Ok(" -1E+00"), "SELECT TO_CHAR(-1, '999EEEE') FROM DUAL"),
            (Ok("  1.23456000E+02"), "SELECT TO_CHAR(123.456, '00.00000000EEEE') FROM DUAL"),
            (Ok("1.23456000E+02"), "SELECT TO_CHAR(123.456, 'fm00.00000000EEEE') FROM DUAL"),
            (Ok(" 1,234,567"), "SELECT TO_CHAR(1234567, '9G999G999') FROM DUAL"),
            (Ok("-1,234,567"), "SELECT TO_CHAR(-1234567, '9G999G999') FROM DUAL"),
            (Ok("123.45-"), "SELECT TO_CHAR(-123.45, '999.99MI') FROM DUAL"),
            (Ok("123.45-"), "SELECT TO_CHAR(-123.45, '999.99mi') FROM DUAL"),
            (Ok("123.45-"), "SELECT TO_CHAR(-123.45, '999.99mI') FROM DUAL"),
            (Ok("230.00-"), "SELECT TO_CHAR(-230, '999.99MI') FROM DUAL"),
            (Ok("230-"), "SELECT TO_CHAR(-230, '999MI') FROM DUAL"),
            (Ok("123.45 "), "SELECT TO_CHAR(123.45, '999.99MI') FROM DUAL"),
            (Ok("230.00 "), "SELECT TO_CHAR(230, '999.99MI') FROM DUAL"),
            (Ok("230 "), "SELECT TO_CHAR(230, '999MI') FROM DUAL"),
            (Ok("230"), "SELECT TO_CHAR(230, 'FM999MI') FROM DUAL"),
            (Ok("<230>"), "SELECT TO_CHAR(-230, '999PR') FROM DUAL"),
            (Ok("<230>"), "SELECT TO_CHAR(-230, '999pr') FROM DUAL"),
            (Ok("<230>"), "SELECT TO_CHAR(-230, 'fm999pr') FROM DUAL"),
            (Ok(" 230 "), "SELECT TO_CHAR(230, '999PR') FROM DUAL"),
            (Ok("230"), "SELECT TO_CHAR(230, 'FM999PR') FROM DUAL"),
            (Ok("0"), "SELECT TO_CHAR(0, 'fm999pr') FROM DUAL"),
            (Ok("             XI"), "SELECT TO_CHAR(11, 'RN') FROM DUAL"),
            (Ok("XI"), "SELECT TO_CHAR(11, 'FMRN') FROM DUAL"),
            (Ok("xi"), "SELECT TO_CHAR(11, 'FMrN') FROM DUAL"),
            (Ok("             XI"), "SELECT TO_CHAR(11, 'RN') FROM DUAL;"),
            (Ok("             xi"), "SELECT TO_CHAR(11, 'rN') FROM DUAL"),
            (Ok("             xi"), "SELECT TO_CHAR(11, 'rn') FROM DUAL"),
            (Ok(" +42"), "SELECT TO_CHAR(42, 'S999') FROM DUAL"),
            (Ok(" +42"), "SELECT TO_CHAR(42, 's999') FROM DUAL"),
            (Ok(" 42+"), "SELECT TO_CHAR(42, '999S') FROM DUAL"),
            (Ok(" -42"), "SELECT TO_CHAR(-42, 'S999') FROM DUAL"),
            (Ok(" 42-"), "SELECT TO_CHAR(-42, '999S') FROM DUAL"),
            (Ok("42"), "SELECT TO_CHAR(42, 'TM') FROM DUAL"),
            (Ok("-42"), "SELECT TO_CHAR(-42, 'TM') FROM DUAL"),
            (Ok("4212341241234.23412342"), "SELECT TO_CHAR(4212341241234.23412342, 'tm') FROM DUAL"),
            (Ok(".23412342"), "SELECT TO_CHAR(0.23412342, 'tm') FROM DUAL"),
            (Ok(" 12300"), "SELECT TO_CHAR(123, '999V99') FROM DUAL"),
            (Ok("######"), "SELECT TO_CHAR(1234, '999V99') FROM DUAL"),
            (Ok("123400"), "SELECT TO_CHAR(1234, 'FM9999v99') FROM DUAL"),
            (Ok("1234"), "SELECT TO_CHAR(123.4, 'FM9999V9') FROM DUAL"),
            (Ok("123"), "SELECT TO_CHAR(123.4, 'FM9999V') FROM DUAL"),
            (Ok("123400000"), "SELECT TO_CHAR(123.4, 'FM9999V090909') FROM DUAL"),
            (Ok("##"), "SELECT TO_CHAR(123, 'X') FROM DUAL"),
            (Ok(" 7B"), "SELECT TO_CHAR(123, 'XX') FROM DUAL"),
            (Ok(" 7b"), "SELECT TO_CHAR(123, 'Xx') FROM DUAL"),
            (Ok(" 7b"), "SELECT TO_CHAR(123, 'xX') FROM DUAL"),
            (Ok("   7B"), "SELECT TO_CHAR(123, 'XXXX') FROM DUAL"),
            (Ok(" 007B"), "SELECT TO_CHAR(123, '000X') FROM DUAL"),
            (Ok(" 007B"), "SELECT TO_CHAR(123, '0XXX') FROM DUAL"),
            (Ok("####"), "SELECT TO_CHAR(123456789, 'FMXXX') FROM DUAL"),
            (Ok("7B"), "SELECT TO_CHAR(123, 'FMXX') FROM DUAL"),
            (Ok("C6"), "SELECT TO_CHAR(197.6, 'FMXX') FROM DUAL"),
            (Ok("  7"), "SELECT TO_CHAR(7, 'XX') FROM DUAL"),
            (Ok("123"), "SELECT TO_CHAR(123, 'TM') FROM DUAL"),
            (Ok("123"), "SELECT TO_CHAR(123, 'tm') FROM DUAL"),
            (Ok("123"), "SELECT TO_CHAR(123, 'tM9') FROM DUAL"),
            (Ok("1.23E+02"), "SELECT TO_CHAR(123, 'TME') FROM DUAL"),
            (Ok("1.23456789012345E+14"), "SELECT TO_CHAR(123456789012345, 'TME') FROM DUAL"),
            (Ok("4.5E-01"), "SELECT TO_CHAR(0.45, 'TME') FROM DUAL"),
            (Ok("4.5E-01"), "SELECT TO_CHAR(0.45, 'tMe') FROM DUAL"),
            (Err(INVALID_TO_CHAR_FORMAT), "SELECT TO_CHAR(123.45, '999.99q') FROM DUAL"),
            (Err(INVALID_TO_CHAR_FORMAT), "SELECT TO_CHAR(123.45, 'fm999.99q') FROM DUAL"),
            (Err(INVALID_TO_CHAR_FORMAT), "SELECT TO_CHAR(123.45, 'q999.99') FROM DUAL"),
            (Ok("0.123"), "select to_char(0.123, 'FM0.099') from dual;"),
            (Ok("1.123"), "select to_char(1.1234, 'FM0.099') from dual;"),
            (Ok("1.1234"), "select to_char(1.1234, 'FM0.0999') from dual;"),
            (Ok("1.023"), "select to_char(1.023, 'FM0.099') from dual;"),
            (Ok("0.012"), "select to_char(0.012, 'FM0.099') from dual;"),
            (Ok("0.123"), "select to_char(0.123, 'FM0.099') from dual;"),
            (Ok("0.001"), "select to_char(0.001, 'FM0.099') from dual;"),
            (Ok("0.001"), "select to_char(0.0012, 'FM0.099') from dual;"),
            (Ok("0.002"), "select to_char(0.0019, 'FM0.099') from dual;"),
            (Ok("0.0"), "select to_char(0, 'FM0D099') from dual;"),
            (Ok("0.00"), "select to_char(0., 'FM0D009') from dual;"),
            (Ok("0.000000000"), "select to_char(0.000000000, 'FM0D999999999') from dual;"),
            (Ok("0."), "select to_char(0, 'FM0D9') from dual;"),
            (Ok("0.0"), "select to_char(0.0, 'FM0D099') from dual;"),
            (Ok("0.00"), "select to_char(0.00, 'FM0D009') from dual;"),
            (Ok("0.00"), "select to_char(0, 'FM0D009') from dual;"),
            (Ok("0.0"), "select to_char(0, 'FM0D09') from dual;"),
            (Ok("0.0"), "select to_char(0, 'FM0D0') from dual;"),
            (Ok("10,000,000."), "SELECT TO_CHAR(CAST(10000000 AS DOUBLE PRECISION), 'FM999,999,999.99') FROM DUAL"),
            (Ok("abc"), "SELECT TO_CHAR('abc') FROM DUAL"),
        ],
    );
}

/// h2-rs's own: datetime kinds other than the TIMESTAMP of the upstream method (DATE, TIME, TIME WITH TIME ZONE,
/// TIMESTAMP WITH TIME ZONE, the default format, the empty format, the modifiers, years beyond four digits), each
/// answer taken from H2 2.3.230 (tools/h2-2.3.230.jar, session time zone UTC, English).
#[test]
fn to_char_datetime_kinds() {
    let conn = mem("to_char_datetime_kinds");
    let mut st = conn.create_statement();
    ok(&mut st, "SET TIME ZONE 'UTC'");
    assert_to_char(
        &mut st,
        &[
            (
                Ok("04-MAR-21 03.06.07.123456789 PM"),
                "SELECT TO_CHAR(TIMESTAMP '2021-03-04 15:06:07.123456789') FROM DUAL",
            ),
            (Ok("04-MAR-21 12.00.00.000000000 AM"), "SELECT TO_CHAR(DATE '2021-03-04') FROM DUAL"),
            (Ok("01-JAN-70 03.06.07.500000000 PM"), "SELECT TO_CHAR(TIME '15:06:07.5') FROM DUAL"),
            (
                Ok("1970-01-01 15:06:07.500 UTC UTC"),
                "SELECT TO_CHAR(TIME '15:06:07.5', 'YYYY-MM-DD HH24:MI:SS.FF3 TZR TZD') FROM DUAL",
            ),
            (
                Ok("15:06 +02:30 GMT+02:30 GMT+02:30"),
                "SELECT TO_CHAR(TIME WITH TIME ZONE '15:06:07+02:30', 'HH24:MI TZH:TZM TZR TZD') FROM DUAL",
            ),
            (
                Ok("-03:30 GMT-03:30 GMT-03:30"),
                "SELECT TO_CHAR(TIMESTAMP WITH TIME ZONE '2021-03-04 15:06:07-03:30', 'TZH:TZM TZR TZD') FROM DUAL",
            ),
            (
                Ok("UTC UTC"),
                "SELECT TO_CHAR(TIMESTAMP WITH TIME ZONE '2021-03-04 15:06:07+00:00', 'TZR TZD') FROM DUAL",
            ),
            (
                Ok("Thursday, March 4, 2021 03/04/2021 12:00:00 AM"),
                "SELECT TO_CHAR(DATE '2021-03-04', 'dl ds ts') FROM DUAL",
            ),
            (Ok("0000 BC 0000"), "SELECT TO_CHAR(DATE '0000-03-04', 'YYYY BC SYYYY') FROM DUAL"),
            (
                Ok("Thursday March     THURSDAY  MARCH     THURSDAY"),
                "SELECT TO_CHAR(DATE '2021-03-04', 'fmDay fmMonth DAY MONTH FMDAY') FROM DUAL",
            ),
            (Ok("abc21unterminated"), "SELECT TO_CHAR(DATE '2021-03-04', '\"abc\"YY\"unterminated') FROM DUAL"),
            (Ok("XII Xii xii 4 2459580 0"), "SELECT TO_CHAR(DATE '2021-12-31', 'RM Rm rm Q J SSSSS') FROM DUAL"),
            (
                Ok("12 00 12 AM A.M."),
                "SELECT TO_CHAR(TIMESTAMP '2021-03-04 00:06:07', 'HH12 HH24 HH AM A.M.') FROM DUAL",
            ),
            (Ok("12345 12,345 345 12345"), "SELECT TO_CHAR(DATE '12345-03-04', 'YYYY Y,YYY YYY IYYY') FROM DUAL"),
            (Ok("000000000"), "SELECT TO_CHAR(DATE '2021-03-04', 'FF') FROM DUAL"),
            (Ok("63-04-5-THU"), "SELECT TO_CHAR(DATE '2021-03-04', 'DDD-DD-D-DY') FROM DUAL"),
            (Ok("AD ad Ad A.d."), "SELECT TO_CHAR(DATE '2021-03-04', 'AD ad Ad A.d.') FROM DUAL"),
            (Ok("2021-03-04"), "SELECT TO_CHAR(DATE '2021-03-04', 'YYYY-MM-DD') FROM DUAL"),
            (Ok(""), "SELECT TO_CHAR(DATE '2021-03-04', '') FROM DUAL"),
            (
                Ok("1 12 123 1234 12345 123456 1234567 12345678 123456789"),
                "SELECT TO_CHAR(TIMESTAMP '2021-03-04 15:06:07.123456789', 'FF1 FF2 FF3 FF4 FF5 FF6 FF7 FF8 FF9') FROM DUAL",
            ),
            (
                Ok("9 99 999 9999 99999 999999 9999999 99999999 999999999"),
                "SELECT TO_CHAR(TIMESTAMP '2021-03-04 15:06:07.999999999', 'FF1 FF2 FF3 FF4 FF5 FF6 FF7 FF8 FF9') FROM DUAL",
            ),
        ],
    );
    // a region time zone: TZR is its id, TZD its JVM short name
    ok(&mut st, "SET TIME ZONE 'Europe/Paris'");
    assert_to_char(
        &mut st,
        &[
            (Ok("Europe/Paris"), "SELECT TO_CHAR(DATE '2021-03-04', 'TZR') FROM DUAL"),
            (Ok("CET"), "SELECT TO_CHAR(DATE '2021-03-04', 'TZD') FROM DUAL"),
        ],
    );
}

/// TZD of TO_CHAR and `z` / `zzzz` of FORMATDATETIME name a region session time zone the way the JVM does (English):
/// `(zone, timestamp, "TZD|z|zzzz|TZD of the date")`, every answer taken from H2 2.3.230 (tools/h2-2.3.230.jar on
/// Java 21, en/US) for standard and daylight saving time, a gap, an overlap and instants outside the tzdata's rules. Not covered: instants of Africa/Casablanca after the last
/// tabulated transition (the JVM keeps +01 as daylight saving time, the TZif footer as standard time), and the
/// alias ids of tzdata-legacy (`US/Pacific`), which not every system carries.
const ZONE_NAME_CASES: &[(&str, &str, &str)] = &[
    ("Europe/Berlin", "2021-01-15 12:00:00", "CET|CET|Central European Standard Time|CET"),
    ("Europe/Berlin", "2021-07-15 12:00:00", "CEST|CEST|Central European Summer Time|CEST"),
    ("Europe/Berlin", "2021-03-28 02:30:00", "CEST|CEST|Central European Summer Time|CET"),
    ("Europe/Berlin", "2021-10-31 02:30:00", "CEST|CEST|Central European Summer Time|CEST"),
    ("Europe/Berlin", "2021-03-14 02:30:00", "CET|CET|Central European Standard Time|CET"),
    ("Europe/Berlin", "2021-11-07 01:30:00", "CET|CET|Central European Standard Time|CET"),
    ("Europe/Berlin", "1950-06-01 00:00:00", "CET|CET|Central European Standard Time|CET"),
    ("Europe/Berlin", "2060-12-31 23:59:59", "CET|CET|Central European Standard Time|CET"),
    ("America/New_York", "2021-01-15 12:00:00", "EST|EST|Eastern Standard Time|EST"),
    ("America/New_York", "2021-07-15 12:00:00", "EDT|EDT|Eastern Daylight Time|EDT"),
    ("America/New_York", "2021-03-28 02:30:00", "EDT|EDT|Eastern Daylight Time|EDT"),
    ("America/New_York", "2021-10-31 02:30:00", "EDT|EDT|Eastern Daylight Time|EDT"),
    ("America/New_York", "2021-03-14 02:30:00", "EDT|EDT|Eastern Daylight Time|EST"),
    ("America/New_York", "2021-11-07 01:30:00", "EDT|EDT|Eastern Daylight Time|EDT"),
    ("America/New_York", "1950-06-01 00:00:00", "EDT|EDT|Eastern Daylight Time|EDT"),
    ("America/New_York", "2060-12-31 23:59:59", "EST|EST|Eastern Standard Time|EST"),
    ("Europe/London", "2021-01-15 12:00:00", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("Europe/London", "2021-07-15 12:00:00", "BST|BST|British Summer Time|BST"),
    ("Europe/London", "2021-03-28 02:30:00", "BST|BST|British Summer Time|GMT"),
    ("Europe/London", "2021-10-31 02:30:00", "GMT|GMT|Greenwich Mean Time|BST"),
    ("Europe/London", "2021-03-14 02:30:00", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("Europe/London", "2021-11-07 01:30:00", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("Europe/London", "1950-06-01 00:00:00", "BST|BST|British Summer Time|BST"),
    ("Europe/London", "2060-12-31 23:59:59", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("Europe/Dublin", "2021-01-15 12:00:00", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("Europe/Dublin", "2021-07-15 12:00:00", "IST|IST|Irish Standard Time|IST"),
    ("Europe/Dublin", "2021-03-28 02:30:00", "IST|IST|Irish Standard Time|GMT"),
    ("Europe/Dublin", "2021-10-31 02:30:00", "GMT|GMT|Greenwich Mean Time|IST"),
    ("Europe/Dublin", "2021-03-14 02:30:00", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("Europe/Dublin", "2021-11-07 01:30:00", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("Europe/Dublin", "1950-06-01 00:00:00", "IST|IST|Irish Standard Time|IST"),
    ("Europe/Dublin", "2060-12-31 23:59:59", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("Europe/Istanbul", "2021-01-15 12:00:00", "TRT|TRT|Turkey Time|TRT"),
    ("Europe/Istanbul", "2021-07-15 12:00:00", "TRT|TRT|Turkey Time|TRT"),
    ("Europe/Istanbul", "2021-03-28 02:30:00", "TRT|TRT|Turkey Time|TRT"),
    ("Europe/Istanbul", "2021-10-31 02:30:00", "TRT|TRT|Turkey Time|TRT"),
    ("Europe/Istanbul", "2021-03-14 02:30:00", "TRT|TRT|Turkey Time|TRT"),
    ("Europe/Istanbul", "2021-11-07 01:30:00", "TRT|TRT|Turkey Time|TRT"),
    ("Europe/Istanbul", "1950-06-01 00:00:00", "TRST|TRST|Turkey Summer Time|TRST"),
    ("Europe/Istanbul", "2060-12-31 23:59:59", "TRT|TRT|Turkey Time|TRT"),
    ("Europe/Moscow", "2021-01-15 12:00:00", "MSK|MSK|Moscow Standard Time|MSK"),
    ("Europe/Moscow", "2021-07-15 12:00:00", "MSK|MSK|Moscow Standard Time|MSK"),
    ("Europe/Moscow", "2021-03-28 02:30:00", "MSK|MSK|Moscow Standard Time|MSK"),
    ("Europe/Moscow", "2021-10-31 02:30:00", "MSK|MSK|Moscow Standard Time|MSK"),
    ("Europe/Moscow", "2021-03-14 02:30:00", "MSK|MSK|Moscow Standard Time|MSK"),
    ("Europe/Moscow", "2021-11-07 01:30:00", "MSK|MSK|Moscow Standard Time|MSK"),
    ("Europe/Moscow", "1950-06-01 00:00:00", "MSK|MSK|Moscow Standard Time|MSK"),
    ("Europe/Moscow", "2060-12-31 23:59:59", "MSK|MSK|Moscow Standard Time|MSK"),
    ("Asia/Kolkata", "2021-01-15 12:00:00", "IST|IST|India Standard Time|IST"),
    ("Asia/Kolkata", "2021-07-15 12:00:00", "IST|IST|India Standard Time|IST"),
    ("Asia/Kolkata", "2021-03-28 02:30:00", "IST|IST|India Standard Time|IST"),
    ("Asia/Kolkata", "2021-10-31 02:30:00", "IST|IST|India Standard Time|IST"),
    ("Asia/Kolkata", "2021-03-14 02:30:00", "IST|IST|India Standard Time|IST"),
    ("Asia/Kolkata", "2021-11-07 01:30:00", "IST|IST|India Standard Time|IST"),
    ("Asia/Kolkata", "1950-06-01 00:00:00", "IST|IST|India Standard Time|IST"),
    ("Asia/Kolkata", "2060-12-31 23:59:59", "IST|IST|India Standard Time|IST"),
    ("Asia/Dubai", "2021-01-15 12:00:00", "GST|GST|Gulf Standard Time|GST"),
    ("Asia/Dubai", "2021-07-15 12:00:00", "GST|GST|Gulf Standard Time|GST"),
    ("Asia/Dubai", "2021-03-28 02:30:00", "GST|GST|Gulf Standard Time|GST"),
    ("Asia/Dubai", "2021-10-31 02:30:00", "GST|GST|Gulf Standard Time|GST"),
    ("Asia/Dubai", "2021-03-14 02:30:00", "GST|GST|Gulf Standard Time|GST"),
    ("Asia/Dubai", "2021-11-07 01:30:00", "GST|GST|Gulf Standard Time|GST"),
    ("Asia/Dubai", "1950-06-01 00:00:00", "GST|GST|Gulf Standard Time|GST"),
    ("Asia/Dubai", "2060-12-31 23:59:59", "GST|GST|Gulf Standard Time|GST"),
    ("Asia/Tokyo", "2021-01-15 12:00:00", "JST|JST|Japan Standard Time|JST"),
    ("Asia/Tokyo", "2021-07-15 12:00:00", "JST|JST|Japan Standard Time|JST"),
    ("Asia/Tokyo", "2021-03-28 02:30:00", "JST|JST|Japan Standard Time|JST"),
    ("Asia/Tokyo", "2021-10-31 02:30:00", "JST|JST|Japan Standard Time|JST"),
    ("Asia/Tokyo", "2021-03-14 02:30:00", "JST|JST|Japan Standard Time|JST"),
    ("Asia/Tokyo", "2021-11-07 01:30:00", "JST|JST|Japan Standard Time|JST"),
    ("Asia/Tokyo", "1950-06-01 00:00:00", "JDT|JDT|Japan Daylight Time|JDT"),
    ("Asia/Tokyo", "2060-12-31 23:59:59", "JST|JST|Japan Standard Time|JST"),
    ("Australia/Sydney", "2021-01-15 12:00:00", "AEDT|AEDT|Australian Eastern Daylight Time|AEDT"),
    ("Australia/Sydney", "2021-07-15 12:00:00", "AEST|AEST|Australian Eastern Standard Time|AEST"),
    ("Australia/Sydney", "2021-03-28 02:30:00", "AEDT|AEDT|Australian Eastern Daylight Time|AEDT"),
    ("Australia/Sydney", "2021-10-31 02:30:00", "AEDT|AEDT|Australian Eastern Daylight Time|AEDT"),
    ("Australia/Sydney", "2021-03-14 02:30:00", "AEDT|AEDT|Australian Eastern Daylight Time|AEDT"),
    ("Australia/Sydney", "2021-11-07 01:30:00", "AEDT|AEDT|Australian Eastern Daylight Time|AEDT"),
    ("Australia/Sydney", "1950-06-01 00:00:00", "AEST|AEST|Australian Eastern Standard Time|AEST"),
    ("Australia/Sydney", "2060-12-31 23:59:59", "AEDT|AEDT|Australian Eastern Daylight Time|AEDT"),
    ("America/Sao_Paulo", "2021-01-15 12:00:00", "BRT|BRT|Brasilia Standard Time|BRT"),
    ("America/Sao_Paulo", "2021-07-15 12:00:00", "BRT|BRT|Brasilia Standard Time|BRT"),
    ("America/Sao_Paulo", "2021-03-28 02:30:00", "BRT|BRT|Brasilia Standard Time|BRT"),
    ("America/Sao_Paulo", "2021-10-31 02:30:00", "BRT|BRT|Brasilia Standard Time|BRT"),
    ("America/Sao_Paulo", "2021-03-14 02:30:00", "BRT|BRT|Brasilia Standard Time|BRT"),
    ("America/Sao_Paulo", "2021-11-07 01:30:00", "BRT|BRT|Brasilia Standard Time|BRT"),
    ("America/Sao_Paulo", "1950-06-01 00:00:00", "BRT|BRT|Brasilia Standard Time|BRT"),
    ("America/Sao_Paulo", "2060-12-31 23:59:59", "BRT|BRT|Brasilia Standard Time|BRT"),
    ("Africa/Casablanca", "2021-01-15 12:00:00", "WEST|WEST|Western European Summer Time|WEST"),
    ("Africa/Casablanca", "2021-07-15 12:00:00", "WEST|WEST|Western European Summer Time|WEST"),
    ("Africa/Casablanca", "2021-03-28 02:30:00", "WEST|WEST|Western European Summer Time|WEST"),
    ("Africa/Casablanca", "2021-10-31 02:30:00", "WEST|WEST|Western European Summer Time|WEST"),
    ("Africa/Casablanca", "2021-03-14 02:30:00", "WEST|WEST|Western European Summer Time|WEST"),
    ("Africa/Casablanca", "2021-11-07 01:30:00", "WEST|WEST|Western European Summer Time|WEST"),
    ("Africa/Casablanca", "1950-06-01 00:00:00", "WET|WET|Western European Time|WET"),
    ("Pacific/Apia", "2021-01-15 12:00:00", "WSDT|WSDT|Apia Daylight Time|WSDT"),
    ("Pacific/Apia", "2021-07-15 12:00:00", "WSST|WSST|Apia Standard Time|WSST"),
    ("Pacific/Apia", "2021-03-28 02:30:00", "WSDT|WSDT|Apia Daylight Time|WSDT"),
    ("Pacific/Apia", "2021-10-31 02:30:00", "WSST|WSST|Apia Standard Time|WSST"),
    ("Pacific/Apia", "2021-03-14 02:30:00", "WSDT|WSDT|Apia Daylight Time|WSDT"),
    ("Pacific/Apia", "2021-11-07 01:30:00", "WSST|WSST|Apia Standard Time|WSST"),
    ("Pacific/Apia", "1950-06-01 00:00:00", "WSST|WSST|Apia Standard Time|WSST"),
    ("Pacific/Apia", "2060-12-31 23:59:59", "WSST|WSST|Apia Standard Time|WSST"),
    ("America/Chicago", "2021-01-15 12:00:00", "CST|CST|Central Standard Time|CST"),
    ("America/Chicago", "2021-07-15 12:00:00", "CDT|CDT|Central Daylight Time|CDT"),
    ("America/Chicago", "2021-03-28 02:30:00", "CDT|CDT|Central Daylight Time|CDT"),
    ("America/Chicago", "2021-10-31 02:30:00", "CDT|CDT|Central Daylight Time|CDT"),
    ("America/Chicago", "2021-03-14 02:30:00", "CDT|CDT|Central Daylight Time|CST"),
    ("America/Chicago", "2021-11-07 01:30:00", "CDT|CDT|Central Daylight Time|CDT"),
    ("America/Chicago", "1950-06-01 00:00:00", "CDT|CDT|Central Daylight Time|CDT"),
    ("America/Chicago", "2060-12-31 23:59:59", "CST|CST|Central Standard Time|CST"),
    ("Asia/Kathmandu", "2021-01-15 12:00:00", "NPT|NPT|Nepal Time|NPT"),
    ("Asia/Kathmandu", "2021-07-15 12:00:00", "NPT|NPT|Nepal Time|NPT"),
    ("Asia/Kathmandu", "2021-03-28 02:30:00", "NPT|NPT|Nepal Time|NPT"),
    ("Asia/Kathmandu", "2021-10-31 02:30:00", "NPT|NPT|Nepal Time|NPT"),
    ("Asia/Kathmandu", "2021-03-14 02:30:00", "NPT|NPT|Nepal Time|NPT"),
    ("Asia/Kathmandu", "2021-11-07 01:30:00", "NPT|NPT|Nepal Time|NPT"),
    ("Asia/Kathmandu", "1950-06-01 00:00:00", "NPT|NPT|Nepal Time|NPT"),
    ("Asia/Kathmandu", "2060-12-31 23:59:59", "NPT|NPT|Nepal Time|NPT"),
    ("America/St_Johns", "2021-01-15 12:00:00", "NST|NST|Newfoundland Standard Time|NST"),
    ("America/St_Johns", "2021-07-15 12:00:00", "NDT|NDT|Newfoundland Daylight Time|NDT"),
    ("America/St_Johns", "2021-03-28 02:30:00", "NDT|NDT|Newfoundland Daylight Time|NDT"),
    ("America/St_Johns", "2021-10-31 02:30:00", "NDT|NDT|Newfoundland Daylight Time|NDT"),
    ("America/St_Johns", "2021-03-14 02:30:00", "NDT|NDT|Newfoundland Daylight Time|NST"),
    ("America/St_Johns", "2021-11-07 01:30:00", "NDT|NDT|Newfoundland Daylight Time|NDT"),
    ("America/St_Johns", "1950-06-01 00:00:00", "NDT|NDT|Newfoundland Daylight Time|NDT"),
    ("America/St_Johns", "2060-12-31 23:59:59", "NST|NST|Newfoundland Standard Time|NST"),
    ("Pacific/Auckland", "2021-01-15 12:00:00", "NZDT|NZDT|New Zealand Daylight Time|NZDT"),
    ("Pacific/Auckland", "2021-07-15 12:00:00", "NZST|NZST|New Zealand Standard Time|NZST"),
    ("Pacific/Auckland", "2021-03-28 02:30:00", "NZDT|NZDT|New Zealand Daylight Time|NZDT"),
    ("Pacific/Auckland", "2021-10-31 02:30:00", "NZDT|NZDT|New Zealand Daylight Time|NZDT"),
    ("Pacific/Auckland", "2021-03-14 02:30:00", "NZDT|NZDT|New Zealand Daylight Time|NZDT"),
    ("Pacific/Auckland", "2021-11-07 01:30:00", "NZDT|NZDT|New Zealand Daylight Time|NZDT"),
    ("Pacific/Auckland", "1950-06-01 00:00:00", "NZST|NZST|New Zealand Standard Time|NZST"),
    ("Pacific/Auckland", "2060-12-31 23:59:59", "NZDT|NZDT|New Zealand Daylight Time|NZDT"),
    ("Etc/GMT+5", "2021-01-15 12:00:00", "GMT-05:00|GMT-05:00|GMT-05:00|GMT-05:00"),
    ("Etc/GMT+5", "2021-07-15 12:00:00", "GMT-05:00|GMT-05:00|GMT-05:00|GMT-05:00"),
    ("Etc/GMT+5", "2021-03-28 02:30:00", "GMT-05:00|GMT-05:00|GMT-05:00|GMT-05:00"),
    ("Etc/GMT+5", "2021-10-31 02:30:00", "GMT-05:00|GMT-05:00|GMT-05:00|GMT-05:00"),
    ("Etc/GMT+5", "2021-03-14 02:30:00", "GMT-05:00|GMT-05:00|GMT-05:00|GMT-05:00"),
    ("Etc/GMT+5", "2021-11-07 01:30:00", "GMT-05:00|GMT-05:00|GMT-05:00|GMT-05:00"),
    ("Etc/GMT+5", "1950-06-01 00:00:00", "GMT-05:00|GMT-05:00|GMT-05:00|GMT-05:00"),
    ("Etc/GMT+5", "2060-12-31 23:59:59", "GMT-05:00|GMT-05:00|GMT-05:00|GMT-05:00"),
    ("Africa/Lagos", "2021-01-15 12:00:00", "WAT|WAT|West Africa Standard Time|WAT"),
    ("Africa/Lagos", "2021-07-15 12:00:00", "WAT|WAT|West Africa Standard Time|WAT"),
    ("Africa/Lagos", "2021-03-28 02:30:00", "WAT|WAT|West Africa Standard Time|WAT"),
    ("Africa/Lagos", "2021-10-31 02:30:00", "WAT|WAT|West Africa Standard Time|WAT"),
    ("Africa/Lagos", "2021-03-14 02:30:00", "WAT|WAT|West Africa Standard Time|WAT"),
    ("Africa/Lagos", "2021-11-07 01:30:00", "WAT|WAT|West Africa Standard Time|WAT"),
    ("Africa/Lagos", "1950-06-01 00:00:00", "WAT|WAT|West Africa Standard Time|WAT"),
    ("Africa/Lagos", "2060-12-31 23:59:59", "WAT|WAT|West Africa Standard Time|WAT"),
    ("Antarctica/Troll", "2021-01-15 12:00:00", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("Antarctica/Troll", "2021-07-15 12:00:00", "CEST|CEST|Central European Summer Time|CEST"),
    ("Antarctica/Troll", "2021-03-28 02:30:00", "CEST|CEST|Central European Summer Time|GMT"),
    ("Antarctica/Troll", "2021-10-31 02:30:00", "CEST|CEST|Central European Summer Time|CEST"),
    ("Antarctica/Troll", "2021-03-14 02:30:00", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("Antarctica/Troll", "2021-11-07 01:30:00", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("Antarctica/Troll", "1950-06-01 00:00:00", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("Antarctica/Troll", "2060-12-31 23:59:59", "GMT|GMT|Greenwich Mean Time|GMT"),
    ("America/Argentina/Buenos_Aires", "2021-01-15 12:00:00", "ART|ART|Argentina Standard Time|ART"),
    ("America/Argentina/Buenos_Aires", "2021-07-15 12:00:00", "ART|ART|Argentina Standard Time|ART"),
    ("America/Argentina/Buenos_Aires", "2021-03-28 02:30:00", "ART|ART|Argentina Standard Time|ART"),
    ("America/Argentina/Buenos_Aires", "2021-10-31 02:30:00", "ART|ART|Argentina Standard Time|ART"),
    ("America/Argentina/Buenos_Aires", "2021-03-14 02:30:00", "ART|ART|Argentina Standard Time|ART"),
    ("America/Argentina/Buenos_Aires", "2021-11-07 01:30:00", "ART|ART|Argentina Standard Time|ART"),
    ("America/Argentina/Buenos_Aires", "1950-06-01 00:00:00", "ARST|ARST|Argentina Summer Time|ARST"),
    ("America/Argentina/Buenos_Aires", "2060-12-31 23:59:59", "ART|ART|Argentina Standard Time|ART"),
];

#[test]
fn region_zone_names_of_tzd_and_formatdatetime() {
    let conn = mem("region_zone_names");
    let mut st = conn.create_statement();
    let mut bad = Vec::new();
    for (zone, ts, want) in ZONE_NAME_CASES {
        ok(&mut st, &format!("SET TIME ZONE '{zone}'"));
        let sql = format!(
            "SELECT TO_CHAR(TIMESTAMP '{ts}', 'TZD'), FORMATDATETIME(TIMESTAMP '{ts}', 'z|zzzz'), \
             TO_CHAR(DATE '{}', 'TZD') FROM DUAL",
            &ts[..10]
        );
        let rs = st.execute_query(&sql).unwrap_or_else(|e| panic!("{zone} {ts}: {}", e.message()));
        let got = format!(
            "{}|{}|{}",
            rs.get_string(0, 0).unwrap(),
            rs.get_string(0, 1).unwrap(),
            rs.get_string(0, 2).unwrap()
        );
        if &got != want {
            bad.push(format!("{zone} {ts}: got {got}, oracle {want}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The daylight saving flag behind those names, whatever form of tzdata the host carries: Debian's (the CI image's)
/// is built from tzdata's main form, where Europe/Dublin, Africa/Windhoek, Africa/Casablanca, Africa/El_Aaiun and
/// Europe/Prague have negative saves; the JDK states them as positive. `tests/fixtures/tzdata-main/` holds those
/// zones' TZif files from Debian's tzdata 2026b, and `java21.txt` the offset and `isDaylightSavings` of Java 21 at
/// every transition, a second before it and between transitions, and monthly for 70 years after the last one (where
/// the JDK keeps the last transition's flag: Windhoek's CAT stays daylight saving time after 2017, Casablanca's +01
/// after 2087).
#[test]
fn daylight_saving_of_negative_save_zones_is_the_jdks() {
    use h2database::util::zone_rules::ZoneRules;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tzdata-main");
    let golden = std::fs::read_to_string(dir.join("java21.txt")).unwrap();
    let mut bad = Vec::new();
    let mut checked = 0;
    for line in golden.lines().filter(|l| !l.starts_with('#')) {
        let mut parts = line.split(' ');
        let zone = parts.next().unwrap();
        let rules = ZoneRules::parse(zone, &std::fs::read(dir.join(zone)).unwrap()).unwrap();
        for case in parts {
            let v: Vec<i64> = case.split(':').map(|x| x.parse().unwrap()).collect();
            let got = (rules.offset_utc(v[0]) as i64, rules.is_daylight_savings(v[0]) as i64);
            checked += 1;
            if got != (v[1], v[2]) {
                bad.push(format!("{zone} {}: got {got:?}, Java {:?}", v[0], (v[1], v[2])));
            }
        }
    }
    assert!(checked > 4_000, "{checked}");
    assert!(bad.is_empty(), "{} of {checked}:\n{}", bad.len(), bad.join("\n"));
}

// ---- an earlier change: Java parameter and return types of the class-name registry. Inputs and expected values are
// those of TestFunctions.testUUID, testDynamicArgumentAndReturn, testVarArgs, testPrecision, testFunctionTable and
// testFunctionTableVarArgs (test:db/TestFunctions.java), which pass on H2 2.3.230.

const TF: &str = "org.h2.test.db.TestFunctions";

#[test]
fn test_uuid() {
    let mut conn = mem("tf_uuid");
    let mut stat = conn.create_statement();
    ok(&mut stat, &format!("create alias xorUUID for '{TF}.xorUUID'"));
    let l = labels(&mut stat, "call xorUUID(random_uuid(), random_uuid())");
    assert_eq!(l.len(), 1);
    assert!(l[0].ends_with(":UUID"), "{l:?}");
    assert_eq!(
        rows(
            &mut stat,
            "call xorUUID(UUID '00000000-0000-0000-0000-00000000000f', UUID '00000000-0000-0000-0000-0000000000f0')"
        ),
        ["00000000-0000-0000-0000-0000000000ff"]
    );
    ok(&mut stat, "drop alias xorUUID");
}

#[test]
fn test_dynamic_argument_and_return() {
    let mut conn = mem("tf_dynamic");
    let mut stat = conn.create_statement();
    ok(&mut stat, &format!("create alias dynamic deterministic for '{TF}.dynamic'"));
    assert_eq!(rows(&mut stat, "call dynamic(ARRAY['a', '1'])[1]"), ["a1"]);
    ok(&mut stat, "drop alias dynamic");
}

#[test]
fn test_var_args() {
    let mut conn = mem("tf_varargs");
    let mut stat = conn.create_statement();
    ok(&mut stat, &format!("CREATE ALIAS mean FOR '{TF}.mean'"));
    assert_eq!(
        rows(&mut stat, "select mean(), mean(10), mean(10, 20), mean(10, 20, 30)"),
        ["1.0 | 10.0 | 15.0 | 20.0"]
    );
    ok(&mut stat, &format!("CREATE ALIAS mean2 FOR '{TF}.mean2'"));
    assert_eq!(rows(&mut stat, "select mean2(), mean2(10), mean2(10, 20)"), ["NaN | 10.0 | 15.0"]);
    ok(&mut stat, &format!("CREATE ALIAS printMean FOR '{TF}.printMean'"));
    assert_eq!(
        rows(
            &mut stat,
            "select printMean('A'), printMean('A', 10), printMean('BB', 10, 20), printMean ('CCC', 10, 20, 30)"
        ),
        ["A: 0 | A: 10 | BB: 15 | CCC: 20"]
    );
    // getProcedureColumns(null, null, "MEAN2", null): RESULT, then P1 of the Connection-less parameter list
    let rs = conn
        .get_meta_data()
        .result_set_call("getProcedureColumns", &[Arg::Null, Arg::Null, Arg::Str("MEAN2".into()), Arg::Null])
        .unwrap()
        .unwrap();
    let col = |name: &str| rs.columns().iter().position(|(n, _)| n == name).unwrap();
    let get = |r: usize, name: &str| rs.get_string(r, col(name)).unwrap_or_else(|| "null".into());
    // ResultSet.getInt of a NULL is 0
    let geti = |r: usize, name: &str| rs.get_string(r, col(name)).unwrap_or_else(|| "0".into());
    assert_eq!(rs.row_count(), 2);
    assert_eq!(get(0, "COLUMN_NAME"), "RESULT");
    assert_eq!(get(1, "PROCEDURE_CAT"), "TF_VARARGS");
    assert_eq!(get(1, "PROCEDURE_SCHEM"), "PUBLIC");
    assert_eq!(get(1, "PROCEDURE_NAME"), "MEAN2");
    assert_eq!(get(1, "COLUMN_NAME"), "P1");
    assert_eq!(get(1, "COLUMN_TYPE"), "1"); // procedureColumnIn
    assert_eq!(get(1, "TYPE_NAME"), "DOUBLE PRECISION ARRAY");
    assert_eq!(get(1, "PRECISION"), "65536");
    assert_eq!(get(1, "LENGTH"), "65536");
    assert_eq!(geti(1, "SCALE"), "0");
    assert_eq!(get(1, "NULLABLE"), "2"); // columnNullableUnknown
    assert_eq!(get(1, "REMARKS"), "null");
    assert_eq!(get(1, "COLUMN_DEF"), "null");
    assert_eq!(geti(1, "SQL_DATA_TYPE"), "0");
    assert_eq!(geti(1, "SQL_DATETIME_SUB"), "0");
    assert_eq!(geti(1, "CHAR_OCTET_LENGTH"), "0");
    assert_eq!(get(1, "ORDINAL_POSITION"), "1");
    assert_eq!(get(1, "IS_NULLABLE"), "");
    assert_eq!(get(1, "SPECIFIC_NAME"), "MEAN2_1");
}

#[test]
fn test_precision() {
    let mut conn = mem("tf_precision");
    let mut stat = conn.create_statement();
    ok(&mut stat, &format!("create alias no_op for '{TF}.noOp'"));
    assert_eq!(rows(&mut stat, "select 1 from dual where no_op(1.6)=1.6"), ["1"]);
    ok(&mut stat, &format!("create aggregate agg_sum for '{TF}'"));
    let rs = stat.execute_query("select agg_sum(1), sum(1.6) from dual").unwrap();
    assert_eq!(rs.type_info(1).scale, 1);
    assert_eq!(rs.type_info(0).scale, 100_000 / 2); // ValueNumeric.MAXIMUM_SCALE / 2
    stat.execute_query("select * from information_schema.routines").unwrap();
}

#[test]
fn test_function_table() {
    let mut conn = mem("tf_table");
    let mut stat = conn.create_statement();
    ok(&mut stat, &format!("create alias simple_function_table for '{TF}.simpleFunctionTable'"));
    ok(&mut stat, "select * from simple_function_table() where a>0 and b in ('x', 'y')");
    assert_eq!(rows(&mut stat, "select * from simple_function_table()"), ["42 | X"]);
    ok(&mut stat, &format!("create alias function_table_with_parameter for '{TF}.functionTableWithParameter'"));
    let mut prep = conn.prepare_statement("call function_table_with_parameter(?)").unwrap();
    prep.set_int(1, 10).unwrap();
    let rs = prep.execute_query().unwrap();
    assert_eq!(rs.row_count(), 1);
    assert_eq!(rs.get_string(0, 0).as_deref(), Some("10"));
    assert_eq!(rs.get_string(0, 1).as_deref(), Some("X"));
}

#[test]
fn test_function_table_var_args() {
    let mut conn = mem("tf_table_va");
    let mut stat = conn.create_statement();
    ok(&mut stat, &format!("create alias varargs_function_table for '{TF}.varArgsFunctionTable'"));
    assert_eq!(rows(&mut stat, "select * from varargs_function_table(1,2,3,5,8,13)"), ["1", "2", "3", "5", "8", "13"]);
}

// ---------------------------------------------------------------------------------------------------------------
// testFunctions (TestFunctions.java:832-1017), the part before its `CREATE ALIAS sql AS '<Java source>'` (line 1019)

/// `assertCallResult(expected, stat, sql)`.
fn assert_call_result(stat: &mut JdbcStatement, expected: Option<&str>, sql: &str) {
    let rs = stat.execute_query(&format!("CALL {sql}")).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    assert_eq!(rs.get_string(0, 0).as_deref(), expected, "{sql}");
}

/// The result of `meta.getProcedureColumns(null, null, name, null)`: one map of column name to `getString` per row.
fn procedure_columns(c: &JdbcConnection, name: &str) -> Vec<std::collections::HashMap<String, Option<String>>> {
    let rs = c
        .get_meta_data()
        .result_set_call("getProcedureColumns", &[Arg::Null, Arg::Null, Arg::Str(name.to_string()), Arg::Null])
        .unwrap()
        .unwrap();
    (0..rs.row_count())
        .map(|r| rs.columns().iter().enumerate().map(|(i, (n, _))| (n.clone(), rs.get_string(r, i))).collect())
        .collect()
}

#[test]
fn test_functions() {
    // getConnection("functions"): the catalog (PROCEDURE_CAT) is FUNCTIONS
    let mut conn = mem("functions");
    let mut stat = conn.create_statement();
    assert_call_result(&mut stat, None, "abs(null)");
    assert_call_result(&mut stat, Some("1"), "abs(1)");
    assert_call_result(&mut stat, Some("1"), "abs(1)");

    ok(&mut stat, "CREATE TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR)");
    ok(&mut stat, &format!("CREATE ALIAS ADD_ROW FOR '{TF}.addRow'"));
    assert_eq!(rows(&mut stat, "CALL ADD_ROW(1, 'Hello')"), ["1"]);
    assert_eq!(rows(&mut stat, "SELECT * FROM TEST"), ["1 | Hello"]);

    let cols = procedure_columns(&conn, "ADD_ROW");
    assert_eq!(cols.len(), 3);
    assert_eq!(cols[0]["COLUMN_NAME"].as_deref(), Some("RESULT"));
    let p1 = &cols[1];
    let get = |k: &str| p1[k].as_deref();
    // `rs.getInt(column)`: NULL reads as 0
    let get_int = |k: &str| p1[k].as_deref().map_or(0, |v| v.parse::<i32>().unwrap());
    assert_eq!(get("PROCEDURE_CAT"), Some("FUNCTIONS"));
    assert_eq!(get("PROCEDURE_SCHEM"), Some("PUBLIC"));
    assert_eq!(get("PROCEDURE_NAME"), Some("ADD_ROW"));
    assert_eq!(get("COLUMN_NAME"), Some("P1"));
    assert_eq!(get_int("COLUMN_TYPE"), 1); // DatabaseMetaData.procedureColumnIn
    assert_eq!(get("TYPE_NAME"), Some("INTEGER"));
    assert_eq!(get_int("PRECISION"), 32);
    assert_eq!(get_int("LENGTH"), 32);
    assert_eq!(get_int("SCALE"), 0);
    assert_eq!(get_int("NULLABLE"), 0); // DatabaseMetaData.columnNoNulls
    assert_eq!(get("REMARKS"), None);
    assert_eq!(get("COLUMN_DEF"), None);
    assert_eq!(get_int("SQL_DATA_TYPE"), 0);
    assert_eq!(get_int("SQL_DATETIME_SUB"), 0);
    assert_eq!(get_int("CHAR_OCTET_LENGTH"), 0);
    assert_eq!(get_int("ORDINAL_POSITION"), 1);
    assert_eq!(get("IS_NULLABLE"), Some(""));
    assert_eq!(get("SPECIFIC_NAME"), Some("ADD_ROW_1"));
    assert_eq!(cols[2]["COLUMN_NAME"].as_deref(), Some("P2"));
    assert_eq!(cols[2]["TYPE_NAME"].as_deref(), Some("CHARACTER VARYING"));

    stat.execute_query("CALL ADD_ROW(2, 'World')").unwrap();

    ok(&mut stat, &format!("CREATE ALIAS SELECT_F FOR '{TF}.select'"));
    let rs = stat.execute_query("SELECT * FROM SELECT_F('SELECT * FROM TEST ORDER BY ID')").unwrap();
    assert_eq!(rs.columns().len(), 2);
    assert_eq!(rows(&mut stat, "SELECT * FROM SELECT_F('SELECT * FROM TEST ORDER BY ID')"), ["1 | Hello", "2 | World"]);

    let rs =
        stat.execute_query("SELECT NAME FROM SELECT_F('SELECT * FROM TEST ORDER BY NAME') ORDER BY NAME DESC").unwrap();
    assert_eq!(rs.columns().len(), 1);
    assert_eq!(
        rows(&mut stat, "SELECT NAME FROM SELECT_F('SELECT * FROM TEST ORDER BY NAME') ORDER BY NAME DESC"),
        ["World", "Hello"]
    );

    let e = stat.execute_query("SELECT * FROM SELECT_F('ERROR')").err().expect("an error");
    assert_eq!(e.error_code, h2database::message::SYNTAX_ERROR_2, "{}", e.message());

    ok(&mut stat, &format!("CREATE ALIAS SIMPLE FOR '{TF}.simpleResultSet'"));
    let rs = stat.execute_query("SELECT * FROM SIMPLE(2, 1, 1, 1, 1, 1, 1, 1)").unwrap();
    assert_eq!(rs.columns().len(), 2);
    assert_eq!(rows(&mut stat, "SELECT * FROM SIMPLE(2, 1, 1, 1, 1, 1, 1, 1)"), ["0 | Hello", "1 | World"]);
    let rs = stat.execute_query("SELECT * FROM SIMPLE(1, 1, 1, 1, 1, 1, 1, 1)").unwrap();
    assert_eq!(rs.columns().len(), 2);
    assert_eq!(rows(&mut stat, "SELECT * FROM SIMPLE(1, 1, 1, 1, 1, 1, 1, 1)"), ["0 | Hello"]);

    // GET_ARRAY: the `java.sql.Array` calls of lines 934-989 (getArray(1, -1), getResultSet(map), free(), ...) are
    // methods of the JDBC client's JdbcArray, which h2-rs's Rust JDBC layer has no counterpart of; the harness
    // runs them with H2's own client. What the engine answers is the array itself.
    ok(&mut stat, &format!("CREATE ALIAS GET_ARRAY FOR '{TF}.getArray'"));
    let rs = stat.execute_query("CALL GET_ARRAY()").unwrap();
    assert_eq!(rs.columns().len(), 1);
    assert_eq!(rs.row_count(), 1);
    assert_eq!(rs.get_string(0, 0).as_deref(), Some("[0, Hello]")); // ValueArray.getString
    assert_eq!(rs.type_info(0).sql(), "CHARACTER VARYING ARRAY");

    ok(&mut stat, &format!("CREATE ALIAS ROOT FOR '{TF}.root'"));
    assert_eq!(rows(&mut stat, "CALL ROOT(9)"), ["3"]);

    ok(&mut stat, &format!("CREATE ALIAS MAX_ID FOR '{TF}.selectMaxId'"));
    assert_eq!(rows(&mut stat, "SELECT * FROM MAX_ID()"), ["2"]);

    // `ROOT(-9)` must not be called (TestBase.logError)
    let before = junit_classes::logged_errors();
    assert_eq!(rows(&mut stat, "CALL CASE WHEN -9 < 0 THEN 0 ELSE ROOT(-9) END"), ["0"]);
    assert_eq!(junit_classes::logged_errors(), before, "function called but should not");

    ok(&mut stat, &format!("CREATE ALIAS blob FOR '{TF}.blob'"));
    assert_eq!(rows(&mut stat, "SELECT blob(CAST('0102' AS BLOB)) FROM DUAL").len(), 1);
    ok(&mut stat, &format!("CREATE ALIAS clob FOR '{TF}.clob'"));
    assert_eq!(rows(&mut stat, "SELECT clob(CAST('Hello' AS CLOB)) FROM DUAL"), ["Hello"]);

    // TestFunctions.java:1019 on: `CREATE ALIAS sql AS 'ResultSet sql(Connection conn, String sql) ...'` is Java
    // source, which a Rust engine cannot compile (skip.txt); the rest of the method is not ported
    drop(stat);
    conn.close().unwrap();
}
