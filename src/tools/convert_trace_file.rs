//! `org.h2.tools.ConvertTraceFile`: turns a `.trace.db` written at `TRACE_LEVEL_FILE=3` into the Java program its
//! `/**/` lines describe and the SQL script its `/*SQL ...*/` lines describe, followed by per-statement statistics.

use std::collections::HashMap;

use crate::message::DbException;
use crate::util::string_utils::{java_decode, pad};

/// One distinct statement (`ConvertTraceFile.Stat`): the SQL text without parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    /// UTF-16 units, as `String.compareTo` orders them.
    pub sql: Vec<u16>,
    pub execute_count: i32,
    pub time: i64,
    pub result_count: i64,
}

impl Stat {
    pub fn sql_string(&self) -> String {
        String::from_utf16_lossy(&self.sql)
    }

    /// `Stat.compareTo`: most time first, then most executions, then by SQL.
    fn compare(&self, other: &Stat) -> std::cmp::Ordering {
        other
            .time
            .cmp(&self.time)
            .then_with(|| other.execute_count.cmp(&self.execute_count))
            .then_with(|| self.sql.cmp(&other.sql))
    }
}

/// The two outputs of `ConvertTraceFile.convertFile`, plus the statistics behind the script's trailer.
#[derive(Clone, Debug, Default)]
pub struct Converted {
    /// The `-javaClass` file's content.
    pub java: String,
    /// The `-script` file's content.
    pub script: String,
    /// The statistics, in the order the script lists them.
    pub stats: Vec<Stat>,
    /// Every traced statement in order: the SQL as executed (parameters appended, as H2 traces them).
    pub statements: Vec<String>,
}

#[derive(Debug)]
pub enum ConvertError {
    Format(DbException),
    /// What the Java tool would throw as `NumberFormatException` / `StringIndexOutOfBoundsException`.
    Malformed(String),
}

impl std::fmt::Display for ConvertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConvertError::Format(e) => write!(f, "{e}"),
            ConvertError::Malformed(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for ConvertError {}

/// `BufferedReader.readLine` over UTF-8 text (malformed input replaced, as `InputStreamReader` does): lines end at
/// `\n`, `\r` or `\r\n`.
fn read_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                lines.push(&text[start..i]);
                start = i + 1;
            }
            b'\r' => {
                lines.push(&text[start..i]);
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 1;
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < bytes.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// `ConvertTraceFile.convertFile` over the bytes of a trace file. `java_class_name` is the `-javaClass` argument
/// (a path whose last segment names the class).
pub fn convert(trace: &[u8], java_class_name: &str) -> Result<Converted, ConvertError> {
    let text = String::from_utf8_lossy(trace);
    let mut java = String::new();
    let mut script = String::new();
    let mut statements = Vec::new();
    let mut stats: HashMap<Vec<u16>, Stat> = HashMap::new();
    let mut time_total: i64 = 0;

    java.push_str("import java.io.*;\n");
    java.push_str("import java.sql.*;\n");
    java.push_str("import java.math.*;\n");
    java.push_str("import java.util.Calendar;\n");
    let cn = java_class_name.replace('\\', "/");
    let cn = match cn.rfind('/') {
        Some(idx) if idx > 0 => cn[idx + 1..].to_string(),
        _ => cn,
    };
    java.push_str(&format!("public class {cn} {{\n"));
    java.push_str("    public static void main(String... args) throws Exception {\n");
    java.push_str("        Class.forName(\"org.h2.Driver\");\n");

    for line in read_lines(&text) {
        if let Some(rest) = line.strip_prefix("/**/") {
            java.push_str("        ");
            java.push_str(rest);
            java.push('\n');
        } else if line.starts_with("/*SQL") {
            let Some(end) = line.find("*/") else {
                return Err(ConvertError::Malformed(format!("no end of comment: {line}")));
            };
            let encoded: Vec<u16> = line[end + 2..].encode_utf16().collect();
            let sql = java_decode(&encoded).map_err(ConvertError::Format)?;
            // "/*SQL*/" with nothing in between is a substring of length 0 only if end == 5
            let head = if end >= 5 { &line[5..end] } else { "" };
            if !head.is_empty() {
                let mut statement = sql.clone();
                let mut count: i32 = 0;
                let mut time: i64 = 0;
                let head = head.trim_matches(|c: char| c <= ' ');
                let mut tokens = head.split([' ', ':']).filter(|t| !t.is_empty());
                while let Some(token) = tokens.next() {
                    let mut next =
                        || tokens.next().ok_or_else(|| ConvertError::Malformed(format!("missing value after {token}")));
                    match token {
                        "l" => {
                            let v = next()?;
                            let len: usize =
                                v.parse().map_err(|_| ConvertError::Malformed(format!("For input string: \"{v}\"")))?;
                            if len > sql.len() {
                                return Err(ConvertError::Malformed(format!(
                                    "begin 0, end {len}, length {}",
                                    sql.len()
                                )));
                            }
                            statement = sql[..len].to_vec();
                            statement.push(b';' as u16);
                        }
                        "#" => {
                            let v = next()?;
                            count =
                                v.parse().map_err(|_| ConvertError::Malformed(format!("For input string: \"{v}\"")))?;
                        }
                        "t" => {
                            let v = next()?;
                            time =
                                v.parse().map_err(|_| ConvertError::Malformed(format!("For input string: \"{v}\"")))?;
                        }
                        _ => {}
                    }
                }
                let stat = stats.entry(statement.clone()).or_insert_with(|| Stat {
                    sql: statement,
                    execute_count: 0,
                    time: 0,
                    result_count: 0,
                });
                stat.execute_count += 1;
                stat.result_count += count as i64;
                stat.time += time;
                time_total += time;
            }
            let sql = String::from_utf16_lossy(&sql);
            script.push_str(&sql);
            script.push('\n');
            statements.push(sql);
        }
    }
    java.push_str("    }\n");
    java.push_str("}\n");

    let mut list: Vec<Stat> = stats.into_values().collect();
    list.sort_by(|a, b| a.compare(b));
    if !list.is_empty() {
        script.push_str("-----------------------------------------\n");
        script.push_str("-- SQL Statement Statistics\n");
        script.push_str("-- time: total time in milliseconds (accumulated)\n");
        script.push_str("-- count: how many times the statement ran\n");
        script.push_str("-- result: total update count or row count\n");
        script.push_str("-----------------------------------------\n");
        script.push_str("-- self accu    time   count  result sql\n");
        // `int accumTime` in Java: accumulated with narrowing
        let mut accum_time: i32 = 0;
        if time_total == 0 {
            time_total = 1;
        }
        let pad_number = |n: i64, digits: i32| pad(&n.to_string(), digits, ' ', false);
        for stat in &list {
            accum_time = (accum_time as i64).wrapping_add(stat.time) as i32;
            script.push_str("-- ");
            script.push_str(&pad_number(100i64.wrapping_mul(stat.time) / time_total, 3));
            script.push_str("% ");
            script.push_str(&pad_number(100i32.wrapping_mul(accum_time) as i64 / time_total, 3));
            script.push('%');
            script.push_str(&pad_number(stat.time, 8));
            script.push_str(&pad_number(stat.execute_count as i64, 8));
            script.push_str(&pad_number(stat.result_count, 8));
            script.push(' ');
            script.push_str(&stat.sql_string().replace(['\r', '\n'], " "));
            script.push('\n');
        }
    }
    Ok(Converted { java, script, stats: list, statements })
}
