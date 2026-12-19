//! `SHUTDOWN COMPACT` / `SHUTDOWN DEFRAG` rewrite the database file into a compacted copy (`Store.compact` with
//! `MVStoreTool.compact`). The expected sizes come from H2 2.3.230 itself: the same workload (below) ends as a
//! 106496-byte file after `SHUTDOWN` and as a 36864-byte one after `SHUTDOWN COMPACT` / `SHUTDOWN DEFRAG`.

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn workload(url: &str, last: &str) {
    let mut c = JdbcConnection::connect(url, "sa", "").unwrap();
    let mut s = c.create_statement();
    ok(&mut s, "CREATE TABLE T(ID INT PRIMARY KEY, V VARCHAR(100))");
    ok(&mut s, "CREATE INDEX IV ON T(V)");
    for r in 0..20 {
        ok(&mut s, &format!("INSERT INTO T SELECT x + {}, 'value ' || (x + {}) FROM SYSTEM_RANGE(1, 100)", r * 100, r * 100));
    }
    ok(&mut s, "UPDATE T SET V = V || ' updated' WHERE MOD(ID, 3) = 0");
    ok(&mut s, "DELETE FROM T WHERE MOD(ID, 2) = 0");
    ok(&mut s, "CREATE TABLE B(ID INT PRIMARY KEY, D BLOB)");
    ok(&mut s, "INSERT INTO B VALUES (1, REPEAT('x', 50000))");
    ok(&mut s, last);
    let _ = c.close();
}

fn size_after(last: &str) -> (u64, String) {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/db", dir.path().display());
    workload(&url, last);
    let file = dir.path().join("db.mv.db");
    let size = std::fs::metadata(&file).unwrap().len();
    // the data reopens, the temporary file is gone
    let mut c = JdbcConnection::connect(&url, "sa", "").unwrap();
    let mut s = c.create_statement();
    assert!(s.execute("SELECT COUNT(*), SUM(ID) FROM T").unwrap());
    let rs = s.get_result_set().unwrap();
    let t = format!("{} {}", rs.get_string(0, 0).unwrap(), rs.get_string(0, 1).unwrap());
    assert!(s.execute("SELECT LENGTH(D) FROM B").unwrap());
    assert_eq!(s.get_result_set().unwrap().get_string(0, 0).unwrap(), "50000");
    c.close().unwrap();
    assert!(!dir.path().join("db.mv.db.tempFile").exists());
    (size, t)
}

#[test]
fn shutdown_compact_and_defrag_rewrite_the_file_as_h2_does() {
    let (plain, rows) = size_after("SHUTDOWN");
    assert_eq!(rows, "1000 1000000");
    let (compact, rows) = size_after("SHUTDOWN COMPACT");
    assert_eq!(rows, "1000 1000000");
    let (defrag, rows) = size_after("SHUTDOWN DEFRAG");
    assert_eq!(rows, "1000 1000000");
    assert!(compact < plain, "compact {compact} plain {plain}");
    assert_eq!(compact, 36864, "H2 2.3.230 compacts this workload to 36864 bytes");
    assert_eq!(defrag, 36864);
}

#[test]
fn the_compacted_file_is_one_chunk() {
    use h2database::mvstore::store::{MvStore, StoreConfig};
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/db", dir.path().display());
    workload(&url, "SHUTDOWN COMPACT");
    let file = dir.path().join("db.mv.db");
    let store = MvStore::open_with(&file, StoreConfig { read_only: true, ..StoreConfig::default() }).unwrap();
    // `MVStoreTool.info` of H2's compacted file of this workload lists no chunk but the last ("The last chunk is not
    // listed", "Chunk count: 0"): the one chunk holds every root (a page position keeps its chunk id from bit 38)
    let layout = store.layout_map().unwrap();
    assert!(!layout.keys().any(|k| k.starts_with("chunk.")), "{layout:?}");
    for (k, v) in layout.iter().filter(|(k, _)| k.starts_with("root.")) {
        let pos = u64::from_str_radix(v, 16).unwrap();
        assert_eq!(pos >> 38, 1, "{k}: {v}");
    }
    // every map is saved in that chunk
    assert!(store.map_names().unwrap().len() >= 5);
}
