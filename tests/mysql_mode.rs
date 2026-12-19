//! MySQL mode of `TestCompatibility.testMySQL`: the statements of the method, verbatim, run on
//! h2-rs and on H2 2.3.230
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

fn both(settings: &str, statements: &[String]) -> (String, String) {
    let dir = tempfile::tempdir().unwrap();
    let h2 = path_str(&dir.path().join("h2")).to_string();
    let rs = path_str(&dir.path().join("rs")).to_string();
    let args: Vec<String> = ["exec".to_string(), format!("{h2}{settings}"), String::new(), String::new()]
        .into_iter()
        .chain(statements.iter().cloned())
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let expected = h2_tool(&args);
    let st: Vec<&str> = statements.iter().map(String::as_str).collect();
    let actual = run_rs(&format!("jdbc:h2:{rs}{settings};DB_CLOSE_DELAY=0"), &st);
    (actual, expected)
}

/// Both engines on a fresh database with the URL settings. On a difference the statements are run again, each
/// behind a marker row, and the ones whose answers differ are named.
fn compare(settings: &str, statements: &[&str]) {
    let plain: Vec<String> = statements.iter().map(|s| s.to_string()).collect();
    let (actual, expected) = both(settings, &plain);
    if actual == expected {
        return;
    }
    let marked: Vec<String> =
        statements.iter().enumerate().flat_map(|(i, s)| [format!("SELECT '#{i}'"), s.to_string()]).collect();
    let (a, e) = both(settings, &marked);
    let blocks = |s: &str| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for l in s.lines() {
            if l.starts_with('#') {
                out.push(String::new());
            } else if let Some(b) = out.last_mut() {
                b.push_str(l);
                b.push('|');
            }
        }
        out
    };
    let (a, e) = (blocks(&a), blocks(&e));
    let mut diffs = String::new();
    for (i, sql) in statements.iter().enumerate() {
        let (x, y) = (a.get(i).cloned().unwrap_or_default(), e.get(i).cloned().unwrap_or_default());
        if x != y {
            diffs.push_str(&format!("\n{sql}\n  h2-rs: {x}\n  H2:    {y}"));
        }
    }
    panic!("{settings}: answers differ:{diffs}");
}

#[test]
fn from_unixtime_formats_and_key_definitions() {
    compare(
        MYSQL,
        &[
            "SELECT FROM_UNIXTIME(1196300000)",
            "SELECT FROM_UNIXTIME(1196300000, '%a %b %c %d %e %H:%i:%s %p %j %k %l %W %y %%')",
            "SELECT FROM_UNIXTIME(1196300000, '%T %r %h %I')",
            "SELECT FROM_UNIXTIME(NULL), FROM_UNIXTIME(1, NULL), DATE(NULL), UNIX_TIMESTAMP(DATE '2007-11-30')",
            "SELECT DATE(TIMESTAMP '2007-11-30 10:30:19'), DATE('x'), UNIX_TIMESTAMP(1, 2)",
            "CREATE TABLE T(ID INT, KEY (ID), INDEX IDX2 (ID) USING BTREE, UNIQUE INDEX U1 (ID), UNIQUE KEY (ID))",
            "SELECT INDEX_NAME, INDEX_TYPE_NAME FROM INFORMATION_SCHEMA.INDEXES WHERE TABLE_NAME = 't' ORDER BY INDEX_NAME",
            "CREATE TABLE T2(KEY INT, INDEX INT)",
            "ALTER TABLE T2 ADD KEY K1 (`key`)",
            "SELECT INDEX_NAME FROM INFORMATION_SCHEMA.INDEXES WHERE TABLE_NAME = 't2' AND INDEX_NAME = 'k1'",
            "CREATE TABLE T3(ID INT AUTO_INCREMENT PRIMARY KEY) AUTO_INCREMENT=7",
            "INSERT INTO T3 VALUES (DEFAULT)",
            "SELECT ID FROM T3",
            "CREATE TABLE T4(ID INT) ENGINE=InnoDB, CHARSET=UTF8",
            "CREATE TABLE T5(ID INT) ENGINE=InnoDB,",
        ],
    );
}

const MYSQL: &str = ";MODE=MYSQL;DATABASE_TO_LOWER=TRUE";

#[test]
fn unix_timestamp_and_friends() {
    compare(
        MYSQL,
        &[
            "create schema test_schema",
            "use test_schema",
            "select schema()",
            "use public",
            "select schema()",
            "SELECT 1",
            "DROP TABLE IF EXISTS TEST",
            "CREATE TABLE `TEST`(ID INT PRIMARY KEY, NAME VARCHAR)",
            "INSERT INTO TEST VALUES(1, 'Hello'), (2, 'World')",
            "SELECT UNIX_TIMESTAMP(NULL)",
            "SELECT UNIX_TIMESTAMP('1970-01-01 00:00:00Z')",
            "SELECT UNIX_TIMESTAMP('2007-11-30 10:30:19Z')",
            "SELECT UNIX_TIMESTAMP(FROM_UNIXTIME(1196418619))",
            "SELECT FROM_UNIXTIME(1196300000, '%Y %M')",
            "SELECT DATE('2003-12-31 11:02:03')",
            "SELECT DATE('100')",
            "DELETE TEST FROM TEST WHERE 1=2",
        ],
    );
}

#[test]
fn varchar_varbinary_conversion() {
    compare(
        MYSQL,
        &[
            "CREATE TABLE TEST2(C VARCHAR, B VARBINARY)",
            "INSERT INTO TEST2(C) VALUES ('ABCD\u{1234}')",
            "UPDATE TEST2 SET B = C",
            "SELECT B FROM TEST2",
            "UPDATE TEST2 SET C = B",
            "SELECT C FROM TEST2",
            "UPDATE TEST2 SET C = X'4142434411'",
            "SELECT C FROM TEST2",
            "DELETE FROM TEST2",
            "INSERT INTO TEST2(C) VALUES (X'41424344e188b4')",
            "SELECT C FROM TEST2",
            "SELECT C FROM TEST2 WHERE C = X'41424344e188b4'",
            "CREATE INDEX TEST2_C ON TEST2(C)",
            "SELECT C FROM TEST2 WHERE C = X'41424344e188b4'",
            "DROP TABLE TEST2",
        ],
    );
}

#[test]
fn table_options_keys_and_alters() {
    compare(
        MYSQL,
        &[
            "CREATE TABLE `TEST`(ID INT PRIMARY KEY, NAME VARCHAR)",
            "INSERT INTO TEST VALUES(1, 'Hello'), (2, 'World')",
            "SHOW TABLES",
            "SELECT COUNT(*) > 0 FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME > 'aaaa'",
            "SELECT COUNT(*) > 0 FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME < 'aaaa'",
            "CREATE TABLE TEST_1(ID INT PRIMARY KEY) ENGINE=InnoDb",
            "CREATE TABLE TEST_2(ID INT PRIMARY KEY) ENGINE=MyISAM",
            "CREATE TABLE TEST_3(ID INT PRIMARY KEY) ENGINE=InnoDb charset=UTF8",
            "CREATE TABLE TEST_4(ID INT PRIMARY KEY) charset=UTF8",
            "CREATE TABLE TEST_5(ID INT AUTO_INCREMENT PRIMARY KEY) ENGINE=InnoDb auto_increment=3 default charset=UTF8",
            "CREATE TABLE TEST_6(ID INT AUTO_INCREMENT PRIMARY KEY) ENGINE=MyISAM default character set UTF8MB4, auto_increment 3",
            "CREATE TABLE TEST_7(ID INT AUTO_INCREMENT PRIMARY KEY) ENGINE=InnoDb auto_increment=3 charset=UTF8 comment 'text'",
            "CREATE TABLE TEST_8(ID INT AUTO_INCREMENT PRIMARY KEY) ENGINE=InnoDb auto_increment=3 character set=UTF8",
            "CREATE TABLE TEST_9(ID INT, KEY TEST_7_IDX(ID) USING BTREE)",
            "CREATE TABLE TEST_10(ID INT, UNIQUE KEY TEST_10_IDX(ID) USING BTREE)",
            "CREATE TABLE TEST_11(ID INT) COLLATE UTF8",
            "CREATE TABLE TEST_12(ID INT) DEFAULT COLLATE UTF8",
            "CREATE TABLE TEST_13(a VARCHAR(10) COLLATE UTF8MB4)",
            "CREATE TABLE TEST_14(a VARCHAR(10) NULL CHARACTER SET UTF8MB4 COLLATE UTF8MB4_BIN)",
            "ALTER TABLE TEST_14 CONVERT TO CHARACTER SET UTF8MB4 COLLATE UTF8MB4_UNICODE_CI",
            "ALTER TABLE TEST_14 MODIFY a VARCHAR(10) NOT NULL CHARACTER SET UTF8MB4 COLLATE UTF8",
            "CREATE TABLE TEST_99(ID INT PRIMARY KEY) CHARSET UTF8,",
            "CREATE TABLE TEST_99(ID INT PRIMARY KEY) AUTO_INCREMENT 100",
            "CREATE TABLE TEST_99(ID INT) AUTO_INCREMENT 100",
            "INSERT INTO TEST_5 VALUES (DEFAULT)",
            "SELECT * FROM TEST_5",
            "INSERT INTO TEST_6 VALUES (DEFAULT)",
            "SELECT * FROM TEST_6",
            "SET foreign_key_checks = 0",
            "SET foreign_key_checks = 1",
        ],
    );
}

#[test]
fn comments_row_format_and_drop_index() {
    compare(
        MYSQL,
        &[
            "DROP TABLE IF EXISTS TEST_NO_COMMENT",
            "CREATE table TEST_NO_COMMENT (ID bigint not null auto_increment, SOME_STR varchar(255), primary key (ID))",
            "DROP TABLE IF EXISTS TEST_COMMENT",
            "create table TEST_COMMENT (ID bigint not null auto_increment, SOME_STR varchar(255), primary key (ID)) comment='Some comment.'",
            "DROP TABLE IF EXISTS TEST_COMMENT_ENGINE",
            "create table TEST_COMMENT_ENGINE (ID bigint not null auto_increment, ATTACHMENT_ID varchar(255), SOME_ITEM_ID bigint not null, primary key (ID), unique (ATTACHMENT_ID, SOME_ITEM_ID)) comment='Comment Again' ENGINE=InnoDB",
            "CREATE TABLE TEST2(ID INT) ROW_FORMAT=DYNAMIC",
            "ALTER TABLE TEST_COMMENT_ENGINE ADD CONSTRAINT CommentUnique UNIQUE (SOME_ITEM_ID)",
            "ALTER TABLE TEST_COMMENT_ENGINE DROP INDEX CommentUnique",
            "CREATE INDEX IDX_ATTACHMENT_ID ON TEST_COMMENT_ENGINE (ATTACHMENT_ID)",
            "DROP INDEX IDX_ATTACHMENT_ID ON TEST_COMMENT_ENGINE",
            "SHOW TABLES",
            "DROP ALL OBJECTS",
            "SHOW TABLES",
        ],
    );
}

/// an earlier change: the SimpleDateFormat letters `w W Y X z` of FROM_UNIXTIME (the JVM's time zone and its names).
#[test]
fn from_unixtime_week_year_and_zone_letters() {
    compare(
        MYSQL,
        &[
            "SELECT FROM_UNIXTIME(1196300000, 'w W Y X z')",
            "SELECT FROM_UNIXTIME(1196300000, 'zzzz ww WW YYYY XX XXX')",
            "SELECT FROM_UNIXTIME(1196300000, 'YY y z zz zzz')",
            "SELECT FROM_UNIXTIME(1, 'w W Y X')",
            "SELECT FROM_UNIXTIME(1230768000, 'w W Y')",
            "SELECT FROM_UNIXTIME(1230681600, 'w W Y')",
            "SELECT FROM_UNIXTIME(1262217600, 'w W Y')",
            "SELECT FROM_UNIXTIME(1293753600, 'w W YYYY')",
            "SELECT FROM_UNIXTIME(1200000000, 'XXXX')",
            "SELECT FROM_UNIXTIME(1215000000, 'z Z X')",
            "SELECT FROM_UNIXTIME(-86400*365*30, 'w W Y z')",
        ],
    );
}

/// an earlier change: `KEY` / `INDEX` definitions inside `ALTER TABLE ... ADD (...)`, and `IF EXISTS` on `ADD KEY`.
#[test]
fn alter_table_add_key_forms() {
    compare(
        MYSQL,
        &[
            "CREATE TABLE T(A INT, B INT)",
            "ALTER TABLE T ADD (KEY (A))",
            "ALTER TABLE T ADD (C INT, INDEX IX (C))",
            "ALTER TABLE T ADD (UNIQUE KEY UK (B))",
            "ALTER TABLE T ADD (D INT, KEY KD (D) USING BTREE, E INT)",
            "ALTER TABLE T ADD KEY (A) USING BTREE",
            "ALTER TABLE T ADD (KEY)",
            "ALTER TABLE T ADD (KEY KX (NOPE))",
            "ALTER TABLE IF EXISTS NX ADD KEY K (A)",
            "ALTER TABLE NX ADD KEY K (A)",
            "ALTER TABLE IF EXISTS NX ADD INDEX K (A)",
            "ALTER TABLE IF EXISTS NX ADD (KEY K (A))",
            "ALTER TABLE IF EXISTS NX ADD UNIQUE KEY K (A)",
            "ALTER TABLE IF EXISTS T ADD KEY K2 (A)",
            "SELECT TABLE_NAME, INDEX_NAME, INDEX_TYPE_NAME FROM INFORMATION_SCHEMA.INDEXES ORDER BY INDEX_NAME",
            "SELECT COLUMN_NAME FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = 't' ORDER BY ORDINAL_POSITION",
        ],
    );
}

/// an earlier change: CREATE TABLE creates constraints and `KEY` / `INDEX` definitions in source order; the object
/// ids show in the generated names (`K1_INDEX_7`, `CONSTRAINT_7`). The row order of TABLE_CONSTRAINTS (H2: its
/// schema's hash map) is not contract, so those listings are sorted.
#[test]
fn create_table_source_order_of_indexes_and_constraints() {
    compare(
        MYSQL,
        &[
            "CREATE TABLE T(A INT, B INT, C INT, CONSTRAINT K1 UNIQUE(A), KEY KB (B), CONSTRAINT K2 UNIQUE(C), INDEX IC (C), FOREIGN KEY (C) REFERENCES T(A))",
            "SELECT INDEX_NAME, TABLE_NAME FROM INFORMATION_SCHEMA.INDEXES",
            "SELECT CONSTRAINT_NAME FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS ORDER BY CONSTRAINT_NAME",
            "CREATE TABLE U(A INT, KEY (A), UNIQUE (A), KEY (A), CHECK (A > 0), PRIMARY KEY (A), UNIQUE KEY (A))",
            "SELECT INDEX_NAME, TABLE_NAME FROM INFORMATION_SCHEMA.INDEXES WHERE TABLE_NAME = 'u' ORDER BY CONSTRAINT_NAME",
            "SELECT CONSTRAINT_NAME, CONSTRAINT_TYPE FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS WHERE TABLE_NAME = 'u' ORDER BY CONSTRAINT_NAME",
            "CREATE TABLE V(A INT PRIMARY KEY, B INT, INDEX (B), UNIQUE (B), CONSTRAINT FK FOREIGN KEY (B) REFERENCES V(A), KEY (A, B))",
            "SELECT INDEX_NAME, TABLE_NAME FROM INFORMATION_SCHEMA.INDEXES WHERE TABLE_NAME = 'v'",
            "SELECT CONSTRAINT_NAME, CONSTRAINT_TYPE FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS WHERE TABLE_NAME = 'v' ORDER BY CONSTRAINT_NAME",
        ],
    );
}
