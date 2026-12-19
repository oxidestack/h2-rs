//! `TestKeywords` (H2 2.3.230 `org.h2.test.unit.TestKeywords`), ported. Upstream finds the words of H2's parser by
//! scanning its byte code (ASM) and classifies each as a keyword, a context-sensitive keyword or an identifier; that
//! classification and the reserved-word lists are H2's own data and come from tests/fixtures/test-keywords/ (dumped
//! from the real classes, see its README). The three methods then run unchanged in structure against h2-rs: every word
//! as a table and column name through the 15 statement shapes of `testParser` in the REGULAR and STRICT modes,
//! `INFORMATION_SCHEMA` names against the reserved words, and `DatabaseMetaData.getSQLKeywords` in three configurations.

use std::collections::{BTreeMap, BTreeSet};

use h2database::jdbc::JdbcConnection;

#[derive(Clone, Copy, PartialEq, Debug)]
enum TokenType {
    Identifier,
    Keyword,
    ContextSensitiveKeyword,
}

fn words(file: &str) -> BTreeSet<String> {
    let path = format!("{}/tests/fixtures/test-keywords/{file}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).unwrap().lines().map(str::to_owned).collect()
}

fn tokens() -> BTreeMap<String, TokenType> {
    words("tokens.txt")
        .into_iter()
        .map(|line| {
            let (word, ty) = line.split_once(' ').unwrap();
            let ty = match ty {
                "IDENTIFIER" => TokenType::Identifier,
                "KEYWORD" => TokenType::Keyword,
                "CONTEXT_SENSITIVE_KEYWORD" => TokenType::ContextSensitiveKeyword,
                other => panic!("{other}"),
            };
            (word.to_owned(), ty)
        })
        .collect()
}

fn run(conn: &JdbcConnection, sql: &str) -> Result<(), String> {
    conn.create_statement().execute(sql).map(|_| ()).map_err(|e| format!("{sql}: {}", e.message()))
}

fn query_one(conn: &JdbcConnection, sql: &str) -> Result<(String, String), String> {
    let mut stat = conn.create_statement();
    let rs = stat.execute_query(sql).map_err(|e| format!("{sql}: {}", e.message()))?;
    if rs.row_count() != 1 {
        return Err(format!("{sql}: {} rows", rs.row_count()));
    }
    Ok((rs.columns()[0].0.clone(), rs.get_string(0, 0).unwrap_or_default()))
}

fn expect(conn: &JdbcConnection, sql: &str, expected: &str) -> Result<(String, String), String> {
    let (label, value) = query_one(conn, sql)?;
    if value != expected {
        return Err(format!("{sql}: {value}, expected {expected}"));
    }
    Ok((label, value))
}

/// The statements `testParser` runs for the word `s` once `CREATE TABLE s(s INT)` and its insert worked; the first
/// failure is `exception2`.
fn second_stage(conn: &JdbcConnection, s: &str) -> Result<(), String> {
    expect(conn, &format!("SELECT {s} FROM {s}"), "10")?;
    let (label, _) = expect(conn, &format!("SELECT SUM({s}) {s} FROM {s} {s}"), "10")?;
    if label != s {
        return Err(format!("label {label}"));
    }
    expect(conn, &format!("SELECT CASE {s} WHEN 10 THEN 1 END FROM {s}"), "1")?;
    run(conn, &format!("DROP TABLE {s}"))?;
    run(conn, &format!("CREATE TABLE TEST({s} VARCHAR) AS VALUES '-'"))?;
    let (_, trimmed) = query_one(conn, &format!("SELECT TRIM({s} FROM '--a--') FROM TEST"))?;
    run(conn, "DROP TABLE TEST")?;
    run(conn, &format!("CREATE TABLE TEST({s} INT) AS (VALUES 10)"))?;
    expect(conn, &format!("SELECT {s} V FROM TEST"), "10")?;
    expect(conn, &format!("SELECT TEST.{s} FROM TEST"), "10")?;
    run(conn, "DROP TABLE TEST")?;
    run(conn, &format!("CREATE TABLE TEST({s} INT, _VALUE_ INT DEFAULT 1) AS VALUES (2, 2)"))?;
    run(conn, &format!("UPDATE TEST SET _VALUE_ = {s}"))?;
    expect(conn, "SELECT _VALUE_ FROM TEST", "2")?;
    run(conn, "DROP TABLE TEST")?;
    // Duration.ofDays(1) is INTERVAL '1' DAY
    let (label, _) = expect(conn, &format!("SELECT 1 DAY {s}"), "INTERVAL '1' DAY")?;
    if label != s {
        return Err(format!("label {label}"));
    }
    expect(conn, &format!("SELECT 1 = {s} FROM (VALUES 1) T({s})"), "TRUE")?;
    conn.create_statement()
        .execute_query(&format!("SELECT ROW_NUMBER() OVER({s}) WINDOW {s} AS ()"))
        .map_err(|e| e.message().to_string())?;
    if trimmed != "a" {
        return Err(format!("TRIM gave {trimmed}"));
    }
    Ok(())
}

fn test_parser(strict_mode: bool) {
    let strict_non_keywords = words("strict.txt");
    let conn = JdbcConnection::connect(
        &format!("jdbc:h2:mem:keywords;MODE={}", if strict_mode { "STRICT" } else { "REGULAR" }),
        "",
        "",
    )
    .unwrap();
    for (s, mut ty) in tokens() {
        if strict_mode && strict_non_keywords.contains(&s) {
            ty = TokenType::Identifier;
        }
        let exception1 = run(&conn, &format!("CREATE TABLE {s}({s} INT)"))
            .and_then(|_| run(&conn, &format!("INSERT INTO {s}({s}) VALUES (10)")));
        let exception2 = if exception1.is_ok() {
            let r = second_stage(&conn, &s);
            if r.is_err() {
                let _ = run(&conn, "DROP TABLE IF EXISTS TEST");
            }
            r
        } else {
            Ok(())
        };
        // the table of a word that passed is dropped by second_stage, or here when it failed in the middle
        let _ = run(&conn, &format!("DROP TABLE IF EXISTS {s}"));
        match ty {
            TokenType::Identifier => {
                assert!(exception1.is_ok(), "{s} must be a keyword: {exception1:?}");
                assert!(exception2.is_ok(), "{s} must be a context-sensitive keyword: {exception2:?}");
            }
            TokenType::Keyword => {
                assert!(
                    !(exception1.is_ok() && exception2.is_ok()),
                    "{s} may be removed from a list of keywords (strict: {strict_mode})"
                );
                assert!(exception1.is_err(), "{s} may be a context-sensitive keyword (strict: {strict_mode})");
            }
            TokenType::ContextSensitiveKeyword => {
                assert!(exception1.is_ok(), "{s} must be a keyword: {exception1:?}");
                assert!(
                    exception2.is_err(),
                    "{s} may be removed from a list of context-sensitive keywords (strict: {strict_mode})"
                );
            }
        }
    }
}

#[test]
fn test_parser_regular_and_strict() {
    test_parser(false);
    test_parser(true);
}

fn is_keyword(identifier: &str, reserved: &BTreeSet<String>, keywords: &BTreeSet<String>) -> bool {
    reserved.contains(identifier) || keywords.contains(identifier)
}

#[test]
fn test_information_schema() {
    let (reserved, keywords) = (words("reserved.txt"), words("iskeyword.txt"));
    let conn = JdbcConnection::connect("jdbc:h2:mem:", "", "").unwrap();
    let mut stat = conn.create_statement();
    let rs = stat.execute_query("SELECT TABLE_NAME, COLUMN_NAME FROM INFORMATION_SCHEMA.COLUMNS").unwrap();
    assert!(rs.row_count() > 0);
    for row in 0..rs.row_count() {
        let table = rs.get_string(row, 0).unwrap();
        if is_keyword(&table, &reserved, &keywords) && table != "PARAMETERS" {
            panic!("Table INFORMATION_SCHEMA.\"{table}\" uses a keyword or SQL reserved word as its name.");
        }
        let column = rs.get_string(row, 1).unwrap();
        assert!(
            !is_keyword(&column, &reserved, &keywords),
            "Column INFORMATION_SCHEMA.{table}.\"{column}\" uses a keyword or SQL reserved word as its name."
        );
    }
}

fn sql_keywords(url: &str) -> String {
    let conn = JdbcConnection::connect(url, "", "").unwrap();
    conn.get_meta_data().scalar("getSQLKeywords").unwrap().unwrap()
}

#[test]
fn test_meta_data() {
    let sql2003 = words("sql2003.txt");
    let mut set: BTreeSet<String> = tokens()
        .into_iter()
        .filter(|(s, ty)| *ty != TokenType::Identifier && !sql2003.contains(s))
        .map(|(s, _)| s)
        .collect();
    let join = |set: &BTreeSet<String>| set.iter().cloned().collect::<Vec<_>>().join(",");
    assert_eq!(sql_keywords("jdbc:h2:mem:"), join(&set));
    let mut set2 = set.clone();
    for w in words("strict.txt") {
        set2.remove(&w);
    }
    assert_eq!(sql_keywords("jdbc:h2:mem:;MODE=STRICT"), join(&set2));
    for w in ["INTERSECTS", "SYSDATE", "SYSTIME", "SYSTIMESTAMP", "TODAY"] {
        set.insert(w.to_owned());
    }
    assert_eq!(sql_keywords("jdbc:h2:mem:;OLD_INFORMATION_SCHEMA=TRUE"), join(&set));
}
