//! `org.h2.command.Tokenizer`: SQL text to tokens. Offsets are UTF-16 units, as in Java, so that the `[*]` marks
//! of syntax errors land where H2 puts them.

use super::token::*;
use crate::message::{DbException, syntax_error, syntax_error_expected};

/// The `Mode` flags the tokenizer reads (REGULAR mode: `limit` and `minusIsExcept` on).
#[derive(Clone, Copy, Debug)]
pub struct TokenizerMode {
    pub support_pound_symbol_for_column_names: bool,
    pub zero_ex_literals_are_binary_strings: bool,
    pub square_bracket_quoted_names: bool,
    pub limit: bool,
    pub minus_is_except: bool,
}

impl Default for TokenizerMode {
    fn default() -> Self {
        TokenizerMode {
            support_pound_symbol_for_column_names: false,
            zero_ex_literals_are_binary_strings: false,
            square_bracket_quoted_names: false,
            limit: true,
            minus_is_except: true,
        }
    }
}

pub struct Tokenizer<'a> {
    mode: TokenizerMode,
    identifiers_to_upper: bool,
    identifiers_to_lower: bool,
    non_keywords: &'a [i32],
}

/// `Character.isJavaIdentifierPart` (ASCII exact; letters and digits elsewhere).
pub fn is_java_identifier_part(cp: u32) -> bool {
    match cp {
        0x30..=0x39 | 0x41..=0x5a | 0x61..=0x7a | 0x5f | 0x24 => true,
        0..=8 | 0x0e..=0x1b | 0x7f..=0x9f => true,
        0..=0x7e => false,
        _ => char::from_u32(cp).is_some_and(|c| c.is_alphanumeric()) || (0xa2..=0xa5).contains(&cp),
    }
}

/// `Character.isJavaIdentifierStart`.
pub fn is_java_identifier_start(cp: u32) -> bool {
    match cp {
        0x41..=0x5a | 0x61..=0x7a | 0x5f | 0x24 => true,
        0..=0x7f => false,
        _ => char::from_u32(cp).is_some_and(|c| c.is_alphabetic()) || (0xa2..=0xa5).contains(&cp),
    }
}

/// `Character.isSpaceChar` (Unicode space separators).
pub fn is_space_char(cp: u32) -> bool {
    matches!(cp, 0x20 | 0xa0 | 0x1680 | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000)
}

/// `Character.isWhitespace`.
pub fn is_whitespace(cp: u32) -> bool {
    matches!(cp, 0x09..=0x0d | 0x1c..=0x1f) || (is_space_char(cp) && !matches!(cp, 0xa0 | 0x2007 | 0x202f))
}

fn code_point_at(s: &[u16], i: usize) -> (u32, usize) {
    let c = s[i] as u32;
    if (0xd800..0xdc00).contains(&c) && i + 1 < s.len() {
        let d = s[i + 1] as u32;
        if (0xdc00..0xe000).contains(&d) {
            return (0x10000 + ((c - 0xd800) << 10) + (d - 0xdc00), 2);
        }
    }
    (c, 1)
}

fn index_of(s: &[u16], c: u16, from: usize) -> Option<usize> {
    s.get(from..)?.iter().position(|&x| x == c).map(|p| p + from)
}

fn substring(s: &[u16], from: usize, to: usize) -> String {
    String::from_utf16_lossy(&s[from..to])
}

/// The `0xffdf` mask: ASCII letters to upper case.
fn up(c: u16) -> u16 {
    c & 0xffdf
}

/// `StringUtils.decodeUnicodeStringSQL(s, uencode)`.
pub fn decode_unicode_string_sql(s: &str, uencode: u32) -> Result<String, DbException> {
    let u: Vec<u16> = s.encode_utf16().collect();
    let l = u.len();
    let mut out = String::new();
    let mut i = 0;
    let fmt = |i: usize| {
        DbException::get(
            crate::message::STRING_FORMAT_ERROR_1,
            &[&String::from_utf16_lossy(&crate::util::string_utils::add_asterisk(&u, i))],
        )
    };
    while i < l {
        let (mut cp, n) = code_point_at(&u, i);
        i += n;
        if cp == uencode {
            if i >= l {
                return Err(fmt(i));
            }
            let (c2, n2) = code_point_at(&u, i);
            if c2 == uencode {
                i += n2;
            } else {
                if i + 4 > l {
                    return Err(fmt(i));
                }
                if u[i] == b'+' as u16 {
                    if i + 7 > l {
                        return Err(fmt(i));
                    }
                    cp = u32::from_str_radix(&substring(&u, i + 1, i + 7), 16).map_err(|_| fmt(i + 7))?;
                    i += 7;
                } else {
                    cp = u32::from_str_radix(&substring(&u, i, i + 4), 16).map_err(|_| fmt(i + 4))?;
                    i += 4;
                }
            }
        }
        out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
    }
    Ok(out)
}

/// Converts digits in `radix` to decimal text (arbitrary length).
fn radix_to_decimal(digits: &str, radix: u32) -> String {
    // little-endian base 1e9 limbs
    let mut limbs: Vec<u64> = vec![0];
    for c in digits.chars() {
        let d = c.to_digit(radix).unwrap_or(0) as u64;
        let mut carry = d;
        for l in limbs.iter_mut() {
            let v = *l * radix as u64 + carry;
            *l = v % 1_000_000_000;
            carry = v / 1_000_000_000;
        }
        while carry > 0 {
            limbs.push(carry % 1_000_000_000);
            carry /= 1_000_000_000;
        }
    }
    let mut s = limbs.last().unwrap().to_string();
    for l in limbs.iter().rev().skip(1) {
        s.push_str(&format!("{l:09}"));
    }
    s
}

impl<'a> Tokenizer<'a> {
    pub fn new(
        mode: TokenizerMode,
        identifiers_to_upper: bool,
        identifiers_to_lower: bool,
        non_keywords: &'a [i32],
    ) -> Self {
        Tokenizer { mode, identifiers_to_upper, identifiers_to_lower, non_keywords }
    }

    /// `tokenize(sql, stopOnCloseParen, parameters)`: the tokens and the end offset; `parameters` collects the
    /// 0-based indexes of the parameters used.
    pub fn tokenize(
        &self,
        sql_str: &str,
        stop_on_close_paren: bool,
        parameters: &mut Vec<usize>,
    ) -> Result<Vec<Token>, DbException> {
        let sql: Vec<u16> = sql_str.encode_utf16().collect();
        let sql = &sql[..];
        let mut tokens: Vec<Token> = Vec::new();
        let mut end = sql.len() as isize - 1;
        let mut found_unicode = false;
        let mut last_parameter: i32 = 0;
        let mut i: usize = 0;
        let err = |i: usize| syntax_error(sql_str, i);
        macro_rules! kw {
            ($start:expr, $t:expr) => {
                Token { start: $start, kind: TokenKind::Keyword($t) }
            };
        }
        while (i as isize) <= end {
            let e = end as usize;
            let c = sql[i];
            let token: Token;
            match c {
                0x21 /* ! */ => {
                    if i < e {
                        let c2 = sql[i + 1];
                        if c2 == b'=' as u16 {
                            token = kw!(i, NOT_EQUAL);
                            i += 1;
                        } else if c2 == b'~' as u16 {
                            token = kw!(i, NOT_TILDE);
                            i += 1;
                        } else {
                            return Err(err(i));
                        }
                    } else {
                        return Err(err(i));
                    }
                }
                0x22 | 0x60 /* " ` */ => {
                    i = self.read_quoted_identifier(sql_str, sql, e, i, i, c, false, &mut tokens)?;
                    continue;
                }
                0x23 /* # */ => {
                    if self.mode.support_pound_symbol_for_column_names {
                        i = self.read_identifier(sql, e, i, i, &mut tokens);
                        continue;
                    }
                    return Err(err(i));
                }
                0x24 /* $ */ => {
                    if i < e {
                        let c2 = sql[i + 1];
                        if c2 == b'$' as u16 {
                            let string_start = i + 2;
                            let string_end = (string_start..sql.len().saturating_sub(1))
                                .find(|&k| sql[k] == b'$' as u16 && sql[k + 1] == b'$' as u16)
                                .ok_or_else(|| err(i))?;
                            token = Token {
                                start: i,
                                kind: TokenKind::Literal(Literal::CharacterString {
                                    string: substring(sql, string_start, string_end),
                                    unicode: false,
                                }),
                            };
                            i = string_end + 1;
                        } else {
                            i = parse_parameter_index(sql, e, i, &mut tokens)?;
                            last_parameter = assign_parameter_index(&mut tokens, last_parameter, parameters)?;
                            continue;
                        }
                    } else {
                        token = Token { start: i, kind: TokenKind::Parameter(0) };
                    }
                }
                0x25 => token = kw!(i, PERCENT),
                0x26 /* & */ => {
                    if i < e && sql[i + 1] == b'&' as u16 {
                        token = kw!(i, SPATIAL_INTERSECTS);
                        i += 1;
                    } else {
                        return Err(err(i));
                    }
                }
                0x27 /* ' */ => {
                    i = read_character_string(sql_str, sql, i, e, i, false, &mut tokens)?;
                    continue;
                }
                0x28 => token = kw!(i, OPEN_PAREN),
                0x29 => {
                    let t = kw!(i, CLOSE_PAREN);
                    if stop_on_close_paren {
                        tokens.push(t);
                        end = skip_whitespace(sql_str, sql, e, i + 1)? as isize - 1;
                        break;
                    }
                    token = t;
                }
                0x2a => token = kw!(i, ASTERISK),
                0x2b => token = kw!(i, PLUS_SIGN),
                0x2c => token = kw!(i, COMMA),
                0x2d /* - */ => {
                    if i < e && sql[i + 1] == b'-' as u16 {
                        i = skip_simple_comment(sql, e, i);
                        continue;
                    }
                    token = kw!(i, MINUS_SIGN);
                }
                0x2e /* . */ => {
                    if i < e {
                        let c2 = sql[i + 1];
                        if (b'0' as u16..=b'9' as u16).contains(&c2) {
                            i = read_float(sql_str, sql, i, e, i + 1, false, &mut tokens)?;
                            continue;
                        }
                    }
                    token = kw!(i, DOT);
                }
                0x2f /* / */ => {
                    if i < e {
                        let c2 = sql[i + 1];
                        if c2 == b'*' as u16 {
                            i = skip_bracketed_comment(sql_str, sql, e, i)?;
                            continue;
                        } else if c2 == b'/' as u16 {
                            i = skip_simple_comment(sql, e, i);
                            continue;
                        }
                    }
                    token = kw!(i, SLASH);
                }
                0x30..=0x39 => {
                    if c == b'0' as u16 && i < e {
                        match up(sql[i + 1]) {
                            0x42 => {
                                i = read_integer_number(sql_str, sql, i, e, i + 2, &mut tokens, "Binary number", 2)?;
                                continue;
                            }
                            0x4f => {
                                i = read_integer_number(sql_str, sql, i, e, i + 2, &mut tokens, "Octal number", 8)?;
                                continue;
                            }
                            0x58 => {
                                if self.mode.zero_ex_literals_are_binary_strings {
                                    i = read_0x_binary_string(sql, e, i + 2, &mut tokens)?;
                                    continue;
                                }
                                i = read_integer_number(sql_str, sql, i, e, i + 2, &mut tokens, "Hex number", 16)?;
                                continue;
                            }
                            _ => {}
                        }
                    }
                    i = read_numeric(sql_str, sql, i, e, i + 1, c, &mut tokens)?;
                    continue;
                }
                0x3a /* : */ => {
                    if i < e {
                        let c2 = sql[i + 1];
                        if c2 == b':' as u16 {
                            token = kw!(i, COLON_COLON);
                            i += 1;
                        } else if c2 == b'=' as u16 {
                            token = kw!(i, COLON_EQ);
                            i += 1;
                        } else {
                            token = kw!(i, COLON);
                        }
                    } else {
                        token = kw!(i, COLON);
                    }
                }
                0x3b => token = kw!(i, SEMICOLON),
                0x3c /* < */ => {
                    if i < e && sql[i + 1] == b'=' as u16 {
                        token = kw!(i, SMALLER_EQUAL);
                        i += 1;
                    } else if i < e && sql[i + 1] == b'>' as u16 {
                        token = kw!(i, NOT_EQUAL);
                        i += 1;
                    } else {
                        token = kw!(i, SMALLER);
                    }
                }
                0x3d => token = kw!(i, EQUAL),
                0x3e /* > */ => {
                    if i < e && sql[i + 1] == b'=' as u16 {
                        token = kw!(i, BIGGER_EQUAL);
                        i += 1;
                    } else {
                        token = kw!(i, BIGGER);
                    }
                }
                0x3f /* ? */ => {
                    if i + 1 < e && sql[i + 1] == b'?' as u16 {
                        let c3 = sql[i + 2];
                        if c3 == b'(' as u16 {
                            tokens.push(kw!(i, OPEN_BRACKET));
                            i += 3;
                            continue;
                        }
                        if c3 == b')' as u16 {
                            tokens.push(kw!(i, CLOSE_BRACKET));
                            i += 3;
                            continue;
                        }
                    }
                    i = parse_parameter_index(sql, e, i, &mut tokens)?;
                    last_parameter = assign_parameter_index(&mut tokens, last_parameter, parameters)?;
                    continue;
                }
                0x40 => token = kw!(i, AT),
                0x4e | 0x6e /* N n */ if i < e && sql[i + 1] == b'\'' as u16 => {
                    i = read_character_string(sql_str, sql, i, e, i + 1, false, &mut tokens)?;
                    continue;
                }
                0x55 | 0x75 /* U u */ if i + 1 < e && sql[i + 1] == b'&' as u16
                    && (sql[i + 2] == b'"' as u16 || sql[i + 2] == b'\'' as u16) => {
                    if sql[i + 2] == b'"' as u16 {
                        i = self.read_quoted_identifier(sql_str, sql, e, i, i + 2, b'"' as u16, true, &mut tokens)?;
                    } else {
                        i = read_character_string(sql_str, sql, i, e, i + 2, true, &mut tokens)?;
                    }
                    found_unicode = true;
                    continue;
                }
                0x58 | 0x78 /* X x */ if i < e && sql[i + 1] == b'\'' as u16 => {
                    i = read_binary_string(sql_str, sql, i, e, i + 1, &mut tokens)?;
                    continue;
                }
                0x41..=0x5a | 0x61..=0x7a | 0x5f => {
                    i = self.read_word(sql, e, i, &mut tokens);
                    continue;
                }
                0x5b /* [ */ => {
                    if self.mode.square_bracket_quoted_names {
                        let identifier_start = i + 1;
                        let identifier_end = index_of(sql, b']' as u16, identifier_start).ok_or_else(|| err(i))?;
                        token = Token {
                            start: i,
                            kind: TokenKind::Identifier {
                                name: substring(sql, identifier_start, identifier_end),
                                quoted: true,
                                unicode: false,
                            },
                        };
                        i = identifier_end;
                    } else {
                        token = kw!(i, OPEN_BRACKET);
                    }
                }
                0x5d => token = kw!(i, CLOSE_BRACKET),
                0x7b => token = kw!(i, OPEN_BRACE),
                0x7c /* | */ => {
                    if i < e && sql[i + 1] == b'|' as u16 {
                        token = kw!(i, CONCATENATION);
                        i += 1;
                    } else {
                        return Err(err(i));
                    }
                }
                0x7d => token = kw!(i, CLOSE_BRACE),
                0x7e => token = kw!(i, TILDE),
                _ => {
                    if c <= b' ' as u16 {
                        i += 1;
                        continue;
                    }
                    let token_start = i;
                    let (cp, n) = code_point_at(sql, i);
                    if n == 2 {
                        i += 1;
                    }
                    if is_space_char(cp) {
                        i += 1;
                        continue;
                    }
                    if is_java_identifier_start(cp) {
                        i = self.read_identifier(sql, e, token_start, i, &mut tokens);
                        continue;
                    }
                    return Err(err(token_start));
                }
            }
            tokens.push(token);
            i += 1;
        }
        if found_unicode {
            process_uescape(sql_str, &mut tokens)?;
        }
        tokens.push(Token { start: (end + 1) as usize, kind: TokenKind::EndOfInput });
        Ok(tokens)
    }

    fn find_identifier_end(&self, sql: &[u16], end: usize, mut i: usize) -> usize {
        i += 1;
        loop {
            if i > end {
                break;
            }
            let (cp, n) = code_point_at(sql, i);
            if !is_java_identifier_part(cp) && (cp != b'#' as u32 || !self.mode.support_pound_symbol_for_column_names) {
                break;
            }
            i += n;
        }
        i
    }

    fn convert_case(&self, s: String) -> String {
        if self.identifiers_to_upper {
            crate::util::string_utils::to_upper_english(&s)
        } else if self.identifiers_to_lower {
            s.to_lowercase()
        } else {
            s
        }
    }

    fn read_identifier(&self, sql: &[u16], end: usize, token_start: usize, i: usize, tokens: &mut Vec<Token>) -> usize {
        let end_index = self.find_identifier_end(sql, end, i);
        let name = self.convert_case(substring(sql, token_start, end_index));
        tokens.push(Token { start: token_start, kind: TokenKind::Identifier { name, quoted: false, unicode: false } });
        end_index
    }

    /// `readA` ... `readY`, `read_`: an identifier, or a keyword when it spells one.
    fn read_word(&self, sql: &[u16], end: usize, token_start: usize, tokens: &mut Vec<Token>) -> usize {
        let end_index = self.find_identifier_end(sql, end, token_start);
        let length = end_index - token_start;
        let first = up(sql[token_start]);
        let eq = |expected: &str| -> bool {
            let ex: Vec<u16> = expected.encode_utf16().collect();
            if length != ex.len() {
                return false;
            }
            (1..length).all(|k| ex[k] == up(sql[token_start + k]))
        };
        let mut ty = IDENTIFIER;
        let candidates: &[(&str, i32)] = match first {
            0x41 => &[
                ("AS", AS),
                ("ALL", ALL),
                ("AND", AND),
                ("ANY", ANY),
                ("ARRAY", ARRAY),
                ("ASYMMETRIC", ASYMMETRIC),
                ("AUTHORIZATION", AUTHORIZATION),
            ],
            0x42 => &[("BETWEEN", BETWEEN)],
            0x43 => &[
                ("CASE", CASE),
                ("CAST", CAST),
                ("CHECK", CHECK),
                ("CONSTRAINT", CONSTRAINT),
                ("CROSS", CROSS),
                ("CURRENT_DATE", CURRENT_DATE),
                ("CURRENT_PATH", CURRENT_PATH),
                ("CURRENT_ROLE", CURRENT_ROLE),
                ("CURRENT_TIME", CURRENT_TIME),
                ("CURRENT_USER", CURRENT_USER),
                ("CURRENT_SCHEMA", CURRENT_SCHEMA),
                ("CURRENT_CATALOG", CURRENT_CATALOG),
                ("CURRENT_TIMESTAMP", CURRENT_TIMESTAMP),
            ],
            0x44 => &[("DAY", DAY), ("DEFAULT", DEFAULT), ("DISTINCT", DISTINCT)],
            0x45 => &[("ELSE", ELSE), ("END", END), ("EXCEPT", EXCEPT), ("EXISTS", EXISTS)],
            0x46 => &[
                ("FETCH", FETCH),
                ("FROM", FROM),
                ("FOR", FOR),
                ("FOREIGN", FOREIGN),
                ("FULL", FULL),
                ("FALSE", FALSE),
            ],
            0x47 => &[("GROUP", GROUP)],
            0x48 => &[("HAVING", HAVING), ("HOUR", HOUR)],
            0x49 => &[
                ("IF", IF),
                ("IN", IN),
                ("IS", IS),
                ("INNER", INNER),
                ("INTERSECT", INTERSECT),
                ("INTERVAL", INTERVAL),
            ],
            0x4a => &[("JOIN", JOIN)],
            0x4b => &[("KEY", KEY)],
            0x4c => &[
                ("LEFT", LEFT),
                ("LIMIT", LIMIT),
                ("LIKE", LIKE),
                ("LOCALTIME", LOCALTIME),
                ("LOCALTIMESTAMP", LOCALTIMESTAMP),
            ],
            0x4d => &[("MINUS", MINUS), ("MINUTE", MINUTE), ("MONTH", MONTH)],
            0x4e => &[("NOT", NOT), ("NATURAL", NATURAL), ("NULL", NULL)],
            0x4f => &[("ON", ON), ("OR", OR), ("OFFSET", OFFSET), ("ORDER", ORDER)],
            0x50 => &[("PRIMARY", PRIMARY)],
            0x51 => &[("QUALIFY", QUALIFY)],
            0x52 => &[("RIGHT", RIGHT), ("ROW", ROW), ("ROWNUM", ROWNUM)],
            0x53 => &[
                ("SECOND", SECOND),
                ("SELECT", SELECT),
                ("SESSION_USER", SESSION_USER),
                ("SET", SET),
                ("SOME", SOME),
                ("SYMMETRIC", SYMMETRIC),
                ("SYSTEM_USER", SYSTEM_USER),
            ],
            0x54 => &[("TO", TO), ("TABLE", TABLE), ("TRUE", TRUE)],
            0x55 => &[
                ("UESCAPE", UESCAPE),
                ("UNION", UNION),
                ("UNIQUE", UNIQUE),
                ("UNKNOWN", UNKNOWN),
                ("USER", USER),
                ("USING", USING),
            ],
            0x56 => &[("VALUE", VALUE), ("VALUES", VALUES)],
            0x57 => &[("WHEN", WHEN), ("WHERE", WHERE), ("WINDOW", WINDOW), ("WITH", WITH)],
            0x59 => &[("YEAR", YEAR)],
            _ if sql[token_start] == b'_' as u16 => &[("_ROWID_", _ROWID_)],
            _ => &[],
        };
        for (word, t) in candidates {
            if eq(word) {
                ty = *t;
                break;
            }
        }
        if ty == LIMIT && !self.mode.limit {
            ty = IDENTIFIER;
        }
        if ty == MINUS && !self.mode.minus_is_except {
            ty = IDENTIFIER;
        }
        let text = || self.convert_case(substring(sql, token_start, end_index));
        let kind = if ty == IDENTIFIER {
            TokenKind::Identifier { name: text(), quoted: false, unicode: false }
        } else if self.non_keywords.contains(&ty) {
            TokenKind::KeywordOrIdentifier(ty, text())
        } else {
            TokenKind::Keyword(ty)
        };
        tokens.push(Token { start: token_start, kind });
        end_index
    }

    #[allow(clippy::too_many_arguments)]
    fn read_quoted_identifier(
        &self,
        sql_str: &str,
        sql: &[u16],
        end: usize,
        token_start: usize,
        i: usize,
        c: u16,
        unicode: bool,
        tokens: &mut Vec<Token>,
    ) -> Result<usize, DbException> {
        let mut i = i + 1;
        let mut identifier_end = index_of(sql, c, i).ok_or_else(|| syntax_error(sql_str, token_start))?;
        let mut s: Vec<u16> = sql[i..identifier_end].to_vec();
        i = identifier_end + 1;
        while i <= end && sql[i] == c {
            identifier_end = index_of(sql, c, i + 1).ok_or_else(|| syntax_error(sql_str, token_start))?;
            s.extend_from_slice(&sql[i..identifier_end]);
            i = identifier_end + 1;
        }
        let mut name = String::from_utf16_lossy(&s);
        if c == b'`' as u16 {
            name = self.convert_case(name);
        }
        tokens.push(Token { start: token_start, kind: TokenKind::Identifier { name, quoted: true, unicode } });
        Ok(i)
    }
}

/// `Tokenizer.read0xBinaryString`: `0x` hex digits as a binary string (MSSQLServer and MySQL modes).
fn read_0x_binary_string(sql: &[u16], end: usize, mut i: usize, tokens: &mut Vec<Token>) -> Result<usize, DbException> {
    let start = i;
    while i <= end && i < sql.len() {
        let c = sql[i];
        if (0x30..=0x39).contains(&c) || (0x41..=0x46).contains(&(c & 0xffdf)) {
            i += 1;
        } else {
            break;
        }
    }
    if i <= end && i < sql.len() && is_java_identifier_part(code_point_at(sql, i).0) {
        let text = String::from_utf16_lossy(&sql[start..=i]);
        return Err(DbException::get(crate::message::HEX_STRING_WRONG_1, &[&text]));
    }
    let mut result = Vec::new();
    crate::util::string_utils::convert_hex_with_spaces_to_bytes(&mut result, sql, start, i)?;
    tokens.push(Token { start, kind: TokenKind::Literal(Literal::BinaryString(result)) });
    Ok(i)
}

fn read_binary_string(
    sql_str: &str,
    sql: &[u16],
    token_start: usize,
    end: usize,
    mut i: usize,
    tokens: &mut Vec<Token>,
) -> Result<usize, DbException> {
    let mut result = Vec::new();
    loop {
        let string_end = index_of(sql, b'\'' as u16, i + 1);
        let Some(string_end) = string_end else { return Err(syntax_error(sql_str, token_start)) };
        if string_end < end && sql[string_end + 1] == b'\'' as u16 {
            return Err(syntax_error(sql_str, token_start));
        }
        crate::util::string_utils::convert_hex_with_spaces_to_bytes(&mut result, sql, i + 1, string_end)?;
        i = skip_whitespace(sql_str, sql, end, string_end + 1)?;
        if !(i <= end && sql[i] == b'\'' as u16) {
            break;
        }
    }
    tokens.push(Token { start: token_start, kind: TokenKind::Literal(Literal::BinaryString(result)) });
    Ok(i)
}

fn read_character_string(
    sql_str: &str,
    sql: &[u16],
    token_start: usize,
    end: usize,
    mut i: usize,
    unicode: bool,
    tokens: &mut Vec<Token>,
) -> Result<usize, DbException> {
    let mut s: Vec<u16> = Vec::new();
    loop {
        let mut string_end = index_of(sql, b'\'' as u16, i + 1).ok_or_else(|| syntax_error(sql_str, token_start))?;
        s.extend_from_slice(&sql[i + 1..string_end]);
        i = string_end + 1;
        while i <= end && sql[i] == b'\'' as u16 {
            string_end = index_of(sql, b'\'' as u16, i + 1).ok_or_else(|| syntax_error(sql_str, token_start))?;
            s.extend_from_slice(&sql[i..string_end]);
            i = string_end + 1;
        }
        i = skip_whitespace(sql_str, sql, end, i)?;
        if !(i <= end && sql[i] == b'\'' as u16) {
            break;
        }
    }
    tokens.push(Token {
        start: token_start,
        kind: TokenKind::Literal(Literal::CharacterString { string: String::from_utf16_lossy(&s), unicode }),
    });
    Ok(i)
}

fn skip_whitespace(sql_str: &str, sql: &[u16], end: usize, mut i: usize) -> Result<usize, DbException> {
    while i <= end {
        let (cp, n) = code_point_at(sql, i);
        if !is_whitespace(cp) {
            if cp == b'/' as u32 && i < end {
                let c2 = sql[i + 1];
                if c2 == b'*' as u16 {
                    i = skip_bracketed_comment(sql_str, sql, end, i)?;
                    continue;
                } else if c2 == b'/' as u16 {
                    i = skip_simple_comment(sql, end, i);
                    continue;
                }
            }
            break;
        }
        i += n;
    }
    Ok(i)
}

#[allow(clippy::too_many_arguments)]
fn read_integer_number(
    sql_str: &str,
    sql: &[u16],
    token_start: usize,
    end: usize,
    mut i: usize,
    tokens: &mut Vec<Token>,
    name: &str,
    radix: u32,
) -> Result<usize, DbException> {
    let err = || syntax_error_expected(sql_str, token_start, name);
    if i > end {
        return Err(err());
    }
    let (max_digit, max_letter): (u16, i32) = if radix > 10 {
        (b'9' as u16, (b'A' as i32 - 11) + radix as i32)
    } else {
        ((b'0' as u16 - 1) + radix as u16, -1)
    };
    let start = i;
    let mut number: i64 = 0;
    let mut c: u16;
    let mut last_underscore: isize = isize::MIN;
    loop {
        c = sql[i];
        let mut skip = false;
        if c >= b'0' as u16 && c <= max_digit {
            number = number * radix as i64 + (c - b'0' as u16) as i64;
        } else if c == b'_' as u16 {
            if last_underscore == i as isize - 1 {
                return Err(err());
            }
            last_underscore = i as isize;
            skip = true;
        } else if max_letter >= 0 && {
            // `(c &= 0xffdf)`: the character stays masked even when it is no letter digit (`0xfAfBl` is a BIGINT)
            c &= 0xffdf;
            (c as i32) >= b'A' as i32 && (c as i32) <= max_letter
        } {
            number = number * radix as i64 + (c as i64 - (b'A' as i64 - 10));
        } else if i == start {
            return Err(err());
        } else {
            break;
        }
        if !skip && number > i32::MAX as i64 {
            loop {
                i += 1;
                if i > end {
                    break;
                }
                c = sql[i];
                if c >= b'0' as u16 && c <= max_digit {
                } else if c == b'_' as u16 {
                    if last_underscore == i as isize - 1 {
                        return Err(err());
                    }
                    last_underscore = i as isize;
                } else if max_letter >= 0 && {
                    c &= 0xffdf;
                    c >= b'A' as u16 && c <= b'F' as u16
                } {
                } else {
                    break;
                }
            }
            if last_underscore == i as isize - 1 {
                return Err(err());
            }
            return finish_big_integer(
                sql_str,
                sql,
                token_start,
                end,
                i,
                start,
                i <= end && c == b'L' as u16,
                last_underscore >= 0,
                radix,
                tokens,
            );
        }
        i += 1;
        if i > end {
            break;
        }
    }
    if last_underscore == i as isize - 1 {
        return Err(err());
    }
    let bigint = i <= end && c == b'L' as u16;
    if bigint {
        i += 1;
    }
    if i <= end && is_java_identifier_part(code_point_at(sql, i).0) {
        return Err(err());
    }
    tokens.push(Token {
        start,
        kind: TokenKind::Literal(if bigint { Literal::Bigint(number) } else { Literal::Integer(number as i32) }),
    });
    Ok(i)
}

fn read_numeric(
    sql_str: &str,
    sql: &[u16],
    token_start: usize,
    end: usize,
    mut i: usize,
    c0: u16,
    tokens: &mut Vec<Token>,
) -> Result<usize, DbException> {
    let err = || syntax_error_expected(sql_str, token_start, "Numeric");
    let mut number: i64 = (c0 - b'0' as u16) as i64;
    let mut last_underscore: isize = isize::MIN;
    while i <= end {
        let c = sql[i];
        if !(b'0' as u16..=b'9' as u16).contains(&c) {
            if last_underscore == i as isize - 1 {
                return Err(err());
            }
            match c {
                0x2e => return read_float(sql_str, sql, token_start, end, i, last_underscore >= 0, tokens),
                0x45 | 0x65 => {
                    return read_approximate_numeric(sql_str, sql, token_start, end, i, last_underscore >= 0, tokens);
                }
                0x4c | 0x6c => {
                    return finish_big_integer(
                        sql_str,
                        sql,
                        token_start,
                        end,
                        i,
                        token_start,
                        true,
                        last_underscore >= 0,
                        10,
                        tokens,
                    );
                }
                0x5f => {
                    last_underscore = i as isize;
                    i += 1;
                    continue;
                }
                _ => break,
            }
        }
        number = number * 10 + (c - b'0' as u16) as i64;
        if number > i32::MAX as i64 {
            let mut c = c;
            loop {
                i += 1;
                if i > end {
                    break;
                }
                c = sql[i];
                if !(b'0' as u16..=b'9' as u16).contains(&c) {
                    if last_underscore == i as isize - 1 {
                        return Err(err());
                    }
                    match c {
                        0x2e => return read_float(sql_str, sql, token_start, end, i, last_underscore >= 0, tokens),
                        0x45 | 0x65 => {
                            return read_approximate_numeric(
                                sql_str,
                                sql,
                                token_start,
                                end,
                                i,
                                last_underscore >= 0,
                                tokens,
                            );
                        }
                        0x5f => {
                            last_underscore = i as isize;
                            continue;
                        }
                        _ => break,
                    }
                }
            }
            if last_underscore == i as isize - 1 {
                return Err(err());
            }
            return finish_big_integer(
                sql_str,
                sql,
                token_start,
                end,
                i,
                token_start,
                c == b'L' as u16 || c == b'l' as u16,
                last_underscore >= 0,
                10,
                tokens,
            );
        }
        i += 1;
    }
    if last_underscore == i as isize - 1 {
        return Err(err());
    }
    tokens.push(Token { start: token_start, kind: TokenKind::Literal(Literal::Integer(number as i32)) });
    Ok(i)
}

fn read_float(
    sql_str: &str,
    sql: &[u16],
    token_start: usize,
    end: usize,
    mut i: usize,
    mut with_underscore: bool,
    tokens: &mut Vec<Token>,
) -> Result<usize, DbException> {
    let err = || syntax_error_expected(sql_str, token_start, "Numeric");
    let start = i + 1;
    let mut last_underscore: isize = isize::MIN;
    loop {
        i += 1;
        if i > end {
            break;
        }
        let c = sql[i];
        if !(b'0' as u16..=b'9' as u16).contains(&c) {
            if last_underscore == i as isize - 1 {
                return Err(err());
            }
            match c {
                0x45 | 0x65 => {
                    return read_approximate_numeric(sql_str, sql, token_start, end, i, with_underscore, tokens);
                }
                0x5f => {
                    if i == start {
                        return Err(err());
                    }
                    last_underscore = i as isize;
                    with_underscore = true;
                    continue;
                }
                _ => break,
            }
        }
    }
    if last_underscore == i as isize - 1 {
        return Err(err());
    }
    let text = read_big_decimal(sql_str, sql, token_start, i, with_underscore)?;
    tokens.push(Token { start: token_start, kind: TokenKind::Literal(Literal::Numeric(text)) });
    Ok(i)
}

fn read_approximate_numeric(
    sql_str: &str,
    sql: &[u16],
    token_start: usize,
    end: usize,
    mut i: usize,
    mut with_underscore: bool,
    tokens: &mut Vec<Token>,
) -> Result<usize, DbException> {
    let err = || syntax_error_expected(sql_str, token_start, "Approximate numeric");
    if i == end {
        return Err(err());
    }
    i += 1;
    let mut c = sql[i];
    if c == b'+' as u16 || c == b'-' as u16 {
        if i == end {
            return Err(err());
        }
        i += 1;
        c = sql[i];
    }
    if !(b'0' as u16..=b'9' as u16).contains(&c) {
        return Err(err());
    }
    let mut last_underscore: isize = isize::MIN;
    loop {
        i += 1;
        if i > end {
            break;
        }
        let c = sql[i];
        if !(b'0' as u16..=b'9' as u16).contains(&c) {
            if last_underscore == i as isize - 1 {
                return Err(err());
            }
            if c == b'_' as u16 {
                last_underscore = i as isize;
                with_underscore = true;
                continue;
            }
            break;
        }
    }
    if last_underscore == i as isize - 1 {
        return Err(err());
    }
    let text = read_big_decimal(sql_str, sql, token_start, i, with_underscore)?;
    tokens.push(Token { start: token_start, kind: TokenKind::Literal(Literal::Decfloat(text)) });
    Ok(i)
}

fn read_big_decimal(
    sql_str: &str,
    sql: &[u16],
    token_start: usize,
    i: usize,
    with_underscore: bool,
) -> Result<String, DbException> {
    let s = read_and_remove_underscores(sql, token_start, i, with_underscore);
    if crate::util::big_decimal::BigDecimal::parse(&s).is_none() {
        return Err(syntax_error_expected(sql_str, token_start, "Numeric"));
    }
    Ok(s)
}

#[allow(clippy::too_many_arguments)]
fn finish_big_integer(
    sql_str: &str,
    sql: &[u16],
    token_start: usize,
    end: usize,
    mut i: usize,
    start: usize,
    as_bigint: bool,
    with_underscore: bool,
    radix: u32,
    tokens: &mut Vec<Token>,
) -> Result<usize, DbException> {
    let end_index = i;
    if as_bigint {
        i += 1;
    }
    if radix == 16 && i <= end && is_java_identifier_part(code_point_at(sql, i).0) {
        return Err(syntax_error_expected(sql_str, token_start, "Hex number"));
    }
    let digits = read_and_remove_underscores(sql, start, end_index, with_underscore);
    let decimal = radix_to_decimal(&digits, radix);
    let fits = decimal.len() < 19 || (decimal.len() == 19 && decimal.as_str() <= "9223372036854775807");
    let kind = if !fits {
        if as_bigint {
            return Err(syntax_error_expected(sql_str, token_start, "BIGINT"));
        }
        TokenKind::Literal(Literal::Numeric(decimal))
    } else {
        TokenKind::Literal(Literal::Bigint(decimal.parse().unwrap_or(0)))
    };
    tokens.push(Token { start: token_start, kind });
    Ok(i)
}

fn read_and_remove_underscores(sql: &[u16], start: usize, end_index: usize, with_underscore: bool) -> String {
    let s = substring(sql, start, end_index);
    if with_underscore { s.replace('_', "") } else { s }
}

fn skip_bracketed_comment(sql_str: &str, sql: &[u16], end: usize, i: usize) -> Result<usize, DbException> {
    let token_start = i;
    let mut i = i + 2;
    let mut level = 1;
    while level > 0 {
        loop {
            if i >= end {
                return Err(syntax_error(sql_str, token_start));
            }
            let c = sql[i];
            i += 1;
            if c == b'*' as u16 {
                if sql[i] == b'/' as u16 {
                    level -= 1;
                    i += 1;
                    break;
                }
            } else if c == b'/' as u16 && sql[i] == b'*' as u16 {
                level += 1;
                i += 1;
            }
        }
    }
    Ok(i)
}

fn skip_simple_comment(sql: &[u16], end: usize, i: usize) -> usize {
    let mut i = i + 2;
    while i <= end && sql[i] != b'\n' as u16 && sql[i] != b'\r' as u16 {
        i += 1;
    }
    i
}

fn parse_parameter_index(sql: &[u16], end: usize, i: usize, tokens: &mut Vec<Token>) -> Result<usize, DbException> {
    let token_start = i;
    let mut i = i;
    let mut number: i64 = 0;
    loop {
        i += 1;
        if i > end || !(b'0' as u16..=b'9' as u16).contains(&sql[i]) {
            break;
        }
        number = number * 10 + (sql[i] - b'0' as u16) as i64;
        if number > i32::MAX as i64 {
            return Err(DbException::get_invalid_value("parameter index", &number.to_string()));
        }
    }
    if i > token_start + 1 && number == 0 {
        return Err(DbException::get_invalid_value("parameter index", &number.to_string()));
    }
    tokens.push(Token { start: token_start, kind: TokenKind::Parameter(number as i32) });
    Ok(i)
}

fn assign_parameter_index(
    tokens: &mut [Token],
    mut last_parameter: i32,
    parameters: &mut Vec<usize>,
) -> Result<i32, DbException> {
    let Some(Token { kind: TokenKind::Parameter(index), .. }) = tokens.last_mut() else {
        return Ok(last_parameter);
    };
    if *index == 0 {
        if last_parameter < 0 {
            return Err(DbException::get(crate::message::CANNOT_MIX_INDEXED_AND_UNINDEXED_PARAMS, &[]));
        }
        last_parameter += 1;
        *index = last_parameter;
    } else if last_parameter > 0 {
        return Err(DbException::get(crate::message::CANNOT_MIX_INDEXED_AND_UNINDEXED_PARAMS, &[]));
    } else {
        last_parameter = -1;
    }
    let p = (*index - 1) as usize;
    if !parameters.contains(&p) {
        parameters.push(p);
    }
    Ok(last_parameter)
}

fn process_uescape(sql: &str, tokens: &mut Vec<Token>) -> Result<(), DbException> {
    let mut i = 0;
    while i < tokens.len() {
        let needs = matches!(
            &tokens[i].kind,
            TokenKind::Identifier { unicode: true, .. }
                | TokenKind::Literal(Literal::CharacterString { unicode: true, .. })
        );
        if needs {
            let mut uescape = b'\\' as u32;
            if i + 1 < tokens.len() && tokens[i + 1].token_type() == UESCAPE {
                let t2_start = tokens[i + 1].start;
                tokens.remove(i + 1);
                let mut ok = false;
                if i + 1 < tokens.len() {
                    let t3 = tokens.remove(i + 1);
                    if let TokenKind::Literal(Literal::CharacterString { string, .. }) = &t3.kind {
                        let mut cs = string.chars();
                        if let (Some(c), None) = (cs.next(), cs.next()) {
                            let e = c as u32;
                            if !is_whitespace(e) && !c.is_ascii_hexdigit() && !matches!(c, '"' | '\'' | '+') {
                                uescape = e;
                                ok = true;
                            }
                        }
                    }
                }
                if !ok {
                    return Err(syntax_error_expected(sql, t2_start + 7, "'<Unicode escape character>'"));
                }
            }
            match &mut tokens[i].kind {
                TokenKind::Identifier { name, unicode, .. } => {
                    *name = decode_unicode_string_sql(name, uescape)?;
                    *unicode = false;
                }
                TokenKind::Literal(Literal::CharacterString { string, unicode }) => {
                    *string = decode_unicode_string_sql(string, uescape)?;
                    *unicode = false;
                }
                _ => {}
            }
        }
        i += 1;
    }
    Ok(())
}
