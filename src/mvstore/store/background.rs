//! What H2's `MVStore` and `FileStore` do between explicit commits: counting unsaved memory and committing when
//! it passes `autoCommitBufferSize` (`registerUnsavedMemory`, `beforeWrite`), the work one tick of the background
//! writer does (`writeInBackground`, `RandomAccessStore.doHousekeeping`), volatile maps, and closing the file store
//! under a running store. The thread that ticks lives in [`SharedMvStore`](crate::mvstore::shared::SharedMvStore).

use super::*;

impl MvStore {
    /// `MVStore.getUnsavedMemory`: the estimated memory of the pages changed since the last commit. The estimate
    /// is this port's (see `estimate_memory`), not H2's `Page.getMemory`, so the number differs from H2's.
    pub fn unsaved_memory(&self) -> i64 {
        self.unsaved_memory
    }

    /// `MVStore.getAutoCommitMemory`.
    pub fn auto_commit_memory(&self) -> i64 {
        self.auto_commit_memory
    }

    /// `MVStore.getAutoCommitDelay`: 0 for a store without a file.
    pub fn auto_commit_delay(&self) -> i32 {
        self.auto_commit_delay
    }

    /// `MVStore.setAutoCommitDelay` as far as it is a setting: the delay a background writer waits before it
    /// commits. A [`SharedMvStore`](crate::mvstore::shared::SharedMvStore) starts or stops its thread on it.
    pub fn set_auto_commit_delay_value(&mut self, millis: i32) {
        if self.file.is_file() {
            self.auto_commit_delay = millis;
        }
    }

    /// `backgroundExceptionHandler` of the store's settings.
    pub fn config_background_exception_handler(&self) -> Option<BackgroundExceptionHandler> {
        self.config.background_exception_handler.clone()
    }

    /// `MVMap.setVolatile`: changes to the map are never written to the file.
    pub fn set_volatile(&mut self, map: MapId, volatile: bool) -> Result<()> {
        self.state(map)?;
        self.maps.get_mut(&map.0).expect("state exists").volatile = volatile;
        Ok(())
    }

    /// `MVMap.isVolatile`.
    pub fn is_volatile(&self, map: MapId) -> Result<bool> {
        Ok(self.state(map)?.volatile)
    }

    /// `getFileStore().close()`: closes the file under the store, which stays open but cannot reach its file.
    /// Writing then fails with `ERROR_CLOSED`; the file is released.
    pub fn close_file_store(&mut self) {
        self.file_closed = true;
        match &self.file {
            Backing::File(f) => unlock_in_process(f),
            Backing::Encrypted(f) => unlock_in_process(f.base()),
            Backing::Memory(_) => {}
            #[cfg(feature = "fault-injection")]
            Backing::Custom(_) => {}
        }
    }

    /// `MVStore.needStore` (`RandomAccessStore.shouldSaveNow`).
    fn need_store(&self) -> bool {
        self.auto_commit_memory > 0 && self.unsaved_memory > self.auto_commit_memory
    }

    /// `MVStore.registerUnsavedMemory` for what the last write added (`mem_delta`); a volatile map's is dropped.
    pub(super) fn register_unsaved_memory(&mut self, volatile: bool) {
        let delta = std::mem::take(&mut self.mem_delta);
        if !self.file.is_file() || volatile {
            return;
        }
        self.unsaved_memory = (self.unsaved_memory + delta).max(0);
        if self.need_store() {
            self.save_needed = true;
        }
    }

    /// `MVStore.beforeWrite`: commits first when the unsaved memory passed the limit.
    pub(super) fn before_write(&mut self) -> Result<()> {
        if self.save_needed && !self.closed && self.file.is_file() {
            self.save_needed = false;
            if self.need_store() {
                self.commit()?;
            }
        }
        Ok(())
    }

    /// `FileStore.writeInBackground`: one tick of the background writer. Commits when changes are older than the
    /// auto-commit delay, then does the housekeeping.
    pub fn write_in_background(&mut self) -> Result<()> {
        if !self.closed && !self.config.read_only && !self.file_closed_or_memory() {
            // could also commit when there are many unsaved pages, but according to a test it doesn't really help
            let time = self.time_since_creation();
            if time > self.last_commit_time + self.auto_commit_delay as i64 {
                self.commit()?;
            }
            self.do_housekeeping()?;
            // less than 10 I/O operations will still count as "idle"
            self.auto_compact_last_file_op_count = self.io_counters.write_count() + self.io_counters.read_count() + 10;
        }
        Ok(())
    }

    fn file_closed_or_memory(&self) -> bool {
        !self.file.is_file()
    }

    /// `FileStore.isIdle`.
    fn is_idle(&self) -> bool {
        self.auto_compact_last_file_op_count >= self.io_counters.write_count() + self.io_counters.read_count()
    }

    /// `RandomAccessStore.doHousekeeping`: moves chunks and rewrites the live pages of sparse chunks, a bounded
    /// amount per tick, more when the store is idle.
    fn do_housekeeping(&mut self) -> Result<()> {
        let idle = self.is_idle();
        let rewritable_chunks_fill_rate = self.chunks_fill_rate(false);
        if idle && self.stop_idle_housekeeping {
            return Ok(());
        }
        let auto_commit_memory = self.auto_commit_memory;
        let auto_compact = self.config.auto_compact_fill_rate;
        let file_fill_rate = self.get_fill_rate();
        let chunks_total_size = self.size() * file_fill_rate as i64 / 100;
        if self.free_space.is_fragmented() && file_fill_rate < auto_compact {
            let mut move_size = 2 * auto_commit_memory;
            if idle {
                move_size *= 4;
            }
            self.compact_move_chunks(101, move_size)?;
        }

        let chunks_fill_rate = self.get_chunks_fill_rate();
        let adjusted_up_fill_rate = 50 + rewritable_chunks_fill_rate / 2;
        let fill_rate_to_compare = if idle { rewritable_chunks_fill_rate } else { adjusted_up_fill_rate };
        if fill_rate_to_compare < self.target_fill_rate(idle) {
            let target_fill_rate = if idle { adjusted_up_fill_rate } else { rewritable_chunks_fill_rate };
            let mut write_limit = auto_commit_memory;
            if !idle {
                write_limit /= 4;
            }
            if self.rewrite_chunks(write_limit, target_fill_rate)? {
                self.drop_unused_chunks()?;
            }
        }
        self.stop_idle_housekeeping = false;
        if idle {
            let current_chunks_fill_rate = self.get_chunks_fill_rate();
            let current_total_chunks_size = self.size() * self.get_fill_rate() as i64 / 100;
            self.stop_idle_housekeeping = current_total_chunks_size > chunks_total_size
                || current_total_chunks_size == chunks_total_size && current_chunks_fill_rate <= chunks_fill_rate;
        }
        Ok(())
    }

    /// `RandomAccessStore.getTargetFillRate`.
    fn target_fill_rate(&self, idle: bool) -> i32 {
        let mut rate = self.config.auto_compact_fill_rate;
        // use a lower fill rate if there were any file operations since the last time
        if !idle {
            rate = rate * rate / 100;
        }
        rate
    }
}
