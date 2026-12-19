//! `org.h2.jdbc`: the JDBC API of an embedded H2 connection, as the calls Keycloak makes reach it. Results are
//! materialized (`LocalResult`), values read as `ResultSet.getString` reads them.

use std::cell::RefCell;
use std::rc::Rc;

use crate::command::CommandContainer;
use crate::engine::Engine;
use crate::engine::session::SessionLocal;
use crate::message::DbException;
use crate::result::LocalResult;
use crate::tools::trace_replay::Arg;
use crate::value::Value;

mod translate;
pub use translate::translate_sql;

pub type SessionRef = Rc<RefCell<SessionLocal>>;

/// `JdbcConnection`.
pub struct JdbcConnection {
    session: SessionRef,
    closed: bool,
    savepoint_id: i32,
    catalog: Option<String>,
}

/// `JdbcSavepoint`: an unnamed savepoint (`SYSTEM_SAVEPOINT_<n>`).
#[derive(Clone, Debug)]
pub struct JdbcSavepoint {
    pub id: i32,
}

impl JdbcSavepoint {
    /// `JdbcSavepoint.getName(null, id)`.
    pub fn name(&self) -> String {
        format!("SYSTEM_SAVEPOINT_{}", self.id)
    }
}

impl JdbcConnection {
    /// `DriverManager.getConnection(url, user, password)`.
    pub fn connect(url: &str, user: &str, password: &str) -> Result<Self, DbException> {
        let session = Engine::connect(url, user, password)?;
        Ok(JdbcConnection { session: Rc::new(RefCell::new(session)), closed: false, savepoint_id: 0, catalog: None })
    }

    pub fn session(&self) -> &SessionRef {
        &self.session
    }

    fn check_closed(&self) -> Result<(), DbException> {
        if self.closed {
            return Err(DbException::get(crate::message::OBJECT_CLOSED, &[]));
        }
        Ok(())
    }

    pub fn create_statement(&self) -> JdbcStatement {
        JdbcStatement { session: self.session.clone(), result: None, update_count: -1, closed: false }
    }

    pub fn prepare_statement(&self, sql: &str) -> Result<JdbcPreparedStatement, DbException> {
        self.check_closed()?;
        let sql = translate_sql(sql)?;
        let command = self.session.borrow_mut().prepare_command(&sql)?;
        let params = command.parameter_count();
        Ok(JdbcPreparedStatement {
            session: self.session.clone(),
            command,
            params: vec![None; params],
            batch: Vec::new(),
            result: None,
            update_count: -1,
            closed: false,
        })
    }

    pub fn get_meta_data(&self) -> JdbcDatabaseMetaData {
        JdbcDatabaseMetaData { session: self.session.clone() }
    }

    pub fn set_auto_commit(&mut self, auto_commit: bool) -> Result<(), DbException> {
        self.check_closed()?;
        let mut s = self.session.borrow_mut();
        if auto_commit && !s.auto_commit() {
            s.execute_internal("COMMIT")?;
        }
        s.set_auto_commit(auto_commit);
        Ok(())
    }

    pub fn get_auto_commit(&self) -> Result<bool, DbException> {
        self.check_closed()?;
        Ok(self.session.borrow().auto_commit())
    }

    pub fn commit(&mut self) -> Result<(), DbException> {
        self.check_closed()?;
        self.session.borrow_mut().execute_internal("COMMIT").map(|_| ())
    }

    pub fn rollback(&mut self) -> Result<(), DbException> {
        self.check_closed()?;
        self.session.borrow_mut().execute_internal("ROLLBACK").map(|_| ())
    }

    pub fn set_savepoint(&mut self) -> Result<JdbcSavepoint, DbException> {
        self.check_closed()?;
        let sp = JdbcSavepoint { id: self.savepoint_id };
        self.savepoint_id += 1;
        let sql = format!("SAVEPOINT {}", sp.name());
        self.session.borrow_mut().execute_internal(&sql)?;
        Ok(sp)
    }

    pub fn rollback_to_savepoint(&mut self, sp: &JdbcSavepoint) -> Result<(), DbException> {
        self.check_closed()?;
        let sql = format!("ROLLBACK TO SAVEPOINT {}", sp.name());
        self.session.borrow_mut().execute_internal(&sql).map(|_| ())
    }

    /// `getCatalog`: `CALL DATABASE()` once per connection, then cached.
    pub fn get_catalog(&mut self) -> Result<String, DbException> {
        self.check_closed()?;
        if self.catalog.is_none() {
            let r = self.session.borrow_mut().execute_internal_query("CALL DATABASE()")?;
            self.catalog = Some(r.rows.first().and_then(|r| r.first()).and_then(Value::get_string).unwrap_or_default());
        }
        Ok(self.catalog.clone().unwrap_or_default())
    }

    /// `getSchema`: the session's current schema.
    pub fn get_schema(&self) -> Result<String, DbException> {
        self.check_closed()?;
        Ok(self.session.borrow().current_schema_name())
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// `Connection.TRANSACTION_READ_COMMITTED` (2) unless changed.
    pub fn get_transaction_isolation(&self) -> Result<i32, DbException> {
        self.check_closed()?;
        Ok(crate::engine::session::isolation_jdbc(self.session.borrow().isolation_level()))
    }

    pub fn get_warnings(&self) -> Result<(), DbException> {
        self.check_closed()
    }

    pub fn clear_warnings(&self) -> Result<(), DbException> {
        self.check_closed()
    }

    pub fn close(&mut self) -> Result<(), DbException> {
        if !self.closed {
            self.closed = true;
            self.session.borrow_mut().close()?;
        }
        Ok(())
    }
}

/// A materialized result (`JdbcResultSet` over a `LocalResult`).
#[derive(Clone, Debug)]
pub struct JdbcResultSet {
    columns: Vec<(String, String)>,
    types: Vec<crate::value::type_info::TypeInfo>,
    /// `getString` per cell; an `Err` where H2's `getString` throws for that value (JAVA_OBJECT), raised only when
    /// the cell is read, as in H2.
    strings: Vec<Vec<Result<Option<String>, DbException>>>,
    bytes: Vec<Vec<Option<Vec<u8>>>>,
}

impl JdbcResultSet {
    pub fn from_result(session: &mut SessionLocal, r: &LocalResult) -> Result<Self, DbException> {
        let columns = r.columns.iter().map(|c| (c.label.clone(), c.type_info.declared_type_name())).collect();
        let types = r.columns.iter().map(|c| c.type_info.clone()).collect();
        let mut strings = Vec::with_capacity(r.rows.len());
        let mut bytes = Vec::with_capacity(r.rows.len());
        for row in &r.rows {
            let mut out = Vec::with_capacity(row.len());
            let mut b = Vec::with_capacity(row.len());
            for v in row {
                out.push(match session.value_string(v) {
                    Err(e) if e.error_code == crate::message::DATA_CONVERSION_ERROR_1 => Err(e),
                    s => Ok(s?),
                });
                b.push(session.value_bytes(v)?);
            }
            strings.push(out);
            bytes.push(b);
        }
        Ok(JdbcResultSet { columns, types, strings, bytes })
    }

    /// (label, `ResultSetMetaData.getColumnTypeName`) per column.
    pub fn columns(&self) -> &[(String, String)] {
        &self.columns
    }

    pub fn row_count(&self) -> usize {
        self.strings.len()
    }

    /// The column's type (`ResultSetMetaData.getColumnType` and friends), column `col` 0-based.
    pub fn type_info(&self, col: usize) -> &crate::value::type_info::TypeInfo {
        &self.types[col]
    }

    /// `ResultSetMetaData.getColumnDisplaySize`, column `col` 0-based: the type's display size in characters.
    pub fn get_column_display_size(&self, col: usize) -> i32 {
        self.types[col].display_size()
    }

    /// `getBytes` of column `col` (0-based) in row `row`, for byte-string values (BINARY, VARBINARY, JAVA_OBJECT,
    /// BLOB): the bytes themselves. `getString` of those is their UTF-8 text, not hex.
    pub fn get_bytes(&self, row: usize, col: usize) -> Option<Vec<u8>> {
        self.bytes.get(row).and_then(|r| r.get(col)).cloned().flatten()
    }

    /// `getString` of column `col` (0-based) in row `row`, with H2's exception where it throws (22018 for a
    /// JAVA_OBJECT value, `ValueJavaObject.getString`).
    pub fn try_get_string(&self, row: usize, col: usize) -> Result<Option<String>, DbException> {
        self.strings.get(row).and_then(|r| r.get(col)).cloned().unwrap_or(Ok(None))
    }

    /// [`JdbcResultSet::try_get_string`] without the exception: `None` for SQL NULL and for a value whose
    /// `getString` throws.
    pub fn get_string(&self, row: usize, col: usize) -> Option<String> {
        self.try_get_string(row, col).ok().flatten()
    }
}

/// `JdbcStatement`.
pub struct JdbcStatement {
    session: SessionRef,
    result: Option<JdbcResultSet>,
    update_count: i64,
    closed: bool,
}

/// `Command.filterConcurrentUpdate` for an embedded session: a statement that failed because a row was not found in
/// the primary index runs again until the lock timeout, and nothing else can change what it finds, so it ends with
/// `LOCK_TIMEOUT_1` (without parameters, as `DbException.get(LOCK_TIMEOUT_1, e)`).
fn embedded_error(e: DbException) -> DbException {
    if e.error_code == crate::message::ROW_NOT_FOUND_IN_PRIMARY_INDEX {
        return DbException::get(crate::message::LOCK_TIMEOUT_1, &[]);
    }
    e
}

impl JdbcStatement {
    pub fn execute(&mut self, sql: &str) -> Result<bool, DbException> {
        self.result = None;
        self.update_count = -1;
        let mut s = self.session.borrow_mut();
        let sql = translate_sql(sql)?;
        let command = s.prepare_command(&sql)?;
        // JdbcStatement.executeInternal: the command is closed once it ran
        if command.is_query() {
            let r = s.execute_query(&command, &[]).map_err(embedded_error)?;
            command.close();
            self.result = Some(JdbcResultSet::from_result(&mut s, &r)?);
            Ok(true)
        } else {
            self.update_count = s.execute_update(&command, &[]).map_err(embedded_error)?;
            command.close();
            Ok(false)
        }
    }

    pub fn execute_query(&mut self, sql: &str) -> Result<JdbcResultSet, DbException> {
        let mut s = self.session.borrow_mut();
        let sql = translate_sql(sql)?;
        let command = s.prepare_command(&sql)?;
        let r = s.execute_query(&command, &[]).map_err(embedded_error)?;
        command.close();
        JdbcResultSet::from_result(&mut s, &r)
    }

    pub fn execute_update(&mut self, sql: &str) -> Result<i64, DbException> {
        let mut s = self.session.borrow_mut();
        let sql = translate_sql(sql)?;
        let command = s.prepare_command(&sql)?;
        let n = s.execute_update(&command, &[]).map_err(embedded_error)?;
        command.close();
        Ok(n)
    }

    pub fn get_result_set(&self) -> Option<&JdbcResultSet> {
        self.result.as_ref()
    }

    pub fn get_update_count(&self) -> i64 {
        self.update_count
    }

    pub fn get_more_results(&mut self) -> bool {
        self.result = None;
        self.update_count = -1;
        false
    }

    pub fn get_fetch_size(&self) -> i32 {
        100
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn close(&mut self) {
        self.closed = true;
    }
}

/// `JdbcPreparedStatement`.
pub struct JdbcPreparedStatement {
    session: SessionRef,
    command: CommandContainer,
    params: Vec<Option<Value>>,
    batch: Vec<Vec<Option<Value>>>,
    result: Option<JdbcResultSet>,
    update_count: i64,
    closed: bool,
}

impl JdbcPreparedStatement {
    fn set(&mut self, index: i32, v: Value) -> Result<(), DbException> {
        let i = index as usize;
        if index < 1 || i > self.params.len() {
            return Err(DbException::get_invalid_value("parameterIndex", &index.to_string()));
        }
        self.params[i - 1] = Some(v);
        Ok(())
    }

    pub fn set_string(&mut self, i: i32, v: Option<String>) -> Result<(), DbException> {
        self.set(i, v.map_or(Value::Null, Value::Varchar))
    }

    pub fn set_int(&mut self, i: i32, v: i32) -> Result<(), DbException> {
        self.set(i, Value::Integer(v))
    }

    pub fn set_long(&mut self, i: i32, v: i64) -> Result<(), DbException> {
        self.set(i, Value::Bigint(v))
    }

    pub fn set_byte(&mut self, i: i32, v: i8) -> Result<(), DbException> {
        self.set(i, Value::Tinyint(v))
    }

    pub fn set_short(&mut self, i: i32, v: i16) -> Result<(), DbException> {
        self.set(i, Value::Smallint(v))
    }

    pub fn set_boolean(&mut self, i: i32, v: bool) -> Result<(), DbException> {
        self.set(i, Value::Boolean(v))
    }

    /// `setBytes`: `ValueVarbinary.get(x)` (a copy of the array), or NULL.
    pub fn set_bytes(&mut self, i: i32, v: Option<Vec<u8>>) -> Result<(), DbException> {
        self.set(i, v.map_or(Value::Null, Value::Varbinary))
    }

    pub fn set_null(&mut self, i: i32, _sql_type: i32) -> Result<(), DbException> {
        self.set(i, Value::Null)
    }

    fn values(&self) -> Result<Vec<Value>, DbException> {
        let mut out = Vec::with_capacity(self.params.len());
        for (i, p) in self.params.iter().enumerate() {
            match p {
                Some(v) => out.push(v.clone()),
                None => return Err(DbException::get(crate::message::PARAMETER_NOT_SET_1, &[&format!("#{}", i + 1)])),
            }
        }
        Ok(out)
    }

    pub fn execute_query(&mut self) -> Result<JdbcResultSet, DbException> {
        let values = self.values()?;
        let mut s = self.session.borrow_mut();
        let r = s.execute_query(&self.command, &values).map_err(embedded_error)?;
        JdbcResultSet::from_result(&mut s, &r)
    }

    pub fn execute_update(&mut self) -> Result<i64, DbException> {
        let values = self.values()?;
        self.session.borrow_mut().execute_update(&self.command, &values)
    }

    pub fn execute(&mut self) -> Result<bool, DbException> {
        self.result = None;
        self.update_count = -1;
        if self.command.is_query() {
            let rs = self.execute_query()?;
            self.result = Some(rs);
            Ok(true)
        } else {
            self.update_count = self.execute_update()?;
            Ok(false)
        }
    }

    pub fn get_result_set(&self) -> Option<&JdbcResultSet> {
        self.result.as_ref()
    }

    pub fn get_update_count(&self) -> i64 {
        self.update_count
    }

    /// `Query.hasOrder()` of the prepared command; `None` when it is not a query.
    pub fn has_order(&self) -> Option<bool> {
        self.command.has_order()
    }

    pub fn add_batch(&mut self) -> Result<(), DbException> {
        let values = self.values()?;
        self.batch.push(values.into_iter().map(Some).collect());
        Ok(())
    }

    pub fn clear_batch(&mut self) {
        self.batch.clear();
    }

    /// `JdbcPreparedStatement.executeBatch`: every entry runs; the first failure is reported with the counts
    /// (`Statement.EXECUTE_FAILED` = -3 for failed entries).
    pub fn execute_batch(&mut self) -> Result<Vec<i64>, (DbException, Vec<i64>)> {
        let batch = std::mem::take(&mut self.batch);
        let mut counts = Vec::with_capacity(batch.len());
        let mut first: Option<DbException> = None;
        // Command.executeBatchUpdate: auto-commit commits only after the last entry
        let size = batch.len();
        for (i, entry) in batch.into_iter().enumerate() {
            let values: Vec<Value> = entry.into_iter().map(|v| v.unwrap_or(Value::Null)).collect();
            match self.session.borrow_mut().execute_batch_entry(&self.command, &values, i + 1 == size) {
                Ok(n) => counts.push(n),
                Err(e) => {
                    counts.push(-3);
                    if first.is_none() {
                        first = Some(e);
                    }
                }
            }
        }
        match first {
            None => Ok(counts),
            Some(e) => Err((e, counts)),
        }
    }

    pub fn get_query_timeout(&self) -> i32 {
        self.session.borrow().query_timeout_seconds()
    }

    pub fn get_max_rows(&self) -> i64 {
        0
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// `JdbcPreparedStatement.close()`: `command.close()`.
    pub fn close(&mut self) {
        if !self.closed {
            self.command.close();
        }
        self.closed = true;
    }
}

/// `JdbcDatabaseMetaData` over `DatabaseMetaLocal`.
pub struct JdbcDatabaseMetaData {
    session: SessionRef,
}

impl JdbcDatabaseMetaData {
    /// The metadata calls that answer a result set; `None` for other methods.
    pub fn result_set_call(&self, method: &str, args: &[Arg]) -> Result<Option<JdbcResultSet>, DbException> {
        let mut s = self.session.borrow_mut();
        let Some(r) = crate::jdbc::meta::result_set_call(&mut s, method, args)? else { return Ok(None) };
        Ok(Some(JdbcResultSet::from_result(&mut s, &r)?))
    }

    /// The metadata getters that answer a scalar, as `String.valueOf` shows it; `None` for other methods.
    pub fn scalar(&self, method: &str) -> Result<Option<String>, DbException> {
        let mut s = self.session.borrow_mut();
        crate::jdbc::meta::scalar(&mut s, method)
    }
}

pub mod meta;
