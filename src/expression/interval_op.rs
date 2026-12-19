//! `org.h2.expression.IntervalOperation`: arithmetic with INTERVAL values and date-time subtraction, and the
//! choice `BinaryOperation.optimizeInterval` / `optimizeDateTime` makes for them.

use crate::expression::BinaryOp;
use crate::message::{self, DbException};
use crate::util::big_decimal::BigDecimal;
use crate::util::date_time as dt;
use crate::util::date_time::{NANOS_PER_DAY, NANOS_PER_HOUR, NANOS_PER_SECOND};
use crate::value::Value;
use crate::value::interval as iv;
use crate::value::ops::{self, Conversion};
use crate::value::type_info::{TypeInfo, vt};

type R<T> = Result<T, DbException>;

/// `IntervalOperation.IntervalOpType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntervalOpType {
    IntervalPlusInterval,
    IntervalMinusInterval,
    IntervalDivideInterval,
    DatetimePlusInterval,
    DatetimeMinusInterval,
    IntervalMultiplyNumeric,
    IntervalDivideNumeric,
    DatetimeMinusDatetime,
}

/// `DataType.isDateTimeType(type)`.
pub fn is_date_time_type(t: i32) -> bool {
    (vt::DATE..=vt::TIMESTAMP_TZ).contains(&t)
}

/// `DataType.isNumericType(type)`.
fn is_numeric_type(t: i32) -> bool {
    (vt::TINYINT..=vt::DECFLOAT).contains(&t)
}

/// `BinaryOperation.getUnsupported(l, r)`.
fn unsupported(op: BinaryOp, l: i32, r: i32) -> DbException {
    let o = match op {
        BinaryOp::Plus => '+',
        BinaryOp::Minus => '-',
        BinaryOp::Multiply => '*',
        BinaryOp::Divide => '/',
    };
    let n = crate::value::type_info::type_name;
    DbException::get(message::FEATURE_NOT_SUPPORTED_1, &[&format!("{} {o} {}", n(l), n(r))])
}

/// What `BinaryOperation.optimize` makes of an operation with these operand types when it is an
/// `IntervalOperation`: the operation and whether its operands are swapped. `Ok(None)` when the operation is
/// not one (no interval operand, or date-time arithmetic of another kind).
pub fn choose(op: BinaryOp, l: i32, r: i32) -> R<Option<(IntervalOpType, bool)>> {
    use IntervalOpType::*;
    let (li, ri) = (iv::is_interval_type(l), iv::is_interval_type(r));
    if li || ri {
        // optimizeInterval
        let kind = |t: i32| {
            if iv::is_interval_type(t) {
                Some(0)
            } else if is_numeric_type(t) {
                Some(1)
            } else if is_date_time_type(t) {
                Some(2)
            } else {
                None
            }
        };
        let (Some(lk), Some(rk)) = (kind(l), kind(r)) else { return Err(unsupported(op, l, r)) };
        let same_group = iv::is_year_month(l) == iv::is_year_month(r);
        let found = match (op, lk, rk) {
            (BinaryOp::Plus, 0, 0) if same_group => Some((IntervalPlusInterval, false)),
            (BinaryOp::Plus, 0, 2) if !(r == vt::TIME && iv::is_year_month(l)) => Some((DatetimePlusInterval, true)),
            (BinaryOp::Plus, 2, 0) if !(l == vt::TIME && iv::is_year_month(r)) => Some((DatetimePlusInterval, false)),
            (BinaryOp::Minus, 0, 0) if same_group => Some((IntervalMinusInterval, false)),
            (BinaryOp::Minus, 2, 0) if !(l == vt::TIME && iv::is_year_month(r)) => Some((DatetimeMinusInterval, false)),
            (BinaryOp::Multiply, 0, 1) => Some((IntervalMultiplyNumeric, false)),
            (BinaryOp::Multiply, 1, 0) => Some((IntervalMultiplyNumeric, true)),
            (BinaryOp::Divide, 0, 1) => Some((IntervalDivideNumeric, false)),
            (BinaryOp::Divide, 0, 0) if same_group => Some((IntervalDivideInterval, false)),
            _ => None,
        };
        return found.map(Some).ok_or_else(|| unsupported(op, l, r));
    }
    // optimizeDateTime: date-time minus date-time
    if op == BinaryOp::Minus
        && ((matches!(l, vt::DATE | vt::TIMESTAMP | vt::TIMESTAMP_TZ) && is_date_time_type(r))
            || (matches!(l, vt::TIME | vt::TIME_TZ) && is_date_time_type(r)))
    {
        return Ok(Some((DatetimeMinusDatetime, false)));
    }
    Ok(None)
}

/// The result type (`IntervalOperation` constructor).
pub fn result_type(op: IntervalOpType, l: &TypeInfo, r: &TypeInfo, forced: Option<&TypeInfo>) -> TypeInfo {
    use IntervalOpType::*;
    let (lt, rt) = (l.value_type, r.value_type);
    match op {
        IntervalPlusInterval | IntervalMinusInterval => TypeInfo::of(ops::higher_order(lt, rt)),
        IntervalDivideInterval => {
            if iv::is_year_month(lt) {
                TypeInfo::get(vt::NUMERIC, 60, 40, None)
            } else {
                TypeInfo::get(vt::NUMERIC, 96, 64, None)
            }
        }
        DatetimePlusInterval | DatetimeMinusInterval | IntervalMultiplyNumeric | IntervalDivideNumeric => l.clone(),
        DatetimeMinusDatetime => {
            if let Some(f) = forced {
                f.clone()
            } else if matches!(lt, vt::TIME | vt::TIME_TZ) && matches!(rt, vt::TIME | vt::TIME_TZ) {
                TypeInfo::of(vt::INTERVAL_HOUR_TO_SECOND)
            } else if lt == vt::DATE && rt == vt::DATE {
                TypeInfo::of(vt::INTERVAL_DAY)
            } else {
                TypeInfo::of(vt::INTERVAL_DAY_TO_SECOND)
            }
        }
    }
}

/// `IntervalOperation.getOperationToken()`.
pub fn token(op: IntervalOpType) -> char {
    use IntervalOpType::*;
    match op {
        IntervalPlusInterval | DatetimePlusInterval => '+',
        IntervalMinusInterval | DatetimeMinusInterval | DatetimeMinusDatetime => '-',
        IntervalMultiplyNumeric => '*',
        IntervalDivideInterval | IntervalDivideNumeric => '/',
    }
}

/// `IntervalOperation.getForcedTypeSQL(builder, forcedType)`.
pub fn forced_type_sql(t: &TypeInfo) -> String {
    let p = if t.get_precision() == iv::DEFAULT_PRECISION { -1 } else { t.get_precision() };
    let s = if t.get_scale() == iv::DEFAULT_SCALE { -1 } else { t.get_scale() };
    iv::type_name(t.value_type - vt::INTERVAL_YEAR, p, s, true)
}

/// `Value.getBigDecimal()` of a numeric operand.
fn big_decimal(v: &Value) -> R<BigDecimal> {
    Ok(match v {
        Value::Numeric { unscaled, scale } | Value::Decfloat { unscaled, scale, special: 0 } => {
            BigDecimal::from_unscaled_bytes(unscaled, *scale)
        }
        Value::Double(d) => BigDecimal::from_f64(*d)
            .ok_or_else(|| DbException::get(message::DATA_CONVERSION_ERROR_1, &[&ops::get_trace_sql(v)]))?,
        Value::Real(f) => BigDecimal::from_f64(*f as f64)
            .ok_or_else(|| DbException::get(message::DATA_CONVERSION_ERROR_1, &[&ops::get_trace_sql(v)]))?,
        Value::Decfloat { .. } => {
            return Err(DbException::get(message::DATA_CONVERSION_ERROR_1, &[&ops::get_trace_sql(v)]));
        }
        _ => BigDecimal::from_i64(ops::get_long(v)?),
    })
}

fn too_large() -> DbException {
    DbException::unsupported("interval arithmetic beyond 128-bit integers")
}

/// `a / b` at `scale` fractional digits, rounded HALF_DOWN (`BigDecimal.divide(divisor, scale, HALF_DOWN)` of two
/// integers), by long division of the decimal digits.
fn divide_scaled(a: i128, b: i128, scale: u32) -> BigDecimal {
    let divisor = b.unsigned_abs();
    let mut digits = a.unsigned_abs().to_string();
    digits.extend(std::iter::repeat_n('0', scale as usize));
    let mut q = String::new();
    let mut rem: u128 = 0;
    for c in digits.bytes() {
        rem = rem * 10 + (c - b'0') as u128;
        q.push((b'0' + (rem / divisor) as u8) as char);
        rem %= divisor;
    }
    let mut bytes = q.into_bytes();
    if rem * 2 > divisor {
        let mut i = bytes.len();
        loop {
            if i == 0 {
                bytes.insert(0, b'1');
                break;
            }
            i -= 1;
            if bytes[i] == b'9' {
                bytes[i] = b'0';
            } else {
                bytes[i] += 1;
                break;
            }
        }
    }
    let s = String::from_utf8(bytes).unwrap_or_default();
    let t = s.trim_start_matches('0');
    let digits = if t.is_empty() { "0".to_string() } else { t.to_string() };
    let negative = (a < 0) != (b < 0) && digits != "0";
    BigDecimal { negative, digits, scale: scale as i32 }
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// `nanosFromValue(session, v)`: nanoseconds since the absolute day 0 of a date-time value.
fn nanos_from_value(v: &Value) -> R<i128> {
    let (d, n) = dt::date_and_time_from_value(v)?;
    Ok(dt::absolute_day_from_date_value(d) as i128 * NANOS_PER_DAY as i128 + n as i128)
}

/// `IntervalOperation.getValue(session)` on evaluated operands.
pub fn get_value(op: IntervalOpType, l: &Value, r: &Value, forced: Option<&TypeInfo>, result: &TypeInfo) -> R<Value> {
    use IntervalOpType::*;
    if l.is_null() || r.is_null() {
        return Ok(Value::Null);
    }
    let (lt, rt) = (ops::value_type(l), ops::value_type(r));
    match op {
        IntervalPlusInterval | IntervalMinusInterval => {
            let (a1, a2) = (iv::to_absolute(l), iv::to_absolute(r));
            let a = if op == IntervalPlusInterval { a1.checked_add(a2) } else { a1.checked_sub(a2) };
            iv::from_absolute(ops::higher_order(lt, rt) - vt::INTERVAL_YEAR, a.ok_or_else(too_large)?)
        }
        IntervalDivideInterval => {
            let (a1, a2) = (iv::to_absolute(l), iv::to_absolute(r));
            if a2 == 0 {
                let t = ops::get_trace_sql(&ops::convert_to(
                    &Value::Numeric { unscaled: BigDecimal::from_i128(a1, 0).unscaled_bytes(), scale: 0 },
                    &TypeInfo::NUMERIC_FLOATING_POINT,
                    Conversion::Convert,
                    None,
                )?);
                return Err(DbException::get(message::DIVISION_BY_ZERO_1, &[&t]));
            }
            let bd = divide_scaled(a1, a2, result.get_scale() as u32);
            Ok(Value::Numeric { unscaled: bd.unscaled_bytes(), scale: bd.scale })
        }
        DatetimePlusInterval | DatetimeMinusInterval => date_time_with_interval(op, l, r, lt, rt),
        IntervalMultiplyNumeric | IntervalDivideNumeric => {
            let a1 = iv::to_absolute(l);
            let a2 = big_decimal(r)?;
            let u2 = a2.unscaled_i128().ok_or_else(too_large)?;
            let n = if op == IntervalMultiplyNumeric {
                // (a1 * u2) / 10^scale, truncated toward zero
                let p = a1.checked_mul(u2).ok_or_else(too_large)?;
                BigDecimal::from_i128(p, a2.scale).to_big_integer().ok_or_else(too_large)?
            } else {
                if u2 == 0 {
                    return Err(DbException::get(
                        message::GENERAL_ERROR_1,
                        &["java.lang.ArithmeticException: / by zero"],
                    ));
                }
                // a1 / (u2 / 10^s) = a1 * 10^s / u2, which BigDecimal.divide must represent exactly
                let (mut num, mut den) = (a1, u2);
                if a2.scale >= 0 {
                    num = num
                        .checked_mul(10i128.checked_pow(a2.scale as u32).ok_or_else(too_large)?)
                        .ok_or_else(too_large)?;
                } else {
                    den = den
                        .checked_mul(10i128.checked_pow((-a2.scale) as u32).ok_or_else(too_large)?)
                        .ok_or_else(too_large)?;
                }
                let g = gcd(num.unsigned_abs(), den.unsigned_abs());
                let mut d = den.unsigned_abs() / g.max(1);
                while d % 2 == 0 {
                    d /= 2;
                }
                while d % 5 == 0 {
                    d /= 5;
                }
                if d != 1 {
                    return Err(DbException::get(
                        message::GENERAL_ERROR_1,
                        &[
                            "java.lang.ArithmeticException: Non-terminating decimal expansion; no exact representable decimal result.",
                        ],
                    ));
                }
                num / den
            };
            iv::from_absolute(lt - vt::INTERVAL_YEAR, n)
        }
        DatetimeMinusDatetime => {
            let mut result = if matches!(lt, vt::TIME | vt::TIME_TZ) && matches!(rt, vt::TIME | vt::TIME_TZ) {
                let mut diff = if let (Value::Time(a), Value::Time(b)) = (l, r) {
                    a - b
                } else {
                    let tz = TypeInfo::of(vt::TIME_TZ);
                    let (a, b) = (
                        ops::convert_to(l, &tz, Conversion::Convert, None)?,
                        ops::convert_to(r, &tz, Conversion::Convert, None)?,
                    );
                    match (a, b) {
                        (
                            Value::TimeTz { nanos: n1, offset_seconds: o1 },
                            Value::TimeTz { nanos: n2, offset_seconds: o2 },
                        ) => n1 - n2 + (o2 - o1) as i64 * NANOS_PER_SECOND,
                        _ => 0,
                    }
                };
                let negative = diff < 0;
                if negative {
                    diff = -diff;
                }
                iv::from(iv::HOUR_TO_SECOND, negative, diff / NANOS_PER_HOUR, diff % NANOS_PER_HOUR)?
            } else if forced.is_some_and(|f| iv::is_year_month(f.value_type)) {
                let (dv1, n1) = dt::date_and_time_from_value(l)?;
                let (dv2, n2) = dt::date_and_time_from_value(r)?;
                let today = dt::current_timestamp().0;
                let d1 = if matches!(lt, vt::TIME | vt::TIME_TZ) { today } else { dv1 };
                let d2 = if matches!(rt, vt::TIME | vt::TIME_TZ) { today } else { dv2 };
                let mut leading = 12 * (dt::year_from_date_value(d1) as i64 - dt::year_from_date_value(d2) as i64)
                    + dt::month_from_date_value(d1) as i64
                    - dt::month_from_date_value(d2) as i64;
                let (day1, day2) = (dt::day_from_date_value(d1), dt::day_from_date_value(d2));
                if leading >= 0 {
                    if day1 < day2 || (day1 == day2 && n1 < n2) {
                        leading -= 1;
                    }
                } else if day1 > day2 || (day1 == day2 && n1 > n2) {
                    leading += 1;
                }
                iv::from(iv::MONTH, leading < 0, leading.abs(), 0)?
            } else if let (Value::Date(a), Value::Date(b)) = (l, r) {
                let diff = dt::absolute_day_from_date_value(*a) - dt::absolute_day_from_date_value(*b);
                iv::from(iv::DAY, diff < 0, diff.abs(), 0)?
            } else {
                let mut diff = nanos_from_value(l)? - nanos_from_value(r)?;
                if lt == vt::TIMESTAMP_TZ || rt == vt::TIMESTAMP_TZ {
                    let tz = TypeInfo::of(vt::TIMESTAMP_TZ);
                    let off = |v: &Value| -> R<i64> {
                        Ok(match ops::convert_to(v, &tz, Conversion::Convert, None)? {
                            Value::TimestampTz { offset_seconds, .. } => offset_seconds as i64,
                            _ => 0,
                        })
                    };
                    diff += ((off(r)? - off(l)?) * NANOS_PER_SECOND) as i128;
                }
                iv::from_absolute(iv::DAY_TO_SECOND, diff)?
            };
            if let Some(f) = forced {
                result = ops::convert_to(&result, f, Conversion::Cast, None)?;
            }
            Ok(result)
        }
    }
}

/// `getDateTimeWithInterval(session, l, r, lType, rType)`.
fn date_time_with_interval(op: IntervalOpType, l: &Value, r: &Value, lt: i32, rt: i32) -> R<Value> {
    let plus = op == IntervalOpType::DatetimePlusInterval;
    let time_with = |nanos: i64| -> R<i64> {
        let a2 = iv::to_absolute(r);
        let n = if plus { nanos as i128 + a2 } else { nanos as i128 - a2 };
        if n < 0 || n >= NANOS_PER_DAY as i128 {
            return Err(DbException::get(message::NUMERIC_VALUE_OUT_OF_RANGE_1, &[&n.to_string()]));
        }
        Ok(n as i64)
    };
    match l {
        Value::Time(n) => {
            if iv::is_year_month(rt) {
                return Err(DbException::internal(&format!("type={rt}")));
            }
            Ok(Value::Time(time_with(*n)?))
        }
        Value::TimeTz { nanos, offset_seconds } => {
            if iv::is_year_month(rt) {
                return Err(DbException::internal(&format!("type={rt}")));
            }
            Ok(Value::TimeTz { nanos: time_with(*nanos)?, offset_seconds: *offset_seconds })
        }
        Value::Date(_) | Value::Timestamp { .. } | Value::TimestampTz { .. } => {
            if iv::is_year_month(rt) {
                let mut m = iv::to_absolute(r) as i64;
                if !plus {
                    m = -m;
                }
                return crate::expression::date_time_fn::dateadd(crate::expression::date_time_fn::MONTH, m, l);
            }
            let a2 = iv::to_absolute(r);
            if let Value::Date(d) = l {
                let a1 = dt::absolute_day_from_date_value(*d) as i128;
                let days = a2 / NANOS_PER_DAY as i128;
                let n = if plus { a1 + days } else { a1 - days };
                return Ok(Value::Date(dt::date_value_from_absolute_day(n as i64)));
            }
            let (dv, n) = dt::date_and_time_from_value(l)?;
            let mut absolute_day = dt::absolute_day_from_date_value(dv);
            let mut time_nanos = n;
            let (dd, dn) = ((a2 / NANOS_PER_DAY as i128) as i64, (a2 % NANOS_PER_DAY as i128) as i64);
            if plus {
                absolute_day += dd;
                time_nanos += dn;
            } else {
                absolute_day -= dd;
                time_nanos -= dn;
            }
            if time_nanos >= NANOS_PER_DAY {
                time_nanos -= NANOS_PER_DAY;
                absolute_day += 1;
            } else if time_nanos < 0 {
                time_nanos += NANOS_PER_DAY;
                absolute_day -= 1;
            }
            Ok(dt::date_time_to_value(l, dt::date_value_from_absolute_day(absolute_day), time_nanos))
        }
        _ => Err(DbException::internal(&format!("type={lt}"))),
    }
}
