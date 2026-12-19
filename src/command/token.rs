//! `org.h2.command.Token` and the keyword constants of `org.h2.util.ParserUtil`.

/// `ParserUtil.KEYWORD`: an additional keyword (only reserved where H2 says so).
pub const KEYWORD: i32 = 1;
/// `ParserUtil.IDENTIFIER`.
pub const IDENTIFIER: i32 = 2;

/// The keyword texts in token type order, starting at [`FIRST_KEYWORD`] (`ParserUtil` constants, which must stay
/// sorted).
pub const KEYWORDS: [&str; 89] = [
    "ALL",
    "AND",
    "ANY",
    "ARRAY",
    "AS",
    "ASYMMETRIC",
    "AUTHORIZATION",
    "BETWEEN",
    "CASE",
    "CAST",
    "CHECK",
    "CONSTRAINT",
    "CROSS",
    "CURRENT_CATALOG",
    "CURRENT_DATE",
    "CURRENT_PATH",
    "CURRENT_ROLE",
    "CURRENT_SCHEMA",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "CURRENT_USER",
    "DAY",
    "DEFAULT",
    "DISTINCT",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "FALSE",
    "FETCH",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "HOUR",
    "IF",
    "IN",
    "INNER",
    "INTERSECT",
    "INTERVAL",
    "IS",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "LIMIT",
    "LOCALTIME",
    "LOCALTIMESTAMP",
    "MINUS",
    "MINUTE",
    "MONTH",
    "NATURAL",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "PRIMARY",
    "QUALIFY",
    "RIGHT",
    "ROW",
    "ROWNUM",
    "SECOND",
    "SELECT",
    "SESSION_USER",
    "SET",
    "SOME",
    "SYMMETRIC",
    "SYSTEM_USER",
    "TABLE",
    "TO",
    "TRUE",
    "UESCAPE",
    "UNION",
    "UNIQUE",
    "UNKNOWN",
    "USER",
    "USING",
    "VALUE",
    "VALUES",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
    "YEAR",
    "_ROWID_",
];

pub const FIRST_KEYWORD: i32 = IDENTIFIER + 1;

macro_rules! keywords {
    ($($name:ident = $i:expr),* $(,)?) => { $(pub const $name: i32 = FIRST_KEYWORD + $i;)* };
}

keywords! {
    ALL = 0, AND = 1, ANY = 2, ARRAY = 3, AS = 4, ASYMMETRIC = 5, AUTHORIZATION = 6, BETWEEN = 7, CASE = 8,
    CAST = 9, CHECK = 10, CONSTRAINT = 11, CROSS = 12, CURRENT_CATALOG = 13, CURRENT_DATE = 14, CURRENT_PATH = 15,
    CURRENT_ROLE = 16, CURRENT_SCHEMA = 17, CURRENT_TIME = 18, CURRENT_TIMESTAMP = 19, CURRENT_USER = 20,
    DAY = 21, DEFAULT = 22, DISTINCT = 23, ELSE = 24, END = 25, EXCEPT = 26, EXISTS = 27, FALSE = 28,
    FETCH = 29, FOR = 30, FOREIGN = 31, FROM = 32, FULL = 33, GROUP = 34, HAVING = 35, HOUR = 36, IF = 37,
    IN = 38, INNER = 39, INTERSECT = 40, INTERVAL = 41, IS = 42, JOIN = 43, KEY = 44, LEFT = 45, LIKE = 46,
    LIMIT = 47, LOCALTIME = 48, LOCALTIMESTAMP = 49, MINUS = 50, MINUTE = 51, MONTH = 52, NATURAL = 53,
    NOT = 54, NULL = 55, OFFSET = 56, ON = 57, OR = 58, ORDER = 59, PRIMARY = 60, QUALIFY = 61, RIGHT = 62,
    ROW = 63, ROWNUM = 64, SECOND = 65, SELECT = 66, SESSION_USER = 67, SET = 68, SOME = 69, SYMMETRIC = 70,
    SYSTEM_USER = 71, TABLE = 72, TO = 73, TRUE = 74, UESCAPE = 75, UNION = 76, UNIQUE = 77, UNKNOWN = 78,
    USER = 79, USING = 80, VALUE = 81, VALUES = 82, WHEN = 83, WHERE = 84, WINDOW = 85, WITH = 86, YEAR = 87,
    _ROWID_ = 88,
}

pub const LAST_KEYWORD: i32 = _ROWID_;
pub const PARAMETER: i32 = LAST_KEYWORD + 1;
pub const END_OF_INPUT: i32 = PARAMETER + 1;
pub const LITERAL: i32 = END_OF_INPUT + 1;
pub const EQUAL: i32 = LITERAL + 1;
pub const BIGGER_EQUAL: i32 = EQUAL + 1;
pub const BIGGER: i32 = BIGGER_EQUAL + 1;
pub const SMALLER: i32 = BIGGER + 1;
pub const SMALLER_EQUAL: i32 = SMALLER + 1;
pub const NOT_EQUAL: i32 = SMALLER_EQUAL + 1;
pub const AT: i32 = NOT_EQUAL + 1;
pub const MINUS_SIGN: i32 = AT + 1;
pub const PLUS_SIGN: i32 = MINUS_SIGN + 1;
pub const CONCATENATION: i32 = PLUS_SIGN + 1;
pub const OPEN_PAREN: i32 = CONCATENATION + 1;
pub const CLOSE_PAREN: i32 = OPEN_PAREN + 1;
pub const SPATIAL_INTERSECTS: i32 = CLOSE_PAREN + 1;
pub const ASTERISK: i32 = SPATIAL_INTERSECTS + 1;
pub const COMMA: i32 = ASTERISK + 1;
pub const DOT: i32 = COMMA + 1;
pub const OPEN_BRACE: i32 = DOT + 1;
pub const CLOSE_BRACE: i32 = OPEN_BRACE + 1;
pub const SLASH: i32 = CLOSE_BRACE + 1;
pub const PERCENT: i32 = SLASH + 1;
pub const SEMICOLON: i32 = PERCENT + 1;
pub const COLON: i32 = SEMICOLON + 1;
pub const OPEN_BRACKET: i32 = COLON + 1;
pub const CLOSE_BRACKET: i32 = OPEN_BRACKET + 1;
pub const TILDE: i32 = CLOSE_BRACKET + 1;
pub const COLON_COLON: i32 = TILDE + 1;
pub const COLON_EQ: i32 = COLON_COLON + 1;
pub const NOT_TILDE: i32 = COLON_EQ + 1;

const SYMBOLS: [&str; 28] = [
    "=", ">=", ">", "<", "<=", "<>", "@", "-", "+", "||", "(", ")", "&&", "*", ",", ".", "{", "}", "/", "%", ";", ":",
    "[", "]", "~", "::", ":=", "!~",
];

/// `Token.TOKENS[type]`: the text of a keyword or symbol token, `None` for identifiers, literals and the end.
pub fn token_text(t: i32) -> Option<&'static str> {
    if (FIRST_KEYWORD..=LAST_KEYWORD).contains(&t) {
        return Some(KEYWORDS[(t - FIRST_KEYWORD) as usize]);
    }
    if t == PARAMETER {
        return Some("?");
    }
    if (EQUAL..=NOT_TILDE).contains(&t) {
        return Some(SYMBOLS[(t - EQUAL) as usize]);
    }
    None
}

/// `ParserBase.isKeyword(tokenType)`.
pub fn is_keyword(t: i32) -> bool {
    (FIRST_KEYWORD..=LAST_KEYWORD).contains(&t)
}

/// `ParserUtil.getTokenType(s, ignoreCase, additionalKeywords)`.
pub fn get_token_type(s: &str, ignore_case: bool, additional_keywords: bool) -> i32 {
    let len = s.encode_utf16().count();
    if len <= 1 || len > 17 {
        return IDENTIFIER;
    }
    let s = if ignore_case { crate::util::string_utils::to_upper_english(s) } else { s.to_string() };
    if let Some(i) = KEYWORDS.iter().position(|k| *k == s) {
        return FIRST_KEYWORD + i as i32;
    }
    const ADDITIONAL: [&str; 11] =
        ["BOTH", "GROUPS", "ILIKE", "LEADING", "OVER", "PARTITION", "RANGE", "REGEXP", "ROWS", "TOP", "TRAILING"];
    if additional_keywords && ADDITIONAL.contains(&s.as_str()) {
        return KEYWORD;
    }
    IDENTIFIER
}

/// `ParserUtil.isSimpleIdentifier(s, databaseToUpper, databaseToLower)`.
pub fn is_simple_identifier(s: &str, to_upper: bool, to_lower: bool) -> bool {
    let check = |c: char| {
        if to_upper {
            c.is_ascii_uppercase()
        } else if to_lower {
            c.is_ascii_lowercase()
        } else {
            c.is_ascii_alphabetic()
        }
    };
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if check(c) => {}
        _ => return false,
    }
    if !chars.all(|c| c == '_' || c.is_ascii_digit() || check(c)) {
        return false;
    }
    get_token_type(s, !to_upper, true) == IDENTIFIER
}

/// `ParserBase.parseNonKeywords`: the token types the `NON_KEYWORDS` setting names.
pub fn non_keyword_types(names: &[String]) -> Vec<i32> {
    let mut out: Vec<i32> =
        names.iter().filter_map(|n| KEYWORDS.iter().position(|k| k == n)).map(|i| FIRST_KEYWORD + i as i32).collect();
    out.sort();
    out.dedup();
    out
}

/// `ParserBase.formatNonKeywords`: the keyword names of the `NON_KEYWORDS` setting, comma-separated.
pub fn format_non_keywords(types: &[i32]) -> String {
    types
        .iter()
        .filter_map(|t| t.checked_sub(FIRST_KEYWORD).and_then(|i| KEYWORDS.get(i as usize)))
        .copied()
        .collect::<Vec<_>>()
        .join(",")
}

/// A literal token's value, as the tokenizer read it (numbers keep their decimal text).
#[derive(Clone, Debug, PartialEq)]
pub enum Literal {
    BinaryString(Vec<u8>),
    CharacterString {
        string: String,
        unicode: bool,
    },
    Integer(i32),
    Bigint(i64),
    /// `ValueNumeric` from an exact numeric literal or an integer beyond BIGINT: its decimal text.
    Numeric(String),
    /// `ValueDecfloat` from an approximate numeric literal: its text.
    Decfloat(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    Identifier {
        name: String,
        quoted: bool,
        unicode: bool,
    },
    Keyword(i32),
    /// A keyword the `NON_KEYWORDS` setting allows as an identifier.
    KeywordOrIdentifier(i32, String),
    Literal(Literal),
    /// `?` / `?n` / `$n`: the 1-based parameter index once assigned.
    Parameter(i32),
    EndOfInput,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    /// Start offset in UTF-16 units.
    pub start: usize,
    pub kind: TokenKind,
}

impl Token {
    /// `tokenType()`.
    pub fn token_type(&self) -> i32 {
        match &self.kind {
            TokenKind::Identifier { .. } => IDENTIFIER,
            TokenKind::Keyword(t) | TokenKind::KeywordOrIdentifier(t, _) => *t,
            TokenKind::Literal(_) => LITERAL,
            TokenKind::Parameter(_) => PARAMETER,
            TokenKind::EndOfInput => END_OF_INPUT,
        }
    }

    /// `asIdentifier()`.
    pub fn as_identifier(&self) -> Option<String> {
        match &self.kind {
            TokenKind::Identifier { name, .. } => Some(name.clone()),
            TokenKind::Keyword(t) => token_text(*t).map(str::to_string),
            TokenKind::KeywordOrIdentifier(_, name) => Some(name.clone()),
            TokenKind::Parameter(_) => Some("?".to_string()),
            _ => None,
        }
    }

    /// `isQuoted()`.
    pub fn is_quoted(&self) -> bool {
        matches!(&self.kind, TokenKind::Identifier { quoted: true, .. })
    }

    /// `toString()` as the parser shows a token in messages (literals as their trace SQL).
    pub fn display(&self) -> String {
        match &self.kind {
            TokenKind::Identifier { name, quoted, .. } => {
                if *quoted {
                    let mut b = String::new();
                    crate::util::string_utils::quote_identifier(&mut b, name);
                    b
                } else {
                    name.clone()
                }
            }
            TokenKind::Keyword(t) => token_text(*t).unwrap_or("").to_string(),
            TokenKind::KeywordOrIdentifier(_, name) => name.clone(),
            TokenKind::Literal(l) => match l {
                Literal::Integer(i) => i.to_string(),
                Literal::Bigint(i) => i.to_string(),
                Literal::Numeric(s) | Literal::Decfloat(s) => s.clone(),
                Literal::CharacterString { string, .. } => {
                    let mut b = String::new();
                    crate::util::string_utils::quote_string_sql(&mut b, string);
                    b
                }
                Literal::BinaryString(bytes) => {
                    format!("X'{}'", crate::mvstore::data_utils::convert_bytes_to_hex(bytes))
                }
            },
            TokenKind::Parameter(i) => {
                if *i == 0 {
                    "?".to_string()
                } else {
                    format!("?{i}")
                }
            }
            TokenKind::EndOfInput => String::new(),
        }
    }
}
