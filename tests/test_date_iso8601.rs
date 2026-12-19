//! `TestDateIso8601` (H2 2.3.230 `org.h2.test.unit.TestDateIso8601`), ported. Upstream parses a date string with
//! `ValueDate`, `ValueTimestamp` or `ValueTimestampTimeZone` (UTC, +18:00, -18:00) and calls
//! `DateTimeUtils.getIsoDayOfWeek`, `getIsoWeekOfYear` and `getIsoWeekYear` on its date value; those are what SQL's
//! `EXTRACT(ISODOW | ISO_WEEK | ISO_WEEK_YEAR FROM ...)` answer for the same literal, so each assertion becomes a
//! query over the five literal types upstream runs. The dates and expected numbers are upstream's, taken from its source
//! by a script; tools/h2-2.3.230.jar answered the same for all 485 queries (97 assertions x 5 types).

use h2database::jdbc::JdbcConnection;

const LITERALS: [&str; 5] = [
    "DATE '{}'",
    "TIMESTAMP '{} 00:00:00'",
    "TIMESTAMP WITH TIME ZONE '{} 00:00:00.0Z'",
    "TIMESTAMP WITH TIME ZONE '{} 00:00:00+18:00'",
    "TIMESTAMP WITH TIME ZONE '{} 00:00:00-18:00'",
];

fn check(field: &str, cases: &[(&str, i64)]) {
    let conn = JdbcConnection::connect("jdbc:h2:mem:testDateIso8601", "", "").unwrap();
    let mut stat = conn.create_statement();
    for (date, expected) in cases {
        for literal in LITERALS {
            let literal = literal.replace("{}", date);
            let rs = stat.execute_query(&format!("SELECT EXTRACT({field} FROM {literal})")).unwrap();
            assert_eq!(rs.get_string(0, 0).unwrap(), expected.to_string(), "{field} of {literal}");
        }
    }
}

#[test]
fn test_iso_day_of_week() {
    check(
        "ISODOW",
        &[
            ("2008-09-29", 1),
            ("2008-09-30", 2),
            ("2008-10-01", 3),
            ("2008-10-02", 4),
            ("2008-10-03", 5),
            ("2008-10-04", 6),
            ("2008-10-05", 7),
        ],
    );
}

#[test]
fn test_iso_week_january1th_monday() {
    check("ISO_WEEK", &[("2006-12-31", 52), ("2007-01-01", 1), ("2007-01-07", 1), ("2007-01-08", 2)]);
}

#[test]
fn test_iso_week_january1th_tuesday() {
    check(
        "ISO_WEEK",
        &[("2007-12-30", 52), ("2007-12-31", 1), ("2008-01-01", 1), ("2008-01-06", 1), ("2008-01-07", 2)],
    );
}

#[test]
fn test_iso_week_january1th_wednesday() {
    check(
        "ISO_WEEK",
        &[
            ("2002-12-28", 52),
            ("2002-12-29", 52),
            ("2002-12-30", 1),
            ("2002-12-31", 1),
            ("2003-01-01", 1),
            ("2003-01-05", 1),
            ("2003-01-06", 2),
        ],
    );
}

#[test]
fn test_iso_week_january1th_thursday() {
    check(
        "ISO_WEEK",
        &[
            ("2008-12-28", 52),
            ("2008-12-29", 1),
            ("2008-12-30", 1),
            ("2008-12-31", 1),
            ("2009-01-01", 1),
            ("2009-01-04", 1),
            ("2009-01-09", 2),
        ],
    );
}

#[test]
fn test_iso_week_january1th_friday() {
    check("ISO_WEEK", &[("2009-12-31", 53), ("2010-01-01", 53), ("2010-01-03", 53), ("2010-01-04", 1)]);
}

#[test]
fn test_iso_week_january1th_saturday() {
    check("ISO_WEEK", &[("2010-12-31", 52), ("2011-01-01", 52), ("2011-01-02", 52), ("2011-01-03", 1)]);
}

#[test]
fn test_iso_week_january1th_sunday() {
    check(
        "ISO_WEEK",
        &[("2011-12-31", 52), ("2012-01-01", 52), ("2012-01-02", 1), ("2012-01-08", 1), ("2012-01-09", 2)],
    );
}

#[test]
fn test_iso_year_january1th_monday() {
    check(
        "ISO_WEEK_YEAR",
        &[
            ("2006-12-28", 2006),
            ("2006-12-29", 2006),
            ("2006-12-30", 2006),
            ("2006-12-31", 2006),
            ("2007-01-01", 2007),
            ("2007-01-02", 2007),
            ("2007-01-03", 2007),
        ],
    );
}

#[test]
fn test_iso_year_january1th_tuesday() {
    check(
        "ISO_WEEK_YEAR",
        &[
            ("2007-12-28", 2007),
            ("2007-12-29", 2007),
            ("2007-12-30", 2007),
            ("2007-12-31", 2008),
            ("2008-01-01", 2008),
            ("2008-01-02", 2008),
            ("2008-01-03", 2008),
            ("2008-01-04", 2008),
        ],
    );
}

#[test]
fn test_iso_year_january1th_wednesday() {
    check(
        "ISO_WEEK_YEAR",
        &[
            ("2002-12-28", 2002),
            ("2002-12-29", 2002),
            ("2002-12-30", 2003),
            ("2002-12-31", 2003),
            ("2003-01-01", 2003),
            ("2003-01-02", 2003),
            ("2003-12-02", 2003),
        ],
    );
}

#[test]
fn test_iso_year_january1th_thursday() {
    check(
        "ISO_WEEK_YEAR",
        &[
            ("2008-12-28", 2008),
            ("2008-12-29", 2009),
            ("2008-12-30", 2009),
            ("2008-12-31", 2009),
            ("2009-01-01", 2009),
            ("2009-01-02", 2009),
            ("2009-01-03", 2009),
            ("2009-01-04", 2009),
        ],
    );
}

#[test]
fn test_iso_year_january1th_friday() {
    check(
        "ISO_WEEK_YEAR",
        &[
            ("2009-12-28", 2009),
            ("2009-12-29", 2009),
            ("2009-12-30", 2009),
            ("2009-12-31", 2009),
            ("2010-01-01", 2009),
            ("2010-01-02", 2009),
            ("2010-01-03", 2009),
            ("2010-01-04", 2010),
        ],
    );
}

#[test]
fn test_iso_year_january1th_saturday() {
    check(
        "ISO_WEEK_YEAR",
        &[
            ("2010-12-28", 2010),
            ("2010-12-29", 2010),
            ("2010-12-30", 2010),
            ("2010-12-31", 2010),
            ("2011-01-01", 2010),
            ("2011-01-02", 2010),
            ("2011-01-03", 2011),
            ("2011-01-04", 2011),
        ],
    );
}

#[test]
fn test_iso_year_january1th_sunday() {
    check(
        "ISO_WEEK_YEAR",
        &[
            ("2011-12-28", 2011),
            ("2011-12-29", 2011),
            ("2011-12-30", 2011),
            ("2011-12-31", 2011),
            ("2012-01-01", 2011),
            ("2012-01-02", 2012),
            ("2012-01-03", 2012),
            ("2012-01-04", 2012),
        ],
    );
}
