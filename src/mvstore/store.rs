//! `org.h2.mvstore.MVStore` with `FileStore`, `RandomAccessStore` and `SingleFileStore`: one `*.mv.db` file of
//! 4 KiB blocks. Blocks 0 and 1 hold the store header (twice); chunks follow, each a header line, pages, a
//! table of content and a footer line. The layout map (id 0) records chunk metadata and map roots, the meta map
//! (normally id 1) map names and configurations.
//!
//! Single-threaded: concurrent root updates are not ported. A store opened here commits when asked and when its
//! unsaved memory passes `autoCommitBufferSize`; the background writer (commit after `autoCommitDelay`,
//! housekeeping) is [`SharedMvStore`](super::shared::SharedMvStore)'s thread around it.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::encrypt::{self, EncryptedFile};
use super::chunk::{self, Chunk, FOOTER_LENGTH, MAX_HEADER_LENGTH};
use super::data_utils::{
    META_CHUNK, META_MAP, META_NAME, META_ROOT, MapValue, PAGE_LARGE, WriteBuffer, append_map_int, append_map_long,
    append_map_sorted, append_map_str, compose_page_pos, compose_toc_element, get_check_value, get_fletcher32,
    get_page_chunk_id, get_page_max_length, get_page_offset, is_leaf_position, parse_checksummed_map, parse_hex_int,
    parse_hex_long, parse_map, read_hex_int, read_hex_long, round_up_int,
};
use super::error::*;
use super::free_space::FreeSpaceBitSet;
use super::page::{ChildRef, Compressors, Page, PageKind};
use super::rtree::SpatialKey;
use super::types::{DataType, Datum, JavaObject};
use crate::mv_error;
use crate::util::jstring;
use crate::value::Value;

mod background;
mod compact;
mod rtree_ops;

pub use rtree_ops::{RTreeCursor, RTreeFilter};

/// `FileStore.BLOCK_SIZE`.
pub const BLOCK_SIZE: i64 = 4 * 1024;
/// `FileStore.META_ID_KEY`.
pub const META_ID_KEY: &str = "meta.id";
/// `MVStore.INITIAL_VERSION`.
pub const INITIAL_VERSION: i64 = -1;
const FORMAT_WRITE_MIN: i64 = 3;
const FORMAT_WRITE_MAX: i64 = 3;
const FORMAT_READ_MIN: i64 = 3;
const FORMAT_READ_MAX: i64 = 3;

const HDR_H: &str = "H";
const HDR_BLOCK_SIZE: &str = "blockSize";
const HDR_FORMAT: &str = "format";
const HDR_CREATED: &str = "created";
const HDR_FORMAT_READ: &str = "formatRead";
const HDR_CHUNK: &str = "chunk";
const HDR_BLOCK: &str = "block";
const HDR_VERSION: &str = "version";
const HDR_CLEAN: &str = "clean";
const HDR_FLETCHER: &str = "fletcher";

/// Options of `MVStore.Builder` that matter for the file.
#[derive(Clone, Debug)]
pub struct StoreConfig {
    pub read_only: bool,
    /// `compress`: 0 none, 1 LZF, 2 Deflate.
    pub compression_level: i32,
    /// `keysPerPage` (48).
    pub keys_per_page: usize,
    /// `pageSplitSize`. Kept for callers that set it (H2's tests and its SQL `Store` do), but H2 2.3.230 reads it
    /// nowhere: a page splits above `keysPerPage` keys or above `FileStore.maxPageSize` (16 KiB of estimated memory;
    /// no limit without a file), so that is what this store does, whatever the value.
    pub page_split_size: usize,
    /// `FileStore.retentionTime` in milliseconds (45000).
    pub retention_time: i64,
    /// `MVStore.versionsToKeep` (5; the SQL `Store` sets 0).
    pub versions_to_keep: i64,
    /// `recoveryMode`.
    pub recovery_mode: bool,
    /// `autoCompactFillRate` (90): `compactFile` rewrites chunks while the chunks' fill rate is below it.
    pub auto_compact_fill_rate: i32,
    /// `autoCommitBufferSize` in KiB: the unsaved memory (`MVStore.getUnsavedMemory`) above which a write commits
    /// first, as 1024 times this many bytes; 0 switches that off. `None` is H2's default, 19 MiB of pages
    /// (about 1 MiB on disk).
    pub auto_commit_buffer_size: Option<i32>,
    /// `autoCommitDelay` in milliseconds (1000): a [`SharedMvStore`](super::shared::SharedMvStore)'s background
    /// writer commits changes older than this; 0 (`autoCommitDisabled()`) or less leaves committing to the caller.
    /// A plain `MvStore` has no background writer, whatever the value.
    pub auto_commit_delay: i32,
    /// `backgroundExceptionHandler`: told about an error the background writer meets.
    pub background_exception_handler: Option<BackgroundExceptionHandler>,
}

/// `Thread.UncaughtExceptionHandler` of `MVStore.Builder.backgroundExceptionHandler`.
#[derive(Clone)]
pub struct BackgroundExceptionHandler(pub Arc<dyn Fn(&MvStoreError) + Send + Sync>);

impl BackgroundExceptionHandler {
    pub fn new(f: impl Fn(&MvStoreError) + Send + Sync + 'static) -> Self {
        BackgroundExceptionHandler(Arc::new(f))
    }
}

impl std::fmt::Debug for BackgroundExceptionHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BackgroundExceptionHandler")
    }
}

impl Default for StoreConfig {
    fn default() -> Self {
        StoreConfig {
            read_only: false,
            compression_level: 0,
            keys_per_page: 48,
            page_split_size: 16 * 1024,
            retention_time: 45_000,
            versions_to_keep: 5,
            recovery_mode: false,
            auto_compact_fill_rate: 90,
            auto_commit_buffer_size: None,
            auto_commit_delay: 1000,
            background_exception_handler: None,
        }
    }
}

/// A map known to the store: its identity, types and current root.
#[derive(Clone, Debug)]
struct MapState {
    id: i32,
    key_type: DataType,
    value_type: DataType,
    root: Arc<Page>,
    create_version: i64,
    /// Changed since the last commit.
    changed: bool,
    /// `RootReference.version` of the head: the version the map is written in.
    version: i64,
    /// `RootReference.previous`: the roots of older versions, newest first. A root labelled `v` is the last root
    /// the map had in version `v`, so the first root of version `v + 1`.
    previous: Vec<(Arc<Page>, i64)>,
    /// `MVMap.isVolatile`: the map is never written to the file and its pages are not counted as unsaved memory.
    volatile: bool,
    /// `MVMap.avgKeySize` / `avgValSize`: the `MemoryEstimator` statistics of keys and values.
    avg_key: u64,
    avg_val: u64,
    /// `MVRTreeMap.quadraticSplit`: not stored in the file.
    quadratic_split: bool,
}

impl MapState {
    /// A map whose head root is `root`, written in `version` (`MVMap.setInitialRoot(root, version)`).
    fn new(
        id: i32,
        key_type: DataType,
        value_type: DataType,
        root: Arc<Page>,
        create_version: i64,
        version: i64,
    ) -> Self {
        MapState { id, key_type, value_type, root, create_version, changed: false, version, previous: Vec::new(), volatile: false, avg_key: 0, avg_val: 0, quadratic_split: false }
    }

    fn def(&self) -> MapDef {
        MapDef { id: self.id, key_type: self.key_type.clone(), value_type: self.value_type.clone() }
    }

    /// `MVMap.setInitialRoot`.
    fn set_initial_root(&mut self, root: Arc<Page>, version: i64) {
        self.root = root;
        self.version = version;
        self.previous.clear();
    }

    /// `MVMap.setRootPos(rootPos, version)` once the root page has been read.
    fn set_root(&mut self, root: Arc<Page>, version: i64, oldest: i64) {
        self.set_initial_root(root, version - 1);
        self.set_write_version(version, oldest);
    }

    /// `MVMap.setWriteVersion`: a write version later than the head's starts a new head on the same root; the
    /// old head becomes the previous one (`RootReference`'s version-change constructor, which folds the
    /// previous roots that are the same page into the oldest of them).
    fn set_write_version(&mut self, write_version: i64, oldest: i64) {
        if self.version >= write_version {
            return;
        }
        let mut chain: Vec<(Arc<Page>, i64)> = Vec::with_capacity(self.previous.len() + 1);
        chain.push((self.root.clone(), self.version));
        chain.append(&mut self.previous);
        let mut i = 0;
        while i + 1 < chain.len() && Arc::ptr_eq(&chain[i + 1].0, &chain[0].0) {
            i += 1;
        }
        chain.drain(..i);
        self.previous = chain;
        self.version = write_version;
        self.remove_unused_old_versions(oldest);
    }

    /// `RootReference.removeUnusedOldVersions`: the first root older than `oldest` is kept (it is the first root of
    /// the oldest version kept), everything before it goes.
    fn remove_unused_old_versions(&mut self, oldest: i64) {
        if self.version < oldest {
            self.previous.clear();
            return;
        }
        if let Some(i) = self.previous.iter().position(|(_, v)| *v < oldest) {
            self.previous.truncate(i + 1);
        }
    }

    /// `MVMap.rollbackRoot`: true if the history reached a root older than `version`.
    fn rollback_root(&mut self, version: i64, oldest: i64) -> bool {
        while self.version >= version && !self.previous.is_empty() {
            let (root, v) = self.previous.remove(0);
            self.root = root;
            self.version = v;
        }
        let reached = self.version < version;
        self.set_write_version(version, oldest);
        reached
    }

    /// `RootReference.getVersion()`: the version of the oldest head that has the same root.
    fn root_version(&self) -> i64 {
        let mut v = self.version;
        for (root, pv) in &self.previous {
            if !Arc::ptr_eq(root, &self.root) {
                break;
            }
            v = *pv;
        }
        v
    }

    /// The saved page that stands for `old` from now on, in the head and in every older root.
    fn replace_saved_root(&mut self, old: &Arc<Page>, saved: &Arc<Page>) {
        for (root, _) in &mut self.previous {
            if Arc::ptr_eq(root, old) {
                *root = saved.clone();
            }
        }
    }
}

/// A page that was saved and is no longer reachable from the newest roots.
#[derive(Clone, Copy, Debug)]
struct RemovedPage {
    pos: i64,
    version: i64,
}

/// A handle to an opened map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MapId(pub i32);

/// Where the store's bytes live: a file, or (an in-memory database, H2's `MVStore` without a file name) a buffer
/// laid out exactly as the file would be.
enum Backing {
    File(File),
    /// A file under `FileEncrypt` (`MVStore.Builder.encryptionKey`).
    Encrypted(EncryptedFile),
    Memory(RefCell<Vec<u8>>),
    /// A test layer under the store (`fault-injection` feature): H2's `FilePathUnstable` and `FilePathReorderWrites`.
    #[cfg(feature = "fault-injection")]
    Custom(Box<dyn StoreFile>),
}

/// The file under an [`MvStore`] opened with [`MvStore::open_on_file`]: `FileChannel`'s positional reads and writes,
/// `force` and `truncate`. Only for tests that need a fault-injecting file layer (cargo feature `fault-injection`,
/// which no build of Keycloak enables); every method takes `&self` because the store writes through `&self`.
#[cfg(feature = "fault-injection")]
pub trait StoreFile: Send {
    /// `FileChannel.read(dst, pos)` until `buf` is full; an error on end of file.
    fn read_exact_at(&self, buf: &mut [u8], pos: u64) -> std::io::Result<()>;
    /// `DataUtils.writeFully`: writes all of `data` at `pos`.
    fn write_all_at(&self, data: &[u8], pos: u64) -> std::io::Result<()>;
    /// `FileChannel.force`.
    fn sync_all(&self) -> std::io::Result<()>;
    /// `FileChannel.truncate`: shrinks the file (a larger size grows it with zeros).
    fn set_len(&self, size: u64) -> std::io::Result<()>;
}

impl Backing {
    /// A store on a file (plain or encrypted), as opposed to one in memory.
    fn is_file(&self) -> bool {
        !matches!(self, Backing::Memory(_))
    }

    fn read_exact_at(&self, buf: &mut [u8], pos: u64) -> std::io::Result<()> {
        match self {
            Backing::File(f) => f.read_exact_at(buf, pos),
            Backing::Encrypted(f) => f.read_exact_at(buf, pos),
            #[cfg(feature = "fault-injection")]
            Backing::Custom(f) => f.read_exact_at(buf, pos),
            Backing::Memory(m) => {
                let m = m.borrow();
                let (start, end) = (pos as usize, pos as usize + buf.len());
                if end > m.len() {
                    return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
                }
                buf.copy_from_slice(&m[start..end]);
                Ok(())
            }
        }
    }

    fn write_all_at(&self, data: &[u8], pos: u64) -> std::io::Result<()> {
        match self {
            Backing::File(f) => f.write_all_at(data, pos),
            Backing::Encrypted(f) => f.write_all_at(data, pos),
            #[cfg(feature = "fault-injection")]
            Backing::Custom(f) => f.write_all_at(data, pos),
            Backing::Memory(m) => {
                let mut m = m.borrow_mut();
                let (start, end) = (pos as usize, pos as usize + data.len());
                if m.len() < end {
                    m.resize(end, 0);
                }
                m[start..end].copy_from_slice(data);
                Ok(())
            }
        }
    }

    fn sync_all(&self) -> std::io::Result<()> {
        match self {
            Backing::File(f) => f.sync_all(),
            Backing::Encrypted(f) => f.sync_all(),
            #[cfg(feature = "fault-injection")]
            Backing::Custom(f) => f.sync_all(),
            Backing::Memory(_) => Ok(()),
        }
    }

    fn set_len(&self, size: u64) -> std::io::Result<()> {
        match self {
            Backing::File(f) => f.set_len(size),
            Backing::Encrypted(f) => f.set_len(size),
            #[cfg(feature = "fault-injection")]
            Backing::Custom(f) => f.set_len(size),
            Backing::Memory(m) => {
                m.borrow_mut().resize(size as usize, 0);
                Ok(())
            }
        }
    }
}

/// `FileStore.getReadCount()` / `getWriteCount()`: how many `readFully` / `writeFully` calls the store made. Shared
/// (`Arc`) so that, like H2's `FileStore` object, the counts stay readable after the store is closed.
#[derive(Debug, Default)]
pub struct IoCounters {
    reads: std::sync::atomic::AtomicI64,
    writes: std::sync::atomic::AtomicI64,
}

impl IoCounters {
    pub fn read_count(&self) -> i64 {
        self.reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn write_count(&self) -> i64 {
        self.writes.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// The decoded pages read or written, bounded by the bytes of their encoded form (`PAGE_CACHE_BUDGET`), oldest
/// first out. `MVStore.cache` is a LIRS cache of `cacheSize` MB (16 by default); counting entries instead let a
/// long-running store keep tens of thousands of decoded pages, each several times its encoded size.
#[derive(Default)]
struct PageCache {
    map: HashMap<i64, (Arc<Page>, usize)>,
    order: std::collections::VecDeque<i64>,
    bytes: usize,
}

/// Encoded bytes of pages the cache keeps (the decoded form takes a few times as much).
const PAGE_CACHE_BUDGET: usize = 32 << 20;

impl PageCache {
    fn get(&self, pos: i64) -> Option<&Arc<Page>> {
        self.map.get(&pos).map(|e| &e.0)
    }

    fn insert(&mut self, pos: i64, page: Arc<Page>, weight: usize) {
        let weight = weight.max(512);
        if let Some(old) = self.map.insert(pos, (page, weight)) {
            self.bytes -= old.1;
        } else {
            self.order.push_back(pos);
        }
        self.bytes += weight;
        while self.bytes > PAGE_CACHE_BUDGET {
            let Some(oldest) = self.order.pop_front() else { break };
            if oldest == pos {
                self.order.push_back(oldest);
                if self.order.len() == 1 {
                    break;
                }
                continue;
            }
            if let Some(e) = self.map.remove(&oldest) {
                self.bytes -= e.1;
            }
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.bytes = 0;
    }
}

pub struct MvStore {
    file: Backing,
    io_counters: Arc<IoCounters>,
    file_name: PathBuf,
    config: StoreConfig,
    size: RefCell<i64>,
    store_header: BTreeMap<String, MapValue>,
    creation_time: i64,
    chunks: RefCell<HashMap<i32, Chunk>>,
    last_chunk: Option<Chunk>,
    last_chunk_id: i32,
    free_space: FreeSpaceBitSet,
    layout: MapState,
    meta: MapState,
    maps: HashMap<i32, MapState>,
    /// Maps removed with `remove_map` that H2 still holds in `MVStore.maps` (closed) because a rollback can bring
    /// them back; each is dropped when its removal is older than the versions kept.
    removed_maps: HashMap<i32, MapState>,
    current_version: i64,
    /// `MVStore.oldestVersionToKeep`: the current version as of the last `onVersionChange`.
    oldest_version_in_use: i64,
    last_map_id: i32,
    meta_changed: bool,
    removed_pages: Vec<RemovedPage>,
    toc_cache: RefCell<HashMap<i32, Arc<Vec<i64>>>>,
    page_cache: RefCell<PageCache>,
    compressors: RefCell<Compressors>,
    last_time_absolute: i64,
    closed: bool,
    /// `RandomAccessStore.reuseSpace`: whether a new chunk may take free space inside the file.
    reuse_space: bool,
    /// `RandomAccessStore.reservedLow/High`: blocks `[low, high)` a chunk written now must not take.
    reserved_low: i64,
    reserved_high: i64,
    /// Set while a chunk is being written, until `layout.setWriteVersion(version)`: H2's layout map still has the
    /// previous version then, so the pages its updates replace are accounted at that version (and this very
    /// store's second `acceptChunkOccupancyChanges` already counts them).
    layout_version_lags: bool,
    /// `MVStore.unsavedMemory`: estimated memory of the pages changed since the last chunk.
    unsaved_memory: i64,
    /// Memory a write added to unsaved pages, not yet registered (see `register_unsaved_memory`).
    mem_delta: i64,
    /// `MVStore.autoCommitMemory`: 0 for a store without a file.
    auto_commit_memory: i64,
    /// `MVStore.saveNeeded`.
    save_needed: bool,
    /// `FileStore.autoCommitDelay`.
    auto_commit_delay: i32,
    /// `FileStore.lastCommitTime`: store time of the last commit.
    last_commit_time: i64,
    /// `FileStore.autoCompactLastFileOpCount`.
    auto_compact_last_file_op_count: i64,
    /// The pooled `WriteBuffer` of `FileStore.writeBufferPool` (empty: none yet). H2 reuses one buffer for every chunk
    /// and `clear()` keeps its bytes, so the unwritten padding between a chunk's table of content and its footer holds
    /// what an earlier, longer chunk left there.
    write_pool: Vec<u8>,
    /// `RandomAccessStore.stopIdleHousekeeping`.
    stop_idle_housekeeping: bool,
    /// `FileStore.close()` was called on the file store: every file access fails with `ERROR_CLOSED`.
    file_closed: bool,
}

thread_local! {
    /// A fixed `getTimeSinceCreation()` for the stores this thread uses ([`with_fixed_time_since_creation`]).
    static FIXED_TIME_SINCE_CREATION: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with every store of this thread taking `time` as the milliseconds since its creation: the chunks `f`
/// writes then carry `time`, as the byte-identity tests need (H2 stamps the real clock, and a chunk header's length,
/// with every page offset behind it, depends on the digits of `time`; a test reads H2's stamp and gives it here).
#[doc(hidden)]
pub fn with_fixed_time_since_creation<T>(time: i64, f: impl FnOnce() -> T) -> T {
    let previous = FIXED_TIME_SINCE_CREATION.with(|c| c.replace(Some(time)));
    let r = f();
    FIXED_TIME_SINCE_CREATION.with(|c| c.set(previous));
    r
}

fn now_millis() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Files this process holds locks on: POSIX record locks do not exclude a second open within one process, so the
/// JVM tracks its own (`OverlappingFileLockException`); this registry does the same.
static LOCKED: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());

fn file_identity(file: &File) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    file.metadata().ok().map(|m| (m.dev(), m.ino()))
}

fn unlock_in_process(file: &File) {
    if let Some(id) = file_identity(file) {
        LOCKED.lock().expect("lock registry").retain(|x| *x != id);
    }
}

/// `FileChannel.tryLock(0, Long.MAX_VALUE, shared)`: a POSIX record lock, the kind Java takes, so H2 and this
/// port exclude each other.
fn lock_file(file: &File, shared: bool, file_name: &Path) -> Result<()> {
    use std::os::unix::io::AsRawFd;
    if let Some(id) = file_identity(file) {
        let mut locked = LOCKED.lock().expect("lock registry");
        if locked.contains(&id) {
            return Err(mv_error!(ERROR_FILE_LOCKED, "The file is locked: {0}", file_name.display()));
        }
        locked.push(id);
    }
    let mut fl: libc::flock = unsafe { std::mem::zeroed() };
    fl.l_type = if shared { libc::F_RDLCK } else { libc::F_WRLCK } as _;
    fl.l_whence = libc::SEEK_SET as _;
    fl.l_start = 0;
    fl.l_len = i64::MAX as _;
    let r = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &fl) };
    if r == -1 {
        unlock_in_process(file);
        return Err(mv_error!(ERROR_FILE_LOCKED, "The file is locked: {0}", file_name.display()));
    }
    Ok(())
}

impl MvStore {
    /// `MVStore.open(fileName)` with default settings.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, StoreConfig::default())
    }

    /// `new MVStore.Builder().fileName(path)...open()`.
    pub fn open_with(path: impl AsRef<Path>, config: StoreConfig) -> Result<Self> {
        Self::open_file(path.as_ref(), config, None)
    }

    fn open_file(path: &Path, config: StoreConfig, password: Option<Vec<u8>>) -> Result<Self> {
        let path = path.to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                return Err(MvStoreError::illegal_argument("Directory does not exist: {0}", &[&parent.display()]));
            }
        }
        let mut config = config;
        if path.exists() {
            let meta = std::fs::metadata(&path).map_err(|e| {
                MvStoreError::io(ERROR_READING_FAILED, "Could not open file {0}", &[&path.display()], e)
            })?;
            if meta.permissions().readonly() {
                config.read_only = true;
            }
        }
        let file = OpenOptions::new()
            .read(true)
            .write(!config.read_only)
            .create(!config.read_only)
            .truncate(false)
            .open(&path)
            .map_err(|e| MvStoreError::io(ERROR_READING_FAILED, "Could not open file {0}", &[&path.display()], e))?;
        lock_file(&file, config.read_only, &path)?;
        let open_err =
            |e| MvStoreError::io(ERROR_READING_FAILED, "Could not open file {0}", &[&path.display()], e);
        if let Some(password) = password {
            let enc = EncryptedFile::open(file, &password).map_err(open_err)?;
            let size = enc.size();
            return Self::start_on(Backing::Encrypted(enc), path, size, config);
        }
        let size = file.metadata().map_err(open_err)?.len() as i64;
        Self::start_on(Backing::File(file), path, size, config)
    }

    /// `new MVStore.Builder().fileName(path).encryptionKey(password)...open()`: the file under `FileEncrypt`. Like
    /// H2, erases `password` (to zeros) whether or not the store opens.
    pub fn open_encrypted(path: impl AsRef<Path>, config: StoreConfig, password: &mut [u16]) -> Result<Self> {
        let key = encrypt::password_bytes(password);
        password.fill(0);
        Self::open_file(path.as_ref(), config, Some(key))
    }

    /// `new MVStore.Builder().open()` without a file name: an in-memory store (H2's `mem:` databases), empty.
    pub fn open_in_memory(name: &str, config: StoreConfig) -> Result<Self> {
        Self::start_on(Backing::Memory(RefCell::new(Vec::new())), PathBuf::from(name), 0, config)
    }

    /// `new MVStore.Builder().fileName(name)...open()` on a test file layer (feature `fault-injection`): `file` holds
    /// the store's bytes, `size` is its length now. `FileStore.sync()` is [`MvStore::sync_file`].
    #[cfg(feature = "fault-injection")]
    pub fn open_on_file(name: &str, file: Box<dyn StoreFile>, size: i64, config: StoreConfig) -> Result<Self> {
        Self::start_on(Backing::Custom(file), PathBuf::from(name), size, config)
    }

    /// `store.getFileStore().sync()` (feature `fault-injection`).
    #[cfg(feature = "fault-injection")]
    pub fn sync_file(&self) -> Result<()> {
        self.sync()
    }

    fn start_on(file: Backing, path: PathBuf, size: i64, config: StoreConfig) -> Result<Self> {
        let mut store = MvStore {
            file,
            io_counters: Arc::new(IoCounters::default()),
            file_name: path,
            config,
            size: RefCell::new(size),
            store_header: BTreeMap::new(),
            creation_time: 0,
            chunks: RefCell::new(HashMap::new()),
            last_chunk: None,
            last_chunk_id: 0,
            free_space: FreeSpaceBitSet::new(2, BLOCK_SIZE),
            layout: MapState::new(0, DataType::String, DataType::String, Arc::new(Page::empty_leaf(0)), 0, 0),
            meta: MapState::new(1, DataType::String, DataType::String, Arc::new(Page::empty_leaf(1)), 0, 0),
            maps: HashMap::new(),
            removed_maps: HashMap::new(),
            current_version: 0,
            oldest_version_in_use: 0,
            last_map_id: 0,
            meta_changed: false,
            removed_pages: Vec::new(),
            toc_cache: RefCell::new(HashMap::new()),
            page_cache: RefCell::new(PageCache::default()),
            compressors: RefCell::new(Compressors {
                fast: crate::compress::CompressLZF::new(),
                high: crate::compress::CompressDeflate,
            }),
            last_time_absolute: 0,
            closed: false,
            reuse_space: true,
            reserved_low: 0,
            reserved_high: 0,
            layout_version_lags: false,
            unsaved_memory: 0,
            mem_delta: 0,
            auto_commit_memory: 0,
            save_needed: false,
            auto_commit_delay: 0,
            last_commit_time: 0,
            auto_compact_last_file_op_count: 0,
            write_pool: Vec::new(),
            stop_idle_housekeeping: false,
            file_closed: false,
        };
        if store.file.is_file() {
            let kb = store.config.auto_commit_buffer_size.unwrap_or(19 * 1024) as i64;
            store.auto_commit_memory = kb * 1024;
            store.auto_commit_delay = store.config.auto_commit_delay;
        }
        store.start()?;
        Ok(store)
    }

    pub fn file_name(&self) -> &Path {
        &self.file_name
    }

    pub fn is_read_only(&self) -> bool {
        self.config.read_only
    }

    pub fn current_version(&self) -> i64 {
        self.current_version
    }

    /// The store header as last read or written (without `fletcher`).
    pub fn store_header(&self) -> BTreeMap<String, String> {
        self.store_header
            .iter()
            .map(|(k, v)| {
                let s = match v {
                    MapValue::Long(x) => format!("{:x}", *x as u64),
                    MapValue::Int(x) => format!("{:x}", *x as u32),
                    MapValue::Str(s) => s.clone(),
                };
                (k.clone(), s)
            })
            .collect()
    }

    /// Sets a store header entry; it is written with the next store header (`getStoreHeader().put`).
    pub fn store_header_put(&mut self, key: &str, value: &str) {
        self.store_header.insert(key.to_string(), MapValue::Str(value.to_string()));
    }

    /// `FileStore.setRetentionTime`.
    pub fn set_retention_time(&mut self, ms: i64) {
        self.config.retention_time = ms;
    }

    /// `FileStore.getRetentionTime`.
    pub fn retention_time(&self) -> i64 {
        self.config.retention_time
    }

    /// `MVStore.setVersionsToKeep`.
    pub fn set_versions_to_keep(&mut self, count: i64) {
        self.config.versions_to_keep = count;
    }

    /// `MVStore.getVersionsToKeep`.
    pub fn versions_to_keep(&self) -> i64 {
        self.config.versions_to_keep
    }

    /// `MVStore.getOldestVersionToKeep`: versions older than this are no longer opened (`openVersion` refuses them).
    fn oldest_version_to_keep(&self) -> i64 {
        self.oldest_version_in_use.min((self.current_version - self.config.versions_to_keep).max(INITIAL_VERSION))
    }

    /// `MVStore.onVersionChange` (no version usage is registered in this port).
    fn on_version_change(&mut self, version: i64) {
        self.meta_changed = false;
        self.oldest_version_in_use = version;
    }

    /// `MVStore.setWriteVersion` / the first half of `collectChangedMapRoots`: every map, the meta map and the
    /// removed maps that are still held start writing in `version`.
    fn set_write_version_all(&mut self, version: i64) {
        let oldest = self.oldest_version_to_keep();
        for m in self.maps.values_mut() {
            m.set_write_version(version, oldest);
        }
        let ids: Vec<i32> = self.removed_maps.keys().copied().collect();
        for id in ids {
            let m = self.removed_maps.get_mut(&id).expect("listed");
            if m.version >= version {
                continue;
            }
            // a closed map is dropped for good once its removal is out of the versions kept
            if m.root_version() + 1 < oldest {
                self.removed_maps.remove(&id);
            } else {
                m.set_write_version(version, oldest);
            }
        }
        self.meta.set_write_version(version, oldest);
    }

    /// The newest chunk.
    pub fn last_chunk(&self) -> Option<&Chunk> {
        self.last_chunk.as_ref()
    }

    pub fn creation_time(&self) -> i64 {
        self.creation_time
    }

    /// Sets `FileStore.creationTime` (H2's field is private; its tests reach it by reflection). The byte-identity
    /// tests move it into the future so that every chunk's `time` is 0, as they do on H2's side: a chunk header's
    /// length, and with it every page offset, depends on the digits of `time`.
    #[doc(hidden)]
    pub fn set_creation_time_for_test(&mut self, time: i64) {
        self.creation_time = time;
    }

    // ------------------------------------------------------------------------------------------------------
    // file access

    /// The store's read and write counts (`getFileStore().getReadCount()` / `getWriteCount()`).
    pub fn io_counters(&self) -> Arc<IoCounters> {
        self.io_counters.clone()
    }

    /// A closed file store (`FileStore.close()`) refuses every access.
    fn check_file_open(&self) -> Result<()> {
        if self.file_closed {
            return Err(mv_error!(ERROR_CLOSED, "This store is closed"));
        }
        Ok(())
    }

    fn read_fully(&self, pos: i64, len: usize) -> Result<Vec<u8>> {
        self.check_file_open()?;
        self.io_counters.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut buf = vec![0u8; len];
        self.file.read_exact_at(&mut buf, pos as u64).map_err(|e| {
            MvStoreError::io(
                ERROR_READING_FAILED,
                "Reading from file {0} failed at {1} (length {2}), read {3}, remaining {4}",
                &[&self.file_name.display(), &pos, &self.size.borrow(), &0, &len],
                e,
            )
        })?;
        Ok(buf)
    }

    fn write_fully(&self, pos: i64, data: &[u8]) -> Result<()> {
        self.check_file_open()?;
        self.io_counters.writes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let len = data.len() as i64;
        {
            let mut size = self.size.borrow_mut();
            *size = (*size).max(pos + len);
        }
        self.file.write_all_at(data, pos as u64).map_err(|e| {
            MvStoreError::io(
                ERROR_WRITING_FAILED,
                "Writing to {0} failed; length {1} at {2}",
                &[&self.file_name.display(), &len, &pos],
                e,
            )
        })
    }

    fn sync(&self) -> Result<()> {
        self.check_file_open()?;
        self.file.sync_all().map_err(|e| {
            MvStoreError::io(ERROR_WRITING_FAILED, "Could not sync file {0}", &[&self.file_name.display()], e)
        })
    }

    fn truncate(&self, size: i64) -> Result<()> {
        self.check_file_open()?;
        // `SingleFileStore.truncate` counts as a write
        self.io_counters.writes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.file.set_len(size as u64).map_err(|e| {
            MvStoreError::io(
                ERROR_WRITING_FAILED,
                "Could not truncate file {0} to size {1}",
                &[&self.file_name.display(), &size],
                e,
            )
        })?;
        let mut s = self.size.borrow_mut();
        *s = (*s).min(size);
        Ok(())
    }

    fn size(&self) -> i64 {
        *self.size.borrow()
    }

    /// `MVStore.getMaxPageSize`: `FileStore.maxPageSize` (16 KiB), unbounded without a file.
    fn max_page_size(&self) -> usize {
        match self.file {
            Backing::File(_) | Backing::Encrypted(_) => 16 * 1024,
            #[cfg(feature = "fault-injection")]
            Backing::Custom(_) => 16 * 1024,
            Backing::Memory(_) => usize::MAX,
        }
    }

    // ------------------------------------------------------------------------------------------------------
    // opening

    /// `FileStore.start()` followed by `MVStore`'s `scrubMetaMap`.
    fn start(&mut self) -> Result<()> {
        if self.size() == 0 {
            let t = self.time_absolute();
            self.initialize_common_header_attributes(t);
            if !self.config.read_only {
                self.write_store_header()?;
            }
        } else {
            self.read_store_header()?;
        }
        self.last_map_id = self.last_chunk.as_ref().map(|c| c.map_id).unwrap_or(0);
        self.current_version = self.last_chunk_version();
        self.open_meta_map()?;
        self.scrub_layout_map()?;
        self.scrub_meta_map()?;
        self.last_commit_time = self.time_since_creation();
        Ok(())
    }

    fn last_chunk_version(&self) -> i64 {
        self.last_chunk.as_ref().map(|c| c.version).unwrap_or(INITIAL_VERSION + 1)
    }

    fn initialize_common_header_attributes(&mut self, time: i64) {
        self.last_chunk = None;
        self.chunks.borrow_mut().clear();
        self.last_chunk_id = 0;
        self.creation_time = time;
        self.store_header.insert(HDR_H.into(), MapValue::Int(2));
        self.store_header.insert(HDR_BLOCK_SIZE.into(), MapValue::Int(BLOCK_SIZE as i32));
        self.store_header.insert(HDR_FORMAT.into(), MapValue::Int(FORMAT_WRITE_MAX as i32));
        self.store_header.insert(HDR_CREATED.into(), MapValue::Long(self.creation_time));
    }

    fn header_long(&self, key: &str, default: i64) -> Result<i64> {
        match self.store_header.get(key) {
            None => Ok(default),
            Some(v) => v.as_hex_long(),
        }
    }

    fn process_common_header_attributes(&mut self) -> Result<()> {
        self.creation_time = self.header_long(HDR_CREATED, 0)?;
        let now = now_millis();
        let year = 1970 + (now / (1000 * 60 * 60 * 6 * 1461)) as i32;
        if year < 2014 {
            self.creation_time = now - self.config.retention_time;
        } else if now < self.creation_time {
            self.creation_time = now;
            self.store_header.insert(HDR_CREATED.into(), MapValue::Long(now));
        }
        let block_size = self.header_long(HDR_BLOCK_SIZE, BLOCK_SIZE)? as i32;
        if block_size as i64 != BLOCK_SIZE {
            return Err(mv_error!(ERROR_UNSUPPORTED_FORMAT, "Block size {0} is currently not supported", block_size));
        }
        let format = self.header_long(HDR_FORMAT, 1)?;
        if !self.config.read_only {
            if format > FORMAT_WRITE_MAX {
                return Err(self.unsupported_write_format(
                    format,
                    FORMAT_WRITE_MAX,
                    "The write format {0} is larger than the supported format {1}",
                )?);
            } else if format < FORMAT_WRITE_MIN {
                return Err(self.unsupported_write_format(
                    format,
                    FORMAT_WRITE_MIN,
                    "The write format {0} is smaller than the supported format {1}",
                )?);
            }
        }
        let format = self.header_long(HDR_FORMAT_READ, format)?;
        if format > FORMAT_READ_MAX {
            return Err(mv_error!(
                ERROR_UNSUPPORTED_FORMAT,
                "The read format {0} is larger than the supported format {1}",
                format,
                FORMAT_READ_MAX
            ));
        } else if format < FORMAT_READ_MIN {
            return Err(mv_error!(
                ERROR_UNSUPPORTED_FORMAT,
                "The read format {0} is smaller than the supported format {1}",
                format,
                FORMAT_READ_MIN
            ));
        }
        Ok(())
    }

    fn unsupported_write_format(&self, format: i64, expected: i64, s: &str) -> Result<MvStoreError> {
        let read_format = self.header_long(HDR_FORMAT_READ, format)?;
        let mut s = s.to_string();
        if (FORMAT_READ_MIN..=FORMAT_READ_MAX).contains(&read_format) {
            s.push_str(", and the file was not opened in read-only mode");
        }
        Ok(mv_error!(ERROR_UNSUPPORTED_FORMAT, &s, read_format, expected))
    }

    /// `FileStore.setLastChunk`.
    fn set_last_chunk(&mut self, last: Option<Chunk>) -> Result<()> {
        self.chunks.borrow_mut().clear();
        self.page_cache.borrow_mut().clear();
        self.toc_cache.borrow_mut().clear();
        self.last_chunk_id = 0;
        let mut layout_root_pos = 0;
        if let Some(c) = &last {
            self.last_chunk_id = c.id;
            layout_root_pos = c.layout_root_pos;
            self.chunks.borrow_mut().insert(c.id, c.clone());
        }
        self.last_chunk = last;
        self.layout.root = Arc::new(Page::empty_leaf(0));
        self.layout.changed = false;
        if layout_root_pos != 0 {
            self.layout.root = self.read_page(&self.layout_def(), layout_root_pos)?;
        }
        Ok(())
    }

    /// `RandomAccessStore.readStoreHeader`.
    fn read_store_header(&mut self) -> Result<()> {
        let recovery_mode = self.config.recovery_mode;
        let mut newest: Option<Chunk> = None;
        let mut assume_clean_shutdown = true;
        let mut valid_store_header = false;
        let header_blocks = self.read_fully(0, 2 * BLOCK_SIZE as usize)?;
        let mut newest_header_version: Option<i64> = None;
        for i in 0..2 {
            let buff = &header_blocks[i * BLOCK_SIZE as usize..(i + 1) * BLOCK_SIZE as usize];
            let Some(m) = parse_checksummed_map(buff) else {
                assume_clean_shutdown = false;
                continue;
            };
            let version = match read_hex_long(&m, HDR_VERSION, 0) {
                Ok(v) => v,
                Err(_) => {
                    assume_clean_shutdown = false;
                    continue;
                }
            };
            // if both header blocks agree on the version, assume the previous shutdown was clean
            assume_clean_shutdown = assume_clean_shutdown && newest_header_version.is_none_or(|v| v == version);
            if newest_header_version.is_none_or(|v| version > v) {
                valid_store_header = true;
                newest_header_version = Some(version);
                for (k, v) in &m {
                    self.store_header.insert(k.clone(), MapValue::Str(v.clone()));
                }
                let chunk_id = read_hex_int(&m, HDR_CHUNK, 0).unwrap_or(0);
                let block = read_hex_long(&m, HDR_BLOCK, 2).unwrap_or(2);
                if let Some(test) = self.read_chunk_header_and_footer(block, chunk_id) {
                    newest = Some(test);
                }
            }
        }
        // H2 compares versions with newest chunk's version (null until a chunk was found)
        if !valid_store_header {
            return Err(mv_error!(ERROR_FILE_CORRUPT, "Store header is corrupt: {0}", self.file_name.display()));
        }
        self.process_common_header_attributes()?;

        assume_clean_shutdown = assume_clean_shutdown && newest.is_some() && !recovery_mode;
        if assume_clean_shutdown {
            assume_clean_shutdown = self.header_long(HDR_CLEAN, 0)? as i32 != 0;
        }
        let file_size = self.size();
        let mut blocks_in_store = file_size / BLOCK_SIZE;

        let mut valid_chunks_by_location: HashMap<i64, Chunk> = HashMap::new();
        if assume_clean_shutdown {
            // quickly check the latest 20 chunks referenced in the layout map
            let newest_chunk = newest.clone().expect("checked");
            let listed = self.set_last_chunk(Some(newest_chunk)).and_then(|_| self.chunks_from_layout_map());
            match listed {
                Ok(mut all) => {
                    all.sort_by(chunk_comparator);
                    for c in all.into_iter().take(20) {
                        match self.read_chunk_header_and_footer(c.block, c.id) {
                            Some(test) => {
                                valid_chunks_by_location.insert(test.block, test);
                            }
                            None => {
                                assume_clean_shutdown = false;
                                break;
                            }
                        }
                    }
                }
                Err(_) => assume_clean_shutdown = false,
            }
        } else {
            if let Some(tail_chunk) = self.discover_chunk(blocks_in_store) {
                blocks_in_store = tail_chunk.block;
                valid_chunks_by_location.insert(blocks_in_store, tail_chunk.clone());
                if newest.as_ref().is_none_or(|n| tail_chunk.version > n.version) {
                    newest = Some(tail_chunk);
                }
            }
            if let Some(mut n) = newest {
                // follow the chain of next chunks
                loop {
                    valid_chunks_by_location.insert(n.block, n.clone());
                    if n.next == 0 || n.next >= blocks_in_store {
                        break;
                    }
                    match self.read_chunk_header_and_footer(n.next, (n.id + 1) & chunk::MAX_ID) {
                        Some(test) if test.version > n.version => n = test,
                        _ => break,
                    }
                }
            }
        }

        if !assume_clean_shutdown {
            let quick_recovery =
                !recovery_mode && self.find_last_chunk_with_complete_valid_chunk_set(&valid_chunks_by_location, false);
            if !quick_recovery {
                // scan the whole file for chunk header/footer pairs
                let mut block = blocks_in_store;
                while let Some(tail_chunk) = self.discover_chunk(block) {
                    block = tail_chunk.block;
                    valid_chunks_by_location.insert(block, tail_chunk);
                }
                if !self.find_last_chunk_with_complete_valid_chunk_set(&valid_chunks_by_location, true)
                    && self.last_chunk.is_some()
                {
                    return Err(mv_error!(
                        ERROR_FILE_CORRUPT,
                        "File is corrupted - unable to recover a valid set of chunks"
                    ));
                }
            }
        }

        // build the free space list
        self.free_space.clear();
        let chunks: Vec<Chunk> = self.chunks.borrow().values().cloned().collect();
        for c in chunks {
            if c.is_allocated() {
                self.free_space.mark_used(c.block * BLOCK_SIZE, c.len as i64 * BLOCK_SIZE)?;
            }
        }
        Ok(())
    }

    /// `FileStore.findLastChunkWithCompleteValidChunkSet`.
    fn find_last_chunk_with_complete_valid_chunk_set(
        &mut self,
        valid_chunks_by_location: &HashMap<i64, Chunk>,
        after_full_scan: bool,
    ) -> bool {
        let mut candidates: Vec<Chunk> = valid_chunks_by_location.values().cloned().collect();
        candidates.sort_by(chunk_comparator);
        let valid_chunks_by_id: HashMap<i32, Chunk> = candidates.iter().map(|c| (c.id, c.clone())).collect();
        for chunk in candidates {
            let mut verified = true;
            let listed = self.set_last_chunk(Some(chunk)).and_then(|_| self.chunks_from_layout_map());
            match listed {
                Err(_) => verified = false,
                Ok(list) => {
                    for mut c in list {
                        let at_location = valid_chunks_by_location.get(&c.block).filter(|t| t.id == c.id);
                        if at_location.is_none() {
                            if let Some(test) = valid_chunks_by_id.get(&c.id) {
                                // a copy of the same chunk at its original location
                                c.block = test.block;
                            } else if c.is_live()
                                && (after_full_scan || self.read_chunk_header_and_footer(c.block, c.id).is_none())
                            {
                                verified = false;
                                break;
                            }
                        }
                        if !c.is_live()
                            && !valid_chunks_by_id.contains_key(&c.id)
                            && (after_full_scan || self.read_chunk_header_and_footer(c.block, c.id).is_none())
                        {
                            // a dead chunk that is gone: make it take no space
                            c.block = 0;
                            c.len = 0;
                            if c.unused == 0 {
                                c.unused = self.creation_time;
                            }
                            if c.unused_at_version == 0 {
                                c.unused_at_version = INITIAL_VERSION;
                            }
                        }
                        self.chunks.borrow_mut().insert(c.id, c);
                    }
                }
            }
            if verified {
                return true;
            }
        }
        false
    }

    /// `FileStore.discoverChunk`: searches backwards from `block` for a chunk with matching header and footer.
    fn discover_chunk(&self, mut block: i64) -> Option<Chunk> {
        let mut candidate_location = i64::MAX;
        let mut candidate = None;
        loop {
            if block == candidate_location {
                return candidate;
            }
            if block == 2 {
                return None;
            }
            if let Some(test) = self.read_chunk_footer(block) {
                candidate_location = i64::MAX;
                if let Some(test) = self.read_chunk_header_optionally_id(test.block, test.id) {
                    candidate_location = test.block;
                    candidate = Some(test);
                }
            }
            block -= 1;
            if block > candidate_location && self.read_chunk_header_optionally(block).is_some() {
                candidate_location = i64::MAX;
            }
        }
    }

    /// `FileStore.readChunkHeader(block)`.
    fn read_chunk_header(&self, block: i64) -> Result<Chunk> {
        let p = block * BLOCK_SIZE;
        let corrupt = || mv_error!(ERROR_FILE_CORRUPT, "File corrupt reading chunk at position {0}", p);
        let len = (MAX_HEADER_LENGTH as i64).min((self.size() - p).max(0)) as usize;
        let buff = self.read_fully(p, len).map_err(|_| corrupt())?;
        let (s, _) = Chunk::read_chunk_header(&buff).map_err(|_| corrupt())?;
        let mut chunk = Chunk::from_string(&s).map_err(|_| corrupt())?;
        if chunk.block == 0 {
            chunk.block = block;
        }
        if chunk.block == block {
            return Ok(chunk);
        }
        Err(corrupt())
    }

    fn read_chunk_header_optionally(&self, block: i64) -> Option<Chunk> {
        self.read_chunk_header(block).ok().filter(|c| c.block == block)
    }

    fn read_chunk_header_optionally_id(&self, block: i64, expected_id: i32) -> Option<Chunk> {
        self.read_chunk_header_optionally(block).filter(|c| c.id == expected_id)
    }

    /// `FileStore.readChunkHeaderAndFooter`.
    fn read_chunk_header_and_footer(&self, block: i64, expected_id: i32) -> Option<Chunk> {
        let header = self.read_chunk_header_optionally_id(block, expected_id)?;
        let footer = self.read_chunk_footer(block + header.len as i64)?;
        if footer.id != expected_id || footer.block != header.block {
            return None;
        }
        Some(header)
    }

    /// `FileStore.readChunkFooter(block)`: the footer ending at the start of `block`.
    fn read_chunk_footer(&self, block: i64) -> Option<Chunk> {
        let pos = block * BLOCK_SIZE - FOOTER_LENGTH as i64;
        if pos < 0 {
            return None;
        }
        let buff = self.read_fully(pos, FOOTER_LENGTH).ok()?;
        let m = parse_checksummed_map(&buff)?;
        let mut chunk = Chunk::from_map(&m, false).ok()?;
        if chunk.block == 0 {
            chunk.block = block - chunk.len as i64;
        }
        Some(chunk)
    }

    /// `FileStore.getChunksFromLayoutMap`: every `chunk.*` entry, registered in the chunk table.
    fn chunks_from_layout_map(&self) -> Result<Vec<Chunk>> {
        let entries = self.layout_entries_from(META_CHUNK)?;
        let mut out = Vec::new();
        for (k, v) in entries {
            if !k.starts_with(META_CHUNK) {
                break;
            }
            let c = Chunk::from_string(&v)?;
            let existing = self.chunks.borrow().get(&c.id).cloned();
            let c = match existing {
                Some(e) => e,
                None => {
                    self.chunks.borrow_mut().insert(c.id, c.clone());
                    c
                }
            };
            out.push(c);
        }
        Ok(out)
    }

    /// The layout map entries with keys >= `from`, in order.
    fn layout_entries_from(&self, from: &str) -> Result<Vec<(String, String)>> {
        let root = self.layout_root()?;
        let mut out = Vec::new();
        let start = Datum::Str(from.to_string());
        for e in Cursor::new(self, &self.layout_def(), root, Some(&start), None, false)? {
            let (k, v) = e?;
            if let (Datum::Str(k), Datum::Str(v)) = (k, v) {
                out.push((k, v));
            }
        }
        Ok(out)
    }

    fn layout_def(&self) -> MapDef {
        MapDef { id: 0, key_type: DataType::String, value_type: DataType::String }
    }

    /// The layout root page.
    fn layout_root(&self) -> Result<Arc<Page>> {
        Ok(self.layout.root.clone())
    }

    /// `FileStore.getMetaMapId` and `MVStore.openMetaMap`.
    fn open_meta_map(&mut self) -> Result<()> {
        let meta_id = match self.layout_get(META_ID_KEY)? {
            None => {
                self.last_map_id += 1;
                let id = self.last_map_id;
                self.layout_put(META_ID_KEY, &jstring::to_hex_string(id))?;
                id
            }
            Some(s) => parse_hex_int(&s)?,
        };
        let root_pos = self.root_pos(meta_id)?;
        let def = MapDef { id: meta_id, key_type: DataType::String, value_type: DataType::String };
        let root = if root_pos == 0 { Arc::new(Page::empty_leaf(meta_id)) } else { self.read_page(&def, root_pos)? };
        let mut meta = MapState::new(meta_id, DataType::String, DataType::String, root, 0, 0);
        meta.set_root(meta.root.clone(), self.current_version, self.oldest_version_to_keep());
        self.meta = meta;
        Ok(())
    }

    /// `FileStore.scrubLayoutMap`: moves legacy `name.*` / `map.*` entries to the meta map and drops roots of maps
    /// that do not exist.
    fn scrub_layout_map(&mut self) -> Result<()> {
        let mut keys_to_remove = Vec::new();
        for prefix in [META_NAME, META_MAP] {
            for (key, value) in self.layout_entries_from(prefix)? {
                if !key.starts_with(prefix) {
                    break;
                }
                if self.meta_get(&key)?.is_none() {
                    self.meta_put(&key, &value)?;
                }
                self.meta_changed = true;
                keys_to_remove.push(key);
            }
        }
        let meta_id = self.meta.id;
        for (key, _) in self.layout_entries_from(META_ROOT)? {
            if !key.starts_with(META_ROOT) {
                break;
            }
            let map_id_str = key[key.rfind('.').map(|i| i + 1).unwrap_or(0)..].to_string();
            if self.meta_get(&format!("{META_MAP}{map_id_str}"))?.is_none() && parse_hex_int(&map_id_str)? != meta_id {
                keys_to_remove.push(key);
            }
        }
        if !keys_to_remove.is_empty() && self.config.read_only {
            // H2 edits the layout in memory here; with a read-only store nothing is ever written
        }
        for key in keys_to_remove {
            self.layout_remove(&key)?;
        }
        Ok(())
    }

    /// `MVStore.scrubMetaMap`.
    fn scrub_meta_map(&mut self) -> Result<()> {
        let mut keys_to_remove = Vec::new();
        for (key, value) in self.map_entries_from_state(&self.meta.clone(), Some(META_NAME))? {
            if !key.starts_with(META_NAME) {
                break;
            }
            let map_name = &key[META_NAME.len()..];
            let map_id = parse_hex_int(&value)?;
            let real = self.map_name(map_id)?;
            if real.as_deref() != Some(map_name) {
                keys_to_remove.push(key);
            }
        }
        for key in keys_to_remove {
            self.meta_remove(&key)?;
            self.meta_changed = true;
        }
        for (key, value) in self.map_entries_from_state(&self.meta.clone(), Some(META_MAP))? {
            if !key.starts_with(META_MAP) {
                break;
            }
            let map_name = super::data_utils::get_map_name(&value)?.unwrap_or_default();
            let map_id_str = key[META_MAP.len()..].to_string();
            let id = parse_hex_int(&map_id_str)?;
            if id > self.last_map_id {
                self.last_map_id = id;
            }
            let name_key = format!("{META_NAME}{map_name}");
            if self.meta_get(&name_key)?.as_deref() != Some(map_id_str.as_str()) {
                self.meta_put(&name_key, &map_id_str)?;
                self.meta_changed = true;
            }
        }
        Ok(())
    }

    fn map_entries_from_state(&self, state: &MapState, from: Option<&str>) -> Result<Vec<(String, String)>> {
        let start = from.map(|f| Datum::Str(f.to_string()));
        let def = MapDef { id: state.id, key_type: state.key_type.clone(), value_type: state.value_type.clone() };
        let mut out = Vec::new();
        for e in Cursor::new(self, &def, state.root.clone(), start.as_ref(), None, false)? {
            let (k, v) = e?;
            if let (Datum::Str(k), Datum::Str(v)) = (k, v) {
                out.push((k, v));
            }
        }
        Ok(out)
    }

    // ------------------------------------------------------------------------------------------------------
    // layout and meta access

    fn layout_get(&self, key: &str) -> Result<Option<String>> {
        let root = self.layout_root()?;
        Ok(self.get_in(&self.layout_def(), &root, &Datum::Str(key.into()))?.and_then(|d| match d {
            Datum::Str(s) => Some(s),
            _ => None,
        }))
    }

    fn layout_put(&mut self, key: &str, value: &str) -> Result<()> {
        let mut state = self.layout.clone();
        let r = self.put_in(&mut state, Datum::Str(key.into()), Datum::Str(value.into()));
        self.layout = state;
        self.register_unsaved_memory(false);
        r.map(|_| ())
    }

    fn layout_remove(&mut self, key: &str) -> Result<()> {
        let mut state = self.layout.clone();
        let r = self.remove_in(&mut state, &Datum::Str(key.into()));
        self.layout = state;
        self.register_unsaved_memory(false);
        r.map(|_| ())
    }

    fn meta_get(&self, key: &str) -> Result<Option<String>> {
        let def = MapDef { id: self.meta.id, key_type: DataType::String, value_type: DataType::String };
        Ok(self.get_in(&def, &self.meta.root, &Datum::Str(key.into()))?.and_then(|d| match d {
            Datum::Str(s) => Some(s),
            _ => None,
        }))
    }

    fn meta_put(&mut self, key: &str, value: &str) -> Result<()> {
        let mut state = self.meta.clone();
        self.put_in(&mut state, Datum::Str(key.into()), Datum::Str(value.into()))?;
        self.meta = state;
        self.register_unsaved_memory(false);
        Ok(())
    }

    fn meta_remove(&mut self, key: &str) -> Result<()> {
        let mut state = self.meta.clone();
        self.remove_in(&mut state, &Datum::Str(key.into()))?;
        self.meta = state;
        self.register_unsaved_memory(false);
        Ok(())
    }

    /// `FileStore.getRootPos(mapId)`.
    fn root_pos(&self, map_id: i32) -> Result<i64> {
        match self.layout_get(&format!("{META_ROOT}{}", jstring::to_hex_string(map_id)))? {
            None => Ok(0),
            Some(s) => parse_hex_long(&s),
        }
    }

    /// The layout map (`MVStore.getLayoutMap()`), sorted.
    pub fn layout_map(&self) -> Result<BTreeMap<String, String>> {
        Ok(self.layout_entries_from("")?.into_iter().collect())
    }

    /// The meta map (`MVStore.getMetaMap()`), sorted.
    pub fn meta_map(&self) -> Result<BTreeMap<String, String>> {
        Ok(self.map_entries_from_state(&self.meta, None)?.into_iter().collect())
    }

    /// `MVStore.getMapName(id)`.
    pub fn map_name(&self, id: i32) -> Result<Option<String>> {
        match self.meta_get(&format!("{META_MAP}{}", jstring::to_hex_string(id)))? {
            None => Ok(None),
            Some(m) => super::data_utils::get_map_name(&m),
        }
    }

    /// `MVStore.getMapId(name)`, or `None`.
    pub fn map_id(&self, name: &str) -> Result<Option<i32>> {
        match self.meta_get(&format!("{META_NAME}{name}"))? {
            None => Ok(None),
            Some(s) => Ok(Some(parse_hex_int(&s)?)),
        }
    }

    /// `MVStore.getMapNames()`, sorted.
    pub fn map_names(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for (k, _) in self.map_entries_from_state(&self.meta, Some(META_NAME))? {
            if !k.starts_with(META_NAME) {
                break;
            }
            out.push(k[META_NAME.len()..].to_string());
        }
        Ok(out)
    }

    /// The configuration string of a map (`map.<id>` in the meta map), parsed.
    pub fn map_config(&self, id: i32) -> Result<Option<BTreeMap<String, String>>> {
        match self.meta_get(&format!("{META_MAP}{}", jstring::to_hex_string(id)))? {
            None => Ok(None),
            Some(s) => Ok(Some(parse_map(&s)?)),
        }
    }

    // ------------------------------------------------------------------------------------------------------
    // maps

    /// `MVStore.openMap(name, builder)` with explicit key and value types; creates the map when it does not exist.
    /// `extra_config` is appended to the map's metadata (`MVMap.asString`: name, createVersion, then e.g. the
    /// `key` / `val` type registration keys of transactional maps).
    pub fn open_map(&mut self, name: &str, key_type: DataType, value_type: DataType) -> Result<MapId> {
        self.open_map_with_config(name, key_type, value_type, &[])
    }

    pub fn open_map_with_config(
        &mut self,
        name: &str,
        key_type: DataType,
        value_type: DataType,
        extra_config: &[(&str, &str)],
    ) -> Result<MapId> {
        self.check_open()?;
        if let Some(id) = self.map_id(name)? {
            if !self.maps.contains_key(&id) {
                let root_pos = self.root_pos(id)?;
                let def = MapDef { id, key_type: key_type.clone(), value_type: value_type.clone() };
                let root = if root_pos == 0 { Arc::new(Page::empty_leaf(id)) } else { self.read_page(&def, root_pos)? };
                let create_version = self
                    .map_config(id)?
                    .and_then(|c| c.get("createVersion").cloned())
                    .map(|v| parse_hex_long(&v))
                    .transpose()?
                    .unwrap_or(0);
                let mut state = MapState::new(id, key_type, value_type, root, create_version, 0);
                state.set_root(state.root.clone(), self.current_version, self.oldest_version_to_keep());
                self.maps.insert(id, state);
            }
            return Ok(MapId(id));
        }
        // MVStore.openMap on a read only store creates the map in memory like any other: only writing the store
        // (`storeNow`) refuses
        self.last_map_id += 1;
        let id = self.last_map_id;
        let create_version = self.current_version;
        let mut config = String::new();
        append_map_str(&mut config, "name", name);
        if create_version != 0 {
            append_map_long(&mut config, "createVersion", create_version);
        }
        for (k, v) in extra_config {
            append_map_str(&mut config, k, v);
        }
        self.meta_put(&format!("{META_MAP}{}", jstring::to_hex_string(id)), &config)?;
        self.meta_put(&format!("{META_NAME}{name}"), &jstring::to_hex_string(id))?;
        self.meta_changed = true;
        let mut state = MapState::new(id, key_type, value_type, Arc::new(Page::empty_leaf(id)), create_version, 0);
        state.set_root(state.root.clone(), create_version, self.oldest_version_to_keep());
        self.maps.insert(id, state);
        Ok(MapId(id))
    }

    /// `MVStore.removeMap(map)`: drops the map's pages, its metadata and its root.
    pub fn remove_map(&mut self, map: MapId) -> Result<()> {
        self.check_open()?;
        let mut state = self.maps.remove(&map.0).ok_or_else(|| mv_error!(ERROR_CLOSED, "Map {0} is closed", map.0))?;
        let def = state.def();
        // `MVMap.clearIt` then `close`: the map is held, closed and empty, with its older roots, until the
        // versions kept have passed it (`MVStore.removeMap` keeps it in `maps` while versioning is on)
        let removed = self.remove_all_recursive(&def, &state.root);
        state.root = Arc::new(Page::empty_leaf(state.id));
        state.changed = false;
        self.removed_maps.insert(map.0, state);
        removed?;
        let name = self.map_name(map.0)?;
        let map_key = format!("{META_MAP}{}", jstring::to_hex_string(map.0));
        if self.meta_get(&map_key)?.is_some() {
            self.meta_remove(&map_key)?;
            self.meta_changed = true;
        }
        if let Some(name) = name {
            let name_key = format!("{META_NAME}{name}");
            if self.meta_get(&name_key)?.is_some() {
                self.meta_remove(&name_key)?;
                self.meta_changed = true;
            }
        }
        let root_key = format!("{META_ROOT}{}", jstring::to_hex_string(map.0));
        if self.layout_get(&root_key)?.is_some() {
            self.layout_remove(&root_key)?;
            self.meta_changed = true;
        }
        Ok(())
    }

    /// `Page.removeAllRecursive`: every saved page of the tree counts as removed; leaves are not read.
    fn remove_all_recursive(&mut self, def: &MapDef, p: &Arc<Page>) -> Result<()> {
        self.note_removed(p);
        if let PageKind::Node { children, .. } = &p.kind {
            for c in children.clone() {
                match &c.page {
                    Some(child) => self.remove_all_recursive(def, child)?,
                    None if c.pos != 0 => {
                        if is_leaf_position(c.pos) {
                            self.removed_pages.push(RemovedPage { pos: c.pos, version: self.current_version });
                        } else {
                            let child = self.read_page(def, c.pos)?;
                            self.remove_all_recursive(def, &child)?;
                        }
                    }
                    None => {}
                }
            }
        }
        Ok(())
    }

    fn state(&self, map: MapId) -> Result<&MapState> {
        self.maps.get(&map.0).ok_or_else(|| mv_error!(ERROR_CLOSED, "Map {0} is closed", map.0))
    }

    fn check_open(&self) -> Result<()> {
        if self.closed {
            return Err(mv_error!(ERROR_CLOSED, "This store is closed"));
        }
        Ok(())
    }

    /// `MVMap.get`.
    pub fn get(&self, map: MapId, key: &Datum) -> Result<Option<Datum>> {
        let s = self.state(map)?;
        let def = MapDef { id: s.id, key_type: s.key_type.clone(), value_type: s.value_type.clone() };
        if MvStore::is_rtree(&def) {
            return self.rtree_get(&def, &s.root, key);
        }
        self.get_in(&def, &s.root, key)
    }

    /// `MVMap.size`.
    pub fn size_of(&self, map: MapId) -> Result<i64> {
        Ok(self.state(map)?.root.total_count())
    }

    /// Entries in key order, starting at `from` (inclusive) or the first key.
    pub fn cursor(&self, map: MapId, from: Option<&Datum>) -> Result<Cursor<'_>> {
        let s = self.state(map)?;
        let def = MapDef { id: s.id, key_type: s.key_type.clone(), value_type: s.value_type.clone() };
        Cursor::new(self, &def, s.root.clone(), from, None, false)
    }

    /// The key and value types a map was opened with.
    pub fn map_types(&self, map: MapId) -> Result<(DataType, DataType)> {
        let s = self.state(map)?;
        Ok((s.key_type.clone(), s.value_type.clone()))
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// The current root of a map, as a snapshot (`MVMap.getRoot()` / `flushAndGetRoot()`).
    pub fn root(&self, map: MapId) -> Result<MapRoot> {
        Ok(MapRoot(self.state(map)?.root.clone()))
    }

    /// `MVMap.getRootPage().getDiskSpaceUsed(approximate)`: 0 for an in-memory store (`isPersistent()`).
    pub fn disk_space_used(&self, map: MapId, approximate: bool) -> Result<i64> {
        if matches!(self.file, Backing::Memory(_)) {
            return Ok(0);
        }
        let s = self.state(map)?;
        let def = MapDef { id: s.id, key_type: s.key_type.clone(), value_type: s.value_type.clone() };
        let root = s.root.clone();
        if approximate {
            self.disk_space_used_approximation(&def, &root, 3, false)
        } else {
            self.disk_space_used_accurate(&def, &root)
        }
    }

    /// `Page.getDiskSpaceUsedAccurate()`.
    fn disk_space_used_accurate(&self, def: &MapDef, p: &Page) -> Result<i64> {
        let mut r = p.disk_space_used as i64;
        if let PageKind::Node { children, .. } = &p.kind {
            for (i, c) in children.iter().enumerate() {
                if c.pos != 0 {
                    r += self.disk_space_used_accurate(def, &*self.child_page(def, p, i)?)?;
                }
            }
        }
        Ok(r)
    }

    /// `Page.getDiskSpaceUsedApproximation(maxLevel, f)`: below the third level, one child of more than four
    /// stands for all of them.
    fn disk_space_used_approximation(&self, def: &MapDef, p: &Page, mut max_level: i32, mut f: bool) -> Result<i64> {
        let mut r = p.disk_space_used as i64;
        if let PageKind::Node { children, .. } = &p.kind {
            let l = children.len();
            max_level -= 1;
            if max_level == 0 && l > 4 {
                let pick = if f {
                    children.iter().position(|c| c.pos != 0)
                } else {
                    children.iter().rposition(|c| c.pos != 0)
                };
                if let Some(i) = pick {
                    r += self.disk_space_used_approximation(def, &*self.child_page(def, p, i)?, max_level, f)?
                        * l as i64;
                }
            } else {
                for (i, c) in children.iter().enumerate() {
                    if c.pos != 0 {
                        r += self.disk_space_used_approximation(def, &*self.child_page(def, p, i)?, max_level, f)?;
                        f = !f;
                    }
                }
            }
        }
        Ok(r)
    }

    /// `MVMap.get(rootPage, key)`: a lookup in a snapshot.
    pub fn get_at(&self, map: MapId, root: &MapRoot, key: &Datum) -> Result<Option<Datum>> {
        let s = self.state(map)?;
        let def = MapDef { id: s.id, key_type: s.key_type.clone(), value_type: s.value_type.clone() };
        if MvStore::is_rtree(&def) {
            return self.rtree_get(&def, &root.0, key);
        }
        self.get_in(&def, &root.0, key)
    }

    /// `MVRTreeMap.getRootPage().getKey(i)`: the keys of the root page of an R-tree map (the entries of a leaf, the
    /// bounding boxes of a node's children), as `MVSpatialIndex.getEstimatedBounds` reads them.
    pub fn rtree_root_keys(&self, map: MapId) -> Result<Vec<SpatialKey>> {
        let s = self.state(map)?;
        Ok(s.root.keys.iter().filter_map(|k| if let Datum::Spatial(k) = k { Some(k.clone()) } else { None }).collect())
    }

    /// `MVMap.cursor(rootReference, from, to, reverse)`.
    pub fn cursor_at(
        &self,
        map: MapId,
        root: &MapRoot,
        from: Option<&Datum>,
        to: Option<&Datum>,
        reverse: bool,
    ) -> Result<Cursor<'_>> {
        let s = self.state(map)?;
        let def = MapDef { id: s.id, key_type: s.key_type.clone(), value_type: s.value_type.clone() };
        Cursor::new(self, &def, root.0.clone(), from, to.cloned(), reverse)
    }

    /// `MVMap.firstKey()` / `lastKey()` (`getFirstLast`).
    pub fn first_last_key(&self, map: MapId, first: bool) -> Result<Option<Datum>> {
        let s = self.state(map)?;
        let def = MapDef { id: s.id, key_type: s.key_type.clone(), value_type: s.value_type.clone() };
        let mut p = s.root.clone();
        if p.total_count() == 0 {
            return Ok(None);
        }
        loop {
            if p.is_leaf() {
                return Ok(Some(p.keys[if first { 0 } else { p.keys.len() - 1 }].clone()));
            }
            let i = if first { 0 } else { upper_bound(&def, &p) as usize - 1 };
            p = self.child_page(&def, &p, i)?;
        }
    }

    pub fn last_key(&self, map: MapId) -> Result<Option<Datum>> {
        self.first_last_key(map, false)
    }

    /// `MVMap.getMinMax(key, min, excluding)`: `floorKey` (min, inclusive), `lowerKey` (min, excluding),
    /// `ceilingKey`, `higherKey`.
    pub fn min_max_key(&self, map: MapId, key: &Datum, min: bool, excluding: bool) -> Result<Option<Datum>> {
        self.min_max_key_opt(map, Some(key), min, excluding)
    }

    /// [`MvStore::min_max_key`] with H2's `null` key, which sorts before every key (`ObjectDataType` puts `null`
    /// first): `ceilingKey(null)` and `higherKey(null)` are the first key, `floorKey(null)` and `lowerKey(null)` none.
    pub fn min_max_key_opt(
        &self,
        map: MapId,
        key: Option<&Datum>,
        min: bool,
        excluding: bool,
    ) -> Result<Option<Datum>> {
        let s = self.state(map)?;
        let def = MapDef { id: s.id, key_type: s.key_type.clone(), value_type: s.value_type.clone() };
        self.min_max_in(&def, &s.root, key, min, excluding)
    }

    fn min_max_in(
        &self,
        def: &MapDef,
        p: &Arc<Page>,
        key: Option<&Datum>,
        min: bool,
        excluding: bool,
    ) -> Result<Option<Datum>> {
        let mut x = match key {
            Some(key) => def.key_type.binary_search(key, &p.keys)?,
            None => -1,
        };
        if p.is_leaf() {
            if x < 0 {
                x = -x - if min { 2 } else { 1 };
            } else if excluding {
                x += if min { -1 } else { 1 };
            }
            if x < 0 || x >= p.keys.len() as isize {
                return Ok(None);
            }
            return Ok(Some(p.keys[x as usize].clone()));
        }
        let was_negative = x < 0;
        x += 1;
        if was_negative {
            x = -x;
        }
        loop {
            if x < 0 || x >= upper_bound(def, p) {
                return Ok(None);
            }
            let child = self.child_page(def, p, x as usize)?;
            if let Some(k) = self.min_max_in(def, &child, key, min, excluding)? {
                return Ok(Some(k));
            }
            x += if min { -1 } else { 1 };
        }
    }

    pub fn floor_key(&self, map: MapId, key: &Datum) -> Result<Option<Datum>> {
        self.min_max_key(map, key, true, false)
    }

    pub fn lower_key(&self, map: MapId, key: &Datum) -> Result<Option<Datum>> {
        self.min_max_key(map, key, true, true)
    }

    /// `MVMap.getKeyIndex(key)`: the index of the key, or `-(insertion point) - 1`; -1 for an empty map.
    pub fn key_index(&self, map: MapId, key: &Datum) -> Result<i64> {
        let s = self.state(map)?;
        let def = MapDef { id: s.id, key_type: s.key_type.clone(), value_type: s.value_type.clone() };
        self.key_index_in(&def, &s.root, key)
    }

    fn key_index_in(&self, def: &MapDef, root: &Arc<Page>, key: &Datum) -> Result<i64> {
        let mut p = root.clone();
        if p.total_count() == 0 {
            return Ok(-1);
        }
        let mut offset = 0i64;
        loop {
            let mut x = def.key_type.binary_search(key, &p.keys)?;
            if p.is_leaf() {
                if x < 0 {
                    offset = -offset;
                }
                return Ok(offset + x as i64);
            }
            let was_negative = x < 0;
            x += 1;
            if was_negative {
                x = -x;
            }
            if let PageKind::Node { children, .. } = &p.kind {
                offset += children[..x as usize].iter().map(|c| c.count).sum::<i64>();
            }
            p = self.child_page(def, &p, x as usize)?;
        }
    }

    /// `MVMap.getKey(index)`: the key at an index, or `None` outside the map.
    pub fn key_at(&self, map: MapId, index: i64) -> Result<Option<Datum>> {
        let s = self.state(map)?;
        let def = MapDef { id: s.id, key_type: s.key_type.clone(), value_type: s.value_type.clone() };
        self.key_at_in(&def, &s.root, index)
    }

    fn key_at_in(&self, def: &MapDef, root: &Arc<Page>, index: i64) -> Result<Option<Datum>> {
        if index < 0 || index >= root.total_count() {
            return Ok(None);
        }
        let mut p = root.clone();
        let mut offset = 0i64;
        loop {
            let next = match &p.kind {
                PageKind::Leaf { .. } => {
                    if index >= offset + p.keys.len() as i64 {
                        return Ok(None);
                    }
                    return Ok(Some(p.keys[(index - offset) as usize].clone()));
                }
                PageKind::Node { children, .. } => {
                    let mut found = None;
                    for (i, c) in children.iter().enumerate() {
                        if index < c.count + offset {
                            found = Some(i);
                            break;
                        }
                        offset += c.count;
                    }
                    match found {
                        None => return Ok(None),
                        Some(i) => i,
                    }
                }
            };
            p = self.child_page(def, &p, next)?;
        }
    }

    /// `MVMap.putIfAbsent`: the existing value, or `None` after storing `value`.
    pub fn put_if_absent(&mut self, map: MapId, key: Datum, value: Datum) -> Result<Option<Datum>> {
        if let Some(v) = self.get(map, &key)? {
            return Ok(Some(v));
        }
        self.put(map, key, value)
    }

    /// `MVMap.replace(key, value)`: replaces an existing value only; returns the old one.
    pub fn replace(&mut self, map: MapId, key: Datum, value: Datum) -> Result<Option<Datum>> {
        if self.get(map, &key)?.is_none() {
            return Ok(None);
        }
        self.put(map, key, value)
    }

    /// `MVMap.areValuesEqual`: H2 compares with the value type; values the type cannot compare (H2's maps of
    /// `byte[]` under `ObjectDataType` compare contents) are equal when they are the same data.
    fn values_equal(&self, map: MapId, a: &Datum, b: &Datum) -> Result<bool> {
        let (_, value_type) = self.map_types(map)?;
        Ok(a == b || matches!(value_type.compare(a, b), Ok(std::cmp::Ordering::Equal)))
    }

    /// `MVMap.replace(key, oldValue, newValue)`: replaces only if the current value equals `old`.
    pub fn replace_if(&mut self, map: MapId, key: Datum, old: &Datum, value: Datum) -> Result<bool> {
        match self.get(map, &key)? {
            Some(cur) if self.values_equal(map, &cur, old)? => {
                self.put(map, key, value)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// `MVMap.remove(key, value)`: removes only if the current value equals `value`.
    pub fn remove_if(&mut self, map: MapId, key: &Datum, value: &Datum) -> Result<bool> {
        match self.get(map, key)? {
            Some(cur) if self.values_equal(map, &cur, value)? => {
                self.remove(map, key)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// `MVStore.getStoreVersion()`: `setting.storeVersion` of the meta map, 0 if unset.
    pub fn store_version(&self) -> Result<i32> {
        self.check_open()?;
        match self.meta_get("setting.storeVersion")? {
            None => Ok(0),
            Some(x) => Ok(parse_hex_long(&x)? as i32),
        }
    }

    /// `MVStore.setStoreVersion(version)`.
    pub fn set_store_version(&mut self, version: i32) -> Result<()> {
        self.check_open()?;
        self.meta_changed = true;
        self.meta_put("setting.storeVersion", &format!("{version:x}"))
    }

    /// `MVMap.clear()`: the map becomes an empty leaf; its saved pages count as removed.
    pub fn clear(&mut self, map: MapId) -> Result<()> {
        self.check_open()?;
        self.before_write()?;
        let mut state = self.maps.remove(&map.0).ok_or_else(|| mv_error!(ERROR_CLOSED, "Map {0} is closed", map.0))?;
        let def = MapDef { id: state.id, key_type: state.key_type.clone(), value_type: state.value_type.clone() };
        let r = if state.root.total_count() == 0 && !state.root.is_saved() {
            Ok(())
        } else {
            let root = state.root.clone();
            let r = self.remove_all_recursive(&def, &root);
            state.root = Arc::new(Page::empty_leaf(state.id));
            state.changed = true;
            r
        };
        self.maps.insert(map.0, state);
        r
    }

    /// `MVStore.hasData(name)`: the map exists and has a saved root.
    pub fn has_data(&self, name: &str) -> Result<bool> {
        match self.map_id(name)? {
            None => Ok(false),
            Some(id) => Ok(self.root_pos(id)? != 0),
        }
    }

    /// `MVStore.hasMap(name)`: the map exists in the meta map.
    pub fn has_map(&self, name: &str) -> Result<bool> {
        Ok(self.map_id(name)?.is_some())
    }

    /// `MVMap.isClosed()`: the map was removed, or created after a version the store was rolled back to.
    pub fn is_map_closed(&self, map: MapId) -> bool {
        !self.maps.contains_key(&map.0)
    }

    /// `MVMap.isReadOnly()`: false for a map of the store; only a [`MapVersion`] is read-only.
    pub fn is_map_read_only(&self, _map: MapId) -> bool {
        false
    }

    /// `MVMap.openVersion(version)`: the map as it was at the end of `version` (the point right before the commit
    /// that moved the store on), read-only. Versions older than the ones kept are refused.
    pub fn open_version(&mut self, map: MapId, version: i64) -> Result<MapVersion> {
        let oldest = self.oldest_version_to_keep();
        let state = match self.maps.get_mut(&map.0) {
            Some(s) => s,
            None => {
                self.removed_maps.get_mut(&map.0).ok_or_else(|| mv_error!(ERROR_CLOSED, "Map {0} is closed", map.0))?
            }
        };
        if version < state.create_version {
            return Err(MvStoreError::illegal_argument(
                "Unknown version {0}; this map was created in version is {1}",
                &[&version, &state.create_version],
            ));
        }
        state.remove_unused_old_versions(oldest);
        // the history, newest first, the head included
        let mut chain: Vec<(&Arc<Page>, i64)> = vec![(&state.root, state.version)];
        chain.extend(state.previous.iter().map(|(r, v)| (r, *v)));
        let mut at = 0;
        while at + 1 < chain.len() && chain[at + 1].1 >= version {
            at += 1;
        }
        if at + 1 == chain.len() && version < oldest {
            return Err(MvStoreError::illegal_argument("Unknown version {0}", &[&version]));
        }
        Ok(MapVersion { def: state.def(), root: MapRoot(chain[at].0.clone()), version })
    }

    /// `get` on a version opened with [`MvStore::open_version`].
    pub fn get_version(&self, view: &MapVersion, key: &Datum) -> Result<Option<Datum>> {
        self.get_in(&view.def, &view.root.0, key)
    }

    /// `MVStore.rollback()`: back to the beginning of the current version, forgetting uncommitted changes.
    pub fn rollback(&mut self) -> Result<()> {
        self.rollback_to(self.current_version)
    }

    /// `MVStore.rollbackTo(version)`: back to the beginning of `version`. All later changes, stored or not, are
    /// forgotten and the maps created later are closed; a rollback to a version before the last stored one is
    /// persisted at once (the older chunk becomes the last). Version 0 removes all data.
    pub fn rollback_to(&mut self, version: i64) -> Result<()> {
        // H2 sets the current version first, so `isKnownVersion` only ever refuses a negative one
        self.current_version = version;
        self.check_open()?;
        if version < 0 {
            return Err(MvStoreError::illegal_argument("Unknown version {0}", &[&version]));
        }
        if self.oldest_version_in_use > version {
            self.oldest_version_in_use = version;
        }
        if self.file.is_file() {
            self.check_writable()?;
            self.file_rollback_to(version)?;
        }
        let oldest = self.oldest_version_to_keep();

        let mut meta = self.meta.clone();
        if !meta.rollback_root(version, oldest) {
            let root = self.read_or_create_root(&meta.def())?;
            meta.set_root(root, version - 1, oldest);
            meta.set_write_version(version, oldest);
        }
        meta.changed = false;
        self.meta = meta;
        self.meta_changed = false;

        let mut all: Vec<(MapState, bool)> = std::mem::take(&mut self.maps).into_values().map(|m| (m, false)).collect();
        all.extend(std::mem::take(&mut self.removed_maps).into_values().map(|m| (m, true)));
        for (mut m, removed) in all {
            if m.create_version >= version {
                // closed for good
                continue;
            }
            let unwound = m.version >= version && !m.previous.is_empty();
            if !m.rollback_root(version, oldest) {
                let root = self.read_or_create_root(&m.def())?;
                m.set_root(root, version, oldest);
            }
            m.changed = false;
            if removed && !unwound {
                self.removed_maps.insert(m.id, m);
            } else {
                self.maps.insert(m.id, m);
            }
        }
        self.removed_pages.clear();
        self.on_version_change(version);
        Ok(())
    }

    /// The root page `FileStore.getRootPos(id)` names in the layout map, or an empty leaf (`readOrCreateRootPage`).
    fn read_or_create_root(&self, def: &MapDef) -> Result<Arc<Page>> {
        let pos = self.root_pos(def.id)?;
        if pos == 0 { Ok(Arc::new(Page::empty_leaf(def.id))) } else { self.read_page(def, pos) }
    }

    /// `FileStore.rollbackTo`: the layout map and the chunks go back to the newest chunk of `version` or older.
    fn file_rollback_to(&mut self, version: i64) -> Result<()> {
        let keep = if version == 0 {
            // special case: remove all data
            let meta_id = self.layout_get(META_ID_KEY)?;
            self.layout.set_initial_root(Arc::new(Page::empty_leaf(0)), INITIAL_VERSION);
            self.layout.changed = false;
            if let Some(id) = meta_id {
                self.layout_put(META_ID_KEY, &id)?;
            }
            None
        } else {
            let newest = self.chunks.borrow().values().filter(|c| c.version <= version).max_by_key(|c| c.id).cloned();
            if newest.is_none() && !self.chunks.borrow().is_empty() {
                return Err(MvStoreError::illegal_argument("Unknown version {0}", &[&version]));
            }
            newest
        };
        if let Some(keep) = keep {
            // setLastChunk(keep), which also reads the layout map of that chunk, then adjustStoreToLastChunk
            self.set_last_chunk(Some(keep))?;
            self.store_header.insert(HDR_CLEAN.into(), MapValue::Int(1));
            self.write_store_header()?;
            self.read_store_header()?;
        }
        self.removed_pages.clear();
        self.page_cache.borrow_mut().clear();
        self.toc_cache.borrow_mut().clear();
        Ok(())
    }

    /// `MVStore.renameMap(map, newName)`.
    pub fn rename_map(&mut self, map: MapId, new_name: &str) -> Result<()> {
        self.check_open()?;
        let id = map.0;
        let old_name = self.map_name(id)?;
        if let Some(old_name) = old_name {
            if old_name != new_name {
                let id_hex = jstring::to_hex_string(id);
                let name_key = format!("{META_NAME}{new_name}");
                match self.meta_get(&name_key)? {
                    None => self.meta_put(&name_key, &id_hex)?,
                    Some(existing) if existing == id_hex => {}
                    Some(_) => {
                        return Err(crate::mvstore::MvStoreError::illegal_argument(
                            "A map named {0} already exists",
                            &[&new_name],
                        ));
                    }
                }
                // MVMap.asString(newName) (+ TMVMap's key / val): name, createVersion, type, key, val
                let map_key = format!("{META_MAP}{id_hex}");
                let config = parse_map(&self.meta_get(&map_key)?.unwrap_or_default())?;
                let mut out = String::new();
                append_map_str(&mut out, "name", new_name);
                for k in ["createVersion", "type", "key", "val"] {
                    if let Some(v) = config.get(k) {
                        append_map_str(&mut out, k, v);
                    }
                }
                self.meta_put(&map_key, &out)?;
                self.meta_remove(&format!("{META_NAME}{old_name}"))?;
                self.meta_changed = true;
            }
        }
        Ok(())
    }

    /// All entries in key order.
    pub fn entries(&self, map: MapId) -> Result<Vec<(Datum, Datum)>> {
        self.cursor(map, None)?.collect()
    }

    /// `MVMap.put`: returns the old value.
    pub fn put(&mut self, map: MapId, key: Datum, value: Datum) -> Result<Option<Datum>> {
        self.check_open()?;
        self.before_write()?;
        let mut state = self.maps.remove(&map.0).ok_or_else(|| mv_error!(ERROR_CLOSED, "Map {0} is closed", map.0))?;
        let r = if matches!(state.key_type, DataType::Spatial(_)) {
            self.rtree_operate(&mut state, &key, rtree_ops::RtDecision::Put(value))
        } else {
            self.put_in(&mut state, key, value)
        };
        self.register_unsaved_memory(state.volatile);
        self.maps.insert(map.0, state);
        r
    }

    /// `MVMap.remove`: returns the old value.
    pub fn remove(&mut self, map: MapId, key: &Datum) -> Result<Option<Datum>> {
        self.check_open()?;
        self.before_write()?;
        let mut state = self.maps.remove(&map.0).ok_or_else(|| mv_error!(ERROR_CLOSED, "Map {0} is closed", map.0))?;
        let r = if matches!(state.key_type, DataType::Spatial(_)) {
            self.rtree_operate(&mut state, key, rtree_ops::RtDecision::Remove)
        } else {
            self.remove_in(&mut state, key)
        };
        self.register_unsaved_memory(state.volatile);
        self.maps.insert(map.0, state);
        r
    }

    fn check_writable(&self) -> Result<()> {
        self.check_open()?;
        if self.config.read_only {
            return Err(mv_error!(ERROR_WRITING_FAILED, "This store is read-only"));
        }
        Ok(())
    }

    // ------------------------------------------------------------------------------------------------------
    // B-tree operations

    fn get_in(&self, def: &MapDef, root: &Arc<Page>, key: &Datum) -> Result<Option<Datum>> {
        let mut p = root.clone();
        loop {
            let index = def.key_type.binary_search(key, &p.keys)?;
            match &p.kind {
                PageKind::Leaf { values } => {
                    return Ok(if index >= 0 { Some(values[index as usize].clone()) } else { None });
                }
                PageKind::Node { .. } => {
                    let i = if index < 0 { (-index - 1) as usize } else { index as usize + 1 };
                    p = self.child_page(def, &p, i)?;
                }
            }
        }
    }

    /// `Page.getChildPage`.
    fn child_page(&self, def: &MapDef, p: &Page, index: usize) -> Result<Arc<Page>> {
        match &p.kind {
            PageKind::Node { children, .. } => {
                let c = &children[index];
                match &c.page {
                    Some(page) => Ok(page.clone()),
                    None => self.read_page(def, c.pos),
                }
            }
            PageKind::Leaf { .. } => Err(mv_error!(ERROR_INTERNAL, "Leaf has no children")),
        }
    }

    /// Path of (node, child index) from the root to the leaf where `key` belongs.
    fn find_path(&self, def: &MapDef, root: &Arc<Page>, key: &Datum) -> Result<(Vec<(Page, usize)>, Page, isize)> {
        let mut path = Vec::new();
        let mut p: Page = (**root).clone();
        loop {
            let index = def.key_type.binary_search(key, &p.keys)?;
            if p.is_leaf() {
                return Ok((path, p, index));
            }
            let i = if index < 0 { (-index - 1) as usize } else { index as usize + 1 };
            let child = (*self.child_page(def, &p, i)?).clone();
            path.push((p, i));
            p = child;
        }
    }

    /// Records the removal of a saved page that a copy-on-write edit replaces.
    fn note_removed(&mut self, p: &Page) {
        if p.is_saved() {
            let version =
                if p.map_id == 0 && self.layout_version_lags { self.current_version - 1 } else { self.current_version };
            self.removed_pages.push(RemovedPage { pos: p.pos, version });
        }
    }

    /// `Page.removePage`: a dropped unsaved page takes its memory back out of the unsaved memory.
    fn account_dropped(&mut self, p: &Page) {
        if !p.is_saved() && p.total_count() > 0 {
            self.mem_delta -= estimate_memory(p) as i64;
        }
    }

    fn unsaved_copy(&mut self, p: Page) -> Page {
        self.note_removed(&p);
        if p.is_saved() || p.total_count() == 0 {
            // the copy is new unsaved memory; an unsaved page being edited again is already counted (but an empty
            // one, which H2's `removePage` does not take back)
            self.mem_delta += estimate_memory(&p) as i64;
        }
        Page { pos: 0, page_no: -1, disk_space_used: 0, ..p }
    }

    /// `MVMap.operate` with `DecisionMaker.PUT`.
    fn put_in(&mut self, state: &mut MapState, key: Datum, value: Datum) -> Result<Option<Datum>> {
        let def = MapDef { id: state.id, key_type: state.key_type.clone(), value_type: state.value_type.clone() };
        let (mut path, leaf, index) = self.find_path(&def, &state.root, &key)?;
        let mut p = self.unsaved_copy(leaf);
        for (node, _) in path.iter_mut() {
            let n = std::mem::replace(node, Page::empty_leaf(0));
            *node = self.unsaved_copy(n);
        }
        let old;
        if index >= 0 {
            if let PageKind::Leaf { values } = &mut p.kind {
                old = Some(std::mem::replace(&mut values[index as usize], value));
            } else {
                unreachable!()
            }
        } else {
            old = None;
            let at = (-index - 1) as usize;
            // `Page.insertLeaf`: `insertKey` and the value, each with its pointer, at the map's estimated sizes
            self.mem_delta += (2 * MEMORY_POINTER
                + estimate_memory_avg(&mut state.avg_key, datum_size(&key, true))
                + estimate_memory_avg(&mut state.avg_val, datum_size(&value, false))) as i64;
            p.keys.insert(at, key);
            if let PageKind::Leaf { values } = &mut p.kind {
                values.insert(at, value);
            }
            // split while too large
            loop {
                let key_count = p.key_count();
                // `max_page_size() == usize::MAX` (in-memory maps) can never be exceeded: skip summing the page
                let too_big = key_count > self.config.keys_per_page
                    || (self.max_page_size() != usize::MAX
                        && estimate_memory(&p) > self.max_page_size()
                        && key_count > if p.is_leaf() { 1 } else { 2 });
                if !too_big {
                    break;
                }
                let at = key_count >> 1;
                let k = p.keys[at].clone();
                let total_count = p.total_count();
                let was_leaf = p.is_leaf();
                let right = split(&mut p, at);
                // H2's `Page.split` and `insertNode`: the new page, and in the parent the key (a split node's key
                // only moves up) and the reference to the new page
                let key_memory =
                    if was_leaf { estimate_memory_avg(&mut state.avg_key, datum_size(&k, true)) + MEMORY_POINTER } else { 0 };
                self.mem_delta += if was_leaf { PAGE_LEAF_MEMORY } else { PAGE_NODE_MEMORY } as i64;
                match path.pop() {
                    None => {
                        // a new root with two children
                        self.mem_delta += (PAGE_NODE_MEMORY + 2 * PAGE_MEMORY_CHILD + key_memory) as i64;
                        let children = vec![
                            ChildRef { pos: 0, count: p.total_count(), page: Some(Arc::new(p)) },
                            ChildRef { pos: 0, count: right.total_count(), page: Some(Arc::new(right)) },
                        ];
                        p = Page {
                            map_id: state.id,
                            pos: 0,
                            page_no: -1,
                            disk_space_used: 0,
                            keys: vec![k],
                            kind: PageKind::Node { children, total_count },
                        };
                        break;
                    }
                    Some((mut parent, i)) => {
                        self.mem_delta += (key_memory + PAGE_MEMORY_CHILD) as i64;
                        // parent.setChild(index, split); parent.insertNode(index, k, c)
                        if let PageKind::Node { children, total_count } = &mut parent.kind {
                            let left_count = p.total_count();
                            let right_count = right.total_count();
                            *total_count += right_count + left_count - children[i].count;
                            children[i] = ChildRef { pos: 0, count: right_count, page: Some(Arc::new(right)) };
                            children.insert(i, ChildRef { pos: 0, count: left_count, page: Some(Arc::new(p)) });
                        }
                        parent.keys.insert(i, k);
                        p = parent;
                        continue;
                    }
                }
            }
        }
        state.root = Arc::new(self.replace_page(path, p));
        state.changed = true;
        Ok(old)
    }

    /// `MVMap.replacePage`: rebuilds the path above `p` with the new child pages and counts.
    fn replace_page(&self, path: Vec<(Page, usize)>, mut p: Page) -> Page {
        for (mut parent, i) in path.into_iter().rev() {
            if let PageKind::Node { children, total_count } = &mut parent.kind {
                let count = p.total_count();
                *total_count += count - children[i].count;
                children[i] = ChildRef { pos: 0, count, page: Some(Arc::new(p)) };
            }
            p = parent;
        }
        p
    }

    /// `MVMap.operate` with `DecisionMaker.REMOVE`.
    fn remove_in(&mut self, state: &mut MapState, key: &Datum) -> Result<Option<Datum>> {
        let def = MapDef { id: state.id, key_type: state.key_type.clone(), value_type: state.value_type.clone() };
        let (mut path, leaf, index) = self.find_path(&def, &state.root, key)?;
        if index < 0 {
            return Ok(None);
        }
        let index = index as usize;
        let old = match &leaf.kind {
            PageKind::Leaf { values } => values[index].clone(),
            _ => unreachable!(),
        };
        let mut p;
        if leaf.total_count() == 1 && !path.is_empty() {
            self.account_dropped(&leaf);
            // the leaf becomes empty: drop it from its parent (H2 walks up past nodes left without keys)
            self.note_removed(&leaf);
            let mut key_count;
            let mut node_index;
            loop {
                let (node, i) = path.pop().expect("non-empty");
                node_index = i;
                key_count = node.key_count();
                p = node;
                if !(key_count == 0 && !path.is_empty()) {
                    break;
                }
                self.note_removed(&p);
                self.account_dropped(&p);
            }
            if key_count <= 1 {
                if key_count == 1 {
                    let other = self.child_page(&def, &p, 1 - node_index)?;
                    self.note_removed(&p);
                    self.account_dropped(&p);
                    let other = (*other).clone();
                    state.root = Arc::new(self.replace_page_keep(path, other));
                } else {
                    self.note_removed(&p);
                    self.account_dropped(&p);
                    state.root = Arc::new(self.replace_page(path, Page::empty_leaf(state.id)));
                }
                state.changed = true;
                return Ok(Some(old));
            }
            let mut node = self.unsaved_copy(p);
            // Page.remove(index) on a node: drops the key (index, or index - 1 for the last child) and the child
            if let PageKind::Node { children, total_count } = &mut node.kind {
                *total_count -= children[node_index].count;
                children.remove(node_index);
            }
            let key_index = if node_index == key_count { node_index - 1 } else { node_index };
            node.keys.remove(key_index);
            let mut new_path = Vec::new();
            for (n, i) in path {
                new_path.push((self.unsaved_copy(n), i));
            }
            state.root = Arc::new(self.replace_page(new_path, node));
            state.changed = true;
            return Ok(Some(old));
        }
        // `Page.remove` with memory estimation: the page's average share per key goes
        self.mem_delta -= (estimate_memory(&leaf) / leaf.key_count()) as i64;
        p = self.unsaved_copy(leaf);
        p.keys.remove(index);
        if let PageKind::Leaf { values } = &mut p.kind {
            values.remove(index);
        }
        let mut new_path = Vec::new();
        for (n, i) in path.drain(..) {
            new_path.push((self.unsaved_copy(n), i));
        }
        state.root = Arc::new(self.replace_page(new_path, p));
        state.changed = true;
        Ok(Some(old))
    }

    /// Like `replace_page` when `p` may be a saved page kept as it is (its position stays valid).
    fn replace_page_keep(&mut self, path: Vec<(Page, usize)>, p: Page) -> Page {
        let mut new_path = Vec::new();
        for (n, i) in path {
            new_path.push((self.unsaved_copy(n), i));
        }
        let mut child = p;
        for (mut parent, i) in new_path.into_iter().rev() {
            if let PageKind::Node { children, total_count } = &mut parent.kind {
                let count = child.total_count();
                *total_count += count - children[i].count;
                let pos = if child.is_saved() { child.pos } else { 0 };
                children[i] = ChildRef { pos, count, page: Some(Arc::new(child)) };
            }
            child = parent;
        }
        child
    }

    // ------------------------------------------------------------------------------------------------------
    // reading pages

    /// `FileStore.getChunk(pos)`.
    fn get_chunk(&self, chunk_id: i32) -> Result<Chunk> {
        if let Some(c) = self.chunks.borrow().get(&chunk_id) {
            return Ok(c.clone());
        }
        let s = self
            .layout_get(&Chunk::meta_key(chunk_id))?
            .ok_or_else(|| mv_error!(ERROR_CHUNK_NOT_FOUND, "Chunk {0} not found", chunk_id))?;
        let c = Chunk::from_string(&s)?;
        if !c.is_allocated() {
            return Err(mv_error!(ERROR_FILE_CORRUPT, "Chunk {0} is invalid", chunk_id));
        }
        self.chunks.borrow_mut().insert(c.id, c.clone());
        Ok(c)
    }

    /// `FileStore.readPage(map, pos)`.
    fn read_page(&self, def: &MapDef, pos: i64) -> Result<Arc<Page>> {
        if !super::data_utils::is_page_saved(pos) {
            return Err(mv_error!(ERROR_FILE_CORRUPT, "Position 0"));
        }
        if let Some(p) = self.page_cache.borrow().get(pos) {
            if p.map_id == def.id {
                return Ok(p.clone());
            }
        }
        let chunk = self.get_chunk(get_page_chunk_id(pos))?;
        let page_offset = get_page_offset(pos);
        let bytes = self.read_buffer_for_page(&chunk, page_offset, pos)?;
        let page = Page::read(&bytes, pos, def.id, &def.key_type, &def.value_type, &mut self.compressors.borrow_mut())
            .map_err(|e| {
                if e.code == ERROR_FILE_CORRUPT {
                    e
                } else {
                    mv_error!(
                        ERROR_FILE_CORRUPT,
                        "Unable to read the page at position 0x{0}, chunk {1}, offset 0x{3}",
                        format!("{:x}", pos as u64),
                        chunk.as_string(),
                        format!("{:x}", page_offset),
                        e
                    )
                }
            });
        let page = match page {
            Ok(p) => p,
            Err(e) if self.config.recovery_mode => {
                let _ = e;
                Page::empty_leaf(def.id)
            }
            Err(e) => return Err(e),
        };
        let page = Arc::new(page);
        self.page_cache.borrow_mut().insert(pos, page.clone(), bytes.len());
        Ok(page)
    }

    /// `Chunk.readBufferForPage`.
    fn read_buffer_for_page(&self, chunk: &Chunk, offset: i32, pos: i64) -> Result<Vec<u8>> {
        let mut file_pos = chunk.block * BLOCK_SIZE;
        let max_pos = file_pos + chunk.len as i64 * BLOCK_SIZE;
        file_pos += offset as i64;
        if file_pos < 0 {
            return Err(mv_error!(
                ERROR_FILE_CORRUPT,
                "Negative position {0}; p={1}, c={2}",
                file_pos,
                pos,
                chunk.as_string()
            ));
        }
        let mut length = get_page_max_length(pos) as i64;
        if length == PAGE_LARGE as i64 {
            let head = self.read_fully(file_pos, 4)?;
            length = i32::from_be_bytes([head[0], head[1], head[2], head[3]]) as i64 + 4;
        }
        let length = (max_pos - file_pos).min(length);
        if length < 0 {
            return Err(mv_error!(
                ERROR_FILE_CORRUPT,
                "Illegal page length {0} reading at {1}; max pos {2} ",
                length,
                file_pos,
                max_pos
            ));
        }
        self.read_fully(file_pos, length as usize)
    }

    /// `FileStore.getToC(chunk)`.
    fn get_toc(&self, chunk: &Chunk) -> Result<Option<Arc<Vec<i64>>>> {
        if chunk.toc_pos == 0 {
            return Ok(None);
        }
        if let Some(t) = self.toc_cache.borrow().get(&chunk.id) {
            return Ok(Some(t.clone()));
        }
        let bytes = self.read_fully(chunk.block * BLOCK_SIZE + chunk.toc_pos as i64, chunk.page_count as usize * 8)?;
        let toc = Arc::new(chunk.parse_toc(&bytes)?);
        self.toc_cache.borrow_mut().insert(chunk.id, toc.clone());
        Ok(Some(toc))
    }

    /// `FileStore.calculatePageNo`.
    fn calculate_page_no(&self, pos: i64) -> Result<i32> {
        let chunk = self.get_chunk(get_page_chunk_id(pos))?;
        let Some(toc) = self.get_toc(&chunk)? else { return Ok(-1) };
        let offset = get_page_offset(pos);
        let mut low: isize = 0;
        let mut high: isize = toc.len() as isize - 1;
        while low <= high {
            let mid = (low + high) >> 1;
            let mid_val = get_page_offset(toc[mid as usize]);
            if mid_val < offset {
                low = mid + 1;
            } else if mid_val > offset {
                high = mid - 1;
            } else {
                return Ok(mid as i32);
            }
        }
        Ok(-1)
    }

    // ------------------------------------------------------------------------------------------------------
    // writing

    pub fn time_absolute(&mut self) -> i64 {
        let mut now = now_millis();
        if self.last_time_absolute != 0 && now < self.last_time_absolute {
            now = self.last_time_absolute;
        } else {
            self.last_time_absolute = now;
        }
        now
    }

    fn time_since_creation(&mut self) -> i64 {
        if let Some(t) = FIXED_TIME_SINCE_CREATION.with(|c| c.get()) {
            return t;
        }
        (self.time_absolute() - self.creation_time).max(0)
    }

    /// `MVStore.hasUnsavedChanges`.
    pub fn has_unsaved_changes(&self) -> bool {
        self.meta_changed
            || self.meta.changed
            // `FileStore.hasChangesSince(lastStoredVersion)`: the layout map counts once a version was stored
            || (self.layout.changed && self.current_version - 1 > INITIAL_VERSION)
            || self.maps.values().any(|m| m.changed)
    }

    /// `MVStore.commit()`: writes a new chunk when anything changed; returns the new version, or -1.
    pub fn commit(&mut self) -> Result<i64> {
        self.check_open()?;
        if !self.has_unsaved_changes() {
            return Ok(INITIAL_VERSION);
        }
        if self.config.read_only {
            return Err(mv_error!(ERROR_WRITING_FAILED, "This store is read-only"));
        }
        self.current_version += 1;
        let version = self.current_version;
        if let Backing::Memory(_) = self.file {
            // `MVStore.store` without a `fileStore` (a `mem:` database): `setWriteVersion` only. Nothing is
            // serialized, so a commit costs the same however many it follows and the store does not grow by a chunk
            // per commit.
            self.set_write_version_all(version);
            self.on_version_change(version);
            for m in self.maps.values_mut() {
                m.changed = false;
            }
            self.meta.changed = false;
            self.meta_changed = false;
            self.layout.changed = false;
            self.removed_pages.clear();
            return Ok(version);
        }
        // `MVStore.store`: `dropUnusedChunks` edits the layout map before `layout.setWriteVersion(version)`
        self.layout_version_lags = true;
        self.last_commit_time = self.time_since_creation();
        let r = self.drop_unused_chunks().and_then(|_| {
            // `MVStore.storeNow`: a failure writing the chunk is a panic, `panic(e)` and then `closeImmediately()`
            // when the store lock is released: the store is closed without writing anything more, and every later
            // call finds it closed
            self.store_now(version).inspect_err(|_| self.closed = true)
        });
        self.layout_version_lags = false;
        r?;
        // some pages might have been changed in the meantime in H2 (other threads); here nothing is left unsaved
        self.unsaved_memory = 0;
        self.mem_delta = 0;
        self.save_needed = false;
        Ok(version)
    }

    /// `FileStore.serializeAndStore` + `storeBuffer` + `RandomAccessStore.writeChunk`.
    fn store_now(&mut self, version: i64) -> Result<()> {
        let mut time = self.time_since_creation();
        let previous_chunk =
            if self.last_chunk_id != 0 { self.chunks.borrow().get(&self.last_chunk_id).cloned() } else { None };
        if let Some(p) = &previous_chunk {
            time = time.max(p.time);
        }
        let chunk_id = self.find_new_chunk_id()?;
        self.layout_version_lags = true;
        let mut c = Chunk::new(chunk_id)?;
        c.time = time;
        c.version = version;

        let mut buff = WriteBuffer::from_pool(std::mem::take(&mut self.write_pool));
        let header_length = c.estimate_header_size();
        buff.set_position(header_length);
        c.next = header_length as i64;
        let mut ser = Serializer { toc: Vec::new() };

        // changed maps, then meta (MVStore.collectChangedMapRoots)
        self.set_write_version_all(version);
        let mut ids: Vec<i32> =
            self.maps.iter().filter(|(_, m)| m.changed && m.create_version < version && !m.volatile).map(|(id, _)| *id).collect();
        ids.sort();
        let mut changed_roots: Vec<(i32, bool)> = ids.into_iter().map(|id| (id, false)).collect();
        if self.meta.changed || self.meta_changed {
            changed_roots.push((self.meta.id, true));
        }
        for (id, is_meta) in changed_roots {
            let mut state = if is_meta { self.meta.clone() } else { self.maps[&id].clone() };
            let key = format!("{META_ROOT}{}", jstring::to_hex_string(id));
            if state.root.total_count() == 0 {
                self.layout_remove(&key)?;
                // an empty root is not saved; it stays an unsaved empty leaf
            } else {
                let unsaved = state.root.clone();
                let root = self.write_unsaved_recursive(&mut buff, &mut ser, &mut c, &state, unsaved.clone())?;
                state.replace_saved_root(&unsaved, &root);
                state.root = root;
                let pos = state.root.pos;
                self.layout_put(&key, &format!("{:x}", pos as u64))?;
            }
            state.changed = false;
            if is_meta {
                self.meta = state;
            } else {
                self.maps.insert(id, state);
            }
        }

        self.accept_chunk_occupancy_changes(c.time, version)?;
        if let Some(p) = &previous_chunk {
            // the previous chunk's metadata was only embedded in the chunk itself so far
            if self.layout_get(&Chunk::meta_key(p.id))?.is_none() {
                let p = self.chunks.borrow().get(&p.id).cloned().expect("registered");
                self.layout_put(&Chunk::meta_key(p.id), &p.as_string())?;
            }
        }
        // `layout.setWriteVersion(version)`
        self.layout_version_lags = false;
        self.accept_chunk_occupancy_changes(c.time, version)?;
        self.on_version_change(version);

        // the layout map is written last; its root goes into the chunk header
        let layout_state = self.layout.clone();
        let layout_root = if layout_state.root.is_saved() {
            layout_state.root.clone()
        } else {
            self.write_unsaved_recursive(&mut buff, &mut ser, &mut c, &layout_state, layout_state.root.clone())?
        };
        c.layout_root_pos = layout_root.pos;
        self.layout.root = layout_root;
        self.layout.changed = false;
        c.map_id = self.last_map_id;
        c.toc_pos = buff.position() as i32;
        for &t in &ser.toc {
            buff.put_long(t);
        }
        let chunk_length = buff.position() as i32;
        let length = round_up_int(chunk_length + FOOTER_LENGTH as i32, BLOCK_SIZE as i32);
        buff.set_limit(length as usize);
        c.len = length / BLOCK_SIZE as i32;
        self.toc_cache.borrow_mut().insert(c.id, Arc::new(ser.toc.clone()));

        // allocate space (RandomAccessStore.allocateChunkSpace)
        let reserved_low = self.reserved_low;
        let reserved_high = if self.reserved_high > 0 {
            self.reserved_high
        } else if self.reuse_space {
            0
        } else {
            self.free_space.after_last_block()
        };
        let file_pos = self.free_space.allocate(length as i64, reserved_low, reserved_high);
        // calculate and set the likely next position
        c.next = if reserved_low > 0 || reserved_high == reserved_low {
            self.free_space.predict_allocation(c.len as usize, 0, 0)
        } else {
            // just after this chunk
            0
        };
        c.block = file_pos / BLOCK_SIZE;

        buff.set_position(0);
        c.write_chunk_header(&mut buff, header_length)?;
        buff.set_position(length as usize - FOOTER_LENGTH);
        buff.put_bytes(&c.footer_bytes());
        let image = buff.as_slice().to_vec();
        // `FileStore.releaseWriteBuffer`: kept for the next chunk unless it outgrew 4 MiB
        let pooled = buff.into_pool();
        self.write_pool = if pooled.len() <= 4 * 1024 * 1024 { pooled } else { Vec::new() };
        self.write_fully(file_pos, &image)?;

        // RandomAccessStore.writeChunk
        let store_at_end_of_file = file_pos + image.len() as i64 >= self.size();
        let should_write_store_header = self.should_write_store_header(&c, store_at_end_of_file)?;
        self.chunks.borrow_mut().insert(c.id, c.clone());
        self.last_chunk = Some(c);
        if should_write_store_header {
            self.write_store_header()?;
        }
        if !store_at_end_of_file {
            self.shrink_if_possible(1)?;
        }
        self.meta_changed = false;
        Ok(())
    }

    /// `FileStore.findNewChunkId`.
    fn find_new_chunk_id(&mut self) -> Result<i32> {
        loop {
            self.last_chunk_id += 1;
            let new_chunk_id = self.last_chunk_id & chunk::MAX_ID;
            if new_chunk_id == self.last_chunk_id {
                return Ok(new_chunk_id);
            }
            if !self.chunks.borrow().contains_key(&new_chunk_id) {
                return Ok(new_chunk_id);
            }
        }
    }

    /// `Page.writeUnsavedRecursive`: pre-order, a node before its children, child positions patched afterwards.
    fn write_unsaved_recursive(
        &mut self,
        buff: &mut WriteBuffer,
        ser: &mut Serializer,
        c: &mut Chunk,
        def: &MapState,
        page: Arc<Page>,
    ) -> Result<Arc<Page>> {
        if page.is_saved() {
            return Ok(page);
        }
        let mut p = (*page).clone();
        let page_no = ser.toc.len() as i32;
        let (start, page_length, page_type, children_pos) = {
            let mut comps = self.compressors.borrow_mut();
            p.write(buff, page_no, &def.key_type, &def.value_type, self.config.compression_level, &mut comps)?
        };
        // PageSerializationManager.getPagePosition
        let toc_element = compose_toc_element(def.id, start as i32, page_length, page_type);
        ser.toc.push(toc_element);
        let page_pos = compose_page_pos(c.id, start as i32, page_length, page_type);
        let check = get_check_value(c.id) ^ get_check_value(start as i32) ^ get_check_value(page_length);
        buff.put_int_at(start, page_length).put_short_at(start + 4, check);
        p.pos = page_pos;
        p.page_no = page_no;
        let decoded = get_page_max_length(page_pos);
        p.disk_space_used = if decoded != PAGE_LARGE { decoded } else { page_length };
        c.account_for_written_page(decoded, false);
        if let PageKind::Node { children, .. } = &mut p.kind {
            let mut new_children = Vec::with_capacity(children.len());
            for child in children.iter() {
                match &child.page {
                    Some(cp) if !cp.is_saved() => {
                        let written = self.write_unsaved_recursive(buff, ser, c, def, cp.clone())?;
                        new_children.push(ChildRef { pos: written.pos, count: child.count, page: None });
                    }
                    Some(cp) => new_children.push(ChildRef { pos: cp.pos, count: child.count, page: None }),
                    None => new_children.push(child.clone()),
                }
            }
            *children = new_children;
            let old = buff.position();
            buff.set_position(children_pos);
            p.write_children(buff, false);
            buff.set_position(old);
        }
        let p = Arc::new(p);
        self.page_cache.borrow_mut().insert(p.pos, p.clone(), page_length as usize);
        Ok(p)
    }

    /// `FileStore.acceptChunkOccupancyChanges`.
    fn accept_chunk_occupancy_changes(&mut self, time: i64, version: i64) -> Result<()> {
        if self.last_chunk.is_none() {
            self.removed_pages.clear();
            return Ok(());
        }
        loop {
            let (ready, rest): (Vec<RemovedPage>, Vec<RemovedPage>) =
                self.removed_pages.drain(..).partition(|r| r.version < version);
            self.removed_pages = rest;
            if ready.is_empty() {
                return Ok(());
            }
            let mut modified = Vec::new();
            for rpi in ready {
                let chunk_id = get_page_chunk_id(rpi.pos);
                let page_no = self.calculate_page_no(rpi.pos)?;
                let mut chunks = self.chunks.borrow_mut();
                if let Some(chunk) = chunks.get_mut(&chunk_id) {
                    chunk.account_for_removed_page(page_no, get_page_max_length(rpi.pos), false, time, rpi.version);
                    if !modified.contains(&chunk_id) {
                        modified.push(chunk_id);
                    }
                }
            }
            for id in modified {
                let c = self.chunks.borrow().get(&id).cloned().expect("present");
                self.layout_put(&Chunk::meta_key(id), &c.as_string())?;
            }
        }
    }

    /// `FileStore.dropUnusedChunks`: frees chunks without live pages once they are older than the retention time
    /// and no kept version needs them.
    fn drop_unused_chunks(&mut self) -> Result<()> {
        let oldest_version_to_keep = (self.current_version - self.config.versions_to_keep).max(INITIAL_VERSION + 1);
        let time = self.time_since_creation();
        let retention = self.config.retention_time;
        let last_id = self.last_chunk.as_ref().map(|c| c.id);
        let mut dead: Vec<Chunk> = self
            .chunks
            .borrow()
            .values()
            .filter(|c| {
                !c.is_live()
                    && Some(c.id) != last_id
                    && (retention < 0 || c.time + retention <= time)
                    && c.unused_at_version < oldest_version_to_keep
            })
            .cloned()
            .collect();
        dead.sort_by_key(|c| c.id);
        for c in dead {
            self.chunks.borrow_mut().remove(&c.id);
            self.toc_cache.borrow_mut().remove(&c.id);
            if self.layout_get(&Chunk::meta_key(c.id))?.is_some() {
                self.layout_remove(&Chunk::meta_key(c.id))?;
                self.meta_changed = true;
            }
            if c.is_allocated() {
                self.free_space.free(c.block * BLOCK_SIZE, c.len as i64 * BLOCK_SIZE);
            }
        }
        Ok(())
    }

    /// `RandomAccessStore.shouldWriteStoreHeader`.
    fn should_write_store_header(&mut self, c: &Chunk, store_at_end_of_file: bool) -> Result<bool> {
        let mut write = false;
        if !store_at_end_of_file {
            match &self.last_chunk {
                None => write = true,
                Some(chunk) if chunk.next != c.block => write = true,
                Some(chunk) => {
                    let header_version = self.header_long(HDR_VERSION, 0)?;
                    if chunk.version - header_version > 20 {
                        write = true;
                    } else {
                        let mut chunk_id = self.header_long(HDR_CHUNK, 0)? as i32;
                        while !write && chunk_id <= chunk.id {
                            write = !self.chunks.borrow().contains_key(&chunk_id);
                            chunk_id += 1;
                        }
                    }
                }
            }
        }
        if self.store_header.remove(HDR_CLEAN).is_some() {
            write = true;
        }
        Ok(write)
    }

    /// `RandomAccessStore.writeStoreHeader`: the header map twice, in blocks 0 and 1.
    fn write_store_header(&mut self) -> Result<()> {
        if let Some(c) = &self.last_chunk {
            self.store_header.insert(HDR_BLOCK.into(), MapValue::Long(c.block));
            self.store_header.insert(HDR_CHUNK.into(), MapValue::Int(c.id));
            self.store_header.insert(HDR_VERSION.into(), MapValue::Long(c.version));
        }
        let mut buff = String::with_capacity(112);
        let map: HashMap<String, MapValue> = self.store_header.clone().into_iter().collect();
        append_map_sorted(&mut buff, &map);
        let checksum = get_fletcher32(buff.as_bytes(), 0, buff.len());
        append_map_int(&mut buff, HDR_FLETCHER, checksum);
        buff.push('\n');
        let bytes = buff.into_bytes();
        let mut header = vec![0u8; 2 * BLOCK_SIZE as usize];
        header[..bytes.len()].copy_from_slice(&bytes);
        header[BLOCK_SIZE as usize..BLOCK_SIZE as usize + bytes.len()].copy_from_slice(&bytes);
        self.write_fully(0, &header)
    }

    /// `RandomAccessStore.shrinkIfPossible`.
    fn shrink_if_possible(&mut self, min_percent: i64) -> Result<()> {
        if self.config.read_only {
            return Ok(());
        }
        let end = self.free_space.last_free();
        let file_size = self.size();
        if end >= file_size {
            return Ok(());
        }
        if min_percent > 0 && file_size - end < BLOCK_SIZE {
            return Ok(());
        }
        let saved_percent = 100 - (end * 100 / file_size);
        if saved_percent < min_percent {
            return Ok(());
        }
        self.sync()?;
        self.truncate(end)
    }

    /// `MVStore.close()`: commits, writes the clean-shutdown mark and releases the file.
    pub fn close(mut self) -> Result<()> {
        self.close_inner()
    }

    fn close_inner(&mut self) -> Result<()> {
        self.close_with(0)
    }

    fn close_with(&mut self, allowed_compaction_time: i64) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        if !self.config.read_only {
            self.config.retention_time = 0;
            self.commit()?;
            if allowed_compaction_time > 0 && self.file.is_file() {
                // FileStore.stop(allowedCompactionTime)
                self.compact_store(self.config.auto_compact_fill_rate, allowed_compaction_time, 16 * 1024 * 1024)?;
            }
            // FileStore.writeCleanShutdown
            self.shrink_if_possible(0)?;
            self.store_header.insert(HDR_CLEAN.into(), MapValue::Int(1));
            self.write_store_header()?;
            self.sync()?;
        }
        self.closed = true;
        Ok(())
    }

    /// `MVStore.close()` on a store another thread still holds (H2's `close()` is an instance method): commits,
    /// writes the clean-shutdown mark and releases the file; the store stays, closed, and every later call that needs
    /// it open fails with `ERROR_CLOSED`. Closing a closed store does nothing.
    pub fn close_in_place(&mut self) -> Result<()> {
        self.close_inner()
    }

    /// `MVStore.closeImmediately()`: releases the file without writing anything.
    pub fn close_immediately(mut self) {
        self.closed = true;
    }
}

impl Drop for MvStore {
    fn drop(&mut self) {
        // like H2, a store that is dropped without close() is left as a crash would leave it
        self.closed = true;
        match &self.file {
            Backing::File(f) => unlock_in_process(f),
            Backing::Encrypted(f) => unlock_in_process(f.base()),
            Backing::Memory(_) => {}
            #[cfg(feature = "fault-injection")]
            Backing::Custom(_) => {}
        }
    }
}

/// Key/value types and id of a map, for reading its pages.
#[derive(Clone, Debug)]
pub struct MapDef {
    pub id: i32,
    pub key_type: DataType,
    pub value_type: DataType,
}

struct Serializer {
    toc: Vec<i64>,
}

/// The comparator `readStoreHeader` sorts candidate chunks with: newest version first, then lower block.
fn chunk_comparator(one: &Chunk, two: &Chunk) -> std::cmp::Ordering {
    two.version.cmp(&one.version).then(one.block.cmp(&two.block))
}

/// `Page.split(at)` on an unsaved page: `p` keeps `[0, at)`, the returned page gets the rest (for nodes the key at
/// `at` moves up).
fn split(p: &mut Page, at: usize) -> Page {
    match &mut p.kind {
        PageKind::Leaf { values } => {
            let b_keys = p.keys.split_off(at);
            let b_values = values.split_off(at);
            Page {
                map_id: p.map_id,
                pos: 0,
                page_no: -1,
                disk_space_used: 0,
                keys: b_keys,
                kind: PageKind::Leaf { values: b_values },
            }
        }
        PageKind::Node { children, total_count } => {
            let b_keys = p.keys.split_off(at + 1);
            p.keys.truncate(at);
            let b_children = children.split_off(at + 1);
            let a_total: i64 = children.iter().map(|c| c.count).sum();
            *total_count = a_total;
            let b_total = b_children.iter().map(|c| c.count).sum();
            Page {
                map_id: p.map_id,
                pos: 0,
                page_no: -1,
                disk_space_used: 0,
                keys: b_keys,
                kind: PageKind::Node { children: b_children, total_count: b_total },
            }
        }
    }
}

/// `Page.PAGE_LEAF_MEMORY` / `PAGE_NODE_MEMORY`: what an empty page costs (`MEMORY_OBJECT` 24, `MEMORY_POINTER` 8,
/// `MEMORY_ARRAY` 24, and the fields).
const PAGE_LEAF_MEMORY: usize = 24 + 2 * 8 + 24 + 17 + 8 + 24;
const PAGE_NODE_MEMORY: usize = 24 + 2 * 8 + 24 + 17 + 8 + 24 + 8;
const MEMORY_POINTER: usize = 8;
/// What a node pays per child: the pointer in `children` and `Page.PAGE_MEMORY_CHILD` (`MEMORY_POINTER` + two
/// longs) for its `PageReference`.
const PAGE_MEMORY_CHILD: usize = MEMORY_POINTER + MEMORY_POINTER + 16;

/// `Page.getMemory` as far as the data types are ported: the page's own cost, `MEMORY_POINTER` and the type's
/// `getMemory` per key and value, `PAGE_MEMORY_CHILD` per child. It decides when a page splits and what counts as
/// unsaved memory. Not exactly H2's: H2 samples sizes (`MemoryEstimator`) and its `getMemory` of the types this
/// port stores as `Datum`s that are not `Object`s is a stand-in (`datum_size`), so split points and unsaved
/// memory differ from H2's; the files stay valid for H2 either way.
fn estimate_memory(p: &Page) -> usize {
    let mut size = 0usize;
    for k in &p.keys {
        size += datum_size(k, true) + MEMORY_POINTER;
    }
    if let PageKind::Leaf { values } = &p.kind {
        size += PAGE_LEAF_MEMORY;
        for v in values {
            size += datum_size(v, false) + MEMORY_POINTER;
        }
    } else if let PageKind::Node { children, .. } = &p.kind {
        size += PAGE_NODE_MEMORY + children.len() * PAGE_MEMORY_CHILD;
    }
    size
}

/// `MemoryEstimator.estimateMemory(stats, type, data)`: the memory of `data` as the sliding-window average of the
/// sizes seen so far (`mem` is `dataType.getMemory(data)`), not its own size.
fn estimate_memory_avg(stats: &mut u64, mem: usize) -> usize {
    const SKIP_SUM_SHIFT: u32 = 8;
    const COUNTER_MASK: i64 = (1 << SKIP_SUM_SHIFT) - 1;
    const SKIP_SUM_MASK: u64 = 0xFFFF;
    const INIT_BIT: u64 = 1 << 24;
    const WINDOW_SHIFT: u32 = 8;
    const MAGNITUDE_LIMIT: u32 = WINDOW_SHIFT - 1;
    const WINDOW_SIZE: i64 = 1 << WINDOW_SHIFT;
    const WINDOW_HALF_SIZE: i64 = WINDOW_SIZE >> 1;
    const SUM_SHIFT: u32 = 32;

    let stats_data = *stats;
    let mut counter = (stats_data & COUNTER_MASK as u64) as i64;
    let mut skip_sum = ((stats_data >> SKIP_SUM_SHIFT) & SKIP_SUM_MASK) as i64;
    let mut initialized = stats_data & INIT_BIT;
    let mut sum = (stats_data >> SUM_SHIFT) as i64;
    // `initialized == 0 || counter-- == 0`
    let calculate = if initialized == 0 {
        true
    } else {
        let zero = counter == 0;
        counter -= 1;
        zero
    };
    if calculate {
        let mut delta = ((mem as i64) << WINDOW_SHIFT) - sum;
        if initialized == 0 {
            counter += 1;
            if counter == WINDOW_SIZE {
                initialized = INIT_BIT;
            }
            sum = (sum * counter + delta + (counter >> 1)) / counter;
        } else {
            let mut abs_delta = delta.abs();
            let mut magnitude = 0u32;
            while abs_delta < sum && magnitude < MAGNITUDE_LIMIT {
                magnitude += 1;
                abs_delta <<= 1;
            }
            sum += ((delta >> (MAGNITUDE_LIMIT - magnitude)) + 1) >> 1;
            counter = ((1i64 << magnitude) - 1) & COUNTER_MASK;
            delta = (counter << WINDOW_SHIFT) - skip_sum;
            skip_sum += (delta + WINDOW_HALF_SIZE) >> WINDOW_SHIFT;
        }
    }
    let updated = ((sum as u64) << SUM_SHIFT) | initialized | ((skip_sum as u64) << SKIP_SUM_SHIFT) | counter as u64;
    *stats = updated;
    (updated >> (SUM_SHIFT + WINDOW_SHIFT)) as usize
}

/// `DataType.getMemory(obj)`: for `ObjectDataType`'s types H2's numbers (`Integer` 24, `String` `24 + 2 * length`,
/// arrays `(64 + elements) * 2`); `StringDataType` too; the rest a stand-in.
fn datum_size(d: &Datum, is_key: bool) -> usize {
    match d {
        Datum::Str(s) => 24 + 2 * s.chars().map(|c| c.len_utf16()).sum::<usize>(),
        Datum::Long(_) => 8,
        Datum::Bytes(b) => b.len(),
        Datum::Object(o) => java_object_size(o),
        // `SpatialDataType.getMemory`: 40 + dimensions * 4
        Datum::Spatial(k) => 40 + k.min_max.len() * 2,
        // `ValueDataType.getMemory`
        Datum::Value(v) => value_memory(v),
        Datum::Row(r) => row_memory(r, is_key),
        // `VersionedValueType.getMemory`: the object, the operation id and two pointers, the current value and,
        // while an operation is open, the committed one
        Datum::Versioned(v) => {
            let mut size = 24 + 8 + 2 * MEMORY_POINTER;
            if let Some(c) = &v.current {
                size += datum_size(c, is_key);
            }
            if v.operation_id != 0 {
                if let Some(c) = &v.committed {
                    size += datum_size(c, is_key);
                }
            }
            size
        }
        // still a stand-in: undo records, LOB metadata and references, the type registry's entries
        _ => 64,
    }
}

/// `RowDataType.getMemory` = `SearchRow.getMemory`. A row that is a map key is an index key
/// (`RowFactory.createRow()` with `indexes`): `SimpleRowValue` for one indexed column (`MEMORY_ROW` + the value),
/// `Sparse` (a `DefaultRow` of one slot per indexed column) for more. A row that is a value is the table's
/// `DefaultRow`: `MEMORY_ROW + MEMORY_ARRAY + 8 * columns` + its values.
fn row_memory(r: &crate::value::SearchRow, is_key: bool) -> usize {
    const MEMORY_ROW: usize = 40;
    const MEMORY_ARRAY: usize = 24;
    // allocation-free: this runs per key of the page on every leaf insert's split check
    let (count, sum) = r.values.iter().flatten().fold((0usize, 0usize), |(n, s), v| (n + 1, s + value_memory(v)));
    if is_key && count == 1 {
        MEMORY_ROW + sum
    } else if is_key {
        MEMORY_ROW + MEMORY_ARRAY + count * MEMORY_POINTER + sum
    } else {
        MEMORY_ROW + MEMORY_ARRAY + r.values.len() * MEMORY_POINTER + sum
    }
}

/// `Value.getMemory()` of H2 2.3.230 (Java 11, no compressed oops): 24 unless a class overrides it.
fn value_memory(v: &Value) -> usize {
    fn digits(unscaled: &[u8]) -> Option<usize> {
        if unscaled.len() > 16 {
            return None;
        }
        let negative = unscaled.first().is_some_and(|b| b & 0x80 != 0);
        let mut buf = if negative { [0xffu8; 16] } else { [0u8; 16] };
        buf[16 - unscaled.len()..].copy_from_slice(unscaled);
        let n = i128::from_be_bytes(buf).unsigned_abs();
        Some(n.to_string().len())
    }
    match v {
        Value::Null | Value::Boolean(_) | Value::Tinyint(_) => 0,
        Value::Varchar(s) | Value::VarcharIgnorecase(s) | Value::Char(s) => {
            2 * s.chars().map(|c| c.len_utf16()).sum::<usize>() + 94
        }
        Value::Varbinary(b) | Value::Binary(b) | Value::JavaObject(b) => b.len() + 24,
        Value::Numeric { unscaled, .. } => digits(unscaled).map_or(64, |d| d + 120),
        Value::Decfloat { unscaled, special, .. } => {
            if *special != 0 {
                32
            } else {
                digits(unscaled).map_or(64, |d| d + 120)
            }
        }
        Value::TimeTz { .. } | Value::Timestamp { .. } | Value::Uuid { .. } => 32,
        Value::TimestampTz { .. } => 40,
        Value::Interval { .. } => 48,
        Value::Enum { .. } => 120,
        Value::Geometry(b) => b.len() * 20 + 24,
        Value::Json(b) => b.len() + 96,
        Value::Array(a) | Value::Row(a) => 72 + a.len() * MEMORY_POINTER + a.iter().map(value_memory).sum::<usize>(),
        // LOBs: `LobData.getMemory`, not ported
        Value::Blob { .. } | Value::Clob { .. } => 64,
        _ => 24,
    }
}

fn java_object_size(o: &JavaObject) -> usize {
    match o {
        JavaObject::Null => 0,
        JavaObject::Integer(_) => 24,
        JavaObject::Long(_) => 30,
        JavaObject::Bytes(b) => (64 + b.len()) * 2,
        JavaObject::String(s) => 24 + 2 * s.chars().map(|c| c.len_utf16()).sum::<usize>(),
        JavaObject::Array(a) => (64 + a.iter().map(java_object_size).sum::<usize>()) * 2,
    }
}

/// An old version of a map, opened read-only with [`MvStore::open_version`] (`MVMap.openVersion`). It keeps the
/// version's root, so it stays readable however the store moves on.
#[derive(Clone, Debug)]
pub struct MapVersion {
    def: MapDef,
    root: MapRoot,
    version: i64,
}

impl MapVersion {
    /// `MVMap.size()`.
    pub fn size(&self) -> i64 {
        self.root.total_count()
    }

    /// `MVMap.isReadOnly()`: always true.
    pub fn is_read_only(&self) -> bool {
        true
    }

    /// `MVMap.getVersion()`: the version that was asked for.
    pub fn version(&self) -> i64 {
        self.version
    }

    /// The root, for `MvStore::cursor_at` and `get_at`.
    pub fn root(&self) -> &MapRoot {
        &self.root
    }
}

/// A snapshot of a map: the root page at some moment (`RootReference.root`). Pages are immutable, so a snapshot
/// stays valid while the map changes.
#[derive(Clone, Debug)]
pub struct MapRoot(pub(crate) Arc<Page>);

impl MapRoot {
    /// Whether two snapshots are the same version of the tree.
    pub fn same(&self, other: &MapRoot) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// `RootReference.getTotalCount()`.
    pub fn total_count(&self) -> i64 {
        self.0.total_count()
    }
}

/// `org.h2.mvstore.Cursor`: iterates over a tree in ascending or descending order from `from` (inclusive; the
/// first / last key if `None`) up to `to` (inclusive, unbounded if `None`), loading pages on demand.
pub struct Cursor<'a> {
    store: &'a MvStore,
    def: MapDef,
    /// `CursorPos` chain, root first: (page, index).
    stack: Vec<(Arc<Page>, isize)>,
    to: Option<Datum>,
    reverse: bool,
    done: bool,
}

/// `Cursor.upperBound`.
fn upper_bound(def: &MapDef, p: &Page) -> isize {
    match &p.kind {
        PageKind::Leaf { .. } => p.keys.len() as isize,
        // `MVRTreeMap.getChildPageCount`: the raw count minus the empty last reference
        PageKind::Node { children, .. } if MvStore::is_rtree(def) => children.len() as isize - 1,
        PageKind::Node { children, .. } => children.len() as isize,
    }
}

impl<'a> Cursor<'a> {
    fn new(
        store: &'a MvStore,
        def: &MapDef,
        root: Arc<Page>,
        from: Option<&Datum>,
        to: Option<Datum>,
        reverse: bool,
    ) -> Result<Self> {
        // Cursor.traverseDown
        let mut stack = Vec::new();
        let mut page = root;
        match from {
            Some(key) => {
                // CursorPos.traverseDown
                while !page.is_leaf() {
                    let mut index = def.key_type.binary_search(key, &page.keys)? + 1;
                    if index < 0 {
                        index = -index;
                    }
                    let child = store.child_page(def, &page, index as usize)?;
                    stack.push((page, index));
                    page = child;
                }
                let index = def.key_type.binary_search(key, &page.keys)?;
                stack.push((page, index));
            }
            None => {
                // Page.getPrependCursorPos / getAppendCursorPos
                while !page.is_leaf() {
                    let index = if reverse { upper_bound(def, &page) - 1 } else { 0 };
                    let child = store.child_page(def, &page, index as usize)?;
                    stack.push((page, index));
                    page = child;
                }
                let index = if reverse { -(page.keys.len() as isize) - 1 } else { 0 };
                stack.push((page, index));
            }
        }
        if let Some((_, index)) = stack.last_mut() {
            if *index < 0 {
                *index = !*index;
                if reverse {
                    *index -= 1;
                }
            }
        }
        Ok(Cursor { store, def: def.clone(), stack, to, reverse, done: false })
    }

    /// `Cursor.skip(n)` (named apart from `Iterator::skip`): below 10 steps one by one; otherwise takes the next
    /// key's index and moves to the key `n` further on through the root (`getKeyIndex` / `getKey` / `traverseDown`).
    pub fn skip_ahead(&mut self, n: i64) -> Result<()> {
        if n < 10 {
            let mut n = n;
            while n > 0 {
                n -= 1;
                if self.advance()?.is_none() {
                    break;
                }
            }
            return Ok(());
        }
        let Some((key, _)) = self.advance()? else {
            return Ok(());
        };
        let root = self.stack[0].0.clone();
        let index = self.store.key_index_in(&self.def, &root, &key)?;
        let last = self.store.key_at_in(&self.def, &root, index + if self.reverse { -n } else { n })?;
        let moved = Cursor::new(self.store, &self.def, root, last.as_ref(), self.to.clone(), self.reverse)?;
        self.stack = moved.stack;
        self.done = false;
        Ok(())
    }

    /// `Cursor.hasNext` + `next` + `getValue`.
    fn advance(&mut self) -> Result<Option<(Datum, Datum)>> {
        if self.done {
            return Ok(None);
        }
        let increment: isize = if self.reverse { -1 } else { 1 };
        loop {
            let Some((page, index)) = self.stack.last().cloned() else {
                self.done = true;
                return Ok(None);
            };
            let mut found = None;
            if if self.reverse { index < 0 } else { index >= upper_bound(&self.def, &page) } {
                self.stack.pop();
                if self.stack.is_empty() {
                    self.done = true;
                    return Ok(None);
                }
            } else {
                let mut page = page;
                let mut index = index;
                while !page.is_leaf() {
                    page = self.store.child_page(&self.def, &page, index as usize)?;
                    index = if self.reverse { upper_bound(&self.def, &page) - 1 } else { 0 };
                    self.stack.push((page.clone(), index));
                }
                if if self.reverse { index >= 0 } else { (index as usize) < page.keys.len() } {
                    let key = page.keys[index as usize].clone();
                    if let Some(to) = &self.to {
                        let c = self.def.key_type.compare(&key, to)?;
                        let signum: isize = match c {
                            std::cmp::Ordering::Less => -1,
                            std::cmp::Ordering::Equal => 0,
                            std::cmp::Ordering::Greater => 1,
                        };
                        if signum == increment {
                            self.done = true;
                            return Ok(None);
                        }
                    }
                    if let PageKind::Leaf { values } = &page.kind {
                        found = Some((key, values[index as usize].clone()));
                    }
                }
            }
            if let Some((_, i)) = self.stack.last_mut() {
                *i += increment;
            }
            if found.is_some() {
                return Ok(found);
            }
        }
    }
}

impl Iterator for Cursor<'_> {
    type Item = Result<(Datum, Datum)>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.advance() {
            Ok(Some(e)) => Some(Ok(e)),
            Ok(None) => None,
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

/// Exposed for tests: whether `pos` is a leaf position.
pub fn is_leaf(pos: i64) -> bool {
    is_leaf_position(pos)
}
