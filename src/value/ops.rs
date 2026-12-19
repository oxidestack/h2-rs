//! Value behaviour of `org.h2.value.Value` beyond storage: type, SQL literal form, conversion, comparison.

use std::cmp::Ordering;

use super::type_info::{ExtTypeInfo, TypeInfo, vt};
use super::{LobData, Value};
use crate::message::{self, DbException};
use crate::util::big_decimal::BigDecimal;

type R<T> = Result<T, DbException>;

/// `Value.convertTo` conversion modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conversion {
    Convert,
    Cast,
    Assign,
}

/// `getValueType()`.
pub fn value_type(v: &Value) -> i32 {
    match v {
        Value::Null => vt::NULL,
        Value::Boolean(_) => vt::BOOLEAN,
        Value::Tinyint(_) => vt::TINYINT,
        Value::Smallint(_) => vt::SMALLINT,
        Value::Integer(_) => vt::INTEGER,
        Value::Bigint(_) => vt::BIGINT,
        Value::Numeric { .. } => vt::NUMERIC,
        Value::Decfloat { .. } => vt::DECFLOAT,
        Value::Double(_) => vt::DOUBLE,
        Value::Real(_) => vt::REAL,
        Value::Time(_) => vt::TIME,
        Value::TimeTz { .. } => vt::TIME_TZ,
        Value::Date(_) => vt::DATE,
        Value::Timestamp { .. } => vt::TIMESTAMP,
        Value::TimestampTz { .. } => vt::TIMESTAMP_TZ,
        Value::Varbinary(_) => vt::VARBINARY,
        Value::Binary(_) => vt::BINARY,
        Value::JavaObject(_) => vt::JAVA_OBJECT,
        Value::Uuid { .. } => vt::UUID,
        Value::Varchar(_) => vt::VARCHAR,
        Value::VarcharIgnorecase(_) => vt::VARCHAR_IGNORECASE,
        Value::Char(_) => vt::CHAR,
        Value::Enum { .. } => vt::ENUM,
        Value::Interval { qualifier, .. } => vt::INTERVAL_YEAR + qualifier,
        Value::Blob { .. } => vt::BLOB,
        Value::Clob { .. } => vt::CLOB,
        Value::Array(_) => vt::ARRAY,
        Value::Row(_) => vt::ROW,
        Value::Geometry(_) => vt::GEOMETRY,
        Value::Json(_) => vt::JSON,
    }
}

fn utf16_len(s: &str) -> i64 {
    s.encode_utf16().count() as i64
}

/// `getType()`: the type of a value with its own precision.
pub fn type_of(v: &Value) -> TypeInfo {
    match v {
        Value::Varchar(s) | Value::VarcharIgnorecase(s) | Value::Char(s) => {
            TypeInfo::get(value_type(v), utf16_len(s).max(if matches!(v, Value::Char(_)) { 1 } else { 0 }), -1, None)
        }
        Value::Varbinary(b) | Value::Binary(b) | Value::JavaObject(b) => {
            TypeInfo::get(value_type(v), b.len() as i64, -1, None)
        }
        Value::Clob { char_length, .. } => TypeInfo::get(vt::CLOB, *char_length, -1, None),
        Value::Blob { octet_length, .. } => TypeInfo::get(vt::BLOB, *octet_length, -1, None),
        Value::Numeric { unscaled, scale } => {
            let bd = BigDecimal::from_unscaled_bytes(unscaled, *scale);
            TypeInfo::get(vt::NUMERIC, bd.precision() as i64, *scale, None)
        }
        Value::Timestamp { .. } | Value::TimestampTz { .. } | Value::Time(_) | Value::TimeTz { .. } => {
            TypeInfo::of(value_type(v))
        }
        // ValueDecfloat.getType
        Value::Decfloat { unscaled, scale, special } => {
            let p = if *special == 0 { BigDecimal::from_unscaled_bytes(unscaled, *scale).precision() as i64 } else { 1 };
            TypeInfo::get(vt::DECFLOAT, p, 0, None)
        }
        // ValueArray.getType: the higher type of the elements
        Value::Array(list) => {
            let types: Vec<TypeInfo> = list.iter().map(type_of).collect();
            let component = TypeInfo::higher_of(&types).unwrap_or(TypeInfo::NULL);
            TypeInfo::get(vt::ARRAY, list.len() as i64, 0, Some(ExtTypeInfo::Array(Box::new(component))))
        }
        _ => TypeInfo::of(value_type(v)),
    }
}

fn quote_string(s: &str) -> String {
    let mut b = String::new();
    crate::util::string_utils::quote_string_sql(&mut b, s);
    b
}

/// `HasSQL` flags.
pub mod sql_flags {
    pub const DEFAULT: i32 = 0;
    pub const QUOTE_ONLY_WHEN_REQUIRED: i32 = 1;
    pub const REPLACE_LOBS_FOR_TRACE: i32 = 2;
    pub const NO_CASTS: i32 = 4;
    pub const ADD_PLAN_INFORMATION: i32 = 8;
    pub const TRACE: i32 = QUOTE_ONLY_WHEN_REQUIRED | REPLACE_LOBS_FOR_TRACE;
}

/// `getSQL(DEFAULT_SQL_FLAGS)`.
pub fn get_sql(v: &Value) -> String {
    get_sql_flags(v, sql_flags::DEFAULT)
}

/// `getSQL(builder, sqlFlags)`.
pub fn get_sql_flags(v: &Value, flags: i32) -> String {
    let casts = flags & sql_flags::NO_CASTS == 0;
    let special = |s: &str| format!("'{s}'");
    match v {
        Value::Null => "NULL".to_string(),
        Value::Boolean(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
        Value::Tinyint(x) if casts => format!("CAST({x} AS TINYINT)"),
        Value::Smallint(x) if casts => format!("CAST({x} AS SMALLINT)"),
        Value::Tinyint(x) => x.to_string(),
        Value::Smallint(x) => x.to_string(),
        Value::Integer(x) => x.to_string(),
        Value::Bigint(x) => {
            if casts && *x == *x as i32 as i64 {
                format!("CAST({x} AS BIGINT)")
            } else {
                x.to_string()
            }
        }
        Value::Numeric { unscaled, scale } => {
            let bd = BigDecimal::from_unscaled_bytes(unscaled, *scale);
            let s = bd.to_plain_string();
            if casts && !s.contains('.') && bd.to_i128().is_some_and(|x| i64::try_from(x).is_ok()) {
                format!("CAST({} AS NUMERIC({}))", bd.to_java_string(), bd.precision())
            } else {
                s
            }
        }
        Value::Double(d) => {
            let t = if d.is_nan() {
                special("NaN")
            } else if d.is_infinite() {
                special(if *d > 0.0 { "Infinity" } else { "-Infinity" })
            } else {
                crate::util::big_decimal::java_double_to_string(*d)
            };
            if casts { format!("CAST({t} AS DOUBLE PRECISION)") } else { t }
        }
        Value::Real(f) => {
            let t = if f.is_nan() {
                special("NaN")
            } else if f.is_infinite() {
                special(if *f > 0.0 { "Infinity" } else { "-Infinity" })
            } else {
                crate::util::big_decimal::java_float_to_string(*f)
            };
            if casts { format!("CAST({t} AS REAL)") } else { t }
        }
        Value::Decfloat { special: sp, .. } => {
            let t = match sp {
                0 => decfloat_string(v),
                -2 => special("Infinity"),
                -3 => special("-Infinity"),
                _ => special("NaN"),
            };
            if casts { format!("CAST({t} AS DECFLOAT)") } else { t }
        }
        Value::Varchar(s) => quote_string(s),
        Value::Char(s) if casts => format!("CAST({} AS CHAR({}))", quote_string(s), utf16_len(s).max(1)),
        Value::Char(s) => quote_string(s),
        Value::VarcharIgnorecase(s) if casts => {
            format!("CAST({} AS VARCHAR_IGNORECASE({}))", quote_string(s), utf16_len(s))
        }
        Value::VarcharIgnorecase(s) => quote_string(s),
        Value::Varbinary(b) => format!("X'{}'", crate::mvstore::data_utils::convert_bytes_to_hex(b)),
        Value::Binary(b) if casts => {
            format!("CAST(X'{}' AS BINARY({}))", crate::mvstore::data_utils::convert_bytes_to_hex(b), b.len().max(1))
        }
        Value::Binary(b) => format!("X'{}'", crate::mvstore::data_utils::convert_bytes_to_hex(b)),
        Value::JavaObject(b) if casts => {
            format!("CAST(X'{}' AS JAVA_OBJECT)", crate::mvstore::data_utils::convert_bytes_to_hex(b))
        }
        Value::JavaObject(b) => format!("X'{}'", crate::mvstore::data_utils::convert_bytes_to_hex(b)),
        Value::Timestamp { .. } => format!("TIMESTAMP '{}'", v.get_string().unwrap_or_default()),
        Value::TimestampTz { .. } => format!("TIMESTAMP WITH TIME ZONE '{}'", v.get_string().unwrap_or_default()),
        Value::Time(_) => format!("TIME '{}'", v.get_string().unwrap_or_default()),
        Value::TimeTz { .. } => format!("TIME WITH TIME ZONE '{}'", v.get_string().unwrap_or_default()),
        Value::Date(_) => format!("DATE '{}'", v.get_string().unwrap_or_default()),
        Value::Uuid { .. } => format!("UUID '{}'", v.get_string().unwrap_or_default()),
        Value::Clob { char_length, data: LobData::Small(b), .. } => {
            let text = quote_string(&String::from_utf8_lossy(b));
            if flags & (sql_flags::REPLACE_LOBS_FOR_TRACE | sql_flags::NO_CASTS) == 0 {
                format!("CAST({text} AS CHARACTER LARGE OBJECT({char_length}))")
            } else {
                text
            }
        }
        Value::Blob { octet_length, data: LobData::Small(b) } => {
            let hex = crate::mvstore::data_utils::convert_bytes_to_hex(b);
            if flags & (sql_flags::REPLACE_LOBS_FOR_TRACE | sql_flags::NO_CASTS) == 0 {
                format!("CAST(X'{hex}' AS BINARY LARGE OBJECT({octet_length}))")
            } else {
                format!("X'{hex}'")
            }
        }
        Value::Array(vs) => {
            format!("ARRAY [{}]", vs.iter().map(|x| get_sql_flags(x, flags)).collect::<Vec<_>>().join(", "))
        }
        Value::Row(vs) => {
            format!("ROW ({})", vs.iter().map(|x| get_sql_flags(x, flags)).collect::<Vec<_>>().join(", "))
        }
        Value::Json(b) => crate::util::json::sql_literal(b),
        // ValueGeometry.getSQL: the EWKT in plans, the EWKB otherwise
        Value::Geometry(b) if flags & sql_flags::ADD_PLAN_INFORMATION != 0 => {
            format!("GEOMETRY {}", quote_string(&geometry_string(b)))
        }
        Value::Geometry(b) => format!("GEOMETRY X'{}'", crate::mvstore::data_utils::convert_bytes_to_hex(b)),
        // ValueEnum.getSQL: a cast of the label to the type, without casts the quoted label
        Value::Enum { enumerators: Some(e), .. } if casts => {
            let t = TypeInfo::get(vt::ENUM, -1, 0, Some(ExtTypeInfo::Enum(e.clone())));
            format!("CAST({} AS {})", quote_string(&v.get_string().unwrap_or_default()), t.sql())
        }
        Value::Interval { qualifier, negative, leading, remaining } => {
            super::interval::format(*qualifier, *negative, *leading, *remaining)
        }
        other => other.get_string().map(|s| quote_string(&s)).unwrap_or_else(|| "NULL".to_string()),
    }
}

/// `getTraceSQL()` (literals as in error messages).
pub fn get_trace_sql(v: &Value) -> String {
    get_sql_flags(v, sql_flags::TRACE)
}

pub(crate) fn data_conversion_error(v: &Value, target: i32) -> DbException {
    let mut s = crate::value::type_info::type_name(value_type(v)).to_string();
    s.push_str(" to ");
    s.push_str(crate::value::type_info::type_name(target));
    DbException::get(message::DATA_CONVERSION_ERROR_1, &[&s])
}

fn data_conversion_error_value(v: &Value) -> DbException {
    DbException::get(message::DATA_CONVERSION_ERROR_1, &[&get_trace_sql(v)])
}

/// `getValueTooLongException`.
fn value_too_long(v: &Value, target: &TypeInfo, column: Option<&str>) -> DbException {
    let mut b = String::new();
    if let Some(c) = column {
        b.push_str(c);
        b.push(' ');
    }
    target.get_sql(&mut b);
    let p = type_of(v).get_precision();
    let mut trace = get_trace_sql(v);
    if trace.len() > 1000 {
        trace.truncate(1000);
        trace.push_str("...");
    }
    DbException::get(message::VALUE_TOO_LONG_2, &[&b, &format!("{trace} ({p})")])
}

fn numeric_out_of_range(s: &str, column: Option<&str>) -> DbException {
    match column {
        Some(c) => DbException::get(message::NUMERIC_VALUE_OUT_OF_RANGE_2, &[s, c]),
        None => DbException::get(message::NUMERIC_VALUE_OUT_OF_RANGE_1, &[s]),
    }
}

/// The value as a 64-bit integer, H2's `getLong()` (rounding decimals HALF_UP, parsing strings).
pub fn get_long(v: &Value) -> R<i64> {
    Ok(match v {
        Value::Boolean(b) => *b as i64,
        Value::Tinyint(x) => *x as i64,
        Value::Smallint(x) => *x as i64,
        Value::Integer(x) | Value::Enum { ordinal: x, .. } => *x as i64,
        Value::Bigint(x) => *x,
        // convertToLong(BigDecimal) / convertToLong(double): HALF_UP / Math.round, range checked
        Value::Numeric { unscaled, scale } | Value::Decfloat { unscaled, scale, special: 0 } => {
            decimal_to_long(&BigDecimal::from_unscaled_bytes(unscaled, *scale), None)?
        }
        Value::Double(d) => double_to_long(*d, None)?,
        Value::Real(f) => double_to_long(*f as f64, None)?,
        Value::Decfloat { .. } => return Err(data_conversion_error(v, vt::BIGINT)),
        Value::Varchar(s) | Value::Char(s) | Value::VarcharIgnorecase(s) => {
            let t = s.trim();
            t.parse::<i64>().map_err(|_| data_conversion_error_value(v))?
        }
        _ => return Err(data_conversion_error(v, vt::BIGINT)),
    })
}

/// `convertTo(targetType, provider, conversionMode, column)`.
pub fn convert_to(v: &Value, target: &TypeInfo, mode: Conversion, column: Option<&str>) -> R<Value> {
    let t = target.value_type;
    let vtype = value_type(v);
    if vtype == vt::NULL || (vtype == t && mode == Conversion::Convert && target.ext.is_none() && vtype != vt::CHAR) {
        return Ok(v.clone());
    }
    Ok(match t {
        vt::NULL => Value::Null,
        vt::VARCHAR | vt::VARCHAR_IGNORECASE | vt::CHAR => {
            if matches!(v, Value::Blob { .. } | Value::JavaObject(_)) {
                return Err(data_conversion_error(v, t));
            }
            let s = string_of(v)?;
            let mut s = s;
            if t == vt::CHAR {
                // Value.convertToChar
                let u: Vec<u16> = s.encode_utf16().collect();
                let mut new_len = u.len();
                if mode == Conversion::Convert {
                    while new_len > 0 && u[new_len - 1] == b' ' as u16 {
                        new_len -= 1;
                    }
                } else {
                    let p = target.get_precision().clamp(0, i32::MAX as i64) as usize;
                    let padding = crate::util::date_time::current_mode().char_padding;
                    if padding == crate::engine::mode::CharPadding::Always {
                        if new_len != p {
                            if new_len < p {
                                let mut padded = s.clone();
                                padded.extend(std::iter::repeat_n(' ', p - new_len));
                                return Ok(Value::Char(padded));
                            } else if mode == Conversion::Cast {
                                new_len = p;
                            } else {
                                while new_len > p {
                                    new_len -= 1;
                                    if u[new_len] != b' ' as u16 {
                                        return Err(value_too_long(v, target, column));
                                    }
                                }
                            }
                        }
                    } else {
                        if mode == Conversion::Cast && new_len > p {
                            new_len = p;
                        }
                        while new_len > 0 && u[new_len - 1] == b' ' as u16 {
                            new_len -= 1;
                        }
                        if mode == Conversion::Assign && new_len > p {
                            return Err(value_too_long(v, target, column));
                        }
                    }
                }
                if new_len != u.len() {
                    s = String::from_utf16_lossy(&u[..new_len]);
                }
                return Ok(Value::Char(s));
            }
            if mode != Conversion::Convert {
                let p = target.get_precision();
                if utf16_len(&s) > p {
                    if mode == Conversion::Assign {
                        return Err(value_too_long(v, target, column));
                    }
                    let u: Vec<u16> = s.encode_utf16().take(p as usize).collect();
                    s = String::from_utf16_lossy(&u);
                }
            }
            if t == vt::VARCHAR { Value::Varchar(s) } else { Value::VarcharIgnorecase(s) }
        }
        vt::CLOB => {
            let r = match v {
                Value::Clob { .. } => v.clone(),
                Value::JavaObject(_) => return Err(data_conversion_error(v, t)),
                _ => {
                    let s = string_of(v)?;
                    let bytes = s.as_bytes().to_vec();
                    Value::Clob {
                        char_length: utf16_len(&s),
                        octet_length: bytes.len() as i64,
                        data: LobData::Small(bytes),
                    }
                }
            };
            if mode == Conversion::Assign {
                if let Value::Clob { char_length, .. } = &r {
                    if *char_length > target.get_precision() {
                        return Err(value_too_long(&r, target, column));
                    }
                }
            }
            // Value.convertToClob: a CAST cuts a longer value to the precision (ValueClob.convertPrecision), as
            // UTF-16 characters; a lone surrogate the cut leaves is encoded as '?', as String.getBytes does
            if mode == Conversion::Cast {
                if let Value::Clob { char_length, data: LobData::Small(bytes), .. } = &r {
                    let p = target.get_precision();
                    if *char_length > p {
                        let units: Vec<u16> =
                            String::from_utf8_lossy(bytes).encode_utf16().take(p.max(0) as usize).collect();
                        let cut: String =
                            char::decode_utf16(units.iter().copied()).map(|c| c.unwrap_or('?')).collect();
                        return Ok(Value::Clob {
                            char_length: utf16_len(&cut),
                            octet_length: cut.len() as i64,
                            data: LobData::Small(cut.into_bytes()),
                        });
                    }
                }
            }
            r
        }
        vt::VARBINARY | vt::BINARY | vt::BLOB | vt::JAVA_OBJECT => {
            // Value.convertToJavaObject: from binary strings only; longer than the precision fails unless converting
            if t == vt::JAVA_OBJECT {
                let bytes = match v {
                    Value::Varbinary(b) | Value::Binary(b) | Value::JavaObject(b) => b.clone(),
                    Value::Blob { data: LobData::Small(b), .. } => b.clone(),
                    Value::Blob { .. } => return Err(DbException::unsupported("conversion of stored BLOBs")),
                    _ => return Err(data_conversion_error(v, t)),
                };
                if mode != Conversion::Convert && bytes.len() as i64 > target.get_precision() {
                    return Err(value_too_long(v, target, column));
                }
                return Ok(Value::JavaObject(bytes));
            }
            let bytes = match v {
                Value::Varbinary(b) | Value::Binary(b) | Value::JavaObject(b) => b.clone(),
                Value::Blob { data: LobData::Small(b), .. } => b.clone(),
                // ValueStringBase.getBytes: UTF-8
                Value::Varchar(s) | Value::Char(s) => s.as_bytes().to_vec(),
                // ValueLob.getBytes of a CLOB: the UTF-8 bytes of its characters
                Value::Clob { data: LobData::Small(b), .. } => b.clone(),
                Value::Uuid { high, low } => {
                    let mut b = high.to_be_bytes().to_vec();
                    b.extend_from_slice(&low.to_be_bytes());
                    b
                }
                // getBytes() of the integer types: big-endian two's complement
                Value::Tinyint(x) => x.to_be_bytes().to_vec(),
                Value::Smallint(x) => x.to_be_bytes().to_vec(),
                Value::Integer(x) => x.to_be_bytes().to_vec(),
                Value::Bigint(x) => x.to_be_bytes().to_vec(),
                Value::Geometry(b) | Value::Json(b) => b.clone(),
                Value::Blob { .. } => return Err(DbException::unsupported("conversion of stored BLOBs")),
                _ => return Err(data_conversion_error(v, t)),
            };
            // Value.convertToBlob / convertToVarbinary: a CAST cuts a longer value to the precision
            let mut bytes = bytes;
            if t == vt::BLOB {
                if mode == Conversion::Assign && bytes.len() as i64 > target.get_precision() {
                    return Err(value_too_long(v, target, column));
                }
                if mode == Conversion::Cast {
                    bytes.truncate(target.get_precision().clamp(0, i32::MAX as i64) as usize);
                }
                return Ok(Value::Blob { octet_length: bytes.len() as i64, data: LobData::Small(bytes) });
            }
            let p = target.get_precision();
            if mode != Conversion::Convert && bytes.len() as i64 > p {
                if mode == Conversion::Assign {
                    return Err(value_too_long(v, target, column));
                }
                if t == vt::VARBINARY {
                    bytes.truncate(p.max(0) as usize);
                }
            }
            match t {
                vt::VARBINARY => Value::Varbinary(bytes),
                vt::JAVA_OBJECT => Value::JavaObject(bytes),
                _ => {
                    let mut b = bytes;
                    if mode != Conversion::Convert {
                        b.resize(p.max(1) as usize, 0);
                    }
                    Value::Binary(b)
                }
            }
        }
        vt::BOOLEAN => match v {
            Value::Boolean(_) => v.clone(),
            Value::Tinyint(_) | Value::Smallint(_) | Value::Integer(_) | Value::Bigint(_) => {
                Value::Boolean(get_long(v)? != 0)
            }
            // Value.convertToBoolean: numbers are true when their signum is not 0
            Value::Numeric { unscaled, scale } | Value::Decfloat { unscaled, scale, special: 0 } => {
                Value::Boolean(!BigDecimal::from_unscaled_bytes(unscaled, *scale).is_zero())
            }
            // an infinity has a signum, NaN has none
            Value::Decfloat { special, .. } => Value::Boolean(*special != -1),
            Value::Double(d) => Value::Boolean(*d != 0.0),
            Value::Real(f) => Value::Boolean(*f != 0.0),
            // ValueStringBase.getBoolean: the words, else a number that is not 0
            Value::Varchar(s) | Value::Char(s) | Value::VarcharIgnorecase(s) => {
                let word = match s.trim().to_ascii_uppercase().as_str() {
                    "TRUE" | "T" | "YES" | "Y" => Some(true),
                    "FALSE" | "F" | "NO" | "N" => Some(false),
                    _ => None,
                };
                match word {
                    Some(b) => Value::Boolean(b),
                    None => match BigDecimal::parse(s.trim()) {
                        Some(d) => Value::Boolean(!d.is_zero()),
                        None => return Err(data_conversion_error_value(v)),
                    },
                }
            }
            _ => return Err(data_conversion_error(v, t)),
        },
        vt::TINYINT | vt::SMALLINT | vt::INTEGER | vt::BIGINT => {
            let x = match v {
                Value::Boolean(_)
                | Value::Tinyint(_)
                | Value::Smallint(_)
                | Value::Integer(_)
                | Value::Bigint(_)
                | Value::Varchar(_)
                | Value::Char(_)
                | Value::VarcharIgnorecase(_)
                | Value::Enum { .. } => get_long(v)?,
                Value::Numeric { unscaled, scale } | Value::Decfloat { unscaled, scale, special: 0 } => {
                    decimal_to_long(&BigDecimal::from_unscaled_bytes(unscaled, *scale), column)?
                }
                Value::Double(d) => double_to_long(*d, column)?,
                Value::Real(f) => double_to_long(*f as f64, column)?,
                Value::Interval { qualifier, negative, leading, remaining } => {
                    super::interval::get_long(*qualifier, *negative, *leading, *remaining)
                }
                // a binary string of exactly the type's width, big-endian
                Value::Binary(b) | Value::Varbinary(b)
                    if b.len()
                        == match t {
                            vt::TINYINT => 1,
                            vt::SMALLINT => 2,
                            vt::INTEGER => 4,
                            _ => 8,
                        } =>
                {
                    let mut x: i64 = if b[0] & 0x80 != 0 { -1 } else { 0 };
                    for byte in b {
                        x = (x << 8) | *byte as i64;
                    }
                    x
                }
                _ => return Err(data_conversion_error(v, t)),
            };
            let (min, max) = match t {
                vt::TINYINT => (i8::MIN as i64, i8::MAX as i64),
                vt::SMALLINT => (i16::MIN as i64, i16::MAX as i64),
                vt::INTEGER => (i32::MIN as i64, i32::MAX as i64),
                _ => (i64::MIN, i64::MAX),
            };
            if x < min || x > max {
                return Err(numeric_out_of_range(&x.to_string(), column));
            }
            match t {
                vt::TINYINT => Value::Tinyint(x as i8),
                vt::SMALLINT => Value::Smallint(x as i16),
                vt::INTEGER => Value::Integer(x as i32),
                _ => Value::Bigint(x),
            }
        }
        vt::NUMERIC => {
            let bd = match v {
                Value::Numeric { unscaled, scale } => BigDecimal::from_unscaled_bytes(unscaled, *scale),
                Value::Boolean(_) | Value::Tinyint(_) | Value::Smallint(_) | Value::Integer(_) | Value::Bigint(_) => {
                    BigDecimal::from_i64(get_long(v)?)
                }
                Value::Varchar(s) | Value::Char(s) => {
                    BigDecimal::parse(s.trim()).ok_or_else(|| data_conversion_error_value(v))?
                }
                Value::Interval { qualifier, negative, leading, remaining } => {
                    super::interval::get_big_decimal(*qualifier, *negative, *leading, *remaining)
                }
                Value::Decfloat { unscaled, scale, special: 0 } => BigDecimal::from_unscaled_bytes(unscaled, *scale),
                // ValueDouble.getBigDecimal: BigDecimal.valueOf(d); ValueReal: new BigDecimal(Float.toString(f))
                Value::Double(d) if d.is_finite() => {
                    BigDecimal::parse(&crate::util::big_decimal::java_double_to_string(*d)).ok_or_else(|| data_conversion_error_value(v))?
                }
                Value::Real(f) if f.is_finite() => {
                    BigDecimal::parse(&crate::util::big_decimal::java_float_to_string(*f)).ok_or_else(|| data_conversion_error_value(v))?
                }
                Value::Double(d) => {
                    return Err(DbException::get(message::DATA_CONVERSION_ERROR_1, &[&crate::util::big_decimal::java_double_to_string(*d)]));
                }
                Value::Real(f) => {
                    return Err(DbException::get(message::DATA_CONVERSION_ERROR_1, &[&crate::util::big_decimal::java_float_to_string(*f)]));
                }
                _ => return Err(data_conversion_error(v, t)),
            };
            // convertToNumeric: a non-NUMERIC source is always rescaled when its scale is out of range
            let mut bd = bd;
            let target_scale = target.get_scale();
            let only_smaller = crate::util::date_time::current_mode().convert_only_to_smaller_scale;
            let from_numeric = matches!(v, Value::Numeric { .. });
            if (!from_numeric && (bd.scale < 0 || bd.scale > super::type_info::NUMERIC_MAXIMUM_SCALE))
                || (mode != Conversion::Convert
                    && bd.scale != target_scale
                    && (bd.scale >= target_scale || !only_smaller))
            {
                bd = bd.set_scale(target_scale, crate::util::big_decimal::Rounding::HalfUp);
            }
            if mode != Conversion::Convert
                && bd.precision() as i64 > target.get_precision() - target_scale as i64 + bd.scale as i64
            {
                let r = Value::Numeric { unscaled: bd.unscaled_bytes(), scale: bd.scale };
                return Err(value_too_long(&r, target, column));
            }
            Value::Numeric { unscaled: bd.unscaled_bytes(), scale: bd.scale }
        }
        vt::DOUBLE | vt::REAL => {
            let f = match v {
                Value::Double(x) => *x,
                Value::Real(x) => *x as f64,
                Value::Numeric { unscaled, scale } | Value::Decfloat { unscaled, scale, special: 0 } => {
                    BigDecimal::from_unscaled_bytes(unscaled, *scale).to_f64()
                }
                Value::Decfloat { special: -2, .. } => f64::INFINITY,
                Value::Decfloat { special: -3, .. } => f64::NEG_INFINITY,
                Value::Decfloat { .. } => f64::NAN,
                Value::Varchar(s) => s.trim().parse::<f64>().map_err(|_| data_conversion_error_value(v))?,
                Value::Interval { qualifier, negative, leading, remaining } => {
                    super::interval::get_double(*qualifier, *negative, *leading, *remaining)
                }
                _ => get_long(v)? as f64,
            };
            if t == vt::DOUBLE { Value::Double(f) } else { Value::Real(f as f32) }
        }
        vt::DATE => convert_to_date(v)?,
        vt::TIME => convert_to_time(v, target, mode)?,
        vt::TIME_TZ => convert_to_time_tz(v, target, mode)?,
        vt::TIMESTAMP => convert_to_timestamp(v, target, mode)?,
        vt::TIMESTAMP_TZ => convert_to_timestamp_tz(v, target, mode)?,
        vt::DECFLOAT => {
            let d = convert_to_decfloat(v)?;
            // CAST and assignment round to the target precision
            match &d {
                Value::Decfloat { unscaled, scale, special: 0 } if mode != Conversion::Convert && target.precision > 0 => {
                    let bd = BigDecimal::from_unscaled_bytes(unscaled, *scale);
                    let (p, tp) = (bd.precision(), target.precision.min(i32::MAX as i64) as i32);
                    if p > tp { decfloat_of(&bd.set_scale(bd.scale - p + tp, crate::util::big_decimal::Rounding::HalfUp)) } else { d }
                }
                _ => d,
            }
        }
        vt::UUID => match v {
            Value::Uuid { .. } => v.clone(),
            Value::Varchar(s) | Value::Char(s) | Value::VarcharIgnorecase(s) => {
                parse_uuid(s).ok_or_else(|| data_conversion_error_value(v))?
            }
            // ValueUuid.get(byte[]): exactly 16 bytes
            Value::Binary(b) | Value::Varbinary(b) => {
                if b.len() != 16 {
                    return Err(DbException::get(message::DATA_CONVERSION_ERROR_1, &[&format!("UUID requires 16 bytes, got {}", b.len())]));
                }
                Value::Uuid {
                    high: i64::from_be_bytes(b[..8].try_into().unwrap()),
                    low: i64::from_be_bytes(b[8..].try_into().unwrap()),
                }
            }
            // JdbcUtils.deserializeUuid: the Java serialization of a java.util.UUID, 80 bytes
            Value::JavaObject(b) => {
                const PREFIX: &str = "aced00057372000e6a6176612e7574696c2e55554944bc9903f7986d852f0200024a000c6c65617374536967426974734a000b6d6f7374536967426974737870";
                let prefix: Vec<u8> = (0..PREFIX.len() / 2).map(|i| u8::from_str_radix(&PREFIX[2 * i..2 * i + 2], 16).unwrap()).collect();
                if b.len() == 80 && b[..64] == prefix[..] {
                    Value::Uuid {
                        high: i64::from_be_bytes(b[72..].try_into().unwrap()),
                        low: i64::from_be_bytes(b[64..72].try_into().unwrap()),
                    }
                } else {
                    return Err(DbException::get(message::DESERIALIZATION_FAILED_1, &["Is not a UUID"]));
                }
            }
            _ => return Err(data_conversion_error(v, t)),
        },
        // convertToRow
        vt::ROW => {
            let list = match v {
                Value::Row(l) => l.clone(),
                _ => vec![v.clone()],
            };
            match &target.ext {
                Some(ExtTypeInfo::Row(fields)) => {
                    if list.len() != fields.len() {
                        return Err(DbException::get(
                            message::DATA_CONVERSION_ERROR_1,
                            &[&format!("{} to {}", crate::value::type_info::type_name(value_type(v)), target.sql())],
                        ));
                    }
                    let mut out = Vec::with_capacity(list.len());
                    for (x, (_, ft)) in list.iter().zip(fields) {
                        out.push(if x.is_null() { Value::Null } else { convert_to(x, ft, mode, column)? });
                    }
                    Value::Row(out)
                }
                _ => Value::Row(list),
            }
        }
        vt::GEOMETRY => convert_to_geometry(v, &target.ext)?,
        vt::ENUM => match &target.ext {
            Some(ExtTypeInfo::Enum(e)) => convert_to_enum(v, e)?,
            _ => return Err(data_conversion_error(v, t)),
        },
        t if super::interval::is_interval_type(t) => convert_to_interval(v, target, mode, column)?,
        vt::ARRAY => convert_to_array(v, target, mode, column)?,
        vt::JSON => {
            let j = convert_to_json(v)?;
            if mode != Conversion::Convert {
                if let Value::Json(b) = &j {
                    if b.len() as i64 > target.get_precision() {
                        return Err(value_too_long(&j, target, column));
                    }
                }
            }
            j
        }
        _ => return Err(DbException::unsupported(&format!("conversion to {}", crate::value::type_info::type_name(t)))),
    })
}

/// `convertToGeometry(extTypeInfo)`: geometry values, EWKB (normalized), GeoJSON and EWKT, then the type
/// and SRID the target constrains.
fn convert_to_geometry(v: &Value, ext: &Option<ExtTypeInfo>) -> R<Value> {
    use crate::util::geometry as g;
    let conversion_error = |s: &str| DbException::get(message::DATA_CONVERSION_ERROR_1, &[s]);
    let bytes = match v {
        Value::Geometry(b) => b.clone(),
        Value::Binary(b) | Value::Varbinary(b) | Value::Blob { data: LobData::Small(b), .. } => {
            g::ewkb2ewkb(b).map_err(|_| conversion_error(&crate::mvstore::data_utils::convert_bytes_to_hex(b)))?
        }
        Value::Json(j) => {
            let srid = match ext {
                Some(ExtTypeInfo::Geometry { srid: Some(s), .. }) => *s,
                _ => 0,
            };
            g::geo_json_to_ewkb(j, srid).map_err(|_| conversion_error(&get_trace_sql(v)))?
        }
        Value::Char(_) | Value::Varchar(_) | Value::VarcharIgnorecase(_) | Value::Clob { .. } => {
            let s = string_of(v)?;
            g::ewkt2ewkb(&s).map_err(|_| conversion_error(&s))?
        }
        _ => return Err(data_conversion_error(v, vt::GEOMETRY)),
    };
    // ValueGeometry(bytes): a valid header
    let Some((type_and_dimension, srid)) = g::type_and_srid(&bytes) else {
        return Err(conversion_error(&crate::mvstore::data_utils::convert_bytes_to_hex(&bytes)));
    };
    if let Some(ExtTypeInfo::Geometry { type_, srid: want }) = ext {
        if (*type_ != 0 && type_and_dimension != *type_) || want.is_some_and(|w| w != srid) {
            let mut b = super::type_info::geometry_ext_sql(type_and_dimension, Some(srid));
            b.push_str(" -> ");
            b.push_str(&super::type_info::geometry_ext_sql(*type_, *want));
            return Err(conversion_error(&b));
        }
    }
    Ok(Value::Geometry(bytes))
}

/// `ValueGeometry.getString()`: EWKT with the geometry's own dimension system.
pub fn geometry_string(ewkb: &[u8]) -> String {
    let d = crate::util::geometry::type_and_srid(ewkb).map_or(0, |(t, _)| t / 1_000);
    crate::util::geometry::ewkb2ewkt(ewkb, d).unwrap_or_default()
}

/// The ordinal of the first enumerator: 1, or 0 under `ZERO_BASED_ENUMS` (`provider.zeroBasedEnums()`).
pub fn enum_base() -> i64 {
    if crate::engine::db_settings::current().zero_based_enums { 0 } else { 1 }
}

/// `ExtTypeInfoEnum.getValue(ordinal, provider)`.
pub fn enum_of_ordinal(e: &std::sync::Arc<Vec<String>>, ordinal: i64) -> R<Value> {
    let base = enum_base();
    if ordinal < base || ordinal >= e.len() as i64 + base {
        return Err(DbException::get(message::ENUM_VALUE_NOT_PERMITTED, &[&enum_trace_sql(e), &ordinal.to_string()]));
    }
    Ok(Value::Enum { ordinal: ordinal as i32, enumerators: Some(e.clone()) })
}

/// `ExtTypeInfoEnum.getValue(label, provider)`: matched trimmed and ignoring case.
pub fn enum_of_label(e: &std::sync::Arc<Vec<String>>, label: &str) -> R<Value> {
    let l = super::type_info::enum_sanitize(label)?;
    for (i, x) in e.iter().enumerate() {
        if super::type_info::enum_sanitize(x)? == l {
            return Ok(Value::Enum { ordinal: (i as i64 + enum_base()) as i32, enumerators: Some(e.clone()) });
        }
    }
    // ExtTypeInfoEnum.toString(): the type's SQL
    Err(DbException::get(message::ENUM_VALUE_NOT_PERMITTED, &[&enum_trace_sql(e), label]))
}

fn enum_trace_sql(e: &std::sync::Arc<Vec<String>>) -> String {
    let mut b = String::from("(");
    for (i, x) in e.iter().enumerate() {
        if i > 0 {
            b.push_str(", ");
        }
        crate::util::string_utils::quote_string_sql(&mut b, x);
    }
    b.push(')');
    b
}

/// `convertToEnum(extTypeInfo, provider)`.
fn convert_to_enum(v: &Value, e: &std::sync::Arc<Vec<String>>) -> R<Value> {
    match v {
        Value::Enum { enumerators: Some(x), .. } if x == e => Ok(v.clone()),
        Value::Enum { enumerators: Some(_), .. } => enum_of_label(e, &v.get_string().unwrap_or_default()),
        // a stored ordinal whose type was not applied
        Value::Enum { ordinal, enumerators: None } => enum_of_ordinal(e, *ordinal as i64),
        Value::Tinyint(_) | Value::Smallint(_) | Value::Integer(_) | Value::Bigint(_) | Value::Numeric { .. } | Value::Decfloat { .. } => {
            enum_of_ordinal(e, get_long(v)? as i32 as i64)
        }
        Value::Varchar(s) | Value::VarcharIgnorecase(s) | Value::Char(s) => enum_of_label(e, s),
        _ => Err(data_conversion_error(v, vt::ENUM)),
    }
}

/// Gives the stored values of a column of type `t` their type (`ValueDataType.readValue` with the column type):
/// ENUM ordinals get their enumerators, also inside arrays and rows.
pub fn apply_column_type(v: &mut Value, t: &TypeInfo) {
    match (v, &t.ext) {
        (Value::Null, _) => {}
        (x @ (Value::Integer(_) | Value::Enum { enumerators: None, .. }), Some(ExtTypeInfo::Enum(e))) => {
            let ordinal = match x {
                Value::Integer(i) | Value::Enum { ordinal: i, .. } => *i,
                _ => unreachable!(),
            };
            *x = Value::Enum { ordinal, enumerators: Some(e.clone()) };
        }
        (Value::Array(items), Some(ExtTypeInfo::Array(c))) => {
            for x in items {
                apply_column_type(x, c);
            }
        }
        (Value::Row(items), Some(ExtTypeInfo::Row(fields))) => {
            for (x, (_, ft)) in items.iter_mut().zip(fields) {
                apply_column_type(x, ft);
            }
        }
        _ => {}
    }
}

/// Whether values of the type need [`apply_column_type`].
pub fn needs_column_type(t: &TypeInfo) -> bool {
    match &t.ext {
        Some(ExtTypeInfo::Enum(_)) => true,
        Some(ExtTypeInfo::Array(c)) => needs_column_type(c),
        Some(ExtTypeInfo::Row(fields)) => fields.iter().any(|(_, ft)| needs_column_type(ft)),
        _ => false,
    }
}

/// `convertToArray(targetType, provider, conversionMode, column)`.
fn convert_to_array(v: &Value, target: &TypeInfo, mode: Conversion, column: Option<&str>) -> R<Value> {
    let mut list = match v {
        Value::Array(list) => list.clone(),
        Value::Blob { data: LobData::Small(b), .. } => vec![Value::Varbinary(b.clone())],
        Value::Clob { .. } => vec![Value::Varchar(string_of(v)?)],
        _ => vec![v.clone()],
    };
    if let Some(ExtTypeInfo::Array(component)) = &target.ext {
        if component.value_type != vt::UNKNOWN {
            for x in list.iter_mut() {
                *x = convert_to(x, component, mode, column)?;
            }
        }
    }
    if mode != Conversion::Convert {
        let p = target.get_precision();
        if list.len() as i64 > p {
            if mode == Conversion::Cast {
                list.truncate(p.max(0) as usize);
            } else {
                return Err(value_too_long(&Value::Array(list), target, column));
            }
        }
    }
    Ok(Value::Array(list))
}

/// `convertToLong(BigDecimal, column)`: rounded HALF_UP, out of range above 64 bits.
fn decimal_to_long(bd: &BigDecimal, column: Option<&str>) -> R<i64> {
    match bd.set_scale(0, crate::util::big_decimal::Rounding::HalfUp).unscaled_i128() {
        Some(x) if (i64::MIN as i128..=i64::MAX as i128).contains(&x) => Ok(x as i64),
        _ => Err(numeric_out_of_range(&bd.to_java_string(), column)),
    }
}

/// `Math.round(double)` as `convertToLong(double, column)` uses it.
fn double_to_long(x: f64, column: Option<&str>) -> R<i64> {
    if x > i64::MAX as f64 || x < i64::MIN as f64 {
        return Err(numeric_out_of_range(&crate::util::big_decimal::java_double_to_string(x), column));
    }
    // Math.round: floor(x + 0.5); NaN is 0
    Ok(if x.is_nan() { 0 } else { (x + 0.5).floor() as i64 })
}

/// `convertToIntervalYearMonth` / `convertToIntervalDayTime(targetType, conversionMode, column)`.
fn convert_to_interval(v: &Value, target: &TypeInfo, mode: Conversion, column: Option<&str>) -> R<Value> {
    use super::interval as iv;
    let t = target.value_type;
    let q = t - vt::INTERVAL_YEAR;
    let ym = iv::is_year_month(t);
    let multi = if ym { t == vt::INTERVAL_YEAR_TO_MONTH } else { t > vt::INTERVAL_MINUTE };
    let r = match v {
        Value::Tinyint(_) | Value::Smallint(_) | Value::Integer(_) | Value::Bigint(_) => {
            let l = get_long(v)?;
            iv::from(q, l < 0, l.unsigned_abs() as i64, 0)?
        }
        Value::Double(_) | Value::Real(_) => {
            let d = match v {
                Value::Double(d) => *d,
                Value::Real(f) => *f as f64,
                _ => 0.0,
            };
            if multi {
                let bd = BigDecimal::from_f64(d).ok_or_else(|| data_conversion_error(v, t))?;
                iv::from_number(t, &bd, column)?
            } else {
                let l = double_to_long(d, column)?;
                iv::from(q, l < 0, l.unsigned_abs() as i64, 0)?
            }
        }
        Value::Numeric { unscaled, scale } => iv::from_number(t, &BigDecimal::from_unscaled_bytes(unscaled, *scale), column)?,
        Value::Decfloat { unscaled, scale, special: 0 } => {
            iv::from_number(t, &BigDecimal::from_unscaled_bytes(unscaled, *scale), column)?
        }
        Value::Varchar(s) | Value::VarcharIgnorecase(s) | Value::Char(s) => {
            let parsed = iv::parse_formatted(q, s)
                .and_then(|x| convert_to(&x, &TypeInfo::of(t), Conversion::Convert, column));
            parsed.map_err(|_| DbException::get(message::INVALID_DATETIME_CONSTANT_2, &["INTERVAL", s]))?
        }
        Value::Interval { qualifier, .. } if iv::is_year_month(vt::INTERVAL_YEAR + qualifier) == ym => {
            iv::from_absolute(q, iv::to_absolute(v))?
        }
        _ => return Err(data_conversion_error(v, t)),
    };
    if mode == Conversion::Convert {
        return Ok(r);
    }
    if ym {
        let lead = iv::fields(&r).map(|f| f.2).unwrap_or(0);
        if !iv::check_precision(lead, target.get_precision()) {
            return Err(value_too_long(&r, target, column));
        }
        return Ok(r);
    }
    iv::set_precision_and_scale(r, target, |x| value_too_long(x, target, column))
}

fn trimmed_string(v: &Value) -> R<String> {
    Ok(string_of(v)?.trim().to_string())
}

/// `convertToDate(provider)`.
fn convert_to_date(v: &Value) -> R<Value> {
    use crate::util::date_time::*;
    Ok(match v {
        Value::Date(_) => v.clone(),
        Value::Timestamp { date_value, .. } => Value::Date(*date_value),
        Value::TimestampTz { date_value, time_nanos, offset_seconds } => {
            let epoch = get_epoch_seconds(*date_value, *time_nanos, *offset_seconds);
            Value::Date(date_value_from_local_seconds(epoch + current_time_zone().offset_utc(epoch) as i64))
        }
        Value::Varchar(_) | Value::VarcharIgnorecase(_) | Value::Char(_) => parse_date(&trimmed_string(v)?)?,
        _ => return Err(data_conversion_error(v, vt::DATE)),
    })
}

/// `getLocalTimeNanos(provider)` of a TIME WITH TIME ZONE.
fn local_time_nanos(nanos: i64, offset: i32) -> i64 {
    use crate::util::date_time::*;
    let local_offset = current_timestamp().2;
    normalize_nanos_of_day(nanos + (local_offset - offset) as i64 * NANOS_PER_SECOND)
}

fn time_value(nanos: i64, type_name: &str) -> R<i64> {
    use crate::util::date_time::*;
    if !(0..NANOS_PER_DAY).contains(&nanos) {
        let mut b = String::new();
        append_time(&mut b, nanos);
        return Err(DbException::get(message::INVALID_DATETIME_CONSTANT_2, &[type_name, &b]));
    }
    Ok(nanos)
}

/// `convertToTime(targetType, provider, conversionMode)`.
fn convert_to_time(v: &Value, target: &TypeInfo, mode: Conversion) -> R<Value> {
    use crate::util::date_time::*;
    let n = match v {
        Value::Time(n) => *n,
        Value::TimeTz { nanos, offset_seconds } => local_time_nanos(*nanos, *offset_seconds),
        Value::Timestamp { time_nanos, .. } => *time_nanos,
        Value::TimestampTz { date_value, time_nanos, offset_seconds } => {
            let epoch = get_epoch_seconds(*date_value, *time_nanos, *offset_seconds);
            nanos_from_local_seconds(epoch + current_time_zone().offset_utc(epoch) as i64)
                + time_nanos % NANOS_PER_SECOND
        }
        Value::Varchar(_) | Value::VarcharIgnorecase(_) | Value::Char(_) => {
            match parse_time(&trimmed_string(v)?, false)? {
                Value::Time(n) => n,
                _ => 0,
            }
        }
        _ => return Err(data_conversion_error(v, vt::TIME)),
    };
    let mut n = time_value(n, "TIME")?;
    if mode != Conversion::Convert && target.get_scale() < 9 {
        n = convert_scale(n, target.get_scale(), NANOS_PER_DAY);
    }
    Ok(Value::Time(n))
}

/// `convertToTimeTimeZone(targetType, provider, conversionMode)`.
fn convert_to_time_tz(v: &Value, target: &TypeInfo, mode: Conversion) -> R<Value> {
    use crate::util::date_time::*;
    let (n, offset) = match v {
        Value::TimeTz { nanos, offset_seconds } => (*nanos, *offset_seconds),
        Value::Time(n) => (*n, current_timestamp().2),
        Value::Timestamp { date_value, time_nanos } => {
            (*time_nanos, current_time_zone().offset_local(*date_value, *time_nanos))
        }
        Value::TimestampTz { time_nanos, offset_seconds, .. } => (*time_nanos, *offset_seconds),
        Value::Varchar(_) | Value::VarcharIgnorecase(_) | Value::Char(_) => {
            match parse_time(&trimmed_string(v)?, true)? {
                Value::TimeTz { nanos, offset_seconds } => (nanos, offset_seconds),
                _ => (0, 0),
            }
        }
        _ => return Err(data_conversion_error(v, vt::TIME_TZ)),
    };
    let mut n = time_value(n, "TIME WITH TIME ZONE")?;
    if mode != Conversion::Convert && target.get_scale() < 9 {
        n = convert_scale(n, target.get_scale(), NANOS_PER_DAY);
    }
    Ok(Value::TimeTz { nanos: n, offset_seconds: offset })
}

fn rescale_timestamp(dv: i64, n: i64, target: &TypeInfo, mode: Conversion) -> (i64, i64) {
    use crate::util::date_time::*;
    let mut dv = dv;
    if mode != Conversion::Convert && target.get_scale() < 9 {
        let range = if dv == MAX_DATE_VALUE { NANOS_PER_DAY } else { i64::MAX };
        let mut n2 = convert_scale(n, target.get_scale(), range);
        if n2 != n {
            if n2 >= NANOS_PER_DAY {
                n2 -= NANOS_PER_DAY;
                dv = increment_date_value(dv);
            }
            return (dv, n2);
        }
    }
    (dv, n)
}

/// `convertToTimestamp(targetType, provider, conversionMode)`.
fn convert_to_timestamp(v: &Value, target: &TypeInfo, mode: Conversion) -> R<Value> {
    use crate::util::date_time::*;
    let (dv, n) = match v {
        Value::Timestamp { date_value, time_nanos } => (*date_value, *time_nanos),
        Value::Time(n) => (current_timestamp().0, *n),
        Value::TimeTz { nanos, offset_seconds } => (current_timestamp().0, local_time_nanos(*nanos, *offset_seconds)),
        Value::Date(d) => return Ok(Value::Timestamp { date_value: *d, time_nanos: 0 }),
        Value::TimestampTz { date_value, time_nanos, offset_seconds } => {
            let mut epoch = get_epoch_seconds(*date_value, *time_nanos, *offset_seconds);
            epoch += current_time_zone().offset_utc(epoch) as i64;
            (date_value_from_local_seconds(epoch), nanos_from_local_seconds(epoch) + time_nanos % NANOS_PER_SECOND)
        }
        Value::Varchar(_) | Value::VarcharIgnorecase(_) | Value::Char(_) => {
            match parse_timestamp_value(&trimmed_string(v)?, false)? {
                Value::Timestamp { date_value, time_nanos } => (date_value, time_nanos),
                _ => (EPOCH_DATE_VALUE, 0),
            }
        }
        _ => return Err(data_conversion_error(v, vt::TIMESTAMP)),
    };
    let (dv, n) = rescale_timestamp(dv, n, target, mode);
    Ok(Value::Timestamp { date_value: dv, time_nanos: n })
}

/// `convertToTimestampTimeZone(targetType, provider, conversionMode)`.
fn convert_to_timestamp_tz(v: &Value, target: &TypeInfo, mode: Conversion) -> R<Value> {
    use crate::util::date_time::*;
    let (dv, n, off) = match v {
        Value::TimestampTz { date_value, time_nanos, offset_seconds } => (*date_value, *time_nanos, *offset_seconds),
        Value::Time(n) => {
            let dv = current_timestamp().0;
            (dv, *n, current_time_zone().offset_local(dv, *n))
        }
        Value::TimeTz { nanos, offset_seconds } => (current_timestamp().0, *nanos, *offset_seconds),
        Value::Date(d) => {
            return Ok(Value::TimestampTz {
                date_value: *d,
                time_nanos: 0,
                offset_seconds: current_time_zone().offset_local(*d, 0),
            });
        }
        Value::Timestamp { date_value, time_nanos } => {
            (*date_value, *time_nanos, current_time_zone().offset_local(*date_value, *time_nanos))
        }
        Value::Varchar(_) | Value::VarcharIgnorecase(_) | Value::Char(_) => {
            match parse_timestamp_value(&trimmed_string(v)?, true)? {
                Value::TimestampTz { date_value, time_nanos, offset_seconds } => {
                    (date_value, time_nanos, offset_seconds)
                }
                _ => (EPOCH_DATE_VALUE, 0, 0),
            }
        }
        _ => return Err(data_conversion_error(v, vt::TIMESTAMP_TZ)),
    };
    let (dv, n) = rescale_timestamp(dv, n, target, mode);
    Ok(Value::TimestampTz { date_value: dv, time_nanos: n, offset_seconds: off })
}

/// `ValueUuid.get(String)`.
pub fn uuid_from_string(s: &str) -> R<Value> {
    let (mut low, mut high, mut j) = (0i64, 0i64, 0);
    for c in s.chars() {
        let d = match c {
            '0'..='9' => c as i64 - '0' as i64,
            'a'..='f' => c as i64 - 'a' as i64 + 10,
            'A'..='F' => c as i64 - 'A' as i64 + 10,
            '-' => continue,
            c if c <= ' ' => continue,
            _ => return Err(DbException::get(message::DATA_CONVERSION_ERROR_1, &[s])),
        };
        low = (low << 4) | d;
        j += 1;
        if j == 16 {
            high = low;
            low = 0;
        }
    }
    if j != 32 {
        return Err(DbException::get(message::DATA_CONVERSION_ERROR_1, &[s]));
    }
    Ok(Value::Uuid { high, low })
}

fn parse_uuid(s: &str) -> Option<Value> {
    uuid_from_string(s).ok()
}

/// `getString()` of non-LOB values (and in-row LOBs).
pub fn string_of(v: &Value) -> R<String> {
    match v {
        Value::Double(x) => Ok(crate::util::big_decimal::java_double_to_string(*x)),
        Value::Real(x) => Ok(crate::util::big_decimal::java_float_to_string(*x)),
        Value::Decfloat { .. } => Ok(decfloat_string(v)),
        Value::Numeric { unscaled, scale } => Ok(BigDecimal::from_unscaled_bytes(unscaled, *scale).to_plain_string()),
        // ValueArray.getString
        Value::Array(list) => {
            let mut b = String::from("[");
            for (i, x) in list.iter().enumerate() {
                if i > 0 {
                    b.push_str(", ");
                }
                b.push_str(&if x.is_null() { "null".to_string() } else { string_of(x)? });
            }
            b.push(']');
            Ok(b)
        }
        // ValueRow.getString
        Value::Row(list) => {
            let mut b = String::from("ROW (");
            for (i, x) in list.iter().enumerate() {
                if i > 0 {
                    b.push_str(", ");
                }
                b.push_str(&if x.is_null() { "null".to_string() } else { string_of(x)? });
            }
            b.push(')');
            Ok(b)
        }
        // ValueJavaObject.getString
        Value::JavaObject(_) => Err(data_conversion_error(v, crate::value::type_info::vt::VARCHAR)),
        _ => v.get_string().ok_or_else(|| DbException::unsupported("this value as text")),
    }
}

/// `ValueDecfloat.getString()`.
fn decfloat_string(v: &Value) -> String {
    match v {
        Value::Decfloat { special: -3, .. } => "-Infinity".into(),
        Value::Decfloat { special: -2, .. } => "Infinity".into(),
        Value::Decfloat { special: -1, .. } => "NaN".into(),
        Value::Decfloat { unscaled, scale, .. } => {
            let bd = BigDecimal::from_unscaled_bytes(unscaled, *scale);
            bd.to_java_string()
        }
        _ => String::new(),
    }
}

/// `ValueDecfloat.get(BigDecimal)`: zero normalized, trailing zeros stripped.
pub fn decfloat_of(bd: &BigDecimal) -> Value {
    let b = bd.strip_trailing_zeros();
    Value::Decfloat { unscaled: b.unscaled_bytes(), scale: b.scale, special: 0 }
}

fn decfloat_special(special: i32) -> Value {
    Value::Decfloat { unscaled: vec![0], scale: 0, special }
}

/// `ValueDecfloat.valueOf(String)`.
fn decfloat_parse(s: &str) -> Option<Value> {
    match s {
        "Infinity" | "+Infinity" => Some(decfloat_special(-2)),
        "-Infinity" => Some(decfloat_special(-3)),
        "NaN" | "-NaN" | "+NaN" => Some(decfloat_special(-1)),
        _ => BigDecimal::parse(s).map(|b| decfloat_of(&b)),
    }
}

/// `convertToDecfloat(targetType, conversionMode)` (precision checks not ported).
fn convert_to_decfloat(v: &Value) -> R<Value> {
    Ok(match v {
        Value::Decfloat { .. } => v.clone(),
        Value::Boolean(_) | Value::Tinyint(_) | Value::Smallint(_) | Value::Integer(_) | Value::Bigint(_) => {
            decfloat_of(&BigDecimal::from_i64(get_long(v)?))
        }
        Value::Numeric { unscaled, scale } => decfloat_of(&BigDecimal::from_unscaled_bytes(unscaled, *scale)),
        Value::Double(_) | Value::Real(_) => {
            let d = match v {
                Value::Double(d) => *d,
                Value::Real(f) => *f as f64,
                _ => 0.0,
            };
            if d.is_nan() {
                decfloat_special(-1)
            } else if d == f64::INFINITY {
                decfloat_special(-2)
            } else if d == f64::NEG_INFINITY {
                decfloat_special(-3)
            } else {
                let text = match v {
                    Value::Real(f) => crate::util::big_decimal::java_float_to_string(*f),
                    _ => crate::util::big_decimal::java_double_to_string(d),
                };
                decfloat_of(&BigDecimal::parse(&text).unwrap_or(BigDecimal::from_i64(0)))
            }
        }
        Value::Varchar(s) | Value::Char(s) | Value::VarcharIgnorecase(s) => {
            decfloat_parse(s.trim()).ok_or_else(|| data_conversion_error_value(v))?
        }
        _ => return Err(data_conversion_error(v, vt::DECFLOAT)),
    })
}

/// `getBoolean()` with three-valued logic: `None` for NULL.
pub fn get_boolean(v: &Value) -> R<Option<bool>> {
    Ok(match v {
        Value::Null => None,
        Value::Boolean(b) => Some(*b),
        _ => match convert_to(v, &TypeInfo::BOOLEAN, Conversion::Convert, None)? {
            Value::Boolean(b) => Some(b),
            _ => None,
        },
    })
}

const GROUP_NULL: i32 = 0;
const GROUP_CHARACTER_STRING: i32 = 1;
const GROUP_BINARY_STRING: i32 = 2;
const GROUP_BOOLEAN: i32 = 3;
const GROUP_NUMERIC: i32 = 4;
const GROUP_DATETIME: i32 = 5;
const GROUP_INTERVAL_YM: i32 = 6;
const GROUP_INTERVAL_DT: i32 = 7;
const GROUP_OTHER: i32 = 8;
const GROUP_COLLECTION: i32 = 9;

/// `Value.GROUPS`.
pub fn group(t: i32) -> i32 {
    match t {
        vt::NULL => GROUP_NULL,
        vt::CHAR | vt::VARCHAR | vt::CLOB | vt::VARCHAR_IGNORECASE => GROUP_CHARACTER_STRING,
        vt::BINARY | vt::VARBINARY | vt::BLOB => GROUP_BINARY_STRING,
        vt::BOOLEAN => GROUP_BOOLEAN,
        vt::TINYINT..=vt::DECFLOAT => GROUP_NUMERIC,
        vt::DATE..=vt::TIMESTAMP_TZ => GROUP_DATETIME,
        22 | 23 | 28 => GROUP_INTERVAL_YM,
        24..=34 => GROUP_INTERVAL_DT,
        vt::JAVA_OBJECT..=vt::UUID => GROUP_OTHER,
        _ => GROUP_COLLECTION,
    }
}

/// `TypeInfo.haveSameOrdering` (by value type; ARRAY and ROW element types are not compared).
pub fn have_same_ordering(t1: i32, t2: i32) -> bool {
    let (vt1, vt2) = if t1 > t2 { (t2, t1) } else { (t1, t2) };
    if vt1 <= vt::NULL || vt1 == vt2 {
        return true;
    }
    let (g1, g2) = (group(vt1), group(vt2));
    if g1 == g2 {
        return match g1 {
            GROUP_CHARACTER_STRING => (vt1 == vt::VARCHAR_IGNORECASE) == (vt2 == vt::VARCHAR_IGNORECASE),
            GROUP_DATETIME => match vt1 {
                vt::DATE => vt2 == vt::TIMESTAMP || vt2 == vt::TIMESTAMP_TZ,
                vt::TIME | vt::TIME_TZ => vt2 == vt::TIME || vt2 == vt::TIME_TZ,
                _ => true,
            },
            GROUP_OTHER | GROUP_COLLECTION => false,
            _ => true,
        };
    }
    if g1 == GROUP_BINARY_STRING {
        return matches!(vt2, vt::JAVA_OBJECT | vt::GEOMETRY | vt::JSON | vt::UUID);
    }
    false
}

fn combination_error(t1: i32, t2: i32) -> DbException {
    let n = crate::value::type_info::type_name;
    DbException::get(message::DATA_CONVERSION_ERROR_1, &[&format!("{}, {}", n(t1), n(t2))])
}

/// `Value.getHigherOrder(t1, t2)`.
pub fn get_higher_order(t1: i32, t2: i32) -> R<i32> {
    if t1 == t2 {
        if t1 == vt::UNKNOWN {
            return Err(DbException::get(message::UNKNOWN_DATA_TYPE_1, &["?, ?"]));
        }
        return Ok(t1);
    }
    let (t1, t2) = if t1 < t2 { (t2, t1) } else { (t1, t2) };
    if t1 == vt::UNKNOWN {
        if t2 == vt::NULL {
            return Err(DbException::get(message::UNKNOWN_DATA_TYPE_1, &["?, NULL"]));
        }
        return Ok(t2);
    } else if t2 == vt::UNKNOWN {
        if t1 == vt::NULL {
            return Err(DbException::get(message::UNKNOWN_DATA_TYPE_1, &["NULL, ?"]));
        }
        return Ok(t1);
    }
    if t2 == vt::NULL {
        return Ok(t1);
    }
    get_higher_order_known(t1, t2)
}

/// `getHigherOrderKnown(t1, t2)` with `t1 > t2`.
fn get_higher_order_known(t1: i32, t2: i32) -> R<i32> {
    use vt::*;
    let (g1, g2) = (group(t1), group(t2));
    match g1 {
        GROUP_BOOLEAN => {
            if g2 == GROUP_BINARY_STRING {
                return Err(combination_error(BOOLEAN, t2));
            }
        }
        GROUP_NUMERIC => {
            if g2 == GROUP_NUMERIC {
                match (t1, t2) {
                    (REAL, INTEGER) => return Ok(DOUBLE),
                    (REAL, BIGINT) | (REAL, NUMERIC) | (DOUBLE, BIGINT) | (DOUBLE, NUMERIC) => return Ok(DECFLOAT),
                    _ => {}
                }
            } else if g2 == GROUP_BINARY_STRING {
                return Err(combination_error(t1, t2));
            }
            return Ok(t1);
        }
        GROUP_DATETIME => {
            if g2 == GROUP_CHARACTER_STRING {
                return Ok(t1);
            }
            if g2 != GROUP_DATETIME {
                return Err(combination_error(t1, t2));
            }
            return Ok(match (t1, t2) {
                (TIME, DATE) => TIMESTAMP,
                (TIME_TZ, DATE) => TIMESTAMP_TZ,
                (TIMESTAMP, TIME_TZ) => TIMESTAMP_TZ,
                _ => t1,
            });
        }
        GROUP_INTERVAL_YM => {
            return match g2 {
                GROUP_INTERVAL_YM if t1 == 23 && t2 == 22 => Ok(28),
                GROUP_INTERVAL_YM | GROUP_CHARACTER_STRING | GROUP_NUMERIC => Ok(t1),
                _ => Err(combination_error(t1, t2)),
            };
        }
        GROUP_INTERVAL_DT => {
            match g2 {
                GROUP_INTERVAL_DT => {}
                GROUP_CHARACTER_STRING | GROUP_NUMERIC => return Ok(t1),
                _ => return Err(combination_error(t1, t2)),
            }
            // DAY 24, HOUR 25, MINUTE 26, SECOND 27, DAY_TO_HOUR 29, DAY_TO_MINUTE 30, DAY_TO_SECOND 31,
            // HOUR_TO_MINUTE 32, HOUR_TO_SECOND 33, MINUTE_TO_SECOND 34
            return Ok(match t1 {
                25 => 29,
                26 => {
                    if t2 == 24 {
                        30
                    } else {
                        32
                    }
                }
                27 => match t2 {
                    24 => 31,
                    25 => 33,
                    _ => 34,
                },
                29 => match t2 {
                    26 => 30,
                    27 => 31,
                    _ => t1,
                },
                30 if t2 == 27 => 31,
                32 => match t2 {
                    24 | 29 | 30 => 30,
                    27 => 33,
                    31 => 31,
                    _ => t1,
                },
                33 => match t2 {
                    24 | 29 | 30 | 31 => 31,
                    _ => t1,
                },
                34 => match t2 {
                    24 | 29 | 30 | 31 => 31,
                    25 | 32 | 33 => 33,
                    _ => t1,
                },
                _ => t1,
            });
        }
        GROUP_OTHER => {
            match t1 {
                JAVA_OBJECT if g2 != GROUP_BINARY_STRING => return Err(combination_error(t1, t2)),
                ENUM if g2 != GROUP_CHARACTER_STRING && (g2 != GROUP_NUMERIC || t2 > INTEGER) => {
                    return Err(combination_error(t1, t2));
                }
                GEOMETRY if g2 != GROUP_CHARACTER_STRING && g2 != GROUP_BINARY_STRING => {
                    return Err(combination_error(t1, t2));
                }
                JSON if matches!(g2, GROUP_DATETIME | GROUP_INTERVAL_YM | GROUP_INTERVAL_DT | GROUP_OTHER) => {
                    return Err(combination_error(t1, t2));
                }
                UUID => match g2 {
                    GROUP_CHARACTER_STRING | GROUP_BINARY_STRING => {}
                    GROUP_OTHER if t2 == JAVA_OBJECT => {}
                    _ => return Err(combination_error(t1, t2)),
                },
                _ => {}
            }
            return Ok(t1);
        }
        _ => {}
    }
    Ok(t1)
}

/// The value type comparisons and operations convert both sides to (`Value.getHigherOrder`); combinations
/// H2 refuses fall back to the first type (callers that must refuse them use [`get_higher_order`]).
pub fn higher_order(a: i32, b: i32) -> i32 {
    get_higher_order(a, b).unwrap_or(if a == vt::NULL || a == vt::UNKNOWN { b } else { a })
}

/// `Value.compareTo(v, provider, compareMode)`: both converted to the higher type, then compared (NULL is the
/// smallest value).
pub fn compare(a: &Value, b: &Value) -> R<Ordering> {
    match (a.is_null(), b.is_null()) {
        (true, true) => return Ok(Ordering::Equal),
        (true, false) => return Ok(Ordering::Less),
        (false, true) => return Ok(Ordering::Greater),
        _ => {}
    }
    let (ta, tb) = (value_type(a), value_type(b));
    if ta == tb && ta != vt::ENUM {
        return compare_same(a, b);
    }
    let mut t = get_higher_order(ta, tb)?;
    // Value.compareToNotNullable: ENUM operands are converted to the enumerators of the ENUM one
    if t == vt::ENUM || (ta == vt::ENUM && tb == vt::ENUM) {
        let e = match (a, b) {
            (Value::Enum { enumerators: Some(e), .. }, _) | (_, Value::Enum { enumerators: Some(e), .. }) => e.clone(),
            _ => return compare_same(a, b),
        };
        let ti = TypeInfo::get(vt::ENUM, -1, 0, Some(ExtTypeInfo::Enum(e)));
        let a2 = convert_to(a, &ti, Conversion::Convert, None)?;
        let b2 = convert_to(b, &ti, Conversion::Convert, None)?;
        return compare_same(&a2, &b2);
    }
    // Value.compareNumeric: a numeric comparison with a non-numeric operand compares both as DECFLOAT
    if is_numeric_type(t) && !(is_numeric_type(ta) && is_numeric_type(tb)) {
        t = vt::DECFLOAT;
    }
    // Value.compareToNotNullable: a CHAR operand makes it a CHAR comparison, a BINARY one a BINARY one
    if t <= vt::BLOB {
        if t <= vt::CLOB {
            if ta == vt::CHAR || tb == vt::CHAR {
                t = vt::CHAR;
            }
        } else if t >= vt::BINARY && (ta == vt::BINARY || tb == vt::BINARY) {
            t = vt::BINARY;
        }
    }
    let ti = TypeInfo::of(t);
    let a2 = convert_to(a, &ti, Conversion::Convert, None)?;
    let b2 = convert_to(b, &ti, Conversion::Convert, None)?;
    compare_same(&a2, &b2)
}

fn compare_same(a: &Value, b: &Value) -> R<Ordering> {
    match (a, b) {
        // ValueRow.compareTypeSafe
        (Value::Row(x), Value::Row(y)) => {
            if x.len() != y.len() {
                return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
            }
            for (v1, v2) in x.iter().zip(y) {
                let c = compare(v1, v2)?;
                if c != Ordering::Equal {
                    return Ok(c);
                }
            }
            Ok(Ordering::Equal)
        }
        // ValueArray.compareTypeSafe
        (Value::Array(x), Value::Array(y)) => {
            for (v1, v2) in x.iter().zip(y) {
                let c = compare(v1, v2)?;
                if c != Ordering::Equal {
                    return Ok(c);
                }
            }
            Ok(x.len().cmp(&y.len()))
        }
        (Value::Clob { data: LobData::Small(x), .. }, Value::Clob { data: LobData::Small(y), .. }) => {
            Ok(crate::util::jstring::compare(&String::from_utf8_lossy(x), &String::from_utf8_lossy(y)))
        }
        // ValueBlob.compareTypeSafe: the bytes as unsigned values, the shorter one smaller when it is a prefix
        (Value::Blob { data: LobData::Small(x), .. }, Value::Blob { data: LobData::Small(y), .. }) => Ok(x.cmp(y)),
        _ => a.compare_to(b).map_err(|e| DbException::internal(&e.to_string())),
    }
}

/// `Value.compareWithNull`: `None` if either side is NULL.
pub fn compare_with_null(a: &Value, b: &Value) -> R<Option<Ordering>> {
    if matches!(a, Value::Array(_) | Value::Row(_)) {
        return compare_collection_with_null(a, b, false);
    }
    if a.is_null() || b.is_null() {
        return Ok(None);
    }
    Ok(Some(compare(a, b)?))
}

/// `Value.containsNull()`: NULL, or an array or row with a NULL in it.
pub fn contains_null(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(l) | Value::Row(l) => l.iter().any(contains_null),
        _ => false,
    }
}

/// `CoalesceFunction.getWithNull(v, v2)`: of two non-NULL values, the one whose first NULL (depth-first through rows
/// and arrays) comes earlier; `v` when neither has one first.
pub fn get_with_null(v: Value, v2: Value) -> Value {
    /// `Value.getValueWithFirstNull`: `Some(true)` for the left side, `Some(false)` for the right, `None` for neither.
    fn first_null(a: &Value, b: &Value) -> Option<bool> {
        match (a, b) {
            (Value::Null, Value::Null) => None,
            (Value::Null, _) => Some(true),
            (_, Value::Null) => Some(false),
            (Value::Array(l) | Value::Row(l), Value::Array(r) | Value::Row(r)) => {
                l.iter().zip(r).find_map(|(x, y)| first_null(x, y))
            }
            _ => Some(true),
        }
    }
    if first_null(&v, &v2) == Some(false) { v2 } else { v }
}

/// `Value.compareWithNull(v, forEquality, ...)`: `None` stands for `Integer.MIN_VALUE` (unknown).
pub fn compare_with_null_for(a: &Value, b: &Value, for_equality: bool) -> R<Option<Ordering>> {
    if matches!(a, Value::Array(_) | Value::Row(_)) {
        return compare_collection_with_null(a, b, for_equality);
    }
    compare_with_null(a, b)
}

/// `ValueCollectionBase.compareWithNull` of an array.
fn compare_collection_with_null(a: &Value, b: &Value, for_equality: bool) -> R<Option<Ordering>> {
    if b.is_null() {
        return Ok(None);
    }
    let (Value::Array(l) | Value::Row(l), Value::Array(r) | Value::Row(r)) = (a, b) else {
        return Err(data_conversion_error(b, value_type(a)));
    };
    if l.len() != r.len() {
        if matches!(a, Value::Row(_)) || matches!(b, Value::Row(_)) {
            return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
        }
        if for_equality {
            return Ok(Some(Ordering::Greater));
        }
    }
    if for_equality {
        let mut has_null = false;
        for (v1, v2) in l.iter().zip(r) {
            match compare_with_null_for(v1, v2, true)? {
                Some(Ordering::Equal) => {}
                Some(c) => return Ok(Some(c)),
                None => has_null = true,
            }
        }
        return Ok(if has_null { None } else { Some(Ordering::Equal) });
    }
    for (v1, v2) in l.iter().zip(r) {
        match compare_with_null_for(v1, v2, false)? {
            Some(Ordering::Equal) => {}
            c => return Ok(c),
        }
    }
    Ok(Some(l.len().cmp(&r.len())))
}

/// `TypeInfo.checkComparable(t1, t2)`.
pub fn check_comparable(t1: &TypeInfo, t2: &TypeInfo) -> Result<(), DbException> {
    if are_comparable(t1, t2) {
        Ok(())
    } else {
        Err(DbException::get(message::TYPES_ARE_NOT_COMPARABLE_2, &[&t1.sql(), &t2.sql()]))
    }
}

/// `TypeInfo.unwrapRow()`: a row of one field is that field's type.
fn unwrap_row(t: &TypeInfo) -> &TypeInfo {
    match (&t.ext, t.value_type) {
        (Some(ExtTypeInfo::Row(fields)), vt::ROW) if fields.len() == 1 => unwrap_row(&fields[0].1),
        _ => t,
    }
}

/// `TypeInfo.areComparable(t1, t2)`.
fn are_comparable(t1: &TypeInfo, t2: &TypeInfo) -> bool {
    let (mut t1, mut t2) = (unwrap_row(t1), unwrap_row(t2));
    if t1.value_type > t2.value_type {
        std::mem::swap(&mut t1, &mut t2);
    }
    let (vt1, vt2) = (t1.value_type, t2.value_type);
    if vt1 <= vt::NULL {
        return true;
    }
    if vt1 == vt2 {
        return match (vt1, &t1.ext, &t2.ext) {
            (vt::ARRAY, Some(ExtTypeInfo::Array(a)), Some(ExtTypeInfo::Array(b))) => are_comparable(a, b),
            (vt::ROW, Some(ExtTypeInfo::Row(f1)), Some(ExtTypeInfo::Row(f2))) => {
                f1.len() == f2.len() && f1.iter().zip(f2).all(|(a, b)| are_comparable(&a.1, &b.1))
            }
            _ => true,
        };
    }
    let (g1, g2) = (group(vt1), group(vt2));
    if g1 == g2 {
        return match g1 {
            GROUP_DATETIME => vt1 != vt::DATE || (vt2 != vt::TIME && vt2 != vt::TIME_TZ),
            GROUP_OTHER | GROUP_COLLECTION => false,
            _ => true,
        };
    }
    match g1 {
        GROUP_CHARACTER_STRING => match g2 {
            GROUP_NUMERIC | GROUP_DATETIME | GROUP_INTERVAL_YM | GROUP_INTERVAL_DT => true,
            GROUP_OTHER => matches!(vt2, vt::ENUM | vt::GEOMETRY | vt::JSON | vt::UUID),
            _ => false,
        },
        GROUP_BINARY_STRING => matches!(vt2, vt::JAVA_OBJECT | vt::GEOMETRY | vt::JSON | vt::UUID),
        _ => false,
    }
}

/// `DataType.isNumericType(type)`.
pub fn is_numeric_type(t: i32) -> bool {
    (vt::TINYINT..=vt::DECFLOAT).contains(&t)
}

/// `ValueJson.fromJson(String)`: the normalized bytes of a JSON text.
pub fn json_from_text(s: &str) -> R<Value> {
    match crate::util::json::parse_str(s) {
        Some(j) => Ok(Value::Json(crate::util::json::to_bytes(&j))),
        None => {
            let shown = if s.encode_utf16().count() > 80 {
                let u: Vec<u16> = s.encode_utf16().take(80).collect();
                format!("{}...", String::from_utf16_lossy(&u))
            } else {
                s.to_string()
            };
            Err(DbException::get(message::DATA_CONVERSION_ERROR_1, &[&shown]))
        }
    }
}

/// `ValueJson.fromJson(byte[])`.
pub fn json_from_bytes(b: &[u8]) -> R<Value> {
    match crate::util::json::parse_bytes(b) {
        Some(j) => Ok(Value::Json(crate::util::json::to_bytes(&j))),
        None => {
            let hex = crate::mvstore::data_utils::convert_bytes_to_hex(&b[..b.len().min(40)]);
            let shown = if b.len() > 40 { format!("X'{hex}...'") } else { format!("X'{hex}'") };
            Err(DbException::get(message::DATA_CONVERSION_ERROR_1, &[&shown]))
        }
    }
}

/// `ValueJson.get(String)`: a JSON string.
pub fn json_string(s: &str) -> Value {
    let mut out = Vec::with_capacity(s.len() + 2);
    crate::util::json::encode_string(&mut out, s);
    Value::Json(out)
}

/// `Value.convertToJson`.
pub fn convert_to_json(v: &Value) -> R<Value> {
    Ok(match v {
        Value::Json(_) => v.clone(),
        Value::Boolean(b) => Value::Json(if *b { b"true".to_vec() } else { b"false".to_vec() }),
        Value::Tinyint(_) | Value::Smallint(_) | Value::Integer(_) | Value::Bigint(_) => {
            Value::Json(get_long(v)?.to_string().into_bytes())
        }
        Value::Real(_) | Value::Double(_) | Value::Numeric { .. } | Value::Decfloat { .. } => {
            // getBigDecimal(): BigDecimal.valueOf(double), new BigDecimal(Float.toString(float))
            let n = match v {
                Value::Numeric { unscaled, scale } | Value::Decfloat { unscaled, scale, special: 0 } => {
                    BigDecimal::from_unscaled_bytes(unscaled, *scale)
                }
                Value::Double(d) if d.is_finite() => {
                    BigDecimal::parse(&crate::util::big_decimal::java_double_to_string(*d)).unwrap_or(BigDecimal::from_i64(0))
                }
                Value::Real(f) if f.is_finite() => {
                    BigDecimal::parse(&crate::util::big_decimal::java_float_to_string(*f)).unwrap_or(BigDecimal::from_i64(0))
                }
                _ => return Err(data_conversion_error(v, vt::JSON)),
            };
            if n.is_zero() && n.scale == 0 {
                Value::Json(b"0".to_vec())
            } else {
                Value::Json(crate::util::json::number_text(&n).into_bytes())
            }
        }
        Value::Binary(b) | Value::Varbinary(b) | Value::Blob { data: LobData::Small(b), .. } => json_from_bytes(b)?,
        // GeoJsonUtils.ewkbToGeoJson with the geometry's dimension system
        Value::Geometry(b) => {
            let d = crate::util::geometry::type_and_srid(b).map_or(0, |(t, _)| t / 1_000);
            match crate::util::geometry::ewkb_to_geo_json(b, d) {
                Some(Ok(j)) => Value::Json(j),
                Some(Err(_)) => return Err(data_conversion_error(v, vt::JSON)),
                None => {
                    return Err(DbException::get(
                        message::DATA_CONVERSION_ERROR_1,
                        &["M (XYM) dimension system is not supported in GeoJson"],
                    ));
                }
            }
        }
        Value::Varchar(_)
        | Value::Char(_)
        | Value::VarcharIgnorecase(_)
        | Value::Clob { .. }
        | Value::Date(_)
        | Value::Time(_)
        | Value::TimeTz { .. }
        | Value::Enum { .. }
        | Value::Uuid { .. } => json_string(&string_of(v)?),
        Value::Timestamp { .. } | Value::TimestampTz { .. } => json_string(&string_of(v)?.replacen(' ', "T", 1)),
        Value::Array(items) => {
            let mut out = vec![b'['];
            for x in items {
                let x = if x.is_null() { Value::Json(b"null".to_vec()) } else { convert_to_json(x)? };
                if out.len() > 1 {
                    out.push(b',');
                }
                if let Value::Json(b) = x {
                    out.extend_from_slice(&b);
                }
            }
            out.push(b']');
            Value::Json(out)
        }
        _ => return Err(data_conversion_error(v, vt::JSON)),
    })
}
