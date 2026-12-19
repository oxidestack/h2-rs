//! `JdbcConnection.translateSQL`: JDBC escape sequences (`{fn ...}`, `{ts '...'}`, `{oj ...}`, `{call ...}`, ...) are
//! turned into plain SQL by blanking the braces and the keywords the parser does not read itself. The driver does it
//! for every statement text it is given (`escapeProcessing` is on by default), so the parser never sees a brace.

use crate::message::{DbException, syntax_error, syntax_error_expected};

/// `Character.isSpaceChar`: the Unicode space, line and paragraph separators (not tab, CR or LF).
fn is_space_char(c: char) -> bool {
    matches!(
        c,
        ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

/// `translateSQL(sql, true)`.
pub fn translate_sql(sql: &str) -> Result<String, DbException> {
    if !sql.contains('{') {
        return Ok(sql.to_string());
    }
    translate_impl(sql)
}

fn run_over(i: usize, len: usize, sql: &str) -> Result<(), DbException> {
    if i >= len { Err(syntax_error(sql, i)) } else { Ok(()) }
}

/// `translateGetEnd` for `'`, `"`, `/`, `-` and `$`: the index of the last char of the quoted text or comment.
fn get_end(chars: &[char], sql: &str, i: usize, c: char) -> Result<usize, DbException> {
    let len = chars.len();
    match c {
        '$' => {
            if i + 1 < len && chars[i + 1] == '$' && (i == 0 || chars[i - 1] <= ' ') {
                let mut j = i + 2;
                while j + 1 < len {
                    if chars[j] == '$' && chars[j + 1] == '$' {
                        return Ok(j + 1);
                    }
                    j += 1;
                }
                return Err(syntax_error(sql, i));
            }
            Ok(i)
        }
        '\'' | '"' => {
            chars[(i + 1).min(len)..].iter().position(|&x| x == c).map(|p| p + i + 1).ok_or_else(|| syntax_error(sql, i))
        }
        '/' => {
            run_over(i + 1, len, sql)?;
            let mut i = i;
            if chars[i + 1] == '*' {
                let mut j = i + 2;
                loop {
                    if j + 1 >= len {
                        return Err(syntax_error(sql, i));
                    }
                    if chars[j] == '*' && chars[j + 1] == '/' {
                        break;
                    }
                    j += 1;
                }
                i = j + 1;
            } else if chars[i + 1] == '/' {
                i += 2;
                while i < len && chars[i] != '\r' && chars[i] != '\n' {
                    i += 1;
                }
            }
            Ok(i)
        }
        '-' => {
            run_over(i + 1, len, sql)?;
            let mut i = i;
            if chars[i + 1] == '-' {
                i += 2;
                while i < len && chars[i] != '\r' && chars[i] != '\n' {
                    i += 1;
                }
            }
            Ok(i)
        }
        _ => unreachable!("translateGetEnd: c={c}"),
    }
}

fn found(chars: &[char], start: usize, other: &str) -> bool {
    let o: Vec<char> = other.chars().collect();
    start + o.len() <= chars.len() && chars[start..start + o.len()].iter().zip(&o).all(|(a, b)| a.eq_ignore_ascii_case(b))
}

fn translate_impl(sql: &str) -> Result<String, DbException> {
    let orig: Vec<char> = sql.chars().collect();
    let mut chars = orig.clone();
    let len = chars.len();
    let mut level = 0i32;
    let mut i = 0;
    while i < len {
        let c = orig[i];
        match c {
            '\'' | '"' | '/' | '-' => i = get_end(&orig, sql, i, c)?,
            '{' => {
                level += 1;
                chars[i] = ' ';
                while is_space_char(chars[i]) {
                    i += 1;
                    run_over(i, len, sql)?;
                }
                let start = i;
                if chars[i].is_ascii_digit() {
                    // `{0` ...: not an escape (a literal of some other syntax); copied up to its closing brace
                    chars[i - 1] = '{';
                    loop {
                        run_over(i, len, sql)?;
                        let c = chars[i];
                        if c == '}' {
                            break;
                        }
                        if matches!(c, '\'' | '"' | '/' | '-') {
                            i = get_end(&orig, sql, i, c)?;
                        }
                        i += 1;
                    }
                    level -= 1;
                    i += 1;
                    continue;
                } else if chars[i] == '?' {
                    i += 1;
                    run_over(i, len, sql)?;
                    while is_space_char(chars[i]) {
                        i += 1;
                        run_over(i, len, sql)?;
                    }
                    if orig[i] != '=' {
                        return Err(syntax_error_expected(sql, i, "="));
                    }
                    i += 1;
                    run_over(i, len, sql)?;
                    while is_space_char(chars[i]) {
                        i += 1;
                        run_over(i, len, sql)?;
                    }
                }
                while !is_space_char(chars[i]) {
                    i += 1;
                    run_over(i, len, sql)?;
                }
                let mut remove = 0;
                if found(&orig, start, "fn") {
                    remove = 2;
                } else if found(&orig, start, "escape")
                    || found(&orig, start, "call")
                    || found(&orig, start, "ts")
                    || found(&orig, start, "t")
                    || found(&orig, start, "d")
                {
                    // read by the parser itself
                } else if found(&orig, start, "oj") {
                    remove = 2;
                } else if found(&orig, start, "params") {
                    remove = 6;
                }
                for ch in chars.iter_mut().skip(start).take(remove) {
                    *ch = ' ';
                }
                if remove > 0 {
                    i = start + remove;
                }
            }
            '}' => {
                level -= 1;
                if level < 0 {
                    return Err(syntax_error(sql, i));
                }
                chars[i] = ' ';
            }
            '$' => i = get_end(&orig, sql, i, c)?,
            _ => {}
        }
        i += 1;
    }
    if level != 0 {
        return Err(syntax_error(sql, len.saturating_sub(1)));
    }
    Ok(chars.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::translate_sql;

    #[test]
    fn escapes_are_blanked_like_the_driver_does() {
        let t = |s: &str| translate_sql(s).unwrap();
        assert_eq!(t("select 1"), "select 1");
        assert_eq!(t("select {fn abs(-1)}"), "select     abs(-1) ");
        assert_eq!(t("select {ts '2011-10-20 20:30:40.001'}"), "select  ts '2011-10-20 20:30:40.001' ");
        assert_eq!(t("select '{fn x}'"), "select '{fn x}'");
        assert_eq!(t("select 1 -- {fn\n"), "select 1 -- {fn\n");
        assert_eq!(t("select * from {oj a left join b on 1=1}"), "select * from     a left join b on 1=1 ");
        assert!(translate_sql("select {fn abs(1)").is_err());
        assert!(translate_sql("select {fn 1}}").is_err());
    }
}
