//! `org.h2.server`: H2's TCP server (`TcpServer`, `TcpServerThread`), so H2's own JDBC client
//! (`jdbc:h2:tcp://...`) talks to h2-rs. Test infrastructure: H2's JUnit classes run networked against it (h2-rs
//! `docs/upstream-tests.md` section 3); Keycloak does not use it.
//!
//! As in H2, a connection thread per client reads the handshake and each operation (values included) from its
//! socket, runs it and writes the answer back. The server's databases are shared by its connection threads
//! (`engine::shared::DatabaseCell` in the server's registry), but a statement holds `&mut Database` from start to
//! end, so an operation runs holding the server's engine (`tcp_server_thread::Engine`): the operations of all
//! connections run one at a time, as they did on the single engine thread this replaced (step 1).
//! H2 runs them side by side; here a statement lends its database at its checkpoints (every 128 rows, and for as long
//! as `SET THROTTLE` makes it sleep), where the operations waiting for the engine run on their own threads as its
//! guests (`engine::shared::offer`, step 2): another session's `SELECT CANCEL_SESSION(SESSION_ID) FROM
//! INFORMATION_SCHEMA.SESSIONS ...`, or any query, runs while a long statement does.
//! A cancel request (`SESSION_CANCEL_STATEMENT`, sent on a new connection while a statement runs) never waits for
//! the lock: its connection thread sets the command's cancel flag, which the running statement checks every 128
//! rows (`engine::cancel`).
//!
//! Lock waits: H2 runs a thread per connection and a statement that meets another transaction's row waits inside
//! `TransactionMap.set` until that transaction ends. Here the statement fails at once and is rolled back to its
//! savepoint, and its connection thread parks the operation (`tcp_server_thread::execute`): it lets the engine lock
//! go, so the other connections run, and looks again whenever an operation ends; the operation runs again when the
//! holder commits or rolls back, or is answered with H2's deadlock or lock-timeout error. Parking was chosen over
//! waiting inside the statement because a statement holds `&mut Database` from start to end.
//! The same parking serves a batch item (the batch waits at that item; one that times out answers
//! `EXECUTE_FAILED` and the next item runs) and a DDL statement that finds its table locked by another session's
//! open transaction (`MVTable.lock(EXCLUSIVE_LOCK)`, run again every poll until the table is free). As in H2, a
//! cancel or query timeout does not end a wait (`Transaction.waitForThisToEnd` and `MVTable.doLock1` never look at
//! them). A table lock wait (DDL against an open transaction's table, DML or a reader against a table held
//! exclusively by transactional DDL) is registered as the session's `waitForLock` and, from its second attempt on,
//! runs `MVTable.checkDeadlock`: a cycle of table lock waits answers `DEADLOCK_1` with `getDeadlockDetails` to the
//! session that finds it. As in H2, row lock waits take no part in that check.
//!
//! Write delay: a writer thread per server is the MVStore's background writer for the file databases its sessions
//! have open (`Database.setWriteDelay(500)`): a commit no longer writes a chunk of its own, and every 166 ms the store is
//! written when its changes are older than the delay (`MVStore.writeInBackground`). The embedded API has no such
//! thread and keeps writing the store at every commit.
//!
//! What a prepare and an update answer besides rows: the command type (`Prepared.getType()`)
//! and each parameter's type as `Parameter.setColumn` bound it while preparing; the generated keys of an update or
//! batch (`command::generated_keys`); and the state flag of `getState(oldModificationId)` from the session's
//! `modificationId` and the database's `remoteSettingsId`, after which the client reads
//! `INFORMATION_SCHEMA.SESSION_STATE` to replay on a reconnect.
//!
//! `DatabaseMetaData`: `GET_JDBC_META` answers every `DatabaseMetaRemote` code as
//! `DatabaseMetaServer.process` does, the scalar ones as a one-row `RESULT`, the rest from `jdbc::meta`.

pub mod tcp_server_thread;

use std::collections::HashMap;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::message::DbException;

/// `Constants.DEFAULT_TCP_PORT`.
pub const DEFAULT_TCP_PORT: u16 = 9092;

/// The options of `TcpServer.init(args)` this port reads.
#[derive(Clone, Debug, Default)]
pub struct TcpServerOptions {
    /// `-tcpPort`; 0 picks a free port.
    pub port: u16,
    /// `-baseDir`.
    pub base_dir: Option<String>,
    /// `-ifExists` (the default) / `-ifNotExists`: whether remote clients may only open existing databases.
    pub if_exists: bool,
    /// `-tcpAllowOthers`.
    pub allow_others: bool,
}

impl TcpServerOptions {
    /// `TcpServer.init(args)`: unknown options are an error, as `Tool.throwUnsupportedOption` makes them.
    pub fn parse(args: &[String]) -> Result<TcpServerOptions, String> {
        let mut o = TcpServerOptions { port: DEFAULT_TCP_PORT, if_exists: true, ..Default::default() };
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            match a {
                "-tcpPort" => {
                    i += 1;
                    o.port = args.get(i).and_then(|p| p.parse().ok()).ok_or_else(|| format!("bad port for {a}"))?;
                }
                "-baseDir" => {
                    i += 1;
                    o.base_dir = Some(args.get(i).cloned().ok_or_else(|| format!("missing value for {a}"))?);
                }
                "-ifExists" => o.if_exists = true,
                "-ifNotExists" => o.if_exists = false,
                "-tcpAllowOthers" => o.allow_others = true,
                "-tcpDaemon" | "-tcp" | "-trace" => {}
                _ => return Err(format!("Unsupported option {a}")),
            }
            i += 1;
        }
        Ok(o)
    }
}

/// The cancel flags of one connection's cached commands, and the client's session id (`SESSION_SET_ID`) that a
/// cancel request names.
#[derive(Default)]
pub(crate) struct CancelTargets {
    pub session_id: Option<String>,
    pub flags: HashMap<i32, Arc<AtomicBool>>,
}

pub(crate) type CancelRegistry = Arc<Mutex<HashMap<u64, CancelTargets>>>;

/// What a connection thread shares with the server.
#[derive(Clone)]
pub(crate) struct Shared {
    pub options: Arc<TcpServerOptions>,
    pub engine: Arc<tcp_server_thread::Engine>,
    pub cancel: CancelRegistry,
    pub next_connection: Arc<AtomicU64>,
    /// The listener thread's name, `H2 TCP Server (<getURL()>)`, which each connection thread's name extends.
    pub thread_name: Arc<str>,
}

impl Shared {
    /// `TcpServer.cancelStatement(sessionId, statementId)`.
    pub fn cancel_statement(&self, session_id: &str, statement_id: i32) {
        let reg = self.cancel.lock().unwrap_or_else(|e| e.into_inner());
        for t in reg.values() {
            if t.session_id.as_deref() == Some(session_id) {
                if let Some(f) = t.flags.get(&statement_id) {
                    f.store(true, Ordering::SeqCst);
                }
            }
        }
    }
}

/// A running TCP server: its listening port. Dropping it does not stop it (the binary runs until killed).
pub struct TcpServer {
    pub port: u16,
    pub allow_others: bool,
    listener: TcpListener,
    shared: Shared,
}

impl TcpServer {
    /// `TcpServer.start()`: binds the port and starts the background writer thread.
    pub fn start(options: TcpServerOptions) -> Result<TcpServer, DbException> {
        raise_open_files_limit();
        let host = if options.allow_others { "0.0.0.0" } else { "127.0.0.1" };
        let listener = TcpListener::bind((host, options.port)).map_err(|e| {
            DbException::get(crate::message::EXCEPTION_OPENING_PORT_2, &[&options.port.to_string(), &e.to_string()])
        })?;
        let port = listener.local_addr().map_err(tcp_server_thread::io_db)?.port();
        // initManagementDb: the management database's system and LOB sessions and its connection
        crate::engine::session::take_serial_ids(3);
        // TcpServer.nextThreadId: thread-0 is the connection Server.start's isRunning check makes
        let next_connection = Arc::new(AtomicU64::new(1));
        let engine = tcp_server_thread::Engine::start(Arc::as_ptr(&next_connection) as usize)
            .map_err(tcp_server_thread::io_db)?;
        let allow_others = options.allow_others;
        let shared = Shared {
            options: Arc::new(options),
            engine,
            cancel: Arc::new(Mutex::new(HashMap::new())),
            next_connection,
            // Server.start: service.getName() + " (" + getURL() + ")"; NetUtils.getLocalAddress() is the host's
            // address, which this port does not look up (it is "localhost" where the host name resolves to 127.0.0.1)
            thread_name: format!("H2 TCP Server (tcp://localhost:{port})").into(),
        };
        Ok(TcpServer { port, allow_others, listener, shared })
    }

    /// `Server.getStatus()`.
    pub fn status(&self) -> String {
        let host = if self.allow_others { "0.0.0.0" } else { "127.0.0.1" };
        let mut s = format!("TCP server running at tcp://{host}:{}", self.port);
        if !self.allow_others {
            s.push_str(" (only local connections)");
        }
        s
    }

    /// `TcpServer.listen()`: one thread per connection, until the listener fails.
    pub fn listen(&self) {
        for stream in self.listener.incoming() {
            let stream = match stream {
                Ok(s) => s,
                Err(e) => {
                    // an accept that fails for want of a resource (too many open files, no buffer space) leaves the
                    // connection in the backlog: looking again at once only spins
                    eprintln!("h2 tcp server: accept failed: {e}");
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
            };
            let shared = self.shared.clone();
            // int id = nextThreadId++, in accept order
            let connection = shared.next_connection.fetch_add(1, Ordering::SeqCst);
            // The connection's statements run on this thread. A Rust frame of the planner or of nested views is
            // much larger than a JVM frame (debug builds most of all): H2's TestView.testManyViews (30 nested
            // views) overflows the default 2 MiB. Reserved, not committed, memory.
            //
            // A thread that cannot be created (a loaded host, thousands of connections open: `EAGAIN`) does not drop
            // the connection, which the client would see reset in the middle of its handshake: the listener waits
            // for resources and tries again, each attempt with a duplicate of the socket (a failed attempt drops
            // its closure unrun, and with it its duplicate).
            let mut attempt = 0;
            loop {
                let Ok(own) = stream.try_clone() else {
                    eprintln!("h2 tcp server: cannot duplicate a connection, dropped");
                    break;
                };
                let shared = shared.clone();
                let spawned = std::thread::Builder::new()
                    .name("h2 tcp connection".into())
                    .stack_size(256 << 20)
                    .spawn(move || tcp_server_thread::run(own, shared, connection));
                match spawned {
                    Ok(_) => break,
                    Err(e) if attempt < 500 => {
                        attempt += 1;
                        if attempt == 1 {
                            eprintln!("h2 tcp server: cannot start a connection thread, retrying: {e}");
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(e) => {
                        eprintln!("h2 tcp server: cannot start a connection thread, connection dropped: {e}");
                        break;
                    }
                }
            }
        }
    }

    /// Starts [`TcpServer::listen`] on its own thread.
    pub fn listen_in_background(self) {
        std::thread::spawn(move || self.listen());
    }
}

/// The JVM raises its soft limit of open files to the hard one at start (`-XX:+MaxFDLimit`), so H2's server holds as
/// many connections as the host allows; a Rust process keeps the soft limit it was started with (256 on macOS, 1024 in
/// many containers), where the thousandth connection's accept fails (`TestAnalyzeTableTx` opens 10 000).
fn raise_open_files_limit() {
    // SAFETY: getrlimit / setrlimit on a local struct
    unsafe {
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return;
        }
        // macOS refuses RLIM_INFINITY and anything above `kern.maxfilesperproc`: try the hard limit, then smaller
        for wanted in [limit.rlim_max, 1 << 20, 1 << 16, 10240] {
            let wanted = wanted.min(limit.rlim_max);
            if wanted <= limit.rlim_cur {
                return;
            }
            let raised = libc::rlimit { rlim_cur: wanted, rlim_max: limit.rlim_max };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &raised) == 0 {
                return;
            }
        }
    }
}

/// `TcpServer.allow(socket)`: only local connections unless `-tcpAllowOthers`.
pub(crate) fn allow(stream: &TcpStream, allow_others: bool) -> bool {
    allow_others || stream.peer_addr().map(|a| a.ip().is_loopback()).unwrap_or(false)
}

/// `FileUtils.toRealPath`: the absolute path with `.` and `..` resolved and the existing part's symbolic links
/// followed (`Path.toRealPath` of the deepest existing ancestor, the rest appended).
pub fn to_real_path(name: &str) -> String {
    let p = PathBuf::from(name);
    let abs = if p.is_absolute() { p } else { std::env::current_dir().unwrap_or_default().join(p) };
    let mut parts: Vec<std::ffi::OsString> = Vec::new();
    for c in abs.components() {
        match c {
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::Normal(n) => parts.push(n.to_os_string()),
            _ => {}
        }
    }
    // the deepest existing ancestor, canonicalized
    for keep in (0..=parts.len()).rev() {
        let mut base = PathBuf::from("/");
        for x in &parts[..keep] {
            base.push(x);
        }
        if let Ok(real) = std::fs::canonicalize(&base) {
            let mut out = real;
            for x in &parts[keep..] {
                out.push(x);
            }
            return out.to_string_lossy().into_owned();
        }
    }
    abs.to_string_lossy().into_owned()
}
