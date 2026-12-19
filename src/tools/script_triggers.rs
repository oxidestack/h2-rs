//! The trigger classes of H2's test tree that its SQL test scripts name, ported (`org.h2.api.Trigger`
//! implementations). [`register`] adds them to the class-name registry, as the scripts' class path holds them.

use std::sync::Once;

use crate::schema::trigger_object::{
    JavaException, Trigger, TriggerConnection, TriggerError, cast_long, register_trigger_class, trigger_type,
    unbox_int, unbox_long,
};
use crate::value::Value;

/// Registers the ported classes (once per process).
pub fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        register_trigger_class("org.h2.test.scripts.Trigger1", || Box::new(Trigger1));
        register_trigger_class("org.h2.test.scripts.Trigger2", || Box::new(Trigger2));
        register_trigger_class("org.h2.test.db.TestTriggersConstraints", || {
            Box::new(TestTriggersConstraints { trigger_name: String::new() })
        });
    });
}

/// `org.h2.test.scripts.Trigger1`: multiplies the third column of a new row by ten.
pub struct Trigger1;

impl Trigger for Trigger1 {
    fn fire(
        &mut self,
        _conn: &mut dyn TriggerConnection,
        _old: Option<&[Value]>,
        new: Option<&mut [Value]>,
    ) -> Result<(), TriggerError> {
        if let Some(new) = new {
            // newRow[2] = ((int) newRow[2]) * 10;
            new[2] = Value::Integer(unbox_int(&new[2])?.wrapping_mul(10));
        }
        Ok(())
    }
}

/// `org.h2.test.scripts.Trigger2`: an INSTEAD OF trigger of a view over `TEST(ID BIGINT, A INT, B INT)` that
/// writes the table and reads the written row back into the new row.
pub struct Trigger2;

impl Trigger2 {
    /// `executeAndReadFinalTable(prep, newRow)`.
    fn execute_and_read_final_table(
        conn: &mut dyn TriggerConnection,
        sql: &str,
        params: &[Value],
        new: &mut [Value],
    ) -> Result<(), TriggerError> {
        let rows = conn.query(sql, params)?;
        // rs.next() is not checked: reading a row that is not there fails
        let Some(row) = rows.first() else {
            return Err(crate::message::DbException::get(crate::message::NO_DATA_AVAILABLE, &[]).into());
        };
        // rs.getLong(1), rs.getInt(2), rs.getInt(3): NULL reads as 0
        let get = |i: usize, t: &crate::value::type_info::TypeInfo| -> Result<Value, TriggerError> {
            let v = row.get(i).cloned().unwrap_or(Value::Null);
            if v.is_null() {
                return Ok(crate::value::ops::convert_to(
                    &Value::Integer(0),
                    t,
                    crate::value::ops::Conversion::Convert,
                    None,
                )?);
            }
            Ok(crate::value::ops::convert_to(&v, t, crate::value::ops::Conversion::Convert, None)?)
        };
        use crate::value::type_info::TypeInfo;
        new[0] = get(0, &TypeInfo::BIGINT)?;
        new[1] = get(1, &TypeInfo::INTEGER)?;
        new[2] = get(2, &TypeInfo::INTEGER)?;
        Ok(())
    }
}

impl Trigger for Trigger2 {
    fn fire(
        &mut self,
        conn: &mut dyn TriggerConnection,
        old: Option<&[Value]>,
        new: Option<&mut [Value]>,
    ) -> Result<(), TriggerError> {
        match (old, new) {
            (None, Some(new)) => {
                let id = cast_long(&new[0])?;
                let (a, b) = (unbox_int(&new[1])?, unbox_int(&new[2])?);
                let (sql, params) = match id {
                    None => (
                        "SELECT * FROM FINAL TABLE (INSERT INTO TEST VALUES (DEFAULT, ?, ?))",
                        vec![Value::Integer(a), Value::Integer(b)],
                    ),
                    Some(id) => (
                        "SELECT * FROM FINAL TABLE (INSERT INTO TEST VALUES (?, ?, ?))",
                        vec![Value::Bigint(id), Value::Integer(a), Value::Integer(b)],
                    ),
                };
                Self::execute_and_read_final_table(conn, sql, &params, new)
            }
            (Some(old), Some(new)) => {
                let params = vec![
                    Value::Bigint(unbox_long(&new[0])?),
                    Value::Integer(unbox_int(&new[1])?),
                    Value::Integer(unbox_int(&new[2])?),
                    Value::Bigint(unbox_long(&old[0])?),
                ];
                Self::execute_and_read_final_table(
                    conn,
                    "SELECT * FROM FINAL TABLE (UPDATE TEST SET (ID, A, B) = (?, ?, ?) WHERE ID = ?)",
                    &params,
                    new,
                )
            }
            (Some(old), None) => {
                conn.update("DELETE FROM TEST WHERE ID = ?", &[Value::Bigint(unbox_long(&old[0])?)])?;
                Ok(())
            }
            (None, None) => Ok(()),
        }
    }
}

/// `org.h2.test.db.TestTriggersConstraints` as a trigger: `init` checks that the trigger's name says when and on
/// what it fires; `fire` marks the second column of rows its INS_BEFORE / UPD_BEFORE triggers see, and its
/// INS_AFTER / UPD_AFTER triggers check that they may neither commit nor run DDL (`checkCommit`).
pub struct TestTriggersConstraints {
    trigger_name: String,
}

/// `TestTriggersConstraints.mustNotCallTrigger`: set by its `testTriggers` while it drops the triggers.
pub static MUST_NOT_CALL_TRIGGER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn assertion_error(message: String) -> TriggerError {
    JavaException::new("java.lang.AssertionError", message).into()
}

/// `TestBase.assertThrows(expectedErrorCode, obj)` on a call: the call must fail with that SQL error code.
fn assert_throws(code: i32, r: crate::engine::database::R<()>) -> Result<(), TriggerError> {
    match r {
        Err(e) if e.error_code == code => Ok(()),
        Err(e) => Err(assertion_error(format!("Expected an SQLException with error code {code}, got: {}", e.message()))),
        Ok(()) => Err(assertion_error(format!("Expected an SQLException with error code {code}"))),
    }
}

/// `TestTriggersConstraints.checkCommit(conn)`: the firing statement has locked its table, so the trigger's
/// connection may not commit, and DDL (which commits first) fails the same way.
fn check_commit(conn: &mut dyn TriggerConnection) -> Result<(), TriggerError> {
    use crate::message::COMMIT_ROLLBACK_NOT_ALLOWED;
    assert_throws(COMMIT_ROLLBACK_NOT_ALLOWED, conn.commit())?;
    assert_throws(COMMIT_ROLLBACK_NOT_ALLOWED, conn.update("CREATE TABLE X(ID INT)", &[]).map(|_| ()))
}

impl Trigger for TestTriggersConstraints {
    fn init(
        &mut self,
        _conn: &mut dyn TriggerConnection,
        _schema: &str,
        trigger: &str,
        table: &str,
        before: bool,
        type_mask: i32,
    ) -> Result<(), TriggerError> {
        self.trigger_name = trigger.to_string();
        if table != "TEST" {
            return Err(assertion_error("supposed to be TEST".into()));
        }
        if (trigger.ends_with("AFTER") && before) || (trigger.ends_with("BEFORE") && !before) {
            return Err(assertion_error(format!("triggerName: {trigger} before:{before}")));
        }
        if (trigger.starts_with("UPD") && type_mask != trigger_type::UPDATE)
            || (trigger.starts_with("INS") && type_mask != trigger_type::INSERT)
            || (trigger.starts_with("DEL") && type_mask != trigger_type::DELETE)
        {
            return Err(assertion_error(format!("triggerName: {trigger} type:{type_mask}")));
        }
        Ok(())
    }

    fn fire(
        &mut self,
        conn: &mut dyn TriggerConnection,
        _old: Option<&[Value]>,
        new: Option<&mut [Value]>,
    ) -> Result<(), TriggerError> {
        if MUST_NOT_CALL_TRIGGER.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(assertion_error("must not be called now".into()));
        }
        let to_string = |v: &Value| -> Result<String, TriggerError> {
            if v.is_null() { Ok("null".to_string()) } else { Ok(crate::value::ops::string_of(v)?) }
        };
        let name = self.trigger_name.clone();
        let suffix = if name.starts_with("INS_BEFORE") {
            Some("-updated")
        } else if name.starts_with("UPD_BEFORE") {
            Some("-updated2")
        } else {
            None
        };
        if let Some(suffix) = suffix {
            let Some(new) = new else { return Err(JavaException::null_pointer().into()) };
            new[1] = Value::Varchar(to_string(&new[1])? + suffix);
            return Ok(());
        }
        let expected = if name.starts_with("INS_AFTER") {
            Some(("-updated", "supposed to be updated"))
        } else if name.starts_with("UPD_AFTER") {
            Some(("-updated2", "supposed to be updated2"))
        } else {
            None
        };
        if let Some((suffix, message)) = expected {
            let Some(new) = new else { return Err(JavaException::null_pointer().into()) };
            if new[1].is_null() {
                return Err(JavaException::null_pointer().into());
            }
            if !to_string(&new[1])?.ends_with(suffix) {
                return Err(assertion_error(message.into()));
            }
            check_commit(conn)?;
        }
        Ok(())
    }
}
