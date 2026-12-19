//! `org.h2.message.DbException` and `org.h2.api.ErrorCode`: the SQL-level errors H2 reports, with the message
//! `DbException.buildMessageForException` builds (`<text>[; SQL statement:\n<sql>] [<code>-230]`).

mod messages_en;

use std::fmt;

pub use messages_en::*;

/// `org.h2.engine.Constants.BUILD_ID`.
pub const BUILD_ID: i32 = 230;

/// The parameter prefix of a [`DbException::unsupported`] error: a gap of this port, never an H2 answer.
pub const PORT_GAP: &str = "h2-rs does not support ";

/// `DbException.HIDE_SQL`.
const HIDE_SQL: &str = "--hide--";

/// `ErrorCode.getState(errorCode)`.
pub fn get_state(error_code: i32) -> String {
    match error_code {
        NO_DATA_AVAILABLE => "02000",
        INVALID_PARAMETER_COUNT_2 => "07001",
        ERROR_OPENING_DATABASE_1 => "08000",
        COLUMN_COUNT_DOES_NOT_MATCH => "21S02",
        NULL_VALUE_IN_ARRAY_TARGET => "2200E",
        ARRAY_ELEMENT_ERROR_2 => "2202E",
        TABLE_OR_VIEW_ALREADY_EXISTS_1 => "42S01",
        TABLE_OR_VIEW_NOT_FOUND_1 => "42S02",
        TABLE_OR_VIEW_NOT_FOUND_WITH_CANDIDATES_2 => "42S03",
        TABLE_OR_VIEW_NOT_FOUND_DATABASE_EMPTY_1 => "42S04",
        INDEX_ALREADY_EXISTS_1 => "42S11",
        INDEX_NOT_FOUND_1 => "42S12",
        DUPLICATE_COLUMN_NAME_1 => "42S21",
        COLUMN_NOT_FOUND_1 => "42S22",
        IDENTICAL_EXPRESSIONS_SHOULD_BE_USED => "42S31",
        GENERAL_ERROR_1 => "HY000",
        UNKNOWN_DATA_TYPE_1 => "HY004",
        FEATURE_NOT_SUPPORTED_1 => "HYC00",
        LOCK_TIMEOUT_1 => "HYT00",
        _ => return error_code.to_string(),
    }
    .to_string()
}

/// The `Character.getType` classes `DbException.quote` escapes: unassigned, separators, controls, formats,
/// private use, surrogates (approximated for code points outside ASCII/Latin-1).
fn needs_escape(cp: u32) -> bool {
    match cp {
        0x20 => false,
        0..=0x1f | 0x7f..=0x9f => true,
        0xa0 | 0xad => true,
        0x1680 | 0x2000..=0x200f | 0x2028..=0x202f | 0x205f..=0x2064 | 0x3000 | 0xfeff => true,
        0xd800..=0xf8ff => true,
        0xfff9..=0xfffb => true,
        _ => char::from_u32(cp).is_none(),
    }
}

/// `DbException.quote`: a message parameter in double quotes, with special characters escaped.
fn quote(s: &str) -> String {
    let mut b = String::with_capacity(s.len() + 2);
    b.push('"');
    for c in s.chars() {
        let cp = c as u32;
        if needs_escape(cp) {
            if cp <= 0xffff {
                b.push_str(&format!("\\{cp:04x}"));
            } else {
                b.push_str(&format!("\\+{cp:06x}"));
            }
        } else {
            if c == '"' || c == '\\' {
                b.push(c);
            }
            b.push(c);
        }
    }
    b.push('"');
    b
}

/// `java.text.MessageFormat.format(pattern, params)` for the patterns of H2's messages: `{n}` placeholders,
/// `'` quoting (`''` is one apostrophe).
fn message_format(pattern: &str, params: &[Option<String>]) -> String {
    let mut out = String::new();
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    let mut quoted = false;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if i + 1 < chars.len() && chars[i + 1] == '\'' {
                out.push('\'');
                i += 2;
                continue;
            }
            quoted = !quoted;
            i += 1;
            continue;
        }
        if c == '{' && !quoted {
            if let Some(close) = chars[i..].iter().position(|&x| x == '}') {
                let idx: String = chars[i + 1..i + close].iter().collect();
                if let Ok(n) = idx.trim().parse::<usize>() {
                    match params.get(n) {
                        Some(Some(p)) => out.push_str(p),
                        Some(None) => out.push_str("null"),
                        None => out.push_str(&format!("{{{n}}}")),
                    }
                    i += close + 1;
                    continue;
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// `DbException.translate(key, params)`: the English message of a SQLState with quoted parameters.
pub fn translate(state: &str, params: &[Option<&str>]) -> String {
    let pattern = MESSAGES.iter().find(|(k, _)| *k == state).map(|(_, v)| *v);
    let Some(pattern) = pattern else { return format!("(Message {state} not found)") };
    let params: Vec<Option<String>> =
        params.iter().map(|p| p.map(|s| if s.is_empty() { s.to_string() } else { quote(s) })).collect();
    message_format(pattern, &params)
}

#[derive(Clone, PartialEq, Eq)]
pub struct DbException {
    pub error_code: i32,
    pub sql_state: String,
    /// The translated message, without the SQL statement and the code suffix.
    pub original_message: String,
    pub sql: Option<String>,
}

impl DbException {
    /// `DbException.get(errorCode, params...)`.
    pub fn get(error_code: i32, params: &[&str]) -> Self {
        let p: Vec<Option<&str>> = params.iter().map(|s| Some(*s)).collect();
        Self::get_opt(error_code, &p)
    }

    /// `DbException.get` with parameters that may be `null`.
    pub fn get_opt(error_code: i32, params: &[Option<&str>]) -> Self {
        let state = get_state(error_code);
        let message = translate(&state, params);
        DbException { error_code, sql_state: state, original_message: message, sql: None }
    }

    /// `DbException.fromUser(sqlstate, message)`: an arbitrary SQLSTATE, error code 0, the message untranslated.
    pub fn from_user(sql_state: &str, message: &str) -> Self {
        let (sql_state, original_message) = (sql_state.to_string(), message.to_string());
        DbException { error_code: 0, sql_state, original_message, sql: None }
    }

    /// A part of H2 this port does not cover yet (reported as `FEATURE_NOT_SUPPORTED_1`, marked as a port gap).
    pub fn unsupported(what: &str) -> Self {
        let mut e = DbException::get(FEATURE_NOT_SUPPORTED_1, &[]);
        e.original_message = format!("Feature not supported: \"{PORT_GAP}{what}\"");
        e
    }

    /// Whether this error is a gap of the port rather than an answer H2 would give.
    pub fn is_port_gap(&self) -> bool {
        self.error_code == FEATURE_NOT_SUPPORTED_1 && self.original_message.contains(PORT_GAP)
    }

    /// `DbException.getInvalidValueException(param, value)`.
    pub fn get_invalid_value(param: &str, value: &str) -> Self {
        DbException::get(INVALID_VALUE_2, &[value, param])
    }

    /// `DbException.getInternalError(s)`.
    pub fn internal(s: &str) -> Self {
        DbException::get(GENERAL_ERROR_1, &[s])
    }

    /// `DbException.addSQL(sql)`: sets the statement if none is set yet.
    pub fn add_sql(mut self, sql: &str) -> Self {
        if self.sql.is_none() {
            self.sql = Some(if sql.contains(HIDE_SQL) { "-".to_string() } else { sql.to_string() });
        }
        self
    }

    /// `DbException.buildMessageForException`.
    pub fn message(&self) -> String {
        let mut s = self.original_message.clone();
        if let Some(sql) = &self.sql {
            s.push_str("; SQL statement:\n");
            s.push_str(sql);
        }
        s.push_str(&format!(" [{}-{}]", self.error_code, BUILD_ID));
        s
    }
}

/// `DbException.getSyntaxError(sql, index)`.
pub fn syntax_error(sql: &str, index: usize) -> DbException {
    let u: Vec<u16> = sql.encode_utf16().collect();
    let s = String::from_utf16_lossy(&crate::util::string_utils::add_asterisk(&u, index));
    DbException::get(SYNTAX_ERROR_1, &[&s])
}

/// `DbException.getSyntaxError(sql, index, expected)`.
pub fn syntax_error_expected(sql: &str, index: usize, expected: &str) -> DbException {
    let u: Vec<u16> = sql.encode_utf16().collect();
    let s = String::from_utf16_lossy(&crate::util::string_utils::add_asterisk(&u, index));
    DbException::get(SYNTAX_ERROR_2, &[&s, expected])
}

/// `DbException.getSyntaxError(errorCode, sqlCommand, index, params...)`: the statement with `[*]` follows the
/// parameters.
pub fn syntax_error_code(error_code: i32, sql: &str, index: usize, params: &[&str]) -> DbException {
    let u: Vec<u16> = sql.encode_utf16().collect();
    let s = String::from_utf16_lossy(&crate::util::string_utils::add_asterisk(&u, index));
    let mut p: Vec<&str> = params.to_vec();
    p.push(&s);
    DbException::get(error_code, &p)
}

impl fmt::Display for DbException {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl fmt::Debug for DbException {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for DbException {}

/// `TestScript.ERROR_CODE_TO_NAME`: the public `ErrorCode` constants by value, deprecated ones excluded
/// (generated from upstream `org/h2/api/ErrorCode.java`; the last name wins for a duplicated value, as in the map).
pub const ERROR_CODE_NAMES: &[(i32, &str)] = &[
    (2000, "NO_DATA_AVAILABLE"),
    (7001, "INVALID_PARAMETER_COUNT_2"),
    (8000, "ERROR_OPENING_DATABASE_1"),
    (21002, "COLUMN_COUNT_DOES_NOT_MATCH"),
    (22001, "VALUE_TOO_LONG_2"),
    (22003, "NUMERIC_VALUE_OUT_OF_RANGE_1"),
    (22004, "NUMERIC_VALUE_OUT_OF_RANGE_2"),
    (22007, "INVALID_DATETIME_CONSTANT_2"),
    (22012, "DIVISION_BY_ZERO_1"),
    (22013, "INVALID_PRECEDING_OR_FOLLOWING_1"),
    (22018, "DATA_CONVERSION_ERROR_1"),
    (22025, "LIKE_ESCAPE_ERROR_1"),
    (22030, "ENUM_VALUE_NOT_PERMITTED"),
    (22032, "ENUM_EMPTY"),
    (22033, "ENUM_DUPLICATE"),
    (22034, "ARRAY_ELEMENT_ERROR_2"),
    (22035, "NULL_VALUE_IN_ARRAY_TARGET"),
    (23502, "NULL_NOT_ALLOWED"),
    (23503, "REFERENTIAL_INTEGRITY_VIOLATED_CHILD_EXISTS_1"),
    (23505, "DUPLICATE_KEY_1"),
    (23506, "REFERENTIAL_INTEGRITY_VIOLATED_PARENT_MISSING_1"),
    (23507, "NO_DEFAULT_SET_1"),
    (23513, "CHECK_CONSTRAINT_VIOLATED_1"),
    (23514, "CHECK_CONSTRAINT_INVALID"),
    (28000, "WRONG_USER_OR_PASSWORD"),
    (40001, "DEADLOCK_1"),
    (42000, "SYNTAX_ERROR_1"),
    (42001, "SYNTAX_ERROR_2"),
    (42101, "TABLE_OR_VIEW_ALREADY_EXISTS_1"),
    (42102, "TABLE_OR_VIEW_NOT_FOUND_1"),
    (42103, "TABLE_OR_VIEW_NOT_FOUND_WITH_CANDIDATES_2"),
    (42104, "TABLE_OR_VIEW_NOT_FOUND_DATABASE_EMPTY_1"),
    (42111, "INDEX_ALREADY_EXISTS_1"),
    (42112, "INDEX_NOT_FOUND_1"),
    (42121, "DUPLICATE_COLUMN_NAME_1"),
    (42122, "COLUMN_NOT_FOUND_1"),
    (42131, "IDENTICAL_EXPRESSIONS_SHOULD_BE_USED"),
    (42602, "INVALID_NAME_1"),
    (42622, "NAME_TOO_LONG_2"),
    (54011, "TOO_MANY_COLUMNS_1"),
    (50000, "GENERAL_ERROR_1"),
    (50004, "UNKNOWN_DATA_TYPE_1"),
    (50100, "FEATURE_NOT_SUPPORTED_1"),
    (50200, "LOCK_TIMEOUT_1"),
    (57014, "STATEMENT_WAS_CANCELED"),
    (90000, "FUNCTION_MUST_RETURN_RESULT_SET_1"),
    (90001, "METHOD_NOT_ALLOWED_FOR_QUERY"),
    (90002, "METHOD_ONLY_ALLOWED_FOR_QUERY"),
    (90003, "HEX_STRING_ODD_1"),
    (90004, "HEX_STRING_WRONG_1"),
    (90005, "INVALID_TRIGGER_FLAGS_1"),
    (90006, "SEQUENCE_EXHAUSTED"),
    (90007, "OBJECT_CLOSED"),
    (90008, "INVALID_VALUE_2"),
    (90009, "SEQUENCE_ATTRIBUTES_INVALID_7"),
    (90010, "INVALID_TO_CHAR_FORMAT"),
    (90011, "URL_RELATIVE_TO_CWD"),
    (90012, "PARAMETER_NOT_SET_1"),
    (90013, "DATABASE_NOT_FOUND_1"),
    (90014, "PARSE_ERROR_1"),
    (90015, "SUM_OR_AVG_ON_WRONG_DATATYPE_1"),
    (90016, "MUST_GROUP_BY_COLUMN_1"),
    (90017, "SECOND_PRIMARY_KEY"),
    (90018, "TRACE_CONNECTION_NOT_CLOSED"),
    (90019, "CANNOT_DROP_CURRENT_USER"),
    (90020, "DATABASE_ALREADY_OPEN_1"),
    (90021, "UNSUPPORTED_SETTING_COMBINATION"),
    (90022, "FUNCTION_NOT_FOUND_1"),
    (90023, "COLUMN_MUST_NOT_BE_NULLABLE_1"),
    (90024, "FILE_RENAME_FAILED_2"),
    (90025, "FILE_DELETE_FAILED_1"),
    (90026, "SERIALIZATION_FAILED_1"),
    (90027, "DESERIALIZATION_FAILED_1"),
    (90028, "IO_EXCEPTION_1"),
    (90029, "NOT_ON_UPDATABLE_ROW"),
    (90030, "FILE_CORRUPTED_1"),
    (90031, "IO_EXCEPTION_2"),
    (90032, "USER_NOT_FOUND_1"),
    (90033, "USER_ALREADY_EXISTS_1"),
    (90034, "TRACE_FILE_ERROR_2"),
    (90035, "SEQUENCE_ALREADY_EXISTS_1"),
    (90036, "SEQUENCE_NOT_FOUND_1"),
    (90037, "VIEW_NOT_FOUND_1"),
    (90038, "VIEW_ALREADY_EXISTS_1"),
    (90039, "LOB_CLOSED_ON_TIMEOUT_1"),
    (90040, "ADMIN_RIGHTS_REQUIRED"),
    (90041, "TRIGGER_ALREADY_EXISTS_1"),
    (90042, "TRIGGER_NOT_FOUND_1"),
    (90043, "ERROR_CREATING_TRIGGER_OBJECT_3"),
    (90044, "ERROR_EXECUTING_TRIGGER_3"),
    (90045, "CONSTRAINT_ALREADY_EXISTS_1"),
    (90046, "URL_FORMAT_ERROR_2"),
    (90047, "DRIVER_VERSION_ERROR_2"),
    (90048, "FILE_VERSION_ERROR_1"),
    (90049, "FILE_ENCRYPTION_ERROR_1"),
    (90050, "WRONG_PASSWORD_FORMAT"),
    (90052, "SUBQUERY_IS_NOT_SINGLE_COLUMN"),
    (90053, "SCALAR_SUBQUERY_CONTAINS_MORE_THAN_ONE_ROW"),
    (90054, "INVALID_USE_OF_AGGREGATE_FUNCTION_1"),
    (90055, "UNSUPPORTED_CIPHER"),
    (90056, "INVALID_TO_DATE_FORMAT"),
    (90057, "CONSTRAINT_NOT_FOUND_1"),
    (90058, "COMMIT_ROLLBACK_NOT_ALLOWED"),
    (90059, "AMBIGUOUS_COLUMN_NAME_1"),
    (90060, "UNSUPPORTED_LOCK_METHOD_1"),
    (90061, "EXCEPTION_OPENING_PORT_2"),
    (90062, "FILE_CREATION_FAILED_1"),
    (90063, "SAVEPOINT_IS_INVALID_1"),
    (90064, "SAVEPOINT_IS_UNNAMED"),
    (90065, "SAVEPOINT_IS_NAMED"),
    (90066, "DUPLICATE_PROPERTY_1"),
    (90067, "CONNECTION_BROKEN_1"),
    (90068, "ORDER_BY_NOT_IN_RESULT"),
    (90069, "ROLE_ALREADY_EXISTS_1"),
    (90070, "ROLE_NOT_FOUND_1"),
    (90071, "USER_OR_ROLE_NOT_FOUND_1"),
    (90072, "ROLES_AND_RIGHT_CANNOT_BE_MIXED"),
    (90073, "METHODS_MUST_HAVE_DIFFERENT_PARAMETER_COUNTS_2"),
    (90074, "ROLE_ALREADY_GRANTED_1"),
    (90075, "COLUMN_IS_PART_OF_INDEX_1"),
    (90076, "FUNCTION_ALIAS_ALREADY_EXISTS_1"),
    (90077, "FUNCTION_ALIAS_NOT_FOUND_1"),
    (90078, "SCHEMA_ALREADY_EXISTS_1"),
    (90079, "SCHEMA_NOT_FOUND_1"),
    (90080, "SCHEMA_NAME_MUST_MATCH"),
    (90081, "COLUMN_CONTAINS_NULL_VALUES_1"),
    (90082, "SEQUENCE_BELONGS_TO_A_TABLE_1"),
    (90083, "COLUMN_IS_REFERENCED_1"),
    (90084, "CANNOT_DROP_LAST_COLUMN"),
    (90085, "INDEX_BELONGS_TO_CONSTRAINT_2"),
    (90086, "CLASS_NOT_FOUND_1"),
    (90087, "METHOD_NOT_FOUND_1"),
    (90088, "UNKNOWN_MODE_1"),
    (90089, "COLLATION_CHANGE_WITH_DATA_TABLE_1"),
    (90090, "SCHEMA_CAN_NOT_BE_DROPPED_1"),
    (90091, "ROLE_CAN_NOT_BE_DROPPED_1"),
    (90093, "CLUSTER_ERROR_DATABASE_RUNS_ALONE"),
    (90094, "CLUSTER_ERROR_DATABASE_RUNS_CLUSTERED_1"),
    (90095, "STRING_FORMAT_ERROR_1"),
    (90096, "NOT_ENOUGH_RIGHTS_FOR_1"),
    (90097, "DATABASE_IS_READ_ONLY"),
    (90098, "DATABASE_IS_CLOSED"),
    (90099, "ERROR_SETTING_DATABASE_EVENT_LISTENER_2"),
    (90101, "WRONG_XID_FORMAT_1"),
    (90102, "UNSUPPORTED_COMPRESSION_OPTIONS_1"),
    (90103, "UNSUPPORTED_COMPRESSION_ALGORITHM_1"),
    (90104, "COMPRESSION_ERROR"),
    (90105, "EXCEPTION_IN_FUNCTION_1"),
    (90106, "CANNOT_TRUNCATE_1"),
    (90107, "CANNOT_DROP_2"),
    (90108, "OUT_OF_MEMORY"),
    (90109, "VIEW_IS_INVALID_2"),
    (90110, "TYPES_ARE_NOT_COMPARABLE_2"),
    (90111, "ERROR_ACCESSING_LINKED_TABLE_2"),
    (90112, "ROW_NOT_FOUND_WHEN_DELETING_1"),
    (90113, "UNSUPPORTED_SETTING_1"),
    (90114, "CONSTANT_ALREADY_EXISTS_1"),
    (90115, "CONSTANT_NOT_FOUND_1"),
    (90116, "LITERALS_ARE_NOT_ALLOWED"),
    (90117, "REMOTE_CONNECTION_NOT_ALLOWED"),
    (90118, "CANNOT_DROP_TABLE_1"),
    (90119, "DOMAIN_ALREADY_EXISTS_1"),
    (90120, "DOMAIN_NOT_FOUND_1"),
    (90121, "DATABASE_CALLED_AT_SHUTDOWN"),
    (90122, "WITH_TIES_WITHOUT_ORDER_BY"),
    (90123, "CANNOT_MIX_INDEXED_AND_UNINDEXED_PARAMS"),
    (90124, "FILE_NOT_FOUND_1"),
    (90125, "INVALID_CLASS_2"),
    (90126, "DATABASE_IS_NOT_PERSISTENT"),
    (90127, "RESULT_SET_NOT_UPDATABLE"),
    (90128, "RESULT_SET_NOT_SCROLLABLE"),
    (90129, "TRANSACTION_NOT_FOUND_1"),
    (90130, "METHOD_NOT_ALLOWED_FOR_PREPARED_STATEMENT"),
    (90131, "CONCURRENT_UPDATE_1"),
    (90132, "AGGREGATE_NOT_FOUND_1"),
    (90133, "CANNOT_CHANGE_SETTING_WHEN_OPEN_1"),
    (90134, "ACCESS_DENIED_TO_CLASS_1"),
    (90135, "DATABASE_IS_IN_EXCLUSIVE_MODE"),
    (90136, "WINDOW_NOT_FOUND_1"),
    (90137, "CAN_ONLY_ASSIGN_TO_VARIABLE_1"),
    (90138, "INVALID_DATABASE_NAME_1"),
    (90139, "PUBLIC_STATIC_JAVA_METHOD_NOT_FOUND_1"),
    (90140, "RESULT_SET_READONLY"),
    (90141, "JAVA_OBJECT_SERIALIZER_CHANGE_WITH_DATA_TABLE"),
    (90142, "STEP_SIZE_MUST_NOT_BE_ZERO"),
    (90143, "ROW_NOT_FOUND_IN_PRIMARY_INDEX"),
    (90144, "AUTHENTICATOR_NOT_AVAILABLE"),
    (90145, "FOR_UPDATE_IS_NOT_ALLOWED_IN_DISTINCT_OR_GROUPED_SELECT"),
    (90146, "DATABASE_NOT_FOUND_WITH_IF_EXISTS_1"),
    (90147, "METHOD_DISABLED_ON_AUTOCOMMIT_TRUE"),
    (90148, "CURRENT_SEQUENCE_VALUE_IS_NOT_DEFINED_IN_SESSION_1"),
    (90149, "REMOTE_DATABASE_NOT_FOUND_1"),
    (90150, "INVALID_VALUE_PRECISION"),
    (90151, "INVALID_VALUE_SCALE"),
    (90152, "CONSTRAINT_IS_USED_BY_CONSTRAINT_2"),
    (90153, "UNCOMPARABLE_REFERENCED_COLUMN_2"),
    (90154, "GENERATED_COLUMN_CANNOT_BE_ASSIGNED_1"),
    (90155, "GENERATED_COLUMN_CANNOT_BE_UPDATABLE_BY_CONSTRAINT_2"),
    (90156, "COLUMN_ALIAS_IS_NOT_SPECIFIED_1"),
    (90157, "GROUP_BY_NOT_IN_THE_RESULT"),
];

/// The `ErrorCode` constant name of a code (`TestScript.ERROR_CODE_TO_NAME.get`), `None` for an unknown code.
pub fn error_code_name(code: i32) -> Option<&'static str> {
    ERROR_CODE_NAMES.iter().find(|(c, _)| *c == code).map(|(_, n)| *n)
}
