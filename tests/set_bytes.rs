//! `JdbcPreparedStatement.setBytes`: a `byte[]` parameter is a `VARBINARY` value (`ValueVarbinary.get`), `null` is
//! `NULL`. Rows bound here read in H2 as the same rows H2 wrote from `X'..'` literals (also `VARBINARY` values).

mod common;

use common::{h2_tool, path_str};
use h2database::jdbc::JdbcConnection;

const CREATE: &str = "CREATE TABLE T(ID INT PRIMARY KEY, FIXED BINARY(4), VAR VARBINARY(8), B BLOB)";
const SELECT: &str =
    "SELECT ID, RAWTOHEX(FIXED), RAWTOHEX(VAR), RAWTOHEX(B), OCTET_LENGTH(FIXED), OCTET_LENGTH(VAR) FROM T ORDER BY ID";

/// Each row's (FIXED, VAR, BLOB) operand.
const ROWS: [[Option<&[u8]>; 3]; 3] = [
    [Some(&[0xab, 0xcd]), Some(&[0x00, 0xff, 0x10]), Some(&[0xde, 0xad, 0xbe, 0xef])],
    [None, Some(&[]), None],
    [Some(&[1, 2, 3, 4]), None, Some(&[])],
];

fn literal(v: Option<&[u8]>) -> String {
    v.map_or("NULL".into(), |b| format!("X'{}'", b.iter().map(|x| format!("{x:02x}")).collect::<String>()))
}

#[test]
fn set_bytes_binds_varbinary_values_as_h2_does() {
    let dir = tempfile::tempdir().unwrap();
    let h2 = path_str(&dir.path().join("h2")).to_string();
    let mut statements = vec![CREATE.to_string()];
    for (id, [f, v, b]) in ROWS.iter().enumerate() {
        statements.push(format!("INSERT INTO T VALUES ({id}, {}, {}, {})", literal(*f), literal(*v), literal(*b)));
    }
    // too long for BINARY(4): 22001 in both
    statements.push("INSERT INTO T VALUES (9, X'0102030405', NULL, NULL)".into());
    let args: Vec<&str> =
        ["exec", h2.as_str(), "", ""].into_iter().chain(statements.iter().map(String::as_str)).collect();
    assert_eq!(h2_tool(&args), "count 0\ncount 1\ncount 1\ncount 1\nerror 22001\n");

    let rs_db = path_str(&dir.path().join("rs")).to_string();
    {
        let mut c = JdbcConnection::connect(&format!("jdbc:h2:{rs_db};DB_CLOSE_DELAY=0"), "", "").unwrap();
        c.create_statement().execute(CREATE).unwrap();
        let mut st = c.prepare_statement("INSERT INTO T VALUES (?, ?, ?, ?)").unwrap();
        for (id, row) in ROWS.iter().enumerate() {
            st.set_int(1, id as i32).unwrap();
            for (i, v) in row.iter().enumerate() {
                st.set_bytes(i as i32 + 2, v.map(<[u8]>::to_vec)).unwrap();
            }
            assert_eq!(st.execute_update().unwrap(), 1);
        }
        st.set_int(1, 9).unwrap();
        st.set_bytes(2, Some(vec![1, 2, 3, 4, 5])).unwrap();
        st.set_bytes(3, None).unwrap();
        st.set_bytes(4, None).unwrap();
        assert_eq!(st.execute_update().unwrap_err().error_code, 22001);
        let e = st.set_bytes(5, None).unwrap_err();
        assert_eq!(e.error_code, 90008);
        drop(st);
        c.close().unwrap();
    }
    let expected = h2_tool(&["sqlrw", &h2, "", "", SELECT]);
    assert_eq!(
        expected,
        "0\tabcd0000\t00ff10\tdeadbeef\t4\t3\n1\tnull\t\tnull\tnull\t0\n2\t01020304\tnull\t\t4\tnull\n"
    );
    assert_eq!(h2_tool(&["sqlrw", &rs_db, "", "", SELECT]), expected);
}
