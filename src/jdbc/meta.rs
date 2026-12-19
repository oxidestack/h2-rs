//! `org.h2.jdbc.meta.DatabaseMetaLocal` and the scalar answers of `JdbcDatabaseMetaData`.

use std::cmp::Ordering;

use crate::command::ast::ConstraintAction;
use crate::command::ast::sort_order;
use crate::engine::database::Database;
use crate::engine::session::SessionLocal;
use crate::message::DbException;
use crate::result::LocalResult;
use crate::result::ResultColumn;
use crate::schema::right;
use crate::schema::{ConstraintKind, IndexStorage, RightObject};
use crate::tools::trace_replay::Arg;
use crate::value::Value;
use crate::value::type_info::{TypeInfo, type_name, vt};

pub fn result_set_call(s: &mut SessionLocal, method: &str, args: &[Arg]) -> Result<Option<LocalResult>, DbException> {
    let str_arg = |i: usize| -> Option<String> { args.get(i).and_then(Arg::as_str).map(str::to_string) };
    let bool_arg = |i: usize| matches!(args.get(i), Some(Arg::Bool(true)));
    let db = s.db.borrow();
    if db.is_closed() {
        return Err(DbException::get(crate::message::CONNECTION_BROKEN_1, &["session closed"]));
    }
    Ok(Some(match method {
        "getCatalogs" => LocalResult {
            columns: vec![ResultColumn::new("TABLE_CAT", TypeInfo::VARCHAR)],
            rows: vec![vec![Value::Varchar(db.short_name.clone())]],
        },
        // getSchemas() is getSchemas(null, null)
        "getSchemas" => get_schemas(&db, str_arg(0), str_arg(1))?,
        "getTables" => {
            let types = match args.get(3) {
                Some(Arg::Strings(t)) => Some(t.clone()),
                _ => None,
            };
            get_tables(&db, str_arg(0), str_arg(1), str_arg(2), types)?
        }
        "getTableTypes" => LocalResult {
            columns: columns(&[("TABLE_TYPE", TypeInfo::VARCHAR)]),
            rows: TABLE_TYPES.iter().map(|t| vec![varchar(t)]).collect(),
        },
        "getColumns" => get_columns(&db, str_arg(0), str_arg(1), str_arg(2), str_arg(3))?,
        "getColumnPrivileges" => get_column_privileges(&db, str_arg(0), str_arg(1), str_arg(2), str_arg(3))?,
        "getTablePrivileges" => get_table_privileges(&db, str_arg(0), str_arg(1), str_arg(2))?,
        "getBestRowIdentifier" => get_best_row_identifier(&db, str_arg(0), str_arg(1), str_arg(2))?,
        "getVersionColumns" => empty(VERSION_COLUMNS),
        "getPrimaryKeys" => get_primary_keys(&db, str_arg(0), str_arg(1), str_arg(2))?,
        "getImportedKeys" => get_imported_keys(&db, str_arg(0), str_arg(1), str_arg(2))?,
        "getExportedKeys" => get_exported_keys(&db, str_arg(0), str_arg(1), str_arg(2))?,
        "getCrossReference" => {
            get_cross_reference(&db, str_arg(0), str_arg(1), str_arg(2), str_arg(3), str_arg(4), str_arg(5))?
        }
        "getTypeInfo" => get_type_info(),
        "getProcedures" => get_procedures(&db, str_arg(0), str_arg(1), str_arg(2))?,
        "getProcedureColumns" => get_procedure_columns(&db, str_arg(0), str_arg(1), str_arg(2))?,
        "getIndexInfo" => get_index_info(&db, str_arg(0), str_arg(1), str_arg(2), bool_arg(3), bool_arg(4))?,
        "getUDTs" => empty(UDTS),
        "getSuperTypes" => empty(SUPER_TYPES),
        "getSuperTables" => empty(SUPER_TABLES),
        "getAttributes" => empty(ATTRIBUTES),
        "getFunctions" => empty(FUNCTIONS),
        "getFunctionColumns" => empty(FUNCTION_COLUMNS),
        "getPseudoColumns" => get_pseudo_columns(&db, str_arg(0), str_arg(1), str_arg(2), str_arg(3))?,
        _ => return Ok(None),
    }))
}

/// The scalar answers of `DatabaseMetaServer` (codes 0-7, 29 and 30), as the one-row `RESULT` value it sends:
/// `DatabaseMetaLocal`'s `defaultNullOrdering().ordinal()`, `getDatabaseProductVersion`, `getSQLKeywords`, the
/// function lists of `help.csv`, `getSearchStringEscape` and the major and minor versions.
pub fn server_value(s: &SessionLocal, code: i32) -> Option<Value> {
    let db = s.db.borrow();
    Some(match code {
        // DatabaseMetaLegacy.defaultNullOrdering is LOW
        0 if s.state.old_information_schema => Value::Integer(0),
        0 => Value::Integer(db.default_null_ordering as i32),
        1 => varchar(FULL_VERSION),
        2 => Value::Varchar(sql_keywords(&db, s.state.old_information_schema)),
        3 => Value::Varchar(help_functions("Functions (Numeric)")),
        4 => Value::Varchar(help_functions("Functions (String)")),
        5 => Value::Varchar(help_functions("Functions (System)")),
        6 => Value::Varchar(help_functions("Functions (Time and Date)")),
        // DbSettings.defaultEscape
        7 => Value::Varchar(db.db_settings.default_escape.clone()),
        29 => Value::Integer(2),
        30 => Value::Integer(3),
        _ => return None,
    })
}

/// `Constants.FULL_VERSION`.
const FULL_VERSION: &str = "2.3.230 (2024-07-15)";

/// `DatabaseMetaLocal.getSQLKeywords()`: the non-standard keywords, as the database's mode has them.
fn sql_keywords(db: &Database, old_information_schema: bool) -> String {
    // DatabaseMetaLegacy.getSQLKeywords (the session opened with OLD_INFORMATION_SCHEMA=TRUE): a fixed list
    if old_information_schema {
        return "CURRENT_CATALOG,CURRENT_SCHEMA,GROUPS,IF,ILIKE,INTERSECTS,KEY,LIMIT,MINUS,OFFSET,QUALIFY,REGEXP,ROWNUM,\
                SYSDATE,SYSTIME,SYSTIMESTAMP,TODAY,TOP,_ROWID_"
            .to_string();
    }
    let mode = db.mode;
    let mut b = String::from("CURRENT_CATALOG,CURRENT_SCHEMA,GROUPS,IF,ILIKE,KEY,");
    if mode.limit {
        b.push_str("LIMIT,");
    }
    if mode.minus_is_except {
        b.push_str("MINUS,");
    }
    b.push_str("OFFSET,QUALIFY,REGEXP,ROWNUM,");
    if mode.top_in_select || mode.top_in_dml {
        b.push_str("TOP,");
    }
    b.push_str("_ROWID_");
    b
}

/// `DatabaseMetaLocal.getFunctions(section)`: the topics of a `help.csv` section, cut at the first space
/// (`INSERT Function` is `INSERT`), comma separated.
fn help_functions(section: &str) -> String {
    let mut b = String::new();
    for t in crate::command::help::topics() {
        if t.section.trim() != section {
            continue;
        }
        if !b.is_empty() {
            b.push(',');
        }
        let topic = t.topic.trim();
        match topic.find(' ') {
            Some(i) => b.push_str(topic[..i].trim()),
            None => b.push_str(topic),
        }
    }
    b
}

/// A result with these columns and no rows (`DatabaseMetaLocalBase`'s fixed answers).
fn empty(defs: &[(&str, TypeInfo)]) -> LocalResult {
    LocalResult { columns: columns(defs), rows: Vec::new() }
}

const VERSION_COLUMNS: &[(&str, TypeInfo)] = &[
    ("SCOPE", TypeInfo::SMALLINT),
    ("COLUMN_NAME", TypeInfo::VARCHAR),
    ("DATA_TYPE", TypeInfo::INTEGER),
    ("TYPE_NAME", TypeInfo::VARCHAR),
    ("COLUMN_SIZE", TypeInfo::INTEGER),
    ("BUFFER_LENGTH", TypeInfo::INTEGER),
    ("DECIMAL_DIGITS", TypeInfo::SMALLINT),
    ("PSEUDO_COLUMN", TypeInfo::SMALLINT),
];

const UDTS: &[(&str, TypeInfo)] = &[
    ("TYPE_CAT", TypeInfo::VARCHAR),
    ("TYPE_SCHEM", TypeInfo::VARCHAR),
    ("TYPE_NAME", TypeInfo::VARCHAR),
    ("CLASS_NAME", TypeInfo::VARCHAR),
    ("DATA_TYPE", TypeInfo::INTEGER),
    ("REMARKS", TypeInfo::VARCHAR),
    ("BASE_TYPE", TypeInfo::SMALLINT),
];

const SUPER_TYPES: &[(&str, TypeInfo)] = &[
    ("TYPE_CAT", TypeInfo::VARCHAR),
    ("TYPE_SCHEM", TypeInfo::VARCHAR),
    ("TYPE_NAME", TypeInfo::VARCHAR),
    ("SUPERTYPE_CAT", TypeInfo::VARCHAR),
    ("SUPERTYPE_SCHEM", TypeInfo::VARCHAR),
    ("SUPERTYPE_NAME", TypeInfo::VARCHAR),
];

const SUPER_TABLES: &[(&str, TypeInfo)] = &[
    ("TABLE_CAT", TypeInfo::VARCHAR),
    ("TABLE_SCHEM", TypeInfo::VARCHAR),
    ("TABLE_NAME", TypeInfo::VARCHAR),
    ("SUPERTABLE_NAME", TypeInfo::VARCHAR),
];

const ATTRIBUTES: &[(&str, TypeInfo)] = &[
    ("TYPE_CAT", TypeInfo::VARCHAR),
    ("TYPE_SCHEM", TypeInfo::VARCHAR),
    ("TYPE_NAME", TypeInfo::VARCHAR),
    ("ATTR_NAME", TypeInfo::VARCHAR),
    ("DATA_TYPE", TypeInfo::INTEGER),
    ("ATTR_TYPE_NAME", TypeInfo::VARCHAR),
    ("ATTR_SIZE", TypeInfo::INTEGER),
    ("DECIMAL_DIGITS", TypeInfo::INTEGER),
    ("NUM_PREC_RADIX", TypeInfo::INTEGER),
    ("NULLABLE", TypeInfo::INTEGER),
    ("REMARKS", TypeInfo::VARCHAR),
    ("ATTR_DEF", TypeInfo::VARCHAR),
    ("SQL_DATA_TYPE", TypeInfo::INTEGER),
    ("SQL_DATETIME_SUB", TypeInfo::INTEGER),
    ("CHAR_OCTET_LENGTH", TypeInfo::INTEGER),
    ("ORDINAL_POSITION", TypeInfo::INTEGER),
    ("IS_NULLABLE", TypeInfo::VARCHAR),
    ("SCOPE_CATALOG", TypeInfo::VARCHAR),
    ("SCOPE_SCHEMA", TypeInfo::VARCHAR),
    ("SCOPE_TABLE", TypeInfo::VARCHAR),
    ("SOURCE_DATA_TYPE", TypeInfo::SMALLINT),
];

const FUNCTIONS: &[(&str, TypeInfo)] = &[
    ("FUNCTION_CAT", TypeInfo::VARCHAR),
    ("FUNCTION_SCHEM", TypeInfo::VARCHAR),
    ("FUNCTION_NAME", TypeInfo::VARCHAR),
    ("REMARKS", TypeInfo::VARCHAR),
    ("FUNCTION_TYPE", TypeInfo::SMALLINT),
    ("SPECIFIC_NAME", TypeInfo::VARCHAR),
];

const FUNCTION_COLUMNS: &[(&str, TypeInfo)] = &[
    ("FUNCTION_CAT", TypeInfo::VARCHAR),
    ("FUNCTION_SCHEM", TypeInfo::VARCHAR),
    ("FUNCTION_NAME", TypeInfo::VARCHAR),
    ("COLUMN_NAME", TypeInfo::VARCHAR),
    ("COLUMN_TYPE", TypeInfo::SMALLINT),
    ("DATA_TYPE", TypeInfo::INTEGER),
    ("TYPE_NAME", TypeInfo::VARCHAR),
    ("PRECISION", TypeInfo::INTEGER),
    ("LENGTH", TypeInfo::INTEGER),
    ("SCALE", TypeInfo::SMALLINT),
    ("RADIX", TypeInfo::SMALLINT),
    ("NULLABLE", TypeInfo::SMALLINT),
    ("REMARKS", TypeInfo::VARCHAR),
    ("CHAR_OCTET_LENGTH", TypeInfo::INTEGER),
    ("ORDINAL_POSITION", TypeInfo::INTEGER),
    ("IS_NULLABLE", TypeInfo::VARCHAR),
    ("SPECIFIC_NAME", TypeInfo::VARCHAR),
];

fn columns(defs: &[(&str, TypeInfo)]) -> Vec<ResultColumn> {
    defs.iter().map(|(n, t)| ResultColumn::new(n, t.clone())).collect()
}

fn varchar(s: &str) -> Value {
    Value::Varchar(s.to_string())
}

fn opt_varchar(s: &Option<String>) -> Value {
    s.as_ref().map_or(Value::Null, |s| varchar(s))
}

/// `SimpleResult.sortRows(new SortOrder(session, columns))`: ascending, stable.
fn sort_rows(rows: &mut [Vec<Value>], cols: &[usize]) {
    rows.sort_by(|a, b| {
        for &c in cols {
            let o = crate::value::codec::compare_values(&a[c], &b[c], 0).unwrap_or(Ordering::Equal);
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    });
}

/// `checkCatalogName(catalog)`.
fn check_catalog_name(db: &Database, catalog: &Option<String>) -> bool {
    match catalog {
        Some(c) if !c.is_empty() => *c == db.short_name,
        _ => true,
    }
}

/// `CompareLike` with the escape `\\` (`getLike(pattern)`).
fn like(pattern: &Option<String>, name: &str) -> Result<bool, DbException> {
    match pattern {
        None => Ok(true),
        Some(p) => crate::command::query::like_match(name, p, Some('\\'), false),
    }
}

/// `Database.getAllSchemas()`: the schemas by name (INFORMATION_SCHEMA is always there).
fn all_schemas(db: &Database) -> Vec<String> {
    let mut names: Vec<String> = db.schemas.keys().cloned().collect();
    let info = crate::command::information_schema::schema_name();
    if !names.iter().any(|n| *n == info) {
        names.push(info);
    }
    names.sort();
    names
}

/// `getSchemasForPattern(schemaPattern)`.
fn schemas_for_pattern(db: &Database, pattern: &Option<String>) -> Result<Vec<String>, DbException> {
    match pattern {
        None => Ok(all_schemas(db)),
        Some(p) if p.is_empty() => Ok(vec!["PUBLIC".to_string()]),
        Some(_) => {
            let mut out = Vec::new();
            for s in all_schemas(db) {
                if like(pattern, &s)? {
                    out.push(s);
                }
            }
            Ok(out)
        }
    }
}

/// `getSchemas(schema)`.
fn schemas_named(db: &Database, schema: &Option<String>) -> Vec<String> {
    match schema {
        None => all_schemas(db),
        Some(s) if s.is_empty() => vec!["PUBLIC".to_string()],
        Some(s) => {
            if db.schemas.contains_key(s) {
                vec![s.clone()]
            } else {
                Vec::new()
            }
        }
    }
}

/// A table of the table namespace as `DatabaseMetaLocal` sees it (`Table`): a table, a view or an
/// INFORMATION_SCHEMA table (by its type).
#[derive(Clone, Copy)]
enum TableRef {
    Table(i32),
    View(i32),
    Meta(usize),
}

/// A column as `DatabaseMetaLocal` reads it (`Column`).
struct MetaColumn {
    name: String,
    type_info: TypeInfo,
    nullable: bool,
    visible: bool,
    comment: Option<String>,
    /// `getDefaultSQL()`.
    default_sql: Option<String>,
    generated: bool,
    identity: bool,
}

impl TableRef {
    /// `getColumns()`: a view's and an INFORMATION_SCHEMA table's columns are nullable, visible, without default.
    fn columns(self, db: &Database) -> Vec<MetaColumn> {
        let plain = |(name, type_info): (String, TypeInfo)| MetaColumn {
            name,
            type_info,
            nullable: true,
            visible: true,
            comment: None,
            default_sql: None,
            generated: false,
            identity: false,
        };
        match self {
            TableRef::Table(id) => db
                .table(id)
                .columns
                .iter()
                .map(|c| MetaColumn {
                    name: c.name.clone(),
                    type_info: c.type_info.clone(),
                    nullable: c.nullable,
                    visible: c.visible,
                    comment: c.comment.clone(),
                    default_sql: c.default_expression.as_ref().map(crate::expression::sql::unenclosed),
                    generated: c.is_generated(),
                    identity: c.is_identity(),
                })
                .collect(),
            TableRef::View(id) => db.views[&id].columns.iter().cloned().map(plain).collect(),
            TableRef::Meta(m) => crate::command::information_schema::columns(m).into_iter().map(plain).collect(),
        }
    }

    fn comment(self, db: &Database) -> Option<String> {
        match self {
            TableRef::Table(id) => db.table(id).comment.clone(),
            TableRef::View(id) => db.views[&id].comment.clone(),
            TableRef::Meta(_) => None,
        }
    }

    /// `Table.getSQLTableType()`.
    fn sql_table_type(self, db: &Database) -> &'static str {
        match self {
            TableRef::Table(id) => {
                if db.table(id).global_temporary {
                    "GLOBAL TEMPORARY"
                } else if db.temp_object_ids.contains(&id) {
                    "LOCAL TEMPORARY"
                } else {
                    "BASE TABLE"
                }
            }
            TableRef::View(_) => "VIEW",
            TableRef::Meta(m) => {
                if crate::command::information_schema::META_TABLES[m].1 {
                    "VIEW"
                } else {
                    "BASE TABLE"
                }
            }
        }
    }
}

/// `TableSynonym.getSynonymFor()`.
fn synonym_target(db: &Database, syn: &crate::schema::Synonym) -> Option<TableRef> {
    let s = db.schemas.get(&syn.for_schema)?;
    s.tables
        .get(&syn.for_name)
        .map(|&id| TableRef::Table(id))
        .or_else(|| s.views.get(&syn.for_name).map(|&id| TableRef::View(id)))
}

/// `getTablesForPattern(schema, tablePattern)`: the tables, views and synonyms of a schema whose name matches,
/// as (name, table, whether it is a synonym); a synonym stands for its table. Local temporary tables are in no
/// schema (`Schema.getAllTablesAndViews`).
fn tables_for_pattern(
    db: &Database,
    schema: &str,
    pattern: &Option<String>,
) -> Result<Vec<(String, TableRef, bool)>, DbException> {
    let mut out = Vec::new();
    if schema == crate::command::information_schema::schema_name() {
        for (m, t) in crate::command::information_schema::META_TABLES.iter().enumerate() {
            if like(pattern, t.0)? {
                out.push((t.0.to_string(), TableRef::Meta(m), false));
            }
        }
    }
    let Some(s) = db.schemas.get(schema) else { return Ok(out) };
    for (name, &id) in &s.tables {
        if like(pattern, name)? {
            out.push((name.clone(), TableRef::Table(id), false));
        }
    }
    for (name, &id) in &s.views {
        if like(pattern, name)? {
            out.push((name.clone(), TableRef::View(id), false));
        }
    }
    for (name, id) in &s.synonyms {
        if like(pattern, name)? {
            if let Some(t) = db.synonyms.get(id).and_then(|syn| synonym_target(db, syn)) {
                out.push((name.clone(), t, true));
            }
        }
    }
    Ok(out)
}

/// `checkSchema(schemaName, schema)`.
fn check_schema(db: &Database, name: &Option<String>, schema: &str) -> bool {
    match name {
        None => true,
        Some(n) if n.is_empty() => schema == db.main_schema().name,
        Some(n) => n == schema,
    }
}

/// `DatabaseMetaLocal.getSchemas(catalog, schemaPattern)`.
fn get_schemas(db: &Database, catalog: Option<String>, pattern: Option<String>) -> Result<LocalResult, DbException> {
    let cols = columns(&[("TABLE_SCHEM", TypeInfo::VARCHAR), ("TABLE_CATALOG", TypeInfo::VARCHAR)]);
    let mut rows = Vec::new();
    if !check_catalog_name(db, &catalog) {
        return Ok(LocalResult { columns: cols, rows });
    }
    for s in all_schemas(db) {
        if like(&pattern, &s)? {
            rows.push(vec![varchar(&s), Value::Varchar(db.short_name.clone())]);
        }
    }
    sort_rows(&mut rows, &[0]);
    Ok(LocalResult { columns: cols, rows })
}

/// `DatabaseMetaLocal.getProcedures`: a row per Java method of a function alias (`<name>_<n>`; an alias whose
/// methods do not load is left out) and one per user-defined aggregate.
fn get_procedures(
    db: &Database,
    catalog: Option<String>,
    schema_pattern: Option<String>,
    procedure_pattern: Option<String>,
) -> Result<LocalResult, DbException> {
    // DatabaseMetaData.procedureNoResult / procedureReturnsResult
    const NO_RESULT: i16 = 1;
    const RETURNS_RESULT: i16 = 2;
    let cols = columns(&[
        ("PROCEDURE_CAT", TypeInfo::VARCHAR),
        ("PROCEDURE_SCHEM", TypeInfo::VARCHAR),
        ("PROCEDURE_NAME", TypeInfo::VARCHAR),
        ("RESERVED1", TypeInfo::NULL),
        ("RESERVED2", TypeInfo::NULL),
        ("RESERVED3", TypeInfo::NULL),
        ("REMARKS", TypeInfo::VARCHAR),
        ("PROCEDURE_TYPE", TypeInfo::SMALLINT),
        ("SPECIFIC_NAME", TypeInfo::VARCHAR),
    ]);
    let mut rows = Vec::new();
    if !check_catalog_name(db, &catalog) {
        return Ok(LocalResult { columns: cols, rows });
    }
    let mut add = |schema: &str, name: &str, comment: &Option<String>, ty: i16, specific: String| {
        rows.push(vec![
            Value::Varchar(db.short_name.clone()),
            varchar(schema),
            varchar(name),
            Value::Null,
            Value::Null,
            Value::Null,
            opt_varchar(comment),
            Value::Smallint(ty),
            Value::Varchar(specific),
        ]);
    };
    for schema in schemas_for_pattern(db, &schema_pattern)? {
        for f in db.function_aliases.values().filter(|f| f.schema == schema) {
            if !like(&procedure_pattern, &f.name)? {
                continue;
            }
            let Ok(methods) = f.java_methods() else { continue };
            for (i, &m) in methods.iter().enumerate() {
                let returns = crate::schema::function_alias::method(m).ret.type_info().value_type != vt::NULL;
                let ty = if returns { RETURNS_RESULT } else { NO_RESULT };
                add(&schema, &f.name, &f.comment, ty, format!("{}_{}", f.name, i + 1));
            }
        }
        for a in db.user_aggregates.values().filter(|a| a.schema == schema) {
            if like(&procedure_pattern, &a.name)? {
                add(&schema, &a.name, &a.comment, RETURNS_RESULT, a.name.clone());
            }
        }
    }
    sort_rows(&mut rows, &[1, 2, 8]);
    Ok(LocalResult { columns: cols, rows })
}

/// `TABLE_TYPES`, sorted.
const TABLE_TYPES: [&str; 5] = ["BASE TABLE", "GLOBAL TEMPORARY", "LOCAL TEMPORARY", "SYNONYM", "VIEW"];

/// `DatabaseMetaLocal.getTables`.
fn get_tables(
    db: &Database,
    catalog: Option<String>,
    schema_pattern: Option<String>,
    table_pattern: Option<String>,
    types: Option<Vec<String>>,
) -> Result<LocalResult, DbException> {
    let cols = columns(&[
        ("TABLE_CAT", TypeInfo::VARCHAR),
        ("TABLE_SCHEM", TypeInfo::VARCHAR),
        ("TABLE_NAME", TypeInfo::VARCHAR),
        ("TABLE_TYPE", TypeInfo::VARCHAR),
        ("REMARKS", TypeInfo::VARCHAR),
        ("TYPE_CAT", TypeInfo::VARCHAR),
        ("TYPE_SCHEM", TypeInfo::VARCHAR),
        ("TYPE_NAME", TypeInfo::VARCHAR),
        ("SELF_REFERENCING_COL_NAME", TypeInfo::VARCHAR),
        ("REF_GENERATION", TypeInfo::VARCHAR),
    ]);
    let mut rows = Vec::new();
    if !check_catalog_name(db, &catalog) {
        return Ok(LocalResult { columns: cols, rows });
    }
    let types_set: Option<Vec<&str>> = match &types {
        Some(list) => {
            let mut set = Vec::new();
            for t in list {
                if let Some(x) = TABLE_TYPES.iter().find(|x| **x == t.as_str()) {
                    set.push(*x);
                } else if t == "TABLE" {
                    set.push("BASE TABLE");
                }
            }
            if set.is_empty() {
                return Ok(LocalResult { columns: cols, rows });
            }
            Some(set)
        }
        None => None,
    };
    for schema in schemas_for_pattern(db, &schema_pattern)? {
        for (name, t, synonym) in tables_for_pattern(db, &schema, &table_pattern)? {
            let ty = if synonym { "SYNONYM" } else { t.sql_table_type(db) };
            if types_set.as_ref().is_some_and(|s| !s.contains(&ty)) {
                continue;
            }
            rows.push(vec![
                Value::Varchar(db.short_name.clone()),
                varchar(&schema),
                varchar(&name),
                varchar(ty),
                opt_varchar(&t.comment(db)),
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
            ]);
        }
    }
    sort_rows(&mut rows, &[3, 1, 2]);
    Ok(LocalResult { columns: cols, rows })
}

/// `DataType.convertTypeToSQLType(type)` (`java.sql.Types`).
fn sql_type(t: &TypeInfo) -> i32 {
    match t.value_type {
        vt::NULL => 0,
        vt::CHAR => 1,
        vt::VARCHAR | vt::VARCHAR_IGNORECASE => 12,
        vt::CLOB => 2005,
        vt::BINARY | vt::UUID => -2,
        vt::VARBINARY => -3,
        vt::BLOB => 2004,
        vt::BOOLEAN => 16,
        vt::TINYINT => -6,
        vt::SMALLINT => 5,
        vt::INTEGER => 4,
        vt::BIGINT => -5,
        vt::NUMERIC => {
            if t.ext.is_some() {
                3
            } else {
                2
            }
        }
        vt::REAL | vt::DOUBLE if t.declared_precision() >= 0 => 6,
        vt::REAL => 7,
        vt::DOUBLE => 8,
        vt::DECFLOAT => 2,
        vt::DATE => 91,
        vt::TIME => 92,
        vt::TIME_TZ => 2013,
        vt::TIMESTAMP => 93,
        vt::TIMESTAMP_TZ => 2014,
        vt::JAVA_OBJECT => 2000,
        vt::ARRAY => 2003,
        _ => 1111,
    }
}

/// `ValueInteger.get(MathUtils.convertLongToInt(x))`.
fn int_value(x: i64) -> Value {
    Value::Integer(x.clamp(i32::MIN as i64, i32::MAX as i64) as i32)
}

/// `ValueSmallint.get(MathUtils.convertIntToShort(x))`.
fn smallint_value(x: i64) -> Value {
    Value::Smallint(x.clamp(i16::MIN as i64, i16::MAX as i64) as i16)
}

/// `getRadix(valueType, false)`.
fn radix(value_type: i32) -> Value {
    match value_type {
        vt::NUMERIC | vt::DECFLOAT => Value::Integer(10),
        vt::TINYINT | vt::SMALLINT | vt::INTEGER | vt::BIGINT | vt::REAL | vt::DOUBLE => Value::Integer(2),
        _ => Value::Null,
    }
}

/// `DatabaseMetaLocal.getColumns`.
fn get_columns(
    db: &Database,
    catalog: Option<String>,
    schema_pattern: Option<String>,
    table_pattern: Option<String>,
    column_pattern: Option<String>,
) -> Result<LocalResult, DbException> {
    let cols = columns(&[
        ("TABLE_CAT", TypeInfo::VARCHAR),
        ("TABLE_SCHEM", TypeInfo::VARCHAR),
        ("TABLE_NAME", TypeInfo::VARCHAR),
        ("COLUMN_NAME", TypeInfo::VARCHAR),
        ("DATA_TYPE", TypeInfo::INTEGER),
        ("TYPE_NAME", TypeInfo::VARCHAR),
        ("COLUMN_SIZE", TypeInfo::INTEGER),
        ("BUFFER_LENGTH", TypeInfo::INTEGER),
        ("DECIMAL_DIGITS", TypeInfo::INTEGER),
        ("NUM_PREC_RADIX", TypeInfo::INTEGER),
        ("NULLABLE", TypeInfo::INTEGER),
        ("REMARKS", TypeInfo::VARCHAR),
        ("COLUMN_DEF", TypeInfo::VARCHAR),
        ("SQL_DATA_TYPE", TypeInfo::INTEGER),
        ("SQL_DATETIME_SUB", TypeInfo::INTEGER),
        ("CHAR_OCTET_LENGTH", TypeInfo::INTEGER),
        ("ORDINAL_POSITION", TypeInfo::INTEGER),
        ("IS_NULLABLE", TypeInfo::VARCHAR),
        ("SCOPE_CATALOG", TypeInfo::VARCHAR),
        ("SCOPE_SCHEMA", TypeInfo::VARCHAR),
        ("SCOPE_TABLE", TypeInfo::VARCHAR),
        ("SOURCE_DATA_TYPE", TypeInfo::SMALLINT),
        ("IS_AUTOINCREMENT", TypeInfo::VARCHAR),
        ("IS_GENERATEDCOLUMN", TypeInfo::VARCHAR),
    ]);
    let mut rows = Vec::new();
    if !check_catalog_name(db, &catalog) {
        return Ok(LocalResult { columns: cols, rows });
    }
    for schema in schemas_for_pattern(db, &schema_pattern)? {
        for (name, t, _) in tables_for_pattern(db, &schema, &table_pattern)? {
            let mut ordinal = 0;
            for c in t.columns(db) {
                if !c.visible {
                    continue;
                }
                ordinal += 1;
                if !like(&column_pattern, &c.name)? {
                    continue;
                }
                let ty = &c.type_info;
                let precision = int_value(ty.get_precision());
                rows.push(vec![
                    Value::Varchar(db.short_name.clone()),
                    varchar(&schema),
                    varchar(&name),
                    varchar(&c.name),
                    Value::Integer(sql_type(ty)),
                    varchar(&ty.declared_type_name()),
                    precision.clone(),
                    Value::Null,
                    Value::Integer(ty.get_scale()),
                    radix(ty.value_type),
                    Value::Integer(if c.nullable { 1 } else { 0 }),
                    opt_varchar(&c.comment),
                    if c.generated { Value::Null } else { opt_varchar(&c.default_sql) },
                    Value::Null,
                    Value::Null,
                    precision,
                    Value::Integer(ordinal),
                    varchar(if c.nullable { "YES" } else { "NO" }),
                    Value::Null,
                    Value::Null,
                    Value::Null,
                    Value::Null,
                    varchar(if c.identity { "YES" } else { "NO" }),
                    varchar(if c.generated { "YES" } else { "NO" }),
                ]);
            }
        }
    }
    sort_rows(&mut rows, &[1, 2, 16]);
    Ok(LocalResult { columns: cols, rows })
}

/// `DatabaseMetaLocal.getPrimaryKeys`.
fn get_primary_keys(
    db: &Database,
    catalog: Option<String>,
    schema: Option<String>,
    table: Option<String>,
) -> Result<LocalResult, DbException> {
    let Some(table) = table else { return Err(DbException::get_invalid_value("table", "null")) };
    let cols = columns(&[
        ("TABLE_CAT", TypeInfo::VARCHAR),
        ("TABLE_SCHEM", TypeInfo::VARCHAR),
        ("TABLE_NAME", TypeInfo::VARCHAR),
        ("COLUMN_NAME", TypeInfo::VARCHAR),
        ("KEY_SEQ", TypeInfo::SMALLINT),
        ("PK_NAME", TypeInfo::VARCHAR),
    ]);
    let mut rows = Vec::new();
    if !check_catalog_name(db, &catalog) {
        return Ok(LocalResult { columns: cols, rows });
    }
    for s in schemas_named(db, &schema) {
        let Some(id) = db.find_table(&s, &table) else { continue };
        let t = db.table(id);
        for cid in &t.constraints {
            let c = &db.constraints[cid];
            if !matches!(c.kind, ConstraintKind::Unique { primary_key: true, .. }) || c.table_id != id {
                continue;
            }
            for (i, ic) in c.columns.iter().enumerate() {
                rows.push(vec![
                    Value::Varchar(db.short_name.clone()),
                    varchar(&s),
                    varchar(&t.name),
                    varchar(&t.columns[ic.column_id].name),
                    Value::Smallint(i as i16 + 1),
                    varchar(&c.name),
                ]);
            }
        }
    }
    sort_rows(&mut rows, &[3]);
    Ok(LocalResult { columns: cols, rows })
}

/// `DatabaseMetaLocal.getIndexInfo`.
fn get_index_info(
    db: &Database,
    catalog: Option<String>,
    schema: Option<String>,
    table: Option<String>,
    unique: bool,
    _approximate: bool,
) -> Result<LocalResult, DbException> {
    let Some(table) = table else { return Err(DbException::get_invalid_value("table", "null")) };
    let cols = columns(&[
        ("TABLE_CAT", TypeInfo::VARCHAR),
        ("TABLE_SCHEM", TypeInfo::VARCHAR),
        ("TABLE_NAME", TypeInfo::VARCHAR),
        ("NON_UNIQUE", TypeInfo::BOOLEAN),
        ("INDEX_QUALIFIER", TypeInfo::VARCHAR),
        ("INDEX_NAME", TypeInfo::VARCHAR),
        ("TYPE", TypeInfo::SMALLINT),
        ("ORDINAL_POSITION", TypeInfo::SMALLINT),
        ("COLUMN_NAME", TypeInfo::VARCHAR),
        ("ASC_OR_DESC", TypeInfo::VARCHAR),
        ("CARDINALITY", TypeInfo::BIGINT),
        ("PAGES", TypeInfo::BIGINT),
        ("FILTER_CONDITION", TypeInfo::VARCHAR),
    ]);
    let mut rows = Vec::new();
    if !check_catalog_name(db, &catalog) {
        return Ok(LocalResult { columns: cols, rows });
    }
    for s in schemas_named(db, &schema) {
        let Some(id) = db.find_table(&s, &table) else { continue };
        let t = db.table(id);
        for iid in &t.indexes {
            let index = &db.indexes[iid];
            if unique && index.unique_column_count == 0 {
                continue;
            }
            // getRowCountApproximation: the size of the index map (the row map for a delegate index)
            let map = match index.storage {
                IndexStorage::Secondary(m) => m,
                IndexStorage::Delegate | IndexStorage::Spatial(_) => t.primary.map,
            };
            let cardinality = db.store.store().size_of(map).unwrap_or(0);
            let ty = if index.index_type.hash { 2 } else { 3 };
            for (i, ic) in index.columns.iter().enumerate() {
                let non_unique = i >= index.unique_column_count;
                if unique && non_unique {
                    break;
                }
                rows.push(vec![
                    Value::Varchar(db.short_name.clone()),
                    varchar(&s),
                    varchar(&t.name),
                    Value::Boolean(non_unique),
                    Value::Varchar(db.short_name.clone()),
                    varchar(&index.name),
                    Value::Smallint(ty),
                    Value::Smallint(i as i16 + 1),
                    varchar(&t.columns[ic.column_id].name),
                    varchar(if ic.sort_type & sort_order::DESCENDING != 0 { "D" } else { "A" }),
                    Value::Bigint(cardinality),
                    Value::Bigint(0),
                    Value::Null,
                ]);
            }
        }
    }
    sort_rows(&mut rows, &[3, 6, 5, 7]);
    Ok(LocalResult { columns: cols, rows })
}

/// `Right.getGrantedObject()` when it is a table or view: its schema, name and columns.
fn granted_table(db: &Database, r: &crate::schema::Right) -> Option<(String, String, Vec<String>)> {
    if r.granted_role.is_some() {
        return None;
    }
    match r.object {
        RightObject::Table(id) => {
            let t = db.tables.get(&id)?;
            Some((t.schema.clone(), t.name.clone(), t.columns.iter().map(|c| c.name.clone()).collect()))
        }
        RightObject::View(id) => {
            let v = db.views.get(&id)?;
            Some((v.schema.clone(), v.name.clone(), v.columns.iter().map(|c| c.0.clone()).collect()))
        }
        _ => None,
    }
}

/// `addPrivileges`: a row per right in the mask (per matching column when `columns` is given).
#[allow(clippy::too_many_arguments)]
fn add_privileges(
    rows: &mut Vec<Vec<Value>>,
    db: &Database,
    schema: &str,
    table: &str,
    grantee: &str,
    mask: i32,
    columns: Option<(&Option<String>, &[String])>,
) -> Result<(), DbException> {
    let admin = db.users.get(grantee).is_some_and(|u| u.admin);
    let grantable = varchar(if admin { "YES" } else { "NO" });
    for (bit, right) in
        [(right::SELECT, "SELECT"), (right::INSERT, "INSERT"), (right::UPDATE, "UPDATE"), (right::DELETE, "DELETE")]
    {
        if mask & bit == 0 {
            continue;
        }
        match columns {
            None => rows.push(vec![
                Value::Varchar(db.short_name.clone()),
                varchar(schema),
                varchar(table),
                Value::Null,
                varchar(grantee),
                varchar(right),
                grantable.clone(),
            ]),
            Some((pattern, names)) => {
                for c in names {
                    if !like(pattern, c)? {
                        continue;
                    }
                    rows.push(vec![
                        Value::Varchar(db.short_name.clone()),
                        varchar(schema),
                        varchar(table),
                        varchar(c),
                        Value::Null,
                        varchar(grantee),
                        varchar(right),
                        grantable.clone(),
                    ]);
                }
            }
        }
    }
    Ok(())
}

/// `DatabaseMetaLocal.getColumnPrivileges`.
fn get_column_privileges(
    db: &Database,
    catalog: Option<String>,
    schema: Option<String>,
    table: Option<String>,
    column_pattern: Option<String>,
) -> Result<LocalResult, DbException> {
    let Some(table) = table else { return Err(DbException::get_invalid_value("table", "null")) };
    let cols = columns(&[
        ("TABLE_CAT", TypeInfo::VARCHAR),
        ("TABLE_SCHEM", TypeInfo::VARCHAR),
        ("TABLE_NAME", TypeInfo::VARCHAR),
        ("COLUMN_NAME", TypeInfo::VARCHAR),
        ("GRANTOR", TypeInfo::VARCHAR),
        ("GRANTEE", TypeInfo::VARCHAR),
        ("PRIVILEGE", TypeInfo::VARCHAR),
        ("IS_GRANTABLE", TypeInfo::VARCHAR),
    ]);
    let mut rows = Vec::new();
    if !check_catalog_name(db, &catalog) {
        return Ok(LocalResult { columns: cols, rows });
    }
    for r in db.rights.values() {
        let Some((s, name, names)) = granted_table(db, r) else { continue };
        if name != table || !check_schema(db, &schema, &s) {
            continue;
        }
        add_privileges(&mut rows, db, &s, &name, &r.grantee, r.mask, Some((&column_pattern, &names)))?;
    }
    sort_rows(&mut rows, &[3, 6]);
    Ok(LocalResult { columns: cols, rows })
}

/// `DatabaseMetaLocal.getTablePrivileges`.
fn get_table_privileges(
    db: &Database,
    catalog: Option<String>,
    schema_pattern: Option<String>,
    table_pattern: Option<String>,
) -> Result<LocalResult, DbException> {
    let cols = columns(&[
        ("TABLE_CAT", TypeInfo::VARCHAR),
        ("TABLE_SCHEM", TypeInfo::VARCHAR),
        ("TABLE_NAME", TypeInfo::VARCHAR),
        ("GRANTOR", TypeInfo::VARCHAR),
        ("GRANTEE", TypeInfo::VARCHAR),
        ("PRIVILEGE", TypeInfo::VARCHAR),
        ("IS_GRANTABLE", TypeInfo::VARCHAR),
    ]);
    let mut rows = Vec::new();
    if !check_catalog_name(db, &catalog) {
        return Ok(LocalResult { columns: cols, rows });
    }
    for r in db.rights.values() {
        let Some((s, name, _)) = granted_table(db, r) else { continue };
        if !like(&table_pattern, &name)? {
            continue;
        }
        match &schema_pattern {
            Some(p) if p.is_empty() => {
                if s != db.main_schema().name {
                    continue;
                }
            }
            _ => {
                if !like(&schema_pattern, &s)? {
                    continue;
                }
            }
        }
        add_privileges(&mut rows, db, &s, &name, &r.grantee, r.mask, None)?;
    }
    sort_rows(&mut rows, &[1, 2, 5]);
    Ok(LocalResult { columns: cols, rows })
}

/// The primary key constraint of a table (`Constraint.Type.PRIMARY_KEY` among `getConstraints()`).
fn primary_key(db: &Database, id: i32) -> Option<&crate::schema::Constraint> {
    db.table(id)
        .constraints
        .iter()
        .map(|cid| &db.constraints[cid])
        .find(|c| matches!(c.kind, ConstraintKind::Unique { primary_key: true, .. }) && c.table_id == id)
}

/// `DatabaseMetaLocal.getBestRowIdentifier`: the primary key's columns, whatever the scope and nullability asked.
fn get_best_row_identifier(
    db: &Database,
    catalog: Option<String>,
    schema: Option<String>,
    table: Option<String>,
) -> Result<LocalResult, DbException> {
    let Some(table) = table else { return Err(DbException::get_invalid_value("table", "null")) };
    // DatabaseMetaData.bestRowSession, bestRowNotPseudo
    const BEST_ROW_SESSION: i16 = 2;
    const BEST_ROW_NOT_PSEUDO: i16 = 1;
    let mut rows = Vec::new();
    let cols = columns(VERSION_COLUMNS);
    if !check_catalog_name(db, &catalog) {
        return Ok(LocalResult { columns: cols, rows });
    }
    for s in schemas_named(db, &schema) {
        let Some(id) = db.find_table(&s, &table) else { continue };
        let t = db.table(id);
        if let Some(pk) = primary_key(db, id) {
            for ic in &pk.columns {
                let c = &t.columns[ic.column_id];
                let ty = &c.type_info;
                rows.push(vec![
                    Value::Smallint(BEST_ROW_SESSION),
                    varchar(&c.name),
                    Value::Integer(sql_type(ty)),
                    varchar(&ty.declared_type_name()),
                    int_value(ty.get_precision()),
                    Value::Null,
                    if data_type(ty.value_type).supports_scale {
                        smallint_value(ty.get_scale() as i64)
                    } else {
                        Value::Null
                    },
                    Value::Smallint(BEST_ROW_NOT_PSEUDO),
                ]);
            }
        }
    }
    Ok(LocalResult { columns: cols, rows })
}

/// `initCrossReferenceResult()`.
fn cross_reference_columns() -> Vec<ResultColumn> {
    columns(&[
        ("PKTABLE_CAT", TypeInfo::VARCHAR),
        ("PKTABLE_SCHEM", TypeInfo::VARCHAR),
        ("PKTABLE_NAME", TypeInfo::VARCHAR),
        ("PKCOLUMN_NAME", TypeInfo::VARCHAR),
        ("FKTABLE_CAT", TypeInfo::VARCHAR),
        ("FKTABLE_SCHEM", TypeInfo::VARCHAR),
        ("FKTABLE_NAME", TypeInfo::VARCHAR),
        ("FKCOLUMN_NAME", TypeInfo::VARCHAR),
        ("KEY_SEQ", TypeInfo::SMALLINT),
        ("UPDATE_RULE", TypeInfo::SMALLINT),
        ("DELETE_RULE", TypeInfo::SMALLINT),
        ("FK_NAME", TypeInfo::VARCHAR),
        ("PK_NAME", TypeInfo::VARCHAR),
        ("DEFERRABILITY", TypeInfo::SMALLINT),
    ])
}

/// `getRefAction(action)` (`DatabaseMetaData.importedKey*`).
fn ref_action(a: &ConstraintAction) -> Value {
    Value::Smallint(match a {
        ConstraintAction::Cascade => 0,
        ConstraintAction::Restrict => 1,
        ConstraintAction::SetNull => 2,
        ConstraintAction::SetDefault => 4,
    })
}

/// `addCrossReferenceResult`: a row per column of a referential constraint.
fn add_cross_reference(rows: &mut Vec<Vec<Value>>, db: &Database, fk: &crate::schema::Constraint) {
    // DatabaseMetaData.importedKeyNotDeferrable
    const NOT_DEFERRABLE: i16 = 7;
    let ConstraintKind::Referential { ref_table, ref_columns, ref_constraint, delete_action, update_action, .. } =
        &fk.kind
    else {
        return;
    };
    let pk_table = db.table(*ref_table);
    let fk_table = db.table(fk.table_id);
    let pk_name = db.constraints.get(ref_constraint).map(|c| c.name.clone());
    for (j, ic) in fk.columns.iter().enumerate() {
        rows.push(vec![
            Value::Varchar(db.short_name.clone()),
            varchar(&pk_table.schema),
            varchar(&pk_table.name),
            varchar(&pk_table.columns[ref_columns[j].column_id].name),
            Value::Varchar(db.short_name.clone()),
            varchar(&fk_table.schema),
            varchar(&fk_table.name),
            varchar(&fk_table.columns[ic.column_id].name),
            Value::Smallint(j as i16 + 1),
            ref_action(update_action),
            ref_action(delete_action),
            varchar(&fk.name),
            opt_varchar(&pk_name),
            Value::Smallint(NOT_DEFERRABLE),
        ]);
    }
}

/// The referential constraints among a table's constraints (`getConstraints()`: its own and those referencing it).
fn referential_constraints(db: &Database, id: i32) -> impl Iterator<Item = &crate::schema::Constraint> {
    db.table(id)
        .constraints
        .iter()
        .map(|cid| &db.constraints[cid])
        .filter(|c| matches!(c.kind, ConstraintKind::Referential { .. }))
}

fn referenced_table(c: &crate::schema::Constraint) -> i32 {
    match c.kind {
        ConstraintKind::Referential { ref_table, .. } => ref_table,
        _ => -1,
    }
}

/// `DatabaseMetaLocal.getImportedKeys`.
fn get_imported_keys(
    db: &Database,
    catalog: Option<String>,
    schema: Option<String>,
    table: Option<String>,
) -> Result<LocalResult, DbException> {
    let Some(table) = table else { return Err(DbException::get_invalid_value("table", "null")) };
    let mut rows = Vec::new();
    if check_catalog_name(db, &catalog) {
        for s in schemas_named(db, &schema) {
            let Some(id) = db.find_table(&s, &table) else { continue };
            for fk in referential_constraints(db, id).filter(|c| c.table_id == id) {
                add_cross_reference(&mut rows, db, fk);
            }
        }
    }
    sort_rows(&mut rows, &[1, 2, 8]);
    Ok(LocalResult { columns: cross_reference_columns(), rows })
}

/// `DatabaseMetaLocal.getExportedKeys`.
fn get_exported_keys(
    db: &Database,
    catalog: Option<String>,
    schema: Option<String>,
    table: Option<String>,
) -> Result<LocalResult, DbException> {
    let Some(table) = table else { return Err(DbException::get_invalid_value("table", "null")) };
    let mut rows = Vec::new();
    if check_catalog_name(db, &catalog) {
        for s in schemas_named(db, &schema) {
            let Some(id) = db.find_table(&s, &table) else { continue };
            for fk in referential_constraints(db, id).filter(|c| referenced_table(c) == id) {
                add_cross_reference(&mut rows, db, fk);
            }
        }
    }
    sort_rows(&mut rows, &[5, 6, 8]);
    Ok(LocalResult { columns: cross_reference_columns(), rows })
}

/// `DatabaseMetaLocal.getCrossReference`.
fn get_cross_reference(
    db: &Database,
    primary_catalog: Option<String>,
    primary_schema: Option<String>,
    primary_table: Option<String>,
    foreign_catalog: Option<String>,
    foreign_schema: Option<String>,
    foreign_table: Option<String>,
) -> Result<LocalResult, DbException> {
    let Some(primary_table) = primary_table else {
        return Err(DbException::get_invalid_value("primaryTable", "null"));
    };
    let Some(foreign_table) = foreign_table else {
        return Err(DbException::get_invalid_value("foreignTable", "null"));
    };
    let mut rows = Vec::new();
    if check_catalog_name(db, &primary_catalog) && check_catalog_name(db, &foreign_catalog) {
        for s in schemas_named(db, &foreign_schema) {
            let Some(id) = db.find_table(&s, &foreign_table) else { continue };
            for fk in referential_constraints(db, id).filter(|c| c.table_id == id) {
                let pk_table = db.table(referenced_table(fk));
                if pk_table.name != primary_table || !check_schema(db, &primary_schema, &pk_table.schema) {
                    continue;
                }
                add_cross_reference(&mut rows, db, fk);
            }
        }
    }
    sort_rows(&mut rows, &[5, 6, 8]);
    Ok(LocalResult { columns: cross_reference_columns(), rows })
}

/// `org.h2.value.DataType`: what `getTypeInfo` and the scale columns read of a value type.
struct DataType {
    sql_type: i32,
    max_precision: i64,
    prefix: Option<String>,
    suffix: Option<String>,
    params: Option<&'static str>,
    case_sensitive: bool,
    supports_scale: bool,
    max_scale: i32,
    default_scale: i32,
}

/// `DataType.getDataType(type)`, as `DataType`'s static initializer builds it (the first entry of a value type).
fn data_type(t: i32) -> DataType {
    const MAX_STRING_LENGTH: i64 = 1_000_000_000;
    const MAX_NUMERIC_PRECISION: i64 = 100_000;
    let d = |sql_type: i32, max_precision: i64| DataType {
        sql_type,
        max_precision,
        prefix: None,
        suffix: None,
        params: None,
        case_sensitive: false,
        supports_scale: false,
        max_scale: 0,
        default_scale: 0,
    };
    let quoted = |dt: DataType, prefix: &str, suffix: &str| DataType {
        prefix: Some(prefix.to_string()),
        suffix: Some(suffix.to_string()),
        ..dt
    };
    // createString / createBinary / createLob
    let string = |sql_type: i32, case_sensitive: bool, prefix: &str, max: i64| DataType {
        params: Some("LENGTH"),
        case_sensitive,
        ..quoted(d(sql_type, max), prefix, "'")
    };
    // createDate
    let date = |sql_type: i32, max: i64, prefix: &str, scale: bool| {
        let dt = quoted(d(sql_type, max), &format!("{prefix} '"), "'");
        if scale { DataType { params: Some("SCALE"), supports_scale: true, max_scale: 9, ..dt } } else { dt }
    };
    match t {
        vt::NULL => d(0, 1),
        vt::CHAR => string(1, true, "'", MAX_STRING_LENGTH),
        vt::VARCHAR => string(12, true, "'", MAX_STRING_LENGTH),
        vt::CLOB => string(2005, true, "'", i64::MAX),
        vt::VARCHAR_IGNORECASE => string(12, false, "'", MAX_STRING_LENGTH),
        vt::BINARY => string(-2, false, "X'", MAX_STRING_LENGTH),
        vt::VARBINARY => string(-3, false, "X'", MAX_STRING_LENGTH),
        vt::BLOB => string(2004, false, "X'", i64::MAX),
        vt::BOOLEAN => d(16, 1),
        vt::TINYINT => d(-6, 8),
        vt::SMALLINT => d(5, 16),
        vt::INTEGER => d(4, 32),
        vt::BIGINT => d(-5, 64),
        vt::NUMERIC => DataType {
            params: Some("PRECISION,SCALE"),
            supports_scale: true,
            max_scale: 100_000,
            ..d(2, MAX_NUMERIC_PRECISION)
        },
        vt::REAL => d(7, 24),
        vt::DOUBLE => d(8, 53),
        vt::DECFLOAT => DataType { params: Some("PRECISION"), ..d(2, MAX_NUMERIC_PRECISION) },
        vt::DATE => date(91, 10, "DATE", false),
        vt::TIME => date(92, 18, "TIME", true),
        vt::TIME_TZ => date(2013, 24, "TIME WITH TIME ZONE", true),
        vt::TIMESTAMP => date(93, 29, "TIMESTAMP", true),
        vt::TIMESTAMP_TZ => date(2014, 35, "TIMESTAMP WITH TIME ZONE", true),
        t if (vt::INTERVAL_YEAR..=vt::INTERVAL_MINUTE_TO_SECOND).contains(&t) => {
            // addInterval: the qualifier is the type name after "INTERVAL "
            let qualifier = &type_name(t)["INTERVAL ".len()..];
            let dt = quoted(d(1111, 18), "INTERVAL '", &format!("' {qualifier}"));
            if matches!(t - vt::INTERVAL_YEAR, 5 | 9 | 11 | 12) {
                DataType { params: Some("PRECISION,SCALE"), supports_scale: true, max_scale: 9, default_scale: 6, ..dt }
            } else {
                DataType { params: Some("PRECISION"), ..dt }
            }
        }
        vt::JAVA_OBJECT => string(2000, false, "X'", MAX_STRING_LENGTH),
        vt::ENUM => DataType { params: Some("ELEMENT [,...]"), ..string(1111, false, "'", MAX_STRING_LENGTH) },
        vt::GEOMETRY => DataType { params: Some("TYPE,SRID"), ..quoted(d(1111, i64::MAX), "'", "'") },
        vt::JSON => string(1111, true, "JSON '", MAX_STRING_LENGTH),
        vt::UUID => quoted(d(-2, 16), "'", "'"),
        vt::ARRAY => DataType { params: Some("CARDINALITY"), ..quoted(d(2003, 65536), "ARRAY[", "]") },
        vt::ROW => DataType { params: Some("NAME DATA_TYPE [,...]"), ..quoted(d(1111, 0), "ROW(", ")") },
        _ => d(0, 1),
    }
}

/// `DatabaseMetaLocal.getTypeInfo`: every value type but NULL, by JDBC type.
fn get_type_info() -> LocalResult {
    // DatabaseMetaData.typeNullable, typeSearchable
    const TYPE_NULLABLE: i16 = 1;
    const TYPE_SEARCHABLE: i16 = 3;
    let cols = columns(&[
        ("TYPE_NAME", TypeInfo::VARCHAR),
        ("DATA_TYPE", TypeInfo::INTEGER),
        ("PRECISION", TypeInfo::INTEGER),
        ("LITERAL_PREFIX", TypeInfo::VARCHAR),
        ("LITERAL_SUFFIX", TypeInfo::VARCHAR),
        ("CREATE_PARAMS", TypeInfo::VARCHAR),
        ("NULLABLE", TypeInfo::SMALLINT),
        ("CASE_SENSITIVE", TypeInfo::BOOLEAN),
        ("SEARCHABLE", TypeInfo::SMALLINT),
        ("UNSIGNED_ATTRIBUTE", TypeInfo::BOOLEAN),
        ("FIXED_PREC_SCALE", TypeInfo::BOOLEAN),
        ("AUTO_INCREMENT", TypeInfo::BOOLEAN),
        ("LOCAL_TYPE_NAME", TypeInfo::VARCHAR),
        ("MINIMUM_SCALE", TypeInfo::SMALLINT),
        ("MAXIMUM_SCALE", TypeInfo::SMALLINT),
        ("SQL_DATA_TYPE", TypeInfo::INTEGER),
        ("SQL_DATETIME_SUB", TypeInfo::INTEGER),
        ("NUM_PREC_RADIX", TypeInfo::INTEGER),
    ]);
    let mut rows = Vec::new();
    for i in 1..vt::TYPE_COUNT {
        let t = data_type(i);
        let name = varchar(type_name(i));
        rows.push(vec![
            name.clone(),
            Value::Integer(t.sql_type),
            int_value(t.max_precision),
            t.prefix.map_or(Value::Null, Value::Varchar),
            t.suffix.map_or(Value::Null, Value::Varchar),
            t.params.map_or(Value::Null, varchar),
            Value::Smallint(TYPE_NULLABLE),
            Value::Boolean(t.case_sensitive),
            Value::Smallint(TYPE_SEARCHABLE),
            Value::Boolean(false),
            Value::Boolean(i == vt::NUMERIC),
            Value::Boolean(crate::value::ops::is_numeric_type(i)),
            name,
            // minScale is 0 for every type
            Value::Smallint(0),
            smallint_value(t.max_scale as i64),
            Value::Null,
            Value::Null,
            radix(i),
        ]);
    }
    sort_rows(&mut rows, &[1]);
    LocalResult { columns: cols, rows }
}

/// `DatabaseMetaLocal.getProcedureColumns`: the result (`RESULT`, unless void) and parameters (`P1`...) of every
/// Java method of the matching function aliases; the column name pattern is not applied (as in H2).
fn get_procedure_columns(
    db: &Database,
    catalog: Option<String>,
    schema_pattern: Option<String>,
    procedure_pattern: Option<String>,
) -> Result<LocalResult, DbException> {
    // DatabaseMetaData.procedureColumnIn / procedureColumnReturn, columnNoNulls / columnNullableUnknown
    const COLUMN_IN: i16 = 1;
    const COLUMN_RETURN: i16 = 5;
    const NO_NULLS: i16 = 0;
    const NULLABLE_UNKNOWN: i16 = 2;
    let cols = columns(&[
        ("PROCEDURE_CAT", TypeInfo::VARCHAR),
        ("PROCEDURE_SCHEM", TypeInfo::VARCHAR),
        ("PROCEDURE_NAME", TypeInfo::VARCHAR),
        ("COLUMN_NAME", TypeInfo::VARCHAR),
        ("COLUMN_TYPE", TypeInfo::SMALLINT),
        ("DATA_TYPE", TypeInfo::INTEGER),
        ("TYPE_NAME", TypeInfo::VARCHAR),
        ("PRECISION", TypeInfo::INTEGER),
        ("LENGTH", TypeInfo::INTEGER),
        ("SCALE", TypeInfo::SMALLINT),
        ("RADIX", TypeInfo::SMALLINT),
        ("NULLABLE", TypeInfo::SMALLINT),
        ("REMARKS", TypeInfo::VARCHAR),
        ("COLUMN_DEF", TypeInfo::VARCHAR),
        ("SQL_DATA_TYPE", TypeInfo::INTEGER),
        ("SQL_DATETIME_SUB", TypeInfo::INTEGER),
        ("CHAR_OCTET_LENGTH", TypeInfo::INTEGER),
        ("ORDINAL_POSITION", TypeInfo::INTEGER),
        ("IS_NULLABLE", TypeInfo::VARCHAR),
        ("SPECIFIC_NAME", TypeInfo::VARCHAR),
    ]);
    let mut rows = Vec::new();
    if !check_catalog_name(db, &catalog) {
        return Ok(LocalResult { columns: cols, rows });
    }
    let mut add = |schema: &str, name: &str, specific: &str, ty: TypeInfo, not_null: bool, ordinal: i32| {
        let v = ty.value_type;
        let precision = int_value(ty.get_precision());
        let dt = data_type(v);
        let string = (vt::CHAR..=vt::VARCHAR_IGNORECASE).contains(&v) || (vt::BINARY..=vt::BLOB).contains(&v);
        rows.push(vec![
            Value::Varchar(db.short_name.clone()),
            varchar(schema),
            varchar(name),
            Value::Varchar(if ordinal == 0 { "RESULT".to_string() } else { format!("P{ordinal}") }),
            Value::Smallint(if ordinal == 0 { COLUMN_RETURN } else { COLUMN_IN }),
            Value::Integer(sql_type(&ty)),
            varchar(&ty.declared_type_name()),
            precision.clone(),
            precision.clone(),
            if dt.supports_scale { smallint_value(dt.default_scale as i64) } else { Value::Null },
            if crate::value::ops::is_numeric_type(v) {
                Value::Smallint(if v == vt::NUMERIC || v == vt::DECFLOAT { 10 } else { 2 })
            } else {
                Value::Null
            },
            Value::Smallint(if not_null { NO_NULLS } else { NULLABLE_UNKNOWN }),
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            if string { precision } else { Value::Null },
            Value::Integer(ordinal),
            varchar(""),
            varchar(specific),
        ]);
    };
    for schema in schemas_for_pattern(db, &schema_pattern)? {
        for f in db.function_aliases.values().filter(|f| f.schema == schema) {
            if !like(&procedure_pattern, &f.name)? {
                continue;
            }
            let Ok(methods) = f.java_methods() else { continue };
            for (i, &m) in methods.iter().enumerate() {
                let specific = format!("{}_{}", f.name, i + 1);
                let method = crate::schema::function_alias::method(m);
                let ret = method.ret.type_info();
                if ret.value_type != vt::NULL {
                    // H2 asks method.getClass().isPrimitive() (the JavaMethod's class): never primitive
                    add(&schema, &f.name, &specific, ret, false, 0);
                }
                for (o, p) in method.params.iter().enumerate() {
                    add(&schema, &f.name, &specific, p.type_info(), p.is_primitive(), o as i32 + 1);
                }
            }
        }
    }
    sort_rows(&mut rows, &[1, 2, 19]);
    Ok(LocalResult { columns: cols, rows })
}

/// `DatabaseMetaLocal.getPseudoColumns`: `_ROWID_` of every table (`getRowIdColumn()`; views and
/// INFORMATION_SCHEMA tables have none) and the invisible columns.
fn get_pseudo_columns(
    db: &Database,
    catalog: Option<String>,
    schema_pattern: Option<String>,
    table_pattern: Option<String>,
    column_pattern: Option<String>,
) -> Result<LocalResult, DbException> {
    let cols = columns(&[
        ("TABLE_CAT", TypeInfo::VARCHAR),
        ("TABLE_SCHEM", TypeInfo::VARCHAR),
        ("TABLE_NAME", TypeInfo::VARCHAR),
        ("COLUMN_NAME", TypeInfo::VARCHAR),
        ("DATA_TYPE", TypeInfo::INTEGER),
        ("COLUMN_SIZE", TypeInfo::INTEGER),
        ("DECIMAL_DIGITS", TypeInfo::INTEGER),
        ("NUM_PREC_RADIX", TypeInfo::INTEGER),
        ("COLUMN_USAGE", TypeInfo::VARCHAR),
        ("REMARKS", TypeInfo::VARCHAR),
        ("CHAR_OCTET_LENGTH", TypeInfo::INTEGER),
        ("IS_NULLABLE", TypeInfo::VARCHAR),
    ]);
    let mut rows = Vec::new();
    if !check_catalog_name(db, &catalog) {
        return Ok(LocalResult { columns: cols, rows });
    }
    for schema in schemas_for_pattern(db, &schema_pattern)? {
        for (name, t, _) in tables_for_pattern(db, &schema, &table_pattern)? {
            let mut pseudo: Vec<(String, TypeInfo, bool, Option<String>)> = Vec::new();
            if matches!(t, TableRef::Table(_)) {
                pseudo.push(("_ROWID_".to_string(), TypeInfo::BIGINT, false, None));
            }
            for c in t.columns(db) {
                if !c.visible {
                    pseudo.push((c.name, c.type_info, c.nullable, c.comment));
                }
            }
            for (column, ty, nullable, comment) in pseudo {
                if !like(&column_pattern, &column)? {
                    continue;
                }
                let precision = int_value(ty.get_precision());
                rows.push(vec![
                    Value::Varchar(db.short_name.clone()),
                    varchar(&schema),
                    varchar(&name),
                    Value::Varchar(column),
                    Value::Integer(sql_type(&ty)),
                    precision.clone(),
                    Value::Integer(ty.get_scale()),
                    radix(ty.value_type),
                    varchar("NO_USAGE_RESTRICTIONS"),
                    opt_varchar(&comment),
                    precision,
                    varchar(if nullable { "YES" } else { "NO" }),
                ]);
            }
        }
    }
    sort_rows(&mut rows, &[1, 2, 3]);
    Ok(LocalResult { columns: cols, rows })
}

/// The answers of `JdbcDatabaseMetaData`'s scalar methods.
pub fn scalar(s: &mut SessionLocal, method: &str) -> Result<Option<String>, DbException> {
    let version = FULL_VERSION;
    Ok(Some(match method {
        "getDatabaseProductName" => "H2".into(),
        "getDatabaseProductVersion" | "getDriverVersion" => version.into(),
        "getDatabaseMajorVersion" | "getDriverMajorVersion" => "2".into(),
        "getDatabaseMinorVersion" | "getDriverMinorVersion" => "3".into(),
        "getDriverName" => "H2 JDBC Driver".into(),
        "getJDBCMajorVersion" => "4".into(),
        "getSQLStateType" => "2".into(),
        "getDefaultTransactionIsolation" => "2".into(),
        "getCatalogSeparator" => ".".into(),
        "getSQLKeywords" => sql_keywords(&s.db.borrow(), s.state.old_information_schema),
        "getNumericFunctions" => help_functions("Functions (Numeric)"),
        "getStringFunctions" => help_functions("Functions (String)"),
        "getSystemFunctions" => help_functions("Functions (System)"),
        "getTimeDateFunctions" => help_functions("Functions (Time and Date)"),
        "getSearchStringEscape" => s.db.borrow().db_settings.default_escape.clone(),
        // JdbcDatabaseMetaData over defaultNullOrdering(): LOW, HIGH, FIRST, LAST
        "nullsAreSortedLow" | "nullsAreSortedHigh" | "nullsAreSortedAtStart" | "nullsAreSortedAtEnd" => {
            let ordering = s.db.borrow().default_null_ordering;
            let wanted = match method {
                "nullsAreSortedLow" => 0,
                "nullsAreSortedHigh" => 1,
                "nullsAreSortedAtStart" => 2,
                _ => 3,
            };
            (ordering == wanted).to_string()
        }
        "getURL" => {
            let url = s.db.borrow().url.clone();
            url.split(';').next().unwrap_or("").to_string()
        }
        "getUserName" => s.state.user.clone(),
        "isCatalogAtStart"
        | "storesUpperCaseIdentifiers"
        | "supportsBatchUpdates"
        | "supportsCatalogsInDataManipulation"
        | "supportsCatalogsInTableDefinitions"
        | "supportsGetGeneratedKeys"
        | "supportsResultSetType"
        | "supportsSchemasInDataManipulation"
        | "supportsSchemasInTableDefinitions"
        | "dataDefinitionCausesTransactionCommit" => "true".into(),
        "storesLowerCaseIdentifiers"
        | "storesLowerCaseQuotedIdentifiers"
        | "storesMixedCaseIdentifiers"
        | "storesMixedCaseQuotedIdentifiers"
        | "storesUpperCaseQuotedIdentifiers"
        | "supportsMixedCaseIdentifiers"
        | "supportsNamedParameters"
        | "dataDefinitionIgnoredInTransactions" => "false".into(),
        _ => return Ok(None),
    }))
}
