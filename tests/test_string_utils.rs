//! `TestStringUtils` (H2 2.3.230 `org.h2.test.unit.TestStringUtils`), ported where `org.h2.util.StringUtils` is reached
//! by the database. Upstream calls the static helpers; here each is exercised through the SQL function (or the engine
//! path) that uses it, with upstream's inputs and expected values, and every SQL form was run on
//! tools/h2-2.3.230.jar first (a scratch JDBC probe: 0 differences):
//! `convertHexToBytes` is the `X'..'` literal (odd length 90003, a non-hex character 90004), `convertBytesToHex` is
//! `RAWTOHEX`, `pad` is `LPAD`/`RPAD`, `xml*` are the `XML*` functions (the RSS document also uses
//! `PARSEDATETIME`/`FORMATDATETIME`), `trim` is `TRIM`, and `javaEncode`/`javaDecode` are driven through
//! `util::string_utils` with upstream's seeded random strings (and `STRINGENCODE`/`STRINGDECODE` for one value).
//! `testReplaceAll` is the SQL `REPLACE`, which does not call `StringUtils.replaceAll` (that is the console's and the
//! BNF's); it is kept as the same table of inputs so the two agree. Out of scope (tests/upstream-methods.txt):
//! `parseUInt31`, `arraySplit`/`arrayCombine`, `urlDecode`, `trimSubstring` and `truncateString` have no SQL or
//! embedded-API form.

mod common;

use common::JavaRandom;
use h2database::jdbc::JdbcConnection;
use h2database::util::string_utils::{java_decode, java_encode};

fn connection() -> JdbcConnection {
    JdbcConnection::connect("jdbc:h2:mem:testStringUtils", "", "").unwrap()
}

fn query(conn: &JdbcConnection, sql: &str) -> Result<Option<String>, i32> {
    let mut stat = conn.create_statement();
    match stat.execute_query(sql) {
        Ok(rs) => Ok(rs.get_string(0, 0)),
        Err(e) => Err(e.error_code),
    }
}

fn one(conn: &JdbcConnection, sql: &str) -> String {
    query(conn, sql).unwrap_or_else(|code| panic!("{sql}: error {code}")).unwrap_or_else(|| panic!("{sql}: NULL"))
}

fn lit(s: &str) -> String {
    format!("STRINGDECODE('{}')", s.replace('\\', "\\\\").replace('\n', "\\n").replace('\'', "''"))
}

#[test]
fn test_hex() {
    let conn = connection();
    assert_eq!(one(&conn, "SELECT RAWTOHEX(X'face')"), "face");
    let mut stat = conn.create_statement();
    for hex in ["face", "fAcE", "FaCe"] {
        let rs = stat.execute_query(&format!("SELECT X'{hex}'")).unwrap();
        assert_eq!(rs.get_bytes(0, 0).unwrap(), [0xfa, 0xce], "{hex}");
    }
    assert_eq!(query(&conn, "SELECT X'120'"), Err(90003));
    assert_eq!(query(&conn, "SELECT X'fast'"), Err(90004));
    assert_eq!(query(&conn, "SELECT X'012=abcf'"), Err(90004));
}

#[test]
fn test_pad() {
    let conn = connection();
    assert_eq!(one(&conn, "SELECT LPAD('larger text', 5)"), "large");
    assert_eq!(one(&conn, "SELECT RPAD('larger text', 5)"), "large");
    assert_eq!(one(&conn, "SELECT RPAD('short', 10, '+')"), "short+++++");
    assert_eq!(one(&conn, "SELECT LPAD('short', 10, '+')"), "+++++short");
}

#[test]
fn test_xml() {
    let conn = connection();
    assert_eq!(one(&conn, "SELECT XMLCOMMENT('------abc------')"), "<!-- - - - - - -abc- - - - - - -->\n");
    assert_eq!(one(&conn, "SELECT XMLNODE('test')"), "<test/>\n");
    assert_eq!(
        one(&conn, "SELECT XMLNODE('test', NULL, XMLTEXT(STRINGDECODE('Gr\\u00fcbel')))"),
        "<test>Gr&#xfc;bel</test>\n"
    );
    assert_eq!(one(&conn, "SELECT XMLTEXT('Rand&Blue')"), "Rand&amp;Blue");
    assert_eq!(one(&conn, "SELECT XMLCDATA('<<[[[]]]>>')"), "&lt;&lt;[[[]]]&gt;&gt;");
    let date = "PARSEDATETIME('2001-02-03 04:05:06 GMT', 'yyyy-MM-dd HH:mm:ss z', 'en', 'GMT')";
    let format = format!("FORMATDATETIME({date}, 'EEE, d MMM yyyy HH:mm:ss z', 'en', 'GMT')");
    let sql = format!(
        "SELECT XMLSTARTDOC() || XMLCOMMENT('Test Comment') || XMLNODE('rss', XMLATTR('version', '2.0'), \
         XMLCOMMENT({comment}) || XMLNODE('channel', NULL, \
         XMLNODE('title', NULL, 'H2 Database Engine') \
         || XMLNODE('link', NULL, 'https://h2database.com') \
         || XMLNODE('description', NULL, 'H2 Database Engine') \
         || XMLNODE('language', NULL, 'en-us') \
         || XMLNODE('pubDate', NULL, {format}) \
         || XMLNODE('lastBuildDate', NULL, {format}) \
         || XMLNODE('item', NULL, XMLNODE('title', NULL, 'New Version 0.9.9.9.9') \
           || XMLNODE('link', NULL, 'https://h2database.com') \
           || XMLNODE('description', NULL, XMLCDATA({cdata})))))",
        comment = lit("Test Comment\nZeile2"),
        cdata = lit("\nNew Features\nTest\n"),
    );
    assert_eq!(
        one(&conn, &sql),
        "<?xml version=\"1.0\"?>\n\
         <!-- Test Comment -->\n\
         <rss version=\"2.0\">\n\
         \x20   <!--\n\
         \x20       Test Comment\n\
         \x20       Zeile2\n\
         \x20   -->\n\
         \x20   <channel>\n\
         \x20       <title>H2 Database Engine</title>\n\
         \x20       <link>https://h2database.com</link>\n\
         \x20       <description>H2 Database Engine</description>\n\
         \x20       <language>en-us</language>\n\
         \x20       <pubDate>Sat, 3 Feb 2001 04:05:06 GMT</pubDate>\n\
         \x20       <lastBuildDate>Sat, 3 Feb 2001 04:05:06 GMT</lastBuildDate>\n\
         \x20       <item>\n\
         \x20           <title>New Version 0.9.9.9.9</title>\n\
         \x20           <link>https://h2database.com</link>\n\
         \x20           <description>\n\
         \x20               <![CDATA[\n\
         \x20               New Features\n\
         \x20               Test\n\
         \x20               ]]>\n\
         \x20           </description>\n\
         \x20       </item>\n\
         \x20   </channel>\n\
         </rss>\n"
    );
}

fn random_string(random: &mut JavaRandom) -> Vec<u16> {
    let len = random.next_int(10);
    let mut out = Vec::new();
    for _ in 0..len {
        if random.next_boolean() {
            out.push(random.next_int(0x3000) as u16);
        } else {
            out.push(random.next_int(255) as u16);
        }
    }
    out
}

#[test]
fn test_java_string() {
    let conn = connection();
    let units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    assert_eq!(java_decode(&units("a\"b")).unwrap(), units("a\"b"));
    assert_eq!(one(&conn, "SELECT STRINGDECODE('a\"b')"), "a\"b");
    let mut random = JavaRandom::new(1);
    for _ in 0..1000 {
        let a = random_string(&mut random);
        let mut b = Vec::new();
        java_encode(&a, &mut b, false);
        let c = java_decode(&b).unwrap();
        assert_eq!(a, c);
    }
}

#[test]
fn test_replace_all() {
    let conn = connection();
    for (text, search, replacement, expected) in [
        ("abc def", "abc ", "", "def"),
        ("abc def", "bc de", "", "af"),
        ("abc def", "bc ", "bc ", "abc def"),
        ("abc def", "def", "", "abc "),
        ("abc abc", "abc", "", " "),
        ("abc abc", "abc", "xyz", "xyz xyz"),
        ("abc def", "xyz", "abc", "abc def"),
        ("abcabcabc", "abc", "", ""),
        ("abcabcabc", "aBc", "", "abcabcabc"),
        ("abcabcabc", "", "abc", "abcabcabc"),
    ] {
        assert_eq!(
            one(&conn, &format!("SELECT REPLACE('{text}', '{search}', '{replacement}')")),
            expected,
            "{text}/{search}"
        );
    }
}

#[test]
fn test_trim() {
    let conn = connection();
    for (sql, expected) in [
        ("TRIM(BOTH FROM 'a a')", "a a"),
        ("TRIM(LEADING FROM '  a a  ')", "a a  "),
        ("TRIM(TRAILING FROM '  a a  ')", "  a a"),
        ("TRIM(BOTH FROM '  a a  ')", "a a"),
        ("TRIM(BOTH '' FROM '  a a  ')", "a a"),
        ("TRIM(BOTH 'z' FROM 'zzbbzz')", "bb"),
        ("TRIM(TRAILING 'z' FROM 'zzbbzz')", "zzbb"),
        ("TRIM(LEADING 'z' FROM 'zzbbzz')", "bbzz"),
    ] {
        assert_eq!(one(&conn, &format!("SELECT {sql}")), expected, "{sql}");
    }
}
