//! Users, roles and rights: `CreateUser`, `AlterUser`, `DropUser`, `CreateRole`, `DropRole` and `GrantRevoke`
//! of `org.h2.command.ddl`, over `org.h2.engine.User` / `Role` / `Right` / `RightOwner`.
//!
//! Users, roles and rights are kept by name (`Database.users`, `Database.roles`) and id (`Database.rights`); the
//! PUBLIC role is implicit, as `Database.publicRole` has no `SYS` row. Rights are recorded and shown (SYS rows,
//! SCRIPT, INFORMATION_SCHEMA) as H2 records them; the access checks on queries and DML that H2 makes for
//! non-admin users are `check_table_right` (queries, DML, `ddl::check_rights`).

use super::ast::{self, AlterUserAction, GrantRevoke, Statement, TableName, UserCredentials};
use crate::engine::database::{Database, ObjectRef};
use crate::engine::session::SessionState;
use crate::expression::Expression;
use crate::message::{self, DbException};
use crate::schema::{Right, RightObject, Role, User, quoted, right};
use crate::value::Value;

type R<T> = Result<T, DbException>;

/// `Constants.PUBLIC_ROLE_NAME`.
pub const PUBLIC_ROLE_NAME: &str = "PUBLIC";

/// `session.getUser().checkAdmin()`.
pub(crate) fn check_admin(db: &Database, s: &SessionState) -> R<()> {
    // the system session replaying SYS is an admin (systemUser)
    if db.starting || db.users.get(&s.user).is_some_and(|u| u.admin) {
        Ok(())
    } else {
        Err(DbException::get(message::ADMIN_RIGHTS_REQUIRED, &[]))
    }
}

/// `Database.findRole(name)` (PUBLIC included).
fn role_exists(db: &Database, name: &str) -> bool {
    name == PUBLIC_ROLE_NAME || db.roles.contains_key(name)
}

/// `RightOwner.isRoleGranted(grantedRole)`: the owner is the role, or holds it directly or through its roles.
fn is_role_granted(db: &Database, owner: &str, role: &str) -> bool {
    if owner == role {
        return true;
    }
    db.rights.values().filter(|r| r.grantee == owner).filter_map(|r| r.granted_role.as_deref()).any(|g| {
        g == role || is_role_granted(db, g, role)
    })
}

/// `RightOwner.isSchemaRightGrantedRecursive(schema)`.
fn is_schema_right_granted_recursive(db: &Database, owner: &str, schema: Option<&str>) -> bool {
    if let Some(sc) = schema {
        if db.schemas.get(sc).and_then(|x| x.owner.as_deref()) == Some(owner) {
            return true;
        }
    }
    let rights = db.rights.values().filter(|r| r.grantee == owner);
    for r in rights {
        match &r.granted_role {
            None if r.object == RightObject::Database && r.mask & right::ALTER_ANY_SCHEMA != 0 => return true,
            Some(role) if is_schema_right_granted_recursive(db, role, schema) => return true,
            _ => {}
        }
    }
    false
}

/// `User.hasSchemaRight(schema)`.
fn has_schema_right(db: &Database, user: &str, schema: Option<&str>) -> bool {
    db.starting
        || db.users.get(user).is_some_and(|u| u.admin)
        || is_schema_right_granted_recursive(db, PUBLIC_ROLE_NAME, schema)
        || is_schema_right_granted_recursive(db, user, schema)
}

/// `User.checkSchemaAdmin()`: ALTER ANY SCHEMA (or ADMIN) is required.
pub(crate) fn check_schema_admin(db: &Database, s: &SessionState) -> R<()> {
    if has_schema_right(db, &s.user, None) {
        Ok(())
    } else {
        Err(DbException::get(message::ADMIN_RIGHTS_REQUIRED, &[]))
    }
}

/// `User.checkSchemaOwner(schema)`: the schema's owner (directly or through a role) or ALTER ANY SCHEMA.
pub(crate) fn check_schema_owner(db: &Database, s: &SessionState, schema: &str) -> R<()> {
    if has_schema_right(db, &s.user, Some(schema)) {
        Ok(())
    } else {
        Err(DbException::get(message::NOT_ENOUGH_RIGHTS_FOR_1, &[&super::query::quote_if_required(schema)]))
    }
}

/// `RightOwner.isTableRightGrantedRecursive(table, rightMask)` for a table or view `object` of `schema`.
fn is_table_right_granted_recursive(db: &Database, owner: &str, schema: &str, object: RightObject, mask: i32) -> bool {
    let schema_entry = db.schemas.get(schema);
    if schema_entry.and_then(|x| x.owner.as_deref()) == Some(owner) {
        return true;
    }
    for r in db.rights.values().filter(|r| r.grantee == owner) {
        match &r.granted_role {
            None => {
                if r.object == RightObject::Database {
                    if r.mask & right::ALTER_ANY_SCHEMA == right::ALTER_ANY_SCHEMA {
                        return true;
                    }
                } else if r.mask & mask == mask
                    && (r.object == object
                        || matches!((r.object, schema_entry), (RightObject::Schema(id), Some(sc)) if sc.id == id))
                {
                    return true;
                }
            }
            Some(role) => {
                if is_table_right_granted_recursive(db, role, schema, object, mask) {
                    return true;
                }
            }
        }
    }
    false
}

/// `User.hasTableRight(table, rightMask)` for the table or view `object` (INFORMATION_SCHEMA, DUAL and
/// SYSTEM_RANGE tables and derived tables never reach here: everybody may read them).
pub(crate) fn has_table_right(db: &Database, s: &SessionState, object: RightObject, mask: i32) -> bool {
    if db.starting || db.users.get(&s.user).is_some_and(|u| u.admin) {
        return true;
    }
    let schema = match object {
        RightObject::Table(t) => {
            if db.temp_object_ids.contains(&t) {
                // the owner has all rights on local temporary tables
                return true;
            }
            db.tables[&t].schema.clone()
        }
        RightObject::View(v) => db.views[&v].schema.clone(),
        _ => return true,
    };
    is_table_right_granted_recursive(db, PUBLIC_ROLE_NAME, &schema, object, mask)
        || is_table_right_granted_recursive(db, &s.user, &schema, object, mask)
}

/// `User.checkTableRight(table, rightMask)`: NOT_ENOUGH_RIGHTS_FOR_1 naming the table's SQL.
pub(crate) fn check_table_right(db: &Database, s: &SessionState, object: RightObject, mask: i32) -> R<()> {
    // User.hasTableRight: a change of any table (a local temporary one included) of a read only database
    if mask != right::SELECT && !db.starting {
        db.check_writing_allowed()?;
    }
    if has_table_right(db, s, object, mask) {
        return Ok(());
    }
    // Table.getTraceSQL: identifiers quoted only where required
    let trace = |schema: &str, name: &str| {
        format!("{}.{}", super::query::quote_if_required(schema), super::query::quote_if_required(name))
    };
    let sql = match object {
        RightObject::Table(t) => trace(&db.tables[&t].schema, &db.tables[&t].name),
        RightObject::View(v) => trace(&db.views[&v].schema, &db.views[&v].name),
        _ => String::new(),
    };
    Err(DbException::get(message::NOT_ENOUGH_RIGHTS_FOR_1, &[&sql]))
}

/// The table or view a DDL command names, as the right checks find it (`Schema.findTableOrView`, a synonym standing
/// for its target); `None` when there is none, which the command itself reports.
fn named_table(db: &Database, schema: &str, name: &str) -> Option<RightObject> {
    if let Some(t) = db.find_table(schema, name) {
        return Some(RightObject::Table(t));
    }
    if let Some(v) = db.find_view(schema, name) {
        return Some(RightObject::View(v));
    }
    let (for_schema, for_name) = db.resolve_synonym(schema, name)?;
    named_table(db, &for_schema, &for_name)
}

/// The rights a DDL statement needs (`User.checkAdmin` / `checkSchemaAdmin` / `checkSchemaOwner` /
/// `checkTableRight(table, SCHEMA_OWNER)` of each `org.h2.command.ddl` class), checked before it runs: the objects it
/// names are looked up here, and one that does not exist is left to the command to report.
pub(crate) fn check_ddl(db: &Database, s: &SessionState, st: &Statement) -> R<()> {
    if db.starting || db.users.get(&s.user).is_some_and(|u| u.admin) {
        return Ok(());
    }
    let sc = |schema: &Option<String>| schema.clone().unwrap_or_else(|| s.current_schema.clone());
    let owner = |schema: &Option<String>| -> R<()> {
        let name = sc(schema);
        if db.schemas.contains_key(&name) { check_schema_owner(db, s, &name) } else { Ok(()) }
    };
    // AlterTable.update: SCHEMA_OWNER on the table
    let table = |schema: &Option<String>, name: &str| -> R<()> {
        match named_table(db, &sc(schema), name) {
            Some(o) => check_table_right(db, s, o, right::SCHEMA_OWNER),
            None => Ok(()),
        }
    };
    // the parser resolves the tables of a query before the command runs (their existence and SELECT rights first)
    match st {
        Statement::CreateView { query: Some(q), .. } => super::ddl::query_read_tables(db, s, q, &mut Vec::new())?,
        Statement::CreateTable(ast::CreateTable { query: Some(q), .. }) => {
            super::ddl::query_read_tables(db, s, q, &mut Vec::new())?
        }
        _ => {}
    }
    match st {
        Statement::CreateTable(c) => {
            if c.table_engine.is_some() {
                check_admin(db, s)?;
            } else if !(c.temporary && !c.global_temporary) {
                owner(&c.schema)?;
            }
        }
        Statement::CreateIndex(c) => table(&c.schema, &c.table_name)?,
        Statement::AddConstraint(c) => table(&c.schema, &c.table_name)?,
        Statement::AlterColumn(a) => table(&a.schema, &a.table_name)?,
        Statement::DropConstraint { schema, table_name, .. }
        | Statement::DropIndexOrConstraint { schema, table_name, .. }
        | Statement::DropPrimaryKey { schema, table_name, .. }
        | Statement::RenameColumn { schema, table_name, .. }
        | Statement::RenameConstraint { schema, table_name, .. }
        | Statement::RenameTable { schema, table_name, .. } => table(schema, table_name)?,
        Statement::AlterTableSetReferentialIntegrity { schema, table: name, .. } => table(schema, name)?,
        Statement::AlterViewRename { schema, name, .. } => table(schema, name)?,
        Statement::AlterViewRecompile { schema, .. }
        | Statement::DropView { schema, .. }
        | Statement::CreateView { schema, .. }
        | Statement::CreateMaterializedView { schema, .. }
        | Statement::RefreshMaterializedView { schema, .. }
        | Statement::DropMaterializedView { schema, .. }
        | Statement::CreateSequence { schema, .. }
        | Statement::DropSequence { schema, .. }
        | Statement::CreateConstant { schema, .. }
        | Statement::DropConstant { schema, .. }
        | Statement::CreateSynonym { schema, .. }
        | Statement::DropSynonym { schema, .. }
        | Statement::DropFunctionAlias { schema, .. }
        | Statement::DropAggregate { schema, .. }
        | Statement::CreateDomain { schema, .. }
        | Statement::AlterDomainAddConstraint { schema, .. }
        | Statement::AlterDomainDropConstraint { schema, .. }
        | Statement::AlterDomainExpressions { schema, .. }
        | Statement::AlterDomainRename { schema, .. }
        | Statement::AlterDomainRenameConstraint { schema, .. }
        | Statement::DropDomain { schema, .. } => owner(schema)?,
        // AlterSequence: SCHEMA_OWNER on the table of an identity sequence, else the schema's owner
        Statement::AlterSequence { schema, name, .. } => {
            let sch = sc(schema);
            let seq = db.schemas.get(&sch).and_then(|x| x.sequences.get(name)).copied();
            let belongs = seq.and_then(|id| {
                db.tables.values().find(|t| t.sequences.contains(&id)).map(|t| RightObject::Table(t.id))
            });
            match belongs {
                Some(o) => check_table_right(db, s, o, right::SCHEMA_OWNER)?,
                None => owner(schema)?,
            }
        }
        Statement::DropTable { tables, .. } => {
            for t in tables {
                table(&t.schema, &t.name)?;
            }
        }
        Statement::TruncateTable { table: t, .. } => {
            if let Some(o) = named_table(db, &sc(&t.schema), &t.name) {
                check_table_right(db, s, o, right::DELETE)?;
            }
        }
        Statement::DropIndex { schema, index_name, .. } => {
            let sch = sc(schema);
            if let Some(id) = db.find_index(&sch, index_name) {
                check_table_right(db, s, RightObject::Table(db.indexes[&id].table_id), right::SCHEMA_OWNER)?;
            }
        }
        Statement::RenameIndex { schema, name, .. } => {
            let sch = sc(schema);
            if let Some(id) = db.find_index(&sch, name) {
                check_table_right(db, s, RightObject::Table(db.indexes[&id].table_id), right::SCHEMA_OWNER)?;
            }
        }
        Statement::DropTrigger { schema, name, .. } => {
            let sch = sc(schema);
            let target = db.schemas.get(&sch).and_then(|x| x.triggers.get(name)).and_then(|id| db.triggers.get(id));
            if let Some(tr) = target {
                let o = match tr.target {
                    crate::schema::TriggerTarget::Table(t) => RightObject::Table(t),
                    crate::schema::TriggerTarget::View(v) => RightObject::View(v),
                };
                check_table_right(db, s, o, right::SCHEMA_OWNER)?;
            }
        }
        Statement::CreateFunctionAlias { .. } | Statement::CreateAggregate { .. } | Statement::CreateTrigger { .. } => {
            check_admin(db, s)?
        }
        Statement::CreateSchema { .. } | Statement::RenameSchema { .. } => check_schema_admin(db, s)?,
        Statement::DropSchema { name, .. } => {
            if db.schemas.contains_key(name) {
                check_schema_owner(db, s, name)?;
            }
        }
        Statement::DropAllObjects { .. } => check_admin(db, s)?,
        _ => {}
    }
    Ok(())
}

/// `RightOwner.checkOwnsNoSchemas()`.
fn check_owns_no_schemas(db: &Database, name: &str) -> R<()> {
    for sc in db.schemas.values() {
        if sc.owner.as_deref() == Some(name) {
            return Err(DbException::get(message::CANNOT_DROP_2, &[name, &sc.name]));
        }
    }
    Ok(())
}

/// The value of a DDL expression (`expression.optimize(session).getValue(session)`).
fn value_of(db: &mut Database, s: &mut SessionState, e: &Expression) -> R<Value> {
    super::session_value(db, s, e)
}

/// `CreateUser.getByteArray`: a binary value's bytes, or a character string's hex digits.
fn byte_array(db: &mut Database, s: &mut SessionState, e: &Expression) -> R<Vec<u8>> {
    let v = value_of(db, s, e)?;
    Ok(match &v {
        Value::Null => Vec::new(),
        Value::Binary(b) | Value::Varbinary(b) => b.clone(),
        Value::Blob { .. } => match crate::value::ops::convert_to(
            &v,
            &crate::value::type_info::TypeInfo::VARBINARY,
            crate::value::ops::Conversion::Convert,
            None,
        )? {
            Value::Varbinary(b) => b,
            _ => Vec::new(),
        },
        _ => {
            let text = crate::value::ops::string_of(&v)?;
            crate::mvstore::data_utils::convert_hex_to_bytes(&text)
                .map_err(|_| DbException::get(message::HEX_STRING_WRONG_1, &[&text]))?
        }
    })
}

/// `CreateUser.setPassword` / `setSaltAndHash` + `User.setUserPasswordHash`: the user's salt and hash.
fn credentials(db: &mut Database, s: &mut SessionState, name: &str, c: &UserCredentials) -> R<(Vec<u8>, Vec<u8>)> {
    match c {
        UserCredentials::SaltHash(salt, hash) => Ok((byte_array(db, s, salt)?, byte_array(db, s, hash)?)),
        UserCredentials::Password(p) => {
            let v = value_of(db, s, p)?;
            let pwd = if v.is_null() { String::new() } else { crate::value::ops::string_of(&v)? };
            if name.is_empty() && pwd.is_empty() {
                return Ok((Vec::new(), Vec::new()));
            }
            let user_password_hash = crate::util::sha256::key_password_hash(name, &pwd);
            let mut salt = vec![0u8; 8];
            crate::util::random::fill(&mut salt);
            let hash = crate::util::sha256::hash_with_salt(&user_password_hash, &salt);
            Ok((salt, hash))
        }
    }
}

/// `CreateUser.update()`.
pub fn create_user(
    db: &mut Database,
    s: &mut SessionState,
    name: &str,
    if_not_exists: bool,
    comment: &Option<String>,
    c: &UserCredentials,
    admin: bool,
) -> R<i64> {
    check_admin(db, s)?;
    if db.users.contains_key(name) {
        if if_not_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::USER_ALREADY_EXISTS_1, &[name]));
    }
    if role_exists(db, name) {
        return Err(DbException::get(message::ROLE_ALREADY_EXISTS_1, &[name]));
    }
    let id = db.object_id();
    let (salt, password_hash) = credentials(db, s, name, c)?;
    db.users.insert(
        name.to_string(),
        // DbObject.setComment: an empty comment is none
        User { id, name: name.to_string(), admin, salt, password_hash, comment: comment.clone().filter(|c| !c.is_empty()) },
    );
    let tx = s.transaction(db)?;
    db.add_meta(tx, ObjectRef::User(id))?;
    Ok(0)
}

/// `AlterUser.update()`.
pub fn alter_user(db: &mut Database, s: &mut SessionState, name: Option<&str>, action: &AlterUserAction) -> R<i64> {
    let session_user = s.user.clone();
    let name = name.unwrap_or(&session_user);
    // Database.getUser(name), when the command was parsed
    let Some(id) = db.users.get(name).map(|u| u.id) else {
        return Err(DbException::get(message::USER_NOT_FOUND_1, &[name]));
    };
    let tx = s.transaction(db)?;
    match action {
        AlterUserAction::SetPassword(c) => {
            if name != s.user {
                check_admin(db, s)?;
            }
            let (salt, hash) = credentials(db, s, name, c)?;
            let u = db.users.get_mut(name).expect("user");
            u.salt = salt;
            u.password_hash = hash;
        }
        AlterUserAction::Rename(new_name) => {
            check_admin(db, s)?;
            if db.users.contains_key(new_name) || new_name == name {
                return Err(DbException::get(message::USER_ALREADY_EXISTS_1, &[new_name]));
            }
            if role_exists(db, new_name) {
                return Err(DbException::internal(&format!("object already exists: {new_name}")));
            }
            let mut u = db.users.remove(name).expect("user");
            u.name = new_name.clone();
            db.users.insert(new_name.clone(), u);
            if s.user == name {
                s.user = new_name.clone();
            }
            // renameDatabaseObject: updateMetaAndFirstLevelChildren (the user's rights and schemas)
            let mut children = Vec::new();
            for r in db.rights.values_mut() {
                if r.grantee == name {
                    r.grantee = new_name.clone();
                    children.push(ObjectRef::Right(r.id));
                }
            }
            for sc in db.schemas.values_mut() {
                if sc.owner.as_deref() == Some(name) {
                    sc.owner = Some(new_name.clone());
                    children.push(ObjectRef::Schema(sc.id));
                }
            }
            db.update_meta(tx, ObjectRef::User(id))?;
            for c in children {
                db.update_meta(tx, c)?;
            }
            return Ok(0);
        }
        AlterUserAction::Admin(admin) => {
            check_admin(db, s)?;
            db.users.get_mut(name).expect("user").admin = *admin;
        }
    }
    db.update_meta(tx, ObjectRef::User(id))?;
    Ok(0)
}

/// `removeDatabaseObject` of the rights matching `f`.
fn remove_rights(db: &mut Database, s: &mut SessionState, f: impl Fn(&Right) -> bool) -> R<()> {
    let ids: Vec<i32> = db.rights.values().filter(|r| f(r)).map(|r| r.id).collect();
    let tx = s.transaction(db)?;
    let mut release = Vec::new();
    for id in ids {
        db.remove_meta(tx, id, &mut release)?;
        db.rights.remove(&id);
    }
    s.ids_to_release.extend(release);
    Ok(())
}

/// Removes a user: its rights, then its row (`User.removeChildrenAndResources`).
pub fn remove_user(db: &mut Database, s: &mut SessionState, name: &str) -> R<()> {
    remove_rights(db, s, |r| r.grantee == name)?;
    let id = db.users[name].id;
    let tx = s.transaction(db)?;
    let mut release = Vec::new();
    db.remove_meta(tx, id, &mut release)?;
    s.ids_to_release.extend(release);
    db.users.remove(name);
    Ok(())
}

/// Removes a role: the grants of it, the rights granted to it, then its row (`Role.removeChildrenAndResources`).
pub fn remove_role(db: &mut Database, s: &mut SessionState, name: &str) -> R<()> {
    remove_rights(db, s, |r| r.granted_role.as_deref() == Some(name))?;
    remove_rights(db, s, |r| r.grantee == name)?;
    let id = db.roles[name].id;
    let tx = s.transaction(db)?;
    let mut release = Vec::new();
    db.remove_comment_of(tx, "ROLE", &quoted(name), &mut release)?;
    db.remove_meta(tx, id, &mut release)?;
    s.ids_to_release.extend(release);
    db.roles.remove(name);
    Ok(())
}

/// `DropUser.update()`.
pub fn drop_user(db: &mut Database, s: &mut SessionState, name: &str, if_exists: bool) -> R<i64> {
    check_admin(db, s)?;
    if !db.users.contains_key(name) {
        if !if_exists {
            return Err(DbException::get(message::USER_NOT_FOUND_1, &[name]));
        }
        return Ok(0);
    }
    if name == s.user && db.users.values().filter(|u| u.admin).count() == 1 {
        return Err(DbException::get(message::CANNOT_DROP_CURRENT_USER, &[]));
    }
    check_owns_no_schemas(db, name)?;
    remove_user(db, s, name)?;
    Ok(0)
}

/// `CreateRole.update()`.
pub fn create_role(db: &mut Database, s: &mut SessionState, name: &str, if_not_exists: bool) -> R<i64> {
    check_admin(db, s)?;
    if role_exists(db, name) {
        if if_not_exists {
            return Ok(0);
        }
        return Err(DbException::get(message::ROLE_ALREADY_EXISTS_1, &[name]));
    }
    if db.users.contains_key(name) {
        return Err(DbException::get(message::USER_ALREADY_EXISTS_1, &[name]));
    }
    let id = db.object_id();
    db.roles.insert(name.to_string(), Role { id, name: name.to_string(), comment: None });
    let tx = s.transaction(db)?;
    db.add_meta(tx, ObjectRef::Role(id))?;
    Ok(0)
}

/// `DropRole.update()`.
pub fn drop_role(db: &mut Database, s: &mut SessionState, name: &str, if_exists: bool) -> R<i64> {
    check_admin(db, s)?;
    if !role_exists(db, name) {
        if !if_exists {
            return Err(DbException::get(message::ROLE_NOT_FOUND_1, &[name]));
        }
        return Ok(0);
    }
    if name == PUBLIC_ROLE_NAME {
        return Err(DbException::get(message::ROLE_CAN_NOT_BE_DROPPED_1, &[name]));
    }
    check_owns_no_schemas(db, name)?;
    remove_role(db, s, name)?;
    Ok(0)
}

/// `readTableOrView()` of a GRANT / REVOKE.
fn table_or_view(db: &Database, s: &SessionState, t: &TableName) -> R<RightObject> {
    let schema = t.schema.clone().unwrap_or_else(|| s.current_schema.clone());
    db.schema(&schema)?;
    if let Some(id) = db.find_table(&schema, &t.name) {
        return Ok(RightObject::Table(id));
    }
    if let Some(id) = db.find_view(&schema, &t.name) {
        return Ok(RightObject::View(id));
    }
    Err(super::ddl::table_not_found(db, &schema, &t.name))
}

/// `GrantRevoke.update()`.
pub fn grant_revoke(db: &mut Database, s: &mut SessionState, g: &GrantRevoke) -> R<i64> {
    // the objects and the grantee, as the parser reads them
    let mut objects = Vec::new();
    if g.alter_any_schema {
        objects.push(RightObject::Database);
    }
    if let Some(name) = &g.schema {
        objects.push(RightObject::Schema(db.schema(name)?.id));
    }
    for t in &g.tables {
        objects.push(table_or_view(db, s, t)?);
    }
    if !db.users.contains_key(&g.grantee) && !role_exists(db, &g.grantee) {
        return Err(DbException::get(message::USER_OR_ROLE_NOT_FOUND_1, &[&g.grantee]));
    }
    let grantee = g.grantee.clone();
    if !g.roles.is_empty() {
        check_admin(db, s)?;
        for role in &g.roles {
            if !role_exists(db, role) {
                return Err(DbException::get(message::ROLE_NOT_FOUND_1, &[role]));
            }
            if g.grant {
                // grantRole
                if *role != grantee && is_role_granted(db, &grantee, role) {
                    continue;
                }
                if role_exists(db, &grantee) && is_role_granted(db, role, &grantee) {
                    return Err(DbException::get(message::ROLE_ALREADY_GRANTED_1, &[&quoted(role)]));
                }
                let id = db.object_id();
                db.rights.insert(
                    id,
                    Right {
                        id,
                        grantee: grantee.clone(),
                        granted_role: Some(role.clone()),
                        mask: 0,
                        object: RightObject::Database,
                    },
                );
                let tx = s.transaction(db)?;
                db.add_meta(tx, ObjectRef::Right(id))?;
            } else {
                // revokeRole
                let role = role.clone();
                let g2 = grantee.clone();
                remove_rights(db, s, move |r| r.grantee == g2 && r.granted_role.as_deref() == Some(role.as_str()))?;
            }
        }
        return Ok(0);
    }
    if g.mask & right::ALTER_ANY_SCHEMA != 0 {
        check_admin(db, s)?;
    } else {
        // User.checkSchemaOwner of the schema and of each table's schema
        for o in &objects {
            let schema = match *o {
                RightObject::Schema(id) => db.schemas.values().find(|x| x.id == id).map(|x| x.name.clone()),
                RightObject::Table(t) => Some(db.tables[&t].schema.clone()),
                RightObject::View(v) => Some(db.views[&v].schema.clone()),
                RightObject::Database => None,
            };
            if let Some(schema) = schema {
                if !has_schema_right(db, &s.user, Some(&schema)) {
                    return Err(DbException::get(message::NOT_ENOUGH_RIGHTS_FOR_1, &[&super::query::quote_if_required(&schema)]));
                }
            }
        }
    }
    for object in objects {
        let existing = db
            .rights
            .values()
            .find(|r| r.granted_role.is_none() && r.grantee == grantee && r.object == object)
            .map(|r| r.id);
        let tx = s.transaction(db)?;
        match (g.grant, existing) {
            (true, None) => {
                let id = db.object_id();
                db.rights.insert(
                    id,
                    Right { id, grantee: grantee.clone(), granted_role: None, mask: g.mask, object },
                );
                db.add_meta(tx, ObjectRef::Right(id))?;
            }
            (true, Some(id)) => {
                db.rights.get_mut(&id).expect("right").mask |= g.mask;
                db.update_meta(tx, ObjectRef::Right(id))?;
            }
            (false, None) => {}
            (false, Some(id)) => {
                let mask = db.rights[&id].mask & !g.mask;
                if mask == 0 {
                    remove_rights(db, s, move |r| r.id == id)?;
                } else {
                    db.rights.get_mut(&id).expect("right").mask = mask;
                    db.update_meta(tx, ObjectRef::Right(id))?;
                }
            }
        }
    }
    Ok(0)
}
