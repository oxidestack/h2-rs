//! `CAST(<CLOB> AS BLOB)` and the other conversions between character and binary large objects
//! (TestLob.testConvert), as H2 2.3.230 answers them (checked against tools/h2-2.3.230.jar): a CLOB converts to
//! binary strings through its UTF-8 bytes, a BLOB to a CLOB by decoding UTF-8 (a malformed byte becomes U+FFFD),
//! and a BLOB does not convert to a character string (22018).

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

/// `id|<hex of the bytes>` per row, `null` for SQL NULL.
fn hex_rows(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    (0..rs.row_count())
        .map(|r| match rs.get_bytes(r, 1) {
            Some(b) => {
                format!("{}|{}", rs.get_string(r, 0).unwrap(), b.iter().map(|x| format!("{x:02x}")).collect::<String>())
            }
            None => format!("{}|null", rs.get_string(r, 0).unwrap()),
        })
        .collect()
}

fn strings(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    (0..rs.row_count())
        .map(|r| {
            (0..rs.columns().len())
                .map(|c| rs.get_string(r, c).unwrap_or_else(|| "null".into()))
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

fn setup(url: &str) -> JdbcConnection {
    let c = JdbcConnection::connect(url, "sa", "").unwrap();
    let mut s = c.create_statement();
    ok(&mut s, "CREATE TABLE T(ID INT, D CLOB, B BLOB)");
    ok(&mut s, "INSERT INTO T VALUES (1, '', X'')");
    ok(&mut s, "INSERT INTO T VALUES (2, 'abc', X'616263')");
    ok(&mut s, "INSERT INTO T VALUES (3, 'h\u{e9}llo \u{4e2d}', X'00ff')");
    ok(&mut s, "INSERT INTO T VALUES (4, NULL, NULL)");
    c
}

#[test]
fn a_clob_casts_to_binary_strings_through_its_utf8_bytes() {
    let dir = tempfile::tempdir().unwrap();
    for url in ["jdbc:h2:mem:cast_clob_blob".to_string(), format!("jdbc:h2:{}/db", dir.path().display())] {
        let c = setup(&url);
        let mut s = c.create_statement();
        assert_eq!(
            hex_rows(&mut s, "SELECT ID, CAST(D AS BLOB) FROM T ORDER BY ID"),
            ["1|", "2|616263", "3|68c3a96c6c6f20e4b8ad", "4|null"]
        );
        assert_eq!(
            hex_rows(&mut s, "SELECT ID, CAST(D AS BINARY VARYING) FROM T ORDER BY ID"),
            ["1|", "2|616263", "3|68c3a96c6c6f20e4b8ad", "4|null"]
        );
        assert_eq!(
            strings(&mut s, "SELECT ID, CAST(D AS BLOB) IS NULL FROM T ORDER BY ID"),
            ["1|FALSE", "2|FALSE", "3|FALSE", "4|TRUE"]
        );
        assert_eq!(
            strings(&mut s, "SELECT ID, LENGTH(CAST(D AS BLOB)), OCTET_LENGTH(CAST(D AS BLOB)) FROM T ORDER BY ID"),
            ["1|0|0", "2|3|3", "3|7|10", "4|null|null"]
        );
        // getString of a BLOB column answers the UTF-8 text, as TestLob.testConvert reads the empty one
        assert_eq!(strings(&mut s, "SELECT CAST(D AS BLOB) FROM T WHERE ID = 3"), ["h\u{e9}llo \u{4e2d}"]);
        assert_eq!(strings(&mut s, "SELECT CAST(D AS BLOB) FROM T WHERE ID = 1"), [""]);
    }
}

#[test]
fn literal_clobs_and_the_lengths_of_the_target_type() {
    let c = JdbcConnection::connect("jdbc:h2:mem:cast_clob_blob2", "sa", "").unwrap();
    let mut s = c.create_statement();
    for (sql, want) in [
        ("SELECT 0, CAST(CAST('abc' AS CLOB) AS BLOB)", "0|616263"),
        ("SELECT 0, CAST(CAST('abc' AS CLOB) AS VARBINARY)", "0|616263"),
        ("SELECT 0, CAST(CAST('h\u{e9}llo' AS CLOB) AS BLOB)", "0|68c3a96c6c6f"),
        ("SELECT 0, CAST(CAST('616263' AS CLOB) AS BINARY)", "0|36"),
        ("SELECT 0, CAST(CAST('xyz' AS CLOB) AS VARBINARY(2))", "0|7879"),
        ("SELECT 0, CAST(CAST('a' AS CLOB) AS BINARY(3))", "0|610000"),
        ("SELECT 0, CAST(CAST('a' AS CLOB) AS BLOB(1))", "0|61"),
        ("SELECT 0, CAST(CAST('abc' AS VARCHAR) AS BLOB)", "0|616263"),
    ] {
        assert_eq!(hex_rows(&mut s, sql), [want], "{sql}");
    }
}

#[test]
fn a_blob_casts_to_a_clob_by_decoding_utf8_and_not_to_a_varchar() {
    let c = setup("jdbc:h2:mem:cast_clob_blob3");
    let mut s = c.create_statement();
    assert_eq!(
        strings(&mut s, "SELECT ID, CAST(B AS CLOB) FROM T ORDER BY ID"),
        ["1|", "2|abc", "3|\u{0}\u{fffd}", "4|null"]
    );
    assert_eq!(strings(&mut s, "SELECT CAST(CAST(X'616263' AS BLOB) AS CLOB)"), ["abc"]);
    assert_eq!(strings(&mut s, "SELECT CAST(X'616263' AS CLOB)"), ["abc"]);
    for sql in ["SELECT ID, CAST(CAST(D AS BLOB) AS VARCHAR) FROM T", "SELECT CAST(CAST(X'616263' AS BLOB) AS VARCHAR)"]
    {
        let e = s.execute(sql).unwrap_err();
        assert_eq!(e.error_code, 22018, "{sql}: {}", e.message());
        assert!(e.message().contains("BINARY LARGE OBJECT to CHARACTER VARYING"), "{}", e.message());
    }
}
