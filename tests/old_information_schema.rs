//! The legacy `INFORMATION_SCHEMA` of `OLD_INFORMATION_SCHEMA=TRUE`: the statements of
//! `TestCompatibility.testOldInformationSchema` and the tables around it, run on h2-rs and on H2 2.3.230
//! (`tools/h2-2.3.230.jar`) and compared answer for answer (rows, update counts, error codes).

mod common;

use common::{h2_tool, path_str};
use h2database::jdbc::JdbcConnection;

/// The answers of `statements` on h2-rs, in the format of `H2Tool exec`.
fn run_rs(url: &str, statements: &[&str]) -> String {
    let mut c = JdbcConnection::connect(url, "", "").unwrap();
    let mut st = c.create_statement();
    let mut out = String::new();
    for sql in statements {
        match st.execute(sql) {
            Ok(true) => {
                let rs = st.get_result_set().unwrap();
                let n = rs.columns().len();
                for r in 0..rs.row_count() {
                    let vals: Vec<String> =
                        (0..n).map(|c| rs.get_string(r, c).unwrap_or_else(|| "null".into())).collect();
                    out.push_str(&vals.join("\t"));
                    out.push('\n');
                }
            }
            Ok(false) => out.push_str(&format!("count {}\n", st.get_update_count())),
            Err(e) => out.push_str(&format!("error {}\n", e.error_code)),
        }
    }
    drop(st);
    c.close().unwrap();
    out
}

fn mask(s: &str) -> String {
    let mut out = String::new();
    let mut prev_digit = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            if !prev_digit {
                out.push('#');
            }
            prev_digit = true;
        } else {
            out.push(ch);
            prev_digit = false;
        }
    }
    out
}

/// Both engines on a fresh database with the URL settings; `masked` hides digits.
fn compare(settings: &str, statements: &[&str], masked: bool) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("a")).unwrap();
    std::fs::create_dir(dir.path().join("b")).unwrap();
    // the catalog name is the database file name, so both engines get the same one
    let h2 = path_str(&dir.path().join("a").join("db")).to_string();
    let rs = path_str(&dir.path().join("b").join("db")).to_string();
    let args: Vec<String> = ["exec".to_string(), format!("{h2}{settings}"), String::new(), String::new()]
        .into_iter()
        .chain(statements.iter().map(|s| s.to_string()))
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let expected = h2_tool(&args);
    let actual = run_rs(&format!("jdbc:h2:{rs}{settings};DB_CLOSE_DELAY=0"), statements);
    if masked {
        assert_eq!(mask(&actual), mask(&expected), "{settings}: {statements:?}");
    } else {
        assert_eq!(actual, expected, "{settings}: {statements:?}");
    }
}

#[test]
fn old_information_schema_table_types() {
    // TestCompatibility.testOldInformationSchema
    compare(
        ";OLD_INFORMATION_SCHEMA=TRUE",
        &["TABLE INFORMATION_SCHEMA.TABLE_TYPES", "SELECT TYPE FROM INFORMATION_SCHEMA.TABLE_TYPES ORDER BY 1"],
        false,
    );
}

#[test]
fn old_information_schema_catalogs() {
    compare(";OLD_INFORMATION_SCHEMA=TRUE", &["SELECT * FROM INFORMATION_SCHEMA.CATALOGS"], false);
}

#[test]
fn old_information_schema_has_only_the_legacy_tables() {
    // INDEX_COLUMNS and ENUM_VALUES are tables of the new schema; TABLE_TYPES and CATALOGS exist only in the old
    compare(
        ";OLD_INFORMATION_SCHEMA=TRUE",
        &["SELECT * FROM INFORMATION_SCHEMA.INDEX_COLUMNS", "SELECT * FROM INFORMATION_SCHEMA.ENUM_VALUES"],
        false,
    );
    compare("", &["SELECT * FROM INFORMATION_SCHEMA.TABLE_TYPES", "SELECT * FROM INFORMATION_SCHEMA.CATALOGS"], false);
}

#[test]
fn old_information_schema_not_found_with_a_user_table() {
    // a database with a table: no "database is empty" answer; a name that differs in case lists the candidate
    compare(
        ";OLD_INFORMATION_SCHEMA=TRUE",
        &[
            "CREATE TABLE T(ID INT)",
            "SELECT * FROM INFORMATION_SCHEMA.INDEX_COLUMNS",
            "SELECT * FROM INFORMATION_SCHEMA.\"catalogs\"",
            "SELECT * FROM INFORMATION_SCHEMA.CATALOGS",
        ],
        false,
    );
}

#[test]
fn old_information_schema_settings() {
    // SessionRemote.getSettingsCommand asks the legacy table by NAME and VALUE
    compare(
        ";OLD_INFORMATION_SCHEMA=TRUE",
        &[
            "SELECT NAME, `VALUE` FROM INFORMATION_SCHEMA.SETTINGS WHERE NAME IN ('DATABASE_TO_UPPER', 'MODE', 'OLD_INFORMATION_SCHEMA', 'TIME ZONE') ORDER BY NAME",
            "SELECT NAME FROM INFORMATION_SCHEMA.SETTINGS WHERE NAME LIKE 'info.V%' OR NAME = 'info.BUILD_ID' ORDER BY NAME",
            "SELECT SETTING_NAME FROM INFORMATION_SCHEMA.SETTINGS",
        ],
        false,
    );
    compare(
        "",
        &[
            "SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'OLD_INFORMATION_SCHEMA'",
            "SELECT NAME FROM INFORMATION_SCHEMA.SETTINGS",
        ],
        false,
    );
}
