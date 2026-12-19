//! Port of `org.h2.test.store.TestStreamStore` (H2 2.3.230): the stream store that holds LOB data in the file.
//! H2's tests hand `StreamStore` plain `java.util.Map`s, some overriding `get` / `containsKey` to count calls; here
//! those are [`BlockMap`] implementations over a shared `HashMap` (the tests change the map while a stream reads it,
//! which a Rust borrow only allows through shared ownership). An `InputStream` is a [`Read`].
//!
//! Not ported: `testReadCount`, which measures reads against the page cache size (`FileStore.setCacheSize(1)`,
//! `getMaxPageSize`), which h2-rs's `MvStore` does not expose.

mod common;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read};
use std::rc::Rc;

use common::JavaRandom;
use h2database::mvstore::data_utils::{convert_bytes_to_hex, convert_hex_to_bytes};
use h2database::mvstore::error::ERROR_BLOCK_NOT_FOUND;
use h2database::mvstore::stream_store::{BlockMap, BlockNotFound, MvStoreBlocks, StreamStore};
use h2database::mvstore::{MvStore, Result, StoreConfig};

/// A `HashMap<Long, byte[]>` the test keeps a handle on, with optional call counters for `get` and `containsKey`
/// (the anonymous `HashMap` subclasses of the Java test), and an optional `containsKey` override.
#[derive(Clone, Default)]
struct SharedMap {
    map: Rc<RefCell<HashMap<i64, Vec<u8>>>>,
    reads: Rc<Cell<i32>>,
    tests: Rc<Cell<i32>>,
    /// `testWithFullMap`: keys below `Long.MAX_VALUE / 2` are reported as present.
    full: bool,
}

impl BlockMap for SharedMap {
    fn get(&self, key: i64) -> Result<Option<Vec<u8>>> {
        self.reads.set(self.reads.get() + 1);
        Ok(self.map.borrow().get(&key).cloned())
    }
    fn put(&mut self, key: i64, data: Vec<u8>) -> Result<()> {
        self.map.borrow_mut().insert(key, data);
        Ok(())
    }
    fn remove(&mut self, key: i64) -> Result<()> {
        self.map.borrow_mut().remove(&key);
        Ok(())
    }
    fn contains_key(&self, key: i64) -> Result<bool> {
        self.tests.set(self.tests.get() + 1);
        if self.full && key < i64::MAX / 2 {
            // simulate a *very* full map
            return Ok(true);
        }
        Ok(self.map.borrow().contains_key(&key))
    }
    fn size(&self) -> Result<i64> {
        Ok(self.map.borrow().len() as i64)
    }
}

/// `new ByteArrayInputStream(new byte[len])`.
fn zeros(len: usize) -> io::Cursor<Vec<u8>> {
    io::Cursor::new(vec![0u8; len])
}

/// `TestStreamStore.RandomStream`: incompressible data from a simple generator.
struct RandomStream {
    size: i64,
    pos: i64,
    seed: i32,
}

impl RandomStream {
    fn new(size: i64, seed: i32) -> Self {
        RandomStream { size, pos: 0, seed }
    }
}

impl Read for RandomStream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size {
            return Ok(0);
        }
        let len = ((self.size - self.pos) as usize).min(b.len());
        let mut x = self.seed;
        // a fast and very simple pseudo-random number generator with a period length of 4 GB
        for byte in &mut b[..len] {
            x = (x << 4).wrapping_add(x).wrapping_add(1);
            *byte = (x >> 8) as u8;
        }
        self.seed = x;
        self.pos += len as i64;
        Ok(len)
    }
}

/// `createFailingStream(exception)`: a stream whose reads fail.
struct FailingStream(fn() -> io::Error);

impl Read for FailingStream {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err((self.0)())
    }
}

#[test]
fn test_max_block_key() {
    let mut s = StreamStore::with_sizes(BTreeMap::<i64, Vec<u8>>::new(), 64, 128);
    s.map_mut().clear();
    let mut len = 1;
    while len < 1024 * 1024 {
        let id = s.put(&mut zeros(len)).unwrap();
        let max = s.max_block_key(&id).unwrap();
        if max == -1 {
            assert!(s.map().is_empty());
        } else {
            assert_eq!(Some(&max), s.map().keys().next_back());
        }
        len *= 2;
    }
}

#[test]
fn test_io_exception() {
    let map = SharedMap::default();
    let mut s = StreamStore::new(map.clone());
    let id = s.put(&mut zeros(1024 * 1024)).unwrap();
    let mut input = s.get(&id).unwrap();
    map.map.borrow_mut().clear();
    let err = loop {
        match input.read_byte() {
            Ok(b) if b < 0 => panic!("expected an IOException"),
            Ok(_) => {}
            Err(e) => break e,
        }
    };
    let cause = &err.get_ref().unwrap().downcast_ref::<BlockNotFound>().unwrap().cause;
    assert_eq!(ERROR_BLOCK_NOT_FOUND, cause.code);
}

#[test]
fn test_save_count() {
    let dir = tempfile::tempdir().unwrap();
    // H2's map holds the blocks as `ObjectDataType` values, which count a `byte[]` twice for its memory
    // (`ArrayType.getMemory`: `(64 + length) * 2`, "they use quite a lot of disk space"); this port's map uses
    // `ByteArray`, which counts it once. Half the buffer (the default is 19456 KiB) makes the same number of
    // blocks fill it.
    let config = StoreConfig { auto_commit_buffer_size: Some(19 * 1024 / 2), ..Default::default() };
    let store = MvStore::open_with(dir.path().join("testSaveCount.h3"), config).unwrap();
    let counters = store.io_counters();
    let mut stream_store = StreamStore::new(MvStoreBlocks::open(store, "data").unwrap());
    let block_size = 256 * 1024;
    assert_eq!(block_size, stream_store.max_block_size());
    for i in 0..8 * 16 {
        stream_store.put(&mut RandomStream::new(block_size, i)).unwrap();
    }
    stream_store.into_map().store.close().unwrap();
    let write_count = counters.write_count();
    assert!(write_count > 5, "writeCount: {write_count}");
}

#[test]
fn test_exception_during_store() {
    // test that if there is an IOException while storing the data, the entries in the map are "rolled back"
    let mut s = StreamStore::with_sizes(HashMap::<i64, Vec<u8>>::new(), 256, 1024);
    assert!(s.put(&mut FailingStream(|| io::Error::other("IOException"))).is_err());
    assert_eq!(0, s.map().len());
    // the runtime exception is converted to an IOException (a Rust reader can only fail with an io::Error)
    assert!(s.put(&mut FailingStream(|| io::Error::other("IllegalStateException"))).is_err());
    assert_eq!(0, s.map().len());
}

#[test]
fn test_large() {
    let dir = tempfile::tempdir().unwrap();
    let store = MvStore::open(dir.path().join("testVeryLarge.h3")).unwrap();
    let count = Rc::new(Cell::new(0));
    let c = count.clone();
    let mut stream_store = StreamStore::with_callback(
        MvStoreBlocks::open(store, "data").unwrap(),
        Box::new(move |m: &mut MvStoreBlocks, _len| {
            c.set(c.get() + 1);
            m.store.commit().unwrap();
        }),
    );
    stream_store.put(&mut RandomStream::new(1024 * 1024, 0)).unwrap();
    stream_store.into_map().store.close().unwrap();
    assert_eq!(4, count.get());
}

#[test]
fn test_detect_illegal_id() {
    let mut store = StreamStore::new(HashMap::<i64, Vec<u8>>::new());
    assert_eq!(0, store.length(&[3, 0, 0]).unwrap_err().code);
    assert_eq!(0, store.remove(&[3, 0, 0]).unwrap_err().code);
    store.map_mut().insert(0, vec![3, 0, 0]);
    let mut input = store.get(&[2, 1, 0]).unwrap();
    let err = input.read_byte().unwrap_err();
    assert_eq!(io::ErrorKind::InvalidInput, err.kind());
    assert_eq!(0, err.get_ref().unwrap().downcast_ref::<h2database::mvstore::MvStoreError>().unwrap().code);
}

#[test]
fn test_tree_structure() {
    let map = SharedMap::default();
    let mut store = StreamStore::with_sizes(map.clone(), 10, 100);
    let id = store.put(&mut zeros(10000)).unwrap();
    let mut input = store.get(&id).unwrap();
    assert_eq!(0, input.read(&mut []).unwrap());
    assert_eq!(0, input.read_byte().unwrap());
    assert_eq!(3, map.reads.get());
}

#[test]
fn test_format() {
    let mut store = StreamStore::with_sizes(HashMap::<i64, Vec<u8>>::new(), 10, 20);
    store.set_next_key(123);

    let id = store.put(&mut zeros(200)).unwrap();
    assert_eq!(200, store.length(&id).unwrap());
    assert_eq!("02c8018801", convert_bytes_to_hex(&id));

    let id = store.put(&mut zeros(0)).unwrap();
    assert_eq!("", convert_bytes_to_hex(&id));

    let id = store.put(&mut zeros(1)).unwrap();
    assert_eq!("000100", convert_bytes_to_hex(&id));

    let id = store.put(&mut zeros(3)).unwrap();
    assert_eq!("0003000000", convert_bytes_to_hex(&id));

    let id = store.put(&mut zeros(10)).unwrap();
    assert_eq!("010a8901", convert_bytes_to_hex(&id));

    let combined = convert_hex_to_bytes("0001aa0002bbcc").unwrap();
    assert_eq!(3, store.length(&combined).unwrap());
    let mut input = store.get(&combined).unwrap();
    assert_eq!(1, input.skip(1));
    assert_eq!(0xbb, input.read_byte().unwrap());
    assert_eq!(1, input.skip(1));
}

#[test]
fn test_with_existing_data() {
    let map = SharedMap::default();
    let mut store = StreamStore::with_sizes(map.clone(), 10, 20);
    for _ in 0..10 {
        store.put(&mut zeros(20)).unwrap();
    }
    assert_eq!(10, map.size().unwrap());
    assert_eq!(10, map.tests.get());
    for i in 0..10 {
        assert!(map.contains_key(i).unwrap());
    }
    assert_eq!(20, map.tests.get());
    let mut store = StreamStore::with_sizes(map.clone(), 10, 20);
    assert_eq!(0, store.next_key());
    for _ in 0..5 {
        store.put(&mut zeros(20)).unwrap();
    }
    assert_eq!(88, map.tests.get());
    assert_eq!(15, store.next_key());
    assert_eq!(15, map.size().unwrap());
    for i in 0..15 {
        assert!(map.contains_key(i).unwrap());
    }
}

#[test]
fn test_with_full_map() {
    let map = SharedMap { full: true, ..Default::default() };
    let mut store = StreamStore::with_sizes(map.clone(), 20, 100);
    store.put(&mut zeros(100)).unwrap();
    assert_eq!(1, map.map.borrow().len());
    assert_eq!(64, map.tests.get());
    assert_eq!(i64::MAX / 2 + 1, store.next_key());
}

#[test]
fn test_loop() {
    test(10, 20, 1000);
    for i in 0..20 {
        test(0, 128, i);
        test(10, 128, i);
    }
    for i in (20..200).step_by(10) {
        test(0, 128, i);
        test(10, 128, i);
    }
}

/// `test(minBlockSize, maxBlockSize, length)`.
fn test(min_block_size: i32, max_block_size: i32, length: i32) {
    let mut store = StreamStore::with_sizes(HashMap::<i64, Vec<u8>>::new(), min_block_size, max_block_size);
    assert_eq!(min_block_size, store.min_block_size());
    assert_eq!(max_block_size as i64, store.max_block_size());
    let next = store.next_key();
    let mut r = JavaRandom::new(length as i64);
    let mut data = vec![0u8; length as usize];
    r.next_bytes(&mut data);
    let id = store.put(&mut io::Cursor::new(data.clone())).unwrap();
    if length > 0 && length >= min_block_size {
        assert!(!store.is_in_place(&id).unwrap());
    } else {
        assert!(store.is_in_place(&id).unwrap());
    }
    let next2 = store.next_key();
    if length > 0 && length >= min_block_size {
        assert!(next2 > next);
    } else {
        assert_eq!(next, next2);
    }
    if length == 0 {
        assert_eq!(0, id.len());
    }

    assert_eq!(length as i64, store.length(&id).unwrap());

    let mut input = store.get(&id).unwrap();
    let mut out = Vec::new();
    input.read_to_end(&mut out).unwrap();
    assert_eq!(data, out);

    let mut input = store.get(&id).unwrap();
    input.close();
    assert_eq!(-1, input.read_byte().unwrap());

    let mut input = store.get(&id).unwrap();
    assert_eq!(0, input.skip(0));
    if length > 0 {
        assert_eq!(1, input.skip(1));
        if length > 1 {
            assert_eq!(data[1] as i32, input.read_byte().unwrap());
            if length > 2 {
                assert_eq!(1, input.skip(1));
                if length > 3 {
                    assert_eq!(data[3] as i32, input.read_byte().unwrap());
                }
            } else {
                assert_eq!(0, input.skip(1));
            }
        } else {
            assert_eq!(-1, input.read_byte().unwrap());
        }
    } else {
        assert_eq!(0, input.skip(1));
    }

    if length > 12 {
        let mut input = store.get(&id).unwrap();
        assert_eq!(12, input.skip(12));
        assert_eq!(data[12] as i32, input.read_byte().unwrap());
        let mut skipped = 0;
        loop {
            let s = input.skip(i32::MAX as i64);
            if s == 0 {
                break;
            }
            skipped += s;
        }
        assert_eq!(length as i64 - 13, skipped);
        assert_eq!(-1, input.read_byte().unwrap());
    }

    store.remove(&id).unwrap();
    assert_eq!(0, store.map().len());
}
