//! `org.h2.mode.FunctionsMySQL`: `UNIX_TIMESTAMP`, `FROM_UNIXTIME` and `DATE` (`LAST_INSERT_ID` is a session
//! function, `Builtin::LastInsertId`). `FROM_UNIXTIME` formats through `java.text.SimpleDateFormat` with
//! `Locale.ENGLISH` in the JVM's default time zone, after the MySQL format letters are replaced by pattern letters.

use crate::message::{self, DbException};
use crate::util::date_time as dt;
use crate::util::zone_names;
use crate::value::Value;
use crate::value::ops::{self, Conversion};
use crate::value::type_info::TypeInfo;

type R<T> = Result<T, DbException>;

/// `FORMAT_REPLACE`.
const FORMAT_REPLACE: [(&str, &str); 24] = [
    ("%a", "EEE"),
    ("%b", "MMM"),
    ("%c", "MM"),
    ("%d", "dd"),
    ("%e", "d"),
    ("%H", "HH"),
    ("%h", "hh"),
    ("%I", "hh"),
    ("%i", "mm"),
    ("%j", "DDD"),
    ("%k", "H"),
    ("%l", "h"),
    ("%M", "MMMM"),
    ("%m", "MM"),
    ("%p", "a"),
    ("%r", "hh:mm:ss a"),
    ("%S", "ss"),
    ("%s", "ss"),
    ("%T", "HH:mm:ss"),
    ("%W", "EEEE"),
    ("%w", "F"),
    ("%Y", "yyyy"),
    ("%y", "yy"),
    ("%%", "%"),
];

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
const DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

fn pad(out: &mut String, v: i64, width: usize) {
    if v < 0 {
        out.push('-');
    }
    out.push_str(&format!("{:0width$}", v.unsigned_abs()));
}

/// `unixTimestamp(session, value)`: the seconds since the epoch, cut to an `int`.
pub fn unix_timestamp(v: Option<&Value>) -> R<Value> {
    let seconds = match v {
        None => {
            let (date_value, time_nanos, offset) = dt::current_timestamp();
            dt::absolute_day_from_date_value(date_value) * dt::SECONDS_PER_DAY + time_nanos / dt::NANOS_PER_SECOND
                - offset as i64
        }
        Some(Value::TimestampTz { date_value, time_nanos, offset_seconds }) => {
            dt::absolute_day_from_date_value(*date_value) * dt::SECONDS_PER_DAY + time_nanos / dt::NANOS_PER_SECOND
                - *offset_seconds as i64
        }
        Some(x) => match ops::convert_to(x, &TypeInfo::TIMESTAMP, Conversion::Convert, None)? {
            Value::Timestamp { date_value, time_nanos } => {
                dt::current_time_zone().epoch_seconds_from_local(date_value, time_nanos)
            }
            other => return Err(DbException::internal(&format!("TIMESTAMP expected: {other:?}"))),
        },
    };
    Ok(Value::Integer(seconds as i32))
}

/// `fromUnixTime(seconds[, format])`.
pub fn from_unix_time(seconds: i32, format: Option<&str>) -> R<Value> {
    let pattern = match format {
        None => "yyyy-MM-dd HH:mm:ss".to_string(),
        Some(f) => {
            let mut f = f.to_string();
            for (from, to) in FORMAT_REPLACE.iter() {
                f = f.replace(from, to);
            }
            f
        }
    };
    let epoch = seconds as i64;
    let offset = dt::current_time_zone().offset_utc(epoch) as i64;
    let local = epoch + offset;
    let day = local.div_euclid(dt::SECONDS_PER_DAY);
    let sec_of_day = local.rem_euclid(dt::SECONDS_PER_DAY);
    let date_value = dt::date_value_from_absolute_day(day);
    let (year, month, d) = (
        dt::year_from_date_value(date_value) as i64,
        dt::month_from_date_value(date_value),
        dt::day_from_date_value(date_value) as i64,
    );
    let (hour, minute, second) = (sec_of_day / 3600, sec_of_day / 60 % 60, sec_of_day % 60);
    // Monday = 1
    let dow = dt::get_day_of_week_from_absolute(day, 1) as usize;
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        out.push('\'');
                        i += 2;
                        continue;
                    }
                    break;
                }
                out.push(chars[i]);
                i += 1;
            }
            if i >= chars.len() {
                return Err(illegal("Unterminated quote"));
            }
            i += 1;
            continue;
        }
        if !c.is_ascii_alphabetic() {
            out.push(c);
            i += 1;
            continue;
        }
        let mut n = 1;
        while chars.get(i + n) == Some(&c) {
            n += 1;
        }
        i += n;
        match c {
            'G' => out.push_str("AD"),
            'y' => {
                if n == 2 {
                    pad(&mut out, year.rem_euclid(100), 2);
                } else {
                    pad(&mut out, year, n);
                }
            }
            'M' => match n {
                1 | 2 => pad(&mut out, month as i64, n),
                3 => out.push_str(&MONTHS[month as usize - 1][..3]),
                _ => out.push_str(MONTHS[month as usize - 1]),
            },
            'd' => pad(&mut out, d, n),
            'E' => {
                let name = DAYS[dow - 1];
                out.push_str(if n >= 4 { name } else { &name[..3] });
            }
            'H' => pad(&mut out, hour, n),
            'k' => pad(&mut out, if hour == 0 { 24 } else { hour }, n),
            'K' => pad(&mut out, hour % 12, n),
            'h' => pad(&mut out, if hour % 12 == 0 { 12 } else { hour % 12 }, n),
            'm' => pad(&mut out, minute, n),
            's' => pad(&mut out, second, n),
            'S' => pad(&mut out, 0, n),
            'a' => out.push_str(if hour < 12 { "AM" } else { "PM" }),
            'D' => pad(&mut out, dt::get_day_of_year(date_value) as i64, n),
            'F' => pad(&mut out, (d - 1) / 7 + 1, n),
            'u' => pad(&mut out, dow as i64, n),
            'Z' => {
                out.push(if offset < 0 { '-' } else { '+' });
                let a = offset.abs();
                out.push_str(&format!("{:02}{:02}", a / 3600, a / 60 % 60));
            }
            'w' | 'Y' => {
                // GregorianCalendar of Locale.ENGLISH: the week starts on Sunday, the first week has one day
                let doy = dt::get_day_of_year(date_value) as i64;
                // dow is Monday = 1 .. Sunday = 7; the Sunday-based index of a date is dow % 7
                let date_idx = (dow % 7) as i64;
                let jan1_idx = (date_idx - (doy - 1)).rem_euclid(7);
                let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
                let days_in_year = if leap { 366 } else { 365 };
                let (week, week_year) = if days_in_year - doy + 1 <= 6 - date_idx {
                    (1, year + 1)
                } else {
                    ((doy - 1 + jan1_idx) / 7 + 1, year)
                };
                if c == 'w' {
                    pad(&mut out, week, n);
                } else if n == 2 {
                    pad(&mut out, week_year.rem_euclid(100), 2);
                } else {
                    pad(&mut out, week_year, n);
                }
            }
            'W' => {
                let date_idx = (dow % 7) as i64;
                let first_idx = (date_idx - (d - 1)).rem_euclid(7);
                pad(&mut out, (d - 1 + first_idx) / 7 + 1, n);
            }
            'X' => {
                if n > 3 {
                    return Err(illegal(&format!("invalid ISO 8601 format: length={n}")));
                }
                if offset == 0 {
                    out.push('Z');
                } else {
                    out.push(if offset < 0 { '-' } else { '+' });
                    let a = offset.abs();
                    out.push_str(&format!("{:02}", a / 3600));
                    if n == 3 {
                        out.push(':');
                    }
                    if n >= 2 {
                        out.push_str(&format!("{:02}", a / 60 % 60));
                    }
                }
            }
            'z' => {
                let tz = dt::current_time_zone();
                let id = tz.id();
                let daylight = tz.is_daylight_savings(epoch);
                out.push_str(zone_names::display_name(&id, daylight, n >= 4).unwrap_or(&id));
            }
            _ => return Err(illegal(&format!("Illegal pattern character '{c}'"))),
        }
    }
    Ok(Value::Varchar(out))
}

fn illegal(msg: &str) -> DbException {
    DbException::get(message::GENERAL_ERROR_1, &[&format!("java.lang.IllegalArgumentException: {msg}")])
}

/// `DATE(value)`: a DATE as it is, anything else through TIMESTAMP, NULL when that conversion fails.
pub fn date(v: &Value) -> R<Value> {
    let ts = match v {
        Value::Date(_) => return Ok(v.clone()),
        Value::Timestamp { .. } | Value::TimestampTz { .. } => v.clone(),
        other => match ops::convert_to(other, &TypeInfo::TIMESTAMP, Conversion::Convert, None) {
            Ok(t) => t,
            Err(_) => return Ok(Value::Null),
        },
    };
    ops::convert_to(&ts, &TypeInfo::DATE, Conversion::Convert, None)
}
