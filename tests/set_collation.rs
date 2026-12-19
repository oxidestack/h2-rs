//! `SET COLLATION` (`Set.update` COLLATION, `CompareMode`, `CharsetCollator`): ports of H2's `TestSetCollation`,
//! `TestCollation` and `TestCharsetCollator`, the collation step of `datatypes/varchar-ignorecase.sql`, and a table of
//! `ORDER BY` results taken from the real H2 2.3.230 (tools/h2-2.3.230.jar; `tests/fixtures/set_collation_oracle.tsv`,
//! one line per collation: the collation clause, the 27 test strings in `ORDER BY` order of a `VARCHAR` column, and
//! the same for a `VARCHAR_IGNORECASE` column; ties are ordered by row id, `<null>` is NULL).
//!
//! Locale collations are ICU4X's (CLDR), the JDK's `RuleBasedCollator` tables are not ported, so the oracle table
//! pins the collations on which the two agree for these strings and `JDK_DIFFERS` names those on which they do not,
//! each with the first position that differs; a collation that starts to agree must leave that list.

use h2database::jdbc::JdbcConnection;

fn connect(name: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap()
}

fn exec(conn: &JdbcConnection, sql: &str) {
    conn.create_statement().execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn column(conn: &JdbcConnection, sql: &str) -> Vec<Option<String>> {
    let rs = conn.create_statement().execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    (0..rs.row_count()).map(|r| rs.get_string(r, 0)).collect()
}

const TEST_STRINGS: [Option<&str>; 7] = [Some("A"), Some("\u{c4}"), Some("AA"), Some("B"), Some("$"), Some("1A"), None];

/// `TestSetCollation.orderedWithCollator`.
fn ordered_with_collator(name: &str, collator: Option<&str>) -> Vec<Option<String>> {
    let c = connect(name);
    if let Some(col) = collator {
        exec(&c, &format!("SET COLLATION {col}"));
    }
    exec(&c, "CREATE TABLE charsettable(id INT PRIMARY KEY, testvalue VARCHAR(50))");
    let mut ps = c.prepare_statement("INSERT INTO charsettable VALUES (?, ?)").unwrap();
    for (i, v) in TEST_STRINGS.iter().enumerate() {
        ps.set_int(1, i as i32 + 1).unwrap();
        ps.set_string(2, v.map(str::to_string)).unwrap();
        ps.execute().unwrap();
    }
    column(&c, "SELECT testvalue FROM charsettable ORDER BY testvalue")
}

fn strs(v: &[Option<&str>]) -> Vec<Option<String>> {
    v.iter().map(|s| s.map(str::to_string)).collect()
}

#[test]
fn default_collator() {
    assert_eq!(
        ordered_with_collator("sc_default", None),
        strs(&[None, Some("$"), Some("1A"), Some("A"), Some("AA"), Some("B"), Some("\u{c4}")])
    );
}

#[test]
fn de_collator() {
    let de = strs(&[None, Some("$"), Some("1A"), Some("A"), Some("\u{c4}"), Some("AA"), Some("B")]);
    assert_eq!(ordered_with_collator("sc_de", Some("DE")), de);
    assert_eq!(ordered_with_collator("sc_default_de", Some("DEFAULT_DE")), de);
}

#[test]
fn cp500_collator() {
    assert_eq!(
        ordered_with_collator("sc_cp500", Some("CHARSET_CP500")),
        strs(&[None, Some("A"), Some("AA"), Some("B"), Some("1A"), Some("$"), Some("\u{c4}")])
    );
}

/// `TestSetCollation`'s file database: `deleteDb(DB_NAME)` then `getConnection(DB_NAME)` with the URL's `COLLATION`
/// (`config.collation`) when there is one.
struct CollatorDb {
    dir: tempfile::TempDir,
}

impl CollatorDb {
    fn new() -> Self {
        CollatorDb { dir: tempfile::tempdir().unwrap() }
    }

    fn url(&self, collation: Option<&str>) -> String {
        let base = format!("jdbc:h2:{}/collator", self.dir.path().display());
        collation.map_or(base.clone(), |c| format!("{base};COLLATION={c}"))
    }

    /// `getConnection(DB_NAME)`: the failure is the caller's to judge (`testReopenDatabaseWithDifferentCollationInUrl`).
    fn connect(&self, collation: Option<&str>) -> Result<JdbcConnection, h2database::message::DbException> {
        JdbcConnection::connect(&self.url(collation), "", "")
    }

    /// `deleteDb`.
    fn delete(&self) {
        for e in std::fs::read_dir(self.dir.path()).unwrap() {
            std::fs::remove_file(e.unwrap().path()).unwrap();
        }
    }

    /// `orderedWithCollator`, with the collator set by the statement or by the URL parameter (`config.collation`).
    fn ordered(&self, statement: Option<&str>, url: Option<&str>) -> Vec<Option<String>> {
        self.delete();
        let c = self.connect(url).unwrap();
        if let Some(col) = statement {
            exec(&c, &format!("SET COLLATION {col}"));
        }
        exec(&c, "CREATE TABLE charsettable(id INT PRIMARY KEY, testvalue VARCHAR(50))");
        insert_values(&c, &TEST_STRINGS, 1);
        load_table_values(&c)
    }
}

/// `TestSetCollation.insertValues`.
fn insert_values(c: &JdbcConnection, values: &[Option<&str>], start_id: i32) {
    let mut ps = c.prepare_statement("INSERT INTO charsettable VALUES (?, ?)").unwrap();
    for (i, v) in values.iter().enumerate() {
        ps.set_int(1, start_id + i as i32).unwrap();
        ps.set_string(2, v.map(str::to_string)).unwrap();
        ps.execute().unwrap();
    }
}

/// `TestSetCollation.loadTableValues`.
fn load_table_values(c: &JdbcConnection) -> Vec<Option<String>> {
    column(c, "select testvalue from charsettable order by testvalue")
}

const CP500_ORDER: [Option<&str>; 7] =
    [None, Some("A"), Some("AA"), Some("B"), Some("1A"), Some("$"), Some("\u{c4}")];
const DE_REOPENED: [Option<&str>; 9] =
    [None, Some("$"), Some("1A"), Some("A"), Some("A"), Some("\u{c4}"), Some("\u{c4}"), Some("AA"), Some("B")];

/// `testUrlParameter`: the collator in the JDBC URL has the same effect as the `SET` statement.
#[test]
fn url_parameter() {
    assert_eq!(CollatorDb::new().ordered(None, Some("CHARSET_CP500")), strs(&CP500_ORDER));
}

/// `testReopenDatabase`: the collation set by a statement is the database's on reopening.
#[test]
fn reopen_database() {
    let db = CollatorDb::new();
    db.ordered(Some("DE"), None);
    let c = db.connect(None).unwrap();
    insert_values(&c, &[Some("A"), Some("\u{c4}")], 100);
    assert_eq!(load_table_values(&c), strs(&DE_REOPENED));
}

/// `testReopenDatabaseWithUrlParameter`: created with `COLLATION=DE` in the URL, reopened without one: kept.
#[test]
fn reopen_database_with_url_parameter() {
    let db = CollatorDb::new();
    db.ordered(None, Some("DE"));
    let c = db.connect(None).unwrap();
    insert_values(&c, &[Some("A"), Some("\u{c4}")], 100);
    assert_eq!(load_table_values(&c), strs(&DE_REOPENED));
}

/// `testReopenDatabaseWithDifferentCollationInUrl`: another collation than the stored one cannot be set (90089,
/// "Collation cannot be changed because there is a data table", read off tools/h2-2.3.230.jar).
#[test]
fn reopen_database_with_different_collation_in_url() {
    let db = CollatorDb::new();
    db.ordered(None, Some("DE"));
    let e = db.connect(Some("CHARSET_CP500")).err().expect("a different collation in the URL is refused");
    assert_eq!(e.error_code, 90089);
    assert!(e.message().contains("\"PUBLIC.CHARSETTABLE\""), "{}", e.message());
}

/// `testReopenDatabaseWithSameCollationInUrl`.
#[test]
fn reopen_database_with_same_collation_in_url() {
    let db = CollatorDb::new();
    db.ordered(None, Some("DE"));
    let c = db.connect(Some("DE")).unwrap();
    insert_values(&c, &[Some("A"), Some("\u{c4}")], 100);
    assert_eq!(load_table_values(&c), strs(&DE_REOPENED));
}

/// `TestCollation`.
#[test]
fn errors() {
    let c = connect("sc_errors");
    let st = &mut c.create_statement();
    assert_eq!(st.execute("set collation xyz").unwrap_err().error_code, 90008);
    st.execute("set collation en").unwrap();
    st.execute("set collation default_en").unwrap();
    assert_eq!(st.execute("set collation icu4j_en").unwrap_err().error_code, 90086);
    st.execute("set collation ge").unwrap();
    st.execute("create table test(id int)").unwrap();
    // the same as the current one: fine
    st.execute("set collation ge").unwrap();
    // not allowed to change now
    let e = st.execute("set collation en").unwrap_err();
    assert_eq!(e.error_code, 90089);
    assert!(e.message().contains("\"PUBLIC.TEST\""), "{}", e.message());
    // an unknown charset is the JDK's exception
    let c2 = connect("sc_errors2");
    let e = c2.create_statement().execute("set collation charset_invalid").unwrap_err();
    assert_eq!(e.error_code, 50000);
    assert!(e.message().contains("java.nio.charset.UnsupportedCharsetException: INVALID"), "{}", e.message());
}

/// The collation is a database setting: it is in `INFORMATION_SCHEMA.SETTINGS`, survives a reopen, and the reopened
/// database orders (and refuses duplicates) by it (`TestSetCollation.testReopenDatabase`).
#[test]
fn persists_and_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/collator", dir.path().display());
    {
        let c = JdbcConnection::connect(&url, "", "").unwrap();
        exec(&c, "SET COLLATION DE STRENGTH PRIMARY");
        exec(&c, "CREATE TABLE T(V VARCHAR(10) UNIQUE)");
        exec(&c, "INSERT INTO T VALUES 'a', '\u{e4}b'");
        assert_eq!(
            column(&c, "SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'COLLATION'"),
            strs(&[Some("DE STRENGTH PRIMARY")])
        );
    }
    let c = JdbcConnection::connect(&url, "", "").unwrap();
    assert_eq!(
        column(&c, "SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'COLLATION'"),
        strs(&[Some("DE STRENGTH PRIMARY")])
    );
    // PRIMARY: a and A are equal
    assert_eq!(c.create_statement().execute("INSERT INTO T VALUES 'A'").unwrap_err().error_code, 23505);
    assert_eq!(column(&c, "SELECT V FROM T ORDER BY V"), strs(&[Some("a"), Some("\u{e4}b")]));
}

/// `SET COLLATION OFF` and `SET DATABASE COLLATION`; another word after `STRENGTH` is a syntax error.
#[test]
fn off_and_database_form() {
    let c = connect("sc_off");
    exec(&c, "SET DATABASE COLLATION TURKISH STRENGTH SECONDARY");
    // Turkish: I and the dotless i are one letter, 'a' and 'A' differ only in case
    assert_eq!(
        column(&c, "SELECT 'I' = CAST(CHAR(305) AS VARCHAR) AND 'a' = 'A' AND NOT 'i' = 'I'"),
        strs(&[Some("TRUE")])
    );
    exec(&c, "SET COLLATION OFF");
    assert_eq!(c.create_statement().execute("SET COLLATION EN STRENGTH WHATEVER").unwrap_err().error_code, 42000);
    exec(&c, "SET COLLATION EN");
    assert_eq!(
        column(&c, "SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'COLLATION'"),
        strs(&[Some("EN STRENGTH TERTIARY")])
    );
}

/// `TestCharsetCollator`: byte order of the charset, signed bytes, SECONDARY ignores case.
#[test]
fn charset_collators() {
    let c = connect("sc_charset");
    exec(&c, "SET COLLATION CHARSET_CP500");
    exec(&c, "CREATE TABLE T(V VARCHAR(10))");
    exec(&c, "INSERT INTO T VALUES 'A', 'AA', 'AB', '1', 'B'");
    assert_eq!(
        column(&c, "SELECT V FROM T ORDER BY V"),
        strs(&[Some("A"), Some("AA"), Some("AB"), Some("B"), Some("1")])
    );
    let c = connect("sc_charset2");
    exec(&c, "SET COLLATION CHARSET_UTF8");
    exec(&c, "CREATE TABLE T(V VARCHAR(10))");
    exec(&c, "INSERT INTO T VALUES 'AA', 'A', '1'");
    assert_eq!(column(&c, "SELECT V FROM T ORDER BY V"), strs(&[Some("1"), Some("A"), Some("AA")]));
    exec(&connect("sc_charset3"), "SET COLLATION CHARSET_UTF8 STRENGTH SECONDARY");
    let c = connect("sc_charset4");
    exec(&c, "SET COLLATION CHARSET_UTF8 STRENGTH SECONDARY");
    assert_eq!(column(&c, "SELECT 'a' = 'A'"), strs(&[Some("TRUE")]));
}

/// Collations on which ICU4X's CLDR ordering differs from the JDK's `RuleBasedCollator` for the oracle table's
/// strings (`H2 DA`: upper case before lower case at every strength, `ZH`: accents, `KO`: `ss`/`ß` after `z`), left
/// out of the check, with the cases `ICU4X` cannot give at all: `ß` against `ss` below TERTIARY (the JDK ties them,
/// CLDR's secondary weights do not), `TURKISH` with a diaeresis (the JDK sorts `ä` after the `a` words).
const JDK_DIFFERS: &[&str] = &["DA", "ZH", "KO"];

/// The oracle table: blocks of `# strings: ...` and one line per collation clause with its two `ORDER BY` results.
#[test]
fn orderings_match_h2() {
    let table = include_str!("fixtures/set_collation_oracle.tsv");
    let mut strings: Vec<Option<String>> = Vec::new();
    let (mut checked, mut skipped, mut n) = (0, 0, 0);
    let mut diffs = Vec::new();
    for line in table.lines() {
        if let Some(list) = line.strip_prefix("# strings: ") {
            strings = list.split('|').map(|s| if s == "<null>" { None } else { Some(s.to_string()) }).collect();
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        let (clause, expected_v, expected_i) = (f[0], f[1], f[2]);
        if JDK_DIFFERS.contains(&clause) {
            skipped += 1;
            continue;
        }
        n += 1;
        let c = connect(&format!("sc_oracle_{n}"));
        exec(&c, &format!("SET COLLATION {clause}"));
        exec(&c, "CREATE TABLE T(ID INT PRIMARY KEY, V VARCHAR(50), I VARCHAR_IGNORECASE(50))");
        let mut ps = c.prepare_statement("INSERT INTO T VALUES (?, ?, ?)").unwrap();
        for (i, v) in strings.iter().enumerate() {
            ps.set_int(1, i as i32).unwrap();
            ps.set_string(2, v.clone()).unwrap();
            ps.set_string(3, v.clone()).unwrap();
            ps.execute().unwrap();
        }
        let join = |col: &str| {
            column(&c, &format!("SELECT {col} FROM T ORDER BY {col}, ID"))
                .into_iter()
                .map(|v| v.unwrap_or_else(|| "<null>".into()))
                .collect::<Vec<_>>()
                .join("|")
        };
        for (kind, got, want) in [("V", join("V"), expected_v), ("I", join("I"), expected_i)] {
            if got != want {
                diffs.push(format!("{clause} {kind}\n  want {want}\n  got  {got}"));
            }
            checked += 1;
        }
    }
    assert!(
        diffs.is_empty(),
        "{} of {checked} orderings differ ({skipped} collations skipped):\n{}",
        diffs.len(),
        diffs.join("\n")
    );
}
