//! `org.h2.mvstore.StreamStore`: streams split into blocks stored in a map (`Long` key → `byte[]` block); very small
//! streams are inlined in the stream id. H2 keeps LOB data this way (`lobData`).
//!
//! The format of the binary id: an empty id is 0 bytes of data. In-place data is 0, the length (var int), then the
//! data. A stored block is 1, the block length (var int), then the key (var long). Ids concatenate to concatenate
//! the data. A large id is itself stored as a block: 2, the total length (var long), then the key of the block
//! holding the id (var long).
//!
//! H2's `StreamStore` works on any `java.util.Map<Long, byte[]>`; here that is the [`BlockMap`] trait, implemented
//! for `HashMap`, `BTreeMap` and an MVStore map ([`MvStoreBlocks`]). H2 reads from an `InputStream`, and a
//! `RuntimeException` the stream throws becomes an `IOException`; a Rust [`Read`] can only fail with an
//! `io::Error`, so that conversion has nothing to do.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read};

use super::error::{ERROR_BLOCK_NOT_FOUND, MvStoreError, Result};
use super::{DataType, Datum, MapId, MvStore};
use crate::mv_error;

/// The `Map<Long, byte[]>` a [`StreamStore`] keeps its blocks in.
pub trait BlockMap {
    fn get(&self, key: i64) -> Result<Option<Vec<u8>>>;
    fn put(&mut self, key: i64, data: Vec<u8>) -> Result<()>;
    fn remove(&mut self, key: i64) -> Result<()>;
    fn contains_key(&self, key: i64) -> Result<bool>;
    fn size(&self) -> Result<i64>;
}

impl BlockMap for HashMap<i64, Vec<u8>> {
    fn get(&self, key: i64) -> Result<Option<Vec<u8>>> {
        Ok(HashMap::get(self, &key).cloned())
    }
    fn put(&mut self, key: i64, data: Vec<u8>) -> Result<()> {
        self.insert(key, data);
        Ok(())
    }
    fn remove(&mut self, key: i64) -> Result<()> {
        HashMap::remove(self, &key);
        Ok(())
    }
    fn contains_key(&self, key: i64) -> Result<bool> {
        Ok(HashMap::contains_key(self, &key))
    }
    fn size(&self) -> Result<i64> {
        Ok(self.len() as i64)
    }
}

impl BlockMap for BTreeMap<i64, Vec<u8>> {
    fn get(&self, key: i64) -> Result<Option<Vec<u8>>> {
        Ok(BTreeMap::get(self, &key).cloned())
    }
    fn put(&mut self, key: i64, data: Vec<u8>) -> Result<()> {
        self.insert(key, data);
        Ok(())
    }
    fn remove(&mut self, key: i64) -> Result<()> {
        BTreeMap::remove(self, &key);
        Ok(())
    }
    fn contains_key(&self, key: i64) -> Result<bool> {
        Ok(BTreeMap::contains_key(self, &key))
    }
    fn size(&self) -> Result<i64> {
        Ok(self.len() as i64)
    }
}

/// An `MVMap<Long, byte[]>` of a store (`LongDataType` keys, `ByteArrayDataType` values), with the store, so that a
/// store callback can commit it.
pub struct MvStoreBlocks {
    pub store: MvStore,
    pub map: MapId,
}

impl MvStoreBlocks {
    /// `store.openMap(name)` with `Long` keys and `byte[]` values.
    pub fn open(mut store: MvStore, name: &str) -> Result<Self> {
        let map = store.open_map(name, DataType::Long, DataType::ByteArray)?;
        Ok(MvStoreBlocks { store, map })
    }
}

impl BlockMap for MvStoreBlocks {
    fn get(&self, key: i64) -> Result<Option<Vec<u8>>> {
        match self.store.get(self.map, &Datum::Long(key))? {
            Some(Datum::Bytes(b)) => Ok(Some(b)),
            None => Ok(None),
            Some(other) => Err(mv_error!(super::error::ERROR_INTERNAL, "Not a block: {0}", format!("{other:?}"))),
        }
    }
    fn put(&mut self, key: i64, data: Vec<u8>) -> Result<()> {
        self.store.put(self.map, Datum::Long(key), Datum::Bytes(data))?;
        Ok(())
    }
    fn remove(&mut self, key: i64) -> Result<()> {
        self.store.remove(self.map, &Datum::Long(key))?;
        Ok(())
    }
    fn contains_key(&self, key: i64) -> Result<bool> {
        Ok(self.store.get(self.map, &Datum::Long(key))?.is_some())
    }
    fn size(&self) -> Result<i64> {
        self.store.size_of(self.map)
    }
}

/// `onStoreCallback`: called with the map and the length of each block written.
pub type OnStore<M> = Box<dyn FnMut(&mut M, i32)>;

pub struct StreamStore<M: BlockMap> {
    map: M,
    min_block_size: i32,
    max_block_size: i32,
    next_key: i64,
    on_store: Option<OnStore<M>>,
}

/// Why [`StreamStore::put`] failed: reading the stream (the stored blocks are removed again) or writing the map
/// (H2 lets the `MVStoreException` through without cleaning up).
enum PutError {
    Io(io::Error),
    Store(MvStoreError),
}

impl From<io::Error> for PutError {
    fn from(e: io::Error) -> Self {
        PutError::Io(e)
    }
}

impl From<MvStoreError> for PutError {
    fn from(e: MvStoreError) -> Self {
        PutError::Store(e)
    }
}

/// `DataUtils.writeVarInt` to a byte buffer.
fn write_var_int(out: &mut Vec<u8>, x: i32) {
    write_var_long(out, x as u32 as i64);
}

/// `DataUtils.writeVarLong` to a byte buffer.
fn write_var_long(out: &mut Vec<u8>, x: i64) {
    let mut x = x as u64;
    while (x & !0x7f) != 0 {
        out.push((x | 0x80) as u8);
        x >>= 7;
    }
    out.push(x as u8);
}

/// A `ByteBuffer` over an id: position-based var int / var long reads.
struct IdReader<'a> {
    id: &'a [u8],
    pos: usize,
}

impl IdReader<'_> {
    fn has_remaining(&self) -> bool {
        self.pos < self.id.len()
    }
    fn get(&mut self) -> Result<u8> {
        let b = *self.id.get(self.pos).ok_or_else(|| buffer_underflow(self.id))?;
        self.pos += 1;
        Ok(b)
    }
    fn read_var_int(&mut self) -> Result<i32> {
        Ok(self.read_var_long()? as i32)
    }
    fn read_var_long(&mut self) -> Result<i64> {
        let mut r = super::data_utils::ByteReader::new(&self.id[self.pos..]);
        let x = r.read_var_long().map_err(|_| buffer_underflow(self.id))?;
        self.pos += r.position();
        Ok(x)
    }
    fn skip(&mut self, len: i32) -> Result<()> {
        let to = self.pos as i64 + len as i64;
        if len < 0 || to > self.id.len() as i64 {
            return Err(buffer_underflow(self.id));
        }
        self.pos = to as usize;
        Ok(())
    }
}

/// H2 reads the id through a `ByteBuffer`; an id cut short throws there (`BufferUnderflowException` or
/// `IllegalArgumentException` from `position`), which this reports as an illegal argument.
fn buffer_underflow(id: &[u8]) -> MvStoreError {
    MvStoreError::illegal_argument("Unsupported id {0}", &[&java_array_string(id)])
}

fn unsupported_id(id: &[u8]) -> MvStoreError {
    MvStoreError::illegal_argument("Unsupported id {0}", &[&java_array_string(id)])
}

/// `Arrays.toString(byte[])`.
fn java_array_string(id: &[u8]) -> String {
    let parts: Vec<String> = id.iter().map(|&b| (b as i8).to_string()).collect();
    format!("[{}]", parts.join(", "))
}

/// `StreamStore.read(in, target)`: fills `target` from `input` until it is full or the stream ends.
fn read_block(input: &mut dyn Read, target: &mut [u8]) -> io::Result<usize> {
    let mut copied = 0;
    while copied < target.len() {
        match input.read(&mut target[copied..]) {
            Ok(0) => break,
            Ok(n) => copied += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(copied)
}

impl<M: BlockMap> StreamStore<M> {
    /// `new StreamStore(map)`: blocks of 256 bytes up to 256 KiB.
    pub fn new(map: M) -> Self {
        Self::with_sizes(map, 256, 256 * 1024)
    }

    /// `new StreamStore(map, minBlockSize, maxBlockSize)`.
    pub fn with_sizes(map: M, min_block_size: i32, max_block_size: i32) -> Self {
        StreamStore { map, min_block_size, max_block_size, next_key: 0, on_store: None }
    }

    /// `new StreamStore(map, onStoreCallback)`.
    pub fn with_callback(map: M, on_store: OnStore<M>) -> Self {
        let mut s = Self::new(map);
        s.on_store = Some(on_store);
        s
    }

    pub fn map(&self) -> &M {
        &self.map
    }

    pub fn map_mut(&mut self) -> &mut M {
        &mut self.map
    }

    pub fn into_map(self) -> M {
        self.map
    }

    pub fn set_next_key(&mut self, next_key: i64) {
        self.next_key = next_key;
    }

    pub fn next_key(&self) -> i64 {
        self.next_key
    }

    pub fn min_block_size(&self) -> i32 {
        self.min_block_size
    }

    pub fn max_block_size(&self) -> i64 {
        self.max_block_size as i64
    }

    /// `put(in)`: stores the stream and returns its id (empty for no data). The stream is not closed. When reading
    /// the stream fails, the blocks stored so far are removed and the error is returned.
    pub fn put(&mut self, input: &mut dyn Read) -> io::Result<Vec<u8>> {
        let mut id = Vec::new();
        let mut level = 0;
        let result: std::result::Result<(), PutError> = (|| {
            while !self.put_level(&mut id, input, level)? {
                if id.len() as i32 > self.max_block_size / 2 {
                    id = self.put_indirect_id(&id)?;
                    level += 1;
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => {}
            Err(PutError::Io(e)) => {
                self.remove(&id).map_err(io::Error::other)?;
                return Err(e);
            }
            Err(PutError::Store(e)) => return Err(io::Error::other(e)),
        }
        if id.len() as i32 > self.min_block_size * 2 {
            id = self.put_indirect_id(&id).map_err(io::Error::other)?;
        }
        Ok(id)
    }

    fn put_level(&mut self, id: &mut Vec<u8>, input: &mut dyn Read, level: i32) -> std::result::Result<bool, PutError> {
        if level > 0 {
            let mut id2 = Vec::new();
            loop {
                let eof = self.put_level(&mut id2, input, level - 1)?;
                if id2.len() as i32 > self.max_block_size / 2 {
                    id2 = self.put_indirect_id(&id2)?;
                    id.extend_from_slice(&id2);
                    return Ok(eof);
                } else if eof {
                    id.extend_from_slice(&id2);
                    return Ok(true);
                }
            }
        }
        let mut buff = vec![0u8; self.max_block_size as usize];
        let len = read_block(input, &mut buff)?;
        buff.truncate(len);
        if len == 0 {
            return Ok(true);
        }
        let eof = (len as i32) < self.max_block_size;
        if (len as i32) < self.min_block_size {
            // in-place: 0, len (int), data
            id.push(0);
            write_var_int(id, len as i32);
            id.extend_from_slice(&buff);
        } else {
            // block: 1, len (int), blockId (long)
            id.push(1);
            write_var_int(id, len as i32);
            let key = self.write_block(buff)?;
            write_var_long(id, key);
        }
        Ok(eof)
    }

    fn put_indirect_id(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        let mut id = Vec::new();
        // indirect: 2, total len (long), blockId (long)
        id.push(2);
        write_var_long(&mut id, self.length(data)?);
        let key = self.write_block(data.to_vec())?;
        write_var_long(&mut id, key);
        Ok(id)
    }

    fn write_block(&mut self, data: Vec<u8>) -> Result<i64> {
        let key = self.get_and_increment_next_key()?;
        let len = data.len() as i32;
        self.map.put(key, data)?;
        if let Some(cb) = self.on_store.as_mut() {
            cb(&mut self.map, len);
        }
        Ok(key)
    }

    /// `getAndIncrementNextKey`: the next key, or the next free one by binary search up to `Long.MAX_VALUE`.
    fn get_and_increment_next_key(&mut self) -> Result<i64> {
        let key = self.next_key;
        self.next_key += 1;
        if !self.map.contains_key(key)? {
            return Ok(key);
        }
        // search the next free id using binary search
        let (mut low, mut high) = (key, i64::MAX);
        while low < high {
            let x = ((low as u64 + high as u64) >> 1) as i64;
            if self.map.contains_key(x)? {
                low = x + 1;
            } else {
                high = x;
            }
        }
        self.next_key = low + 1;
        Ok(low)
    }

    /// `getMaxBlockKey(id)`: the key of the biggest block, or -1 for inline data.
    pub fn max_block_key(&self, id: &[u8]) -> Result<i64> {
        let mut max_key = -1;
        let mut r = IdReader { id, pos: 0 };
        while r.has_remaining() {
            match r.get()? {
                0 => {
                    // in-place: 0, len (int), data
                    let len = r.read_var_int()?;
                    r.skip(len)?;
                }
                1 => {
                    // block: 1, len (int), blockId (long)
                    r.read_var_int()?;
                    let k = r.read_var_long()?;
                    max_key = max_key.max(k);
                }
                2 => {
                    // indirect: 2, total len (long), blockId (long)
                    r.read_var_long()?;
                    let k2 = r.read_var_long()?;
                    max_key = k2;
                    // H2 passes the block on unchecked; a missing one fails there with a NullPointerException
                    let inner =
                        self.map.get(k2)?.ok_or_else(|| mv_error!(ERROR_BLOCK_NOT_FOUND, "Block {0} not found", k2))?;
                    // recurse
                    let m = self.max_block_key(&inner)?;
                    if m >= 0 {
                        max_key = max_key.max(m);
                    }
                }
                _ => return Err(unsupported_id(id)),
            }
        }
        Ok(max_key)
    }

    /// `remove(id)`: removes all stored blocks of the id.
    pub fn remove(&mut self, id: &[u8]) -> Result<()> {
        let mut r = IdReader { id, pos: 0 };
        while r.has_remaining() {
            match r.get()? {
                0 => {
                    // in-place: 0, len (int), data
                    let len = r.read_var_int()?;
                    r.skip(len)?;
                }
                1 => {
                    // block: 1, len (int), blockId (long)
                    r.read_var_int()?;
                    let k = r.read_var_long()?;
                    self.map.remove(k)?;
                }
                2 => {
                    // indirect: 2, total len (long), blockId (long)
                    r.read_var_long()?;
                    let k2 = r.read_var_long()?;
                    // recurse
                    let inner =
                        self.map.get(k2)?.ok_or_else(|| mv_error!(ERROR_BLOCK_NOT_FOUND, "Block {0} not found", k2))?;
                    self.remove(&inner)?;
                    self.map.remove(k2)?;
                }
                _ => return Err(unsupported_id(id)),
            }
        }
        Ok(())
    }

    /// `toString(id)`: the id in readable form.
    pub fn id_to_string(id: &[u8]) -> String {
        let mut buff = String::new();
        let mut r = IdReader { id, pos: 0 };
        let mut length = 0i64;
        while r.has_remaining() {
            let part = (|| -> Result<String> {
                Ok(match r.get()? {
                    0 => {
                        // in-place: 0, len (int), data
                        let len = r.read_var_int()?;
                        r.skip(len)?;
                        length += len as i64;
                        format!("data len={len}")
                    }
                    1 => {
                        // block: 1, len (int), blockId (long)
                        let len = r.read_var_int()?;
                        length += len as i64;
                        let block = r.read_var_long()?;
                        format!("block {block} len={len}")
                    }
                    2 => {
                        // indirect: 2, total len (long), blockId (long)
                        let len = r.read_var_int()?;
                        length += r.read_var_long()?;
                        let block = r.read_var_long()?;
                        format!("indirect block {block} len={len}")
                    }
                    _ => "error".to_string(),
                })
            })();
            match part {
                Ok(p) => buff.push_str(&p),
                Err(_) => break,
            }
            buff.push_str(", ");
        }
        buff.push_str(&format!("length={length}"));
        buff
    }

    /// `length(id)`: the number of data bytes, from the id alone (no map reads).
    pub fn length(&self, id: &[u8]) -> Result<i64> {
        id_length(id)
    }

    /// `isInPlace(id)`: whether the id itself holds all the data (no map reads).
    pub fn is_in_place(&self, id: &[u8]) -> Result<bool> {
        let mut r = IdReader { id, pos: 0 };
        while r.has_remaining() {
            if r.get()? != 0 {
                return Ok(false);
            }
            let len = r.read_var_int()?;
            r.skip(len)?;
        }
        Ok(true)
    }

    /// `get(id)`: a stream over the data of the id.
    pub fn get(&self, id: &[u8]) -> Result<Stream<'_, M>> {
        Ok(Stream { store: self, length: id_length(id)?, id: id.to_vec(), id_pos: 0, buffer: None, skip: 0, pos: 0 })
    }

    /// `getBlock(key)`.
    fn block(&self, key: i64) -> Result<Vec<u8>> {
        self.map.get(key)?.ok_or_else(|| mv_error!(ERROR_BLOCK_NOT_FOUND, "Block {0} not found", key))
    }
}

fn id_length(id: &[u8]) -> Result<i64> {
    let mut r = IdReader { id, pos: 0 };
    let mut length = 0i64;
    while r.has_remaining() {
        match r.get()? {
            0 => {
                // in-place: 0, len (int), data
                let len = r.read_var_int()?;
                r.skip(len)?;
                length += len as i64;
            }
            1 => {
                // block: 1, len (int), blockId (long)
                length += r.read_var_int()? as i64;
                r.read_var_long()?;
            }
            2 => {
                // indirect: 2, total len (long), blockId (long)
                length += r.read_var_long()?;
                r.read_var_long()?;
            }
            _ => return Err(unsupported_id(id)),
        }
    }
    Ok(length)
}

/// The `IOException` a [`Stream`] read fails with when a block is missing: "Block not found in id …", caused by the
/// store's `MVStoreException`.
#[derive(Debug)]
pub struct BlockNotFound {
    pub message: String,
    pub cause: MvStoreError,
}

impl std::fmt::Display for BlockNotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BlockNotFound {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// `StreamStore.Stream`: reads the data of an id, loading blocks as it goes.
pub struct Stream<'a, M: BlockMap> {
    store: &'a StreamStore<M>,
    /// `idBuffer`: the id still to read (an indirect block's id replaces the part read so far).
    id: Vec<u8>,
    id_pos: usize,
    /// `buffer`: the current block, and the position in it.
    buffer: Option<(Vec<u8>, usize)>,
    skip: i64,
    length: i64,
    pos: i64,
}

impl<M: BlockMap> Stream<'_, M> {
    /// `read()`: the next byte, or -1 at the end.
    pub fn read_byte(&mut self) -> io::Result<i32> {
        let mut b = [0u8; 1];
        let len = self.read(&mut b)?;
        Ok(if len == 0 { -1 } else { b[0] as i32 })
    }

    /// `skip(n)`: skips up to `n` bytes, returns how many.
    pub fn skip(&mut self, n: i64) -> i64 {
        let mut n = (self.length - self.pos).min(n);
        if n == 0 {
            return 0;
        }
        if let Some((data, p)) = self.buffer.as_mut() {
            // ByteArrayInputStream.skip
            let s = ((data.len() - *p) as i64).min(n);
            if s > 0 {
                *p += s as usize;
                n = s;
            } else {
                self.buffer = None;
                self.skip += n;
            }
        } else {
            self.skip += n;
        }
        self.pos += n;
        n
    }

    /// `close()`.
    pub fn close(&mut self) {
        self.buffer = None;
        self.id_pos = self.id.len();
        self.pos = self.length;
    }

    fn next_buffer(&mut self) -> Result<Option<(Vec<u8>, usize)>> {
        loop {
            let mut r = IdReader { id: &self.id, pos: self.id_pos };
            if !r.has_remaining() {
                return Ok(None);
            }
            let tag = r.get()?;
            match tag {
                0 => {
                    let len = r.read_var_int()?;
                    if self.skip >= len as i64 {
                        self.skip -= len as i64;
                        r.skip(len)?;
                        self.id_pos = r.pos;
                        continue;
                    }
                    let p = r.pos + self.skip as usize;
                    let l = (len as i64 - self.skip) as usize;
                    r.pos = p;
                    r.skip(l as i32)?;
                    self.id_pos = r.pos;
                    // ByteArrayInputStream(array, p, l); H2 does not reset skip here
                    return Ok(Some((self.id[p..p + l].to_vec(), 0)));
                }
                1 => {
                    let len = r.read_var_int()?;
                    let key = r.read_var_long()?;
                    self.id_pos = r.pos;
                    if self.skip >= len as i64 {
                        self.skip -= len as i64;
                        continue;
                    }
                    let data = self.store.block(key)?;
                    let s = self.skip as usize;
                    self.skip = 0;
                    return Ok(Some((data, s)));
                }
                2 => {
                    let len = r.read_var_long()?;
                    let key = r.read_var_long()?;
                    self.id_pos = r.pos;
                    if self.skip >= len {
                        self.skip -= len;
                        continue;
                    }
                    let k = self.store.block(key)?;
                    let mut new_id = k;
                    new_id.extend_from_slice(&self.id[self.id_pos..]);
                    self.id = new_id;
                    self.id_pos = 0;
                }
                _ => return Err(unsupported_id(&self.id)),
            }
        }
    }
}

impl<M: BlockMap> Read for Stream<'_, M> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        loop {
            if self.buffer.is_none() {
                match self.next_buffer() {
                    Ok(Some(buf)) => self.buffer = Some(buf),
                    Ok(None) => return Ok(0),
                    Err(e) if e.code == 0 => {
                        // IllegalArgumentException goes through unwrapped
                        return Err(io::Error::new(io::ErrorKind::InvalidInput, e));
                    }
                    Err(e) => {
                        let message = super::error::format_message(
                            ERROR_BLOCK_NOT_FOUND,
                            "Block not found in id {0}",
                            &[&java_array_string(&self.id)],
                        );
                        return Err(io::Error::other(BlockNotFound { message, cause: e }));
                    }
                }
            }
            let (data, p) = self.buffer.as_mut().expect("set above");
            let n = (data.len() - *p).min(b.len());
            if n > 0 {
                b[..n].copy_from_slice(&data[*p..*p + n]);
                *p += n;
                self.pos += n as i64;
                return Ok(n);
            }
            self.buffer = None;
        }
    }
}
