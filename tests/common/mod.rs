//! Shared test support: `java.util.Random`, and the bridge to the real H2 2.3.230 (the jar Keycloak 26.5.3
//! ships, fetched with `make h2-jar`) through `tools/H2Tool.java`.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// `java.util.Random`.
pub struct JavaRandom(u64);

impl JavaRandom {
    pub fn new(seed: i64) -> Self {
        JavaRandom((seed as u64 ^ 0x5DEECE66D) & ((1 << 48) - 1))
    }

    fn next(&mut self, bits: u32) -> i32 {
        self.0 = (self.0.wrapping_mul(0x5DEECE66D).wrapping_add(0xB)) & ((1 << 48) - 1);
        (self.0 >> (48 - bits)) as i64 as i32
    }

    pub fn next_int(&mut self, bound: i32) -> i32 {
        if bound & -bound == bound {
            return ((bound as i64 * self.next(31) as i64) >> 31) as i32;
        }
        loop {
            let bits = self.next(31);
            let val = bits % bound;
            // Java's int arithmetic overflows here on purpose (a retry for the biased top range)
            if bits.wrapping_sub(val).wrapping_add(bound - 1) >= 0 {
                return val;
            }
        }
    }

    /// `nextFloat()`: 24 random bits.
    pub fn next_float(&mut self) -> f32 {
        self.next(24) as f32 / (1u32 << 24) as f32
    }

    pub fn set_seed(&mut self, seed: i64) {
        self.0 = (seed as u64 ^ 0x5DEECE66D) & ((1 << 48) - 1);
    }

    pub fn next_boolean(&mut self) -> bool {
        self.next(1) != 0
    }

    pub fn next_int_unbounded(&mut self) -> i32 {
        self.next(32)
    }

    /// `nextDouble()`: 53 random bits.
    pub fn next_double(&mut self) -> f64 {
        let hi = (self.next(26) as i64) << 27;
        (hi + self.next(27) as i64) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    pub fn next_long(&mut self) -> i64 {
        ((self.next(32) as i64) << 32).wrapping_add(self.next(32) as i64)
    }

    pub fn next_bytes(&mut self, bytes: &mut [u8]) {
        let mut i = 0;
        let len = bytes.len();
        while i < len {
            let mut rnd = self.next_int_unbounded();
            let mut n = (len - i).min(4);
            while n > 0 {
                bytes[i] = rnd as u8;
                rnd >>= 8;
                i += 1;
                n -= 1;
            }
        }
    }
}

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn h2_jar() -> PathBuf {
    let jar = root().join("tools/h2-2.3.230.jar");
    assert!(
        jar.exists(),
        "{} is missing: run `make h2-jar` (extracts it from quay.io/keycloak/keycloak:26.5.3)",
        jar.display()
    );
    jar
}

/// Runs `tools/H2Tool.java <args>` on the real H2 and returns stdout; panics with stderr on failure. The arguments
/// travel NUL-separated on stdin (`H2Tool.java -`), not on the command line: Linux refuses any single argument over
/// 128 KiB (`MAX_ARG_STRLEN`, E2BIG), and some interop statements are larger.
pub fn h2_tool(args: &[&str]) -> String {
    use std::io::Write;
    assert!(args.iter().all(|a| !a.contains('\0')), "H2Tool arguments cannot contain NUL");
    // UTF-8 output whatever the locale: under POSIX (a bare container) Java 18+ prints non-ASCII text as `?`
    let mut child = Command::new("java")
        .arg("-Dstdout.encoding=UTF-8")
        .arg("-Dstderr.encoding=UTF-8")
        .arg("-cp")
        .arg(h2_jar())
        .arg(root().join("tools/H2Tool.java"))
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("java must be on PATH");
    let input = args.join("\0").into_bytes();
    let mut stdin = child.stdin.take().unwrap();
    // a writer thread: the JVM may fail before it reads, and stdout must drain while stdin is written
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let out = child.wait_with_output().expect("java must be on PATH");
    writer.join().unwrap();
    assert!(
        out.status.success(),
        "H2Tool {:?} failed:\n{}\n{}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf-8 output")
}

pub fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

pub fn oracle_fixture() -> PathBuf {
    root().join("tests/fixtures/oracle/keycloakdb.mv.db")
}

/// A private copy of the oracle fixture: like H2 (one JVM), this port refuses a second open of a file the process
/// already holds, so parallel tests each open their own copy.
pub fn oracle_copy(dir: &tempfile::TempDir) -> PathBuf {
    let copy = dir.path().join("kc.mv.db");
    std::fs::copy(oracle_fixture(), &copy).expect("copy fixture");
    copy
}

/// The bytes of the oracle's trace (`tests/fixtures/oracle-trace`).
pub fn oracle_trace() -> Vec<u8> {
    use std::io::Read;
    let gz = std::fs::File::open(root().join("tests/fixtures/oracle-trace/keycloakdb.trace.db.gz")).unwrap();
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(gz).read_to_end(&mut out).unwrap();
    out
}

/// Every distinct statement of the oracle corpus: the ones Keycloak sent (from its JDBC calls) followed by the
/// ones H2 issued itself (the rest of the trace's statement statistics), in first-seen order.
pub fn corpus_statements() -> Vec<String> {
    use h2database::tools::trace_replay::{Arg, parse_program};
    let converted = h2database::tools::convert_trace_file::convert(&oracle_trace(), "Test").unwrap();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for c in parse_program(&converted.java) {
        if matches!(c.method.as_str(), "prepareStatement" | "execute" | "executeQuery" | "executeUpdate") {
            if let Some(Arg::Str(s)) = c.args.first() {
                if seen.insert(s.clone()) {
                    out.push(s.clone());
                }
            }
        }
    }
    for s in &converted.stats {
        let sql = s.sql_string();
        let sql = sql.strip_suffix(';').unwrap_or(&sql).to_string();
        if seen.insert(sql.clone()) {
            out.push(sql);
        }
    }
    out
}
