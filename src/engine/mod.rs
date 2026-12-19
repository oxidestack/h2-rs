//! `org.h2.engine`: the embedded engine (`Engine`, `Database`, `SessionLocal`).

pub mod cancel;
pub mod database;
pub mod db_settings;
#[cfg(feature = "fault-injection")]
pub mod file_layer;
pub mod mode;
pub mod query_statistics;
pub mod session;
pub mod shared;

use crate::message::DbException;
use session::SessionLocal;

/// `org.h2.engine.Engine`.
pub struct Engine;

impl Engine {
    /// `Engine.createSession(ConnectionInfo)` for an embedded URL.
    pub fn connect(url: &str, user: &str, password: &str) -> Result<SessionLocal, DbException> {
        SessionLocal::open(url, user, password)
    }
}
