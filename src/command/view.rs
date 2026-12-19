//! Views (`org.h2.command.ddl.CreateView`, `DropView`, `org.h2.table.TableView`): a view keeps its query's plan
//! SQL and is compiled again from it wherever it is read, as H2 compiles a `TableView`'s `querySQL`.

use super::ast::{ConstraintAction, Query, Statement};
use super::parser::Parser;
use super::query::{self, DerivedSource, Ex, Filter, PreparedSelect};
use crate::engine::database::{Database, ObjectRef, R};
use crate::engine::session::SessionState;
use crate::message::{self, DbException};
use crate::result::ResultColumn;
use crate::schema::View;
use crate::value::type_info::TypeInfo;

fn schema_of(s: &SessionState, schema: &Option<String>) -> String {
    schema.clone().unwrap_or_else(|| s.current_schema.clone())
}

/// `Prepared.update()` of the view statements; `None` for other statements.
pub fn update(db: &mut Database, s: &mut SessionState, st: &Statement) -> R<Option<i64>> {
    Ok(Some(match st {
        Statement::CreateView {
            schema,
            name,
            if_not_exists,
            or_replace,
            force,
            comment,
            columns,
            query,
            select_sql,
            has_parameters,
        } => {
            let schema = schema_of(s, schema);
            create_view(
                db,
                s,
                &schema,
                name,
                *if_not_exists,
                *or_replace,
                *force,
                comment,
                columns,
                query.as_deref(),
                select_sql,
                *has_parameters,
            )?
        }
        Statement::DropView { schema, name, if_exists, drop_action } => {
            let schema = schema_of(s, schema);
            drop_view(db, s, &schema, name, *if_exists, *drop_action)?
        }
        // AlterView.update: TableView.recompile(session, false, true) throws what the query throws now
        Statement::AlterViewRecompile { schema, name, if_exists } => {
            let schema = schema_of(s, schema);
            db.schema(&schema)?;
            let Some(id) = db.find_view(&schema, name) else {
                if !*if_exists {
                    return Err(DbException::get(message::VIEW_NOT_FOUND_1, &[name]));
                }
                return Ok(Some(0));
            };
            let mut view = db.views[&id].clone();
            view.invalid = None;
            match compile(db, s, &view) {
                Ok(p) => {
                    view.query_sql = super::plan::Sql::new(db).query(&[], &p, 0);
                    view.columns = view_columns(&p, view.column_templates.as_ref());
                    let tx = s.transaction(db)?;
                    db.views.insert(id, view);
                    db.update_meta(tx, ObjectRef::View(id))?;
                }
                Err(e) => {
                    let mut invalid = db.views[&id].clone();
                    invalid.invalid = Some(e.clone().add_sql(&invalid.get_create_sql()));
                    db.views.insert(id, invalid);
                    return Err(e);
                }
            }
            0
        }
        Statement::AlterViewRename { schema, name, if_exists, new_name } => {
            let schema = schema_of(s, schema);
            db.schema(&schema)?;
            match (db.find_view(&schema, name), db.find_table(&schema, name)) {
                (Some(v), _) => rename(db, s, &schema, v, new_name)?,
                (None, _) if !*if_exists => return Err(DbException::get(message::VIEW_NOT_FOUND_1, &[name])),
                (None, Some(t)) => {
                    if db.find_table(&schema, new_name).is_some()
                        || db.find_view(&schema, new_name).is_some()
                        || new_name == name
                    {
                        return Err(DbException::get(message::TABLE_OR_VIEW_ALREADY_EXISTS_1, &[new_name]));
                    }
                    let tx = s.transaction(db)?;
                    db.rename_schema_object(tx, ObjectRef::Table(t), new_name)?;
                    0
                }
                (None, None) => 0,
            }
        }
        _ => return Ok(None),
    }))
}

/// `AlterTableRename.update(view)`.
pub fn rename(db: &mut Database, s: &mut SessionState, schema: &str, id: i32, new_name: &str) -> R<i64> {
    if db.find_table(schema, new_name).is_some()
        || db.find_view(schema, new_name).is_some()
        || db.views[&id].name == new_name
    {
        return Err(DbException::get(message::TABLE_OR_VIEW_ALREADY_EXISTS_1, &[new_name]));
    }
    let tx = s.transaction(db)?;
    db.rename_schema_object(tx, ObjectRef::View(id), new_name)?;
    Ok(0)
}

/// `compileViewQuery(session, sql)`: the query SQL parsed as the session would parse it.
pub(super) fn parse_view_query(db: &Database, s: &SessionState, sql: &str) -> R<Query> {
    let settings = super::parser_settings(db, s);
    let parsed = Parser::new(settings).parse_command(sql)?;
    match parsed.statement {
        Statement::Query(q) if parsed.remaining.is_none() => Ok(*q),
        _ => Err(message::syntax_error(sql, 0)),
    }
}

/// The view's query compiled now: its `querySQL` parsed and prepared (the query parsed at CREATE VIEW stands in
/// when the plan SQL is something this port cannot parse back).
pub fn compile(db: &Database, s: &SessionState, v: &View) -> R<PreparedSelect> {
    if let Some(e) = &v.invalid {
        return Err(DbException::get(message::VIEW_IS_INVALID_2, &[&v.sql(), &e.message()]));
    }
    let q = match parse_view_query(db, s, &v.query_sql) {
        Ok(q) => q,
        Err(e) => match &v.query {
            Some(q) => q.clone(),
            None => return Err(e),
        },
    };
    // TableView.compileViewQuery: the view's tables were checked when it was created, not for each user of the view
    let was = query::RIGHTS_CHECKED.with(|c| c.replace(true));
    let r = query::prepare_query(db, s, &q);
    query::RIGHTS_CHECKED.with(|c| c.set(was));
    r
}

/// `QueryExpressionTable.initColumns`: the names of the templates, else of the query's columns
/// (`getColumnNameForView`), with the query's types.
fn view_columns(p: &PreparedSelect, templates: Option<&Vec<String>>) -> Vec<(String, TypeInfo)> {
    p.columns[..p.visible]
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let name = templates.and_then(|t| t.get(i)).cloned().unwrap_or_else(|| c.label.clone());
            (name, c.type_info.clone())
        })
        .collect()
}

/// A FROM item naming a view: a derived table over its compiled query.
pub fn view_filter(db: &Database, s: &SessionState, id: i32, alias: Option<&String>) -> R<Filter> {
    let v = &db.views[&id];
    let p = compile(db, s, v)?;
    let columns: Vec<ResultColumn> =
        view_columns(&p, v.column_templates.as_ref()).into_iter().map(|(n, t)| ResultColumn::new(&n, t)).collect();
    let mut f = Filter::derived(
        alias.unwrap_or(&v.name),
        query::Derived { columns, source: DerivedSource::Query(Box::new(p)) },
    );
    f.has_alias = alias.is_some();
    f.schema = v.schema.clone();
    f.view = Some(id);
    Ok(f)
}

/// The tables and views a prepared query reads (`Query.getTables()`, through derived tables and subqueries).
pub fn referenced_objects(p: &PreparedSelect, out: &mut Vec<ObjectRef>) {
    for f in &p.filters {
        if let Some(t) = f.table_id {
            out.push(ObjectRef::Table(t));
        }
        if let Some(v) = f.view {
            out.push(ObjectRef::View(v));
        }
        if let Some(d) = &f.derived {
            match &d.source {
                DerivedSource::Query(q) => {
                    if f.view.is_none() {
                        referenced_objects(q, out);
                    }
                }
                DerivedSource::Union { left, right, .. } => {
                    referenced_objects(left, out);
                    referenced_objects(right, out);
                }
                DerivedSource::Values(rows) => {
                    for e in rows.iter().flatten() {
                        expression_objects(e, out);
                    }
                }
                _ => {}
            }
        }
        if let Some(j) = &f.join_condition {
            expression_objects(j, out);
        }
    }
    for e in p.expressions.iter().chain(p.condition.iter()).chain(p.having.iter()).chain(p.qualify.iter()) {
        expression_objects(e, out);
    }
}

fn expression_objects(e: &Ex, out: &mut Vec<ObjectRef>) {
    query::visit(e, &mut |x| match x {
        Ex::Subquery { query, .. }
        | Ex::Exists { query, .. }
        | Ex::Unique { query, .. }
        | Ex::InQuery { query, .. }
        | Ex::ArrayQuery { query, .. } => referenced_objects(query, out),
        // SequenceValue's GET_DEPENDENCIES
        Ex::SeqValue { id, .. } => out.push(ObjectRef::Sequence(*id)),
        _ => {}
    });
}

/// One entry of `Table.addDependencies` through a table's expressions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dependency {
    /// A table, view or sequence an expression reads (`ExpressionVisitor.addDependency`).
    Object(ObjectRef),
    /// A table in the FROM of a derived table an expression reads: it comes with its own dependencies
    /// (`QueryExpressionTable.addDependencies` calls `addDependencies` of the non-view tables of its query).
    WithDependencies(i32),
}

/// `Command.getDependencies()` as the ids of the tables it holds (what `SessionLocal.startStatementWithinTransaction`
/// keeps: the `MVTable`s of the set). `Prepared.collectDependencies` is the statement's own: a query's FROM items and
/// expressions, an INSERT's VALUES or query, an UPDATE's condition and SET clause, a DELETE's condition, a MERGE's
/// query, a MERGE USING's target and source with its conditions and actions; every other statement collects nothing
/// (the target table of a data change statement is not among them). A table in a FROM list comes alone; a view and a
/// derived table also bring in the non-view tables of their queries with those tables' own dependencies
/// (`QueryExpressionTable.addDependencies`), so a view over a view holds nothing.
pub fn command_table_dependencies(
    db: &Database,
    s: &SessionState,
    statement: Option<&query::PreparedStatement>,
) -> Vec<i32> {
    use query::PreparedStatement as P;
    fn collect(db: &Database, st: &P, out: &mut Vec<Dependency>) {
        match st {
            P::Select(p) => query_dependencies(db, p, out),
            P::Insert(i) => {
                if !i.rows.is_empty() {
                    for e in i.rows.iter().flatten() {
                        expression_dependencies(db, e, out);
                    }
                } else if let Some(q) = &i.query {
                    query_dependencies(db, q, out);
                }
            }
            P::Update(u) => {
                for e in u.condition.iter().chain(u.actions.iter().flatten()) {
                    expression_dependencies(db, e, out);
                }
            }
            P::Delete(d) => {
                if let Some(e) = &d.condition {
                    expression_dependencies(db, e, out);
                }
            }
            P::Merge(m) => {
                if let Some(q) = &m.query {
                    query_dependencies(db, q, out);
                }
            }
            P::MergeUsing(m) => {
                // filters: the source, then the target joined to it on the ON condition
                for f in m.filters.iter().rev() {
                    if let Some(t) = f.table_id {
                        out.push(Dependency::Object(ObjectRef::Table(t)));
                    }
                }
                for w in &m.whens {
                    let action: Vec<&Ex> = match &w.action {
                        super::dml::PreparedMergeAction::Update(set) => set.iter().flatten().collect(),
                        super::dml::PreparedMergeAction::Delete => Vec::new(),
                        super::dml::PreparedMergeAction::Insert { values, .. } => values.iter().collect(),
                    };
                    for e in w.and_condition.iter().chain(action) {
                        expression_dependencies(db, e, out);
                    }
                }
                for f in &m.filters {
                    if let Some(j) = &f.join_condition {
                        expression_dependencies(db, j, out);
                    }
                }
            }
            P::Explain(inner, _) => collect(db, inner, out),
            P::Call(..) => {}
        }
    }
    let mut out = Vec::new();
    if let Some(st) = statement {
        collect(db, st, &mut out);
    }
    let mut set: Vec<ObjectRef> = Vec::new();
    for d in out {
        match d {
            Dependency::WithDependencies(t) => add_table_dependencies(db, s, t, &mut set),
            Dependency::Object(o) => {
                if !set.contains(&o) {
                    set.push(o);
                }
                if let ObjectRef::View(v) = o {
                    let Some(Ok(p)) = db.views.get(&v).map(|view| compile(db, s, view)) else { continue };
                    let mut tables = Vec::new();
                    query_table_dependencies(&p, &mut tables);
                    for t in tables {
                        if let Dependency::WithDependencies(u) = t {
                            add_table_dependencies(db, s, u, &mut set);
                        }
                    }
                }
            }
        }
    }
    set.into_iter()
        .filter_map(|o| match o {
            ObjectRef::Table(t) => Some(t),
            _ => None,
        })
        .collect()
}

/// `Select.isEverything(GET_DEPENDENCIES)`: the tables and views in the FROM (a derived table by the tables it
/// reads), then the subqueries and sequences of the expressions, join conditions, WHERE, HAVING and QUALIFY.
fn query_dependencies(db: &Database, p: &PreparedSelect, out: &mut Vec<Dependency>) {
    for f in &p.filters {
        if let Some(t) = f.table_id {
            out.push(Dependency::Object(ObjectRef::Table(t)));
        }
        if let Some(v) = f.view {
            out.push(Dependency::Object(ObjectRef::View(v)));
        } else {
            derived_table_dependencies(f, out);
        }
    }
    for f in &p.filters {
        if let Some(j) = &f.join_condition {
            expression_dependencies(db, j, out);
        }
    }
    // H2's expressions hold the GROUP BY expressions and the aggregates (h2-rs keeps them apart)
    for e in p
        .expressions
        .iter()
        .chain(p.group_by.iter())
        .chain(p.condition.iter())
        .chain(p.having.iter())
        .chain(p.qualify.iter())
    {
        expression_dependencies(db, e, out);
    }
    for a in &p.aggregates {
        aggregate_dependencies(db, a, out);
    }
}

/// `Aggregate` / `JavaAggregate.isEverything(GET_DEPENDENCIES)`: a user aggregate adds itself; the arguments, the
/// FILTER condition and the ORDER BY of the aggregate count, the window (`DataAnalysisOperation`) does not.
fn aggregate_dependencies(db: &Database, a: &query::AggDef, out: &mut Vec<Dependency>) {
    if let crate::expression::AggregateType::Java(j) = a.kind
        && let Some(id) = routine_id(db, j.name)
    {
        out.push(Dependency::Object(ObjectRef::UserAggregate(id)));
    }
    for e in a.arg.iter().chain(a.filter.iter()).chain(a.key_exprs()) {
        expression_dependencies(db, e, out);
    }
}

/// The function alias or user aggregate an interned `(schema, name)` names.
fn routine_id(db: &Database, interned: u32) -> Option<i32> {
    let (schema, name) = crate::schema::function_alias::interned_name(interned);
    db.schemas.get(&schema).and_then(|sc| sc.functions.get(&name).copied())
}

/// `QueryExpressionTable.addDependencies` of a derived table: the tables of its query (`Query.getTables()`: the
/// FROM items, both sides of a union) other than views, each with its own dependencies; a derived table among
/// them adds its own tables the same way. Subqueries in the derived query's expressions do not count.
fn derived_table_dependencies(f: &query::Filter, out: &mut Vec<Dependency>) {
    let Some(d) = &f.derived else { return };
    match &d.source {
        DerivedSource::Query(q) => query_table_dependencies(q, out),
        DerivedSource::Union { left, right, .. } => {
            query_table_dependencies(left, out);
            query_table_dependencies(right, out);
        }
        // a recursive CTE (`CTE` is a `QueryExpressionTable` over its union); its work table is no table
        DerivedSource::Recursive { anchor, step, .. } => {
            query_table_dependencies(anchor, out);
            query_table_dependencies(step, out);
        }
        _ => {}
    }
}

/// The `addDependencies` loop of `QueryExpressionTable` over one query's FROM items.
fn query_table_dependencies(p: &PreparedSelect, out: &mut Vec<Dependency>) {
    for g in &p.filters {
        if let Some(t) = g.table_id {
            out.push(Dependency::WithDependencies(t));
        }
        if g.view.is_none() {
            derived_table_dependencies(g, out);
        }
    }
}

fn expression_dependencies(db: &Database, e: &Ex, out: &mut Vec<Dependency>) {
    query::visit(e, &mut |x| match x {
        Ex::Subquery { query, .. }
        | Ex::Exists { query, .. }
        | Ex::Unique { query, .. }
        | Ex::InQuery { query, .. }
        | Ex::ArrayQuery { query, .. } => query_dependencies(db, query, out),
        // SequenceValue's GET_DEPENDENCIES
        Ex::SeqValue { id, .. } => out.push(Dependency::Object(ObjectRef::Sequence(*id))),
        // JavaFunction's GET_DEPENDENCIES
        Ex::Call(crate::expression::builtin::Builtin::Java(j), ..) => {
            if let Some(id) = routine_id(db, j.alias) {
                out.push(Dependency::Object(ObjectRef::FunctionAlias(id)));
            }
        }
        _ => {}
    });
}

/// `AlterTableAlterColumn.checkDefaultReferencesTable`: a default or ON UPDATE expression whose dependencies hold
/// the table itself (a subquery over it) would keep the database from being re-opened: COLUMN_IS_REFERENCED_1.
pub fn check_default_references_table(db: &Database, s: &SessionState, table: i32, e: &crate::expression::Expression) -> R<()> {
    let t = db.table(table);
    let filters = vec![query::Filter {
        table_id: Some(t.id),
        alias: t.name.clone(),
        schema: t.schema.clone(),
        ..query::Filter::dual()
    }];
    let Ok(ex) = (query::Scope { db, filters: &filters, aggregates: None, session: Some(s) }).resolve(e) else {
        return Ok(());
    };
    let mut out = Vec::new();
    expression_dependencies(db, &ex, &mut out);
    let mut set = Vec::new();
    for d in out {
        match d {
            Dependency::Object(o) => set.push(o),
            Dependency::WithDependencies(u) => add_table_dependencies(db, s, u, &mut set),
        }
    }
    if set.contains(&ObjectRef::Table(table)) {
        return Err(DbException::get(message::COLUMN_IS_REFERENCED_1, &[&crate::expression::sql::unenclosed(e)]));
    }
    Ok(())
}

/// `Table.addDependencies` through the expressions: the tables, views and sequences that the default, generated and
/// on-update expressions of a table's columns and its check constraints read (their subqueries).
pub fn table_expression_dependencies(db: &Database, s: &SessionState, table: i32) -> Vec<Dependency> {
    let t = db.table(table);
    let filters = vec![query::Filter {
        table_id: Some(t.id),
        alias: t.name.clone(),
        schema: t.schema.clone(),
        ..query::Filter::dual()
    }];
    let checks = db.constraints.values().filter(|k| k.table_id == table).filter_map(|k| match &k.kind {
        crate::schema::ConstraintKind::Check { expression } => Some(expression),
        _ => None,
    });
    let mut out = Vec::new();
    for e in
        t.columns.iter().flat_map(|c| c.default_expression.iter().chain(c.on_update_expression.iter())).chain(checks)
    {
        if let Ok(ex) = (query::Scope { db, filters: &filters, aggregates: None, session: Some(s) }).resolve(e) {
            expression_dependencies(db, &ex, &mut out);
        }
    }
    out
}

/// `Table.addDependencies(set)`: the objects a table's column and check-constraint expressions read, and the table
/// itself. A table a subquery reads is added without its own dependencies (H2's `Select` adds it, then its
/// `addDependencies` returns at once on finding it in the set); a view or a derived table a subquery reads also
/// brings in the dependencies of the non-view tables its query reads (`QueryExpressionTable.addDependencies`). The
/// table goes into the set first here rather than last as in H2, which only differs where H2 would recurse without
/// end.
fn add_table_dependencies(db: &Database, s: &SessionState, table: i32, set: &mut Vec<ObjectRef>) {
    if set.contains(&ObjectRef::Table(table)) {
        return;
    }
    set.push(ObjectRef::Table(table));
    for d in table_expression_dependencies(db, s, table) {
        let o = match d {
            Dependency::WithDependencies(u) => {
                add_table_dependencies(db, s, u, set);
                continue;
            }
            Dependency::Object(o) => o,
        };
        if !set.contains(&o) {
            set.push(o);
        }
        if let ObjectRef::View(v) = o {
            let Some(Ok(p)) = db.views.get(&v).map(|view| compile(db, s, view)) else { continue };
            let mut tables = Vec::new();
            query_table_dependencies(&p, &mut tables);
            for t in tables {
                if let Dependency::WithDependencies(u) = t {
                    add_table_dependencies(db, s, u, set);
                }
            }
        }
    }
}

/// `Table.addDependencies(set)` of one table (the table itself included).
pub fn table_dependencies(db: &Database, s: &SessionState, table: i32) -> Vec<ObjectRef> {
    let mut set = Vec::new();
    add_table_dependencies(db, s, table, &mut set);
    set
}

/// `Database.getDependentTable(obj, except)`: the first table (not a view; by schema and name) other than `except`
/// and the object itself whose dependencies hold the object.
pub fn dependent_table(db: &Database, s: &SessionState, obj: ObjectRef, except: Option<i32>) -> Option<i32> {
    dependent_table_where(db, s, obj, |t| Some(t.id) != except)
}

/// `dependent_table` among the tables `keep` accepts.
pub fn dependent_table_where(
    db: &Database,
    s: &SessionState,
    obj: ObjectRef,
    keep: impl Fn(&crate::schema::Table) -> bool,
) -> Option<i32> {
    let mut tables: Vec<(&str, &str, i32)> = db
        .tables
        .values()
        .filter(|t| t.schema != super::information_schema::schema_name())
        .filter(|t| ObjectRef::Table(t.id) != obj && keep(t))
        .map(|t| (t.schema.as_str(), t.name.as_str(), t.id))
        .collect();
    tables.sort();
    tables.into_iter().map(|(_, _, id)| id).find(|&u| {
        let mut set = Vec::new();
        add_table_dependencies(db, s, u, &mut set);
        set.contains(&obj)
    })
}

/// `getTraceSQL()` of a table, view or sequence: `SCHEMA.NAME`, quoted only where required.
pub fn trace_sql(db: &Database, obj: ObjectRef) -> String {
    let (schema, name) = match obj {
        ObjectRef::Table(id) => (&db.table(id).schema, &db.table(id).name),
        ObjectRef::View(id) => (&db.views[&id].schema, &db.views[&id].name),
        ObjectRef::Sequence(id) => (&db.sequences[&id].schema, &db.sequences[&id].name),
        ObjectRef::FunctionAlias(id) => (&db.function_aliases[&id].schema, &db.function_aliases[&id].name),
        ObjectRef::UserAggregate(id) => (&db.user_aggregates[&id].schema, &db.user_aggregates[&id].name),
        other => unreachable!("trace_sql of {other:?}"),
    };
    format!("{}.{}", query::quote_if_required(schema), query::quote_if_required(name))
}

/// `Database.removeSchemaObject`'s check: a table whose dependencies hold the object keeps it from being dropped
/// (CANNOT_DROP_2 with both trace SQLs).
pub fn check_dependent_table(db: &Database, s: &SessionState, obj: ObjectRef) -> R<()> {
    match dependent_table(db, s, obj, None) {
        None => Ok(()),
        Some(t) => {
            Err(DbException::get(message::CANNOT_DROP_2, &[&trace_sql(db, obj), &trace_sql(db, ObjectRef::Table(t))]))
        }
    }
}

/// `Table.getDependentViews()`: the valid views whose query reads the object.
pub fn dependent_views(db: &Database, s: &SessionState, obj: ObjectRef) -> Vec<i32> {
    let mut out: Vec<(String, String, i32)> = Vec::new();
    for v in db.views.values() {
        if v.invalid.is_some() || ObjectRef::View(v.id) == obj {
            continue;
        }
        let Ok(p) = compile(db, s, v) else { continue };
        let mut refs = Vec::new();
        referenced_objects(&p, &mut refs);
        if refs.contains(&obj) {
            out.push((v.schema.clone(), v.name.clone(), v.id));
        }
    }
    out.sort();
    out.into_iter().map(|(_, _, id)| id).collect()
}

/// The views that depend on `view`, directly or through other views, in `TableView.recompile` order.
fn dependent_views_deep(db: &Database, s: &SessionState, view: i32) -> Vec<i32> {
    let mut out = Vec::new();
    for d in dependent_views(db, s, ObjectRef::View(view)) {
        if !out.contains(&d) && d != view {
            out.push(d);
            for x in dependent_views_deep(db, s, d) {
                if !out.contains(&x) && x != view {
                    out.push(x);
                }
            }
        }
    }
    out
}

/// `Database.removeSchemaObject` of a view as DROP VIEW / DROP TABLE run it: the view is checked against dependent
/// tables (`check_dependent_table`), then its dependent views are removed the same way, then the view. As in H2, a
/// dependent view that fails its check fails the statement after the view itself has left the schema, so the view
/// is removed all the same.
pub fn remove_view_checked(db: &mut Database, s: &mut SessionState, id: i32) -> R<()> {
    check_dependent_table(db, s, ObjectRef::View(id))?;
    let mut r = Ok(());
    for d in dependent_views(db, s, ObjectRef::View(id)) {
        if db.views.contains_key(&d) {
            r = remove_view_checked(db, s, d);
            if r.is_err() {
                break;
            }
        }
    }
    if db.views.contains_key(&id) {
        let tx = s.transaction(db)?;
        let mut release = Vec::new();
        db.remove_schema_object(tx, ObjectRef::View(id), &mut release)?;
        s.ids_to_release.extend(release);
    }
    r
}

/// Removes a view and, first, the views that depend on it (`Table.removeChildrenAndResources` of a view).
pub fn remove_view(db: &mut Database, s: &mut SessionState, id: i32) -> R<()> {
    for d in dependent_views(db, s, ObjectRef::View(id)) {
        if db.views.contains_key(&d) {
            remove_view(db, s, d)?;
        }
    }
    if !db.views.contains_key(&id) {
        return Ok(());
    }
    let tx = s.transaction(db)?;
    let mut release = Vec::new();
    db.remove_schema_object(tx, ObjectRef::View(id), &mut release)?;
    s.ids_to_release.extend(release);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn create_view(
    db: &mut Database,
    s: &mut SessionState,
    schema: &str,
    name: &str,
    if_not_exists: bool,
    or_replace: bool,
    force: bool,
    comment: &Option<String>,
    columns: &Option<Vec<String>>,
    query: Option<&Query>,
    select_sql: &str,
    has_parameters: bool,
) -> R<i64> {
    db.schema(schema)?;
    let old_view = db.find_view(schema, name);
    if old_view.is_some() || db.find_table(schema, name).is_some() || db.find_matview(schema, name).is_some() {
        if if_not_exists {
            return Ok(0);
        }
        if !or_replace || old_view.is_none() {
            return Err(DbException::get(message::VIEW_ALREADY_EXISTS_1, &[name]));
        }
    }
    if query.is_some() && has_parameters {
        return Err(DbException::get(message::FEATURE_NOT_SUPPORTED_1, &["parameters in views"]));
    }
    // CreateView.update: the query's plan SQL, or the text of a FORCE view that did not compile
    let mut query_sql = select_sql.to_string();
    let mut parsed = None;
    if let Some(q) = query {
        match query::prepare_query(db, s, q) {
            Ok(p) => {
                query_sql = super::plan::Sql::new(db).query(&[], &p, 0);
                parsed = Some(q.clone());
            }
            Err(e) if force => {
                let _ = e;
            }
            Err(e) => return Err(e),
        }
    }
    let id = match old_view {
        Some(id) => id,
        None => db.object_id(),
    };
    let mut view = View {
        id,
        schema: schema.to_string(),
        name: name.to_string(),
        query_sql,
        query: parsed,
        column_templates: columns.clone(),
        columns: Vec::new(),
        comment: comment.clone().or_else(|| old_view.and_then(|v| db.views[&v].comment.clone())),
        invalid: None,
    };
    // TableView.initColumnsAndTables: compiled again from the query SQL
    match compile(db, s, &view) {
        Ok(p) => {
            view.query_sql = super::plan::Sql::new(db).query(&[], &p, 0);
            view.columns = view_columns(&p, view.column_templates.as_ref());
        }
        Err(e) => {
            if e.error_code == message::COLUMN_ALIAS_IS_NOT_SPECIFIED_1 {
                return Err(e);
            }
            if old_view.is_some() && !force {
                // TableView.replace: the old definition stays
                return Err(e);
            }
            view.invalid = Some(e.add_sql(&view.get_create_sql()));
        }
    }
    let mut view = Some(view);
    // TableView.replace: the views that depend on the old one compile against the new one; one that does not
    // gives the old definition back (unless FORCE)
    if let Some(id) = old_view {
        let dependents = dependent_views_deep(db, s, id);
        let old = db.views.insert(id, view.take().expect("view"));
        if !force {
            for d in dependents {
                if let Err(e) = compile(db, s, &db.views[&d]) {
                    if let Some(o) = old {
                        db.views.insert(id, o);
                    }
                    return Err(e);
                }
            }
        }
    }
    let tx = s.transaction(db)?;
    if old_view.is_some() {
        db.update_meta(tx, ObjectRef::View(id))?;
    } else {
        db.views.insert(id, view.take().expect("view"));
        db.add_schema_object(tx, ObjectRef::View(id))?;
    }
    Ok(0)
}

/// `DropView.update()`.
fn drop_view(
    db: &mut Database,
    s: &mut SessionState,
    schema: &str,
    name: &str,
    if_exists: bool,
    drop_action: Option<ConstraintAction>,
) -> R<i64> {
    db.schema(schema)?;
    let Some(id) = db.find_view(schema, name) else {
        if !if_exists || db.find_table(schema, name).is_some() {
            return Err(DbException::get(message::VIEW_NOT_FOUND_1, &[name]));
        }
        return Ok(0);
    };
    if drop_action.unwrap_or(db.db_settings.default_drop_action()) == ConstraintAction::Restrict {
        if let Some(&child) = dependent_views(db, s, ObjectRef::View(id)).first() {
            return Err(DbException::get(message::CANNOT_DROP_2, &[name, &db.views[&child].name]));
        }
    }
    remove_view_checked(db, s, id)?;
    Ok(0)
}
