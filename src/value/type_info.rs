//! `org.h2.value.TypeInfo` and the type constants of `org.h2.value.Value`: a data type with its declared
//! parameters (`-1` where the declaration leaves a parameter to its default).

/// `Value` type constants.
pub mod vt {
    pub const UNKNOWN: i32 = -1;
    pub const NULL: i32 = 0;
    pub const CHAR: i32 = 1;
    pub const VARCHAR: i32 = 2;
    pub const CLOB: i32 = 3;
    pub const VARCHAR_IGNORECASE: i32 = 4;
    pub const BINARY: i32 = 5;
    pub const VARBINARY: i32 = 6;
    pub const BLOB: i32 = 7;
    pub const BOOLEAN: i32 = 8;
    pub const TINYINT: i32 = 9;
    pub const SMALLINT: i32 = 10;
    pub const INTEGER: i32 = 11;
    pub const BIGINT: i32 = 12;
    pub const NUMERIC: i32 = 13;
    pub const REAL: i32 = 14;
    pub const DOUBLE: i32 = 15;
    pub const DECFLOAT: i32 = 16;
    pub const DATE: i32 = 17;
    pub const TIME: i32 = 18;
    pub const TIME_TZ: i32 = 19;
    pub const TIMESTAMP: i32 = 20;
    pub const TIMESTAMP_TZ: i32 = 21;
    pub const INTERVAL_YEAR: i32 = 22;
    pub const INTERVAL_MONTH: i32 = 23;
    pub const INTERVAL_DAY: i32 = 24;
    pub const INTERVAL_HOUR: i32 = 25;
    pub const INTERVAL_MINUTE: i32 = 26;
    pub const INTERVAL_SECOND: i32 = 27;
    pub const INTERVAL_YEAR_TO_MONTH: i32 = 28;
    pub const INTERVAL_DAY_TO_HOUR: i32 = 29;
    pub const INTERVAL_DAY_TO_MINUTE: i32 = 30;
    pub const INTERVAL_DAY_TO_SECOND: i32 = 31;
    pub const INTERVAL_HOUR_TO_MINUTE: i32 = 32;
    pub const INTERVAL_HOUR_TO_SECOND: i32 = 33;
    pub const INTERVAL_MINUTE_TO_SECOND: i32 = 34;
    pub const JAVA_OBJECT: i32 = 35;
    pub const ENUM: i32 = 36;
    pub const GEOMETRY: i32 = 37;
    pub const JSON: i32 = 38;
    pub const UUID: i32 = 39;
    pub const ARRAY: i32 = 40;
    pub const ROW: i32 = 41;
    pub const TYPE_COUNT: i32 = 42;
}

/// `Constants.MAX_STRING_LENGTH`.
pub const MAX_STRING_LENGTH: i64 = 1_000_000_000;
/// `Constants.MAX_NUMERIC_PRECISION`.
pub const MAX_NUMERIC_PRECISION: i64 = 100_000;
/// `Constants.MAX_ARRAY_CARDINALITY`.
pub const MAX_ARRAY_CARDINALITY: i64 = 65_536;
/// `ValueNumeric.MAXIMUM_SCALE`.
pub const NUMERIC_MAXIMUM_SCALE: i32 = 100_000;
/// `ValueTime.MAXIMUM_SCALE` / `ValueTimestamp.MAXIMUM_SCALE`.
pub const DATETIME_MAXIMUM_SCALE: i32 = 9;
/// `ValueTime.DEFAULT_SCALE`.
pub const TIME_DEFAULT_SCALE: i32 = 0;
/// `ValueTimestamp.DEFAULT_SCALE`.
pub const TIMESTAMP_DEFAULT_SCALE: i32 = 6;

const NAMES: [&str; 43] = [
    "UNKNOWN",
    "NULL",
    "CHARACTER",
    "CHARACTER VARYING",
    "CHARACTER LARGE OBJECT",
    "VARCHAR_IGNORECASE",
    "BINARY",
    "BINARY VARYING",
    "BINARY LARGE OBJECT",
    "BOOLEAN",
    "TINYINT",
    "SMALLINT",
    "INTEGER",
    "BIGINT",
    "NUMERIC",
    "REAL",
    "DOUBLE PRECISION",
    "DECFLOAT",
    "DATE",
    "TIME",
    "TIME WITH TIME ZONE",
    "TIMESTAMP",
    "TIMESTAMP WITH TIME ZONE",
    "INTERVAL YEAR",
    "INTERVAL MONTH",
    "INTERVAL DAY",
    "INTERVAL HOUR",
    "INTERVAL MINUTE",
    "INTERVAL SECOND",
    "INTERVAL YEAR TO MONTH",
    "INTERVAL DAY TO HOUR",
    "INTERVAL DAY TO MINUTE",
    "INTERVAL DAY TO SECOND",
    "INTERVAL HOUR TO MINUTE",
    "INTERVAL HOUR TO SECOND",
    "INTERVAL MINUTE TO SECOND",
    "JAVA_OBJECT",
    "ENUM",
    "GEOMETRY",
    "JSON",
    "UUID",
    "ARRAY",
    "ROW",
];

/// `Value.getTypeName(valueType)`.
pub fn type_name(value_type: i32) -> &'static str {
    NAMES.get((value_type + 1) as usize).copied().unwrap_or("UNKNOWN")
}

/// `new ExtTypeInfoEnum(enumerators).getType()`: checks the enumerators (none empty after trimming, no two
/// equal ignoring case and surrounding spaces); the precision is the longest one's length.
pub fn enum_type(enumerators: Vec<String>) -> Result<TypeInfo, crate::message::DbException> {
    use crate::message::{self, DbException};
    if enumerators.is_empty() {
        return Err(DbException::get(message::ENUM_EMPTY, &[]));
    }
    let mut cleaned: Vec<String> = Vec::with_capacity(enumerators.len());
    for e in &enumerators {
        let l = enum_sanitize(e)?;
        if l.is_empty() {
            return Err(DbException::get(message::ENUM_EMPTY, &[]));
        }
        if cleaned.contains(&l) {
            let mut b = String::from("(");
            for (i, x) in enumerators.iter().enumerate() {
                if i > 0 {
                    b.push_str(", ");
                }
                crate::util::string_utils::quote_string_sql(&mut b, x);
            }
            b.push(')');
            return Err(DbException::get(message::ENUM_DUPLICATE, &[&b]));
        }
        cleaned.push(l);
    }
    let precision = enumerators.iter().map(|e| e.encode_utf16().count()).max().unwrap_or(0) as i64;
    Ok(TypeInfo::get(vt::ENUM, precision, 0, Some(ExtTypeInfo::Enum(std::sync::Arc::new(enumerators)))))
}

/// `ExtTypeInfoEnum.sanitize(label)`: trimmed and upper-cased.
pub fn enum_sanitize(label: &str) -> Result<String, crate::message::DbException> {
    if label.encode_utf16().count() > 1_000_000_000 {
        return Err(crate::message::DbException::get(crate::message::VALUE_TOO_LONG_2, &["ENUM", label]));
    }
    Ok(crate::util::string_utils::to_upper_english(label.trim_matches(|c: char| c <= ' ')))
}

/// `ExtTypeInfoGeometry.toSQL(builder, type, srid)`: `(type[, srid])`, empty for an unconstrained geometry.
pub fn geometry_ext_sql(type_: i32, srid: Option<i32>) -> String {
    if type_ == 0 && srid.is_none() {
        return String::new();
    }
    let mut b = String::from("(");
    if type_ == 0 {
        b.push_str("GEOMETRY");
    } else {
        b.push_str(&crate::util::geometry::format_geometry_type(type_));
    }
    if let Some(s) = srid {
        b.push_str(&format!(", {s}"));
    }
    b.push(')');
    b
}

/// `ExtTypeInfo`: the parts of the extended type information the ported types use.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ExtTypeInfo {
    /// `ExtTypeInfoNumeric.DECIMAL`: a NUMERIC declared as DECIMAL.
    Decimal,
    /// `ExtTypeInfoNumeric` on REAL/DOUBLE: declared as FLOAT.
    Float,
    /// `ExtTypeInfoEnum`: the enumerators (shared with the values of the type).
    Enum(std::sync::Arc<Vec<String>>),
    /// An ARRAY's element type.
    Array(Box<TypeInfo>),
    /// `ExtTypeInfoRow`: field names and types.
    Row(Vec<(String, TypeInfo)>),
    /// `ExtTypeInfoGeometry`: the geometry type and dimension system (`type + dimensionSystem * 1000`, 0 for any)
    /// and the SRID, if constrained.
    Geometry { type_: i32, srid: Option<i32> },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TypeInfo {
    pub value_type: i32,
    pub precision: i64,
    pub scale: i32,
    pub ext: Option<ExtTypeInfo>,
}

impl TypeInfo {
    const fn raw(value_type: i32, precision: i64, scale: i32) -> TypeInfo {
        TypeInfo { value_type, precision, scale, ext: None }
    }

    pub const UNKNOWN: TypeInfo = TypeInfo::raw(vt::UNKNOWN, -1, -1);
    pub const NULL: TypeInfo = TypeInfo::raw(vt::NULL, -1, -1);
    pub const CHAR: TypeInfo = TypeInfo::raw(vt::CHAR, -1, -1);
    pub const VARCHAR: TypeInfo = TypeInfo::raw(vt::VARCHAR, -1, -1);
    pub const CLOB: TypeInfo = TypeInfo::raw(vt::CLOB, -1, -1);
    pub const VARBINARY: TypeInfo = TypeInfo::raw(vt::VARBINARY, -1, -1);
    pub const BLOB: TypeInfo = TypeInfo::raw(vt::BLOB, -1, -1);
    pub const BOOLEAN: TypeInfo = TypeInfo::raw(vt::BOOLEAN, -1, -1);
    pub const TINYINT: TypeInfo = TypeInfo::raw(vt::TINYINT, -1, -1);
    pub const SMALLINT: TypeInfo = TypeInfo::raw(vt::SMALLINT, -1, -1);
    pub const INTEGER: TypeInfo = TypeInfo::raw(vt::INTEGER, -1, -1);
    pub const BIGINT: TypeInfo = TypeInfo::raw(vt::BIGINT, -1, -1);
    pub const DOUBLE: TypeInfo = TypeInfo::raw(vt::DOUBLE, -1, -1);
    pub const REAL: TypeInfo = TypeInfo::raw(vt::REAL, -1, -1);
    pub const DATE: TypeInfo = TypeInfo::raw(vt::DATE, -1, -1);
    pub const UUID: TypeInfo = TypeInfo::raw(vt::UUID, -1, -1);
    pub const TIMESTAMP: TypeInfo = TypeInfo::raw(vt::TIMESTAMP, -1, DATETIME_MAXIMUM_SCALE);
    pub const TIMESTAMP_TZ: TypeInfo = TypeInfo::raw(vt::TIMESTAMP_TZ, -1, DATETIME_MAXIMUM_SCALE);
    pub const TIME: TypeInfo = TypeInfo::raw(vt::TIME, -1, DATETIME_MAXIMUM_SCALE);
    pub const NUMERIC_BIGINT: TypeInfo = TypeInfo::raw(vt::NUMERIC, 19, 0);
    pub const NUMERIC_FLOATING_POINT: TypeInfo =
        TypeInfo::raw(vt::NUMERIC, MAX_NUMERIC_PRECISION, (MAX_NUMERIC_PRECISION / 2) as i32);

    /// `TypeInfo.getTypeInfo(type)`: the type with maximum parameters.
    pub fn of(value_type: i32) -> TypeInfo {
        match value_type {
            vt::CHAR => TypeInfo::CHAR,
            vt::BINARY => TypeInfo::raw(vt::BINARY, -1, -1),
            vt::NUMERIC => TypeInfo::NUMERIC_FLOATING_POINT,
            vt::TIME | vt::TIME_TZ | vt::TIMESTAMP | vt::TIMESTAMP_TZ => {
                TypeInfo::raw(value_type, -1, DATETIME_MAXIMUM_SCALE)
            }
            t if (vt::INTERVAL_YEAR..=vt::INTERVAL_MINUTE_TO_SECOND).contains(&t) => {
                let has_seconds = matches!(t - vt::INTERVAL_YEAR, 5 | 9 | 11 | 12);
                TypeInfo::raw(t, 18, if has_seconds { 9 } else { -1 })
            }
            t if (vt::NULL..vt::TYPE_COUNT).contains(&t) => TypeInfo::raw(t, -1, -1),
            _ => TypeInfo::NULL,
        }
    }

    /// `TypeInfo.getTypeInfo(type)` as upstream throws for `UNKNOWN` (`UNKNOWN_DATA_TYPE_1`, `?`); every other
    /// value is [`TypeInfo::of`].
    pub fn get_type_info(value_type: i32) -> Result<TypeInfo, crate::message::DbException> {
        if value_type == vt::UNKNOWN {
            return Err(crate::message::DbException::get(crate::message::UNKNOWN_DATA_TYPE_1, &["?"]));
        }
        Ok(TypeInfo::of(value_type))
    }

    /// `TypeInfo.getTypeInfo(type, precision, scale, extTypeInfo)`.
    pub fn get(value_type: i32, mut precision: i64, mut scale: i32, ext: Option<ExtTypeInfo>) -> TypeInfo {
        use vt::*;
        match value_type {
            NULL | BOOLEAN | TINYINT | SMALLINT | INTEGER | BIGINT | DATE | UUID => TypeInfo::of(value_type),
            UNKNOWN => TypeInfo::UNKNOWN,
            CHAR | BINARY | JAVA_OBJECT | JSON => {
                if precision < 1 {
                    return TypeInfo::of(value_type);
                }
                TypeInfo::raw(value_type, precision.min(MAX_STRING_LENGTH), -1)
            }
            VARCHAR | VARCHAR_IGNORECASE | VARBINARY => {
                if precision < 1 || precision >= MAX_STRING_LENGTH {
                    if precision != 0 {
                        return TypeInfo::of(value_type);
                    }
                    precision = 1;
                }
                TypeInfo::raw(value_type, precision, -1)
            }
            CLOB | BLOB => {
                if precision < 1 {
                    return TypeInfo::of(value_type);
                }
                TypeInfo::raw(value_type, precision, -1)
            }
            NUMERIC => {
                if precision < 1 {
                    precision = -1;
                } else if precision > MAX_NUMERIC_PRECISION {
                    precision = MAX_NUMERIC_PRECISION;
                }
                if scale < 0 {
                    scale = -1;
                } else if scale > NUMERIC_MAXIMUM_SCALE {
                    scale = NUMERIC_MAXIMUM_SCALE;
                }
                TypeInfo { value_type, precision, scale, ext: ext.filter(|e| *e == ExtTypeInfo::Decimal) }
            }
            REAL => {
                if (1..=24).contains(&precision) {
                    return TypeInfo { value_type, precision, scale: -1, ext };
                }
                TypeInfo::REAL
            }
            DOUBLE => {
                if precision == 0 || (25..=53).contains(&precision) {
                    return TypeInfo { value_type, precision, scale: -1, ext };
                }
                TypeInfo::DOUBLE
            }
            DECFLOAT => {
                if precision < 1 {
                    precision = -1;
                } else if precision >= MAX_NUMERIC_PRECISION {
                    return TypeInfo::of(DECFLOAT);
                }
                TypeInfo::raw(DECFLOAT, precision, -1)
            }
            TIME | TIME_TZ | TIMESTAMP | TIMESTAMP_TZ => {
                if scale < 0 {
                    scale = -1;
                } else if scale >= DATETIME_MAXIMUM_SCALE {
                    return TypeInfo::of(value_type);
                }
                TypeInfo::raw(value_type, -1, scale)
            }
            t if (INTERVAL_YEAR..=INTERVAL_MINUTE_TO_SECOND).contains(&t) => {
                let has_seconds = matches!(t - INTERVAL_YEAR, 5 | 9 | 11 | 12);
                if precision < 1 {
                    precision = -1;
                } else if precision > 18 {
                    precision = 18;
                }
                if !has_seconds {
                    return TypeInfo::raw(t, precision, -1);
                }
                if scale < 0 {
                    scale = -1;
                } else if scale > 9 {
                    scale = 9;
                }
                TypeInfo::raw(t, precision, scale)
            }
            // ExtTypeInfoEnum.getType: the longest enumerator's length
            ENUM => {
                let precision = match &ext {
                    Some(ExtTypeInfo::Enum(e)) => e.iter().map(|x| x.encode_utf16().count()).max().unwrap_or(0) as i64,
                    _ => -1,
                };
                TypeInfo { value_type, precision, scale: if precision >= 0 { 0 } else { -1 }, ext }
            }
            GEOMETRY | ROW => TypeInfo { value_type, precision: -1, scale: -1, ext },
            ARRAY => {
                if precision < 0 || precision >= MAX_ARRAY_CARDINALITY {
                    precision = -1;
                }
                TypeInfo { value_type, precision, scale: -1, ext }
            }
            _ => TypeInfo::NULL,
        }
    }

    /// `getPrecision()`: the effective precision.
    pub fn get_precision(&self) -> i64 {
        use vt::*;
        let p = self.precision;
        match self.value_type {
            UNKNOWN => -1,
            NULL => 1,
            CHAR | BINARY => {
                if p >= 0 {
                    p
                } else {
                    1
                }
            }
            VARCHAR | VARCHAR_IGNORECASE | VARBINARY | JAVA_OBJECT | ENUM | GEOMETRY | JSON => {
                if p >= 0 {
                    p
                } else {
                    MAX_STRING_LENGTH
                }
            }
            CLOB | BLOB => {
                if p >= 0 {
                    p
                } else {
                    i64::MAX
                }
            }
            BOOLEAN => 1,
            TINYINT => 8,
            SMALLINT => 16,
            INTEGER => 32,
            BIGINT => 64,
            NUMERIC | DECFLOAT => {
                if p >= 0 {
                    p
                } else {
                    MAX_NUMERIC_PRECISION
                }
            }
            REAL => 24,
            DOUBLE => 53,
            DATE => 10,
            TIME => {
                let s = self.get_scale();
                if s == 0 { 8 } else { 9 + s as i64 }
            }
            TIME_TZ => {
                let s = self.get_scale();
                if s == 0 { 14 } else { 15 + s as i64 }
            }
            TIMESTAMP => {
                let s = self.get_scale();
                if s == 0 { 19 } else { 20 + s as i64 }
            }
            TIMESTAMP_TZ => {
                let s = self.get_scale();
                if s == 0 { 25 } else { 26 + s as i64 }
            }
            t if (INTERVAL_YEAR..=INTERVAL_MINUTE_TO_SECOND).contains(&t) => {
                if p >= 0 {
                    p
                } else {
                    2
                }
            }
            ROW => i32::MAX as i64,
            UUID => 16,
            ARRAY => {
                if p >= 0 {
                    p
                } else {
                    MAX_ARRAY_CARDINALITY
                }
            }
            _ => p,
        }
    }

    /// `getDisplaySize()`: the display size in characters (`ResultSetMetaData.getColumnDisplaySize`).
    pub fn display_size(&self) -> i32 {
        use vt::*;
        let p = self.precision;
        let int = |v: i64| v as i32;
        match self.value_type {
            NULL => 4,
            CHAR => {
                if p >= 0 {
                    int(p)
                } else {
                    1
                }
            }
            VARCHAR | VARCHAR_IGNORECASE | JSON => {
                if p >= 0 {
                    int(p)
                } else {
                    int(MAX_STRING_LENGTH)
                }
            }
            CLOB => {
                if (0..=i32::MAX as i64).contains(&p) {
                    int(p)
                } else {
                    i32::MAX
                }
            }
            BINARY => {
                if p >= 0 {
                    int(p) * 2
                } else {
                    2
                }
            }
            VARBINARY | JAVA_OBJECT => {
                if p >= 0 {
                    int(p) * 2
                } else {
                    int(MAX_STRING_LENGTH) * 2
                }
            }
            BLOB => {
                if (0..=i32::MAX as i64 / 2).contains(&p) {
                    int(p) * 2
                } else {
                    i32::MAX
                }
            }
            BOOLEAN => 5,
            TINYINT => 4,
            SMALLINT => 6,
            INTEGER => 11,
            BIGINT => 20,
            NUMERIC => {
                if p >= 0 {
                    int(p) + 2
                } else {
                    int(MAX_NUMERIC_PRECISION) + 2
                }
            }
            REAL => 15,
            DOUBLE => 24,
            DECFLOAT => {
                if p >= 0 {
                    int(p) + 12
                } else {
                    int(MAX_NUMERIC_PRECISION) + 12
                }
            }
            DATE => 10,
            TIME | TIME_TZ | TIMESTAMP | TIMESTAMP_TZ => int(self.get_precision()),
            t if (INTERVAL_YEAR..=INTERVAL_MINUTE_TO_SECOND).contains(&t) => crate::value::interval::display_size(
                t,
                if p >= 0 { int(p) } else { crate::value::interval::DEFAULT_PRECISION as i32 },
                if self.scale >= 0 { self.scale } else { crate::value::interval::DEFAULT_SCALE },
            ),
            GEOMETRY | ARRAY | ROW => i32::MAX,
            ENUM => {
                if self.ext.is_some() {
                    int(p)
                } else {
                    int(MAX_STRING_LENGTH)
                }
            }
            UUID => 36,
            _ => -1,
        }
    }

    /// `getDeclaredPrecision()`.
    pub fn declared_precision(&self) -> i64 {
        self.precision
    }

    /// `getScale()`: the effective scale.
    pub fn get_scale(&self) -> i32 {
        use vt::*;
        let s = self.scale;
        match self.value_type {
            UNKNOWN => -1,
            NUMERIC => s.max(0),
            TIME | TIME_TZ => {
                if s >= 0 {
                    s
                } else {
                    TIME_DEFAULT_SCALE
                }
            }
            TIMESTAMP | TIMESTAMP_TZ => {
                if s >= 0 {
                    s
                } else {
                    TIMESTAMP_DEFAULT_SCALE
                }
            }
            t if matches!(t - INTERVAL_YEAR, 5 | 9 | 11 | 12) && t <= INTERVAL_MINUTE_TO_SECOND => {
                if s >= 0 {
                    s
                } else {
                    6
                }
            }
            _ => 0,
        }
    }

    /// `getDecimalPrecision()`.
    pub fn decimal_precision(&self) -> i64 {
        match self.value_type {
            vt::TINYINT => 3,
            vt::SMALLINT => 5,
            vt::INTEGER => 10,
            vt::BIGINT => 19,
            vt::REAL => 7,
            vt::DOUBLE => 17,
            _ => self.get_precision(),
        }
    }

    /// `getSQL(builder, sqlFlags)`.
    pub fn get_sql(&self, b: &mut String) {
        use vt::*;
        match self.value_type {
            CHAR | VARCHAR | CLOB | VARCHAR_IGNORECASE | BINARY | VARBINARY | BLOB | JAVA_OBJECT | JSON => {
                b.push_str(type_name(self.value_type));
                if self.precision >= 0 {
                    b.push_str(&format!("({})", self.precision));
                }
            }
            NUMERIC => {
                b.push_str(if self.ext == Some(ExtTypeInfo::Decimal) { "DECIMAL" } else { "NUMERIC" });
                let wp = self.precision >= 0;
                let ws = self.scale >= 0;
                if wp || ws {
                    b.push('(');
                    b.push_str(&(if wp { self.precision } else { MAX_NUMERIC_PRECISION }).to_string());
                    if ws {
                        b.push_str(&format!(", {}", self.scale));
                    }
                    b.push(')');
                }
            }
            REAL | DOUBLE => {
                if self.precision < 0 {
                    b.push_str(type_name(self.value_type));
                } else {
                    b.push_str("FLOAT");
                    if self.precision > 0 {
                        b.push_str(&format!("({})", self.precision));
                    }
                }
            }
            DECFLOAT => {
                b.push_str("DECFLOAT");
                if self.precision >= 0 {
                    b.push_str(&format!("({})", self.precision));
                }
            }
            TIME | TIME_TZ | TIMESTAMP | TIMESTAMP_TZ => {
                b.push_str(if matches!(self.value_type, TIME | TIME_TZ) { "TIME" } else { "TIMESTAMP" });
                if self.scale >= 0 {
                    b.push_str(&format!("({})", self.scale));
                }
                if matches!(self.value_type, TIME_TZ | TIMESTAMP_TZ) {
                    b.push_str(" WITH TIME ZONE");
                }
            }
            ENUM => {
                b.push_str("ENUM");
                if let Some(ExtTypeInfo::Enum(values)) = &self.ext {
                    b.push('(');
                    for (i, v) in values.iter().enumerate() {
                        if i > 0 {
                            b.push_str(", ");
                        }
                        crate::util::string_utils::quote_string_sql(b, v);
                    }
                    b.push(')');
                }
            }
            // ExtTypeInfoGeometry.toSQL
            GEOMETRY => {
                b.push_str("GEOMETRY");
                if let Some(ExtTypeInfo::Geometry { type_, srid }) = &self.ext {
                    b.push_str(&geometry_ext_sql(*type_, *srid));
                }
            }
            // ExtTypeInfoRow.getSQL
            ROW => {
                b.push_str("ROW");
                if let Some(ExtTypeInfo::Row(fields)) = &self.ext {
                    b.push('(');
                    for (i, (name, t)) in fields.iter().enumerate() {
                        if i > 0 {
                            b.push_str(", ");
                        }
                        crate::util::string_utils::quote_identifier(b, name);
                        b.push(' ');
                        t.get_sql(b);
                    }
                    b.push(')');
                }
            }
            ARRAY => {
                if let Some(ExtTypeInfo::Array(t)) = &self.ext {
                    t.get_sql(b);
                    b.push(' ');
                }
                b.push_str("ARRAY");
                if self.precision >= 0 {
                    b.push_str(&format!("[{}]", self.precision));
                }
            }
            t if (INTERVAL_YEAR..=INTERVAL_MINUTE_TO_SECOND).contains(&t) => {
                b.push_str(&super::interval::type_name(t - INTERVAL_YEAR, self.precision, self.scale, false))
            }
            _ => b.push_str(type_name(self.value_type)),
        }
    }

    pub fn sql(&self) -> String {
        let mut b = String::new();
        self.get_sql(&mut b);
        b
    }

    /// `getDeclaredTypeName()`: the name without parameters (`ResultSetMetaData.getColumnTypeName`).
    pub fn declared_type_name(&self) -> String {
        match self.value_type {
            vt::NUMERIC => if self.ext.is_some() { "DECIMAL" } else { "NUMERIC" }.to_string(),
            vt::REAL | vt::DOUBLE if self.ext.is_some() => "FLOAT".to_string(),
            vt::ENUM | vt::GEOMETRY | vt::ROW => self.sql(),
            vt::ARRAY => match &self.ext {
                Some(ExtTypeInfo::Array(t)) => format!("{} ARRAY", t.sql()),
                _ => "ARRAY".to_string(),
            },
            t => type_name(t).to_string(),
        }
    }

    /// `toDecfloatType()`.
    pub fn to_decfloat_type(&self) -> TypeInfo {
        match self.value_type {
            vt::BOOLEAN | vt::TINYINT | vt::SMALLINT | vt::INTEGER | vt::BIGINT | vt::REAL | vt::DOUBLE => {
                TypeInfo::get(vt::DECFLOAT, self.decimal_precision(), 0, None)
            }
            vt::NUMERIC => TypeInfo::get(vt::DECFLOAT, self.get_precision(), 0, None),
            vt::DECFLOAT => self.clone(),
            _ => TypeInfo::get(vt::DECFLOAT, -1, -1, None),
        }
    }

    /// `toNumericType()`.
    pub fn to_numeric_type(&self) -> TypeInfo {
        match self.value_type {
            vt::BOOLEAN | vt::TINYINT | vt::SMALLINT | vt::INTEGER => {
                TypeInfo::get(vt::NUMERIC, self.decimal_precision(), 0, None)
            }
            vt::BIGINT => TypeInfo::NUMERIC_BIGINT,
            vt::NUMERIC => self.clone(),
            vt::REAL => TypeInfo::get(vt::NUMERIC, 85, 46, None),
            vt::DOUBLE => TypeInfo::get(vt::NUMERIC, 634, 325, None),
            _ => TypeInfo::NUMERIC_FLOATING_POINT,
        }
    }

    /// `TypeInfo.getHigherType(type1, type2)`.
    pub fn higher(a: &TypeInfo, b: &TypeInfo) -> Result<TypeInfo, crate::message::DbException> {
        use crate::message::{DbException, UNKNOWN_DATA_TYPE_1};
        let (mut t1, mut t2) = (a.value_type, b.value_type);
        let (mut type1, mut type2) = (a.clone(), b.clone());
        let data_type;
        if t1 == t2 {
            if t1 == vt::UNKNOWN {
                return Err(DbException::get(UNKNOWN_DATA_TYPE_1, &["?, ?"]));
            }
            data_type = t1;
        } else {
            if t1 < t2 {
                std::mem::swap(&mut t1, &mut t2);
                std::mem::swap(&mut type1, &mut type2);
            }
            if t1 == vt::UNKNOWN {
                if t2 == vt::NULL {
                    return Err(DbException::get(UNKNOWN_DATA_TYPE_1, &["?, NULL"]));
                }
                return Ok(type2);
            } else if t2 == vt::UNKNOWN {
                if t1 == vt::NULL {
                    return Err(DbException::get(UNKNOWN_DATA_TYPE_1, &["NULL, ?"]));
                }
                return Ok(type1);
            }
            if t2 == vt::NULL {
                return Ok(type1);
            }
            data_type = crate::value::ops::higher_order(t1, t2);
        }
        if data_type == vt::ARRAY {
            return TypeInfo::higher_array(&type1, &type2, type1.dimensions(), type2.dimensions());
        }
        if data_type == vt::GEOMETRY {
            return TypeInfo::higher_geometry(&type1, &type2);
        }
        if data_type == vt::ROW {
            return TypeInfo::higher_row(&type1, &type2);
        }
        let precision = match data_type {
            vt::NUMERIC => {
                let (n1, n2) = (type1.to_numeric_type(), type2.to_numeric_type());
                let (mut p1, mut p2) = (n1.get_precision(), n2.get_precision());
                let (s1, s2) = (n1.get_scale(), n2.get_scale());
                let scale = if s1 < s2 {
                    p1 += (s2 - s1) as i64;
                    s2
                } else {
                    p2 += (s1 - s2) as i64;
                    s1
                };
                return Ok(TypeInfo::get(vt::NUMERIC, p1.max(p2), scale, None));
            }
            vt::REAL | vt::DOUBLE => -1,
            _ => type1.get_precision().max(type2.get_precision()),
        };
        let ext = if data_type == t1 && type1.ext.is_some() {
            type1.ext.clone()
        } else if data_type == t2 {
            type2.ext.clone()
        } else {
            None
        };
        Ok(TypeInfo::get(data_type, precision, type1.get_scale().max(type2.get_scale()), ext))
    }

    /// `TypeInfo.getHigherRow(type1, type2)`: field by field; a non-row type is a row of one field `C1`.
    fn higher_row(type1: &TypeInfo, type2: &TypeInfo) -> Result<TypeInfo, crate::message::DbException> {
        let fields = |t: &TypeInfo| match &t.ext {
            Some(ExtTypeInfo::Row(f)) if t.value_type == vt::ROW => f.clone(),
            _ if t.value_type == vt::ROW => Vec::new(),
            _ => vec![("C1".to_string(), t.clone())],
        };
        let (m1, m2) = (fields(type1), fields(type2));
        if m1 == m2 {
            return Ok(if type1.value_type == vt::ROW {
                type1.clone()
            } else {
                TypeInfo::get(vt::ROW, 0, 0, Some(ExtTypeInfo::Row(m1)))
            });
        }
        if m1.len() != m2.len() {
            return Err(crate::message::DbException::get(crate::message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
        }
        let mut m = Vec::with_capacity(m1.len());
        for ((n, t1), (_, t2)) in m1.into_iter().zip(m2) {
            let t = TypeInfo::higher(&t1, &t2)?;
            m.push((n, t));
        }
        Ok(TypeInfo::get(vt::ROW, 0, 0, Some(ExtTypeInfo::Row(m))))
    }

    /// `TypeInfo.getHigherGeometry(type1, type2)`.
    fn higher_geometry(type1: &TypeInfo, type2: &TypeInfo) -> Result<TypeInfo, crate::message::DbException> {
        let any = TypeInfo::get(vt::GEOMETRY, -1, -1, None);
        let (t, srid) = match (&type1.ext, &type2.ext) {
            (Some(ExtTypeInfo::Geometry { type_: t1, srid: s1 }), Some(ExtTypeInfo::Geometry { type_: t2, srid: s2 })) => {
                if s1 == s2 {
                    if t1 == t2 {
                        return Ok(type1.clone());
                    } else if s1.is_none() {
                        return Ok(any);
                    }
                    (0, *s1)
                } else if s1.is_none() || s2.is_none() {
                    if *t1 == 0 || t1 != t2 {
                        return Ok(any);
                    }
                    (*t1, None)
                } else {
                    return Err(crate::message::DbException::get(
                        crate::message::TYPES_ARE_NOT_COMPARABLE_2,
                        &[&type1.sql(), &type2.sql()],
                    ));
                }
            }
            (Some(ExtTypeInfo::Geometry { .. }), _) => {
                return Ok(if type2.value_type == vt::GEOMETRY { any } else { type1.clone() });
            }
            (_, Some(ExtTypeInfo::Geometry { .. })) => {
                return Ok(if type1.value_type == vt::GEOMETRY { any } else { type2.clone() });
            }
            _ => return Ok(any),
        };
        Ok(TypeInfo::get(vt::GEOMETRY, -1, -1, Some(ExtTypeInfo::Geometry { type_: t, srid })))
    }

    /// The component type of an ARRAY type (`UNKNOWN` when it has none).
    pub fn component(&self) -> TypeInfo {
        match &self.ext {
            Some(ExtTypeInfo::Array(t)) => (**t).clone(),
            _ => TypeInfo::UNKNOWN,
        }
    }

    /// `TypeInfo.getHigherType(Typed[])`: NULL for none; unknown types are skipped.
    pub fn higher_of(types: &[TypeInfo]) -> Result<TypeInfo, crate::message::DbException> {
        let Some(first) = types.first() else { return Ok(TypeInfo::NULL) };
        let mut t = first.clone();
        let (mut has_unknown, mut has_null) = (t.value_type == vt::UNKNOWN, t.value_type == vt::NULL);
        for x in &types[1..] {
            match x.value_type {
                vt::UNKNOWN => has_unknown = true,
                vt::NULL => has_null = true,
                _ => t = TypeInfo::higher(&t, x)?,
            }
        }
        if t.value_type <= vt::NULL && has_unknown {
            return Err(crate::message::DbException::get(
                crate::message::UNKNOWN_DATA_TYPE_1,
                &[if has_null { "NULL, ?" } else { "?" }],
            ));
        }
        Ok(t)
    }

    fn dimensions(&self) -> usize {
        let mut t = self.clone();
        let mut n = 0;
        while t.value_type == vt::ARRAY {
            t = t.component();
            n += 1;
        }
        n
    }

    /// `getHigherArray(type1, type2, d1, d2)`.
    fn higher_array(t1: &TypeInfo, t2: &TypeInfo, d1: usize, d2: usize) -> Result<TypeInfo, crate::message::DbException> {
        let (precision, c1, c2, d1, d2) = if d1 > d2 {
            (t1.get_precision().max(1), t1.component(), t2.clone(), d1 - 1, d2)
        } else if d1 < d2 {
            (t2.get_precision().max(1), t1.clone(), t2.component(), d1, d2 - 1)
        } else if d1 > 0 {
            (t1.get_precision().max(t2.get_precision()), t1.component(), t2.component(), d1 - 1, d2 - 1)
        } else {
            return TypeInfo::higher(t1, t2);
        };
        let c = TypeInfo::higher_array(&c1, &c2, d1, d2)?;
        Ok(TypeInfo::get(vt::ARRAY, precision, 0, Some(ExtTypeInfo::Array(Box::new(c)))))
    }

    /// `DataType.isIndexable`: no BLOB or CLOB, also inside an ARRAY or a ROW.
    pub fn is_indexable(&self) -> bool {
        match self.value_type {
            vt::UNKNOWN | vt::NULL | vt::BLOB | vt::CLOB => false,
            vt::ARRAY => match &self.ext {
                Some(ExtTypeInfo::Array(e)) => e.is_indexable(),
                _ => true,
            },
            vt::ROW => match &self.ext {
                Some(ExtTypeInfo::Row(f)) => f.iter().all(|(_, t)| t.is_indexable()),
                _ => true,
            },
            _ => true,
        }
    }

    /// `DataType.isLargeObject`.
    pub fn is_large_object(&self) -> bool {
        matches!(self.value_type, vt::CLOB | vt::BLOB)
    }

    /// `DataType.isCharacterStringType`.
    pub fn is_character_string(&self) -> bool {
        matches!(self.value_type, vt::CHAR | vt::VARCHAR | vt::CLOB | vt::VARCHAR_IGNORECASE)
    }

    /// `DataType.isBinaryStringType`.
    pub fn is_binary_string(&self) -> bool {
        matches!(self.value_type, vt::BINARY | vt::VARBINARY | vt::BLOB)
    }
}
