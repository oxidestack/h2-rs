//! `org.h2.util.StringUtils`, the parts ported so far. Strings are UTF-16 unit slices where H2's results depend on
//! `char` indexes (`javaDecode`, `addAsterisk`).

use crate::message::{DbException, STRING_FORMAT_ERROR_1};

/// `StringUtils.addAsterisk`: `[*]` inserted at UTF-16 index `index` (clamped to the length).
pub fn add_asterisk(s: &[u16], index: usize) -> Vec<u16> {
    let index = index.min(s.len());
    let mut out = Vec::with_capacity(s.len() + 3);
    out.extend_from_slice(&s[..index]);
    out.extend("[*]".encode_utf16());
    out.extend_from_slice(&s[index..]);
    out
}

fn format_exception(s: &[u16], i: usize) -> DbException {
    DbException::get(STRING_FORMAT_ERROR_1, &[&String::from_utf16_lossy(&add_asterisk(s, i))])
}

fn parse_radix(units: &[u16], radix: u32) -> Option<u16> {
    let s = String::from_utf16(units).ok()?;
    // Integer.parseInt accepts a leading sign; javaDecode's inputs never carry one in practice, but keep parity
    let v = i32::from_str_radix(&s, radix).ok()?;
    Some(v as u16)
}

/// `StringUtils.javaDecode`: a Java string literal body (the Java properties and source formats) decoded to UTF-16
/// units.
pub fn java_decode(s: &[u16]) -> Result<Vec<u16>, DbException> {
    let length = s.len();
    let mut buff = Vec::with_capacity(length);
    let mut i = 0;
    while i < length {
        let c = s[i];
        if c == b'\\' as u16 {
            if i + 1 >= length {
                return Err(format_exception(s, i));
            }
            i += 1;
            let c = s[i];
            match char::from_u32(c as u32).unwrap_or('\0') {
                't' => buff.push(b'\t' as u16),
                'r' => buff.push(b'\r' as u16),
                'n' => buff.push(b'\n' as u16),
                'b' => buff.push(8),
                'f' => buff.push(12),
                '#' | '=' | ':' | '"' | '\\' => buff.push(c),
                'u' => {
                    if i + 4 >= length {
                        return Err(format_exception(s, i));
                    }
                    let v = parse_radix(&s[i + 1..i + 5], 16).ok_or_else(|| format_exception(s, i))?;
                    i += 4;
                    buff.push(v);
                }
                _ => {
                    if (b'0' as u16..=b'9' as u16).contains(&c) && i + 2 < length {
                        let v = parse_radix(&s[i..i + 3], 8).ok_or_else(|| format_exception(s, i))?;
                        i += 2;
                        buff.push(v);
                    } else {
                        return Err(format_exception(s, i));
                    }
                }
            }
        } else {
            buff.push(c);
        }
        i += 1;
    }
    Ok(buff)
}

/// `StringUtils.pad(string, n, padding, right)` with a BMP padding character: truncated to `n` units when longer,
/// otherwise padded on the left (or right).
pub fn pad(string: &str, n: i32, padding: char, right: bool) -> String {
    let n = n.max(0) as usize;
    let units: Vec<u16> = string.encode_utf16().collect();
    if n < units.len() {
        return String::from_utf16_lossy(&units[..n]);
    } else if n == units.len() {
        return string.to_string();
    }
    let fill: String = std::iter::repeat_n(padding, n - units.len()).collect();
    if right { format!("{string}{fill}") } else { format!("{fill}{string}") }
}

/// `StringUtils.javaEncode(s, buff, forSQL)`: a Java string literal body (no enclosing quotes).
pub fn java_encode(s: &[u16], buff: &mut Vec<u16>, for_sql: bool) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let push = |text: &str, buff: &mut Vec<u16>| buff.extend(text.encode_utf16());
    for &c in s {
        match c {
            0x09 => push("\\t", buff),
            0x0a => push("\\n", buff),
            0x0c => push("\\f", buff),
            0x0d => push("\\r", buff),
            0x22 => push("\\\"", buff),
            0x27 => {
                if for_sql {
                    buff.push(c);
                }
                buff.push(c);
            }
            0x5c => push("\\\\", buff),
            _ => {
                if (0x20..0x80).contains(&c) {
                    buff.push(c);
                } else {
                    push("\\u", buff);
                    for shift in [12, 8, 4, 0] {
                        buff.push(HEX[(c >> shift & 0xf) as usize] as u16);
                    }
                }
            }
        }
    }
}

/// `StringUtils.quoteStringSQL(builder, s)`: a character string literal (`U&'...'` when it holds characters
/// outside 0x20..=0x7f).
pub fn quote_string_sql(b: &mut String, s: &str) {
    quote_identifier_or_literal(b, s, '\'');
}

/// `StringUtils.quoteIdentifier(builder, s)`: a double-quoted identifier.
pub fn quote_identifier(b: &mut String, s: &str) {
    quote_identifier_or_literal(b, s, '"');
}

/// `StringUtils.quoteIdentifierOrLiteral`.
fn quote_identifier_or_literal(b: &mut String, s: &str, q: char) {
    let start = b.len();
    b.push(q);
    for c in s.chars() {
        let cp = c as u32;
        if cp < 0x20 || cp > 127 {
            b.truncate(start);
            b.push_str("U&");
            b.push(q);
            for c in s.chars() {
                let cp = c as u32;
                if (0x20..127).contains(&cp) {
                    if c == q || c == '\\' {
                        b.push(c);
                    }
                    b.push(c);
                } else if cp <= 0xffff {
                    b.push_str(&format!("\\{cp:04x}"));
                } else {
                    b.push_str(&format!("\\+{cp:06x}"));
                }
            }
            b.push(q);
            return;
        }
        if c == q {
            b.push(q);
        }
        b.push(c);
    }
    b.push(q);
}

/// `StringUtils.toUpperEnglish`.
pub fn to_upper_english(s: &str) -> String {
    if s.is_ascii() { s.to_ascii_uppercase() } else { s.to_uppercase() }
}

/// `StringUtils.toLowerEnglish`.
pub fn to_lower_english(s: &str) -> String {
    if s.is_ascii() { s.to_ascii_lowercase() } else { s.to_lowercase() }
}

fn hex_decode(c: u16) -> i32 {
    match c {
        0x30..=0x39 => (c - 0x30) as i32,
        0x41..=0x46 => (c - 0x41 + 10) as i32,
        0x61..=0x66 => (c - 0x61 + 10) as i32,
        _ => -1,
    }
}

/// `StringUtils.convertHexWithSpacesToBytes(baos, s, start, end)`.
pub fn convert_hex_with_spaces_to_bytes(
    out: &mut Vec<u8>,
    s: &[u16],
    start: usize,
    end: usize,
) -> Result<(), DbException> {
    let err = |code: i32| DbException::get(code, &[&String::from_utf16_lossy(&s[start..end])]);
    let mut mask: i32 = 0;
    let mut i = start;
    loop {
        let mut c1;
        loop {
            if i >= end {
                if (mask & !255) != 0 {
                    return Err(err(crate::message::HEX_STRING_WRONG_1));
                }
                return Ok(());
            }
            c1 = s[i];
            i += 1;
            if c1 != b' ' as u16 {
                break;
            }
        }
        let mut c2;
        loop {
            if i >= end {
                if ((mask | hex_decode(c1)) & !255) != 0 {
                    return Err(err(crate::message::HEX_STRING_WRONG_1));
                }
                return Err(err(crate::message::HEX_STRING_ODD_1));
            }
            c2 = s[i];
            i += 1;
            if c2 != b' ' as u16 {
                break;
            }
        }
        let d = hex_decode(c1) << 4 | hex_decode(c2);
        mask |= d;
        out.push(d as u8);
    }
}
