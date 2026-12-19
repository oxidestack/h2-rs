//! Without `DB_CLOSE_DELAY` a file database closes with its last connection, as H2 2.3.230's does
//! (`Database.closeDelay` has no initializer, `engine/Database.java:180`, so it is 0; the last session's close
//! closes the database, `:1076`). Confirmed on `tools/h2-2.3.230.jar` in two JVMs: JVM A opens a
//! fresh file database with no URL settings, creates a table, closes the connection and stays alive; JVM B then
//! opens the same file and reads the table (`second open ok 0`): the file lock was released at the close.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn count(st: &mut JdbcStatement, table: &str) -> String {
    assert!(st.execute(&format!("SELECT COUNT(*) FROM {table}")).unwrap());
    st.get_result_set().unwrap().get_string(0, 0).unwrap()
}

#[test]
fn a_fresh_file_database_opens_twice_in_sequence_with_no_url_settings() {
    let dir = std::env::temp_dir().join(format!("h2rs-file-close-{}", std::process::id()));
    let url = format!("jdbc:h2:file:{}/db", dir.display());
    {
        let mut c = JdbcConnection::connect(&url, "sa", "").unwrap();
        let mut st = c.create_statement();
        assert!(!st.execute("CREATE TABLE T(ID INT)").unwrap());
        assert!(!st.execute("INSERT INTO T VALUES (1)").unwrap());
        // the rows of a NOT PERSISTENT table are not in the file: a database kept open in the process would still hold them
        assert!(!st.execute("CREATE MEMORY TABLE VOL(ID INT) NOT PERSISTENT").unwrap());
        assert!(!st.execute("INSERT INTO VOL VALUES (1)").unwrap());
        c.close().unwrap();
    }
    {
        let mut c = JdbcConnection::connect(&url, "sa", "").unwrap();
        let mut st = c.create_statement();
        assert_eq!(count(&mut st, "T"), "1");
        assert_eq!(count(&mut st, "VOL"), "0", "the first database was closed, not kept");
        c.close().unwrap();
    }
    std::fs::remove_dir_all(&dir).ok();
}
