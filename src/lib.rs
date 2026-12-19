//! A port of the H2 Database Engine 2.3.230 storage layer: the MVStore file format (`*.mv.db`) that H2 writes,
//! read and written so that H2 itself opens the result unchanged, and H2's value and row encodings
//! (`org.h2.mvstore.db.ValueDataType`, `RowDataType`) on top of it.
//!
//! Module layout follows upstream packages: [`mvstore`] is `org.h2.mvstore`, [`compress`] is
//! `org.h2.compress`, [`message`] is `org.h2.message`, [`tools`] is `org.h2.tools`, [`value`] holds `org.h2.value` and `org.h2.mvstore.db` encodings.

pub mod command;
pub mod compress;
pub mod db;
pub mod engine;
pub mod expression;
pub mod jdbc;
pub mod message;
pub mod mvstore;
pub mod result;
pub mod schema;
pub mod server;
pub mod tools;
pub mod util;
pub mod value;
