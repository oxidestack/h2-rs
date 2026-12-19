//! A file layer for the SQL engine's database file, for tests that need a fault-injecting or in-memory file system
//! (cargo feature `fault-injection`, which no build of Keycloak enables): H2's `FilePathUnstable`, `FilePathMem`
//! (`memFS:`) and `FilePathReorderWrites`, `docs/upstream-tests.md` area 11.
//!
//! H2 resolves a database name such as `unstable:memFS:test` through `FilePath.get`, which picks the file system by
//! the name's prefix. Here a test registers a [`FileLayer`] under a prefix; a database whose name starts with a
//! registered prefix keeps its `<name>.mv.db` store on that layer (`MvStore::open_on_file`) instead of the real file
//! system. The embedded API does not change: nothing is registered unless a test does it.

use std::io;
use std::sync::{Arc, Mutex};

use crate::mvstore::store::StoreFile;

/// One file system of the test tree: the files of the databases whose names start with its prefix.
pub trait FileLayer: Send + Sync {
    /// `FileUtils.exists(file)` for a full file name (`<name>.mv.db`).
    fn exists(&self, file: &str) -> bool;
    /// `FileUtils.open(file, "rw")`: the file, created empty when absent, and its length now.
    fn open(&self, file: &str) -> io::Result<(Box<dyn StoreFile>, i64)>;
    /// `FileUtils.delete(file)`.
    fn delete(&self, file: &str);
    /// The file's name as H2's `FilePath.toString()` spells it, which the store's error messages and
    /// IO_EXCEPTION_1 carry (`FilePathMem` puts a `/` after `memFS:`). The name itself is what the other methods take.
    fn canonical_name(&self, file: &str) -> String {
        file.to_string()
    }
    /// The whole file replaced by `data`, for what H2 writes through `FileUtils` outside the store (`SCRIPT TO`).
    fn write_file(&self, file: &str, data: &[u8]) -> io::Result<()>;
}

/// `SCRIPT TO '<name>'` and the like on a name of a registered layer: `None` when no layer has the name.
pub fn write_file(name: &str, data: &[u8]) -> Option<io::Result<()>> {
    find(name).map(|l| l.write_file(name, data))
}

static LAYERS: Mutex<Vec<(String, Arc<dyn FileLayer>)>> = Mutex::new(Vec::new());

/// `FilePath.register`: database names starting with `prefix` (such as `memFS:` or `unstable:memFS:`) live on `layer`.
/// A second registration of the same prefix replaces the first.
pub fn register(prefix: &str, layer: Arc<dyn FileLayer>) {
    let mut layers = LAYERS.lock().unwrap_or_else(|e| e.into_inner());
    layers.retain(|(p, _)| p != prefix);
    layers.push((prefix.to_string(), layer));
}

/// Forgets the layer of `prefix`; databases already open keep their file.
pub fn unregister(prefix: &str) {
    LAYERS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(p, _)| p != prefix);
}

/// The layer whose prefix `name` starts with, the longest prefix first (`unstable:memFS:` before `memFS:`).
pub fn find(name: &str) -> Option<Arc<dyn FileLayer>> {
    let layers = LAYERS.lock().unwrap_or_else(|e| e.into_inner());
    layers.iter().filter(|(p, _)| name.starts_with(p.as_str())).max_by_key(|(p, _)| p.len()).map(|(_, l)| l.clone())
}
