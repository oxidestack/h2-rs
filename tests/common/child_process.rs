//! Shared by the kill/restart ports (`TestKillRestart`, `TestKillRestartMulti`): the test binary starts itself as the
//! child process. Upstream starts `java -cp ... <TestClass> -url ...`; here the child is one `#[test]` of the same
//! binary that runs only when `H2RS_CHILD_URL` is set (and returns at once otherwise), so no extra binary target is
//! needed. libtest's own lines (`running 1 test`, `test x ... `) share the child's stdout; the reader drops them, so
//! what the parent sees is the `#...` protocol lines (and anything else the child prints) as upstream's
//! `OutputCatcher` has it.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

pub const CHILD_URL: &str = "H2RS_CHILD_URL";

pub struct ChildProcess {
    pub child: Child,
    lines: Receiver<String>,
}

impl ChildProcess {
    /// Start this test binary running only `test_name` (an exact name), with the database URL in the environment.
    pub fn start(test_name: &str, url: &str) -> ChildProcess {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
            .env(CHILD_URL, url)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start the child process");
        let out = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                let libtest = line.is_empty()
                    || line.starts_with("running ")
                    || line.starts_with("test ")
                    || line.starts_with("successes:")
                    || line.starts_with("test result:");
                if !libtest && tx.send(line).is_err() {
                    break;
                }
            }
        });
        ChildProcess { child, lines }
    }

    /// `OutputCatcher.readLine(timeout)`: the next line, or `None` after the timeout or at the end of the output.
    pub fn read_line(&self, timeout: Duration) -> Option<String> {
        match self.lines.recv_timeout(timeout) {
            Ok(l) => Some(l),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => None,
        }
    }

    /// Kill the child (SIGKILL: no shutdown hook, the database is not closed) and wait until it is dead. Returns the
    /// process id that was killed, so a test can confirm it is gone.
    pub fn kill(&mut self) -> u32 {
        let pid = self.child.id();
        let _ = self.child.kill();
        self.child.wait().unwrap();
        pid
    }
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
