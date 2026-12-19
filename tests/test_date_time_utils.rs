//! `TestDateTimeUtils` (H2 2.3.230 `org.h2.test.unit.TestDateTimeUtils`), ported. Upstream calls the static methods of
//! `DateTimeUtils` and `IntervalUtils` directly; here every assertion that SQL can reach is a query over the same
//! inputs with upstream's expected values:
//!
//! - `testParseTimeNanosDB2Format`: `TIME` literals with `.` as the separator;
//! - `testDayOfWeek` and `testWeekOfYear`: `DATEADD(DAY, i, DATE '1970-01-01')` against `EXTRACT(DAYOFWEEK | ISODOW |
//!   DAY_OF_YEAR | WEEK | WEEK_YEAR FROM ...)` and `DATEDIFF(DAY, ...)` (the absolute day) for the day ranges upstream
//!   uses. Upstream's expected values come from `java.util.GregorianCalendar`; here from an independent calendar
//!   (Howard Hinnant's civil-from-days) that tools/h2-2.3.230.jar agreed with on every day;
//! - `testConvertScale`: `CAST(... AS TIME(n))` (limit one day) and `CAST(... AS TIMESTAMP(n))` (no limit);
//! - `testParseInterval`: `INTERVAL '...' <qualifier>` literals and how they print back;
//! - `testGetTimeZoneOffset`: the offset of `AT LOCAL` in `Europe/Paris` around 1934-10-06.
//!
//! Out, with the reason in tests/upstream-methods.txt: `testDateValueFromDenormalizedDate` (an internal helper no SQL
//! statement passes arbitrary month and day values to), `testUTC2Value` (`java.sql.Timestamp` and
//! `LegacyDateTimeUtils` in the client JVM).

use h2database::jdbc::JdbcConnection;

fn connect(name: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap()
}

fn query_one(conn: &JdbcConnection, sql: &str) -> Vec<String> {
    let mut stat = conn.create_statement();
    let rs = stat.execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    assert_eq!(rs.row_count(), 1, "{sql}");
    (0..rs.columns().len()).map(|c| rs.get_string(0, c).unwrap_or_else(|| "NULL".into())).collect()
}

#[test]
fn test_parse_time_nanos_db2_format() {
    let conn = connect("tdtu_db2");
    // 3723004000000 ns and 3723000000000 ns, with ':' and with '.' as the separator.
    for (literal, expected) in [
        ("01:02:03.004", "01:02:03.004"),
        ("01.02.03.004", "01:02:03.004"),
        ("01:02:03", "01:02:03"),
        ("01.02.03", "01:02:03"),
    ] {
        let got = query_one(&conn, &format!("SELECT TIME '{literal}'"));
        assert_eq!(got[0], expected, "TIME '{literal}'");
    }
}

/// Days since 1970-01-01 to (year, month, day) in the proleptic Gregorian calendar (year 0 = 1 BC, as H2).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn date_string(y: i64, m: i64, d: i64) -> String {
    format!("{}{:04}-{m:02}-{d:02}", if y < 0 { "-" } else { "" }, y.abs())
}

/// Day of the week, Sunday = 1 (`Calendar.DAY_OF_WEEK`); 1970-01-01 was a Thursday.
fn sunday_dow(days: i64) -> i64 {
    (days + 4).rem_euclid(7) + 1
}

/// Week of the year and week year with weeks starting on Sunday and week 1 holding January 1st (`Calendar` of
/// `Locale.US`, which is what H2's `WEEK` and `WEEK_YEAR` use).
fn week_of_year(days: i64, year: i64) -> (i64, i64) {
    let week1_start = |y: i64| {
        let jan1 = days_from_civil(y, 1, 1);
        jan1 - (sunday_dow(jan1) - 1)
    };
    let week_year = if days >= week1_start(year + 1) {
        year + 1
    } else if days < week1_start(year) {
        year - 1
    } else {
        year
    };
    ((days - week1_start(week_year)).div_euclid(7) + 1, week_year)
}

/// Runs `EXTRACT`s over `from..=to` days after 1970-01-01 in chunks and calls `check` on each row.
fn for_days(conn: &JdbcConnection, from: i64, to: i64, fields: &str, mut check: impl FnMut(i64, &[String])) {
    let mut stat = conn.create_statement();
    let mut start = from;
    while start <= to {
        let end = (start + 49_999).min(to);
        let sql = format!(
            "SELECT X, DATEADD(DAY, X, DATE '1970-01-01') D, DATEDIFF(DAY, DATE '1970-01-01', \
             DATEADD(DAY, X, DATE '1970-01-01')) {fields} FROM SYSTEM_RANGE({start}, {end}) ORDER BY X"
        );
        let rs = stat.execute_query(&sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
        assert_eq!(rs.row_count() as i64, end - start + 1);
        for r in 0..rs.row_count() {
            let row: Vec<String> = (0..rs.columns().len()).map(|c| rs.get_string(r, c).unwrap()).collect();
            let i: i64 = row[0].parse().unwrap();
            assert_eq!(i, start + r as i64);
            check(i, &row);
        }
        start = end + 1;
    }
}

#[test]
fn test_day_of_week() {
    let conn = connect("tdtu_dow");
    for_days(
        &conn,
        -1_000_000,
        1_000_000,
        ", EXTRACT(DAYOFWEEK FROM DATEADD(DAY, X, DATE '1970-01-01')), \
        EXTRACT(ISODOW FROM DATEADD(DAY, X, DATE '1970-01-01')), \
        EXTRACT(WEEK FROM DATEADD(DAY, X, DATE '1970-01-01'))",
        |i, row| {
            let (y, m, d) = civil_from_days(i);
            assert_eq!(row[1], date_string(y, m, d), "date of day {i}");
            assert_eq!(row[2], i.to_string(), "absolute day of {}", row[1]);
            let dow = sunday_dow(i);
            assert_eq!(row[3], dow.to_string(), "DAYOFWEEK of {}", row[1]);
            assert_eq!(row[4], ((dow + 5) % 7 + 1).to_string(), "ISODOW of {}", row[1]);
            assert_eq!(row[5], week_of_year(i, y).0.to_string(), "WEEK of {}", row[1]);
        },
    );
}

#[test]
fn test_week_of_year() {
    // Upstream loops over every first day of the week and minimal days; SQL has only the default locale's, and
    // that is what is checked (the other 48 combinations are out, see tests/upstream-methods.txt).
    let conn = connect("tdtu_week");
    for_days(
        &conn,
        0,
        149_999,
        ", EXTRACT(DAY_OF_YEAR FROM DATEADD(DAY, X, DATE '1970-01-01')), \
        EXTRACT(WEEK FROM DATEADD(DAY, X, DATE '1970-01-01')), \
        EXTRACT(WEEK_YEAR FROM DATEADD(DAY, X, DATE '1970-01-01'))",
        |i, row| {
            let (y, _, _) = civil_from_days(i);
            let doy = i - days_from_civil(y, 1, 1) + 1;
            let (week, week_year) = week_of_year(i, y);
            assert_eq!(row[3], doy.to_string(), "DAY_OF_YEAR of {}", row[1]);
            assert_eq!(row[4], week.to_string(), "WEEK of {}", row[1]);
            assert_eq!(row[5], week_year.to_string(), "WEEK_YEAR of {}", row[1]);
        },
    );
}

fn time_string(nanos: i64, day: Option<&str>) -> String {
    let (carry, nanos) = (nanos.div_euclid(86_400_000_000_000), nanos.rem_euclid(86_400_000_000_000));
    let (s, ns) = (nanos / 1_000_000_000, nanos % 1_000_000_000);
    let mut t = format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60);
    if ns != 0 {
        t.push_str(format!(".{ns:09}").trim_end_matches('0'));
    }
    match day {
        Some(day) => {
            assert!(carry <= 1);
            format!("{} {t}", if carry == 0 { day } else { "2000-01-02" })
        }
        None => {
            assert_eq!(carry, 0);
            t
        }
    }
}

/// `DateTimeUtils.convertScale(nanos, scale, max)`, one assertion of upstream. The limit `Long.MAX_VALUE` is a value
/// that may carry into the next day (`TIMESTAMP`), `NANOS_PER_DAY` one that must stay within the day (`TIME`).
fn convert_scale(conn: &JdbcConnection, nanos: i64, scale: u32, expected: i64, limit_day: bool) {
    let literal_nanos = time_string(nanos, None);
    let sql = if limit_day {
        format!("SELECT CAST(TIME '{literal_nanos}' AS TIME({scale}))")
    } else {
        format!("SELECT CAST(TIMESTAMP '2000-01-01 {literal_nanos}' AS TIMESTAMP({scale}))")
    };
    let want = time_string(expected, if limit_day { None } else { Some("2000-01-01") });
    assert_eq!(
        query_one(conn, &sql)[0],
        want,
        "convertScale({nanos}, {scale}, {}): {sql}",
        if limit_day { "NANOS_PER_DAY" } else { "Long.MAX_VALUE" }
    );
}

#[test]
fn test_convert_scale() {
    let conn = connect("tdtu_scale");
    // (nanos, scale, expected), all with the limit Long.MAX_VALUE as upstream's first 22 assertions.
    let max: &[(i64, u32, i64)] = &[
        (555_555_555_555, 9, 555_555_555_555),
        (555_555_555_554, 8, 555_555_555_550),
        (555_555_555_549, 7, 555_555_555_500),
        (555_555_555_499, 6, 555_555_555_000),
        (555_555_554_999, 5, 555_555_550_000),
        (555_555_549_999, 4, 555_555_500_000),
        (555_555_499_999, 3, 555_555_000_000),
        (555_554_999_999, 2, 555_550_000_000),
        (555_549_999_999, 1, 555_500_000_000),
        (555_499_999_999, 0, 555_000_000_000),
        (555_555_555_555, 9, 555_555_555_555),
        (555_555_555_555, 8, 555_555_555_560),
        (555_555_555_550, 7, 555_555_555_600),
        (555_555_555_500, 6, 555_555_556_000),
        (555_555_555_000, 5, 555_555_560_000),
        (555_555_550_000, 4, 555_555_600_000),
        (555_555_500_000, 3, 555_556_000_000),
        (555_555_000_000, 2, 555_560_000_000),
        (555_550_000_000, 1, 555_600_000_000),
        (555_500_000_000, 0, 556_000_000_000),
        (100_999_999_999, 9, 100_999_999_999),
        (86_399_999_999_999, 9, 86_399_999_999_999),
    ];
    for &(nanos, scale, expected) in max {
        convert_scale(&conn, nanos, scale, expected, false);
    }
    const DAY: i64 = 86_400_000_000_000;
    convert_scale(&conn, 100_999_999_999, 9, 100_999_999_999, true);
    for i in (0..=8).rev() {
        convert_scale(&conn, 100_999_999_999, i, 101_000_000_000, false);
        convert_scale(&conn, 100_999_999_999, i, 101_000_000_000, true);
        convert_scale(&conn, 86_399_999_999_999, i, DAY, false);
    }
    let day_limited: &[(u32, i64)] = &[
        (9, 86_399_999_999_999),
        (8, 86_399_999_999_990),
        (7, 86_399_999_999_900),
        (6, 86_399_999_999_000),
        (5, 86_399_999_990_000),
        (4, 86_399_999_900_000),
        (3, 86_399_999_000_000),
        (2, 86_399_990_000_000),
        (1, 86_399_900_000_000),
        (0, 86_399_000_000_000),
    ];
    for &(scale, expected) in day_limited {
        convert_scale(&conn, 86_399_999_999_999, scale, expected, true);
    }
}

#[test]
fn test_parse_interval() {
    let conn = connect("tdtu_interval");
    // (qualifier, input, full form it prints as); upstream's testParseInterval calls, each with both signs.
    let simple = ["YEAR", "MONTH", "DAY", "HOUR", "MINUTE", "SECOND"].map(|q| (q, "10", "10"));
    let compound: &[(&str, &str, &str)] = &[
        ("YEAR TO MONTH", "10", "10-0"),
        ("YEAR TO MONTH", "10-11", "10-11"),
        ("DAY TO HOUR", "10", "10 00"),
        ("DAY TO HOUR", "10 11", "10 11"),
        ("DAY TO MINUTE", "10", "10 00:00"),
        ("DAY TO MINUTE", "10 11", "10 11:00"),
        ("DAY TO MINUTE", "10 11:12", "10 11:12"),
        ("DAY TO SECOND", "10 00:00:00", "10 00:00:00"),
        ("DAY TO SECOND", "10 11", "10 11:00:00"),
        ("DAY TO SECOND", "10 11:12", "10 11:12:00"),
        ("DAY TO SECOND", "10 11:12:13", "10 11:12:13"),
        ("DAY TO SECOND", "10 11:12:13.123456789", "10 11:12:13.123456789"),
        ("HOUR TO MINUTE", "10", "10:00"),
        ("HOUR TO MINUTE", "10:11", "10:11"),
        ("HOUR TO SECOND", "10", "10:00:00"),
        ("HOUR TO SECOND", "10:11", "10:11:00"),
        ("HOUR TO SECOND", "10:11:12", "10:11:12"),
        ("HOUR TO SECOND", "10:11:12.123456789", "10:11:12.123456789"),
        ("MINUTE TO SECOND", "10", "10:00"),
        ("MINUTE TO SECOND", "10:11", "10:11"),
        ("MINUTE TO SECOND", "10:11.123456789", "10:11.123456789"),
    ];
    for &(qualifier, s, full) in simple.iter().chain(compound) {
        for sign in ["", "-"] {
            let got = query_one(&conn, &format!("SELECT INTERVAL '{sign}{s}' {qualifier}"));
            assert_eq!(got[0], format!("INTERVAL '{sign}{full}' {qualifier}"), "INTERVAL '{sign}{s}' {qualifier}");
        }
    }
}

#[test]
fn test_get_time_zone_offset() {
    let conn = connect("tdtu_offset");
    let mut stat = conn.create_statement();
    stat.execute("SET TIME ZONE 'Europe/Paris'").unwrap();
    let n: i64 = -1_111_971_600;
    // The offset in seconds is 3600 one second before n and 0 at n and one second after.
    for (instant, offset) in [(n - 1, "+01"), (n, "+00"), (n + 1, "+00")] {
        let rs = stat
            .execute_query(&format!(
                "SELECT (TIMESTAMP WITH TIME ZONE '1970-01-01 00:00:00Z' + INTERVAL '{instant}' SECOND) AT LOCAL"
            ))
            .unwrap();
        let s = rs.get_string(0, 0).unwrap();
        assert!(s.ends_with(offset), "instant {instant}: {s}");
        assert!(s.starts_with("1934-10-06 23:"), "instant {instant}: {s}");
    }
}
