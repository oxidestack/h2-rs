//! `SET MAX_OPERATION_MEMORY` (`Set.update` MAX_OPERATION_MEMORY), as H2 2.3.230 answers it (checked against
//! tools/h2-2.3.230.jar on a file): a value of 0 or more is accepted (a string is converted,
//! a non-number is 22018), a negative one is 90008, a user without admin rights gets 90040, and nothing is stored: the
//! setting is not persistent and not in `INFORMATION_SCHEMA.SETTINGS`. TestBigResult.testLargeUpdateDelete sets 4096
//! and then updates and deletes a table with 10000 rows.

use h2database::jdbc::JdbcConnection;

#[test]
fn set_answers_as_h2_and_is_not_stored() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/opmem", dir.path().display());
    let mut c = JdbcConnection::connect(&format!("{url};MAX_OPERATION_MEMORY=10000"), "sa", "").unwrap();
    let mut st = c.create_statement();
    assert_eq!(st.execute_update("SET MAX_OPERATION_MEMORY 4096").unwrap(), 0);
    let e = st.execute_update("SET MAX_OPERATION_MEMORY -1").unwrap_err();
    assert_eq!(e.error_code, 90008, "{}", e.message());
    assert!(e.message().contains("Invalid value \"-1\" for parameter \"MAX_OPERATION_MEMORY\""), "{}", e.message());
    assert_eq!(st.execute_update("SET MAX_OPERATION_MEMORY '7'").unwrap(), 0);
    let e = st.execute_update("SET MAX_OPERATION_MEMORY 'x'").unwrap_err();
    assert_eq!(e.error_code, 22018, "{}", e.message());
    assert_eq!(st.execute_update("SET MAX_OPERATION_MEMORY 0").unwrap(), 0);
    let rs = st.execute_query("SELECT COUNT(*) FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME LIKE 'MAX_OP%'").unwrap();
    assert_eq!(rs.get_string(0, 0).unwrap(), "0");
    assert_eq!(st.execute_update("SET MAX_OPERATION_MEMORY 4096").unwrap(), 0);
    assert_eq!(st.execute_update("CREATE TABLE TEST AS SELECT * FROM SYSTEM_RANGE(1, 10000)").unwrap(), 0);
    assert_eq!(st.execute_update("UPDATE TEST SET X=X+1").unwrap(), 10000);
    assert_eq!(st.execute_update("DELETE FROM TEST").unwrap(), 10000);
    st.execute_update("CREATE USER U PASSWORD 'p'").unwrap();
    let mut user = JdbcConnection::connect(&url, "U", "p").unwrap();
    assert_eq!(user.create_statement().execute("SET MAX_OPERATION_MEMORY 5").unwrap_err().error_code, 90040);
    user.close().unwrap();
    c.close().unwrap();
}
