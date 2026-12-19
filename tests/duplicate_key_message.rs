//! `MVSecondaryIndex.checkUnique` reports the index row that already holds the key, as H2 2.3.230 prints it
//! (`getDuplicateKeyException(k.toString())`): `DefaultRow.toString()` of a several-column index row,
//! `( /* key:<existing row key> */ a, b)`, and `SimpleRowValue.toString()` of a one-column one, `( /* <key> */ v )`.
//! The multi-column form is what Keycloak 26.5.3 logs for a duplicate client on its dev-file database.

use h2database::jdbc::JdbcConnection;

#[test]
fn a_secondary_unique_index_reports_the_existing_row() {
    let c = JdbcConnection::connect("jdbc:h2:mem:duplicate_key_message", "", "").unwrap();
    let mut st = c.create_statement();
    st.execute_update(
        "CREATE TABLE CLIENT (ID VARCHAR(36) PRIMARY KEY, REALM_ID VARCHAR(36), CLIENT_ID VARCHAR(255), \
         CONSTRAINT UK_C UNIQUE (REALM_ID, CLIENT_ID))",
    )
    .unwrap();
    st.execute_update("CREATE TABLE T1 (ID INT PRIMARY KEY, NAME VARCHAR(10) UNIQUE)").unwrap();
    st.execute_update("INSERT INTO CLIENT VALUES ('a', 'r', 'one'), ('b', 'r', 'dup')").unwrap();
    st.execute_update("INSERT INTO T1 VALUES (1, 'x'), (2, 'y')").unwrap();

    let e = st.execute_update("INSERT INTO CLIENT VALUES ('c', 'r', 'dup')").unwrap_err();
    assert_eq!(e.error_code, 23505);
    let m = e.message();
    assert!(m.starts_with("Unique index or primary key violation: \"PUBLIC.UK_C_INDEX_"), "{m}");
    assert!(
        m.ends_with(
            " ON PUBLIC.CLIENT(REALM_ID NULLS FIRST, CLIENT_ID NULLS FIRST) VALUES ( /* key:2 */ 'r', 'dup')\"; \
             SQL statement:\nINSERT INTO CLIENT VALUES ('c', 'r', 'dup') [23505-230]"
        ),
        "{m}"
    );

    let e = st.execute_update("INSERT INTO T1 VALUES (3, 'y')").unwrap_err();
    assert_eq!(e.error_code, 23505);
    assert!(e.message().contains(" VALUES ( /* 2 */ 'y' )\""), "{}", e.message());
}
