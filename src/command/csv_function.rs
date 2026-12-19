//! `CSVREAD` and `CSVWRITE` (`CSVReadFunction`, `CSVWriteFunction`) over [`crate::tools::csv::Csv`].

use super::query::Ctx;
use crate::message::{self, DbException};
use crate::result::ResultColumn;
use crate::tools::csv::{self, Csv};
use crate::value::Value;
use crate::value::type_info::TypeInfo;

type R<T> = Result<T, DbException>;

/// `args[index].getValue(session).getString()`, `None` where the argument is missing or NULL.
fn text(args: &[Value], index: usize) -> R<Option<String>> {
    match args.get(index) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => crate::value::ops::string_of(v).map(Some),
    }
}

/// `getString()` of a result value, LOBs read from the database (`JdbcResultSet.getString`).
fn cell(ctx: &Ctx, v: &Value) -> R<Option<String>> {
    match v {
        Value::Null => Ok(None),
        Value::Clob { data: crate::value::LobData::Database { lob_id, .. }, .. } => {
            Ok(Some(String::from_utf8_lossy(&ctx.db.read_lob(*lob_id)?).into_owned()))
        }
        Value::Blob { data: crate::value::LobData::Database { lob_id, .. }, .. } => {
            Ok(Some(crate::util::jstring::from_utf8(&ctx.db.read_lob(*lob_id)?)))
        }
        Value::JavaObject(_) => Err(crate::value::ops::data_conversion_error(v, crate::value::type_info::vt::VARCHAR)),
        v => crate::value::ops::string_of(v).map(Some),
    }
}

/// `CSVWriteFunction.getValue`: the query's rows to the file, the number of rows.
pub fn csv_write(ctx: &mut Ctx, args: &[Value]) -> R<Value> {
    if !ctx.db.users.get(&ctx.user).is_some_and(|u| u.admin) {
        return Err(DbException::get(message::ADMIN_RIGHTS_REQUIRED, &[]));
    }
    let mut csv = Csv::default();
    let options = text(args, 2)?;
    let charset = match &options {
        Some(o) if o.contains('=') => csv.set_options(o)?,
        _ => {
            csv::set_delimiter_escape(
                &mut csv,
                text(args, 3)?.as_deref(),
                text(args, 4)?.as_deref(),
                text(args, 5)?.as_deref(),
            );
            csv.null_string = text(args, 6)?;
            if let Some(ls) = text(args, 7)? {
                csv.line_separator = ls;
            }
            options
        }
    };
    let file_name = text(args, 0)?;
    let Some(sql) = text(args, 1)? else {
        return Err(DbException::get_invalid_value("SQL", "null"));
    };
    let r = super::dml::connection_query(ctx, &sql)?;
    let labels: Vec<String> = r.columns.iter().map(|c| c.label.clone()).collect();
    let mut rows = Vec::with_capacity(r.rows.len());
    for row in &r.rows {
        rows.push(row.iter().map(|v| cell(ctx, v)).collect::<R<Vec<_>>>()?);
    }
    let out = csv.write_rows(&labels, &rows);
    csv.write_file(file_name.as_deref(), &out, charset.as_deref())?;
    Ok(Value::Integer(rows.len() as i32))
}

/// What `CSVREAD`'s arguments make of the reader (`CSVReadFunction.getValue` / `getValueTemplate`).
fn reader_setup(args: &[Value]) -> R<(Csv, Option<String>, String, Option<Vec<String>>)> {
    let Some(file_name) = text(args, 0)? else {
        return Err(DbException::get(message::PARAMETER_NOT_SET_1, &["fileName"]));
    };
    let columns = text(args, 1)?;
    let mut csv = Csv::default();
    let options = text(args, 2)?;
    let charset = match &options {
        Some(o) if o.contains('=') => csv.set_options(o)?,
        _ => {
            csv::set_delimiter_escape(
                &mut csv,
                text(args, 3)?.as_deref(),
                text(args, 4)?.as_deref(),
                text(args, 5)?.as_deref(),
            );
            csv.null_string = text(args, 6)?;
            options
        }
    };
    let names = csv::array_split(columns.as_deref(), csv.field_separator_read, true);
    Ok((csv, charset, file_name, names))
}

/// The columns of `CSVREAD(...)` (`getValueTemplate`: the header read, no rows).
pub fn csv_read_columns(args: &[Value]) -> R<Vec<ResultColumn>> {
    let (csv, charset, file_name, names) = reader_setup(args)?;
    let r = csv.read(&file_name, names, charset.as_deref())?;
    Ok(r.column_names.iter().map(|n| varchar_column(n)).collect())
}

fn varchar_column(name: &str) -> ResultColumn {
    ResultColumn::new(name, TypeInfo::get(crate::value::type_info::vt::VARCHAR, 1_000_000_000, 0, None))
}

/// The rows of `CSVREAD(...)` (`getValue`).
pub fn csv_read_rows(args: &[Value]) -> R<Vec<Vec<Value>>> {
    let (csv, charset, file_name, names) = reader_setup(args)?;
    let mut r = csv.read(&file_name, names, charset.as_deref())?;
    let mut rows = Vec::new();
    while let Some(row) = r.read_row() {
        rows.push(row.into_iter().map(|v| v.map_or(Value::Null, Value::Varchar)).collect());
    }
    Ok(rows)
}

/// `FileFunction.getValue` of `FILE_READ(name [, encoding])`: the file as a BLOB, or as a CLOB in the encoding
/// (NULL: the default one). A `classpath:` name has no Java class path to read from here.
pub fn file_read(ctx: &mut Ctx, args: &[Value]) -> R<Value> {
    if !ctx.db.users.get(&ctx.user).is_some_and(|u| u.admin) {
        return Err(DbException::get(message::ADMIN_RIGHTS_REQUIRED, &[]));
    }
    let Some(name) = text(args, 0)? else { return Ok(Value::Null) };
    let bytes =
        std::fs::read(&name).map_err(|e| DbException::get(message::IO_EXCEPTION_2, &[&e.to_string(), &name]))?;
    if args.len() < 2 {
        return Ok(Value::Blob { octet_length: bytes.len() as i64, data: crate::value::LobData::Small(bytes) });
    }
    let text_value = csv::decode_text(&bytes, text(args, 1)?.as_deref())?;
    Ok(Value::Clob {
        char_length: text_value.chars().count() as i64,
        octet_length: text_value.len() as i64,
        data: crate::value::LobData::Small(text_value.into_bytes()),
    })
}

/// `FileFunction.getValue` of `FILE_WRITE(data, name)`: the data's bytes to the file, their number.
pub fn file_write(ctx: &mut Ctx, args: &[Value]) -> R<Value> {
    if !ctx.db.users.get(&ctx.user).is_some_and(|u| u.admin) {
        return Err(DbException::get(message::ADMIN_RIGHTS_REQUIRED, &[]));
    }
    if args[0].is_null() {
        return Ok(Value::Null);
    }
    let Some(name) = text(args, 1)? else { return Ok(Value::Null) };
    let bytes = match &args[0] {
        Value::Blob { data: crate::value::LobData::Small(b), .. }
        | Value::Clob { data: crate::value::LobData::Small(b), .. } => b.clone(),
        Value::Blob { data: crate::value::LobData::Database { lob_id, .. }, .. }
        | Value::Clob { data: crate::value::LobData::Database { lob_id, .. }, .. } => ctx.db.read_lob(*lob_id)?,
        Value::Varbinary(b) | Value::Binary(b) => b.clone(),
        v => crate::value::ops::string_of(v)?.into_bytes(),
    };
    std::fs::write(&name, &bytes).map_err(|e| DbException::get(message::IO_EXCEPTION_2, &[&e.to_string(), &name]))?;
    Ok(Value::Bigint(bytes.len() as i64))
}
