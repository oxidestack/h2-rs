//! The methods of H2 2.3.230's `org.h2.test.db.TestOptimizations` that `test()` reaches only when
//! `config.networked` is false (`TestOptimizations.java:68`): both configurations of the networked harness
//! (tests/h2_junit.rs) are networked, so they never run there. Statements and assertions are the Java's, verbatim;
//! the embedded run is over a file database (`config.memory` false, TestAll's `./data`) here in a temp directory.
//! `testOptimizeInJoinSelect` registers a Java static method as an alias and is in skip.txt; the same plan check
//! without the alias is `optimize_in_join_select_without_the_alias`.
//! Expected values were checked by running the same class embedded against tools/h2-2.3.230.jar.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

struct Db {
    dir: tempfile::TempDir,
}

impl Db {
    fn new() -> Db {
        Db { dir: tempfile::tempdir().unwrap() }
    }
    fn conn(&self) -> JdbcConnection {
        // `getConnection("optimizations")`: ./data/optimizations
        JdbcConnection::connect(&format!("jdbc:h2:{}/optimizations", self.dir.path().display()), "", "").unwrap()
    }
}

fn first(stat: &mut JdbcStatement, sql: &str) -> String {
    let rs = stat.execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    assert!(rs.row_count() > 0, "{sql}: no row");
    rs.get_string(0, 0).unwrap()
}

fn rows(stat: &mut JdbcStatement, sql: &str) -> Vec<Vec<Option<String>>> {
    let rs = stat.execute_query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
    let cols = rs.columns().len();
    (0..rs.row_count()).map(|r| (0..cols).map(|c| rs.get_string(r, c)).collect()).collect()
}

fn s(v: &str) -> Option<String> {
    Some(v.to_owned())
}

/// `assertContains`.
fn contains(text: &str, part: &str) {
    assert!(text.contains(part), "{text:?} does not contain {part:?}");
}

/// Java's `java.util.Random`.
struct Random(i64);
impl Random {
    fn new(seed: i64) -> Random {
        Random((seed ^ 0x5DEECE66D) & ((1 << 48) - 1))
    }
    fn next(&mut self, bits: u32) -> i32 {
        self.0 = (self.0.wrapping_mul(0x5DEECE66D).wrapping_add(0xB)) & ((1 << 48) - 1);
        (self.0 >> (48 - bits)) as i32
    }
    fn next_int(&mut self) -> i32 {
        self.next(32)
    }
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        if bound & (bound - 1) == 0 {
            return ((bound as i64 * self.next(31) as i64) >> 31) as i32;
        }
        loop {
            let bits = self.next(31);
            let val = bits % bound;
            if bits.wrapping_sub(val).wrapping_add(bound - 1) >= 0 {
                return val;
            }
        }
    }
}

#[test]
fn optimize_in_join_select_without_the_alias() {
    let db = Db::new();
    let conn = db.conn();
    let mut stat = conn.create_statement();
    stat.execute("create table item(id int primary key)").unwrap();
    stat.execute("insert into item values(1)").unwrap();
    // the alias `opt()` returned a one-row result set with column X = 1
    let r = rows(&mut stat, "select * from item where id in (select x from (values(1)) t(x))");
    assert_eq!(r, vec![vec![s("1")]]);
}

#[test]
fn test_optimize_in_join() {
    let db = Db::new();
    let mut conn = db.conn();
    let mut stat = conn.create_statement();
    stat.execute("create table test(id int primary key)").unwrap();
    stat.execute("insert into test select x from system_range(1, 1000)").unwrap();
    let plan = first(&mut stat, "explain select * from test where id in (400, 300)");
    assert!(plan.contains("/* PUBLIC.PRIMARY_KEY_"), "Expected using the primary key, got: {plan}");
    conn.close().unwrap();
}

#[test]
fn test_multi_column_range_query() {
    let db = Db::new();
    let mut conn = db.conn();
    let mut stat = conn.create_statement();
    stat.execute("CREATE TABLE Logs(id INT PRIMARY KEY, type INT)").unwrap();
    stat.execute("CREATE unique INDEX type_index ON Logs(type, id)").unwrap();
    stat.execute("INSERT INTO Logs SELECT X, MOD(X, 3) FROM SYSTEM_RANGE(1, 1000)").unwrap();
    stat.execute("ANALYZE SAMPLE_SIZE 0").unwrap();
    let plan = first(&mut stat, "EXPLAIN SELECT id FROM Logs WHERE id < 100 and type=2 AND id<100");
    contains(&plan, "TYPE_INDEX");
    conn.close().unwrap();
}

#[test]
fn test_distinct_optimization() {
    let db = Db::new();
    let mut conn = db.conn();
    let mut stat = conn.create_statement();
    stat.execute("CREATE TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR, TYPE INT)").unwrap();
    stat.execute("CREATE INDEX IDX_TEST_TYPE ON TEST(TYPE)").unwrap();
    let mut random = Random::new(1);
    let len = 10000; // getSize(10000, 100000)
    let mut group_count = [0usize; 10];
    let mut prep = conn.prepare_statement("INSERT INTO TEST VALUES(?, ?, ?)").unwrap();
    for i in 0..len {
        prep.set_int(1, i).unwrap();
        prep.set_string(2, s("Hello World")).unwrap();
        let ty = random.next_int_bound(10);
        group_count[ty as usize] += 1;
        prep.set_int(3, ty).unwrap();
        prep.execute().unwrap();
    }
    let r = rows(&mut stat, "SELECT TYPE, COUNT(*) FROM TEST GROUP BY TYPE ORDER BY TYPE");
    assert_eq!(r.len(), 10);
    for (i, row) in r.iter().enumerate() {
        assert_eq!(row[0].as_deref(), Some(i.to_string().as_str()));
        assert_eq!(row[1].as_deref(), Some(group_count[i].to_string().as_str()));
    }
    let types = |r: Vec<Vec<Option<String>>>, from: usize| -> Vec<String> {
        let _ = from;
        r.into_iter().map(|row| row[0].clone().unwrap()).collect()
    };
    let expect = |from: usize, to: usize| (from..to).map(|i| i.to_string()).collect::<Vec<_>>();
    assert_eq!(types(rows(&mut stat, "SELECT DISTINCT TYPE FROM TEST ORDER BY TYPE"), 0), expect(0, 10));
    // no ORDER BY: the iteration order of the index, which is ascending by TYPE
    assert_eq!(types(rows(&mut stat, "SELECT DISTINCT TYPE FROM TEST"), 0), expect(0, 10));
    stat.execute("ANALYZE").unwrap();
    assert_eq!(types(rows(&mut stat, "SELECT DISTINCT TYPE FROM TEST ORDER BY TYPE"), 0), expect(0, 10));
    assert_eq!(
        types(rows(&mut stat, "SELECT DISTINCT TYPE FROM TEST ORDER BY TYPE LIMIT 5 OFFSET 2"), 2),
        expect(2, 7)
    );
    conn.close().unwrap();
}

#[test]
fn test_query_cache_timestamp() {
    let db = Db::new();
    let mut conn = db.conn();
    let mut prep = conn.prepare_statement("SELECT CURRENT_TIMESTAMP()").unwrap();
    let a = prep.execute_query().unwrap().get_string(0, 0).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    let b = prep.execute_query().unwrap().get_string(0, 0).unwrap();
    assert_ne!(a, b);
    conn.close().unwrap();
}

/// `testQuerySpeed`: the query with `OPTIMIZE_REUSE_RESULTS` on must not be slower than with it off (summed over 3
/// rounds, as Java).
#[test]
fn test_query_cache_speed() {
    let db = Db::new();
    let mut conn = db.conn();
    let mut stat = conn.create_statement();
    let sql = "select sum(a.n), sum(b.x) from system_range(1, 100) b, (select sum(x) n from system_range(1, 4000)) a";
    let measure = |stat: &mut JdbcStatement, optimized: bool| {
        stat.execute(&format!("set OPTIMIZE_REUSE_RESULTS {}", if optimized { 1 } else { 0 })).unwrap();
        stat.execute(sql).unwrap();
        let t = std::time::Instant::now();
        stat.execute(sql).unwrap();
        t.elapsed()
    };
    let (mut total, mut optimized) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
    for _ in 0..3 {
        total += measure(&mut stat, false);
        optimized += measure(&mut stat, true);
    }
    eprintln!("total {total:?} optimized {optimized:?}");
    assert!(optimized <= total, "not optimized: {total:?} optimized: {optimized:?} sql:{sql}");
    conn.close().unwrap();
}

fn query_cache(optimize: bool) {
    let db = Db::new();
    let mut conn = db.conn();
    let mut stat = conn.create_statement();
    stat.execute(&format!("set OPTIMIZE_REUSE_RESULTS {}", if optimize { 1 } else { 0 })).unwrap();
    stat.execute("create table test(id int)").unwrap();
    stat.execute("create table test2(id int)").unwrap();
    stat.execute("insert into test values(1), (1), (2)").unwrap();
    stat.execute("insert into test2 values(1)").unwrap();
    let mut prep = conn.prepare_statement("select * from test where id = (select id from test2)").unwrap();
    let rs1 = prep.execute_query().unwrap();
    assert_eq!(rs1.row_count(), 2);
    assert_eq!(rs1.get_string(0, 0).as_deref(), Some("1"));
    assert_eq!(rs1.get_string(1, 0).as_deref(), Some("1"));
    stat.execute("update test2 set id = 2").unwrap();
    let rs2 = prep.execute_query().unwrap();
    assert_eq!(rs2.get_string(0, 0).as_deref(), Some("2"));
    conn.close().unwrap();
}

#[test]
fn test_query_cache_optimized() {
    query_cache(true);
}

#[test]
fn test_query_cache_not_optimized() {
    query_cache(false);
}

fn min_max_count_optimization(memory: bool) {
    use std::collections::{BTreeSet, HashMap};
    let db = Db::new();
    let mut conn = db.conn();
    let mut stat = conn.create_statement();
    stat.execute(&format!("create {} table test(id int primary key, v int)", if memory { "memory" } else { "" }))
        .unwrap();
    stat.execute("create index idx_v_id on test(v, id);").unwrap();
    let len: i32 = 1000; // getSize(1000, 10000)
    let mut map: HashMap<i32, Option<i32>> = HashMap::new();
    let mut set: BTreeSet<i32> = BTreeSet::new();
    let mut random = Random::new(1);
    for i in 0..len {
        if i == len / 2 {
            // !config.memory
            conn.close().unwrap();
            conn = db.conn();
            stat = conn.create_statement();
        }
        match random.next_int_bound(10) {
            0..=5 => {
                if random.next_int_bound(1000) == 1 {
                    stat.execute(&format!("insert into test values({i}, null)")).unwrap();
                    map.insert(i, None);
                } else {
                    let value = random.next_int();
                    stat.execute(&format!("insert into test values({i}, {value})")).unwrap();
                    map.insert(i, Some(value));
                    set.insert(value);
                }
            }
            6..=8 => {
                if !map.is_empty() {
                    let mut j = random.next_int_bound(i);
                    for _ in 0..10 {
                        if let Some(x) = map.remove(&j) {
                            if let Some(x) = x {
                                set.remove(&x);
                            }
                            stat.execute(&format!("delete from test where id={j}")).unwrap();
                        }
                        j += 1;
                    }
                }
            }
            9 => {
                let count = map.len();
                let (min, max) = if count > 0 {
                    (set.first().map(|v| v.to_string()), set.last().map(|v| v.to_string()))
                } else {
                    (None, None)
                };
                let r = rows(&mut stat, "select min(v), max(v), count(*) from test");
                assert_eq!(r[0][0], min);
                assert_eq!(r[0][1], max);
                assert_eq!(r[0][2], Some(count.to_string()));
            }
            _ => {}
        }
    }
    conn.close().unwrap();
}

#[test]
fn test_min_max_count_optimization_memory_table() {
    min_max_count_optimization(true);
}

#[test]
fn test_min_max_count_optimization_persistent_table() {
    min_max_count_optimization(false);
}

#[test]
fn test_in() {
    let db = Db::new();
    let mut conn = db.conn();
    let mut stat = conn.create_statement();
    for sql in [
        "select * from dual where x in()",
        "select * from dual where null in(1)",
        "select * from dual where null in(null)",
        "select * from dual where null in(null, 1)",
        "select * from system_range(1, 1) where 1+x in(3, 4)",
        "select * from system_range(1, 1) d1, dual d2 where d1.x in(3, 4)",
    ] {
        assert_eq!(stat.execute_query(sql).unwrap().row_count(), 0, "{sql}");
    }
    stat.execute("create table test(id int primary key, name varchar)").unwrap();
    stat.execute("insert into test values(1, 'Hello')").unwrap();
    stat.execute("insert into test values(2, 'World')").unwrap();

    let mut prep = conn.prepare_statement("select * from test t1 where t1.id in(?)").unwrap();
    prep.set_int(1, 1).unwrap();
    let rs = prep.execute_query().unwrap();
    assert_eq!(rs.row_count(), 1);
    assert_eq!((rs.get_string(0, 0), rs.get_string(0, 1)), (s("1"), s("Hello")));

    let mut prep = conn.prepare_statement("select * from test t1 where t1.id in(?, ?) order by id").unwrap();
    prep.set_int(1, 1).unwrap();
    prep.set_int(2, 2).unwrap();
    let rs = prep.execute_query().unwrap();
    assert_eq!(rs.row_count(), 2);
    assert_eq!((rs.get_string(0, 0), rs.get_string(0, 1)), (s("1"), s("Hello")));
    assert_eq!((rs.get_string(1, 0), rs.get_string(1, 1)), (s("2"), s("World")));

    let mut prep = conn
        .prepare_statement("select * from test t1 where t1.id in(select t2.id from test t2 where t2.id=?)")
        .unwrap();
    prep.set_int(1, 2).unwrap();
    let rs = prep.execute_query().unwrap();
    assert_eq!(rs.row_count(), 1);
    assert_eq!((rs.get_string(0, 0), rs.get_string(0, 1)), (s("2"), s("World")));

    let mut prep = conn
        .prepare_statement(
            "select * from test t1 where t1.id in(select t2.id from test t2 where t2.id=? and t1.id<>t2.id)",
        )
        .unwrap();
    prep.set_int(1, 2).unwrap();
    assert_eq!(prep.execute_query().unwrap().row_count(), 0);

    let mut prep = conn
        .prepare_statement(
            "select * from test t1 where t1.id in(select t2.id from test t2 where t2.id in(cast(?+10 as varchar)))",
        )
        .unwrap();
    prep.set_int(1, 2).unwrap();
    assert_eq!(prep.execute_query().unwrap().row_count(), 0);
    conn.close().unwrap();
}

#[test]
fn test_ordered_indexes() {
    let db = Db::new();
    let mut conn = db.conn();
    let mut stat = conn.create_statement();
    stat.execute("CREATE TABLE my_table(K1 INT, K2 INT, VAL VARCHAR, PRIMARY KEY(K1, K2))").unwrap();
    stat.execute("CREATE INDEX my_index ON my_table(K1, VAL)").unwrap();
    let plan = first(&mut stat, "EXPLAIN PLAN FOR SELECT * FROM my_table WHERE K1=7 ORDER BY K1, VAL");
    contains(&plan, "/* PUBLIC.MY_INDEX: K1 = 7 */");
    stat.execute("DROP TABLE my_table").unwrap();
    // where we have two covering indexes, make sure we choose the one that covers more
    stat.execute("CREATE TABLE my_table(K1 INT, K2 INT, VAL VARCHAR)").unwrap();
    stat.execute("CREATE INDEX my_index1 ON my_table(K1, K2)").unwrap();
    stat.execute("CREATE INDEX my_index2 ON my_table(K1, K2, VAL)").unwrap();
    let plan = first(&mut stat, "EXPLAIN PLAN FOR SELECT * FROM my_table WHERE K1=7 ORDER BY K1, K2, VAL");
    contains(&plan, "/* PUBLIC.MY_INDEX2: K1 = 7 */");
    conn.close().unwrap();
}

#[test]
fn test_index_use_despite_nulls_first() {
    let db = Db::new();
    let mut conn = db.conn();
    let mut stat = conn.create_statement();
    stat.execute("CREATE TABLE my_table(K1 INT)").unwrap();
    stat.execute("CREATE INDEX my_index ON my_table(K1)").unwrap();
    stat.execute("INSERT INTO my_table VALUES (NULL)").unwrap();
    stat.execute("INSERT INTO my_table VALUES (1)").unwrap();
    stat.execute("INSERT INTO my_table VALUES (2)").unwrap();
    let col = |stat: &mut JdbcStatement, sql: &str| -> Vec<Option<String>> {
        rows(stat, sql).into_iter().map(|mut r| r.remove(0)).collect()
    };

    let plan = first(&mut stat, "EXPLAIN PLAN FOR SELECT * FROM my_table ORDER BY K1 ASC NULLS FIRST");
    contains(&plan, "/* index sorted */");
    assert_eq!(col(&mut stat, "SELECT * FROM my_table ORDER BY K1 ASC NULLS FIRST"), vec![None, s("1"), s("2")]);

    let plan = first(&mut stat, "EXPLAIN PLAN FOR SELECT * FROM my_table ORDER BY K1 DESC NULLS FIRST");
    assert!(!plan.contains("/* index sorted */"), "{plan} does not contain: /* index sorted */");
    assert_eq!(col(&mut stat, "SELECT * FROM my_table ORDER BY K1 DESC NULLS FIRST"), vec![None, s("2"), s("1")]);

    let plan = first(&mut stat, "EXPLAIN PLAN FOR SELECT * FROM my_table ORDER BY K1 ASC NULLS LAST");
    assert!(!plan.contains("/* index sorted */"), "{plan} does not contain: /* index sorted */");
    assert_eq!(col(&mut stat, "SELECT * FROM my_table ORDER BY K1 ASC NULLS LAST"), vec![s("1"), s("2"), None]);

    stat.execute("DROP TABLE my_table").unwrap();
    conn.close().unwrap();
}

#[test]
fn test_convert_or_to_in() {
    let db = Db::new();
    let mut conn = db.conn();
    let mut stat = conn.create_statement();
    stat.execute("create table test(id int primary key, name varchar(255))").unwrap();
    stat.execute("insert into test values(1, '1'), (2, '2'), (3, '3'), (4, '4'), (5, '5')").unwrap();
    let plan = first(&mut stat, "EXPLAIN PLAN FOR SELECT * FROM test WHERE ID=1 OR ID=2 OR ID=3 OR ID=4 OR ID=5");
    contains(&plan, "\"ID\" IN(1, 2, 3, 4, 5)");
    assert_eq!(first(&mut stat, "SELECT COUNT(*) FROM test WHERE ID=1 OR ID=2 OR ID=3 OR ID=4 OR ID=5"), "5");
    conn.close().unwrap();
}

#[test]
fn test_condition_and_or_distributive_law() {
    let db = Db::new();
    let mut conn = db.conn();
    let mut stat = conn.create_statement();
    stat.execute(
        "CREATE TABLE IF NOT EXISTS TABLE_A (id int NOT NULL AUTO_INCREMENT, name VARCHAR(30) NOT NULL,\
         occupation VARCHAR(20),age int,salary int,PRIMARY KEY(id))",
    )
    .unwrap();
    stat.execute(
        "INSERT INTO TABLE_A (name,occupation,age,salary) VALUES('mark', 'doctor',25,5000),('kevin', 'artist',20,4000),\
         ('isuru', 'engineer',25,5000),('josaph', 'businessman',30,7000),('sajeewa', 'analyst',24,5000),\
         ('randil', 'engineer',25,5000),('ashan', 'developer',24,5000)",
    )
    .unwrap();
    let r = rows(
        &mut stat,
        "SELECT * FROM TABLE_A WHERE (salary = 5000 AND name = 'isuru') OR(age = 25 AND name = 'isuru') ",
    );
    assert_eq!(r[0][2].as_deref(), Some("engineer")); // getString("occupation")
    conn.close().unwrap();
}
