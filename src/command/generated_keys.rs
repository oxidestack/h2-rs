//! `CommandContainer.executeUpdateWithGeneratedKeys`: the generated keys a client asks for with an update
//! (`Statement.RETURN_GENERATED_KEYS`, column numbers or column names), taken from the rows the data change
//! statement leaves in its target table (`ResultOption.FINAL`, the rows of `FINAL TABLE (...)`).

use super::CommandContainer;
use super::ast::Statement;
use super::query::{self, Scope};
use crate::engine::database::Database;
use crate::engine::session::SessionState;
use crate::message::{self, DbException};
use crate::result::{LocalResult, ResultColumn};
use crate::value::Value;

type R<T> = Result<T, DbException>;

/// The generated keys request of `SessionRemote` / `TcpServerThread.readGeneratedKeysRequest` (`GeneratedKeysMode`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GeneratedKeysRequest {
    /// `Boolean.FALSE`: no generated keys.
    None,
    /// `Boolean.TRUE`: identity columns, columns with a non-constant default and primary key columns.
    Auto,
    /// `int[]`: 1-based column numbers.
    ColumnNumbers(Vec<i32>),
    /// `String[]`: column names.
    ColumnNames(Vec<String>),
}

/// The target table and the columns the generated keys take from its rows; `None` when the statement collects no
/// keys (it is not a data change statement, or it is a DELETE, or its target is not a table), so they are an empty
/// result.
pub fn key_columns(
    db: &Database,
    s: &SessionState,
    c: &CommandContainer,
    request: &GeneratedKeysRequest,
) -> R<Option<(i32, Vec<usize>)>> {
    // `prepared instanceof DataChangeStatement && prepared.getType() != CommandInterface.DELETE`
    let target = match &c.parsed.statement {
        Statement::Insert(i) => &i.table,
        Statement::Update(u) => &u.table,
        Statement::Merge(m) => &m.table,
        Statement::MergeUsing(m) => &m.target,
        _ => return Ok(None),
    };
    let Some(table_id) = query::table_filter(db, s, target, None)?.table_id else {
        return Ok(None);
    };
    let table = db.table(table_id);
    let columns: Vec<usize> = match request {
        GeneratedKeysRequest::None => return Ok(None),
        GeneratedKeysRequest::Auto => {
            let primary_key: Vec<usize> = db
                .find_primary_key(table_id)
                .map(|i| db.indexes[&i].columns.iter().map(|c| c.column_id).collect())
                .unwrap_or_default();
            let mut out = Vec::new();
            for (i, column) in table.columns.iter().enumerate() {
                let non_constant_default = match super::domain::effective_default(db, column) {
                    Some(e) => {
                        !query::is_const(&Scope { db, filters: &[], aggregates: None, session: Some(s) }.resolve(&e)?)
                    }
                    None => false,
                };
                if column.is_identity() || non_constant_default || primary_key.contains(&i) {
                    out.push(i);
                }
            }
            out
        }
        GeneratedKeysRequest::ColumnNumbers(indexes) => {
            let count = table.columns.len() as i32;
            let mut out = Vec::new();
            for &idx in indexes {
                if idx < 1 || idx > count {
                    return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[&format!("Index: {idx}")]));
                }
                out.push((idx - 1) as usize);
            }
            out
        }
        GeneratedKeysRequest::ColumnNames(names) => {
            let mut out = Vec::new();
            for name in names {
                // findColumn, then (DATABASE_TO_UPPER) the upper-case name, then any case
                let find = |n: &str| table.columns.iter().position(|c| c.name == n);
                let found = find(name)
                    .or_else(|| find(&name.to_ascii_uppercase()))
                    .or_else(|| table.columns.iter().position(|c| c.name.eq_ignore_ascii_case(name)));
                match found {
                    Some(i) => out.push(i),
                    None => return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[name])),
                }
            }
            out
        }
    };
    Ok(Some((table_id, columns)))
}

/// The keys result: `new LocalResult(session, expressionColumns, ...)` over `ExpressionColumn`s of the target
/// table, filled from the statement's final rows (`GeneratedKeysCollector.addRow`).
pub fn keys_result(db: &Database, table_id: i32, columns: &[usize], rows: Vec<Vec<Value>>) -> LocalResult {
    let table = db.table(table_id);
    let result_columns = columns
        .iter()
        .map(|&i| {
            let c = &table.columns[i];
            let mut r = ResultColumn::new(&c.name, c.type_info.clone());
            r.schema_name = table.schema.clone();
            r.table_name = table.name.clone();
            r.nullable = if c.nullable { 1 } else { 0 };
            r.identity = c.is_identity();
            r
        })
        .collect();
    let rows = rows
        .into_iter()
        .map(|row| columns.iter().map(|&i| row.get(i).cloned().unwrap_or(Value::Null)).collect())
        .collect();
    LocalResult { columns: result_columns, rows }
}

/// `MergedResult`: the keys of a batch's items, as one result whose columns are the distinct (alias, name, type)
/// columns in order of appearance, with no table and unknown nullability (`SimpleResult.Column`).
#[derive(Default)]
pub struct MergedResult {
    columns: Vec<ResultColumn>,
    rows: Vec<Vec<(usize, Value)>>,
}

impl MergedResult {
    pub fn add(&mut self, r: &LocalResult) {
        if r.columns.is_empty() {
            return;
        }
        let mut positions = Vec::new();
        for c in &r.columns {
            let p = match self
                .columns
                .iter()
                .position(|x| x.label == c.label && x.column_name == c.column_name && x.type_info == c.type_info)
            {
                Some(p) => p,
                None => {
                    let mut simple = ResultColumn::new(&c.label, c.type_info.clone());
                    simple.column_name = c.column_name.clone();
                    self.columns.push(simple);
                    self.columns.len() - 1
                }
            };
            positions.push(p);
        }
        for row in &r.rows {
            self.rows.push(positions.iter().copied().zip(row.iter().cloned()).collect());
        }
    }

    pub fn result(self) -> LocalResult {
        let n = self.columns.len();
        let rows = self
            .rows
            .into_iter()
            .map(|cells| {
                let mut row = vec![Value::Null; n];
                for (p, v) in cells {
                    row[p] = v;
                }
                row
            })
            .collect();
        LocalResult { columns: self.columns, rows }
    }
}
