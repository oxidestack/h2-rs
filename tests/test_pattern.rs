//! `TestPattern` (H2 2.3.230 `org.h2.test.unit.TestPattern`), ported. Upstream calls `CompareLike.test(pattern, value,
//! '\\')` and compares it with a Java regular expression built from the pattern; here the same comparison goes through
//! SQL (`? LIKE ? ESCAPE '\'`, the expression `CompareLike` implements) against a `fancy_regex` of the same
//! translation. The four fixed cases are upstream's; its 10000 `Math.random()` pairs are drawn from a seeded
//! `java.util.Random` so a failure repeats. `testCompareModeReuse` asserts that `CompareMode.getInstance` returns the
//! same object for equal arguments (an identity of a Java cache): out of scope, see tests/upstream-methods.txt.

mod common;

use common::JavaRandom;
use h2database::jdbc::JdbcConnection;

/// `TestPattern.initPatternRegexp`, anchored as Java's `String.matches` is.
fn pattern_regexp(pattern: &str, escape: char) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut buff = String::from("^(?:");
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == escape {
            assert!(i < chars.len() - 1, "escape can't be last char");
            i += 1;
            buff.push('\\');
            buff.push(chars[i]);
        } else if c == '%' {
            buff.push_str(".*");
        } else if c == '_' {
            buff.push('.');
        } else if c == '\\' {
            buff.push_str("\\\\");
        } else {
            buff.push(c);
        }
        i += 1;
    }
    buff.push_str(")$");
    buff
}

fn check(like: &mut h2database::jdbc::JdbcPreparedStatement, value: &str, pattern: &str) {
    let regexp = fancy_regex::Regex::new(&pattern_regexp(pattern, '\\')).unwrap();
    let expected = regexp.is_match(value).unwrap();
    like.set_string(1, Some(value.to_owned())).unwrap();
    like.set_string(2, Some(pattern.to_owned())).unwrap();
    let rs = like.execute_query().unwrap();
    let actual = rs.get_string(0, 0).unwrap() == "TRUE";
    assert_eq!(actual, expected, "Error: >{value}< LIKE >{pattern}< result={actual} resultReg={expected}");
}

fn random_value(random: &mut JavaRandom) -> String {
    let s: Vec<char> = "AB_%\\".chars().collect();
    let len = (random.next_int(1000) as f64 / 1000.0 * 10.0) as usize;
    (0..len).map(|_| s[random.next_int(s.len() as i32) as usize]).collect()
}

fn random_pattern(random: &mut JavaRandom) -> String {
    let s: Vec<char> = "A%_\\".chars().collect();
    let len = (random.next_int(1000) as f64 / 1000.0 * 4.0) as usize;
    let mut buff = String::new();
    for _ in 0..len {
        let c = s[random.next_int(s.len() as i32) as usize];
        if (c == '_' || c == '%') && random.next_boolean() {
            buff.push('\\');
        } else if c == '\\' {
            buff.push(c);
        }
        buff.push(c);
    }
    buff
}

#[test]
fn test_pattern() {
    let conn = JdbcConnection::connect("jdbc:h2:mem:testPattern", "", "").unwrap();
    let mut like = conn.prepare_statement("SELECT CAST(? AS VARCHAR) LIKE CAST(? AS VARCHAR) ESCAPE '\\'").unwrap();
    check(&mut like, "B", "%_");
    check(&mut like, "A", "A%");
    check(&mut like, "A", "A%%");
    check(&mut like, "A_A", "%\\_%");
    let mut random = JavaRandom::new(1);
    for _ in 0..10000 {
        let pattern = random_pattern(&mut random);
        let value = random_value(&mut random);
        check(&mut like, &value, &pattern);
    }
}
