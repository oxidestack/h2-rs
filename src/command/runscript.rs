//! `org.h2.command.dml.RunScriptCommand` and `BackupCommand`, with `org.h2.util.ScriptReader`'s statement splitting.

use std::io::Write;

use super::ast::RunScriptOptions;
use crate::engine::database::Database;
use crate::engine::session::SessionState;
use crate::message::{self, DbException};
use crate::value::ops;

type R<T> = Result<T, DbException>;

/// `ScriptReader.readStatement()` over the whole text: each statement ends at a `;` outside quotes, `$$` quotes
/// and comments (comments stay in the statement's text, as `new ScriptReader(reader)` does not skip them). The text
/// after the last `;` is a statement too, unless it is empty.
pub fn split_statements(text: &str) -> Vec<String> {
    let mut reader = ScriptReader::new(text);
    let mut out = Vec::new();
    while let Some(statement) = reader.read_statement() {
        out.push(statement);
    }
    out
}

/// `org.h2.util.ScriptReader` over a string: `read_statement` is `readStatement()`, the remark flags are
/// `isInsideRemark()` and `isBlockRemark()`.
pub struct ScriptReader {
    chars: Vec<char>,
    /// `bufferPos`: the next character to read; it moves on at the end of the text too (-1)
    pos: usize,
    end_of_file: bool,
    inside_remark: bool,
    block_remark: bool,
}

impl ScriptReader {
    pub fn new(text: &str) -> Self {
        ScriptReader {
            chars: text.chars().collect(),
            pos: 0,
            end_of_file: false,
            inside_remark: false,
            block_remark: false,
        }
    }

    /// `isInsideRemark()`: the last statement ended inside a comment that was not finished.
    pub fn is_inside_remark(&self) -> bool {
        self.inside_remark
    }

    /// `isBlockRemark()`: whether the current (or last) comment is a block comment.
    pub fn is_block_remark(&self) -> bool {
        self.block_remark
    }

    fn read(&mut self) -> Option<char> {
        let c = self.chars.get(self.pos).copied();
        self.pos += 1;
        c
    }

    /// `readStatement()`: the next statement, `None` at the end.
    pub fn read_statement(&mut self) -> Option<String> {
        if self.end_of_file {
            return None;
        }
        let start = self.pos;
        let mut c = self.read();
        loop {
            match c {
                None => {
                    self.end_of_file = true;
                    if self.pos - 1 == start {
                        return None;
                    }
                    break;
                }
                Some(';') => break,
                Some('$') => {
                    c = self.read();
                    if c == Some('$') && (self.pos - start < 3 || self.chars[self.pos - 3] <= ' ') {
                        // dollar quoted string
                        loop {
                            c = self.read();
                            if c.is_none() {
                                break;
                            }
                            if c == Some('$') {
                                c = self.read();
                                if c.is_none() || c == Some('$') {
                                    break;
                                }
                            }
                        }
                        c = self.read();
                    }
                }
                Some(q @ ('\'' | '"')) => {
                    loop {
                        c = self.read();
                        if c.is_none() || c == Some(q) {
                            break;
                        }
                    }
                    c = self.read();
                }
                Some('/') => {
                    c = self.read();
                    if c == Some('*') {
                        // block comment, nested
                        self.start_remark(true);
                        let mut level = 1;
                        loop {
                            c = self.read();
                            match c {
                                None => break,
                                Some('*') => {
                                    c = self.read();
                                    match c {
                                        None => break,
                                        Some('/') => {
                                            level -= 1;
                                            if level == 0 {
                                                self.inside_remark = false;
                                                break;
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                Some('/') => {
                                    c = self.read();
                                    match c {
                                        None => break,
                                        Some('*') => level += 1,
                                        _ => {}
                                    }
                                }
                                _ => {}
                            }
                        }
                        c = self.read();
                    } else if c == Some('/') {
                        c = self.line_comment();
                    }
                }
                Some('-') => {
                    c = self.read();
                    if c == Some('-') {
                        c = self.line_comment();
                    }
                }
                Some(_) => c = self.read(),
            }
        }
        // the text of the statement without the `;` (or the end mark)
        let end = (self.pos - 1).min(self.chars.len());
        Some(self.chars[start..end].iter().collect())
    }

    fn start_remark(&mut self, block: bool) {
        self.block_remark = block;
        self.inside_remark = true;
    }

    /// A single line comment after its two opening characters; returns the character after its end.
    fn line_comment(&mut self) -> Option<char> {
        self.start_remark(false);
        loop {
            let c = self.read();
            if c.is_none() {
                break;
            }
            if c == Some('\r') || c == Some('\n') {
                self.inside_remark = false;
                break;
            }
        }
        self.read()
    }
}

fn file_name(o: &crate::expression::Expression) -> R<String> {
    let v = super::query::constant_value(o)?;
    if v.is_null() { Err(DbException::get_invalid_value("fileName", "null")) } else { ops::string_of(&v) }
}

/// `RunScriptCommand.update()`: the file's statements run one after the other in this session; the count of them.
pub fn run_script(db: &mut Database, s: &mut SessionState, o: &RunScriptOptions) -> R<i64> {
    super::rights::check_admin(db, s)?;
    let name = file_name(&o.file)?;
    let io = |e: std::io::Error| DbException::get(message::IO_EXCEPTION_2, &[&e.to_string(), &name]);
    let bytes = match &o.cipher {
        None => decompress_script(o.compression.as_deref(), std::fs::read(&name).map_err(io)?, &name)?,
        Some(c) if c.eq_ignore_ascii_case("AES") => {
            let password = match &o.password {
                Some(e) => file_name(e)?,
                None => String::new(),
            };
            let utf16: Vec<u16> = password.encode_utf16().collect();
            let file = std::fs::File::open(&name).map_err(io)?;
            let enc =
                crate::mvstore::encrypt::EncryptedFile::open(file, &crate::mvstore::encrypt::password_bytes(&utf16))
                    .map_err(io)?;
            let mut data = vec![0u8; enc.size().max(0) as usize];
            enc.read_exact_at(&mut data, 0).map_err(io)?;
            data
        }
        Some(c) => return Err(DbException::get(message::UNSUPPORTED_CIPHER, &[c])),
    };
    if o.compression.is_some() && o.cipher.is_some() {
        return Err(DbException::unsupported("RUNSCRIPT ... COMPRESSION together with CIPHER"));
    }
    let text = String::from_utf8_lossy(&bytes);
    // if necessary, strip the BOM from the front of the file
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let (old_quirks, old_binary) = (s.quirks_mode, s.variable_binary);
    if o.quirks_mode {
        s.quirks_mode = true;
    }
    if o.variable_binary {
        s.variable_binary = true;
    }
    let mut count = 0;
    let mut result = Ok(());
    for sql in split_statements(text) {
        let sql = if o.from_1x {
            match from_1x(&sql) {
                Some(sql) => sql,
                None => {
                    count += 1;
                    continue;
                }
            }
        } else {
            sql
        };
        let mut run = || -> R<()> {
            let c = super::prepare(db, s, &sql)?;
            if c.is_query() {
                super::query(db, s, &c, &[])?;
            } else {
                super::update(db, s, &c, &[])?;
            }
            // RunScriptCommand.update: `checkCanceled()` (the throttle, a cancel) every 128 statements
            if (count + 1) & 127 == 0 {
                crate::engine::cancel::check_canceled()?;
            }
            Ok(())
        };
        if let Err(e) = run() {
            // Command.stop() runs in a `finally`: in auto-commit mode what the script did before the failure is
            // committed, not rolled back with the command
            let e = e.add_sql(&sql);
            result = match if s.auto_commit { s.commit(db, false) } else { Ok(()) } {
                Ok(()) => Err(e),
                Err(commit_error) => Err(commit_error),
            };
            break;
        }
        count += 1;
    }
    if o.quirks_mode {
        s.quirks_mode = old_quirks;
    }
    if o.variable_binary {
        s.variable_binary = old_binary;
    }
    result.map(|()| count)
}

/// `RunScriptCommand.execute(sql)` with `from1X`: the leading `--` comment line is dropped (a statement of only a
/// comment is skipped: `None`) and a string part of `SYSTEM_LOB_STREAM` becomes a binary part (`X'...'`).
fn from_1x(sql: &str) -> Option<String> {
    let trim = |s: &str| s.trim_matches(|c: char| c <= ' ').to_string();
    let mut sql = trim(sql);
    if sql.starts_with("--") {
        let end = sql[2..].find(['\n', '\r'])?;
        sql = trim(&sql[2 + end + 1..]);
    }
    if sql.starts_with("INSERT INTO SYSTEM_LOB_STREAM VALUES(") {
        if let Some(idx) = sql.find(", NULL, '") {
            sql = format!("{}X'{}", &sql[..idx + 8], &sql[idx + 9..]);
        }
    }
    Some(sql)
}

/// `CompressTool.wrapInputStream` of a script file (the file read whole). ZIP and LZF are not implemented.
fn decompress_script(algorithm: Option<&str>, data: Vec<u8>, name: &str) -> R<Vec<u8>> {
    use std::io::Read;
    let io = |e: std::io::Error| DbException::get(message::IO_EXCEPTION_2, &[&e.to_string(), name]);
    let mut out = Vec::new();
    match algorithm {
        None => return Ok(data),
        Some("GZIP") => {
            flate2::read::MultiGzDecoder::new(&data[..]).read_to_end(&mut out).map_err(io)?;
        }
        Some("DEFLATE") => {
            flate2::read::ZlibDecoder::new(&data[..]).read_to_end(&mut out).map_err(io)?;
        }
        Some(a @ ("ZIP" | "LZF")) => return Err(DbException::unsupported(&format!("RUNSCRIPT ... COMPRESSION {a}"))),
        Some(a) => return Err(DbException::get(message::UNSUPPORTED_COMPRESSION_ALGORITHM_1, &[a])),
    }
    Ok(out)
}

/// `CompressTool.wrapOutputStream` of a script file. ZIP and LZF are not implemented.
pub fn compress_script(algorithm: Option<&str>, data: Vec<u8>) -> R<Vec<u8>> {
    use std::io::Write;
    let io = |e: std::io::Error| DbException::get(message::IO_EXCEPTION_2, &[&e.to_string(), "script"]);
    Ok(match algorithm {
        None => data,
        Some("GZIP") => {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(&data).map_err(io)?;
            e.finish().map_err(io)?
        }
        Some("DEFLATE") => {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(&data).map_err(io)?;
            e.finish().map_err(io)?
        }
        Some(a @ ("ZIP" | "LZF")) => return Err(DbException::unsupported(&format!("SCRIPT ... COMPRESSION {a}"))),
        Some(a) => return Err(DbException::get(message::UNSUPPORTED_COMPRESSION_ALGORITHM_1, &[a])),
    })
}

/// `BackupCommand.update()`: the database file in a zip archive, as the one entry `<name>.mv.db`.
pub fn backup(db: &mut Database, s: &mut SessionState, file: &crate::expression::Expression) -> R<i64> {
    let name = file_name(file)?;
    super::rights::check_admin(db, s)?;
    if !db.persistent {
        return Err(DbException::get(message::DATABASE_IS_NOT_PERSISTENT, &[]));
    }
    // Store.flush
    if !db.is_read_only() {
        db.store.store_mut().commit().map_err(crate::engine::database::store_error)?;
    }
    let io = |e: std::io::Error| DbException::get(message::IO_EXCEPTION_2, &[&e.to_string(), &name]);
    let data = std::fs::read(&db.file).map_err(io)?;
    // FilePath.toRealPath().getName(), backslashes as slashes, no leading slash
    let entry = db.file.file_name().map(|n| n.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    let zip = zip_single_entry(entry.trim_start_matches('/'), &data).map_err(io)?;
    if let Some(parent) = std::path::Path::new(&name).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(io)?;
        }
    }
    std::fs::write(&name, zip).map_err(io)?;
    Ok(0)
}

/// A zip archive of one deflated entry (`ZipOutputStream.putNextEntry`, `copy`, `closeEntry`).
fn zip_single_entry(name: &str, data: &[u8]) -> std::io::Result<Vec<u8>> {
    if data.len() >= u32::MAX as usize {
        return Err(std::io::Error::other("the file is too large for a zip entry"));
    }
    let mut crc = flate2::Crc::new();
    crc.update(data);
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data)?;
    let packed = enc.finish()?;
    let (dos_time, dos_date) = (0u16, 0x0021u16);
    let flags = 0x0800u16; // UTF-8 names
    let mut out = Vec::new();
    let u16le = |v: u16| v.to_le_bytes();
    let u32le = |v: u32| v.to_le_bytes();
    // local file header
    out.extend_from_slice(&u32le(0x0403_4b50));
    out.extend_from_slice(&u16le(20));
    out.extend_from_slice(&u16le(flags));
    out.extend_from_slice(&u16le(8));
    out.extend_from_slice(&u16le(dos_time));
    out.extend_from_slice(&u16le(dos_date));
    out.extend_from_slice(&u32le(crc.sum()));
    out.extend_from_slice(&u32le(packed.len() as u32));
    out.extend_from_slice(&u32le(data.len() as u32));
    out.extend_from_slice(&u16le(name.len() as u16));
    out.extend_from_slice(&u16le(0));
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(&packed);
    // central directory
    let cd_start = out.len();
    out.extend_from_slice(&u32le(0x0201_4b50));
    out.extend_from_slice(&u16le(20));
    out.extend_from_slice(&u16le(20));
    out.extend_from_slice(&u16le(flags));
    out.extend_from_slice(&u16le(8));
    out.extend_from_slice(&u16le(dos_time));
    out.extend_from_slice(&u16le(dos_date));
    out.extend_from_slice(&u32le(crc.sum()));
    out.extend_from_slice(&u32le(packed.len() as u32));
    out.extend_from_slice(&u32le(data.len() as u32));
    out.extend_from_slice(&u16le(name.len() as u16));
    out.extend_from_slice(&u16le(0));
    out.extend_from_slice(&u16le(0));
    out.extend_from_slice(&u16le(0));
    out.extend_from_slice(&u16le(0));
    out.extend_from_slice(&u32le(0));
    out.extend_from_slice(&u32le(0));
    out.extend_from_slice(name.as_bytes());
    let cd_size = out.len() - cd_start;
    // end of central directory
    out.extend_from_slice(&u32le(0x0605_4b50));
    out.extend_from_slice(&u16le(0));
    out.extend_from_slice(&u16le(0));
    out.extend_from_slice(&u16le(1));
    out.extend_from_slice(&u16le(1));
    out.extend_from_slice(&u32le(cd_size as u32));
    out.extend_from_slice(&u32le(cd_start as u32));
    out.extend_from_slice(&u16le(0));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::split_statements;

    #[test]
    fn statements_split_at_semicolons_outside_quotes_and_comments() {
        assert_eq!(split_statements("a;b;"), ["a", "b"]);
        assert_eq!(split_statements("a;b"), ["a", "b"]);
        assert_eq!(split_statements("a;\n"), ["a", "\n"]);
        assert_eq!(split_statements("select 'x;y'; -- c;d\nselect 1"), ["select 'x;y'", " -- c;d\nselect 1"]);
        assert_eq!(split_statements("/* a; /* b; */ c; */ x;y"), ["/* a; /* b; */ c; */ x", "y"]);
        assert_eq!(
            split_statements("create alias f as $$ int f() { a; } $$; z"),
            ["create alias f as $$ int f() { a; } $$", " z"]
        );
        assert!(split_statements("").is_empty());
    }
}
