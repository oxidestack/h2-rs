//! The interrupt lane: `CALL CANCEL_SESSION(n)` / `ABORT_SESSION(n)` answered on the connection thread while the
//! engine is busy with another session's statement.
//!
//! H2 runs every connection on its own thread, so a watcher's `CALL CANCEL_SESSION(n)` runs while the target's
//! statement runs. h2-rs runs each connection's operations on its own thread too, but one at a time under the
//! server's engine lock (a statement holds `&mut Database` from start to end), so the watcher's call cannot start
//! before the target's statement ends, which only the call can end. These two functions need nothing of the database
//! but the target's cancel flag and the right to close it, which [`cancel::Control`] keeps where any thread reads it,
//! so while the engine is busy a call of the plain form `CALL|SELECT CANCEL_SESSION|ABORT_SESSION(<integer> | NULL |
//! ?)` is answered here, in the words the engine would use (a parameter is converted as `Value.getInt()` converts
//! it). With an idle engine the call runs like any statement, and a call of any other form (`SELECT
//! CANCEL_SESSION(SESSION_ID) FROM ...`, expressions) always does: it needs the database, which the running statement
//! lends it at its next checkpoint. The lane stays for the plain forms: a statement that does not
//! reach a checkpoint (one that waits, or computes long between rows) cannot lend.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::{Op, STATUS_OK, error_answer};
use crate::command::generated_keys::GeneratedKeysRequest;
use crate::engine::cancel::{self, Control};
use crate::expression::builtin;
use crate::message::DbException;
use crate::value::Value;
use crate::value::transfer::{self, TransferOut};
use crate::value::type_info::TypeInfo;

/// The argument of a recognised call.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Arg {
    Literal(i32),
    Null,
    /// `?`, the command's only parameter.
    Parameter,
}

/// A recognised call.
struct Call {
    abort: bool,
    arg: Arg,
    /// `SELECT` rather than `CALL`.
    select: bool,
    sql: String,
}

impl Call {
    /// `<NAME>(<argument>)`, the column label H2 gives the call's result (`Parameter.getSQL` is `?<index>`).
    fn label(&self) -> String {
        let arg = match self.arg {
            Arg::Literal(n) => n.to_string(),
            Arg::Null => "NULL".to_string(),
            Arg::Parameter => "?1".to_string(),
        };
        format!("{}({arg})", if self.abort { "ABORT_SESSION" } else { "CANCEL_SESSION" })
    }

    /// The target session's id, `None` for NULL (`SessionControlFunction` answers NULL), from the parameters the
    /// client sent; `Err(None)` when the parameter is missing (the engine reports that).
    fn target(&self, params: &[Value]) -> Result<Option<i32>, Option<DbException>> {
        match self.arg {
            Arg::Literal(n) => Ok(Some(n)),
            Arg::Null => Ok(None),
            Arg::Parameter => match params.first() {
                None => Err(None),
                Some(Value::Null) => Ok(None),
                Some(v) => builtin::get_int(v).map(Some).map_err(Some),
            },
        }
    }
}

/// `CALL|SELECT CANCEL_SESSION|ABORT_SESSION(<integer> | NULL | ?)`, optionally ended by a semicolon.
fn parse(sql: &str) -> Option<Call> {
    let s = sql.trim().trim_end_matches(';').trim_end();
    let (select, rest) = if s.len() > 5 && s[..5].eq_ignore_ascii_case("CALL ") {
        (false, &s[5..])
    } else if s.len() > 7 && s[..7].eq_ignore_ascii_case("SELECT ") {
        (true, &s[7..])
    } else {
        return None;
    };
    let rest = rest.trim_start();
    let (abort, rest) = if rest.len() > 13 && rest[..13].eq_ignore_ascii_case("ABORT_SESSION") {
        (true, &rest[13..])
    } else if rest.len() > 14 && rest[..14].eq_ignore_ascii_case("CANCEL_SESSION") {
        (false, &rest[14..])
    } else {
        return None;
    };
    let inner = rest.trim_start().strip_prefix('(')?.strip_suffix(')')?.trim();
    let arg = if inner == "?" {
        Arg::Parameter
    } else if inner.eq_ignore_ascii_case("NULL") {
        Arg::Null
    } else if !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
        Arg::Literal(inner.parse().ok()?)
    } else {
        return None;
    };
    Some(Call { abort, arg, select, sql: sql.to_string() })
}

/// What to do with an operation.
pub(super) enum Step {
    /// The engine runs it.
    Pass,
    /// Write these bytes to the client.
    Reply(Vec<u8>),
    /// Nothing to run or write.
    Done,
}

/// The connection thread's record of the calls it knows and the ones it answers itself.
#[derive(Default)]
pub(super) struct Lane {
    /// The prepared commands of a recognised form, by the client's id.
    calls: HashMap<i32, Call>,
    /// Those the engine never saw.
    local: HashSet<i32>,
    /// The results answered here: the value and whether its row was sent.
    results: HashMap<i32, (Value, bool)>,
}

impl Lane {
    pub(super) fn intercept(&mut self, op: &Op, version: i32, own: Option<&Arc<Control>>) -> Step {
        match op {
            Op::Prepare { id, sql, read_params, .. } => {
                self.local.remove(id);
                let Some(call) = parse(sql) else {
                    self.calls.remove(id);
                    return Step::Pass;
                };
                let local = own.is_some() && cancel::engine_busy();
                // `Command.getCommandType`: a CALL is 57, a query 66
                let command_type = if call.select { 66 } else { 57 };
                self.calls.insert(*id, call);
                if !local {
                    return Step::Pass;
                }
                self.local.insert(*id);
                let mut out = TransferOut::new(version);
                out.write_int(STATUS_OK).write_boolean(true).write_boolean(true);
                if *read_params {
                    out.write_int(command_type);
                }
                let parameters = self.calls[id].arg == Arg::Parameter;
                out.write_int(i32::from(parameters));
                // ParameterRemote.writeMetaData: an argument of the function has no type of its own (UNKNOWN), its
                // nullability is unknown
                if *read_params && parameters {
                    if out.write_type_info(&TypeInfo::UNKNOWN).is_err() {
                        return Step::Pass;
                    }
                    out.write_int(2);
                }
                Step::Reply(out.buf)
            }
            Op::ExecuteQuery { id, object_id, fetch_size, params, .. } => {
                let Some(call) = self.calls.get(id) else { return Step::Pass };
                let Some(own) = own else { return Step::Pass };
                if !self.local.contains(id) && !cancel::engine_busy() {
                    return Step::Pass;
                }
                match evaluate(call, own, params) {
                    Err(None) => Step::Pass,
                    Err(Some(e)) => Step::Reply(error_answer(version, &e.add_sql(&call.sql))),
                    Ok(value) => {
                        let mut out = TransferOut::new(version);
                        out.write_int(STATUS_OK).write_int(1).write_row_count(1);
                        let label = call.label();
                        out.write_str(&label).write_str("").write_str("").write_str(&label);
                        if out.write_type_info(&TypeInfo::BOOLEAN).is_err() {
                            return Step::Pass;
                        }
                        if version < transfer::TCP_PROTOCOL_VERSION_20 {
                            out.write_int(1);
                        }
                        out.write_boolean(false).write_int(2);
                        let mut sent = false;
                        if *fetch_size >= 1 {
                            out.write_byte(1);
                            if out.write_value(&value, &[]).is_err() {
                                return Step::Pass;
                            }
                            sent = true;
                        }
                        self.results.insert(*object_id, (value, sent));
                        Step::Reply(out.buf)
                    }
                }
            }
            // `Call.update()`: the value's `getInt()` (TRUE 1, FALSE and NULL 0)
            Op::ExecuteUpdate { id, params, keys: GeneratedKeysRequest::None } => {
                let Some(call) = self.calls.get(id) else { return Step::Pass };
                let Some(own) = own else { return Step::Pass };
                if !self.local.contains(id) && !cancel::engine_busy() {
                    return Step::Pass;
                }
                if call.select {
                    // `Prepared.update()` of a query
                    let e = DbException::get(crate::message::METHOD_NOT_ALLOWED_FOR_QUERY, &[]);
                    return Step::Reply(error_answer(version, &e.add_sql(&call.sql)));
                }
                match evaluate(call, own, params) {
                    Err(None) => Step::Pass,
                    Err(Some(e)) => Step::Reply(error_answer(version, &e.add_sql(&call.sql))),
                    Ok(value) => {
                        let mut out = TransferOut::new(version);
                        out.write_int(STATUS_OK)
                            .write_row_count(i64::from(value == Value::Boolean(true)))
                            .write_boolean(own.auto_commit());
                        Step::Reply(out.buf)
                    }
                }
            }
            Op::FetchRows { id, count } => {
                let Some((value, sent)) = self.results.get_mut(id) else { return Step::Pass };
                let mut out = TransferOut::new(version);
                out.write_int(STATUS_OK);
                for _ in 0..*count {
                    if *sent {
                        out.write_byte(0);
                        break;
                    }
                    out.write_byte(1);
                    if out.write_value(value, &[]).is_err() {
                        break;
                    }
                    *sent = true;
                }
                Step::Reply(out.buf)
            }
            Op::ResultReset { id } => match self.results.get_mut(id) {
                Some(r) => {
                    r.1 = false;
                    Step::Done
                }
                None => Step::Pass,
            },
            Op::ResultClose { id } => {
                if self.results.remove(id).is_some() {
                    Step::Done
                } else {
                    Step::Pass
                }
            }
            Op::CommandClose { id } => {
                self.calls.remove(id);
                if self.local.remove(id) { Step::Done } else { Step::Pass }
            }
            Op::ChangeId { old, new } => {
                let mut mine = false;
                if let Some(c) = self.calls.remove(old) {
                    self.calls.insert(*new, c);
                }
                if self.local.remove(old) {
                    self.local.insert(*new);
                    mine = true;
                }
                if let Some(r) = self.results.remove(old) {
                    self.results.insert(*new, r);
                    mine = true;
                }
                if mine { Step::Done } else { Step::Pass }
            }
            _ => Step::Pass,
        }
    }
}

/// `SessionControlFunction.getValue` from the facts [`Control`] keeps. `Err(None)`: the engine answers.
fn evaluate(call: &Call, own: &Control, params: &[Value]) -> Result<Value, Option<DbException>> {
    if !own.is_admin() {
        return Err(Some(DbException::get(crate::message::ADMIN_RIGHTS_REQUIRED, &[])));
    }
    let Some(target) = call.target(params)? else { return Ok(Value::Null) };
    let Some(target) = Control::find(&own.db, target) else { return Ok(Value::Boolean(false)) };
    if call.abort {
        target.cancel_current();
        target.abort_later();
        Ok(Value::Boolean(true))
    } else {
        Ok(Value::Boolean(target.cancel_current()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_plain_forms_are_recognised() {
        let c = parse(" call cancel_session( 12 ) ; ").unwrap();
        assert!(!c.abort && !c.select && c.arg == Arg::Literal(12));
        assert_eq!(c.label(), "CANCEL_SESSION(12)");
        let c = parse("SELECT ABORT_SESSION(007)").unwrap();
        assert!(c.abort && c.select);
        assert_eq!(c.label(), "ABORT_SESSION(7)");
        let c = parse("CALL CANCEL_SESSION( ? )").unwrap();
        assert!(c.arg == Arg::Parameter && c.label() == "CANCEL_SESSION(?1)");
        let c = parse("select abort_session(null)").unwrap();
        assert!(c.arg == Arg::Null && c.label() == "ABORT_SESSION(NULL)");
        for sql in [
            "CALL CANCEL_SESSION(?, ?)",
            "CALL CANCEL_SESSION(?1)",
            "CALL CANCEL_SESSION(-1)",
            "SELECT CANCEL_SESSION(1), 2",
            "SELECT CANCEL_SESSION(1) FROM T",
            "CALL CANCEL_SESSION",
            "CALL CANCEL_SESSION(99999999999)",
            "CALL X(1)",
        ] {
            assert!(parse(sql).is_none(), "{sql}");
        }
    }
}
