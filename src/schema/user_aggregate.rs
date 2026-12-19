//! `org.h2.schema.UserAggregate` (a user-defined aggregate: `CREATE AGGREGATE name FOR 'class'`) and
//! `org.h2.api.Aggregate`, the interface its class implements.
//!
//! h2-rs cannot load Java classes. An aggregate class resolves instead through the class-name registry of
//! [`super::function_alias`], which holds a constructor for every aggregate class an embedding program registered
//! ([`register_aggregate_class`]; H2's test runner registers its fixture `org.h2.test.scripts.Aggregate1`).
//! Classes implementing `org.h2.api.AggregateFunction` (the JDBC-typed variant H2 wraps in `AggregateWrapper`) are
//! ported as `Aggregate` implementations directly. Aggregates compiled from Java source are not supported.

use std::sync::{LazyLock, RwLock};

use crate::message::{self, DbException};
use crate::value::Value;
use crate::value::ops::{self, Conversion};
use crate::value::type_info::TypeInfo;

use super::function_alias::{self, JavaInstance};
use super::schema_object_sql;
use super::trigger_object::{JavaException, NoConnection, TriggerConnection, TriggerError};

type R<T> = Result<T, DbException>;

/// `org.h2.api.Aggregate`, ported. A value handed to [`Aggregate::add`] stands for the Java object
/// `ValueToObjectConverter.valueToDefaultObject` makes of it (`Value::Null` for `null`); the result goes back
/// through `objectToValue` and is converted to the type [`Aggregate::get_internal_type`] named.
pub trait Aggregate: Send {
    /// `init(conn)`.
    fn init(&mut self, _conn: &mut dyn TriggerConnection) -> Result<(), TriggerError> {
        Ok(())
    }

    /// `getInternalType(inputTypes)`: the H2 value type (`Value.INTEGER` and so on) of the result, given those of
    /// the arguments.
    fn get_internal_type(&mut self, input_types: &[i32]) -> Result<i32, TriggerError>;

    /// `add(value)`: one row's argument (an array of the arguments when there are several).
    fn add(&mut self, value: Value) -> Result<(), TriggerError>;

    /// `getResult()`.
    fn get_result(&mut self) -> Result<Value, TriggerError>;
}

/// A constructor of an aggregate class (`getDeclaredConstructor().newInstance()`).
pub type AggregateConstructor = fn() -> Box<dyn Aggregate>;

/// Registers (or replaces) a class implementing `org.h2.api.Aggregate` (`JdbcUtils.addClassFactory`).
pub fn register_aggregate_class(name: &str, constructor: AggregateConstructor) {
    function_alias::register_constructor(name, function_alias::JavaConstructor::Aggregate(constructor));
}

/// `DbException.convert(e)` of what a ported aggregate throws.
pub fn convert(e: TriggerError) -> DbException {
    match e {
        TriggerError::Sql(e) => e,
        TriggerError::Java(e) => DbException::get(message::GENERAL_ERROR_1, &[&e.to_string()]),
    }
}

/// The class names [`intern_class`] numbered.
static CLASSES: LazyLock<RwLock<Vec<String>>> = LazyLock::new(|| RwLock::new(Vec::new()));

/// The number standing for an aggregate class name (a resolved `JavaAggregate` expression is `Copy`).
pub fn intern_class(class_name: &str) -> u32 {
    if let Some(i) = CLASSES.read().unwrap().iter().position(|c| c == class_name) {
        return i as u32;
    }
    let mut classes = CLASSES.write().unwrap();
    if let Some(i) = classes.iter().position(|c| c == class_name) {
        return i as u32;
    }
    classes.push(class_name.to_string());
    (classes.len() - 1) as u32
}

/// `JavaAggregate.getInstance()`: a new instance of the interned class (`userAggregate.getInstance()`), then
/// `init(userConnection)`. h2-rs gives an aggregate no connection to run statements on.
pub fn java_instance(class: u32) -> R<Box<dyn Aggregate>> {
    let class_name = CLASSES.read().unwrap()[class as usize].clone();
    let mut a = instance_of(&class_name)?;
    a.init(&mut NoConnection).map_err(convert)?;
    Ok(a)
}

/// `JavaAggregate.optimize`: the class (interned) and `getInternalType(argTypes)` of a fresh instance.
pub fn java_optimize(class_name: &str, arg_types: &[i32]) -> R<(u32, i32)> {
    let class = intern_class(class_name);
    let mut a = java_instance(class)?;
    let data_type = a.get_internal_type(arg_types).map_err(convert)?;
    Ok((class, data_type))
}

/// `JavaAggregate.getAggregatedValue`'s end: `getResult()`, `null` as NULL, anything else through
/// `ValueToObjectConverter.objectToValue(session, obj, dataType)`.
pub fn java_result(a: &mut dyn Aggregate, data_type: i32) -> R<Value> {
    let v = a.get_result().map_err(convert)?;
    if v.is_null() {
        return Ok(Value::Null);
    }
    ops::convert_to(&v, &TypeInfo::of(data_type), Conversion::Convert, None)
}

/// `UserAggregate.getInstance()` of a class name.
fn instance_of(class_name: &str) -> R<Box<dyn Aggregate>> {
    match function_alias::new_instance(class_name) {
        Ok(JavaInstance::Aggregate(a)) => Ok(a),
        Ok(_) => Err(convert(
            JavaException::new(
                "java.lang.ClassCastException",
                format!(
                    "class {0} cannot be cast to class org.h2.api.AggregateFunction ({0} and \
                     org.h2.api.AggregateFunction are in unnamed module of loader 'app')",
                    class_name
                ),
            )
            .into(),
        )),
        Err(e) => Err(convert(e)),
    }
}

/// `UserAggregate`: a user-defined aggregate function of a schema.
#[derive(Clone, Debug)]
pub struct UserAggregate {
    pub id: i32,
    pub schema: String,
    pub name: String,
    /// `className`.
    pub class_name: String,
    pub comment: Option<String>,
}

impl UserAggregate {
    /// `new UserAggregate(schema, id, name, className, force)`: without `FORCE` the class is instantiated once
    /// (`getInstance()`), and its failure fails the statement.
    pub fn new(id: i32, schema: &str, name: &str, class_name: &str, force: bool) -> R<UserAggregate> {
        let a = UserAggregate {
            id,
            schema: schema.to_string(),
            name: name.to_string(),
            class_name: class_name.to_string(),
            comment: None,
        };
        if !force {
            a.get_instance()?;
        }
        Ok(a)
    }

    /// `getInstance()`: `JdbcUtils.loadUserClass(className)` (CLASS_NOT_FOUND_1), then a new instance; an
    /// exception creating it, or a class that is no aggregate (the cast to `AggregateFunction` fails), is
    /// `DbException.convert`ed.
    pub fn get_instance(&self) -> R<Box<dyn Aggregate>> {
        instance_of(&self.class_name)
    }

    /// `getCreateSQL()`.
    pub fn get_create_sql(&self) -> String {
        let mut b = format!("CREATE FORCE AGGREGATE {} FOR ", schema_object_sql(&self.schema, &self.name));
        crate::util::string_utils::quote_string_sql(&mut b, &self.class_name);
        b
    }

    /// `getDropSQL()`.
    pub fn get_drop_sql(&self) -> String {
        format!("DROP AGGREGATE IF EXISTS {}", schema_object_sql(&self.schema, &self.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::type_info::vt;

    struct Count(i32);

    impl Aggregate for Count {
        fn get_internal_type(&mut self, _input_types: &[i32]) -> Result<i32, TriggerError> {
            Ok(vt::INTEGER)
        }

        fn add(&mut self, _value: Value) -> Result<(), TriggerError> {
            self.0 += 1;
            Ok(())
        }

        fn get_result(&mut self) -> Result<Value, TriggerError> {
            Ok(Value::Integer(self.0))
        }
    }

    #[test]
    fn creates_resolves_and_renders() {
        register_aggregate_class("h2rs.test.Count", || Box::new(Count(0)));
        let a = UserAggregate::new(3, "PUBLIC", "CNT", "h2rs.test.Count", false).unwrap();
        assert_eq!(a.get_create_sql(), "CREATE FORCE AGGREGATE \"PUBLIC\".\"CNT\" FOR 'h2rs.test.Count'");
        assert_eq!(a.get_drop_sql(), "DROP AGGREGATE IF EXISTS \"PUBLIC\".\"CNT\"");
        let mut i = a.get_instance().unwrap();
        i.add(Value::Null).unwrap();
        assert_eq!(i.get_result().unwrap(), Value::Integer(1));
    }

    #[test]
    fn unknown_class_fails_unless_forced() {
        let e = UserAggregate::new(3, "PUBLIC", "X", "h2rs.test.Missing", false).unwrap_err();
        assert_eq!(e.error_code, message::CLASS_NOT_FOUND_1);
        let a = UserAggregate::new(3, "PUBLIC", "X", "h2rs.test.Missing", true).unwrap();
        assert_eq!(a.get_instance().err().unwrap().error_code, message::CLASS_NOT_FOUND_1);
    }
}
