//! Replays the JDBC program [`super::convert_trace_file`] derives from a trace (its `Test.java`) through h2-rs's
//! JDBC layer, and records what every call answered, in the format `tools/Replay.java` writes for the real H2:
//!
//! ```text
//! <Test.java line>\t<kind>\t<fields...>
//!   R  label:type ...   a result set's columns; followed by one `r` record per row
//!   r  value ...        a row, each column as `ResultSet.getString`
//!   U  count            an update count
//!   B  count,...        the update counts of a batch
//!   X  true|false       what `Statement.execute` returned (then an R or U record follows)
//!   V  value            a scalar a getter returned
//!   E  code  message    the SQLException a call threw (errorCode, message)
//! ```
//!
//! Fields are escaped (`\\`, `\t`, `\n`, `\r`); SQL NULL is `\N`. The database path of the connection URL is
//! redirected to a directory of the caller's choosing and shown as `<dir>` in values.

use std::collections::HashMap;

use crate::jdbc::{
    JdbcConnection, JdbcDatabaseMetaData, JdbcPreparedStatement, JdbcResultSet, JdbcSavepoint, JdbcStatement,
};
use crate::message::DbException;

/// An argument of a call in the generated program.
#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    Str(String),
    Int(i32),
    Long(i64),
    Bool(bool),
    Null,
    Strings(Vec<String>),
    /// A reference to an earlier variable (a `Savepoint`, a `Clob`).
    Var(String),
}

impl Arg {
    pub fn as_str(&self) -> Option<&str> {
        if let Arg::Str(s) = self { Some(s) } else { None }
    }

    pub fn as_int(&self) -> Option<i32> {
        if let Arg::Int(i) = self { Some(*i) } else { None }
    }
}

/// One statement of the program: `[Type var = ]receiver.method(args);`.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    /// 1-based line number in the program.
    pub line: usize,
    pub var_type: Option<String>,
    pub var: Option<String>,
    pub receiver: String,
    pub method: String,
    pub args: Vec<Arg>,
}

fn parse_literal(s: &[char], pos: &mut usize) -> Option<Arg> {
    let c = *s.get(*pos)?;
    if c == '"' {
        let mut b = String::new();
        *pos += 1;
        loop {
            let c = *s.get(*pos)?;
            *pos += 1;
            match c {
                '"' => break,
                '\\' => {
                    let e = *s.get(*pos)?;
                    *pos += 1;
                    match e {
                        'n' => b.push('\n'),
                        't' => b.push('\t'),
                        'r' => b.push('\r'),
                        'b' => b.push('\u{8}'),
                        'f' => b.push('\u{c}'),
                        '"' => b.push('"'),
                        '\'' => b.push('\''),
                        '\\' => b.push('\\'),
                        'u' => {
                            let hex: String = s.get(*pos..*pos + 4)?.iter().collect();
                            *pos += 4;
                            let unit = u16::from_str_radix(&hex, 16).ok()?;
                            // surrogate pairs come as two escapes
                            if (0xD800..0xDC00).contains(&unit)
                                && s.get(*pos) == Some(&'\\')
                                && s.get(*pos + 1) == Some(&'u')
                            {
                                let hex2: String = s.get(*pos + 2..*pos + 6)?.iter().collect();
                                let low = u16::from_str_radix(&hex2, 16).ok()?;
                                *pos += 6;
                                b.push_str(&String::from_utf16_lossy(&[unit, low]));
                            } else {
                                b.push_str(&String::from_utf16_lossy(&[unit]));
                            }
                        }
                        '0'..='7' => {
                            let mut v = e as u32 - '0' as u32;
                            while let Some(d @ '0'..='7') = s.get(*pos) {
                                v = v * 8 + (*d as u32 - '0' as u32);
                                *pos += 1;
                            }
                            b.push(char::from_u32(v)?);
                        }
                        _ => return None,
                    }
                }
                c => b.push(c),
            }
        }
        return Some(Arg::Str(b));
    }
    const ARRAY: &str = "new String[]{";
    if s[*pos..].iter().take(ARRAY.len()).copied().eq(ARRAY.chars()) {
        *pos += ARRAY.len();
        let mut l = Vec::new();
        while *s.get(*pos)? != '}' {
            if let Arg::Str(x) = parse_literal(s, pos)? {
                l.push(x);
            }
            while matches!(s.get(*pos), Some(',' | ' ')) {
                *pos += 1;
            }
        }
        *pos += 1;
        return Some(Arg::Strings(l));
    }
    let start = *pos;
    while *pos < s.len() && s[*pos] != ',' && s[*pos] != ')' {
        *pos += 1;
    }
    let t: String = s[start..*pos].iter().collect();
    let t = t.trim();
    Some(match t {
        "null" => Arg::Null,
        "true" => Arg::Bool(true),
        "false" => Arg::Bool(false),
        _ if t.ends_with('L') && t[..t.len() - 1].parse::<i64>().is_ok() => Arg::Long(t[..t.len() - 1].parse().ok()?),
        _ => match t.parse::<i32>() {
            Ok(i) => Arg::Int(i),
            Err(_) => Arg::Var(t.to_string()),
        },
    })
}

/// Parses one line of the program; `None` for lines that are not calls (braces, declarations of the class).
pub fn parse_call(line_no: usize, line: &str) -> Option<Call> {
    let line = line.trim();
    if !line.ends_with(");") {
        return None;
    }
    let mut rest = line;
    let (mut var_type, mut var) = (None, None);
    if let (Some(eq), Some(paren)) = (rest.find(" = "), rest.find('(')) {
        if eq < paren {
            let mut tv = rest[..eq].split(' ');
            var_type = tv.next().map(str::to_string);
            var = tv.next().map(str::to_string);
            rest = &rest[eq + 3..];
        }
    }
    let paren = rest.find('(')?;
    let target = &rest[..paren];
    let dot = target.rfind('.')?;
    let chars: Vec<char> = rest.chars().collect();
    let mut pos = rest[..paren + 1].chars().count();
    let mut args = Vec::new();
    while *chars.get(pos)? != ')' {
        args.push(parse_literal(&chars, &mut pos)?);
        while matches!(chars.get(pos), Some(',' | ' ')) {
            pos += 1;
        }
    }
    Some(Call {
        line: line_no,
        var_type,
        var,
        receiver: target[..dot].to_string(),
        method: target[dot + 1..].to_string(),
        args,
    })
}

/// Every call of a generated program, in order.
pub fn parse_program(java: &str) -> Vec<Call> {
    java.lines().enumerate().filter_map(|(i, l)| parse_call(i + 1, l)).filter(|c| c.receiver != "Class").collect()
}

/// One output record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub line: usize,
    pub kind: String,
    pub fields: Vec<String>,
}

impl Record {
    pub fn format(&self) -> String {
        let mut s = format!("{}\t{}", self.line, self.kind);
        for f in &self.fields {
            s.push('\t');
            s.push_str(f);
        }
        s
    }
}

/// The record escape: `\\`, `\t`, `\n`, `\r`; `None` (SQL NULL) is `\N`.
pub fn escape(s: Option<&str>) -> String {
    let Some(s) = s else { return "\\N".to_string() };
    let mut b = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => b.push_str("\\\\"),
            '\t' => b.push_str("\\t"),
            '\n' => b.push_str("\\n"),
            '\r' => b.push_str("\\r"),
            c => b.push(c),
        }
    }
    b
}

/// Parses the output of `tools/Replay.java` (or of [`Replayer`]).
pub fn parse_records(text: &str) -> Vec<Record> {
    text.lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let mut parts = l.split('\t');
            let line = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
            let kind = parts.next().unwrap_or("").to_string();
            Record { line, kind, fields: parts.map(str::to_string).collect() }
        })
        .collect()
}

enum Object {
    Connection(JdbcConnection),
    Statement(JdbcStatement),
    Prepared(JdbcPreparedStatement),
    Meta(JdbcDatabaseMetaData),
    Savepoint(JdbcSavepoint),
    ResultSet,
    Other,
}

/// Runs a program through h2-rs's JDBC layer.
pub struct Replayer {
    dir: String,
    vars: HashMap<String, Object>,
    records: Vec<Record>,
    line: usize,
    inner_commit: Option<String>,
}

impl Replayer {
    /// `dir`: the directory the connection URL's database is redirected to (`mem:`: an in-memory database of the
    /// same name).
    pub fn new(dir: &str) -> Self {
        Replayer { dir: dir.to_string(), vars: HashMap::new(), records: Vec::new(), line: 0, inner_commit: None }
    }

    pub fn records(&self) -> &[Record] {
        &self.records
    }

    pub fn into_records(self) -> Vec<Record> {
        self.records
    }

    fn rec(&mut self, kind: &str, fields: Vec<String>) {
        self.records.push(Record { line: self.line, kind: kind.to_string(), fields });
    }

    fn error(&mut self, e: &DbException) {
        self.rec("E", vec![e.error_code.to_string(), escape(Some(&e.message()))]);
    }

    fn result(&mut self, rs: &JdbcResultSet) {
        let cols = rs.columns().iter().map(|(l, t)| escape(Some(&format!("{l}:{t}")))).collect();
        self.rec("R", cols);
        for r in 0..rs.row_count() {
            let row = (0..rs.columns().len()).map(|c| escape(rs.get_string(r, c).as_deref())).collect();
            self.rec("r", row);
        }
    }

    fn value(&mut self, v: String) {
        let v = v.replace(&self.dir, "<dir>");
        self.rec("V", vec![escape(Some(&v))]);
    }

    /// `jdbc:h2:file:<path>/keycloakdb;settings` → `jdbc:h2:file:<dir>/keycloakdb;settings`.
    fn redirect(&self, url: &str) -> String {
        let (head, tail) = match url.find(';') {
            Some(i) => (&url[..i], &url[i..]),
            None => (url, ""),
        };
        // The database name: after the path's last `/`, or after the URL's last `:` (`jdbc:h2:mem:<name>`).
        let name = &head[head.rfind(['/', ':']).map_or(0, |i| i + 1)..];
        if self.dir == "mem:" {
            return format!("jdbc:h2:mem:{name}{tail}");
        }
        format!("jdbc:h2:file:{}/{name}{tail}", self.dir)
    }

    /// Runs every call of the program.
    pub fn run(&mut self, calls: &[Call]) {
        for c in calls {
            self.line = c.line;
            if let Err(e) = self.call(c) {
                self.error(&e);
            }
        }
    }

    fn call(&mut self, c: &Call) -> Result<(), DbException> {
        let gap = |what: &str| DbException::unsupported(&format!("JDBC call {what}"));
        if c.receiver == "DriverManager" {
            let s = |i: usize| c.args.get(i).and_then(Arg::as_str).unwrap_or("").to_string();
            let conn = JdbcConnection::connect(&self.redirect(&s(0)), &s(1), &s(2))?;
            self.vars.insert(c.var.clone().unwrap_or_default(), Object::Connection(conn));
            return Ok(());
        }
        let inner = self.inner_commit.take();
        if inner.as_deref() == Some(c.receiver.as_str()) && c.method == "commit" && c.args.is_empty() {
            return Ok(());
        }
        let m = c.method.as_str();
        let a = &c.args;
        let int = |i: usize| a.get(i).and_then(Arg::as_int).unwrap_or(0);
        let Some(obj) = self.vars.get_mut(&c.receiver) else {
            // result sets of metadata calls are traced by id without a declaration; their reads change nothing
            if c.receiver.starts_with("rs") {
                return Ok(());
            }
            return Err(gap(&format!("on unknown receiver {}", c.receiver)));
        };
        let mut new_var: Option<Object> = None;
        match obj {
            Object::Connection(conn) => match m {
                "getMetaData" => new_var = Some(Object::Meta(conn.get_meta_data())),
                "createStatement" => new_var = Some(Object::Statement(conn.create_statement())),
                "prepareStatement" => {
                    let sql = a.first().and_then(Arg::as_str).unwrap_or("");
                    new_var = Some(Object::Prepared(conn.prepare_statement(sql)?));
                }
                "setAutoCommit" => {
                    let on = matches!(a.first(), Some(Arg::Bool(true)));
                    if on && !conn.get_auto_commit()? {
                        self.inner_commit = Some(c.receiver.clone());
                    }
                    let Some(Object::Connection(conn)) = self.vars.get_mut(&c.receiver) else { unreachable!() };
                    conn.set_auto_commit(on)?;
                }
                "getAutoCommit" => {
                    let v = conn.get_auto_commit()?;
                    self.value(v.to_string());
                }
                "commit" => conn.commit()?,
                "rollback" => match a.first() {
                    None => conn.rollback()?,
                    Some(Arg::Var(sp)) => {
                        let sp = match self.vars.get(sp) {
                            Some(Object::Savepoint(sp)) => sp.clone(),
                            _ => return Err(gap("rollback to an unknown savepoint")),
                        };
                        let Some(Object::Connection(conn)) = self.vars.get_mut(&c.receiver) else { unreachable!() };
                        conn.rollback_to_savepoint(&sp)?;
                    }
                    _ => return Err(gap("rollback")),
                },
                "setSavepoint" => new_var = Some(Object::Savepoint(conn.set_savepoint()?)),
                "getCatalog" => {
                    let v = conn.get_catalog()?;
                    self.value(v);
                }
                "getSchema" => {
                    let v = conn.get_schema()?;
                    self.value(v);
                }
                "isClosed" => {
                    let v = conn.is_closed();
                    self.value(v.to_string());
                }
                "getTransactionIsolation" => {
                    let v = conn.get_transaction_isolation()?;
                    self.value(v.to_string());
                }
                // not recorded (as tools/Replay.java): performed for its side effects only
                "getWarnings" => {
                    conn.get_warnings()?;
                }
                "clearWarnings" => conn.clear_warnings()?,
                "close" => conn.close()?,
                "createClob" | "createNClob" => new_var = Some(Object::Other),
                _ => return Err(gap(&format!("Connection.{m}"))),
            },
            Object::Meta(meta) => {
                if let Some(rs) = meta.result_set_call(m, a)? {
                    self.result(&rs);
                } else if let Some(v) = meta.scalar(m)? {
                    self.value(v);
                } else if m == "getConnection" {
                    // returns the connection object itself
                } else {
                    return Err(gap(&format!("DatabaseMetaData.{m}")));
                }
            }
            Object::Statement(st) => match m {
                "execute" => {
                    let sql = a.first().and_then(Arg::as_str).unwrap_or("");
                    let b = st.execute(sql)?;
                    let rs = st.get_result_set().cloned();
                    let count = st.get_update_count();
                    self.rec("X", vec![b.to_string()]);
                    match rs {
                        Some(rs) if b => self.result(&rs),
                        _ => self.rec("U", vec![count.to_string()]),
                    }
                }
                "executeQuery" => {
                    let sql = a.first().and_then(Arg::as_str).unwrap_or("");
                    let rs = st.execute_query(sql)?;
                    self.result(&rs);
                    new_var = Some(Object::ResultSet);
                }
                "executeUpdate" => {
                    let sql = a.first().and_then(Arg::as_str).unwrap_or("");
                    let n = st.execute_update(sql)?;
                    self.rec("U", vec![n.to_string()]);
                }
                "getUpdateCount" | "getMoreResults" | "getWarnings" | "clearWarnings" | "close" | "getFetchSize"
                | "setFetchSize" | "isClosed" => {
                    if m == "getMoreResults" {
                        st.get_more_results();
                    }
                    if m == "close" {
                        st.close();
                    }
                    let v = match m {
                        "getFetchSize" => Some(st.get_fetch_size().to_string()),
                        "isClosed" => Some(st.is_closed().to_string()),
                        _ => None,
                    };
                    if let Some(v) = v {
                        self.value(v);
                    }
                }
                _ => return Err(gap(&format!("Statement.{m}"))),
            },
            Object::Prepared(p) => match m {
                "setString" | "setNString" => {
                    p.set_string(int(0), a.get(1).and_then(Arg::as_str).map(str::to_string))?
                }
                "setInt" => p.set_int(int(0), int(1))?,
                "setLong" => p.set_long(int(0), if let Some(Arg::Long(v)) = a.get(1) { *v } else { 0 })?,
                "setByte" => p.set_byte(int(0), int(1) as i8)?,
                "setShort" => p.set_short(int(0), int(1) as i16)?,
                "setBoolean" => p.set_boolean(int(0), matches!(a.get(1), Some(Arg::Bool(true))))?,
                "setNull" => p.set_null(int(0), int(1))?,
                "executeQuery" => {
                    let rs = p.execute_query()?;
                    self.result(&rs);
                    new_var = Some(Object::ResultSet);
                }
                "executeUpdate" => {
                    let n = p.execute_update()?;
                    self.rec("U", vec![n.to_string()]);
                }
                "execute" => {
                    let b = p.execute()?;
                    let rs = p.get_result_set().cloned();
                    let count = p.get_update_count();
                    self.rec("X", vec![b.to_string()]);
                    match rs {
                        Some(rs) if b => self.result(&rs),
                        _ => self.rec("U", vec![count.to_string()]),
                    }
                }
                "addBatch" => p.add_batch()?,
                "clearBatch" => p.clear_batch(),
                "executeBatch" => {
                    let counts = |v: &[i64]| v.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
                    match p.execute_batch() {
                        Ok(v) => self.rec("B", vec![counts(&v)]),
                        Err((e, v)) => {
                            self.error(&e);
                            self.rec("B", vec![counts(&v)]);
                        }
                    }
                }
                "getQueryTimeout" => {
                    let v = p.get_query_timeout();
                    self.value(v.to_string());
                }
                "getMaxRows" => {
                    let v = p.get_max_rows();
                    self.value(v.to_string());
                }
                "isClosed" => {
                    let v = p.is_closed();
                    self.value(v.to_string());
                }
                "setFetchSize" | "close" | "getWarnings" | "clearWarnings" | "getUpdateCount" | "getMoreResults" => {
                    if m == "close" {
                        p.close();
                    }
                }
                _ => return Err(gap(&format!("PreparedStatement.{m}"))),
            },
            Object::ResultSet | Object::Savepoint(_) | Object::Other => {}
        }
        if let (Some(var), Some(obj)) = (&c.var, new_var) {
            self.vars.insert(var.clone(), obj);
        } else if let Some(var) = &c.var {
            // a variable bound to something the replay does not model (ResultSetMetaData, ...)
            self.vars.entry(var.clone()).or_insert(Object::Other);
        }
        Ok(())
    }
}

#[cfg(test)]
mod redirect_tests {
    use super::Replayer;

    #[test]
    fn urls_are_redirected_to_the_replay_directory_or_memory() {
        let url = "jdbc:h2:file:/opt/keycloak/bin/../data/h2/keycloakdb;NON_KEYWORDS=VALUE";
        assert_eq!(Replayer::new("/tmp/x").redirect(url), "jdbc:h2:file:/tmp/x/keycloakdb;NON_KEYWORDS=VALUE");
        assert_eq!(Replayer::new("mem:").redirect(url), "jdbc:h2:mem:keycloakdb;NON_KEYWORDS=VALUE");
        assert_eq!(
            Replayer::new("mem:").redirect("jdbc:h2:mem:keycloakdb;DB_CLOSE_DELAY=0"),
            "jdbc:h2:mem:keycloakdb;DB_CLOSE_DELAY=0"
        );
    }
}
