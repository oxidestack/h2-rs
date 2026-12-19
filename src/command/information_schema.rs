//! `org.h2.table.InformationSchemaTable`: the `INFORMATION_SCHEMA` tables, computed from the database's objects
//! when a query reads them.
//!
//! Every table's columns are upstream's; the rows of the tables h2-rs has objects for are generated as upstream
//! generates them. Tables over objects h2-rs cannot hold (sequences, domains, views, triggers, constants, synonyms,
//! routines, rights) are empty while there are none; SESSIONS shows every session to an admin (each session publishes what
//! others read of it) and SETTINGS the settings h2-rs keeps; LOCKS lists every session's table locks; SESSION_STATE
//! shows the current session's state; tables over state that is not ported (COLLATIONS) are
//! refused as unsupported.

use crate::engine::db_settings::sys;
use crate::engine::database::Database;
use crate::message::DbException;
use crate::mvstore::tx::Tx;
use crate::schema::{ConstraintKind, IndexStorage, Table};
use crate::value::Value;
use crate::value::ops::{self, Conversion};
use crate::value::type_info::{ExtTypeInfo, TypeInfo, vt};

type R<T> = Result<T, DbException>;

pub const SCHEMA_NAME: &str = "INFORMATION_SCHEMA";

/// The INFORMATION_SCHEMA's name in this database (`sysIdentifier("INFORMATION_SCHEMA")`).
pub fn schema_name() -> String {
    crate::engine::db_settings::sys(SCHEMA_NAME)
}
const CHARACTER_SET_NAME: &str = "Unicode";
/// `MetaTable.ROW_COUNT_APPROXIMATION`.
const ROW_COUNT_APPROXIMATION: i64 = 1000;

/// `InformationSchemaTable` definitions in type order: name, `isView`, `indexColumnName`, and the columns with
/// their value types (`None`: `column(name)`, a VARCHAR).
pub const META_TABLES: &[(&str, bool, Option<&str>, &[(&str, Option<i32>)])] = &[
    (
        "INFORMATION_SCHEMA_CATALOG_NAME",
        false,
        None,
        &[
            ("CATALOG_NAME", None),
        ],
    ),
    (
        "CHECK_CONSTRAINTS",
        true,
        Some("CONSTRAINT_NAME"),
        &[
            ("CONSTRAINT_CATALOG", None),
            ("CONSTRAINT_SCHEMA", None),
            ("CONSTRAINT_NAME", None),
            ("CHECK_CLAUSE", None),
        ],
    ),
    (
        "COLLATIONS",
        true,
        None,
        &[
            ("COLLATION_CATALOG", None),
            ("COLLATION_SCHEMA", None),
            ("COLLATION_NAME", None),
            ("PAD_ATTRIBUTE", None),
            ("LANGUAGE_TAG", None),
        ],
    ),
    (
        "COLUMNS",
        true,
        Some("TABLE_NAME"),
        &[
            ("TABLE_CATALOG", None),
            ("TABLE_SCHEMA", None),
            ("TABLE_NAME", None),
            ("COLUMN_NAME", None),
            ("ORDINAL_POSITION", Some(vt::INTEGER)),
            ("COLUMN_DEFAULT", None),
            ("IS_NULLABLE", None),
            ("DATA_TYPE", None),
            ("CHARACTER_MAXIMUM_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_OCTET_LENGTH", Some(vt::BIGINT)),
            ("NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("NUMERIC_PRECISION_RADIX", Some(vt::INTEGER)),
            ("NUMERIC_SCALE", Some(vt::INTEGER)),
            ("DATETIME_PRECISION", Some(vt::INTEGER)),
            ("INTERVAL_TYPE", None),
            ("INTERVAL_PRECISION", Some(vt::INTEGER)),
            ("CHARACTER_SET_CATALOG", None),
            ("CHARACTER_SET_SCHEMA", None),
            ("CHARACTER_SET_NAME", None),
            ("COLLATION_CATALOG", None),
            ("COLLATION_SCHEMA", None),
            ("COLLATION_NAME", None),
            ("DOMAIN_CATALOG", None),
            ("DOMAIN_SCHEMA", None),
            ("DOMAIN_NAME", None),
            ("MAXIMUM_CARDINALITY", Some(vt::INTEGER)),
            ("DTD_IDENTIFIER", None),
            ("IS_IDENTITY", None),
            ("IDENTITY_GENERATION", None),
            ("IDENTITY_START", Some(vt::BIGINT)),
            ("IDENTITY_INCREMENT", Some(vt::BIGINT)),
            ("IDENTITY_MAXIMUM", Some(vt::BIGINT)),
            ("IDENTITY_MINIMUM", Some(vt::BIGINT)),
            ("IDENTITY_CYCLE", None),
            ("IS_GENERATED", None),
            ("GENERATION_EXPRESSION", None),
            ("DECLARED_DATA_TYPE", None),
            ("DECLARED_NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("DECLARED_NUMERIC_SCALE", Some(vt::INTEGER)),
            ("GEOMETRY_TYPE", None),
            ("GEOMETRY_SRID", Some(vt::INTEGER)),
            ("IDENTITY_BASE", Some(vt::BIGINT)),
            ("IDENTITY_CACHE", Some(vt::BIGINT)),
            ("COLUMN_ON_UPDATE", None),
            ("IS_VISIBLE", Some(vt::BOOLEAN)),
            ("DEFAULT_ON_NULL", Some(vt::BOOLEAN)),
            ("SELECTIVITY", Some(vt::INTEGER)),
            ("REMARKS", None),
        ],
    ),
    (
        "COLUMN_PRIVILEGES",
        true,
        Some("TABLE_NAME"),
        &[
            ("GRANTOR", None),
            ("GRANTEE", None),
            ("TABLE_CATALOG", None),
            ("TABLE_SCHEMA", None),
            ("TABLE_NAME", None),
            ("COLUMN_NAME", None),
            ("PRIVILEGE_TYPE", None),
            ("IS_GRANTABLE", None),
        ],
    ),
    (
        "CONSTRAINT_COLUMN_USAGE",
        true,
        Some("TABLE_NAME"),
        &[
            ("TABLE_CATALOG", None),
            ("TABLE_SCHEMA", None),
            ("TABLE_NAME", None),
            ("COLUMN_NAME", None),
            ("CONSTRAINT_CATALOG", None),
            ("CONSTRAINT_SCHEMA", None),
            ("CONSTRAINT_NAME", None),
        ],
    ),
    (
        "DOMAINS",
        true,
        Some("DOMAIN_NAME"),
        &[
            ("DOMAIN_CATALOG", None),
            ("DOMAIN_SCHEMA", None),
            ("DOMAIN_NAME", None),
            ("DATA_TYPE", None),
            ("CHARACTER_MAXIMUM_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_OCTET_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_SET_CATALOG", None),
            ("CHARACTER_SET_SCHEMA", None),
            ("CHARACTER_SET_NAME", None),
            ("COLLATION_CATALOG", None),
            ("COLLATION_SCHEMA", None),
            ("COLLATION_NAME", None),
            ("NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("NUMERIC_PRECISION_RADIX", Some(vt::INTEGER)),
            ("NUMERIC_SCALE", Some(vt::INTEGER)),
            ("DATETIME_PRECISION", Some(vt::INTEGER)),
            ("INTERVAL_TYPE", None),
            ("INTERVAL_PRECISION", Some(vt::INTEGER)),
            ("DOMAIN_DEFAULT", None),
            ("MAXIMUM_CARDINALITY", Some(vt::INTEGER)),
            ("DTD_IDENTIFIER", None),
            ("DECLARED_DATA_TYPE", None),
            ("DECLARED_NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("DECLARED_NUMERIC_SCALE", Some(vt::INTEGER)),
            ("GEOMETRY_TYPE", None),
            ("GEOMETRY_SRID", Some(vt::INTEGER)),
            ("DOMAIN_ON_UPDATE", None),
            ("PARENT_DOMAIN_CATALOG", None),
            ("PARENT_DOMAIN_SCHEMA", None),
            ("PARENT_DOMAIN_NAME", None),
            ("REMARKS", None),
        ],
    ),
    (
        "DOMAIN_CONSTRAINTS",
        true,
        Some("DOMAIN_NAME"),
        &[
            ("CONSTRAINT_CATALOG", None),
            ("CONSTRAINT_SCHEMA", None),
            ("CONSTRAINT_NAME", None),
            ("DOMAIN_CATALOG", None),
            ("DOMAIN_SCHEMA", None),
            ("DOMAIN_NAME", None),
            ("IS_DEFERRABLE", None),
            ("INITIALLY_DEFERRED", None),
            ("REMARKS", None),
        ],
    ),
    (
        "ELEMENT_TYPES",
        true,
        None,
        &[
            ("OBJECT_CATALOG", None),
            ("OBJECT_SCHEMA", None),
            ("OBJECT_NAME", None),
            ("OBJECT_TYPE", None),
            ("COLLECTION_TYPE_IDENTIFIER", None),
            ("DATA_TYPE", None),
            ("CHARACTER_MAXIMUM_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_OCTET_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_SET_CATALOG", None),
            ("CHARACTER_SET_SCHEMA", None),
            ("CHARACTER_SET_NAME", None),
            ("COLLATION_CATALOG", None),
            ("COLLATION_SCHEMA", None),
            ("COLLATION_NAME", None),
            ("NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("NUMERIC_PRECISION_RADIX", Some(vt::INTEGER)),
            ("NUMERIC_SCALE", Some(vt::INTEGER)),
            ("DATETIME_PRECISION", Some(vt::INTEGER)),
            ("INTERVAL_TYPE", None),
            ("INTERVAL_PRECISION", Some(vt::INTEGER)),
            ("MAXIMUM_CARDINALITY", Some(vt::INTEGER)),
            ("DTD_IDENTIFIER", None),
            ("DECLARED_DATA_TYPE", None),
            ("DECLARED_NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("DECLARED_NUMERIC_SCALE", Some(vt::INTEGER)),
            ("GEOMETRY_TYPE", None),
            ("GEOMETRY_SRID", Some(vt::INTEGER)),
        ],
    ),
    (
        "FIELDS",
        true,
        None,
        &[
            ("OBJECT_CATALOG", None),
            ("OBJECT_SCHEMA", None),
            ("OBJECT_NAME", None),
            ("OBJECT_TYPE", None),
            ("ROW_IDENTIFIER", None),
            ("FIELD_NAME", None),
            ("ORDINAL_POSITION", Some(vt::INTEGER)),
            ("DATA_TYPE", None),
            ("CHARACTER_MAXIMUM_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_OCTET_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_SET_CATALOG", None),
            ("CHARACTER_SET_SCHEMA", None),
            ("CHARACTER_SET_NAME", None),
            ("COLLATION_CATALOG", None),
            ("COLLATION_SCHEMA", None),
            ("COLLATION_NAME", None),
            ("NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("NUMERIC_PRECISION_RADIX", Some(vt::INTEGER)),
            ("NUMERIC_SCALE", Some(vt::INTEGER)),
            ("DATETIME_PRECISION", Some(vt::INTEGER)),
            ("INTERVAL_TYPE", None),
            ("INTERVAL_PRECISION", Some(vt::INTEGER)),
            ("MAXIMUM_CARDINALITY", Some(vt::INTEGER)),
            ("DTD_IDENTIFIER", None),
            ("DECLARED_DATA_TYPE", None),
            ("DECLARED_NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("DECLARED_NUMERIC_SCALE", Some(vt::INTEGER)),
            ("GEOMETRY_TYPE", None),
            ("GEOMETRY_SRID", Some(vt::INTEGER)),
        ],
    ),
    (
        "KEY_COLUMN_USAGE",
        true,
        Some("TABLE_NAME"),
        &[
            ("CONSTRAINT_CATALOG", None),
            ("CONSTRAINT_SCHEMA", None),
            ("CONSTRAINT_NAME", None),
            ("TABLE_CATALOG", None),
            ("TABLE_SCHEMA", None),
            ("TABLE_NAME", None),
            ("COLUMN_NAME", None),
            ("ORDINAL_POSITION", Some(vt::INTEGER)),
            ("POSITION_IN_UNIQUE_CONSTRAINT", Some(vt::INTEGER)),
        ],
    ),
    (
        "PARAMETERS",
        true,
        None,
        &[
            ("SPECIFIC_CATALOG", None),
            ("SPECIFIC_SCHEMA", None),
            ("SPECIFIC_NAME", None),
            ("ORDINAL_POSITION", Some(vt::INTEGER)),
            ("PARAMETER_MODE", None),
            ("IS_RESULT", None),
            ("AS_LOCATOR", None),
            ("PARAMETER_NAME", None),
            ("DATA_TYPE", None),
            ("CHARACTER_MAXIMUM_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_OCTET_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_SET_CATALOG", None),
            ("CHARACTER_SET_SCHEMA", None),
            ("CHARACTER_SET_NAME", None),
            ("COLLATION_CATALOG", None),
            ("COLLATION_SCHEMA", None),
            ("COLLATION_NAME", None),
            ("NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("NUMERIC_PRECISION_RADIX", Some(vt::INTEGER)),
            ("NUMERIC_SCALE", Some(vt::INTEGER)),
            ("DATETIME_PRECISION", Some(vt::INTEGER)),
            ("INTERVAL_TYPE", None),
            ("INTERVAL_PRECISION", Some(vt::INTEGER)),
            ("MAXIMUM_CARDINALITY", Some(vt::INTEGER)),
            ("DTD_IDENTIFIER", None),
            ("DECLARED_DATA_TYPE", None),
            ("DECLARED_NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("DECLARED_NUMERIC_SCALE", Some(vt::INTEGER)),
            ("PARAMETER_DEFAULT", None),
            ("GEOMETRY_TYPE", None),
            ("GEOMETRY_SRID", Some(vt::INTEGER)),
        ],
    ),
    (
        "REFERENTIAL_CONSTRAINTS",
        true,
        Some("CONSTRAINT_NAME"),
        &[
            ("CONSTRAINT_CATALOG", None),
            ("CONSTRAINT_SCHEMA", None),
            ("CONSTRAINT_NAME", None),
            ("UNIQUE_CONSTRAINT_CATALOG", None),
            ("UNIQUE_CONSTRAINT_SCHEMA", None),
            ("UNIQUE_CONSTRAINT_NAME", None),
            ("MATCH_OPTION", None),
            ("UPDATE_RULE", None),
            ("DELETE_RULE", None),
        ],
    ),
    (
        "ROUTINES",
        true,
        None,
        &[
            ("SPECIFIC_CATALOG", None),
            ("SPECIFIC_SCHEMA", None),
            ("SPECIFIC_NAME", None),
            ("ROUTINE_CATALOG", None),
            ("ROUTINE_SCHEMA", None),
            ("ROUTINE_NAME", None),
            ("ROUTINE_TYPE", None),
            ("DATA_TYPE", None),
            ("CHARACTER_MAXIMUM_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_OCTET_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_SET_CATALOG", None),
            ("CHARACTER_SET_SCHEMA", None),
            ("CHARACTER_SET_NAME", None),
            ("COLLATION_CATALOG", None),
            ("COLLATION_SCHEMA", None),
            ("COLLATION_NAME", None),
            ("NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("NUMERIC_PRECISION_RADIX", Some(vt::INTEGER)),
            ("NUMERIC_SCALE", Some(vt::INTEGER)),
            ("DATETIME_PRECISION", Some(vt::INTEGER)),
            ("INTERVAL_TYPE", None),
            ("INTERVAL_PRECISION", Some(vt::INTEGER)),
            ("MAXIMUM_CARDINALITY", Some(vt::INTEGER)),
            ("DTD_IDENTIFIER", None),
            ("ROUTINE_BODY", None),
            ("ROUTINE_DEFINITION", None),
            ("EXTERNAL_NAME", None),
            ("EXTERNAL_LANGUAGE", None),
            ("PARAMETER_STYLE", None),
            ("IS_DETERMINISTIC", None),
            ("DECLARED_DATA_TYPE", None),
            ("DECLARED_NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("DECLARED_NUMERIC_SCALE", Some(vt::INTEGER)),
            ("GEOMETRY_TYPE", None),
            ("GEOMETRY_SRID", Some(vt::INTEGER)),
            ("REMARKS", None),
        ],
    ),
    (
        "SCHEMATA",
        true,
        None,
        &[
            ("CATALOG_NAME", None),
            ("SCHEMA_NAME", None),
            ("SCHEMA_OWNER", None),
            ("DEFAULT_CHARACTER_SET_CATALOG", None),
            ("DEFAULT_CHARACTER_SET_SCHEMA", None),
            ("DEFAULT_CHARACTER_SET_NAME", None),
            ("SQL_PATH", None),
            ("DEFAULT_COLLATION_NAME", None),
            ("REMARKS", None),
        ],
    ),
    (
        "SEQUENCES",
        true,
        Some("SEQUENCE_NAME"),
        &[
            ("SEQUENCE_CATALOG", None),
            ("SEQUENCE_SCHEMA", None),
            ("SEQUENCE_NAME", None),
            ("DATA_TYPE", None),
            ("NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("NUMERIC_PRECISION_RADIX", Some(vt::INTEGER)),
            ("NUMERIC_SCALE", Some(vt::INTEGER)),
            ("START_VALUE", Some(vt::BIGINT)),
            ("MINIMUM_VALUE", Some(vt::BIGINT)),
            ("MAXIMUM_VALUE", Some(vt::BIGINT)),
            ("INCREMENT", Some(vt::BIGINT)),
            ("CYCLE_OPTION", None),
            ("DECLARED_DATA_TYPE", None),
            ("DECLARED_NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("DECLARED_NUMERIC_SCALE", Some(vt::INTEGER)),
            ("BASE_VALUE", Some(vt::BIGINT)),
            ("CACHE", Some(vt::BIGINT)),
            ("REMARKS", None),
        ],
    ),
    (
        "TABLES",
        true,
        Some("TABLE_NAME"),
        &[
            ("TABLE_CATALOG", None),
            ("TABLE_SCHEMA", None),
            ("TABLE_NAME", None),
            ("TABLE_TYPE", None),
            ("IS_INSERTABLE_INTO", None),
            ("COMMIT_ACTION", None),
            ("STORAGE_TYPE", None),
            ("REMARKS", None),
            ("LAST_MODIFICATION", Some(vt::BIGINT)),
            ("TABLE_CLASS", None),
            ("ROW_COUNT_ESTIMATE", Some(vt::BIGINT)),
        ],
    ),
    (
        "TABLE_CONSTRAINTS",
        true,
        Some("TABLE_NAME"),
        &[
            ("CONSTRAINT_CATALOG", None),
            ("CONSTRAINT_SCHEMA", None),
            ("CONSTRAINT_NAME", None),
            ("CONSTRAINT_TYPE", None),
            ("TABLE_CATALOG", None),
            ("TABLE_SCHEMA", None),
            ("TABLE_NAME", None),
            ("IS_DEFERRABLE", None),
            ("INITIALLY_DEFERRED", None),
            ("ENFORCED", None),
            ("NULLS_DISTINCT", None),
            ("INDEX_CATALOG", None),
            ("INDEX_SCHEMA", None),
            ("INDEX_NAME", None),
            ("REMARKS", None),
        ],
    ),
    (
        "TABLE_PRIVILEGES",
        true,
        Some("TABLE_NAME"),
        &[
            ("GRANTOR", None),
            ("GRANTEE", None),
            ("TABLE_CATALOG", None),
            ("TABLE_SCHEMA", None),
            ("TABLE_NAME", None),
            ("PRIVILEGE_TYPE", None),
            ("IS_GRANTABLE", None),
            ("WITH_HIERARCHY", None),
        ],
    ),
    (
        "TRIGGERS",
        true,
        Some("EVENT_OBJECT_TABLE"),
        &[
            ("TRIGGER_CATALOG", None),
            ("TRIGGER_SCHEMA", None),
            ("TRIGGER_NAME", None),
            ("EVENT_MANIPULATION", None),
            ("EVENT_OBJECT_CATALOG", None),
            ("EVENT_OBJECT_SCHEMA", None),
            ("EVENT_OBJECT_TABLE", None),
            ("ACTION_ORIENTATION", None),
            ("ACTION_TIMING", None),
            ("IS_ROLLBACK", Some(vt::BOOLEAN)),
            ("JAVA_CLASS", None),
            ("QUEUE_SIZE", Some(vt::INTEGER)),
            ("NO_WAIT", Some(vt::BOOLEAN)),
            ("REMARKS", None),
        ],
    ),
    (
        "VIEWS",
        true,
        Some("TABLE_NAME"),
        &[
            ("TABLE_CATALOG", None),
            ("TABLE_SCHEMA", None),
            ("TABLE_NAME", None),
            ("VIEW_DEFINITION", None),
            ("CHECK_OPTION", None),
            ("IS_UPDATABLE", None),
            ("INSERTABLE_INTO", None),
            ("IS_TRIGGER_UPDATABLE", None),
            ("IS_TRIGGER_DELETABLE", None),
            ("IS_TRIGGER_INSERTABLE_INTO", None),
            ("STATUS", None),
            ("REMARKS", None),
        ],
    ),
    (
        "CONSTANTS",
        false,
        Some("CONSTANT_NAME"),
        &[
            ("CONSTANT_CATALOG", None),
            ("CONSTANT_SCHEMA", None),
            ("CONSTANT_NAME", None),
            ("VALUE_DEFINITION", None),
            ("DATA_TYPE", None),
            ("CHARACTER_MAXIMUM_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_OCTET_LENGTH", Some(vt::BIGINT)),
            ("CHARACTER_SET_CATALOG", None),
            ("CHARACTER_SET_SCHEMA", None),
            ("CHARACTER_SET_NAME", None),
            ("COLLATION_CATALOG", None),
            ("COLLATION_SCHEMA", None),
            ("COLLATION_NAME", None),
            ("NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("NUMERIC_PRECISION_RADIX", Some(vt::INTEGER)),
            ("NUMERIC_SCALE", Some(vt::INTEGER)),
            ("DATETIME_PRECISION", Some(vt::INTEGER)),
            ("INTERVAL_TYPE", None),
            ("INTERVAL_PRECISION", Some(vt::INTEGER)),
            ("MAXIMUM_CARDINALITY", Some(vt::INTEGER)),
            ("DTD_IDENTIFIER", None),
            ("DECLARED_DATA_TYPE", None),
            ("DECLARED_NUMERIC_PRECISION", Some(vt::INTEGER)),
            ("DECLARED_NUMERIC_SCALE", Some(vt::INTEGER)),
            ("GEOMETRY_TYPE", None),
            ("GEOMETRY_SRID", Some(vt::INTEGER)),
            ("REMARKS", None),
        ],
    ),
    (
        "ENUM_VALUES",
        false,
        None,
        &[
            ("OBJECT_CATALOG", None),
            ("OBJECT_SCHEMA", None),
            ("OBJECT_NAME", None),
            ("OBJECT_TYPE", None),
            ("ENUM_IDENTIFIER", None),
            ("VALUE_NAME", None),
            ("VALUE_ORDINAL", None),
        ],
    ),
    (
        "INDEXES",
        false,
        Some("TABLE_NAME"),
        &[
            ("INDEX_CATALOG", None),
            ("INDEX_SCHEMA", None),
            ("INDEX_NAME", None),
            ("TABLE_CATALOG", None),
            ("TABLE_SCHEMA", None),
            ("TABLE_NAME", None),
            ("INDEX_TYPE_NAME", None),
            ("NULLS_DISTINCT", None),
            ("IS_GENERATED", Some(vt::BOOLEAN)),
            ("REMARKS", None),
            ("INDEX_CLASS", None),
        ],
    ),
    (
        "INDEX_COLUMNS",
        false,
        Some("TABLE_NAME"),
        &[
            ("INDEX_CATALOG", None),
            ("INDEX_SCHEMA", None),
            ("INDEX_NAME", None),
            ("TABLE_CATALOG", None),
            ("TABLE_SCHEMA", None),
            ("TABLE_NAME", None),
            ("COLUMN_NAME", None),
            ("ORDINAL_POSITION", Some(vt::INTEGER)),
            ("ORDERING_SPECIFICATION", None),
            ("NULL_ORDERING", None),
            ("IS_UNIQUE", Some(vt::BOOLEAN)),
        ],
    ),
    (
        "IN_DOUBT",
        false,
        None,
        &[
            ("TRANSACTION_NAME", None),
            ("TRANSACTION_STATE", None),
        ],
    ),
    (
        "LOCKS",
        false,
        None,
        &[
            ("TABLE_SCHEMA", None),
            ("TABLE_NAME", None),
            ("SESSION_ID", Some(vt::INTEGER)),
            ("LOCK_TYPE", None),
        ],
    ),
    (
        "QUERY_STATISTICS",
        false,
        None,
        &[
            ("SQL_STATEMENT", None),
            ("EXECUTION_COUNT", Some(vt::INTEGER)),
            ("MIN_EXECUTION_TIME", Some(vt::DOUBLE)),
            ("MAX_EXECUTION_TIME", Some(vt::DOUBLE)),
            ("CUMULATIVE_EXECUTION_TIME", Some(vt::DOUBLE)),
            ("AVERAGE_EXECUTION_TIME", Some(vt::DOUBLE)),
            ("STD_DEV_EXECUTION_TIME", Some(vt::DOUBLE)),
            ("MIN_ROW_COUNT", Some(vt::BIGINT)),
            ("MAX_ROW_COUNT", Some(vt::BIGINT)),
            ("CUMULATIVE_ROW_COUNT", Some(vt::BIGINT)),
            ("AVERAGE_ROW_COUNT", Some(vt::DOUBLE)),
            ("STD_DEV_ROW_COUNT", Some(vt::DOUBLE)),
        ],
    ),
    (
        "RIGHTS",
        false,
        Some("TABLE_NAME"),
        &[
            ("GRANTEE", None),
            ("GRANTEETYPE", None),
            ("GRANTEDROLE", None),
            ("RIGHTS", None),
            ("TABLE_SCHEMA", None),
            ("TABLE_NAME", None),
        ],
    ),
    (
        "ROLES",
        false,
        None,
        &[
            ("ROLE_NAME", None),
            ("REMARKS", None),
        ],
    ),
    (
        "SESSIONS",
        false,
        None,
        &[
            ("SESSION_ID", Some(vt::INTEGER)),
            ("USER_NAME", None),
            ("SERVER", None),
            ("CLIENT_ADDR", None),
            ("CLIENT_INFO", None),
            ("SESSION_START", Some(vt::TIMESTAMP_TZ)),
            ("ISOLATION_LEVEL", None),
            ("EXECUTING_STATEMENT", None),
            ("EXECUTING_STATEMENT_START", Some(vt::TIMESTAMP_TZ)),
            ("CONTAINS_UNCOMMITTED", Some(vt::BOOLEAN)),
            ("SESSION_STATE", None),
            ("BLOCKER_ID", Some(vt::INTEGER)),
            ("SLEEP_SINCE", Some(vt::TIMESTAMP_TZ)),
        ],
    ),
    (
        "SESSION_STATE",
        false,
        None,
        &[
            ("STATE_KEY", None),
            ("STATE_COMMAND", None),
        ],
    ),
    (
        "SETTINGS",
        false,
        None,
        &[
            ("SETTING_NAME", None),
            ("SETTING_VALUE", None),
        ],
    ),
    (
        "SYNONYMS",
        false,
        Some("SYNONYM_NAME"),
        &[
            ("SYNONYM_CATALOG", None),
            ("SYNONYM_SCHEMA", None),
            ("SYNONYM_NAME", None),
            ("SYNONYM_FOR", None),
            ("SYNONYM_FOR_SCHEMA", None),
            ("TYPE_NAME", None),
            ("STATUS", None),
            ("REMARKS", None),
        ],
    ),
    (
        "USERS",
        false,
        None,
        &[
            ("USER_NAME", None),
            ("IS_ADMIN", Some(vt::BOOLEAN)),
            ("REMARKS", None),
        ],
    ),
];

/// The meta tables of the legacy schema (`InformationSchemaTableLegacy`) this port has, by name and VARCHAR columns.
/// The others of the legacy list (`TABLES`, `COLUMNS`, `SETTINGS`, ...) are not ported yet.
const LEGACY_TABLES: &[(&str, &[&str])] = &[("TABLE_TYPES", &["TYPE"]), ("CATALOGS", &["CATALOG_NAME"]), ("SETTINGS", &["NAME", "VALUE"])];

/// Meta table types of the legacy schema start here (`SessionLocal.isOldInformationSchema()` picks the list).
const LEGACY_BASE: usize = 1000;

thread_local! {
    static OLD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Installs `SessionLocal.isOldInformationSchema()` of the session whose command runs on this thread.
pub fn set_old(old: bool) {
    OLD.with(|c| c.set(old));
}

fn is_old() -> bool {
    OLD.with(|c| c.get())
}

/// The name of a meta table type.
pub fn name(meta: usize) -> &'static str {
    if meta >= LEGACY_BASE { LEGACY_TABLES[meta - LEGACY_BASE].0 } else { META_TABLES[meta].0 }
}

/// The meta table of this name, as its type: of the legacy schema in a session with `OLD_INFORMATION_SCHEMA=TRUE`.
pub fn find(name: &str) -> Option<usize> {
    use crate::engine::db_settings::{names_equal, sys};
    if is_old() {
        return LEGACY_TABLES.iter().position(|t| names_equal(&sys(t.0), name)).map(|i| LEGACY_BASE + i);
    }
    META_TABLES.iter().position(|t| names_equal(&sys(t.0), name))
}

/// The names of the meta tables the session sees (`MetaSchema.getMap(session)`).
pub fn table_names() -> Vec<String> {
    use crate::engine::db_settings::sys;
    if is_old() {
        LEGACY_TABLES.iter().map(|t| sys(t.0)).collect()
    } else {
        META_TABLES.iter().map(|t| sys(t.0)).collect()
    }
}

/// The result columns of a meta table.
pub fn columns(meta: usize) -> Vec<(String, TypeInfo)> {
    // MetaTable.column(name): sysIdentifier(name), VARCHAR_IGNORECASE under CASE_INSENSITIVE_IDENTIFIERS
    let default = if crate::engine::db_settings::current().case_insensitive_identifiers {
        TypeInfo::of(crate::value::type_info::vt::VARCHAR_IGNORECASE)
    } else {
        TypeInfo::VARCHAR
    };
    if meta >= LEGACY_BASE {
        return LEGACY_TABLES[meta - LEGACY_BASE]
            .1
            .iter()
            .map(|n| (crate::engine::db_settings::sys(n), default.clone()))
            .collect();
    }
    META_TABLES[meta]
        .3
        .iter()
        .map(|(n, t)| (crate::engine::db_settings::sys(n), t.map(TypeInfo::of).unwrap_or_else(|| default.clone())))
        .collect()
}

/// What the rows are generated from: the database, the session's user and transaction.
pub struct MetaContext<'a> {
    pub db: &'a mut Database,
    pub tx: Tx,
    pub user: &'a str,
    /// The session state SESSIONS and SETTINGS show (absent: those tables are refused).
    pub session: Option<&'a SessionMeta>,
    /// The session state SESSION_STATE shows (absent: the table is refused).
    pub state: Option<SessionStateView<'a>>,
}

/// The parts of `SessionLocal` the SESSION_STATE table reads.
pub struct SessionStateView<'a> {
    pub session_id: i32,
    pub variables: &'a std::collections::HashMap<String, Value>,
    pub schema_search_path: Option<&'a [String]>,
    pub current_schema: &'a str,
}

/// `sessionState(session, rows)`: the statements that re-create the session's state (variables, here by name;
/// local temporary tables, by name; schema search path; schema; time zone when it is not the default one).
fn session_state(cx: &MetaContext, st: &SessionStateView) -> Vec<Vec<Value>> {
    use crate::util::string_utils::{quote_identifier, quote_string_sql};
    let mut rows = Vec::new();
    let mut names: Vec<&String> = st.variables.keys().collect();
    names.sort();
    for name in names {
        let sql = format!("SET @{name} {}", ops::get_sql(&st.variables[name]));
        rows.push(vec![s(&format!("@{name}")), Value::Varchar(sql)]);
    }
    if let Some(tables) = cx.db.temp_tables.get(&st.session_id) {
        let mut tables: Vec<(&String, &i32)> = tables.iter().collect();
        tables.sort();
        for (name, id) in tables {
            // TableBase.getCreateSQL of a local temporary table: CREATE LOCAL TEMPORARY TABLE
            let sql = cx.db.table(*id).get_create_sql(false);
            let sql = match sql.split_once(" TABLE ") {
                Some((_, rest)) => format!("CREATE LOCAL TEMPORARY TABLE {rest}"),
                None => sql,
            };
            rows.push(vec![s(&format!("TABLE {name}")), Value::Varchar(sql)]);
        }
    }
    if let Some(path) = st.schema_search_path.filter(|p| !p.is_empty()) {
        let mut b = String::from("SET SCHEMA_SEARCH_PATH ");
        for (i, p) in path.iter().enumerate() {
            if i > 0 {
                b.push_str(", ");
            }
            quote_identifier(&mut b, p);
        }
        rows.push(vec![s("SCHEMA_SEARCH_PATH"), Value::Varchar(b)]);
    }
    let mut b = String::from("SET SCHEMA ");
    quote_identifier(&mut b, st.current_schema);
    rows.push(vec![s("SCHEMA"), Value::Varchar(b)]);
    let zone = crate::util::date_time::current_time_zone();
    if zone != crate::util::date_time::default_time_zone() {
        let mut b = String::from("SET TIME ZONE ");
        quote_string_sql(&mut b, &zone.id());
        rows.push(vec![s("TIME ZONE"), Value::Varchar(b)]);
    }
    rows
}

/// The parts of `SessionLocal` the SESSIONS and SETTINGS tables read.
#[derive(Clone, Debug)]
pub struct SessionMeta {
    pub id: i32,
    pub isolation_level: crate::mvstore::tx::IsolationLevel,
    pub query_timeout: i32,
    pub truncate_large_length: bool,
    pub variable_binary: bool,
    pub non_keywords: Vec<i32>,
    pub session_start: Value,
    /// `autoCommitAtTransactionEnd` (BEGIN): what a trigger's COMMIT / ROLLBACK starts from.
    pub auto_commit_at_transaction_end: bool,
    /// `SessionState::trigger_depth`.
    pub trigger_depth: u32,
}

/// `IsolationLevel.getSQL()`.
fn isolation_sql(l: crate::mvstore::tx::IsolationLevel) -> &'static str {
    use crate::mvstore::tx::IsolationLevel::*;
    match l {
        ReadUncommitted => "READ UNCOMMITTED",
        ReadCommitted => "READ COMMITTED",
        RepeatableRead => "REPEATABLE READ",
        Snapshot => "SNAPSHOT",
        Serializable => "SERIALIZABLE",
    }
}

/// `sessions(session, rows)`: an admin sees every session of the database (`database.getSessions(false)`, here in
/// session id order), another user its own; the asking session's row is read live, the others' from what each
/// session published ([`crate::engine::database::SessionInfo`]).
fn sessions(cx: &mut MetaContext, sm: &SessionMeta) -> R<Vec<Vec<Value>>> {
    let admin = cx.db.users.get(cx.user).is_none_or(|u| u.admin);
    let sql = crate::util::date_time::current_command_sql();
    let start = sql.as_ref().map(|_| {
        let (date_value, time_nanos, offset_seconds) = crate::util::date_time::current_timestamp();
        Value::TimestampTz { date_value, time_nanos, offset_seconds }
    });
    let uncommitted = cx.db.store.has_changes(cx.tx).map_err(crate::engine::database::store_error)?;
    let mine = vec![
        Value::Integer(sm.id),
        s(cx.user),
        opt(&cx.db.session_infos.get(&sm.id).and_then(|i| i.server.clone())),
        opt(&cx.db.session_infos.get(&sm.id).and_then(|i| i.client_addr.clone())),
        opt(&cx.db.session_infos.get(&sm.id).and_then(|i| i.client_info.clone())),
        sm.session_start.clone(),
        s(isolation_sql(sm.isolation_level)),
        sql.map(Value::Varchar).unwrap_or(Value::Null),
        start.unwrap_or(Value::Null),
        Value::Boolean(uncommitted),
        s(if crate::util::date_time::current_command_sql().is_some() { "RUNNING" } else { "SLEEP" }),
        Value::Null,
        Value::Null,
    ];
    let mut rows = Vec::new();
    let mut mine = Some(mine);
    let ids: Vec<i32> = if admin { cx.db.session_infos.keys().copied().collect() } else { Vec::new() };
    for id in ids {
        if id > sm.id {
            rows.extend(mine.take());
        }
        if id == sm.id {
            continue;
        }
        let i = &cx.db.session_infos[&id];
        let blocker = i.tx.map(|tx| cx.db.store.blocker_id(tx)).filter(|b| *b != 0 && i.statement.is_some());
        let uncommitted = match i.tx {
            Some(tx) => cx.db.store.has_changes(tx).map_err(crate::engine::database::store_error)?,
            None => false,
        };
        let state = match (&i.statement, blocker) {
            (None, _) => "SLEEP",
            (Some(_), Some(_)) => "BLOCKED",
            (Some(_), None) => "RUNNING",
        };
        rows.push(vec![
            Value::Integer(id),
            s(&i.user),
            opt(&i.server),
            opt(&i.client_addr),
            opt(&i.client_info),
            i.session_start.clone(),
            s(isolation_sql(i.isolation_level)),
            i.statement.as_ref().map(|(q, _)| s(q)).unwrap_or(Value::Null),
            i.statement.as_ref().map(|(_, t)| t.clone()).unwrap_or(Value::Null),
            Value::Boolean(uncommitted),
            s(state),
            blocker.map(Value::Integer).unwrap_or(Value::Null),
            if i.statement.is_none() { i.sleep_since.clone() } else { Value::Null },
        ]);
    }
    rows.extend(mine);
    Ok(rows)
}

/// `inDoubt(session, rows)`: an admin sees the prepared transactions (`Store.getInDoubtTransactions`: the open
/// transactions in `STATUS_PREPARED`, by id; their state is `IN_DOUBT` until one is committed or rolled back).
fn in_doubt(cx: &mut MetaContext) -> R<Vec<Vec<Value>>> {
    let admin = cx.db.users.get(cx.user).is_none_or(|u| u.admin);
    let mut rows = Vec::new();
    if !admin {
        return Ok(rows);
    }
    let store_error = |e| crate::engine::database::store_error(e);
    for t in cx.db.store.open_transactions().map_err(store_error)? {
        if cx.db.store.status(t).map_err(store_error)? == crate::mvstore::tx::STATUS_PREPARED {
            let name = cx.db.store.name(t).map_err(store_error)?;
            rows.push(vec![opt(&name), s("IN_DOUBT")]);
        }
    }
    Ok(rows)
}

/// `locks(session, rows)`: an admin sees the locks of every session (`database.getSessions(false)`, here in session
/// id order), another user those of its own session; LOCK_TYPE is WRITE for a table the session holds exclusively.
fn locks(cx: &MetaContext) -> Vec<Vec<Value>> {
    let admin = cx.db.users.get(cx.user).is_none_or(|u| u.admin);
    let mut sessions: Vec<i32> = if admin {
        cx.db.session_locks.keys().copied().collect()
    } else {
        cx.session.map(|sm| sm.id).into_iter().collect()
    };
    sessions.sort_unstable();
    let mut rows = Vec::new();
    for id in sessions {
        for (table, exclusive) in cx.db.locks_of(id) {
            let (schema, name) = if table == crate::engine::database::META_LOCK {
                // Database.meta: mainSchema's SYS table
                ("PUBLIC", "SYS")
            } else {
                match cx.db.tables.get(&table) {
                    Some(t) => (t.schema.as_str(), t.name.as_str()),
                    None => continue,
                }
            };
            rows.push(vec![s(schema), s(name), Value::Integer(id), s(if exclusive { "WRITE" } else { "READ" })]);
        }
    }
    rows
}

/// `settings(session, rows)`.
fn settings(cx: &mut MetaContext, sm: &SessionMeta) -> Vec<Vec<Value>> {
    let mut rows = Vec::new();
    let mut add = |k: &str, v: String| rows.push(vec![s(k), Value::Varchar(v)]);
    let mut db_settings: Vec<_> = cx.db.settings.values().collect();
    db_settings.sort_by_key(|x| x.id);
    for st in db_settings {
        let v = st.string_value.clone().unwrap_or_else(|| st.int_value.to_string());
        add(&sys(&st.name), v);
    }
    add("info.BUILD_ID", "230".into());
    add("info.VERSION_MAJOR", "2".into());
    add("info.VERSION_MINOR", "3".into());
    add("info.VERSION", "2.3.230 (2024-07-15)".into());
    // an admin also sees the host's properties (`Utils.getProperty(name, "")`; there is no JVM here)
    if is_admin(cx.db, cx.user) {
        let os = match std::env::consts::OS {
            "macos" => "Mac OS X",
            "linux" => "Linux",
            "windows" => "Windows",
            other => other,
        };
        for (k, v) in [
            ("java.runtime.version", ""),
            ("java.vm.name", ""),
            ("java.vendor", ""),
            ("os.name", os),
            ("os.arch", std::env::consts::ARCH),
            ("os.version", ""),
            ("sun.os.patch.level", ""),
            ("file.separator", std::path::MAIN_SEPARATOR_STR),
            ("path.separator", if cfg!(windows) { ";" } else { ":" }),
            ("line.separator", if cfg!(windows) { "\r\n" } else { "\n" }),
            ("user.country", ""),
            ("user.language", ""),
            ("user.variant", ""),
            ("file.encoding", "UTF-8"),
        ] {
            add(&format!("property.{k}"), v.into());
        }
    }
    add("DEFAULT_NULL_ORDERING", ["LOW", "HIGH", "FIRST", "LAST"][cx.db.default_null_ordering as usize].into());
    add("EXCLUSIVE", if cx.db.exclusive_session.is_some() { "TRUE" } else { "FALSE" }.into());
    add("MODE", cx.db.mode.name().to_string());
    add("QUERY_TIMEOUT", sm.query_timeout.to_string());
    add("TIME ZONE", crate::util::date_time::current_time_zone().id());
    add("TRUNCATE_LARGE_LENGTH", if sm.truncate_large_length { "TRUE" } else { "FALSE" }.into());
    add("VARIABLE_BINARY", if sm.variable_binary { "TRUE" } else { "FALSE" }.into());
    add("OLD_INFORMATION_SCHEMA", if is_old() { "TRUE" } else { "FALSE" }.into());
    if !sm.non_keywords.is_empty() {
        add("NON_KEYWORDS", crate::command::token::format_non_keywords(&sm.non_keywords));
    }
    // database settings (`getSettings().getSortedSettings()`)
    for (k, v) in &cx.db.db_settings.map {
        rows.push(vec![s(k), v.as_deref().map(s).unwrap_or(Value::Null)]);
    }
    rows
}

/// `queryStatistics`: the entries of `Database.getQueryStatisticsData()` while the statistics are on.
fn query_statistics(db: &Database) -> Vec<Vec<Value>> {
    let Some(data) = db.query_statistics_data.as_ref().filter(|_| db.query_statistics) else { return Vec::new() };
    data.queries()
        .into_iter()
        .map(|e| {
            vec![
                s(&e.sql_statement),
                Value::Integer(e.count),
                Value::Double(e.execution_time_min_nanos as f64 / 1_000_000.0),
                Value::Double(e.execution_time_max_nanos as f64 / 1_000_000.0),
                Value::Double(e.execution_time_cumulative_nanos as f64 / 1_000_000.0),
                Value::Double(e.execution_time_mean_nanos / 1_000_000.0),
                Value::Double(e.execution_time_standard_deviation() / 1_000_000.0),
                Value::Bigint(e.row_count_min),
                Value::Bigint(e.row_count_max),
                Value::Bigint(e.row_count_cumulative),
                Value::Double(e.row_count_mean),
                Value::Double(e.row_count_standard_deviation()),
            ]
        })
        .collect()
}

fn s(x: &str) -> Value {
    Value::Varchar(x.to_string())
}

fn opt(x: &Option<String>) -> Value {
    x.as_deref().map(s).unwrap_or(Value::Null)
}

fn int(i: i64) -> Value {
    Value::Integer(i.clamp(i32::MIN as i64, i32::MAX as i64) as i32)
}

/// `generateRows(session, null, null)`, each value converted to its column (`MetaTable.add`).
pub fn generate_rows(meta: usize, cx: &mut MetaContext) -> R<Vec<Vec<Value>>> {
    let name = name(meta);
    let catalog = cx.db.short_name.clone();
    let rows = match name {
        // InformationSchemaTableLegacy: TableType.toString() of TABLE, TABLE_LINK, SYSTEM_TABLE, VIEW, EXTERNAL_TABLE_ENGINE
        "TABLE_TYPES" if meta >= LEGACY_BASE => {
            ["TABLE", "TABLE LINK", "SYSTEM TABLE", "VIEW", "EXTERNAL"].iter().map(|t| vec![s(t)]).collect()
        }
        "CATALOGS" if meta >= LEGACY_BASE => vec![vec![s(&catalog)]],
        "INFORMATION_SCHEMA_CATALOG_NAME" => vec![vec![s(&catalog)]],
        "CHECK_CONSTRAINTS" => check_constraints(cx.db, &catalog),
        "COLUMNS" => columns_rows(cx.db, &catalog),
        "CONSTRAINT_COLUMN_USAGE" => constraint_column_usage(cx.db, &catalog)?,
        "KEY_COLUMN_USAGE" => key_column_usage(cx.db, &catalog),
        "REFERENTIAL_CONSTRAINTS" => referential_constraints(cx.db, &catalog),
        "SCHEMATA" => schemata(cx.db, &catalog),
        "TABLES" => tables(cx, &catalog)?,
        "TABLE_CONSTRAINTS" => table_constraints(cx.db, &catalog),
        "INDEXES" => indexes(cx.db, &catalog, false),
        "INDEX_COLUMNS" => indexes(cx.db, &catalog, true),
        "ENUM_VALUES" => element_types_fields(cx.db, &catalog, Etf::EnumValues)?,
        "USERS" => users(cx.db, cx.user),
        // database.getAllUsersAndRoles(): the PUBLIC role
        "ROLES" => roles(cx.db, cx.user),
        "RIGHTS" => rights(cx.db, cx.user),
        "TABLE_PRIVILEGES" => privileges(cx.db, &catalog, false),
        "COLUMN_PRIVILEGES" => privileges(cx.db, &catalog, true),
        "ELEMENT_TYPES" => element_types_fields(cx.db, &catalog, Etf::ElementTypes)?,
        "FIELDS" => element_types_fields(cx.db, &catalog, Etf::Fields)?,
"SEQUENCES" => sequences(cx.db, &catalog)?,
        "DOMAINS" => domains(cx.db, &catalog)?,
        "DOMAIN_CONSTRAINTS" => domain_constraints(cx.db, &catalog),
        // objects h2-rs cannot hold
        "CONSTANTS" => constants(cx.db, &catalog)?,
        "ROUTINES" => routines(cx.db, &catalog)?,
        "PARAMETERS" => parameters(cx.db, &catalog)?,
        "TRIGGERS" => triggers(cx.db, &catalog),
        "IN_DOUBT" => in_doubt(cx)?,
        "LOCKS" => locks(cx),
        "QUERY_STATISTICS" => query_statistics(cx.db),
        "SYNONYMS" => synonyms(cx.db, &catalog),
        "VIEWS" => views(cx.db, &catalog),
        "SESSIONS" if cx.session.is_some() => {
            let sm = cx.session.unwrap();
            sessions(cx, sm)?
        }
        "SESSION_STATE" if cx.state.is_some() => {
            let st = cx.state.as_ref().unwrap();
            session_state(cx, st)
        }
        // InformationSchemaTableLegacy SETTINGS: the same rows as the new table, under NAME and VALUE
        "SETTINGS" if cx.session.is_some() => {
            let sm = cx.session.unwrap();
            settings(cx, sm)
        }
        other => return Err(DbException::unsupported(&format!("{SCHEMA_NAME}.{other}"))),
    };
    let cols = columns(meta);
    rows.into_iter()
        .map(|row| {
            row.into_iter()
                .zip(&cols)
                .map(|(v, (n, t))| ops::convert_to(&v, t, Conversion::Assign, Some(n)))
                .collect::<R<Vec<Value>>>()
        })
        .collect()
}

/// `database.getAllSchemas()`, INFORMATION_SCHEMA included, by name.
fn all_schema_names(db: &Database) -> Vec<String> {
    let mut names: Vec<String> = db.schemas.keys().cloned().collect();
    if !names.iter().any(|n| *n == schema_name()) {
        names.push(schema_name());
    }
    names.sort();
    names
}

/// `getAllTables(session, null, null)` without the meta tables: by schema, then name.
fn all_tables(db: &Database) -> Vec<&Table> {
    let mut out = Vec::new();
    for s in db.schemas.values() {
        for id in s.tables.values() {
            out.push(db.table(*id));
        }
    }
    out.extend(own_local_temp_ids(db).into_iter().map(|id| db.table(id)));
    out
}

/// `session.getLocalTempTables()` of the session running the query, which `Schema.getAllTablesAndViews(session)`
/// adds after the schema's own tables: by schema, then name (H2 lists them in hash order of the table name, which is
/// not a contract).
fn own_local_temp_ids(db: &Database) -> Vec<i32> {
    let mut ids: Vec<i32> = db.temp_tables.get(&db.current_session).map(|m| m.values().copied().collect()).unwrap_or_default();
    ids.sort_by(|a, b| {
        let (a, b) = (db.table(*a), db.table(*b));
        (&a.schema, &a.name).cmp(&(&b.schema, &b.name))
    });
    ids
}

/// `getAllTables(session)` with the views: tables and views of each schema by name (views carry their own id,
/// which `tables` and `columns_rows` look up in `db.views` first).
fn all_table_and_view_ids(db: &Database) -> Vec<i32> {
    let mut out = Vec::new();
    for s in db.schemas.values() {
        let mut both: Vec<(&String, i32)> = s
            .tables
            .iter()
            .chain(s.views.iter())
            .chain(s.synonyms.iter().filter(|(_, i)| db.synonyms[*i].query_sql.is_some()))
            .map(|(n, i)| (n, *i))
            .collect();
        both.sort();
        out.extend(both.into_iter().map(|(_, i)| i));
    }
    out.extend(own_local_temp_ids(db));
    out
}

fn views(db: &Database, catalog: &str) -> Vec<Vec<Value>> {
    let mut rows = Vec::new();
    // the INFORMATION_SCHEMA tables that are views (`Table.isView()`), without a definition
    for (name, is_view, _, _) in META_TABLES {
        if *is_view {
            let no = || s("NO");
            rows.push(vec![
                s(catalog),
                s(&schema_name()),
                s(&crate::engine::db_settings::sys(name)),
                Value::Null,
                s("NONE"),
                no(),
                no(),
                no(),
                no(),
                no(),
                s("VALID"),
                Value::Null,
            ]);
        }
    }
    for id in all_table_and_view_ids(db) {
        if let Some(k) = db.synonyms.get(&id) {
            let no = || s("NO");
            rows.push(vec![
                s(catalog),
                s(&k.schema),
                s(&k.name),
                Value::Null,
                s("NONE"),
                no(),
                no(),
                no(),
                no(),
                no(),
                s("VALID"),
                opt(&k.comment),
            ]);
            continue;
        }
        let Some(v) = db.views.get(&id) else { continue };
        // the events of its INSTEAD OF triggers
        let mask = db
            .triggers_of(crate::schema::TriggerTarget::View(id))
            .iter()
            .filter(|t| db.triggers[t].insteadof)
            .fold(0, |m, t| m | db.triggers[t].type_mask);
        let yes_no = |bit: i32| s(if mask & bit != 0 { "YES" } else { "NO" });
        use crate::schema::trigger_object::trigger_type as tt;
        rows.push(vec![
            s(catalog),
            s(&v.schema),
            s(&v.name),
            s(&v.query_sql),
            s("NONE"),
            s("NO"),
            s("NO"),
            yes_no(tt::UPDATE),
            yes_no(tt::DELETE),
            yes_no(tt::INSERT),
            s(if v.invalid.is_some() { "INVALID" } else { "VALID" }),
            opt(&v.comment),
        ]);
    }
    rows
}

/// `getAllConstraints(session)`: by schema, then name.
fn all_constraints(db: &Database) -> Vec<&crate::schema::Constraint> {
    let mut out = Vec::new();
    for s in db.schemas.values() {
        // `getAllConstraints(session)`: the session's own local temporary tables' constraints too (kept per session)
        let own: Vec<&i32> = db
            .temp_constraint_names
            .get(&db.current_session)
            .into_iter()
            .flat_map(|m| m.values())
            .filter(|id| db.constraints.get(id).is_some_and(|c| c.schema == s.name))
            .collect();
        let mut ids: Vec<&i32> = s.constraints.values().collect();
        if !own.is_empty() {
            ids.extend(own);
            ids.sort_by(|a, b| db.constraints[a].name.cmp(&db.constraints[b].name));
        }
        for id in ids {
            if let Some(c) = db.constraints.get(id) {
                out.push(c);
            }
        }
    }
    out
}

/// `DataTypeInformation.valueOf(typeInfo)`.
struct DataTypeInformation {
    data_type: String,
    character_precision: Value,
    numeric_precision: Value,
    numeric_precision_radix: Value,
    numeric_scale: Value,
    datetime_precision: Value,
    interval_precision: Value,
    interval_type: Value,
    maximum_cardinality: Value,
    has_charset_and_collation: bool,
    declared_data_type: Value,
    declared_numeric_precision: Value,
    declared_numeric_scale: Value,
    geometry_type: Value,
    geometry_srid: Value,
}

/// `IntervalQualifier.toString()` by `type - INTERVAL_YEAR`.
const INTERVAL_QUALIFIERS: [&str; 13] = [
    "YEAR",
    "MONTH",
    "DAY",
    "HOUR",
    "MINUTE",
    "SECOND",
    "YEAR TO MONTH",
    "DAY TO HOUR",
    "DAY TO MINUTE",
    "DAY TO SECOND",
    "HOUR TO MINUTE",
    "HOUR TO SECOND",
    "MINUTE TO SECOND",
];

fn data_type_information(t: &TypeInfo) -> R<DataTypeInformation> {
    let ty = t.value_type;
    let mut dt = DataTypeInformation {
        data_type: crate::value::type_info::type_name(ty).to_string(),
        character_precision: Value::Null,
        numeric_precision: Value::Null,
        numeric_precision_radix: Value::Null,
        numeric_scale: Value::Null,
        datetime_precision: Value::Null,
        interval_precision: Value::Null,
        interval_type: Value::Null,
        maximum_cardinality: Value::Null,
        has_charset_and_collation: false,
        declared_data_type: Value::Null,
        declared_numeric_precision: Value::Null,
        declared_numeric_scale: Value::Null,
        geometry_type: Value::Null,
        geometry_srid: Value::Null,
    };
    let precision = t.get_precision();
    match ty {
        vt::CHAR | vt::VARCHAR | vt::CLOB | vt::VARCHAR_IGNORECASE => {
            dt.has_charset_and_collation = true;
            dt.character_precision = Value::Bigint(precision);
        }
        vt::BINARY | vt::VARBINARY | vt::BLOB | vt::JAVA_OBJECT | vt::JSON => {
            dt.character_precision = Value::Bigint(precision);
        }
        vt::TINYINT | vt::SMALLINT | vt::INTEGER | vt::BIGINT => {
            dt.numeric_precision = int(precision);
            dt.numeric_scale = int(0);
            dt.numeric_precision_radix = int(2);
            dt.declared_data_type = s(&dt.data_type);
        }
        vt::NUMERIC => {
            dt.numeric_precision = int(precision);
            dt.numeric_scale = int(t.get_scale() as i64);
            dt.numeric_precision_radix = int(10);
            dt.declared_data_type = s(if t.ext.is_some() { "DECIMAL" } else { "NUMERIC" });
            if t.declared_precision() >= 0 {
                dt.declared_numeric_precision = dt.numeric_precision.clone();
            }
            if t.scale >= 0 {
                dt.declared_numeric_scale = dt.numeric_scale.clone();
            }
        }
        vt::REAL | vt::DOUBLE => {
            dt.numeric_precision = int(precision);
            dt.numeric_precision_radix = int(2);
            let declared = t.declared_precision();
            if declared >= 0 {
                dt.declared_data_type = s("FLOAT");
                if declared > 0 {
                    dt.declared_numeric_precision = int(declared);
                }
            } else {
                dt.declared_data_type = s(&dt.data_type);
            }
        }
        vt::DECFLOAT => {
            dt.numeric_precision = int(precision);
            dt.numeric_precision_radix = int(10);
            dt.declared_data_type = s(&dt.data_type);
            if t.declared_precision() >= 0 {
                dt.declared_numeric_precision = dt.numeric_precision.clone();
            }
        }
        _ if (vt::INTERVAL_YEAR..=vt::INTERVAL_MINUTE_TO_SECOND).contains(&ty) => {
            dt.interval_type = s(INTERVAL_QUALIFIERS[(ty - vt::INTERVAL_YEAR) as usize]);
            dt.data_type = "INTERVAL".to_string();
            dt.interval_precision = int(precision);
            dt.datetime_precision = int(t.get_scale() as i64);
        }
        vt::DATE | vt::TIME | vt::TIME_TZ | vt::TIMESTAMP | vt::TIMESTAMP_TZ => {
            dt.datetime_precision = int(t.get_scale() as i64);
        }
        vt::GEOMETRY => {
            if let Some(ExtTypeInfo::Geometry { type_, srid }) = &t.ext {
                if *type_ != 0 {
                    dt.geometry_type = s(&crate::util::geometry::format_geometry_type(*type_));
                }
                if let Some(sr) = srid {
                    dt.geometry_srid = Value::Integer(*sr);
                }
            }
        }
        vt::ARRAY => dt.maximum_cardinality = int(precision),
        _ => {}
    }
    Ok(dt)
}

/// The meta tables' own rows of COLUMNS: (table, columns).
fn meta_columns() -> Vec<(&'static str, Vec<(String, TypeInfo)>)> {
    (0..META_TABLES.len()).map(|i| (META_TABLES[i].0, columns(i))).collect()
}

#[allow(clippy::too_many_arguments)]
fn column_row(
    catalog: &str,
    schema: &str,
    table: &str,
    name: &str,
    position: usize,
    t: &TypeInfo,
    c: Option<&crate::schema::Column>,
    seq: Option<&crate::schema::Sequence>,
    domain: Option<(String, String)>,
) -> Vec<Value> {
    use crate::schema::sequence::Cycle;
    let Ok(dt) = data_type_information(t) else { return Vec::new() };
    let (cs_catalog, cs_schema, cs_name, collation) = if dt.has_charset_and_collation {
        (s(catalog), s("PUBLIC"), s(CHARACTER_SET_NAME), s("OFF"))
    } else {
        (Value::Null, Value::Null, Value::Null, Value::Null)
    };
    let default_sql = c.and_then(|c| c.default_expression.as_ref()).map(crate::expression::sql::unenclosed);
    let generated = c.is_some_and(|c| c.is_generated());
    let identity = c.is_some_and(|c| c.is_identity());
    let (column_default, is_generated, generation_expression) = if identity {
        (Value::Null, s("NEVER"), Value::Null)
    } else if generated {
        (Value::Null, s("ALWAYS"), opt(&default_sql))
    } else {
        (opt(&default_sql), s("NEVER"), Value::Null)
    };
    let on_update = c.and_then(|c| c.on_update_expression.as_ref()).map(crate::expression::sql::unenclosed);
    vec![
        s(catalog),
        s(schema),
        s(table),
        s(name),
        int(position as i64),
        column_default,
        s(if c.is_none_or(|c| c.nullable) { "YES" } else { "NO" }),
        s(&sys(&dt.data_type)),
        dt.character_precision.clone(),
        dt.character_precision,
        dt.numeric_precision,
        dt.numeric_precision_radix,
        dt.numeric_scale,
        dt.datetime_precision,
        dt.interval_type,
        dt.interval_precision,
        cs_catalog.clone(),
        cs_schema.clone(),
        cs_name,
        cs_catalog,
        cs_schema,
        collation,
        // DOMAIN_CATALOG, DOMAIN_SCHEMA, DOMAIN_NAME
        domain.as_ref().map_or(Value::Null, |_| s(catalog)),
        domain.as_ref().map_or(Value::Null, |d| s(&d.0)),
        domain.as_ref().map_or(Value::Null, |d| s(&d.1)),
        dt.maximum_cardinality,
        s(&position.to_string()),
        s(if identity { "YES" } else { "NO" }),
        if identity { s(if c.is_some_and(|c| c.generated_always) { "ALWAYS" } else { "BY DEFAULT" }) } else { Value::Null },
        seq.map_or(Value::Null, |q| Value::Bigint(q.start_value)),
        seq.map_or(Value::Null, |q| Value::Bigint(q.increment)),
        seq.map_or(Value::Null, |q| Value::Bigint(q.max_value)),
        seq.map_or(Value::Null, |q| Value::Bigint(q.min_value)),
        seq.map_or(Value::Null, |q| s(if q.cycle == Cycle::Cycle { "YES" } else { "NO" })),
        is_generated,
        generation_expression,
        dt.declared_data_type,
        dt.declared_numeric_precision,
        dt.declared_numeric_scale,
        dt.geometry_type,
        dt.geometry_srid,
        seq.filter(|q| q.cycle != Cycle::Exhausted).map_or(Value::Null, |q| Value::Bigint(q.base_value)),
        seq.map_or(Value::Null, |q| Value::Bigint(q.cache_size)),
        opt(&on_update),
        Value::Boolean(c.is_none_or(|c| c.visible)),
        Value::Boolean(c.is_some_and(|c| c.default_on_null)),
        // Column.getSelectivity(): 0 (not set) reads as Constants.SELECTIVITY_DEFAULT
        int(match c.map_or(0, |c| c.selectivity) {
            0 => 50,
            x => x,
        } as i64),
        c.map_or(Value::Null, |c| opt(&c.comment)),
    ]
}

fn columns_rows(db: &Database, catalog: &str) -> Vec<Vec<Value>> {
    let mut rows = Vec::new();
    for (table, cols) in meta_columns() {
        for (i, (n, t)) in cols.iter().enumerate() {
            rows.push(column_row(
                catalog,
                &schema_name(),
                &crate::engine::db_settings::sys(table),
                n,
                i + 1,
                t,
                None,
                None,
                None,
            ));
        }
    }
    for id in all_table_and_view_ids(db) {
        if db.synonyms.contains_key(&id) {
            // H2 2.3.230 fails to list the columns of a materialized view (NullPointerException)
            continue;
        }
        if let Some(v) = db.views.get(&id) {
            for (i, (n, t)) in v.columns.iter().enumerate() {
                rows.push(column_row(catalog, &v.schema, &v.name, n, i + 1, t, None, None, None));
            }
            continue;
        }
        let t = db.table(id);
        for (i, c) in t.columns.iter().enumerate() {
            let seq = c.sequence.and_then(|id| db.sequences.get(&id));
            let domain = c.domain.as_ref().and_then(|(id, _)| db.domains.get(id)).map(|d| (d.schema.clone(), d.name.clone()));
            rows.push(column_row(catalog, &t.schema, &t.name, &c.name, i + 1, &c.type_info, Some(c), seq, domain));
        }
    }
    rows.retain(|r| !r.is_empty());
    rows
}

fn check_constraints(db: &Database, catalog: &str) -> Vec<Vec<Value>> {
    all_constraints(db)
        .into_iter()
        .filter_map(|c| match &c.kind {
            ConstraintKind::Check { expression } | ConstraintKind::Domain { expression, .. } => Some(vec![
                s(catalog),
                s(&c.schema),
                s(&c.name),
                s(&crate::expression::sql::unenclosed(expression)),
            ]),
            _ => None,
        })
        .collect()
}

/// `synonyms(session, rows, catalog)`.
fn synonyms(db: &Database, catalog: &str) -> Vec<Vec<Value>> {
    let mut rows = Vec::new();
    for sc in db.schemas.values() {
        for id in sc.synonyms.values() {
            let k = &db.synonyms[id];
            if k.query_sql.is_some() {
                continue;
            }
            rows.push(vec![
                s(catalog),
                s(&k.schema),
                s(&k.name),
                s(&k.for_name),
                s(&k.for_schema),
                s("SYNONYM"),
                s("VALID"),
                opt(&k.comment),
            ]);
        }
    }
    rows
}

/// `triggers(session, rows, catalog)`: a row per event of each trigger.
fn triggers(db: &Database, catalog: &str) -> Vec<Vec<Value>> {
    use crate::schema::trigger_object::trigger_type as tt;
    let mut rows = Vec::new();
    for sc in db.schemas.values() {
        for id in sc.triggers.values() {
            let t = &db.triggers[id];
            let (table_schema, table_name) = match t.target {
                crate::schema::TriggerTarget::Table(x) => (&db.tables[&x].schema, &db.tables[&x].name),
                crate::schema::TriggerTarget::View(x) => (&db.views[&x].schema, &db.views[&x].name),
            };
            let events = [(tt::INSERT, "INSERT"), (tt::UPDATE, "UPDATE"), (tt::DELETE, "DELETE"), (tt::SELECT, "SELECT")];
            for (bit, event) in events {
                if t.type_mask & bit == 0 {
                    continue;
                }
                rows.push(vec![
                    s(catalog),
                    s(&t.schema),
                    s(&t.name),
                    s(event),
                    s(catalog),
                    s(table_schema),
                    s(table_name),
                    s(if t.row_based { "ROW" } else { "STATEMENT" }),
                    s(if t.insteadof {
                        "INSTEAD OF"
                    } else if t.before {
                        "BEFORE"
                    } else {
                        "AFTER"
                    }),
                    Value::Boolean(t.on_rollback),
                    s(&t.trigger_class_name),
                    Value::Integer(t.queue_size),
                    Value::Boolean(t.no_wait),
                    opt(&t.comment),
                ]);
            }
        }
    }
    rows
}

/// `routines(session, rows, catalog)`: every method of each function alias whose class loads (an alias whose
/// methods do not load is left out).
fn routines(db: &Database, catalog: &str) -> R<Vec<Vec<Value>>> {
    use crate::schema::function_alias::method;
    let mut rows = Vec::new();
    for sc in db.schemas.values() {
        for id in sc.functions.values() {
            if let Some(agg) = db.user_aggregates.get(id) {
                // a user aggregate: its class, a NULL data type, never deterministic
                let (a, b) = data_type_columns(catalog, &TypeInfo::NULL, "RESULT")?;
                let mut row = vec![
                    s(catalog),
                    s(&agg.schema),
                    s(&agg.name),
                    s(catalog),
                    s(&agg.schema),
                    s(&agg.name),
                    s("AGGREGATE"),
                ];
                row.extend(a);
                row.extend([s("EXTERNAL"), Value::Null, s(&agg.class_name), s("JAVA"), s("GENERAL"), s("NO")]);
                row.extend(b);
                row.push(opt(&agg.comment));
                rows.push(row);
                continue;
            }
            let alias = &db.function_aliases[id];
            let Ok(methods) = alias.java_methods() else { continue };
            for (i, &m) in methods.iter().enumerate() {
                let t = method(m).ret.type_info();
                let (routine_type, dt) = if t.value_type == vt::NULL {
                    ("PROCEDURE", data_type_columns(catalog, &TypeInfo::INTEGER, "RESULT")?)
                } else {
                    ("FUNCTION", data_type_columns(catalog, &t, "RESULT")?)
                };
                let (mut a, mut b) = dt;
                if routine_type == "PROCEDURE" {
                    // DataTypeInformation.NULL
                    a.iter_mut().take(16).for_each(|v| *v = Value::Null);
                    b.iter_mut().for_each(|v| *v = Value::Null);
                }
                let mut row = vec![
                    s(catalog),
                    s(&alias.schema),
                    s(&format!("{}_{}", alias.name, i + 1)),
                    s(catalog),
                    s(&alias.schema),
                    s(&alias.name),
                    s(routine_type),
                ];
                row.extend(a);
                row.extend([
                    s("EXTERNAL"),
                    // ROUTINE_DEFINITION: the source (none for a Java method)
                    Value::Null,
                    s(&format!("{}.{}", alias.class_name, alias.method_name)),
                    s("JAVA"),
                    s("GENERAL"),
                    s(if alias.deterministic { "YES" } else { "NO" }),
                ]);
                row.extend(b);
                row.push(opt(&alias.comment));
                rows.push(row);
            }
        }
    }
    Ok(rows)
}

/// `parameters(session, rows, catalog)`: the parameters of every method of each function alias.
fn parameters(db: &Database, catalog: &str) -> R<Vec<Vec<Value>>> {
    use crate::schema::function_alias::method;
    let mut rows = Vec::new();
    for sc in db.schemas.values() {
        for id in sc.functions.values() {
            let Some(alias) = db.function_aliases.get(id) else { continue };
            let Ok(methods) = alias.java_methods() else { continue };
            for (i, &m) in methods.iter().enumerate() {
                for (p, class) in method(m).params.iter().enumerate() {
                    let pos = p + 1;
                    let t = class.type_info();
                    let (a, b) = data_type_columns(catalog, &t, &pos.to_string())?;
                    let mut row = vec![
                        s(catalog),
                        s(&alias.schema),
                        s(&format!("{}_{}", alias.name, i + 1)),
                        int(pos as i64),
                        s("IN"),
                        s("NO"),
                        s(if matches!(t.value_type, vt::BLOB | vt::CLOB) { "YES" } else { "NO" }),
                        s(&format!("P{pos}")),
                    ];
                    row.extend(a);
                    // DECLARED_DATA_TYPE .. DECLARED_NUMERIC_SCALE, PARAMETER_DEFAULT, GEOMETRY_TYPE, GEOMETRY_SRID
                    let mut b = b.into_iter();
                    row.extend(b.by_ref().take(3));
                    row.push(Value::Null);
                    row.extend(b);
                    rows.push(row);
                }
            }
        }
    }
    Ok(rows)
}

/// `constants(session, ...)`: by schema, then name.
fn constants(db: &Database, catalog: &str) -> R<Vec<Vec<Value>>> {
    let mut rows = Vec::new();
    for sc in db.schemas.values() {
        for id in sc.constants.values() {
            let k = &db.constants[id];
            let (a, b) = data_type_columns(catalog, &ops::type_of(&k.value), "TYPE")?;
            let mut row = vec![s(catalog), s(&k.schema), s(&k.name), s(&ops::get_sql(&k.value))];
            row.extend(a.into_iter().skip(0));
            row.extend(b);
            row.push(opt(&k.comment));
            rows.push(row);
        }
    }
    Ok(rows)
}

/// Which table `elementTypesFields` fills.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Etf {
    ElementTypes,
    Fields,
    EnumValues,
}

/// `elementTypesFields(session, rows, catalog, type)`: the element types, row fields or enum values of every
/// table and view column and domain, by schema.
fn element_types_fields(db: &Database, catalog: &str, kind: Etf) -> R<Vec<Vec<Value>>> {
    let mut rows = Vec::new();
    for sc in db.schemas.values() {
        let mut objects: Vec<(&str, Vec<&TypeInfo>)> = Vec::new();
        for &t in sc.tables.values() {
            let t = db.table(t);
            objects.push((t.name.as_str(), t.columns.iter().map(|c| &c.type_info).collect()));
        }
        for &v in sc.views.values() {
            let v = &db.views[&v];
            objects.push((v.name.as_str(), v.columns.iter().map(|c| &c.1).collect()));
        }
        for (name, types) in objects {
            for (i, t) in types.into_iter().enumerate() {
                etf_row(&mut rows, catalog, kind, &sc.name, name, "TABLE", &(i + 1).to_string(), t)?;
            }
        }
        for &d in sc.domains.values() {
            let d = &db.domains[&d];
            etf_row(&mut rows, catalog, kind, &sc.name, &d.name, "DOMAIN", "TYPE", &d.type_info)?;
        }
        for &k in sc.constants.values() {
            let k = &db.constants[&k];
            etf_row(&mut rows, catalog, kind, &sc.name, &k.name, "CONSTANT", "TYPE", &ops::type_of(&k.value))?;
        }
    }
    Ok(rows)
}

/// The data type columns shared by ELEMENT_TYPES and FIELDS (`DATA_TYPE` .. `GEOMETRY_SRID` without the
/// identifiers).
fn data_type_columns(catalog: &str, t: &TypeInfo, dtd: &str) -> R<(Vec<Value>, Vec<Value>)> {
    let dt = data_type_information(t)?;
    let (cs_catalog, cs_schema, cs_name, collation) = if dt.has_charset_and_collation {
        (s(catalog), s("PUBLIC"), s(CHARACTER_SET_NAME), s("OFF"))
    } else {
        (Value::Null, Value::Null, Value::Null, Value::Null)
    };
    Ok((
        vec![
            s(&dt.data_type),
            dt.character_precision.clone(),
            dt.character_precision,
            cs_catalog.clone(),
            cs_schema.clone(),
            cs_name,
            cs_catalog,
            cs_schema,
            collation,
            dt.numeric_precision,
            dt.numeric_precision_radix,
            dt.numeric_scale,
            dt.datetime_precision,
            dt.interval_type,
            dt.interval_precision,
            dt.maximum_cardinality,
            s(dtd),
        ],
        vec![
            dt.declared_data_type,
            dt.declared_numeric_precision,
            dt.declared_numeric_scale,
            dt.geometry_type,
            dt.geometry_srid,
        ],
    ))
}

/// `elementTypesFieldsRow`.
#[allow(clippy::too_many_arguments)]
fn etf_row(
    rows: &mut Vec<Vec<Value>>,
    catalog: &str,
    kind: Etf,
    schema: &str,
    object: &str,
    object_type: &str,
    identifier: &str,
    t: &TypeInfo,
) -> R<()> {
    match (t.value_type, &t.ext) {
        (vt::ENUM, Some(ExtTypeInfo::Enum(values))) if kind == Etf::EnumValues => {
            for (o, v) in values.iter().enumerate() {
                rows.push(vec![
                    s(catalog),
                    s(schema),
                    s(object),
                    s(object_type),
                    s(identifier),
                    s(v),
                    int(o as i64 + crate::value::ops::enum_base()),
                ]);
            }
        }
        (vt::ARRAY, _) => {
            let c = t.component();
            let dtd = format!("{identifier}_");
            if kind == Etf::ElementTypes {
                let (a, b) = data_type_columns(catalog, &c, &dtd)?;
                let mut row = vec![s(catalog), s(schema), s(object), s(object_type), s(identifier)];
                row.extend(a);
                row.extend(b);
                rows.push(row);
            }
            etf_row(rows, catalog, kind, schema, object, object_type, &dtd, &c)?;
        }
        (vt::ROW, Some(ExtTypeInfo::Row(fields))) => {
            for (i, (name, ft)) in fields.iter().enumerate() {
                let dtd = format!("{identifier}_{}", i + 1);
                if kind == Etf::Fields {
                    let (a, b) = data_type_columns(catalog, ft, &dtd)?;
                    let mut row = vec![
                        s(catalog),
                        s(schema),
                        s(object),
                        s(object_type),
                        s(identifier),
                        s(name),
                        int(i as i64 + 1),
                    ];
                    row.extend(a);
                    row.extend(b);
                    rows.push(row);
                }
                etf_row(rows, catalog, kind, schema, object, object_type, &dtd, ft)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `domains(session, rows, catalog, ...)`: by schema, then name.
fn domains(db: &Database, catalog: &str) -> R<Vec<Vec<Value>>> {
    let mut rows = Vec::new();
    for sc in db.schemas.values() {
        for id in sc.domains.values() {
            let d = &db.domains[id];
            let dt = data_type_information(&d.type_info)?;
            let (cs_catalog, cs_schema, cs_name, collation) = if dt.has_charset_and_collation {
                (s(catalog), s("PUBLIC"), s(CHARACTER_SET_NAME), s("OFF"))
            } else {
                (Value::Null, Value::Null, Value::Null, Value::Null)
            };
            let parent = d.parent.as_ref().and_then(|(p, _)| db.domains.get(p));
            rows.push(vec![
                s(catalog),
                s(&d.schema),
                s(&d.name),
                s(&dt.data_type),
                dt.character_precision.clone(),
                dt.character_precision,
                cs_catalog.clone(),
                cs_schema.clone(),
                cs_name,
                cs_catalog,
                cs_schema,
                collation,
                dt.numeric_precision,
                dt.numeric_precision_radix,
                dt.numeric_scale,
                dt.datetime_precision,
                dt.interval_type,
                dt.interval_precision,
                opt(&d.default_expression.as_ref().map(crate::expression::sql::unenclosed)),
                dt.maximum_cardinality,
                s("TYPE"),
                dt.declared_data_type,
                dt.declared_numeric_precision,
                dt.declared_numeric_scale,
                dt.geometry_type,
                dt.geometry_srid,
                opt(&d.on_update_expression.as_ref().map(crate::expression::sql::unenclosed)),
                parent.map_or(Value::Null, |_| s(catalog)),
                parent.map_or(Value::Null, |p| s(&p.schema)),
                parent.map_or(Value::Null, |p| s(&p.name)),
                opt(&d.comment),
            ]);
        }
    }
    Ok(rows)
}

/// `domainConstraints(session, rows, catalog, ...)`.
fn domain_constraints(db: &Database, catalog: &str) -> Vec<Vec<Value>> {
    let mut rows = Vec::new();
    for c in all_constraints(db) {
        let Some(d) = c.domain().and_then(|d| db.domains.get(&d)) else { continue };
        rows.push(vec![
            s(catalog),
            s(&c.schema),
            s(&c.name),
            s(catalog),
            s(&d.schema),
            s(&d.name),
            s("NO"),
            s("NO"),
            opt(&c.comment),
        ]);
    }
    rows
}

fn constraint_type_name(c: &crate::schema::Constraint) -> &'static str {
    match &c.kind {
        ConstraintKind::Unique { primary_key: true, .. } => "PRIMARY KEY",
        ConstraintKind::Unique { .. } => "UNIQUE",
        ConstraintKind::Referential { .. } => "FOREIGN KEY",
        ConstraintKind::Check { .. } => "CHECK",
        ConstraintKind::Domain { .. } => "DOMAIN",
    }
}

fn constraint_column_usage(db: &Database, catalog: &str) -> R<Vec<Vec<Value>>> {
    let mut rows = Vec::new();
    for c in all_constraints(db) {
        let mut add = |table: &Table, column: &str| {
            rows.push(vec![
                s(catalog),
                s(&table.schema),
                s(&table.name),
                s(column),
                s(catalog),
                s(&c.schema),
                s(&c.name),
            ]);
        };
        // a domain constraint's VALUE is no table column
        if matches!(c.kind, ConstraintKind::Domain { .. }) {
            continue;
        }
        let table = db.table(c.table_id);
        match &c.kind {
            ConstraintKind::Domain { .. } => {}
            ConstraintKind::Check { expression } => {
                // getColumnsVisitor(columns, null): every table's columns, subqueries included
                for (tid, col) in check_columns(db, table, expression)? {
                    let t = db.table(tid);
                    add(t, &t.columns[col].name);
                }
            }
            ConstraintKind::Referential { ref_table, ref_columns, .. } => {
                let rt = db.table(*ref_table);
                for ic in ref_columns {
                    add(rt, &rt.columns[ic.column_id].name);
                }
                for ic in &c.columns {
                    add(table, &table.columns[ic.column_id].name);
                }
            }
            ConstraintKind::Unique { .. } => {
                for ic in &c.columns {
                    add(table, &table.columns[ic.column_id].name);
                }
            }
        }
    }
    Ok(rows)
}

/// The columns a check constraint's expression reads (`ExpressionVisitor.getColumnsVisitor(columns, null)`), as
/// (table id, column id): the table's own and those of the tables its subqueries read.
fn check_columns(db: &Database, table: &Table, e: &crate::expression::Expression) -> R<Vec<(i32, usize)>> {
    use super::query::{Ex, Filter, PreparedSelect, Scope, visit};
    let filters =
        vec![Filter { table_id: Some(table.id), alias: table.name.clone(), schema: table.schema.clone(), ..Filter::dual() }];
    let mut session = crate::engine::session::SessionState::new(0, "SA", 0);
    session.current_schema = table.schema.clone();
    let mut scope = Scope { db, filters: &filters, aggregates: None, session: Some(&session) };
    let ex = scope.resolve(e)?;
    let mut out: Vec<(i32, usize)> = Vec::new();
    fn add(out: &mut Vec<(i32, usize)>, table_id: Option<i32>, column: usize) {
        if let Some(t) = table_id {
            if !out.contains(&(t, column)) {
                out.push((t, column));
            }
        }
    }
    // `levels`: the filters of the enclosing queries, innermost last
    fn walk(e: &Ex, levels: &[&[Filter]], out: &mut Vec<(i32, usize)>) {
        visit(e, &mut |x| match x {
            Ex::Col { filter, column, .. } => {
                if let Some(fs) = levels.last() {
                    add(out, fs.get(*filter).and_then(|f| f.table_id), *column);
                }
            }
            Ex::Outer { depth, filter, column, .. } => {
                if let Some(fs) = levels.len().checked_sub(1 + depth).and_then(|i| levels.get(i)) {
                    add(out, fs.get(*filter).and_then(|f| f.table_id), *column);
                }
            }
            Ex::Subquery { query, .. }
            | Ex::Exists { query, .. }
            | Ex::Unique { query, .. }
            | Ex::InQuery { query, .. } => walk_query(query, levels, out),
            _ => {}
        });
    }
    fn walk_query(q: &PreparedSelect, levels: &[&[Filter]], out: &mut Vec<(i32, usize)>) {
        let mut inner: Vec<&[Filter]> = levels.to_vec();
        inner.push(&q.filters);
        for e in q.expressions.iter().chain(q.condition.iter()).chain(q.having.iter()).chain(q.group_by.iter()) {
            walk(e, &inner, out);
        }
        for f in &q.filters {
            for e in f.join_condition.iter().chain(f.filter_condition.iter()) {
                walk(e, &inner, out);
            }
        }
        for a in &q.aggregates {
            for e in a.arg.iter().chain(a.filter.iter()).chain(a.order.iter().map(|(x, _)| x)) {
                walk(e, &inner, out);
            }
        }
    }
    walk(&ex, &[&filters[..]], &mut out);
    Ok(out)
}

fn key_column_usage(db: &Database, catalog: &str) -> Vec<Vec<Value>> {
    let mut rows = Vec::new();
    for c in all_constraints(db) {
        let referenced = match &c.kind {
            ConstraintKind::Unique { .. } => None,
            ConstraintKind::Referential { ref_constraint, ref_columns, .. } => {
                Some((db.constraints.get(ref_constraint), ref_columns))
            }
            ConstraintKind::Check { .. } | ConstraintKind::Domain { .. } => continue,
        };
        let table = db.table(c.table_id);
        for (i, ic) in c.columns.iter().enumerate() {
            let mut position = Value::Null;
            if let Some((Some(unique), ref_columns)) = &referenced {
                if let Some(rc) = ref_columns.get(i) {
                    if let Some(j) = unique.columns.iter().position(|u| u.column_id == rc.column_id) {
                        position = int(j as i64 + 1);
                    }
                }
            }
            rows.push(vec![
                s(catalog),
                s(&c.schema),
                s(&c.name),
                s(catalog),
                s(&table.schema),
                s(&table.name),
                s(&ic.column_name),
                int(i as i64 + 1),
                position,
            ]);
        }
    }
    rows
}

fn action_name(a: &crate::command::ast::ConstraintAction) -> &'static str {
    use crate::command::ast::ConstraintAction::*;
    match a {
        Restrict => "RESTRICT",
        Cascade => "CASCADE",
        SetDefault => "SET DEFAULT",
        SetNull => "SET NULL",
    }
}

fn referential_constraints(db: &Database, catalog: &str) -> Vec<Vec<Value>> {
    let mut rows = Vec::new();
    for c in all_constraints(db) {
        if let ConstraintKind::Referential { ref_constraint, delete_action, update_action, .. } = &c.kind {
            let (us, un) = db
                .constraints
                .get(ref_constraint)
                .map(|u| (s(&u.schema), s(&u.name)))
                .unwrap_or((Value::Null, Value::Null));
            rows.push(vec![
                s(catalog),
                s(&c.schema),
                s(&c.name),
                s(catalog),
                us,
                un,
                s("NONE"),
                s(action_name(update_action)),
                s(action_name(delete_action)),
            ]);
        }
    }
    rows
}

/// The owner of every schema: the database's creating (first admin) user.
fn schema_owner(db: &Database) -> String {
    db.users.values().find(|u| u.admin).map(|u| u.name.clone()).unwrap_or_else(|| db.user_name.clone())
}

fn schemata(db: &Database, catalog: &str) -> Vec<Vec<Value>> {
    let owner = schema_owner(db);
    all_schema_names(db)
        .into_iter()
        .map(|name| {
            vec![
                s(catalog),
                s(&name),
                s(&sys(db.schemas.get(&name).and_then(|x| x.owner.as_deref()).unwrap_or(&owner))),
                s(catalog),
                s("PUBLIC"),
                s(CHARACTER_SET_NAME),
                Value::Null,
                s("OFF"),
                opt(&db.schemas.get(&name).and_then(|x| x.comment.clone())),
            ]
        })
        .collect()
}

/// `InformationSchemaTable.getRowCountApproximation`: the exact count for the tables that can give it.
fn meta_row_count_approximation(cx: &MetaContext, catalog: &str, name: &str) -> i64 {
    match name {
        "INFORMATION_SCHEMA_CATALOG_NAME" => 1,
        "SCHEMATA" => schemata(cx.db, catalog).len() as i64,
        "ROLES" => roles(cx.db, cx.user).len() as i64,
        "USERS" => users(cx.db, cx.user).len() as i64,
        "SESSIONS" => cx.db.session_count as i64,
        "IN_DOUBT" => 0,
        _ => ROW_COUNT_APPROXIMATION,
    }
}

fn tables(cx: &mut MetaContext, catalog: &str) -> R<Vec<Vec<Value>>> {
    let mut rows = Vec::new();
    for (name, is_view, _, _) in META_TABLES {
        rows.push(vec![
            s(catalog),
            s(&schema_name()),
            s(&crate::engine::db_settings::sys(name)),
            s(if *is_view { "VIEW" } else { "BASE TABLE" }),
            s("NO"),
            Value::Null,
            s("MEMORY"),
            Value::Null,
            // LAST_MODIFICATION: database.getModificationDataId() (not exposed by h2-rs)
            Value::Null,
            s("org.h2.table.InformationSchemaTable"),
            Value::Bigint(meta_row_count_approximation(cx, catalog, name)),
        ]);
    }
    let ids: Vec<i32> = all_table_and_view_ids(cx.db);
    for id in ids {
        if let Some(k) = cx.db.synonyms.get(&id).cloned() {
            // MaterializedView: a view that answers from its underlying table
            let under = cx.db.find_table(&k.for_schema, &k.for_name);
            let count = match under {
                Some(t) => cx.db.table_row_count(cx.tx, t)?,
                None => 0,
            };
            let cached = under.is_some_and(|t| cx.db.table(t).persist_indexes);
            rows.push(vec![
                s(catalog),
                s(&k.schema),
                s(&k.name),
                s("VIEW"),
                s("NO"),
                Value::Null,
                s(if cached { "CACHED" } else { "MEMORY" }),
                opt(&k.comment),
                Value::Null,
                s("org.h2.table.MaterializedView"),
                Value::Bigint(count),
            ]);
            continue;
        }
        if let Some(v) = cx.db.views.get(&id) {
            rows.push(vec![
                s(catalog),
                s(&v.schema),
                s(&v.name),
                s("VIEW"),
                s("NO"),
                Value::Null,
                s("MEMORY"),
                opt(&v.comment),
                Value::Null,
                s("org.h2.table.TableView"),
                // QueryExpressionTable.ROW_COUNT_APPROXIMATION
                Value::Bigint(100),
            ]);
            continue;
        }
        let count = cx.db.table_row_count(cx.tx, id)?;
        let t = cx.db.table(id);
        let local_temp = cx.db.temp_object_ids.contains(&id);
        rows.push(vec![
            s(catalog),
            s(&t.schema),
            s(&t.name),
            s(if t.global_temporary {
                "GLOBAL TEMPORARY"
            } else if local_temp {
                "LOCAL TEMPORARY"
            } else {
                "BASE TABLE"
            }),
            s("YES"),
            if t.on_commit_truncate {
                s("DELETE")
            } else if t.on_commit_drop {
                s("DROP")
            } else if t.global_temporary || local_temp {
                s("PRESERVE")
            } else {
                Value::Null
            },
            s(if t.global_temporary {
                "GLOBAL TEMPORARY"
            } else if local_temp {
                "LOCAL TEMPORARY"
            } else if t.persist_indexes {
                "CACHED"
            } else {
                "MEMORY"
            }),
            opt(&t.comment),
            // LAST_MODIFICATION: the table's last data modification id (not tracked by h2-rs)
            Value::Null,
            s("org.h2.mvstore.db.MVTable"),
            Value::Bigint(count),
        ]);
    }
    Ok(rows)
}

fn nulls_distinct_name(nd: &crate::command::ast::NullsDistinct) -> &'static str {
    use crate::command::ast::NullsDistinct::*;
    match nd {
        Distinct => "YES",
        AllDistinct => "ALL",
        NotDistinct => "NO",
    }
}

fn table_constraints(db: &Database, catalog: &str) -> Vec<Vec<Value>> {
    let mut rows = Vec::new();
    for c in all_constraints(db) {
        if matches!(c.kind, ConstraintKind::Domain { .. }) {
            continue;
        }
        let table = db.table(c.table_id);
        let index = c.index().and_then(|i| db.indexes.get(&i));
        let nulls_distinct = match &c.kind {
            ConstraintKind::Unique { primary_key: false, nulls_distinct, .. } => s(nulls_distinct_name(nulls_distinct)),
            _ => Value::Null,
        };
        rows.push(vec![
            s(catalog),
            s(&c.schema),
            s(&c.name),
            s(constraint_type_name(c)),
            s(catalog),
            s(&table.schema),
            s(&table.name),
            s("NO"),
            s("NO"),
            // ENFORCED: a referential constraint is enforced while both tables and the database check them
            s(match &c.kind {
                ConstraintKind::Referential { ref_table, .. }
                    if !(db.referential_integrity
                        && table.check_foreign_key_constraints
                        && db.tables.get(ref_table).is_none_or(|t| t.check_foreign_key_constraints)) =>
                {
                    "NO"
                }
                _ => "YES",
            }),
            nulls_distinct,
            if index.is_some() { s(catalog) } else { Value::Null },
            index.map_or(Value::Null, |i| s(&i.schema)),
            index.map_or(Value::Null, |i| s(&i.name)),
            opt(&c.comment),
        ]);
    }
    rows
}

fn indexes(db: &Database, catalog: &str, columns: bool) -> Vec<Vec<Value>> {
    let mut rows = Vec::new();
    for t in all_tables(db) {
        for id in &t.indexes {
            let Some(index) = db.indexes.get(id) else { continue };
            if columns {
                for (i, ic) in index.columns.iter().enumerate() {
                    use crate::command::ast::sort_order::*;
                    rows.push(vec![
                        s(catalog),
                        s(&index.schema),
                        s(&index.name),
                        s(catalog),
                        s(&t.schema),
                        s(&t.name),
                        s(&t.columns[ic.column_id].name),
                        int(i as i64 + 1),
                        s(if ic.sort_type & DESCENDING == 0 { "ASC" } else { "DESC" }),
                        if ic.sort_type & NULLS_FIRST != 0 {
                            s("FIRST")
                        } else if ic.sort_type & NULLS_LAST != 0 {
                            s("LAST")
                        } else {
                            Value::Null
                        },
                        Value::Boolean(i < index.unique_column_count),
                    ]);
                }
            } else {
                let it = &index.index_type;
                rows.push(vec![
                    s(catalog),
                    s(&index.schema),
                    s(&index.name),
                    s(catalog),
                    s(&t.schema),
                    s(&t.name),
                    s(&it.get_sql(false)),
                    it.nulls_distinct.as_ref().map_or(Value::Null, |nd| s(nulls_distinct_name(nd))),
                    Value::Boolean(it.belongs_to_constraint),
                    opt(&index.comment),
                    s(match index.storage {
                        IndexStorage::Delegate => "org.h2.mvstore.db.MVDelegateIndex",
                        IndexStorage::Secondary(_) => "org.h2.mvstore.db.MVSecondaryIndex",
                        IndexStorage::Spatial(_) => "org.h2.mvstore.db.MVSpatialIndex",
                    }),
                ]);
            }
        }
    }
    rows
}


fn is_admin(db: &Database, user: &str) -> bool {
    db.users.get(user).is_some_and(|u| u.admin)
}

/// `roles(session, rows)`: PUBLIC, then the other roles (an admin sees all, others the roles granted to them).
fn roles(db: &Database, current: &str) -> Vec<Vec<Value>> {
    let admin = is_admin(db, current);
    let granted = |role: &str| {
        fn rec(db: &Database, owner: &str, role: &str) -> bool {
            owner == role
                || db.rights.values().filter(|r| r.grantee == owner).filter_map(|r| r.granted_role.as_deref()).any(
                    |g| g == role || rec(db, g, role),
                )
        }
        rec(db, current, role)
    };
    let mut rows = Vec::new();
    if admin || granted("PUBLIC") {
        rows.push(vec![s(&sys("PUBLIC")), Value::Null]);
    }
    for r in db.roles.values() {
        if admin || granted(&r.name) {
            rows.push(vec![s(&sys(&r.name)), opt(&r.comment)]);
        }
    }
    rows
}

/// The schema and name of a right's object (`""` for none).
fn right_object_names(db: &Database, o: crate::schema::RightObject) -> (String, String) {
    use crate::schema::RightObject;
    match o {
        RightObject::Database => (String::new(), String::new()),
        RightObject::Schema(id) => {
            (db.schemas.values().find(|x| x.id == id).map(|x| x.name.clone()).unwrap_or_default(), String::new())
        }
        RightObject::Table(t) => (db.tables[&t].schema.clone(), db.tables[&t].name.clone()),
        RightObject::View(v) => (db.views[&v].schema.clone(), db.views[&v].name.clone()),
    }
}

/// `rights(session, ...)`: admins only.
fn rights(db: &Database, current: &str) -> Vec<Vec<Value>> {
    if !is_admin(db, current) {
        return Vec::new();
    }
    db.rights
        .values()
        .map(|r| {
            let grantee_type = if db.users.contains_key(&r.grantee) { "USER" } else { "ROLE" };
            match &r.granted_role {
                None => {
                    let (schema, table) = right_object_names(db, r.object);
                    vec![s(&sys(&r.grantee)), s(grantee_type), Value::Null, s(&r.rights()), s(&schema), s(&table)]
                }
                Some(role) => {
                    vec![s(&sys(&r.grantee)), s(grantee_type), s(&sys(role)), Value::Null, Value::Null, Value::Null]
                }
            }
        })
        .collect()
}

/// `tablePrivileges` / `columnPrivileges`: one row per right (and column) on a table.
fn privileges(db: &Database, catalog: &str, columns: bool) -> Vec<Vec<Value>> {
    use crate::schema::{RightObject, right};
    let mut rows = Vec::new();
    for r in db.rights.values() {
        let cols: Vec<String> = match r.object {
            RightObject::Table(t) if r.granted_role.is_none() => {
                db.tables[&t].columns.iter().map(|c| c.name.clone()).collect()
            }
            RightObject::View(v) if r.granted_role.is_none() => {
                db.views[&v].columns.iter().map(|c| c.0.clone()).collect()
            }
            _ => continue,
        };
        let (schema, table) = right_object_names(db, r.object);
        let grantable = if is_admin(db, &r.grantee) { "YES" } else { "NO" };
        let add = |rows: &mut Vec<Vec<Value>>, column: Option<&str>| {
            for (bit, name) in
                [(right::SELECT, "SELECT"), (right::INSERT, "INSERT"), (right::UPDATE, "UPDATE"), (right::DELETE, "DELETE")]
            {
                if r.mask & bit == 0 {
                    continue;
                }
                let mut row = vec![Value::Null, s(&sys(&r.grantee)), s(catalog), s(&schema), s(&table)];
                match column {
                    Some(c) => {
                        row.extend([s(c), s(name), s(grantable)]);
                    }
                    None => row.extend([s(name), s(grantable), s("NO")]),
                }
                rows.push(row);
            }
        };
        if columns {
            for c in &cols {
                add(&mut rows, Some(c));
            }
        } else {
            add(&mut rows, None);
        }
    }
    rows
}

fn users(db: &Database, current: &str) -> Vec<Vec<Value>> {
    let row = |u: &crate::schema::User| vec![s(&sys(&u.name)), Value::Boolean(u.admin), opt(&u.comment)];
    match db.users.get(current) {
        Some(u) if !u.admin => vec![row(u)],
        _ => db.users.values().map(row).collect(),
    }
}

fn sequences(db: &Database, catalog: &str) -> R<Vec<Vec<Value>>> {
    use crate::schema::sequence::Cycle;
    let mut rows = Vec::new();
    for sc in db.schemas.values() {
        for id in sc.sequences.values() {
            let Some(seq) = db.sequences.get(id) else { continue };
            if seq.belongs_to_table {
                continue;
            }
            let dt = data_type_information(&seq.data_type)?;
            rows.push(vec![
                s(catalog),
                s(&seq.schema),
                s(&seq.name),
                s(&dt.data_type),
                int(seq.effective_precision()),
                dt.numeric_precision_radix,
                dt.numeric_scale,
                Value::Bigint(seq.start_value),
                Value::Bigint(seq.min_value),
                Value::Bigint(seq.max_value),
                Value::Bigint(seq.increment),
                s(if seq.cycle == Cycle::Cycle { "YES" } else { "NO" }),
                dt.declared_data_type,
                dt.declared_numeric_precision,
                dt.declared_numeric_scale,
                if seq.cycle != Cycle::Exhausted { Value::Bigint(seq.base_value) } else { Value::Null },
                Value::Bigint(seq.cache_size),
                opt(&seq.comment),
            ]);
        }
    }
    Ok(rows)
}
