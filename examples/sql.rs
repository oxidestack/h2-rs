//! Runs SQL statements (one per `;`-terminated line group) on a fresh h2-rs database and prints each answer:
//! `cargo run --example sql -- <file.sql>`. A development aid for comparing with H2's shell. `H2RS_URL=<jdbc url>`
//! runs them on that database instead (an existing `.mv.db` is opened).
use h2database::jdbc::JdbcConnection;

fn main() {
    let path = std::env::args().nth(1).expect("path to a .sql file");
    let text = std::fs::read_to_string(&path).expect("read file");
    let dir = tempfile::tempdir().expect("temp dir");
    let (url, user) = match std::env::var("H2RS_URL") {
        Ok(url) => (url, ""),
        Err(_) => (format!("jdbc:h2:{}/sql", dir.path().display()), "sa"),
    };
    let conn = JdbcConnection::connect(&url, user, user).expect("connect");
    let mut st = conn.create_statement();
    let mut sql = String::new();
    for line in text.lines() {
        if line.starts_with("--") || (sql.is_empty() && line.trim().is_empty()) {
            continue;
        }
        sql.push_str(line);
        sql.push('\n');
        if !line.trim_end().ends_with(';') {
            continue;
        }
        let stmt = sql.trim().trim_end_matches(';').to_string();
        sql.clear();
        println!("{stmt};");
        match st.execute(&stmt) {
            Ok(true) => {
                let rs = st.get_result_set().unwrap();
                let cols = rs.columns();
                println!("> {}", cols.iter().map(|c| c.0.as_str()).collect::<Vec<_>>().join(" | "));
                for r in 0..rs.row_count() {
                    let vals: Vec<String> =
                        (0..cols.len()).map(|c| rs.get_string(r, c).unwrap_or_else(|| "null".into())).collect();
                    println!("> {}", vals.join(" | "));
                }
            }
            Ok(false) => println!("> update count {}", st.get_update_count()),
            Err(e) => println!("> exception {}", e.message()),
        }
    }
}
