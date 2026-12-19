//! `TestFileLockProcess` (H2 2.3.230 `org.h2.test.unit.TestFileLockProcess`) with Rust child processes instead of
//! child JVMs: the parent holds a database open and starts `count` children (100 ms apart) that open the same file;
//! every child must fail to open it (it prints nothing), exit 0 and write nothing to stderr. The `file_lock=socket`
//! and `file_lock=fs` variants run 4 children, the default 50. Child JVMs against a JVM parent answered 90020 in
//! every variant (a probe over tools/h2-2.3.230.jar); h2-rs locks the `.mv.db` file for all three.
//! Own test: once the parent closes, a child opens the file (`!`).

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

fn spawn(url: &str) -> Child {
    Command::new(env!("CARGO_BIN_EXE_h2-lock-child"))
        .arg(url)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn run(dir: &Path, count: usize, extra: &str) {
    let url = format!("jdbc:h2:{}/lock{extra}", dir.display());
    let mut conn = h2database::jdbc::JdbcConnection::connect(&url, "", "").unwrap();
    let mut children = Vec::new();
    for _ in 0..count {
        std::thread::sleep(Duration::from_millis(100));
        children.push(spawn(&url));
    }
    for (i, child) in children.into_iter().enumerate() {
        let out = child.wait_with_output().unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
        assert_eq!(out.status.code(), Some(0), "{i}: {text}");
        assert!(text.trim().is_empty(), "{i}: {text}");
    }
    std::thread::sleep(Duration::from_millis(100));
    conn.close().unwrap();
}

#[test]
fn test_file_lock_process_socket() {
    run(tempfile::tempdir().unwrap().path(), 4, ";file_lock=socket");
}

#[test]
fn test_file_lock_process_fs() {
    run(tempfile::tempdir().unwrap().path(), 4, ";file_lock=fs");
}

#[test]
fn test_file_lock_process_default() {
    run(tempfile::tempdir().unwrap().path(), 50, "");
}

#[test]
fn child_opens_after_parent_closed() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("jdbc:h2:{}/lock", dir.path().display());
    let mut conn = h2database::jdbc::JdbcConnection::connect(&url, "", "").unwrap();
    conn.close().unwrap();
    let out = spawn(&url).wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "!");
}
