//! `TestTimeStampWithTimeZone` (H2 2.3.230 `org.h2.test.unit.TestTimeStampWithTimeZone`), the client-only methods
//! ported. `test1`, `test5` and `testOrder` run through SQL in tests/h2_junit.rs; `test2`, `test3`,
//! `test4` and `testConversions` call `ValueTimestampTimeZone.parse`, `compareTo` and `convertTo` on H2's own `Value`
//! classes in the test's JVM, so here they are statements over upstream's inputs with upstream's expected values:
//!
//! - `test2`..`test4`: `compareTo` of two `TIMESTAMP WITH TIME ZONE` values orders by the instant (1, -1, 0);
//! - `testConversions`: for every zone id of `TimeZone.getAvailableIDs()` (zone-ids.txt, the 632 ids of the JDK the
//!   expected values were taken on, `GMT0` skipped as upstream does) the session time zone is that zone (what
//!   `provider.currentTimeZone` is upstream) and the three upstream strings go through the casts between
//!   TIMESTAMP, DATE, TIME and TIMESTAMP WITH TIME ZONE. `ValueTimestamp.parse(s, null)` of a string with an offset
//!   is the instant in UTC, so the TIMESTAMP is `TIMESTAMP '<s>'` (checked on the jar); the `java.sql.Timestamp`
//!   comparison is the same date and time in the default zone, so it is folded into the TIMESTAMP comparison.
//!
//! The upstream class itself, with a stub `TestBase` and `TestDate.SimpleCastDataProvider`, ran green (FAILS=0) on
//! tools/h2-2.3.230.jar before this file was written.

use h2database::jdbc::JdbcConnection;

fn connect(name: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap()
}

fn one(conn: &JdbcConnection, sql: &str) -> String {
    let r = conn.create_statement().execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    assert_eq!(r.row_count(), 1, "{sql}");
    r.get_string(0, 0).unwrap()
}

/// `ValueTimestampTimeZone.compareTo(a, b)` as the two strict comparisons and equality.
fn compare(conn: &JdbcConnection, a: &str, b: &str) -> i32 {
    let tz = |s: &str| format!("TIMESTAMP WITH TIME ZONE '{s}'");
    let (a, b) = (tz(a), tz(b));
    let less = one(conn, &format!("SELECT {a} < {b}")) == "TRUE";
    let greater = one(conn, &format!("SELECT {a} > {b}")) == "TRUE";
    let equal = one(conn, &format!("SELECT {a} = {b}")) == "TRUE";
    // The other direction must be the mirror image.
    assert_eq!(one(conn, &format!("SELECT {b} > {a}")) == "TRUE", less, "{a} vs {b}");
    assert_eq!(one(conn, &format!("SELECT {b} < {a}")) == "TRUE", greater, "{a} vs {b}");
    assert_eq!(one(conn, &format!("SELECT {b} = {a}")) == "TRUE", equal, "{a} vs {b}");
    assert_eq!(u8::from(less) + u8::from(greater) + u8::from(equal), 1, "{a} vs {b}");
    if less {
        -1
    } else if greater {
        1
    } else {
        0
    }
}

#[test]
fn test2() {
    let c = connect("tstz_test2");
    assert_eq!(compare(&c, "1970-01-01 12:00:00.00+00:15", "1970-01-01 12:00:01.00+01:15"), 1);
    assert_eq!(compare(&c, "1970-01-01 12:00:01.00+01:15", "1970-01-01 12:00:00.00+00:15"), -1);
}

#[test]
fn test3() {
    let c = connect("tstz_test3");
    assert_eq!(compare(&c, "1970-01-02 00:00:02.00+01:15", "1970-01-01 23:00:01.00+00:15"), 1);
    assert_eq!(compare(&c, "1970-01-01 23:00:01.00+00:15", "1970-01-02 00:00:02.00+01:15"), -1);
}

#[test]
fn test4() {
    let c = connect("tstz_test4");
    assert_eq!(compare(&c, "1970-01-02 00:00:01.00+01:15", "1970-01-01 23:00:01.00+00:15"), 0);
    assert_eq!(compare(&c, "1970-01-01 23:00:01.00+00:15", "1970-01-02 00:00:01.00+01:15"), 0);
}

const TS: &str = "TIMESTAMP(9)";
const TSTZ: &str = "TIMESTAMP(9) WITH TIME ZONE";

fn conversions_impl(c: &JdbcConnection, id: &str, time_str: &str, test_reverse: bool) {
    let ts = format!("TIMESTAMP '{time_str}'");
    let tstz = format!("TIMESTAMP WITH TIME ZONE '{time_str}'");
    let ctx = format!("{id} {time_str}");
    let d = format!("CAST({ts} AS DATE)");
    let t = format!("CAST({ts} AS TIME(9))");
    // ts.convertTo(TIMESTAMP) is ts itself; tstz converts to the session zone's local date and time.
    assert_eq!(one(c, &format!("SELECT CAST({tstz} AS {TS})")), one(c, &format!("SELECT {ts}")), "{ctx}");
    assert_eq!(one(c, &format!("SELECT CAST({tstz} AS DATE)")), one(c, &format!("SELECT {d}")), "{ctx}");
    assert_eq!(one(c, &format!("SELECT CAST({tstz} AS TIME(9))")), one(c, &format!("SELECT {t}")), "{ctx}");
    if test_reverse {
        let back = format!("CAST({ts} AS {TSTZ})");
        assert_eq!(one(c, &format!("SELECT {tstz} = {back}")), "TRUE", "{ctx}");
        for v in [&d, &t] {
            assert_eq!(
                one(c, &format!("SELECT CAST(CAST({v} AS {TS}) AS {TSTZ})")),
                one(c, &format!("SELECT CAST({v} AS {TSTZ})")),
                "{ctx} {v}"
            );
        }
    }
}

#[test]
fn test_conversions() {
    let c = connect("tstz_conversions");
    let ids = include_str!("fixtures/test-time-stamp-with-time-zone/zone-ids.txt");
    let mut n = 0;
    for id in ids.lines().filter(|l| !l.is_empty() && *l != "GMT0") {
        c.create_statement().execute(&format!("SET TIME ZONE '{id}'")).unwrap_or_else(|e| panic!("{id}: {}", e.message()));
        conversions_impl(&c, id, "2017-12-05 23:59:30.987654321-12:00", true);
        conversions_impl(&c, id, "2000-01-02 10:20:30.123456789+07:30", true);
        conversions_impl(&c, id, "1960-04-06 12:13:14.777666555+12:00", id != "Africa/Monrovia");
        n += 1;
    }
    assert_eq!(n, 631);
}
