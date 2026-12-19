//! A database that more than one thread reaches: H2's `Database` is one object every session's thread uses
//! (`Engine.DATABASES`). h2-rs's `Database` is plain data, mutated through `&mut`, so the cell behind
//! `SessionLocal.db` pairs it with a reentrant lock: a thread borrows it only while holding the lock, and inside that
//! thread the borrows are checked as a `RefCell` checks them. The embedded API reaches a database from one thread; the
//! TCP server's connection threads each run their own sessions' operations on it.
//!
//! A statement holds `&mut Database` from its start to its end. H2 lets other sessions' statements run meanwhile (a
//! thread per connection on one shared object); here a running statement lends its database at its checkpoints
//! (`Prepared.setCurrentRowNumber` every 128 rows, `SessionLocal.throttle()`, [`offer`]): the TCP server's
//! [`Lender`] runs the operations waiting for the engine on their own threads as guests of the database, while the
//! statement waits at the checkpoint, then lets it go on. The guest's borrows of that database reach the lent
//! `&mut Database` ([`as_guest`]) instead of the cell, whose lock the statement's thread holds.

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{ReentrantMutex, ReentrantMutexGuard};

use super::database::Database;

pub struct DatabaseCell {
    lock: ReentrantMutex<()>,
    cell: RefCell<Database>,
}

// SAFETY: `cell` is reached only through `DbRef` / `DbMut`, which hold `lock` for as long as they live, so one thread
// at a time touches the `RefCell` (its borrow flag included); the guards are not `Send`, so a borrow never leaves the
// thread that holds the lock. A guest's guards reach the database through the pointer its lender's thread handed over
// while that thread waits ([`as_guest`]), never through `cell`. `Database` itself is `Send`.
unsafe impl Sync for DatabaseCell {}

thread_local! {
    /// The database lent to this thread for the operation it runs as a guest ([`as_guest`]), and this thread's
    /// borrows of it as a `RefCell` counts them (above 0: read, -1: written).
    static LENT: Cell<(*mut Database, isize)> = const { Cell::new((std::ptr::null_mut(), 0)) };
    /// Who runs the waiting operations when this thread's statement offers its database ([`with_lender`]), and that
    /// database.
    static LENDER: RefCell<Option<(Arc<dyn Lender>, *mut Database)>> = const { RefCell::new(None) };
}

impl DatabaseCell {
    pub fn new(db: Database) -> Arc<DatabaseCell> {
        Arc::new(DatabaseCell { lock: ReentrantMutex::new(()), cell: RefCell::new(db) })
    }

    /// Whether this thread runs as a guest of this database.
    fn lent_here(&self) -> bool {
        LENT.with(|l| l.get().0 == self.cell.as_ptr())
    }

    /// The database, read; waits while another thread holds it. Panics when this thread holds it mutably.
    pub fn borrow(&self) -> DbRef<'_> {
        if self.lent_here() {
            return DbRef(RefInner::Lent(LentBorrow::read().expect("database already mutably borrowed")));
        }
        let lock = self.lock.lock();
        DbRef(RefInner::Own { r: self.cell.borrow(), _lock: lock })
    }

    /// The database, written; waits while another thread holds it. Panics when this thread holds it already.
    pub fn borrow_mut(&self) -> DbMut<'_> {
        if self.lent_here() {
            return DbMut(MutInner::Lent(LentBorrow::write().expect("database already borrowed")));
        }
        let lock = self.lock.lock();
        DbMut(MutInner::Own { r: self.cell.borrow_mut(), _lock: lock })
    }

    /// The database, written, unless a thread (this one included) holds it.
    pub fn try_borrow_mut(&self) -> Option<DbMut<'_>> {
        if self.lent_here() {
            return LentBorrow::write().map(|b| DbMut(MutInner::Lent(b)));
        }
        let lock = self.lock.try_lock()?;
        let r = self.cell.try_borrow_mut().ok()?;
        Some(DbMut(MutInner::Own { r, _lock: lock }))
    }

    /// The database's address, which a statement offering it at a checkpoint names.
    pub fn data_ptr(&self) -> *mut Database {
        self.cell.as_ptr()
    }
}

/// A guest's borrow of the lent database ([`LENT`]); released on drop.
struct LentBorrow<'a> {
    db: &'a mut Database,
    write: bool,
}

impl LentBorrow<'_> {
    fn take(write: bool) -> Option<LentBorrow<'static>> {
        LENT.with(|l| {
            let (p, n) = l.get();
            if p.is_null() || n < 0 || (write && n != 0) {
                return None;
            }
            l.set((p, if write { -1 } else { n + 1 }));
            // SAFETY: the lender's thread handed this pointer over from its `&mut Database` and waits until this
            // thread's operation, and so every guard of it, is over (`as_guest`); the count above keeps the borrows
            // of this thread apart as a `RefCell` would.
            Some(LentBorrow { db: unsafe { &mut *p }, write })
        })
    }

    fn read() -> Option<LentBorrow<'static>> {
        Self::take(false)
    }

    fn write() -> Option<LentBorrow<'static>> {
        Self::take(true)
    }
}

impl Drop for LentBorrow<'_> {
    fn drop(&mut self) {
        LENT.with(|l| {
            let (p, n) = l.get();
            l.set((p, if self.write { 0 } else { n - 1 }));
        });
    }
}

enum RefInner<'a> {
    Own { r: Ref<'a, Database>, _lock: ReentrantMutexGuard<'a, ()> },
    Lent(LentBorrow<'a>),
}

/// A read borrow of a [`DatabaseCell`]; the lock is released after the borrow (fields drop in order).
pub struct DbRef<'a>(RefInner<'a>);

impl Deref for DbRef<'_> {
    type Target = Database;
    fn deref(&self) -> &Database {
        match &self.0 {
            RefInner::Own { r, .. } => r,
            RefInner::Lent(b) => b.db,
        }
    }
}

enum MutInner<'a> {
    Own { r: RefMut<'a, Database>, _lock: ReentrantMutexGuard<'a, ()> },
    Lent(LentBorrow<'a>),
}

/// A write borrow of a [`DatabaseCell`].
pub struct DbMut<'a>(MutInner<'a>);

impl Deref for DbMut<'_> {
    type Target = Database;
    fn deref(&self) -> &Database {
        match &self.0 {
            MutInner::Own { r, .. } => r,
            MutInner::Lent(b) => b.db,
        }
    }
}

impl DerefMut for DbMut<'_> {
    fn deref_mut(&mut self) -> &mut Database {
        match &mut self.0 {
            MutInner::Own { r, .. } => r,
            MutInner::Lent(b) => b.db,
        }
    }
}

/// Runs the operations that wait for the engine while a statement waits at a checkpoint (the TCP server's engine).
pub trait Lender: Send + Sync {
    /// Lends `db`, the database of the statement this thread runs, to the operations waiting for the engine (each
    /// runs on its own thread through [`as_guest`]) for at least `pause` (a throttled statement's sleep), and
    /// returns when they are done.
    fn lend(&self, db: *mut Database, pause: Duration);
}

/// Runs `f`, an operation of this thread's session on `db`, so that its statements offer `db` to `lender` at their
/// checkpoints.
pub fn with_lender<T>(lender: Arc<dyn Lender>, db: &DatabaseCell, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<(Arc<dyn Lender>, *mut Database)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let old = self.0.take();
            LENDER.with(|l| *l.borrow_mut() = old);
        }
    }
    let old = LENDER.with(|l| l.borrow_mut().replace((lender, db.data_ptr())));
    let _restore = Restore(old);
    f()
}

/// Runs `f` as a guest of the database `db` points to: this thread's borrows of its cell reach `db`.
///
/// # Safety
/// `db` comes from the `&mut Database` of a statement whose thread waits, without touching it, until `f` returns.
pub unsafe fn as_guest<T>(db: *mut Database, f: impl FnOnce() -> T) -> T {
    struct Restore((*mut Database, isize));
    impl Drop for Restore {
        fn drop(&mut self) {
            LENT.with(|l| l.set(self.0));
        }
    }
    let old = LENT.with(|l| l.replace((db, 0)));
    let _restore = Restore(old);
    f()
}

/// A statement's checkpoint: `db` (the statement's database) is lent to the waiting operations when this thread runs
/// a TCP session's operation on it ([`with_lender`]), for at least `pause`; otherwise the thread sleeps `pause`.
pub fn offer(db: &mut Database, pause: Duration) {
    let ptr: *mut Database = db;
    let guest = LENT.with(|l| !l.get().0.is_null());
    let lender = if guest { None } else { LENDER.with(|l| l.borrow().clone()) };
    match lender {
        Some((lender, own)) if own == ptr => lender.lend(ptr, pause),
        _ => {
            if !pause.is_zero() {
                std::thread::sleep(pause);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send_sync<T: Send + Sync>() {}

    #[test]
    fn a_shared_database_is_send_and_sync() {
        send_sync::<Arc<DatabaseCell>>();
    }

    #[test]
    fn a_guest_borrows_the_lent_database_while_its_holder_waits() {
        let db = Database::create("mem:shared", "jdbc:h2:mem:shared", "SA", &[]).unwrap();
        let cell = DatabaseCell::new(db);
        let mut held = cell.borrow_mut();
        held.session_count = 7;
        // the cell's lock is this thread's: another thread that is no guest cannot have it
        let lent = &mut *held as *mut Database as usize;
        std::thread::scope(|s| {
            s.spawn(|| {
                assert!(cell.try_borrow_mut().is_none());
                // SAFETY: this thread's holder waits for the scope to end without touching the database
                unsafe {
                    as_guest(lent as *mut Database, || {
                        assert_eq!(cell.borrow().session_count, 7);
                        let r = cell.borrow();
                        assert!(cell.try_borrow_mut().is_none(), "read-borrowed");
                        drop(r);
                        cell.borrow_mut().session_count = 8;
                    })
                };
                assert!(cell.try_borrow_mut().is_none());
            });
        });
        assert_eq!(held.session_count, 8);
        drop(held);
        // without a lender, a checkpoint only sleeps
        offer(&mut cell.borrow_mut(), Duration::ZERO);
    }
}
