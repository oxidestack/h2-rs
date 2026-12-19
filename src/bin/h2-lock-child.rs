//! The child process of `tests/test_file_lock_process.rs` (TestFileLockProcess.main with a URL): opens the database,
//! prints `!` when it opened, closes it; a failed open prints nothing and exits 0, as upstream's `execute` does
//! ("failed - expected"). Cargo hands the test its path as CARGO_BIN_EXE_h2-lock-child.
use h2database::jdbc::JdbcConnection;

fn main() {
    let url = std::env::args().nth(1).expect("a database URL");
    if let Ok(mut conn) = JdbcConnection::connect(&url, "", "") {
        println!("!");
        let _ = conn.close();
    }
}
