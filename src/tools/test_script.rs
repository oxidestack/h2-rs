//! `org.h2.test.scripts.TestScript`: runs one of H2's SQL test scripts (`*.sql` with expected answers after each
//! statement) through the JDBC layer and records every place the answer differs, as `addWriteResultError` does.
//!
//! The protocol is H2's line for line: `--` comments, `@reconnect` / `@autocommit` directives, statements ending
//! with `;`, prepared statements with `{ ... }` parameter blocks, `> ...` result lines (`ok`, `update count: n`,
//! `exception <ErrorCode name>`, a formatted result set closed by `rows:` / `rows (ordered):` /
//! `rows (partially ordered):`) and the `>> ` single-value form. Every statement runs as a prepared statement and
//! the ordering of query results is checked, as under `TestScript.main` (`CHECK_ORDERING`).

use std::collections::VecDeque;

use crate::jdbc::JdbcConnection;
use crate::message::{DbException, error_code_name};
use crate::value::Value;
use crate::value::type_info::vt as value_type;

/// One `addWriteResultError`.
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptError {
    /// `in.getLineNumber()` when the error was recorded.
    pub line: usize,
    pub expected: String,
    pub got: String,
    /// The message of the exception behind `got`, if any (`TestBase.logError("script", ex)`).
    pub detail: Option<String>,
}

/// What running a script found.
#[derive(Clone, Debug, Default)]
pub struct ScriptOutcome {
    /// Statements processed (`process(sql)` calls).
    pub statements: usize,
    /// Statements whose every answer line equals the expected one.
    pub statements_passed: usize,
    pub errors: Vec<ScriptError>,
    /// The output file `TestScript` writes (`test.out.txt`).
    pub out: String,
    /// Per statement: its SQL, whether it passed, and the first exception message among its mismatches.
    pub log: Vec<(String, bool, Option<String>)>,
}

impl ScriptOutcome {
    /// Whether the whole file passes (no `addWriteResultError`).
    pub fn passed(&self) -> bool {
        self.errors.is_empty()
    }
}

/// How to open the script's connection (`getConnection("script")`).
pub trait Connector {
    fn connect(&mut self) -> Result<JdbcConnection, DbException>;
}

impl<F: FnMut() -> Result<JdbcConnection, DbException>> Connector for F {
    fn connect(&mut self) -> Result<JdbcConnection, DbException> {
        self()
    }
}

/// `java.lang.String.trim()`.
fn java_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c <= ' ')
}

/// `java.io.LineNumberReader` over the script text: `\n`, `\r` and `\r\n` end lines.
struct LineReader {
    lines: Vec<String>,
    next: usize,
}

impl LineReader {
    fn new(text: &str) -> Self {
        let mut lines = Vec::new();
        let mut cur = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\n' => lines.push(std::mem::take(&mut cur)),
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    lines.push(std::mem::take(&mut cur));
                }
                _ => cur.push(c),
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        LineReader { lines, next: 0 }
    }

    fn read_line(&mut self) -> Option<String> {
        let l = self.lines.get(self.next).cloned();
        if l.is_some() {
            self.next += 1;
        }
        l
    }

    fn line_number(&self) -> usize {
        self.next
    }
}

/// `TestScript.formatString`.
fn format_string(s: Option<&str>) -> String {
    let Some(s) = s else { return "null".to_string() };
    let mut s = s.replace("\r\n", "\n").replace('\n', " ").replace("    ", " ");
    loop {
        let s2 = s.replace("  ", " ");
        if s2.len() == s.len() {
            break;
        }
        s = s2;
    }
    s
}

/// `TestScript.formatBinary`.
fn format_binary(b: Option<&[u8]>) -> String {
    let Some(b) = b else { return "null".to_string() };
    let mut s = String::from("X'");
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s.push('\'');
    s
}

/// `TestScript.format(row, max)`.
fn format(row: Option<&[String]>, max: &[usize]) -> String {
    let mut b = String::new();
    for (i, &m) in max.iter().enumerate() {
        if i > 0 {
            b.push(' ');
        }
        match row {
            None => b.extend(std::iter::repeat_n('-', m)),
            Some(r) => {
                b.push_str(&r[i]);
                if i < max.len() - 1 {
                    let len = r[i].chars().count();
                    b.extend(std::iter::repeat_n(' ', m.saturating_sub(len)));
                }
            }
        }
    }
    b
}

/// `String.compareTo`: UTF-16 code unit order.
fn java_compare(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `TestScript.hasParameters(sql)`: a `?` not doubled.
fn has_parameters(sql: &str) -> bool {
    let b: Vec<char> = sql.chars().collect();
    let mut index = 0;
    loop {
        let Some(p) = b[index..].iter().position(|&c| c == '?') else { return false };
        index += p + 1;
        if index == b.len() || b[index] != '?' {
            return true;
        }
        index += 1;
    }
}

struct Runner<'a> {
    connector: &'a mut dyn Connector,
    conn: Option<JdbcConnection>,
    in_: LineReader,
    out: String,
    put_back: VecDeque<String>,
    errors: Vec<ScriptError>,
    /// Errors recorded while the current statement ran.
    statement_errors: usize,
}

type Res<T> = Result<T, String>;

impl Runner<'_> {
    fn write(&mut self, s: &str) {
        self.out.push_str(s);
        self.out.push('\n');
    }

    fn read_line(&mut self) -> Option<String> {
        match self.put_back.pop_front() {
            Some(s) => Some(s),
            None => self.read_next_line(),
        }
    }

    fn read_next_line(&mut self) -> Option<String> {
        let mut comment = false;
        loop {
            let s = self.in_.read_line()?;
            if s.starts_with("--") {
                self.write(&s);
                comment = true;
                continue;
            }
            let s = java_trim(&s).to_string();
            if !s.is_empty() {
                return Some(s);
            }
            if comment {
                self.write("");
                comment = false;
            }
        }
    }

    fn add_write_result_error(&mut self, expected: &str, got: &str) {
        self.statement_errors += 1;
        self.errors.push(ScriptError {
            line: self.in_.line_number(),
            expected: expected.to_string(),
            got: got.to_string(),
            detail: None,
        });
    }

    fn conn(&mut self) -> Res<&mut JdbcConnection> {
        self.conn.as_mut().ok_or_else(|| "no connection".to_string())
    }

    fn reconnect(&mut self, autocommit: bool) -> Res<()> {
        if let Some(mut c) = self.conn.take() {
            c.close().map_err(|e| e.message())?;
        }
        let mut c = self.connector.connect().map_err(|e| e.message())?;
        c.set_auto_commit(autocommit).map_err(|e| e.message())?;
        self.conn = Some(c);
        Ok(())
    }

    /// `testFile`. `statements` is called back once per processed statement with whether it passed.
    fn test_file(&mut self, on_statement: &mut dyn FnMut(&str, bool, Option<String>)) -> Res<()> {
        let mut buff = String::new();
        // `allowReconnect` only matters with `reconnectOften` (`config.big`), which is off
        while let Some(sql) = self.read_line() {
            if sql.starts_with("--") {
                self.write(&sql);
            } else if sql.starts_with('>') {
                self.add_write_result_error("<command>", &sql);
            } else if sql.ends_with(';') {
                self.write(&sql);
                buff.push_str(&sql[..sql.len() - 1]);
                let stmt = std::mem::take(&mut buff);
                self.statement_errors = 0;
                let before = self.errors.len();
                self.process(&stmt)?;
                let detail = self.errors[before..].iter().find_map(|e| e.detail.clone());
                on_statement(&stmt, self.statement_errors == 0, detail);
            } else if sql.starts_with('@') {
                if !buff.is_empty() {
                    self.add_write_result_error("<command>", &sql);
                } else {
                    match sql.as_str() {
                        "@reconnect" => {
                            self.write(&sql);
                            self.write("");
                            let ac = self.conn()?.get_auto_commit().map_err(|e| e.message())?;
                            self.reconnect(ac)?;
                        }
                        "@reconnect on" => {
                            self.write(&sql);
                            self.write("");
                        }
                        "@reconnect off" => {
                            self.write(&sql);
                            self.write("");
                        }
                        "@autocommit on" => self.conn()?.set_auto_commit(true).map_err(|e| e.message())?,
                        "@autocommit off" => self.conn()?.set_auto_commit(false).map_err(|e| e.message())?,
                        _ => self.add_write_result_error("<command>", &sql),
                    }
                }
            } else {
                self.write(&sql);
                buff.push_str(&sql);
                buff.push('\n');
            }
        }
        Ok(())
    }

    /// `process(sql, allowReconnect)` (reconnectOften is off: not `config.big`).
    fn process(&mut self, sql: &str) -> Res<()> {
        if !has_parameters(sql) {
            self.process_statement(sql)?;
        } else {
            let param = self.read_line().unwrap_or_default();
            self.write(&param);
            if param != "{" {
                return Err(format!("expected '{{', got {param} in {sql}"));
            }
            let prepared = self.conn()?.prepare_statement(sql);
            match prepared {
                Ok(mut prep) => {
                    let mut count = 0;
                    loop {
                        let param = self.read_line().unwrap_or_else(|| "}".to_string());
                        self.write(&param);
                        if param.starts_with('}') {
                            break;
                        }
                        count += self.process_prepared(sql, &mut prep, &param)?;
                    }
                    self.write_result(&format!("update count: {count}"), None)?;
                }
                Err(e) => self.write_exception(&e)?,
            }
        }
        self.write("");
        Ok(())
    }

    /// `processPrepared`.
    fn process_prepared(
        &mut self,
        sql: &str,
        prep: &mut crate::jdbc::JdbcPreparedStatement,
        param: &str,
    ) -> Res<i64> {
        let _ = sql;
        let chars: Vec<char> = param.chars().collect();
        let mut buff = String::new();
        let mut index = 0;
        let set = |prep: &mut crate::jdbc::JdbcPreparedStatement, i: i32, p: String| {
            let v = if p.eq_ignore_ascii_case("null") { None } else { Some(p) };
            prep.set_string(i, v)
        };
        let mut i = 0;
        let r: Result<(), DbException> = (|| {
            while i < chars.len() {
                let c = chars[i];
                if c == ',' {
                    index += 1;
                    set(prep, index, std::mem::take(&mut buff))?;
                } else if c == '"' {
                    loop {
                        i += 1;
                        let c = chars.get(i).copied().unwrap_or('"');
                        if c == '"' {
                            break;
                        }
                        buff.push(c);
                    }
                } else if c > ' ' {
                    buff.push(c);
                }
                i += 1;
            }
            if !buff.is_empty() {
                index += 1;
                set(prep, index, std::mem::take(&mut buff))?;
            }
            Ok(())
        })();
        if let Err(e) = r {
            self.write_exception(&e)?;
            return Ok(0);
        }
        match prep.execute() {
            Ok(true) => {
                let rs = prep.get_result_set().cloned().expect("result set");
                self.write_result_set(&rs, prep.has_order())?;
                Ok(0)
            }
            Ok(false) => Ok(prep.get_update_count()),
            Err(e) => {
                self.write_exception(&e)?;
                Ok(0)
            }
        }
    }

    /// `processStatement` (as a prepared statement: `CHECK_ORDERING`).
    fn process_statement(&mut self, sql: &str) -> Res<()> {
        let r = self.conn()?.prepare_statement(sql).and_then(|mut prep| {
            let res = prep.execute()?;
            Ok((res, prep))
        });
        match r {
            Ok((true, prep)) => {
                let rs = prep.get_result_set().cloned().expect("result set");
                self.write_result_set(&rs, prep.has_order())
            }
            Ok((false, prep)) => {
                let count = prep.get_update_count();
                let s = if count < 1 { "ok".to_string() } else { format!("update count: {count}") };
                self.write_result(&s, None)
            }
            Err(e) => self.write_exception(&e),
        }
    }

    /// `readValue(rs, meta, column)`.
    fn read_value(rs: &crate::jdbc::JdbcResultSet, row: usize, col: usize) -> String {
        let t = rs.type_info(col);
        let binary = matches!(
            t.value_type,
            value_type::BINARY | value_type::VARBINARY | value_type::JAVA_OBJECT | value_type::BLOB
        );
        if binary {
            match rs.get_bytes(row, col) {
                Some(b) => format_binary(Some(&b)),
                None => format_binary(None),
            }
        } else {
            format_string(rs.get_string(row, col).as_deref())
        }
    }

    /// `writeResultSet(sql, rs)`. `got_ordered` is `Query.hasOrder()` (`None` for other commands).
    fn write_result_set(&mut self, rs: &crate::jdbc::JdbcResultSet, got_ordered: Option<bool>) -> Res<()> {
        let len = rs.columns().len();
        let mut max = vec![0usize; len];
        let mut result: Vec<Vec<String>> = Vec::new();
        for r in 0..rs.row_count() {
            let mut row = Vec::with_capacity(len);
            for (i, m) in max.iter_mut().enumerate() {
                let data = Self::read_value(rs, r, i);
                *m = (*m).max(data.chars().count());
                row.push(data);
            }
            result.push(row);
        }
        let mut head = Vec::with_capacity(len);
        for (i, m) in max.iter_mut().enumerate() {
            let label = format_string(Some(&rs.columns()[i].0));
            *m = (*m).max(label.chars().count());
            head.push(label);
        }
        let line = self.read_line();
        if let Some(l) = &line {
            self.put_back.push_back(l.clone());
        }
        if let Some(l) = &line
            && l.starts_with(">> ")
        {
            let s = match result.len() {
                0 => "<no result>".to_string(),
                1 => {
                    let row = &result[0];
                    if row.len() == 1 { row[0].clone() } else { format!("<row with {} values>", row.len()) }
                }
                n => format!("<{n} rows>"),
            };
            return self.write_result_prefixed(&s, None, ">> ");
        }
        let ordered: Option<bool>;
        loop {
            let Some(l) = self.read_next_line() else {
                self.add_write_result_error("<row count>", "<eof>");
                return Ok(());
            };
            self.put_back.push_back(l.clone());
            if l.starts_with("> rows: ") {
                ordered = Some(false);
                break;
            } else if l.starts_with("> rows (ordered): ") {
                ordered = Some(true);
                break;
            } else if l.starts_with("> rows (partially ordered): ") {
                ordered = None;
                break;
            }
        }
        if let Some(got) = got_ordered {
            if ordered.is_none() || ordered == Some(true) {
                if !got {
                    self.add_write_result_error("<ordered result set>", "<result set>");
                }
            } else if got {
                self.add_write_result_error("<result set>", "<ordered result set>");
            }
        }
        self.write_result(&format(Some(&head), &max), None)?;
        self.write_result(&format(None, &max), None)?;
        let mut array: Vec<String> = result.iter().map(|r| format(Some(r), &max)).collect();
        if ordered != Some(true) {
            // insertion sort, stable, by String.compareTo
            for i in 1..array.len() {
                let mut j = i;
                while j > 0 && java_compare(&array[j], &array[j - 1]) == std::cmp::Ordering::Less {
                    array.swap(j, j - 1);
                    j -= 1;
                }
            }
        }
        self.align_constraint_runs(&mut array);
        let n = array.len();
        for a in array {
            self.write_result(&a, None)?;
        }
        let tail = match ordered {
            Some(true) => "rows (ordered): ",
            Some(false) => "rows: ",
            None => "rows (partially ordered): ",
        };
        self.write_result(&format!("{tail}{n}"), None)
    }

    /// The one deliberate deviation from H2's exact comparison: the order of the `SCRIPT` constraint lines.
    ///
    /// `Schema.getAllConstraints()` iterates a Java `ConcurrentHashMap`, so the non-primary-key constraints
    /// (`ALTER TABLE ... ADD CONSTRAINT ... FOREIGN KEY / UNIQUE / CHECK`) come out in the hash order of their
    /// names, which collection order is not a contract h2-rs reproduces. A maximal run of consecutive such lines
    /// in our answer is compared with the same number of expected lines as a set (a multiset of the trimmed
    /// lines): when they hold the same lines, our run takes the expected order, so the usual line-by-line
    /// comparison then passes; otherwise it is left as it is and fails as before. Every other line, the primary key
    /// constraints included, is compared exactly.
    fn align_constraint_runs(&self, array: &mut [String]) {
        fn is_constraint(l: &str) -> bool {
            l.starts_with("ALTER TABLE ") && l.contains(" ADD CONSTRAINT ") && !l.contains(" PRIMARY KEY(")
        }
        let mut i = 0;
        while i < array.len() {
            if !is_constraint(&array[i]) {
                i += 1;
                continue;
            }
            let mut j = i;
            while j < array.len() && is_constraint(&array[j]) {
                j += 1;
            }
            // the expected rows are all queued in `put_back` (the scan for the row count read them) and the head
            // lines are consumed, so the answer's row `i` is the queued line `i`
            let stripped: Vec<String> = self
                .put_back
                .iter()
                .skip(i)
                .take(j - i)
                .filter_map(|l| l.strip_prefix("> ").map(|x| java_trim(x).to_string()))
                .collect();
            if stripped.len() == j - i {
                let mut a: Vec<String> = array[i..j].iter().map(|x| java_trim(x).to_string()).collect();
                let mut b = stripped.clone();
                a.sort();
                b.sort();
                if a == b {
                    array[i..j].clone_from_slice(&stripped);
                }
            }
            i = j;
        }
    }

    /// `writeException`.
    fn write_exception(&mut self, e: &DbException) -> Res<()> {
        let name = error_code_name(e.error_code).map_or("null".to_string(), str::to_string);
        self.write_result(&format!("exception {name}"), Some(e))
    }

    fn write_result(&mut self, s: &str, ex: Option<&DbException>) -> Res<()> {
        self.write_result_prefixed(s, ex, "> ")
    }

    /// `writeResult(sql, s, ex, prefix)`.
    fn write_result_prefixed(&mut self, s: &str, ex: Option<&DbException>, prefix: &str) -> Res<()> {
        let s = java_trim(&format!("{prefix}{s}")).to_string();
        let compare = self.read_line();
        match compare {
            Some(c) if c.starts_with('>') => {
                if c != s {
                    self.add_write_result_error(&c, &s);
                    if let (Some(e), Some(last)) = (ex, self.errors.last_mut()) {
                        last.detail = Some(e.message());
                    }
                }
            }
            other => {
                self.add_write_result_error("<nothing>", &s);
                if let Some(c) = other {
                    self.put_back.push_back(c);
                }
            }
        }
        self.write(&s);
        Ok(())
    }
}

/// `testScript(scriptFileName)` after `deleteDb`: runs `text` on connections from `connector`. An `Err` is a
/// failure of the harness itself (a malformed script, a failing connect), not of a statement.
pub fn run_script(text: &str, connector: &mut dyn Connector) -> Result<ScriptOutcome, String> {
    // the trigger classes of H2's test tree the scripts name
    super::script_triggers::register();
    super::script_aggregates::register();
    let conn = connector.connect().map_err(|e| e.message())?;
    let mut runner = Runner {
        connector,
        conn: Some(conn),
        in_: LineReader::new(text),
        out: String::new(),
        put_back: VecDeque::new(),
        errors: Vec::new(),
        statement_errors: 0,
    };
    let mut statements = 0;
    let mut passed = 0;
    let mut log = Vec::new();
    let r = runner.test_file(&mut |sql, ok, detail| {
        statements += 1;
        if ok {
            passed += 1;
        }
        log.push((sql.to_string(), ok, detail));
    });
    if let Some(mut c) = runner.conn.take() {
        let _ = c.close();
    }
    r?;
    Ok(ScriptOutcome { statements, statements_passed: passed, errors: runner.errors, out: runner.out, log })
}

/// The scripts `TestScript.test()` runs, in its order (`testSimple.sql` included: the default configuration is a
/// file database, neither `memory` nor `big` nor `networked`).
pub fn script_names() -> Vec<String> {
    let mut v: Vec<String> = [
        "testScript.sql",
        "testSimple.sql",
        "dual.sql",
        "indexes.sql",
        "information_schema.sql",
        "range_table.sql",
        "altertable-index-reuse.sql",
        "altertable-fk.sql",
        "default-and-on_update.sql",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let groups: &[(&str, &[&str])] = &[
        ("compatibility", &["add_months", "compatibility", "group_by", "strict_and_legacy"]),
        (
            "datatypes",
            &[
                "array", "bigint", "binary", "blob", "boolean", "char", "clob", "date", "decfloat",
                "double_precision", "enum", "geometry", "identity", "int", "interval", "java_object", "json",
                "numeric", "real", "row", "smallint", "time-with-time-zone", "time", "timestamp-with-time-zone",
                "timestamp", "tinyint", "uuid", "varbinary", "varchar", "varchar-ignorecase",
            ],
        ),
        (
            "ddl",
            &[
                "alterDomain", "alterTableAdd", "alterTableAlterColumn", "alterTableDropColumn",
                "alterTableDropConstraint", "alterTableRename", "alterTableRenameConstraint", "analyze", "commentOn",
                "createAlias", "createConstant", "createDomain", "createIndex", "createSchema", "createSequence",
                "createSynonym", "createTable", "createTrigger", "createView", "dropAllObjects", "dropDomain",
                "dropIndex", "dropSchema", "dropTable", "grant", "truncateTable",
            ],
        ),
        (
            "dml",
            &[
                "delete", "error_reporting", "execute_immediate", "insert", "insertIgnore", "merge", "mergeUsing",
                "replace", "script", "show", "update", "with",
            ],
        ),
        (
            "functions/aggregate",
            &[
                "any_value", "any", "array_agg", "avg", "bit_and_agg", "bit_or_agg", "bit_xor_agg", "corr", "count",
                "covar_pop", "covar_samp", "envelope", "every", "histogram", "json_arrayagg", "json_objectagg",
                "listagg", "max", "min", "mode", "percentile", "rank", "regr_avgx", "regr_avgy", "regr_count",
                "regr_intercept", "regr_r2", "regr_slope", "regr_sxx", "regr_sxy", "regr_syy", "stddev_pop",
                "stddev_samp", "sum", "var_pop", "var_samp",
            ],
        ),
        ("functions/json", &["json_array", "json_object"]),
        (
            "functions/numeric",
            &[
                "abs", "acos", "asin", "atan", "atan2", "bitand", "bitcount", "bitget", "bitnot", "bitor", "bitxor",
                "ceil", "compress", "cos", "cosh", "cot", "decrypt", "degrees", "encrypt", "exp", "expand", "floor",
                "hash", "length", "log", "lshift", "mod", "ora-hash", "pi", "power", "radians", "rand",
                "random-uuid", "rotate", "round", "roundmagic", "rshift", "secure-rand", "sign", "sin", "sinh", "sqrt",
                "tan", "tanh", "truncate", "zero",
            ],
        ),
        (
            "functions/string",
            &[
                "array-to-string", "ascii", "bit-length", "btrim", "char", "concat", "concat-ws", "difference",
                "hextoraw", "insert", "left", "length", "locate", "lower", "lpad", "ltrim", "octet-length",
                "quote_ident", "rawtohex", "regexp-like", "regex-replace", "regexp-substr", "repeat", "replace",
                "right", "rpad", "rtrim", "soundex", "space", "stringdecode", "stringencode", "stringtoutf8",
                "substring", "to-char", "translate", "trim", "upper", "utf8tostring", "xmlattr", "xmlcdata",
                "xmlcomment", "xmlnode", "xmlstartdoc", "xmltext",
            ],
        ),
        (
            "functions/system",
            &[
                "array-cat", "array-contains", "array-get", "array-slice", "autocommit", "cancel-session", "casewhen",
                "cardinality", "cast", "coalesce", "convert", "csvread", "csvwrite", "current_catalog",
                "current_schema", "current_user", "currval", "data_type_sql", "database-path", "db_object", "decode",
                "disk-space-used", "file-read", "file-write", "greatest", "h2version", "identity", "ifnull",
                "last-insert-id", "least", "link-schema", "lock-mode", "lock-timeout", "memory-free", "memory-used",
                "nextval", "nullif", "nvl2", "readonly", "rownum", "session-id", "table", "transaction-id",
                "trim_array", "truncate-value", "unnest",
            ],
        ),
        (
            "functions/timeanddate",
            &[
                "current_date", "current_timestamp", "current-time", "dateadd", "datediff", "dayname", "day-of-month",
                "day-of-week", "day-of-year", "extract", "formatdatetime", "hour", "last_day", "minute", "month",
                "monthname", "parsedatetime", "quarter", "second", "truncate", "week", "year", "date_trunc",
            ],
        ),
        ("functions/window", &["lead", "nth_value", "ntile", "ratio_to_report", "row_number"]),
        (
            "other",
            &[
                "at-time-zone", "boolean-test", "case", "concatenation", "conditions", "data-change-delta-table",
                "field-reference", "help", "invisible", "sequence", "set",
            ],
        ),
        ("parser", &["comments", "identifiers"]),
        (
            "predicates",
            &["between", "distinct", "in", "like", "null", "quantified-comparison-with-array", "type", "unique"],
        ),
        (
            "queries",
            &["derived-column-names", "distinct", "joins", "query-optimisations", "select", "table", "values", "window"],
        ),
    ];
    for (dir, names) in groups {
        for n in *names {
            v.push(format!("{dir}/{n}.sql"));
        }
    }
    v.push("other/two_phase_commit.sql".to_string());
    v.push("other/unique_include.sql".to_string());
    v
}

/// Whether a value read through `getBytes` is a byte string.
pub fn value_bytes(v: &Value) -> Option<Vec<u8>> {
    match v {
        Value::Varbinary(b) | Value::Binary(b) | Value::JavaObject(b) => Some(b.clone()),
        Value::Blob { data: crate::value::LobData::Small(b), .. } => Some(b.clone()),
        _ => None,
    }
}
