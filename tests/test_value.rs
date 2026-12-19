//! `TestValue` (H2 2.3.230 `org.h2.test.unit.TestValue`), ported. The method builds `ValueBlob` /
//! `ValueClob` objects (in memory, and through the database's `LobStorage` of an embedded H2 opened in the test's own
//! JVM) and calls `compareTypeSafe`, which the networked harness cannot reach (it fails on the engine guard, see
//! tests/fixtures/h2-junit/skip.txt). Here the two LOBs are stored in a table and compared with `<`, `=` and `>` in
//! SQL; the sizes, suffix bytes and expected results (-1, 0, 1) are upstream's. The SQL form was run on
//! tools/h2-2.3.230.jar first and answered the same for all 16 cases.
//!
//! Session 9e-1: the other client-only methods, `testCastTrim`, `testArray`, `testDouble`,
//! `testTimestamp`, `testUUID`, `testModulusDouble`, `testModulusDecimal` as statements over upstream's inputs (what
//! upstream reads off a `Value` is read off the result or its column type), and `testTypeInfo`, `testHigherType`,
//! `testH2Type` over h2-rs's own `TypeInfo`, the port of the class they call. Upstream's expected values stand
//! verbatim; the class itself, with a stub `TestBase`, ran green on tools/h2-2.3.230.jar before they were written.
//! Out: `testDataType` (a Java `Class` to `TypeInfo` table, `ValueToObjectConverter2.classToType`).

use h2database::jdbc::{JdbcConnection, JdbcResultSet};
use h2database::value::interval;
use h2database::value::type_info::{self, ExtTypeInfo, TypeInfo, vt};

/// (size1, size2, suffix1, suffix2, expected) of upstream's BLOB cases.
const BLOB_CASES: [(usize, usize, u8, u8, i32); 8] = [
    (0, 0, 0, 0, 0),
    (1, 1, 200, 210, -1),
    (512, 512, 210, 200, 1),
    (1_024, 1_024, 210, 200, 1),
    (10_000, 10_000, 200, 210, -1),
    (10_000, 10_000, 0, 0, 0),
    (1_000, 10_000, 0, 0, -1),
    (10_000, 1_000, 0, 0, 1),
];

/// The same for CLOB (the suffix is a character).
const CLOB_CASES: [(usize, usize, u8, u8, i32); 8] = [
    (0, 0, 0, 0, 0),
    (1, 1, b'a', b'b', -1),
    (512, 512, b'B', b'A', 1),
    (1_024, 1_024, b'B', b'A', 1),
    (10_000, 10_000, b'a', b'b', -1),
    (10_000, 10_000, 0, 0, 0),
    (1_000, 10_000, 0, 0, -1),
    (10_000, 1_000, 0, 0, 1),
];

fn lob(size: usize, suffix: u8) -> Vec<u8> {
    let mut bytes = vec![0u8; size];
    if size > 0 {
        bytes[size - 1] = suffix;
    }
    bytes
}

#[test]
fn test_lob_comparison() {
    let conn = JdbcConnection::connect("jdbc:h2:mem:testValue", "", "").unwrap();
    let mut stat = conn.create_statement();
    stat.execute("CREATE TABLE B(ID INT, V BLOB)").unwrap();
    stat.execute("CREATE TABLE C(ID INT, V CLOB)").unwrap();
    for (table, cases) in [("B", BLOB_CASES), ("C", CLOB_CASES)] {
        for (size1, size2, suffix1, suffix2, expected) in cases {
            stat.execute(&format!("DELETE FROM {table}")).unwrap();
            let mut insert = conn.prepare_statement(&format!("INSERT INTO {table} VALUES(?, ?)")).unwrap();
            for (id, bytes) in [(1, lob(size1, suffix1)), (2, lob(size2, suffix2))] {
                insert.set_int(1, id).unwrap();
                if table == "B" {
                    insert.set_bytes(2, Some(bytes)).unwrap();
                } else {
                    insert.set_string(2, Some(String::from_utf8(bytes).unwrap())).unwrap();
                }
                insert.execute().unwrap();
            }
            let one = format!("(SELECT V FROM {table} WHERE ID = 1)");
            let two = format!("(SELECT V FROM {table} WHERE ID = 2)");
            let rs = stat.execute_query(&format!("SELECT {one} < {two}, {one} = {two}, {one} > {two}")).unwrap();
            let cmp = |col| rs.get_string(0, col).unwrap() == "TRUE";
            let actual = if cmp(0) {
                -1
            } else if cmp(1) {
                0
            } else if cmp(2) {
                1
            } else {
                panic!("no ordering for {table} {size1} {size2}")
            };
            assert_eq!(actual, expected, "{table} {size1} {size2} {suffix1} {suffix2}");
        }
    }
}

fn connect(name: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap()
}

fn rs(conn: &JdbcConnection, sql: &str) -> JdbcResultSet {
    conn.create_statement().execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()))
}

fn one(conn: &JdbcConnection, sql: &str) -> String {
    let r = rs(conn, sql);
    assert_eq!(r.row_count(), 1, "{sql}");
    r.get_string(0, 0).unwrap()
}

fn error_code(conn: &JdbcConnection, sql: &str) -> i32 {
    match conn.create_statement().execute_query(sql) {
        Ok(_) => panic!("{sql}: expected an error"),
        Err(e) => e.error_code,
    }
}

const DIVISION_BY_ZERO_1: i32 = 22012;
const DESERIALIZATION_FAILED_1: i32 = 90027;

#[test]
fn test_cast_trim() {
    let c = connect("testCastTrim");
    let spaces = " ".repeat(100);
    let hex = "20".repeat(100);

    // ValueArray.get(["hello", "world"]) cast to VARCHAR ARRAY[1]
    assert_eq!(rs(&c, "SELECT ARRAY['hello', 'world']").type_info(0).get_precision(), 2);
    let r = rs(&c, "SELECT CAST(ARRAY['hello', 'world'] AS VARCHAR ARRAY[1])");
    assert_eq!(r.type_info(0).get_precision(), 1);
    assert_eq!(one(&c, "SELECT ARRAY_LENGTH(CAST(ARRAY['hello', 'world'] AS VARCHAR ARRAY[1]))"), "1");
    assert_eq!(rs(&c, "SELECT ARRAY['', '']").type_info(0).get_precision(), 2);
    let r = rs(&c, "SELECT CAST(ARRAY['', ''] AS VARCHAR ARRAY[1])");
    assert_eq!(r.type_info(0).get_precision(), 1);
    // upstream's toString is "ARRAY ['']": one element, the empty string
    assert_eq!(one(&c, "SELECT ARRAY_LENGTH(CAST(ARRAY['', ''] AS VARCHAR ARRAY[1]))"), "1");
    assert_eq!(one(&c, "SELECT CAST(ARRAY['', ''] AS VARCHAR ARRAY[1])[1] = ''"), "TRUE");
    assert_eq!(one(&c, "SELECT CAST(ARRAY['', ''] AS VARCHAR ARRAY[1]) = ARRAY['']"), "TRUE");

    // VARBINARY of 100 spaces cast to VARBINARY(10)
    assert_eq!(rs(&c, &format!("SELECT X'{hex}'")).type_info(0).get_precision(), 100);
    let r = rs(&c, &format!("SELECT CAST(X'{hex}' AS VARBINARY(10))"));
    assert_eq!(r.type_info(0).get_precision(), 10);
    let bytes = r.get_bytes(0, 0).unwrap();
    assert_eq!(bytes.len(), 10);
    assert_eq!(bytes[9], 32);

    // CLOB (ValueClob.createSmall) of 100 spaces cast to CLOB(10); the CLOB's own precision is not a column's
    let r = rs(&c, &format!("SELECT CAST(CAST('{spaces}' AS CLOB) AS CLOB(10))"));
    assert_eq!(r.type_info(0).get_precision(), 10);
    assert_eq!(r.get_string(0, 0).unwrap().len(), 10);
    assert_eq!(r.get_string(0, 0).unwrap(), "          ");

    // BLOB of 100 spaces cast to BLOB(10)
    let r = rs(&c, &format!("SELECT CAST(CAST(X'{hex}' AS BLOB) AS BLOB(10))"));
    assert_eq!(r.type_info(0).get_precision(), 10);
    let bytes = r.get_bytes(0, 0).unwrap();
    assert_eq!(bytes.len(), 10);
    assert_eq!(bytes[9], 32);

    // VARCHAR of 100 spaces cast to VARCHAR(10)
    assert_eq!(rs(&c, &format!("SELECT '{spaces}'")).type_info(0).get_precision(), 100);
    let r = rs(&c, &format!("SELECT CAST('{spaces}' AS VARCHAR(10))"));
    assert_eq!(r.type_info(0).get_precision(), 10);
    assert_eq!(r.get_string(0, 0).unwrap(), "          ");
}

#[test]
fn test_array() {
    let c = connect("testArray");
    let src = "ARRAY['1', '22', '333']";
    assert_eq!(rs(&c, &format!("SELECT {src}")).type_info(0).get_precision(), 3);
    // a cast to the same cardinality keeps the value
    let r = rs(&c, &format!("SELECT CAST({src} AS VARCHAR ARRAY[3])"));
    assert_eq!(r.type_info(0).get_precision(), 3);
    assert_eq!(one(&c, &format!("SELECT CAST({src} AS VARCHAR ARRAY[3]) = {src}")), "TRUE");
    // truncated to 2 elements, still VARCHAR
    let r = rs(&c, &format!("SELECT CAST({src} AS VARCHAR ARRAY[2])"));
    assert_eq!(r.type_info(0).get_precision(), 2);
    assert_eq!(one(&c, &format!("SELECT CAST({src} AS VARCHAR ARRAY[2]) = ARRAY['1', '22']")), "TRUE");
    let ext = r.type_info(0).component();
    assert_eq!(ext.value_type, vt::VARCHAR);
    // truncated to none, still an array of VARCHAR
    let r = rs(&c, &format!("SELECT CAST({src} AS VARCHAR ARRAY[0])"));
    assert_eq!(r.type_info(0).get_precision(), 0);
    assert_eq!(one(&c, &format!("SELECT ARRAY_LENGTH(CAST({src} AS VARCHAR ARRAY[0]))")), "0");
    assert_eq!(r.type_info(0).component().value_type, vt::VARCHAR);
}

/// (SQL of the double, expected signum) of upstream's `d[]` and `signum[]`.
const DOUBLES: [(&str, i32); 6] =
    [("'-Infinity'", -1), ("-1", -1), ("0", 0), ("1", 1), ("'Infinity'", 1), ("'NaN'", 0)];

fn test_double(c: &JdbcConnection, ty: &str) {
    let v = |i: usize| format!("CAST({} AS {ty})", DOUBLES[i].0);
    for (i, (_, signum)) in DOUBLES.iter().enumerate() {
        // compareTypeSafe(v, v) == 0 and v.equals(v), NaN included
        assert_eq!(one(c, &format!("SELECT {0} = {0}", v(i))), "TRUE", "{ty} {i}");
        assert_eq!(one(c, &format!("SELECT SIGN({})", v(i))), signum.to_string(), "{ty} {i}");
    }
    for i in 0..DOUBLES.len() - 1 {
        assert_eq!(one(c, &format!("SELECT {} < {}", v(i), v(i + 1))), "TRUE", "{ty} {i}");
        assert_eq!(one(c, &format!("SELECT {} > {}", v(i + 1), v(i))), "TRUE", "{ty} {i}");
        // !equals
        assert_eq!(one(c, &format!("SELECT {} = {}", v(i), v(i + 1))), "FALSE", "{ty} {i}");
    }
}

#[test]
fn test_double_and_real() {
    let c = connect("testDouble");
    test_double(&c, "DOUBLE");
    test_double(&c, "REAL");
}

#[test]
fn test_timestamp() {
    let c = connect("testTimestamp");
    // ValueTimestamp.parse(..).getString() is Timestamp.toString()
    assert_eq!(
        one(&c, "SELECT CAST(TIMESTAMP '2000-01-15 10:20:30.333222111' AS VARCHAR)"),
        "2000-01-15 10:20:30.333222111"
    );
    // LegacyDateTimeUtils.toTimestamp of a TIMESTAMP WITH TIME ZONE: the instant (upstream's Calendar in
    // Europe/Berlin: 2018-03-25 01:59:00.123 is 00:59:00.123 UTC, 1521939540 s) and the nanoseconds
    let epoch = |lit: &str| one(&c, &format!("SELECT EXTRACT(EPOCH FROM TIMESTAMP WITH TIME ZONE '{lit}')"));
    assert_eq!(epoch("2018-03-25 01:59:00.123123123 Europe/Berlin"), "1521939540.123123123");
    assert_eq!(epoch("2018-03-25 01:59:00.123123123+01"), "1521939540.123123123");
    // one minute later, over the change to summer time
    assert_eq!(epoch("2018-03-25 03:00:00.123123123 Europe/Berlin"), "1521939600.123123123");
    assert_eq!(epoch("2018-03-25 03:00:00.123123123+02"), "1521939600.123123123");
}

#[test]
fn test_uuid() {
    let c = connect("testUUID");
    let (mut max, mut min) = (0u128, u128::MAX);
    let r = rs(&c, "SELECT RANDOM_UUID() FROM SYSTEM_RANGE(1, 100)");
    assert_eq!(r.row_count(), 100);
    for row in 0..100 {
        let bits = u128::from_str_radix(&r.get_string(row, 0).unwrap().replace('-', ""), 16).unwrap();
        max |= bits;
        min &= bits;
    }
    let uuid = |bits: u128| {
        let h = format!("{bits:032x}");
        format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
    };
    assert_eq!(uuid(max), "ffffffff-ffff-4fff-bfff-ffffffffffff");
    assert_eq!(uuid(min), "00000000-0000-4000-8000-000000000000");

    // ValueJavaObject.convertToUuid: the serialization of java.util.UUID("12345678-1234-4321-8765-123456789012")
    // (bytes from ObjectOutputStream on the JDK) converts; that of a String is DESERIALIZATION_FAILED_1
    let uuid_serialized = "aced00057372000e6a6176612e7574696c2e55554944bc9903f7986d852f0200024a000c6c65617374536967\
                           426974734a000b6d6f737453696742697473787087651234567890121234567812344321";
    assert_eq!(
        one(&c, &format!("SELECT CAST(CAST(X'{uuid_serialized}' AS JAVA_OBJECT) AS UUID)")),
        "12345678-1234-4321-8765-123456789012"
    );
    let string_serialized = "aced000574001e54686973206973206e6f7420612056616c756555756964206f626a656374";
    assert_eq!(
        error_code(&c, &format!("SELECT CAST(CAST(X'{string_serialized}' AS JAVA_OBJECT) AS UUID)")),
        DESERIALIZATION_FAILED_1
    );
}

#[test]
fn test_modulus_double() {
    let c = connect("testModulusDouble");
    assert_eq!(error_code(&c, "SELECT CAST(12 AS DOUBLE) % CAST(0 AS DOUBLE)"), DIVISION_BY_ZERO_1);
    assert_eq!(one(&c, "SELECT CAST(12 AS DOUBLE) % CAST(10 AS DOUBLE)"), "2.0");
}

#[test]
fn test_modulus_decimal() {
    let c = connect("testModulusDecimal");
    assert_eq!(error_code(&c, "SELECT CAST(12 AS NUMERIC) % CAST(0 AS NUMERIC)"), DIVISION_BY_ZERO_1);
    assert_eq!(one(&c, "SELECT CAST(12 AS NUMERIC) % CAST(10 AS NUMERIC)"), "2");
}

fn type_info_check(value_type: i32, precision: i64, scale: i32, display_size: i32, type_info: &TypeInfo) {
    assert_eq!(type_info.value_type, value_type, "{type_info:?}");
    assert_eq!(type_info.get_precision(), precision, "{type_info:?}");
    assert_eq!(type_info.get_scale(), scale, "{type_info:?}");
    assert_eq!(type_info.display_size(), display_size, "{type_info:?}");
}

fn check_all(value_type: i32, precision: i64, scale: i32, display_size: i32, type_infos: &[TypeInfo]) {
    for t in type_infos {
        type_info_check(value_type, precision, scale, display_size, t);
    }
}

fn type_info_interval1(t: i32) {
    type_info_check(t, 18, 0, interval::display_size(t, 18, 0), &TypeInfo::get_type_info(t).unwrap());
    for p in 1..=18 {
        type_info_check(t, p, 0, interval::display_size(t, p as i32, 0), &TypeInfo::get(t, p, 0, None));
    }
}

fn type_info_interval2(t: i32) {
    type_info_check(t, 18, 9, interval::display_size(t, 18, 9), &TypeInfo::get_type_info(t).unwrap());
    for p in 1..=18 {
        for s in 0..=9 {
            type_info_check(t, p, s, interval::display_size(t, p as i32, s), &TypeInfo::get(t, p, s, None));
        }
    }
}

#[test]
fn test_type_info() {
    const MAX_STRING_LENGTH: i64 = type_info::MAX_STRING_LENGTH;
    const MAX_NUMERIC_PRECISION: i64 = type_info::MAX_NUMERIC_PRECISION;
    let of = |t| TypeInfo::get_type_info(t).unwrap();
    let get = TypeInfo::get;
    type_info_check(vt::UNKNOWN, -1, -1, -1, &TypeInfo::UNKNOWN);
    assert_eq!(TypeInfo::get_type_info(vt::UNKNOWN).unwrap_err().error_code, 50004); // UNKNOWN_DATA_TYPE_1

    check_all(vt::NULL, 1, 0, 4, &[TypeInfo::NULL, of(vt::NULL)]);
    check_all(vt::BOOLEAN, 1, 0, 5, &[TypeInfo::BOOLEAN, of(vt::BOOLEAN)]);
    check_all(vt::TINYINT, 8, 0, 4, &[TypeInfo::TINYINT, of(vt::TINYINT)]);
    check_all(vt::SMALLINT, 16, 0, 6, &[TypeInfo::SMALLINT, of(vt::SMALLINT)]);
    check_all(vt::INTEGER, 32, 0, 11, &[TypeInfo::INTEGER, of(vt::INTEGER)]);
    check_all(vt::BIGINT, 64, 0, 20, &[TypeInfo::BIGINT, of(vt::BIGINT)]);
    check_all(vt::REAL, 24, 0, 15, &[TypeInfo::REAL, of(vt::REAL)]);
    check_all(vt::DOUBLE, 53, 0, 24, &[TypeInfo::DOUBLE, of(vt::DOUBLE)]);
    check_all(
        vt::NUMERIC,
        MAX_NUMERIC_PRECISION,
        (MAX_NUMERIC_PRECISION / 2) as i32,
        (MAX_NUMERIC_PRECISION + 2) as i32,
        &[TypeInfo::NUMERIC_FLOATING_POINT],
    );

    check_all(vt::TIME, 18, 9, 18, &[TypeInfo::TIME, of(vt::TIME)]);
    for s in 0..=9 {
        let d = if s > 0 { s + 9 } else { 8 };
        type_info_check(vt::TIME, d as i64, s, d, &get(vt::TIME, 0, s, None));
    }
    check_all(vt::DATE, 10, 0, 10, &[TypeInfo::DATE, of(vt::DATE)]);
    check_all(vt::TIMESTAMP, 29, 9, 29, &[TypeInfo::TIMESTAMP, of(vt::TIMESTAMP)]);
    for s in 0..=9 {
        let d = if s > 0 { s + 20 } else { 19 };
        type_info_check(vt::TIMESTAMP, d as i64, s, d, &get(vt::TIMESTAMP, 0, s, None));
    }
    check_all(vt::TIMESTAMP_TZ, 35, 9, 35, &[TypeInfo::TIMESTAMP_TZ, of(vt::TIMESTAMP_TZ)]);
    for s in 0..=9 {
        let d = if s > 0 { s + 26 } else { 25 };
        type_info_check(vt::TIMESTAMP_TZ, d as i64, s, d, &get(vt::TIMESTAMP_TZ, 0, s, None));
    }

    type_info_check(vt::BINARY, 1, 0, 2, &of(vt::BINARY));
    type_info_check(vt::VARBINARY, MAX_STRING_LENGTH, 0, (MAX_STRING_LENGTH * 2) as i32, &of(vt::VARBINARY));
    type_info_check(vt::BLOB, i64::MAX, 0, i32::MAX, &of(vt::BLOB));
    type_info_check(vt::CLOB, i64::MAX, 0, i32::MAX, &of(vt::CLOB));

    check_all(vt::VARCHAR, MAX_STRING_LENGTH, 0, MAX_STRING_LENGTH as i32, &[TypeInfo::VARCHAR, of(vt::VARCHAR)]);
    type_info_check(vt::CHAR, 1, 0, 1, &of(vt::CHAR));
    type_info_check(
        vt::VARCHAR_IGNORECASE,
        MAX_STRING_LENGTH,
        0,
        MAX_STRING_LENGTH as i32,
        &of(vt::VARCHAR_IGNORECASE),
    );

    type_info_check(vt::ARRAY, type_info::MAX_ARRAY_CARDINALITY, 0, i32::MAX, &of(vt::ARRAY));
    type_info_check(vt::ROW, i32::MAX as i64, 0, i32::MAX, &of(vt::ROW));

    type_info_check(vt::JAVA_OBJECT, MAX_STRING_LENGTH, 0, (MAX_STRING_LENGTH * 2) as i32, &of(vt::JAVA_OBJECT));
    check_all(vt::UUID, 16, 0, 36, &[TypeInfo::UUID, of(vt::UUID)]);
    type_info_check(vt::GEOMETRY, MAX_STRING_LENGTH, 0, i32::MAX, &of(vt::GEOMETRY));
    type_info_check(vt::ENUM, MAX_STRING_LENGTH, 0, MAX_STRING_LENGTH as i32, &of(vt::ENUM));

    for t in [
        vt::INTERVAL_YEAR,
        vt::INTERVAL_MONTH,
        vt::INTERVAL_DAY,
        vt::INTERVAL_HOUR,
        vt::INTERVAL_MINUTE,
        vt::INTERVAL_YEAR_TO_MONTH,
        vt::INTERVAL_DAY_TO_HOUR,
        vt::INTERVAL_DAY_TO_MINUTE,
        vt::INTERVAL_HOUR_TO_MINUTE,
    ] {
        type_info_interval1(t);
    }
    for t in
        [vt::INTERVAL_SECOND, vt::INTERVAL_DAY_TO_SECOND, vt::INTERVAL_HOUR_TO_SECOND, vt::INTERVAL_MINUTE_TO_SECOND]
    {
        type_info_interval2(t);
    }

    type_info_check(vt::JSON, MAX_STRING_LENGTH, 0, MAX_STRING_LENGTH as i32, &of(vt::JSON));
}

/// The display sizes `getColumnDisplaySize` answers on tools/h2-2.3.230.jar for the same types, against h2-rs's.
#[test]
fn type_info_display_size_is_the_jar_s() {
    let c = connect("typeInfoDisplaySize");
    let cases: [(&str, i32); 14] = [
        ("INTERVAL YEAR(5)", 22),
        ("INTERVAL SECOND(3, 4)", 27),
        ("INTERVAL DAY(2) TO SECOND(6)", 44),
        ("NUMERIC(10, 2)", 12),
        ("DECFLOAT(7)", 19),
        ("BINARY(4)", 8),
        ("VARBINARY(4)", 8),
        ("TIME(3)", 12),
        ("TIME(3) WITH TIME ZONE", 18),
        ("TIMESTAMP", 26),
        ("TIMESTAMP(0) WITH TIME ZONE", 25),
        ("CHAR(3)", 3),
        ("ENUM('A', 'BCD')", 3),
        ("GEOMETRY", i32::MAX),
    ];
    for (ty, display_size) in cases {
        let r = rs(&c, &format!("SELECT CAST(NULL AS {ty})"));
        assert_eq!(r.type_info(0).display_size(), display_size, "{ty}");
    }
}

#[test]
fn test_h2_type() {
    // H2Type.X.getVendorTypeNumber() is the Value constant; the numbers are what H2Type answers on the jar
    let numbers = [
        (vt::CHAR, 1),
        (vt::VARCHAR, 2),
        (vt::CLOB, 3),
        (vt::VARCHAR_IGNORECASE, 4),
        (vt::BINARY, 5),
        (vt::VARBINARY, 6),
        (vt::BLOB, 7),
        (vt::BOOLEAN, 8),
        (vt::TINYINT, 9),
        (vt::SMALLINT, 10),
        (vt::INTEGER, 11),
        (vt::BIGINT, 12),
        (vt::NUMERIC, 13),
        (vt::REAL, 14),
        (vt::DOUBLE, 15),
        (vt::DECFLOAT, 16),
        (vt::DATE, 17),
        (vt::TIME, 18),
        (vt::TIME_TZ, 19),
        (vt::TIMESTAMP, 20),
        (vt::TIMESTAMP_TZ, 21),
        (vt::INTERVAL_YEAR, 22),
        (vt::INTERVAL_MONTH, 23),
        (vt::INTERVAL_DAY, 24),
        (vt::INTERVAL_HOUR, 25),
        (vt::INTERVAL_MINUTE, 26),
        (vt::INTERVAL_SECOND, 27),
        (vt::INTERVAL_YEAR_TO_MONTH, 28),
        (vt::INTERVAL_DAY_TO_HOUR, 29),
        (vt::INTERVAL_DAY_TO_MINUTE, 30),
        (vt::INTERVAL_DAY_TO_SECOND, 31),
        (vt::INTERVAL_HOUR_TO_MINUTE, 32),
        (vt::INTERVAL_HOUR_TO_SECOND, 33),
        (vt::INTERVAL_MINUTE_TO_SECOND, 34),
        (vt::JAVA_OBJECT, 35),
        (vt::ENUM, 36),
        (vt::GEOMETRY, 37),
        (vt::JSON, 38),
        (vt::UUID, 39),
        (vt::ARRAY, 40),
        (vt::ROW, 41),
    ];
    for (value_type, vendor_type_number) in numbers {
        assert_eq!(value_type, vendor_type_number);
    }
}

fn numeric(precision: i64, scale: i32) -> TypeInfo {
    TypeInfo::get(vt::NUMERIC, precision, scale, None)
}

fn array(precision: i64, component: &TypeInfo) -> TypeInfo {
    TypeInfo::get(vt::ARRAY, precision, 0, Some(ExtTypeInfo::Array(Box::new(component.clone()))))
}

fn higher_numeric(expected_precision: i64, expected_scale: i32, p1: i64, s1: i32, p2: i64, s2: i32) {
    assert_eq!(
        numeric(expected_precision, expected_scale),
        TypeInfo::higher(&numeric(p1, s1), &numeric(p2, s2)).unwrap()
    );
}

#[test]
fn test_higher_type() {
    higher_numeric(15, 6, 10, 1, 5, 6);
    higher_numeric(15, 6, 5, 6, 10, 1);
    let int_array10 = array(10, &TypeInfo::INTEGER);
    let bigint_array1 = array(1, &TypeInfo::BIGINT);
    let bigint_array10 = array(10, &TypeInfo::BIGINT);
    assert_eq!(bigint_array10, TypeInfo::higher(&int_array10, &bigint_array1).unwrap());
    let int_array10_array1 = array(1, &int_array10);
    let bigint_array1_array10 = array(10, &bigint_array1);
    let bigint_array10_array10 = array(10, &bigint_array10);
    assert_eq!(bigint_array10_array10, TypeInfo::higher(&int_array10_array1, &bigint_array1_array10).unwrap());
    assert_eq!(bigint_array10_array10, TypeInfo::higher(&int_array10, &bigint_array1_array10).unwrap());
    let bigint_array10_array1 = array(1, &bigint_array10);
    assert_eq!(bigint_array10_array1, TypeInfo::higher(&int_array10_array1, &bigint_array1).unwrap());
}
