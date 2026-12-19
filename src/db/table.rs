//! Row writes as `org.h2.mvstore.db.MVTable` performs them: every index of the table is maintained in the same
//! transaction, in H2's order (primary index first, then secondary indexes by object id; removal in reverse),
//! under a savepoint that is rolled back when one index refuses the row.
//!
//! - `MVPrimaryIndex`: `table.<id>`, row key → row; row keys come from `lastKey` (the largest key in the map,
//!   uncommitted ones included) or, for a primary key over one `INTEGER` / `BIGINT` column, from that column
//!   (`MVDelegateIndex`, which has no map of its own).
//! - `MVSecondaryIndex`: `index.<id>`, index row (indexed columns + row key) → `NULL`; unique indexes check
//!   duplicates against committed and uncommitted entries (`checkUnique`).
//!
//! Errors are reported structurally ([`TableError`]); the SQL messages H2 builds from them (`DUPLICATE_KEY_1`
//! with the index description and values, `CONCURRENT_UPDATE_1`, `ROW_NOT_FOUND_WHEN_DELETING_1`) belong to the
//! SQL engine, which is not ported yet. LOB values are written as given (`ValueLob.copy` is not ported).

use std::collections::BTreeSet;
use std::sync::Arc;

use super::MetaRecord;
use super::ddl::{self, IndexDef, NullsDistinct, TableDef};
use crate::mvstore::error::MvStoreError;
use crate::mvstore::tx::{TransactionStore, Tx, TxMap};
use crate::mvstore::types::RowType;
use crate::mvstore::{DataType, Datum, MapId};
use crate::value::{SearchRow, Value};

#[derive(Debug)]
pub enum TableError {
    Store(MvStoreError),
    /// `ErrorCode.DUPLICATE_KEY_1` (23505): `index` already holds `existing` (a committed entry).
    DuplicateKey {
        index: String,
        existing: SearchRow,
    },
    /// `ErrorCode.CONCURRENT_UPDATE_1` (90131): the duplicate is an uncommitted entry of another transaction.
    ConcurrentUpdate {
        table: String,
    },
    /// `ErrorCode.ROW_NOT_FOUND_WHEN_DELETING_1` (90112).
    RowNotFoundWhenDeleting {
        index: String,
        key: i64,
    },
    /// The schema in `SYS` is not one this port can maintain.
    Unsupported(String),
}

impl From<MvStoreError> for TableError {
    fn from(e: MvStoreError) -> Self {
        TableError::Store(e)
    }
}

impl std::fmt::Display for TableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for TableError {}

pub type TableResult<T> = std::result::Result<T, TableError>;

/// A secondary index map with its definition.
#[derive(Clone, Debug)]
pub struct SecondaryIndex {
    pub def: IndexDef,
    pub map: MapId,
    /// Column positions of the index columns, in index order.
    pub columns: Vec<usize>,
}

/// A table opened for writing.
#[derive(Clone, Debug)]
pub struct Table {
    pub def: TableDef,
    pub primary: MapId,
    /// `MVPrimaryIndex.mainIndexColumn`: the column holding the row key, if any.
    pub main_index_column: Option<usize>,
    pub indexes: Vec<SecondaryIndex>,
    last_key: i64,
}

fn row_type_of(ts: &TransactionStore, map: MapId) -> TableResult<RowType> {
    match ts.store().map_types(map)?.0 {
        DataType::Row(rt) => Ok(rt),
        other => Err(TableError::Unsupported(format!("index key type {other:?}"))),
    }
}

impl Table {
    /// Opens table `schema.name` as `MVTable` sees it after `Database.open`: its definition and indexes come from
    /// the `SYS` records.
    pub fn open(ts: &mut TransactionStore, meta: &[MetaRecord], schema: &str, name: &str) -> TableResult<Table> {
        let def = meta
            .iter()
            .filter(|r| r.object_type == 0)
            .filter_map(|r| ddl::parse_create_table(r.id, &r.sql))
            .find(|t| t.schema == schema && t.name == name)
            .ok_or_else(|| TableError::Unsupported(format!("no table {schema}.{name}")))?;
        let primary = ts.open_versioned_map(&format!("table.{}", def.id), None, None)?;
        let mut index_defs: Vec<IndexDef> = meta
            .iter()
            .filter(|r| r.object_type == 1)
            .filter_map(|r| ddl::parse_create_index(r.id, &r.sql))
            .filter(|i| i.table_schema == schema && i.table == name)
            .collect();
        index_defs.sort_by_key(|i| i.id);
        let mut main_index_column = None;
        let mut indexes = Vec::new();
        for idef in index_defs {
            let map_name = format!("index.{}", idef.id);
            let columns = idef
                .columns
                .iter()
                .map(|c| def.column_index(c).ok_or_else(|| TableError::Unsupported(format!("no column {c}"))))
                .collect::<TableResult<Vec<_>>>()?;
            if ts.store().map_id(&map_name)?.is_none() {
                if idef.kind == ddl::IndexKind::PrimaryKey && columns.len() == 1 {
                    // MVDelegateIndex: the primary key column is the row key
                    main_index_column = Some(columns[0]);
                    continue;
                }
                return Err(TableError::Unsupported(format!("index {} has no map", idef.name)));
            }
            let map = ts.open_versioned_map(&map_name, None, None)?;
            let rt = row_type_of(ts, map)?;
            let expected: Vec<i32> = columns.iter().map(|&c| c as i32).collect();
            if rt.indexes.as_deref() != Some(&expected[..]) {
                return Err(TableError::Unsupported(format!(
                    "index {} columns {:?} differ from its row type {:?}",
                    idef.name, expected, rt.indexes
                )));
            }
            indexes.push(SecondaryIndex { def: idef, map, columns });
        }
        let last_key = ts.store().last_key(primary)?.and_then(|k| k.as_long()).unwrap_or(0);
        Ok(Table { def, primary, main_index_column, indexes, last_key })
    }

    fn primary_map(&self, ts: &mut TransactionStore, tx: Tx) -> TableResult<TxMap> {
        Ok(ts.open_map_x(tx, self.primary)?)
    }

    /// `MVSecondaryIndex.convertToKey`: the indexed columns and the row key.
    fn index_key(&self, index: &SecondaryIndex, row: &SearchRow) -> SearchRow {
        let mut values = vec![None; self.def.columns.len()];
        for &c in &index.columns {
            values[c] = Some(row.values.get(c).cloned().flatten().unwrap_or(Value::Null));
        }
        SearchRow { key: row.key, values }
    }

    /// `Index.needsUniqueCheck`.
    fn needs_unique_check(index: &SecondaryIndex, row: &SearchRow) -> bool {
        let is_null = |c: usize| matches!(row.values.get(c), None | Some(None) | Some(Some(Value::Null)));
        match index.def.effective_nulls_distinct() {
            None => false,
            Some(NullsDistinct::NotDistinct) => true,
            Some(NullsDistinct::Distinct) => index.columns.iter().all(|&c| !is_null(c)),
            Some(NullsDistinct::AllDistinct) => index.columns.iter().any(|&c| !is_null(c)),
        }
    }

    /// `MVSecondaryIndex.checkUnique(repeatableRead, map, row, newKey)`.
    fn check_unique(
        &self,
        ts: &TransactionStore,
        map: TxMap,
        index: &SecondaryIndex,
        row: &SearchRow,
        repeatable_read: bool,
        new_key: i64,
    ) -> TableResult<()> {
        let mut from = self.index_key(index, row);
        from.key = i64::MIN;
        let mut to = from.clone();
        to.key = i64::MAX;
        let (from, to) = (Datum::Row(Arc::new(from)), Datum::Row(Arc::new(to)));
        if repeatable_read {
            for (k, _) in ts.entries(map, Some(&from), Some(&to), false)? {
                if let Datum::Row(r) = &k {
                    if r.key != new_key && !ts.is_deleted_by_current_transaction(map, &k)? {
                        return Err(TableError::DuplicateKey {
                            index: index.def.name.clone(),
                            existing: SearchRow::clone(r),
                        });
                    }
                }
            }
        }
        for k in ts.keys_uncommitted(map, Some(&from), Some(&to))? {
            if let Datum::Row(r) = &k {
                if r.key != new_key {
                    if ts.get(map, &k)?.is_some() {
                        return Err(TableError::DuplicateKey {
                            index: index.def.name.clone(),
                            existing: SearchRow::clone(r),
                        });
                    }
                    return Err(TableError::ConcurrentUpdate { table: self.def.name.clone() });
                }
            }
        }
        Ok(())
    }

    /// `MVSecondaryIndex.add`.
    fn index_add(&self, ts: &mut TransactionStore, tx: Tx, index: &SecondaryIndex, row: &SearchRow) -> TableResult<()> {
        let map = ts.open_map_x(tx, index.map)?;
        let check = Self::needs_unique_check(index, row);
        if check {
            let repeatable_read = !ts.isolation_level(tx)?.allow_non_repeatable_read();
            self.check_unique(ts, map, index, row, repeatable_read, i64::MIN)?;
        }
        ts.put(map, Datum::Row(Arc::new(self.index_key(index, row))), Datum::Value(Value::Null))?;
        if check {
            self.check_unique(ts, map, index, row, false, row.key)?;
        }
        Ok(())
    }

    /// `MVSecondaryIndex.remove`.
    fn index_remove(
        &self,
        ts: &mut TransactionStore,
        tx: Tx,
        index: &SecondaryIndex,
        row: &SearchRow,
    ) -> TableResult<()> {
        let map = ts.open_map_x(tx, index.map)?;
        if ts.remove(map, Datum::Row(Arc::new(self.index_key(index, row))))?.is_none() {
            return Err(TableError::RowNotFoundWhenDeleting { index: index.def.name.clone(), key: row.key });
        }
        Ok(())
    }

    fn stored_row(row: &SearchRow) -> Datum {
        Datum::Row(Arc::new(SearchRow { key: 0, values: row.values.clone() }))
    }

    /// `MVPrimaryIndex.add`: assigns the row key.
    fn primary_add(&mut self, ts: &mut TransactionStore, tx: Tx, row: &mut SearchRow) -> TableResult<()> {
        match self.main_index_column {
            None => {
                if row.key == 0 {
                    self.last_key += 1;
                    row.key = self.last_key;
                }
            }
            Some(c) => {
                row.key = row
                    .values
                    .get(c)
                    .cloned()
                    .flatten()
                    .and_then(|v| v.as_i64())
                    .ok_or_else(|| TableError::Unsupported("row key column is not a number".into()))?;
            }
        }
        let map = self.primary_map(ts, tx)?;
        let key = Datum::Long(row.key);
        if let Some(Datum::Row(old)) = ts.put_if_absent(map, key.clone(), Self::stored_row(row))? {
            let mut old = Arc::unwrap_or_clone(old);
            old.key = row.key;
            let committed = ts.get(map, &key)?.is_some() || ts.get_from_snapshot(map, &key)?.is_some();
            return Err(if committed {
                TableError::DuplicateKey { index: format!("PRIMARY KEY ON {}", self.def.name), existing: old }
            } else {
                TableError::ConcurrentUpdate { table: self.def.name.clone() }
            });
        }
        if row.key > self.last_key {
            self.last_key = row.key;
        }
        Ok(())
    }

    /// `MVTable.addRow`: returns the row key.
    pub fn add_row(&mut self, ts: &mut TransactionStore, tx: Tx, mut row: SearchRow) -> TableResult<i64> {
        let savepoint = ts.set_savepoint(tx)?;
        let r = (|| -> TableResult<()> {
            self.primary_add(ts, tx, &mut row)?;
            for index in self.indexes.clone() {
                self.index_add(ts, tx, &index, &row)?;
            }
            Ok(())
        })();
        if let Err(e) = r {
            ts.rollback_to_savepoint(tx, savepoint)?;
            return Err(e);
        }
        Ok(row.key)
    }

    /// `MVTable.removeRow`: indexes in reverse order, the primary index last.
    pub fn remove_row(&mut self, ts: &mut TransactionStore, tx: Tx, row: &SearchRow) -> TableResult<()> {
        let savepoint = ts.set_savepoint(tx)?;
        let r = (|| -> TableResult<()> {
            for index in self.indexes.clone().iter().rev() {
                self.index_remove(ts, tx, index, row)?;
            }
            let map = self.primary_map(ts, tx)?;
            if ts.remove(map, Datum::Long(row.key))?.is_none() {
                return Err(TableError::RowNotFoundWhenDeleting {
                    index: format!("PRIMARY KEY ON {}", self.def.name),
                    key: row.key,
                });
            }
            Ok(())
        })();
        if let Err(e) = r {
            ts.rollback_to_savepoint(tx, savepoint)?;
            return Err(e);
        }
        Ok(())
    }

    /// `MVTable.updateRow`: the new row keeps the old row key; each index is updated in order
    /// (`MVPrimaryIndex.update`, `MVSecondaryIndex.update` = remove + add when the index row changes).
    pub fn update_row(
        &mut self,
        ts: &mut TransactionStore,
        tx: Tx,
        old: &SearchRow,
        mut new: SearchRow,
    ) -> TableResult<()> {
        new.key = old.key;
        let savepoint = ts.set_savepoint(tx)?;
        let r = (|| -> TableResult<()> {
            if let Some(c) = self.main_index_column {
                new.key = new.values.get(c).cloned().flatten().and_then(|v| v.as_i64()).unwrap_or(new.key);
            }
            let map = self.primary_map(ts, tx)?;
            if ts.put(map, Datum::Long(old.key), Self::stored_row(&new))?.is_none() {
                return Err(TableError::RowNotFoundWhenDeleting {
                    index: format!("PRIMARY KEY ON {}", self.def.name),
                    key: old.key,
                });
            }
            if new.key > self.last_key {
                self.last_key = new.key;
            }
            for index in self.indexes.clone() {
                if self.index_key(&index, old) != self.index_key(&index, &new) {
                    self.index_remove(ts, tx, &index, old)?;
                    self.index_add(ts, tx, &index, &new)?;
                }
            }
            Ok(())
        })();
        if let Err(e) = r {
            ts.rollback_to_savepoint(tx, savepoint)?;
            return Err(e);
        }
        Ok(())
    }

    /// The rows the transaction sees, with their keys (`MVPrimaryIndex.find` over the whole table).
    pub fn rows(&self, ts: &mut TransactionStore, tx: Tx) -> TableResult<Vec<SearchRow>> {
        let map = self.primary_map(ts, tx)?;
        let mut out = Vec::new();
        for (k, v) in ts.entries(map, None, None, false)? {
            if let (Datum::Long(key), Datum::Row(row)) = (k, v) {
                let mut row = Arc::unwrap_or_clone(row);
                row.key = key;
                out.push(row);
            }
        }
        Ok(out)
    }

    /// Row keys an index lists for the transaction, in index order.
    pub fn index_row_keys(&self, ts: &mut TransactionStore, tx: Tx, index: usize) -> TableResult<Vec<i64>> {
        let map = ts.open_map_x(tx, self.indexes[index].map)?;
        Ok(ts
            .entries(map, None, None, false)?
            .into_iter()
            .filter_map(|(k, _)| if let Datum::Row(r) = k { Some(r.key) } else { None })
            .collect())
    }

    /// Checks every secondary index against the primary index: one entry per row, with the row's values
    /// (what H2 relies on when it deletes through an index). Returns the names of inconsistent indexes.
    pub fn check_indexes(&self, ts: &mut TransactionStore, tx: Tx) -> TableResult<Vec<String>> {
        let rows = self.rows(ts, tx)?;
        let mut bad = Vec::new();
        for index in &self.indexes {
            let map = ts.open_map_x(tx, index.map)?;
            let describe = |r: &SearchRow| {
                let values: Vec<Value> =
                    index.columns.iter().map(|&c| r.values.get(c).cloned().flatten().unwrap_or(Value::Null)).collect();
                format!("{} {values:?}", r.key)
            };
            let expected: BTreeSet<String> = rows.iter().map(describe).collect();
            let actual: BTreeSet<String> = ts
                .entries(map, None, None, false)?
                .into_iter()
                .filter_map(|(k, _)| if let Datum::Row(r) = k { Some(describe(&r)) } else { None })
                .collect();
            if expected != actual {
                bad.push(index.def.name.clone());
            }
        }
        Ok(bad)
    }
}
