//! `org.h2.command.Parser` (with `ParserBase`): tokens to [`Statement`]s.
//!
//! The control flow and the order of every `readIf` follow H2's parser, so that syntax errors list the same
//! expected tokens (`expectedList`) and mark the same position. Unlike H2, the parser does not look up schema
//! objects while it reads: names stay unresolved and `Prepared.prepare` resolves them (the few decisions H2
//! takes from the schema during parsing are recorded in the statement and taken there). Statements outside what
//! Keycloak's corpus needs answer a port-gap error after reading their leading keywords.

use super::ast::*;
use super::token::*;
use super::tokenizer::{Tokenizer, TokenizerMode};
use crate::engine::session::IsolationLevel;
use crate::expression::analysis::{Bound, BoundType, Exclusion, Frame, FrameUnits, WindowFunctionType, WindowSpec};
use crate::expression::builtin::{Arity, Builtin};
use crate::expression::date_time_fn::DtFunction;
use crate::expression::*;
use crate::message::{self, DbException, syntax_error, syntax_error_expected};
use crate::util::big_decimal::BigDecimal;
use crate::value::Value;
use crate::value::type_info::{ExtTypeInfo, TypeInfo, vt};

type R<T> = Result<T, DbException>;

/// `Constants.MAX_IDENTIFIER_LENGTH`.
const MAX_IDENTIFIER_LENGTH: usize = 256;

/// What the parser takes from the session and the database settings.
#[derive(Clone, Debug)]
pub struct ParserSettings {
    pub identifiers_to_upper: bool,
    pub non_keywords: Vec<i32>,
    pub mode: TokenizerMode,
    pub variable_binary: bool,
    /// `SessionLocal.isTruncateLargeLength()`.
    pub truncate_large_length: bool,
    /// `SessionLocal.isQuirksMode()`: while the database starts (SYS replay).
    pub quirks_mode: bool,
    /// `Database.getShortName()` (for `catalog.schema.name`).
    pub database_short_name: String,
    /// `database.getMode()`.
    pub db_mode: &'static crate::engine::mode::Mode,
    /// `SessionLocal.systemIdentifier`: the next `_<n>` alias for an unnamed derived table.
    pub system_identifier: i32,
    /// The domain names of the session's current schema (a type name that is one is read as a domain).
    pub current_schema_domains: Vec<String>,
    /// `SessionLocal.getCurrentSchemaName()`.
    pub current_schema: String,
    pub schema_search_path: Option<Vec<String>>,
    /// The schema names (`database.getSchema(name)` while a function call is read).
    pub schemas: Vec<String>,
    /// The function aliases of every schema (`Schema.findFunction`).
    pub function_aliases: Vec<crate::schema::FunctionAlias>,
    /// `SessionLocal.getProcedure`: the session's prepared procedures (`PREPARE name AS ...`), each with whether
    /// its statement is a query.
    pub procedures: Vec<(String, bool)>,
    /// The user aggregates of every schema, as (schema, name) (`Schema.findAggregate`).
    pub user_aggregates: Vec<(String, String)>,
    /// `Database.isAllowBuiltinAliasOverride()`.
    pub allow_builtin_alias_override: bool,
    /// Whether a table or view named `TOP` exists in the current schema: `UPDATE TOP (1) T SET ...` outside the
    /// MSSQLServer mode reads `TOP` as a table name, which H2's parser resolves at once.
    pub table_named_top: bool,
    /// `Database.getIgnoreCase()`: `SET IGNORECASE TRUE`, not while the database starts.
    pub ignore_case: bool,
    /// `Database.getIgnoreCatalogs()`.
    pub ignore_catalogs: bool,
    /// `DbSettings.databaseToLower` (`identifiersToLower`).
    pub identifiers_to_lower: bool,
    /// `Database.getAllowLiterals()` (0 NONE, 1 NUMBERS, 2 ALL) of a statement whose literals are checked
    /// (`ParserBase.checkLiterals`: the session's own statements, not the replay of the database's SQL).
    pub allow_literals: i32,
    /// `Database.getDefaultTableType() == Table.TYPE_CACHED` (`SET DEFAULT_TABLE_TYPE`).
    pub default_table_cached: bool,
}

impl Default for ParserSettings {
    fn default() -> Self {
        ParserSettings {
            identifiers_to_upper: true,
            non_keywords: Vec::new(),
            mode: TokenizerMode::default(),
            variable_binary: false,
            truncate_large_length: false,
            quirks_mode: false,
            db_mode: crate::engine::mode::Mode::regular(),
            database_short_name: String::new(),
            system_identifier: 0,
            current_schema_domains: Vec::new(),
            current_schema: "PUBLIC".to_string(),
            schema_search_path: None,
            schemas: Vec::new(),
            function_aliases: Vec::new(),
            procedures: Vec::new(),
            user_aggregates: Vec::new(),
            allow_builtin_alias_override: false,
            table_named_top: false,
            ignore_case: false,
            ignore_catalogs: false,
            identifiers_to_lower: false,
            allow_literals: 2,
            default_table_cached: true,
        }
    }
}

/// `SetTypes.TYPES`.
const SET_TYPES: [&str; 46] = [
    "IGNORECASE",
    "MAX_LOG_SIZE",
    "MODE",
    "READONLY",
    "LOCK_TIMEOUT",
    "DEFAULT_LOCK_TIMEOUT",
    "DEFAULT_TABLE_TYPE",
    "CACHE_SIZE",
    "TRACE_LEVEL_SYSTEM_OUT",
    "TRACE_LEVEL_FILE",
    "TRACE_MAX_FILE_SIZE",
    "COLLATION",
    "CLUSTER",
    "WRITE_DELAY",
    "DATABASE_EVENT_LISTENER",
    "MAX_MEMORY_ROWS",
    "LOCK_MODE",
    "DB_CLOSE_DELAY",
    "THROTTLE",
    "MAX_MEMORY_UNDO",
    "MAX_LENGTH_INPLACE_LOB",
    "ALLOW_LITERALS",
    "SCHEMA",
    "OPTIMIZE_REUSE_RESULTS",
    "SCHEMA_SEARCH_PATH",
    "REFERENTIAL_INTEGRITY",
    "MAX_OPERATION_MEMORY",
    "EXCLUSIVE",
    "CREATE_BUILD",
    "@",
    "QUERY_TIMEOUT",
    "REDO_LOG_BINARY",
    "JAVA_OBJECT_SERIALIZER",
    "RETENTION_TIME",
    "QUERY_STATISTICS",
    "QUERY_STATISTICS_MAX_ENTRIES",
    "LAZY_QUERY_EXECUTION",
    "BUILTIN_ALIAS_OVERRIDE",
    "AUTHENTICATOR",
    "IGNORE_CATALOGS",
    "CATALOG",
    "NON_KEYWORDS",
    "TIME ZONE",
    "VARIABLE_BINARY",
    "DEFAULT_NULL_ORDERING",
    "TRUNCATE_LARGE_LENGTH",
];

/// `ConnectionInfo.IGNORED_BY_PARSER`.
const IGNORED_BY_PARSER: [&str; 16] = [
    "ACCESS_MODE_DATA",
    "AUTO_RECONNECT",
    "AUTO_SERVER",
    "AUTO_SERVER_PORT",
    "CACHE_TYPE",
    "DB_CLOSE_ON_EXIT",
    "FILE_LOCK",
    "JMX",
    "NETWORK_TIMEOUT",
    "OLD_INFORMATION_SCHEMA",
    "OPEN_NEW",
    "PAGE_SIZE",
    "RECOVER",
    "ASSERT",
    "BINARY_COLLATION",
    "PAGE_STORE",
];

/// Names `Parser.readFunction` knows (aggregates, built-ins, window and compatibility functions) beyond the
/// ones ported: a call to one of these is a gap of the port, any other name is `FUNCTION_NOT_FOUND_1`.
const KNOWN_FUNCTIONS: &str = ",LISTAGG,GROUP_CONCAT,STRING_AGG,ANY_VALUE,HISTOGRAM,BIT_NAND_AGG,BIT_NOR_AGG,BIT_XNOR_AGG,\
COVAR_POP,COVAR_SAMP,CORR,REGR_SLOPE,REGR_INTERCEPT,REGR_COUNT,REGR_R2,REGR_AVGX,REGR_AVGY,REGR_SXX,REGR_SYY,REGR_SXY,\
RANK,DENSE_RANK,PERCENT_RANK,CUME_DIST,PERCENTILE_CONT,PERCENTILE_DISC,MEDIAN,ARRAY_AGG,MODE,STATS_MODE,ENVELOPE,\
JSON_OBJECTAGG,JSON_ARRAYAGG,SIN,COS,TAN,COT,SINH,COSH,TANH,ASIN,ACOS,ATAN,ATAN2,LOG,LOG10,LN,EXP,POWER,SQRT,FLOOR,\
CEIL,CEILING,ROUND,ROUNDMAGIC,SIGN,TRUNC,TRUNCATE,DEGREES,RADIANS,BITAND,BITOR,BITXOR,BITNOT,BITNAND,BITNOR,BITXNOR,\
BITGET,BITCOUNT,LSHIFT,RSHIFT,ULSHIFT,URSHIFT,ROTATELEFT,ROTATERIGHT,EXTRACT,DATE_TRUNC,DATEADD,TIMESTAMPADD,\
DATEDIFF,TIMESTAMPDIFF,LAST_DAY,FORMATDATETIME,PARSEDATETIME,DAYNAME,MONTHNAME,CARDINALITY,ARRAY_MAX_CARDINALITY,\
LOCATE,INSERT,LPAD,RPAD,TRANSLATE,ASCII,CHAR,CHR,STRINGENCODE,STRINGDECODE,STRINGTOUTF8,UTF8TOSTRING,HEXTORAW,\
RAWTOHEX,SPACE,QUOTE_IDENT,TO_CHAR,REPEAT,OCTET_LENGTH,BIT_LENGTH,TRIM,LTRIM,RTRIM,BTRIM,REGEXP_LIKE,\
REGEXP_REPLACE,REGEXP_SUBSTR,XMLATTR,XMLCDATA,XMLCOMMENT,XMLNODE,XMLSTARTDOC,XMLTEXT,TRIM_ARRAY,ARRAY_CONTAINS,\
ARRAY_SLICE,COMPRESS,EXPAND,SOUNDEX,DIFFERENCE,JSON_OBJECT,JSON_ARRAY,ENCRYPT,DECRYPT,GREATEST,LEAST,HASH,ORA_HASH,\
RAND,RANDOM,SECURE_RAND,ABORT_SESSION,CANCEL_SESSION,AUTOCOMMIT,DATABASE_PATH,H2VERSION,LOCK_MODE,LOCK_TIMEOUT,\
MEMORY_FREE,MEMORY_USED,READONLY,SESSION_ID,TRANSACTION_ID,DISK_SPACE_USED,ESTIMATED_ENVELOPE,FILE_READ,FILE_WRITE,\
DATA_TYPE_SQL,DB_OBJECT_ID,DB_OBJECT_SQL,DB_OBJECT_SIZE,DB_OBJECT_TOTAL_SIZE,DB_OBJECT_APPROXIMATE_SIZE,\
DB_OBJECT_APPROXIMATE_TOTAL_SIZE,CSVWRITE,SIGNAL,TRUNCATE_VALUE,ZERO,PI,ROW_NUMBER,NTILE,LEAD,LAG,FIRST_VALUE,\
LAST_VALUE,NTH_VALUE,RATIO_TO_REPORT,ARRAY_APPEND,ARRAY_CAT,ARRAY_GET,ARRAY_LENGTH,DECODE,CASEWHEN,NVL2,CONVERT,\
IFNULL,NVL,CURDATE,TODAY,SYSTIMESTAMP,DAY,DAY_OF_MONTH,DAYOFMONTH,DAY_OF_WEEK,DAYOFWEEK,DAY_OF_YEAR,DAYOFYEAR,HOUR,\
ISO_DAY_OF_WEEK,ISO_WEEK,ISO_YEAR,MINUTE,MONTH,QUARTER,SECOND,WEEK,YEAR,CURTIME,SYSDATE,INSTR,POSITION,LCASE,SUBSTR,\
UCASE,CURRVAL,NEXTVAL,";

/// `BuiltinFunctions.FUNCTIONS`: the non-keyword built-in function names.
const BUILTIN_FUNCTIONS: &str = ",ABS,MOD,FLOOR,CEIL,ROUND,ROUNDMAGIC,SIGN,TRUNC,TRUNCATE,SIN,COS,TAN,COT,SINH,COSH,TANH,ASIN,ACOS,ATAN,LOG10,LN,\
EXP,SQRT,DEGREES,RADIANS,ATAN2,LOG,POWER,BITAND,BITOR,BITXOR,BITNOT,BITNAND,BITNOR,BITXNOR,BITGET,BITCOUNT,\
LSHIFT,RSHIFT,ULSHIFT,URSHIFT,ROTATELEFT,ROTATERIGHT,EXTRACT,DATE_TRUNC,DATEADD,DATEDIFF,TIMESTAMPADD,\
TIMESTAMPDIFF,FORMATDATETIME,PARSEDATETIME,DAYNAME,MONTHNAME,CARDINALITY,ARRAY_MAX_CARDINALITY,LOCATE,INSERT,\
REPLACE,LPAD,RPAD,TRANSLATE,UPPER,LOWER,ASCII,CHAR,CHR,STRINGENCODE,STRINGDECODE,STRINGTOUTF8,UTF8TOSTRING,\
HEXTORAW,RAWTOHEX,SPACE,QUOTE_IDENT,REPEAT,SUBSTRING,TO_CHAR,CHAR_LENGTH,CHARACTER_LENGTH,LENGTH,OCTET_LENGTH,\
BIT_LENGTH,TRIM,REGEXP_LIKE,REGEXP_REPLACE,REGEXP_SUBSTR,XMLATTR,XMLCDATA,XMLCOMMENT,XMLNODE,XMLSTARTDOC,\
XMLTEXT,TRIM_ARRAY,ARRAY_CONTAINS,ARRAY_SLICE,COMPRESS,EXPAND,SOUNDEX,DIFFERENCE,JSON_OBJECT,JSON_ARRAY,ENCRYPT,\
DECRYPT,COALESCE,GREATEST,LEAST,NULLIF,CONCAT,CONCAT_WS,HASH,ORA_HASH,RAND,RANDOM,SECURE_RAND,RANDOM_UUID,UUID,\
ABORT_SESSION,CANCEL_SESSION,AUTOCOMMIT,DATABASE_PATH,H2VERSION,LOCK_MODE,LOCK_TIMEOUT,MEMORY_FREE,MEMORY_USED,\
READONLY,SESSION_ID,TRANSACTION_ID,DISK_SPACE_USED,ESTIMATED_ENVELOPE,FILE_READ,FILE_WRITE,DATA_TYPE_SQL,\
DB_OBJECT_ID,DB_OBJECT_SQL,CSVWRITE,SIGNAL,TRUNCATE_VALUE,CURRVAL,NEXTVAL,ZERO,PI,UNNEST,TABLE_DISTINCT,CSVREAD,\
LINK_SCHEMA,";

/// What `parseTableConstraintIf` returns: an `AlterTableAddConstraint`, or a `CreateIndex` (`KEY` / `INDEX` of the
/// MySQL modes).
enum TableElement {
    Constraint(AddConstraint),
    Index(CreateIndex),
}

/// What `readIf(Object...)` tests: a token type or an unquoted identifier text.
#[derive(Clone, Copy)]
enum T<'a> {
    Type(i32),
    Name(&'a str),
}

/// `Parser`.
pub struct Parser {
    settings: ParserSettings,
    sql_command: String,
    tokens: Vec<Token>,
    token_index: isize,
    current_token_type: i32,
    current_token: Option<String>,
    expected_list: Option<Vec<String>>,
    parameter_count: usize,
    /// `Parser.recompileAlways`: the statement is prepared again on every execution, with its parameter values
    /// (LIKE, ILIKE and REGEXP, whose optimizer reads the pattern's value).
    recompile_always: bool,
    /// The `{1: value, ...}` parameter values after the statement (`Parser.prepareCommand`).
    param_values: Vec<(usize, Expression)>,
    /// `currentPrepared instanceof Insert`, while its `ON DUPLICATE KEY UPDATE` assignments are read: `VALUES(c)`.
    in_on_duplicate: bool,
    /// The statement to parse starts at this UTF-16 offset of the SQL (a later statement of a command list, whose
    /// parameters are numbered over the whole text, as `Parser.getRemainingTokens` keeps them).
    start_offset: usize,
    /// The index of the first token at `start_offset`.
    first_token: isize,
    /// `Parser.schemaName`.
    schema_name: Option<String>,
    /// `parseDomainConstraint`: `VALUE` is the domain's value.
    parse_domain_constraint: bool,
    /// `currentSelect != null` (aggregates are only allowed inside a SELECT).
    in_select: bool,
    /// `parsingRecursiveWithList`.
    parsing_recursive_with_list: bool,
    /// The names of the common table expressions in scope (`queryScope`), innermost WITH last.
    cte_names: Vec<Vec<String>>,
}

impl Parser {
    pub fn new(settings: ParserSettings) -> Self {
        Parser {
            settings,
            sql_command: String::new(),
            tokens: Vec::new(),
            token_index: -1,
            current_token_type: -1,
            current_token: None,
            expected_list: None,
            parameter_count: 0,
            recompile_always: false,
            param_values: Vec::new(),
            in_on_duplicate: false,
            start_offset: 0,
            first_token: 0,
            schema_name: None,
            parse_domain_constraint: false,
            in_select: false,
            parsing_recursive_with_list: false,
            cte_names: Vec::new(),
        }
    }

    /// The session's next system identifier after parsing (`SessionLocal.systemIdentifier`).
    pub fn system_identifier(&self) -> i32 {
        self.settings.system_identifier
    }

    /// `SessionLocal.getNextSystemIdentifier(sqlCommand)`.
    fn next_system_identifier(&mut self) -> String {
        loop {
            let id = format!("_{}", self.settings.system_identifier);
            self.settings.system_identifier += 1;
            if !self.sql_command.contains(&id) {
                return id;
            }
        }
    }

    /// `Parser.parseExpression(sql)` / `parseDomainConstraintExpression(sql)`.
    pub fn parse_expression(&mut self, sql: &str, domain_constraint: bool) -> R<Expression> {
        self.initialize(sql)?;
        self.expected_list = None;
        self.read()?;
        self.parse_domain_constraint = domain_constraint;
        let r = self.read_expression();
        self.parse_domain_constraint = false;
        r.map_err(|e| e.add_sql(sql))
    }

    /// `Parser.prepareCommand(sql)` up to `prepare()`: one statement, optionally followed by semicolons.
    pub fn parse_command(&mut self, sql: &str) -> R<Parsed> {
        self.parse_command_inner(sql).map_err(|e| e.add_sql(sql))
    }

    /// The statement of `sql` that starts at the UTF-16 offset `offset` (a later statement of a command list); its
    /// parameters are numbered over the whole text.
    pub fn parse_command_at(&mut self, sql: &str, offset: usize) -> R<Parsed> {
        self.start_offset = offset;
        self.parse_command_inner(sql).map_err(|e| e.add_sql(sql))
    }

    fn parse_command_inner(&mut self, sql: &str) -> R<Parsed> {
        let statement = self.parse(sql)?;
        if self.current_token_type != SEMICOLON && self.current_token_type != END_OF_INPUT {
            self.add_expected_type(SEMICOLON);
            return Err(self.get_syntax_error());
        }
        let start = self.token().start;
        let u: Vec<u16> = sql.encode_utf16().collect();
        let from = self.start_offset.min(u.len());
        let command_sql = if start < u.len() {
            String::from_utf16_lossy(&u[from..start])
        } else {
            String::from_utf16_lossy(&u[from..])
        };
        let mut remaining = None;
        if self.current_token_type == SEMICOLON {
            // Parser.prepareCommand: the text after the `;` becomes a CommandList's remaining
            self.read()?;
            while self.current_token_type == SEMICOLON {
                self.read()?;
            }
            if self.current_token_type != END_OF_INPUT {
                let at = self.token().start;
                remaining = Some(String::from_utf16_lossy(&u[at.min(u.len())..]));
            }
        }
        Ok(Parsed {
            statement,
            sql: command_sql,
            parameter_count: self.parameter_count,
            remaining,
            prepare_always: self.recompile_always,
            param_values: std::mem::take(&mut self.param_values),
        })
    }

    /// `Parser.parse(sql, null)`: a fast parse, then on a plain syntax error a second one collecting the
    /// expected tokens.
    fn parse(&mut self, sql: &str) -> R<Statement> {
        self.initialize(sql)?;
        match self.parse_with(false) {
            Ok(s) => Ok(s),
            Err(e) if e.error_code == message::SYNTAX_ERROR_1 => {
                self.reset_token_index();
                self.parse_with(true)
            }
            Err(e) => Err(e.add_sql(sql)),
        }
    }

    fn initialize(&mut self, sql: &str) -> R<()> {
        self.sql_command = sql.to_string();
        let mut used = Vec::new();
        let tokenizer = Tokenizer::new(
            self.settings.mode,
            self.settings.identifiers_to_upper,
            self.settings.identifiers_to_lower,
            &self.settings.non_keywords,
        );
        self.tokens = tokenizer.tokenize(sql, false, &mut used)?;
        let l = used.iter().map(|&i| i + 1).max().unwrap_or(0);
        if l > 100_000 {
            return Err(DbException::get_invalid_value("parameter index", &l.to_string()));
        }
        self.parameter_count = l;
        self.recompile_always = false;
        self.param_values.clear();
        self.first_token =
            self.tokens.iter().position(|t| t.start >= self.start_offset).unwrap_or(self.tokens.len()) as isize;
        self.reset_token_index();
        Ok(())
    }

    fn parse_with(&mut self, with_expected_list: bool) -> R<Statement> {
        self.expected_list = if with_expected_list { Some(Vec::new()) } else { None };
        self.in_select = false;
        self.read()?;
        self.parse_prepared()
    }

    // ---------------------------------------------------------------------------------------------------
    // ParserBase

    fn token(&self) -> &Token {
        &self.tokens[self.token_index.max(0) as usize]
    }

    fn reset_token_index(&mut self) {
        self.token_index = self.first_token - 1;
        self.current_token_type = -1;
        self.current_token = None;
    }

    fn set_token_index(&mut self, index: isize) {
        if index != self.token_index {
            if let Some(l) = &mut self.expected_list {
                l.clear();
            }
            self.token_index = index;
            let t = &self.tokens[index as usize];
            self.current_token_type = t.token_type();
            self.current_token = t.as_identifier();
        }
    }

    fn read(&mut self) -> R<()> {
        if let Some(l) = &mut self.expected_list {
            l.clear();
        }
        if ((self.token_index + 1) as usize) < self.tokens.len() {
            self.token_index += 1;
            let t = &self.tokens[self.token_index as usize];
            self.current_token_type = t.token_type();
            self.current_token = t.as_identifier();
            if let Some(s) = &self.current_token {
                if s.encode_utf16().count() > MAX_IDENTIFIER_LENGTH {
                    let head: String = String::from_utf16_lossy(&s.encode_utf16().take(32).collect::<Vec<_>>());
                    return Err(DbException::get(
                        message::NAME_TOO_LONG_2,
                        &[&head, &MAX_IDENTIFIER_LENGTH.to_string()],
                    ));
                }
            }
            if self.current_token_type == LITERAL {
                self.check_literals()?;
            }
            Ok(())
        } else {
            Err(self.get_syntax_error())
        }
    }

    /// `ParserBase.checkLiterals`: SET ALLOW_LITERALS NONE refuses every literal, NUMBERS the string ones.
    fn check_literals(&self) -> R<()> {
        let allowed = self.settings.allow_literals;
        if allowed == 2 {
            return Ok(());
        }
        let text = matches!(
            self.tokens[self.token_index as usize].kind,
            TokenKind::Literal(Literal::CharacterString { .. } | Literal::BinaryString(_))
        );
        if allowed == 0 || text { Err(DbException::get(message::LITERALS_ARE_NOT_ALLOWED, &[])) } else { Ok(()) }
    }

    fn get_syntax_error(&self) -> DbException {
        let start = self.token().start;
        match &self.expected_list {
            Some(l) if !l.is_empty() => syntax_error_expected(&self.sql_command, start, &l.join(", ")),
            _ => syntax_error(&self.sql_command, start),
        }
    }

    fn add_expected(&mut self, s: &str) {
        if let Some(l) = &mut self.expected_list {
            l.push(s.to_string());
        }
    }

    fn add_expected_type(&mut self, t: i32) {
        if let Some(l) = &mut self.expected_list {
            l.push(token_text(t).unwrap_or("").to_string());
        }
    }

    fn add_multiple_expected(&mut self, types: &[i32]) {
        for &t in types {
            self.add_expected_type(t);
        }
    }

    fn t_text(t: T) -> String {
        match t {
            T::Type(x) => token_text(x).unwrap_or("").to_string(),
            T::Name(n) => n.to_string(),
        }
    }

    fn test_name(&self, name: &str, token: &Token) -> bool {
        if token.is_quoted() {
            return false;
        }
        let s = token.as_identifier();
        if self.settings.identifiers_to_upper {
            s.as_deref() == Some(name)
        } else {
            s.is_some_and(|s| s.eq_ignore_ascii_case(name))
        }
    }

    fn test(&self, t: T, token: &Token) -> bool {
        match t {
            T::Type(x) => token.token_type() == x,
            T::Name(n) => self.test_name(n, token),
        }
    }

    /// `read(int)`.
    fn read_type(&mut self, t: i32) -> R<()> {
        if t != self.current_token_type {
            self.add_expected_type(t);
            return Err(self.get_syntax_error());
        }
        self.read()
    }

    /// `read(String)`.
    fn read_name(&mut self, name: &str) -> R<()> {
        if !self.test_name(name, self.token()) {
            self.add_expected(name);
            return Err(self.get_syntax_error());
        }
        self.read()
    }

    /// `readIf(int)`.
    fn read_if(&mut self, t: i32) -> R<bool> {
        if t == self.current_token_type {
            self.read()?;
            return Ok(true);
        }
        self.add_expected_type(t);
        Ok(false)
    }

    /// `readIfCompat(int)`.
    fn read_if_compat(&mut self, t: i32) -> R<bool> {
        if t == self.current_token_type {
            self.read()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// `readIf(String)`.
    fn read_if_name(&mut self, name: &str) -> R<bool> {
        if self.test_name(name, self.token()) {
            self.read()?;
            return Ok(true);
        }
        self.add_expected(name);
        Ok(false)
    }

    /// `isToken(String)`.
    fn is_token_name(&mut self, name: &str) -> bool {
        if self.test_name(name, self.token()) {
            return true;
        }
        self.add_expected(name);
        false
    }

    /// `readIfCompat(String)`.
    fn read_if_name_compat(&mut self, name: &str) -> R<bool> {
        if self.test_name(name, self.token()) {
            self.read()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// `readIf(a, b)` for any combination of token types and names.
    fn read_if2(&mut self, a: T, b: T) -> R<bool> {
        let i = (self.token_index + 1) as usize;
        if i + 1 < self.tokens.len()
            && self.test(a, &self.tokens[self.token_index as usize])
            && self.test(b, &self.tokens[i])
        {
            self.set_token_index((i + 1) as isize);
            return Ok(true);
        }
        self.add_expected(&format!("{} {}", Self::t_text(a), Self::t_text(b)));
        Ok(false)
    }

    /// `readIf(Object...)`.
    fn read_if_seq(&mut self, seq: &[T]) -> R<bool> {
        let mut i = self.token_index as usize;
        if i + seq.len() < self.tokens.len() {
            let mut ok = true;
            for t in seq {
                if !self.test(*t, &self.tokens[i]) {
                    ok = false;
                    break;
                }
                i += 1;
            }
            if ok {
                self.set_token_index(i as isize);
                return Ok(true);
            }
        }
        let text: Vec<String> = seq.iter().map(|t| Self::t_text(*t)).collect();
        self.add_expected(&text.join(" "));
        Ok(false)
    }

    /// `isToken(int)`.
    fn is_token(&mut self, t: i32) -> bool {
        if t == self.current_token_type {
            return true;
        }
        self.add_expected_type(t);
        false
    }

    fn is_identifier(&self) -> bool {
        self.current_token_type == IDENTIFIER || self.settings.non_keywords.contains(&self.current_token_type)
    }

    /// `readIfMore()`: a comma, or the closing parenthesis.
    fn read_if_more(&mut self) -> R<bool> {
        if self.read_if(COMMA)? {
            return Ok(true);
        }
        self.read_type(CLOSE_PAREN)?;
        Ok(false)
    }

    /// `Parser.isDualTable`.
    fn is_dual_table(&self, schema: Option<&str>, table_name: &str) -> bool {
        (schema.is_none_or(|s| self.equals_token(s, "SYS")) && self.equals_token("DUAL", table_name))
            || (self.settings.db_mode.sys_dummy1
                && schema.is_none_or(|s| self.equals_token(s, "SYSIBM"))
                && self.equals_token("SYSDUMMY1", table_name))
    }

    fn equals_token(&self, a: &str, b: &str) -> bool {
        a == b || !self.settings.identifiers_to_upper && a.eq_ignore_ascii_case(b)
    }

    fn literal_value(&self) -> Value {
        match &self.token().kind {
            // CharacterStringToken.value(provider): ValueVarchar.get(s, provider) makes '' NULL in modes that
            // treat empty strings as NULL
            TokenKind::Literal(Literal::CharacterString { string, .. })
                if string.is_empty() && self.settings.db_mode.treat_empty_strings_as_null =>
            {
                Value::Null
            }
            TokenKind::Literal(l) => literal_value(l),
            _ => Value::Null,
        }
    }

    /// `readInt()`.
    fn read_int(&mut self) -> R<i32> {
        let mut minus = false;
        if self.current_token_type == MINUS_SIGN {
            minus = true;
            self.read()?;
        } else if self.current_token_type == PLUS_SIGN {
            self.read()?;
        }
        if self.current_token_type != LITERAL {
            return Err(syntax_error_expected(&self.sql_command, self.token().start, "integer"));
        }
        let mut v = self.literal_value();
        if minus {
            v = negate(&v)?;
        }
        let i = value_to_i64(&v)?;
        if i < i32::MIN as i64 || i > i32::MAX as i64 {
            return Err(DbException::get(message::NUMERIC_VALUE_OUT_OF_RANGE_1, &[&i.to_string()]));
        }
        self.read()?;
        Ok(i as i32)
    }

    /// `readNonNegativeInt()`.
    fn read_non_negative_int(&mut self) -> R<i32> {
        let v = self.read_int()?;
        if v < 0 {
            return Err(DbException::get_invalid_value("non-negative integer", &v.to_string()));
        }
        Ok(v)
    }

    /// `readLong()`.
    fn read_long(&mut self) -> R<i64> {
        let mut minus = false;
        if self.current_token_type == MINUS_SIGN {
            minus = true;
            self.read()?;
        } else if self.current_token_type == PLUS_SIGN {
            self.read()?;
        }
        if self.current_token_type != LITERAL {
            return Err(syntax_error_expected(&self.sql_command, self.token().start, "long"));
        }
        let mut v = self.literal_value();
        if minus {
            v = negate(&v)?;
        }
        let i = value_to_i64(&v)?;
        self.read()?;
        Ok(i)
    }

    /// `readPositiveLong()`.
    fn read_positive_long(&mut self) -> R<i64> {
        let v = self.read_long()?;
        if v <= 0 {
            return Err(DbException::get_invalid_value("positive long", &v.to_string()));
        }
        Ok(v)
    }

    /// `readBooleanSetting()`.
    fn read_boolean_setting(&mut self) -> R<bool> {
        match self.current_token_type {
            ON | TRUE => {
                self.read()?;
                return Ok(true);
            }
            FALSE => {
                self.read()?;
                return Ok(false);
            }
            LITERAL => {
                let v = self.literal_value();
                self.read()?;
                return match v {
                    Value::Boolean(b) => Ok(b),
                    Value::Integer(i) => Ok(i != 0),
                    Value::Bigint(i) => Ok(i != 0),
                    Value::Varchar(s) => match s.trim().to_ascii_uppercase().as_str() {
                        "TRUE" | "T" | "YES" | "Y" | "1" => Ok(true),
                        "FALSE" | "F" | "NO" | "N" | "0" => Ok(false),
                        _ => Err(DbException::get(message::DATA_CONVERSION_ERROR_1, &[&s])),
                    },
                    _ => Err(DbException::unsupported("this boolean setting literal")),
                };
            }
            _ => {}
        }
        if self.read_if_name("OFF")? {
            return Ok(false);
        }
        if self.expected_list.is_some() {
            self.add_multiple_expected(&[ON, TRUE, FALSE]);
        }
        Err(self.get_syntax_error())
    }

    /// `readParameter()`.
    fn read_parameter(&mut self) -> R<Expression> {
        let index = match self.token().kind {
            TokenKind::Parameter(i) => (i - 1) as usize,
            _ => 0,
        };
        self.read()?;
        Ok(Expression::Parameter(index))
    }

    // ---------------------------------------------------------------------------------------------------
    // statements

    fn parse_prepared(&mut self) -> R<Statement> {
        let mut c: Option<Statement> = None;
        match self.current_token_type {
            END_OF_INPUT | SEMICOLON => return Ok(Statement::NoOperation),
            PARAMETER => {
                // ? = CALL ...
                self.read_parameter()?;
                self.read_type(EQUAL)?;
                self.read_name("CALL")?;
                c = Some(self.parse_call()?);
            }
            OPEN_PAREN | SELECT | TABLE | VALUES | WITH => {
                c = Some(Statement::Query(Box::new(self.parse_query()?)));
            }
            SET => {
                self.read()?;
                c = Some(self.parse_set()?);
            }
            IDENTIFIER if !self.token().is_quoted() => {
                let first = self.current_token.as_deref().and_then(|s| s.chars().next()).unwrap_or(' ');
                match first.to_ascii_uppercase() {
                    'A' => {
                        if self.read_if_name("ALTER")? {
                            c = Some(self.parse_alter()?);
                        } else if self.read_if_name("ANALYZE")? {
                            // parseAnalyze
                            let table = if self.read_if(TABLE)? { Some(self.read_table_name()?) } else { None };
                            let sample = if self.read_if_name("SAMPLE_SIZE")? {
                                Some(self.read_non_negative_int()?)
                            } else {
                                None
                            };
                            c = Some(Statement::Analyze { table, sample });
                        }
                    }
                    'B' => {
                        if self.read_if_name("BACKUP")? {
                            // parseBackup
                            self.read_type(TO)?;
                            c = Some(Statement::Backup { file: self.read_expression()? });
                        } else if self.read_if_name("BEGIN")? {
                            if !self.read_if_name("WORK")? {
                                self.read_if_name("TRANSACTION")?;
                            }
                            c = Some(Statement::Transaction(TransactionKind::Begin));
                        }
                    }
                    'C' => {
                        if self.read_if_name("COMMIT")? {
                            c = Some(self.parse_commit()?);
                        } else if self.read_if_name("CREATE")? {
                            c = Some(self.parse_create()?);
                        } else if self.read_if_name("CALL")? {
                            c = Some(self.parse_call()?);
                        } else if self.read_if_name("CHECKPOINT")? {
                            if !self.read_if_name("SYNC")? {
                                self.read_if_name("WORK")?;
                            }
                            c = Some(Statement::Transaction(TransactionKind::Checkpoint));
                        } else if self.read_if_name("COMMENT")? {
                            c = Some(self.parse_comment()?);
                        }
                    }
                    'D' => {
                        if self.read_if_name("DELETE")? {
                            c = Some(self.parse_delete()?);
                        } else if self.read_if_name("DROP")? {
                            c = Some(self.parse_drop()?);
                        } else if self.read_if_name_compat("DECLARE")? {
                            c = Some(self.parse_create()?);
                        } else if self.settings.db_mode.mode_enum != crate::engine::mode::ModeEnum::MsSqlServer
                            && self.read_if_name_compat("DEALLOCATE")?
                        {
                            // parseDeallocate
                            self.read_if_name("PLAN")?;
                            c = Some(Statement::Deallocate { name: self.read_identifier()? });
                        }
                    }
                    'E' => {
                        if self.read_if_name("EXPLAIN")? {
                            c = Some(self.parse_explain()?);
                        } else if self.read_if_name("EXECUTE")? {
                            if self.read_if_name("IMMEDIATE")? {
                                c = Some(Statement::ExecuteImmediate(self.read_expression()?));
                            } else if self.settings.db_mode.mode_enum == crate::engine::mode::ModeEnum::MsSqlServer {
                                c = Some(self.parse_execute_sql_server()?);
                            } else {
                                // parseExecutePostgre
                                let name = self.read_identifier()?;
                                if !self.settings.procedures.iter().any(|(n, _)| *n == name) {
                                    return Err(DbException::get(message::FUNCTION_ALIAS_NOT_FOUND_1, &[&name]));
                                }
                                let mut args = Vec::new();
                                if self.read_if(OPEN_PAREN)? {
                                    loop {
                                        args.push(self.read_expression()?);
                                        if !self.read_if_more()? {
                                            break;
                                        }
                                    }
                                }
                                c = Some(Statement::Execute { name, args });
                            }
                        } else if self.settings.db_mode.mode_enum == crate::engine::mode::ModeEnum::MsSqlServer
                            && self.read_if_name_compat("EXEC")?
                        {
                            c = Some(self.parse_execute_sql_server()?);
                        }
                    }
                    'G' => {
                        if self.read_if_name("GRANT")? {
                            c = Some(self.parse_grant_revoke(true)?);
                        }
                    }
                    'H' => {
                        if self.read_if_name("HELP")? {
                            c = Some(self.parse_help()?);
                        }
                    }
                    'I' => {
                        if self.read_if_name("INSERT")? {
                            c = Some(self.parse_insert()?);
                        }
                    }
                    'M' => {
                        if self.read_if_name("MERGE")? {
                            c = Some(self.parse_merge()?);
                        }
                    }
                    'P' => {
                        if self.read_if_name("PREPARE")? {
                            if self.read_if_name("COMMIT")? {
                                c = Some(Statement::Transaction(TransactionKind::PrepareCommit(
                                    self.read_identifier()?,
                                )));
                            } else if self.settings.db_mode.mode_enum == crate::engine::mode::ModeEnum::MsSqlServer {
                                // parsePrepareProcedure
                                return Err(self.get_syntax_error());
                            } else {
                                let name = self.read_identifier()?;
                                if self.read_if(OPEN_PAREN)? {
                                    let mut i = 0;
                                    loop {
                                        self.parse_column_for_table(&format!("C{i}"))?;
                                        i += 1;
                                        if !self.read_if_more()? {
                                            break;
                                        }
                                    }
                                }
                                self.read_type(AS)?;
                                let start = self.token().start;
                                self.parse_prepared()?;
                                let end = self.token().start;
                                let u: Vec<u16> = self.sql_command.encode_utf16().collect();
                                let sql = String::from_utf16_lossy(&u[start.min(u.len())..end.min(u.len())]);
                                c = Some(Statement::Prepare { name, sql: sql.trim().to_string() });
                            }
                        }
                    }
                    'R' => {
                        if self.read_if_name("ROLLBACK")? {
                            c = Some(self.parse_rollback()?);
                        } else if self.read_if_name("REVOKE")? {
                            c = Some(self.parse_grant_revoke(false)?);
                        } else if self.read_if_name("RUNSCRIPT")? {
                            c = Some(self.parse_run_script()?);
                        } else if self.read_if_name("RELEASE")? {
                            self.read_if_name("SAVEPOINT")?;
                            self.read_identifier()?;
                            c = Some(Statement::NoOperation);
                        } else if self.settings.db_mode.replace_into && self.read_if_name_compat("REPLACE")? {
                            c = Some(self.parse_replace()?);
                        } else if self.read_if_name("REFRESH")? {
                            // parseRefresh: RefreshMaterializedView
                            self.read_name("MATERIALIZED")?;
                            self.read_name("VIEW")?;
                            let name = self.read_identifier_with_schema()?;
                            let schema = self.schema_name.clone();
                            c = Some(Statement::RefreshMaterializedView { schema, name });
                        }
                    }
                    'S' => {
                        if self.read_if_name("SAVEPOINT")? {
                            c = Some(Statement::Transaction(TransactionKind::Savepoint(self.read_identifier()?)));
                        } else if self.read_if_name("SCRIPT")? {
                            c = Some(self.parse_script()?);
                        } else if self.read_if_name("SHUTDOWN")? {
                            // parseShutdown
                            let mode = if self.read_if_name("IMMEDIATELY")? {
                                ShutdownMode::Immediately
                            } else if self.read_if_name("COMPACT")? {
                                ShutdownMode::Compact
                            } else if self.read_if_name("DEFRAG")? {
                                ShutdownMode::Defrag
                            } else {
                                self.read_if_name("SCRIPT")?;
                                ShutdownMode::Normal
                            };
                            c = Some(Statement::Transaction(TransactionKind::Shutdown(mode)));
                        } else if self.read_if_name_compat("SHOW")? {
                            c = Some(self.parse_show()?);
                        }
                    }
                    'T' => {
                        if self.read_if_name("TRUNCATE")? {
                            // parseTruncate
                            self.read_type(TABLE)?;
                            let table = self.read_table_name()?;
                            let restart = if self.read_if2(T::Name("CONTINUE"), T::Name("IDENTITY"))? {
                                Some(false)
                            } else if self.read_if2(T::Name("RESTART"), T::Name("IDENTITY"))? {
                                Some(true)
                            } else {
                                None
                            };
                            c = Some(Statement::TruncateTable { table, restart });
                        }
                    }
                    'U' => {
                        if self.read_if_name("UPDATE")? {
                            c = Some(self.parse_update()?);
                        } else if self.read_if_name_compat("USE")? {
                            // parseUse: SET SCHEMA with the identifier
                            self.read_if_equal_or_to()?;
                            let schema = self.read_identifier()?;
                            c = Some(Statement::Set {
                                setting: "SCHEMA".into(),
                                value: SetValue::Expression(Expression::Value(Value::Varchar(schema))),
                            });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        let Some(c) = c else { return Err(self.get_syntax_error()) };
        if self.read_if(OPEN_BRACE)? {
            self.param_values.clear();
            loop {
                let index = self.read_long()? - 1;
                if index < 0 || index as usize >= self.parameter_count {
                    return Err(self.get_syntax_error());
                }
                self.read_type(COLON)?;
                let e = self.read_expression()?;
                self.param_values.push((index as usize, e));
                if !self.read_if(COMMA)? {
                    break;
                }
            }
            self.read_type(CLOSE_BRACE)?;
            // Parameter.checkSet
            for i in 0..self.parameter_count {
                if !self.param_values.iter().any(|(k, _)| *k == i) {
                    return Err(DbException::get(message::PARAMETER_NOT_SET_1, &[&format!("#{}", i + 1)]));
                }
            }
        }
        Ok(c)
    }

    fn parse_commit(&mut self) -> R<Statement> {
        if self.read_if_name("TRANSACTION")? {
            return Ok(Statement::Transaction(TransactionKind::CommitTransaction(self.read_identifier()?)));
        }
        self.read_if_name("WORK")?;
        Ok(Statement::Transaction(TransactionKind::Commit))
    }

    fn parse_rollback(&mut self) -> R<Statement> {
        if self.read_if_name("TRANSACTION")? {
            return Ok(Statement::Transaction(TransactionKind::RollbackTransaction(self.read_identifier()?)));
        }
        self.read_if_name("WORK")?;
        if self.read_if2(T::Type(TO), T::Name("SAVEPOINT"))? {
            return Ok(Statement::Transaction(TransactionKind::RollbackToSavepoint(self.read_identifier()?)));
        }
        Ok(Statement::Transaction(TransactionKind::Rollback))
    }

    fn parse_call(&mut self) -> R<Statement> {
        if self.read_if2(T::Type(TABLE), T::Type(OPEN_PAREN))? {
            // Call.setTableFunction: the rows of the function, as SELECT * FROM TABLE(...) answers them
            let primary = self.read_table_function(1)?;
            return Ok(call_table_function(primary));
        }
        let index = self.token_index;
        let can_be_function = self.is_identifier();
        let e = match self.read_expression() {
            Ok(e) => e,
            Err(e) if can_be_function && (e.error_code == message::FUNCTION_NOT_FOUND_1 || e.is_port_gap()) => {
                // readTableFunction(name, schema) of the compatibility syntax CALL UNNEST(...) / TABLE_DISTINCT(...)
                self.set_token_index(index);
                let name = self.read_identifier()?;
                if self.token().token_type() == OPEN_PAREN {
                    let upper = name.to_uppercase();
                    if upper == "CSVREAD" {
                        self.read_type(OPEN_PAREN)?;
                        return Ok(call_table_function(self.read_csv_read_function()?));
                    } else if upper == "UNNEST" {
                        self.read_type(OPEN_PAREN)?;
                        return Ok(call_table_function(self.read_unnest_function()?));
                    } else if upper == "TABLE_DISTINCT" {
                        self.read_type(OPEN_PAREN)?;
                        return Ok(call_table_function(self.read_table_function(2)?));
                    }
                }
                return Err(e);
            }
            Err(e) => return Err(e),
        };
        // a function returning a ResultSet: its rows (Call.setTableFunction)
        if let Expression::Function { kind: FunctionKind::Builtin(Builtin::Java(j)), args } = &e {
            if crate::schema::function_alias::method(j.method).table.is_some() {
                return Ok(call_table_function(TablePrimary::JavaTable { java: *j, args: args.clone() }));
            }
        }
        Ok(Statement::Call(e))
    }

    fn read_if_equal_or_to(&mut self) -> R<()> {
        if !self.read_if(EQUAL)? {
            self.read_if(TO)?;
        }
        Ok(())
    }

    fn parse_set(&mut self) -> R<Statement> {
        if self.read_if(AT)? {
            let name = self.read_identifier()?;
            self.read_if_equal_or_to()?;
            let value = self.read_expression()?;
            return Ok(Statement::Set { setting: "@".into(), value: SetValue::Variable(name, value) });
        } else if self.read_if_name("AUTOCOMMIT")? {
            self.read_if_equal_or_to()?;
            return Ok(Statement::Transaction(TransactionKind::SetAutocommit(self.read_boolean_setting()?)));
        }
        // the order of the expected-token list in a syntax error: EXCLUSIVE, then IGNORECASE
        if self.read_if_name("EXCLUSIVE")? {
            self.read_if_equal_or_to()?;
            let e = self.read_expression()?;
            return Ok(Statement::Set { setting: "EXCLUSIVE".into(), value: SetValue::Expression(e) });
        }
        if self.read_if_name("IGNORECASE")? {
            self.read_if_equal_or_to()?;
            let v = self.read_boolean_setting()?;
            return Ok(Statement::Set { setting: "IGNORECASE".into(), value: SetValue::Int(v as i32) });
        }
        if self.read_if_name("PASSWORD")? {
            // AlterUser ALTER_USER_SET_PASSWORD of the session's user
            self.read_if_equal_or_to()?;
            let p = self.read_expression()?;
            return Ok(Statement::AlterUser {
                name: None,
                action: AlterUserAction::SetPassword(UserCredentials::Password(p)),
            });
        } else if self.read_if_name("SALT")? {
            self.read_if_equal_or_to()?;
            let salt = self.read_expression()?;
            self.read_name("HASH")?;
            let hash = self.read_expression()?;
            return Ok(Statement::AlterUser {
                name: None,
                action: AlterUserAction::SetPassword(UserCredentials::SaltHash(salt, hash)),
            });
        }
        if self.read_if_name("MODE")? {
            self.read_if_equal_or_to()?;
            let mode = self.read_identifier()?;
            return Ok(Statement::Set { setting: "MODE".into(), value: SetValue::String(mode) });
        }
        if self.read_if_name("DATABASE")? {
            // SET DATABASE COLLATION; SET DATABASE_EVENT_LISTENER is its own word
            self.read_if_equal_or_to()?;
            self.read_name("COLLATION")?;
            return self.parse_set_collation();
        } else if self.read_if_name("COLLATION")? {
            self.read_if_equal_or_to()?;
            return self.parse_set_collation();
        }
        for name in ["CLUSTER", "DATABASE_EVENT_LISTENER", "ALLOW_LITERALS", "DEFAULT_TABLE_TYPE"] {
            if self.read_if_name(name)? {
                if name == "DEFAULT_TABLE_TYPE" {
                    self.read_if_equal_or_to()?;
                    let v = if self.read_if_name("MEMORY")? {
                        1
                    } else if self.read_if_name("CACHED")? {
                        0
                    } else {
                        self.read_non_negative_int()?
                    };
                    return Ok(Statement::Set { setting: "DEFAULT_TABLE_TYPE".into(), value: SetValue::Int(v) });
                }
                if name == "ALLOW_LITERALS" {
                    return self.parse_set_allow_literals();
                }
                return Err(DbException::unsupported(&format!("SET {name}")));
            }
        }
        if self.read_if_name("SCHEMA")? {
            self.read_if_equal_or_to()?;
            let e = self.read_expression_or_identifier()?;
            return Ok(Statement::Set { setting: "SCHEMA".into(), value: SetValue::Expression(e) });
        } else if self.read_if_name("CATALOG")? {
            self.read_if_equal_or_to()?;
            let e = self.read_expression_or_identifier()?;
            return Ok(Statement::Set { setting: "CATALOG".into(), value: SetValue::Expression(e) });
        } else if self.read_if_name("SCHEMA_SEARCH_PATH")? {
            self.read_if_equal_or_to()?;
            let mut list = Vec::new();
            loop {
                list.push(self.read_identifier()?);
                if !self.read_if(COMMA)? {
                    break;
                }
            }
            return Ok(Statement::Set { setting: "SCHEMA_SEARCH_PATH".into(), value: SetValue::Strings(list) });
        }
        for name in ["JAVA_OBJECT_SERIALIZER"] {
            if self.read_if_name(name)? {
                if name == "MODE" {
                    self.read_if_equal_or_to()?;
                    let mode = self.read_identifier()?;
                    return Ok(Statement::Set { setting: "MODE".into(), value: SetValue::String(mode) });
                }
                return Err(DbException::unsupported(&format!("SET {name}")));
            }
        }
        // after JAVA_OBJECT_SERIALIZER, as Parser.parseSet reads them (the order of a syntax error's expected list)
        if self.read_if_name("IGNORE_CATALOGS")? {
            self.read_if_equal_or_to()?;
            let v = self.read_boolean_setting()?;
            return Ok(Statement::Set { setting: "IGNORE_CATALOGS".into(), value: SetValue::Int(v as i32) });
        }
        if self.read_if_name("SESSION")? {
            self.read_name("CHARACTERISTICS")?;
            self.read_type(AS)?;
            self.read_name("TRANSACTION")?;
            return self.parse_set_transaction_mode();
        } else if self.read_if_name("TRANSACTION")? {
            return self.parse_set_transaction_mode();
        } else if self.read_if_name("TIME")? {
            self.read_name("ZONE")?;
            let value = if self.read_if_name("LOCAL")? {
                SetValue::Default
            } else {
                SetValue::Expression(self.read_expression()?)
            };
            return Ok(Statement::Set { setting: "TIME ZONE".into(), value });
        } else if self.read_if_name("NON_KEYWORDS")? {
            self.read_if_equal_or_to()?;
            let mut list = Vec::new();
            if self.current_token_type != END_OF_INPUT && self.current_token_type != SEMICOLON {
                loop {
                    list.push(crate::util::string_utils::to_upper_english(&self.read_identifier_or_keyword()?));
                    if !self.read_if(COMMA)? {
                        break;
                    }
                }
            }
            return Ok(Statement::Set { setting: "NON_KEYWORDS".into(), value: SetValue::Strings(list) });
        } else if self.read_if_name("DEFAULT_NULL_ORDERING")? {
            self.read_if_equal_or_to()?;
            let s = self.read_identifier()?;
            return Ok(Statement::Set { setting: "DEFAULT_NULL_ORDERING".into(), value: SetValue::String(s) });
        } else if self.read_if_name_compat("LOG")? {
            return Err(DbException::get(message::FEATURE_NOT_SUPPORTED_1, &["LOG"]));
        }
        let upper = self.current_token.as_deref().map(crate::util::string_utils::to_upper_english).unwrap_or_default();
        if IGNORED_BY_PARSER.contains(&upper.as_str()) {
            self.read()?;
            self.read_if_equal_or_to()?;
            self.read()?;
            return Ok(Statement::NoOperation);
        }
        if !upper.is_empty() && SET_TYPES.contains(&upper.as_str()) {
            self.read()?;
            self.read_if_equal_or_to()?;
            let e = self.read_expression()?;
            return Ok(Statement::Set { setting: upper, value: SetValue::Expression(e) });
        }
        if let Some(c) = self.read_set_compatibility()? {
            return Ok(c);
        }
        Err(self.get_syntax_error())
    }

    /// `Parser.readSetCompatibility`: the `SET` commands of the other databases' modes that the mode accepts.
    fn read_set_compatibility(&mut self) -> R<Option<Statement>> {
        use crate::engine::mode::ModeEnum::*;
        let mode = self.settings.db_mode.mode_enum;
        Ok(match mode {
            Derby if self.read_if_name_compat("CREATE")? => {
                // (CREATE=TRUE in the database URL)
                self.read_if_equal_or_to()?;
                self.read()?;
                Some(Statement::NoOperation)
            }
            MariaDb | MySql if self.read_if_name_compat("FOREIGN_KEY_CHECKS")? => {
                self.read_if_equal_or_to()?;
                let e = self.read_expression()?;
                Some(Statement::Set { setting: "REFERENTIAL_INTEGRITY".into(), value: SetValue::Expression(e) })
            }
            MariaDb | MySql if self.read_if_name_compat("NAMES")? => {
                // Quercus PHP MySQL driver compatibility
                self.read_if_equal_or_to()?;
                self.read()?;
                Some(Statement::NoOperation)
            }
            PostgreSql if self.read_if_name_compat("STATEMENT_TIMEOUT")? => {
                self.read_if_equal_or_to()?;
                let v = self.read_non_negative_int()?;
                Some(Statement::Set { setting: "QUERY_TIMEOUT".into(), value: SetValue::Int(v) })
            }
            PostgreSql
                if self.read_if_name_compat("CLIENT_ENCODING")?
                    || self.read_if_name_compat("CLIENT_MIN_MESSAGES")?
                    || self.read_if_name_compat("JOIN_COLLAPSE_LIMIT")? =>
            {
                self.read_if_equal_or_to()?;
                self.read()?;
                Some(Statement::NoOperation)
            }
            PostgreSql if self.read_if_name_compat("DATESTYLE")? => {
                self.read_if_equal_or_to()?;
                if !self.read_if_name("ISO")? {
                    let s = self.read_string()?;
                    if !self.equals_token(&s, "ISO") {
                        return Err(self.get_syntax_error());
                    }
                }
                Some(Statement::NoOperation)
            }
            _ => None,
        })
    }

    /// `Parser.parseSet` ALLOW_LITERALS: `ALL`, `NONE`, `NUMBERS` or a non-negative number.
    fn parse_set_allow_literals(&mut self) -> R<Statement> {
        self.read_if_equal_or_to()?;
        let v = if self.read_if(ALL)? {
            2
        } else if self.read_if_name("NONE")? {
            0
        } else if self.read_if_name("NUMBERS")? {
            1
        } else {
            self.read_non_negative_int()?
        };
        Ok(Statement::Set { setting: "ALLOW_LITERALS".into(), value: SetValue::Int(v) })
    }

    /// `Parser.parseSetCollation`.
    fn parse_set_collation(&mut self) -> R<Statement> {
        use crate::value::compare_mode as cm;
        let name = self.read_identifier()?;
        if name.eq_ignore_ascii_case("OFF") {
            return Ok(Statement::Set { setting: "COLLATION".into(), value: SetValue::Collation(name, 0) });
        }
        let default_strength = cm::check_collation(&name)?;
        let strength = if self.read_if_name("STRENGTH")? {
            // a bare STRENGTH leaves the command's int at 0 (Collator.PRIMARY)
            if self.read_if(PRIMARY)? {
                cm::PRIMARY
            } else if self.read_if_name("SECONDARY")? {
                cm::SECONDARY
            } else if self.read_if_name("TERTIARY")? {
                cm::TERTIARY
            } else if self.read_if_name("IDENTICAL")? {
                cm::IDENTICAL
            } else {
                cm::PRIMARY
            }
        } else {
            default_strength
        };
        Ok(Statement::Set { setting: "COLLATION".into(), value: SetValue::Collation(name, strength) })
    }

    fn parse_set_transaction_mode(&mut self) -> R<Statement> {
        self.read_name("ISOLATION")?;
        self.read_name("LEVEL")?;
        let level = if self.read_if_name("READ")? {
            if self.read_if_name("UNCOMMITTED")? {
                IsolationLevel::ReadUncommitted
            } else {
                self.read_name("COMMITTED")?;
                IsolationLevel::ReadCommitted
            }
        } else if self.read_if_name("REPEATABLE")? {
            self.read_name("READ")?;
            IsolationLevel::RepeatableRead
        } else if self.read_if_name("SNAPSHOT")? {
            IsolationLevel::Snapshot
        } else {
            self.read_name("SERIALIZABLE")?;
            IsolationLevel::Serializable
        };
        Ok(Statement::SetIsolation(level))
    }

    fn read_expression_or_identifier(&mut self) -> R<Expression> {
        if self.is_identifier() {
            return Ok(Expression::Value(Value::Varchar(self.read_identifier()?)));
        }
        self.read_expression()
    }

    // ---------------------------------------------------------------------------------------------------
    // identifiers

    /// `readIdentifier()`.
    fn read_identifier(&mut self) -> R<String> {
        if !self.is_identifier() {
            return Err(syntax_error_expected(&self.sql_command, self.token().start, "identifier"));
        }
        let s = self.current_token.clone().unwrap_or_default();
        self.read()?;
        Ok(s)
    }

    /// `readIdentifierOrKeyword()`.
    fn read_identifier_or_keyword(&mut self) -> R<String> {
        if self.current_token_type < IDENTIFIER || self.current_token_type > LAST_KEYWORD {
            self.add_expected("identifier or keyword");
            return Err(self.get_syntax_error());
        }
        let s = self.current_token.clone().unwrap_or_default();
        self.read()?;
        Ok(s)
    }

    /// `readIdentifierWithSchema(defaultSchemaName)`: sets [`Self::schema_name`]; `None` stands for the
    /// session's current schema.
    fn read_identifier_with_schema_default(&mut self, default_schema: Option<String>) -> R<String> {
        let mut s = self.read_identifier()?;
        self.schema_name = default_schema;
        if self.read_if(DOT)? {
            s = self.read_identifier_with_schema2(s)?;
        }
        Ok(s)
    }

    fn read_identifier_with_schema(&mut self) -> R<String> {
        self.read_identifier_with_schema_default(None)
    }

    /// `readIdentifierWithSchema2(s)`.
    fn read_identifier_with_schema2(&mut self, s: String) -> R<String> {
        self.schema_name = Some(s);
        let catalog = |p: &Self| {
            let schema = p.schema_name.clone().unwrap_or_default();
            p.equals_token(&schema, &p.settings.database_short_name) || p.settings.ignore_catalogs
        };
        if self.settings.db_mode.allow_empty_schema_values_as_default_schema && self.read_if(DOT)? {
            // `catalog..name`
            if catalog(self) {
                self.schema_name = Some(self.settings.current_schema.clone());
                return self.read_identifier();
            }
            // another catalog: the first part stays the schema, `name` follows the empty part
            return self.read_identifier();
        }
        let mut s = self.read_identifier()?;
        if self.current_token_type == DOT {
            if catalog(self) {
                self.read()?;
                self.schema_name = Some(s);
                s = self.read_identifier()?;
            } else {
                // `other_catalog.schema.name`: H2 looks the first part up as the schema (`getSchema()`) before it
                // reads on
                let schema = self.schema_name.clone().unwrap_or_default();
                if !self.settings.schemas.contains(&schema)
                    && !self.equals_token(&schema, &crate::command::information_schema::schema_name())
                {
                    return Err(DbException::get(message::SCHEMA_NOT_FOUND_1, &[&schema]));
                }
            }
        }
        Ok(s)
    }

    fn check_database_name(&self, name: &str) -> R<()> {
        if !self.settings.ignore_catalogs && !self.equals_token(&self.settings.database_short_name, name) {
            return Err(DbException::get(message::DATABASE_NOT_FOUND_1, &[name]));
        }
        Ok(())
    }

    fn read_if_exists(&mut self, if_exists: bool) -> R<bool> {
        if self.read_if2(T::Type(IF), T::Type(EXISTS))? {
            return Ok(true);
        }
        Ok(if_exists)
    }

    fn read_if_not_exists(&mut self) -> R<bool> {
        self.read_if_seq(&[T::Type(IF), T::Type(NOT), T::Type(EXISTS)])
    }

    /// `readString()`: an expression that must be a constant character string.
    fn read_string(&mut self) -> R<String> {
        let start = self.token().start;
        let e = self.read_expression()?;
        match e {
            Expression::Value(Value::Varchar(s)) => Ok(s),
            Expression::Value(v) if v.get_string().is_some() => Ok(v.get_string().unwrap_or_default()),
            _ => Err(syntax_error_expected(&self.sql_command, start, "character string")),
        }
    }

    fn read_comment_if(&mut self) -> R<Option<String>> {
        if self.read_if_name("COMMENT")? {
            self.read_if(IS)?;
            // readString(): a NULL constant is a null string
            if self.current_token_type == NULL {
                self.read()?;
                return Ok(None);
            }
            return Ok(Some(self.read_string()?));
        }
        Ok(None)
    }

    /// `readUserCredentials` of `parseCreateUser` / `parseAlterUser`: PASSWORD or SALT ... HASH.
    fn read_user_credentials(&mut self, identified_by: bool) -> R<UserCredentials> {
        if self.read_if_name("PASSWORD")? {
            Ok(UserCredentials::Password(self.read_expression()?))
        } else if self.read_if_name("SALT")? {
            let salt = self.read_expression()?;
            self.read_name("HASH")?;
            Ok(UserCredentials::SaltHash(salt, self.read_expression()?))
        } else if identified_by && self.read_if_name("IDENTIFIED")? {
            self.read_name("BY")?;
            // uppercase if not quoted
            Ok(UserCredentials::Password(Expression::Value(Value::Varchar(self.read_identifier()?))))
        } else {
            Err(self.get_syntax_error())
        }
    }

    /// `parseCreateUser()`.
    fn parse_create_user(&mut self) -> R<Statement> {
        let if_not_exists = self.read_if_not_exists()?;
        let name = self.read_identifier()?;
        let comment = self.read_comment_if()?;
        let credentials = self.read_user_credentials(true)?;
        let admin = self.read_if_name("ADMIN")?;
        Ok(Statement::CreateUser { name, if_not_exists, comment, credentials, admin })
    }

    /// `parseAlterUser()`.
    fn parse_alter_user(&mut self) -> R<Statement> {
        let name = self.read_identifier()?;
        let action = if self.read_if(SET)? {
            AlterUserAction::SetPassword(self.read_user_credentials(false)?)
        } else if self.read_if2(T::Name("RENAME"), T::Type(TO))? {
            AlterUserAction::Rename(self.read_identifier()?)
        } else if self.read_if_name("ADMIN")? {
            if self.read_if(TRUE)? {
                AlterUserAction::Admin(true)
            } else if self.read_if(FALSE)? {
                AlterUserAction::Admin(false)
            } else {
                return Err(self.get_syntax_error());
            }
        } else {
            return Err(self.get_syntax_error());
        };
        Ok(Statement::AlterUser { name: Some(name), action })
    }

    /// `addRoleOrRight(command)`: whether a right (not a role) was read.
    fn add_role_or_right(&mut self, g: &mut GrantRevoke) -> R<bool> {
        use crate::schema::right;
        if self.read_if(SELECT)? {
            g.mask |= right::SELECT;
        } else if self.read_if_name("DELETE")? {
            g.mask |= right::DELETE;
        } else if self.read_if_name("INSERT")? {
            g.mask |= right::INSERT;
        } else if self.read_if_name("UPDATE")? {
            g.mask |= right::UPDATE;
        } else if self.read_if_name_compat("CONNECT")? || self.read_if_name_compat("RESOURCE")? {
            // ignored rights
        } else {
            g.roles.push(self.read_identifier()?);
            return Ok(false);
        }
        Ok(true)
    }

    /// `parseGrantRevoke(operationType)`.
    fn parse_grant_revoke(&mut self, grant: bool) -> R<Statement> {
        let mut g = GrantRevoke {
            grant,
            roles: Vec::new(),
            mask: 0,
            alter_any_schema: false,
            schema: None,
            tables: Vec::new(),
            grantee: String::new(),
        };
        let table_clause_expected;
        if self.read_if(ALL)? {
            self.read_if_name("PRIVILEGES")?;
            g.mask |= crate::schema::right::ALL;
            table_clause_expected = true;
        } else if self.read_if_name("ALTER")? {
            self.read_type(ANY)?;
            self.read_name("SCHEMA")?;
            g.mask |= crate::schema::right::ALTER_ANY_SCHEMA;
            g.alter_any_schema = true;
            table_clause_expected = false;
        } else {
            table_clause_expected = self.add_role_or_right(&mut g)?;
            while self.read_if(COMMA)? {
                if self.add_role_or_right(&mut g)? != table_clause_expected {
                    return Err(DbException::get(message::ROLES_AND_RIGHT_CANNOT_BE_MIXED, &[]));
                }
            }
        }
        if table_clause_expected && self.read_if(ON)? {
            if self.read_if_name("SCHEMA")? {
                g.schema = Some(self.read_identifier()?);
            } else {
                self.read_if(TABLE)?;
                loop {
                    let name = self.read_identifier_with_schema()?;
                    g.tables.push(TableName { schema: self.schema_name.clone(), name });
                    if !self.read_if(COMMA)? {
                        break;
                    }
                }
            }
        }
        if grant {
            self.read_type(TO)?;
        } else {
            self.read_type(FROM)?;
        }
        g.grantee = self.read_identifier()?;
        Ok(Statement::GrantRevoke(g))
    }

    // ---------------------------------------------------------------------------------------------------
    // DML

    /// `readSimpleTableFilter()`.
    fn read_simple_table(&mut self) -> R<(TableName, Option<String>)> {
        let name = self.read_identifier_with_schema()?;
        let table = TableName { schema: self.schema_name.clone(), name };
        let alias = self.read_from_alias(None)?;
        self.discard_with_table_hints_if_mode()?;
        Ok((table, alias))
    }

    /// `buildTableFilter`: `if (mode.discardWithTableHints) discardWithTableHints()`.
    fn discard_with_table_hints_if_mode(&mut self) -> R<()> {
        if self.settings.db_mode.discard_with_table_hints && self.read_if_seq(&[T::Type(WITH), T::Type(OPEN_PAREN)])? {
            loop {
                // discardTableHint
                if self.read_if_name_compat("INDEX")? {
                    if self.read_if(OPEN_PAREN)? {
                        loop {
                            self.read_expression()?;
                            if !self.read_if_more()? {
                                break;
                            }
                        }
                    } else {
                        self.read_type(EQUAL)?;
                        self.read_expression()?;
                    }
                } else {
                    self.read_expression()?;
                }
                if !self.read_if_more()? {
                    break;
                }
            }
        }
        Ok(())
    }

    /// `parseIsolationClause()`: DB2's `WITH RR | RS | CS | UR` (ignored).
    fn parse_isolation_clause(&mut self) -> R<()> {
        if self.read_if_compat(WITH)? {
            if self.read_if_name("RR")? || self.read_if_name("RS")? {
                if self.read_if_seq(&[T::Name("USE"), T::Type(AND), T::Name("KEEP")])? {
                    if !self.read_if_name("SHARE")? && !self.read_if_name("UPDATE")? {
                        self.read_if_name("EXCLUSIVE")?;
                    }
                    self.read_name("LOCKS")?;
                }
            } else if !self.read_if_name("CS")? {
                self.read_if_name("UR")?;
            }
        }
        Ok(())
    }

    /// `readTableOrView()` as a name.
    fn read_table_name(&mut self) -> R<TableName> {
        let name = self.read_identifier_with_schema()?;
        Ok(TableName { schema: self.schema_name.clone(), name })
    }

    /// `parseRunScript()`.
    fn parse_run_script(&mut self) -> R<Statement> {
        self.read_type(FROM)?;
        let file = self.read_expression()?;
        let mut o = RunScriptOptions {
            file,
            cipher: None,
            password: None,
            quirks_mode: false,
            variable_binary: false,
            compression: None,
            from_1x: false,
        };
        if self.read_if_name("COMPRESSION")? {
            o.compression = Some(self.read_identifier()?);
        }
        if self.read_if_name("CIPHER")? {
            o.cipher = Some(self.read_identifier()?);
            if self.read_if_name("PASSWORD")? {
                o.password = Some(self.read_expression()?);
            }
        }
        if self.read_if_name("CHARSET")? {
            let cs = self.read_string()?;
            if !matches!(cs.to_ascii_uppercase().as_str(), "UTF-8" | "UTF8") {
                return Err(DbException::unsupported("RUNSCRIPT ... CHARSET other than UTF-8"));
            }
        }
        if self.read_if_name("FROM_1X")? {
            o.from_1x = true;
            o.quirks_mode = true;
            o.variable_binary = true;
        } else {
            o.quirks_mode = self.read_if_name("QUIRKS_MODE")?;
            o.variable_binary = self.read_if_name("VARIABLE_BINARY")?;
        }
        Ok(Statement::RunScript(o))
    }

    /// `parseScript()`.
    /// `Parser.parseShow`: the SELECT over INFORMATION_SCHEMA that H2 builds as text and prepares.
    /// `Parser.parseHelp`: the rows of `Help.query` as a query of their own.
    fn parse_help(&mut self) -> R<Statement> {
        use crate::util::string_utils::quote_string_sql;
        let mut conditions: Vec<String> = Vec::new();
        while self.current_token_type != END_OF_INPUT {
            let c = self.read_identifier_or_keyword()?.to_uppercase();
            if !conditions.contains(&c) {
                conditions.push(c);
            }
        }
        let rows = super::help::rows(&conditions);
        let mut buff = String::new();
        if rows.is_empty() {
            buff.push_str(
                "SELECT CAST(NULL AS VARCHAR) SECTION, CAST(NULL AS VARCHAR) TOPIC, CAST(NULL AS VARCHAR) SYNTAX, \
                 CAST(NULL AS VARCHAR) TEXT WHERE FALSE",
            );
        } else {
            buff.push_str("SELECT * FROM (VALUES ");
            for (n, r) in rows.iter().enumerate() {
                if n > 0 {
                    buff.push_str(", ");
                }
                buff.push('(');
                for (k, v) in r.iter().enumerate() {
                    if k > 0 {
                        buff.push_str(", ");
                    }
                    quote_string_sql(&mut buff, v);
                }
                buff.push(')');
            }
            buff.push_str(") T(SECTION, TOPIC, SYNTAX, TEXT)");
        }
        let mut inner = Parser::new(self.settings.clone());
        let parsed = inner.parse_command(&buff)?;
        self.settings.system_identifier = inner.system_identifier();
        Ok(parsed.statement)
    }

    fn parse_show(&mut self) -> R<Statement> {
        use crate::util::string_utils::quote_string_sql;
        let mut buff = String::from("SELECT ");
        if self.read_if_name("CLIENT_ENCODING")? {
            buff.push_str("'UNICODE' CLIENT_ENCODING");
        } else if self.read_if_name("DEFAULT_TRANSACTION_ISOLATION")? {
            buff.push_str("'read committed' DEFAULT_TRANSACTION_ISOLATION");
        } else if self.read_if_name("TRANSACTION")? {
            self.read_name("ISOLATION")?;
            self.read_name("LEVEL")?;
            buff.push_str(
                "LOWER(ISOLATION_LEVEL) TRANSACTION_ISOLATION FROM INFORMATION_SCHEMA.SESSIONS \
                 WHERE SESSION_ID = SESSION_ID()",
            );
        } else if self.read_if_name("DATESTYLE")? {
            buff.push_str("'ISO' DATESTYLE");
        } else if self.read_if_name("SEARCH_PATH")? {
            let mut path = String::new();
            for (i, name) in self.settings.schema_search_path.iter().flatten().enumerate() {
                if i > 0 {
                    path.push_str(", ");
                }
                path.push_str(&crate::command::query::quote_if_required(name));
            }
            quote_string_sql(&mut buff, &path);
            buff.push_str(" SEARCH_PATH");
        } else if self.read_if_name("SERVER_VERSION")? {
            buff.push_str("'8.2.23' SERVER_VERSION");
        } else if self.read_if_name("SERVER_ENCODING")? {
            buff.push_str("'UTF8' SERVER_ENCODING");
        } else if self.read_if_name("SSL")? {
            buff.push_str("'off' SSL");
        } else if self.read_if_name("TABLES")? {
            // database.getMainSchema().getName()
            let mut schema = if self.settings.identifiers_to_lower { "public" } else { "PUBLIC" }.to_string();
            if self.read_if(FROM)? {
                schema = self.read_identifier()?;
            }
            buff.push_str("TABLE_NAME, TABLE_SCHEMA FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA=");
            quote_string_sql(&mut buff, &schema);
            buff.push_str(" ORDER BY TABLE_NAME");
        } else if self.read_if_name("COLUMNS")? {
            self.read_type(FROM)?;
            let table_name = self.read_identifier_with_schema()?;
            let mut schema_name = self.schema_name.clone().unwrap_or_else(|| self.settings.current_schema.clone());
            if self.read_if(FROM)? {
                schema_name = self.read_identifier()?;
            }
            buff.push_str("C.COLUMN_NAME FIELD, DATA_TYPE_SQL(");
            quote_string_sql(&mut buff, &schema_name);
            buff.push_str(", ");
            quote_string_sql(&mut buff, &table_name);
            buff.push_str(
                ", 'TABLE', C.DTD_IDENTIFIER) TYPE, C.IS_NULLABLE \"NULL\", \
                 CASE (SELECT MAX(I.INDEX_TYPE_NAME) FROM INFORMATION_SCHEMA.INDEXES I \
                 JOIN INFORMATION_SCHEMA.INDEX_COLUMNS IC \
                 WHERE I.TABLE_SCHEMA=C.TABLE_SCHEMA AND I.TABLE_NAME=C.TABLE_NAME \
                 AND IC.TABLE_SCHEMA=C.TABLE_SCHEMA AND IC.TABLE_NAME=C.TABLE_NAME \
                 AND IC.INDEX_SCHEMA=I.INDEX_SCHEMA AND IC.INDEX_NAME=I.INDEX_NAME \
                 AND IC.COLUMN_NAME=C.COLUMN_NAME)\
                 WHEN 'PRIMARY KEY' THEN 'PRI' WHEN 'UNIQUE INDEX' THEN 'UNI' ELSE '' END `KEY`, \
                 COALESCE(COLUMN_DEFAULT, 'NULL') `DEFAULT` FROM INFORMATION_SCHEMA.COLUMNS C WHERE C.TABLE_SCHEMA=",
            );
            quote_string_sql(&mut buff, &schema_name);
            buff.push_str(" AND C.TABLE_NAME=");
            quote_string_sql(&mut buff, &table_name);
            buff.push_str(" ORDER BY C.ORDINAL_POSITION");
        } else if self.read_if_name("DATABASES")? || self.read_if_name("SCHEMAS")? {
            buff.push_str("SCHEMA_NAME FROM INFORMATION_SCHEMA.SCHEMATA");
        } else if self.settings.db_mode.mode_enum == crate::engine::mode::ModeEnum::PostgreSql && self.read_if(ALL)? {
            buff.push_str("NAME, SETTING FROM PG_CATALOG.PG_SETTINGS");
        }
        // the generated text is prepared on its own (with literals allowed)
        let mut inner = Parser::new(self.settings.clone());
        let parsed = inner.parse_command(&buff)?;
        self.settings.system_identifier = inner.system_identifier();
        Ok(parsed.statement)
    }

    fn parse_script(&mut self) -> R<Statement> {
        let mut o = ScriptOptions {
            data: true,
            passwords: true,
            settings: true,
            version: true,
            drop: false,
            simple: false,
            with_columns: false,
            block_size: 4096,
            schemas: None,
            tables: None,
            file: None,
            cipher: None,
            password: None,
            compression: None,
        };
        if self.read_if_name("NODATA")? {
            o.data = false;
        } else {
            o.simple = self.read_if_name("SIMPLE")?;
            o.with_columns = self.read_if_name("COLUMNS")?;
        }
        o.passwords = !self.read_if_name("NOPASSWORDS")?;
        o.settings = !self.read_if_name("NOSETTINGS")?;
        o.version = !self.read_if_name("NOVERSION")?;
        o.drop = self.read_if_name("DROP")?;
        if self.read_if_name("BLOCKSIZE")? {
            o.block_size = self.read_long()?;
        }
        if self.read_if(TO)? {
            o.file = Some(self.read_expression()?);
            if self.read_if_name("COMPRESSION")? {
                o.compression = Some(self.read_identifier()?);
            }
            if self.read_if_name("CIPHER")? {
                o.cipher = Some(self.read_identifier()?);
                if self.read_if_name("PASSWORD")? {
                    o.password = Some(self.read_expression()?);
                }
            }
            if self.read_if_name("CHARSET")? {
                let cs = self.read_string()?;
                if !matches!(cs.to_ascii_uppercase().as_str(), "UTF-8" | "UTF8") {
                    return Err(DbException::unsupported("SCRIPT ... CHARSET other than UTF-8"));
                }
            }
        }
        if self.read_if_name("SCHEMA")? {
            let mut names = Vec::new();
            loop {
                names.push(self.read_identifier()?);
                if !self.read_if(COMMA)? {
                    break;
                }
            }
            o.schemas = Some(names);
        } else if self.read_if(TABLE)? {
            let mut tables = Vec::new();
            loop {
                tables.push(self.read_table_name()?);
                if !self.read_if(COMMA)? {
                    break;
                }
            }
            o.tables = Some(tables);
        }
        Ok(Statement::Script(o))
    }

    /// `parseExplain()`.
    fn parse_explain(&mut self) -> R<Statement> {
        let mut analyze = false;
        if self.read_if_name("ANALYZE")? {
            analyze = true;
        } else if self.read_if_name_compat("PLAN")? {
            self.read_if(FOR)?;
        }
        let statement = match self.current_token_type {
            SELECT | TABLE | VALUES | WITH | OPEN_PAREN => Statement::Query(Box::new(self.parse_query()?)),
            _ => {
                if self.read_if_name("DELETE")? {
                    self.parse_delete()?
                } else if self.read_if_name("UPDATE")? {
                    self.parse_update()?
                } else if self.read_if_name("INSERT")? {
                    self.parse_insert()?
                } else if self.read_if_name("MERGE")? {
                    self.parse_merge()?
                } else {
                    return Err(self.get_syntax_error());
                }
            }
        };
        Ok(Statement::Explain { analyze, statement: Box::new(statement) })
    }

    fn parse_insert(&mut self) -> R<Statement> {
        let mode = self.settings.db_mode;
        let ignore = mode.on_duplicate_key_update && self.read_if_name_compat("IGNORE")?;
        self.read_name("INTO")?;
        let table = self.read_table_name()?;
        let mut columns = None;
        let mut insert = Insert {
            table,
            columns: None,
            overriding_system: None,
            rows: Vec::new(),
            query: None,
            insert_from_select: false,
            ignore,
            on_duplicate: None,
        };
        if self.read_if(OPEN_PAREN)? {
            if self.is_query_quick() {
                insert.query = Some(Box::new(self.parse_query()?));
                self.read_type(CLOSE_PAREN)?;
                return Ok(Statement::Insert(insert));
            }
            columns = Some(self.parse_column_name_list()?);
        }
        insert.columns = columns;
        let overriding = self.read_if_overriding()?;
        insert.overriding_system = overriding;
        let mut require_query = false;
        if self.read_if_name("DIRECT")? {
            require_query = true;
            insert.insert_from_select = true;
        }
        if self.read_if_name_compat("SORTED")? {
            require_query = true;
        }
        if !require_query {
            if overriding.is_none() && self.read_if2(T::Type(DEFAULT), T::Type(VALUES))? {
                insert.rows.push(Vec::new());
                return self.parse_insert_compatibility(insert);
            }
            if self.read_if(VALUES)? {
                insert.rows = self.parse_values_for_command()?;
                return self.parse_insert_compatibility(insert);
            }
            if self.read_if(SET)? {
                if insert.columns.is_some() {
                    return Err(self.get_syntax_error());
                }
                let mut cols = Vec::new();
                let mut values = Vec::new();
                loop {
                    cols.push(self.parse_column_name()?);
                    self.read_type(EQUAL)?;
                    values.push(self.read_expression_or_default()?);
                    if !self.read_if(COMMA)? {
                        break;
                    }
                }
                insert.columns = Some(cols);
                insert.rows.push(values);
                return self.parse_insert_compatibility(insert);
            }
        }
        insert.query = Some(Box::new(self.parse_query()?));
        self.parse_insert_compatibility(insert)
    }

    /// `parseInsertCompatibility(command, table, mode)`: ON DUPLICATE KEY UPDATE, ON CONFLICT DO NOTHING.
    fn parse_insert_compatibility(&mut self, mut insert: Insert) -> R<Statement> {
        let mode = self.settings.db_mode;
        if mode.on_duplicate_key_update
            && self.read_if_seq(&[T::Type(ON), T::Name("DUPLICATE"), T::Type(KEY), T::Name("UPDATE")])?
        {
            let mut set = Vec::new();
            self.in_on_duplicate = true;
            loop {
                let mut column = self.read_identifier()?;
                if self.read_if(DOT)? {
                    let schema_or_table = column;
                    let mut table_or_column = self.read_identifier()?;
                    if self.read_if(DOT)? {
                        let table_schema = insert.table.schema.clone().unwrap_or_else(|| "PUBLIC".into());
                        if table_schema != schema_or_table {
                            return Err(DbException::get(message::SCHEMA_NAME_MUST_MATCH, &[]));
                        }
                        column = self.read_identifier()?;
                    } else {
                        column = table_or_column.clone();
                        table_or_column = schema_or_table;
                    }
                    if table_or_column != insert.table.name {
                        return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[&table_or_column]));
                    }
                }
                self.read_type(EQUAL)?;
                let value = self.read_expression_or_default()?;
                set.push(SetClause {
                    columns: vec![ColumnName { schema: None, table_alias: None, column: Some(column) }],
                    indexes: vec![None],
                    multiple: false,
                    value,
                });
                if !self.read_if(COMMA)? {
                    break;
                }
            }
            self.in_on_duplicate = false;
            insert.on_duplicate = Some(set);
        }
        if mode.insert_on_conflict
            && self.read_if_seq(&[T::Type(ON), T::Name("CONFLICT"), T::Name("DO"), T::Name("NOTHING")])?
        {
            insert.ignore = true;
        }
        if mode.isolation_level_in_select_or_insert_statement {
            self.parse_isolation_clause()?;
        }
        Ok(Statement::Insert(insert))
    }

    /// `parseReplace(start)`: MySQL's REPLACE INTO, a MERGE by the primary key.
    fn parse_replace(&mut self) -> R<Statement> {
        self.read_name("INTO")?;
        let table = self.read_table_name()?;
        let mut merge = Merge { replace: true, table, columns: None, keys: None, rows: Vec::new(), query: None };
        if self.read_if(OPEN_PAREN)? {
            if self.is_query_quick() {
                merge.query = Some(Box::new(self.parse_query()?));
                self.read_type(CLOSE_PAREN)?;
                return Ok(Statement::Merge(merge));
            }
            merge.columns = Some(self.parse_column_name_list()?);
        }
        if self.read_if(VALUES)? {
            merge.rows = self.parse_values_for_command()?;
        } else {
            merge.query = Some(Box::new(self.parse_query()?));
        }
        Ok(Statement::Merge(merge))
    }

    /// `parseMerge(start)`.
    fn parse_merge(&mut self) -> R<Statement> {
        self.read_name("INTO")?;
        let (table, alias) = self.read_simple_table()?;
        if self.read_if(USING)? {
            return self.parse_merge_using(table, alias);
        }
        // parseMergeInto
        let mut merge = Merge { replace: false, table, columns: None, keys: None, rows: Vec::new(), query: None };
        if self.read_if(OPEN_PAREN)? {
            if self.is_query_quick() {
                merge.query = Some(Box::new(self.parse_query()?));
                self.read_type(CLOSE_PAREN)?;
                return Ok(Statement::Merge(merge));
            }
            merge.columns = Some(self.parse_column_name_list()?);
        }
        if self.read_if2(T::Type(KEY), T::Type(OPEN_PAREN))? {
            merge.keys = Some(self.parse_column_name_list()?);
        }
        if self.read_if(VALUES)? {
            merge.rows = self.parse_values_for_command()?;
        } else {
            merge.query = Some(Box::new(self.parse_query()?));
        }
        Ok(Statement::Merge(merge))
    }

    /// `parseMergeUsing(targetTableFilter, start)`.
    fn parse_merge_using(&mut self, target: TableName, alias: Option<String>) -> R<Statement> {
        let source = self.read_table_reference()?;
        self.read_type(ON)?;
        let on = self.read_expression()?;
        self.read_type(WHEN)?;
        let mut whens = Vec::new();
        loop {
            if self.read_if_name("MATCHED")? {
                // parseWhenMatched
                let mut and_condition = if self.read_if(AND)? { Some(self.read_expression()?) } else { None };
                self.read_name("THEN")?;
                let action = if self.read_if_name("UPDATE")? {
                    MergeAction::Update(self.read_update_set_clause()?)
                } else {
                    self.read_name("DELETE")?;
                    MergeAction::Delete
                };
                if and_condition.is_none() && self.settings.db_mode.merge_where && self.read_if(WHERE)? {
                    and_condition = Some(self.read_expression()?);
                }
                whens.push(MergeWhen { matched: true, and_condition, action });
            } else {
                // parseWhenNotMatched
                self.read_type(NOT)?;
                self.read_name("MATCHED")?;
                let and_condition = if self.read_if(AND)? { Some(self.read_expression()?) } else { None };
                self.read_name("THEN")?;
                self.read_name("INSERT")?;
                let columns = if self.read_if(OPEN_PAREN)? { Some(self.parse_column_name_list()?) } else { None };
                let overriding_system = self.read_if_overriding()?;
                self.read_type(VALUES)?;
                self.read_type(OPEN_PAREN)?;
                let mut values = Vec::new();
                if !self.read_if(CLOSE_PAREN)? {
                    loop {
                        values.push(self.read_expression_or_default()?);
                        if !self.read_if_more()? {
                            break;
                        }
                    }
                }
                whens.push(MergeWhen {
                    matched: false,
                    and_condition,
                    action: MergeAction::Insert { columns, overriding_system, values },
                });
            }
            if !self.read_if(WHEN)? {
                break;
            }
        }
        Ok(Statement::MergeUsing(Box::new(MergeUsing { target, alias, source, on, whens })))
    }

    fn read_if_overriding(&mut self) -> R<Option<bool>> {
        if self.read_if_seq(&[T::Name("OVERRIDING"), T::Type(USER), T::Type(VALUE)])? {
            return Ok(Some(false));
        }
        if self.read_if_seq(&[T::Name("OVERRIDING"), T::Name("SYSTEM"), T::Type(VALUE)])? {
            return Ok(Some(true));
        }
        Ok(None)
    }

    /// `parseColumnList(Table)`.
    fn parse_column_name_list(&mut self) -> R<Vec<ColumnName>> {
        let mut columns = Vec::new();
        if !self.read_if(CLOSE_PAREN)? {
            loop {
                columns.push(self.parse_column_name()?);
                if !self.read_if_more()? {
                    break;
                }
            }
        }
        Ok(columns)
    }

    /// `parseColumn(Table)`.
    fn parse_column_name(&mut self) -> R<ColumnName> {
        if self.current_token_type == _ROWID_ {
            self.read()?;
            return Ok(ColumnName { schema: None, table_alias: None, column: None });
        }
        Ok(ColumnName { schema: None, table_alias: None, column: Some(self.read_identifier()?) })
    }

    fn parse_values_for_command(&mut self) -> R<Vec<Vec<Expression>>> {
        let mut rows = Vec::new();
        loop {
            let mut values = Vec::new();
            let multi =
                if self.read_if2(T::Type(ROW), T::Type(OPEN_PAREN))? { true } else { self.read_if(OPEN_PAREN)? };
            if multi {
                if !self.read_if(CLOSE_PAREN)? {
                    loop {
                        values.push(self.read_expression_or_default()?);
                        if !self.read_if_more()? {
                            break;
                        }
                    }
                }
            } else {
                values.push(self.read_expression_or_default()?);
            }
            rows.push(values);
            if !self.read_if(COMMA)? {
                break;
            }
        }
        Ok(rows)
    }

    fn parse_update(&mut self) -> R<Statement> {
        let mut fetch = None;
        if self.settings.db_mode.top_in_dml && self.read_if_name_compat("TOP")? {
            self.read_type(OPEN_PAREN)?;
            fetch = Some(self.read_term()?);
            self.read_type(CLOSE_PAREN)?;
        }
        if !self.settings.db_mode.top_in_dml
            && !self.settings.table_named_top
            && self.test_name("TOP", self.token())
            && self.tokens.get((self.token_index + 1) as usize).is_some_and(|t| self.test(T::Type(OPEN_PAREN), t))
        {
            // readTableOrView() fails while parsing, before the rest of the statement is read
            return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &["TOP"]));
        }
        let (table, alias) = self.read_simple_table()?;
        let set = self.read_update_set_clause()?;
        let mut condition = None;
        if self.read_if(WHERE)? {
            condition = Some(self.read_expression()?);
        }
        if fetch.is_none() {
            self.read_if_order_by()?;
            fetch = self.read_fetch_or_limit()?;
        }
        Ok(Statement::Update(Update { table, alias, set, condition, fetch }))
    }

    /// `readTableColumn(filter)`: a column, optionally qualified by the table alias (and schema).
    fn read_table_column(&mut self) -> R<ColumnName> {
        let first = self.read_identifier()?;
        if !self.read_if(DOT)? {
            return Ok(ColumnName { schema: None, table_alias: None, column: Some(first) });
        }
        let mut table_alias = first;
        let mut column = self.read_identifier()?;
        let mut schema = None;
        if self.read_if(DOT)? {
            let mut s = table_alias;
            table_alias = column;
            column = self.read_identifier()?;
            if self.read_if(DOT)? {
                self.check_database_name(&s)?;
                s = table_alias;
                table_alias = column;
                column = self.read_identifier()?;
            }
            schema = Some(s);
        }
        Ok(ColumnName { schema, table_alias: Some(table_alias), column: Some(column) })
    }

    fn read_update_set_clause_array_indexes(&mut self) -> R<Option<Vec<Expression>>> {
        if !self.read_if(OPEN_BRACKET)? {
            return Ok(None);
        }
        let mut list = Vec::new();
        loop {
            list.push(self.read_expression()?);
            self.read_type(CLOSE_BRACKET)?;
            if !self.read_if(OPEN_BRACKET)? {
                break;
            }
        }
        Ok(Some(list))
    }

    fn read_update_set_clause(&mut self) -> R<Vec<SetClause>> {
        self.read_type(SET)?;
        let mut list = Vec::new();
        loop {
            if self.read_if(OPEN_PAREN)? {
                let mut columns = Vec::new();
                let mut indexes = Vec::new();
                loop {
                    columns.push(self.read_table_column()?);
                    indexes.push(self.read_update_set_clause_array_indexes()?);
                    if !self.read_if_more()? {
                        break;
                    }
                }
                self.read_type(EQUAL)?;
                let value = self.read_expression()?;
                list.push(SetClause { columns, indexes, multiple: true, value });
            } else {
                let column = self.read_table_column()?;
                let indexes = self.read_update_set_clause_array_indexes()?;
                self.read_type(EQUAL)?;
                let value =
                    if indexes.is_none() { self.read_expression_or_default()? } else { self.read_expression()? };
                list.push(SetClause { columns: vec![column], indexes: vec![indexes], multiple: false, value });
            }
            if !self.read_if(COMMA)? {
                break;
            }
        }
        Ok(list)
    }

    fn parse_delete(&mut self) -> R<Statement> {
        let mut fetch = None;
        if self.settings.db_mode.top_in_dml && self.read_if_name_compat("TOP")? {
            fetch = Some(self.read_term()?);
        }
        if !self.read_if(FROM)? && self.settings.db_mode.delete_identifier_from {
            self.read_identifier_with_schema()?;
            self.read_type(FROM)?;
        }
        let (table, alias) = self.read_simple_table()?;
        let mut condition = None;
        if self.read_if(WHERE)? {
            condition = Some(self.read_expression()?);
        }
        if fetch.is_none() {
            fetch = self.read_fetch_or_limit()?;
        }
        Ok(Statement::Delete(Delete { table, alias, condition, fetch }))
    }

    fn read_fetch_or_limit(&mut self) -> R<Option<Expression>> {
        if self.read_if(FETCH)? {
            if !self.read_if_name("FIRST")? {
                self.read_name("NEXT")?;
            }
            let fetch;
            if self.read_if(ROW)? || self.read_if_name("ROWS")? {
                fetch = Expression::Value(Value::Integer(1));
            } else {
                fetch = self.read_expression()?;
                if !self.read_if(ROW)? {
                    self.read_name("ROWS")?;
                }
            }
            self.read_name("ONLY")?;
            return Ok(Some(fetch));
        } else if self.settings.mode.limit && self.read_if_compat(LIMIT)? {
            return Ok(Some(self.read_term()?));
        }
        Ok(None)
    }

    fn read_if_order_by(&mut self) -> R<Option<Vec<OrderBy>>> {
        if self.read_if2(T::Type(ORDER), T::Name("BY"))? {
            let mut list = Vec::new();
            loop {
                let expression = self.read_expression()?;
                let sort_type = self.parse_sort_type()?;
                list.push(OrderBy { expression: Some(expression), column_index: None, sort_type });
                if !self.read_if(COMMA)? {
                    break;
                }
            }
            return Ok(Some(list));
        }
        Ok(None)
    }

    fn parse_sort_type(&mut self) -> R<i32> {
        let mut sort_type = if !self.read_if_name("ASC")? && self.read_if_name("DESC")? {
            sort_order::DESCENDING
        } else {
            sort_order::ASCENDING
        };
        if self.read_if_name("NULLS")? {
            if self.read_if_name("FIRST")? {
                sort_type |= sort_order::NULLS_FIRST;
            } else {
                self.read_name("LAST")?;
                sort_type |= sort_order::NULLS_LAST;
            }
        }
        Ok(sort_type)
    }

    fn parse_index_column_list(&mut self) -> R<Vec<IndexColumnDef>> {
        let mut columns = Vec::new();
        loop {
            let name = self.read_identifier()?;
            let sort_type = self.parse_sort_type()?;
            columns.push(IndexColumnDef { name, sort_type });
            if !self.read_if_more()? {
                break;
            }
        }
        Ok(columns)
    }

    // ---------------------------------------------------------------------------------------------------
    // queries

    fn is_query_quick(&self) -> bool {
        let mut offset = self.token_index as usize;
        while self.tokens[offset].token_type() == OPEN_PAREN {
            offset += 1;
        }
        self.is_direct_query(offset)
    }

    fn is_direct_query(&self, offset: usize) -> bool {
        match self.tokens[offset].token_type() {
            SELECT | VALUES | WITH => true,
            TABLE => self.tokens.get(offset + 1).map(Token::token_type) != Some(OPEN_PAREN),
            _ => false,
        }
    }

    fn scan_to_close_paren(&self, mut offset: usize) -> Option<usize> {
        let mut level = 0;
        loop {
            match self.tokens[offset].token_type() {
                SEMICOLON | END_OF_INPUT => return None,
                OPEN_PAREN => level += 1,
                CLOSE_PAREN => {
                    level -= 1;
                    if level < 0 {
                        return Some(offset + 1);
                    }
                }
                _ => {}
            }
            offset += 1;
        }
    }

    /// `isQuery()`.
    fn is_query(&self) -> bool {
        let mut offset = self.token_index as usize;
        let mut level = 0;
        while self.tokens[offset].token_type() == OPEN_PAREN {
            level += 1;
            offset += 1;
        }
        let mut query = self.is_direct_query(offset);
        if query && level > 0 {
            offset += 1;
            loop {
                match self.scan_to_close_paren(offset) {
                    None => return false,
                    Some(o) => offset = o,
                }
                match self.tokens[offset].token_type() {
                    END_OF_INPUT | SEMICOLON | CLOSE_PAREN | ORDER | OFFSET | FETCH | LIMIT | UNION | EXCEPT
                    | MINUS | INTERSECT => {}
                    _ => {
                        query = false;
                        break;
                    }
                }
                level -= 1;
                if level <= 0 {
                    break;
                }
            }
        }
        query
    }

    /// `isDerivedTable()`.
    fn is_derived_table(&self) -> bool {
        let mut offset = self.token_index as usize;
        let mut level = 0;
        while self.tokens[offset].token_type() == OPEN_PAREN {
            level += 1;
            offset += 1;
        }
        let mut query = self.is_direct_query(offset);
        if query && level > 0 {
            match self.scan_to_close_paren(offset + 1) {
                None => return false,
                Some(o) => offset = o,
            }
            loop {
                match self.tokens[offset].token_type() {
                    SEMICOLON | END_OF_INPUT => return false,
                    OPEN_PAREN => match self.scan_to_close_paren(offset + 1) {
                        None => return false,
                        Some(o) => offset = o,
                    },
                    CLOSE_PAREN => {
                        level -= 1;
                        if level == 0 {
                            break;
                        }
                        offset += 1;
                    }
                    JOIN => {
                        query = false;
                        break;
                    }
                    _ => offset += 1,
                }
            }
        }
        query
    }

    fn parse_query(&mut self) -> R<Query> {
        self.parse_query_expression()
    }

    fn parse_query_expression(&mut self) -> R<Query> {
        if self.read_if(WITH)? {
            let old_recursive = self.parsing_recursive_with_list;
            let recursive = !old_recursive && self.read_if_name("RECURSIVE")?;
            self.cte_names.push(Vec::new());
            let r = self.parse_with_list(recursive, old_recursive);
            self.cte_names.pop();
            return r;
        }
        self.parse_query_expression_body_and_end_of_query()
    }

    /// The common table expressions of a WITH clause and the query after them.
    fn parse_with_list(&mut self, recursive: bool, old_recursive: bool) -> R<Query> {
        if recursive {
            self.parsing_recursive_with_list = true;
        }
        let mut ctes = Vec::new();
        let r = (|| -> R<()> {
            loop {
                ctes.push(self.parse_single_common_table_expression(recursive)?);
                if !self.read_if(COMMA)? {
                    return Ok(());
                }
            }
        })();
        self.parsing_recursive_with_list = old_recursive;
        r?;
        let body = self.parse_query_expression_body_and_end_of_query()?;
        Ok(Query::With { recursive, ctes, body: Box::new(body) })
    }

    /// `parseSingleCommonTableExpression(isPotentiallyRecursive)`.
    fn parse_single_common_table_expression(&mut self, recursive: bool) -> R<CommonTableExpression> {
        let name = self.read_identifier()?;
        let columns = if recursive {
            self.read_type(OPEN_PAREN)?;
            Some(self.parse_column_list()?)
        } else if self.read_if(OPEN_PAREN)? {
            Some(self.parse_column_list()?)
        } else {
            None
        };
        if self.cte_names.iter().flatten().any(|n| *n == name) {
            return Err(DbException::get(message::TABLE_OR_VIEW_ALREADY_EXISTS_1, &[&name]));
        }
        self.read_type(AS)?;
        self.read_type(OPEN_PAREN)?;
        let query = self.parse_query()?;
        self.read_type(CLOSE_PAREN)?;
        if let Some(l) = self.cte_names.last_mut() {
            l.push(name.clone());
        }
        Ok(CommonTableExpression { name, columns, query: Box::new(query) })
    }

    fn parse_query_expression_body_and_end_of_query(&mut self) -> R<Query> {
        let mut q = self.parse_query_expression_body()?;
        self.parse_end_of_query(&mut q)?;
        Ok(q)
    }

    fn parse_query_expression_body(&mut self) -> R<Query> {
        let mut command = self.parse_query_term()?;
        loop {
            let union_type = if self.read_if(UNION)? {
                if self.read_if(ALL)? {
                    UnionType::UnionAll
                } else {
                    self.read_if(DISTINCT)?;
                    UnionType::Union
                }
            } else if self.read_if(EXCEPT)? || self.read_if_compat(MINUS)? {
                UnionType::Except
            } else {
                break;
            };
            let right = self.parse_query_term()?;
            command =
                Query::Union { union_type, left: Box::new(command), right: Box::new(right), end: QueryEnd::default() };
        }
        Ok(command)
    }

    fn parse_query_term(&mut self) -> R<Query> {
        let mut command = self.parse_query_primary()?;
        while self.read_if(INTERSECT)? {
            let right = self.parse_query_primary()?;
            command = Query::Union {
                union_type: UnionType::Intersect,
                left: Box::new(command),
                right: Box::new(right),
                end: QueryEnd::default(),
            };
        }
        Ok(command)
    }

    fn parse_end_of_query(&mut self, command: &mut Query) -> R<()> {
        if self.read_if2(T::Type(ORDER), T::Name("BY"))? {
            let old = self.in_select;
            if matches!(command, Query::Select(_)) {
                self.in_select = true;
            }
            let mut order_list = Vec::new();
            loop {
                let can_be_number = self.current_token_type == LITERAL;
                let expr = self.read_expression()?;
                let mut order = OrderBy { expression: None, column_index: None, sort_type: 0 };
                if can_be_number && matches!(expr, Expression::Value(Value::Integer(_))) {
                    order.column_index = Some(expr);
                } else if matches!(expr, Expression::Parameter(_)) {
                    order.column_index = Some(expr);
                } else {
                    order.expression = Some(expr);
                }
                order.sort_type = self.parse_sort_type()?;
                order_list.push(order);
                if !self.read_if(COMMA)? {
                    break;
                }
            }
            command.end_mut().order = order_list;
            self.in_select = old;
        }
        if command.end().fetch.is_none() {
            let temp = self.in_select;
            self.in_select = false;
            let mut has_offset_or_fetch = false;
            if self.read_if(OFFSET)? {
                has_offset_or_fetch = true;
                let e = self.read_expression()?;
                command.end_mut().offset = Some(e);
                if !self.read_if(ROW)? {
                    self.read_if_name("ROWS")?;
                }
            }
            if self.read_if(FETCH)? {
                has_offset_or_fetch = true;
                if !self.read_if_name("FIRST")? {
                    self.read_name("NEXT")?;
                }
                if self.read_if(ROW)? || self.read_if_name("ROWS")? {
                    command.end_mut().fetch = Some(Expression::Value(Value::Integer(1)));
                } else {
                    let e = self.read_expression()?;
                    command.end_mut().fetch = Some(e);
                    if self.read_if_name("PERCENT")? {
                        command.end_mut().fetch_percent = true;
                    }
                    if !self.read_if(ROW)? {
                        self.read_name("ROWS")?;
                    }
                }
                if self.read_if2(T::Type(WITH), T::Name("TIES"))? {
                    command.end_mut().with_ties = true;
                } else {
                    self.read_name("ONLY")?;
                }
            }
            if !has_offset_or_fetch && self.settings.mode.limit && self.read_if_compat(LIMIT)? {
                let mut limit = self.read_expression()?;
                if self.read_if(OFFSET)? {
                    let e = self.read_expression()?;
                    command.end_mut().offset = Some(e);
                } else if self.read_if(COMMA)? {
                    let offset = limit;
                    limit = self.read_expression()?;
                    command.end_mut().offset = Some(offset);
                }
                command.end_mut().fetch = Some(limit);
            }
            self.in_select = temp;
        }
        if self.read_if(FOR)? {
            if self.read_if_name("UPDATE")? {
                if self.read_if_name_compat("OF")? {
                    loop {
                        self.read_identifier_with_schema()?;
                        if !self.read_if(COMMA)? {
                            break;
                        }
                    }
                }
                let for_update = if self.read_if_name("NOWAIT")? {
                    ForUpdate::NoWait
                } else if self.read_if_name("WAIT")? {
                    // seconds, a literal of 0 to 2147483.647 (`ForUpdate.wait(timeout.movePointRight(3).intValue())`)
                    let bad =
                        || syntax_error_expected(&self.sql_command, self.token().start, "timeout (0..2147483.647)");
                    if self.current_token_type != LITERAL {
                        return Err(bad());
                    }
                    let bd = match self.literal_value() {
                        Value::Integer(i) => Some(BigDecimal::from_i64(i as i64)),
                        Value::Bigint(i) => Some(BigDecimal::from_i64(i)),
                        Value::Numeric { unscaled, scale } => Some(BigDecimal::from_unscaled_bytes(&unscaled, scale)),
                        _ => None,
                    };
                    let Some(bd) = bd else { return Err(bad()) };
                    if bd.negative && bd.digits != "0" {
                        return Err(bad());
                    }
                    // movePointRight(3), truncated
                    let digits = if bd.scale <= 3 {
                        format!("{}{}", bd.digits, "0".repeat((3 - bd.scale) as usize))
                    } else {
                        let cut = (bd.scale - 3) as usize;
                        if cut >= bd.digits.len() {
                            "0".to_string()
                        } else {
                            bd.digits[..bd.digits.len() - cut].to_string()
                        }
                    };
                    let ms: i64 = digits.parse().unwrap_or(i64::MAX);
                    if ms > i32::MAX as i64 {
                        return Err(bad());
                    }
                    self.read()?;
                    match ms {
                        0 => ForUpdate::NoWait,
                        ms => ForUpdate::Wait(ms as i32),
                    }
                } else if self.read_if2(T::Name("SKIP"), T::Name("LOCKED"))? {
                    ForUpdate::SkipLocked
                } else {
                    ForUpdate::Default
                };
                command.end_mut().for_update = Some(for_update);
            } else if self.read_if_name_compat("READ")? || self.read_if_compat(FETCH)? {
                self.read_name("ONLY")?;
            }
        }
        if self.settings.db_mode.isolation_level_in_select_or_insert_statement {
            self.parse_isolation_clause()?;
        }
        Ok(())
    }

    fn parse_query_primary(&mut self) -> R<Query> {
        if self.read_if(OPEN_PAREN)? {
            let q = self.parse_query_expression_body_and_end_of_query()?;
            self.read_type(CLOSE_PAREN)?;
            return Ok(q);
        }
        if self.read_if(SELECT)? {
            return self.parse_select();
        } else if self.read_if(TABLE)? {
            let table = self.read_table_name()?;
            // select.setWildcard()
            return Ok(Query::Select(Box::new(Select {
                distinct: false,
                distinct_on: None,
                expressions: vec![Expression::Wildcard { schema: None, table: None, except: None }],
                from: vec![TableReference {
                    primary: TablePrimary::Table(table),
                    alias: None,
                    derived_columns: None,
                    index_hints: None,
                    joins: Vec::new(),
                }],
                condition: None,
                group_by: None,
                group_query: false,
                having: None,
                qualify: None,
                windows: Vec::new(),
                explicit_table: true,
                end: QueryEnd::default(),
            })));
        }
        self.read_type(VALUES)?;
        let rows = self.parse_values()?;
        Ok(Query::Values { rows, end: QueryEnd::default() })
    }

    fn parse_values(&mut self) -> R<Vec<Vec<Expression>>> {
        let mut rows = vec![self.parse_values_row()?];
        let count = rows[0].len();
        while self.read_if(COMMA)? {
            let row = self.parse_values_row()?;
            if row.len() != count {
                return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
            }
            rows.push(row);
        }
        // the TableValueConstructor constructor
        if count > 16384 {
            return Err(DbException::get(message::TOO_MANY_COLUMNS_1, &["16384"]));
        }
        Ok(rows)
    }

    fn parse_values_row(&mut self) -> R<Vec<Expression>> {
        let mut row = Vec::new();
        if !self.read_if2(T::Type(ROW), T::Type(OPEN_PAREN))? && !self.read_if(OPEN_PAREN)? {
            row.push(self.read_expression()?);
            return Ok(row);
        }
        loop {
            row.push(self.read_expression()?);
            if !self.read_if_more()? {
                break;
            }
        }
        Ok(row)
    }

    fn parse_select(&mut self) -> R<Query> {
        let old_select = self.in_select;
        self.in_select = true;
        let mut select = Select {
            distinct: false,
            distinct_on: None,
            expressions: Vec::new(),
            from: Vec::new(),
            condition: None,
            group_by: None,
            group_query: false,
            having: None,
            qualify: None,
            windows: Vec::new(),
            explicit_table: false,
            end: QueryEnd::default(),
        };
        self.parse_select_expressions(&mut select)?;
        if self.read_if(FROM)? {
            loop {
                select.from.push(self.read_table_reference()?);
                if !self.read_if(COMMA)? {
                    break;
                }
            }
        }
        if self.read_if(WHERE)? {
            select.condition = Some(self.read_expression_with_global_conditions()?);
        }
        self.in_select = old_select;
        if self.read_if2(T::Type(GROUP), T::Name("BY"))? {
            select.group_query = true;
            let mut list = Vec::new();
            loop {
                if self.is_token(OPEN_PAREN) && self.is_ordinary_grouping_set() {
                    if !self.read_if(CLOSE_PAREN)? {
                        loop {
                            list.push(self.read_expression()?);
                            if !self.read_if_more()? {
                                break;
                            }
                        }
                    }
                } else {
                    let expr = self.read_expression()?;
                    match expr {
                        // Parser.parseSelect: a column index in the modes with groupByColumnIndex
                        Expression::Value(Value::Integer(idx)) if self.settings.db_mode.group_by_column_index => {
                            if select.expressions.iter().any(|e| matches!(e, Expression::Wildcard { .. })) {
                                return Err(self.get_syntax_error());
                            }
                            let n = select.expressions.len();
                            if idx < 1 || idx as usize > n {
                                return Err(DbException::get(
                                    message::GROUP_BY_NOT_IN_THE_RESULT,
                                    &[&idx.to_string(), &n.to_string()],
                                ));
                            }
                            list.push(select.expressions[idx as usize - 1].clone());
                        }
                        expr => list.push(expr),
                    }
                }
                if !self.read_if(COMMA)? {
                    break;
                }
            }
            if !list.is_empty() {
                select.group_by = Some(list);
            }
        }
        self.in_select = true;
        if self.read_if(HAVING)? {
            select.group_query = true;
            select.having = Some(self.read_expression_with_global_conditions()?);
        }
        if self.read_if(WINDOW)? {
            loop {
                let sql_index = self.token().start;
                let name = self.read_identifier()?;
                self.read_type(AS)?;
                let w = self.read_window_specification()?;
                if select.windows.iter().any(|(n, _)| *n == name) {
                    return Err(syntax_error_expected(&self.sql_command, sql_index, "unique identifier"));
                }
                select.windows.push((name, w));
                if !self.read_if(COMMA)? {
                    break;
                }
            }
        }
        if self.read_if(QUALIFY)? {
            select.qualify = Some(self.read_expression_with_global_conditions()?);
        }
        self.in_select = old_select;
        Ok(Query::Select(Box::new(select)))
    }

    fn is_ordinary_grouping_set(&mut self) -> bool {
        let Some(offset) = self.scan_to_close_paren((self.token_index + 1) as usize) else { return false };
        match self.tokens[offset].token_type() {
            CLOSE_PAREN | SEMICOLON | END_OF_INPUT | COMMA | HAVING | WINDOW | QUALIFY | UNION | EXCEPT | MINUS
            | INTERSECT | ORDER | OFFSET | FETCH | LIMIT | FOR => {
                self.set_token_index(self.token_index + 1);
                true
            }
            _ => false,
        }
    }

    fn parse_select_expressions(&mut self, select: &mut Select) -> R<()> {
        if self.settings.db_mode.top_in_select && self.read_if_name_compat("TOP")? {
            let temp = self.in_select;
            self.in_select = false;
            let fetch = self.read_term()?;
            select.end.fetch = Some(fetch);
            if self.read_if_name("PERCENT")? {
                select.end.fetch_percent = true;
            }
            if self.read_if2(T::Type(WITH), T::Name("TIES"))? {
                select.end.with_ties = true;
            }
            self.in_select = temp;
        }
        if self.read_if(DISTINCT)? {
            if self.read_if2(T::Type(ON), T::Type(OPEN_PAREN))? {
                let mut list = Vec::new();
                loop {
                    list.push(self.read_expression()?);
                    if !self.read_if_more()? {
                        break;
                    }
                }
                select.distinct_on = Some(list);
            } else {
                select.distinct = true;
            }
        } else {
            self.read_if(ALL)?;
        }
        match self.current_token_type {
            FROM | WHERE | GROUP | HAVING | WINDOW | QUALIFY | ORDER | OFFSET | FETCH | CLOSE_PAREN | SEMICOLON
            | END_OF_INPUT => {}
            _ => loop {
                if self.read_if(ASTERISK)? {
                    select.expressions.push(self.parse_wildcard(None, None)?);
                } else {
                    let mut expr = self.read_expression()?;
                    if self.read_if(AS)? || self.is_identifier() {
                        let alias = self.read_identifier()?;
                        let alias_column_name = self.settings.db_mode.alias_column_name;
                        expr = Expression::Alias { expr: expr.boxed(), alias, alias_column_name };
                    }
                    select.expressions.push(expr);
                }
                if !self.read_if(COMMA)? {
                    break;
                }
            },
        }
        Ok(())
    }

    fn parse_wildcard(&mut self, schema: Option<String>, table: Option<String>) -> R<Expression> {
        let mut except = None;
        if self.read_if2(T::Type(EXCEPT), T::Type(OPEN_PAREN))? {
            let mut cols = Vec::new();
            loop {
                let (mut s, mut t) = (None, None);
                let mut name = self.read_identifier()?;
                if self.read_if(DOT)? {
                    t = Some(name);
                    name = self.read_identifier()?;
                    if self.read_if(DOT)? {
                        s = t;
                        t = Some(name);
                        name = self.read_identifier()?;
                        if self.read_if(DOT)? {
                            s = t;
                            t = Some(name);
                            name = self.read_identifier()?;
                        }
                    }
                }
                cols.push(ExpressionColumn { schema: s, table: t, column: Some(name), quoted: false });
                if !self.read_if_more()? {
                    break;
                }
            }
            except = Some(cols);
        }
        Ok(Expression::Wildcard { schema, table, except })
    }

    /// `readTableReference()`.
    fn read_table_reference(&mut self) -> R<TableReference> {
        let mut top = self.read_table_primary()?;
        loop {
            let join = match self.current_token_type {
                RIGHT | LEFT => {
                    let join_type = if self.current_token_type == RIGHT { JoinType::Right } else { JoinType::Left };
                    self.read()?;
                    self.read_if_name("OUTER")?;
                    self.read_type(JOIN)?;
                    let table = self.read_table_reference()?;
                    let (on, using) = self.read_join_specification()?;
                    Join { join_type, table, on, using }
                }
                FULL => {
                    self.read()?;
                    return Err(self.get_syntax_error());
                }
                INNER | JOIN => {
                    if self.current_token_type == INNER {
                        self.read()?;
                        self.read_type(JOIN)?;
                    } else {
                        self.read()?;
                    }
                    let table = self.read_table_reference()?;
                    let (on, using) = self.read_join_specification()?;
                    Join { join_type: JoinType::Inner, table, on, using }
                }
                CROSS | NATURAL => {
                    let join_type = if self.current_token_type == CROSS { JoinType::Cross } else { JoinType::Natural };
                    self.read()?;
                    self.read_type(JOIN)?;
                    let table = self.read_table_primary()?;
                    Join { join_type, table, on: None, using: None }
                }
                _ => {
                    if self.expected_list.is_some() {
                        self.add_multiple_expected(&[RIGHT, LEFT, INNER, JOIN, CROSS, NATURAL]);
                    }
                    return Ok(top);
                }
            };
            top.joins.push(join);
        }
    }

    fn read_join_specification(&mut self) -> R<(Option<Expression>, Option<Vec<String>>)> {
        if self.read_if(ON)? {
            return Ok((Some(self.read_expression()?), None));
        } else if self.read_if2(T::Type(USING), T::Type(OPEN_PAREN))? {
            let mut names = Vec::new();
            loop {
                names.push(self.read_identifier()?);
                if !self.read_if_more()? {
                    break;
                }
            }
            return Ok((None, Some(names)));
        }
        Ok((None, None))
    }

    /// `readTablePrimary()`.
    fn read_table_primary(&mut self) -> R<TableReference> {
        let primary;
        let mut values_alias = None;
        if self.read_if(OPEN_PAREN)? {
            if self.is_derived_table() {
                let query = self.parse_query_expression()?;
                self.read_type(CLOSE_PAREN)?;
                let mut r = TableReference {
                    primary: TablePrimary::Derived(Box::new(query)),
                    alias: None,
                    derived_columns: None,
                    index_hints: None,
                    joins: Vec::new(),
                };
                if self.read_if_use_index()? {
                    r.alias = Some(self.next_system_identifier());
                    r.index_hints = Some(self.parse_index_hints()?);
                } else {
                    r.alias = self.read_from_alias(None)?;
                    if r.alias.is_some() {
                        r.derived_columns = self.read_derived_column_names()?;
                        if self.read_if_use_index()? {
                            r.index_hints = Some(self.parse_index_hints()?);
                        }
                    } else {
                        r.alias = Some(self.next_system_identifier());
                    }
                }
                return Ok(r);
            }
            let inner = self.read_table_reference()?;
            self.read_type(CLOSE_PAREN)?;
            let mut r = TableReference {
                primary: TablePrimary::Nested(Box::new(inner)),
                alias: None,
                derived_columns: None,
                index_hints: None,
                joins: Vec::new(),
            };
            r.alias = self.read_from_alias(None)?;
            if r.alias.is_some() {
                r.derived_columns = self.read_derived_column_names()?;
            }
            return Ok(r);
        } else if self.read_if(VALUES)? {
            let rows = self.parse_values()?;
            primary = TablePrimary::Derived(Box::new(Query::Values { rows, end: QueryEnd::default() }));
            values_alias = Some(self.next_system_identifier());
        } else if self.read_if2(T::Type(TABLE), T::Type(OPEN_PAREN))? {
            primary = self.read_table_function(1)?;
        } else {
            let quoted = self.token().is_quoted();
            let mut table_name = self.read_identifier()?;
            self.schema_name = None;
            if self.read_if(DOT)? {
                table_name = self.read_identifier_with_schema2(table_name)?;
            } else if !quoted && self.read_if2(T::Type(TABLE), T::Type(OPEN_PAREN))? {
                // readDataChangeDeltaTable
                let upper = crate::util::string_utils::to_upper_english(&table_name);
                let start = self.token().start;
                let option = match upper.as_str() {
                    "OLD" => DeltaOption::Old,
                    "NEW" => DeltaOption::New,
                    "FINAL" => DeltaOption::Final,
                    _ => {
                        self.add_expected("OLD TABLE");
                        self.add_expected("NEW TABLE");
                        self.add_expected("FINAL TABLE");
                        return Err(self.get_syntax_error());
                    }
                };
                let statement = if option != DeltaOption::Old && self.read_if_name("INSERT")? {
                    self.parse_insert()?
                } else if self.read_if_name("UPDATE")? {
                    self.parse_update()?
                } else if option == DeltaOption::Old && self.read_if_name("DELETE")? {
                    self.parse_delete()?
                } else if self.read_if_name("MERGE")? {
                    self.parse_merge()?
                } else if self.settings.db_mode.replace_into && self.read_if_name_compat("REPLACE")? {
                    self.parse_replace()?
                } else {
                    return Err(self.get_syntax_error());
                };
                let end = self.token().start;
                let sql: String = String::from_utf16_lossy(
                    &self.sql_command.encode_utf16().skip(start).take(end.saturating_sub(start)).collect::<Vec<_>>(),
                )
                .trim_end()
                .to_string();
                self.read_type(CLOSE_PAREN)?;
                let mut r = TableReference {
                    primary: TablePrimary::DeltaTable { option, statement: Box::new(statement), sql },
                    alias: None,
                    derived_columns: None,
                    index_hints: None,
                    joins: Vec::new(),
                };
                r.alias = self.read_from_alias(None)?;
                if r.alias.is_some() {
                    r.derived_columns = self.read_derived_column_names()?;
                }
                return Ok(r);
            }
            let schema = self.schema_name.clone();
            let mut found_left_paren = self.read_if(OPEN_PAREN)?;
            if found_left_paren && self.read_if_name_compat("INDEX")? {
                // Sybase compatibility with "select * from test (index table1_index)"
                self.read_identifier_with_schema_default(None)?;
                self.read_type(CLOSE_PAREN)?;
                found_left_paren = false;
            }
            primary = if found_left_paren {
                if self.equals_token(&table_name, "SYSTEM_RANGE") || self.equals_token(&table_name, "GENERATE_SERIES") {
                    let min = self.read_expression()?;
                    self.read_type(COMMA)?;
                    let max = self.read_expression()?;
                    let mut args = vec![min, max];
                    if self.read_if(COMMA)? {
                        args.push(self.read_expression()?);
                    }
                    self.read_type(CLOSE_PAREN)?;
                    TablePrimary::Function { name: "SYSTEM_RANGE".to_string(), args }
                } else if schema.is_none() && self.equals_token(&table_name, "UNNEST") {
                    self.read_unnest_function()?
                } else if schema.is_none() && self.equals_token(&table_name, "TABLE_DISTINCT") {
                    self.read_table_function(2)?
                } else if schema.is_none() && self.equals_token(&table_name, "CSVREAD") {
                    self.read_csv_read_function()?
                } else if let Some(alias) = self.find_function_alias(schema.as_deref(), &table_name) {
                    // FunctionTable of a user-defined function: its ResultSet's rows
                    let mut args = Vec::new();
                    if !self.read_if(CLOSE_PAREN)? {
                        loop {
                            args.push(self.read_expression()?);
                            if !self.read_if_more()? {
                                break;
                            }
                        }
                    }
                    let java = java_function(&alias, args.clone())?;
                    let Expression::Function { kind: FunctionKind::Builtin(Builtin::Java(j)), .. } = java else {
                        unreachable!("java_function")
                    };
                    TablePrimary::JavaTable { java: j, args }
                } else {
                    return Err(DbException::unsupported("table functions"));
                }
            } else if self.is_dual_table(schema.as_deref(), &table_name) {
                TablePrimary::DualOrTable(TableName { schema, name: table_name })
            } else {
                TablePrimary::Table(TableName { schema, name: table_name })
            };
        }
        let mut r = TableReference {
            primary,
            alias: values_alias,
            derived_columns: None,
            index_hints: None,
            joins: Vec::new(),
        };
        if self.read_if_use_index()? {
            r.index_hints = Some(self.parse_index_hints()?);
        } else {
            r.alias = self.read_from_alias(r.alias.take())?;
            if r.alias.is_some() {
                r.derived_columns = self.read_derived_column_names()?;
                if self.read_if_use_index()? {
                    r.index_hints = Some(self.parse_index_hints()?);
                }
            }
        }
        self.discard_with_table_hints_if_mode()?;
        Ok(r)
    }

    fn read_if_use_index(&mut self) -> R<bool> {
        let start = self.token_index;
        if !self.read_if_name("USE")? {
            return Ok(false);
        }
        if !self.read_if_name("INDEX")? {
            self.set_token_index(start);
            return Ok(false);
        }
        Ok(true)
    }

    fn parse_index_hints(&mut self) -> R<Vec<String>> {
        self.read_type(OPEN_PAREN)?;
        let mut names = Vec::new();
        if !self.read_if(CLOSE_PAREN)? {
            loop {
                names.push(self.read_identifier_with_schema()?);
                if !self.read_if_more()? {
                    break;
                }
            }
        }
        Ok(names)
    }

    fn read_from_alias(&mut self, alias: Option<String>) -> R<Option<String>> {
        if self.read_if(AS)? || self.is_identifier() {
            return Ok(Some(self.read_identifier()?));
        }
        Ok(alias)
    }

    /// `CSVREAD(` ... `)` (after `CSVREAD(`): `readTableFunction`'s `readParameters`; the count is checked when the
    /// statement is prepared.
    fn read_csv_read_function(&mut self) -> R<TablePrimary> {
        // readTableFunction: the file may change between executions
        self.recompile_always = true;
        let mut args = Vec::new();
        if !self.read_if(CLOSE_PAREN)? {
            loop {
                args.push(self.read_expression()?);
                if !self.read_if_more()? {
                    break;
                }
            }
        }
        Ok(TablePrimary::Function { name: "CSVREAD".to_string(), args })
    }

    /// `readUnnestFunction()` (after `UNNEST(`), with `ArrayTableFunction.optimize`'s parameter count check.
    fn read_unnest_function(&mut self) -> R<TablePrimary> {
        let mut columns = Vec::new();
        let mut args = Vec::new();
        if !self.read_if(CLOSE_PAREN)? {
            loop {
                args.push(self.read_expression()?);
                columns.push((format!("C{}", args.len()), None));
                if !self.read_if_more()? {
                    break;
                }
            }
        }
        let ordinality = self.read_if2(T::Type(WITH), T::Name("ORDINALITY"))?;
        if ordinality {
            columns.push(("NORD".to_string(), Some(TypeInfo::INTEGER)));
        }
        if args.is_empty() {
            return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &["UNNEST", ">0"]));
        }
        Ok(TablePrimary::ArrayTable { function: 0, columns, args, ordinality })
    }

    /// `readTableFunction(functionType)`: `name type = values, ...`.
    fn read_table_function(&mut self, function: u8) -> R<TablePrimary> {
        let mut columns = Vec::new();
        let mut args = Vec::new();
        loop {
            let name = self.read_identifier()?;
            let t = self.parse_column_with_type()?;
            if t.domain.is_some() {
                return Err(DbException::unsupported("domains in TABLE functions"));
            }
            columns.push((name, Some(t.type_info)));
            self.read_type(EQUAL)?;
            args.push(self.read_expression()?);
            if !self.read_if_more()? {
                break;
            }
        }
        Ok(TablePrimary::ArrayTable { function, columns, args, ordinality: false })
    }

    /// `parseComment()`.
    fn parse_comment(&mut self) -> R<Statement> {
        use crate::schema::object_type as ot;
        self.read_type(ON)?;
        let mut column = false;
        let object_type = if self.read_if(TABLE)? || self.read_if_name("VIEW")? {
            ot::TABLE_OR_VIEW
        } else if self.read_if_name("COLUMN")? {
            column = true;
            ot::TABLE_OR_VIEW
        } else if self.read_if_name("CONSTANT")? {
            ot::CONSTANT
        } else if self.read_if(CONSTRAINT)? {
            ot::CONSTRAINT
        } else if self.read_if_name("ALIAS")? {
            ot::FUNCTION_ALIAS
        } else if self.read_if_name("INDEX")? {
            ot::INDEX
        } else if self.read_if_name("ROLE")? {
            ot::ROLE
        } else if self.read_if_name("SCHEMA")? {
            ot::SCHEMA
        } else if self.read_if_name("SEQUENCE")? {
            ot::SEQUENCE
        } else if self.read_if_name("TRIGGER")? {
            ot::TRIGGER
        } else if self.read_if(USER)? {
            ot::USER
        } else if self.read_if_name("DOMAIN")? {
            ot::DOMAIN
        } else {
            return Err(self.get_syntax_error());
        };
        let (schema, name, column_name) = if column {
            // [[catalog.]schema.]table.column (an empty part, `catalog..table.column`, where the mode allows it)
            let mut object = Some(self.read_identifier()?);
            let mut schema: Option<String> = None;
            self.read_type(DOT)?;
            let allow_empty = self.settings.db_mode.allow_empty_schema_values_as_default_schema;
            let mut column_name =
                if allow_empty && self.current_token_type == DOT { None } else { Some(self.read_identifier()?) };
            if self.read_if(DOT)? {
                schema = object;
                object = column_name;
                column_name =
                    if allow_empty && self.current_token_type == DOT { None } else { Some(self.read_identifier()?) };
                if self.read_if(DOT)? {
                    self.check_database_name(&schema.clone().unwrap_or_default())?;
                    schema = object;
                    object = column_name;
                    column_name = Some(self.read_identifier()?);
                }
            }
            let (Some(_), Some(object)) = (&column_name, object) else {
                return Err(syntax_error_expected(&self.sql_command, self.token().start, "table.column"));
            };
            (schema, object, column_name)
        } else {
            let name = self.read_identifier_with_schema()?;
            (self.schema_name.clone(), name, None)
        };
        self.read_type(IS)?;
        let expression = self.read_expression()?;
        Ok(Statement::Comment { object_type, schema, name, column: column_name, expression })
    }

    /// `parseCreateView(force, orReplace)`.
    fn parse_create_view(&mut self, force: bool, or_replace: bool) -> R<Statement> {
        let if_not_exists = self.read_if_not_exists()?;
        let name = self.read_identifier_with_schema()?;
        let schema = self.schema_name.clone();
        let comment = self.read_comment_if()?;
        let columns = if self.read_if(OPEN_PAREN)? { Some(self.parse_column_list()?) } else { None };
        self.read_type(AS)?;
        let start = self.token().start;
        let select_sql: String =
            String::from_utf16_lossy(&self.sql_command.encode_utf16().skip(start).collect::<Vec<_>>());
        let query = match self.parse_query() {
            Ok(q) => Some(Box::new(q)),
            Err(e) => {
                if !force {
                    return Err(e);
                }
                while self.current_token_type != END_OF_INPUT {
                    self.read()?;
                }
                None
            }
        };
        Ok(Statement::CreateView {
            schema,
            name,
            if_not_exists,
            or_replace,
            force,
            comment,
            columns,
            query,
            select_sql,
            has_parameters: self.parameter_count > 0,
        })
    }

    /// `parseCreateMaterializedView(force, orReplace)`.
    fn parse_create_materialized_view(&mut self, force: bool, or_replace: bool) -> R<Statement> {
        self.read_name("VIEW")?;
        let if_not_exists = self.read_if_not_exists()?;
        let name = self.read_identifier_with_schema()?;
        let schema = self.schema_name.clone();
        self.read_type(AS)?;
        let start = self.token().start;
        let select_sql: String =
            String::from_utf16_lossy(&self.sql_command.encode_utf16().skip(start).collect::<Vec<_>>());
        let query = if force {
            // the SYS row of a view whose tables may be gone: the query is kept as written
            while self.current_token_type != END_OF_INPUT {
                self.read()?;
            }
            None
        } else {
            Some(Box::new(self.parse_query()?))
        };
        Ok(Statement::CreateMaterializedView { schema, name, if_not_exists, or_replace, force, query, select_sql })
    }

    /// `parseColumnList()` after the opening parenthesis.
    fn parse_column_list(&mut self) -> R<Vec<String>> {
        let mut columns: Vec<String> = Vec::new();
        if !self.read_if(CLOSE_PAREN)? {
            loop {
                let c = self.read_identifier()?;
                if columns.contains(&c) {
                    return Err(DbException::get(message::DUPLICATE_COLUMN_NAME_1, &[&c]));
                }
                columns.push(c);
                if !self.read_if_more()? {
                    break;
                }
            }
        }
        Ok(columns)
    }

    fn read_derived_column_names(&mut self) -> R<Option<Vec<String>>> {
        if self.read_if(OPEN_PAREN)? {
            let mut names = Vec::new();
            loop {
                names.push(self.read_identifier()?);
                if !self.read_if_more()? {
                    break;
                }
            }
            return Ok(Some(names));
        }
        Ok(None)
    }

    // ---------------------------------------------------------------------------------------------------
    // expressions

    fn read_expression_or_default(&mut self) -> R<Expression> {
        if self.read_if(DEFAULT)? {
            return Ok(Expression::Default);
        }
        self.read_expression()
    }

    fn read_expression_with_global_conditions(&mut self) -> R<Expression> {
        let mut r = self.read_condition()?;
        if self.read_if(AND)? {
            let c = self.read_condition()?;
            r = self.read_and(and_or(true, r, c))?;
        } else if self.read_if_name("_LOCAL_AND_GLOBAL_")? {
            return Err(DbException::unsupported("_LOCAL_AND_GLOBAL_"));
        }
        self.read_expression_part2(r)
    }

    pub(crate) fn read_expression(&mut self) -> R<Expression> {
        let c = self.read_condition()?;
        let a = self.read_and(c)?;
        self.read_expression_part2(a)
    }

    fn read_expression_part2(&mut self, r1: Expression) -> R<Expression> {
        if !self.read_if(OR)? {
            return Ok(r1);
        }
        let c = self.read_condition()?;
        let r2 = self.read_and(c)?;
        if !self.read_if(OR)? {
            return Ok(Expression::AndOr { and: false, operands: vec![r1, r2] });
        }
        let mut list = vec![r1, r2];
        loop {
            let c = self.read_condition()?;
            list.push(self.read_and(c)?);
            if !self.read_if(OR)? {
                break;
            }
        }
        Ok(Expression::AndOr { and: false, operands: list })
    }

    fn read_and(&mut self, r: Expression) -> R<Expression> {
        if !self.read_if(AND)? {
            return Ok(r);
        }
        let e2 = self.read_condition()?;
        if !self.read_if(AND)? {
            return Ok(Expression::AndOr { and: true, operands: vec![r, e2] });
        }
        let mut list = vec![r, e2];
        loop {
            list.push(self.read_condition()?);
            if !self.read_if(AND)? {
                break;
            }
        }
        Ok(Expression::AndOr { and: true, operands: list })
    }

    fn read_condition(&mut self) -> R<Expression> {
        match self.current_token_type {
            NOT => {
                self.read()?;
                return Ok(Expression::Not(self.read_condition()?.boxed()));
            }
            EXISTS => {
                self.read()?;
                self.read_type(OPEN_PAREN)?;
                let q = self.parse_query()?;
                self.read_type(CLOSE_PAREN)?;
                return Ok(Expression::Exists(Box::new(q)));
            }
            UNIQUE => {
                self.read()?;
                let nulls = self.read_nulls_distinct(NullsDistinct::Distinct)?;
                self.read_type(OPEN_PAREN)?;
                let q = self.parse_query()?;
                self.read_type(CLOSE_PAREN)?;
                return Ok(Expression::Unique(Box::new(q), nulls));
            }
            _ => {
                if self.read_if2(T::Name("INTERSECTS"), T::Type(OPEN_PAREN))? {
                    let left = self.read_concat()?;
                    self.read_type(COMMA)?;
                    let right = self.read_concat()?;
                    self.read_type(CLOSE_PAREN)?;
                    return Ok(Expression::Comparison {
                        compare_type: CompareType::SpatialIntersects,
                        left: left.boxed(),
                        right: right.boxed(),
                        when_operand: false,
                    });
                }
                if self.expected_list.is_some() {
                    self.add_multiple_expected(&[NOT, EXISTS, UNIQUE]);
                    self.add_expected("INTERSECTS");
                }
            }
        }
        let mut c = Some(self.read_concat()?);
        let mut l;
        loop {
            l = c.take().unwrap();
            let backup = self.token_index;
            let not = self.read_if(NOT)?;
            if not && self.current_token_type == NULL {
                self.set_token_index(backup);
                break;
            }
            match self.read_condition_right_hand_side(l.clone(), not, false)? {
                Some(n) => c = Some(n),
                None => break,
            }
        }
        Ok(l)
    }

    fn read_condition_right_hand_side(
        &mut self,
        r: Expression,
        not: bool,
        when_operand: bool,
    ) -> R<Option<Expression>> {
        if !not && self.read_if(IS)? {
            return Ok(Some(self.read_condition_is(r, when_operand)?));
        }
        let r = match self.current_token_type {
            BETWEEN => {
                self.read()?;
                let symmetric = self.read_if(SYMMETRIC)?;
                if !symmetric {
                    self.read_if(ASYMMETRIC)?;
                }
                let a = self.read_concat()?;
                self.read_type(AND)?;
                let b = self.read_concat()?;
                Expression::Between { expr: r.boxed(), not, when_operand, symmetric, low: a.boxed(), high: b.boxed() }
            }
            IN => {
                self.read()?;
                self.read_in_predicate(r, not, when_operand)?
            }
            LIKE => {
                self.read()?;
                self.read_like_predicate(r, LikeType::Like, not, when_operand)?
            }
            _ => {
                if self.read_if_name("ILIKE")? {
                    self.read_like_predicate(r, LikeType::Ilike, not, when_operand)?
                } else if self.read_if_name("REGEXP")? {
                    let b = self.read_concat()?;
                    self.recompile_always = true;
                    Expression::Like {
                        left: r.boxed(),
                        right: b.boxed(),
                        escape: None,
                        not,
                        when_operand,
                        like_type: LikeType::Regexp,
                    }
                } else if not {
                    if when_operand {
                        return Ok(None);
                    }
                    if self.expected_list.is_some() {
                        self.add_multiple_expected(&[BETWEEN, IN, LIKE]);
                    }
                    return Err(self.get_syntax_error());
                } else {
                    let Some(compare_type) = compare_type_of(self.current_token_type) else { return Ok(None) };
                    self.read()?;
                    self.read_comparison(r, compare_type, when_operand)?
                }
            }
        };
        Ok(Some(r))
    }

    fn read_condition_is(&mut self, left: Expression, when_operand: bool) -> R<Expression> {
        let is_not = self.read_if(NOT)?;
        Ok(match self.current_token_type {
            NULL => {
                self.read()?;
                Expression::IsNull { expr: left.boxed(), not: is_not, when_operand }
            }
            DISTINCT => {
                self.read()?;
                self.read_type(FROM)?;
                let ct = if is_not { CompareType::EqualNullSafe } else { CompareType::NotEqualNullSafe };
                self.read_comparison(left, ct, when_operand)?
            }
            TRUE | FALSE | UNKNOWN => {
                let value = match self.current_token_type {
                    TRUE => Some(true),
                    FALSE => Some(false),
                    _ => None,
                };
                self.read()?;
                Expression::BooleanTest { expr: left.boxed(), not: is_not, when_operand, value }
            }
            _ => {
                if self.read_if_name("OF")? {
                    // readTypePredicate
                    self.read_type(OPEN_PAREN)?;
                    let mut types = Vec::new();
                    loop {
                        types.push(self.parse_data_type()?);
                        if !self.read_if_more()? {
                            break;
                        }
                    }
                    return Ok(Expression::TypePredicate { expr: left.boxed(), not: is_not, when_operand, types });
                } else if self.read_if_name("JSON")? {
                    // readJsonPredicate
                    let item = if self.read_if(VALUE)? {
                        0
                    } else if self.read_if(ARRAY)? {
                        1
                    } else if self.read_if_name("OBJECT")? {
                        2
                    } else if self.read_if_name("SCALAR")? {
                        3
                    } else {
                        0
                    };
                    let mut unique = false;
                    if self.read_if2(T::Type(WITH), T::Type(UNIQUE))? {
                        self.read_if_name("KEYS")?;
                        unique = true;
                    } else if self.read_if2(T::Name("WITHOUT"), T::Type(UNIQUE))? {
                        self.read_if_name("KEYS")?;
                    }
                    return Ok(Expression::Function {
                        kind: FunctionKind::Builtin(Builtin::IsJson { not: is_not, unique, item, when_operand }),
                        args: vec![left],
                    });
                }
                if self.expected_list.is_some() {
                    self.add_multiple_expected(&[NULL, DISTINCT, TRUE, FALSE, UNKNOWN]);
                }
                return Err(self.get_syntax_error());
            }
        })
    }

    fn read_in_predicate(&mut self, left: Expression, not: bool, when_operand: bool) -> R<Expression> {
        self.read_type(OPEN_PAREN)?;
        if !when_operand && self.settings.db_mode.allow_empty_in_predicate && self.read_if(CLOSE_PAREN)? {
            return Ok(Expression::boolean(not));
        }
        let mut values = Vec::new();
        if self.is_query() {
            let q = self.parse_query()?;
            if !self.read_if_more()? {
                return Ok(Expression::InQuery {
                    left: left.boxed(),
                    not,
                    when_operand,
                    query: Box::new(q),
                    all: false,
                    compare_type: CompareType::Equal,
                });
            }
            values.push(Expression::Subquery(Box::new(q)));
        }
        loop {
            values.push(self.read_expression()?);
            if !self.read_if_more()? {
                break;
            }
        }
        Ok(Expression::In { left: left.boxed(), not, when_operand, values })
    }

    fn read_like_predicate(
        &mut self,
        left: Expression,
        like_type: LikeType,
        not: bool,
        when_operand: bool,
    ) -> R<Expression> {
        let right = self.read_concat()?;
        let escape = if self.read_if_name("ESCAPE")? { Some(self.read_concat()?.boxed()) } else { None };
        self.recompile_always = true;
        Ok(Expression::Like { left: left.boxed(), right: right.boxed(), escape, not, when_operand, like_type })
    }

    fn read_comparison(&mut self, left: Expression, compare_type: CompareType, when_operand: bool) -> R<Expression> {
        if self.read_if2(T::Type(ALL), T::Type(OPEN_PAREN))? {
            if self.is_query() {
                let q = self.parse_query()?;
                self.read_type(CLOSE_PAREN)?;
                return Ok(Expression::InQuery {
                    left: left.boxed(),
                    not: false,
                    when_operand,
                    query: Box::new(q),
                    all: true,
                    compare_type,
                });
            }
            let right = self.read_expression()?;
            self.read_type(CLOSE_PAREN)?;
            return Ok(Expression::InArray {
                left: left.boxed(),
                when_operand,
                right: right.boxed(),
                all: true,
                compare_type,
            });
        } else if self.read_if2(T::Type(ANY), T::Type(OPEN_PAREN))?
            || self.read_if2(T::Type(SOME), T::Type(OPEN_PAREN))?
        {
            if self.is_query() {
                let q = self.parse_query()?;
                self.read_type(CLOSE_PAREN)?;
                return Ok(Expression::InQuery {
                    left: left.boxed(),
                    not: false,
                    when_operand,
                    query: Box::new(q),
                    all: false,
                    compare_type,
                });
            }
            let right = self.read_expression()?;
            self.read_type(CLOSE_PAREN)?;
            return Ok(Expression::InArray {
                left: left.boxed(),
                when_operand,
                right: right.boxed(),
                all: false,
                compare_type,
            });
        }
        let right = self.read_concat()?;
        Ok(Expression::Comparison { compare_type, left: left.boxed(), right: right.boxed(), when_operand })
    }

    fn read_concat(&mut self) -> R<Expression> {
        let mut op1 = self.read_sum()?;
        loop {
            match self.current_token_type {
                CONCATENATION => {
                    self.read()?;
                    let op2 = self.read_sum()?;
                    if self.read_if(CONCATENATION)? {
                        let mut list = vec![op1, op2];
                        loop {
                            list.push(self.read_sum()?);
                            if !self.read_if(CONCATENATION)? {
                                break;
                            }
                        }
                        op1 = Expression::Concatenation(list);
                    } else {
                        op1 = Expression::Concatenation(vec![op1, op2]);
                    }
                }
                // readTildeCondition (PostgreSQL compatibility)
                TILDE | NOT_TILDE => {
                    let not = self.current_token_type == NOT_TILDE;
                    self.read()?;
                    if self.read_if(ASTERISK)? {
                        let ti = TypeInfo::get(vt::VARCHAR_IGNORECASE, -1, -1, None);
                        op1 = Expression::Cast {
                            expr: op1.boxed(),
                            to: Box::new(TypeDef { type_info: ti, domain: None }),
                        };
                    }
                    let right = self.read_sum()?;
                    op1 = Expression::Like {
                        left: op1.boxed(),
                        right: right.boxed(),
                        escape: None,
                        not,
                        when_operand: false,
                        like_type: LikeType::Regexp,
                    };
                }
                _ => {
                    self.add_expected_type(CONCATENATION);
                    return Ok(op1);
                }
            }
        }
    }

    fn read_sum(&mut self) -> R<Expression> {
        let mut r = self.read_factor()?;
        loop {
            if self.read_if(PLUS_SIGN)? {
                let f = self.read_factor()?;
                r = Expression::BinaryOperation { op: BinaryOp::Plus, left: r.boxed(), right: f.boxed() };
            } else if self.read_if(MINUS_SIGN)? {
                let f = self.read_factor()?;
                r = Expression::BinaryOperation { op: BinaryOp::Minus, left: r.boxed(), right: f.boxed() };
            } else {
                return Ok(r);
            }
        }
    }

    fn read_factor(&mut self) -> R<Expression> {
        let mut r = self.read_term()?;
        loop {
            if self.read_if(ASTERISK)? {
                let t = self.read_term()?;
                r = Expression::BinaryOperation { op: BinaryOp::Multiply, left: r.boxed(), right: t.boxed() };
            } else if self.read_if(SLASH)? {
                let t = self.read_term()?;
                r = Expression::BinaryOperation { op: BinaryOp::Divide, left: r.boxed(), right: t.boxed() };
            } else if self.read_if(PERCENT)? {
                let t = self.read_term()?;
                r = Expression::Function { kind: FunctionKind::Mod, args: vec![r, t] };
            } else {
                return Ok(r);
            }
        }
    }

    fn read_term(&mut self) -> R<Expression> {
        let mut r = if self.current_token_type == IDENTIFIER {
            self.read_term_with_identifier()?
        } else {
            self.read_term_without_identifier()?
        };
        loop {
            if self.read_if(OPEN_BRACKET)? {
                let arg = self.read_expression()?;
                self.read_type(CLOSE_BRACKET)?;
                r = Expression::ArrayElement(r.boxed(), arg.boxed());
                continue;
            }
            if self.read_if(DOT)? {
                r = Expression::Field(r.boxed(), self.read_identifier()?);
                continue;
            }
            if self.read_if(COLON_COLON)? {
                let t = self.parse_column_with_type()?;
                r = Expression::Cast { expr: r.boxed(), to: Box::new(t) };
                continue;
            }
            if let Some(ti) = self.read_interval_qualifier()? {
                r = Expression::Cast { expr: r.boxed(), to: Box::new(TypeDef { type_info: ti, domain: None }) };
                continue;
            }
            let index = self.token_index;
            if self.read_if_name("AT")? {
                if self.read_if2(T::Name("TIME"), T::Name("ZONE"))? {
                    let zone = self.read_expression()?;
                    r = Expression::Function { kind: FunctionKind::Builtin(Builtin::AtTimeZone), args: vec![r, zone] };
                    continue;
                } else if self.read_if_name("LOCAL")? {
                    r = Expression::Function { kind: FunctionKind::Builtin(Builtin::AtLocal), args: vec![r] };
                    continue;
                }
                self.set_token_index(index);
            } else if self.read_if_name("FORMAT")? {
                if self.read_if_name("JSON")? {
                    // a FORMAT JSON of a FORMAT JSON is the inner one
                    if !matches!(&r, Expression::Function { kind: FunctionKind::Builtin(Builtin::FormatJson), .. }) {
                        r = Expression::Function { kind: FunctionKind::Builtin(Builtin::FormatJson), args: vec![r] };
                    }
                    continue;
                }
                self.set_token_index(index);
            }
            break;
        }
        Ok(r)
    }

    fn read_term_without_identifier(&mut self) -> R<Expression> {
        Ok(match self.current_token_type {
            VALUE if self.parse_domain_constraint => {
                self.read()?;
                Expression::DomainValue
            }
            AT => {
                self.read()?;
                let r = Expression::Variable(self.read_identifier()?);
                if self.read_if(COLON_EQ)? {
                    Expression::SetFunction(Box::new(r), Box::new(self.read_expression()?))
                } else {
                    r
                }
            }
            PARAMETER => self.read_parameter()?,
            TABLE | SELECT | WITH => Expression::Subquery(Box::new(self.parse_query()?)),
            MINUS_SIGN => {
                self.read()?;
                if self.current_token_type == LITERAL {
                    let mut v = negate(&self.literal_value())?;
                    match &v {
                        Value::Bigint(x) if *x == i32::MIN as i64 => v = Value::Integer(i32::MIN),
                        Value::Numeric { unscaled, scale } => {
                            let bd = BigDecimal::from_unscaled_bytes(unscaled, *scale);
                            if bd.to_i128() == Some(i64::MIN as i128) && bd.scale == 0 {
                                v = Value::Bigint(i64::MIN);
                            }
                        }
                        _ => {}
                    }
                    self.read()?;
                    Expression::Value(v)
                } else {
                    Expression::Negate(self.read_term()?.boxed())
                }
            }
            PLUS_SIGN => {
                self.read()?;
                self.read_term()?
            }
            OPEN_PAREN => {
                self.read()?;
                if self.read_if(CLOSE_PAREN)? {
                    Expression::Value(Value::Row(Vec::new()))
                } else if self.is_query() {
                    let q = self.parse_query()?;
                    self.read_type(CLOSE_PAREN)?;
                    Expression::Subquery(Box::new(q))
                } else {
                    let r = self.read_expression()?;
                    if self.read_if_more()? {
                        let mut list = vec![r];
                        loop {
                            list.push(self.read_expression()?);
                            if !self.read_if_more()? {
                                break;
                            }
                        }
                        Expression::List { items: list, array: false }
                    } else {
                        if let Expression::BinaryOperation { op: BinaryOp::Minus, left, right } = &r {
                            if let Some(ti) = self.read_interval_qualifier()? {
                                // BinaryOperation.setForcedType
                                return Ok(Expression::ForcedMinus {
                                    left: left.clone(),
                                    right: right.clone(),
                                    forced: ti,
                                });
                            }
                        }
                        r
                    }
                }
            }
            ARRAY => {
                self.read()?;
                if self.read_if(OPEN_BRACKET)? {
                    if self.read_if(CLOSE_BRACKET)? {
                        Expression::Value(Value::Array(Vec::new()))
                    } else {
                        let mut list = Vec::new();
                        loop {
                            list.push(self.read_expression()?);
                            if !self.read_if(COMMA)? {
                                break;
                            }
                        }
                        self.read_type(CLOSE_BRACKET)?;
                        Expression::List { items: list, array: true }
                    }
                } else {
                    self.read_type(OPEN_PAREN)?;
                    let q = self.parse_query()?;
                    self.read_type(CLOSE_PAREN)?;
                    Expression::ArrayQuery(Box::new(q))
                }
            }
            INTERVAL => {
                self.read()?;
                self.read_interval()?
            }
            ROW => {
                if self.read_if2(T::Type(ROW), T::Type(OPEN_PAREN))? {
                    if self.read_if(CLOSE_PAREN)? {
                        Expression::Value(Value::Row(Vec::new()))
                    } else {
                        let mut list = Vec::new();
                        loop {
                            list.push(self.read_expression()?);
                            if !self.read_if_more()? {
                                break;
                            }
                        }
                        Expression::List { items: list, array: false }
                    }
                } else {
                    self.read_term_with_identifier()?
                }
            }
            TRUE => {
                self.read()?;
                Expression::boolean(true)
            }
            FALSE => {
                self.read()?;
                Expression::boolean(false)
            }
            UNKNOWN => {
                self.read()?;
                Expression::TypedValue(Value::Null, TypeInfo::BOOLEAN)
            }
            ROWNUM => {
                self.read()?;
                if self.read_if(OPEN_PAREN)? {
                    self.read_type(CLOSE_PAREN)?;
                }
                Expression::Rownum
            }
            NULL => {
                self.read()?;
                Expression::Value(Value::Null)
            }
            _ROWID_ => {
                self.read()?;
                Expression::Column(ExpressionColumn { schema: None, table: None, column: None, quoted: false })
            }
            LITERAL => {
                let v = self.literal_value();
                self.read()?;
                Expression::Value(v)
            }
            VALUES if self.settings.db_mode.on_duplicate_key_update && self.in_on_duplicate => {
                // Parser.readOnDuplicateKeyValues
                self.read()?;
                self.read_type(OPEN_PAREN)?;
                let column = self.read_identifier()?;
                self.read_type(CLOSE_PAREN)?;
                Expression::OnDuplicateValues(column)
            }
            VALUES => Expression::Subquery(Box::new(self.parse_query()?)),
            CASE => {
                self.read()?;
                self.read_case()?
            }
            CAST => {
                self.read()?;
                self.read_type(OPEN_PAREN)?;
                let arg = self.read_expression()?;
                self.read_type(AS)?;
                let t = self.parse_column_with_type()?;
                if self.read_if_name("FORMAT")? {
                    let format = self.read_expression()?;
                    self.read_type(CLOSE_PAREN)?;
                    return Ok(Expression::CastFormat { expr: arg.boxed(), to: Box::new(t), format: format.boxed() });
                }
                self.read_type(CLOSE_PAREN)?;
                Expression::Cast { expr: arg.boxed(), to: Box::new(t) }
            }
            CURRENT_CATALOG => self.read_current_general(GeneralValue::CurrentCatalog)?,
            CURRENT_DATE => {
                self.read()?;
                let p = self.read_if(OPEN_PAREN)?;
                self.read_current_date_time(DateTimeFunction::CurrentDate, p)?
            }
            CURRENT_PATH => self.read_current_general(GeneralValue::CurrentPath)?,
            CURRENT_ROLE => self.read_current_general(GeneralValue::CurrentRole)?,
            CURRENT_SCHEMA => self.read_current_general(GeneralValue::CurrentSchema)?,
            CURRENT_TIME => {
                self.read()?;
                let p = self.read_if(OPEN_PAREN)?;
                self.read_current_date_time(DateTimeFunction::CurrentTime, p)?
            }
            CURRENT_TIMESTAMP => {
                self.read()?;
                let p = self.read_if(OPEN_PAREN)?;
                self.read_current_date_time(DateTimeFunction::CurrentTimestamp, p)?
            }
            CURRENT_USER | USER => self.read_current_general(GeneralValue::CurrentUser)?,
            SESSION_USER => self.read_current_general(GeneralValue::SessionUser)?,
            SYSTEM_USER => self.read_current_general(GeneralValue::SystemUser)?,
            ANY | SOME => {
                self.read()?;
                self.read_type(OPEN_PAREN)?;
                self.read_aggregate(AggregateType::Any)?
            }
            DAY | HOUR | MINUTE | MONTH | SECOND | YEAR => {
                // readKeywordCompatibilityFunctionOrColumn
                let non_keyword = self.settings.non_keywords.contains(&self.current_token_type);
                let name = self.current_token.clone().unwrap_or_default();
                self.read()?;
                if self.read_if(OPEN_PAREN)? {
                    return self.read_function(None, &name);
                } else if non_keyword {
                    if self.read_if(DOT)? {
                        self.read_term_object_dot(name)?
                    } else {
                        Expression::Column(ExpressionColumn {
                            schema: None,
                            table: None,
                            column: Some(name),
                            quoted: false,
                        })
                    }
                } else {
                    return Err(self.get_syntax_error());
                }
            }
            LEFT | RIGHT => {
                let kind =
                    FunctionKind::Builtin(if self.current_token_type == LEFT { Builtin::Left } else { Builtin::Right });
                match self.read_column_if_not_function()? {
                    Some(r) => r,
                    None => {
                        let a = self.read_expression()?;
                        let b = self.read_last_argument()?;
                        Expression::Function { kind, args: vec![a, b] }
                    }
                }
            }
            LOCALTIME => {
                self.read()?;
                let p = self.read_if(OPEN_PAREN)?;
                self.read_current_date_time(DateTimeFunction::LocalTime, p)?
            }
            LOCALTIMESTAMP => {
                self.read()?;
                let p = self.read_if(OPEN_PAREN)?;
                self.read_current_date_time(DateTimeFunction::LocalTimestamp, p)?
            }
            SET => match self.read_column_if_not_function()? {
                Some(r) => r,
                None => {
                    let a = self.read_expression()?;
                    let b = self.read_last_argument()?;
                    Expression::SetFunction(Box::new(a), Box::new(b))
                }
            },
            _ => {
                if !self.is_identifier() {
                    return Err(self.get_syntax_error());
                }
                self.read_term_with_identifier()?
            }
        })
    }

    fn read_column_if_not_function(&mut self) -> R<Option<Expression>> {
        let non_keyword = self.settings.non_keywords.contains(&self.current_token_type);
        let name = self.current_token.clone().unwrap_or_default();
        self.read()?;
        if self.read_if(OPEN_PAREN)? {
            return Ok(None);
        } else if non_keyword {
            return Ok(Some(if self.read_if(DOT)? {
                self.read_term_object_dot(name)?
            } else {
                Expression::Column(ExpressionColumn { schema: None, table: None, column: Some(name), quoted: false })
            }));
        }
        Err(self.get_syntax_error())
    }

    fn read_current_general(&mut self, spec: GeneralValue) -> R<Expression> {
        self.read()?;
        if self.read_if(OPEN_PAREN)? {
            self.read_type(CLOSE_PAREN)?;
        }
        Ok(Expression::CurrentGeneral(spec))
    }

    fn read_current_date_time(&mut self, function: DateTimeFunction, has_paren: bool) -> R<Expression> {
        let mut scale = -1;
        if has_paren {
            if function != DateTimeFunction::CurrentDate && self.current_token_type != CLOSE_PAREN {
                scale = self.read_int()?;
                if !(0..=9).contains(&scale) {
                    return Err(DbException::get(message::INVALID_VALUE_SCALE, &[&scale.to_string(), "0", "9"]));
                }
            }
            self.read_type(CLOSE_PAREN)?;
        }
        if self.settings.allow_builtin_alias_override {
            // the function alias of that name in the current schema stands in for the keyword
            // (`CurrentDateTimeValueFunction.getName`), given the scale as its argument
            let name = match function {
                DateTimeFunction::CurrentDate => "CURRENT_DATE",
                DateTimeFunction::CurrentTime => "CURRENT_TIME",
                DateTimeFunction::LocalTime => "LOCALTIME",
                DateTimeFunction::CurrentTimestamp => "CURRENT_TIMESTAMP",
                DateTimeFunction::LocalTimestamp => "LOCALTIMESTAMP",
                DateTimeFunction::SysDate | DateTimeFunction::SysTimestamp => "",
            };
            if let Some(alias) = self.find_function_alias(Some(&self.settings.current_schema.clone()), name) {
                let args = if scale >= 0 { vec![Expression::Value(Value::Integer(scale))] } else { Vec::new() };
                return java_function(&alias, args);
            }
        }
        Ok(Expression::CurrentDateTime { function, scale })
    }

    fn read_term_with_identifier(&mut self) -> R<Expression> {
        let name = self.current_token.clone().unwrap_or_default();
        let quoted = self.token().is_quoted();
        self.read()?;
        if self.read_if(OPEN_PAREN)? {
            self.read_function(None, &name)
        } else if self.read_if(DOT)? {
            self.read_term_object_dot(name)
        } else if quoted {
            Ok(Expression::Column(ExpressionColumn { schema: None, table: None, column: Some(name), quoted: true }))
        } else {
            self.read_term_with_identifier_name(name, quoted)
        }
    }

    /// `parseDB2SpecialRegisters`: `CURRENT TIMESTAMP [WITH TIME ZONE]`, `CURRENT TIME`, `CURRENT DATE`; any other
    /// `CURRENT` is a column.
    fn parse_db2_special_registers(&mut self, name: String) -> R<Expression> {
        if self.read_if_name_compat("TIMESTAMP")? {
            if self.read_if_seq(&[T::Type(WITH), T::Name("TIME"), T::Name("ZONE")])? {
                let p = self.read_if(OPEN_PAREN)?;
                return self.read_current_date_time(DateTimeFunction::CurrentTimestamp, p);
            }
            let p = self.read_if(OPEN_PAREN)?;
            return self.read_current_date_time(DateTimeFunction::LocalTimestamp, p);
        } else if self.read_if_name_compat("TIME")? {
            return self.read_current_date_time(DateTimeFunction::LocalTime, false);
        } else if self.read_if_name_compat("DATE")? {
            return self.read_current_date_time(DateTimeFunction::CurrentDate, false);
        }
        Ok(Expression::Column(ExpressionColumn { schema: None, table: None, column: Some(name), quoted: false }))
    }

    fn read_term_with_identifier_name(&mut self, name: String, quoted: bool) -> R<Expression> {
        let first = name.chars().next().unwrap_or(' ').to_ascii_uppercase();
        let is_varchar_literal = matches!(&self.token().kind, TokenKind::Literal(Literal::CharacterString { .. }));
        match first {
            'C' if self.equals_token("CURRENT", &name) => {
                if self.read_if2(T::Type(VALUE), T::Type(FOR))? {
                    let (schema, seq) = self.read_sequence_name()?;
                    return Ok(Expression::SequenceValue { schema, name: seq, current: true });
                }
                if self.settings.db_mode.mode_enum == crate::engine::mode::ModeEnum::Db2 {
                    return self.parse_db2_special_registers(name);
                }
            }
            'D' if is_varchar_literal && (self.equals_token("DATE", &name) || self.equals_token("D", &name)) => {
                let date = self.literal_value().get_string().unwrap_or_default();
                self.read()?;
                return Ok(Expression::Value(crate::util::date_time::parse_date(&date)?));
            }
            'E' if is_varchar_literal && self.equals_token("E", &name) => {
                let text = self.literal_value().get_string().unwrap_or_default().replace("\\\\", "\\");
                self.read()?;
                return Ok(Expression::Value(Value::Varchar(text)));
            }
            'G' if self.current_token_type == LITERAL && self.equals_token("GEOMETRY", &name) => {
                let g = TypeInfo::get(vt::GEOMETRY, -1, -1, None);
                let v = match self.literal_value() {
                    // ValueGeometry.get(String) / getFromEWKB(bytes)
                    v @ (Value::Varchar(_) | Value::Varbinary(_)) => {
                        Some(crate::value::ops::convert_to(&v, &g, crate::value::ops::Conversion::Convert, None)?)
                    }
                    _ => None,
                };
                if let Some(v) = v {
                    self.read()?;
                    return Ok(Expression::Value(v));
                }
            }
            'J' if self.current_token_type == LITERAL && self.equals_token("JSON", &name) => {
                let v = match self.literal_value() {
                    Value::Varchar(s) => Some(crate::value::ops::json_from_text(&s)?),
                    Value::Varbinary(b) => Some(crate::value::ops::json_from_bytes(&b)?),
                    _ => None,
                };
                if let Some(v) = v {
                    self.read()?;
                    return Ok(Expression::Value(v));
                }
            }
            'N' if self.equals_token("NEXT", &name) => {
                if self.read_if2(T::Type(VALUE), T::Type(FOR))? {
                    let (schema, seq) = self.read_sequence_name()?;
                    return Ok(Expression::SequenceValue { schema, name: seq, current: false });
                }
            }
            'T' => {
                use crate::util::date_time::{parse_time, parse_timestamp_value};
                let is_time = self.equals_token("TIME", &name);
                if is_time || self.equals_token("TIMESTAMP", &name) {
                    if self.read_if_seq(&[T::Type(WITH), T::Name("TIME"), T::Name("ZONE")])? {
                        if !matches!(&self.token().kind, TokenKind::Literal(Literal::CharacterString { .. })) {
                            return Err(self.get_syntax_error());
                        }
                        let text = self.literal_value().get_string().unwrap_or_default();
                        self.read()?;
                        let v = if is_time { parse_time(&text, true)? } else { parse_timestamp_value(&text, true)? };
                        return Ok(Expression::Value(v));
                    }
                    let without = self.read_if_seq(&[T::Name("WITHOUT"), T::Name("TIME"), T::Name("ZONE")])?;
                    let lit = matches!(&self.token().kind, TokenKind::Literal(Literal::CharacterString { .. }));
                    if lit {
                        let text = self.literal_value().get_string().unwrap_or_default();
                        self.read()?;
                        let v = if is_time { parse_time(&text, false)? } else { parse_timestamp_value(&text, false)? };
                        return Ok(Expression::Value(v));
                    } else if without {
                        return Err(self.get_syntax_error());
                    }
                } else if is_varchar_literal && (self.equals_token("T", &name) || self.equals_token("TS", &name)) {
                    let text = self.literal_value().get_string().unwrap_or_default();
                    let v = if self.equals_token("T", &name) {
                        parse_time(&text, false)?
                    } else {
                        parse_timestamp_value(&text, false)?
                    };
                    self.read()?;
                    return Ok(Expression::Value(v));
                }
            }
            'U' if is_varchar_literal && self.equals_token("UUID", &name) => {
                let text = self.literal_value().get_string().unwrap_or_default();
                self.read()?;
                return Ok(Expression::Value(crate::value::ops::uuid_from_string(&text)?));
            }
            _ => {}
        }
        Ok(Expression::Column(ExpressionColumn { schema: None, table: None, column: Some(name), quoted }))
    }

    fn read_sequence_name(&mut self) -> R<(Option<String>, String)> {
        let name = self.read_identifier_with_schema()?;
        Ok((self.schema_name.clone(), name))
    }

    fn read_term_object_dot(&mut self, object_name: String) -> R<Expression> {
        if let Some(e) = self.read_if_wildcard_rowid(None, Some(object_name.clone()))? {
            return Ok(e);
        }
        let name = self.read_identifier()?;
        if self.read_if(OPEN_PAREN)? {
            return self.read_function(Some(object_name), &name);
        } else if self.read_if(DOT)? {
            let mut schema = object_name;
            let mut object_name = name;
            if let Some(e) = self.read_if_wildcard_rowid(Some(schema.clone()), Some(object_name.clone()))? {
                return Ok(e);
            }
            let mut name = self.read_identifier()?;
            if self.read_if(OPEN_PAREN)? {
                self.check_database_name(&schema)?;
                return self.read_function(Some(object_name), &name);
            } else if self.read_if(DOT)? {
                self.check_database_name(&schema)?;
                schema = object_name;
                object_name = name;
                if let Some(e) = self.read_if_wildcard_rowid(Some(schema.clone()), Some(object_name.clone()))? {
                    return Ok(e);
                }
                name = self.read_identifier()?;
            }
            return Ok(Expression::Column(ExpressionColumn {
                schema: Some(schema),
                table: Some(object_name),
                column: Some(name),
                quoted: false,
            }));
        }
        Ok(Expression::Column(ExpressionColumn {
            schema: None,
            table: Some(object_name),
            column: Some(name),
            quoted: false,
        }))
    }

    fn read_if_wildcard_rowid(&mut self, schema: Option<String>, object: Option<String>) -> R<Option<Expression>> {
        if self.read_if(ASTERISK)? {
            return Ok(Some(self.parse_wildcard(schema, object)?));
        }
        if self.read_if(_ROWID_)? {
            return Ok(Some(Expression::Column(ExpressionColumn {
                schema,
                table: object,
                column: None,
                quoted: false,
            })));
        }
        Ok(None)
    }

    fn read_single_argument(&mut self) -> R<Expression> {
        let a = self.read_expression()?;
        self.read_type(CLOSE_PAREN)?;
        Ok(a)
    }

    fn read_next_argument(&mut self) -> R<Expression> {
        self.read_type(COMMA)?;
        self.read_expression()
    }

    fn read_last_argument(&mut self) -> R<Expression> {
        self.read_type(COMMA)?;
        let a = self.read_expression()?;
        self.read_type(CLOSE_PAREN)?;
        Ok(a)
    }

    fn read_if_argument(&mut self) -> R<Option<Expression>> {
        let a = if self.read_if(COMMA)? { Some(self.read_expression()?) } else { None };
        self.read_type(CLOSE_PAREN)?;
        Ok(a)
    }

    fn read_if_single_argument(&mut self) -> R<Option<Expression>> {
        if self.read_if(CLOSE_PAREN)? {
            return Ok(None);
        }
        let a = self.read_expression()?;
        self.read_type(CLOSE_PAREN)?;
        Ok(Some(a))
    }

    /// `readFunction(schema, name)`.
    fn read_function(&mut self, schema: Option<String>, name: &str) -> R<Expression> {
        let upper = crate::util::string_utils::to_upper_english(name);
        if let Some(schema) = schema {
            // readFunctionWithSchema(database.getSchema(schema), ...)
            self.check_schema_exists(&schema)?;
            if let Some(e) = self.read_user_defined_function_if(Some(&schema), name)? {
                return Ok(e);
            }
            return Err(DbException::get(message::FUNCTION_NOT_FOUND_1, &[name]));
        }
        let allow_override = self.settings.allow_builtin_alias_override;
        if allow_override {
            if let Some(e) = self.read_user_defined_function_if(None, name)? {
                return Ok(e);
            }
        }
        if let Some(agg) = AggregateType::by_name(&upper) {
            return self.read_aggregate_named(agg, &upper);
        }
        let e = match upper.as_str() {
            "LOWER" | "LCASE" => {
                Expression::Function { kind: FunctionKind::Lower, args: vec![self.read_single_argument()?] }
            }
            "UPPER" | "UCASE" => {
                Expression::Function { kind: FunctionKind::Upper, args: vec![self.read_single_argument()?] }
            }
            "REPLACE" => {
                let a = self.read_expression()?;
                let b = self.read_next_argument()?;
                let mut args = vec![a, b];
                if let Some(c) = self.read_if_argument()? {
                    args.push(c);
                }
                let oracle = self.settings.db_mode.mode_enum == crate::engine::mode::ModeEnum::Oracle;
                Expression::Function { kind: FunctionKind::Builtin(Builtin::Replace { oracle }), args }
            }
            "SUBSTRING" | "SUBSTR" => {
                // readSubstringFunction
                let mut args = vec![self.read_expression()?];
                if self.read_if(FROM)? {
                    args.push(self.read_expression()?);
                    if self.read_if(FOR)? {
                        args.push(self.read_expression()?);
                    }
                } else if self.read_if(FOR)? {
                    args.push(Expression::Value(Value::Integer(1)));
                    args.push(self.read_expression()?);
                } else {
                    self.read_type(COMMA)?;
                    args.push(self.read_expression()?);
                    if self.read_if(COMMA)? {
                        args.push(self.read_expression()?);
                    }
                }
                self.read_type(CLOSE_PAREN)?;
                let empty_null = self.settings.db_mode.treat_empty_strings_as_null;
                Expression::Function { kind: FunctionKind::Builtin(Builtin::Substring { empty_null }), args }
            }
            "CONCAT" | "CONCAT_WS" => {
                let kind = if upper == "CONCAT" { FunctionKind::Concat } else { FunctionKind::ConcatWs };
                let mut args = vec![self.read_expression()?, self.read_next_argument()?];
                if kind == FunctionKind::ConcatWs {
                    args.push(self.read_next_argument()?);
                }
                while self.read_if_more()? {
                    args.push(self.read_expression()?);
                }
                Expression::Function { kind, args }
            }
            "COALESCE" | "NVL" => {
                let mut args = vec![self.read_expression()?];
                while self.read_if_more()? {
                    args.push(self.read_expression()?);
                }
                Expression::Function { kind: FunctionKind::Coalesce, args }
            }
            "IFNULL" => {
                let a = self.read_expression()?;
                let b = self.read_last_argument()?;
                Expression::Function { kind: FunctionKind::Coalesce, args: vec![a, b] }
            }
            "NULLIF" => {
                let a = self.read_expression()?;
                let b = self.read_last_argument()?;
                Expression::Function { kind: FunctionKind::NullIf, args: vec![a, b] }
            }
            "CHAR_LENGTH" | "CHARACTER_LENGTH" | "LENGTH" => {
                let a = self.read_if_single_argument()?;
                Expression::Function { kind: FunctionKind::CharLength, args: a.into_iter().collect() }
            }
            "ABS" => Expression::Function { kind: FunctionKind::Abs, args: vec![self.read_single_argument()?] },
            "ROUND" | "TRUNC" => {
                let mode = if upper == "ROUND" { 0 } else { 1 };
                let mut args = vec![self.read_expression()?];
                if let Some(b) = self.read_if_argument()? {
                    args.push(b);
                }
                Expression::Function {
                    kind: FunctionKind::Round { mode, value_type: -1, precision: -1, scale: -1 },
                    args,
                }
            }
            "FLOOR" | "CEIL" | "CEILING" => {
                let mode = if upper == "FLOOR" { 2 } else { 3 };
                Expression::Function {
                    kind: FunctionKind::Round { mode, value_type: -1, precision: -1, scale: -1 },
                    args: vec![self.read_single_argument()?],
                }
            }
            "MOD" => {
                let a = self.read_expression()?;
                let b = self.read_last_argument()?;
                Expression::Function { kind: FunctionKind::Mod, args: vec![a, b] }
            }
            "RANDOM_UUID" | "UUID" => {
                self.read_type(CLOSE_PAREN)?;
                Expression::Function { kind: FunctionKind::RandomUuid, args: Vec::new() }
            }
            "DATABASE" => {
                self.read_type(CLOSE_PAREN)?;
                Expression::CurrentGeneral(GeneralValue::CurrentCatalog)
            }
            "SCHEMA" => {
                self.read_type(CLOSE_PAREN)?;
                Expression::CurrentGeneral(GeneralValue::CurrentSchema)
            }
            "EXTRACT" => {
                let field = self.read_date_time_field()?;
                self.read_type(FROM)?;
                let a = self.read_single_argument()?;
                Expression::Function { kind: FunctionKind::DateTime(DtFunction::Extract, field), args: vec![a] }
            }
            "DATE_TRUNC" => {
                let field = self.read_date_time_field()?;
                let a = self.read_last_argument()?;
                Expression::Function { kind: FunctionKind::DateTime(DtFunction::DateTrunc, field), args: vec![a] }
            }
            "DATEADD" | "TIMESTAMPADD" | "DATEDIFF" | "TIMESTAMPDIFF" => {
                let f = if upper.ends_with("ADD") { DtFunction::DateAdd } else { DtFunction::DateDiff };
                let field = self.read_date_time_field()?;
                let a = self.read_next_argument()?;
                let b = self.read_last_argument()?;
                Expression::Function { kind: FunctionKind::DateTime(f, field), args: vec![a, b] }
            }
            "LAST_DAY" => {
                let a = self.read_single_argument()?;
                Expression::Function { kind: FunctionKind::DateTime(DtFunction::LastDay, -1), args: vec![a] }
            }
            "DAYNAME" | "MONTHNAME" => {
                let a = self.read_single_argument()?;
                Expression::Function { kind: FunctionKind::DayMonthName { month: upper == "MONTHNAME" }, args: vec![a] }
            }
            // readCompatibilityFunction: EXTRACT
            "DAY" | "DAY_OF_MONTH" | "DAYOFMONTH" | "DAY_OF_WEEK" | "DAYOFWEEK" | "DAY_OF_YEAR" | "DAYOFYEAR"
            | "HOUR" | "ISO_DAY_OF_WEEK" | "ISO_WEEK" | "ISO_YEAR" | "MINUTE" | "MONTH" | "QUARTER" | "SECOND"
            | "WEEK" | "YEAR" => {
                use crate::expression::date_time_fn as f;
                let field = match upper.as_str() {
                    "DAY" | "DAY_OF_MONTH" | "DAYOFMONTH" => f::DAY,
                    "DAY_OF_WEEK" | "DAYOFWEEK" => f::DAY_OF_WEEK,
                    "DAY_OF_YEAR" | "DAYOFYEAR" => f::DAY_OF_YEAR,
                    "HOUR" => f::HOUR,
                    "ISO_DAY_OF_WEEK" => f::ISO_DAY_OF_WEEK,
                    "ISO_WEEK" => f::ISO_WEEK,
                    "ISO_YEAR" => f::ISO_WEEK_YEAR,
                    "MINUTE" => f::MINUTE,
                    "MONTH" => f::MONTH,
                    "QUARTER" => f::QUARTER,
                    "SECOND" => f::SECOND,
                    "WEEK" => f::WEEK,
                    _ => f::YEAR,
                };
                let a = self.read_single_argument()?;
                Expression::Function { kind: FunctionKind::DateTime(DtFunction::Extract, field), args: vec![a] }
            }
            "ARRAY_APPEND" | "ARRAY_CAT" => {
                let a = self.read_expression()?;
                let b = self.read_last_argument()?;
                Expression::Concatenation(vec![a, b])
            }
            "ARRAY_GET" => {
                let a = self.read_expression()?;
                let b = self.read_last_argument()?;
                Expression::ArrayElement(a.boxed(), b.boxed())
            }
            "CARDINALITY" | "ARRAY_LENGTH" => {
                Expression::Function { kind: FunctionKind::Cardinality, args: vec![self.read_single_argument()?] }
            }
            "ARRAY_MAX_CARDINALITY" => Expression::Function {
                kind: FunctionKind::ArrayMaxCardinality(-1),
                args: vec![self.read_single_argument()?],
            },
            "TRIM_ARRAY" | "ARRAY_CONTAINS" => {
                let kind = if upper == "TRIM_ARRAY" { FunctionKind::TrimArray } else { FunctionKind::ArrayContains };
                let a = self.read_expression()?;
                let b = self.read_last_argument()?;
                Expression::Function { kind, args: vec![a, b] }
            }
            "ARRAY_SLICE" => {
                let a = self.read_expression()?;
                let b = self.read_next_argument()?;
                let c = self.read_last_argument()?;
                Expression::Function { kind: FunctionKind::ArraySlice, args: vec![a, b, c] }
            }
            "NOW" => self.read_current_date_time(DateTimeFunction::LocalTimestamp, true)?,
            "CURDATE" => self.read_current_date_time(DateTimeFunction::CurrentDate, true)?,
            "CURTIME" => self.read_current_date_time(DateTimeFunction::LocalTime, true)?,
            "HEXTORAW" | "RAWTOHEX" => {
                let oracle = self.settings.db_mode.mode_enum == crate::engine::mode::ModeEnum::Oracle;
                let b = if upper == "HEXTORAW" { Builtin::HexToRaw { oracle } } else { Builtin::RawToHex { oracle } };
                Expression::Function { kind: FunctionKind::Builtin(b), args: vec![self.read_single_argument()?] }
            }
            "DISK_SPACE_USED" | "ESTIMATED_ENVELOPE" => {
                let (function, args) = if upper == "DISK_SPACE_USED" {
                    (0, self.read_if_single_argument()?.into_iter().collect())
                } else {
                    let a = self.read_expression()?;
                    (1, vec![a, self.read_last_argument()?])
                };
                Expression::Function { kind: FunctionKind::Builtin(Builtin::TableInfo { function }), args }
            }
            "FILE_READ" => {
                let mut args = vec![self.read_expression()?];
                args.extend(self.read_if_argument()?);
                Expression::Function { kind: FunctionKind::Builtin(Builtin::FileRead), args }
            }
            "FILE_WRITE" => {
                let a = self.read_expression()?;
                let b = self.read_last_argument()?;
                Expression::Function { kind: FunctionKind::Builtin(Builtin::FileWrite), args: vec![a, b] }
            }
            "LOCATE" | "LPAD" | "RPAD" => {
                let b = match upper.as_str() {
                    "LOCATE" => Builtin::Locate,
                    "LPAD" => Builtin::Lpad,
                    _ => Builtin::Rpad,
                };
                let mut args = vec![self.read_expression()?, self.read_next_argument()?];
                args.extend(self.read_if_argument()?);
                Expression::Function { kind: FunctionKind::Builtin(b), args }
            }
            "INSTR" => {
                let a = self.read_expression()?;
                let mut args = vec![self.read_next_argument()?, a];
                args.extend(self.read_if_argument()?);
                Expression::Function { kind: FunctionKind::Builtin(Builtin::Locate), args }
            }
            "POSITION" => {
                // can't read expression because IN would be read too early
                let a = self.read_concat()?;
                if !self.read_if(COMMA)? {
                    self.read_type(IN)?;
                }
                let b = self.read_single_argument()?;
                Expression::Function { kind: FunctionKind::Builtin(Builtin::Locate), args: vec![a, b] }
            }
            "INSERT" => {
                let a = self.read_expression()?;
                let b = self.read_next_argument()?;
                let c = self.read_next_argument()?;
                let d = self.read_last_argument()?;
                Expression::Function { kind: FunctionKind::Builtin(Builtin::Insert), args: vec![a, b, c, d] }
            }
            "TRANSLATE" => {
                let a = self.read_expression()?;
                let b = self.read_next_argument()?;
                let c = self.read_last_argument()?;
                let db2 = self.settings.db_mode.mode_enum == crate::engine::mode::ModeEnum::Db2;
                Expression::Function { kind: FunctionKind::Builtin(Builtin::Translate { db2 }), args: vec![a, b, c] }
            }
            "TRIM" => self.read_trim_function()?,
            "GREATEST" | "LEAST" => {
                // readCoalesceFunction with readIgnoreNulls
                let mut args = vec![self.read_expression()?];
                while self.read_if_more()? {
                    args.push(self.read_expression()?);
                }
                let mut ignore_nulls = self.settings.db_mode.greatest_least_ignore_nulls;
                if self.read_if2(T::Name("IGNORE"), T::Name("NULLS"))? {
                    ignore_nulls = true;
                } else if self.read_if2(T::Name("RESPECT"), T::Name("NULLS"))? {
                    ignore_nulls = false;
                }
                let b = if upper == "GREATEST" {
                    Builtin::Greatest { ignore_nulls }
                } else {
                    Builtin::Least { ignore_nulls }
                };
                Expression::Function { kind: FunctionKind::Builtin(b), args }
            }
            "CASEWHEN" | "NVL2" => {
                // readCompatibilityCase
                let first = self.read_expression()?;
                let when = if upper == "NVL2" {
                    Expression::IsNull { expr: first.boxed(), not: true, when_operand: false }
                } else {
                    first
                };
                let then = self.read_next_argument()?;
                let else_result = self.read_last_argument()?;
                Expression::SearchedCase { whens: vec![(when, then)], else_result: Some(else_result.boxed()) }
            }
            "CONVERT" => {
                let (arg, t);
                if self.settings.db_mode.swap_convert_function_parameters {
                    t = self.parse_column_with_type()?;
                    arg = self.read_next_argument()?;
                } else {
                    arg = self.read_expression()?;
                    self.read_type(COMMA)?;
                    t = self.parse_column_with_type()?;
                }
                self.read_type(CLOSE_PAREN)?;
                Expression::Cast { expr: arg.boxed(), to: Box::new(t) }
            }
            "DECODE" => {
                let operand = self.read_expression()?;
                let constant = |e: &Expression| matches!(e, Expression::Value(_) | Expression::TypedValue(..));
                let has_null = |e: &Expression| match e {
                    Expression::Value(v) | Expression::TypedValue(v, _) => crate::value::ops::contains_null(v),
                    _ => true,
                };
                let can_optimize = constant(&operand) && !has_null(&operand);
                let to_when = |w: Expression| -> Expression {
                    if !can_optimize && (!constant(&w) || has_null(&w)) {
                        Expression::Comparison {
                            compare_type: CompareType::EqualNullSafe,
                            left: operand.clone().boxed(),
                            right: w.boxed(),
                            when_operand: true,
                        }
                    } else {
                        w
                    }
                };
                let a = self.read_next_argument()?;
                let b = self.read_next_argument()?;
                let mut whens = vec![(vec![to_when(a)], b)];
                let mut else_result = None;
                while self.read_if(COMMA)? {
                    let a = self.read_expression()?;
                    if self.read_if(COMMA)? {
                        let b = self.read_expression()?;
                        whens.push((vec![to_when(a)], b));
                    } else {
                        else_result = Some(a.boxed());
                        break;
                    }
                }
                self.read_type(CLOSE_PAREN)?;
                Expression::SimpleCase { operand: operand.boxed(), whens, else_result }
            }
            "JSON_OBJECT" | "JSON_ARRAY" => {
                let array = upper == "JSON_ARRAY";
                // JSON_OBJECT: NULL ON NULL by default; JSON_ARRAY: ABSENT ON NULL
                let mut flags = (array, false);
                let mut args = Vec::new();
                if !self.is_token(CLOSE_PAREN) && !self.read_json_flags(&mut flags, array)? {
                    loop {
                        if array {
                            args.push(self.read_expression()?);
                        } else {
                            let with_key = self.read_if_name("KEY")?;
                            args.push(self.read_expression()?);
                            if with_key {
                                self.read_type(VALUE)?;
                            } else if !(self.read_if(VALUE)?
                                || (self.settings.db_mode.accepts_comma_as_json_key_value_separator
                                    && self.read_if(COMMA)?))
                            {
                                self.read_type(COLON)?;
                            }
                            args.push(self.read_expression()?);
                        }
                        if !self.read_if(COMMA)? {
                            break;
                        }
                    }
                    self.read_json_flags(&mut flags, array)?;
                }
                self.read_type(CLOSE_PAREN)?;
                let b = if array {
                    Builtin::JsonArray { absent_on_null: flags.0 }
                } else {
                    Builtin::JsonObject { absent_on_null: flags.0, unique: flags.1 }
                };
                Expression::Function { kind: FunctionKind::Builtin(b), args }
            }
            "LOG" => {
                // LOG(x) is LN or LOG10 by the mode; LOG(base, x) is MathFunction2.LOG
                let a = self.read_expression()?;
                if self.read_if(COMMA)? {
                    let b = self.read_single_argument()?;
                    let swap = self.settings.db_mode.swap_log_function_parameters;
                    Expression::Function { kind: FunctionKind::Builtin(Builtin::Log { swap }), args: vec![a, b] }
                } else {
                    self.read_type(CLOSE_PAREN)?;
                    let f = if self.settings.db_mode.log_is_log_base10 { Builtin::Log10 } else { Builtin::Ln };
                    Expression::Function { kind: FunctionKind::Builtin(f), args: vec![a] }
                }
            }
            "TRUNCATE" => {
                let mut args = vec![self.read_expression()?];
                if let Some(b) = self.read_if_argument()? {
                    args.push(b);
                }
                Expression::Function {
                    kind: FunctionKind::Round { mode: 1, value_type: -1, precision: -1, scale: -1 },
                    args,
                }
            }
            "ZERO" => {
                self.read_type(CLOSE_PAREN)?;
                Expression::Value(Value::Integer(0))
            }
            "PI" => {
                self.read_type(CLOSE_PAREN)?;
                Expression::Value(Value::Double(std::f64::consts::PI))
            }
            "RANK" | "DENSE_RANK" | "PERCENT_RANK" | "CUME_DIST" if !self.is_token(CLOSE_PAREN) => {
                let t = match upper.as_str() {
                    "RANK" => AggregateType::Rank,
                    "DENSE_RANK" => AggregateType::DenseRank,
                    "PERCENT_RANK" => AggregateType::PercentRank,
                    _ => AggregateType::CumeDist,
                };
                return self.read_aggregate_named(t, &upper);
            }
            _ if Builtin::by_name(&upper).is_some() => {
                let (b, arity) = Builtin::by_name(&upper).unwrap();
                let args = match arity {
                    Arity::One => vec![self.read_single_argument()?],
                    Arity::Two => {
                        let a = self.read_expression()?;
                        vec![a, self.read_last_argument()?]
                    }
                    Arity::OneOrTwo => {
                        let a = self.read_expression()?;
                        let mut v = vec![a];
                        v.extend(self.read_if_argument()?);
                        v
                    }
                    Arity::ZeroOrOne => self.read_if_single_argument()?.into_iter().collect(),
                    Arity::Zero => {
                        self.read_type(CLOSE_PAREN)?;
                        Vec::new()
                    }
                    Arity::Variadic => {
                        // readParameters
                        let mut v = Vec::new();
                        if !self.read_if(CLOSE_PAREN)? {
                            loop {
                                v.push(self.read_expression()?);
                                if !self.read_if_more()? {
                                    break;
                                }
                            }
                        }
                        v
                    }
                };
                Expression::Function { kind: FunctionKind::Builtin(b), args }
            }
            _ if self.mode_function(&upper) => return self.read_mode_function(&upper),
            _ => {
                if let Some(e) = self.read_window_function(&upper)? {
                    return Ok(e);
                }
                if !allow_override {
                    if let Some(e) = self.read_user_defined_function_if(None, name)? {
                        return Ok(e);
                    }
                }
                if KNOWN_FUNCTIONS.contains(&format!(",{upper},")) {
                    return Err(DbException::unsupported(&format!("the function {upper}")));
                }
                return Err(DbException::get(message::FUNCTION_NOT_FOUND_1, &[name]));
            }
        };
        Ok(e)
    }

    /// `database.getSchema(name)` while a call is read: `SCHEMA_NOT_FOUND_1` for a schema that does not exist
    /// (not checked by a parse without a database).
    fn check_schema_exists(&self, schema: &str) -> R<()> {
        let s = &self.settings.schemas;
        if !s.is_empty()
            && !s.iter().any(|n| n == schema)
            && *schema != crate::command::information_schema::schema_name()
        {
            return Err(DbException::get(message::SCHEMA_NOT_FOUND_1, &[schema]));
        }
        Ok(())
    }

    /// `findUserDefinedFunctionWithinPath(schema, name)` for function aliases: the named schema's, else the current
    /// schema's, then those of `SET SCHEMA_SEARCH_PATH` in order.
    fn find_function_alias(&self, schema: Option<&str>, name: &str) -> Option<crate::schema::FunctionAlias> {
        let find = |schema: &str| self.settings.function_aliases.iter().find(|a| a.schema == schema && a.name == name);
        match schema {
            Some(schema) => find(schema),
            None => find(&self.settings.current_schema)
                .or_else(|| self.settings.schema_search_path.iter().flatten().find_map(|s| find(s))),
        }
        .cloned()
    }

    /// `readUserDefinedFunctionIf(schema, name)` for function aliases, after the opening parenthesis: a
    /// `JavaFunction` of the method taking as many arguments as are given.
    fn read_user_defined_function_if(&mut self, schema: Option<&str>, name: &str) -> R<Option<Expression>> {
        let Some(alias) = self.find_function_alias(schema, name) else {
            let sc = schema.unwrap_or(&self.settings.current_schema).to_string();
            if self.settings.user_aggregates.iter().any(|(s, n)| *s == sc && n == name) {
                return self.read_java_aggregate(&sc, name).map(Some);
            }
            return Ok(None);
        };
        let mut args = Vec::new();
        if !self.read_if(CLOSE_PAREN)? {
            loop {
                args.push(self.read_expression()?);
                if !self.read_if_more()? {
                    break;
                }
            }
        }
        Ok(Some(java_function(&alias, args)?))
    }

    /// `readUserDefinedFunctionIf` for a `UserAggregate`: `new JavaAggregate(aggregate, args, currentSelect,
    /// distinct)`, then `readFilterAndOver`.
    fn read_java_aggregate(&mut self, schema: &str, name: &str) -> R<Expression> {
        let distinct = self.read_distinct_agg()?;
        let mut args = Vec::new();
        loop {
            args.push(self.read_expression()?);
            if !self.read_if_more()? {
                break;
            }
        }
        let mut filter = None;
        if self.read_if_seq(&[T::Name("FILTER"), T::Type(OPEN_PAREN), T::Type(WHERE)])? {
            filter = Some(self.read_expression()?.boxed());
            self.read_type(CLOSE_PAREN)?;
        }
        // readOver: currentSelect.setWindowQuery() / setGroupQuery(), on no select a NullPointerException
        let window = self.read_if_name("OVER")?;
        let over = if window { Some(Box::new(self.read_window_name_or_specification()?)) } else { None };
        if !self.in_select {
            let method = if window { "setWindowQuery" } else { "setGroupQuery" };
            return Err(DbException::get(
                message::GENERAL_ERROR_1,
                &[&format!(
                    "java.lang.NullPointerException: Cannot invoke \"org.h2.command.query.Select.{method}()\" because \
                     \"this.currentSelect\" is null"
                )],
            ));
        }
        let java = crate::expression::JavaAggRef {
            name: crate::schema::function_alias::intern_name(schema, name),
            resolved: None,
        };
        Ok(Expression::Aggregate {
            aggregate_type: AggregateType::Java(java),
            args,
            distinct,
            filter,
            order_by: Vec::new(),
            over,
            listagg: None,
        })
    }

    /// Whether `ModeFunction.getFunction` knows the name in the current mode (the ones ported).
    pub(crate) fn mode_function(&self, upper: &str) -> bool {
        Self::mode_function_in(self.settings.db_mode.mode_enum, upper)
    }

    pub(crate) fn mode_function_in(mode: crate::engine::mode::ModeEnum, upper: &str) -> bool {
        use crate::engine::mode::ModeEnum::*;
        matches!(
            (mode, upper),
            (MsSqlServer, "CHARINDEX" | "GETDATE" | "ISNULL" | "LEN" | "NEWID" | "NEWSEQUENTIALID")
                | (PostgreSql, "ARRAY_TO_STRING" | "GEN_RANDOM_UUID")
                | (Oracle, "SYS_GUID" | "ADD_MONTHS")
                | (Legacy, "IDENTITY" | "SCOPE_IDENTITY")
                | (MySql | MariaDb, "LAST_INSERT_ID" | "UNIX_TIMESTAMP" | "FROM_UNIXTIME" | "DATE")
                | (MsSqlServer, "SCOPE_IDENTITY")
                | (Db2 | Derby, "IDENTITY_VAL_LOCAL")
                | (PostgreSql, "LASTVAL" | "CURRENT_DATABASE")
                | (Legacy | HsqlDb | Oracle, "SYSDATE")
                | (Legacy | Oracle, "SYSTIMESTAMP")
                | (Legacy | HsqlDb, "TODAY")
        )
    }

    /// The `CompatibilityDateTimeValueFunction` (or `CURRENT_DATE`) a mode function name stands for.
    pub(crate) fn compat_date_time(upper: &str, scale: i32) -> Expression {
        let function = match upper {
            "SYSDATE" => DateTimeFunction::SysDate,
            "SYSTIMESTAMP" => DateTimeFunction::SysTimestamp,
            _ => DateTimeFunction::CurrentDate,
        };
        Expression::CurrentDateTime { function, scale }
    }

    /// `readParameters(ModeFunction)` and its `optimize`, for the mode functions ported.
    fn read_mode_function(&mut self, upper: &str) -> R<Expression> {
        // Parser.readFunction: SYSDATE and TODAY take no arguments, SYSTIMESTAMP an optional scale
        // (ModeFunction.getCompatibilityDateTimeValueFunction)
        match upper {
            "SYSDATE" | "TODAY" => {
                self.read_type(CLOSE_PAREN)?;
                return Ok(Self::compat_date_time(upper, -1));
            }
            "SYSTIMESTAMP" => {
                let mut scale = -1;
                if !self.read_if(CLOSE_PAREN)? {
                    scale = self.read_int()?;
                    if !(0..=9).contains(&scale) {
                        return Err(DbException::get(message::INVALID_VALUE_SCALE, &[&scale.to_string(), "0", "9"]));
                    }
                    self.read_type(CLOSE_PAREN)?;
                }
                return Ok(Self::compat_date_time(upper, scale));
            }
            _ => {}
        }
        let mut args = Vec::new();
        if !self.read_if(CLOSE_PAREN)? {
            loop {
                args.push(self.read_expression()?);
                if !self.read_if_more()? {
                    break;
                }
            }
        }
        // ModeFunction.doneWithParameters / checkParameterCount
        let (min, max) = match upper {
            "CHARINDEX" | "ARRAY_TO_STRING" => (2, 3),
            "ISNULL" | "ADD_MONTHS" => (2, 2),
            "LEN" => (1, 1),
            "LAST_INSERT_ID" | "UNIX_TIMESTAMP" => (0, 1),
            "FROM_UNIXTIME" => (1, 2),
            "DATE" => (1, 1),
            _ => (0, 0),
        };
        if args.len() < min || args.len() > max {
            let count = if min == max { min.to_string() } else { format!("{min}..{max}") };
            return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &[upper, &count]));
        }
        let f = |b: Builtin, args: Vec<Expression>| Expression::Function { kind: FunctionKind::Builtin(b), args };
        Ok(match upper {
            "CHARINDEX" => f(Builtin::Locate, args),
            "GETDATE" => Expression::CurrentDateTime { function: DateTimeFunction::LocalTimestamp, scale: 3 },
            "ISNULL" => Expression::Function { kind: FunctionKind::Coalesce, args },
            "LEN" => f(Builtin::Len, args),
            "ADD_MONTHS" => f(Builtin::AddMonths, args),
            "NEWID" | "NEWSEQUENTIALID" | "GEN_RANDOM_UUID" => {
                Expression::Function { kind: FunctionKind::RandomUuid, args: Vec::new() }
            }
            "ARRAY_TO_STRING" => f(Builtin::ArrayToString, args),
            "IDENTITY" => f(Builtin::Identity { scope: false }, args),
            "SCOPE_IDENTITY" if self.settings.db_mode.mode_enum == crate::engine::mode::ModeEnum::MsSqlServer => {
                f(Builtin::LastIdentity { kind: 0 }, args)
            }
            "SCOPE_IDENTITY" => f(Builtin::Identity { scope: true }, args),
            "IDENTITY_VAL_LOCAL" => f(Builtin::LastIdentity { kind: 1 }, args),
            "LASTVAL" => f(Builtin::LastIdentity { kind: 2 }, args),
            "LAST_INSERT_ID" => f(Builtin::LastInsertId, args),
            "UNIX_TIMESTAMP" => f(Builtin::MysqlUnixTimestamp, args),
            "FROM_UNIXTIME" => f(Builtin::MysqlFromUnixTime, args),
            "DATE" => f(Builtin::MysqlDate, args),
            // FunctionsPostgreSQL.CURRENT_DATABASE: CurrentGeneralValueSpecification.CURRENT_CATALOG
            "CURRENT_DATABASE" => Expression::CurrentGeneral(GeneralValue::CurrentCatalog),
            _ => f(Builtin::SysGuid, args),
        })
    }

    /// `readJsonObjectFunctionFlags`: (absent on null, with unique keys); whether a clause was read.
    fn read_json_flags(&mut self, flags: &mut (bool, bool), for_array: bool) -> R<bool> {
        let mut result = false;
        if self.read_if_seq(&[T::Type(NULL), T::Type(ON), T::Type(NULL)])? {
            flags.0 = false;
            result = true;
        } else if self.read_if_seq(&[T::Name("ABSENT"), T::Type(ON), T::Type(NULL)])? {
            flags.0 = true;
            result = true;
        }
        if !for_array {
            if self.read_if_seq(&[T::Type(WITH), T::Type(UNIQUE), T::Name("KEYS")])? {
                flags.1 = true;
                result = true;
            } else if self.read_if_seq(&[T::Name("WITHOUT"), T::Type(UNIQUE), T::Name("KEYS")])? {
                flags.1 = false;
                result = true;
            }
        }
        Ok(result)
    }

    /// `readTrimFunction()`.
    fn read_trim_function(&mut self) -> R<Expression> {
        let (flags, need_from) = if self.read_if_name("LEADING")? {
            (1u8, true)
        } else if self.read_if_name("TRAILING")? {
            (2u8, true)
        } else {
            (3u8, self.read_if_name("BOTH")?)
        };
        let (from, space);
        if need_from {
            if !self.read_if(FROM)? {
                space = Some(self.read_expression()?);
                self.read_type(FROM)?;
            } else {
                space = None;
            }
            from = self.read_expression()?;
        } else if self.read_if(FROM)? {
            from = self.read_expression()?;
            space = None;
        } else {
            let first = self.read_expression()?;
            if self.read_if(FROM)? {
                space = Some(first);
                from = self.read_expression()?;
            } else if self.read_if(COMMA)? {
                space = Some(self.read_expression()?);
                from = first;
            } else {
                space = None;
                from = first;
            }
        }
        self.read_type(CLOSE_PAREN)?;
        let mut args = vec![from];
        args.extend(space);
        Ok(Expression::Function { kind: FunctionKind::Builtin(Builtin::Trim { flags }), args })
    }

    /// `readDateTimeField()`.
    fn read_date_time_field(&mut self) -> R<i32> {
        use crate::expression::date_time_fn as f;
        let field = match &self.token().kind {
            TokenKind::Identifier { name, quoted: false, .. } => Some(f::get_field(&name.clone())?),
            TokenKind::KeywordOrIdentifier(_, name) if self.current_token_type == IDENTIFIER => {
                Some(f::get_field(&name.clone())?)
            }
            TokenKind::Literal(Literal::CharacterString { .. }) => {
                Some(f::get_field(&self.literal_value().get_string().unwrap_or_default())?)
            }
            _ => match self.current_token_type {
                YEAR => Some(f::YEAR),
                MONTH => Some(f::MONTH),
                DAY => Some(f::DAY),
                HOUR => Some(f::HOUR),
                MINUTE => Some(f::MINUTE),
                SECOND => Some(f::SECOND),
                _ => None,
            },
        };
        let Some(field) = field else {
            self.add_expected("date-time field");
            return Err(self.get_syntax_error());
        };
        self.read()?;
        Ok(field)
    }

    fn read_aggregate(&mut self, aggregate_type: AggregateType) -> R<Expression> {
        self.read_aggregate_named(aggregate_type, "")
    }

    /// `readStringOrParameter()`.
    fn read_string_or_parameter(&mut self) -> R<Expression> {
        let start = self.token().start;
        let e = self.read_expression()?;
        match e {
            Expression::Parameter(_) | Expression::Value(Value::Null) | Expression::Value(Value::Varchar(_)) => Ok(e),
            Expression::Value(v) if v.get_string().is_some() => {
                Ok(Expression::Value(Value::Varchar(v.get_string().unwrap_or_default())))
            }
            _ => Err(syntax_error_expected(&self.sql_command, start, "character string")),
        }
    }

    fn read_sort_list(&mut self) -> R<Vec<(Expression, i32)>> {
        let mut list = Vec::new();
        loop {
            let e = self.read_expression()?;
            let t = self.parse_sort_type()?;
            list.push((e, t));
            if !self.read_if(COMMA)? {
                break;
            }
        }
        Ok(list)
    }

    /// `readWithinGroup`: `WITHIN GROUP (ORDER BY ...)`.
    fn read_within_group(&mut self, count: Option<usize>, simple: bool) -> R<Vec<(Expression, i32)>> {
        self.read_name("WITHIN")?;
        self.read_type(GROUP)?;
        self.read_type(OPEN_PAREN)?;
        self.read_type(ORDER)?;
        self.read_name("BY")?;
        let list = if let Some(n) = count {
            let mut l = Vec::with_capacity(n);
            for i in 0..n {
                if i > 0 {
                    self.read_type(COMMA)?;
                }
                let e = self.read_expression()?;
                let t = self.parse_sort_type()?;
                l.push((e, t));
            }
            l
        } else if simple {
            let e = self.read_expression()?;
            let t = self.parse_sort_type()?;
            vec![(e, t)]
        } else {
            self.read_sort_list()?
        };
        Ok(list)
    }

    /// `readAggregate(aggregateType, aggregateName)`.
    fn read_aggregate_named(&mut self, aggregate_type: AggregateType, name: &str) -> R<Expression> {
        if !self.in_select {
            self.expected_list = None;
            return Err(self.get_syntax_error());
        }
        use AggregateType as A;
        let mut order_by = Vec::new();
        let mut listagg = None;
        let mut distinct = false;
        let mut within_read = false;
        let (aggregate_type, args) = match aggregate_type {
            A::Count => {
                if self.read_if(ASTERISK)? {
                    (A::CountAll, Vec::new())
                } else {
                    distinct = self.read_distinct_agg()?;
                    let on = self.read_expression()?;
                    if matches!(on, Expression::Wildcard { .. }) && !distinct {
                        distinct = false;
                        (A::CountAll, Vec::new())
                    } else {
                        (A::Count, vec![on])
                    }
                }
            }
            A::CovarPop
            | A::CovarSamp
            | A::Corr
            | A::RegrSlope
            | A::RegrIntercept
            | A::RegrCount
            | A::RegrR2
            | A::RegrAvgx
            | A::RegrAvgy
            | A::RegrSxx
            | A::RegrSyy
            | A::RegrSxy => {
                let a = self.read_expression()?;
                let b = self.read_next_argument()?;
                (aggregate_type, vec![a, b])
            }
            A::Histogram => (aggregate_type, vec![self.read_expression()?]),
            A::JsonObjectagg { .. } => {
                let with_key = self.read_if_name("KEY")?;
                let key = self.read_expression()?;
                if with_key {
                    self.read_type(VALUE)?;
                } else if !(self.read_if(VALUE)?
                    || (self.settings.db_mode.accepts_comma_as_json_key_value_separator && self.read_if(COMMA)?))
                {
                    self.read_type(COLON)?;
                }
                let value = self.read_expression()?;
                let mut flags = (false, false);
                self.read_json_flags(&mut flags, false)?;
                (A::JsonObjectagg { absent_on_null: flags.0, unique: flags.1 }, vec![key, value])
            }
            A::JsonArrayagg { .. } => {
                distinct = self.read_distinct_agg()?;
                let arg = self.read_expression()?;
                if let Some(o) = self.read_if_order_by()? {
                    order_by = o.into_iter().map(|o| (o.expression.unwrap(), o.sort_type)).collect();
                }
                let mut flags = (true, false);
                self.read_json_flags(&mut flags, true)?;
                (A::JsonArrayagg { absent_on_null: flags.0 }, vec![arg])
            }
            A::Listagg => {
                distinct = self.read_distinct_agg()?;
                let arg = self.read_expression()?;
                let mut la = ListaggArgs { separator: None, truncate: false, filter: None, without_count: false };
                let mut order = None;
                if name == "STRING_AGG" {
                    self.read_type(COMMA)?;
                    la.separator = Some(self.read_string_or_parameter()?);
                    order = self.read_if_order_by()?;
                } else if name == "GROUP_CONCAT" {
                    order = self.read_if_order_by()?;
                    if self.read_if_name("SEPARATOR")? {
                        la.separator = Some(self.read_string_or_parameter()?);
                    }
                } else {
                    if self.read_if(COMMA)? {
                        la.separator = Some(self.read_string_or_parameter()?);
                    }
                    if self.read_if(ON)? {
                        self.read_name("OVERFLOW")?;
                        if self.read_if_name("TRUNCATE")? {
                            la.truncate = true;
                            if self.current_token_type == LITERAL {
                                la.filter = Some(self.read_string_or_parameter()?);
                            }
                            if !self.read_if(WITH)? {
                                self.read_name("WITHOUT")?;
                                la.without_count = true;
                            }
                            self.read_name("COUNT")?;
                        } else {
                            self.read_name("ERROR")?;
                        }
                    }
                }
                let index = self.token_index;
                self.read_type(CLOSE_PAREN)?;
                if order.is_none() && self.is_token_name("WITHIN") {
                    order_by = self.read_within_group(None, false)?;
                    within_read = true;
                } else {
                    self.set_token_index(index);
                    if let Some(o) = order {
                        order_by = o.into_iter().map(|o| (o.expression.unwrap(), o.sort_type)).collect();
                    }
                }
                listagg = Some(Box::new(la));
                (aggregate_type, vec![arg])
            }
            A::ArrayAgg => {
                distinct = self.read_distinct_agg()?;
                let arg = self.read_expression()?;
                if let Some(o) = self.read_if_order_by()? {
                    order_by = o.into_iter().map(|o| (o.expression.unwrap(), o.sort_type)).collect();
                }
                (aggregate_type, vec![arg])
            }
            A::Rank | A::DenseRank | A::PercentRank | A::CumeDist => {
                let mut args = vec![self.read_expression()?];
                while self.read_if_more()? {
                    args.push(self.read_expression()?);
                }
                // readIfMore read the closing parenthesis
                order_by = self.read_within_group(Some(args.len()), false)?;
                within_read = true;
                (aggregate_type, args)
            }
            A::PercentileCont | A::PercentileDisc => {
                let num = self.read_expression()?;
                self.read_type(CLOSE_PAREN)?;
                order_by = self.read_within_group(None, true)?;
                within_read = true;
                (aggregate_type, vec![num])
            }
            A::Mode => {
                if self.read_if(CLOSE_PAREN)? {
                    order_by = self.read_within_group(None, true)?;
                    within_read = true;
                } else {
                    let start = self.token().start;
                    let expr = self.read_expression()?;
                    if self.read_if(ORDER)? {
                        self.read_name("BY")?;
                        let start2 = self.token().start;
                        let expr2 = self.read_expression()?;
                        let (sql, sql2) =
                            (crate::expression::sql::unenclosed(&expr), crate::expression::sql::unenclosed(&expr2));
                        if sql != sql2 {
                            let _ = start;
                            return Err(crate::message::syntax_error_code(
                                message::IDENTICAL_EXPRESSIONS_SHOULD_BE_USED,
                                &self.sql_command,
                                start2,
                                &[&sql, &sql2],
                            ));
                        }
                        let t = self.parse_sort_type()?;
                        order_by = vec![(expr, t)];
                    } else {
                        order_by = vec![(expr, 0)];
                    }
                }
                (aggregate_type, Vec::new())
            }
            _ => {
                distinct = self.read_distinct_agg()?;
                (aggregate_type, vec![self.read_expression()?])
            }
        };
        let _ = within_read;
        self.read_type(CLOSE_PAREN)?;
        let mut filter = None;
        if self.read_if_seq(&[T::Name("FILTER"), T::Type(OPEN_PAREN), T::Type(WHERE)])? {
            filter = Some(self.read_expression()?.boxed());
            self.read_type(CLOSE_PAREN)?;
        }
        let over =
            if self.read_if_name("OVER")? { Some(Box::new(self.read_window_name_or_specification()?)) } else { None };
        Ok(Expression::Aggregate { aggregate_type, args, distinct, filter, order_by, over, listagg })
    }

    /// `readWindowNameOrSpecification()`.
    fn read_window_name_or_specification(&mut self) -> R<WindowSpec<Expression>> {
        if self.is_token(OPEN_PAREN) {
            return self.read_window_specification();
        }
        Ok(WindowSpec { parent: Some(self.read_identifier()?), partition_by: None, order_by: None, frame: None })
    }

    /// `readWindowSpecification()`.
    fn read_window_specification(&mut self) -> R<WindowSpec<Expression>> {
        self.read_type(OPEN_PAREN)?;
        let mut parent = None;
        if self.current_token_type == IDENTIFIER {
            let current = self.current_token.clone().unwrap_or_default();
            if self.token().is_quoted()
                || (!self.equals_token(&current, "PARTITION")
                    && !self.equals_token(&current, "ROWS")
                    && !self.equals_token(&current, "RANGE")
                    && !self.equals_token(&current, "GROUPS"))
            {
                parent = Some(current);
                self.read()?;
            }
        }
        let mut partition_by = None;
        if self.read_if2(T::Name("PARTITION"), T::Name("BY"))? {
            let mut list = Vec::new();
            loop {
                list.push(self.read_expression()?);
                if !self.read_if(COMMA)? {
                    break;
                }
            }
            partition_by = Some(list);
        }
        let order_by = self
            .read_if_order_by()?
            .map(|l| l.into_iter().map(|o| (o.expression.unwrap(), o.sort_type)).collect::<Vec<_>>());
        let frame = self.read_window_frame()?;
        self.read_type(CLOSE_PAREN)?;
        Ok(WindowSpec { parent, partition_by, order_by, frame })
    }

    /// `readWindowFrame()`.
    fn read_window_frame(&mut self) -> R<Option<Frame<Expression>>> {
        let units = if self.read_if_name("ROWS")? {
            FrameUnits::Rows
        } else if self.read_if_name("RANGE")? {
            FrameUnits::Range
        } else if self.read_if_name("GROUPS")? {
            FrameUnits::Groups
        } else {
            return Ok(None);
        };
        let (starting, following) = if self.read_if(BETWEEN)? {
            let s = self.read_window_frame_range()?;
            self.read_type(AND)?;
            (s, Some(self.read_window_frame_range()?))
        } else {
            (self.read_window_frame_starting()?, None)
        };
        let sql_index = self.token().start;
        let mut exclusion = Exclusion::NoOthers;
        if self.read_if_name("EXCLUDE")? {
            if self.read_if2(T::Name("CURRENT"), T::Type(ROW))? {
                exclusion = Exclusion::CurrentRow;
            } else if self.read_if(GROUP)? {
                exclusion = Exclusion::Group;
            } else if self.read_if_name("TIES")? {
                exclusion = Exclusion::Ties;
            } else {
                self.read_name("NO")?;
                self.read_name("OTHERS")?;
            }
        }
        let frame = Frame::new(units, starting, following, exclusion);
        if !frame.is_valid() {
            return Err(syntax_error(&self.sql_command, sql_index));
        }
        Ok(Some(frame))
    }

    /// `readWindowFrameStarting()`.
    fn read_window_frame_starting(&mut self) -> R<Bound<Expression>> {
        if self.read_if_name("UNBOUNDED")? {
            self.read_name("PRECEDING")?;
            return Ok(Bound::new(BoundType::UnboundedPreceding, None));
        }
        if self.read_if_name("CURRENT")? {
            self.read_type(ROW)?;
            return Ok(Bound::new(BoundType::CurrentRow, None));
        }
        let value = self.read_expression()?;
        self.read_name("PRECEDING")?;
        Ok(Bound::new(BoundType::Preceding, Some(value)))
    }

    /// `readWindowFrameRange()`.
    fn read_window_frame_range(&mut self) -> R<Bound<Expression>> {
        if self.read_if_name("UNBOUNDED")? {
            if self.read_if_name("PRECEDING")? {
                return Ok(Bound::new(BoundType::UnboundedPreceding, None));
            }
            self.read_name("FOLLOWING")?;
            return Ok(Bound::new(BoundType::UnboundedFollowing, None));
        }
        if self.read_if_name("CURRENT")? {
            self.read_type(ROW)?;
            return Ok(Bound::new(BoundType::CurrentRow, None));
        }
        let value = self.read_expression()?;
        if self.read_if_name("PRECEDING")? {
            return Ok(Bound::new(BoundType::Preceding, Some(value)));
        }
        self.read_name("FOLLOWING")?;
        Ok(Bound::new(BoundType::Following, Some(value)))
    }

    /// `readWindowFunction(name)`: `None` if the name is no window function.
    fn read_window_function(&mut self, name: &str) -> R<Option<Expression>> {
        let Some(kind) = WindowFunctionType::get(name) else { return Ok(None) };
        if !self.in_select {
            return Err(self.get_syntax_error());
        }
        let num_args = kind.min_args();
        let mut args = Vec::new();
        if num_args > 0 {
            let max = kind.max_args();
            if num_args == max {
                for i in 0..num_args {
                    if i > 0 {
                        self.read_type(COMMA)?;
                    }
                    args.push(self.read_expression()?);
                }
            } else {
                let mut i = 0;
                while i < max {
                    if i > 0 && !self.read_if(COMMA)? {
                        break;
                    }
                    args.push(self.read_expression()?);
                    i += 1;
                }
                if i < num_args {
                    return Err(self.get_syntax_error());
                }
            }
        }
        self.read_type(CLOSE_PAREN)?;
        let mut from_last = false;
        let mut ignore_nulls = false;
        if kind == WindowFunctionType::NthValue {
            if self.read_if2(T::Type(FROM), T::Name("LAST"))? {
                from_last = true;
            } else {
                self.read_if2(T::Type(FROM), T::Name("FIRST"))?;
            }
        }
        if matches!(
            kind,
            WindowFunctionType::NthValue
                | WindowFunctionType::Lead
                | WindowFunctionType::Lag
                | WindowFunctionType::FirstValue
                | WindowFunctionType::LastValue
        ) {
            if self.read_if2(T::Name("IGNORE"), T::Name("NULLS"))? {
                ignore_nulls = true;
            } else {
                self.read_if2(T::Name("RESPECT"), T::Name("NULLS"))?;
            }
        }
        // readOver: a window function needs OVER
        if !self.read_if_name("OVER")? {
            return Err(self.get_syntax_error());
        }
        let over = Box::new(self.read_window_name_or_specification()?);
        Ok(Some(Expression::WindowFunction { kind, args, from_last, ignore_nulls, over }))
    }

    fn read_distinct_agg(&mut self) -> R<bool> {
        if self.read_if(DISTINCT)? {
            return Ok(true);
        }
        self.read_if(ALL)?;
        Ok(false)
    }

    fn read_case(&mut self) -> R<Expression> {
        let c = if self.read_if(WHEN)? {
            let mut whens = Vec::new();
            loop {
                let condition = self.read_expression()?;
                self.read_name("THEN")?;
                let result = self.read_expression()?;
                whens.push((condition, result));
                if !self.read_if(WHEN)? {
                    break;
                }
            }
            let else_result = if self.read_if(ELSE)? { Some(self.read_expression()?.boxed()) } else { None };
            Expression::SearchedCase { whens, else_result }
        } else {
            let operand = self.read_expression()?;
            self.read_type(WHEN)?;
            let mut whens = vec![self.read_simple_when_clause(&operand)?];
            while self.read_if(WHEN)? {
                whens.push(self.read_simple_when_clause(&operand)?);
            }
            let else_result = if self.read_if(ELSE)? { Some(self.read_expression()?.boxed()) } else { None };
            Expression::SimpleCase { operand: operand.boxed(), whens, else_result }
        };
        self.read_type(END)?;
        Ok(c)
    }

    fn read_simple_when_clause(&mut self, operand: &Expression) -> R<(Vec<Expression>, Expression)> {
        let mut operands = vec![self.read_when_operand(operand)?];
        while self.read_if(COMMA)? {
            operands.push(self.read_when_operand(operand)?);
        }
        self.read_name("THEN")?;
        Ok((operands, self.read_expression()?))
    }

    fn read_when_operand(&mut self, operand: &Expression) -> R<Expression> {
        let backup = self.token_index;
        let not = self.read_if(NOT)?;
        match self.read_condition_right_hand_side(operand.clone(), not, true)? {
            Some(e) => Ok(e),
            None => {
                if not {
                    self.set_token_index(backup);
                }
                self.read_expression()
            }
        }
    }

    // ---------------------------------------------------------------------------------------------------
    // data types and columns

    /// `readInterval()`: the literal after `INTERVAL`.
    fn read_interval(&mut self) -> R<Expression> {
        let negative = self.read_if(MINUS_SIGN)?;
        if !negative {
            self.read_if(PLUS_SIGN)?;
        }
        let v = self.literal_value();
        if self.current_token_type != LITERAL || !matches!(v, Value::Varchar(_)) {
            self.add_expected("string");
            return Err(self.get_syntax_error());
        }
        let text = v.get_string().unwrap_or_default();
        self.read()?;
        let Some(ti) = self.read_interval_qualifier()? else {
            return Err(self.interval_qualifier_error());
        };
        let err = || DbException::get(message::INVALID_DATETIME_CONSTANT_2, &["INTERVAL", &text]);
        let interval =
            crate::value::interval::parse(ti.value_type - vt::INTERVAL_YEAR, negative, &text).map_err(|_| err())?;
        if ti.precision != -1 || ti.scale != -1 {
            let v = crate::value::ops::convert_to(&interval, &ti, crate::value::ops::Conversion::Cast, None)
                .map_err(|_| err())?;
            return Ok(Expression::TypedValue(v, ti));
        }
        Ok(Expression::Value(interval))
    }

    fn interval_qualifier_error(&mut self) -> DbException {
        self.add_multiple_expected(&[YEAR, MONTH, DAY, HOUR, MINUTE, SECOND]);
        self.get_syntax_error()
    }

    fn read_paren_int(&mut self) -> R<i32> {
        if self.read_if(OPEN_PAREN)? {
            let p = self.read_non_negative_int()?;
            self.read_type(CLOSE_PAREN)?;
            return Ok(p);
        }
        Ok(-1)
    }

    /// `readIntervalQualifier()`.
    fn read_interval_qualifier(&mut self) -> R<Option<TypeInfo>> {
        use crate::value::interval as iv;
        let mut scale = -1;
        let precision;
        let qualifier = match self.current_token_type {
            YEAR => {
                self.read()?;
                precision = self.read_paren_int()?;
                if self.read_if2(T::Type(TO), T::Type(MONTH))? { iv::YEAR_TO_MONTH } else { iv::YEAR }
            }
            MONTH => {
                self.read()?;
                precision = self.read_paren_int()?;
                iv::MONTH
            }
            DAY => {
                self.read()?;
                precision = self.read_paren_int()?;
                if self.read_if(TO)? {
                    match self.current_token_type {
                        HOUR => {
                            self.read()?;
                            iv::DAY_TO_HOUR
                        }
                        MINUTE => {
                            self.read()?;
                            iv::DAY_TO_MINUTE
                        }
                        SECOND => {
                            self.read()?;
                            scale = self.read_paren_int()?;
                            iv::DAY_TO_SECOND
                        }
                        _ => {
                            self.add_multiple_expected(&[HOUR, MINUTE, SECOND]);
                            return Err(self.get_syntax_error());
                        }
                    }
                } else {
                    iv::DAY
                }
            }
            HOUR => {
                self.read()?;
                precision = self.read_paren_int()?;
                if self.read_if(TO)? {
                    match self.current_token_type {
                        MINUTE => {
                            self.read()?;
                            iv::HOUR_TO_MINUTE
                        }
                        SECOND => {
                            self.read()?;
                            scale = self.read_paren_int()?;
                            iv::HOUR_TO_SECOND
                        }
                        _ => {
                            self.add_multiple_expected(&[MINUTE, SECOND]);
                            return Err(self.get_syntax_error());
                        }
                    }
                } else {
                    iv::HOUR
                }
            }
            MINUTE => {
                self.read()?;
                precision = self.read_paren_int()?;
                if self.read_if2(T::Type(TO), T::Type(SECOND))? {
                    scale = self.read_paren_int()?;
                    iv::MINUTE_TO_SECOND
                } else {
                    iv::MINUTE
                }
            }
            SECOND => {
                self.read()?;
                let mut p = -1;
                if self.read_if(OPEN_PAREN)? {
                    p = self.read_non_negative_int()?;
                    if self.read_if(COMMA)? {
                        scale = self.read_non_negative_int()?;
                    }
                    self.read_type(CLOSE_PAREN)?;
                }
                precision = p;
                iv::SECOND
            }
            _ => return Ok(None),
        };
        if precision >= 0 && (precision == 0 || precision as i64 > iv::MAXIMUM_PRECISION) {
            return Err(DbException::get(message::INVALID_VALUE_PRECISION, &[&precision.to_string(), "1", "18"]));
        }
        if scale >= 0 && scale > iv::MAXIMUM_SCALE {
            return Err(DbException::get(message::INVALID_VALUE_SCALE, &[&scale.to_string(), "0", "9"]));
        }
        Ok(Some(TypeInfo::get(qualifier + vt::INTERVAL_YEAR, precision as i64, scale, None)))
    }

    /// `parseColumnWithType(columnName)`.
    fn parse_column_with_type(&mut self) -> R<TypeDef> {
        match self.read_if_data_type()? {
            Some(t) => Ok(TypeDef { type_info: t, domain: None }),
            None => {
                let name = self.read_identifier_with_schema()?;
                Ok(TypeDef { type_info: TypeInfo::UNKNOWN, domain: Some((self.schema_name.clone(), name)) })
            }
        }
    }

    fn parse_data_type(&mut self) -> R<TypeInfo> {
        match self.read_if_data_type()? {
            Some(t) => Ok(t),
            None => {
                self.add_expected("data type");
                Err(self.get_syntax_error())
            }
        }
    }

    fn read_if_data_type(&mut self) -> R<Option<TypeInfo>> {
        let t = self.read_if_data_type1()?;
        if let Some(mut t) = t {
            while self.read_if(ARRAY)? {
                let mut precision = -1;
                if self.read_if(OPEN_BRACKET)? {
                    precision = self.read_non_negative_int()?;
                    if precision as i64 > crate::value::type_info::MAX_ARRAY_CARDINALITY {
                        return Err(DbException::get(
                            message::INVALID_VALUE_PRECISION,
                            &[&precision.to_string(), "0", "65536"],
                        ));
                    }
                    self.read_type(CLOSE_BRACKET)?;
                }
                t = TypeInfo::get(vt::ARRAY, precision as i64, -1, Some(ExtTypeInfo::Array(Box::new(t))));
            }
            return Ok(Some(t));
        }
        Ok(None)
    }

    fn read_if_data_type1(&mut self) -> R<Option<TypeInfo>> {
        match self.current_token_type {
            IDENTIFIER => {
                if self.token().is_quoted() {
                    return Ok(None);
                }
            }
            INTERVAL => {
                self.read()?;
                return match self.read_interval_qualifier()? {
                    Some(t) => Ok(Some(t)),
                    None => Err(self.interval_qualifier_error()),
                };
            }
            NULL => {
                self.read()?;
                return Ok(Some(TypeInfo::NULL));
            }
            ROW => {
                // parseRowType
                self.read()?;
                self.read_type(OPEN_PAREN)?;
                let mut fields: Vec<(String, TypeInfo)> = Vec::new();
                loop {
                    let name = self.read_identifier()?;
                    let t = self.parse_data_type()?;
                    if fields.iter().any(|(n, _)| *n == name) {
                        return Err(DbException::get(message::DUPLICATE_COLUMN_NAME_1, &[&name]));
                    }
                    fields.push((name, t));
                    if !self.read_if_more()? {
                        break;
                    }
                }
                // ExtTypeInfoRow: Constants.MAX_COLUMNS
                if fields.len() > 16384 {
                    return Err(DbException::get(message::TOO_MANY_COLUMNS_1, &["16384"]));
                }
                return Ok(Some(TypeInfo::get(vt::ROW, -1, -1, Some(ExtTypeInfo::Row(fields)))));
            }
            ARRAY => {
                self.add_expected("data type");
                return Err(self.get_syntax_error());
            }
            t => {
                if !is_keyword(t) {
                    self.add_expected("data type");
                    return Err(self.get_syntax_error());
                }
            }
        }
        let index = self.token_index;
        let original_case = self.current_token.clone().unwrap_or_default();
        self.read()?;
        if self.current_token_type == DOT {
            self.set_token_index(index);
            return Ok(None);
        }
        let mut original = crate::util::string_utils::to_upper_english(&original_case);
        match original.as_str() {
            "BINARY" => {
                if self.read_if_name("VARYING")? {
                    original = "BINARY VARYING".into();
                } else if self.read_if_name("LARGE")? {
                    self.read_name("OBJECT")?;
                    original = "BINARY LARGE OBJECT".into();
                } else if self.settings.variable_binary {
                    original = "VARBINARY".into();
                }
            }
            "CHAR" => {
                if self.read_if_name("VARYING")? {
                    original = "CHAR VARYING".into();
                } else if self.read_if_name("LARGE")? {
                    self.read_name("OBJECT")?;
                    original = "CHAR LARGE OBJECT".into();
                }
            }
            "CHARACTER" => {
                if self.read_if_name("VARYING")? {
                    original = "CHARACTER VARYING".into();
                } else if self.read_if_name("LARGE")? {
                    self.read_name("OBJECT")?;
                    original = "CHARACTER LARGE OBJECT".into();
                }
            }
            "DATE" => {
                return Ok(Some(if self.settings.db_mode.date_is_timestamp0 {
                    TypeInfo::get(vt::TIMESTAMP, -1, 0, None)
                } else {
                    TypeInfo::DATE
                }));
            }
            "DATETIME" | "DATETIME2" => return Ok(Some(self.parse_date_time_type(false)?)),
            "DEC" | "DECIMAL" => return Ok(Some(self.parse_numeric_type(true)?)),
            "DECFLOAT" => {
                let mut precision = -1;
                if self.read_if(OPEN_PAREN)? {
                    precision = self.read_precision(vt::DECFLOAT)?;
                    if precision < 1 || precision > crate::value::type_info::MAX_NUMERIC_PRECISION {
                        return Err(DbException::get(
                            message::INVALID_VALUE_PRECISION,
                            &[&precision.to_string(), "1", "100000"],
                        ));
                    }
                    self.read_type(CLOSE_PAREN)?;
                }
                return Ok(Some(TypeInfo::get(vt::DECFLOAT, precision, -1, None)));
            }
            "DOUBLE" => {
                if self.read_if_name("PRECISION")? {
                    original = "DOUBLE PRECISION".into();
                }
            }
            "ENUM" => {
                self.read_type(OPEN_PAREN)?;
                let mut list = Vec::new();
                loop {
                    list.push(self.read_string()?);
                    if !self.read_if_more()? {
                        break;
                    }
                }
                return Ok(Some(crate::value::type_info::enum_type(list)?));
            }
            "FLOAT" => {
                let mut ty = vt::DOUBLE;
                let precision;
                if self.read_if(OPEN_PAREN)? {
                    precision = self.read_non_negative_int()?;
                    self.read_type(CLOSE_PAREN)?;
                    if !(1..=53).contains(&precision) {
                        return Err(DbException::get(
                            message::INVALID_VALUE_PRECISION,
                            &[&precision.to_string(), "1", "53"],
                        ));
                    }
                    if precision <= 24 {
                        ty = vt::REAL;
                    }
                } else {
                    precision = 0;
                }
                return Ok(Some(TypeInfo::get(ty, precision as i64, -1, None)));
            }
            // parseGeometryType
            "GEOMETRY" => {
                let mut ext = None;
                if self.read_if(OPEN_PAREN)? {
                    let mut t = 0;
                    if self.current_token_type != IDENTIFIER
                        || matches!(self.token().kind, TokenKind::Identifier { quoted: true, .. })
                    {
                        return Err(self.get_syntax_error());
                    }
                    if !self.read_if_name("GEOMETRY")? {
                        let current = self.current_token.clone().unwrap_or_default();
                        t = crate::util::geometry::parse_geometry_type(&current)
                            .map_err(|_| self.get_syntax_error())?;
                        self.read()?;
                        if t / 1_000 == 0
                            && self.current_token_type == IDENTIFIER
                            && !matches!(self.token().kind, TokenKind::Identifier { quoted: true, .. })
                        {
                            let current = self.current_token.clone().unwrap_or_default();
                            t += crate::util::geometry::parse_dimension_system(&current)
                                .map_err(|_| self.get_syntax_error())?
                                * 1_000;
                            self.read()?;
                        }
                    }
                    let srid = if self.read_if(COMMA)? { Some(self.read_int()?) } else { None };
                    self.read_type(CLOSE_PAREN)?;
                    ext = Some(ExtTypeInfo::Geometry { type_: t, srid });
                }
                return Ok(Some(TypeInfo::get(vt::GEOMETRY, -1, -1, ext)));
            }
            "LONG" => {
                if self.read_if_name("RAW")? {
                    original = "LONG RAW".into();
                }
            }
            "NATIONAL" => {
                if self.read_if_name("CHARACTER")? {
                    if self.read_if_name("VARYING")? {
                        original = "NATIONAL CHARACTER VARYING".into();
                    } else if self.read_if_name("LARGE")? {
                        self.read_name("OBJECT")?;
                        original = "NATIONAL CHARACTER LARGE OBJECT".into();
                    } else {
                        original = "NATIONAL CHARACTER".into();
                    }
                } else {
                    self.read_name("CHAR")?;
                    if self.read_if_name("VARYING")? {
                        original = "NATIONAL CHAR VARYING".into();
                    } else {
                        original = "NATIONAL CHAR".into();
                    }
                }
            }
            "NCHAR" => {
                if self.read_if_name("VARYING")? {
                    original = "NCHAR VARYING".into();
                } else if self.read_if_name("LARGE")? {
                    self.read_name("OBJECT")?;
                    original = "NCHAR LARGE OBJECT".into();
                }
            }
            "NUMBER" => {
                if self.settings.db_mode.disallowed_types.contains(&"NUMBER") {
                    return Err(DbException::get(message::UNKNOWN_DATA_TYPE_1, &["NUMBER"]));
                }
                if !self.is_token(OPEN_PAREN) {
                    return Ok(Some(TypeInfo::get(vt::DECFLOAT, 40, -1, None)));
                }
                return Ok(Some(self.parse_numeric_type(false)?));
            }
            "NUMERIC" => return Ok(Some(self.parse_numeric_type(false)?)),
            "SMALLDATETIME" => return Ok(Some(self.parse_date_time_type(true)?)),
            "TIME" | "TIMESTAMP" => {
                let is_time = original == "TIME";
                let mut scale = -1;
                if self.read_if(OPEN_PAREN)? {
                    scale = self.read_non_negative_int()?;
                    if !is_time && self.read_if(COMMA)? {
                        scale = self.read_non_negative_int()?;
                    }
                    if scale > 9 {
                        return Err(DbException::get(message::INVALID_VALUE_SCALE, &[&scale.to_string(), "0", "9"]));
                    }
                    self.read_type(CLOSE_PAREN)?;
                }
                let mut ty = if is_time { vt::TIME } else { vt::TIMESTAMP };
                if self.read_if_seq(&[T::Type(WITH), T::Name("TIME"), T::Name("ZONE")])? {
                    ty = if is_time { vt::TIME_TZ } else { vt::TIMESTAMP_TZ };
                } else {
                    self.read_if_seq(&[T::Name("WITHOUT"), T::Name("TIME"), T::Name("ZONE")])?;
                }
                return Ok(Some(TypeInfo::get(ty, -1, scale, None)));
            }
            _ => {}
        }
        // domain names can't have multiple words without quotes
        if original_case.len() == original.len() && self.settings.current_schema_domains.contains(&original_case) {
            self.set_token_index(index);
            return Ok(None);
        }
        // DataType.getTypeByName(original, mode): the mode's own names first; then Mode.disallowedTypes
        let mode = self.settings.db_mode;
        let mode_type = mode.type_by_name_map.iter().find(|(n, _)| *n == original).map(|(_, t)| *t);
        let dt = match mode_type {
            // DataType.createNumeric (MONEY): neither precision nor scale may be given
            Some(m) if m.special_precision_scale => Some(DataTypeInfo {
                value_type: m.value_type,
                supports_precision: false,
                supports_scale: false,
                min_precision: m.precision,
                max_precision: m.precision,
                min_scale: m.scale,
                max_scale: m.scale,
            }),
            Some(m) => data_type_of(m.value_type),
            None => data_type_by_name(&original),
        };
        let Some(dt) = dt.filter(|_| !mode.disallowed_types.contains(&original.as_str())) else {
            return Err(DbException::get(message::UNKNOWN_DATA_TYPE_1, &[&original]));
        };
        let (mut precision, mut scale) = match mode_type {
            Some(m) if m.special_precision_scale => (m.precision, m.scale),
            _ => (-1i64, -1i32),
        };
        // SET IGNORECASE: VARCHAR is read as VARCHAR_IGNORECASE
        let dt = if self.settings.ignore_case && dt.value_type == vt::VARCHAR && original != "VARCHAR_CASESENSITIVE" {
            data_type_by_name("VARCHAR_IGNORECASE").unwrap_or(dt)
        } else {
            dt
        };
        let t = dt.value_type;
        if (dt.supports_precision || dt.supports_scale) && self.read_if(OPEN_PAREN)? {
            if !self.read_if_name("MAX")? {
                if dt.supports_precision {
                    precision = self.read_precision(t)?;
                    if precision > dt.max_precision
                        && (self.settings.quirks_mode || self.settings.truncate_large_length)
                        && matches!(
                            t,
                            vt::CHAR
                                | vt::VARCHAR
                                | vt::VARCHAR_IGNORECASE
                                | vt::BINARY
                                | vt::VARBINARY
                                | vt::JAVA_OBJECT
                                | vt::JSON
                        )
                    {
                        precision = dt.max_precision;
                    }
                    if precision < dt.min_precision || precision > dt.max_precision {
                        return Err(DbException::get(
                            message::INVALID_VALUE_PRECISION,
                            &[&precision.to_string(), &dt.min_precision.to_string(), &dt.max_precision.to_string()],
                        ));
                    }
                    if dt.supports_scale && self.read_if(COMMA)? {
                        scale = self.read_int()?;
                        if scale < dt.min_scale || scale > dt.max_scale {
                            return Err(DbException::get(
                                message::INVALID_VALUE_SCALE,
                                &[&scale.to_string(), &dt.min_scale.to_string(), &dt.max_scale.to_string()],
                            ));
                        }
                    }
                } else {
                    scale = self.read_int()?;
                    if scale < dt.min_scale || scale > dt.max_scale {
                        return Err(DbException::get(
                            message::INVALID_VALUE_SCALE,
                            &[&scale.to_string(), &dt.min_scale.to_string(), &dt.max_scale.to_string()],
                        ));
                    }
                }
            }
            self.read_type(CLOSE_PAREN)?;
        }
        // Mode.allNumericTypesHavePrecision (MySQL: INT(11), BIT(1)): the precision is read and ignored
        if self.settings.db_mode.all_numeric_types_have_precision
            && (crate::value::ops::is_numeric_type(t) || t == vt::BOOLEAN)
        {
            if self.read_if(OPEN_PAREN)? {
                self.read_non_negative_int()?;
                self.read_type(CLOSE_PAREN)?;
            }
            self.read_if_name("UNSIGNED")?;
        }
        Ok(Some(TypeInfo::get(t, precision, scale, None)))
    }

    fn parse_numeric_type(&mut self, decimal: bool) -> R<TypeInfo> {
        let mut precision = -1i64;
        let mut scale = -1i32;
        if self.read_if(OPEN_PAREN)? {
            precision = self.read_precision(vt::NUMERIC)?;
            if precision > crate::value::type_info::MAX_NUMERIC_PRECISION
                && (self.settings.quirks_mode || self.settings.truncate_large_length)
            {
                precision = crate::value::type_info::MAX_NUMERIC_PRECISION;
            }
            if precision < 1 || precision > crate::value::type_info::MAX_NUMERIC_PRECISION {
                return Err(DbException::get(
                    message::INVALID_VALUE_PRECISION,
                    &[&precision.to_string(), "1", "100000"],
                ));
            }
            if self.read_if(COMMA)? {
                scale = self.read_int()?;
                if !(0..=100_000).contains(&scale) {
                    return Err(DbException::get(message::INVALID_VALUE_SCALE, &[&scale.to_string(), "0", "100000"]));
                }
            }
            self.read_type(CLOSE_PAREN)?;
        } else if self.settings.db_mode.numeric_is_decfloat {
            return Ok(TypeInfo::get(vt::DECFLOAT, -1, -1, None));
        }
        Ok(TypeInfo::get(vt::NUMERIC, precision, scale, if decimal { Some(ExtTypeInfo::Decimal) } else { None }))
    }

    fn parse_date_time_type(&mut self, small: bool) -> R<TypeInfo> {
        let mut scale = -1;
        if small {
            scale = 0;
        } else if self.read_if(OPEN_PAREN)? {
            scale = self.read_non_negative_int()?;
            if scale > 9 {
                return Err(DbException::get(message::INVALID_VALUE_SCALE, &[&scale.to_string(), "0", "9"]));
            }
            self.read_type(CLOSE_PAREN)?;
        }
        Ok(TypeInfo::get(vt::TIMESTAMP, -1, scale, None))
    }

    fn read_precision(&mut self, value_type: i32) -> R<i64> {
        let mut p = self.read_positive_long()?;
        if self.current_token_type != IDENTIFIER || self.token().is_quoted() {
            return Ok(p);
        }
        let cur = self.current_token.clone().unwrap_or_default();
        if (value_type == vt::BLOB || value_type == vt::CLOB) && cur.len() == 1 {
            let mul: i64 = match cur.chars().next().unwrap().to_ascii_uppercase() {
                'K' => 1 << 10,
                'M' => 1 << 20,
                'G' => 1 << 30,
                'T' => 1 << 40,
                'P' => 1 << 50,
                _ => return Err(self.get_syntax_error()),
            };
            if p > i64::MAX / mul {
                return Err(DbException::get_invalid_value("precision", &format!("{p}{cur}")));
            }
            p *= mul;
            self.read()?;
            if self.current_token_type != IDENTIFIER || self.token().is_quoted() {
                return Ok(p);
            }
        }
        if matches!(value_type, vt::VARCHAR | vt::VARCHAR_IGNORECASE | vt::CLOB | vt::CHAR)
            && !self.read_if_name("CHARACTERS")?
            && !self.read_if_name("OCTETS")?
            && self.settings.db_mode.char_and_byte_length_units
            && !self.read_if_name_compat("CHAR")?
        {
            self.read_if_name_compat("BYTE")?;
        }
        Ok(p)
    }

    /// `parseColumnForTable(columnName, defaultNullable)`; the default nullability is applied by the caller.
    fn parse_column_for_table(&mut self, column_name: &str) -> R<ColumnDef> {
        let mut column;
        let mode = self.settings.db_mode;
        if mode.identity_data_type && self.read_if_name_compat("IDENTITY")? {
            column = ColumnDef::new(column_name, TypeDef { type_info: TypeInfo::BIGINT, domain: None });
            column.identity = Some((self.parse_compatibility_identity_options()?, false));
            column.primary_key = true;
        } else if mode.serial_data_types && self.read_if_name_compat("BIGSERIAL")? {
            column = ColumnDef::new(column_name, TypeDef { type_info: TypeInfo::BIGINT, domain: None });
            column.identity = Some((SequenceOptionsDef::default(), false));
        } else if mode.serial_data_types && self.read_if_name_compat("SERIAL")? {
            column = ColumnDef::new(column_name, TypeDef { type_info: TypeInfo::INTEGER, domain: None });
            column.identity = Some((SequenceOptionsDef::default(), false));
        } else {
            let t = self.parse_column_with_type()?;
            column = ColumnDef::new(column_name, t);
        }
        if self.read_if_name("INVISIBLE")? {
            column.visible = Some(false);
        } else if self.read_if_name("VISIBLE")? {
            column.visible = Some(true);
        }
        let mut default_on_null = false;
        let mut null_constraint = self.parse_not_null_constraint()?;
        'identity: {
            if column.identity.is_some() {
                break 'identity;
            }
            if self.read_if_compat(AS)? {
                column.generated_expression = Some(self.read_expression()?);
            } else if self.read_if(DEFAULT)? {
                if self.read_if2(T::Type(ON), T::Type(NULL))? {
                    default_on_null = true;
                    break 'identity;
                }
                column.default_expression = Some(self.read_expression()?);
            } else if self.read_if_name("GENERATED")? {
                let always = self.read_if_name("ALWAYS")?;
                if !always {
                    self.read_name("BY")?;
                    self.read_type(DEFAULT)?;
                }
                self.read_type(AS)?;
                if self.read_if_name("IDENTITY")? {
                    let mut options = SequenceOptionsDef::default();
                    if self.read_if(OPEN_PAREN)? {
                        self.parse_sequence_options(&mut options, false, false)?;
                        self.read_type(CLOSE_PAREN)?;
                    }
                    column.identity = Some((options, always));
                    break 'identity;
                } else if !always {
                    return Err(self.get_syntax_error());
                } else {
                    column.generated_expression = Some(self.read_expression()?);
                }
            }
            if column.generated_expression.is_none() && self.read_if2(T::Type(ON), T::Name("UPDATE"))? {
                column.on_update_expression = Some(self.read_expression()?);
            }
            if null_constraint.is_none() {
                null_constraint = self.parse_not_null_constraint()?;
            }
            if self.parse_compatibility_identity(&mut column)? && null_constraint.is_none() {
                null_constraint = self.parse_not_null_constraint()?;
            }
        }
        if null_constraint == Some(true) && column.identity.is_some() {
            return Err(DbException::get(message::COLUMN_MUST_NOT_BE_NULLABLE_1, &[&column.name]));
        }
        column.nullable = null_constraint;
        if !default_on_null {
            if self.read_if_seq(&[T::Type(DEFAULT), T::Type(ON), T::Type(NULL)])? {
                default_on_null = true;
            } else if self.read_if_name_compat("NULL_TO_DEFAULT")? {
                default_on_null = true;
            }
        }
        column.default_on_null = default_on_null;
        if column.generated_expression.is_none() && self.read_if_name("SEQUENCE")? {
            column.sequence = Some(self.read_sequence_name()?);
        }
        if self.read_if_name("SELECTIVITY")? {
            column.selectivity = Some(self.read_non_negative_int()?);
        }
        if self.settings.db_mode.my_sql_table_options {
            if self.read_if_name_compat("CHARACTER")? {
                self.read_if(SET)?;
                self.read_mysql_charset()?;
            }
            if self.read_if_name_compat("COLLATE")? {
                self.read_mysql_charset()?;
            }
        }
        if let Some(comment) = self.read_comment_if()? {
            column.comment = Some(comment);
        }
        Ok(column)
    }

    fn parse_compatibility_identity_options(&mut self) -> R<SequenceOptionsDef> {
        let mut options = SequenceOptionsDef::default();
        if self.read_if(OPEN_PAREN)? {
            options.start = Some(Expression::Value(Value::Bigint(self.read_long()?)));
            if self.read_if(COMMA)? {
                options.increment = Some(Expression::Value(Value::Bigint(self.read_long()?)));
            }
            self.read_type(CLOSE_PAREN)?;
        }
        Ok(options)
    }

    /// `parseCompatibilityIdentity(column, mode)`.
    fn parse_compatibility_identity(&mut self, column: &mut ColumnDef) -> R<bool> {
        let mode = self.settings.db_mode;
        if (mode.auto_increment_clause && self.read_if_name_compat("AUTO_INCREMENT")?)
            || (mode.identity_clause && self.read_if_name_compat("IDENTITY")?)
        {
            column.identity = Some((self.parse_compatibility_identity_options()?, false));
            return Ok(true);
        }
        Ok(false)
    }

    /// `parseNotNullConstraint()`: `Some(false)` for NOT NULL, `Some(true)` for NULL.
    fn parse_not_null_constraint(&mut self) -> R<Option<bool>> {
        let mut result = if self.read_if2(T::Type(NOT), T::Type(NULL))? {
            Some(false)
        } else if self.read_if_compat(NULL)? {
            Some(true)
        } else {
            return Ok(None);
        };
        if self.settings.db_mode.mode_enum == crate::engine::mode::ModeEnum::Oracle {
            // parseNotNullCompatibility
            if self.read_if_name_compat("ENABLE")? {
                if !self.read_if_name("VALIDATE")? && self.read_if_name("NOVALIDATE")? {
                    result = Some(true);
                }
            } else if self.read_if_name_compat("DISABLE")? {
                result = Some(true);
                if !self.read_if_name("VALIDATE")? {
                    self.read_if_name("NOVALIDATE")?;
                }
            }
        }
        Ok(result)
    }

    fn parse_sequence_options(
        &mut self,
        options: &mut SequenceOptionsDef,
        allow_data_type: bool,
        for_alter_column: bool,
    ) -> R<bool> {
        self.parse_sequence_options_for(options, false, allow_data_type, for_alter_column)
    }

    /// `parseSequenceOptions(options, command, allowDataType, forAlterColumn)`; `create` stands for a
    /// `CreateSequence` command.
    fn parse_sequence_options_for(
        &mut self,
        options: &mut SequenceOptionsDef,
        create: bool,
        allow_data_type: bool,
        for_alter_column: bool,
    ) -> R<bool> {
        let mut result = false;
        loop {
            if allow_data_type && self.read_if(AS)? {
                let t = self.parse_data_type()?;
                if !(vt::TINYINT..=vt::DECFLOAT).contains(&t.value_type) {
                    let mut b = String::from("CREATE SEQUENCE AS ");
                    t.get_sql(&mut b);
                    return Err(DbException::unsupported(&b));
                }
                options.data_type = Some(t);
            } else if self.read_if2(T::Name("START"), T::Type(WITH))?
                || (self.settings.db_mode.mode_enum == crate::engine::mode::ModeEnum::PostgreSql
                    && self.read_if_name_compat("START")?)
            {
                options.start = Some(self.read_expression()?);
            } else if self.read_if_name("RESTART")? {
                options.restart = Some(if self.read_if(WITH)? { self.read_expression()? } else { Expression::Default });
            } else if create && self.read_if_name("BELONGS_TO_TABLE")? {
                options.belongs_to_table = true;
            } else if create && self.read_if_compat(ORDER)? {
                // Oracle compatibility
            } else if for_alter_column {
                let index = self.token_index;
                if self.read_if(SET)? {
                    if !self.parse_basic_sequence_option(options)? {
                        self.set_token_index(index);
                        break;
                    }
                } else {
                    break;
                }
            } else if !self.parse_basic_sequence_option(options)? {
                break;
            }
            result = true;
        }
        Ok(result)
    }

    fn parse_basic_sequence_option(&mut self, options: &mut SequenceOptionsDef) -> R<bool> {
        if self.read_if_name("INCREMENT")? {
            self.read_if_name("BY")?;
            options.increment = Some(self.read_expression()?);
        } else if self.read_if_name("MINVALUE")? {
            options.min_value = Some(self.read_expression()?);
        } else if self.read_if_name("MAXVALUE")? {
            options.max_value = Some(self.read_expression()?);
        } else if self.read_if_name("CYCLE")? {
            options.cycle = Some(0);
        } else if self.read_if_name("NO")? {
            if self.read_if_name("MINVALUE")? {
                options.min_value = Some(Expression::Value(Value::Null));
            } else if self.read_if_name("MAXVALUE")? {
                options.max_value = Some(Expression::Value(Value::Null));
            } else if self.read_if_name("CYCLE")? {
                options.cycle = Some(1);
            } else if self.read_if_name("CACHE")? {
                options.cache = Some(Expression::Value(Value::Bigint(1)));
            } else {
                return Err(self.get_syntax_error());
            }
        } else if self.read_if_name("EXHAUSTED")? {
            options.cycle = Some(2);
        } else if self.read_if_name("CACHE")? {
            options.cache = Some(self.read_expression()?);
        } else if self.read_if_name_compat("NOMINVALUE")? {
            options.min_value = Some(Expression::Value(Value::Null));
        } else if self.read_if_name_compat("NOMAXVALUE")? {
            options.max_value = Some(Expression::Value(Value::Null));
        } else if self.read_if_name_compat("NOCYCLE")? {
            options.cycle = Some(1);
        } else if self.read_if_name_compat("NOCACHE")? {
            options.cache = Some(Expression::Value(Value::Bigint(1)));
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    // ---------------------------------------------------------------------------------------------------
    // CREATE / ALTER / DROP

    /// `parseCreateFunctionAlias(force)`.
    fn parse_create_function_alias(&mut self, force: bool) -> R<Statement> {
        let if_not_exists = self.read_if_not_exists()?;
        let name;
        if self.current_token_type == IDENTIFIER {
            name = self.read_identifier_with_schema()?;
        } else if crate::command::token::is_keyword(self.current_token_type) {
            name = self.current_token.clone().unwrap_or_default();
            self.read()?;
            self.schema_name = None;
        } else {
            self.add_expected("identifier");
            return Err(self.get_syntax_error());
        }
        let schema = self.schema_name.clone();
        let upper = crate::util::string_utils::to_upper_english(&name);
        if self.is_reserved_function_name(&upper) {
            return Err(DbException::get(message::FUNCTION_ALIAS_ALREADY_EXISTS_1, &[&name]));
        }
        let deterministic = self.read_if_name("DETERMINISTIC")?;
        // Compatibility with old versions of H2
        self.read_if_name_compat("NOBUFFER")?;
        if self.read_if(AS)? {
            self.read_string()?;
            return Err(DbException::unsupported("CREATE ALIAS ... AS (Java source)"));
        }
        self.read_type(FOR)?;
        // readStringOrIdentifier
        let method = if self.current_token_type != IDENTIFIER { self.read_string()? } else { self.read_identifier()? };
        Ok(Statement::CreateFunctionAlias {
            schema,
            name,
            if_not_exists,
            force,
            deterministic,
            java_class_method: method.replace(' ', ""),
        })
    }

    /// `parseCreateAggregate(force)`.
    fn parse_create_aggregate(&mut self, force: bool) -> R<Statement> {
        let if_not_exists = self.read_if_not_exists()?;
        let name = self.read_identifier_with_schema()?;
        let schema = self.schema_name.clone();
        let upper = crate::util::string_utils::to_upper_english(&name);
        // isKeyword(name) || BuiltinFunctions.isBuiltinFunction(database, upperName)
        //     || Aggregate.getAggregateType(upperName) != null
        let keyword =
            crate::command::token::get_token_type(&name, !self.settings.identifiers_to_upper, false) != IDENTIFIER;
        if keyword
            || BUILTIN_FUNCTIONS.contains(&format!(",{upper},"))
            || self.mode_function(&upper)
            || AggregateType::by_name(&upper).is_some()
        {
            return Err(DbException::get(message::FUNCTION_ALIAS_ALREADY_EXISTS_1, &[&name]));
        }
        self.read_type(FOR)?;
        // readStringOrIdentifier
        let class_name =
            if self.current_token_type != IDENTIFIER { self.read_string()? } else { self.read_identifier()? };
        Ok(Statement::CreateAggregate { schema, name, if_not_exists, force, class_name })
    }

    /// `parseCreateTrigger(force)`.
    fn parse_create_trigger(&mut self, force: bool) -> R<Statement> {
        use crate::schema::trigger_object::trigger_type;
        let if_not_exists = self.read_if_not_exists()?;
        let name = self.read_identifier_with_schema_default(None)?;
        let schema = self.schema_name.clone();
        if let Some(sc) = &schema {
            self.check_schema_exists(sc)?;
        }
        let (insteadof, before) = if self.read_if2(T::Name("INSTEAD"), T::Name("OF"))? {
            (true, true)
        } else if self.read_if_name("BEFORE")? {
            (false, true)
        } else {
            self.read_name("AFTER")?;
            (false, false)
        };
        let mut type_mask = 0;
        let mut on_rollback = false;
        let allow_or = self.settings.db_mode.mode_enum == crate::engine::mode::ModeEnum::PostgreSql;
        loop {
            if self.read_if_name("INSERT")? {
                type_mask |= trigger_type::INSERT;
            } else if self.read_if_name("UPDATE")? {
                type_mask |= trigger_type::UPDATE;
            } else if self.read_if_name("DELETE")? {
                type_mask |= trigger_type::DELETE;
            } else if self.read_if(SELECT)? {
                type_mask |= trigger_type::SELECT;
            } else if self.read_if_name("ROLLBACK")? {
                on_rollback = true;
            } else {
                return Err(self.get_syntax_error());
            }
            if !(self.read_if(COMMA)? || allow_or && self.read_if(OR)?) {
                break;
            }
        }
        self.read_type(ON)?;
        let table = self.read_identifier_with_schema()?;
        let table_schema = self.schema_name.clone();
        if let Some(sc) = &table_schema {
            self.check_schema_exists(sc)?;
        }
        // checkSchema(schema)
        if let Some(sc) = &schema {
            if *sc != table_schema.clone().unwrap_or_else(|| self.settings.current_schema.clone()) {
                return Err(DbException::get(message::SCHEMA_NAME_MUST_MATCH, &[]));
            }
        }
        let schema = schema.or_else(|| table_schema.clone());
        let mut row_based = false;
        if self.read_if2(T::Type(FOR), T::Name("EACH"))? {
            if self.read_if(ROW)? {
                row_based = true;
            } else {
                self.read_name("STATEMENT")?;
            }
        }
        let queue_size = if self.read_if_name("QUEUE")? {
            self.read_non_negative_int()?
        } else {
            crate::schema::trigger_object::DEFAULT_QUEUE_SIZE
        };
        let no_wait = self.read_if_name("NOWAIT")?;
        let class_name = if self.read_if(AS)? {
            // readString(): the source, a constant expression (STRINGDECODE('...') folds to one); never compiled
            self.read_expression()?;
            None
        } else {
            self.read_name("CALL")?;
            // readStringOrIdentifier
            Some(if self.current_token_type != IDENTIFIER { self.read_string()? } else { self.read_identifier()? })
        };
        Ok(Statement::CreateTrigger {
            schema,
            name,
            if_not_exists,
            force,
            insteadof,
            before,
            type_mask,
            on_rollback,
            table_schema,
            table,
            row_based,
            queue_size,
            no_wait,
            class_name,
        })
    }

    /// `parseExecuteSQLServer()`: `EXEC [[catalog.]schema.]name [argument, ...]` calls a function alias.
    fn parse_execute_sql_server(&mut self) -> R<Statement> {
        let mut schema = None;
        let mut name = self.read_identifier()?;
        if self.read_if(DOT)? {
            schema = Some(name);
            name = self.read_identifier()?;
            if self.read_if(DOT)? {
                self.check_database_name(schema.as_deref().unwrap_or_default())?;
                schema = Some(name);
                name = self.read_identifier()?;
            }
        }
        // getFunctionAliasWithinPath(name, schema != null ? database.getSchema(schema) : null)
        if let Some(sc) = &schema {
            self.check_schema_exists(sc)?;
        }
        let alias = self
            .find_function_alias(schema.as_deref(), &name)
            .ok_or_else(|| DbException::get(message::FUNCTION_NOT_FOUND_1, &[&name]))?;
        let mut args = Vec::new();
        if self.current_token_type != SEMICOLON && self.current_token_type != END_OF_INPUT {
            loop {
                args.push(self.read_expression()?);
                if !self.read_if(COMMA)? {
                    break;
                }
            }
        }
        Ok(Statement::Call(java_function(&alias, args)?))
    }

    /// `isReservedFunctionName(name)`: a keyword, an aggregate, or (unless built-in aliases may be overridden) a
    /// built-in function.
    fn is_reserved_function_name(&self, name: &str) -> bool {
        use crate::command::token as tk;
        let t = tk::get_token_type(name, false, false);
        if t != IDENTIFIER {
            if self.settings.allow_builtin_alias_override
                && matches!(
                    t,
                    tk::CURRENT_DATE
                        | tk::CURRENT_TIME
                        | tk::CURRENT_TIMESTAMP
                        | tk::DAY
                        | tk::HOUR
                        | tk::LOCALTIME
                        | tk::LOCALTIMESTAMP
                        | tk::MINUTE
                        | tk::MONTH
                        | tk::SECOND
                        | tk::YEAR
                )
            {
                return false;
            }
            return true;
        }
        AggregateType::by_name(name).is_some()
            || (!self.settings.allow_builtin_alias_override
                && (BUILTIN_FUNCTIONS.contains(&format!(",{name},")) || self.mode_function(name)))
    }

    fn parse_create(&mut self) -> R<Statement> {
        let or_replace = self.read_if2(T::Type(OR), T::Name("REPLACE"))?;
        let force = self.read_if_name("FORCE")?;
        if self.read_if_name("VIEW")? {
            return self.parse_create_view(force, or_replace);
        }
        if self.read_if_name("MATERIALIZED")? {
            return self.parse_create_materialized_view(force, or_replace);
        }
        if self.read_if_name("ALIAS")? {
            return self.parse_create_function_alias(force);
        }
        if self.read_if_name("SEQUENCE")? {
            // parseCreateSequence
            let if_not_exists = self.read_if_not_exists()?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            let mut options = SequenceOptionsDef::default();
            self.parse_sequence_options_for(&mut options, true, true, false)?;
            return Ok(Statement::CreateSequence { schema, name, if_not_exists, options });
        }
        if self.read_if(USER)? {
            return self.parse_create_user();
        }
        if self.read_if_name("ROLE")? {
            // parseCreateRole
            let if_not_exists = self.read_if_not_exists()?;
            let name = self.read_identifier()?;
            return Ok(Statement::CreateRole { name, if_not_exists });
        }
        if self.read_if_name("TRIGGER")? {
            return self.parse_create_trigger(force);
        }
        if self.read_if_name("SCHEMA")? {
            // parseCreateSchema
            let if_not_exists = self.read_if_not_exists()?;
            let (name, authorization) = if self.read_if(AUTHORIZATION)? {
                let a = self.read_identifier()?;
                (a.clone(), Some(a))
            } else {
                let n = self.read_identifier()?;
                let a = if self.read_if(AUTHORIZATION)? { Some(self.read_identifier()?) } else { None };
                (n, a)
            };
            if self.read_if(WITH)? {
                return Err(DbException::unsupported("table engine parameters"));
            }
            return Ok(Statement::CreateSchema { name, if_not_exists, authorization });
        }
        if self.read_if_name("CONSTANT")? {
            // parseCreateConstant
            let if_not_exists = self.read_if_not_exists()?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            if crate::command::token::is_keyword(crate::command::token::get_token_type(&name, false, true)) {
                return Err(DbException::get(message::CONSTANT_ALREADY_EXISTS_1, &[&name]));
            }
            self.read_type(VALUE)?;
            let value = self.read_expression()?;
            return Ok(Statement::CreateConstant { schema, name, if_not_exists, value });
        }
        if self.read_if_name("DOMAIN")? || self.read_if_name("TYPE")? || self.read_if_name_compat("DATATYPE")? {
            return self.parse_create_domain();
        }
        if self.read_if_name("AGGREGATE")? {
            return self.parse_create_aggregate(force);
        }
        if self.read_if_name("LINKED")? {
            return Err(DbException::unsupported("CREATE LINKED"));
        }
        let mut memory = false;
        let mut cached = false;
        if self.read_if_name("MEMORY")? {
            memory = true;
        } else if self.read_if_name("CACHED")? {
            cached = true;
        }
        // parseCreate: LOCAL / GLOBAL TEMPORARY TABLE, TEMP TABLE, TEMPORARY TABLE
        let temp_kind = if self.read_if2(T::Name("LOCAL"), T::Name("TEMPORARY"))? {
            Some(false)
        } else if self.read_if2(T::Name("GLOBAL"), T::Name("TEMPORARY"))? {
            Some(true)
        } else if self.read_if_name_compat("TEMP")? || self.read_if_name("TEMPORARY")? {
            // TEMP and TEMPORARY alone are GLOBAL TEMPORARY (parseCreateTable(true, true, cached))
            Some(true)
        } else {
            None
        };
        if let Some(global) = temp_kind {
            self.read_type(TABLE)?;
            if !cached && !memory {
                cached = true;
            }
            let Statement::CreateTable(mut c) = self.parse_create_table(cached, true)? else {
                return Err(DbException::internal("CREATE TABLE statement"));
            };
            c.temporary = true;
            c.global_temporary = global;
            // `declare global temporary table session.xy (...)`: the weird syntax means a local temporary table
            if global && c.schema.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("SESSION")) {
                c.schema = None;
                c.global_temporary = false;
            }
            return Ok(Statement::CreateTable(c));
        } else if self.read_if(TABLE)? {
            if !cached && !memory {
                cached = self.settings.default_table_cached;
            }
            return self.parse_create_table(cached, false);
        } else if self.read_if_name("SYNONYM")? {
            // parseCreateSynonym
            let if_not_exists = self.read_if_not_exists()?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            self.read_type(FOR)?;
            let for_name = self.read_identifier_with_schema()?;
            let for_schema = self.schema_name.clone();
            let comment = self.read_comment_if()?;
            return Ok(Statement::CreateSynonym {
                schema,
                name,
                for_schema,
                for_name,
                comment,
                if_not_exists,
                or_replace,
            });
        }
        let mut nulls_distinct = None;
        let mut hash = false;
        let mut spatial = false;
        let mut index_name = None;
        let mut if_not_exists = false;
        let mut old_schema = None;
        let mut primary_key = false;
        // CREATE PRIMARY KEY (in SYS: session.isQuirksMode() while the database starts)
        if self.settings.quirks_mode && self.read_if2(T::Type(PRIMARY), T::Type(KEY))? {
            if self.read_if_name("HASH")? {
                hash = true;
            }
            primary_key = true;
            if !self.is_token(ON) {
                if_not_exists = self.read_if_not_exists()?;
                index_name = Some(self.read_identifier_with_schema_default(None)?);
                old_schema = Some(self.schema_name.clone());
                // oldSchema = getSchema(): SCHEMA_NOT_FOUND_1 first
                if let Some(sc) = self.schema_name.clone() {
                    self.check_schema_exists(&sc)?;
                }
            }
        } else {
            if self.read_if(UNIQUE)? {
                nulls_distinct = Some(self.read_nulls_distinct(self.mode_nulls_distinct())?);
            }
            if self.read_if_name_compat("HASH")? {
                hash = true;
            } else if nulls_distinct.is_none() && self.read_if_name("SPATIAL")? {
                spatial = true;
            }
            self.read_name("INDEX")?;
            if !self.is_token(ON) {
                if_not_exists = self.read_if_not_exists()?;
                index_name = Some(self.read_identifier_with_schema_default(None)?);
                old_schema = Some(self.schema_name.clone());
                // oldSchema = getSchema(): SCHEMA_NOT_FOUND_1 first
                if let Some(sc) = self.schema_name.clone() {
                    self.check_schema_exists(&sc)?;
                }
            }
        }
        self.read_type(ON)?;
        let table_name = self.read_identifier_with_schema()?;
        if let Some(old) = old_schema {
            if old.is_some() && old != self.schema_name {
                return Err(DbException::get(message::SCHEMA_NAME_MUST_MATCH, &[]));
            }
        }
        let comment = self.read_comment_if()?;
        if !self.read_if(OPEN_PAREN)? {
            if hash || spatial {
                return Err(self.get_syntax_error());
            }
            if self.current_token_type != USING {
                return Err(self.get_syntax_error());
            }
            self.read()?;
            if self.read_if_name("BTREE")? {
            } else if self.read_if_name("HASH")? {
                hash = true;
            } else {
                self.read_name("RTREE")?;
                spatial = true;
            }
            self.read_type(OPEN_PAREN)?;
        }
        let columns;
        let mut unique_column_count = 0;
        if spatial {
            columns = vec![IndexColumnDef { name: self.read_identifier()?, sort_type: 0 }];
            if nulls_distinct.is_some() {
                unique_column_count = 1;
            }
            self.read_type(CLOSE_PAREN)?;
        } else {
            let mut cols = self.parse_index_column_list()?;
            if nulls_distinct.is_some() {
                unique_column_count = cols.len();
                if self.read_if_name("INCLUDE")? {
                    self.read_type(OPEN_PAREN)?;
                    cols.extend(self.parse_index_column_list()?);
                }
            } else if primary_key {
                unique_column_count = cols.len();
            }
            columns = cols;
        }
        Ok(Statement::CreateIndex(CreateIndex {
            schema: self.schema_name.clone(),
            index_name,
            table_name,
            if_not_exists,
            if_table_exists: false,
            primary_key,
            unique: nulls_distinct,
            unique_column_count,
            hash,
            spatial,
            columns,
            comment,
        }))
    }

    /// `database.getMode().nullsDistinct`.
    fn mode_nulls_distinct(&self) -> NullsDistinct {
        use crate::engine::mode::ModeNullsDistinct as M;
        match self.settings.db_mode.nulls_distinct {
            M::Distinct => NullsDistinct::Distinct,
            M::AllDistinct => NullsDistinct::AllDistinct,
            M::NotDistinct => NullsDistinct::NotDistinct,
        }
    }

    fn read_nulls_distinct(&mut self, default: NullsDistinct) -> R<NullsDistinct> {
        if self.read_if_name("NULLS")? {
            if self.read_if(DISTINCT)? {
                return Ok(NullsDistinct::Distinct);
            }
            if self.read_if2(T::Type(NOT), T::Type(DISTINCT))? {
                return Ok(NullsDistinct::NotDistinct);
            }
            if self.read_if2(T::Type(ALL), T::Type(DISTINCT))? {
                return Ok(NullsDistinct::AllDistinct);
            }
            return Err(self.get_syntax_error());
        }
        Ok(default)
    }

    fn parse_create_table(&mut self, persist_indexes: bool, temp: bool) -> R<Statement> {
        let if_not_exists = self.read_if_not_exists()?;
        let table_name = self.read_identifier_with_schema()?;
        let schema = self.schema_name.clone();
        let mut command = CreateTable {
            schema: schema.clone(),
            table_name: table_name.clone(),
            if_not_exists,
            temporary: false,
            global_temporary: false,
            on_commit_drop: false,
            on_commit_truncate: false,
            transactional: false,
            persist_indexes,
            persist_data: true,
            comment: self.read_comment_if()?,
            columns: Vec::new(),
            constraints: Vec::new(),
            indexes: Vec::new(),
            table_engine: None,
            query: None,
            with_no_data: false,
        };
        if self.read_if(OPEN_PAREN)? && !self.read_if(CLOSE_PAREN)? {
            loop {
                self.parse_table_column_definition(
                    &mut command.columns,
                    &mut command.constraints,
                    &mut command.indexes,
                    &schema,
                    &table_name,
                    true,
                )?;
                if !self.read_if_more()? {
                    break;
                }
            }
        }
        if self.settings.db_mode.my_sql_table_options {
            self.parse_create_table_mysql_table_options(&mut command)?;
        }
        if self.read_if_name("ENGINE")? {
            command.table_engine = Some(self.read_identifier()?);
        }
        if self.read_if(WITH)? {
            return Err(DbException::unsupported("table engine parameters"));
        }
        if temp {
            // `ON COMMIT [DROP | DELETE ROWS]`, else `NOT PERSISTENT` or `NOT LOGGED` (the latter accepted and ignored)
            if self.read_if2(T::Type(ON), T::Name("COMMIT"))? {
                if self.read_if_name("DROP")? {
                    command.on_commit_drop = true;
                } else if self.read_if_name("DELETE")? {
                    self.read_name("ROWS")?;
                    command.on_commit_truncate = true;
                }
            } else if self.read_if(NOT)? {
                if self.read_if_name("PERSISTENT")? {
                    command.persist_data = false;
                } else {
                    self.read_name("LOGGED")?;
                }
            }
            // `TRANSACTIONAL` (H2 records it for temporary tables; MVStore tables are transactional anyway)
            if self.read_if_name("TRANSACTIONAL")? {
                command.transactional = true;
            }
        } else if !persist_indexes && self.read_if2(T::Type(NOT), T::Name("PERSISTENT"))? {
            command.persist_data = false;
        }
        if self.read_if(AS)? {
            self.read_if_name("SORTED")?;
            command.query = Some(Box::new(self.parse_query()?));
            if self.read_if(WITH)? {
                command.with_no_data = self.read_if_name("NO")?;
                self.read_name("DATA")?;
            }
        }
        Ok(Statement::CreateTable(command))
    }

    /// `parseCreateTableMySQLTableOptions`.
    fn parse_create_table_mysql_table_options(&mut self, command: &mut CreateTable) -> R<()> {
        let mut require_next = false;
        loop {
            if self.read_if_name_compat("AUTO_INCREMENT")? {
                self.read_if(EQUAL)?;
                let value = self.read_expression()?;
                let mut done = false;
                if let Some(pk) =
                    command.constraints.iter().find(|k| matches!(k.kind, ConstraintKind::PrimaryKey { .. }))
                {
                    'set: for ic in pk.columns.iter().flatten() {
                        for column in command.columns.iter_mut() {
                            if column.name == ic.name {
                                if let Some((options, _)) = &mut column.identity {
                                    options.start = Some(value.clone());
                                    done = true;
                                    break 'set;
                                }
                            }
                        }
                    }
                }
                if !done {
                    return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &["AUTO_INCREMENT PRIMARY KEY"]));
                }
            } else if self.read_if_compat(DEFAULT)? {
                if !self.read_if2(T::Name("CHARACTER"), T::Type(SET))? {
                    self.read_if_name("CHARSET")?;
                    self.read_if_name("COLLATE")?;
                }
                self.read_mysql_charset()?;
            } else if self.read_if_name_compat("CHARACTER")? {
                self.read_type(SET)?;
                self.read_mysql_charset()?;
            } else if self.read_if_name_compat("COLLATE")? || self.read_if_name_compat("CHARSET")? {
                self.read_mysql_charset()?;
            } else if self.read_if_name_compat("COMMENT")? {
                self.read_if(EQUAL)?;
                command.comment = Some(self.read_string()?);
            } else if self.read_if_name_compat("ENGINE")? || self.read_if_name_compat("ROW_FORMAT")? {
                self.read_if(EQUAL)?;
                self.read_identifier()?;
            } else if require_next {
                return Err(self.get_syntax_error());
            } else {
                break;
            }
            require_next = self.read_if(COMMA)?;
        }
        Ok(())
    }

    /// `readMySQLCharset`.
    fn read_mysql_charset(&mut self) -> R<()> {
        self.read_if(EQUAL)?;
        self.read_identifier()?;
        Ok(())
    }

    fn parse_table_column_definition(
        &mut self,
        columns: &mut Vec<ColumnDef>,
        constraints: &mut Vec<AddConstraint>,
        indexes: &mut Vec<(usize, CreateIndex)>,
        schema: &Option<String>,
        table_name: &str,
        for_create_table: bool,
    ) -> R<()> {
        match self.parse_table_constraint_or_index(table_name, schema, false)? {
            Some(TableElement::Constraint(c)) => {
                constraints.push(c);
                return Ok(());
            }
            Some(TableElement::Index(i)) => {
                indexes.push((constraints.len(), i));
                return Ok(());
            }
            None => {}
        }
        let column_name = self.read_identifier()?;
        if for_create_table && (self.current_token_type == COMMA || self.current_token_type == CLOSE_PAREN) {
            columns.push(ColumnDef::new(&column_name, TypeDef { type_info: TypeInfo::UNKNOWN, domain: None }));
            return Ok(());
        }
        let mut column = self.parse_column_for_table(&column_name)?;
        if column.identity.is_some() && column.primary_key {
            column.primary_key = false;
            constraints.push(self.constraint(
                schema,
                table_name,
                ConstraintKind::PrimaryKey { hash: false },
                vec![IndexColumnDef { name: column.name.clone(), sort_type: 0 }],
            ));
        }
        self.read_column_constraints(constraints, schema, table_name, &mut column)?;
        columns.push(column);
        Ok(())
    }

    fn constraint(
        &self,
        schema: &Option<String>,
        table_name: &str,
        kind: ConstraintKind,
        columns: Vec<IndexColumnDef>,
    ) -> AddConstraint {
        AddConstraint {
            schema: schema.clone(),
            table_name: table_name.to_string(),
            if_table_exists: false,
            if_not_exists: false,
            constraint_name: None,
            comment: None,
            kind,
            columns: Some(columns),
            index: None,
            check_existing: false,
        }
    }

    fn read_column_constraints(
        &mut self,
        constraints: &mut Vec<AddConstraint>,
        schema: &Option<String>,
        table_name: &str,
        column: &mut ColumnDef,
    ) -> R<()> {
        let mut comment = column.comment.clone();
        let mut has_primary_key = false;
        let mut has_not_null = false;
        loop {
            let constraint_name;
            if self.read_if(CONSTRAINT)? {
                constraint_name = Some(self.read_identifier()?);
            } else if comment.is_none() {
                comment = self.read_comment_if()?;
                if comment.is_some() {
                    column.comment = comment.clone();
                    continue;
                }
                constraint_name = None;
            } else {
                constraint_name = None;
            }
            let this_column = vec![IndexColumnDef { name: column.name.clone(), sort_type: 0 }];
            if !has_primary_key && self.read_if2(T::Type(PRIMARY), T::Type(KEY))? {
                has_primary_key = true;
                let hash = self.read_if_name("HASH")?;
                let mut pk = self.constraint(schema, table_name, ConstraintKind::PrimaryKey { hash }, this_column);
                pk.constraint_name = constraint_name;
                constraints.push(pk);
            } else if self.read_if(UNIQUE)? {
                let nulls_distinct = self.read_nulls_distinct(self.mode_nulls_distinct())?;
                let mut u = self.constraint(schema, table_name, ConstraintKind::Unique { nulls_distinct }, this_column);
                u.constraint_name = constraint_name;
                constraints.push(u);
            } else if !has_not_null && {
                let n = self.parse_not_null_constraint()?;
                if let Some(nullable) = n {
                    has_not_null = true;
                    if nullable && column.identity.is_some() {
                        return Err(DbException::get(message::COLUMN_MUST_NOT_BE_NULLABLE_1, &[&column.name]));
                    }
                    column.nullable = Some(nullable);
                }
                n.is_some()
            } {
            } else if self.read_if(CHECK)? {
                let e = self.read_expression()?;
                let mut c = self.constraint(schema, table_name, ConstraintKind::Check(e), Vec::new());
                c.columns = None;
                c.constraint_name = constraint_name;
                constraints.push(c);
            } else if self.read_if_name("REFERENCES")? {
                let kind = self.parse_references(schema)?;
                let mut c = self.constraint(schema, table_name, kind, this_column);
                c.constraint_name = constraint_name;
                constraints.push(c);
            } else if constraint_name.is_none() {
                if column.identity.is_some() || !self.parse_compatibility_identity(column)? {
                    return Ok(());
                }
            } else {
                return Err(self.get_syntax_error());
            }
        }
    }

    fn parse_references(&mut self, schema: &Option<String>) -> R<ConstraintKind> {
        let (ref_schema, ref_table, ref_columns) = if self.read_if(OPEN_PAREN)? {
            (schema.clone(), None, Some(self.parse_index_column_list()?))
        } else {
            let name = self.read_identifier_with_schema_default(schema.clone())?;
            let cols = if self.read_if(OPEN_PAREN)? { Some(self.parse_index_column_list()?) } else { None };
            (self.schema_name.clone(), Some(name), cols)
        };
        let mut ref_index = None;
        if self.read_if_name("INDEX")? {
            ref_index = Some(self.read_identifier_with_schema()?);
        }
        let mut delete_action = ConstraintAction::Restrict;
        let mut update_action = ConstraintAction::Restrict;
        while self.read_if(ON)? {
            if self.read_if_name("DELETE")? {
                delete_action = self.parse_action()?;
            } else {
                self.read_name("UPDATE")?;
                update_action = self.parse_action()?;
            }
        }
        if !self.read_if2(T::Type(NOT), T::Name("DEFERRABLE"))? {
            self.read_if_name("DEFERRABLE")?;
        }
        Ok(ConstraintKind::Referential { ref_schema, ref_table, ref_columns, ref_index, delete_action, update_action })
    }

    fn parse_action(&mut self) -> R<ConstraintAction> {
        if let Some(a) = self.parse_cascade_or_restrict()? {
            return Ok(a);
        }
        if self.read_if2(T::Name("NO"), T::Name("ACTION"))? {
            return Ok(ConstraintAction::Restrict);
        }
        self.read_type(SET)?;
        if self.read_if(NULL)? {
            return Ok(ConstraintAction::SetNull);
        }
        self.read_type(DEFAULT)?;
        Ok(ConstraintAction::SetDefault)
    }

    fn parse_cascade_or_restrict(&mut self) -> R<Option<ConstraintAction>> {
        if self.read_if_name("CASCADE")? {
            Ok(Some(ConstraintAction::Cascade))
        } else if self.read_if_name("RESTRICT")? {
            Ok(Some(ConstraintAction::Restrict))
        } else {
            Ok(None)
        }
    }

    /// `parseTableConstraintIf`.
    /// `parseTableConstraintIf`: a constraint, or the MySQL `KEY` / `INDEX` definition of a table.
    fn parse_table_constraint_or_index(
        &mut self,
        table_name: &str,
        schema: &Option<String>,
        if_table_exists: bool,
    ) -> R<Option<TableElement>> {
        if self.settings.db_mode.index_definition_in_create_table {
            let start = self.token_index;
            if self.read_if_compat(KEY)? || self.read_if_name_compat("INDEX")? {
                // need to read ahead, as it could be a column name
                let is_type = matches!(self.read_if_data_type1(), Ok(Some(_)));
                self.set_token_index(start);
                if !is_type {
                    self.read()?;
                    let mut index_name = None;
                    if !self.read_if(OPEN_PAREN)? {
                        index_name = Some(self.read_identifier()?);
                        self.read_type(OPEN_PAREN)?;
                    }
                    let columns = self.parse_index_column_list()?;
                    if self.read_if(USING)? {
                        self.read_name("BTREE")?;
                    }
                    return Ok(Some(TableElement::Index(CreateIndex {
                        schema: schema.clone(),
                        index_name,
                        table_name: table_name.to_string(),
                        if_not_exists: false,
                        if_table_exists,
                        primary_key: false,
                        unique: None,
                        unique_column_count: 0,
                        hash: false,
                        spatial: false,
                        columns,
                        comment: None,
                    })));
                }
            }
        }
        Ok(self.parse_table_constraint_if(table_name, schema, if_table_exists)?.map(TableElement::Constraint))
    }

    fn parse_table_constraint_if(
        &mut self,
        table_name: &str,
        schema: &Option<String>,
        if_table_exists: bool,
    ) -> R<Option<AddConstraint>> {
        let mut constraint_name = None;
        let mut comment = None;
        let mut if_not_exists = false;
        if self.read_if(CONSTRAINT)? {
            if_not_exists = self.read_if_not_exists()?;
            constraint_name = Some(self.read_identifier_with_schema_default(schema.clone())?);
            if schema.is_some() && self.schema_name != *schema {
                return Err(DbException::get(message::SCHEMA_NAME_MUST_MATCH, &[]));
            }
            comment = self.read_comment_if()?;
        }
        let mut c;
        match self.current_token_type {
            PRIMARY => {
                self.read()?;
                self.read_type(KEY)?;
                let hash = self.read_if_name("HASH")?;
                self.read_type(OPEN_PAREN)?;
                let cols = self.parse_index_column_list()?;
                c = self.constraint(schema, table_name, ConstraintKind::PrimaryKey { hash }, cols);
                if self.read_if_name("INDEX")? {
                    c.index = Some(self.read_identifier_with_schema()?);
                }
            }
            UNIQUE => {
                self.read()?;
                let nulls_distinct = self.read_nulls_distinct(self.mode_nulls_distinct())?;
                // MySQL compatibility
                let compatibility = self.settings.db_mode.index_definition_in_create_table;
                if compatibility {
                    if !self.read_if_compat(KEY)? {
                        self.read_if_name_compat("INDEX")?;
                    }
                    if !self.is_token(OPEN_PAREN) {
                        constraint_name = Some(self.read_identifier()?);
                    }
                }
                self.read_type(OPEN_PAREN)?;
                let cols = if self.read_if2(T::Type(VALUE), T::Type(CLOSE_PAREN))? {
                    None
                } else {
                    Some(self.parse_index_column_list()?)
                };
                c = self.constraint(schema, table_name, ConstraintKind::Unique { nulls_distinct }, Vec::new());
                c.columns = cols;
                if self.read_if_name("INDEX")? {
                    c.index = Some(self.read_identifier_with_schema()?);
                }
                if compatibility && self.read_if(USING)? {
                    self.read_name("BTREE")?;
                }
            }
            FOREIGN => {
                self.read()?;
                self.read_type(KEY)?;
                self.read_type(OPEN_PAREN)?;
                let cols = self.parse_index_column_list()?;
                let mut index = None;
                if self.read_if_name("INDEX")? {
                    index = Some(self.read_identifier_with_schema()?);
                }
                self.read_name("REFERENCES")?;
                let kind = self.parse_references(schema)?;
                c = self.constraint(schema, table_name, kind, cols);
                c.index = index;
            }
            CHECK => {
                self.read()?;
                let e = self.read_expression()?;
                c = self.constraint(schema, table_name, ConstraintKind::Check(e), Vec::new());
                c.columns = None;
            }
            _ => {
                if constraint_name.is_none() {
                    return Ok(None);
                }
                if self.expected_list.is_some() {
                    self.add_multiple_expected(&[PRIMARY, UNIQUE, FOREIGN, CHECK]);
                }
                return Err(self.get_syntax_error());
            }
        }
        if !matches!(c.kind, ConstraintKind::PrimaryKey { .. }) {
            if self.read_if_name("NOCHECK")? {
                c.check_existing = false;
            } else {
                self.read_if(CHECK)?;
                c.check_existing = true;
            }
        }
        c.if_table_exists = if_table_exists;
        c.if_not_exists = if_not_exists;
        c.constraint_name = constraint_name;
        c.comment = comment;
        Ok(Some(c))
    }

    fn parse_alter(&mut self) -> R<Statement> {
        if self.read_if(TABLE)? {
            return self.parse_alter_table();
        } else if self.read_if(USER)? {
            return self.parse_alter_user();
        }
        if self.read_if_name("INDEX")? {
            // parseAlterIndex
            let if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            self.read_name("RENAME")?;
            self.read_type(TO)?;
            let new_name = self.read_identifier_with_schema_default(schema.clone())?;
            if schema.is_some() && self.schema_name != schema {
                return Err(DbException::get(message::SCHEMA_NAME_MUST_MATCH, &[]));
            }
            return Ok(Statement::RenameIndex { schema, name, if_exists, new_name });
        }
        if self.read_if_name("SCHEMA")? {
            // parseAlterSchema
            let if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            self.read_name("RENAME")?;
            self.read_type(TO)?;
            let new_name = self.read_identifier_with_schema()?;
            return Ok(Statement::RenameSchema { name, if_exists, new_name });
        }
        if self.read_if_name("SEQUENCE")? {
            // parseAlterSequence
            let if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            let mut options = SequenceOptionsDef::default();
            self.parse_sequence_options(&mut options, false, false)?;
            return Ok(Statement::AlterSequence { schema, name, if_exists, options });
        }
        if self.read_if_name("VIEW")? {
            // parseAlterView
            let if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            if self.read_if2(T::Name("RENAME"), T::Type(TO))? {
                let new_name = self.read_identifier_with_schema_default(schema.clone())?;
                if self.schema_name != schema && self.schema_name.is_some() && schema.is_some() {
                    return Err(DbException::get(message::SCHEMA_NAME_MUST_MATCH, &[]));
                }
                return Ok(Statement::AlterViewRename { schema, name, if_exists, new_name });
            }
            self.read_name("RECOMPILE")?;
            return Ok(Statement::AlterViewRecompile { schema, name, if_exists });
        }
        if self.read_if_name("DOMAIN")? {
            return self.parse_alter_domain();
        }
        Err(self.get_syntax_error())
    }

    /// `readExpression()` with `parseDomainConstraint` set.
    fn read_domain_constraint_expression(&mut self) -> R<Expression> {
        self.parse_domain_constraint = true;
        let r = self.read_expression();
        self.parse_domain_constraint = false;
        r
    }

    /// `parseCreateDomain()`.
    fn parse_create_domain(&mut self) -> R<Statement> {
        let if_not_exists = self.read_if_not_exists()?;
        let name = self.read_identifier_with_schema()?;
        let schema = self.schema_name.clone();
        self.read_if(AS)?;
        let type_def = match self.read_if_data_type()? {
            Some(t) => TypeDef { type_info: t, domain: None },
            None => {
                let parent = self.read_identifier_with_schema()?;
                let parent_schema = self.schema_name.clone();
                self.schema_name = schema.clone();
                TypeDef { type_info: TypeInfo::UNKNOWN, domain: Some((parent_schema, parent)) }
            }
        };
        let default_expression = if self.read_if(DEFAULT)? { Some(self.read_expression()?) } else { None };
        let on_update_expression =
            if self.read_if2(T::Type(ON), T::Name("UPDATE"))? { Some(self.read_expression()?) } else { None };
        // compatibility with 1.4.200 and older versions
        if self.read_if_name_compat("SELECTIVITY")? {
            self.read_non_negative_int()?;
        }
        let comment = self.read_comment_if()?;
        let mut constraints = Vec::new();
        loop {
            let constraint_name = if self.read_if(CONSTRAINT)? {
                let n = self.read_identifier()?;
                self.read_type(CHECK)?;
                Some(n)
            } else if self.read_if(CHECK)? {
                None
            } else {
                break;
            };
            constraints.push((constraint_name, self.read_domain_constraint_expression()?));
        }
        Ok(Statement::CreateDomain {
            schema,
            name,
            if_not_exists,
            type_def,
            default_expression,
            on_update_expression,
            comment,
            constraints,
        })
    }

    /// `parseAlterDomain()`.
    fn parse_alter_domain(&mut self) -> R<Statement> {
        let if_domain_exists = self.read_if_exists(false)?;
        let domain = self.read_identifier_with_schema()?;
        let schema = self.schema_name.clone();
        let check_schema = |p: &Self| -> R<()> {
            if schema.is_some() && p.schema_name != schema {
                return Err(DbException::get(message::SCHEMA_NAME_MUST_MATCH, &[]));
            }
            Ok(())
        };
        if self.read_if_name("ADD")? {
            let mut if_not_exists = false;
            let mut constraint_name = None;
            let mut comment = None;
            if self.read_if(CONSTRAINT)? {
                if_not_exists = self.read_if_not_exists()?;
                constraint_name = Some(self.read_identifier_with_schema_default(schema.clone())?);
                check_schema(self)?;
                comment = self.read_comment_if()?;
            }
            self.read_type(CHECK)?;
            let expression = self.read_domain_constraint_expression()?;
            let check_existing = if self.read_if_name("NOCHECK")? {
                false
            } else {
                self.read_if(CHECK)?;
                true
            };
            return Ok(Statement::AlterDomainAddConstraint {
                schema,
                domain,
                if_domain_exists,
                constraint_name,
                if_not_exists,
                expression,
                comment,
                check_existing,
            });
        } else if self.read_if_name("DROP")? {
            if self.read_if(CONSTRAINT)? {
                let if_exists = self.read_if_exists(false)?;
                let constraint_name = self.read_identifier_with_schema_default(schema.clone())?;
                check_schema(self)?;
                return Ok(Statement::AlterDomainDropConstraint {
                    schema,
                    domain,
                    if_domain_exists,
                    constraint_name,
                    if_exists,
                });
            } else if self.read_if(DEFAULT)? {
                return Ok(Statement::AlterDomainExpressions {
                    schema,
                    domain,
                    if_domain_exists,
                    on_update: false,
                    expression: None,
                });
            } else if self.read_if2(T::Type(ON), T::Name("UPDATE"))? {
                return Ok(Statement::AlterDomainExpressions {
                    schema,
                    domain,
                    if_domain_exists,
                    on_update: true,
                    expression: None,
                });
            }
        } else if self.read_if_name("RENAME")? {
            if self.read_if(CONSTRAINT)? {
                let old_name = self.read_identifier_with_schema_default(schema.clone())?;
                check_schema(self)?;
                self.read_type(TO)?;
                let new_name = self.read_identifier()?;
                return Ok(Statement::AlterDomainRenameConstraint {
                    schema,
                    domain,
                    if_domain_exists,
                    old_name,
                    new_name,
                });
            }
            self.read_type(TO)?;
            let new_name = self.read_identifier_with_schema_default(schema.clone())?;
            check_schema(self)?;
            return Ok(Statement::AlterDomainRename { schema, domain, if_domain_exists, new_name });
        } else {
            self.read_type(SET)?;
            if self.read_if(DEFAULT)? {
                let e = self.read_expression()?;
                return Ok(Statement::AlterDomainExpressions {
                    schema,
                    domain,
                    if_domain_exists,
                    on_update: false,
                    expression: Some(e),
                });
            } else if self.read_if2(T::Type(ON), T::Name("UPDATE"))? {
                let e = self.read_expression()?;
                return Ok(Statement::AlterDomainExpressions {
                    schema,
                    domain,
                    if_domain_exists,
                    on_update: true,
                    expression: Some(e),
                });
            }
        }
        Err(self.get_syntax_error())
    }

    fn parse_alter_table(&mut self) -> R<Statement> {
        let if_table_exists = self.read_if_exists(false)?;
        let table_name = self.read_identifier_with_schema()?;
        let schema = self.schema_name.clone();
        if self.read_if_name("ADD")? {
            match self.parse_table_constraint_or_index(&table_name, &schema, if_table_exists)? {
                Some(TableElement::Constraint(c)) => return Ok(Statement::AddConstraint(c)),
                Some(TableElement::Index(i)) => return Ok(Statement::CreateIndex(i)),
                None => {}
            }
            return self.parse_alter_table_add_column(table_name, schema, if_table_exists);
        } else if self.read_if(SET)? {
            // parseAlterTableSet
            self.read_name("REFERENTIAL_INTEGRITY")?;
            let value = self.read_boolean_setting()?;
            let check = if self.read_if(CHECK)? {
                Some(true)
            } else if self.read_if_name("NOCHECK")? {
                Some(false)
            } else {
                None
            };
            return Ok(Statement::AlterTableSetReferentialIntegrity {
                schema,
                table: table_name,
                if_exists: if_table_exists,
                value,
                check,
            });
        } else if self.read_if_name("RENAME")? {
            return self.parse_alter_table_rename(table_name, schema, if_table_exists);
        } else if self.read_if_name("DROP")? {
            return self.parse_alter_table_drop(table_name, schema, if_table_exists);
        } else if self.read_if_name("ALTER")? {
            return self.parse_alter_table_alter(table_name, schema, if_table_exists);
        }
        let mode = self.settings.db_mode;
        if mode.alter_table_extensions_my_sql || mode.alter_table_modify_column {
            return self.parse_alter_table_compatibility(table_name, schema, if_table_exists);
        }
        Err(self.get_syntax_error())
    }

    /// `parseAlterTableCompatibility`.
    fn parse_alter_table_compatibility(
        &mut self,
        table_name: String,
        schema: Option<String>,
        if_table_exists: bool,
    ) -> R<Statement> {
        let mode = self.settings.db_mode;
        if mode.alter_table_extensions_my_sql {
            if self.read_if_name_compat("AUTO_INCREMENT")? {
                self.read_if(EQUAL)?;
                let restart = self.read_expression()?;
                return Ok(self.alter_column(
                    &schema,
                    &table_name,
                    if_table_exists,
                    AlterColumnKind::AutoIncrement { restart },
                ));
            } else if self.read_if_name_compat("CHANGE")? {
                self.read_if_name("COLUMN")?;
                let old_name = self.read_identifier()?;
                let new_name = self.read_identifier()?;
                // the new column type is ignored
                self.parse_column_for_table(&new_name)?;
                return Ok(Statement::RenameColumn {
                    schema,
                    table_name,
                    if_table_exists,
                    if_exists: false,
                    old_name,
                    new_name,
                });
            } else if self.read_if_name_compat("CONVERT")? {
                self.read_if(TO)?;
                self.read_if_name("CHARACTER")?;
                self.read_if(SET)?;
                self.read_if(EQUAL)?;
                self.read_identifier()?;
                if self.read_if_name("COLLATE")? {
                    self.read_if(EQUAL)?;
                    self.read_identifier()?;
                }
                return Ok(Statement::NoOperation);
            }
        }
        if mode.alter_table_modify_column && self.read_if_name_compat("MODIFY")? {
            self.read_if_name("COLUMN")?;
            let bracket = self.read_if(OPEN_PAREN)?;
            let column = self.read_identifier()?;
            let kind = match self.parse_not_null_constraint()? {
                Some(true) => AlterColumnKind::DropNotNull { column, if_exists: false },
                Some(false) => AlterColumnKind::NotNull { column, if_exists: false },
                None => {
                    let new_column = self.parse_column_for_table(&column)?;
                    AlterColumnKind::ChangeType {
                        column,
                        if_exists: false,
                        new_column,
                        preserve_not_null: mode.alter_table_modify_column_preserve_nullability,
                    }
                }
            };
            let mut st = self.alter_column(&schema, &table_name, if_table_exists, kind);
            if matches!(&st, Statement::AlterColumn(AlterColumn { kind: AlterColumnKind::ChangeType { .. }, .. })) {
                self.parse_alter_column_using_if(&mut st)?;
            }
            if bracket {
                self.read_type(CLOSE_PAREN)?;
            }
            return Ok(st);
        }
        Err(self.get_syntax_error())
    }

    fn alter_column(
        &self,
        schema: &Option<String>,
        table_name: &str,
        if_table_exists: bool,
        kind: AlterColumnKind,
    ) -> Statement {
        Statement::AlterColumn(AlterColumn {
            schema: schema.clone(),
            table_name: table_name.to_string(),
            if_table_exists,
            kind,
            using: None,
        })
    }

    fn parse_alter_table_alter(
        &mut self,
        table_name: String,
        schema: Option<String>,
        if_table_exists: bool,
    ) -> R<Statement> {
        self.read_if_name("COLUMN")?;
        let if_exists = self.read_if_exists(false)?;
        let column = self.read_identifier()?;
        let ac = |p: &Self, kind| p.alter_column(&schema, &table_name, if_table_exists, kind);
        if self.read_if_name("RENAME")? {
            self.read_type(TO)?;
            let new_name = self.read_identifier()?;
            return Ok(Statement::RenameColumn {
                schema,
                table_name,
                if_table_exists,
                if_exists,
                old_name: column,
                new_name,
            });
        } else if self.read_if_name("DROP")? {
            if self.read_if(DEFAULT)? {
                if self.read_if2(T::Type(ON), T::Type(NULL))? {
                    return Ok(ac(self, AlterColumnKind::DefaultOnNull { column, if_exists, value: false }));
                }
                return Ok(ac(self, AlterColumnKind::Default { column, if_exists, expression: None }));
            } else if self.read_if_name("EXPRESSION")? {
                return Ok(ac(self, AlterColumnKind::DropExpression { column, if_exists }));
            } else if self.read_if_name("IDENTITY")? {
                return Ok(ac(self, AlterColumnKind::DropIdentity { column, if_exists }));
            }
            if self.read_if2(T::Type(ON), T::Name("UPDATE"))? {
                return Ok(ac(self, AlterColumnKind::OnUpdate { column, if_exists, expression: None }));
            }
            self.read_type(NOT)?;
            self.read_type(NULL)?;
            return Ok(ac(self, AlterColumnKind::DropNotNull { column, if_exists }));
        } else if self.read_if_name_compat("TYPE")? {
            let type_def = self.parse_column_with_type()?;
            let mut s = ac(self, AlterColumnKind::SetDataType { column, if_exists, type_def });
            self.parse_alter_column_using_if(&mut s)?;
            return Ok(s);
        } else if self.read_if_name("SELECTIVITY")? {
            let expression = self.read_expression()?;
            return Ok(ac(self, AlterColumnKind::Selectivity { column, if_exists, expression }));
        }
        // parseAlterTableAlterColumnIdentity
        let mut always = None;
        if self.read_if2(T::Type(SET), T::Name("GENERATED"))? {
            if self.read_if_name("ALWAYS")? {
                always = Some(true);
            } else {
                self.read_name("BY")?;
                self.read_type(DEFAULT)?;
                always = Some(false);
            }
        }
        let mut options = SequenceOptionsDef::default();
        if self.parse_sequence_options(&mut options, false, true)? || always.is_some() {
            return Ok(ac(self, AlterColumnKind::Identity { column, if_exists, always, options }));
        }
        if self.read_if(SET)? {
            if self.read_if2(T::Name("DATA"), T::Name("TYPE"))? {
                let type_def = self.parse_column_with_type()?;
                let mut s = ac(self, AlterColumnKind::SetDataType { column, if_exists, type_def });
                self.parse_alter_column_using_if(&mut s)?;
                return Ok(s);
            }
            let kind = match self.parse_not_null_constraint()? {
                Some(true) => AlterColumnKind::DropNotNull { column, if_exists },
                Some(false) => AlterColumnKind::NotNull { column, if_exists },
                None => {
                    if self.read_if(DEFAULT)? {
                        if self.read_if2(T::Type(ON), T::Type(NULL))? {
                            AlterColumnKind::DefaultOnNull { column, if_exists, value: true }
                        } else {
                            let e = self.read_expression()?;
                            AlterColumnKind::Default { column, if_exists, expression: Some(e) }
                        }
                    } else if self.read_if2(T::Type(ON), T::Name("UPDATE"))? {
                        let e = self.read_expression()?;
                        AlterColumnKind::OnUpdate { column, if_exists, expression: Some(e) }
                    } else if self.read_if_name("INVISIBLE")? {
                        AlterColumnKind::Visibility { column, if_exists, visible: false }
                    } else if self.read_if_name("VISIBLE")? {
                        AlterColumnKind::Visibility { column, if_exists, visible: true }
                    } else {
                        return Err(DbException::unsupported("this ALTER COLUMN SET form"));
                    }
                }
            };
            return Ok(ac(self, kind));
        }
        // parseAlterTableAlterColumnType(..., preserveNotNull = true)
        let new_column = self.parse_column_for_table(&column)?;
        let mut s = ac(self, AlterColumnKind::ChangeType { column, if_exists, new_column, preserve_not_null: true });
        self.parse_alter_column_using_if(&mut s)?;
        Ok(s)
    }

    fn parse_alter_column_using_if(&mut self, s: &mut Statement) -> R<()> {
        if self.read_if(USING)? {
            let e = self.read_expression()?;
            if let Statement::AlterColumn(a) = s {
                a.using = Some(e);
            }
        }
        Ok(())
    }

    fn parse_alter_table_add_column(
        &mut self,
        table_name: String,
        schema: Option<String>,
        if_table_exists: bool,
    ) -> R<Statement> {
        self.read_if_name("COLUMN")?;
        let mut columns = Vec::new();
        let mut constraints = Vec::new();
        let mut indexes = Vec::new();
        let mut if_not_exists = false;
        let mut using = None;
        if self.read_if(OPEN_PAREN)? {
            loop {
                self.parse_table_column_definition(
                    &mut columns,
                    &mut constraints,
                    &mut indexes,
                    &schema,
                    &table_name,
                    false,
                )?;
                if !self.read_if_more()? {
                    break;
                }
            }
        } else {
            if_not_exists = self.read_if_not_exists()?;
            self.parse_table_column_definition(
                &mut columns,
                &mut constraints,
                &mut indexes,
                &schema,
                &table_name,
                false,
            )?;
            if self.read_if(USING)? {
                using = Some(self.read_expression()?);
            }
        }
        let (mut before, mut after, mut first) = (None, None, false);
        if self.read_if_name("BEFORE")? {
            before = Some(self.read_identifier()?);
        } else if self.read_if_name("AFTER")? {
            after = Some(self.read_identifier()?);
        } else if self.read_if_name("FIRST")? {
            first = true;
        }
        Ok(Statement::AlterColumn(AlterColumn {
            schema,
            table_name,
            if_table_exists,
            kind: AlterColumnKind::AddColumn { columns, constraints, indexes, if_not_exists, before, after, first },
            using,
        }))
    }

    fn parse_alter_table_drop(
        &mut self,
        table_name: String,
        schema: Option<String>,
        if_table_exists: bool,
    ) -> R<Statement> {
        if self.read_if(CONSTRAINT)? {
            let mut if_exists = self.read_if_exists(false)?;
            let constraint_name = self.read_identifier_with_schema_default(schema.clone())?;
            if_exists = self.read_if_exists(if_exists)?;
            if schema.is_some() && self.schema_name != schema {
                return Err(DbException::get(message::SCHEMA_NAME_MUST_MATCH, &[]));
            }
            let drop_action = self.parse_cascade_or_restrict()?;
            return Ok(Statement::DropConstraint {
                schema: self.schema_name.clone(),
                table_name,
                if_table_exists,
                constraint_name,
                if_exists,
                drop_action,
            });
        } else if self.read_if2(T::Type(PRIMARY), T::Type(KEY))? {
            return Ok(Statement::DropPrimaryKey { schema, table_name, if_table_exists });
        } else if self.settings.db_mode.alter_table_extensions_my_sql
            && self.current_token_type == FOREIGN
            && self.tokens.get((self.token_index + 1) as usize).is_some_and(|t| t.token_type() == KEY)
        {
            // parseAlterTableDropCompatibility: DROP FOREIGN KEY name (MariaDB)
            self.read()?;
            self.read()?;
            let if_exists = self.read_if_exists(false)?;
            let constraint_name = self.read_identifier_with_schema_default(schema.clone())?;
            if schema.is_some() && self.schema_name != schema {
                return Err(DbException::get(message::SCHEMA_NAME_MUST_MATCH, &[]));
            }
            return Ok(Statement::DropConstraint {
                schema: self.schema_name.clone(),
                table_name,
                if_table_exists,
                constraint_name,
                if_exists,
                drop_action: None,
            });
        } else if self.settings.db_mode.alter_table_extensions_my_sql && self.read_if_name_compat("INDEX")? {
            // parseAlterTableDropCompatibility: DROP INDEX name (MariaDB)
            let if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema_default(schema.clone())?;
            return Ok(Statement::DropIndexOrConstraint {
                schema,
                table_name,
                if_table_exists,
                name_schema: self.schema_name.clone(),
                name,
                if_exists,
            });
        }
        self.read_if_name("COLUMN")?;
        let if_exists = self.read_if_exists(false)?;
        let bracket = self.read_if(OPEN_PAREN)?;
        let mut columns = Vec::new();
        loop {
            columns.push(self.read_identifier()?);
            if !self.read_if(COMMA)? {
                break;
            }
        }
        if bracket {
            self.read_type(CLOSE_PAREN)?;
        }
        Ok(self.alter_column(
            &schema,
            &table_name,
            if_table_exists,
            AlterColumnKind::DropColumns { columns, if_exists },
        ))
    }

    fn parse_alter_table_rename(
        &mut self,
        table_name: String,
        schema: Option<String>,
        if_table_exists: bool,
    ) -> R<Statement> {
        if self.read_if_name("COLUMN")? {
            let old_name = self.read_identifier()?;
            self.read_type(TO)?;
            let new_name = self.read_identifier()?;
            return Ok(Statement::RenameColumn {
                schema,
                table_name,
                if_table_exists,
                if_exists: false,
                old_name,
                new_name,
            });
        } else if self.read_if(CONSTRAINT)? {
            let old_name = self.read_identifier_with_schema_default(schema.clone())?;
            if schema.is_some() && self.schema_name != schema {
                return Err(DbException::get(message::SCHEMA_NAME_MUST_MATCH, &[]));
            }
            self.read_type(TO)?;
            let new_name = self.read_identifier()?;
            return Ok(Statement::RenameConstraint { schema, table_name, if_table_exists, old_name, new_name });
        }
        self.read_type(TO)?;
        let new_name = self.read_identifier_with_schema_default(schema.clone())?;
        if schema.is_some() && self.schema_name != schema {
            return Err(DbException::get(message::SCHEMA_NAME_MUST_MATCH, &[]));
        }
        Ok(Statement::RenameTable { schema: self.schema_name.clone(), table_name, if_table_exists, new_name })
    }

    fn parse_drop(&mut self) -> R<Statement> {
        if self.read_if(TABLE)? {
            let mut if_exists = self.read_if_exists(false)?;
            let mut tables = Vec::new();
            loop {
                let name = self.read_identifier_with_schema()?;
                tables.push(TableName { schema: self.schema_name.clone(), name });
                if !self.read_if(COMMA)? {
                    break;
                }
            }
            if_exists = self.read_if_exists(if_exists)?;
            let drop_action = if self.read_if_name("CASCADE")? {
                self.read_if_name("CONSTRAINTS")?;
                Some(ConstraintAction::Cascade)
            } else if self.read_if_name("RESTRICT")? {
                Some(ConstraintAction::Restrict)
            } else if self.read_if_name("IGNORE")? {
                Some(ConstraintAction::SetDefault)
            } else {
                None
            };
            return Ok(Statement::DropTable { tables, if_exists, drop_action });
        } else if self.read_if_name("INDEX")? {
            let mut if_exists = self.read_if_exists(false)?;
            let index_name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            if_exists = self.read_if_exists(if_exists)?;
            if self.read_if(ON)? {
                self.read_identifier_with_schema()?;
            }
            return Ok(Statement::DropIndex { schema, index_name, if_exists });
        } else if self.read_if(USER)? {
            let mut if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier()?;
            if_exists = self.read_if_exists(if_exists)?;
            self.read_if_name("CASCADE")?;
            return Ok(Statement::DropUser { name, if_exists });
        }
        if self.read_if_name("SEQUENCE")? {
            let mut if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            if_exists = self.read_if_exists(if_exists)?;
            return Ok(Statement::DropSequence { schema, name, if_exists });
        }
        if self.read_if_name("CONSTANT")? {
            let mut if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            if_exists = self.read_if_exists(if_exists)?;
            return Ok(Statement::DropConstant { schema, name, if_exists });
        }
        if self.read_if_name("TRIGGER")? {
            let mut if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            if_exists = self.read_if_exists(if_exists)?;
            return Ok(Statement::DropTrigger { schema, name, if_exists });
        }
        if self.read_if_name("MATERIALIZED")? {
            // parseDrop: DropMaterializedView
            self.read_name("VIEW")?;
            let mut if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            if_exists = self.read_if_exists(if_exists)?;
            return Ok(Statement::DropMaterializedView { schema, name, if_exists });
        }
        if self.read_if_name("VIEW")? {
            // parseDrop: DropView
            let mut if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            if_exists = self.read_if_exists(if_exists)?;
            let drop_action = self.parse_cascade_or_restrict()?;
            return Ok(Statement::DropView { schema, name, if_exists, drop_action });
        }
        if self.read_if_name("ROLE")? {
            let mut if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier()?;
            if_exists = self.read_if_exists(if_exists)?;
            return Ok(Statement::DropRole { name, if_exists });
        }
        if self.read_if_name("ALIAS")? {
            let mut if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            if_exists = self.read_if_exists(if_exists)?;
            return Ok(Statement::DropFunctionAlias { schema, name, if_exists });
        }
        if self.read_if_name("SCHEMA")? {
            let mut if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier()?;
            if_exists = self.read_if_exists(if_exists)?;
            let drop_action = self.parse_cascade_or_restrict()?;
            return Ok(Statement::DropSchema { name, if_exists, drop_action });
        }
        if self.read_if2(T::Type(ALL), T::Name("OBJECTS"))? {
            let delete_files = self.read_if2(T::Name("DELETE"), T::Name("FILES"))?;
            return Ok(Statement::DropAllObjects { delete_files });
        }
        if self.read_if_name("DOMAIN")? || self.read_if_name("TYPE")? || self.read_if_name_compat("DATATYPE")? {
            // parseDropDomain
            let mut if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            if_exists = self.read_if_exists(if_exists)?;
            let drop_action = self.parse_cascade_or_restrict()?;
            return Ok(Statement::DropDomain { schema, name, if_exists, drop_action });
        }
        if self.read_if_name("AGGREGATE")? {
            // parseDropAggregate
            let mut if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            if_exists = self.read_if_exists(if_exists)?;
            return Ok(Statement::DropAggregate { schema, name, if_exists });
        }
        if self.read_if_name("SYNONYM")? {
            let mut if_exists = self.read_if_exists(false)?;
            let name = self.read_identifier_with_schema()?;
            let schema = self.schema_name.clone();
            if_exists = self.read_if_exists(if_exists)?;
            return Ok(Statement::DropSynonym { schema, name, if_exists });
        }
        Err(self.get_syntax_error())
    }
}

/// `new JavaFunction(functionAlias, args)`: the alias's method that takes as many arguments
/// (`FunctionAlias.findJavaMethod`).
fn java_function(alias: &crate::schema::FunctionAlias, args: Vec<Expression>) -> R<Expression> {
    use crate::schema::function_alias as fa;
    let method = alias.find_java_method(args.len())?;
    let java =
        fa::JavaRef { method, alias: fa::intern_name(&alias.schema, &alias.name), deterministic: alias.deterministic };
    Ok(Expression::Function { kind: FunctionKind::Builtin(Builtin::Java(java)), args })
}

fn and_or(and: bool, a: Expression, b: Expression) -> Expression {
    Expression::AndOr { and, operands: vec![a, b] }
}

fn compare_type_of(t: i32) -> Option<CompareType> {
    Some(match t {
        EQUAL => CompareType::Equal,
        BIGGER_EQUAL => CompareType::BiggerEqual,
        BIGGER => CompareType::Bigger,
        SMALLER => CompareType::Smaller,
        SMALLER_EQUAL => CompareType::SmallerEqual,
        NOT_EQUAL => CompareType::NotEqual,
        SPATIAL_INTERSECTS => CompareType::SpatialIntersects,
        _ => return None,
    })
}

/// `Token.value(provider)` of a literal token.
pub fn literal_value(l: &Literal) -> Value {
    match l {
        Literal::Integer(i) => Value::Integer(*i),
        Literal::Bigint(i) => Value::Bigint(*i),
        Literal::CharacterString { string, .. } => Value::Varchar(string.clone()),
        Literal::BinaryString(b) => Value::Varbinary(b.clone()),
        Literal::Numeric(s) => {
            let bd = BigDecimal::parse(s).unwrap_or_else(|| BigDecimal::from_i64(0));
            Value::Numeric { unscaled: bd.unscaled_bytes(), scale: bd.scale }
        }
        Literal::Decfloat(s) => {
            let bd = BigDecimal::parse(s).unwrap_or_else(|| BigDecimal::from_i64(0));
            Value::Decfloat { unscaled: bd.unscaled_bytes(), scale: bd.scale, special: 0 }
        }
    }
}

/// `Value.negate()` for literal values.
fn negate(v: &Value) -> R<Value> {
    Ok(match v {
        Value::Integer(i) => {
            if *i == i32::MIN {
                Value::Bigint(-(*i as i64))
            } else {
                Value::Integer(-i)
            }
        }
        Value::Bigint(i) => {
            if *i == i64::MIN {
                let bd = BigDecimal { negative: false, digits: "9223372036854775808".into(), scale: 0 };
                Value::Numeric { unscaled: bd.unscaled_bytes(), scale: 0 }
            } else {
                Value::Bigint(-i)
            }
        }
        Value::Numeric { unscaled, scale } => {
            let mut bd = BigDecimal::from_unscaled_bytes(unscaled, *scale);
            if !bd.is_zero() {
                bd.negative = !bd.negative;
            }
            Value::Numeric { unscaled: bd.unscaled_bytes(), scale: bd.scale }
        }
        Value::Decfloat { unscaled, scale, special } => {
            let mut bd = BigDecimal::from_unscaled_bytes(unscaled, *scale);
            if !bd.is_zero() {
                bd.negative = !bd.negative;
            }
            Value::Decfloat { unscaled: bd.unscaled_bytes(), scale: bd.scale, special: *special }
        }
        _ => return Err(DbException::unsupported("negation of this literal")),
    })
}

fn value_to_i64(v: &Value) -> R<i64> {
    match v {
        Value::Integer(i) => Ok(*i as i64),
        Value::Bigint(i) => Ok(*i),
        Value::Numeric { unscaled, scale } | Value::Decfloat { unscaled, scale, .. } => {
            let bd = BigDecimal::from_unscaled_bytes(unscaled, *scale);
            bd.to_i128()
                .and_then(|x| i64::try_from(x).ok())
                .ok_or_else(|| DbException::get(message::NUMERIC_VALUE_OUT_OF_RANGE_1, &[&bd.to_java_string()]))
        }
        Value::Varchar(s) => s.trim().parse().map_err(|_| {
            DbException::get(message::DATA_CONVERSION_ERROR_1, &[&format!("CHARACTER VARYING to BIGINT: {s}")])
        }),
        _ => Err(DbException::unsupported("this numeric literal")),
    }
}

/// The parts of `org.h2.value.DataType` the parser reads.
pub struct DataTypeInfo {
    pub value_type: i32,
    pub supports_precision: bool,
    pub supports_scale: bool,
    pub min_precision: i64,
    pub max_precision: i64,
    pub min_scale: i32,
    pub max_scale: i32,
}

/// `DataType.getDataType(type)` of the value types a mode adds names for.
fn data_type_of(t: i32) -> Option<DataTypeInfo> {
    data_type_by_name(match t {
        vt::SMALLINT => "SMALLINT",
        vt::INTEGER => "INTEGER",
        vt::REAL => "REAL",
        vt::DOUBLE => "DOUBLE PRECISION",
        vt::UUID => "UUID",
        vt::JSON => "JSON",
        _ => return None,
    })
}

/// `DataType.getTypeByName(name, mode)` (REGULAR mode).
pub fn data_type_by_name(name: &str) -> Option<DataTypeInfo> {
    let string = |t: i32| DataTypeInfo {
        value_type: t,
        supports_precision: true,
        supports_scale: false,
        min_precision: 1,
        max_precision: crate::value::type_info::MAX_STRING_LENGTH,
        min_scale: 0,
        max_scale: 0,
    };
    let lob = |t: i32| DataTypeInfo { max_precision: i64::MAX, ..string(t) };
    let fixed = |t: i32| DataTypeInfo {
        value_type: t,
        supports_precision: false,
        supports_scale: false,
        min_precision: 0,
        max_precision: 0,
        min_scale: 0,
        max_scale: 0,
    };
    Some(match name {
        "NULL" => fixed(vt::NULL),
        "CHARACTER" | "CHAR" | "NCHAR" | "NATIONAL CHARACTER" | "NATIONAL CHAR" => string(vt::CHAR),
        "CHARACTER VARYING"
        | "VARCHAR"
        | "CHAR VARYING"
        | "NCHAR VARYING"
        | "NATIONAL CHARACTER VARYING"
        | "NATIONAL CHAR VARYING"
        | "VARCHAR2"
        | "NVARCHAR"
        | "NVARCHAR2"
        | "VARCHAR_CASESENSITIVE"
        | "TID"
        | "LONGVARCHAR"
        | "LONGNVARCHAR"
        | "TINYTEXT"
        | "TEXT"
        | "MEDIUMTEXT"
        | "LONGTEXT"
        | "NTEXT" => string(vt::VARCHAR),
        "CHARACTER LARGE OBJECT"
        | "CLOB"
        | "CHAR LARGE OBJECT"
        | "NCLOB"
        | "NCHAR LARGE OBJECT"
        | "NATIONAL CHARACTER LARGE OBJECT" => lob(vt::CLOB),
        "VARCHAR_IGNORECASE" => string(vt::VARCHAR_IGNORECASE),
        "BINARY" => string(vt::BINARY),
        "BINARY VARYING" | "VARBINARY" | "RAW" | "BYTEA" | "LONG RAW" | "LONGVARBINARY" => string(vt::VARBINARY),
        "BINARY LARGE OBJECT" | "BLOB" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" | "IMAGE" => lob(vt::BLOB),
        "BOOLEAN" | "BIT" | "BOOL" => fixed(vt::BOOLEAN),
        "TINYINT" => fixed(vt::TINYINT),
        "SMALLINT" | "INT2" => fixed(vt::SMALLINT),
        "INTEGER" | "INT" | "MEDIUMINT" | "INT4" | "SIGNED" => fixed(vt::INTEGER),
        "BIGINT" | "INT8" | "LONG" => fixed(vt::BIGINT),
        "REAL" | "FLOAT4" => fixed(vt::REAL),
        "DOUBLE PRECISION" | "DOUBLE" | "FLOAT8" => fixed(vt::DOUBLE),
        "JAVA_OBJECT" | "OBJECT" | "OTHER" => string(vt::JAVA_OBJECT),
        "JSON" => string(vt::JSON),
        "UUID" => fixed(vt::UUID),
        "TIME WITHOUT TIME ZONE" => DataTypeInfo { supports_scale: true, max_scale: 9, ..fixed(vt::TIME) },
        "TIME WITH TIME ZONE" => DataTypeInfo { supports_scale: true, max_scale: 9, ..fixed(vt::TIME_TZ) },
        "TIMESTAMP WITHOUT TIME ZONE" => DataTypeInfo { supports_scale: true, max_scale: 9, ..fixed(vt::TIMESTAMP) },
        "TIMESTAMP WITH TIME ZONE" => DataTypeInfo { supports_scale: true, max_scale: 9, ..fixed(vt::TIMESTAMP_TZ) },
        _ => return None,
    })
}

/// Syntax-only parse of one statement, with Keycloak's settings (`NON_KEYWORDS=VALUE`).
pub fn parse_check(sql: &str) -> R<Parsed> {
    let settings = ParserSettings {
        non_keywords: non_keyword_types(&["VALUE".to_string()]),
        database_short_name: "KEYCLOAKDB".into(),
        ..ParserSettings::default()
    };
    Parser::new(settings).parse_command(sql)
}

/// `Call` with a table function: the function's rows, as `SELECT * FROM <function>` answers them.
fn call_table_function(primary: TablePrimary) -> Statement {
    Statement::Query(Box::new(Query::Select(Box::new(Select {
        distinct: false,
        distinct_on: None,
        expressions: vec![Expression::Wildcard { schema: None, table: None, except: None }],
        from: vec![TableReference {
            primary,
            alias: None,
            derived_columns: None,
            index_hints: None,
            joins: Vec::new(),
        }],
        condition: None,
        group_by: None,
        group_query: false,
        having: None,
        qualify: None,
        windows: Vec::new(),
        explicit_table: false,
        end: QueryEnd::default(),
    }))))
}
