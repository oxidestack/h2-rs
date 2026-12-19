//! `CSVWRITE` and `CSVREAD` against H2 2.3.230: the statements run on both, the answers, the errors and the files
//! written must match. Covers what `TestCsv` reaches only through a direct `jdbc:h2:` connection in the client JVM
//! (`testCsvQuotedString1` to `6`, `testReadEmptyNumbers2`, which the harness cannot count for h2-rs), the option
//! forms and the error codes. `{d}` in a statement is the scenario's own directory.

mod common;

use common::{h2_tool, path_str};
use h2database::jdbc::JdbcConnection;

/// `st.execute` as `tools/H2Tool.java exec` prints it: rows tab-separated, `count n`, `error code`.
fn run_rs(db: &str, statements: &[String]) -> String {
    let mut c = JdbcConnection::connect(&format!("jdbc:h2:{db};DB_CLOSE_DELAY=0"), "", "").unwrap();
    let mut out = String::new();
    for sql in statements {
        let mut st = c.create_statement();
        match st.execute(sql) {
            Ok(true) => {
                let rs = st.get_result_set().unwrap();
                let n = rs.columns().len();
                for row in 0..rs.row_count() {
                    let cells: Vec<String> =
                        (0..n).map(|i| rs.get_string(row, i).unwrap_or_else(|| "null".to_string())).collect();
                    out.push_str(&cells.join("\t"));
                    out.push('\n');
                }
            }
            Ok(false) => out.push_str(&format!("count {}\n", st.get_update_count())),
            Err(e) => out.push_str(&format!("error {}\n", e.error_code)),
        }
    }
    c.close().unwrap();
    out
}

/// Runs the statements on H2 and on h2-rs, each in its own directory, and compares the answers and every file the
/// scenario left in the directory (`files`, written by the statements; read as bytes).
fn check(name: &str, setup: &[(&str, &[u8])], statements: &[&str], files: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let mut results = Vec::new();
    for side in ["h2", "rs"] {
        let d = dir.path().join(side);
        std::fs::create_dir(&d).unwrap();
        for (file, bytes) in setup {
            std::fs::write(d.join(file), bytes).unwrap();
        }
        let dp = path_str(&d).to_string();
        let sql: Vec<String> = statements.iter().map(|s| s.replace("{d}", &dp)).collect();
        let db = format!("{dp}/db");
        let answers = if side == "h2" {
            let args: Vec<&str> =
                ["exec", db.as_str(), "", ""].into_iter().chain(sql.iter().map(String::as_str)).collect();
            h2_tool(&args)
        } else {
            run_rs(&db, &sql)
        };
        let written: Vec<Option<Vec<u8>>> = files.iter().map(|f| std::fs::read(d.join(f)).ok()).collect();
        results.push((answers.replace(&dp, "{d}"), written));
    }
    assert_eq!(results[0].0, results[1].0, "{name}: answers (left H2, right h2-rs)");
    assert_eq!(results[0].1, results[1].1, "{name}: files");
    // the scenario must not pass by both sides failing alike on everything
    assert!(!results[0].0.is_empty(), "{name}: no answers");
}

const TABLE: &[&str] = &[
    "CREATE TABLE TEST(ID CHAR(2) NOT NULL, NAME VARCHAR(255), HEIGHT INTEGER, BIRTHDATE DATE, PRIMARY KEY (ID))",
    "INSERT INTO TEST VALUES('01', 'Penrosed Roberto', 511, '1958-03-29')",
    "INSERT INTO TEST VALUES('02', NULL, 512, '1975-07-12')",
    "INSERT INTO TEST VALUES('03', 'Smith John', NULL, '1971-11-03')",
    "INSERT INTO TEST VALUES('04', 'Hatchet Eve', 500, NULL)",
    "INSERT INTO TEST VALUES('05', NULL, NULL, NULL)",
];

/// `testCsvQuotedNullStrings(quotedStrings, nullString)`, `testCsvQuotedString1` to `6`.
#[test]
fn quoted_nulls_round_trip() {
    for quoted in [false, true] {
        for null_string in ["NULL", "", "$empty"] {
            let options = format!("quotedNulls={quoted} nullString={null_string}");
            let mut statements: Vec<String> = TABLE.iter().map(|s| s.to_string()).collect();
            statements.push(format!("CALL CSVWRITE('{{d}}/test.csv', 'SELECT * FROM TEST ORDER BY ID', '{options}')"));
            statements.push("DELETE FROM TEST".to_string());
            statements.push(format!("INSERT INTO TEST SELECT * FROM CSVREAD('{{d}}/test.csv', NULL, '{options}')"));
            statements.push("SELECT ID, NAME, HEIGHT, BIRTHDATE FROM TEST ORDER BY ID".to_string());
            let refs: Vec<&str> = statements.iter().map(String::as_str).collect();
            check(&options, &[], &refs, &["test.csv"]);
        }
    }
}

/// `testReadEmptyNumbers2`: an empty quoted cell is NULL, so it converts into a `DECIMAL` column.
#[test]
fn quoted_nulls_read_empty_numbers() {
    check(
        "empty numbers",
        &[("test.csv", b"\"TEST\"\n\"100.22\"\n\"\"")],
        &[
            "CREATE TABLE TEST(TEST DECIMAL(12,2) NULL)",
            "INSERT INTO TEST SELECT * FROM CsvRead('{d}/test.csv', NULL, 'quotedNulls=true')",
            "SELECT TEST FROM TEST ORDER BY TEST",
            // without quotedNulls the empty string does not convert
            "DELETE FROM TEST",
            "INSERT INTO TEST SELECT * FROM CsvRead('{d}/test.csv', NULL, 'quotedNulls=false')",
        ],
        &[],
    );
}

/// The argument forms and the options of `CSVWRITE` / `CSVREAD`, and what `TestCsv`'s other methods write and read.
#[test]
fn argument_forms_and_files() {
    check(
        "forms",
        &[("t.csv", b"a,b\n1,\"x\"\n 2 ,\"y\"\"z\"\n\n# c\n3,\n")],
        &[
            "SELECT * FROM CSVREAD('{d}/t.csv')",
            "SELECT * FROM CSVREAD('{d}/t.csv', 'p,q')",
            "SELECT * FROM CSVREAD('{d}/t.csv', 'p|q', 'fieldSeparator=,')",
            "SELECT * FROM CSVREAD('{d}/t.csv', NULL, 'preserveWhitespace=true')",
            "SELECT * FROM CSVREAD('{d}/t.csv', NULL, 'lineComment=#')",
            "SELECT * FROM CSVREAD('{d}/t.csv', NULL, 'caseSensitiveColumnNames=true')",
            "SELECT * FROM CSVREAD('{d}/t.csv', NULL, 'UTF-8', ',', '\"')",
            "SELECT * FROM CSVREAD('{d}/t.csv', NULL, 'ISO-8859-1')",
            "SELECT A, B FROM CSVREAD('{d}/t.csv') WHERE A = '1'",
            "SELECT COUNT(*) FROM CSVREAD('{d}/t.csv')",
            "CALL CSVREAD('{d}/t.csv')",
            "CALL CSVWRITE('{d}/o1.csv', 'SELECT X, ''a;b'' S FROM SYSTEM_RANGE(1, 3)')",
            "CALL CSVWRITE('{d}/o2.csv', 'SELECT X, NULL N FROM SYSTEM_RANGE(1, 2)', 'writeColumnHeader=false')",
            "CALL CSVWRITE('{d}/o3.csv', 'SELECT X, ''a|b'' S FROM SYSTEM_RANGE(1, 2)', 'UTF-8', '|', '#')",
            "CALL CSVWRITE('{d}/o4.csv', 'SELECT 1 A, NULL B', NULL, ' ')",
            "CALL CSVWRITE('{d}/o5.csv', 'SELECT 1 A, NULL B', NULL, ',', '', NULL, NULL, CHR(13) || CHR(10))",
            "CALL CSVWRITE('{d}/o6.csv', 'SELECT ''a\"b'' A', 'escape=\\ fieldDelimiter=\"')",
            "CALL CSVWRITE('{d}/o7.csv', 'SELECT 1 A', 'charset=UTF-16LE')",
            "SELECT CSVWRITE('{d}/o8.csv', 'SELECT 1 A')",
            "SELECT * FROM CSVREAD('{d}/o1.csv', NULL, 'fieldSeparator=,') ORDER BY 1",
            "EXPLAIN SELECT * FROM CSVREAD('{d}/t.csv')",
        ],
        &["o1.csv", "o2.csv", "o3.csv", "o4.csv", "o5.csv", "o6.csv", "o7.csv", "o8.csv"],
    );
}

/// The errors: argument counts, options, files, charsets, the query.
#[test]
fn errors() {
    check(
        "errors",
        &[("t.csv", b"a,b\n1,2\n")],
        &[
            "SELECT * FROM CSVREAD()",
            "SELECT * FROM CSVREAD(NULL)",
            "SELECT * FROM CSVREAD('{d}/missing.csv')",
            "SELECT * FROM CSVREAD('{d}/t.csv', NULL, 'x=1')",
            "SELECT * FROM CSVREAD('{d}/t.csv', NULL, 'nope')",
            "SELECT * FROM CSVREAD('{d}/t.csv', NULL, NULL, ',', '', '', 'z', 'extra')",
            "CALL CSVWRITE('{d}/o.csv')",
            "CALL CSVWRITE(NULL, 'SELECT 1 A')",
            "CALL CSVWRITE('{d}/o.csv', NULL)",
            "CALL CSVWRITE('{d}/o.csv', 'SELECT 1 A', 'a=1 b')",
            "CALL CSVWRITE('{d}/o.csv', 'SELECT 1 A', 'error=b')",
            "CALL CSVWRITE('{d}/o.csv', 'SELECT 1 A', 'charset=nope')",
            "CALL CSVWRITE('{d}/o.csv', 'SELEC 1 A')",
            "CALL CSVWRITE('{d}/no/such/dir/o.csv', 'SELECT 1 A')",
            "CALL CSVWRITE('{d}/o.csv', 'SELECT 1 A', NULL, NULL, NULL, NULL, NULL, NULL, NULL)",
        ],
        &["o.csv"],
    );
}
