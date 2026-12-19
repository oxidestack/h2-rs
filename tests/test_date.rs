//! `TestDate` (H2 2.3.230 `org.h2.test.unit.TestDate`), ported. Upstream builds `ValueDate`, `ValueTime`,
//! `ValueTimestamp` objects with `parse` and `fromDateValue` and calls `DateTimeUtils` on them, in the test's own
//! JVM. Each assertion that SQL can reach is here a statement over the same inputs with upstream's expected values
//! (checked on tools/h2-2.3.230.jar with scratch Java probes of the same SQL):
//!
//! - `testValueDate`, `testValueTime`, `testValueTimestamp`: strings, errors (22007), comparison, the literal's
//!   precision, display size and scale, the scale casts; `Value.add/subtract/multiply/divide` as the SQL operators
//!   (`TIMESTAMP - TIME` of a time-of-day is `- INTERVAL ... HOUR TO SECOND`, which is what the Value method does);
//! - `testValueTimestampWithTimezone`: the 2688 round trips through `CAST`;
//! - `testValidDate`: every year in -2000..3000 and every month and day in 1..=12 x 1..=35 (the calendar's own answer
//!   is the proleptic Gregorian rule), valid ones through `DATE` casts and invalid ones as the 22007 error;
//! - `testAbsoluteDay`: the absolute day, the year/month/day fields and the next and previous day of every valid date;
//! - `testDateTimeUtils`: `-999-08-07 13:14:15.16` and `19999-08-07 13:14:15.16` in a `GMT+01` session.
//!
//! Out, with the reason in tests/upstream-methods.txt: `testCalculateLocalMillis` (`java.sql.Date` conversion over every
//! JDK time zone; it only prints) and the `java.sql.*` / hash code / `Value.clearCache` / `getTraceSQL` assertions
//! inside the methods above, which have no SQL form.

use h2database::jdbc::{JdbcConnection, JdbcResultSet};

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

const INVALID_DATETIME_CONSTANT_2: i32 = 22007;

#[test]
fn test_value_date() {
    let c = connect("td_date");
    assert_eq!(one(&c, "SELECT DATE '2000-01-01'"), "2000-01-01");
    // ValueDate.fromDateValue(0) is "0000-00-00", which no literal can be: SQL rejects it.
    assert_eq!(error_code(&c, "SELECT DATE '0000-00-00'"), INVALID_DATETIME_CONSTANT_2);
    assert_eq!(one(&c, "SELECT DATE '9999-12-31'"), "9999-12-31");
    assert_eq!(one(&c, "SELECT DATE '-9999-12-31'"), "-9999-12-31");
    assert_eq!(one(&c, "SELECT DATE '2001-01-01'"), "2001-01-01");
    let r = rs(&c, "SELECT DATE '2001-01-01'");
    assert_eq!(r.columns()[0].1, "DATE");
    let t = r.type_info(0);
    // for DATE, TIME and TIMESTAMP H2's display size is the precision (the jar answered 10, 18 and 29 for both)
    assert_eq!(r.get_column_display_size(0), 10);
    assert_eq!(t.get_precision(), "2001-01-01".len() as i64); // ValueDate.PRECISION
    assert_eq!(one(&c, "SELECT DATE '2001-01-01' = DATE '2001-01-01'"), "TRUE");
    assert_eq!(one(&c, "SELECT DATE '2001-01-01' < DATE '2002-02-02'"), "TRUE");
    assert_eq!(one(&c, "SELECT DATE '2002-02-02' > DATE '2001-01-01'"), "TRUE");
    assert_eq!(one(&c, "SELECT DATE '2001-01-01' = DATE '2002-02-02'"), "FALSE");
    assert_eq!(
        one(&c, "SELECT DATE '2001-01-01' = DATE '2001-01-01' AND DATE '2001-01-01' <= DATE '2001-01-01'"),
        "TRUE"
    );
}

#[test]
fn test_value_time() {
    let c = connect("td_time");
    assert_eq!(one(&c, "SELECT TIME '10:20:30'"), "10:20:30");
    assert_eq!(one(&c, "SELECT TIME '00:00:00'"), "00:00:00");
    assert_eq!(one(&c, "SELECT TIME '23:59:59'"), "23:59:59");
    assert_eq!(one(&c, "SELECT TIME '11:22:33.444555666'"), "11:22:33.444555666");
    assert_eq!(error_code(&c, "SELECT TIME '-00:00:00.000000001'"), INVALID_DATETIME_CONSTANT_2);
    assert_eq!(error_code(&c, "SELECT TIME '24:00:00'"), INVALID_DATETIME_CONSTANT_2);
    assert_eq!(one(&c, "SELECT TIME '11:11:11' * 0.5"), "05:35:35.5");
    assert_eq!(one(&c, "SELECT TIME '11:11:11' / 0.5"), "22:22:22");
    let r = rs(&c, "SELECT TIME '11:11:11'");
    assert_eq!(r.columns()[0].1, "TIME");
    // Literals return maximum precision.
    let t = r.type_info(0);
    assert_eq!(t.get_precision(), 18);
    assert_eq!(r.get_column_display_size(0), 18);
    assert_eq!(one(&c, "SELECT TIME '11:11:11' = TIME '11:11:11'"), "TRUE");
    assert_eq!(one(&c, "SELECT TIME '11:11:11' = TIME '22:22:22'"), "FALSE");
    assert_eq!(one(&c, "SELECT TIME '11:11:11' < TIME '22:22:22'"), "TRUE");
    assert_eq!(one(&c, "SELECT TIME '22:22:22' > TIME '11:11:11'"), "TRUE");
}

#[test]
fn test_value_timestamp_with_timezone() {
    let c = connect("td_tstz");
    let mut stat = c.create_statement();
    for m in 1..=12 {
        for d in 1..=28 {
            for h in 0..=23 {
                let s = format!("2011-{m:02}-{d:02} {h:02}:00:00");
                let sql = format!("SELECT CAST('{s}Z' AS TIMESTAMP)");
                let first = stat.execute_query(&sql).unwrap().get_string(0, 0).unwrap();
                let again = stat.execute_query(&format!("SELECT CAST('{first}' AS TIMESTAMP)")).unwrap();
                assert_eq!(again.get_string(0, 0).unwrap(), first, "{s}");
            }
        }
    }
}

#[test]
fn test_value_timestamp() {
    let c = connect("td_ts");
    assert_eq!(one(&c, "SELECT TIMESTAMP '2001-02-03 04:05:06'"), "2001-02-03 04:05:06");
    assert_eq!(one(&c, "SELECT TIMESTAMP '2001-02-03 04:05:06.001002003'"), "2001-02-03 04:05:06.001002003");
    assert_eq!(one(&c, "SELECT TIMESTAMP '9999-12-31 23:59:59'"), "9999-12-31 23:59:59");
    assert_eq!(error_code(&c, "SELECT TIMESTAMP '0000-00-00 00:00:00'"), INVALID_DATETIME_CONSTANT_2);
    assert_eq!(one(&c, "SELECT TIMESTAMP '2001-01-01 01:01:01.111'"), "2001-01-01 01:01:01.111");
    let r = rs(&c, "SELECT TIMESTAMP '2001-01-01 01:01:01.111'");
    assert_eq!(r.columns()[0].1, "TIMESTAMP");
    // Literals return maximum precision.
    let t = r.type_info(0);
    assert_eq!(t.get_precision(), 29);
    assert_eq!(r.get_column_display_size(0), 29);
    assert_eq!(t.get_scale(), 9);
    assert_eq!(one(&c, "SELECT TIMESTAMP '2001-01-01 01:01:01.111' = TIMESTAMP '2001-01-01 01:01:01.111'"), "TRUE");
    assert_eq!(one(&c, "SELECT TIMESTAMP '2001-01-01 01:01:01.111' = TIMESTAMP '2002-02-02 02:02:02.222'"), "FALSE");
    assert_eq!(one(&c, "SELECT TIMESTAMP '2001-01-01 01:01:01.111' < TIMESTAMP '2002-02-02 02:02:02.222'"), "TRUE");
    assert_eq!(one(&c, "SELECT TIMESTAMP '2002-02-02 02:02:02.222' > TIMESTAMP '2001-01-01 01:01:01.111'"), "TRUE");

    let nine = "2001-01-01 01:01:01.123456789";
    assert_eq!(one(&c, &format!("SELECT TIMESTAMP '{nine}'")), nine);
    for (scale, expected) in [
        (9, "2001-01-01 01:01:01.123456789"),
        (8, "2001-01-01 01:01:01.12345679"),
        (7, "2001-01-01 01:01:01.1234568"),
        (6, "2001-01-01 01:01:01.123457"),
        (5, "2001-01-01 01:01:01.12346"),
        (4, "2001-01-01 01:01:01.1235"),
        (3, "2001-01-01 01:01:01.123"),
        (2, "2001-01-01 01:01:01.12"),
        (1, "2001-01-01 01:01:01.1"),
        (0, "2001-01-01 01:01:01"),
    ] {
        assert_eq!(one(&c, &format!("SELECT CAST(TIMESTAMP '{nine}' AS TIMESTAMP({scale}))")), expected);
    }
    assert_eq!(
        one(&c, "SELECT CAST(TIMESTAMP '-2001-01-01 01:01:01.123456789' AS TIMESTAMP(6))"),
        "-2001-01-01 01:01:01.123457"
    );
    // "classes do not match": a TIMESTAMP and a DATE are different Value objects, SQL compares them by value.
    assert_eq!(one(&c, "SELECT TIMESTAMP '2001-01-01' = DATE '2001-01-01'"), "TRUE");

    // Value.add / subtract of the time of day.
    assert_eq!(one(&c, "SELECT TIMESTAMP '2001-01-01' + INTERVAL '01:01:01' HOUR TO SECOND"), "2001-01-01 01:01:01");
    assert_eq!(
        one(&c, "SELECT TIMESTAMP '1010-10-10 10:10:10' - INTERVAL '10:10:10' HOUR TO SECOND"),
        "1010-10-10 00:00:00"
    );
    assert_eq!(one(&c, "SELECT TIMESTAMP '-2001-01-01' + INTERVAL '01:01:01' HOUR TO SECOND"), "-2001-01-01 01:01:01");
    assert_eq!(
        one(&c, "SELECT TIMESTAMP '-1010-10-10 10:10:10' - INTERVAL '10:10:10' HOUR TO SECOND"),
        "-1010-10-10 00:00:00"
    );
    assert_eq!(one(&c, "SELECT DATEDIFF(DAY, DATE '1970-01-01', TIMESTAMP '1970-01-01')"), "0");

    // The epoch as parsed with a zone, in a UTC session (upstream: Timestamp.getTime() == 0 in any zone).
    c.create_statement().execute("SET TIME ZONE 'UTC'").unwrap();
    for text in [
        "1970-01-01 00:00:00.000 UTC",
        "+1970-01-01T00:00:00.000Z",
        "1970-01-01T00:00:00.000+00:00",
        "1970-01-01T00:00:00.000-00:00",
    ] {
        assert_eq!(one(&c, &format!("SELECT CAST('{text}' AS TIMESTAMP)")), "1970-01-01 00:00:00", "{text}");
    }
    assert_eq!(error_code(&c, "SELECT TIMESTAMP '1970-01-01 00:00:00.000 ABC'"), INVALID_DATETIME_CONSTANT_2);
    assert_eq!(error_code(&c, "SELECT TIMESTAMP '1970-01-01T00:00:00.000+ABC'"), INVALID_DATETIME_CONSTANT_2);
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

fn date_text(y: i64, m: i64, d: i64) -> String {
    format!("{}{:04}-{m:02}-{d:02}", if y < 0 { "-" } else { "" }, y.abs())
}

#[test]
fn test_valid_date() {
    let c = connect("td_valid");
    let mut stat = c.create_statement();
    for y in -2000..3000 {
        for m in 1..=12 {
            for d in (days_in_month(y, m) + 1)..=35 {
                let literal = date_text(y, m, d);
                match stat.execute_query(&format!("SELECT DATE '{literal}'")) {
                    Ok(_) => panic!("{literal}: expected a 22007 error (the calendar rejects it)"),
                    Err(e) => assert_eq!(e.error_code, INVALID_DATETIME_CONSTANT_2, "{literal}"),
                }
            }
        }
        // Months 0, 13 and 14 and day 0 are not valid in any year (negative ones are not literals).
        for (m, d) in [(0, 1), (13, 1), (14, 1), (1, 0), (12, 0)] {
            let literal = date_text(y, m, d);
            match stat.execute_query(&format!("SELECT DATE '{literal}'")) {
                Ok(_) => panic!("{literal}: expected a 22007 error"),
                Err(e) => assert_eq!(e.error_code, INVALID_DATETIME_CONSTANT_2, "{literal}"),
            }
        }
    }
}

/// The SQL form of every valid (year, month, day) of `years`: the date from its text, its absolute day, its fields,
/// the next and previous day.
fn valid_dates(c: &JdbcConnection, from: i64, to: i64) -> JdbcResultSet {
    rs(
        c,
        &format!(
            "SELECT Y, M, D, S, CAST(S AS DATE), DATEDIFF(DAY, DATE '1970-01-01', CAST(S AS DATE)), \
             EXTRACT(YEAR FROM CAST(S AS DATE)), EXTRACT(MONTH FROM CAST(S AS DATE)), \
             EXTRACT(DAY FROM CAST(S AS DATE)), DATEADD(DAY, 1, CAST(S AS DATE)), \
             DATEADD(DAY, -1, DATEADD(DAY, 1, CAST(S AS DATE))) \
             FROM (SELECT Y, M, D, CASE WHEN Y < 0 THEN '-' ELSE '' END || LPAD(ABS(Y), 4, '0') || '-' || \
                 LPAD(M, 2, '0') || '-' || LPAD(D, 2, '0') S \
               FROM SYSTEM_RANGE({from}, {to}) T1(Y), SYSTEM_RANGE(1, 12) T2(M), SYSTEM_RANGE(1, 31) T3(D) \
               WHERE D <= CASE WHEN M IN (4, 6, 9, 11) THEN 30 WHEN M = 2 THEN \
                 CASE WHEN MOD(Y, 4) = 0 AND (MOD(Y, 100) <> 0 OR MOD(Y, 400) = 0) THEN 29 ELSE 28 END ELSE 31 END) \
             ORDER BY Y, M, D"
        ),
    )
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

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

#[test]
fn test_absolute_day() {
    let c = connect("td_abs");
    let mut next: Option<i64> = None;
    for from in (-2000..3000).step_by(100) {
        let r = valid_dates(&c, from, from + 99);
        for row in 0..r.row_count() {
            let g = |col| r.get_string(row, col).unwrap();
            let (y, m, d): (i64, i64, i64) = (g(0).parse().unwrap(), g(1).parse().unwrap(), g(2).parse().unwrap());
            let text = date_text(y, m, d);
            assert_eq!(g(4), text);
            let abs: i64 = g(5).parse().unwrap();
            // The days run without a gap, from one valid date to the next.
            if let Some(next) = next {
                assert_eq!(abs, next, "{text}");
            }
            assert_eq!(abs, days_from_civil(y, m, d), "{text}");
            if m == 1 && d == 1 {
                assert_eq!(abs, days_from_civil(y, 1, 1), "absoluteDayFromYear({y})");
            }
            next = Some(abs + 1);
            assert_eq!(civil_from_days(abs), (y, m, d), "{text}");
            assert_eq!(g(6), y.to_string(), "{text}");
            assert_eq!(g(7), m.to_string(), "{text}");
            assert_eq!(g(8), d.to_string(), "{text}");
            let (ny, nm, nd) = civil_from_days(abs + 1);
            assert_eq!(g(9), date_text(ny, nm, nd), "next day of {text}");
            assert_eq!(g(10), text, "previous day of the next day of {text}");
        }
    }
    assert!(next.is_some());
}

#[test]
fn test_date_time_utils() {
    let c = connect("td_utils");
    // java.util.TimeZone has no LMT, so upstream runs this with a fixed offset.
    c.create_statement().execute("SET TIME ZONE 'GMT+01'").unwrap();
    let ts1 = "-999-08-07 13:14:15.16";
    let ts2 = "19999-08-07 13:14:15.16";
    assert_eq!(one(&c, &format!("SELECT TIMESTAMP '{ts1}'")), "-0999-08-07 13:14:15.16");
    assert_eq!(one(&c, &format!("SELECT CAST(TIMESTAMP '{ts1}' AS DATE)")), "-0999-08-07");
    assert_eq!(one(&c, &format!("SELECT CAST(TIMESTAMP '{ts1}' AS TIME(9))")), "13:14:15.16");
    assert_eq!(one(&c, &format!("SELECT TIMESTAMP '{ts2}'")), "19999-08-07 13:14:15.16");
    assert_eq!(one(&c, &format!("SELECT CAST(TIMESTAMP '{ts2}' AS DATE)")), "19999-08-07");
    assert_eq!(one(&c, &format!("SELECT CAST(TIMESTAMP '{ts2}' AS TIME(9))")), "13:14:15.16");
}

/// `getColumnDisplaySize` of the date-time types, as tools/h2-2.3.230.jar answers it for the same literals.
#[test]
fn column_display_sizes_are_the_jar_s() {
    let c = connect("td_display_size");
    let r = rs(
        &c,
        "SELECT DATE '2001-01-01', TIME '00:00:00', TIMESTAMP '2001-01-01 00:00:00', \
         TIMESTAMP WITH TIME ZONE '2001-01-01 00:00:00+01', TIME WITH TIME ZONE '00:00:00+01'",
    );
    let sizes: Vec<i32> = (0..5).map(|i| r.get_column_display_size(i)).collect();
    assert_eq!(sizes, [10, 18, 29, 35, 24]);
}
