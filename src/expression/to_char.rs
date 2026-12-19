//! `org.h2.expression.function.ToCharFunction` (Oracle's TO_CHAR) for numbers and character strings.
//!
//! The JVM's default locale is English with the currency of `Locale.US`: the number formats' `C` is `USD` and
//! `L`, `U`, `$` are `$`; the names of months, weekdays and the AM/PM markers are the English ones.
//!
//! `TZD` of a region session time zone is the JVM's English short zone name (`src/util/zone_names.rs`).

use crate::expression::date_time_fn::{TIMEZONE_HOUR, TIMEZONE_MINUTE, extract_date_time};
use crate::message::{self, DbException};
use crate::util::big_decimal::{BigDecimal, Rounding};
use crate::util::date_time as dt;
use crate::util::zone_names;
use crate::value::Value;
use crate::value::ops;

type R<T> = Result<T, DbException>;

/// `Currency.getInstance(Locale.US).getCurrencyCode()`, which `getCurrency()` takes for a locale without a country.
const CURRENCY_CODE: &str = "USD";
/// `Currency.getSymbol()` of it in the English locale.
const CURRENCY_SYMBOL: &str = "$";

const ROMAN_VALUES: [i32; 13] = [1000, 900, 500, 400, 100, 90, 50, 40, 10, 9, 5, 4, 1];
const ROMAN_NUMERALS: [&str; 13] = ["M", "CM", "D", "CD", "C", "XC", "L", "XL", "X", "IX", "V", "IV", "I"];

/// `StringUtils.pad(string, n, padding, right)`: cut to `n` characters, or padded to them.
fn pad(s: &str, n: usize, padding: char, right: bool) -> String {
    let len = s.chars().count();
    if n < len {
        return s.chars().take(n).collect();
    }
    let fill: String = std::iter::repeat_n(padding, n - len).collect();
    if right { format!("{s}{fill}") } else { format!("{fill}{s}") }
}

/// `BigDecimal.movePointLeft(n)` (a negative scale becomes 0).
fn move_point_left(n: &BigDecimal, places: i32) -> BigDecimal {
    let r = BigDecimal { negative: n.negative, digits: n.digits.clone(), scale: n.scale + places };
    if r.scale < 0 { r.set_scale(0, Rounding::Down) } else { r }
}

/// `BigDecimal.intValue()`: the integer part's low 32 bits.
fn int_value(n: &BigDecimal) -> i32 {
    n.set_scale(0, Rounding::Down).to_i128().map(|v| v as i32).unwrap_or(0)
}

/// `Value.getBigDecimal()` of a numeric value.
fn big_decimal(v: &Value) -> R<BigDecimal> {
    let conversion = || DbException::get(message::DATA_CONVERSION_ERROR_1, &[&ops::get_trace_sql(v)]);
    Ok(match v {
        Value::Numeric { unscaled, scale } | Value::Decfloat { unscaled, scale, special: 0 } => {
            BigDecimal::from_unscaled_bytes(unscaled, *scale)
        }
        Value::Double(d) => BigDecimal::from_f64(*d).ok_or_else(conversion)?,
        Value::Real(f) => {
            // ValueReal.getBigDecimal: BigDecimal.valueOf(Float.toString)
            BigDecimal::parse(&crate::util::big_decimal::java_float_to_string(*f)).ok_or_else(conversion)?
        }
        Value::Decfloat { .. } => return Err(conversion()),
        _ => BigDecimal::from_i64(ops::get_long(v)?),
    })
}

/// `ToCharFunction.getValue`: a datetime, a number, or anything else as its string.
pub fn to_char(v: &Value, format: Option<&str>) -> R<String> {
    match v {
        Value::Date(_)
        | Value::Time(_)
        | Value::TimeTz { .. }
        | Value::Timestamp { .. }
        | Value::TimestampTz { .. } => to_char_date_time(v, format),
        Value::Tinyint(_)
        | Value::Smallint(_)
        | Value::Integer(_)
        | Value::Bigint(_)
        | Value::Numeric { .. }
        | Value::Real(_)
        | Value::Double(_)
        | Value::Decfloat { .. } => to_char_number(big_decimal(v)?, format),
        _ => ops::string_of(v),
    }
}

/// `ToCharFunction.toChar(number, format, nlsParam)`.
pub fn to_char_number(mut number: BigDecimal, format: Option<&str>) -> R<String> {
    let format_up = format.map(crate::util::string_utils::to_upper_english);
    let Some(format_up) = format_up.filter(|f| f != "TM" && f != "TM9") else {
        let s = number.to_plain_string();
        return Ok(s.strip_prefix('0').filter(|r| r.starts_with('.')).map(str::to_string).unwrap_or(s));
    };
    let format = format.unwrap();
    if format_up == "TME" {
        let pow = number.precision() - number.scale - 1;
        number = move_point_left(&number, pow);
        return Ok(format!(
            "{}E{}{}{}",
            number.to_plain_string(),
            if pow < 0 { '-' } else { '+' },
            if pow.abs() < 10 { "0" } else { "" },
            pow.abs()
        ));
    } else if format_up == "RN" {
        let rn = pad(&to_roman_numeral(int_value(&number)), 15, ' ', false);
        return Ok(if format.starts_with('r') { rn.to_lowercase() } else { rn });
    } else if format_up == "FMRN" {
        let rn = to_roman_numeral(int_value(&number));
        return Ok(if format.chars().nth(2) == Some('r') { rn.to_lowercase() } else { rn });
    } else if format_up.ends_with('X') {
        return Ok(to_hex(&number, format));
    }
    let original_format = format;
    let invalid = || DbException::get(message::INVALID_TO_CHAR_FORMAT, &[original_format]);
    // DecimalFormatSymbols of the JVM's default locale (English)
    let (local_grouping, local_decimal) = (',', '.');
    let mut format: Vec<char> = format.chars().collect();
    let leading_sign = format_up.starts_with('S');
    if leading_sign {
        format.remove(0);
    }
    let trailing_sign = format_up.ends_with('S');
    if trailing_sign {
        format.pop();
    }
    let trailing_minus = format_up.ends_with("MI");
    if trailing_minus {
        format.truncate(format.len().saturating_sub(2));
    }
    let angle_brackets = format_up.ends_with("PR");
    if angle_brackets {
        format.truncate(format.len().saturating_sub(2));
    }
    if let Some(v) = format_up.chars().position(|c| c == 'V') {
        // as H2 does: the index in the uppercased original, applied to the format with its sign elements cut
        if v < format.len() {
            let digits = format[v + 1..].iter().filter(|c| **c == '0' || **c == '9').count() as i32;
            number = move_point_left(&number, -digits);
            format.remove(v);
        }
    }
    let power = if format.ends_with(&['E', 'E', 'E', 'E']) {
        let p = number.precision() - number.scale - 1;
        number = move_point_left(&number, p);
        format.truncate(format.len() - 4);
        Some(p)
    } else {
        None
    };
    let mut max_length = 1usize;
    let fill_mode = !format_up.starts_with("FM");
    if !fill_mode {
        format.drain(..2.min(format.len()));
    }
    // the blanks flag does nothing
    format.retain(|c| *c != 'B' && *c != 'b');
    let separator = format
        .iter()
        .position(|c| *c == '.')
        .or_else(|| format.iter().position(|c| *c == 'D'))
        .or_else(|| format.iter().position(|c| *c == 'd'))
        .unwrap_or(format.len());
    let format_scale = format[separator..].iter().filter(|c| **c == '0' || **c == '9').count() as i32;
    if format_scale < number.scale {
        number = number.set_scale(format_scale, Rounding::HalfUp);
    } else if number.scale < 0 {
        number = number.set_scale(0, Rounding::Down);
    }
    // 9s left of the separator and right of a 0 behave as 0s
    if let Some(first_zero) = format.iter().position(|c| *c == '0') {
        for c in format.iter_mut().take(separator).skip(first_zero) {
            if *c == '9' {
                *c = '0';
            }
        }
    }
    let abs_below_one = {
        let int_digits = number.digits.len() as i32 - number.scale;
        number.digits == "0" || int_digits <= 0
    };
    let unscaled: Vec<char> = format!(
        "{}{}",
        if abs_below_one { zeroes_after_decimal_separator(&number) } else { String::new() },
        number.digits
    )
    .chars()
    .collect();
    let mut output: Vec<char> = Vec::new();
    let mut j = unscaled.len() as i64 - number.scale as i64 - 1;
    for i in (0..separator).rev() {
        let c = format[i];
        max_length += 1;
        match c {
            '9' | '0' => {
                if j >= 0 {
                    output.insert(0, unscaled[j as usize]);
                    j -= 1;
                } else if c == '0' && power.is_none() {
                    output.insert(0, '0');
                }
            }
            ',' | 'G' | 'g' => {
                if j >= 0 || (i > 0 && format[i - 1] == '0') {
                    output.insert(0, if c == ',' { ',' } else { local_grouping });
                }
            }
            'C' | 'c' => {
                output.splice(0..0, CURRENCY_CODE.chars());
                max_length += 6;
            }
            'L' | 'l' | 'U' | 'u' => {
                output.splice(0..0, CURRENCY_SYMBOL.chars());
                max_length += 9;
            }
            '$' => {
                output.splice(0..0, CURRENCY_SYMBOL.chars());
            }
            _ => return Err(invalid()),
        }
    }
    if j >= 0 {
        return Ok(pad("", format.len() + 1, '#', true));
    }
    if separator < format.len() {
        max_length += 1;
        let pt = format[separator];
        output.push(if pt == 'd' || pt == 'D' { local_decimal } else { pt });
        let mut j = unscaled.len() as i64 - number.scale as i64;
        for &c in &format[separator + 1..] {
            max_length += 1;
            if c == '9' || c == '0' {
                if j < unscaled.len() as i64 {
                    // a fraction of a number below one: its digits start after the leading zeros
                    output.push(if j >= 0 { unscaled[j as usize] } else { '0' });
                    j += 1;
                } else if c == '0' || fill_mode {
                    output.push('0');
                }
            } else {
                return Err(invalid());
            }
        }
    }
    let mut s: String = output.into_iter().collect();
    add_sign(&mut s, number.signum(), leading_sign, trailing_sign, trailing_minus, angle_brackets, fill_mode);
    if let Some(p) = power {
        s.push_str(&format!("E{}{}{}", if p < 0 { '-' } else { '+' }, if p.abs() < 10 { "0" } else { "" }, p.abs()));
    }
    if fill_mode {
        if power.is_some() {
            s.insert(0, ' ');
        } else {
            while s.chars().count() < max_length {
                s.insert(0, ' ');
            }
        }
    }
    Ok(s)
}

/// `zeroesAfterDecimalSeparator(number)`.
fn zeroes_after_decimal_separator(number: &BigDecimal) -> String {
    let s: Vec<char> = number.to_plain_string().chars().collect();
    let Some(idx) = s.iter().position(|c| *c == '.') else { return String::new() };
    let mut i = idx + 1;
    let mut all_zeroes = true;
    while i < s.len() {
        if s[i] != '0' {
            all_zeroes = false;
            break;
        }
        i += 1;
    }
    let n = if all_zeroes { s.len() - idx - 1 } else { i - 1 - idx };
    "0".repeat(n)
}

/// `addSign(...)`.
fn add_sign(
    output: &mut String,
    signum: i32,
    leading_sign: bool,
    trailing_sign: bool,
    trailing_minus: bool,
    angle_brackets: bool,
    fill_mode: bool,
) {
    if angle_brackets {
        if signum < 0 {
            output.insert(0, '<');
            output.push('>');
        } else if fill_mode {
            output.insert(0, ' ');
            output.push(' ');
        }
        return;
    }
    let sign = if signum == 0 {
        ""
    } else if signum < 0 {
        "-"
    } else if leading_sign || trailing_sign {
        "+"
    } else if fill_mode {
        " "
    } else {
        ""
    };
    if trailing_minus || trailing_sign {
        output.push_str(sign);
    } else {
        output.insert_str(0, sign);
    }
}

/// `toRomanNumeral(number)`.
fn to_roman_numeral(mut number: i32) -> String {
    let mut result = String::new();
    for (value, numeral) in ROMAN_VALUES.iter().zip(ROMAN_NUMERALS) {
        while number >= *value {
            result.push_str(numeral);
            number -= value;
        }
    }
    result
}

/// `toHex(number, format)`.
fn to_hex(number: &BigDecimal, format: &str) -> String {
    let fill_mode = !crate::util::string_utils::to_upper_english(format).starts_with("FM");
    let uppercase = !format.contains('x');
    let zero_padded = format.starts_with('0');
    let digits = format.chars().filter(|c| matches!(c, '0' | 'X' | 'x')).count();
    let i = int_value(&number.set_scale(0, Rounding::HalfUp));
    // Integer.toHexString: the two's complement of a negative number
    let mut hex = format!("{:x}", i as u32);
    if digits < hex.len() {
        hex = pad("", digits + 1, '#', true);
    } else {
        if uppercase {
            hex = hex.to_uppercase();
        }
        if zero_padded {
            hex = pad(&hex, digits, '0', false);
        }
        if fill_mode {
            hex = pad(&hex, format.chars().count() + 1, ' ', false);
        }
    }
    hex
}

/// `ToCharFunction.JULIAN_EPOCH`.
const JULIAN_EPOCH: i64 = -2_440_588;

/// `DateFormatSymbols.getInstance()` of the English locale: `getMonths()`.
const MONTHS: [&str; 12] = [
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
];
/// `getShortMonths()` with a trailing period removed (`getDateNames(SHORT_MONTHS)`).
const SHORT_MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
/// `getWeekdays()`, Sunday first.
const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
/// `getShortWeekdays()`, Sunday first.
const SHORT_WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
/// `getAmPmStrings()`.
const AM_PM: [&str; 2] = ["AM", "PM"];

/// `ToCharFunction.Capitalization`.
#[derive(Clone, Copy)]
enum Capitalization {
    Uppercase,
    Lowercase,
    Capitalize,
}

impl Capitalization {
    /// `toCapitalization(up1, up2)`.
    fn of(up1: Option<bool>, up2: Option<bool>) -> Capitalization {
        match (up1, up2) {
            (None, _) => Capitalization::Capitalize,
            (Some(u1), None) => {
                if u1 {
                    Capitalization::Uppercase
                } else {
                    Capitalization::Lowercase
                }
            }
            (Some(true), Some(u2)) => {
                if u2 {
                    Capitalization::Uppercase
                } else {
                    Capitalization::Capitalize
                }
            }
            (Some(false), Some(_)) => Capitalization::Lowercase,
        }
    }

    /// `apply(s)`.
    fn apply(self, s: &str) -> String {
        use crate::util::string_utils::{to_lower_english, to_upper_english};
        let mut chars = s.chars();
        let Some(first) = chars.next() else { return String::new() };
        match self {
            Capitalization::Uppercase => to_upper_english(s),
            Capitalization::Lowercase => to_lower_english(s),
            Capitalization::Capitalize => {
                let upper = first.to_uppercase().next().unwrap_or(first);
                let mut r = upper.to_string();
                r.push_str(&to_lower_english(chars.as_str()));
                r
            }
        }
    }
}

/// `Character.toUpperCase(char)`.
fn upper(c: char) -> char {
    let mut u = c.to_uppercase();
    match (u.next(), u.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

/// `containsAt(s, index, substrings)`: the capitalization of the first of `substrings` found at `index` of `s`
/// ignoring case, or `None`.
fn contains_at(s: &[char], index: usize, substrings: &[&str]) -> Option<Capitalization> {
    for sub in substrings {
        let sub: Vec<char> = sub.chars().collect();
        if index + sub.len() <= s.len() {
            let mut found = true;
            let (mut up1, mut up2): (Option<bool>, Option<bool>) = (None, None);
            for (i, &c2) in sub.iter().enumerate() {
                let c1 = s[index + i];
                if c1 != c2 && upper(c1) != upper(c2) {
                    found = false;
                    break;
                } else if c1.is_alphabetic() {
                    if up1.is_none() {
                        up1 = Some(c1.is_uppercase());
                    } else if up2.is_none() {
                        up2 = Some(c1.is_uppercase());
                    }
                }
            }
            if found {
                return Some(Capitalization::of(up1, up2));
            }
        }
    }
    None
}

/// `StringUtils.appendTwoDigits`.
fn two_digits(out: &mut String, n: i64) {
    if n < 10 {
        out.push('0');
    }
    out.push_str(&n.to_string());
}

/// `StringUtils.appendZeroPadded(out, digits, n)`.
fn zero_padded(out: &mut String, digits: usize, n: i64) {
    out.push_str(&format!("{n:0digits$}"));
}

/// `getTimeZone(session, value, tzd)`: `TZR` (`tzd` false) or `TZD`.
fn time_zone(v: &Value, tzd: bool) -> R<String> {
    match v {
        Value::TimestampTz { offset_seconds, .. } | Value::TimeTz { offset_seconds, .. } => {
            Ok(dt::time_zone_name_from_offset_seconds(*offset_seconds))
        }
        _ => {
            let tz = dt::current_time_zone();
            let id = tz.id();
            // TimeZoneProvider.getShortId: a fixed offset is its id; a region is formatted by "z" in English, at
            // the instant of the value (a TIME takes the current instant)
            if tzd && !tz.has_fixed_offset() && !(id == "UTC" || id == "GMT" || id.starts_with("UT")) {
                let epoch = match v {
                    Value::Time(_) => {
                        let (d, n, o) = dt::current_timestamp();
                        dt::get_epoch_seconds(d, n, o)
                    }
                    _ => {
                        let (d, n) = dt::date_and_time_from_value(v)?;
                        tz.epoch_seconds_of_zoned(d, n)
                    }
                };
                return Ok(zone_names::display_name(&id, tz.is_daylight_savings(epoch), false)
                    .map_or(id, str::to_string));
            }
            Ok(id)
        }
    }
}

/// `ToCharFunction.toCharDateTime(session, value, format, nlsParam)` (the NLS parameter is not used by H2).
pub fn to_char_date_time(value: &Value, format: Option<&str>) -> R<String> {
    let (date_value, time_nanos) = dt::date_and_time_from_value(value)?;
    let year = dt::year_from_date_value(date_value) as i64;
    let month_of_year = dt::month_from_date_value(date_value) as i64;
    let day_of_month = dt::day_from_date_value(date_value) as i64;
    let pos_year = year.abs();
    let total_seconds = time_nanos / 1_000_000_000;
    let nanos = time_nanos - total_seconds * 1_000_000_000;
    let mut second = total_seconds;
    let minute0 = second / 60;
    second -= minute0 * 60;
    let hour = minute0 / 60;
    let minute = minute0 - hour * 60;
    let h12 = (hour + 11) % 12 + 1;
    let is_am = hour < 12;
    let format_str = format.unwrap_or("DD-MON-YY HH.MI.SS.FF PM");
    let f: Vec<char> = format_str.chars().collect();
    let day_index = (dt::get_sunday_day_of_week(date_value) - 1) as usize;
    let iso_year = (dt::get_iso_week_year(date_value) as i64).abs();

    let mut out = String::new();
    let mut fill_mode = true;
    let mut i = 0;
    while i < f.len() {
        let ca = |subs: &[&str]| contains_at(&f, i, subs);
        // AD / BC
        if let Some(cap) = ca(&["A.D.", "B.C."]) {
            out.push_str(&cap.apply(if year > 0 { "A.D." } else { "B.C." }));
            i += 4;
        } else if let Some(cap) = ca(&["AD", "BC"]) {
            out.push_str(&cap.apply(if year > 0 { "AD" } else { "BC" }));
            i += 2;
        // AM / PM
        } else if let Some(cap) = ca(&["A.M.", "P.M."]) {
            out.push_str(&cap.apply(if is_am { "A.M." } else { "P.M." }));
            i += 4;
        } else if let Some(cap) = ca(&["AM", "PM"]) {
            out.push_str(&cap.apply(if is_am { "AM" } else { "PM" }));
            i += 2;
        // Long/short date/time format
        } else if ca(&["DL"]).is_some() {
            out.push_str(&format!(
                "{}, {} {}, ",
                WEEKDAYS[day_index],
                MONTHS[month_of_year as usize - 1],
                day_of_month
            ));
            zero_padded(&mut out, 4, pos_year);
            i += 2;
        } else if ca(&["DS"]).is_some() {
            two_digits(&mut out, month_of_year);
            out.push('/');
            two_digits(&mut out, day_of_month);
            out.push('/');
            zero_padded(&mut out, 4, pos_year);
            i += 2;
        } else if ca(&["TS"]).is_some() {
            out.push_str(&format!("{h12}:"));
            two_digits(&mut out, minute);
            out.push(':');
            two_digits(&mut out, second);
            out.push(' ');
            out.push_str(AM_PM[if is_am { 0 } else { 1 }]);
            i += 2;
        // Day
        } else if ca(&["DDD"]).is_some() {
            out.push_str(&dt::get_day_of_year(date_value).to_string());
            i += 3;
        } else if ca(&["DD"]).is_some() {
            two_digits(&mut out, day_of_month);
            i += 2;
        } else if let Some(cap) = ca(&["DY"]) {
            out.push_str(&cap.apply(SHORT_WEEKDAYS[day_index]));
            i += 2;
        } else if let Some(cap) = ca(&["DAY"]) {
            let mut day = WEEKDAYS[day_index].to_string();
            if fill_mode {
                day = pad(&day, "Wednesday".len(), ' ', true);
            }
            out.push_str(&cap.apply(&day));
            i += 3;
        } else if ca(&["D"]).is_some() {
            out.push_str(&(day_index + 1).to_string());
            i += 1;
        } else if ca(&["J"]).is_some() {
            out.push_str(&(dt::absolute_day_from_date_value(date_value) - JULIAN_EPOCH).to_string());
            i += 1;
        // Hours
        } else if ca(&["HH24"]).is_some() {
            two_digits(&mut out, hour);
            i += 4;
        } else if ca(&["HH12"]).is_some() {
            two_digits(&mut out, h12);
            i += 4;
        } else if ca(&["HH"]).is_some() {
            two_digits(&mut out, h12);
            i += 2;
        // Minutes
        } else if ca(&["MI"]).is_some() {
            two_digits(&mut out, minute);
            i += 2;
        // Seconds
        } else if ca(&["SSSSS"]).is_some() {
            out.push_str(&total_seconds.to_string());
            i += 5;
        } else if ca(&["SS"]).is_some() {
            two_digits(&mut out, second);
            i += 2;
        // Fractional seconds
        } else if ca(&["FF1", "FF2", "FF3", "FF4", "FF5", "FF6", "FF7", "FF8", "FF9"]).is_some() {
            let x = f[i + 2] as u32 as usize - '0' as usize;
            // Java's (int) (nanos * Math.pow(10, x - 9)); see tests/test_functions.rs for its x86/aarch64 FF4 case
            let ff = nanos / 10i64.pow(9 - x as u32);
            zero_padded(&mut out, x, ff);
            i += 3;
        } else if ca(&["FF"]).is_some() {
            zero_padded(&mut out, 9, nanos);
            i += 2;
        // Time zone
        } else if ca(&["TZR"]).is_some() {
            out.push_str(&time_zone(value, false)?);
            i += 3;
        } else if ca(&["TZD"]).is_some() {
            out.push_str(&time_zone(value, true)?);
            i += 3;
        } else if ca(&["TZH"]).is_some() {
            let hours = extract_date_time(value, TIMEZONE_HOUR)?;
            out.push(if hours < 0 { '-' } else { '+' });
            two_digits(&mut out, hours.abs() as i64);
            i += 3;
        } else if ca(&["TZM"]).is_some() {
            two_digits(&mut out, extract_date_time(value, TIMEZONE_MINUTE)?.abs() as i64);
            i += 3;
        // Week
        } else if ca(&["WW"]).is_some() {
            two_digits(&mut out, ((dt::get_day_of_year(date_value) - 1) / 7 + 1) as i64);
            i += 2;
        } else if ca(&["IW"]).is_some() {
            two_digits(&mut out, dt::get_iso_week_of_year(date_value) as i64);
            i += 2;
        } else if ca(&["W"]).is_some() {
            out.push_str(&((day_of_month - 1) / 7 + 1).to_string());
            i += 1;
        // Year
        } else if ca(&["Y,YYY"]).is_some() {
            // new DecimalFormat("#,###").format(posYear)
            let digits = pos_year.to_string();
            let mut grouped = String::new();
            for (k, c) in digits.chars().enumerate() {
                if k > 0 && (digits.len() - k) % 3 == 0 {
                    grouped.push(',');
                }
                grouped.push(c);
            }
            out.push_str(&grouped);
            i += 5;
        } else if ca(&["SYYYY"]).is_some() {
            // Should be <= 0, but Oracle prints negative years with off-by-one difference
            if year < 0 {
                out.push('-');
            }
            zero_padded(&mut out, 4, pos_year);
            i += 5;
        } else if ca(&["YYYY", "RRRR"]).is_some() {
            zero_padded(&mut out, 4, pos_year);
            i += 4;
        } else if ca(&["IYYY"]).is_some() {
            zero_padded(&mut out, 4, iso_year);
            i += 4;
        } else if ca(&["YYY"]).is_some() {
            zero_padded(&mut out, 3, pos_year % 1000);
            i += 3;
        } else if ca(&["IYY"]).is_some() {
            zero_padded(&mut out, 3, iso_year % 1000);
            i += 3;
        } else if ca(&["YY", "RR"]).is_some() {
            two_digits(&mut out, pos_year % 100);
            i += 2;
        } else if ca(&["IY"]).is_some() {
            two_digits(&mut out, iso_year % 100);
            i += 2;
        } else if ca(&["Y"]).is_some() {
            out.push_str(&(pos_year % 10).to_string());
            i += 1;
        } else if ca(&["I"]).is_some() {
            out.push_str(&(iso_year % 10).to_string());
            i += 1;
        // Month / quarter
        } else if let Some(cap) = ca(&["MONTH"]) {
            let mut month = MONTHS[month_of_year as usize - 1].to_string();
            if fill_mode {
                month = pad(&month, "September".len(), ' ', true);
            }
            out.push_str(&cap.apply(&month));
            i += 5;
        } else if let Some(cap) = ca(&["MON"]) {
            out.push_str(&cap.apply(SHORT_MONTHS[month_of_year as usize - 1]));
            i += 3;
        } else if ca(&["MM"]).is_some() {
            two_digits(&mut out, month_of_year);
            i += 2;
        } else if let Some(cap) = ca(&["RM"]) {
            out.push_str(&cap.apply(&to_roman_numeral(month_of_year as i32)));
            i += 2;
        } else if ca(&["Q"]).is_some() {
            out.push_str(&(1 + (month_of_year - 1) / 3).to_string());
            i += 1;
        // Local radix character
        } else if ca(&["X"]).is_some() {
            out.push('.');
            i += 1;
        // Format modifiers
        } else if ca(&["FM"]).is_some() {
            fill_mode = !fill_mode;
            i += 2;
        } else if ca(&["FX"]).is_some() {
            i += 2;
        // Literal text
        } else if f[i] == '"' {
            i += 1;
            while i < f.len() {
                let c = f[i];
                i += 1;
                if c == '"' {
                    break;
                }
                out.push(c);
            }
        } else if matches!(f[i], '-' | '/' | ',' | '.' | ';' | ':' | ' ') {
            out.push(f[i]);
            i += 1;
        // Anything else
        } else {
            return Err(DbException::get(message::INVALID_TO_CHAR_FORMAT, &[format_str]));
        }
    }
    Ok(out)
}
