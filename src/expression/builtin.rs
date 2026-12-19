//! Built-in functions of `org.h2.expression.function` that are plain value functions: each has a name, an
//! argument shape (`Function1`, `Function2`, `Function1_2`, `FunctionN`, `Function0_1` or a fixed SQL form), a
//! result type chosen when it is optimized, and a value computed from its argument values.

use crate::message::{self, DbException};
use crate::util::big_decimal::{BigDecimal, java_double_to_string};
use crate::value::Value;
use crate::value::ops::{self, Conversion};
use crate::value::type_info::{TypeInfo, vt};

type R<T> = Result<T, DbException>;

/// The value functions ported here, by H2 class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Builtin {
    /// `JavaFunction`: a call of a function alias's Java method.
    Java(crate::schema::function_alias::JavaRef),
    // MathFunction1
    Sin,
    Cos,
    Tan,
    Cot,
    Sinh,
    Cosh,
    Tanh,
    Asin,
    Acos,
    Atan,
    Log10,
    Ln,
    Exp,
    Sqrt,
    Degrees,
    Radians,
    // MathFunction2 (`swap`: `Mode.swapLogFunctionParameters` when it was optimized)
    Atan2,
    Log {
        swap: bool,
    },
    Power,
    // MathFunction
    RoundMagic,
    Sign,
    // BitFunction
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    BitNand,
    BitNor,
    BitXnor,
    BitGet,
    BitCount,
    Lshift,
    Rshift,
    Ulshift,
    Urshift,
    RotateLeft,
    RotateRight,
    // RandFunction
    Rand,
    SecureRand,
    // StringFunction1 (`oracle`: the mode was Oracle when it was parsed)
    Ascii,
    Char,
    StringEncode,
    StringDecode,
    StringToUtf8,
    Utf8ToString,
    HexToRaw {
        oracle: bool,
    },
    RawToHex {
        oracle: bool,
    },
    Space,
    QuoteIdent,
    // StringFunction (`oracle` / `db2`: the mode when it was parsed)
    Locate,
    Insert,
    Lpad,
    Rpad,
    Translate {
        db2: bool,
    },
    Replace {
        oracle: bool,
    },
    // SubstringFunction (`empty_null`: `Mode.treatEmptyStringsAsNull` when it was parsed)
    Substring {
        empty_null: bool,
    },
    // StringFunction2
    Left,
    Right,
    Repeat,
    // TrimFunction: LEADING 1, TRAILING 2, MULTI_CHARACTER 4
    Trim {
        flags: u8,
    },
    // LengthFunction
    OctetLength,
    BitLength,
    // SoundexFunction
    Soundex,
    Difference,
    /// `SignalFunction`
    Signal,
    // XMLFunction
    XmlAttr,
    XmlCdata,
    XmlComment,
    XmlNode,
    XmlStartDoc,
    XmlText,
    // CoalesceFunction
    Greatest {
        ignore_nulls: bool,
    },
    Least {
        ignore_nulls: bool,
    },
    // SysInfoFunction
    Autocommit,
    H2Version,
    LockMode,
    LockTimeout,
    ReadOnly,
    SessionId,
    /// `SysInfoFunction.TRANSACTION_ID`
    TransactionId,
    AbortSession,
    CancelSession,
    // HashFunction
    Hash,
    OraHash,
    // CompressFunction
    Compress,
    Expand,
    // CryptFunction
    Encrypt,
    Decrypt,
    // TruncateValueFunction
    TruncateValue,
    // compatibility mode functions (ModeFunction)
    Len,
    ArrayToString,
    /// FunctionsOracle ADD_MONTHS
    AddMonths,
    SysGuid,
    /// FunctionsLegacy IDENTITY / SCOPE_IDENTITY
    Identity {
        scope: bool,
    },
    /// FunctionsMySQL LAST_INSERT_ID
    LastInsertId,
    /// FunctionsMySQL UNIX_TIMESTAMP, FROM_UNIXTIME and DATE
    MysqlUnixTimestamp,
    MysqlFromUnixTime,
    MysqlDate,
    /// The session's last identity in other modes: 0 SCOPE_IDENTITY (MSSQLServer, NUMERIC(38)), 1
    /// IDENTITY_VAL_LOCAL (DB2 / Derby, NUMERIC(31)), 2 LASTVAL (PostgreSQL, BIGINT, an error when there is none)
    LastIdentity {
        kind: u8,
    },
    // RegexpFunction
    RegexpLike,
    RegexpReplace,
    RegexpSubstr,
    // TimeZoneOperation: AT TIME ZONE with a TIME WITH TIME ZONE / TIMESTAMP WITH TIME ZONE operand
    // (deterministic), with a TIME / TIMESTAMP one (reads the session's zone), and AT LOCAL
    AtTimeZone,
    AtTimeZoneLocalInput,
    /// `CompatibilitySequenceValueFunction`: NEXTVAL / CURRVAL with the sequence name as a string
    CompatSeqValue {
        current: bool,
    },
    /// `DBObjectFunction`: 0 DB_OBJECT_ID, 1 DB_OBJECT_SQL, 2 DB_OBJECT_SIZE, 3 DB_OBJECT_TOTAL_SIZE,
    /// 4 DB_OBJECT_APPROXIMATE_SIZE, 5 DB_OBJECT_APPROXIMATE_TOTAL_SIZE
    DbObject {
        function: u8,
    },
    /// `TableInfoFunction`: 0 DISK_SPACE_USED(table), 1 ESTIMATED_ENVELOPE(table, column)
    TableInfo {
        function: u8,
    },
    /// `CastSpecification.getValueWithTemplate` (the cast to the declared type follows): a datetime formatted
    /// to a character string, or a character string parsed to the target datetime type
    CastTemplate {
        target: i32,
    },
    /// `ToCharFunction`
    ToChar,
    /// `DateTimeFormatFunction`: FORMATDATETIME, PARSEDATETIME (`parse`)
    DateTimeFormat {
        parse: bool,
    },
    /// `DataTypeSQLFunction`
    DataTypeSql,
    /// `CSVWriteFunction`.
    CsvWrite,
    /// `FileFunction.FILE_READ`
    FileRead,
    /// `FileFunction.FILE_WRITE`
    FileWrite,
    /// `CompatibilityDatePlusTimeOperation`: a date-time value plus a TIME / DATE (left: the larger type)
    DatePlusTime,
    /// `BinaryOperation` MULTIPLY / DIVIDE of a TIME by a number (`ValueTime.multiply` / `divide`)
    TimeMultiply {
        divide: bool,
    },
    AtLocal,
    // Format (FORMAT JSON)
    FormatJson,
    // IsJsonPredicate: item 0 VALUE, 1 ARRAY, 2 OBJECT, 3 SCALAR
    IsJson {
        not: bool,
        unique: bool,
        item: u8,
        /// a WHEN operand of a simple CASE (`Expression.isWhenConditionOperand`)
        when_operand: bool,
    },
    // JsonConstructorFunction
    JsonObject {
        absent_on_null: bool,
        unique: bool,
    },
    JsonArray {
        absent_on_null: bool,
    },
}

/// How a function reads and writes its arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// `Function1`, `Function2`, `Function1_2`: NULL if an argument is NULL; cost: arguments + 1.
    Operation,
    /// `FunctionN`: NULL if one of the first three arguments is NULL; cost: count + 1 + arguments.
    OperationN,
    /// `Function0_1`: the function decides about NULL; cost: 1 + argument.
    Optional,
    /// A `FunctionN` whose `getValue` decides about NULL itself; cost: count + 1 + arguments.
    CustomN,
}

/// How many arguments the parser reads (`readSingleArgument`, `readLastArgument`, `readIfArgument`, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arity {
    One,
    Two,
    OneOrTwo,
    ZeroOrOne,
    /// `readParameters`: any number, checked when it is optimized.
    Variadic,
    /// `read(CLOSE_PAREN)`.
    Zero,
}

impl Builtin {
    /// `Parser.readBuiltinFunctionIf`: the function and its arguments by name (LOG is read by the parser).
    pub fn by_name(name: &str) -> Option<(Builtin, Arity)> {
        use Arity::*;
        use Builtin::*;
        Some(match name {
            "SIN" => (Sin, One),
            "COS" => (Cos, One),
            "TAN" => (Tan, One),
            "COT" => (Cot, One),
            "SINH" => (Sinh, One),
            "COSH" => (Cosh, One),
            "TANH" => (Tanh, One),
            "ASIN" => (Asin, One),
            "ACOS" => (Acos, One),
            "ATAN" => (Atan, One),
            "ATAN2" => (Atan2, Two),
            "LOG10" => (Log10, One),
            "LN" => (Ln, One),
            "EXP" => (Exp, One),
            "POWER" => (Power, Two),
            "SQRT" => (Sqrt, One),
            "DEGREES" => (Degrees, One),
            "RADIANS" => (Radians, One),
            "ROUNDMAGIC" => (RoundMagic, One),
            "SIGN" => (Sign, One),
            "BITAND" => (BitAnd, Two),
            "BITOR" => (BitOr, Two),
            "BITXOR" => (BitXor, Two),
            "BITNOT" => (BitNot, One),
            "BITNAND" => (BitNand, Two),
            "BITNOR" => (BitNor, Two),
            "BITXNOR" => (BitXnor, Two),
            "BITGET" => (BitGet, Two),
            "BITCOUNT" => (BitCount, One),
            "LSHIFT" => (Lshift, Two),
            "RSHIFT" => (Rshift, Two),
            "ULSHIFT" => (Ulshift, Two),
            "URSHIFT" => (Urshift, Two),
            "ROTATELEFT" => (RotateLeft, Two),
            "ROTATERIGHT" => (RotateRight, Two),
            "RAND" | "RANDOM" => (Rand, ZeroOrOne),
            "SECURE_RAND" => (SecureRand, One),
            "ASCII" => (Ascii, One),
            "CHAR" | "CHR" => (Char, One),
            "STRINGENCODE" => (StringEncode, One),
            "STRINGDECODE" => (StringDecode, One),
            "STRINGTOUTF8" => (StringToUtf8, One),
            "UTF8TOSTRING" => (Utf8ToString, One),
            "SPACE" => (Space, One),
            "QUOTE_IDENT" => (QuoteIdent, One),
            "REPEAT" => (Repeat, Two),
            "OCTET_LENGTH" => (OctetLength, One),
            "BIT_LENGTH" => (BitLength, One),
            "LTRIM" => (Trim { flags: 1 | 4 }, OneOrTwo),
            "RTRIM" => (Trim { flags: 2 | 4 }, OneOrTwo),
            "BTRIM" => (Trim { flags: 1 | 2 | 4 }, OneOrTwo),
            "SOUNDEX" => (Soundex, One),
            "DIFFERENCE" => (Difference, Two),
            "SIGNAL" => (Signal, Two),
            "XMLATTR" => (XmlAttr, Variadic),
            "XMLCDATA" => (XmlCdata, Variadic),
            "XMLCOMMENT" => (XmlComment, Variadic),
            "XMLNODE" => (XmlNode, Variadic),
            "XMLSTARTDOC" => (XmlStartDoc, Variadic),
            "XMLTEXT" => (XmlText, Variadic),
            "HASH" => (Hash, Variadic),
            "AUTOCOMMIT" => (Autocommit, Zero),
            "H2VERSION" => (H2Version, Zero),
            "LOCK_MODE" => (LockMode, Zero),
            "LOCK_TIMEOUT" => (LockTimeout, Zero),
            "READONLY" => (ReadOnly, Zero),
            "SESSION_ID" => (SessionId, Zero),
            "TRANSACTION_ID" => (TransactionId, Zero),
            "ABORT_SESSION" => (AbortSession, One),
            "CANCEL_SESSION" => (CancelSession, One),
            "ORA_HASH" => (OraHash, Variadic),
            "COMPRESS" => (Compress, OneOrTwo),
            "EXPAND" => (Expand, One),
            "ENCRYPT" => (Encrypt, Variadic),
            "DECRYPT" => (Decrypt, Variadic),
            "TRUNCATE_VALUE" => (TruncateValue, Variadic),
            "REGEXP_LIKE" => (RegexpLike, Variadic),
            "REGEXP_REPLACE" => (RegexpReplace, Variadic),
            "REGEXP_SUBSTR" => (RegexpSubstr, Variadic),
            "DB_OBJECT_ID" => (DbObject { function: 0 }, Variadic),
            "NEXTVAL" => (CompatSeqValue { current: false }, OneOrTwo),
            "CURRVAL" => (CompatSeqValue { current: true }, OneOrTwo),
            "DB_OBJECT_SQL" => (DbObject { function: 1 }, Variadic),
            "DB_OBJECT_SIZE" => (DbObject { function: 2 }, Variadic),
            "DB_OBJECT_TOTAL_SIZE" => (DbObject { function: 3 }, Variadic),
            "DB_OBJECT_APPROXIMATE_SIZE" => (DbObject { function: 4 }, Variadic),
            "DB_OBJECT_APPROXIMATE_TOTAL_SIZE" => (DbObject { function: 5 }, Variadic),
            "DISK_SPACE_USED" => (TableInfo { function: 0 }, Variadic),
            "ESTIMATED_ENVELOPE" => (TableInfo { function: 1 }, Variadic),
            "DATA_TYPE_SQL" => (DataTypeSql, Variadic),
            "CSVWRITE" => (CsvWrite, Variadic),
            "FILE_READ" => (FileRead, Variadic),
            "FILE_WRITE" => (FileWrite, Variadic),
            "FORMATDATETIME" => (DateTimeFormat { parse: false }, Variadic),
            "TO_CHAR" => (ToChar, Variadic),
            "PARSEDATETIME" => (DateTimeFormat { parse: true }, Variadic),
            _ => return None,
        })
    }

    /// `getName()`.
    pub fn name(self) -> &'static str {
        use Builtin::*;
        match self {
            Java(j) => crate::schema::function_alias::method(j.method).name,
            Sin => "SIN",
            Cos => "COS",
            Tan => "TAN",
            Cot => "COT",
            Sinh => "SINH",
            Cosh => "COSH",
            Tanh => "TANH",
            Asin => "ASIN",
            Acos => "ACOS",
            Atan => "ATAN",
            Log10 => "LOG10",
            Ln => "LN",
            Exp => "EXP",
            Sqrt => "SQRT",
            Degrees => "DEGREES",
            Radians => "RADIANS",
            Atan2 => "ATAN2",
            Log { .. } => "LOG",
            Power => "POWER",
            RoundMagic => "ROUNDMAGIC",
            Sign => "SIGN",
            BitAnd => "BITAND",
            BitOr => "BITOR",
            BitXor => "BITXOR",
            BitNot => "BITNOT",
            BitNand => "BITNAND",
            BitNor => "BITNOR",
            BitXnor => "BITXNOR",
            BitGet => "BITGET",
            BitCount => "BITCOUNT",
            Lshift => "LSHIFT",
            Rshift => "RSHIFT",
            Ulshift => "ULSHIFT",
            Urshift => "URSHIFT",
            RotateLeft => "ROTATELEFT",
            RotateRight => "ROTATERIGHT",
            Rand => "RAND",
            SecureRand => "SECURE_RAND",
            Ascii => "ASCII",
            Char => "CHAR",
            StringEncode => "STRINGENCODE",
            StringDecode => "STRINGDECODE",
            StringToUtf8 => "STRINGTOUTF8",
            Utf8ToString => "UTF8TOSTRING",
            HexToRaw { .. } => "HEXTORAW",
            RawToHex { .. } => "RAWTOHEX",
            Space => "SPACE",
            QuoteIdent => "QUOTE_IDENT",
            Locate => "LOCATE",
            Insert => "INSERT",
            Lpad => "LPAD",
            Rpad => "RPAD",
            Translate { .. } => "TRANSLATE",
            Replace { .. } => "REPLACE",
            Substring { .. } => "SUBSTRING",
            Left => "LEFT",
            Right => "RIGHT",
            Repeat => "REPEAT",
            Trim { flags: 5 } => "LTRIM",
            Trim { flags: 6 } => "RTRIM",
            Trim { flags: 7 } => "BTRIM",
            Trim { .. } => "TRIM",
            OctetLength => "OCTET_LENGTH",
            BitLength => "BIT_LENGTH",
            Soundex => "SOUNDEX",
            Difference => "DIFFERENCE",
            Signal => "SIGNAL",
            XmlAttr => "XMLATTR",
            XmlCdata => "XMLCDATA",
            XmlComment => "XMLCOMMENT",
            XmlNode => "XMLNODE",
            XmlStartDoc => "XMLSTARTDOC",
            XmlText => "XMLTEXT",
            Greatest { .. } => "GREATEST",
            Least { .. } => "LEAST",
            Autocommit => "AUTOCOMMIT",
            H2Version => "H2VERSION",
            LockMode => "LOCK_MODE",
            LockTimeout => "LOCK_TIMEOUT",
            ReadOnly => "READONLY",
            SessionId => "SESSION_ID",
            TransactionId => "TRANSACTION_ID",
            AbortSession => "ABORT_SESSION",
            CancelSession => "CANCEL_SESSION",
            Hash => "HASH",
            OraHash => "ORA_HASH",
            Compress => "COMPRESS",
            Expand => "EXPAND",
            Encrypt => "ENCRYPT",
            Decrypt => "DECRYPT",
            TruncateValue => "TRUNCATE_VALUE",
            Len => "LEN",
            AddMonths => "ADD_MONTHS",
            ArrayToString => "ARRAY_TO_STRING",
            SysGuid => "SYS_GUID",
            Identity { scope: false } => "IDENTITY",
            Identity { scope: true } => "SCOPE_IDENTITY",
            LastInsertId => "LAST_INSERT_ID",
            MysqlUnixTimestamp => "UNIX_TIMESTAMP",
            MysqlFromUnixTime => "FROM_UNIXTIME",
            MysqlDate => "DATE",
            LastIdentity { kind: 0 } => "SCOPE_IDENTITY",
            LastIdentity { kind: 1 } => "IDENTITY_VAL_LOCAL",
            LastIdentity { .. } => "LASTVAL",
            RegexpLike => "REGEXP_LIKE",
            RegexpReplace => "REGEXP_REPLACE",
            RegexpSubstr => "REGEXP_SUBSTR",
            AtTimeZone | AtTimeZoneLocalInput | AtLocal => "AT TIME ZONE",
            DatePlusTime => "+",
            CompatSeqValue { current: false } => "NEXTVAL",
            CompatSeqValue { current: true } => "CURRVAL",
            DbObject { function: 0 } => "DB_OBJECT_ID",
            DbObject { function: 1 } => "DB_OBJECT_SQL",
            DbObject { function: 2 } => "DB_OBJECT_SIZE",
            DbObject { function: 3 } => "DB_OBJECT_TOTAL_SIZE",
            DbObject { function: 4 } => "DB_OBJECT_APPROXIMATE_SIZE",
            DbObject { .. } => "DB_OBJECT_APPROXIMATE_TOTAL_SIZE",
            TableInfo { function: 0 } => "DISK_SPACE_USED",
            TableInfo { .. } => "ESTIMATED_ENVELOPE",
            DataTypeSql => "DATA_TYPE_SQL",
            CsvWrite => "CSVWRITE",
            FileRead => "FILE_READ",
            FileWrite => "FILE_WRITE",
            CastTemplate { .. } => "CAST",
            ToChar => "TO_CHAR",
            DateTimeFormat { parse: false } => "FORMATDATETIME",
            DateTimeFormat { parse: true } => "PARSEDATETIME",
            TimeMultiply { divide: false } => "*",
            TimeMultiply { divide: true } => "/",
            FormatJson => "FORMAT JSON",
            IsJson { .. } => "IS JSON",
            JsonObject { .. } => "JSON_OBJECT",
            JsonArray { .. } => "JSON_ARRAY",
        }
    }

    pub fn shape(self) -> Shape {
        match self {
            // JavaMethod.execute: a NULL for an object parameter is passed (one for a primitive is handled there)
            Builtin::Java(_) => Shape::Optional,
            Builtin::Rand | Builtin::SecureRand => Shape::Optional,
            Builtin::AtTimeZone | Builtin::AtTimeZoneLocalInput | Builtin::AtLocal => Shape::Optional,
            Builtin::FormatJson | Builtin::IsJson { .. } => Shape::Optional,
            Builtin::JsonObject { .. } | Builtin::JsonArray { .. } => Shape::CustomN,
            Builtin::Substring { .. }
            | Builtin::Hash
            | Builtin::OraHash
            | Builtin::TruncateValue
            | Builtin::Encrypt
            | Builtin::Decrypt
            | Builtin::DateTimeFormat { .. }
            | Builtin::ToChar => Shape::OperationN,
            Builtin::Autocommit
            | Builtin::H2Version
            | Builtin::LockMode
            | Builtin::LockTimeout
            | Builtin::ReadOnly
            | Builtin::SessionId
            | Builtin::TransactionId
            | Builtin::SysGuid
            | Builtin::Identity { .. }
            | Builtin::LastInsertId
            | Builtin::LastIdentity { .. } => Shape::Optional,
            Builtin::DbObject { .. }
            | Builtin::TableInfo { .. }
            | Builtin::DataTypeSql
            | Builtin::CsvWrite
            | Builtin::FileRead
            | Builtin::FileWrite => Shape::CustomN,
            Builtin::CompatSeqValue { .. } => Shape::Operation,
            Builtin::Greatest { .. }
            | Builtin::Least { .. }
            | Builtin::ArrayToString
            | Builtin::RegexpLike
            | Builtin::RegexpReplace
            | Builtin::RegexpSubstr => Shape::CustomN,
            Builtin::Len
            | Builtin::AddMonths
            | Builtin::MysqlUnixTimestamp
            | Builtin::MysqlFromUnixTime
            | Builtin::MysqlDate => Shape::OperationN,
            Builtin::Locate
            | Builtin::Insert
            | Builtin::Lpad
            | Builtin::Rpad
            | Builtin::Translate { .. }
            | Builtin::Replace { .. }
            | Builtin::XmlNode
            | Builtin::XmlStartDoc => Shape::CustomN,
            _ => Shape::Operation,
        }
    }

    /// `isEverything(DETERMINISTIC_VISITOR)` of the function itself.
    pub fn is_deterministic(self) -> bool {
        if let Builtin::Java(j) = self {
            return j.deterministic;
        }
        !matches!(
            self,
            // SignalFunction.optimize does not fold constant arguments
            Builtin::Rand | Builtin::SecureRand | Builtin::AtTimeZoneLocalInput | Builtin::AtLocal | Builtin::Signal
        ) && !self.needs_session()
    }

    /// Whether the value depends on the session (evaluated with the command's context).
    pub fn needs_session(self) -> bool {
        use Builtin::*;
        if let Java(j) = self {
            let m = crate::schema::function_alias::method(j.method);
            return m.session.is_some() || m.sql.is_some();
        }
        matches!(
            self,
            Rand | SecureRand
                | Autocommit
                | H2Version
                | LockMode
                | LockTimeout
                | ReadOnly
                | SessionId
                | TransactionId
                | AbortSession
                | CancelSession
                | SysGuid
                | Identity { .. }
                | LastInsertId
                | LastIdentity { .. }
                | DbObject { .. }
                | TableInfo { .. }
                | DataTypeSql
                | CsvWrite
                | FileRead
                | FileWrite
                | CompatSeqValue { .. }
        )
    }

    /// Whether it is a `FunctionN` (its cost counts the arguments).
    fn is_function_n(self) -> bool {
        use Builtin::*;
        matches!(self, XmlAttr | XmlCdata | XmlComment | XmlText) || self.shape() == Shape::CustomN
    }

    /// `getCost()` from the arguments' costs.
    pub fn cost(self, args: &[i32]) -> i32 {
        let sum: i32 = args.iter().sum();
        if let Builtin::Java(_) = self {
            // JavaFunction.getCost(): no connection parameter
            return 5 + sum;
        }
        if self.is_function_n() {
            return args.len() as i32 + 1 + sum;
        }
        match self.shape() {
            Shape::Operation | Shape::Optional => sum + 1,
            Shape::OperationN | Shape::CustomN => args.len() as i32 + 1 + sum,
        }
    }
}

/// `getUnenclosedSQL` from the arguments' SQL.
pub fn sql(b: Builtin, args: &[String]) -> String {
    if let Builtin::Java(j) = b {
        return j.sql(args, &|n| crate::schema::quoted(n));
    }
    if let Builtin::Trim { flags } = b {
        if flags & 4 == 0 {
            // TrimFunction.getUnenclosedSQL of TRIM([LEADING | TRAILING] [characters] FROM source)
            let mut out = String::from("TRIM(");
            let mut need_from = false;
            match flags {
                1 => {
                    out.push_str("LEADING ");
                    need_from = true;
                }
                2 => {
                    out.push_str("TRAILING ");
                    need_from = true;
                }
                _ => {}
            }
            if let Some(c) = args.get(1) {
                out.push_str(c);
                need_from = true;
            }
            if need_from {
                out.push_str(" FROM ");
            }
            out.push_str(&args[0]);
            out.push(')');
            return out;
        }
    }
    if let Builtin::Substring { .. } = b {
        let mut out = format!("SUBSTRING({} FROM {}", args[0], args[1]);
        if let Some(f) = args.get(2) {
            out.push_str(" FOR ");
            out.push_str(f);
        }
        out.push(')');
        return out;
    }
    match b {
        // TimeZoneOperation.getUnenclosedSQL (the operand comes with its parentheses)
        Builtin::AtTimeZone | Builtin::AtTimeZoneLocalInput => format!("{} AT TIME ZONE {}", args[0], args[1]),
        Builtin::DatePlusTime => format!("{} + {}", args[0], args[1]),
        Builtin::TimeMultiply { divide } => format!("{} {} {}", args[0], if divide { "/" } else { "*" }, args[1]),
        Builtin::AtLocal => format!("{} AT LOCAL", args[0]),
        Builtin::FormatJson => format!("{} FORMAT JSON", args[0]),
        Builtin::IsJson { not, unique, item, .. } => format!(
            "{} IS{} JSON{}{}",
            args[0],
            if not { " NOT" } else { "" },
            ["", " ARRAY", " OBJECT", " SCALAR"][item as usize],
            if unique { " WITH UNIQUE KEYS" } else { "" }
        ),
        Builtin::JsonObject { absent_on_null, unique } => {
            let pairs: Vec<String> =
                args.chunks(2).map(|p| format!("{}: {}", p[0], p.get(1).map_or("", |x| x.as_str()))).collect();
            format!(
                "JSON_OBJECT({}{}{})",
                pairs.join(", "),
                if absent_on_null { " ABSENT ON NULL" } else { "" },
                if unique { " WITH UNIQUE KEYS" } else { "" }
            )
        }
        Builtin::JsonArray { absent_on_null } => {
            format!("JSON_ARRAY({}{})", args.join(", "), if absent_on_null { "" } else { " NULL ON NULL" })
        }
        Builtin::Greatest { ignore_nulls } | Builtin::Least { ignore_nulls } => format!(
            "{}({}){}",
            b.name(),
            args.join(", "),
            if ignore_nulls { " IGNORE NULLS" } else { " RESPECT NULLS" }
        ),
        _ => format!("{}({})", b.name(), args.join(", ")),
    }
}

/// `Store.getInvalidExpressionTypeException(param, expression)`.
pub fn invalid_expression_type(param: &str, t: &TypeInfo, sql: &str) -> DbException {
    if t.value_type == vt::UNKNOWN {
        return DbException::get(message::UNKNOWN_DATA_TYPE_1, &[sql]);
    }
    DbException::get(message::INVALID_VALUE_2, &[&t.sql(), param])
}

/// An argument while the function is optimized: its type, its trace SQL, and its value when it is constant.
pub struct Arg<'a> {
    pub type_info: TypeInfo,
    pub sql: String,
    pub constant: Option<&'a Value>,
}

/// `optimize(session)`: the result type (errors for argument types the function refuses).
pub fn result_type(b: Builtin, args: &[Arg]) -> R<TypeInfo> {
    use Builtin::*;
    Ok(match b {
        Java(j) => j.type_info(),
        Sin
        | Cos
        | Tan
        | Cot
        | Sinh
        | Cosh
        | Tanh
        | Asin
        | Acos
        | Atan
        | Log10
        | Ln
        | Exp
        | Sqrt
        | Degrees
        | Radians
        | Atan2
        | Log { .. }
        | Power
        | RoundMagic
        | Rand => TypeInfo::DOUBLE,
        Sign => TypeInfo::INTEGER,
        BitGet => TypeInfo::BOOLEAN,
        BitCount => TypeInfo::BIGINT,
        BitNot | Lshift | Rshift | Ulshift | Urshift | RotateLeft | RotateRight => check_bit_arg(&args[0])?,
        BitAnd | BitOr | BitXor | BitNand | BitNor | BitXnor => bit_common_type(&args[0], &args[1])?,
        Ascii | Locate | Difference => TypeInfo::INTEGER,
        Char => TypeInfo::get(vt::VARCHAR, 1, 0, None),
        StringEncode | Space | QuoteIdent | Insert | Lpad | Rpad | Translate { .. } | Replace { .. } | Repeat => {
            TypeInfo::VARCHAR
        }
        Substring { .. } => {
            if args.len() < 2 || args.len() > 3 {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &["SUBSTRING", "2..3"]));
            }
            let t = &args[0].type_info;
            let mut p = t.get_precision();
            if let Some(v) = args[1].constant.filter(|v| !v.is_null()) {
                p = p.saturating_sub(ops::get_long(v)?.saturating_sub(1));
            }
            if let Some(v) = args.get(2).and_then(|a| a.constant).filter(|v| !v.is_null()) {
                p = p.min(ops::get_long(v)?);
            }
            let vt_ = if t.is_binary_string() { vt::VARBINARY } else { vt::VARCHAR };
            TypeInfo::get(vt_, p.max(0), 0, None)
        }
        StringDecode => char_or_default(&args[0], 1),
        StringToUtf8 => TypeInfo::VARBINARY,
        Utf8ToString => {
            let t = &args[0].type_info;
            if t.is_binary_string() {
                TypeInfo::get(vt::VARCHAR, t.get_precision(), 0, None)
            } else {
                TypeInfo::VARCHAR
            }
        }
        HexToRaw { oracle } => {
            let t = &args[0].type_info;
            let character = t.is_character_string();
            match (oracle, character) {
                (true, true) => TypeInfo::get(vt::VARBINARY, t.get_precision() / 2, 0, None),
                (true, false) => TypeInfo::VARBINARY,
                (false, true) => TypeInfo::get(vt::VARCHAR, t.get_precision() / 4, 0, None),
                (false, false) => TypeInfo::VARCHAR,
            }
        }
        RawToHex { oracle } => {
            let t = &args[0].type_info;
            let p = t.get_precision();
            let mul = if is_binary_or_special(t.value_type) {
                2
            } else if oracle {
                6
            } else {
                4
            };
            TypeInfo::get(vt::VARCHAR, if p <= i64::MAX / mul { p * mul } else { i64::MAX }, 0, None)
        }
        Left | Right | Trim { .. } => TypeInfo::get(vt::VARCHAR, args[0].type_info.get_precision(), 0, None),
        OctetLength | BitLength => TypeInfo::BIGINT,
        Soundex => TypeInfo::get(vt::VARCHAR, 4, 0, None),
        XmlAttr | XmlCdata | XmlComment | XmlNode | XmlStartDoc | XmlText => {
            let (min, max) = match b {
                XmlAttr => (2, 2),
                XmlNode => (1, 4),
                XmlCdata | XmlComment => (1, 1),
                XmlStartDoc => (0, 0),
                _ => (1, 2),
            };
            if args.len() < min || args.len() > max {
                let range = format!("{min}..{max}");
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), &range]));
            }
            TypeInfo::VARCHAR
        }
        Greatest { .. } | Least { .. } => {
            let types: Vec<TypeInfo> = args.iter().map(|a| a.type_info.clone()).collect();
            let t = TypeInfo::higher_of(&types)?;
            if t.value_type <= vt::NULL { TypeInfo::VARCHAR } else { t }
        }
        Autocommit | ReadOnly | AbortSession | CancelSession => TypeInfo::BOOLEAN,
        Signal => TypeInfo::NULL,
        H2Version | ArrayToString | TransactionId => TypeInfo::VARCHAR,
        LockMode | LockTimeout | SessionId => TypeInfo::INTEGER,
        Compress | Expand => TypeInfo::VARBINARY,
        Encrypt | Decrypt => {
            if args.len() != 3 {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), "3"]));
            }
            let t = &args[2].type_info;
            if t.is_binary_string() {
                TypeInfo::get(vt::VARBINARY, t.get_precision(), 0, None)
            } else {
                TypeInfo::VARBINARY
            }
        }
        Hash | OraHash => {
            let (min, max) = if b == Hash { (2, 3) } else { (1, 3) };
            if args.len() < min || args.len() > max {
                let range = format!("{min}..{max}");
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), &range]));
            }
            if b == Hash { TypeInfo::VARBINARY } else { TypeInfo::BIGINT }
        }
        TruncateValue => {
            if args.len() != 3 {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &["TRUNCATE_VALUE", "3"]));
            }
            args[0].type_info.clone()
        }
        Len => TypeInfo::BIGINT,
        AddMonths => TypeInfo::TIMESTAMP,
        MysqlUnixTimestamp | MysqlFromUnixTime | MysqlDate => {
            // FunctionsMySQL.checkParameterCount
            let (min, max) = match b {
                MysqlUnixTimestamp => (0, 1),
                MysqlFromUnixTime => (1, 2),
                _ => (1, 1),
            };
            if args.len() < min || args.len() > max {
                let count = if min == max { min.to_string() } else { format!("{min}..{max}") };
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), &count]));
            }
            match b {
                MysqlUnixTimestamp => TypeInfo::INTEGER,
                MysqlFromUnixTime => TypeInfo::VARCHAR,
                _ => TypeInfo::DATE,
            }
        }
        FormatJson | JsonObject { .. } | JsonArray { .. } => TypeInfo::get(vt::JSON, -1, -1, None),
        IsJson { .. } => TypeInfo::BOOLEAN,
        TimeMultiply { .. } => TypeInfo::TIME,
        CompatSeqValue { .. } => {
            if crate::util::date_time::current_mode().decimal_sequences {
                TypeInfo::get(vt::NUMERIC, 19, 0, None)
            } else {
                TypeInfo::BIGINT
            }
        }
        DbObject { function } => {
            if !(2..=3).contains(&args.len()) {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), "2..3"]));
            }
            match function {
                0 => TypeInfo::INTEGER,
                1 => TypeInfo::VARCHAR,
                _ => TypeInfo::BIGINT,
            }
        }
        // TableInfoFunction.optimize
        TableInfo { function } => {
            let n = if function == 0 { 1 } else { 2 };
            if args.len() != n {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), &n.to_string()]));
            }
            if function == 0 { TypeInfo::BIGINT } else { TypeInfo::get(vt::GEOMETRY, -1, -1, None) }
        }
        ToChar => {
            if !(1..=3).contains(&args.len()) {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), "1..3"]));
            }
            TypeInfo::VARCHAR
        }
        DateTimeFormat { parse } => {
            if !(2..=4).contains(&args.len()) {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), "2..4"]));
            }
            if parse { TypeInfo::of(vt::TIMESTAMP_TZ) } else { TypeInfo::VARCHAR }
        }
        // the value getValueWithTemplate gives: a character string, or the target datetime type at its largest scale
        CastTemplate { target } => {
            if TypeInfo::of(target).is_character_string() {
                TypeInfo::VARCHAR
            } else {
                TypeInfo::get(target, 0, 9, None)
            }
        }
        CsvWrite => {
            if !(2..=8).contains(&args.len()) {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), "2..8"]));
            }
            TypeInfo::INTEGER
        }
        // FileFunction.optimize
        FileRead => {
            if !(1..=2).contains(&args.len()) {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), "1..2"]));
            }
            TypeInfo::get(if args.len() == 1 { vt::BLOB } else { vt::CLOB }, i32::MAX as i64, 0, None)
        }
        FileWrite => {
            if args.len() != 2 {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), "2"]));
            }
            TypeInfo::BIGINT
        }
        DataTypeSql => {
            if args.len() != 4 {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), "4"]));
            }
            TypeInfo::VARCHAR
        }
        // CompatibilityDatePlusTimeOperation(left, right)
        DatePlusTime => {
            let (l, r) = (&args[0].type_info, &args[1].type_info);
            let unsupported = || {
                DbException::unsupported(&format!(
                    "{} + {}",
                    super::super::value::type_info::type_name(l.value_type),
                    super::super::value::type_info::type_name(r.value_type)
                ))
            };
            let t = match l.value_type {
                vt::TIMESTAMP_TZ if r.value_type == vt::TIME_TZ => return Err(unsupported()),
                vt::TIMESTAMP_TZ | vt::TIME => {
                    if r.value_type == vt::DATE {
                        vt::TIMESTAMP
                    } else {
                        l.value_type
                    }
                }
                vt::TIME_TZ if r.value_type == vt::TIME_TZ => return Err(unsupported()),
                vt::TIME_TZ => {
                    if r.value_type == vt::DATE {
                        vt::TIMESTAMP_TZ
                    } else {
                        l.value_type
                    }
                }
                vt::TIMESTAMP => {
                    if r.value_type == vt::TIME_TZ {
                        vt::TIMESTAMP_TZ
                    } else {
                        vt::TIMESTAMP
                    }
                }
                _ => return Err(unsupported()),
            };
            TypeInfo::get(t, 0, l.get_scale().max(r.get_scale()), None)
        }
        AtTimeZone | AtTimeZoneLocalInput | AtLocal => {
            // TimeZoneOperation.optimize
            let t = &args[0].type_info;
            match t.value_type {
                vt::TIMESTAMP | vt::TIMESTAMP_TZ => TypeInfo::get(vt::TIMESTAMP_TZ, -1, t.get_scale(), None),
                vt::TIME | vt::TIME_TZ => TypeInfo::get(vt::TIME_TZ, -1, t.get_scale(), None),
                _ => {
                    let mut b = args[0].sql.clone();
                    let offset = b.len();
                    b.push_str(" AT ");
                    match args.get(1) {
                        Some(r) => {
                            b.push_str("TIME ZONE ");
                            b.push_str(&r.sql);
                        }
                        None => b.push_str("LOCAL"),
                    }
                    return Err(crate::message::syntax_error_expected(&b, offset, "time, timestamp"));
                }
            }
        }
        RegexpLike | RegexpReplace | RegexpSubstr => {
            let (min, max) = match b {
                RegexpLike => (2, 3),
                RegexpReplace => (3, 6),
                _ => (2, 6),
            };
            if args.len() < min || args.len() > max {
                let range = format!("{min}..{max}");
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[b.name(), &range]));
            }
            if b == RegexpLike { TypeInfo::BOOLEAN } else { TypeInfo::VARCHAR }
        }
        SysGuid => TypeInfo::get(vt::VARBINARY, 16, 0, None),
        Identity { .. } | LastInsertId | LastIdentity { kind: 2 } => TypeInfo::BIGINT,
        LastIdentity { kind } => TypeInfo::get(vt::NUMERIC, if kind == 0 { 38 } else { 31 }, 0, None),
        SecureRand => match args[0].constant {
            Some(v) if !v.is_null() => TypeInfo::get(vt::VARBINARY, get_int(v)?.max(1) as i64, 0, None),
            _ => TypeInfo::VARBINARY,
        },
    })
}

/// VARCHAR with the argument's precision when it is a character string.
fn char_or_default(a: &Arg, _: i32) -> TypeInfo {
    let t = &a.type_info;
    if t.is_character_string() { TypeInfo::get(vt::VARCHAR, t.get_precision(), 0, None) } else { TypeInfo::VARCHAR }
}

/// `DataType.isBinaryStringOrSpecialBinaryType`.
fn is_binary_or_special(t: i32) -> bool {
    matches!(t, vt::BINARY | vt::VARBINARY | vt::BLOB | vt::JAVA_OBJECT | vt::UUID | vt::GEOMETRY | vt::JSON)
}

/// `BitFunction.checkArgType`.
fn check_bit_arg(a: &Arg) -> R<TypeInfo> {
    match a.type_info.value_type {
        vt::NULL | vt::BINARY | vt::VARBINARY | vt::TINYINT | vt::SMALLINT | vt::INTEGER | vt::BIGINT => {
            Ok(a.type_info.clone())
        }
        _ => Err(invalid_expression_type("bit function argument", &a.type_info, &a.sql)),
    }
}

fn is_binary_string(t: i32) -> bool {
    t == vt::BINARY || t == vt::VARBINARY
}

/// `BitFunction.getCommonType`.
fn bit_common_type(a1: &Arg, a2: &Arg) -> R<TypeInfo> {
    let (t1, t2) = (check_bit_arg(a1)?, check_bit_arg(a2)?);
    let (mut vt1, vt2) = (t1.value_type, t2.value_type);
    let bs = is_binary_string(vt1);
    if bs != is_binary_string(vt2) {
        return Err(DbException::get_invalid_value(
            "bit function parameters",
            &format!("{} vs {}", t1.sql(), t2.sql()),
        ));
    }
    if bs {
        let precision;
        if vt1 == vt::BINARY {
            let mut p = t1.declared_precision();
            if vt2 == vt::BINARY {
                p = p.max(t2.declared_precision());
            }
            precision = p;
        } else if vt2 == vt::BINARY {
            vt1 = vt::BINARY;
            precision = t2.declared_precision();
        } else {
            let (p1, p2) = (t1.declared_precision(), t2.declared_precision());
            precision = if p1 <= 0 || p2 <= 0 { -1 } else { p1.max(p2) };
        }
        return Ok(TypeInfo::get(vt1, precision, 0, None));
    }
    Ok(TypeInfo::get(vt1.max(vt2), -1, -1, None))
}

/// `BitFunction.optimizeNot`: BITNOT of a bitwise function is the complementary function.
pub fn not_of(b: Builtin) -> Option<Builtin> {
    use Builtin::*;
    Some(match b {
        BitAnd => BitNand,
        BitOr => BitNor,
        BitXor => BitXnor,
        BitNand => BitAnd,
        BitNor => BitOr,
        BitXnor => BitXor,
        _ => return None,
    })
}

/// `Value.getInt()`: `convertToInt(null)`, whose range errors name an empty column (`NUMERIC_VALUE_OUT_OF_RANGE_2`),
/// and a character string's `Integer.parseInt(value.trim())` (`ValueStringBase.getInt`), whose failure quotes the
/// string as it is.
pub fn get_int(v: &Value) -> R<i32> {
    if let Value::Varchar(s) | Value::Char(s) | Value::VarcharIgnorecase(s) = v {
        return s.trim().parse::<i32>().map_err(|_| DbException::get(message::DATA_CONVERSION_ERROR_1, &[s]));
    }
    match ops::convert_to(v, &TypeInfo::INTEGER, Conversion::Convert, Some(""))? {
        Value::Integer(i) => Ok(i),
        _ => Ok(0),
    }
}

/// `Value.getDouble()`.
pub fn get_double(v: &Value) -> R<f64> {
    match ops::convert_to(v, &TypeInfo::DOUBLE, Conversion::Convert, None)? {
        Value::Double(d) => Ok(d),
        _ => Ok(0.0),
    }
}

/// `Value.getSignum()`.
pub fn signum(v: &Value) -> R<i32> {
    Ok(match v {
        Value::Tinyint(x) => x.signum() as i32,
        Value::Smallint(x) => x.signum() as i32,
        Value::Integer(x) => x.signum(),
        Value::Bigint(x) => x.signum() as i32,
        Value::Double(d) => sign_f64(*d),
        Value::Real(f) => sign_f64(*f as f64),
        Value::Numeric { unscaled, scale } => BigDecimal::from_unscaled_bytes(unscaled, *scale).signum(),
        Value::Decfloat { special: 0, unscaled, scale } => BigDecimal::from_unscaled_bytes(unscaled, *scale).signum(),
        Value::Decfloat { special: -3, .. } => -1,
        Value::Decfloat { special: -2, .. } => 1,
        Value::Decfloat { .. } => 0,
        Value::Interval { negative, leading, remaining, .. } => {
            if *leading == 0 && *remaining == 0 {
                0
            } else if *negative {
                -1
            } else {
                1
            }
        }
        other => {
            let d = get_double(other)?;
            sign_f64(d)
        }
    })
}

/// `Double.compare(d, 0)` as H2's `ValueDouble.getSignum` (`value == 0 || Double.isNaN(value) ? 0 : ...`).
fn sign_f64(d: f64) -> i32 {
    if d == 0.0 || d.is_nan() {
        0
    } else if d < 0.0 {
        -1
    } else {
        1
    }
}

fn invalid_double(param: &str, d: f64) -> DbException {
    DbException::get_invalid_value(param, &java_double_to_string(d))
}

/// `getValue(session)` of a function whose arguments are evaluated (`v`) and whose type `t` was set by
/// [`result_type`]. NULL handling of the shape is done by the caller.
pub fn eval(b: Builtin, v: &[Value], t: &TypeInfo) -> R<Value> {
    // ValueDouble.get / ValueReal.get: -0.0 is 0.0
    Ok(match eval_raw(b, v, t)? {
        Value::Double(d) => Value::Double(d + 0.0),
        Value::Real(f) => Value::Real(f + 0.0),
        x => x,
    })
}

fn eval_raw(b: Builtin, v: &[Value], t: &TypeInfo) -> R<Value> {
    use Builtin::*;
    // getTraceSQL() of the function (exact for constant arguments, which is when H2 reports it while preparing)
    let trace_sql = || format!("{}({})", b.name(), v.iter().map(ops::get_trace_sql).collect::<Vec<_>>().join(", "));
    Ok(match b {
        Java(j) => crate::schema::function_alias::call(j.method, v)?,
        ToChar => {
            let format = match v.get(1) {
                None => None,
                Some(x) => Some(get_string(x)?),
            };
            Value::Varchar(super::to_char::to_char(&v[0], format.as_deref())?)
        }
        DateTimeFormat { parse } => {
            let format = get_string(&v[1])?;
            let opt = |i: usize| -> R<Option<String>> {
                match v.get(i) {
                    None | Some(Value::Null) => Ok(None),
                    Some(x) => Ok(Some(get_string(x)?)),
                }
            };
            // the time zone is read only with a locale
            let (locale, tz) = match opt(2)? {
                Some(l) => (Some(l), opt(3)?),
                None => (None, None),
            };
            if parse {
                super::date_time_format::parse_date_time(
                    &get_string(&v[0])?,
                    &format,
                    locale.as_deref(),
                    tz.as_deref(),
                )?
            } else {
                Value::Varchar(super::date_time_format::format_date_time(
                    &v[0],
                    &format,
                    locale.as_deref(),
                    tz.as_deref(),
                )?)
            }
        }
        CastTemplate { target } => {
            use super::interval_op::is_date_time_type;
            use crate::util::date_time_template::DateTimeTemplate;
            let is_character_string_type = |t: i32| TypeInfo::of(t).is_character_string();
            let (source, template) = (ops::value_type(&v[0]), get_string(&v[1])?);
            if is_date_time_type(source) && is_character_string_type(target) {
                match DateTimeTemplate::of(&template)?.format(&v[0])? {
                    Some(s) => Value::Varchar(s),
                    None => Value::Null,
                }
            } else if is_character_string_type(source) && is_date_time_type(target) {
                DateTimeTemplate::of(&template)?.parse(&get_string(&v[0])?, target)?
            } else {
                // DbException.getUnsupportedException: H2's own answer, not a gap of the port
                let what = format!(
                    "CAST with template from {} to {}",
                    ops::type_of(&v[0]).sql(),
                    crate::value::type_info::type_name(target)
                );
                return Err(DbException::get(message::FEATURE_NOT_SUPPORTED_1, &[&what]));
            }
        }
        Sin | Cos | Tan | Cot | Sinh | Cosh | Tanh | Asin | Acos | Atan | Log10 | Ln | Exp | Sqrt | Degrees
        | Radians => {
            let d = get_double(&v[0])?;
            Value::Double(match b {
                Sin => libm::sin(d),
                Cos => libm::cos(d),
                Tan => libm::tan(d),
                Cot => {
                    let t = libm::tan(d);
                    if t == 0.0 {
                        return Err(DbException::get(message::DIVISION_BY_ZERO_1, &[&trace_sql()]));
                    }
                    1.0 / t
                }
                Sinh => libm::sinh(d),
                Cosh => libm::cosh(d),
                Tanh => libm::tanh(d),
                Asin => {
                    if !(-1.0..=1.0).contains(&d) {
                        return Err(invalid_double("ASIN() argument", d));
                    }
                    libm::asin(d)
                }
                Acos => {
                    if !(-1.0..=1.0).contains(&d) {
                        return Err(invalid_double("ACOS() argument", d));
                    }
                    libm::acos(d)
                }
                Atan => libm::atan(d),
                Log10 => {
                    if d <= 0.0 {
                        return Err(invalid_double("LOG10() argument", d));
                    }
                    libm::log10(d)
                }
                Ln => {
                    if d <= 0.0 {
                        return Err(invalid_double("LN() argument", d));
                    }
                    d.ln()
                }
                Exp => libm::exp(d),
                Sqrt => d.sqrt(),
                // Math.toDegrees / toRadians
                Degrees => d * (180.0 / std::f64::consts::PI),
                _ => d * (std::f64::consts::PI / 180.0),
            })
        }
        Atan2 | Log { .. } | Power => {
            let (mut d1, mut d2) = (get_double(&v[0])?, get_double(&v[1])?);
            Value::Double(match b {
                Atan2 => libm::atan2(d1, d2),
                Power => java_pow(d1, d2),
                Log { swap } => {
                    if swap {
                        std::mem::swap(&mut d1, &mut d2);
                    }
                    if d2 <= 0.0 {
                        return Err(invalid_double("LOG() argument", d2));
                    }
                    if d1 <= 0.0 || d1 == 1.0 {
                        return Err(invalid_double("LOG() base", d1));
                    }
                    if d1 == std::f64::consts::E {
                        d2.ln()
                    } else if d1 == 10.0 {
                        libm::log10(d2)
                    } else {
                        d2.ln() / d1.ln()
                    }
                }
                _ => unreachable!(),
            })
        }
        RoundMagic => Value::Double(round_magic(get_double(&v[0])?)),
        Sign => Value::Integer(signum(&v[0])?),
        BitGet => bit_get(&v[0], ops::get_long(&v[1])?)?,
        BitCount => bit_count(&v[0])?,
        Lshift => shift(&v[0], ops::get_long(&v[1])?, false)?,
        Rshift => {
            let offset = ops::get_long(&v[1])?;
            shift(&v[0], if offset != i64::MIN { -offset } else { i64::MAX }, false)?
        }
        Ulshift => shift(&v[0], ops::get_long(&v[1])?, true)?,
        Urshift => shift(&v[0], ops::get_long(&v[1])?.wrapping_neg(), true)?,
        RotateLeft => rotate(&v[0], ops::get_long(&v[1])?, false)?,
        RotateRight => rotate(&v[0], ops::get_long(&v[1])?, true)?,
        BitAnd | BitOr | BitXor | BitNot | BitNand | BitNor | BitXnor => bitwise(b, t, &v[0], v.get(1))?,
        Rand | SecureRand => return Err(DbException::internal("session function evaluated without a session")),
        _ => return string_function(b, v, t),
    })
}

/// `Math.pow` (Java's special cases agree with IEEE `pow` except that `pow(1, NaN)` / `pow(NaN, 0)` differ).
fn java_pow(a: f64, b: f64) -> f64 {
    if b.is_nan() {
        return f64::NAN;
    }
    if b == 0.0 {
        return 1.0;
    }
    if a.is_nan() {
        return f64::NAN;
    }
    if (a == 1.0 || a == -1.0) && b.is_infinite() {
        return f64::NAN;
    }
    libm::pow(a, b)
}

/// `MathFunction.roundMagic`.
fn round_magic(d: f64) -> f64 {
    if d < 0.000_000_000_000_1 && d > -0.000_000_000_000_1 {
        return 0.0;
    }
    if !(-1_000_000_000_000f64..=1_000_000_000_000f64).contains(&d) {
        return d;
    }
    let mut s: Vec<char> = java_double_to_string(d).chars().collect();
    if s.contains(&'E') {
        return d;
    }
    let mut len = s.len();
    if len < 16 {
        return d;
    }
    let dot = s.iter().position(|c| *c == '.').map_or(-1, |p| p as i64);
    if dot > len as i64 - 3 {
        return d;
    }
    s.truncate(len - 2);
    len -= 2;
    let (c1, c2, c3) = (s[len - 2], s[len - 3], s[len - 4]);
    if c1 == '0' && c2 == '0' && c3 == '0' {
        s[len - 1] = '0';
    } else if c1 == '9' && c2 == '9' && c3 == '9' {
        s[len - 1] = '9';
        s.extend(['9', '9', '9']);
    }
    s.iter().collect::<String>().parse().unwrap_or(d)
}

fn bit_param_error(v: &Value) -> DbException {
    DbException::get_invalid_value("bit function parameter", &ops::get_trace_sql(v))
}

fn bytes_of(v: &Value) -> Option<&[u8]> {
    match v {
        Value::Binary(b) | Value::Varbinary(b) => Some(b),
        _ => None,
    }
}

fn same_binary(v: &Value, bytes: Vec<u8>) -> Value {
    if matches!(v, Value::Binary(_)) { Value::Binary(bytes) } else { Value::Varbinary(bytes) }
}

/// `BitFunction.bitGet`.
fn bit_get(v1: &Value, mut offset: i64) -> R<Value> {
    let b = if offset >= 0 {
        match v1 {
            Value::Binary(bytes) | Value::Varbinary(bytes) => {
                let bit = (offset & 7) as u32;
                offset >>= 3;
                offset < bytes.len() as i64 && (bytes[offset as usize] & (1u8 << bit)) != 0
            }
            Value::Tinyint(x) => offset < 8 && (*x as i32 & (1 << offset)) != 0,
            Value::Smallint(x) => offset < 16 && (*x as i32 & (1 << offset)) != 0,
            Value::Integer(x) => offset < 32 && (*x & (1 << offset)) != 0,
            // Java masks the shift distance of a long to 6 bits
            Value::Bigint(x) => (*x & (1i64 << (offset & 63))) != 0,
            other => return Err(bit_param_error(other)),
        }
    } else {
        false
    };
    Ok(Value::Boolean(b))
}

/// `BitFunction.bitCount`.
fn bit_count(v1: &Value) -> R<Value> {
    let c = match v1 {
        Value::Binary(b) | Value::Varbinary(b) => b.iter().map(|x| x.count_ones() as i64).sum(),
        Value::Tinyint(x) => (*x as u8).count_ones() as i64,
        Value::Smallint(x) => (*x as u16).count_ones() as i64,
        Value::Integer(x) => x.count_ones() as i64,
        Value::Bigint(x) => x.count_ones() as i64,
        other => return Err(bit_param_error(other)),
    };
    Ok(Value::Bigint(c))
}

/// `BitFunction.shift`.
fn shift(v1: &Value, offset: i64, unsigned: bool) -> R<Value> {
    if offset == 0 {
        return Ok(v1.clone());
    }
    Ok(match v1 {
        Value::Binary(bytes) | Value::Varbinary(bytes) => {
            let length = bytes.len();
            if length == 0 {
                return Ok(v1.clone());
            }
            let mut out = vec![0u8; length];
            let bits = 8 * length as i64;
            if offset > -bits && offset < bits {
                if offset > 0 {
                    let n_bytes = (offset >> 3) as usize;
                    let n_bits = (offset & 7) as u32;
                    if n_bits == 0 {
                        out[..length - n_bytes].copy_from_slice(&bytes[n_bytes..]);
                    } else {
                        let n_bits2 = 8 - n_bits;
                        let (mut dst, mut src) = (0usize, n_bytes);
                        let last = length - 1;
                        while src < last {
                            out[dst] = (bytes[src] << n_bits) | (bytes[src + 1] >> n_bits2);
                            dst += 1;
                            src += 1;
                        }
                        out[dst] = bytes[src] << n_bits;
                    }
                } else {
                    let offset = -offset;
                    let n_bytes = (offset >> 3) as usize;
                    let n_bits = (offset & 7) as u32;
                    if n_bits == 0 {
                        out[n_bytes..].copy_from_slice(&bytes[..length - n_bytes]);
                    } else {
                        let n_bits2 = 8 - n_bits;
                        let (mut dst, mut src) = (n_bytes, 0usize);
                        out[dst] = bytes[src] >> n_bits;
                        dst += 1;
                        while dst < length {
                            out[dst] = (bytes[src] << n_bits2) | (bytes[src + 1] >> n_bits);
                            dst += 1;
                            src += 1;
                        }
                    }
                }
            }
            same_binary(v1, out)
        }
        Value::Tinyint(x) => Value::Tinyint(shift_bits(*x as i64, 8, offset, unsigned) as i8),
        Value::Smallint(x) => Value::Smallint(shift_bits(*x as i64, 16, offset, unsigned) as i16),
        Value::Integer(x) => Value::Integer(shift_bits(*x as i64, 32, offset, unsigned) as i32),
        Value::Bigint(x) => Value::Bigint(shift_bits(*x, 64, offset, unsigned)),
        other => return Err(bit_param_error(other)),
    })
}

/// The integer cases of `BitFunction.shift` for a `width`-bit value (sign-extended in `v`).
fn shift_bits(v: i64, width: i64, offset: i64, unsigned: bool) -> i64 {
    let mask: u64 = if width == 64 { u64::MAX } else { (1u64 << width) - 1 };
    if offset >= width {
        return 0;
    }
    if offset > -width {
        if offset > 0 {
            let r = ((v as u64) << offset) & mask;
            sign_extend(r, width)
        } else if unsigned {
            let r = ((v as u64) & mask) >> (-offset);
            sign_extend(r, width)
        } else {
            v >> (-offset)
        }
    } else if unsigned {
        0
    } else {
        v >> (width - 1)
    }
}

fn sign_extend(r: u64, width: i64) -> i64 {
    if width == 64 {
        r as i64
    } else {
        let s = 64 - width;
        ((r << s) as i64) >> s
    }
}

/// `BitFunction.rotate`.
fn rotate(v1: &Value, offset: i64, right: bool) -> R<Value> {
    Ok(match v1 {
        Value::Binary(bytes) | Value::Varbinary(bytes) => {
            let length = bytes.len();
            if length == 0 {
                return Ok(v1.clone());
            }
            let bit_length = (length as i64) << 3;
            let mut offset = offset % bit_length;
            if right {
                offset = -offset;
            }
            if offset == 0 {
                return Ok(v1.clone());
            } else if offset < 0 {
                offset += bit_length;
            }
            let mut out = vec![0u8; length];
            let n_bytes = (offset >> 3) as usize;
            let n_bits = (offset & 7) as u32;
            if n_bits == 0 {
                out[..length - n_bytes].copy_from_slice(&bytes[n_bytes..]);
                out[length - n_bytes..].copy_from_slice(&bytes[..n_bytes]);
            } else {
                let n_bits2 = 8 - n_bits;
                let mut src = n_bytes;
                for o in out.iter_mut() {
                    let next = (src + 1) % length;
                    *o = (bytes[src] << n_bits) | (bytes[next] >> n_bits2);
                    src = next;
                }
            }
            same_binary(v1, out)
        }
        Value::Tinyint(x) => {
            let mut o = offset as i32;
            if right {
                o = -o;
            }
            o &= 7;
            if o == 0 {
                return Ok(v1.clone());
            }
            Value::Tinyint((*x as u8).rotate_left(o as u32) as i8)
        }
        Value::Smallint(x) => {
            let mut o = offset as i32;
            if right {
                o = -o;
            }
            o &= 15;
            if o == 0 {
                return Ok(v1.clone());
            }
            Value::Smallint((*x as u16).rotate_left(o as u32) as i16)
        }
        Value::Integer(x) => {
            let mut o = offset as i32;
            if right {
                o = -o;
            }
            Value::Integer(x.rotate_left((o & 31) as u32))
        }
        Value::Bigint(x) => {
            let mut o = offset as i32;
            if right {
                o = -o;
            }
            Value::Bigint(x.rotate_left((o & 63) as u32))
        }
        other => return Err(bit_param_error(other)),
    })
}

/// `BitFunction.getBitwise`.
pub fn bitwise(b: Builtin, t: &TypeInfo, v1: &Value, v2: Option<&Value>) -> R<Value> {
    use Builtin::*;
    if t.value_type < vt::TINYINT {
        // getBinaryString
        let bytes = if b == BitNot {
            bytes_of(v1).unwrap_or_default().iter().map(|x| !x).collect()
        } else {
            let (mut b1, mut b2) = (bytes_of(v1).unwrap_or_default(), v2.and_then(bytes_of).unwrap_or_default());
            if b1.len() > b2.len() {
                std::mem::swap(&mut b1, &mut b2);
            }
            let (mut min, mut max) = (b1.len(), b2.len());
            let limit = t.get_precision().clamp(0, i32::MAX as i64) as usize;
            if min > limit {
                min = limit;
                max = limit;
            } else if max > limit {
                max = limit;
            }
            let mut out = vec![0u8; max];
            for i in 0..min {
                out[i] = match b {
                    BitAnd => b1[i] & b2[i],
                    BitOr => b1[i] | b2[i],
                    BitXor => b1[i] ^ b2[i],
                    BitNand => !(b1[i] & b2[i]),
                    BitNor => !(b1[i] | b2[i]),
                    _ => !(b1[i] ^ b2[i]),
                };
            }
            for i in min..max {
                out[i] = match b {
                    BitAnd => 0,
                    BitOr | BitXor => b2[i],
                    BitNand => 0xff,
                    _ => !b2[i],
                };
            }
            out
        };
        return Ok(if t.value_type == vt::BINARY { Value::Binary(bytes) } else { Value::Varbinary(bytes) });
    }
    let l1 = ops::get_long(v1)?;
    let l2 = match v2 {
        Some(x) => ops::get_long(x)?,
        None => 0,
    };
    let r = match b {
        BitAnd => l1 & l2,
        BitOr => l1 | l2,
        BitXor => l1 ^ l2,
        BitNot => !l1,
        BitNand => !(l1 & l2),
        BitNor => !(l1 | l2),
        _ => !(l1 ^ l2),
    };
    Ok(match t.value_type {
        vt::TINYINT => Value::Tinyint(r as i8),
        vt::SMALLINT => Value::Smallint(r as i16),
        vt::INTEGER => Value::Integer(r as i32),
        _ => Value::Bigint(r),
    })
}

/// `java.util.Random` (a 48-bit linear congruential generator), as `SessionLocal.getRandom()` returns it.
#[derive(Clone, Debug)]
pub struct JavaRandom {
    seed: i64,
}

const MULTIPLIER: i64 = 0x5DEECE66D;
const ADDEND: i64 = 0xB;
const MASK: i64 = (1 << 48) - 1;

impl JavaRandom {
    pub fn new(seed: i64) -> JavaRandom {
        JavaRandom { seed: (seed ^ MULTIPLIER) & MASK }
    }

    /// An unseeded generator (`new Random()`): seeded from the clock and a counter.
    pub fn unseeded() -> JavaRandom {
        use std::sync::atomic::{AtomicI64, Ordering};
        static UNIQUIFIER: AtomicI64 = AtomicI64::new(8682522807148012);
        let u = UNIQUIFIER.load(Ordering::Relaxed).wrapping_mul(1181783497276652981);
        UNIQUIFIER.store(u, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        JavaRandom::new(u.wrapping_mul(1181783497276652981) ^ nanos)
    }

    pub fn set_seed(&mut self, seed: i64) {
        self.seed = (seed ^ MULTIPLIER) & MASK;
    }

    fn next(&mut self, bits: u32) -> i32 {
        self.seed = (self.seed.wrapping_mul(MULTIPLIER).wrapping_add(ADDEND)) & MASK;
        (self.seed >> (48 - bits)) as i32
    }

    pub fn next_double(&mut self) -> f64 {
        let hi = (self.next(26) as i64) << 27;
        let lo = self.next(27) as i64;
        (hi + lo) as f64 * (1.0f64 / (1u64 << 53) as f64)
    }

    pub fn next_bytes(&mut self, out: &mut [u8]) {
        let mut i = 0;
        while i < out.len() {
            let mut rnd = self.next(32);
            let n = (out.len() - i).min(4);
            for _ in 0..n {
                out[i] = rnd as u8;
                rnd >>= 8;
                i += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_random_matches_java() {
        // new Random(1).nextDouble(), then the next one (functions/numeric/rand.sql)
        let mut r = JavaRandom::new(1);
        assert_eq!(java_double_to_string(r.next_double()), "0.7308781907032909");
        assert_eq!(java_double_to_string(r.next_double()), "0.41008081149220166");
    }

    #[test]
    fn round_magic_as_h2() {
        assert_eq!(java_double_to_string(round_magic(3.11f64 - 3.1)), "0.01");
        assert_eq!(java_double_to_string(round_magic(2000000000000.0)), "2.0E12");
    }
}

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn string(u: &[u16]) -> String {
    String::from_utf16_lossy(u)
}

fn get_string(v: &Value) -> R<String> {
    ops::string_of(v)
}

/// `Value.getBytesNoCopy()`.
fn get_bytes(v: &Value) -> R<Vec<u8>> {
    Ok(match v {
        Value::Binary(b) | Value::Varbinary(b) | Value::JavaObject(b) | Value::Geometry(b) | Value::Json(b) => {
            b.clone()
        }
        Value::Blob { data: crate::value::LobData::Small(b), .. } => b.clone(),
        Value::Uuid { high, low } => {
            let mut b = high.to_be_bytes().to_vec();
            b.extend(low.to_be_bytes());
            b
        }
        Value::Varchar(s) | Value::Char(s) | Value::VarcharIgnorecase(s) => s.as_bytes().to_vec(),
        other => match ops::convert_to(other, &TypeInfo::VARBINARY, Conversion::Convert, None)? {
            Value::Varbinary(b) => b,
            _ => Vec::new(),
        },
    })
}

/// `Value.octetLength()`.
fn octet_length(v: &Value) -> R<i64> {
    Ok(match v {
        Value::Blob { octet_length, .. } | Value::Clob { octet_length, .. } => *octet_length,
        Value::Binary(b) | Value::Varbinary(b) | Value::JavaObject(b) | Value::Geometry(b) | Value::Json(b) => {
            b.len() as i64
        }
        Value::Uuid { .. } => 16,
        other => get_string(other)?.len() as i64,
    })
}

fn varchar(s: String) -> Value {
    // ValueVarchar.get(s, session): an empty string is NULL where the mode treats it so
    if s.is_empty() && crate::util::date_time::current_mode().treat_empty_strings_as_null {
        return Value::Null;
    }
    Value::Varchar(s)
}

/// The string functions (`StringFunction1`, `StringFunction`, `StringFunction2`, `TrimFunction`,
/// `LengthFunction`, `SoundexFunction`, `XMLFunction`). Values may be NULL only for the `CustomN` shapes.
fn string_function(b: Builtin, v: &[Value], t: &TypeInfo) -> R<Value> {
    use Builtin::*;
    let null = |i: usize| v.get(i).is_some_and(Value::is_null);
    Ok(match b {
        Ascii => {
            let u = units(&get_string(&v[0])?);
            match u.first() {
                None => Value::Null,
                Some(c) => Value::Integer(*c as i32),
            }
        }
        Char => varchar(string(&[get_int(&v[0])? as u16])),
        StringEncode => {
            let mut out = Vec::new();
            crate::util::string_utils::java_encode(&units(&get_string(&v[0])?), &mut out, false);
            varchar(string(&out))
        }
        StringDecode => varchar(string(&crate::util::string_utils::java_decode(&units(&get_string(&v[0])?))?)),
        StringToUtf8 => Value::Varbinary(get_string(&v[0])?.into_bytes()),
        Utf8ToString => varchar(String::from_utf8_lossy(&get_bytes(&v[0])?).into_owned()),
        HexToRaw { oracle } => {
            let s = get_string(&v[0])?;
            if oracle {
                return crate::mvstore::data_utils::convert_hex_to_bytes(&s)
                    .map(Value::Varbinary)
                    .map_err(|_| DbException::get(message::HEX_STRING_WRONG_1, &[&s]));
            }
            let u = units(&s);
            if u.len() % 4 != 0 {
                return Err(DbException::get(message::DATA_CONVERSION_ERROR_1, &[&s]));
            }
            let mut out = Vec::with_capacity(u.len() / 4);
            for chunk in u.chunks(4) {
                let part = string(chunk);
                match u16::from_str_radix(&part, 16) {
                    Ok(c) if !part.starts_with('+') && !part.starts_with('-') => out.push(c),
                    _ => return Err(DbException::get(message::DATA_CONVERSION_ERROR_1, &[&s])),
                }
            }
            varchar(string(&out))
        }
        RawToHex { oracle } => {
            if is_binary_or_special(ops::value_type(&v[0])) {
                return Ok(varchar(crate::mvstore::data_utils::convert_bytes_to_hex(&get_bytes(&v[0])?)));
            }
            let s = get_string(&v[0])?;
            if oracle {
                return Ok(varchar(crate::mvstore::data_utils::convert_bytes_to_hex(s.as_bytes())));
            }
            varchar(units(&s).iter().map(|c| format!("{c:04x}")).collect())
        }
        Space => varchar(" ".repeat(get_int(&v[0])?.max(0) as usize)),
        QuoteIdent => {
            let mut out = String::new();
            crate::util::string_utils::quote_identifier(&mut out, &get_string(&v[0])?);
            varchar(out)
        }
        Locate => {
            if null(0) || null(1) || null(2) {
                return Ok(Value::Null);
            }
            let start = match v.get(2) {
                Some(x) => get_int(x)?,
                None => 1,
            };
            Value::Integer(locate(&units(&get_string(&v[0])?), &units(&get_string(&v[1])?), start))
        }
        Insert => {
            // StringFunction.INSERT: NULL start or length leave the first argument as it is
            if null(1) || null(2) {
                return Ok(v[0].clone());
            }
            let s1 = if null(0) { None } else { Some(units(&get_string(&v[0])?)) };
            let s2 = if null(3) { None } else { Some(units(&get_string(&v[3])?)) };
            match insert(s1, get_int(&v[1])?, get_int(&v[2])?, s2) {
                Some(u) => varchar(string(&u)),
                None => Value::Null,
            }
        }
        Lpad | Rpad => {
            if null(0) || null(1) || null(2) {
                return Ok(Value::Null);
            }
            let padding = match v.get(2) {
                Some(x) => Some(get_string(x)?),
                None => None,
            };
            varchar(pad(&get_string(&v[0])?, get_int(&v[1])?, padding.as_deref(), b == Rpad))
        }
        Translate { db2 } => {
            if null(0) || null(1) || null(2) {
                return Ok(Value::Null);
            }
            let (mut matching, mut replacement) = (get_string(&v[1])?, get_string(&v[2])?);
            if db2 {
                std::mem::swap(&mut matching, &mut replacement);
            }
            varchar(string(&translate(&units(&get_string(&v[0])?), &units(&matching), &units(&replacement))))
        }
        Replace { oracle } => {
            if null(0) || null(1) {
                return Ok(Value::Null);
            }
            let after = match v.get(2) {
                Some(x) if x.is_null() && !oracle => return Ok(Value::Null),
                Some(x) if x.is_null() => String::new(),
                Some(x) => get_string(x)?,
                None => String::new(),
            };
            let (text, before) = (get_string(&v[0])?, get_string(&v[1])?);
            varchar(if before.is_empty() { text } else { text.replace(&before, &after) })
        }
        Substring { empty_null } => {
            let binary = matches!(v[0], Value::Binary(_) | Value::Varbinary(_) | Value::Blob { .. });
            let (bytes, text) =
                if binary { (get_bytes(&v[0])?, Vec::new()) } else { (Vec::new(), units(&get_string(&v[0])?)) };
            let sl = if binary { bytes.len() } else { text.len() } as i64;
            let mut start = get_int(&v[1])? as i64;
            if start == 0 {
                start = 1;
            } else if start < 0 {
                start = sl + start + 1;
            }
            let mut end = match v.get(2) {
                None => (sl + 1).max(start),
                Some(x) => start + get_int(x)? as i64,
            };
            start = start.max(1);
            end = end.min(sl + 1);
            if start > sl || end <= start {
                return Ok(if binary {
                    Value::Varbinary(Vec::new())
                } else if empty_null {
                    Value::Null
                } else {
                    varchar(String::new())
                });
            }
            let (a, z) = ((start - 1) as usize, (end - 1) as usize);
            if binary { Value::Varbinary(bytes[a..z].to_vec()) } else { varchar(string(&text[a..z])) }
        }
        Left | Right | Repeat => {
            let s = units(&get_string(&v[0])?);
            let mut count = get_int(&v[1])?;
            if count <= 0 {
                return Ok(varchar(String::new()));
            }
            let len = s.len() as i32;
            match b {
                Left => varchar(string(&s[..count.min(len) as usize])),
                Right => {
                    count = count.min(len);
                    varchar(string(&s[(len - count) as usize..]))
                }
                _ => varchar(string(&s).repeat(count as usize)),
            }
        }
        Trim { flags } => {
            let characters = match v.get(1) {
                Some(x) => get_string(x)?,
                None => " ".to_string(),
            };
            varchar(trim(&get_string(&v[0])?, flags & 1 != 0, flags & 2 != 0, &characters))
        }
        OctetLength => Value::Bigint(octet_length(&v[0])?),
        BitLength => Value::Bigint(octet_length(&v[0])? * 8),
        Soundex => varchar(String::from_utf8_lossy(&soundex(&units(&get_string(&v[0])?))).into_owned()),
        Difference => {
            let (a, c) = (soundex(&units(&get_string(&v[0])?)), soundex(&units(&get_string(&v[1])?)));
            Value::Integer((0..4).filter(|i| a[*i] == c[*i]).count() as i32)
        }
        Signal => {
            // SignalFunction.getValue: SQLSTATE of five digits or upper-case letters, not of class 00
            let state = get_string(&v[0])?;
            let valid = state.len() == 5 && state.bytes().all(|c| c.is_ascii_digit() || c.is_ascii_uppercase());
            if state.starts_with("00") || !valid {
                return Err(DbException::get_invalid_value("SQLSTATE", &state));
            }
            return Err(DbException::from_user(&state, &get_string(&v[1])?));
        }
        XmlStartDoc => varchar("<?xml version=\"1.0\"?>\n".to_string()),
        Greatest { ignore_nulls } | Least { ignore_nulls } => {
            // CoalesceFunction.greatestOrLeast: `x` holds the pending value whose comparison was unknown (NULL fields)
            let greatest = matches!(b, Greatest { .. });
            let test = |o: std::cmp::Ordering| if greatest { o.is_lt() } else { o.is_gt() };
            let (mut best, mut x): (Value, Option<Value>) = (Value::Null, None);
            let l = v.len();
            for (i, v2) in v.into_iter().enumerate() {
                if v2.is_null() {
                    if !ignore_nulls {
                        return Ok(Value::Null);
                    }
                    continue;
                }
                let v2 = ops::convert_to(&v2, t, Conversion::Convert, None)?;
                if best.is_null() {
                    match x.take() {
                        None => best = v2,
                        Some(p) => match ops::compare_with_null_for(&p, &v2, false)? {
                            None => x = Some(ops::get_with_null(p, v2)),
                            Some(o) if test(o) => best = v2,
                            Some(_) => x = Some(p),
                        },
                    }
                } else {
                    match ops::compare_with_null_for(&best, &v2, false)? {
                        None => {
                            if i + 1 == l {
                                return Ok(Value::Null);
                            }
                            x = Some(ops::get_with_null(std::mem::replace(&mut best, Value::Null), v2));
                        }
                        Some(o) if test(o) => best = v2,
                        Some(_) => {}
                    }
                }
            }
            best
        }
        Hash => {
            let iterations = match v.get(2) {
                Some(x) => get_int(x)?,
                None => 1,
            };
            hash(&get_string(&v[0])?, &v[1], iterations)?
        }
        OraHash => {
            let bucket = match v.get(1) {
                Some(x) => ops::get_long(x)?,
                None => 0xffff_ffff,
            };
            let seed = match v.get(2) {
                Some(x) => ops::get_long(x)?,
                None => 0,
            };
            if bucket as u64 & 0xffff_ffff_0000_0000 != 0 {
                return Err(DbException::get_invalid_value("bucket", &bucket.to_string()));
            }
            if seed as u64 & 0xffff_ffff_0000_0000 != 0 {
                return Err(DbException::get_invalid_value("seed", &seed.to_string()));
            }
            use sha1::Digest;
            let mut md = sha1::Sha1::new();
            md.update(hash_input(&v[0])?);
            if seed != 0 {
                md.update((seed as i32).to_be_bytes());
            }
            let d = md.finalize();
            let hc = i64::from_be_bytes(d[..8].try_into().unwrap());
            Value::Bigint((hc & i64::MAX) % (bucket + 1))
        }
        Compress => {
            let algorithm = match v.get(1) {
                Some(a) => Some(get_string(a)?),
                None => None,
            };
            Value::Varbinary(compress_tool(&get_bytes(&v[0])?, algorithm.as_deref())?)
        }
        Expand => Value::Varbinary(expand_tool(&get_bytes(&v[0])?)?),
        Encrypt | Decrypt => {
            Value::Varbinary(crypt(&get_string(&v[0])?, &get_bytes(&v[1])?, &get_bytes(&v[2])?, b == Encrypt)?)
        }
        TruncateValue => truncate_value(&v[0], ops::get_long(&v[1])?, ops::get_boolean(&v[2])?.unwrap_or(false))?,
        Len => {
            // FunctionsMSSQLServer.LEN: CHAR without its trailing spaces
            let s = units(&get_string(&v[0])?);
            let n = if matches!(v[0], Value::Char(_)) {
                s.iter().rposition(|c| *c != b' ' as u16).map_or(0, |i| i + 1)
            } else {
                s.len()
            };
            Value::Bigint(n as i64)
        }
        MysqlUnixTimestamp => match v.first() {
            Some(x) if x.is_null() => Value::Null,
            x => super::mysql_functions::unix_timestamp(x)?,
        },
        MysqlFromUnixTime => {
            if v.iter().any(Value::is_null) {
                return Ok(Value::Null);
            }
            let format = match v.get(1) {
                None => None,
                Some(f) => Some(get_string(f)?),
            };
            super::mysql_functions::from_unix_time(get_int(&v[0])?, format.as_deref())?
        }
        MysqlDate => {
            if v[0].is_null() {
                return Ok(Value::Null);
            }
            super::mysql_functions::date(&v[0])?
        }
        AddMonths => {
            // FunctionsOracle.ADD_MONTHS: DateTimeFunction.dateadd(MONTH, v1.getInt(), v0)
            if v[0].is_null() || v[1].is_null() {
                return Ok(Value::Null);
            }
            let ts = ops::convert_to(&v[0], &TypeInfo::TIMESTAMP, Conversion::Convert, None)?;
            crate::expression::date_time_fn::dateadd(
                crate::expression::date_time_fn::MONTH,
                get_int(&v[1])? as i64,
                &ts,
            )?
        }
        RegexpLike | RegexpReplace | RegexpSubstr => return regexp_function(b, v),
        AtTimeZone | AtTimeZoneLocalInput | AtLocal => return at_time_zone(v, t),
        TimeMultiply { divide } => {
            let nanos = match &v[0] {
                Value::Time(n) => *n,
                other => return Err(DbException::internal(&format!("TIME expected: {other:?}"))),
            };
            let d = get_double(&v[1])?;
            // (long) (nanos * d): Java's saturating conversion
            let n = if divide { nanos as f64 / d } else { nanos as f64 * d } as i64;
            if !(0..crate::util::date_time::NANOS_PER_DAY).contains(&n) {
                return Err(DbException::get(
                    message::INVALID_DATETIME_CONSTANT_2,
                    &["TIME", &{
                        let mut b = String::new();
                        crate::util::date_time::append_time(&mut b, n);
                        b
                    }],
                ));
            }
            Value::Time(n)
        }
        DatePlusTime => {
            use crate::util::date_time as dt;
            let mut l = v[0].clone();
            let r = &v[1];
            match (&l, r) {
                (Value::Time(n), Value::Date(d)) => return Ok(Value::Timestamp { date_value: *d, time_nanos: *n }),
                (Value::TimeTz { nanos, offset_seconds }, Value::Date(d)) => {
                    return Ok(Value::TimestampTz {
                        date_value: *d,
                        time_nanos: *nanos,
                        offset_seconds: *offset_seconds,
                    });
                }
                (Value::Timestamp { date_value, time_nanos }, Value::TimeTz { offset_seconds, .. }) => {
                    l = Value::TimestampTz {
                        date_value: *date_value,
                        time_nanos: *time_nanos,
                        offset_seconds: *offset_seconds,
                    };
                }
                _ => {}
            }
            let (mut date_value, time_nanos) = dt::date_and_time_from_value(&l)?;
            let mut time_nanos = time_nanos
                + match r {
                    Value::Time(n) | Value::TimeTz { nanos: n, .. } => *n,
                    _ => 0,
                };
            if time_nanos >= dt::NANOS_PER_DAY {
                time_nanos -= dt::NANOS_PER_DAY;
                date_value = dt::increment_date_value(date_value);
            }
            dt::date_time_to_value(&l, date_value, time_nanos)
        }
        FormatJson => format_json(&v[0])?,
        IsJson { not, unique, item, .. } => {
            if v[0].is_null() {
                return Ok(Value::Null);
            }
            Value::Boolean(is_json(&v[0], not, unique, item))
        }
        JsonObject { absent_on_null, unique } => {
            let mut out = vec![b'{'];
            for pair in v.chunks(2) {
                let Some(name) = (if pair[0].is_null() { None } else { Some(get_string(&pair[0])?) }) else {
                    return Err(DbException::get_invalid_value("JSON_OBJECT key", "NULL"));
                };
                let value = pair.get(1).cloned().unwrap_or(Value::Null);
                let value = if value.is_null() || value == Value::Json(b"null".to_vec()) {
                    if absent_on_null {
                        continue;
                    }
                    Value::Json(b"null".to_vec())
                } else {
                    value
                };
                json_object_append(&mut out, &name, &value)?;
            }
            json_object_finish(out, unique)?
        }
        JsonArray { absent_on_null } => {
            let mut out = vec![b'['];
            for x in v {
                json_array_append(&mut out, x, absent_on_null)?;
            }
            out.push(b']');
            Value::Json(out)
        }
        ArrayToString => {
            if null(0) || null(1) {
                return Ok(Value::Null);
            }
            let Value::Array(list) = &v[0] else {
                return Err(DbException::get_invalid_value("ARRAY_TO_STRING array", &ops::get_trace_sql(&v[0])));
            };
            let null_string = match v.get(2) {
                Some(x) if !x.is_null() => Some(get_string(x)?),
                _ => None,
            };
            let mut parts = Vec::new();
            for x in list {
                if !x.is_null() {
                    parts.push(get_string(x)?);
                } else if let Some(n) = &null_string {
                    parts.push(n.clone());
                }
            }
            varchar(parts.join(&get_string(&v[1])?))
        }
        XmlNode => {
            if null(0) {
                return Ok(Value::Null);
            }
            let opt = |i: usize| -> R<Option<String>> {
                match v.get(i) {
                    Some(x) if !x.is_null() => Ok(Some(get_string(x)?)),
                    _ => Ok(None),
                }
            };
            let indent = match v.get(3) {
                Some(x) if x.is_null() => return Ok(Value::Null),
                Some(x) => ops::get_boolean(x)?.unwrap_or(false),
                None => true,
            };
            varchar(xml_node(&get_string(&v[0])?, opt(1)?.as_deref(), opt(2)?.as_deref(), indent))
        }
        XmlAttr => varchar(format!(" {}=\"{}\"", get_string(&v[0])?, xml_text(&get_string(&v[1])?, false))),
        XmlCdata => {
            let data = get_string(&v[0])?;
            if data.contains("]]>") {
                return Ok(varchar(xml_text(&data, false)));
            }
            let newline = data.ends_with('\n');
            let d = format!("<![CDATA[{data}]]>");
            varchar(if newline { d + "\n" } else { d })
        }
        XmlComment => {
            let mut data = get_string(&v[0])?;
            let mut idx = 0;
            while let Some(p) = data[idx..].find("--") {
                let at = idx + p;
                data.insert(at + 1, ' ');
                idx = at;
            }
            if data.contains('\n') {
                let mut out = String::from("<!--\n");
                indent(&mut out, &data, 4, true);
                out.push_str("-->\n");
                varchar(out)
            } else {
                varchar(format!("<!-- {data} -->\n"))
            }
        }
        XmlText => {
            let escape = match v.get(1) {
                Some(x) => ops::get_boolean(x)?.unwrap_or(false),
                None => false,
            };
            varchar(xml_text(&get_string(&v[0])?, escape))
        }
        _ => return Err(DbException::internal("not a string function")),
    })
}

/// `String.indexOf` / `lastIndexOf` on UTF-16 units.
fn index_of(s: &[u16], search: &[u16], from: i64) -> i64 {
    let from = from.max(0) as usize;
    if search.is_empty() {
        return from.min(s.len()) as i64;
    }
    if search.len() > s.len() {
        return -1;
    }
    (from..=s.len() - search.len()).find(|&i| &s[i..i + search.len()] == search).map_or(-1, |i| i as i64)
}

fn last_index_of(s: &[u16], search: &[u16], from: i64) -> i64 {
    if from < 0 {
        return -1;
    }
    if search.len() > s.len() {
        return -1;
    }
    let max = ((s.len() - search.len()) as i64).min(from);
    (0..=max).rev().find(|&i| &s[i as usize..i as usize + search.len()] == search).unwrap_or(-1)
}

/// `StringFunction.locate(search, s, start)`.
fn locate(search: &[u16], s: &[u16], start: i32) -> i32 {
    if start < 0 {
        return (last_index_of(s, search, s.len() as i64 + start as i64) + 1) as i32;
    }
    (index_of(s, search, if start == 0 { 0 } else { start as i64 - 1 }) + 1) as i32
}

/// `StringFunction.insert`.
fn insert(s1: Option<Vec<u16>>, start: i32, length: i32, s2: Option<Vec<u16>>) -> Option<Vec<u16>> {
    let Some(s1) = s1 else { return s2 };
    let Some(s2) = s2 else { return Some(s1) };
    let len1 = s1.len() as i32;
    let start = start - 1;
    if start < 0 || length <= 0 || s2.is_empty() || start > len1 {
        return Some(s1);
    }
    let length = if start + length > len1 { len1 - start } else { length };
    let mut out = s1[..start as usize].to_vec();
    out.extend_from_slice(&s2);
    out.extend_from_slice(&s1[(start + length) as usize..]);
    Some(out)
}

/// `StringFunction.translate`.
fn translate(original: &[u16], find: &[u16], replace: &[u16]) -> Vec<u16> {
    if original.is_empty() || find.is_empty() {
        return original.to_vec();
    }
    let mut out = Vec::with_capacity(original.len());
    for &ch in original {
        match find.iter().position(|c| *c == ch) {
            Some(i) if i < replace.len() => out.push(replace[i]),
            Some(_) => {}
            None => out.push(ch),
        }
    }
    out
}

/// `StringUtils.pad`.
fn pad(string: &str, n: i32, padding: Option<&str>, right: bool) -> String {
    let n = n.max(0) as usize;
    let u = units(string);
    if n < u.len() {
        return self::string(&u[..n]);
    } else if n == u.len() {
        return string.to_string();
    }
    let ch = padding.and_then(|p| p.chars().next()).unwrap_or(' ');
    let mut count = n - u.len();
    if ch.len_utf16() == 2 {
        count >>= 1;
    }
    let fill: String = std::iter::repeat_n(ch, count).collect();
    if right { format!("{string}{fill}") } else { format!("{fill}{string}") }
}

/// `StringUtils.trim(s, leading, trailing, characters)` (code points of `characters`).
fn trim(s: &str, leading: bool, trailing: bool, characters: &str) -> String {
    let set: Vec<char> = if characters.is_empty() { vec![' '] } else { characters.chars().collect() };
    let mut out = s;
    if leading {
        out = out.trim_start_matches(|c| set.contains(&c));
    }
    if trailing {
        out = out.trim_end_matches(|c| set.contains(&c));
    }
    out.to_string()
}

/// `CompressTool.getCompressor(String)`: the algorithm (NO, LZF, DEFLATE; LZF by default) and the options after
/// its first space (DEFLATE's `level` / `l` and `strategy` / `s`); returns the algorithm id and the zlib level.
fn compressor_of(algorithm: Option<&str>) -> R<(u8, Option<u32>)> {
    let algorithm = algorithm.unwrap_or("LZF");
    let (name, options) = match algorithm.find(' ') {
        Some(i) if i > 0 => (&algorithm[..i], Some(&algorithm[i + 1..])),
        _ => (algorithm, None),
    };
    let id = match crate::util::string_utils::to_upper_english(name).as_str() {
        "NO" => 0,
        "LZF" => 1,
        "DEFLATE" => 2,
        other => return Err(DbException::get(message::UNSUPPORTED_COMPRESSION_ALGORITHM_1, &[other])),
    };
    let mut level = None;
    if let (2, Some(options)) = (id, options) {
        // CompressDeflate.setOptions (the strategy is checked but zlib's default strategy is used)
        let bad = || DbException::get(message::UNSUPPORTED_COMPRESSION_OPTIONS_1, &[options]);
        let mut tokens = options.split_whitespace();
        while let Some(option) = tokens.next() {
            match option {
                "level" | "l" => {
                    let l: i32 = tokens.next().and_then(|t| t.parse().ok()).ok_or_else(bad)?;
                    if !(-1..=9).contains(&l) {
                        return Err(bad());
                    }
                    level = if l < 0 { None } else { Some(l as u32) };
                }
                "strategy" | "s" => {
                    let st: i32 = tokens.next().and_then(|t| t.parse().ok()).ok_or_else(bad)?;
                    if !(0..=2).contains(&st) {
                        return Err(bad());
                    }
                }
                _ => {}
            }
        }
    }
    Ok((id, level))
}

/// `CompressTool.writeVariableInt`.
fn write_variable_int(out: &mut Vec<u8>, x: i32) {
    if x < 0 {
        out.push(0xf0);
        out.extend(x.to_be_bytes());
    } else if x < 0x80 {
        out.push(x as u8);
    } else if x < 0x4000 {
        out.extend([(0x80 | (x >> 8)) as u8, x as u8]);
    } else if x < 0x20_0000 {
        out.extend([(0xc0 | (x >> 16)) as u8, (x >> 8) as u8, x as u8]);
    } else if x < 0x1000_0000 {
        out.extend((x | 0xe000_0000u32 as i32).to_be_bytes());
    } else {
        out.push(0xf0);
        out.extend(x.to_be_bytes());
    }
}

/// `CompressTool.readVariableInt`: the value and the bytes it took.
fn read_variable_int(b: &[u8], pos: usize) -> Option<(i32, usize)> {
    let x = *b.get(pos)? as i32;
    let at = |i: usize| b.get(pos + i).map(|v| *v as i32);
    Some(if x < 0x80 {
        (x, 1)
    } else if x < 0xc0 {
        (((x & 0x3f) << 8) + at(1)?, 2)
    } else if x < 0xe0 {
        (((x & 0x1f) << 16) + (at(1)? << 8) + at(2)?, 3)
    } else if x < 0xf0 {
        (((x & 0xf) << 24) + (at(1)? << 16) + (at(2)? << 8) + at(3)?, 4)
    } else {
        (i32::from_be_bytes(b.get(pos + 1..pos + 5)?.try_into().ok()?), 5)
    })
}

/// `CompressTool.compress(in, algorithm)`: algorithm byte, length, data (stored as is when compressing does not
/// make it smaller; inputs under 5 bytes are always stored).
fn compress_tool(input: &[u8], algorithm: Option<&str>) -> R<Vec<u8>> {
    use crate::compress::Compressor;
    let (mut id, level) = compressor_of(algorithm)?;
    if input.len() < 5 {
        id = 0;
    }
    let mut out = vec![id];
    write_variable_int(&mut out, input.len() as i32);
    let start = out.len();
    let compressed: Option<Vec<u8>> = match id {
        1 => {
            let mut buf = vec![0u8; (if input.len() < 100 { input.len() + 100 } else { input.len() }) * 2];
            let end = crate::compress::CompressLZF::new().compress(input, &mut buf, 0);
            buf.truncate(end);
            Some(buf)
        }
        2 => {
            use std::io::Write;
            let level = level.map_or(flate2::Compression::default(), flate2::Compression::new);
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), level);
            e.write_all(input).map_err(|e| DbException::get(message::COMPRESSION_ERROR, &[&e.to_string()]))?;
            Some(e.finish().map_err(|e| DbException::get(message::COMPRESSION_ERROR, &[&e.to_string()]))?)
        }
        _ => None,
    };
    match compressed {
        Some(c) if !c.is_empty() && c.len() + start <= input.len() + start => out.extend(c),
        _ => {
            out[0] = 0;
            out.extend_from_slice(input);
        }
    }
    Ok(out)
}

/// `CompressTool.expand(in)`.
fn expand_tool(input: &[u8]) -> R<Vec<u8>> {
    use crate::compress::Compressor;
    let error = || DbException::get(message::COMPRESSION_ERROR, &[]);
    let Some(&algorithm) = input.first() else { return Err(error()) };
    if algorithm > 2 {
        return Err(DbException::get(message::UNSUPPORTED_COMPRESSION_ALGORITHM_1, &[&(algorithm as i8).to_string()]));
    }
    let (len, n) = read_variable_int(input, 1).ok_or_else(error)?;
    if len < 0 {
        return Err(error());
    }
    let data = &input[1 + n..];
    let mut out = vec![0u8; len as usize];
    match algorithm {
        0 => {
            if data.len() < out.len() {
                return Err(error());
            }
            out.copy_from_slice(&data[..len as usize]);
        }
        1 => crate::compress::CompressLZF::new().expand(data, &mut out).map_err(|_| error())?,
        _ => crate::compress::CompressDeflate.expand(data, &mut out).map_err(|_| error())?,
    }
    Ok(out)
}

/// `CryptFunction.getValue`: the key and the data zero-padded to the cipher's key length and to 16 bytes
/// (`BlockCipher.ALIGN`), then every block enciphered (ECB).
fn crypt(algorithm: &str, key: &[u8], data: &[u8], encrypt: bool) -> R<Vec<u8>> {
    let pad = |b: &[u8], n: usize| {
        let mut v = b.to_vec();
        v.resize(b.len().div_ceil(n) * n, 0);
        v
    };
    let mut key = pad(key, 16);
    key.resize(16, 0);
    let mut data = pad(data, 16);
    let word = |b: &[u8], i: usize| u32::from_be_bytes(b[i..i + 4].try_into().unwrap());
    match crate::util::string_utils::to_upper_english(algorithm).as_str() {
        "AES" => {
            use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
            let cipher = aes::Aes128::new(GenericArray::from_slice(&key));
            for block in data.chunks_mut(16) {
                let b = GenericArray::from_mut_slice(block);
                if encrypt {
                    cipher.encrypt_block(b);
                } else {
                    cipher.decrypt_block(b);
                }
            }
        }
        "XTEA" => {
            // XTEA.setKey: 32 round keys
            const DELTA: u32 = 0x9E37_79B9;
            let k: Vec<u32> = (0..4).map(|i| word(&key, i * 4)).collect();
            let mut r = [0u32; 32];
            let (mut i, mut sum) = (0, 0u32);
            while i < 32 {
                r[i] = sum.wrapping_add(k[(sum & 3) as usize]);
                i += 1;
                sum = sum.wrapping_add(DELTA);
                r[i] = sum.wrapping_add(k[((sum >> 11) & 3) as usize]);
                i += 1;
            }
            let f = |x: u32| ((x << 4) ^ (x >> 5)).wrapping_add(x);
            for block in data.chunks_mut(8) {
                let (mut y, mut z) = (word(block, 0), word(block, 4));
                if encrypt {
                    for j in 0..16 {
                        y = y.wrapping_add(f(z) ^ r[2 * j]);
                        z = z.wrapping_add(f(y) ^ r[2 * j + 1]);
                    }
                } else {
                    for j in (0..16).rev() {
                        z = z.wrapping_sub(f(y) ^ r[2 * j + 1]);
                        y = y.wrapping_sub(f(z) ^ r[2 * j]);
                    }
                }
                block[..4].copy_from_slice(&y.to_be_bytes());
                block[4..].copy_from_slice(&z.to_be_bytes());
            }
        }
        "FOG" => {
            // Fog.setKey: the low int of the key's first long
            let k = word(&key, 4);
            for block in data.chunks_mut(16) {
                let (mut x0, mut x1, mut x2, mut x3) =
                    (word(block, 0), word(block, 4), word(block, 8), word(block, 12));
                if encrypt {
                    x0 = (x0 ^ k).rotate_left(x1 & 31);
                    x2 = (x2 ^ k).rotate_left(x1 & 31);
                    x1 = (x1 ^ k).rotate_left(x0 & 31);
                    x3 = (x3 ^ k).rotate_left(x0 & 31);
                } else {
                    x1 = x1.rotate_right(x0 & 31) ^ k;
                    x3 = x3.rotate_right(x0 & 31) ^ k;
                    x0 = x0.rotate_right(x1 & 31) ^ k;
                    x2 = x2.rotate_right(x1 & 31) ^ k;
                }
                for (i, x) in [x0, x1, x2, x3].into_iter().enumerate() {
                    block[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
                }
            }
        }
        _ => return Err(DbException::get(message::UNSUPPORTED_CIPHER, &[algorithm])),
    }
    Ok(data)
}

/// `SoundexFunction.getSoundex`.
fn soundex(s: &[u16]) -> [u8; 4] {
    const INDEX: &[u8] = b"71237128722455712623718272\0\0\0\0\0\071237128722455712623718272";
    let mut chars = [b'0'; 4];
    let mut last = b'0';
    let mut j = 0;
    for &c in s {
        if j >= 4 {
            break;
        }
        if (b'A' as u16..=b'z' as u16).contains(&c) {
            let d = INDEX[(c - b'A' as u16) as usize];
            if d != 0 {
                if j == 0 {
                    chars[j] = (c as u8) & 0xdf;
                    j += 1;
                    last = d;
                } else if d <= b'6' {
                    if d != last {
                        chars[j] = d;
                        j += 1;
                        last = d;
                    }
                } else if d == b'7' {
                    last = d;
                }
            }
        }
    }
    chars
}

/// `StringUtils.xmlText(text, escapeNewline)`.
fn xml_text(text: &str, escape_newline: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.encode_utf16() {
        match ch {
            0x3c => out.push_str("&lt;"),
            0x3e => out.push_str("&gt;"),
            0x26 => out.push_str("&amp;"),
            0x27 => out.push_str("&#39;"),
            0x22 => out.push_str("&quot;"),
            0x0d | 0x0a if escape_newline => out.push_str(&format!("&#x{ch:x};")),
            0x0d | 0x0a | 0x09 => out.push(ch as u8 as char),
            _ if !(0x20..=127).contains(&ch) => out.push_str(&format!("&#x{ch:x};")),
            _ => out.push(ch as u8 as char),
        }
    }
    out
}

/// `StringUtils.indent(builder, s, spaces, newline)`.
fn indent(out: &mut String, s: &str, spaces: usize, newline: bool) {
    let mut i = 0;
    while i < s.len() {
        out.push_str(&" ".repeat(spaces));
        let n = s[i..].find('\n').map_or(s.len(), |p| i + p + 1);
        out.push_str(&s[i..n]);
        i = n;
    }
    if newline && !s.ends_with('\n') {
        out.push('\n');
    }
}

/// `StringUtils.xmlNode(name, attributes, content, indent)`.
fn xml_node(name: &str, attributes: Option<&str>, content: Option<&str>, ind: bool) -> String {
    let mut out = format!("<{name}");
    if let Some(a) = attributes {
        out.push_str(a);
    }
    let Some(content) = content else {
        out.push_str("/>\n");
        return out;
    };
    out.push('>');
    if ind && content.contains('\n') {
        out.push('\n');
        indent(&mut out, content, 4, true);
    } else {
        out.push_str(content);
    }
    out.push_str(&format!("</{name}>\n"));
    out
}

/// The bytes `HashFunction.hashImpl` digests: UTF-8 of a character string, otherwise the value's bytes.
fn hash_input(v: &Value) -> R<Vec<u8>> {
    Ok(match v {
        Value::Varchar(s) | Value::Char(s) | Value::VarcharIgnorecase(s) => s.as_bytes().to_vec(),
        Value::Clob { data: crate::value::LobData::Small(b), .. } => b.clone(),
        other => get_bytes(other)?,
    })
}

/// `HashFunction.getHash`.
fn hash(algorithm: &str, value: &Value, iterations: i32) -> R<Value> {
    use sha2::Digest;
    if iterations <= 0 {
        return Err(DbException::get_invalid_value("iterations", &iterations.to_string()));
    }
    fn run<D: sha2::Digest>(input: Vec<u8>, iterations: i32) -> Vec<u8> {
        let mut b = D::digest(&input).to_vec();
        for _ in 1..iterations {
            b = D::digest(&b).to_vec();
        }
        b
    }
    let input = hash_input(value)?;
    let b = match crate::util::string_utils::to_upper_english(algorithm).as_str() {
        "MD5" => run::<md5::Md5>(input, iterations),
        "SHA-1" => run::<sha1::Sha1>(input, iterations),
        "SHA-224" => run::<sha2::Sha224>(input, iterations),
        "SHA-256" | "SHA256" => run::<sha2::Sha256>(input, iterations),
        "SHA-384" => run::<sha2::Sha384>(input, iterations),
        "SHA-512" => run::<sha2::Sha512>(input, iterations),
        "SHA3-224" => run::<sha3::Sha3_224>(input, iterations),
        "SHA3-256" => run::<sha3::Sha3_256>(input, iterations),
        "SHA3-384" => run::<sha3::Sha3_384>(input, iterations),
        "SHA3-512" => run::<sha3::Sha3_512>(input, iterations),
        _ => return Err(DbException::get_invalid_value("algorithm", algorithm)),
    };
    let _ = sha2::Sha256::new();
    Ok(Value::Varbinary(b))
}

/// `BigDecimal.round(new MathContext(precision))` (HALF_UP).
fn round_to_precision(bd: &BigDecimal, precision: i32) -> BigDecimal {
    let p = bd.precision();
    if p > precision {
        bd.set_scale(bd.scale - p + precision, crate::util::big_decimal::Rounding::HalfUp)
    } else {
        bd.clone()
    }
}

/// `TruncateValueFunction.getValue`.
fn truncate_value(v1: &Value, precision: i64, force: bool) -> R<Value> {
    if precision <= 0 {
        return Err(DbException::get(
            message::INVALID_VALUE_PRECISION,
            &[&precision.to_string(), "1", &i32::MAX.to_string()],
        ));
    }
    let t = ops::type_of(v1);
    let value_type = t.value_type;
    let p = precision.min(i32::MAX as i64) as i32;
    let supports_precision = matches!(
        value_type,
        vt::CHAR
            | vt::VARCHAR
            | vt::VARCHAR_IGNORECASE
            | vt::CLOB
            | vt::BINARY
            | vt::VARBINARY
            | vt::BLOB
            | vt::NUMERIC
            | vt::DECFLOAT
            | vt::JAVA_OBJECT
            | vt::GEOMETRY
            | vt::JSON
            | vt::ARRAY
    ) || crate::value::interval::is_interval_type(value_type);
    if supports_precision {
        if precision < t.get_precision() {
            return Ok(match v1 {
                Value::Numeric { unscaled, scale } => {
                    let mut bd = round_to_precision(&BigDecimal::from_unscaled_bytes(unscaled, *scale), p);
                    if bd.scale < 0 {
                        bd = bd.set_scale(0, crate::util::big_decimal::Rounding::HalfUp);
                    }
                    Value::Numeric { unscaled: bd.unscaled_bytes(), scale: bd.scale }
                }
                Value::Decfloat { unscaled, scale, special: 0 } => {
                    ops::decfloat_of(&round_to_precision(&BigDecimal::from_unscaled_bytes(unscaled, *scale), p))
                }
                _ => ops::convert_to(
                    v1,
                    &TypeInfo::get(value_type, precision, t.scale, t.ext.clone()),
                    Conversion::Cast,
                    None,
                )?,
            });
        }
    } else if force {
        let bd = match v1 {
            Value::Tinyint(_) | Value::Smallint(_) | Value::Integer(_) | Value::Bigint(_) => {
                BigDecimal::from_i64(ops::get_long(v1)?)
            }
            Value::Real(f) => BigDecimal::parse(&crate::util::big_decimal::java_float_to_string(*f))
                .unwrap_or(BigDecimal::from_i64(0)),
            Value::Double(d) => BigDecimal::from_f64(*d).unwrap_or(BigDecimal::from_i64(0)),
            _ => return Ok(v1.clone()),
        };
        let mut bd = round_to_precision(&bd, p);
        if bd.scale < 0 {
            bd = bd.set_scale(0, crate::util::big_decimal::Rounding::HalfUp);
        }
        return ops::convert_to(
            &Value::Numeric { unscaled: bd.unscaled_bytes(), scale: bd.scale },
            &TypeInfo::of(value_type),
            Conversion::Convert,
            None,
        );
    }
    Ok(v1.clone())
}

fn like_escape_error(s: &str) -> DbException {
    DbException::get(message::LIKE_ESCAPE_ERROR_1, &[s])
}

/// `RegexpFunction.makeRegexpFlags`.
fn regexp_flags(mode: Option<&str>, ignore_global: bool) -> R<u32> {
    use crate::util::java_regex::*;
    let mut flags = 0;
    if let Some(m) = mode {
        for c in m.chars() {
            match c {
                'i' => flags |= CASE_INSENSITIVE,
                'c' => flags &= !CASE_INSENSITIVE,
                'n' => flags |= DOTALL,
                'm' => flags |= MULTILINE,
                'g' if ignore_global => {}
                _ => return Err(DbException::get(message::INVALID_VALUE_2, &[m])),
            }
        }
    }
    Ok(flags)
}

/// `RegexpFunction.getValue`.
fn regexp_function(b: Builtin, v: &[Value]) -> R<Value> {
    use crate::engine::mode::ModeEnum;
    use crate::util::java_regex;
    let null = |i: usize| v.get(i).is_some_and(Value::is_null);
    let s = |i: usize| -> R<Option<String>> {
        match v.get(i) {
            Some(x) if !x.is_null() => Ok(Some(get_string(x)?)),
            _ => Ok(None),
        }
    };
    let mode = crate::util::date_time::current_mode();
    Ok(match b {
        Builtin::RegexpLike => {
            if null(0) || null(1) || null(2) {
                return Ok(Value::Null);
            }
            let regexp = s(1)?.unwrap_or_default();
            let flags = regexp_flags(s(2)?.as_deref(), false)?;
            let re = java_regex::compile(&regexp, flags).ok_or_else(|| like_escape_error(&regexp))?;
            Value::Boolean(java_regex::find_from(&re, &s(0)?.unwrap_or_default(), 0).is_some())
        }
        Builtin::RegexpReplace => {
            let input = s(0)?;
            let (regexp, mut replacement, position, mut occurrence, regexp_mode);
            if mode.mode_enum == ModeEnum::Oracle {
                replacement = s(2)?.unwrap_or_default();
                position = match v.get(3) {
                    Some(x) => get_int(x)?,
                    None => 1,
                };
                occurrence = match v.get(4) {
                    Some(x) => get_int(x)?,
                    None => 0,
                };
                regexp_mode = s(5)?;
                let Some(_) = &input else { return Ok(Value::Null) };
                regexp = s(1)?.unwrap_or_default();
            } else {
                if v.len() > 4 {
                    return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &["REGEXP_REPLACE", "3..4"]));
                }
                if null(0) || null(1) || null(2) || null(3) {
                    return Ok(Value::Null);
                }
                regexp = s(1)?.unwrap_or_default();
                replacement = s(2)?.unwrap_or_default();
                position = 1;
                occurrence = 0;
                regexp_mode = s(3)?;
            }
            let input = input.unwrap_or_default();
            if mode.regexp_replace_backslash_references && (replacement.contains('\\') || replacement.contains('$')) {
                let chars: Vec<char> = replacement.chars().collect();
                let mut sb = String::new();
                let mut i = 0;
                while i < chars.len() {
                    let mut c = chars[i];
                    if c == '$' {
                        sb.push('\\');
                    } else if c == '\\' && i + 1 < chars.len() {
                        i += 1;
                        c = chars[i];
                        sb.push(if c.is_ascii_digit() { '$' } else { '\\' });
                    }
                    sb.push(c);
                    i += 1;
                }
                replacement = sb;
            }
            let pg = mode.mode_enum == ModeEnum::PostgreSql;
            let flags = regexp_flags(regexp_mode.as_deref(), pg)?;
            if pg && !regexp_mode.as_deref().is_some_and(|m| m.contains('g')) {
                occurrence = 1;
            }
            let re = java_regex::compile(&regexp, flags).ok_or_else(|| like_escape_error(&regexp))?;
            if position < 1 || position as usize - 1 > input.encode_utf16().count() {
                return Err(like_escape_error(&replacement));
            }
            match java_regex::replace(&re, &input, &replacement, position as usize - 1, occurrence) {
                Ok(r) => varchar_or_null(r, mode),
                Err(_) => return Err(like_escape_error(&replacement)),
            }
        }
        _ => {
            // regexpSubstr
            if null(0) || null(1) || null(2) || null(3) || null(5) {
                return Ok(Value::Null);
            }
            let regexp = s(1)?.unwrap_or_default();
            let position = match v.get(2) {
                Some(x) => get_int(x)? - 1,
                None => 0,
            };
            let requested = match v.get(3) {
                Some(x) => get_int(x)?,
                None => 1,
            };
            let flags = regexp_flags(s(4)?.as_deref(), false)?;
            let sub = match v.get(5) {
                Some(x) => get_int(x)?,
                None => 0,
            };
            let re = java_regex::compile(&regexp, flags).ok_or_else(|| like_escape_error(&regexp))?;
            let text = s(0)?.unwrap_or_default();
            if position < 0 || position as usize > text.encode_utf16().count() {
                // Matcher.find(int) throws IndexOutOfBoundsException
                return Ok(Value::Null);
            }
            let mut found = java_regex::find_from(&re, &text, position as usize);
            let mut occurrence = 1;
            while occurrence < requested {
                let Some(m) = &found else { break };
                let whole = m.get(0).unwrap();
                let next = if whole.end() == whole.start() { whole.end() + 1 } else { whole.end() };
                if next > text.len() {
                    found = None;
                    break;
                }
                found = re.captures_from_pos(&text, next).ok().flatten();
                occurrence += 1;
            }
            match found {
                None => Value::Null,
                Some(m) => {
                    if sub < 0 || sub as usize >= re.captures_len() {
                        return Ok(Value::Null);
                    }
                    match m.get(sub as usize) {
                        Some(g) => varchar_or_null(g.as_str().to_string(), mode),
                        None => Value::Null,
                    }
                }
            }
        }
    })
}

/// `ValueVarchar.get(s, session)`: an empty string is NULL where the mode treats it so.
fn varchar_or_null(s: String, mode: &crate::engine::mode::Mode) -> Value {
    if s.is_empty() && mode.treat_empty_strings_as_null { Value::Null } else { Value::Varchar(s) }
}

/// `TimeZoneOperation.getValue`.
fn at_time_zone(v: &[Value], t: &TypeInfo) -> R<Value> {
    use crate::util::date_time as dt;
    let l = &v[0];
    let a = ops::convert_to(l, t, Conversion::Convert, None)?;
    if a.is_null() {
        return Ok(Value::Null);
    }
    let b = match v.get(1) {
        None => {
            if matches!(l, Value::Time(_) | Value::Timestamp { .. }) {
                // already in the session's time zone
                return Ok(a);
            }
            None
        }
        Some(x) if x.is_null() => return Ok(Value::Null),
        Some(x) => Some(x),
    };
    let zone = dt::current_time_zone();
    Ok(match a {
        Value::TimestampTz { date_value, time_nanos, offset_seconds } => {
            let new = match b {
                Some(b) => parse_time_zone(b, date_value, time_nanos, offset_seconds, true)?,
                None => zone.offset_utc(dt::get_epoch_seconds(date_value, time_nanos, offset_seconds)),
            };
            if new != offset_seconds {
                dt::timestamp_time_zone_at_offset(date_value, time_nanos, offset_seconds, new)
            } else {
                a
            }
        }
        Value::TimeTz { nanos, offset_seconds } => {
            let new = match b {
                Some(b) => parse_time_zone(b, dt::EPOCH_DATE_VALUE, nanos, offset_seconds, false)?,
                None => zone.offset_utc(dt::get_epoch_seconds(dt::current_timestamp().0, nanos, offset_seconds)),
            };
            if new != offset_seconds {
                let n = nanos + (new - offset_seconds) as i64 * 1_000_000_000;
                Value::TimeTz { nanos: dt::normalize_nanos_of_day(n), offset_seconds: new }
            } else {
                a
            }
        }
        other => other,
    })
}

/// `TimeZoneOperation.parseTimeZone`.
fn parse_time_zone(b: &Value, date_value: i64, time_nanos: i64, offset: i32, allow_name: bool) -> R<i32> {
    use crate::util::date_time as dt;
    let invalid = || DbException::get_invalid_value("time zone", &ops::get_trace_sql(b));
    if matches!(b, Value::Varchar(_) | Value::Char(_) | Value::VarcharIgnorecase(_) | Value::Clob { .. }) {
        let tz = dt::TimeZoneProvider::of_id(&get_string(b)?).map_err(|_| invalid())?;
        if !allow_name && !tz.has_fixed_offset() {
            return Err(invalid());
        }
        return Ok(tz.offset_utc(dt::get_epoch_seconds(date_value, time_nanos, offset)));
    }
    parse_interval_offset(b)
}

/// `TimeZoneOperation.parseInterval`: the offset in seconds an interval stands for.
pub fn parse_interval_offset(b: &Value) -> R<i32> {
    let invalid = || DbException::get_invalid_value("time zone", &ops::get_trace_sql(b));
    let i = ops::convert_to(b, &TypeInfo::get(vt::INTERVAL_HOUR_TO_SECOND, -1, -1, None), Conversion::Convert, None)?;
    let Value::Interval { negative, leading: h, remaining: seconds, .. } = &i else { return Err(invalid()) };
    if *h > 18 || (*h == 18 && *seconds != 0) || seconds % 1_000_000_000 != 0 {
        return Err(DbException::get_invalid_value("time zone", &ops::get_trace_sql(&i)));
    }
    let mut new = (*h * 3_600 + *seconds / 1_000_000_000) as i32;
    if *negative {
        new = -new;
    }
    Ok(new)
}

/// `Format.applyJSON`.
pub fn format_json(v: &Value) -> R<Value> {
    Ok(match v {
        Value::Null => Value::Null,
        Value::Varchar(s) | Value::VarcharIgnorecase(s) | Value::Char(s) => ops::json_from_text(s)?,
        Value::Clob { .. } => ops::json_from_text(&get_string(v)?)?,
        other => ops::convert_to_json(other)?,
    })
}

/// `IsJsonPredicate.getValue(left)` of a non-NULL value.
fn is_json(v: &Value, not: bool, unique: bool, item: u8) -> bool {
    use crate::util::json::{self, ItemType};
    let item = [ItemType::Value, ItemType::Array, ItemType::Object, ItemType::Scalar][item as usize];
    let check = |j: Option<json::Json>| -> bool {
        match j {
            Some(j) if !unique || j.has_unique_keys() => item.includes(j.item_type()) ^ not,
            _ => not,
        }
    };
    match v {
        Value::Varbinary(b) | Value::Binary(b) | Value::Blob { data: crate::value::LobData::Small(b), .. } => {
            check(json::parse_bytes(b))
        }
        Value::Json(b) => {
            let t = json::item_type_of(b);
            if !item.includes(t) {
                return not;
            }
            if !unique || t == ItemType::Scalar {
                return !not;
            }
            check(json::parse_bytes(b))
        }
        Value::Varchar(s) | Value::VarcharIgnorecase(s) | Value::Char(s) => check(json::parse_str(s)),
        Value::Clob { .. } => match get_string(v) {
            Ok(s) => check(json::parse_str(&s)),
            Err(_) => not,
        },
        _ => not,
    }
}

/// `JsonConstructorUtils.jsonObjectAppend`.
pub fn json_object_append(out: &mut Vec<u8>, key: &str, value: &Value) -> R<()> {
    if out.len() > 1 {
        out.push(b',');
    }
    crate::util::json::encode_string(out, key);
    out.push(b':');
    if let Value::Json(b) = ops::convert_to_json(value)? {
        out.extend_from_slice(&b);
    }
    Ok(())
}

/// `JsonConstructorUtils.jsonObjectFinish`.
pub fn json_object_finish(mut out: Vec<u8>, unique: bool) -> R<Value> {
    out.push(b'}');
    if unique {
        let ok = crate::util::json::parse_bytes(&out).is_some_and(|j| j.has_unique_keys());
        if !ok {
            let s = String::from_utf8_lossy(&out).into_owned();
            let shown = if s.chars().count() < 128 {
                ops::get_trace_sql(&Value::Varbinary(out.clone()))
            } else {
                format!("{}...", s.chars().take(128).collect::<String>())
            };
            return Err(DbException::get_invalid_value("JSON WITH UNIQUE KEYS", &shown));
        }
    }
    Ok(Value::Json(out))
}

/// `JsonConstructorUtils.jsonArrayAppend`.
pub fn json_array_append(out: &mut Vec<u8>, value: &Value, absent_on_null: bool) -> R<()> {
    let value = if value.is_null() || *value == Value::Json(b"null".to_vec()) {
        if absent_on_null {
            return Ok(());
        }
        Value::Json(b"null".to_vec())
    } else {
        value.clone()
    };
    if out.len() > 1 {
        out.push(b',');
    }
    if let Value::Json(b) = ops::convert_to_json(&value)? {
        out.extend_from_slice(&b);
    }
    Ok(())
}
