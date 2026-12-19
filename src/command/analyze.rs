//! `org.h2.command.ddl.Analyze`: `ANALYZE [TABLE t] [SAMPLE_SIZE n]` stores each column's selectivity (the
//! percentage of distinct values among the sampled rows, `INFORMATION_SCHEMA.COLUMNS.SELECTIVITY`).

use crate::engine::database::{Database, ObjectRef, R};
use crate::engine::session::SessionState;
use crate::message::{self, DbException};
use crate::value::Value;

use super::ast::TableName;

/// `DbSettings.analyzeSample` (`ANALYZE_SAMPLE`, default 10000).
const ANALYZE_SAMPLE: i32 = 10_000;

/// `Constants.SELECTIVITY_DISTINCT_COUNT`.
const SELECTIVITY_DISTINCT_COUNT: usize = 10_000;

/// `Analyze.update()`.
pub fn analyze(db: &mut Database, s: &mut SessionState, table: Option<&TableName>, sample: Option<i32>) -> R<i64> {
    // session.getUser().checkAdmin()
    if !db.starting && !db.users.get(&s.user).is_some_and(|u| u.admin) {
        return Err(DbException::get(message::ADMIN_RIGHTS_REQUIRED, &[]));
    }
    let sample = sample.unwrap_or_else(|| db.analyze_setting("ANALYZE_SAMPLE", ANALYZE_SAMPLE));
    match table {
        // Parser.readTableOrView: a view is found but not analyzed (its table type is VIEW)
        Some(t) => {
            let schema = t.schema.clone().unwrap_or_else(|| s.current_schema.clone());
            db.schema(&schema)?;
            match db.find_table(&schema, &t.name) {
                Some(id) => analyze_table(db, s, id, sample, true)?,
                None if db.find_view(&schema, &t.name).is_some() => {}
                None => return Err(super::ddl::table_not_found(db, &schema, &t.name)),
            }
        }
        // getAllSchemasNoMeta, getAllTablesAndViews
        None => {
            let ids: Vec<i32> = db
                .schemas
                .values()
                .filter(|sc| sc.name != crate::command::information_schema::schema_name())
                .flat_map(|sc| sc.tables.values().copied())
                .collect();
            for id in ids {
                analyze_table(db, s, id, sample, true)?;
            }
        }
    }
    Ok(0)
}

/// `SessionLocal.analyzeTables`, after the transaction of `s` committed: the tables `MVTable.analyzeIfRequired` marked
/// are analyzed with `ANALYZE_SAMPLE / 10` rows in a transaction of their own, committed at once.
pub fn analyze_marked_tables(db: &mut Database, s: &mut SessionState) -> R<()> {
    let Some(tables) = db.tables_to_analyze.remove(&s.id).filter(|t| !t.is_empty()) else {
        return Ok(());
    };
    let sample = db.analyze_setting("ANALYZE_SAMPLE", ANALYZE_SAMPLE) / 10;
    let mut result = Ok(());
    for table in tables {
        if let Err(e) = analyze_table(db, s, table, sample, false) {
            result = Err(e);
            break;
        }
    }
    // analyze can lock the meta
    if let Some(tx) = s.transaction {
        db.unlock_meta(tx);
    }
    s.commit_analysis(db)?;
    result
}

/// `Analyze.analyzeTable(session, table, sample, manual)`.
fn analyze_table(db: &mut Database, s: &mut SessionState, table: i32, sample: i32, manual: bool) -> R<()> {
    // table.isValid(), getTableType() == TABLE
    let Some(t) = db.tables.get(&table) else { return Ok(()) };
    if !manual {
        // isSysTableLocked(), hasSelectTrigger()
        if db.sys_table_locked() || db.table_has_select_trigger(table) {
            return Ok(());
        }
    }
    // a local temporary table of another session; a table another session holds exclusively
    if db.local_temp_owner(table).is_some_and(|o| o != s.id) || db.locked_exclusively_by_other(s.id, table) {
        return Ok(());
    }
    let _ = t;
    let column_count = db.table(table).columns.len();
    if column_count == 0 {
        return Ok(());
    }
    let tx = s.transaction(db)?;
    let rows = db.table_rows(tx, table)?;
    let selectivities: Vec<Option<i32>> = if rows.is_empty() {
        vec![Some(0); column_count]
    } else {
        let mut data: Vec<Option<SelectivityData>> = db
            .table(table)
            .columns
            .iter()
            .map(|c| (!c.type_info.is_large_object()).then(SelectivityData::new))
            .collect();
        let mut row_number: i64 = 0;
        for row in &rows {
            for (i, d) in data.iter_mut().enumerate() {
                if let Some(d) = d {
                    d.add(row.values.get(i).and_then(|v| v.as_ref()).unwrap_or(&Value::Null));
                }
            }
            row_number += 1;
            if sample > 0 && row_number >= sample as i64 {
                break;
            }
        }
        data.iter().map(|d| d.as_ref().map(|d| d.selectivity(row_number))).collect()
    };
    for (i, sel) in selectivities.into_iter().enumerate() {
        if let Some(sel) = sel {
            db.table_mut(table).columns[i].selectivity = sel;
        }
    }
    let tx = s.transaction(db)?;
    db.update_meta(tx, ObjectRef::Table(table))
}

/// `Analyze.SelectivityData`: an open-addressing set of value hashes, flushed into `distinct_count` every
/// `SELECTIVITY_DISTINCT_COUNT` distinct hashes.
struct SelectivityData {
    distinct_count: i64,
    size: usize,
    elements: Vec<i32>,
    zero_element: bool,
    max_size: usize,
}

impl SelectivityData {
    fn new() -> Self {
        SelectivityData { distinct_count: 0, size: 0, elements: vec![0; 8], zero_element: false, max_size: 7 }
    }

    fn add(&mut self, v: &Value) {
        let current_size = self.current_size();
        if current_size >= SELECTIVITY_DISTINCT_COUNT {
            self.size = 0;
            self.elements.iter_mut().for_each(|e| *e = 0);
            self.zero_element = false;
            self.distinct_count += current_size as i64;
        }
        let hash = value_hash_code(v);
        if hash == 0 {
            self.zero_element = true;
        } else {
            if self.size >= self.max_size {
                self.rehash();
            }
            self.add_hash(hash);
        }
    }

    fn selectivity(&self, count: i64) -> i32 {
        if count == 0 {
            return 0;
        }
        let s = (100 * (self.distinct_count + self.current_size() as i64) / count) as i32;
        if s <= 0 { 1 } else { s }
    }

    fn current_size(&self) -> usize {
        self.size + usize::from(self.zero_element)
    }

    fn add_hash(&mut self, element: i32) {
        let len = self.elements.len();
        let mask = len - 1;
        let mut index = (element as u32 as usize) & mask;
        let mut plus = 1;
        loop {
            let k = self.elements[index];
            if k == 0 {
                self.size += 1;
                self.elements[index] = element;
                return;
            } else if k == element {
                return;
            }
            index = (index + plus) & mask;
            plus += 1;
            if plus > len {
                // no space, ignore
                return;
            }
        }
    }

    fn rehash(&mut self) {
        self.size = 0;
        let old = std::mem::take(&mut self.elements);
        let len = old.len() << 1;
        self.elements = vec![0; len];
        self.max_size = len * 90 / 100;
        for k in old {
            if k != 0 {
                self.add_hash(k);
            }
        }
    }
}

/// `Value.hashCode()` where H2 derives it from the value alone. Strings, binaries, numerics and other types mix in
/// `Class.hashCode()`, an identity hash that differs per JVM; for them any stable hash of the value counts the same
/// distinct values.
fn value_hash_code(v: &Value) -> i32 {
    fn long(x: i64) -> i32 {
        (x ^ ((x as u64) >> 32) as i64) as i32
    }
    match v {
        Value::Null => 0,
        Value::Boolean(b) => i32::from(*b),
        Value::Tinyint(x) => i32::from(*x),
        Value::Smallint(x) => i32::from(*x),
        Value::Integer(x) => *x,
        // ValueBigint.hashCode: value ^ (value >> 32), an arithmetic shift
        Value::Bigint(x) => (x ^ (x >> 32)) as i32,
        Value::Double(x) => long(x.to_bits() as i64),
        Value::Real(x) => x.to_bits() as i32,
        Value::Date(d) => long(*d),
        Value::Time(n) => long(*n),
        Value::Timestamp { date_value, time_nanos } => {
            let (d, t) = (*date_value, *time_nanos);
            (d ^ ((d as u64) >> 32) as i64 ^ t ^ ((t as u64) >> 32) as i64) as i32
        }
        Value::TimestampTz { date_value, time_nanos, offset_seconds } => {
            let (d, t) = (*date_value, *time_nanos);
            (d ^ ((d as u64) >> 32) as i64 ^ t ^ ((t as u64) >> 32) as i64) as i32 ^ offset_seconds
        }
        Value::Uuid { high, low } => {
            let (h, l) = (*high, *low);
            (((h as u64) >> 32) as i64 ^ h ^ ((l as u64) >> 32) as i64 ^ l) as i32
        }
        Value::VarcharIgnorecase(x) => crate::util::jstring::hash_code(&x.to_uppercase()),
        other => {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            format!("{other:?}").hash(&mut h);
            let x = h.finish();
            let x = (x ^ (x >> 32)) as i32;
            // a non-null value never collapses into the NULL slot
            if x == 0 { 1 } else { x }
        }
    }
}
