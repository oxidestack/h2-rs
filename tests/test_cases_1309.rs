//! `TestCases.testTruncateConstraintsDisabled`: `MVTable.canTruncate()` refuses TRUNCATE of a
//! referenced table only while both the table's own `ALTER TABLE ... SET REFERENTIAL_INTEGRITY` flag and the
//! database's `SET REFERENTIAL_INTEGRITY` are on. Statements and expected codes are the Java test's.

use h2database::engine::session::SessionLocal;

#[test]
fn truncate_of_a_referenced_table_follows_the_referential_integrity_flags() {
    let mut s = SessionLocal::open("jdbc:h2:mem:truncate_ri", "", "").unwrap();
    let code = |s: &mut SessionLocal, sql: &str| s.execute_internal(sql).err().map(|e| e.error_code);
    s.execute_internal("create table parent(id identity) as select 0").unwrap();
    s.execute_internal("create table child(id identity, parent int references parent(id)) as select 0, 0").unwrap();
    assert_eq!(code(&mut s, "truncate table parent"), Some(90106)); // CANNOT_TRUNCATE_1
    assert_eq!(code(&mut s, "delete from parent"), Some(23503)); // REFERENTIAL_INTEGRITY_VIOLATED_CHILD_EXISTS_1
    s.execute_internal("alter table parent set referential_integrity false").unwrap();
    s.execute_internal("delete from parent").unwrap();
    s.execute_internal("truncate table parent").unwrap();
    s.execute_internal("alter table parent set referential_integrity true").unwrap();
    assert_eq!(code(&mut s, "truncate table parent"), Some(90106));
    s.execute_internal("set referential_integrity false").unwrap();
    s.execute_internal("truncate table parent").unwrap();
    s.close().unwrap();
}

/// `TestCases.testAlterTableReconnect`'s first half: an ALTER TABLE that fails while copying the rows drops the
/// copy again, and the copy shares the identity sequence with the table, which must survive.
#[test]
fn a_failed_alter_table_copy_keeps_the_identity_sequence() {
    let dir = std::env::temp_dir().join(format!("h2rs-alter-reconnect-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("jdbc:h2:{}/cases", dir.display());
    let mut s = SessionLocal::open(&url, "", "").unwrap();
    s.execute_internal("create table test(id identity)").unwrap();
    s.execute_internal("insert into test values(1)").unwrap();
    let e = s.execute_internal("alter table test add column name varchar not null").err().unwrap();
    assert_eq!(e.error_code, 23502); // NULL_NOT_ALLOWED
    s.close().unwrap();
    let mut s = SessionLocal::open(&url, "", "").unwrap();
    let r = s.execute_internal_query("select * from test");
    assert!(r.is_ok(), "{:?}", r.err().map(|e| e.error_code));
    s.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// `TestCases.testCollation`: LIKE compares characters through the collator (`CompareModeDefault.equalsChars`), so
/// at PRIMARY strength `He%` matches `Hello` and `HELLO` (the index range scan stays valid).
#[test]
fn like_compares_characters_through_the_collator() {
    let mut s = SessionLocal::open("jdbc:h2:mem:like_collation", "", "").unwrap();
    s.execute_internal("SET COLLATION ENGLISH STRENGTH PRIMARY").unwrap();
    s.execute_internal("CREATE TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR(255))").unwrap();
    s.execute_internal("INSERT INTO TEST VALUES(1, 'Hello'), (2, 'World'), (3, 'WORLD'), (4, 'HELLO')").unwrap();
    for index in [false, true] {
        if index {
            s.execute_internal("create index idxname on test(name)").unwrap();
        }
        let r = s.execute_internal_query("select name from test where name like 'He%'").unwrap();
        assert_eq!(r.rows.len(), 2, "index: {index}");
    }
    s.close().unwrap();
}

/// `TestCases.testExecuteTrace`: the statement's own `{1: 'Hello', 2: 'World'}` parameter values.
#[test]
fn a_statement_carries_its_parameter_values() {
    let mut s = SessionLocal::open("jdbc:h2:mem:exec_trace", "", "").unwrap();
    let r = s.execute_internal_query("SELECT ? FROM DUAL {1: 'Hello'}").unwrap();
    assert_eq!(r.rows.len(), 1);
    let r = s.execute_internal_query("SELECT ? FROM DUAL UNION ALL SELECT ? FROM DUAL {1: 'Hello', 2:'World' }").unwrap();
    assert_eq!(r.rows.len(), 2);
    // Parameter.checkSet; an index outside the statement's parameters is a syntax error
    assert_eq!(s.execute_internal_query("SELECT ?, ? FROM DUAL {1: 'Hello'}").err().map(|e| e.error_code), Some(90012));
    assert_eq!(s.execute_internal_query("SELECT ? FROM DUAL {2: 'Hello'}").err().map(|e| e.error_code), Some(42000));
    s.close().unwrap();
}

/// `TestCases.testDependencies` without its `create alias ... as 'java source'` part (which a Rust engine cannot
/// run; the method is in skip.txt): the statements that need no Java, verbatim.
#[test]
fn dependencies_without_the_java_alias() {
    let mut s = SessionLocal::open("jdbc:h2:mem:dependencies", "", "").unwrap();
    // avoid endless recursion when adding dependencies
    s.execute_internal("create table test(id int primary key, parent int)").unwrap();
    s.execute_internal("alter table test add constraint test check (select count(*) from test) < 10").unwrap();
    s.execute_internal("create table b()").unwrap();
    s.execute_internal("drop table b").unwrap();
    s.execute_internal("drop table test").unwrap();
    // ensure trying to reference the table fails (otherwise re-opening the database is not possible)
    s.execute_internal("create table test(id int primary key)").unwrap();
    let e = s
        .execute_internal("alter table test alter column id set default ifnull((select max(id) from test)+1, 0)")
        .err()
        .expect("COLUMN_IS_REFERENCED_1");
    assert_eq!(e.error_code, 90083);
    s.execute_internal("drop table test").unwrap();
    s.close().unwrap();
}
