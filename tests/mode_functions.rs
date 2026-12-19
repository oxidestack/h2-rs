//! Mode functions and compatibility leftovers of `TestCompatibility`, `TestCompatibilityOracle` and `TestFunctions`
//!: the statements of those classes, verbatim, run on h2-rs and on H2 2.3.230
//! (`tools/h2-2.3.230.jar`) and compared answer for answer (rows, update counts, error codes). Clock values differ
//! between the two runs, so every digit run of a time-dependent answer is masked.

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
    let h2 = path_str(&dir.path().join("h2")).to_string();
    let rs = path_str(&dir.path().join("rs")).to_string();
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
fn sysdate_systimestamp_and_today_by_mode() {
    // TestCompatibility.testHsqlDb, TestFunctions.testCompatibilityDateTime
    compare(
        ";MODE=HSQLDB",
        &["CALL CURRENT_TIME", "CALL SYSDATE", "CALL TODAY", "CALL SYSTIMESTAMP", "CALL SYSTIMESTAMP(3)"],
        true,
    );
    compare(
        ";MODE=ORACLE",
        &[
            "SELECT SYSDATE, SYSTIMESTAMP, SYSTIMESTAMP(0), SYSTIMESTAMP(9) FROM DUAL",
            "SELECT SYSDATE(), SYSTIMESTAMP() FROM DUAL",
            "CALL TODAY",
            "SELECT SYSTIMESTAMP(10) FROM DUAL",
        ],
        true,
    );
    compare(
        ";MODE=LEGACY",
        &["SELECT SYSDATE, SYSTIMESTAMP(0), TODAY FROM DUAL", "SELECT COUNT(*) FROM DUAL WHERE SYSDATE = SYSDATE"],
        true,
    );
    compare(";MODE=REGULAR", &["CALL SYSDATE", "CALL SYSDATE()", "CALL SYSTIMESTAMP", "CALL TODAY"], true);
    // the types: SYSDATE is TIMESTAMP(0), SYSTIMESTAMP TIMESTAMP WITH TIME ZONE
    compare(
        ";MODE=ORACLE",
        &[
            "CREATE TABLE T AS SELECT SYSDATE D, SYSTIMESTAMP(2) S",
            "SELECT DATA_TYPE, DATETIME_PRECISION FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = 'T' ORDER BY ORDINAL_POSITION",
        ],
        false,
    );
}

#[test]
fn sql_server_plus_concatenates_strings() {
    // TestCompatibility.testSybaseAndMSSQLServer
    compare(
        ";MODE=MSSQLServer",
        &[
            "CREATE TABLE TEST(NAME VARCHAR(50), SURNAME VARCHAR(50))",
            "INSERT INTO TEST VALUES('John', 'Doe')",
            "INSERT INTO TEST VALUES('Jack', 'Sullivan')",
            "SELECT 'abc' + 'd123'",
            "SELECT surname + ', ' + name FROM test WHERE SUBSTRING(NAME,1,1)+SUBSTRING(SURNAME,1,1) = 'JD'",
            "ALTER TABLE TEST ADD COLUMN full_name VARCHAR(100)",
            "UPDATE TEST SET full_name = name + ', ' + surname",
            "SELECT full_name FROM TEST where name='John'",
            "SELECT 1 + 2",
            "SELECT 'a' + 1",
            "select * from test (index table1_index)",
            "select * from test (index public.table1_index)",
            "select * from test (index)",
        ],
        false,
    );
    compare(";MODE=REGULAR", &["SELECT 'abc' + 'd123'", "SELECT 1 + 2"], false);
}

#[test]
fn db2_timestamp_with_dash() {
    // TestCompatibility.testDB2
    compare(
        ";MODE=DB2",
        &[
            "create table test(date TIMESTAMP)",
            "insert into test (date) values ('2014-04-05-09.48.28.020005')",
            "select date from test",
            "select date from test where date = '2014-04-05-09.48.28.020005'",
            "select date from test where date = '2014-04-05 09:48:28.020005'",
        ],
        false,
    );
    compare(
        ";MODE=REGULAR",
        &["create table test(date TIMESTAMP)", "insert into test (date) values ('2014-04-05-09.48.28.020005')"],
        false,
    );
}

#[test]
fn mysql_use_schema() {
    // TestCompatibility.testMySQL
    compare(
        ";MODE=MYSQL;DATABASE_TO_LOWER=TRUE",
        &[
            "create schema test_schema",
            "use test_schema",
            "select schema()",
            "use public",
            "select schema()",
            "use no_such",
        ],
        false,
    );
}

#[test]
fn oracle_empty_strings_date_and_unique_indexes() {
    // TestCompatibilityOracle.testTreatEmptyStringsAsNull, testDate; TestCompatibility.testUniqueIndexOracle
    compare(
        ";MODE=Oracle",
        &[
            "CREATE TABLE A (ID NUMBER, X VARCHAR2(1))",
            "INSERT INTO A VALUES (1, 'a')",
            "INSERT INTO A VALUES (2, '')",
            "INSERT INTO A VALUES (3, ' ')",
            "SELECT COUNT(*) FROM A WHERE TRIM(X) IS NULL",
            "SELECT ID, TRIM(X) FROM A",
            "SELECT ID, UPPER(X), LOWER(X), REPLACE(X, ' ', ''), LPAD(X, 0), RPAD(X, 1) FROM A ORDER BY ID",
            "CREATE TABLE TEST (ID INT PRIMARY KEY, D DATE)",
            "INSERT INTO TEST VALUES(1, TIMESTAMP '2011-02-03 12:11:10.1')",
            "INSERT INTO TEST VALUES(2, CAST ('1999-10-15 13:14:15.1' AS DATE))",
            "INSERT INTO TEST VALUES(3, '2030-11-22 11:22:33.1')",
            "SELECT D FROM TEST ORDER BY ID",
            "create table t2(c1 int, c2 int)",
            "create unique index i2 on t2(c1, c2)",
            "insert into t2 values (null, 1)",
            "insert into t2 values (null, 1)",
            "insert into t2 values (null, null)",
            "insert into t2 values (null, null)",
            "insert into t2 values (1, null)",
            "insert into t2 values (1, null)",
        ],
        false,
    );
}

#[test]
fn unique_index_with_nulls_by_mode() {
    // TestCompatibility.testUniqueIndexSingleNull
    for mode in ["PostgreSQL", "MySQL", "HSQLDB", "MSSQLServer", "Derby", "Oracle", "Regular"] {
        compare(
            &format!(";MODE={mode}"),
            &[
                "CREATE TABLE TEST(ID INT)",
                "CREATE UNIQUE INDEX IDX_ID_U ON TEST(ID)",
                "INSERT INTO TEST VALUES(1), (2), (NULL), (NULL)",
                "CREATE TABLE T3(A INT, B INT, UNIQUE(A, B))",
                "INSERT INTO T3 VALUES (1, NULL), (1, NULL)",
                "INSERT INTO T3 VALUES (NULL, NULL), (NULL, NULL)",
            ],
            false,
        );
    }
}

#[test]
fn array_max_cardinality_of_literals() {
    // TestFunctions.testArray (the parameter is covered by the harness over TCP)
    compare(
        "",
        &[
            "SELECT ARRAY_MAX_CARDINALITY(ARRAY[1, 2, 3])",
            "SELECT ARRAY_MAX_CARDINALITY(1)",
            "SELECT ARRAY_MAX_CARDINALITY(NULL)",
        ],
        false,
    );
}

#[test]
fn file_read_and_file_write() {
    // TestFunctions.testFileRead (without the class path part), testFileWrite
    let dir = tempfile::tempdir().unwrap();
    let file = path_str(&dir.path().join("test.txt")).to_string();
    let out = path_str(&dir.path().join("out.bin")).to_string();
    let q = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let write_h2 = format!("SELECT FILE_WRITE('Hello, wörld', {})", q(&file));
    let statements = [
        write_h2.clone(),
        format!("SELECT LENGTH(FILE_READ({}))", q(&file)),
        format!("SELECT FILE_READ({}, NULL)", q(&file)),
        format!("SELECT FILE_READ({}, 'ISO-8859-1')", q(&file)),
        format!("SELECT FILE_READ({}, 'UTF-8')", q(&file)),
        format!("SELECT RAWTOHEX(FILE_READ({}))", q(&file)),
        format!("SELECT FILE_WRITE(X'0102ff', {})", q(&out)),
        format!("SELECT FILE_WRITE(NULL, {})", q(&out)),
        "SELECT FILE_WRITE(X'01', NULL)".to_string(),
        format!("SELECT FILE_READ({})", q(&format!("{file}.missing"))),
        "SELECT FILE_READ(NULL)".to_string(),
        "SELECT FILE_READ('a', 'b', 'c')".to_string(),
        "SELECT FILE_WRITE('a')".to_string(),
    ];
    let refs: Vec<&str> = statements.iter().map(String::as_str).collect();
    // each run starts from the same files: H2 first, then h2-rs on the same paths
    let h2 = path_str(&dir.path().join("h2")).to_string();
    let mut args = vec!["exec", h2.as_str(), "", ""];
    args.extend(refs.iter().copied());
    let expected = h2_tool(&args);
    let h2_bytes = std::fs::read(&out).unwrap();
    std::fs::remove_file(&out).unwrap();
    std::fs::remove_file(&file).unwrap();
    let rs = path_str(&dir.path().join("rs")).to_string();
    let actual = run_rs(&format!("jdbc:h2:{rs};DB_CLOSE_DELAY=0"), &refs);
    assert_eq!(actual, expected);
    assert_eq!(std::fs::read(&out).unwrap(), h2_bytes);
}

#[test]
fn db2_special_registers() {
    // TestCompatibility.testDB2: the DB2 special registers; the clock differs between the runs, only the comparisons
    // (which are true on both) are checked
    compare(
        ";MODE=DB2",
        &[
            "SELECT LOCALTIMESTAMP = CURRENT TIMESTAMP",
            "SELECT CAST(LOCALTIMESTAMP AS VARCHAR) = CAST(CURRENT TIMESTAMP AS VARCHAR)",
            "SELECT CURRENT_TIMESTAMP = CURRENT TIMESTAMP WITH TIME ZONE",
            "SELECT CAST(CURRENT_TIMESTAMP AS VARCHAR) = CAST(CURRENT TIMESTAMP WITH TIME ZONE AS VARCHAR)",
            "SELECT CURRENT_TIME = CURRENT TIME",
            "SELECT CURRENT_DATE = CURRENT DATE",
            "SELECT CURRENT FROM DUAL",
        ],
        false,
    );
    compare(";MODE=REGULAR", &["SELECT CURRENT TIMESTAMP"], false);
}

#[test]
fn postgresql_pads_char_in_result_sets() {
    // TestCompatibility.testPostgreSQL, the CHAR(N) behaviour
    compare(
        ";MODE=PostgreSQL",
        &[
            "CREATE TABLE TEST(CH CHAR(10))",
            "INSERT INTO TEST (CH) VALUES ('Hello')",
            "SELECT CH, LENGTH(CH), CH || '|' FROM TEST",
            "SELECT CH FROM TEST WHERE CH = 'Hello'",
            "DROP TABLE IF EXISTS TEST",
            "CREATE TABLE TEST(CH CHAR)",
            "INSERT INTO TEST (CH) VALUES ('')",
            "SELECT CH FROM TEST",
            "SELECT CH FROM TEST WHERE CH = ''",
            "DELETE FROM TEST",
            "INSERT INTO TEST (CH) VALUES ('1   ')",
            "SELECT CH FROM TEST",
            "SELECT CH FROM TEST WHERE CH = '1      '",
            "DROP TABLE IF EXISTS TEST",
            "CREATE TABLE TEST(CH CHAR(2))",
            "INSERT INTO TEST (CH) VALUES ('1   ')",
            "SELECT CH FROM TEST",
            "SELECT CH FROM TEST WHERE CH = '1      '",
            "SELECT CAST('a' AS CHAR(3)), CAST('a' AS CHAR)",
        ],
        false,
    );
}

#[test]
fn create_table_as_select_reads_its_parameters() {
    // TestFunctions.testFileWrite: `CREATE TABLE TEST(data clob) AS SELECT ? data` with the parameter set
    let c = JdbcConnection::connect("jdbc:h2:mem:ctas_params;DB_CLOSE_DELAY=0", "", "").unwrap();
    let mut st = c.prepare_statement("CREATE TABLE TEST(data clob) AS SELECT ? data").unwrap();
    st.set_bytes(1, Some(b"Hello".to_vec())).unwrap();
    assert!(!st.execute().unwrap());
    drop(st);
    let mut s = c.create_statement();
    assert!(s.execute("SELECT COUNT(*), MIN(LENGTH(data)) FROM TEST").unwrap());
    let rs = s.get_result_set().unwrap();
    assert_eq!((rs.get_string(0, 0).unwrap(), rs.get_string(0, 1).unwrap()), ("1".to_string(), "5".to_string()));
    // the parameter is still required
    let mut st = c.prepare_statement("CREATE TABLE T2 AS SELECT ? data").unwrap();
    assert_eq!(st.execute().unwrap_err().error_code, 90012);
}

#[test]
fn set_commands_of_the_modes() {
    // TestCompatibility.testPostgreSQL (SET STATEMENT_TIMEOUT) and testMySQL (SET foreign_key_checks), with the
    // other commands readSetCompatibility accepts and the modes that do not
    compare(
        ";MODE=PostgreSQL",
        &[
            "SET STATEMENT_TIMEOUT TO 30000",
            "SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'QUERY_TIMEOUT'",
            "SET STATEMENT_TIMEOUT = -1",
            "SET CLIENT_ENCODING TO 'UTF8'",
            "SET client_min_messages = warning",
            "SET JOIN_COLLAPSE_LIMIT 8",
            "SET DATESTYLE TO ISO",
            "SET DATESTYLE = 'ISO'",
            "SET DATESTYLE = 'SQL'",
            "SET NAMES utf8",
            "SET FOREIGN_KEY_CHECKS = 0",
        ],
        false,
    );
    for mode in ["MySQL", "MariaDB"] {
        compare(
            &format!(";MODE={mode}"),
            &[
                "SET foreign_key_checks = 0",
                "SET foreign_key_checks = 1",
                "SET FOREIGN_KEY_CHECKS = 2",
                "SET NAMES utf8",
                "SET NAMES = latin1",
                "SET STATEMENT_TIMEOUT TO 5",
            ],
            false,
        );
    }
    compare(";MODE=Derby", &["SET CREATE TRUE", "SET NAMES utf8"], false);
    compare(";MODE=REGULAR", &["SET foreign_key_checks = 0", "SET STATEMENT_TIMEOUT TO 5", "SET NAMES utf8"], false);
}

#[test]
fn function_alias_found_through_schema_search_path() {
    // TestFunctions.testSchemaSearchPath: the alias lives in schema TEST, the current schema is
    // PUBLIC, and SET SCHEMA_SEARCH_PATH names TEST; JDK statics are served by the class-name registry
    compare(
        "",
        &[
            "CREATE SCHEMA TEST",
            "SET SCHEMA TEST",
            "CREATE ALIAS PARSE_INT2 FOR \"java.lang.Integer.parseInt(java.lang.String, int)\";",
            "SELECT ROUTINE_NAME FROM INFORMATION_SCHEMA.ROUTINES WHERE ROUTINE_SCHEMA ='TEST'",
            "DROP ALIAS PARSE_INT2",
            "SET SCHEMA PUBLIC",
            "CREATE ALIAS TEST.PARSE_INT2 FOR \"java.lang.Integer.parseInt(java.lang.String, int)\";",
            "CALL PARSE_INT2('-FF', 16)",
            "SET SCHEMA_SEARCH_PATH PUBLIC, TEST",
            "CALL PARSE_INT2('-FF', 16)",
            "SELECT ROUTINE_NAME FROM INFORMATION_SCHEMA.ROUTINES WHERE ROUTINE_SCHEMA ='TEST'",
            "CALL TEST.PARSE_INT2('-2147483648', 10)",
            "CALL FUNCTIONS.TEST.PARSE_INT2('-2147483648', 10)",
            "CALL PUBLIC.PARSE_INT2('1', 10)",
        ],
        false,
    );
}

#[test]
fn builtin_alias_override() {
    // TestFunctions.testOverrideAlias, with a JDK static in place of the test class's method
    compare(
        "",
        &[
            "CREATE ALIAS CURRENT_TIMESTAMP FOR 'java.lang.System.currentTimeMillis'",
            "SET BUILTIN_ALIAS_OVERRIDE TRUE",
            "CREATE ALIAS CURRENT_TIMESTAMP FOR 'java.lang.System.currentTimeMillis'",
            "CALL CURRENT_TIMESTAMP(1)",
            "CALL CURRENT_TIMESTAMP",
            "CALL CURRENT_TIMESTAMP()",
            "CALL ABS(-5)",
            "CREATE ALIAS ABS FOR 'java.lang.Math.max(long, long)'",
        ],
        true,
    );
}

#[test]
fn signal_function() {
    // TestFunctions.testSignal
    compare(
        "",
        &[
            "call signal('00145', 'success class is invalid')",
            "call signal('foo', 'SQLSTATE has 5 chars')",
            "call signal('Ab123', 'SQLSTATE has only digits or upper-case letters')",
            "call signal('AB123', 'some custom error')",
            "SELECT SIGNAL('12345', 'x') WHERE FALSE",
        ],
        false,
    );
}
