//! The parts of `java.util.regex` H2's REGEXP functions use, over the `fancy-regex` crate (which accepts
//! backreferences and look-around as Java does): flags, `Matcher.find(from)`, and `appendReplacement` /
//! `replaceAll` with Java's replacement syntax (`$n`, `${name}`, `\x`).

use fancy_regex::{Captures, Regex};

/// `Pattern.CASE_INSENSITIVE` (with `UNICODE_CASE`).
pub const CASE_INSENSITIVE: u32 = 2;
/// `Pattern.MULTILINE`.
pub const MULTILINE: u32 = 8;
/// `Pattern.DOTALL`.
pub const DOTALL: u32 = 32;

/// `Pattern.compile(regex, flags)`; `None` for a `PatternSyntaxException`.
pub fn compile(regex: &str, flags: u32) -> Option<Regex> {
    let mut prefix = String::new();
    if flags & (CASE_INSENSITIVE | MULTILINE | DOTALL) != 0 {
        prefix.push_str("(?");
        if flags & CASE_INSENSITIVE != 0 {
            prefix.push('i');
        }
        if flags & MULTILINE != 0 {
            prefix.push('m');
        }
        if flags & DOTALL != 0 {
            prefix.push('s');
        }
        prefix.push(')');
    }
    if !java_repetitions_valid(regex) {
        return None;
    }
    Regex::new(&format!("{prefix}{regex}")).ok()
}

/// Java refuses a `{` that does not start a repetition `{n}`, `{n,}` or `{n,m}` ("Illegal repetition"), where
/// the crate would read a literal brace.
fn java_repetitions_valid(regex: &str) -> bool {
    let chars: Vec<char> = regex.chars().collect();
    let mut i = 0;
    let mut in_class = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                // \Q...\E quotes everything up to \E
                if chars.get(i + 1) == Some(&'Q') {
                    i += 2;
                    while i + 1 < chars.len() && !(chars[i] == '\\' && chars[i + 1] == 'E') {
                        i += 1;
                    }
                }
                i += 2;
                continue;
            }
            '[' => in_class += 1,
            ']' if in_class > 0 => in_class -= 1,
            '{' if in_class == 0 => {
                let mut j = i + 1;
                let start = j;
                while j < chars.len() && chars[j].is_ascii_digit() {
                    j += 1;
                }
                if j == start {
                    return false;
                }
                if j < chars.len() && chars[j] == ',' {
                    j += 1;
                    while j < chars.len() && chars[j].is_ascii_digit() {
                        j += 1;
                    }
                }
                if j >= chars.len() || chars[j] != '}' {
                    return false;
                }
                i = j;
            }
            _ => {}
        }
        i += 1;
    }
    true
}

/// The byte offset of UTF-16 index `index` in `s` (clamped to its end).
pub fn byte_offset(s: &str, index: usize) -> usize {
    let mut units = 0;
    for (b, c) in s.char_indices() {
        if units >= index {
            return b;
        }
        units += c.len_utf16();
    }
    s.len()
}

/// `Matcher.find(from)` (`from` a UTF-16 index): the first match at or after it.
pub fn find_from<'t>(re: &Regex, text: &'t str, from: usize) -> Option<Captures<'t>> {
    let start = byte_offset(text, from);
    re.captures_from_pos(text, start).ok().flatten()
}

/// `Matcher.appendReplacement`'s expansion of `replacement` for one match; `None` where Java throws
/// `IllegalArgumentException` / `IndexOutOfBoundsException`.
pub fn expand(re: &Regex, caps: &Captures, replacement: &str) -> Option<String> {
    let chars: Vec<char> = replacement.chars().collect();
    let group_count = re.captures_len() - 1;
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            i += 1;
            if i >= chars.len() {
                return None;
            }
            out.push(chars[i]);
            i += 1;
        } else if c == '$' {
            i += 1;
            if i >= chars.len() {
                return None;
            }
            if chars[i] == '{' {
                i += 1;
                let start = i;
                while i < chars.len() && chars[i] != '}' {
                    i += 1;
                }
                if i >= chars.len() || i == start {
                    return None;
                }
                let name: String = chars[start..i].iter().collect();
                i += 1;
                let m = caps.name(&name)?;
                out.push_str(m.as_str());
            } else {
                let first = chars[i].to_digit(10)? as usize;
                i += 1;
                let mut group = first;
                // Java takes further digits while the number stays a valid group
                while i < chars.len() {
                    let Some(d) = chars[i].to_digit(10) else { break };
                    let next = group * 10 + d as usize;
                    if next > group_count {
                        break;
                    }
                    group = next;
                    i += 1;
                }
                if group > group_count {
                    return None;
                }
                if let Some(m) = caps.get(group) {
                    out.push_str(m.as_str());
                }
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    Some(out)
}

/// `Matcher.region(from, length)` then `replaceAll` (`occurrence` 0) or the replacement of one occurrence
/// (1-based); `Err(true)` for a bad replacement string.
pub fn replace(re: &Regex, input: &str, replacement: &str, from: usize, occurrence: i32) -> Result<String, bool> {
    let mut out = String::new();
    let start = byte_offset(input, from);
    let mut last = 0;
    let mut pos = start;
    let mut index = 1;
    while pos <= input.len() {
        let Some(caps) = re.captures_from_pos(input, pos).ok().flatten() else { break };
        let m = caps.get(0).unwrap();
        if occurrence == 0 || index == occurrence {
            out.push_str(&input[last..m.start()]);
            out.push_str(&expand(re, &caps, replacement).ok_or(true)?);
            last = m.end();
            if occurrence != 0 {
                break;
            }
        }
        index += 1;
        pos = if m.end() == m.start() {
            // an empty match: advance one character
            match input[m.end()..].chars().next() {
                Some(c) => m.end() + c.len_utf8(),
                None => input.len() + 1,
            }
        } else {
            m.end()
        };
    }
    out.push_str(&input[last..]);
    Ok(out)
}
