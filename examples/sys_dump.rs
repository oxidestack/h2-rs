//! Prints the `SYS` table of an H2 database file: `cargo run --example sys_dump -- <file.mv.db>`.
use h2database::db::Database;
use h2database::mvstore::StoreConfig;

fn main() {
    let path = std::env::args().nth(1).expect("path to a .mv.db file");
    let mut db = Database::open(&path, StoreConfig { read_only: true, ..Default::default() }).expect("open");
    for (k, t) in db.registry() {
        println!("type {k} = {t:?}");
    }
    for r in db.meta_records().expect("SYS") {
        println!("{}\t{}\t{}\t{}", r.id, r.head, r.object_type, r.sql);
    }
}
