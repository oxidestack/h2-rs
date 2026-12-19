//! `org.h2.value.Transfer`: the encodings of H2's TCP protocol (`java.io.DataInputStream` /
//! `DataOutputStream` primitives, strings as UTF-16 code units, type information and values), the server's half:
//! [`TransferIn`] reads what the client sends, [`TransferOut`] builds an answer in memory.

use std::io::Read;
use std::sync::Arc;

use crate::message::{self, DbException};
use crate::util::big_decimal::BigDecimal;
use crate::value::type_info::{ExtTypeInfo, TypeInfo, vt};
use crate::value::{LobData, Value};

/// `Constants.TCP_PROTOCOL_VERSION_*`.
pub const TCP_PROTOCOL_VERSION_17: i32 = 17;
pub const TCP_PROTOCOL_VERSION_18: i32 = 18;
pub const TCP_PROTOCOL_VERSION_19: i32 = 19;
pub const TCP_PROTOCOL_VERSION_20: i32 = 20;
pub const TCP_PROTOCOL_VERSION_MIN_SUPPORTED: i32 = TCP_PROTOCOL_VERSION_17;
pub const TCP_PROTOCOL_VERSION_MAX_SUPPORTED: i32 = 21;

const LOB_MAGIC: i32 = 0x1234;
/// `LOB_MAC_SALT_LENGTH`.
pub const LOB_MAC_SALT_LENGTH: usize = 16;

// the wire type codes (`Transfer.NULL` ... `Transfer.DECFLOAT`)
const NULL: i32 = 0;
const BOOLEAN: i32 = 1;
const TINYINT: i32 = 2;
const SMALLINT: i32 = 3;
const INTEGER: i32 = 4;
const BIGINT: i32 = 5;
const NUMERIC: i32 = 6;
const DOUBLE: i32 = 7;
const REAL: i32 = 8;
const TIME: i32 = 9;
const DATE: i32 = 10;
const TIMESTAMP: i32 = 11;
const VARBINARY: i32 = 12;
const VARCHAR: i32 = 13;
const VARCHAR_IGNORECASE: i32 = 14;
const BLOB: i32 = 15;
const CLOB: i32 = 16;
const ARRAY: i32 = 17;
const JAVA_OBJECT: i32 = 19;
const UUID: i32 = 20;
const CHAR: i32 = 21;
const GEOMETRY: i32 = 22;
const TIMESTAMP_TZ: i32 = 24;
const ENUM: i32 = 25;
const INTERVAL: i32 = 26;
const ROW: i32 = 27;
const JSON: i32 = 28;
const TIME_TZ: i32 = 29;
const BINARY: i32 = 30;
const DECFLOAT: i32 = 31;

/// `VALUE_TO_TI` / `TI_TO_VALUE`: the type-information codes of `writeTypeInfo20` by value type.
const TYPE_INFO_CODES: [(i32, i32); 44] = [
    (-1, vt::UNKNOWN),
    (0, vt::NULL),
    (1, vt::BOOLEAN),
    (2, vt::TINYINT),
    (3, vt::SMALLINT),
    (4, vt::INTEGER),
    (5, vt::BIGINT),
    (6, vt::NUMERIC),
    (7, vt::DOUBLE),
    (8, vt::REAL),
    (9, vt::TIME),
    (10, vt::DATE),
    (11, vt::TIMESTAMP),
    (12, vt::VARBINARY),
    (13, vt::VARCHAR),
    (14, vt::VARCHAR_IGNORECASE),
    (15, vt::BLOB),
    (16, vt::CLOB),
    (17, vt::ARRAY),
    (19, vt::JAVA_OBJECT),
    (20, vt::UUID),
    (21, vt::CHAR),
    (22, vt::GEOMETRY),
    (24, vt::TIMESTAMP_TZ),
    (25, vt::ENUM),
    (26, vt::INTERVAL_YEAR),
    (27, vt::INTERVAL_MONTH),
    (28, vt::INTERVAL_DAY),
    (29, vt::INTERVAL_HOUR),
    (30, vt::INTERVAL_MINUTE),
    (31, vt::INTERVAL_SECOND),
    (32, vt::INTERVAL_YEAR_TO_MONTH),
    (33, vt::INTERVAL_DAY_TO_HOUR),
    (34, vt::INTERVAL_DAY_TO_MINUTE),
    (35, vt::INTERVAL_DAY_TO_SECOND),
    (36, vt::INTERVAL_HOUR_TO_MINUTE),
    (37, vt::INTERVAL_HOUR_TO_SECOND),
    (38, vt::INTERVAL_MINUTE_TO_SECOND),
    (39, vt::ROW),
    (40, vt::JSON),
    (41, vt::TIME_TZ),
    (42, vt::BINARY),
    (43, vt::DECFLOAT),
    // keeps the table's length even (TI 18 and 23 are unused)
    (-1, vt::UNKNOWN),
];

fn type_info_code(value_type: i32) -> i32 {
    TYPE_INFO_CODES.iter().find(|(_, v)| *v == value_type).map_or(-1, |(c, _)| *c)
}

fn value_type_of_code(code: i32) -> R<i32> {
    TYPE_INFO_CODES
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, v)| *v)
        .ok_or_else(|| DbException::unsupported(&format!("value type {code}")))
}

type R<T> = Result<T, DbException>;

/// An I/O failure of the connection, as `Transfer`'s `IOException` reaches `TcpServerThread`.
pub fn io_error(e: std::io::Error) -> DbException {
    DbException::get(message::CONNECTION_BROKEN_1, &[&e.to_string()])
}

/// `calculateLobMac(lobId)`: `SHA256.getHashWithSalt(lobId as 8 big-endian bytes, salt)`.
pub fn lob_mac(salt: &[u8], lob_id: i64) -> Vec<u8> {
    crate::util::sha256::hash_with_salt(&lob_id.to_be_bytes(), salt)
}

/// A new `lobMacSalt` (`MathUtils.secureRandomBytes(LOB_MAC_SALT_LENGTH)`).
pub fn new_lob_mac_salt() -> Vec<u8> {
    let mut s = vec![0u8; LOB_MAC_SALT_LENGTH];
    crate::util::random::fill(&mut s);
    s
}

/// The reading half of a `Transfer`.
pub struct TransferIn<T: Read> {
    input: T,
    pub version: i32,
}

impl<T: Read> TransferIn<T> {
    pub fn new(input: T) -> Self {
        TransferIn { input, version: 0 }
    }

    pub fn read_fully(&mut self, b: &mut [u8]) -> R<()> {
        self.input.read_exact(b).map_err(io_error)
    }

    pub fn read_byte(&mut self) -> R<i8> {
        let mut b = [0u8; 1];
        self.read_fully(&mut b)?;
        Ok(b[0] as i8)
    }

    pub fn read_boolean(&mut self) -> R<bool> {
        Ok(self.read_byte()? != 0)
    }

    pub fn read_short(&mut self) -> R<i16> {
        let mut b = [0u8; 2];
        self.read_fully(&mut b)?;
        Ok(i16::from_be_bytes(b))
    }

    pub fn read_int(&mut self) -> R<i32> {
        let mut b = [0u8; 4];
        self.read_fully(&mut b)?;
        Ok(i32::from_be_bytes(b))
    }

    pub fn read_long(&mut self) -> R<i64> {
        let mut b = [0u8; 8];
        self.read_fully(&mut b)?;
        Ok(i64::from_be_bytes(b))
    }

    pub fn read_double(&mut self) -> R<f64> {
        Ok(f64::from_bits(self.read_long()? as u64))
    }

    pub fn read_float(&mut self) -> R<f32> {
        Ok(f32::from_bits(self.read_int()? as u32))
    }

    /// `readString`: a length in UTF-16 code units (-1 for `null`), then the units (`readChar`).
    pub fn read_string(&mut self) -> R<Option<String>> {
        let len = self.read_int()?;
        if len == -1 {
            return Ok(None);
        }
        if len < 0 {
            return Err(DbException::get(message::CONNECTION_BROKEN_1, &[&format!("length={len}")]));
        }
        let mut units = Vec::with_capacity(len as usize);
        for _ in 0..len {
            units.push(self.read_short()? as u16);
        }
        Ok(Some(String::from_utf16_lossy(&units)))
    }

    /// `readBytes()`: a length (-1 for `null`), then the bytes.
    pub fn read_bytes(&mut self) -> R<Option<Vec<u8>>> {
        let len = self.read_int()?;
        if len == -1 {
            return Ok(None);
        }
        if len < 0 {
            return Err(DbException::get(message::CONNECTION_BROKEN_1, &[&format!("length={len}")]));
        }
        let mut b = vec![0u8; len as usize];
        self.read_fully(&mut b)?;
        Ok(Some(b))
    }

    /// `readRowCount`.
    pub fn read_row_count(&mut self) -> R<i64> {
        if self.version >= TCP_PROTOCOL_VERSION_20 { self.read_long() } else { Ok(self.read_int()? as i64) }
    }

    /// `readTypeInfo` (protocol 20 and later; `readTypeInfo19` before).
    pub fn read_type_info(&mut self) -> R<TypeInfo> {
        if self.version < TCP_PROTOCOL_VERSION_20 {
            let value_type = value_type_of_code(self.read_int()?)?;
            let precision = self.read_long()?;
            let scale = self.read_int()?;
            return Ok(TypeInfo::get(value_type, precision, scale, None));
        }
        let value_type = value_type_of_code(self.read_int()?)?;
        let mut precision = -1i64;
        let mut scale = -1i32;
        let mut ext = None;
        use vt::*;
        match value_type {
            UNKNOWN
            | vt::NULL
            | vt::BOOLEAN
            | vt::TINYINT
            | vt::SMALLINT
            | vt::INTEGER
            | vt::BIGINT
            | vt::DATE
            | vt::UUID => {}
            vt::CHAR
            | vt::VARCHAR
            | vt::VARCHAR_IGNORECASE
            | vt::BINARY
            | vt::VARBINARY
            | vt::DECFLOAT
            | vt::JAVA_OBJECT
            | vt::JSON => precision = self.read_int()? as i64,
            vt::CLOB | vt::BLOB => precision = self.read_long()?,
            vt::NUMERIC => {
                precision = self.read_int()? as i64;
                scale = self.read_int()?;
                if self.read_boolean()? {
                    ext = Some(ExtTypeInfo::Decimal);
                }
            }
            vt::REAL
            | vt::DOUBLE
            | INTERVAL_YEAR
            | INTERVAL_MONTH
            | INTERVAL_DAY
            | INTERVAL_HOUR
            | INTERVAL_MINUTE
            | INTERVAL_YEAR_TO_MONTH
            | INTERVAL_DAY_TO_HOUR
            | INTERVAL_DAY_TO_MINUTE
            | INTERVAL_HOUR_TO_MINUTE => precision = self.read_byte()? as i64,
            vt::TIME | vt::TIME_TZ | vt::TIMESTAMP | vt::TIMESTAMP_TZ => scale = self.read_byte()? as i32,
            INTERVAL_SECOND | INTERVAL_DAY_TO_SECOND | INTERVAL_HOUR_TO_SECOND | INTERVAL_MINUTE_TO_SECOND => {
                precision = self.read_byte()? as i64;
                scale = self.read_byte()? as i32;
            }
            vt::ENUM => {
                let c = self.read_int()?;
                if c > 0 {
                    let mut e = Vec::with_capacity(c as usize);
                    for _ in 0..c {
                        e.push(self.read_string()?.unwrap_or_default());
                    }
                    ext = Some(ExtTypeInfo::Enum(Arc::new(e)));
                }
            }
            vt::GEOMETRY => {
                let e = self.read_byte()?;
                ext = match e {
                    0 => None,
                    1 => Some(ExtTypeInfo::Geometry { type_: self.read_short()? as i32, srid: None }),
                    2 => Some(ExtTypeInfo::Geometry { type_: 0, srid: Some(self.read_int()?) }),
                    3 => {
                        let t = self.read_short()? as i32;
                        Some(ExtTypeInfo::Geometry { type_: t, srid: Some(self.read_int()?) })
                    }
                    _ => return Err(DbException::unsupported(&format!("GEOMETRY type encoding {e}"))),
                };
            }
            vt::ARRAY => {
                precision = self.read_int()? as i64;
                ext = Some(ExtTypeInfo::Array(Box::new(self.read_type_info()?)));
            }
            vt::ROW => {
                let mut fields: Vec<(String, TypeInfo)> = Vec::new();
                let l = self.read_int()?;
                for _ in 0..l {
                    let name = self.read_string()?.unwrap_or_default();
                    let t = self.read_type_info()?;
                    if fields.iter().any(|(n, _)| *n == name) {
                        return Err(DbException::get(message::DUPLICATE_COLUMN_NAME_1, &[&name]));
                    }
                    fields.push((name, t));
                }
                ext = Some(ExtTypeInfo::Row(fields));
            }
            _ => return Err(DbException::unsupported(&format!("value type {value_type}"))),
        }
        Ok(TypeInfo::get(value_type, precision, scale, ext))
    }

    /// `readValue(columnType)`. LOBs the client sends arrive inline and stay in memory (`LobData::Small`).
    pub fn read_value(&mut self, column_type: Option<&TypeInfo>) -> R<Value> {
        let t = self.read_int()?;
        let broken = |what: String| DbException::get(message::CONNECTION_BROKEN_1, &[&what]);
        Ok(match t {
            NULL => Value::Null,
            VARBINARY => Value::Varbinary(self.read_bytes()?.unwrap_or_default()),
            BINARY => Value::Binary(self.read_bytes()?.unwrap_or_default()),
            UUID => {
                let high = self.read_long()?;
                Value::Uuid { high, low: self.read_long()? }
            }
            JAVA_OBJECT => Value::JavaObject(self.read_bytes()?.unwrap_or_default()),
            BOOLEAN => Value::Boolean(self.read_boolean()?),
            TINYINT => Value::Tinyint(self.read_byte()?),
            DATE => Value::Date(self.read_long()?),
            TIME => Value::Time(self.read_long()?),
            TIME_TZ => {
                let nanos = self.read_long()?;
                Value::TimeTz { nanos, offset_seconds: self.read_int()? }
            }
            TIMESTAMP => {
                let date_value = self.read_long()?;
                Value::Timestamp { date_value, time_nanos: self.read_long()? }
            }
            TIMESTAMP_TZ => {
                let date_value = self.read_long()?;
                let time_nanos = self.read_long()?;
                let o = self.read_int()?;
                let offset_seconds = if self.version >= TCP_PROTOCOL_VERSION_19 { o } else { o * 60 };
                Value::TimestampTz { date_value, time_nanos, offset_seconds }
            }
            NUMERIC => {
                let s = self.read_string()?.unwrap_or_default();
                let bd = BigDecimal::parse(&s).ok_or_else(|| broken(format!("numeric={s}")))?;
                Value::Numeric { unscaled: bd.unscaled_bytes(), scale: bd.scale }
            }
            DOUBLE => Value::Double(self.read_double()?),
            REAL => Value::Real(self.read_float()?),
            ENUM => {
                let ordinal = self.read_int()?;
                if self.version >= TCP_PROTOCOL_VERSION_20 {
                    let e = match column_type.and_then(|c| c.ext.as_ref()) {
                        Some(ExtTypeInfo::Enum(e)) => e.clone(),
                        _ => return Err(broken("ENUM without its type".into())),
                    };
                    crate::value::ops::enum_of_ordinal(&e, ordinal as i64)?
                } else {
                    let label = self.read_string()?.unwrap_or_default();
                    Value::Enum { ordinal, enumerators: Some(Arc::new(vec![label])) }
                }
            }
            INTEGER => Value::Integer(self.read_int()?),
            BIGINT => Value::Bigint(self.read_long()?),
            SMALLINT => {
                if self.version >= TCP_PROTOCOL_VERSION_20 {
                    Value::Smallint(self.read_short()?)
                } else {
                    Value::Smallint(self.read_int()? as i16)
                }
            }
            VARCHAR => Value::Varchar(self.read_string()?.unwrap_or_default()),
            VARCHAR_IGNORECASE => Value::VarcharIgnorecase(self.read_string()?.unwrap_or_default()),
            CHAR => Value::Char(self.read_string()?.unwrap_or_default()),
            BLOB => {
                let length = self.read_long()?;
                if length == -1 {
                    // a fetch-on-demand LOB of this server: (tableId, lobId, hmac, precision)
                    let table_id = self.read_int()?;
                    let lob_id = self.read_long()?;
                    let _hmac = self.read_bytes()?;
                    let octet_length = self.read_long()?;
                    return Ok(Value::Blob { data: LobData::Database { table_id, lob_id }, octet_length });
                }
                if length < 0 {
                    return Err(broken(format!("length={length}")));
                }
                let mut b = vec![0u8; length as usize];
                self.read_fully(&mut b)?;
                let magic = self.read_int()?;
                if magic != LOB_MAGIC {
                    return Err(broken(format!("magic={magic}")));
                }
                Value::Blob { data: LobData::Small(b), octet_length: length }
            }
            CLOB => {
                let char_length = self.read_long()?;
                if char_length == -1 {
                    let table_id = self.read_int()?;
                    let lob_id = self.read_long()?;
                    let _hmac = self.read_bytes()?;
                    let octet_length = if self.version >= TCP_PROTOCOL_VERSION_20 { self.read_long()? } else { -1 };
                    let char_length = self.read_long()?;
                    return Ok(Value::Clob { data: LobData::Database { table_id, lob_id }, octet_length, char_length });
                }
                if char_length < 0 {
                    return Err(broken(format!("length={char_length}")));
                }
                let s = self.read_data_chars(char_length)?;
                let magic = self.read_int()?;
                if magic != LOB_MAGIC {
                    return Err(broken(format!("magic={magic}")));
                }
                let bytes = s.into_bytes();
                Value::Clob { octet_length: bytes.len() as i64, data: LobData::Small(bytes), char_length }
            }
            ARRAY => {
                let mut len = self.read_int()?;
                if len < 0 {
                    // H2 1.4.200 and older: the component type name follows
                    len = !len;
                    self.read_string()?;
                }
                let element = match column_type.and_then(|c| c.ext.as_ref()) {
                    Some(ExtTypeInfo::Array(e)) => Some((**e).clone()),
                    _ => None,
                };
                let mut list = Vec::with_capacity(len as usize);
                for _ in 0..len {
                    list.push(self.read_value(element.as_ref())?);
                }
                Value::Array(list)
            }
            ROW => {
                let len = self.read_int()?;
                let fields: Vec<TypeInfo> = match column_type.and_then(|c| c.ext.as_ref()) {
                    Some(ExtTypeInfo::Row(f)) => f.iter().map(|(_, t)| t.clone()).collect(),
                    _ => Vec::new(),
                };
                let mut list = Vec::with_capacity(len as usize);
                for i in 0..len as usize {
                    list.push(self.read_value(fields.get(i))?);
                }
                Value::Row(list)
            }
            GEOMETRY => Value::Geometry(self.read_bytes()?.unwrap_or_default()),
            INTERVAL => {
                let mut ordinal = self.read_byte()? as i32;
                let negative = ordinal < 0;
                if negative {
                    ordinal = !ordinal;
                }
                let leading = self.read_long()?;
                let remaining = if ordinal < 5 { 0 } else { self.read_long()? };
                Value::Interval { qualifier: ordinal, negative, leading, remaining }
            }
            JSON => {
                // ValueJson.fromJson: the bytes are checked, not trusted
                let b = self.read_bytes()?.unwrap_or_default();
                crate::value::ops::convert_to(
                    &Value::Varbinary(b),
                    &TypeInfo::of(vt::JSON),
                    crate::value::ops::Conversion::Convert,
                    None,
                )?
            }
            DECFLOAT => {
                let s = self.read_string()?.unwrap_or_default();
                let special = match s.as_str() {
                    "-Infinity" => -3,
                    "Infinity" => -2,
                    "NaN" => -1,
                    _ => 0,
                };
                if special != 0 {
                    Value::Decfloat { unscaled: vec![0], scale: 0, special }
                } else {
                    let bd = BigDecimal::parse(&s).ok_or_else(|| broken(format!("decfloat={s}")))?;
                    crate::value::ops::decfloat_of(&bd)
                }
            }
            _ => return Err(broken(format!("type={t}"))),
        })
    }

    /// `DataReader.readChar` repeated `n` times: the characters of `Data.writeStringWithoutLength` (one to three
    /// bytes per UTF-16 code unit).
    fn read_data_chars(&mut self, n: i64) -> R<String> {
        let mut units: Vec<u16> = Vec::with_capacity(n.min(1 << 20) as usize);
        for _ in 0..n {
            let x = self.read_byte()? as u8 as u16;
            let c = if x < 0x80 {
                x
            } else if x >= 0xe0 {
                let b1 = self.read_byte()? as u8 as u16;
                let b2 = self.read_byte()? as u8 as u16;
                ((x & 0xf) << 12) + ((b1 & 0x3f) << 6) + (b2 & 0x3f)
            } else {
                let b1 = self.read_byte()? as u8 as u16;
                ((x & 0x1f) << 6) + (b1 & 0x3f)
            };
            units.push(c);
        }
        Ok(String::from_utf16_lossy(&units))
    }
}

/// The writing half of a `Transfer`: an answer built in memory, sent with one write when complete.
pub struct TransferOut {
    pub buf: Vec<u8>,
    pub version: i32,
}

impl TransferOut {
    pub fn new(version: i32) -> Self {
        TransferOut { buf: Vec::new(), version }
    }

    pub fn write_byte(&mut self, x: i8) -> &mut Self {
        self.buf.push(x as u8);
        self
    }

    pub fn write_boolean(&mut self, x: bool) -> &mut Self {
        self.write_byte(x as i8)
    }

    pub fn write_short(&mut self, x: i16) -> &mut Self {
        self.buf.extend_from_slice(&x.to_be_bytes());
        self
    }

    pub fn write_int(&mut self, x: i32) -> &mut Self {
        self.buf.extend_from_slice(&x.to_be_bytes());
        self
    }

    pub fn write_long(&mut self, x: i64) -> &mut Self {
        self.buf.extend_from_slice(&x.to_be_bytes());
        self
    }

    pub fn write_double(&mut self, x: f64) -> &mut Self {
        // DataOutputStream.writeDouble: doubleToLongBits (one canonical NaN)
        let bits = if x.is_nan() { 0x7ff8_0000_0000_0000u64 } else { x.to_bits() };
        self.write_long(bits as i64)
    }

    pub fn write_float(&mut self, x: f32) -> &mut Self {
        let bits = if x.is_nan() { 0x7fc0_0000u32 } else { x.to_bits() };
        self.write_int(bits as i32)
    }

    /// `writeString`: the length in UTF-16 code units (-1 for `null`), then `writeChars`.
    pub fn write_string(&mut self, s: Option<&str>) -> &mut Self {
        match s {
            None => self.write_int(-1),
            Some(s) => {
                let units: Vec<u16> = s.encode_utf16().collect();
                self.write_int(units.len() as i32);
                for u in units {
                    self.buf.extend_from_slice(&u.to_be_bytes());
                }
                self
            }
        }
    }

    pub fn write_str(&mut self, s: &str) -> &mut Self {
        self.write_string(Some(s))
    }

    /// `writeBytes(byte[])`: a length (-1 for `null`), then the bytes.
    pub fn write_bytes(&mut self, b: Option<&[u8]>) -> &mut Self {
        match b {
            None => self.write_int(-1),
            Some(b) => {
                self.write_int(b.len() as i32);
                self.buf.extend_from_slice(b);
                self
            }
        }
    }

    /// `writeBytes(buff, off, len)`: the bytes alone.
    pub fn write_raw(&mut self, b: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(b);
        self
    }

    /// `writeRowCount`.
    pub fn write_row_count(&mut self, n: i64) -> &mut Self {
        if self.version >= TCP_PROTOCOL_VERSION_20 {
            self.write_long(n)
        } else {
            self.write_int(if n < i32::MAX as i64 { n as i32 } else { i32::MAX })
        }
    }

    fn write_byte_precision_with_default(&mut self, precision: i64) {
        self.write_byte(if precision >= 0 { precision as i8 } else { -1 });
    }

    fn write_byte_scale_with_default(&mut self, scale: i32) {
        self.write_byte(if scale >= 0 { scale as i8 } else { -1 });
    }

    /// `writeTypeInfo`.
    pub fn write_type_info(&mut self, t: &TypeInfo) -> R<()> {
        let value_type = t.value_type;
        if self.version < TCP_PROTOCOL_VERSION_20 {
            let v = match value_type {
                vt::BINARY => vt::VARBINARY,
                vt::DECFLOAT => vt::NUMERIC,
                v => v,
            };
            self.write_int(type_info_code(v)).write_long(t.get_precision()).write_int(t.get_scale());
            return Ok(());
        }
        self.write_int(type_info_code(value_type));
        use vt::*;
        match value_type {
            UNKNOWN
            | vt::NULL
            | vt::BOOLEAN
            | vt::TINYINT
            | vt::SMALLINT
            | vt::INTEGER
            | vt::BIGINT
            | vt::DATE
            | vt::UUID => {}
            vt::CHAR
            | vt::VARCHAR
            | vt::VARCHAR_IGNORECASE
            | vt::BINARY
            | vt::VARBINARY
            | vt::DECFLOAT
            | vt::JAVA_OBJECT
            | vt::JSON => {
                self.write_int(t.declared_precision() as i32);
            }
            vt::CLOB | vt::BLOB => {
                self.write_long(t.declared_precision());
            }
            vt::NUMERIC => {
                self.write_int(t.declared_precision() as i32).write_int(t.scale);
                self.write_boolean(t.ext.is_some());
            }
            vt::REAL
            | vt::DOUBLE
            | INTERVAL_YEAR
            | INTERVAL_MONTH
            | INTERVAL_DAY
            | INTERVAL_HOUR
            | INTERVAL_MINUTE
            | INTERVAL_YEAR_TO_MONTH
            | INTERVAL_DAY_TO_HOUR
            | INTERVAL_DAY_TO_MINUTE
            | INTERVAL_HOUR_TO_MINUTE => self.write_byte_precision_with_default(t.declared_precision()),
            vt::TIME | vt::TIME_TZ | vt::TIMESTAMP | vt::TIMESTAMP_TZ => self.write_byte_scale_with_default(t.scale),
            INTERVAL_SECOND | INTERVAL_DAY_TO_SECOND | INTERVAL_HOUR_TO_SECOND | INTERVAL_MINUTE_TO_SECOND => {
                self.write_byte_precision_with_default(t.declared_precision());
                self.write_byte_scale_with_default(t.scale);
            }
            vt::ENUM => match &t.ext {
                Some(ExtTypeInfo::Enum(e)) => {
                    self.write_int(e.len() as i32);
                    for s in e.iter() {
                        self.write_str(s);
                    }
                }
                _ => {
                    self.write_int(0);
                }
            },
            vt::GEOMETRY => match &t.ext {
                Some(ExtTypeInfo::Geometry { type_, srid }) => match (type_, srid) {
                    (0, None) => {
                        self.write_byte(0);
                    }
                    (0, Some(s)) => {
                        self.write_byte(2).write_int(*s);
                    }
                    (t, None) => {
                        self.write_byte(1).write_short(*t as i16);
                    }
                    (t, Some(s)) => {
                        self.write_byte(3).write_short(*t as i16).write_int(*s);
                    }
                },
                _ => {
                    self.write_byte(0);
                }
            },
            vt::ARRAY => {
                self.write_int(t.declared_precision() as i32);
                let element = match &t.ext {
                    Some(ExtTypeInfo::Array(e)) => (**e).clone(),
                    _ => TypeInfo::UNKNOWN,
                };
                self.write_type_info(&element)?;
            }
            vt::ROW => {
                let fields = match &t.ext {
                    Some(ExtTypeInfo::Row(f)) => f.clone(),
                    _ => Vec::new(),
                };
                self.write_int(fields.len() as i32);
                for (name, ft) in &fields {
                    self.write_str(name);
                    self.write_type_info(ft)?;
                }
            }
            _ => return Err(DbException::unsupported(&format!("value type {value_type}"))),
        }
        Ok(())
    }

    /// `writeValue`. A LOB in the database is sent as a fetch-on-demand reference (`LOB_READ` reads it), one in
    /// memory inline.
    pub fn write_value(&mut self, v: &Value, lob_mac_salt: &[u8]) -> R<()> {
        let v20 = self.version >= TCP_PROTOCOL_VERSION_20;
        match v {
            Value::Null => {
                self.write_int(NULL);
            }
            Value::Binary(b) => {
                self.write_int(if v20 { BINARY } else { VARBINARY }).write_bytes(Some(b));
            }
            Value::Varbinary(b) => {
                self.write_int(VARBINARY).write_bytes(Some(b));
            }
            Value::JavaObject(b) => {
                self.write_int(JAVA_OBJECT).write_bytes(Some(b));
            }
            Value::Uuid { high, low } => {
                self.write_int(UUID).write_long(*high).write_long(*low);
            }
            Value::Boolean(b) => {
                self.write_int(BOOLEAN).write_boolean(*b);
            }
            Value::Tinyint(x) => {
                self.write_int(TINYINT).write_byte(*x);
            }
            Value::Time(n) => {
                self.write_int(TIME).write_long(*n);
            }
            Value::TimeTz { nanos, offset_seconds } => {
                self.write_int(TIME_TZ).write_long(*nanos).write_int(*offset_seconds);
            }
            Value::Date(d) => {
                self.write_int(DATE).write_long(*d);
            }
            Value::Timestamp { date_value, time_nanos } => {
                self.write_int(TIMESTAMP).write_long(*date_value).write_long(*time_nanos);
            }
            Value::TimestampTz { date_value, time_nanos, offset_seconds } => {
                let o = if self.version >= TCP_PROTOCOL_VERSION_19 { *offset_seconds } else { offset_seconds / 60 };
                self.write_int(TIMESTAMP_TZ).write_long(*date_value).write_long(*time_nanos).write_int(o);
            }
            Value::Decfloat { unscaled, scale, special } if v20 => {
                let s = match special {
                    -3 => "-Infinity".to_string(),
                    -2 => "Infinity".to_string(),
                    -1 => "NaN".to_string(),
                    _ => BigDecimal::from_unscaled_bytes(unscaled, *scale).to_java_string(),
                };
                self.write_int(DECFLOAT).write_str(&s);
            }
            Value::Decfloat { unscaled, scale, .. } => {
                let s = BigDecimal::from_unscaled_bytes(unscaled, *scale).to_plain_string();
                self.write_int(NUMERIC).write_str(&s);
            }
            Value::Numeric { unscaled, scale } => {
                let s = BigDecimal::from_unscaled_bytes(unscaled, *scale).to_plain_string();
                self.write_int(NUMERIC).write_str(&s);
            }
            Value::Double(d) => {
                self.write_int(DOUBLE).write_double(*d);
            }
            Value::Real(f) => {
                self.write_int(REAL).write_float(*f);
            }
            Value::Integer(i) => {
                self.write_int(INTEGER).write_int(*i);
            }
            Value::Bigint(i) => {
                self.write_int(BIGINT).write_long(*i);
            }
            Value::Smallint(s) => {
                self.write_int(SMALLINT);
                if v20 {
                    self.write_short(*s);
                } else {
                    self.write_int(*s as i32);
                }
            }
            Value::Varchar(s) => {
                self.write_int(VARCHAR).write_str(s);
            }
            Value::VarcharIgnorecase(s) => {
                self.write_int(VARCHAR_IGNORECASE).write_str(s);
            }
            Value::Char(s) => {
                self.write_int(CHAR).write_str(s);
            }
            Value::Blob { data, octet_length } => {
                self.write_int(BLOB);
                match data {
                    LobData::Database { table_id, lob_id } => {
                        self.write_long(-1).write_int(*table_id).write_long(*lob_id);
                        self.write_bytes(Some(&lob_mac(lob_mac_salt, *lob_id))).write_long(*octet_length);
                    }
                    LobData::Small(b) => {
                        self.write_long(b.len() as i64).write_raw(b).write_int(LOB_MAGIC);
                    }
                }
            }
            Value::Clob { data, octet_length, char_length } => {
                self.write_int(CLOB);
                match data {
                    LobData::Database { table_id, lob_id } => {
                        self.write_long(-1).write_int(*table_id).write_long(*lob_id);
                        self.write_bytes(Some(&lob_mac(lob_mac_salt, *lob_id)));
                        if v20 {
                            self.write_long(*octet_length);
                        }
                        self.write_long(*char_length);
                    }
                    LobData::Small(b) => {
                        let s = String::from_utf8_lossy(b);
                        let units: Vec<u16> = s.encode_utf16().collect();
                        self.write_long(units.len() as i64);
                        self.write_data_chars(&units);
                        self.write_int(LOB_MAGIC);
                    }
                }
            }
            Value::Array(list) => {
                self.write_int(ARRAY).write_int(list.len() as i32);
                for x in list {
                    self.write_value(x, lob_mac_salt)?;
                }
            }
            Value::Row(list) => {
                self.write_int(if self.version >= TCP_PROTOCOL_VERSION_18 { ROW } else { ARRAY });
                self.write_int(list.len() as i32);
                for x in list {
                    self.write_value(x, lob_mac_salt)?;
                }
            }
            Value::Enum { ordinal, .. } => {
                self.write_int(ENUM).write_int(*ordinal);
                if !v20 {
                    self.write_str(&v.get_string().unwrap_or_default());
                }
            }
            Value::Geometry(b) => {
                self.write_int(GEOMETRY).write_bytes(Some(b));
            }
            Value::Interval { qualifier, negative, leading, remaining } => {
                if self.version >= TCP_PROTOCOL_VERSION_18 {
                    let ordinal = if *negative { !*qualifier } else { *qualifier };
                    self.write_int(INTERVAL).write_byte(ordinal as i8).write_long(*leading);
                    if *qualifier >= 5 {
                        self.write_long(*remaining);
                    }
                } else {
                    let s = crate::value::ops::string_of(v)?;
                    self.write_int(VARCHAR).write_str(&s);
                }
            }
            Value::Json(b) => {
                self.write_int(JSON).write_bytes(Some(b));
            }
        }
        Ok(())
    }

    /// `Data.writeStringWithoutLength`: each UTF-16 code unit in one to three bytes.
    fn write_data_chars(&mut self, units: &[u16]) {
        for &c in units {
            if c < 0x80 {
                self.buf.push(c as u8);
            } else if c >= 0x800 {
                self.buf.push((0xe0 | (c >> 12)) as u8);
                self.buf.push((0x80 | ((c >> 6) & 0x3f)) as u8);
                self.buf.push((0x80 | (c & 0x3f)) as u8);
            } else {
                self.buf.push((0xc0 | (c >> 6)) as u8);
                self.buf.push((0x80 | (c & 0x3f)) as u8);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(v: Value, version: i32) -> (Vec<u8>, Value) {
        let mut out = TransferOut::new(version);
        out.write_value(&v, &[0u8; 16]).unwrap();
        let bytes = out.buf.clone();
        let mut input = TransferIn::new(&bytes[..]);
        input.version = version;
        let v = input.read_value(None).unwrap();
        (bytes, v)
    }

    #[test]
    fn strings_are_utf16_code_units_after_their_length() {
        let mut out = TransferOut::new(21);
        out.write_str("a\u{e9}\u{1f600}").write_string(None);
        // DataOutputStream.writeInt(4) + writeChars: a surrogate pair counts two
        assert_eq!(out.buf, [0, 0, 0, 4, 0, 0x61, 0, 0xe9, 0xd8, 0x3d, 0xde, 0, 0xff, 0xff, 0xff, 0xff]);
        let mut input = TransferIn::new(&out.buf[..]);
        assert_eq!(input.read_string().unwrap().as_deref(), Some("a\u{e9}\u{1f600}"));
        assert_eq!(input.read_string().unwrap(), None);
    }

    #[test]
    fn values_round_trip() {
        for v in [
            Value::Null,
            Value::Boolean(true),
            Value::Tinyint(-3),
            Value::Smallint(-300),
            Value::Integer(7),
            Value::Bigint(-1),
            Value::Double(1.5),
            Value::Real(0.25),
            Value::Date(2001 << 9 | 2 << 5 | 3),
            Value::Timestamp { date_value: 5, time_nanos: 6 },
            Value::TimestampTz { date_value: 5, time_nanos: 6, offset_seconds: 7200 },
            Value::Varchar("x\u{4e2d}".into()),
            Value::Varbinary(vec![1, 2]),
            Value::Binary(vec![3]),
            Value::Uuid { high: 1, low: -2 },
            Value::Interval { qualifier: 7, negative: true, leading: 1, remaining: 2 },
            Value::Interval { qualifier: 0, negative: false, leading: 3, remaining: 0 },
            Value::Array(vec![Value::Integer(1), Value::Null]),
            Value::Row(vec![Value::Varchar("a".into())]),
            Value::Blob { data: LobData::Small(vec![9, 8, 7]), octet_length: 3 },
        ] {
            assert_eq!(round_trip(v.clone(), 21).1, v);
        }
    }

    #[test]
    fn numeric_is_its_plain_string() {
        let bd = BigDecimal::parse("1.50").unwrap();
        let v = Value::Numeric { unscaled: bd.unscaled_bytes(), scale: bd.scale };
        let (bytes, back) = round_trip(v.clone(), 21);
        assert_eq!(&bytes[..4], &[0, 0, 0, 6]);
        assert_eq!(&bytes[4..], &[0, 0, 0, 4, 0, b'1', 0, b'.', 0, b'5', 0, b'0']);
        assert_eq!(back, v);
    }

    #[test]
    fn inline_clob_counts_utf16_units_and_writes_data_chars() {
        let s = "\u{e9}\u{4e2d}a";
        let v = Value::Clob { data: LobData::Small(s.as_bytes().to_vec()), octet_length: 6, char_length: 3 };
        let (bytes, back) = round_trip(v.clone(), 21);
        assert_eq!(bytes, [0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0, 3, 0xc3, 0xa9, 0xe4, 0xb8, 0xad, 0x61, 0, 0, 0x12, 0x34]);
        assert_eq!(back, v);
    }

    #[test]
    fn type_info_of_protocol_20() {
        let mut out = TransferOut::new(21);
        out.write_type_info(&TypeInfo::get(vt::NUMERIC, 10, 2, Some(ExtTypeInfo::Decimal))).unwrap();
        out.write_type_info(&TypeInfo::get(vt::TIMESTAMP, -1, 6, None)).unwrap();
        out.write_type_info(&TypeInfo::get(vt::VARCHAR, 255, -1, None)).unwrap();
        assert_eq!(out.buf, [0, 0, 0, 6, 0, 0, 0, 10, 0, 0, 0, 2, 1, 0, 0, 0, 11, 6, 0, 0, 0, 13, 0, 0, 0, 255]);
        let mut input = TransferIn::new(&out.buf[..]);
        input.version = 21;
        assert_eq!(input.read_type_info().unwrap().value_type, vt::NUMERIC);
        assert_eq!(input.read_type_info().unwrap().scale, 6);
        assert_eq!(input.read_type_info().unwrap().precision, 255);
    }
}
