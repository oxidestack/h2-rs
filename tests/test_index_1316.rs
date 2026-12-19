//! `TestIndex.testEnumIndex` of H2 2.3.230, which returns for `config.memory || config.networked`
//! (`TestIndex.java:761`). Statements and assertions are the Java's; TestIndex ran embedded against
//! tools/h2-2.3.230.jar and passed.

use h2database::jdbc::JdbcConnection;

/// `TestIndex.testEnumIndex` (`:761`, returns for `config.memory || config.networked`; the file run of the embedded
/// config): an `ENUM` column in a primary key survives the reopen, `DELETE` by it and `DROP TABLE` work.
#[test]
fn test_enum_index() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/index;DB_CLOSE_DELAY=0", dir.path().display());
    let mut conn = JdbcConnection::connect(&url, "", "").unwrap();
    let mut stat = conn.create_statement();
    stat.execute("CREATE TABLE TEST(ID INT, V ENUM('A', 'B'), CONSTRAINT PK PRIMARY KEY(ID, V))").unwrap();
    stat.execute("INSERT INTO TEST VALUES (1, 'A'), (2, 'B')").unwrap();
    conn.close().unwrap();
    let mut conn = JdbcConnection::connect(&url, "", "").unwrap();
    let mut stat = conn.create_statement();
    stat.execute("DELETE FROM TEST WHERE V = 'A'").unwrap();
    stat.execute("DROP TABLE TEST").unwrap();
    conn.close().unwrap();
}
