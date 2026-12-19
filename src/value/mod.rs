//! `org.h2.value`: the SQL values H2 stores, as `ValueDataType` encodes them.
//!
//! Each variant keeps exactly what the stored form carries, so a decoded value re-encodes to the same bytes.

pub mod collation_data;
pub mod compare_mode;
pub mod interval;
pub mod ops;
pub mod transfer;
pub mod type_info;

use std::cmp::Ordering;

use crate::mv_error;
use crate::mvstore::error::{ERROR_INTERNAL, Result};

/// Where a LOB's bytes live: inline (`LobDataInMemory`) or in the LOB maps (`LobDataDatabase`).
#[derive(Clone, Debug, PartialEq)]
pub enum LobData {
    Small(Vec<u8>),
    Database { table_id: i32, lob_id: i64 },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Boolean(bool),
    Tinyint(i8),
    Smallint(i16),
    Integer(i32),
    Bigint(i64),
    /// `ValueNumeric`: `BigDecimal(unscaled, scale)`; `unscaled` is a big-endian two's complement integer.
    Numeric {
        unscaled: Vec<u8>,
        scale: i32,
    },
    /// `ValueDecfloat`; `special` is -3 (negative infinity), -2 (positive infinity), -1 (NaN), 0 for finite.
    Decfloat {
        unscaled: Vec<u8>,
        scale: i32,
        special: i32,
    },
    Double(f64),
    Real(f32),
    /// `ValueTime`: nanoseconds since midnight.
    Time(i64),
    TimeTz {
        nanos: i64,
        offset_seconds: i32,
    },
    /// `ValueDate`: H2's encoded date value (`year << 9 | month << 5 | day`).
    Date(i64),
    Timestamp {
        date_value: i64,
        time_nanos: i64,
    },
    TimestampTz {
        date_value: i64,
        time_nanos: i64,
        offset_seconds: i32,
    },
    Varbinary(Vec<u8>),
    Binary(Vec<u8>),
    JavaObject(Vec<u8>),
    Uuid {
        high: i64,
        low: i64,
    },
    Varchar(String),
    VarcharIgnorecase(String),
    Char(String),
    /// `ValueEnum`: the ordinal (1-based) and, when the type is known, its enumerators (the label is
    /// `enumerators[ordinal - 1]`). A value read from storage has none until its column's type is applied
    /// (ordinals 0..15 are even stored as small integers and read back as `Integer`, as in H2).
    Enum {
        ordinal: i32,
        enumerators: Option<std::sync::Arc<Vec<String>>>,
    },
    /// `ValueInterval`: `qualifier` is the `IntervalQualifier` ordinal (YEAR = 0 ... MINUTE_TO_SECOND = 12).
    Interval {
        qualifier: i32,
        negative: bool,
        leading: i64,
        remaining: i64,
    },
    Blob {
        data: LobData,
        octet_length: i64,
    },
    Clob {
        data: LobData,
        octet_length: i64,
        char_length: i64,
    },
    Array(Vec<Value>),
    Row(Vec<Value>),
    Geometry(Vec<u8>),
    Json(Vec<u8>),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// The SQL type name, for diagnostics.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "NULL",
            Value::Boolean(_) => "BOOLEAN",
            Value::Tinyint(_) => "TINYINT",
            Value::Smallint(_) => "SMALLINT",
            Value::Integer(_) => "INTEGER",
            Value::Bigint(_) => "BIGINT",
            Value::Numeric { .. } => "NUMERIC",
            Value::Decfloat { .. } => "DECFLOAT",
            Value::Double(_) => "DOUBLE PRECISION",
            Value::Real(_) => "REAL",
            Value::Time(_) => "TIME",
            Value::TimeTz { .. } => "TIME WITH TIME ZONE",
            Value::Date(_) => "DATE",
            Value::Timestamp { .. } => "TIMESTAMP",
            Value::TimestampTz { .. } => "TIMESTAMP WITH TIME ZONE",
            Value::Varbinary(_) => "BINARY VARYING",
            Value::Binary(_) => "BINARY",
            Value::JavaObject(_) => "JAVA_OBJECT",
            Value::Uuid { .. } => "UUID",
            Value::Varchar(_) => "CHARACTER VARYING",
            Value::VarcharIgnorecase(_) => "VARCHAR_IGNORECASE",
            Value::Char(_) => "CHARACTER",
            Value::Enum { .. } => "ENUM",
            Value::Interval { .. } => "INTERVAL",
            Value::Blob { .. } => "BINARY LARGE OBJECT",
            Value::Clob { .. } => "CHARACTER LARGE OBJECT",
            Value::Array(_) => "ARRAY",
            Value::Row(_) => "ROW",
            Value::Geometry(_) => "GEOMETRY",
            Value::Json(_) => "JSON",
        }
    }

    /// The text of a character value.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Varchar(s) | Value::VarcharIgnorecase(s) | Value::Char(s) => Some(s),
            _ => None,
        }
    }

    /// The number of an integral value.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Tinyint(v) => Some(*v as i64),
            Value::Smallint(v) => Some(*v as i64),
            Value::Integer(v) | Value::Enum { ordinal: v, .. } => Some(*v as i64),
            Value::Bigint(v) => Some(*v),
            _ => None,
        }
    }

    /// `Value.compareTo(v, provider, compareMode)` for values of the same type under the default compare mode
    /// (binary string comparison). Other combinations are not ported yet and report an error.
    pub fn compare_to(&self, other: &Value) -> Result<Ordering> {
        use Value::*;
        Ok(match (self, other) {
            (Boolean(a), Boolean(b)) => a.cmp(b),
            (Tinyint(a), Tinyint(b)) => a.cmp(b),
            (Smallint(a), Smallint(b)) => a.cmp(b),
            (Integer(a), Integer(b)) | (Enum { ordinal: a, .. }, Enum { ordinal: b, .. }) => a.cmp(b),
            // an index key read from disk has no column type: a small ENUM ordinal is stored as an INTEGER
            // (`ValueDataType.read` without `columnType`), the search key is the ENUM; `Value.compareTo` converts the
            // INTEGER to the ENUM of the other side, i.e. compares the ordinals
            (Integer(a), Enum { ordinal: b, .. }) | (Enum { ordinal: a, .. }, Integer(b)) => a.cmp(b),
            (Bigint(a), Bigint(b)) => a.cmp(b),
            (Double(a), Double(b)) => java_double_compare(*a, *b),
            (Numeric { unscaled: u1, scale: s1 }, Numeric { unscaled: u2, scale: s2 }) => {
                use crate::util::big_decimal::BigDecimal;
                BigDecimal::from_unscaled_bytes(u1, *s1).compare(&BigDecimal::from_unscaled_bytes(u2, *s2))
            }
            // ValueDecfloat.compareTypeSafe: -3 negative infinity, -2 positive infinity, -1 NaN (the largest)
            (Decfloat { unscaled: u1, scale: s1, special: p1 }, Decfloat { unscaled: u2, scale: s2, special: p2 }) => {
                use crate::util::big_decimal::BigDecimal;
                let rank = |p: i32| match p {
                    -3 => 0,
                    0 => 1,
                    -2 => 2,
                    _ => 3,
                };
                if *p1 == 0 && *p2 == 0 {
                    BigDecimal::from_unscaled_bytes(u1, *s1).compare(&BigDecimal::from_unscaled_bytes(u2, *s2))
                } else {
                    rank(*p1).cmp(&rank(*p2))
                }
            }
            (Real(a), Real(b)) => java_double_compare(*a as f64, *b as f64),
            (Date(a), Date(b)) => a.cmp(b),
            (Time(a), Time(b)) => a.cmp(b),
            // ValueTimeTimeZone.compareTypeSafe
            (TimeTz { nanos: n1, offset_seconds: o1 }, TimeTz { nanos: n2, offset_seconds: o2 }) => {
                (n1 - *o1 as i64 * 1_000_000_000).cmp(&(n2 - *o2 as i64 * 1_000_000_000))
            }
            // ValueTimestampTimeZone.compareTypeSafe
            (
                TimestampTz { date_value: d1, time_nanos: n1, offset_seconds: o1 },
                TimestampTz { date_value: d2, time_nanos: n2, offset_seconds: o2 },
            ) => utc_of(*d1, *n1, *o1).cmp(&utc_of(*d2, *n2, *o2)),
            (Timestamp { date_value: d1, time_nanos: n1 }, Timestamp { date_value: d2, time_nanos: n2 }) => {
                d1.cmp(d2).then(n1.cmp(n2))
            }
            (Varchar(a), Varchar(b)) => compare_mode::compare_string(a, b, false),
            // ValueChar.compareTypeSafe: trailing spaces are not significant
            (Char(a), Char(b)) => compare_mode::compare_string(a.trim_end_matches(' '), b.trim_end_matches(' '), false),
            (VarcharIgnorecase(a), VarcharIgnorecase(b)) => compare_mode::compare_string(a, b, true),
            // ValueUuid.compareTypeSafe: unsigned comparison of high, then low
            (Uuid { high: h1, low: l1 }, Uuid { high: h2, low: l2 }) => {
                (*h1 as u64).cmp(&(*h2 as u64)).then((*l1 as u64).cmp(&(*l2 as u64)))
            }
            // Bits.compareNotNullUnsigned
            (Varbinary(a), Varbinary(b)) | (Binary(a), Binary(b)) | (Geometry(a), Geometry(b)) => a.cmp(b),
            (
                Interval { qualifier: q1, negative: n1, leading: l1, remaining: r1 },
                Interval { qualifier: q2, negative: n2, leading: l2, remaining: r2 },
            ) if q1 == q2 => interval::compare((*n1, *l1, *r1), (*n2, *l2, *r2)),
            // ValueArray.compareTypeSafe / ValueRow.compareTypeSafe: element by element (NULL first), then by length
            (Array(a), Array(b)) | (Row(a), Row(b)) => {
                for (x, y) in a.iter().zip(b) {
                    let c = match (x.is_null(), y.is_null()) {
                        (true, true) => Ordering::Equal,
                        (true, false) => Ordering::Less,
                        (false, true) => Ordering::Greater,
                        _ => x.compare_to(y)?,
                    };
                    if c != Ordering::Equal {
                        return Ok(c);
                    }
                }
                a.len().cmp(&b.len())
            }
            _ => {
                return Err(mv_error!(
                    ERROR_INTERNAL,
                    "Comparison of {0} and {1} is not ported",
                    self.type_name(),
                    other.type_name()
                ));
            }
        })
    }
}

/// The UTC date value and nanoseconds of a local date-time at an offset.
fn utc_of(date_value: i64, nanos: i64, offset: i32) -> (i64, i64) {
    use crate::util::date_time::*;
    let mut d = date_value;
    let mut t = nanos - offset as i64 * NANOS_PER_SECOND;
    if t < 0 {
        t += NANOS_PER_DAY;
        d = decrement_date_value(d);
    } else if t >= NANOS_PER_DAY {
        t -= NANOS_PER_DAY;
        d = increment_date_value(d);
    }
    (d, t)
}

/// `Double.compare`.
fn java_double_compare(a: f64, b: f64) -> Ordering {
    if a < b {
        Ordering::Less
    } else if a > b {
        Ordering::Greater
    } else {
        let x = if a.is_nan() { 0x7ff8000000000000u64 as i64 } else { a.to_bits() as i64 };
        let y = if b.is_nan() { 0x7ff8000000000000u64 as i64 } else { b.to_bits() as i64 };
        x.cmp(&y)
    }
}

/// `org.h2.result.SearchRow` / `Row`: a row key and column values; `None` marks columns an index row does not
/// carry.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchRow {
    pub key: i64,
    pub values: Vec<Option<Value>>,
}

/// `SearchRow.MATCH_ALL_ROW_KEY`.
pub const MATCH_ALL_ROW_KEY: i64 = i64::MIN + 1;
pub mod codec;

/// `DateTimeUtils.appendDate`: H2's date value is `year << 9 | month << 5 | day`.
pub fn format_date(date_value: i64) -> String {
    let mut b = String::new();
    crate::util::date_time::append_date(&mut b, date_value);
    b
}

/// `DateTimeUtils.appendTime`: `hh:mm:ss` and the fraction without trailing zeros.
pub fn format_time(nanos: i64) -> String {
    let mut b = String::new();
    crate::util::date_time::append_time(&mut b, nanos);
    b
}

/// `DateTimeUtils.appendTimeZone`.
pub fn format_time_zone(offset_seconds: i32) -> String {
    let mut b = String::new();
    crate::util::date_time::append_time_zone(&mut b, offset_seconds);
    b
}

impl Value {
    /// `Value.getString()` for the types whose text does not need the database (LOBs stored in the LOB maps
    /// are resolved by [`crate::db::Database::value_string`]). `None` for SQL NULL.
    pub fn get_string(&self) -> Option<String> {
        Some(match self {
            Value::Null => return None,
            Value::Boolean(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
            Value::Tinyint(v) => v.to_string(),
            Value::Smallint(v) => v.to_string(),
            Value::Integer(v) => v.to_string(),
            Value::Enum { ordinal, enumerators } => match enumerators.as_ref().and_then(|e| usize::try_from(*ordinal as i64 - crate::value::ops::enum_base()).ok().and_then(|i| e.get(i))) {
                Some(label) => label.clone(),
                None => ordinal.to_string(),
            },
            Value::Bigint(v) => v.to_string(),
            Value::Varchar(s) | Value::VarcharIgnorecase(s) | Value::Char(s) => s.clone(),
            Value::Date(d) => format_date(*d),
            Value::Time(n) => format_time(*n),
            Value::Timestamp { date_value, time_nanos } => {
                format!("{} {}", format_date(*date_value), format_time(*time_nanos))
            }
            Value::TimeTz { nanos, offset_seconds } => {
                format!("{}{}", format_time(*nanos), format_time_zone(*offset_seconds))
            }
            Value::TimestampTz { date_value, time_nanos, offset_seconds } => format!(
                "{} {}{}",
                format_date(*date_value),
                format_time(*time_nanos),
                format_time_zone(*offset_seconds)
            ),
            Value::Geometry(b) => crate::value::ops::geometry_string(b),
            // `ValueVarbinary` / `ValueBinary.getString`: the bytes as UTF-8 text. H2's `ValueJavaObject.getString`
            // throws; the paths that can fail (`JdbcResultSet`, casts) do, through `SessionLocal::value_string` and
            // `ops::string_of`.
            Value::Varbinary(b) | Value::Binary(b) | Value::JavaObject(b) => crate::util::jstring::from_utf8(b),
            Value::Json(b) => String::from_utf8_lossy(b).into_owned(),
            Value::Uuid { high, low } => {
                let h = *high as u64;
                let l = *low as u64;
                format!(
                    "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
                    h >> 32,
                    (h >> 16) & 0xffff,
                    h & 0xffff,
                    l >> 48,
                    l & 0xffff_ffff_ffff
                )
            }
            Value::Clob { data: LobData::Small(b), .. } => String::from_utf8_lossy(b).into_owned(),
            Value::Blob { data: LobData::Small(b), .. } => crate::util::jstring::from_utf8(b),
            Value::Interval { qualifier, negative, leading, remaining } => {
                interval::format(*qualifier, *negative, *leading, *remaining)
            }
            _ => return None,
        })
    }
}
