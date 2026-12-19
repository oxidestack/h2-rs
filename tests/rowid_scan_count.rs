//! `EXPLAIN ANALYZE` scanCount of a `_ROWID_` condition: the scan index's cursor starts and stops at the key
//! (TestOptimizations.testFastRowIdCondition). Expected counts are H2 2.3.230's own.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn scan_count(st: &mut JdbcStatement, cond: &str) -> String {
    assert!(st.execute(&format!("explain analyze select * from many where {cond}")).unwrap());
    let rs = st.get_result_set().unwrap();
    let plan = rs.get_string(0, 0).unwrap();
    let at = plan.find("/* scanCount: ").unwrap_or_else(|| panic!("no scanCount in {plan}"));
    plan[at + 14..].split(' ').next().unwrap().to_string()
}

#[test]
fn rowid_conditions_bound_the_scan() {
    let c = JdbcConnection::connect("jdbc:h2:mem:rowid_scan_count", "sa", "").unwrap();
    let mut st = c.create_statement();
    st.execute_update("create table many(id int) as select x from system_range(1, 10000)").unwrap();
    for (cond, expected) in [
        ("_rowid_ = 400", "2"),
        ("_rowid_ > 9998", "4"),
        ("_rowid_ >= 9998", "4"),
        ("_rowid_ between 5 and 7", "4"),
        ("_rowid_ < 3", "4"),
        ("_rowid_ = 20000", "1"),
    ] {
        assert_eq!(scan_count(&mut st, cond), expected, "{cond}");
    }
}
