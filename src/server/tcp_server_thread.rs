//! `org.h2.server.TcpServerThread`: one client connection. [`run`] is the connection thread: the handshake, then
//! each operation read, executed (as `TcpServerThread.process` does) and answered, on that thread. A connection
//! thread runs an operation holding its server's [`Engine`] lock, so the operations of all connections run one at a
//! time, as they did on the single engine thread this replaces (step 1).

use std::collections::{HashMap, VecDeque};
use std::io::{BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

mod lane;

use super::{Shared, allow, to_real_path};
use crate::command::CommandContainer;
use crate::engine::cancel;
use crate::engine::database::{DEFAULT_WRITE_DELAY, Database};
use crate::engine::session::{self, ConnectionInfo, SessionLocal, SharedDatabases};
use crate::engine::shared;
use crate::message::{self, DbException};
use crate::mvstore::tx::LockConflict;
use crate::result::{LocalResult, ResultColumn};
use crate::tools::trace_replay::Arg;
use crate::value::Value;
use crate::value::transfer::{self, TransferIn, TransferOut};
use crate::value::type_info::TypeInfo;

// SessionRemote operation codes and statuses
const SESSION_PREPARE: i32 = 0;
const SESSION_CLOSE: i32 = 1;
const COMMAND_EXECUTE_QUERY: i32 = 2;
const COMMAND_EXECUTE_UPDATE: i32 = 3;
const COMMAND_CLOSE: i32 = 4;
const RESULT_FETCH_ROWS: i32 = 5;
const RESULT_RESET: i32 = 6;
const RESULT_CLOSE: i32 = 7;
const COMMAND_COMMIT: i32 = 8;
const CHANGE_ID: i32 = 9;
const COMMAND_GET_META_DATA: i32 = 10;
const SESSION_SET_ID: i32 = 12;
const SESSION_CANCEL_STATEMENT: i32 = 13;
const SESSION_CHECK_KEY: i32 = 14;
const SESSION_SET_AUTOCOMMIT: i32 = 15;
const SESSION_HAS_PENDING_TRANSACTION: i32 = 16;
const LOB_READ: i32 = 17;
const SESSION_PREPARE_READ_PARAMS2: i32 = 18;
const GET_JDBC_META: i32 = 19;
const COMMAND_EXECUTE_BATCH_UPDATE: i32 = 20;

const STATUS_ERROR: i32 = 0;
const STATUS_OK: i32 = 1;
const STATUS_CLOSED: i32 = 2;
const STATUS_OK_STATE_CHANGED: i32 = 3;

/// `SysProperties.SERVER_CACHED_OBJECTS`.
const SERVER_CACHED_OBJECTS: i32 = 64;
/// `16 * Constants.IO_BUFFER_SIZE`: the most one `LOB_READ` answers.
const LOB_READ_MAX: i32 = 16 * 4096;

pub(crate) fn io_db(e: std::io::Error) -> DbException {
    transfer::io_error(e)
}

/// What the client asked for when opening a session.
pub(crate) struct ConnectRequest {
    db: Option<String>,
    original_url: Option<String>,
    user: String,
    user_password_hash: Vec<u8>,
    file_password_hash: Option<Vec<u8>>,
    properties: Vec<(String, String)>,
    base_dir: Option<String>,
    if_exists: bool,
    version: i32,
    /// `NetworkConnectionInfo`: the server's and the client's addresses.
    server: String,
    client_addr: String,
    /// The connection thread's name (`H2 TCP Server (...) thread-<id>`).
    thread: String,
    /// The server this connection belongs to ([`cancel::Control::server`]).
    server_key: usize,
}

use crate::command::generated_keys::{GeneratedKeysRequest as GeneratedKeys, MergedResult};

/// One operation of `TcpServerThread.process`, read off the socket.
pub(crate) enum Op {
    Connect(Box<ConnectRequest>),
    Prepare {
        id: i32,
        sql: String,
        read_params: bool,
        flag: Arc<AtomicBool>,
    },
    Close,
    Commit,
    GetMetaData {
        id: i32,
        object_id: i32,
    },
    ExecuteQuery {
        id: i32,
        object_id: i32,
        max_rows: i64,
        fetch_size: i32,
        params: Vec<Value>,
    },
    ExecuteUpdate {
        id: i32,
        params: Vec<Value>,
        keys: GeneratedKeys,
    },
    CommandClose {
        id: i32,
    },
    FetchRows {
        id: i32,
        count: i32,
    },
    ResultReset {
        id: i32,
    },
    ResultClose {
        id: i32,
    },
    ChangeId {
        old: i32,
        new: i32,
    },
    SetId {
        time_zone: Option<String>,
    },
    SetAutoCommit(bool),
    HasPendingTransaction,
    LobRead {
        lob_id: i64,
        hmac: Vec<u8>,
        offset: i64,
        length: i32,
    },
    GetJdbcMeta {
        code: i32,
        args: Vec<Value>,
    },
    BatchUpdate {
        id: i32,
        batch: Vec<Vec<Value>>,
        keys: GeneratedKeys,
    },
    /// The socket closed or broke: the session ends.
    Disconnect,
    /// A `COMMAND_EXECUTE_BATCH_UPDATE` whose item met another session's lock: what is left of it, parked.
    BatchResume(Box<BatchRun>),
}

/// A batch in progress (`CommandContainer.executeBatchUpdate`): the items not yet run, and what the run ones
/// answered. Each item is its own `executeUpdate`, with its own lock waits.
pub(crate) struct BatchRun {
    id: i32,
    items: VecDeque<Vec<Value>>,
    counts: Vec<i64>,
    exceptions: Vec<DbException>,
    keys: GeneratedKeys,
    /// The generated keys of the items run so far (`Command.executeBatchUpdate`'s `MergedResult`).
    merged: MergedResult,
    /// `session.getModificationId()` before the first item ran.
    old: Option<i32>,
}

/// What the connection threads of one server share to run their operations (what the engine thread was): who runs
/// one, and the server's open databases (`Engine.DATABASES`). One operation holds the engine at a time; while its
/// statement waits at a checkpoint and lends its database ([`shared::Lender`]), the operations waiting for the engine
/// run one after the other as its guests.
pub(crate) struct Engine {
    state: Mutex<Baton>,
    /// Notified whenever the engine, or a guest's turn, is given back, and when a lend opens.
    changed: Condvar,
    databases: SharedDatabases,
    /// The server ([`cancel::Control::server`]).
    server_key: usize,
}

#[derive(Default)]
struct Baton {
    /// An operation holds the engine.
    held: bool,
    /// The operations waiting for the engine (the background writer is not one of them).
    waiting: usize,
    /// The holder's statement waits at a checkpoint and lends its database.
    lend: Option<Lend>,
}

struct Lend {
    /// The lent `&mut Database`.
    db: *mut Database,
    /// A guest runs.
    guest: bool,
    /// How many more guests this lend lets in.
    guests_left: usize,
}

// SAFETY: the pointer is only dereferenced by a guest thread through `shared::as_guest`, while the lender waits.
unsafe impl Send for Lend {}

/// How an operation runs: holding the engine, or as a guest of the lent database at another statement's checkpoint.
#[derive(Clone, Copy)]
enum Role {
    Owner,
    Guest(*mut Database),
}

impl Engine {
    /// The engine of a server, and its background writer thread, which ends with the engine.
    pub(crate) fn start(server_key: usize) -> std::io::Result<Arc<Engine>> {
        let engine = Arc::new(Engine {
            state: Mutex::new(Baton::default()),
            changed: Condvar::new(),
            databases: Default::default(),
            server_key,
        });
        let weak = Arc::downgrade(&engine);
        std::thread::Builder::new().name("h2 writer".into()).spawn(move || background_writer(weak))?;
        Ok(engine)
    }

    fn state(&self) -> MutexGuard<'_, Baton> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits until this thread may run an operation: the engine is free, or (`guest`) a statement lends its database.
    fn acquire(&self, guest: bool) -> Role {
        let mut st = self.state();
        if guest {
            st.waiting += 1;
        }
        loop {
            if !st.held {
                st.held = true;
                if guest {
                    st.waiting -= 1;
                }
                return Role::Owner;
            }
            if guest {
                if let Some(l) = st.lend.as_mut().filter(|l| !l.guest && l.guests_left > 0) {
                    l.guest = true;
                    l.guests_left -= 1;
                    let db = l.db;
                    st.waiting -= 1;
                    return Role::Guest(db);
                }
            }
            st = self.changed.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn release(&self, role: Role) {
        let mut st = self.state();
        match role {
            Role::Owner => st.held = false,
            Role::Guest(_) => {
                if let Some(l) = st.lend.as_mut() {
                    l.guest = false;
                }
            }
        }
        drop(st);
        self.changed.notify_all();
    }

    /// A parked operation waits until another operation ends, or a poll passes.
    fn wait_a_while(&self) {
        let st = self.state();
        let _ = self.changed.wait_timeout(st, PARK_POLL);
    }
}

impl shared::Lender for Engine {
    /// The guests are the operations that wait when the lend opens, and those that come while the throttle sleeps.
    fn lend(&self, db: *mut Database, pause: Duration) {
        let deadline = Instant::now() + pause;
        let mut st = self.state();
        if st.waiting == 0 && pause.is_zero() {
            return;
        }
        let guests_left = if pause.is_zero() { st.waiting } else { usize::MAX };
        st.lend = Some(Lend { db, guest: false, guests_left });
        self.changed.notify_all();
        loop {
            let Some(l) = st.lend.as_ref() else { break };
            if l.guest || (l.guests_left > 0 && st.waiting > 0) {
                st = self.changed.wait(st).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            st = self.changed.wait_timeout(st, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        st.lend = None;
    }
}

/// The answer to an operation; `close` ends the connection after it is written.
pub(crate) struct Reply {
    bytes: Vec<u8>,
    close: bool,
}

/// `sendSQLException`.
fn write_exception(out: &mut TransferOut, e: &DbException) {
    let trace = format!("org.h2.jdbc.JdbcSQLException: {}\n\tat h2-rs\n", e.message());
    out.write_str(&e.sql_state)
        .write_str(&e.original_message)
        .write_string(e.sql.as_deref())
        .write_int(e.error_code)
        .write_str(&trace);
}

/// `sendError(t, true)`.
fn error_answer(version: i32, e: &DbException) -> Vec<u8> {
    let mut out = TransferOut::new(version);
    out.write_int(STATUS_ERROR);
    write_exception(&mut out, e);
    out.buf
}

/// The connection thread: `TcpServerThread.run`.
pub(crate) fn run(stream: TcpStream, shared: Shared, connection: u64) {
    let _ = stream.set_nodelay(true);
    let Ok(read_half) = stream.try_clone() else { return };
    let mut writer = stream;
    let mut input = TransferIn::new(BufReader::with_capacity(64 * 1024, read_half));
    let request = match handshake(&mut input, &mut writer, &shared, connection) {
        Ok(Some(r)) => r,
        Ok(None) => return,
        Err(e) => {
            let _ = writer.write_all(&error_answer(input.version, &e));
            return;
        }
    };
    let version = input.version;
    shared.cancel.lock().unwrap_or_else(|e| e.into_inner()).insert(connection, Default::default());
    let engine = shared.engine.clone();
    session::use_databases(engine.databases.clone());
    // this connection's session (a map of one, as the engine thread kept every connection's)
    let mut sessions: HashMap<u64, Remote> = HashMap::new();
    let mut send = |op: Op| execute(&engine, &mut sessions, connection, op);
    let mut open = {
        let r = send(Op::Connect(Box::new(request)));
        writer.write_all(&r.bytes).is_ok() && !r.close
    };
    let server_key = Arc::as_ptr(&shared.next_connection) as usize;
    let own = if open { cancel::Control::find_own(server_key, connection) } else { None };
    let mut lane = lane::Lane::default();
    while open {
        let op = match read_op(&mut input, &shared, connection) {
            Ok(Some(op)) => op,
            Ok(None) => break,
            Err(ReadError::Io) => break,
            Err(ReadError::Db(e)) => {
                // TcpServerThread.run: sendError(e, true) and go on with the next operation
                open = writer.write_all(&error_answer(version, &e)).is_ok();
                continue;
            }
        };
        match lane.intercept(&op, version, own.as_ref()) {
            lane::Step::Pass => {}
            lane::Step::Done => continue,
            lane::Step::Reply(bytes) => {
                open = writer.write_all(&bytes).is_ok();
                continue;
            }
        }
        let r = send(op);
        if !r.bytes.is_empty() && writer.write_all(&r.bytes).is_err() {
            break;
        }
        open = !r.close;
    }
    send(Op::Disconnect);
    shared.cancel.lock().unwrap_or_else(|e| e.into_inner()).remove(&connection);
    let _ = writer.shutdown(std::net::Shutdown::Both);
}

/// The first part of `TcpServerThread.run`: versions, then either a cancel / check-key request (answered here,
/// `None`) or the connection properties of a new session.
fn handshake<T: std::io::Read>(
    input: &mut TransferIn<T>,
    writer: &mut TcpStream,
    shared: &Shared,
    connection: u64,
) -> Result<Option<ConnectRequest>, DbException> {
    if !allow(writer, shared.options.allow_others) {
        return Err(DbException::get(message::REMOTE_CONNECTION_NOT_ALLOWED, &[]));
    }
    let min_client = input.read_int()?;
    let version_error = |v: i32, supported: i32| {
        DbException::get(message::DRIVER_VERSION_ERROR_2, &[&v.to_string(), &supported.to_string()])
    };
    if min_client < 6 {
        return Err(version_error(min_client, transfer::TCP_PROTOCOL_VERSION_MIN_SUPPORTED));
    }
    let max_client = input.read_int()?;
    if max_client < transfer::TCP_PROTOCOL_VERSION_MIN_SUPPORTED {
        return Err(version_error(max_client, transfer::TCP_PROTOCOL_VERSION_MIN_SUPPORTED));
    } else if min_client > transfer::TCP_PROTOCOL_VERSION_MAX_SUPPORTED {
        return Err(version_error(min_client, transfer::TCP_PROTOCOL_VERSION_MAX_SUPPORTED));
    }
    let version = max_client.min(transfer::TCP_PROTOCOL_VERSION_MAX_SUPPORTED);
    input.version = version;
    let db = input.read_string()?;
    let original_url = input.read_string()?;
    if db.is_none() && original_url.is_none() {
        let target = input.read_string()?.unwrap_or_default();
        let command = input.read_int()?;
        if command == SESSION_CANCEL_STATEMENT {
            let statement = input.read_int()?;
            shared.cancel_statement(&target, statement);
        } else if command == SESSION_CHECK_KEY {
            // checkKeyAndGetDatabaseName without a key returns the name it was given: never this server
            let mut out = TransferOut::new(version);
            out.write_int(STATUS_ERROR);
            let _ = writer.write_all(&out.buf);
        }
        return Ok(None);
    }
    let user = input.read_string()?.unwrap_or_default();
    let user_password_hash = input.read_bytes()?.unwrap_or_default();
    let file_password_hash = input.read_bytes()?;
    let n = input.read_int()?;
    let mut properties = Vec::new();
    for _ in 0..n {
        let k = input.read_string()?.unwrap_or_default();
        let v = input.read_string()?.unwrap_or_default();
        properties.push((k, v));
    }
    let mut out = TransferOut::new(version);
    out.write_int(STATUS_OK).write_int(version);
    writer.write_all(&out.buf).map_err(io_db)?;
    if file_password_hash.is_some() {
        // the file encryption key follows
        input.read_bytes()?;
    }
    Ok(Some(ConnectRequest {
        db,
        original_url,
        user,
        user_password_hash,
        file_password_hash,
        properties,
        base_dir: shared.options.base_dir.clone(),
        if_exists: shared.options.if_exists,
        version,
        server: writer.local_addr().map(|a| format!("tcp://{a}")).unwrap_or_default(),
        client_addr: writer.peer_addr().map(|a| a.to_string()).unwrap_or_default(),
        thread: format!("{} thread-{connection}", shared.thread_name),
        server_key: Arc::as_ptr(&shared.next_connection) as usize,
    }))
}

enum ReadError {
    Io,
    Db(DbException),
}

/// Reads one operation as `process()` reads it. `Ok(None)`: an unknown operation (the connection closes).
fn read_op<T: std::io::Read>(
    input: &mut TransferIn<T>,
    shared: &Shared,
    connection: u64,
) -> Result<Option<Op>, ReadError> {
    let io = |_| ReadError::Io;
    let operation = input.read_int().map_err(io)?;
    // a failure inside a value is a protocol error once the operation's frame was read; a short read is the
    // connection's end
    let db =
        |e: DbException| if e.error_code == message::CONNECTION_BROKEN_1 { ReadError::Io } else { ReadError::Db(e) };
    let registry = || shared.cancel.lock().unwrap_or_else(|e| e.into_inner());
    Ok(Some(match operation {
        SESSION_PREPARE | SESSION_PREPARE_READ_PARAMS2 => {
            let id = input.read_int().map_err(io)?;
            let sql = input.read_string().map_err(io)?.unwrap_or_default();
            let flag = Arc::new(AtomicBool::new(false));
            if let Some(t) = registry().get_mut(&connection) {
                t.flags.insert(id, flag.clone());
            }
            Op::Prepare { id, sql, read_params: operation == SESSION_PREPARE_READ_PARAMS2, flag }
        }
        SESSION_CLOSE => Op::Close,
        COMMAND_COMMIT => Op::Commit,
        COMMAND_GET_META_DATA => {
            let id = input.read_int().map_err(io)?;
            Op::GetMetaData { id, object_id: input.read_int().map_err(io)? }
        }
        COMMAND_EXECUTE_QUERY => {
            let id = input.read_int().map_err(io)?;
            let object_id = input.read_int().map_err(io)?;
            let max_rows = input.read_row_count().map_err(io)?;
            let fetch_size = input.read_int().map_err(io)?;
            let params = read_params(input).map_err(db)?;
            Op::ExecuteQuery { id, object_id, max_rows, fetch_size, params }
        }
        COMMAND_EXECUTE_UPDATE => {
            let id = input.read_int().map_err(io)?;
            let params = read_params(input).map_err(db)?;
            let keys = read_generated_keys_request(input).map_err(db)?;
            Op::ExecuteUpdate { id, params, keys }
        }
        COMMAND_CLOSE => {
            let id = input.read_int().map_err(io)?;
            if let Some(t) = registry().get_mut(&connection) {
                t.flags.remove(&id);
            }
            Op::CommandClose { id }
        }
        RESULT_FETCH_ROWS => {
            let id = input.read_int().map_err(io)?;
            Op::FetchRows { id, count: input.read_int().map_err(io)? }
        }
        RESULT_RESET => Op::ResultReset { id: input.read_int().map_err(io)? },
        RESULT_CLOSE => Op::ResultClose { id: input.read_int().map_err(io)? },
        CHANGE_ID => {
            let old = input.read_int().map_err(io)?;
            let new = input.read_int().map_err(io)?;
            if let Some(t) = registry().get_mut(&connection) {
                if let Some(f) = t.flags.remove(&old) {
                    t.flags.insert(new, f);
                }
            }
            Op::ChangeId { old, new }
        }
        SESSION_SET_ID => {
            let session_id = input.read_string().map_err(io)?;
            let time_zone = if input.version >= transfer::TCP_PROTOCOL_VERSION_20 {
                input.read_string().map_err(io)?
            } else {
                None
            };
            if let Some(t) = registry().get_mut(&connection) {
                t.session_id = session_id;
            }
            Op::SetId { time_zone }
        }
        SESSION_SET_AUTOCOMMIT => Op::SetAutoCommit(input.read_boolean().map_err(io)?),
        SESSION_HAS_PENDING_TRANSACTION => Op::HasPendingTransaction,
        LOB_READ => {
            let lob_id = input.read_long().map_err(io)?;
            let hmac = input.read_bytes().map_err(io)?.unwrap_or_default();
            let offset = input.read_long().map_err(io)?;
            let length = input.read_int().map_err(io)?;
            Op::LobRead { lob_id, hmac, offset, length }
        }
        GET_JDBC_META => {
            let code = input.read_int().map_err(io)?;
            let n = input.read_int().map_err(io)?;
            let mut args = Vec::new();
            for _ in 0..n {
                args.push(input.read_value(None).map_err(db)?);
            }
            Op::GetJdbcMeta { code, args }
        }
        COMMAND_EXECUTE_BATCH_UPDATE => {
            let id = input.read_int().map_err(io)?;
            let size = input.read_int().map_err(io)?;
            let mut batch = Vec::new();
            for _ in 0..size {
                batch.push(read_params(input).map_err(db)?);
            }
            let keys = read_generated_keys_request(input).map_err(db)?;
            Op::BatchUpdate { id, batch, keys }
        }
        _ => return Ok(None),
    }))
}

/// `setParameters`: a count, then the values.
fn read_params<T: std::io::Read>(input: &mut TransferIn<T>) -> Result<Vec<Value>, DbException> {
    let n = input.read_int()?;
    let mut v = Vec::new();
    for _ in 0..n {
        v.push(input.read_value(None)?);
    }
    Ok(v)
}

/// `readGeneratedKeysRequest`.
fn read_generated_keys_request<T: std::io::Read>(input: &mut TransferIn<T>) -> Result<GeneratedKeys, DbException> {
    let mode = input.read_int()?;
    match mode {
        0 => Ok(GeneratedKeys::None),
        1 => Ok(GeneratedKeys::Auto),
        2 => {
            let n = input.read_int()?;
            let mut keys = Vec::new();
            for _ in 0..n {
                keys.push(input.read_int()?);
            }
            Ok(GeneratedKeys::ColumnNumbers(keys))
        }
        3 => {
            let n = input.read_int()?;
            let mut keys = Vec::new();
            for _ in 0..n {
                keys.push(input.read_string()?.unwrap_or_default());
            }
            Ok(GeneratedKeys::ColumnNames(keys))
        }
        _ => {
            Err(DbException::get(message::CONNECTION_BROKEN_1, &[&format!("Unsupported generated keys' mode {mode}")]))
        }
    }
}

/// A server-side result (`ResultInterface`): the rows and the read position.
struct RemoteResult {
    result: LocalResult,
    pos: usize,
}

enum Cached {
    Command { command: CommandContainer, flag: Arc<AtomicBool> },
    Result(RemoteResult),
}

/// `SmallMap`: cached commands and results by the client's ids; old ids are dropped once it holds twice its
/// size.
#[derive(Default)]
struct SmallMap {
    map: HashMap<i32, Cached>,
    last_id: i32,
}

impl SmallMap {
    fn add(&mut self, id: i32, o: Cached) {
        if self.map.len() as i32 > SERVER_CACHED_OBJECTS * 2 {
            let last = self.last_id;
            self.map.retain(|k, _| *k > last - SERVER_CACHED_OBJECTS);
        }
        if id > self.last_id {
            self.last_id = id;
        }
        self.map.insert(id, o);
    }

    fn object_closed() -> DbException {
        DbException::get(message::OBJECT_CLOSED, &[])
    }

    fn command(&self, id: i32) -> Result<(CommandContainer, Arc<AtomicBool>), DbException> {
        match self.map.get(&id) {
            Some(Cached::Command { command, flag }) => Ok((command.clone(), flag.clone())),
            _ => Err(Self::object_closed()),
        }
    }

    fn result(&mut self, id: i32) -> Result<&mut RemoteResult, DbException> {
        match self.map.get_mut(&id) {
            Some(Cached::Result(r)) => Ok(r),
            _ => Err(Self::object_closed()),
        }
    }
}

/// One session, on its connection thread.
struct Remote {
    session: SessionLocal,
    version: i32,
    cache: SmallMap,
    lob_mac_salt: Vec<u8>,
    /// `lobs`: the LOBs being read (`CachedInputStream`), whole.
    lobs: HashMap<i64, Vec<u8>>,
    /// `lastRemoteSettingsId`.
    last_remote_settings_id: i64,
    /// The name of the connection thread H2 would run this session's statements on.
    thread: String,
    /// What other sessions' `CANCEL_SESSION` / `ABORT_SESSION` reach this session through.
    control: Arc<cancel::Control>,
}

/// An operation waiting for another session's lock (`Transaction.waitFor`). Its statement failed at once on the
/// held entry and was rolled back to its savepoint (the store of an h2-rs database is driven by this one thread and
/// cannot wait inside a statement); it runs again from the start when the wait is over.
struct Parked {
    connection: u64,
    op: Op,
    /// The wait started plus the session's lock timeout.
    deadline: Instant,
    /// The held entry, when the store knows its holder; without one (`CONCURRENT_UPDATE_1` of a unique index,
    /// which H2's `Command.filterConcurrentUpdate` retries in a loop) the operation runs again every poll.
    conflict: Option<LockConflict>,
    /// The error of the last attempt.
    error: DbException,
}

/// How often a parked operation looks at its wait while no other operation ends.
const PARK_POLL: Duration = Duration::from_millis(10);

/// What became of an operation.
enum Outcome {
    Reply(Reply),
    Park(Parked),
}

/// Runs one operation of `connection` on its own thread, under the engine lock. An operation that meets a lock held
/// by another session is parked: the thread lets the lock go and waits until another operation ends (or a poll
/// passes), then looks at the wait again, so the session holding the lock can release it (H2 waits inside the
/// statement on the connection's own thread). `COMMAND_CLOSE` and `RESULT_CLOSE` have no answer and touch only this
/// connection's cache: they never wait for the lock, which another session's statement may hold.
fn execute(engine: &Arc<Engine>, sessions: &mut HashMap<u64, Remote>, connection: u64, op: Op) -> Reply {
    if matches!(op, Op::CommandClose { .. } | Op::ResultClose { .. }) {
        if let Some(remote) = sessions.get_mut(&connection) {
            close_cached(remote, &op);
        }
        return Reply { bytes: Vec::new(), close: false };
    }
    let mut outcome = run_as(engine, sessions, connection, |sessions| handle(sessions, connection, op, None));
    loop {
        match outcome {
            Outcome::Reply(r) => return r,
            Outcome::Park(mut p) => {
                p.connection = connection;
                engine.wait_a_while();
                outcome = run_as(engine, sessions, connection, |sessions| wake(sessions, p));
            }
        }
    }
}

/// Runs `f` once this thread may: holding the engine (its statements then lend their database at their checkpoints)
/// or as a guest of a statement that lends the database.
fn run_as(
    engine: &Arc<Engine>,
    sessions: &mut HashMap<u64, Remote>,
    connection: u64,
    f: impl FnOnce(&mut HashMap<u64, Remote>) -> Outcome,
) -> Outcome {
    let role = engine.acquire(true);
    let outcome = match role {
        Role::Owner => {
            close_aborted(engine);
            match sessions.get(&connection).map(|r| r.session.db.clone()) {
                Some(db) => {
                    let lender: Arc<dyn shared::Lender> = engine.clone();
                    shared::with_lender(lender, &db, || guarded(sessions, connection, f))
                }
                None => guarded(sessions, connection, f),
            }
        }
        // SAFETY: the lender waits at its checkpoint until this guest releases its turn below
        Role::Guest(db) => unsafe { shared::as_guest(db, || guarded(sessions, connection, f)) },
    };
    // the operation ended or rolled back to its savepoint, which a parked operation may have waited for
    engine.release(role);
    outcome
}

/// `TcpServerThread.process` for `COMMAND_CLOSE` / `RESULT_CLOSE`.
fn close_cached(remote: &mut Remote, op: &Op) {
    match *op {
        Op::CommandClose { id } => {
            // TcpServerThread COMMAND_CLOSE: command.close() (its session's query cache may hand it out again)
            if let Some(Cached::Command { command, .. }) = remote.cache.map.get(&id) {
                command.close();
                remote.cache.map.remove(&id);
            }
        }
        Op::ResultClose { id } => {
            if matches!(remote.cache.map.get(&id), Some(Cached::Result(_))) {
                remote.cache.map.remove(&id);
            }
        }
        _ => {}
    }
}

/// `SessionLocal.close()` of the sessions of this server an `ABORT_SESSION` named while their statement or another
/// session's ran ([`cancel::Control::abort_later`]).
fn close_aborted(engine: &Engine) {
    if !cancel::take_pending_abort() {
        return;
    }
    for control in cancel::Control::aborted(engine.server_key) {
        if control.is_running() {
            // its operation, waiting at a checkpoint, ends first (with DATABASE_IS_CLOSED)
            cancel::rearm_pending_abort();
            continue;
        }
        let Some(db) = control.database.upgrade() else { continue };
        if let Some(mut db) = db.try_borrow_mut() {
            if !db.is_closed() {
                let _ = db.abort_session(control.id);
            }
        }
    }
}

/// How often the background writer ticks the databases of its server: the MVStore writer thread's sleep,
/// `max(10, autoCommitDelay / 3)` with the default write delay.
const WRITER_SLEEP: Duration = Duration::from_millis(DEFAULT_WRITE_DELAY as u64 / 3);

/// `MVStore.BackgroundWriterThread` for the file databases the server's sessions have open
/// (`Database.setWriteDelay(500)`), one tick per [`WRITER_SLEEP`] under the engine lock, until the server is gone.
/// It also closes the sessions an `ABORT_SESSION` named while every connection was idle.
fn background_writer(engine: Weak<Engine>) {
    loop {
        std::thread::sleep(WRITER_SLEEP);
        let Some(engine) = engine.upgrade() else { return };
        let role = engine.acquire(false);
        close_aborted(&engine);
        let databases: Vec<_> = engine.databases.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        for db in databases {
            if let Some(mut db) = db.try_borrow_mut() {
                // only while sessions are open on it, as the engine thread ticked the databases of its sessions;
                // H2 hands a background failure to the database (`setBackgroundException`) and the next commit that
                // writes the store reports it
                if db.session_count > 0 {
                    let _ = db.write_in_background();
                }
            }
        }
        engine.release(role);
    }
}

/// Runs `f`, turning a panic into a `GENERAL_ERROR_1` answer.
fn guarded(
    sessions: &mut HashMap<u64, Remote>,
    connection: u64,
    f: impl FnOnce(&mut HashMap<u64, Remote>) -> Outcome,
) -> Outcome {
    let version = sessions.get(&connection).map_or(transfer::TCP_PROTOCOL_VERSION_MAX_SUPPORTED, |r| r.version);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(sessions))).unwrap_or_else(|p| {
        let what = p
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        Outcome::Reply(Reply {
            bytes: error_answer(version, &DbException::get(message::GENERAL_ERROR_1, &[&what])),
            close: false,
        })
    })
}

/// Runs one operation. `deadline` is set when a parked operation runs again: the end of its lock wait.
fn handle(sessions: &mut HashMap<u64, Remote>, connection: u64, op: Op, deadline: Option<Instant>) -> Outcome {
    // SessionLocal.waitIfExclusiveModeEnabled, first thing of Command.executeQuery / executeUpdate: while another
    // session has the database to itself (SET EXCLUSIVE) the statement waits, with no timeout, as a parked operation
    // that runs again every poll
    if matches!(op, Op::ExecuteQuery { .. } | Op::ExecuteUpdate { .. } | Op::BatchUpdate { .. }) {
        if let Some(remote) = sessions.get(&connection) {
            if remote.session.must_wait_for_exclusive_mode() {
                remote.session.mark_parked();
                let error = DbException::get(message::DATABASE_IS_IN_EXCLUSIVE_MODE, &[]);
                let deadline = Instant::now() + Duration::from_secs(365 * 24 * 3600);
                return Outcome::Park(Parked { connection: 0, op, deadline, conflict: None, error });
            }
        }
    }
    let control = sessions.get(&connection).map(|r| r.control.clone());
    // the cancel flag of the command this operation runs, which `CANCEL_SESSION` of another session sets
    if let Some(remote) = sessions.get(&connection) {
        let id = match &op {
            Op::ExecuteQuery { id, .. } | Op::ExecuteUpdate { id, .. } | Op::BatchUpdate { id, .. } => Some(*id),
            Op::BatchResume(b) => Some(b.id),
            _ => None,
        };
        if let Some(Ok((_, flag))) = id.map(|id| remote.cache.command(id)) {
            remote.control.set_current(flag);
        }
    }
    cancel::set_busy(true);
    if let Some(c) = &control {
        c.set_running(true);
    }
    let outcome = cancel::with_control(control.clone(), || handle_op(sessions, connection, op, deadline));
    if let Some(c) = &control {
        c.set_running(false);
    }
    cancel::set_busy(false);
    leave_queues_unless_parked(sessions, connection, &outcome);
    if let (Outcome::Reply(_), Some(remote)) = (&outcome, sessions.get(&connection)) {
        // the command ended (a parked one is still the session's current command)
        remote.control.clear_current();
    }
    if let Some(remote) = sessions.get(&connection) {
        let db = remote.session.db.borrow();
        if !db.is_closed() {
            remote.control.set_admin(db.users.get(&remote.session.state.user).is_some_and(|u| u.admin));
        }
        drop(db);
        remote.control.set_auto_commit(remote.session.auto_commit());
    }
    outcome
}

/// `MVTable.lock`'s `finally` (`waitingSessions.remove(session)`): an operation that is answered no longer waits for
/// a table lock; a parked one keeps its place in the queue.
fn leave_queues_unless_parked(sessions: &HashMap<u64, Remote>, connection: u64, outcome: &Outcome) {
    if let (Outcome::Reply(_), Some(remote)) = (outcome, sessions.get(&connection)) {
        remote.session.leave_table_queues();
    }
}

fn handle_op(sessions: &mut HashMap<u64, Remote>, connection: u64, op: Op, deadline: Option<Instant>) -> Outcome {
    Outcome::Reply(match op {
        Op::Connect(r) => {
            let version = r.version;
            let thread = r.thread.clone();
            let (server, client_addr) = (r.server.clone(), r.client_addr.clone());
            let server_key = r.server_key;
            match open_session(*r) {
                Ok(session) => {
                    let control = {
                        let db = session.db.borrow();
                        let c = cancel::Control::new(
                            server_key,
                            connection,
                            &session.db,
                            db.name.clone(),
                            session.state.id,
                        );
                        c.set_admin(db.users.get(&session.state.user).is_some_and(|u| u.admin));
                        c
                    };
                    // TcpServerThread: new NetworkConnectionInfo(server, client address, port, "P" + version)
                    session.set_network_info(server, client_addr, format!("P{version}"));
                    // `Database.setWriteDelay` once the database is open: the server's writer thread writes it
                    session.db.borrow_mut().start_background_writer();
                    let last_remote_settings_id = session.remote_settings_id();
                    sessions.insert(
                        connection,
                        Remote {
                            session,
                            version,
                            cache: SmallMap::default(),
                            lob_mac_salt: transfer::new_lob_mac_salt(),
                            lobs: HashMap::new(),
                            last_remote_settings_id,
                            thread,
                            control,
                        },
                    );
                    Reply { bytes: Vec::new(), close: false }
                }
                Err(e) => Reply { bytes: error_answer(version, &e), close: true },
            }
        }
        Op::Disconnect => {
            if let Some(mut r) = sessions.remove(&connection) {
                r.control.unregister();
                let _ = r.session.close();
            }
            Reply { bytes: Vec::new(), close: true }
        }
        Op::BatchUpdate { id, batch, keys } => {
            let b = BatchRun {
                id,
                items: batch.into(),
                counts: Vec::new(),
                exceptions: Vec::new(),
                keys,
                merged: MergedResult::default(),
                old: None,
            };
            return run_batch(sessions, connection, Box::new(b), None);
        }
        Op::BatchResume(b) => return run_batch(sessions, connection, b, deadline),
        op => {
            let Some(remote) = sessions.get_mut(&connection) else {
                return Outcome::Reply(Reply { bytes: Vec::new(), close: true });
            };
            let again = retry_copy(&op);
            if again.is_some() {
                remote.session.set_statement_resume(deadline.is_some());
                // a conflict left by an earlier statement is not this one's
                remote.session.take_lock_conflict();
                remote.session.take_table_lock_conflict();
            }
            let mut out = TransferOut::new(remote.version);
            let processed = process(remote, op, &mut out);
            remote.session.refresh_info();
            match processed {
                Ok(close) => {
                    if close {
                        if let Some(r) = sessions.remove(&connection) {
                            r.control.unregister();
                        }
                    }
                    Reply { bytes: out.buf, close }
                }
                Err(e) => match again {
                    Some(op) => return lock_wait(remote, op, e, deadline),
                    None => Reply { bytes: error_answer(remote.version, &e), close: false },
                },
            }
        }
    })
}

/// A copy of an operation that may have to wait for a lock and run again.
fn retry_copy(op: &Op) -> Option<Op> {
    match op {
        Op::ExecuteQuery { id, object_id, max_rows, fetch_size, params } => Some(Op::ExecuteQuery {
            id: *id,
            object_id: *object_id,
            max_rows: *max_rows,
            fetch_size: *fetch_size,
            params: params.clone(),
        }),
        Op::ExecuteUpdate { id, params, keys } => {
            Some(Op::ExecuteUpdate { id: *id, params: params.clone(), keys: keys.clone() })
        }
        _ => None,
    }
}

fn error_reply(remote: &Remote, e: &DbException) -> Outcome {
    Outcome::Reply(Reply { bytes: error_answer(remote.version, e), close: false })
}

/// What H2 does where `op` failed with `e`: when the statement met a lock of another session, the wait
/// (`TransactionMap.set` / `Transaction.waitFor`, then `Command.filterConcurrentUpdate`'s retries) as a parked
/// operation; a deadlock when this wait closes a cycle and this transaction is the victim; the error H2 gives once
/// the lock timeout ran out.
fn lock_wait(remote: &mut Remote, op: Op, e: DbException, deadline: Option<Instant>) -> Outcome {
    let retryable = retryable(remote, &op);
    match wait_for_lock(remote, retryable, e, deadline) {
        Wait::Fail(e) => error_reply(remote, &e),
        Wait::Park { deadline, conflict, error } => {
            Outcome::Park(Parked { connection: 0, op, deadline, conflict, error })
        }
    }
}

/// What [`wait_for_lock`] decided.
enum Wait {
    /// The statement fails with this error.
    Fail(DbException),
    /// The statement waits for the lock until `deadline`.
    Park { deadline: Instant, conflict: Option<LockConflict>, error: DbException },
}

/// Whether a statement that failed with `e` waits for another session's lock (see [`lock_wait`]); `retryable` is
/// `Command.isRetryable()` of the statement.
fn wait_for_lock(remote: &mut Remote, retryable: bool, e: DbException, deadline: Option<Instant>) -> Wait {
    let conflict = remote.session.take_lock_conflict();
    // a DDL statement that found its table locked by another session (`MVTable.doLock1`): run again every poll
    let table = remote.session.take_table_lock_conflict();
    let concurrent = matches!(
        e.error_code,
        message::CONCURRENT_UPDATE_1 | message::ROW_NOT_FOUND_IN_PRIMARY_INDEX | message::ROW_NOT_FOUND_WHEN_DELETING_1
    );
    let waits = match e.error_code {
        message::LOCK_TIMEOUT_1 => conflict.is_some() || table.is_some(),
        _ if concurrent => conflict.is_some() || retryable,
        _ => false,
    };
    if !waits {
        return Wait::Fail(e);
    }
    if let Some(request) = table {
        // MVTable.lock: setWaitForLock(this, thread), then doLock1, which checks for a deadlock from its second
        // attempt on (before the timeout)
        remote.session.begin_table_wait(request, &remote.thread);
        if deadline.is_some() {
            if let Err(dead) = remote.session.check_table_deadlock() {
                remote.session.end_table_wait();
                return Wait::Fail(deadlock(remote, dead, &e));
            }
        }
    }
    // the statement's own wait (`FOR UPDATE WAIT n`) replaces the session's lock timeout
    let wait = match &conflict {
        Some(c) if c.timeout_millis > 0 => c.timeout_millis,
        _ => remote.session.lock_timeout(),
    };
    let deadline = deadline.unwrap_or_else(|| Instant::now() + Duration::from_millis(wait.max(0) as u64));
    if Instant::now() >= deadline {
        remote.session.end_table_wait();
        return Wait::Fail(timed_out(&e, retryable));
    }
    if let Some(c) = &conflict {
        if let Err(dead) = remote.session.begin_lock_wait(c) {
            return Wait::Fail(deadlock(remote, dead, &e));
        }
    }
    remote.session.mark_parked();
    Wait::Park { deadline, conflict, error: e }
}

/// Runs the items of a batch in order, from the first not yet run; `deadline` is set when the batch was parked at
/// that item. An item that meets another session's lock parks the whole batch there; an item that fails (its lock
/// wait included) answers `EXECUTE_FAILED` and its exception, and the next item runs (`Command.executeBatchUpdate`).
fn run_batch(
    sessions: &mut HashMap<u64, Remote>,
    connection: u64,
    mut b: Box<BatchRun>,
    mut deadline: Option<Instant>,
) -> Outcome {
    let Some(remote) = sessions.get_mut(&connection) else {
        return Outcome::Reply(Reply { bytes: Vec::new(), close: true });
    };
    let (command, flag) = match remote.cache.command(b.id) {
        Ok(c) => c,
        Err(e) => return error_reply(remote, &e),
    };
    let retryable = command.is_transactional();
    let old = *b.old.get_or_insert_with(|| remote.session.modification_id());
    while let Some(params) = b.items.pop_front() {
        let last = b.items.is_empty();
        // a conflict left by an earlier statement is not this one's
        remote.session.take_lock_conflict();
        remote.session.take_table_lock_conflict();
        let padded = padded(params.clone(), &command);
        let r = cancel::with_cancel_flag(flag.clone(), || {
            remote.session.execute_update_with_keys(&command, &padded, &b.keys, last)
        });
        let e = match r {
            Ok((n, keys)) => {
                if let Some(keys) = keys {
                    b.merged.add(&keys);
                }
                b.counts.push(n);
                deadline = None;
                continue;
            }
            Err(e) => e,
        };
        match wait_for_lock(remote, retryable, e, deadline) {
            Wait::Fail(e) => {
                b.counts.push(-3);
                b.exceptions.push(e);
                deadline = None;
            }
            Wait::Park { deadline, conflict, error } => {
                b.items.push_front(params);
                return Outcome::Park(Parked { connection: 0, op: Op::BatchResume(b), deadline, conflict, error });
            }
        }
    }
    let mut out = TransferOut::new(remote.version);
    let closed = session_closed(&remote.session);
    out.write_int(if closed { STATUS_CLOSED } else { state(remote, old) });
    for c in &b.counts {
        out.write_long(*c);
    }
    if b.keys != GeneratedKeys::None {
        let keys = std::mem::take(&mut b.merged).result();
        if let Err(e) = send_generated_keys(&mut out, keys, &remote.lob_mac_salt) {
            return error_reply(remote, &e);
        }
    }
    out.write_int(b.exceptions.len() as i32);
    for e in &b.exceptions {
        write_exception(&mut out, e);
    }
    out.write_boolean(remote.session.auto_commit());
    if closed {
        if let Some(r) = sessions.remove(&connection) {
            r.control.unregister();
        }
    }
    Outcome::Reply(Reply { bytes: out.buf, close: closed })
}

/// A parked operation's wait ended in `e` (deadlock victim, lock timeout): a statement answers it; a batch records
/// it for the waiting item and goes on with the next one.
fn fail_parked(sessions: &mut HashMap<u64, Remote>, connection: u64, op: Op, e: DbException) -> Outcome {
    match op {
        Op::BatchResume(mut b) => {
            b.items.pop_front();
            b.counts.push(-3);
            b.exceptions.push(e);
            run_batch(sessions, connection, b, None)
        }
        _ => match sessions.get(&connection) {
            Some(remote) => error_reply(remote, &e),
            None => Outcome::Reply(Reply { bytes: Vec::new(), close: true }),
        },
    }
}

/// `Command.isRetryable()`: DDL is not (`DefineCommand`).
fn retryable(remote: &Remote, op: &Op) -> bool {
    let id = match op {
        Op::ExecuteQuery { id, .. } | Op::ExecuteUpdate { id, .. } => *id,
        Op::BatchResume(b) => b.id,
        _ => return false,
    };
    remote.cache.command(id).map(|(c, _)| c.is_transactional()).unwrap_or(false)
}

/// The error once the lock timeout ran out: `filterConcurrentUpdate` turns a retried `CONCURRENT_UPDATE_1`
/// into `LOCK_TIMEOUT_1` built from the cause alone (`DbException.get(LOCK_TIMEOUT_1, e)`), so its table
/// parameter stays unset; a row lock's `LOCK_TIMEOUT_1` is the statement's own error.
fn timed_out(e: &DbException, retryable: bool) -> DbException {
    if e.error_code == message::LOCK_TIMEOUT_1 || !retryable {
        return e.clone();
    }
    let mut t = DbException::get_opt(message::LOCK_TIMEOUT_1, &[]);
    t.sql = e.sql.clone();
    t
}

/// `Command.executeUpdate` on `DEADLOCK_1`: the victim's whole transaction rolls back.
fn deadlock(remote: &mut Remote, dead: DbException, e: &DbException) -> DbException {
    let _ = remote.session.rollback_transaction();
    match &e.sql {
        Some(sql) => dead.add_sql(sql),
        None => dead,
    }
}

/// A parked operation: still waiting, answered (deadlock victim, lock timeout), or run again.
fn wake(sessions: &mut HashMap<u64, Remote>, p: Parked) -> Outcome {
    let connection = p.connection;
    let outcome = wake_op(sessions, p);
    leave_queues_unless_parked(sessions, connection, &outcome);
    outcome
}

fn wake_op(sessions: &mut HashMap<u64, Remote>, p: Parked) -> Outcome {
    let Some(remote) = sessions.get_mut(&p.connection) else {
        return Outcome::Reply(Reply { bytes: Vec::new(), close: true });
    };
    // SessionLocal.suspend by a SHUTDOWN: the waiting statement ends and the session closes
    if remote.session.end_if_suspended() {
        if let Some(c) = &p.conflict {
            remote.session.end_lock_wait(c);
        }
        remote.session.end_table_wait();
        let e = DbException::get(message::DATABASE_IS_IN_EXCLUSIVE_MODE, &[]);
        return fail_parked(sessions, p.connection, p.op, e);
    }
    let over = match &p.conflict {
        Some(c) => match remote.session.lock_wait_over(c) {
            Ok(over) => over,
            Err(dead) => {
                remote.session.end_lock_wait(c);
                let dead = deadlock(remote, dead, &p.error);
                return fail_parked(sessions, p.connection, p.op, dead);
            }
        },
        // nothing to watch: run again every poll, as filterConcurrentUpdate loops
        None => true,
    };
    if !over {
        if Instant::now() < p.deadline {
            return Outcome::Park(p);
        }
        if let Some(c) = &p.conflict {
            remote.session.end_lock_wait(c);
        }
        let e = timed_out(&p.error, retryable(remote, &p.op));
        return fail_parked(sessions, p.connection, p.op, e);
    }
    if let Some(c) = &p.conflict {
        remote.session.end_lock_wait(c);
    }
    // a table lock wait is registered again when the next attempt finds the table still locked
    remote.session.end_table_wait();
    handle(sessions, p.connection, p.op, Some(p.deadline))
}

/// `new ConnectionInfo(db)` with the server's settings, then `Engine.createSession(ci)`.
fn open_session(r: ConnectRequest) -> Result<SessionLocal, DbException> {
    let db = r.db.unwrap_or_default();
    if r.file_password_hash.is_some() {
        return Err(DbException::unsupported("file encryption (CIPHER) over TCP"));
    }
    // ConnectionInfo.parseName
    let mut name = if db == "." { "mem:".to_string() } else { db.clone() };
    if name.starts_with("tcp:") || name.starts_with("ssl:") {
        return Err(DbException::unsupported("a remote database through the TCP server"));
    }
    if let Some(n) = name.strip_prefix("file:") {
        name = n.to_string();
    }
    let persistent = !crate::engine::database::is_in_memory(&name);
    let mut settings = r.properties;
    if r.if_exists {
        settings.retain(|(k, _)| k != "FORBID_CREATION");
        settings.push(("FORBID_CREATION".into(), "TRUE".into()));
    }
    if persistent {
        if let Some(dir) = &r.base_dir {
            name = set_base_dir(&name, dir)?;
        }
        name = real_name(&name, r.original_url.as_deref().unwrap_or(""))?;
    }
    let ci = ConnectionInfo::with_settings(name, format!("jdbc:h2:{db}"), settings);
    SessionLocal::open_with(ci, &r.user, r.user_password_hash)
}

fn is_absolute(name: &str) -> bool {
    name.starts_with('/') || name.starts_with('\\')
}

/// `ConnectionInfo.setBaseDir(dir)` for a persistent database.
fn set_base_dir(name: &str, dir: &str) -> Result<String, DbException> {
    let abs_dir = to_real_path(dir);
    let dir = dir.strip_suffix('/').unwrap_or(dir);
    let absolute = is_absolute(name);
    let n = if absolute { name.to_string() } else { format!("{dir}/{name}") };
    let normalized = to_real_path(&n);
    let outside = || DbException::get(message::IO_EXCEPTION_1, &[&format!("{normalized} outside {abs_dir}")]);
    if normalized == abs_dir || !normalized.starts_with(&abs_dir) {
        return Err(outside());
    }
    if !abs_dir.ends_with('/') && normalized.as_bytes().get(abs_dir.len()) != Some(&b'/') {
        return Err(outside());
    }
    Ok(if absolute { name.to_string() } else { format!("{dir}/{name}") })
}

/// `ConnectionInfo.getName()` of a persistent database: no implicitly relative paths, then the real path.
fn real_name(name: &str, original_url: &str) -> Result<String, DbException> {
    if !is_absolute(name)
        && !name.contains("./")
        && !name.contains(".\\")
        && !name.contains(":/")
        && !name.contains(":\\")
    {
        return Err(DbException::get(message::URL_RELATIVE_TO_CWD, &[original_url]));
    }
    let suffix = ".mv.db";
    let n = to_real_path(&format!("{name}{suffix}"));
    let file_name = n.rsplit('/').next().unwrap_or("");
    if file_name.len() < suffix.len() + 1 {
        return Err(DbException::get(message::INVALID_DATABASE_NAME_1, &[name]));
    }
    Ok(n[..n.len() - suffix.len()].to_string())
}

/// `getState(oldModificationId)`: `STATUS_OK_STATE_CHANGED` when the operation changed the session's state, or
/// when a setting every remote session keeps changed since this session last heard of it (the client then reads
/// `INFORMATION_SCHEMA.SESSION_STATE`). As in H2, the settings id is only taken in when the session state did not
/// change.
fn state(remote: &mut Remote, old: i32) -> i32 {
    if remote.session.modification_id() == old {
        let id = remote.session.remote_settings_id();
        if remote.last_remote_settings_id == id {
            return STATUS_OK;
        }
        remote.last_remote_settings_id = id;
    }
    STATUS_OK_STATE_CHANGED
}

/// `ResultColumn.writeColumn`.
fn write_columns(out: &mut TransferOut, r: &LocalResult) -> Result<(), DbException> {
    for c in &r.columns {
        out.write_str(&c.label).write_str(&c.schema_name).write_str(&c.table_name).write_str(&c.column_name);
        out.write_type_info(&c.type_info)?;
        if out.version < transfer::TCP_PROTOCOL_VERSION_20 {
            out.write_int(c.type_info.get_precision().min(i32::MAX as i64) as i32);
        }
        out.write_boolean(c.identity).write_int(c.nullable);
    }
    Ok(())
}

/// `sendRows(result, count)`.
fn send_rows(out: &mut TransferOut, r: &mut RemoteResult, count: i64, salt: &[u8]) -> Result<(), DbException> {
    let mut count = count;
    while count > 0 {
        count -= 1;
        match r.result.rows.get(r.pos) {
            Some(row) => {
                r.pos += 1;
                out.write_byte(1);
                for v in row.iter().take(r.result.columns.len()) {
                    out.write_value(v, salt)?;
                }
            }
            None => {
                out.write_byte(0);
                break;
            }
        }
    }
    Ok(())
}

/// `sendGeneratedKeys`: the keys result whole.
fn send_generated_keys(out: &mut TransferOut, keys: LocalResult, salt: &[u8]) -> Result<(), DbException> {
    let row_count = keys.rows.len() as i64;
    out.write_int(keys.columns.len() as i32).write_row_count(row_count);
    write_columns(out, &keys)?;
    send_rows(out, &mut RemoteResult { result: keys, pos: 0 }, row_count, salt)
}

fn padded(params: Vec<Value>, command: &CommandContainer) -> Vec<Value> {
    let mut p = params;
    let n = command.parameter_count();
    if p.len() < n {
        p.resize(n, Value::Null);
    }
    p
}

fn session_closed(s: &SessionLocal) -> bool {
    s.state.closed || !s.database_open()
}

/// `TcpServerThread.process()` for one operation; `Ok(true)` when the connection ends.
fn process(remote: &mut Remote, op: Op, out: &mut TransferOut) -> Result<bool, DbException> {
    let salt = remote.lob_mac_salt.clone();
    // `session.getModificationId()` before the operation runs
    let old = remote.session.modification_id();
    match op {
        Op::Connect(_) | Op::Disconnect => unreachable!("handled by the engine loop"),
        Op::Prepare { id, sql, read_params, flag } => {
            let command = remote.session.prepare_command(&sql)?;
            let is_query = command.is_query();
            // isReadOnly: a query is (h2-rs keeps no per-statement read-only flag)
            out.write_int(state(remote, old)).write_boolean(is_query).write_boolean(is_query);
            if read_params {
                out.write_int(command.command_type());
            }
            let n = command.parameter_count();
            out.write_int(n as i32);
            if read_params {
                // ParameterRemote.writeMetaData: Parameter.getType() (the bound column's type, else UNKNOWN) and
                // getNullable() (Expression's NULLABLE_UNKNOWN)
                for i in 0..n {
                    let t = command.parameter_types.get(i).cloned().flatten();
                    out.write_type_info(t.as_ref().unwrap_or(&crate::value::type_info::TypeInfo::UNKNOWN))?;
                    out.write_int(2);
                }
            }
            remote.cache.add(id, Cached::Command { command, flag });
        }
        Op::Close => {
            let _ = remote.session.close();
            out.write_int(STATUS_OK);
            return Ok(true);
        }
        Op::Commit => {
            remote.session.execute_internal("COMMIT")?;
            out.write_int(state(remote, old));
        }
        Op::GetMetaData { id, object_id } => {
            let (command, _) = remote.cache.command(id)?;
            if !command.is_query() {
                return Err(DbException::get(message::GENERAL_ERROR_1, &["java.lang.NullPointerException"]));
            }
            // Command.getMetaData: the result's columns (h2-rs runs the query with NULL parameters for them)
            let params = padded(Vec::new(), &command);
            // H2 describes the columns without evaluating anything: a sequence must not advance for it
            let saved_currval = remote.session.db.borrow().current_value_for.clone();
            remote.session.db.borrow_mut().describe_only = true;
            let r = remote.session.execute_query(&command, &params);
            {
                let mut d = remote.session.db.borrow_mut();
                d.describe_only = false;
                d.current_value_for = saved_currval;
            }
            let mut r = r?;
            r.rows.clear();
            out.write_int(STATUS_OK).write_int(r.columns.len() as i32).write_row_count(0);
            write_columns(out, &r)?;
            remote.cache.add(object_id, Cached::Result(RemoteResult { result: r, pos: 0 }));
        }
        Op::ExecuteQuery { id, object_id, max_rows, fetch_size, params } => {
            let (command, flag) = remote.cache.command(id)?;
            let params = padded(params, &command);
            let mut r = cancel::with_cancel_flag(flag, || remote.session.execute_query(&command, &params))?;
            if max_rows > 0 && (r.rows.len() as i64) > max_rows {
                r.rows.truncate(max_rows as usize);
            }
            let row_count = r.rows.len() as i64;
            out.write_int(state(remote, old)).write_int(r.columns.len() as i32).write_row_count(row_count);
            write_columns(out, &r)?;
            let mut rr = RemoteResult { result: r, pos: 0 };
            send_rows(out, &mut rr, row_count.min(fetch_size as i64), &salt)?;
            remote.cache.add(object_id, Cached::Result(rr));
        }
        Op::ExecuteUpdate { id, params, keys } => {
            let (command, flag) = remote.cache.command(id)?;
            let params = padded(params, &command);
            let (n, keys) = cancel::with_cancel_flag(flag, || {
                remote.session.execute_update_with_keys(&command, &params, &keys, true)
            })?;
            let closed = session_closed(&remote.session);
            out.write_int(if closed { STATUS_CLOSED } else { state(remote, old) });
            out.write_row_count(n).write_boolean(remote.session.auto_commit());
            if let Some(keys) = keys {
                send_generated_keys(out, keys, &salt)?;
            }
            if closed {
                return Ok(true);
            }
        }
        op @ (Op::CommandClose { .. } | Op::ResultClose { .. }) => close_cached(remote, &op),
        Op::FetchRows { id, count } => {
            let r = remote.cache.result(id)?;
            out.write_int(STATUS_OK);
            send_rows(out, r, count as i64, &salt)?;
        }
        Op::ResultReset { id } => {
            remote.cache.result(id)?.pos = 0;
        }
        Op::ChangeId { old, new } => {
            let o = remote.cache.map.remove(&old).ok_or_else(SmallMap::object_closed)?;
            remote.cache.add(new, o);
        }
        Op::SetId { time_zone } => {
            if let Some(tz) = time_zone {
                let p = crate::util::date_time::TimeZoneProvider::of_id(&tz)
                    .map_err(|e| DbException::get(message::INVALID_VALUE_2, &["TIME ZONE", &e]))?;
                remote.session.state.set_time_zone(p);
            }
            out.write_int(STATUS_OK).write_boolean(remote.session.auto_commit());
        }
        Op::SetAutoCommit(on) => {
            remote.session.set_auto_commit(on);
            out.write_int(STATUS_OK);
        }
        Op::HasPendingTransaction => {
            let pending = match remote.session.state.transaction {
                Some(t) => remote.session.db.borrow().store.has_changes(t).unwrap_or(false),
                None => false,
            };
            out.write_int(STATUS_OK).write_int(pending as i32);
        }
        Op::LobRead { lob_id, hmac, offset, length } => {
            if transfer::lob_mac(&salt, lob_id) != hmac {
                return Err(DbException::get(
                    message::CONNECTION_BROKEN_1,
                    &["Invalid lob hmac; possibly the connection was re-opened internally"],
                ));
            }
            if !remote.lobs.contains_key(&lob_id) {
                if remote.lobs.len() >= SERVER_CACHED_OBJECTS as usize {
                    remote.lobs.clear();
                }
                let bytes = remote.session.db.borrow().read_lob(lob_id)?;
                remote.lobs.insert(lob_id, bytes);
            }
            let data = &remote.lobs[&lob_id];
            let start = (offset.max(0) as usize).min(data.len());
            let n = (length.clamp(0, LOB_READ_MAX) as usize).min(data.len() - start);
            out.write_int(STATUS_OK).write_int(n as i32).write_raw(&data[start..start + n]);
        }
        Op::GetJdbcMeta { code, args } => {
            // DatabaseMetaServer.process: the scalar codes answer one RESULT row, the others DatabaseMetaLocal's
            // result set with the arguments as DatabaseMetaRemote sends them
            remote.session.db.borrow_mut().current_session = remote.session.state.id;
            let r = match crate::jdbc::meta::server_value(&remote.session, code) {
                Some(v) => {
                    let ty = match &v {
                        Value::Varchar(s) => {
                            TypeInfo::get(crate::value::type_info::vt::VARCHAR, s.chars().count() as i64, 0, None)
                        }
                        _ => TypeInfo::INTEGER,
                    };
                    LocalResult { columns: vec![ResultColumn::new("RESULT", ty)], rows: vec![vec![v]] }
                }
                None => {
                    let (method, arity) = match code {
                        8 => ("getProcedures", 3),
                        9 => ("getProcedureColumns", 4),
                        10 => ("getTables", 4),
                        11 => ("getSchemas", 0),
                        12 => ("getCatalogs", 0),
                        13 => ("getTableTypes", 0),
                        14 => ("getColumns", 4),
                        15 => ("getColumnPrivileges", 4),
                        16 => ("getTablePrivileges", 3),
                        17 => ("getBestRowIdentifier", 5),
                        18 => ("getVersionColumns", 3),
                        19 => ("getPrimaryKeys", 3),
                        20 => ("getImportedKeys", 3),
                        21 => ("getExportedKeys", 3),
                        22 => ("getCrossReference", 6),
                        23 => ("getTypeInfo", 0),
                        24 => ("getIndexInfo", 5),
                        25 => ("getUDTs", 4),
                        26 => ("getSuperTypes", 3),
                        27 => ("getSuperTables", 3),
                        28 => ("getAttributes", 4),
                        31 => ("getSchemas", 2),
                        32 => ("getFunctions", 3),
                        33 => ("getFunctionColumns", 4),
                        34 => ("getPseudoColumns", 4),
                        _ => {
                            let mut e = DbException::get(message::FEATURE_NOT_SUPPORTED_1, &[]);
                            e.original_message = format!("Feature not supported: \"META {code}\"");
                            return Err(e);
                        }
                    };
                    let args: Vec<Arg> = args.iter().take(arity).map(meta_arg).collect();
                    crate::jdbc::meta::result_set_call(&mut remote.session, method, &args)?
                        .ok_or_else(|| DbException::unsupported(&format!("DatabaseMetaData.{method}")))?
                }
            };
            let row_count = r.rows.len() as i64;
            out.write_int(state(remote, old)).write_int(r.columns.len() as i32).write_row_count(row_count);
            write_columns(out, &r)?;
            send_rows(out, &mut RemoteResult { result: r, pos: 0 }, row_count, &salt)?;
        }
        Op::BatchUpdate { .. } | Op::BatchResume(_) => unreachable!("run by run_batch"),
    }
    Ok(false)
}

/// A `DatabaseMetaServer` argument as `jdbc::meta` takes it.
fn meta_arg(v: &Value) -> Arg {
    match v {
        Value::Null => Arg::Null,
        Value::Boolean(b) => Arg::Bool(*b),
        Value::Integer(i) => Arg::Int(*i),
        Value::Bigint(i) => Arg::Long(*i),
        Value::Array(list) => Arg::Strings(list.iter().filter_map(|x| x.get_string()).collect()),
        other => other.get_string().map_or(Arg::Null, Arg::Str),
    }
}
