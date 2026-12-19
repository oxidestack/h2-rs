//! H2's fault-injecting file systems as `StoreFile` layers over memory files (`memFS:`), for the crash-safety ports
//! (`docs/upstream-tests.md` area 11): `org.h2.test.utils.FilePathUnstable` (`unstable:`) and
//! `org.h2.test.utils.FilePathReorderWrites` (`reorder:`), both verbatim in their counting and their use of
//! `java.util.Random`. Java keeps the countdown, the seed and the partial-writes flag in statics; here each `Faults`
//! value is one such set, so tests of one binary do not share them.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{Error, ErrorKind, Result};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use h2database::mvstore::store::StoreFile;

use super::JavaRandom;

type Data = Arc<Mutex<Vec<u8>>>;

/// `FilePathMem`: named files that live until deleted. A name is created on first use (`getMemoryFile`).
#[derive(Clone, Default)]
pub struct MemFs(Arc<Mutex<HashMap<String, Data>>>);

impl MemFs {
    pub fn new() -> Self {
        Self::default()
    }

    /// The file's bytes, created empty when absent.
    pub fn file(&self, name: &str) -> Data {
        self.0.lock().unwrap().entry(name.to_string()).or_default().clone()
    }

    /// `DeleteDbFiles.execute("memFS:", null, true)`: every file of the file system.
    pub fn delete_all(&self) {
        self.0.lock().unwrap().clear();
    }

    /// The file's bytes, `None` when absent.
    pub fn read(&self, name: &str) -> Option<Vec<u8>> {
        self.0.lock().unwrap().get(name).map(|d| d.lock().unwrap().clone())
    }

    /// `FileUtils.delete`.
    pub fn delete(&self, name: &str) {
        self.0.lock().unwrap().remove(name);
    }

    /// `FileUtils.exists`.
    pub fn exists(&self, name: &str) -> bool {
        self.0.lock().unwrap().contains_key(name)
    }

    pub fn len(&self, name: &str) -> usize {
        self.file(name).lock().unwrap().len()
    }
}

fn mem_read(data: &Data, buf: &mut [u8], pos: u64) -> Result<()> {
    let d = data.lock().unwrap();
    let (start, end) = (pos as usize, pos as usize + buf.len());
    if end > d.len() {
        return Err(Error::from(ErrorKind::UnexpectedEof));
    }
    buf.copy_from_slice(&d[start..end]);
    Ok(())
}

/// `FileMem.write`: a write past the end grows the file with zeros.
fn mem_write(data: &Data, bytes: &[u8], pos: u64) {
    let mut d = data.lock().unwrap();
    let (start, end) = (pos as usize, pos as usize + bytes.len());
    if d.len() < end {
        d.resize(end, 0);
    }
    d[start..end].copy_from_slice(bytes);
}

/// `FileChannel.truncate`: shrinks only.
fn mem_truncate(data: &Data, size: u64) {
    let mut d = data.lock().unwrap();
    if (d.len() as u64) > size {
        d.truncate(size as usize);
    }
}

fn io(message: &str) -> Error {
    Error::other(message.to_string())
}

/// The static state of `FilePathUnstable` / `FilePathReorderWrites`: the countdown, the partial-writes flag and the
/// random source (`setDiskFullCount` / `setPowerOffCountdown` reseed it).
pub struct FaultState {
    pub count: i32,
    /// The read countdown: the read that takes it to 0 fails once ("Disk read fail"), as a `FileChannel` wrapper of
    /// the 1337 probe did; 0 is off.
    pub read_count: i32,
    pub partial_writes: bool,
    random: JavaRandom,
}

#[derive(Clone)]
pub struct Faults(Arc<Mutex<FaultState>>);

impl Faults {
    pub fn new() -> Self {
        Faults(Arc::new(Mutex::new(FaultState { count: 0, read_count: 0, partial_writes: false, random: JavaRandom::new(1) })))
    }

    /// `setDiskFullCount(count, seed)` and `setPowerOffCountdown(count, seed)`.
    pub fn set_count(&self, count: i32, seed: i64) {
        let mut s = self.0.lock().unwrap();
        s.count = count;
        s.random.set_seed(seed);
    }

    /// Fails the n-th read from now on (once); 0 turns it off.
    pub fn set_read_count(&self, count: i32) {
        self.0.lock().unwrap().read_count = count;
    }

    fn check_read(&self) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        if s.read_count == 0 {
            return Ok(());
        }
        s.read_count -= 1;
        if s.read_count == 0 {
            return Err(io("Disk read fail"));
        }
        Ok(())
    }

    /// `getDiskFullCount()` and `getPowerOffCountdown()`.
    pub fn count(&self) -> i32 {
        self.0.lock().unwrap().count
    }

    /// `setPartialWrites`.
    pub fn set_partial_writes(&self, b: bool) {
        self.0.lock().unwrap().partial_writes = b;
    }

    fn partial_writes(&self) -> bool {
        self.0.lock().unwrap().partial_writes
    }

    /// `FilePathUnstable.checkError`: the call that takes the countdown to 0 fails ("Disk full"), once.
    fn check_unstable(&self) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        if s.count == 0 {
            return Ok(());
        }
        s.count = s.count.wrapping_sub(1);
        if s.count > 0 {
            return Ok(());
        }
        if s.count >= -1 {
            s.count -= 1;
            return Err(io("Disk full"));
        }
        Ok(())
    }

    /// `FilePathReorderWrites.checkError`: the call that takes the countdown to 0 fails, and so does every later one
    /// ("Power Failure") until the countdown is set again.
    fn check_reorder(&self) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        if s.count == 0 {
            return Ok(());
        }
        if s.count < 0 {
            return Err(io("Power Failure"));
        }
        s.count -= 1;
        if s.count == 0 {
            s.count -= 1;
            return Err(io("Power Failure"));
        }
        Ok(())
    }

    /// `getRandomSubset`: the head of `src`, of `min(4096, min(len, 1 + nextInt(len)))` bytes.
    fn random_subset<'a>(&self, src: &'a [u8]) -> &'a [u8] {
        let len = src.len();
        let n = 4096.min(len.min(1 + self.0.lock().unwrap().random.next_int(len as i32) as usize));
        &src[..n]
    }

    fn next_int(&self, bound: i32) -> i32 {
        self.0.lock().unwrap().random.next_int(bound)
    }
}

/// `FilePathUnstable`'s `FileUnstable`: every write, `truncate` and `force` first counts down to a "Disk full".
pub struct UnstableFile {
    faults: Faults,
    data: Data,
}

impl UnstableFile {
    /// `unstable:memFS:<name>` opened.
    pub fn open(fs: &MemFs, faults: &Faults, name: &str) -> Box<dyn StoreFile> {
        Box::new(UnstableFile { faults: faults.clone(), data: fs.file(name) })
    }
}

impl StoreFile for UnstableFile {
    fn read_exact_at(&self, buf: &mut [u8], pos: u64) -> Result<()> {
        self.faults.check_read()?;
        mem_read(&self.data, buf, pos)
    }

    /// `FileUtils.writeFully` over `FileUnstable.write(src, position)`: each call checks the countdown, and with
    /// partial writes takes a random head of what is left, so a failure can come between the pieces.
    fn write_all_at(&self, data: &[u8], pos: u64) -> Result<()> {
        let mut done = 0;
        while done < data.len() {
            self.faults.check_unstable()?;
            let rest = &data[done..];
            let part = if self.faults.partial_writes() { self.faults.random_subset(rest) } else { rest };
            mem_write(&self.data, part, pos + done as u64);
            done += part.len();
        }
        Ok(())
    }

    fn sync_all(&self) -> Result<()> {
        self.faults.check_unstable()
    }

    fn set_len(&self, size: u64) -> Result<()> {
        self.faults.check_unstable()?;
        mem_truncate(&self.data, size);
        Ok(())
    }
}

/// `FileWriteOperation`: a write (`buffer`) or a truncate (`None`), not yet applied to the base file.
struct WriteOp {
    time: u128,
    position: u64,
    buffer: Option<Vec<u8>>,
}

impl WriteOp {
    fn end(&self) -> u64 {
        self.position + self.buffer.as_ref().map_or(0, |b| b.len() as u64)
    }

    fn overlaps(&self, other: &WriteOp) -> bool {
        match (&self.buffer, &other.buffer) {
            (None, None) => true,
            (None, Some(_)) => self.position < other.end(),
            (Some(_), None) => self.end() > other.position,
            (Some(_), Some(_)) => self.position < other.end() && self.end() > other.position,
        }
    }

    fn apply(&self, file: &Data) {
        match &self.buffer {
            None => mem_truncate(file, self.position),
            Some(b) => mem_write(file, b, self.position),
        }
    }
}

fn now_millis() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// `FilePathReorderWrites`'s `FileReorderWrites`. Operations land in `read_base` at once (the view the store reads)
/// and in `base` (what survives a power failure) only later and out of order: when `force` is called, when a newer
/// operation overlaps, by chance (10 per cent, `Random`), or after 45 s. Dropping the file is the power failure:
/// operations not applied to `base` are lost.
pub struct ReorderFile {
    faults: Faults,
    base: Data,
    read_base: Data,
    pending: Mutex<Vec<WriteOp>>,
}

impl ReorderFile {
    /// `reorder:memFS:<name>` opened: `<name>.copy` becomes a copy of the file, the view the store reads
    /// (`FilePathReorderWrites.open`).
    pub fn open(fs: &MemFs, faults: &Faults, name: &str) -> Box<dyn StoreFile> {
        let base = fs.file(name);
        let copy = fs.file(&format!("{name}.copy"));
        let bytes = base.lock().unwrap().clone();
        *copy.lock().unwrap() = bytes;
        Box::new(ReorderFile { faults: faults.clone(), base, read_base: copy, pending: Mutex::new(Vec::new()) })
    }

    /// `FileUtils.delete("reorder:memFS:<name>")`: the file and its copy.
    pub fn delete(fs: &MemFs, name: &str) {
        fs.delete(name);
        fs.delete(&format!("{name}.copy"));
    }

    /// `addOperation`.
    fn add_operation(&self, position: u64, buffer: Option<Vec<u8>>) -> Result<()> {
        self.faults.check_reorder()?;
        let op = WriteOp { time: now_millis(), position, buffer };
        let mut pending = self.pending.lock().unwrap();
        pending.push(op);
        let last = pending.len() - 1;
        let now = pending[last].time;
        let mut i = 0;
        while i < pending.len() - 1 {
            let old = &pending[i];
            let apply_old =
                old.time + 45000 < now || old.overlaps(&pending[pending.len() - 1]) || self.faults.next_int(100) < 10;
            if apply_old {
                old.apply(&self.base);
                pending.remove(i);
            } else {
                i += 1;
            }
        }
        let last = pending.len() - 1;
        pending[last].apply(&self.read_base);
        Ok(())
    }
}

impl StoreFile for ReorderFile {
    fn read_exact_at(&self, buf: &mut [u8], pos: u64) -> Result<()> {
        mem_read(&self.read_base, buf, pos)
    }

    /// `write(src, position)`: with partial writes on and more than 2 bytes, two operations (each counts down), the
    /// first half and the rest.
    fn write_all_at(&self, data: &[u8], pos: u64) -> Result<()> {
        if self.faults.partial_writes() && data.len() > 2 {
            let len1 = data.len() / 2;
            self.add_operation(pos, Some(data[..len1].to_vec()))?;
            return self.add_operation(pos + len1 as u64, Some(data[len1..].to_vec()));
        }
        self.add_operation(pos, Some(data.to_vec()))
    }

    /// `force`: counts down, then every pending operation reaches the base file.
    fn sync_all(&self) -> Result<()> {
        self.faults.check_reorder()?;
        let mut pending = self.pending.lock().unwrap();
        for op in pending.iter() {
            op.apply(&self.base);
        }
        pending.clear();
        Ok(())
    }

    /// `implTruncate`: nothing to do when the file is not larger, else a truncate operation.
    fn set_len(&self, size: u64) -> Result<()> {
        if (self.read_base.lock().unwrap().len() as u64) <= size {
            return Ok(());
        }
        self.add_operation(size, None)
    }
}

/// The SQL engine's view of those file systems (`h2database::engine::file_layer`): register it under `memFS:` for a
/// plain memory file system (`jdbc:h2:memFS:/name`) or under `unstable:memFS:` with the `Faults` to count down
/// (`jdbc:h2:unstable:memFS:name`). Both prefixes name the same memory files: `unstable:` is dropped from a file's key.
pub struct MemLayer {
    fs: MemFs,
    faults: Option<Faults>,
}

impl MemLayer {
    pub fn plain(fs: &MemFs) -> Arc<MemLayer> {
        Arc::new(MemLayer { fs: fs.clone(), faults: None })
    }

    pub fn unstable(fs: &MemFs, faults: &Faults) -> Arc<MemLayer> {
        Arc::new(MemLayer { fs: fs.clone(), faults: Some(faults.clone()) })
    }

    fn key(file: &str) -> &str {
        file.strip_prefix("unstable:").unwrap_or(file)
    }
}

impl h2database::engine::file_layer::FileLayer for MemLayer {
    fn exists(&self, file: &str) -> bool {
        self.fs.exists(Self::key(file))
    }

    fn open(&self, file: &str) -> Result<(Box<dyn StoreFile>, i64)> {
        let key = Self::key(file);
        let size = self.fs.len(key) as i64;
        let f: Box<dyn StoreFile> = match &self.faults {
            Some(faults) => UnstableFile::open(&self.fs, faults, key),
            None => Box::new(PlainFile { data: self.fs.file(key) }),
        };
        Ok((f, size))
    }

    fn delete(&self, file: &str) {
        self.fs.delete(Self::key(file));
    }

    /// `FilePathMem.getPath`: the name after `memFS:` starts with `/` (`unstable:memFS:/t1.mv.db`).
    fn canonical_name(&self, file: &str) -> String {
        match file.find("memFS:") {
            Some(i) if !file[i + 6..].starts_with('/') => format!("{}/{}", &file[..i + 6], &file[i + 6..]),
            _ => file.to_string(),
        }
    }

    fn write_file(&self, file: &str, data: &[u8]) -> Result<()> {
        *self.fs.file(Self::key(file)).lock().unwrap() = data.to_vec();
        Ok(())
    }
}

/// `FileMem`: the memory file with no faults.
struct PlainFile {
    data: Data,
}

impl StoreFile for PlainFile {
    fn read_exact_at(&self, buf: &mut [u8], pos: u64) -> Result<()> {
        mem_read(&self.data, buf, pos)
    }

    fn write_all_at(&self, data: &[u8], pos: u64) -> Result<()> {
        mem_write(&self.data, data, pos);
        Ok(())
    }

    fn sync_all(&self) -> Result<()> {
        Ok(())
    }

    fn set_len(&self, size: u64) -> Result<()> {
        mem_truncate(&self.data, size);
        Ok(())
    }
}
