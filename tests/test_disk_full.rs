//! Port of `org.h2.test.synth.TestDiskFull.test()` (H2 2.3.230): a database on `unstable:memFS:` whose file fails
//! writes ("Disk full", `FilePathUnstable`, partial writes on) after `x` operations, for every `x` up to the number a
//! clean run needs; the statements, the URL and the checks are upstream's. The file layer is
//! `tests/common/fault_fs.rs` behind `h2database::engine::file_layer` (cargo feature `fault-injection`).

mod common;
#[path = "common/fault_fs.rs"]
mod fault_fs;

#[allow(unused_imports)]
use common::JavaRandom;
use fault_fs::{Faults, MemFs, MemLayer};
use h2database::engine::file_layer;
use h2database::jdbc::JdbcConnection;
use h2database::message::{self, DbException};

struct Run {
    fs: MemFs,
    faults: Faults,
    /// Runs that failed after the database opened and were reopened and scripted (upstream's last steps).
    scripted: std::cell::Cell<u32>,
}

impl Run {
    /// `test(x)`; true when the database ran through (`fs.getDiskFullCount() > 0`).
    fn test(&self, x: i32) -> Result<bool, DbException> {
        // deleteDb("memFS:", null)
        self.fs.delete_all();
        self.faults.set_count(x, 0);
        // TestDb.getURL adds MV_STORE, then LOCK_TIMEOUT (config.lockTimeout is 50); the URL's own options stay
        let url = format!(
            "jdbc:h2:unstable:memFS:diskFull{x};FILE_LOCK=NO;TRACE_LEVEL_FILE=0;WRITE_DELAY=10;\
             LOCK_TIMEOUT=100;CACHE_SIZE=4096;MAX_COMPACT_TIME=10;MV_STORE=true"
        );
        let mut conn: Option<JdbcConnection> = None;
        let mut opened = false;
        let outcome = (|| -> Result<bool, DbException> {
            conn = Some(JdbcConnection::connect(&url, "", "")?);
            opened = true;
            let mut stat = conn.as_ref().unwrap().create_statement();
            for _ in 0..5 {
                stat.execute("create table test(id int primary key, name varchar)")?;
                stat.execute("insert into test values(1, 'Hello')")?;
                stat.execute("create index idx_name on test(name)")?;
                stat.execute("insert into test values(2, 'World')")?;
                stat.execute("update test set name='Hallo' where id=1")?;
                stat.execute("delete from test where id=2")?;
                stat.execute("checkpoint")?;
                stat.execute("insert into test values(3, space(10000))")?;
                stat.execute("update test set name='Hallo' where id=3")?;
                stat.execute("drop table test")?;
            }
            conn.take().unwrap().close()?;
            Ok(self.faults.count() > 0)
        })();
        match outcome {
            Ok(done) => return Ok(done),
            Err(e) => {
                if e.error_code == message::TABLE_OR_VIEW_ALREADY_EXISTS_1 {
                    return Err(e);
                }
                if opened {
                    // `stat != null`: the same connection, after the failure
                    let c = conn.as_mut().unwrap();
                    self.faults.set_count(0, 0);
                    let mut stat = c.create_statement();
                    let after = (|| -> Result<(), DbException> {
                        stat.execute("create table if not exists test(id int primary key, name varchar)")?;
                        stat.execute("insert into test values(4, space(10000))")?;
                        stat.execute("update test set name='Hallo' where id=3")?;
                        c.close()
                    })();
                    if let Err(e2) = after {
                        let known = [
                            message::IO_EXCEPTION_1,
                            message::IO_EXCEPTION_2,
                            message::DATABASE_IS_CLOSED,
                            message::OBJECT_CLOSED,
                        ];
                        if !known.contains(&e2.error_code) {
                            return Err(e2);
                        }
                    }
                }
            }
        }
        // finally
        if let Some(mut c) = conn.take() {
            if opened {
                let _ = c.create_statement().execute("shutdown immediately");
            }
            let _ = c.close();
        }
        self.faults.set_count(0, 0);
        let mut conn = match JdbcConnection::connect(&url, "", "") {
            Ok(c) => c,
            Err(e) => {
                if !opened {
                    return Ok(false);
                }
                return Err(e);
            }
        };
        conn.create_statement().execute("script to 'memFS:test.sql'")?;
        conn.close()?;
        self.scripted.set(self.scripted.get() + 1);
        // FileUtils.delete("memFS:test.sql")
        assert!(self.fs.read("memFS:test.sql").is_some(), "the script went to the real disk");
        self.fs.delete("memFS:test.sql");
        self.fs.delete_all();
        Ok(false)
    }
}

#[test]
fn test() {
    let fs = MemFs::new();
    let faults = Faults::new();
    file_layer::register("unstable:memFS:", MemLayer::unstable(&fs, &faults));
    file_layer::register("memFS:", MemLayer::plain(&fs));
    faults.set_partial_writes(true);
    let run = Run { fs, faults, scripted: Default::default() };
    run.test(i32::MAX).unwrap();
    let max = i32::MAX - run.faults.count() + 10;
    assert!(max > 10, "the clean run wrote nothing through the layer");
    for i in 0..max {
        run.test(i).unwrap_or_else(|e| panic!("x={i}: {} ({})", e.message(), e.error_code));
    }
    assert!(run.scripted.get() > 10, "only {} runs failed and reopened", run.scripted.get());
    run.faults.set_partial_writes(false);
    file_layer::unregister("unstable:memFS:");
    file_layer::unregister("memFS:");
}
