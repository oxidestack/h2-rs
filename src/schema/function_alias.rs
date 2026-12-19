//! `org.h2.schema.FunctionAlias` (a user-defined function: `CREATE ALIAS name FOR 'class.method'`) and the
//! class-name registry that stands for `JdbcUtils.loadUserClass`.
//!
//! h2-rs cannot load Java classes. A class name resolves instead through a registry of Rust ports of the class's
//! public static methods, as H2 resolves it through its `ClassFactory` list before the class loader
//! (`JdbcUtils.loadUserClass`). The registry starts with the JDK statics H2's own test scripts name; an embedding
//! program (a test runner porting H2's fixtures) adds classes with [`register_class`]. Aliases compiled from Java
//! source (`CREATE ALIAS name AS '...'`) are not supported: h2-rs cannot compile Java.

use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

use crate::message::{self, DbException};
use crate::util::big_decimal::{java_double_to_string, java_float_to_string};
use crate::value::Value;
use crate::value::ops::{self, Conversion};
use crate::value::type_info::TypeInfo;

use super::schema_object_sql;
use super::trigger_object::{TriggerConnection, TriggerError};

type R<T> = Result<T, DbException>;

/// A Java class in a method signature (the ones the registered methods use).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JavaType {
    Void,
    Int,
    Long,
    Float,
    Double,
    /// `boolean`.
    Boolean,
    /// `byte`.
    Byte,
    /// `short`.
    Short,
    /// `java.lang.Integer`.
    Integer,
    String,
    CharSequence,
    Duration,
    /// `java.io.Reader` (a CLOB result).
    Reader,
    /// `java.io.InputStream` (a BLOB result).
    InputStream,
    /// `java.sql.Blob`.
    Blob,
    /// `java.sql.Clob`.
    Clob,
    /// `java.util.UUID`.
    Uuid,
    /// `java.math.BigDecimal`.
    BigDecimal,
    /// `org.locationtech.jts.geom.Geometry` (a GEOMETRY value, its EWKB).
    Geometry,
    /// `java.lang.String[]`.
    StringArray,
    /// `int[]` (`int...`).
    IntArray,
    /// `double[]` (`double...`).
    DoubleArray,
    /// `java.sql.ResultSet` (a function table; only as a return class).
    ResultSet,
}

impl JavaType {
    /// `Class.getName()`.
    pub fn name(self) -> &'static str {
        match self {
            JavaType::Void => "void",
            JavaType::Int => "int",
            JavaType::Long => "long",
            JavaType::Float => "float",
            JavaType::Double => "double",
            JavaType::Boolean => "boolean",
            JavaType::Byte => "byte",
            JavaType::Short => "short",
            JavaType::Integer => "java.lang.Integer",
            JavaType::String => "java.lang.String",
            JavaType::CharSequence => "java.lang.CharSequence",
            JavaType::Duration => "java.time.Duration",
            JavaType::Reader => "java.io.Reader",
            JavaType::InputStream => "java.io.InputStream",
            JavaType::Blob => "java.sql.Blob",
            JavaType::Clob => "java.sql.Clob",
            JavaType::Uuid => "java.util.UUID",
            JavaType::BigDecimal => "java.math.BigDecimal",
            JavaType::Geometry => "org.locationtech.jts.geom.Geometry",
            JavaType::StringArray => "[Ljava.lang.String;",
            JavaType::IntArray => "[I",
            JavaType::DoubleArray => "[D",
            JavaType::ResultSet => "java.sql.ResultSet",
        }
    }

    /// `Class.getTypeName()` (what `Method.toString()` prints): arrays as `int[]`.
    pub fn type_name(self) -> &'static str {
        match self {
            JavaType::StringArray => "java.lang.String[]",
            JavaType::IntArray => "int[]",
            JavaType::DoubleArray => "double[]",
            other => other.name(),
        }
    }

    /// The component class of an array class.
    pub fn component(self) -> Option<JavaType> {
        match self {
            JavaType::StringArray => Some(JavaType::String),
            JavaType::IntArray => Some(JavaType::Int),
            JavaType::DoubleArray => Some(JavaType::Double),
            _ => None,
        }
    }

    /// `Class.isPrimitive()`.
    pub fn is_primitive(self) -> bool {
        matches!(
            self,
            JavaType::Void
                | JavaType::Int
                | JavaType::Long
                | JavaType::Float
                | JavaType::Double
                | JavaType::Boolean
                | JavaType::Byte
                | JavaType::Short
        )
    }

    /// `ValueToObjectConverter2.classToType(clazz)`.
    pub fn type_info(self) -> TypeInfo {
        match self {
            JavaType::Void => TypeInfo::NULL,
            JavaType::Int => TypeInfo::INTEGER,
            JavaType::Long => TypeInfo::BIGINT,
            JavaType::Float => TypeInfo::REAL,
            JavaType::Double => TypeInfo::DOUBLE,
            JavaType::Boolean => TypeInfo::BOOLEAN,
            JavaType::Byte => TypeInfo::of(crate::value::type_info::vt::TINYINT),
            JavaType::Short => TypeInfo::of(crate::value::type_info::vt::SMALLINT),
            JavaType::Integer => TypeInfo::INTEGER,
            JavaType::String => TypeInfo::VARCHAR,
            // CharSequence is none of the classes classToType knows: JAVA_OBJECT
            JavaType::CharSequence => TypeInfo::of(crate::value::type_info::vt::JAVA_OBJECT),
            JavaType::Duration => TypeInfo::get(crate::value::type_info::vt::INTERVAL_DAY_TO_SECOND, 18, 9, None),
            JavaType::Reader => TypeInfo::of(crate::value::type_info::vt::CLOB),
            JavaType::InputStream | JavaType::Blob => TypeInfo::of(crate::value::type_info::vt::BLOB),
            JavaType::Clob => TypeInfo::of(crate::value::type_info::vt::CLOB),
            JavaType::Uuid => TypeInfo::UUID,
            JavaType::BigDecimal => TypeInfo::of(crate::value::type_info::vt::NUMERIC),
            JavaType::Geometry => TypeInfo::of(crate::value::type_info::vt::GEOMETRY),
            JavaType::StringArray | JavaType::IntArray | JavaType::DoubleArray => TypeInfo::get(
                crate::value::type_info::vt::ARRAY,
                -1,
                0,
                Some(crate::value::type_info::ExtTypeInfo::Array(Box::new(self.component().unwrap().type_info()))),
            ),
            // a ResultSet is none of the classes classToType knows: the engine runs it as a function table
            JavaType::ResultSet => TypeInfo::of(crate::value::type_info::vt::NULL),
        }
    }
}

/// A Java exception a ported method throws: its message (`Throwable.getMessage()`).
#[derive(Clone, Debug)]
pub struct JavaThrowable {
    pub message: Option<String>,
}

impl JavaThrowable {
    pub fn new(message: impl Into<String>) -> JavaThrowable {
        JavaThrowable { message: Some(message.into()) }
    }
}

/// The Rust port of a static method: called with the argument values converted to its parameter classes
/// (`Value::Null` for a null object), it returns the value of its return class (`Value::Null` for void).
pub type JavaCall = fn(&[Value]) -> Result<Value, JavaThrowable>;

/// The rows a ported method returns as a `java.sql.ResultSet` (a `SimpleResultSet`): its columns (name and type)
/// and its rows.
#[derive(Clone, Debug)]
pub struct JavaTable {
    pub columns: Vec<(String, TypeInfo)>,
    pub rows: Vec<Vec<Value>>,
}

/// The Rust port of a static method that returns a `ResultSet`, called as [`JavaCall`] is.
pub type JavaTableCall = fn(&[Value]) -> Result<JavaTable, JavaThrowable>;

/// The Rust port of a static method that takes the session's `Connection` and runs statements on it, as
/// [`JavaCall`] is called. An `SQLException` of a statement is [`TriggerError::Sql`] and reaches the caller
/// unchanged (`DbException.convertInvocation`).
pub type SqlCall = fn(&mut dyn TriggerConnection, &[Value]) -> Result<Value, TriggerError>;

/// [`SqlCall`] of a method that returns a `ResultSet`.
pub type SqlTableCall = fn(&mut dyn TriggerConnection, &[Value]) -> Result<JavaTable, TriggerError>;

/// A public static method of a registered class (`java.lang.reflect.Method`).
#[derive(Clone, Debug)]
pub struct JavaMethod {
    pub class: String,
    pub name: &'static str,
    pub params: Vec<JavaType>,
    pub ret: JavaType,
    /// `throws` clause of `Method.toString()`.
    pub throws: &'static str,
    pub call: JavaCall,
    /// The port of a method returning a `ResultSet` (`ret` is [`JavaType::ResultSet`]).
    pub table: Option<JavaTableCall>,
    /// The method takes a `java.sql.Connection` as its first parameter, which `params` does not list (it is not
    /// an SQL argument).
    pub conn: bool,
    /// The last parameter (an array class) is declared `...`.
    pub var_args: bool,
    /// A method that takes the session's `Connection` as its first parameter (not an SQL argument) and reads
    /// its tables: the engine evaluates the call with the command's context.
    pub session: Option<SessionHelper>,
    /// A method that runs statements on the session's `Connection` (`conn` is set): the port of its body.
    pub sql: Option<SqlCall>,
    /// [`JavaMethod::sql`] of a method returning a `ResultSet` (`ret` is [`JavaType::ResultSet`]).
    pub sql_table: Option<SqlTableCall>,
}

/// The `ScriptCommand` helpers a script calls, which read the session's `SYSTEM_LOB_STREAM` temporary table
/// (`ScriptCommand.getLobStream(conn, column, id)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionHelper {
    /// `combineClob(Connection, int)`: the parts of `CDATA` of the LOB, in `PART` order.
    CombineClob,
    /// `combineBlob(Connection, int)`: the parts of `BDATA`.
    CombineBlob,
}

impl JavaMethod {
    fn new(class: &str, name: &'static str, params: &[JavaType], ret: JavaType, call: JavaCall) -> JavaMethod {
        JavaMethod {
            class: class.to_string(),
            name,
            params: params.to_vec(),
            ret,
            throws: "",
            call,
            table: None,
            conn: false,
            var_args: false,
            session: None,
            sql: None,
            sql_table: None,
        }
    }

    /// The number of parameters `JavaMethod.getParameterCount()` reports (a `Connection` is not counted).
    pub fn arity(&self) -> usize {
        self.params.len()
    }

    /// `JavaMethod.getValue`'s test of whether `count` SQL arguments fit: exactly, or with `...` one fewer.
    pub fn accepts(&self, count: usize) -> bool {
        self.params.len() == count || (self.var_args && self.params.len() <= count + 1)
    }

    /// `FunctionAlias.getMethodSignature(m)`: the name and the parameter classes, no spaces.
    pub fn signature(&self) -> String {
        let conn = self.conn.then_some("java.sql.Connection");
        let names = conn.into_iter().chain(self.params.iter().map(|p| p.name())).collect::<Vec<_>>();
        format!("{}({})", self.name, names.join(","))
    }

    /// `Method.toString()`.
    pub fn to_java_string(&self) -> String {
        let conn = self.conn.then_some("java.sql.Connection");
        let names = conn.into_iter().chain(self.params.iter().map(|p| p.type_name())).collect::<Vec<_>>();
        let mut s = format!("public static {} {}.{}({})", self.ret.type_name(), self.class, self.name, names.join(","));
        if !self.throws.is_empty() {
            s.push_str(" throws ");
            s.push_str(self.throws);
        }
        s
    }
}

/// The registered classes: their methods (index = method id, never reused) and, by class name, the ids of their
/// public static methods in `Class.getMethods()` order.
#[derive(Default)]
struct Registry {
    methods: Vec<&'static JavaMethod>,
    classes: HashMap<String, Vec<u32>>,
    /// The public no-argument constructors of the registered classes that have one.
    constructors: HashMap<String, JavaConstructor>,
}

/// An instance of a registered class, by the H2 interface it implements.
pub enum JavaInstance {
    /// `org.h2.api.Trigger`.
    Trigger(Box<dyn super::trigger_object::Trigger>),
    /// `org.h2.api.Aggregate`.
    Aggregate(Box<dyn super::user_aggregate::Aggregate>),
}

/// A public no-argument constructor (`getDeclaredConstructor().newInstance()`), by the interface its class
/// implements.
#[derive(Clone, Copy)]
pub enum JavaConstructor {
    Trigger(fn() -> Box<dyn super::trigger_object::Trigger>),
    Aggregate(fn() -> Box<dyn super::user_aggregate::Aggregate>),
}

static REGISTRY: LazyLock<RwLock<Registry>> = LazyLock::new(|| {
    let mut r = Registry::default();
    for (class, methods) in jdk_classes() {
        add_class(&mut r, &class, methods);
    }
    RwLock::new(r)
});

fn add_class(r: &mut Registry, name: &str, methods: Vec<JavaMethod>) {
    let ids = methods
        .into_iter()
        .map(|m| {
            r.methods.push(Box::leak(Box::new(m)));
            (r.methods.len() - 1) as u32
        })
        .collect();
    r.classes.insert(name.to_string(), ids);
}

/// Registers (or replaces) a class: its public static methods in `getMethods()` order (`JdbcUtils.addClassFactory`).
pub fn register_class(name: &str, methods: Vec<JavaMethod>) {
    let methods = methods.into_iter().map(|m| JavaMethod { class: name.to_string(), ..m }).collect();
    add_class(&mut REGISTRY.write().unwrap(), name, methods);
}

/// Registers (or replaces) the public no-argument constructor of a class (`JdbcUtils.addClassFactory`).
pub fn register_constructor(name: &str, constructor: JavaConstructor) {
    let mut r = REGISTRY.write().unwrap();
    r.classes.entry(name.to_string()).or_default();
    r.constructors.insert(name.to_string(), constructor);
}

/// `JdbcUtils.loadUserClass(className).getDeclaredConstructor().newInstance()`: CLASS_NOT_FOUND_1 for a class
/// the registry does not know (thrown as a `DbException`), `NoSuchMethodException` for one without a
/// constructor.
pub fn new_instance(class_name: &str) -> Result<JavaInstance, super::trigger_object::TriggerError> {
    let r = REGISTRY.read().unwrap();
    if !r.classes.contains_key(class_name) {
        return Err(DbException::get(message::CLASS_NOT_FOUND_1, &[class_name]).into());
    }
    match r.constructors.get(class_name) {
        Some(JavaConstructor::Trigger(c)) => Ok(JavaInstance::Trigger(c())),
        Some(JavaConstructor::Aggregate(c)) => Ok(JavaInstance::Aggregate(c())),
        None => Err(super::trigger_object::JavaException::new(
            "java.lang.NoSuchMethodException",
            format!("{class_name}.<init>()"),
        )
        .into()),
    }
}

/// A registered method by id.
pub fn method(id: u32) -> &'static JavaMethod {
    REGISTRY.read().unwrap().methods[id as usize]
}

/// `JdbcUtils.loadUserClass(className).getMethods()`, static ones: the ids of the class's methods.
fn load_user_class(class_name: &str) -> R<Vec<u32>> {
    REGISTRY
        .read()
        .unwrap()
        .classes
        .get(class_name)
        .cloned()
        .ok_or_else(|| DbException::get(message::CLASS_NOT_FOUND_1, &[class_name]))
}

/// A `JavaFunction` as an expression holds it: the method, the alias's name (interned: an expression node is
/// `Copy`) and whether the alias is DETERMINISTIC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct JavaRef {
    pub method: u32,
    pub alias: u32,
    pub deterministic: bool,
}

impl JavaRef {
    /// `functionAlias.getSQL(builder, sqlFlags)` with the call's arguments.
    pub fn sql(self, args: &[String], quote: &dyn Fn(&str) -> String) -> String {
        let (schema, name) = interned_name(self.alias);
        format!("{}.{}({})", quote(&schema), quote(&name), args.join(", "))
    }

    /// `JavaMethod.getDataType()`.
    pub fn type_info(self) -> TypeInfo {
        method(self.method).ret.type_info()
    }
}

/// The (schema, name) pairs of the aliases calls were read for.
static NAMES: LazyLock<RwLock<Vec<(String, String)>>> = LazyLock::new(|| RwLock::new(Vec::new()));

/// The number standing for an alias's schema and name.
pub fn intern_name(schema: &str, name: &str) -> u32 {
    if let Some(i) = NAMES.read().unwrap().iter().position(|(s, n)| s == schema && n == name) {
        return i as u32;
    }
    let mut names = NAMES.write().unwrap();
    if let Some(i) = names.iter().position(|(s, n)| s == schema && n == name) {
        return i as u32;
    }
    names.push((schema.to_string(), name.to_string()));
    (names.len() - 1) as u32
}

/// The schema and name [`intern_name`] numbered.
pub fn interned_name(i: u32) -> (String, String) {
    NAMES.read().unwrap()[i as usize].clone()
}

/// `FunctionAlias`: a user-defined function of a schema.
#[derive(Clone, Debug)]
pub struct FunctionAlias {
    pub id: i32,
    pub schema: String,
    pub name: String,
    /// `className` / `methodName` (`methodName` may be a signature: `parseInt(java.lang.String,int)`).
    pub class_name: String,
    pub method_name: String,
    pub deterministic: bool,
    pub comment: Option<String>,
}

impl FunctionAlias {
    /// `FunctionAlias.newInstance`: splits `class.method` (spaces already removed); `init(force)` loads the
    /// methods, whose failure only `FORCE` ignores.
    pub fn new(
        id: i32,
        schema: &str,
        name: &str,
        java_class_method: &str,
        deterministic: bool,
        force: bool,
    ) -> R<FunctionAlias> {
        let paren = java_class_method.find('(');
        let last_dot = java_class_method[..paren.unwrap_or(java_class_method.len())].rfind('.');
        let Some(last_dot) = last_dot else {
            return Err(DbException::get(message::SYNTAX_ERROR_1, &[java_class_method]));
        };
        let alias = FunctionAlias {
            id,
            schema: schema.to_string(),
            name: name.to_string(),
            class_name: java_class_method[..last_dot].to_string(),
            method_name: java_class_method[last_dot + 1..].to_string(),
            deterministic,
            comment: None,
        };
        if let Err(e) = alias.java_methods() {
            if !force {
                return Err(e);
            }
        }
        Ok(alias)
    }

    /// `getJavaMethods()` (`loadClass`): the matching static methods, each with a different parameter count, in
    /// `JavaMethod.compareTo` order.
    pub fn java_methods(&self) -> R<Vec<u32>> {
        let mut list: Vec<(u32, usize)> = Vec::new();
        for (i, id) in load_user_class(&self.class_name)?.into_iter().enumerate() {
            let m = method(id);
            if m.name == self.method_name || m.signature() == self.method_name {
                for &(old, _) in &list {
                    if method(old).params.len() == m.params.len() {
                        return Err(DbException::get(
                            message::METHODS_MUST_HAVE_DIFFERENT_PARAMETER_COUNTS_2,
                            &[&method(old).to_java_string(), &m.to_java_string()],
                        ));
                    }
                }
                list.push((id, i));
            }
        }
        if list.is_empty() {
            return Err(DbException::get(
                message::PUBLIC_STATIC_JAVA_METHOD_NOT_FOUND_1,
                &[&format!("{} ({})", self.method_name, self.class_name)],
            ));
        }
        // no var-args or connection parameters among the registered methods: by parameter count, then id
        list.sort_by_key(|&(id, i)| (method(id).params.len(), i));
        Ok(list.into_iter().map(|(id, _)| id).collect())
    }

    /// `findJavaMethod(args)`: the method taking `count` arguments.
    pub fn find_java_method(&self, count: usize) -> R<u32> {
        self.java_methods()?.into_iter().find(|&id| method(id).accepts(count)).ok_or_else(|| {
            DbException::get(
                message::METHOD_NOT_FOUND_1,
                &[&format!("{} ({}, parameter count: {count})", self.name, self.class_name)],
            )
        })
    }

    /// `getCreateSQL()`.
    pub fn get_create_sql(&self) -> String {
        let mut b = format!("CREATE FORCE ALIAS {}", schema_object_sql(&self.schema, &self.name));
        if self.deterministic {
            b.push_str(" DETERMINISTIC");
        }
        b.push_str(" FOR ");
        crate::util::string_utils::quote_string_sql(&mut b, &format!("{}.{}", self.class_name, self.method_name));
        b
    }
}

/// `ValueToObjectConverter.valueToObject(type, value)`: the argument as the parameter class holds it.
fn to_java_arg(v: &Value, p: JavaType) -> R<Value> {
    use crate::value::type_info::vt;
    Ok(match p {
        JavaType::Int | JavaType::Integer => ops::convert_to(v, &TypeInfo::INTEGER, Conversion::Convert, None)?,
        JavaType::Boolean | JavaType::Byte | JavaType::Short | JavaType::Blob | JavaType::Clob => {
            ops::convert_to(v, &p.type_info(), Conversion::Convert, None)?
        }
        JavaType::Long => ops::convert_to(v, &TypeInfo::BIGINT, Conversion::Convert, None)?,
        JavaType::Float => ops::convert_to(v, &TypeInfo::REAL, Conversion::Convert, None)?,
        JavaType::Double => ops::convert_to(v, &TypeInfo::DOUBLE, Conversion::Convert, None)?,
        JavaType::String | JavaType::CharSequence => Value::Varchar(ops::string_of(v)?),
        JavaType::Uuid => ops::convert_to(v, &TypeInfo::UUID, Conversion::Convert, None)?,
        JavaType::BigDecimal => ops::convert_to(v, &TypeInfo::of(vt::NUMERIC), Conversion::Convert, None)?,
        JavaType::Geometry => ops::convert_to(v, &TypeInfo::of(vt::GEOMETRY), Conversion::Convert, None)?,
        JavaType::StringArray | JavaType::IntArray | JavaType::DoubleArray => {
            ops::convert_to(v, &p.type_info(), Conversion::Convert, None)?
        }
        JavaType::Duration | JavaType::Void | JavaType::Reader | JavaType::InputStream | JavaType::ResultSet => {
            return Err(DbException::unsupported(&format!("{} arguments of Java methods", p.name())));
        }
    })
}

/// The arguments as the method's parameters: `None` for a NULL given to a primitive parameter (the result is
/// then NULL, unless `column_list`, where the primitive's default stands in, as `JavaMethod.getValue` does for
/// `getValueForColumnList`). A trailing `...` takes the remaining arguments as one array.
fn java_params(m: &JavaMethod, args: &[Value], column_list: bool) -> R<Option<Vec<Value>>> {
    let fixed = if m.var_args { m.params.len() - 1 } else { m.params.len() };
    let mut params = Vec::with_capacity(m.params.len());
    for (v, &p) in args.iter().zip(&m.params).take(fixed) {
        if v.is_null() {
            if p.is_primitive() {
                if !column_list {
                    return Ok(None);
                }
                params.push(match p {
                    JavaType::Boolean => Value::Boolean(false),
                    JavaType::Byte => Value::Tinyint(0),
                    JavaType::Short => Value::Smallint(0),
                    JavaType::Int => Value::Integer(0),
                    JavaType::Long => Value::Bigint(0),
                    JavaType::Float => Value::Real(0.0),
                    _ => Value::Double(0.0),
                });
            } else {
                params.push(Value::Null);
            }
            continue;
        }
        params.push(to_java_arg(v, p)?);
    }
    if m.var_args {
        let component = m.params[fixed].component().expect("var-args parameter is an array class");
        let mut items = Vec::new();
        for v in &args[fixed.min(args.len())..] {
            if v.is_null() && component.is_primitive() {
                if column_list {
                    items.push(to_java_arg(&Value::Integer(0), component)?);
                    continue;
                }
                return Ok(None);
            }
            items.push(if v.is_null() { Value::Null } else { to_java_arg(v, component)? });
        }
        params.push(Value::Array(items));
    }
    Ok(Some(params))
}

/// `DbException.convertInvocation(e, "name(params)")`.
fn invocation_error(m: &JavaMethod, params: &[Value], t: &JavaThrowable) -> DbException {
    let shown: Vec<String> = params.iter().map(java_to_string).collect();
    let message = format!("{}({}): {}", m.name, shown.join(", "), t.message.as_deref().unwrap_or("null"));
    DbException::get(message::EXCEPTION_IN_FUNCTION_1, &[&message])
}

/// `JavaMethod.getValue(session, args, false)` with the argument values evaluated: a NULL for a primitive
/// parameter makes the result NULL; an exception the method throws is `EXCEPTION_IN_FUNCTION_1`.
pub fn call(id: u32, args: &[Value]) -> R<Value> {
    let m = method(id);
    let Some(params) = java_params(m, args, false)? else { return Ok(Value::Null) };
    match (m.call)(&params) {
        // ValueToObjectConverter.objectToValue(...).convertTo(dataType): -0.0 is 0.0 (ValueDouble.get)
        Ok(Value::Double(d)) => Ok(Value::Double(d + 0.0)),
        Ok(Value::Real(f)) => Ok(Value::Real(f + 0.0)),
        Ok(v) => Ok(v),
        Err(t) => Err(invocation_error(m, &params, &t)),
    }
}

/// The method returns a `ResultSet`: the function table it makes of the arguments (`column_list`: the call
/// that only reads the columns, a NULL for a primitive parameter being its default).
pub fn call_table(
    id: u32,
    args: &[Value],
    column_list: bool,
    conn: Option<&mut dyn TriggerConnection>,
) -> R<JavaTable> {
    let m = method(id);
    if let (Some(table), Some(conn)) = (m.sql_table, conn) {
        let params = match java_params(m, args, column_list)? {
            Some(p) => p,
            None => return Ok(JavaTable { columns: Vec::new(), rows: Vec::new() }),
        };
        return table(conn, &params).map_err(|e| trigger_error(m, &params, e));
    }
    let Some(table) = m.table else {
        return Err(DbException::unsupported(&format!("{} as a function table", m.to_java_string())));
    };
    let params = match java_params(m, args, column_list)? {
        Some(p) => p,
        // a NULL for a primitive parameter: no rows (the column list is never asked this way)
        None => return Ok(JavaTable { columns: Vec::new(), rows: Vec::new() }),
    };
    table(&params).map_err(|t| invocation_error(m, &params, &t))
}

/// The exception of a method that ran statements: an `SQLException` as it is, anything else wrapped.
fn trigger_error(m: &JavaMethod, params: &[Value], e: TriggerError) -> DbException {
    match e {
        TriggerError::Sql(e) => e,
        TriggerError::Java(j) => invocation_error(m, params, &JavaThrowable { message: j.message }),
    }
}

/// The method runs statements on the session's connection (`sql` or `sql_table` is set).
pub fn needs_connection(id: u32) -> bool {
    let m = method(id);
    m.sql.is_some() || m.sql_table.is_some()
}

/// [`call`] of a method that runs statements on `conn`.
pub fn call_with_connection(id: u32, args: &[Value], conn: &mut dyn TriggerConnection) -> R<Value> {
    let m = method(id);
    let Some(params) = java_params(m, args, false)? else { return Ok(Value::Null) };
    let call = m.sql.expect("a method that runs statements");
    call(conn, &params).map_err(|e| trigger_error(m, &params, e))
}

/// `String.valueOf(param)` of a converted argument.
fn java_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Double(d) => java_double_to_string(*d),
        Value::Real(f) => java_float_to_string(*f),
        Value::Integer(i) => i.to_string(),
        Value::Bigint(i) => i.to_string(),
        Value::Varchar(s) => s.clone(),
        Value::Array(items) => format!("[{}]", items.iter().map(java_to_string).collect::<Vec<_>>().join(", ")),
        other => ops::string_of(other).unwrap_or_default(),
    }
}

/// `Integer.decode(String)`: an optional sign, then `0x`, `0X` or `#` for hexadecimal, a leading `0` for octal.
fn decode_integer(v: &Value) -> Result<Value, JavaThrowable> {
    let Some(text) = v.get_string() else {
        return Err(JavaThrowable { message: None });
    };
    if text.is_empty() {
        return Err(JavaThrowable::new("Zero length string"));
    }
    let (sign, rest) = match text.strip_prefix('-') {
        Some(r) => ("-", r),
        None => ("", text.strip_prefix('+').unwrap_or(&text)),
    };
    let (radix, digits) = if let Some(r) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        (16, r)
    } else if let Some(r) = rest.strip_prefix('#') {
        (16, r)
    } else if rest.len() > 1 && rest.starts_with('0') {
        (8, &rest[1..])
    } else {
        (10, rest)
    };
    if digits.starts_with(['-', '+']) {
        return Err(JavaThrowable::new("Sign character in wrong position"));
    }
    parse_long(&Value::Varchar(format!("{sign}{digits}")), radix, i32::MIN as i64, i32::MAX as i64)
        .map(|x| Value::Integer(x as i32))
}

// ---------------------------------------------------------------------------------------------------
// The JDK statics H2's test scripts name (h2-rs docs/upstream-tests.md section 6), as Java 21 defines them.

fn jdk_classes() -> Vec<(String, Vec<JavaMethod>)> {
    use JavaType::*;
    let math = "java.lang.Math";
    let integer = "java.lang.Integer";
    let long = "java.lang.Long";
    let thread = "java.lang.Thread";
    let script = "org.h2.command.dml.ScriptCommand";
    let sleep = |params: &[JavaType], call: JavaCall| JavaMethod {
        throws: "java.lang.InterruptedException",
        ..JavaMethod::new(thread, "sleep", params, Void, call)
    };
    vec![
        (
            math.to_string(),
            vec![
                JavaMethod::new(math, "sqrt", &[Double], Double, |a| Ok(Value::Double(d(&a[0]).sqrt()))),
                JavaMethod::new(math, "IEEEremainder", &[Double, Double], Double, |a| {
                    Ok(Value::Double(libm::remainder(d(&a[0]), d(&a[1]))))
                }),
                // getMethods() lists max(long,long) before max(int,int) (H2 2.3.230's error on JDK 21+)
                JavaMethod::new(math, "max", &[Long, Long], Long, |a| Ok(Value::Bigint(l(&a[0]).max(l(&a[1]))))),
                JavaMethod::new(math, "max", &[Int, Int], Int, |a| Ok(Value::Integer(i(&a[0]).max(i(&a[1]))))),
                JavaMethod::new(math, "max", &[Float, Float], Float, |a| {
                    Ok(Value::Real(java_max_f32(f(&a[0]), f(&a[1]))))
                }),
                JavaMethod::new(math, "max", &[Double, Double], Double, |a| {
                    Ok(Value::Double(java_max_f64(d(&a[0]), d(&a[1]))))
                }),
                JavaMethod::new(math, "floor", &[Double], Double, |a| Ok(Value::Double(d(&a[0]).floor()))),
                JavaMethod::new(math, "round", &[Float], Int, |a| Ok(Value::Integer(java_round_f32(f(&a[0]))))),
                JavaMethod::new(math, "round", &[Double], Long, |a| Ok(Value::Bigint(java_round_f64(d(&a[0]))))),
            ],
        ),
        (
            integer.to_string(),
            vec![
                JavaMethod::new(integer, "parseInt", &[String], Int, |a| {
                    parse_long(&a[0], 10, i32::MIN as i64, i32::MAX as i64).map(|x| Value::Integer(x as i32))
                }),
                JavaMethod::new(integer, "parseInt", &[String, Int], Int, |a| {
                    parse_long(&a[0], i(&a[1]), i32::MIN as i64, i32::MAX as i64).map(|x| Value::Integer(x as i32))
                }),
                JavaMethod::new(integer, "parseInt", &[CharSequence, Int, Int, Int], Int, |a| {
                    parse_sub(a, i32::MIN as i64, i32::MAX as i64).map(|x| Value::Integer(x as i32))
                }),
                // `Integer.decode(String)` returns the boxed `Integer`: INTEGER, like the primitive
                JavaMethod::new(integer, "decode", &[String], Int, |a| decode_integer(&a[0])),
            ],
        ),
        (
            long.to_string(),
            vec![
                JavaMethod::new(long, "parseLong", &[String], Long, |a| {
                    parse_long(&a[0], 10, i64::MIN, i64::MAX).map(Value::Bigint)
                }),
                JavaMethod::new(long, "parseLong", &[String, Int], Long, |a| {
                    parse_long(&a[0], i(&a[1]), i64::MIN, i64::MAX).map(Value::Bigint)
                }),
                JavaMethod::new(long, "parseLong", &[CharSequence, Int, Int, Int], Long, |a| {
                    parse_sub(a, i64::MIN, i64::MAX).map(Value::Bigint)
                }),
            ],
        ),
        (
            "java.lang.System".to_string(),
            vec![
                JavaMethod::new("java.lang.System", "currentTimeMillis", &[], Long, |_| {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                    Ok(Value::Bigint(now.as_millis() as i64))
                }),
                // the JVM's system properties h2-rs can answer; any other name is null, as an unset property is
                JavaMethod::new("java.lang.System", "getProperty", &[String], String, |a| {
                    Ok(system_property(&a[0]).map(Value::Varchar).unwrap_or(Value::Null))
                }),
                JavaMethod::new("java.lang.System", "getProperty", &[String, String], String, |a| {
                    Ok(system_property(&a[0]).map(Value::Varchar).unwrap_or_else(|| a[1].clone()))
                }),
                // an embedded engine must not end its host process: calling it fails
                JavaMethod::new("java.lang.System", "exit", &[Int], Void, |_| {
                    Err(JavaThrowable::new("System.exit is not supported by h2-rs"))
                }),
            ],
        ),
        (
            thread.to_string(),
            vec![
                sleep(&[Long], |a| {
                    let ms = l(&a[0]);
                    if ms < 0 {
                        return Err(JavaThrowable::new("timeout value is negative"));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(ms as u64));
                    Ok(Value::Null)
                }),
                sleep(&[Long, Int], |a| {
                    let (ms, nanos) = (l(&a[0]), i(&a[1]));
                    if ms < 0 {
                        return Err(JavaThrowable::new("timeout value is negative"));
                    }
                    if !(0..=999_999).contains(&nanos) {
                        return Err(JavaThrowable::new("nanosecond timeout value out of range"));
                    }
                    std::thread::sleep(
                        std::time::Duration::from_millis(ms as u64) + std::time::Duration::from_nanos(nanos as u64),
                    );
                    Ok(Value::Null)
                }),
                sleep(&[Duration], |_| Ok(Value::Null)),
            ],
        ),
        (
            script.to_string(),
            vec![
                JavaMethod {
                    session: Some(SessionHelper::CombineBlob),
                    ..JavaMethod::new(script, "combineBlob", &[Int], InputStream, |_| Ok(Value::Null))
                },
                JavaMethod {
                    session: Some(SessionHelper::CombineClob),
                    ..JavaMethod::new(script, "combineClob", &[Int], Reader, |_| Ok(Value::Null))
                },
            ],
        ),
    ]
}

/// `System.getProperty(name)` for the properties that mean the same to a Rust process.
fn system_property(name: &Value) -> Option<std::string::String> {
    let Value::Varchar(name) = name else { return None };
    Some(match name.as_str() {
        "file.separator" => "/".into(),
        "path.separator" => ":".into(),
        "line.separator" => "\n".into(),
        "user.dir" => std::env::current_dir().ok()?.to_string_lossy().into_owned(),
        "user.home" => std::env::var("HOME").ok()?,
        "java.io.tmpdir" => std::env::temp_dir().to_string_lossy().into_owned(),
        _ => return None,
    })
}

fn d(v: &Value) -> f64 {
    match v {
        Value::Double(x) => *x,
        _ => 0.0,
    }
}

fn f(v: &Value) -> f32 {
    match v {
        Value::Real(x) => *x,
        _ => 0.0,
    }
}

fn l(v: &Value) -> i64 {
    match v {
        Value::Bigint(x) => *x,
        _ => 0,
    }
}

fn i(v: &Value) -> i32 {
    match v {
        Value::Integer(x) => *x,
        _ => 0,
    }
}

/// `Math.max(double, double)`: NaN wins, 0.0 is above -0.0.
fn java_max_f64(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 && a.is_sign_negative() {
        return b;
    }
    if a >= b { a } else { b }
}

/// `Math.max(float, float)`.
fn java_max_f32(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 && a.is_sign_negative() {
        return b;
    }
    if a >= b { a } else { b }
}

/// `Math.round(double)`: the closest long, ties towards positive infinity; NaN is 0, out of range saturates.
fn java_round_f64(a: f64) -> i64 {
    let bits = a.to_bits() as i64;
    let biased_exp = (bits & 0x7FF0_0000_0000_0000) >> 52;
    let shift = (53 - 2 + 1023) - biased_exp;
    if shift & -64 == 0 {
        let mut r = (bits & 0x000F_FFFF_FFFF_FFFF) | (0x000F_FFFF_FFFF_FFFF + 1);
        if bits < 0 {
            r = -r;
        }
        ((r >> shift) + 1) >> 1
    } else {
        a as i64
    }
}

/// `Math.round(float)`.
fn java_round_f32(a: f32) -> i32 {
    let bits = a.to_bits() as i32;
    let biased_exp = (bits & 0x7F80_0000) >> 23;
    let shift = (24 - 2 + 127) - biased_exp;
    if shift & -32 == 0 {
        let mut r = (bits & 0x007F_FFFF) | (0x007F_FFFF + 1);
        if bits < 0 {
            r = -r;
        }
        ((r >> shift) + 1) >> 1
    } else {
        a as i32
    }
}

/// `NumberFormatException.forInputString(s, radix)`.
fn for_input_string(s: &str, radix: i32) -> JavaThrowable {
    JavaThrowable::new(if radix == 10 {
        format!("For input string: \"{s}\"")
    } else {
        format!("For input string: \"{s}\" under radix {radix}")
    })
}

/// `Integer.parseInt(s, radix)` / `Long.parseLong(s, radix)` within `min..=max`.
fn parse_long(s: &Value, radix: i32, min: i64, max: i64) -> Result<i64, JavaThrowable> {
    let Value::Varchar(s) = s else {
        return Err(JavaThrowable::new("Cannot parse null string: null"));
    };
    check_radix(radix)?;
    parse_digits(s, s, radix, min, max)
}

/// `parseInt(CharSequence s, int beginIndex, int endIndex, int radix)` and `parseLong` likewise.
fn parse_sub(a: &[Value], min: i64, max: i64) -> Result<i64, JavaThrowable> {
    let Value::Varchar(s) = &a[0] else {
        return Err(JavaThrowable { message: None });
    };
    let (begin, end, radix) = (i(&a[1]), i(&a[2]), i(&a[3]));
    let units: Vec<u16> = s.encode_utf16().collect();
    if begin < 0 || begin > end || end as usize > units.len() {
        return Err(JavaThrowable::new(format!("begin {begin}, end {end}, length {}", units.len())));
    }
    check_radix(radix)?;
    let sub = String::from_utf16_lossy(&units[begin as usize..end as usize]);
    // NumberFormatException.forCharSequence
    parse_digits(&sub, &sub, radix, min, max).map_err(|_| {
        JavaThrowable::new(format!(
            "Error at index {} in: \"{sub}\"",
            sub.chars().position(|c| c.to_digit(radix as u32).is_none()).unwrap_or(0)
        ))
    })
}

fn check_radix(radix: i32) -> Result<(), JavaThrowable> {
    if radix < 2 {
        return Err(JavaThrowable::new(format!("radix {radix} less than Character.MIN_RADIX")));
    }
    if radix > 36 {
        return Err(JavaThrowable::new(format!("radix {radix} greater than Character.MAX_RADIX")));
    }
    Ok(())
}

fn parse_digits(s: &str, shown: &str, radix: i32, min: i64, max: i64) -> Result<i64, JavaThrowable> {
    let err = || for_input_string(shown, radix);
    let (negative, digits) = match s.chars().next() {
        Some('-') => (true, &s[1..]),
        Some('+') => (false, &s[1..]),
        Some(_) => (false, s),
        None => return Err(err()),
    };
    if digits.is_empty() {
        return Err(err());
    }
    let mut r: i128 = 0;
    for c in digits.chars() {
        let digit = c.to_digit(radix as u32).ok_or_else(err)?;
        r = r * radix as i128 + digit as i128;
        if r > max as i128 + 1 {
            return Err(err());
        }
    }
    let r = if negative { -r } else { r };
    if r < min as i128 || r > max as i128 {
        return Err(err());
    }
    Ok(r as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_round() {
        assert_eq!(java_round_f64(1.5), 2);
        assert_eq!(java_round_f64(-1.5), -1);
        assert_eq!(java_round_f64(0.49999999999999994), 0);
        assert_eq!(java_round_f64(f64::NAN), 0);
        assert_eq!(java_round_f64(1e300), i64::MAX);
        assert_eq!(java_round_f32(-2.5), -2);
        assert_eq!(java_round_f32(2.5), 3);
    }

    #[test]
    fn methods_must_differ_in_parameter_count() {
        let a = FunctionAlias::new(1, "PUBLIC", "M", "java.lang.Math.max", false, false).unwrap_err();
        assert_eq!(a.error_code, message::METHODS_MUST_HAVE_DIFFERENT_PARAMETER_COUNTS_2);
        assert!(a.to_string().contains(
            "\"public static long java.lang.Math.max(long,long)\" and \"public static int java.lang.Math.max(int,int)\""
        ));
        let a = FunctionAlias::new(1, "PUBLIC", "M", "java.lang.Math.max(long,long)", false, false).unwrap();
        let id = a.find_java_method(2).unwrap();
        assert_eq!(call(id, &[Value::Integer(3), Value::Varchar("7".into())]).unwrap(), Value::Bigint(7));
    }

    #[test]
    fn parse_int_exception() {
        let a =
            FunctionAlias::new(1, "PUBLIC", "P", "java.lang.Integer.parseInt(java.lang.String)", false, false).unwrap();
        let e = call(a.find_java_method(1).unwrap(), &[Value::Varchar("x".into())]).unwrap_err();
        assert_eq!(e.error_code, message::EXCEPTION_IN_FUNCTION_1);
        assert!(e.to_string().contains("parseInt(x): For input string: \"\"x\"\""), "{e}");
        assert_eq!(
            FunctionAlias::new(1, "PUBLIC", "P", "java.lang.Foo.bar", false, false).unwrap_err().error_code,
            message::CLASS_NOT_FOUND_1
        );
        assert!(FunctionAlias::new(1, "PUBLIC", "P", "java.lang.Foo.bar", false, true).is_ok());
    }
}
