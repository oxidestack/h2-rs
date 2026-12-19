//! `org.h2.util.DateTimeTemplate`: the SQL standard datetime templates of `CAST(... AS ... FORMAT template)`.

use crate::message::{self, DbException};
use crate::util::date_time as dt;
use crate::value::Value;
use crate::value::type_info::vt;

type R<T> = Result<T, DbException>;

// FieldType
const YEAR: usize = 0;
const ROUNDED_YEAR: usize = 1;
const MONTH: usize = 2;
const DAY_OF_MONTH: usize = 3;
const DAY_OF_YEAR: usize = 4;
const HOUR12: usize = 5;
const HOUR24: usize = 6;
const MINUTE: usize = 7;
const SECOND_OF_MINUTE: usize = 8;
const SECOND_OF_DAY: usize = 9;
const FRACTION: usize = 10;
const AMPM: usize = 11;
const TIME_ZONE_HOUR: usize = 12;
const TIME_ZONE_MINUTE: usize = 13;
const TIME_ZONE_SECOND: usize = 14;
const DELIMITER: usize = 15;

const NANOS_PER_SECOND: i64 = 1_000_000_000;
const NANOS_PER_MINUTE: i64 = 60 * NANOS_PER_SECOND;
const NANOS_PER_HOUR: i64 = 60 * NANOS_PER_MINUTE;
const UNSET: i32 = i32::MIN;

fn parse_error(s: &str) -> DbException {
    DbException::get(message::PARSE_ERROR_1, &[s])
}

/// `DateTimeTemplate.Scanner`.
struct Scanner<'a> {
    string: &'a str,
    chars: Vec<char>,
    offset: usize,
}

impl<'a> Scanner<'a> {
    fn new(string: &'a str) -> Scanner<'a> {
        Scanner { string, chars: string.chars().collect(), offset: 0 }
    }

    fn read_char(&mut self) -> Option<char> {
        let c = self.chars.get(self.offset).copied();
        if c.is_some() {
            self.offset += 1;
        }
        c
    }

    fn read_char_expect(&mut self, c: char) -> R<()> {
        if self.chars.get(self.offset) != Some(&c) {
            return Err(parse_error(self.string));
        }
        self.offset += 1;
        Ok(())
    }

    fn read_char_if(&mut self, c: char) -> bool {
        if self.chars.get(self.offset) == Some(&c) {
            self.offset += 1;
            return true;
        }
        false
    }

    fn read_positive_int(&mut self, digits: usize, delimited: bool) -> R<i32> {
        let start = self.offset;
        let end = if delimited {
            let mut end = start;
            while end < self.chars.len() && self.chars[end].is_ascii_digit() {
                end += 1;
            }
            if start == end {
                return Err(parse_error(self.string));
            }
            end
        } else {
            let end = start + digits;
            if end > self.chars.len() {
                return Err(parse_error(self.string));
            }
            end
        };
        self.offset = end;
        // StringUtils.parseUInt31
        let mut v: i64 = 0;
        for &c in &self.chars[start..end] {
            let Some(d) = c.to_digit(10) else { return Err(parse_error(self.string)) };
            v = v * 10 + d as i64;
            if v > i32::MAX as i64 {
                return Err(parse_error(self.string));
            }
        }
        Ok(v as i32)
    }

    fn read_nanos(&mut self, digits: usize, delimited: bool) -> R<i32> {
        let start = self.offset;
        let (mut nanos, mut mul) = (0i32, 100_000_000i32);
        let end;
        if delimited {
            let mut e = start;
            while e < self.chars.len() && self.chars[e].is_ascii_digit() {
                nanos += mul * (self.chars[e] as i32 - '0' as i32);
                mul /= 10;
                e += 1;
            }
            if start == e {
                return Err(parse_error(self.string));
            }
            end = e;
        } else {
            end = start + digits;
            if end > self.chars.len() {
                return Err(parse_error(self.string));
            }
            for &c in &self.chars[start..end] {
                if !c.is_ascii_digit() {
                    return Err(parse_error(self.string));
                }
                nanos += mul * (c as i32 - '0' as i32);
                mul /= 10;
            }
        }
        self.offset = end;
        Ok(nanos)
    }
}

/// A `Part`: a `Delimiter` (its character) or a `Field` (its type and digits).
#[derive(Clone, Copy, Debug)]
enum Part {
    Delimiter(char),
    Field(usize, usize),
}

impl Part {
    fn type_(self) -> usize {
        match self {
            Part::Delimiter(_) => DELIMITER,
            Part::Field(t, _) => t,
        }
    }

    fn format(self, b: &mut String, date_value: i64, time_nanos: i64, offset_seconds: i32) {
        let two = |b: &mut String, v: i64| b.push_str(&format!("{v:02}"));
        let padded = |b: &mut String, n: usize, v: i64| b.push_str(&format!("{v:0n$}"));
        let (t, digits) = match self {
            Part::Delimiter(c) => {
                b.push(c);
                return;
            }
            Part::Field(t, d) => (t, d),
        };
        match t {
            YEAR | ROUNDED_YEAR => {
                let mut y = dt::year_from_date_value(date_value) as i64;
                if y < 0 {
                    b.push('-');
                    y = -y;
                }
                match digits {
                    1 => y %= 10,
                    2 => y %= 100,
                    3 => y %= 1_000,
                    _ => {}
                }
                padded(b, digits, y);
            }
            MONTH => two(b, dt::month_from_date_value(date_value) as i64),
            DAY_OF_MONTH => two(b, dt::day_from_date_value(date_value) as i64),
            DAY_OF_YEAR => padded(b, 3, dt::get_day_of_year(date_value) as i64),
            HOUR12 => {
                let mut h = time_nanos / NANOS_PER_HOUR;
                if h == 0 {
                    h = 12;
                } else if h > 12 {
                    h -= 12;
                }
                two(b, h);
            }
            HOUR24 => two(b, time_nanos / NANOS_PER_HOUR),
            MINUTE => two(b, time_nanos / NANOS_PER_MINUTE % 60),
            SECOND_OF_MINUTE => two(b, time_nanos / NANOS_PER_SECOND % 60),
            SECOND_OF_DAY => padded(b, 5, time_nanos / NANOS_PER_SECOND),
            FRACTION => {
                // FRACTIONAL_SECONDS_TABLE[digits]
                let div = 10i64.pow(9 - digits as u32);
                padded(b, digits, time_nanos % NANOS_PER_SECOND / div);
            }
            AMPM => b.push_str(if time_nanos / NANOS_PER_HOUR < 12 { "A.M." } else { "P.M." }),
            TIME_ZONE_HOUR => {
                let mut h = offset_seconds / 3_600;
                if offset_seconds >= 0 {
                    b.push('+');
                } else {
                    h = -h;
                    b.push('-');
                }
                two(b, h as i64);
            }
            TIME_ZONE_MINUTE => two(b, (offset_seconds % 3_600 / 60).abs() as i64),
            TIME_ZONE_SECOND => two(b, (offset_seconds % 60).abs() as i64),
            _ => {}
        }
    }

    fn parse(self, target: &mut [i32; 15], s: &mut Scanner, delimited: bool, year: i32) -> R<()> {
        let (t, digits) = match self {
            Part::Delimiter(c) => return s.read_char_expect(c),
            Part::Field(t, d) => (t, d),
        };
        match t {
            YEAR | ROUNDED_YEAR => {
                let negative = s.read_char_if('-');
                if !negative {
                    s.read_char_if('+');
                }
                let mut v = s.read_positive_int(digits, delimited)?;
                if negative {
                    if digits < 4 || t == ROUNDED_YEAR {
                        return Err(parse_error(s.string));
                    }
                    v = -v;
                } else if digits < 4 {
                    if digits == 1 {
                        if v > 9 {
                            return Err(parse_error(s.string));
                        }
                        v += year / 10 * 10;
                    } else if digits == 2 {
                        if v > 99 {
                            return Err(parse_error(s.string));
                        }
                        v += year / 100 * 100;
                        // H2 2.3.230 also adds 100 to its local `year` when v < year - 49, which nothing reads
                        if t == ROUNDED_YEAR && v > year + 50 {
                            v -= 100;
                        }
                    } else if digits == 3 {
                        if v > 999 {
                            return Err(parse_error(s.string));
                        }
                        v += year / 1_000 * 1_000;
                    }
                }
                target[t] = v;
            }
            MONTH | DAY_OF_MONTH | DAY_OF_YEAR | HOUR12 | HOUR24 | MINUTE | SECOND_OF_MINUTE | SECOND_OF_DAY
            | TIME_ZONE_MINUTE | TIME_ZONE_SECOND => target[t] = s.read_positive_int(digits, delimited)?,
            FRACTION => target[FRACTION] = s.read_nanos(digits, delimited)?,
            AMPM => {
                let v = if s.read_char_if('A') {
                    0
                } else {
                    s.read_char_expect('P')?;
                    1
                };
                s.read_char_expect('.')?;
                s.read_char_expect('M')?;
                s.read_char_expect('.')?;
                target[AMPM] = v;
            }
            TIME_ZONE_HOUR => {
                let negative = s.read_char_if('-');
                if !negative && !s.read_char_if('+') {
                    s.read_char_expect(' ')?;
                }
                let v = s.read_positive_int(digits, delimited)?;
                if v > 18 {
                    return Err(parse_error(s.string));
                }
                target[TIME_ZONE_HOUR] = if negative { if v == 0 { -100 } else { -v } } else { v };
            }
            _ => {}
        }
        Ok(())
    }
}

/// `DateTimeTemplate`.
pub struct DateTimeTemplate {
    parts: Vec<Part>,
    contains_date: bool,
    contains_time: bool,
    contains_time_zone: bool,
}

fn check_used(used: u32, t: usize, template: &str) -> R<u32> {
    let n = used | (1 << t);
    if n == used {
        return Err(parse_error(template));
    }
    Ok(n)
}

impl DateTimeTemplate {
    /// `DateTimeTemplate.of(template)` (`parseTemplate`; H2's cache is not needed).
    pub fn of(template: &str) -> R<DateTimeTemplate> {
        let mut parts = Vec::new();
        let mut s = Scanner::new(template);
        let mut used = 0u32;
        while let Some(c) = s.read_char() {
            let part = match c {
                '-' | '.' | '/' | ',' | '\'' | ';' | ':' | ' ' => Part::Delimiter(c),
                'Y' => {
                    used = check_used(used, YEAR, template)?;
                    let digits = if s.read_char_if('Y') {
                        if s.read_char_if('Y') { if s.read_char_if('Y') { 4 } else { 3 } } else { 2 }
                    } else {
                        1
                    };
                    Part::Field(YEAR, digits)
                }
                'R' => {
                    // year and rounded year may not be used together: both are marked as YEAR
                    used = check_used(used, YEAR, template)?;
                    s.read_char_expect('R')?;
                    if s.read_char_if('R') {
                        s.read_char_expect('R')?;
                        Part::Field(ROUNDED_YEAR, 4)
                    } else {
                        Part::Field(ROUNDED_YEAR, 2)
                    }
                }
                'M' => {
                    if s.read_char_if('I') {
                        used = check_used(used, MINUTE, template)?;
                        Part::Field(MINUTE, 2)
                    } else {
                        s.read_char_expect('M')?;
                        used = check_used(used, MONTH, template)?;
                        Part::Field(MONTH, 2)
                    }
                }
                'D' => {
                    s.read_char_expect('D')?;
                    if s.read_char_if('D') {
                        used = check_used(used, DAY_OF_YEAR, template)?;
                        Part::Field(DAY_OF_YEAR, 3)
                    } else {
                        used = check_used(used, DAY_OF_MONTH, template)?;
                        Part::Field(DAY_OF_MONTH, 2)
                    }
                }
                'H' => {
                    s.read_char_expect('H')?;
                    if s.read_char_if('2') {
                        s.read_char_expect('4')?;
                        used = check_used(used, HOUR24, template)?;
                        Part::Field(HOUR24, 2)
                    } else {
                        if s.read_char_if('1') {
                            s.read_char_expect('2')?;
                        }
                        used = check_used(used, HOUR12, template)?;
                        Part::Field(HOUR12, 2)
                    }
                }
                'S' => {
                    s.read_char_expect('S')?;
                    if s.read_char_if('S') {
                        s.read_char_expect('S')?;
                        s.read_char_expect('S')?;
                        used = check_used(used, SECOND_OF_DAY, template)?;
                        Part::Field(SECOND_OF_DAY, 5)
                    } else {
                        used = check_used(used, SECOND_OF_MINUTE, template)?;
                        Part::Field(SECOND_OF_MINUTE, 2)
                    }
                }
                'F' => {
                    s.read_char_expect('F')?;
                    let d = match s.read_char() {
                        Some(c @ '1'..='9') => c as usize - '0' as usize,
                        _ => return Err(parse_error(template)),
                    };
                    used = check_used(used, FRACTION, template)?;
                    Part::Field(FRACTION, d)
                }
                'A' | 'P' => {
                    s.read_char_expect('.')?;
                    s.read_char_expect('M')?;
                    s.read_char_expect('.')?;
                    used = check_used(used, AMPM, template)?;
                    Part::Field(AMPM, 4)
                }
                'T' => {
                    s.read_char_expect('Z')?;
                    if s.read_char_if('H') {
                        used = check_used(used, TIME_ZONE_HOUR, template)?;
                        Part::Field(TIME_ZONE_HOUR, 2)
                    } else if s.read_char_if('M') {
                        used = check_used(used, TIME_ZONE_MINUTE, template)?;
                        Part::Field(TIME_ZONE_MINUTE, 2)
                    } else {
                        s.read_char_expect('S')?;
                        used = check_used(used, TIME_ZONE_SECOND, template)?;
                        Part::Field(TIME_ZONE_SECOND, 2)
                    }
                }
                _ => return Err(parse_error(template)),
            };
            parts.push(part);
        }
        let has = |t: usize| used & (1 << t) != 0;
        if (has(DAY_OF_YEAR) && (has(MONTH) || has(DAY_OF_MONTH)))
            || (has(HOUR12) != has(AMPM))
            || (has(HOUR24) && has(HOUR12))
            || (has(SECOND_OF_DAY) && (has(HOUR12) || has(HOUR24) || has(MINUTE) || has(SECOND_OF_MINUTE)))
            || (has(TIME_ZONE_SECOND) && !has(TIME_ZONE_MINUTE))
            || (has(TIME_ZONE_MINUTE) && !has(TIME_ZONE_HOUR))
        {
            return Err(parse_error(template));
        }
        Ok(DateTimeTemplate {
            parts,
            contains_date: has(YEAR) || has(MONTH) || has(DAY_OF_MONTH) || has(DAY_OF_YEAR),
            contains_time: has(HOUR24)
                || has(HOUR12)
                || has(MINUTE)
                || has(SECOND_OF_MINUTE)
                || has(SECOND_OF_DAY)
                || has(AMPM),
            contains_time_zone: has(TIME_ZONE_HOUR) || has(TIME_ZONE_MINUTE) || has(TIME_ZONE_SECOND),
        })
    }

    /// `format(value)`: `None` for NULL.
    pub fn format(&self, value: &Value) -> R<Option<String>> {
        let (date_value, nanos, offset) = match value {
            Value::Null => return Ok(None),
            Value::Date(d) => {
                if self.contains_time || self.contains_time_zone {
                    return Err(parse_error("time or time zone fields with DATE"));
                }
                (*d, 0, 0)
            }
            Value::Time(n) => {
                if self.contains_date || self.contains_time_zone {
                    return Err(parse_error("date or time zone fields with TIME"));
                }
                (0, *n, 0)
            }
            Value::TimeTz { nanos, offset_seconds } => {
                if self.contains_date {
                    return Err(parse_error("date fields with TIME WITH TIME ZONE"));
                }
                (0, *nanos, *offset_seconds)
            }
            Value::Timestamp { date_value, time_nanos } => {
                if self.contains_time_zone {
                    return Err(parse_error("time zone fields with TIMESTAMP"));
                }
                (*date_value, *time_nanos, 0)
            }
            Value::TimestampTz { date_value, time_nanos, offset_seconds } => {
                (*date_value, *time_nanos, *offset_seconds)
            }
            v => {
                return Err(DbException::get(
                    message::FEATURE_NOT_SUPPORTED_1,
                    &[&crate::value::ops::type_of(v).sql()],
                ));
            }
        };
        let mut b = String::new();
        for p in &self.parts {
            p.format(&mut b, date_value, nanos, offset);
        }
        Ok(Some(b))
    }

    /// `parse(string, targetType, provider)`: a value of the target's value type.
    pub fn parse(&self, string: &str, target_type: i32) -> R<Value> {
        let year_month = || {
            let dv = dt::current_timestamp().0;
            (dt::year_from_date_value(dv), dt::month_from_date_value(dv))
        };
        Ok(match target_type {
            vt::DATE => {
                if self.contains_time || self.contains_time_zone {
                    return Err(parse_error("time or time zone fields with DATE"));
                }
                let ym = year_month();
                Value::Date(construct_date(&self.parse_fields(string, ym.0)?, ym)?)
            }
            vt::TIME => {
                if self.contains_date || self.contains_time_zone {
                    return Err(parse_error("date or time zone fields with TIME"));
                }
                Value::Time(construct_time(&self.parse_fields(string, 0)?)?)
            }
            vt::TIME_TZ => {
                if self.contains_date {
                    return Err(parse_error("date fields with TIME WITH TIME ZONE"));
                }
                let t = self.parse_fields(string, 0)?;
                Value::TimeTz { nanos: construct_time(&t)?, offset_seconds: construct_offset(&t)? }
            }
            vt::TIMESTAMP => {
                if self.contains_time_zone {
                    return Err(parse_error("time zone fields with TIMESTAMP"));
                }
                let ym = year_month();
                let t = self.parse_fields(string, ym.0)?;
                Value::Timestamp { date_value: construct_date(&t, ym)?, time_nanos: construct_time(&t)? }
            }
            vt::TIMESTAMP_TZ => {
                let ym = year_month();
                let t = self.parse_fields(string, ym.0)?;
                Value::TimestampTz {
                    date_value: construct_date(&t, ym)?,
                    time_nanos: construct_time(&t)?,
                    offset_seconds: construct_offset(&t)?,
                }
            }
            t => {
                return Err(DbException::get(
                    message::FEATURE_NOT_SUPPORTED_1,
                    &[crate::value::type_info::type_name(t)],
                ));
            }
        })
    }

    fn parse_fields(&self, string: &str, year: i32) -> R<[i32; 15]> {
        let mut target = [UNSET; 15];
        let mut s = Scanner::new(string);
        let l = self.parts.len().wrapping_sub(1);
        let bit = |t: usize| 1u32 << t;
        for (i, part) in self.parts.iter().enumerate() {
            let t = part.type_();
            let left = i == 0
                || bit(t) & (bit(AMPM) | bit(TIME_ZONE_HOUR)) != 0
                || bit(self.parts[i - 1].type_()) & (bit(DELIMITER) | bit(AMPM)) != 0;
            let right = i == l
                || t == AMPM
                || bit(self.parts[i + 1].type_()) & (bit(DELIMITER) | bit(AMPM) | bit(TIME_ZONE_HOUR)) != 0;
            part.parse(&mut target, &mut s, left && right, year)?;
        }
        Ok(target)
    }
}

fn construct_date(target: &[i32; 15], (cur_year, cur_month): (i32, i32)) -> R<i64> {
    let mut year = target[YEAR];
    if year == UNSET {
        year = target[ROUNDED_YEAR];
    }
    if year == UNSET {
        year = cur_year;
    }
    let day_of_year = target[DAY_OF_YEAR];
    if day_of_year != UNSET {
        if day_of_year < 1 || day_of_year > if dt::is_leap_year(year) { 366 } else { 365 } {
            return Err(parse_error(&format!("Day of year {day_of_year}")));
        }
        return Ok(dt::date_value_from_absolute_day(dt::absolute_day_from_year(year as i64) + day_of_year as i64 - 1));
    }
    let month = if target[MONTH] == UNSET { cur_month } else { target[MONTH] };
    let day = if target[DAY_OF_MONTH] == UNSET { 1 } else { target[DAY_OF_MONTH] };
    if !dt::is_valid_date(year, month, day) {
        return Err(parse_error(&format!("Invalid date, year={year}, month={month}, day={day}")));
    }
    Ok(dt::date_value_of(year as i64, month, day))
}

fn construct_time(target: &[i32; 15]) -> R<i64> {
    let mut second_of_day = target[SECOND_OF_DAY];
    if second_of_day == UNSET {
        let mut hour = target[HOUR24];
        if hour == UNSET {
            hour = target[HOUR12];
            if hour == UNSET {
                hour = 0;
            } else {
                if !(1..=12).contains(&hour) {
                    return Err(parse_error(&format!("Hour(12) {hour}")));
                }
                if hour == 12 {
                    hour = 0;
                }
                hour += target[AMPM] * 12;
            }
        } else if !(0..=23).contains(&hour) {
            return Err(parse_error(&format!("Hour(24) {hour}")));
        }
        let minute = match target[MINUTE] {
            UNSET => 0,
            m if !(0..=59).contains(&m) => return Err(parse_error(&format!("Minute {m}"))),
            m => m,
        };
        let second = match target[SECOND_OF_MINUTE] {
            UNSET => 0,
            s if !(0..=59).contains(&s) => return Err(parse_error(&format!("Second of minute {s}"))),
            s => s,
        };
        second_of_day = (hour * 60 + minute) * 60 + second;
    } else if second_of_day < 0 || second_of_day >= 86_400 {
        return Err(parse_error(&format!("Second of day {second_of_day}")));
    }
    let fraction = if target[FRACTION] == UNSET { 0 } else { target[FRACTION] };
    Ok(second_of_day as i64 * NANOS_PER_SECOND + fraction as i64)
}

fn construct_offset(target: &[i32; 15]) -> R<i32> {
    let mut hour = target[TIME_ZONE_HOUR];
    if hour == UNSET {
        return Ok(0);
    }
    let negative = hour < 0;
    if negative {
        hour = if hour == -100 { 0 } else { -hour };
    }
    let minute = match target[TIME_ZONE_MINUTE] {
        UNSET => 0,
        m if m > 59 => return Err(parse_error(&format!("Time zone minute {m}"))),
        m => m,
    };
    let second = match target[TIME_ZONE_SECOND] {
        UNSET => 0,
        s if s > 59 => return Err(parse_error(&format!("Time zone second {s}"))),
        s => s,
    };
    let offset = (hour * 60 + minute) * 60 + second;
    if offset > 18 * 60 * 60 {
        return Err(parse_error("Time zone offset is too large"));
    }
    Ok(if negative { -offset } else { offset })
}
