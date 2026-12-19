//! `TestJsonUtils` (H2 2.3.230 `org.h2.test.unit.TestJsonUtils`), ported over `util::json` (the text parser and the
//! targets' outputs: `parse_str`/`parse_bytes`, `to_text` = `JSONStringTarget` and `JSONValueTarget.toString()`,
//! `to_bytes` = `JSONByteArrayTarget`, `item_type` and `has_unique_keys` = the two validation targets). Inputs and
//! expected values are upstream's; the JSON-source behaviours that upstream's byte and string forms differ on were
//! probed on tools/h2-2.3.230.jar. Out of scope (tests/upstream-methods.txt): `testTargetErrorDetection` drives the
//! targets as event consumers (`endObject()` before `startObject()`, ...), which `util::json` does not have: it parses
//! to a tree. In `testSourcesAndTargetsError`, the Java strings that hold a lone surrogate (`"\uD800"`, `"\uDC00"`,
//! `"\uDBFF "`, `"\uDFFF\uD800"` and the one in `"\uDBFF\"`) cannot be a Rust `&str`; their string form (always an
//! error on the jar) is dropped, and `"\uDBFF\"`, upstream's only one with `testBytes`, is run as the bytes
//! `String.getBytes(UTF_8)` makes of it (`"?\"`, an error on the jar).

use h2database::util::json::{ItemType, encode_string_text, item_type_of, parse_bytes, parse_str, to_bytes, to_text};

const UTF8: u8 = 0;
const UTF16BE: u8 = 1;
const UTF16LE: u8 = 2;
const UTF32BE: u8 = 3;
const UTF32LE: u8 = 4;

fn encode(s: &str, charset: u8) -> Vec<u8> {
    match charset {
        UTF8 => s.as_bytes().to_vec(),
        UTF16BE => s.encode_utf16().flat_map(u16::to_be_bytes).collect(),
        UTF16LE => s.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        UTF32BE => s.chars().flat_map(|c| (c as u32).to_be_bytes()).collect(),
        _ => s.chars().flat_map(|c| (c as u32).to_le_bytes()).collect(),
    }
}

fn sources_and_targets(src: &str, expected: &str) {
    sources_and_targets_keys(src, expected, false);
}

fn sources_and_targets_keys(src: &str, expected: &str, has_non_unique_keys: bool) {
    let item_type = match expected.chars().next().unwrap() {
        '[' => ItemType::Array,
        '{' => ItemType::Object,
        _ => ItemType::Scalar,
    };
    let json = parse_str(src).unwrap_or_else(|| panic!("not parsed: {src:?}"));
    // JSONStringTarget, and JSONValueTarget's toString()
    assert_eq!(to_text(&json, false), expected, "{src:?}");
    // JSONByteArrayTarget
    assert_eq!(to_bytes(&json), expected.as_bytes(), "{src:?}");
    // JSONValidationTargetWithoutUniqueKeys
    assert_eq!(json.item_type(), item_type, "{src:?}");
    assert_eq!(item_type_of(&to_bytes(&json)), item_type, "{src:?}");
    // JSONValidationTargetWithUniqueKeys
    assert_eq!(json.has_unique_keys(), !has_non_unique_keys, "{src:?}");
    for charset in [UTF8, UTF16BE, UTF16LE, UTF32BE, UTF32LE] {
        let json =
            parse_bytes(&encode(src, charset)).unwrap_or_else(|| panic!("charset {charset}: not parsed: {src:?}"));
        assert_eq!(to_text(&json, false), expected, "charset {charset}: {src:?}");
    }
}

fn error(src: &str) {
    assert!(parse_str(src).is_none(), "{src:?} was accepted as a string");
    assert!(parse_bytes(src.as_bytes()).is_none(), "{src:?} was accepted as bytes");
}

#[test]
fn test_sources_and_targets() {
    sources_and_targets("1", "1");
    sources_and_targets("\u{FEFF}0", "0");
    sources_and_targets("\u{FEFF}-1", "-1");
    sources_and_targets("null", "null");
    sources_and_targets("true", "true");
    sources_and_targets("false", "false");
    sources_and_targets("1.2", "1.2");
    sources_and_targets("1.2e+1", "12");
    sources_and_targets("10000.0", "10000.0");
    sources_and_targets("\t\r\n 1.2E-1 ", "0.12");
    sources_and_targets("9.99e99", "9.99E99");
    sources_and_targets("\"\"", "\"\"");
    sources_and_targets("\"\\b\\f\\t\\r\\n\\\"\\/\\\\\\u0019\\u0020\"", "\"\\b\\f\\t\\r\\n\\\"/\\\\\\u0019 \"");
    sources_and_targets("{ }", "{}");
    sources_and_targets("{\"a\" : 1}", "{\"a\":1}");
    sources_and_targets("{\"a\" : 1, \"b\":[], \"c\":{}}", "{\"a\":1,\"b\":[],\"c\":{}}");
    sources_and_targets("{\"a\" : 1, \"b\":[1,null, true,false,{}]}", "{\"a\":1,\"b\":[1,null,true,false,{}]}");
    sources_and_targets(
        "{\"1\" : [[[[[[[[[[11.1e-100]]]], null]]], {\n\r}]]]}",
        "{\"1\":[[[[[[[[[[1.11E-99]]]],null]]],{}]]]}",
    );
    sources_and_targets_keys("{\"b\":false,\"a\":1,\"a\":null}", "{\"b\":false,\"a\":1,\"a\":null}", true);
    sources_and_targets_keys("[[{\"b\":false,\"a\":1,\"a\":null}]]", "[[{\"b\":false,\"a\":1,\"a\":null}]]", true);
    sources_and_targets("\"\u{10000}\u{10FFFF}\"", "\"\u{10000}\u{10FFFF}\"");
    // "\uD800\uDFFF" is U+103FF
    sources_and_targets("\"\u{103FF}\"", "\"\u{103FF}\"");
    sources_and_targets("\"\\uD800\\uDFFF\"", "\"\u{103FF}\"");
    sources_and_targets("\"\u{0700}\"", "\"\u{0700}\"");
    sources_and_targets("\"\\u0700\"", "\"\u{0700}\"");
    let mut s = String::from("\"");
    for cp in 0x80..0xD800u32 {
        s.push(char::from_u32(cp).unwrap());
    }
    for cp in 0xE000..0xFFFEu32 {
        s.push(char::from_u32(cp).unwrap());
    }
    for cp in 0xFFFF..=0x10FFFFu32 {
        s.push(char::from_u32(cp).unwrap());
    }
    s.push('"');
    sources_and_targets(&s, &s);
    for src in [
        "",
        "\"",
        "\"\\u",
        "\u{0080}",
        ".1",
        "1.",
        "1.1e",
        "1.1e+",
        "1.1e-",
        "\u{8}1",
        "\"\\u",
        "\"\\u0",
        "\"\\u00",
        "\"\\u000",
        "\"\\u0000",
        "{,}",
        "{,,}",
        "{}}",
        "{\"a\":\"\":\"\"}",
        "[]]",
        "\"\\uZZZZ\"",
        "\"\\x\"",
        "\"\\",
        "[1,",
        "[1,,2]",
        "[1,]",
        "{\"a\":1,]",
        "[1 2]",
        "{\"a\"-1}",
        "[1;2]",
        "{\"a\":1,b:2}",
        "{\"a\":1;\"b\":2}",
        "fals",
        "falsE",
        "False",
        "nul",
        "nulL",
        "Null",
        "tru",
        "truE",
        "True",
        "\"\\uD800\"",
        "\"\\uDC00\"",
        "\"\\uDBFF \"",
        "\"\\uDBFF\\\"",
        "\"\\uDFFF\\uD800\"",
    ] {
        error(src);
    }
    // "\uDBFF\"" with a lone surrogate: String.getBytes(UTF_8) turns the surrogate into '?'
    assert!(parse_bytes(b"\"?\\\"").is_none());
}

#[test]
fn test_utf_error() {
    for bytes in [
        // 2 bytes
        &[b'"', 0xc2, 0xc0, b'"'][..],
        &[b'"', 0xc1, 0xbf, b'"'],
        &[b'"', 0xc2],
        // 3 bytes
        &[b'"', 0xe1, 0xc0, 0x80, b'"'],
        &[b'"', 0xe1, 0x80, 0xc0, b'"'],
        &[b'"', 0xe0, 0x9f, 0xbf, b'"'],
        &[b'"', 0xe1, 0x80],
        // 4 bytes
        &[b'"', 0xf1, 0xc0, 0x80, 0x80, b'"'],
        &[b'"', 0xf1, 0x80, 0xc0, 0x80, b'"'],
        &[b'"', 0xf1, 0x80, 0x80, 0xc0, b'"'],
        &[b'"', 0xf0, 0x8f, 0xbf, 0xbf, b'"'],
        &[b'"', 0xf4, 0x90, 0x80, 0x80, b'"'],
        &[b'"', 0xf1, 0x80, 0x80],
    ] {
        assert!(parse_bytes(bytes).is_none(), "{bytes:02x?}");
    }
}

#[test]
fn test_long_nesting() {
    // the parser and the writer must not run out of stack at 4096 levels
    let half_level = 2048;
    let mut string = String::new();
    for _ in 0..half_level {
        string.push_str("{\"a\":[");
    }
    for _ in 0..half_level {
        string.push_str("]}");
    }
    let json = parse_str(&string).unwrap();
    assert_eq!(to_text(&json, false), string);
    // JSONBytesSource.normalize
    let bytes = string.as_bytes();
    assert_eq!(to_bytes(&parse_bytes(bytes).unwrap()), bytes);
}

#[test]
fn test_encode_string() {
    let source = "abc \"\u{1}\u{7f}\u{80}\u{1000}\u{abcd}\n'\t";
    let expected = "\"abc \\\"\\u0001\u{7f}\u{80}\u{1000}\u{abcd}\\n'\\t\"";
    let expected_printable = "\"abc \\\"\\u0001\u{7f}\\u0080\\u1000\\uabcd\\n\\u0027\\t\"";
    let mut out = String::new();
    encode_string_text(&mut out, source, false);
    assert_eq!(out, expected);
    let mut out = String::new();
    encode_string_text(&mut out, source, true);
    assert_eq!(out, expected_printable);
}
