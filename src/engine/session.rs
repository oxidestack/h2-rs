//! `org.h2.engine.SessionLocal` with the execution protocol of `org.h2.command.Command`: a transaction begins
//! with each statement, non-transactional commands (DDL) commit around themselves, transactional ones commit
//! at the end in auto-commit mode, and a failing statement rolls back to the savepoint taken before it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use super::database::{Database, R, TableLockRequest, TableWait, store_error};
use super::shared::DatabaseCell;
use crate::command::CommandContainer;
use crate::message::{self, DbException};
pub use crate::mvstore::tx::IsolationLevel;
use crate::mvstore::tx::{LockConflict, Tx};
use crate::result::LocalResult;
use crate::util::small_lru_cache::SmallLruCache;
use crate::value::Value;

/// `SessionLocal.nextSerialId`: one counter for every session the process creates, the system and LOB sessions of
/// each database it opens included ([`take_serial_ids`]).
static NEXT_SERIAL_ID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Takes `n` serial ids (`serialId = nextSerialId++` of `n` new `SessionLocal`s); the first one.
pub fn take_serial_ids(n: i32) -> i32 {
    NEXT_SERIAL_ID.fetch_add(n, std::sync::atomic::Ordering::SeqCst)
}

/// The JDBC constant of an isolation level.
pub fn isolation_jdbc(l: IsolationLevel) -> i32 {
    match l {
        IsolationLevel::ReadUncommitted => 1,
        IsolationLevel::ReadCommitted => 2,
        IsolationLevel::RepeatableRead => 4,
        IsolationLevel::Snapshot => 6,
        IsolationLevel::Serializable => 8,
    }
}

/// A session's state, separate from the database so that commands can borrow both.
pub struct SessionState {
    pub id: i32,
    /// `SessionLocal.serialId` ([`take_serial_ids`]).
    pub serial_id: i32,
    pub user: String,
    pub auto_commit: bool,
    pub auto_commit_at_transaction_end: bool,
    pub transaction: Option<Tx>,
    /// `currentTransactionName`: the name of this session's prepared transaction (`PREPARE COMMIT name`).
    pub prepared_name: Option<String>,
    pub isolation_level: IsolationLevel,
    pub lock_timeout: i32,
    /// Named savepoints: the transaction savepoint (log index) each was taken at.
    pub savepoints: HashMap<String, i64>,
    /// `SessionLocal.procedures`: `PREPARE name AS statement` (the statement's SQL, whether it is a query, the parameter
    /// values the last EXECUTE left on it: H2 keeps them on the shared statement).
    pub procedures: HashMap<String, (String, bool, Vec<Option<Value>>)>,
    /// `idsToRelease`.
    pub ids_to_release: Vec<i32>,
    pub non_keywords: Vec<i32>,
    /// `SessionLocal.oldInformationSchema`: the URL setting `OLD_INFORMATION_SCHEMA=TRUE` (`Engine.openSession`), read by
    /// `DatabaseMetaLegacy` (`getSQLKeywords`, `defaultNullOrdering`; the legacy `SETTINGS` row is not ported).
    pub old_information_schema: bool,
    pub current_schema: String,
    /// `schemaSearchPath` (`SET SCHEMA_SEARCH_PATH`).
    pub schema_search_path: Option<Vec<String>>,
    pub closed: bool,
    pub query_timeout: i32,
    /// `currentTimestamp`: kept between commands only in modes with `dateTimeValueWithinTransaction`.
    pub now: Option<crate::value::Value>,
    /// `timeZone`.
    pub time_zone: crate::util::date_time::TimeZoneProvider,
    /// `systemIdentifier`: the counter of `_<n>` aliases.
    pub system_identifier: i32,
    /// `SessionLocal.allowLiterals`: set while the session opens (the URL's settings and INIT), whatever
    /// `ALLOW_LITERALS` says.
    pub allow_literals: bool,
    /// `truncateLargeLength`.
    pub truncate_large_length: bool,
    /// `variableBinary`.
    pub variable_binary: bool,
    /// `lazyQueryExecution` (`SET LAZY_QUERY_EXECUTION`, `LAZY_QUERY_EXECUTION=1` in the URL). h2-rs materialises every
    /// result, so the flag changes no answer; it only keeps the result reuse of `Query.query` off, as H2 does.
    pub lazy_query_execution: bool,
    /// `quirksMode` (`RUNSCRIPT ... QUIRKS_MODE`).
    pub quirks_mode: bool,
    /// `sessionStart`: a `TIMESTAMP WITH TIME ZONE`.
    pub session_start: Value,
    /// `commitOrRollbackDisabled`: set while a trigger runs statements in this session.
    pub commit_or_rollback_disabled: bool,
    /// `SessionLocal.variables`: the user variables (`SET @name = value`); a NULL one is not kept.
    pub variables: HashMap<String, Value>,
    /// 0 for a connection's session, n + 1 for the copy a trigger fired from depth n runs its statements in.
    pub trigger_depth: u32,
    /// The start of the statement that last ran (`markStatementStart`'s snapshots), kept for a retry after a row-lock
    /// wait; `resume_start` makes the next top-level statement take it instead of a new one.
    pub saved_start: Option<crate::mvstore::tx::StatementStart>,
    pub resume_start: bool,
    /// `queryCache`: prepared commands by their SQL, created by the first `prepareLocal` when the database's
    /// `QUERY_CACHE_SIZE` is positive.
    pub query_cache: Option<SmallLruCache<String, CommandContainer>>,
    /// `modificationMetaID`: the database's meta id the query cache was filled at.
    pub query_cache_meta_id: i64,
    /// `modificationId`: incremented by every change of the state a remote client replays after reconnecting
    /// (`setVariable`, `setCurrentSchema`, `setSchemaSearchPath`, a changed `setTimeZone`); the local temporary
    /// tables count in [`Database::temp_table_modifications`].
    pub modification_id: i32,
    /// `throttleMs` / `lastThrottleNs` (`SET THROTTLE`).
    pub throttle: Rc<crate::engine::cancel::Throttle>,
}

impl SessionState {
    /// A session's initial state (`new SessionLocal(database, user, id)`).
    pub fn new(id: i32, user: &str, lock_timeout: i32) -> SessionState {
        SessionState {
            id,
            serial_id: 0,
            user: user.to_string(),
            auto_commit: true,
            auto_commit_at_transaction_end: false,
            prepared_name: None,
            transaction: None,
            isolation_level: IsolationLevel::ReadCommitted,
            lock_timeout,
            savepoints: HashMap::new(),
            procedures: HashMap::new(),
            ids_to_release: Vec::new(),
            non_keywords: Vec::new(),
            old_information_schema: false,
            current_schema: super::database::MAIN_SCHEMA.to_string(),
            schema_search_path: None,
            closed: false,
            query_timeout: 0,
            now: None,
            time_zone: crate::util::date_time::default_time_zone(),
            system_identifier: 0,
            allow_literals: false,
            truncate_large_length: false,
            variable_binary: false,
            lazy_query_execution: false,
            quirks_mode: false,
            session_start: {
                let (date_value, time_nanos, offset_seconds) = crate::util::date_time::current_timestamp();
                Value::TimestampTz { date_value, time_nanos, offset_seconds }
            },
            commit_or_rollback_disabled: false,
            variables: HashMap::new(),
            trigger_depth: 0,
            saved_start: None,
            resume_start: false,
            query_cache: None,
            query_cache_meta_id: 0,
            modification_id: 0,
            throttle: Rc::default(),
        }
    }

    /// `Database.systemSession` (of `systemUser`, an admin; `DBA`).
    pub fn system(id: i32) -> SessionState {
        Self::new(id, "", super::database::INITIAL_LOCK_TIMEOUT)
    }

    /// H2 has one `SessionLocal` where h2-rs has this state and the copy a trigger's statements run in
    /// (`FiringSession`): when a trigger committed or rolled back this state's transaction, this state takes the
    /// transaction the statement that fired it went on in, and the end of the old one
    /// ([`Database::trigger_transactions`]).
    pub fn adopt_trigger_transaction(&mut self, db: &mut Database) {
        let Some(&(ended, next)) = db.trigger_transactions.get(&self.id) else { return };
        if self.transaction != Some(ended) {
            return;
        }
        db.trigger_transactions.remove(&self.id);
        self.transaction = Some(next);
        // endTransaction() as the trigger's commit ran it; the locks are already the new transaction's
        self.release_at_transaction_end(db);
    }

    /// `getTransaction()`: begins one if none is open.
    pub fn transaction(&mut self, db: &mut Database) -> R<Tx> {
        self.adopt_trigger_transaction(db);
        if let Some(t) = self.transaction {
            return Ok(t);
        }
        let t = db.store.begin_with(self.lock_timeout, self.id, self.isolation_level).map_err(store_error)?;
        self.transaction = Some(t);
        Ok(t)
    }

    /// `getStatementSavepoint()` / `setSavepoint()`.
    pub fn set_savepoint(&mut self, db: &mut Database) -> R<i64> {
        let t = self.transaction(db)?;
        db.store.set_savepoint(t).map_err(store_error)
    }

    /// `beforeCommitOrRollback()`: a trigger may not end the transaction of the statement that fired it once the
    /// session holds a table lock (`!locks.isEmpty()`): the tables it wrote in this transaction, the `SYS` table
    /// after DDL. Before that (statement BEFORE triggers, the BEFORE row triggers of an INSERT's first row in a
    /// transaction that has written nothing) H2 lets it.
    fn before_commit_or_rollback(&mut self, db: &Database) -> R<()> {
        if self.commit_or_rollback_disabled && db.has_locks(self.id) {
            return Err(crate::message::DbException::get(crate::message::COMMIT_ROLLBACK_NOT_ALLOWED, &[]));
        }
        self.now = None;
        db.throw_last_background_exception()
    }

    /// `commit(ddl)`.
    pub fn commit(&mut self, db: &mut Database, ddl: bool) -> R<()> {
        self.adopt_trigger_transaction(db);
        self.before_commit_or_rollback(db)?;
        if let Some(t) = self.transaction.take() {
            db.store.commit(t).map_err(store_error)?;
            self.end_transaction(db);
            if !ddl {
                // do not clean the temp tables if the last command was a create/drop
                self.clean_temp_tables(db)?;
                if self.auto_commit_at_transaction_end {
                    self.auto_commit = true;
                    self.auto_commit_at_transaction_end = false;
                }
            }
            // `analyzeTables()`: only after the transaction of a session that had one
            crate::command::analyze::analyze_marked_tables(db, self)?;
        }
        Ok(())
    }

    /// The end of `SessionLocal.analyzeTables`: the transaction the analysis opened is committed (`commit(true)`).
    pub fn commit_analysis(&mut self, db: &mut Database) -> R<()> {
        if let Some(t) = self.transaction.take() {
            db.store.commit(t).map_err(store_error)?;
        }
        self.end_transaction(db);
        Ok(())
    }

    /// `SessionLocal.cleanTempTables(false)`, at the end of a transaction: the session's local temporary tables
    /// created with ON COMMIT DROP are dropped, those with ON COMMIT DELETE ROWS emptied. The work runs in a
    /// transaction of its own, committed at once.
    fn clean_temp_tables(&mut self, db: &mut Database) -> R<()> {
        let mut ids: Vec<i32> = db
            .temp_tables
            .get(&self.id)
            .into_iter()
            .flat_map(|m| m.values().copied())
            .filter(|id| db.tables[id].on_commit_drop || db.tables[id].on_commit_truncate)
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        ids.sort();
        let tx = self.transaction(db)?;
        let r = (|| -> R<()> {
            for id in ids {
                if db.tables[&id].on_commit_drop {
                    let mut release = Vec::new();
                    db.remove_schema_object(tx, crate::engine::database::ObjectRef::Table(id), &mut release)?;
                    self.ids_to_release.extend(release);
                    // cleanTempTables: `modificationId++`; statements prepared on the table must be compiled again
                    db.next_modification_meta_id();
                } else {
                    for row in db.table_rows(tx, id)? {
                        db.remove_row(tx, id, &row)?;
                    }
                }
            }
            Ok(())
        })();
        if let Some(t) = self.transaction.take() {
            db.store.commit(t).map_err(store_error)?;
        }
        self.end_transaction(db);
        r
    }

    /// `SessionLocal.prepareCommit(transactionName)`: the transaction is stored named and prepared (it survives the
    /// session and a reopen of the database as in doubt).
    pub fn prepare_commit(&mut self, db: &mut Database, name: &str) -> R<()> {
        self.adopt_trigger_transaction(db);
        if let Some(t) = self.transaction {
            db.store.set_name(t, Some(name)).map_err(store_error)?;
            db.store.prepare(t).map_err(store_error)?;
            db.store.store_mut().commit().map_err(store_error)?;
        }
        self.prepared_name = Some(name.to_string());
        Ok(())
    }

    /// `SessionLocal.setPreparedTransaction(transactionName, commit)`: this session's own prepared transaction, or
    /// an in-doubt one of a closed session, is committed or rolled back.
    pub fn set_prepared_transaction(&mut self, db: &mut Database, name: &str, commit: bool) -> R<()> {
        if self.prepared_name.as_deref() == Some(name) {
            self.prepared_name = None;
            return if commit { self.commit(db, false) } else { self.rollback(db) };
        }
        for t in db.store.open_transactions().map_err(store_error)? {
            if db.store.status(t).map_err(store_error)? == crate::mvstore::tx::STATUS_PREPARED
                && db.store.name(t).map_err(store_error)?.as_deref() == Some(name)
            {
                if commit {
                    db.store.commit(t).map_err(store_error)?;
                } else {
                    db.store.rollback(t).map_err(store_error)?;
                }
                // MVInDoubtTransaction.setState: `store.commit()` after the transaction's own commit or rollback
                db.store.store_mut().commit().map_err(store_error)?;
                return Ok(());
            }
        }
        Err(crate::message::DbException::get(crate::message::TRANSACTION_NOT_FOUND_1, &[name]))
    }

    /// `rollback()`.
    pub fn rollback(&mut self, db: &mut Database) -> R<()> {
        self.adopt_trigger_transaction(db);
        self.before_commit_or_rollback(db)?;
        if self.transaction.is_some() {
            self.rollback_to(db, None)?;
        }
        self.ids_to_release.clear();
        self.clean_temp_tables(db)?;
        if self.auto_commit_at_transaction_end {
            self.auto_commit = true;
            self.auto_commit_at_transaction_end = false;
        }
        self.end_transaction(db);
        Ok(())
    }

    /// `rollbackTo(savepoint)`.
    pub fn rollback_to(&mut self, db: &mut Database, savepoint: Option<i64>) -> R<()> {
        let index = savepoint.unwrap_or(0);
        self.adopt_trigger_transaction(db);
        if let Some(t) = self.transaction {
            match savepoint {
                None => {
                    db.store.rollback(t).map_err(store_error)?;
                    self.transaction = None;
                }
                Some(sp) => db.store.rollback_to_savepoint(t, sp).map_err(store_error)?,
            }
        }
        self.savepoints.retain(|_, v| *v <= index);
        // SessionLocal.rollbackTo: a cached query may hold a result of the rolled back changes (`Query.lastResult`;
        // h2-rs keeps none, the cache is cleared as H2 does)
        if let Some(c) = &mut self.query_cache {
            c.clear();
        }
        Ok(())
    }

    /// `endTransaction()`.
    /// `currentTimestamp()`: taken when first used in a command (a `TIMESTAMP WITH TIME ZONE`).
    /// It stays until the transaction ends (`beforeCommitOrRollback`), or the command ends in a mode without
    /// `dateTimeValueWithinTransaction`.
    pub fn now(&mut self) -> crate::value::Value {
        if let Some(v) = &self.now {
            return v.clone();
        }
        let (date_value, time_nanos, offset_seconds) = crate::util::date_time::current_timestamp();
        let v = crate::value::Value::TimestampTz { date_value, time_nanos, offset_seconds };
        self.now = Some(v.clone());
        v
    }

    /// The cast data provider of this session's commands.
    pub fn provider(&self, mode: &'static crate::engine::mode::Mode) -> crate::util::date_time::CastProvider {
        crate::util::date_time::CastProvider {
            time_zone: self.time_zone.clone(),
            current_timestamp: self.now.clone(),
            mode,
            current_schema: self.current_schema.clone(),
            command_sql: None,
        }
    }

    /// `setTimeZone(timeZone)`.
    pub fn set_time_zone(&mut self, tz: crate::util::date_time::TimeZoneProvider) {
        // setTimeZone re-expresses a taken currentTimestamp at the new zone's offset; it is taken again instead
        self.now = None;
        if tz != self.time_zone {
            self.modification_id += 1;
        }
        self.time_zone = tz;
    }

    /// `setVariable(name, value)`: a NULL value removes the variable.
    pub fn set_variable(&mut self, name: String, v: Value) {
        if v.is_null() {
            self.variables.remove(&name);
        } else {
            self.variables.insert(name, v);
        }
        self.modification_id += 1;
    }

    fn end_transaction(&mut self, db: &mut Database) {
        db.unlock_all(self.id);
        self.release_at_transaction_end(db);
    }

    fn release_at_transaction_end(&mut self, db: &mut Database) {
        self.now = None;
        self.savepoints.clear();
        if !self.ids_to_release.is_empty() {
            let ids = std::mem::take(&mut self.ids_to_release);
            db.release_object_ids(&ids);
        }
    }

    /// `SessionLocal.close()` up to the database's: the transaction rolled back (a prepared one stays in doubt), the
    /// session no longer counted. [`SessionLocal::close`] closes the database after its last session.
    pub fn close(&mut self, db: &mut Database) -> R<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.query_cache = None;
        // Database.removeSession: a closed session no longer has the database to itself
        db.unset_exclusive_session(self.id);
        if db.aborted.remove(&self.id) {
            // `ABORT_SESSION` already rolled the transaction back and uncounted the session
            self.transaction = None;
            return Ok(());
        }
        db.table_waits.remove(&self.id);
        db.leave_table_queues(self.id);
        if self.prepared_name.is_some() && self.transaction.is_some() {
            self.transaction = None;
            db.unlock_all(self.id);
        } else {
            self.rollback(db)?;
            self.commit(db, true)?;
        }
        db.session_count -= 1;
        db.session_infos.remove(&self.id);
        Ok(())
    }

    pub fn begin(&mut self) {
        self.auto_commit_at_transaction_end = true;
        self.auto_commit = false;
    }

    /// `startStatementWithinTransaction(command)`.
    pub fn start_statement(&mut self, db: &mut Database, command: Option<&CommandContainer>) -> R<()> {
        let t = self.transaction(db)?;
        if self.resume_start {
            // the statement waited for a row lock and runs again: H2 kept it, and its snapshot, across the wait
            self.resume_start = false;
            if let Some(start) = self.saved_start.take() {
                db.store.import_statement_start(t, &start).map_err(store_error)?;
                self.saved_start = Some(start);
                return Ok(());
            }
        }
        let maps = Self::statement_maps(db, self, t, command)?;
        db.store.mark_statement_start(t, &maps).map_err(store_error)?;
        if self.trigger_depth == 0 {
            self.saved_start = Some(db.store.export_statement_start(t).map_err(store_error)?);
        }
        Ok(())
    }

    /// The maps `startStatementWithinTransaction` hands to `Transaction.markStatementStart`. SNAPSHOT and SERIALIZABLE
    /// take every table's (here at every statement, H2 at the transaction's first); the other levels those of the
    /// tables of `Command.getDependencies()` ([`crate::command::view::command_table_dependencies`]) and the tables
    /// their constraints reach. No command (a statement run internally) takes none.
    fn statement_maps(
        db: &Database,
        s: &SessionState,
        tx: Tx,
        command: Option<&CommandContainer>,
    ) -> R<Vec<crate::mvstore::store::MapId>> {
        use crate::mvstore::tx::IsolationLevel::*;
        let level = db.store.isolation_level(tx).map_err(store_error)?;
        let Some(command) = command else { return Ok(Vec::new()) };
        let direct = || crate::command::view::command_table_dependencies(db, s, command.prepared.as_ref());
        let tables: Vec<i32> = match level {
            Snapshot | Serializable => db.tables.keys().copied().collect(),
            ReadCommitted | ReadUncommitted | RepeatableRead => {
                let mut seen = std::collections::BTreeSet::new();
                let mut todo = direct();
                while let Some(t) = todo.pop() {
                    let Some(table) = db.tables.get(&t) else { continue };
                    if !seen.insert(t) {
                        continue;
                    }
                    for c in &table.constraints {
                        if let Some(c) = db.constraints.get(c) {
                            if c.table_id != t && c.table_id >= 0 {
                                todo.push(c.table_id);
                            }
                        }
                    }
                }
                seen.into_iter().collect()
            }
        };
        let mut maps = Vec::new();
        for t in tables {
            let table = &db.tables[&t];
            if table.primary.map.0 >= 0 {
                maps.push(table.primary.map);
            }
            for i in &table.indexes {
                if let crate::schema::IndexStorage::Secondary(m) | crate::schema::IndexStorage::Spatial(m) = db.indexes[i].storage {
                    maps.push(m);
                }
            }
        }
        maps.sort_by_key(|m| m.0);
        maps.dedup();
        Ok(maps)
    }

    /// `endStatement()`.
    pub fn end_statement(&mut self, db: &mut Database) -> R<()> {
        self.adopt_trigger_transaction(db);
        if let Some(&(depth, auto_commit, at_end)) = db.trigger_auto_commit.get(&self.id) {
            if depth == self.trigger_depth {
                db.trigger_auto_commit.remove(&self.id);
                self.auto_commit = auto_commit;
                self.auto_commit_at_transaction_end = at_end;
            }
        }
        if let Some(t) = self.transaction {
            db.store.mark_statement_end(t).map_err(store_error)?;
        }
        Ok(())
    }
}

pub struct SessionLocal {
    pub db: Arc<DatabaseCell>,
    pub state: SessionState,
}

/// `Engine.DATABASES`: open databases by name.
pub type Databases = HashMap<String, Arc<DatabaseCell>>;

/// The databases a TCP server's sessions open, shared by its connection threads.
pub type SharedDatabases = Arc<std::sync::Mutex<Databases>>;

thread_local! {
    /// The embedded API's databases: those of the sessions this thread opens (a TCP server's connection threads use
    /// their server's instead, [`use_databases`]).
    static DATABASES: RefCell<Databases> = RefCell::new(HashMap::new());
    static SERVER_DATABASES: RefCell<Option<SharedDatabases>> = const { RefCell::new(None) };
}

/// The sessions this thread opens from now on find and register their databases in `databases` (a TCP server's).
pub fn use_databases(databases: SharedDatabases) {
    SERVER_DATABASES.with(|s| *s.borrow_mut() = Some(databases));
}

/// Runs `f` on the open databases of this thread's sessions; `f` must not reach them again.
fn with_databases<T>(f: impl FnOnce(&mut Databases) -> T) -> T {
    match SERVER_DATABASES.with(|s| s.borrow().clone()) {
        Some(shared) => f(&mut shared.lock().unwrap_or_else(|e| e.into_inner())),
        None => DATABASES.with(|d| f(&mut d.borrow_mut())),
    }
}

/// The parts of a JDBC URL `Engine` reads (`ConnectionInfo`).
pub struct ConnectionInfo {
    pub name: String,
    pub url: String,
    /// Settings in the order `ConnectionInfo.getKeys()` lists them.
    pub settings: Vec<(String, String)>,
    /// A TCP server's session (`with_settings`).
    pub server: bool,
}

/// `ConcurrentHashMap` iteration order (`Properties.keySet()`): bucket by spread hash, insertion order within.
fn concurrent_hash_map_order(keys: Vec<(String, String)>) -> Vec<(String, String)> {
    let spread = |h: i32| ((h ^ ((h as u32) >> 16) as i32) & 0x7fff_ffff) as u32;
    // Properties() -> ConcurrentHashMap(8) -> table of 16; resized at 12 entries (doubling)
    let mut n: u32 = 16;
    while keys.len() as u32 > n * 3 / 4 {
        n *= 2;
    }
    let mut buckets: Vec<Vec<(String, String)>> = vec![Vec::new(); n as usize];
    for (k, v) in keys {
        let i = (spread(crate::util::jstring::hash_code(&k)) & (n - 1)) as usize;
        buckets[i].push((k, v));
    }
    buckets.into_iter().flatten().collect()
}

impl ConnectionInfo {
    /// A `ConnectionInfo` whose name is already resolved (the TCP server's `new ConnectionInfo(db)` with
    /// `setBaseDir` / `getName` applied); the settings in `Properties` key order.
    pub fn with_settings(name: String, url: String, settings: Vec<(String, String)>) -> ConnectionInfo {
        ConnectionInfo { name, url, settings: concurrent_hash_map_order(settings), server: true }
    }

    /// `ConnectionInfo.getURL()`: the URL without its settings (up to the first `;`).
    pub fn get_url(&self) -> &str {
        self.url.split(';').next().unwrap_or(&self.url)
    }

    /// `ConnectionInfo.getProperty(key, defaultValue)`; the key is as the URL spelt it upper-cased.
    pub fn get_property<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.settings.iter().find(|(k, _)| k == key).map_or(default, |(_, v)| v.as_str())
    }

    /// `new ConnectionInfo(url, info, user, password)` for `jdbc:h2:file:<path>;K=V;...`.
    pub fn parse(url: &str) -> R<ConnectionInfo> {
        let format = "jdbc:h2:{ {.|mem:}[name] | [file:]fileName | {tcp|ssl}:[//]server[:port][,server2[:port]]/name }[;key=value...]";
        let rest = url
            .strip_prefix("jdbc:h2:")
            .ok_or_else(|| DbException::get(message::URL_FORMAT_ERROR_2, &[format, url]))?;
        // ConnectionInfo.readSettingsFromURL: the name ends at the first ';', the settings are split by
        // `StringUtils.arraySplit(settings, ';', false)` (a backslash escapes the next character: `\;` is a ';' in a
        // value, such as INIT's script list)
        let (head, tail) = match rest.split_once(';') {
            Some((h, t)) => (h, Some(t)),
            None => (rest, None),
        };
        let mut parts = std::iter::once(head.to_string()).chain(tail.map(array_split_semicolon).into_iter().flatten());
        let mut name = parts.next().unwrap_or_default();
        if name == "." {
            name = "mem:".to_string();
        }
        if let Some(n) = name.strip_prefix("file:") {
            name = n.to_string();
        } else if name.starts_with("tcp:") || name.starts_with("ssl:") {
            return Err(DbException::unsupported("remote databases"));
        }
        let mut settings = Vec::new();
        for p in parts {
            if p.is_empty() {
                continue;
            }
            let Some((k, v)) = p.split_once('=') else {
                return Err(DbException::get(message::URL_FORMAT_ERROR_2, &[format, url]));
            };
            let key = crate::util::string_utils::to_upper_english(k);
            settings.push((key, v.to_string()));
        }
        // in-memory databases keep their name (`mem:<name>`); file names are made absolute-ish as H2 does
        let name = if crate::engine::database::is_in_memory(&name) || crate::engine::database::on_file_layer(&name) {
            name
        } else {
            // ConnectionInfo.parseName: a persistent name has its separators as the platform's (`\` is `/` here);
            // ConnectionInfo.getName: no path that is implicitly relative to the working directory (it could start
            // with `./`, or with a prefix such as `nioMapped:./`)
            let name = name.replace('\\', "/");
            if !(name.starts_with('/') || name.starts_with('~') || name.contains("./") || name.contains(":/")) {
                return Err(DbException::get(message::URL_RELATIVE_TO_CWD, &[url]));
            }
            normalize(std::path::Path::new(&name))
        };
        Ok(ConnectionInfo { name, url: url.to_string(), settings: concurrent_hash_map_order(settings), server: false })
    }
}

/// `StringUtils.arraySplit(s, ';', false)`: a backslash escapes the character after it (unless it ends the text).
fn array_split_semicolon(s: &str) -> Vec<String> {
    if s.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut out, mut buf, mut i) = (Vec::new(), String::new(), 0);
    while i < chars.len() {
        let c = chars[i];
        if c == ';' {
            out.push(std::mem::take(&mut buf));
        } else if c == '\\' && i < chars.len() - 1 {
            i += 1;
            buf.push(chars[i]);
        } else {
            buf.push(c);
        }
        i += 1;
    }
    out.push(buf);
    out
}

/// `FileUtils.toRealPath` for `..` and `.` segments.
fn normalize(p: &std::path::Path) -> String {
    let mut out: Vec<String> = Vec::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            std::path::Component::RootDir => out.push(String::new()),
            other => out.push(other.as_os_str().to_string_lossy().into_owned()),
        }
    }
    out.join("/")
}

/// `ConnectionInfo.getDbSettings()` and `Database.ignoreCatalogs` (`ci.getProperty("IGNORE_CATALOGS",
/// dbSettings.ignoreCatalogs)`) of the URL that opens a database.
fn open_settings(ci: &ConnectionInfo) -> Result<crate::engine::db_settings::DbSettings, DbException> {
    let mut settings = crate::engine::db_settings::DbSettings::from_url(&ci.settings)?;
    // `new Database` creates its meta table through `Schema.createTable`, which loads DEFAULT_TABLE_ENGINE's class
    // (`Database.getTableEngine`): h2-rs runs no Java table engines, so a database with one set cannot open
    if let Some(engine) = &settings.default_table_engine {
        return Err(DbException::get(message::CLASS_NOT_FOUND_1, &[engine]));
    }
    if let Some((_, v)) = ci.settings.iter().find(|(k, _)| k == "IGNORE_CATALOGS") {
        if let Some(b) = crate::engine::db_settings::parse_boolean(v) {
            settings.ignore_catalogs = b;
        }
    }
    // Database: `ACCESS_MODE_DATA` "r" (any case) opens the database read only
    if let Some((_, v)) = ci.settings.iter().find(|(k, _)| k == "ACCESS_MODE_DATA") {
        settings.read_only = v.eq_ignore_ascii_case("r");
    }
    Ok(settings)
}

impl SessionLocal {
    /// `Engine.createSession(ci)`: opens (or creates) the database and runs the URL's settings as SET
    /// statements.
    pub fn open(url: &str, user: &str, password: &str) -> Result<Self, DbException> {
        let mut ci = ConnectionInfo::parse(url)?;
        let user_upper = crate::util::string_utils::to_upper_english(user);
        // ConnectionInfo.convertPasswords: PASSWORD_HASH=TRUE (removed from the settings) says the password is the hex
        // of the user-password hash (`SHA256.getKeyPasswordHash`)
        let mut password_is_hash = false;
        ci.settings.retain(|(k, v)| {
            if k == "PASSWORD_HASH" {
                password_is_hash = v.eq_ignore_ascii_case("TRUE");
                false
            } else {
                true
            }
        });
        // ConnectionInfo.hashPassword
        let user_password_hash = if password_is_hash {
            crate::mvstore::data_utils::convert_hex_to_bytes(password)
                .map_err(|_| DbException::get(message::HEX_STRING_WRONG_1, &[password]))?
        } else if user_upper.is_empty() && password.is_empty() {
            Vec::new()
        } else {
            crate::util::sha256::key_password_hash(&user_upper, password)
        };
        Self::open_with(ci, &user_upper, user_password_hash)
    }

    /// `Engine.createSession(ci)` with the user's password hash already computed (`ConnectionInfo.
    /// setUserPasswordHash`, as a remote client sends it). `IFEXISTS` and `FORBID_CREATION` are taken out of the
    /// settings: a database that is not open and has no file is not created when either is `TRUE`.
    pub fn open_with(
        mut ci: ConnectionInfo,
        user_upper: &str,
        user_password_hash: Vec<u8>,
    ) -> Result<Self, DbException> {
        let mut flag = |key: &str| -> bool {
            let mut on = false;
            ci.settings.retain(|(k, v)| {
                if k == key {
                    on = v.eq_ignore_ascii_case("TRUE");
                    false
                } else {
                    true
                }
            });
            on
        };
        let if_exists = flag("IFEXISTS");
        let forbid_creation = flag("FORBID_CREATION");
        // Engine.openSession: IGNORE_UNKNOWN_SETTINGS is consumed here; with it a failing SET of the URL is skipped
        let ignore_unknown_settings = flag("IGNORE_UNKNOWN_SETTINGS");
        let old_information_schema = flag("OLD_INFORMATION_SCHEMA");
        // Engine.createSession: INIT is removed before the settings run and executed once the session is open
        let init = {
            let mut v = None;
            ci.settings.retain(|(k, val)| {
                if k == "INIT" {
                    v = Some(val.clone());
                    false
                } else {
                    true
                }
            });
            v
        };
        // Engine.throwNotFound
        let not_found = |name: &str| -> Result<(), DbException> {
            if if_exists {
                return Err(DbException::get(message::DATABASE_NOT_FOUND_WITH_IF_EXISTS_1, &[name]));
            }
            if forbid_creation {
                return Err(DbException::get(message::REMOTE_DATABASE_NOT_FOUND_1, &[name]));
            }
            Ok(())
        };
        let url = ci.url.as_str();
        let user_upper = user_upper.to_string();
        // Engine.openSession: an unnamed in-memory database (`mem:`) is private to its connection
        let unnamed = ci.name == "mem:";
        // Engine.openSession: OPEN_NEW=TRUE opens the database again even when it is open (`new Database`): the
        // store's file lock then refuses a file that this process has open (DATABASE_ALREADY_OPEN_1). A memory
        // database has no file to lock and is left shared.
        let open_new = ci.settings.iter().any(|(k, v)| k == "OPEN_NEW" && v.eq_ignore_ascii_case("TRUE"))
            && !crate::engine::database::is_in_memory(&ci.name);
        let db = if unnamed || open_new { None } else { with_databases(|d| d.get(&ci.name).cloned()) };
        let db = match db {
            Some(db) => db,
            None if unnamed => {
                not_found(&ci.name)?;
                let settings = open_settings(&ci)?;
                // new Database: its systemSession and lobSession
                take_serial_ids(2);
                DatabaseCell::new(Database::create_with(&ci.name, url, &user_upper, &user_password_hash, settings)?)
            }
            None => {
                let exists = !crate::engine::database::is_in_memory(&ci.name)
                    && crate::engine::database::database_file_exists(&ci.name);
                // Database constructor: a 1.x `<name>.data.db` with neither a `.mv.db` nor a `.h2.db` beside it is an
                // old database, FILE_VERSION_ERROR_1 (TestOpenClose.test1_1)
                if !exists
                    && !crate::engine::database::is_in_memory(&ci.name)
                    && std::path::Path::new(&format!("{}.data.db", ci.name)).exists()
                    && !std::path::Path::new(&format!("{}.h2.db", ci.name)).exists()
                {
                    let text = format!(
                        "Old database: {}.data.db - please convert the database to a SQL script and re-create it.",
                        ci.name
                    );
                    return Err(DbException::get(message::FILE_VERSION_ERROR_1, &[&text]));
                }
                if !exists {
                    not_found(&ci.name)?;
                }
                let settings = open_settings(&ci)?;
                // a read only database has no file to create: the store cannot open it
                if !exists && settings.read_only && !crate::engine::database::is_in_memory(&ci.name) {
                    return Err(DbException::get(message::IO_EXCEPTION_1, &[&format!("{}.mv.db", ci.name)]));
                }
                // new Database: its systemSession and lobSession
                take_serial_ids(2);
                let db = if exists {
                    Database::open_with(&ci.name, url, &user_upper, settings)?
                } else {
                    Database::create_with(&ci.name, url, &user_upper, &user_password_hash, settings)?
                };
                let db = DatabaseCell::new(db);
                with_databases(|d| d.insert(ci.name.clone(), db.clone()));
                db
            }
        };
        let id = {
            let mut d = db.borrow_mut();
            // Engine.validateUserAndPassword: User.validateUserPasswordHash
            let valid = d.users.get(&user_upper).is_some_and(|u| {
                if user_password_hash.is_empty() && u.password_hash.is_empty() {
                    return true;
                }
                let h = if user_password_hash.is_empty() {
                    crate::util::sha256::key_password_hash(&u.name, "")
                } else {
                    user_password_hash.clone()
                };
                crate::util::sha256::hash_with_salt(&h, &u.salt) == u.password_hash
            });
            if !valid {
                // Engine.openSession: a database opened for a login that fails closes again when nothing else uses it
                let unused = d.session_count == 0 && d.close_delay == 0 && !d.is_closed();
                drop(d);
                if unused && !unnamed {
                    close_database(&db);
                }
                return Err(DbException::get(message::WRONG_USER_OR_PASSWORD, &[]));
            }
            // Database.createSession
            if d.exclusive_session.is_some() {
                return Err(DbException::get(message::DATABASE_IS_IN_EXCLUSIVE_MODE, &[]));
            }
            d.session_count += 1;
            d.next_session_id()
        };
        let lock_timeout = db.borrow().lock_timeout;
        let mut session = SessionLocal { db, state: SessionState::new(id, &user_upper, lock_timeout) };
        session.state.serial_id = take_serial_ids(1);
        session.state.old_information_schema = old_information_schema;
        {
            // new SessionLocal: queryTimeout = maxQueryTimeout; the current schema is sysIdentifier("PUBLIC")
            let d = session.db.borrow();
            session.state.query_timeout = d.db_settings.max_query_timeout;
            session.state.current_schema = d.main_schema_name();
        }
        session.state.allow_literals = true;
        for (k, v) in &ci.settings {
            // database settings are only used when opening the database
            if crate::engine::db_settings::is_db_setting(k) {
                continue;
            }
            // Database.<init>: the URL's MODE names a known mode, whatever IGNORE_UNKNOWN_SETTINGS says
            if k.eq_ignore_ascii_case("MODE") && crate::engine::mode::Mode::get_instance(v).is_none() {
                session.close()?;
                return Err(DbException::get(message::UNKNOWN_MODE_1, &[v]));
            }
            let sql = format!("SET {k} {v}");
            if let Err(e) = session.execute_internal(&sql) {
                if ignore_unknown_settings {
                    continue;
                }
                // the failure of the setting is the answer: the store a background failure closed refuses the
                // rollback of the session being closed (jar: the closed store has no transaction to roll back)
                let _ = session.close();
                return Err(e);
            }
        }
        {
            let mut d = session.db.borrow_mut();
            session.state.commit(&mut d, true)?;
            d.session_infos.insert(
                id,
                crate::engine::database::SessionInfo {
                    user: user_upper.clone(),
                    server: None,
                    client_addr: None,
                    client_info: None,
                    session_start: session.state.session_start.clone(),
                    isolation_level: session.state.isolation_level,
                    tx: None,
                    statement: None,
                    last: None,
                    parked: false,
                    sleep_since: crate::util::date_time::now_in(&crate::util::date_time::default_time_zone()),
                },
            );
        }
        // Engine.createSession: `session.prepareLocal(init).executeUpdate(null)`; a failure closes the session unless
        // IGNORE_UNKNOWN_SETTINGS
        if let Some(init) = init {
            if let Err(e) = session.execute_internal(&init) {
                if !ignore_unknown_settings {
                    session.close()?;
                    return Err(e);
                }
            }
        }
        session.state.allow_literals = false;
        Ok(session)
    }

    /// `SessionLocal.prepareLocal(sql)`: with a positive `QUERY_CACHE_SIZE`, a command of the same SQL that was
    /// closed (`CommandContainer::close`) since it was prepared or last handed out comes from the session's query
    /// cache, unless the database's meta id moved (DDL, `SET`), which empties the cache.
    pub fn prepare_command(&mut self, sql: &str) -> Result<CommandContainer, DbException> {
        self.check_open()?;
        if self.state.closed {
            return Err(DbException::get(message::CONNECTION_BROKEN_1, &["session closed"]));
        }
        let mut db = self.db.borrow_mut();
        if db.query_cache_size > 0 {
            let meta_id = db.modification_meta_id();
            match &mut self.state.query_cache {
                None => {
                    self.state.query_cache = Some(SmallLruCache::new(db.query_cache_size as usize));
                    self.state.query_cache_meta_id = meta_id;
                }
                Some(cache) => {
                    if meta_id != self.state.query_cache_meta_id {
                        cache.clear();
                        self.state.query_cache_meta_id = meta_id;
                    }
                    if let Some(c) = cache.get(&sql.to_string()) {
                        if c.can_reuse() {
                            c.reuse();
                            return Ok(c.clone());
                        }
                    }
                }
            }
        }
        let p = self.state.provider(db.mode);
        let c = crate::util::date_time::with_provider(p, || crate::command::prepare(&mut db, &mut self.state, sql))?;
        if let Some(cache) = &mut self.state.query_cache {
            if c.is_cacheable() {
                cache.put(sql.to_string(), c.clone());
            }
        }
        Ok(c)
    }

    /// `Database.checkPowerOff` (feature `fault-injection`; always `Ok` without it): the simulated power failure
    /// closes the store without writing, takes the database out of the open ones and ends the call with
    /// `DATABASE_IS_CLOSED`.
    #[cfg(feature = "fault-injection")]
    fn check_power_off(&self) -> Result<(), DbException> {
        if !self.db.borrow_mut().power_off_tripped() {
            return Ok(());
        }
        close_database(&self.db);
        Err(DbException::get(message::DATABASE_IS_CLOSED, &[]))
    }

    #[cfg(not(feature = "fault-injection"))]
    fn check_power_off(&self) -> Result<(), DbException> {
        Ok(())
    }

    /// `TestBase.setPowerOffCount(conn, count)`: the number of commands before the simulated power failure, 0 to
    /// disable the countdown (feature `fault-injection`).
    #[cfg(feature = "fault-injection")]
    pub fn set_power_off_count(&self, count: i32) {
        self.db.borrow_mut().set_power_off_count(count);
    }

    /// `TestBase.getPowerOffCount(conn)`: 0 when the session or its database is closed.
    #[cfg(feature = "fault-injection")]
    pub fn power_off_count(&self) -> i32 {
        if self.state.closed || self.db.borrow().is_closed() { 0 } else { self.db.borrow().power_off_count() }
    }

    /// `Command.executeQuery`.
    pub fn execute_query(&mut self, c: &CommandContainer, params: &[Value]) -> Result<LocalResult, DbException> {
        self.check_open()?;
        self.check_power_off()?;
        let r = execute_query(&mut self.db.borrow_mut(), &mut self.state, c, params);
        if r.is_err() {
            self.check_power_off()?;
        }
        r
    }

    /// `Command.executeUpdate`.
    pub fn execute_update(&mut self, c: &CommandContainer, params: &[Value]) -> Result<i64, DbException> {
        self.check_open()?;
        self.check_power_off()?;
        let r = execute_update(&mut self.db.borrow_mut(), &mut self.state, c, params, true);
        if r.is_err() {
            self.check_power_off()?;
        }
        self.close_database_if_done();
        r
    }

    /// One entry of `Command.executeBatchUpdate`: auto-commit applies after the last entry only.
    pub fn execute_batch_entry(
        &mut self,
        c: &CommandContainer,
        params: &[Value],
        last: bool,
    ) -> Result<i64, DbException> {
        self.check_open()?;
        let r = execute_update(&mut self.db.borrow_mut(), &mut self.state, c, params, last);
        self.close_database_if_done();
        r
    }

    /// `Command.executeUpdate(generatedKeysRequest, commitIfAutoCommit)` with a generated keys request
    /// (`CommandContainer.update(generatedKeysRequest)`): the update count and, unless the request is
    /// `GeneratedKeysRequest::None`, the generated keys (an empty result for a statement that collects none).
    pub fn execute_update_with_keys(
        &mut self,
        c: &CommandContainer,
        params: &[Value],
        request: &crate::command::generated_keys::GeneratedKeysRequest,
        commit_if_auto_commit: bool,
    ) -> Result<(i64, Option<LocalResult>), DbException> {
        let r = self.update_with_keys(c, params, request, commit_if_auto_commit);
        self.close_database_if_done();
        r
    }

    fn update_with_keys(
        &mut self,
        c: &CommandContainer,
        params: &[Value],
        request: &crate::command::generated_keys::GeneratedKeysRequest,
        commit_if_auto_commit: bool,
    ) -> Result<(i64, Option<LocalResult>), DbException> {
        use crate::command::generated_keys::{self as keys, GeneratedKeysRequest};
        self.check_open()?;
        let mut db = self.db.borrow_mut();
        if *request == GeneratedKeysRequest::None {
            return Ok((execute_update(&mut db, &mut self.state, c, params, commit_if_auto_commit)?, None));
        }
        let columns = keys::key_columns(&db, &self.state, c, request).map_err(|e| e.add_sql(&c.sql))?;
        match columns {
            Some((table, columns)) if !columns.is_empty() => {
                let (n, rows) = crate::command::query::with_final_rows(|| {
                    execute_update(&mut db, &mut self.state, c, params, commit_if_auto_commit)
                });
                let n = n?;
                Ok((n, Some(keys::keys_result(&db, table, &columns, rows))))
            }
            _ => {
                let n = execute_update(&mut db, &mut self.state, c, params, commit_if_auto_commit)?;
                Ok((n, Some(LocalResult::default())))
            }
        }
    }

    pub fn execute_internal(&mut self, sql: &str) -> Result<i64, DbException> {
        let c = self.prepare_command(sql)?;
        let n = self.execute_update(&c, &[])?;
        c.close();
        Ok(n)
    }

    pub fn execute_internal_query(&mut self, sql: &str) -> Result<LocalResult, DbException> {
        let c = self.prepare_command(sql)?;
        let r = self.execute_query(&c, &[])?;
        c.close();
        Ok(r)
    }

    /// Whether this session's next statement waits for another session that has the database to itself
    /// (`SessionLocal.waitIfExclusiveModeEnabled`); never for a closed session, which answers its closed state.
    pub fn must_wait_for_exclusive_mode(&self) -> bool {
        if self.state.closed {
            return false;
        }
        let db = self.db.borrow();
        !db.is_closed() && !db.aborted.contains(&self.state.id) && db.must_wait_for_exclusive(self.state.id)
    }

    /// `SessionLocal.checkClosed()`: a closed session or database refuses work.
    fn check_open(&self) -> Result<(), DbException> {
        if self.state.closed || self.db.borrow().is_closed() || self.db.borrow().aborted.contains(&self.state.id) {
            return Err(DbException::get(message::CONNECTION_BROKEN_1, &["session closed"]));
        }
        Ok(())
    }

    /// `Value.getString()` with LOBs read from the database.
    pub fn value_string(&mut self, v: &Value) -> Result<Option<String>, DbException> {
        if matches!(v, Value::Clob { .. } | Value::Blob { .. }) {
            self.check_open()?;
        }
        match v {
            Value::Clob { data: crate::value::LobData::Database { lob_id, .. }, .. } => {
                let bytes = self.db.borrow().read_lob(*lob_id)?;
                Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
            }
            Value::Blob { data: crate::value::LobData::Database { lob_id, .. }, .. } => {
                let bytes = self.db.borrow().read_lob(*lob_id)?;
                Ok(Some(crate::util::jstring::from_utf8(&bytes)))
            }
            Value::JavaObject(_) => {
                Err(crate::value::ops::data_conversion_error(v, crate::value::type_info::vt::VARCHAR))
            }
            Value::Double(_)
            | Value::Real(_)
            | Value::Numeric { .. }
            | Value::Decfloat { .. }
            | Value::Array(_)
            | Value::Row(_) => crate::value::ops::string_of(v).map(Some),
            _ => Ok(v.get_string()),
        }
    }

    /// `Value.getBytes()` of a byte-string value (BINARY, VARBINARY, JAVA_OBJECT, BLOB, a stored BLOB read from the
    /// LOB maps); `None` for SQL NULL and other types.
    pub fn value_bytes(&mut self, v: &Value) -> Result<Option<Vec<u8>>, DbException> {
        match v {
            Value::Blob { data: crate::value::LobData::Database { lob_id, .. }, .. } => {
                self.check_open()?;
                Ok(Some(self.db.borrow().read_lob(*lob_id)?))
            }
            _ => Ok(crate::tools::test_script::value_bytes(v)),
        }
    }

    pub fn auto_commit(&self) -> bool {
        self.state.auto_commit
    }

    pub fn set_auto_commit(&mut self, on: bool) {
        self.state.auto_commit = on;
    }

    pub fn isolation_level(&self) -> IsolationLevel {
        self.state.isolation_level
    }

    pub fn current_schema_name(&self) -> String {
        self.state.current_schema.clone()
    }

    pub fn query_timeout_seconds(&self) -> i32 {
        self.state.query_timeout
    }

    /// `SessionLocal.close()`: rolls back, and closes the database with its last session when
    /// `DB_CLOSE_DELAY` is 0.
    pub fn close(&mut self) -> Result<(), DbException> {
        if self.state.closed {
            return Ok(());
        }
        if self.db.borrow().is_closed() {
            // a SHUTDOWN in another session closed the database and, with it, this session
            self.state.closed = true;
            self.state.query_cache = None;
            return Ok(());
        }
        // SessionLocal.close: the state is CLOSED before `database.checkPowerOff()` may throw
        if let Err(e) = self.check_power_off() {
            self.state.closed = true;
            self.state.query_cache = None;
            return Err(e);
        }
        self.state.close(&mut self.db.borrow_mut())?;
        self.close_database_if_done();
        Ok(())
    }

    /// A statement that waited for a lock when a `SHUTDOWN` suspended its session ends here (`SessionLocal.close()`
    /// from `checkSuspended`): the session closes, rolling back; the caller answers `DATABASE_IS_IN_EXCLUSIVE_MODE`.
    /// False when the session was not suspended.
    pub fn end_if_suspended(&mut self) -> bool {
        if !self.db.borrow_mut().finish_suspended(self.state.id) {
            return false;
        }
        if self.state.closed {
            return true;
        }
        let mut db = self.db.borrow_mut();
        if db.is_closed() {
            self.state.closed = true;
            self.state.query_cache = None;
        } else {
            let _ = self.state.close(&mut db);
        }
        true
    }

    /// `Database.removeSession`: the database closes with its last session when `DB_CLOSE_DELAY` is 0, and after a
    /// `SHUTDOWN` (whose session closed itself inside the statement) at once.
    fn close_database_if_done(&self) {
        let close = {
            let db = self.db.borrow();
            !db.is_closed()
                && ((db.session_count == 0 && db.close_delay == 0) || (self.state.closed && db.shutdown.is_some()))
        };
        if close {
            close_database(&self.db);
        }
    }

    /// The last write on this session's database that failed at once on an entry of another open transaction
    /// (cleared by the call): what H2 would have waited for (h2-rs's TCP server parks the statement instead).
    pub fn take_lock_conflict(&self) -> Option<LockConflict> {
        let mut db = self.db.borrow_mut();
        if db.is_closed() {
            return None;
        }
        db.store.take_conflict()
    }

    /// The table a DDL statement of the last operation found locked by another session
    /// ([`Database::lock_exclusive`]), taken.
    pub fn take_table_lock_conflict(&self) -> Option<TableLockRequest> {
        self.db.borrow_mut().table_lock_conflict.take()
    }

    /// `NetworkConnectionInfo` of a session of the TCP server.
    pub fn set_network_info(&self, server: String, client_addr: String, client_info: String) {
        if let Some(i) = self.db.borrow_mut().session_infos.get_mut(&self.state.id) {
            i.server = Some(server);
            i.client_addr = Some(client_addr);
            i.client_info = Some(client_info);
        }
    }

    /// What `SESSIONS` shows of this session after an operation: its transaction and isolation level.
    pub fn refresh_info(&self) {
        let mut db = self.db.borrow_mut();
        if db.is_closed() {
            return;
        }
        if let Some(i) = db.session_infos.get_mut(&self.state.id) {
            i.tx = self.state.transaction;
            i.isolation_level = self.state.isolation_level;
        }
    }

    /// The statement of the last attempt waits for a lock (see [`Database::command_parked`]).
    pub fn mark_parked(&self) {
        let mut db = self.db.borrow_mut();
        if !db.is_closed() {
            db.command_parked(self.state.id);
        }
    }

    /// The next operation is a fresh statement (`again` false) or a parked one running again: the latter takes the
    /// start of its first attempt.
    pub fn set_statement_resume(&mut self, again: bool) {
        self.state.resume_start = again;
        if !again {
            self.state.saved_start = None;
        }
    }

    /// `setWaitForLock(table, thread)`: this session waits for the table lock `request` on the thread named `thread`.
    pub fn begin_table_wait(&self, request: TableLockRequest, thread: &str) {
        // SessionLocal.toString(): a waiting session is RUNNING
        let session = format!("#{} (user: {}, RUNNING)", self.state.serial_id, self.state.user);
        let mut db = self.db.borrow_mut();
        let seq = match db.table_wait_since.get(&self.state.id) {
            Some(&(table, seq)) if table == request.table => seq,
            _ => {
                db.next_wait_seq += 1;
                let seq = db.next_wait_seq;
                db.table_wait_since.insert(self.state.id, (request.table, seq));
                seq
            }
        };
        let wait = TableWait { request, session, thread: thread.to_string(), seq };
        db.table_waits.insert(self.state.id, wait);
        // MVTable.lock: waitingSessions.addLast(session) before doLock1
        db.enter_table_queue(self.state.id, request.table);
    }

    /// The wait for a table lock is over for good (the `finally` of `MVTable.lock`): the session leaves the queues.
    pub fn leave_table_queues(&self) {
        let mut db = self.db.borrow_mut();
        if !db.is_closed() {
            db.leave_table_queues(self.state.id);
        }
    }

    /// `setWaitForLock(null, null)`.
    pub fn end_table_wait(&self) {
        self.db.borrow_mut().table_waits.remove(&self.state.id);
    }

    /// `MVTable.doLock1`'s deadlock check for the table lock this session waits for: `DEADLOCK_1` with
    /// `getDeadlockDetails` when its wait closes a cycle of table lock waits.
    pub fn check_table_deadlock(&self) -> Result<(), DbException> {
        let db = self.db.borrow();
        let Some(wait) = db.table_waits.get(&self.state.id) else { return Ok(()) };
        match db.check_table_deadlock(self.state.id) {
            Some(sessions) => {
                Err(DbException::get(message::DEADLOCK_1, &[&db.deadlock_details(&sessions, wait.request.lock_type)]))
            }
            None => Ok(()),
        }
    }

    /// `Transaction.waitFor` up to the wait: registers the wait of `c` (when the waiter's transaction is still
    /// open) and detects a deadlock, `DEADLOCK_1` naming the table when this session's transaction is the victim.
    pub fn begin_lock_wait(&self, c: &LockConflict) -> Result<(), DbException> {
        let mut db = self.db.borrow_mut();
        if db.is_closed() || !db.store.is_open(c.waiter) {
            return Ok(());
        }
        match db.store.begin_wait(c) {
            Ok(()) => Ok(()),
            Err(e) => Err(Self::wait_error(&db, c, e)),
        }
    }

    /// Whether the wait of `c` is over: its blocker ended or rolled back to a savepoint; `DEADLOCK_1` when the
    /// waiter was chosen as a deadlock victim meanwhile.
    pub fn lock_wait_over(&self, c: &LockConflict) -> Result<bool, DbException> {
        let db = self.db.borrow();
        if db.is_closed() {
            // a SHUTDOWN closed the database: the statement runs again and finds its session closed
            return Ok(true);
        }
        db.store.wait_over(c).map_err(|e| Self::wait_error(&db, c, e))
    }

    /// The wait of `c` ended.
    pub fn end_lock_wait(&self, c: &LockConflict) {
        let mut db = self.db.borrow_mut();
        if !db.is_closed() {
            db.store.end_wait(c.waiter);
        }
    }

    fn wait_error(db: &Database, c: &LockConflict, e: crate::mvstore::MvStoreError) -> DbException {
        match db.table_of_map(&c.map_name) {
            Some(t) => db.convert_lock_exception(t, e),
            None => store_error(e),
        }
    }

    /// `Command.executeUpdate` on `DEADLOCK_1`: the whole transaction rolls back.
    pub fn rollback_transaction(&mut self) -> Result<(), DbException> {
        let mut db = self.db.borrow_mut();
        if db.is_closed() {
            return Ok(());
        }
        self.state.rollback(&mut db)
    }

    /// `SessionLocal.getLockTimeout()`.
    pub fn lock_timeout(&self) -> i32 {
        self.state.lock_timeout
    }

    /// `getModificationId()`.
    pub fn modification_id(&self) -> i32 {
        let temp = self.db.borrow().temp_table_modifications.get(&self.state.id).copied().unwrap_or(0);
        self.state.modification_id.wrapping_add(temp)
    }

    /// `Database.getRemoteSettingsId()`.
    pub fn remote_settings_id(&self) -> i64 {
        self.db.borrow().remote_settings_id
    }

    /// Whether this session's database is still registered (open).
    pub fn database_open(&self) -> bool {
        with_databases(|d| d.values().any(|open| Arc::ptr_eq(open, &self.db)))
    }
}

/// `Command.executeUpdate(generatedKeysRequest, commitIfAutoCommit)`.
pub fn execute_update(
    db: &mut Database,
    s: &mut SessionState,
    c: &CommandContainer,
    params: &[Value],
    commit_if_auto_commit: bool,
) -> R<i64> {
    // SessionLocal.setCurrentCommand: the query timeout starts
    let _cancel = crate::engine::cancel::start_command(s.query_timeout, &s.throttle);
    let mut p = s.provider(db.mode);
    p.command_sql = Some(c.sql.clone());
    db.command_started(s, &c.sql);
    let r = crate::util::date_time::with_provider(p, || execute_update_in(db, s, c, params, commit_if_auto_commit));
    end_command(db, s);
    r
}

/// `setCurrentCommand(null)`: the taken `currentTimestamp` lasts the command unless the mode keeps it for the
/// transaction.
fn end_command(db: &mut Database, s: &mut SessionState) {
    db.command_ended(s);
    if !db.mode.date_time_value_within_transaction {
        s.now = None;
    }
}

fn execute_update_in(
    db: &mut Database,
    s: &mut SessionState,
    c: &CommandContainer,
    params: &[Value],
    commit_if_auto_commit: bool,
) -> R<i64> {
    let c = c.recompile_if_required(db, s, params)?;
    let with_values = c.with_param_values(db, s, params)?;
    let params = &*with_values;
    let transactional = c.is_transactional();
    commit_if_non_transactional(db, s, transactional)?;
    let rollback = s.set_savepoint(db)?;
    s.start_statement(db, Some(&c))?;
    let r = match crate::command::update(db, s, &c, params) {
        Ok(n) => Ok(n),
        Err(e) => {
            let e = e.add_sql(&c.sql);
            s.adopt_trigger_transaction(db);
            if e.error_code == message::DEADLOCK_1 {
                s.rollback(db)?;
            } else if s.transaction.is_some() {
                s.rollback_to(db, Some(rollback))?;
            }
            Err(e)
        }
    };
    s.end_statement(db)?;
    // stop(commitIfAutoCommit)
    if !s.closed {
        commit_if_non_transactional(db, s, transactional)?;
        if commit_if_auto_commit && transactional && s.auto_commit {
            s.commit(db, false)?;
        }
    }
    r
}

/// `Command.executeQuery`.
pub fn execute_query(
    db: &mut Database,
    s: &mut SessionState,
    c: &CommandContainer,
    params: &[Value],
) -> R<LocalResult> {
    let _cancel = crate::engine::cancel::start_command(s.query_timeout, &s.throttle);
    let mut p = s.provider(db.mode);
    p.command_sql = Some(c.sql.clone());
    db.command_started(s, &c.sql);
    let r = crate::util::date_time::with_provider(p, || execute_query_in(db, s, c, params));
    end_command(db, s);
    r
}

fn execute_query_in(db: &mut Database, s: &mut SessionState, c: &CommandContainer, params: &[Value]) -> R<LocalResult> {
    let c = c.recompile_if_required(db, s, params)?;
    let with_values = c.with_param_values(db, s, params)?;
    let params = &*with_values;
    s.start_statement(db, Some(&c))?;
    let r = crate::command::query(db, s, &c, params).map_err(|e| e.add_sql(&c.sql));
    s.end_statement(db)?;
    let transactional = c.is_transactional();
    commit_if_non_transactional(db, s, transactional)?;
    if transactional && s.auto_commit {
        s.commit(db, false)?;
    }
    r
}

/// `Command.commitIfNonTransactional()`.
fn commit_if_non_transactional(db: &mut Database, s: &mut SessionState, transactional: bool) -> R<()> {
    if !transactional {
        let auto_commit = s.auto_commit;
        s.commit(db, true)?;
        if !auto_commit && s.auto_commit {
            s.begin();
        }
    }
    Ok(())
}

/// `Database.close`: the file is released now, whoever still holds the object.
fn close_database(cell: &Arc<DatabaseCell>) {
    let name = cell.borrow().name.clone();
    with_databases(|d| {
        if d.get(&name).is_some_and(|open| Arc::ptr_eq(open, cell)) {
            d.remove(&name);
        }
    });
    cell.borrow_mut().close();
}
