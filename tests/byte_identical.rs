//! Files written by this port compared byte for byte with the files H2 2.3.230 writes for the same operations
//!. Only the store header's `created` and its checksum differ by nature: both sides move
//! `FileStore.creationTime` into the future so that every chunk's `time` is 0, because a chunk header's length (and
//! with it every page offset) depends on the digits of `time`.

mod common;

use h2database::mvstore::{DataType, Datum, MvStore, StoreConfig};

/// The header block (4 KiB) without `created` and `fletcher`, and the rest of the file unchanged.
fn masked(file: &std::path::Path) -> Vec<u8> {
    let mut data = std::fs::read(file).unwrap();
    for block in 0..2 {
        let at = block * 4096;
        let end = at + data[at..at + 4096].iter().position(|&b| b == b'\n').expect("header line");
        let line = String::from_utf8(data[at..end].to_vec()).unwrap();
        let kept: Vec<&str> =
            line.split(',').filter(|f| !f.starts_with("created:") && !f.starts_with("fletcher:")).collect();
        let mut out = kept.join(",").into_bytes();
        out.resize(4096, 0);
        data[at..at + 4096].copy_from_slice(&out);
    }
    data
}

/// Index of the first differing byte, if any, with its 4 KiB block.
fn first_difference(a: &[u8], b: &[u8]) -> Option<(usize, usize)> {
    if a.len() != b.len() {
        return Some((a.len().min(b.len()), a.len().min(b.len()) / 4096));
    }
    a.iter().zip(b).position(|(x, y)| x != y).map(|i| (i, i / 4096))
}

fn write_sample_here(file: &std::path::Path, n: i64) {
    let mut store = MvStore::open_with(file, StoreConfig { auto_commit_delay: 0, ..Default::default() }).unwrap();
    store.set_creation_time_for_test(i64::MAX / 2);
    let strings = store.open_map("strings", DataType::String, DataType::String).unwrap();
    let longs = store.open_map("longs", DataType::Long, DataType::ByteArray).unwrap();
    for i in 0..n {
        store
            .put(strings, Datum::Str(format!("key{i}")), Datum::Str(format!("value {} \u{e9}\u{4e2d}\u{1f600}", i * i)))
            .unwrap();
        store.put(longs, Datum::Long(i * 7919 - 1000), Datum::Bytes(vec![i as u8, (i >> 8) as u8, 0, 0xff])).unwrap();
        if i % 1000 == 999 {
            store.commit().unwrap();
        }
    }
    store.commit().unwrap();
    for i in (0..n).step_by(3) {
        store.remove(strings, &Datum::Str(format!("key{i}"))).unwrap();
    }
    for i in (0..n).step_by(5) {
        store.put(longs, Datum::Long(i * 7919 - 1000), Datum::Bytes(vec![0; (i % 7) as usize])).unwrap();
    }
    store.commit().unwrap();
    store.close().unwrap();
}

fn compare_sample(n: i64) {
    let dir = tempfile::tempdir().unwrap();
    let (h2, rs) = (dir.path().join("h2.mv.db"), dir.path().join("rs.mv.db"));
    common::h2_tool(&["genfixed", common::path_str(&h2), &n.to_string()]);
    write_sample_here(&rs, n);
    let (a, b) = (masked(&h2), masked(&rs));
    if let Ok(keep) = std::env::var("H2RS_KEEP_FILES") {
        std::fs::copy(&h2, format!("{keep}/h2-{n}.mv.db")).unwrap();
        std::fs::copy(&rs, format!("{keep}/rs-{n}.mv.db")).unwrap();
    }
    assert_eq!(first_difference(&a, &b), None, "n = {n}: H2's file and this port's differ (offset, block)");
}

#[test]
fn small_store_is_byte_identical() {
    compare_sample(100);
}

#[test]
fn multi_chunk_store_is_byte_identical() {
    compare_sample(2000);
}

#[test]
fn larger_store_is_byte_identical() {
    compare_sample(5000);
}

/// The scenarios of `H2Tool genvar`, on one map "m" of strings.
fn run_scenario(file: &std::path::Path, scenario: &str, level: i32) {
    let cfg = || StoreConfig { auto_commit_delay: 0, compression_level: level, ..Default::default() };
    let mut store = MvStore::open_with(file, cfg()).unwrap();
    store.set_creation_time_for_test(i64::MAX / 2);
    let m = store.open_map("m", DataType::String, DataType::String).unwrap();
    let filler: String = (0..700).map(|k| (b'a' + (k % 26) as u8) as char).collect();
    let put = |store: &mut MvStore, k: String, v: String| {
        store.put(m, Datum::Str(k), Datum::Str(v)).unwrap();
    };
    match scenario {
        "big" => {
            for i in 0..400 {
                put(&mut store, format!("k{i}"), format!("{i}{filler}"));
                if i % 100 == 99 {
                    store.commit().unwrap();
                }
            }
            store.commit().unwrap();
        }
        "churn" => {
            for i in 0..3000 {
                put(&mut store, format!("key{i}"), format!("v{i}"));
                if i % 300 == 299 {
                    store.commit().unwrap();
                }
            }
            store.commit().unwrap();
            for i in 0..3000 {
                if i % 10 != 0 {
                    store.remove(m, &Datum::Str(format!("key{i}"))).unwrap();
                }
            }
            store.commit().unwrap();
        }
        "reopen" => {
            for i in 0..500 {
                put(&mut store, format!("key{i}"), format!("value {i}"));
                if i % 100 == 99 {
                    store.commit().unwrap();
                }
            }
            store.commit().unwrap();
            store.close().unwrap();
            store = MvStore::open_with(file, cfg()).unwrap();
            store.set_creation_time_for_test(i64::MAX / 2);
            let m = store.open_map("m", DataType::String, DataType::String).unwrap();
            for i in (0..500).step_by(2) {
                store.remove(m, &Datum::Str(format!("key{i}"))).unwrap();
            }
            for i in 500..700 {
                store.put(m, Datum::Str(format!("key{i}")), Datum::Str(format!("later {i}"))).unwrap();
            }
            store.commit().unwrap();
        }
        other => panic!("{other}"),
    }
    store.close().unwrap();
}

fn compare_scenario(scenario: &str, level: i32) {
    let dir = tempfile::tempdir().unwrap();
    let (h2, rs) = (dir.path().join("h2.mv.db"), dir.path().join("rs.mv.db"));
    common::h2_tool(&["genvar", common::path_str(&h2), scenario, &level.to_string()]);
    run_scenario(&rs, scenario, level);
    if let Ok(keep) = std::env::var("H2RS_KEEP_FILES") {
        std::fs::copy(&h2, format!("{keep}/h2-{scenario}-{level}.mv.db")).unwrap();
        std::fs::copy(&rs, format!("{keep}/rs-{scenario}-{level}.mv.db")).unwrap();
    }
    let (a, b) = (masked(&h2), masked(&rs));
    assert_eq!(first_difference(&a, &b), None, "{scenario}, compression {level} (offset, block)");
}

#[test]
fn pages_split_by_memory_are_byte_identical() {
    compare_scenario("big", 0);
}

#[test]
fn compaction_on_close_is_byte_identical() {
    compare_scenario("churn", 0);
}

#[test]
fn reopened_store_is_byte_identical() {
    compare_scenario("reopen", 0);
}

#[test]
fn lzf_pages_are_byte_identical() {
    compare_scenario("big", 1);
}

/// Java's `Deflater` is zlib; flate2's `zlib` backend (libz-sys) is what gives the same bytes: miniz_oxide and zlib-rs
/// (and zlib-ng's algorithms) produce different, equally valid streams.
#[test]
fn deflate_pages_are_byte_identical() {
    compare_scenario("big", 2);
}

// ---- SQL level ----

/// The chunk headers of a file, in file order: `(block, header line)`. A chunk starts at a 4 KiB block with `chunk:`.
fn chunk_headers(file: &std::path::Path) -> Vec<(usize, String)> {
    let data = std::fs::read(file).unwrap();
    (2..data.len() / 4096)
        .filter_map(|b| {
            let rest = &data[b * 4096..];
            let end = rest.iter().position(|&c| c == b'\n')?;
            // a chunk header has no `block:` field (that is a layout-map value, which may also start a block)
            let line = String::from_utf8_lossy(&rest[..end]).trim_end().to_string();
            (line.starts_with("chunk:") && !line.contains(",block:") && line.contains(",version:")).then_some((b, line))
        })
        .collect()
}

/// The script of `H2Tool sqlscript`: create table, `rows` single-row inserts in autocommit, create index, delete a
/// third, shutdown.
fn run_sql_script(db: &std::path::Path, rows: i64, before: Option<&str>) {
    // H2 opens a database with its background writer (autoCommitDelay 500 ms), a thread this port's embedded API does
    // not have: the test opens in the writer's mode and never ticks it, as a script that ends within the delay
    // (a few hundred ms) is not ticked on H2's side either
    let conn = h2database::engine::database::open_with_background_writer(|| {
        h2database::jdbc::JdbcConnection::connect(&format!("jdbc:h2:{}", db.display()), "sa", "").unwrap()
    });
    let mut st = conn.create_statement();
    if let Some(sql) = before {
        st.execute(sql).unwrap();
    }
    st.execute("CREATE TABLE T(ID INT PRIMARY KEY, NAME VARCHAR(100))").unwrap();
    for i in 0..rows {
        st.execute(&format!("INSERT INTO T VALUES({i}, 'name {i}')")).unwrap();
    }
    st.execute("CREATE INDEX IDX_NAME ON T(NAME)").unwrap();
    st.execute("DELETE FROM T WHERE MOD(ID, 3) = 0").unwrap();
    st.execute("SHUTDOWN").unwrap();
}

#[test]
fn sql_script_writes_the_chunks_h2_writes() {
    let dir = tempfile::tempdir().unwrap();
    let (h2, rs) = (dir.path().join("h2"), dir.path().join("rs"));
    common::h2_tool(&["sqlscript", common::path_str(&h2), "3000", "future"]);
    run_sql_script(&rs, 3000, None);
    let (h2, rs) = (dir.path().join("h2.mv.db"), dir.path().join("rs.mv.db"));
    let ids = |f: &std::path::Path| chunk_headers(f).into_iter().map(|(b, l)| (b, l.split(',').next().unwrap().to_string())).collect::<Vec<_>>();
    if let Ok(keep) = std::env::var("H2RS_KEEP_FILES") {
        std::fs::copy(&h2, format!("{keep}/h2-sql.mv.db")).unwrap();
        std::fs::copy(&rs, format!("{keep}/rs-sql.mv.db")).unwrap();
    }
    let sizes = (std::fs::metadata(&h2).unwrap().len(), std::fs::metadata(&rs).unwrap().len());
    assert_eq!((ids(&h2), sizes.0), (ids(&rs), sizes.1), "chunks (block, id) and file size: H2 on the left");
}

/// One field of a chunk header line (`chunk:2,len:10,pages:106,...`).
fn header_field(line: &str, name: &str) -> String {
    line.split(',').find_map(|f| f.strip_prefix(&format!("{name}:"))).unwrap_or_default().to_string()
}

/// an earlier change: CREATE INDEX on a non-empty table builds through two temp buffer maps in H2
/// (`MVTable.rebuildIndexBlockMerge`: `addRowsToBuffer` for the full buffer, an empty one, then `addBufferedRows`
/// with `putCommitted`), so the last map id of the chunk (`map:`) is two higher and the index map's leaves are
/// those of keys put in sorted order (`pages:`).
#[test]
fn create_index_on_a_non_empty_table_builds_as_h2() {
    compare_index_build(None);
}

/// The same with `MAX_MEMORY_ROWS 2000`: batches of 1000 rows, three temp maps and a three-way merge.
#[test]
fn create_index_in_several_batches_builds_as_h2() {
    compare_index_build(Some("SET MAX_MEMORY_ROWS 2000"));
}

fn compare_index_build(before: Option<&str>) {
    let dir = tempfile::tempdir().unwrap();
    let (h2, rs) = (dir.path().join("h2"), dir.path().join("rs"));
    let mut args = vec!["sqlscript", common::path_str(&h2), "3000", "future"];
    args.extend(before);
    common::h2_tool(&args);
    run_sql_script(&rs, 3000, before);
    let fields = |f: &str| {
        chunk_headers(&dir.path().join(f))
            .into_iter()
            .map(|(b, l)| (b, ["len", "pages", "map", "next", "version"].map(|n| header_field(&l, n))))
            .collect::<Vec<_>>()
    };
    assert_eq!(fields("h2.mv.db"), fields("rs.mv.db"), "chunk (block, len/pages/map/next/version): H2 on the left");
}

/// an earlier change: auto-analyze rewrites table T's SYS row with `SELECTIVITY` values (33 bytes in table.0's leaf), which
/// moves every later page, so the chunk headers' `max` and `root` (a page position) equal H2's only when the SYS row's
/// length does.
#[test]
fn sql_script_page_positions_follow_auto_analyze() {
    let dir = tempfile::tempdir().unwrap();
    let (h2, rs) = (dir.path().join("h2"), dir.path().join("rs"));
    common::h2_tool(&["sqlscript", common::path_str(&h2), "3000", "future"]);
    run_sql_script(&rs, 3000, None);
    // chunk 1 (the database's creation) is left out. The random hex salt and hash of user SA go through LZF in the page
    // that holds them, whose compressed length depends on the digits by a byte now and then, on either side, and every
    // later page offset moves with it: the root position may differ by a few bytes, never by the 33 bytes of the
    // `SELECTIVITY` values
    let fields = |f: &str| {
        chunk_headers(&dir.path().join(f))
            .into_iter()
            .skip(1)
            .map(|(b, l)| (b, ["len", "pages", "max", "map", "next", "version"].map(|n| header_field(&l, n)), header_field(&l, "root")))
            .collect::<Vec<_>>()
    };
    let (h2_chunks, rs_chunks) = (fields("h2.mv.db"), fields("rs.mv.db"));
    assert_eq!(
        h2_chunks.iter().map(|c| (&c.0, &c.1)).collect::<Vec<_>>(),
        rs_chunks.iter().map(|c| (&c.0, &c.1)).collect::<Vec<_>>(),
        "chunk (block, len/pages/max/map/next/version): H2 left"
    );
    for (h, r) in h2_chunks.iter().zip(&rs_chunks) {
        let offset = |root: &str| (u64::from_str_radix(root, 16).unwrap() >> 6) as i64;
        let moved = (offset(&h.2) - offset(&r.2)).abs();
        assert!(moved <= 4, "chunk at block {}: root {} (H2) and {} differ by {moved} bytes", h.0, h.2, r.2);
    }
}

/// The whole file of the 0030 SQL script, byte for byte, with the one stamp H2 takes from the real clock (chunk 1's
/// `time`, read from H2's file and given to this port) and the header's `created` / `fletcher` aside. Three values H2
/// draws at random per run are read from H2's run and given to this port (doc-hidden hooks): the chunk-1 time, the SA
/// user's salt (`ThreadLocalRandom`, hash follows) and the identity hash of `NullValueDataType.INSTANCE` (the `val:`
/// registry key of the lobRef and index maps, and the order of the type list in the layout page). Nothing else is masked.
#[test]
fn sql_script_file_is_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let (h2, rs) = (dir.path().join("h2"), dir.path().join("rs"));
    let out = common::h2_tool(&["sqlscript", common::path_str(&h2), "3000", "future"]);
    let salt_hex = out.lines().find_map(|l| l.strip_prefix("salt=")).expect("H2Tool prints the SA salt").trim();
    let salt: [u8; 8] = (0..8).map(|i| u8::from_str_radix(&salt_hex[2 * i..2 * i + 2], 16).unwrap()).collect::<Vec<_>>().try_into().unwrap();
    let null_identity = out
        .lines()
        .find_map(|l| l.strip_prefix("nullidentity="))
        .map(|h| u32::from_str_radix(h.trim(), 16).expect("hex identity hash") as i32)
        .expect("H2Tool prints the identity hash of NullValueDataType");
    let (h2, rs_file) = (dir.path().join("h2.mv.db"), dir.path().join("rs.mv.db"));
    let time = i64::from_str_radix(&header_field(&chunk_headers(&h2)[0].1, "time"), 16).unwrap();
    h2database::mvstore::store::with_fixed_time_since_creation(time, || {
        h2database::mvstore::tx::with_fixed_null_identity(null_identity, || {
            h2database::engine::database::with_fixed_user_salt(salt, || run_sql_script(&rs, 3000, None))
        })
    });
    if let Ok(keep) = std::env::var("H2RS_KEEP_FILES") {
        std::fs::copy(&h2, format!("{keep}/h2-sql2.mv.db")).unwrap();
        std::fs::copy(&rs_file, format!("{keep}/rs-sql2.mv.db")).unwrap();
    }
    assert_eq!(
        first_difference(&masked(&h2), &masked(&rs_file)),
        None,
        "H2's file and this port's differ (offset, block)"
    );
}
