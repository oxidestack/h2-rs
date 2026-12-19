//! `TestDateTimeTemplate` (H2 2.3.230 `org.h2.test.unit.TestDateTimeTemplate`), ported. Upstream calls
//! `DateTimeTemplate.of(template).format(value)` and `.parse(string, type, provider)` with a `CastDataProvider` whose
//! `currentTimestamp()` is fixed; here the same calls on h2-rs's `DateTimeTemplate`, with the fixed timestamp supplied
//! through `date_time::with_provider`. Inputs and expected values are upstream's, verbatim. SQL reaches the same code
//! as `CAST(x AS VARCHAR FORMAT 'template')` and `CAST('string' AS DATE FORMAT 'template')`.

use h2database::engine::mode::Mode;
use h2database::util::date_time::{self as dt, CastProvider};
use h2database::util::date_time_template::DateTimeTemplate;
use h2database::value::Value;
use h2database::value::ops;
use h2database::value::type_info::vt;

/// `new Provider(year, month)`: `currentTimestamp()` is the 15th of that month at 1234567890123 ns, offset -12233 s.
fn provider(year: i64, month: i32) -> CastProvider {
    CastProvider {
        time_zone: dt::default_time_zone(),
        current_timestamp: Some(Value::TimestampTz {
            date_value: dt::date_value_of(year, month, 15),
            time_nanos: 1_234_567_890_123,
            offset_seconds: -12233,
        }),
        mode: Mode::regular(),
        current_schema: "PUBLIC".to_string(),
        command_sql: None,
    }
}

fn date(year: i64, month: i32, day: i32) -> Value {
    Value::Date(dt::date_value_of(year, month, day))
}

fn nanos_of(hour: i64, minute: i64, second: i64, nanos: i64) -> i64 {
    ((hour * 60 + minute) * 60 + second) * 1_000_000_000 + nanos
}

fn time(hour: i64, minute: i64, second: i64, nanos: i64) -> Value {
    Value::Time(nanos_of(hour, minute, second, nanos))
}

fn time_tz(hour: i64, minute: i64, second: i64, nanos: i64, tz_hour: i32, tz_minute: i32, tz_seconds: i32) -> Value {
    Value::TimeTz {
        nanos: nanos_of(hour, minute, second, nanos),
        offset_seconds: (tz_hour * 60 + tz_minute) * 60 + tz_seconds,
    }
}

#[allow(clippy::too_many_arguments)]
fn timestamp(year: i64, month: i32, day: i32, hour: i64, minute: i64, second: i64, nanos: i64) -> Value {
    Value::Timestamp {
        date_value: dt::date_value_of(year, month, day),
        time_nanos: nanos_of(hour, minute, second, nanos),
    }
}

#[allow(clippy::too_many_arguments)]
fn timestamp_tz(
    year: i64,
    month: i32,
    day: i32,
    hour: i64,
    minute: i64,
    second: i64,
    nanos: i64,
    tz_hour: i32,
    tz_minute: i32,
    tz_seconds: i32,
) -> Value {
    Value::TimestampTz {
        date_value: dt::date_value_of(year, month, day),
        time_nanos: nanos_of(hour, minute, second, nanos),
        offset_seconds: (tz_hour * 60 + tz_minute) * 60 + tz_seconds,
    }
}

fn template(t: &str) -> DateTimeTemplate {
    DateTimeTemplate::of(t).unwrap_or_else(|e| panic!("template {t:?}: {}", e.message()))
}

fn format(t: &DateTimeTemplate, value: &Value) -> String {
    t.format(value).unwrap_or_else(|e| panic!("format {value:?}: {}", e.message())).expect("not NULL")
}

fn parse(t: &DateTimeTemplate, s: &str, ty: i32, p: &CastProvider) -> Result<Value, String> {
    dt::with_provider(p.clone(), || t.parse(s, ty)).map_err(|e| e.message())
}

/// `assertEquals(expected, value, template, provider)`.
fn assert_equals(expected: &str, value: &Value, tmpl: &str, p: &CastProvider) {
    let t = template(tmpl);
    assert_eq!(expected, format(&t, value), "format {value:?} with {tmpl:?}");
    assert_eq!(Ok(value.clone()), parse(&t, expected, ops::value_type(value), p), "parse {expected:?} with {tmpl:?}");
}

/// `assertEquals(expectedString, expectedValue, value, template, provider)`.
fn assert_equals2(expected: &str, expected_value: &Value, value: &Value, tmpl: &str, p: &CastProvider) {
    let t = template(tmpl);
    assert_eq!(expected, format(&t, value), "format {value:?} with {tmpl:?}");
    assert_eq!(
        Ok(expected_value.clone()),
        parse(&t, expected, ops::value_type(value), p),
        "parse {expected:?} with {tmpl:?}"
    );
}

/// `assertEqualsAndFail`.
fn assert_equals_and_fail(expected: &str, value: &Value, tmpl: &str, p: &CastProvider) {
    let t = template(tmpl);
    assert_eq!(expected, format(&t, value), "format {value:?} with {tmpl:?}");
    assert!(
        parse(&t, expected, ops::value_type(value), p).is_err(),
        "DbException expected for template {tmpl:?} and string {expected:?}"
    );
}

/// `assertFail(template)`.
fn assert_fail(tmpl: &str) {
    assert!(DateTimeTemplate::of(tmpl).is_err(), "DbException expected for template {tmpl:?}");
}

#[test]
fn test_date() {
    let p = provider(2023, 4);

    let d = date(2022, 10, 12);
    assert_equals("2022-10-12", &d, "YYYY-MM-DD", &p);
    assert_equals("022-10-12", &d, "YYY-MM-DD", &p);
    assert_equals("22-10-12", &d, "YY-MM-DD", &p);
    assert_equals("2-10-12", &d, "Y-MM-DD", &p);
    assert_equals("2022-10-12", &d, "RRRR-MM-DD", &p);
    assert_equals("22-10-12", &d, "RR-MM-DD", &p);

    assert_equals2("2022-12", &date(2022, 4, 12), &d, "YYYY-DD", &p);
    assert_equals2("2022-10", &date(2022, 10, 1), &d, "YYYY-MM", &p);
    assert_equals2("12-10", &date(2023, 10, 12), &d, "DD-MM", &p);

    assert_equals("22-10-12", &d, "RR-MM-DD", &p);
    assert_equals("73-01-01", &date(2073, 1, 1), "RR-MM-DD", &p);
    assert_equals2("74-01-01", &date(1974, 1, 1), &date(2074, 1, 1), "RR-MM-DD", &p);
    assert_equals2("73-01-01", &date(2073, 1, 1), &date(1973, 1, 1), "RR-MM-DD", &p);
    let alt = provider(2090, 1);
    assert_equals2("40-01-01", &date(2040, 1, 1), &date(2040, 1, 1), "RR-MM-DD", &alt);

    let d = date(12345, 5, 7);
    assert_equals("12345-05-07", &d, "YYYY-MM-DD", &p);
    assert_equals2("345-05-07", &date(2345, 5, 7), &d, "YYY-MM-DD", &p);
    assert_equals2("45-05-07", &date(2045, 5, 7), &d, "YY-MM-DD", &p);
    assert_equals2("5-05-07", &date(2025, 5, 7), &d, "Y-MM-DD", &p);
    assert_equals("12345-05-07", &d, "RRRR-MM-DD", &p);
    assert_equals2("45-05-07", &date(2045, 5, 7), &d, "RR-MM-DD", &p);

    let d = date(-12345, 5, 7);
    assert_equals("-12345-05-07", &d, "YYYY-MM-DD", &p);
    assert_equals_and_fail("-345-05-07", &d, "YYY-MM-DD", &p);
    assert_equals_and_fail("-45-05-07", &d, "YY-MM-DD", &p);
    assert_equals_and_fail("-5-05-07", &d, "Y-MM-DD", &p);
    assert_equals_and_fail("-12345-05-07", &d, "RRRR-MM-DD", &p);
    assert_equals_and_fail("-45-05-07", &d, "RR-MM-DD", &p);

    assert_equals("1900-061", &date(1900, 3, 2), "YYYY-DDD", &p);
    assert_equals("1904-062", &date(1904, 3, 2), "YYYY-DDD", &p);
    assert_equals("2000-062", &date(2000, 3, 2), "YYYY-DDD", &p);
}

#[test]
fn test_time() {
    let p = provider(2023, 4);

    for h in 0..24 {
        let label = if h == 0 {
            12
        } else if h > 12 {
            h - 12
        } else {
            h
        };
        let expected = format!("{label:02} {}", if h < 12 { "A.M." } else { "P.M." });
        // upstream lists "12 A.M." for 0, "12 P.M." for 12, "01 A.M.".."11 A.M.", "01 P.M.".."11 P.M."
        assert_equals(&expected, &time(h, 0, 0, 0), "HH A.M.", &p);
    }

    let full = time(1, 2, 3, 123_456_789);
    for (digits, nanos) in [
        (1, 100_000_000),
        (2, 120_000_000),
        (3, 123_000_000),
        (4, 123_400_000),
        (5, 123_450_000),
        (6, 123_456_000),
        (7, 123_456_700),
        (8, 123_456_780),
    ] {
        let expected = format!("01:02:03.{}", &"123456789"[..digits]);
        assert_equals2(&expected, &time(1, 2, 3, nanos), &full, &format!("HH24:MI:SS.FF{digits}"), &p);
    }
    assert_equals("01:02:03.123456789", &time(1, 2, 3, 123_456_789), "HH24:MI:SS.FF9", &p);

    assert_equals2("02:03.123456789", &time(0, 2, 3, 123_456_789), &full, "MI:SS.FF9", &p);
    assert_equals2("01:03.123456789", &time(1, 0, 3, 123_456_789), &full, "HH24:SS.FF9", &p);
    assert_equals2("01:02.123456789", &time(1, 2, 0, 123_456_789), &full, "HH24:MI.FF9", &p);
    assert_equals2("01:02:03", &time(1, 2, 3, 0), &full, "HH24:MI:SS", &p);

    assert_equals("37230.987654321", &time(10, 20, 30, 987_654_321), "SSSSS.FF9", &p);
    assert_equals("37230987654321", &time(10, 20, 30, 987_654_321), "SSSSSFF9", &p);
}

#[test]
fn test_time_tz() {
    let p = provider(2023, 4);
    assert_equals(
        "01:02:03.123456789+10:23:45",
        &time_tz(1, 2, 3, 123_456_789, 10, 23, 45),
        "HH24:MI:SS.FF9TZH:TZM:TZS",
        &p,
    );
    assert_equals(
        "01:02:03.123456789-10:23:45",
        &time_tz(1, 2, 3, 123_456_789, -10, -23, -45),
        "HH24:MI:SS.FF9TZH:TZM:TZS",
        &p,
    );
    assert_equals(
        "01:02:03.123456789-00:23:45",
        &time_tz(1, 2, 3, 123_456_789, 0, -23, -45),
        "HH24:MI:SS.FF9TZH:TZM:TZS",
        &p,
    );
    let full = time_tz(1, 2, 3, 123_456_789, -10, -23, -45);
    assert_equals2(
        "01:02:03.123456789-10:23",
        &time_tz(1, 2, 3, 123_456_789, -10, -23, 0),
        &full,
        "HH24:MI:SS.FF9TZH:TZM",
        &p,
    );
    assert_equals2("01:02:03.123456789-10", &time_tz(1, 2, 3, 123_456_789, -10, 0, 0), &full, "HH24:MI:SS.FF9TZH", &p);
    assert_equals2("01:02:03.123456789", &time_tz(1, 2, 3, 123_456_789, 0, 0, 0), &full, "HH24:MI:SS.FF9", &p);
    // DateTimeTemplate.of("HH24:MI:SSTZH:TZM").parse("10:20:30 01:30", TIME_TZ, provider)
    assert_eq!(
        Ok(time_tz(10, 20, 30, 0, 1, 30, 0)),
        parse(&template("HH24:MI:SSTZH:TZM"), "10:20:30 01:30", vt::TIME_TZ, &p)
    );
}

#[test]
fn test_timestamp() {
    let p = provider(2023, 4);
    assert_equals(
        "2022-10-12 01:02:03.123456789",
        &timestamp(2022, 10, 12, 1, 2, 3, 123_456_789),
        "YYYY-MM-DD HH24:MI:SS.FF9",
        &p,
    );
}

#[test]
fn test_timestamp_tz() {
    let p = provider(2023, 4);
    assert_equals(
        "2022-10-12 01:02:03.123456789+10:23:45",
        &timestamp_tz(2022, 10, 12, 1, 2, 3, 123_456_789, 10, 23, 45),
        "YYYY-MM-DD HH24:MI:SS.FF9TZH:TZM:TZS",
        &p,
    );
}

#[test]
fn test_invalid_combinations() {
    // Fields of the same group may appear only once
    for t in [
        "Y YY",
        "YY RR",
        "MM MM",
        "DD DD",
        "DDD DDD",
        "HH HH12 A.M.",
        "HH24 HH24",
        "MI MI",
        "SS SS",
        "SSSSS SSSSS",
        "FF1 FF9",
        "A.M. P.M. HH",
        "TZH TZH",
        "TZM TZM",
        "TZS TZS",
    ] {
        assert_fail(t);
    }
    // Invalid combinations
    for t in [
        "DDD MM",
        "DDD DD",
        "HH",
        "A.M.",
        "A.M. HH HH24",
        "SSSSS HH",
        "SSSSS HH24",
        "SSSSS MI",
        "SSSSS SS",
        "TZS TZH",
        "TZM",
    ] {
        assert_fail(t);
    }
}

#[test]
fn test_invalid_delimiters() {
    let valid = "-./,';: ";
    template(valid);
    let mut invalid: Vec<char> = Vec::new();
    invalid.extend(' '..='@');
    invalid.extend('['..='`');
    invalid.extend('{'..=char::from_u32(128).unwrap());
    for ch in invalid {
        if !valid.contains(ch) {
            assert_fail(&ch.to_string());
        }
    }
}

fn assert_invalid_field(value: &Value, value_string: &str, tmpl: &str) {
    let t = template(tmpl);
    assert!(t.format(value).is_err(), "DbException expected for template {tmpl:?} and value {value:?}");
    // parse(valueString, value.getType(), null): no provider
    assert!(
        t.parse(value_string, ops::value_type(value)).is_err(),
        "DbException expected for template {tmpl:?} and value {value:?}"
    );
}

fn invalid_date_fields(v: &Value) {
    assert_invalid_field(v, "23", "YY");
    assert_invalid_field(v, "23", "RR");
    assert_invalid_field(v, "10", "MM");
    assert_invalid_field(v, "15", "DD");
    assert_invalid_field(v, "100", "DDD");
}

fn invalid_time_fields(v: &Value) {
    assert_invalid_field(v, "12 P.M.", "HH A.M.");
    assert_invalid_field(v, "18", "HH24");
    assert_invalid_field(v, "23", "MI");
    assert_invalid_field(v, "55", "SS");
    assert_invalid_field(v, "12345", "SSSSS");
}

fn invalid_time_zone_field(v: &Value) {
    assert_invalid_field(v, "+10", "TZH");
    assert_invalid_field(v, "+10 30", "TZH TZM");
    assert_invalid_field(v, "+10 30 45", "TZH TZM TZS");
}

#[test]
fn test_invalid_fields() {
    let date_value = dt::date_value_of(2000, 11, 15);
    let time_nanos = ((14i64 * 60 + 23) * 60 + 45) * 1_000_000_000 + 123_456_789;
    let offset_seconds = -((3 * 60 + 37) * 60 + 12);
    let date = Value::Date(date_value);
    let time = Value::Time(time_nanos);
    let time_tz = Value::TimeTz { nanos: time_nanos, offset_seconds };
    let timestamp = Value::Timestamp { date_value, time_nanos };
    invalid_time_fields(&date);
    invalid_time_zone_field(&date);
    invalid_date_fields(&time);
    invalid_time_zone_field(&time);
    invalid_date_fields(&time_tz);
    invalid_time_zone_field(&timestamp);
}

#[test]
fn test_invalid_templates() {
    assert_fail("FF ");
    assert_fail("FFF");
    assert_fail("R");
    assert_fail("RRR");
}

#[test]
fn test_out_of_range() {
    let p = provider(2023, 4);
    let cases: &[(&str, &str, i32)] = &[
        ("YYYY-MM-DD", "2023-02-29", vt::DATE),
        ("YYYY-MM-DD", "2023--1-20", vt::DATE),
        ("YYYY-MM-DD", "2023-13-20", vt::DATE),
        ("YYYY-MM-DD", "2023-01--1", vt::DATE),
        ("YYYY-MM-DD", "2023-01-32", vt::DATE),
        ("YYYY-DDD", "2023-000", vt::DATE),
        ("YYYY-DDD", "2023-366", vt::DATE),
        ("YYYY-DDD", "2024-367", vt::DATE),
        ("Y", "10", vt::DATE),
        ("YY", "100", vt::DATE),
        ("YYY", "1000", vt::DATE),
        ("RR", "100", vt::DATE),
        ("A.M. HH12:MI:SS", "A.M. 13:00:00", vt::TIME),
        ("HH24:MI:SS", "-1:00:00", vt::TIME),
        ("HH24:MI:SS", "24:00:00", vt::TIME),
        ("HH24:MI:SS", "23:-1:00", vt::TIME),
        ("HH24:MI:SS", "23:60:00", vt::TIME),
        ("HH24:MI:SS", "23:00:-1", vt::TIME),
        ("HH24:MI:SS", "23:00:60", vt::TIME),
        ("SSSSS", "-1", vt::TIME),
        ("SSSSS", "86400", vt::TIME),
        ("SSSSS", "9999999999", vt::TIME),
        ("SSSSS", "9999999999", vt::TIME),
        ("HH24:MI:SSTZH:TZM:TZS", "10:20:30+19:00:00", vt::TIME_TZ),
        ("HH24:MI:SSTZH:TZM:TZS", "10:20:30+18:00:01", vt::TIME_TZ),
        ("HH24:MI:SSTZH:TZM:TZS", "10:20:30+10:60:00", vt::TIME_TZ),
        ("HH24:MI:SSTZH:TZM:TZS", "10:20:30+10:00:60", vt::TIME_TZ),
    ];
    for &(tmpl, s, ty) in cases {
        let r = parse(&template(tmpl), s, ty, &p);
        assert!(r.is_err(), "DbException expected for template {tmpl:?} and string {s:?}, got {r:?}");
    }
}

#[test]
fn test_parse_errors() {
    let p = provider(2023, 4);
    let cases: &[(&str, &str, i32)] = &[
        ("SSSSS", "", vt::TIME),
        ("YYYYSSSSS", "2023", vt::TIMESTAMP),
        ("FF1", "", vt::TIME),
        ("FF1", "A", vt::TIME),
        ("SSFF9", "10", vt::TIME),
        ("SSFF1", "10!", vt::TIME),
        ("SSFF1", "10A", vt::TIME),
        ("YYYY:", "1999", vt::DATE),
        ("YYYY:", "1999;", vt::DATE),
    ];
    for &(tmpl, s, ty) in cases {
        let r = parse(&template(tmpl), s, ty, &p);
        assert!(r.is_err(), "DbException expected for template {tmpl:?} and string {s:?}, got {r:?}");
    }
}
