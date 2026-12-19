//! Domains (`org.h2.command.ddl.CreateDomain`, `AlterDomain*`, `DropDomain`, `org.h2.schema.Domain`,
//! `org.h2.constraint.ConstraintDomain`).

use super::ast::{AddConstraint, ConstraintAction, ConstraintKind as AstConstraintKind, Statement, TypeDef};
use super::query::{self, Ex, Scope};
use crate::engine::database::{Database, ObjectRef, R};
use crate::engine::session::SessionState;
use crate::expression::Expression;
use crate::message::{self, DbException};
use crate::schema::{Constraint, ConstraintKind, Domain};
use crate::value::Value;
use crate::value::type_info::TypeInfo;

fn schema_of(s: &SessionState, schema: &Option<String>) -> String {
    schema.clone().unwrap_or_else(|| s.current_schema.clone())
}

/// `Prepared.update()` of the domain statements; `None` for other statements.
pub fn update(db: &mut Database, s: &mut SessionState, st: &Statement) -> R<Option<i64>> {
    Ok(Some(match st {
        Statement::CreateDomain {
            schema,
            name,
            if_not_exists,
            type_def,
            default_expression,
            on_update_expression,
            comment,
            constraints,
        } => create_domain(
            db,
            s,
            &schema_of(s, schema),
            name,
            *if_not_exists,
            type_def,
            default_expression,
            on_update_expression,
            comment,
            constraints,
        )?,
        Statement::AlterDomainAddConstraint {
            schema,
            domain,
            if_domain_exists,
            constraint_name,
            if_not_exists,
            expression,
            comment,
            check_existing,
        } => {
            let schema = schema_of(s, schema);
            match target(db, &schema, domain, *if_domain_exists)? {
                None => 0,
                Some(d) => add_domain_constraint(
                    db,
                    s,
                    &schema,
                    d,
                    constraint_name.clone(),
                    *if_not_exists,
                    expression,
                    comment.clone(),
                    *check_existing,
                )?,
            }
        }
        Statement::AlterDomainDropConstraint { schema, domain, if_domain_exists, constraint_name, if_exists } => {
            let schema = schema_of(s, schema);
            match target(db, &schema, domain, *if_domain_exists)? {
                None => 0,
                Some(d) => {
                    match domain_constraint(db, &schema, constraint_name, d) {
                        None if *if_exists => {}
                        None => return Err(DbException::get(message::CONSTRAINT_NOT_FOUND_1, &[constraint_name])),
                        Some(c) => {
                            let tx = s.transaction(db)?;
                            let mut release = Vec::new();
                            db.remove_schema_object(tx, ObjectRef::Constraint(c), &mut release)?;
                            s.ids_to_release.extend(release);
                        }
                    }
                    0
                }
            }
        }
        Statement::AlterDomainExpressions { schema, domain, if_domain_exists, on_update, expression } => {
            let schema = schema_of(s, schema);
            match target(db, &schema, domain, *if_domain_exists)? {
                None => 0,
                Some(d) => alter_domain_expressions(db, s, d, *on_update, expression)?,
            }
        }
        Statement::AlterDomainRename { schema, domain, if_domain_exists, new_name } => {
            let schema = schema_of(s, schema);
            match target(db, &schema, domain, *if_domain_exists)? {
                None => 0,
                Some(d) => {
                    if let Some(&other) = db.schemas[&schema].domains.get(new_name) {
                        if other != d {
                            return Err(DbException::get(message::DOMAIN_ALREADY_EXISTS_1, &[new_name]));
                        }
                        if *new_name == db.domains[&d].name {
                            return Ok(Some(0));
                        }
                    }
                    let tx = s.transaction(db)?;
                    db.rename_schema_object(tx, ObjectRef::Domain(d), new_name)?;
                    refresh_domain_sql(db, d);
                    for o in dependencies(db, d) {
                        db.update_meta(tx, o)?;
                    }
                    0
                }
            }
        }
        Statement::AlterDomainRenameConstraint { schema, domain, if_domain_exists, old_name, new_name } => {
            let schema = schema_of(s, schema);
            match target(db, &schema, domain, *if_domain_exists)? {
                None => 0,
                Some(d) => {
                    let Some(c) = domain_constraint(db, &schema, old_name, d) else {
                        return Err(DbException::get(message::CONSTRAINT_NOT_FOUND_1, &[old_name]));
                    };
                    if db.find_constraint(&schema, new_name).is_some() || new_name == old_name {
                        return Err(DbException::get(message::CONSTRAINT_ALREADY_EXISTS_1, &[new_name]));
                    }
                    let tx = s.transaction(db)?;
                    db.rename_schema_object(tx, ObjectRef::Constraint(c), new_name)?;
                    0
                }
            }
        }
        Statement::DropDomain { schema, name, if_exists, drop_action } => {
            let schema = schema_of(s, schema);
            match target(db, &schema, name, *if_exists)? {
                None => 0,
                // dropRestrict is on by default
                Some(d) => drop_domain(db, s, d, name, drop_action.unwrap_or(db.db_settings.default_drop_action()))?,
            }
        }
        _ => return Ok(None),
    }))
}

/// `AlterDomain.update()`: the domain, `None` when it is missing and IF EXISTS was given.
fn target(db: &Database, schema: &str, name: &str, if_exists: bool) -> R<Option<i32>> {
    db.schema(schema)?;
    match db.schemas[schema].domains.get(name) {
        Some(&d) => Ok(Some(d)),
        None if if_exists => Ok(None),
        None => Err(DbException::get(message::DOMAIN_NOT_FOUND_1, &[name])),
    }
}

/// `schema.findConstraint(name)` when it is a constraint of this domain.
fn domain_constraint(db: &Database, schema: &str, name: &str, domain: i32) -> Option<i32> {
    db.find_constraint(schema, name).filter(|c| db.constraints.get(c).and_then(Constraint::domain) == Some(domain))
}

/// `Domain.setDefaultExpression` / `setOnUpdateExpression`: resolved without columns (which must not be used),
/// a constant kept as its value.
fn domain_expression(db: &Database, s: &SessionState, e: &Option<Expression>) -> R<Option<Expression>> {
    let Some(e) = e else { return Ok(None) };
    let ex = Scope { db, filters: &[], aggregates: None, session: Some(s) }.resolve(e)?;
    let e = match ex {
        Ex::Const(v) | Ex::Typed(v, _) => Expression::Value(v),
        _ => {
            // subqueries keep their plan SQL (Subquery.optimize)
            let mut e = e.clone();
            super::query::plan_stored_queries(db, s, &[], &mut e)?;
            e
        }
    };
    if !crate::expression::sql::renders(&e) {
        return Err(DbException::unsupported("domain expressions of this kind"));
    }
    Ok(Some(e))
}

/// `CreateDomain.update()`.
#[allow(clippy::too_many_arguments)]
fn create_domain(
    db: &mut Database,
    s: &mut SessionState,
    schema: &str,
    name: &str,
    if_not_exists: bool,
    type_def: &TypeDef,
    default_expression: &Option<Expression>,
    on_update_expression: &Option<Expression>,
    comment: &Option<String>,
    constraints: &[(Option<String>, Expression)],
) -> R<i64> {
    db.schema(schema)?;
    // the parser resolves the parent domain
    let parent = match &type_def.domain {
        Some((ps, pn)) => {
            let ps = ps.clone().unwrap_or_else(|| s.current_schema.clone());
            db.schema(&ps)?;
            let Some(&p) = db.schemas[&ps].domains.get(pn) else {
                return Err(DbException::get(message::DOMAIN_NOT_FOUND_1, &[pn]));
            };
            Some(p)
        }
        None => None,
    };
    if db.schemas[schema].domains.contains_key(name) {
        if if_not_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::DOMAIN_ALREADY_EXISTS_1, &[name]));
    }
    if !name.contains(' ') {
        if let Some(built_in) = super::parser::data_type_by_name(name) {
            if name == crate::value::type_info::type_name(built_in.value_type) {
                return Err(DbException::get(message::DOMAIN_ALREADY_EXISTS_1, &[name]));
            }
            // getFirstUserTable
            let first = db.schemas.values().flat_map(|sc| sc.tables.values()).next().copied();
            if let Some(t) = first {
                let t = db.table(t);
                let b =
                    format!("{name} ({}.{})", query::quote_if_required(&t.schema), query::quote_if_required(&t.name));
                return Err(DbException::get(message::DOMAIN_ALREADY_EXISTS_1, &[&b]));
            }
        }
    }
    let id = db.object_id();
    let type_info = match parent {
        Some(p) => db.domains[&p].type_info.clone(),
        None => type_def.type_info.clone(),
    };
    let default_expression = domain_expression(db, s, default_expression)?;
    let on_update_expression = domain_expression(db, s, on_update_expression)?;
    let domain = Domain {
        id,
        schema: schema.to_string(),
        name: name.to_string(),
        type_info,
        parent: parent.map(|p| (p, db.domains[&p].sql())),
        default_expression,
        on_update_expression,
        comment: comment.clone(),
        constraints: Vec::new(),
    };
    db.domains.insert(id, domain);
    let tx = s.transaction(db)?;
    db.add_schema_object(tx, ObjectRef::Domain(id))?;
    for (constraint_name, e) in constraints {
        add_domain_constraint(db, s, schema, id, constraint_name.clone(), if_not_exists, e, None, false)?;
    }
    Ok(0)
}

/// The domains whose parent is `domain`, and `domain` itself, transitively.
fn domain_and_descendants(db: &Database, domain: i32) -> Vec<i32> {
    let mut out = vec![domain];
    let mut i = 0;
    while i < out.len() {
        let d = out[i];
        let mut children: Vec<i32> =
            db.domains.values().filter(|x| x.parent.as_ref().map(|p| p.0) == Some(d)).map(|x| x.id).collect();
        children.sort();
        out.extend(children);
        i += 1;
    }
    out
}

/// `AlterDomainAddConstraint.update()`.
#[allow(clippy::too_many_arguments)]
fn add_domain_constraint(
    db: &mut Database,
    s: &mut SessionState,
    schema: &str,
    domain: i32,
    constraint_name: Option<String>,
    if_not_exists: bool,
    e: &Expression,
    comment: Option<String>,
    check_existing: bool,
) -> R<i64> {
    if let Some(n) = &constraint_name {
        if db.find_constraint(schema, n).is_some() {
            if if_not_exists {
                return Ok(0);
            }
            return Err(DbException::get(message::CONSTRAINT_ALREADY_EXISTS_1, &[n]));
        }
    }
    // subqueries keep their plan SQL (Subquery.optimize; VALUE inside one is written as VALUE)
    let mut planned = e.clone();
    query::plan_stored_queries(db, s, &[], &mut planned)?;
    let e = &planned;
    if !crate::expression::sql::renders(e) {
        return Err(DbException::unsupported("domain constraints with this expression"));
    }
    let id = db.object_id();
    let name = match constraint_name {
        Some(n) => n,
        None => {
            let domain_name = db.domains[&domain].name.clone();
            db.unique_constraint_name(schema, &domain_name)
        }
    };
    let r = (|| -> R<()> {
        // setExpression: mapped to VALUE, optimized, and evaluated once with NULL
        let t = db.domains[&domain].type_info.clone();
        let ex = query::resolve_domain_check(db, Some(s), e, &t)?;
        {
            let mut ctx = query::new_ctx(db, s, &[], &[])?;
            ctx.domain_value = Value::Null;
            query::eval(&mut ctx, &ex)?;
        }
        if check_existing {
            check_existing_data(db, s, domain, &ex)?;
        }
        db.constraints.insert(
            id,
            Constraint {
                id,
                schema: schema.to_string(),
                name: name.clone(),
                table_id: -1,
                columns: Vec::new(),
                kind: ConstraintKind::Domain { domain, expression: e.clone() },
                comment,
            },
        );
        let tx = s.transaction(db)?;
        db.add_schema_object(tx, ObjectRef::Constraint(id))?;
        db.domains.get_mut(&domain).expect("domain").constraints.push(id);
        Ok(())
    })();
    db.free_unique_name(&name);
    r.map(|_| 0)
}

/// `ConstraintDomain.CheckExistingData`: every stored value of a column of the domain or of one derived from it.
fn check_existing_data(db: &mut Database, s: &mut SessionState, domain: i32, ex: &Ex) -> R<()> {
    let domains = domain_and_descendants(db, domain);
    let mut targets = Vec::new();
    for sc in db.schemas.values() {
        for &t in sc.tables.values() {
            for (i, c) in db.table(t).columns.iter().enumerate() {
                if c.domain.as_ref().is_some_and(|(d, _)| domains.contains(d)) {
                    targets.push((t, i));
                }
            }
        }
    }
    for (t, i) in targets {
        let tx = s.transaction(db)?;
        let rows = db.table_rows(tx, t)?;
        let mut ctx = query::new_ctx(db, s, &[], &[])?;
        for row in rows {
            let v = row.values.get(i).cloned().flatten().unwrap_or(Value::Null);
            query::check_domain_constraint(&mut ctx, ex, &v)?;
        }
    }
    Ok(())
}

/// The objects whose SQL names the domain (`AlterDomain.forAllDependencies` with no processors): domains derived
/// from it and tables with columns of it.
fn dependencies(db: &Database, domain: i32) -> Vec<ObjectRef> {
    let mut out = Vec::new();
    for sc in db.schemas.values() {
        for &d in sc.domains.values() {
            if db.domains[&d].parent.as_ref().is_some_and(|p| p.0 == domain) {
                out.push(ObjectRef::Domain(d));
            }
        }
        for &t in sc.tables.values() {
            if db.table(t).columns.iter().any(|c| c.domain.as_ref().is_some_and(|x| x.0 == domain)) {
                out.push(ObjectRef::Table(t));
            }
        }
    }
    out
}

/// The cached `getSQL()` of a renamed domain in the columns and domains that name it.
pub fn refresh_domain_sql(db: &mut Database, domain: i32) {
    let Some(sql) = db.domains.get(&domain).map(Domain::sql) else { return };
    for t in db.tables.values_mut() {
        for c in t.columns.iter_mut() {
            if let Some((d, s)) = c.domain.as_mut() {
                if *d == domain {
                    *s = sql.clone();
                }
            }
        }
    }
    for d in db.domains.values_mut() {
        if let Some((p, s)) = d.parent.as_mut() {
            if *p == domain {
                *s = sql.clone();
            }
        }
    }
}

/// `AlterDomainExpressions.update()`.
fn alter_domain_expressions(
    db: &mut Database,
    s: &mut SessionState,
    domain: i32,
    on_update: bool,
    expression: &Option<Expression>,
) -> R<i64> {
    let e = domain_expression(db, s, expression)?;
    {
        let d = db.domains.get_mut(&domain).expect("domain");
        if on_update {
            d.on_update_expression = e.clone();
        } else {
            d.default_expression = e.clone();
        }
    }
    let tx = s.transaction(db)?;
    if let Some(e) = e {
        // copyColumn / copyDomain: the expression goes to dependents that have none of their own
        let deps = dependencies(db, domain);
        for o in deps {
            let modified = match o {
                ObjectRef::Domain(d) => {
                    let t = db.domains.get_mut(&d).expect("domain");
                    let slot = if on_update { &mut t.on_update_expression } else { &mut t.default_expression };
                    let m = slot.is_none();
                    if m {
                        *slot = Some(e.clone());
                    }
                    m
                }
                ObjectRef::Table(t) => {
                    let mut m = false;
                    for c in db.table_mut(t).columns.iter_mut() {
                        if c.domain.as_ref().is_some_and(|x| x.0 == domain) {
                            let slot = if on_update { &mut c.on_update_expression } else { &mut c.default_expression };
                            if slot.is_none() {
                                *slot = Some(e.clone());
                                m = true;
                            }
                        }
                    }
                    m
                }
                _ => false,
            };
            if modified {
                db.update_meta(tx, o)?;
            }
        }
    }
    db.update_meta(tx, ObjectRef::Domain(domain))?;
    Ok(0)
}

/// The SQL of a domain constraint's check, `VALUE` named as `column` (`ConstraintDomain.getCheckConstraint`),
/// parsed again.
fn check_constraint(db: &Database, s: &SessionState, e: &Expression, column: Option<&str>) -> R<Expression> {
    let sql = match column {
        Some(c) => crate::expression::sql::with_domain_value_name(c, || crate::expression::sql::enclosed(e)),
        None => crate::expression::sql::enclosed(e),
    };
    let settings = super::parser_settings(db, s);
    super::parser::Parser::new(settings).parse_expression(&sql, column.is_none())
}

/// `DropDomain.update()`.
fn drop_domain(db: &mut Database, s: &mut SessionState, domain: i32, name: &str, action: ConstraintAction) -> R<i64> {
    let d = db.domains[&domain].clone();
    let constraint_exprs: Vec<Expression> = d
        .constraints
        .iter()
        .filter_map(|c| match db.constraints.get(c).map(|k| &k.kind) {
            Some(ConstraintKind::Domain { expression, .. }) => Some(expression.clone()),
            _ => None,
        })
        .collect();
    let parent_ref = d.parent.clone();
    for o in dependencies(db, domain) {
        match o {
            ObjectRef::Domain(child) => {
                // copyDomain
                if action == ConstraintAction::Restrict {
                    let c = &db.domains[&child];
                    let trace =
                        format!("{}.{}", query::quote_if_required(&c.schema), query::quote_if_required(&c.name));
                    return Err(DbException::get(message::CANNOT_DROP_2, &[name, &trace]));
                }
                let schema = db.domains[&child].schema.clone();
                for e in &constraint_exprs {
                    let check = check_constraint(db, s, e, None)?;
                    add_domain_constraint(db, s, &schema, child, None, false, &check, None, false)?;
                }
                let c = db.domains.get_mut(&child).expect("domain");
                c.parent = parent_ref.clone();
                if c.default_expression.is_none() {
                    c.default_expression = d.default_expression.clone();
                }
                if c.on_update_expression.is_none() {
                    c.on_update_expression = d.on_update_expression.clone();
                }
                let tx = s.transaction(db)?;
                db.update_meta(tx, o)?;
            }
            ObjectRef::Table(t) => {
                // copyColumn
                if action == ConstraintAction::Restrict {
                    let sql = db.table(t).get_create_sql(false);
                    return Err(DbException::get(message::CANNOT_DROP_2, &[name, &sql]));
                }
                let columns: Vec<usize> = db
                    .table(t)
                    .columns
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.domain.as_ref().is_some_and(|x| x.0 == domain))
                    .map(|(i, _)| i)
                    .collect();
                for i in columns {
                    let column_name = db.table(t).columns[i].name.clone();
                    for e in &constraint_exprs {
                        let check = check_constraint(db, s, e, Some(&column_name))?;
                        let (schema, table_name) = (db.table(t).schema.clone(), db.table(t).name.clone());
                        let add = AddConstraint {
                            schema: Some(schema),
                            table_name,
                            if_table_exists: false,
                            if_not_exists: false,
                            constraint_name: None,
                            comment: None,
                            kind: AstConstraintKind::Check(check),
                            columns: None,
                            index: None,
                            check_existing: false,
                        };
                        super::ddl::add_constraint(db, s, &add, t)?;
                    }
                    let c = &mut db.table_mut(t).columns[i];
                    c.domain = parent_ref.clone();
                    if c.default_expression.is_none() {
                        c.default_expression = d.default_expression.clone();
                    }
                    if c.on_update_expression.is_none() {
                        c.on_update_expression = d.on_update_expression.clone();
                    }
                }
                let tx = s.transaction(db)?;
                db.update_meta(tx, o)?;
            }
            _ => {}
        }
    }
    let tx = s.transaction(db)?;
    let mut release = Vec::new();
    db.remove_schema_object(tx, ObjectRef::Domain(domain), &mut release)?;
    s.ids_to_release.extend(release);
    Ok(0)
}

/// The effective default of a column (`Column.getEffectiveDefaultExpression`): its own, else its domain's.
pub fn effective_default(db: &Database, column: &crate::schema::Column) -> Option<Expression> {
    if column.sequence.is_some() {
        return None;
    }
    if column.default_expression.is_some() {
        return column.default_expression.clone();
    }
    let mut next = column.domain.as_ref().map(|d| d.0);
    while let Some(d) = next {
        let dom = db.domains.get(&d)?;
        if dom.default_expression.is_some() {
            return dom.default_expression.clone();
        }
        next = dom.parent.as_ref().map(|p| p.0);
    }
    None
}

/// The data type a domain gives a column.
pub fn domain_type(db: &Database, domain: i32) -> Option<TypeInfo> {
    db.domains.get(&domain).map(|d| d.type_info.clone())
}
