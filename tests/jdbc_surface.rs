//! The JDBC surface of H2's `TestPreparedStatement`, `TestResultSet`, `TestCallableStatement` and `TestConnection`
//! that the networked harness (tests/h2_junit.rs) exercises over TCP, pinned here in-process.
//! Every expected answer was taken from H2 2.3.230 (tools/h2-2.3.230.jar) with the same statements.

use h2database::jdbc::{JdbcConnection, JdbcStatement};
use std::sync::atomic::{AtomicU32, Ordering};

static N: AtomicU32 = AtomicU32::new(0);

fn fresh() -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:jdbc_surface{}", N.fetch_add(1, Ordering::Relaxed)), "", "").unwrap()
}

/// `ok`, `err <code>`, or the first column of every row, joined with `,`.
fn run(st: &mut JdbcStatement, sql: &str) -> String {
    match st.execute(sql) {
        Err(e) => format!("err {}", e.error_code),
        Ok(false) => "ok".to_string(),
        Ok(true) => {
            let rs = st.get_result_set().unwrap();
            (0..rs.row_count())
                .map(|r| rs.get_string(r, 0).unwrap_or_else(|| "null".into()))
                .collect::<Vec<_>>()
                .join(",")
        }
    }
}

#[test]
fn prepare_execute_deallocate() {
    let c = fresh();
    let mut st = c.create_statement();
    // (statement, H2's answer)
    let script = [
        ("prepare test(int, int) as select ?1*?2", "ok"),
        ("execute test(3, 2)", "6"),
        // the values the last EXECUTE left on the shared statement stay (H2 keeps them on its Prepared)
        ("execute test(3)", "6"),
        ("execute test(3, 2, 5)", "6"),
        ("execute nope(1)", "err 90077"),
        ("deallocate test", "ok"),
        ("execute test(3, 2)", "err 90077"),
        ("deallocate test", "ok"),
        ("deallocate plan nope", "ok"),
        ("create table t(a int)", "ok"),
        ("prepare ins(int) as insert into t values(?1)", "ok"),
        ("execute ins(7)", "ok"),
        ("execute ins(8)", "ok"),
        ("select * from t order by a", "7,8"),
        ("prepare bad as select * from nonexist", "err 42102"),
        ("prepare q as select 1", "ok"),
        ("execute q", "1"),
        ("prepare q as select 2", "ok"),
        ("execute q", "2"),
        ("prepare x as drop table t", "ok"),
        ("execute x", "ok"),
        ("select * from t", "err 42104"),
    ];
    for (sql, expected) in script {
        assert_eq!(run(&mut st, sql), expected, "{sql}");
    }
}

#[test]
fn execute_before_any_value_is_set() {
    let c = fresh();
    let mut st = c.create_statement();
    assert_eq!(run(&mut st, "prepare p(int, int) as select ?1*?2"), "ok");
    assert_eq!(run(&mut st, "execute p(3)"), "err 90012");
}

#[test]
fn concat_precision_is_the_sum_of_the_arguments() {
    let c = fresh();
    let mut st = c.create_statement();
    st.execute("create table one(c character(10))").unwrap();
    for (sql, precision) in [
        ("select c || c from one", 20),
        ("select char(10) from one", 1),
        ("select concat(c, c, c) from one", 30),
        ("select hextoraw(c) from one", 2),
        ("select rawtohex(c) from one", 40),
    ] {
        let rs = st.execute_query(sql).unwrap();
        assert_eq!(rs.type_info(0).get_precision(), precision, "{sql}");
    }
}

#[test]
fn a_derived_table_column_needs_a_data_type() {
    let c = fresh();
    for sql in [
        "select * from (select ? from dual)",
        "select * from (select ? a, 1 b from dual) where b = 1",
        "with t as (select ? a) select * from t",
    ] {
        assert_eq!(c.prepare_statement(sql).err().unwrap_or_else(|| panic!("{sql}")).error_code, 50004, "{sql}");
    }
    for sql in
        ["select ? from dual", "select * from (select ?+1 from dual)", "select * from (values ?)", "select (select ?)"]
    {
        c.prepare_statement(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    }
}

#[test]
fn a_serialized_java_uuid_converts_to_uuid() {
    let c = fresh();
    let mut st = c.create_statement();
    let prefix = "aced00057372000e6a6176612e7574696c2e55554944bc9903f7986d852f0200024a000c6c65617374536967426974734a000b6d6f7374536967426974737870";
    let uuid = |tail: &str| format!("select cast(cast(X'{prefix}{tail}' as java_object) as uuid)");
    // 64 bytes of Java serialization header, then the least and the most significant bits
    assert_eq!(run(&mut st, &uuid("8765123456789012")), "err 90027");
    assert_eq!(run(&mut st, &uuid("87651234567890121234567812344321")), "12345678-1234-4321-8765-123456789012");
    // not 80 bytes: DESERIALIZATION_FAILED_1
    assert_eq!(run(&mut st, "select cast(cast(X'aced0005' as java_object) as uuid)"), "err 90027");
    assert_eq!(run(&mut st, &uuid("8765123456789012123456781234432100")), "err 90027");
}

#[test]
fn a_like_pattern_parameter_is_read_when_the_statement_runs() {
    let c = fresh();
    let mut st = c.create_statement();
    st.execute("create table test(id int, v int, name varchar)").unwrap();
    st.execute("insert into test values(1, 1, 'Hello')").unwrap();
    st.execute("insert into test values(2, 4, 'World')").unwrap();
    st.execute("create index idxname on test(name)").unwrap();
    let mut p = c.prepare_statement("explain select * from test where name like ?").unwrap();
    let mut plan = |pattern: &str| {
        p.set_string(1, Some(pattern.to_string())).unwrap();
        let rs = p.execute_query().unwrap();
        rs.get_string(0, 0).unwrap().replace('\n', " ")
    };
    assert!(plan("%orld").contains("PUBLIC.TEST.tableScan"));
    let h = plan("H%");
    assert!(
        h.contains("PUBLIC.IDXNAME: NAME >= 'H'") && h.contains("NAME < 'I'") && h.ends_with("WHERE \"NAME\" LIKE ?1"),
        "{h}"
    );
    assert!(plan("W%").contains("PUBLIC.IDXNAME: NAME >= 'W'"));
    assert!(plan("%orld").contains("PUBLIC.TEST.tableScan"));
}

#[test]
fn the_statements_of_a_list_share_one_parameter_list() {
    // TestPreparedStatement.testMultipleStatements: `?` numbers over the whole text, `?n` is absolute
    let c = fresh();
    assert_eq!(c.prepare_statement("SELECT ?; SELECT ?1").err().unwrap().error_code, 90123);
    assert_eq!(c.prepare_statement("SELECT ?1; SELECT ?").err().unwrap().error_code, 90123);
    let mut st = c.create_statement();
    st.execute("create table test(id identity, v int)").unwrap();
    for sql in [
        "INSERT INTO TEST(V) VALUES ?; INSERT INTO TEST(V) VALUES ?",
        "INSERT INTO TEST(V) VALUES ?2; INSERT INTO TEST(V) VALUES ?1;",
    ] {
        let mut p = c.prepare_statement(sql).unwrap();
        let base = if sql.contains("?2") { 3 } else { 1 };
        p.set_int(1, base).unwrap();
        p.set_int(2, base + 1).unwrap();
        p.execute_update().unwrap();
    }
    let rs = st.execute_query("select v from test order by id").unwrap();
    let rows: Vec<String> = (0..rs.row_count()).map(|r| rs.get_string(r, 0).unwrap()).collect();
    assert_eq!(rows, ["1", "2", "4", "3"]);
}
