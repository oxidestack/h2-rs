//! `org.h2.result`: materialized query results.

use crate::value::Value;
use crate::value::type_info::TypeInfo;

/// `ResultColumn` / the column information of a `LocalResult`.
#[derive(Clone, Debug, PartialEq)]
pub struct ResultColumn {
    /// `getAlias` (the JDBC column label).
    pub label: String,
    /// `getColumnName`.
    pub column_name: String,
    pub schema_name: String,
    pub table_name: String,
    pub type_info: TypeInfo,
    /// `ResultSetMetaData.isNullable`: 0 no nulls, 1 nullable, 2 unknown.
    pub nullable: i32,
    pub identity: bool,
}

impl ResultColumn {
    pub fn new(label: &str, type_info: TypeInfo) -> Self {
        ResultColumn {
            label: label.to_string(),
            column_name: label.to_string(),
            schema_name: String::new(),
            table_name: String::new(),
            type_info,
            nullable: 2,
            identity: false,
        }
    }
}

/// `LocalResult`: columns and rows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalResult {
    pub columns: Vec<ResultColumn>,
    pub rows: Vec<Vec<Value>>,
}
