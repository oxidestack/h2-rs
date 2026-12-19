//! `java org.h2.tools.Server -tcp ...` for h2-rs: H2's TCP server (`-tcpPort`, default 9092; `-baseDir`;
//! `-ifExists` / `-ifNotExists`; `-tcpAllowOthers`). Prints `Server.getStatus()` on its first line, then serves
//! until killed. H2's JUnit classes reach it on port 9192 (`TestBase.getPort()` when TestAll started no server).

use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match h2database::server::TcpServerOptions::parse(&args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    // the test classes of H2's JUnit tree that its tests name inside the database (CREATE AGGREGATE / TRIGGER ...)
    h2database::tools::junit_classes::register();
    let server = match h2database::server::TcpServer::start(options) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{}", e.message());
            std::process::exit(1);
        }
    };
    println!("{}", server.status());
    let _ = std::io::stdout().flush();
    server.listen();
}
