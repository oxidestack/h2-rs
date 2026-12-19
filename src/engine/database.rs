//! `org.h2.engine.Database` with `org.h2.mvstore.db.Store`: schema objects, object ids, the `SYS` meta table,
//! and row storage through the transaction store (`MVTable`, `MVPrimaryIndex`, `MVSecondaryIndex`,
//! `MVDelegateIndex`).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use crate::message::{self, DbException};
use crate::mvstore::tx::{TransactionStore, Tx};
use crate::mvstore::rtree::SpatialKey;
use crate::mvstore::types::{RowType, VersionedValue};
use crate::mvstore::{DataType, Datum, MapId, MvStore, StoreConfig};
use crate::schema::*;
use crate::value::type_info::TypeInfo;
use crate::value::{SearchRow, Value};

pub type R<T> = Result<T, DbException>;

/// `Constants.MAIN_SCHEMA_ID` / `SCHEMA_MAIN`.
pub const MAIN_SCHEMA: &str = "PUBLIC";
/// `Constants.BUILD_ID` as `SET CREATE_BUILD`.
const CREATE_BUILD: i32 = 230;
/// `Constants.INITIAL_LOCK_TIMEOUT`.
pub const INITIAL_LOCK_TIMEOUT: i32 = 2000;
/// The `SYS` table (`Database.meta`) in [`Database::session_locks`].
pub const META_LOCK: i32 = -1;

/// What `INFORMATION_SCHEMA.SESSIONS` shows of a session other than the one asking (`SessionLocal` fields that
/// another session's command reads in H2): kept up to date by the session itself (see
/// [`Database::command_started`], [`Database::command_ended`]).
#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub user: String,
    /// `NetworkConnectionInfo.getServer()`: `tcp://host:port` of the TCP server, none for an embedded session.
    pub server: Option<String>,
    /// `NetworkConnectionInfo.getClient()`: `address:port` of the client.
    pub client_addr: Option<String>,
    /// `NetworkConnectionInfo.getClientInfo()`.
    pub client_info: Option<String>,
    pub session_start: crate::value::Value,
    pub isolation_level: crate::mvstore::tx::IsolationLevel,
    /// The session's transaction as the last command or operation left it.
    pub tx: Option<Tx>,
    /// The running command's SQL and start (`SessionLocal.getCurrentCommand`).
    pub statement: Option<(String, crate::value::Value)>,
    /// The SQL and start of the command that ran last, which a parked statement is again.
    pub last: Option<(String, crate::value::Value)>,
    /// A statement parked for a lock keeps its start through its retries.
    pub parked: bool,
    /// `SessionLocal.getCommandStartOrEnd` of a session between commands.
    pub sleep_since: crate::value::Value,
}

/// `Table.READ_LOCK`, `WRITE_LOCK`, `EXCLUSIVE_LOCK`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockType {
    Read,
    Write,
    Exclusive,
}

impl LockType {
    /// `MVTable.lockTypeToString`.
    pub fn name(self) -> &'static str {
        match self {
            LockType::Read => "shared read",
            LockType::Write => "shared write",
            LockType::Exclusive => "exclusive",
        }
    }
}

/// A table lock request (`MVTable.lock(session, lockType)`) that found the table locked by another session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableLockRequest {
    pub table: i32,
    pub lock_type: LockType,
}

/// A session waiting for a table lock (`SessionLocal.setWaitForLock(table, thread)`), with what a deadlock's details
/// say of it.
#[derive(Clone, Debug)]
pub struct TableWait {
    pub request: TableLockRequest,
    /// `SessionLocal.toString()`: `#<serialId> (user: <name>, <state>)`.
    pub session: String,
    /// The waiting thread's name.
    pub thread: String,
    /// The order the waits began in ([`Database::next_wait_seq`]); kept while the session goes on waiting for the
    /// same table.
    pub seq: u64,
}

/// Converts storage errors to the SQL error H2 reports for them (`Store.convertMVStoreException`).
pub fn store_error(e: crate::mvstore::MvStoreError) -> DbException {
    let code = e.code;
    match code {
        crate::mvstore::error::ERROR_TRANSACTION_LOCKED => {
            DbException::get(message::CONCURRENT_UPDATE_1, &[&e.to_string()])
        }
        crate::mvstore::error::ERROR_TRANSACTIONS_DEADLOCK => DbException::get(message::DEADLOCK_1, &[&e.to_string()]),
        // a write that reached a read only store before `Database.checkWritingAllowed` could refuse it (H2 refuses
        // earlier, in the DDL and DML code): the same answer
        crate::mvstore::error::ERROR_WRITING_FAILED if e.to_string().contains("This store is read-only") => {
            DbException::get(message::DATABASE_IS_READ_ONLY, &[])
        }
        // Store.convertMVStoreException: a store closed (by a panic after a failed write, or `closeImmediately`)
        crate::mvstore::error::ERROR_CLOSED => DbException::get(message::DATABASE_IS_CLOSED, &[]),
        // GENERAL_ERROR_1 carries the exception's `toString()`: its class name, then the message (error code 0 stands
        // for the `IllegalArgumentException`s, whose text is left as it was)
        _ if code != 0 => {
            DbException::get(message::GENERAL_ERROR_1, &[&format!("org.h2.mvstore.MVStoreException: {e}")])
        }
        _ => DbException::get(message::GENERAL_ERROR_1, &[&e.to_string()]),
    }
}

trait StoreResult<T> {
    fn db(self) -> R<T>;
}

impl<T> StoreResult<T> for crate::mvstore::error::Result<T> {
    fn db(self) -> R<T> {
        self.map_err(store_error)
    }
}

/// `org.h2.schema.Schema`: name → object id maps per object kind.
#[derive(Clone, Debug, Default)]
pub struct Schema {
    pub id: i32,
    pub name: String,
    pub tables: BTreeMap<String, i32>,
    pub indexes: BTreeMap<String, i32>,
    pub constraints: BTreeMap<String, i32>,
    pub sequences: BTreeMap<String, i32>,
    pub domains: BTreeMap<String, i32>,
    /// Views share the table namespace (`Schema.tablesAndViews`); kept apart from `tables`.
    pub views: BTreeMap<String, i32>,
    pub constants: BTreeMap<String, i32>,
    /// `Schema.synonyms`.
    pub synonyms: BTreeMap<String, i32>,
    /// `Schema.functionsAndAggregates`: function aliases and user aggregates share the namespace
    /// ([`Database::function_ref`] tells them apart).
    pub functions: BTreeMap<String, i32>,
    /// `Schema.triggers`.
    pub triggers: BTreeMap<String, i32>,
    pub comment: Option<String>,
    /// The owner (a user name); `None` for the system schemas, which have no SYS row.
    pub owner: Option<String>,
}

/// Identifies a schema object for the meta operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectRef {
    Table(i32),
    Index(i32),
    Constraint(i32),
    Setting(i32),
    User(i32),
    Sequence(i32),
    /// A schema, by its id.
    Schema(i32),
    Domain(i32),
    View(i32),
    Comment(i32),
    Role(i32),
    Right(i32),
    Constant(i32),
    Synonym(i32),
    FunctionAlias(i32),
    Trigger(i32),
    UserAggregate(i32),
}

pub struct Database {
    /// `databaseName`: the path without `.mv.db`.
    pub name: String,
    /// `databaseShortName` (`KEYCLOAKDB`).
    pub short_name: String,
    pub file: PathBuf,
    /// `persistent`: false for `mem:` databases, whose store has no file.
    pub persistent: bool,
    pub store: std::mem::ManuallyDrop<TransactionStore>,
    object_ids: crate::util::bitset::BitSet,
    pub schemas: BTreeMap<String, Schema>,
    pub tables: HashMap<i32, Table>,
    /// The store was closed ([`Database::close`]).
    closed: bool,
    /// `Database.defaultNullOrdering`: 0 LOW, 1 HIGH, 2 FIRST, 3 LAST (`SET DEFAULT_NULL_ORDERING`).
    pub default_null_ordering: u8,
    /// The key of the existing row the last duplicate key error found (`DbException.getSource()` for
    /// `Insert.handleOnDuplicate`).
    pub duplicate_row_key: Option<i64>,
    /// `referentialIntegrity` (SET REFERENTIAL_INTEGRITY; not persisted).
    pub referential_integrity: bool,
    /// `optimizeReuseResults` (SET OPTIMIZE_REUSE_RESULTS; not persisted; default on).
    pub optimize_reuse_results: bool,
    /// `Database.maxMemoryRows` (SET MAX_MEMORY_ROWS; default `SysProperties.MAX_MEMORY_ROWS`): the batch size of
    /// CREATE INDEX on a table with rows.
    pub max_memory_rows: i32,
    /// `Store.temporaryMapId`: the counter of `nextTemporaryMapName`.
    temporary_map_id: i64,
    /// `Prepared.persistedObjectId` of the `SYS` record being replayed (0: none; negative: used).
    pub persisted_object_id: i32,
    /// `Database.powerOffCount` (feature `fault-injection`): 0 off, `n > 1` operations left before the simulated
    /// power failure, -1 failed already.
    #[cfg(feature = "fault-injection")]
    power_off_count: i32,
    /// Roles other than PUBLIC, by name.
    pub roles: BTreeMap<String, crate::schema::Role>,
    /// Constants by id.
    pub constants: HashMap<i32, crate::schema::Constant>,
    /// Table synonyms by id.
    pub synonyms: HashMap<i32, crate::schema::Synonym>,
    /// Function aliases by id.
    pub function_aliases: HashMap<i32, crate::schema::FunctionAlias>,
    /// User aggregates by id.
    pub user_aggregates: HashMap<i32, crate::schema::UserAggregate>,
    /// Triggers by id.
    pub triggers: HashMap<i32, crate::schema::TriggerObject>,
    /// The triggers in the order they were added to their tables (`Table.triggers`).
    pub trigger_order: Vec<i32>,
    /// `allowBuiltinAliasOverride` (SET BUILTIN_ALIAS_OVERRIDE; not persisted).
    pub allow_builtin_alias_override: bool,
    /// `Database.ignoreCase`: `SET IGNORECASE`.
    pub ignore_case: bool,
    /// `Database.rights`, by id.
    pub rights: BTreeMap<i32, crate::schema::Right>,
    /// `SessionLocal.lastIdentity`, by session id.
    pub last_identity: HashMap<i32, crate::value::Value>,
    /// `SessionLocal.locks`, by session id, in lock order: the tables the session locked for writing ([`META_LOCK`]
    /// for the `SYS` table, `lockMeta`), and for reading too under `LOCK_MODE 0`, held until its transaction ends;
    /// with whether the session holds the table exclusively (`MVTable.lockExclusiveSession`).
    pub session_locks: HashMap<i32, Vec<(i32, bool)>>,
    /// The table lock request that last found its table locked by another session ([`Database::lock_exclusive`],
    /// [`Database::lock_table`], [`Database::lock_table_read`]), for a caller that waits for it.
    pub table_lock_conflict: Option<TableLockRequest>,
    /// `SessionLocal.getWaitForLock()`: by session id, the table lock a session waits for (registered by a caller
    /// that waits, the TCP server), which [`Database::check_table_deadlock`] follows.
    pub table_waits: HashMap<i32, TableWait>,
    /// The next [`TableWait::seq`].
    pub next_wait_seq: u64,
    /// By session, the table it waits for and the [`TableWait::seq`] of that wait: kept while the wait is registered
    /// again on each poll, dropped when the wait is over for good ([`Database::leave_table_queues`]).
    pub table_wait_since: HashMap<i32, (i32, u64)>,
    /// `MVTable.waitingSessions`, by table: the sessions waiting for a lock of the table, first come first. Only a
    /// caller that waits (the TCP server) fills it, so an embedded session never queues.
    pub table_queues: HashMap<i32, VecDeque<i32>>,
    /// `Database.userSessions`, as far as `INFORMATION_SCHEMA.SESSIONS` shows them, by session id.
    pub session_infos: BTreeMap<i32, SessionInfo>,
    /// The sessions `ABORT_SESSION` closed from outside ([`Database::abort_session`]): their next operation finds
    /// the session closed, and closing them does nothing more.
    pub aborted: std::collections::HashSet<i32>,
    /// By session id, the transaction a trigger's COMMIT or ROLLBACK left the session in, with the one it ended
    /// (see `SessionState::transaction`): the statement that fired the trigger goes on in the new one.
    pub trigger_transactions: HashMap<i32, (Tx, Tx)>,
    /// By session id, `(trigger depth, autoCommit, autoCommitAtTransactionEnd)` as triggers of the running statement
    /// left them (their COMMIT / ROLLBACK after BEGIN); the session state of that depth takes them at the statement's
    /// end (`SessionState::end_statement`).
    pub trigger_auto_commit: HashMap<i32, (u32, bool, bool)>,
    pub indexes: HashMap<i32, Index>,
    pub constraints: HashMap<i32, Constraint>,
    pub sequences: HashMap<i32, Sequence>,
    pub domains: HashMap<i32, crate::schema::Domain>,
    pub views: HashMap<i32, crate::schema::View>,
    /// Views as the data change statements that write them see them (`TableView` as a `Table`: nullable columns
    /// of the query's types, no defaults, indexes or constraints), by view id; [`Database::table`] answers them.
    /// Set when such a statement is prepared ([`Database::set_view_table`]).
    pub view_tables: HashMap<i32, Table>,
    /// `Comment` objects, by id.
    pub comments: HashMap<i32, crate::schema::Comment>,
    /// `ConstraintCheck.expr`: check expressions resolved when the constraint was created, with the meta
    /// modification id they were resolved at (a later schema change makes them stale).
    pub check_exprs: HashMap<i32, (i64, crate::command::query::Ex)>,
    /// `SessionLocal.currentValueFor`, by session id and sequence id.
    pub current_value_for: HashMap<(i32, i32), Value>,
    /// A command run only for its result columns (`Command.getMetaData` over TCP): sequences do not advance.
    pub describe_only: bool,
    /// `SessionLocal.getRandom()` by session id (RAND).
    pub randoms: HashMap<i32, crate::expression::builtin::JavaRandom>,
    pub settings: BTreeMap<String, Setting>,
    pub users: BTreeMap<String, User>,
    /// `meta` (`SYS`, table id 0): its row map; the `SYS_ID` delegate index keys rows by `ID`.
    pub meta_map: MapId,
    temporary_unique_names: HashSet<String>,
    next_session_id: i32,
    next_temp_table_id: i64,
    modification_data_id: i64,
    modification_meta_id: i64,
    pub starting: bool,
    pub session_count: usize,
    /// The session whose command is running (set at the entry of `prepare` / `update` / `query`): `find_table`
    /// answers its local temporary tables too (`Schema.findTableOrView` asks `session.findLocalTempTable`).
    pub current_session: i32,
    /// `MVTable.changesUntilAnalyze` and `nextAnalyze` per table (`ANALYZE_AUTO`), created on a table's first change.
    pub analyze_counters: HashMap<i32, (i32, i32)>,
    /// `SessionLocal.tablesToAnalyze` per session id, in marking order: analyzed when the session's transaction commits.
    pub tables_to_analyze: HashMap<i32, Vec<i32>>,
    /// `SessionLocal.localTempTables`: session id -> table name -> table id. These tables are in no schema map and
    /// have no `SYS` row.
    pub temp_tables: HashMap<i32, HashMap<String, i32>>,
    /// `SessionLocal.viewIndexCache` of every session.
    pub view_indexes: std::cell::RefCell<crate::command::query::ViewIndexes>,
    /// The `SessionLocal.modificationId` increments of `addLocalTempTable` / `removeLocalTempTable`, by session id
    /// (the rest of the counter is [`crate::engine::session::SessionState::modification_id`]).
    pub temp_table_modifications: HashMap<i32, i32>,
    /// `remoteSettingsId`: incremented by the settings a remote client keeps (`setMode`), so every TCP session
    /// answers `STATUS_OK_STATE_CHANGED` once.
    pub remote_settings_id: i64,
    /// The ids of local temporary tables and of their indexes and constraints (no `SYS` rows either).
    pub temp_object_ids: std::collections::HashSet<i32>,
    /// `SessionLocal.localTempTableIndexes` / `localTempTableConstraints`: session id -> name -> id of the indexes
    /// and constraints of that session's local temporary tables (in no schema map: two sessions may use one name).
    pub temp_index_names: HashMap<i32, HashMap<String, i32>>,
    pub temp_constraint_names: HashMap<i32, HashMap<String, i32>>,
    /// The session that owns a local temporary table's index or constraint, by object id.
    temp_child_owner: HashMap<i32, i32>,
    pub close_delay: i32,
    /// `Database.deleteFilesOnDisconnect` (`DROP ALL OBJECTS DELETE FILES`).
    pub delete_files_on_disconnect: bool,
    /// `Database.allowLiterals`: `SET ALLOW_LITERALS` (0 NONE, 1 NUMBERS, 2 ALL).
    pub allow_literals: i32,
    /// `Database.defaultTableType` (`Table.TYPE_CACHED` 0, `TYPE_MEMORY` 1).
    pub default_table_type: i32,
    /// `Database.queryStatistics`: `SET QUERY_STATISTICS`, not persisted.
    pub query_statistics: bool,
    /// `Database.queryStatisticsMaxEntries` (`SET QUERY_STATISTICS_MAX_ENTRIES`, default 100).
    pub query_statistics_max_entries: i32,
    /// `Database.queryStatisticsData`, created on first use while the statistics are on.
    pub query_statistics_data: Option<crate::engine::query_statistics::QueryStatisticsData>,
    /// `compactMode` of a `SHUTDOWN` that ran in this database (`setExclusiveSession` succeeded): the session that
    /// ran it closes the database once the statement is over ([`Database::close`]).
    pub shutdown: Option<crate::command::ast::ShutdownMode>,
    pub lock_timeout: i32,
    /// The sessions a `SHUTDOWN` suspended while their statement waited for a lock (`SessionLocal.suspend`): each
    /// ends with `DATABASE_IS_IN_EXCLUSIVE_MODE` and closes, then leaves this set ([`Database::finish_suspended`]).
    pub suspended: HashSet<i32>,
    /// `Database.exclusiveSession`: the session that has the database to itself (`SET EXCLUSIVE 1|2`); the others'
    /// statements wait for it and no new session can open.
    pub exclusive_session: Option<i32>,
    /// `DbSettings.queryCacheSize` (`QUERY_CACHE_SIZE`, default 8): the size of each session's query cache, from
    /// the URL of the connection that opened the database.
    pub query_cache_size: i32,
    /// `Database.dbSettings`: the database settings of the URL that opened the database.
    pub db_settings: crate::engine::db_settings::DbSettings,
    /// `Database.ignoreCatalogs`: `IGNORE_CATALOGS` of that URL, then `SET IGNORE_CATALOGS`.
    pub ignore_catalogs: bool,
    /// `mode` (`SET MODE`; not persisted).
    pub mode: &'static crate::engine::mode::Mode,
    /// `compareMode`: `SET COLLATION`.
    pub compare_mode: std::sync::Arc<crate::value::compare_mode::CompareMode>,
    /// Object ids released by sessions' committed transactions are freed at transaction end.
    pub url: String,
    pub user_name: String,
    /// `Database.backgroundException`: a failure of the store's own thread, thrown by the next commit.
    background_exception: std::sync::Mutex<Option<DbException>>,
}

impl Database {
    /// `new Database(ci, cipher)` for a database that does not exist yet, followed by the master user creation
    /// of `Engine.openSession`.
    pub fn create(name: &str, url: &str, user: &str, user_password_hash: &[u8]) -> R<Database> {
        Self::create_with(name, url, user, user_password_hash, Default::default())
    }

    /// [`Database::create`] with the database settings of the URL that opens it.
    pub fn create_with(
        name: &str,
        url: &str,
        user: &str,
        user_password_hash: &[u8],
        settings: crate::engine::db_settings::DbSettings,
    ) -> R<Database> {
        let file = PathBuf::from(format!("{name}.mv.db"));
        if !is_in_memory(name) && !on_file_layer(name) {
            if file.exists() {
                return Err(DbException::internal("the database file exists: open it"));
            }
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)
                    .map_err(|e| DbException::get(message::IO_EXCEPTION_1, &[&e.to_string()]))?;
            }
        }
        let mut db = Self::with_store(name, url, user, file, settings)?;
        // store.getTransactionStore().init(lobSession)
        db.store.init().db()?;
        // meta = mainSchema.createTable(SYS): MVPrimaryIndex opens table.0 in a transaction of its own
        db.meta_map = db.create_row_map(0, 4, true)?;
        // SYS_ID: a primary key on the INTEGER column ID (MVDelegateIndex, no map of its own)
        db.object_ids.set(0);
        db.store.end_leftover_transactions().db()?;
        db.starting = false;
        // SET CREATE_BUILD in a new database (system session)
        let id = db.allocate_object_id();
        let sys =
            db.store.begin_with(INITIAL_LOCK_TIMEOUT, 1, crate::mvstore::tx::IsolationLevel::ReadCommitted).db()?;
        db.settings.insert(
            "CREATE_BUILD".to_string(),
            Setting { id, name: "CREATE_BUILD".to_string(), int_value: CREATE_BUILD, string_value: None },
        );
        db.add_meta(sys, ObjectRef::Setting(id))?;
        // lobStorage = new LobStorageMap(this)
        db.create_lob_maps(sys)?;
        db.commit_system(sys)?;
        // `if (persistent) setWriteDelay(writeDelay)`, the end of `new Database(ci, cipher)`
        db.start_background_writer_on_open();
        // Engine.openSession: the master user
        let id = db.allocate_object_id();
        let sys =
            db.store.begin_with(INITIAL_LOCK_TIMEOUT, 1, crate::mvstore::tx::IsolationLevel::ReadCommitted).db()?;
        // User.setUserPasswordHash
        let (salt, password_hash) = if user_password_hash.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let mut salt = vec![0u8; 8];
            match FIXED_USER_SALT.with(|c| c.get()) {
                Some(fixed) => salt.copy_from_slice(&fixed),
                None => crate::util::random::fill(&mut salt),
            }
            let hash = crate::util::sha256::hash_with_salt(user_password_hash, &salt);
            (salt, hash)
        };
        db.users.insert(
            user.to_string(),
            User { id, name: user.to_string(), admin: true, salt, password_hash, comment: None },
        );
        db.add_meta(sys, ObjectRef::User(id))?;
        // jar (3rd write of a new database failing): this write runs in the store's own thread, the failure is recorded
        // (`Store`'s exception handler -> `setBackgroundException`) and the session's next commit throws it
        if let Err(e) = db.commit_system(sys) {
            if e.error_code != message::GENERAL_ERROR_1 {
                return Err(e);
            }
            db.set_background_exception(e);
        }
        Ok(db)
    }

    /// `new Database(ci, cipher)` for a database file that exists: the store is opened (recovering it if it was
    /// not closed cleanly), then `executeMeta` replays the `SYS` records in H2's order with their persisted ids.
    pub fn open(name: &str, url: &str, user: &str) -> R<Database> {
        Self::open_with(name, url, user, Default::default())
    }

    /// [`Database::open`] with the database settings of the URL that opens it.
    pub fn open_with(name: &str, url: &str, user: &str, settings: crate::engine::db_settings::DbSettings) -> R<Database> {
        let file = PathBuf::from(format!("{name}.mv.db"));
        let mut db = Self::with_store(name, url, user, file, settings)?;
        db.store.init().db()?;
        db.meta_map = db.create_row_map(0, 4, true)?;
        db.object_ids.set(0);
        db.execute_meta()?;
        db.store.end_leftover_transactions().db()?;
        db.starting = false;
        let sys =
            db.store.begin_with(INITIAL_LOCK_TIMEOUT, 1, crate::mvstore::tx::IsolationLevel::ReadCommitted).db()?;
        // set CREATE_BUILD in a database that has none
        if !db.is_read_only() && !db.settings.contains_key("CREATE_BUILD") {
            let id = db.allocate_object_id();
            db.settings.insert(
                "CREATE_BUILD".to_string(),
                Setting { id, name: "CREATE_BUILD".to_string(), int_value: CREATE_BUILD, string_value: None },
            );
            db.add_meta(sys, ObjectRef::Setting(id))?;
        }
        db.create_lob_maps(sys)?;
        db.commit_system(sys)?;
        // `if (persistent) setWriteDelay(writeDelay)`, the end of `new Database(ci, cipher)`
        db.start_background_writer_on_open();
        Ok(db)
    }

    /// `executeMeta()`: settings, users, schemas first; domains (retried while they depend on each other);
    /// sequences, tables, views and indexes; constraints (primary keys and unique ones before the others); the
    /// rest. Each group by H2's create order, then id.
    fn execute_meta(&mut self) -> R<()> {
        crate::value::compare_mode::set_current(&self.compare_mode);
        crate::engine::db_settings::set_current(&self.db_settings);
        crate::command::information_schema::set_old(false);
        crate::value::codec::set_default_null_ordering(self.default_null_ordering);
        use crate::engine::session::SessionState;
        use crate::schema::object_type as ot;
        let tx =
            self.store.begin_with(INITIAL_LOCK_TIMEOUT, 1, crate::mvstore::tx::IsolationLevel::ReadCommitted).db()?;
        let records = self.meta_records(tx)?;
        self.store.commit(tx).db()?;
        let (mut first, mut domains, mut middle, mut constraints, mut last) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (id, _head, object_type, sql) in records {
            self.object_ids.set(id as usize);
            let r = (id, object_type, sql);
            match object_type {
                ot::SETTING | ot::USER | ot::SCHEMA | ot::FUNCTION_ALIAS => first.push(r),
                ot::DOMAIN => domains.push(r),
                ot::SEQUENCE | ot::CONSTANT | ot::TABLE_OR_VIEW | ot::INDEX => middle.push(r),
                ot::CONSTRAINT => constraints.push(r),
                _ => last.push(r),
            }
        }
        // MetaRecord.getCreateOrder
        let order = |t: i32| match t {
            ot::SETTING => 0,
            ot::USER => 1,
            ot::SCHEMA => 2,
            ot::FUNCTION_ALIAS => 3,
            ot::DOMAIN => 4,
            ot::SEQUENCE => 5,
            ot::CONSTANT => 6,
            ot::TABLE_OR_VIEW => 7,
            ot::INDEX => 8,
            ot::CONSTRAINT => 9,
            ot::TRIGGER => 10,
            ot::SYNONYM => 11,
            ot::ROLE => 12,
            ot::RIGHT => 13,
            ot::AGGREGATE => 14,
            _ => 15,
        };
        for list in [&mut first, &mut middle, &mut last] {
            list.sort_by_key(|r| (order(r.1), r.0));
        }
        let mut s = SessionState::system(1);
        let p = s.provider(self.mode);
        crate::util::date_time::with_provider(p, || -> R<()> {
            let execute = |db: &mut Database, s: &mut SessionState, id: i32, sql: &str| -> R<()> {
                let c = crate::command::prepare(db, s, sql).map_err(|e| e.add_sql(sql))?;
                db.persisted_object_id = id;
                let r = crate::command::update(db, s, &c, &[]).map_err(|e| e.add_sql(sql));
                db.persisted_object_id = 0;
                r.map(|_| ())
            };
            for (id, _, sql) in &first {
                execute(self, &mut s, *id, sql)?;
            }
            // domains may depend on other domains
            let mut pending = domains;
            while !pending.is_empty() {
                let mut failed = Vec::new();
                let mut error = None;
                let count = pending.len();
                for (id, t, sql) in pending {
                    if let Err(e) = execute(self, &mut s, id, &sql) {
                        error.get_or_insert(e);
                        failed.push((id, t, sql));
                    }
                }
                if let Some(e) = error {
                    if failed.len() == count {
                        return Err(e);
                    }
                }
                pending = failed;
            }
            for (id, _, sql) in &middle {
                execute(self, &mut s, *id, sql)?;
            }
            // prepare, then create primary keys and unique constraints before the others (CONSTRAINTS_COMPARATOR)
            let mut prepared = Vec::new();
            for (id, _, sql) in constraints.drain(..) {
                let c = crate::command::prepare(self, &mut s, &sql).map_err(|e| e.add_sql(&sql))?;
                let unique = matches!(
                    &c.parsed.statement,
                    crate::command::ast::Statement::AddConstraint(a)
                        if matches!(a.kind, crate::command::ast::ConstraintKind::PrimaryKey { .. }
                            | crate::command::ast::ConstraintKind::Unique { .. })
                );
                prepared.push((!unique, id, sql, c));
            }
            prepared.sort_by_key(|p| (p.0, p.1));
            for (_, id, sql, c) in prepared {
                self.persisted_object_id = id;
                let r = crate::command::update(self, &mut s, &c, &[]).map_err(|e| e.add_sql(&sql));
                self.persisted_object_id = 0;
                r?;
            }
            for (id, _, sql) in &last {
                execute(self, &mut s, *id, sql)?;
            }
            Ok(())
        })?;
        s.commit(self, true)?;
        Ok(())
    }

    /// The database object without its maps (`Database` fields before `open`).
    fn with_store(
        name: &str,
        url: &str,
        user: &str,
        file: PathBuf,
        db_settings: crate::engine::db_settings::DbSettings,
    ) -> R<Database> {
        let config = StoreConfig {
            page_split_size: 4096,
            versions_to_keep: 0,
            read_only: db_settings.read_only && !is_in_memory(name),
            ..StoreConfig::default()
        };
        let persistent = !is_in_memory(name);
        // Store.convertMVStoreException: a file another store has locked is DATABASE_ALREADY_OPEN_1, one that cannot
        // be read or written IO_EXCEPTION_1, both naming the file
        let mut mv = if persistent { open_store(name, &file, config) } else { MvStore::open_in_memory(name, config) }
            .map_err(|e| match e.code {
                crate::mvstore::error::ERROR_FILE_LOCKED => {
                    DbException::get(message::DATABASE_ALREADY_OPEN_1, &[&file.display().to_string()])
                }
                // ERROR_READING_FAILED and ERROR_WRITING_FAILED (a write that fails while the store opens)
                crate::mvstore::error::ERROR_READING_FAILED | crate::mvstore::error::ERROR_WRITING_FAILED => {
                    DbException::get(message::IO_EXCEPTION_1, &[&store_file_name(name, &file)])
                }
                _ => store_error(e),
            })?;
        mv.set_versions_to_keep(0);
        let store = TransactionStore::new(mv, DataType::Value, INITIAL_LOCK_TIMEOUT).db()?;
        // Database.getShortName: the name's last part, converted as unquoted identifiers are
        let short_name = {
            let n = name.rsplit(['/', '\\', ':']).next().unwrap_or("UNNAMED");
            let n = if n.is_empty() { "UNNAMED" } else { n };
            if db_settings.database_to_upper {
                crate::util::string_utils::to_upper_english(n)
            } else if db_settings.database_to_lower {
                crate::util::string_utils::to_lower_english(n)
            } else {
                n.to_string()
            }
        };
        let main = db_settings.sys_identifier(MAIN_SCHEMA);
        let mut schemas = BTreeMap::new();
        schemas.insert(main.clone(), Schema { id: 0, name: main, ..Schema::default() });
        let db = Database {
            name: name.to_string(),
            short_name,
            file,
            persistent,
            store: std::mem::ManuallyDrop::new(store),
            object_ids: crate::util::bitset::BitSet::new(),
            schemas,
            tables: HashMap::new(),
            persisted_object_id: 0,
            #[cfg(feature = "fault-injection")]
            power_off_count: INITIAL_POWER_OFF_COUNT.load(std::sync::atomic::Ordering::Relaxed),
            referential_integrity: true,
            optimize_reuse_results: true,
            max_memory_rows: default_max_memory_rows(),
            temporary_map_id: 0,
            duplicate_row_key: None,
            closed: false,
            default_null_ordering: 0,
            roles: BTreeMap::new(),
            rights: BTreeMap::new(),
            constants: HashMap::new(),
            synonyms: HashMap::new(),
            function_aliases: HashMap::new(),
            user_aggregates: HashMap::new(),
            triggers: HashMap::new(),
            trigger_order: Vec::new(),
            allow_builtin_alias_override: false,
            ignore_case: false,
            last_identity: HashMap::new(),
            session_locks: HashMap::new(),
            table_lock_conflict: None,
            table_waits: HashMap::new(),
            next_wait_seq: 0,
            table_wait_since: HashMap::new(),
            table_queues: HashMap::new(),
            session_infos: BTreeMap::new(),
            aborted: std::collections::HashSet::new(),
            trigger_transactions: HashMap::new(),
            trigger_auto_commit: HashMap::new(),
            indexes: HashMap::new(),
            constraints: HashMap::new(),
            sequences: HashMap::new(),
            domains: HashMap::new(),
            view_tables: HashMap::new(),
            views: HashMap::new(),
            comments: HashMap::new(),
            check_exprs: HashMap::new(),
            current_value_for: HashMap::new(),
            describe_only: false,
            randoms: HashMap::new(),
            settings: BTreeMap::new(),
            users: BTreeMap::new(),
            meta_map: MapId(0),
            temporary_unique_names: HashSet::new(),
            // system session 1, LOB session 2
            next_session_id: 2,
            next_temp_table_id: 0,
            modification_data_id: 0,
            modification_meta_id: 0,
            query_cache_size: db_settings.query_cache_size,
            ignore_catalogs: db_settings.ignore_catalogs,
            db_settings,
            starting: true,
            session_count: 0,
            current_session: 0,
            analyze_counters: HashMap::new(),
            tables_to_analyze: HashMap::new(),
            temp_tables: HashMap::new(),
            view_indexes: Default::default(),
            temp_table_modifications: HashMap::new(),
            remote_settings_id: 0,
            temp_object_ids: std::collections::HashSet::new(),
            temp_index_names: HashMap::new(),
            temp_constraint_names: HashMap::new(),
            temp_child_owner: HashMap::new(),
            // H2's default: the last session closes the database, a `mem:` one included (the URL's DB_CLOSE_DELAY=-1 or
            // SET DB_CLOSE_DELAY -1 keeps it)
            close_delay: 0,
            delete_files_on_disconnect: false,
            allow_literals: 2,
            default_table_type: 0,
            query_statistics: false,
            query_statistics_max_entries: 100,
            query_statistics_data: None,
            shutdown: None,
            lock_timeout: INITIAL_LOCK_TIMEOUT,
            suspended: HashSet::new(),
            exclusive_session: None,
            mode: crate::engine::mode::Mode::regular(),
            compare_mode: crate::value::compare_mode::CompareMode::off(),
            url: url.to_string(),
            user_name: user.to_string(),
            background_exception: std::sync::Mutex::new(None),
        };
        Ok(db)
    }

    /// `LobStorageMap(database)`: `lobMap`, `tempLobMap`, `lobRef`, `lobData`.
    fn create_lob_maps(&mut self, tx: Tx) -> R<()> {
        let _ = tx;
        self.store.open_registered_map("lobMap", DataType::Long, DataType::BlobMeta).db()?;
        self.store.open_registered_map("tempLobMap", DataType::Long, DataType::ByteArray).db()?;
        self.store.open_registered_map("lobRef", DataType::BlobReference, DataType::NullValue).db()?;
        self.store.open_registered_map("lobData", DataType::Long, DataType::ByteArray).db()?;
        Ok(())
    }

    /// `Database.createSession(user)`: the next session id.
    pub fn next_session_id(&mut self) -> i32 {
        self.next_session_id += 1;
        self.next_session_id
    }

    /// `mainSchema.getName()`: `sysIdentifier("PUBLIC")`.
    pub fn main_schema_name(&self) -> String {
        self.db_settings.sys_identifier(MAIN_SCHEMA)
    }

    pub fn main_schema(&self) -> &Schema {
        &self.schemas[&self.main_schema_name()]
    }

    pub fn schema(&self, name: &str) -> R<&Schema> {
        self.schema_entry(name).ok_or_else(|| DbException::get(message::SCHEMA_NOT_FOUND_1, &[name]))
    }

    /// `Database.findSchema(name)` (a case-insensitive map under `CASE_INSENSITIVE_IDENTIFIERS`).
    pub fn schema_entry(&self, name: &str) -> Option<&Schema> {
        // Database.schemas is a plain map, also under CASE_INSENSITIVE_IDENTIFIERS
        self.schemas.get(name)
    }

    fn schema_mut(&mut self, name: &str) -> R<&mut Schema> {
        self.schemas.get_mut(name).ok_or_else(|| DbException::get(message::SCHEMA_NOT_FOUND_1, &[name]))
    }

    /// `Prepared.getObjectId()`: the id the command's object was persisted with (`SYS` replay on open), once;
    /// otherwise a new one.
    pub fn object_id(&mut self) -> i32 {
        let id = self.persisted_object_id;
        if id > 0 {
            self.persisted_object_id = !id;
            return id;
        }
        self.allocate_object_id()
    }

    /// `allocateObjectId()`.
    pub fn allocate_object_id(&mut self) -> i32 {
        let i = self.object_ids.next_clear_bit(0);
        self.object_ids.set(i);
        i as i32
    }

    /// `releaseDatabaseObjectIds(ids)`.
    pub fn release_object_ids(&mut self, ids: &[i32]) {
        for &i in ids {
            self.object_ids.clear(i as usize);
        }
    }

    pub fn next_modification_data_id(&mut self) -> i64 {
        self.modification_data_id += 1;
        self.modification_data_id
    }

    pub fn modification_meta_id(&self) -> i64 {
        self.modification_meta_id
    }

    /// `getNextModificationMetaId()`.
    pub fn next_modification_meta_id(&mut self) -> i64 {
        self.modification_data_id += 1;
        self.modification_meta_id += 1;
        self.modification_meta_id - 1
    }

    /// `getTempTableName(baseName, session)`.
    pub fn temp_table_name(&mut self, base: &str, session_id: i32) -> String {
        let max = 256 - (7 + 11 * 2);
        let u: Vec<u16> = base.encode_utf16().collect();
        let base = if u.len() > max { String::from_utf16_lossy(&u[..max]) } else { base.to_string() };
        loop {
            let name = format!("{base}_COPY_{session_id}_{}", self.next_temp_table_id);
            self.next_temp_table_id += 1;
            if !self.main_schema().tables.contains_key(&name) {
                return name;
            }
        }
    }

    // ---------------------------------------------------------------------------------------------------
    // unique names (Schema.getUniqueName)

    fn unique_name(&mut self, owner_name: &str, existing: &dyn Fn(&str) -> bool, prefix: &str) -> String {
        let hash = crate::util::jstring::to_hex_string(crate::util::jstring::hash_code(owner_name));
        let mut b = prefix.to_string();
        for c in hash.chars() {
            b.push(c.to_ascii_uppercase());
            if !existing(&b) && self.temporary_unique_names.insert(b.clone()) {
                return b;
            }
        }
        b.push('_');
        let base_len = b.len();
        let mut i = 0;
        loop {
            b.truncate(base_len);
            b.push_str(&i.to_string());
            if !existing(&b) && self.temporary_unique_names.insert(b.clone()) {
                return b;
            }
            i += 1;
        }
    }

    /// `Schema.getUniqueConstraintName(session, table)`.
    pub fn unique_constraint_name(&mut self, schema: &str, table_name: &str) -> String {
        let mut names: HashSet<String> = self.schemas[schema].constraints.keys().cloned().collect();
        names.extend(self.temp_constraint_names.get(&self.current_session).into_iter().flat_map(|m| m.keys().cloned()));
        self.unique_name(table_name, &|n| names.contains(n), "CONSTRAINT_")
    }

    /// `Schema.getUniqueIndexName(session, table, prefix)`.
    pub fn unique_index_name(&mut self, schema: &str, table_name: &str, prefix: &str) -> String {
        let mut names: HashSet<String> = self.schemas[schema].indexes.keys().cloned().collect();
        names.extend(self.temp_index_names.get(&self.current_session).into_iter().flat_map(|m| m.keys().cloned()));
        self.unique_name(table_name, &|n| names.contains(n), prefix)
    }

    pub fn free_unique_name(&mut self, name: &str) {
        self.temporary_unique_names.remove(name);
    }

    pub fn reserve_unique_name(&mut self, name: &str) {
        self.temporary_unique_names.insert(name.to_string());
    }

    // ---------------------------------------------------------------------------------------------------
    // lookups

    /// `Schema.findTableOrView(session, name)`.
    pub fn find_table(&self, schema: &str, name: &str) -> Option<i32> {
        use crate::engine::db_settings::name_get;
        self.schema_entry(schema)
            .and_then(|s| name_get(&s.tables, name))
            .copied()
            .or_else(|| self.temp_tables.get(&self.current_session).and_then(|m| m.get(name)).copied())
    }

    /// `SessionLocal.addLocalTempTable`: the table `id` (already in `tables`) joins the session's local tables.
    pub fn add_local_temp_table(&mut self, session: i32, id: i32) {
        let name = self.tables[&id].name.clone();
        self.temp_tables.entry(session).or_default().insert(name, id);
        *self.temp_table_modifications.entry(session).or_default() += 1;
        self.temp_object_ids.insert(id);
    }

    /// The session that owns local temporary table `id`.
    pub(crate) fn local_temp_owner(&self, id: i32) -> Option<i32> {
        self.temp_tables.iter().find(|(_, m)| m.values().any(|&t| t == id)).map(|(s, _)| *s)
    }

    /// `SessionLocal.removeLocalTempTable` for every table of a closing session: each is dropped with its indexes
    /// and constraints.
    pub fn drop_local_temp_tables(&mut self, tx: Tx, session: i32) -> R<()> {
        let mut ids: Vec<i32> = self.temp_tables.get(&session).map(|m| m.values().copied().collect()).unwrap_or_default();
        ids.sort();
        let mut release = Vec::new();
        for id in ids {
            self.remove_schema_object(tx, ObjectRef::Table(id), &mut release)?;
        }
        self.temp_tables.remove(&session);
        Ok(())
    }

    /// Whether the object belongs to a local temporary table (its index or constraint), and so has no `SYS` row.
    fn register_temp_child(&mut self, obj: ObjectRef) -> bool {
        let table = match obj {
            ObjectRef::Table(id) => return self.temp_object_ids.contains(&id),
            ObjectRef::Index(i) => self.indexes[&i].table_id,
            ObjectRef::Constraint(c) => self.constraints[&c].table_id,
            _ => return false,
        };
        if self.temp_object_ids.contains(&table) {
            self.temp_object_ids.insert(obj_id(obj));
            return true;
        }
        false
    }

    /// `Schema.getSynonym(name)`.
    pub fn find_synonym(&self, schema: &str, name: &str) -> Option<i32> {
        self.schema_entry(schema).and_then(|s| crate::engine::db_settings::name_get(&s.synonyms, name)).copied()
    }

    /// `Schema.resolveTableOrView` past the tables and views: the table or view a synonym stands for
    /// (`TableSynonym.getSynonymFor`), as (schema, name).
    pub fn resolve_synonym(&self, schema: &str, name: &str) -> Option<(String, String)> {
        let k = &self.synonyms[&self.find_synonym(schema, name)?];
        Some((k.for_schema.clone(), k.for_name.clone()))
    }

    /// A materialized view by schema and name (`MaterializedView`: a name of the table namespace).
    pub fn find_matview(&self, schema: &str, name: &str) -> Option<i32> {
        self.find_synonym(schema, name).filter(|id| self.synonyms[id].query_sql.is_some())
    }

    /// `findComment(object)`: the comment object of a type name and quoted name.
    pub fn find_comment(&self, type_name: &str, quoted_name: &str) -> Option<i32> {
        self.comments.values().find(|c| c.type_name == type_name && c.quoted_name == quoted_name).map(|c| c.id)
    }

    /// `removeSchemaObject` / `removeDatabaseObject`: the object's comment goes with it.
    pub fn remove_comment_of(&mut self, tx: Tx, type_name: &str, quoted_name: &str, release: &mut Vec<i32>) -> R<()> {
        if let Some(id) = self.find_comment(type_name, quoted_name) {
            self.remove_meta(tx, id, release)?;
            self.comments.remove(&id);
        }
        Ok(())
    }

    /// The object an id of `Schema.functionsAndAggregates` names: a user aggregate or a function alias.
    pub fn function_ref(&self, id: i32) -> ObjectRef {
        if self.user_aggregates.contains_key(&id) { ObjectRef::UserAggregate(id) } else { ObjectRef::FunctionAlias(id) }
    }

    /// A view by schema and name.
    pub fn find_view(&self, schema: &str, name: &str) -> Option<i32> {
        self.schema_entry(schema).and_then(|s| crate::engine::db_settings::name_get(&s.views, name).copied())
    }

    pub fn table(&self, id: i32) -> &Table {
        match self.tables.get(&id) {
            Some(t) => t,
            None => &self.view_tables[&id],
        }
    }

    /// Whether `id` names a view (a data change statement's target written only through its INSTEAD OF
    /// triggers).
    pub fn is_view(&self, id: i32) -> bool {
        self.views.contains_key(&id)
    }

    /// The `Table` face of a view a data change statement writes: its columns as the view's query gives them.
    pub fn set_view_table(&mut self, id: i32, columns: &[(String, crate::value::type_info::TypeInfo)]) {
        let v = &self.views[&id];
        let columns = columns
            .iter()
            .enumerate()
            .map(|(i, (name, t))| {
                let mut c = crate::schema::Column::new(name, t.clone());
                c.column_id = i;
                c
            })
            .collect();
        let t = Table {
            id,
            schema: v.schema.clone(),
            name: v.name.clone(),
            columns,
            persist_indexes: false,
            persist_data: false,
            comment: None,
            indexes: Vec::new(),
            constraints: Vec::new(),
            sequences: Vec::new(),
            primary: crate::schema::PrimaryIndex {
                map: crate::mvstore::store::MapId(-1),
                main_index_column: None,
                last_key: 0,
            },
            check_foreign_key_constraints: false,
            global_temporary: false,
            on_commit_drop: false,
            on_commit_truncate: false,
        };
        self.view_tables.insert(id, t);
    }

    pub fn table_mut(&mut self, id: i32) -> &mut Table {
        self.tables.get_mut(&id).expect("table")
    }

    pub fn find_index(&self, schema: &str, name: &str) -> Option<i32> {
        self.schema_entry(schema)
            .and_then(|s| crate::engine::db_settings::name_get(&s.indexes, name))
            .copied()
            .or_else(|| self.temp_index_names.get(&self.current_session).and_then(|m| m.get(name)).copied())
    }

    pub fn find_constraint(&self, schema: &str, name: &str) -> Option<i32> {
        self.schema_entry(schema)
            .and_then(|s| crate::engine::db_settings::name_get(&s.constraints, name))
            .copied()
            .or_else(|| self.temp_constraint_names.get(&self.current_session).and_then(|m| m.get(name)).copied())
    }

    /// The map of local temporary indexes or constraints that holds `obj`, when it belongs to one.
    fn temp_child_map(&mut self, obj: ObjectRef, adding: bool) -> Option<&mut HashMap<String, i32>> {
        let (id, constraint, table) = match obj {
            ObjectRef::Index(i) => (i, false, self.indexes[&i].table_id),
            ObjectRef::Constraint(c) => (c, true, self.constraints[&c].table_id),
            _ => return None,
        };
        let owner = if adding {
            let owner = self.local_temp_owner(table)?;
            self.temp_child_owner.insert(id, owner);
            owner
        } else {
            *self.temp_child_owner.get(&id)?
        };
        let maps = if constraint { &mut self.temp_constraint_names } else { &mut self.temp_index_names };
        Some(maps.entry(owner).or_default())
    }

    pub fn find_sequence(&self, schema: &str, name: &str) -> Option<i32> {
        self.schema_entry(schema).and_then(|s| crate::engine::db_settings::name_get(&s.sequences, name)).copied()
    }

    /// `Sequence.flush(session)`: the SYS row with the margin, in `tx` when the session holds the meta lock,
    /// otherwise in a system session transaction committed at once.
    pub fn flush_sequence(&mut self, id: i32, tx: Option<Tx>) -> R<()> {
        if let Some(s) = self.sequences.get_mut(&id) {
            s.write_with_margin = true;
        }
        let r = match tx {
            Some(tx) => self.update_meta(tx, ObjectRef::Sequence(id)),
            None => (|| {
                let sys = self
                    .store
                    .begin_with(INITIAL_LOCK_TIMEOUT, 1, crate::mvstore::tx::IsolationLevel::ReadCommitted)
                    .db()?;
                self.update_meta(sys, ObjectRef::Sequence(id))?;
                self.commit_system(sys)
            })(),
        };
        if let Some(s) = self.sequences.get_mut(&id) {
            s.write_with_margin = false;
        }
        r
    }

    /// `Sequence.getNext(session)`, `session` being the transaction of the session asking.
    pub fn sequence_next(&mut self, id: i32, session: Tx) -> R<Value> {
        if self.describe_only {
            return self.sequences.get(&id).ok_or_else(|| DbException::internal("sequence"))?.cast(0);
        }
        let (v, needs_flush) = self.sequences.get_mut(&id).ok_or_else(|| DbException::internal("sequence"))?.next()?;
        if needs_flush {
            self.flush_sequence_for(id, session)?;
        }
        self.sequences[&id].cast(v)
    }

    /// `Sequence.flush(session)`: in the session's own transaction when it holds the meta lock
    /// (`isSysTableLockedBy(session)`), otherwise in the system session, which must not wait for that lock.
    pub fn flush_sequence_for(&mut self, id: i32, session: Tx) -> R<()> {
        let tx = self.sys_table_locked_by(session).then_some(session);
        self.flush_sequence(id, tx)
    }

    /// `isSysTableLockedBy(session)`: the session of `tx` holds the `SYS` table's exclusive lock.
    pub fn sys_table_locked_by(&self, tx: Tx) -> bool {
        let Ok(owner) = self.store.owner_id(tx) else { return false };
        self.session_locks.get(&owner).is_some_and(|l| l.iter().any(|(t, e)| *t == META_LOCK && *e))
    }

    /// `Database.close`: `Sequence.close()` (`flushWithoutMargin`) for every sequence.
    pub fn flush_sequences_without_margin(&mut self) -> R<()> {
        let ids: Vec<i32> = self.sequences.keys().copied().collect();
        for id in ids {
            let s = self.sequences.get_mut(&id).expect("sequence");
            if s.margin != s.base_value {
                s.margin = s.base_value;
                self.flush_sequence(id, None)?;
            }
        }
        Ok(())
    }

    /// `Table.findPrimaryKey()`.
    pub fn find_primary_key(&self, table_id: i32) -> Option<i32> {
        self.table(table_id).indexes.iter().copied().find(|i| self.indexes[i].index_type.primary_key)
    }

    // ---------------------------------------------------------------------------------------------------
    // meta (SYS)

    /// The `SYS` row of an object: `ID`, `HEAD`, `TYPE`, `SQL` (`MetaRecord.populateRowFromDBObject`).
    pub fn meta_row(&self, obj: ObjectRef) -> (i32, i32, String) {
        match obj {
            ObjectRef::Table(id) => (id, object_type::TABLE_OR_VIEW, self.tables[&id].get_create_sql(true)),
            ObjectRef::Index(id) => {
                let i = &self.indexes[&id];
                (id, object_type::INDEX, i.get_create_sql_for_copy(&self.tables[&i.table_id].sql(), &i.sql()))
            }
            ObjectRef::Constraint(id) => (id, object_type::CONSTRAINT, self.constraint_create_sql(id)),
            ObjectRef::Setting(id) => {
                let s = self.settings.values().find(|s| s.id == id).expect("setting");
                (id, object_type::SETTING, s.get_create_sql())
            }
            ObjectRef::User(id) => {
                let u = self.users.values().find(|u| u.id == id).expect("user");
                (id, object_type::USER, u.get_create_sql())
            }
            ObjectRef::Sequence(id) => (id, object_type::SEQUENCE, self.sequences[&id].get_create_sql()),
            ObjectRef::Domain(id) => (id, object_type::DOMAIN, self.domains[&id].get_create_sql()),
            ObjectRef::View(id) => (id, object_type::TABLE_OR_VIEW, self.views[&id].get_create_sql()),
            ObjectRef::Comment(id) => (id, object_type::COMMENT, self.comments[&id].get_create_sql()),
            ObjectRef::Role(id) => {
                let r = self.roles.values().find(|r| r.id == id).expect("role");
                (id, object_type::ROLE, r.get_create_sql(false))
            }
            ObjectRef::Right(id) => (id, object_type::RIGHT, self.right_create_sql(id)),
            ObjectRef::Constant(id) => (id, object_type::CONSTANT, self.constants[&id].get_create_sql()),
            ObjectRef::Synonym(id) => {
                // a MaterializedView is a Table: its SYS row is of the table or view type
                let k = &self.synonyms[&id];
                (id, if k.query_sql.is_some() { object_type::TABLE_OR_VIEW } else { object_type::SYNONYM }, k.get_create_sql())
            }
            ObjectRef::FunctionAlias(id) => {
                (id, object_type::FUNCTION_ALIAS, self.function_aliases[&id].get_create_sql())
            }
            ObjectRef::UserAggregate(id) => {
                (id, object_type::AGGREGATE, self.user_aggregates[&id].get_create_sql())
            }
            ObjectRef::Trigger(id) => {
                let t = &self.triggers[&id];
                (id, object_type::TRIGGER, t.get_create_sql(&self.trigger_target_sql(t.target)))
            }
            ObjectRef::Schema(id) => {
                let s = self.schemas.values().find(|s| s.id == id).expect("schema");
                let mut b = String::from("CREATE SCHEMA IF NOT EXISTS ");
                b.push_str(&quoted(&s.name));
                b.push_str(" AUTHORIZATION ");
                b.push_str(&quoted(s.owner.as_deref().unwrap_or("")));
                (id, object_type::SCHEMA, b)
            }
        }
    }

    /// `Right.getCreateSQL()`.
    pub fn right_create_sql(&self, id: i32) -> String {
        use crate::schema::RightObject;
        let r = &self.rights[&id];
        let mut b = String::from("GRANT ");
        if let Some(role) = &r.granted_role {
            b.push_str(&quoted(role));
        } else {
            b.push_str(&r.rights());
            match r.object {
                RightObject::Database => {}
                RightObject::Schema(sid) => {
                    b.push_str(" ON SCHEMA ");
                    let name = self.schemas.values().find(|s| s.id == sid).map(|s| s.name.clone()).unwrap_or_default();
                    b.push_str(&quoted(&name));
                }
                RightObject::Table(t) => {
                    b.push_str(" ON ");
                    b.push_str(&self.tables[&t].sql());
                }
                RightObject::View(v) => {
                    b.push_str(" ON ");
                    b.push_str(&self.views[&v].sql());
                }
            }
        }
        b.push_str(" TO ");
        b.push_str(&quoted(&r.grantee));
        b
    }

    /// Removes the rights granted on an object (`removeChildrenAndResources` of tables, views and schemas).
    pub fn remove_rights_on(&mut self, tx: Tx, object: crate::schema::RightObject, release: &mut Vec<i32>) -> R<()> {
        let ids: Vec<i32> =
            self.rights.values().filter(|r| r.granted_role.is_none() && r.object == object).map(|r| r.id).collect();
        for id in ids {
            self.remove_meta(tx, id, release)?;
            self.rights.remove(&id);
        }
        Ok(())
    }

    /// `Constraint.getCreateSQL()`.
    pub fn constraint_create_sql(&self, id: i32) -> String {
        let c = &self.constraints[&id];
        // ConstraintDomain.getCreateSQL
        if let ConstraintKind::Domain { domain, expression } = &c.kind {
            let mut b = format!("ALTER DOMAIN {} ADD CONSTRAINT {}", self.domains[domain].sql(), c.sql());
            if let Some(comment) = &c.comment {
                b.push_str(" COMMENT ");
                crate::util::string_utils::quote_string_sql(&mut b, comment);
            }
            b.push_str(" CHECK");
            b.push_str(&crate::expression::sql::enclosed(expression));
            b.push_str(" NOCHECK");
            return b;
        }
        let table = &self.tables[&c.table_id];
        self.constraint_create_sql_for_copy(c, &table.sql(), None, &c.sql(), true)
    }

    /// `getCreateSQLForCopy(forTable, [forRefTable,] quotedName[, internalIndex])`.
    pub fn constraint_create_sql_for_copy(
        &self,
        c: &Constraint,
        for_table_sql: &str,
        for_ref_table_sql: Option<&str>,
        quoted_name: &str,
        internal_index: bool,
    ) -> String {
        let table_sql = self.tables[&c.table_id].sql();
        let same_table = for_table_sql == table_sql;
        let mut b = format!("ALTER TABLE {for_table_sql} ADD CONSTRAINT {quoted_name}");
        if let Some(comment) = &c.comment {
            b.push_str(" COMMENT ");
            crate::util::string_utils::quote_string_sql(&mut b, comment);
        }
        match &c.kind {
            ConstraintKind::Unique { primary_key, nulls_distinct, index, index_owner } => {
                b.push(' ');
                b.push_str(if *primary_key { "PRIMARY KEY" } else { "UNIQUE" });
                if !primary_key {
                    b.push(' ');
                    b.push_str(nulls_distinct_sql(*nulls_distinct));
                    b.push(' ');
                }
                b.push('(');
                b.push_str(&IndexColumn::write_columns(&c.columns));
                b.push(')');
                if internal_index && *index_owner && same_table {
                    b.push_str(" INDEX ");
                    b.push_str(&self.indexes[index].sql());
                }
            }
            ConstraintKind::Referential {
                ref_table,
                ref_columns,
                index,
                index_owner,
                delete_action,
                update_action,
                ..
            } => {
                b.push_str(" FOREIGN KEY(");
                b.push_str(&IndexColumn::write_columns(&c.columns));
                b.push(')');
                if internal_index && *index_owner && same_table {
                    b.push_str(" INDEX ");
                    b.push_str(&self.indexes[index].sql());
                }
                b.push_str(" REFERENCES ");
                if c.table_id == *ref_table {
                    b.push_str(for_table_sql);
                } else {
                    let r = self.tables[ref_table].sql();
                    b.push_str(for_ref_table_sql.unwrap_or(&r));
                }
                b.push('(');
                b.push_str(&IndexColumn::write_columns(ref_columns));
                b.push(')');
                if *delete_action != crate::command::ast::ConstraintAction::Restrict {
                    b.push_str(" ON DELETE ");
                    b.push_str(action_sql(*delete_action));
                }
                if *update_action != crate::command::ast::ConstraintAction::Restrict {
                    b.push_str(" ON UPDATE ");
                    b.push_str(action_sql(*update_action));
                }
                b.push_str(" NOCHECK");
            }
            ConstraintKind::Check { expression } => {
                b.push_str(" CHECK");
                b.push_str(&crate::expression::sql::enclosed(expression));
                b.push_str(" NOCHECK");
            }
            ConstraintKind::Domain { .. } => {}
        }
        b
    }

    fn meta_datum(&self, obj: ObjectRef) -> (Datum, SearchRow) {
        let (id, ty, sql) = self.meta_row(obj);
        let row = SearchRow {
            key: id as i64,
            values: vec![
                Some(Value::Integer(id)),
                Some(Value::Integer(0)),
                Some(Value::Integer(ty)),
                Some(Value::Varchar(sql)),
            ],
        };
        (Datum::Long(id as i64), row)
    }

    /// `MVTable.lock(session, WRITE_LOCK)` of DML, then `SessionLocal.registerTableAsLocked(table)`: views
    /// (`TableView.lock`) lock nothing; a table already locked by the session is not added again. A table another
    /// session holds exclusively (transactional DDL such as `ALTER TABLE ... SET REFERENTIAL_INTEGRITY`) is a
    /// conflict, answered as [`Database::lock_exclusive`] answers one.
    pub fn lock_table(&mut self, session_id: i32, table_id: i32) -> R<()> {
        self.lock_checked(session_id, table_id, LockType::Write)
    }

    /// `MVTable.lock` with the wait of `doLock1` left to the caller: the lock when `doLock2` would take it now;
    /// otherwise `LOCK_TIMEOUT_1` at once with the request recorded in [`Database::table_lock_conflict`].
    fn lock_checked(&mut self, session_id: i32, table_id: i32, lock_type: LockType) -> R<()> {
        if self.lock_mode_off() {
            // registerTableAsUpdated
            self.lock(session_id, table_id, false);
            return Ok(());
        }
        if table_id != META_LOCK && self.is_view(table_id) {
            return Ok(());
        }
        let mine = self.session_locks.get(&session_id).and_then(|l| l.iter().find(|(t, _)| *t == table_id));
        let other_exclusive =
            self.session_locks.iter().any(|(sid, l)| *sid != session_id && l.iter().any(|(t, e)| *t == table_id && *e));
        // doLock1: only the first of the waiting sessions takes the lock (`waitingSessions.getFirst() == session`)
        let queue = self.table_queues.get(&table_id);
        let queued = queue.is_some_and(|q| q.contains(&session_id));
        let first = queue.is_none_or(|q| q.front().is_none_or(|f| *f == session_id));
        let granted = match (lock_type, mine) {
            // lockExclusiveSession == session
            (_, Some((_, true))) => true,
            // lock(): a read lock of a table nobody holds exclusively is not queued for
            (LockType::Read, _) if !queued && !other_exclusive => true,
            (LockType::Read, _) => first && !other_exclusive,
            (LockType::Write, Some(_)) => true,
            (LockType::Write, None) => first && !other_exclusive,
            // doLock2: no shared lock but the session's own
            (LockType::Exclusive, _) => {
                first
                    && !self
                        .session_locks
                        .iter()
                        .any(|(sid, l)| *sid != session_id && l.iter().any(|(t, _)| *t == table_id))
            }
        };
        if !granted {
            self.table_lock_conflict = Some(TableLockRequest { table: table_id, lock_type });
            return Err(DbException::get(message::LOCK_TIMEOUT_1, &[&self.lock_table_name(table_id)]));
        }
        match lock_type {
            LockType::Read => {}
            LockType::Write => self.lock(session_id, table_id, false),
            LockType::Exclusive => self.lock(session_id, table_id, true),
        }
        Ok(())
    }

    /// `waitingSessions.addLast(session)` of a session that waits for a lock of `table`: its place in the queue is kept
    /// while it waits (a session already queued keeps its place).
    pub fn enter_table_queue(&mut self, session_id: i32, table_id: i32) {
        let q = self.table_queues.entry(table_id).or_default();
        if !q.contains(&session_id) {
            q.push_back(session_id);
        }
    }

    /// `waitingSessions.remove(session)` for every table: the session's wait ended (it got the lock, ran out of time,
    /// was a deadlock victim or closed).
    pub fn leave_table_queues(&mut self, session_id: i32) {
        self.table_wait_since.remove(&session_id);
        if self.table_queues.is_empty() {
            return;
        }
        for q in self.table_queues.values_mut() {
            q.retain(|s| *s != session_id);
        }
        self.table_queues.retain(|_, q| !q.is_empty());
    }

    /// `Table.getName()` of a locked table ([`META_LOCK`] is `SYS`).
    fn lock_table_name(&self, table_id: i32) -> String {
        if table_id == META_LOCK { "SYS".into() } else { self.table(table_id).name.clone() }
    }

    /// `Table.toString()` (`getTraceSQL()`) of a locked table.
    fn lock_table_trace_sql(&self, table_id: i32) -> String {
        if table_id == META_LOCK {
            // Database.meta: mainSchema's SYS table
            return format!("{}.SYS", crate::command::query::quote_if_required(&self.main_schema_name()));
        }
        crate::command::view::trace_sql(self, ObjectRef::Table(table_id))
    }

    /// `MVTable.checkDeadlock(session, null, null)` for the table lock `session_id` waits for
    /// ([`Database::table_waits`]): the sessions of a cycle of table lock waits through it, in the order H2 lists
    /// them; `None` when there is none. Row lock waits (`Transaction.waitFor`) are not followed, as in H2.
    pub fn check_table_deadlock(&self, session_id: i32) -> Option<Vec<i32>> {
        let wait = self.table_waits.get(&session_id)?;
        let mut visited = HashSet::new();
        let cycle = self.check_deadlock(wait.request.table, session_id, None, &mut visited)?;
        // H2's waiters each check every `DEADLOCK_CHECK` = 100 ms from when their own wait began, so the check of the
        // waiter that began first is the first one to see a cycle the later one closed: it is the victim. Here the
        // waiters' threads poll every 10 ms and which of them ran first was the scheduler's (a loaded host
        // answered the later waiter's statement `40001`), so a session that is not the earliest waiter of its cycle
        // leaves the verdict to the earliest, whose next poll finds the same cycle.
        if cycle.iter().any(|s| self.table_waits.get(s).is_some_and(|w| w.seq < wait.seq)) {
            return None;
        }
        Some(cycle)
    }

    fn check_deadlock(
        &self,
        table: i32,
        session: i32,
        clash: Option<i32>,
        visited: &mut HashSet<i32>,
    ) -> Option<Vec<i32>> {
        let clash = match clash {
            // verification is started
            None => session,
            // a cycle this session is part of
            Some(c) if c == session => return Some(Vec::new()),
            // already checked: the sessions of that cycle find it themselves
            Some(_) if visited.contains(&session) => return None,
            Some(c) => c,
        };
        visited.insert(session);
        // lockSharedSessions, then lockExclusiveSession (here in session id order: a ConcurrentHashMap's order)
        let mut holders: Vec<(i32, bool)> = self
            .session_locks
            .iter()
            .filter_map(|(sid, l)| l.iter().find(|(t, _)| *t == table).map(|(_, e)| (*sid, *e)))
            .collect();
        holders.sort_unstable();
        let mut error = None;
        for &(s, _) in holders.iter().filter(|(_, e)| !*e) {
            if s == session {
                continue;
            }
            if let Some(w) = self.table_waits.get(&s) {
                error = self.check_deadlock(w.request.table, s, Some(clash), visited);
                if let Some(e) = &mut error {
                    e.push(session);
                    break;
                }
            }
        }
        if error.is_none() {
            if let Some(&(s, _)) = holders.iter().find(|(_, e)| *e) {
                if let Some(w) = self.table_waits.get(&s) {
                    error = self.check_deadlock(w.request.table, s, Some(clash), visited);
                    if let Some(e) = &mut error {
                        e.push(session);
                    }
                }
            }
        }
        error
    }

    /// `MVTable.getDeadlockDetails(sessions, lockType)`: every session's wait, named with the lock type of the
    /// session that found the cycle, and the tables it holds.
    pub fn deadlock_details(&self, sessions: &[i32], lock_type: LockType) -> String {
        let mut b = String::new();
        for s in sessions {
            let Some(w) = self.table_waits.get(s) else { continue };
            b.push_str(&format!(
                "\nSession {} on thread {} is waiting to lock {} ({}) while locking ",
                w.session,
                w.thread,
                self.lock_table_trace_sql(w.request.table),
                lock_type.name()
            ));
            let locks: Vec<String> = self
                .locks_of(*s)
                .iter()
                .map(|(t, e)| format!("{} ({})", self.lock_table_trace_sql(*t), if *e { "exclusive" } else { "shared" }))
                .collect();
            b.push_str(&locks.join(", "));
            b.push('.');
        }
        b
    }

    /// `MVTable.lock(session, EXCLUSIVE_LOCK)`: as [`Database::lock_table`], and the session holds the table
    /// exclusively (a shared lock it holds is upgraded); under `LOCK_MODE 0` only registered.
    pub fn lock_table_exclusive(&mut self, session_id: i32, table_id: i32) {
        self.lock(session_id, table_id, true);
    }

    fn lock(&mut self, session_id: i32, table_id: i32, exclusive: bool) {
        if table_id != META_LOCK && self.is_view(table_id) {
            return;
        }
        let exclusive = exclusive && !self.lock_mode_off();
        let locks = self.session_locks.entry(session_id).or_default();
        match locks.iter_mut().find(|(t, _)| *t == table_id) {
            Some((_, e)) => *e |= exclusive,
            None => locks.push((table_id, exclusive)),
        }
    }

    /// `MVTable.lock(session, EXCLUSIVE_LOCK)` of a DDL statement: as [`Database::lock_table_exclusive`] when no
    /// other session holds the table locked. Otherwise H2 waits (`doLock1`) up to the lock timeout, then answers
    /// `LOCK_TIMEOUT_1`; this engine cannot wait inside a statement, so it answers that error at once and records the
    /// table ([`Database::table_lock_conflict`]): a caller that can wait (the TCP server) runs the statement again
    /// until the table is free or the lock timeout ran out.
    pub fn lock_exclusive(&mut self, session_id: i32, table_id: i32) -> R<()> {
        if self.lock_mode_off() || self.is_view(table_id) {
            self.lock_table_exclusive(session_id, table_id);
            return Ok(());
        }
        self.lock_checked(session_id, table_id, LockType::Exclusive)
    }

    /// `lockMeta(session)`: the session of `tx` locks the `SYS` table (`meta.lock(session, EXCLUSIVE_LOCK)`).
    ///
    /// Another session's lock on `SYS` (a transactional statement such as `CREATE SEQUENCE` keeps it until its
    /// transaction ends) is a conflict, answered as [`Database::lock_exclusive`] answers one, so that a caller that
    /// can wait runs the statement again. Commands lock it before they change anything in memory, as H2's
    /// `addSchemaObject` does (the statement is run again from its start).
    pub fn lock_meta(&mut self, tx: Tx) -> R<()> {
        if let Ok(owner) = self.store.owner_id(tx) {
            self.lock_checked(owner, META_LOCK, LockType::Exclusive)?;
        }
        Ok(())
    }

    /// `unlockMeta(session)`: the session of `tx` releases its lock on `SYS` (`CREATE TABLE .. AS` does before it
    /// inserts the rows, whether or not the statement is transactional).
    pub fn unlock_meta(&mut self, tx: Tx) {
        if let Ok(owner) = self.store.owner_id(tx) {
            if let Some(l) = self.session_locks.get_mut(&owner) {
                l.retain(|(t, _)| *t != META_LOCK);
            }
        }
    }

    /// The system session commits `tx` (`systemSession.commit(true)`), which ends its locks too (`unlockAll`).
    fn commit_system(&mut self, tx: Tx) -> R<()> {
        let owner = self.store.owner_id(tx).db()?;
        self.store.commit(tx).db()?;
        self.unlock_all(owner);
        Ok(())
    }

    /// `SessionLocal.getLocks()` with `isLockedExclusivelyBy(session)`: the tables the session holds locked, in lock
    /// order, as (table id or [`META_LOCK`], exclusive); none under `LOCK_MODE 0`.
    pub fn locks_of(&self, session_id: i32) -> Vec<(i32, bool)> {
        if self.lock_mode_off() {
            return Vec::new();
        }
        self.session_locks.get(&session_id).cloned().unwrap_or_default()
    }

    /// `getLockMode() == Constants.LOCK_MODE_OFF` (`SET LOCK_MODE 0`; 1 and 2 are 3, read committed).
    pub fn lock_mode_off(&self) -> bool {
        self.settings.get("LOCK_MODE").is_some_and(|s| s.int_value == 0)
    }

    /// `MVTable.lock(session, READ_LOCK)`: registers nothing in the default lock mode; with `LOCK_MODE 0` every lock,
    /// a READ one included, registers the table (`registerTableAsUpdated`), which a trigger's COMMIT then refuses.
    /// Under the default lock mode a table another session holds exclusively is a conflict, as for
    /// [`Database::lock_table`].
    pub fn lock_table_read(&mut self, session_id: i32, table_id: i32) -> R<()> {
        self.lock_checked(session_id, table_id, LockType::Read)
    }

    /// `!SessionLocal.locks.isEmpty()`.
    pub fn has_locks(&self, session_id: i32) -> bool {
        self.session_locks.get(&session_id).is_some_and(|l| !l.is_empty())
    }

    /// `SessionLocal.setCurrentCommand(command)`: the session runs `sql` (a command of a trigger's own session copy
    /// is part of the statement that fired it).
    pub fn command_started(&mut self, s: &crate::engine::session::SessionState, sql: &str) {
        if s.trigger_depth > 0 {
            return;
        }
        let now = crate::util::date_time::now_in(&crate::util::date_time::default_time_zone());
        if let Some(i) = self.session_infos.get_mut(&s.id) {
            let start = match (&i.statement, i.parked) {
                (Some((_, start)), true) => start.clone(),
                _ => now,
            };
            i.statement = Some((sql.to_string(), start));
            i.parked = false;
        }
    }

    /// `setCurrentCommand(null)`: the session sleeps again (and its transaction is as the command left it).
    pub fn command_ended(&mut self, s: &crate::engine::session::SessionState) {
        if s.trigger_depth > 0 {
            return;
        }
        let now = crate::util::date_time::now_in(&crate::util::date_time::default_time_zone());
        if let Some(i) = self.session_infos.get_mut(&s.id) {
            if let Some(c) = i.statement.take() {
                i.last = Some(c);
            }
            i.parked = false;
            i.tx = s.transaction;
            i.isolation_level = s.isolation_level;
            i.sleep_since = now;
        }
    }

    /// The statement of a session that waits for a lock keeps running as far as `SESSIONS` shows (H2 waits inside
    /// the statement; h2-rs parks it between attempts).
    pub fn command_parked(&mut self, session_id: i32) {
        if let Some(i) = self.session_infos.get_mut(&session_id) {
            if i.statement.is_none() {
                i.statement = i.last.clone();
            }
            i.parked = true;
        }
    }

    /// `SessionLocal.close()` of another session (`ABORT_SESSION`): its open transaction rolled back, its locks and
    /// table waits released, the session no longer listed or counted. The session object itself (on the engine
    /// thread, or in the embedded caller) finds out at its next operation ([`Database::aborted`]).
    pub fn abort_session(&mut self, id: i32) -> R<()> {
        if !self.session_infos.contains_key(&id) || !self.aborted.insert(id) {
            return Ok(());
        }
        for t in self.store.open_transactions().db()? {
            if self.store.owner_id(t).db()? == id && self.store.status(t).db()? == crate::mvstore::tx::STATUS_OPEN {
                self.store.rollback(t).db()?;
            }
        }
        self.unlock_all(id);
        self.table_waits.remove(&id);
        self.leave_table_queues(id);
        self.session_count -= 1;
        self.session_infos.remove(&id);
        // Database.removeSession: a closed session no longer has the database to itself
        self.unset_exclusive_session(id);
        Ok(())
    }

    /// `SessionLocal.unlockAll()`.
    pub fn unlock_all(&mut self, session_id: i32) {
        self.session_locks.remove(&session_id);
    }

    /// `addMeta(session, obj)` (with the `lockMeta` of `addSchemaObject` / `addDatabaseObject` in front).
    pub fn add_meta(&mut self, tx: Tx, obj: ObjectRef) -> R<()> {
        if self.starting || self.register_temp_child(obj) {
            return Ok(());
        }
        self.check_writing_allowed()?;
        self.lock_meta(tx)?;
        let (key, row) = self.meta_datum(obj);
        let m = self.store.open_map_x(tx, self.meta_map).db()?;
        self.store
            .put_if_absent(m, key, Datum::Row(std::sync::Arc::new(SearchRow { key: 0, values: row.values })))
            .db()?;
        Ok(())
    }

    /// `updateMeta(session, obj)`.
    pub fn update_meta(&mut self, tx: Tx, obj: ObjectRef) -> R<()> {
        if self.register_temp_child(obj) {
            return Ok(());
        }
        let (key, row) = self.meta_datum(obj);
        let id = if let Datum::Long(id) = key { id } else { 0 };
        if self.starting {
            self.object_ids.set(id as usize);
            return Ok(());
        }
        self.lock_meta(tx)?;
        let m = self.store.open_map_x(tx, self.meta_map).db()?;
        if self.store.get(m, &key).db()?.is_some() {
            self.store.put(m, key, Datum::Row(std::sync::Arc::new(SearchRow { key: 0, values: row.values }))).db()?;
        }
        self.object_ids.set(id as usize);
        Ok(())
    }

    /// `removeMeta(session, id)`: the id is released when the session's transaction ends.
    pub fn remove_meta(&mut self, tx: Tx, id: i32, release: &mut Vec<i32>) -> R<()> {
        if self.temp_object_ids.remove(&id) {
            release.push(id);
            return Ok(());
        }
        if id > 0 && !self.starting {
            self.check_writing_allowed()?;
            self.lock_meta(tx)?;
            let m = self.store.open_map_x(tx, self.meta_map).db()?;
            self.store.remove(m, Datum::Long(id as i64)).db()?;
            release.push(id);
        }
        Ok(())
    }

    /// The `SYS` rows a transaction sees, by id.
    pub fn meta_records(&mut self, tx: Tx) -> R<Vec<(i32, i32, i32, String)>> {
        let m = self.store.open_map_x(tx, self.meta_map).db()?;
        let mut out = Vec::new();
        for (_, v) in self.store.entries(m, None, None, false).db()? {
            if let Datum::Row(r) = v {
                let g = |i: usize| r.values.get(i).cloned().flatten().unwrap_or(Value::Null);
                out.push((
                    g(0).as_i64().unwrap_or(0) as i32,
                    g(1).as_i64().unwrap_or(0) as i32,
                    g(2).as_i64().unwrap_or(0) as i32,
                    g(3).as_str().unwrap_or_default().to_string(),
                ));
            }
        }
        Ok(out)
    }

    // ---------------------------------------------------------------------------------------------------
    // schema objects

    /// `Schema.add(obj)` + `addMeta` (`addSchemaObject`).
    pub fn add_schema_object(&mut self, tx: Tx, obj: ObjectRef) -> R<()> {
        // lockMeta(session) before obj.getSchema().add(obj): a wait for SYS leaves the schema as it was
        if !self.starting {
            self.lock_meta(tx)?;
        }
        let (schema, name) = self.object_schema_name(obj);
        let id = obj_id(obj);
        if let Some(map) = self.temp_child_map(obj, true) {
            // Session.addLocalTempTableIndex / addLocalTempTableConstraint
            if map.insert(name.clone(), id).is_some() {
                return Err(DbException::internal(&format!("object already exists: {name}")));
            }
        } else {
            if !self.starting {
                self.check_writing_allowed()?;
            }
            let s = self.schema_mut(&schema)?;
            let map = match obj {
                ObjectRef::Table(_) => &mut s.tables,
                ObjectRef::Index(_) => &mut s.indexes,
                ObjectRef::Constraint(_) => &mut s.constraints,
                ObjectRef::Sequence(_) => &mut s.sequences,
                ObjectRef::Domain(_) => &mut s.domains,
                ObjectRef::View(_) => &mut s.views,
                ObjectRef::Constant(_) => &mut s.constants,
                ObjectRef::Synonym(_) => &mut s.synonyms,
                ObjectRef::FunctionAlias(_) | ObjectRef::UserAggregate(_) => &mut s.functions,
                ObjectRef::Trigger(_) => &mut s.triggers,
                _ => return Err(DbException::internal("not a schema object")),
            };
            if map.insert(name.clone(), id).is_some() {
                return Err(DbException::internal(&format!("object already exists: {name}")));
            }
        }
        self.free_unique_name(&name);
        self.add_meta(tx, obj)
    }

    fn object_schema_name(&self, obj: ObjectRef) -> (String, String) {
        match obj {
            ObjectRef::Table(id) => (self.tables[&id].schema.clone(), self.tables[&id].name.clone()),
            ObjectRef::Index(id) => (self.indexes[&id].schema.clone(), self.indexes[&id].name.clone()),
            ObjectRef::Constraint(id) => (self.constraints[&id].schema.clone(), self.constraints[&id].name.clone()),
            ObjectRef::Setting(id) | ObjectRef::User(id) => (String::new(), id.to_string()),
            ObjectRef::Sequence(id) => (self.sequences[&id].schema.clone(), self.sequences[&id].name.clone()),
            ObjectRef::Domain(id) => (self.domains[&id].schema.clone(), self.domains[&id].name.clone()),
            ObjectRef::View(id) => (self.views[&id].schema.clone(), self.views[&id].name.clone()),
            ObjectRef::Constant(id) => (self.constants[&id].schema.clone(), self.constants[&id].name.clone()),
            ObjectRef::Synonym(id) => (self.synonyms[&id].schema.clone(), self.synonyms[&id].name.clone()),
            ObjectRef::FunctionAlias(id) => {
                (self.function_aliases[&id].schema.clone(), self.function_aliases[&id].name.clone())
            }
            ObjectRef::UserAggregate(id) => {
                (self.user_aggregates[&id].schema.clone(), self.user_aggregates[&id].name.clone())
            }
            ObjectRef::Trigger(id) => (self.triggers[&id].schema.clone(), self.triggers[&id].name.clone()),
            ObjectRef::Comment(id) | ObjectRef::Role(id) | ObjectRef::Right(id) => (String::new(), id.to_string()),
            ObjectRef::Schema(id) => (String::new(), id.to_string()),
        }
    }

    /// `Schema.rename(obj, newName)` + `updateMetaAndFirstLevelChildren`.
    pub fn rename_schema_object(&mut self, tx: Tx, obj: ObjectRef, new_name: &str) -> R<()> {
        let (schema, old) = self.object_schema_name(obj);
        let id = obj_id(obj);
        if let Some(map) = self.temp_child_map(obj, false) {
            map.remove(&old);
            map.insert(new_name.to_string(), id);
        } else {
            if !self.starting {
                self.check_writing_allowed()?;
            }
            let s = self.schema_mut(&schema)?;
            let map = match obj {
                ObjectRef::Table(_) => &mut s.tables,
                ObjectRef::Index(_) => &mut s.indexes,
                ObjectRef::Constraint(_) => &mut s.constraints,
                ObjectRef::Sequence(_) => &mut s.sequences,
                ObjectRef::Domain(_) => &mut s.domains,
                ObjectRef::View(_) => &mut s.views,
                ObjectRef::Constant(_) => &mut s.constants,
                ObjectRef::Synonym(_) => &mut s.synonyms,
                ObjectRef::FunctionAlias(_) | ObjectRef::UserAggregate(_) => &mut s.functions,
                ObjectRef::Trigger(_) => &mut s.triggers,
                _ => return Err(DbException::internal("not a schema object")),
            };
            map.remove(&old);
            map.insert(new_name.to_string(), id);
        }
        self.free_unique_name(&old);
        match obj {
            ObjectRef::Table(id) => self.table_mut(id).name = new_name.to_string(),
            ObjectRef::Index(id) => self.indexes.get_mut(&id).unwrap().name = new_name.to_string(),
            ObjectRef::Constraint(id) => self.constraints.get_mut(&id).unwrap().name = new_name.to_string(),
            ObjectRef::Domain(id) => self.domains.get_mut(&id).unwrap().name = new_name.to_string(),
            ObjectRef::View(id) => self.views.get_mut(&id).unwrap().name = new_name.to_string(),
            _ => {}
        }
        self.free_unique_name(new_name);
        self.update_meta_and_first_level_children(tx, obj)
    }

    /// `updateMetaAndFirstLevelChildren(session, obj)`.
    fn update_meta_and_first_level_children(&mut self, tx: Tx, obj: ObjectRef) -> R<()> {
        self.update_meta(tx, obj)?;
        if let ObjectRef::Table(id) = obj {
            for child in self.table_children(id) {
                self.update_meta(tx, child)?;
            }
        }
        if let ObjectRef::View(id) = obj {
            let rights: Vec<i32> = self
                .rights
                .values()
                .filter(|r| r.granted_role.is_none() && r.object == RightObject::View(id))
                .map(|r| r.id)
                .collect();
            for r in rights {
                self.update_meta(tx, ObjectRef::Right(r))?;
            }
            for t in self.triggers_of(TriggerTarget::View(id)) {
                self.update_meta(tx, ObjectRef::Trigger(t))?;
            }
        }
        Ok(())
    }

    /// `Table.getChildren()` (indexes, then constraints; sequences are not modelled yet).
    pub fn table_children(&self, table_id: i32) -> Vec<ObjectRef> {
        let t = self.table(table_id);
        let mut out: Vec<ObjectRef> = t.indexes.iter().map(|&i| ObjectRef::Index(i)).collect();
        out.extend(t.constraints.iter().map(|&c| ObjectRef::Constraint(c)));
        out.extend(self.triggers_of(TriggerTarget::Table(table_id)).into_iter().map(ObjectRef::Trigger));
        out.extend(
            self.rights
                .values()
                .filter(|r| r.granted_role.is_none() && r.object == RightObject::Table(table_id))
                .map(|r| ObjectRef::Right(r.id)),
        );
        out
    }

    /// `removeSchemaObject(session, obj)`.
    pub fn remove_schema_object(&mut self, tx: Tx, obj: ObjectRef, release: &mut Vec<i32>) -> R<()> {
        let (schema, name) = self.object_schema_name(obj);
        let local_temp = match obj {
            ObjectRef::Table(id) => self.local_temp_owner(id),
            _ => None,
        };
        if let Some(owner) = local_temp {
            if let Some(m) = self.temp_tables.get_mut(&owner) {
                if m.remove(&name).is_some() {
                    *self.temp_table_modifications.entry(owner).or_default() += 1;
                }
            }
        } else if let Some(map) = self.temp_child_map(obj, false) {
            if map.remove(&name).is_none() {
                return Err(DbException::internal(&format!("not found: {name}")));
            }
            self.temp_child_owner.remove(&obj_id(obj));
        } else {
            if !self.starting {
                self.check_writing_allowed()?;
            }
            let s = self.schema_mut(&schema)?;
            let map = match obj {
                ObjectRef::Table(_) => &mut s.tables,
                ObjectRef::Index(_) => &mut s.indexes,
                ObjectRef::Constraint(_) => &mut s.constraints,
                ObjectRef::Sequence(_) => &mut s.sequences,
                ObjectRef::Domain(_) => &mut s.domains,
                ObjectRef::View(_) => &mut s.views,
                ObjectRef::Constant(_) => &mut s.constants,
                ObjectRef::Synonym(_) => &mut s.synonyms,
                ObjectRef::FunctionAlias(_) | ObjectRef::UserAggregate(_) => &mut s.functions,
                ObjectRef::Trigger(_) => &mut s.triggers,
                _ => return Err(DbException::internal("not a schema object")),
            };
            if map.remove(&name).is_none() {
                return Err(DbException::internal(&format!("not found: {name}")));
            }
        }
        self.free_unique_name(&name);
        let id = obj_id(obj);
        match obj {
            ObjectRef::Sequence(_) => {
                self.remove_comment_of(tx, "SEQUENCE", &schema_object_sql(&schema, &name), release)?
            }
            ObjectRef::Domain(_) => {
                self.remove_comment_of(tx, "DOMAIN", &schema_object_sql(&schema, &name), release)?
            }
            _ => {}
        }
        match obj {
            ObjectRef::Table(t) => self.table_remove_children_and_resources(tx, t, release)?,
            ObjectRef::Index(i) => self.index_remove_children_and_resources(tx, i, release)?,
            ObjectRef::Constraint(c) => {
                self.check_exprs.remove(&c);
                self.constraint_remove_children_and_resources(tx, c, release)?
            }
            ObjectRef::Domain(d) => {
                // Domain.removeChildrenAndResources: its constraints, then its meta row
                let constraints = self.domains[&d].constraints.clone();
                for c in constraints {
                    if self.constraints.contains_key(&c) {
                        self.remove_schema_object(tx, ObjectRef::Constraint(c), release)?;
                    }
                }
                self.remove_meta(tx, id, release)?;
                self.domains.remove(&d);
                return Ok(());
            }
            ObjectRef::Constant(k) => {
                self.remove_comment_of(tx, "CONSTANT", &schema_object_sql(&schema, &name), release)?;
                self.remove_meta(tx, id, release)?;
                self.constants.remove(&k);
                return Ok(());
            }
            ObjectRef::Synonym(k) => {
                self.remove_meta(tx, id, release)?;
                self.synonyms.remove(&k);
                return Ok(());
            }
            ObjectRef::FunctionAlias(k) => {
                self.remove_comment_of(tx, "ALIAS", &schema_object_sql(&schema, &name), release)?;
                self.remove_meta(tx, id, release)?;
                self.function_aliases.remove(&k);
                return Ok(());
            }
            ObjectRef::UserAggregate(k) => {
                // UserAggregate.removeChildrenAndResources (no comment: COMMENT ON has no AGGREGATE)
                self.remove_meta(tx, id, release)?;
                self.user_aggregates.remove(&k);
                return Ok(());
            }
            ObjectRef::Trigger(k) => {
                // TriggerObject.removeChildrenAndResources: off its table, the meta row, then remove()
                self.remove_comment_of(tx, "TRIGGER", &schema_object_sql(&schema, &name), release)?;
                self.trigger_order.retain(|&t| t != k);
                self.remove_meta(tx, id, release)?;
                if let Some(mut t) = self.triggers.remove(&k) {
                    if let Some(c) = t.callback.as_mut() {
                        c.remove();
                    }
                }
                return Ok(());
            }
            ObjectRef::View(v) => {
                self.remove_synonyms_for(tx, &schema, &name, release)?;
                self.remove_triggers_of(tx, TriggerTarget::View(v), release)?;
                self.remove_rights_on(tx, RightObject::View(v), release)?;
                self.remove_meta(tx, id, release)?;
                self.views.remove(&v);
                return Ok(());
            }
            _ => {}
        }
        self.remove_meta(tx, id, release)
    }

    /// `Table.removeChildrenAndResources`: the synonyms standing for a table or view go first.
    pub fn remove_synonyms_for(&mut self, tx: Tx, schema: &str, name: &str, release: &mut Vec<i32>) -> R<()> {
        let mut ids: Vec<i32> =
            self.synonyms.values().filter(|k| k.for_schema == schema && k.for_name == name).map(|k| k.id).collect();
        ids.sort();
        for id in ids {
            self.remove_schema_object(tx, ObjectRef::Synonym(id), release)?;
        }
        Ok(())
    }

    /// `Table.removeChildrenAndResources`: the triggers of a table or view, in the order they were added.
    pub fn remove_triggers_of(&mut self, tx: Tx, target: TriggerTarget, release: &mut Vec<i32>) -> R<()> {
        for id in self.triggers_of(target) {
            self.remove_schema_object(tx, ObjectRef::Trigger(id), release)?;
        }
        Ok(())
    }

    /// `Table.triggers`: the triggers of a table or view, in the order they were added.
    pub fn triggers_of(&self, target: TriggerTarget) -> Vec<i32> {
        self.trigger_order.iter().copied().filter(|t| self.triggers[t].target == target).collect()
    }

    /// `table.getSQL(DEFAULT_SQL_FLAGS)` of a trigger's table or view.
    pub fn trigger_target_sql(&self, target: TriggerTarget) -> String {
        match target {
            TriggerTarget::Table(t) => self.tables[&t].sql(),
            TriggerTarget::View(v) => self.views[&v].sql(),
        }
    }

    /// The name of a trigger's table or view.
    pub fn trigger_target_name(&self, target: TriggerTarget) -> String {
        match target {
            TriggerTarget::Table(t) => self.tables[&t].name.clone(),
            TriggerTarget::View(v) => self.views[&v].name.clone(),
        }
    }

    /// `Index.removeChildrenAndResources`: the index leaves its table and its map is removed.
    fn index_remove_children_and_resources(&mut self, tx: Tx, index_id: i32, release: &mut Vec<i32>) -> R<()> {
        let index = self.indexes[&index_id].clone();
        let table = self.table_mut(index.table_id);
        table.indexes.retain(|&i| i != index_id);
        if index.index_type.primary_key {
            for c in &index.columns {
                table.columns[c.column_id].primary_key = false;
            }
        }
        match index.storage {
            IndexStorage::Secondary(map) => {
                let m = self.store.open_map_x(tx, map).db()?;
                self.store.remove_map(m).db()?;
            }
            IndexStorage::Delegate => {
                self.table_mut(index.table_id).primary.main_index_column = None;
            }
            // MVSpatialIndex.remove
            IndexStorage::Spatial(map) => {
                let m = self.store.open_map_x(tx, map).db()?;
                self.store.remove_map(m).db()?;
            }
        }
        let _ = release;
        self.indexes.remove(&index_id);
        Ok(())
    }

    /// `ConstraintUnique` / `ConstraintReferential` / `ConstraintCheck` `.removeChildrenAndResources`.
    fn constraint_remove_children_and_resources(&mut self, tx: Tx, id: i32, release: &mut Vec<i32>) -> R<()> {
        let c = self.constraints[&id].clone();
        if let Some(d) = c.domain() {
            if let Some(domain) = self.domains.get_mut(&d) {
                domain.constraints.retain(|&x| x != id);
            }
            self.constraints.remove(&id);
            return Ok(());
        }
        if c.is_unique() {
            let dependents: Vec<i32> = self
                .table(c.table_id)
                .constraints
                .iter()
                .copied()
                .filter(|o| self.constraints.get(o).and_then(Constraint::referenced_constraint) == Some(id))
                .collect();
            for d in dependents {
                if self.constraints.contains_key(&d) {
                    self.remove_schema_object(tx, ObjectRef::Constraint(d), release)?;
                }
            }
        }
        self.table_mut(c.table_id).constraints.retain(|&x| x != id);
        if let ConstraintKind::Referential { ref_table, .. } = c.kind {
            if let Some(t) = self.tables.get_mut(&ref_table) {
                t.constraints.retain(|&x| x != id);
            }
        }
        if c.is_index_owner() {
            if let Some(index) = c.index() {
                self.remove_index_or_transfer_ownership(tx, c.table_id, index, id, release)?;
            }
        }
        self.constraints.remove(&id);
        Ok(())
    }

    /// `Table.removeIndexOrTransferOwnership(session, index)`.
    fn remove_index_or_transfer_ownership(
        &mut self,
        tx: Tx,
        table_id: i32,
        index_id: i32,
        removed_constraint: i32,
        release: &mut Vec<i32>,
    ) -> R<()> {
        let mut still_needed = false;
        let constraints = self.table(table_id).constraints.clone();
        for cid in constraints {
            if cid == removed_constraint {
                continue;
            }
            if self.constraints.get(&cid).is_some_and(|c| c.uses_index(index_id)) {
                if let Some(c) = self.constraints.get_mut(&cid) {
                    match &mut c.kind {
                        ConstraintKind::Unique { index_owner, .. }
                        | ConstraintKind::Referential { index_owner, .. } => {
                            *index_owner = true;
                        }
                        _ => {}
                    }
                }
                self.update_meta(tx, ObjectRef::Constraint(cid))?;
                still_needed = true;
            }
        }
        if !still_needed && self.indexes.contains_key(&index_id) {
            self.remove_schema_object(tx, ObjectRef::Index(index_id), release)?;
        }
        Ok(())
    }

    /// `LobStorageMap.removeAllForTable(tableId)`: the LOBs stored for a table. Values of h2-rs tables are kept
    /// inline, so the map holds only LOBs another engine wrote; removing those (the stream store) is a gap.
    fn remove_all_lobs_for_table(&mut self, table_id: i32) -> R<()> {
        let store = self.store.store_mut();
        let map = store.open_map("lobMap", DataType::Long, DataType::BlobMeta).db()?;
        if store.size_of(map).db()? == 0 {
            return Ok(());
        }
        for e in store.cursor(map, None).db()? {
            if let (_, Datum::BlobMeta(m)) = e.db()? {
                if m.table_id == table_id {
                    return Err(DbException::unsupported("removing stored LOBs"));
                }
            }
        }
        Ok(())
    }

    /// `MVTable.removeChildrenAndResources` with `Table.removeChildrenAndResources`.
    fn table_remove_children_and_resources(&mut self, tx: Tx, table_id: i32, release: &mut Vec<i32>) -> R<()> {
        if self.table(table_id).contains_large_object() {
            self.remove_all_lobs_for_table(table_id)?;
        }
        // Table.removeChildrenAndResources: synonyms, constraints, then the table's meta row
        let (schema, name) = (self.table(table_id).schema.clone(), self.table(table_id).name.clone());
        self.remove_synonyms_for(tx, &schema, &name, release)?;
        self.remove_triggers_of(tx, TriggerTarget::Table(table_id), release)?;
        loop {
            let Some(&cid) = self.table(table_id).constraints.first() else { break };
            self.table_mut(table_id).constraints.remove(0);
            if self.constraints.contains_key(&cid) {
                self.remove_schema_object(tx, ObjectRef::Constraint(cid), release)?;
            }
        }
        self.remove_rights_on(tx, RightObject::Table(table_id), release)?;
        self.remove_meta(tx, table_id, release)?;
        // sequences after the table's meta row
        loop {
            let Some(&sid) = self.table(table_id).sequences.first() else { break };
            self.table_mut(table_id).sequences.remove(0);
            // Table.removeChildrenAndResources: only if no other table depends on the sequence (ALTER TABLE's copy
            // of a table names the sequence of its identity column too, and a failed copy is dropped again)
            let shared = self.tables.values().any(|t| t.id != table_id && t.sequences.contains(&sid));
            if !shared && self.sequences.contains_key(&sid) {
                self.remove_schema_object(tx, ObjectRef::Sequence(sid), release)?;
                self.sequences.remove(&sid);
                self.current_value_for.retain(|k, _| k.1 != sid);
            }
        }
        // indexes after the scan index, then the scan index
        loop {
            let Some(&iid) = self.table(table_id).indexes.first() else { break };
            if self.indexes.contains_key(&iid) {
                self.remove_schema_object(tx, ObjectRef::Index(iid), release)?;
            } else {
                self.table_mut(table_id).indexes.remove(0);
            }
        }
        let map = self.table(table_id).primary.map;
        let m = self.store.open_map_x(tx, map).db()?;
        self.store.remove_map(m).db()?;
        self.tables.remove(&table_id);
        Ok(())
    }

    // ---------------------------------------------------------------------------------------------------
    // storage

    /// `MVPrimaryIndex` map creation: `table.<id>` opened and committed in a transaction of its own.
    /// `MVPrimaryIndex`: the map is volatile (never written to the file) when the table keeps no data on disk.
    pub fn create_row_map(&mut self, table_id: i32, column_count: usize, persist_data: bool) -> R<MapId> {
        let t = self.store.begin().db()?;
        let rt = RowType {
            column_count: column_count as i32,
            sort_types: Some(vec![0; column_count]),
            indexes: None,
            store_keys: false,
        };
        let m =
            self.store.open_map(t, &format!("table.{table_id}"), Some(DataType::Long), Some(DataType::Row(rt))).db()?;
        self.store.store_mut().set_volatile(m.map, !persist_data).db()?;
        self.store.commit(t).db()?;
        Ok(m.map)
    }

    /// `DBObjectFunction`: the object a type and name (and schema, for schema objects) name, if any; `Err` for
    /// the system objects that have no `SYS` row (PUBLIC role: id 0, no SQL; system schemas).
    pub fn find_db_object(
        &self,
        object_type: &str,
        schema: Option<&str>,
        name: &str,
    ) -> Option<Result<ObjectRef, i32>> {
        match schema {
            // the INFORMATION_SCHEMA tables have ids INFORMATION_SCHEMA_ID - type and no stored object
            Some(crate::command::information_schema::SCHEMA_NAME) => match object_type {
                "TABLE" => Some(Err(-1 - crate::command::information_schema::find(name)? as i32)),
                _ => None,
            },
            Some(sc) => {
                let s = self.schemas.get(sc)?;
                Some(Ok(match object_type {
                    "CONSTRAINT" => ObjectRef::Constraint(*s.constraints.get(name)?),
                    "DOMAIN" => ObjectRef::Domain(*s.domains.get(name)?),
                    "INDEX" => ObjectRef::Index(*s.indexes.get(name)?),
                    "SEQUENCE" => ObjectRef::Sequence(*s.sequences.get(name)?),
                    "CONSTANT" => ObjectRef::Constant(*s.constants.get(name)?),
                    "SYNONYM" => ObjectRef::Synonym(*s.synonyms.get(name)?),
                    "ROUTINE" => self.function_ref(*s.functions.get(name)?),
                    "TRIGGER" => ObjectRef::Trigger(*s.triggers.get(name)?),
                    "TABLE" => match s.tables.get(name) {
                        Some(t) => ObjectRef::Table(*t),
                        None => ObjectRef::View(*s.views.get(name)?),
                    },
                    _ => return None,
                }))
            }
            None => Some(match object_type {
                "ROLE" if name == "PUBLIC" => Err(0),
                "ROLE" => Ok(ObjectRef::Role(self.roles.get(name)?.id)),
                "SETTING" => Ok(ObjectRef::Setting(self.settings.get(name)?.id)),
                "SCHEMA" if name == crate::command::information_schema::SCHEMA_NAME => Err(-1),
                "SCHEMA" => {
                    let s = self.schemas.get(name)?;
                    if s.owner.is_none() { Err(s.id) } else { Ok(ObjectRef::Schema(s.id)) }
                }
                "USER" => Ok(ObjectRef::User(self.users.get(name)?.id)),
                _ => return None,
            }),
        }
    }

    /// `LobStorageMap.getInputStream(lobId, -1)`: a LOB's bytes through `lobMap` and the stream store in
    /// `lobData`.
    pub fn read_lob(&self, lob_id: i64) -> R<Vec<u8>> {
        let mv = self.store.store();
        let not_found = || DbException::get(message::IO_EXCEPTION_1, &[&format!("Lob not found: {lob_id}")]);
        let lob_map = MapId(mv.map_id("lobMap").db()?.ok_or_else(not_found)?);
        let data_map = mv.map_id("lobData").db()?.map(MapId);
        match mv.get(lob_map, &Datum::Long(lob_id)).db()? {
            Some(Datum::BlobMeta(meta)) => {
                let mut out = Vec::new();
                crate::db::read_stream_into(mv, data_map, &meta.stream_store_id, &mut out).db()?;
                Ok(out)
            }
            _ => Err(not_found()),
        }
    }

    /// `MVMap.lastKey()` of a row map with `Long` keys (0 when empty).
    pub fn map_last_long_key(&self, map: MapId) -> R<i64> {
        Ok(match self.store.store().last_key(map).db()? {
            Some(Datum::Long(k)) => k,
            _ => 0,
        })
    }

    /// `TransactionStore.hasMap(name)`.
    pub fn has_map(&self, name: &str) -> R<bool> {
        Ok(self.store.store().map_id(name).db()?.is_some())
    }

    /// `MVSecondaryIndex` map creation: `index.<id>` opened and committed in a transaction of its own.
    pub fn create_index_map(
        &mut self,
        index_id: i32,
        column_count: usize,
        columns: &[IndexColumn],
        volatile: bool,
    ) -> R<MapId> {
        let t = self.store.begin().db()?;
        let rt = RowType {
            column_count: column_count as i32,
            sort_types: Some(columns.iter().map(|c| c.sort_type).collect()),
            indexes: Some(columns.iter().map(|c| c.column_id as i32).collect()),
            store_keys: true,
        };
        let m = self
            .store
            .open_map(t, &format!("index.{index_id}"), Some(DataType::Row(rt)), Some(DataType::NullValue))
            .db()?;
        self.store.store_mut().set_volatile(m.map, volatile).db()?;
        self.store.commit(t).db()?;
        Ok(m.map)
    }

    /// The rows of a table a transaction sees (`MVPrimaryIndex.find` over everything), with their keys.
    pub fn table_rows(&mut self, tx: Tx, table_id: i32) -> R<Vec<SearchRow>> {
        let map = self.table(table_id).primary.map;
        let m = self.store.open_map_x(tx, map).db()?;
        let typed = self.typed_columns(table_id);
        let mut out = Vec::new();
        for (k, v) in self.store.entries(m, None, None, false).db()? {
            if let (Datum::Long(key), Datum::Row(row)) = (k, v) {
                let mut row = std::sync::Arc::unwrap_or_clone(row);
                row.key = key;
                self.apply_column_types(table_id, &typed, &mut row);
                out.push(row);
            }
        }
        Ok(out)
    }

    /// The columns whose stored values need their type applied when read (ENUM, also inside arrays and rows).
    fn typed_columns(&self, table_id: i32) -> Vec<usize> {
        let t = self.table(table_id);
        (0..t.columns.len()).filter(|&i| crate::value::ops::needs_column_type(&t.columns[i].type_info)).collect()
    }

    /// `ValueDataType.readValue` with the column types: see [`crate::value::ops::apply_column_type`].
    fn apply_column_types(&self, table_id: i32, typed: &[usize], row: &mut SearchRow) {
        if typed.is_empty() {
            return;
        }
        let t = self.table(table_id);
        for &i in typed {
            if let Some(Some(v)) = row.values.get_mut(i) {
                crate::value::ops::apply_column_type(v, &t.columns[i].type_info);
            }
        }
    }

    /// The row count a transaction sees.
    pub fn table_row_count(&mut self, tx: Tx, table_id: i32) -> R<i64> {
        let map = self.table(table_id).primary.map;
        let m = self.store.open_map_x(tx, map).db()?;
        self.store.size(m).db()
    }

    /// `MVTable.addRow`: primary index first, then the secondary indexes, under a savepoint.
    pub fn add_row(&mut self, tx: Tx, table_id: i32, mut row: SearchRow) -> R<i64> {
        self.next_modification_data_id();
        let savepoint = self.store.set_savepoint(tx).db()?;
        let r = (|| -> R<()> {
            self.primary_add(tx, table_id, &mut row)?;
            for index_id in self.table(table_id).indexes.clone() {
                self.index_add(tx, table_id, index_id, &row)?;
            }
            Ok(())
        })();
        if let Err(e) = r {
            self.store.rollback_to_savepoint(tx, savepoint).db()?;
            return Err(self.convert_row_exception(e));
        }
        self.analyze_if_required(table_id);
        Ok(row.key)
    }

    /// `ANALYZE_AUTO` / `ANALYZE_SAMPLE` as the database was opened with them.
    pub fn analyze_setting(&self, name: &str, default: i32) -> i32 {
        self.db_settings.map.get(name).and_then(|v| v.as_deref()).and_then(|v| v.trim().parse().ok()).unwrap_or(default)
    }

    /// `MVTable.analyzeIfRequired`: every `nextAnalyze`-th change marks the table for `SessionLocal.analyzeTables`,
    /// and `nextAnalyze` doubles (up to `Integer.MAX_VALUE / 2`).
    fn analyze_if_required(&mut self, table_id: i32) {
        let auto = self.analyze_setting("ANALYZE_AUTO", 2000);
        if auto <= 0 {
            return;
        }
        let entry = self.analyze_counters.entry(table_id).or_insert((auto, auto));
        entry.0 -= 1;
        if entry.0 == 0 {
            if entry.1 <= i32::MAX / 2 {
                entry.1 *= 2;
            }
            entry.0 = entry.1;
            let marked = self.tables_to_analyze.entry(self.current_session).or_default();
            if !marked.contains(&table_id) {
                marked.push(table_id);
            }
        }
    }

    /// The analyze state of a table before `TRUNCATE` removes its rows one by one: `MVTable.truncate` is not a row
    /// change, it only sets `changesUntilAnalyze` back to `nextAnalyze`.
    pub fn analyze_state(&self, session_id: i32, table_id: i32) -> (Option<(i32, i32)>, bool) {
        let marked = self.tables_to_analyze.get(&session_id).is_some_and(|m| m.contains(&table_id));
        (self.analyze_counters.get(&table_id).copied(), marked)
    }

    /// `MVTable.truncate` after [`Self::analyze_state`].
    pub fn restore_analyze_state(&mut self, session_id: i32, table_id: i32, before: (Option<(i32, i32)>, bool)) {
        match before.0 {
            Some((_, next)) => {
                self.analyze_counters.insert(table_id, (next, next));
            }
            None => {
                self.analyze_counters.remove(&table_id);
            }
        }
        if !before.1 {
            if let Some(m) = self.tables_to_analyze.get_mut(&session_id) {
                m.retain(|t| *t != table_id);
            }
        }
    }

    /// `isSysTableLocked()`: some session holds the `SYS` table's exclusive lock.
    pub fn sys_table_locked(&self) -> bool {
        self.session_locks.values().any(|l| l.iter().any(|(t, e)| *t == META_LOCK && *e))
    }

    /// `table.isLockedExclusively() && !table.isLockedExclusivelyBy(session)`.
    pub fn locked_exclusively_by_other(&self, session_id: i32, table_id: i32) -> bool {
        self.session_locks.iter().any(|(s, l)| *s != session_id && l.iter().any(|(t, e)| *t == table_id && *e))
    }

    /// `Table.hasSelectTrigger()`.
    pub fn table_has_select_trigger(&self, table_id: i32) -> bool {
        self.triggers.values().any(|t| t.target == crate::schema::trigger_object::TriggerTarget::Table(table_id) && t.is_select_trigger())
    }

    /// `MVTable.convertException` as `addRow` applies it: a page that could not be read or written while the row was
    /// added is IO_EXCEPTION_1 naming the file (`Store.convertMVStoreException`). The same failure while rows are
    /// read for a delete, an update or a query stays GENERAL_ERROR_1, as in H2 (probe of the 2.3.230 jar).
    fn convert_row_exception(&self, e: DbException) -> DbException {
        const STORE: &str = "org.h2.mvstore.MVStoreException: ";
        let failed_io = e.error_code == message::GENERAL_ERROR_1
            && (e.original_message.contains(&format!("{STORE}Reading from file "))
                || e.original_message.contains(&format!("{STORE}Writing to ")));
        if failed_io {
            DbException::get(message::IO_EXCEPTION_1, &[&store_file_name(&self.name, &self.file)])
        } else {
            e
        }
    }

    /// `MVTable.lockRow` (`MVPrimaryIndex.lockRow`, `TransactionMap.lock`): locks the row of `key` for `tx` and
    /// returns whether it still exists. A row held by another open transaction fails at once with
    /// `LOCK_TIMEOUT_1` naming the table (`MVTable.convertLockException`), the error H2 gives once its wait ran out;
    /// the store keeps the conflict for a caller that waits ([`crate::mvstore::tx::TransactionStore::take_conflict`]).
    pub fn lock_row(&mut self, tx: Tx, table_id: i32, key: i64, timeout_millis: i32) -> R<bool> {
        let map = self.table(table_id).primary.map;
        if map.0 < 0 {
            // a view written through INSTEAD OF triggers: not row lockable
            return Ok(true);
        }
        let m = self.store.open_map_x(tx, map).db()?;
        match self.store.lock(m, Datum::Long(key), timeout_millis) {
            Ok(v) => Ok(v.is_some()),
            Err(e) => Err(self.convert_lock_exception(table_id, e)),
        }
    }

    /// [`Self::lock_row`] giving the row as the lock found it (`MVTable.lockRow` returns the row's latest version, which
    /// a statement whose snapshot was taken before the wait replaces its own row by), `None` for a deleted row.
    pub fn lock_row_latest(&mut self, tx: Tx, table_id: i32, row: &SearchRow, timeout_millis: i32) -> R<Option<SearchRow>> {
        let key = row.key;
        let map = self.table(table_id).primary.map;
        if map.0 < 0 {
            // a view written through INSTEAD OF triggers: not row lockable
            return Ok(Some(row.clone()));
        }
        let m = self.store.open_map_x(tx, map).db()?;
        match self.store.lock(m, Datum::Long(key), timeout_millis) {
            Ok(Some(Datum::Row(row))) => {
                let typed = self.typed_columns(table_id);
                let mut row = std::sync::Arc::unwrap_or_clone(row);
                row.key = key;
                self.apply_column_types(table_id, &typed, &mut row);
                Ok(Some(row))
            }
            Ok(_) => Ok(None),
            Err(e) => Err(self.convert_lock_exception(table_id, e)),
        }
    }

    /// `MVTable.convertLockException`.
    pub fn convert_lock_exception(&self, table_id: i32, e: crate::mvstore::MvStoreError) -> DbException {
        let name = self.table(table_id).name.clone();
        match e.code {
            crate::mvstore::error::ERROR_TRANSACTION_LOCKED => DbException::get(message::LOCK_TIMEOUT_1, &[&name]),
            crate::mvstore::error::ERROR_TRANSACTIONS_DEADLOCK => DbException::get(message::DEADLOCK_1, &[&name]),
            _ => store_error(e),
        }
    }

    /// The table whose primary (`table.<id>`) or secondary (`index.<id>`) map is `map_name`.
    pub fn table_of_map(&self, map_name: &str) -> Option<i32> {
        if let Some(id) = map_name.strip_prefix("table.").and_then(|n| n.parse::<i32>().ok()) {
            return self.tables.contains_key(&id).then_some(id);
        }
        let index = map_name.strip_prefix("index.").and_then(|n| n.parse::<i32>().ok())?;
        self.tables.values().find(|t| t.indexes.contains(&index)).map(|t| t.id)
    }

    /// `MVTable.removeRow`: secondary indexes in reverse order, then the primary index.
    pub fn remove_row(&mut self, tx: Tx, table_id: i32, row: &SearchRow) -> R<()> {
        self.next_modification_data_id();
        let savepoint = self.store.set_savepoint(tx).db()?;
        let r = (|| -> R<()> {
            for index_id in self.table(table_id).indexes.clone().iter().rev() {
                self.index_remove(tx, table_id, *index_id, row)?;
            }
            let map = self.table(table_id).primary.map;
            let m = self.store.open_map_x(tx, map).db()?;
            if self.store.remove(m, Datum::Long(row.key)).db()?.is_none() {
                return Err(self.row_not_found_when_deleting(table_id, None, row));
            }
            Ok(())
        })();
        if let Err(e) = r {
            self.store.rollback_to_savepoint(tx, savepoint).db()?;
            return Err(e);
        }
        self.analyze_if_required(table_id);
        Ok(())
    }

    /// `MVTable.updateRow`: the new row keeps the old key; each index updates in order.
    pub fn update_row(&mut self, tx: Tx, table_id: i32, old: &SearchRow, mut new: SearchRow) -> R<()> {
        new.key = old.key;
        self.next_modification_data_id();
        let savepoint = self.store.set_savepoint(tx).db()?;
        let r = (|| -> R<()> {
            // MVPrimaryIndex.update
            let main = self.table(table_id).primary.main_index_column;
            if let Some(c) = main {
                let nk = new.values.get(c).cloned().flatten().and_then(|v| v.as_i64()).unwrap_or(new.key);
                if nk != old.key {
                    // the row key changes: remove and add
                    let map = self.table(table_id).primary.map;
                    let m = self.store.open_map_x(tx, map).db()?;
                    if self.store.remove(m, Datum::Long(old.key)).db()?.is_none() {
                        return Err(self.row_not_found_when_deleting(table_id, None, old));
                    }
                    new.key = 0;
                    self.primary_add(tx, table_id, &mut new)?;
                } else {
                    self.primary_put(tx, table_id, old, &new)?;
                }
            } else {
                self.primary_put(tx, table_id, old, &new)?;
            }
            for index_id in self.table(table_id).indexes.clone() {
                self.index_update(tx, table_id, index_id, old, &new)?;
            }
            Ok(())
        })();
        if let Err(e) = r {
            self.store.rollback_to_savepoint(tx, savepoint).db()?;
            return Err(e);
        }
        self.analyze_if_required(table_id);
        Ok(())
    }

    fn primary_put(&mut self, tx: Tx, table_id: i32, old: &SearchRow, new: &SearchRow) -> R<()> {
        let map = self.table(table_id).primary.map;
        let m = self.store.open_map_x(tx, map).db()?;
        let stored = Datum::Row(std::sync::Arc::new(SearchRow { key: 0, values: new.values.clone() }));
        if self.store.put(m, Datum::Long(old.key), stored).db()?.is_none() {
            return Err(self.row_not_found_when_deleting(table_id, None, old));
        }
        Ok(())
    }

    /// `MVPrimaryIndex.add`.
    fn primary_add(&mut self, tx: Tx, table_id: i32, row: &mut SearchRow) -> R<()> {
        let (map, main) = {
            let t = self.table(table_id);
            (t.primary.map, t.primary.main_index_column)
        };
        match main {
            None => {
                if row.key == 0 {
                    let t = self.table_mut(table_id);
                    t.primary.last_key += 1;
                    row.key = t.primary.last_key;
                }
            }
            Some(c) => {
                row.key = row.values.get(c).cloned().flatten().and_then(|v| v.as_i64()).unwrap_or(0);
            }
        }
        let m = self.store.open_map_x(tx, map).db()?;
        let key = Datum::Long(row.key);
        let stored = Datum::Row(std::sync::Arc::new(SearchRow { key: 0, values: row.values.clone() }));
        if let Some(Datum::Row(old)) = self.store.put_if_absent(m, key.clone(), stored).db()? {
            let mut old = std::sync::Arc::unwrap_or_clone(old);
            old.key = row.key;
            self.duplicate_row_key = Some(row.key);
            let committed =
                self.store.get(m, &key).db()?.is_some() || self.store.get_from_snapshot(m, &key).db()?.is_some();
            let msg = format!("{} {}", self.duplicate_primary_key_message(table_id), self.row_trace(table_id, &old));
            return Err(DbException::get(
                if committed { message::DUPLICATE_KEY_1 } else { message::CONCURRENT_UPDATE_1 },
                &[&msg],
            ));
        }
        let t = self.table_mut(table_id);
        if row.key > t.primary.last_key {
            t.primary.last_key = row.key;
        }
        Ok(())
    }

    /// `MVPrimaryIndex.getDuplicatePrimaryKeyMessage(mainIndexColumn)`.
    fn duplicate_primary_key_message(&self, table_id: i32) -> String {
        let t = self.table(table_id);
        let mut b = String::from("PRIMARY KEY ON ");
        b.push_str(&format!("{}.{}", t.schema, t.name));
        if let Some(c) = t.primary.main_index_column {
            b.push('(');
            b.push_str(&t.columns[c].name);
            b.push(')');
        }
        b
    }

    /// `Row.toString()`: `( /* key:1 */ v1, v2 )` with trace SQL values.
    pub fn row_trace(&self, _table_id: i32, row: &SearchRow) -> String {
        let vals: Vec<String> =
            row.values.iter().map(|v| crate::value::ops::get_trace_sql(v.as_ref().unwrap_or(&Value::Null))).collect();
        format!("( /* key:{} */ {})", row.key, vals.join(", "))
    }

    fn row_not_found_when_deleting(&self, table_id: i32, index: Option<i32>, row: &SearchRow) -> DbException {
        let name = match index {
            Some(i) => self.indexes[&i].name.clone(),
            None => format!("{}_DATA", self.table(table_id).name),
        };
        DbException::get(message::ROW_NOT_FOUND_WHEN_DELETING_1, &[&format!("{}: {}", name, row.key)])
    }

    /// `MVSecondaryIndex.convertToKey`: the indexed columns and the row key.
    fn index_key(&self, table_id: i32, index_id: i32, row: &SearchRow) -> SearchRow {
        let n = self.table(table_id).columns.len();
        let mut values = vec![None; n];
        for c in &self.indexes[&index_id].columns {
            values[c.column_id] = Some(row.values.get(c.column_id).cloned().flatten().unwrap_or(Value::Null));
        }
        SearchRow { key: row.key, values }
    }

    /// `Index.needsUniqueCheck(row)`.
    fn needs_unique_check(&self, index_id: i32, row: &SearchRow) -> bool {
        let index = &self.indexes[&index_id];
        if index.unique_column_count == 0 {
            return false;
        }
        let is_null = |c: usize| matches!(row.values.get(c), None | Some(None) | Some(Some(Value::Null)));
        let cols = &index.columns[..index.unique_column_count];
        match index.index_type.effective_nulls_distinct() {
            None => false,
            Some(crate::command::ast::NullsDistinct::NotDistinct) => true,
            Some(crate::command::ast::NullsDistinct::Distinct) => cols.iter().all(|c| !is_null(c.column_id)),
            Some(crate::command::ast::NullsDistinct::AllDistinct) => cols.iter().any(|c| !is_null(c.column_id)),
        }
    }

    /// `MVSecondaryIndex.add`.
    fn index_add(&mut self, tx: Tx, table_id: i32, index_id: i32, row: &SearchRow) -> R<()> {
        if let IndexStorage::Spatial(map) = self.indexes[&index_id].storage {
            // MVSpatialIndex.add: a key without a rectangle is not added
            let Some(key) = self.spatial_key(index_id, row) else { return Ok(()) };
            let m = self.store.open_map_x(tx, map).db()?;
            self.store.put(m, Datum::Spatial(key), Datum::Value(Value::Null)).db()?;
            return Ok(());
        }
        let IndexStorage::Secondary(map) = self.indexes[&index_id].storage else { return Ok(()) };
        let m = self.store.open_map_x(tx, map).db()?;
        let check = self.needs_unique_check(index_id, row);
        if check {
            let rr = !self.store.isolation_level(tx).db()?.allow_non_repeatable_read();
            self.check_unique(m, table_id, index_id, row, rr, i64::MIN)?;
        }
        let key = self.index_key(table_id, index_id, row);
        self.store.put(m, Datum::Row(std::sync::Arc::new(key)), Datum::Value(Value::Null)).db()?;
        if check {
            self.check_unique(m, table_id, index_id, row, false, row.key)?;
        }
        Ok(())
    }

    /// `MVSecondaryIndex.checkUnique(repeatableRead, map, row, newKey)`.
    fn check_unique(
        &mut self,
        m: crate::mvstore::tx::TxMap,
        table_id: i32,
        index_id: i32,
        row: &SearchRow,
        repeatable_read: bool,
        new_key: i64,
    ) -> R<()> {
        let index = self.indexes[&index_id].clone();
        let mut from = self.index_key(table_id, index_id, row);
        // only the unique columns take part
        for c in &index.columns[index.unique_column_count..] {
            from.values[c.column_id] = None;
        }
        from.key = i64::MIN;
        let mut to = from.clone();
        to.key = i64::MAX;
        let (from, to) = (Datum::Row(std::sync::Arc::new(from)), Datum::Row(std::sync::Arc::new(to)));
        if repeatable_read {
            for (k, _) in self.store.entries(m, Some(&from), Some(&to), false).db()? {
                if let Datum::Row(r) = &k {
                    if r.key != new_key && !self.store.is_deleted_by_current_transaction(m, &k).db()? {
                        self.duplicate_row_key = Some(r.key);

                        return Err(self.duplicate_key(table_id, index_id, r));
                    }
                }
            }
        }
        for k in self.store.keys_uncommitted(m, Some(&from), Some(&to)).db()? {
            if let Datum::Row(r) = &k {
                if r.key != new_key {
                    if self.store.get(m, &k).db()?.is_some() {
                        self.duplicate_row_key = Some(r.key);

                        return Err(self.duplicate_key(table_id, index_id, r));
                    }
                    return Err(DbException::get(message::CONCURRENT_UPDATE_1, &[&self.table(table_id).name]));
                }
            }
        }
        Ok(())
    }

    /// `BaseIndex.getDuplicateKeyException(k.toString())` for the index row `existing` already holds the key
    /// (`MVSecondaryIndex.checkUnique`): its key and values as `SimpleRowValue.toString()` prints a one-column index
    /// row (`( /* 7 */ v )`) and `DefaultRow.toString()` a `Sparse` one of several columns (`( /* key:7 */ a, b)`).
    fn duplicate_key(&self, table_id: i32, index_id: i32, existing: &SearchRow) -> DbException {
        let index = &self.indexes[&index_id];
        let t = self.table(table_id);
        let mut b = format!("{}.{} ON {}.{}(", index.schema, index.name, t.schema, t.name);
        b.push_str(
            &index.columns[..index.unique_column_count.max(1).min(index.columns.len())]
                .iter()
                .map(|c| {
                    let mut s = c.column_name.clone();
                    if c.sort_type & crate::command::ast::sort_order::DESCENDING != 0 {
                        s.push_str(" DESC");
                    }
                    if c.sort_type & crate::command::ast::sort_order::NULLS_FIRST != 0 {
                        s.push_str(" NULLS FIRST");
                    } else if c.sort_type & crate::command::ast::sort_order::NULLS_LAST != 0 {
                        s.push_str(" NULLS LAST");
                    }
                    s
                })
                .collect::<Vec<_>>()
                .join(", "),
        );
        b.push(')');
        let vals: Vec<String> = index.columns[..index.unique_column_count.max(1).min(index.columns.len())]
            .iter()
            .map(|c| {
                crate::value::ops::get_trace_sql(
                    existing.values.get(c.column_id).cloned().flatten().as_ref().unwrap_or(&Value::Null),
                )
            })
            .collect();
        if vals.len() == 1 {
            b.push_str(&format!(" VALUES ( /* {} */ {} )", existing.key, vals[0]));
        } else {
            b.push_str(&format!(" VALUES ( /* key:{} */ {})", existing.key, vals.join(", ")));
        }
        DbException::get(message::DUPLICATE_KEY_1, &[&b])
    }

    /// `MVSecondaryIndex.remove`.
    fn index_remove(&mut self, tx: Tx, table_id: i32, index_id: i32, row: &SearchRow) -> R<()> {
        if let IndexStorage::Spatial(map) = self.indexes[&index_id].storage {
            // MVSpatialIndex.remove
            let Some(key) = self.spatial_key(index_id, row) else { return Ok(()) };
            let m = self.store.open_map_x(tx, map).db()?;
            if self.store.remove(m, Datum::Spatial(key)).db()?.is_none() {
                return Err(self.row_not_found_when_deleting(table_id, Some(index_id), row));
            }
            return Ok(());
        }
        let IndexStorage::Secondary(map) = self.indexes[&index_id].storage else { return Ok(()) };
        let m = self.store.open_map_x(tx, map).db()?;
        let key = self.index_key(table_id, index_id, row);
        if self.store.remove(m, Datum::Row(std::sync::Arc::new(key))).db()?.is_none() {
            return Err(self.row_not_found_when_deleting(table_id, Some(index_id), row));
        }
        Ok(())
    }

    /// `MVSecondaryIndex.update` (remove + add when the index row changes).
    fn index_update(&mut self, tx: Tx, table_id: i32, index_id: i32, old: &SearchRow, new: &SearchRow) -> R<()> {
        if matches!(self.indexes[&index_id].storage, IndexStorage::Spatial(_)) {
            // `Index.update`: remove, then add (only `MVSecondaryIndex` compares the index rows first)
            self.index_remove(tx, table_id, index_id, old)?;
            return self.index_add(tx, table_id, index_id, new);
        }
        if !matches!(self.indexes[&index_id].storage, IndexStorage::Secondary(_)) {
            return Ok(());
        }
        if self.index_key(table_id, index_id, old) != self.index_key(table_id, index_id, new) {
            self.index_remove(tx, table_id, index_id, old)?;
            self.index_add(tx, table_id, index_id, new)?;
        }
        Ok(())
    }

    /// Row keys of an index range scan: entries whose indexed columns lie between `first` and `last` (column
    /// values compared in index order; `None` bounds are open), in index order.
    pub fn index_scan(
        &mut self,
        tx: Tx,
        index_id: i32,
        first: Option<&SearchRow>,
        last: Option<&SearchRow>,
    ) -> R<Vec<i64>> {
        let IndexStorage::Secondary(map) = self.indexes[&index_id].storage else {
            return Err(DbException::internal("not a secondary index"));
        };
        let m = self.store.open_map_x(tx, map).db()?;
        let from =
            first.map(|r| Datum::Row(std::sync::Arc::new(SearchRow { key: i64::MIN, values: r.values.clone() })));
        let to = last.map(|r| Datum::Row(std::sync::Arc::new(SearchRow { key: i64::MAX, values: r.values.clone() })));
        let mut out = Vec::new();
        for (k, _) in self.store.entries(m, from.as_ref(), to.as_ref(), false).db()? {
            if let Datum::Row(r) = k {
                out.push(r.key);
            }
        }
        Ok(out)
    }

    /// `MVSpatialIndex.getKey(row)`: the row key and the single-precision bounding box of the indexed geometry; none
    /// for a NULL or an empty geometry (a null key).
    fn spatial_key(&self, index_id: i32, row: &SearchRow) -> Option<SpatialKey> {
        let column = self.indexes[&index_id].columns[0].column_id;
        let Some(Some(Value::Geometry(ewkb))) = row.values.get(column) else { return None };
        let Ok(Some(e)) = crate::util::geometry::envelope(ewkb) else { return None };
        Some(SpatialKey::new(row.key, &[e[0] as f32, e[1] as f32, e[2] as f32, e[3] as f32]))
    }

    /// What an `MVSpatialIndex` holds as a transaction sees it (`SpatialKeyIterator` over `keyIterator(null)`): the
    /// row key and the box (`minx, maxx, miny, maxy`) of every key, in the tree order of the R-tree map.
    pub fn spatial_entries(&mut self, tx: Tx, index_id: i32) -> R<Vec<(i64, [f32; 4])>> {
        self.spatial_find(tx, index_id, None)
    }

    /// `MVSpatialIndex.findByGeometry`: the keys whose box intersects `wanted` (all without one), in tree order.
    pub fn spatial_find(&mut self, tx: Tx, index_id: i32, wanted: Option<[f32; 4]>) -> R<Vec<(i64, [f32; 4])>> {
        let IndexStorage::Spatial(map) = self.indexes[&index_id].storage else {
            return Err(DbException::internal("not a spatial index"));
        };
        let m = self.store.open_map_x(tx, map).db()?;
        let test = wanted.map(|w| SpatialKey::new(0, &w));
        let keys = self.store.spatial_keys(m, test.as_ref()).db()?;
        Ok(keys.into_iter().map(|k| (k.id, [k.min(0), k.max(0), k.min(1), k.max(1)])).collect())
    }

    /// `MVSpatialIndex.getEstimatedBounds`: the union of the keys of the root page (`minx, maxx, miny, maxy`).
    pub fn spatial_estimated_bounds(&mut self, tx: Tx, index_id: i32) -> R<Option<[f32; 4]>> {
        let IndexStorage::Spatial(map) = self.indexes[&index_id].storage else {
            return Err(DbException::internal("not a spatial index"));
        };
        let m = self.store.open_map_x(tx, map).db()?;
        let mut bounds: Option<[f32; 4]> = None;
        for k in self.store.spatial_root_keys(m).db()? {
            let b = [k.min(0), k.max(0), k.min(1), k.max(1)];
            bounds = Some(match bounds {
                None => b,
                Some(a) => [a[0].min(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].max(b[3])],
            });
        }
        Ok(bounds)
    }

    /// `MVSpatialIndex.truncate`: the R-tree map is cleared (`TransactionMap.clear`), whatever the removed rows left.
    pub fn truncate_spatial_indexes(&mut self, tx: Tx, table_id: i32) -> R<()> {
        for index_id in self.table(table_id).indexes.clone() {
            if let IndexStorage::Spatial(map) = self.indexes[&index_id].storage {
                let m = self.store.open_map_x(tx, map).db()?;
                self.store.clear(m).db()?;
            }
        }
        Ok(())
    }

    /// `MVSpatialIndex` map creation: `index.<id>` opened and committed in a transaction of its own.
    pub fn create_spatial_index_map(&mut self, index_id: i32, volatile: bool) -> R<MapId> {
        let t = self.store.begin().db()?;
        let map = self.store.open_spatial_map(&format!("index.{index_id}")).db()?;
        self.store.store_mut().set_volatile(map, volatile).db()?;
        self.store.commit(t).db()?;
        Ok(map)
    }

    /// `MVPrimaryIndex.getRow(session, key)`.
    pub fn get_row(&mut self, tx: Tx, table_id: i32, key: i64) -> R<Option<SearchRow>> {
        let map = self.table(table_id).primary.map;
        let m = self.store.open_map_x(tx, map).db()?;
        // MVPrimaryIndex.getRow: map.getFromSnapshot(key), the value as the transaction's isolation level sees it
        Ok(match self.store.get_from_snapshot(m, &Datum::Long(key)).db()? {
            Some(Datum::Row(r)) => {
                let mut r = std::sync::Arc::unwrap_or_clone(r);
                r.key = key;
                let typed = self.typed_columns(table_id);
                self.apply_column_types(table_id, &typed, &mut r);
                Some(r)
            }
            _ => None,
        })
    }

    /// Adds an index to a table (`MVTable.addIndex`): a delegate index when it is a primary key over one integer
    /// column of an empty table without such a key yet, a secondary index map otherwise (filled from the
    /// table's rows).
    #[allow(clippy::too_many_arguments)]
    pub fn table_add_index(
        &mut self,
        tx: Tx,
        table_id: i32,
        name: &str,
        index_id: i32,
        mut columns: Vec<IndexColumn>,
        unique_column_count: usize,
        index_type: IndexType,
        comment: Option<String>,
    ) -> R<i32> {
        // MVSpatialIndex's constructor
        if index_type.spatial {
            if columns.len() != 1 {
                return Err(DbException::unsupported("Can only index one column"));
            }
            use crate::command::ast::sort_order::*;
            let c = &columns[0];
            if c.sort_type & DESCENDING != 0 {
                return Err(DbException::unsupported("Cannot index in descending order"));
            }
            if c.sort_type & NULLS_FIRST != 0 {
                return Err(DbException::unsupported("Nulls first is not supported"));
            }
            if c.sort_type & NULLS_LAST != 0 {
                return Err(DbException::unsupported("Nulls last is not supported"));
            }
            let col = &self.table(table_id).columns[c.column_id];
            if col.type_info.value_type != crate::value::type_info::vt::GEOMETRY {
                return Err(DbException::unsupported(&format!(
                    "Spatial index on non-geometry column, {}",
                    col.get_create_sql(false)
                )));
            }
        }
        // Index.checkIndexColumnTypes
        for c in &columns {
            let col = &self.table(table_id).columns[c.column_id];
            if !col.type_info.is_indexable() {
                return Err(DbException::get(
                    message::FEATURE_NOT_SUPPORTED_1,
                    &[&format!("Index on column: {}", col.get_create_sql(false))],
                ));
            }
        }
        // prepareColumns
        if index_type.primary_key {
            for c in &columns {
                if self.table(table_id).columns[c.column_id].nullable {
                    let n = self.table(table_id).columns[c.column_id].name.clone();
                    return Err(DbException::get(message::COLUMN_MUST_NOT_BE_NULLABLE_1, &[&n]));
                }
            }
            for c in &columns {
                self.table_mut(table_id).columns[c.column_id].primary_key = true;
            }
        } else if !index_type.spatial {
            use crate::command::ast::sort_order::*;
            for c in columns.iter_mut() {
                if c.sort_type & (NULLS_FIRST | NULLS_LAST) == 0 {
                    // DefaultNullOrdering.addExplicitNullOrdering
                    c.sort_type |= self.explicit_null_ordering(c.sort_type & DESCENDING != 0);
                }
            }
        }
        let (main_now, row_count_max) = {
            let t = self.table(table_id);
            (t.primary.main_index_column, t.primary.map)
        };
        let main = if main_now.is_some() {
            None
        } else {
            main_index_column(&index_type, &columns, &self.table(table_id).columns)
        };
        let has_rows = {
            let m = self.store.open_map_x(tx, row_count_max).db()?;
            self.store.size_max(m).db()? != 0
        };
        // MVTable.addIndex: while starting, an index with a map of its own can't be a delegate; otherwise a
        // table with rows gets a secondary index
        let main = if self.starting {
            if self.has_map(&format!("index.{index_id}"))? { None } else { main }
        } else if has_rows {
            None
        } else {
            main
        };
        let storage = if let Some(c) = main {
            self.table_mut(table_id).primary.main_index_column = Some(c);
            IndexStorage::Delegate
        } else if index_type.spatial {
            let volatile = !self.table(table_id).persist_data || !index_type.persistent;
            IndexStorage::Spatial(self.create_spatial_index_map(index_id, volatile)?)
        } else {
            let n = self.table(table_id).columns.len();
            // MVSecondaryIndex: volatile when the table keeps no data on disk or the index is not persistent
            let volatile = !self.table(table_id).persist_data || !index_type.persistent;
            IndexStorage::Secondary(self.create_index_map(index_id, n, &columns, volatile)?)
        };
        let schema = self.table(table_id).schema.clone();
        let index = Index {
            id: index_id,
            schema,
            name: name.to_string(),
            table_id,
            columns,
            unique_column_count,
            index_type,
            storage: storage.clone(),
            comment,
        };
        self.indexes.insert(index_id, index);
        // rebuild from existing rows (MVSecondaryIndex.needRebuild: its map is empty)
        if let IndexStorage::Secondary(map) | IndexStorage::Spatial(map) = storage {
            let index_empty = {
                let m = self.store.open_map_x(tx, map).db()?;
                self.store.size_max(m).db()? == 0
            };
            if has_rows && index_empty {
                let rows = self.table_rows(tx, table_id)?;
                let r = self.rebuild_index(tx, table_id, index_id, rows);
                if let Err(e) = r {
                    self.free_unique_name(name);
                    if let IndexStorage::Secondary(map) | IndexStorage::Spatial(map) = storage {
                        let m = self.store.open_map_x(tx, map).db()?;
                        self.store.remove_map(m).db()?;
                    }
                    self.indexes.remove(&index_id);
                    return Err(e);
                }
            }
        }
        if table_id != 0 {
            self.add_schema_object(tx, ObjectRef::Index(index_id))?;
        }
        self.table_mut(table_id).indexes.push(index_id);
        Ok(index_id)
    }

    /// `Store.nextTemporaryMapName`.
    fn next_temporary_map_name(&mut self) -> String {
        let n = self.temporary_map_id;
        self.temporary_map_id += 1;
        format!("temp.{n}")
    }

    /// The row type of the map of an index (`MVSecondaryIndex`'s `RowDataType`).
    fn index_row_type(&self, table_id: i32, index_id: i32) -> RowType {
        let index = &self.indexes[&index_id];
        RowType {
            column_count: self.table(table_id).columns.len() as i32,
            sort_types: Some(index.columns.iter().map(|c| c.sort_type).collect()),
            indexes: Some(index.columns.iter().map(|c| c.column_id as i32).collect()),
            store_keys: true,
        }
    }

    /// `MVTable.sortRows`: a stable sort by the index columns (`Index.compareRows`; the rows come in key order, so
    /// ties keep it, as `RowDataType.compareSearchRows` does).
    fn sort_rows_for_index(&self, table_id: i32, index_id: i32, rows: &mut [SearchRow]) -> R<()> {
        let rt = self.index_row_type(table_id, index_id);
        let mut failure = None;
        rows.sort_by(|a, b| match crate::value::codec::compare_search_rows(&rt, a, b) {
            Ok(o) => o,
            Err(e) => {
                failure.get_or_insert(e);
                std::cmp::Ordering::Equal
            }
        });
        match failure {
            Some(e) => Err(store_error(e)),
            None => Ok(()),
        }
    }

    /// `MVTable.rebuildIndex` of a new index over the rows of its table: a persistent secondary index is built by
    /// `rebuildIndexBlockMerge` (sorted batches of half `MAX_MEMORY_ROWS` rows go to temp maps, which
    /// `MVSecondaryIndex.addBufferedRows` merges into the index with `putCommitted`; the temp maps take map ids and
    /// are removed), anything else (in memory, spatial) by `rebuildIndexBuffered` (sorted batches added one by one).
    fn rebuild_index(&mut self, tx: Tx, table_id: i32, index_id: i32, rows: Vec<SearchRow>) -> R<()> {
        let total = rows.len() as i64;
        let block_merge = self.persistent && matches!(self.indexes[&index_id].storage, IndexStorage::Secondary(_));
        let max = i64::from(self.max_memory_rows);
        let batch_size = if block_merge { total.min(max / 2) } else { total.min(max) } as usize;
        let mut buffer: Vec<SearchRow> = Vec::new();
        let mut buffers: Vec<String> = Vec::new();
        let result = (|| -> R<()> {
            for row in rows {
                buffer.push(row);
                if buffer.len() >= batch_size {
                    self.sort_rows_for_index(table_id, index_id, &mut buffer)?;
                    if block_merge {
                        let name = self.next_temporary_map_name();
                        self.add_rows_to_buffer(table_id, index_id, &buffer, &name)?;
                        buffers.push(name);
                    } else {
                        for r in &buffer {
                            self.index_add(tx, table_id, index_id, r)?;
                        }
                    }
                    buffer.clear();
                }
            }
            self.sort_rows_for_index(table_id, index_id, &mut buffer)?;
            if !buffers.is_empty() {
                let name = self.next_temporary_map_name();
                self.add_rows_to_buffer(table_id, index_id, &buffer, &name)?;
                buffers.push(name);
                buffer.clear();
                self.add_buffered_rows(tx, table_id, index_id, &buffers)
            } else {
                for r in &buffer {
                    self.index_add(tx, table_id, index_id, r)?;
                }
                Ok(())
            }
        })();
        // `addBufferedRows`' finally: the temp maps go whatever happened
        for name in buffers {
            if let Some(id) = self.store.store().map_id(&name).db()? {
                self.store.store_mut().remove_map(MapId(id)).db()?;
            }
        }
        result
    }

    /// `MVSecondaryIndex.openMap(bufferName)` and `addRowsToBuffer`.
    fn add_rows_to_buffer(&mut self, table_id: i32, index_id: i32, rows: &[SearchRow], name: &str) -> R<()> {
        let rt = self.index_row_type(table_id, index_id);
        let map = self.store.store_mut().open_map(name, DataType::Row(rt), DataType::NullValue).db()?;
        for row in rows {
            let key = self.index_key(table_id, index_id, row);
            self.store.store_mut().put(map, Datum::Row(std::sync::Arc::new(key)), Datum::Value(Value::Null)).db()?;
        }
        Ok(())
    }

    /// `MVSecondaryIndex.addBufferedRows`: the buffers are merged in key order into the index map.
    fn add_buffered_rows(&mut self, tx: Tx, table_id: i32, index_id: i32, buffers: &[String]) -> R<()> {
        let IndexStorage::Secondary(map) = self.indexes[&index_id].storage else { return Ok(()) };
        let mut sources: Vec<VecDeque<SearchRow>> = Vec::new();
        for name in buffers {
            let id = self.store.store().map_id(name).db()?.expect("temp map");
            let mut q = VecDeque::new();
            for (k, _) in self.store.store().entries(MapId(id)).db()? {
                if let Datum::Row(r) = k {
                    q.push_back(std::sync::Arc::unwrap_or_clone(r));
                }
            }
            sources.push(q);
        }
        let rt = self.index_row_type(table_id, index_id);
        let m = self.store.open_map_x(tx, map).db()?;
        loop {
            // the source whose current row is the smallest
            let mut best: Option<usize> = None;
            for i in 0..sources.len() {
                let Some(cur) = sources[i].front() else { continue };
                best = match best {
                    None => Some(i),
                    Some(b) => {
                        let o = crate::value::codec::compare_search_rows(&rt, cur, sources[b].front().unwrap())
                            .map_err(store_error)?;
                        if o == std::cmp::Ordering::Less { Some(i) } else { Some(b) }
                    }
                };
            }
            let Some(b) = best else { break };
            let row = sources[b].pop_front().unwrap();
            if self.needs_unique_check(index_id, &row) {
                self.check_unique(m, table_id, index_id, &row, false, i64::MIN)?;
            }
            self.store.put_committed(m, Datum::Row(std::sync::Arc::new(row)), Datum::Value(Value::Null)).db()?;
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.file
    }

    /// A column's SQL type for a column reference.
    pub fn column_type(&self, table_id: i32, column: usize) -> TypeInfo {
        self.table(table_id).columns[column].type_info.clone()
    }
}

impl Database {
    /// `DefaultNullOrdering.addExplicitNullOrdering`: the `NULLS_FIRST` / `NULLS_LAST` bit of the database's
    /// default for an ascending or descending column.
    pub fn explicit_null_ordering(&self, descending: bool) -> i32 {
        use crate::command::ast::sort_order::{NULLS_FIRST, NULLS_LAST};
        let (asc, desc) = match self.default_null_ordering {
            1 => (NULLS_LAST, NULLS_FIRST),
            2 => (NULLS_FIRST, NULLS_FIRST),
            3 => (NULLS_LAST, NULLS_LAST),
            _ => (NULLS_FIRST, NULLS_LAST),
        };
        if descending { desc } else { asc }
    }

    /// `Database.close(fromShutdownHook)`: sequences flushed, the store committed and closed (the file lock goes);
    /// after `SHUTDOWN IMMEDIATELY` the store is closed without writing anything (`closeOpenFilesAndUnlock`:
    /// `store.closeImmediately()`). The database is unusable afterwards: [`Database::is_closed`] guards its
    /// sessions.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let immediately = self.shutdown == Some(crate::command::ast::ShutdownMode::Immediately);
        if !immediately {
            let _ = self.flush_sequences_without_margin();
        }
        // SAFETY: `closed` keeps every later access away from the taken store (sessions check `is_closed`)
        let ts = unsafe { std::mem::ManuallyDrop::take(&mut self.store) };
        if immediately {
            ts.into_store().close_immediately();
        } else if matches!(
            self.shutdown,
            Some(crate::command::ast::ShutdownMode::Compact | crate::command::ast::ShutdownMode::Defrag)
        ) && self.persistent
            && !ts.store().is_read_only()
        {
            compact_and_close(ts);
        } else if let Ok(mv) = ts.close() {
            let _ = mv.close();
        }
        // Database.closeFiles / deleteFilesOnDisconnect: the database file goes once the store is closed
        if self.delete_files_on_disconnect && self.persistent {
            #[cfg(feature = "fault-injection")]
            if let Some(layer) = crate::engine::file_layer::find(&self.name) {
                layer.delete(&self.file.to_string_lossy());
                return;
            }
            let _ = std::fs::remove_file(&self.file);
        }
    }

    /// `Database.closeAllSessionsExcept(session)` for `SHUTDOWN`, first half: an idle session is closed, which rolls
    /// back its open transaction (a prepared one stays in doubt); a session whose statement waits for a lock is
    /// suspended (`SessionLocal.suspend`: it ends that statement with `DATABASE_IS_IN_EXCLUSIVE_MODE` and closes), and
    /// the shutting session waits for it ([`Database::suspended_sessions_left`]). h2-rs's other sessions are closed by
    /// the database being closed ([`Database::is_closed`]); their open transactions are rolled back here.
    pub fn close_sessions_except(&mut self, session: i32) -> R<()> {
        for (id, info) in &self.session_infos {
            if *id != session && info.parked {
                self.suspended.insert(*id);
            }
        }
        for t in self.store.open_transactions().db()? {
            let owner = self.store.owner_id(t).db()?;
            if owner != session
                && !self.suspended.contains(&owner)
                && self.store.status(t).db()? == crate::mvstore::tx::STATUS_OPEN
            {
                self.store.rollback(t).db()?;
                self.unlock_all(owner);
            }
        }
        Ok(())
    }

    /// `Database.setExclusiveSession(session, closeOthers)`: false when another session has the database to itself.
    /// With `close_others` every other session is closed: an idle one at once (`SessionLocal.suspend` closes a
    /// sleeping session, its transaction rolled back), one whose statement waits for a lock is suspended and ends
    /// that statement with `DATABASE_IS_IN_EXCLUSIVE_MODE` (see [`Database::close_suspended_sessions`]).
    pub fn set_exclusive_session(&mut self, session: i32, close_others: bool) -> R<bool> {
        match self.exclusive_session {
            Some(other) if other != session => return Ok(false),
            _ => self.exclusive_session = Some(session),
        }
        if close_others {
            let others: Vec<(i32, bool)> =
                self.session_infos.iter().filter(|(id, _)| **id != session).map(|(id, i)| (*id, i.parked)).collect();
            for (id, parked) in others {
                if parked {
                    self.suspended.insert(id);
                } else {
                    self.abort_session(id)?;
                }
            }
        }
        Ok(true)
    }

    /// `Database.unsetExclusiveSession(session)`: false when another session has the database to itself.
    pub fn unset_exclusive_session(&mut self, session: i32) -> bool {
        match self.exclusive_session {
            Some(other) if other != session => false,
            _ => {
                self.exclusive_session = None;
                true
            }
        }
    }

    /// Whether a statement of `session` has to wait: another session has the database to itself
    /// (`SessionLocal.waitIfExclusiveModeEnabled`).
    pub fn must_wait_for_exclusive(&self, session: i32) -> bool {
        self.exclusive_session.is_some_and(|e| e != session)
    }

    /// Whether the session was suspended by a `SHUTDOWN` while its statement waited; the suspension is spent.
    pub fn finish_suspended(&mut self, session: i32) -> bool {
        self.suspended.remove(&session)
    }

    /// How many suspended sessions have not ended their statement yet.
    pub fn suspended_sessions_left(&self) -> usize {
        self.suspended.len()
    }

    /// `Database.closeAllSessionsExcept`, second half: the suspended sessions' statements end, the sessions close and
    /// roll back (their transactions and locks go now), and the shutting session is done.
    pub fn close_suspended_sessions(&mut self) -> R<()> {
        let ids: Vec<i32> = self.suspended.iter().copied().collect();
        for t in self.store.open_transactions().db()? {
            let owner = self.store.owner_id(t).db()?;
            if ids.contains(&owner) && self.store.status(t).db()? == crate::mvstore::tx::STATUS_OPEN {
                self.store.rollback(t).db()?;
                self.unlock_all(owner);
            }
        }
        Ok(())
    }

    /// `Database.setBackgroundException`: the first failure is kept.
    pub fn set_background_exception(&self, e: DbException) {
        let mut b = self.background_exception.lock().unwrap_or_else(|e| e.into_inner());
        if b.is_none() {
            *b = Some(e);
        }
    }

    /// `Database.throwLastBackgroundException`: the recorded failure, once, wrapped so that it shows it was thrown here
    /// (the same error code, the first failure's message as its parameter).
    pub fn throw_last_background_exception(&self) -> R<()> {
        let b = self.background_exception.lock().unwrap_or_else(|e| e.into_inner()).take();
        match b {
            Some(b) => Err(DbException::get(b.error_code, &[&b.message()])),
            None => Ok(()),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// `Database.setWriteDelay(Constants.DEFAULT_WRITE_DELAY)` with the MVStore's background writer: a committed
    /// transaction no longer writes a chunk of its own; the caller ticks [`Database::write_in_background`] (at
    /// least every `max(10, delay / 3)` ms, as the writer thread sleeps) and the store is written once its changes
    /// are older than the delay. Without such a caller (the embedded API) every commit writes the store, as
    /// `WRITE_DELAY=0`. A memory or read-only database is left as it is.
    pub fn start_background_writer(&mut self) {
        if self.closed || !self.persistent || self.store.store().is_read_only() {
            return;
        }
        self.store.store_mut().set_auto_commit_delay_value(DEFAULT_WRITE_DELAY);
        self.store.auto_commit = false;
    }

    /// [`Database::start_background_writer`] at the point where H2's constructor sets the write delay, when the
    /// thread asked for it with [`open_with_background_writer`]: commits after that point (the master user's of a
    /// new database) are not written at once either.
    fn start_background_writer_on_open(&mut self) {
        if BACKGROUND_WRITER_ON_OPEN.with(|f| f.get()) {
            self.start_background_writer();
        }
    }

    /// `Database.setWriteDelay(value)`: the store's auto-commit delay. A running background writer stops at 0, where a
    /// commit writes the store itself again; a memory database has no delay to set.
    pub fn set_write_delay(&mut self, value: i32) {
        if self.closed || !self.persistent || self.store.store().is_read_only() {
            return;
        }
        self.store.store_mut().set_auto_commit_delay_value(value.max(0));
        if value == 0 {
            self.store.auto_commit = true;
        }
    }

    /// `Database.isReadOnly`: opened with `ACCESS_MODE_DATA=r`, or the file cannot be written (the store opens read
    /// only then).
    pub fn is_read_only(&self) -> bool {
        self.db_settings.read_only || (self.persistent && self.store.store().is_read_only())
    }

    /// `Database.checkWritingAllowed`: DATABASE_IS_READ_ONLY on a read only database.
    pub fn check_writing_allowed(&self) -> R<()> {
        if self.is_read_only() {
            return Err(DbException::get(message::DATABASE_IS_READ_ONLY, &[]));
        }
        Ok(())
    }

    /// `Database.setRetentionTime`: the store's retention time in milliseconds (a memory database has none).
    pub fn set_retention_time(&mut self, value: i32) {
        if self.closed || !self.persistent || self.store.store().is_read_only() {
            return;
        }
        self.store.store_mut().set_retention_time(i64::from(value));
    }

    /// One tick of the MVStore's background writer (`MVStore.writeInBackground`) when it was started.
    pub fn write_in_background(&mut self) -> R<()> {
        if self.closed || self.store.auto_commit {
            return Ok(());
        }
        self.store.store_mut().write_in_background().map_err(store_error)
    }
}

/// `Store.close(-1)` for `SHUTDOWN COMPACT` / `DEFRAG`: the store is copied into `<file>.tempFile`
/// (`MVStoreTool.compact(MVStore, MVStore)`, compressed), both are closed and the copy replaces the file
/// (`MVStoreTool.moveAtomicReplace`). A copy that fails leaves the file as the plain close wrote it.
fn compact_and_close(mut ts: TransactionStore) {
    let path = ts.store().file_name().to_path_buf();
    let mut temp = path.clone().into_os_string();
    temp.push(".tempFile");
    let temp = PathBuf::from(temp);
    let _ = std::fs::remove_file(&temp);
    let config = StoreConfig { compression_level: 1, ..StoreConfig::default() };
    let copied = MvStore::open_with(&temp, config).and_then(|mut target| {
        ts.compact_into(&mut target)?;
        target.close()
    });
    if let Ok(mv) = ts.close() {
        let _ = mv.close();
    }
    if copied.is_ok() && std::fs::rename(&temp, &path).is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&temp);
}

thread_local! {
    static BACKGROUND_WRITER_ON_OPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` (a connect) so that a database it opens is put in the background writer's mode as H2 opens it, at the end
/// of the constructor, before the master user of a new database is created. Without a ticking caller the store is
/// written by an explicit commit, a checkpoint or the close only (and when 3/4 of the buffer is unsaved), as H2's
/// is within its first `autoCommitDelay`; the embedded API's own default, a chunk per commit, is not changed. For
/// the byte comparison with H2's files.
#[doc(hidden)]
pub fn open_with_background_writer<T>(f: impl FnOnce() -> T) -> T {
    let previous = BACKGROUND_WRITER_ON_OPEN.with(|c| c.replace(true));
    let r = f();
    BACKGROUND_WRITER_ON_OPEN.with(|c| c.set(previous));
    r
}

/// `Constants.DEFAULT_WRITE_DELAY`.
pub const DEFAULT_WRITE_DELAY: i32 = 500;

impl Drop for Database {
    /// The store is closed with the database's last reference if [`Database::close`] did not close it.
    fn drop(&mut self) {
        self.close();
    }
}

/// `Database.initialPowerOffCount`: the countdown of every database opened from now on.
#[cfg(feature = "fault-injection")]
static INITIAL_POWER_OFF_COUNT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// `Database.setInitialPowerOffCount` (feature `fault-injection`).
#[cfg(feature = "fault-injection")]
pub fn set_initial_power_off_count(count: i32) {
    INITIAL_POWER_OFF_COUNT.store(count, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "fault-injection")]
impl Database {
    /// `Database.setPowerOffCount`: ignored once the power has failed.
    pub fn set_power_off_count(&mut self, count: i32) {
        if self.power_off_count != -1 {
            self.power_off_count = count;
        }
    }

    /// `Database.getPowerOffCount`.
    pub fn power_off_count(&self) -> i32 {
        self.power_off_count
    }

    /// `Database.checkPowerOff` up to the exception: counts one operation down; when the countdown ends (or ended
    /// before) the store is closed without writing (`store.closeImmediately()`) and this returns true, the caller
    /// then removes the database from the open ones and throws `DATABASE_IS_CLOSED`.
    pub fn power_off_tripped(&mut self) -> bool {
        if self.power_off_count == 0 {
            return false;
        }
        if self.power_off_count > 1 {
            self.power_off_count -= 1;
            return false;
        }
        if self.power_off_count != -1 {
            self.power_off_count = -1;
            self.shutdown = Some(crate::command::ast::ShutdownMode::Immediately);
            self.close();
        }
        true
    }
}

/// The file name H2 names in an error (`Store.fileName`): the file layer's spelling, else the path.
fn store_file_name(name: &str, file: &std::path::Path) -> String {
    #[cfg(feature = "fault-injection")]
    if let Some(layer) = crate::engine::file_layer::find(name) {
        return layer.canonical_name(&file.to_string_lossy());
    }
    let _ = name;
    file.display().to_string()
}

/// The store of a persistent database: on the real file system, or (feature `fault-injection`) on the test file layer
/// registered for the name's prefix.
fn open_store(name: &str, file: &std::path::Path, config: StoreConfig) -> crate::mvstore::error::Result<MvStore> {
    #[cfg(feature = "fault-injection")]
    if let Some(layer) = crate::engine::file_layer::find(name) {
        let file_name = file.to_string_lossy();
        let shown = layer.canonical_name(&file_name);
        let (f, size) = layer.open(&file_name).map_err(|e| {
            crate::mvstore::error::MvStoreError::io(
                crate::mvstore::error::ERROR_READING_FAILED,
                "Could not open file {0}",
                &[&shown],
                e,
            )
        })?;
        return MvStore::open_on_file(&shown, f, size, config);
    }
    let _ = name;
    MvStore::open_with(file, config)
}

/// Whether the name's files live on a test file layer.
pub fn on_file_layer(name: &str) -> bool {
    #[cfg(feature = "fault-injection")]
    return crate::engine::file_layer::find(name).is_some();
    #[cfg(not(feature = "fault-injection"))]
    {
        let _ = name;
        false
    }
}

/// `FileUtils.exists("<name>.mv.db")`, on the test file layer when the name has one.
pub fn database_file_exists(name: &str) -> bool {
    #[cfg(feature = "fault-injection")]
    if let Some(layer) = crate::engine::file_layer::find(name) {
        return layer.exists(&format!("{name}.mv.db"));
    }
    std::path::Path::new(&format!("{name}.mv.db")).exists()
}

/// `ConnectionInfo.persistent == false`: a `mem:` database name.
pub fn is_in_memory(name: &str) -> bool {
    name.starts_with("mem:")
}

fn obj_id(obj: ObjectRef) -> i32 {
    match obj {
        ObjectRef::Table(i)
        | ObjectRef::Index(i)
        | ObjectRef::Constraint(i)
        | ObjectRef::Setting(i)
        | ObjectRef::User(i)
        | ObjectRef::Sequence(i)
        | ObjectRef::Domain(i)
        | ObjectRef::View(i)
        | ObjectRef::Comment(i)
        | ObjectRef::Role(i)
        | ObjectRef::Right(i)
        | ObjectRef::Constant(i)
        | ObjectRef::Synonym(i)
        | ObjectRef::FunctionAlias(i)
        | ObjectRef::UserAggregate(i)
        | ObjectRef::Trigger(i)
        | ObjectRef::Schema(i) => i,
    }
}

/// A committed value for storage outside transactions (tests).
pub fn committed(d: Datum) -> Datum {
    Datum::Versioned(VersionedValue::committed(d))
}

/// `SysProperties.MAX_MEMORY_ROWS`: 40 000 scaled by the JVM's default maximum heap (a quarter of the physical
/// memory) in GiB, as `Utils.scaleForAvailableMemory` does.
fn default_max_memory_rows() -> i32 {
    // SAFETY: sysconf has no preconditions
    let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
    if pages <= 0 || size <= 0 {
        return 40_000;
    }
    let heap = (pages as i128 * size as i128) / 4;
    (40_000_i128 * heap / (1024 * 1024 * 1024)) as i32
}

thread_local! {
    /// A fixed salt for the user a database creates ([`with_fixed_user_salt`]).
    static FIXED_USER_SALT: std::cell::Cell<Option<[u8; 8]>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with the user a new database creates taking `salt` instead of a random one (`User.setUserPasswordHash`
/// draws it from `ThreadLocalRandom`): the byte-identity tests give H2's own salt, read from its run, so the SYS row of
/// the user, its page and every offset behind it are comparable.
#[doc(hidden)]
pub fn with_fixed_user_salt<T>(salt: [u8; 8], f: impl FnOnce() -> T) -> T {
    let previous = FIXED_USER_SALT.with(|c| c.replace(Some(salt)));
    let r = f();
    FIXED_USER_SALT.with(|c| c.set(previous));
    r
}
