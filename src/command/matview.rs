//! `org.h2.command.ddl.CreateMaterializedView` / `RefreshMaterializedView` / `DropMaterializedView` and
//! `org.h2.table.MaterializedView`: a name in the table namespace whose rows live in an underlying table
//! `NAME$1`, refilled from the view's query by REFRESH. h2-rs keeps the view as a `Synonym` carrying the query
//! (`query_sql`): queries and DML on the name resolve to the underlying table, as H2's `MaterializedView` answers
//! from it.

use super::ast::{ColumnDef, ConstraintAction, CreateTable, Query, Statement, TableName};
use super::query::{self, quote_if_required};
use crate::engine::database::{Database, ObjectRef, R};
use crate::engine::session::SessionState;
use crate::message::{self, DbException};
use crate::schema::Synonym;

fn schema_of(s: &SessionState, schema: &Option<String>) -> String {
    schema.clone().unwrap_or_else(|| s.current_schema.clone())
}

/// `Prepared.update()` of the materialized view statements; `None` for other statements.
pub fn update(db: &mut Database, s: &mut SessionState, st: &Statement) -> R<Option<i64>> {
    Ok(Some(match st {
        Statement::CreateMaterializedView { schema, name, if_not_exists, or_replace, force, query, select_sql } => {
            let schema = schema_of(s, schema);
            create(db, s, &schema, name, *if_not_exists, *or_replace, *force, query.as_deref(), select_sql)?
        }
        Statement::RefreshMaterializedView { schema, name } => {
            let schema = schema_of(s, schema);
            refresh(db, s, &schema, name)?
        }
        Statement::DropMaterializedView { schema, name, if_exists } => {
            let schema = schema_of(s, schema);
            drop_view(db, s, &schema, name, *if_exists)?
        }
        _ => return Ok(None),
    }))
}

/// The name of the underlying table (`CreateMaterializedView.setViewName`).
fn underlying_name(name: &str) -> String {
    format!("{name}$1")
}

/// `CreateMaterializedView.update(schema)`.
#[allow(clippy::too_many_arguments)]
fn create(
    db: &mut Database,
    s: &mut SessionState,
    schema: &str,
    name: &str,
    if_not_exists: bool,
    or_replace: bool,
    force: bool,
    query: Option<&Query>,
    select_sql: &str,
) -> R<i64> {
    db.schema(schema)?;
    let old = db.find_matview(schema, name);
    if old.is_some() || db.find_table(schema, name).is_some() || db.find_view(schema, name).is_some() {
        if if_not_exists {
            return Ok(0);
        }
        if !or_replace || old.is_none() {
            return Err(DbException::get(message::VIEW_ALREADY_EXISTS_1, &[name]));
        }
    }
    let id = db.object_id();
    let under = underlying_name(name);
    if !force {
        // the underlying table, filled from the query (CreateTable.update with the query); when it exists already
        // (OR REPLACE) H2 answers TABLE_OR_VIEW_ALREADY_EXISTS_1 for it
        let settings = super::parser_settings(db, s);
        let c = CreateTable {
            schema: Some(schema.to_string()),
            table_name: under.clone(),
            if_not_exists: false,
            temporary: false,
            global_temporary: false,
            on_commit_drop: false,
            on_commit_truncate: false,
            transactional: false,
            persist_indexes: settings.default_table_cached,
            persist_data: true,
            comment: None,
            columns: Vec::<ColumnDef>::new(),
            constraints: Vec::new(),
            indexes: Vec::new(),
            table_engine: None,
            query: query.map(|q| Box::new(q.clone())),
            with_no_data: false,
        };
        super::ddl::create_table(db, s, &c)?;
    }
    let tx = s.transaction(db)?;
    db.synonyms.insert(
        id,
        Synonym {
            id,
            schema: schema.to_string(),
            name: name.to_string(),
            for_schema: schema.to_string(),
            for_name: under,
            comment: None,
            query_sql: Some(select_sql.to_string()),
        },
    );
    db.add_schema_object(tx, ObjectRef::Synonym(id))?;
    Ok(0)
}

/// `RefreshMaterializedView.update(schema)`: TRUNCATE the underlying table, then insert the query's rows.
fn refresh(db: &mut Database, s: &mut SessionState, schema: &str, name: &str) -> R<i64> {
    db.schema(schema)?;
    // Parser.readTableOrView, then the type check
    let Some(id) = db.find_matview(schema, name) else {
        if db.find_table(schema, name).is_none() && db.find_view(schema, name).is_none() {
            return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[name]));
        }
        return Err(DbException::get(message::VIEW_NOT_FOUND_1, &[name]));
    };
    let k = db.synonyms[&id].clone();
    let q = super::view::parse_view_query(db, s, k.query_sql.as_deref().unwrap_or_default())?;
    let p = query::prepare_query(db, s, &q)?;
    let table = TableName { schema: Some(k.for_schema.clone()), name: k.for_name.clone() };
    super::ddl::truncate_table(db, s, &table, None)?;
    let under = db
        .find_table(&k.for_schema, &k.for_name)
        .ok_or_else(|| DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[&k.for_name]))?;
    let rows = query::run_select(db, s, &p, &[])?.rows;
    super::dml::insert_rows(db, s, under, rows)?;
    Ok(0)
}

/// `DropMaterializedView.update()`.
fn drop_view(db: &mut Database, s: &mut SessionState, schema: &str, name: &str, if_exists: bool) -> R<i64> {
    db.schema(schema)?;
    let Some(id) = db.find_matview(schema, name) else {
        if db.find_table(schema, name).is_none() && db.find_view(schema, name).is_none() && if_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::VIEW_NOT_FOUND_1, &[name]));
    };
    let k = db.synonyms[&id].clone();
    let under = db.find_table(&k.for_schema, &k.for_name);
    // Table.removeChildrenAndResources: the views that read the table go first
    if let Some(t) = under {
        for v in super::view::dependent_views(db, s, ObjectRef::Table(t)) {
            if db.views.contains_key(&v) {
                super::view::remove_view_checked(db, s, v)?;
            }
        }
    }
    let tx = s.transaction(db)?;
    let mut release = Vec::new();
    db.remove_schema_object(tx, ObjectRef::Synonym(id), &mut release)?;
    if let Some(t) = under {
        db.remove_schema_object(tx, ObjectRef::Table(t), &mut release)?;
    }
    s.ids_to_release.extend(release);
    Ok(0)
}

/// `Table.getDependentMaterializedViews()` of a table: the materialized views whose query reads it, by schema and
/// name.
pub fn dependent_matviews(db: &Database, s: &SessionState, obj: ObjectRef) -> Vec<i32> {
    let mut out: Vec<(String, String, i32)> = Vec::new();
    for k in db.synonyms.values() {
        let Some(sql) = &k.query_sql else { continue };
        let Ok(q) = super::view::parse_view_query(db, s, sql) else { continue };
        let was = query::RIGHTS_CHECKED.with(|c| c.replace(true));
        let p = query::prepare_query(db, s, &q);
        query::RIGHTS_CHECKED.with(|c| c.set(was));
        let Ok(p) = p else { continue };
        let mut refs = Vec::new();
        super::view::referenced_objects(&p, &mut refs);
        if refs.contains(&obj) {
            out.push((k.schema.clone(), k.name.clone(), k.id));
        }
    }
    out.sort();
    out.into_iter().map(|(_, _, id)| id).collect()
}

/// The materialized view whose underlying table this is (`MaterializedView.getUnderlyingTable`).
pub fn view_of_table(db: &Database, table: i32) -> Option<i32> {
    let t = db.table(table);
    db.synonyms
        .values()
        .find(|k| k.query_sql.is_some() && k.for_schema == t.schema && k.for_name == t.name)
        .map(|k| k.id)
}

/// `getTraceSQL()` of a materialized view.
pub fn trace_sql(db: &Database, id: i32) -> String {
    let k = &db.synonyms[&id];
    format!("{}.{}", quote_if_required(&k.schema), quote_if_required(&k.name))
}

/// Dropping the table with the default action leaves the views alone with CASCADE only.
pub fn restrict(action: ConstraintAction) -> bool {
    action == ConstraintAction::Restrict
}
