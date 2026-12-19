//! `org.h2.expression.function.DateTimeFunction` (EXTRACT, DATE_TRUNC, DATEADD, DATEDIFF, LAST_DAY) and
//! `DayMonthNameFunction` (DAYNAME, MONTHNAME).
//!
//! Interval arguments (`extractInterval`, the interval branch of `extractEpoch`) are not ported: h2-rs has no
//! INTERVAL values yet.

use crate::message::{self, DbException};
use crate::util::big_decimal::BigDecimal;
use crate::util::date_time::{self as dt, NANOS_PER_DAY, NANOS_PER_HOUR, NANOS_PER_MINUTE, NANOS_PER_SECOND};
use crate::value::Value;
use crate::value::type_info::{TypeInfo, vt};

type R<T> = Result<T, DbException>;

/// `DateTimeFunction.function`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DtFunction {
    Extract,
    DateTrunc,
    DateAdd,
    DateDiff,
    LastDay,
}

impl DtFunction {
    /// `getName()`.
    pub fn name(self) -> &'static str {
        match self {
            DtFunction::Extract => "EXTRACT",
            DtFunction::DateTrunc => "DATE_TRUNC",
            DtFunction::DateAdd => "DATEADD",
            DtFunction::DateDiff => "DATEDIFF",
            DtFunction::LastDay => "LAST_DAY",
        }
    }
}

pub const YEAR: i32 = 0;
pub const MONTH: i32 = 1;
pub const DAY: i32 = 2;
pub const HOUR: i32 = 3;
pub const MINUTE: i32 = 4;
pub const SECOND: i32 = 5;
pub const TIMEZONE_HOUR: i32 = 6;
pub const TIMEZONE_MINUTE: i32 = 7;
pub const TIMEZONE_SECOND: i32 = 8;
pub const MILLENNIUM: i32 = 9;
pub const CENTURY: i32 = 10;
pub const DECADE: i32 = 11;
pub const QUARTER: i32 = 12;
pub const MILLISECOND: i32 = 13;
pub const MICROSECOND: i32 = 14;
pub const NANOSECOND: i32 = 15;
pub const DAY_OF_YEAR: i32 = 16;
pub const ISO_DAY_OF_WEEK: i32 = 17;
pub const ISO_WEEK: i32 = 18;
pub const ISO_WEEK_YEAR: i32 = 19;
pub const DAY_OF_WEEK: i32 = 20;
pub const WEEK: i32 = 21;
pub const WEEK_YEAR: i32 = 22;
pub const EPOCH: i32 = 23;
pub const DOW: i32 = 24;

const FIELD_NAMES: [&str; 25] = [
    "YEAR",
    "MONTH",
    "DAY",
    "HOUR",
    "MINUTE",
    "SECOND",
    "TIMEZONE_HOUR",
    "TIMEZONE_MINUTE",
    "TIMEZONE_SECOND",
    "MILLENNIUM",
    "CENTURY",
    "DECADE",
    "QUARTER",
    "MILLISECOND",
    "MICROSECOND",
    "NANOSECOND",
    "DAY_OF_YEAR",
    "ISO_DAY_OF_WEEK",
    "ISO_WEEK",
    "ISO_WEEK_YEAR",
    "DAY_OF_WEEK",
    "WEEK",
    "WEEK_YEAR",
    "EPOCH",
    "DOW",
];

/// `WeekFields.of(Locale.getDefault())` for the oracle's `en_US` locale: weeks start on Sunday, and the first
/// week of a year needs one day.
const FIRST_DAY_OF_WEEK: i32 = 7;
const MINIMAL_DAYS_IN_FIRST_WEEK: i32 = 1;

/// `DateTimeFunction.getField(name)`.
pub fn get_field(name: &str) -> R<i32> {
    Ok(match crate::util::string_utils::to_upper_english(name).as_str() {
        "YEAR" | "YY" | "YYYY" | "SQL_TSI_YEAR" => YEAR,
        "MONTH" | "M" | "MM" | "SQL_TSI_MONTH" => MONTH,
        "DAY" | "D" | "DD" | "SQL_TSI_DAY" => DAY,
        "HOUR" | "HH" | "SQL_TSI_HOUR" => HOUR,
        "MINUTE" | "MI" | "N" | "SQL_TSI_MINUTE" => MINUTE,
        "SECOND" | "S" | "SS" | "SQL_TSI_SECOND" => SECOND,
        "TIMEZONE_HOUR" => TIMEZONE_HOUR,
        "TIMEZONE_MINUTE" => TIMEZONE_MINUTE,
        "TIMEZONE_SECOND" => TIMEZONE_SECOND,
        "MILLENNIUM" => MILLENNIUM,
        "CENTURY" => CENTURY,
        "DECADE" => DECADE,
        "QUARTER" => QUARTER,
        "MILLISECOND" | "MILLISECONDS" | "MS" => MILLISECOND,
        "MICROSECOND" | "MICROSECONDS" | "MCS" => MICROSECOND,
        "NANOSECOND" | "NS" => NANOSECOND,
        "DAY_OF_YEAR" | "DAYOFYEAR" | "DY" | "DOY" => DAY_OF_YEAR,
        "ISO_DAY_OF_WEEK" | "ISODOW" => ISO_DAY_OF_WEEK,
        "ISO_WEEK" => ISO_WEEK,
        "ISO_WEEK_YEAR" | "ISO_YEAR" | "ISOYEAR" => ISO_WEEK_YEAR,
        "DAY_OF_WEEK" | "DAYOFWEEK" => DAY_OF_WEEK,
        "WEEK" | "WK" | "WW" | "SQL_TSI_WEEK" => WEEK,
        "WEEK_YEAR" => WEEK_YEAR,
        "EPOCH" => EPOCH,
        "DOW" => DOW,
        _ => return Err(DbException::get_invalid_value("date-time field", name)),
    })
}

/// `DateTimeFunction.getFieldName(field)`.
pub fn get_field_name(field: i32) -> &'static str {
    FIELD_NAMES.get(field as usize).copied().unwrap_or("?")
}

fn is_date_time_type(t: i32) -> bool {
    (vt::DATE..=vt::TIMESTAMP_TZ).contains(&t)
}

fn is_postgresql() -> bool {
    dt::current_mode().mode_enum == crate::engine::mode::ModeEnum::PostgreSql
}

/// The type `optimize(session)` gives the function, from its arguments' types; DATE_TRUNC refuses a non-datetime
/// argument here, as upstream does while preparing.
pub fn result_type(function: DtFunction, field: i32, left: &TypeInfo, right: Option<&TypeInfo>, left_sql: &str) -> R<TypeInfo> {
    Ok(match function {
        DtFunction::Extract => {
            if field == EPOCH {
                // ValueBigint.DECIMAL_PRECISION + ValueTimestamp.MAXIMUM_SCALE
                TypeInfo::get(vt::NUMERIC, 19 + 9, 9, None)
            } else {
                TypeInfo::INTEGER
            }
        }
        DtFunction::DateTrunc => {
            let t = left.value_type;
            if !is_date_time_type(t) {
                // Store.getInvalidExpressionTypeException
                if t == vt::UNKNOWN {
                    return Err(DbException::get(message::UNKNOWN_DATA_TYPE_1, &[left_sql]));
                }
                return Err(DbException::get(message::INVALID_VALUE_2, &[&left.sql(), "DATE_TRUNC datetime argument"]));
            } else if is_postgresql() && t == vt::DATE {
                TypeInfo::get(vt::TIMESTAMP_TZ, -1, -1, None)
            } else {
                left.clone()
            }
        }
        DtFunction::DateAdd => {
            let mut t = right.map(|r| r.value_type).unwrap_or(vt::NULL);
            if t == vt::DATE && matches!(field, HOUR | MINUTE | SECOND | MILLISECOND | MICROSECOND | NANOSECOND | EPOCH) {
                t = vt::TIMESTAMP;
            }
            TypeInfo::get(t, -1, -1, None)
        }
        DtFunction::DateDiff => TypeInfo::BIGINT,
        DtFunction::LastDay => TypeInfo::DATE,
    })
}

/// `Function1_2.getValue(session)`: NULL in, NULL out.
pub fn get_value(function: DtFunction, field: i32, v1: &Value, v2: Option<&Value>) -> R<Value> {
    if v1.is_null() || v2.is_some_and(Value::is_null) {
        return Ok(Value::Null);
    }
    match function {
        DtFunction::Extract => {
            if field == EPOCH {
                extract_epoch(v1)
            } else {
                Ok(Value::Integer(extract_date_time(v1, field)?))
            }
        }
        DtFunction::DateTrunc => truncate_date(field, v1),
        DtFunction::DateAdd => {
            let count = crate::value::ops::get_long(v1)?;
            dateadd(field, count, v2.unwrap_or(&Value::Null))
        }
        DtFunction::DateDiff => Ok(Value::Bigint(datediff(field, v1, v2.unwrap_or(&Value::Null))?)),
        DtFunction::LastDay => last_day(v1),
    }
}

fn require_date_time(v: &Value) -> R<()> {
    if matches!(v, Value::Interval { .. }) {
        return Err(DbException::unsupported("INTERVAL data types"));
    }
    Ok(())
}

fn offset_of(v: &Value, date_value: i64, time_nanos: i64) -> i32 {
    match v {
        Value::TimestampTz { offset_seconds, .. } | Value::TimeTz { offset_seconds, .. } => *offset_seconds,
        _ => dt::current_time_zone().offset_local(date_value, time_nanos),
    }
}

/// `extractDateTime(session, date, field)`.
pub fn extract_date_time(date: &Value, field: i32) -> R<i32> {
    if let Value::Interval { qualifier: q, negative: n, leading: l, remaining: r } = *date {
        return extract_interval(date, field, q, n, l, r);
    }
    require_date_time(date)?;
    let (date_value, time_nanos) = dt::date_and_time_from_value(date)?;
    Ok(match field {
        YEAR => dt::year_from_date_value(date_value),
        MONTH => dt::month_from_date_value(date_value),
        DAY => dt::day_from_date_value(date_value),
        HOUR => (time_nanos / NANOS_PER_HOUR % 24) as i32,
        MINUTE => (time_nanos / NANOS_PER_MINUTE % 60) as i32,
        SECOND => (time_nanos / NANOS_PER_SECOND % 60) as i32,
        MILLISECOND => (time_nanos / 1_000_000 % 1_000) as i32,
        MICROSECOND => (time_nanos / 1_000 % 1_000_000) as i32,
        NANOSECOND => (time_nanos % NANOS_PER_SECOND) as i32,
        MILLENNIUM => millennium(dt::year_from_date_value(date_value)),
        CENTURY => century(dt::year_from_date_value(date_value)),
        DECADE => decade(dt::year_from_date_value(date_value)),
        DAY_OF_YEAR => dt::get_day_of_year(date_value),
        DOW if is_postgresql() => dt::get_sunday_day_of_week(date_value) - 1,
        DOW | DAY_OF_WEEK => dt::get_day_of_week(date_value, FIRST_DAY_OF_WEEK),
        WEEK => dt::get_week_of_year(date_value, FIRST_DAY_OF_WEEK, MINIMAL_DAYS_IN_FIRST_WEEK),
        WEEK_YEAR => dt::get_week_year(date_value, FIRST_DAY_OF_WEEK, MINIMAL_DAYS_IN_FIRST_WEEK),
        QUARTER => (dt::month_from_date_value(date_value) - 1) / 3 + 1,
        ISO_WEEK_YEAR => dt::get_iso_week_year(date_value),
        ISO_WEEK => dt::get_iso_week_of_year(date_value),
        ISO_DAY_OF_WEEK => dt::get_iso_day_of_week(date_value),
        TIMEZONE_HOUR | TIMEZONE_MINUTE | TIMEZONE_SECOND => {
            let offset_seconds = offset_of(date, date_value, time_nanos);
            match field {
                TIMEZONE_HOUR => offset_seconds / 3_600,
                TIMEZONE_MINUTE => offset_seconds % 3_600 / 60,
                _ => offset_seconds % 60,
            }
        }
        _ => {
            return Err(DbException::unsupported(&format!(
                "EXTRACT({} FROM {})",
                get_field_name(field),
                crate::value::ops::get_trace_sql(date)
            )));
        }
    })
}

/// `extractInterval(date, field)`.
fn extract_interval(date: &Value, field: i32, q: i32, n: bool, l: i64, r: i64) -> R<i32> {
    use crate::value::interval as iv;
    let v = match field {
        YEAR => iv::years(q, n, l, r),
        MONTH => iv::months(q, n, l, r),
        DAY | DAY_OF_YEAR => iv::days(q, n, l, r),
        HOUR => iv::hours(q, n, l, r),
        MINUTE => iv::minutes(q, n, l, r),
        SECOND => iv::nanos(q, n, l, r) / NANOS_PER_SECOND,
        MILLISECOND => iv::nanos(q, n, l, r) / 1_000_000 % 1_000,
        MICROSECOND => iv::nanos(q, n, l, r) / 1_000 % 1_000_000,
        NANOSECOND => iv::nanos(q, n, l, r) % NANOS_PER_SECOND,
        _ => {
            return Err(DbException::get(
                crate::message::FEATURE_NOT_SUPPORTED_1,
                &[&format!("getDatePart({}, {field})", date.get_string().unwrap_or_default())],
            ));
        }
    };
    Ok(v as i32)
}

/// `truncateDate(session, field, value)`.
fn truncate_date(field: i32, value: &Value) -> R<Value> {
    require_date_time(value)?;
    let (mut date_value, mut time_nanos) = dt::date_and_time_from_value(value)?;
    match field {
        MICROSECOND => time_nanos = time_nanos / 1_000 * 1_000,
        MILLISECOND => time_nanos = time_nanos / 1_000_000 * 1_000_000,
        SECOND => time_nanos = time_nanos / NANOS_PER_SECOND * NANOS_PER_SECOND,
        MINUTE => time_nanos = time_nanos / NANOS_PER_MINUTE * NANOS_PER_MINUTE,
        HOUR => time_nanos = time_nanos / NANOS_PER_HOUR * NANOS_PER_HOUR,
        DAY => time_nanos = 0,
        ISO_WEEK => {
            date_value = truncate_to_week(date_value, 1);
            time_nanos = 0;
        }
        WEEK => {
            date_value = truncate_to_week(date_value, FIRST_DAY_OF_WEEK);
            time_nanos = 0;
        }
        ISO_WEEK_YEAR => {
            date_value = truncate_to_week_year(date_value, 1, 4);
            time_nanos = 0;
        }
        WEEK_YEAR => {
            // upstream leaves timeNanos as it is here
            date_value = truncate_to_week_year(date_value, FIRST_DAY_OF_WEEK, MINIMAL_DAYS_IN_FIRST_WEEK);
        }
        MONTH => {
            date_value = date_value & (-1i64 << dt::SHIFT_MONTH) | 1;
            time_nanos = 0;
        }
        QUARTER => {
            date_value = dt::date_value_of(
                dt::year_from_date_value(date_value) as i64,
                ((dt::month_from_date_value(date_value) - 1) / 3) * 3 + 1,
                1,
            );
            time_nanos = 0;
        }
        YEAR => {
            date_value = date_value & (-1i64 << dt::SHIFT_YEAR) | (1i64 << dt::SHIFT_MONTH | 1);
            time_nanos = 0;
        }
        DECADE => {
            let mut year = dt::year_from_date_value(date_value);
            year = if year >= 0 { year / 10 * 10 } else { (year - 9) / 10 * 10 };
            date_value = dt::date_value_of(year as i64, 1, 1);
            time_nanos = 0;
        }
        CENTURY => {
            let mut year = dt::year_from_date_value(date_value);
            year = if year > 0 { (year - 1) / 100 * 100 + 1 } else { year / 100 * 100 - 99 };
            date_value = dt::date_value_of(year as i64, 1, 1);
            time_nanos = 0;
        }
        MILLENNIUM => {
            let mut year = dt::year_from_date_value(date_value);
            year = if year > 0 { (year - 1) / 1000 * 1000 + 1 } else { year / 1000 * 1000 - 999 };
            date_value = dt::date_value_of(year as i64, 1, 1);
            time_nanos = 0;
        }
        _ => return Err(DbException::unsupported(&format!("DATE_TRUNC {}", get_field_name(field)))),
    }
    let mut result = dt::date_time_to_value(value, date_value, time_nanos);
    if is_postgresql() && matches!(result, Value::Date(_)) {
        result = crate::value::ops::convert_to(
            &result,
            &TypeInfo::get(vt::TIMESTAMP_TZ, -1, -1, None),
            crate::value::ops::Conversion::Convert,
            None,
        )?;
    }
    Ok(result)
}

fn truncate_to_week(mut date_value: i64, first_day_of_week: i32) -> i64 {
    let absolute_day = dt::absolute_day_from_date_value(date_value);
    let day_of_week = dt::get_day_of_week_from_absolute(absolute_day, first_day_of_week);
    if day_of_week != 1 {
        date_value = dt::date_value_from_absolute_day(absolute_day - day_of_week as i64 + 1);
    }
    date_value
}

fn truncate_to_week_year(date_value: i64, first_day_of_week: i32, minimal_days_in_first_week: i32) -> i64 {
    let abs = dt::absolute_day_from_date_value(date_value);
    let year = dt::year_from_date_value(date_value);
    let mut base = dt::get_week_year_absolute_start(year, first_day_of_week, minimal_days_in_first_week);
    if abs < base {
        base = dt::get_week_year_absolute_start(year - 1, first_day_of_week, minimal_days_in_first_week);
    } else if dt::month_from_date_value(date_value) == 12
        && 24 + minimal_days_in_first_week < dt::day_from_date_value(date_value)
    {
        let next = dt::get_week_year_absolute_start(year + 1, first_day_of_week, minimal_days_in_first_week);
        if abs >= next {
            base = next;
        }
    }
    dt::date_value_from_absolute_day(base)
}

/// `dateadd(session, field, count, v)`.
pub fn dateadd(field: i32, mut count: i64, v: &Value) -> R<Value> {
    if field != MILLISECOND
        && field != MICROSECOND
        && field != NANOSECOND
        && (count > i32::MAX as i64 || count < i32::MIN as i64)
    {
        return Err(DbException::get_invalid_value("DATEADD count", &count.to_string()));
    }
    require_date_time(v)?;
    let (mut date_value, mut time_nanos) = dt::date_and_time_from_value(v)?;
    let is_time = matches!(v, Value::Time(_) | Value::TimeTz { .. });
    let time_part = || DbException::get_invalid_value("DATEADD time part", get_field_name(field));
    match field {
        MILLENNIUM => return add_years_months(field, true, count * 1_000, v, is_time, date_value, time_nanos),
        CENTURY => return add_years_months(field, true, count * 100, v, is_time, date_value, time_nanos),
        DECADE => return add_years_months(field, true, count * 10, v, is_time, date_value, time_nanos),
        YEAR => return add_years_months(field, true, count, v, is_time, date_value, time_nanos),
        QUARTER => return add_years_months(field, false, count * 3, v, is_time, date_value, time_nanos),
        MONTH => return add_years_months(field, false, count, v, is_time, date_value, time_nanos),
        WEEK | ISO_WEEK | DAY_OF_WEEK | DOW | ISO_DAY_OF_WEEK | DAY | DAY_OF_YEAR => {
            if matches!(field, WEEK | ISO_WEEK) {
                count *= 7;
            }
            if is_time {
                return Err(time_part());
            }
            date_value = dt::date_value_from_absolute_day(dt::absolute_day_from_date_value(date_value) + count);
            return Ok(dt::date_time_to_value(v, date_value, time_nanos));
        }
        HOUR => count *= NANOS_PER_HOUR,
        MINUTE => count *= NANOS_PER_MINUTE,
        SECOND | EPOCH => count *= NANOS_PER_SECOND,
        MILLISECOND => count = count.wrapping_mul(1_000_000),
        MICROSECOND => count = count.wrapping_mul(1_000),
        NANOSECOND => {}
        TIMEZONE_HOUR => return add_to_time_zone(field, count * 3_600, v),
        TIMEZONE_MINUTE => return add_to_time_zone(field, count * 60, v),
        TIMEZONE_SECOND => return add_to_time_zone(field, count, v),
        _ => return Err(DbException::unsupported(&format!("DATEADD {}", get_field_name(field)))),
    }
    time_nanos = time_nanos.wrapping_add(count);
    if !(0..NANOS_PER_DAY).contains(&time_nanos) {
        let d = if time_nanos >= NANOS_PER_DAY {
            time_nanos / NANOS_PER_DAY
        } else {
            (time_nanos - NANOS_PER_DAY + 1) / NANOS_PER_DAY
        };
        date_value = dt::date_value_from_absolute_day(dt::absolute_day_from_date_value(date_value) + d);
        time_nanos -= d * NANOS_PER_DAY;
    }
    if matches!(v, Value::Date(_)) {
        return Ok(Value::Timestamp { date_value, time_nanos });
    }
    Ok(dt::date_time_to_value(v, date_value, time_nanos))
}

fn add_years_months(
    field: i32,
    years: bool,
    count: i64,
    v: &Value,
    is_time: bool,
    date_value: i64,
    time_nanos: i64,
) -> R<Value> {
    if is_time {
        return Err(DbException::get_invalid_value("DATEADD time part", get_field_name(field)));
    }
    let mut year = dt::year_from_date_value(date_value) as i64;
    let mut month = dt::month_from_date_value(date_value) as i64;
    if years {
        year += count;
    } else {
        month += count;
    }
    Ok(dt::date_time_to_value(
        v,
        dt::date_value_from_denormalized_date(year, month, dt::day_from_date_value(date_value)),
        time_nanos,
    ))
}

/// `MathUtils.convertLongToInt`: clamped.
fn convert_long_to_int(l: i64) -> i32 {
    l.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

fn add_to_time_zone(field: i32, count: i64, v: &Value) -> R<Value> {
    Ok(match v {
        Value::TimestampTz { date_value, time_nanos, offset_seconds } => Value::TimestampTz {
            date_value: *date_value,
            time_nanos: *time_nanos,
            offset_seconds: convert_long_to_int(count + *offset_seconds as i64),
        },
        Value::TimeTz { nanos, offset_seconds } => {
            Value::TimeTz { nanos: *nanos, offset_seconds: convert_long_to_int(count + *offset_seconds as i64) }
        }
        _ => return Err(DbException::unsupported(&format!("DATEADD {}", get_field_name(field)))),
    })
}

/// `datediff(session, field, v1, v2)`.
fn datediff(field: i32, v1: &Value, v2: &Value) -> R<i64> {
    require_date_time(v1)?;
    require_date_time(v2)?;
    let (date_value1, time_nanos1) = dt::date_and_time_from_value(v1)?;
    let absolute1 = dt::absolute_day_from_date_value(date_value1);
    let (date_value2, time_nanos2) = dt::date_and_time_from_value(v2)?;
    let absolute2 = dt::absolute_day_from_date_value(date_value2);
    let year = dt::year_from_date_value;
    let month = dt::month_from_date_value;
    Ok(match field {
        NANOSECOND => (absolute2 - absolute1) * NANOS_PER_DAY + (time_nanos2 - time_nanos1),
        MICROSECOND => {
            (absolute2 - absolute1) * (dt::MILLIS_PER_DAY * 1_000) + (time_nanos2 / 1_000 - time_nanos1 / 1_000)
        }
        MILLISECOND => {
            (absolute2 - absolute1) * dt::MILLIS_PER_DAY + (time_nanos2 / 1_000_000 - time_nanos1 / 1_000_000)
        }
        SECOND | EPOCH => {
            (absolute2 - absolute1) * 86_400 + (time_nanos2 / NANOS_PER_SECOND - time_nanos1 / NANOS_PER_SECOND)
        }
        MINUTE => {
            (absolute2 - absolute1) * 1_440 + (time_nanos2 / NANOS_PER_MINUTE - time_nanos1 / NANOS_PER_MINUTE)
        }
        HOUR => (absolute2 - absolute1) * 24 + (time_nanos2 / NANOS_PER_HOUR - time_nanos1 / NANOS_PER_HOUR),
        DAY | DAY_OF_YEAR | DAY_OF_WEEK | DOW | ISO_DAY_OF_WEEK => absolute2 - absolute1,
        WEEK => weekdiff(absolute1, absolute2, FIRST_DAY_OF_WEEK),
        ISO_WEEK => weekdiff(absolute1, absolute2, 1),
        MONTH => {
            (year(date_value2) - year(date_value1)) as i64 * 12 + month(date_value2) as i64
                - month(date_value1) as i64
        }
        QUARTER => {
            (year(date_value2) - year(date_value1)) as i64 * 4 + ((month(date_value2) - 1) / 3) as i64
                - ((month(date_value1) - 1) / 3) as i64
        }
        MILLENNIUM => (millennium(year(date_value2)) - millennium(year(date_value1))) as i64,
        CENTURY => (century(year(date_value2)) - century(year(date_value1))) as i64,
        DECADE => (decade(year(date_value2)) - decade(year(date_value1))) as i64,
        YEAR => (year(date_value2) - year(date_value1)) as i64,
        TIMEZONE_HOUR | TIMEZONE_MINUTE | TIMEZONE_SECOND => {
            let o1 = offset_of(v1, date_value1, time_nanos1);
            let o2 = offset_of(v2, date_value2, time_nanos2);
            (match field {
                TIMEZONE_HOUR => o2 / 3_600 - o1 / 3_600,
                TIMEZONE_MINUTE => o2 / 60 - o1 / 60,
                _ => o2 - o1,
            }) as i64
        }
        _ => return Err(DbException::unsupported(&format!("DATEDIFF {}", get_field_name(field)))),
    })
}

fn weekdiff(mut absolute1: i64, mut absolute2: i64, first_day_of_week: i32) -> i64 {
    absolute1 += 4 - first_day_of_week as i64;
    let mut r1 = absolute1 / 7;
    if absolute1 < 0 && r1 * 7 != absolute1 {
        r1 -= 1;
    }
    absolute2 += 4 - first_day_of_week as i64;
    let mut r2 = absolute2 / 7;
    if absolute2 < 0 && r2 * 7 != absolute2 {
        r2 -= 1;
    }
    r2 - r1
}

fn millennium(year: i32) -> i32 {
    if year > 0 { (year + 999) / 1_000 } else { year / 1_000 }
}

fn century(year: i32) -> i32 {
    if year > 0 { (year + 99) / 100 } else { year / 100 }
}

fn decade(year: i32) -> i32 {
    if year >= 0 { year / 10 } else { (year - 9) / 10 }
}

/// A NUMERIC from an unscaled value and a scale.
fn numeric(unscaled: i128, scale: i32) -> Value {
    let bd = BigDecimal { negative: unscaled < 0, digits: unscaled.unsigned_abs().to_string(), scale };
    Value::Numeric { unscaled: bd.unscaled_bytes(), scale: bd.scale }
}

/// `BigDecimal.valueOf(nanos).divide(BD_NANOS_PER_SECOND)`: the exact quotient at the smallest scale that holds
/// it, `(unscaled, scale)`.
fn nanos_to_seconds(nanos: i128) -> (i128, i32) {
    let mut unscaled = nanos;
    let mut scale = 9;
    while scale > 0 && unscaled % 10 == 0 {
        unscaled /= 10;
        scale -= 1;
    }
    (unscaled, scale)
}

/// `extractEpoch(session, value)`.
fn extract_epoch(value: &Value) -> R<Value> {
    if let Value::Interval { qualifier, .. } = value {
        use crate::value::interval as iv;
        if iv::is_year_month(vt::INTERVAL_YEAR + qualifier) {
            let ym = iv::from_absolute(iv::YEAR_TO_MONTH, iv::to_absolute(value))?;
            let (_, n, l, r) = iv::fields(&ym).unwrap_or((0, false, 0, 0));
            let bi = l as i128 * 31_557_600 + r as i128 * 2_592_000;
            return Ok(numeric(if n { -bi } else { bi }, 0));
        }
        let (u, s) = nanos_to_seconds(iv::to_absolute(value));
        return Ok(numeric(u, s));
    }
    require_date_time(value)?;
    let (date_value, time_nanos) = dt::date_and_time_from_value(value)?;
    let days = dt::absolute_day_from_date_value(date_value) as i128;
    Ok(match value {
        Value::Time(_) => {
            let (u, s) = nanos_to_seconds(time_nanos as i128);
            numeric(u, s)
        }
        Value::Date(_) => numeric(days * dt::SECONDS_PER_DAY as i128, 0),
        _ => {
            let (u, s) = nanos_to_seconds(time_nanos as i128);
            let pow = 10i128.pow(s as u32);
            let mut total = u + days * dt::SECONDS_PER_DAY as i128 * pow;
            if let Value::TimestampTz { offset_seconds, .. } | Value::TimeTz { offset_seconds, .. } = value {
                total -= *offset_seconds as i128 * pow;
            }
            numeric(total, s)
        }
    })
}

/// `lastDay(session, v)`.
fn last_day(v: &Value) -> R<Value> {
    let date_value = match v {
        Value::Date(d) => *d,
        Value::Timestamp { date_value, .. } | Value::TimestampTz { date_value, .. } => *date_value,
        _ => {
            let s = crate::value::ops::string_of(v)?;
            match dt::parse_timestamp_value(&s, true)? {
                Value::TimestampTz { date_value, .. } => date_value,
                _ => return Err(DbException::internal("LAST_DAY")),
            }
        }
    };
    let (year, month) = (dt::year_from_date_value(date_value), dt::month_from_date_value(date_value));
    let day = dt::get_days_in_month(year, month);
    let last = dt::date_value_of(year as i64, month, day);
    if last == date_value && matches!(v, Value::Date(_)) {
        return Ok(v.clone());
    }
    Ok(Value::Date(last))
}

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

/// `DateFormatSymbols.getWeekdays()` (index 1 is Sunday).
const WEEKDAYS: [&str; 8] = ["", "Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// `DayMonthNameFunction.getValue(session)`.
pub fn day_month_name(v: &Value, month: bool) -> R<Value> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    let date_value = dt::date_and_time_from_value(v)?.0;
    let s = if month {
        MONTHS[(dt::month_from_date_value(date_value) - 1) as usize]
    } else {
        WEEKDAYS[dt::get_day_of_week(date_value, 0) as usize]
    };
    Ok(Value::Varchar(s.to_string()))
}

/// `getUnenclosedSQL` of a date-time function, from its arguments' SQL.
pub fn sql(function: DtFunction, field: i32, args: &[String]) -> String {
    let a = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    match function {
        DtFunction::LastDay => format!("LAST_DAY({})", a(0)),
        DtFunction::Extract => format!("EXTRACT({} FROM {})", get_field_name(field), a(0)),
        DtFunction::DateTrunc => format!("DATE_TRUNC({}, {})", get_field_name(field), a(0)),
        DtFunction::DateAdd | DtFunction::DateDiff => {
            format!("{}({}, {}, {})", function.name(), get_field_name(field), a(0), a(1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_seconds_keep_the_smallest_exact_scale() {
        assert_eq!(nanos_to_seconds(1_500_000_000), (15, 1));
        assert_eq!(nanos_to_seconds(0), (0, 0));
        assert_eq!(nanos_to_seconds(1), (1, 9));
    }

    #[test]
    fn fields_by_name() {
        assert_eq!(get_field("sql_tsi_week").unwrap(), WEEK);
        assert_eq!(get_field("ISOYEAR").unwrap(), ISO_WEEK_YEAR);
        assert!(get_field("FORTNIGHT").is_err());
    }
}
