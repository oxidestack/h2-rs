//! A store with a background writer: `MVStore` as H2 runs it by default, with `autoCommitDelay` > 0.
//!
//! H2's `MVStore` owns a daemon thread ("MVStore background writer") that wakes up every `max(10, delay / 3)` ms
//! and runs `FileStore.writeInBackground`: commit what is older than the delay, then `doHousekeeping`. [`MvStore`]
//! takes `&mut self` everywhere, so a thread cannot share it as it is; [`SharedMvStore`] puts it behind a mutex and
//! runs the thread, and [`lock`](SharedMvStore::lock) gives the store to the caller for as long as it holds the guard.
//! The writer takes the lock with `try_lock`, as `MVStore.tryCommit` does: a tick that finds the store busy is
//! skipped.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use super::error::{MvStoreError, Result};
use super::store::{MvStore, StoreConfig};

struct Shared {
    store: Mutex<MvStore>,
    /// The generation of the running writer: a thread whose own generation differs stops (`isBackgroundThread`).
    generation: AtomicU64,
    wake: (Mutex<()>, Condvar),
    handler: Option<super::store::BackgroundExceptionHandler>,
}

/// An [`MvStore`] shared with its background writer thread.
pub struct SharedMvStore {
    shared: Arc<Shared>,
    writer: Mutex<Option<JoinHandle<()>>>,
}

impl SharedMvStore {
    /// `new MVStore.Builder().fileName(path)...open()` with the background writer `autoCommitDelay` asks for.
    pub fn open_with(path: impl AsRef<Path>, config: StoreConfig) -> Result<Self> {
        Ok(Self::wrap(MvStore::open_with(path, config)?))
    }

    /// The same with an encrypted file (see [`MvStore::open_encrypted`]).
    pub fn open_encrypted(path: impl AsRef<Path>, config: StoreConfig, password: &mut [u16]) -> Result<Self> {
        Ok(Self::wrap(MvStore::open_encrypted(path, config, password)?))
    }

    /// Hands an open store to a background writer, started when the store's `autoCommitDelay` is above 0.
    pub fn wrap(store: MvStore) -> Self {
        let delay = store.auto_commit_delay();
        let handler = store.config_background_exception_handler();
        let s = SharedMvStore {
            shared: Arc::new(Shared {
                store: Mutex::new(store),
                generation: AtomicU64::new(0),
                wake: (Mutex::new(()), Condvar::new()),
                handler,
            }),
            writer: Mutex::new(None),
        };
        if delay > 0 && !s.lock().is_read_only() {
            s.start_writer(delay);
        }
        s
    }

    /// The store, for as long as the guard lives. A poisoned lock (a panic in another holder) is taken over.
    pub fn lock(&self) -> MutexGuard<'_, MvStore> {
        self.shared.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `MVStore.setAutoCommitDelay`: sets the delay and restarts the writer (stopped for `millis` <= 0, and for a
    /// read-only store).
    pub fn set_auto_commit_delay(&self, millis: i32) {
        let (changed, read_only) = {
            let mut store = self.lock();
            let changed = store.auto_commit_delay() != millis;
            store.set_auto_commit_delay_value(millis);
            (changed, store.is_read_only())
        };
        if changed && !read_only {
            self.stop_writer(millis >= 0);
            if millis > 0 && !self.lock().is_closed() {
                self.start_writer(millis);
            }
        }
    }

    fn start_writer(&self, delay: i32) {
        let generation = self.shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let sleep = Duration::from_millis(std::cmp::max(10, delay / 3) as u64);
        let shared = self.shared.clone();
        let handle = std::thread::Builder::new()
            .name("MVStore background writer".into())
            .spawn(move || Self::run(shared, generation, sleep))
            .expect("spawn the background writer");
        *self.writer.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
    }

    /// `BackgroundWriterThread.run`.
    fn run(shared: Arc<Shared>, generation: u64, sleep: Duration) {
        loop {
            {
                let (lock, cv) = &shared.wake;
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                if shared.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                let _ = cv.wait_timeout(guard, sleep);
            }
            if shared.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            let result = match shared.store.try_lock() {
                Ok(mut store) => store.write_in_background(),
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().write_in_background(),
                Err(std::sync::TryLockError::WouldBlock) => Ok(()),
            };
            if let Err(e) = result {
                Self::handle_exception(&shared, e);
                // without a handler the exception ends the thread, as an uncaught one ends H2's
                if shared.handler.is_none() {
                    return;
                }
            }
        }
    }

    /// `MVStore.handleException`.
    fn handle_exception(shared: &Shared, e: MvStoreError) {
        match &shared.handler {
            Some(h) => (h.0)(&e),
            None => eprintln!("MVStore background writer: {e}"),
        }
    }

    /// `FileStore.stopBackgroundThread`.
    fn stop_writer(&self, wait: bool) {
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        {
            let (lock, cv) = &self.shared.wake;
            let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
            cv.notify_all();
        }
        let handle = self.writer.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = handle {
            if wait && h.thread().id() != std::thread::current().id() {
                let _ = h.join();
            }
        }
    }

    /// Stops the writer (waiting for it) and takes the store back.
    fn into_store(self) -> MvStore {
        let shared = self.shared.clone();
        drop(self); // Drop stops and joins the writer
        let shared = Arc::try_unwrap(shared).unwrap_or_else(|_| unreachable!("the writer thread has ended"));
        shared.store.into_inner().unwrap_or_else(|e| e.into_inner())
    }

    /// `MVStore.close()`: stops the writer, commits and releases the file.
    pub fn close(self) -> Result<()> {
        self.into_store().close()
    }

    /// `MVStore.close()` called while other threads hold the store (as H2's tests do): stops the writer, commits and
    /// releases the file, under the lock, so a thread that calls the store afterwards gets `ERROR_CLOSED`.
    pub fn close_shared(&self) -> Result<()> {
        self.stop_writer(true);
        self.lock().close_in_place()
    }

    /// `MVStore.closeImmediately()`.
    pub fn close_immediately(self) {
        self.into_store().close_immediately()
    }
}

impl Drop for SharedMvStore {
    fn drop(&mut self) {
        // like a store dropped without close(): the writer stops, nothing is written
        self.stop_writer(true);
    }
}
