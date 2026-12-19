//! `MVStoreException` and the error codes of `org.h2.mvstore.DataUtils`.

use std::fmt;

/// `org.h2.engine.Constants` VERSION_MAJOR.VERSION_MINOR.BUILD_ID, appended to every message.
pub const VERSION: &str = "2.3.230";

pub const ERROR_READING_FAILED: i32 = 1;
pub const ERROR_WRITING_FAILED: i32 = 2;
pub const ERROR_INTERNAL: i32 = 3;
pub const ERROR_CLOSED: i32 = 4;
pub const ERROR_UNSUPPORTED_FORMAT: i32 = 5;
pub const ERROR_FILE_CORRUPT: i32 = 6;
pub const ERROR_FILE_LOCKED: i32 = 7;
pub const ERROR_SERIALIZATION: i32 = 8;
pub const ERROR_CHUNK_NOT_FOUND: i32 = 9;
pub const ERROR_BLOCK_NOT_FOUND: i32 = 50;
pub const ERROR_TRANSACTION_CORRUPT: i32 = 100;
pub const ERROR_TRANSACTION_LOCKED: i32 = 101;
pub const ERROR_TOO_MANY_OPEN_TRANSACTIONS: i32 = 102;
pub const ERROR_TRANSACTION_ILLEGAL_STATE: i32 = 103;
pub const ERROR_TRANSACTION_TOO_BIG: i32 = 104;
pub const ERROR_TRANSACTIONS_DEADLOCK: i32 = 105;
pub const ERROR_UNKNOWN_DATA_TYPE: i32 = 106;

/// `org.h2.mvstore.MVStoreException`: an error code and the message `DataUtils.formatMessage` builds.
/// Error code 0 stands for `IllegalArgumentException` / `UnsupportedOperationException`, which H2 formats the
/// same way.
#[derive(Clone, PartialEq, Eq)]
pub struct MvStoreError {
    pub code: i32,
    pub message: String,
}

impl MvStoreError {
    /// `DataUtils.newMVStoreException(errorCode, message, arguments...)`.
    pub fn new(code: i32, pattern: &str, args: &[&dyn fmt::Display]) -> Self {
        MvStoreError { code, message: format_message(code, pattern, args) }
    }

    /// `DataUtils.newIllegalArgumentException(message, arguments...)`.
    pub fn illegal_argument(pattern: &str, args: &[&dyn fmt::Display]) -> Self {
        Self::new(0, pattern, args)
    }

    /// Wraps an I/O failure, as H2 does with the `IOException` as the last argument: the exception is the cause,
    /// which `DataUtils.formatMessage` leaves out of the message.
    pub fn io(code: i32, pattern: &str, args: &[&dyn fmt::Display], _cause: std::io::Error) -> Self {
        Self::new(code, pattern, args)
    }
}

impl fmt::Debug for MvStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MvStoreError({})", self.message)
    }
}

impl fmt::Display for MvStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MvStoreError {}

pub type Result<T> = std::result::Result<T, MvStoreError>;

/// `DataUtils.formatMessage`: `MessageFormat.format` over arguments already converted to strings (each cut to
/// 1000 characters), followed by ` [2.3.230/<code>]`.
pub fn format_message(code: i32, pattern: &str, args: &[&dyn fmt::Display]) -> String {
    let args: Vec<String> = args
        .iter()
        .map(|a| {
            let s = a.to_string();
            if s.chars().count() > 1000 {
                let cut: String = s.chars().take(1000).collect();
                cut + "..."
            } else {
                s
            }
        })
        .collect();
    let mut out = String::with_capacity(pattern.len() + 32);
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                // MessageFormat quoting: '' is a quote, '...' is literal text.
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    for q in chars.by_ref() {
                        if q == '\'' {
                            break;
                        }
                        out.push(q);
                    }
                }
            }
            '{' => {
                let mut index = String::new();
                for d in chars.by_ref() {
                    if d == '}' {
                        break;
                    }
                    index.push(d);
                }
                match index.trim().parse::<usize>().ok().and_then(|i| args.get(i)) {
                    Some(a) => out.push_str(a),
                    None => {
                        out.push('{');
                        out.push_str(&index);
                        out.push('}');
                    }
                }
            }
            _ => out.push(c),
        }
    }
    format!("{out} [{VERSION}/{code}]")
}

/// Shorthand for building an [`MvStoreError`] with `{n}` placeholders.
#[macro_export]
macro_rules! mv_error {
    ($code:expr, $pattern:expr $(, $arg:expr)* $(,)?) => {
        $crate::mvstore::error::MvStoreError::new($code, $pattern, &[$(&$arg as &dyn ::std::fmt::Display),*])
    };
}
