//! The aggregate classes of H2's test tree that its SQL test scripts name, ported (`org.h2.api.Aggregate`
//! implementations). [`register`] adds them to the class-name registry, as the scripts' class path holds them.

use std::sync::Once;

use crate::schema::trigger_object::TriggerError;
use crate::schema::user_aggregate::{Aggregate, register_aggregate_class};
use crate::value::Value;
use crate::value::type_info::vt;

/// Registers the ported classes (once per process).
pub fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        register_aggregate_class("org.h2.test.scripts.Aggregate1", || Box::new(Aggregate1));
    });
}

/// `org.h2.test.scripts.Aggregate1`: an INTEGER aggregate that ignores its rows and answers 0.
pub struct Aggregate1;

impl Aggregate for Aggregate1 {
    fn get_internal_type(&mut self, _input_types: &[i32]) -> Result<i32, TriggerError> {
        // H2Type.INTEGER.getVendorTypeNumber()
        Ok(vt::INTEGER)
    }

    fn add(&mut self, _value: Value) -> Result<(), TriggerError> {
        Ok(())
    }

    fn get_result(&mut self) -> Result<Value, TriggerError> {
        Ok(Value::Integer(0))
    }
}
