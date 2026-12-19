//! `org.h2.value.CompareMode`, `CompareModeDefault` and `CharsetCollator`: how the database compares character
//! strings (`SET COLLATION`).
//!
//! H2 keeps one compare mode per database (`Database.getCompareMode`) and passes it to every comparison. h2-rs'
//! comparison functions take no mode, so the mode in force is ambient: [`set_current`] installs the database's mode on
//! the calling thread at each command entry (`command::prepare`, `update`, `query`) and when a database opens, and
//! [`compare_string`] reads it. A comparison made on a thread outside those entry points (a store-level rollback on
//! another thread, the background writer) sees the mode of the last command that thread ran, or `OFF`.
//!
//! Locale collations (`DE`, `TURKISH`, `DEFAULT_EN`, `fr_CH`, `en-US`) are ICU4X's CLDR collations, not `java.text`'s
//! `RuleBasedCollator`: the names, the strengths and the default (`TERTIARY`) are H2's, the orderings are CLDR's, which
//! agree with the JDK's for the usual Latin cases and differ in the corners (the JDK's own rule tables, which h2-rs
//! does not reproduce, treat punctuation, some compatibility characters and contractions its own way).

use std::cell::RefCell;
use std::cmp::Ordering;
use std::sync::Arc;

use icu_collator::options::{AlternateHandling, CollatorOptions, MaxVariable, Strength};
use icu_collator::{CollatorBorrowed, CollatorPreferences};
use icu_locale_core::Locale;

use super::collation_data::{CP500, LOCALES};
use crate::message::{self, DbException};
use crate::util::jstring;

/// `Collator.PRIMARY`, `SECONDARY`, `TERTIARY`, `IDENTICAL`.
pub const PRIMARY: i32 = 0;
pub const SECONDARY: i32 = 1;
pub const TERTIARY: i32 = 2;
pub const IDENTICAL: i32 = 3;

const OFF: &str = "OFF";
const DEFAULT: &str = "DEFAULT_";
const ICU4J: &str = "ICU4J_";
const CHARSET: &str = "CHARSET_";

/// A `java.nio.charset.Charset` that `CHARSET_` collations can use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Charset {
    Utf8,
    UsAscii,
    Latin1,
    Utf16Be,
    Utf16Le,
    /// `UTF-16`: big endian after a byte order mark.
    Utf16,
    Cp500,
}

impl Charset {
    /// `Charset.forName`: the canonical names and aliases of the supported charsets, case-insensitive.
    fn for_name(name: &str) -> Option<Charset> {
        Some(match name.to_ascii_lowercase().as_str() {
            "utf-8" | "utf8" | "unicode-1-1-utf-8" => Charset::Utf8,
            "us-ascii" | "ascii" | "iso646-us" | "us" | "cp367" | "ibm367" | "iso_646.irv:1991" | "ansi_x3.4-1968" => {
                Charset::UsAscii
            }
            "iso-8859-1" | "iso8859_1" | "latin1" | "l1" | "iso_8859-1" | "cp819" | "ibm819" | "iso8859-1" => {
                Charset::Latin1
            }
            "utf-16be" | "x-utf-16be" | "iso-10646-ucs-2" | "unicodebigunmarked" => Charset::Utf16Be,
            "utf-16le" | "x-utf-16le" | "unicodelittleunmarked" => Charset::Utf16Le,
            "utf-16" | "utf_16" | "utf16" | "unicode" | "unicodebig" => Charset::Utf16,
            "ibm500" | "cp500" | "ebcdic-cp-ch" | "ebcdic-cp-bh" | "ibm-500" | "csibm500" | "500" => Charset::Cp500,
            _ => return None,
        })
    }

    /// `String.getBytes(charset)`, as signed bytes (`Arrays.compare(byte[], byte[])` compares them signed); a
    /// character the charset cannot encode becomes `?`.
    fn to_bytes(self, s: &str) -> Vec<i8> {
        let mut out: Vec<i8> = Vec::new();
        match self {
            Charset::Utf8 => out.extend(s.bytes().map(|b| b as i8)),
            Charset::UsAscii => {
                out.extend(s.chars().map(|c| if (c as u32) < 128 { c as u8 as i8 } else { b'?' as i8 }))
            }
            Charset::Latin1 => {
                out.extend(s.chars().map(|c| if (c as u32) < 256 { c as u32 as u8 as i8 } else { b'?' as i8 }))
            }
            Charset::Utf16Be | Charset::Utf16 | Charset::Utf16Le => {
                if self == Charset::Utf16 {
                    out.extend([-2i8, -1]);
                }
                for u in s.encode_utf16() {
                    let [hi, lo] = u.to_be_bytes();
                    if self == Charset::Utf16Le {
                        out.extend([lo as i8, hi as i8]);
                    } else {
                        out.extend([hi as i8, lo as i8]);
                    }
                }
            }
            Charset::Cp500 => out.extend(s.chars().map(|c| {
                let u = c as u32;
                match CP500.iter().position(|&x| x as u32 == u) {
                    Some(b) if u < 0x10000 => b as u8 as i8,
                    _ => 0x3F,
                }
            })),
        }
        out
    }
}

/// What compares the strings of a collation.
#[derive(Clone)]
enum Backend {
    /// `Collator.getInstance(locale)`: ICU4X's collation for the locale.
    Locale(Box<Locale>),
    Charset(Charset),
}

/// `CompareMode`: `OFF`, or a collator by name and strength.
pub struct CompareMode {
    /// The collation name as `CompareMode.getName()` holds it (without a `DEFAULT_` or `ICU4J_` prefix); `None` is
    /// `OFF`.
    name: Option<String>,
    strength: i32,
    backend: Option<Backend>,
    /// The collator at `strength` (and at `SECONDARY`, for `VARCHAR_IGNORECASE` under a stronger one).
    collator: Option<Collator>,
}

/// An ICU4X collator at one strength, and the one at `SECONDARY` for case-insensitive values.
struct Collator {
    at_strength: Option<CollatorBorrowed<'static>>,
    at_secondary: Option<CollatorBorrowed<'static>>,
}

fn build_icu(locale: &Locale, strength: i32) -> Option<CollatorBorrowed<'static>> {
    // The JDK's French collation compares accents backwards for every `fr` locale; CLDR does so for Canadian French.
    let french;
    let locale = if locale.id.language.as_str() == "fr" {
        french = "fr-CA".parse::<Locale>().ok()?;
        &french
    } else {
        locale
    };
    let mut options = CollatorOptions::default();
    // The JDK's collators ignore white space and punctuation at the first three levels but still tell `ab`, `a b` and
    // `a-b` apart at TERTIARY: ICU's shifted handling, whose fourth level does that.
    options.alternate_handling = Some(AlternateHandling::Shifted);
    options.max_variable = Some(MaxVariable::Punctuation);
    options.strength = Some(match strength {
        PRIMARY => Strength::Primary,
        SECONDARY => Strength::Secondary,
        IDENTICAL => Strength::Identical,
        _ => Strength::Quaternary,
    });
    CollatorBorrowed::try_new(CollatorPreferences::from(locale), options).ok()
}

impl CompareMode {
    /// `CompareMode.getInstance(null, 0)`: no collator, the default string comparison.
    pub fn off() -> Arc<CompareMode> {
        Arc::new(CompareMode { name: None, strength: 0, backend: None, collator: None })
    }

    /// `CompareMode.getInstance(name, strength)`. `ICU4J_` collations need ICU4J, which h2-rs never has:
    /// CLASS_NOT_FOUND_1, as H2 without ICU4J on its classpath answers.
    pub fn get_instance(name: &str, strength: i32) -> Result<Arc<CompareMode>, DbException> {
        if name == OFF {
            return Ok(Self::off());
        }
        let mut name = name;
        if name.starts_with(ICU4J) {
            return Err(DbException::get(message::CLASS_NOT_FOUND_1, &["com.ibm.icu.text.Collator"]));
        } else if let Some(rest) = name.strip_prefix(DEFAULT) {
            name = rest;
        }
        let backend = get_collator(name)?.ok_or_else(|| DbException::internal(name))?;
        let collator = match &backend {
            Backend::Locale(l) => Some(Collator {
                at_strength: build_icu(l, strength),
                at_secondary: if strength > SECONDARY { build_icu(l, SECONDARY) } else { None },
            }),
            Backend::Charset(_) => None,
        };
        Ok(Arc::new(CompareMode { name: Some(name.to_string()), strength, backend: Some(backend), collator }))
    }

    /// `getName()`.
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or(OFF)
    }

    pub fn strength(&self) -> i32 {
        self.strength
    }

    /// `equals`: the same name and strength.
    pub fn same_as(&self, other: &CompareMode) -> bool {
        self.name() == other.name() && self.strength == other.strength
    }

    /// `compareString(a, b, ignoreCase)`.
    pub fn compare_string(&self, a: &str, b: &str, ignore_case: bool) -> Ordering {
        let Some(backend) = &self.backend else {
            return if ignore_case { jstring::compare_to_ignore_case(a, b) } else { jstring::compare(a, b) };
        };
        // CompareModeDefault.compareString: a case-insensitive comparison under a stronger collator uses SECONDARY
        let strength = if ignore_case && self.strength > SECONDARY { SECONDARY } else { self.strength };
        match backend {
            Backend::Charset(cs) => {
                // CharsetCollator.toBytes: upper case (Locale.ROOT) at SECONDARY and below
                let bytes = |s: &str| {
                    if strength <= SECONDARY { cs.to_bytes(&s.to_uppercase()) } else { cs.to_bytes(s) }
                };
                bytes(a).cmp(&bytes(b))
            }
            Backend::Locale(l) => {
                let c = self.collator.as_ref();
                let picked = if strength == self.strength {
                    c.and_then(|c| c.at_strength.as_ref())
                } else {
                    c.and_then(|c| c.at_secondary.as_ref())
                };
                // the JDK expands `ß` to `ss` with a tertiary difference only; CLDR also has a secondary one
                let sharp = |s: &str| -> Option<String> {
                    (strength <= SECONDARY && s.contains(['\u{df}', '\u{1e9e}']))
                        .then(|| s.replace('\u{df}', "ss").replace('\u{1e9e}', "SS"))
                };
                let (a, b) = (sharp(a).unwrap_or_else(|| a.to_string()), sharp(b).unwrap_or_else(|| b.to_string()));
                match picked {
                    Some(c) => c.compare(&a, &b),
                    None => match build_icu(l, strength) {
                        Some(c) => c.compare(&a, &b),
                        None => jstring::compare(&a, &b),
                    },
                }
            }
        }
    }
}

/// `CompareMode.getCollator(name)` for a name without `DEFAULT_` stripped: the backend, `None` when no locale matches.
/// A `CHARSET_` name of an unknown charset is `UnsupportedCharsetException`, as H2's parser surfaces it (GENERAL_ERROR_1).
fn get_collator(name: &str) -> Result<Option<Backend>, DbException> {
    let mut name = name;
    if let Some(rest) = name.strip_prefix(ICU4J) {
        name = rest;
    } else if let Some(rest) = name.strip_prefix(DEFAULT) {
        name = rest;
    } else if let Some(rest) = name.strip_prefix(CHARSET) {
        return match Charset::for_name(rest) {
            Some(cs) => Ok(Some(Backend::Charset(cs))),
            None => Err(DbException::get(
                message::GENERAL_ERROR_1,
                &[&format!("java.nio.charset.UnsupportedCharsetException: {rest}")],
            )),
        };
    }
    let locale =
        |tag: &str| -> Backend { Backend::Locale(Box::new(tag.parse::<Locale>().unwrap_or_else(|_| Locale::UNKNOWN))) };
    let length = name.chars().count();
    if length == 2 {
        // Locale(lower(name), "") always names itself
        return Ok(Some(locale(&name.to_ascii_lowercase())));
    } else if length == 5 {
        if let Some(idx) = name.find('_') {
            let (language, country) = (&name[..idx], &name[idx + 1..]);
            return Ok(Some(locale(&format!("{}-{}", language.to_ascii_lowercase(), country.to_ascii_uppercase()))));
        }
    } else if name.find('-').is_some_and(|i| i > 0) {
        if let Ok(l) = name.parse::<Locale>() {
            if l.id.language.as_str() != "und" {
                return Ok(Some(Backend::Locale(Box::new(l))));
            }
        }
    }
    // the locales the JDK has collation data for, by Locale.toString(), language tag or English display name
    let upper = name.to_uppercase();
    for (to_string, tag, display) in LOCALES {
        if upper == to_string.to_uppercase() || upper == tag.to_uppercase() || upper == *display {
            let l = tag.parse::<Locale>().or_else(|_| tag.split('-').next().unwrap_or("und").parse::<Locale>());
            return Ok(Some(Backend::Locale(Box::new(l.unwrap_or(Locale::UNKNOWN)))));
        }
    }
    Ok(None)
}

/// The parser's check of `SET COLLATION name`: the collator exists (INVALID_VALUE_2 `collation` otherwise), and its
/// default strength, which `STRENGTH` replaces.
pub fn check_collation(name: &str) -> Result<i32, DbException> {
    match get_collator(name)? {
        Some(_) => Ok(TERTIARY),
        None => Err(DbException::get_invalid_value("collation", name)),
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<CompareMode>>> = const { RefCell::new(None) };
}

/// Installs the compare mode of the database a command runs on for this thread.
pub fn set_current(mode: &Arc<CompareMode>) {
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        if !c.as_ref().is_some_and(|m| Arc::ptr_eq(m, mode)) {
            *c = Some(mode.clone());
        }
    });
}

/// `compareMode.compareString(a, b, ignoreCase)` under the mode in force on this thread.
pub fn compare_string(a: &str, b: &str, ignore_case: bool) -> Ordering {
    CURRENT.with(|c| match &*c.borrow() {
        Some(m) => m.compare_string(a, b, ignore_case),
        None => {
            if ignore_case {
                jstring::compare_to_ignore_case(a, b)
            } else {
                jstring::compare(a, b)
            }
        }
    })
}

/// `CompareModeDefault.equalsChars` under the mode in force on this thread: the two characters compared as strings
/// by the collator. `None` when no collator is set (`CompareMode.equalsChars` then applies).
pub fn collated_equals_chars(a: char, b: char, ignore_case: bool) -> Option<bool> {
    CURRENT.with(|c| match &*c.borrow() {
        Some(m) if m.backend.is_some() => {
            let (mut x, mut y) = ([0u8; 4], [0u8; 4]);
            Some(m.compare_string(a.encode_utf8(&mut x), b.encode_utf8(&mut y), ignore_case) == Ordering::Equal)
        }
        _ => None,
    })
}
