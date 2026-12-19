//! `org.h2.tools.Csv`: the reader and writer behind `CSVREAD` and `CSVWRITE`, ported (the options, the quoting and
//! escaping rules, the pseudo-BOM, the column names). The JDBC ResultSet side of the class (`SimpleResultSet`) is not
//! part of it: [`Csv::read`] answers the column names and the rows as strings, and [`Csv::write_rows`] takes them.

use crate::message::{self, DbException};

type R<T> = Result<T, DbException>;

/// The options of `Csv` (fields as upstream names them; a `char` field of 0 means "none").
#[derive(Clone, Debug)]
pub struct Csv {
    pub escape_character: char,
    pub field_delimiter: char,
    pub field_separator_read: char,
    pub field_separator_write: Option<String>,
    pub case_sensitive_column_names: bool,
    pub preserve_whitespace: bool,
    pub write_column_header: bool,
    pub line_comment: char,
    pub line_separator: String,
    pub null_string: Option<String>,
    pub quoted_nulls: bool,
}

impl Default for Csv {
    fn default() -> Self {
        Csv {
            escape_character: '"',
            field_delimiter: '"',
            field_separator_read: ',',
            field_separator_write: Some(",".to_string()),
            case_sensitive_column_names: false,
            preserve_whitespace: false,
            write_column_header: true,
            line_comment: '\0',
            // System.lineSeparator()
            line_separator: "\n".to_string(),
            null_string: Some(String::new()),
            quoted_nulls: false,
        }
    }
}

/// `String.trim()`: the characters up to U+0020 go.
fn java_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c <= ' ')
}

/// `StringUtils.arraySplit(s, separator, trim)`: a backslash escapes the next character; `None` for `null`.
pub fn array_split(s: Option<&str>, separator: char, trim: bool) -> Option<Vec<String>> {
    let s = s?;
    if s.is_empty() {
        return Some(Vec::new());
    }
    let chars: Vec<char> = s.chars().collect();
    let mut list = Vec::new();
    let mut buff = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == separator {
            list.push(if trim { java_trim(&buff).to_string() } else { buff.clone() });
            buff.clear();
        } else if c == '\\' && i < chars.len() - 1 {
            i += 1;
            buff.push(chars[i]);
        } else {
            buff.push(c);
        }
        i += 1;
    }
    list.push(if trim { java_trim(&buff).to_string() } else { buff });
    Some(list)
}

/// `Utils.parseBoolean(value, defaultValue, false)`.
fn parse_boolean(value: &str, default: bool) -> bool {
    match value.chars().count() {
        1 => {
            if value == "1" || value.eq_ignore_ascii_case("t") || value.eq_ignore_ascii_case("y") {
                return true;
            }
            if value == "0" || value.eq_ignore_ascii_case("f") || value.eq_ignore_ascii_case("n") {
                return false;
            }
        }
        2 if value.eq_ignore_ascii_case("no") => return false,
        3 if value.eq_ignore_ascii_case("yes") => return true,
        4 if value.eq_ignore_ascii_case("true") => return true,
        5 if value.eq_ignore_ascii_case("false") => return false,
        _ => {}
    }
    default
}

/// `CSVWriteFunction.setCsvDelimiterEscape`.
pub fn set_delimiter_escape(
    csv: &mut Csv,
    field_separator: Option<&str>,
    field_delimiter: Option<&str>,
    escape_character: Option<&str>,
) {
    if let Some(fs) = field_separator {
        csv.field_separator_write = Some(fs.to_string());
        if let Some(c) = fs.chars().next() {
            csv.field_separator_read = c;
        }
    }
    if let Some(fd) = field_delimiter {
        csv.field_delimiter = fd.chars().next().unwrap_or('\0');
    }
    if let Some(ec) = escape_character {
        csv.escape_character = ec.chars().next().unwrap_or('\0');
    }
}

/// The text decoding or encoding of a `charset` name (`Charset.forName`); only the character sets a Rust build
/// carries without a table are known.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Charset {
    Utf8,
    Latin1,
    Ascii,
    Utf16Be,
    Utf16Le,
}

fn charset(name: Option<&str>) -> R<Charset> {
    let Some(name) = name else { return Ok(Charset::Utf8) };
    Ok(match name.to_ascii_uppercase().as_str() {
        "UTF-8" | "UTF8" => Charset::Utf8,
        "ISO-8859-1" | "ISO8859_1" | "ISO_8859_1" | "LATIN1" | "L1" | "8859_1" | "ISO8859-1" | "IBM819" => {
            Charset::Latin1
        }
        "US-ASCII" | "ASCII" | "ISO646-US" => Charset::Ascii,
        "UTF-16" | "UTF-16BE" | "UTF16" | "UNICODEBIGUNMARKED" => Charset::Utf16Be,
        "UTF-16LE" | "UNICODELITTLEUNMARKED" => Charset::Utf16Le,
        _ => {
            return Err(DbException::get(
                message::GENERAL_ERROR_1,
                &[&format!("java.nio.charset.UnsupportedCharsetException: {name}")],
            ));
        }
    })
}

/// `new InputStreamReader(in, name)` read to the end: the text of the bytes in the character set (the JVM default,
/// UTF-8, for `None`).
pub fn decode_text(bytes: &[u8], charset_name: Option<&str>) -> R<String> {
    Ok(decode(bytes, charset(charset_name)?).into_iter().collect())
}

fn decode(bytes: &[u8], cs: Charset) -> Vec<char> {
    match cs {
        Charset::Utf8 => String::from_utf8_lossy(bytes).chars().collect(),
        Charset::Latin1 => bytes.iter().map(|&b| b as char).collect(),
        Charset::Ascii => bytes.iter().map(|&b| if b < 128 { b as char } else { '\u{fffd}' }).collect(),
        Charset::Utf16Be | Charset::Utf16Le => {
            let units: Vec<u16> = bytes
                .chunks(2)
                .map(|c| {
                    let (a, b) = (c[0], *c.get(1).unwrap_or(&0));
                    if cs == Charset::Utf16Be { u16::from_be_bytes([a, b]) } else { u16::from_le_bytes([a, b]) }
                })
                .collect();
            char::decode_utf16(units).map(|r| r.unwrap_or('\u{fffd}')).collect()
        }
    }
}

fn encode(text: &str, cs: Charset) -> Vec<u8> {
    match cs {
        Charset::Utf8 => text.as_bytes().to_vec(),
        Charset::Latin1 => text.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).collect(),
        Charset::Ascii => text.chars().map(|c| if (c as u32) < 128 { c as u8 } else { b'?' }).collect(),
        Charset::Utf16Be => text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
        Charset::Utf16Le => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
    }
}

/// A reader over the file's characters, as `Csv.readChar` / `pushBack` see them: at the end `-1` comes back once
/// with the position moved past it and afterwards with the position unchanged.
struct Input {
    chars: Vec<char>,
    pos: usize,
    end_of_file: bool,
    end_of_line: bool,
}

impl Input {
    fn read_char(&mut self) -> i32 {
        if !self.end_of_file && self.pos < self.chars.len() {
            let c = self.chars[self.pos];
            self.pos += 1;
            return c as i32;
        }
        if !self.end_of_file {
            self.end_of_file = true;
            self.pos = self.chars.len() + 1;
        }
        -1
    }

    fn push_back(&mut self) {
        self.pos -= 1;
    }

    fn slice(&self, start: usize, end: usize) -> String {
        self.chars[start.min(self.chars.len())..end.min(self.chars.len())].iter().collect()
    }
}

/// An opened CSV text: the column names, then [`CsvReader::read_row`].
pub struct CsvReader<'a> {
    csv: &'a Csv,
    input: Input,
    pub column_names: Vec<String>,
}

impl Csv {
    /// `Csv.setOptions`: the character set named, if any.
    pub fn set_options(&mut self, options: &str) -> R<Option<String>> {
        let mut charset = None;
        for pair in array_split(Some(options), ' ', false).unwrap_or_default() {
            if pair.is_empty() {
                continue;
            }
            let chars: Vec<char> = pair.chars().collect();
            let Some(index) = chars.iter().position(|&c| c == '=') else {
                // trimSubstring(pair, 0, -1) is substring(0, -1)
                return Err(DbException::get(
                    message::GENERAL_ERROR_1,
                    &[&format!("java.lang.StringIndexOutOfBoundsException: begin 0, end -1, length {}", chars.len())],
                ));
            };
            let key: String = java_trim(&chars[..index].iter().collect::<String>()).to_string();
            let value: String = chars[index + 1..].iter().collect();
            let ch = value.chars().next().unwrap_or('\0');
            let is = |names: &[&str]| names.iter().any(|n| key.eq_ignore_ascii_case(n));
            if is(&["escape", "esc", "escapeCharacter"]) {
                self.escape_character = ch;
            } else if is(&["fieldDelimiter", "fieldDelim"]) {
                self.field_delimiter = ch;
            } else if is(&["fieldSeparator", "fieldSep"]) {
                self.field_separator_read = ch;
                self.field_separator_write = Some(value);
            } else if is(&["lineComment", "lineCommentCharacter"]) {
                self.line_comment = ch;
            } else if is(&["lineSeparator", "lineSep"]) {
                self.line_separator = value;
            } else if is(&["null", "nullString"]) {
                self.null_string = Some(value);
            } else if is(&["quotedNulls"]) {
                self.quoted_nulls = parse_boolean(&value, false);
            } else if is(&["charset", "characterSet"]) {
                charset = Some(value);
            } else if is(&["preserveWhitespace"]) {
                self.preserve_whitespace = parse_boolean(&value, false);
            } else if is(&["writeColumnHeader"]) {
                self.write_column_header = parse_boolean(&value, true);
            } else if is(&["caseSensitiveColumnNames"]) {
                self.case_sensitive_column_names = parse_boolean(&value, false);
            } else {
                return Err(DbException::get(message::FEATURE_NOT_SUPPORTED_1, &[&key]));
            }
        }
        Ok(charset)
    }

    /// `Csv.read(fileName, colNames, charset)`: the file opened, the header read when no names are given.
    pub fn read(
        &self,
        file_name: &str,
        col_names: Option<Vec<String>>,
        charset_name: Option<&str>,
    ) -> R<CsvReader<'_>> {
        let io = || DbException::get(message::IO_EXCEPTION_1, &[&format!("IOException reading {file_name}")]);
        let cs = charset(charset_name)?;
        let bytes = std::fs::read(file_name).map_err(|_| io())?;
        let mut chars = decode(&bytes, cs);
        // Microsoft Excel compatibility: ignore the pseudo-BOM
        if chars.first() == Some(&'\u{feff}') {
            chars.remove(0);
        }
        let mut r = CsvReader {
            csv: self,
            input: Input { chars, pos: 0, end_of_file: false, end_of_line: false },
            column_names: Vec::new(),
        };
        let names = match col_names {
            Some(n) => n,
            None => r.read_header(),
        };
        r.column_names = make_column_names_unique(names);
        Ok(r)
    }

    /// `Csv.write(...)`'s `writeResultSet`: the header and the rows, as the file's text.
    pub fn write_rows(&self, labels: &[String], rows: &[Vec<Option<String>>]) -> String {
        let mut out = String::new();
        if self.write_column_header {
            let row: Vec<Option<&str>> = labels.iter().map(|l| Some(l.as_str())).collect();
            self.write_row(&mut out, &row);
        }
        for r in rows {
            let row: Vec<Option<&str>> = r.iter().map(|v| v.as_deref()).collect();
            self.write_row(&mut out, &row);
        }
        out
    }

    /// `Csv.write(file, rs, charset)`: the text in the character set, to the file.
    pub fn write_file(&self, file_name: Option<&str>, text: &str, charset_name: Option<&str>) -> R<()> {
        let io = || {
            DbException::get(
                message::IO_EXCEPTION_1,
                &[&format!("IOException writing {}", file_name.unwrap_or("null"))],
            )
        };
        let file_name = file_name.ok_or_else(io)?;
        // FilePathDisk.newOutputStream creates the parent directories and the (empty) file, before the writer
        // for the character set is made
        if let Some(parent) = std::path::Path::new(file_name).parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|_| io())?;
            }
        }
        let mut file = std::fs::File::create(file_name).map_err(|_| io())?;
        let cs = charset(charset_name).map_err(|_| io())?;
        std::io::Write::write_all(&mut file, &encode(text, cs)).map_err(|_| io())
    }

    fn write_row(&self, out: &mut String, values: &[Option<&str>]) {
        for (i, v) in values.iter().enumerate() {
            if i > 0 {
                if let Some(sep) = &self.field_separator_write {
                    out.push_str(sep);
                }
            }
            match v {
                Some(s) => {
                    if self.escape_character != '\0' {
                        if self.field_delimiter != '\0' {
                            out.push(self.field_delimiter);
                        }
                        out.push_str(&self.escape(s));
                        if self.field_delimiter != '\0' {
                            out.push(self.field_delimiter);
                        }
                    } else {
                        out.push_str(s);
                    }
                }
                None => {
                    if let Some(n) = &self.null_string {
                        if self.quoted_nulls && self.field_delimiter != '\0' {
                            out.push(self.field_delimiter);
                            out.push_str(n);
                            out.push(self.field_delimiter);
                        } else {
                            out.push_str(n);
                        }
                    }
                }
            }
        }
        out.push_str(&self.line_separator);
    }

    fn escape(&self, data: &str) -> String {
        if !data.contains(self.field_delimiter)
            && (self.escape_character == self.field_delimiter || !data.contains(self.escape_character))
        {
            return data.to_string();
        }
        let mut buff = String::with_capacity(data.len());
        for ch in data.chars() {
            if ch == self.field_delimiter || ch == self.escape_character {
                buff.push(self.escape_character);
            }
            buff.push(ch);
        }
        buff
    }
}

/// `Csv.isSimpleColumnName`.
fn is_simple_column_name(name: &str) -> bool {
    let mut any = false;
    for (i, ch) in name.chars().enumerate() {
        any = true;
        let ok = if i == 0 { ch == '_' || ch.is_alphabetic() } else { ch == '_' || ch.is_alphanumeric() };
        if !ok {
            return false;
        }
    }
    any
}

/// `Csv.makeColumnNamesUnique`.
fn make_column_names_unique(mut names: Vec<String>) -> Vec<String> {
    for i in 0..names.len() {
        let mut buff = if names[i].is_empty() { format!("C{}", i + 1) } else { names[i].clone() };
        let mut j = 0;
        while j < i {
            if buff == names[j] {
                buff.push('1');
                j = 0;
            } else {
                j += 1;
            }
        }
        names[i] = buff;
    }
    names
}

impl CsvReader<'_> {
    /// `Csv.readHeader`.
    fn read_header(&mut self) -> Vec<String> {
        let mut list: Vec<String> = Vec::new();
        loop {
            match self.read_value() {
                None => {
                    if self.input.end_of_line {
                        if self.input.end_of_file || !list.is_empty() {
                            break;
                        }
                    } else {
                        list.push(format!("COLUMN{}", list.len()));
                    }
                }
                Some(mut v) => {
                    if v.is_empty() {
                        v = format!("COLUMN{}", list.len());
                    } else if !self.csv.case_sensitive_column_names && is_simple_column_name(&v) {
                        v = crate::util::string_utils::to_upper_english(&v);
                    }
                    list.push(v);
                    if self.input.end_of_line {
                        break;
                    }
                }
            }
        }
        list
    }

    /// `Csv.readRow`: the next row's values (`None` is NULL), or `None` at the end of the file.
    pub fn read_row(&mut self) -> Option<Vec<Option<String>>> {
        let n = self.column_names.len();
        let mut row: Vec<Option<String>> = vec![None; n];
        let mut i = 0;
        loop {
            let v = self.read_value();
            if v.is_none() && self.input.end_of_line {
                if i == 0 {
                    if self.input.end_of_file {
                        return None;
                    }
                    // empty line
                    continue;
                }
                break;
            }
            if i < n {
                // an empty string is NULL, so that a zero-length string is never converted to a number
                row[i] = if self.csv.quoted_nulls {
                    match v {
                        Some(s) if self.csv.null_string.as_deref() != Some(s.as_str()) => Some(s),
                        _ => None,
                    }
                } else {
                    v
                };
                i += 1;
            }
            if self.input.end_of_line {
                break;
            }
        }
        Some(row)
    }

    /// `Csv.readValue`.
    fn read_value(&mut self) -> Option<String> {
        let csv = self.csv;
        let (fd, esc, fsr) = (csv.field_delimiter as i32, csv.escape_character as i32, csv.field_separator_read as i32);
        let inp = &mut self.input;
        inp.end_of_line = false;
        let mut start = inp.pos;
        loop {
            let mut ch = inp.read_char();
            if ch == fd {
                // delimited value
                let mut contains_escape = false;
                start = inp.pos;
                let sep;
                loop {
                    ch = inp.read_char();
                    if ch == fd {
                        ch = inp.read_char();
                        if ch != fd {
                            sep = 2;
                            break;
                        }
                        contains_escape = true;
                    } else if ch == esc {
                        ch = inp.read_char();
                        if ch < 0 {
                            sep = 1;
                            break;
                        }
                        contains_escape = true;
                    } else if ch < 0 {
                        sep = 1;
                        break;
                    }
                }
                let mut s = inp.slice(start, (inp.pos).saturating_sub(sep));
                if contains_escape {
                    s = self.un_escape(&s);
                }
                let inp = &mut self.input;
                loop {
                    if ch == fsr {
                        break;
                    } else if ch == '\n' as i32 || ch < 0 || ch == '\r' as i32 {
                        inp.end_of_line = true;
                        break;
                    } else if ch == ' ' as i32 || ch == '\t' as i32 {
                        // ignore
                    } else {
                        inp.push_back();
                        break;
                    }
                    ch = inp.read_char();
                }
                return Some(s);
            } else if ch == '\n' as i32 || ch < 0 || ch == '\r' as i32 {
                inp.end_of_line = true;
                return None;
            } else if ch == fsr {
                // null
                return None;
            } else if ch <= ' ' as i32 {
                // ignore spaces
            } else if csv.line_comment != '\0' && ch == csv.line_comment as i32 {
                // comment until end of line
                loop {
                    ch = inp.read_char();
                    if ch == '\n' as i32 || ch < 0 || ch == '\r' as i32 {
                        break;
                    }
                }
                inp.end_of_line = true;
                return None;
            } else {
                // un-delimited value
                loop {
                    ch = inp.read_char();
                    if ch == fsr {
                        break;
                    } else if ch == '\n' as i32 || ch < 0 || ch == '\r' as i32 {
                        inp.end_of_line = true;
                        break;
                    }
                }
                let mut s = inp.slice(start, inp.pos.saturating_sub(1));
                if !csv.preserve_whitespace {
                    s = java_trim(&s).to_string();
                }
                // check the un-delimited value for the null string
                return if csv.null_string.as_deref() == Some(s.as_str()) { None } else { Some(s) };
            }
        }
    }

    /// `Csv.unEscape`.
    fn un_escape(&self, s: &str) -> String {
        let chars: Vec<char> = s.chars().collect();
        let (esc, fd) = (self.csv.escape_character, self.csv.field_delimiter);
        let mut buff = String::with_capacity(s.len());
        let mut start = 0;
        loop {
            let idx = chars[start..]
                .iter()
                .position(|&c| c == esc)
                .or_else(|| chars[start..].iter().position(|&c| c == fd))
                .map(|p| p + start);
            let Some(idx) = idx else { break };
            buff.extend(&chars[start..idx]);
            if idx == chars.len() - 1 {
                start = chars.len();
                break;
            }
            buff.push(chars[idx + 1]);
            start = idx + 2;
        }
        buff.extend(&chars[start..]);
        buff
    }
}
