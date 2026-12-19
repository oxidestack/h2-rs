//! `org.h2.engine.DbSettings` (with `SettingsBase`): the database settings a JDBC URL may carry when it opens the
//! database (`jdbc:h2:mem:x;DATABASE_TO_UPPER=FALSE`). They are read once, from the URL of the connection that opens
//! the database (`ConnectionInfo.getDbSettings`); later connections' values are ignored (`Engine.openSession` skips
//! every key of `DbSettings.DEFAULT` instead of issuing a `SET`).

use std::collections::BTreeMap;

use crate::message::{self, DbException};

type R<T> = Result<T, DbException>;

/// The keys of `DbSettings.DEFAULT` (every key its constructor reads), sorted.
pub const KEYS: [&str; 31] = [
    "ANALYZE_AUTO",
    "ANALYZE_SAMPLE",
    "AUTO_COMPACT_FILL_RATE",
    "CASE_INSENSITIVE_IDENTIFIERS",
    "COMPRESS",
    "DATABASE_TO_LOWER",
    "DATABASE_TO_UPPER",
    "DEFAULT_CONNECTION",
    "DEFAULT_ESCAPE",
    "DEFAULT_TABLE_ENGINE",
    "DEFRAG_ALWAYS",
    "DROP_RESTRICT",
    "ESTIMATED_FUNCTION_TABLE_ROWS",
    "IGNORE_CATALOGS",
    "LOB_TIMEOUT",
    "MAX_COMPACT_TIME",
    "MAX_QUERY_TIMEOUT",
    "MV_STORE",
    "OPTIMIZE_DISTINCT",
    "OPTIMIZE_EVALUATABLE_SUBQUERIES",
    "OPTIMIZE_INSERT_FROM_SELECT",
    "OPTIMIZE_IN_LIST",
    "OPTIMIZE_IN_SELECT",
    "OPTIMIZE_OR",
    "OPTIMIZE_SIMPLE_SINGLE_ROW_SUBQUERIES",
    "OPTIMIZE_TWO_EQUALS",
    "QUERY_CACHE_SIZE",
    "RECOMPILE_ALWAYS",
    "REUSE_SPACE",
    "SHARE_LINKED_CONNECTIONS",
    "ZERO_BASED_ENUMS",
];

/// Whether `key` is a key of `DbSettings.DEFAULT`: `Engine.openSession` issues no `SET` for it.
pub fn is_db_setting(key: &str) -> bool {
    KEYS.contains(&key)
}

/// `ConnectionInfo.isKnownSetting` for the database setting keys: `IGNORE_CATALOGS` is also a `SET` type, so the
/// URL's value goes to `Database.ignoreCatalogs` and not into the settings map.
fn is_known_setting(key: &str) -> bool {
    key == "IGNORE_CATALOGS"
}

/// The settings of one database.
#[derive(Clone, Debug)]
pub struct DbSettings {
    /// `SettingsBase.settings`: every key with the value the URL gave (as written) or its default, as
    /// `getSortedSettings` lists them (`null` for `DEFAULT_TABLE_ENGINE` unset).
    pub map: BTreeMap<String, Option<String>>,
    pub database_to_lower: bool,
    pub database_to_upper: bool,
    pub case_insensitive_identifiers: bool,
    pub default_escape: String,
    pub drop_restrict: bool,
    pub max_query_timeout: i32,
    pub query_cache_size: i32,
    pub default_table_engine: Option<String>,
    pub ignore_catalogs: bool,
    /// `ACCESS_MODE_DATA=r` (`Database.readOnly`): the database opens read only.
    pub read_only: bool,
    pub zero_based_enums: bool,
}

impl Default for DbSettings {
    /// `DbSettings.DEFAULT`.
    fn default() -> Self {
        Self::new(&[]).expect("default settings")
    }
}

impl DbSettings {
    /// `ConnectionInfo.getDbSettings()`: the URL settings that are database settings (and not `SET` types), then
    /// `new DbSettings(map)`.
    pub fn from_url(settings: &[(String, String)]) -> R<Self> {
        let s: Vec<(String, String)> = settings
            .iter()
            .filter(|(k, _)| is_db_setting(k) && !is_known_setting(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        Self::new(&s)
    }

    /// `new DbSettings(s)`: each field's `SettingsBase.get(key, default)` in declaration order (which also puts the
    /// default into the map), then the `DATABASE_TO_LOWER` / `DATABASE_TO_UPPER` reconciliation.
    fn new(given: &[(String, String)]) -> R<Self> {
        let mut map: BTreeMap<String, Option<String>> =
            given.iter().map(|(k, v)| (k.clone(), Some(v.clone()))).collect();
        let int = |map: &mut BTreeMap<String, Option<String>>, key: &str, default: i32| -> R<i32> {
            let v = get_str(map, key, Some(&default.to_string())).unwrap_or_default();
            integer_decode(&v)
                .ok_or_else(|| DbException::get(message::DATA_CONVERSION_ERROR_1, &[&format!("key:{key} value:{v}")]))
        };
        // the field initializers, in DbSettings.java's order (a malformed value fails at the first one read)
        let mut out = DbSettings {
            map: BTreeMap::new(),
            database_to_lower: false,
            database_to_upper: true,
            case_insensitive_identifiers: false,
            default_escape: "\\".to_string(),
            drop_restrict: true,
            max_query_timeout: 0,
            query_cache_size: 8,
            default_table_engine: None,
            ignore_catalogs: false,
            read_only: false,
            zero_based_enums: false,
        };
        int(&mut map, "ANALYZE_AUTO", 2000)?;
        int(&mut map, "ANALYZE_SAMPLE", 10_000)?;
        int(&mut map, "AUTO_COMPACT_FILL_RATE", 90)?;
        out.case_insensitive_identifiers = get_bool(&mut map, "CASE_INSENSITIVE_IDENTIFIERS", false)?;
        get_bool(&mut map, "DEFAULT_CONNECTION", false)?;
        out.default_escape = get_str(&mut map, "DEFAULT_ESCAPE", Some("\\")).unwrap_or_default();
        get_bool(&mut map, "DEFRAG_ALWAYS", false)?;
        out.drop_restrict = get_bool(&mut map, "DROP_RESTRICT", true)?;
        int(&mut map, "ESTIMATED_FUNCTION_TABLE_ROWS", 1000)?;
        int(&mut map, "LOB_TIMEOUT", 300_000)?;
        int(&mut map, "MAX_COMPACT_TIME", 200)?;
        out.max_query_timeout = int(&mut map, "MAX_QUERY_TIMEOUT", 0)?;
        get_bool(&mut map, "OPTIMIZE_DISTINCT", true)?;
        get_bool(&mut map, "OPTIMIZE_EVALUATABLE_SUBQUERIES", true)?;
        get_bool(&mut map, "OPTIMIZE_INSERT_FROM_SELECT", true)?;
        get_bool(&mut map, "OPTIMIZE_IN_LIST", true)?;
        get_bool(&mut map, "OPTIMIZE_IN_SELECT", true)?;
        get_bool(&mut map, "OPTIMIZE_OR", true)?;
        get_bool(&mut map, "OPTIMIZE_TWO_EQUALS", true)?;
        get_bool(&mut map, "OPTIMIZE_SIMPLE_SINGLE_ROW_SUBQUERIES", true)?;
        out.query_cache_size = int(&mut map, "QUERY_CACHE_SIZE", 8)?;
        get_bool(&mut map, "RECOMPILE_ALWAYS", false)?;
        get_bool(&mut map, "REUSE_SPACE", true)?;
        get_bool(&mut map, "SHARE_LINKED_CONNECTIONS", true)?;
        out.default_table_engine = get_str(&mut map, "DEFAULT_TABLE_ENGINE", None);
        get_bool(&mut map, "MV_STORE", true)?;
        get_bool(&mut map, "COMPRESS", false)?;
        out.ignore_catalogs = get_bool(&mut map, "IGNORE_CATALOGS", false)?;
        out.zero_based_enums = get_bool(&mut map, "ZERO_BASED_ENUMS", false)?;
        // the constructor body
        let lower = get_bool(&mut map, "DATABASE_TO_LOWER", false)?;
        let upper_set = given.iter().any(|(k, _)| k == "DATABASE_TO_UPPER");
        let mut upper = get_bool(&mut map, "DATABASE_TO_UPPER", true)?;
        if lower && upper {
            if upper_set {
                return Err(DbException::get(
                    message::UNSUPPORTED_SETTING_COMBINATION,
                    &["DATABASE_TO_LOWER & DATABASE_TO_UPPER"],
                ));
            }
            upper = false;
        }
        out.database_to_lower = lower;
        out.database_to_upper = upper;
        map.insert("DATABASE_TO_LOWER".into(), Some(lower.to_string()));
        map.insert("DATABASE_TO_UPPER".into(), Some(upper.to_string()));
        out.map = map;
        Ok(out)
    }

    /// `Database.sysIdentifier(upperName)`: a system object's name (`PUBLIC`, `INFORMATION_SCHEMA`, ...) in the
    /// case unquoted identifiers are converted to.
    pub fn sys_identifier(&self, upper_name: &str) -> String {
        if self.database_to_lower {
            crate::util::string_utils::to_lower_english(upper_name)
        } else {
            upper_name.to_string()
        }
    }

    /// The drop action of DROP TABLE / VIEW / SCHEMA / DOMAIN and ALTER TABLE DROP CONSTRAINT without CASCADE or
    /// RESTRICT (`DROP_RESTRICT`).
    pub fn default_drop_action(&self) -> crate::command::ast::ConstraintAction {
        if self.drop_restrict {
            crate::command::ast::ConstraintAction::Restrict
        } else {
            crate::command::ast::ConstraintAction::Cascade
        }
    }

    /// `Database.equalsIdentifiers(a, b)`.
    pub fn equals_identifiers(&self, a: &str, b: &str) -> bool {
        a == b || self.case_insensitive_identifiers && java_equals_ignore_case(a, b)
    }
}

/// The settings that expressions read while they evaluate (`CompareLike.defaultEscape`, `zeroBasedEnums()` of the
/// session's `CastDataProvider`), for the database whose command runs on this thread.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Current {
    /// `CompareLike.getEscapeChar(defaultEscape)`: the first character, none for an empty setting.
    pub default_escape: Option<char>,
    pub zero_based_enums: bool,
    pub case_insensitive_identifiers: bool,
    pub database_to_lower: bool,
}

thread_local! {
    static CURRENT: std::cell::Cell<Current> =
        const { std::cell::Cell::new(Current {
            default_escape: Some('\\'),
            zero_based_enums: false,
            case_insensitive_identifiers: false,
            database_to_lower: false,
        }) };
}

/// Installs the settings of the database a command runs on for this thread.
pub fn set_current(settings: &DbSettings) {
    CURRENT.with(|c| {
        c.set(Current {
            default_escape: settings.default_escape.chars().next(),
            zero_based_enums: settings.zero_based_enums,
            case_insensitive_identifiers: settings.case_insensitive_identifiers,
            database_to_lower: settings.database_to_lower,
        })
    });
}

/// `Database.sysIdentifier(upperName)` under the settings [`set_current`] installed (`MetaTable.identifier` too).
pub fn sys(upper_name: &str) -> String {
    if current().database_to_lower {
        crate::util::string_utils::to_lower_english(upper_name)
    } else {
        upper_name.to_string()
    }
}

/// A lookup by object name in a map of names (`Database.newStringMap()`): under `CASE_INSENSITIVE_IDENTIFIERS` a
/// `CaseInsensitiveMap`, whose keys compare by `StringUtils.toUpperEnglish`.
pub fn name_get<'a, V>(map: &'a std::collections::BTreeMap<String, V>, name: &str) -> Option<&'a V> {
    map.get(name).or_else(|| {
        if !current().case_insensitive_identifiers {
            return None;
        }
        let upper = crate::util::string_utils::to_upper_english(name);
        map.iter().find(|(k, _)| crate::util::string_utils::to_upper_english(k) == upper).map(|(_, v)| v)
    })
}

/// `Database.equalsIdentifiers(a, b)` under the settings [`set_current`] installed.
pub fn names_equal(a: &str, b: &str) -> bool {
    a == b
        || current().case_insensitive_identifiers
            && crate::util::string_utils::to_upper_english(a) == crate::util::string_utils::to_upper_english(b)
}

/// The settings [`set_current`] installed.
pub fn current() -> Current {
    CURRENT.with(|c| c.get())
}

/// `SettingsBase.get(key, boolean)` (`Utils.parseBoolean(s, defaultValue, true)`).
fn get_bool(map: &mut BTreeMap<String, Option<String>>, key: &str, default: bool) -> R<bool> {
    let v = map.entry(key.to_string()).or_insert_with(|| Some(default.to_string())).clone().unwrap_or_default();
    parse_boolean(&v)
        .ok_or_else(|| DbException::get(message::DATA_CONVERSION_ERROR_1, &[&format!("key:{key} value:{v}")]))
}

/// `SettingsBase.get(key, String)`.
fn get_str(map: &mut BTreeMap<String, Option<String>>, key: &str, default: Option<&str>) -> Option<String> {
    map.entry(key.to_string()).or_insert_with(|| default.map(str::to_string)).clone()
}

/// `Utils.parseBoolean(value, defaultValue, true)`: `None` where Java throws.
pub fn parse_boolean(value: &str) -> Option<bool> {
    match value.len() {
        1 => {
            if value == "1" || value.eq_ignore_ascii_case("t") || value.eq_ignore_ascii_case("y") {
                return Some(true);
            }
            if value == "0" || value.eq_ignore_ascii_case("f") || value.eq_ignore_ascii_case("n") {
                return Some(false);
            }
        }
        2 if value.eq_ignore_ascii_case("no") => return Some(false),
        3 if value.eq_ignore_ascii_case("yes") => return Some(true),
        4 if value.eq_ignore_ascii_case("true") => return Some(true),
        5 if value.eq_ignore_ascii_case("false") => return Some(false),
        _ => {}
    }
    None
}

/// `Integer.decode`: an optional sign, then decimal, `0x` / `0X` / `#` hexadecimal or `0` octal digits.
pub fn integer_decode(s: &str) -> Option<i32> {
    let (neg, rest) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (radix, digits) = if let Some(h) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        (16, h)
    } else if let Some(h) = rest.strip_prefix('#') {
        (16, h)
    } else if rest.len() > 1 && rest.starts_with('0') {
        (8, &rest[1..])
    } else {
        (10, rest)
    };
    if digits.is_empty() || digits.starts_with(['-', '+']) {
        return None;
    }
    let v = i64::from_str_radix(digits, radix).ok()?;
    i32::try_from(if neg { -v } else { v }).ok()
}

/// `String.equalsIgnoreCase`: char by char, equal after `toUpperCase` or after `toLowerCase` of both.
pub fn java_equals_ignore_case(a: &str, b: &str) -> bool {
    let (a, b): (Vec<u16>, Vec<u16>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
    a.len() == b.len()
        && a.iter().zip(&b).all(|(&x, &y)| {
            if x == y {
                return true;
            }
            let (cx, cy) = (char::from_u32(x as u32), char::from_u32(y as u32));
            match (cx, cy) {
                (Some(cx), Some(cy)) => {
                    let (ux, uy) = (single_upper(cx), single_upper(cy));
                    ux == uy || single_lower(ux) == single_lower(uy)
                }
                _ => false,
            }
        })
}

fn single_upper(c: char) -> char {
    let mut u = c.to_uppercase();
    match (u.next(), u.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

fn single_lower(c: char) -> char {
    let mut u = c.to_lowercase();
    match (u.next(), u.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(s: &[(&str, &str)]) -> Vec<(String, String)> {
        s.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn defaults_and_the_case_settings() {
        let d = DbSettings::default();
        assert!(d.database_to_upper && !d.database_to_lower && d.drop_restrict);
        assert_eq!(d.map.len(), 31);
        assert_eq!(d.map["DEFAULT_TABLE_ENGINE"], None);
        let l = DbSettings::from_url(&kv(&[("DATABASE_TO_LOWER", "TRUE")])).unwrap();
        assert!(l.database_to_lower && !l.database_to_upper);
        assert_eq!(l.map["DATABASE_TO_UPPER"].as_deref(), Some("false"));
        let e = DbSettings::from_url(&kv(&[("DATABASE_TO_LOWER", "TRUE"), ("DATABASE_TO_UPPER", "TRUE")]));
        assert_eq!(e.unwrap_err().error_code, message::UNSUPPORTED_SETTING_COMBINATION);
        let e = DbSettings::from_url(&kv(&[("DROP_RESTRICT", "maybe")])).unwrap_err();
        assert_eq!(e.error_code, message::DATA_CONVERSION_ERROR_1);
        let h = DbSettings::from_url(&kv(&[("MAX_QUERY_TIMEOUT", "0x10"), ("IGNORE_CATALOGS", "TRUE")])).unwrap();
        assert_eq!(h.max_query_timeout, 16);
        assert!(!h.ignore_catalogs);
        assert_eq!(h.map["MAX_QUERY_TIMEOUT"].as_deref(), Some("0x10"));
    }
}
