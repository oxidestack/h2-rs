//! Port of `org.h2.test.synth.TestKillRestartMulti` (H2 2.3.230): a child process runs random statements over several
//! connections (`RETENTION_TIME=0`) against a file database and is killed some 10..110 ms after it reports
//! `#Running`; the parent then backs the files up, reopens the database (retrying `DATABASE_ALREADY_OPEN_1` three
//! times), reads every `TEST<i>` table in both scan orders, drops all objects, reopens and closes. Upstream's inputs
//! are kept: the child's statement mix and probabilities, 3 rounds (`getSize(3, 10)`, `config.big` off). Differences:
//! the child is this test binary (`tests/common/child_process.rs`), killed with SIGKILL where Java's `destroy()` is
//! SIGTERM; the child's `Random` is unseeded as upstream's is; the backup is a copy of the database files (upstream's
//! `Backup.execute` writes a zip; it exists to keep the files of a failed round and is dropped on success).

#[path = "common/child_process.rs"]
mod child_process;
mod common;

use child_process::{CHILD_URL, ChildProcess};
use h2database::jdbc::JdbcConnection;
use h2database::message::{self, DbException};
use std::path::Path;
use std::time::Duration;

const TEST: &str = "kill_restart_multi_child";
const CHILD_READ_TIMEOUT: Duration = Duration::from_secs(7 * 60);

/// A small unseeded generator (`new Random()` upstream), from the clock and the process id; the child's choices are
/// not reproducible by design.
struct Rnd(u64);

impl Rnd {
    fn new() -> Rnd {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
        Rnd(t ^ ((std::process::id() as u64) << 32) | 1)
    }
    fn next_int(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % bound
    }
    fn next_boolean(&mut self) -> bool {
        self.next_int(2) == 1
    }
}

#[test]
fn test_kill_restart_multi() {
    let dir = std::env::temp_dir().join(format!("h2rs-killrestartmulti-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("jdbc:h2:{}/killRestartMulti;RETENTION_TIME=0", dir.display());
    let mut random = Rnd::new();
    let mut killed = 0;
    for i in 0..3 {
        let mut p = ChildProcess::start(TEST, &url);
        loop {
            let s = p.read_line(CHILD_READ_TIMEOUT).expect("No reply from process");
            assert!(s.starts_with('#'), "Expected: #..., got: {s}");
            if s.starts_with("#Running") {
                std::thread::sleep(Duration::from_millis(10 + random.next_int(100) as u64));
                eprintln!("killing: {i}");
                p.kill();
                killed += 1;
                break;
            } else if s.starts_with("#Info") {
            } else if s.starts_with("#Fail") {
                let mut report = vec![s.clone()];
                while let Some(a) = p.read_line(CHILD_READ_TIMEOUT) {
                    if a == "#End" {
                        break;
                    }
                    report.push(format!("   {a}"));
                }
                panic!("Failed: {s}\n{}", report.join("\n"));
            }
        }
        let backup = dir.join(format!("killRestartMulti-backup-{i}"));
        copy_database_files(&dir, &backup);
        let round = || -> Result<(), DbException> {
            let mut conn = None;
            for j in 0.. {
                match JdbcConnection::connect(&url, "sa", "") {
                    Ok(c) => {
                        conn = Some(c);
                        break;
                    }
                    Err(e) if e.error_code == message::DATABASE_ALREADY_OPEN_1 && j < 3 => {
                        std::thread::sleep(Duration::from_millis(100))
                    }
                    Err(e) => return Err(e),
                }
            }
            let mut conn = conn.unwrap();
            test_consistent(&conn)?;
            conn.create_statement().execute("DROP ALL OBJECTS")?;
            conn.close()?;
            let mut conn = JdbcConnection::connect(&url, "sa", "")?;
            conn.close()
        };
        match round() {
            Ok(()) => std::fs::remove_dir_all(&backup).unwrap(),
            Err(e) => {
                let kept = backup.with_extension("error");
                let _ = std::fs::rename(&backup, &kept);
                panic!("{e} (database files kept in {})", kept.display());
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(killed, 3);
}

fn copy_database_files(dir: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for f in std::fs::read_dir(dir).unwrap() {
        let f = f.unwrap();
        if f.file_type().unwrap().is_file() {
            std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
        }
    }
}

fn test_consistent(conn: &JdbcConnection) -> Result<(), DbException> {
    for i in 0..20 {
        let mut stat = conn.create_statement();
        let one = |stat: &mut h2database::jdbc::JdbcStatement, sql: String| -> Result<(), DbException> {
            let rs = stat.execute_query(&sql)?;
            for r in 0..rs.row_count() {
                rs.try_get_string(r, 0)?;
                rs.try_get_string(r, 1)?;
            }
            Ok(())
        };
        let r = one(&mut stat, format!("SELECT * FROM TEST{i}"))
            .and_then(|()| one(&mut stat, format!("SELECT * FROM TEST{i} ORDER BY ID")));
        match r {
            Err(e)
                if e.error_code == message::TABLE_OR_VIEW_NOT_FOUND_1
                    || e.error_code == message::TABLE_OR_VIEW_NOT_FOUND_DATABASE_EMPTY_1
                    || e.error_code == message::TABLE_OR_VIEW_NOT_FOUND_WITH_CANDIDATES_2 => {}
            Err(e) => return Err(e),
            Ok(()) => {}
        }
    }
    Ok(())
}

/// The child process (`TestKillRestartMulti.test(String...)`); does nothing unless started by the parent test.
#[test]
fn kill_restart_multi_child() {
    let Ok(url) = std::env::var(CHILD_URL) else { return };
    println!("#Started; driver: org.h2.Driver url: {url} user: sa password: ");
    let mut c = Child { url: url.clone(), connections: vec![], tables: vec![], open_count: 0 };
    match c.run() {
        Ok(()) => {}
        Err(e) => {
            println!("#Fail: openCount={} url={} {e}", c.open_count, url);
            println!("#End");
        }
    }
}

struct Child {
    url: String,
    connections: Vec<JdbcConnection>,
    tables: Vec<String>,
    open_count: i32,
}

impl Child {
    fn run(&mut self) -> Result<(), DbException> {
        println!("#Starting...");
        let mut random = Rnd::new();
        let mut was_running = false;
        for i in 0..3000 {
            if i > 1000 && self.connections.len() > 1 && self.tables.len() > 1 {
                println!("#Running connections: {} tables: {}", self.connections.len(), self.tables.len());
                was_running = true;
            }
            if self.connections.is_empty() {
                self.open_connection()?;
            }
            if self.tables.is_empty() {
                self.create_table(&mut random)?;
            }
            let mut p = random.next_int(100) as i32;
            p -= 2;
            if p <= 0 {
                // 2%: open new connection
                if self.connections.len() < 5 {
                    self.open_connection()?;
                }
                continue;
            }
            p -= 1;
            if p <= 0 {
                // 1%: close connection
                if self.connections.len() > 1 {
                    let n = random.next_int(self.connections.len());
                    let mut conn = self.connections.remove(n);
                    if random.next_boolean() {
                        conn.close()?;
                    }
                }
                continue;
            }
            p -= 10;
            if p <= 0 {
                // 10% create table
                self.create_table(&mut random)?;
                continue;
            }
            p -= 20;
            if p <= 0 {
                // 20% large insert, delete, or update
                if !self.tables.is_empty() {
                    let (mut stat, table) = self.pick(&mut random);
                    if random.next_boolean() {
                        stat.execute(&format!(
                            "INSERT INTO {table}(NAME) SELECT 'Hello ' || X FROM SYSTEM_RANGE(0, 20)"
                        ))?;
                    } else if random.next_boolean() {
                        stat.execute(&format!("UPDATE {table} SET NAME='Hallo Welt'"))?;
                    } else {
                        stat.execute(&format!("DELETE FROM {table}"))?;
                    }
                }
                continue;
            }
            p -= 5;
            if p < 0 {
                // 5% truncate or drop table
                if !self.tables.is_empty() {
                    let (mut stat, table) = self.pick(&mut random);
                    if random.next_boolean() {
                        stat.execute(&format!("TRUNCATE TABLE {table}"))?;
                    } else {
                        stat.execute(&format!("DROP TABLE {table}"))?;
                        println!("#Info table dropped: {table}");
                        self.tables.retain(|t| *t != table);
                    }
                }
                continue;
            }
            p -= 30;
            if p <= 0 {
                // 30% insert
                if !self.tables.is_empty() {
                    let (mut stat, table) = self.pick(&mut random);
                    stat.execute(&format!("INSERT INTO {table}(NAME) VALUES('Hello World')"))?;
                }
                continue;
            }
            // 32% delete
            if !self.tables.is_empty() {
                let (mut stat, table) = self.pick(&mut random);
                stat.execute(&format!("DELETE FROM {table} WHERE ID = SELECT MIN(ID) FROM {table}"))?;
            }
        }
        println!("#Fail: end {was_running}");
        println!("#End");
        Ok(())
    }

    /// `connections.get(random.nextInt(..)).createStatement()` and `tables.get(random.nextInt(..))`.
    fn pick(&self, random: &mut Rnd) -> (h2database::jdbc::JdbcStatement, String) {
        let stat = self.connections[random.next_int(self.connections.len())].create_statement();
        let table = self.tables[random.next_int(self.tables.len())].clone();
        (stat, table)
    }

    fn open_connection(&mut self) -> Result<(), DbException> {
        self.open_count += 1;
        let conn = JdbcConnection::connect(&self.url, "sa", "")?;
        self.connections.push(conn);
        Ok(())
    }

    fn create_table(&mut self, random: &mut Rnd) -> Result<(), DbException> {
        let mut stat = self.connections[random.next_int(self.connections.len())].create_statement();
        let table = format!("TEST{}", random.next_int(10));
        match stat.execute(&format!("CREATE TABLE {table}(ID IDENTITY, NAME VARCHAR)")) {
            Ok(_) => {
                println!("#Info table created: {table}");
                self.tables.push(table);
            }
            Err(e) if e.error_code == message::TABLE_OR_VIEW_ALREADY_EXISTS_1 => {
                println!("#Info table already exists: {table}");
                if !self.tables.contains(&table) {
                    self.tables.push(table);
                }
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }
}
