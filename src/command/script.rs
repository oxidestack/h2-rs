//! `org.h2.command.dml.ScriptCommand`: `SCRIPT` to a result set (one row per statement, each ending with `;`).

use super::ast::{ScriptOptions, TableName};
use crate::engine::database::{Database, R};
use crate::engine::session::SessionState;
use crate::message::{self, DbException};
use crate::result::{LocalResult, ResultColumn};
use crate::schema::ConstraintKind;
use crate::value::Value;
use crate::value::ops::{self, sql_flags};
use crate::value::type_info::TypeInfo;

/// A table or view the script covers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Obj {
    Table(i32),
    View(i32),
    /// A materialized view (a `Synonym` with a query).
    MatView(i32),
}

/// `ScriptCommand.query`.
pub fn script(db: &mut Database, s: &mut SessionState, o: &ScriptOptions) -> R<LocalResult> {
    // ScriptCommand.query: User.checkAdmin()
    super::rights::check_admin(db, s)?;
    let mut rows: Vec<String> = Vec::new();
    let mut add = |sql: Option<String>| {
        if let Some(sql) = sql {
            rows.push(format!("{sql};"));
        }
    };
    // the tables named by TABLE (readTableOrView while parsing)
    let tables: Option<Vec<Obj>> = match &o.tables {
        None => None,
        Some(names) => {
            let mut v = Vec::new();
            for TableName { schema, name } in names {
                let sc = schema.clone().unwrap_or_else(|| s.current_schema.clone());
                if let Some(t) = db.find_table(&sc, name) {
                    v.push(Obj::Table(t));
                } else if let Some(vw) = db.find_view(&sc, name) {
                    v.push(Obj::View(vw));
                } else {
                    return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[name]));
                }
            }
            Some(v)
        }
    };
    if let Some(names) = &o.schemas {
        for n in names {
            if !db.schemas.contains_key(n) {
                return Err(DbException::get(message::SCHEMA_NOT_FOUND_1, &[n]));
            }
        }
    }
    let schema_of = |db: &Database, obj: Obj| -> String {
        match obj {
            Obj::Table(id) => db.table(id).schema.clone(),
            Obj::View(id) => db.views[&id].schema.clone(),
            Obj::MatView(id) => db.synonyms[&id].schema.clone(),
        }
    };
    let exclude_table = |obj: Option<Obj>| -> bool {
        match (&tables, obj) {
            (None, _) => false,
            (Some(list), Some(x)) => !list.contains(&x),
            (Some(_), None) => true,
        }
    };
    let exclude_schema = |db: &Database, name: &str| -> bool {
        if o.schemas.as_ref().is_some_and(|l| !l.iter().any(|n| n == name)) {
            return true;
        }
        if let Some(list) = &tables {
            return !list.iter().any(|x| schema_of(db, *x) == name);
        }
        false
    };
    if o.version {
        add(Some("-- H2 2.3.230".to_string()));
    }
    if o.settings {
        for setting in db.settings.values() {
            if setting.name == "CREATE_BUILD" {
                continue;
            }
            add(Some(setting.get_create_sql()));
        }
    }
    if o.file.is_some() {
        // a blank statement after the settings, in the file only
        add(Some(String::new()));
    }
    // ADMIN users first, other users next, roles last, by name
    let mut users: Vec<_> = db.users.values().collect();
    users.sort_by(|a, b| b.admin.cmp(&a.admin).then_with(|| a.name.cmp(&b.name)));
    for u in users {
        add(Some(u.get_create_sql_with_password(o.passwords)));
    }
    for r in db.roles.values() {
        add(Some(r.get_create_sql(true)));
    }
    let schemas: Vec<String> = db.schemas.keys().filter(|n| !exclude_schema(db, n)).cloned().collect();
    for name in &schemas {
        let sc = &db.schemas[name];
        // Schema.getCreateSQL: none for the system schemas
        if let Some(owner) = &sc.owner {
            add(Some(format!(
                "CREATE SCHEMA IF NOT EXISTS {} AUTHORIZATION {}",
                crate::schema::quoted(name),
                crate::schema::quoted(owner)
            )));
        }
    }
    // dumpDomains: the domains without a parent by name, then level by level those based on known ones
    let mut domains: Vec<i32> = schemas.iter().flat_map(|n| db.schemas[n].domains.values().copied()).collect();
    domains.sort_by(|a, b| db.domains[a].name.cmp(&db.domains[b].name));
    let mut referencing: Vec<(i32, Vec<i32>)> = Vec::new();
    let mut known: Vec<i32> = Vec::new();
    let add_domain = |d: i32, add: &mut dyn FnMut(Option<String>)| {
        if o.drop {
            add(Some(format!("DROP DOMAIN IF EXISTS {}", db.domains[&d].sql())));
        }
        add(Some(db.domains[&d].get_create_sql()));
    };
    for d in &domains {
        match db.domains[d].parent.as_ref().map(|(p, _)| *p) {
            None => add_domain(*d, &mut add),
            Some(p) => {
                match referencing.iter_mut().find(|(x, _)| *x == p) {
                    Some((_, set)) => set.push(*d),
                    None => referencing.push((p, vec![*d])),
                }
                let parent = &db.domains[&p];
                if (parent.parent.is_none() || !schemas.contains(&parent.schema)) && !known.contains(&p) {
                    known.push(p);
                }
            }
        }
    }
    let by_name = |v: &mut Vec<i32>| v.sort_by(|a, b| db.domains[a].name.cmp(&db.domains[b].name));
    for (_, set) in referencing.iter_mut() {
        by_name(set);
    }
    while !referencing.is_empty() {
        by_name(&mut known);
        let mut known2 = Vec::new();
        for d in &known {
            if let Some(pos) = referencing.iter().position(|(x, _)| x == d) {
                let (_, set) = referencing.remove(pos);
                for d2 in set {
                    add_domain(d2, &mut add);
                    known2.push(d2);
                }
            }
        }
        if known2.is_empty() {
            break;
        }
        known = known2;
    }
    // constants of each schema, by name
    for n in &schemas {
        for id in db.schemas[n].constants.values() {
            add(Some(db.constants[id].get_create_sql()));
        }
    }
    // tables and views by id
    // ScriptCommand walks the schemas' tables: a session's local temporary tables are in none
    let mut objects: Vec<(i32, Obj)> =
        db.tables.keys().filter(|id| !db.temp_object_ids.contains(id)).map(|id| (*id, Obj::Table(*id))).collect();
    objects.extend(db.views.keys().map(|id| (*id, Obj::View(*id))));
    objects.extend(db.synonyms.values().filter(|k| k.query_sql.is_some()).map(|k| (k.id, Obj::MatView(k.id))));
    objects.sort_by_key(|(id, _)| *id);
    let objects: Vec<Obj> = objects
        .into_iter()
        .map(|(_, o)| o)
        .filter(|x| {
            let sc = schema_of(db, *x);
            *sc != crate::command::information_schema::schema_name() && !exclude_schema(db, &sc) && !exclude_table(Some(*x))
        })
        .collect();
    if o.drop {
        for x in &objects {
            add(Some(match x {
                Obj::Table(id) => format!("DROP TABLE IF EXISTS {} CASCADE", db.table(*id).sql()),
                Obj::View(id) => format!("DROP VIEW IF EXISTS {} CASCADE", db.views[id].sql()),
                Obj::MatView(id) => {
                    let k = &db.synonyms[id];
                    format!("DROP MATERIALIZED VIEW IF EXISTS {}", crate::schema::schema_object_sql(&k.schema, &k.name))
                }
            }));
        }
    }
    // the user-defined functions of each schema, by name
    for n in &schemas {
        for id in db.schemas[n].functions.values() {
            if let Some(f) = db.user_aggregates.get(id) {
                if o.drop {
                    add(Some(f.get_drop_sql()));
                }
                add(Some(f.get_create_sql()));
                continue;
            }
            let f = &db.function_aliases[id];
            if o.drop {
                add(Some(format!("DROP ALIAS IF EXISTS {}", crate::schema::schema_object_sql(&f.schema, &f.name))));
            }
            add(Some(f.get_create_sql()));
        }
    }
    let mut sequences: Vec<i32> = schemas.iter().flat_map(|n| db.schemas[n].sequences.values().copied()).collect();
    sequences.sort_by(|a, b| db.sequences[a].name.cmp(&db.sequences[b].name));
    for id in sequences {
        let seq = &db.sequences[&id];
        if seq.belongs_to_table {
            continue;
        }
        if o.drop {
            add(Some(format!("DROP SEQUENCE IF EXISTS {}", seq.sql())));
        }
        add(Some(seq.get_create_sql()));
    }
    let mut lobs = LobStream { created: false, next_id: 0 };
    for x in &objects {
        let id = match x {
            Obj::View(v) => {
                add(Some(db.views[v].get_create_sql()));
                continue;
            }
            Obj::MatView(k) => {
                add(Some(db.synonyms[k].get_create_sql()));
                continue;
            }
            Obj::Table(id) => *id,
        };
        // identity columns with their sequences' current options
        let mut t = db.table(id).clone();
        for c in &mut t.columns {
            if let (Some(seq), Some((_, options))) = (c.sequence, c.sequence_sql.as_mut()) {
                if let Some(sq) = db.sequences.get(&seq) {
                    *options = sq.sequence_options_sql();
                }
            }
        }
        add(Some(t.get_create_sql(false)));
        let constraints = db.table(id).constraints.clone();
        for c in &constraints {
            if let ConstraintKind::Unique { primary_key: true, .. } = db.constraints[c].kind {
                add(Some(constraint_sql(db, *c)));
            }
        }
        let rows_now = {
            let tx = s.transaction(db)?;
            db.table_rows(tx, id)?
        };
        add(Some(format!("-- {} +/- SELECT COUNT(*) FROM {}", rows_now.len(), trace_name(db, id))));
        if o.data && !rows_now.is_empty() {
            insert_values(db, id, &rows_now, o, &mut lobs, &mut |s| add(Some(s)))?;
        }
        let indexes = db.table(id).indexes.clone();
        for i in indexes {
            let index = &db.indexes[&i];
            if !index.index_type.belongs_to_constraint && !index.index_type.scan {
                add(Some(index.get_create_sql_for_copy(&db.table(id).sql(), &index.sql())));
            }
        }
    }
    if lobs.created {
        add(Some("DROP TABLE IF EXISTS SYSTEM_LOB_STREAM".to_string()));
        add(Some("DROP ALIAS IF EXISTS SYSTEM_COMBINE_CLOB".to_string()));
        add(Some("DROP ALIAS IF EXISTS SYSTEM_COMBINE_BLOB".to_string()));
    }
    // the other constraints, by type (Constraint.compareTo), then by name
    let mut others: Vec<i32> = Vec::new();
    for n in &schemas {
        for c in db.schemas[n].constraints.values() {
            let con = &db.constraints[c];
            if db.temp_object_ids.contains(c) {
                continue;
            }
            let table =
                if matches!(con.kind, ConstraintKind::Domain { .. }) { None } else { Some(Obj::Table(con.table_id)) };
            if exclude_table(table) {
                continue;
            }
            if !matches!(con.kind, ConstraintKind::Unique { primary_key: true, .. }) {
                others.push(*c);
            }
        }
    }
    let rank = |k: &ConstraintKind| match k {
        ConstraintKind::Check { .. } => 0,
        ConstraintKind::Unique { primary_key: true, .. } => 1,
        ConstraintKind::Unique { .. } => 2,
        ConstraintKind::Referential { .. } => 3,
        ConstraintKind::Domain { .. } => 4,
    };
    others.sort_by_key(|c| rank(&db.constraints[c].kind));
    for c in others {
        add(Some(constraint_sql(db, c)));
    }
    // CREATE TRIGGER of each schema (Schema.getAllTriggers)
    for n in &schemas {
        for id in db.schemas[n].triggers.values() {
            let t = &db.triggers[id];
            let table = match t.target {
                crate::schema::TriggerTarget::Table(x) => Obj::Table(x),
                crate::schema::TriggerTarget::View(x) => Obj::View(x),
            };
            if exclude_table(Some(table)) {
                continue;
            }
            add(Some(t.get_create_sql(&db.trigger_target_sql(t.target))));
        }
    }
    // GRANT (dumpRights): object rights before role grants; rights on the database first, then schemas, then
    // tables, each by object name; role grants by role name; then by grantee
    {
        use crate::schema::RightObject;
        let mut rights: Vec<&crate::schema::Right> = db.rights.values().collect();
        let object_name = |o: RightObject| -> String {
            match o {
                RightObject::Database => String::new(),
                RightObject::Schema(id) => {
                    db.schemas.values().find(|x| x.id == id).map(|x| x.name.clone()).unwrap_or_default()
                }
                RightObject::Table(t) => db.table(t).name.clone(),
                RightObject::View(v) => db.views[&v].name.clone(),
            }
        };
        let key = |r: &crate::schema::Right| {
            let rank = match (&r.granted_role, r.object) {
                (Some(_), _) => 3,
                (None, RightObject::Database) => 0,
                (None, RightObject::Schema(_)) => 1,
                (None, _) => 2,
            };
            let name = match &r.granted_role {
                Some(role) => role.clone(),
                None => object_name(r.object),
            };
            (rank, name, r.grantee.clone())
        };
        rights.sort_by_key(|r| key(r));
        for r in rights {
            match (&r.granted_role, r.object) {
                (None, RightObject::Schema(id)) => {
                    let name = object_name(RightObject::Schema(id));
                    if exclude_schema(db, &name) {
                        continue;
                    }
                }
                (None, RightObject::Table(t)) => {
                    if exclude_schema(db, &db.table(t).schema) || exclude_table(Some(Obj::Table(t))) {
                        continue;
                    }
                }
                (None, RightObject::View(v)) => {
                    if exclude_schema(db, &db.views[&v].schema) || exclude_table(Some(Obj::View(v))) {
                        continue;
                    }
                }
                _ => {}
            }
            add(Some(db.right_create_sql(r.id)));
        }
    }
    // COMMENT ON
    let mut comments: Vec<i32> = db.comments.keys().copied().collect();
    comments.sort();
    for c in comments {
        add(Some(db.comments[&c].get_create_sql()));
    }
    drop(add);
    if o.file.is_some() {
        write_file(db, s, o, &rows)?;
        // ScriptCommand.add(sql, insert = true) writes to the file only
        rows.retain(|r| !file_only(r));
    }
    Ok(LocalResult {
        columns: vec![ResultColumn::new("SCRIPT", TypeInfo::VARCHAR)],
        rows: rows.into_iter().map(|r| vec![Value::Varchar(r)]).collect(),
    })
}

/// The statements `ScriptCommand` adds with `insert = true`: version line, the blank line, row data and the LOB helpers.
fn file_only(r: &str) -> bool {
    r == ";"
        || r.starts_with("-- H2 ")
        || r.starts_with("INSERT INTO ")
        || r.contains("SYSTEM_LOB_STREAM")
        || r.contains("SYSTEM_COMBINE_")
}

/// `ScriptCommand.openOutput` and `add`: each statement padded with spaces to a multiple of 16 bytes (the last one the
/// line separator), written plain or, with `CIPHER AES`, through h2-rs's file encryption (not H2's legacy `FileStore`
/// format, which only H2's RUNSCRIPT reads).
fn write_file(db: &mut Database, s: &mut SessionState, o: &ScriptOptions, rows: &[String]) -> R<()> {
    let text = |e: &crate::expression::Expression| -> R<String> {
        let v = super::query::constant_value(e)?;
        if v.is_null() { Err(DbException::get_invalid_value("fileName", "null")) } else { ops::string_of(&v) }
    };
    let name = text(o.file.as_ref().expect("file"))?;
    let mut data = Vec::new();
    for r in rows {
        let bytes = r.as_bytes();
        let len = (bytes.len() + 1).div_ceil(16) * 16;
        data.extend_from_slice(bytes);
        data.resize(data.len() + len - bytes.len() - 1, b' ');
        data.push(b'\n');
    }
    let io = |e: std::io::Error| DbException::get(message::IO_EXCEPTION_2, &[&e.to_string(), &name]);
    if o.compression.is_some() && o.cipher.is_some() {
        return Err(DbException::unsupported("SCRIPT ... COMPRESSION together with CIPHER"));
    }
    match &o.cipher {
        None => {
            let data = super::runscript::compress_script(o.compression.as_deref(), data)?;
            #[cfg(feature = "fault-injection")]
            if let Some(r) = crate::engine::file_layer::write_file(&name, &data) {
                return r.map_err(io);
            }
            std::fs::write(&name, data).map_err(io)?
        }
        Some(c) if c.eq_ignore_ascii_case("AES") => {
            let password = match &o.password {
                Some(e) => text(e)?,
                None => String::new(),
            };
            let utf16: Vec<u16> = password.encode_utf16().collect();
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&name)
                .map_err(io)?;
            let enc = crate::mvstore::encrypt::EncryptedFile::open(file, &crate::mvstore::encrypt::password_bytes(&utf16))
                .map_err(io)?;
            enc.write_all_at(&data, 0).map_err(io)?;
            enc.sync_all().map_err(io)?;
        }
        Some(c) => return Err(DbException::get(message::UNSUPPORTED_CIPHER, &[c])),
    }
    let _ = (db, s);
    Ok(())
}

/// `getCreateSQLWithoutIndexes()`.
fn constraint_sql(db: &Database, id: i32) -> String {
    let c = &db.constraints[&id];
    if matches!(c.kind, ConstraintKind::Domain { .. }) {
        return db.constraint_create_sql(id);
    }
    let table = db.table(c.table_id).sql();
    db.constraint_create_sql_for_copy(c, &table, None, &c.sql(), false)
}

/// `Table.getSQL(TRACE_SQL_FLAGS)`: names quoted only when required.
fn trace_name(db: &Database, id: i32) -> String {
    let t = db.table(id);
    format!("{}.{}", super::query::quote_if_required(&t.schema), super::query::quote_if_required(&t.name))
}

/// `generateInsertValues`.
/// `ScriptCommand.tempLobTableCreated` and `nextLobId`.
struct LobStream {
    created: bool,
    next_id: i32,
}

/// `ScriptCommand.writeLobStream(v)`: the LOB in parts of `block_size` as rows of SYSTEM_LOB_STREAM; its id.
fn write_lob_stream(
    db: &Database,
    v: &Value,
    block_size: i64,
    lobs: &mut LobStream,
    add: &mut dyn FnMut(String),
) -> i32 {
    if !lobs.created {
        add("CREATE CACHED LOCAL TEMPORARY TABLE IF NOT EXISTS SYSTEM_LOB_STREAM(ID INT NOT NULL, PART INT NOT NULL, CDATA VARCHAR, BDATA VARBINARY)".to_string());
        add("ALTER TABLE SYSTEM_LOB_STREAM ADD CONSTRAINT SYSTEM_LOB_STREAM_PRIMARY_KEY PRIMARY KEY(ID, PART)".to_string());
        add("CREATE ALIAS IF NOT EXISTS SYSTEM_COMBINE_CLOB FOR 'org.h2.command.dml.ScriptCommand.combineClob'".to_string());
        add("CREATE ALIAS IF NOT EXISTS SYSTEM_COMBINE_BLOB FOR 'org.h2.command.dml.ScriptCommand.combineBlob'".to_string());
        lobs.created = true;
    }
    let id = lobs.next_id;
    lobs.next_id += 1;
    let bytes = |data: &crate::value::LobData| match data {
        crate::value::LobData::Small(b) => b.clone(),
        crate::value::LobData::Database { lob_id, .. } => db.read_lob(*lob_id).unwrap_or_default(),
    };
    let block = block_size.max(1) as usize;
    match v {
        Value::Blob { data, .. } => {
            for (i, part) in bytes(data).chunks(block).enumerate() {
                add(format!(
                    "INSERT INTO SYSTEM_LOB_STREAM VALUES({id}, {i}, NULL, X'{}')",
                    crate::mvstore::data_utils::convert_bytes_to_hex(part)
                ));
            }
        }
        Value::Clob { data, .. } => {
            let text = String::from_utf8_lossy(&bytes(data)).into_owned();
            let chars: Vec<char> = text.chars().collect();
            for (i, part) in chars.chunks(block).enumerate() {
                let mut q = String::new();
                crate::util::string_utils::quote_string_sql(&mut q, &part.iter().collect::<String>());
                add(format!("INSERT INTO SYSTEM_LOB_STREAM VALUES({id}, {i}, {q}, NULL)"));
            }
        }
        _ => {}
    }
    id
}

fn insert_values(
    db: &Database,
    id: i32,
    rows: &[crate::value::SearchRow],
    o: &ScriptOptions,
    lobs: &mut LobStream,
    add: &mut dyn FnMut(String),
) -> R<()> {
    let t = db.table(id);
    let generated = |c: &crate::schema::Column| c.generated_always && c.sequence.is_none();
    let with_generated = t.columns.iter().any(generated);
    let with_identity = t.columns.iter().any(|c| c.generated_always && c.sequence.is_some());
    let mut ins = format!("INSERT INTO {}", t.sql());
    if with_generated || with_identity || o.with_columns {
        let names: Vec<String> =
            t.columns.iter().filter(|c| !generated(c)).map(|c| crate::schema::quoted(&c.name)).collect();
        ins.push('(');
        ins.push_str(&names.join(", "));
        ins.push(')');
        if with_identity {
            ins.push_str(" OVERRIDING SYSTEM VALUE");
        }
    }
    ins.push_str(" VALUES");
    if !o.simple {
        ins.push('\n');
    }
    ins.push('(');
    let mut builder: Option<String> = None;
    for (n, r) in rows.iter().enumerate() {
        // ScriptCommand.query: `checkCanceled()` (the throttle, a cancel, the query timeout) every 128 rows
        if n & 127 == 127 {
            crate::engine::cancel::check_canceled()?;
        }
        let mut b = match builder.take() {
            None => ins.clone(),
            Some(mut b) => {
                b.push_str(",\n(");
                b
            }
        };
        let mut first = true;
        for (i, c) in t.columns.iter().enumerate() {
            if generated(c) {
                continue;
            }
            if !first {
                b.push_str(", ");
            }
            first = false;
            let v = r.values.get(i).cloned().flatten().unwrap_or(Value::Null);
            // a LOB longer than the block size is written as a stream and combined by the INSERT
            let (long, clob) = match &v {
                Value::Clob { char_length, .. } => (*char_length > o.block_size, true),
                Value::Blob { octet_length, .. } => (*octet_length > o.block_size, false),
                _ => (false, false),
            };
            if long {
                let lob_id = write_lob_stream(db, &v, o.block_size, lobs, add);
                b.push_str(&format!("SYSTEM_COMBINE_{}({lob_id})", if clob { "CLOB" } else { "BLOB" }));
            } else {
                b.push_str(&ops::get_sql_flags(&v, sql_flags::NO_CASTS));
            }
        }
        b.push(')');
        if o.simple || b.len() > 4096 {
            add(b);
        } else {
            builder = Some(b);
        }
    }
    if let Some(b) = builder {
        add(b);
    }
    Ok(())
}
