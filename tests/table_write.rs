//! Row writes with index maintenance (`MVTable.addRow` / `removeRow` / `updateRow`) on the oracle's
//! `keycloakdb.mv.db`, then checked by H2 2.3.230's SQL engine: lookups through each index find the row, H2's
//! unique indexes refuse duplicates of rows written here, and H2 deletes the rows (a missing or stale index entry
//! makes H2 fail with ROW_NOT_FOUND_WHEN_DELETING, 90112).

mod common;

use std::path::{Path, PathBuf};

use h2database::db::Database;
use h2database::db::table::{Table, TableError};
use h2database::mvstore::tx::TransactionStore;
use h2database::mvstore::{DataType, StoreConfig};
use h2database::value::{SearchRow, Value};

fn open(file: &Path) -> (TransactionStore, Table) {
    let mut db = Database::open(file, StoreConfig::default()).unwrap();
    let meta = db.meta_records().unwrap();
    let mut ts = TransactionStore::new(db.into_store(), DataType::Value, 10_000).unwrap();
    ts.init().unwrap();
    let table = Table::open(&mut ts, &meta, "PUBLIC", "MIGRATION_MODEL").unwrap();
    (ts, table)
}

fn close(ts: TransactionStore) {
    ts.close().unwrap().close().unwrap();
}

fn row(id: &str, version: &str, time: i64) -> SearchRow {
    SearchRow {
        key: 0,
        values: vec![Some(Value::Varchar(id.into())), Some(Value::Varchar(version.into())), Some(Value::Bigint(time))],
    }
}

fn fixture(dir: &tempfile::TempDir) -> (PathBuf, PathBuf) {
    let file = common::oracle_copy(dir);
    let base = file.with_extension("").with_extension("");
    (file, base)
}

fn h2(base: &Path, statements: &[&str]) -> String {
    let mut args = vec!["exec", common::path_str(base), "", ""];
    args.extend_from_slice(statements);
    common::h2_tool(&args)
}

#[test]
fn table_has_its_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let (file, _) = fixture(&dir);
    let (mut ts, table) = open(&file);
    let names: Vec<&str> = table.indexes.iter().map(|i| i.def.name.as_str()).collect();
    assert_eq!(
        names,
        ["IDX_UPDATE_TIME", "UK_MIGRATION_VERSION_INDEX_1", "UK_MIGRATION_UPDATE_TIME_INDEX_1", "PRIMARY_KEY_20"]
    );
    assert_eq!(table.main_index_column, None);
    let tx = ts.begin().unwrap();
    assert!(table.check_indexes(&mut ts, tx).unwrap().is_empty());
    ts.commit(tx).unwrap();
    close(ts);
}

#[test]
fn inserted_row_is_found_through_every_index_by_h2() {
    let dir = tempfile::tempdir().unwrap();
    let (file, base) = fixture(&dir);
    let before = h2(&base, &["SELECT COUNT(*) FROM MIGRATION_MODEL"]);
    {
        let (mut ts, mut table) = open(&file);
        let tx = ts.begin().unwrap();
        let key = table.add_row(&mut ts, tx, row("h2rs-1", "h2rs", 42)).unwrap();
        assert!(key > 0);
        assert!(table.check_indexes(&mut ts, tx).unwrap().is_empty());
        ts.commit(tx).unwrap();
        close(ts);
    }
    let out = h2(
        &base,
        &[
            "SELECT ID FROM MIGRATION_MODEL WHERE VERSION = 'h2rs'",
            "SELECT ID FROM MIGRATION_MODEL WHERE ID = 'h2rs-1'",
            "SELECT ID FROM MIGRATION_MODEL WHERE UPDATE_TIME = 42",
            "INSERT INTO MIGRATION_MODEL VALUES ('h2rs-2', 'h2rs', 43)",
            "INSERT INTO MIGRATION_MODEL VALUES ('h2rs-1', 'other', 44)",
            "INSERT INTO MIGRATION_MODEL VALUES ('h2rs-3', 'other', 42)",
            "DELETE FROM MIGRATION_MODEL WHERE ID = 'h2rs-1'",
            "SELECT COUNT(*) FROM MIGRATION_MODEL",
        ],
    );
    assert_eq!(out, format!("h2rs-1\nh2rs-1\nh2rs-1\nerror 23505\nerror 23505\nerror 23505\ncount 1\n{before}"));
}

#[test]
fn updated_row_moves_in_its_indexes_for_h2() {
    let dir = tempfile::tempdir().unwrap();
    let (file, base) = fixture(&dir);
    {
        let (mut ts, mut table) = open(&file);
        let tx = ts.begin().unwrap();
        let key = table.add_row(&mut ts, tx, row("h2rs-1", "h2rs", 42)).unwrap();
        ts.commit(tx).unwrap();
        let tx = ts.begin().unwrap();
        let old = SearchRow { key, ..row("h2rs-1", "h2rs", 42) };
        table.update_row(&mut ts, tx, &old, row("h2rs-1", "h2rs-b", 43)).unwrap();
        assert!(table.check_indexes(&mut ts, tx).unwrap().is_empty());
        ts.commit(tx).unwrap();
        close(ts);
    }
    let out = h2(
        &base,
        &[
            "SELECT ID FROM MIGRATION_MODEL WHERE VERSION = 'h2rs'",
            "SELECT ID FROM MIGRATION_MODEL WHERE VERSION = 'h2rs-b'",
            "SELECT ID FROM MIGRATION_MODEL WHERE UPDATE_TIME = 42",
            "SELECT VERSION FROM MIGRATION_MODEL WHERE UPDATE_TIME = 43",
            "INSERT INTO MIGRATION_MODEL VALUES ('h2rs-2', 'h2rs', 42)",
            "DELETE FROM MIGRATION_MODEL WHERE ID LIKE 'h2rs-%'",
        ],
    );
    assert_eq!(out, "h2rs-1\nh2rs-b\ncount 1\ncount 2\n");
}

#[test]
fn removed_row_leaves_no_index_entries_for_h2() {
    let dir = tempfile::tempdir().unwrap();
    let (file, base) = fixture(&dir);
    let original = h2(&base, &["SELECT ID, VERSION, UPDATE_TIME FROM MIGRATION_MODEL ORDER BY ID"]);
    let first: Vec<String> = original.lines().next().unwrap().split('\t').map(String::from).collect();
    {
        let (mut ts, mut table) = open(&file);
        let tx = ts.begin().unwrap();
        let rows = table.rows(&mut ts, tx).unwrap();
        let victim =
            rows.into_iter().find(|r| r.values[0] == Some(Value::Varchar(first[0].clone()))).expect("row to remove");
        table.remove_row(&mut ts, tx, &victim).unwrap();
        assert!(table.check_indexes(&mut ts, tx).unwrap().is_empty());
        ts.commit(tx).unwrap();
        close(ts);
    }
    let insert = format!("INSERT INTO MIGRATION_MODEL VALUES ('{}', '{}', {})", first[0], first[1], first[2]);
    let lookup = format!("SELECT COUNT(*) FROM MIGRATION_MODEL WHERE VERSION = '{}'", first[1]);
    let out = h2(&base, &[&lookup, &insert, &lookup]);
    assert_eq!(out, "0\ncount 1\n1\n");
}

#[test]
fn duplicate_is_refused_and_rolled_back_to_the_savepoint() {
    let dir = tempfile::tempdir().unwrap();
    let (file, base) = fixture(&dir);
    {
        let (mut ts, mut table) = open(&file);
        let tx = ts.begin().unwrap();
        table.add_row(&mut ts, tx, row("h2rs-1", "h2rs", 42)).unwrap();
        // same VERSION: the unique index refuses it after the primary index and IDX_UPDATE_TIME took it
        match table.add_row(&mut ts, tx, row("h2rs-2", "h2rs", 43)) {
            Err(TableError::DuplicateKey { index, .. }) => assert_eq!(index, "UK_MIGRATION_VERSION_INDEX_1"),
            other => panic!("{other:?}"),
        }
        // same ID: refused by the primary key index, the last one
        match table.add_row(&mut ts, tx, row("h2rs-1", "other", 44)) {
            Err(TableError::DuplicateKey { index, .. }) => assert_eq!(index, "PRIMARY_KEY_20"),
            other => panic!("{other:?}"),
        }
        assert!(table.check_indexes(&mut ts, tx).unwrap().is_empty());
        ts.commit(tx).unwrap();

        // another transaction's uncommitted duplicate is a concurrent update
        let t1 = ts.begin().unwrap();
        let t2 = ts.begin().unwrap();
        table.add_row(&mut ts, t1, row("h2rs-5", "five", 50)).unwrap();
        match table.add_row(&mut ts, t2, row("h2rs-6", "five", 60)) {
            Err(TableError::ConcurrentUpdate { table }) => assert_eq!(table, "MIGRATION_MODEL"),
            other => panic!("{other:?}"),
        }
        ts.rollback(t1).unwrap();
        ts.commit(t2).unwrap();
        close(ts);
    }
    let out = h2(
        &base,
        &[
            "SELECT ID, VERSION, UPDATE_TIME FROM MIGRATION_MODEL WHERE ID LIKE 'h2rs-%' ORDER BY ID",
            "DELETE FROM MIGRATION_MODEL WHERE ID LIKE 'h2rs-%'",
        ],
    );
    assert_eq!(out, "h2rs-1\th2rs\t42\ncount 1\n");
}

#[test]
fn uncommitted_insert_is_rolled_back_by_h2_with_its_index_entries() {
    let dir = tempfile::tempdir().unwrap();
    let (file, base) = fixture(&dir);
    {
        let (mut ts, mut table) = open(&file);
        let tx = ts.begin().unwrap();
        table.add_row(&mut ts, tx, row("h2rs-1", "h2rs", 42)).unwrap();
        // the transaction stays open; its undo log is stored with the rest
        close(ts);
    }
    let out = h2(
        &base,
        &[
            "SELECT COUNT(*) FROM MIGRATION_MODEL WHERE VERSION = 'h2rs'",
            "INSERT INTO MIGRATION_MODEL VALUES ('h2rs-1', 'h2rs', 42)",
            "DELETE FROM MIGRATION_MODEL WHERE ID = 'h2rs-1'",
        ],
    );
    assert_eq!(out, "0\ncount 1\ncount 1\n");
}
