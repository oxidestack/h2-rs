//! `TestInterval` (H2 2.3.230 `org.h2.test.unit.TestInterval`), ported. Upstream calls the factories of
//! `org.h2.api.Interval` (a client-side Java value class with no SQL form of its own) and checks the getters and
//! `toString()`. Its arguments are the fields of the INTERVAL types, so each case here is run as the engine's view of
//! the same value:
//!
//! - `mirror_*` is the argument handling of `Interval.ofXxx` (sign unification, the rejection of mixed signs and of
//!   `Integer.MIN_VALUE`), translated line by line; it ends in the `Interval` constructor, which is
//!   `IntervalUtils.validateInterval`, i.e. h2-rs's `value::interval::from`;
//! - a good case must give upstream's `toString()` text (built here exactly as upstream builds it) from
//!   `interval::format`, the getters (`interval::years` ... `nanos`) and, as SQL, `SELECT INTERVAL '<text>' <qualifier>`
//!   read back with `getString` and `EXTRACT`;
//! - a bad case (`IllegalArgumentException` upstream) must be rejected by the mirror or by `interval::from`, and the same
//!   fields written as an `INTERVAL` literal must be an error in SQL.
//!
//! `H2RS_DUMP_INTERVAL=<file>` writes every case (method, arguments, expected text or `ERR`) for the Java probe that
//! runs the same cases through the real `Interval` class and tools/h2-2.3.230.jar.

use h2database::jdbc::JdbcConnection;
use h2database::value::interval as iv;

const MAX: i64 = 999_999_999_999_999_999;
const MIN: i64 = -999_999_999_999_999_999;
const NPS: i64 = 1_000_000_000; // NANOS_PER_SECOND
const NPM: i64 = 60 * NPS; // NANOS_PER_MINUTE

/// `(qualifier, negative, leading, remaining)` handed to the `Interval` constructor; `None` is the
/// `IllegalArgumentException` thrown before it.
type Parts = Option<(i32, bool, i64, i64)>;

fn neg(v: i64) -> i64 {
    v.wrapping_neg() // Java's unary minus: Long.MIN_VALUE stays negative
}

/// The unification every `ofXxx` does: `negative = (a | b | ...) < 0`; if so no field may be positive and all are negated.
/// Returns `None` for mixed signs.
fn unify(fields: &[i64]) -> Option<(bool, Vec<i64>)> {
    let negative = fields.iter().fold(0i64, |a, f| a | f) < 0;
    if !negative {
        return Some((false, fields.to_vec()));
    }
    if fields.iter().any(|&f| f > 0) {
        return None;
    }
    Some((true, fields.iter().map(|&f| neg(f)).collect()))
}

/// One factory: its name, arguments (`long`/`int` as `i64`), the engine qualifier and the mirror.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Of {
    Years,
    Months,
    Days,
    Hours,
    Minutes,
    Seconds,
    Seconds2,
    Nanos,
    YearsMonths,
    DaysHours,
    DaysHoursMinutes,
    DaysHoursMinutesSeconds,
    HoursMinutes,
    HoursMinutesSeconds,
    MinutesSeconds,
}

use Of::*;

impl Of {
    fn name(self) -> &'static str {
        match self {
            Years => "ofYears",
            Months => "ofMonths",
            Days => "ofDays",
            Hours => "ofHours",
            Minutes => "ofMinutes",
            Seconds => "ofSeconds",
            Seconds2 => "ofSeconds2",
            Nanos => "ofNanos",
            YearsMonths => "ofYearsMonths",
            DaysHours => "ofDaysHours",
            DaysHoursMinutes => "ofDaysHoursMinutes",
            DaysHoursMinutesSeconds => "ofDaysHoursMinutesSeconds",
            HoursMinutes => "ofHoursMinutes",
            HoursMinutesSeconds => "ofHoursMinutesSeconds",
            MinutesSeconds => "ofMinutesSeconds",
        }
    }

    fn qualifier(self) -> i32 {
        match self {
            Years => iv::YEAR,
            Months => iv::MONTH,
            Days => iv::DAY,
            Hours => iv::HOUR,
            Minutes => iv::MINUTE,
            Seconds | Seconds2 | Nanos => iv::SECOND,
            YearsMonths => iv::YEAR_TO_MONTH,
            DaysHours => iv::DAY_TO_HOUR,
            DaysHoursMinutes => iv::DAY_TO_MINUTE,
            DaysHoursMinutesSeconds => iv::DAY_TO_SECOND,
            HoursMinutes => iv::HOUR_TO_MINUTE,
            HoursMinutesSeconds => iv::HOUR_TO_SECOND,
            MinutesSeconds => iv::MINUTE_TO_SECOND,
        }
    }

    /// `Interval.ofXxx(args)` up to the constructor.
    fn mirror(self, a: &[i64]) -> Parts {
        let q = self.qualifier();
        match self {
            Years | Months | Days | Hours | Minutes | Seconds => Some((q, a[0] < 0, a[0].wrapping_abs(), 0)),
            Seconds2 | YearsMonths | DaysHours | HoursMinutes => {
                // ofSeconds(seconds, nanos), ofYearsMonths, ofDaysHours, ofHoursMinutes: negate, no range check
                let (n, f) = unify(a)?;
                Some((q, n, f[0], f[1]))
            }
            Nanos => {
                let mut n = a[0];
                let negative = n < 0;
                if negative {
                    n = neg(n);
                    if n < 0 {
                        // Long.MIN_VALUE
                        return Some((q, true, 9_223_372_036, 854_775_808));
                    }
                }
                Some((q, negative, n / NPS, n % NPS))
            }
            DaysHoursMinutes => {
                let (n, f) = unify(a)?;
                let (days, hours, minutes) = (f[0], f[1], f[2]);
                // Integer.MIN_VALUE negated stays negative in int
                if n && (a[1] == i32::MIN as i64 || a[2] == i32::MIN as i64) {
                    return None;
                }
                if minutes >= 60 {
                    return None;
                }
                Some((q, n, days, hours * 60 + minutes))
            }
            DaysHoursMinutesSeconds => {
                // ofDaysHoursMinutesNanos(days, hours, minutes, seconds * NANOS_PER_SECOND)
                let nanos = a[3] * NPS;
                let all = [a[0], a[1], a[2], nanos];
                let (n, f) = unify(&all)?;
                if n && (a[1] == i32::MIN as i64 || a[2] == i32::MIN as i64) {
                    return None;
                }
                let (days, hours, minutes, nanos) = (f[0], f[1], f[2], f[3]);
                if minutes >= 60 || nanos >= NPM {
                    return None;
                }
                Some((q, n, days, (hours * 60 + minutes).wrapping_mul(NPM).wrapping_add(nanos)))
            }
            HoursMinutesSeconds => {
                let nanos = a[2] * NPS;
                let all = [a[0], a[1], nanos];
                let (n, f) = unify(&all)?;
                if n && a[1] == i32::MIN as i64 {
                    return None;
                }
                let (hours, minutes, nanos) = (f[0], f[1], f[2]);
                if nanos >= NPM {
                    return None;
                }
                Some((q, n, hours, minutes.wrapping_mul(NPM).wrapping_add(nanos)))
            }
            MinutesSeconds => {
                let nanos = a[1] * NPS;
                let (n, f) = unify(&[a[0], nanos])?;
                Some((q, n, f[0], f[1]))
            }
        }
    }

    /// The text upstream's test builds for a good case, with `plain` = digits without zero padding (a bad case).
    fn text(self, a: &[i64], plain: bool) -> String {
        let abs = |v: i64| v.unsigned_abs();
        let two = |v: i64| if plain { abs(v).to_string() } else { format!("{:02}", abs(v)) };
        let any_neg = a.iter().any(|&v| v < 0);
        let sign = if any_neg { "-" } else { "" };
        let nanos_text = |nanos: i64| {
            // appendZeroPadded(b, 9, abs(nanos)) and stripTrailingZeroes
            if nanos == 0 {
                String::new()
            } else {
                let s = format!("{:09}", abs(nanos));
                format!(".{}", s.trim_end_matches('0'))
            }
        };
        let body = match self {
            Years | Months | Days | Hours | Minutes | Seconds => abs(a[0]).to_string(),
            Seconds2 => format!("{}{}", abs(a[0]), nanos_text(a[1])),
            Nanos => {
                let (seconds, n) = (a[0] / NPS, a[0] % NPS);
                format!("{}{}", abs(seconds), nanos_text(n))
            }
            YearsMonths => format!("{}-{}", abs(a[0]), abs(a[1])),
            DaysHours => format!("{} {}", abs(a[0]), two(a[1])),
            DaysHoursMinutes => format!("{} {}:{}", abs(a[0]), two(a[1]), two(a[2])),
            DaysHoursMinutesSeconds => format!("{} {}:{}:{}", abs(a[0]), two(a[1]), two(a[2]), two(a[3])),
            HoursMinutes => format!("{}:{}", abs(a[0]), two(a[1])),
            HoursMinutesSeconds => format!("{}:{}:{}", abs(a[0]), two(a[1]), two(a[2])),
            MinutesSeconds => format!("{}:{}", abs(a[0]), two(a[1])),
        };
        let qual = iv::QUALIFIER_NAMES[self.qualifier() as usize];
        format!("INTERVAL '{sign}{body}' {qual}")
    }

    /// The text with the precisions that let 18 leading digits and 9 fraction digits through.
    fn sql(self, a: &[i64], plain: bool) -> String {
        let t = self.text(a, plain);
        let qual = iv::QUALIFIER_NAMES[self.qualifier() as usize];
        let head = t.strip_suffix(qual).unwrap();
        let q = match self.qualifier() {
            iv::SECOND => "SECOND(18, 9)".to_string(),
            q => {
                let name = iv::QUALIFIER_NAMES[q as usize];
                match name.split_once(" TO ") {
                    None => format!("{name}(18)"),
                    Some((from, to)) => {
                        let to = if to == "SECOND" { "SECOND(9)" } else { to };
                        format!("{from}(18) TO {to}")
                    }
                }
            }
        };
        format!("SELECT {head}{q}")
    }
}

/// A good case's expected fields, as upstream asserts them: `(EXTRACT field, value)`.
fn expected_fields(of: Of, a: &[i64]) -> Vec<(&'static str, i64)> {
    match of {
        Years => vec![("YEAR", a[0])],
        Months => vec![("MONTH", a[0])],
        Days => vec![("DAY", a[0])],
        Hours => vec![("HOUR", a[0])],
        Minutes => vec![("MINUTE", a[0])],
        Seconds => vec![("SECOND", a[0])],
        Seconds2 => vec![("SECOND", a[0]), ("NANOSECOND", a[1])],
        Nanos => vec![("SECOND", a[0] / NPS), ("NANOSECOND", a[0] % NPS)],
        YearsMonths => vec![("YEAR", a[0]), ("MONTH", a[1])],
        DaysHours => vec![("DAY", a[0]), ("HOUR", a[1])],
        DaysHoursMinutes => vec![("DAY", a[0]), ("HOUR", a[1]), ("MINUTE", a[2])],
        DaysHoursMinutesSeconds => {
            vec![("DAY", a[0]), ("HOUR", a[1]), ("MINUTE", a[2]), ("SECOND", a[3]), ("NANOSECOND", 0)]
        }
        HoursMinutes => vec![("HOUR", a[0]), ("MINUTE", a[1])],
        HoursMinutesSeconds => vec![("HOUR", a[0]), ("MINUTE", a[1]), ("SECOND", a[2]), ("NANOSECOND", 0)],
        MinutesSeconds => vec![("MINUTE", a[0]), ("SECOND", a[1]), ("NANOSECOND", 0)],
    }
}

fn connect() -> JdbcConnection {
    JdbcConnection::connect("jdbc:h2:mem:test_interval", "", "").unwrap()
}

fn query(conn: &JdbcConnection, sql: &str) -> Result<String, String> {
    let mut st = conn.create_statement();
    match st.execute_query(sql) {
        Ok(rs) => Ok(rs.get_string(0, 0).unwrap_or_else(|| "NULL".into())),
        Err(e) => Err(format!("{} {}", e.error_code, e.message())),
    }
}

fn dump(line: &str) {
    if let Ok(path) = std::env::var("H2RS_DUMP_INTERVAL") {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        f.write_all(format!("{line}\n").as_bytes()).unwrap(); // one write: the tests run in parallel
    }
}

fn good(conn: &JdbcConnection, of: Of, a: &[i64]) {
    let what = format!("{}({a:?})", of.name());
    let expected = of.text(a, false);
    dump(&format!("{}|{}|{}", of.name(), a.iter().map(i64::to_string).collect::<Vec<_>>().join(","), expected));
    let (q, negative, leading, remaining) =
        of.mirror(a).unwrap_or_else(|| panic!("{what}: Interval rejected a good case"));
    let v = iv::from(q, negative, leading, remaining).unwrap_or_else(|e| panic!("{what}: {}", e.message()));
    let (q, negative, leading, remaining) = iv::fields(&v).unwrap();
    // toString()
    assert_eq!(iv::format(q, negative, leading, remaining), expected, "{what}: toString");
    // the getters
    let (years, months, days, hours, minutes) = (
        iv::years(q, negative, leading, remaining),
        iv::months(q, negative, leading, remaining),
        iv::days(q, negative, leading, remaining),
        iv::hours(q, negative, leading, remaining),
        iv::minutes(q, negative, leading, remaining),
    );
    for (field, value) in expected_fields(of, a) {
        match field {
            "YEAR" => assert_eq!(years, value, "{what}: getYears"),
            "MONTH" => assert_eq!(months, value, "{what}: getMonths"),
            "DAY" => assert_eq!(days, value, "{what}: getDays"),
            "HOUR" => assert_eq!(hours, value, "{what}: getHours"),
            "MINUTE" => assert_eq!(minutes, value, "{what}: getMinutes"),
            _ => {}
        }
    }
    let seconds_arg = if of == Nanos { a[0] / NPS } else { a[0] };
    if matches!(of, Seconds | Seconds2 | Nanos) && seconds_arg.abs() < 9_000_000_000 {
        // getSecondsAndNanos
        let want = match of {
            Seconds => a[0] * NPS,
            Seconds2 => a[0] * NPS + a[1],
            _ => a[0],
        };
        assert_eq!(iv::nanos(q, negative, leading, remaining), want, "{what}: getSecondsAndNanos");
    }
    if matches!(of, DaysHoursMinutesSeconds | HoursMinutesSeconds | MinutesSeconds) {
        let secs = *a.last().unwrap();
        assert_eq!(iv::nanos(q, negative, leading, remaining) / NPS % 60, secs.signum() * (secs.abs() % 60), "{what}");
    }
    // SQL: the literal reads back as the same text, and EXTRACT gives the same fields
    let lit = of.sql(a, false);
    assert_eq!(query(conn, &lit), Ok(expected.clone()), "{lit}");
    let source = lit.strip_prefix("SELECT ").unwrap();
    for (field, value) in expected_fields(of, a) {
        // EXTRACT answers an INTEGER: H2 narrows the long fields (the jar answers -1486618625 for 999999999999999999)
        let want = if (field == "SECOND" || field == "NANOSECOND") && matches!(of, Seconds | Seconds2) {
            // IntervalUtils.nanosFromInterval: seconds * 1e9 + nanos in wrapping long arithmetic, then / 1e9 or % 1e9
            // (the jar answers 1659035765 and -444486145 for 999999999999999999.999999999)
            let r = a.get(1).map_or(0, |n| n.abs());
            let nanos = a[0].abs().wrapping_mul(NPS).wrapping_add(r);
            let nanos = if a.iter().any(|&v| v < 0) { nanos.wrapping_neg() } else { nanos };
            (if field == "SECOND" { nanos / NPS } else { nanos % NPS }) as i32
        } else {
            value as i32
        };
        let got = query(conn, &format!("SELECT EXTRACT({field} FROM {source})"));
        assert_eq!(got, Ok(want.to_string()), "{what}: EXTRACT({field} FROM {source})");
    }
}

fn bad(conn: &JdbcConnection, of: Of, a: &[i64]) {
    let what = format!("{}({a:?})", of.name());
    dump(&format!("{}|{}|ERR", of.name(), a.iter().map(i64::to_string).collect::<Vec<_>>().join(",")));
    let rejected = match of.mirror(a) {
        None => true,
        Some((q, n, l, r)) => iv::from(q, n, l, r).is_err(),
    };
    assert!(rejected, "{what}: IllegalArgumentException expected");
    // the same fields as a literal: an error in SQL too, when the fields can be written as one
    let one_sign = a.iter().all(|&v| v >= 0) || a.iter().all(|&v| v <= 0);
    // `Long.MIN_VALUE` as a literal wraps to 0 in H2's parser (the jar answers `INTERVAL '0' YEAR`, and h2-rs the same):
    // it is no error in SQL, so that digit string is not a bad SQL case.
    // nanos of 10^9 and more cannot be written as a fraction of a second: '0.1000000000' is not 10^9 nanoseconds
    let writable = !(of == Seconds2 && a[1].unsigned_abs() >= NPS as u64);
    if one_sign && writable && !a.contains(&i64::MIN) {
        let lit = of.sql(a, true);
        let r = query(conn, &lit);
        assert!(r.is_err(), "{what}: SQL accepted {lit}: {r:?}");
    }
}

#[test]
fn test_of_years() {
    let c = connect();
    for v in [0, 100, -100, MAX, MIN] {
        good(&c, Years, &[v]);
    }
    for v in [MAX + 1, MIN - 1, i64::MAX, i64::MIN] {
        bad(&c, Years, &[v]);
    }
}

#[test]
fn test_of_months() {
    let c = connect();
    for v in [0, 100, -100, MAX, MIN] {
        good(&c, Months, &[v]);
    }
    for v in [MAX + 1, MIN - 1, i64::MAX, i64::MIN] {
        bad(&c, Months, &[v]);
    }
}

#[test]
fn test_of_days() {
    let c = connect();
    for v in [0, 100, -100, MAX, MIN] {
        good(&c, Days, &[v]);
    }
    for v in [MAX + 1, MIN - 1, i64::MAX, i64::MIN] {
        bad(&c, Days, &[v]);
    }
}

#[test]
fn test_of_hours() {
    let c = connect();
    for v in [0, 100, -100, MAX, MIN] {
        good(&c, Hours, &[v]);
    }
    for v in [MAX + 1, MIN - 1, i64::MAX, i64::MIN] {
        bad(&c, Hours, &[v]);
    }
}

#[test]
fn test_of_minutes() {
    let c = connect();
    for v in [0, 100, -100, MAX, MIN] {
        good(&c, Minutes, &[v]);
    }
    for v in [MAX + 1, MIN - 1, i64::MAX, i64::MIN] {
        bad(&c, Minutes, &[v]);
    }
}

#[test]
fn test_of_seconds() {
    let c = connect();
    for v in [0, 100, -100, MAX, MIN] {
        good(&c, Seconds, &[v]);
    }
    for v in [MAX + 1, MIN - 1, i64::MAX, i64::MIN] {
        bad(&c, Seconds, &[v]);
    }
}

#[test]
fn test_of_seconds2() {
    let c = connect();
    for a in [[0, 0], [0, -2], [100, 5], [-100, -1], [MAX, 999_999_999], [MIN, -999_999_999]] {
        good(&c, Seconds2, &a);
    }
    let i32max = i32::MAX as i64;
    let i32min = i32::MIN as i64;
    for a in [
        [0, 1_000_000_000],
        [0, -1_000_000_000],
        [MAX + 1, 0],
        [MIN - 1, 0],
        [i64::MAX, 0],
        [i64::MIN, 0],
        [0, i32max],
        [0, i32min],
    ] {
        bad(&c, Seconds2, &a);
    }
}

#[test]
fn test_of_nanos() {
    let c = connect();
    for v in [0, 100, -100, i64::MAX, i64::MIN] {
        good(&c, Nanos, &[v]);
    }
}

#[test]
fn test_of_years_months() {
    let c = connect();
    for a in [[0, 0], [0, -2], [100, 5], [-100, -1], [MAX, 11], [MIN, -11]] {
        good(&c, YearsMonths, &a);
    }
    for a in [
        [0, 12],
        [0, -12],
        [MAX + 1, 0],
        [MIN - 1, 0],
        [i64::MAX, 0],
        [i64::MIN, 0],
        [0, i32::MAX as i64],
        [0, i32::MIN as i64],
    ] {
        bad(&c, YearsMonths, &a);
    }
}

#[test]
fn test_of_days_hours() {
    let c = connect();
    for a in [[0, 0], [0, -2], [100, 5], [-100, -1], [MAX, 23], [MIN, -23]] {
        good(&c, DaysHours, &a);
    }
    for a in [
        [0, 24],
        [0, -24],
        [MAX + 1, 0],
        [MIN - 1, 0],
        [i64::MAX, 0],
        [i64::MIN, 0],
        [0, i32::MAX as i64],
        [0, i32::MIN as i64],
    ] {
        bad(&c, DaysHours, &a);
    }
}

#[test]
fn test_of_days_hours_minutes() {
    let c = connect();
    for a in [[0, 0, 0], [0, -2, 0], [0, 0, -2], [100, 5, 3], [-100, -1, -3], [MAX, 23, 59], [MIN, -23, -59]] {
        good(&c, DaysHoursMinutes, &a);
    }
    let (imax, imin) = (i32::MAX as i64, i32::MIN as i64);
    for a in [
        [0, 24, 0],
        [0, -24, 0],
        [0, 0, 60],
        [0, 0, -60],
        [MAX + 1, 0, 0],
        [MIN - 1, 0, 0],
        [i64::MAX, 0, 0],
        [i64::MIN, 0, 0],
        [0, imax, 0],
        [0, imin, 0],
        [0, 0, imax],
        [0, 0, imin],
    ] {
        bad(&c, DaysHoursMinutes, &a);
    }
}

#[test]
fn test_of_days_hours_minutes_seconds() {
    let c = connect();
    for a in [
        [0, 0, 0, 0],
        [0, -2, 0, 0],
        [0, 0, -2, 0],
        [0, 0, 0, -2],
        [100, 5, 3, 4],
        [-100, -1, -3, -4],
        [MAX, 23, 59, 59],
        [MIN, -23, -59, -59],
    ] {
        good(&c, DaysHoursMinutesSeconds, &a);
    }
    let (imax, imin) = (i32::MAX as i64, i32::MIN as i64);
    for a in [
        [0, 24, 0, 0],
        [0, -24, 0, 0],
        [0, 0, 60, 0],
        [0, 0, -60, 0],
        [0, 0, 0, 60],
        [0, 0, 0, -60],
        [MAX + 1, 0, 0, 0],
        [MIN - 1, 0, 0, 0],
        [i64::MAX, 0, 0, 0],
        [i64::MIN, 0, 0, 0],
        [0, imax, 0, 0],
        [0, imin, 0, 0],
        [0, 0, imax, 0],
        [0, 0, imin, 0],
        [0, 0, 0, imax],
        [0, 0, 0, imin],
    ] {
        bad(&c, DaysHoursMinutesSeconds, &a);
    }
}

#[test]
fn test_of_hours_minutes() {
    let c = connect();
    for a in [[0, 0], [0, -2], [100, 5], [-100, -1], [MAX, 59], [MIN, -59]] {
        good(&c, HoursMinutes, &a);
    }
    for a in [
        [0, 60],
        [0, -60],
        [MAX + 1, 0],
        [MIN - 1, 0],
        [i64::MAX, 0],
        [i64::MIN, 0],
        [0, i32::MAX as i64],
        [0, i32::MIN as i64],
    ] {
        bad(&c, HoursMinutes, &a);
    }
}

#[test]
fn test_of_hours_minutes_seconds() {
    let c = connect();
    for a in [[0, 0, 0], [0, -2, 0], [0, 0, -2], [100, 5, 3], [-100, -1, -3], [MAX, 59, 59], [MIN, -59, -59]] {
        good(&c, HoursMinutesSeconds, &a);
    }
    let (imax, imin) = (i32::MAX as i64, i32::MIN as i64);
    for a in [
        [0, 60, 0],
        [0, -60, 0],
        [0, 0, 60],
        [0, 0, -60],
        [MAX + 1, 0, 0],
        [MIN - 1, 0, 0],
        [i64::MAX, 0, 0],
        [i64::MIN, 0, 0],
        [0, imax, 0],
        [0, imin, 0],
        [0, 0, imax],
        [0, 0, imin],
    ] {
        bad(&c, HoursMinutesSeconds, &a);
    }
}

#[test]
fn test_of_minutes_seconds() {
    let c = connect();
    for a in [[0, 0], [0, -2], [100, 5], [-100, -1], [MAX, 59], [MIN, -59]] {
        good(&c, MinutesSeconds, &a);
    }
    for a in [
        [0, 60],
        [0, -60],
        [MAX + 1, 0],
        [MIN - 1, 0],
        [i64::MAX, 0],
        [i64::MIN, 0],
        [0, i32::MAX as i64],
        [0, i32::MIN as i64],
    ] {
        bad(&c, MinutesSeconds, &a);
    }
}
