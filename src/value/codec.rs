//! `org.h2.mvstore.db.ValueDataType` and `RowDataType`: the byte encoding of values and rows, and their
//! comparison as index keys.

use std::cmp::Ordering;

use super::{LobData, SearchRow, Value};
use crate::mv_error;
use crate::mvstore::data_utils::{ByteReader, WriteBuffer};
use crate::mvstore::error::{ERROR_FILE_CORRUPT, Result};
use crate::mvstore::types::RowType;
use crate::value::MATCH_ALL_ROW_KEY;

const NULL: u8 = 0;
const TINYINT: u8 = 2;
const SMALLINT: u8 = 3;
const INTEGER: u8 = 4;
const BIGINT: u8 = 5;
const NUMERIC: u8 = 6;
const DOUBLE: u8 = 7;
const REAL: u8 = 8;
const TIME: u8 = 9;
const DATE: u8 = 10;
const TIMESTAMP: u8 = 11;
const VARBINARY: u8 = 12;
const VARCHAR: u8 = 13;
const VARCHAR_IGNORECASE: u8 = 14;
const BLOB: u8 = 15;
const CLOB: u8 = 16;
const ARRAY: u8 = 17;
const JAVA_OBJECT: u8 = 19;
const UUID: u8 = 20;
const CHAR: u8 = 21;
const GEOMETRY: u8 = 22;
const TIMESTAMP_TZ_OLD: u8 = 24;
const ENUM: u8 = 25;
const INTERVAL: u8 = 26;
const ROW: u8 = 27;
const INT_0_15: u8 = 32;
const BIGINT_0_7: u8 = 48;
const NUMERIC_0_1: u8 = 56;
const NUMERIC_SMALL_0: u8 = 58;
const NUMERIC_SMALL: u8 = 59;
const DOUBLE_0_1: u8 = 60;
const REAL_0_1: u8 = 62;
const BOOLEAN_FALSE: u8 = 64;
const BOOLEAN_TRUE: u8 = 65;
const INT_NEG: u8 = 66;
const BIGINT_NEG: u8 = 67;
const VARCHAR_0_31: u8 = 68;
const VARBINARY_0_31: u8 = 100;
const JSON: u8 = 134;
const TIMESTAMP_TZ: u8 = 135;
const TIME_TZ: u8 = 136;
const BINARY: u8 = 137;
const DECFLOAT: u8 = 138;

/// `ErrorCode.FILE_CORRUPTED_1`.
const FILE_CORRUPTED_1: i32 = 90030;

const NANOS_PER_SECOND: i64 = 1_000_000_000;

/// `ValueDouble.ZERO_BITS` / `ValueReal.ZERO_BITS`: the bits of +0.0.
const DOUBLE_ZERO_BITS: u64 = 0;
const REAL_ZERO_BITS: u32 = 0;

fn read_var_bytes(buff: &mut ByteReader) -> Result<Vec<u8>> {
    let len = buff.read_var_int()?;
    if len < 0 {
        return Err(mv_error!(ERROR_FILE_CORRUPT, "Negative length {0}", len));
    }
    Ok(buff.get_bytes(len as usize)?.to_vec())
}

fn read_timestamp_time(buff: &mut ByteReader) -> Result<i64> {
    Ok(buff.read_var_long()?.wrapping_mul(1_000_000) + buff.read_var_int()? as i64)
}

fn read_time_zone(buff: &mut ByteReader) -> Result<i32> {
    let b = buff.get()?;
    Ok(if b == i8::MAX {
        buff.read_var_int()?
    } else if b == i8::MIN {
        -buff.read_var_int()?
    } else {
        b as i32 * 900
    })
}

/// `ValueDataType.readValue(buff, null)`.
pub fn read_value(buff: &mut ByteReader) -> Result<Value> {
    let t = buff.get_u8()?;
    Ok(match t {
        NULL => Value::Null,
        BOOLEAN_TRUE => Value::Boolean(true),
        BOOLEAN_FALSE => Value::Boolean(false),
        INT_NEG => Value::Integer(buff.read_var_int()?.wrapping_neg()),
        INTEGER => Value::Integer(buff.read_var_int()?),
        BIGINT_NEG => Value::Bigint(buff.read_var_long()?.wrapping_neg()),
        BIGINT => Value::Bigint(buff.read_var_long()?),
        TINYINT => Value::Tinyint(buff.get()?),
        SMALLINT => Value::Smallint(buff.get_short()?),
        NUMERIC_0_1 => Value::Numeric { unscaled: vec![0], scale: 0 },
        x if x == NUMERIC_0_1 + 1 => Value::Numeric { unscaled: vec![1], scale: 0 },
        NUMERIC_SMALL_0 => Value::Numeric { unscaled: long_to_bytes(buff.read_var_long()?), scale: 0 },
        NUMERIC_SMALL => {
            let scale = buff.read_var_int()?;
            Value::Numeric { unscaled: long_to_bytes(buff.read_var_long()?), scale }
        }
        NUMERIC => {
            let scale = buff.read_var_int()?;
            Value::Numeric { unscaled: read_var_bytes(buff)?, scale }
        }
        DECFLOAT => {
            let scale = buff.read_var_int()?;
            let len = buff.read_var_int()?;
            match len {
                -3..=-1 => Value::Decfloat { unscaled: Vec::new(), scale, special: len },
                _ => Value::Decfloat { unscaled: buff.get_bytes(len.max(0) as usize)?.to_vec(), scale, special: 0 },
            }
        }
        DATE => Value::Date(buff.read_var_long()?),
        TIME => Value::Time(read_timestamp_time(buff)?),
        TIME_TZ => {
            let nanos = buff.read_var_int()? as i64 * NANOS_PER_SECOND + buff.read_var_int()? as i64;
            Value::TimeTz { nanos, offset_seconds: read_time_zone(buff)? }
        }
        TIMESTAMP => Value::Timestamp { date_value: buff.read_var_long()?, time_nanos: read_timestamp_time(buff)? },
        TIMESTAMP_TZ_OLD => Value::TimestampTz {
            date_value: buff.read_var_long()?,
            time_nanos: read_timestamp_time(buff)?,
            offset_seconds: buff.read_var_int()? * 60,
        },
        TIMESTAMP_TZ => Value::TimestampTz {
            date_value: buff.read_var_long()?,
            time_nanos: read_timestamp_time(buff)?,
            offset_seconds: read_time_zone(buff)?,
        },
        VARBINARY => Value::Varbinary(read_var_bytes(buff)?),
        BINARY => Value::Binary(read_var_bytes(buff)?),
        JAVA_OBJECT => Value::JavaObject(read_var_bytes(buff)?),
        UUID => Value::Uuid { high: buff.get_long()?, low: buff.get_long()? },
        VARCHAR => Value::Varchar(buff.read_string()?),
        VARCHAR_IGNORECASE => Value::VarcharIgnorecase(buff.read_string()?),
        CHAR => Value::Char(buff.read_string()?),
        ENUM => Value::Enum { ordinal: buff.read_var_int()?, enumerators: None },
        INTERVAL => {
            let mut ordinal = buff.get()? as i32;
            let negative = ordinal < 0;
            if negative {
                ordinal = !ordinal;
            }
            let leading = buff.read_var_long()?;
            let remaining = if ordinal < 5 { 0 } else { buff.read_var_long()? };
            Value::Interval { qualifier: ordinal, negative, leading, remaining }
        }
        REAL_0_1 => Value::Real(0.0),
        x if x == REAL_0_1 + 1 => Value::Real(1.0),
        DOUBLE_0_1 => Value::Double(0.0),
        x if x == DOUBLE_0_1 + 1 => Value::Double(1.0),
        DOUBLE => Value::Double(f64::from_bits((buff.read_var_long()? as u64).reverse_bits())),
        REAL => Value::Real(f32::from_bits((buff.read_var_int()? as u32).reverse_bits())),
        BLOB => {
            let small_len = buff.read_var_int()?;
            if small_len >= 0 {
                let small = buff.get_bytes(small_len as usize)?.to_vec();
                let octet_length = small.len() as i64;
                Value::Blob { data: LobData::Small(small), octet_length }
            } else if small_len == -3 {
                let table_id = buff.read_var_int()?;
                let lob_id = buff.read_var_long()?;
                Value::Blob { data: LobData::Database { table_id, lob_id }, octet_length: buff.read_var_long()? }
            } else {
                return Err(mv_error!(
                    FILE_CORRUPTED_1,
                    "File corrupted while reading record: {0}",
                    format!("lob type: {small_len}")
                ));
            }
        }
        CLOB => {
            let small_len = buff.read_var_int()?;
            if small_len >= 0 {
                let small = buff.get_bytes(small_len as usize)?.to_vec();
                let octet_length = small.len() as i64;
                Value::Clob { data: LobData::Small(small), octet_length, char_length: buff.read_var_long()? }
            } else if small_len == -3 {
                let table_id = buff.read_var_int()?;
                let lob_id = buff.read_var_long()?;
                let octet_length = buff.read_var_long()?;
                Value::Clob {
                    data: LobData::Database { table_id, lob_id },
                    octet_length,
                    char_length: buff.read_var_long()?,
                }
            } else {
                return Err(mv_error!(
                    FILE_CORRUPTED_1,
                    "File corrupted while reading record: {0}",
                    format!("lob type: {small_len}")
                ));
            }
        }
        ARRAY => {
            let len = buff.read_var_int()?;
            Value::Array((0..len).map(|_| read_value(buff)).collect::<Result<_>>()?)
        }
        ROW => {
            let len = buff.read_var_int()?;
            Value::Row((0..len).map(|_| read_value(buff)).collect::<Result<_>>()?)
        }
        GEOMETRY => Value::Geometry(read_var_bytes(buff)?),
        JSON => Value::Json(read_var_bytes(buff)?),
        _ => {
            if (INT_0_15..INT_0_15 + 16).contains(&t) {
                Value::Integer((t - INT_0_15) as i32)
            } else if (BIGINT_0_7..BIGINT_0_7 + 8).contains(&t) {
                Value::Bigint((t - BIGINT_0_7) as i64)
            } else if (VARBINARY_0_31..VARBINARY_0_31 + 32).contains(&t) {
                Value::Varbinary(buff.get_bytes((t - VARBINARY_0_31) as usize)?.to_vec())
            } else if (VARCHAR_0_31..VARCHAR_0_31 + 32).contains(&t) {
                Value::Varchar(buff.read_string_len((t - VARCHAR_0_31) as usize)?)
            } else {
                return Err(mv_error!(
                    FILE_CORRUPTED_1,
                    "File corrupted while reading record: {0}",
                    format!("type: {t}")
                ));
            }
        }
    })
}

/// `BigInteger.valueOf(x).toByteArray()`: minimal big-endian two's complement.
fn long_to_bytes(x: i64) -> Vec<u8> {
    let b = x.to_be_bytes();
    let mut start = 0;
    while start < 7 {
        let redundant =
            (b[start] == 0x00 && b[start + 1] & 0x80 == 0) || (b[start] == 0xff && b[start + 1] & 0x80 != 0);
        if !redundant {
            break;
        }
        start += 1;
    }
    b[start..].to_vec()
}

/// `BigInteger.bitLength()` of a big-endian two's complement integer, and its value when it fits a long.
fn small_unscaled(bytes: &[u8]) -> Option<i64> {
    if bytes.is_empty() {
        return Some(0);
    }
    let negative = bytes[0] & 0x80 != 0;
    // value fits in 63 bits (+ sign) iff bitLength <= 63, i.e. fits in an i64
    let significant: Vec<u8> = {
        let pad = if negative { 0xff } else { 0x00 };
        let mut s = 0;
        while s + 1 < bytes.len() && bytes[s] == pad && (bytes[s + 1] & 0x80 != 0) == negative {
            s += 1;
        }
        bytes[s..].to_vec()
    };
    if significant.len() > 8 {
        return None;
    }
    let mut v: i64 = if negative { -1 } else { 0 };
    for b in significant {
        v = (v << 8) | b as i64;
    }
    Some(v)
}

fn write_string(buff: &mut WriteBuffer, s: &str) {
    buff.put_string(s);
}

fn write_timestamp_time(buff: &mut WriteBuffer, nanos: i64) {
    let millis = nanos / 1_000_000;
    buff.put_var_long(millis).put_var_int((nanos - millis * 1_000_000) as i32);
}

fn write_time_zone(buff: &mut WriteBuffer, offset: i32) {
    // Valid JSR-310 offsets are -64,800..64,800; 1 byte for common time zones
    if offset % 900 == 0 {
        buff.put((offset / 900) as i8 as u8);
    } else if offset > 0 {
        buff.put(i8::MAX as u8).put_var_int(offset);
    } else {
        buff.put(i8::MIN as u8).put_var_int(-offset);
    }
}

fn write_binary(buff: &mut WriteBuffer, t: u8, b: &[u8]) {
    buff.put(t).put_var_int(b.len() as i32).put_bytes(b);
}

/// `ValueDataType.writeLong`.
pub fn write_long(buff: &mut WriteBuffer, x: i64) {
    if x < 0 {
        buff.put(BIGINT_NEG).put_var_long(x.wrapping_neg());
    } else if x < 8 {
        buff.put(BIGINT_0_7 + x as u8);
    } else {
        buff.put(BIGINT).put_var_long(x);
    }
}

/// `ValueDataType.write(buff, value)`.
pub fn write_value(buff: &mut WriteBuffer, v: &Value) -> Result<()> {
    match v {
        Value::Null => {
            buff.put(NULL);
        }
        Value::Boolean(b) => {
            buff.put(if *b { BOOLEAN_TRUE } else { BOOLEAN_FALSE });
        }
        Value::Tinyint(x) => {
            buff.put(TINYINT).put(*x as u8);
        }
        Value::Smallint(x) => {
            buff.put(SMALLINT).put_short(*x);
        }
        Value::Integer(x) | Value::Enum { ordinal: x, .. } => {
            let x = *x;
            if x < 0 {
                buff.put(INT_NEG).put_var_int(x.wrapping_neg());
            } else if x < 16 {
                buff.put(INT_0_15 + x as u8);
            } else {
                buff.put(if matches!(v, Value::Integer(_)) { INTEGER } else { ENUM }).put_var_int(x);
            }
        }
        Value::Bigint(x) => write_long(buff, *x),
        Value::Numeric { unscaled, scale } => {
            let small = small_unscaled(unscaled);
            if small == Some(0) && *scale == 0 {
                buff.put(NUMERIC_0_1);
            } else if small == Some(1) && *scale == 0 {
                buff.put(NUMERIC_0_1 + 1);
            } else if let Some(l) = small {
                if *scale == 0 {
                    buff.put(NUMERIC_SMALL_0).put_var_long(l);
                } else {
                    buff.put(NUMERIC_SMALL).put_var_int(*scale).put_var_long(l);
                }
            } else {
                buff.put(NUMERIC).put_var_int(*scale).put_var_int(unscaled.len() as i32).put_bytes(unscaled);
            }
        }
        Value::Decfloat { unscaled, scale, special } => {
            buff.put(DECFLOAT);
            if *special == 0 {
                buff.put_var_int(*scale).put_var_int(unscaled.len() as i32).put_bytes(unscaled);
            } else {
                buff.put_var_int(0).put_var_int(*special);
            }
        }
        Value::Time(nanos) => {
            buff.put(TIME);
            write_timestamp_time(buff, *nanos);
        }
        Value::TimeTz { nanos, offset_seconds } => {
            buff.put(TIME_TZ)
                .put_var_int((nanos / NANOS_PER_SECOND) as i32)
                .put_var_int((nanos % NANOS_PER_SECOND) as i32);
            write_time_zone(buff, *offset_seconds);
        }
        Value::Date(d) => {
            buff.put(DATE).put_var_long(*d);
        }
        Value::Timestamp { date_value, time_nanos } => {
            buff.put(TIMESTAMP).put_var_long(*date_value);
            write_timestamp_time(buff, *time_nanos);
        }
        Value::TimestampTz { date_value, time_nanos, offset_seconds } => {
            buff.put(TIMESTAMP_TZ).put_var_long(*date_value);
            write_timestamp_time(buff, *time_nanos);
            write_time_zone(buff, *offset_seconds);
        }
        Value::JavaObject(b) => write_binary(buff, JAVA_OBJECT, b),
        Value::Varbinary(b) => {
            if b.len() < 32 {
                buff.put(VARBINARY_0_31 + b.len() as u8).put_bytes(b);
            } else {
                buff.put(VARBINARY).put_var_int(b.len() as i32).put_bytes(b);
            }
        }
        Value::Binary(b) => write_binary(buff, BINARY, b),
        Value::Uuid { high, low } => {
            buff.put(UUID).put_long(*high).put_long(*low);
        }
        Value::Varchar(s) => {
            let units: Vec<u16> = s.encode_utf16().collect();
            if units.len() < 32 {
                buff.put(VARCHAR_0_31 + units.len() as u8).put_string_data(&units);
            } else {
                buff.put(VARCHAR);
                write_string(buff, s);
            }
        }
        Value::VarcharIgnorecase(s) => {
            buff.put(VARCHAR_IGNORECASE);
            write_string(buff, s);
        }
        Value::Char(s) => {
            buff.put(CHAR);
            write_string(buff, s);
        }
        Value::Double(x) => {
            if *x == 1.0 {
                buff.put(DOUBLE_0_1 + 1);
            } else {
                // Double.doubleToLongBits canonicalizes NaN
                let d = if x.is_nan() { 0x7ff8000000000000u64 } else { x.to_bits() };
                if d == DOUBLE_ZERO_BITS {
                    buff.put(DOUBLE_0_1);
                } else {
                    buff.put(DOUBLE).put_var_long(d.reverse_bits() as i64);
                }
            }
        }
        Value::Real(x) => {
            if *x == 1.0 {
                buff.put(REAL_0_1 + 1);
            } else {
                let f = if x.is_nan() { 0x7fc00000u32 } else { x.to_bits() };
                if f == REAL_ZERO_BITS {
                    buff.put(REAL_0_1);
                } else {
                    buff.put(REAL).put_var_int(f.reverse_bits() as i32);
                }
            }
        }
        Value::Blob { data, octet_length } => {
            buff.put(BLOB);
            match data {
                LobData::Database { table_id, lob_id } => {
                    buff.put_var_int(-3).put_var_int(*table_id).put_var_long(*lob_id).put_var_long(*octet_length);
                }
                LobData::Small(small) => {
                    buff.put_var_int(small.len() as i32).put_bytes(small);
                }
            }
        }
        Value::Clob { data, octet_length, char_length } => {
            buff.put(CLOB);
            match data {
                LobData::Database { table_id, lob_id } => {
                    buff.put_var_int(-3)
                        .put_var_int(*table_id)
                        .put_var_long(*lob_id)
                        .put_var_long(*octet_length)
                        .put_var_long(*char_length);
                }
                LobData::Small(small) => {
                    buff.put_var_int(small.len() as i32).put_bytes(small).put_var_long(*char_length);
                }
            }
        }
        Value::Array(list) | Value::Row(list) => {
            buff.put(if matches!(v, Value::Array(_)) { ARRAY } else { ROW }).put_var_int(list.len() as i32);
            for x in list {
                write_value(buff, x)?;
            }
        }
        Value::Geometry(b) => write_binary(buff, GEOMETRY, b),
        Value::Interval { qualifier, negative, leading, remaining } => {
            let ordinal = if *negative { !*qualifier } else { *qualifier };
            buff.put(INTERVAL).put(ordinal as i8 as u8).put_var_long(*leading);
            if *qualifier >= 5 {
                buff.put_var_long(*remaining);
            }
        }
        Value::Json(b) => write_binary(buff, JSON, b),
    }
    Ok(())
}

/// `RowDataType.read`.
pub fn read_row(buff: &mut ByteReader, rt: &RowType) -> Result<SearchRow> {
    let key = if rt.store_keys { buff.read_var_long()? } else { 0 };
    let n = rt.column_count.max(0) as usize;
    let mut values = vec![None; n];
    match &rt.indexes {
        None => {
            for v in values.iter_mut() {
                *v = Some(read_value(buff)?);
            }
        }
        Some(indexes) => {
            for &i in indexes {
                let v = read_value(buff)?;
                let i = i as usize;
                if i >= values.len() {
                    values.resize(i + 1, None);
                }
                values[i] = Some(v);
            }
        }
    }
    Ok(SearchRow { key, values })
}

/// `RowDataType.write`.
pub fn write_row(buff: &mut WriteBuffer, rt: &RowType, row: &SearchRow) -> Result<()> {
    if rt.store_keys {
        buff.put_var_long(row.key);
    }
    let get = |i: usize| row.values.get(i).and_then(|v| v.as_ref()).unwrap_or(&Value::Null);
    match &rt.indexes {
        None => {
            for i in 0..row.values.len() {
                write_value(buff, get(i))?;
            }
        }
        Some(indexes) => {
            for &i in indexes {
                write_value(buff, get(i as usize))?;
            }
        }
    }
    Ok(())
}

thread_local! {
    static DEFAULT_NULL_ORDERING: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Installs the `DefaultNullOrdering` (0 LOW, 1 HIGH, 2 FIRST, 3 LAST) of the database a command runs on.
pub fn set_default_null_ordering(v: u8) {
    DEFAULT_NULL_ORDERING.with(|c| c.set(v));
}

/// `DefaultNullOrdering.compareNull`'s `nullAsc` and `nullDesc` (-1: NULL first) of the ordering in force.
fn null_asc_desc() -> (i32, i32) {
    match DEFAULT_NULL_ORDERING.with(|c| c.get()) {
        1 => (1, -1),
        2 => (-1, -1),
        3 => (1, 1),
        _ => (-1, 1),
    }
}

/// `ValueDataType.compareValues(a, b, sortType)` under the database's `DefaultNullOrdering` (LOW by default).
pub fn compare_values(a: &Value, b: &Value, sort_type: i32) -> Result<Ordering> {
    const DESCENDING: i32 = 1;
    const NULLS_FIRST: i32 = 2;
    const NULLS_LAST: i32 = 4;
    let a_null = a.is_null();
    let b_null = b.is_null();
    if a_null && b_null {
        return Ok(Ordering::Equal);
    }
    if a_null || b_null {
        let c = if sort_type & NULLS_FIRST != 0 {
            if a_null { -1 } else { 1 }
        } else if sort_type & NULLS_LAST != 0 {
            if a_null { 1 } else { -1 }
        } else if sort_type & DESCENDING == 0 {
            let (null_asc, _) = null_asc_desc();
            if a_null { null_asc } else { -null_asc }
        } else {
            let (_, null_desc) = null_asc_desc();
            if a_null { null_desc } else { -null_desc }
        };
        return Ok(c.cmp(&0));
    }
    let c = a.compare_to(b)?;
    Ok(if sort_type & DESCENDING != 0 { c.reverse() } else { c })
}

/// `RowDataType.compare`.
pub fn compare_rows(rt: &RowType, a: &SearchRow, b: &SearchRow) -> Result<Ordering> {
    match &rt.indexes {
        None => {
            for i in 0..a.values.len() {
                let st = rt.sort_types.as_ref().and_then(|s| s.get(i)).copied().unwrap_or(0);
                let x = a.values[i].as_ref().unwrap_or(&Value::Null);
                let y = b.values.get(i).and_then(|v| v.as_ref()).unwrap_or(&Value::Null);
                let c = compare_values(x, y, st)?;
                if c != Ordering::Equal {
                    return Ok(c);
                }
            }
            Ok(Ordering::Equal)
        }
        Some(_) => compare_search_rows(rt, a, b),
    }
}

/// `RowDataType.compareSearchRows`: index columns while both are set, then the row keys.
pub fn compare_search_rows(rt: &RowType, a: &SearchRow, b: &SearchRow) -> Result<Ordering> {
    if let Some(indexes) = &rt.indexes {
        for (i, &index) in indexes.iter().enumerate() {
            let v1 = a.values.get(index as usize).and_then(|v| v.as_ref());
            let v2 = b.values.get(index as usize).and_then(|v| v.as_ref());
            let (Some(v1), Some(v2)) = (v1, v2) else { break };
            let st = rt.sort_types.as_ref().and_then(|s| s.get(i)).copied().unwrap_or(0);
            let c = compare_values(v1, v2, st)?;
            if c != Ordering::Equal {
                return Ok(c);
            }
        }
    }
    if a.key == MATCH_ALL_ROW_KEY || b.key == MATCH_ALL_ROW_KEY {
        return Ok(Ordering::Equal);
    }
    Ok(a.key.cmp(&b.key))
}
