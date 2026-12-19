//! `org.h2.value.ValueInterval` and `org.h2.util.IntervalUtils`: INTERVAL values, their text forms, absolute
//! values (months for year-month intervals, nanoseconds for day-time intervals) and conversions.

use std::cmp::Ordering;

use super::Value;
use super::type_info::{TypeInfo, vt};
use crate::message::{self, DbException};
use crate::util::big_decimal::{BigDecimal, Rounding};
use crate::util::date_time::{NANOS_PER_DAY, NANOS_PER_HOUR, NANOS_PER_MINUTE, NANOS_PER_SECOND};

type R<T> = Result<T, DbException>;

/// `IntervalQualifier` ordinals.
pub const YEAR: i32 = 0;
pub const MONTH: i32 = 1;
pub const DAY: i32 = 2;
pub const HOUR: i32 = 3;
pub const MINUTE: i32 = 4;
pub const SECOND: i32 = 5;
pub const YEAR_TO_MONTH: i32 = 6;
pub const DAY_TO_HOUR: i32 = 7;
pub const DAY_TO_MINUTE: i32 = 8;
pub const DAY_TO_SECOND: i32 = 9;
pub const HOUR_TO_MINUTE: i32 = 10;
pub const HOUR_TO_SECOND: i32 = 11;
pub const MINUTE_TO_SECOND: i32 = 12;

/// `ValueInterval.DEFAULT_PRECISION`, `MAXIMUM_PRECISION`, `DEFAULT_SCALE`, `MAXIMUM_SCALE`.
pub const DEFAULT_PRECISION: i64 = 2;
pub const MAXIMUM_PRECISION: i64 = 18;
pub const DEFAULT_SCALE: i32 = 6;
pub const MAXIMUM_SCALE: i32 = 9;

/// `ValueInterval.getDisplaySize(type, precision, scale)`: the display size of an INTERVAL type (a `Value` type
/// constant), by the longest text (`INTERVAL '-11 23:59.59.999999' DAY TO SECOND`).
pub fn display_size(value_type: i32, precision: i32, scale: i32) -> i32 {
    let (base, seconds) = match value_type - vt::INTERVAL_YEAR {
        YEAR | HOUR => (17, None),
        MONTH => (18, None),
        DAY => (16, None),
        MINUTE => (19, None),
        SECOND => (19, Some(1)),
        YEAR_TO_MONTH => (29, None),
        DAY_TO_HOUR => (27, None),
        DAY_TO_MINUTE => (32, None),
        DAY_TO_SECOND => (35, Some(1)),
        HOUR_TO_MINUTE => (30, None),
        HOUR_TO_SECOND => (33, Some(1)),
        MINUTE_TO_SECOND => (32, Some(1)),
        _ => panic!("unsupported interval type {value_type}"),
    };
    match seconds {
        // with a fraction: one more for the point, and the scale
        Some(point) if scale > 0 => base + point + precision + scale,
        _ => base + precision,
    }
}

/// `IntervalQualifier.toString()` by ordinal.
pub const QUALIFIER_NAMES: [&str; 13] = [
    "YEAR",
    "MONTH",
    "DAY",
    "HOUR",
    "MINUTE",
    "SECOND",
    "YEAR TO MONTH",
    "DAY TO HOUR",
    "DAY TO MINUTE",
    "DAY TO SECOND",
    "HOUR TO MINUTE",
    "HOUR TO SECOND",
    "MINUTE TO SECOND",
];

/// `DataType.isIntervalType(type)`.
pub fn is_interval_type(t: i32) -> bool {
    (vt::INTERVAL_YEAR..=vt::INTERVAL_MINUTE_TO_SECOND).contains(&t)
}

/// `DataType.isYearMonthIntervalType(type)`.
pub fn is_year_month(t: i32) -> bool {
    t == vt::INTERVAL_YEAR || t == vt::INTERVAL_MONTH || t == vt::INTERVAL_YEAR_TO_MONTH
}

/// `IntervalQualifier.hasSeconds()` by ordinal.
pub fn has_seconds(q: i32) -> bool {
    matches!(q, SECOND | DAY_TO_SECOND | HOUR_TO_SECOND | MINUTE_TO_SECOND)
}

/// `ValueInterval.from(qualifier, negative, leading, remaining)` (`IntervalUtils.validateInterval`).
pub fn from(q: i32, negative: bool, leading: i64, remaining: i64) -> R<Value> {
    let negative = if leading == 0 && remaining == 0 {
        false
    } else {
        let bound = match q {
            YEAR | MONTH | DAY | HOUR | MINUTE => 1,
            SECOND => NANOS_PER_SECOND,
            YEAR_TO_MONTH => 12,
            DAY_TO_HOUR => 24,
            DAY_TO_MINUTE => 24 * 60,
            DAY_TO_SECOND => NANOS_PER_DAY,
            HOUR_TO_MINUTE => 60,
            HOUR_TO_SECOND => NANOS_PER_HOUR,
            _ => NANOS_PER_MINUTE,
        };
        if !(0..1_000_000_000_000_000_000).contains(&leading) {
            return Err(DbException::get_invalid_value("interval", &leading.to_string()));
        }
        if !(0..bound).contains(&remaining) {
            return Err(DbException::get_invalid_value("interval", &remaining.to_string()));
        }
        negative
    };
    Ok(Value::Interval { qualifier: q, negative, leading, remaining })
}

fn parse_error(s: &str) -> DbException {
    DbException::get(message::GENERAL_ERROR_1, &[s])
}

fn skip_ws(s: &[char], mut i: usize) -> R<usize> {
    loop {
        if i >= s.len() {
            return Err(parse_error(&s.iter().collect::<String>()));
        }
        if !s[i].is_whitespace() {
            return Ok(i);
        }
        i += 1;
    }
}

fn skip_ws_end(s: &[char], mut i: usize) -> usize {
    while i < s.len() && s[i].is_whitespace() {
        i += 1;
    }
    i
}

fn region_matches(s: &[char], i: usize, word: &str) -> bool {
    let w: Vec<char> = word.chars().collect();
    i + w.len() <= s.len() && s[i..i + w.len()].iter().zip(&w).all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// `IntervalUtils.parseFormattedInterval(qualifier, s)`: `INTERVAL '...' <qualifier>` or the bare text.
pub fn parse_formatted(q: i32, text: &str) -> R<Value> {
    let s: Vec<char> = text.chars().collect();
    let l = s.len();
    let mut i = skip_ws(&s, 0)?;
    if !region_matches(&s, i, "INTERVAL") {
        return parse(q, false, text);
    }
    let err = || parse_error(text);
    i = skip_ws(&s, i + 8)?;
    let mut negative = false;
    let mut ch = s[i];
    if ch == '-' {
        negative = true;
        i = skip_ws(&s, i + 1)?;
        ch = s[i];
    } else if ch == '+' {
        i = skip_ws(&s, i + 1)?;
        ch = s[i];
    }
    if ch != '\'' {
        return Err(err());
    }
    i += 1;
    let start = i;
    loop {
        if i == l {
            return Err(err());
        }
        if s[i] == '\'' {
            break;
        }
        i += 1;
    }
    let v: String = s[start..i].iter().collect();
    i = skip_ws(&s, i + 1)?;
    // the qualifier words, each optionally followed by TO and a second field
    let end_at = |j: usize| skip_ws_end(&s, j) == l;
    let to_then = |i: usize, after: &[(&str, i32)]| -> Option<i32> {
        let j = skip_ws_end(&s, i);
        if j > i && region_matches(&s, j, "TO") {
            let j2 = j + 2;
            let k = skip_ws_end(&s, j2);
            if k > j2 {
                for (w, q) in after {
                    if region_matches(&s, k, w) && end_at(k + w.len()) {
                        return Some(*q);
                    }
                }
            }
        }
        None
    };
    if region_matches(&s, i, "YEAR") {
        if end_at(i + 4) {
            return parse(YEAR, negative, &v);
        }
        if let Some(q) = to_then(i + 4, &[("MONTH", YEAR_TO_MONTH)]) {
            return parse(q, negative, &v);
        }
    } else if region_matches(&s, i, "MONTH") && end_at(i + 5) {
        return parse(MONTH, negative, &v);
    }
    if region_matches(&s, i, "DAY") {
        if end_at(i + 3) {
            return parse(DAY, negative, &v);
        }
        if let Some(q) = to_then(i + 3, &[("HOUR", DAY_TO_HOUR), ("MINUTE", DAY_TO_MINUTE), ("SECOND", DAY_TO_SECOND)])
        {
            return parse(q, negative, &v);
        }
    }
    if region_matches(&s, i, "HOUR") {
        if end_at(i + 4) {
            return parse(HOUR, negative, &v);
        }
        if let Some(q) = to_then(i + 4, &[("MINUTE", HOUR_TO_MINUTE), ("SECOND", HOUR_TO_SECOND)]) {
            return parse(q, negative, &v);
        }
    }
    if region_matches(&s, i, "MINUTE") {
        if end_at(i + 6) {
            return parse(MINUTE, negative, &v);
        }
        if let Some(q) = to_then(i + 6, &[("SECOND", MINUTE_TO_SECOND)]) {
            return parse(q, negative, &v);
        }
    }
    if region_matches(&s, i, "SECOND") && end_at(i + 6) {
        return parse(SECOND, negative, &v);
    }
    Err(err())
}

/// `Long.parseLong` of a part.
fn parse_long(s: &str) -> R<i64> {
    s.parse::<i64>().map_err(|_| parse_error(s))
}

/// `StringUtils.parseUInt31`.
fn parse_uint31(s: &str) -> R<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(parse_error(s));
    }
    s.parse::<i32>().map(|v| v as i64).map_err(|_| parse_error(s))
}

fn parse_nanos(s: &str) -> R<i64> {
    crate::util::date_time::parse_nanos(s.as_bytes(), 0, s.len()).map(|n| n as i64).map_err(|e| parse_error(&e))
}

fn leading(s: &str, negative: bool) -> R<i64> {
    let v = parse_long(s)?;
    if v == 0 {
        return Ok(if negative ^ s.starts_with('-') { i64::MIN } else { 0 });
    }
    Ok(if negative { -v } else { v })
}

fn remaining(s: &str, max: i64) -> R<i64> {
    let v = parse_uint31(s)?;
    if v > max {
        return Err(parse_error(s));
    }
    Ok(v)
}

fn remaining_seconds(s: &str) -> R<i64> {
    let (seconds, nanos) = match s.get(1..).and_then(|t| t.find('.')).map(|d| d + 1) {
        None => (parse_uint31(s)?, 0),
        Some(dot) => (parse_uint31(&s[..dot])?, parse_nanos(&s[dot + 1..])?),
    };
    if seconds > 59 {
        return Err(parse_error(s));
    }
    Ok(seconds * NANOS_PER_SECOND + nanos)
}

/// `IntervalUtils.parseInterval(qualifier, negative, s)`.
pub fn parse(q: i32, negative: bool, s: &str) -> R<Value> {
    let (lead, rem) = match q {
        YEAR | MONTH | DAY | HOUR | MINUTE => (leading(s, negative)?, 0),
        SECOND => match s.find('.') {
            None => (leading(s, negative)?, 0),
            Some(dot) => (leading(&s[..dot], negative)?, parse_nanos(&s[dot + 1..])?),
        },
        YEAR_TO_MONTH => return parse2(q, s, '-', 11, negative),
        DAY_TO_HOUR => return parse2(q, s, ' ', 23, negative),
        DAY_TO_MINUTE => match s.find(' ') {
            None => (leading(s, negative)?, 0),
            Some(sp) => {
                let rest = &s[sp + 1..];
                let r = match rest.find(':') {
                    None => remaining(rest, 23)? * 60,
                    Some(c) => remaining(&rest[..c], 23)? * 60 + remaining(&rest[c + 1..], 59)?,
                };
                (leading(&s[..sp], negative)?, r)
            }
        },
        DAY_TO_SECOND => match s.find(' ') {
            None => (leading(s, negative)?, 0),
            Some(sp) => {
                let rest = &s[sp + 1..];
                let r = match rest.find(':') {
                    None => remaining(rest, 23)? * NANOS_PER_HOUR,
                    Some(c) => {
                        let rest2 = &rest[c + 1..];
                        match rest2.find(':') {
                            None => {
                                remaining(&rest[..c], 23)? * NANOS_PER_HOUR + remaining(rest2, 59)? * NANOS_PER_MINUTE
                            }
                            Some(c2) => {
                                remaining(&rest[..c], 23)? * NANOS_PER_HOUR
                                    + remaining(&rest2[..c2], 59)? * NANOS_PER_MINUTE
                                    + remaining_seconds(&rest2[c2 + 1..])?
                            }
                        }
                    }
                };
                (leading(&s[..sp], negative)?, r)
            }
        },
        HOUR_TO_MINUTE => return parse2(q, s, ':', 59, negative),
        HOUR_TO_SECOND => match s.find(':') {
            None => (leading(s, negative)?, 0),
            Some(c) => {
                let rest = &s[c + 1..];
                let r = match rest.find(':') {
                    None => remaining(rest, 59)? * NANOS_PER_MINUTE,
                    Some(c2) => remaining(&rest[..c2], 59)? * NANOS_PER_MINUTE + remaining_seconds(&rest[c2 + 1..])?,
                };
                (leading(&s[..c], negative)?, r)
            }
        },
        _ => match s.find(':') {
            None => (leading(s, negative)?, 0),
            Some(c) => (leading(&s[..c], negative)?, remaining_seconds(&s[c + 1..])?),
        },
    };
    finish(q, lead, rem)
}

fn finish(q: i32, mut lead: i64, rem: i64) -> R<Value> {
    let negative = lead < 0;
    if negative {
        lead = if lead != i64::MIN { -lead } else { 0 };
    }
    from(q, negative, lead, rem)
}

fn parse2(q: i32, s: &str, ch: char, max: i64, negative: bool) -> R<Value> {
    match s.get(1..).and_then(|t| t.find(ch)).map(|d| d + 1) {
        None => finish(q, leading(s, negative)?, 0),
        Some(d) => finish(q, leading(&s[..d], negative)?, remaining(&s[d + 1..], max)?),
    }
}

fn two_digits(b: &mut String, v: i64) {
    if v < 10 {
        b.push('0');
    }
    b.push_str(&v.to_string());
}

/// `IntervalUtils.appendInterval`: `INTERVAL '<fields>' <qualifier>`.
pub fn format(q: i32, negative: bool, leading: i64, remaining: i64) -> String {
    use crate::util::date_time::append_nanos;
    let mut b = String::from("INTERVAL '");
    if negative {
        b.push('-');
    }
    b.push_str(&leading.to_string());
    match q {
        SECOND => append_nanos(&mut b, remaining as i32),
        YEAR_TO_MONTH => {
            b.push('-');
            b.push_str(&remaining.to_string());
        }
        DAY_TO_HOUR => {
            b.push(' ');
            two_digits(&mut b, remaining);
        }
        DAY_TO_MINUTE => {
            b.push(' ');
            two_digits(&mut b, remaining / 60);
            b.push(':');
            two_digits(&mut b, remaining % 60);
        }
        DAY_TO_SECOND => {
            let nanos = remaining % NANOS_PER_MINUTE;
            let r = remaining / NANOS_PER_MINUTE;
            b.push(' ');
            two_digits(&mut b, r / 60);
            b.push(':');
            two_digits(&mut b, r % 60);
            b.push(':');
            two_digits(&mut b, nanos / NANOS_PER_SECOND);
            append_nanos(&mut b, (nanos % NANOS_PER_SECOND) as i32);
        }
        HOUR_TO_MINUTE => {
            b.push(':');
            two_digits(&mut b, remaining);
        }
        HOUR_TO_SECOND => {
            b.push(':');
            two_digits(&mut b, remaining / NANOS_PER_MINUTE);
            b.push(':');
            let s = remaining % NANOS_PER_MINUTE;
            two_digits(&mut b, s / NANOS_PER_SECOND);
            append_nanos(&mut b, (s % NANOS_PER_SECOND) as i32);
        }
        MINUTE_TO_SECOND => {
            b.push(':');
            two_digits(&mut b, remaining / NANOS_PER_SECOND);
            append_nanos(&mut b, (remaining % NANOS_PER_SECOND) as i32);
        }
        _ => {}
    }
    b.push_str("' ");
    b.push_str(QUALIFIER_NAMES[q as usize]);
    b
}

/// The fields of an interval value.
pub fn fields(v: &Value) -> Option<(i32, bool, i64, i64)> {
    match v {
        Value::Interval { qualifier, negative, leading, remaining } => {
            Some((*qualifier, *negative, *leading, *remaining))
        }
        _ => None,
    }
}

/// `IntervalUtils.intervalToAbsolute(interval)`.
pub fn to_absolute(v: &Value) -> i128 {
    let Some((q, negative, l, r)) = fields(v) else { return 0 };
    let (l, r) = (l as i128, r as i128);
    let a = match q {
        YEAR => l * 12,
        MONTH => l,
        DAY => l * NANOS_PER_DAY as i128,
        HOUR => l * NANOS_PER_HOUR as i128,
        MINUTE => l * NANOS_PER_MINUTE as i128,
        SECOND => l * NANOS_PER_SECOND as i128 + r,
        YEAR_TO_MONTH => l * 12 + r,
        DAY_TO_HOUR => (l * 24 + r) * NANOS_PER_HOUR as i128,
        DAY_TO_MINUTE => (l * 24 * 60 + r) * NANOS_PER_MINUTE as i128,
        DAY_TO_SECOND => l * NANOS_PER_DAY as i128 + r,
        HOUR_TO_MINUTE => (l * 60 + r) * NANOS_PER_MINUTE as i128,
        HOUR_TO_SECOND => l * NANOS_PER_HOUR as i128 + r,
        _ => l * NANOS_PER_MINUTE as i128 + r,
    };
    if negative { -a } else { a }
}

fn leading_exact(a: i128) -> R<i64> {
    const MAX: i128 = 999_999_999_999_999_999;
    if !(-MAX..=MAX).contains(&a) {
        return Err(DbException::get(message::NUMERIC_VALUE_OUT_OF_RANGE_1, &[&a.to_string()]));
    }
    Ok(a.unsigned_abs() as i64)
}

/// `IntervalUtils.intervalFromAbsolute(qualifier, absolute)`.
pub fn from_absolute(q: i32, a: i128) -> R<Value> {
    let neg = a < 0;
    // BigInteger.divide truncates toward zero, as i128 division does
    let dr = |a: i128, d: i64| -> R<Value> {
        let d = d as i128;
        from(q, a < 0, leading_exact(a / d)?, (a % d).unsigned_abs() as i64)
    };
    match q {
        YEAR => from(q, neg, leading_exact(a / 12)?, 0),
        MONTH => from(q, neg, leading_exact(a)?, 0),
        DAY => from(q, neg, leading_exact(a / NANOS_PER_DAY as i128)?, 0),
        HOUR => from(q, neg, leading_exact(a / NANOS_PER_HOUR as i128)?, 0),
        MINUTE => from(q, neg, leading_exact(a / NANOS_PER_MINUTE as i128)?, 0),
        SECOND => dr(a, NANOS_PER_SECOND),
        YEAR_TO_MONTH => dr(a, 12),
        DAY_TO_HOUR => dr(a / NANOS_PER_HOUR as i128, 24),
        DAY_TO_MINUTE => dr(a / NANOS_PER_MINUTE as i128, 24 * 60),
        DAY_TO_SECOND => dr(a, NANOS_PER_DAY),
        HOUR_TO_MINUTE => dr(a / NANOS_PER_MINUTE as i128, 60),
        HOUR_TO_SECOND => dr(a, NANOS_PER_HOUR),
        _ => dr(a, NANOS_PER_MINUTE),
    }
}

/// `ValueInterval.MULTIPLIERS[type - INTERVAL_SECOND]`.
fn multiplier(q: i32) -> Option<i64> {
    Some(match q {
        SECOND => NANOS_PER_SECOND,
        YEAR_TO_MONTH => 12,
        DAY_TO_HOUR => 24,
        DAY_TO_MINUTE => 24 * 60,
        DAY_TO_SECOND => NANOS_PER_DAY,
        HOUR_TO_MINUTE => 60,
        HOUR_TO_SECOND => NANOS_PER_HOUR,
        MINUTE_TO_SECOND => NANOS_PER_MINUTE,
        _ => return None,
    })
}

/// `ValueInterval.getLong()`.
pub fn get_long(q: i32, negative: bool, leading: i64, remaining: i64) -> i64 {
    let mut l = leading;
    if let Some(m) = multiplier(q) {
        if remaining != 0 && remaining >= m >> 1 {
            l += 1;
        }
    }
    if negative { -l } else { l }
}

/// `ValueInterval.getBigDecimal()`.
pub fn get_big_decimal(q: i32, negative: bool, leading: i64, remaining: i64) -> BigDecimal {
    let Some(m) = multiplier(q).filter(|_| remaining != 0) else {
        return BigDecimal::from_i64(if negative { -leading } else { leading });
    };
    // BigDecimal.valueOf(remaining).divide(m, m.precision(), HALF_DOWN), added to the leading field
    let p = m.to_string().len() as u32;
    let scaled = remaining as i128 * 10i128.pow(p);
    let (q0, r0) = (scaled / m as i128, scaled % m as i128);
    let twice = r0 * 2;
    let frac = if twice > m as i128 { q0 + 1 } else { q0 };
    let bd = BigDecimal::from_i128(leading as i128 * 10i128.pow(p) + frac, p as i32).strip_trailing_zeros();
    if negative { bd.negate() } else { bd }
}

/// `ValueInterval.getDouble()`.
pub fn get_double(q: i32, negative: bool, leading: i64, remaining: i64) -> f64 {
    if multiplier(q).is_none() || remaining == 0 {
        return if negative { -(leading as f64) } else { leading as f64 };
    }
    get_big_decimal(q, negative, leading, remaining).to_f64()
}

/// `ValueInterval.compareTypeSafe`.
pub fn compare(a: (bool, i64, i64), b: (bool, i64, i64)) -> Ordering {
    if a.0 != b.0 {
        return if a.0 { Ordering::Less } else { Ordering::Greater };
    }
    let c = a.1.cmp(&b.1).then(a.2.cmp(&b.2));
    if a.0 { c.reverse() } else { c }
}

/// `ValueInterval.checkPrecision(prec)`.
pub fn check_precision(leading: i64, prec: i64) -> bool {
    if prec < MAXIMUM_PRECISION {
        let mut p: i64 = 1;
        let mut precision = 0;
        while leading >= p {
            precision += 1;
            if precision > prec {
                return false;
            }
            match p.checked_mul(10) {
                Some(n) => p = n,
                None => break,
            }
        }
    }
    true
}

/// `ValueInterval.setPrecisionAndScale(targetType, column)`.
pub fn set_precision_and_scale(v: Value, target: &TypeInfo, too_long: impl Fn(&Value) -> DbException) -> R<Value> {
    let Some((q, negative, leading, remaining)) = fields(&v) else { return Ok(v) };
    let mut out = v;
    let target_scale = target.get_scale();
    if target_scale < MAXIMUM_SCALE {
        let range = match q {
            SECOND => Some(NANOS_PER_SECOND),
            DAY_TO_SECOND => Some(NANOS_PER_DAY),
            HOUR_TO_SECOND => Some(NANOS_PER_HOUR),
            MINUTE_TO_SECOND => Some(NANOS_PER_MINUTE),
            _ => None,
        };
        if let Some(range) = range {
            let mut l = leading;
            let mut r = crate::util::date_time::convert_scale(
                remaining,
                target_scale,
                if l == 999_999_999_999_999_999 { range } else { i64::MAX },
            );
            if r != remaining {
                if r >= range {
                    l += 1;
                    r -= range;
                }
                out = from(q, negative, l, r)?;
            }
        }
    }
    let lead = fields(&out).map(|f| f.2).unwrap_or(0);
    if !check_precision(lead, target.get_precision()) {
        return Err(too_long(&out));
    }
    Ok(out)
}

/// `IntervalQualifier.getTypeName(builder, precision, scale, qualifierOnly)`.
pub fn type_name(q: i32, precision: i64, scale: i32, qualifier_only: bool) -> String {
    let mut b = String::new();
    if !qualifier_only {
        b.push_str("INTERVAL ");
    }
    let p = |b: &mut String| {
        if precision > 0 {
            b.push_str(&format!("({precision})"));
        }
    };
    let s = |b: &mut String| {
        if scale >= 0 {
            b.push_str(&format!("({scale})"));
        }
    };
    match q {
        YEAR | MONTH | DAY | HOUR | MINUTE => {
            b.push_str(QUALIFIER_NAMES[q as usize]);
            p(&mut b);
        }
        SECOND => {
            b.push_str("SECOND");
            if precision > 0 || scale >= 0 {
                b.push_str(&format!("({}", if precision > 0 { precision } else { 2 }));
                if scale >= 0 {
                    b.push_str(&format!(", {scale}"));
                }
                b.push(')');
            }
        }
        _ => {
            let name = QUALIFIER_NAMES[q as usize];
            let (first, second) = name.split_once(" TO ").unwrap_or((name, ""));
            b.push_str(first);
            p(&mut b);
            b.push_str(" TO ");
            b.push_str(second);
            if has_seconds(q) {
                s(&mut b);
            }
        }
    }
    b
}

/// The year-month or day-time interval of a number (`convertToIntervalYearMonth` / `convertToIntervalDayTime`
/// from TINYINT ... DECFLOAT): integers and decimals rounded HALF_UP for the leading field, or scaled to the
/// target's absolute unit for multi-field and SECOND targets.
pub fn from_number(target: i32, bd: &BigDecimal, column: Option<&str>) -> R<Value> {
    let q = target - vt::INTERVAL_YEAR;
    let mult = match q {
        YEAR_TO_MONTH => Some(12),
        SECOND => Some(NANOS_PER_SECOND),
        DAY_TO_HOUR | DAY_TO_MINUTE | DAY_TO_SECOND => Some(NANOS_PER_DAY),
        HOUR_TO_MINUTE | HOUR_TO_SECOND => Some(NANOS_PER_HOUR),
        MINUTE_TO_SECOND => Some(NANOS_PER_MINUTE),
        _ => None,
    };
    if let Some(m) = mult {
        let x = bd
            .multiply(&BigDecimal::from_i64(m))
            .ok_or_else(|| DbException::unsupported("interval conversion of very large numbers"))?
            .set_scale(0, Rounding::HalfUp)
            .unscaled_i128()
            .ok_or_else(|| DbException::unsupported("interval conversion of very large numbers"))?;
        return from_absolute(q, x);
    }
    let leading = bd.set_scale(0, Rounding::HalfUp).unscaled_i128();
    let leading = match leading {
        Some(x) if (i64::MIN as i128..=i64::MAX as i128).contains(&x) => x as i64,
        _ => {
            let s = bd.to_java_string();
            return Err(match column {
                Some(c) => DbException::get(message::NUMERIC_VALUE_OUT_OF_RANGE_2, &[&s, c]),
                None => DbException::get(message::NUMERIC_VALUE_OUT_OF_RANGE_1, &[&s]),
            });
        }
    };
    from(q, leading < 0, leading.unsigned_abs() as i64, 0)
}

/// `IntervalUtils.yearsFromInterval` ... `nanosFromInterval`, by the `EXTRACT` field they serve.
pub fn years(q: i32, negative: bool, l: i64, _r: i64) -> i64 {
    let v = if q == YEAR || q == YEAR_TO_MONTH { l } else { 0 };
    if negative { -v } else { v }
}

pub fn months(q: i32, negative: bool, l: i64, r: i64) -> i64 {
    let v = match q {
        MONTH => l,
        YEAR_TO_MONTH => r,
        _ => 0,
    };
    if negative { -v } else { v }
}

pub fn days(q: i32, negative: bool, l: i64, _r: i64) -> i64 {
    let v = if matches!(q, DAY | DAY_TO_HOUR | DAY_TO_MINUTE | DAY_TO_SECOND) { l } else { 0 };
    if negative { -v } else { v }
}

pub fn hours(q: i32, negative: bool, l: i64, r: i64) -> i64 {
    let v = match q {
        HOUR | HOUR_TO_MINUTE | HOUR_TO_SECOND => l,
        DAY_TO_HOUR => r,
        DAY_TO_MINUTE => r / 60,
        DAY_TO_SECOND => r / NANOS_PER_HOUR,
        _ => 0,
    };
    if negative { -v } else { v }
}

pub fn minutes(q: i32, negative: bool, l: i64, r: i64) -> i64 {
    let v = match q {
        MINUTE | MINUTE_TO_SECOND => l,
        DAY_TO_MINUTE => r % 60,
        DAY_TO_SECOND => r / NANOS_PER_MINUTE % 60,
        HOUR_TO_MINUTE => r,
        HOUR_TO_SECOND => r / NANOS_PER_MINUTE,
        _ => 0,
    };
    if negative { -v } else { v }
}

pub fn nanos(q: i32, negative: bool, l: i64, r: i64) -> i64 {
    let v = match q {
        // Java's long arithmetic wraps: 999999999999999999 seconds is a valid INTERVAL SECOND(18)
        SECOND => l.wrapping_mul(NANOS_PER_SECOND).wrapping_add(r),
        DAY_TO_SECOND | HOUR_TO_SECOND => r % NANOS_PER_MINUTE,
        MINUTE_TO_SECOND => r,
        _ => 0,
    };
    if negative { v.wrapping_neg() } else { v }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: R<Value>) -> String {
        let (q, n, l, r) = fields(&v.unwrap()).unwrap();
        format(q, n, l, r)
    }

    #[test]
    fn parse_and_format() {
        assert_eq!(
            s(parse(DAY_TO_SECOND, false, "1 2:3:4.123456789")),
            "INTERVAL '1 02:03:04.123456789' DAY TO SECOND"
        );
        assert_eq!(s(parse(YEAR_TO_MONTH, false, "-0-1")), "INTERVAL '-0-1' YEAR TO MONTH");
        assert_eq!(s(parse(SECOND, true, "0.1")), "INTERVAL '-0.1' SECOND");
        assert_eq!(
            s(parse_formatted(YEAR_TO_MONTH, "  interval  +   '12-2'  Year  To  Month  ")),
            "INTERVAL '12-2' YEAR TO MONTH"
        );
        assert_eq!(
            s(parse_formatted(HOUR_TO_MINUTE, "INTERVAL'11:12'HOUR TO MINUTE")),
            "INTERVAL '11:12' HOUR TO MINUTE"
        );
        assert_eq!(
            s(from_absolute(MONTH, to_absolute(&parse(YEAR_TO_MONTH, false, "-20-10").unwrap()))),
            "INTERVAL '-250' MONTH"
        );
    }

    #[test]
    fn decimals() {
        let bd = get_big_decimal(SECOND, false, 10, 123_457_000);
        assert_eq!(bd.to_plain_string(), "10.123457");
        let bd = get_big_decimal(DAY_TO_HOUR, true, 10, 2);
        assert_eq!(bd.to_plain_string(), "-10.08");
    }
}
