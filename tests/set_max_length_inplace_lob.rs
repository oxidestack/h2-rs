//! `SET MAX_LENGTH_INPLACE_LOB` (`Set.update` MAX_LENGTH_INPLACE_LOB), as H2 2.3.230 answers it (checked against
//! tools/h2-2.3.230.jar, in memory and on a file): a value of 0 or more is stored as a persisted setting, a negative
//! one is 90008, a string is converted (a non-number is 22018). TestLob.testConcurrentRemoveRead sets it to 5.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn rows(st: &mut JdbcStatement) -> Vec<String> {
    assert!(st.execute("SELECT SETTING_NAME || '=' || SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME LIKE 'MAX_LENGTH%'").unwrap());
    let rs = st.get_result_set().unwrap();
    (0..rs.row_count()).map(|r| rs.get_string(r, 0).unwrap()).collect()
}

#[test]
fn set_answers_as_h2_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/lob", dir.path().display());
    let mut c = JdbcConnection::connect(&url, "sa", "").unwrap();
    let mut st = c.create_statement();
    assert_eq!(st.execute_update("set max_length_inplace_lob 5").unwrap(), 0);
    let e = st.execute_update("set max_length_inplace_lob -1").unwrap_err();
    assert_eq!(e.error_code, 90008, "{}", e.message());
    assert!(e.message().contains("Invalid value \"-1\" for parameter \"MAX_LENGTH_INPLACE_LOB\""), "{}", e.message());
    assert_eq!(st.execute_update("SET MAX_LENGTH_INPLACE_LOB 0").unwrap(), 0);
    assert_eq!(st.execute_update("SET MAX_LENGTH_INPLACE_LOB '7'").unwrap(), 0);
    let e = st.execute_update("SET MAX_LENGTH_INPLACE_LOB 'x'").unwrap_err();
    assert_eq!(e.error_code, 22018, "{}", e.message());
    assert_eq!(st.execute_update("SET MAX_LENGTH_INPLACE_LOB 2147483647").unwrap(), 0);
    assert_eq!(st.execute_update("SET MAX_LENGTH_INPLACE_LOB 5").unwrap(), 0);
    assert_eq!(rows(&mut st), ["MAX_LENGTH_INPLACE_LOB=5"]);
    c.close().unwrap();

    let c = JdbcConnection::connect(&url, "sa", "").unwrap();
    let mut st = c.create_statement();
    assert_eq!(rows(&mut st), ["MAX_LENGTH_INPLACE_LOB=5"]);
}
