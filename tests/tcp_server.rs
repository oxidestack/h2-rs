//! h2-rs's TCP server (`h2database::server`, a port of H2 2.3.230's `TcpServer` / `TcpServerThread` / `Transfer`)
//! answering H2's own JDBC client exactly as H2's own TCP server does.
//!
//! `tests/fixtures/tcp/TcpDriver.java` runs a scenario with the oracle's client jar (`tools/h2-2.3.230.jar`) twice:
//! once against `org.h2.tools.Server` started in its own JVM with the given server options (the expected
//! transcript), once against the `h2-tcp-server` binary started with the same options. Each run gets a fresh working
//! directory, which is both the client's and the server's working directory (H2's `TestBase.getBaseDir()` is
//! `./data`, relative to it). The transcripts must be identical.

mod common;

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use common::{h2_jar, root};

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn driver(dir: &Path, mode: &str, port: u16, scenario: &str, server_args: &[String]) -> String {
    driver_try(dir, mode, port, scenario, server_args).unwrap_or_else(|e| panic!("{e}"))
}

fn driver_try(dir: &Path, mode: &str, port: u16, scenario: &str, server_args: &[String]) -> Result<String, String> {
    let out = Command::new("java")
        .current_dir(dir)
        .arg("-cp")
        .arg(h2_jar())
        .arg(root().join("tests/fixtures/tcp/TcpDriver.java"))
        .arg(mode)
        .arg(port.to_string())
        .arg(scenario)
        .args(server_args)
        .output()
        .expect("java must be on PATH");
    if !out.status.success() {
        return Err(format!(
            "TcpDriver {mode} {scenario} failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8(out.stdout).expect("utf-8 output"))
}

/// The h2-rs server, started in `dir` on an ephemeral port; killed on drop.
struct Server(Child, u16);

impl Server {
    fn start(dir: &Path, args: &[String]) -> Server {
        let mut child = Command::new(env!("CARGO_BIN_EXE_h2-tcp-server"))
            .current_dir(dir)
            .args(["-tcpPort", "0"])
            .args(args)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        // "TCP server running at tcp://127.0.0.1:<port> (only local connections)", as `Server.getStatus()` says it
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

/// Scenarios whose H2 transcript can differ between two runs of H2 itself, whatever the driver does: `metalocks` ends
/// in a cycle through the SYS lock whose two waiters both check for a deadlock every `Constants.DEADLOCK_CHECK` =
/// 100 ms, and when the second check runs while the first victim's rollback still holds its locks, H2 answers BOTH
/// statements with `40001` (seen in CI pipeline 01a1ebd5 on a loaded runner: `CREATE SEQUENCE SEQ7` and the `INSERT`
/// both failed on H2's side; 0 of 30 local runs under load 70-100). h2-rs's check and the victim's rollback are one
/// step under the engine lock, so it always has one victim, the first to check. The expected transcript is H2's
/// answer once it repeats; h2-rs's is still compared with it exactly.
///
/// `shutdownwait` is the second: the waiting statement's lock wait ends when SHUTDOWN rolls the holder back, and H2
/// answers `90135` (suspended) or, when the lock holder's rollback wins the race, `update 1` (CI pipeline 01a1ed5a,
/// 181 s for this file on a loaded runner). h2-rs answers 90135 every time; it is still compared with H2's
/// repeated answer exactly.
const ORACLE_RACES: &[&str] = &["metalocks", "shutdownwait"];

/// Scenarios that need the machine to themselves: `analyzetx` opens 10 000 connections to each server (one run on H2's,
/// one on h2-rs's), so the client side alone holds 10 000 ephemeral ports, then leaves them in TIME_WAIT, and the
/// server 10 000 threads and sockets. Next to 34 other scenarios that is what ended CI pipeline 01a1eeea (h2-rs reset
/// a connection of it) and failed other scenarios' connects with `Can't assign requested address` on local runs;
/// it holds the lock for writing, every other scenario for reading.
const HEAVY: &[&str] = &["analyzetx"];

/// What H2's own run of a scenario can fail with on a loaded host without having answered anything (see `same_as_h2`).
const H2_HICCUPS: &[&str] = &[
    "Address already in use",
    "SocketException: Connection reset",
    "No data is available",
];

static HEAVY_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Runs `scenario` on H2's server and on h2-rs's with `args` (`{dir}` is replaced by each run's directory) and
/// compares the transcripts.
fn same_as_h2(scenario: &str, args: &[&str]) {
    let _alone = HEAVY.contains(&scenario).then(|| HEAVY_LOCK.write().unwrap_or_else(|e| e.into_inner()));
    let _with_others = (!HEAVY.contains(&scenario)).then(|| HEAVY_LOCK.read().unwrap_or_else(|e| e.into_inner()));
    let run = |rs: bool| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("base")).unwrap();
        let d = dir.path().to_str().unwrap();
        let args: Vec<String> = args.iter().map(|a| a.replace("{dir}", d)).collect();
        if rs {
            let server = Server::start(dir.path(), &args);
            driver(dir.path(), "external", server.1, scenario, &[])
        } else {
            // `free_port` frees the port before H2's server binds it: on a loaded host another process can take it
            // in between (`BindException`, seen in a local run at load 150); H2's server then did not start, so
            // the scenario starts over on another port. The same for the two ways H2's own side broke on a loaded
            // host in the local stress runs of an earlier change, neither of them an answer of H2 to compare with:
            // its server reset a connection during the handshake (`Connection reset` at `connect`, before the
            // scenario's first statement), and `callUntilTrue` found the watched session already gone from
            // INFORMATION_SCHEMA.SESSIONS (`No data is available`) after H2 had closed it. h2-rs's side is never
            // started over.
            let mut tries = 0;
            loop {
                match driver_try(dir.path(), "h2", free_port(), scenario, &args) {
                    Err(e) if H2_HICCUPS.iter().any(|h| e.contains(h)) && tries < 5 => tries += 1,
                    other => break other.unwrap_or_else(|e| panic!("{e}")),
                }
            }
        }
    };
    let mut expected = run(false);
    // H2's server reset a connection (or the client host had no port for it) in the middle of the scenario: the
    // transcript holds the host's trouble, not H2's answer (seen in loaded local runs: `absolute_base_dir` expected a
    // `Connection reset` at its second connect). h2-rs's own side is never started over.
    for _ in 0..5 {
        let noise = ["java.net.SocketException: Connection reset", "java.net.BindException"];
        if !noise.iter().any(|n| expected.contains(n)) {
            break;
        }
        expected = run(false);
    }
    if ORACLE_RACES.contains(&scenario) {
        // H2's own answer is not stable there (see ORACLE_RACES): take the one H2 gives twice in a row
        for _ in 0..8 {
            let again = run(false);
            if again == expected {
                break;
            }
            expected = again;
        }
    }
    let actual = run(true);
    if expected != actual {
        let diff: Vec<String> = expected
            .lines()
            .zip(actual.lines().chain(std::iter::repeat("<missing>")))
            .filter(|(e, a)| e != a)
            .take(10)
            .map(|(e, a)| format!("- {e}\n+ {a}"))
            .collect();
        panic!("{scenario} {args:?}: h2-rs differs from H2\n{}\n--- full h2-rs transcript:\n{actual}", diff.join("\n"));
    }
}

#[test]
fn statements_results_and_errors_on_a_named_memory_database() {
    same_as_h2("mem", &["-ifNotExists"]);
}

#[test]
fn relative_file_database_in_the_working_directory() {
    same_as_h2("file", &["-ifNotExists"]);
}

#[test]
fn lobs_inline_and_fetched_on_demand() {
    same_as_h2("lob", &["-ifNotExists"]);
}

#[test]
fn cancel_and_query_timeout_stop_a_running_statement() {
    same_as_h2("cancel", &["-ifNotExists"]);
}

#[test]
fn without_if_not_exists_remote_creation_is_refused() {
    same_as_h2("exists", &[]);
    same_as_h2("exists", &["-ifExists"]);
}

#[test]
fn if_not_exists_creates_databases() {
    same_as_h2("exists", &["-ifNotExists"]);
}

#[test]
fn absolute_base_dir() {
    same_as_h2("basedir", &["-ifNotExists", "-baseDir", "{dir}/base"]);
}

#[test]
fn relative_base_dir() {
    same_as_h2("basedir", &["-ifNotExists", "-baseDir", "base"]);
}

#[test]
fn a_lock_wait_is_released_by_the_session_holding_the_lock() {
    same_as_h2("locks", &["-ifNotExists"]);
}

#[test]
fn batch_items_cancel_query_timeout_and_ddl_during_lock_waits() {
    same_as_h2("waits", &["-ifNotExists"]);
}

#[test]
fn a_cycle_of_table_lock_waits_is_a_deadlock() {
    same_as_h2("tablelocks", &["-ifNotExists"]);
}

#[test]
fn table_lock_waiters_are_served_first_come_first_served() {
    same_as_h2("tablequeue", &["-ifNotExists"]);
}

#[test]
fn the_sys_table_lock_is_waited_for_like_any_table_lock() {
    same_as_h2("metalocks", &["-ifNotExists"]);
}

#[test]
fn a_named_memory_database_ends_with_its_last_session_unless_the_url_keeps_it() {
    same_as_h2("memreopen", &["-ifNotExists"]);
}

#[test]
fn set_exclusive_keeps_the_other_sessions_waiting_or_closed() {
    same_as_h2("exclusive", &["-ifNotExists"]);
}

#[test]
fn sessions_lists_every_session_of_the_database() {
    same_as_h2("sessions", &["-ifNotExists"]);
}

#[test]
fn cancel_session_and_abort_session_act_on_another_session() {
    same_as_h2("sessioncontrol", &["-ifNotExists"]);
}

#[test]
fn a_memory_database_ends_with_its_last_session_after_a_cancel_or_an_abort() {
    same_as_h2("sessiondrop", &["-ifNotExists"]);
}

#[test]
fn generated_keys_of_updates_and_batches() {
    same_as_h2("keys", &["-ifNotExists"]);
}

#[test]
fn session_state_after_schema_variable_and_time_zone_changes() {
    same_as_h2("state", &["-ifNotExists"]);
}

#[test]
fn parameter_metadata_and_command_types() {
    same_as_h2("params", &["-ifNotExists"]);
}

#[test]
fn jdbc_metadata_for_every_database_meta_remote_code() {
    same_as_h2("meta", &["-ifNotExists"]);
}

#[test]
fn database_settings_in_the_url_that_opens_the_database() {
    same_as_h2("dbsettings", &["-ifNotExists"]);
}

#[test]
fn set_throttle_and_shutdown_close_the_database_and_its_sessions() {
    same_as_h2("shutdown", &["-ifNotExists"]);
}

#[test]
fn session_control_with_a_parameter_against_a_running_statement() {
    same_as_h2("sessioncontrolparam", &["-ifNotExists"]);
}

#[test]
fn session_control_in_a_query_over_sessions_against_a_running_statement() {
    same_as_h2("sessioncontrolquery", &["-ifNotExists"]);
}

#[test]
fn shutdown_ends_a_lock_wait_of_another_session_and_a_throttled_statement_does_not_hold_the_others_up() {
    same_as_h2("shutdownwait", &["-ifNotExists"]);
}

// an earlier change: upstream methods that return at once when networked, ported with their inputs verbatim

#[test]
fn for_update_waits_for_a_changed_row_then_rereads_it() {
    // TestTransaction.testForUpdate2
    same_as_h2("forupdate2", &["-ifNotExists"]);
}

#[test]
fn for_update_over_a_unique_index_while_its_keys_are_reordered() {
    // TestTransaction.testForUpdate3
    same_as_h2("forupdate3", &["-ifNotExists"]);
}

#[test]
fn select_for_update_and_update_concurrency() {
    // TestMvcc4
    same_as_h2("mvcc4", &["-ifNotExists"]);
}

#[test]
fn ten_thousand_open_transactions_and_one_reader() {
    // TestAnalyzeTableTx
    same_as_h2("analyzetx", &["-ifNotExists"]);
}

#[test]
fn prepared_transactions_in_doubt_after_a_shutdown() {
    // TestTwoPhaseCommit
    same_as_h2("twophase", &["-ifNotExists"]);
}

#[test]
fn xa_two_phase_commit_across_a_shutdown() {
    // TestXASimple.testTwoPhase
    same_as_h2("xatwophase", &["-ifNotExists"]);
}

#[test]
fn repeatable_read_snapshots_the_tables_command_get_dependencies_names() {
    same_as_h2("rrdeps", &["-ifNotExists"]);
}

// At READ COMMITTED H2's statement keeps its snapshot of the tables it names while it waits for a row lock (keycloak-rs
// 1195 found it, 1197 fixed it): the parked statement runs again on the start of its first attempt.
#[test]
fn a_statement_waiting_for_a_row_lock_reads_the_tables_it_names_as_of_its_start() {
    same_as_h2("rcdeps", &["-ifNotExists"]);
}
