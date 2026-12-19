//! Port of `org.h2.test.store.TestKillProcessWhileWriting` (H2 2.3.230): an MVStore written to a file whose writes
//! fail ("Disk full", `FilePathUnstable`, `tests/common/fault_fs.rs` over `MvStore::open_on_file`, cargo feature
//! `fault-injection`) at every write the run makes, for 10 seeds, then reopened. Upstream's inputs: `Random(seed)`
//! picks the key, the value length and the operation of each of 100 steps; the first run only counts the file
//! operations (`Integer.MAX_VALUE`), the others fail at operation 0..count+10.
//!
//! Upstream's `verify()` deletes the file before it opens it (`FileUtils.delete(fileName)`), so what it checks is
//! that an empty store opens; the port keeps that, and `reopen_keeps_a_consistent_store` is h2-rs's own addition:
//! it reopens the failed file as it is and reads every entry (a file cut short inside the two header blocks is refused, as H2 refuses it). The Java `Map<Integer, byte[]>` opens with
//! `ObjectDataType`; as in `test_mvstore.rs`, `Integer` keys are `LongDataType` keys and `byte[]` values
//! `ByteArrayDataType`. Upstream's second run (`fs.setPartialWrites(true)`) is `config.big` only; it is
//! `test_with_partial_writes`, an h2-rs test.

mod common;
#[path = "common/fault_fs.rs"]
mod fault_fs;

use common::JavaRandom;
use fault_fs::{Faults, MemFs, UnstableFile};
use h2database::mvstore::{DataType, Datum, MvStore, Result, StoreConfig};

const NAME: &str = "killProcess.h3";

struct Run {
    fs: MemFs,
    faults: Faults,
}

fn l(v: i64) -> Datum {
    Datum::Long(v)
}

impl Run {
    fn open(&self) -> Result<MvStore> {
        let file = UnstableFile::open(&self.fs, &self.faults, NAME);
        let size = self.fs.len(NAME) as i64;
        // new MVStore.Builder().fileName(fileName).pageSplitSize(50).autoCommitDisabled().open()
        MvStore::open_on_file(
            "unstable:memFS:killProcess.h3",
            file,
            size,
            StoreConfig { page_split_size: 50, auto_commit_delay: 0, ..Default::default() },
        )
    }

    /// `write()`: `Err` is an exception out of the first open, `Ok(op)` the step a failure ended at (0 when none did).
    fn write(&self, seed: i64) -> Result<usize> {
        let mut s = self.open()?;
        let mut m = s.open_map("data", DataType::Long, DataType::ByteArray)?;
        let mut r = JavaRandom::new(seed);
        let mut op = 0;
        let step = |s: &mut MvStore, m: &mut h2database::mvstore::MapId, r: &mut JavaRandom| -> Result<()> {
            let k = r.next_int(100) as i64;
            let v = vec![0u8; r.next_int(100) as usize * 100];
            match r.next_int(10) {
                0..=3 => {
                    s.put(*m, l(k), Datum::Bytes(v))?;
                }
                4 | 5 => {
                    s.remove(*m, &l(k))?;
                }
                6 => {
                    s.commit()?;
                }
                7 => {
                    s.compact(80, 1024)?;
                }
                8 => s.clear(*m)?,
                _ => {
                    s.close_in_place()?;
                    *s = self.open()?;
                    *m = s.open_map("data", DataType::Long, DataType::ByteArray)?;
                }
            }
            Ok(())
        };
        while op < 100 {
            if step(&mut s, &mut m, &mut r).is_err() {
                s.close_immediately();
                return Ok(op);
            }
            op += 1;
        }
        match s.close() {
            Ok(()) => Ok(0),
            Err(_) => Ok(op),
        }
    }

    /// `verify()`: deletes the file, opens a store on nothing and reads from it.
    fn verify(&self) -> Result<()> {
        self.fs.delete(NAME);
        let mut s = self.open()?;
        let m = s.open_map("data", DataType::Long, DataType::ByteArray)?;
        for i in 0..100 {
            match s.get(m, &l(i))? {
                None => break,
                Some(Datum::Bytes(x)) => assert_eq!(i as usize * 100, x.len()),
                Some(other) => panic!("{other:?}"),
            }
        }
        s.close()
    }

    /// `test(x, seed)`.
    fn test(&self, x: i32, seed: i64) {
        self.fs.delete(NAME);
        self.faults.set_count(x, seed);
        let outcome = self.write(seed).and_then(|_| self.verify());
        if let Err(e) = outcome {
            if x == i32::MAX {
                panic!("{e:?}");
            }
            self.faults.set_count(0, seed);
            self.verify().unwrap();
        }
    }

    /// `test(fileName)`.
    fn run(&self) {
        for seed in 0..10 {
            self.fs.delete(NAME);
            self.test(i32::MAX, seed);
            let max = i32::MAX - self.faults.count() + 10;
            assert!(max > 0, "{}", max - 10);
            for i in 0..max {
                self.test(i, seed);
            }
        }
        self.fs.delete(NAME);
    }
}

fn run(partial: bool) -> Run {
    let r = Run { fs: MemFs::new(), faults: Faults::new() };
    r.faults.set_partial_writes(partial);
    r
}

#[test]
fn test() {
    run(false).run();
}

#[test]
fn test_with_partial_writes() {
    run(true).run();
}

/// h2-rs's own: the file a failed run left is a store that opens and reads whole, whatever write failed.
#[test]
fn reopen_keeps_a_consistent_store() {
    for partial in [false, true] {
        let r = run(partial);
        for seed in 0..10 {
            r.fs.delete(NAME);
            r.faults.set_count(i32::MAX, seed);
            r.write(seed).unwrap();
            let max = i32::MAX - r.faults.count() + 10;
            for i in 0..max {
                r.fs.delete(NAME);
                r.faults.set_count(i, seed);
                let _ = r.write(seed);
                r.faults.set_count(0, seed);
                let mut s = match r.open() {
                    Ok(s) => s,
                    // a header write cut short on creation leaves a file under the two header blocks, which H2
                    // 2.3.230 refuses to open as well (checked on the jar: "Reading from file ... failed at 4096")
                    Err(e) if r.fs.len(NAME) < 8192 => {
                        let _ = e;
                        continue;
                    }
                    Err(e) => panic!("partial={partial} seed={seed} fail={i}: {e:?}"),
                };
                if s.map_id("data").unwrap().is_some() {
                    let m = s.open_map("data", DataType::Long, DataType::ByteArray).unwrap();
                    s.entries(m).unwrap();
                }
                s.close().unwrap();
            }
        }
    }
}
