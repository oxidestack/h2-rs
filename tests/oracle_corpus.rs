//! The oracle statement corpus as a measure of the SQL engine.
//!
//! The JDBC program Keycloak 26.5.3 ran (`tests/fixtures/oracle-trace`, recovered by `ConvertTraceFile` as its
//! `Test.java`) is replayed twice: on the real H2 2.3.230 (`tools/Replay.java`), which must reproduce the oracle's
//! own trace statement for statement, and on h2-rs, whose every answer is compared with H2's. The comparison is
//! reported per statement class and pinned in `tests/fixtures/oracle-trace/coverage.txt`: the numbers may only
//! go up (re-pin with `H2RS_BLESS=1` after they do).

mod common;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::process::Command;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use common::{h2_jar, root};
use h2database::tools::convert_trace_file::{Converted, convert};
use h2database::tools::trace_replay::{Arg, Call, Record, Replayer, parse_program, parse_records};
use h2database::value::Value;

/// A corpus is a directory `tests/fixtures/<corpus>`: `oracle-trace` (the startup program plus the default workload)
/// or `oracle-trace-<name>`, a further workload (`tools/workloads/<name>.sh`).

fn oracle_trace(corpus: &str) -> Vec<u8> {
    let gz = std::fs::File::open(root().join(format!("tests/fixtures/{corpus}/keycloakdb.trace.db.gz"))).unwrap();
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(gz).read_to_end(&mut out).unwrap();
    out
}

struct H2Replay {
    /// Holds the H2 replay's database directory (`db/keycloakdb.mv.db`).
    dir: tempfile::TempDir,
    oracle: Converted,
    calls: Vec<Call>,
    records: Vec<Record>,
    window: (f64, f64),
    /// `ConvertTraceFile` over the trace the H2 replay wrote.
    replay_trace: Converted,
}

fn now_secs() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
}

fn h2_replay(corpus: &str) -> &'static H2Replay {
    static REPLAYS: Mutex<BTreeMap<String, &'static H2Replay>> = Mutex::new(BTreeMap::new());
    let mut replays = REPLAYS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = replays.get(corpus) {
        return r;
    }
    let replay: &'static H2Replay = Box::leak(Box::new({
        let oracle = convert(&oracle_trace(corpus), "Test").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("Test.java");
        std::fs::write(&program, &oracle.java).unwrap();
        let db = dir.path().join("db");
        std::fs::create_dir(&db).unwrap();
        let out = dir.path().join("replay.out");
        let start = now_secs();
        let status = Command::new("java")
            .arg("-cp")
            .arg(h2_jar())
            .arg(root().join("tools/Replay.java"))
            .arg(&program)
            .arg(&db)
            .arg(&out)
            .status()
            .expect("java must be on PATH");
        let end = now_secs();
        assert!(status.success(), "tools/Replay.java failed");
        let records = parse_records(&std::fs::read_to_string(&out).unwrap());
        let replay_trace = convert(&std::fs::read(db.join("keycloakdb.trace.db")).unwrap(), "Test").unwrap();
        H2Replay { dir, calls: parse_program(&oracle.java), oracle, records, window: (start, end), replay_trace }
    }));
    replays.insert(corpus.to_string(), replay);
    replay
}

/// Replaying Keycloak's JDBC calls on the real H2 reproduces the oracle's trace: the same statements (H2's own
/// internal ones included) in the same order, each run as often and with the same update or row counts. This
/// is what makes the H2 replay a valid stand-in for the oracle in the comparison below.
fn replay_reproduces_trace(corpus: &str) {
    let r = h2_replay(corpus);
    let stats = |c: &Converted| -> BTreeMap<String, (i32, i64)> {
        c.stats.iter().map(|s| (s.sql_string(), (s.execute_count, s.result_count))).collect()
    };
    let (a, b) = (stats(&r.oracle), stats(&r.replay_trace));
    let summary = std::fs::read_to_string(root().join(format!("tests/fixtures/{corpus}/corpus-summary.txt"))).unwrap();
    let distinct: usize =
        summary.lines().find_map(|l| l.strip_prefix("distinct statements: ")).unwrap().parse().unwrap();
    assert_eq!(a.len(), distinct);
    let differing: Vec<_> = a.iter().filter(|(k, v)| b.get(*k) != Some(v)).map(|(k, _)| k.clone()).collect();
    assert!(
        differing.is_empty(),
        "statistics differ for {} statements, first: {:?} (oracle {:?}, replay {:?})",
        differing.len(),
        differing.first(),
        differing.first().map(|k| a[k]),
        differing.first().and_then(|k| b.get(k)),
    );
    assert_eq!(a.len(), b.len());
    assert!(r.oracle.statements == r.replay_trace.statements, "statement sequence differs");
}

// ---------------------------------------------------------------------------------------------------------
// coverage

/// The class of a statement, as `corpus-summary.txt` groups them.
fn sql_class(sql: &str) -> String {
    let words: Vec<String> = sql
        .split(|c: char| c.is_whitespace() || c == '(' || c == ';')
        .filter(|w| !w.is_empty())
        .take(2)
        .map(|w| w.to_ascii_uppercase())
        .collect();
    match words.first().map(String::as_str) {
        Some("SET" | "ALTER" | "CREATE" | "DROP" | "SHOW") => words.join(" "),
        Some(w) => w.to_string(),
        None => String::from("<empty>"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Key {
    Sql(String),
    Meta(String),
    Jdbc(String),
}

impl Key {
    fn class(&self) -> String {
        match self {
            Key::Sql(s) => format!("SQL {}", sql_class(s)),
            Key::Meta(m) => format!("META {m}"),
            Key::Jdbc(m) => format!("JDBC {m}"),
        }
    }
}

fn receiver_type(var: &str) -> &'static str {
    let prefix: String = var.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    match prefix.as_str() {
        "conn" => "Connection",
        "stat" => "Statement",
        "prep" => "PreparedStatement",
        "dbMeta" => "DatabaseMetaData",
        "rs" => "ResultSet",
        "rsMeta" => "ResultSetMetaData",
        "sp" => "Savepoint",
        "clob" => "Clob",
        "DriverManager" => "DriverManager",
        _ => "Object",
    }
}

const EXECUTE: [&str; 4] = ["execute", "executeQuery", "executeUpdate", "executeBatch"];

/// The statement (or JDBC call kind) each line of the program belongs to, and whether it executes something.
fn line_keys(calls: &[Call]) -> Vec<(usize, Key, bool)> {
    let mut prepared: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    for c in calls {
        let rt = receiver_type(&c.receiver);
        let sql_arg = c.args.first().and_then(Arg::as_str).map(str::to_string);
        let key = if c.method == "prepareStatement" {
            let sql = sql_arg.unwrap_or_default();
            if let Some(v) = &c.var {
                prepared.insert(v.clone(), sql.clone());
            }
            Key::Sql(sql)
        } else if let Some(sql) = prepared.get(&c.receiver) {
            Key::Sql(sql.clone())
        } else if rt == "Statement" && EXECUTE.contains(&c.method.as_str()) {
            Key::Sql(sql_arg.unwrap_or_default())
        } else if rt == "DatabaseMetaData" {
            Key::Meta(c.method.clone())
        } else {
            Key::Jdbc(format!("{rt}.{}", c.method))
        };
        out.push((c.line, key, EXECUTE.contains(&c.method.as_str())));
    }
    out
}

/// Seconds since the epoch of a `YYYY-MM-DD hh:mm:ss[.f]` local timestamp.
fn local_epoch(s: &str) -> Option<f64> {
    let (date, time) = s.split_once(' ')?;
    let d: Vec<i32> = date.split('-').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let t: Vec<i32> = hms.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    if d.len() != 3 || t.len() != 3 {
        return None;
    }
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = d[0] - 1900;
    tm.tm_mon = d[1] - 1;
    tm.tm_mday = d[2];
    tm.tm_hour = t[0];
    tm.tm_min = t[1];
    tm.tm_sec = t[2];
    tm.tm_isdst = -1;
    let secs = unsafe { libc::mktime(&mut tm) };
    Some(secs as f64 + format!("0.{frac}").parse::<f64>().ok()?)
}

/// Masks values of TIMESTAMP columns that fall into the run's wall-clock window (`NOW()` as each engine saw it).
fn mask_now(records: &mut [Record], window: (f64, f64)) {
    let mut ts_cols: Vec<usize> = Vec::new();
    for r in records.iter_mut() {
        match r.kind.as_str() {
            "R" => {
                ts_cols = r
                    .fields
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| f.ends_with(":TIMESTAMP") || f.ends_with(":TIMESTAMP WITH TIME ZONE"))
                    .map(|(i, _)| i)
                    .collect();
            }
            "r" => {
                for &i in &ts_cols {
                    if let Some(v) = r.fields.get_mut(i) {
                        let head: String = v.chars().take(26).collect();
                        if let Some(t) = local_epoch(&head) {
                            if t >= window.0 - 2.0 && t <= window.1 + 2.0 {
                                *v = "<now>".to_string();
                            }
                        }
                    }
                }
            }
            _ => ts_cols.clear(),
        }
    }
}

fn by_line(records: &[Record]) -> HashMap<usize, Vec<&Record>> {
    let mut m: HashMap<usize, Vec<&Record>> = HashMap::new();
    for r in records {
        m.entry(r.line).or_default().push(r);
    }
    m
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Counts {
    distinct: usize,
    parsed: usize,
    executed: usize,
    equal: usize,
    executions: usize,
    executions_executed: usize,
    executions_equal: usize,
}

const COLUMNS: [&str; 7] =
    ["distinct", "parsed", "executed", "equal", "executions", "executions_executed", "executions_equal"];

impl Counts {
    fn values(&self) -> [usize; 7] {
        [
            self.distinct,
            self.parsed,
            self.executed,
            self.equal,
            self.executions,
            self.executions_executed,
            self.executions_equal,
        ]
    }

    fn add(&mut self, o: &Counts) {
        self.distinct += o.distinct;
        self.parsed += o.parsed;
        self.executed += o.executed;
        self.equal += o.equal;
        self.executions += o.executions;
        self.executions_executed += o.executions_executed;
        self.executions_equal += o.executions_equal;
    }
}

fn is_gap(r: &Record) -> bool {
    r.kind == "E" && r.fields.get(1).is_some_and(|m| m.contains(h2database::message::PORT_GAP))
}

/// Replays the program on h2-rs and builds the coverage report.
fn coverage_report(corpus: &str) -> (String, BTreeMap<String, Counts>, Vec<String>) {
    let h2 = h2_replay(corpus);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    std::fs::create_dir(&db).unwrap();
    let db_path = db.to_str().unwrap().to_string();
    let start = now_secs();
    let mut replayer = Replayer::new(&db_path);
    replayer.run(&h2.calls);
    let end = now_secs();
    let mut ours = replayer.into_records();
    let state = compare_state(
        &h2.dir.path().join("db/keycloakdb.mv.db"),
        &db.join("keycloakdb.mv.db"),
        h2.window,
        (start, end),
    );
    let mut theirs = h2.records.clone();
    mask_now(&mut ours, (start, end));
    mask_now(&mut theirs, h2.window);
    let (ours, theirs) = (by_line(&ours), by_line(&theirs));

    #[derive(Default)]
    struct Acc {
        executions: usize,
        executions_executed: usize,
        executions_equal: usize,
        any_gap: bool,
        all_equal: bool,
        first_diff: Option<String>,
    }
    let mut keys: BTreeMap<Key, Acc> = BTreeMap::new();
    let empty: Vec<&Record> = Vec::new();
    for (line, key, executes) in line_keys(&h2.calls) {
        // reads of a materialized result change nothing; the rows are compared where the statement ran
        if let Key::Jdbc(k) = &key {
            if k.starts_with("ResultSet") {
                continue;
            }
        }
        let a = keys.entry(key).or_insert_with(|| Acc { all_equal: true, ..Acc::default() });
        let o = ours.get(&line).unwrap_or(&empty);
        let t = theirs.get(&line).unwrap_or(&empty);
        let gap = o.iter().any(|r| is_gap(r));
        let equal = o == t;
        if executes {
            a.executions += 1;
            if !gap {
                a.executions_executed += 1;
            }
            if equal {
                a.executions_equal += 1;
            }
        }
        a.any_gap |= gap;
        if !equal && a.all_equal {
            a.all_equal = false;
            let show = |v: &Vec<&Record>| v.iter().take(3).map(|r| r.format()).collect::<Vec<_>>().join(" | ");
            a.first_diff = Some(format!("line {line}: ours [{}] H2 [{}]", show(o), show(t)));
        }
    }

    let mut classes: BTreeMap<String, Counts> = BTreeMap::new();
    let mut diffs = Vec::new();
    let mut user_sql: BTreeSet<String> = BTreeSet::new();
    for (key, a) in &keys {
        let c = classes.entry(key.class()).or_default();
        c.distinct += 1;
        if let Key::Sql(sql) = key {
            user_sql.insert(sql.clone());
            if h2database::command::parse_check(sql).is_ok() {
                c.parsed += 1;
            }
        }
        if !a.any_gap {
            c.executed += 1;
        }
        if a.all_equal {
            c.equal += 1;
        } else if let Some(d) = &a.first_diff {
            diffs.push(format!("{key:?}: {d}"));
        }
        c.executions += a.executions;
        c.executions_executed += a.executions_executed;
        c.executions_equal += a.executions_equal;
    }
    // H2's own statements (the ALTER TABLE copy rewrite): the engine issues them itself, they must parse
    let internal: Vec<String> = h2
        .oracle
        .stats
        .iter()
        .map(|s| {
            let sql = s.sql_string();
            sql.strip_suffix(';').unwrap_or(&sql).to_string()
        })
        .filter(|s| !user_sql.contains(s))
        .collect();
    let mut ic = Counts { distinct: internal.len(), ..Counts::default() };
    ic.parsed = internal.iter().filter(|s| h2database::command::parse_check(s).is_ok()).count();
    classes.insert("INTERNAL statements H2 issues itself".to_string(), ic);

    for (class, c, d) in state {
        classes.insert(class.clone(), c);
        diffs.extend(d.into_iter().map(|x| format!("{class}: {x}")));
    }
    let mut total = Counts::default();
    let mut text = String::new();
    text.push_str("# h2-rs against the oracle corpus (generated by tests/oracle_corpus.rs; numbers may only go up)\n");
    text.push_str("# distinct: statements (or JDBC methods); parsed: the parser accepts it; executed: no call\n");
    text.push_str("# hit a gap of the port; equal: every answer equals H2's. Then the same over executions.\n");
    text.push_str(&format!("# class: {}\n", COLUMNS.join(" ")));
    for (class, c) in &classes {
        let v = c.values();
        text.push_str(&format!("{class}: {}\n", v.iter().map(usize::to_string).collect::<Vec<_>>().join(" ")));
        if !class.starts_with("INTERNAL") && !class.starts_with("STATE") {
            total.add(c);
        }
    }
    let v = total.values();
    text.push_str(&format!("TOTAL: {}\n", v.iter().map(usize::to_string).collect::<Vec<_>>().join(" ")));
    classes.insert("TOTAL".to_string(), total);
    (text, classes, diffs)
}

/// The database files both replays leave, compared: `SYS` records (id, type, SQL) and each table's rows.
fn compare_state(
    h2_file: &std::path::Path,
    our_file: &std::path::Path,
    their_window: (f64, f64),
    our_window: (f64, f64),
) -> Vec<(String, Counts, Vec<String>)> {
    use h2database::db::Database;
    use h2database::mvstore::StoreConfig;
    let read = |p: &std::path::Path| -> Option<Database> {
        let copy = tempfile::NamedTempFile::new().ok()?;
        std::fs::copy(p, copy.path()).ok()?;
        let (_, path) = copy.keep().ok()?;
        Database::open(&path, StoreConfig { read_only: true, ..StoreConfig::default() }).ok()
    };
    let (Some(mut theirs), ours) = (read(h2_file), read(our_file)) else { return Vec::new() };
    let their_meta = theirs.meta_records().unwrap_or_default();
    let mut out = Vec::new();
    let mut sys = Counts { distinct: their_meta.len(), ..Counts::default() };
    let mut sys_diffs = Vec::new();
    let mut tables = Counts::default();
    let mut table_diffs = Vec::new();
    let Some(mut ours) = ours else {
        out.push(("STATE SYS records".to_string(), sys, vec!["our database file does not open".to_string()]));
        return out;
    };
    let our_meta = ours.meta_records().unwrap_or_default();
    sys.executed = our_meta.len();
    for r in &their_meta {
        if our_meta.iter().any(|o| o.id == r.id && o.object_type == r.object_type && o.sql == r.sql) {
            sys.equal += 1;
        } else if sys_diffs.len() < 20 {
            let o = our_meta
                .iter()
                .find(|o| o.sql == r.sql)
                .map(|o| format!("same SQL as our id {}", o.id))
                .or_else(|| our_meta.iter().find(|o| o.id == r.id).map(|o| format!("our id {}: {}", o.id, o.sql)));
            sys_diffs.push(format!(
                "H2 id {} type {}: {} ({})",
                r.id,
                r.object_type,
                r.sql.replace('\n', " "),
                o.unwrap_or_default()
            ));
        }
    }
    let their_tables = theirs.tables().unwrap_or_default();
    let our_tables = ours.tables().unwrap_or_default();
    tables.distinct = their_tables.len();
    for t in &their_tables {
        let Some(o) = our_tables.iter().find(|o| o.name == t.name) else { continue };
        tables.executed += 1;
        // timestamps that fall into the run's wall-clock window are NOW() as each engine saw it
        let rows = |db: &mut Database, id: i32, window: (f64, f64)| -> Vec<Vec<Option<String>>> {
            let cell = |db: &mut Database, v: &Value| -> Option<String> {
                let s = db.value_string(v).ok().flatten()?;
                if matches!(v, Value::Timestamp { .. } | Value::TimestampTz { .. }) {
                    let head: String = s.chars().take(26).collect();
                    if local_epoch(&head).is_some_and(|t| t >= window.0 - 2.0 && t <= window.1 + 2.0) {
                        return Some("<now>".to_string());
                    }
                }
                Some(s)
            };
            db.table_rows(id)
                .unwrap_or_default()
                .into_iter()
                .map(|r| r.values.iter().map(|v| v.as_ref().and_then(|v| cell(db, v))).collect())
                .collect()
        };
        let (a, b) = (rows(&mut theirs, t.id, their_window), rows(&mut ours, o.id, our_window));
        if a == b {
            tables.equal += 1;
        } else if table_diffs.len() < 20 {
            let first = a.iter().zip(&b).position(|(x, y)| x != y);
            let detail = first.map(|i| {
                let cols: Vec<String> = a[i]
                    .iter()
                    .zip(&b[i])
                    .enumerate()
                    .filter(|(_, (x, y))| x != y)
                    .map(|(c, (x, y))| format!("column {c}: H2 {x:?}, ours {y:?}"))
                    .collect();
                format!("; first difference at row {i}: {}", cols.join("; "))
            });
            table_diffs.push(format!(
                "{}: H2 {} rows, ours {} rows{}",
                t.name,
                a.len(),
                b.len(),
                detail.unwrap_or_default()
            ));
        }
    }
    out.push(("STATE SYS records".to_string(), sys, sys_diffs));
    out.push(("STATE table rows".to_string(), tables, table_diffs));
    out
}

fn parse_coverage(text: &str) -> BTreeMap<String, [usize; 7]> {
    let mut out = BTreeMap::new();
    for line in text.lines().filter(|l| !l.starts_with('#') && !l.is_empty()) {
        if let Some((class, nums)) = line.rsplit_once(": ") {
            let v: Vec<usize> = nums.split(' ').filter_map(|n| n.parse().ok()).collect();
            if v.len() == 7 {
                out.insert(class.to_string(), [v[0], v[1], v[2], v[3], v[4], v[5], v[6]]);
            }
        }
    }
    out
}

/// Every answer h2-rs gives to Keycloak's calls, compared with H2's; the coverage only goes up.
fn corpus_coverage(corpus: &str) {
    let (text, classes, diffs) = coverage_report(corpus);
    let path = root().join(format!("tests/fixtures/{corpus}/coverage.txt"));
    if let Ok(dir) = std::env::var("H2RS_COVERAGE_DIFFS") {
        std::fs::write(std::path::Path::new(&dir).join(format!("{corpus}-coverage-diffs.txt")), diffs.join("\n"))
            .unwrap();
    }
    if std::env::var_os("H2RS_BLESS").is_some() {
        std::fs::write(&path, &text).unwrap();
    }
    print!("{text}");
    let pinned =
        parse_coverage(&std::fs::read_to_string(&path).expect("coverage.txt missing: run once with H2RS_BLESS=1"));
    let mut worse = Vec::new();
    for (class, p) in &pinned {
        let now = classes.get(class).map(Counts::values).unwrap_or_default();
        for i in 0..7 {
            let regressed = if i == 0 || i == 4 { now[i] != p[i] } else { now[i] < p[i] };
            if regressed {
                worse.push(format!("{class} {}: pinned {} now {}", COLUMNS[i], p[i], now[i]));
            }
        }
    }
    assert!(worse.is_empty(), "coverage went down:\n{}", worse.join("\n"));
    let improved = classes.iter().any(|(c, n)| pinned.get(c).is_none_or(|p| n.values() != *p));
    if improved {
        eprintln!("coverage went up: re-pin with H2RS_BLESS=1");
    }
}

/// The other direction of the dev-file swap: the database h2-rs's replay of Keycloak's JDBC program leaves (schema
/// from Liquibase's changesets, the master realm, the workload's realm, users and sessions) is opened by H2 2.3.230
/// itself, which answers every table and the schema exactly as on the file its own replay left. Set
/// `H2RS_KEEP_REPLAY=<dir>` to keep h2-rs's `keycloakdb.mv.db` there (to start Keycloak on it by hand).
fn h2_reads_replay_file(corpus: &str) {
    let h2 = h2_replay(corpus);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    std::fs::create_dir(&db).unwrap();
    let start = now_secs();
    let mut replayer = Replayer::new(db.to_str().unwrap());
    replayer.run(&h2.calls);
    drop(replayer);
    let our_window = (start, now_secs());
    if let Ok(keep) = std::env::var("H2RS_KEEP_REPLAY") {
        std::fs::copy(db.join("keycloakdb.mv.db"), std::path::Path::new(&keep).join("keycloakdb.mv.db")).unwrap();
    }
    let copy = |from: &std::path::Path, name: &str| -> String {
        std::fs::copy(from, dir.path().join(format!("{name}.mv.db"))).unwrap();
        dir.path().join(name).to_str().unwrap().to_string()
    };
    let (theirs, ours) =
        (copy(&h2.dir.path().join("db/keycloakdb.mv.db"), "theirs"), copy(&db.join("keycloakdb.mv.db"), "ours"));
    let tables = common::h2_tool(&[
        "sql",
        &theirs,
        "",
        "",
        "SELECT TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1",
    ]);
    let mut queries: Vec<String> = tables.lines().map(|t| format!("SELECT * FROM \"PUBLIC\".\"{t}\"")).collect();
    assert_eq!(queries.len(), 90);
    queries.extend(
        [
            "SELECT TABLE_NAME, COLUMN_NAME, ORDINAL_POSITION, DATA_TYPE, CHARACTER_MAXIMUM_LENGTH, IS_NULLABLE, \
             COLUMN_DEFAULT FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1, 3",
            "SELECT CONSTRAINT_NAME, CONSTRAINT_TYPE, TABLE_NAME, INDEX_NAME FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS \
             WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1",
            "SELECT INDEX_NAME, TABLE_NAME, INDEX_TYPE_NAME, IS_GENERATED FROM INFORMATION_SCHEMA.INDEXES \
             WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1",
            "SELECT INDEX_NAME, COLUMN_NAME, ORDINAL_POSITION, ORDERING_SPECIFICATION, NULL_ORDERING, IS_UNIQUE \
             FROM INFORMATION_SCHEMA.INDEX_COLUMNS WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1, 3",
            "SELECT CONSTRAINT_NAME, UNIQUE_CONSTRAINT_NAME, UPDATE_RULE, DELETE_RULE \
             FROM INFORMATION_SCHEMA.REFERENTIAL_CONSTRAINTS ORDER BY 1",
        ]
        .map(String::from),
    );
    // timestamps the database took from the clock while a replay ran (`DATEEXECUTED`, ...) are masked
    let run = |db: &str, window: (f64, f64)| -> String {
        let file = dir.path().join("queries.sql");
        std::fs::write(&file, queries.join("\n")).unwrap();
        let out = common::h2_tool(&["sql", db, "", "", &format!("@{}", file.to_str().unwrap())]);
        let mask = |f: &str| match local_epoch(f) {
            Some(t) if t >= window.0 - 1.0 && t <= window.1 + 1.0 => "<now>".to_string(),
            _ => f.to_string(),
        };
        out.lines().map(|l| l.split('\t').map(mask).collect::<Vec<_>>().join("\t") + "\n").collect()
    };
    let (expected, got) = (run(&theirs, h2.window), run(&ours, our_window));
    assert!(expected.lines().count() > 2000, "{}", expected.lines().count());
    let diffs: Vec<String> = expected
        .lines()
        .zip(got.lines())
        .filter(|(a, b)| a != b)
        .take(20)
        .map(|(a, b)| format!(" H2:   {a}\n ours: {b}"))
        .collect();
    assert!(
        diffs.is_empty() && expected.lines().count() == got.lines().count(),
        "H2 reads h2-rs's replay file differently ({} vs {} lines):\n{}",
        got.lines().count(),
        expected.lines().count(),
        diffs.join("\n")
    );
}

/// Keycloak's `dev-mem` store: the same JDBC program replayed on the in-memory database `jdbc:h2:mem:keycloakdb`
/// answers on h2-rs exactly as on H2 2.3.230 (every result, update count and error, clock values masked).
///
/// An in-memory database lives and dies with its JVM, so only the first process of a trace can run on it: a corpus
/// that records further processes on the same file (`kc.sh export` after `start-dev`, `import-export`) is replayed
/// here up to the second `database: opening` line; the file replays above run every process.
fn first_process(trace: &[u8]) -> &[u8] {
    const OPENING: &[u8] = b"database: opening ";
    let mut found = 0;
    let mut from = 0;
    while let Some(at) = trace[from..].windows(OPENING.len()).position(|w| w == OPENING) {
        let at = from + at;
        from = at + OPENING.len();
        // a trace line is `<timestamp>Z database: opening ...`; the same words inside a statement are no process start
        let start = trace[..at].iter().rposition(|&b| b == b'\n').map_or(0, |n| n + 1);
        let prefix = &trace[start..at];
        if prefix.len() > 20 && prefix.ends_with(b"Z ") && prefix[..4].iter().all(u8::is_ascii_digit) {
            found += 1;
            if found == 2 {
                return &trace[..start];
            }
        }
    }
    trace
}

fn in_memory_replay(corpus: &str) {
    let first = convert(first_process(&oracle_trace(corpus)), "Test").unwrap();
    let calls = parse_program(&first.java);
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("Test.java");
    std::fs::write(&program, &first.java).unwrap();
    let out = dir.path().join("replay.out");
    let start = now_secs();
    let status = Command::new("java")
        .arg("-cp")
        .arg(h2_jar())
        .arg(root().join("tools/Replay.java"))
        .arg(&program)
        .arg("mem:")
        .arg(&out)
        .status()
        .expect("java must be on PATH");
    let their_window = (start, now_secs());
    assert!(status.success(), "tools/Replay.java failed");
    let mut theirs = parse_records(&std::fs::read_to_string(&out).unwrap());
    let start = now_secs();
    let mut replayer = Replayer::new("mem:");
    replayer.run(&calls);
    let our_window = (start, now_secs());
    let mut ours = replayer.into_records();
    assert!(theirs.len() > 10000, "{}", theirs.len());
    mask_now(&mut theirs, their_window);
    mask_now(&mut ours, our_window);
    let diffs: Vec<String> = theirs
        .iter()
        .zip(ours.iter())
        .filter(|(a, b)| a != b)
        .take(10)
        .map(|(a, b)| format!(" H2:   {a:?}\n ours: {b:?}"))
        .collect();
    assert!(
        diffs.is_empty() && theirs.len() == ours.len(),
        "{} vs {} records:\n{}",
        ours.len(),
        theirs.len(),
        diffs.join("\n")
    );
}

// One test per corpus and check, so each is reported (and fails) on its own.
macro_rules! per_corpus {
    ($($name:ident: $check:ident($corpus:expr);)*) => { $(
        #[test]
        fn $name() { $check($corpus); }
    )* };
}

per_corpus! {
    h2_replay_reproduces_the_oracle_trace: replay_reproduces_trace("oracle-trace");
    oracle_corpus_coverage: corpus_coverage("oracle-trace");
    h2_reads_the_database_the_replay_on_h2rs_wrote: h2_reads_replay_file("oracle-trace");
    the_replay_on_an_in_memory_database_answers_as_h2s: in_memory_replay("oracle-trace");
    groups_h2_replay_reproduces_the_oracle_trace: replay_reproduces_trace("oracle-trace-groups");
    groups_oracle_corpus_coverage: corpus_coverage("oracle-trace-groups");
    groups_h2_reads_the_database_the_replay_on_h2rs_wrote: h2_reads_replay_file("oracle-trace-groups");
    groups_the_replay_on_an_in_memory_database_answers_as_h2s: in_memory_replay("oracle-trace-groups");
    authz_h2_replay_reproduces_the_oracle_trace: replay_reproduces_trace("oracle-trace-authz");
    authz_oracle_corpus_coverage: corpus_coverage("oracle-trace-authz");
    authz_h2_reads_the_database_the_replay_on_h2rs_wrote: h2_reads_replay_file("oracle-trace-authz");
    authz_the_replay_on_an_in_memory_database_answers_as_h2s: in_memory_replay("oracle-trace-authz");
    ldap_h2_replay_reproduces_the_oracle_trace: replay_reproduces_trace("oracle-trace-ldap");
    ldap_oracle_corpus_coverage: corpus_coverage("oracle-trace-ldap");
    ldap_h2_reads_the_database_the_replay_on_h2rs_wrote: h2_reads_replay_file("oracle-trace-ldap");
    ldap_the_replay_on_an_in_memory_database_answers_as_h2s: in_memory_replay("oracle-trace-ldap");
    import_export_h2_replay_reproduces_the_oracle_trace: replay_reproduces_trace("oracle-trace-import-export");
    import_export_oracle_corpus_coverage: corpus_coverage("oracle-trace-import-export");
    import_export_h2_reads_the_database_the_replay_on_h2rs_wrote: h2_reads_replay_file("oracle-trace-import-export");
    import_export_the_replay_on_an_in_memory_database_answers_as_h2s: in_memory_replay("oracle-trace-import-export");
    saml_broker_h2_replay_reproduces_the_oracle_trace: replay_reproduces_trace("oracle-trace-saml-broker");
    saml_broker_oracle_corpus_coverage: corpus_coverage("oracle-trace-saml-broker");
    saml_broker_h2_reads_the_database_the_replay_on_h2rs_wrote: h2_reads_replay_file("oracle-trace-saml-broker");
    saml_broker_the_replay_on_an_in_memory_database_answers_as_h2s: in_memory_replay("oracle-trace-saml-broker");
}
