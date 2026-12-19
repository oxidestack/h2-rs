//! `Insert`, `Update`, `Delete`, with the row pipeline of `Table` (`convertInsertRow`, `convertUpdateRow`,
//! `Column.validateConvertUpdateSequence`, `updateRows`) and the row checks of `ConstraintReferential`.

use std::cmp::Ordering;

use crate::value::type_info::TypeInfo;

use super::ast::DeltaOption;
use crate::expression::Expression;
use super::CommandContainer;
use super::ast::{self, Statement};
use super::query::{self, Ctx, Ex, Filter, PreparedSelect, PreparedStatement, Scope};
use crate::engine::database::{Database, R};
use crate::engine::session::SessionState;
use crate::message::{self, DbException};
use crate::schema::trigger_object::trigger_type;
use crate::schema::{ConstraintKind, IndexStorage, RightObject, TriggerTarget, right};
use crate::value::ops::{self, Conversion};
use crate::value::{SearchRow, Value};

/// `Insert` after preparation.
#[derive(Clone, Debug)]
pub struct PreparedInsert {
    pub table_id: i32,
    pub columns: Vec<usize>,
    /// `_ROWID_` in the column list: its position in the list and per VALUES row its expression.
    pub row_id: Option<usize>,
    pub rows: Vec<Vec<Ex>>,
    /// `getSimpleSQL(expr)` of each VALUES row, for `setRow`.
    pub row_sql: Vec<String>,
    pub query: Option<Box<PreparedSelect>>,
    pub overriding_system: Option<bool>,
    pub checks: query::PreparedRowExprs,
    /// `insertFromSelect` (`DIRECT`).
    pub direct: bool,
    /// `INSERT IGNORE` / `ON CONFLICT DO NOTHING`.
    pub ignore: bool,
    /// `ON DUPLICATE KEY UPDATE`: the target table's filter and the update actions.
    pub on_duplicate: Option<(Vec<Filter>, Vec<Option<Ex>>)>,
}

/// `Update` after preparation.
#[derive(Clone, Debug)]
pub struct PreparedUpdate {
    pub filters: Vec<Filter>,
    /// Per column: `None` keeps the old value; `Some(Ex::Default)` is SET DEFAULT.
    pub actions: Vec<Option<Ex>>,
    pub condition: Option<Ex>,
    pub fetch: Option<Ex>,
    pub checks: query::PreparedRowExprs,
}

/// `Delete` after preparation.
#[derive(Clone, Debug)]
pub struct PreparedDelete {
    pub filters: Vec<Filter>,
    pub condition: Option<Ex>,
    pub fetch: Option<Ex>,
}

/// `Parser.readTableColumn` + `Table.getColumn` for a DML column list.
fn column_of(db: &Database, f: &Filter, c: &ast::ColumnName) -> R<usize> {
    let table = db.table(target_id(f));
    let Some(name) = &c.column else { return Err(DbException::unsupported("_ROWID_ in a column list")) };
    if let Some(a) = &c.table_alias {
        if *a != f.alias {
            return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[a]));
        }
    }
    table.column_index(name).ok_or_else(|| DbException::get(message::COLUMN_NOT_FOUND_1, &[name]))
}

/// The table a data change statement's filter writes: its table, or the view it reads (`TableView`; object ids
/// of tables and views never collide).
fn target_id(f: &Filter) -> i32 {
    f.table_id.or(f.view).expect("data change target")
}

/// `User.checkTableRight(table, mask)` of a data change statement's target table or view.
fn check_dml_right(db: &Database, s: &SessionState, f: &Filter, mask: i32) -> R<()> {
    let object = match (f.table_id, f.view) {
        (Some(t), _) => RightObject::Table(t),
        (None, Some(v)) => RightObject::View(v),
        _ => return Ok(()),
    };
    super::rights::check_table_right(db, s, object, mask)
}

/// A view as a data change target: its `Table` face ([`Database::set_view_table`]) from the filter's columns.
fn set_view_target(db: &mut Database, f: &Filter) {
    if let (None, Some(v), Some(d)) = (f.table_id, f.view, &f.derived) {
        let columns: Vec<_> = d.columns.iter().map(|c| (c.label.clone(), c.type_info.clone())).collect();
        db.set_view_table(v, &columns);
    }
}

/// What the triggers of a data change target are defined on.
fn trigger_target(db: &Database, id: i32) -> TriggerTarget {
    if db.is_view(id) { TriggerTarget::View(id) } else { TriggerTarget::Table(id) }
}

/// `QueryExpressionTable.addRow` / `removeRow`: a view is written only by its INSTEAD OF triggers.
fn view_not_writable(what: &str) -> DbException {
    DbException::get(message::FEATURE_NOT_SUPPORTED_1, &[&format!("TableView.{what}")])
}

/// The DML plan: H2 plans the target filter with no select, so no column set is read.
fn plan_target(db: &Database, filters: Vec<Filter>, condition: Option<Ex>) -> (Vec<Filter>, Option<Ex>) {
    let mut p = PreparedSelect {
        filters,
        order: Vec::new(),
        expressions: Vec::new(),
        columns: Vec::new(),
        visible: 0,
        condition,
        distinct: false,
        aggregates: Vec::new(),
        group_query: false,
        group_by: Vec::new(),
        having: None,
        sort: Vec::new(),
        offset: None,
        fetch: None,
        for_update: false,
        for_update_timeout: -1,
        qualify: None,
        plan: query::PlanInfo::default(),
    };
    query::plan_dml(db, &mut p);
    (p.filters, p.condition)
}

/// `Table.getVisibleColumns()` as column positions.
fn visible_columns(columns: &[crate::schema::Column]) -> Vec<usize> {
    (0..columns.len()).filter(|&i| columns[i].visible).collect()
}

pub fn prepare_insert(db: &mut Database, s: &mut SessionState, i: &ast::Insert) -> R<PreparedInsert> {
    let f = query::table_filter_unchecked(db, s, &i.table, None)?;
    // the parser reads the subqueries of the VALUES rows (and so checks their SELECT rights) before any statement check
    {
        let mut ctes = Vec::new();
        for e in i.rows.iter().flatten() {
            super::ddl::expression_read_tables(db, s, e, &mut ctes)?;
        }
    }
    set_view_target(db, &f);
    let table_id = target_id(&f);
    let mut row_id = None;
    let columns: Vec<usize> = match &i.columns {
        Some(list) => {
            let mut out = Vec::new();
            for (position, c) in list.iter().enumerate() {
                if c.column.is_none() {
                    // the row key: only for VALUES rows
                    if i.query.is_some() || row_id.is_some() {
                        return Err(DbException::unsupported("_ROWID_ in a column list"));
                    }
                    row_id = Some(position);
                    continue;
                }
                let idx = column_of(db, &f, c)?;
                if out.contains(&idx) {
                    return Err(DbException::get(
                        message::DUPLICATE_COLUMN_NAME_1,
                        &[&db.table(table_id).columns[idx].name],
                    ));
                }
                out.push(idx);
            }
            out
        }
        None => {
            if i.rows.first().is_some_and(|r| r.is_empty()) {
                Vec::new()
            } else {
                visible_columns(&db.table(table_id).columns)
            }
        }
    };
    let mut rows = Vec::new();
    let mut row_sql = Vec::new();
    for r in &i.rows {
        if r.len() != columns.len() + usize::from(row_id.is_some()) {
            return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
        }
        let mut scope = Scope { db, filters: &[], aggregates: None, session: Some(&*s) };
        let row = r.iter().map(|e| scope.resolve(e)).collect::<R<Vec<_>>>()?;
        // Insert.prepare: a parameter given as a column's value takes the column's type (Parameter.setColumn)
        let mut slot = 0;
        for (position, e) in row.iter().enumerate() {
            if row_id == Some(position) {
                continue;
            }
            if let Ex::Param(p) = e {
                query::bind_parameter(*p, &db.table(table_id).columns[columns[slot]].type_info);
            }
            slot += 1;
        }
        rows.push(row);
        row_sql.push(r.iter().map(crate::expression::sql::unenclosed).collect::<Vec<_>>().join(", "));
    }
    let query = match &i.query {
        Some(q) => {
            let p = query::prepare_query(db, s, q)?;
            if p.visible != columns.len() {
                return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
            }
            Some(Box::new(p))
        }
        None => None,
    };
    let checks = prepare_checks(db, s, table_id)?;
    let on_duplicate = match &i.on_duplicate {
        Some(set) => {
            let filters = vec![query::table_filter_unchecked(db, s, &i.table, None)?];
            let actions = update_actions(db, s, &filters, 0, set)?;
            Some((filters, actions))
        }
        None => None,
    };
    // Insert.insertRows: User.checkTableRight(table, Right.INSERT)
    check_dml_right(db, s, &f, right::INSERT)?;
    Ok(PreparedInsert {
        table_id,
        columns,
        row_id,
        rows,
        row_sql,
        query,
        overriding_system: i.overriding_system,
        checks,
        direct: i.insert_from_select,
        ignore: i.ignore,
        on_duplicate,
    })
}

pub fn prepare_update(db: &mut Database, s: &mut SessionState, u: &ast::Update) -> R<PreparedUpdate> {
    let f = query::table_filter(db, s, &u.table, u.alias.as_ref())?;
    // Update.update: User.checkTableRight(table, Right.UPDATE)
    check_dml_right(db, s, &f, right::UPDATE)?;
    set_view_target(db, &f);
    let filters = vec![f];
    let condition = match &u.condition {
        Some(c) => {
            query::optimize_condition(Scope { db, filters: &filters, aggregates: None, session: Some(&*s) }.resolve(c)?)
        }
        None => None,
    };
    let actions = update_actions(db, s, &filters, 0, &u.set)?;
    let fetch = match &u.fetch {
        Some(e) => Some(Scope { db, filters: &[], aggregates: None, session: Some(&*s) }.resolve(e)?),
        None => None,
    };
    let (filters, condition) = plan_target(db, filters, condition);
    let checks = match filters[0].table_id {
        Some(t) => prepare_checks(db, s, t)?,
        None => query::PreparedRowExprs::default(),
    };
    Ok(PreparedUpdate { filters, actions, condition, fetch, checks })
}

/// `Table.getSQL(TRACE_SQL_FLAGS)`.
fn trace_table_sql(t: &crate::schema::Table) -> String {
    format!("{}.{}", query::quote_if_required(&t.schema), query::quote_if_required(&t.name))
}

/// `IndexColumn.writeColumns(builder, columns, TRACE_SQL_FLAGS)`.
fn write_columns_trace(columns: &[crate::schema::IndexColumn]) -> String {
    columns
        .iter()
        .map(|c| {
            let mut b = query::quote_if_required(&c.column_name);
            if c.sort_type & ast::sort_order::DESCENDING != 0 {
                b.push_str(" DESC");
            }
            if c.sort_type & ast::sort_order::NULLS_FIRST != 0 {
                b.push_str(" NULLS FIRST");
            } else if c.sort_type & ast::sort_order::NULLS_LAST != 0 {
                b.push_str(" NULLS LAST");
            }
            b
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn quoted_name(n: &str) -> String {
    crate::schema::quoted(n)
}

pub fn prepare_delete(db: &mut Database, s: &mut SessionState, d: &ast::Delete) -> R<PreparedDelete> {
    let f = query::table_filter(db, s, &d.table, d.alias.as_ref())?;
    // Delete.update: User.checkTableRight(table, Right.DELETE)
    check_dml_right(db, s, &f, right::DELETE)?;
    set_view_target(db, &f);
    let filters = vec![f];
    let condition = match &d.condition {
        Some(c) => {
            query::optimize_condition(Scope { db, filters: &filters, aggregates: None, session: Some(&*s) }.resolve(c)?)
        }
        None => None,
    };
    let fetch = match &d.fetch {
        Some(e) => Some(Scope { db, filters: &[], aggregates: None, session: Some(&*s) }.resolve(e)?),
        None => None,
    };
    let (filters, condition) = plan_target(db, filters, condition);
    Ok(PreparedDelete { filters, condition, fetch })
}

/// `Prepared.update()` of INSERT / UPDATE / DELETE.
pub fn update(db: &mut Database, s: &mut SessionState, c: &CommandContainer, params: &[Value]) -> R<i64> {
    let r = match (&c.prepared, &c.parsed.statement) {
        (Some(PreparedStatement::Insert(p)), Statement::Insert(_)) => insert(db, s, c, p, params),
        (Some(PreparedStatement::Update(p)), Statement::Update(_)) => run_update(db, s, p, params),
        (Some(PreparedStatement::Merge(p)), Statement::Merge(_)) => run_merge(db, s, c, p, params),
        (Some(PreparedStatement::MergeUsing(p)), Statement::MergeUsing(_)) => run_merge_using(db, s, p, params),
        (Some(PreparedStatement::Delete(p)), Statement::Delete(_)) => run_delete(db, s, p, params),
        _ => Err(DbException::internal("DML not prepared")),
    };
    r
}

fn get_data_conversion_error(db: &Database, table_id: i32, column: usize, v: &Value) -> DbException {
    let t = db.table(table_id);
    let msg = format!("{} ({}: {})", ops::get_trace_sql(v), t.name, t.columns[column].get_create_sql(false));
    DbException::get(message::DATA_CONVERSION_ERROR_1, &[&msg])
}

/// `Column.validateConvertUpdateSequence(session, value, row)`.
fn validate_convert(ctx: &mut Ctx, table_id: i32, column: usize, value: Option<Value>) -> R<Value> {
    let col = ctx.db.table(table_id).columns[column].clone();
    let value = match value {
        Some(v) => v,
        None => {
            if let Some(seq) = col.sequence {
                // session.getNextValueFor(sequence, null)
                let v = ctx.db.sequence_next(seq, ctx.tx)?;
                ctx.db.current_value_for.insert((ctx.session_id, seq), v.clone());
                return ops::convert_to(&v, &col.type_info, Conversion::Assign, Some(&col.name));
            }
            match &super::domain::effective_default(ctx.db, &col) {
                None => Value::Null,
                Some(e) => eval_column_expression(ctx, table_id, column, false, e)?,
            }
        }
    };
    if value.is_null() && !col.nullable {
        return Err(DbException::get(message::NULL_NOT_ALLOWED, &[&col.name]));
    }
    match ops::convert_to(&value, &col.type_info, Conversion::Assign, Some(&col.name)) {
        Ok(v) => {
            if let Some((d, _)) = &col.domain {
                query::check_domain(ctx, *d, &v)?;
            }
            if let (Some(seq), true) = (col.sequence, ctx.db.mode.update_sequence_on_manual_identity_insertion) {
                if !v.is_null() {
                    update_sequence_if_required(ctx.db, ctx.tx, seq, ops::get_long(&v)?)?;
                }
            }
            Ok(v)
        }
        Err(e) if e.error_code == message::DATA_CONVERSION_ERROR_1 => {
            Err(get_data_conversion_error(ctx.db, table_id, column, &value))
        }
        Err(e) => Err(e),
    }
}

/// `Table.convertInsertRow(session, row, overridingSystem)`.
fn convert_insert_row(ctx: &mut Ctx, table_id: i32, row: &mut [Option<Value>], overriding: Option<bool>) -> R<()> {
    let n = row.len();
    for i in 0..n {
        let col = ctx.db.table(table_id).columns[i].clone();
        let mut value = row[i].take();
        if value.as_ref().is_some_and(Value::is_null) && col.default_on_null {
            value = None;
        }
        if col.sequence.is_some() {
            if overriding == Some(false) {
                value = None;
            } else if overriding.is_none() && value.is_some() && col.generated_always {
                let t = ctx.db.table(table_id);
                return Err(DbException::get(
                    message::GENERATED_COLUMN_CANNOT_BE_ASSIGNED_1,
                    &[&format!("{}.{}", trace_table_sql(t), query::quote_if_required(&col.name))],
                ));
            }
        } else if col.generated_always {
            if value.is_some() {
                let t = ctx.db.table(table_id);
                return Err(DbException::get(
                    message::GENERATED_COLUMN_CANNOT_BE_ASSIGNED_1,
                    &[&format!("{}.{}", trace_table_sql(t), query::quote_if_required(&col.name))],
                ));
            }
            continue;
        }
        row[i] = Some(validate_convert(ctx, table_id, i, value)?);
    }
    convert_generated(ctx, table_id, row)
}

/// The generated columns of a converted row (`Column.getDefaultOrGenerated` with the row as the column's table
/// filter), after every other column.
fn convert_generated(ctx: &mut Ctx, table_id: i32, row: &mut [Option<Value>]) -> R<()> {
    let generated: Vec<usize> =
        (0..row.len()).filter(|&i| ctx.db.table(table_id).columns[i].is_generated() && row[i].is_none()).collect();
    if generated.is_empty() {
        return Ok(());
    }
    let t = ctx.db.table(table_id);
    let filters = vec![query::Filter {
        table_id: Some(t.id),
        alias: t.name.clone(),
        schema: t.schema.clone(),
        ..query::Filter::dual()
    }];
    for i in generated {
        let Some(e) = ctx.db.table(table_id).columns[i].default_expression.clone() else { continue };
        let ex = Scope { db: ctx.db, filters: &filters, aggregates: None, session: None }.resolve(&e)?;
        let current = SearchRow { key: 0, values: row.to_vec() };
        let saved_rows = std::mem::replace(&mut ctx.rows, vec![Some(current)]);
        let saved_tables = std::mem::replace(&mut ctx.tables, vec![Some(table_id)]);
        let v = query::eval(ctx, &ex);
        ctx.rows = saved_rows;
        ctx.tables = saved_tables;
        row[i] = Some(validate_convert(ctx, table_id, i, Some(v?))?);
    }
    Ok(())
}

/// The referential constraints touching a table.
fn referential_constraints(db: &Database, table_id: i32) -> Vec<i32> {
    db.table(table_id)
        .constraints
        .iter()
        .copied()
        .filter(|c| matches!(db.constraints.get(c).map(|x| &x.kind), Some(ConstraintKind::Referential { .. })))
        .collect()
}

/// `ConstraintReferential.getShortDescription(searchIndex, check)`.
fn short_description(db: &Database, cid: i32, search_index: i32, check: &SearchRow) -> String {
    let mut b = referential_description(db, &db.constraints[&cid]);
    let c = &db.constraints[&cid];
    let cols = &db.indexes[&search_index].columns;
    let len = c.columns.len().min(cols.len());
    b.push_str(" (");
    for (i, ic) in cols.iter().take(len).enumerate() {
        if i > 0 {
            b.push_str(", ");
        }
        if let Some(v) = check.values.get(ic.column_id).cloned().flatten() {
            b.push_str(&ops::get_trace_sql(&v));
        }
    }
    b.push(')');
    b
}

/// `ConstraintReferential.getShortDescription(null, null)`.
pub fn referential_description(db: &Database, c: &crate::schema::Constraint) -> String {
    let ConstraintKind::Referential { ref_table, ref_columns, .. } = &c.kind else { unreachable!() };
    let t = db.table(c.table_id);
    let rt = db.table(*ref_table);
    format!(
        "{}: {} FOREIGN KEY({}) REFERENCES {}({})",
        c.name,
        trace_table_sql(t),
        write_columns_trace(&c.columns),
        trace_table_sql(rt),
        write_columns_trace(ref_columns)
    )
}

/// `ConstraintReferential.existsRow(session, searchIndex, check, excluding)`.
fn exists_row(ctx: &mut Ctx, index_id: i32, n_columns: usize, check: &SearchRow, excluding: Option<i64>) -> R<bool> {
    let table_id = ctx.db.indexes[&index_id].table_id;
    ctx.db.lock_table_read(ctx.session_id, table_id)?;
    let cols: Vec<usize> = ctx.db.indexes[&index_id].columns.iter().map(|c| c.column_id).collect();
    let keys = match ctx.db.indexes[&index_id].storage {
        IndexStorage::Secondary(_) => {
            let mut bound = check.clone();
            for (i, v) in bound.values.iter_mut().enumerate() {
                if !cols[..n_columns.min(cols.len())].contains(&i) {
                    *v = None;
                }
            }
            ctx.db.index_scan(ctx.tx, index_id, Some(&bound), Some(&bound))?
        }
        // a spatial index is never the index of a foreign key
        IndexStorage::Spatial(_) => Vec::new(),
        IndexStorage::Delegate => match check.values.get(cols[0]).cloned().flatten().and_then(|v| v.as_i64()) {
            Some(k) => vec![k],
            None => Vec::new(),
        },
    };
    for k in keys {
        if Some(k) == excluding {
            continue;
        }
        let Some(found) = ctx.db.get_row(ctx.tx, table_id, k)? else { continue };
        let mut all_equal = true;
        for &c in cols.iter().take(n_columns) {
            let a = check.values.get(c).cloned().flatten().unwrap_or(Value::Null);
            let b = found.values.get(c).cloned().flatten().unwrap_or(Value::Null);
            if crate::value::codec::compare_values(&a, &b, 0).map_err(crate::engine::database::store_error)?
                != Ordering::Equal
            {
                all_equal = false;
                break;
            }
        }
        if all_equal {
            return Ok(true);
        }
    }
    Ok(false)
}

fn value_at(r: &SearchRow, i: usize) -> Value {
    r.values.get(i).cloned().flatten().unwrap_or(Value::Null)
}

fn are_equal(a: &Value, b: &Value) -> bool {
    if a.is_null() || b.is_null() {
        return a.is_null() && b.is_null();
    }
    ops::compare(a, b).map(|o| o == Ordering::Equal).unwrap_or(false)
}

thread_local! {
    /// The referential constraints running an update action on their own table (`skipOwnTable`).
    static SKIP_OWN_TABLE: std::cell::RefCell<Vec<i32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `ConstraintReferential.checkRow(session, t, oldRow, newRow)` (after-row constraints).
fn fire_constraints(ctx: &mut Ctx, table_id: i32, old: Option<&SearchRow>, new: Option<&SearchRow>) -> R<()> {
    if !ctx.db.referential_integrity {
        return Ok(());
    }
    for cid in referential_constraints(ctx.db, table_id) {
        let c = ctx.db.constraints[&cid].clone();
        if let ConstraintKind::Referential { ref_table, .. } = &c.kind {
            if !ctx.db.table(c.table_id).check_foreign_key_constraints
                || !ctx.db.tables.get(ref_table).is_none_or(|t| t.check_foreign_key_constraints)
            {
                continue;
            }
        }
        let ConstraintKind::Referential {
            ref_table,
            ref_columns,
            index,
            ref_constraint,
            delete_action,
            update_action,
            ..
        } = c.kind.clone()
        else {
            continue;
        };
        // ConstraintReferential.skipOwnTable: while the constraint runs its own action on the child table, the
        // rows it changes are not checked against the parent
        if c.table_id == table_id && !SKIP_OWN_TABLE.with(|v| v.borrow().contains(&cid)) {
            check_row_own_table(ctx, cid, &c, ref_table, &ref_columns, ref_constraint, old, new)?;
        }
        if ref_table == table_id {
            let Some(old) = old else { continue };
            if let Some(new) = new {
                if ref_columns.iter().all(|rc| are_equal(&value_at(old, rc.column_id), &value_at(new, rc.column_id))) {
                    continue;
                }
            }
            let action = if new.is_none() { delete_action } else { update_action };
            match action {
                ast::ConstraintAction::Restrict => {
                    // checkRow(session, oldRow)
                    let n = ctx.db.table(c.table_id).columns.len();
                    let mut check = SearchRow { key: 0, values: vec![None; n] };
                    let mut has_null = false;
                    for (i, ic) in c.columns.iter().enumerate() {
                        let ct = ctx.db.column_type(c.table_id, ic.column_id);
                        let v =
                            ops::convert_to(&value_at(old, ref_columns[i].column_id), &ct, Conversion::Convert, None)?;
                        if v.is_null() {
                            has_null = true;
                            break;
                        }
                        check.values[ic.column_id] = Some(v);
                    }
                    if has_null {
                        continue;
                    }
                    let excluding = if ref_table == c.table_id { Some(old.key) } else { None };
                    if exists_row(ctx, index, c.columns.len(), &check, excluding)? {
                        return Err(DbException::get(
                            message::REFERENTIAL_INTEGRITY_VIOLATED_CHILD_EXISTS_1,
                            &[&short_description(ctx.db, cid, index, &check)],
                        ));
                    }
                }
                ast::ConstraintAction::Cascade if new.is_none() => {
                    // DELETE FROM child WHERE columns = old ref values
                    let child = c.table_id;
                    let rows = ctx.db.table_rows(ctx.tx, child)?;
                    let mut doomed = Vec::new();
                    for r in rows {
                        let m = c.columns.iter().enumerate().all(|(i, ic)| {
                            are_equal(&value_at(&r, ic.column_id), &value_at(old, ref_columns[i].column_id))
                        });
                        if m {
                            doomed.push(r);
                        }
                    }
                    for r in &doomed {
                        ctx.db.remove_row(ctx.tx, child, r)?;
                    }
                    for r in &doomed {
                        fire_constraints(ctx, child, Some(r), None)?;
                    }
                }
                action => {
                    // UPDATE child SET columns = new ref values / NULL / DEFAULT WHERE columns = old ref values
                    let child = c.table_id;
                    let rows = ctx.db.table_rows(ctx.tx, child)?;
                    let mut changes = Vec::new();
                    for r in rows {
                        let m = c.columns.iter().enumerate().all(|(i, ic)| {
                            are_equal(&value_at(&r, ic.column_id), &value_at(old, ref_columns[i].column_id))
                        });
                        if !m || (ref_table == child && r.key == old.key) {
                            continue;
                        }
                        let mut values = r.values.clone();
                        for (i, ic) in c.columns.iter().enumerate() {
                            let v = match action {
                                ast::ConstraintAction::Cascade => {
                                    Some(value_at(new.expect("update"), ref_columns[i].column_id))
                                }
                                ast::ConstraintAction::SetNull => Some(Value::Null),
                                _ => None,
                            };
                            values[ic.column_id] = Some(validate_convert(ctx, child, ic.column_id, v)?);
                        }
                        changes.push((r, values));
                    }
                    for (r, values) in &changes {
                        let row = SearchRow { key: r.key, values: values.clone() };
                        check_constraints_before(ctx, child, &row)?;
                        ctx.db.remove_row(ctx.tx, child, r)?;
                        let key = ctx.db.add_row(ctx.tx, child, row.clone())?;
                        let added = SearchRow { key, values: row.values };
                        SKIP_OWN_TABLE.with(|v| v.borrow_mut().push(cid));
                        let done = fire_constraints(ctx, child, Some(r), Some(&added));
                        SKIP_OWN_TABLE.with(|v| v.borrow_mut().pop());
                        done?;
                    }
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn check_row_own_table(
    ctx: &mut Ctx,
    cid: i32,
    c: &crate::schema::Constraint,
    ref_table: i32,
    ref_columns: &[crate::schema::IndexColumn],
    ref_constraint: i32,
    old: Option<&SearchRow>,
    new: Option<&SearchRow>,
) -> R<()> {
    let Some(new) = new else { return Ok(()) };
    let mut columns_equal = old.is_some();
    for ic in &c.columns {
        let v = value_at(new, ic.column_id);
        if v.is_null() {
            return Ok(());
        }
        if columns_equal && !are_equal(&v, &value_at(old.unwrap(), ic.column_id)) {
            columns_equal = false;
        }
    }
    if columns_equal {
        return Ok(());
    }
    if ref_table == c.table_id {
        let same = c
            .columns
            .iter()
            .enumerate()
            .all(|(i, ic)| are_equal(&value_at(new, ref_columns[i].column_id), &value_at(new, ic.column_id)));
        if same {
            return Ok(());
        }
    }
    let n = ctx.db.table(ref_table).columns.len();
    let mut check = SearchRow { key: 0, values: vec![None; n] };
    for (i, ic) in c.columns.iter().enumerate() {
        let rc = ref_columns[i].column_id;
        let ct = ctx.db.column_type(ref_table, rc);
        check.values[rc] = Some(ops::convert_to(&value_at(new, ic.column_id), &ct, Conversion::Convert, None)?);
    }
    let Some(ref_index) = ctx.db.constraints.get(&ref_constraint).and_then(|x| x.index()) else {
        return Err(DbException::internal("referenced constraint without index"));
    };
    if !exists_row(ctx, ref_index, c.columns.len(), &check, None)? {
        return Err(DbException::get(
            message::REFERENTIAL_INTEGRITY_VIOLATED_PARENT_MISSING_1,
            &[&short_description(ctx.db, cid, ref_index, &check)],
        ));
    }
    Ok(())
}

/// `fireBeforeRow`, `Table.addRow`, `fireAfterRow`: the row as the BEFORE triggers left it (not added when an
/// INSTEAD OF trigger did the work).
fn add_row(ctx: &mut Ctx, table_id: i32, mut values: Vec<Option<Value>>) -> R<Vec<Option<Value>>> {
    let target = trigger_target(ctx.db, table_id);
    if fire_row(ctx, target, None, Some(&mut values), true)? {
        return Ok(values);
    }
    if let TriggerTarget::View(_) = target {
        return Err(view_not_writable("addRow"));
    }
    ctx.db.lock_table(ctx.session_id, table_id)?;
    let mut row = SearchRow { key: ctx.insert_key.take().unwrap_or(0), values };
    check_constraints_before(ctx, table_id, &row)?;
    row.key = ctx.db.add_row(ctx.tx, table_id, row.clone())?;
    fire_row(ctx, target, None, Some(&mut row.values.clone()), false)?;
    fire_constraints(ctx, table_id, None, Some(&row))?;
    Ok(row.values)
}

// ---------------------------------------------------------------------------------------------------
// triggers (Table.fire, Table.fireRow, TriggerObject.fire / fireRow)

/// `TriggerObject.load()` and a call of its callback; the callback is out of the trigger while it runs.
fn call_trigger(ctx: &mut Ctx, id: i32, old: Option<&[Value]>, new: Option<&mut [Value]>) -> R<()> {
    let target = ctx.db.triggers[&id].target;
    let table = ctx.db.trigger_target_name(target);
    let t = ctx.db.triggers.get_mut(&id).expect("trigger");
    t.load(&table)?;
    let (name, class) = (t.name.clone(), t.trigger_class_name.clone());
    let mut callback = t.callback.take().expect("loaded");
    // TriggerObject.fire / fireRow: commit and rollback disabled, lastIdentity restored; fireRow (a row trigger:
    // old or new row given) also turns autocommit off
    let identity = ctx.db.last_identity.get(&ctx.session_id).cloned();
    let row_based = old.is_some() || new.is_some();
    let mut conn = FiringSession::new(ctx, row_based);
    let r = callback.fire(&mut conn, old, new);
    let ended = conn.session.transaction != Some(conn.tx);
    let next = conn.session.transaction;
    // a COMMIT / ROLLBACK after BEGIN turned autocommit back on: fire leaves it so, fireRow restores the old value
    let (auto_commit, at_end) = (conn.session.auto_commit, conn.session.auto_commit_at_transaction_end);
    drop(conn);
    let auto_commit = if row_based { ctx.auto_commit } else { auto_commit };
    ctx.auto_commit = auto_commit;
    ctx.session_meta.auto_commit_at_transaction_end = at_end;
    // after the trigger's own statements took theirs (at their end_statement)
    ctx.db.trigger_auto_commit.insert(ctx.session_id, (ctx.session_meta.trigger_depth, auto_commit, at_end));
    if ended {
        // the trigger committed or rolled back (no table locked yet): the statement goes on in the session's next
        // transaction, which the firing session's state adopts (SessionState::transaction)
        let next = match next {
            Some(t) => t,
            None => ctx
                .db
                .store
                .begin_with(ctx.lock_timeout, ctx.session_id, ctx.session_meta.isolation_level)
                .map_err(crate::engine::database::store_error)?,
        };
        let first = match ctx.db.trigger_transactions.get(&ctx.session_id) {
            Some(&(first, last)) if last == ctx.tx => first,
            _ => ctx.tx,
        };
        ctx.db.trigger_transactions.insert(ctx.session_id, (first, next));
        ctx.tx = next;
    }
    match identity {
        Some(v) => ctx.db.last_identity.insert(ctx.session_id, v),
        None => ctx.db.last_identity.remove(&ctx.session_id),
    };
    if let Some(t) = ctx.db.triggers.get_mut(&id) {
        t.callback = Some(callback);
    }
    r.map_err(|e| crate::schema::trigger_object::error_executing(&name, &class, e))
}

/// `session.createConnection(false)` as a trigger gets it: statements run in the session (and transaction) of
/// the statement that fired the trigger, which may not be committed or rolled back from there.
pub(crate) struct FiringSession<'c> {
    db: &'c mut Database,
    session: SessionState,
    /// The firing statement's transaction.
    tx: crate::mvstore::tx::Tx,
}

impl<'c> FiringSession<'c> {
    fn new(ctx: &'c mut Ctx<'_>, row_based: bool) -> Self {
        let mut session = SessionState::new(ctx.session_id, &ctx.user, ctx.lock_timeout);
        session.transaction = Some(ctx.tx);
        // a statement trigger's statements commit in autocommit mode (TriggerObject.fire leaves it on), which the
        // table locks of an AFTER trigger refuse
        session.auto_commit = !row_based && ctx.auto_commit;
        session.auto_commit_at_transaction_end = ctx.session_meta.auto_commit_at_transaction_end;
        session.trigger_depth = ctx.session_meta.trigger_depth + 1;
        session.commit_or_rollback_disabled = true;
        session.current_schema = ctx.schema.clone();
        let meta = &ctx.session_meta;
        session.isolation_level = meta.isolation_level;
        session.query_timeout = meta.query_timeout;
        session.truncate_large_length = meta.truncate_large_length;
        session.variable_binary = meta.variable_binary;
        session.non_keywords = meta.non_keywords.clone();
        session.session_start = meta.session_start.clone();
        session.time_zone = crate::util::date_time::current_time_zone();
        FiringSession { db: &mut *ctx.db, session, tx: ctx.tx }
    }

    /// `prepareStatement(sql)` with `params` set (`JdbcPreparedStatement.setParameter`, then the check of
    /// `Command.executeQuery` / `executeUpdate` that every parameter is set).
    fn prepare(&mut self, sql: &str, params: &[Value]) -> R<CommandContainer> {
        let p = self.session.provider(self.db.mode);
        let c = crate::util::date_time::with_provider(p, || super::prepare(self.db, &mut self.session, sql))?;
        let n = c.parameter_count();
        if params.len() > n {
            return Err(DbException::get_invalid_value("parameterIndex", &(n + 1).to_string()));
        }
        if params.len() < n {
            return Err(DbException::get(message::PARAMETER_NOT_SET_1, &[&format!("#{}", params.len() + 1)]));
        }
        Ok(c)
    }
}

impl crate::schema::trigger_object::TriggerConnection for FiringSession<'_> {
    fn query(&mut self, sql: &str, params: &[Value]) -> R<Vec<Vec<Value>>> {
        let c = self.prepare(sql, params)?;
        query::without_delta_collector(|| {
            crate::engine::session::execute_query(self.db, &mut self.session, &c, params).map(|r| r.rows)
        })
    }

    fn query_with_columns(&mut self, sql: &str, params: &[Value]) -> R<(Vec<(String, TypeInfo)>, Vec<Vec<Value>>)> {
        let c = self.prepare(sql, params)?;
        let r = query::without_delta_collector(|| {
            crate::engine::session::execute_query(self.db, &mut self.session, &c, params)
        })?;
        Ok((r.columns.into_iter().map(|c| (c.label, c.type_info)).collect(), r.rows))
    }

    fn update(&mut self, sql: &str, params: &[Value]) -> R<i64> {
        let c = self.prepare(sql, params)?;
        query::without_delta_collector(|| {
            crate::engine::session::execute_update(self.db, &mut self.session, &c, params, true)
        })
    }
}

impl FiringSession<'_> {
    /// The session a Java method that takes a `Connection` is given when it is called while a statement runs
    /// (`session.createConnection(false)`): the statement's own transaction, which its statements join without ending it.
    pub(crate) fn for_method<'c>(ctx: &'c mut Ctx<'_>) -> FiringSession<'c> {
        FiringSession::new(ctx, true)
    }
}

/// `session.createConnection(columnList)` while a statement is prepared: the statements a Java method runs go to
/// the preparing session itself.
pub(crate) struct PreparingSession<'c> {
    pub db: &'c mut Database,
    pub session: &'c mut SessionState,
}

impl crate::schema::trigger_object::TriggerConnection for PreparingSession<'_> {
    fn query(&mut self, sql: &str, params: &[Value]) -> R<Vec<Vec<Value>>> {
        self.query_with_columns(sql, params).map(|r| r.1)
    }

    fn query_with_columns(&mut self, sql: &str, params: &[Value]) -> R<(Vec<(String, TypeInfo)>, Vec<Vec<Value>>)> {
        let p = self.session.provider(self.db.mode);
        let c = crate::util::date_time::with_provider(p, || super::prepare(self.db, self.session, sql))?;
        let r = query::without_delta_collector(|| {
            crate::engine::session::execute_query(self.db, self.session, &c, params)
        })?;
        Ok((r.columns.into_iter().map(|c| (c.label, c.type_info)).collect(), r.rows))
    }

    fn update(&mut self, sql: &str, params: &[Value]) -> R<i64> {
        let p = self.session.provider(self.db.mode);
        let c = crate::util::date_time::with_provider(p, || super::prepare(self.db, self.session, sql))?;
        query::without_delta_collector(|| {
            crate::engine::session::execute_update(self.db, self.session, &c, params, true)
        })
    }
}

/// `Table.fire(session, type, beforeAction)`: the statement triggers.
fn fire_statement(ctx: &mut Ctx, target: TriggerTarget, type_mask: i32, before: bool) -> R<()> {
    for id in ctx.db.triggers_of(target) {
        let t = &ctx.db.triggers[&id];
        if t.row_based || t.before != before || t.type_mask & type_mask == 0 {
            continue;
        }
        call_trigger(ctx, id, None, None)?;
    }
    Ok(())
}

/// `Table.fireRow(session, oldRow, newRow, beforeAction, false)`: the row triggers, until one that is INSTEAD OF
/// fired (then `true`). What a BEFORE trigger stored into the new row goes through
/// `convertUpdateRow(session, row, true)`.
fn fire_row(
    ctx: &mut Ctx,
    target: TriggerTarget,
    old: Option<&[Option<Value>]>,
    new: Option<&mut Vec<Option<Value>>>,
    before: bool,
) -> R<bool> {
    use crate::schema::trigger_object::trigger_type as tt;
    let ids = ctx.db.triggers_of(target);
    if ids.is_empty() {
        return Ok(false);
    }
    let objects = |r: &[Option<Value>]| -> Vec<Value> { r.iter().map(|v| v.clone().unwrap_or(Value::Null)).collect() };
    let mut new = new;
    for id in ids {
        let t = &ctx.db.triggers[&id];
        if !t.row_based || t.before != before {
            continue;
        }
        let (mask, insteadof, on_rollback) = (t.type_mask, t.insteadof, t.on_rollback);
        let table = ctx.db.trigger_target_name(target);
        ctx.db.triggers.get_mut(&id).expect("trigger").load(&table)?;
        let fire = (mask & tt::INSERT != 0 && old.is_none() && new.is_some())
            || (mask & tt::UPDATE != 0 && old.is_some() && new.is_some())
            || (mask & tt::DELETE != 0 && old.is_some() && new.is_none());
        if !fire {
            continue;
        }
        let old_list = old.map(objects);
        let mut new_list = new.as_deref().map(|n| objects(n));
        let backup = if before { new_list.clone() } else { None };
        let r = (|| -> R<()> {
            call_trigger(ctx, id, old_list.as_deref(), new_list.as_deref_mut())?;
            if let (Some(backup), Some(list), Some(row)) = (backup, &new_list, new.as_deref_mut()) {
                let mut modified = false;
                for (i, v) in list.iter().enumerate() {
                    if *v != backup[i] {
                        modified = true;
                        row[i] = Some(v.clone());
                    }
                }
                if modified {
                    let (TriggerTarget::Table(id) | TriggerTarget::View(id)) = target;
                    convert_update_row_from_trigger(ctx, id, row)?;
                }
            }
            Ok(())
        })();
        if let Err(e) = r {
            // an ON ROLLBACK trigger's failure is ignored
            if !on_rollback {
                return Err(e);
            }
        }
        if insteadof {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `Table.convertUpdateRow(session, row, true)`: a row a trigger modified; generated columns are computed again.
fn convert_update_row_from_trigger(ctx: &mut Ctx, table_id: i32, row: &mut [Option<Value>]) -> R<()> {
    for i in 0..row.len() {
        if ctx.db.table(table_id).columns[i].is_generated() {
            row[i] = None;
            continue;
        }
        let v = row[i].take();
        row[i] = Some(validate_convert(ctx, table_id, i, v)?);
    }
    convert_generated(ctx, table_id, row)
}

/// `Prepared.setRow(e, rowId, values)`.
fn set_row(e: DbException, sql: &str, row: usize, values: &str) -> DbException {
    let mut b = String::from(sql);
    b.push_str(" -- ");
    if row > 0 {
        b.push_str(&format!("row #{} ", row + 1));
    }
    b.push('(');
    b.push_str(values);
    b.push(')');
    e.add_sql(&b)
}

/// `Insert.insertRows()`.
/// `Insert` from a query result into every column of a table (`CreateTable.insertAsData`).
pub fn insert_rows(db: &mut Database, s: &mut SessionState, table_id: i32, rows: Vec<Vec<Value>>) -> R<i64> {
    let mut ctx = query::new_ctx(db, s, &[], &[])?;
    let mut count = 0;
    for r in rows {
        let mut row: Vec<Option<Value>> = r.into_iter().map(Some).collect();
        count += 1;
        convert_insert_row(&mut ctx, table_id, &mut row, None)?;
        add_row(&mut ctx, table_id, row)?;
    }
    Ok(count)
}

fn insert(
    db: &mut Database,
    s: &mut SessionState,
    c: &CommandContainer,
    p: &PreparedInsert,
    params: &[Value],
) -> R<i64> {
    let n = db.table(p.table_id).columns.len();
    let mut count = 0i64;
    let target = trigger_target(db, p.table_id);
    fire_statement(&mut query::new_ctx(db, s, &[], params)?, target, trigger_type::INSERT, true)?;
    if p.query.is_none() {
        let mut ctx = query::new_ctx(db, s, &[], params)?;
        ctx.prepared_checks = p.checks.clone();
        for (x, exprs) in p.rows.iter().enumerate() {
            ctx.row_number += 1;
            // Insert.insertRows: setCurrentRowNumber(x + 1)
            ctx.rownum = x as i64 + 1;
            let mut row: Vec<Option<Value>> = vec![None; n];
            let mut slot = 0;
            for (i, e) in exprs.iter().enumerate() {
                if p.row_id == Some(i) {
                    match query::eval(&mut ctx, e) {
                        Ok(v) => {
                            let key = ops::get_long(&ops::convert_to(&v, &TypeInfo::BIGINT, Conversion::Convert, None)?)?;
                            ctx.insert_key = Some(key);
                        }
                        Err(err) => return Err(set_row(err, &c.sql, x, &p.row_sql[x])),
                    }
                    continue;
                }
                let column = p.columns[slot];
                slot += 1;
                if matches!(e, Ex::Default) {
                    continue;
                }
                match query::eval(&mut ctx, e) {
                    Ok(v) => row[column] = Some(v),
                    Err(err) => return Err(set_row(err, &c.sql, x, &p.row_sql[x])),
                }
            }
            count += 1;
            convert_insert_row(&mut ctx, p.table_id, &mut row, p.overriding_system)?;
            query::collect_delta_row(DeltaOption::New, &row);
            let tried = p.on_duplicate.is_some().then(|| row.clone());
            match add_row(&mut ctx, p.table_id, row) {
                Ok(row) => collect_inserted_final_row(&mut ctx, p.table_id, &row),
                Err(e) => {
                    ctx.on_duplicate_row = tried;
                    count += handle_on_duplicate(&mut ctx, p, e, params)?
                }
            }
        }
    } else {
        db.lock_table(s.id, p.table_id)?;
        let q = p.query.as_ref().unwrap();
        let result = query::run_select(db, s, q, params)?;
        let mut ctx = query::new_ctx(db, s, &[], params)?;
        ctx.prepared_checks = p.checks.clone();
        for (x, r) in result.rows.into_iter().enumerate() {
            // Insert.addRow: setCurrentRowNumber(++rowNumber), so a default's NEXT VALUE FOR is taken per row
            ctx.row_number += 1;
            ctx.rownum = x as i64 + 1;
            let mut row: Vec<Option<Value>> = vec![None; n];
            for (j, v) in r.into_iter().enumerate() {
                row[p.columns[j]] = Some(v);
            }
            count += 1;
            convert_insert_row(&mut ctx, p.table_id, &mut row, p.overriding_system)?;
            query::collect_delta_row(DeltaOption::New, &row);
            let tried = p.on_duplicate.is_some().then(|| row.clone());
            match add_row(&mut ctx, p.table_id, row) {
                Ok(row) => collect_inserted_final_row(&mut ctx, p.table_id, &row),
                Err(e) => {
                    ctx.on_duplicate_row = tried;
                    count += handle_on_duplicate(&mut ctx, p, e, params)?
                }
            }
        }
    }
    fire_statement(&mut query::new_ctx(db, s, &[], params)?, target, trigger_type::INSERT, false)?;
    Ok(count)
}

/// `Insert.handleOnDuplicate(de, currentRow)`: a duplicate key skips the row (`INSERT IGNORE`: -1 from the count)
/// or updates the existing row (`ON DUPLICATE KEY UPDATE`: +1, MySQL counts an updated row twice).
fn handle_on_duplicate(ctx: &mut Ctx, p: &PreparedInsert, e: DbException, params: &[Value]) -> R<i64> {
    let _ = params;
    if e.error_code != message::DUPLICATE_KEY_1 {
        return Err(e);
    }
    let Some((_, actions)) = &p.on_duplicate else {
        return if p.ignore { Ok(-1) } else { Err(e) };
    };
    let Some(key) = ctx.db.duplicate_row_key.take() else {
        return Err(DbException::unsupported("Unable to apply ON DUPLICATE KEY UPDATE, no index found!"));
    };
    let Some(old) = ctx.db.get_row(ctx.tx, p.table_id, key)? else { return Ok(0) };
    let saved = std::mem::replace(&mut ctx.rows, vec![Some(old.clone())]);
    let saved_tables = std::mem::replace(&mut ctx.tables, vec![Some(p.table_id)]);
    let r = (|| -> R<bool> {
        let new = updated_row(ctx, p.table_id, actions, &old)?;
        // SetClauseList.prepareUpdate(updateToCurrentValuesReturnsZero): an update to the current values counts 0
        let same = new.iter().enumerate().all(|(i, v)| v.as_ref().is_some_and(|v| *v == value_at(&old, i)));
        update_rows(ctx, p.table_id, &[(old.clone(), new)])?;
        Ok(!same)
    })();
    ctx.rows = saved;
    ctx.tables = saved_tables;
    ctx.on_duplicate_row = None;
    Ok(if r? { 1 } else { -1 })
}

fn fetch_limit(ctx: &mut Ctx, fetch: &Option<Ex>) -> R<i64> {
    let Some(e) = fetch else { return Ok(-1) };
    let v = query::eval(ctx, e)?;
    let l = if v.is_null() { -1 } else { ops::get_long(&v)? };
    if l < 0 {
        return Err(DbException::get_invalid_value("FETCH", &ops::get_trace_sql(&v)));
    }
    Ok(l)
}

/// `Update.update()`.
fn run_update(db: &mut Database, s: &mut SessionState, p: &PreparedUpdate, params: &[Value]) -> R<i64> {
    let table_id = target_id(&p.filters[0]);
    let mut ctx = query::new_ctx(db, s, &p.filters, params)?;
    ctx.prepared_checks = p.checks.clone();
    let target = trigger_target(ctx.db, table_id);
    fire_statement(&mut ctx, target, trigger_type::UPDATE, true)?;
    ctx.db.lock_table(ctx.session_id, table_id)?;
    let limit = fetch_limit(&mut ctx, &p.fetch)?;
    let mut pairs: Vec<(SearchRow, Vec<Option<Value>>)> = Vec::new();
    query::for_each_row(&mut ctx, &p.filters, p.condition.as_ref(), &mut |ctx| {
        if limit >= 0 && pairs.len() as i64 >= limit {
            return Ok(false);
        }
        // FilteredDataChangeStatement: setCurrentRowNumber(count + 1)
        ctx.row_number = pairs.len() as i64 + 1;
        let old = ctx.rows[0].clone().unwrap();
        // table.lockRow(session, oldRow, -1): a row deleted meanwhile is skipped, one changed meanwhile is read again
        let Some(old) = ctx.db.lock_row_latest(ctx.tx, table_id, &old, -1)? else { return Ok(true) };
        if Some(&old) != ctx.rows[0].as_ref() {
            ctx.rows[0] = Some(old.clone());
            if let Some(c) = p.condition.as_ref() {
                if query::bool_of(&query::eval(ctx, c)?)? != Some(true) {
                    return Ok(true);
                }
            }
        }
        query::collect_delta_row(DeltaOption::Old, &old.values);
        let new = updated_row(ctx, table_id, &p.actions, &old)?;
        query::collect_delta_row(DeltaOption::New, &new);
        pairs.push((old, new));
        Ok(true)
    })?;
    let finals = update_rows(&mut ctx, table_id, &pairs)?;
    for new in &finals {
        query::collect_delta_row(DeltaOption::Final, new);
    }
    fire_statement(&mut ctx, target, trigger_type::UPDATE, false)?;
    Ok(pairs.len() as i64)
}

/// `DataChangeDeltaTable.collectInsertedFinalRow`: in modes with `takeInsertedIdentity` the inserted identity
/// value becomes the session's last identity.
fn collect_inserted_final_row(ctx: &mut Ctx, table_id: i32, row: &[Option<Value>]) {
    if ctx.db.mode.take_inserted_identity {
        if let Some(i) = ctx.db.table(table_id).columns.iter().position(|c| c.sequence.is_some()) {
            let v = row.get(i).cloned().flatten().unwrap_or(Value::Null);
            ctx.db.last_identity.insert(ctx.session_id, v);
        }
    }
    query::collect_delta_row(DeltaOption::Final, row);
}

/// `SetClauseList.SetAction.updateArray`: `old` with the element at the 1-based `indexes` replaced by `new`.
fn update_array(old: Option<&Value>, new: Value, indexes: &[i64]) -> R<Value> {
    let max = crate::value::type_info::MAX_ARRAY_CARDINALITY;
    let index = indexes[0];
    // (index 0 is H2's ArrayIndexOutOfBoundsException, an internal error)
    if index < 1 || index > max {
        return Err(DbException::get(message::ARRAY_ELEMENT_ERROR_2, &[&index.to_string(), &format!("1..{max}")]));
    }
    // an absent old value (an element past the end) starts a new array
    let mut values = match old {
        None => Vec::new(),
        Some(Value::Null) => return Err(DbException::get(message::NULL_VALUE_IN_ARRAY_TARGET, &[])),
        Some(Value::Array(list)) => list.clone(),
        Some(other) => {
            return Err(DbException::get(message::ARRAY_ELEMENT_ERROR_2, &[&ops::get_trace_sql(other), "ARRAY"]));
        }
    };
    let at = (index as usize).saturating_sub(1);
    let existing = at < values.len();
    if !existing {
        values.resize(index as usize, Value::Null);
    }
    values[at] = if indexes.len() == 1 {
        new
    } else {
        update_array(if existing { Some(&values[at]) } else { None }, new, &indexes[1..])?
    };
    Ok(Value::Array(values))
}

/// `SetClauseList.prepareUpdate` for one row: the new values (`Table.convertUpdateRow` applied).
fn updated_row(ctx: &mut Ctx, table_id: i32, actions: &[Option<Ex>], old: &SearchRow) -> R<Vec<Option<Value>>> {
    let mut new: Vec<Option<Value>> = Vec::with_capacity(actions.len());
    // SetMultiple: the values of each row assignment, evaluated at its first column
    let mut rows: std::collections::HashMap<usize, Vec<Value>> = std::collections::HashMap::new();
    for (i, a) in actions.iter().enumerate() {
        let col = &ctx.db.table(table_id).columns[i];
        let (default_on_null, generated_always) = (col.default_on_null, col.generated_always);
        let identity = col.sequence.is_some();
        let generated = col.is_generated();
        new.push(match a {
            // SetClauseList.prepareUpdate: a generated column is computed again
            None if generated => None,
            None => Some(value_at(old, i)),
            Some(Ex::Default) => {
                if identity {
                    Some(value_at(old, i))
                } else {
                    None
                }
            }
            Some(e) => {
                let (e, array_indexes) = match e {
                    Ex::ArraySet(_, idx, v) => (&**v, Some(idx)),
                    e => (e, None),
                };
                let v = match e {
                    Ex::RowAssign { set, position, columns, row } => {
                        if let Some(r) = row {
                            let value = query::eval(ctx, r)?;
                            if value.is_null() {
                                return Err(DbException::get(
                                    message::DATA_CONVERSION_ERROR_1,
                                    &["NULL to assigned row value"],
                                ));
                            }
                            let list = match value {
                                Value::Row(l) => l,
                                other => vec![other],
                            };
                            if list.len() != columns.len() {
                                return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
                            }
                            rows.insert(*set, list);
                        }
                        rows.get(set).and_then(|l| l.get(*position)).cloned().unwrap_or(Value::Null)
                    }
                    _ => query::eval(ctx, e)?,
                };
                let v = match array_indexes {
                    Some(idx) => {
                        let mut indexes = Vec::with_capacity(idx.len());
                        for x in idx {
                            let i = query::eval(ctx, x)?;
                            indexes.push(ops::get_long(&ops::convert_to(&i, &TypeInfo::INTEGER, Conversion::Convert, None)?)?);
                        }
                        update_array(Some(&value_at(old, i)), v, &indexes)?
                    }
                    None => v,
                };
                if v.is_null() && default_on_null {
                    None
                } else if generated_always {
                    let t = ctx.db.table(table_id);
                    return Err(DbException::get(
                        message::GENERATED_COLUMN_CANNOT_BE_ASSIGNED_1,
                        &[&format!("{}.{}", trace_table_sql(t), query::quote_if_required(&t.columns[i].name))],
                    ));
                } else {
                    Some(v)
                }
            }
        });
    }
    // Table.convertUpdateRow
    for (i, v) in new.iter_mut().enumerate() {
        if ctx.db.table(table_id).columns[i].is_generated() {
            continue;
        }
        *v = Some(validate_convert(ctx, table_id, i, v.take())?);
    }
    convert_generated(ctx, table_id, &mut new)?;
    // SetClauseList: ON UPDATE expressions of the columns not assigned, when the row changes
    let on_update: Vec<usize> = (0..actions.len())
        .filter(|&i| actions[i].is_none() && ctx.db.table(table_id).columns[i].on_update_expression.is_some())
        .collect();
    if !on_update.is_empty() && (0..new.len()).any(|i| new[i].as_ref() != Some(&value_at(old, i))) {
        for i in on_update {
            let e = ctx.db.table(table_id).columns[i].on_update_expression.clone().expect("on update");
            let v = eval_column_expression(ctx, table_id, i, true, &e)?;
            new[i] = Some(validate_convert(ctx, table_id, i, Some(v))?);
        }
        for i in 0..new.len() {
            if ctx.db.table(table_id).columns[i].is_generated() {
                new[i] = None;
            }
        }
        convert_generated(ctx, table_id, &mut new)?;
    }
    Ok(new)
}

/// `fireBeforeRow` of each pair (the BEFORE row triggers and check constraints), `Table.updateRows` (remove the old
/// rows, then add the new ones) and `fireAfterRow`: the new rows as the BEFORE triggers left them, also those an
/// INSTEAD OF trigger handled (not written).
fn update_rows(
    ctx: &mut Ctx,
    table_id: i32,
    pairs: &[(SearchRow, Vec<Option<Value>>)],
) -> R<Vec<Vec<Option<Value>>>> {
    let target = trigger_target(ctx.db, table_id);
    let mut finals = Vec::with_capacity(pairs.len());
    let mut kept: Vec<(SearchRow, Vec<Option<Value>>)> = Vec::with_capacity(pairs.len());
    for (old, new) in pairs {
        let mut new = new.clone();
        let done = fire_row(ctx, target, Some(&old.values), Some(&mut new), true)?;
        finals.push(new.clone());
        if !done {
            check_constraints_before(ctx, table_id, &SearchRow { key: old.key, values: new.clone() })?;
            kept.push((old.clone(), new));
        }
    }
    let pairs = &kept[..];
    if let (TriggerTarget::View(_), false) = (target, pairs.is_empty()) {
        return Err(view_not_writable("removeRow"));
    }
    let savepoint = ctx.db.store.set_savepoint(ctx.tx).map_err(crate::engine::database::store_error)?;
    let r = (|| -> R<Vec<SearchRow>> {
        for (old, _) in pairs {
            ctx.db.remove_row(ctx.tx, table_id, old)?;
        }
        let mut added = Vec::new();
        for (old, new) in pairs {
            let row = SearchRow { key: old.key, values: new.clone() };
            let key = ctx.db.add_row(ctx.tx, table_id, row.clone())?;
            added.push(SearchRow { key, values: row.values });
        }
        Ok(added)
    })();
    let added = match r {
        Ok(a) => a,
        Err(e) => {
            if e.error_code == message::CONCURRENT_UPDATE_1 || e.error_code == message::ROW_NOT_FOUND_WHEN_DELETING_1 {
                ctx.db.store.rollback_to_savepoint(ctx.tx, savepoint).map_err(crate::engine::database::store_error)?;
            }
            return Err(e);
        }
    };
    for ((old, _), new) in pairs.iter().zip(&added) {
        fire_row(ctx, target, Some(&old.values), Some(&mut new.values.clone()), false)?;
        fire_constraints(ctx, table_id, Some(old), Some(new))?;
    }
    Ok(finals)
}

/// `Delete.update()`.
fn run_delete(db: &mut Database, s: &mut SessionState, p: &PreparedDelete, params: &[Value]) -> R<i64> {
    let table_id = target_id(&p.filters[0]);
    let mut ctx = query::new_ctx(db, s, &p.filters, params)?;
    let target = trigger_target(ctx.db, table_id);
    fire_statement(&mut ctx, target, trigger_type::DELETE, true)?;
    ctx.db.lock_table(ctx.session_id, table_id)?;
    let limit = fetch_limit(&mut ctx, &p.fetch)?;
    let mut rows: Vec<SearchRow> = Vec::new();
    query::for_each_row(&mut ctx, &p.filters, p.condition.as_ref(), &mut |ctx| {
        if limit >= 0 && rows.len() as i64 >= limit {
            return Ok(false);
        }
        let row = ctx.rows[0].clone().unwrap();
        // table.lockRow(session, row, -1): a row deleted meanwhile is skipped, one changed meanwhile is read again
        let Some(locked) = ctx.db.lock_row_latest(ctx.tx, table_id, &row, -1)? else { return Ok(true) };
        if locked != row {
            ctx.rows[0] = Some(locked.clone());
            if let Some(c) = p.condition.as_ref() {
                if query::bool_of(&query::eval(ctx, c)?)? != Some(true) {
                    return Ok(true);
                }
            }
        }
        rows.push(locked);
        Ok(true)
    })?;
    let count = rows.len() as i64;
    let mut kept = Vec::with_capacity(rows.len());
    for r in rows {
        query::collect_delta_row(DeltaOption::Old, &r.values);
        if !fire_row(&mut ctx, target, Some(&r.values), None, true)? {
            kept.push(r);
        }
    }
    if let (TriggerTarget::View(_), false) = (target, kept.is_empty()) {
        return Err(view_not_writable("removeRow"));
    }
    for r in &kept {
        ctx.db.remove_row(ctx.tx, table_id, r)?;
    }
    for r in &kept {
        fire_row(&mut ctx, target, Some(&r.values), None, false)?;
        fire_constraints(&mut ctx, table_id, Some(r), None)?;
    }
    fire_statement(&mut ctx, target, trigger_type::DELETE, false)?;
    Ok(count)
}

/// `Column.updateSequenceIfRequired(session, value)`.
fn update_sequence_if_required(db: &mut Database, tx: crate::mvstore::tx::Tx, seq: i32, value: i64) -> R<()> {
    let sq = &db.sequences[&seq];
    if sq.cycle == crate::schema::sequence::Cycle::Exhausted {
        return Ok(());
    }
    let (current, inc) = (sq.current_value(), sq.increment);
    if (inc > 0 && value <= current) || (inc <= 0 && value >= current) {
        return Ok(());
    }
    match db.sequences.get_mut(&seq).expect("sequence").modify(Some(value.wrapping_add(inc)), None, None, None, None, None, None) {
        Ok(()) => {}
        Err(e) if e.error_code == message::SEQUENCE_ATTRIBUTES_INVALID_7 => return Ok(()),
        Err(e) => return Err(e),
    }
    db.flush_sequence_for(seq, tx)
}

/// A check constraint's expression resolved against its table (the constraint's `TableFilter`).
pub fn resolve_check(db: &Database, s: &SessionState, k: &crate::schema::Constraint) -> R<(Vec<query::Filter>, Ex)> {
    let ConstraintKind::Check { expression } = &k.kind else { return Err(DbException::internal("not a check")) };
    let t = db.table(k.table_id);
    let filters = vec![query::Filter {
        table_id: Some(t.id),
        alias: t.name.clone(),
        schema: t.schema.clone(),
        ..query::Filter::dual()
    }];
    let ex = Scope { db, filters: &filters, aggregates: None, session: Some(s) }.resolve(expression)?;
    Ok((filters, ex))
}

/// The check expression's value on a row: `Some(false)` violates it, TRUE and NULL pass.
pub fn check_value(
    db: &mut Database,
    s: &mut SessionState,
    k: &crate::schema::Constraint,
    row: &SearchRow,
) -> R<Option<bool>> {
    let (filters, ex) = resolve_check(db, s, k)?;
    let mut ctx = query::new_ctx(db, s, &filters, &[])?;
    ctx.rows[0] = Some(row.clone());
    query::bool_of(&query::eval(&mut ctx, &ex)?)
}

/// `ConstraintCheck.checkRow` for every check constraint of the table (`isBefore()`: before the row is added).
fn check_constraints_before(ctx: &mut Ctx, table_id: i32, row: &SearchRow) -> R<()> {
    let checks: Vec<i32> = ctx
        .db
        .table(table_id)
        .constraints
        .iter()
        .copied()
        .filter(|c| matches!(ctx.db.constraints.get(c).map(|x| &x.kind), Some(ConstraintKind::Check { .. })))
        .collect();
    for cid in checks {
        let k = ctx.db.constraints[&cid].clone();
        let ConstraintKind::Check { expression } = &k.kind else { continue };
        let short = format!("{}: ", k.name);
        let meta_id = ctx.db.modification_meta_id();
        let prepared = ctx.prepared_checks.checks.iter().find(|(c, _)| *c == cid).map(|(_, e)| e.clone());
        let ex = match (prepared, ctx.db.check_exprs.get(&cid)) {
            (Some(ex), _) => ex,
            (None, Some((at, ex))) if *at == meta_id => ex.clone(),
            _ => {
                let t = ctx.db.table(table_id);
                let filters = vec![query::Filter {
                    table_id: Some(t.id),
                    alias: t.name.clone(),
                    schema: t.schema.clone(),
                    ..query::Filter::dual()
                }];
                Scope { db: ctx.db, filters: &filters, aggregates: None, session: None }.resolve(expression)?
            }
        };
        let saved_rows = std::mem::replace(&mut ctx.rows, vec![Some(row.clone())]);
        let saved_tables = std::mem::replace(&mut ctx.tables, vec![Some(table_id)]);
        let v = query::eval(ctx, &ex);
        ctx.rows = saved_rows;
        ctx.tables = saved_tables;
        let v = match v.and_then(|v| query::bool_of(&v)) {
            Ok(v) => v,
            Err(_) => return Err(DbException::get(message::CHECK_CONSTRAINT_INVALID, &[&short])),
        };
        if v == Some(false) {
            return Err(DbException::get(message::CHECK_CONSTRAINT_VIOLATED_1, &[&short]));
        }
    }
    Ok(())
}

/// The table's check constraints resolved for a statement (`ConstraintCheck.expr` with the session), and the
/// DEFAULT and ON UPDATE expressions of its columns that read a query (they need the session to be prepared).
fn prepare_checks(db: &Database, s: &SessionState, table_id: i32) -> R<query::PreparedRowExprs> {
    let mut out = query::PreparedRowExprs::default();
    for cid in &db.table(table_id).constraints {
        if let Some(k) = db.constraints.get(cid) {
            if matches!(k.kind, ConstraintKind::Check { .. }) {
                out.checks.push((*cid, resolve_check(db, s, k)?.1));
            }
        }
    }
    for (i, col) in db.table(table_id).columns.iter().enumerate() {
        if col.is_generated() {
            continue;
        }
        let default = super::domain::effective_default(db, col);
        for (on_update, e) in [(false, default.as_ref()), (true, col.on_update_expression.as_ref())] {
            let Some(e) = e.filter(|e| reads_query(e)) else { continue };
            let ex = Scope { db, filters: &[], aggregates: None, session: Some(s) }.resolve(e)?;
            out.defaults.push((table_id, i, on_update, ex));
        }
    }
    Ok(out)
}

/// Whether an expression has a subquery (outside one, as `Expression.walk_mut` visits).
fn reads_query(e: &Expression) -> bool {
    let mut found = false;
    e.clone().walk_mut(&mut |x| {
        found |= matches!(
            x,
            Expression::Subquery(_) | Expression::Exists(_) | Expression::ArrayQuery(_) | Expression::InQuery { .. }
        );
    });
    found
}

/// A column's DEFAULT (`on_update` false) or ON UPDATE expression evaluated for a row: the statement's prepared
/// expression when it reads a query, else `e` resolved without a session.
fn eval_column_expression(ctx: &mut Ctx, table_id: i32, column: usize, on_update: bool, e: &Expression) -> R<Value> {
    let key = (table_id, column, on_update);
    if let Some(i) = ctx.prepared_checks.defaults.iter().position(|(t, c, u, _)| (*t, *c, *u) == key) {
        // taken out (not cloned) so the subquery keeps its address, which keys its per-statement result
        let prepared = std::mem::take(&mut ctx.prepared_checks.defaults);
        let v = query::eval(ctx, &prepared[i].3);
        ctx.prepared_checks.defaults = prepared;
        return v;
    }
    let ex = Scope { db: ctx.db, filters: &[], aggregates: None, session: None }.resolve(e)?;
    query::eval(ctx, &ex)
}

/// `Merge` after preparation.
#[derive(Clone, Debug)]
pub struct PreparedMerge {
    pub table_id: i32,
    pub columns: Vec<usize>,
    pub keys: Vec<usize>,
    pub rows: Vec<Vec<Ex>>,
    pub row_sql: Vec<String>,
    pub query: Option<Box<PreparedSelect>>,
    /// The `UPDATE ... SET col = ? ... WHERE key = ? ...` the merge tries first (none: a REPLACE whose columns
    /// miss a key column degenerates to an INSERT).
    pub update: Option<Box<PreparedUpdate>>,
    /// `REPLACE INTO`.
    pub replace: bool,
    pub checks: query::PreparedRowExprs,
}

/// `Merge.doPrepare()`.
pub fn prepare_merge(db: &mut Database, s: &mut SessionState, m: &ast::Merge) -> R<PreparedMerge> {
    let f = query::table_filter_unchecked(db, s, &m.table, None)?;
    // Merge.update: INSERT and UPDATE rights
    check_dml_right(db, s, &f, right::INSERT)?;
    check_dml_right(db, s, &f, right::UPDATE)?;
    set_view_target(db, &f);
    let table_id = target_id(&f);
    let names = |list: &Vec<ast::ColumnName>| -> R<Vec<usize>> {
        let mut out = Vec::new();
        for c in list {
            let idx = column_of(db, &f, c)?;
            if out.contains(&idx) {
                return Err(DbException::get(message::DUPLICATE_COLUMN_NAME_1, &[&db.table(table_id).columns[idx].name]));
            }
            out.push(idx);
        }
        Ok(out)
    };
    let columns: Vec<usize> = match &m.columns {
        Some(list) => names(list)?,
        None if m.rows.first().is_some_and(|r| r.is_empty()) => Vec::new(),
        None => (0..db.table(table_id).columns.len()).collect(),
    };
    let mut rows = Vec::new();
    let mut row_sql = Vec::new();
    for r in &m.rows {
        if r.len() != columns.len() {
            return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
        }
        let mut scope = Scope { db, filters: &[], aggregates: None, session: Some(&*s) };
        rows.push(r.iter().map(|e| scope.resolve(e)).collect::<R<Vec<_>>>()?);
        row_sql.push(r.iter().map(crate::expression::sql::unenclosed).collect::<Vec<_>>().join(", "));
    }
    let query = match &m.query {
        Some(q) => {
            let p = query::prepare_query(db, s, q)?;
            if p.visible != columns.len() {
                return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
            }
            Some(Box::new(p))
        }
        None => None,
    };
    let keys = match &m.keys {
        Some(list) => names(list)?,
        None => {
            let Some(pk) = db.find_primary_key(table_id) else {
                return Err(DbException::get(message::CONSTRAINT_NOT_FOUND_1, &["PRIMARY KEY"]));
            };
            db.indexes[&pk].columns.iter().map(|c| c.column_id).collect()
        }
    };
    // the UPDATE statement: every column that is not generated, then the keys, as parameters
    let t = db.table(table_id);
    let column_name = |i: usize| ast::ColumnName { schema: None, table_alias: None, column: Some(t.columns[i].name.clone()) };
    let mut set = Vec::new();
    let mut n = 0;
    for &c in &columns {
        if !t.columns[c].generated_always {
            set.push(ast::SetClause { columns: vec![column_name(c)], indexes: vec![None], multiple: false, value: crate::expression::Expression::Parameter(n) });
            n += 1;
        }
    }
    if set.is_empty() {
        return Err(message::syntax_error_expected("", 0, "Valid MERGE INTO statement with at least one updatable column"));
    }
    let mut condition: Option<crate::expression::Expression> = None;
    for &k in &keys {
        let cmp = crate::expression::Expression::Comparison {
            compare_type: crate::expression::CompareType::Equal,
            left: Box::new(crate::expression::Expression::Column(crate::expression::ExpressionColumn {
                schema: None,
                table: None,
                column: Some(t.columns[k].name.clone()),
                quoted: true,
            })),
            right: Box::new(crate::expression::Expression::Parameter(n)),
            when_operand: false,
        };
        n += 1;
        condition = Some(match condition {
            None => cmp,
            Some(c) => crate::expression::Expression::AndOr { and: true, operands: vec![c, cmp] },
        });
    }
    let u = ast::Update { table: m.table.clone(), alias: None, set, condition, fetch: None };
    // REPLACE: without every key column there is nothing to update by
    let update = if m.replace && !keys.iter().all(|k| columns.contains(k)) {
        None
    } else {
        // Merge.prepare prepares its UPDATE as a command of its own, with its own parameters: the statement's
        // parameters stay unbound
        Some(Box::new(query::with_parameter_types(|| prepare_update(db, s, &u)).0?))
    };
    let checks = prepare_checks(db, s, table_id)?;
    Ok(PreparedMerge { table_id, columns, keys, rows, row_sql, query, update, replace: m.replace, checks })
}

/// `Merge.update()`.
fn run_merge(db: &mut Database, s: &mut SessionState, c: &CommandContainer, p: &PreparedMerge, params: &[Value]) -> R<i64> {
    let n = db.table(p.table_id).columns.len();
    let mut count = 0i64;
    let (target, mask) = (trigger_target(db, p.table_id), trigger_type::UPDATE | trigger_type::INSERT);
    fire_statement(&mut query::new_ctx(db, s, &[], params)?, target, mask, true)?;
    if p.query.is_none() {
        for (x, exprs) in p.rows.iter().enumerate() {
            let mut row: Vec<Option<Value>> = vec![None; n];
            let mut defaults = vec![false; exprs.len()];
            {
                let mut ctx = query::new_ctx(db, s, &[], params)?;
                ctx.row_number = x as i64 + 1;
                ctx.rownum = x as i64 + 1;
                for (i, e) in exprs.iter().enumerate() {
                    if matches!(e, Ex::Default) {
                        defaults[i] = true;
                        continue;
                    }
                    match query::eval(&mut ctx, e) {
                        Ok(v) => row[p.columns[i]] = Some(v),
                        Err(err) => return Err(set_row(err, &c.sql, x, &p.row_sql[x])),
                    }
                }
            }
            count += merge_row(db, s, p, row, Some(&defaults), params)?;
        }
    } else {
        let q = p.query.as_ref().unwrap();
        let result = query::run_select(db, s, q, params)?;
        db.lock_table(s.id, p.table_id)?;
        for r in result.rows {
            let mut row: Vec<Option<Value>> = vec![None; n];
            for (j, v) in r.into_iter().enumerate() {
                row[p.columns[j]] = Some(v);
            }
            count += merge_row(db, s, p, row, None, params)?;
        }
    }
    fire_statement(&mut query::new_ctx(db, s, &[], params)?, target, mask, false)?;
    Ok(count)
}

/// `Merge.merge(row, expressions, ...)`: the UPDATE by the keys, else an INSERT.
fn merge_row(
    db: &mut Database,
    s: &mut SessionState,
    p: &PreparedMerge,
    mut row: Vec<Option<Value>>,
    defaults: Option<&[bool]>,
    params: &[Value],
) -> R<i64> {
    let table_id = p.table_id;
    let mut uparams = Vec::new();
    if p.update.is_some() {
        let mut ctx = query::new_ctx(db, s, &[], params)?;
        ctx.prepared_checks.defaults = p.checks.defaults.clone();
        for (i, &c) in p.columns.iter().enumerate() {
            let col = ctx.db.table(table_id).columns[c].clone();
            if col.generated_always {
                if defaults.is_none_or(|d| !d[i]) {
                    let t = ctx.db.table(table_id);
                    return Err(DbException::get(
                        message::GENERATED_COLUMN_CANNOT_BE_ASSIGNED_1,
                        &[&format!("{}.{}", trace_table_sql(t), query::quote_if_required(&col.name))],
                    ));
                }
            } else {
                let v = match &row[c] {
                    Some(v) => v.clone(),
                    None => match super::domain::effective_default(ctx.db, &col) {
                        Some(e) => eval_column_expression(&mut ctx, table_id, c, false, &e)?,
                        None => Value::Null,
                    },
                };
                uparams.push(v);
            }
        }
        for &k in &p.keys {
            let col = ctx.db.table(table_id).columns[k].clone();
            let Some(v) = &row[k] else {
                return Err(DbException::get(message::COLUMN_CONTAINS_NULL_VALUES_1, &[&query::quote_if_required(&col.name)]));
            };
            let rt = ops::type_of(v);
            let numeric_with_boolean = ctx.db.mode.numeric_with_boolean_comparison
                && ((col.type_info.value_type == crate::value::type_info::vt::BOOLEAN && ops::is_numeric_type(rt.value_type))
                    || (ops::is_numeric_type(col.type_info.value_type) && rt.value_type == crate::value::type_info::vt::BOOLEAN));
            if !numeric_with_boolean {
                ops::check_comparable(&col.type_info, &rt)?;
            }
            uparams.push(ops::convert_to(v, &col.type_info, Conversion::Assign, Some(&col.name))?);
        }
    }
    let updated = match &p.update {
        Some(u) => run_update(db, s, u, &uparams)?,
        None => 0,
    };
    if updated == 0 {
        let mut ctx = query::new_ctx(db, s, &[], params)?;
        ctx.prepared_checks = p.checks.clone();
        convert_insert_row(&mut ctx, table_id, &mut row, None)?;
        query::collect_delta_row(DeltaOption::New, &row);
        let row = add_row(&mut ctx, table_id, row)?;
        collect_inserted_final_row(&mut ctx, table_id, &row);
        return Ok(1);
    }
    if updated == 1 {
        return Ok(if p.replace { 2 } else { 1 });
    }
    Err(DbException::get(message::DUPLICATE_KEY_1, &[&trace_table_sql(db.table(table_id))]))
}

/// A `MergeUsing.When` after preparation.
#[derive(Clone, Debug)]
pub struct PreparedWhen {
    pub matched: bool,
    pub and_condition: Option<Ex>,
    pub action: PreparedMergeAction,
}

#[derive(Clone, Debug)]
pub enum PreparedMergeAction {
    /// Per target column: `None` keeps the old value.
    Update(Vec<Option<Ex>>),
    Delete,
    Insert { columns: Vec<usize>, overriding_system: Option<bool>, values: Vec<Ex> },
}

/// `MergeUsing` after preparation: the source, then the target joined to it (outer) on the ON condition.
#[derive(Clone, Debug)]
pub struct PreparedMergeUsing {
    pub filters: Vec<Filter>,
    pub whens: Vec<PreparedWhen>,
    pub checks: query::PreparedRowExprs,
}

/// `MergeUsing.doPrepare()`.
pub fn prepare_merge_using(db: &mut Database, s: &mut SessionState, m: &ast::MergeUsing) -> R<PreparedMergeUsing> {
    let mut filters = Vec::new();
    let mut conditions = Vec::new();
    query::add_filters(db, s, &m.source, &mut filters, &mut conditions)?;
    if filters.len() != 1 || !conditions.is_empty() {
        return Err(DbException::unsupported("MERGE sources with joins"));
    }
    let mut target = query::table_filter(db, s, &m.target, m.alias.as_ref())?;
    // MergeUsing.update: the WHEN clauses need DELETE, UPDATE and INSERT on the target
    for w in &m.whens {
        let mask = match &w.action {
            ast::MergeAction::Update(_) => right::UPDATE,
            ast::MergeAction::Delete => right::DELETE,
            ast::MergeAction::Insert { .. } => right::INSERT,
        };
        check_dml_right(db, s, &target, mask)?;
    }
    set_view_target(db, &target);
    let table_id = target_id(&target);
    target.outer = true;
    filters.push(target);
    let on = Scope { db, filters: &filters, aggregates: None, session: Some(&*s) }.resolve(&m.on)?;
    filters[1].join_condition = query::optimize_condition(on).or(Some(Ex::Const(Value::Boolean(true))));
    let mut whens: Vec<PreparedWhen> = Vec::new();
    let (mut final_matched, mut final_not_matched) = (false, false);
    for w in &m.whens {
        let and_condition = match &w.and_condition {
            None => None,
            Some(c) => {
                let ex = Scope { db, filters: &filters, aggregates: None, session: Some(&*s) }.resolve(c)?;
                match &ex {
                    Ex::Const(v) | Ex::Typed(v, _) => {
                        if query::bool_of(v)? == Some(true) {
                            None
                        } else {
                            // When.prepare: a condition that is never true drops the clause
                            if let ast::MergeAction::Update(set) = &w.action {
                                merge_update_actions(db, s, &filters, set)?;
                            }
                            continue;
                        }
                    }
                    _ => Some(ex),
                }
            }
        };
        let action = match &w.action {
            ast::MergeAction::Update(set) => PreparedMergeAction::Update(merge_update_actions(db, s, &filters, set)?),
            ast::MergeAction::Delete => PreparedMergeAction::Delete,
            ast::MergeAction::Insert { columns, overriding_system, values } => {
                let t = db.table(table_id);
                let columns: Vec<usize> = match columns {
                    Some(list) => {
                        let mut out = Vec::new();
                        for c in list {
                            let idx = column_of(db, &filters[1], c)?;
                            if out.contains(&idx) {
                                return Err(DbException::get(message::DUPLICATE_COLUMN_NAME_1, &[&t.columns[idx].name]));
                            }
                            out.push(idx);
                        }
                        out
                    }
                    None => visible_columns(&t.columns),
                };
                if values.len() != columns.len() {
                    return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
                }
                // WhenNotMatched.prepare: the values see the source only
                let mut scope = Scope { db, filters: &filters[..1], aggregates: None, session: Some(&*s) };
                let values = values.iter().map(|e| scope.resolve(e)).collect::<R<Vec<_>>>()?;
                for (e, &c) in values.iter().zip(&columns) {
                    if let Ex::Param(p) = e {
                        query::bind_parameter(*p, &t.columns[c].type_info);
                    }
                }
                PreparedMergeAction::Insert { columns, overriding_system: *overriding_system, values }
            }
        };
        // a clause after an unconditional one of its kind is never reached
        let final_seen = if w.matched { &mut final_matched } else { &mut final_not_matched };
        if *final_seen {
            continue;
        }
        if and_condition.is_none() {
            *final_seen = true;
        }
        whens.push(PreparedWhen { matched: w.matched, and_condition, action });
    }
    let mut p = PreparedSelect {
        filters,
        order: Vec::new(),
        expressions: Vec::new(),
        columns: Vec::new(),
        visible: 0,
        condition: None,
        distinct: false,
        aggregates: Vec::new(),
        group_query: false,
        group_by: Vec::new(),
        having: None,
        sort: Vec::new(),
        offset: None,
        fetch: None,
        for_update: false,
        for_update_timeout: -1,
        qualify: None,
        plan: query::PlanInfo::default(),
    };
    query::plan_dml(db, &mut p);
    let checks = prepare_checks(db, s, table_id)?;
    Ok(PreparedMergeUsing { filters: p.filters, whens, checks })
}

/// `SetClauseList.mapAndOptimize(session, targetTableFilter, sourceTableFilter)`.
fn merge_update_actions(db: &Database, s: &SessionState, filters: &[Filter], set: &[ast::SetClause]) -> R<Vec<Option<Ex>>> {
    update_actions(db, s, filters, 1, set)
}

/// `SetClauseList.addSingle` / `addMultiple` + `mapAndOptimize`: one action per column of the target table
/// (`filters[target]`). `(A, B) = (1, 2)` and `(A) = ROW(1)` are single assignments; `(A, B) = <row>` assigns
/// the fields of one row value (`SetMultiple`).
fn update_actions(
    db: &Database,
    s: &SessionState,
    filters: &[Filter],
    target: usize,
    set: &[ast::SetClause],
) -> R<Vec<Option<Ex>>> {
    let table_id = target_id(&filters[target]);
    let mut actions: Vec<Option<Ex>> = vec![None; db.table(table_id).columns.len()];
    let resolve = |e: &Expression| Scope { db, filters, aggregates: None, session: Some(s) }.resolve(e);
    let add = |actions: &mut Vec<Option<Ex>>, column: &ast::ColumnName, action: Ex| -> R<usize> {
        let idx = column_of(db, &filters[target], column)?;
        if actions[idx].is_some() {
            return Err(DbException::get(
                message::DUPLICATE_COLUMN_NAME_1,
                &[&quoted_name(&db.table(table_id).columns[idx].name)],
            ));
        }
        // SetClauseList.addSingle: a parameter assigned to a column takes its type (Parameter.setColumn)
        if let Ex::Param(p) = &action {
            query::bind_parameter(*p, &db.table(table_id).columns[idx].type_info);
        }
        actions[idx] = Some(action);
        Ok(idx)
    };
    // the array element assignments, wrapped around the column's action once every action is in
    let mut element_sets: Vec<(usize, Vec<Ex>)> = Vec::new();
    for (n, sc) in set.iter().enumerate() {
        if !sc.multiple {
            let idx = add(&mut actions, &sc.columns[0], resolve(&sc.value)?)?;
            if let Some(ix) = sc.indexes.first().and_then(|x| x.as_ref()) {
                element_sets.push((idx, ix.iter().map(|e| resolve(e)).collect::<R<Vec<_>>>()?));
            }
            continue;
        }
        if let Expression::List { items, array: false } = &sc.value {
            if items.len() != sc.columns.len() {
                return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
            }
            for (c, e) in sc.columns.iter().zip(items) {
                let idx = add(&mut actions, c, resolve(e)?)?;
                let k = sc.columns.iter().position(|x| std::ptr::eq(x, c)).unwrap_or(0);
                if let Some(ix) = sc.indexes.get(k).and_then(|x| x.as_ref()) {
                    element_sets.push((idx, ix.iter().map(|e| resolve(e)).collect::<R<Vec<_>>>()?));
                }
            }
            continue;
        }
        if sc.columns.len() == 1 {
            // row value special case
            let idx = add(&mut actions, &sc.columns[0], resolve(&sc.value)?)?;
            if let Some(ix) = sc.indexes.first().and_then(|x| x.as_ref()) {
                element_sets.push((idx, ix.iter().map(|e| resolve(e)).collect::<R<Vec<_>>>()?));
            }
            continue;
        }
        let mut columns = Vec::with_capacity(sc.columns.len());
        for (position, c) in sc.columns.iter().enumerate() {
            columns.push(add(&mut actions, c, Ex::RowAssign { set: n, position, columns: Vec::new(), row: None })?);
            if let Some(ix) = sc.indexes.get(position).and_then(|x| x.as_ref()) {
                element_sets
                    .push((*columns.last().expect("column"), ix.iter().map(|e| resolve(e)).collect::<R<Vec<_>>>()?));
            }
        }
        let first = *columns.iter().min().expect("columns");
        let row = resolve(&sc.value)?;
        for &c in &columns {
            if let Some(Ex::RowAssign { columns: cs, row: r, .. }) = &mut actions[c] {
                *cs = columns.clone();
                if c == first {
                    *r = Some(Box::new(row.clone()));
                }
            }
        }
    }
    for (c, idx) in element_sets {
        let inner = actions[c].take().expect("action");
        let old = Ex::Col { filter: target, column: c, qual: query::Qual::default() };
        actions[c] = Some(Ex::ArraySet(Box::new(old), idx, Box::new(inner)));
    }
    Ok(actions)
}

/// `MergeUsing.update()`.
fn run_merge_using(db: &mut Database, s: &mut SessionState, p: &PreparedMergeUsing, params: &[Value]) -> R<i64> {
    let table_id = target_id(&p.filters[1]);
    let mut ctx = query::new_ctx(db, s, &p.filters, params)?;
    ctx.prepared_checks = p.checks.clone();
    // evaluateTriggerMasks()
    let mask = p.whens.iter().fold(0, |m, w| {
        m | match w.action {
            PreparedMergeAction::Update(_) => trigger_type::UPDATE,
            PreparedMergeAction::Delete => trigger_type::DELETE,
            PreparedMergeAction::Insert { .. } => trigger_type::INSERT,
        }
    });
    let trigger_target = trigger_target(ctx.db, table_id);
    // hasRowId: a view has no _ROWID_ to check twice
    let has_row_id = !ctx.db.is_view(table_id);
    fire_statement(&mut ctx, trigger_target, mask, true)?;
    ctx.db.lock_table(ctx.session_id, table_id)?;
    let mut pairs: Vec<(Option<SearchRow>, Option<SearchRow>)> = Vec::new();
    query::for_each_row(&mut ctx, &p.filters, None, &mut |ctx| {
        pairs.push((ctx.rows[0].clone(), ctx.rows[1].clone()));
        Ok(true)
    })?;
    let mut remembered = std::collections::HashSet::new();
    let mut count = 0i64;
    for (x, (source, target)) in pairs.into_iter().enumerate() {
        ctx.row_number = x as i64 + 1;
        if let (Some(t), true) = (&target, has_row_id) {
            if !remembered.insert(t.key) {
                return Err(DbException::get(
                    message::DUPLICATE_KEY_1,
                    &[&format!(
                        "Merge using ON column expression, duplicate _ROWID_ target record already processed:_ROWID_={}:in:{}",
                        t.key,
                        ctx.db.table(table_id).sql()
                    )],
                ));
            }
        }
        if let (Some(t), true) = (&target, has_row_id) {
            // table.lockRow(session, targetRow, -1): a row deleted meanwhile is skipped
            if !ctx.db.lock_row(ctx.tx, table_id, t.key, -1)? {
                continue;
            }
        }
        ctx.rows = vec![source, target.clone()];
        // MergeUsing.merge(nullRow, ...): the first clause of the row's kind whose condition holds
        for w in &p.whens {
            if w.matched != target.is_some() {
                continue;
            }
            if let Some(c) = &w.and_condition {
                if query::bool_of(&query::eval(&mut ctx, c)?)? != Some(true) {
                    continue;
                }
            }
            match &w.action {
                PreparedMergeAction::Update(actions) => {
                    let old = target.clone().unwrap();
                    query::collect_delta_row(DeltaOption::Old, &old.values);
                    let new = updated_row(&mut ctx, table_id, actions, &old)?;
                    query::collect_delta_row(DeltaOption::New, &new);
                    for new in update_rows(&mut ctx, table_id, &[(old, new)])? {
                        query::collect_delta_row(DeltaOption::Final, &new);
                    }
                }
                PreparedMergeAction::Delete => {
                    let old = target.clone().unwrap();
                    query::collect_delta_row(DeltaOption::Old, &old.values);
                    if !fire_row(&mut ctx, trigger_target, Some(&old.values), None, true)? {
                        if !has_row_id {
                            return Err(view_not_writable("removeRow"));
                        }
                        ctx.db.remove_row(ctx.tx, table_id, &old)?;
                        fire_row(&mut ctx, trigger_target, Some(&old.values), None, false)?;
                        fire_constraints(&mut ctx, table_id, Some(&old), None)?;
                    }
                }
                PreparedMergeAction::Insert { columns, overriding_system, values } => {
                    let n = ctx.db.table(table_id).columns.len();
                    let mut row: Vec<Option<Value>> = vec![None; n];
                    for (i, e) in values.iter().enumerate() {
                        if matches!(e, Ex::Default) {
                            continue;
                        }
                        row[columns[i]] = Some(query::eval(&mut ctx, e)?);
                    }
                    convert_insert_row(&mut ctx, table_id, &mut row, *overriding_system)?;
                    query::collect_delta_row(DeltaOption::New, &row);
                    let row = add_row(&mut ctx, table_id, row)?;
                    collect_inserted_final_row(&mut ctx, table_id, &row);
                }
            }
            count += 1;
            break;
        }
    }
    fire_statement(&mut ctx, trigger_target, mask, false)?;
    Ok(count)
}

#[cfg(test)]
mod firing_session_tests {
    use crate::jdbc::JdbcConnection;
    use crate::schema::trigger_object::{Trigger, TriggerConnection, TriggerError, register_trigger_class};
    use crate::value::Value;

    /// Runs one statement in the firing session, as a test trigger's `fire` would.
    struct RunSql(&'static str);

    impl Trigger for RunSql {
        fn fire(
            &mut self,
            conn: &mut dyn TriggerConnection,
            _old: Option<&[Value]>,
            _new: Option<&mut [Value]>,
        ) -> Result<(), TriggerError> {
            conn.update(self.0, &[])?;
            Ok(())
        }
    }

    fn connect(dir: &tempfile::TempDir) -> JdbcConnection {
        JdbcConnection::connect(&format!("jdbc:h2:{}/t", dir.path().display()), "sa", "sa").unwrap()
    }

    /// Checked against tools/h2-2.3.230.jar: DDL commits, which a trigger may not do (90058).
    #[test]
    fn ddl_in_a_trigger_is_refused() {
        register_trigger_class("h2rs.test.CreateTable", || Box::new(RunSql("CREATE TABLE X(A INT)")));
        let dir = tempfile::tempdir().unwrap();
        let conn = connect(&dir);
        let mut st = conn.create_statement();
        st.execute("CREATE TABLE L(ID INT)").unwrap();
        st.execute("CREATE TRIGGER TR BEFORE INSERT ON L FOR EACH ROW CALL 'h2rs.test.CreateTable'").unwrap();
        let e = st.execute("INSERT INTO L VALUES (1)").unwrap_err();
        assert_eq!(e.error_code, crate::message::COMMIT_ROLLBACK_NOT_ALLOWED, "{}", e.message());
        assert!(e.message().starts_with("Commit or rollback is not allowed within a trigger"), "{}", e.message());
    }

    /// The trigger's statements belong to the firing statement's transaction: a rollback undoes them.
    #[test]
    fn trigger_statements_share_the_transaction() {
        register_trigger_class("h2rs.test.LogInsert", || Box::new(RunSql("INSERT INTO LOG VALUES 1")));
        let dir = tempfile::tempdir().unwrap();
        let mut conn = connect(&dir);
        let mut st = conn.create_statement();
        st.execute("CREATE TABLE LOG(ID INT)").unwrap();
        st.execute("CREATE TABLE T(ID INT)").unwrap();
        st.execute("CREATE TRIGGER TR AFTER INSERT ON T FOR EACH ROW CALL 'h2rs.test.LogInsert'").unwrap();
        conn.set_auto_commit(false).unwrap();
        let mut st = conn.create_statement();
        st.execute("INSERT INTO T VALUES (1), (2)").unwrap();
        assert_eq!(st.execute_query("SELECT COUNT(*) FROM LOG").unwrap().get_string(0, 0).as_deref(), Some("2"));
        conn.rollback().unwrap();
        let mut st = conn.create_statement();
        assert_eq!(st.execute_query("SELECT COUNT(*) FROM LOG").unwrap().get_string(0, 0).as_deref(), Some("0"));
    }
}

/// `session.createConnection(false).createStatement().executeQuery(sql)` as a function sees it (`CSVWriteFunction`):
/// the query runs in the calling statement's session and transaction, which it may not commit or roll back.
pub(super) fn connection_query(ctx: &mut Ctx, sql: &str) -> R<crate::result::LocalResult> {
    let mut conn = FiringSession::new(ctx, true);
    let c = conn.prepare(sql, &[])?;
    query::without_delta_collector(|| {
        crate::engine::session::execute_query(conn.db, &mut conn.session, &c, &[])
    })
}
