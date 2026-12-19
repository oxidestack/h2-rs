//! `ResultSet.getString` of byte-string values against the real H2 2.3.230:
//! `ValueBinary.getString` / `ValueVarbinary.getString` / `ValueBlob.getString` are `new String(bytes, UTF_8)` (the
//! bytes as UTF-8 text, malformed input replaced the way `java.lang.String` replaces it), and
//! `ValueJavaObject.getString` throws 22018 ("JAVA_OBJECT to CHARACTER VARYING"). `CAST(... AS VARCHAR)` of a binary
//! value reads the same text (`Value.convertToVarchar`).

mod common;

use h2database::jdbc::{JdbcConnection, JdbcResultSet};

/// Every byte alone, then each byte from 0x80 up as a lead before a spread of second bytes and short tails: the
/// cases where Java's UTF-8 decoder and a strict one replace different spans.
fn values() -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = (0..=255u8).map(|b| vec![b]).collect();
    let seconds = [0x00, 0x41, 0x7f, 0x80, 0x8f, 0x90, 0x9f, 0xa0, 0xbf, 0xc0, 0xff];
    let tails: [&[u8]; 4] = [&[], &[0x80], &[0x80, 0x80], &[0xbf, 0x41]];
    for lead in 0x80..=0xffu8 {
        for second in seconds {
            for tail in tails {
                let mut v = vec![lead, second];
                v.extend_from_slice(tail);
                out.push(v);
            }
        }
    }
    out.push(Vec::new());
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn statements() -> Vec<String> {
    let rows: Vec<String> = values()
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = format!("X'{}'", hex(v));
            format!("({}, {x}, {x}, CAST({x} AS JAVA_OBJECT), CAST({x} AS BLOB))", i + 1)
        })
        .collect();
    // 600 bytes: past the in-place limit, so the BLOB lives in the LOB maps; it ends in a truncated sequence.
    let mut big = "c3a9".repeat(299);
    big.push_str("e282");
    vec![
        "CREATE TABLE T(ID INT PRIMARY KEY, B BINARY(4), V VARBINARY(4), J JAVA_OBJECT, L BLOB)".into(),
        format!("INSERT INTO T VALUES {}", rows.join(", ")),
        format!("INSERT INTO T VALUES (100000, NULL, NULL, NULL, X'{big}')"),
        "INSERT INTO T VALUES (100001, NULL, NULL, NULL, NULL)".into(),
        "SELECT ID, B, V, J, L FROM T ORDER BY ID".into(),
        "SELECT ID, CAST(B AS VARCHAR), CAST(V AS VARCHAR(2)) FROM T ORDER BY ID".into(),
    ]
}

fn cells(rs: &JdbcResultSet, out: &mut String) {
    for r in 0..rs.row_count() {
        let row: Vec<String> = (0..rs.columns().len())
            .map(|c| match rs.try_get_string(r, c) {
                Ok(None) => "null".into(),
                Ok(Some(s)) => hex(s.as_bytes()),
                Err(e) => format!("error {}", e.error_code),
            })
            .collect();
        out.push_str(&row.join("\t"));
        out.push('\n');
    }
}

#[test]
fn get_string_of_binary_values_is_h2s() {
    let statements = statements();
    let args: Vec<&str> = std::iter::once("getstring").chain(statements.iter().map(String::as_str)).collect();
    let want = common::h2_tool(&args);

    let c = JdbcConnection::connect("jdbc:h2:mem:binary_get_string", "", "").unwrap();
    let mut st = c.create_statement();
    let mut got = String::new();
    for sql in &statements {
        if st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())) {
            cells(st.get_result_set().unwrap(), &mut got);
        }
    }
    assert!(want.lines().count() > 10_000, "{}", want.lines().count());
    for (i, (g, w)) in got.lines().zip(want.lines()).enumerate() {
        assert_eq!(g, w, "line {i}");
    }
    assert_eq!(got.lines().count(), want.lines().count());
}

/// `getBytes` and `getString` of a BLOB in a file database, read back from the LOB maps after a reopen.
#[test]
fn a_stored_blob_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/db", dir.path().display());
    let big: Vec<u8> = "é".repeat(500).into_bytes();
    {
        let c = JdbcConnection::connect(&url, "sa", "sa").unwrap();
        let mut st = c.create_statement();
        st.execute_update("CREATE TABLE T(L BLOB)").unwrap();
        st.execute_update(&format!("INSERT INTO T VALUES (X'{}')", hex(&big))).unwrap();
    }
    let c = JdbcConnection::connect(&url, "sa", "sa").unwrap();
    let mut st = c.create_statement();
    assert!(st.execute("SELECT L FROM T").unwrap());
    let rs = st.get_result_set().unwrap();
    assert_eq!(rs.get_bytes(0, 0), Some(big));
    assert_eq!(rs.get_string(0, 0), Some("é".repeat(500)));
}
