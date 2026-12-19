//! `java.lang.String` semantics: UTF-16 units, `compareTo`, `hashCode`.

use std::cmp::Ordering;

/// Builds a Rust string from UTF-16 units; unpaired surrogates become U+FFFD (Java keeps them).
pub fn from_utf16(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// `new String(bytes, StandardCharsets.UTF_8)`: malformed input becomes U+FFFD over the same spans as the JDK's
/// `String.decodeUTF8_UTF16` (a surrogate's three bytes are one replacement; a truncated sequence at the end is one
/// replacement and ends the text), which differ from [`String::from_utf8_lossy`]'s.
pub fn from_utf8(src: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(src) {
        return s.to_owned();
    }
    const REPL: char = '\u{fffd}';
    let not_continuation = |b: u8| b & 0xc0 != 0x80;
    let malformed3_2 = |b1: u8, b2: u8| (b1 == 0xe0 && b2 & 0xe0 == 0x80) || not_continuation(b2);
    let malformed4_2 =
        |b1: u8, b2: u8| (b1 == 0xf0 && !(0x90..=0xbf).contains(&b2)) || (b1 == 0xf4 && b2 & 0xf0 != 0x80) || not_continuation(b2);
    let mut out = String::with_capacity(src.len());
    let (sl, mut sp) = (src.len(), 0usize);
    while sp < sl {
        let b1 = src[sp];
        sp += 1;
        if b1 < 0x80 {
            out.push(b1 as char);
        } else if b1 >> 5 == 0b110 && b1 & 0x1e != 0 {
            if sp < sl {
                let b2 = src[sp];
                sp += 1;
                if not_continuation(b2) {
                    out.push(REPL);
                    sp -= 1;
                } else {
                    out.push(char::from_u32(((b1 as u32 & 0x1f) << 6) | (b2 as u32 & 0x3f)).unwrap_or(REPL));
                }
                continue;
            }
            out.push(REPL);
            break;
        } else if b1 >> 4 == 0b1110 {
            if sp + 1 < sl {
                let (b2, b3) = (src[sp], src[sp + 1]);
                sp += 2;
                if malformed3_2(b1, b2) || not_continuation(b3) {
                    out.push(REPL);
                    // `malformed3`: one byte when the second already fails, else two.
                    sp = sp - 3 + if malformed3_2(b1, b2) { 1 } else { 2 };
                } else {
                    let c = ((b1 as u32 & 0x0f) << 12) | ((b2 as u32 & 0x3f) << 6) | (b3 as u32 & 0x3f);
                    // A surrogate is not a char: one replacement for its three bytes.
                    out.push(char::from_u32(c).unwrap_or(REPL));
                }
                continue;
            }
            if sp < sl && malformed3_2(b1, src[sp]) {
                out.push(REPL);
                continue;
            }
            out.push(REPL);
            break;
        } else if b1 >> 3 == 0b11110 {
            if sp + 2 < sl {
                let (b2, b3, b4) = (src[sp], src[sp + 1], src[sp + 2]);
                sp += 3;
                let uc = ((b1 as u32 & 0x07) << 18) | ((b2 as u32 & 0x3f) << 12) | ((b3 as u32 & 0x3f) << 6) | (b4 as u32 & 0x3f);
                if not_continuation(b2) || not_continuation(b3) || not_continuation(b4) || !(0x10000..=0x10ffff).contains(&uc) {
                    out.push(REPL);
                    // `malformed4`
                    sp -= 4;
                    sp += if b1 > 0xf4 || malformed4_2(b1, b2) {
                        1
                    } else if not_continuation(b3) {
                        2
                    } else {
                        3
                    };
                } else {
                    out.push(char::from_u32(uc).unwrap_or(REPL));
                }
                continue;
            }
            if b1 > 0xf4 || (sp < sl && malformed4_2(b1, src[sp])) {
                out.push(REPL);
                continue;
            }
            sp += 1;
            out.push(REPL);
            if sp < sl && not_continuation(src[sp]) {
                continue;
            }
            break;
        } else {
            out.push(REPL);
        }
    }
    out
}

/// The number of UTF-16 units (`String.length()`).
pub fn length(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `String.compareTo`: lexicographic over UTF-16 units.
pub fn compare(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `String.hashCode`.
pub fn hash_code(s: &str) -> i32 {
    s.encode_utf16().fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(c as i32))
}

/// `Arrays.hashCode(int[])`; `None` is a null array (hash 0).
pub fn int_array_hash_code(a: Option<&[i32]>) -> i32 {
    match a {
        None => 0,
        Some(a) => a.iter().fold(1i32, |h, &x| h.wrapping_mul(31).wrapping_add(x)),
    }
}

/// `Integer.toHexString`.
pub fn to_hex_string(x: i32) -> String {
    format!("{:x}", x as u32)
}

/// The iteration order of `new HashSet<>(strings)`: duplicates dropped, by bucket of the spread hash in a table of
/// `max(size / .75 + 1, 16)` rounded up to a power of two, insertion order within a bucket.
pub fn hash_set_order(strings: Vec<String>) -> Vec<String> {
    let mut n: usize = 16;
    let want = ((strings.len() as f32 / 0.75) as usize + 1).max(16);
    while n < want {
        n *= 2;
    }
    let mut buckets: Vec<Vec<String>> = vec![Vec::new(); n];
    for s in strings {
        let h = hash_code(&s);
        let i = ((h ^ ((h as u32) >> 16) as i32) as u32 as usize) & (n - 1);
        if !buckets[i].contains(&s) {
            buckets[i].push(s);
        }
    }
    buckets.into_iter().flatten().collect()
}

/// `String.compareToIgnoreCase`: char by char (UTF-16), a pair that differs compared again upper-cased, then
/// lower-cased after upper-casing (`Character.toUpperCase` / `toLowerCase`, the one-character mappings).
pub fn compare_to_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    fn map(c: u16, upper: bool) -> u16 {
        let Some(ch) = char::from_u32(c as u32) else { return c };
        let mut it: Box<dyn Iterator<Item = char>> =
            if upper { Box::new(ch.to_uppercase()) } else { Box::new(ch.to_lowercase()) };
        match (it.next(), it.next()) {
            (Some(x), None) if (x as u32) <= 0xFFFF => x as u32 as u16,
            _ => c,
        }
    }
    let (a, b): (Vec<u16>, Vec<u16>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
    for (&x, &y) in a.iter().zip(&b) {
        if x != y {
            let (ux, uy) = (map(x, true), map(y, true));
            if ux != uy {
                let (lx, ly) = (map(ux, false), map(uy, false));
                if lx != ly {
                    return lx.cmp(&ly);
                }
            }
        }
    }
    a.len().cmp(&b.len())
}
