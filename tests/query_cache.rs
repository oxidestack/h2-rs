//! `SessionLocal.queryCache`: `prepareLocal` hands out a cached command of the same SQL when it
//! was closed since, `QUERY_CACHE_SIZE` (default 8) bounds the cache, and a change of the database's meta id (DDL,
//! `SET`) empties it. Upstream's `TestQueryCache` runs through tests/h2_junit.rs; these are h2-rs's own checks of
//! which command comes back (a command handed out again shares its `canReuse` flag with the cached one).

use h2database::engine::session::SessionLocal;

fn open(name: &str, settings: &str) -> SessionLocal {
    SessionLocal::open(&format!("jdbc:h2:mem:{name}{settings}"), "", "").unwrap()
}

#[test]
fn a_closed_command_is_handed_out_again_an_open_one_is_not() {
    let mut s = open("qc_reuse", ";QUERY_CACHE_SIZE=10");
    s.execute_internal("CREATE TABLE TEST(ID INT, NAME VARCHAR)").unwrap();
    let sql = "SELECT COUNT(*) FROM TEST WHERE ID = ?";
    let a = s.prepare_command(sql).unwrap();
    // not closed yet: a second prepare parses again (Command.canReuse is false until close)
    let b = s.prepare_command(sql).unwrap();
    assert!(!a.can_reuse() && !b.can_reuse());
    // b replaced a in the cache; closing a does not make it the cached command
    a.close();
    b.close();
    let c = s.prepare_command(sql).unwrap();
    assert!(!b.can_reuse(), "the cache handed out b (reuse() cleared the flag b shares)");
    assert!(a.can_reuse(), "a is no longer cached");
    assert!(!c.can_reuse());
    // the cached command runs as a fresh one
    let r = s.execute_query(&c, &[h2database::value::Value::Integer(1)]).unwrap();
    assert_eq!(r.rows.len(), 1);
    s.close().unwrap();
}

#[test]
fn ddl_and_set_empty_the_cache() {
    let mut s = open("qc_meta", ";QUERY_CACHE_SIZE=10");
    s.execute_internal("CREATE TABLE TEST(ID INT)").unwrap();
    let sql = "SELECT * FROM TEST";
    let a = s.prepare_command(sql).unwrap();
    a.close();
    s.execute_internal("CREATE TABLE OTHER(ID INT)").unwrap();
    let b = s.prepare_command(sql).unwrap();
    assert!(a.can_reuse(), "DDL moved the meta id: a was dropped from the cache");
    b.close();
    // Set.update bumps the meta id too (Set.java:566)
    s.execute_internal("SET @V = 1").unwrap();
    let _c = s.prepare_command(sql).unwrap();
    assert!(b.can_reuse(), "SET moved the meta id: b was dropped from the cache");
    // TestQueryCache.testClearingCacheWithTableStructureChanges
    let d = s.prepare_command(sql).unwrap();
    d.close();
    s.execute_internal("DROP TABLE TEST").unwrap();
    let e = s.prepare_command(sql).err().expect("the table is gone");
    assert_eq!(e.error_code, 42102);
    s.close().unwrap();
}

#[test]
fn the_default_size_is_8_and_0_disables_the_cache() {
    let mut s = open("qc_default", "");
    for i in 0..9 {
        s.prepare_command(&format!("SELECT {i}")).unwrap().close();
    }
    // SELECT 0 was the eldest of nine: dropped; SELECT 8 is cached
    let eldest = s.prepare_command("SELECT 0").unwrap();
    assert!(!eldest.can_reuse());
    eldest.close();
    let a = s.prepare_command("SELECT 0").unwrap();
    assert!(!eldest.can_reuse() && !a.can_reuse(), "the re-cached SELECT 0 is handed out");
    s.close().unwrap();

    let mut s = open("qc_off", ";QUERY_CACHE_SIZE=0");
    let a = s.prepare_command("SELECT 1").unwrap();
    a.close();
    let _b = s.prepare_command("SELECT 1").unwrap();
    assert!(a.can_reuse(), "no cache");
    s.close().unwrap();
}

#[test]
fn only_cacheable_commands_are_cached() {
    let mut s = open("qc_cacheable", "");
    s.execute_internal("CREATE TABLE TEST(ID INT PRIMARY KEY)").unwrap();
    // Prepared.isCacheable false: a union, VALUES, SELECT ... FOR UPDATE; true: SELECT, INSERT, CALL, COMMIT
    for (sql, cacheable) in [
        ("SELECT 1 UNION SELECT 2", false),
        ("VALUES 1", false),
        ("SELECT * FROM TEST FOR UPDATE", false),
        ("WITH T(X) AS (SELECT 1) SELECT * FROM T", false),
        ("SELECT * FROM TEST", true),
        ("INSERT INTO TEST VALUES (?)", true),
        ("CALL 1", true),
        ("COMMIT", true),
    ] {
        let a = s.prepare_command(sql).unwrap();
        assert_eq!(a.is_cacheable(), cacheable, "{sql}");
        a.close();
        let _b = s.prepare_command(sql).unwrap();
        assert_eq!(!a.can_reuse(), cacheable, "{sql}");
    }
    s.close().unwrap();
}

#[test]
fn a_query_cache_size_that_is_no_integer_fails_as_h2() {
    let e = SessionLocal::open("jdbc:h2:mem:qc_bad;QUERY_CACHE_SIZE=x", "", "").err().unwrap();
    // DATA_CONVERSION_ERROR_1 (SettingsBase.get(key, int))
    assert_eq!(e.error_code, 22018);
    assert!(e.message().contains("key:QUERY_CACHE_SIZE value:x"), "{}", e.message());
}
