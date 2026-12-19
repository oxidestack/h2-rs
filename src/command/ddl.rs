//! `org.h2.command.ddl`: CREATE TABLE / INDEX, ALTER TABLE (constraints, columns, renames, H2's copy-table
//! rewrite), DROP TABLE / INDEX.

use super::ast::*;
use crate::engine::database::{Database, ObjectRef, R};
use crate::engine::session::SessionState;
use crate::expression::Expression;
use crate::message::{self, DbException};
use crate::schema::{Column, Constraint, IndexColumn, IndexType, PrimaryIndex, Table, main_index_column, quoted};
use crate::value::Value;
use crate::value::type_info::vt;

/// `Prepared.update()` of a DDL statement.
/// `DropDatabase.dropAllObjects` (users and rights are not ported: they stay).
fn drop_all_objects(db: &mut Database, s: &mut SessionState) -> R<i64> {
    use super::ast::{ConstraintAction, TableName};
    let cascade = Some(ConstraintAction::Cascade);
    // views first, then tables (CASCADE takes their dependents along); one that a remaining table depends on
    // (Database.getDependentTable) waits for the next pass
    loop {
        let mut views: Vec<(String, String, i32)> =
            db.views.values().map(|v| (v.schema.clone(), v.name.clone(), v.id)).collect();
        views.sort();
        let mut tables: Vec<(String, String, i32)> = db
            .tables
            .values()
            .filter(|t| t.schema != super::information_schema::schema_name())
            .map(|t| (t.schema.clone(), t.name.clone(), t.id))
            .collect();
        tables.sort();
        let (mut run_again, mut removed) = (None, false);
        let objects = views.into_iter().map(|(sc, n, id)| (sc, n, ObjectRef::View(id)));
        for (schema, name, obj) in objects.chain(tables.into_iter().map(|(sc, n, id)| (sc, n, ObjectRef::Table(id)))) {
            let exists = match obj {
                ObjectRef::View(id) => db.views.contains_key(&id),
                _ => db.find_table(&schema, &name).is_some(),
            };
            if !exists {
                continue;
            }
            if super::view::dependent_table(db, s, obj, None).is_some() {
                run_again.get_or_insert(obj);
                continue;
            }
            removed = true;
            let schema = Some(schema);
            let drop = match obj {
                ObjectRef::View(_) => Statement::DropView { schema, name, if_exists: true, drop_action: cascade },
                _ => {
                    let tables = vec![TableName { schema, name }];
                    Statement::DropTable { tables, if_exists: true, drop_action: cascade }
                }
            };
            update(db, s, &drop)?;
        }
        match run_again {
            None => break,
            // H2 would loop for ever on a dependency cycle; answer the first object's CANNOT_DROP_2 instead
            Some(obj) if !removed => super::view::check_dependent_table(db, s, obj)?,
            Some(_) => {}
        }
    }
    let schemas: Vec<String> = db
        .schemas
        .values()
        .filter(|sc| sc.owner.is_some() && !is_system_schema(db, &sc.name))
        .map(|sc| sc.name.clone())
        .collect();
    for name in schemas {
        update(db, s, &Statement::DropSchema { name, if_exists: true, drop_action: cascade })?;
    }
    let mut sequences: Vec<(String, String)> =
        db.sequences.values().filter(|q| !q.belongs_to_table).map(|q| (q.schema.clone(), q.name.clone())).collect();
    sequences.sort();
    for (schema, name) in sequences {
        update(db, s, &Statement::DropSequence { schema: Some(schema), name, if_exists: true })?;
    }
    let mut domains: Vec<(String, String)> = db.domains.values().map(|d| (d.schema.clone(), d.name.clone())).collect();
    domains.sort();
    for (schema, name) in domains {
        if db.schemas.get(&schema).is_some_and(|sc| sc.domains.contains_key(&name)) {
            update(
                db,
                s,
                &Statement::DropDomain { schema: Some(schema), name, if_exists: true, drop_action: cascade },
            )?;
        }
    }
    let mut constants: Vec<(String, String)> =
        db.constants.values().map(|k| (k.schema.clone(), k.name.clone())).collect();
    constants.sort();
    for (schema, name) in constants {
        update(db, s, &Statement::DropConstant { schema: Some(schema), name, if_exists: true })?;
    }
    let mut functions: Vec<(String, String)> =
        db.function_aliases.values().map(|k| (k.schema.clone(), k.name.clone())).collect();
    functions.sort();
    for (schema, name) in functions {
        update(db, s, &Statement::DropFunctionAlias { schema: Some(schema), name, if_exists: true })?;
    }
    let mut aggregates: Vec<(String, String)> =
        db.user_aggregates.values().map(|k| (k.schema.clone(), k.name.clone())).collect();
    aggregates.sort();
    for (schema, name) in aggregates {
        update(db, s, &Statement::DropAggregate { schema: Some(schema), name, if_exists: true })?;
    }
    // the users and roles other than the session's user and PUBLIC, then every right
    let users: Vec<String> = db.users.keys().filter(|u| **u != s.user).cloned().collect();
    for u in users {
        super::rights::remove_user(db, s, &u)?;
    }
    let roles: Vec<String> = db.roles.keys().cloned().collect();
    for r in roles {
        super::rights::remove_role(db, s, &r)?;
    }
    let rights: Vec<i32> = db.rights.keys().copied().collect();
    let tx = s.transaction(db)?;
    let mut release = Vec::new();
    for id in rights {
        db.remove_meta(tx, id, &mut release)?;
        db.rights.remove(&id);
    }
    s.ids_to_release.extend(release);
    db.last_identity.clear();
    Ok(0)
}

thread_local! {
    /// The parameters of the command running (`CREATE TABLE ... AS SELECT ?`: the query reads them).
    static COMMAND_PARAMS: std::cell::RefCell<Vec<Value>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// [`update`] of a command whose query reads parameters.
pub fn update_with_params(db: &mut Database, s: &mut SessionState, st: &Statement, params: &[Value]) -> R<i64> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            COMMAND_PARAMS.with(|p| p.borrow_mut().clear());
        }
    }
    COMMAND_PARAMS.with(|p| *p.borrow_mut() = params.to_vec());
    let _reset = Reset;
    update(db, s, st)
}

pub fn update(db: &mut Database, s: &mut SessionState, st: &Statement) -> R<i64> {
    super::rights::check_ddl(db, s, st)?;
    // TableView.clearIndexCaches: a view is created, dropped or recompiled
    if matches!(
        st,
        Statement::CreateView { .. }
            | Statement::DropView { .. }
            | Statement::DropTable { .. }
            | Statement::AlterColumn(_)
            | Statement::RenameTable { .. }
            | Statement::DropSchema { .. }
            | Statement::DropAllObjects { .. }
            | Statement::AddConstraint(_)
            | Statement::DropConstraint { .. }
    ) {
        db.view_indexes.get_mut().clear();
    }
    if let Statement::DropAllObjects { delete_files } = st {
        let n = drop_all_objects(db, s)?;
        // DropDatabase.update: `db.setDeleteFilesOnDisconnect(true)`, honoured when the database closes
        if *delete_files {
            db.delete_files_on_disconnect = true;
        }
        return Ok(n);
    }
    let n = match st {
        Statement::CreateTable(c) => create_table(db, s, c)?,
        Statement::CreateIndex(c) => create_index(db, s, c)?,
        Statement::AddConstraint(c) => {
            let schema = schema_of(s, &c.schema);
            let table = alter_table_target(db, &schema, &c.table_name, c.if_table_exists)?;
            match table {
                None => 0,
                Some(t) => add_constraint(db, s, c, t)?,
            }
        }
        Statement::AlterColumn(a) => alter_column(db, s, a)?,
        Statement::DropConstraint { schema, table_name, if_table_exists, constraint_name, if_exists, drop_action } => {
            let schema = schema_of(s, schema);
            match alter_table_target(db, &schema, table_name, *if_table_exists)? {
                None => 0,
                Some(t) => drop_constraint(db, s, &schema, t, constraint_name, *if_exists, *drop_action)?,
            }
        }
        Statement::DropIndexOrConstraint { schema, table_name, if_table_exists, name_schema, name, if_exists } => {
            let table_schema = schema_of(s, schema);
            let name_schema = schema_of(s, name_schema);
            if db.find_index(&table_schema, name).is_some() {
                // commandIfTableExists(schema, tableName, ifTableExists, DropIndex)
                match db.find_table(&table_schema, table_name) {
                    None if *if_table_exists => 0,
                    None => return Err(table_not_found(db, &table_schema, table_name)),
                    Some(_) => drop_index(db, s, &name_schema, name, false)?,
                }
            } else {
                match alter_table_target(db, &name_schema, table_name, *if_table_exists)? {
                    None => 0,
                    Some(t) => drop_constraint(db, s, &name_schema, t, name, *if_exists, None)?,
                }
            }
        }
        Statement::DropPrimaryKey { schema, table_name, if_table_exists } => {
            let schema = schema_of(s, schema);
            match db.find_table(&schema, table_name) {
                None if *if_table_exists => 0,
                None => return Err(table_not_found(db, &schema, table_name)),
                Some(t) => {
                    let Some(pk) = db.find_primary_key(t) else {
                        return Err(DbException::get(message::INDEX_NOT_FOUND_1, &["PRIMARY_KEY_"]));
                    };
                    let name = db.indexes[&pk].name.clone();
                    drop_index(db, s, &schema, &name, false)?
                }
            }
        }
        Statement::RenameTable { schema, table_name, if_table_exists, new_name }
            if db.find_view(&schema_of(s, schema), table_name).is_some() =>
        {
            let schema = schema_of(s, schema);
            let v = db.find_view(&schema, table_name).unwrap_or_default();
            super::view::rename(db, s, &schema, v, new_name)?
        }
        Statement::RenameTable { schema, table_name, if_table_exists: _, new_name }
            if is_meta_table(db, &schema_of(s, schema), table_name) =>
        {
            // AlterTableRename.update, then MetaTable.checkRename
            if is_meta_table(db, &schema_of(s, schema), new_name) || new_name == table_name {
                return Err(DbException::get(message::TABLE_OR_VIEW_ALREADY_EXISTS_1, &[new_name]));
            }
            return Err(DbException::get(message::FEATURE_NOT_SUPPORTED_1, &["META"]));
        }
        Statement::RenameTable { schema, table_name, if_table_exists, new_name } => {
            let schema = schema_of(s, schema);
            match alter_table_target(db, &schema, table_name, *if_table_exists)? {
                None => 0,
                Some(t) => {
                    if db.find_table(&schema, new_name).is_some()
                        || db.find_view(&schema, new_name).is_some()
                        || *new_name == db.table(t).name
                    {
                        return Err(DbException::get(message::TABLE_OR_VIEW_ALREADY_EXISTS_1, &[new_name]));
                    }
                    let tx = s.transaction(db)?;
                    db.rename_schema_object(tx, ObjectRef::Table(t), new_name)?;
                    0
                }
            }
        }
        Statement::RenameColumn { schema, table_name, if_table_exists, if_exists, old_name, new_name } => {
            let schema = schema_of(s, schema);
            match alter_table_target(db, &schema, table_name, *if_table_exists)? {
                None => 0,
                Some(t) => rename_column(db, s, t, old_name, new_name, *if_exists)?,
            }
        }
        Statement::RenameConstraint { schema, table_name, if_table_exists, old_name, new_name } => {
            let schema = schema_of(s, schema);
            match alter_table_target(db, &schema, table_name, *if_table_exists)? {
                None => 0,
                Some(t) => {
                    let c = db.find_constraint(&schema, old_name);
                    if c.is_none_or(|c| db.constraints[&c].table_id != t) {
                        return Err(DbException::get(message::CONSTRAINT_NOT_FOUND_1, &[old_name]));
                    }
                    if db.find_constraint(&schema, new_name).is_some() || new_name == old_name {
                        return Err(DbException::get(message::CONSTRAINT_ALREADY_EXISTS_1, &[new_name]));
                    }
                    let tx = s.transaction(db)?;
                    db.rename_schema_object(tx, ObjectRef::Constraint(c.unwrap()), new_name)?;
                    0
                }
            }
        }
        Statement::DropTable { tables, if_exists, drop_action } => drop_table(db, s, tables, *if_exists, *drop_action)?,
        Statement::Analyze { table, sample } => super::analyze::analyze(db, s, table.as_ref(), *sample)?,
        Statement::TruncateTable { table, restart } => truncate_table(db, s, table, *restart)?,
        Statement::Comment { object_type, schema, name, column, expression } => {
            set_comment(db, s, *object_type, schema, name, column.as_deref(), expression)?
        }
        Statement::DropIndex { schema, index_name, if_exists } => {
            let schema = schema_of(s, schema);
            drop_index(db, s, &schema, index_name, *if_exists)?
        }
        Statement::CreateSchema { name, if_not_exists, authorization } => {
            create_schema(db, s, name, *if_not_exists, authorization.as_deref())?
        }
        Statement::DropSchema { name, if_exists, drop_action } => drop_schema(db, s, name, *if_exists, *drop_action)?,
        Statement::AlterTableSetReferentialIntegrity { schema, table, if_exists, value, check } => {
            let schema = schema_of(s, schema);
            match alter_table_target(db, &schema, table, *if_exists)? {
                None => 0,
                Some(t) => {
                    db.lock_exclusive(s.id, t)?;
                    // Table.setCheckForeignKeyConstraints: CHECK verifies the existing rows when enabling
                    if *value && check.unwrap_or(false) {
                        let fks: Vec<i32> = db
                            .table(t)
                            .constraints
                            .iter()
                            .copied()
                            .filter(|c| {
                                matches!(db.constraints[c].kind, crate::schema::ConstraintKind::Referential { .. })
                            })
                            .collect();
                        for c in fks {
                            let k = db.constraints[&c].clone();
                            check_referential_existing_data(db, s, &k)?;
                        }
                    }
                    db.table_mut(t).check_foreign_key_constraints = *value;
                    0
                }
            }
        }
        Statement::CreateConstant { schema, name, if_not_exists, value } => {
            create_constant(db, s, &schema_of(s, schema), name, *if_not_exists, value)?
        }
        Statement::CreateSynonym { schema, name, for_schema, for_name, comment, if_not_exists, or_replace } => {
            let (schema, for_schema) = (schema_of(s, schema), schema_of(s, for_schema));
            create_synonym(db, s, &schema, name, &for_schema, for_name, comment, *if_not_exists, *or_replace)?
        }
        Statement::DropSynonym { schema, name, if_exists } => {
            let schema = schema_of(s, schema);
            db.schema(&schema)?;
            match db.find_synonym(&schema, name).filter(|id| db.synonyms[id].query_sql.is_none()) {
                None if *if_exists => 0,
                None => return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[name])),
                Some(id) => {
                    let tx = s.transaction(db)?;
                    let mut release = Vec::new();
                    db.remove_schema_object(tx, ObjectRef::Synonym(id), &mut release)?;
                    s.ids_to_release.extend(release);
                    0
                }
            }
        }
        Statement::DropConstant { schema, name, if_exists } => {
            drop_constant(db, s, &schema_of(s, schema), name, *if_exists)?
        }
        Statement::CreateFunctionAlias { schema, name, if_not_exists, force, deterministic, java_class_method } => {
            // CreateFunctionAlias.update()
            let schema = schema_of(s, schema);
            db.schema(&schema)?;
            if db.schemas[&schema].functions.contains_key(name) {
                if !*if_not_exists {
                    return Err(DbException::get(message::FUNCTION_ALIAS_ALREADY_EXISTS_1, &[name]));
                }
                return Ok(0);
            }
            let id = db.object_id();
            let alias =
                crate::schema::FunctionAlias::new(id, &schema, name, java_class_method, *deterministic, *force)?;
            db.function_aliases.insert(id, alias);
            let tx = s.transaction(db)?;
            db.add_schema_object(tx, ObjectRef::FunctionAlias(id))?;
            0
        }
        Statement::CreateAggregate { schema, name, if_not_exists, force, class_name } => {
            // CreateAggregate.update()
            super::rights::check_admin(db, s)?;
            let schema = schema_of(s, schema);
            db.schema(&schema)?;
            if db.schemas[&schema].functions.contains_key(name) {
                if !*if_not_exists {
                    return Err(DbException::get(message::FUNCTION_ALIAS_ALREADY_EXISTS_1, &[name]));
                }
                return Ok(0);
            }
            let id = db.object_id();
            let aggregate = crate::schema::UserAggregate::new(id, &schema, name, class_name, *force)?;
            db.user_aggregates.insert(id, aggregate);
            let tx = s.transaction(db)?;
            db.add_schema_object(tx, ObjectRef::UserAggregate(id))?;
            0
        }
        Statement::DropAggregate { schema, name, if_exists } => {
            // DropAggregate.update(schema): findAggregate, a user aggregate only
            let schema = schema_of(s, schema);
            db.schema(&schema)?;
            match db.schemas[&schema].functions.get(name).copied().filter(|k| db.user_aggregates.contains_key(k)) {
                None if *if_exists => 0,
                None => return Err(DbException::get(message::AGGREGATE_NOT_FOUND_1, &[name])),
                Some(id) => {
                    // Database.removeSchemaObject: a table that calls it keeps it
                    super::view::check_dependent_table(db, s, ObjectRef::UserAggregate(id))?;
                    let tx = s.transaction(db)?;
                    let mut release = Vec::new();
                    db.remove_schema_object(tx, ObjectRef::UserAggregate(id), &mut release)?;
                    s.ids_to_release.extend(release);
                    0
                }
            }
        }
        Statement::CreateTrigger {
            schema,
            name,
            if_not_exists,
            force,
            insteadof,
            before,
            type_mask,
            on_rollback,
            table_schema: _,
            table,
            row_based,
            queue_size,
            no_wait,
            class_name,
        } => {
            // CreateTrigger.update(); the parser put the trigger into its table's schema
            super::rights::check_admin(db, s)?;
            let schema = schema_of(s, schema);
            db.schema(&schema)?;
            if db.schemas[&schema].triggers.contains_key(name) {
                if *if_not_exists {
                    return Ok(0);
                }
                return Err(DbException::get(message::TRIGGER_ALREADY_EXISTS_1, &[name]));
            }
            crate::schema::trigger_object::check_flags(*type_mask, *row_based, *on_rollback)?;
            let id = db.object_id();
            // getSchema().getTableOrView(session, tableName)
            let target = match (db.find_table(&schema, table), db.find_view(&schema, table)) {
                (Some(t), _) => crate::schema::TriggerTarget::Table(t),
                (None, Some(v)) => crate::schema::TriggerTarget::View(v),
                (None, None) => return Err(table_not_found(db, &schema, table)),
            };
            let Some(class_name) = class_name else {
                return Err(DbException::unsupported("CREATE TRIGGER ... AS (Java source)"));
            };
            let mut trigger = crate::schema::TriggerObject {
                id,
                schema: schema.clone(),
                name: name.clone(),
                target,
                insteadof: *insteadof,
                before: *before,
                type_mask: *type_mask,
                row_based: *row_based,
                on_rollback: *on_rollback,
                queue_size: *queue_size,
                no_wait: *no_wait,
                trigger_class_name: class_name.clone(),
                comment: None,
                callback: None,
            };
            // setTriggerClassName(className, force): load() at once, a failure only FORCE ignores
            if let Err(e) = trigger.load(&db.trigger_target_name(target)) {
                if !*force {
                    return Err(e);
                }
            }
            db.triggers.insert(id, trigger);
            let tx = s.transaction(db)?;
            db.add_schema_object(tx, ObjectRef::Trigger(id))?;
            db.trigger_order.push(id);
            0
        }
        Statement::DropTrigger { schema, name, if_exists } => {
            // DropTrigger.update()
            let schema = schema_of(s, schema);
            db.schema(&schema)?;
            match db.schemas[&schema].triggers.get(name).copied() {
                None if *if_exists => 0,
                None => return Err(DbException::get(message::TRIGGER_NOT_FOUND_1, &[name])),
                Some(id) => {
                    let tx = s.transaction(db)?;
                    let mut release = Vec::new();
                    db.remove_schema_object(tx, ObjectRef::Trigger(id), &mut release)?;
                    s.ids_to_release.extend(release);
                    0
                }
            }
        }
        Statement::DropFunctionAlias { schema, name, if_exists } => {
            // DropFunctionAlias.update(schema)
            let schema = schema_of(s, schema);
            db.schema(&schema)?;
            // findFunction: a function alias only
            match db.schemas[&schema].functions.get(name).copied().filter(|k| db.function_aliases.contains_key(k)) {
                None if *if_exists => 0,
                None => return Err(DbException::get(message::FUNCTION_ALIAS_NOT_FOUND_1, &[name])),
                Some(id) => {
                    // Database.removeSchemaObject: a table that calls it keeps it
                    super::view::check_dependent_table(db, s, ObjectRef::FunctionAlias(id))?;
                    let tx = s.transaction(db)?;
                    let mut release = Vec::new();
                    db.remove_schema_object(tx, ObjectRef::FunctionAlias(id), &mut release)?;
                    s.ids_to_release.extend(release);
                    0
                }
            }
        }
        Statement::CreateUser { name, if_not_exists, comment, credentials, admin } => {
            super::rights::create_user(db, s, name, *if_not_exists, comment, credentials, *admin)?
        }
        Statement::AlterUser { name, action } => super::rights::alter_user(db, s, name.as_deref(), action)?,
        Statement::DropUser { name, if_exists } => super::rights::drop_user(db, s, name, *if_exists)?,
        Statement::CreateRole { name, if_not_exists } => super::rights::create_role(db, s, name, *if_not_exists)?,
        Statement::DropRole { name, if_exists } => super::rights::drop_role(db, s, name, *if_exists)?,
        Statement::GrantRevoke(g) => super::rights::grant_revoke(db, s, g)?,
        Statement::RenameSchema { name, if_exists, new_name } => rename_schema(db, s, name, *if_exists, new_name)?,
        Statement::RenameIndex { schema, name, if_exists, new_name } => {
            let schema = schema_of(s, schema);
            let Some(index) = db.find_index(&schema, name) else {
                if !*if_exists {
                    return Err(DbException::get(message::INDEX_NOT_FOUND_1, &[new_name]));
                }
                return Ok(0);
            };
            if db.find_index(&schema, new_name).is_some() || new_name == name {
                return Err(DbException::get(message::INDEX_ALREADY_EXISTS_1, &[new_name]));
            }
            let tx = s.transaction(db)?;
            db.rename_schema_object(tx, ObjectRef::Index(index), new_name)?;
            0
        }
        Statement::CreateSequence { schema, name, if_not_exists, options } => {
            let schema = schema_of(s, schema);
            create_sequence(db, s, &schema, name, *if_not_exists, options)?
        }
        Statement::AlterSequence { schema, name, if_exists, options } => {
            let schema = schema_of(s, schema);
            alter_sequence(db, s, &schema, name, *if_exists, options)?
        }
        Statement::DropSequence { schema, name, if_exists } => {
            let schema = schema_of(s, schema);
            db.schema(&schema)?;
            match db.find_sequence(&schema, name) {
                None if *if_exists => 0,
                None => return Err(DbException::get(message::SEQUENCE_NOT_FOUND_1, &[name])),
                Some(id) => {
                    if db.sequences[&id].belongs_to_table {
                        return Err(DbException::get(message::SEQUENCE_BELONGS_TO_A_TABLE_1, &[name]));
                    }
                    super::view::check_dependent_table(db, s, ObjectRef::Sequence(id))?;
                    let tx = s.transaction(db)?;
                    let mut release = Vec::new();
                    db.remove_schema_object(tx, ObjectRef::Sequence(id), &mut release)?;
                    db.sequences.remove(&id);
                    db.current_value_for.retain(|k, _| k.1 != id);
                    s.ids_to_release.extend(release);
                    0
                }
            }
        }
        other => match super::domain::update(db, s, other)? {
            Some(n) => n,
            None => match super::matview::update(db, s, other)? {
                Some(n) => n,
                None => match super::view::update(db, s, other)? {
                    Some(n) => n,
                    None => return Err(DbException::unsupported(&format!("{other:?}"))),
                },
            },
        },
    };
    db.next_modification_meta_id();
    Ok(n)
}

fn schema_of(s: &SessionState, schema: &Option<String>) -> String {
    schema.clone().unwrap_or_else(|| s.current_schema.clone())
}

/// `Parser.getTableOrViewNotFoundDbException(schemaName, tableName)`: `TABLE_OR_VIEW_NOT_FOUND_DATABASE_EMPTY_1` when
/// there are no tables at all; without `CASE_INSENSITIVE_IDENTIFIERS`, `TABLE_OR_VIEW_NOT_FOUND_WITH_CANDIDATES_2`
/// naming the schema's tables and views whose names differ from it only in case (sorted); else
/// `TABLE_OR_VIEW_NOT_FOUND_1`.
pub fn table_not_found(db: &Database, schema: &str, name: &str) -> DbException {
    if db.schemas.values().all(|s| s.tables.is_empty() && s.views.is_empty()) {
        return DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_DATABASE_EMPTY_1, &[name]);
    }
    if db.db_settings.case_insensitive_identifiers {
        return DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[name]);
    }
    // findTableNameCandidates: schema.getAllTablesAndViews(session)
    let upper = crate::util::string_utils::to_upper_english(name);
    let mut candidates = std::collections::BTreeSet::new();
    if let Some(sc) = db.schemas.get(schema) {
        for n in sc.tables.keys().chain(sc.views.keys()) {
            if crate::util::string_utils::to_upper_english(n) == upper {
                candidates.insert(n.clone());
            }
        }
    }
    // MetaSchema.getAllTablesAndViews: the session's meta tables first
    if schema == super::information_schema::schema_name() && !db.schemas.contains_key(schema) {
        for n in super::information_schema::table_names() {
            if crate::util::string_utils::to_upper_english(&n) == upper {
                candidates.insert(n);
            }
        }
    }
    if schema == db.main_schema_name() {
        for (n, _) in db.temp_tables.get(&db.current_session).into_iter().flatten() {
            if crate::util::string_utils::to_upper_english(n) == upper {
                candidates.insert(n.clone());
            }
        }
    }
    if candidates.is_empty() {
        return DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[name]);
    }
    let list = candidates.into_iter().collect::<Vec<_>>().join(", ");
    DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_WITH_CANDIDATES_2, &[name, &list])
}

/// Whether the name is a table of the INFORMATION_SCHEMA (a `MetaTable`).
fn is_meta_table(db: &Database, schema: &str, name: &str) -> bool {
    schema == super::information_schema::schema_name()
        && !db.schemas.contains_key(schema)
        && super::information_schema::find(name).is_some()
}

/// `AlterTable.update()`: the target table, `None` with `IF EXISTS` and no table.
fn alter_table_target(db: &Database, schema: &str, name: &str, if_table_exists: bool) -> R<Option<i32>> {
    db.schema(schema)?;
    match db.find_table(schema, name) {
        Some(t) => Ok(Some(t)),
        None if if_table_exists => Ok(None),
        // Parser.tableIfTableExists
        None => Err(table_not_found(db, schema, name)),
    }
}

/// `IndexColumn.mapColumns(indexColumns, table)`.
fn map_columns(db: &Database, table_id: i32, cols: &[IndexColumnDef]) -> R<Vec<IndexColumn>> {
    let t = db.table(table_id);
    cols.iter()
        .map(|c| {
            let id =
                t.column_index(&c.name).ok_or_else(|| DbException::get(message::COLUMN_NOT_FOUND_1, &[&c.name]))?;
            Ok(IndexColumn { column_name: t.columns[id].name.clone(), column_id: id, sort_type: c.sort_type })
        })
        .collect()
}

/// The default expression as `Column.setDefaultExpression` / `setOnUpdateExpression` keep it: optimized with the
/// session, and a constant one (`isConstant`) becomes its value (`ValueExpression.get(getValue(session))`, untyped:
/// `CAST(2 AS BIGINT)` stays a BIGINT). Errors the folding raises (division by zero, a column name) fail the statement.
fn optimize_default(db: &Database, s: &SessionState, e: &Expression) -> R<Expression> {
    // Subquery.optimize: a constant query (Select.isConstantQuery: no FROM, condition, grouping, DISTINCT or query
    // end, constant columns) becomes its value
    if let Expression::Subquery(q) = e {
        if let Query::Select(sel) = &**q {
            if sel.from.is_empty()
                && !sel.distinct
                && sel.distinct_on.is_none()
                && sel.condition.is_none()
                && sel.group_by.is_none()
                && !sel.group_query
                && sel.having.is_none()
                && sel.qualify.is_none()
                && sel.end == QueryEnd::default()
                && sel.expressions.len() == 1
            {
                let column = match &sel.expressions[0] {
                    Expression::Alias { expr, .. } => &**expr,
                    x => x,
                };
                if let v @ Expression::Value(_) = optimize_default(db, s, column)? {
                    return Ok(v);
                }
            }
        }
    }
    let ex = super::query::Scope { db, filters: &[], aggregates: None, session: Some(s) }.resolve(e)?;
    Ok(match ex {
        super::query::Ex::Const(v) | super::query::Ex::Typed(v, _) => Expression::Value(v),
        _ => {
            let mut e = e.clone();
            super::query::plan_stored_queries(db, s, &[], &mut e)?;
            e
        }
    })
}

/// `Column.prepareExpressions` of a generated column: the expression mapped to the table's columns
/// (`GeneratedColumnResolver`) and optimized; it is kept as the optimized expression's SQL, parsed again.
fn optimize_generated(db: &Database, s: &SessionState, table: i32, e: &Expression) -> R<Expression> {
    use super::query::{Filter, Scope};
    let t = db.table(table);
    let filters = [Filter { table_id: Some(t.id), alias: t.name.clone(), schema: t.schema.clone(), ..Filter::dual() }];
    let ex = Scope { db, filters: &filters, aggregates: None, session: Some(s) }.resolve(e)?;
    let level = super::plan::Level { filters: &filters, aggregates: &[] };
    let sql = super::plan::Sql::new(db).ex(&[level], &ex, crate::value::ops::sql_flags::DEFAULT);
    let mut e = super::parser::Parser::new(super::parser_settings(db, s)).parse_expression(&sql, false)?;
    // subqueries keep their plan SQL (optimize_default)
    super::query::plan_stored_queries(db, s, &filters, &mut e)?;
    Ok(e)
}

/// `getSchema().getDomain(name)`.
fn find_domain(db: &Database, s: &SessionState, schema: &Option<String>, name: &str) -> R<i32> {
    let schema = schema_of(s, schema);
    db.schema(&schema)?;
    db.schemas[&schema].domains.get(name).copied().ok_or_else(|| DbException::get(message::DOMAIN_NOT_FOUND_1, &[name]))
}

/// `parseColumnWithType(columnName)`: a column of a data type, or of a domain (`getColumnWithDomain`).
fn column_of_type(db: &Database, s: &SessionState, name: &str, t: &TypeDef) -> R<Column> {
    match &t.domain {
        None => Ok(Column::new(name, t.type_info.clone())),
        Some((schema, domain)) => {
            let id = find_domain(db, s, schema, domain)?;
            let d = &db.domains[&id];
            let mut c = Column::new(name, d.type_info.clone());
            c.comment = d.comment.clone();
            c.domain = Some((id, d.sql()));
            Ok(c)
        }
    }
}

/// `Column.prepareExpressions`: a generated column's expression is mapped through a `GeneratedColumnResolver`,
/// which sees only the table's non-generated columns and has no table alias (a qualified column is not found).
fn check_generated_columns(columns: &[Column]) -> R<()> {
    for col in columns.iter().filter(|c| c.is_generated()) {
        let Some(mut e) = col.default_expression.clone() else { continue };
        let mut missing = None;
        e.for_each_column_mut(&mut |r| {
            let Some(name) = &r.column else { return };
            if missing.is_some() {
                return;
            }
            let qualified = r.schema.is_some() || r.table.is_some();
            if qualified || !columns.iter().any(|c| !c.is_generated() && c.name == *name) {
                // ExpressionColumn.getTraceSQL
                let q = super::query::quote_if_required;
                let parts = [r.schema.as_deref().map(q), r.table.as_deref().map(q), Some(q(name))];
                missing = Some(parts.into_iter().flatten().collect::<Vec<_>>().join("."));
            }
        });
        if let Some(name) = missing {
            return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[&name]));
        }
    }
    Ok(())
}

/// A column object from its definition (`parseColumnForTable` with `defaultNullable`).
fn column_from_def(db: &Database, s: &SessionState, def: &ColumnDef, default_nullable: bool) -> R<Column> {
    if def.type_def.type_info.value_type == vt::UNKNOWN && def.type_def.domain.is_none() {
        // a column without a data type needs the AS query's (CreateTable.update); else the table's row type
        // has an unknown member (Store.getInvalidExpressionTypeException)
        return Err(DbException::get(message::UNKNOWN_DATA_TYPE_1, &[&def.name]));
    }
    let unsupported = || DbException::unsupported("column expressions of this kind");
    if def.generated_expression.as_ref().is_some_and(|e| !crate::expression::sql::renders(e)) {
        return Err(unsupported());
    }
    let mut c = column_of_type(db, s, &def.name, &def.type_def)?;
    c.nullable = def.nullable.unwrap_or(default_nullable);
    c.visible = def.visible.unwrap_or(true);
    if let Some(e) = &def.generated_expression {
        c.default_expression = Some(e.clone());
        c.generated_always = true;
    } else if let Some(e) = &def.default_expression {
        c.default_expression = Some(optimize_default(db, s, e)?);
    }
    c.on_update_expression = def.on_update_expression.as_ref().map(|e| optimize_default(db, s, e)).transpose()?;
    // the optimized expressions keep their subqueries' plan SQL (optimize_default)
    for e in [&c.default_expression, &c.on_update_expression].into_iter().flatten() {
        if !crate::expression::sql::renders(e) {
            return Err(unsupported());
        }
    }
    // sequences named in them are bound to the session's schema now
    for e in [&mut c.default_expression, &mut c.on_update_expression].into_iter().flatten() {
        e.qualify_sequences(&s.current_schema);
    }
    c.default_on_null = def.default_on_null;
    c.selectivity = def.selectivity.unwrap_or(0);
    if def.comment.is_some() {
        c.comment = def.comment.clone().filter(|s| !s.is_empty());
    }
    c.primary_key = def.primary_key;
    Ok(c)
}

/// `Parser.readTableFilter` while `parseCreateTable` reads the column definitions and constraints: the tables and
/// views that the subqueries of the column expressions (DEFAULT, ON UPDATE, generated) and the check constraints
/// read are resolved while parsing, before `CreateTable.update` creates the table or finds it already there. A
/// subquery on the table being created therefore answers TABLE_OR_VIEW_NOT_FOUND_1 (`..._DATABASE_EMPTY_1` in an
/// empty database), and a missing table wins over TABLE_OR_VIEW_ALREADY_EXISTS_1.
fn resolve_read_tables(db: &Database, s: &SessionState, c: &CreateTable) -> R<()> {
    let column_expressions = c
        .columns
        .iter()
        .flat_map(|d| [&d.default_expression, &d.on_update_expression, &d.generated_expression])
        .flatten();
    let checks = c.constraints.iter().filter_map(|k| match &k.kind {
        ConstraintKind::Check(e) => Some(e),
        _ => None,
    });
    let mut ctes = Vec::new();
    for e in column_expressions.chain(checks) {
        expression_read_tables(db, s, e, &mut ctes)?;
    }
    Ok(())
}

/// The subqueries of an expression, resolved by `query_read_tables`.
pub(super) fn expression_read_tables(db: &Database, s: &SessionState, e: &Expression, ctes: &mut Vec<String>) -> R<()> {
    let mut queries = Vec::new();
    e.clone().walk_mut(&mut |x| match x {
        Expression::Subquery(q)
        | Expression::Exists(q)
        | Expression::Unique(q, _)
        | Expression::ArrayQuery(q)
        | Expression::InQuery { query: q, .. } => queries.push(q.clone()),
        _ => {}
    });
    for q in &queries {
        query_read_tables(db, s, q, ctes)?;
    }
    Ok(())
}

/// Resolves every table name a query reads (`readTableOrView`), in parse order; the names of the common table
/// expressions in scope (`ctes`) stand for themselves.
pub(super) fn query_read_tables(db: &Database, s: &SessionState, q: &Query, ctes: &mut Vec<String>) -> R<()> {
    let end_expressions = |end: &QueryEnd| -> Vec<Expression> {
        let order = end.order.iter().flat_map(|o| o.expression.iter().chain(o.column_index.iter()));
        order.chain(end.offset.iter()).chain(end.fetch.iter()).cloned().collect()
    };
    match q {
        Query::Select(sel) => {
            let mut exprs: Vec<Expression> = sel.distinct_on.iter().flatten().cloned().collect();
            exprs.extend(sel.expressions.iter().cloned());
            for e in &exprs {
                expression_read_tables(db, s, e, ctes)?;
            }
            for t in &sel.from {
                table_reference_read_tables(db, s, t, ctes)?;
            }
            let rest = sel
                .condition
                .iter()
                .chain(sel.group_by.iter().flatten())
                .chain(sel.having.iter())
                .chain(sel.qualify.iter())
                .cloned()
                .chain(end_expressions(&sel.end));
            for e in rest.collect::<Vec<_>>() {
                expression_read_tables(db, s, &e, ctes)?;
            }
        }
        Query::Union { left, right, end, .. } => {
            query_read_tables(db, s, left, ctes)?;
            query_read_tables(db, s, right, ctes)?;
            for e in end_expressions(end) {
                expression_read_tables(db, s, &e, ctes)?;
            }
        }
        Query::Values { rows, end } => {
            for e in rows.iter().flatten().cloned().chain(end_expressions(end)) {
                expression_read_tables(db, s, &e, ctes)?;
            }
        }
        Query::With { recursive, ctes: list, body } => {
            let depth = ctes.len();
            for cte in list {
                if *recursive {
                    ctes.push(cte.name.clone());
                    query_read_tables(db, s, &cte.query, ctes)?;
                } else {
                    query_read_tables(db, s, &cte.query, ctes)?;
                    ctes.push(cte.name.clone());
                }
            }
            let r = query_read_tables(db, s, body, ctes);
            ctes.truncate(depth);
            r?;
        }
    }
    Ok(())
}

fn table_reference_read_tables(db: &Database, s: &SessionState, t: &TableReference, ctes: &mut Vec<String>) -> R<()> {
    match &t.primary {
        TablePrimary::Table(name) => {
            if name.schema.is_some() || !ctes.contains(&name.name) {
                super::query::table_filter(db, s, name, None)?;
            }
        }
        TablePrimary::Derived(q) => query_read_tables(db, s, q, ctes)?,
        TablePrimary::Nested(r) => table_reference_read_tables(db, s, r, ctes)?,
        TablePrimary::ArrayTable { args, .. }
        | TablePrimary::Function { args, .. }
        | TablePrimary::JavaTable { args, .. } => {
            for e in args {
                expression_read_tables(db, s, e, ctes)?;
            }
        }
        TablePrimary::Dual | TablePrimary::DualOrTable(_) | TablePrimary::DeltaTable { .. } => {}
    }
    for j in &t.joins {
        table_reference_read_tables(db, s, &j.table, ctes)?;
        if let Some(e) = &j.on {
            expression_read_tables(db, s, e, ctes)?;
        }
    }
    Ok(())
}

/// What `Parser.parseCreateTable` resolves while it reads, so that a statement that fails there never reaches
/// execution (and the power-off counter): the subqueries of the column expressions, the default and generated
/// expressions (optimized when set, so `default (1/0)` fails), and the tables the AS query reads. Its columns are
/// resolved by `CreateTable.update` (upstream TestPreparedStatement.testExecuteErrorTwice prepares
/// `CREATE TABLE BAD AS SELECT A` without error).
pub(super) fn prepare_create_table(db: &mut Database, s: &mut SessionState, c: &CreateTable) -> R<()> {
    resolve_read_tables(db, s, c)?;
    for d in &c.columns {
        if d.type_def.type_info.value_type != vt::UNKNOWN || d.type_def.domain.is_some() {
            column_from_def(db, s, d, true)?;
        }
    }
    if let Some(q) = &c.query {
        query_read_tables(db, s, q, &mut Vec::new())?;
    }
    Ok(())
}

/// `CreateTable.update()`.
pub(super) fn create_table(db: &mut Database, s: &mut SessionState, c: &CreateTable) -> R<i64> {
    let schema = schema_of(s, &c.schema);
    db.schema(&schema)?;
    resolve_read_tables(db, s, c)?;
    if db.find_table(&schema, &c.table_name).is_some()
        || db.find_view(&schema, &c.table_name).is_some()
        || db.find_matview(&schema, &c.table_name).is_some()
    {
        if c.if_not_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::TABLE_OR_VIEW_ALREADY_EXISTS_1, &[&c.table_name]));
    }
    let as_query = match &c.query {
        Some(q) => Some(super::query::prepare_query(db, s, q)?),
        None => None,
    };
    let mut columns = Vec::with_capacity(c.columns.len());
    match &as_query {
        // generateColumnsFromQuery: getColumnNameForView (the alias in the default mode) and the expression's type
        Some(q) if c.columns.is_empty() => {
            for rc in &q.columns[..q.visible] {
                columns.push(Column::new(&rc.label, rc.type_info.clone()));
            }
        }
        Some(q) if c.columns.len() != q.visible => {
            return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
        }
        Some(q) => {
            for (i, d) in c.columns.iter().enumerate() {
                if d.type_def.type_info.value_type == vt::UNKNOWN && d.type_def.domain.is_none() {
                    columns.push(Column::new(&d.name, q.columns[i].type_info.clone()));
                } else {
                    columns.push(column_from_def(db, s, d, true)?);
                }
            }
        }
        None => {
            for d in &c.columns {
                columns.push(column_from_def(db, s, d, true)?);
            }
        }
    }
    let identity: Vec<Option<(SequenceOptionsDef, bool)>> = match &as_query {
        Some(_) if c.columns.is_empty() => vec![None; columns.len()],
        // Column.setSequence: a SEQUENCE clause (in SYS) names an existing sequence and drops the identity options
        _ => c.columns.iter().map(|d| if d.sequence.is_some() { None } else { d.identity.clone() }).collect(),
    };
    // the sequences columns name (Parser.readSequence while parsing)
    let mut named_sequences: Vec<(usize, i32, bool)> = Vec::new();
    for (i, d) in c.columns.iter().enumerate() {
        if let Some((seq_schema, seq_name)) = &d.sequence {
            let seq_schema = seq_schema.clone().unwrap_or_else(|| s.current_schema.clone());
            let id = db
                .find_sequence(&seq_schema, seq_name)
                .ok_or_else(|| DbException::get(message::SEQUENCE_NOT_FOUND_1, &[seq_name]))?;
            named_sequences.push((i, id, d.identity.as_ref().is_some_and(|x| x.1)));
        }
    }
    // CommandWithColumns.addConstraintCommand: a second unnamed primary key over the same columns is dropped
    let elements = dedup_primary_keys(&c.constraints, &c.indexes)?;
    let constraints: Vec<AddConstraint> =
        elements.iter().filter_map(|e| if let TableElem::Constraint(k) = e { Some(k.clone()) } else { None }).collect();
    // changePrimaryKeysToNotNull
    if let Some(pk) = constraints.iter().find(|k| matches!(k.kind, ConstraintKind::PrimaryKey { .. })) {
        for col in columns.iter_mut() {
            if pk.columns.iter().flatten().any(|ic| ic.name == col.name) {
                col.nullable = false;
            }
        }
    }
    // Table.setColumns: a column name twice is DUPLICATE_COLUMN_NAME_1
    let mut seen = std::collections::HashSet::new();
    for col in &columns {
        if !seen.insert(col.name.as_str()) {
            return Err(DbException::get(message::DUPLICATE_COLUMN_NAME_1, &[&col.name]));
        }
    }
    for (i, col) in columns.iter_mut().enumerate() {
        col.column_id = i;
    }
    check_generated_columns(&columns)?;
    let id = db.object_id();
    // generateSequences: identity sequences get ids after the table and their SYS rows before it
    let mut sequences = Vec::new();
    for (i, ident) in identity.iter().enumerate() {
        let Some((options, always)) = ident else { continue };
        let seq_id = generate_identity_sequence(db, s, &schema, &columns[i], options)?;
        let seq = &db.sequences[&seq_id];
        let col = &mut columns[i];
        col.sequence = Some(seq_id);
        col.sequence_sql = Some((seq.sql(), seq.sequence_options_sql()));
        col.generated_always = *always;
        // Column.setSequence: removeNonIdentityProperties
        col.nullable = false;
        col.default_expression = None;
        col.on_update_expression = None;
        if db.mode.identity_columns_have_default_on_null {
            col.default_on_null = true;
        }
        sequences.push(seq_id);
    }
    for (i, seq_id, always) in named_sequences {
        let seq = &db.sequences[&seq_id];
        let col = &mut columns[i];
        col.sequence = Some(seq_id);
        col.sequence_sql = Some((seq.sql(), seq.sequence_options_sql()));
        col.generated_always = always;
        col.nullable = false;
        col.default_expression = None;
        col.on_update_expression = None;
        sequences.push(seq_id);
    }
    // CreateTable.update: tables of an in-memory database keep no persistent indexes
    let persist_indexes = c.persist_indexes && db.persistent;
    let table = new_table(db, id, &schema, &c.table_name, columns, persist_indexes, c.persist_data)?;
    let mut table = table;
    table.comment = c.comment.clone();
    table.sequences = sequences;
    table.global_temporary = c.temporary && c.global_temporary;
    if c.temporary && !c.global_temporary {
        // CreateTable.update: ON COMMIT applies to a session temporary table only
        table.on_commit_drop = c.on_commit_drop;
        table.on_commit_truncate = c.on_commit_truncate;
    }
    db.tables.insert(id, table);
    let tx = s.transaction(db)?;
    if c.temporary && !c.global_temporary {
        // CreateTable.update: a local temporary table goes to the session (`session.addLocalTempTable`), not the schema
        db.add_local_temp_table(s.id, id);
    } else {
        if db.table(id).global_temporary {
            // Database.addMeta: a temporary table has no SYS row, so it is gone when the database is reopened
            db.temp_object_ids.insert(id);
        }
        db.add_schema_object(tx, ObjectRef::Table(id))?;
    }
    let r = (|| -> R<()> {
        // Column.prepareExpressions, after the table is added (its meta keeps the expressions as written)
        for i in 0..db.table(id).columns.len() {
            if db.table(id).columns[i].is_generated() {
                let e = db.table(id).columns[i].default_expression.clone().expect("generated expression");
                let e = optimize_generated(db, s, id, &e)?;
                db.table_mut(id).columns[i].default_expression = Some(e);
            }
        }
        // constraintCommands, in source order: constraints and the MySQL modes' KEY / INDEX definitions
        for e in &elements {
            match e {
                TableElem::Constraint(k) => {
                    add_constraint(db, s, k, id)?;
                }
                TableElem::Index(i) => {
                    create_index(db, s, &CreateIndex { schema: Some(schema.clone()), ..i.clone() })?;
                }
            }
        }
        // CreateTable.update: a table that depends on one with a higher id would not reopen (ids are reused, so
        // dropping and recreating a table can put it below the table its check constraint reads)
        for o in super::view::table_dependencies(db, s, id) {
            let other = match o {
                ObjectRef::Table(t) if t != id => t,
                ObjectRef::View(v) => v,
                _ => continue,
            };
            if other > id {
                return Err(DbException::get(
                    message::FEATURE_NOT_SUPPORTED_1,
                    &[&format!(
                        "Table depends on another table with a higher ID: {}, this is currently not supported, as it would prevent the database from being re-opened",
                        super::view::trace_sql(db, o)
                    )],
                ));
            }
        }
        // insertAsData
        if let Some(q) = as_query.as_ref().filter(|_| !c.with_no_data) {
            // CreateTable.insertAsData: SYS is unlocked for the insert (a table with identity sequences locks it
            // again afterwards); a local temporary table never locked it
            let session_temporary = c.temporary && !c.global_temporary;
            if !session_temporary {
                let tx = s.transaction(db)?;
                db.unlock_meta(tx);
            }
            let params = COMMAND_PARAMS.with(|p| p.borrow().clone());
            let rows = super::query::run_select(db, s, q, &params)?.rows;
            super::dml::insert_rows(db, s, id, rows)?;
            if !session_temporary && !db.table(id).sequences.is_empty() {
                let tx = s.transaction(db)?;
                db.lock_meta(tx)?;
            }
        }
        Ok(())
    })();
    if let Err(e) = r {
        // CreateTable.update's catch: `db.checkPowerOff()` first (one more count; the simulated power failure ends the
        // call with DATABASE_IS_CLOSED before the table is removed)
        #[cfg(feature = "fault-injection")]
        if db.power_off_tripped() {
            return Err(DbException::get(message::DATABASE_IS_CLOSED, &[]));
        }
        let tx = s.transaction(db)?;
        let mut release = Vec::new();
        db.remove_schema_object(tx, ObjectRef::Table(id), &mut release)?;
        s.ids_to_release.extend(release);
        // CreateTable.update: `if (!transactional) session.commit(true)`
        if !c.transactional {
            s.commit(db, true)?;
        }
        return Err(e);
    }
    Ok(0)
}

/// `CommandWithColumns.setPrimaryKey`: keeps one primary key definition.
/// An entry of `constraintCommands`.
#[derive(Clone)]
enum TableElem {
    Constraint(AddConstraint),
    Index(CreateIndex),
}

/// The constraints and index definitions of a table in source order (`slot` = constraints defined before an index).
fn interleave(constraints: &[AddConstraint], indexes: &[(usize, CreateIndex)]) -> Vec<TableElem> {
    let mut out = Vec::new();
    let mut next = indexes.iter().peekable();
    for (n, k) in constraints.iter().enumerate() {
        while let Some((_, i)) = next.next_if(|(slot, _)| *slot <= n) {
            out.push(TableElem::Index(i.clone()));
        }
        out.push(TableElem::Constraint(k.clone()));
    }
    out.extend(next.map(|(_, i)| TableElem::Index(i.clone())));
    out
}

fn dedup_primary_keys(constraints: &[AddConstraint], indexes: &[(usize, CreateIndex)]) -> R<Vec<TableElem>> {
    let mut out: Vec<TableElem> = Vec::new();
    let mut pk: Option<usize> = None;
    for e in interleave(constraints, indexes) {
        let TableElem::Constraint(k) = &e else {
            out.push(e);
            continue;
        };
        if matches!(k.kind, ConstraintKind::PrimaryKey { .. }) {
            if let Some(i) = pk {
                let TableElem::Constraint(old) = &out[i] else { unreachable!("pk slot holds a constraint") };
                let names =
                    |c: &AddConstraint| -> Vec<String> { c.columns.iter().flatten().map(|x| x.name.clone()).collect() };
                if names(old) != names(k) {
                    return Err(DbException::get(message::SECOND_PRIMARY_KEY, &[]));
                }
                if old.constraint_name.is_some() {
                    continue;
                }
                out.remove(i);
            }
            pk = Some(out.len());
        }
        out.push(e);
    }
    Ok(out)
}

/// `Schema.createTable(data)` → `new MVTable(data, store)`: the table object with its row map.
fn new_table(
    db: &mut Database,
    id: i32,
    schema: &str,
    name: &str,
    columns: Vec<Column>,
    persist_indexes: bool,
    persist_data: bool,
) -> R<Table> {
    // Table.setColumns: Constants.MAX_COLUMNS
    if columns.len() > 16384 {
        return Err(DbException::get(message::TOO_MANY_COLUMNS_1, &["16384"]));
    }
    let map = db.create_row_map(id, columns.len(), persist_data)?;
    // MVPrimaryIndex: lastKey is the map's last key (rows of an opened database)
    let last_key = db.map_last_long_key(map)?;
    Ok(Table {
        id,
        schema: schema.to_string(),
        name: name.to_string(),
        columns,
        persist_indexes,
        persist_data,
        comment: None,
        indexes: Vec::new(),
        constraints: Vec::new(),
        sequences: Vec::new(),
        primary: PrimaryIndex { map, main_index_column: None, last_key },
        check_foreign_key_constraints: true,
        global_temporary: false,
        on_commit_drop: false,
        on_commit_truncate: false,
    })
}

/// `CreateIndex.update()`.
fn create_index(db: &mut Database, s: &mut SessionState, c: &CreateIndex) -> R<i64> {
    let schema = schema_of(s, &c.schema);
    db.schema(&schema)?;
    let Some(table) = db.find_table(&schema, &c.table_name) else {
        if c.if_table_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[&c.table_name]));
    };
    if let Some(n) = &c.index_name {
        if db.find_index(&schema, n).is_some() {
            if c.if_not_exists {
                return Ok(0);
            }
            return Err(DbException::get(message::INDEX_ALREADY_EXISTS_1, &[n]));
        }
    }
    db.lock_exclusive(s.id, table)?;
    let persistent = db.table(table).persist_indexes;
    let id = db.object_id();
    let table_name = db.table(table).name.clone();
    let name = match &c.index_name {
        Some(n) => n.clone(),
        None => {
            let prefix = if c.primary_key { "PRIMARY_KEY_" } else { "INDEX_" };
            db.unique_index_name(&schema, &table_name, prefix)
        }
    };
    let index_type = if c.primary_key {
        if db.find_primary_key(table).is_some() {
            return Err(DbException::get(message::SECOND_PRIMARY_KEY, &[]));
        }
        IndexType::primary_key(persistent, c.hash)
    } else if c.unique_column_count > 0 {
        IndexType::unique(persistent, c.hash, c.unique_column_count, c.unique.unwrap_or(NullsDistinct::Distinct))
    } else {
        IndexType::non_unique(persistent, c.hash, c.spatial)
    };
    let cols = map_columns(db, table, &c.columns)?;
    let tx = s.transaction(db)?;
    db.table_add_index(tx, table, &name, id, cols, c.unique_column_count, index_type, c.comment.clone())?;
    Ok(0)
}

/// `AlterTableAddConstraint.update(table)` / `tryUpdate(table)`.
pub(crate) fn add_constraint(db: &mut Database, s: &mut SessionState, c: &AddConstraint, table: i32) -> R<i64> {
    let schema = schema_of(s, &c.schema);
    let mut constraint_name = c.constraint_name.clone();
    if let Some(n) = &constraint_name {
        if db.find_constraint(&schema, n).is_some() {
            if c.if_not_exists {
                return Ok(0);
            }
            return Err(DbException::get(message::CONSTRAINT_ALREADY_EXISTS_1, &[n]));
        }
    }
    db.lock_exclusive(s.id, table)?;
    let mut created_indexes: Vec<i32> = Vec::new();
    let mut created_unique: Option<i32> = None;
    let r =
        try_add_constraint(db, s, c, table, &schema, &mut constraint_name, &mut created_indexes, &mut created_unique);
    if let Some(n) = &constraint_name {
        db.free_unique_name(n);
    }
    match r {
        Ok(()) => Ok(0),
        Err(e) => {
            let tx = s.transaction(db)?;
            let mut release = Vec::new();
            if let Some(u) = created_unique {
                if let Some(index) = db.constraints.get(&u).and_then(Constraint::index) {
                    created_indexes.retain(|&i| i != index);
                }
                if db.constraints.contains_key(&u) {
                    db.remove_schema_object(tx, ObjectRef::Constraint(u), &mut release)?;
                }
            }
            for i in created_indexes {
                if db.indexes.contains_key(&i) {
                    db.remove_schema_object(tx, ObjectRef::Index(i), &mut release)?;
                }
            }
            s.ids_to_release.extend(release);
            Err(e)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn try_add_constraint(
    db: &mut Database,
    s: &mut SessionState,
    c: &AddConstraint,
    table: i32,
    schema: &str,
    constraint_name: &mut Option<String>,
    created_indexes: &mut Vec<i32>,
    created_unique: &mut Option<i32>,
) -> R<()> {
    let tx = s.transaction(db)?;
    let table_name = db.table(table).name.clone();
    let table_schema = db.table(table).schema.clone();
    let generate_name = |db: &mut Database, name: &mut Option<String>| -> String {
        if name.is_none() {
            *name = Some(db.unique_constraint_name(schema, &table_name));
        }
        name.clone().unwrap()
    };
    let constraint = match &c.kind {
        ConstraintKind::PrimaryKey { hash } => {
            let index_columns = map_columns(db, table, c.columns.as_deref().unwrap_or(&[]))?;
            let existing = db.find_primary_key(table);
            if db.table(table).constraints.iter().any(|x| db.constraints[x].is_primary_key()) {
                return Err(DbException::get(message::SECOND_PRIMARY_KEY, &[]));
            }
            let index_id = match existing {
                Some(index) => {
                    let pk_cols: Vec<usize> = db.indexes[&index].columns.iter().map(|x| x.column_id).collect();
                    let new_cols: Vec<usize> = index_columns.iter().map(|x| x.column_id).collect();
                    if pk_cols != new_cols {
                        return Err(DbException::get(message::SECOND_PRIMARY_KEY, &[]));
                    }
                    index
                }
                None => {
                    let persistent = db.table(table).persist_indexes;
                    let index_type = IndexType::primary_key(persistent, *hash);
                    let index_name = db.unique_index_name(&table_schema, &table_name, "PRIMARY_KEY_");
                    let index_id = db.allocate_object_id();
                    let n = index_columns.len();
                    let r = db.table_add_index(
                        tx,
                        table,
                        &index_name,
                        index_id,
                        index_columns.clone(),
                        n,
                        index_type,
                        None,
                    );
                    db.free_unique_name(&index_name);
                    r?
                }
            };
            db.indexes.get_mut(&index_id).unwrap().index_type.belongs_to_constraint = true;
            let id = db.object_id();
            let name = generate_name(db, constraint_name);
            Constraint {
                id,
                schema: schema.to_string(),
                name,
                table_id: table,
                columns: index_columns,
                kind: crate::schema::ConstraintKind::Unique {
                    primary_key: true,
                    nulls_distinct: NullsDistinct::Distinct,
                    index: index_id,
                    index_owner: true,
                },
                comment: c.comment.clone(),
            }
        }
        ConstraintKind::Unique { nulls_distinct } => {
            let index_columns = match &c.columns {
                None => {
                    let t = db.table(table);
                    let list: Vec<IndexColumn> = t
                        .columns
                        .iter()
                        .filter(|col| col.visible)
                        .map(|col| IndexColumn {
                            column_name: col.name.clone(),
                            column_id: col.column_id,
                            sort_type: 0,
                        })
                        .collect();
                    if list.is_empty() {
                        return Err(DbException::get(
                            message::SYNTAX_ERROR_1,
                            &["UNIQUE(VALUE) on table without columns"],
                        ));
                    }
                    list
                }
                Some(cols) => map_columns(db, table, cols)?,
            };
            let index = c.index.as_ref().and_then(|n| db.find_index(schema, n));
            create_unique_constraint(
                db,
                s,
                table,
                index,
                index_columns,
                false,
                Some(*nulls_distinct),
                schema,
                constraint_name,
                created_indexes,
                &c.comment,
            )?
        }
        ConstraintKind::Check(e) => {
            // Expression.optimize with the table's filter (ConstraintCheck.setExpression): subqueries keep their
            // plan SQL
            let mut e = e.clone();
            let t = db.table(table);
            let filters = [super::query::Filter {
                table_id: Some(t.id),
                alias: t.name.clone(),
                schema: t.schema.clone(),
                ..super::query::Filter::dual()
            }];
            super::query::plan_stored_queries(db, s, &filters, &mut e)?;
            let e = &e;
            if !crate::expression::sql::renders(e) {
                return Err(DbException::unsupported("CHECK constraints with this expression"));
            }
            let id = db.object_id();
            let name = generate_name(db, constraint_name);
            let k = Constraint {
                id,
                schema: schema.to_string(),
                name,
                table_id: table,
                columns: Vec::new(),
                kind: crate::schema::ConstraintKind::Check { expression: e.clone() },
                comment: c.comment.clone(),
            };
            // mapColumns + optimize: the expression is resolved against the table once
            let (_, resolved) = super::dml::resolve_check(db, s, &k)?;
            db.check_exprs.insert(k.id, (db.modification_meta_id() + 1, resolved));
            if c.check_existing {
                // ConstraintCheck.checkExistingData
                let tx = s.transaction(db)?;
                for row in db.table_rows(tx, table)? {
                    if super::dml::check_value(db, s, &k, &row)? == Some(false) {
                        return Err(DbException::get(message::CHECK_CONSTRAINT_VIOLATED_1, &[&k.name]));
                    }
                }
            }
            k
        }
        ConstraintKind::Referential { ref_schema, ref_table, ref_columns, ref_index, delete_action, update_action } => {
            let ref_schema = ref_schema.clone().unwrap_or_else(|| schema.to_string());
            let ref_table_id = match ref_table {
                None => table,
                Some(n) => match db.find_table(&ref_schema, n) {
                    Some(t) => t,
                    // TableView.canReference() is false
                    None if db.schemas.get(&ref_schema).is_some_and(|sc| sc.views.contains_key(n)) => {
                        return Err(DbException::get(
                            message::FEATURE_NOT_SUPPORTED_1,
                            &[&format!("Reference {ref_schema}.{n}")],
                        ));
                    }
                    None => return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[n])),
                },
            };
            let index_columns = map_columns(db, table, c.columns.as_deref().unwrap_or(&[]))?;
            let ref_index_columns = match ref_columns {
                None => {
                    let pk = db
                        .find_primary_key(ref_table_id)
                        .ok_or_else(|| DbException::get(message::INDEX_NOT_FOUND_1, &["PRIMARY_KEY_"]))?;
                    db.indexes[&pk].columns.clone()
                }
                Some(cols) => map_columns(db, ref_table_id, cols)?,
            };
            if ref_index_columns.len() != index_columns.len() {
                return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
            }
            use crate::command::ast::ConstraintAction as CA;
            for ic in &index_columns {
                let col = &db.table(table).columns[ic.column_id];
                if col.generated_always {
                    let t = db.table(table);
                    let name = format!(
                        "{}.{}.{}",
                        super::query::quote_if_required(&t.schema),
                        super::query::quote_if_required(&t.name),
                        super::query::quote_if_required(&col.name)
                    );
                    if matches!(delete_action, CA::SetDefault | CA::SetNull) {
                        let a = format!("ON DELETE {}", crate::schema::action_sql(*delete_action));
                        return Err(DbException::get(
                            message::GENERATED_COLUMN_CANNOT_BE_UPDATABLE_BY_CONSTRAINT_2,
                            &[&name, &a],
                        ));
                    }
                    if matches!(update_action, CA::Cascade | CA::SetDefault | CA::SetNull) {
                        let a = format!("ON UPDATE {}", crate::schema::action_sql(*update_action));
                        return Err(DbException::get(
                            message::GENERATED_COLUMN_CANNOT_BE_UPDATABLE_BY_CONSTRAINT_2,
                            &[&name, &a],
                        ));
                    }
                }
            }
            // DataType.areStableComparable
            for (a, b) in index_columns.iter().zip(&ref_index_columns) {
                let (c1, c2) = (&db.table(table).columns[a.column_id], &db.table(ref_table_id).columns[b.column_id]);
                if !stable_comparable(&c1.type_info, &c2.type_info) {
                    return Err(DbException::get(
                        message::UNCOMPARABLE_REFERENCED_COLUMN_2,
                        &[&c1.get_create_sql(false), &c2.get_create_sql(false)],
                    ));
                }
            }
            let unique = get_unique_constraint(db, ref_table_id, &ref_index_columns);
            if unique.is_none() && !db.mode.create_unique_constraint_for_referenced_columns {
                let mut cols = String::from("PRIMARY KEY | UNIQUE (");
                cols.push_str(&ref_index_columns.iter().map(|x| x.column_name.clone()).collect::<Vec<_>>().join(", "));
                cols.push(')');
                return Err(DbException::get(message::CONSTRAINT_NOT_FOUND_1, &[&cols]));
            }
            let mut is_owner = false;
            let given = c.index.as_ref().and_then(|n| db.find_index(schema, n));
            let index_id = match given {
                Some(i) if can_use_index(db, i, table, &index_columns, None) => {
                    is_owner = true;
                    db.indexes.get_mut(&i).unwrap().index_type.belongs_to_constraint = true;
                    i
                }
                _ => match get_index(db, table, &index_columns, None) {
                    Some(i) => i,
                    None => {
                        is_owner = true;
                        create_index_for_constraint(
                            db,
                            s,
                            table,
                            &index_columns,
                            None,
                            constraint_name,
                            created_indexes,
                        )?
                    }
                },
            };
            let id = db.object_id();
            let name = generate_name(db, constraint_name);
            let unique = match unique {
                Some(u) => u,
                None => {
                    // createUniqueConstraint(refTable, refIndex, refIndexColumns, true) + addConstraintToTable
                    let given = ref_index.as_ref().and_then(|n| db.find_index(&ref_schema, n));
                    let u = create_unique_constraint(
                        db,
                        s,
                        ref_table_id,
                        given,
                        ref_index_columns.clone(),
                        true,
                        None,
                        schema,
                        constraint_name,
                        created_indexes,
                        &None,
                    )?;
                    let uid = u.id;
                    db.constraints.insert(uid, u);
                    let tx = s.transaction(db)?;
                    db.add_schema_object(tx, ObjectRef::Constraint(uid))?;
                    db.table_mut(ref_table_id).constraints.push(uid);
                    *created_unique = Some(uid);
                    uid
                }
            };
            let k = Constraint {
                id,
                schema: schema.to_string(),
                name,
                table_id: table,
                columns: index_columns,
                kind: crate::schema::ConstraintKind::Referential {
                    ref_table: ref_table_id,
                    ref_columns: ref_index_columns,
                    index: index_id,
                    index_owner: is_owner,
                    ref_constraint: unique,
                    delete_action: *delete_action,
                    update_action: *update_action,
                },
                comment: c.comment.clone(),
            };
            if c.check_existing {
                check_referential_existing_data(db, s, &k)?;
            }
            db.table_mut(ref_table_id).constraints.push(id);
            let _ = created_unique;
            k
        }
    };
    let id = constraint.id;
    let table_id = constraint.table_id;
    db.constraints.insert(id, constraint);
    let tx = s.transaction(db)?;
    db.add_schema_object(tx, ObjectRef::Constraint(id))?;
    let t = db.table_mut(table_id);
    if !t.constraints.contains(&id) {
        t.constraints.push(id);
    }
    Ok(())
}

/// `ConstraintReferential.checkExistingData`: every row's key must exist in the referenced table.
fn check_referential_existing_data(db: &mut Database, s: &mut SessionState, k: &Constraint) -> R<()> {
    let crate::schema::ConstraintKind::Referential { ref_table, ref_columns, .. } = &k.kind else { return Ok(()) };
    if db.starting {
        return Ok(());
    }
    // preparing the check query compares C.<column> = P.<ref column> (Comparison.optimize: checkComparable)
    for (c, rc) in k.columns.iter().zip(ref_columns) {
        let t1 = &db.table(k.table_id).columns[c.column_id].type_info;
        let t2 = &db.table(*ref_table).columns[rc.column_id].type_info;
        crate::value::ops::check_comparable(t1, t2)?;
    }
    let tx = s.transaction(db)?;
    let rows = db.table_rows(tx, k.table_id)?;
    if rows.is_empty() {
        return Ok(());
    }
    let refs = db.table_rows(tx, *ref_table)?;
    for row in rows {
        let key: Vec<Value> =
            k.columns.iter().map(|c| row.values.get(c.column_id).cloned().flatten().unwrap_or(Value::Null)).collect();
        if key.iter().any(Value::is_null) {
            continue;
        }
        let found = refs.iter().any(|r| {
            ref_columns.iter().zip(&key).all(|(rc, v)| {
                let rv = r.values.get(rc.column_id).cloned().flatten().unwrap_or(Value::Null);
                crate::value::ops::compare(&rv, v).map(|o| o.is_eq()).unwrap_or(false)
            })
        });
        if !found {
            return Err(DbException::get(
                message::REFERENTIAL_INTEGRITY_VIOLATED_PARENT_MISSING_1,
                &[&super::dml::referential_description(db, k)],
            ));
        }
    }
    Ok(())
}

/// `AlterTableAddConstraint.createUniqueConstraint`.
#[allow(clippy::too_many_arguments)]
fn create_unique_constraint(
    db: &mut Database,
    s: &mut SessionState,
    table: i32,
    index: Option<i32>,
    index_columns: Vec<IndexColumn>,
    for_foreign_key: bool,
    nulls_distinct: Option<NullsDistinct>,
    schema: &str,
    constraint_name: &mut Option<String>,
    created_indexes: &mut Vec<i32>,
    comment: &Option<String>,
) -> R<Constraint> {
    let mut is_owner = false;
    let mut need = nulls_distinct.unwrap_or(NullsDistinct::Distinct);
    let index_id = match index {
        Some(i) if can_use_index(db, i, table, &index_columns, Some(need)) => {
            is_owner = true;
            db.indexes.get_mut(&i).unwrap().index_type.belongs_to_constraint = true;
            i
        }
        _ => match get_index(db, table, &index_columns, Some(need)) {
            Some(i) => i,
            None => {
                is_owner = true;
                create_index_for_constraint(
                    db,
                    s,
                    table,
                    &index_columns,
                    Some(nulls_distinct.unwrap_or(NullsDistinct::Distinct)),
                    constraint_name,
                    created_indexes,
                )?
            }
        },
    };
    let table_schema = db.table(table).schema.clone();
    let table_name = db.table(table).name.clone();
    let (id, name) = if for_foreign_key {
        let id = db.allocate_object_id();
        if let Some(n) = constraint_name.as_deref() {
            db.reserve_unique_name(n);
        }
        let name = db.unique_constraint_name(&table_schema, &table_name);
        if let Some(n) = constraint_name.as_deref() {
            db.free_unique_name(n);
        }
        (id, name)
    } else {
        let id = db.object_id();
        if constraint_name.is_none() {
            *constraint_name = Some(db.unique_constraint_name(schema, &table_name));
        }
        (id, constraint_name.clone().unwrap())
    };
    if index_columns.len() == 1 && need == NullsDistinct::AllDistinct {
        need = NullsDistinct::Distinct;
    }
    Ok(Constraint {
        id,
        schema: table_schema,
        name,
        table_id: table,
        columns: index_columns,
        kind: crate::schema::ConstraintKind::Unique {
            primary_key: false,
            nulls_distinct: need,
            index: index_id,
            index_owner: is_owner,
        },
        comment: comment.clone(),
    })
}

/// `AlterTableAddConstraint.createIndex(table, cols, nullsDistinct)`.
fn create_index_for_constraint(
    db: &mut Database,
    s: &mut SessionState,
    table: i32,
    cols: &[IndexColumn],
    nulls_distinct: Option<NullsDistinct>,
    constraint_name: &Option<String>,
    created_indexes: &mut Vec<i32>,
) -> R<i32> {
    let index_id = db.allocate_object_id();
    let persistent = db.table(table).persist_indexes;
    let mut index_type = match nulls_distinct {
        Some(nd) => IndexType::unique(persistent, false, cols.len(), nd),
        None => IndexType::non_unique(persistent, false, false),
    };
    index_type.belongs_to_constraint = true;
    let prefix = constraint_name.clone().unwrap_or_else(|| "CONSTRAINT".to_string());
    let table_schema = db.table(table).schema.clone();
    let table_name = db.table(table).name.clone();
    let index_name = db.unique_index_name(&table_schema, &table_name, &format!("{prefix}_INDEX_"));
    let tx = s.transaction(db)?;
    let unique_count = if nulls_distinct.is_some() { cols.len() } else { 0 };
    let r = db.table_add_index(tx, table, &index_name, index_id, cols.to_vec(), unique_count, index_type, None);
    db.free_unique_name(&index_name);
    let id = r?;
    created_indexes.push(id);
    Ok(id)
}

/// `AlterTableAddConstraint.getUniqueConstraint(table, cols)`.
fn get_unique_constraint(db: &Database, table: i32, cols: &[IndexColumn]) -> Option<i32> {
    for &c in &db.table(table).constraints {
        let k = &db.constraints[&c];
        if k.table_id == table && k.is_unique() {
            if let Some(i) = k.index() {
                if can_use_index(db, i, table, cols, Some(NullsDistinct::Distinct)) {
                    return Some(c);
                }
            }
        }
    }
    None
}

/// `AlterTableAddConstraint.getIndex(table, cols, nullsDistinct)`.
fn get_index(db: &Database, table: i32, cols: &[IndexColumn], nulls_distinct: Option<NullsDistinct>) -> Option<i32> {
    let mut best: Option<i32> = None;
    for &i in &db.table(table).indexes {
        if can_use_index(db, i, table, cols, nulls_distinct)
            && best.is_none_or(|b| db.indexes[&i].columns.len() < db.indexes[&b].columns.len())
        {
            best = Some(i);
        }
    }
    best
}

fn nulls_distinct_rank(nd: NullsDistinct) -> i32 {
    match nd {
        NullsDistinct::Distinct => 0,
        NullsDistinct::AllDistinct => 1,
        NullsDistinct::NotDistinct => 2,
    }
}

/// `AlterTableAddConstraint.canUseIndex(index, table, cols, nullsDistinct)`.
fn can_use_index(
    db: &Database,
    index_id: i32,
    table: i32,
    cols: &[IndexColumn],
    nulls_distinct: Option<NullsDistinct>,
) -> bool {
    let index = &db.indexes[&index_id];
    if index.table_id != table {
        return false;
    }
    let allowed = match nulls_distinct {
        Some(nd) => {
            let allowed = index.unique_column_count;
            if allowed != cols.len() {
                return false;
            }
            match index.index_type.effective_nulls_distinct() {
                None => return false,
                Some(e) if nulls_distinct_rank(e) < nulls_distinct_rank(nd) => return false,
                _ => {}
            }
            allowed
        }
        None => {
            if index.columns.len() != cols.len() {
                return false;
            }
            index.columns.len()
        }
    };
    cols.iter().all(|c| index.column_position(c.column_id).is_some_and(|p| p < allowed))
}

/// `AlterTableDropConstraint.update(table)`.
fn drop_constraint(
    db: &mut Database,
    s: &mut SessionState,
    schema: &str,
    table: i32,
    name: &str,
    if_exists: bool,
    drop_action: Option<ConstraintAction>,
) -> R<i64> {
    let c = db.find_constraint(schema, name);
    let Some(c) = c.filter(|c| db.constraints[c].table_id == table) else {
        if !if_exists {
            return Err(DbException::get(message::CONSTRAINT_NOT_FOUND_1, &[name]));
        }
        return Ok(0);
    };
    let action = drop_action.unwrap_or(db.db_settings.default_drop_action());
    if db.constraints[&c].is_unique() && action == ConstraintAction::Restrict {
        for &o in &db.table(table).constraints {
            if db.constraints[&o].referenced_constraint() == Some(c) {
                return Err(DbException::get(
                    message::CONSTRAINT_IS_USED_BY_CONSTRAINT_2,
                    &[&constraint_trace_sql(db, c), &constraint_trace_sql(db, o)],
                ));
            }
        }
    }
    let tx = s.transaction(db)?;
    let mut release = Vec::new();
    db.remove_schema_object(tx, ObjectRef::Constraint(c), &mut release)?;
    s.ids_to_release.extend(release);
    Ok(0)
}

/// `Constraint.getTraceSQL()`: `SCHEMA.NAME`, quoted only where required.
fn constraint_trace_sql(db: &Database, id: i32) -> String {
    let c = &db.constraints[&id];
    format!("{}.{}", super::query::quote_if_required(&c.schema), super::query::quote_if_required(&c.name))
}

/// `DropIndex.update()`.
fn drop_index(db: &mut Database, s: &mut SessionState, schema: &str, name: &str, if_exists: bool) -> R<i64> {
    let Some(index) = db.find_index(schema, name) else {
        if !if_exists {
            return Err(DbException::get(message::INDEX_NOT_FOUND_1, &[name]));
        }
        return Ok(0);
    };
    let table = db.indexes[&index].table_id;
    let mut pk_constraint = None;
    for &c in &db.table(table).constraints {
        let k = &db.constraints[&c];
        if k.uses_index(index) {
            if k.is_primary_key() {
                for &o in &db.table(table).constraints {
                    if db.constraints[&o].referenced_constraint() == Some(c) {
                        return Err(DbException::get(message::INDEX_BELONGS_TO_CONSTRAINT_2, &[name, &k.name]));
                    }
                }
                pk_constraint = Some(c);
            } else {
                return Err(DbException::get(message::INDEX_BELONGS_TO_CONSTRAINT_2, &[name, &k.name]));
            }
        }
    }
    let tx = s.transaction(db)?;
    let mut release = Vec::new();
    match pk_constraint {
        Some(c) => db.remove_schema_object(tx, ObjectRef::Constraint(c), &mut release)?,
        None => db.remove_schema_object(tx, ObjectRef::Index(index), &mut release)?,
    }
    s.ids_to_release.extend(release);
    Ok(0)
}

/// `DropTable.update()`.
fn drop_table(
    db: &mut Database,
    s: &mut SessionState,
    tables: &[TableName],
    if_exists: bool,
    drop_action: Option<ConstraintAction>,
) -> R<i64> {
    let action = drop_action.unwrap_or(db.db_settings.default_drop_action());
    let mut to_drop = Vec::new();
    let mut views_to_drop = Vec::new();
    for t in tables {
        let schema = schema_of(s, &t.schema);
        // the parser's getSchema(): a schema that does not exist is an error even under IF EXISTS
        if t.schema.is_some()
            && !db.schemas.contains_key(&schema)
            && schema != crate::command::information_schema::schema_name()
        {
            return Err(DbException::get(message::SCHEMA_NOT_FOUND_1, &[&schema]));
        }
        if let Some(v) = db.find_view(&schema, &t.name) {
            views_to_drop.push(v);
            continue;
        }
        // DropTable.prepareDrop: MetaTable.canDrop is false
        if is_meta_table(db, &schema, &t.name) {
            return Err(DbException::get(message::CANNOT_DROP_TABLE_1, &[&t.name]));
        }
        match db.find_table(&schema, &t.name) {
            None => {
                if !if_exists {
                    return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[&t.name]));
                }
            }
            Some(id) => to_drop.push(id),
        }
    }
    if to_drop.is_empty() && views_to_drop.is_empty() {
        return Ok(0);
    }
    if action == ConstraintAction::Restrict {
        for &v in &views_to_drop {
            let deps: Vec<String> = super::view::dependent_views(db, s, ObjectRef::View(v))
                .into_iter()
                .filter(|d| !views_to_drop.contains(d))
                .map(|d| db.views[&d].name.clone())
                .collect();
            if !deps.is_empty() {
                return Err(DbException::get(message::CANNOT_DROP_2, &[&db.views[&v].name, &deps.join(", ")]));
            }
        }
        for &t in &to_drop {
            let mut deps: Vec<String> = super::view::dependent_views(db, s, ObjectRef::Table(t))
                .into_iter()
                .filter(|d| !views_to_drop.contains(d))
                .map(|d| db.views[&d].name.clone())
                .collect();
            // Table.getDependentMaterializedViews: the views that read the table keep it
            deps.extend(
                super::matview::dependent_matviews(db, s, ObjectRef::Table(t))
                    .into_iter()
                    .map(|k| db.synonyms[&k].name.clone()),
            );
            deps.extend(
                db.table(t)
                    .constraints
                    .iter()
                    .filter(|c| !to_drop.contains(&db.constraints[c].table_id))
                    .map(|c| db.constraints[c].name.clone()),
            );
            if !deps.is_empty() {
                // String.join(", ", new HashSet<>(dependencies))
                let deps = crate::util::jstring::hash_set_order(deps);
                return Err(DbException::get(message::CANNOT_DROP_2, &[&db.table(t).name, &deps.join(", ")]));
            }
        }
    }
    // Database.removeSchemaObject: the underlying table of a materialized view is a table the view depends on
    if super::matview::restrict(action) {
        for &t in &to_drop {
            if let Some(k) = super::matview::view_of_table(db, t) {
                return Err(DbException::get(
                    message::CANNOT_DROP_2,
                    &[&super::view::trace_sql(db, ObjectRef::Table(t)), &super::matview::trace_sql(db, k)],
                ));
            }
        }
    }
    // DropTable.prepareDrop: each table locked exclusively before anything is dropped
    for &t in &to_drop {
        db.lock_exclusive(s.id, t)?;
    }
    for t in tables {
        let schema = schema_of(s, &t.schema);
        if let Some(v) = db.find_view(&schema, &t.name) {
            super::view::remove_view_checked(db, s, v)?;
            continue;
        }
        if let Some(id) = db.find_table(&schema, &t.name) {
            // Database.removeSchemaObject: a table that depends on this one (Database.getDependentTable) keeps it
            super::view::check_dependent_table(db, s, ObjectRef::Table(id))?;
            // Table.removeChildrenAndResources: the dependent views go first; one that fails its own check fails
            // the statement after the table has left the schema, so the table is removed all the same
            let mut r = Ok(());
            for v in super::view::dependent_views(db, s, ObjectRef::Table(id)) {
                if db.views.contains_key(&v) {
                    r = super::view::remove_view_checked(db, s, v);
                    if r.is_err() {
                        break;
                    }
                }
            }
            let tx = s.transaction(db)?;
            let mut release = Vec::new();
            db.remove_schema_object(tx, ObjectRef::Table(id), &mut release)?;
            s.ids_to_release.extend(release);
            r?;
        }
    }
    Ok(0)
}

/// `SetComment.update()`: tables, views, columns, indexes, constraints and users keep the comment in their own
/// SQL; schemas, sequences and domains get a `Comment` object.
fn set_comment(
    db: &mut Database,
    s: &mut SessionState,
    object_type: i32,
    schema: &Option<String>,
    name: &str,
    column: Option<&str>,
    expression: &Expression,
) -> R<i64> {
    use crate::schema::object_type as ot;
    let schema = schema_of(s, schema);
    let ex = super::query::Scope { db, filters: &[], aggregates: None, session: Some(s) }.resolve(expression)?;
    let text = super::query::fold(&ex)?.get_string().filter(|t| !t.is_empty());
    let tx = s.transaction(db)?;
    let mut comment_object =
        |db: &mut Database, type_name: &'static str, quoted_name: String, text: Option<String>| -> R<()> {
            let mut release = Vec::new();
            match (db.find_comment(type_name, &quoted_name), text) {
                (None, None) => {}
                (None, Some(text)) => {
                    let id = db.object_id();
                    db.comments.insert(id, crate::schema::Comment { id, type_name, quoted_name, text });
                    db.add_meta(tx, ObjectRef::Comment(id))?;
                }
                (Some(id), None) => {
                    db.remove_meta(tx, id, &mut release)?;
                    db.comments.remove(&id);
                }
                (Some(id), Some(text)) => {
                    db.comments.get_mut(&id).expect("comment").text = text;
                    db.update_meta(tx, ObjectRef::Comment(id))?;
                }
            }
            s.ids_to_release.extend(release);
            Ok(())
        };
    match object_type {
        ot::TABLE_OR_VIEW => {
            db.schema(&schema)?;
            if let Some(v) = db.find_view(&schema, name) {
                if let Some(c) = column {
                    // TableView columns are not stored; their comments cannot be kept
                    if !db.views[&v].columns.iter().any(|(n, _)| n == c) {
                        return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[c]));
                    }
                    return Err(DbException::unsupported("comments on view columns"));
                }
                db.views.get_mut(&v).expect("view").comment = text;
                db.update_meta(tx, ObjectRef::View(v))?;
                return Ok(0);
            }
            let t = db.find_table(&schema, name).ok_or_else(|| table_not_found(db, &schema, name))?;
            match column {
                Some(c) => {
                    let ci = db
                        .table(t)
                        .column_index(c)
                        .ok_or_else(|| DbException::get(message::COLUMN_NOT_FOUND_1, &[c]))?;
                    db.table_mut(t).columns[ci].comment = text;
                }
                None => db.table_mut(t).comment = text,
            }
            db.update_meta(tx, ObjectRef::Table(t))?;
        }
        ot::CONSTRAINT => {
            db.schema(&schema)?;
            let c = db
                .find_constraint(&schema, name)
                .ok_or_else(|| DbException::get(message::CONSTRAINT_NOT_FOUND_1, &[name]))?;
            db.constraints.get_mut(&c).expect("constraint").comment = text;
            db.update_meta(tx, ObjectRef::Constraint(c))?;
        }
        ot::INDEX => {
            db.schema(&schema)?;
            let i =
                db.find_index(&schema, name).ok_or_else(|| DbException::get(message::INDEX_NOT_FOUND_1, &[name]))?;
            db.indexes.get_mut(&i).expect("index").comment = text;
            db.update_meta(tx, ObjectRef::Index(i))?;
        }
        ot::USER => {
            let Some(u) = db.users.get_mut(name) else {
                return Err(DbException::get(message::USER_NOT_FOUND_1, &[name]));
            };
            u.comment = text;
            let id = u.id;
            db.update_meta(tx, ObjectRef::User(id))?;
        }
        ot::ROLE => {
            let Some(r) = db.roles.get_mut(name) else {
                return Err(DbException::get(message::ROLE_NOT_FOUND_1, &[name]));
            };
            r.comment = text.clone();
            comment_object(db, "ROLE", quoted(name), text)?;
        }
        ot::SCHEMA => {
            let Some(sc) = db.schemas.get_mut(name) else {
                return Err(DbException::get(message::SCHEMA_NOT_FOUND_1, &[name]));
            };
            sc.comment = text.clone();
            comment_object(db, "SCHEMA", quoted(name), text)?;
        }
        ot::SEQUENCE => {
            db.schema(&schema)?;
            let q = db
                .find_sequence(&schema, name)
                .ok_or_else(|| DbException::get(message::SEQUENCE_NOT_FOUND_1, &[name]))?;
            db.sequences.get_mut(&q).expect("sequence").comment = text.clone();
            let sql = crate::schema::schema_object_sql(&schema, name);
            comment_object(db, "SEQUENCE", sql, text)?;
        }
        ot::DOMAIN => {
            db.schema(&schema)?;
            let Some(d) = db.schemas[&schema].domains.get(name).copied() else {
                return Err(DbException::get(message::DOMAIN_NOT_FOUND_1, &[name]));
            };
            db.domains.get_mut(&d).expect("domain").comment = text.clone();
            let sql = crate::schema::schema_object_sql(&schema, name);
            comment_object(db, "DOMAIN", sql, text)?;
        }
        ot::CONSTANT => {
            db.schema(&schema)?;
            let Some(&k) = db.schemas[&schema].constants.get(name) else {
                return Err(DbException::get(message::CONSTANT_NOT_FOUND_1, &[name]));
            };
            db.constants.get_mut(&k).expect("constant").comment = text.clone().filter(|t| !t.is_empty());
            let sql = crate::schema::schema_object_sql(&schema, name);
            comment_object(db, "CONSTANT", sql, text)?;
        }
        ot::FUNCTION_ALIAS => {
            db.schema(&schema)?;
            // findFunction: a function alias only
            let Some(&k) = db.schemas[&schema].functions.get(name).filter(|k| db.function_aliases.contains_key(k))
            else {
                return Err(DbException::get(message::FUNCTION_ALIAS_NOT_FOUND_1, &[name]));
            };
            db.function_aliases.get_mut(&k).expect("alias").comment = text.clone().filter(|t| !t.is_empty());
            let sql = crate::schema::schema_object_sql(&schema, name);
            comment_object(db, "ALIAS", sql, text)?;
        }
        ot::TRIGGER => {
            db.schema(&schema)?;
            let Some(&k) = db.schemas[&schema].triggers.get(name) else {
                return Err(DbException::get(message::TRIGGER_NOT_FOUND_1, &[name]));
            };
            db.triggers.get_mut(&k).expect("trigger").comment = text.clone().filter(|t| !t.is_empty());
            let sql = crate::schema::schema_object_sql(&schema, name);
            comment_object(db, "TRIGGER", sql, text)?;
        }
        _ => return Err(DbException::internal("comment object type")),
    }
    Ok(0)
}

/// `TruncateTable.update()`: every row removed (`MVTable.truncate`), the update count the table's row count
/// approximation, and with RESTART IDENTITY the identity sequences back at their start values.
pub(super) fn truncate_table(db: &mut Database, s: &mut SessionState, t: &TableName, restart: Option<bool>) -> R<i64> {
    let mut schema = schema_of(s, &t.schema);
    db.schema(&schema)?;
    let mut name = t.name.clone();
    if db.find_table(&schema, &name).is_none() && db.find_view(&schema, &name).is_none() {
        // Parser.readTableOrView: a synonym stands for its table
        if let Some((for_schema, for_name)) = db.resolve_synonym(&schema, &name) {
            schema = for_schema;
            name = for_name;
        }
    }
    let t = &TableName { schema: Some(schema.clone()), name };
    if let Some(v) = db.find_view(&schema, &t.name) {
        // Table.canTruncate(): false for a view
        let sql = crate::schema::schema_object_sql(&db.views[&v].schema, &db.views[&v].name);
        return Err(DbException::get(message::CANNOT_TRUNCATE_1, &[&sql]));
    }
    let id = db.find_table(&schema, &t.name).ok_or_else(|| table_not_found(db, &schema, &t.name))?;
    // MVTable.canTruncate(): no referential constraint of another table references it
    let referenced = db.table(id).check_foreign_key_constraints && db.referential_integrity
        && db.table(id).constraints.iter().any(|c| {
        matches!(&db.constraints[c].kind, crate::schema::ConstraintKind::Referential { ref_table, .. } if *ref_table == id)
            && db.constraints[c].table_id != id
    });
    if referenced {
        let sql = super::query::quote_if_required(&db.table(id).schema)
            + "."
            + &super::query::quote_if_required(&db.table(id).name);
        return Err(DbException::get(message::CANNOT_TRUNCATE_1, &[&sql]));
    }
    // User.checkTableRight(table, DELETE): hasTableRight refuses a read only database before the rights
    db.check_writing_allowed()?;
    db.lock_exclusive(s.id, id)?;
    let restart = restart.unwrap_or(db.mode.truncate_table_restart_identity);
    let tx = s.transaction(db)?;
    let rows = db.table_rows(tx, id)?;
    let count = rows.len() as i64;
    let analyze_before = db.analyze_state(s.id, id);
    for r in &rows {
        db.remove_row(tx, id, r)?;
    }
    db.truncate_spatial_indexes(tx, id)?;
    db.restore_analyze_state(s.id, id, analyze_before);
    if restart {
        let sequences: Vec<i32> = db.table(id).columns.iter().filter_map(|c| c.sequence).collect();
        for q in sequences {
            let start = db.sequences[&q].start_value;
            db.sequences.get_mut(&q).expect("sequence").modify(Some(start), None, None, None, None, None, None)?;
            db.flush_sequence(q, Some(tx))?;
        }
    }
    Ok(count)
}

/// `AlterTableRenameColumn.update(table)`.
fn rename_column(db: &mut Database, s: &mut SessionState, table: i32, old: &str, new: &str, if_exists: bool) -> R<i64> {
    let Some(col) = db.table(table).column_index(old) else {
        if if_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[old]));
    };
    if db.table(table).columns.iter().enumerate().any(|(i, c)| i != col && c.name == new) {
        return Err(DbException::get(message::DUPLICATE_COLUMN_NAME_1, &[new]));
    }
    db.table_mut(table).columns[col].name = new.to_string();
    // expressions naming the column (ExpressionColumn holds the Column in H2, so its SQL follows the rename):
    // check constraints of the table and default / generated expressions of its columns
    let (table_name, table_schema) = (db.table(table).name.clone(), db.table(table).schema.clone());
    let mut rename = |c: &mut crate::expression::ExpressionColumn| {
        if c.column.as_deref() == Some(old)
            && c.table.as_ref().is_none_or(|t| *t == table_name)
            && c.schema.as_ref().is_none_or(|sc| *sc == table_schema)
        {
            c.column = Some(new.to_string());
        }
    };
    for k in db.constraints.values_mut().filter(|k| k.table_id == table) {
        if let crate::schema::ConstraintKind::Check { expression } = &mut k.kind {
            expression.for_each_column_mut(&mut rename);
        }
    }
    for c in db.table_mut(table).columns.iter_mut() {
        if let Some(e) = &mut c.default_expression {
            e.for_each_column_mut(&mut rename);
        }
        if let Some(e) = &mut c.on_update_expression {
            e.for_each_column_mut(&mut rename);
        }
    }
    db.check_exprs.retain(|_, _| false);
    // index and constraint columns name the column
    for index in db.indexes.values_mut().filter(|i| i.table_id == table) {
        for c in index.columns.iter_mut().filter(|c| c.column_id == col) {
            c.column_name = new.to_string();
        }
    }
    for k in db.constraints.values_mut() {
        if k.table_id == table {
            for c in k.columns.iter_mut().filter(|c| c.column_id == col) {
                c.column_name = new.to_string();
            }
        }
        if let crate::schema::ConstraintKind::Referential { ref_table, ref_columns, .. } = &mut k.kind {
            if *ref_table == table {
                for c in ref_columns.iter_mut().filter(|c| c.column_id == col) {
                    c.column_name = new.to_string();
                }
            }
        }
    }
    let tx = s.transaction(db)?;
    db.update_meta(tx, ObjectRef::Table(table))?;
    for child in db.table_children(table) {
        db.update_meta(tx, child)?;
    }
    Ok(0)
}

/// `AlterTableAlterColumn.update()`.
fn alter_column(db: &mut Database, s: &mut SessionState, a: &AlterColumn) -> R<i64> {
    let schema = schema_of(s, &a.schema);
    db.schema(&schema)?;
    let Some(table) = db.find_table(&schema, &a.table_name) else {
        if a.if_table_exists {
            return Ok(0);
        }
        // ADD COLUMN finds the table in AlterTableAlterColumn.update; the other kinds in the parser
        // (Parser.tableIfTableExists -> getTableOrViewNotFoundDbException)
        if matches!(a.kind, AlterColumnKind::AddColumn { .. }) {
            return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[&a.table_name]));
        }
        return Err(table_not_found(db, &schema, &a.table_name));
    };
    // the column the parser resolves (Parser.columnIfTableExists)
    let find_column = |db: &Database, name: &str, if_exists: bool| -> R<Option<usize>> {
        match db.table(table).column_index(name) {
            Some(i) => Ok(Some(i)),
            None if if_exists => Ok(None),
            None => Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[name])),
        }
    };
    let update_table = |db: &mut Database, s: &mut SessionState| -> R<()> {
        let tx = s.transaction(db)?;
        db.update_meta(tx, ObjectRef::Table(table))
    };
    db.lock_exclusive(s.id, table)?;
    match &a.kind {
        AlterColumnKind::NotNull { column, if_exists } => {
            let Some(c) = find_column(db, column, *if_exists)? else { return Ok(0) };
            if !db.table(table).columns[c].nullable {
                return Ok(0);
            }
            check_no_null_values(db, s, table, c)?;
            db.table_mut(table).columns[c].nullable = false;
            update_table(db, s)?;
        }
        AlterColumnKind::DropNotNull { column, if_exists } => {
            let Some(c) = find_column(db, column, *if_exists)? else { return Ok(0) };
            if db.table(table).columns[c].nullable {
                return Ok(0);
            }
            check_nullable(db, table, c)?;
            db.table_mut(table).columns[c].nullable = true;
            update_table(db, s)?;
        }
        AlterColumnKind::Default { column, if_exists, expression } => {
            let Some(c) = find_column(db, column, *if_exists)? else { return Ok(0) };
            let col = &db.table(table).columns[c];
            if col.is_identity() {
                return Ok(0);
            }
            match expression {
                Some(e) => {
                    if col.is_generated() {
                        return Ok(0);
                    }
                    let mut e = optimize_default(db, s, e)?;
                    e.qualify_sequences(&s.current_schema);
                    super::view::check_default_references_table(db, s, table, &e)?;
                    let col = &mut db.table_mut(table).columns[c];
                    col.default_expression = Some(e);
                    col.generated_always = false;
                }
                None => {
                    if col.is_generated() {
                        return Ok(0);
                    }
                    let col = &mut db.table_mut(table).columns[c];
                    col.default_expression = None;
                    col.generated_always = false;
                }
            }
            update_table(db, s)?;
        }
        AlterColumnKind::DropExpression { column, if_exists } => {
            let Some(c) = find_column(db, column, *if_exists)? else { return Ok(0) };
            let col = &db.table(table).columns[c];
            if col.is_identity() || !col.is_generated() {
                return Ok(0);
            }
            let col = &mut db.table_mut(table).columns[c];
            col.default_expression = None;
            col.generated_always = false;
            update_table(db, s)?;
        }
        AlterColumnKind::OnUpdate { column, if_exists, expression } => {
            let Some(c) = find_column(db, column, *if_exists)? else { return Ok(0) };
            let col = &db.table(table).columns[c];
            if expression.is_some() && (col.is_identity() || col.is_generated()) {
                return Ok(0);
            }
            let mut e = expression.as_ref().map(|e| optimize_default(db, s, e)).transpose()?;
            if let Some(e) = &mut e {
                e.qualify_sequences(&s.current_schema);
                super::view::check_default_references_table(db, s, table, e)?;
            }
            db.table_mut(table).columns[c].on_update_expression = e;
            update_table(db, s)?;
        }
        AlterColumnKind::DefaultOnNull { column, if_exists, value } => {
            let Some(c) = find_column(db, column, *if_exists)? else { return Ok(0) };
            if db.table(table).columns[c].default_on_null != *value {
                db.table_mut(table).columns[c].default_on_null = *value;
                update_table(db, s)?;
            }
        }
        AlterColumnKind::Visibility { column, if_exists, visible } => {
            let Some(c) = find_column(db, column, *if_exists)? else { return Ok(0) };
            if db.table(table).columns[c].visible != *visible {
                db.table_mut(table).columns[c].visible = *visible;
                update_table(db, s)?;
            }
        }
        AlterColumnKind::Selectivity { column, if_exists, expression } => {
            let Some(c) = find_column(db, column, *if_exists)? else { return Ok(0) };
            let v = crate::value::ops::get_long(&super::query::constant_value(expression)?)? as i32;
            // Column.setSelectivity clamps to 0..100
            db.table_mut(table).columns[c].selectivity = v.clamp(0, 100);
            update_table(db, s)?;
        }
        // ALTER_TABLE_ALTER_COLUMN_DROP_IDENTITY: the column loses its sequence, which is dropped
        AlterColumnKind::DropIdentity { column, if_exists } => {
            let Some(c) = find_column(db, column, *if_exists)? else { return Ok(0) };
            let Some(seq) = db.table(table).columns[c].sequence else { return Ok(0) };
            {
                let t = db.table_mut(table);
                let col = &mut t.columns[c];
                col.sequence = None;
                col.sequence_sql = None;
                col.generated_always = false;
                t.sequences.retain(|&x| x != seq);
            }
            if let Some(q) = db.sequences.get_mut(&seq) {
                q.belongs_to_table = false;
            }
            let tx = s.transaction(db)?;
            let mut release = Vec::new();
            db.remove_schema_object(tx, ObjectRef::Sequence(seq), &mut release)?;
            db.sequences.remove(&seq);
            db.current_value_for.retain(|k, _| k.1 != seq);
            s.ids_to_release.extend(release);
            let tx = s.transaction(db)?;
            db.update_meta(tx, ObjectRef::Table(table))?;
        }
        AlterColumnKind::Identity { column, if_exists, always, options } => {
            let Some(c) = find_column(db, column, *if_exists)? else { return Ok(0) };
            alter_identity(db, s, table, c, *always, options)?;
        }
        AlterColumnKind::AutoIncrement { restart } => {
            // the identity column of the primary key
            let pk = db.find_primary_key(table);
            let col = pk.and_then(|i| {
                db.indexes[&i]
                    .columns
                    .iter()
                    .map(|ic| ic.column_id)
                    .find(|c| db.table(table).columns[*c].sequence.is_some())
            });
            let Some(c) = col else {
                return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &["AUTO_INCREMENT PRIMARY KEY"]));
            };
            let options = SequenceOptionsDef { restart: Some(restart.clone()), ..Default::default() };
            alter_identity(db, s, table, c, None, &options)?;
        }
        AlterColumnKind::ChangeType { column, if_exists, new_column, preserve_not_null } => {
            let Some(c) = find_column(db, column, *if_exists)? else { return Ok(0) };
            let old = db.table(table).columns[c].clone();
            let default_nullable = !*preserve_not_null || old.nullable;
            let mut new = column_from_def(db, s, new_column, default_nullable)?;
            new.column_id = c;
            let identity = new_column.identity.as_ref().map(|(o, always)| (o, *always));
            change_type(db, s, table, c, new, identity, a.using.as_ref())?;
        }
        AlterColumnKind::SetDataType { column, if_exists, type_def } => {
            let Some(c) = find_column(db, column, *if_exists)? else { return Ok(0) };
            // parseAlterTableAlterColumnDataType: the old column's attributes carry over
            let old = db.table(table).columns[c].clone();
            let mut new = column_of_type(db, s, &old.name, type_def)?;
            new.column_id = c;
            new.nullable = old.nullable;
            new.visible = old.visible;
            new.default_expression = old.default_expression.clone();
            new.generated_always = old.generated_always;
            new.on_update_expression = old.on_update_expression.clone();
            new.comment = old.comment.clone();
            // new SequenceOptions(oldSequence, newType)
            let identity = match old.sequence {
                Some(q) => Some(identity_options_from(&db.sequences[&q], &new.type_info)?),
                None => None,
            };
            change_type(db, s, table, c, new, identity.as_ref().map(|o| (o, old.generated_always)), a.using.as_ref())?;
        }
        AlterColumnKind::AddColumn { columns, constraints, indexes, if_not_exists, before, after, first } => {
            if *if_not_exists && columns.len() == 1 && db.table(table).column_index(&columns[0].name).is_some() {
                return Ok(0);
            }
            let mut new_columns = Vec::new();
            for d in columns {
                let mut c = column_from_def(db, s, d, true)?;
                if let Some((options, always)) = &d.identity {
                    if *options != SequenceOptionsDef::default() {
                        // convertIdentityColumn: a real sequence the copy table's meta SQL names
                        let schema = db.table(table).schema.clone();
                        let seq_id = generate_identity_sequence(db, s, &schema, &c, options)?;
                        let seq = &db.sequences[&seq_id];
                        c.sequence_sql = Some((seq.sql(), seq.sequence_options_sql()));
                        c.sequence = Some(seq_id);
                    }
                    // the copy table is created from its SQL, which gives the column its identity sequence;
                    // the existing rows take their values from it (Column.setSequence: no default, NOT NULL)
                    if c.sequence.is_none() {
                        c.sequence = Some(-1);
                    }
                    c.generated_always = *always;
                    c.nullable = false;
                    c.default_expression = None;
                    c.on_update_expression = None;
                }
                new_columns.push(c);
            }
            // Table.setColumns of the copy: no two columns of one name
            for (i, c) in new_columns.iter().enumerate() {
                if db.table(table).column_index(&c.name).is_some() || new_columns[..i].iter().any(|o| o.name == c.name)
                {
                    return Err(DbException::get(message::DUPLICATE_COLUMN_NAME_1, &[&c.name]));
                }
            }
            // changePrimaryKeysToNotNull
            if let Some(pk) = constraints.iter().find(|k| matches!(k.kind, ConstraintKind::PrimaryKey { .. })) {
                for col in new_columns.iter_mut() {
                    if pk.columns.iter().flatten().any(|ic| ic.name == col.name) {
                        col.nullable = false;
                    }
                }
            }
            let position = if *first {
                0
            } else if let Some(b) = before {
                db.table(table).column_index(b).ok_or_else(|| DbException::get(message::COLUMN_NOT_FOUND_1, &[b]))?
            } else if let Some(af) = after {
                db.table(table).column_index(af).ok_or_else(|| DbException::get(message::COLUMN_NOT_FOUND_1, &[af]))?
                    + 1
            } else {
                db.table(table).columns.len()
            };
            let plan = CopyPlan::AddColumn { columns: new_columns, position, using: a.using.clone() };
            let name = db.table(table).name.clone();
            copy_data(db, s, table, plan)?;
            for e in interleave(constraints, indexes) {
                let t = db.find_table(&schema, &name).ok_or_else(|| DbException::internal("table after copy"))?;
                match e {
                    TableElem::Constraint(mut k) => {
                        k.table_name = name.clone();
                        add_constraint(db, s, &k, t)?;
                    }
                    TableElem::Index(mut i) => {
                        i.table_name = name.clone();
                        i.schema = Some(schema.clone());
                        create_index(db, s, &i)?;
                    }
                }
            }
        }
        AlterColumnKind::DropColumns { columns, if_exists } => {
            let mut to_remove = Vec::new();
            for name in columns {
                match db.table(table).column_index(name) {
                    Some(c) => to_remove.push(c),
                    None if *if_exists => {}
                    None => return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[name])),
                }
            }
            if to_remove.is_empty() {
                return Ok(0);
            }
            if db.table(table).columns.len() - to_remove.len() < 1 {
                let c = &db.table(table).columns[to_remove[0]];
                return Err(DbException::get(message::CANNOT_DROP_LAST_COLUMN, &[&c.sql()]));
            }
            drop_multiple_columns_constraints_and_indexes(db, s, table, &to_remove)?;
            copy_data(db, s, table, CopyPlan::DropColumns { columns: to_remove })?;
        }
    }
    Ok(0)
}

/// `Constraint.getReferencedColumns(table)`: the columns of `table` the constraint reads.
fn constraint_referenced_columns(db: &Database, k: &crate::schema::Constraint, table: i32) -> Vec<usize> {
    use crate::schema::ConstraintKind as K;
    let mut out: Vec<usize> = Vec::new();
    match &k.kind {
        K::Unique { .. } => {
            if k.table_id == table {
                out.extend(k.columns.iter().map(|c| c.column_id));
            }
        }
        K::Referential { ref_table, ref_columns, .. } => {
            if k.table_id == table {
                out.extend(k.columns.iter().map(|c| c.column_id));
            } else if *ref_table == table {
                out.extend(ref_columns.iter().map(|c| c.column_id));
            }
        }
        K::Check { expression } => {
            if k.table_id == table {
                let t = db.table(table);
                let mut e = expression.clone();
                e.for_each_column_mut(&mut |c| {
                    if let Some(name) = &c.column {
                        if let Some(i) = t.column_index(name) {
                            out.push(i);
                        }
                    }
                });
            }
        }
        K::Domain { .. } => {}
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// `Table.dropMultipleColumnsConstraintsAndIndexes(session, columnsToDrop)`.
fn drop_multiple_columns_constraints_and_indexes(
    db: &mut Database,
    s: &mut SessionState,
    table: i32,
    cols: &[usize],
) -> R<()> {
    let mut constraints_to_drop = Vec::new();
    for &col in cols {
        for &c in &db.table(table).constraints {
            let k = &db.constraints[&c];
            let referenced = constraint_referenced_columns(db, k, table);
            if !referenced.contains(&col) {
                continue;
            }
            if referenced.len() == 1 {
                if !constraints_to_drop.contains(&c) {
                    constraints_to_drop.push(c);
                }
            } else {
                return Err(DbException::get(message::COLUMN_IS_REFERENCED_1, &[&k.sql()]));
            }
        }
    }
    let mut indexes_to_drop = Vec::new();
    for &i in &db.table(table).indexes {
        let index = &db.indexes[&i];
        if index.columns.iter().any(|ic| cols.contains(&ic.column_id)) {
            if index.columns.len() == 1 {
                indexes_to_drop.push(i);
            } else {
                return Err(DbException::get(message::COLUMN_IS_REFERENCED_1, &[&index.sql()]));
            }
        }
    }
    let tx = s.transaction(db)?;
    let mut release = Vec::new();
    for c in constraints_to_drop {
        if db.constraints.contains_key(&c) {
            db.remove_schema_object(tx, ObjectRef::Constraint(c), &mut release)?;
        }
    }
    for i in indexes_to_drop {
        if db.indexes.contains_key(&i) {
            db.remove_schema_object(tx, ObjectRef::Index(i), &mut release)?;
        }
    }
    s.ids_to_release.extend(release);
    Ok(())
}

/// `checkNoNullValues(table)`: `SELECT COUNT(*) FROM t WHERE c IS NULL` must be 0.
fn check_no_null_values(db: &mut Database, s: &mut SessionState, table: i32, column: usize) -> R<()> {
    let tx = s.transaction(db)?;
    let rows = db.table_rows(tx, table)?;
    if rows.iter().any(|r| matches!(r.values.get(column), None | Some(None) | Some(Some(Value::Null)))) {
        let c = db.table(table).columns[column].sql();
        return Err(DbException::get(message::COLUMN_CONTAINS_NULL_VALUES_1, &[&c]));
    }
    Ok(())
}

/// `checkNullable(table)`: a primary key column cannot become nullable.
fn check_nullable(db: &Database, table: i32, column: usize) -> R<()> {
    let col = &db.table(table).columns[column];
    if col.is_identity() {
        return Err(DbException::get(message::COLUMN_MUST_NOT_BE_NULLABLE_1, &[&col.name]));
    }
    for &i in &db.table(table).indexes {
        let index = &db.indexes[&i];
        if index.column_position(column).is_some() && index.index_type.primary_key {
            return Err(DbException::get(message::COLUMN_MUST_NOT_BE_NULLABLE_1, &[&col.name]));
        }
    }
    Ok(())
}

/// `ALTER_TABLE_ALTER_COLUMN_CHANGE_TYPE`: in place when only widening, by copying the table otherwise.
fn change_type(
    db: &mut Database,
    s: &mut SessionState,
    table: i32,
    column: usize,
    mut new: Column,
    identity: Option<(&SequenceOptionsDef, bool)>,
    using: Option<&Expression>,
) -> R<()> {
    let old = db.table(table).columns[column].clone();
    if old.is_widening_conversion(&new, identity.is_some()) && using.is_none() {
        db.table_mut(table).columns[column].copy_from(&new);
        let tx = s.transaction(db)?;
        db.update_meta(tx, ObjectRef::Table(table))?;
        return Ok(());
    }
    {
        let col = &mut db.table_mut(table).columns[column];
        col.sequence = None;
        col.default_expression = None;
        col.generated_always = false;
    }
    if old.nullable && !new.nullable {
        check_no_null_values(db, s, table, column)?;
    } else if !old.nullable && new.nullable {
        check_nullable(db, table, column)?;
    }
    if old.visible != new.visible {
        db.table_mut(table).columns[column].visible = new.visible;
    }
    // convertIdentityColumn: the new column's identity sequence (Column.initializeSequence); the copy table's
    // meta SQL names it
    if let Some((options, always)) = identity {
        let schema = db.table(table).schema.clone();
        let seq_id = generate_identity_sequence(db, s, &schema, &new, options)?;
        let seq = &db.sequences[&seq_id];
        new.sequence = Some(seq_id);
        new.sequence_sql = Some((seq.sql(), seq.sequence_options_sql()));
        new.generated_always = always;
        new.nullable = false;
        new.default_expression = None;
        new.on_update_expression = None;
    }
    // convertIdentityColumn: the legacy `ALTER COLUMN c IDENTITY` also makes the column the primary key
    let add_primary_key = identity.is_some() && new.primary_key && !old.primary_key;
    let (schema, name, column_name) = (db.table(table).schema.clone(), db.table(table).name.clone(), new.name.clone());
    copy_data(db, s, table, CopyPlan::ChangeType { column, new, using: using.cloned() })?;
    if add_primary_key {
        let t = db.find_table(&schema, &name).ok_or_else(|| DbException::internal("table after copy"))?;
        let pk = AddConstraint {
            schema: Some(schema),
            table_name: name,
            if_table_exists: false,
            if_not_exists: false,
            constraint_name: None,
            comment: None,
            kind: ConstraintKind::PrimaryKey { hash: false },
            columns: Some(vec![IndexColumnDef { name: column_name, sort_type: 0 }]),
            index: None,
            check_existing: true,
        };
        add_constraint(db, s, &pk, t)?;
    }
    Ok(())
}

/// What `cloneTableStructure` changes in the column list.
enum CopyPlan {
    AddColumn { columns: Vec<Column>, position: usize, using: Option<Expression> },
    DropColumns { columns: Vec<usize> },
    ChangeType { column: usize, new: Column, using: Option<Expression> },
}

/// Runs one statement through the full `Command` protocol (`AlterTableAlterColumn.execute(sql)`).
fn execute(db: &mut Database, s: &mut SessionState, sql: &str) -> R<()> {
    let c = super::prepare(db, s, sql)?;
    crate::engine::session::execute_update(db, s, &c, &[], true)?;
    Ok(())
}

/// `AlterTableAlterColumn.checkViews(sourceTable, newTable)`: the source table is saved under a temporary name
/// while the new table impersonates it and its dependent views must still compile, then both names are restored.
fn check_views(db: &mut Database, s: &mut SessionState, source: i32, new_table: i32) -> R<()> {
    let source_name = db.table(source).name.clone();
    let new_name = db.table(new_table).name.clone();
    let temp = db.temp_table_name(&source_name, s.id);
    // the views over the real table, found before it gives up its name (getChildren())
    let views = super::view::dependent_views(db, s, ObjectRef::Table(source));
    let tx = s.transaction(db)?;
    db.rename_schema_object(tx, ObjectRef::Table(source), &temp)?;
    db.rename_schema_object(tx, ObjectRef::Table(new_table), &source_name)?;
    let r = check_views_are_valid(db, s, &views);
    db.rename_schema_object(tx, ObjectRef::Table(new_table), &new_name)?;
    db.rename_schema_object(tx, ObjectRef::Table(source), &source_name)?;
    r
}

/// `AlterTableAlterColumn.checkViewsAreValid(tableOrView)`: every dependent view's query still compiles.
fn check_views_are_valid(db: &Database, s: &SessionState, views: &[i32]) -> R<()> {
    for &v in views {
        let view = &db.views[&v];
        if super::view::compile(db, s, view).is_err() {
            // getTraceSQL(): unquoted
            return Err(DbException::get(
                message::COLUMN_IS_REFERENCED_1,
                &[&format!("{}.{}", view.schema, view.name)],
            ));
        }
        check_views_are_valid(db, s, &super::view::dependent_views(db, s, ObjectRef::View(v)))?;
    }
    Ok(())
}

/// `AlterTableAlterColumn.copyData(table, sequences, createConstraints)`.
fn copy_data(db: &mut Database, s: &mut SessionState, table: i32, plan: CopyPlan) -> R<()> {
    if db.temp_object_ids.contains(&table) || db.table(table).global_temporary {
        return Err(DbException::get(message::FEATURE_NOT_SUPPORTED_1, &["TEMP TABLE"]));
    }
    let base_name = db.table(table).name.clone();
    let schema = db.table(table).schema.clone();
    let temp_name = db.temp_table_name(&base_name, s.id);
    let new_table_id = clone_table_structure(db, s, table, &temp_name, &plan)?;
    if let Err(e) = check_views(db, s, table, new_table_id) {
        let sql = format!("DROP TABLE {}", db.table(new_table_id).sql());
        execute(db, s, &sql)?;
        return Err(e);
    }
    // `table.removeDependentView(view)` for each view, then DROP TABLE .. IGNORE: the views stay (they are named,
    // not bound, here) and are created again over the new table below
    let dependent_views = super::view::dependent_views(db, s, ObjectRef::Table(table));
    let view_sqls: Vec<String> = dependent_views.iter().map(|v| db.views[v].create_sql(true, true)).collect();
    db.lock_exclusive(s.id, table)?;
    super::view::check_dependent_table(db, s, ObjectRef::Table(table))?;
    {
        let tx = s.transaction(db)?;
        let mut release = Vec::new();
        db.remove_schema_object(tx, ObjectRef::Table(table), &mut release)?;
        s.ids_to_release.extend(release);
    }
    let tx = s.transaction(db)?;
    db.rename_schema_object(tx, ObjectRef::Table(new_table_id), &base_name)?;
    for child in db.table_children(new_table_id) {
        let (name, is_constraint) = match child {
            ObjectRef::Index(i) => (db.indexes[&i].name.clone(), false),
            ObjectRef::Constraint(c) => (db.constraints[&c].name.clone(), true),
            _ => continue,
        };
        let prefix = format!("{temp_name}_");
        if let Some(stripped) = name.strip_prefix(&prefix) {
            let mut new_name = stripped.to_string();
            if is_constraint {
                if db.find_constraint(&schema, &new_name).is_some() {
                    new_name = db.unique_constraint_name(&schema, &base_name);
                }
            } else if db.find_index(&schema, &new_name).is_some() {
                new_name = db.unique_index_name(&schema, &base_name, &new_name);
            }
            let tx = s.transaction(db)?;
            db.rename_schema_object(tx, child, &new_name)?;
        }
    }
    for sql in view_sqls {
        execute(db, s, &sql)?;
    }
    Ok(())
}

/// `AlterTableAlterColumn.cloneTableStructure`: creates the copy table through SQL, fills it, recreates the
/// indexes and constraints on it; returns its id.
fn clone_table_structure(
    db: &mut Database,
    s: &mut SessionState,
    table: i32,
    temp_name: &str,
    plan: &CopyPlan,
) -> R<i32> {
    let t = db.table(table).clone();
    let mut new_columns: Vec<Column> = t.columns.clone();
    let mut added: Vec<String> = Vec::new();
    match plan {
        CopyPlan::DropColumns { columns } => {
            let names: Vec<String> = columns.iter().map(|&c| t.columns[c].name.clone()).collect();
            new_columns.retain(|c| !names.contains(&c.name));
        }
        CopyPlan::AddColumn { columns, position, .. } => {
            let mut p = *position;
            for c in columns {
                new_columns.insert(p, c.clone());
                added.push(c.name.clone());
                p += 1;
            }
        }
        CopyPlan::ChangeType { column, new, .. } => new_columns[*column] = new.clone(),
    }
    for (i, c) in new_columns.iter_mut().enumerate() {
        c.column_id = i;
    }
    // a table object only to get its SQL: it allocates an id and a row map, both released again
    let id = db.allocate_object_id();
    let mut temp = {
        let map = db.create_row_map(id, new_columns.len(), t.persist_data)?;
        Table {
            id,
            schema: t.schema.clone(),
            name: temp_name.to_string(),
            columns: new_columns.clone(),
            persist_indexes: t.persist_indexes,
            persist_data: t.persist_data,
            comment: t.comment.clone(),
            indexes: Vec::new(),
            constraints: Vec::new(),
            sequences: Vec::new(),
            primary: PrimaryIndex { map, main_index_column: None, last_key: 0 },
            check_foreign_key_constraints: true,
            global_temporary: t.global_temporary,
            on_commit_drop: t.on_commit_drop,
            on_commit_truncate: t.on_commit_truncate,
        }
    };
    temp.comment = t.comment.clone();
    let new_table_sql = temp.get_create_sql(true);
    let mut column_names = String::new();
    let mut column_values = String::new();
    for nc in &new_columns {
        if nc.is_generated() {
            continue;
        }
        let using = match plan {
            CopyPlan::AddColumn { using, .. } if added.contains(&nc.name) => match using {
                Some(u) => Some(u.clone()),
                None => continue,
            },
            CopyPlan::ChangeType { new, using: Some(u), .. } if nc.name == new.name => Some(u.clone()),
            _ => None,
        };
        if !column_names.is_empty() {
            column_names.push_str(", ");
        }
        column_names.push_str(&nc.sql());
        if !column_values.is_empty() {
            column_values.push_str(", ");
        }
        match using {
            Some(u) => column_values.push_str(&crate::expression::sql::unenclosed(&u)),
            None => column_values.push_str(&nc.sql()),
        }
    }
    // newTable.removeChildrenAndResources(session): the row map goes, the id is released with the transaction
    {
        let tx = s.transaction(db)?;
        let m = db.store.open_map_x(tx, temp.primary.map).map_err(crate::engine::database::store_error)?;
        db.store.remove_map(m).map_err(crate::engine::database::store_error)?;
        let mut release = Vec::new();
        db.remove_meta(tx, id, &mut release)?;
        s.ids_to_release.extend(release);
    }
    execute(db, s, &new_table_sql)?;
    let new_table = db.find_table(&t.schema, temp_name).ok_or_else(|| DbException::internal("copy table"))?;
    let new_table_sql_name = db.table(new_table).sql();
    let mut children: Vec<String> = Vec::new();
    let mut has_delegate_index = false;
    for child in db.table_children(table) {
        let (sql, delegate) = match child {
            ObjectRef::Index(i) => {
                let index = &db.indexes[&i];
                if index.index_type.belongs_to_constraint {
                    continue;
                }
                let quoted_name = quoted(&format!("{temp_name}_{}", index.name));
                let delegate = main_index_column(&index.index_type, &index.columns, &db.table(table).columns).is_some();
                (index.get_create_sql_for_copy(&new_table_sql_name, &quoted_name), delegate)
            }
            ObjectRef::Constraint(c) => {
                let k = db.constraints[&c].clone();
                let quoted_name = quoted(&format!("{temp_name}_{}", k.name));
                let sql = if k.table_id != table {
                    // a foreign key of another table referencing this one
                    let for_table = db.table(k.table_id).sql();
                    db.constraint_create_sql_for_copy(&k, &for_table, Some(&new_table_sql_name), &quoted_name, false)
                } else {
                    db.constraint_create_sql_for_copy(&k, &new_table_sql_name, None, &quoted_name, true)
                };
                let delegate = k.is_primary_key()
                    && k.index().is_some_and(|i| {
                        let index = &db.indexes[&i];
                        main_index_column(&index.index_type, &index.columns, &db.table(table).columns).is_some()
                    });
                (sql, delegate)
            }
            _ => continue,
        };
        if !has_delegate_index && delegate {
            execute(db, s, &sql)?;
            has_delegate_index = true;
            continue;
        }
        children.push(sql);
    }
    let mut insert = format!("INSERT INTO {new_table_sql_name}({column_names}) OVERRIDING SYSTEM VALUE SELECT ");
    if column_values.is_empty() {
        insert.push('*');
    } else {
        insert.push_str(&column_values);
    }
    insert.push_str(" FROM ");
    insert.push_str(&db.table(table).sql());
    if let Err(e) = execute(db, s, &insert) {
        let drop = format!("DROP TABLE {new_table_sql_name}");
        execute(db, s, &drop)?;
        return Err(e);
    }
    for sql in children {
        execute(db, s, &sql)?;
    }
    // the copy names the identity sequences (SEQUENCE clause of its meta SQL); the source table gives them up,
    // otherwise dropping it would drop them
    for c in &new_columns {
        if let Some(seq) = c.sequence {
            db.table_mut(table).sequences.retain(|&q| q != seq);
        }
    }
    Ok(new_table)
}

/// `SequenceOptions.getLong(session, expr)`: a constant expression's value, `None` for NULL.
fn sequence_long(db: &mut Database, s: &mut SessionState, e: &Option<Expression>) -> R<Option<i64>> {
    let Some(e) = e else { return Ok(None) };
    let ex = super::query::Scope { db, filters: &[], aggregates: None, session: Some(&*s) }.resolve(e)?;
    let v = match ex {
        super::query::Ex::Const(v) | super::query::Ex::Typed(v, _) => v,
        other => {
            let mut ctx = super::query::new_ctx(db, s, &[], &[])?;
            super::query::eval(&mut ctx, &other)?
        }
    };
    if v.is_null() { Ok(None) } else { crate::value::ops::get_long(&v).map(Some) }
}

/// `SequenceOptions` with its expressions evaluated; `min_value` / `max_value` keep `NO MINVALUE` apart.
fn sequence_options(
    db: &mut Database,
    s: &mut SessionState,
    o: &SequenceOptionsDef,
) -> R<crate::schema::sequence::SequenceOptions> {
    use crate::schema::sequence::{Cycle, SequenceOptions};
    let bound = |db: &mut Database, s: &mut SessionState, e: &Option<Expression>| -> R<Option<Option<i64>>> {
        Ok(match e {
            None => None,
            Some(Expression::Value(Value::Null)) => Some(None),
            Some(_) => Some(sequence_long(db, s, e)?),
        })
    };
    Ok(SequenceOptions {
        data_type: o.data_type.clone(),
        start: sequence_long(db, s, &o.start)?,
        restart_default: matches!(o.restart, Some(Expression::Default)),
        restart: if matches!(o.restart, Some(Expression::Default)) { None } else { sequence_long(db, s, &o.restart)? },
        increment: sequence_long(db, s, &o.increment)?,
        min_value: bound(db, s, &o.min_value)?,
        max_value: bound(db, s, &o.max_value)?,
        cycle: o.cycle.map(|c| match c {
            0 => Cycle::Cycle,
            1 => Cycle::NoCycle,
            _ => Cycle::Exhausted,
        }),
        cache: sequence_long(db, s, &o.cache)?,
    })
}

/// `CreateSequence.update()`.
fn create_sequence(
    db: &mut Database,
    s: &mut SessionState,
    schema: &str,
    name: &str,
    if_not_exists: bool,
    o: &SequenceOptionsDef,
) -> R<i64> {
    db.schema(schema)?;
    if db.find_sequence(schema, name).is_some() {
        if if_not_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::SEQUENCE_ALREADY_EXISTS_1, &[name]));
    }
    let options = sequence_options(db, s, o)?;
    let id = db.object_id();
    let seq =
        match crate::schema::Sequence::new(schema, id, name, &options, o.belongs_to_table, db.mode.decimal_sequences) {
            Ok(seq) => seq,
            Err(e) => {
                db.release_object_ids(&[id]);
                return Err(e);
            }
        };
    // addSchemaObject: lockMeta before the sequence is registered
    let tx = s.transaction(db)?;
    if let Err(e) = db.lock_meta(tx) {
        db.release_object_ids(&[id]);
        return Err(e);
    }
    db.sequences.insert(id, seq);
    db.add_schema_object(tx, ObjectRef::Sequence(id))?;
    Ok(0)
}

/// `AlterSequence.update()` for a column's identity sequence (`setColumn(column, always)`).
fn alter_identity(
    db: &mut Database,
    s: &mut SessionState,
    table: i32,
    c: usize,
    always: Option<bool>,
    options: &SequenceOptionsDef,
) -> R<()> {
    let Some(seq) = db.table(table).columns[c].sequence else {
        // parseAlterTableAlterColumnIdentity: a column that is no identity column becomes one (CHANGE_TYPE to a
        // clone with the identity options; setIdentityOptions drops the non-identity properties)
        let mut new = db.table(table).columns[c].clone();
        new.nullable = false;
        new.default_expression = None;
        new.on_update_expression = None;
        new.generated_always = always.unwrap_or(false);
        return change_type(db, s, table, c, new, Some((options, always.unwrap_or(false))), None);
    };
    let (schema, name) = {
        let sq = &db.sequences[&seq];
        (sq.schema.clone(), sq.name.clone())
    };
    alter_sequence(db, s, &schema, &name, false, options)?;
    if let Some(a) = always {
        db.table_mut(table).columns[c].generated_always = a;
        let tx = s.transaction(db)?;
        db.update_meta(tx, ObjectRef::Table(table))?;
    }
    Ok(())
}

/// `AlterSequence.update()` for a named sequence.
fn alter_sequence(
    db: &mut Database,
    s: &mut SessionState,
    schema: &str,
    name: &str,
    if_exists: bool,
    o: &SequenceOptionsDef,
) -> R<i64> {
    use crate::schema::sequence::{bounds, check, default_max_value, default_min_value};
    db.schema(schema)?;
    let Some(id) = db.find_sequence(schema, name) else {
        if if_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::SEQUENCE_NOT_FOUND_1, &[name]));
    };
    let options = sequence_options(db, s, o)?;
    let seq = &db.sequences[&id];
    // options.setDataType(sequence.getDataType())
    let b = bounds(&seq.data_type)?;
    let start = check(options.start, b)?;
    let restart =
        check(if options.restart_default { Some(start.unwrap_or(seq.start_value)) } else { options.restart }, b)?;
    let increment = check(options.increment, b)?;
    let current_start = start.unwrap_or(seq.base_value);
    let inc = increment.unwrap_or(seq.increment);
    let min = match options.min_value {
        Some(None) => Some(default_min_value(Some(current_start), inc, b)),
        Some(v) => check(v, b)?,
        None => None,
    };
    let max = match options.max_value {
        Some(None) => Some(default_max_value(Some(current_start), inc, b)),
        Some(v) => check(v, b)?,
        None => None,
    };
    // updateMeta's lockMeta, before the sequence changes
    let tx = s.transaction(db)?;
    db.lock_meta(tx)?;
    db.sequences.get_mut(&id).expect("sequence").modify(
        restart,
        start,
        min,
        max,
        increment,
        options.cycle,
        options.cache,
    )?;
    let tx = s.transaction(db)?;
    db.flush_sequence(id, Some(tx))?;
    Ok(0)
}

/// `new SequenceOptions(oldSequence, dataType)` with `copyFromOldSequence()`: the old sequence's options within
/// the new type's bounds.
fn identity_options_from(
    old: &crate::schema::Sequence,
    t: &crate::value::type_info::TypeInfo,
) -> R<SequenceOptionsDef> {
    use crate::schema::sequence::{Cycle, bounds};
    let b = bounds(t)?;
    let (mut min, mut max) = (old.min_value.max(b.0), old.max_value.min(b.1));
    if max < min {
        (min, max) = b;
    }
    let lit = |v: i64| Some(Expression::Value(Value::Bigint(v)));
    let in_range = |v: i64| (min..=max).contains(&v);
    Ok(SequenceOptionsDef {
        start: if in_range(old.start_value) { lit(old.start_value) } else { None },
        restart: if in_range(old.base_value) { lit(old.base_value) } else { None },
        increment: lit(old.increment),
        min_value: lit(min),
        max_value: lit(max),
        cycle: Some(match old.cycle {
            Cycle::Cycle => 0,
            Cycle::NoCycle => 1,
            Cycle::Exhausted => 2,
        }),
        cache: lit(old.cache_size),
        data_type: Some(t.clone()),
        belongs_to_table: false,
    })
}

/// `Column.initializeSequence(session, schema, id, temporary)`: a `SYSTEM_SEQUENCE_<uuid>` belonging to the table.
fn generate_identity_sequence(
    db: &mut Database,
    s: &mut SessionState,
    schema: &str,
    column: &Column,
    o: &SequenceOptionsDef,
) -> R<i32> {
    let mut options = sequence_options(db, s, o)?;
    options.data_type = Some(column.type_info.clone());
    let name = loop {
        let (high, low) = crate::util::random::uuid_v4();
        let uuid = Value::Uuid { high, low }.get_string().unwrap_or_default();
        let name = format!("SYSTEM_SEQUENCE_{}", uuid.replace('-', "_").to_uppercase());
        if db.find_sequence(schema, &name).is_none() {
            break name;
        }
    };
    let id = db.allocate_object_id();
    let seq = crate::schema::Sequence::new(schema, id, &name, &options, true, db.mode.decimal_sequences)?;
    db.sequences.insert(id, seq);
    let tx = s.transaction(db)?;
    db.add_schema_object(tx, ObjectRef::Sequence(id))?;
    Ok(id)
}

/// `CreateConstant.update(schema)`.
fn create_constant(
    db: &mut Database,
    s: &mut SessionState,
    schema: &str,
    name: &str,
    if_not_exists: bool,
    value: &Expression,
) -> R<i64> {
    db.schema(schema)?;
    if db.schemas[schema].constants.contains_key(name) {
        if if_not_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::CONSTANT_ALREADY_EXISTS_1, &[name]));
    }
    let id = db.object_id();
    let value = super::session_value(db, s, value)?;
    db.constants.insert(
        id,
        crate::schema::Constant { id, schema: schema.to_string(), name: name.to_string(), value, comment: None },
    );
    let tx = s.transaction(db)?;
    db.add_schema_object(tx, ObjectRef::Constant(id))?;
    Ok(0)
}

/// `CreateSynonym.update(schema)`.
#[allow(clippy::too_many_arguments)]
fn create_synonym(
    db: &mut Database,
    s: &mut SessionState,
    schema: &str,
    name: &str,
    for_schema: &str,
    for_name: &str,
    comment: &Option<String>,
    if_not_exists: bool,
    or_replace: bool,
) -> R<i64> {
    db.schema(schema)?;
    db.schema(for_schema)?;
    // schema.findTableOrView: tables and views, not synonyms
    if db.find_table(schema, name).is_some() || db.find_view(schema, name).is_some() {
        return Err(DbException::get(message::TABLE_OR_VIEW_ALREADY_EXISTS_1, &[name]));
    }
    if db.find_table(for_schema, for_name).is_none() && db.find_view(for_schema, for_name).is_none() {
        return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[&format!("{for_schema}.{for_name}")]));
    }
    // createTableSynonym
    let tx = s.transaction(db)?;
    match db.find_synonym(schema, name) {
        Some(_) if if_not_exists && !or_replace => Ok(0),
        Some(id) if or_replace => {
            let k = db.synonyms.get_mut(&id).expect("synonym");
            k.for_schema = for_schema.to_string();
            k.for_name = for_name.to_string();
            k.comment = comment.clone();
            db.update_meta(tx, ObjectRef::Synonym(id))?;
            Ok(0)
        }
        Some(_) => Err(DbException::get(message::TABLE_OR_VIEW_ALREADY_EXISTS_1, &[name])),
        None => {
            let id = db.object_id();
            db.synonyms.insert(
                id,
                crate::schema::Synonym {
                    id,
                    schema: schema.to_string(),
                    name: name.to_string(),
                    for_schema: for_schema.to_string(),
                    for_name: for_name.to_string(),
                    comment: comment.clone(),
                    query_sql: None,
                },
            );
            db.add_schema_object(tx, ObjectRef::Synonym(id))?;
            Ok(0)
        }
    }
}

/// `DropConstant.update(schema)`.
fn drop_constant(db: &mut Database, s: &mut SessionState, schema: &str, name: &str, if_exists: bool) -> R<i64> {
    db.schema(schema)?;
    let Some(&id) = db.schemas[schema].constants.get(name) else {
        if if_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::CONSTANT_NOT_FOUND_1, &[name]));
    };
    let tx = s.transaction(db)?;
    let mut release = Vec::new();
    db.remove_schema_object(tx, ObjectRef::Constant(id), &mut release)?;
    s.ids_to_release.extend(release);
    Ok(0)
}

fn is_system_schema(db: &Database, name: &str) -> bool {
    name == super::information_schema::schema_name() || db.schemas.get(name).is_some_and(|s| s.owner.is_none())
}

/// `CreateSchema.update()`.
fn create_schema(
    db: &mut Database,
    s: &mut SessionState,
    name: &str,
    if_not_exists: bool,
    auth: Option<&str>,
) -> R<i64> {
    let owner = auth.map(str::to_string).unwrap_or_else(|| s.user.clone());
    if !db.users.contains_key(&owner) && !db.roles.contains_key(&owner) && owner != super::rights::PUBLIC_ROLE_NAME {
        return Err(DbException::get(message::USER_OR_ROLE_NOT_FOUND_1, &[&owner]));
    }
    if db.schemas.contains_key(name) || name == super::information_schema::schema_name() {
        if if_not_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::SCHEMA_ALREADY_EXISTS_1, &[name]));
    }
    let id = db.object_id();
    db.schemas.insert(
        name.to_string(),
        crate::engine::database::Schema { id, name: name.to_string(), owner: Some(owner), ..Default::default() },
    );
    let tx = s.transaction(db)?;
    db.add_meta(tx, ObjectRef::Schema(id))?;
    Ok(0)
}

/// `DropSchema.update()`; the default drop action is RESTRICT (`dropRestrict`).
fn drop_schema(
    db: &mut Database,
    s: &mut SessionState,
    name: &str,
    if_exists: bool,
    drop_action: Option<ConstraintAction>,
) -> R<i64> {
    let Some(schema) = db.schemas.get(name).cloned() else {
        if name == super::information_schema::schema_name() {
            return Err(DbException::get(message::SCHEMA_CAN_NOT_BE_DROPPED_1, &[name]));
        }
        if if_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::SCHEMA_NOT_FOUND_1, &[name]));
    };
    if is_system_schema(db, name) {
        return Err(DbException::get(message::SCHEMA_CAN_NOT_BE_DROPPED_1, &[name]));
    }
    // Schema.getAll(null): tables, domains, sequences, indexes, constraints
    let all: Vec<&String> = schema
        .tables
        .keys()
        .chain(schema.views.keys())
        .chain(schema.domains.keys())
        .chain(schema.synonyms.keys())
        .chain(schema.sequences.keys())
        .chain(schema.indexes.keys())
        .chain(schema.triggers.keys())
        .chain(schema.constraints.keys())
        .chain(schema.constants.keys())
        .chain(schema.functions.keys())
        .collect();
    if drop_action.unwrap_or(db.db_settings.default_drop_action()) == ConstraintAction::Restrict && !all.is_empty() {
        let list = all.iter().map(|x| x.as_str()).collect::<Vec<_>>().join(", ");
        return Err(DbException::get(message::CANNOT_DROP_2, &[name, &list]));
    }
    let tx = s.transaction(db)?;
    let mut release = Vec::new();
    // Schema.removeChildrenAndResources: triggers, constraints, tables, indexes, sequences, then the schema's row
    let triggers: Vec<i32> = schema.triggers.values().copied().collect();
    for t in triggers {
        if db.triggers.contains_key(&t) {
            db.remove_schema_object(tx, ObjectRef::Trigger(t), &mut release)?;
        }
    }
    for id in schema.constraints.values() {
        if db.constraints.contains_key(id) && db.find_constraint(name, &db.constraints[id].name.clone()).is_some() {
            let table = db.constraints[id].table_id;
            if let Some(t) = db.tables.get_mut(&table) {
                t.constraints.retain(|c| c != id);
            }
            db.remove_schema_object(tx, ObjectRef::Constraint(*id), &mut release)?;
        }
    }
    // Schema.removeChildrenAndResources: a table or view of this schema that a table of another schema depends on
    // (Database.getDependentTable) cannot be dropped; dependents in this schema go with it
    let mut own: Vec<(String, ObjectRef)> = db.schemas[name]
        .tables
        .iter()
        .map(|(n, &t)| (n.clone(), ObjectRef::Table(t)))
        .chain(db.schemas[name].views.iter().map(|(n, &v)| (n.clone(), ObjectRef::View(v))))
        .collect();
    own.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, obj) in own {
        if let Some(u) = super::view::dependent_table_where(db, s, obj, |u| u.schema != name) {
            return Err(DbException::get(
                message::CANNOT_DROP_2,
                &[&super::view::trace_sql(db, obj), &super::view::trace_sql(db, ObjectRef::Table(u))],
            ));
        }
    }
    let views: Vec<i32> = db.schemas[name].views.values().copied().collect();
    for v in views {
        if db.views.contains_key(&v) {
            super::view::remove_view(db, s, v)?;
        }
    }
    let tx = s.transaction(db)?;
    let tables: Vec<i32> = db.schemas[name].tables.values().copied().collect();
    for t in tables {
        if db.tables.contains_key(&t) {
            db.remove_schema_object(tx, ObjectRef::Table(t), &mut release)?;
        }
    }
    let domains: Vec<i32> = db.schemas[name].domains.values().copied().collect();
    for d in domains {
        if db.domains.contains_key(&d) {
            db.remove_schema_object(tx, ObjectRef::Domain(d), &mut release)?;
        }
    }
    let indexes: Vec<i32> = db.schemas[name].indexes.values().copied().collect();
    for i in indexes {
        if db.indexes.contains_key(&i) {
            db.remove_schema_object(tx, ObjectRef::Index(i), &mut release)?;
        }
    }
    let sequences: Vec<i32> = db.schemas[name].sequences.values().copied().collect();
    for q in sequences {
        db.remove_schema_object(tx, ObjectRef::Sequence(q), &mut release)?;
        db.sequences.remove(&q);
        db.current_value_for.retain(|k, _| k.1 != q);
    }
    let constants: Vec<i32> = db.schemas[name].constants.values().copied().collect();
    for k in constants {
        db.remove_schema_object(tx, ObjectRef::Constant(k), &mut release)?;
    }
    let functions: Vec<i32> = db.schemas[name].functions.values().copied().collect();
    for k in functions {
        let o = db.function_ref(k);
        // Database.removeSchemaObject: a table (of another schema by now) that calls it keeps it, and the
        // statement fails with the routines before it gone
        if let Err(e) = super::view::check_dependent_table(db, s, o) {
            s.ids_to_release.extend(release);
            return Err(e);
        }
        db.remove_schema_object(tx, o, &mut release)?;
    }
    // the schema's own synonyms (H2 leaves them in its dropped schema's map)
    let synonyms: Vec<i32> = db.schemas[name].synonyms.values().copied().collect();
    for k in synonyms {
        if db.synonyms.contains_key(&k) {
            db.remove_schema_object(tx, ObjectRef::Synonym(k), &mut release)?;
        }
    }
    db.remove_comment_of(tx, "SCHEMA", &quoted(name), &mut release)?;
    db.remove_rights_on(tx, crate::schema::RightObject::Schema(schema.id), &mut release)?;
    db.remove_meta(tx, schema.id, &mut release)?;
    db.schemas.remove(name);
    s.ids_to_release.extend(release);
    Ok(0)
}

/// `AlterSchemaRename.update()`.
fn rename_schema(db: &mut Database, s: &mut SessionState, name: &str, if_exists: bool, new_name: &str) -> R<i64> {
    if !db.schemas.contains_key(name) && name != super::information_schema::schema_name() {
        if if_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::SCHEMA_NOT_FOUND_1, &[name]));
    }
    if is_system_schema(db, name) {
        return Err(DbException::get(message::SCHEMA_CAN_NOT_BE_DROPPED_1, &[name]));
    }
    if db.schemas.contains_key(new_name) || new_name == name || new_name == super::information_schema::schema_name() {
        return Err(DbException::get(message::SCHEMA_ALREADY_EXISTS_1, &[new_name]));
    }
    let mut schema = db.schemas.remove(name).expect("schema");
    schema.name = new_name.to_string();
    let rename = |x: &mut String| {
        if x == name {
            *x = new_name.to_string();
        }
    };
    for t in db.tables.values_mut() {
        rename(&mut t.schema);
    }
    for v in db.views.values_mut() {
        rename(&mut v.schema);
    }
    for i in db.indexes.values_mut() {
        rename(&mut i.schema);
    }
    for c in db.constraints.values_mut() {
        rename(&mut c.schema);
    }
    for q in db.sequences.values_mut() {
        rename(&mut q.schema);
    }
    for d in db.domains.values_mut() {
        rename(&mut d.schema);
    }
    for k in db.constants.values_mut() {
        rename(&mut k.schema);
    }
    for k in db.synonyms.values_mut() {
        rename(&mut k.schema);
        rename(&mut k.for_schema);
    }
    for k in db.function_aliases.values_mut() {
        rename(&mut k.schema);
    }
    for k in db.user_aggregates.values_mut() {
        rename(&mut k.schema);
    }
    for t in db.tables.values_mut() {
        for c in t.columns.iter_mut() {
            if let (Some(id), Some(sql)) = (c.sequence, c.sequence_sql.as_mut()) {
                let _ = id;
                if let Some(q) = db.sequences.get(&id) {
                    sql.0 = q.sql();
                }
            }
        }
    }
    let id = schema.id;
    let domain_ids: Vec<i32> = schema.domains.values().copied().collect();
    db.schemas.insert(new_name.to_string(), schema);
    for d in domain_ids {
        super::domain::refresh_domain_sql(db, d);
    }
    if s.current_schema == name {
        s.current_schema = new_name.to_string();
    }
    let tx = s.transaction(db)?;
    db.update_meta(tx, ObjectRef::Schema(id))?;
    // every schema object's SQL may name the schema
    let mut objects = Vec::new();
    for sc in db.schemas.values() {
        objects.extend(sc.tables.values().map(|&i| ObjectRef::Table(i)));
        objects.extend(sc.views.values().map(|&i| ObjectRef::View(i)));
        objects.extend(sc.domains.values().map(|&i| ObjectRef::Domain(i)));
        objects.extend(sc.sequences.values().map(|&i| ObjectRef::Sequence(i)));
        objects.extend(sc.indexes.values().map(|&i| ObjectRef::Index(i)));
        objects.extend(sc.constraints.values().map(|&i| ObjectRef::Constraint(i)));
        objects.extend(sc.constants.values().map(|&i| ObjectRef::Constant(i)));
        objects.extend(sc.functions.values().map(|&i| db.function_ref(i)));
        objects.extend(sc.triggers.values().map(|&i| ObjectRef::Trigger(i)));
    }
    // the rights granted on the schema, or on a table or view of it, name it in their SQL
    let rights: Vec<i32> = db
        .rights
        .values()
        .filter(|r| r.granted_role.is_none() && r.object != crate::schema::RightObject::Database)
        .map(|r| r.id)
        .collect();
    objects.extend(rights.into_iter().map(ObjectRef::Right));
    for o in objects {
        db.update_meta(tx, o)?;
    }
    Ok(0)
}

/// `DataType.areStableComparable`.
fn stable_comparable(t1: &crate::value::type_info::TypeInfo, t2: &crate::value::type_info::TypeInfo) -> bool {
    let (a, b) = (t1.value_type, t2.value_type);
    match a {
        vt::UNKNOWN | vt::NULL | vt::BLOB | vt::CLOB | vt::ROW => false,
        vt::DATE | vt::TIMESTAMP => b == vt::DATE || b == vt::TIMESTAMP,
        vt::TIME | vt::TIME_TZ | vt::TIMESTAMP_TZ => a == b,
        vt::ARRAY => b == vt::ARRAY && stable_comparable(&t1.component(), &t2.component()),
        _ => !matches!(b, vt::UNKNOWN | vt::NULL | vt::BLOB | vt::CLOB | vt::ROW),
    }
}
