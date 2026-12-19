//! H2's own SQL test scripts (`org.h2.test.scripts.TestScript`), run on h2-rs.
//!
//! `tests/fixtures/h2-scripts` holds upstream's `h2/src/test/org/h2/test/scripts/**/*.sql` verbatim (an ADR;
//! CI does not check out the `upstream` submodule). Every script `TestScript.test()` runs is executed by the
//! ported runner (`h2database::tools::test_script`) on a fresh file database `script` as user `sa`, each in its
//! own child process so that a panic, a stack overflow or a hang stays inside its file. The number of statements
//! that answer exactly as the script expects, and whether the whole file passes, are pinned per file in
//! `tests/fixtures/h2-scripts/coverage.txt`; they may only go up (re-pin with `H2RS_BLESS=1` after they do).
//!
//! Development knobs: `H2RS_SCRIPT=<substring>` runs only matching files and prints their mismatches (no pin
//! check); `H2RS_SCRIPT_DIFFS=<dir>` writes every file's mismatches there.

mod common;

use std::collections::BTreeMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::root;
use h2database::jdbc::JdbcConnection;
use h2database::tools::test_script::{ScriptOutcome, run_script, script_names};

const CHILD_ENV: &str = "H2RS_SCRIPT_CHILD";
/// Generous: the slowest file (`testScript.sql`) needs seconds of CPU but minutes of wall time on a loaded host.
const TIMEOUT: Duration = Duration::from_secs(600);

fn scripts_dir() -> std::path::PathBuf {
    root().join("tests/fixtures/h2-scripts")
}

/// The fixtures are upstream's files, byte for byte, when the submodule is checked out.
#[test]
fn scripts_are_verbatim() {
    let upstream = root().join("upstream/h2/src/test/org/h2/test/scripts");
    if !upstream.join("TestScript.java").exists() {
        eprintln!("upstream submodule not checked out; skipping");
        return;
    }
    fn walk(base: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(base, &p, out);
            } else if p.extension().is_some_and(|x| x == "sql") {
                out.push(p.strip_prefix(base).unwrap().to_string_lossy().into_owned());
            }
        }
    }
    let (mut a, mut b) = (Vec::new(), Vec::new());
    walk(&upstream, &upstream, &mut a);
    walk(&scripts_dir(), &scripts_dir(), &mut b);
    a.sort();
    b.sort();
    assert_eq!(a, b, "the fixture set differs from upstream's scripts");
    for f in &a {
        assert_eq!(
            std::fs::read(upstream.join(f)).unwrap(),
            std::fs::read(scripts_dir().join(f)).unwrap(),
            "{f} differs from upstream"
        );
    }
    // every script TestScript.test() names exists
    for n in script_names() {
        assert!(scripts_dir().join(&n).exists(), "{n} missing");
    }
}

/// The child side: runs the one script named by `H2RS_SCRIPT_CHILD` and prints its outcome.
#[test]
fn script_child() {
    let Ok(name) = std::env::var(CHILD_ENV) else { return };
    let text = std::fs::read_to_string(scripts_dir().join(&name)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/script", dir.path().display());
    let mut connect = || JdbcConnection::connect(&url, "sa", "sa");
    let r: Result<ScriptOutcome, String> = run_script(&text, &mut connect);
    match &r {
        Ok(o) => {
            println!("H2RS-RESULT {} {} {}", o.statements, o.statements_passed, o.errors.len());
            for e in &o.errors {
                let detail =
                    e.detail.as_deref().map(|d| format!("\x1fmsg: {}", d.replace('\n', " "))).unwrap_or_default();
                println!("H2RS-ERROR line: {}\x1fexp: {}\x1fgot: {}{detail}", e.line, e.expected, e.got);
            }
        }
        Err(e) => println!("H2RS-HARNESS {}", e.replace('\n', " ")),
    }
    if let (Ok(dir), Ok(o)) = (std::env::var("H2RS_SCRIPT_DIFFS"), &r) {
        let mut text = String::new();
        for (sql, ok, detail) in &o.log {
            let d = detail.as_deref().unwrap_or("").replace('\n', " ");
            text.push_str(&format!("{}\t{}\t{}\n", if *ok { "PASS" } else { "FAIL" }, sql.replace('\n', " "), d));
        }
        let p = std::path::Path::new(&dir).join(name.replace('/', "__") + ".stmts");
        std::fs::write(p, text).unwrap();
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct FileResult {
    statements: usize,
    passed: usize,
    pass: bool,
    /// Why the run ended abnormally (panic, timeout, harness error), if it did.
    abnormal: Option<String>,
    errors: Vec<String>,
}

fn run_child(name: &str) -> FileResult {
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args(["--exact", "script_child", "--nocapture", "--test-threads=1", "-q"])
        .env(CHILD_ENV, name)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out_t = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = stdout.read_to_end(&mut s);
        String::from_utf8_lossy(&s).into_owned()
    });
    let err_t = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = stderr.read_to_end(&mut s);
        String::from_utf8_lossy(&s).into_owned()
    });
    let start = Instant::now();
    let mut timed_out = false;
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if start.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = out_t.join().unwrap();
    let err = err_t.join().unwrap();
    let mut r = FileResult::default();
    let mut got_result = false;
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("H2RS-RESULT ") {
            let v: Vec<usize> = rest.split(' ').map(|x| x.parse().unwrap()).collect();
            r.statements = v[0];
            r.passed = v[1];
            r.pass = v[2] == 0;
            got_result = true;
        } else if let Some(rest) = line.strip_prefix("H2RS-ERROR ") {
            r.errors.push(rest.replace('\x1f', "\n"));
        } else if let Some(rest) = line.strip_prefix("H2RS-HARNESS ") {
            r.abnormal = Some(format!("harness: {rest}"));
        }
    }
    if !got_result && r.abnormal.is_none() {
        let panic = err.lines().find(|l| l.contains("panicked at")).map(str::to_string);
        let next = err.lines().skip_while(|l| !l.contains("panicked at")).nth(1).unwrap_or("").to_string();
        r.abnormal = Some(if timed_out {
            "timeout".to_string()
        } else if let Some(p) = panic {
            format!("{p} {next}")
        } else {
            format!("crashed: {}", err.lines().rev().take(3).collect::<Vec<_>>().join(" | "))
        });
    }
    r
}

fn run_all(names: &[String]) -> BTreeMap<String, FileResult> {
    // popped from the back: the long `testScript.sql` (first in `TestScript.test()` order) starts first
    let queue = Arc::new(Mutex::new(names.iter().rev().cloned().collect::<Vec<_>>()));
    let results = Arc::new(Mutex::new(BTreeMap::new()));
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8);
    let mut handles = Vec::new();
    for _ in 0..workers {
        let q = queue.clone();
        let res = results.clone();
        handles.push(std::thread::spawn(move || {
            loop {
                let Some(n) = q.lock().unwrap().pop() else { break };
                let r = run_child(&n);
                res.lock().unwrap().insert(n, r);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    Arc::try_unwrap(results).unwrap().into_inner().unwrap()
}

const HEADER: &str =
    "# h2-rs against H2's own SQL test scripts (generated by tests/h2_scripts.rs; numbers may only go up)
# file: statements passed pass|fail (passed: statements whose every answer equals the script's; pass: no mismatch)
";

fn coverage_text(names: &[String], results: &BTreeMap<String, FileResult>) -> String {
    let mut s = HEADER.to_string();
    let (mut files, mut nonempty, mut nonempty_passed, mut st, mut sp) = (0, 0, 0, 0, 0);
    for n in names {
        let r = &results[n];
        s.push_str(&format!("{n}: {} {} {}\n", r.statements, r.passed, if r.pass { "pass" } else { "fail" }));
        files += r.pass as usize;
        if r.statements > 0 {
            nonempty += 1;
            nonempty_passed += r.pass as usize;
        }
        st += r.statements;
        sp += r.passed;
    }
    s.push_str(&format!(
        "# TOTAL files passed {files}/{} ({nonempty_passed}/{nonempty} with statements), statements passed {sp}/{st}\n",
        names.len()
    ));
    s
}

fn parse_coverage(text: &str) -> BTreeMap<String, (usize, usize, bool)> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let (name, rest) = line.split_once(": ").unwrap();
        let v: Vec<&str> = rest.split(' ').collect();
        m.insert(name.to_string(), (v[0].parse().unwrap(), v[1].parse().unwrap(), v[2] == "pass"));
    }
    m
}

/// Every script answers at least as well as pinned.
#[test]
fn h2_scripts_coverage() {
    if std::env::var_os(CHILD_ENV).is_some() {
        return;
    }
    let all = script_names();
    let filter = std::env::var("H2RS_SCRIPT").ok();
    let names: Vec<String> =
        all.iter().filter(|n| filter.as_ref().is_none_or(|f| n.contains(f.as_str()))).cloned().collect();
    let results = run_all(&names);
    if let Ok(dir) = std::env::var("H2RS_SCRIPT_DIFFS") {
        for (n, r) in &results {
            let p = std::path::Path::new(&dir).join(n.replace('/', "__") + ".txt");
            let mut text = String::new();
            if let Some(a) = &r.abnormal {
                text.push_str(&format!("ABNORMAL: {a}\n"));
            }
            text.push_str(&r.errors.join("\n\n"));
            std::fs::write(p, text).unwrap();
        }
    }
    if filter.is_some() {
        for n in &names {
            let r = &results[n];
            println!("== {n}: {}/{} statements{}", r.passed, r.statements, if r.pass { " PASS" } else { "" });
            if let Some(a) = &r.abnormal {
                println!("ABNORMAL: {a}");
            }
            for e in &r.errors {
                println!("{e}\n");
            }
        }
        return;
    }
    let text = coverage_text(&all, &results);
    let path = scripts_dir().join("coverage.txt");
    if std::env::var_os("H2RS_BLESS").is_some() {
        std::fs::write(&path, &text).unwrap();
    }
    print!("{text}");
    // libtest captures a passing test's output; `make test` (CI) names a copy for `tools/upstream-tallies` to print.
    if let Some(tally) = std::env::var_os("H2RS_SCRIPTS_TALLY") {
        std::fs::write(tally, &text).unwrap();
    }
    for (n, r) in &results {
        if let Some(a) = &r.abnormal {
            eprintln!("{n}: {a}");
        }
    }
    let pinned = parse_coverage(&std::fs::read_to_string(&path).expect("coverage.txt missing: run with H2RS_BLESS=1"));
    let now = parse_coverage(&text);
    let mut worse = Vec::new();
    for (n, p) in &pinned {
        let Some(c) = now.get(n) else {
            worse.push(format!("{n}: no longer run"));
            continue;
        };
        // The statement total is not pinned: as in `TestScript.process`, a parameter block whose statement fails
        // to prepare is not consumed, so its `};` line counts as one more statement until the statement prepares.
        if c.1 < p.1 {
            worse.push(format!("{n}: {} statements pass, pinned {}", c.1, p.1));
        }
        if p.2 && !c.2 {
            worse.push(format!("{n}: no longer passes"));
        }
    }
    assert!(worse.is_empty(), "script coverage went down:\n{}", worse.join("\n"));
    if now != pinned {
        eprintln!("script coverage went up: re-pin with H2RS_BLESS=1");
    }
}
