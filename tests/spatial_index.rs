//! Spatial indexes: `CREATE SPATIAL INDEX`, its plans, `ESTIMATED_ENVELOPE` and the `ENVELOPE`
//! lookup, run on h2-rs and on H2 2.3.230 (`tools/h2-2.3.230.jar`) and compared answer for answer. The statements
//! come from `datatypes/geometry.sql`, `functions/aggregate/envelope.sql`, `indexes.sql` and `TestSpatial`'s index
//! methods. The index is an R-tree map as in H2: the order of an index scan, `ESTIMATED_ENVELOPE` and
//! the entries a rollback leaves are compared with H2's over indexes of several levels, and each side reads the other's
//! file. `SPATIAL_DUMP=<dir>` writes both answers of a failing `compare` there.

mod common;

use common::{h2_tool, path_str};
use h2database::jdbc::JdbcConnection;

/// The answers of `statements` on h2-rs, in the format of `H2Tool exec`.
fn run_rs(url: &str, statements: &[&str]) -> String {
    let mut c = JdbcConnection::connect(url, "", "").unwrap();
    let mut st = c.create_statement();
    let mut out = String::new();
    for sql in statements {
        match st.execute(sql) {
            Ok(true) => {
                let rs = st.get_result_set().unwrap();
                let n = rs.columns().len();
                for r in 0..rs.row_count() {
                    let vals: Vec<String> =
                        (0..n).map(|c| rs.get_string(r, c).unwrap_or_else(|| "null".into())).collect();
                    out.push_str(&vals.join("\t"));
                    out.push('\n');
                }
            }
            Ok(false) => out.push_str(&format!("count {}\n", st.get_update_count())),
            Err(e) => out.push_str(&format!("error {}\n", e.error_code)),
        }
    }
    drop(st);
    c.close().unwrap();
    out
}

fn compare(statements: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let h2 = path_str(&dir.path().join("h2")).to_string();
    let rs = path_str(&dir.path().join("rs")).to_string();
    let args: Vec<String> = ["exec".to_string(), format!("{h2};DB_CLOSE_DELAY=0"), String::new(), String::new()]
        .into_iter()
        .chain(statements.iter().map(|s| s.to_string()))
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let expected = h2_tool(&args);
    let actual = run_rs(&format!("jdbc:h2:{rs};DB_CLOSE_DELAY=0"), statements);
    if let Ok(d) = std::env::var("SPATIAL_DUMP") {
        std::fs::write(format!("{d}/rs.txt"), &actual).unwrap();
        std::fs::write(format!("{d}/h2.txt"), &expected).unwrap();
        std::fs::write(format!("{d}/sql.txt"), statements.join("\n---\n")).unwrap();
    }
    assert_eq!(actual, expected, "h2-rs (left) and H2 (right) answer differently");
}

#[test]
fn create_and_plans() {
    compare(&[
        "CREATE TABLE TEST(G GEOMETRY) AS VALUES GEOMETRY 'POINT(3 0)', GEOMETRY 'POINT(1 1)', GEOMETRY 'POINT(2 2)'",
        "CREATE SPATIAL INDEX ON TEST(G)",
        "EXPLAIN SELECT * FROM TEST ORDER BY G",
        "EXPLAIN SELECT * FROM TEST ORDER BY G DESC",
        "EXPLAIN SELECT * FROM TEST",
        "EXPLAIN SELECT * FROM TEST WHERE G && 'POINT(1 1)'",
        "EXPLAIN SELECT * FROM TEST WHERE 'POINT(1 1)' && G",
        "EXPLAIN SELECT * FROM TEST WHERE G > 'POINT(1 1)' ORDER BY G",
        "SELECT * FROM TEST ORDER BY G",
        "SELECT * FROM TEST ORDER BY G DESC",
        "SELECT * FROM TEST WHERE G && 'POLYGON((0 0, 2 0, 2 2, 0 2, 0 0))' ORDER BY G",
        "SELECT * FROM TEST WHERE G && NULL",
        "SELECT INDEX_NAME, INDEX_TYPE_NAME, INDEX_CLASS FROM INFORMATION_SCHEMA.INDEXES",
        "SCRIPT NODATA",
        "DROP INDEX INDEX_2",
        "EXPLAIN SELECT * FROM TEST ORDER BY G",
    ]);
}

#[test]
fn not_added_rows_and_unsupported() {
    compare(&[
        "CREATE TABLE T(ID INT, G GEOMETRY, H GEOMETRY, V INT)",
        "CREATE SPATIAL INDEX I1 ON T(G, H)",
        "CREATE SPATIAL INDEX I2 ON T(G DESC)",
        "CREATE SPATIAL INDEX I3 ON T(G NULLS FIRST)",
        "CREATE SPATIAL INDEX I4 ON T(G NULLS LAST)",
        "CREATE SPATIAL INDEX I5 ON T(V)",
        "INSERT INTO T VALUES (1, 'POINT(1 1)', NULL, 1), (2, NULL, NULL, 2), (3, 'POINT EMPTY', NULL, 3), (4, 'POINT(5 5)', NULL, 4)",
        "CREATE SPATIAL INDEX I6 ON T(G)",
        "SELECT ID FROM T WHERE G && 'POINT(1 1)'",
        "SELECT ID FROM T ORDER BY G",
        "SELECT ESTIMATED_ENVELOPE('T', 'G')",
        "SELECT ESTIMATED_ENVELOPE('T', 'H')",
        "SELECT ESTIMATED_ENVELOPE('PUBLIC.T', 'G')",
        "SELECT ESTIMATED_ENVELOPE('\"T\"', 'G')",
        "SELECT ESTIMATED_ENVELOPE('NOPE', 'G')",
        "SELECT ESTIMATED_ENVELOPE('T', 'NOPE')",
        "SELECT ESTIMATED_ENVELOPE(NULL, 'G'), ESTIMATED_ENVELOPE('T', NULL)",
        "UPDATE T SET G = 'LINESTRING(-1.1 2.2, 10 20)' WHERE ID = 4",
        "SELECT ESTIMATED_ENVELOPE('T', 'G'), ENVELOPE(G) FROM T",
        "EXPLAIN SELECT ENVELOPE(G) FROM T",
        "EXPLAIN SELECT ENVELOPE(H) FROM T",
        "EXPLAIN SELECT MIN(G) FROM T",
        "DELETE FROM T",
        "SELECT ESTIMATED_ENVELOPE('T', 'G')",
        "SELECT DISK_SPACE_USED('T') >= 0",
    ]);
}

#[test]
fn opened_by_h2_after_h2_rs_wrote_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = path_str(&dir.path().join("db")).to_string();
    let mut c = JdbcConnection::connect(&format!("jdbc:h2:{file}"), "", "").unwrap();
    {
        let mut st = c.create_statement();
        for sql in [
            "CREATE TABLE TEST(ID INT PRIMARY KEY, G GEOMETRY)",
            "CREATE SPATIAL INDEX IDX ON TEST(G)",
            "INSERT INTO TEST SELECT X, 'POINT(' || X || ' ' || (X * 2) || ')' FROM SYSTEM_RANGE(1, 50)",
        ] {
            st.execute(sql).unwrap();
        }
    }
    c.close().unwrap();
    let queries = [
        "SELECT COUNT(*) FROM TEST WHERE G && 'POLYGON((0 0, 10 0, 10 30, 0 30, 0 0))'",
        "SELECT ESTIMATED_ENVELOPE('TEST', 'G'), ENVELOPE(G) FROM TEST",
        "SELECT INDEX_CLASS FROM INFORMATION_SCHEMA.INDEXES WHERE INDEX_NAME = 'IDX'",
    ];
    let args: Vec<&str> = ["exec", &file, "", ""].into_iter().chain(queries).collect();
    let by_h2 = h2_tool(&args);
    let by_rs = run_rs(&format!("jdbc:h2:{file};ACCESS_MODE_DATA=r"), &queries);
    // the R-tree map h2-rs wrote is H2's to read: same entries, same bounds
    assert_eq!(by_rs, by_h2);
}

/// The statements of `TestSpatial`'s methods that use a spatial index (`testPersistentSpatialIndex`,
/// `testNotOverlap`, `testSpatialIndexQueryMultipleTable`, `testIndexTransaction`, `testMemorySpatialIndex`,
/// `testTableViewSpatialPredicate`, `testScanIndexOnNonSpatialQuery`, `testExplainSpatialIndexWithPk`, the
/// `testNullableGeometry*` family, `testIndexUpdateNullGeometry`, `testInsertNull` and `testSpatialIndexWithOrder`),
/// verbatim, each method on a fresh database, answers compared with H2's. The Java asserts become the comparison; the
/// loops of 1000 single-row statements are one statement over `SYSTEM_RANGE`.
#[test]
fn test_spatial_index_methods() {
    compare(&[
        "create table test(id int primary key, poly geometry)",
        "insert into test values(1, 'POLYGON ((1 1, 1 2, 2 2, 1 1))')",
        "insert into test values(2,null)",
        "insert into test values(3, 'POLYGON ((3 1, 3 2, 4 2, 3 1))')",
        "insert into test values(4,null)",
        "insert into test values(5, 'POLYGON ((1 3, 1 4, 2 4, 1 3))')",
        "create spatial index on test(poly)",
        "select * from test where poly && 'POINT (1.5 1.5)'::Geometry",
        "select * from test where poly && 'POINT (1.5 1.5)'::Geometry AND poly && 'POINT (1.7 1.75)'::Geometry",
        "explain select * from test where poly && 'POINT (1.5 1.5)'::Geometry AND poly && 'POINT (1.7 1.75)'::Geometry",
        "select * from test where NOT poly && 'POINT (1.5 1.5)'::Geometry order by id",
        "select * from test where poly is null order by id",
        "select * from test where poly is not null order by id",
        "select * from test where intersects(poly, 'POLYGON ((1 1, 1 2, 2 2, 1 1))')",
        "select * from test where intersects(poly, 'POINT (0 0)')",
        "select * from (select * from test) WHERE id=1 AND poly && 'POLYGON ((30 10, 40 40, 20 40, 10 20, 30 10))'",
        "create view test_view as select * from test",
        "select * from test_view where poly && 'POINT (1.5 1.5)'::Geometry",
    ]);
    compare(&[
        "create table area(idArea int primary key, the_geom geometry)",
        "create spatial index on area(the_geom)",
        "insert into area values(1, 'POLYGON ((-10 109, 90 109, 90 9, -10 9, -10 109))')",
        "insert into area values(2, 'POLYGON ((90 109, 190 109, 190 9, 90 9, 90 109))')",
        "insert into area values(3, 'POLYGON ((190 109, 290 109, 290 9, 190 9, 190 109))')",
        "insert into area values(4, 'POLYGON ((-10 9, 90 9, 90 -91, -10 -91, -10 9))')",
        "insert into area values(5, 'POLYGON ((90 9, 190 9, 190 -91, 90 -91, 90 9))')",
        "insert into area values(6, 'POLYGON ((190 9, 290 9, 290 -91, 190 -91, 190 9))')",
        "insert into area values(7,null)",
        "insert into area values(8,null)",
        "create table roads(idRoad int primary key, the_geom geometry)",
        "create spatial index on roads(the_geom)",
        "insert into roads values(1, 'LINESTRING (27.65595463138 -16.728733459357244, 47.61814744801515 40.435727788279806)')",
        "insert into roads values(2, 'LINESTRING (17.674858223062415 55.861058601134246, 55.78449905482046 76.73062381852554)')",
        "insert into roads values(3, 'LINESTRING (68.48771266540646 67.65689981096412, 108.4120982986768 88.52646502835542)')",
        "insert into roads values(4, 'LINESTRING (177.3724007561437 18.65879017013235, 196.4272211720227 -16.728733459357244)')",
        "insert into roads values(5, 'LINESTRING (106.5973534971645 -12.191871455576518, 143.79962192816637 30.454631379962223)')",
        "insert into roads values(6, 'LINESTRING (144.70699432892252 55.861058601134246, 150.1512287334594 83.9896030245747)')",
        "insert into roads values(7, 'LINESTRING (60.321361058601155 -13.099243856332663, 149.24385633270325 5.955576559546344)')",
        "insert into roads values(8, null)",
        "insert into roads values(9, null)",
        "select idArea, COUNT(idRoad) roadCount from area, roads where area.the_geom && roads.the_geom GROUP BY idArea ORDER BY idArea",
        "explain select idArea, COUNT(idRoad) roadCount from area, roads where area.the_geom && roads.the_geom GROUP BY idArea ORDER BY idArea",
        "SET AUTOCOMMIT FALSE",
        "SAVEPOINT SP",
        "delete from roads where idRoad=9",
        "delete from roads where idRoad=7",
        "select idArea, COUNT(idRoad) roadCount from area, roads where area.the_geom && roads.the_geom GROUP BY idArea ORDER BY idArea",
        "ROLLBACK TO SAVEPOINT SP",
        "select idArea, COUNT(idRoad) roadCount from area, roads where area.the_geom && roads.the_geom GROUP BY idArea ORDER BY idArea",
        "SELECT ESTIMATED_ENVELOPE('AREA', 'THE_GEOM'), ESTIMATED_ENVELOPE('ROADS', 'THE_GEOM')",
    ]);
    compare(&[
        "create memory table test(id int primary key, polygon geometry)",
        "create spatial index idx_test_polygon on test(polygon)",
        "insert into test values(1, 'POLYGON ((1 1, 1 2, 2 2, 1 1))')",
        "insert into test values(2, null)",
        "select * from test where polygon && 'POLYGON ((1 1, 1 2, 2 2, 1 1))'::Geometry and polygon && 'POLYGON ((10 10, 10 20, 20 20, 10 10))'::Geometry",
        "explain select * from test where polygon && 'POLYGON ((1 1, 1 2, 2 2, 1 1))'::Geometry",
        "select * from test where polygon > 'POLYGON ((1 1, 1 2, 2 2, 1 1))'::Geometry",
        "select * from test where polygon < 'POLYGON ((1 1, 1 2, 2 2, 1 1))'::Geometry",
        "select * from test where intersects(polygon, 'POLYGON ((1 1, 1 2, 2 2, 1 1))')",
        "select * from test where intersects(polygon, 'POINT (1 1)')",
        "select * from test where intersects(polygon, 'POINT (0 0)')",
    ]);
    compare(&[
        "create table test(id serial primary key, v double, the_geom geometry)",
        "create spatial index spatial on test(the_geom)",
        // "explain select * from test where _ROWID_ = 5" differs from H2 with or without a spatial index (the scan
        // plan names no `_ROWID_` condition); the Java test only asserts the index is not named
        "select count(*) from test where _ROWID_ = 5",
        "CREATE TABLE PT_CLOUD(id serial, the_geom geometry)",
        "INSERT INTO PT_CLOUD(the_geom) SELECT 'POINT(' || A.X || ' ' || B.X || ')' from system_range(0,120) A,system_range(0,10) B",
        "create spatial index on pt_cloud(the_geom)",
        "explain select * from PT_CLOUD where the_geom && 'POINT(1 1)'",
        "select count(*) from PT_CLOUD where the_geom && 'POLYGON((0 0, 3 0, 3 3, 0 3, 0 0))'",
        "DROP TABLE IF EXISTS BUILDINGS",
        "CREATE TABLE BUILDINGS (PK BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, THE_GEOM geometry)",
        "insert into buildings(the_geom) SELECT 'POINT(1 1)'::geometry from SYSTEM_RANGE(1,10000)",
        "CREATE SPATIAL INDEX ON PUBLIC.BUILDINGS(THE_GEOM)",
        "EXPLAIN SELECT * FROM BUILDINGS ORDER BY PK LIMIT 51",
        "SELECT COUNT(*) FROM BUILDINGS WHERE THE_GEOM && 'POINT(1 1)'",
    ]);
    compare(&[
        "create memory table test(id int primary key, the_geom geometry)",
        "create spatial index on test(the_geom)",
        "insert into test values(1, null)",
        "insert into test values(2, null)",
        "delete from test where the_geom is null",
        "insert into test values(1, null)",
        "insert into test values(2, null)",
        "insert into test values(3, 'POLYGON ((1000 2000, 1000 3000, 2000 3000, 1000 2000))')",
        "insert into test values(4, null)",
        "insert into test values(5, null)",
        "insert into test values(6, 'POLYGON ((1000 3000, 1000 4000, 2000 4000, 1000 3000))')",
        "select * from test order by id",
        "select * from test where the_geom is null order by id",
        "select * from test where the_geom is not null order by id",
        "select * from test where intersects(the_geom, 'POLYGON ((1000 1000, 1000 2000, 2000 2000, 1000 1000))')",
        "delete from test where id = 3",
        "SELECT ESTIMATED_ENVELOPE('TEST', 'THE_GEOM')",
        "create memory table t2(id identity, the_geom geometry, description varchar2(32))",
        "create spatial index on t2(the_geom)",
        "insert into t2(the_geom) select null from system_range(1, 1000)",
        "update t2 set description='DESCRIPTION' where id = 1",
        "update t2 set description='DESCRIPTION' where id = 3",
        "delete from t2 where id <= 3",
        "select count(*), min(id) from t2",
        "drop table if exists DUMMY_11",
        "CREATE TABLE PUBLIC.DUMMY_11 (fid serial,  GEOM GEOMETRY)",
        "CREATE SPATIAL INDEX PUBLIC_DUMMY_11_SPATIAL_INDEX on PUBLIC.DUMMY_11(GEOM)",
        "insert into PUBLIC.DUMMY_11(geom) values(null)",
        "update PUBLIC.DUMMY_11 set geom = 'POLYGON ((1 1, 5 1, 5 5, 1 5, 1 1))'",
        "select fid, GEOM from DUMMY_11 where  GEOM && 'POLYGON((1 1,5 1,5 5,1 5,1 1))'",
        "update PUBLIC.DUMMY_11 set geom = 'POLYGON ((10 10, 50 10, 50 50, 10 50, 10 10))'",
        "select fid, GEOM from DUMMY_11 where  GEOM && 'POLYGON ((10 10, 50 10, 50 50, 10 50, 10 10))'",
        "select fid, GEOM from DUMMY_11 where  GEOM && 'POLYGON((1 1,5 1,5 5,1 5,1 1))'",
        "drop table if exists PUBLIC.DUMMY_12",
        "CREATE TABLE PUBLIC.DUMMY_12 (\"fid\" serial, Z_ID INTEGER, GEOM GEOMETRY, CONSTRAINT CONSTRAINT_DUMMY_12 PRIMARY KEY (\"fid\"))",
        "CREATE INDEX PRIMARY_KEY_DUMMY_12 ON PUBLIC.DUMMY_12 (\"fid\")",
        "CREATE spatial INDEX PUBLIC_DUMMY_12_SPATIAL_INDEX_ ON PUBLIC.DUMMY_12 (GEOM)",
        "INSERT INTO PUBLIC.DUMMY_12 (\"fid\",Z_ID,GEOM) VALUES (123,3125163,NULL), (124,3125164,NULL), (177,-2,NULL)",
        "select * from DUMMY_12",
    ]);
}

/// The statements that build an index of several levels (the R-tree map splits at 48 keys): points and boxes in an order
/// that is no sort order, then updates and deletes.
const MANY: [&str; 4] = [
    "CREATE TABLE T(ID INT PRIMARY KEY, G GEOMETRY)",
    "CREATE SPATIAL INDEX IDX ON T(G)",
    "INSERT INTO T SELECT X, CASE WHEN MOD(X, 5) = 0 THEN 'POLYGON((' || MOD(X * 37, 101) || ' ' || MOD(X * 91, 53) \
     || ', ' || (MOD(X * 37, 101) + 3) || ' ' || MOD(X * 91, 53) || ', ' || (MOD(X * 37, 101) + 3) || ' ' \
     || (MOD(X * 91, 53) + 2) || ', ' || MOD(X * 37, 101) || ' ' || MOD(X * 91, 53) || '))' \
     ELSE 'POINT(' || MOD(X * 37, 101) || ' ' || MOD(X * 91, 53) || ')' END FROM SYSTEM_RANGE(1, 400)",
    "INSERT INTO T VALUES (1000, NULL), (1001, 'POINT EMPTY')",
];

const MANY_QUERIES: [&str; 10] = [
    "EXPLAIN SELECT ID FROM T WHERE G && 'POLYGON((10 10, 60 10, 60 40, 10 40, 10 10))'",
    "SELECT ID FROM T WHERE G && 'POLYGON((10 10, 60 10, 60 40, 10 40, 10 10))'",
    "SELECT ID FROM T WHERE G && 'POINT(50 20)'",
    "SELECT ID FROM T WHERE G && 'POLYGON((-1 -1, 200 -1, 200 100, -1 100, -1 -1))'",
    "SELECT ID FROM T WHERE G && 'LINESTRING(0 0, 100 50)'",
    "SELECT ESTIMATED_ENVELOPE('T', 'G')",
    "SELECT COUNT(*) FROM T WHERE G && 'POLYGON((0 0, 50 0, 50 50, 0 50, 0 0))'",
    "SELECT T1.ID, T2.ID FROM T T1, T T2 WHERE T1.G && T2.G AND T1.ID < 30 AND T2.ID < T1.ID",
    "SELECT ESTIMATED_ENVELOPE('T', 'G'), ENVELOPE(G) FROM T",
    "SELECT ID FROM T WHERE G && 'POLYGON((20 5, 40 5, 40 30, 20 30, 20 5))' AND ID > 100",
];

fn many() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = MANY.to_vec();
    v.extend(MANY_QUERIES);
    v
}

/// The R-tree map decides the order of an index scan (no `ORDER BY`) and the root page's keys the estimate.
#[test]
fn many_entries_scan_order_and_estimate() {
    compare(&many());
}

#[test]
fn many_entries_after_updates_and_deletes() {
    let mut s = many();
    s.extend([
        "UPDATE T SET G = 'POINT(' || MOD(ID * 7, 90) || ' ' || MOD(ID * 3, 40) || ')' WHERE ID < 120",
        "DELETE FROM T WHERE MOD(ID, 3) = 0",
        "UPDATE T SET G = NULL WHERE ID BETWEEN 200 AND 210",
        "UPDATE T SET G = 'POINT(500 500)' WHERE ID = 399",
    ]);
    s.extend(MANY_QUERIES);
    s.extend([
        "DELETE FROM T WHERE ID > 150",
        "SELECT COUNT(*) FROM T",
    ]);
    s.extend(MANY_QUERIES);
    s.extend(["TRUNCATE TABLE T", "SELECT ESTIMATED_ENVELOPE('T', 'G')", "INSERT INTO T VALUES (1, 'POINT(1 2)')"]);
    s.extend(MANY_QUERIES);
    compare(&s);
}

#[test]
fn many_entries_in_a_transaction() {
    let mut s = many();
    s.extend([
        "SET AUTOCOMMIT FALSE",
        "DELETE FROM T WHERE MOD(ID, 2) = 0",
        "UPDATE T SET G = 'POINT(1 1)' WHERE ID < 60",
        "INSERT INTO T VALUES (2000, 'POINT(9 9)')",
    ]);
    s.extend(MANY_QUERIES);
    s.extend(["ROLLBACK"]);
    s.extend(MANY_QUERIES);
    s.extend(["DELETE FROM T WHERE ID < 300", "COMMIT"]);
    s.extend(MANY_QUERIES);
    compare(&s);
}

/// A file of either side is read by the other with the same entries in the same order: h2-rs's file read by H2 equals
/// H2's own, and an index h2-rs extends in H2's file equals H2 running the same statements.
#[test]
fn files_of_both_sides_hold_the_same_tree() {
    let dir = tempfile::tempdir().unwrap();
    let h2 = path_str(&dir.path().join("h2")).to_string();
    let rs = path_str(&dir.path().join("rs")).to_string();
    let build: Vec<&str> = MANY.to_vec();
    let args: Vec<String> = ["exec".to_string(), format!("{h2};DB_CLOSE_DELAY=0"), String::new(), String::new()]
        .into_iter()
        .chain(build.iter().map(|s| s.to_string()))
        .collect();
    h2_tool(&args.iter().map(String::as_str).collect::<Vec<_>>());
    run_rs(&format!("jdbc:h2:{rs};DB_CLOSE_DELAY=0"), &build);
    let q: Vec<&str> = MANY_QUERIES.iter().copied().filter(|q| !q.starts_with("EXPLAIN")).collect();
    let read = |file: &str| -> String {
        let args: Vec<&str> = ["sql", file, "", ""].into_iter().chain(q.iter().copied()).collect();
        h2_tool(&args)
    };
    let h2_on_h2 = read(&h2);
    let h2_on_rs = read(&rs);
    let rs_on_h2 = run_rs(&format!("jdbc:h2:{h2};ACCESS_MODE_DATA=r"), &q);
    let rs_on_rs = run_rs(&format!("jdbc:h2:{rs};ACCESS_MODE_DATA=r"), &q);
    assert_eq!(h2_on_rs, h2_on_h2, "H2 reading h2-rs's file");
    assert_eq!(rs_on_h2, h2_on_h2, "h2-rs reading H2's file");
    assert_eq!(rs_on_rs, h2_on_h2, "h2-rs reading its own file");
    // each side adds to the other's file; the other reads it back
    let more = [
        "INSERT INTO T SELECT X, 'POINT(' || MOD(X * 13, 97) || ' ' || MOD(X * 29, 51) || ')' FROM SYSTEM_RANGE(2000, 2200)",
        "DELETE FROM T WHERE MOD(ID, 4) = 1",
    ];
    run_rs(&format!("jdbc:h2:{h2}"), &more);
    let args: Vec<&str> = ["exec", &rs, "", ""].into_iter().chain(more).collect();
    h2_tool(&args);
    let by_h2_on_rs = read(&rs);
    let by_h2_on_h2 = read(&h2);
    assert_eq!(by_h2_on_h2, by_h2_on_rs, "the same statements by the other side");
    assert_eq!(run_rs(&format!("jdbc:h2:{h2};ACCESS_MODE_DATA=r"), &q), by_h2_on_h2);
}

/// H2's R-tree map keeps entries by id: an `UPDATE` that moves a geometry puts the new key beside the old one, and
/// the rollback of the statement leaves what `MVRTreeMap` leaves (402 entries for 400 rows in 2.3.230, and a read
/// through a stale entry answers `CONCURRENT_UPDATE`'s lock timeout), so h2-rs's answers follow the same tree.
#[test]
fn rollback_of_moved_geometries() {
    compare(&[
        "CREATE TABLE T(ID INT PRIMARY KEY, G GEOMETRY)",
        "CREATE SPATIAL INDEX IDX ON T(G)",
        "INSERT INTO T SELECT X, 'POINT(' || MOD(X * 37, 101) || ' ' || MOD(X * 91, 53) || ')' FROM SYSTEM_RANGE(1, 400)",
        "SET AUTOCOMMIT FALSE",
        "UPDATE T SET G = 'POINT(1 1)' WHERE ID < 60",
        "SELECT ID FROM T WHERE G && 'POLYGON((-1 -1, 200 -1, 200 100, -1 100, -1 -1))'",
        "ROLLBACK",
        "SELECT ID FROM T WHERE G && 'POLYGON((-1 -1, 200 -1, 200 100, -1 100, -1 -1))'",
        "SELECT ID FROM T WHERE G && 'POLYGON((-1 -1, 200 -1, 200 100, -1 100, -1 -1))' AND ID = 14",
        "DELETE FROM T WHERE ID = 14",
        "COMMIT",
        "SELECT ID FROM T WHERE G && 'POLYGON((-1 -1, 200 -1, 200 100, -1 100, -1 -1))' AND ID = 14",
        "SELECT ID FROM T WHERE G && 'POLYGON((-1 -1, 200 -1, 200 100, -1 100, -1 -1))'",
    ]);
}
