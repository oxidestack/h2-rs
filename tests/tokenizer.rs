//! `org.h2.command.Tokenizer`, token for token against H2's own (driven reflectively by `tools/H2Tool.java`):
//! every statement of the oracle corpus, plus literals, comments, quoting and errors the corpus does not reach.

mod common;

use common::{corpus_statements, h2_tool, path_str};
use h2database::command::token::{Literal, Token, TokenKind, non_keyword_types};
use h2database::command::tokenizer::{Tokenizer, TokenizerMode};
use h2database::tools::trace_replay::escape;

fn describe(t: &Token) -> String {
    let body = match &t.kind {
        TokenKind::Identifier { name, quoted, .. } => format!("I {quoted} {name}"),
        TokenKind::Keyword(k) => format!("K {k}"),
        TokenKind::KeywordOrIdentifier(k, name) => format!("KI {k} {name}"),
        TokenKind::Literal(Literal::Integer(i)) => format!("INT {i}"),
        TokenKind::Literal(Literal::Bigint(i)) => format!("BIGINT {i}"),
        TokenKind::Literal(Literal::CharacterString { string, .. }) => format!("STR {string}"),
        TokenKind::Literal(Literal::BinaryString(b)) => {
            format!("BIN {}", h2database::mvstore::data_utils::convert_bytes_to_hex(b))
        }
        TokenKind::Literal(Literal::Numeric(s)) => {
            format!("NUMERIC {}", h2database::util::big_decimal::BigDecimal::parse(s).unwrap().to_java_string())
        }
        TokenKind::Literal(Literal::Decfloat(s)) => {
            format!("DECFLOAT {}", h2database::util::big_decimal::BigDecimal::parse(s).unwrap().to_java_string())
        }
        TokenKind::Parameter(i) => format!("P {i}"),
        TokenKind::EndOfInput => "END".to_string(),
    };
    format!("{} {body}", t.start)
}

fn ours(sql: &str) -> String {
    let non_keywords = non_keyword_types(&["VALUE".to_string()]);
    let tokenizer = Tokenizer::new(TokenizerMode::default(), true, false, &non_keywords);
    let mut params = Vec::new();
    let line = match tokenizer.tokenize(sql, false, &mut params) {
        Ok(tokens) => tokens.iter().map(|t| describe(t) + "\t").collect::<String>(),
        Err(e) => format!("E {} {}", e.error_code, e.message()),
    };
    line.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r")
}

fn compare(statements: &[String]) {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("statements.txt");
    let text: String = statements.iter().map(|s| escape(Some(s)) + "\n").collect();
    std::fs::write(&input, text).unwrap();
    let theirs = h2_tool(&["tokens", path_str(&input)]);
    let theirs: Vec<&str> = theirs.lines().collect();
    assert_eq!(theirs.len(), statements.len());
    let mut differing = 0;
    for (sql, t) in statements.iter().zip(theirs) {
        let o = ours(sql);
        if o != t {
            differing += 1;
            if differing <= 5 {
                eprintln!("statement: {sql}\n ours: {o}\n H2:   {t}\n");
            }
        }
    }
    assert_eq!(differing, 0, "{differing} of {} statements tokenize differently", statements.len());
}

#[test]
fn corpus_tokenizes_as_h2_tokenizes_it() {
    let statements = corpus_statements();
    assert_eq!(statements.len(), 3614);
    compare(&statements);
}

#[test]
fn literals_comments_and_errors_tokenize_as_h2() {
    let cases = [
        "SELECT 1, 2147483647, 2147483648, 9223372036854775807, 9223372036854775808, 12L, 0x1F, 0b101, 0o17",
        "SELECT 1.5, .5, 1e3, 1.5E-3, 1_000, 1__0, 1_, 0x, 0xFFFFFFFFFF, 0x1G, 12e, 1.",
        "SELECT 'it''s', 'a' 'b', N'x', X'01 ab', X'0', X'zz', U&'\\0041', U&'!0041' UESCAPE '!', $$dollar$$",
        "SELECT \"Quoted \"\"x\"\"\", `back`, lower_case, Mixed, _rowid_, \"VALUE\", value, Value",
        "SELECT ?, ?, ? FROM T WHERE A = ?",
        "SELECT ?1, ?2, $3",
        "SELECT ?, ?2",
        "SELECT /* a /* nested */ comment */ 1 -- rest\n + 2 // more\n",
        "SELECT a<>b, a!=b, a<=b, a>=b, a||b, a::INT, a := 1, a && b, a !~ b, {fn x}, [1], ??(1??)",
        "SELECT 'unterminated",
        "SELECT \"unterminated",
        "SELECT /* unterminated",
        "SELECT ! FROM T",
        "SELECT a | b",
        "SELECT CURRENT_TIMESTAMP, CURRENT_DATE, current_user, CURRENT_X, LIMIT, MINUS, ILIKE, TOP",
        "SELECT \u{e9}t\u{e9}, '\u{4e2d}', \"\u{1f600}\" FROM t",
        "SELECT 1 FROM DUAL WHERE A IN (1,2) AND NOT EXISTS(SELECT 2)",
    ];
    compare(&cases.iter().map(|s| s.to_string()).collect::<Vec<_>>());
}
