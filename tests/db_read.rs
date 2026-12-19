//! The SQL-level content of the oracle's `keycloakdb.mv.db`, decoded here (type registry, `SYS`, table rows,
//! LOBs) and compared with what H2 2.3.230 itself returns over JDBC for the same file.

mod common;

use std::path::PathBuf;

use h2database::db::Database;
use h2database::mvstore::{DataType, StoreConfig};

/// Opens a private copy of the fixture (kept alive by the returned directory).
fn open() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let copy = common::oracle_copy(&dir);
    let db = Database::open(copy, StoreConfig { read_only: true, ..Default::default() }).unwrap();
    (dir, db)
}

/// A copy of the fixture for H2 to open (H2 may touch the file); returns the path without `.mv.db`.
fn h2_copy(dir: &tempfile::TempDir) -> PathBuf {
    let copy = dir.path().join("kc.mv.db");
    std::fs::copy(common::oracle_fixture(), &copy).unwrap();
    dir.path().join("kc")
}

fn h2_sql(db: &std::path::Path, sql: &str) -> String {
    // Keycloak's dev-file database has the user "" with an empty password (SYS: CREATE USER IF NOT EXISTS "")
    common::h2_tool(&["sql", common::path_str(db), "", "", sql])
}

#[test]
fn type_registry_keys_are_the_types_hash_codes() {
    let (_dir, db) = open();
    let registry = db.registry();
    assert!(registry.len() > 100, "{}", registry.len());
    assert_eq!(Some(&DataType::Long), registry.get("8fa25204"));
    let mut checked = 0;
    for (key, t) in registry {
        if let Some(expected) = t.registration_key() {
            assert_eq!(key, &expected, "{t:?}");
            checked += 1;
        }
    }
    // types over NullValueDataType keep Java's identity hash and cannot be recomputed
    assert!(checked > 50, "{checked}");
}

#[test]
fn sys_table_starts_like_every_h2_database() {
    let (_dir, mut db) = open();
    let sys = db.meta_records().unwrap();
    assert_eq!("SET CREATE_BUILD 230", sys[0].sql);
    assert_eq!("CREATE USER IF NOT EXISTS \"\" SALT '' HASH '' ADMIN", sys[1].sql);
    assert!(sys.iter().any(|r| r.sql.starts_with("CREATE CACHED TABLE \"PUBLIC\".\"REALM\"(")));
}

#[test]
fn tables_and_columns_equal_information_schema() {
    let dir = tempfile::tempdir().unwrap();
    let h2 = h2_copy(&dir);
    let expected = h2_sql(
        &h2,
        "SELECT TABLE_NAME, COLUMN_NAME FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_SCHEMA = 'PUBLIC' \
         ORDER BY TABLE_NAME, ORDINAL_POSITION",
    );
    let (_dir, mut db) = open();
    let mut tables = db.tables().unwrap();
    tables.retain(|t| t.schema == "PUBLIC");
    tables.sort_by(|a, b| a.name.cmp(&b.name));
    let mut actual = String::new();
    for t in &tables {
        for (c, _) in &t.columns {
            actual.push_str(&format!("{}\t{}\n", t.name, c));
        }
    }
    assert_eq!(expected, actual);
}

/// Every row of every Keycloak table, as `ResultSet.getString` renders it, in row key order.
#[test]
fn every_row_equals_h2s() {
    let dir = tempfile::tempdir().unwrap();
    let h2 = h2_copy(&dir);
    let (_dir, mut db) = open();
    let mut tables = db.tables().unwrap();
    tables.retain(|t| t.schema == "PUBLIC");
    tables.sort_by(|a, b| a.name.cmp(&b.name));
    // one H2 run for all tables: one query per line of a script
    let mut script = String::new();
    let mut actual_all = String::new();
    let mut total_rows = 0;
    for t in &tables {
        let cols: Vec<String> = t.columns.iter().map(|(c, _)| format!("\"{c}\"")).collect();
        let sql = format!("SELECT '{}', {} FROM \"PUBLIC\".\"{}\" ORDER BY _ROWID_", t.name, cols.join(", "), t.name);
        script.push_str(&sql);
        script.push('\n');
        let rows = db.table_rows(t.id).unwrap();
        total_rows += rows.len();
        for row in rows {
            let mut line = t.name.clone();
            for i in 0..t.columns.len() {
                let v = row.values.get(i).cloned().flatten().unwrap_or(h2database::value::Value::Null);
                line.push('\t');
                line.push_str(&db.value_string(&v).unwrap().unwrap_or_else(|| "null".into()));
            }
            actual_all.push_str(&line);
            actual_all.push('\n');
        }
    }
    assert!(total_rows > 500, "{total_rows}");
    let script_file = dir.path().join("rows.sql");
    std::fs::write(&script_file, script).unwrap();
    let expected_all = h2_sql(&h2, &format!("@{}", common::path_str(&script_file)));
    assert_eq!(expected_all, actual_all);
}

/// A row changed here (committed through the table's primary map) is what H2's SQL engine then returns, both
/// with the database opened read-only and read-write.
#[test]
fn h2_sql_reads_a_row_changed_here() {
    let dir = tempfile::tempdir().unwrap();
    let h2 = h2_copy(&dir);
    let file = dir.path().join("kc.mv.db");
    let mut db = Database::open(&file, StoreConfig::default()).unwrap();
    let (t, rows) = db.rows_of("REALM").unwrap().unwrap();
    let name = t.column_index("NAME").unwrap();
    let lifespan = t.column_index("ACCESS_TOKEN_LIFESPAN").unwrap();
    let mut master =
        rows.into_iter().find(|r| r.values[name] == Some(h2database::value::Value::Varchar("master".into()))).unwrap();
    master.values[lifespan] = Some(h2database::value::Value::Integer(4242));
    db.put_table_row(t.id, master).unwrap();
    db.close().unwrap();

    let q = "SELECT NAME, ACCESS_TOKEN_LIFESPAN FROM REALM ORDER BY NAME";
    assert_eq!("master\t4242\n", h2_sql(&h2, q));
    assert_eq!("master\t4242\n", common::h2_tool(&["sqlrw", common::path_str(&h2), "", "", q]));
    // and the file H2 closed again reads back here
    let mut db = open_at(&file);
    let (t, rows) = db.rows_of("REALM").unwrap().unwrap();
    let lifespan = t.column_index("ACCESS_TOKEN_LIFESPAN").unwrap();
    assert_eq!(Some(h2database::value::Value::Integer(4242)), rows[0].values[lifespan]);
}

fn open_at(file: &std::path::Path) -> Database {
    Database::open(file, StoreConfig { read_only: true, ..Default::default() }).unwrap()
}
