//! `org.h2.mvstore.db.Store` and `org.h2.mvstore.tx.TransactionStore` as they lay out an H2 SQL database in
//! MVStore maps:
//!
//! - `_`: the type registry, `Integer.toHexString(dataType.hashCode())` → `MetaType`-serialized data type;
//! - `table.<id>`: a table's rows, row key (`LongDataType`) → `VersionedValue<Row>`;
//! - `index.<id>`: a secondary index, index row (`RowDataType`) → `VersionedValue<NULL>`;
//! - `table.0`: the `SYS` table (`ID`, `HEAD`, `TYPE`, `SQL`), the DDL of every schema object;
//! - `openTransactions`, `undoLog.<n>`: transaction bookkeeping; `lobMap`, `lobRef`, `lobData`, `tempLobMap`: LOBs.
//!
//! This module reads committed state; the SQL engine itself (parser, planner, constraint checks, transactions)
//! is not part of this port yet.

pub mod ddl;
pub mod table;

use std::collections::BTreeMap;
use std::path::Path;

use crate::mv_error;
use crate::mvstore::error::{ERROR_UNKNOWN_DATA_TYPE, Result};
use crate::mvstore::{DataType, Datum, MapId, MvStore, StoreConfig};
use crate::value::{SearchRow, Value};

/// `TransactionStore.TYPE_REGISTRY_NAME`.
pub const TYPE_REGISTRY_NAME: &str = "_";

/// A row of the `SYS` table (`org.h2.engine.MetaRecord`).
#[derive(Clone, Debug, PartialEq)]
pub struct MetaRecord {
    pub id: i32,
    pub head: i32,
    /// `DbObject` type: 0 table or view, 1 index, 2 user, 3 sequence, 4 trigger, 5 constraint, 6 setting,
    /// 7 role, 8 right, 9 aggregate, 10 schema, 11 synonym, 12 comment, 13 domain, 14 function alias.
    pub object_type: i32,
    pub sql: String,
}

pub struct Database {
    store: MvStore,
    registry: BTreeMap<String, DataType>,
}

impl Database {
    /// Opens `<name>.mv.db` (the path of the file itself).
    pub fn open(path: impl AsRef<Path>, config: StoreConfig) -> Result<Self> {
        let mut store = MvStore::open_with(path, config)?;
        let mut registry = BTreeMap::new();
        if store.map_id(TYPE_REGISTRY_NAME)?.is_some() {
            let id = store.open_map(TYPE_REGISTRY_NAME, DataType::String, DataType::Meta)?;
            for (k, v) in store.entries(id)? {
                if let (Datum::Str(k), Datum::Type(t)) = (k, v) {
                    registry.insert(k, t);
                }
            }
        }
        Ok(Database { store, registry })
    }

    pub fn store(&self) -> &MvStore {
        &self.store
    }

    pub fn store_mut(&mut self) -> &mut MvStore {
        &mut self.store
    }

    pub fn into_store(self) -> MvStore {
        self.store
    }

    /// The type registry (`_` map).
    pub fn registry(&self) -> &BTreeMap<String, DataType> {
        &self.registry
    }

    /// `TxMapBuilder.create`: opens a transactional map with the key and value types its `key` / `val`
    /// configuration names in the registry.
    pub fn open_tx_map(&mut self, name: &str) -> Result<Option<MapId>> {
        let Some(id) = self.store.map_id(name)? else { return Ok(None) };
        let config = self.store.map_config(id)?.unwrap_or_default();
        let lookup = |key: &str| -> Result<Option<DataType>> {
            match config.get(key) {
                None => Ok(None),
                Some(hash) => self.registry.get(hash).cloned().map(Some).ok_or_else(|| {
                    mv_error!(ERROR_UNKNOWN_DATA_TYPE, "Data type with hash {0} can not be found", hash)
                }),
            }
        };
        // without a registered type, TransactionStore uses its default ValueDataType
        let key_type = lookup("key")?.unwrap_or(DataType::Value);
        let value_type = lookup("val")?.unwrap_or(DataType::VersionedValue(Box::new(DataType::Value)));
        Ok(Some(self.store.open_map(name, key_type, value_type)?))
    }

    /// The committed entries of a transactional map: a value written by a transaction that is still open counts
    /// with its committed value (or not at all), as other sessions see it.
    pub fn committed_entries(&mut self, name: &str) -> Result<Vec<(Datum, Datum)>> {
        let Some(id) = self.open_tx_map(name)? else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        for (k, v) in self.store.entries(id)? {
            let v = match v {
                Datum::Versioned(vv) => {
                    if vv.operation_id == 0 {
                        vv.current.map(std::sync::Arc::unwrap_or_clone)
                    } else {
                        vv.committed.map(std::sync::Arc::unwrap_or_clone)
                    }
                }
                other => Some(other),
            };
            if let Some(v) = v {
                out.push((k, v));
            }
        }
        Ok(out)
    }

    /// The rows of table `id` (`table.<id>`), by row key.
    pub fn table_rows(&mut self, table_id: i32) -> Result<Vec<SearchRow>> {
        let mut rows = Vec::new();
        for (k, v) in self.committed_entries(&format!("table.{table_id}"))? {
            if let (Datum::Long(key), Datum::Row(row)) = (k, v) {
                let mut row = std::sync::Arc::unwrap_or_clone(row);
                row.key = key;
                rows.push(row);
            }
        }
        Ok(rows)
    }

    /// Writes a committed row into `table.<id>` (`MVPrimaryIndex` storage: row key → `VersionedValue<Row>`).
    /// Only the primary map is touched; secondary indexes over changed columns are not maintained here.
    pub fn put_table_row(&mut self, table_id: i32, row: SearchRow) -> Result<()> {
        let name = format!("table.{table_id}");
        let id = self
            .open_tx_map(&name)?
            .ok_or_else(|| mv_error!(crate::mvstore::error::ERROR_INTERNAL, "No map {0}", name))?;
        let key = Datum::Long(row.key);
        let value = Datum::Versioned(crate::mvstore::types::VersionedValue::committed(Datum::Row(
            std::sync::Arc::new(SearchRow { key: 0, ..row }),
        )));
        self.store.put(id, key, value)?;
        Ok(())
    }

    /// The rows of the `SYS` table, ordered by id as `Database.open` reads them.
    pub fn meta_records(&mut self) -> Result<Vec<MetaRecord>> {
        let mut out = Vec::new();
        for row in self.table_rows(0)? {
            let get = |i: usize| row.values.get(i).cloned().flatten().unwrap_or(Value::Null);
            let int = |v: Value| v.as_i64().unwrap_or(0) as i32;
            out.push(MetaRecord {
                id: int(get(0)),
                head: int(get(1)),
                object_type: int(get(2)),
                sql: get(3).as_str().unwrap_or_default().to_string(),
            });
        }
        out.sort_by_key(|r| r.id);
        Ok(out)
    }

    /// Tables defined by `CREATE ... TABLE` statements in `SYS`: (object id, schema, name, column names).
    pub fn tables(&mut self) -> Result<Vec<ddl::TableDef>> {
        let mut out = Vec::new();
        for r in self.meta_records()? {
            if r.object_type == 0 {
                if let Some(t) = ddl::parse_create_table(r.id, &r.sql) {
                    out.push(t);
                }
            }
        }
        Ok(out)
    }

    /// The rows of a table by its unquoted name (`PUBLIC` schema).
    pub fn rows_of(&mut self, table: &str) -> Result<Option<(ddl::TableDef, Vec<SearchRow>)>> {
        let Some(t) = self.tables()?.into_iter().find(|t| t.name == table) else { return Ok(None) };
        let rows = self.table_rows(t.id)?;
        Ok(Some((t, rows)))
    }

    /// `StreamStore.get(id)`: the bytes a stream id describes; blocks live in `lobData` (block key → bytes).
    pub fn read_stream(&mut self, id: &[u8]) -> Result<Vec<u8>> {
        let data_map = self.open_tx_map("lobData")?;
        let mut out = Vec::new();
        self.read_stream_into(data_map, id, &mut out)?;
        Ok(out)
    }

    fn read_stream_into(&mut self, data_map: Option<MapId>, id: &[u8], out: &mut Vec<u8>) -> Result<()> {
        read_stream_into(&self.store, data_map, id, out)
    }

    /// The bytes of a LOB (`LobStorageMap.getInputStream`): inline, or through `lobMap` and the stream store.
    pub fn read_lob(&mut self, data: &crate::value::LobData) -> Result<Vec<u8>> {
        match data {
            crate::value::LobData::Small(b) => Ok(b.clone()),
            crate::value::LobData::Database { lob_id, .. } => {
                let map = self.open_tx_map("lobMap")?.ok_or_else(|| {
                    mv_error!(crate::mvstore::error::ERROR_BLOCK_NOT_FOUND, "Lob {0} not found", lob_id)
                })?;
                match self.store.get(map, &Datum::Long(*lob_id))? {
                    Some(Datum::BlobMeta(meta)) => self.read_stream(&meta.stream_store_id),
                    _ => Err(mv_error!(crate::mvstore::error::ERROR_BLOCK_NOT_FOUND, "Lob {0} not found", lob_id)),
                }
            }
        }
    }

    /// `Value.getString()`, LOBs included (CLOB text is UTF-8, BLOB bytes are shown in hex).
    pub fn value_string(&mut self, v: &Value) -> Result<Option<String>> {
        Ok(match v {
            Value::Clob { data, .. } => Some(String::from_utf8_lossy(&self.read_lob(data)?).into_owned()),
            Value::Blob { data, .. } => Some(crate::util::jstring::from_utf8(&self.read_lob(data)?)),
            other => other.get_string(),
        })
    }

    pub fn close(self) -> Result<()> {
        self.store.close()
    }
}

/// `StreamStore.get(id)` over `store`: blocks live in `data_map` (`lobData`, block key → bytes).
pub fn read_stream_into(store: &MvStore, data_map: Option<MapId>, id: &[u8], out: &mut Vec<u8>) -> Result<()> {
    use crate::mvstore::data_utils::ByteReader;
    let mut r = ByteReader::new(id);
    let block = |store: &MvStore, key: i64| -> Result<Vec<u8>> {
        let map = data_map
            .ok_or_else(|| mv_error!(crate::mvstore::error::ERROR_BLOCK_NOT_FOUND, "Block {0} not found", key))?;
        match store.get(map, &Datum::Long(key))? {
            Some(Datum::Bytes(b)) => Ok(b),
            _ => Err(mv_error!(crate::mvstore::error::ERROR_BLOCK_NOT_FOUND, "Block {0} not found", key)),
        }
    };
    while r.remaining() > 0 {
        match r.get()? {
            0 => {
                // in-place: 0, len (int), data
                let len = r.read_var_int()?;
                out.extend_from_slice(r.get_bytes(len.max(0) as usize)?);
            }
            1 => {
                // block: 1, len (int), block key (long)
                r.read_var_int()?;
                let k = r.read_var_long()?;
                out.extend_from_slice(&block(store, k)?);
            }
            2 => {
                // indirect: 2, total len (long), block key (long) of another id
                r.read_var_long()?;
                let k = r.read_var_long()?;
                let inner = block(store, k)?;
                read_stream_into(store, data_map, &inner, out)?;
            }
            _ => {
                return Err(crate::mvstore::MvStoreError::illegal_argument(
                    "Unsupported id {0}",
                    &[&format!("{id:?}")],
                ));
            }
        }
    }
    Ok(())
}
