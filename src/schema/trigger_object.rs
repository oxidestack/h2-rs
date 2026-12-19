//! `org.h2.schema.TriggerObject` (a trigger: `CREATE TRIGGER name ... ON table ... CALL 'class'`) and
//! `org.h2.api.Trigger`, the interface its class implements.
//!
//! h2-rs cannot load Java classes. A trigger class resolves instead through the class-name registry of
//! [`super::function_alias`], which holds a constructor for every trigger class an embedding program registered
//! ([`register_trigger_class`]; H2's test runner registers its fixtures, `org.h2.test.scripts.Trigger1` and others).
//! Triggers compiled from Java source (`CREATE TRIGGER ... AS '...'`) are not supported: h2-rs cannot compile Java.

use std::fmt;

use crate::message::{self, DbException};
use crate::value::Value;
use crate::value::type_info::TypeInfo;

use super::function_alias::{self, JavaInstance};
use super::schema_object_sql;

type R<T> = Result<T, DbException>;

/// `org.h2.api.Trigger` type constants.
pub mod trigger_type {
    pub const INSERT: i32 = 1;
    pub const UPDATE: i32 = 2;
    pub const DELETE: i32 = 4;
    pub const SELECT: i32 = 8;
}

/// `TriggerObject.DEFAULT_QUEUE_SIZE`.
pub const DEFAULT_QUEUE_SIZE: i32 = 1024;

/// A Java exception other than `SQLException` that a ported trigger throws: its class and message
/// (`Throwable.toString()` is `class: message`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JavaException {
    pub class: &'static str,
    pub message: Option<String>,
}

impl JavaException {
    pub fn new(class: &'static str, message: impl Into<String>) -> JavaException {
        JavaException { class, message: Some(message.into()) }
    }

    /// `NullPointerException` (helpful messages are a JVM detail; the message is left out).
    pub fn null_pointer() -> JavaException {
        JavaException { class: "java.lang.NullPointerException", message: None }
    }

    /// The `ClassCastException` of casting an object of class `from` to class `to` (both in `java.base`).
    pub fn class_cast(from: &str, to: &str) -> JavaException {
        JavaException::new(
            "java.lang.ClassCastException",
            format!(
                "class {from} cannot be cast to class {to} ({from} and {to} are in module java.base of loader \
                 'bootstrap')"
            ),
        )
    }
}

impl fmt::Display for JavaException {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.message {
            Some(m) => write!(f, "{}: {m}", self.class),
            None => f.write_str(self.class),
        }
    }
}

/// What a trigger method throws: an `SQLException` (a [`DbException`], e.g. from a statement the trigger ran) or
/// any other Java exception.
#[derive(Clone, Debug)]
pub enum TriggerError {
    Sql(DbException),
    Java(JavaException),
}

impl From<DbException> for TriggerError {
    fn from(e: DbException) -> TriggerError {
        TriggerError::Sql(e)
    }
}

impl From<JavaException> for TriggerError {
    fn from(e: JavaException) -> TriggerError {
        TriggerError::Java(e)
    }
}

impl TriggerError {
    /// `Throwable.toString()`. A `DbException` is a `RuntimeException` whose message is that of its
    /// `SQLException`.
    fn java_to_string(&self) -> String {
        match self {
            TriggerError::Sql(e) => format!("org.h2.message.DbException: {}", e.message()),
            TriggerError::Java(e) => e.to_string(),
        }
    }
}

/// The connection (`java.sql.Connection`) a trigger is given: statements run in the session that fired it.
pub trait TriggerConnection {
    /// `prepareStatement(sql)` with `params` set, `executeQuery()`: the rows.
    fn query(&mut self, sql: &str, params: &[Value]) -> R<Vec<Vec<Value>>>;
    /// [`TriggerConnection::query`] with the result's columns (label and type) as well, which a ported method that
    /// returns the `ResultSet` of a statement needs (`ResultSetMetaData`).
    fn query_with_columns(&mut self, _sql: &str, _params: &[Value]) -> R<(Vec<(String, TypeInfo)>, Vec<Vec<Value>>)> {
        Err(DbException::unsupported("result metadata of statements run by a Java method"))
    }
    /// `prepareStatement(sql)` with `params` set, `executeUpdate()`: the update count.
    fn update(&mut self, sql: &str, params: &[Value]) -> R<i64>;
    /// `commit()`: the `COMMIT` command (`JdbcConnection.commit`).
    fn commit(&mut self) -> R<()> {
        self.update("COMMIT", &[]).map(|_| ())
    }
    /// `rollback()`: the `ROLLBACK` command (`JdbcConnection.rollbackInternal`).
    fn rollback(&mut self) -> R<()> {
        self.update("ROLLBACK", &[]).map(|_| ())
    }
}

/// A connection on which h2-rs cannot run statements.
pub struct NoConnection;

impl TriggerConnection for NoConnection {
    fn query(&mut self, _sql: &str, _params: &[Value]) -> R<Vec<Vec<Value>>> {
        Err(DbException::unsupported("statements run by a trigger"))
    }

    fn update(&mut self, _sql: &str, _params: &[Value]) -> R<i64> {
        Err(DbException::unsupported("statements run by a trigger"))
    }
}

/// `org.h2.api.Trigger`, ported. A row is the column values as `TriggerObject.convertToObjectList` hands them to
/// the trigger: each [`Value`] stands for the Java object `ValueToObjectConverter.valueToDefaultObject` makes of it
/// ([`java_class`] names its class), `Value::Null` for `null`. What a BEFORE trigger stores into the new row goes
/// back through `objectToValue` and `Table.convertUpdateRow`.
pub trait Trigger: Send {
    /// `init(conn, schemaName, triggerName, tableName, before, type)`.
    fn init(
        &mut self,
        _conn: &mut dyn TriggerConnection,
        _schema: &str,
        _trigger: &str,
        _table: &str,
        _before: bool,
        _type_mask: i32,
    ) -> Result<(), TriggerError> {
        Ok(())
    }

    /// `fire(conn, oldRow, newRow)`; both are `None` for a statement trigger.
    fn fire(
        &mut self,
        conn: &mut dyn TriggerConnection,
        old: Option<&[Value]>,
        new: Option<&mut [Value]>,
    ) -> Result<(), TriggerError>;

    /// `close()`.
    fn close(&mut self) {}

    /// `remove()`.
    fn remove(&mut self) {}
}

/// A constructor of a trigger class (`getDeclaredConstructor().newInstance()`).
pub type TriggerConstructor = fn() -> Box<dyn Trigger>;

/// Registers (or replaces) a class implementing `org.h2.api.Trigger` (`JdbcUtils.addClassFactory`).
pub fn register_trigger_class(name: &str, constructor: TriggerConstructor) {
    function_alias::register_constructor(name, function_alias::JavaConstructor::Trigger(constructor));
}

/// The class `ValueToObjectConverter.valueToDefaultObject` makes of a value (`Object.getClass().getName()`).
pub fn java_class(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Boolean(_) => "java.lang.Boolean",
        Value::Tinyint(_) => "java.lang.Byte",
        Value::Smallint(_) => "java.lang.Short",
        Value::Integer(_) => "java.lang.Integer",
        Value::Bigint(_) => "java.lang.Long",
        Value::Numeric { .. } | Value::Decfloat { .. } => "java.math.BigDecimal",
        Value::Double(_) => "java.lang.Double",
        Value::Real(_) => "java.lang.Float",
        Value::Time(_) => "java.sql.Time",
        Value::TimeTz { .. } => "java.time.OffsetTime",
        Value::Date(_) => "java.sql.Date",
        Value::Timestamp { .. } => "java.sql.Timestamp",
        Value::TimestampTz { .. } => "java.time.OffsetDateTime",
        Value::Varbinary(_) | Value::Binary(_) | Value::Geometry(_) | Value::Json(_) => "[B",
        Value::JavaObject(_) => "java.lang.Object",
        Value::Uuid { .. } => "java.util.UUID",
        Value::Varchar(_) | Value::VarcharIgnorecase(_) | Value::Char(_) => "java.lang.String",
        Value::Enum { .. } => "java.lang.String",
        Value::Interval { .. } => "org.h2.api.Interval",
        Value::Blob { .. } => "org.h2.jdbc.JdbcBlob",
        Value::Clob { .. } => "org.h2.jdbc.JdbcClob",
        Value::Array(_) => "[Ljava.lang.Object;",
        Value::Row(_) => "org.h2.jdbc.JdbcResultSet",
    }
}

/// `(int) o` of an object a trigger was handed: an `Integer` unboxed, otherwise the exception the cast throws.
pub fn unbox_int(v: &Value) -> Result<i32, JavaException> {
    match v {
        Value::Integer(i) => Ok(*i),
        Value::Null => Err(JavaException::null_pointer()),
        other => Err(JavaException::class_cast(java_class(other), "java.lang.Integer")),
    }
}

/// `(long) o` of an object a trigger was handed.
pub fn unbox_long(v: &Value) -> Result<i64, JavaException> {
    match v {
        Value::Bigint(i) => Ok(*i),
        Value::Null => Err(JavaException::null_pointer()),
        other => Err(JavaException::class_cast(java_class(other), "java.lang.Long")),
    }
}

/// `(Long) o`: `None` for `null`.
pub fn cast_long(v: &Value) -> Result<Option<i64>, JavaException> {
    match v {
        Value::Null => Ok(None),
        other => unbox_long(other).map(Some),
    }
}

/// What the trigger fires on: a table or a view (`TriggerObject.table`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TriggerTarget {
    Table(i32),
    View(i32),
}

/// `org.h2.schema.TriggerObject`.
pub struct TriggerObject {
    pub id: i32,
    pub schema: String,
    pub name: String,
    pub target: TriggerTarget,
    pub insteadof: bool,
    pub before: bool,
    pub type_mask: i32,
    pub row_based: bool,
    pub on_rollback: bool,
    pub queue_size: i32,
    pub no_wait: bool,
    pub trigger_class_name: String,
    pub comment: Option<String>,
    /// `triggerCallback`: loaded on first use (`load()`); `None` again after a failed load ("try again later").
    pub callback: Option<Box<dyn Trigger>>,
}

impl fmt::Debug for TriggerObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TriggerObject")
            .field("id", &self.id)
            .field("schema", &self.schema)
            .field("name", &self.name)
            .field("target", &self.target)
            .field("class", &self.trigger_class_name)
            .field("loaded", &self.callback.is_some())
            .finish()
    }
}

impl TriggerObject {
    /// `load()`: instantiates the class and calls `init` on the first use. `table` is the name of the table or
    /// view; a failure leaves the trigger unloaded and is `ERROR_CREATING_TRIGGER_OBJECT_3`.
    pub fn load(&mut self, table: &str) -> R<()> {
        if self.callback.is_some() {
            return Ok(());
        }
        let r = (|| -> Result<Box<dyn Trigger>, TriggerError> {
            let instance = function_alias::new_instance(&self.trigger_class_name)?;
            let JavaInstance::Trigger(mut t) = instance else {
                return Err(JavaException::class_cast(&self.trigger_class_name, "org.h2.api.Trigger").into());
            };
            t.init(&mut NoConnection, &self.schema, &self.name, table, self.before, self.type_mask)?;
            Ok(t)
        })();
        match r {
            Ok(t) => {
                self.callback = Some(t);
                Ok(())
            }
            Err(e) => Err(DbException::get(
                message::ERROR_CREATING_TRIGGER_OBJECT_3,
                &[&self.name, &self.trigger_class_name, &e.java_to_string()],
            )),
        }
    }

    /// `getErrorExecutingTrigger(e)`.
    pub fn error_executing(&self, e: TriggerError) -> DbException {
        error_executing(&self.name, &self.trigger_class_name, e)
    }

    /// `isSelectTrigger()`.
    pub fn is_select_trigger(&self) -> bool {
        self.type_mask & trigger_type::SELECT != 0
    }

    /// `getTypeNameList(builder)`.
    pub fn type_name_list(&self) -> String {
        let mut names = Vec::new();
        for (bit, name) in [
            (trigger_type::INSERT, "INSERT"),
            (trigger_type::UPDATE, "UPDATE"),
            (trigger_type::DELETE, "DELETE"),
            (trigger_type::SELECT, "SELECT"),
        ] {
            if self.type_mask & bit != 0 {
                names.push(name);
            }
        }
        if self.on_rollback {
            names.push("ROLLBACK");
        }
        names.join(", ")
    }

    /// `getCreateSQLForCopy(table, quotedName)`; `table_sql` is the table's `getSQL(DEFAULT_SQL_FLAGS)`.
    pub fn get_create_sql_for_copy(&self, table_sql: &str, quoted_name: &str) -> String {
        let mut b = String::from("CREATE FORCE TRIGGER ");
        b.push_str(quoted_name);
        b.push_str(if self.insteadof {
            " INSTEAD OF "
        } else if self.before {
            " BEFORE "
        } else {
            " AFTER "
        });
        b.push_str(&self.type_name_list());
        b.push_str(" ON ");
        b.push_str(table_sql);
        if self.row_based {
            b.push_str(" FOR EACH ROW");
        }
        if self.no_wait {
            b.push_str(" NOWAIT");
        } else {
            b.push_str(&format!(" QUEUE {}", self.queue_size));
        }
        b.push_str(" CALL ");
        crate::util::string_utils::quote_string_sql(&mut b, &self.trigger_class_name);
        b
    }

    /// `getCreateSQL()`.
    pub fn get_create_sql(&self, table_sql: &str) -> String {
        self.get_create_sql_for_copy(table_sql, &schema_object_sql(&self.schema, &self.name))
    }
}

/// `TriggerObject.getErrorExecutingTrigger(e)` of the trigger `name` of class `class`.
pub fn error_executing(name: &str, class: &str, e: TriggerError) -> DbException {
    match e {
        TriggerError::Sql(e) => e,
        TriggerError::Java(j) => DbException::get(message::ERROR_EXECUTING_TRIGGER_3, &[name, class, &j.to_string()]),
    }
}

/// `CreateTrigger.update()`'s flag checks, which come before the table is looked up.
pub fn check_flags(type_mask: i32, row_based: bool, on_rollback: bool) -> R<()> {
    use trigger_type::*;
    if type_mask & SELECT != 0 {
        if row_based {
            return Err(DbException::get(message::INVALID_TRIGGER_FLAGS_1, &["SELECT + FOR EACH ROW"]));
        }
        if on_rollback {
            return Err(DbException::get(message::INVALID_TRIGGER_FLAGS_1, &["SELECT + ROLLBACK"]));
        }
    } else if type_mask & (INSERT | UPDATE | DELETE) == 0 {
        if on_rollback {
            return Err(DbException::get(
                message::INVALID_TRIGGER_FLAGS_1,
                &["(!INSERT & !UPDATE & !DELETE) + ROLLBACK"],
            ));
        }
        return Err(DbException::internal("trigger without a type"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Noop;

    impl Trigger for Noop {
        fn fire(
            &mut self,
            _conn: &mut dyn TriggerConnection,
            _old: Option<&[Value]>,
            new: Option<&mut [Value]>,
        ) -> Result<(), TriggerError> {
            if let Some(n) = new {
                n[0] = Value::Integer(unbox_int(&n[0])? + 1);
            }
            Ok(())
        }
    }

    fn trigger(class: &str) -> TriggerObject {
        TriggerObject {
            id: 3,
            schema: "PUBLIC".into(),
            name: "T1".into(),
            target: TriggerTarget::Table(1),
            insteadof: false,
            before: true,
            type_mask: trigger_type::INSERT | trigger_type::UPDATE,
            row_based: true,
            on_rollback: false,
            queue_size: DEFAULT_QUEUE_SIZE,
            no_wait: false,
            trigger_class_name: class.into(),
            comment: None,
            callback: None,
        }
    }

    #[test]
    fn unknown_class_fails_to_load_and_retries() {
        let mut t = trigger("com.Unknown");
        let e = t.load("TEST").unwrap_err();
        assert_eq!(e.error_code, message::ERROR_CREATING_TRIGGER_OBJECT_3);
        assert_eq!(
            e.message(),
            "Error creating or initializing trigger \"T1\" object, class \"com.Unknown\", cause: \
             \"org.h2.message.DbException: Class \"\"com.Unknown\"\" not found [90086-230]\"; see root cause for \
             details [90043-230]"
        );
        assert!(t.callback.is_none());
    }

    #[test]
    fn registered_class_loads_and_fires() {
        register_trigger_class("h2rs.test.Noop", || Box::new(Noop));
        let mut t = trigger("h2rs.test.Noop");
        t.load("TEST").unwrap();
        let mut row = [Value::Integer(1)];
        t.callback.as_mut().unwrap().fire(&mut NoConnection, None, Some(&mut row)).unwrap();
        assert_eq!(row[0], Value::Integer(2));
        let mut row = [Value::Varchar("a".into())];
        let e = t.callback.as_mut().unwrap().fire(&mut NoConnection, None, Some(&mut row)).unwrap_err();
        let e = t.error_executing(e);
        assert_eq!(e.error_code, message::ERROR_EXECUTING_TRIGGER_3);
        assert!(e.message().contains("java.lang.ClassCastException: class java.lang.String cannot be cast"));
    }

    #[test]
    fn create_sql_and_flags() {
        let t = trigger("org.h2.test.scripts.Trigger1");
        assert_eq!(
            t.get_create_sql("\"PUBLIC\".\"TEST\""),
            "CREATE FORCE TRIGGER \"PUBLIC\".\"T1\" BEFORE INSERT, UPDATE ON \"PUBLIC\".\"TEST\" FOR EACH ROW \
             QUEUE 1024 CALL 'org.h2.test.scripts.Trigger1'"
        );
        let e = check_flags(trigger_type::SELECT, true, false).unwrap_err();
        assert_eq!(e.error_code, message::INVALID_TRIGGER_FLAGS_1);
        assert_eq!(e.original_message, "Invalid trigger flags: \"SELECT + FOR EACH ROW\"");
        assert!(check_flags(0, false, true).is_err());
        assert!(check_flags(trigger_type::DELETE, true, true).is_ok());
    }
}
