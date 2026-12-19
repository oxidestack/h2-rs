//! `org.h2.expression.function.DateTimeFormatFunction` (FORMATDATETIME / PARSEDATETIME) over a port of the
//! `java.time.format.DateTimeFormatter` patterns they hand to the JDK (`DateTimeFormatterBuilder.appendPattern`,
//! case-insensitive parsing, `ResolverStyle.SMART`).
//!
//! Port gaps (answered as h2-rs unsupported features): locales other than English (the JVM default) and German;
//! the localized week fields (`Y`, `w`, `W`, `e`, `c`, `F`), day periods (`B`), padding (`p`)
//! and modified Julian days (`g`); time zone names of region zones (`z` of `Europe/Berlin`) in German;
//! parsing zone names other than `UTC`/`GMT`/`UT` (with an offset) and region ids.

use crate::message::{self, DbException};
use crate::util::date_time::{self as dt, TimeZoneProvider};
use crate::util::zone_names;
use crate::value::Value;
use crate::value::ops::{self, Conversion};
use crate::value::type_info::TypeInfo;

type R<T> = Result<T, DbException>;

const NANOS_PER_SECOND: i64 = 1_000_000_000;
const NANOS_PER_DAY: i64 = 86_400 * NANOS_PER_SECOND;

// ---------------------------------------------------------------------------------------------------------------
// locale data (the JDK's CLDR texts)

/// The locale texts the patterns use.
struct Texts {
    months_full: [&'static str; 12],
    months_short: [&'static str; 12],
    months_short_standalone: [&'static str; 12],
    months_narrow: [&'static str; 12],
    /// Monday first.
    days_full: [&'static str; 7],
    days_short: [&'static str; 7],
    days_narrow: [&'static str; 7],
    am_pm: [&'static str; 2],
    /// BC, AD: short, full, narrow.
    eras: [[&'static str; 2]; 3],
    /// Short, full.
    quarters: [[&'static str; 4]; 2],
    utc_full: &'static str,
    gmt_full: &'static str,
}

const EN: Texts = Texts {
    months_full: [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ],
    months_short: ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"],
    months_short_standalone: ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"],
    months_narrow: ["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"],
    days_full: ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"],
    days_short: ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
    days_narrow: ["M", "T", "W", "T", "F", "S", "S"],
    am_pm: ["AM", "PM"],
    eras: [["BC", "AD"], ["Before Christ", "Anno Domini"], ["B", "A"]],
    quarters: [["Q1", "Q2", "Q3", "Q4"], ["1st quarter", "2nd quarter", "3rd quarter", "4th quarter"]],
    utc_full: "Coordinated Universal Time",
    gmt_full: "Greenwich Mean Time",
};

const DE: Texts = Texts {
    months_full: [
        "Januar",
        "Februar",
        "M\u{e4}rz",
        "April",
        "Mai",
        "Juni",
        "Juli",
        "August",
        "September",
        "Oktober",
        "November",
        "Dezember",
    ],
    months_short: ["Jan.", "Feb.", "M\u{e4}rz", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sept.", "Okt.", "Nov.", "Dez."],
    months_short_standalone: ["Jan", "Feb", "M\u{e4}r", "Apr", "Mai", "Jun", "Jul", "Aug", "Sep", "Okt", "Nov", "Dez"],
    months_narrow: ["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"],
    days_full: ["Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag", "Sonntag"],
    days_short: ["Mo.", "Di.", "Mi.", "Do.", "Fr.", "Sa.", "So."],
    days_narrow: ["M", "D", "M", "D", "F", "S", "S"],
    am_pm: ["AM", "PM"],
    eras: [["v. Chr.", "n. Chr."], ["v. Chr.", "n. Chr."], ["v. Chr.", "n. Chr."]],
    quarters: [["Q1", "Q2", "Q3", "Q4"], ["1. Quartal", "2. Quartal", "3. Quartal", "4. Quartal"]],
    utc_full: "Koordinierte Weltzeit",
    gmt_full: "Mittlere Greenwich-Zeit",
};

/// `new Locale(locale)` (null: the JVM's default locale, English here).
fn texts(locale: Option<&str>) -> R<&'static Texts> {
    match locale.map(|l| l.to_lowercase()) {
        None => Ok(&EN),
        Some(l) if l == "en" => Ok(&EN),
        Some(l) if l == "de" => Ok(&DE),
        Some(l) => Err(DbException::unsupported(&format!("the locale {l} in FORMATDATETIME / PARSEDATETIME"))),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// time zones: java.time.ZoneId

/// A `java.time.ZoneId`: a `ZoneOffset` (`offset`), or a region (`UTC`, `GMT+02:00`, `Europe/Berlin`).
#[derive(Clone, Debug)]
struct Zone {
    id: String,
    rules: TimeZoneProvider,
    is_offset: bool,
}

/// `ZoneOffset.getId()`.
fn offset_id(total: i32) -> String {
    if total == 0 {
        return "Z".to_string();
    }
    let a = total.abs();
    let mut s = format!("{}{:02}:{:02}", if total < 0 { '-' } else { '+' }, a / 3600, a / 60 % 60);
    if a % 60 != 0 {
        s.push_str(&format!(":{:02}", a % 60));
    }
    s
}

/// `ZoneOffset.of(id)`: `Z`, `+h`, `+hh`, `+hh:mm`, `+hhmm`, `+hh:mm:ss`, `+hhmmss`.
fn parse_zone_offset(id: &str) -> Option<i32> {
    if id == "Z" {
        return Some(0);
    }
    let b = id.as_bytes();
    let sign = match b.first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let num = |i: usize| -> Option<i32> {
        let (h, l) = (*b.get(i)?, *b.get(i + 1)?);
        if h.is_ascii_digit() && l.is_ascii_digit() { Some(((h - b'0') * 10 + (l - b'0')) as i32) } else { None }
    };
    let (h, m, s) = match b.len() {
        2 if b[1].is_ascii_digit() => ((b[1] - b'0') as i32, 0, 0),
        3 => (num(1)?, 0, 0),
        5 => (num(1)?, num(3)?, 0),
        6 if b[3] == b':' => (num(1)?, num(4)?, 0),
        7 => (num(1)?, num(3)?, num(5)?),
        9 if b[3] == b':' && b[6] == b':' => (num(1)?, num(4)?, num(7)?),
        _ => return None,
    };
    if h > 18 || m > 59 || s > 59 || (h == 18 && (m > 0 || s > 0)) {
        return None;
    }
    Some(sign * (h * 3600 + m * 60 + s))
}

impl Zone {
    fn of_offset(total: i32) -> Zone {
        Zone { id: offset_id(total), rules: TimeZoneProvider::Simple(total), is_offset: true }
    }

    /// `ZoneId.of(id, ZoneId.SHORT_IDS)`.
    fn of(id: &str) -> Option<Zone> {
        const SHORT: [(&str, &str); 3] = [("EST", "-05:00"), ("MST", "-07:00"), ("HST", "-10:00")];
        let id = SHORT.iter().find(|(k, _)| *k == id).map(|(_, v)| *v).unwrap_or(id);
        if id.len() <= 1 || id.starts_with('+') || id.starts_with('-') {
            return parse_zone_offset(id).map(Zone::of_offset);
        }
        for prefix in ["UTC", "GMT", "UT"] {
            if id == prefix {
                return Some(Zone { id: prefix.to_string(), rules: TimeZoneProvider::Simple(0), is_offset: false });
            }
            if let Some(rest) = id.strip_prefix(prefix) {
                if rest.starts_with('+') || rest.starts_with('-') {
                    let o = parse_zone_offset(rest)?;
                    let id = if o == 0 { prefix.to_string() } else { format!("{prefix}{}", offset_id(o)) };
                    return Some(Zone { id, rules: TimeZoneProvider::Simple(o), is_offset: false });
                }
            }
        }
        // the other SHORT_IDS map to regions
        match TimeZoneProvider::of_id(id) {
            Ok(rules @ TimeZoneProvider::WithTimeZone(_)) => Some(Zone { id: rules.id(), rules, is_offset: false }),
            _ => None,
        }
    }

    /// `ZoneRules.isFixedOffset()`.
    fn fixed_offset(&self) -> Option<i32> {
        match &self.rules {
            TimeZoneProvider::Simple(o) => Some(*o),
            TimeZoneProvider::WithTimeZone(z) if z.is_fixed_offset() => Some(z.offset_utc(0)),
            _ => None,
        }
    }

    /// The zone of a session's time zone (`ZoneId.of(timeZone.getId())`: `UTC`, `GMT+02:00` or a region).
    fn of_provider(p: &TimeZoneProvider) -> Zone {
        Zone::of(&p.id()).unwrap_or_else(|| Zone { id: p.id(), rules: p.clone(), is_offset: false })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// the pattern

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    YearOfEra,
    Year,
    Month,
    DayOfMonth,
    DayOfYear,
    HourOfDay,
    ClockHourOfDay,
    HourOfAmPm,
    ClockHourOfAmPm,
    Minute,
    Second,
    NanoOfSecond,
    NanoOfDay,
    MilliOfDay,
    Quarter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SignStyle {
    Normal,
    NotNegative,
    ExceedsPad,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextField {
    Month,
    MonthStandalone,
    DayOfWeek,
    AmPm,
    Era,
    Quarter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Style {
    Short,
    Full,
    Narrow,
}

#[derive(Clone, Debug)]
enum Part {
    Literal(String),
    Value {
        field: Field,
        min: usize,
        max: usize,
        sign: SignStyle,
    },
    /// `appendValueReduced(field, 2, 2, 2000)`.
    Reduced(Field),
    /// `appendFraction(NANO_OF_SECOND, n, n, false)`.
    Fraction(usize),
    Text(TextField, Style),
    /// `appendOffset(pattern, noOffsetText)`: the index in `OffsetIdPrinterParser.PATTERNS`.
    Offset(usize, &'static str),
    LocalizedOffset(bool),
    ZoneText(bool),
    ZoneId,
    Optional(Vec<Part>),
}

impl Part {
    fn is_numeric(&self) -> bool {
        matches!(self, Part::Value { .. } | Part::Reduced(_) | Part::Fraction(_))
    }
}

/// `OffsetIdPrinterParser.PATTERNS` (the ones the pattern letters reach).
const OFFSET_PATTERNS: [&str; 7] = ["+HH", "+HHmm", "+HH:mm", "+HHMM", "+HH:MM", "+HHMMss", "+HH:MM:ss"];

fn bad_pattern(msg: &str) -> String {
    msg.to_string()
}

/// `DateTimeFormatterBuilder.appendPattern(pattern)`.
fn parse_pattern(pattern: &str) -> Result<Vec<Part>, String> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut stack: Vec<Vec<Part>> = vec![Vec::new()];
    let mut pos = 0;
    while pos < chars.len() {
        let cur = chars[pos];
        let push = |stack: &mut Vec<Vec<Part>>, p: Part| stack.last_mut().unwrap().push(p);
        if cur.is_ascii_alphabetic() {
            let start = pos;
            pos += 1;
            while pos < chars.len() && chars[pos] == cur {
                pos += 1;
            }
            let count = pos - start;
            let text = |count: usize| -> Result<Style, String> {
                match count {
                    1..=3 => Ok(Style::Short),
                    4 => Ok(Style::Full),
                    5 => Ok(Style::Narrow),
                    _ => Err(bad_pattern(&format!("Too many pattern letters: {cur}"))),
                }
            };
            let part = match cur {
                'u' | 'y' => {
                    let field = if cur == 'y' { Field::YearOfEra } else { Field::Year };
                    if count == 2 {
                        Part::Reduced(field)
                    } else if count < 4 {
                        Part::Value { field, min: count, max: 19, sign: SignStyle::Normal }
                    } else {
                        Part::Value { field, min: count, max: 19, sign: SignStyle::ExceedsPad }
                    }
                }
                'M' | 'L' => match count {
                    1 => Part::Value { field: Field::Month, min: 1, max: 19, sign: SignStyle::Normal },
                    2 => Part::Value { field: Field::Month, min: 2, max: 2, sign: SignStyle::NotNegative },
                    _ => {
                        let f = if cur == 'L' { TextField::MonthStandalone } else { TextField::Month };
                        Part::Text(f, text(count)?)
                    }
                },
                'd' | 'h' | 'H' | 'k' | 'K' | 'm' | 's' => {
                    let field = match cur {
                        'd' => Field::DayOfMonth,
                        'h' => Field::ClockHourOfAmPm,
                        'H' => Field::HourOfDay,
                        'k' => Field::ClockHourOfDay,
                        'K' => Field::HourOfAmPm,
                        'm' => Field::Minute,
                        _ => Field::Second,
                    };
                    match count {
                        1 => Part::Value { field, min: 1, max: 19, sign: SignStyle::Normal },
                        2 => Part::Value { field, min: 2, max: 2, sign: SignStyle::NotNegative },
                        _ => return Err(bad_pattern(&format!("Too many pattern letters: {cur}"))),
                    }
                }
                'D' => match count {
                    1 => Part::Value { field: Field::DayOfYear, min: 1, max: 19, sign: SignStyle::Normal },
                    2 | 3 => Part::Value { field: Field::DayOfYear, min: count, max: 3, sign: SignStyle::NotNegative },
                    _ => return Err(bad_pattern(&format!("Too many pattern letters: {cur}"))),
                },
                'A' | 'n' | 'N' => {
                    let field = match cur {
                        'A' => Field::MilliOfDay,
                        'n' => Field::NanoOfSecond,
                        _ => Field::NanoOfDay,
                    };
                    Part::Value { field, min: count, max: 19, sign: SignStyle::NotNegative }
                }
                'S' => {
                    // appendFraction: a width from 1 to 9
                    if count > 9 {
                        return Err(bad_pattern("Maximum width must be from 1 to 9"));
                    }
                    Part::Fraction(count)
                }
                'E' => Part::Text(TextField::DayOfWeek, text(count)?),
                'a' => {
                    if count != 1 {
                        return Err(bad_pattern(&format!("Too many pattern letters: {cur}")));
                    }
                    Part::Text(TextField::AmPm, Style::Short)
                }
                'G' => Part::Text(TextField::Era, text(count)?),
                'Q' | 'q' => match count {
                    1 => Part::Value { field: Field::Quarter, min: 1, max: 19, sign: SignStyle::Normal },
                    2 => Part::Value { field: Field::Quarter, min: 2, max: 2, sign: SignStyle::NotNegative },
                    _ => Part::Text(TextField::Quarter, text(count)?),
                },
                'V' => {
                    if count != 2 {
                        return Err(bad_pattern(&format!("Pattern letter count must be 2: {cur}")));
                    }
                    Part::ZoneId
                }
                'z' => {
                    if count > 4 {
                        return Err(bad_pattern(&format!("Too many pattern letters: {cur}")));
                    }
                    Part::ZoneText(count == 4)
                }
                'O' => match count {
                    1 => Part::LocalizedOffset(false),
                    4 => Part::LocalizedOffset(true),
                    _ => return Err(bad_pattern(&format!("Pattern letter count must be 1 or 4: {cur}"))),
                },
                'X' | 'x' => {
                    if count > 5 {
                        return Err(bad_pattern(&format!("Too many pattern letters: {cur}")));
                    }
                    let index = count + if count == 1 { 0 } else { 1 };
                    let zero = if cur == 'X' {
                        "Z"
                    } else if count == 1 {
                        "+00"
                    } else if count % 2 == 0 {
                        "+0000"
                    } else {
                        "+00:00"
                    };
                    Part::Offset(index, zero)
                }
                'Z' => match count {
                    1..=3 => Part::Offset(3, "+0000"),
                    4 => Part::LocalizedOffset(true),
                    5 => Part::Offset(6, "Z"),
                    _ => return Err(bad_pattern(&format!("Too many pattern letters: {cur}"))),
                },
                'Y' | 'w' | 'W' | 'e' | 'c' | 'F' | 'B' | 'g' | 'p' => {
                    return Err(format!("\u{0}{cur}"));
                }
                _ => return Err(bad_pattern(&format!("Unknown pattern letter: {cur}"))),
            };
            push(&mut stack, part);
            continue;
        }
        match cur {
            '\'' => {
                let start = pos;
                pos += 1;
                loop {
                    if pos >= chars.len() {
                        return Err(bad_pattern(&format!("Pattern ends with an incomplete string literal: {pattern}")));
                    }
                    if chars[pos] == '\'' {
                        if pos + 1 < chars.len() && chars[pos + 1] == '\'' {
                            pos += 2;
                            continue;
                        }
                        break;
                    }
                    pos += 1;
                }
                let s: String = chars[start + 1..pos].iter().collect();
                pos += 1;
                let lit = if s.is_empty() { "'".to_string() } else { s.replace("''", "'") };
                push(&mut stack, Part::Literal(lit));
                continue;
            }
            '[' => stack.push(Vec::new()),
            ']' => {
                if stack.len() == 1 {
                    return Err(bad_pattern("Pattern invalid as it contains ] without previous ["));
                }
                let section = stack.pop().unwrap();
                push(&mut stack, Part::Optional(section));
            }
            '{' | '}' | '#' => return Err(bad_pattern(&format!("Pattern includes reserved character: '{cur}'"))),
            _ => push(&mut stack, Part::Literal(cur.to_string())),
        }
        pos += 1;
    }
    // optional sections still open end with the pattern (optionalEnd at toFormatter)
    while stack.len() > 1 {
        let section = stack.pop().unwrap();
        stack.last_mut().unwrap().push(Part::Optional(section));
    }
    Ok(stack.pop().unwrap())
}

/// `getDateFormat(format, locale, timeZone)`: the pattern, its texts and the override zone.
fn get_date_format(
    format: &str,
    locale: Option<&str>,
    time_zone: Option<&str>,
) -> R<(Vec<Part>, &'static Texts, Option<Zone>)> {
    let parse_error = || DbException::get(message::PARSE_ERROR_1, &[&format!("{format}/{}", locale.unwrap_or("null"))]);
    if format.chars().count() > 100 {
        return Err(parse_error());
    }
    let parts = match parse_pattern(format) {
        Ok(p) => p,
        Err(e) if e.starts_with('\u{0}') => {
            return Err(DbException::unsupported(&format!(
                "the pattern letter {} in FORMATDATETIME / PARSEDATETIME",
                &e[1..]
            )));
        }
        Err(_) => return Err(parse_error()),
    };
    let texts = texts(locale)?;
    let zone = match time_zone {
        // getZoneId: ZoneId.of(timeZone, SHORT_IDS); its INVALID_VALUE is caught as any exception there
        Some(tz) => Some(Zone::of(tz).ok_or_else(parse_error)?),
        None => None,
    };
    Ok((parts, texts, zone))
}

// ---------------------------------------------------------------------------------------------------------------
// formatting

/// The temporal being formatted: what it supports.
struct Temporal {
    date: Option<i64>,
    time: Option<i64>,
    offset: Option<i32>,
    zone: Option<Zone>,
}

/// `DateTimeException` while formatting.
struct Unsupported;

fn field_value(t: &Temporal, f: Field) -> Result<i64, Unsupported> {
    let date = || t.date.ok_or(Unsupported);
    let time = || t.time.ok_or(Unsupported);
    Ok(match f {
        Field::Year => dt::year_from_date_value(date()?) as i64,
        Field::YearOfEra => {
            let y = dt::year_from_date_value(date()?) as i64;
            if y >= 1 { y } else { 1 - y }
        }
        Field::Month => dt::month_from_date_value(date()?) as i64,
        Field::DayOfMonth => dt::day_from_date_value(date()?) as i64,
        Field::DayOfYear => dt::get_day_of_year(date()?) as i64,
        Field::HourOfDay => time()? / (3600 * NANOS_PER_SECOND),
        Field::ClockHourOfDay => {
            let h = time()? / (3600 * NANOS_PER_SECOND);
            if h == 0 { 24 } else { h }
        }
        Field::HourOfAmPm => time()? / (3600 * NANOS_PER_SECOND) % 12,
        Field::ClockHourOfAmPm => {
            let h = time()? / (3600 * NANOS_PER_SECOND) % 12;
            if h == 0 { 12 } else { h }
        }
        Field::Minute => time()? / (60 * NANOS_PER_SECOND) % 60,
        Field::Second => time()? / NANOS_PER_SECOND % 60,
        Field::NanoOfSecond => time()? % NANOS_PER_SECOND,
        Field::NanoOfDay => time()?,
        Field::MilliOfDay => time()? / 1_000_000,
        Field::Quarter => (dt::month_from_date_value(date()?) as i64 - 1) / 3 + 1,
    })
}

/// `OffsetIdPrinterParser.format`.
fn format_offset(b: &mut String, total: i32, index: usize, zero: &str) {
    let start = b.len();
    let (abs_h, abs_m, abs_s) = ((total / 3600).abs(), (total / 60 % 60).abs(), (total % 60).abs());
    let colon = OFFSET_PATTERNS[index].contains(':');
    let sep = if colon { ":" } else { "" };
    let mut output = abs_h;
    b.push(if total < 0 { '-' } else { '+' });
    b.push_str(&format!("{abs_h:02}"));
    if (3..=8).contains(&index) || (index >= 9 && abs_s > 0) || (index >= 1 && abs_m > 0) {
        b.push_str(&format!("{sep}{abs_m:02}"));
        output += abs_m;
        if index == 7 || index == 8 || (index >= 5 && abs_s > 0) {
            b.push_str(&format!("{sep}{abs_s:02}"));
            output += abs_s;
        }
    }
    if output == 0 {
        b.truncate(start);
        b.push_str(zero);
    }
}

/// `LocalizedOffsetIdPrinterParser.format`.
fn format_localized_offset(b: &mut String, total: i32, full: bool) {
    b.push_str("GMT");
    if total == 0 {
        return;
    }
    let (abs_h, abs_m, abs_s) = ((total / 3600).abs(), (total / 60 % 60).abs(), (total % 60).abs());
    b.push(if total < 0 { '-' } else { '+' });
    if full {
        b.push_str(&format!("{abs_h:02}:{abs_m:02}"));
        if abs_s != 0 {
            b.push_str(&format!(":{abs_s:02}"));
        }
    } else {
        b.push_str(&abs_h.to_string());
        if abs_m != 0 || abs_s != 0 {
            b.push_str(&format!(":{abs_m:02}"));
            if abs_s != 0 {
                b.push_str(&format!(":{abs_s:02}"));
            }
        }
    }
}

/// `NumberPrinterParser.format`.
fn format_number(b: &mut String, v: i64, min: usize, max: usize, sign: SignStyle) -> Result<(), Unsupported> {
    let digits = v.unsigned_abs().to_string();
    if digits.len() > max {
        return Err(Unsupported);
    }
    if v >= 0 {
        if sign == SignStyle::ExceedsPad && min < 19 && digits.len() > min {
            b.push('+');
        }
    } else {
        match sign {
            SignStyle::Normal | SignStyle::ExceedsPad => b.push('-'),
            SignStyle::NotNegative => return Err(Unsupported),
        }
    }
    for _ in digits.len()..min {
        b.push('0');
    }
    b.push_str(&digits);
    Ok(())
}

fn format_parts(
    b: &mut String,
    parts: &[Part],
    t: &Temporal,
    texts: &Texts,
    optional: bool,
) -> Result<bool, Unsupported> {
    for p in parts {
        match p {
            Part::Literal(s) => b.push_str(s),
            Part::Value { field, min, max, sign } => {
                let v = match field_value(t, *field) {
                    Ok(v) => v,
                    Err(_) if optional => return Ok(false),
                    Err(e) => return Err(e),
                };
                format_number(b, v, *min, *max, *sign)?;
            }
            Part::Reduced(field) => {
                let v = match field_value(t, *field) {
                    Ok(v) => v,
                    Err(_) if optional => return Ok(false),
                    Err(e) => return Err(e),
                };
                b.push_str(&format!("{:02}", v.abs() % 100));
            }
            Part::Fraction(n) => {
                let Ok(nanos) = field_value(t, Field::NanoOfSecond) else {
                    if optional {
                        return Ok(false);
                    }
                    return Err(Unsupported);
                };
                let s = format!("{nanos:09}");
                b.push_str(&s[..*n]);
            }
            Part::Text(f, style) => {
                let text = match f {
                    TextField::Month | TextField::MonthStandalone => {
                        let Ok(m) = field_value(t, Field::Month) else {
                            if optional {
                                return Ok(false);
                            }
                            return Err(Unsupported);
                        };
                        let m = m as usize - 1;
                        match (style, f) {
                            (Style::Full, _) => texts.months_full[m],
                            (Style::Narrow, _) => texts.months_narrow[m],
                            (Style::Short, TextField::Month) => texts.months_short[m],
                            _ => texts.months_short_standalone[m],
                        }
                    }
                    TextField::DayOfWeek => {
                        let Some(d) = t.date else {
                            if optional {
                                return Ok(false);
                            }
                            return Err(Unsupported);
                        };
                        let i = dt::get_iso_day_of_week(d) as usize - 1;
                        match style {
                            Style::Full => texts.days_full[i],
                            Style::Narrow => texts.days_narrow[i],
                            Style::Short => texts.days_short[i],
                        }
                    }
                    TextField::AmPm => {
                        let Ok(h) = field_value(t, Field::HourOfDay) else {
                            if optional {
                                return Ok(false);
                            }
                            return Err(Unsupported);
                        };
                        texts.am_pm[(h >= 12) as usize]
                    }
                    TextField::Quarter => {
                        let Ok(q) = field_value(t, Field::Quarter) else {
                            if optional {
                                return Ok(false);
                            }
                            return Err(Unsupported);
                        };
                        match style {
                            Style::Short => texts.quarters[0][q as usize - 1],
                            Style::Full => texts.quarters[1][q as usize - 1],
                            Style::Narrow => ["1", "2", "3", "4"][q as usize - 1],
                        }
                    }
                    TextField::Era => {
                        let Ok(y) = field_value(t, Field::Year) else {
                            if optional {
                                return Ok(false);
                            }
                            return Err(Unsupported);
                        };
                        let s = match style {
                            Style::Short => 0,
                            Style::Full => 1,
                            Style::Narrow => 2,
                        };
                        texts.eras[s][(y >= 1) as usize]
                    }
                };
                b.push_str(text);
            }
            Part::Offset(index, zero) => match t.offset {
                Some(o) => format_offset(b, o, *index, zero),
                None if optional => return Ok(false),
                None => return Err(Unsupported),
            },
            Part::LocalizedOffset(full) => match t.offset {
                Some(o) => format_localized_offset(b, o, *full),
                None if optional => return Ok(false),
                None => return Err(Unsupported),
            },
            Part::ZoneId => match &t.zone {
                Some(z) => b.push_str(&z.id),
                None if optional => return Ok(false),
                None => return Err(Unsupported),
            },
            Part::ZoneText(full) => {
                let Some(z) = &t.zone else {
                    if optional {
                        return Ok(false);
                    }
                    return Err(Unsupported);
                };
                // ZoneTextPrinterParser: an offset prints its id; a region its display name, or its id when none
                let name = if z.is_offset {
                    z.id.clone()
                } else {
                    match (z.id.as_str(), full) {
                        ("UTC", true) => texts.utc_full.to_string(),
                        ("GMT", true) => texts.gmt_full.to_string(),
                        (id, _) if id.starts_with("UTC") || id.starts_with("GMT") || id.starts_with("UT") => {
                            id.to_string()
                        }
                        (id, _) => {
                            // the JVM's English names; the German ones are not tabulated
                            if !std::ptr::eq(texts, &EN) {
                                return Err(Unsupported);
                            }
                            let (Some(date), Some(time), Some(offset)) = (t.date, t.time, t.offset) else {
                                return Err(Unsupported);
                            };
                            let epoch = dt::absolute_day_from_date_value(date) * 86_400 + time / NANOS_PER_SECOND
                                - offset as i64;
                            let daylight = z.rules.is_daylight_savings(epoch);
                            zone_names::display_name(id, daylight, *full).unwrap_or(id).to_string()
                        }
                    }
                };
                b.push_str(&name);
            }
            Part::Optional(section) => {
                let start = b.len();
                if !format_parts(b, section, t, texts, true)? {
                    b.truncate(start);
                }
            }
        }
    }
    Ok(true)
}

/// `formatDateTime(session, date, format, locale, timeZone)`.
pub fn format_date_time(date: &Value, format: &str, locale: Option<&str>, time_zone: Option<&str>) -> R<String> {
    let (parts, texts, zone) = get_date_format(format, locale, time_zone)?;
    let zoned = |dv: i64, nanos: i64, z: Zone| -> Temporal {
        let offset = z.rules.offset_local(dv, nanos);
        Temporal { date: Some(dv), time: Some(nanos), offset: Some(offset), zone: Some(z) }
    };
    // getTimeOffset(zoneId, timeZone): a zone whose rules are not fixed has no offset for a time
    let time_offset = |z: &Zone| {
        z.fixed_offset().ok_or_else(|| DbException::get_invalid_value("timeZone", time_zone.unwrap_or("null")))
    };
    let t = match date {
        Value::Date(_) | Value::Timestamp { .. } => {
            let (dv, nanos) = match date {
                Value::Date(d) => (*d, 0),
                Value::Timestamp { date_value, time_nanos } => (*date_value, *time_nanos),
                _ => unreachable!(),
            };
            let z = zone.clone().unwrap_or_else(|| Zone::of_provider(&dt::current_time_zone()));
            if !z.is_offset && !matches!(z.rules, TimeZoneProvider::Simple(_)) {
                // a region zone: ZonedDateTime.of(local, zone) keeps the local date-time unless it is in a gap
                let epoch = z.rules.epoch_seconds_of_zoned(dv, nanos);
                let offset = z.rules.offset_utc(epoch);
                let local = epoch + offset as i64;
                let dv = dt::date_value_from_absolute_day(local.div_euclid(86_400));
                let nanos = local.rem_euclid(86_400) * NANOS_PER_SECOND + nanos % NANOS_PER_SECOND;
                Temporal { date: Some(dv), time: Some(nanos), offset: Some(offset), zone: Some(z) }
            } else {
                zoned(dv, nanos, z)
            }
        }
        Value::Time(nanos) => match &zone {
            Some(z) => {
                Temporal { date: None, time: Some(*nanos), offset: Some(time_offset(z)?), zone: Some(z.clone()) }
            }
            None => Temporal { date: None, time: Some(*nanos), offset: None, zone: None },
        },
        Value::TimeTz { nanos, offset_seconds } => match &zone {
            Some(z) => {
                let o = time_offset(z)?;
                let n = (nanos + (o - offset_seconds) as i64 * NANOS_PER_SECOND).rem_euclid(NANOS_PER_DAY);
                Temporal { date: None, time: Some(n), offset: Some(o), zone: Some(z.clone()) }
            }
            None => Temporal { date: None, time: Some(*nanos), offset: Some(*offset_seconds), zone: None },
        },
        Value::TimestampTz { date_value, time_nanos, offset_seconds } => {
            let z = match &zone {
                Some(z) => z.clone(),
                None => {
                    let mut z = Zone::of_offset(*offset_seconds);
                    z.is_offset = false;
                    z.id = if *offset_seconds == 0 {
                        "UTC".to_string()
                    } else {
                        format!("GMT{}", offset_id(*offset_seconds))
                    };
                    z
                }
            };
            // atZoneSameInstant
            let epoch = dt::get_epoch_seconds(*date_value, *time_nanos, *offset_seconds);
            let offset = z.rules.offset_utc(epoch);
            let local = epoch + offset as i64;
            Temporal {
                date: Some(dt::date_value_from_absolute_day(local.div_euclid(86_400))),
                time: Some(local.rem_euclid(86_400) * NANOS_PER_SECOND + time_nanos % NANOS_PER_SECOND),
                offset: Some(offset),
                zone: Some(z),
            }
        }
        v => return Err(DbException::get_invalid_value("dateTime", &ops::get_trace_sql(v))),
    };
    let mut b = String::new();
    match format_parts(&mut b, &parts, &t, texts, false) {
        Ok(_) => Ok(b),
        Err(Unsupported) => Err(DbException::get_invalid_value("format", format)),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// parsing

/// `Parsed`: the field values read, the zone and the offset.
#[derive(Clone, Default)]
struct Parsed {
    fields: Vec<(Field, i64)>,
    day_of_week: Option<i64>,
    am_pm: Option<i64>,
    era: Option<i64>,
    offset: Option<i32>,
    zone: Option<Zone>,
}

impl Parsed {
    fn set(&mut self, f: Field, v: i64) -> bool {
        if let Some(old) = self.fields.iter().find(|x| x.0 == f) {
            return old.1 == v;
        }
        self.fields.push((f, v));
        true
    }

    fn get(&self, f: Field) -> Option<i64> {
        self.fields.iter().find(|x| x.0 == f).map(|x| x.1)
    }
}

struct Input<'a> {
    chars: &'a [char],
    texts: &'static Texts,
}

fn starts_with_ci(chars: &[char], pos: usize, s: &str) -> Option<usize> {
    let mut i = pos;
    for c in s.chars() {
        let x = *chars.get(i)?;
        if x != c && x.to_lowercase().ne(c.to_lowercase()) {
            return None;
        }
        i += 1;
    }
    Some(i)
}

/// Digits at `pos`, at most `max`; their value and the end.
fn read_digits(chars: &[char], pos: usize, max: usize) -> (usize, i64) {
    let mut end = pos;
    let mut v: i64 = 0;
    while end < chars.len() && end - pos < max && chars[end].is_ascii_digit() {
        v = v.saturating_mul(10).saturating_add(chars[end] as i64 - '0' as i64);
        end += 1;
    }
    (end, v)
}

/// The fixed widths of the numeric parts adjacent after `i` (adjacent value parsing).
fn reserved_after(parts: &[Part], i: usize) -> usize {
    let mut n = 0;
    for p in &parts[i + 1..] {
        match p {
            Part::Value { min, max, .. } if min == max => n += min,
            Part::Reduced(_) => n += 2,
            Part::Fraction(w) => n += w,
            _ => break,
        }
    }
    n
}

/// Parses the parts at `pos`; the position after them, or `None` when they do not match.
fn parse_parts(input: &Input, parts: &[Part], mut pos: usize, p: &mut Parsed) -> Option<usize> {
    let chars = input.chars;
    for (i, part) in parts.iter().enumerate() {
        match part {
            Part::Literal(s) => pos = starts_with_ci(chars, pos, s)?,
            Part::Value { field, min, max, sign } => {
                let mut negative = false;
                if *sign != SignStyle::NotNegative {
                    match chars.get(pos) {
                        Some('-') => {
                            negative = true;
                            pos += 1;
                        }
                        Some('+') => pos += 1,
                        _ => {}
                    }
                }
                let adjacent = i + 1 < parts.len() && parts[i + 1].is_numeric() && min != max;
                let mut limit = *max;
                if adjacent {
                    let (end, _) = read_digits(chars, pos, *max);
                    let avail = end - pos;
                    limit = avail.saturating_sub(reserved_after(parts, i)).max(*min);
                }
                let (end, v) = read_digits(chars, pos, limit);
                if end - pos < *min {
                    return None;
                }
                pos = end;
                if !p.set(*field, if negative { -v } else { v }) {
                    return None;
                }
            }
            Part::Reduced(field) => {
                let (end, v) = read_digits(chars, pos, 2);
                if end - pos != 2 {
                    return None;
                }
                pos = end;
                if !p.set(*field, 2000 + v) {
                    return None;
                }
            }
            Part::Fraction(w) => {
                let (end, _) = read_digits(chars, pos, *w);
                if end - pos != *w {
                    return None;
                }
                let mut nanos: i64 = 0;
                for (k, c) in chars[pos..end].iter().enumerate() {
                    if k < 9 {
                        nanos += (*c as i64 - '0' as i64) * 10i64.pow(8 - k as u32);
                    }
                }
                pos = end;
                if !p.set(Field::NanoOfSecond, nanos) {
                    return None;
                }
            }
            Part::Text(f, style) => {
                let t = input.texts;
                let candidates: Vec<(&str, i64)> = match f {
                    TextField::Month | TextField::MonthStandalone => {
                        let list = match (style, f) {
                            (Style::Full, _) => &t.months_full,
                            (Style::Narrow, _) => &t.months_narrow,
                            (Style::Short, TextField::Month) => &t.months_short,
                            _ => &t.months_short_standalone,
                        };
                        list.iter().enumerate().map(|(k, s)| (*s, k as i64 + 1)).collect()
                    }
                    TextField::DayOfWeek => {
                        let list = match style {
                            Style::Full => &t.days_full,
                            Style::Narrow => &t.days_narrow,
                            Style::Short => &t.days_short,
                        };
                        list.iter().enumerate().map(|(k, s)| (*s, k as i64 + 1)).collect()
                    }
                    TextField::AmPm => vec![(t.am_pm[0], 0), (t.am_pm[1], 1)],
                    TextField::Quarter => {
                        let list = match style {
                            Style::Short => t.quarters[0],
                            Style::Full => t.quarters[1],
                            Style::Narrow => ["1", "2", "3", "4"],
                        };
                        list.iter().enumerate().map(|(k, s)| (*s, k as i64 + 1)).collect()
                    }
                    TextField::Era => {
                        let s = match style {
                            Style::Short => 0,
                            Style::Full => 1,
                            Style::Narrow => 2,
                        };
                        vec![(t.eras[s][0], 0), (t.eras[s][1], 1)]
                    }
                };
                // the longest matching text
                let (end, v) = candidates
                    .iter()
                    .filter_map(|(s, v)| starts_with_ci(chars, pos, s).map(|e| (e, *v)))
                    .max_by_key(|x| x.0)?;
                pos = end;
                match f {
                    TextField::Month | TextField::MonthStandalone => {
                        if !p.set(Field::Month, v) {
                            return None;
                        }
                    }
                    TextField::DayOfWeek => p.day_of_week = Some(v),
                    TextField::AmPm => p.am_pm = Some(v),
                    TextField::Quarter => {
                        if !p.set(Field::Quarter, v) {
                            return None;
                        }
                    }
                    TextField::Era => p.era = Some(v),
                }
            }
            Part::Offset(index, zero) => {
                if let Some(e) = starts_with_ci(chars, pos, zero) {
                    // the no-offset text, unless an offset follows it (as "+00" before "+0030")
                    if let Some((e2, o)) = parse_offset(chars, pos, *index) {
                        if e2 > e {
                            pos = e2;
                            p.offset = Some(o);
                            continue;
                        }
                    }
                    pos = e;
                    p.offset = Some(0);
                } else {
                    let (e, o) = parse_offset(chars, pos, *index)?;
                    pos = e;
                    p.offset = Some(o);
                }
            }
            Part::LocalizedOffset(_) => {
                pos = starts_with_ci(chars, pos, "GMT")?;
                if let Some((e, o)) = parse_offset_lenient(chars, pos) {
                    pos = e;
                    p.offset = Some(o);
                } else {
                    p.offset = Some(0);
                }
            }
            Part::ZoneText(_) | Part::ZoneId => {
                let (e, z) = parse_zone(chars, pos)?;
                pos = e;
                p.zone = Some(z);
            }
            Part::Optional(section) => {
                let mut copy = p.clone();
                if let Some(e) = parse_parts(input, section, pos, &mut copy) {
                    *p = copy;
                    pos = e;
                }
            }
        }
    }
    Some(pos)
}

/// `OffsetIdPrinterParser.parse` of a sign, hours and the pattern's minutes and seconds.
fn parse_offset(chars: &[char], pos: usize, index: usize) -> Option<(usize, i32)> {
    let sign = match chars.get(pos)? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let pattern = OFFSET_PATTERNS[index];
    let colon = pattern.contains(':');
    let (mut i, h) = two(chars, pos + 1)?;
    let mut total = h * 3600;
    let minutes_required = pattern.contains("MM");
    let has_minutes = pattern.contains("mm") || minutes_required;
    if has_minutes {
        let at = if colon { i + 1 } else { i };
        let ok = !colon || chars.get(i) == Some(&':');
        match if ok { two(chars, at) } else { None } {
            Some((e, m)) => {
                i = e;
                total += m * 60;
                if pattern.contains("ss") || pattern.contains("SS") {
                    let at = if colon { i + 1 } else { i };
                    let ok = !colon || chars.get(i) == Some(&':');
                    if let Some((e, s)) = if ok { two(chars, at) } else { None } {
                        i = e;
                        total += s;
                    }
                }
            }
            None if minutes_required => return None,
            None => {}
        }
    }
    if h > 18 || total > 18 * 3600 {
        return None;
    }
    Some((i, sign * total))
}

fn two(chars: &[char], pos: usize) -> Option<(usize, i32)> {
    let (a, b) = (chars.get(pos)?, chars.get(pos + 1)?);
    if a.is_ascii_digit() && b.is_ascii_digit() {
        Some((pos + 2, (*a as i32 - '0' as i32) * 10 + (*b as i32 - '0' as i32)))
    } else {
        None
    }
}

/// An offset after `GMT`/`UTC`: a sign, one or two hour digits, optional `:mm` and `:ss`.
fn parse_offset_lenient(chars: &[char], pos: usize) -> Option<(usize, i32)> {
    let sign = match chars.get(pos)? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let (mut i, h) = read_digits(chars, pos + 1, 2);
    if i == pos + 1 || h > 18 {
        return None;
    }
    let mut total = h as i32 * 3600;
    for mul in [60, 1] {
        if chars.get(i) == Some(&':') {
            if let Some((e, v)) = two(chars, i + 1) {
                i = e;
                total += v * mul;
                continue;
            }
        }
        break;
    }
    Some((i, sign * total))
}

/// `ZoneTextPrinterParser` / `ZoneIdPrinterParser.parse`: `Z`, an offset, `UTC`/`GMT`/`UT` with an optional
/// offset, or a region id.
fn parse_zone(chars: &[char], pos: usize) -> Option<(usize, Zone)> {
    match chars.get(pos)? {
        // ZoneIdPrinterParser.parseOffsetBased: "+HH:MM:ss"
        '+' | '-' => {
            let (e, o) = parse_offset(chars, pos, 6)?;
            return Some((e, Zone::of_offset(o)));
        }
        'Z' if !chars.get(pos + 1).is_some_and(|c| c.is_ascii_alphabetic()) => {
            return Some((pos + 1, Zone::of_offset(0)));
        }
        _ => {}
    }
    for prefix in ["UTC", "GMT", "UT"] {
        if let Some(e) = starts_with_ci(chars, pos, prefix) {
            if let Some((e2, o)) = parse_offset(chars, e, 6) {
                let id = if o == 0 { prefix.to_string() } else { format!("{prefix}{}", offset_id(o)) };
                return Some((e2, Zone { id, rules: TimeZoneProvider::Simple(o), is_offset: false }));
            }
            return Some((e, Zone { id: prefix.to_string(), rules: TimeZoneProvider::Simple(0), is_offset: false }));
        }
    }
    // a region id: the longest run of id characters that names a zone
    let mut end = pos;
    while end < chars.len() && (chars[end].is_ascii_alphanumeric() || "/_-+".contains(chars[end])) {
        end += 1;
    }
    while end > pos {
        let id: String = chars[pos..end].iter().collect();
        if id.contains('/') {
            if let Some(z) = Zone::of(&id) {
                return Some((end, z));
            }
        }
        end -= 1;
    }
    None
}

/// `Parsed.resolve` (SMART): the local date and time, if the fields give them.
fn resolve(p: &Parsed) -> Option<(Option<i64>, Option<i64>)> {
    let year = match (p.get(Field::Year), p.get(Field::YearOfEra)) {
        (Some(y), Some(yoe)) => {
            let from_yoe = if p.era == Some(0) { 1 - yoe } else { yoe };
            if from_yoe != y {
                return None;
            }
            Some(y)
        }
        (Some(y), None) => Some(y),
        (None, Some(yoe)) => {
            if yoe < 1 && p.era.is_none() {
                return None;
            }
            Some(if p.era == Some(0) { 1 - yoe } else { yoe })
        }
        (None, None) => None,
    };
    let date = match (year, p.get(Field::Month), p.get(Field::DayOfMonth), p.get(Field::DayOfYear)) {
        (Some(y), Some(m), Some(d), None) => {
            if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
                return None;
            }
            // IsoChronology.resolveYMD, SMART: a day past the month's end is clamped
            let d = d.min(dt::get_days_in_month(y as i32, m as i32) as i64);
            Some(dt::date_value_of(y, m as i32, d as i32))
        }
        (Some(y), None, None, Some(doy)) => {
            if doy < 1 || doy > if dt::is_leap_year(y as i32) { 366 } else { 365 } {
                return None;
            }
            Some(dt::date_value_from_absolute_day(dt::absolute_day_from_year(y) + doy - 1))
        }
        _ => None,
    };
    if let (Some(d), Some(q)) = (date, p.get(Field::Quarter)) {
        if (dt::month_from_date_value(d) as i64 - 1) / 3 + 1 != q {
            return None;
        }
    }
    if let (Some(d), Some(dow)) = (date, p.day_of_week) {
        if dt::get_iso_day_of_week(d) as i64 != dow {
            return None;
        }
    }
    let check = |v: Option<i64>, lo: i64, hi: i64| v.is_none_or(|v| (lo..=hi).contains(&v));
    if !check(p.get(Field::HourOfDay), 0, 23)
        || !check(p.get(Field::ClockHourOfDay), 1, 24)
        || !check(p.get(Field::HourOfAmPm), 0, 11)
        || !check(p.get(Field::ClockHourOfAmPm), 1, 12)
        || !check(p.get(Field::Minute), 0, 59)
        || !check(p.get(Field::Second), 0, 59)
    {
        return None;
    }
    let hour = if let Some(h) = p.get(Field::HourOfDay) {
        Some(h)
    } else if let Some(k) = p.get(Field::ClockHourOfDay) {
        Some(if k == 24 { 0 } else { k })
    } else {
        let h12 = p.get(Field::HourOfAmPm).or(p.get(Field::ClockHourOfAmPm).map(|h| if h == 12 { 0 } else { h }));
        match (h12, p.am_pm) {
            (Some(h), Some(a)) => Some(a * 12 + h),
            _ => None,
        }
    };
    let time = if let Some(nod) = p.get(Field::NanoOfDay) {
        Some(nod)
    } else if let Some(mod_) = p.get(Field::MilliOfDay) {
        Some(mod_ * 1_000_000 + p.get(Field::NanoOfSecond).unwrap_or(0) % 1_000_000)
    } else {
        hour.map(|h| {
            ((h * 60 + p.get(Field::Minute).unwrap_or(0)) * 60 + p.get(Field::Second).unwrap_or(0)) * NANOS_PER_SECOND
                + p.get(Field::NanoOfSecond).unwrap_or(0)
        })
    };
    Some((date, time))
}

/// The local date-time at a zone as a `TIMESTAMP WITH TIME ZONE` (`ZonedDateTime.of`, a gap shifts it).
fn zoned_value(dv: i64, nanos: i64, z: &Zone) -> Value {
    let epoch = z.rules.epoch_seconds_of_zoned(dv, nanos);
    instant_value(epoch, nanos % NANOS_PER_SECOND, z)
}

/// An instant at a zone as a `TIMESTAMP WITH TIME ZONE`.
fn instant_value(epoch: i64, nano: i64, z: &Zone) -> Value {
    let offset = z.rules.offset_utc(epoch);
    let local = epoch + offset as i64;
    Value::TimestampTz {
        date_value: dt::date_value_from_absolute_day(local.div_euclid(86_400)),
        time_nanos: local.rem_euclid(86_400) * NANOS_PER_SECOND + nano,
        offset_seconds: offset,
    }
}

/// `parseDateTime(session, date, format, locale, timeZone)`.
pub fn parse_date_time(date: &str, format: &str, locale: Option<&str>, time_zone: Option<&str>) -> R<Value> {
    let (parts, texts, zone) = get_date_format(format, locale, time_zone)?;
    let error = || DbException::get(message::PARSE_ERROR_1, &[date]);
    let chars: Vec<char> = date.chars().collect();
    let input = Input { chars: &chars, texts };
    let mut p = Parsed::default();
    match parse_parts(&input, &parts, 0, &mut p) {
        Some(end) if end == chars.len() => {}
        _ => return Err(error()),
    }
    let (local_date, local_time) = resolve(&p).ok_or_else(error)?;
    // the formatter's zone stands in for one not parsed
    let parsed_zone = p.zone.clone().or(zone);
    if let Some(offset) = p.offset {
        // OffsetDateTime.from(parsed)
        let (Some(dv), Some(nanos)) = (local_date, local_time) else { return Err(error()) };
        return Ok(Value::TimestampTz { date_value: dv, time_nanos: nanos, offset_seconds: offset });
    }
    if let (Some(dv), Some(nanos), Some(z)) = (local_date, local_time, &parsed_zone) {
        // INSTANT_SECONDS: Instant.from(parsed).atZone(zone)
        return Ok(zoned_value(dv, nanos, z));
    }
    match (local_date, local_time) {
        (Some(dv), time) => {
            let nanos = time.unwrap_or(0);
            match &parsed_zone {
                Some(z) => Ok(zoned_value(dv, nanos, z)),
                None => ops::convert_to(
                    &Value::Timestamp { date_value: dv, time_nanos: nanos },
                    &TypeInfo::of(crate::value::type_info::vt::TIMESTAMP_TZ),
                    Conversion::Convert,
                    None,
                ),
            }
        }
        (None, Some(nanos)) => match &parsed_zone {
            Some(z) => {
                // valueToInstant(session.currentTimestamp()).atZone(zone).with(localTime)
                let (cdv, cnanos, coffset) = dt::current_timestamp();
                let now = dt::get_epoch_seconds(cdv, cnanos, coffset);
                let today = match instant_value(now, 0, z) {
                    Value::TimestampTz { date_value, .. } => date_value,
                    _ => unreachable!(),
                };
                Ok(zoned_value(today, nanos, z))
            }
            None => ops::convert_to(
                &Value::Time(nanos),
                &TypeInfo::of(crate::value::type_info::vt::TIMESTAMP_TZ),
                Conversion::Convert,
                None,
            ),
        },
        (None, None) => Err(error()),
    }
}
