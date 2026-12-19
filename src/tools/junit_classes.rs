//! The classes of H2's JUnit tree (`org.h2.test.db.*`) that the tests name by class name inside the database
//! (`CREATE AGGREGATE ... FOR 'org.h2.test.db.TestFunctions$MedianString'`, `CREATE TRIGGER ... CALL
//! "org.h2.test.db.TestMergeUsing"`), ported to Rust. [`register`] adds them to the class-name registry
//! (`schema::function_alias`), as H2's JUnit class path holds them; the `h2-tcp-server` binary calls it so the
//! harness (`tests/h2_junit.rs`) reaches them over TCP, and `tests/test_functions.rs` calls it for the embedded API.
//! Static state of these classes lives in the server process, as it does in H2's own server JVM.

use std::sync::Once;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

use crate::schema::function_alias::{JavaMethod, JavaTable, JavaThrowable, JavaType, register_class};
use crate::schema::trigger_object::{
    JavaException, Trigger, TriggerConnection, TriggerError, register_trigger_class, trigger_type,
};
use crate::schema::user_aggregate::{Aggregate, register_aggregate_class};
use crate::value::Value;
use crate::value::ops;
use crate::value::type_info::{TypeInfo, vt};

/// `org.h2.test.db.TestFunctions$MedianString`.
pub const MEDIAN_STRING: &str = "org.h2.test.db.TestFunctions$MedianString";
/// `org.h2.test.db.TestFunctions$MedianStringType`.
pub const MEDIAN_STRING_TYPE: &str = "org.h2.test.db.TestFunctions$MedianStringType";
/// `org.h2.test.db.TestFunctions`: its public static methods that run without a client-side state, a `Connection`
/// parameter, a `ResultSet`, array or `Value` class (the registry's `JavaType`s).
pub const TEST_FUNCTIONS: &str = "org.h2.test.db.TestFunctions";
/// `org.h2.test.db.TestSpatial`: the public static methods the test's Java aliases name (JTS `Geometry` is the
/// registry's [`JavaType::Geometry`], a GEOMETRY value).
pub const TEST_SPATIAL: &str = "org.h2.test.db.TestSpatial";
/// `org.h2.test.db.TestSpatial$TableEnvelope` (an `Aggregate`: the envelope of the geometries as a polygon).
pub const TABLE_ENVELOPE: &str = "org.h2.test.db.TestSpatial$TableEnvelope";
/// `org.h2.test.db.TestMergeUsing`.
pub const TEST_MERGE_USING: &str = "org.h2.test.db.TestMergeUsing";

/// Registers the ported classes (once per process).
pub fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        register_aggregate_class(MEDIAN_STRING, || Box::<MedianString>::default());
        register_aggregate_class(MEDIAN_STRING_TYPE, || Box::<MedianStringType>::default());
        register_aggregate_class(TEST_FUNCTIONS, || Box::<AggSum>::default());
        register_class(TEST_FUNCTIONS, test_functions_methods());
        register_class(TEST_SPATIAL, test_spatial_methods());
        register_aggregate_class(TABLE_ENVELOPE, || Box::<TableEnvelope>::default());
        register_trigger_class(TEST_MERGE_USING, || Box::<TestMergeUsing>::default());
    });
}

/// `value.toString()` of the object `valueToDefaultObject` makes, with its class's simple name (the types the
/// tests use).
pub fn java_object(v: &Value) -> (&'static str, String) {
    match v {
        Value::Integer(i) => ("Integer", i.to_string()),
        Value::Bigint(i) => ("Long", i.to_string()),
        Value::Boolean(b) => ("Boolean", b.to_string()),
        Value::Double(d) if d.fract() == 0.0 && d.abs() < 1e7 => ("Double", format!("{d:.1}")),
        Value::Double(d) => ("Double", d.to_string()),
        Value::Varchar(s) => ("String", s.clone()),
        Value::Date(_) => ("LocalDate", ops::string_of(v).unwrap()),
        Value::Numeric { .. } => ("BigDecimal", ops::string_of(v).unwrap()),
        other => panic!("no Java object for {other:?} in this test"),
    }
}

/// `value.toString()` on a null `value`.
fn npe_to_string() -> TriggerError {
    JavaException::new(
        "java.lang.NullPointerException",
        "Cannot invoke \"Object.toString()\" because \"<parameter1>\" is null",
    )
    .into()
}

/// `list.get(i)` out of bounds.
fn index_out_of_bounds(i: usize, len: usize) -> TriggerError {
    JavaException::new("java.lang.IndexOutOfBoundsException", format!("Index {i} out of bounds for length {len}"))
        .into()
}

/// `TestSpatial.TableEnvelope`: `Envelope.expandToInclude` over the geometries `add` sees (null values and
/// empty geometries are skipped, as `value instanceof Geometry` and an empty envelope), `getResult` is
/// `GeometryFactory.toGeometry(envelope)`.
#[derive(Default)]
pub struct TableEnvelope(Option<[f64; 4]>);

impl Aggregate for TableEnvelope {
    fn init(&mut self, _conn: &mut dyn TriggerConnection) -> Result<(), TriggerError> {
        self.0 = None;
        Ok(())
    }

    fn get_internal_type(&mut self, input_types: &[i32]) -> Result<i32, TriggerError> {
        for &t in input_types {
            if t != vt::GEOMETRY {
                // `throw new SQLException(...)`: no SQL state or code, which the registry cannot yet carry
                return Err(
                    JavaException::new("java.sql.SQLException", "TableEnvelope accept only Geometry argument").into()
                );
            }
        }
        Ok(vt::GEOMETRY)
    }

    fn add(&mut self, value: Value) -> Result<(), TriggerError> {
        if let Value::Geometry(b) = &value {
            let e = crate::util::geometry::envelope(b)
                .map_err(|_| JavaException::new("java.lang.IllegalStateException", "bad geometry"))?;
            self.0 = crate::util::geometry::union(self.0, e);
        }
        Ok(())
    }

    fn get_result(&mut self) -> Result<Value, TriggerError> {
        match self.0 {
            Some(e) => Ok(Value::Geometry(crate::util::geometry::envelope2wkb(e))),
            None => Err(JavaException::null_pointer().into()),
        }
    }
}

/// The methods of [`TEST_SPATIAL`] the tests call from SQL.
fn test_spatial_methods() -> Vec<JavaMethod> {
    use JavaType::*;
    let method = |name: &'static str, params: &[JavaType], ret: JavaType, throws: &'static str| JavaMethod {
        class: TEST_SPATIAL.to_string(),
        name,
        params: params.to_vec(),
        ret,
        throws,
        call: |_| Ok(Value::Null),
        table: None,
        conn: false,
        var_args: false,
        session: None,
        sql: None,
        sql_table: None,
    };
    vec![
        // `getRandomGeometryTable(seed, rowCount, minX, maxX, minY, maxY, maxLength)`: a table THE_GEOM of
        // `getRandomGeometry` line strings drawn from `new Random(seed)`
        JavaMethod {
            table: Some(|a| {
                let seed = get_long(&a[0]);
                let row_count = get_long(&a[1]);
                let d = |i: usize| get_double(&a[i]);
                let (min_x, max_x, min_y, max_y, max_length) = (d(2), d(3), d(4), d(5), d(6));
                let mut random = crate::expression::builtin::JavaRandom::new(seed);
                let mut rows = Vec::new();
                for _ in 0..row_count.max(0) {
                    let start_x = random.next_double() * (max_x - min_x) + min_x;
                    let start_y = random.next_double() * (max_y - min_y) + min_y;
                    let angle = random.next_double() * std::f64::consts::PI * 2.0;
                    let length = random.next_double() * max_length;
                    let end_x = start_x + angle.cos() * length;
                    let end_y = start_y + angle.sin() * length;
                    let mut b = vec![0u8];
                    b.extend_from_slice(&2i32.to_be_bytes());
                    b.extend_from_slice(&2i32.to_be_bytes());
                    for v in [start_x, start_y, end_x, end_y] {
                        b.extend_from_slice(&v.to_be_bytes());
                    }
                    rows.push(vec![Value::Geometry(b)]);
                }
                Ok(JavaTable { columns: vec![("the_geom".into(), TypeInfo::of(vt::GEOMETRY))], rows })
            }),
            ..method("getRandomGeometryTable", &[Long, Long, Double, Double, Double, Double, Double], ResultSet, "")
        },
        // `geomFromText(text, srid)`: JTS's WKTReader (no `SRID=` prefix) and `setSRID`
        JavaMethod {
            call: |a| {
                let Some(text) = a[0].get_string() else {
                    return Err(JavaThrowable::new("java.lang.NullPointerException"));
                };
                if text.trim_start().get(..5).is_some_and(|p| p.eq_ignore_ascii_case("SRID=")) {
                    return Err(JavaThrowable::new(format!(
                        "org.locationtech.jts.io.ParseException: Unknown geometry type: SRID"
                    )));
                }
                let srid = get_int(&a[1]);
                let ewkt = if srid == 0 { text.clone() } else { format!("SRID={srid};{text}") };
                crate::util::geometry::ewkt2ewkb(&ewkt)
                    .map(Value::Geometry)
                    .map_err(|_| JavaThrowable::new(format!("org.locationtech.jts.io.ParseException: {text}")))
            },
            ..method("geomFromText", &[String, Int], Geometry, "java.sql.SQLException")
        },
        // `getObjectString(geometry)`: `Geometry.toString()` is the WKT, without the SRID
        JavaMethod {
            call: |a| match &a[0] {
                Value::Geometry(b) => {
                    let d = crate::util::geometry::ewkb_dimension_system(b).unwrap_or(0);
                    let ewkt = crate::util::geometry::ewkb2ewkt(b, d).unwrap_or_default();
                    Ok(Value::Varchar(match ewkt.strip_prefix("SRID=") {
                        Some(r) => r.split_once(';').map_or(r, |x| x.1).to_string(),
                        None => ewkt,
                    }))
                }
                _ => Err(JavaThrowable::new("java.lang.NullPointerException")),
            },
            ..method("getObjectString", &[Geometry], String, "")
        },
        // `pointTable(x, y)`: THE_GEOM with the point
        JavaMethod {
            table: Some(|a| {
                let mut b = vec![0u8];
                b.extend_from_slice(&1i32.to_be_bytes());
                b.extend_from_slice(&get_double(&a[0]).to_be_bytes());
                b.extend_from_slice(&get_double(&a[1]).to_be_bytes());
                Ok(JavaTable {
                    columns: vec![("THE_GEOM".into(), TypeInfo::of(vt::GEOMETRY))],
                    rows: vec![vec![Value::Geometry(b)]],
                })
            }),
            ..method("pointTable", &[Double, Double], ResultSet, "")
        },
    ]
}

/// `TestFunctions.MedianString` (an `AggregateFunction` of JDBC type VARCHAR, ported as an `Aggregate`).
#[derive(Default)]
pub struct MedianString(Vec<String>);

impl Aggregate for MedianString {
    fn get_internal_type(&mut self, _input_types: &[i32]) -> Result<i32, TriggerError> {
        Ok(vt::VARCHAR)
    }

    fn add(&mut self, value: Value) -> Result<(), TriggerError> {
        if value.is_null() {
            return Err(npe_to_string());
        }
        self.0.push(java_object(&value).1);
        Ok(())
    }

    fn get_result(&mut self) -> Result<Value, TriggerError> {
        self.0.sort();
        let i = self.0.len() / 2;
        self.0.get(i).map(|s| Value::Varchar(s.clone())).ok_or_else(|| index_out_of_bounds(i, self.0.len()))
    }
}

/// `TestFunctions.MedianStringType` (an `Aggregate`; no sorting).
#[derive(Default)]
pub struct MedianStringType(Vec<String>);

impl Aggregate for MedianStringType {
    fn get_internal_type(&mut self, _input_types: &[i32]) -> Result<i32, TriggerError> {
        Ok(vt::VARCHAR)
    }

    fn add(&mut self, value: Value) -> Result<(), TriggerError> {
        if value.is_null() {
            return Err(npe_to_string());
        }
        self.0.push(java_object(&value).1);
        Ok(())
    }

    fn get_result(&mut self) -> Result<Value, TriggerError> {
        let i = self.0.len() / 2;
        self.0.get(i).map(|s| Value::Varchar(s.clone())).ok_or_else(|| index_out_of_bounds(i, self.0.len()))
    }
}

/// `TestMergeUsing.triggerTestingUpdateCount` (`private static int`): shared by every trigger instance.
static TRIGGER_TESTING_UPDATE_COUNT: AtomicI32 = AtomicI32::new(0);

fn assertion_error(message: String) -> TriggerError {
    JavaException::new("java.lang.AssertionError", message).into()
}

/// `org.h2.test.db.TestMergeUsing` as a trigger on `PARENT`: `init` checks that the trigger's name says when and
/// on what it fires; `fire` appends `-inserted<n>` / `-updated<n>` to the NAME of rows its `INS_BEFORE` /
/// `UPD_BEFORE` triggers see, `n` counting every such call (a `DEL_BEFORE` trigger counts and changes only its
/// copy of the old row).
#[derive(Default)]
pub struct TestMergeUsing {
    trigger_name: String,
}

impl Trigger for TestMergeUsing {
    fn init(
        &mut self,
        _conn: &mut dyn TriggerConnection,
        _schema: &str,
        trigger: &str,
        table: &str,
        before: bool,
        type_mask: i32,
    ) -> Result<(), TriggerError> {
        self.trigger_name = trigger.to_string();
        if table != "PARENT" {
            return Err(assertion_error("supposed to be PARENT".into()));
        }
        if (trigger.ends_with("AFTER") && before) || (trigger.ends_with("BEFORE") && !before) {
            return Err(assertion_error(format!("triggerName: {trigger} before:{before}")));
        }
        if (trigger.starts_with("UPD") && type_mask != trigger_type::UPDATE)
            || (trigger.starts_with("INS") && type_mask != trigger_type::INSERT)
            || (trigger.starts_with("DEL") && type_mask != trigger_type::DELETE)
        {
            return Err(assertion_error(format!("triggerName: {trigger} type:{type_mask}")));
        }
        Ok(())
    }

    fn fire(
        &mut self,
        _conn: &mut dyn TriggerConnection,
        old: Option<&[Value]>,
        new: Option<&mut [Value]>,
    ) -> Result<(), TriggerError> {
        // `oldRow[1] + "-deleted" + ...` or `newRow[1] + "-inserted" + ...`: string concatenation, null as "null"
        let concat = |v: &Value, suffix: &str| -> Result<String, TriggerError> {
            let s = if v.is_null() { "null".to_string() } else { ops::string_of(v)? };
            let n = TRIGGER_TESTING_UPDATE_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(format!("{s}{suffix}{n}"))
        };
        let name = self.trigger_name.as_str();
        if name.starts_with("INS_BEFORE") {
            let Some(new) = new else { return Err(JavaException::null_pointer().into()) };
            new[1] = Value::Varchar(concat(&new[1], "-inserted")?);
        } else if name.starts_with("UPD_BEFORE") {
            let Some(new) = new else { return Err(JavaException::null_pointer().into()) };
            new[1] = Value::Varchar(concat(&new[1], "-updated")?);
        } else if name.starts_with("DEL_BEFORE") {
            let Some(old) = old else { return Err(JavaException::null_pointer().into()) };
            concat(&old[1], "-deleted")?;
        }
        Ok(())
    }
}

/// What `TestBase.logError` was called with so far (the JUnit run fails at its end when it was).
static LOGGED_ERRORS: AtomicUsize = AtomicUsize::new(0);

/// The number of `TestBase.logError` calls so far.
pub fn logged_errors() -> usize {
    LOGGED_ERRORS.load(Ordering::SeqCst)
}

/// The `int` of a converted INTEGER argument (0 for none).
fn get_int(v: &Value) -> i32 {
    match v {
        Value::Integer(i) => *i,
        _ => 0,
    }
}

/// The `long` of a converted BIGINT argument (0 for none).
fn get_long(v: &Value) -> i64 {
    match v {
        Value::Bigint(i) => *i,
        _ => 0,
    }
}

/// The `double` of a converted DOUBLE argument (0 for none).
fn get_double(v: &Value) -> f64 {
    match v {
        Value::Double(d) => *d,
        _ => 0.0,
    }
}

/// The `ResultSet` of a statement run on `conn`: its columns and rows.
fn query_table(conn: &mut dyn TriggerConnection, sql: &str) -> Result<JavaTable, TriggerError> {
    let (columns, rows) = conn.query_with_columns(sql, &[])?;
    Ok(JavaTable { columns, rows })
}

fn dbl(v: &Value) -> f64 {
    match v {
        Value::Double(d) => *d,
        _ => 0.0,
    }
}

/// The doubles of a `double...` argument.
fn doubles(v: &Value) -> Vec<f64> {
    match v {
        Value::Array(items) => items.iter().map(dbl).collect(),
        _ => Vec::new(),
    }
}

/// `sum / values.length` of the `double` sum of a `double...` argument (NaN for none).
fn mean_of(v: &Value) -> f64 {
    let values = doubles(v);
    let mut sum = 0.0;
    for x in &values {
        sum += x;
    }
    sum / values.len() as f64
}

/// The public static methods of `TestFunctions` the registry can run, in the order `Class.getMethods()` lists
/// them (the source's order is not what the JVM answers; the harness only needs the names).
fn test_functions_methods() -> Vec<JavaMethod> {
    use JavaType::*;
    let class = TEST_FUNCTIONS;
    let m = |name: &'static str, params: &[JavaType], ret: JavaType, call: crate::schema::function_alias::JavaCall| {
        JavaMethod {
            class: class.to_string(),
            name,
            params: params.to_vec(),
            ret,
            throws: "",
            call,
            table: None,
            conn: false,
            var_args: false,
            session: None,
            sql: None,
            sql_table: None,
        }
    };
    let table = |name: &'static str,
                 params: &[JavaType],
                 throws: &'static str,
                 table: crate::schema::function_alias::JavaTableCall| JavaMethod {
        table: Some(table),
        throws,
        ..m(name, params, ResultSet, |_| Ok(Value::Null))
    };
    // a method that takes a `Connection` and runs statements on it
    let sql = |name: &'static str, params: &[JavaType], ret: JavaType, sql: crate::schema::function_alias::SqlCall| {
        JavaMethod {
            conn: true,
            throws: "java.sql.SQLException",
            sql: Some(sql),
            ..m(name, params, ret, |_| Ok(Value::Null))
        }
    };
    let sql_table =
        |name: &'static str, params: &[JavaType], sql_table: crate::schema::function_alias::SqlTableCall| JavaMethod {
            conn: true,
            throws: "java.sql.SQLException",
            sql_table: Some(sql_table),
            ..m(name, params, ResultSet, |_| Ok(Value::Null))
        };
    vec![
        // `addRow(conn, id, name)`: INSERT INTO TEST VALUES(id, 'name'), then SELECT COUNT(*) FROM TEST
        sql("addRow", &[Int, String], Int, |conn, a| {
            let (id, name) = (get_int(&a[0]), a[1].get_string().unwrap_or_else(|| "null".into()));
            conn.update(&format!("INSERT INTO TEST VALUES({id}, '{name}')"), &[])?;
            let rows = conn.query("SELECT COUNT(*) FROM TEST", &[])?;
            Ok(rows[0][0].clone())
        }),
        // `select(conn, sql)`: the result of any statement (a scrollable read-only one)
        sql_table("select", &[String], |conn, a| {
            let Some(sql) = a[0].get_string() else { return Err(JavaException::null_pointer().into()) };
            query_table(conn, &sql)
        }),
        sql_table("selectMaxId", &[], |conn, _| query_table(conn, "SELECT MAX(ID) FROM TEST")),
        sql_table("resultSetWithNull", &[], |conn, _| query_table(conn, "select null from system_range(1,1)")),
        // `simpleResultSet(Integer rowCount, int ip, boolean bp, float fp, double dp, long lp, byte by, short sp)`
        JavaMethod {
            ..table("simpleResultSet", &[Integer, Int, Boolean, Float, Double, Long, Byte, Short], "", |a| {
                let params_are = |one: bool| {
                    let f = |b: bool| if one { b } else { !b };
                    f(matches!(a[1], Value::Integer(1)))
                        && f(matches!(a[2], Value::Boolean(true)))
                        && f(matches!(a[3], Value::Real(x) if x == 1.0))
                        && f(matches!(a[4], Value::Double(x) if x == 1.0))
                        && f(matches!(a[5], Value::Bigint(1)))
                        && f(matches!(a[6], Value::Tinyint(1)))
                        && f(matches!(a[7], Value::Smallint(1)))
                };
                let mut rows = Vec::new();
                match &a[0] {
                    Value::Null => {
                        if !params_are(false) {
                            return Err(JavaThrowable::new("params not 0/false"));
                        }
                    }
                    count => {
                        let count = get_int(count);
                        if !params_are(true) {
                            return Err(JavaThrowable::new("params not 1/true"));
                        }
                        if count >= 1 {
                            rows.push(vec![Value::Integer(0), Value::Varchar("Hello".into())]);
                        }
                        if count >= 2 {
                            rows.push(vec![Value::Integer(1), Value::Varchar("World".into())]);
                        }
                    }
                }
                Ok(JavaTable {
                    columns: vec![
                        ("ID".into(), TypeInfo::get(vt::INTEGER, 10, 0, None)),
                        ("NAME".into(), TypeInfo::get(vt::VARCHAR, 255, 0, None)),
                    ],
                    rows,
                })
            })
        },
        m("getArray", &[], StringArray, |_| {
            Ok(Value::Array(vec![Value::Varchar("0".into()), Value::Varchar("Hello".into())]))
        }),
        // `root(int)`: (int) Math.sqrt(value); a negative value is logged as an error (TestBase.logError)
        m("root", &[Int], Int, |a| {
            let v = get_int(&a[0]);
            if v < 0 {
                LOGGED_ERRORS.fetch_add(1, Ordering::SeqCst);
            }
            Ok(Value::Integer((v as f64).sqrt() as i32))
        }),
        m("blob", &[Blob], Blob, |a| Ok(a[0].clone())),
        m("clob", &[Clob], Clob, |a| Ok(a[0].clone())),
        m("currentTimestampOverride", &[], Long, |_| Ok(Value::Bigint(3141))),
        // `mean()` and `mean(double...)`: two methods of the name, with different parameter counts (0 and 1)
        m("mean", &[], Double, |_| Ok(Value::Double(1.0))),
        JavaMethod { var_args: true, ..m("mean", &[DoubleArray], Double, |a| Ok(Value::Double(mean_of(&a[0])))) },
        JavaMethod {
            conn: true,
            var_args: true,
            ..m("mean2", &[DoubleArray], Double, |a| Ok(Value::Double(mean_of(&a[0]))))
        },
        JavaMethod {
            var_args: true,
            ..m("printMean", &[String, DoubleArray], String, |a| {
                // `(int) (sum / values.length)`: NaN is 0, saturating
                let prefix = a[0].get_string().unwrap_or_default();
                Ok(Value::Varchar(format!("{prefix}: {}", mean_of(&a[1]) as i32)))
            })
        },
        m("noOp", &[BigDecimal], BigDecimal, |a| Ok(a[0].clone())),
        m("xorUUID", &[Uuid, Uuid], Uuid, |a| match (&a[0], &a[1]) {
            (Value::Uuid { high: h1, low: l1 }, Value::Uuid { high: h2, low: l2 }) => {
                Ok(Value::Uuid { high: h1 ^ h2, low: l1 ^ l2 })
            }
            _ => Err(JavaThrowable::new("java.lang.NullPointerException")),
        }),
        m("dynamic", &[StringArray], StringArray, |a| {
            let mut buff = std::string::String::new();
            if let Value::Array(items) = &a[0] {
                for v in items {
                    match v {
                        Value::Varchar(s) => buff.push_str(s),
                        _ => buff.push_str("null"),
                    }
                }
            }
            Ok(Value::Array(vec![Value::Varchar(buff)]))
        }),
        JavaMethod {
            conn: true,
            ..table("simpleFunctionTable", &[], "", |_| {
                Ok(JavaTable {
                    columns: vec![("A".into(), TypeInfo::INTEGER), ("B".into(), TypeInfo::get(vt::CHAR, 1, 0, None))],
                    rows: vec![vec![Value::Integer(42), Value::Varchar("X".into())]],
                })
            })
        },
        JavaMethod {
            conn: true,
            ..table("functionTableWithParameter", &[JavaType::Int], "", |a| {
                Ok(JavaTable {
                    columns: vec![("A".into(), TypeInfo::INTEGER), ("B".into(), TypeInfo::get(vt::CHAR, 1, 0, None))],
                    rows: vec![vec![a[0].clone(), Value::Varchar("X".into())]],
                })
            })
        },
        JavaMethod {
            var_args: true,
            ..table("varArgsFunctionTable", &[IntArray], "java.sql.SQLException", |a| {
                let Value::Array(values) = &a[0] else { return Err(JavaThrowable::new("null")) };
                if values.len() != 6 {
                    return Err(JavaThrowable::new("Unexpected argument count"));
                }
                Ok(JavaTable {
                    columns: vec![("A".into(), TypeInfo::INTEGER)],
                    rows: values.iter().map(|v| vec![v.clone()]).collect(),
                })
            })
        },
    ]
}

/// `TestFunctions` itself as an `AggregateFunction` (`CREATE AGGREGATE agg_sum FOR 'org.h2.test.db.TestFunctions'`):
/// ignores its rows, answers `1.6`, and insists on one INTEGER argument.
#[derive(Default)]
pub struct AggSum;

impl Aggregate for AggSum {
    fn get_internal_type(&mut self, input_types: &[i32]) -> Result<i32, TriggerError> {
        if input_types.len() != 1 || input_types[0] != vt::INTEGER {
            return Err(JavaException::new("java.lang.RuntimeException", "unexpected data type").into());
        }
        Ok(vt::NUMERIC)
    }

    fn add(&mut self, _value: Value) -> Result<(), TriggerError> {
        Ok(())
    }

    fn get_result(&mut self) -> Result<Value, TriggerError> {
        Ok(Value::Numeric { unscaled: vec![16], scale: 1 })
    }
}
