//! H2 2.3.230's own JUnit classes, unmodified, run over H2's TCP protocol against h2-rs (docs/upstream-tests.md
//! section 3): the networked harness.
//!
//! The verbatim test sources (`tests/fixtures/h2-junit/`) are compiled against the oracle's jar and the compile
//! dependencies `tools/h2-junit/deps.txt` pins (fetched from Maven Central into the target directory). Each class in
//! `tests/fixtures/h2-junit/classes.txt` runs, per configuration it names (`mem`: TestAll's networked memory, `file`:
//! networked file), in its own JVM against its own `h2-tcp-server`, both in one fresh working directory (TestBase's
//! `./data` is relative to it). `tools/h2-junit/Runner.java` calls `TestBase.runTest(config)`; the Java agent
//! (`tools/h2-junit/Agent.java`) records every `test*` method, continues after a failure, applies
//! `tests/fixtures/h2-junit/skip.txt`, counts the requests each method sends over TCP (a method that sent none is
//! client-only and not counted for h2-rs) and makes H2's own engine throw in the client JVM.
//!
//! Per class it prints `run <n>/<declared> upstream methods on h2-rs, passing <p>/<n>`, and writes the same lines to
//! `$H2RS_JUNIT_TALLY` for `tools/upstream-tallies`. `tests/fixtures/h2-junit/coverage.txt` pins the methods that
//! pass; one that stops passing fails the test; `H2RS_BLESS=1` re-pins. `H2RS_JUNIT_CLASS=<substring>` runs only the
//! matching classes (and does not check or re-pin the others); `H2RS_JUNIT_JOBS` sets how many classes run at once;
//! `H2RS_JUNIT_TIMEOUT` the seconds one class may take (default 300). A class marked `alone` in `classes.txt` runs
//! after the others, one configuration at a time, with nothing else running (as TestAll runs every test): its
//! methods race H2's own timeouts (TestDb's `LOCK_TIMEOUT=50`), which H2 2.3.230 itself loses when other class runs
//! share the CPU.
//! A class that has a method of `timing.txt` fail (an assertion against the clock, which H2's own server also loses to a
//! stall of the host) runs again, 3 runs at most, in a fresh directory against a fresh server.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use common::{h2_jar, root};

const FIXTURES: &str = "tests/fixtures/h2-junit";

struct Harness {
    class_path: String,
    agent: PathBuf,
}

fn run_ok(cmd: &mut Command, what: &str) {
    let out = cmd.output().unwrap_or_else(|e| panic!("{what}: {e}"));
    assert!(
        out.status.success(),
        "{what} failed ({}):\n{}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Fetches the dependencies, compiles TestAll (and through it every class it registers), the listed classes, the
/// probe and the harness, and packs the agent. Once per test binary.
fn harness() -> &'static Harness {
    static H: OnceLock<Harness> = OnceLock::new();
    H.get_or_init(|| {
        let work = Path::new(env!("CARGO_TARGET_TMPDIR")).join("h2-junit");
        let deps = work.join("deps");
        run_ok(
            Command::new("sh").arg(root().join("tools/h2-junit/fetch-deps")).arg(&deps),
            "tools/h2-junit/fetch-deps",
        );
        let mut jars = vec![h2_jar()];
        let mut fetched: Vec<PathBuf> = std::fs::read_dir(&deps)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "jar"))
            .collect();
        fetched.sort();
        jars.extend(fetched);
        let classes = work.join("classes");
        let _ = std::fs::remove_dir_all(&classes);
        std::fs::create_dir_all(&classes).unwrap();
        let fixtures = root().join(FIXTURES);
        let tools = root().join("tools/h2-junit");
        let join = |v: &[PathBuf]| v.iter().map(|p| p.to_str().unwrap().to_owned()).collect::<Vec<_>>().join(":");
        let source_path = join(&[fixtures.join("test"), fixtures.join("tools"), tools.join("probe")]);
        let mut sources = vec![
            fixtures.join("test/org/h2/test/TestAll.java"),
            tools.join("probe/org/h2/test/h2rs/TestHarnessProbe.java"),
            tools.join("probe/org/h2/test/h2rs/TestHarnessFlaky.java"),
            tools.join("Agent.java"),
            tools.join("Recorder.java"),
            tools.join("Runner.java"),
        ];
        for (class, _, _) in class_list() {
            sources.push(fixtures.join("test").join(class.replace('.', "/") + ".java"));
        }
        run_ok(
            Command::new("javac")
                .args(["--release", "21", "-nowarn", "-encoding", "UTF-8", "-proc:none", "-d"])
                .arg(&classes)
                .arg("-cp")
                .arg(join(&jars))
                .arg("-sourcepath")
                .arg(source_path)
                .args(&sources),
            "javac of the H2 test sources and the harness",
        );
        let manifest = work.join("manifest.txt");
        std::fs::write(&manifest, "Premain-Class: org.h2rs.junit.Agent\n").unwrap();
        let agent = work.join("harness.jar");
        run_ok(
            Command::new("jar")
                .arg("--create")
                .arg("--file")
                .arg(&agent)
                .arg("--manifest")
                .arg(&manifest)
                .arg("-C")
                .arg(&classes)
                .arg("org/h2rs"),
            "jar of the harness agent",
        );
        let mut cp = vec![classes];
        cp.extend(jars);
        Harness { class_path: join(&cp), agent }
    })
}

/// `classes.txt`: `org.h2.test.<package>.<Class> <config>... [alone]`, filtered by `H2RS_JUNIT_CLASS`; the flag says
/// whether the class runs alone.
fn class_list() -> Vec<(String, Vec<String>, bool)> {
    let text = std::fs::read_to_string(root().join(FIXTURES).join("classes.txt")).unwrap();
    let filter = std::env::var("H2RS_JUNIT_CLASS").ok();
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let mut words = l.split_whitespace();
            let class = words.next().unwrap().to_owned();
            let mut configs = words.map(str::to_owned).collect::<Vec<_>>();
            let alone = configs.last().is_some_and(|w| w == "alone");
            if alone {
                configs.pop();
            }
            (class, configs, alone)
        })
        .filter(|(c, _, _)| filter.as_deref().is_none_or(|f| c.contains(f)))
        .collect()
}

/// The h2-rs server, started in `dir` on an ephemeral port; killed on drop.
struct Server(Child, u16);

impl Server {
    fn start(dir: &Path) -> Server {
        let mut child = Command::new(env!("CARGO_BIN_EXE_h2-tcp-server"))
            .current_dir(dir)
            .args(["-tcpPort", "0", "-ifNotExists"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let port = line
            .split("tcp://")
            .nth(1)
            .and_then(|r| r.split([' ', '\n']).next())
            .and_then(|a| a.rsplit(':').next())
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| panic!("no port in {line:?}"));
        Server(child, port)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// One method's result in one run: the worst of its top-level calls.
#[derive(Clone, Debug, Default)]
struct MethodResult {
    status: String,
    requests: u64,
    detail: String,
}

#[derive(Debug, Default)]
struct ClassRun {
    methods: BTreeMap<String, MethodResult>,
    /// `ran`, `disabled`, `error ...`, `timeout`, `crashed`; with ` failed` when TestBase saw a failure.
    end: String,
    /// How many runs of the class this result is the last of (`run_class_retrying`).
    attempts: u32,
}

fn rank(status: &str) -> u8 {
    match status {
        "guard" => 4,
        "fail" => 3,
        "pass" => 2,
        "skip" => 1,
        _ => 0,
    }
}

/// Runs `class` in configuration `mode` with the skip list `skip`, in a fresh directory with a fresh server.
fn run_class(class: &str, mode: &str, skip: &Path) -> ClassRun {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(dir.path());
    let results = dir.path().join("results.tsv");
    let mut java = Command::new("java")
        .current_dir(dir.path())
        .arg(format!("-javaagent:{}", h.agent.display()))
        .arg(format!("-Dh2rs.results={}", results.display()))
        .arg(format!("-Dh2rs.skip={}", skip.display()))
        .arg("-Xmx1g")
        .arg("-cp")
        .arg(&h.class_path)
        .arg("org.h2rs.junit.Runner")
        .arg(mode)
        .arg(server.1.to_string())
        .arg(class)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("java must be on PATH");
    let limit =
        Duration::from_secs(std::env::var("H2RS_JUNIT_TIMEOUT").ok().and_then(|s| s.parse().ok()).unwrap_or(300));
    let started = Instant::now();
    let mut end_override = None;
    loop {
        if let Some(status) = java.try_wait().unwrap() {
            if !status.success() {
                end_override = Some(format!("crashed ({status})"));
            }
            break;
        }
        if started.elapsed() > limit {
            let _ = java.kill();
            let _ = java.wait();
            end_override = Some(format!("timeout after {}s", limit.as_secs()));
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(server);
    let mut run = ClassRun::default();
    let text = std::fs::read_to_string(&results).unwrap_or_default();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f[0] == "#end" {
            run.end = f.get(2).unwrap_or(&"").to_string();
            continue;
        }
        if f[0].starts_with('#') || f.len() < 5 {
            continue;
        }
        let r = run.methods.entry(f[0].to_owned()).or_default();
        if rank(f[1]) > rank(&r.status) {
            r.status = f[1].to_owned();
            r.detail = f[4].to_owned();
        }
        r.requests += f[2].parse::<u64>().unwrap_or(0);
    }
    if let Some(e) = end_override {
        run.end = e;
    }
    run.attempts = 1;
    run
}

/// How many times a class runs when a method of `timing.txt` fails in it.
const ATTEMPTS: u32 = 3;

/// `timing.txt`: `<Declaring>.<method> <reason>`, the methods whose assertion races the clock.
fn timing_methods() -> BTreeSet<String> {
    let text = std::fs::read_to_string(root().join(FIXTURES).join("timing.txt")).unwrap_or_default();
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split_whitespace().next().unwrap().to_owned())
        .collect()
}

/// Whether a method of `timing` that belongs to `class` failed in `run`, or never finished because the class was
/// killed (`timeout`, `crashed`: a method that lost its race can leave its other thread waiting for ever, as
/// TestMvccMultiThreaded.testConcurrentUpdate's barrier does, and the class run is ended by the harness's limit).
fn timing_method_lost(class: &str, run: &ClassRun, timing: &BTreeSet<String>) -> bool {
    let simple = class.rsplit('.').next().unwrap();
    let killed = run.end.starts_with("timeout") || run.end.starts_with("crashed");
    timing.iter().filter(|k| k.rsplit_once('.').is_some_and(|(c, _)| c == simple)).any(|k| match run.methods.get(k) {
        Some(r) => r.status != "pass" && r.status != "skip",
        None => killed,
    })
}

/// `run_class`, run again (a fresh directory and server each time, at most `ATTEMPTS` runs in all) while a method of
/// `timing` failed in it; the last run is the result, so a method that fails in every run fails, and what a run
/// reports is never mixed with another's. Only a method that raced the clock is given the second chance: a stall of
/// the host (a CPU burst, a descheduled JVM) is what it loses to, H2's own server as well as h2-rs; a failure of any
/// other method is final in its first run.
fn run_class_retrying(class: &str, mode: &str, skip: &Path, timing: &BTreeSet<String>) -> ClassRun {
    let mut attempt = 1;
    loop {
        let mut run = run_class(class, mode, skip);
        run.attempts = attempt;
        if !timing_method_lost(class, &run, timing) || attempt == ATTEMPTS {
            return run;
        }
        attempt += 1;
    }
}

/// The `test*` methods `class` declares in its source (overloads once), as the inventory counts them.
fn declared_methods(class: &str) -> BTreeSet<String> {
    let rel = class.replace('.', "/") + ".java";
    let mut path = root().join(FIXTURES).join("test").join(&rel);
    if !path.exists() {
        // the harness's own probe
        path = root().join("tools/h2-junit/probe").join(&rel);
    }
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut out = BTreeSet::new();
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("//") || t.starts_with('*') || t.ends_with(';') {
            continue;
        }
        let Some(paren) = t.find('(') else { continue };
        let head: Vec<&str> = t[..paren].split_whitespace().collect();
        let Some((name, before)) = head.split_last() else { continue };
        if before.is_empty() || !name.starts_with("test") || *name == "test" {
            continue;
        }
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        // a declaration: a return type (and maybe modifiers) before the name, not `return`, `new` or a call
        let ty = before.last().unwrap();
        if ["return", "new", "=", "throw", "else", "+", ":", "?"].contains(ty) || ty.ends_with('.') {
            continue;
        }
        out.insert((*name).to_owned());
    }
    out
}

struct Tally {
    line: String,
    passing: BTreeSet<String>,
}

fn tally(class: &str, mode: &str, run: &ClassRun) -> Tally {
    let simple = class.rsplit('.').next().unwrap();
    let declared = declared_methods(class);
    let (mut on_rs, mut passing, mut client_only, mut skipped) = (0, BTreeSet::new(), 0, 0);
    let mut failing = Vec::new();
    let mut body = String::new();
    let mut body_passes = BTreeSet::new();
    let mut reached = BTreeSet::new();
    for (key, r) in &run.methods {
        let (decl, method) = key.rsplit_once('.').unwrap();
        if method == "test" {
            if r.status == "pass" {
                // a class whose test() does all the work (no test* method) is pinned by its body, once it sent
                // requests to the server
                if declared.is_empty() && r.requests > 0 {
                    body_passes.insert(key.clone());
                }
            } else {
                body = format!(" test() body failed: {}", r.detail);
            }
            continue;
        }
        if decl == simple {
            reached.insert(method.to_owned());
        }
        match r.status.as_str() {
            "skip" => skipped += 1,
            "guard" => {
                on_rs += 1;
                failing.push(format!("{key} (engine guard)"));
            }
            _ if r.requests == 0 => client_only += 1,
            "pass" => {
                on_rs += 1;
                passing.insert(key.clone());
            }
            _ => {
                on_rs += 1;
                failing.push(format!("{key}: {}", r.detail));
            }
        }
    }
    let not_reached = declared.difference(&reached).count();
    let again = if run.attempts > 1 {
        format!(" (attempt {} of {ATTEMPTS}: a timing-listed method failed)", run.attempts)
    } else {
        String::new()
    };
    let mut line = format!(
        "{simple} [{mode}]: run {on_rs}/{} upstream methods on h2-rs, passing {}/{on_rs}; {client_only} client-only, \
         {skipped} skipped, {not_reached} not reached; class {}{again}{body}",
        declared.len(),
        passing.len(),
        if run.end.is_empty() { "did not finish" } else { &run.end },
    );
    for f in &failing {
        line.push_str("\n  failing: ");
        line.push_str(f);
    }
    if body.is_empty() {
        passing.extend(body_passes);
    }
    Tally { line, passing }
}

fn jobs() -> usize {
    std::env::var("H2RS_JUNIT_JOBS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get() / 2).unwrap_or(1).clamp(1, 4))
}

#[test]
fn harness_records_methods_skips_client_only_and_the_engine_guard() {
    let dir = tempfile::tempdir().unwrap();
    let skip = dir.path().join("skip.txt");
    std::fs::write(&skip, "TestHarnessProbe.testSkipped the probe's skip-list entry\n").unwrap();
    let run = run_class("org.h2.test.h2rs.TestHarnessProbe", "mem", &skip);
    let status = |m: &str| {
        let r =
            run.methods.get(&format!("TestHarnessProbe.{m}")).unwrap_or_else(|| panic!("{m} not recorded: {run:?}"));
        (r.status.as_str(), r.requests)
    };
    assert_eq!(run.end, "ran", "{run:?}");
    // a method that talked to h2-rs and passed
    let (s, c) = status("testOverTcp");
    assert_eq!(s, "pass", "{run:?}");
    assert!(c >= 1, "{run:?}");
    // a failure is recorded and the class goes on with its next method
    assert_eq!(status("testFailsThenContinues").0, "fail");
    assert_eq!(status("testSkipped"), ("skip", 0));
    // no request to the server: client-only, not counted for h2-rs
    assert_eq!(status("testClientOnly"), ("pass", 0));
    // a nested test* call is part of its caller's result
    assert_eq!(status("testNested").0, "fail");
    assert!(!run.methods.contains_key("TestHarnessProbe.testNestedHelper"), "{run:?}");
    // H2's own engine in the client JVM fails on the guard, even when the test swallows the error
    assert_eq!(status("testEmbeddedEngine").0, "guard");
    assert_eq!(status("testEmbeddedEngineCaught").0, "guard");
    let t = tally("org.h2.test.h2rs.TestHarnessProbe", "mem", &run);
    assert!(
        t.line.starts_with("TestHarnessProbe [mem]: run 3/8 upstream methods on h2-rs, passing 1/3; 3 client-only, 1 skipped, 1 not reached"),
        "{}",
        t.line
    );
}

#[test]
fn a_failed_timing_method_reruns_its_class() {
    let timing = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<BTreeSet<_>>();
    let status = |run: &ClassRun, m: &str| run.methods[&format!("TestHarnessFlaky.{m}")].status.clone();
    // a listed method that lost once passes in the second run; the unlisted failure is reported as it is
    let dir = tempfile::tempdir().unwrap();
    let skip = dir.path().join("skip.txt");
    std::fs::write(&skip, "").unwrap();
    let run = run_class_retrying(
        "org.h2.test.h2rs.TestHarnessFlaky",
        "mem",
        &skip,
        &timing(&["TestHarnessFlaky.testRaceLost"]),
    );
    assert_eq!(run.attempts, 2, "{run:?}");
    assert_eq!(status(&run, "testRaceLost"), "pass", "{run:?}");
    assert_eq!(status(&run, "testBug"), "fail", "{run:?}");
    // a listed method that fails every time is tried 3 times and stays a failure
    let dir = tempfile::tempdir().unwrap();
    let skip = dir.path().join("skip.txt");
    std::fs::write(&skip, "").unwrap();
    let both = timing(&["TestHarnessFlaky.testRaceLost", "TestHarnessFlaky.testAlwaysLost"]);
    let run = run_class_retrying("org.h2.test.h2rs.TestHarnessFlaky", "mem", &skip, &both);
    assert_eq!(run.attempts, 3, "{run:?}");
    assert_eq!(status(&run, "testAlwaysLost"), "fail", "{run:?}");
    let t = tally("org.h2.test.h2rs.TestHarnessFlaky", "mem", &run);
    assert!(t.line.contains("(attempt 3 of 3: a timing-listed method failed)"), "{}", t.line);
    // nothing listed: one run, whatever failed
    let dir = tempfile::tempdir().unwrap();
    let skip = dir.path().join("skip.txt");
    std::fs::write(&skip, "").unwrap();
    let run = run_class_retrying("org.h2.test.h2rs.TestHarnessFlaky", "mem", &skip, &BTreeSet::new());
    assert_eq!(run.attempts, 1, "{run:?}");
    assert_eq!(status(&run, "testRaceLost"), "fail", "{run:?}");
}

#[test]
fn a_timing_method_of_a_killed_class_counts_as_lost() {
    let timing: BTreeSet<String> = ["TestA.testRace".to_owned()].into();
    let run = |end: &str, status: Option<&str>| {
        let mut r = ClassRun { end: end.to_owned(), attempts: 1, ..ClassRun::default() };
        if let Some(s) = status {
            r.methods.insert("TestA.testRace".to_owned(), MethodResult { status: s.to_owned(), ..Default::default() });
        }
        r
    };
    let lost = |r: &ClassRun| timing_method_lost("org.h2.test.db.TestA", r, &timing);
    assert!(lost(&run("ran failed", Some("fail"))));
    assert!(lost(&run("timeout after 300s", None)));
    assert!(lost(&run("crashed (signal: 9)", None)));
    assert!(!lost(&run("ran", Some("pass"))));
    assert!(!lost(&run("ran", None)), "a method never reached is not a lost race");
    // another class's method is not this class's
    assert!(!timing_method_lost("org.h2.test.db.TestB", &run("timeout after 300s", None), &timing));
}

#[test]
fn upstream_junit_classes_networked() {
    let classes = class_list();
    let skip = root().join(FIXTURES).join("skip.txt");
    let timing = timing_methods();
    let work: Vec<(String, String, bool)> = classes
        .iter()
        .flat_map(|(c, modes, alone)| modes.iter().map(move |m| (c.clone(), m.clone(), *alone)))
        .collect();
    let (alone, shared): (Vec<_>, Vec<_>) = work.iter().cloned().enumerate().partition(|(_, (_, _, a))| *a);
    let queue = Mutex::new(shared);
    let done: Mutex<BTreeMap<usize, Tally>> = Mutex::new(BTreeMap::new());
    std::thread::scope(|s| {
        for _ in 0..jobs() {
            s.spawn(|| {
                loop {
                    let Some((i, (class, mode, _))) = queue.lock().unwrap().pop() else { break };
                    let run = run_class_retrying(&class, &mode, &skip, &timing);
                    done.lock().unwrap().insert(i, tally(&class, &mode, &run));
                }
            });
        }
    });
    // TestAll runs one test at a time: these classes race H2's own timeouts and get the machine to themselves
    for (i, (class, mode, _)) in alone {
        let run = run_class_retrying(&class, &mode, &skip, &timing);
        done.lock().unwrap().insert(i, tally(&class, &mode, &run));
    }
    let done = done.into_inner().unwrap();
    let mut report = String::new();
    let mut now_passing = BTreeSet::new();
    for ((class, mode, _), t) in work.iter().zip(done.values()) {
        report.push_str(&t.line);
        report.push('\n');
        for m in &t.passing {
            now_passing.insert(format!("{} {mode} {m}", class.rsplit('.').next().unwrap()));
        }
    }
    println!("==== H2 JUnit classes on h2-rs (tests/h2_junit.rs)\n{report}");
    if let Ok(path) = std::env::var("H2RS_JUNIT_TALLY") {
        std::fs::write(path, &report).unwrap();
    }
    let coverage = root().join(FIXTURES).join("coverage.txt");
    let pinned_text = std::fs::read_to_string(&coverage).unwrap_or_default();
    let ran: BTreeSet<String> = work.iter().map(|(c, m, _)| format!("{} {m}", c.rsplit('.').next().unwrap())).collect();
    let in_run = |l: &str| ran.iter().any(|r| l.starts_with(&format!("{r} ")));
    let pinned: BTreeSet<String> =
        pinned_text.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_owned).collect();
    if std::env::var_os("H2RS_BLESS").is_some() {
        let mut kept: BTreeSet<String> = pinned.iter().filter(|l| !in_run(l)).cloned().collect();
        kept.extend(now_passing);
        let mut text = String::from(
            "# Methods of H2's JUnit classes that pass on h2-rs (tests/h2_junit.rs): `<Class> <config> \
             <Declaring>.<method>`.\n# They may only grow; re-pin with H2RS_BLESS=1.\n",
        );
        for l in kept {
            text.push_str(&l);
            text.push('\n');
        }
        std::fs::write(&coverage, text).unwrap();
        return;
    }
    let lost: Vec<&String> = pinned.iter().filter(|l| in_run(l) && !now_passing.contains(*l)).collect();
    let gained = now_passing.iter().filter(|l| !pinned.contains(*l)).count();
    if gained > 0 {
        println!("{gained} methods pass that coverage.txt does not pin yet: re-pin with H2RS_BLESS=1");
    }
    assert!(lost.is_empty(), "pinned methods no longer pass on h2-rs:\n{lost:#?}\n{report}");
}
