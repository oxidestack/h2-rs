//! Statement cancellation: `Command.cancel()` (a flag another thread sets, here the TCP server's cancel request)
//! and the session's query timeout (`SessionLocal.cancelAtNs`), checked as `Prepared.setCurrentRowNumber` checks
//! them, every 128 rows. `SessionLocal.checkCanceled()` throttles the session first (`SET THROTTLE`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use crate::engine::database::Database;
use crate::engine::shared::{self, DatabaseCell};
use crate::message::{self, DbException};

#[derive(Clone, Default)]
struct Current {
    /// `Command.cancel`: set by a cancel request, cleared when it is thrown.
    flag: Option<Arc<AtomicBool>>,
    /// `SessionLocal.cancelAtNs`.
    cancel_at: Option<Instant>,
    /// `Prepared.rowScanCount`.
    row_scan_count: u64,
    /// The session's throttle.
    throttle: Option<Rc<Throttle>>,
}

/// `Constants.THROTTLE_DELAY`: a throttled session sleeps at most once per this many milliseconds.
const THROTTLE_DELAY: Duration = Duration::from_millis(50);

/// `SessionLocal.throttleMs` and `lastThrottleNs` (`SET THROTTLE`).
#[derive(Debug, Default)]
pub struct Throttle {
    ms: Cell<i32>,
    /// The end of the last sleep.
    last: Cell<Option<Instant>>,
}

impl Throttle {
    /// `SessionLocal.setThrottle(throttle)`.
    pub fn set(&self, ms: i32) {
        self.ms.set(ms);
    }

    /// `SessionLocal.throttle()`: a throttled session sleeps `throttleMs`, unless its last sleep ended less than
    /// `THROTTLE_DELAY` ago.
    pub fn throttle(&self) {
        if let Some(pause) = self.pause() {
            clock::sleep(pause);
        }
    }

    /// The sleep [`Throttle::throttle`] takes now, if any, counted as taken.
    pub fn pause(&self) -> Option<Duration> {
        let ms = self.ms.get();
        if ms == 0 {
            return None;
        }
        let now = clock::now();
        if self.last.get().is_some_and(|last| now < last + THROTTLE_DELAY) {
            return None;
        }
        let pause = Duration::from_millis(ms as u64);
        self.last.set(Some(now + pause));
        Some(pause)
    }
}

/// The throttle's clock: the real one, except that a unit test of this thread can install a virtual one
/// ([`tests::TestClock`]) so that what it asserts does not depend on how long the host takes.
mod clock {
    #[cfg(not(test))]
    use std::time::{Duration, Instant};

    #[cfg(not(test))]
    pub fn now() -> Instant {
        Instant::now()
    }

    #[cfg(not(test))]
    pub fn sleep(d: Duration) {
        std::thread::sleep(d);
    }

    #[cfg(test)]
    pub(super) use super::tests::{virtual_now as now, virtual_sleep as sleep};
}

thread_local! {
    static CURRENT: RefCell<Current> = RefCell::new(Current::default());
    /// The flag the next command of this thread runs under (the server sets it per executed command).
    static NEXT_FLAG: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Runs `f` with `flag` as the cancel flag of the commands it executes (`Command.cancel()` of the server's
/// cached command).
pub fn with_cancel_flag<T>(flag: Arc<AtomicBool>, f: impl FnOnce() -> T) -> T {
    let old = NEXT_FLAG.with(|n| n.replace(Some(flag)));
    let r = f();
    NEXT_FLAG.with(|n| *n.borrow_mut() = old);
    r
}

/// What another session needs of a TCP session to `CANCEL_SESSION` / `ABORT_SESSION` it (`SessionLocal.getCurrentCommand`
/// and `close()` are what H2's `SessionControlFunction` reaches through the database's session list from any
/// thread). The TCP server runs the statements of its sessions one at a time (its engine lock), so it cannot run a
/// call while another session's statement runs; the facts the call needs live here, readable from any thread.
pub struct Control {
    /// The TCP server (its `next_connection` counter's address) and the connection number.
    pub server: usize,
    pub connection: u64,
    /// The database's name and the session's id in it.
    pub db: String,
    pub id: i32,
    /// The database, which closes the session of a deferred abort ([`Control::abort_later`]).
    pub database: Weak<DatabaseCell>,
    admin: AtomicBool,
    /// `SessionLocal.getAutoCommit()` after the session's last operation (an update answered off the engine
    /// reports it).
    auto_commit: AtomicBool,
    /// The cancel flag of the command the session runs or waits in (`SessionLocal.getCurrentCommand().cancel()`).
    current: Mutex<Option<Arc<AtomicBool>>>,
    /// `ABORT_SESSION` was called: the running command ends with `DATABASE_IS_CLOSED` and the session is closed.
    aborted: AtomicBool,
    /// An operation of the session runs (perhaps waiting at a checkpoint while others run as its guests).
    running: AtomicBool,
}

static CONTROLS: Mutex<Vec<Arc<Control>>> = Mutex::new(Vec::new());
/// How many operations run (an operation holding the TCP server's engine, and its guests at a checkpoint).
static BUSY: AtomicUsize = AtomicUsize::new(0);
/// An `ABORT_SESSION` was called while the engine was busy: the session is closed when it is free.
static PENDING_ABORT: AtomicBool = AtomicBool::new(false);

impl Control {
    pub fn new(server: usize, connection: u64, database: &Arc<DatabaseCell>, db: String, id: i32) -> Arc<Control> {
        let c = Arc::new(Control {
            server,
            connection,
            db,
            id,
            database: Arc::downgrade(database),
            admin: AtomicBool::new(false),
            auto_commit: AtomicBool::new(true),
            current: Mutex::new(None),
            aborted: AtomicBool::new(false),
            running: AtomicBool::new(false),
        });
        CONTROLS.lock().unwrap_or_else(|e| e.into_inner()).push(c.clone());
        c
    }

    /// Forgets the session (its connection ended).
    pub fn unregister(self: &Arc<Control>) {
        CONTROLS.lock().unwrap_or_else(|e| e.into_inner()).retain(|c| !Arc::ptr_eq(c, self));
    }

    pub fn find_own(server: usize, connection: u64) -> Option<Arc<Control>> {
        let all = CONTROLS.lock().unwrap_or_else(|e| e.into_inner());
        all.iter().find(|c| c.server == server && c.connection == connection).cloned()
    }

    /// The session `id` of database `db`, unless it was aborted.
    pub fn find(db: &str, id: i32) -> Option<Arc<Control>> {
        let all = CONTROLS.lock().unwrap_or_else(|e| e.into_inner());
        all.iter().find(|c| c.db == db && c.id == id && !c.is_aborted()).cloned()
    }

    /// The aborted sessions of the server `server`.
    pub fn aborted(server: usize) -> Vec<Arc<Control>> {
        let all = CONTROLS.lock().unwrap_or_else(|e| e.into_inner());
        all.iter().filter(|c| c.server == server && c.is_aborted()).cloned().collect()
    }

    pub fn set_admin(&self, admin: bool) {
        self.admin.store(admin, Ordering::SeqCst);
    }

    pub fn is_admin(&self) -> bool {
        self.admin.load(Ordering::SeqCst)
    }

    pub fn set_auto_commit(&self, auto_commit: bool) {
        self.auto_commit.store(auto_commit, Ordering::SeqCst);
    }

    pub fn auto_commit(&self) -> bool {
        self.auto_commit.load(Ordering::SeqCst)
    }

    /// The session starts a command (or waits for a lock in one) whose cancel flag is `flag`.
    pub fn set_current(&self, flag: Arc<AtomicBool>) {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(flag);
    }

    pub fn clear_current(&self) {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// `Command.cancel()` of the current command; whether there is one.
    pub fn cancel_current(&self) -> bool {
        match &*self.current.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    pub fn set_running(&self, running: bool) {
        self.running.store(running, Ordering::SeqCst);
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    /// `ABORT_SESSION` from a thread that cannot close the session itself: the engine does it when it is
    /// free ([`take_pending_abort`]).
    pub fn abort_later(&self) {
        self.aborted.store(true, Ordering::SeqCst);
        PENDING_ABORT.store(true, Ordering::SeqCst);
    }

    /// `ABORT_SESSION` run by the engine, which closes the session at once.
    pub fn mark_aborted(&self) {
        self.aborted.store(true, Ordering::SeqCst);
    }
}

/// An operation starts or ends.
pub fn set_busy(busy: bool) {
    if busy {
        BUSY.fetch_add(1, Ordering::SeqCst);
    } else {
        BUSY.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn engine_busy() -> bool {
    BUSY.load(Ordering::SeqCst) > 0
}

/// An `ABORT_SESSION` is still waiting for the engine (a session it named was running).
pub fn rearm_pending_abort() {
    PENDING_ABORT.store(true, Ordering::SeqCst);
}

/// Whether an `ABORT_SESSION` is waiting for the engine (cleared by the call).
pub fn take_pending_abort() -> bool {
    PENDING_ABORT.swap(false, Ordering::SeqCst)
}

thread_local! {
    /// The session whose operation this thread runs.
    static OPERATION_OF: RefCell<Option<Arc<Control>>> = const { RefCell::new(None) };
}

/// Runs `f` as an operation of the session `control`: a cancelled command of an aborted session ends with
/// `DATABASE_IS_CLOSED`.
pub fn with_control<T>(control: Option<Arc<Control>>, f: impl FnOnce() -> T) -> T {
    let old = OPERATION_OF.with(|c| c.replace(control));
    let r = f();
    OPERATION_OF.with(|c| *c.borrow_mut() = old);
    r
}

/// `SessionLocal.setCurrentCommand(command)`: a command starts under the session's query timeout (milliseconds,
/// 0 for none). The returned guard restores the outer command's state (a nested command shares the outer one's
/// deadline when it has none of its own). `throttle` is the session's.
pub fn start_command(query_timeout_ms: i32, throttle: &Rc<Throttle>) -> Guard {
    let flag = NEXT_FLAG.with(|n| n.borrow().clone());
    let old = CURRENT.with(|c| {
        let old = c.borrow().clone();
        let cancel_at = if query_timeout_ms > 0 {
            Some(Instant::now() + Duration::from_millis(query_timeout_ms as u64))
        } else {
            old.cancel_at
        };
        *c.borrow_mut() =
            Current { flag: flag.or(old.flag.clone()), cancel_at, row_scan_count: 0, throttle: Some(throttle.clone()) };
        old
    });
    Guard(Some(old))
}

pub struct Guard(Option<Current>);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(old) = self.0.take() {
            CURRENT.with(|c| *c.borrow_mut() = old);
        }
    }
}

/// `Prepared.setCurrentRowNumber`: every 128th row checks for cancellation. The statement's database `db` is offered
/// to the other sessions' waiting operations there, for as long as the throttle sleeps at least
/// ([`shared::offer`]): H2 runs them meanwhile on their own threads.
pub fn row_scanned(db: &mut Database) -> Result<(), DbException> {
    let check = CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        c.row_scan_count += 1;
        c.row_scan_count & 127 == 0
    });
    if !check {
        return Ok(());
    }
    let pause = CURRENT.with(|c| c.borrow().throttle.clone()).and_then(|t| t.pause());
    shared::offer(db, pause.unwrap_or_default());
    canceled()
}

/// `Prepared.checkCanceled`: `SessionLocal.checkCanceled()` (the throttle, the query timeout), then
/// `Command.checkCanceled()`.
pub fn check_canceled() -> Result<(), DbException> {
    if let Some(t) = CURRENT.with(|c| c.borrow().throttle.clone()) {
        t.throttle();
    }
    canceled()
}

/// The query timeout and `Command.checkCanceled()`.
fn canceled() -> Result<(), DbException> {
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(at) = c.cancel_at {
            if Instant::now() >= at {
                c.cancel_at = None;
                return Err(DbException::get(message::STATEMENT_WAS_CANCELED, &[]));
            }
        }
        if let Some(f) = &c.flag {
            if f.swap(false, Ordering::SeqCst) {
                // `ABORT_SESSION` cancels the command and closes the session, which the command then finds
                if OPERATION_OF.with(|o| o.borrow().as_ref().is_some_and(|c| c.is_aborted())) {
                    return Err(DbException::get(message::DATABASE_IS_CLOSED, &[]));
                }
                return Err(DbException::get(message::STATEMENT_WAS_CANCELED, &[]));
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        static VIRTUAL: RefCell<Option<Rc<TestClock>>> = const { RefCell::new(None) };
    }

    /// A virtual clock for this thread: `sleep` advances it and is recorded, wall time is not read. Installed by
    /// [`TestClock::install`], removed when the handle drops; with none installed the real clock runs.
    pub(super) struct TestClock {
        base: Instant,
        elapsed: Cell<Duration>,
        sleeps: RefCell<Vec<Duration>>,
    }

    pub(super) struct Installed(Rc<TestClock>);

    impl TestClock {
        pub(super) fn install() -> Installed {
            let c = Rc::new(TestClock { base: Instant::now(), elapsed: Cell::default(), sleeps: RefCell::default() });
            VIRTUAL.with(|v| *v.borrow_mut() = Some(c.clone()));
            Installed(c)
        }
    }

    impl Installed {
        pub(super) fn advance(&self, d: Duration) {
            self.0.elapsed.set(self.0.elapsed.get() + d);
        }

        pub(super) fn sleeps(&self) -> Vec<Duration> {
            self.0.sleeps.borrow().clone()
        }
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            VIRTUAL.with(|v| *v.borrow_mut() = None);
        }
    }

    pub(super) fn virtual_now() -> Instant {
        match VIRTUAL.with(|v| v.borrow().clone()) {
            Some(c) => c.base + c.elapsed.get(),
            None => Instant::now(),
        }
    }

    pub(super) fn virtual_sleep(d: Duration) {
        match VIRTUAL.with(|v| v.borrow().clone()) {
            Some(c) => {
                c.sleeps.borrow_mut().push(d);
                c.elapsed.set(c.elapsed.get() + d);
            }
            None => std::thread::sleep(d),
        }
    }

    #[test]
    fn a_set_flag_cancels_on_the_128th_row_once() {
        let flag = Arc::new(AtomicBool::new(false));
        let mut db = Database::create("mem:cancel", "jdbc:h2:mem:cancel", "SA", &[]).unwrap();
        let db = &mut db;
        with_cancel_flag(flag.clone(), || {
            let _g = start_command(0, &Rc::default());
            flag.store(true, Ordering::SeqCst);
            for _ in 0..127 {
                row_scanned(db).unwrap();
            }
            assert_eq!(row_scanned(db).unwrap_err().error_code, message::STATEMENT_WAS_CANCELED);
            for _ in 0..128 {
                row_scanned(db).unwrap();
            }
        });
    }

    #[test]
    fn the_query_timeout_cancels_after_its_deadline() {
        let _g = start_command(1, &Rc::default());
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(check_canceled().unwrap_err().error_code, message::STATEMENT_WAS_CANCELED);
        check_canceled().unwrap();
    }

    #[test]
    fn a_throttled_session_sleeps_at_most_once_per_throttle_delay() {
        // a virtual clock: `sleep` advances it and is recorded, wall time is never read
        let clock = TestClock::install();
        let t = Rc::new(Throttle::default());
        t.set(30);
        let _g = start_command(0, &t);
        check_canceled().unwrap();
        assert_eq!(clock.sleeps(), vec![Duration::from_millis(30)]);
        // within THROTTLE_DELAY of the end of the last sleep: no sleep
        check_canceled().unwrap();
        clock.advance(THROTTLE_DELAY - Duration::from_millis(1));
        check_canceled().unwrap();
        assert_eq!(clock.sleeps(), vec![Duration::from_millis(30)]);
        // THROTTLE_DELAY after the end of the last sleep: one more
        clock.advance(Duration::from_millis(1));
        check_canceled().unwrap();
        check_canceled().unwrap();
        assert_eq!(clock.sleeps(), vec![Duration::from_millis(30); 2]);
        // the throttle off: none
        t.set(0);
        clock.advance(THROTTLE_DELAY * 4);
        check_canceled().unwrap();
        assert_eq!(clock.sleeps().len(), 2);
    }
}
