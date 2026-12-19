//! `org.h2.mvstore.tx`: `TransactionStore`, `Transaction`, `TransactionMap` and their decision makers
//! (`TxDecisionMaker` and its put-if-absent / lock variants, `CommitDecisionMaker`, `RollbackDecisionMaker`),
//! over the copy-on-write maps of [`MvStore`].
//!
//! Layout on disk, as H2 keeps it:
//! - `undoLog.<txId>`: undo log of an open transaction, operation id (`txId << 40 | logId`) → [`UndoRecord`];
//!   a record under log id `2^40 - 1` with map id -1 is the commit marker (the transaction is committed, its
//!   entries are still being rewritten as committed);
//! - data maps: key → [`VersionedValue`]: committed (`operation_id == 0`) or written by the open transaction
//!   `operation_id` names, carrying the value it replaced as the committed value;
//! - `openTransactions`: prepared / named transactions (`ObjectDataType`; not ported, must be empty).
//!
//! Differences from H2, by construction of this port: one thread drives the store, so a write that meets an
//! entry of another open transaction fails at once with `ERROR_TRANSACTION_LOCKED` where H2 would wait up to the
//! lock timeout for the other transaction to end; and the store has no background writer of its own, so it is
//! committed when a transaction with changes ends ([`TransactionStore::auto_commit`], H2's behaviour with
//! `autoCommitDelay == 0`), or, with `auto_commit` off, by a caller that ticks `MvStore::write_in_background` as
//! H2's writer thread does. `MVStore.TxCounter` (version usage) is not ported.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::MapId;
use super::error::{
    ERROR_CLOSED, ERROR_INTERNAL, ERROR_TOO_MANY_OPEN_TRANSACTIONS, ERROR_TRANSACTION_CORRUPT,
    ERROR_TRANSACTION_ILLEGAL_STATE, ERROR_TRANSACTION_LOCKED, ERROR_TRANSACTION_TOO_BIG, ERROR_TRANSACTIONS_DEADLOCK,
    ERROR_UNKNOWN_DATA_TYPE, MvStoreError, Result,
};
use super::store::{MapRoot, MvStore};
use super::types::{DataType, Datum, JavaObject, RecordTypes, UndoRecord, VersionedValue};
use crate::mv_error;

pub const STATUS_CLOSED: i32 = 0;
pub const STATUS_OPEN: i32 = 1;
pub const STATUS_PREPARED: i32 = 2;
pub const STATUS_COMMITTED: i32 = 3;
const STATUS_ROLLING_BACK: i32 = 4;
const STATUS_ROLLED_BACK: i32 = 5;
const STATUS_NAMES: [&str; 6] = ["CLOSED", "OPEN", "PREPARED", "COMMITTED", "ROLLING_BACK", "ROLLED_BACK"];

/// `Transaction.LOG_ID_BITS`.
pub const LOG_ID_BITS: u32 = 40;
const LOG_ID_LIMIT: i64 = 1 << LOG_ID_BITS;
/// `TransactionStore.LOG_ID_MASK`.
const LOG_ID_MASK: i64 = (1 << LOG_ID_BITS) - 1;
/// `TransactionStore.MAX_OPEN_TRANSACTIONS`.
pub const MAX_OPEN_TRANSACTIONS: i32 = 65535;

pub const TYPE_REGISTRY_NAME: &str = "_";
pub const UNDO_LOG_NAME_PREFIX: &str = "undoLog";
const UNDO_LOG_COMMITTED: char = '-';
const UNDO_LOG_OPEN: char = '.';
pub const OPEN_TRANSACTIONS_NAME: &str = "openTransactions";

/// `org.h2.engine.IsolationLevel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum IsolationLevel {
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    Snapshot,
    Serializable,
}

impl IsolationLevel {
    pub fn allow_non_repeatable_read(self) -> bool {
        self < IsolationLevel::RepeatableRead
    }
}

/// `TransactionStore.getOperationId`.
pub fn get_operation_id(transaction_id: i32, log_id: i64) -> Result<i64> {
    if !(transaction_id >= 0 && (transaction_id as i64) < (1i64 << (64 - LOG_ID_BITS))) {
        return Err(MvStoreError::illegal_argument("Transaction id out of range: {0}", &[&transaction_id]));
    }
    if !(0..=LOG_ID_MASK).contains(&log_id) {
        return Err(MvStoreError::illegal_argument("Transaction log id out of range: {0}", &[&log_id]));
    }
    Ok(((transaction_id as i64) << LOG_ID_BITS) | log_id)
}

/// `TransactionStore.getTransactionId`.
pub fn get_transaction_id(operation_id: i64) -> i32 {
    ((operation_id as u64) >> LOG_ID_BITS) as i32
}

/// `TransactionStore.getLogId`.
pub fn get_log_id(operation_id: i64) -> i64 {
    operation_id & LOG_ID_MASK
}

fn undo_log_name(transaction_id: i32) -> String {
    if transaction_id > 0 {
        format!("{UNDO_LOG_NAME_PREFIX}{UNDO_LOG_OPEN}{transaction_id}")
    } else {
        format!("{UNDO_LOG_NAME_PREFIX}{UNDO_LOG_OPEN}")
    }
}

/// The set of logically committed transactions (`committingTransactions`); identity tells versions apart.
pub type Committing = Arc<BTreeSet<i32>>;

/// `org.h2.mvstore.tx.Snapshot`: a map root and the committing transactions at the same moment.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub root: MapRoot,
    pub committing: Committing,
}

impl Snapshot {
    pub fn same(&self, other: &Snapshot) -> bool {
        self.root.same(&other.root) && Arc::ptr_eq(&self.committing, &other.committing)
    }
}

/// A transaction handle (`Transaction`): the slot id and the sequence number, which is never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tx {
    pub id: i32,
    pub sequence_num: i64,
}

/// A transactional map handle (`TransactionMap`): a map seen through a transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TxMap {
    pub tx: Tx,
    pub map: MapId,
}

/// A statement's start as `markStatementStart` took it ([`TransactionStore::export_statement_start`]).
#[derive(Clone, Debug)]
pub struct StatementStart {
    maps: Vec<(MapId, Option<Snapshot>, Option<Snapshot>)>,
    undo_log_roots: Option<Vec<MapRoot>>,
}

/// `TransactionMap`'s per-transaction state.
#[derive(Clone, Debug, Default)]
struct TxMapState {
    snapshot: Option<Snapshot>,
    statement_snapshot: Option<Snapshot>,
    has_changes: bool,
}

/// `Transaction`'s state.
#[derive(Clone, Debug)]
struct Transaction {
    id: i32,
    sequence_num: i64,
    status: i32,
    /// Bits 40-0 of `statusAndLogId`: the log id of the next undo record (bit 40 is the overflow bit).
    log_id: i64,
    has_rollback: bool,
    /// How many times the transaction rolled back to a savepoint: a waiter parked on it (see [`LockConflict`])
    /// looks again when this moves.
    rollbacks: u64,
    name: Option<String>,
    was_stored: bool,
    timeout_millis: i32,
    owner_id: i32,
    isolation_level: IsolationLevel,
    maps: HashMap<i32, TxMapState>,
    /// Undo log roots of open transactions at statement start (READ_COMMITTED), for `sizeAsLong`.
    undo_log_roots: Option<Vec<MapRoot>>,
}

/// `MVMap.Decision`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Abort,
    Remove,
    Put,
    Repeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DmKind {
    /// `TxDecisionMaker`
    Set,
    /// `TxDecisionMaker.PutIfAbsentDecisionMaker`
    PutIfAbsent,
    /// `TxDecisionMaker.LockDecisionMaker`
    Lock,
    /// `TxDecisionMaker.RepeatableReadLockDecisionMaker`
    RepeatableReadLock,
}

/// `TxDecisionMaker` state for one `TransactionMap.set` call.
struct DecisionMaker {
    kind: DmKind,
    map_id: i32,
    key: Datum,
    value: Option<Datum>,
    undo_key: i64,
    last_operation_id: i64,
    blocking: Option<i32>,
    decision: Option<Decision>,
    last_value: Option<Datum>,
}

/// The result of one round of `TransactionMap.set`.
enum SetOutcome {
    Done(Option<Datum>),
    /// The entry is held by `blocker`, `result` is what the map held.
    Blocked {
        blocker: Tx,
        result: Option<Datum>,
    },
}

/// A write of `waiter` that met an entry held by the open transaction `blocker` in a store driven by one thread,
/// which fails at once with `ERROR_TRANSACTION_LOCKED` ([`TransactionStore::take_conflict`]): what
/// `Transaction.waitFor` would wait for. A caller serving several sessions on one thread (h2-rs's TCP server) parks
/// the failed statement with [`TransactionStore::begin_wait`] and re-runs it once [`TransactionStore::wait_over`]
/// says the blocker moved.
#[derive(Clone, Debug)]
pub struct LockConflict {
    pub waiter: Tx,
    pub blocker: Tx,
    pub map_name: String,
    pub key: Datum,
    /// The blocker's savepoint rollbacks when the conflict happened.
    blocker_rollbacks: u64,
    /// The wait the statement asked for (`FOR UPDATE WAIT n`): positive milliseconds, or `-1` for the
    /// transaction's lock timeout.
    pub timeout_millis: i32,
}

/// What a waiting transaction waits for.
#[derive(Clone, Debug)]
struct Blocking {
    blocker: Tx,
    map_name: String,
    key: String,
}

pub struct TransactionStore {
    store: MvStore,
    timeout_millis: i32,
    /// The default key / value data type (`ValueDataType` in H2's SQL `Store`).
    data_type: DataType,
    registry_map: MapId,
    registry: BTreeMap<String, DataType>,
    prepared_transactions: MapId,
    undo_logs: HashMap<i32, MapId>,
    record_types: RecordTypes,
    open_transactions: BTreeSet<i32>,
    open_version: i64,
    committing: Committing,
    transactions: HashMap<i32, Transaction>,
    /// `Transaction.blockingTransaction` / `blockingMapName` / `blockingKey` of the transactions that wait for
    /// another one, by transaction id.
    blocking: HashMap<i32, Blocking>,
    /// The last write that failed on another transaction's entry ([`LockConflict`]).
    conflict: Option<LockConflict>,
    init: bool,
    max_transaction_id: i32,
    /// Commit the MVStore when a transaction with changes ends (H2 with `autoCommitDelay == 0`). Off when a
    /// background writer commits it (`autoCommitDelay > 0`, see `MvStore::write_in_background`); the store is then
    /// committed at transaction end only when its unsaved memory passed 3/4 of `autoCommitMemory`.
    pub auto_commit: bool,
}

fn status_name(status: i32) -> &'static str {
    STATUS_NAMES.get(status as usize).copied().unwrap_or("?")
}

fn vv(d: &Datum) -> Result<&VersionedValue> {
    match d {
        Datum::Versioned(v) => Ok(v),
        other => Err(mv_error!(ERROR_INTERNAL, "Not a versioned value: {0}", format!("{other:?}"))),
    }
}

/// A key of the prepared-transactions map: the transaction id as an `Integer`.
fn prepared_key(transaction_id: i32) -> Datum {
    Datum::Object(JavaObject::Integer(transaction_id))
}

/// `StringUtils.parseUInt31(s, start, end)`.
fn parse_uint31(s: &str) -> Result<i32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(MvStoreError::illegal_argument("{0}", &[&s]));
    }
    s.parse::<i32>().map_err(|_| MvStoreError::illegal_argument("{0}", &[&s]))
}

impl TransactionStore {
    /// `new TransactionStore(store, metaType, dataType, timeoutMillis)`: opens the type registry and the
    /// prepared-transactions map. Call [`TransactionStore::init`] before beginning transactions.
    pub fn new(mut store: MvStore, data_type: DataType, timeout_millis: i32) -> Result<Self> {
        let registry_map = store.open_map(TYPE_REGISTRY_NAME, DataType::String, DataType::Meta)?;
        let mut registry = BTreeMap::new();
        for (k, v) in store.entries(registry_map)? {
            if let (Datum::Str(k), Datum::Type(t)) = (k, v) {
                registry.insert(k, t);
            }
        }
        // ObjectDataType keys (Integer) and values (Object[] { Integer status, String name }) as in H2
        let prepared_transactions = store.open_map(OPEN_TRANSACTIONS_NAME, DataType::Object, DataType::Object)?;
        Ok(TransactionStore {
            store,
            timeout_millis,
            data_type,
            registry_map,
            registry,
            prepared_transactions,
            undo_logs: HashMap::new(),
            record_types: RecordTypes::default(),
            open_transactions: BTreeSet::new(),
            open_version: 0,
            committing: Arc::new(BTreeSet::new()),
            transactions: HashMap::new(),
            blocking: HashMap::new(),
            conflict: None,
            init: false,
            max_transaction_id: MAX_OPEN_TRANSACTIONS,
            auto_commit: true,
        })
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

    /// `TransactionStore.close()`: commits the store (the caller closes it).
    pub fn close(mut self) -> Result<MvStore> {
        self.store.commit()?;
        Ok(self.store)
    }

    /// `Store.close(-1)`'s copy: commits, then copies every map into the empty `target` store
    /// (`MVStoreTool.compact(MVStore, MVStore)`). The caller closes both stores.
    pub fn compact_into(&mut self, target: &mut MvStore) -> Result<()> {
        self.store.commit()?;
        let mut types = HashMap::new();
        for name in self.store.map_names()? {
            let Some(id) = self.store.map_id(&name)? else { continue };
            let t = match self.store.open_map_types(id) {
                Some(t) => t,
                None => self.configured_types(id)?,
            };
            types.insert(name, t);
        }
        self.store.copy_compacted_into(target, &types)
    }

    /// `setMaxTransactionId`.
    pub fn set_max_transaction_id(&mut self, max: i32) -> Result<()> {
        if max > MAX_OPEN_TRANSACTIONS {
            return Err(MvStoreError::illegal_argument("Concurrent transactions limit is too high: {0}", &[&max]));
        }
        self.max_transaction_id = max;
        Ok(())
    }

    // ------------------------------------------------------------------------------------------------------
    // maps and types

    /// `TxMapBuilder.registerDataType`: `typeRegistry.putIfAbsent(key, dataType)`.
    fn register_data_type(&mut self, t: &DataType) -> Result<String> {
        let key = match t.registration_key() {
            Some(k) => k,
            None => self.identity_registration_key(t).ok_or_else(|| {
                mv_error!(ERROR_UNKNOWN_DATA_TYPE, "Data type {0} has an identity hash code", format!("{t:?}"))
            })?,
        };
        if !self.registry.contains_key(&key) {
            if !self.store.is_read_only() {
                self.store.put(self.registry_map, Datum::Str(key.clone()), Datum::Type(t.clone()))?;
            }
            self.registry.insert(key.clone(), t.clone());
        }
        Ok(key)
    }

    /// The key of a type whose hash code is a Java identity hash (`NullValueDataType.INSTANCE` and types built
    /// on it): within one JVM run H2 registers it under one key, so the key already registered for an equal type
    /// is reused; a store without one takes the identity hash H2 used when it created the LOB maps of a new
    /// database (`0x489115ef`, as one JVM run would keep using one value).
    fn identity_registration_key(&self, t: &DataType) -> Option<String> {
        if let Some((k, _)) = self.registry.iter().find(|(_, v)| *v == t) {
            return Some(k.clone());
        }
        let null_identity = self
            .registry
            .iter()
            .find(|(_, v)| **v == DataType::NullValue)
            .and_then(|(k, _)| u32::from_str_radix(k, 16).ok())
            .map(|h| h as i32)
            .unwrap_or_else(|| FIXED_NULL_IDENTITY.with(|c| c.get()).unwrap_or(0x489115ef_u32 as i32));
        match t {
            DataType::NullValue => Some(crate::util::jstring::to_hex_string(null_identity)),
            DataType::VersionedValue(inner) if **inner == DataType::NullValue => {
                Some(crate::util::jstring::to_hex_string(
                    crate::util::jstring::hash_code("org.h2.mvstore.tx.VersionedValueType") ^ null_identity,
                ))
            }
            _ => None,
        }
    }

    fn lookup_type(&self, key: &str) -> Result<DataType> {
        self.registry
            .get(key)
            .cloned()
            .ok_or_else(|| mv_error!(ERROR_UNKNOWN_DATA_TYPE, "Data type with hash {0} can not be found", key))
    }

    /// The key and value types an existing transactional map was created with (`TxMapBuilder.create` reading
    /// `key` / `val` from its configuration), defaulting as H2 does.
    fn configured_types(&self, id: i32) -> Result<(DataType, DataType)> {
        let config = self.store.map_config(id)?.unwrap_or_default();
        // an R-tree map of `MVSpatialIndex` (opened by its builder, so without `key` / `val`)
        if config.get("type").map(String::as_str) == Some("rtree") && !config.contains_key("key") {
            return Ok((
                DataType::Spatial(super::rtree::SpatialDataType::new(2)?),
                DataType::VersionedValue(Box::new(DataType::NullValue)),
            ));
        }
        let key_type = match config.get("key") {
            Some(k) => self.lookup_type(k)?,
            None => self.data_type.clone(),
        };
        let value_type = match config.get("val") {
            Some(k) => self.lookup_type(k)?,
            None => DataType::VersionedValue(Box::new(self.data_type.clone())),
        };
        Ok((key_type, value_type))
    }

    /// `TransactionStore.openVersionedMap(name, keyType, valueType)`: a map of versioned values, created when
    /// missing with its types registered in `_` and named in its configuration.
    pub fn open_versioned_map(
        &mut self,
        name: &str,
        key_type: Option<DataType>,
        value_type: Option<DataType>,
    ) -> Result<MapId> {
        let value_type = value_type.map(|v| DataType::VersionedValue(Box::new(v)));
        if let Some(id) = self.store.map_id(name)? {
            let (ck, cv) = self.configured_types(id)?;
            let key_type = key_type.unwrap_or(ck);
            let value_type = value_type.unwrap_or(cv);
            let map = self.store.open_map(name, key_type.clone(), value_type.clone())?;
            self.record_types.set(id, key_type, value_type);
            return Ok(map);
        }
        let key_type = key_type.unwrap_or_else(|| self.data_type.clone());
        let value_type = value_type.unwrap_or_else(|| DataType::VersionedValue(Box::new(self.data_type.clone())));
        let kk = self.register_data_type(&key_type)?;
        let vk = self.register_data_type(&value_type)?;
        let map = self.store.open_map_with_config(
            name,
            key_type.clone(),
            value_type.clone(),
            &[("key", &kk), ("val", &vk)],
        )?;
        self.record_types.set(map.0, key_type, value_type);
        Ok(map)
    }

    /// `MVSpatialIndex`'s map: `index.<id>` opened through `MVRTreeMap.Builder` (two dimensions, values of
    /// `VersionedValueType(NullValueDataType)`), which writes no `key` / `val` entries in the configuration.
    pub fn open_spatial_map(&mut self, name: &str) -> Result<MapId> {
        let key_type = DataType::Spatial(super::rtree::SpatialDataType::new(2)?);
        let value_type = DataType::VersionedValue(Box::new(DataType::NullValue));
        let map = self.store.open_rtree_map(name, 2, value_type.clone())?;
        self.record_types.set(map.0, key_type, value_type);
        Ok(map)
    }

    /// The keys of an R-tree map a transaction sees, in tree order: `MVSpatialIndex.SpatialKeyIterator` over
    /// `keyIterator(null)` (all keys) or `findIntersectingKeys(test)`, each key kept when `TransactionMap.containsKey`.
    pub fn spatial_keys(&self, m: TxMap, test: Option<&super::rtree::SpatialKey>) -> Result<Vec<super::rtree::SpatialKey>> {
        let mut all = Vec::new();
        match test {
            Some(t) => {
                for k in self.store.rtree_find_intersecting_keys(m.map, t)? {
                    all.push(k?);
                }
            }
            None => {
                for e in self.store.cursor(m.map, None)? {
                    if let (Datum::Spatial(k), _) = e? {
                        all.push(k);
                    }
                }
            }
        }
        let mut out = Vec::new();
        for k in all {
            if self.contains_key(m, &Datum::Spatial(k.clone()))? {
                out.push(k);
            }
        }
        Ok(out)
    }

    /// `MVRTreeMap.getRootPage()`'s keys (`MVSpatialIndex.getEstimatedBounds`).
    pub fn spatial_root_keys(&self, m: TxMap) -> Result<Vec<super::rtree::SpatialKey>> {
        self.store.rtree_root_keys(m.map)
    }

    /// `TransactionStore.openMap(name, keyType, valueType)`: a plain (not versioned) map whose types are
    /// registered in `_` and named in its configuration (`TxMapBuilder`).
    pub fn open_registered_map(&mut self, name: &str, key_type: DataType, value_type: DataType) -> Result<MapId> {
        if self.store.map_id(name)?.is_some() {
            return self.store.open_map(name, key_type, value_type);
        }
        let kk = self.register_data_type(&key_type)?;
        let vk = self.register_data_type(&value_type)?;
        self.store.open_map_with_config(name, key_type, value_type, &[("key", &kk), ("val", &vk)])
    }

    /// `TransactionStore.openMap(mapId)`: `None` if the map was removed.
    fn open_map_by_id(&mut self, id: i32) -> Result<Option<MapId>> {
        // `store.getMap(mapId)`: a map already open is taken as it is (its types are known from opening it)
        if !self.store.is_map_closed(MapId(id)) && self.record_types.contains(id) {
            return Ok(Some(MapId(id)));
        }
        let Some(name) = self.store.map_name(id)? else { return Ok(None) };
        let (k, v) = self.configured_types(id)?;
        let map = self.store.open_map(&name, k.clone(), v.clone())?;
        self.record_types.set(id, k, v);
        Ok(Some(map))
    }

    /// Makes the types of every transactional map known to undo records (`Record.Type` resolves them through
    /// `transactionStore.getMap(mapId)`, opening maps during initialization).
    fn learn_all_map_types(&mut self) -> Result<()> {
        for name in self.store.map_names()? {
            let Some(id) = self.store.map_id(&name)? else { continue };
            let config = self.store.map_config(id)?.unwrap_or_default();
            if config.contains_key("key") || config.contains_key("val") {
                if let Ok((k, v)) = self.configured_types(id) {
                    self.record_types.set(id, k, v);
                }
            }
        }
        Ok(())
    }

    fn undo_log(&self, transaction_id: i32) -> Result<MapId> {
        self.undo_logs
            .get(&transaction_id)
            .copied()
            .ok_or_else(|| mv_error!(ERROR_INTERNAL, "No undo log for transaction {0}", transaction_id))
    }

    fn open_undo_log(&mut self, name: &str) -> Result<MapId> {
        self.store.open_map(name, DataType::Long, DataType::Record(self.record_types.clone()))
    }

    // ------------------------------------------------------------------------------------------------------
    // lifecycle

    /// `TransactionStore.init()`: registers the transactions whose undo logs survived (open ones to be rolled
    /// back, committed ones to be finished by [`TransactionStore::end_leftover_transactions`]) and drops empty
    /// undo logs.
    pub fn init(&mut self) -> Result<()> {
        if self.init {
            return Ok(());
        }
        self.learn_all_map_types()?;
        for map_name in self.store.map_names()? {
            if !map_name.starts_with(UNDO_LOG_NAME_PREFIX) {
                continue;
            }
            if map_name.len() > UNDO_LOG_NAME_PREFIX.len() {
                let mut committed = map_name[UNDO_LOG_NAME_PREFIX.len()..].starts_with(UNDO_LOG_COMMITTED);
                if self.store.has_data(&map_name)? {
                    let transaction_id = parse_uint31(&map_name[UNDO_LOG_NAME_PREFIX.len() + 1..])?;
                    if !self.open_transactions.contains(&transaction_id) {
                        let (mut status, name) =
                            match self.store.get(self.prepared_transactions, &prepared_key(transaction_id))? {
                                Some(Datum::Object(JavaObject::Array(data))) => match data.as_slice() {
                                    [JavaObject::Integer(status), name] => (
                                        *status,
                                        match name {
                                            JavaObject::String(n) => Some(n.clone()),
                                            _ => None,
                                        },
                                    ),
                                    _ => (STATUS_OPEN, None),
                                },
                                _ => (STATUS_OPEN, None),
                            };
                        let undo_log = self.open_undo_log(&map_name)?;
                        self.undo_logs.insert(transaction_id, undo_log);
                        let mut last_undo_key = self
                            .store
                            .last_key(undo_log)?
                            .and_then(|k| k.as_long())
                            .ok_or_else(|| mv_error!(ERROR_TRANSACTION_CORRUPT, "Empty undo log {0}", map_name))?;
                        let mut log_id = get_log_id(last_undo_key) + 1;
                        if committed {
                            self.store.rename_map(undo_log, &undo_log_name(transaction_id))?;
                            self.mark_undo_log_as_committed(transaction_id)?;
                        } else {
                            committed = log_id > LOG_ID_MASK;
                        }
                        if committed {
                            status = STATUS_COMMITTED;
                            let lower = self.store.lower_key(undo_log, &Datum::Long(last_undo_key))?;
                            log_id = match lower.and_then(|k| k.as_long()) {
                                None => 0,
                                Some(k) => {
                                    last_undo_key = k;
                                    get_log_id(last_undo_key) + 1
                                }
                            };
                        }
                        self.register_transaction(
                            transaction_id,
                            status,
                            name,
                            log_id,
                            self.timeout_millis,
                            0,
                            IsolationLevel::ReadCommitted,
                        )?;
                        continue;
                    }
                }
            }
            if !self.store.is_read_only() {
                if let Some(id) = self.store.map_id(&map_name)? {
                    let map = self.open_undo_log(&map_name)?;
                    debug_assert_eq!(map.0, id);
                    self.store.remove_map(map)?;
                }
            }
        }
        self.init = true;
        Ok(())
    }

    fn mark_undo_log_as_committed(&mut self, transaction_id: i32) -> Result<()> {
        self.add_undo_log_record(transaction_id, LOG_ID_MASK, UndoRecord::commit_marker())?;
        Ok(())
    }

    /// `endLeftoverTransactions`: commits transactions in the committed state, rolls back open ones.
    pub fn end_leftover_transactions(&mut self) -> Result<()> {
        for t in self.open_transactions()? {
            let status = self.status(t)?;
            if status == STATUS_COMMITTED {
                self.commit(t)?;
            } else if status != STATUS_PREPARED {
                self.rollback(t)?;
            }
        }
        Ok(())
    }

    /// `getOpenTransactions`: unclosed transactions, by id.
    pub fn open_transactions(&mut self) -> Result<Vec<Tx>> {
        if !self.init {
            self.init()?;
        }
        let mut list = Vec::new();
        for id in self.open_transactions.iter().copied().filter(|&id| id > 0) {
            if let Some(t) = self.transactions.get(&id) {
                if t.status != STATUS_CLOSED {
                    list.push(Tx { id, sequence_num: t.sequence_num });
                }
            }
        }
        Ok(list)
    }

    /// `begin()`: READ_COMMITTED with the store's lock timeout.
    pub fn begin(&mut self) -> Result<Tx> {
        self.begin_with(self.timeout_millis, 0, IsolationLevel::ReadCommitted)
    }

    /// `begin(listener, timeoutMillis, ownerId, isolationLevel)`.
    pub fn begin_with(&mut self, timeout_millis: i32, owner_id: i32, isolation_level: IsolationLevel) -> Result<Tx> {
        self.register_transaction(0, STATUS_OPEN, None, 0, timeout_millis, owner_id, isolation_level)
    }

    #[allow(clippy::too_many_arguments)]
    fn register_transaction(
        &mut self,
        tx_id: i32,
        status: i32,
        name: Option<String>,
        log_id: i64,
        timeout_millis: i32,
        owner_id: i32,
        isolation_level: IsolationLevel,
    ) -> Result<Tx> {
        let transaction_id = if tx_id == 0 {
            let mut id = 1;
            while self.open_transactions.contains(&id) {
                id += 1;
            }
            id
        } else {
            tx_id
        };
        if transaction_id > self.max_transaction_id {
            return Err(mv_error!(
                ERROR_TOO_MANY_OPEN_TRANSACTIONS,
                "There are {0} open transactions",
                transaction_id - 1
            ));
        }
        self.open_transactions.insert(transaction_id);
        self.open_version += 1;
        let sequence_num = self.open_version;
        let timeout_millis = if timeout_millis > 0 { timeout_millis } else { self.timeout_millis };
        self.transactions.insert(
            transaction_id,
            Transaction {
                id: transaction_id,
                sequence_num,
                status,
                log_id,
                has_rollback: false,
                rollbacks: 0,
                name,
                was_stored: false,
                timeout_millis,
                owner_id,
                isolation_level,
                maps: HashMap::new(),
                undo_log_roots: None,
            },
        );
        if !self.undo_logs.contains_key(&transaction_id) {
            let undo_log = self.open_undo_log(&undo_log_name(transaction_id))?;
            self.undo_logs.insert(transaction_id, undo_log);
        }
        Ok(Tx { id: transaction_id, sequence_num })
    }

    fn t(&self, tx: Tx) -> Result<&Transaction> {
        match self.transactions.get(&tx.id) {
            Some(t) if t.sequence_num == tx.sequence_num => Ok(t),
            _ => Err(mv_error!(ERROR_CLOSED, "Transaction {0} is closed", tx.id)),
        }
    }

    fn t_mut(&mut self, tx: Tx) -> Result<&mut Transaction> {
        match self.transactions.get_mut(&tx.id) {
            Some(t) if t.sequence_num == tx.sequence_num => Ok(t),
            _ => Err(mv_error!(ERROR_CLOSED, "Transaction {0} is closed", tx.id)),
        }
    }

    /// `Transaction.getStatus()`; a transaction that ended is `STATUS_CLOSED`.
    pub fn status(&self, tx: Tx) -> Result<i32> {
        Ok(self.t(tx).map(|t| t.status).unwrap_or(STATUS_CLOSED))
    }

    /// `Transaction.hasChanges()`.
    pub fn has_changes(&self, tx: Tx) -> Result<bool> {
        Ok(self.t(tx)?.log_id != 0)
    }

    /// `Transaction.setSavepoint()`.
    pub fn set_savepoint(&self, tx: Tx) -> Result<i64> {
        Ok(self.t(tx)?.log_id)
    }

    pub fn isolation_level(&self, tx: Tx) -> Result<IsolationLevel> {
        Ok(self.t(tx)?.isolation_level)
    }

    pub fn owner_id(&self, tx: Tx) -> Result<i32> {
        Ok(self.t(tx)?.owner_id)
    }

    pub fn name(&self, tx: Tx) -> Result<Option<String>> {
        Ok(self.t(tx)?.name.clone())
    }

    /// `Transaction.toString()`.
    pub fn describe(&self, tx: Tx) -> Result<String> {
        let t = self.t(tx)?;
        Ok(format!(
            "{}({}) {}{} {}",
            t.id,
            t.sequence_num,
            status_name(t.status),
            if t.has_rollback { "<" } else { "" },
            t.log_id
        ))
    }

    /// `Transaction.setStatus`: returns (previous status, log id, had rollback).
    fn set_status(&mut self, tx: Tx, status: i32) -> Result<(i32, i64, bool)> {
        let t = self.t_mut(tx)?;
        let current = t.status;
        let valid = match status {
            STATUS_ROLLING_BACK | STATUS_PREPARED => current == STATUS_OPEN,
            STATUS_COMMITTED => current == STATUS_OPEN || current == STATUS_PREPARED || current == STATUS_COMMITTED,
            STATUS_ROLLED_BACK => {
                current == STATUS_OPEN || current == STATUS_PREPARED || current == STATUS_ROLLING_BACK
            }
            STATUS_CLOSED => current == STATUS_COMMITTED || current == STATUS_ROLLED_BACK,
            _ => false,
        };
        if !valid {
            return Err(mv_error!(
                ERROR_TRANSACTION_ILLEGAL_STATE,
                "Transaction was illegally transitioned from {0} to {1}",
                status_name(current),
                status_name(status)
            ));
        }
        let prev = (current, t.log_id, t.has_rollback);
        t.status = status;
        Ok(prev)
    }

    /// `Transaction.prepare()`: the transaction becomes `STATUS_PREPARED` and is stored with its name.
    pub fn prepare(&mut self, tx: Tx) -> Result<()> {
        self.set_status(tx, STATUS_PREPARED)?;
        self.store_transaction(tx)
    }

    /// `Transaction.setName(name)`: a named transaction is stored, so it can be found again after a reopen.
    pub fn set_name(&mut self, tx: Tx, name: Option<&str>) -> Result<()> {
        self.t_mut(tx)?.name = name.map(str::to_string);
        self.store_transaction(tx)
    }

    /// `TransactionStore.storeTransaction(t)`: prepared or named transactions go to `openTransactions`.
    fn store_transaction(&mut self, tx: Tx) -> Result<()> {
        let t = self.t(tx)?;
        if t.status == STATUS_PREPARED || t.name.is_some() {
            let name = t.name.clone().map_or(JavaObject::Null, JavaObject::String);
            let value = Datum::Object(JavaObject::Array(vec![JavaObject::Integer(t.status), name]));
            self.store.put(self.prepared_transactions, prepared_key(tx.id), value)?;
            self.t_mut(tx)?.was_stored = true;
        }
        Ok(())
    }

    /// `Transaction.log(record)`: appends an undo record, returns its key (the operation id).
    fn log(&mut self, tx: Tx, record: UndoRecord) -> Result<i64> {
        let t = self.t_mut(tx)?;
        let log_id = t.log_id;
        t.log_id += 1;
        let status = t.status;
        if log_id >= LOG_ID_LIMIT {
            return Err(mv_error!(ERROR_TRANSACTION_TOO_BIG, "Transaction {0} has too many changes", tx.id));
        }
        if status != STATUS_OPEN {
            return Err(mv_error!(
                ERROR_TRANSACTION_ILLEGAL_STATE,
                "Transaction {0} has status {1}, not OPEN",
                tx.id,
                status_name(status)
            ));
        }
        self.add_undo_log_record(tx.id, log_id, record)
    }

    /// `TransactionStore.addUndoLogRecord`.
    fn add_undo_log_record(&mut self, transaction_id: i32, log_id: i64, record: UndoRecord) -> Result<i64> {
        let undo_log = self.undo_log(transaction_id)?;
        let undo_key = get_operation_id(transaction_id, log_id)?;
        if log_id == 0 && self.store.size_of(undo_log)? != 0 {
            return Err(mv_error!(
                ERROR_TOO_MANY_OPEN_TRANSACTIONS,
                "An old transaction with the same id is still open: {0}",
                transaction_id
            ));
        }
        // MVMap.append (single writer): the same entry as a put
        self.store.put(undo_log, Datum::Long(undo_key), Datum::Record(record))?;
        Ok(undo_key)
    }

    /// `TransactionStore.removeUndoLogRecord`: `trimLast`.
    fn remove_undo_log_record(&mut self, transaction_id: i32) -> Result<()> {
        let undo_log = self.undo_log(transaction_id)?;
        if let Some(k) = self.store.last_key(undo_log)? {
            self.store.remove(undo_log, &k)?;
        }
        Ok(())
    }

    fn mark_transaction_end(&mut self, tx: Tx) -> Result<()> {
        if !self.t(tx)?.isolation_level.allow_non_repeatable_read() {
            self.release_snapshot(tx)?;
        }
        Ok(())
    }

    fn release_snapshot(&mut self, tx: Tx) -> Result<()> {
        let t = self.t_mut(tx)?;
        t.maps.clear();
        t.undo_log_roots = None;
        Ok(())
    }

    /// `Transaction.commit()`.
    pub fn commit(&mut self, tx: Tx) -> Result<()> {
        self.mark_transaction_end(tx)?;
        let (previous_status, log_id, _) = self.set_status(tx, STATUS_COMMITTED)?;
        let has_changes = log_id != 0;
        let r = if has_changes { self.commit_store(tx.id, previous_status == STATUS_COMMITTED) } else { Ok(()) };
        if is_active(previous_status) {
            let e = self.end_transaction(tx, has_changes);
            r?;
            e?;
        } else {
            r?;
        }
        Ok(())
    }

    /// `TransactionStore.commit(t, recovery)`.
    fn commit_store(&mut self, transaction_id: i32, recovery: bool) -> Result<()> {
        if self.store.is_closed() {
            return Ok(());
        }
        let undo_log = self.undo_log(transaction_id)?;
        let entries = if recovery {
            self.remove_undo_log_record(transaction_id)?;
            self.store.entries(undo_log)?
        } else {
            let entries = self.store.entries(undo_log)?;
            self.mark_undo_log_as_committed(transaction_id)?;
            entries
        };
        self.flip_committing(transaction_id, true);
        let result = (|| -> Result<()> {
            for (undo_key, op) in entries {
                let (Datum::Long(undo_key), Datum::Record(op)) = (undo_key, op) else { continue };
                if op.map_id < 0 {
                    continue;
                }
                let Some(map) = self.open_map_by_id(op.map_id)? else { continue };
                let key = *op.key.clone().expect("record key");
                // CommitDecisionMaker
                let existing = self.existing_at(map, &key)?;
                match existing {
                    Some(Datum::Versioned(v)) if v.operation_id == undo_key => match v.current {
                        None => {
                            self.store.remove(map, &key)?;
                        }
                        Some(c) => {
                            self.store.put(
                                map,
                                key,
                                Datum::Versioned(VersionedValue { operation_id: 0, current: Some(c), committed: None }),
                            )?;
                        }
                    },
                    _ => {}
                }
            }
            Ok(())
        })();
        let cleared = self.store.clear(undo_log);
        self.flip_committing(transaction_id, false);
        result?;
        cleared
    }

    fn flip_committing(&mut self, transaction_id: i32, flag: bool) {
        let mut clone = (*self.committing).clone();
        if flag {
            clone.insert(transaction_id);
        } else {
            clone.remove(&transaction_id);
        }
        self.committing = Arc::new(clone);
    }

    /// `TransactionStore.endTransaction(t, hasChanges)`.
    fn end_transaction(&mut self, tx: Tx, has_changes: bool) -> Result<()> {
        // Transaction.closeIt
        let was_stored = self.t(tx)?.was_stored;
        self.set_status(tx, STATUS_CLOSED)?;
        self.transactions.remove(&tx.id);
        self.blocking.remove(&tx.id);
        self.open_transactions.remove(&tx.id);
        if has_changes {
            if was_stored {
                self.store.remove(self.prepared_transactions, &prepared_key(tx.id))?;
            }
            if !self.store.is_read_only() {
                if was_stored || self.auto_commit {
                    self.store.commit()?;
                } else if self.is_undo_empty()? {
                    // a background writer commits the store (autoCommitDelay > 0); to avoid having to store the
                    // transaction log, if there is no open transaction and there have been many changes, store them
                    // now (at 3/4 capacity)
                    let unsaved = self.store.unsaved_memory();
                    let max = self.store.auto_commit_memory();
                    if unsaved * 4 > max * 3 {
                        self.store.commit()?;
                    }
                }
            }
        }
        Ok(())
    }

    /// `TransactionStore.isUndoEmpty()`: no open transaction has an undo record.
    fn is_undo_empty(&self) -> Result<bool> {
        for id in &self.open_transactions {
            if let Some(log) = self.undo_logs.get(id) {
                if self.store.size_of(*log)? > 0 {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// `Transaction.rollbackToSavepoint(savepointId)`.
    pub fn rollback_to_savepoint(&mut self, tx: Tx, savepoint_id: i64) -> Result<()> {
        let (_, log_id, _) = self.set_status(tx, STATUS_ROLLING_BACK)?;
        let r = self.rollback_to(tx, log_id, savepoint_id);
        let t = self.t_mut(tx)?;
        if t.status == STATUS_ROLLING_BACK && t.log_id == log_id {
            t.status = STATUS_OPEN;
            t.log_id = savepoint_id;
            t.has_rollback = true;
            t.rollbacks += 1;
            r
        } else {
            r?;
            Err(mv_error!(
                ERROR_TRANSACTION_ILLEGAL_STATE,
                "Transaction {0} concurrently modified while rollback to savepoint was in progress",
                tx.id
            ))
        }
    }

    /// `Transaction.rollback()`.
    pub fn rollback(&mut self, tx: Tx) -> Result<()> {
        self.mark_transaction_end(tx)?;
        let (status, log_id, _) = self.set_status(tx, STATUS_ROLLED_BACK)?;
        let r = if log_id > 0 { self.rollback_to(tx, log_id, 0) } else { Ok(()) };
        if is_active(status) {
            let e = self.end_transaction(tx, true);
            r?;
            e
        } else {
            r
        }
    }

    /// `TransactionStore.rollbackTo(t, maxLogId, toLogId)` with `RollbackDecisionMaker`.
    fn rollback_to(&mut self, tx: Tx, max_log_id: i64, to_log_id: i64) -> Result<()> {
        let transaction_id = tx.id;
        let undo_log = self.undo_log(transaction_id)?;
        let mut log_id = max_log_id - 1;
        while log_id >= to_log_id {
            let undo_key = Datum::Long(get_operation_id(transaction_id, log_id)?);
            if let Some(Datum::Record(rec)) = self.store.get(undo_log, &undo_key)? {
                let restore = match &rec.old_value {
                    None => true,
                    Some(v) => {
                        let op = vv(v)?.operation_id;
                        op == 0 || (get_transaction_id(op) == transaction_id && get_log_id(op) < to_log_id)
                    }
                };
                if restore && rec.map_id >= 0 {
                    if let Some(map) = self.open_map_by_id(rec.map_id)? {
                        let key = *rec.key.clone().expect("record key");
                        // MVMap.operate(key, valueToRestore, DecisionMaker.DEFAULT)
                        match rec.old_value {
                            None => {
                                self.store.remove(map, &key)?;
                            }
                            Some(v) => {
                                self.store.put(map, key, *v)?;
                            }
                        }
                    }
                }
                self.store.remove(undo_log, &undo_key)?;
            }
            log_id -= 1;
        }
        Ok(())
    }

    /// `Transaction.getChanges(savepointId)`: (map name, key, value before the change), latest first.
    pub fn changes(&mut self, tx: Tx, savepoint_id: i64) -> Result<Vec<(String, Datum, Option<Datum>)>> {
        let transaction_id = tx.id;
        let undo_log = self.undo_log(transaction_id)?;
        let mut log_id = self.t(tx)?.log_id - 1;
        let mut out = Vec::new();
        while log_id >= savepoint_id {
            let undo_key = get_operation_id(transaction_id, log_id)?;
            log_id -= 1;
            match self.store.get(undo_log, &Datum::Long(undo_key))? {
                None => {
                    let floor = self.store.floor_key(undo_log, &Datum::Long(undo_key))?.and_then(|k| k.as_long());
                    match floor {
                        Some(k) if get_transaction_id(k) == transaction_id => log_id = get_log_id(k),
                        _ => break,
                    }
                }
                Some(Datum::Record(op)) => {
                    if op.map_id < 0 {
                        continue;
                    }
                    if self.open_map_by_id(op.map_id)?.is_some() {
                        let name = self.store.map_name(op.map_id)?.unwrap_or_default();
                        let old = match &op.old_value {
                            None => None,
                            Some(v) => vv(v)?.current_value().cloned(),
                        };
                        out.push((name, *op.key.clone().expect("record key"), old));
                    }
                }
                Some(_) => {}
            }
        }
        Ok(out)
    }

    // ------------------------------------------------------------------------------------------------------
    // statements and snapshots

    fn check_not_closed(&self, tx: Tx) -> Result<()> {
        match self.transactions.get(&tx.id) {
            Some(t) if t.sequence_num == tx.sequence_num && t.status != STATUS_CLOSED => Ok(()),
            _ => Err(mv_error!(ERROR_CLOSED, "Transaction {0} is closed", tx.id)),
        }
    }

    /// `Transaction.openMap(name, keyType, valueType)`.
    pub fn open_map(
        &mut self,
        tx: Tx,
        name: &str,
        key_type: Option<DataType>,
        value_type: Option<DataType>,
    ) -> Result<TxMap> {
        let map = self.open_versioned_map(name, key_type, value_type)?;
        self.open_map_x(tx, map)
    }

    /// `Transaction.openMapX(map)`.
    pub fn open_map_x(&mut self, tx: Tx, map: MapId) -> Result<TxMap> {
        self.check_not_closed(tx)?;
        self.t_mut(tx)?.maps.entry(map.0).or_default();
        Ok(TxMap { tx, map })
    }

    fn map_state(&mut self, m: TxMap) -> Result<&mut TxMapState> {
        Ok(self.t_mut(m.tx)?.maps.entry(m.map.0).or_default())
    }

    /// `Transaction.markStatementStart(maps)`.
    pub fn mark_statement_start(&mut self, tx: Tx, maps: &[MapId]) -> Result<()> {
        self.mark_statement_end(tx)?;
        if !maps.is_empty() {
            let committing = self.committing.clone();
            for &map in maps {
                let root = self.store.root(map)?;
                self.open_map_x(tx, map)?;
                self.map_state(TxMap { tx, map })?.statement_snapshot =
                    Some(Snapshot { root, committing: committing.clone() });
            }
            if self.t(tx)?.isolation_level == IsolationLevel::ReadCommitted {
                let roots = self.collect_undo_log_roots()?;
                self.t_mut(tx)?.undo_log_roots = Some(roots);
            }
            for &map in maps {
                let s = self.map_state(TxMap { tx, map })?;
                if s.snapshot.is_none() {
                    s.snapshot = s.statement_snapshot.clone();
                }
            }
        }
        Ok(())
    }

    /// The statement start `mark_statement_start` just took (snapshots of the maps it named, the undo-log roots), for a
    /// statement that waits for a row lock and runs again: H2 keeps the statement, and so its snapshot, across the wait.
    pub fn export_statement_start(&self, tx: Tx) -> Result<StatementStart> {
        let t = self.t(tx)?;
        let maps = t
            .maps
            .iter()
            .filter(|(_, s)| s.statement_snapshot.is_some())
            .map(|(m, s)| (MapId(*m), s.snapshot.clone(), s.statement_snapshot.clone()))
            .collect();
        Ok(StatementStart { maps, undo_log_roots: t.undo_log_roots.clone() })
    }

    /// Takes the place of `mark_statement_start` for a statement that runs again after a lock wait.
    pub fn import_statement_start(&mut self, tx: Tx, start: &StatementStart) -> Result<()> {
        self.mark_statement_end(tx)?;
        for (map, snapshot, statement) in &start.maps {
            self.open_map_x(tx, *map)?;
            let s = self.map_state(TxMap { tx, map: *map })?;
            if s.snapshot.is_none() {
                s.snapshot = snapshot.clone();
            }
            s.statement_snapshot = statement.clone();
        }
        if start.undo_log_roots.is_some() {
            self.t_mut(tx)?.undo_log_roots = start.undo_log_roots.clone();
        }
        Ok(())
    }

    /// `Transaction.markStatementEnd()`.
    pub fn mark_statement_end(&mut self, tx: Tx) -> Result<()> {
        if self.t(tx)?.isolation_level.allow_non_repeatable_read() {
            self.release_snapshot(tx)?;
        }
        for s in self.t_mut(tx)?.maps.values_mut() {
            s.statement_snapshot = None;
        }
        Ok(())
    }

    /// `collectUndoLogRootReferences`.
    fn collect_undo_log_roots(&self) -> Result<Vec<MapRoot>> {
        let mut out = Vec::new();
        for id in &self.open_transactions {
            if let Some(&undo_log) = self.undo_logs.get(id) {
                out.push(self.store.root(undo_log)?);
            }
        }
        Ok(out)
    }

    fn create_snapshot(&self, map: MapId) -> Result<Snapshot> {
        Ok(Snapshot { root: self.store.root(map)?, committing: self.committing.clone() })
    }

    fn snapshot(&self, m: TxMap) -> Result<Snapshot> {
        match self.t(m.tx)?.maps.get(&m.map.0).and_then(|s| s.snapshot.clone()) {
            Some(s) => Ok(s),
            None => self.create_snapshot(m.map),
        }
    }

    fn statement_snapshot(&self, m: TxMap) -> Result<Snapshot> {
        match self.t(m.tx)?.maps.get(&m.map.0).and_then(|s| s.statement_snapshot.clone()) {
            Some(s) => Ok(s),
            None => self.create_snapshot(m.map),
        }
    }

    fn map_has_changes(&self, m: TxMap) -> Result<bool> {
        Ok(self.t(m.tx)?.maps.get(&m.map.0).map(|s| s.has_changes).unwrap_or(false))
    }

    // ------------------------------------------------------------------------------------------------------
    // TransactionMap reads

    /// `TransactionMap.getFromSnapshot(rootRef, committingTransactions, key)`.
    fn get_from(&self, m: TxMap, snapshot: &Snapshot, key: &Datum) -> Result<Option<Datum>> {
        let Some(data) = self.store.get_at(m.map, &snapshot.root, key)? else { return Ok(None) };
        let data = vv(&data)?;
        if data.operation_id != 0 {
            let tx = get_transaction_id(data.operation_id);
            if tx != m.tx.id && !snapshot.committing.contains(&tx) {
                return Ok(data.committed_value().cloned());
            }
        }
        Ok(data.current_value().cloned())
    }

    /// `TransactionMap.get(key)` (`getImmediate`).
    pub fn get(&self, m: TxMap, key: &Datum) -> Result<Option<Datum>> {
        // no closed check, as H2's: a map of a finished transaction still reads (what is committed, and the
        // entries the transaction itself left)
        let snapshot = self.create_snapshot(m.map)?;
        self.get_from(m, &snapshot, key)
    }

    /// `TransactionMap.containsKey(key)`.
    pub fn contains_key(&self, m: TxMap, key: &Datum) -> Result<bool> {
        Ok(self.get(m, key)?.is_some())
    }

    /// `TransactionMap.getFromSnapshot(key)`: the value as the isolation level sees it.
    pub fn get_from_snapshot(&self, m: TxMap, key: &Datum) -> Result<Option<Datum>> {
        let t = self.t(m.tx)?;
        match t.isolation_level {
            IsolationLevel::ReadUncommitted => {
                let s = self.statement_snapshot(m)?;
                Ok(match self.store.get_at(m.map, &s.root, key)? {
                    Some(d) => vv(&d)?.current_value().cloned(),
                    None => None,
                })
            }
            IsolationLevel::RepeatableRead | IsolationLevel::Snapshot | IsolationLevel::Serializable
                if t.log_id != 0 =>
            {
                let s = self.statement_snapshot(m)?;
                if let Some(d) = self.store.get_at(m.map, &s.root, key)? {
                    let d = vv(&d)?;
                    if d.operation_id != 0 && get_transaction_id(d.operation_id) == m.tx.id {
                        return Ok(d.current_value().cloned());
                    }
                }
                let s = self.snapshot(m)?;
                self.get_from(m, &s, key)
            }
            _ => {
                let s = self.snapshot(m)?;
                self.get_from(m, &s, key)
            }
        }
    }

    /// `TransactionMap.isDeletedByCurrentTransaction(key)`.
    pub fn is_deleted_by_current_transaction(&self, m: TxMap, key: &Datum) -> Result<bool> {
        Ok(match self.store.get(m.map, key)? {
            Some(d) => {
                let d = vv(&d)?;
                d.operation_id != 0 && get_transaction_id(d.operation_id) == m.tx.id && d.current.is_none()
            }
            None => false,
        })
    }

    /// `TransactionMap.isSameTransaction(key)`.
    pub fn is_same_transaction(&self, m: TxMap, key: &Datum) -> Result<bool> {
        Ok(match self.store.get(m.map, key)? {
            Some(d) => get_transaction_id(vv(&d)?.operation_id) == m.tx.id,
            None => false,
        })
    }

    /// `TransactionMap.sizeAsLongMax()`.
    pub fn size_max(&self, m: TxMap) -> Result<i64> {
        self.store.size_of(m.map)
    }

    /// `TransactionMap.sizeAsLong()`.
    pub fn size(&self, m: TxMap) -> Result<i64> {
        let t = self.t(m.tx)?;
        let level = t.isolation_level;
        if !level.allow_non_repeatable_read() && self.map_has_changes(m)? {
            return Ok(self.entries(m, None, None, false)?.len() as i64);
        }
        let snapshot = self.snapshot(m)?;
        let undo_roots = t.undo_log_roots.clone();
        let mut size = snapshot.root.total_count();
        let undo_total = match &undo_roots {
            None => size,
            Some(r) => r.iter().map(|x| x.total_count()).sum(),
        };
        if undo_total == 0 {
            return Ok(size);
        }
        let committing = if level == IsolationLevel::ReadUncommitted { None } else { Some(&snapshot.committing) };
        let irrelevant = |op: i64, v: &VersionedValue| -> bool {
            let x = match committing {
                None => v.current_value(),
                Some(c) => {
                    let tx = get_transaction_id(op);
                    if tx == m.tx.id || c.contains(&tx) { v.current_value() } else { v.committed_value() }
                }
            };
            x.is_none()
        };
        if 2 * undo_total > size || undo_roots.is_none() {
            for e in self.store.cursor_at(m.map, &snapshot.root, None, None, false)? {
                let (_, v) = e?;
                let v = vv(&v)?;
                if v.operation_id != 0 && irrelevant(v.operation_id, v) {
                    size -= 1;
                }
            }
        } else {
            for root in undo_roots.iter().flatten() {
                let undo_map = MapId(root.0.map_id);
                for e in self.store.cursor_at(undo_map, root, None, None, false)? {
                    let (k, rec) = e?;
                    let (Datum::Long(op_id), Datum::Record(rec)) = (k, rec) else { continue };
                    if rec.map_id != m.map.0 {
                        continue;
                    }
                    let key = rec.key.as_deref().expect("record key");
                    if let Some(cur) = self.store.get_at(m.map, &snapshot.root, key)? {
                        let cur = vv(&cur)?;
                        if cur.operation_id == op_id && irrelevant(op_id, cur) {
                            size -= 1;
                        }
                    }
                }
            }
        }
        Ok(size)
    }

    /// The entries the isolation level shows, from `from` to `to` (inclusive bounds), in key order or reversed
    /// (`TransactionMap.entryIterator` / `chooseIterator`).
    pub fn entries(
        &self,
        m: TxMap,
        from: Option<&Datum>,
        to: Option<&Datum>,
        reverse: bool,
    ) -> Result<Vec<(Datum, Datum)>> {
        let mut out = Vec::new();
        self.for_each(m, from, to, reverse, |k, v| {
            out.push((k.clone(), v.clone()));
            Ok(true)
        })?;
        Ok(out)
    }

    /// Visits entries as [`TransactionStore::entries`] lists them until `f` returns `false`.
    pub fn for_each(
        &self,
        m: TxMap,
        from: Option<&Datum>,
        to: Option<&Datum>,
        reverse: bool,
        mut f: impl FnMut(&Datum, &Datum) -> Result<bool>,
    ) -> Result<()> {
        let t = self.t(m.tx)?;
        let tid = m.tx.id;
        match t.isolation_level {
            IsolationLevel::ReadUncommitted => {
                let s = self.create_snapshot(m.map)?;
                for e in self.store.cursor_at(m.map, &s.root, from, to, reverse)? {
                    let (k, v) = e?;
                    if let Some(c) = vv(&v)?.current_value() {
                        if !f(&k, c)? {
                            break;
                        }
                    }
                }
            }
            IsolationLevel::RepeatableRead | IsolationLevel::Snapshot | IsolationLevel::Serializable
                if self.map_has_changes(m)? =>
            {
                // RepeatableIterator: the snapshot merged with this transaction's own changes
                let key_type = self.store.map_types(m.map)?.0;
                let snap = self.snapshot(m)?;
                let stmt = self.statement_snapshot(m)?;
                let committing = snap.committing.clone();
                let mut snapshot_cursor =
                    self.store.cursor_at(m.map, &snap.root, from, to, reverse)?.filter_map(move |e| match e {
                        Err(e) => Some(Err(e)),
                        Ok((k, v)) => {
                            let v = match vv(&v) {
                                Ok(v) => v,
                                Err(e) => return Some(Err(e)),
                            };
                            let mut value = v.committed_value();
                            if v.operation_id != 0 {
                                let tx = get_transaction_id(v.operation_id);
                                if tx == tid || committing.contains(&tx) {
                                    value = v.current_value();
                                }
                            }
                            value.cloned().map(|x| Ok((k, x)))
                        }
                    });
                let mut uncommitted_cursor =
                    self.store.cursor_at(m.map, &stmt.root, from, to, reverse)?.filter_map(move |e| match e {
                        Err(e) => Some(Err(e)),
                        Ok((k, v)) => {
                            let v = match vv(&v) {
                                Ok(v) => v,
                                Err(e) => return Some(Err(e)),
                            };
                            if v.operation_id != 0 && get_transaction_id(v.operation_id) == tid {
                                Some(Ok((k, v.current_value().cloned())))
                            } else {
                                None
                            }
                        }
                    });
                let mut snapshot_next: Option<(Datum, Datum)> = None;
                let mut uncommitted_next: Option<(Datum, Option<Datum>)> = None;
                loop {
                    if snapshot_next.is_none() {
                        snapshot_next = snapshot_cursor.next().transpose()?;
                    }
                    if uncommitted_next.is_none() {
                        uncommitted_next = uncommitted_cursor.next().transpose()?;
                    }
                    let cmp = match (&snapshot_next, &uncommitted_next) {
                        (None, None) => break,
                        (None, _) => 1,
                        (_, None) => -1,
                        (Some((a, _)), Some((b, _))) => match key_type.compare(a, b)? {
                            std::cmp::Ordering::Less => -1,
                            std::cmp::Ordering::Equal => 0,
                            std::cmp::Ordering::Greater => 1,
                        },
                    };
                    // in reverse order the cursors run descending; H2 compares keys the same way
                    let cmp = if reverse { -cmp } else { cmp };
                    if cmp < 0 {
                        let (k, v) = snapshot_next.take().expect("snapshot entry");
                        if !f(&k, &v)? {
                            return Ok(());
                        }
                        continue;
                    }
                    let (k, v) = uncommitted_next.take().expect("uncommitted entry");
                    if cmp == 0 {
                        snapshot_next = None;
                    }
                    if let Some(v) = v {
                        if !f(&k, &v)? {
                            return Ok(());
                        }
                    }
                }
            }
            _ => {
                let s = self.snapshot(m)?;
                for e in self.store.cursor_at(m.map, &s.root, from, to, reverse)? {
                    let (k, v) = e?;
                    let v = vv(&v)?;
                    if v.operation_id != 0 {
                        let tx = get_transaction_id(v.operation_id);
                        if tx != tid && !s.committing.contains(&tx) {
                            if let Some(c) = v.committed_value() {
                                if !f(&k, c)? {
                                    break;
                                }
                            }
                            continue;
                        }
                    }
                    if let Some(c) = v.current_value() {
                        if !f(&k, c)? {
                            break;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Keys including uncommitted ones, as unique index validation sees them (`keyIteratorUncommitted`,
    /// `ValidationIterator`).
    pub fn keys_uncommitted(&self, m: TxMap, from: Option<&Datum>, to: Option<&Datum>) -> Result<Vec<Datum>> {
        self.t(m.tx)?;
        let s = self.create_snapshot(m.map)?;
        let mut out = Vec::new();
        for e in self.store.cursor_at(m.map, &s.root, from, to, false)? {
            let (k, v) = e?;
            let v = vv(&v)?;
            let keep = v.current.is_some()
                || (v.operation_id != 0 && {
                    let tx = get_transaction_id(v.operation_id);
                    m.tx.id != tx && !s.committing.contains(&tx)
                });
            if keep {
                out.push(k);
            }
        }
        Ok(out)
    }

    fn first_from(&self, m: TxMap, from: Option<&Datum>, reverse: bool) -> Result<Option<(Datum, Datum)>> {
        let mut found = None;
        self.for_each(m, from, None, reverse, |k, v| {
            found = Some((k.clone(), v.clone()));
            Ok(false)
        })?;
        Ok(found)
    }

    fn higher_lower(&self, m: TxMap, key: &Datum, lower: bool) -> Result<Option<(Datum, Datum)>> {
        let key_type = self.store.map_types(m.map)?.0;
        let mut found = None;
        self.for_each(m, Some(key), None, lower, |k, v| {
            if key_type.compare(key, k)? == std::cmp::Ordering::Equal {
                return Ok(true);
            }
            found = Some((k.clone(), v.clone()));
            Ok(false)
        })?;
        Ok(found)
    }

    pub fn first_entry(&self, m: TxMap) -> Result<Option<(Datum, Datum)>> {
        self.first_from(m, None, false)
    }

    pub fn last_entry(&self, m: TxMap) -> Result<Option<(Datum, Datum)>> {
        self.first_from(m, None, true)
    }

    pub fn ceiling_entry(&self, m: TxMap, key: &Datum) -> Result<Option<(Datum, Datum)>> {
        self.first_from(m, Some(key), false)
    }

    pub fn floor_entry(&self, m: TxMap, key: &Datum) -> Result<Option<(Datum, Datum)>> {
        self.first_from(m, Some(key), true)
    }

    pub fn higher_entry(&self, m: TxMap, key: &Datum) -> Result<Option<(Datum, Datum)>> {
        self.higher_lower(m, key, false)
    }

    pub fn lower_entry(&self, m: TxMap, key: &Datum) -> Result<Option<(Datum, Datum)>> {
        self.higher_lower(m, key, true)
    }

    // ------------------------------------------------------------------------------------------------------
    // TransactionMap writes

    /// `TransactionMap.put(key, value)`: returns the old value.
    pub fn put(&mut self, m: TxMap, key: Datum, value: Datum) -> Result<Option<Datum>> {
        let mut dm = self.decision_maker(m, DmKind::Set, key, Some(value));
        self.set(m, &mut dm, -1)
    }

    /// `TransactionMap.remove(key)`: returns the old value.
    pub fn remove(&mut self, m: TxMap, key: Datum) -> Result<Option<Datum>> {
        let mut dm = self.decision_maker(m, DmKind::Set, key, None);
        self.set(m, &mut dm, -1)
    }

    /// `TransactionMap.putIfAbsent(key, value)`: the existing value, or `None` if the value was put.
    pub fn put_if_absent(&mut self, m: TxMap, key: Datum, value: Datum) -> Result<Option<Datum>> {
        let mut dm = self.decision_maker(m, DmKind::PutIfAbsent, key, Some(value));
        let result = self.set(m, &mut dm, -1)?;
        if dm.decision == Some(Decision::Abort) { Ok(dm.last_value) } else { Ok(result) }
    }

    /// `TransactionMap.lock(key, timeoutMillis)`: `-1` for the default timeout, `-2` to skip a row locked by
    /// another transaction.
    pub fn lock(&mut self, m: TxMap, key: Datum, timeout_millis: i32) -> Result<Option<Datum>> {
        let kind = self.lock_kind(m)?;
        let mut dm = self.decision_maker(m, kind, key, None);
        self.set(m, &mut dm, timeout_millis)
    }

    fn lock_kind(&self, m: TxMap) -> Result<DmKind> {
        Ok(if self.t(m.tx)?.isolation_level.allow_non_repeatable_read() {
            DmKind::Lock
        } else {
            DmKind::RepeatableReadLock
        })
    }

    /// `TransactionMap.tryPut` / `tryRemove` (`trySet`): `false` if the entry is locked.
    pub fn try_set(&mut self, m: TxMap, key: Datum, value: Option<Datum>) -> Result<bool> {
        let mut dm = self.decision_maker(m, DmKind::Set, key, value);
        Ok(self.set(m, &mut dm, -1).is_ok())
    }

    /// `TransactionMap.putCommitted(key, value)`: no undo log entry.
    pub fn put_committed(&mut self, m: TxMap, key: Datum, value: Datum) -> Result<Option<Datum>> {
        let old = self.store.put(m.map, key, Datum::Versioned(VersionedValue::committed(value)))?;
        Ok(match old {
            Some(d) => vv(&d)?.current_value().cloned(),
            None => None,
        })
    }

    /// `TransactionMap.append(key, value)`.
    pub fn append(&mut self, m: TxMap, key: Datum, value: Datum) -> Result<()> {
        let undo_key =
            self.log(m.tx, UndoRecord { map_id: m.map.0, key: Some(Box::new(key.clone())), old_value: None })?;
        self.store.put(m.map, key, Datum::Versioned(VersionedValue::uncommitted(undo_key, Some(value), None)))?;
        self.map_state(m)?.has_changes = true;
        Ok(())
    }

    /// `TransactionMap.clear()`.
    pub fn clear(&mut self, m: TxMap) -> Result<()> {
        self.store.clear(m.map)?;
        self.map_state(m)?.has_changes = true;
        Ok(())
    }

    fn decision_maker(&self, m: TxMap, kind: DmKind, key: Datum, value: Option<Datum>) -> DecisionMaker {
        DecisionMaker {
            kind,
            map_id: m.map.0,
            key,
            value,
            undo_key: 0,
            last_operation_id: 0,
            blocking: None,
            decision: None,
            last_value: None,
        }
    }

    /// `TransactionMap.set(key, decisionMaker, timeoutMillis)` for a store driven by one thread: the blocking
    /// transaction cannot end while we wait, so the wait H2 performs (`Transaction.waitFor`) would always time
    /// out and the error comes at once. [`SharedTransactionStore`] waits for real.
    fn set(&mut self, m: TxMap, dm: &mut DecisionMaker, timeout_millis: i32) -> Result<Option<Datum>> {
        match self.set_attempt(m, dm, timeout_millis)? {
            SetOutcome::Done(r) => Ok(r),
            SetOutcome::Blocked { blocker, result } => {
                if timeout_millis != 0 {
                    let map_name = self.store.map_name(m.map.0)?.unwrap_or_default();
                    let blocker_rollbacks = self.transactions.get(&blocker.id).map_or(0, |t| t.rollbacks);
                    self.conflict =
                        Some(LockConflict {
                            waiter: m.tx,
                            blocker,
                            map_name,
                            key: dm.key.clone(),
                            blocker_rollbacks,
                            timeout_millis,
                        });
                }
                Err(self.locked_error(m, dm, &result, blocker, timeout_millis)?)
            }
        }
    }

    /// The last write that failed at once on an entry of another open transaction, cleared by the call.
    pub fn take_conflict(&mut self) -> Option<LockConflict> {
        self.conflict.take()
    }

    /// `Transaction.waitFor(toWaitFor, mapName, key)` up to the wait: records that `c.waiter` waits for
    /// `c.blocker` and detects a deadlock. An error (`ERROR_TRANSACTIONS_DEADLOCK`) when the waiter is the victim;
    /// when another waiter of the cycle is, that one is marked and [`TransactionStore::wait_over`] tells it.
    pub fn begin_wait(&mut self, c: &LockConflict) -> Result<()> {
        let r = self.begin_wait_for(c.waiter, c.blocker, &c.map_name, &c.key);
        if r.is_err() {
            self.blocking.remove(&c.waiter.id);
        }
        r
    }

    /// Whether `tx` is an open transaction (a statement that failed in auto-commit mode has ended its own, and
    /// waits holding nothing).
    pub fn is_open(&self, tx: Tx) -> bool {
        self.status_of(tx) == STATUS_OPEN
    }

    /// The wait of `waiter` ended (`Transaction.waitFor`'s `finally`).
    pub fn end_wait(&mut self, waiter: Tx) {
        self.blocking.remove(&waiter.id);
    }

    /// Whether a parked wait is over (`Transaction.waitForThisToEnd`): `Ok(true)` when the blocker ended or rolled
    /// back to a savepoint since the conflict, an error (`ERROR_TRANSACTIONS_DEADLOCK`) when the waiter was chosen
    /// as a deadlock victim while it waited.
    pub fn wait_over(&self, c: &LockConflict) -> Result<bool> {
        if self.blocking.contains_key(&c.waiter.id) && self.status_of(c.waiter) == STATUS_ROLLING_BACK {
            self.try_throw_deadlock(c.waiter, true)?;
        }
        Ok(match self.transactions.get(&c.blocker.id) {
            Some(t) if t.sequence_num == c.blocker.sequence_num => {
                t.status == STATUS_ROLLED_BACK || t.status == STATUS_CLOSED || t.rollbacks != c.blocker_rollbacks
            }
            _ => true,
        })
    }

    /// One round of `TransactionMap.set`: the decision maker's `operate`, and what to do about a blocking entry.
    fn set_attempt(&mut self, m: TxMap, dm: &mut DecisionMaker, timeout_millis: i32) -> Result<SetOutcome> {
        let result = self.operate(m, dm)?;
        let decision = dm.decision.expect("decision");
        if decision != Decision::Abort || dm.blocking.is_none() {
            if decision != Decision::Abort {
                self.map_state(m)?.has_changes = true;
            }
            return Ok(SetOutcome::Done(match result {
                Some(d) => vv(&d)?.current_value().cloned(),
                None => None,
            }));
        }
        let blocking_id = dm.blocking.expect("blocking transaction");
        dm.decision = None;
        dm.blocking = None;
        if timeout_millis == -2 {
            return Ok(SetOutcome::Done(None));
        }
        let blocker = match self.transactions.get(&blocking_id) {
            Some(b) => Tx { id: b.id, sequence_num: b.sequence_num },
            None => Tx { id: blocking_id, sequence_num: -1 },
        };
        Ok(SetOutcome::Blocked { blocker, result })
    }

    fn locked_error(
        &self,
        m: TxMap,
        dm: &DecisionMaker,
        result: &Option<Datum>,
        blocker: Tx,
        timeout_millis: i32,
    ) -> Result<MvStoreError> {
        Ok(self.locked_facts(m, dm, result, blocker, timeout_millis)?.into_error())
    }

    /// What the `ERROR_TRANSACTION_LOCKED` message says, read under the store's lock; the formatting (`into_error`) is
    /// left for after the lock is released, as H2 builds its exception outside any lock (there is none).
    fn locked_facts(
        &self,
        m: TxMap,
        dm: &DecisionMaker,
        result: &Option<Datum>,
        blocker: Tx,
        timeout_millis: i32,
    ) -> Result<LockedFacts> {
        Ok(LockedFacts {
            map_name: self.store.map_name(m.map.0)?.unwrap_or_default(),
            effective: if timeout_millis == -1 { self.t(m.tx)?.timeout_millis } else { timeout_millis },
            key: dm.key.clone(),
            result: result.clone(),
            blocker: blocker.id,
            tx: m.tx.id,
        })
    }

    /// `Transaction.getBlockerId()`: the owner id of the transaction this one waits for, 0 if none.
    pub fn blocker_id(&self, tx: Tx) -> i32 {
        match self.blocking.get(&tx.id) {
            Some(b) => self.transactions.get(&b.blocker.id).map(|t| t.owner_id).unwrap_or(0),
            None => 0,
        }
    }

    fn status_of(&self, tx: Tx) -> i32 {
        match self.transactions.get(&tx.id) {
            Some(t) if t.sequence_num == tx.sequence_num => t.status,
            _ => STATUS_CLOSED,
        }
    }

    /// `Transaction.waitFor`, up to the wait itself: records what `tx` waits for and detects a deadlock (an error
    /// when `tx` is the victim).
    fn begin_wait_for(&mut self, tx: Tx, to_wait_for: Tx, map_name: &str, key: &Datum) -> Result<()> {
        self.blocking
            .insert(tx.id, Blocking { blocker: to_wait_for, map_name: map_name.to_string(), key: format!("{key:?}") });
        if self.is_deadlocked(tx, to_wait_for) {
            self.try_throw_deadlock(tx, false)?;
        }
        Ok(())
    }

    /// `Transaction.isDeadlocked(toWaitFor)`: the youngest transaction of a cycle is the victim; when it is another
    /// one it is moved to `ROLLING_BACK` (the caller wakes the waiters).
    fn is_deadlocked(&mut self, tx: Tx, to_wait_for: Tx) -> bool {
        let mut youngest = to_wait_for;
        let mut backstop = self.max_transaction_id;
        let mut cur = to_wait_for;
        while backstop > 0 && self.status_of(cur) == STATUS_OPEN {
            let Some(next) = self.blocking.get(&cur.id).map(|b| b.blocker) else { break };
            if next.sequence_num > youngest.sequence_num {
                youngest = next;
            }
            if next == tx {
                if youngest == tx {
                    return true;
                }
                if self.blocking.contains_key(&youngest.id) {
                    if let Some(t) = self.transactions.get_mut(&youngest.id) {
                        t.status = STATUS_ROLLING_BACK;
                    }
                    return false;
                }
            }
            cur = next;
            backstop -= 1;
        }
        false
    }

    /// `Transaction.tryThrowDeadLockException(throwIt)`.
    fn try_throw_deadlock(&self, tx: Tx, mut throw_it: bool) -> Result<()> {
        let mut visited = BTreeSet::new();
        let mut details = format!("Transaction {} has been chosen as a deadlock victim. Details:\n", tx.id);
        let mut cur = tx;
        while !visited.contains(&cur.id) {
            let Some(b) = self.blocking.get(&cur.id) else { break };
            visited.insert(cur.id);
            details.push_str(&format!(
                "Transaction {} attempts to update map <{}> entry with key <{}> modified by transaction {}\n",
                cur.id,
                b.map_name,
                b.key,
                self.describe(b.blocker).unwrap_or_else(|_| format!("{}", b.blocker.id))
            ));
            cur = b.blocker;
            if cur == tx {
                throw_it = true;
            }
        }
        if throw_it { Err(mv_error!(ERROR_TRANSACTIONS_DEADLOCK, "{0}", details)) } else { Ok(()) }
    }

    /// The condition `Transaction.waitForThisToEnd` waits for: `blocker` is closed, rolled back, or has rolled
    /// back to a savepoint.
    fn has_ended(&self, blocker: Tx) -> bool {
        match self.transactions.get(&blocker.id) {
            Some(t) if t.sequence_num == blocker.sequence_num => {
                t.status == STATUS_ROLLED_BACK || t.status == STATUS_CLOSED || t.has_rollback
            }
            _ => true,
        }
    }

    /// `MVMap.operate(key, null, decisionMaker)` for the transactional decision makers.
    /// The `existingValue` of a decision maker: `MVMap.get` for a B-tree map, the leaf entry `MVRTreeMap.operate` finds
    /// for an R-tree map.
    fn existing_at(&mut self, map: MapId, key: &Datum) -> Result<Option<Datum>> {
        if self.store.is_rtree_map(map) { self.store.rtree_probe(map, key) } else { self.store.get(map, key) }
    }

    fn operate(&mut self, m: TxMap, dm: &mut DecisionMaker) -> Result<Option<Datum>> {
        loop {
            let existing = self.existing_at(m.map, &dm.key)?;
            let decision = self.decide(m, dm, existing.as_ref())?;
            match decision {
                Decision::Repeat => {
                    // TxDecisionMaker.reset after REPEAT keeps lastOperationId
                    dm.blocking = None;
                    dm.decision = None;
                    dm.last_value = None;
                    continue;
                }
                Decision::Abort => {
                    if self.store.is_rtree_map(m.map) {
                        self.store.rtree_abort(m.map, &dm.key)?;
                    }
                    return Ok(existing);
                }
                Decision::Remove => {
                    if existing.is_some() {
                        self.store.remove(m.map, &dm.key)?;
                    }
                    return Ok(existing);
                }
                Decision::Put => {
                    let new_value = match dm.kind {
                        DmKind::Lock | DmKind::RepeatableReadLock => match &existing {
                            Some(d) => vv(d)?.current_value().cloned(),
                            None => None,
                        },
                        _ => dm.value.clone(),
                    };
                    let v = VersionedValue::uncommitted(dm.undo_key, new_value, dm.last_value.clone());
                    self.store.put(m.map, dm.key.clone(), Datum::Versioned(v))?;
                    return Ok(existing);
                }
            }
        }
    }

    fn log_and_decide_to_put(
        &mut self,
        m: TxMap,
        dm: &mut DecisionMaker,
        value_to_log: Option<VersionedValue>,
        last_value: Option<Datum>,
    ) -> Result<Decision> {
        if dm.kind == DmKind::RepeatableReadLock {
            let snapshot_value = self.get_from_snapshot(m, &dm.key)?;
            if let Some(sv) = snapshot_value {
                let same = match value_to_log.as_ref().and_then(|v| v.current_value()) {
                    None => false,
                    Some(cur) => {
                        let inner = match self.store.map_types(m.map)?.1 {
                            DataType::VersionedValue(inner) => *inner,
                            other => other,
                        };
                        inner.compare(&sv, cur)? == std::cmp::Ordering::Equal
                    }
                };
                if !same {
                    return Err(mv_error!(ERROR_TRANSACTIONS_DEADLOCK, ""));
                }
            }
        }
        let record = UndoRecord {
            map_id: dm.map_id,
            key: Some(Box::new(dm.key.clone())),
            old_value: value_to_log.map(|v| Box::new(Datum::Versioned(v))),
        };
        dm.undo_key = self.log(m.tx, record)?;
        dm.last_value = last_value;
        dm.decision = Some(Decision::Put);
        Ok(Decision::Put)
    }

    fn decide_to_abort(dm: &mut DecisionMaker, last_value: Option<Datum>) -> Decision {
        dm.last_value = last_value;
        dm.decision = Some(Decision::Abort);
        Decision::Abort
    }

    /// `TxDecisionMaker.isCommitted`: remembers the blocking transaction when it is not.
    fn is_committed(&self, dm: &mut DecisionMaker, transaction_id: i32) -> bool {
        let result = self.committing.contains(&transaction_id);
        if !result {
            dm.blocking = self.transactions.get(&transaction_id).map(|t| t.id);
        }
        result
    }

    fn is_repeated_operation(dm: &mut DecisionMaker, id: i64) -> bool {
        if id == dm.last_operation_id {
            return true;
        }
        dm.last_operation_id = id;
        false
    }

    fn decide(&mut self, m: TxMap, dm: &mut DecisionMaker, existing: Option<&Datum>) -> Result<Decision> {
        let existing = match existing {
            Some(d) => Some(vv(d)?.clone()),
            None => None,
        };
        let decision = match dm.kind {
            DmKind::PutIfAbsent => self.decide_put_if_absent(m, dm, existing)?,
            _ => {
                let was_none = existing.is_none();
                let d = self.decide_base(m, dm, existing)?;
                if matches!(dm.kind, DmKind::Lock | DmKind::RepeatableReadLock) && was_none {
                    dm.decision = Some(Decision::Remove);
                    Decision::Remove
                } else {
                    d
                }
            }
        };
        Ok(decision)
    }

    /// `TxDecisionMaker.decide`.
    fn decide_base(&mut self, m: TxMap, dm: &mut DecisionMaker, existing: Option<VersionedValue>) -> Result<Decision> {
        let Some(ev) = existing else { return self.log_and_decide_to_put(m, dm, None, None) };
        let id = ev.operation_id;
        if id == 0 || get_transaction_id(id) == m.tx.id {
            let last = ev.committed_value().cloned();
            return self.log_and_decide_to_put(m, dm, Some(ev), last);
        }
        let blocking_id = get_transaction_id(id);
        if self.is_committed(dm, blocking_id) {
            let current = ev.current_value().cloned();
            let to_log = current.clone().map(VersionedValue::committed);
            return self.log_and_decide_to_put(m, dm, to_log, current);
        }
        if dm.blocking.is_some() {
            dm.last_value = ev.current_value().cloned();
            dm.decision = Some(Decision::Abort);
            return Ok(Decision::Abort);
        }
        if Self::is_repeated_operation(dm, id) {
            let committed = ev.committed_value().cloned();
            let to_log = committed.clone().map(VersionedValue::committed);
            return self.log_and_decide_to_put(m, dm, to_log, committed);
        }
        dm.decision = Some(Decision::Repeat);
        Ok(Decision::Repeat)
    }

    /// `PutIfAbsentDecisionMaker.decide`.
    fn decide_put_if_absent(
        &mut self,
        m: TxMap,
        dm: &mut DecisionMaker,
        existing: Option<VersionedValue>,
    ) -> Result<Decision> {
        let value_in_snapshot = |s: &Self, dm: &DecisionMaker| -> Result<Option<Datum>> {
            if s.t(m.tx)?.isolation_level.allow_non_repeatable_read() {
                Ok(None)
            } else {
                s.get_from_snapshot(m, &dm.key)
            }
        };
        let Some(ev) = existing else {
            if let Some(sv) = value_in_snapshot(self, dm)? {
                return Ok(Self::decide_to_abort(dm, Some(sv)));
            }
            return self.log_and_decide_to_put(m, dm, None, None);
        };
        let id = ev.operation_id;
        if id == 0 || get_transaction_id(id) == m.tx.id {
            if let Some(c) = ev.current_value() {
                return Ok(Self::decide_to_abort(dm, Some(c.clone())));
            }
            if id == 0 {
                if let Some(sv) = value_in_snapshot(self, dm)? {
                    return Ok(Self::decide_to_abort(dm, Some(sv)));
                }
            }
            let last = ev.committed_value().cloned();
            return self.log_and_decide_to_put(m, dm, Some(ev), last);
        }
        let blocking_id = get_transaction_id(id);
        if self.is_committed(dm, blocking_id) {
            if let Some(c) = ev.current_value() {
                return Ok(Self::decide_to_abort(dm, Some(c.clone())));
            }
            if let Some(sv) = value_in_snapshot(self, dm)? {
                return Ok(Self::decide_to_abort(dm, Some(sv)));
            }
            return self.log_and_decide_to_put(m, dm, None, None);
        }
        if dm.blocking.is_some() {
            return Ok(Self::decide_to_abort(dm, ev.current_value().cloned()));
        }
        if Self::is_repeated_operation(dm, id) {
            if let Some(c) = ev.committed_value() {
                return Ok(Self::decide_to_abort(dm, Some(c.clone())));
            }
            return self.log_and_decide_to_put(m, dm, None, None);
        }
        dm.decision = Some(Decision::Repeat);
        Ok(Decision::Repeat)
    }

    /// `Transaction.removeMap(map)`.
    pub fn remove_map(&mut self, m: TxMap) -> Result<()> {
        self.store.remove_map(m.map)
    }
}

fn is_active(status: i32) -> bool {
    status != STATUS_CLOSED && status != STATUS_COMMITTED && status != STATUS_ROLLED_BACK
}

/// The facts of an `ERROR_TRANSACTION_LOCKED` message ([`TransactionStore::locked_facts`]).
struct LockedFacts {
    map_name: String,
    effective: i32,
    key: Datum,
    result: Option<Datum>,
    blocker: i32,
    tx: i32,
}

impl LockedFacts {
    fn into_error(self) -> MvStoreError {
        mv_error!(
            ERROR_TRANSACTION_LOCKED,
            "Map entry <{0}> with key <{1}> and value {2} is locked by tx {3} and can not be updated by tx {4} within allocated time interval {5} ms.",
            self.map_name,
            format!("{:?}", self.key),
            format!("{:?}", self.result),
            self.blocker,
            self.tx,
            self.effective
        )
    }
}

/// A [`TransactionStore`] shared by threads: the store behind one mutex, with the lock waits of H2's
/// `TransactionMap.set` and `Transaction.waitFor`: a write that meets an entry of another open transaction waits
/// up to the timeout for that transaction to end (a commit or rollback wakes it), and a cycle of waiting
/// transactions is a deadlock, whose youngest transaction is the victim (`ERROR_TRANSACTIONS_DEADLOCK`).
///
/// H2 reads and writes the maps without a lock, by compare-and-swap on the map root; here every operation takes the
/// mutex for its duration and is atomic, which H2's operations are as well. The mutex is released while a thread waits.
#[derive(Clone)]
pub struct SharedTransactionStore {
    inner: Arc<SharedInner>,
}

struct SharedInner {
    store: Mutex<TransactionStore>,
    /// Signalled when a transaction ends or is chosen as a deadlock victim (`notifyAllWaitingTransactions`).
    ended: Condvar,
}

impl SharedTransactionStore {
    pub fn new(store: TransactionStore) -> Self {
        SharedTransactionStore { inner: Arc::new(SharedInner { store: Mutex::new(store), ended: Condvar::new() }) }
    }

    /// The store, for the operations that never wait (`get`, `open_map`, `entries`, ...). Holding the guard blocks
    /// the other threads.
    pub fn store(&self) -> MutexGuard<'_, TransactionStore> {
        self.inner.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn begin(&self) -> Result<Tx> {
        self.store().begin()
    }

    pub fn open_map(
        &self,
        tx: Tx,
        name: &str,
        key_type: Option<DataType>,
        value_type: Option<DataType>,
    ) -> Result<TxMap> {
        self.store().open_map(tx, name, key_type, value_type)
    }

    pub fn get(&self, m: TxMap, key: &Datum) -> Result<Option<Datum>> {
        self.store().get(m, key)
    }

    /// `Transaction.commit()`, waking the transactions that wait for this one.
    pub fn commit(&self, tx: Tx) -> Result<()> {
        let r = self.store().commit(tx);
        self.inner.ended.notify_all();
        r
    }

    /// `Transaction.rollback()`, waking the transactions that wait for this one.
    pub fn rollback(&self, tx: Tx) -> Result<()> {
        let r = self.store().rollback(tx);
        self.inner.ended.notify_all();
        r
    }

    /// `TransactionMap.put`, waiting up to the transaction's timeout for a conflicting transaction to end.
    pub fn put(&self, m: TxMap, key: Datum, value: Datum) -> Result<Option<Datum>> {
        Ok(self.set(m, DmKind::Set, key, Some(value), -1)?.0)
    }

    /// `TransactionMap.remove`.
    pub fn remove(&self, m: TxMap, key: Datum) -> Result<Option<Datum>> {
        Ok(self.set(m, DmKind::Set, key, None, -1)?.0)
    }

    /// `TransactionMap.putIfAbsent`.
    pub fn put_if_absent(&self, m: TxMap, key: Datum, value: Datum) -> Result<Option<Datum>> {
        let (result, dm) = self.set(m, DmKind::PutIfAbsent, key, Some(value), -1)?;
        if dm.decision == Some(Decision::Abort) { Ok(dm.last_value) } else { Ok(result) }
    }

    /// `TransactionMap.lock(key, timeoutMillis)`.
    pub fn lock(&self, m: TxMap, key: Datum, timeout_millis: i32) -> Result<Option<Datum>> {
        let kind = self.store().lock_kind(m)?;
        Ok(self.set(m, kind, key, None, timeout_millis)?.0)
    }

    /// `TransactionMap.tryPut` / `tryRemove`: `false` when the entry stays locked for the transaction's timeout.
    pub fn try_set(&self, m: TxMap, key: Datum, value: Option<Datum>) -> Result<bool> {
        Ok(self.set(m, DmKind::Set, key, value, -1).is_ok())
    }

    /// `TransactionMap.set(key, decisionMaker, timeoutMillis)`.
    fn set(
        &self,
        m: TxMap,
        kind: DmKind,
        key: Datum,
        value: Option<Datum>,
        timeout_millis: i32,
    ) -> Result<(Option<Datum>, DecisionMaker)> {
        let mut guard = self.store();
        let mut dm = guard.decision_maker(m, kind, key, value);
        loop {
            let (blocker, result) = match guard.set_attempt(m, &mut dm, timeout_millis)? {
                SetOutcome::Done(r) => return Ok((r, dm)),
                SetOutcome::Blocked { blocker, result } => (blocker, result),
            };
            if timeout_millis != 0 {
                let map_name = guard.store.map_name(m.map.0)?.unwrap_or_default();
                let waited = guard.begin_wait_for(m.tx, blocker, &map_name, &dm.key);
                // a victim chosen among the others has to notice
                self.inner.ended.notify_all();
                waited?;
                let millis = if timeout_millis == -1 { guard.t(m.tx)?.timeout_millis } else { timeout_millis };
                let (g, ended) = self.wait_for_this_to_end(guard, m.tx, blocker, millis)?;
                guard = g;
                guard.blocking.remove(&m.tx.id);
                if ended {
                    continue;
                }
            }
            let facts = guard.locked_facts(m, &dm, &result, blocker, timeout_millis)?;
            drop(guard);
            return Err(facts.into_error());
        }
    }

    /// `Transaction.waitForThisToEnd(millis, waiter)`.
    fn wait_for_this_to_end<'a>(
        &'a self,
        mut guard: MutexGuard<'a, TransactionStore>,
        waiter: Tx,
        blocker: Tx,
        millis: i32,
    ) -> Result<(MutexGuard<'a, TransactionStore>, bool)> {
        let start = Instant::now();
        loop {
            if guard.has_ended(blocker) {
                return Ok((guard, true));
            }
            if guard.status_of(waiter) != STATUS_OPEN {
                guard.try_throw_deadlock(waiter, true)?;
            }
            let remaining = millis as i64 - start.elapsed().as_millis() as i64;
            if remaining <= 0 {
                return Ok((guard, false));
            }
            guard = self
                .inner
                .ended
                .wait_timeout(guard, Duration::from_millis(remaining as u64))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

thread_local! {
    /// The identity hash of `NullValueDataType.INSTANCE` for the databases this thread creates ([`with_fixed_null_identity`]).
    static FIXED_NULL_IDENTITY: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with the stores it creates registering `NullValueDataType` (and the versioned type over it, the `val:` of
/// the lobRef and secondary index maps) under `hash` as its identity hash: H2 takes `Object.hashCode` of the singleton,
/// which differs on every JVM run, so the byte-identity tests give the hash H2's own run printed.
#[doc(hidden)]
pub fn with_fixed_null_identity<T>(hash: i32, f: impl FnOnce() -> T) -> T {
    let previous = FIXED_NULL_IDENTITY.with(|c| c.replace(Some(hash)));
    let r = f();
    FIXED_NULL_IDENTITY.with(|c| c.set(previous));
    r
}
