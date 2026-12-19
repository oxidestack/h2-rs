//! `org.h2.util.json`: H2's JSON text parser (`JSONTextSource`, `JSONStringSource`, `JSONBytesSource`) and its
//! targets (`JSONByteArrayTarget`, the normalized bytes a `ValueJson` holds; `JSONStringTarget`, the text of
//! its SQL literal; the validation targets of `IS JSON`).

use crate::util::big_decimal::BigDecimal;

/// A parsed JSON text (`JSONValue`), members in their order (duplicates kept).
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    False,
    True,
    /// The number as `BigDecimal.toString()` without the `+` of a positive exponent.
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

/// `JSONItemType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemType {
    Value,
    Array,
    Object,
    Scalar,
}

impl ItemType {
    /// `includes(type)`.
    pub fn includes(self, t: ItemType) -> bool {
        self == ItemType::Value || self == t
    }
}

impl Json {
    pub fn item_type(&self) -> ItemType {
        match self {
            Json::Array(_) => ItemType::Array,
            Json::Object(_) => ItemType::Object,
            _ => ItemType::Scalar,
        }
    }

    /// Whether no object has two members of the same name (`JSONValidationTargetWithUniqueKeys`).
    pub fn has_unique_keys(&self) -> bool {
        match self {
            Json::Array(l) => l.iter().all(Json::has_unique_keys),
            Json::Object(m) => {
                let mut names: Vec<&str> = m.iter().map(|(k, _)| k.as_str()).collect();
                names.sort_unstable();
                names.windows(2).all(|w| w[0] != w[1]) && m.iter().all(|(_, v)| v.has_unique_keys())
            }
            _ => true,
        }
    }
}

struct Parser {
    chars: Vec<char>,
    index: usize,
}

type P<T> = Result<T, ()>;

impl Parser {
    fn next_after_whitespace(&mut self) -> Option<char> {
        while self.index < self.chars.len() {
            let c = self.chars[self.index];
            self.index += 1;
            if !matches!(c, '\t' | '\n' | '\r' | ' ') {
                return Some(c);
            }
        }
        None
    }

    fn next_char(&mut self) -> P<char> {
        let c = *self.chars.get(self.index).ok_or(())?;
        self.index += 1;
        Ok(c)
    }

    fn keyword(&mut self, rest: &str) -> P<()> {
        for k in rest.chars() {
            if self.next_char()? != k {
                return Err(());
            }
        }
        Ok(())
    }

    fn skip_int(&mut self, mut has_int: bool) -> P<()> {
        while self.index < self.chars.len() && self.chars[self.index].is_ascii_digit() {
            has_int = true;
            self.index += 1;
        }
        if has_int { Ok(()) } else { Err(()) }
    }

    /// `parseNumber(positive)`: the first character was read.
    fn number(&mut self, positive: bool) -> P<Json> {
        let start = self.index - 1;
        self.skip_int(positive)?;
        if self.index < self.chars.len() {
            let mut ch = self.chars[self.index];
            let mut done = false;
            if ch == '.' {
                self.index += 1;
                self.skip_int(false)?;
                if self.index >= self.chars.len() {
                    done = true;
                } else {
                    ch = self.chars[self.index];
                }
            }
            if !done && (ch == 'E' || ch == 'e') {
                self.index += 1;
                if self.index >= self.chars.len() {
                    return Err(());
                }
                let c = self.chars[self.index];
                if c == '+' || c == '-' {
                    self.index += 1;
                }
                self.skip_int(false)?;
            }
        }
        let text: String = self.chars[start..self.index].iter().collect();
        let bd = BigDecimal::parse(&text).ok_or(())?;
        Ok(Json::Number(number_text(&bd)))
    }

    fn hex(&mut self) -> P<u16> {
        if self.index + 3 >= self.chars.len() {
            return Err(());
        }
        let s: String = self.chars[self.index..self.index + 4].iter().collect();
        self.index += 4;
        if s.starts_with('+') || s.starts_with('-') {
            return Err(());
        }
        u16::from_str_radix(&s, 16).map_err(|_| ())
    }

    /// `readString()`: UTF-16 units with surrogate pairs checked.
    fn string(&mut self) -> P<String> {
        let mut units: Vec<u16> = Vec::new();
        let mut in_surrogate = false;
        let push = |units: &mut Vec<u16>, u: u16, in_surrogate: &mut bool| -> P<()> {
            let low = (0xDC00..=0xDFFF).contains(&u);
            if *in_surrogate != low {
                return Err(());
            }
            if *in_surrogate {
                *in_surrogate = false;
            } else if (0xD800..=0xDBFF).contains(&u) {
                *in_surrogate = true;
            }
            units.push(u);
            Ok(())
        };
        loop {
            let c = self.next_char()?;
            match c {
                '"' => {
                    if in_surrogate {
                        return Err(());
                    }
                    return String::from_utf16(&units).map_err(|_| ());
                }
                '\\' => {
                    let e = self.next_char()?;
                    let u = match e {
                        '"' | '/' | '\\' => e as u16,
                        'b' => 8,
                        'f' => 12,
                        'n' => 10,
                        'r' => 13,
                        't' => 9,
                        'u' => {
                            let h = self.hex()?;
                            push(&mut units, h, &mut in_surrogate)?;
                            continue;
                        }
                        _ => return Err(()),
                    };
                    if in_surrogate {
                        return Err(());
                    }
                    units.push(u);
                }
                _ => {
                    let mut buf = [0u16; 2];
                    let enc = c.encode_utf16(&mut buf);
                    if enc.len() == 1 {
                        push(&mut units, enc[0], &mut in_surrogate)?;
                    } else {
                        if in_surrogate {
                            return Err(());
                        }
                        units.extend_from_slice(enc);
                    }
                }
            }
        }
    }

    /// `JSONTextSource.parse` into a tree (the structure checks of the targets: one top-level value, members
    /// named, separators where values follow each other).
    fn parse(&mut self) -> P<Json> {
        // containers being built: (array?, items, pending member name)
        enum Frame {
            Array(Vec<Json>),
            Object(Vec<(String, Json)>, Option<String>),
        }
        let mut stack: Vec<Frame> = Vec::new();
        let mut result: Option<Json> = None;
        let mut need_separator = false;
        let mut comma = false;
        let finish = |stack: &mut Vec<Frame>, result: &mut Option<Json>, v: Json| -> P<()> {
            match stack.last_mut() {
                None => {
                    if result.is_some() {
                        return Err(());
                    }
                    *result = Some(v);
                }
                Some(Frame::Array(items)) => items.push(v),
                Some(Frame::Object(members, name)) => {
                    let n = name.take().ok_or(())?;
                    members.push((n, v));
                }
            }
            Ok(())
        };
        while let Some(ch) = self.next_after_whitespace() {
            if ch == '}' || ch == ']' {
                if comma {
                    return Err(());
                }
                let v = match (stack.pop(), ch) {
                    (Some(Frame::Object(members, None)), '}') => Json::Object(members),
                    (Some(Frame::Array(items)), ']') => Json::Array(items),
                    _ => return Err(()),
                };
                finish(&mut stack, &mut result, v)?;
                need_separator = true;
                continue;
            }
            if ch == ',' {
                if comma || !need_separator {
                    return Err(());
                }
                if stack.is_empty() {
                    return Err(());
                }
                comma = true;
                continue;
            }
            if comma != need_separator {
                return Err(());
            }
            comma = false;
            let property_expected = matches!(stack.last(), Some(Frame::Object(_, None)));
            if property_expected && ch != '"' {
                return Err(());
            }
            let v = match ch {
                'f' => {
                    self.keyword("alse")?;
                    Json::False
                }
                'n' => {
                    self.keyword("ull")?;
                    Json::Null
                }
                't' => {
                    self.keyword("rue")?;
                    Json::True
                }
                '{' => {
                    if result.is_some() && stack.is_empty() {
                        return Err(());
                    }
                    stack.push(Frame::Object(Vec::new(), None));
                    need_separator = false;
                    continue;
                }
                '[' => {
                    if result.is_some() && stack.is_empty() {
                        return Err(());
                    }
                    stack.push(Frame::Array(Vec::new()));
                    need_separator = false;
                    continue;
                }
                '"' => {
                    let s = self.string()?;
                    if property_expected {
                        if self.next_after_whitespace() != Some(':') {
                            return Err(());
                        }
                        if let Some(Frame::Object(_, name)) = stack.last_mut() {
                            *name = Some(s);
                        }
                        need_separator = false;
                        continue;
                    }
                    Json::String(s)
                }
                '-' => self.number(false)?,
                '0'..='9' => self.number(true)?,
                _ => return Err(()),
            };
            finish(&mut stack, &mut result, v)?;
            need_separator = true;
        }
        if !stack.is_empty() || comma {
            return Err(());
        }
        result.ok_or(())
    }
}

/// `JSONByteArrayTarget.valueNumber` / `ValueJson.get(BigDecimal)`: `toString()` without `E+`.
pub fn number_text(bd: &BigDecimal) -> String {
    bd.to_java_string().replacen("E+", "E", 1)
}

/// `JSONStringSource.parse`.
pub fn parse_str(s: &str) -> Option<Json> {
    if s.is_empty() {
        return None;
    }
    let mut chars: Vec<char> = s.chars().collect();
    if chars[0] == '\u{FEFF}' {
        chars.remove(0);
    }
    Parser { chars, index: 0 }.parse().ok()
}

/// `JSONBytesSource.parse`: UTF-8, or UTF-16 / UTF-32 recognized by the leading bytes.
pub fn parse_bytes(b: &[u8]) -> Option<Json> {
    let utf16 = |be: bool| -> Option<String> {
        let units: Vec<u16> = b
            .chunks(2)
            .map(|c| {
                if c.len() == 2 {
                    if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }
                } else {
                    0xFFFD
                }
            })
            .collect();
        Some(String::from_utf16_lossy(&units))
    };
    let utf32 = |be: bool| -> Option<String> {
        b.chunks(4)
            .map(|c| {
                if c.len() < 4 {
                    return Some('\u{FFFD}');
                }
                let v = if be {
                    u32::from_be_bytes([c[0], c[1], c[2], c[3]])
                } else {
                    u32::from_le_bytes([c[0], c[1], c[2], c[3]])
                };
                Some(char::from_u32(v).unwrap_or('\u{FFFD}'))
            })
            .collect()
    };
    let text = if b.len() >= 4 {
        let (b0, b1, b2, b3) = (b[0], b[1], b[2], b[3]);
        match b0 {
            0xFE if b1 == 0xFF => utf16(true),
            0xFF if b1 == 0xFE => {
                if b2 == 0 && b3 == 0 {
                    utf32(false)
                } else {
                    utf16(false)
                }
            }
            0 => {
                if b1 != 0 {
                    utf16(true)
                } else if (b2 == 0 && b3 != 0) || (b2 == 0xFE && b3 == 0xFF) {
                    utf32(true)
                } else {
                    None
                }
            }
            _ => {
                if b1 == 0 {
                    if b2 == 0 && b3 == 0 { utf32(false) } else { utf16(false) }
                } else {
                    None
                }
            }
        }
    } else if b.len() >= 2 {
        if b[0] != 0 {
            if b[1] == 0 { utf16(false) } else { None }
        } else if b[1] != 0 {
            utf16(true)
        } else {
            None
        }
    } else {
        None
    };
    match text {
        Some(t) => parse_str(&t),
        // JSONBytesSource: UTF-8 (malformed sequences are an error)
        None => parse_str(std::str::from_utf8(b).ok()?),
    }
}

/// `JSONByteArrayTarget.encodeString`.
pub fn encode_string(out: &mut Vec<u8>, s: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(b'"');
    for c in s.chars() {
        match c {
            '\u{8}' => out.extend_from_slice(b"\\b"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\u{c}' => out.extend_from_slice(b"\\f"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(b"\\u00");
                out.push(HEX[(c as usize >> 4) & 0xf]);
                out.push(HEX[c as usize & 0xf]);
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

/// `JSONByteArrayTarget`: the normalized bytes.
pub fn to_bytes(j: &Json) -> Vec<u8> {
    let mut out = Vec::new();
    write_bytes(j, &mut out);
    out
}

fn write_bytes(j: &Json, out: &mut Vec<u8>) {
    match j {
        Json::Null => out.extend_from_slice(b"null"),
        Json::False => out.extend_from_slice(b"false"),
        Json::True => out.extend_from_slice(b"true"),
        Json::Number(n) => out.extend_from_slice(n.as_bytes()),
        Json::String(s) => encode_string(out, s),
        Json::Array(items) => {
            out.push(b'[');
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_bytes(x, out);
            }
            out.push(b']');
        }
        Json::Object(members) => {
            out.push(b'{');
            for (i, (k, v)) in members.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                encode_string(out, k);
                out.push(b':');
                write_bytes(v, out);
            }
            out.push(b'}');
        }
    }
}

/// `JSONStringTarget.encodeString(builder, s, asciiPrintableOnly)`.
pub fn encode_string_text(out: &mut String, s: &str, ascii_printable_only: bool) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push('"');
    for c in s.chars() {
        let cp = c as u32;
        match cp {
            8 => out.push_str("\\b"),
            9 => out.push_str("\\t"),
            12 => out.push_str("\\f"),
            10 => out.push_str("\\n"),
            13 => out.push_str("\\r"),
            0x22 => out.push_str("\\\""),
            0x27 if ascii_printable_only => out.push_str("\\u0027"),
            0x5c => out.push_str("\\\\"),
            u if u < 0x20 => {
                out.push_str("\\u00");
                out.push(HEX[(u as usize >> 4) & 0xf] as char);
                out.push(HEX[u as usize & 0xf] as char);
            }
            u if !ascii_printable_only || u <= 0x7f => out.push(c),
            _ => {
                // char by UTF-16 unit: a supplementary character is its two surrogates
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    out.push_str("\\u");
                    for shift in [12, 8, 4, 0] {
                        out.push(HEX[(*u as usize >> shift) & 0xf] as char);
                    }
                }
            }
        }
    }
    out.push('"');
}

/// `JSONStringTarget(asciiPrintableOnly)`: the text of the value.
pub fn to_text(j: &Json, ascii_printable_only: bool) -> String {
    let mut out = String::new();
    write_text(j, &mut out, ascii_printable_only);
    out
}

fn write_text(j: &Json, out: &mut String, a: bool) {
    match j {
        Json::Null => out.push_str("null"),
        Json::False => out.push_str("false"),
        Json::True => out.push_str("true"),
        Json::Number(n) => out.push_str(n),
        Json::String(s) => encode_string_text(out, s, a),
        Json::Array(items) => {
            out.push('[');
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_text(x, out, a);
            }
            out.push(']');
        }
        Json::Object(members) => {
            out.push('{');
            for (i, (k, v)) in members.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                encode_string_text(out, k, a);
                out.push(':');
                write_text(v, out, a);
            }
            out.push('}');
        }
    }
}

/// `ValueJson.getSQL`: `JSON '...'` with the text re-encoded in printable ASCII.
pub fn sql_literal(bytes: &[u8]) -> String {
    match parse_bytes(bytes) {
        Some(j) => format!("JSON '{}'", to_text(&j, true)),
        None => format!("JSON '{}'", String::from_utf8_lossy(bytes)),
    }
}

/// The item type of normalized bytes (`ValueJson.getItemType`).
pub fn item_type_of(bytes: &[u8]) -> ItemType {
    match bytes.first() {
        Some(b'[') => ItemType::Array,
        Some(b'{') => ItemType::Object,
        _ => ItemType::Scalar,
    }
}
