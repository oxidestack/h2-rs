//! `ConvertTraceFile` and the `StringUtils` parts it uses, checked against the real H2 on the oracle's trace
//! (`tests/fixtures/oracle-trace`, Keycloak 26.5.3 `start-dev` at `TRACE_LEVEL_FILE=3`, see
//! `tools/capture-trace.sh`), and the statement corpus that trace pins for the SQL engine.

mod common;

use std::collections::BTreeMap;
use std::io::Read;
use std::process::Command;

use common::{JavaRandom, h2_jar, root};
use h2database::tools::convert_trace_file::{Converted, convert};
use h2database::util::string_utils::{java_decode, java_encode};

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn oracle_trace() -> Vec<u8> {
    corpus_trace("oracle-trace")
}

fn corpus_trace(corpus: &str) -> Vec<u8> {
    let gz = std::fs::File::open(root().join(format!("tests/fixtures/{corpus}/keycloakdb.trace.db.gz"))).unwrap();
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(gz).read_to_end(&mut out).unwrap();
    out
}

/// `TestStringUtils.testJavaString`.
#[test]
fn test_java_string() {
    assert_eq!(java_decode(&utf16("a\"b")).unwrap(), utf16("a\"b"));
    let mut random = JavaRandom::new(1);
    for _ in 0..1000 {
        let len = random.next_int(10);
        let mut a = Vec::new();
        for _ in 0..len {
            if random.next_boolean() {
                a.push(random.next_int(0x3000) as u16);
            } else {
                a.push(random.next_int(255) as u16);
            }
        }
        let mut b = Vec::new();
        java_encode(&a, &mut b, false);
        assert_eq!(java_decode(&b).unwrap(), a);
    }
}

#[test]
fn java_decode_errors_as_h2() {
    let e = java_decode(&utf16("abc\\")).unwrap_err();
    // H2 2.3.230 prints `String format error: "abc[*]\\" [90095-230]` (parameters quoted, backslashes doubled)
    assert_eq!(e.message(), "String format error: \"abc[*]\\\\\" [90095-230]");
    let e = java_decode(&utf16("a\\q")).unwrap_err();
    assert_eq!(e.message(), "String format error: \"a\\\\[*]q\" [90095-230]");
    assert_eq!(java_decode(&utf16("\\101\\u00e9\\t")).unwrap(), utf16("A\u{e9}\t"));
}

/// The real `org.h2.tools.ConvertTraceFile` over the same trace.
fn h2_convert(trace: &[u8]) -> (String, String) {
    let dir = tempfile::tempdir().unwrap();
    let trace_file = dir.path().join("keycloakdb.trace.db");
    std::fs::write(&trace_file, trace).unwrap();
    let out = Command::new("java")
        .arg("-cp")
        .arg(h2_jar())
        .arg("org.h2.tools.ConvertTraceFile")
        .arg("-traceFile")
        .arg(&trace_file)
        .arg("-javaClass")
        .arg(dir.path().join("Test"))
        .arg("-script")
        .arg(dir.path().join("test.sql"))
        .output()
        .expect("java must be on PATH");
    assert!(out.status.success(), "ConvertTraceFile failed: {}", String::from_utf8_lossy(&out.stderr));
    (
        std::fs::read_to_string(dir.path().join("Test.java")).unwrap(),
        std::fs::read_to_string(dir.path().join("test.sql")).unwrap(),
    )
}

#[test]
fn oracle_trace_converts_as_h2_converts_it() {
    let trace = oracle_trace();
    let ours = convert(&trace, "/some/dir/Test").unwrap();
    let (java, script) = h2_convert(&trace);
    assert_eq!(ours.java, java, "Java program differs");
    assert_eq!(ours.script.len(), script.len(), "script length differs");
    assert!(ours.script == script, "script differs");
}

#[test]
fn small_trace_with_parameters_converts_as_h2_converts_it() {
    let trace = "2026-10-02 10:46:44.348560Z jdbc[3]: \n\
        /*SQL */SET NON_KEYWORDS VALUE;\n\
        /*SQL l:27 #:1 t:5*/SELECT * FROM T WHERE A = ? {1: 'x\\u00e9\\n'};\n\
        /*SQL l:27 #:2 t:7*/SELECT * FROM T WHERE A = ? {1: 'y'};\n\
        /*SQL #:3*/DELETE FROM \\\"T\\\";\r\n\
        /**/conn0.setAutoCommit(true);\n";
    let ours = convert(trace.as_bytes(), "Test").unwrap();
    let (java, script) = h2_convert(trace.as_bytes());
    assert_eq!(ours.java, java);
    assert_eq!(ours.script, script);
    assert_eq!(ours.stats.len(), 3);
    assert_eq!(ours.stats[0].sql_string(), "SELECT * FROM T WHERE A = ?;");
    assert_eq!(ours.stats[0].execute_count, 2);
    assert_eq!(ours.stats[0].result_count, 3);
}

/// What the corpus asks of the SQL engine, in a form small enough to review and pin: distinct statements per
/// kind, execution counts, and the errors H2 raised (the SQL engine must raise the same ones).
fn corpus_summary(corpus: &str, converted: &Converted, trace: &[u8]) -> String {
    let mut kinds: BTreeMap<String, (usize, i64)> = BTreeMap::new();
    for stat in &converted.stats {
        let sql = stat.sql_string();
        let words: Vec<String> = sql
            .split(|c: char| c.is_whitespace() || c == '(' || c == ';')
            .filter(|w| !w.is_empty())
            .take(2)
            .map(|w| w.to_ascii_uppercase())
            .collect();
        let kind = match words.first().map(String::as_str) {
            Some("SET" | "ALTER" | "CREATE" | "DROP" | "SHOW") => words.join(" "),
            Some(w) => w.to_string(),
            None => String::from("<empty>"),
        };
        let e = kinds.entry(kind).or_default();
        e.0 += 1;
        e.1 += stat.execute_count as i64;
    }
    let text = String::from_utf8_lossy(trace);
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if line.starts_with("org.h2.jdbc.Jdbc") && line.contains("Exception: ") {
            let mut msg = line.to_string();
            // the SQL statement follows on the next lines up to the "[code-230]" suffix
            if msg.ends_with("SQL statement:") {
                for next in lines.by_ref() {
                    msg.push(' ');
                    msg.push_str(next);
                    if next.ends_with("-230]") {
                        break;
                    }
                }
            }
            *errors.entry(msg).or_default() += 1;
        }
    }
    let total: i64 = converted.stats.iter().map(|s| s.execute_count as i64).sum();
    let mut out = String::new();
    out.push_str(&format!(
        "# Statement corpus of tests/fixtures/{corpus} (generated by tests/convert_trace_file.rs)\n"
    ));
    out.push_str(&format!("statements traced: {}\n", converted.statements.len()));
    out.push_str(&format!("statements with statistics: {total}\n"));
    out.push_str(&format!("distinct statements: {}\n", converted.stats.len()));
    out.push_str("\n# kind: distinct / executions\n");
    for (k, (d, n)) in &kinds {
        out.push_str(&format!("{k}: {d} / {n}\n"));
    }
    out.push_str("\n# errors raised by H2: count, message\n");
    for (m, n) in &errors {
        out.push_str(&format!("{n} {m}\n"));
    }
    out
}

fn corpus_is_pinned(corpus: &str) {
    let trace = corpus_trace(corpus);
    let converted = convert(&trace, "Test").unwrap();
    let summary = corpus_summary(corpus, &converted, &trace);
    let path = root().join(format!("tests/fixtures/{corpus}/corpus-summary.txt"));
    if std::env::var_os("H2RS_BLESS").is_some() {
        std::fs::write(&path, &summary).unwrap();
    }
    let pinned = std::fs::read_to_string(&path).expect("corpus-summary.txt missing: run once with H2RS_BLESS=1");
    assert_eq!(summary, pinned, "the oracle corpus changed: review, then re-pin with H2RS_BLESS=1");
}

#[test]
fn oracle_corpus_is_pinned() {
    corpus_is_pinned("oracle-trace");
}

#[test]
fn groups_corpus_is_pinned() {
    corpus_is_pinned("oracle-trace-groups");
}

#[test]
fn authz_corpus_is_pinned() {
    corpus_is_pinned("oracle-trace-authz");
}

#[test]
fn ldap_corpus_is_pinned() {
    corpus_is_pinned("oracle-trace-ldap");
}

#[test]
fn import_export_corpus_is_pinned() {
    corpus_is_pinned("oracle-trace-import-export");
}

#[test]
fn saml_broker_corpus_is_pinned() {
    corpus_is_pinned("oracle-trace-saml-broker");
}
