//! `org.h2.util.DateTimeUtils` and `org.h2.util.TimeZoneProvider`, plus the `CastDataProvider` of the running
//! command (the session's time zone and current timestamp), which H2 passes to every conversion and which is a
//! thread-local here.

use std::cell::RefCell;
use std::sync::Arc;

use super::zone_rules::ZoneRules;
use crate::message::{self, DbException};
use crate::value::Value;

pub const MILLIS_PER_DAY: i64 = 24 * 60 * 60 * 1000;
pub const SECONDS_PER_DAY: i64 = 24 * 60 * 60;
pub const NANOS_PER_SECOND: i64 = 1_000_000_000;
pub const NANOS_PER_MINUTE: i64 = 60 * NANOS_PER_SECOND;
pub const NANOS_PER_HOUR: i64 = 60 * NANOS_PER_MINUTE;
pub const NANOS_PER_DAY: i64 = MILLIS_PER_DAY * 1_000_000;
pub const SHIFT_YEAR: i32 = 9;
pub const SHIFT_MONTH: i32 = 5;
pub const EPOCH_DATE_VALUE: i64 = (1970 << SHIFT_YEAR) + (1 << SHIFT_MONTH) + 1;
pub const MIN_DATE_VALUE: i64 = (-1_000_000_000i64 << SHIFT_YEAR) + (1 << SHIFT_MONTH) + 1;
pub const MAX_DATE_VALUE: i64 = (1_000_000_000i64 << SHIFT_YEAR) + (12 << SHIFT_MONTH) + 31;
const NORMAL_DAYS_PER_MONTH: [i32; 13] = [0, 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
pub const FRACTIONAL_SECONDS_TABLE: [i64; 10] =
    [1_000_000_000, 100_000_000, 10_000_000, 1_000_000, 100_000, 10_000, 1_000, 100, 10, 1];

// -----------------------------------------------------------------------------------------------------------
// TimeZoneProvider

/// `TimeZoneProvider`: a fixed offset (`Simple`) or a region zone (`WithTimeZone`).
#[derive(Clone, Debug, PartialEq)]
pub enum TimeZoneProvider {
    Simple(i32),
    WithTimeZone(Arc<ZoneRules>),
}

/// `WithTimeZone.SECONDS_PER_PERIOD`.
const SECONDS_PER_PERIOD: i64 = 146_097 * 60 * 60 * 24;
const SECONDS_PER_YEAR: i64 = SECONDS_PER_PERIOD / 400;

/// `ZoneId.SHORT_IDS`.
const SHORT_IDS: [(&str, &str); 28] = [
    ("ACT", "Australia/Darwin"),
    ("AET", "Australia/Sydney"),
    ("AGT", "America/Argentina/Buenos_Aires"),
    ("ART", "Africa/Cairo"),
    ("AST", "America/Anchorage"),
    ("BET", "America/Sao_Paulo"),
    ("BST", "Asia/Dhaka"),
    ("CAT", "Africa/Harare"),
    ("CNT", "America/St_Johns"),
    ("CST", "America/Chicago"),
    ("CTT", "Asia/Shanghai"),
    ("EAT", "Africa/Addis_Ababa"),
    ("ECT", "Europe/Paris"),
    ("IET", "America/Indiana/Indianapolis"),
    ("IST", "Asia/Kolkata"),
    ("JST", "Asia/Tokyo"),
    ("MIT", "Pacific/Apia"),
    ("NET", "Asia/Yerevan"),
    ("NST", "Pacific/Auckland"),
    ("PLT", "Asia/Karachi"),
    ("PNT", "America/Phoenix"),
    ("PRT", "America/Puerto_Rico"),
    ("PST", "America/Los_Angeles"),
    ("SST", "Pacific/Guadalcanal"),
    ("VST", "Asia/Ho_Chi_Minh"),
    ("EST", "-05:00"),
    ("MST", "-07:00"),
    ("HST", "-10:00"),
];

impl TimeZoneProvider {
    pub const UTC: TimeZoneProvider = TimeZoneProvider::Simple(0);

    /// `ofOffset(offset)`.
    pub fn of_offset(offset: i32) -> Result<TimeZoneProvider, String> {
        if !(-18 * 3600..=18 * 3600).contains(&offset) {
            return Err(format!("Time zone offset {offset} seconds is out of range"));
        }
        Ok(TimeZoneProvider::Simple(offset))
    }

    /// `ofId(id)`.
    pub fn of_id(id: &str) -> Result<TimeZoneProvider, String> {
        let b: Vec<char> = id.chars().collect();
        let length = b.len();
        if length == 1 && b[0] == 'Z' {
            return Ok(TimeZoneProvider::UTC);
        }
        let mut index = 0;
        if id.starts_with("GMT") || id.starts_with("UTC") {
            if length == 3 {
                return Ok(TimeZoneProvider::UTC);
            }
            index = 3;
        }
        if length > index {
            let mut negative = false;
            let mut c = b[index];
            if length > index + 1 {
                if c == '+' {
                    index += 1;
                    c = b[index];
                } else if c == '-' {
                    negative = true;
                    index += 1;
                    c = b[index];
                }
            }
            let digit = |c: char| c.is_ascii_digit();
            if index != 3 && digit(c) {
                let mut hour = c as i32 - '0' as i32;
                index += 1;
                if index < length && digit(b[index]) {
                    hour = hour * 10 + b[index] as i32 - '0' as i32;
                    index += 1;
                }
                let sign = |o: i32| if negative { -o } else { o };
                if index == length {
                    return TimeZoneProvider::of_offset(sign(hour * 3600));
                }
                if b[index] == ':' {
                    index += 1;
                    if index < length && digit(b[index]) {
                        let mut minute = b[index] as i32 - '0' as i32;
                        index += 1;
                        if index < length && digit(b[index]) {
                            minute = minute * 10 + b[index] as i32 - '0' as i32;
                            index += 1;
                        }
                        if index == length {
                            return TimeZoneProvider::of_offset(sign((hour * 60 + minute) * 60));
                        }
                        if b[index] == ':' {
                            index += 1;
                            if index < length && digit(b[index]) {
                                let mut second = b[index] as i32 - '0' as i32;
                                index += 1;
                                if index < length && digit(b[index]) {
                                    second = second * 10 + b[index] as i32 - '0' as i32;
                                    index += 1;
                                }
                                if index == length {
                                    return TimeZoneProvider::of_offset(sign((hour * 60 + minute) * 60 + second));
                                }
                            }
                        }
                    }
                }
            }
            if index > 0 {
                return Err(id.to_string());
            }
        }
        // ZoneId.of(id, SHORT_IDS)
        let id = SHORT_IDS.iter().find(|(k, _)| *k == id).map(|(_, v)| *v).unwrap_or(id);
        if id.starts_with('+') || id.starts_with('-') {
            return TimeZoneProvider::of_id(id);
        }
        match ZoneRules::load(id) {
            Some(z) => Ok(TimeZoneProvider::WithTimeZone(z)),
            None => Err(format!("Unknown time-zone ID: {id}")),
        }
    }

    /// `getDefault()`.
    pub fn get_default() -> TimeZoneProvider {
        match ZoneRules::system_default() {
            Some(z) if z.is_fixed_offset() => TimeZoneProvider::Simple(z.offset_utc(0)),
            Some(z) => TimeZoneProvider::WithTimeZone(z),
            None => TimeZoneProvider::UTC,
        }
    }

    pub fn has_fixed_offset(&self) -> bool {
        matches!(self, TimeZoneProvider::Simple(_))
    }

    /// `getTimeZoneOffsetUTC(epochSeconds)`.
    pub fn offset_utc(&self, mut epoch_seconds: i64) -> i32 {
        match self {
            TimeZoneProvider::Simple(o) => *o,
            TimeZoneProvider::WithTimeZone(z) => {
                if epoch_seconds > 31_556_889_832_715_999 {
                    epoch_seconds -= SECONDS_PER_PERIOD;
                } else if epoch_seconds < -31_557_014_135_532_000 {
                    epoch_seconds += SECONDS_PER_PERIOD;
                }
                z.offset_utc(epoch_seconds)
            }
        }
    }

    fn year_for_calendar(year: i32) -> i32 {
        if year > 999_999_999 {
            year - 400
        } else if year < -999_999_999 {
            year + 400
        } else {
            year
        }
    }

    fn local_seconds(date_value: i64, time_nanos: i64) -> (i64, i32) {
        let year = year_from_date_value(date_value);
        let yfc = TimeZoneProvider::year_for_calendar(year);
        let dv = date_value_of(yfc as i64, month_from_date_value(date_value), day_from_date_value(date_value));
        (absolute_day_from_date_value(dv) * SECONDS_PER_DAY + time_nanos / NANOS_PER_SECOND, year - yfc)
    }

    /// `getTimeZoneOffsetLocal(dateValue, timeNanos)`.
    pub fn offset_local(&self, date_value: i64, time_nanos: i64) -> i32 {
        match self {
            TimeZoneProvider::Simple(o) => *o,
            TimeZoneProvider::WithTimeZone(z) => {
                z.offset_local(TimeZoneProvider::local_seconds(date_value, time_nanos).0)
            }
        }
    }

    /// `getEpochSecondsFromLocal(dateValue, timeNanos)`.
    pub fn epoch_seconds_from_local(&self, date_value: i64, time_nanos: i64) -> i64 {
        match self {
            TimeZoneProvider::Simple(o) => get_epoch_seconds(date_value, time_nanos, *o),
            TimeZoneProvider::WithTimeZone(z) => {
                let (local, year_diff) = TimeZoneProvider::local_seconds(date_value, time_nanos);
                let off = z.offset_local(local);
                local - off as i64 + year_diff as i64 * SECONDS_PER_YEAR
            }
        }
    }

    /// The instant of `ZonedDateTime.of(local, zone)`: in an overlap the earlier offset, in a gap the local time
    /// is moved forward by the gap, so the instant is the local time less the offset before the transition.
    pub fn epoch_seconds_of_zoned(&self, date_value: i64, time_nanos: i64) -> i64 {
        match self {
            TimeZoneProvider::Simple(_) => self.epoch_seconds_from_local(date_value, time_nanos),
            TimeZoneProvider::WithTimeZone(z) => {
                let (local, year_diff) = TimeZoneProvider::local_seconds(date_value, time_nanos);
                let base = local + year_diff as i64 * SECONDS_PER_YEAR;
                // the offset valid at the instant the larger offset gives: the offset itself, or in a gap the one
                // before the transition
                base - self.offset_utc(base - z.offset_local(local) as i64) as i64
            }
        }
    }

    /// `ZoneRules.isDaylightSavings(Instant)` of the zone; a fixed offset never is.
    pub fn is_daylight_savings(&self, epoch_seconds: i64) -> bool {
        match self {
            TimeZoneProvider::Simple(_) => false,
            TimeZoneProvider::WithTimeZone(z) => z.is_daylight_savings(epoch_seconds),
        }
    }

    /// `getId()`.
    pub fn id(&self) -> String {
        match self {
            TimeZoneProvider::Simple(o) => time_zone_name_from_offset_seconds(*o),
            TimeZoneProvider::WithTimeZone(z) => z.id.clone(),
        }
    }
}

// -----------------------------------------------------------------------------------------------------------
// the cast data provider of the running command

/// `CastDataProvider`: the session's time zone and the current command's timestamp.
#[derive(Clone, Debug)]
pub struct CastProvider {
    pub time_zone: TimeZoneProvider,
    /// `currentTimestamp()` (a `TimestampTz`), if already taken.
    pub current_timestamp: Option<Value>,
    /// `session.getMode()`.
    pub mode: &'static crate::engine::mode::Mode,
    /// `session.getCurrentSchemaName()`.
    pub current_schema: String,
    /// `session.getCurrentCommand().toString()`: the SQL of the running command.
    pub command_sql: Option<String>,
}

thread_local! {
    static PROVIDER: RefCell<Vec<CastProvider>> = const { RefCell::new(Vec::new()) };
    static DEFAULT_ZONE: RefCell<Option<TimeZoneProvider>> = const { RefCell::new(None) };
}

/// `DateTimeUtils.getTimeZone()`: the JVM default time zone.
pub fn default_time_zone() -> TimeZoneProvider {
    DEFAULT_ZONE.with(|d| d.borrow_mut().get_or_insert_with(TimeZoneProvider::get_default).clone())
}

/// Runs `f` with `p` as the cast data provider.
pub fn with_provider<T>(p: CastProvider, f: impl FnOnce() -> T) -> T {
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            PROVIDER.with(|s| s.borrow_mut().pop());
        }
    }
    PROVIDER.with(|s| s.borrow_mut().push(p));
    let _pop = Pop;
    f()
}

/// `provider.currentTimeZone()`.
pub fn current_time_zone() -> TimeZoneProvider {
    PROVIDER.with(|s| s.borrow().last().map(|p| p.time_zone.clone())).unwrap_or_else(default_time_zone)
}

/// `session.getCurrentSchemaName()` of the running command (`PUBLIC` outside one).
pub fn current_schema() -> String {
    PROVIDER.with(|s| s.borrow().last().map(|p| p.current_schema.clone())).unwrap_or_else(|| "PUBLIC".to_string())
}

/// The SQL of the running command (`Command.toString()`), if one runs.
pub fn current_command_sql() -> Option<String> {
    PROVIDER.with(|s| s.borrow().last().and_then(|p| p.command_sql.clone()))
}

/// `session.getMode()` of the running command (REGULAR outside one).
pub fn current_mode() -> &'static crate::engine::mode::Mode {
    PROVIDER.with(|s| s.borrow().last().map(|p| p.mode)).unwrap_or_else(crate::engine::mode::Mode::regular)
}

/// `provider.currentTimestamp()`: `(dateValue, timeNanos, offsetSeconds)`.
pub fn current_timestamp() -> (i64, i64, i32) {
    let v = PROVIDER.with(|s| {
        let mut s = s.borrow_mut();
        match s.last_mut() {
            Some(p) => p.current_timestamp.get_or_insert_with(|| now_in(&p.time_zone)).clone(),
            None => now_in(&default_time_zone()),
        }
    });
    match v {
        Value::TimestampTz { date_value, time_nanos, offset_seconds } => (date_value, time_nanos, offset_seconds),
        _ => (EPOCH_DATE_VALUE, 0, 0),
    }
}

/// `DateTimeUtils.currentTimestamp(timeZone)` (an `Instant.now()` with microsecond resolution, as the JDK
/// clock gives on Linux).
pub fn now_in(tz: &TimeZoneProvider) -> Value {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let mut second = now.as_secs() as i64;
    let nano = (now.subsec_nanos() / 1000 * 1000) as i64;
    let offset = tz.offset_utc(second);
    second += offset as i64;
    Value::TimestampTz {
        date_value: date_value_from_absolute_day(second.div_euclid(SECONDS_PER_DAY)),
        time_nanos: second.rem_euclid(SECONDS_PER_DAY) * NANOS_PER_SECOND + nano,
        offset_seconds: offset,
    }
}

// -----------------------------------------------------------------------------------------------------------
// parsing

fn parse_uint31(s: &[u8], start: usize, end: usize) -> Result<i32, String> {
    if end > s.len() || start >= end {
        return Err(String::from_utf8_lossy(s).into_owned());
    }
    let mut r: i64 = 0;
    for &c in &s[start..end] {
        if !c.is_ascii_digit() {
            return Err(String::from_utf8_lossy(s).into_owned());
        }
        r = r * 10 + (c - b'0') as i64;
        if r > i32::MAX as i64 {
            return Err(String::from_utf8_lossy(s).into_owned());
        }
    }
    Ok(r as i32)
}

fn index_of(s: &[u8], c: u8, from: usize) -> Option<usize> {
    s.get(from..)?.iter().position(|&x| x == c).map(|p| p + from)
}

/// `Integer.parseInt(s, start, end, 10)`.
fn parse_int(s: &[u8], start: usize, end: usize) -> Result<i64, String> {
    let t = std::str::from_utf8(s.get(start..end).ok_or("range")?).map_err(|e| e.to_string())?;
    let v: i64 = t.parse().map_err(|_| t.to_string())?;
    if v < i32::MIN as i64 || v > i32::MAX as i64 {
        return Err(t.to_string());
    }
    Ok(v)
}

/// `parseDateValue(s, start, end)`.
pub fn parse_date_value(s: &[u8], mut start: usize, end: usize) -> Result<i64, String> {
    let err = || String::from_utf8_lossy(s).into_owned();
    if s.get(start) == Some(&b'+') {
        start += 1;
    }
    let (y_end, m_start, m_end, d_start);
    match index_of(s, b'-', start + 1) {
        Some(ye) => {
            y_end = ye;
            m_start = ye + 1;
            match index_of(s, b'-', m_start) {
                Some(me) if me > m_start => {
                    m_end = me;
                    d_start = me + 1;
                }
                _ => return Err(err()),
            }
        }
        None => {
            if end < start + 4 {
                return Err(err());
            }
            m_end = end - 2;
            d_start = end - 2;
            y_end = m_end - 2;
            m_start = y_end;
            if y_end < start + 3 {
                return Err(err());
            }
        }
    }
    let year = parse_int(s, start, y_end)?;
    let month = parse_uint31(s, m_start, m_end)?;
    let day = parse_uint31(s, d_start, end)?;
    if !is_valid_date(year as i32, month, day) {
        return Err(format!("{year}-{month}-{day}"));
    }
    Ok(date_value_of(year, month, day))
}

/// `parseTimeNanos(s, start, end)` (the separators are searched to the end of `s`, as in H2).
pub fn parse_time_nanos(s: &[u8], start: usize, end: usize) -> Result<i64, String> {
    let err = || String::from_utf8_lossy(s).into_owned();
    let (h_end, m_start, m_end, s_start, s_end): (usize, usize, usize, Option<usize>, Option<usize>);
    match index_of(s, b':', start) {
        Some(he) => {
            h_end = he;
            m_start = he + 1;
            match index_of(s, b':', m_start) {
                Some(me) => {
                    m_end = me;
                    s_start = Some(me + 1);
                    s_end = index_of(s, b'.', me + 1);
                }
                None => {
                    m_end = end;
                    s_start = None;
                    s_end = None;
                }
            }
        }
        None => match index_of(s, b'.', start) {
            None => {
                h_end = start + 2;
                m_start = h_end;
                m_end = m_start + 2;
                let len = end.wrapping_sub(start);
                if len == 6 {
                    s_start = Some(m_end);
                    s_end = None;
                } else if len == 4 {
                    s_start = None;
                    s_end = None;
                } else {
                    return Err(err());
                }
            }
            Some(t) if t >= start + 6 => {
                if t - start != 6 {
                    return Err(err());
                }
                h_end = start + 2;
                m_start = h_end;
                m_end = m_start + 2;
                s_start = Some(m_end);
                s_end = Some(t);
            }
            Some(t) => {
                h_end = t;
                m_start = t + 1;
                match index_of(s, b'.', m_start) {
                    Some(me) if me > m_start => {
                        m_end = me;
                        s_start = Some(me + 1);
                        s_end = index_of(s, b'.', me + 1);
                    }
                    _ => return Err(err()),
                }
            }
        },
    }
    let hour = parse_uint31(s, start, h_end)?;
    if hour >= 24 {
        return Err(err());
    }
    let minute = parse_uint31(s, m_start, m_end)?;
    let (second, nanos) = match s_start {
        Some(ss) => match s_end {
            None => (parse_uint31(s, ss, end)?, 0),
            Some(se) => (parse_uint31(s, ss, se)?, parse_nanos(s, se + 1, end)?),
        },
        None => (0, 0),
    };
    if minute >= 60 || second >= 60 {
        return Err(err());
    }
    Ok((((hour as i64 * 60) + minute as i64) * 60 + second as i64) * NANOS_PER_SECOND + nanos as i64)
}

pub(crate) fn parse_nanos(s: &[u8], mut start: usize, end: usize) -> Result<i32, String> {
    if start >= end {
        return Err(String::from_utf8_lossy(s).into_owned());
    }
    let mut nanos = 0i32;
    let mut mul = 100_000_000i32;
    loop {
        let c = s[start];
        if !c.is_ascii_digit() {
            return Err(String::from_utf8_lossy(s).into_owned());
        }
        nanos += mul * (c - b'0') as i32;
        mul /= 10;
        start += 1;
        if start >= end {
            break;
        }
    }
    Ok(nanos)
}

fn check_date_value(dv: i64) -> Result<i64, String> {
    if !(MIN_DATE_VALUE..=MAX_DATE_VALUE).contains(&dv) {
        return Err(format!("dateValue out of range {dv}"));
    }
    Ok(dv)
}

/// `parseTimestamp(s, provider, withTimeZone)`: a `Timestamp` or a `TimestampTz`.
pub fn parse_timestamp(s: &str, with_time_zone: bool) -> Result<Value, String> {
    let b = s.as_bytes();
    let mut date_end = index_of(b, b' ', 0).or_else(|| index_of(b, b'T', 0));
    if date_end.is_none() && current_mode().allow_db2_timestamp_format {
        // DB2 also allows dash between date and time
        let from = |i: Option<usize>| i.map_or(0, |i| i + 1);
        let first = index_of(b, b'-', 0);
        let second = index_of(b, b'-', from(first));
        date_end = index_of(b, b'-', from(second));
    }
    let time_start;
    match date_end {
        None => {
            date_end = Some(b.len());
            time_start = None;
        }
        Some(d) => time_start = Some(d + 1),
    }
    let date_end = date_end.unwrap();
    let mut date_value = parse_date_value(b, 0, date_end)?;
    let mut nanos;
    let mut tz: Option<TimeZoneProvider> = None;
    match time_start {
        None => nanos = 0,
        Some(ts) => {
            let time_end;
            if s.ends_with('Z') {
                tz = Some(TimeZoneProvider::UTC);
                time_end = b.len() - 1;
            } else {
                let mut tz_start = index_of(b, b'+', ts).or_else(|| index_of(b, b'-', ts));
                if let Some(mut tzs) = tz_start.take() {
                    let offset_end = index_of(b, b'[', tzs + 1).unwrap_or(b.len());
                    tz = Some(TimeZoneProvider::of_id(&s[tzs..offset_end])?);
                    if b[tzs - 1] == b' ' {
                        tzs -= 1;
                    }
                    time_end = tzs;
                } else {
                    match index_of(b, b' ', ts) {
                        Some(p) if p > 0 => {
                            tz = Some(TimeZoneProvider::of_id(&s[p + 1..])?);
                            time_end = p;
                        }
                        _ => time_end = b.len(),
                    }
                }
            }
            nanos = parse_time_nanos(b, ts, time_end)?;
        }
    }
    check_date_value(date_value)?;
    if with_time_zone {
        let tz = tz.unwrap_or_else(current_time_zone);
        let tz_seconds =
            if tz != TimeZoneProvider::UTC { tz.offset_utc(tz.epoch_seconds_from_local(date_value, nanos)) } else { 0 };
        return Ok(Value::TimestampTz { date_value, time_nanos: nanos, offset_seconds: tz_seconds });
    } else if let Some(tz) = tz {
        let mut seconds = tz.epoch_seconds_from_local(date_value, nanos);
        seconds += current_time_zone().offset_utc(seconds) as i64;
        date_value = date_value_from_local_seconds(seconds);
        nanos = nanos % 1_000_000_000 + nanos_from_local_seconds(seconds);
        check_date_value(date_value)?;
    }
    Ok(Value::Timestamp { date_value, time_nanos: nanos })
}

/// `parseTime(s, provider, withTimeZone)`: a `Time` or a `TimeTz`.
pub fn parse_time(s: &str, with_time_zone: bool) -> Result<Value, DbException> {
    let b = s.as_bytes();
    let wrap = |e: String| {
        let _ = e;
        DbException::get(
            message::INVALID_DATETIME_CONSTANT_2,
            &[if with_time_zone { "TIME WITH TIME ZONE" } else { "TIME" }, s],
        )
    };
    let time_end;
    let mut tz: Option<TimeZoneProvider> = None;
    if s.ends_with('Z') {
        tz = Some(TimeZoneProvider::UTC);
        time_end = b.len() - 1;
    } else {
        let tz_start = index_of(b, b'+', 1).or_else(|| index_of(b, b'-', 1));
        if let Some(mut tzs) = tz_start {
            tz = Some(TimeZoneProvider::of_id(&s[tzs..]).map_err(wrap)?);
            if b[tzs - 1] == b' ' {
                tzs -= 1;
            }
            time_end = tzs;
        } else {
            match index_of(b, b' ', 1) {
                Some(p) => {
                    tz = Some(TimeZoneProvider::of_id(&s[p + 1..]).map_err(wrap)?);
                    time_end = p;
                }
                None => time_end = b.len(),
            }
        }
        if let Some(t) = &tz {
            if !t.has_fixed_offset() {
                return Err(DbException::get(message::INVALID_DATETIME_CONSTANT_2, &["TIME WITH TIME ZONE", s]));
            }
        }
    }
    let mut nanos = parse_time_nanos(b, 0, time_end).map_err(wrap)?;
    if with_time_zone {
        let offset = match &tz {
            Some(t) => t.offset_utc(0),
            None => current_timestamp().2,
        };
        return Ok(Value::TimeTz { nanos, offset_seconds: offset });
    }
    if let Some(t) = tz {
        nanos = normalize_nanos_of_day(nanos + (current_timestamp().2 - t.offset_utc(0)) as i64 * NANOS_PER_SECOND);
    }
    Ok(Value::Time(nanos))
}

/// `ValueDate.parse(s)`.
pub fn parse_date(s: &str) -> Result<Value, DbException> {
    parse_date_value(s.as_bytes(), 0, s.len())
        .and_then(check_date_value)
        .map(Value::Date)
        .map_err(|_| DbException::get(message::INVALID_DATETIME_CONSTANT_2, &["DATE", s]))
}

/// `ValueTimestamp.parse` / `ValueTimestampTimeZone.parse` with H2's error.
pub fn parse_timestamp_value(s: &str, with_time_zone: bool) -> Result<Value, DbException> {
    parse_timestamp(s, with_time_zone).map_err(|_| {
        DbException::get(
            message::INVALID_DATETIME_CONSTANT_2,
            &[if with_time_zone { "TIMESTAMP WITH TIME ZONE" } else { "TIMESTAMP" }, s],
        )
    })
}

// -----------------------------------------------------------------------------------------------------------
// date values

pub fn get_epoch_seconds(date_value: i64, time_nanos: i64, offset_seconds: i32) -> i64 {
    absolute_day_from_date_value(date_value) * SECONDS_PER_DAY + time_nanos / NANOS_PER_SECOND - offset_seconds as i64
}

/// `dateAndTimeFromValue(value, provider)`.
pub fn date_and_time_from_value(v: &Value) -> Result<(i64, i64), DbException> {
    Ok(match v {
        Value::Timestamp { date_value, time_nanos } => (*date_value, *time_nanos),
        Value::Date(d) => (*d, 0),
        Value::Time(n) => (EPOCH_DATE_VALUE, *n),
        Value::TimestampTz { date_value, time_nanos, .. } => (*date_value, *time_nanos),
        Value::TimeTz { nanos, .. } => (EPOCH_DATE_VALUE, *nanos),
        _ => {
            let t = crate::value::ops::convert_to(
                v,
                &crate::value::type_info::TypeInfo::TIMESTAMP,
                crate::value::ops::Conversion::Convert,
                None,
            )?;
            match t {
                Value::Timestamp { date_value, time_nanos } => (date_value, time_nanos),
                _ => (EPOCH_DATE_VALUE, 0),
            }
        }
    })
}

/// `dateTimeToValue(original, dateValue, timeNanos)`.
pub fn date_time_to_value(original: &Value, date_value: i64, time_nanos: i64) -> Value {
    match original {
        Value::Date(_) => Value::Date(date_value),
        Value::Time(_) => Value::Time(time_nanos),
        Value::TimeTz { offset_seconds, .. } => Value::TimeTz { nanos: time_nanos, offset_seconds: *offset_seconds },
        Value::TimestampTz { offset_seconds, .. } => {
            Value::TimestampTz { date_value, time_nanos, offset_seconds: *offset_seconds }
        }
        _ => Value::Timestamp { date_value, time_nanos },
    }
}

pub fn get_day_of_week(date_value: i64, first_day_of_week: i32) -> i32 {
    get_day_of_week_from_absolute(absolute_day_from_date_value(date_value), first_day_of_week)
}

pub fn get_day_of_week_from_absolute(absolute_value: i64, first_day_of_week: i32) -> i32 {
    if absolute_value >= 0 {
        ((absolute_value - first_day_of_week as i64 + 11) % 7) as i32 + 1
    } else {
        ((absolute_value - first_day_of_week as i64 - 2) % 7) as i32 + 7
    }
}

pub fn get_day_of_year(date_value: i64) -> i32 {
    let m = month_from_date_value(date_value);
    let mut a = (367 * m - 362) / 12 + day_from_date_value(date_value);
    if m > 2 {
        a -= 1;
        let y = year_from_date_value(date_value);
        if (y & 3) != 0 || (y % 100 == 0 && y % 400 != 0) {
            a -= 1;
        }
    }
    a
}

pub fn get_iso_day_of_week(date_value: i64) -> i32 {
    get_day_of_week(date_value, 1)
}

pub fn get_iso_week_of_year(date_value: i64) -> i32 {
    get_week_of_year(date_value, 1, 4)
}

pub fn get_iso_week_year(date_value: i64) -> i32 {
    get_week_year(date_value, 1, 4)
}

pub fn get_sunday_day_of_week(date_value: i64) -> i32 {
    get_day_of_week(date_value, 0)
}

pub fn get_week_of_year(date_value: i64, first_day_of_week: i32, minimal_days: i32) -> i32 {
    let abs = absolute_day_from_date_value(date_value);
    let year = year_from_date_value(date_value);
    let mut base = get_week_year_absolute_start(year, first_day_of_week, minimal_days);
    if abs - base < 0 {
        base = get_week_year_absolute_start(year - 1, first_day_of_week, minimal_days);
    } else if month_from_date_value(date_value) == 12
        && 24 + minimal_days < day_from_date_value(date_value)
        && abs >= get_week_year_absolute_start(year + 1, first_day_of_week, minimal_days)
    {
        return 1;
    }
    ((abs - base) / 7) as i32 + 1
}

pub fn get_week_year_absolute_start(week_year: i32, first_day_of_week: i32, minimal_days: i32) -> i64 {
    let first = absolute_day_from_year(week_year as i64);
    let days_in_first_week = 8 - get_day_of_week_from_absolute(first, first_day_of_week);
    let mut base = first + days_in_first_week as i64;
    if days_in_first_week >= minimal_days {
        base -= 7;
    }
    base
}

pub fn get_week_year(date_value: i64, first_day_of_week: i32, minimal_days: i32) -> i32 {
    let abs = absolute_day_from_date_value(date_value);
    let year = year_from_date_value(date_value);
    let base = get_week_year_absolute_start(year, first_day_of_week, minimal_days);
    if abs < base {
        return year - 1;
    } else if month_from_date_value(date_value) == 12
        && 24 + minimal_days < day_from_date_value(date_value)
        && abs >= get_week_year_absolute_start(year + 1, first_day_of_week, minimal_days)
    {
        return year + 1;
    }
    year
}

pub fn get_days_in_month(year: i32, month: i32) -> i32 {
    if month != 2 {
        return NORMAL_DAYS_PER_MONTH[month as usize];
    }
    if is_leap_year(year) { 29 } else { 28 }
}

pub fn is_leap_year(year: i32) -> bool {
    (year & 3) == 0 && (year % 100 != 0 || year % 400 == 0)
}

pub fn is_valid_date(year: i32, month: i32, day: i32) -> bool {
    (1..=12).contains(&month) && day >= 1 && day <= get_days_in_month(year, month)
}

pub fn year_from_date_value(x: i64) -> i32 {
    (x >> SHIFT_YEAR) as i32
}

pub fn month_from_date_value(x: i64) -> i32 {
    ((x >> SHIFT_MONTH) & 15) as i32
}

pub fn day_from_date_value(x: i64) -> i32 {
    (x & 31) as i32
}

/// `dateValue(year, month, day)`.
pub fn date_value_of(year: i64, month: i32, day: i32) -> i64 {
    (year << SHIFT_YEAR) | ((month as i64) << SHIFT_MONTH) | day as i64
}

pub fn date_value_from_denormalized_date(year: i64, month: i64, mut day: i32) -> i64 {
    let mm1 = month - 1;
    let mut yd = mm1 / 12;
    if mm1 < 0 && yd * 12 != mm1 {
        yd -= 1;
    }
    let y = (year + yd) as i32;
    let m = (month - yd * 12) as i32;
    if day < 1 {
        day = 1;
    } else {
        let max = get_days_in_month(y, m);
        if day > max {
            day = max;
        }
    }
    date_value_of(y as i64, m, day)
}

pub fn date_value_from_local_seconds(local_seconds: i64) -> i64 {
    let mut absolute_day = local_seconds / SECONDS_PER_DAY;
    if local_seconds < 0 && absolute_day * SECONDS_PER_DAY != local_seconds {
        absolute_day -= 1;
    }
    date_value_from_absolute_day(absolute_day)
}

pub fn nanos_from_local_seconds(local_seconds: i64) -> i64 {
    let mut s = local_seconds % SECONDS_PER_DAY;
    if s < 0 {
        s += SECONDS_PER_DAY;
    }
    s * NANOS_PER_SECOND
}

pub fn normalize_nanos_of_day(nanos: i64) -> i64 {
    let mut n = nanos % NANOS_PER_DAY;
    if n < 0 {
        n += NANOS_PER_DAY;
    }
    n
}

pub fn absolute_day_from_year(year: i64) -> i64 {
    let mut a = 365 * year - 719_528;
    if year >= 0 {
        a += (year + 3) / 4 - (year + 99) / 100 + (year + 399) / 400;
    } else {
        a -= year / -4 - year / -100 + year / -400;
    }
    a
}

pub fn absolute_day_from_date_value(date_value: i64) -> i64 {
    absolute_day(
        year_from_date_value(date_value) as i64,
        month_from_date_value(date_value),
        day_from_date_value(date_value),
    )
}

pub fn absolute_day(y: i64, m: i32, d: i32) -> i64 {
    let mut a = absolute_day_from_year(y) + ((367 * m - 362) / 12) as i64 + d as i64 - 1;
    if m > 2 {
        a -= 1;
        if (y & 3) != 0 || (y % 100 == 0 && y % 400 != 0) {
            a -= 1;
        }
    }
    a
}

pub fn date_value_from_absolute_day(absolute_day: i64) -> i64 {
    let mut d = absolute_day + 719_468;
    let mut a = 0;
    if d < 0 {
        a = (d + 1) / 146_097 - 1;
        d -= a * 146_097;
        a *= 400;
    }
    let mut y = (400 * d + 591) / 146_097;
    let mut day = (d - (365 * y + y / 4 - y / 100 + y / 400)) as i32;
    if day < 0 {
        y -= 1;
        day = (d - (365 * y + y / 4 - y / 100 + y / 400)) as i32;
    }
    y += a;
    let mut m = (day * 5 + 2) / 153;
    day -= (m * 306 + 5) / 10 - 1;
    if m >= 10 {
        y += 1;
        m -= 12;
    }
    date_value_of(y, m + 3, day)
}

pub fn increment_date_value(date_value: i64) -> i64 {
    let day = day_from_date_value(date_value);
    if day < 28 {
        return date_value + 1;
    }
    let mut year = year_from_date_value(date_value);
    let mut month = month_from_date_value(date_value);
    if day < get_days_in_month(year, month) {
        return date_value + 1;
    }
    if month < 12 {
        month += 1;
    } else {
        month = 1;
        year += 1;
    }
    date_value_of(year as i64, month, 1)
}

pub fn decrement_date_value(date_value: i64) -> i64 {
    if day_from_date_value(date_value) > 1 {
        return date_value - 1;
    }
    let mut year = year_from_date_value(date_value);
    let mut month = month_from_date_value(date_value);
    if month > 1 {
        month -= 1;
    } else {
        month = 12;
        year -= 1;
    }
    date_value_of(year as i64, month, get_days_in_month(year, month))
}

// -----------------------------------------------------------------------------------------------------------
// formatting

fn two_digits(b: &mut String, v: i32) {
    if v < 10 {
        b.push('0');
    }
    b.push_str(&v.to_string());
}

pub fn append_date(b: &mut String, date_value: i64) {
    let mut y = year_from_date_value(date_value);
    if y < 1_000 && y > -1_000 {
        if y < 0 {
            b.push('-');
            y = -y;
        }
        b.push_str(&format!("{y:04}"));
    } else {
        b.push_str(&y.to_string());
    }
    b.push('-');
    two_digits(b, month_from_date_value(date_value));
    b.push('-');
    two_digits(b, day_from_date_value(date_value));
}

pub fn append_time(b: &mut String, mut nanos: i64) {
    if nanos < 0 {
        b.push('-');
        nanos = nanos.wrapping_neg();
    }
    // nanos can be Long.MIN_VALUE, so the division is on negative values
    let mut s = (nanos as i128 / 1_000_000_000) as i64;
    if nanos < 0 {
        s = (-(nanos as i128) / -1_000_000_000) as i64;
    }
    let rem = (nanos as i128 - s as i128 * 1_000_000_000) as i64;
    let mut m = s / 60;
    s -= m * 60;
    let h = m / 60;
    m -= h * 60;
    if h < 10 {
        b.push('0');
    }
    b.push_str(&h.to_string());
    b.push(':');
    two_digits(b, m as i32);
    b.push(':');
    two_digits(b, s as i32);
    append_nanos(b, rem as i32);
}

pub fn append_nanos(b: &mut String, mut nanos: i32) {
    if nanos > 0 {
        b.push('.');
        let mut i = 1;
        while (nanos as i64) < FRACTIONAL_SECONDS_TABLE[i] {
            b.push('0');
            i += 1;
        }
        if nanos % 1_000 == 0 {
            nanos /= 1_000;
            if nanos % 1_000 == 0 {
                nanos /= 1_000;
            }
        }
        if nanos % 10 == 0 {
            nanos /= 10;
            if nanos % 10 == 0 {
                nanos /= 10;
            }
        }
        b.push_str(&nanos.to_string());
    }
}

pub fn append_time_zone(b: &mut String, mut tz: i32) {
    if tz < 0 {
        b.push('-');
        tz = -tz;
    } else {
        b.push('+');
    }
    let mut rem = tz / 3_600;
    two_digits(b, rem);
    tz -= rem * 3_600;
    if tz != 0 {
        rem = tz / 60;
        b.push(':');
        two_digits(b, rem);
        tz -= rem * 60;
        if tz != 0 {
            b.push(':');
            two_digits(b, tz);
        }
    }
}

pub fn time_zone_name_from_offset_seconds(mut offset_seconds: i32) -> String {
    if offset_seconds == 0 {
        return "UTC".to_string();
    }
    let mut b = String::from("GMT");
    if offset_seconds < 0 {
        b.push('-');
        offset_seconds = -offset_seconds;
    } else {
        b.push('+');
    }
    two_digits(&mut b, offset_seconds / 3_600);
    b.push(':');
    offset_seconds %= 3_600;
    two_digits(&mut b, offset_seconds / 60);
    offset_seconds %= 60;
    if offset_seconds != 0 {
        b.push(':');
        two_digits(&mut b, offset_seconds);
    }
    b
}

/// `convertScale(nanosOfDay, scale, range)`.
pub fn convert_scale(mut nanos_of_day: i64, scale: i32, range: i64) -> i64 {
    if scale >= 9 {
        return nanos_of_day;
    }
    let m = FRACTIONAL_SECONDS_TABLE[scale as usize];
    let modulo = nanos_of_day % m;
    if modulo >= m >> 1 {
        nanos_of_day += m;
    }
    let mut r = nanos_of_day - modulo;
    if r >= range {
        r = range - m;
    }
    r
}

/// `timestampTimeZoneAtOffset(dateValue, timeNanos, oldOffset, newOffset)`.
pub fn timestamp_time_zone_at_offset(mut date_value: i64, mut time_nanos: i64, old: i32, new: i32) -> Value {
    time_nanos += (new - old) as i64 * NANOS_PER_SECOND;
    if time_nanos < 0 {
        time_nanos += NANOS_PER_DAY;
        date_value = decrement_date_value(date_value);
        if time_nanos < 0 {
            time_nanos += NANOS_PER_DAY;
            date_value = decrement_date_value(date_value);
        }
    } else if time_nanos >= NANOS_PER_DAY {
        time_nanos -= NANOS_PER_DAY;
        date_value = increment_date_value(date_value);
        if time_nanos >= NANOS_PER_DAY {
            time_nanos -= NANOS_PER_DAY;
            date_value = increment_date_value(date_value);
        }
    }
    Value::TimestampTz { date_value, time_nanos, offset_seconds: new }
}
