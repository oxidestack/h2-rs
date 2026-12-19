//! `org.h2.mvstore.type` and the data types the SQL layer registers (`ValueDataType`, `RowDataType`,
//! `VersionedValueType`, `NullValueDataType`, the LOB map types), with their `MetaType` serialization.
//!
//! Keys and values are [`Datum`]s; a [`DataType`] reads, writes and compares them exactly as its H2 class does.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::data_utils::{ByteReader, WriteBuffer};
use super::error::{ERROR_INTERNAL, ERROR_UNKNOWN_DATA_TYPE, Result};
use super::rtree::{SpatialDataType, SpatialKey};
use crate::mv_error;
use crate::util::jstring;
use crate::value::codec;
use crate::value::{MATCH_ALL_ROW_KEY, SearchRow, Value};

/// `VersionedValue`: a committed value (`operation_id == 0`) or one written by an open transaction.
///
/// The values are shared (`Arc`), as H2's are references: a copy-on-write page copy clones its entries, and a deep
/// copy of every row in the page on each put made an insert cost grow with the rows of its leaf.
#[derive(Clone, Debug, PartialEq)]
pub struct VersionedValue {
    pub operation_id: i64,
    pub current: Option<Arc<Datum>>,
    pub committed: Option<Arc<Datum>>,
}

impl VersionedValue {
    /// `VersionedValueCommitted.getInstance(value)`.
    pub fn committed(value: Datum) -> Self {
        VersionedValue { operation_id: 0, current: Some(Arc::new(value)), committed: None }
    }

    /// `VersionedValueUncommitted.getInstance(operationId, value, committedValue)`.
    pub fn uncommitted(operation_id: i64, value: Option<Datum>, committed: Option<Datum>) -> Self {
        VersionedValue { operation_id, current: value.map(Arc::new), committed: committed.map(Arc::new) }
    }

    /// `getCurrentValue()`.
    pub fn current_value(&self) -> Option<&Datum> {
        self.current.as_deref()
    }

    /// `getCommittedValue()`: a committed entry's committed value is its value.
    pub fn committed_value(&self) -> Option<&Datum> {
        if self.operation_id == 0 { self.current.as_deref() } else { self.committed.as_deref() }
    }
}

/// `LobStorageMap.BlobMeta`.
#[derive(Clone, Debug, PartialEq)]
pub struct BlobMeta {
    pub stream_store_id: Vec<u8>,
    pub table_id: i32,
    pub byte_count: i64,
    pub hash: i64,
}

/// `LobStorageMap.BlobReference`.
#[derive(Clone, Debug, PartialEq)]
pub struct BlobReference {
    pub stream_store_id: Vec<u8>,
    pub lob_id: i64,
}

/// `org.h2.mvstore.tx.Record`: one undo log entry, the value of `undoLog.<n>` maps. `map_id < 0` is the commit
/// marker (`Record.COMMIT_MARKER`).
#[derive(Clone, Debug, PartialEq)]
pub struct UndoRecord {
    pub map_id: i32,
    pub key: Option<Box<Datum>>,
    /// The entry before the change (`Datum::Versioned`), `None` if the change added it.
    pub old_value: Option<Box<Datum>>,
}

impl UndoRecord {
    pub fn commit_marker() -> Self {
        UndoRecord { map_id: -1, key: None, old_value: None }
    }
}

/// What `Record.Type` asks of its `TransactionStore`: the key and value types of a map by id
/// (`transactionStore.getMap(mapId)`). Shared by every undo log of one store.
#[derive(Clone, Default)]
pub struct RecordTypes(pub Arc<Mutex<HashMap<i32, (DataType, DataType)>>>);

impl RecordTypes {
    pub fn set(&self, map_id: i32, key_type: DataType, value_type: DataType) {
        self.0.lock().expect("record types").insert(map_id, (key_type, value_type));
    }

    pub fn contains(&self, map_id: i32) -> bool {
        self.0.lock().expect("record types").contains_key(&map_id)
    }

    pub fn get(&self, map_id: i32) -> Result<(DataType, DataType)> {
        self.0
            .lock()
            .expect("record types")
            .get(&map_id)
            .cloned()
            .ok_or_else(|| mv_error!(ERROR_INTERNAL, "map with id {0} is missing", map_id))
    }
}

impl PartialEq for RecordTypes {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for RecordTypes {}

impl std::fmt::Debug for RecordTypes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecordTypes")
    }
}

/// What `org.h2.mvstore.type.ObjectDataType` holds, as far as it is ported: `null`, `Integer`, `Long`, `String`,
/// `byte[]` and `Object[]` (the keys and values of the prepared-transactions map). The other types it knows are refused with
/// `ERROR_UNKNOWN_DATA_TYPE`.
#[derive(Clone, Debug, PartialEq)]
pub enum JavaObject {
    Null,
    Integer(i32),
    String(String),
    /// `Long`
    Long(i64),
    /// `byte[]`
    Bytes(Vec<u8>),
    /// `Object[]`
    Array(Vec<JavaObject>),
}

/// `ObjectDataType`'s type ids (`TYPE_*`) and tags.
mod object_type {
    pub const NULL: u8 = 0;
    pub const INT: u8 = 4;
    pub const LONG: u8 = 5;
    pub const STRING: u8 = 11;
    pub const ARRAY: u8 = 14;
    pub const INTEGER_NEGATIVE: u8 = 33;
    pub const INTEGER_FIXED: u8 = 34;
    pub const LONG_NEGATIVE: u8 = 35;
    pub const LONG_FIXED: u8 = 36;
    pub const LONG_0_7: u8 = 80;
    pub const BYTE_ARRAY_0_15: u8 = 104;
    /// `ObjectDataType.COMMON_CLASSES` index of `byte.class`.
    pub const BYTE_CLASS_ID: u8 = 1;
    /// `DataUtils.COMPRESSED_VAR_LONG_MAX`
    pub const COMPRESSED_VAR_LONG_MAX: i64 = 0x1_ffff_ffff_ffff;
    pub const INTEGER_0_15: u8 = 64;
    pub const STRING_0_15: u8 = 88;
    /// `ObjectDataType.COMMON_CLASSES` index of `Object.class`.
    pub const OBJECT_CLASS_ID: u8 = 8;
    /// `DataUtils.COMPRESSED_VAR_INT_MAX`
    pub const COMPRESSED_VAR_INT_MAX: i32 = 0x1f_ffff;
}

impl JavaObject {
    fn type_id(&self) -> i32 {
        match self {
            JavaObject::Null => object_type::NULL as i32,
            JavaObject::Integer(_) => object_type::INT as i32,
            JavaObject::Long(_) => object_type::LONG as i32,
            JavaObject::String(_) => object_type::STRING as i32,
            JavaObject::Bytes(_) | JavaObject::Array(_) => object_type::ARRAY as i32,
        }
    }

    /// `ObjectDataType.write`.
    fn write(&self, buff: &mut WriteBuffer) {
        use object_type as t;
        match self {
            JavaObject::Null => {
                buff.put(t::NULL);
            }
            JavaObject::Integer(x) => {
                let x = *x;
                if x < 0 {
                    // -Integer.MIN_VALUE is smaller than 0
                    if x.wrapping_neg() < 0 || x.wrapping_neg() > t::COMPRESSED_VAR_INT_MAX {
                        buff.put(t::INTEGER_FIXED).put_int(x);
                    } else {
                        buff.put(t::INTEGER_NEGATIVE).put_var_int(-x);
                    }
                } else if x <= 15 {
                    buff.put(t::INTEGER_0_15 + x as u8);
                } else if x <= t::COMPRESSED_VAR_INT_MAX {
                    buff.put(t::INT).put_var_int(x);
                } else {
                    buff.put(t::INTEGER_FIXED).put_int(x);
                }
            }
            JavaObject::Long(x) => {
                let x = *x;
                if x < 0 {
                    // -Long.MIN_VALUE is smaller than 0
                    if x.wrapping_neg() < 0 || x.wrapping_neg() > t::COMPRESSED_VAR_LONG_MAX {
                        buff.put(t::LONG_FIXED).put_long(x);
                    } else {
                        buff.put(t::LONG_NEGATIVE).put_var_long(-x);
                    }
                } else if x <= 7 {
                    buff.put(t::LONG_0_7 + x as u8);
                } else if x <= t::COMPRESSED_VAR_LONG_MAX {
                    buff.put(t::LONG).put_var_long(x);
                } else {
                    buff.put(t::LONG_FIXED).put_long(x);
                }
            }
            JavaObject::Bytes(data) => {
                if data.len() <= 15 {
                    buff.put(t::BYTE_ARRAY_0_15 + data.len() as u8);
                } else {
                    buff.put(t::ARRAY).put(t::BYTE_CLASS_ID).put_var_int(data.len() as i32);
                }
                buff.put_bytes(data);
            }
            JavaObject::String(s) => {
                let units: Vec<u16> = s.encode_utf16().collect();
                if units.len() <= 15 {
                    buff.put(t::STRING_0_15 + units.len() as u8);
                } else {
                    buff.put(t::STRING).put_var_int(units.len() as i32);
                }
                buff.put_string_data(&units);
            }
            JavaObject::Array(items) => {
                buff.put(t::ARRAY).put(t::OBJECT_CLASS_ID).put_var_int(items.len() as i32);
                for x in items {
                    x.write(buff);
                }
            }
        }
    }

    /// `ObjectDataType.read`.
    fn read(buff: &mut ByteReader) -> Result<JavaObject> {
        use object_type as t;
        let tag = buff.get_u8()?;
        Ok(match tag {
            t::NULL => JavaObject::Null,
            t::INT => JavaObject::Integer(buff.read_var_int()?),
            t::INTEGER_NEGATIVE => JavaObject::Integer(buff.read_var_int()?.wrapping_neg()),
            t::INTEGER_FIXED => JavaObject::Integer(buff.get_int()?),
            t::LONG => JavaObject::Long(buff.read_var_long()?),
            t::LONG_NEGATIVE => JavaObject::Long(buff.read_var_long()?.wrapping_neg()),
            t::LONG_FIXED => JavaObject::Long(buff.get_long()?),
            t::STRING => {
                let len = buff.read_var_int()?;
                JavaObject::String(buff.read_string_len(len.max(0) as usize)?)
            }
            t::ARRAY => {
                let class_id = buff.get_u8()?;
                if class_id == t::BYTE_CLASS_ID {
                    let len = buff.read_var_int()?;
                    return Ok(JavaObject::Bytes(buff.get_bytes(len.max(0) as usize)?.to_vec()));
                }
                if class_id != t::OBJECT_CLASS_ID {
                    return Err(mv_error!(
                        ERROR_UNKNOWN_DATA_TYPE,
                        "Data type {0} is not ported",
                        "ObjectDataType array of a class other than Object"
                    ));
                }
                let len = buff.read_var_int()?;
                let mut items = Vec::new();
                for _ in 0..len.max(0) {
                    items.push(JavaObject::read(buff)?);
                }
                JavaObject::Array(items)
            }
            _ if (t::LONG_0_7..=t::LONG_0_7 + 7).contains(&tag) => JavaObject::Long((tag - t::LONG_0_7) as i64),
            _ if (t::BYTE_ARRAY_0_15..=t::BYTE_ARRAY_0_15 + 15).contains(&tag) => {
                JavaObject::Bytes(buff.get_bytes((tag - t::BYTE_ARRAY_0_15) as usize)?.to_vec())
            }
            _ if (t::INTEGER_0_15..=t::INTEGER_0_15 + 15).contains(&tag) => {
                JavaObject::Integer((tag - t::INTEGER_0_15) as i32)
            }
            _ if (t::STRING_0_15..=t::STRING_0_15 + 15).contains(&tag) => {
                JavaObject::String(buff.read_string_len((tag - t::STRING_0_15) as usize)?)
            }
            other => {
                return Err(mv_error!(
                    ERROR_UNKNOWN_DATA_TYPE,
                    "Data type {0} is not ported",
                    format!("ObjectDataType tag {other}")
                ));
            }
        })
    }

    /// `ObjectDataType.compare`: by type id, then within the type (arrays of `Object` element by element, then by
    /// length).
    fn compare(&self, other: &JavaObject) -> Ordering {
        match self.type_id().cmp(&other.type_id()) {
            Ordering::Equal => {}
            diff => return diff,
        }
        match (self, other) {
            (JavaObject::Integer(a), JavaObject::Integer(b)) => a.cmp(b),
            (JavaObject::Long(a), JavaObject::Long(b)) => a.cmp(b),
            (JavaObject::String(a), JavaObject::String(b)) => jstring::compare(a, b),
            // `ObjectArrayType.compare`: arrays of different component classes by the common class ids
            // (`byte` 1 before `Object` 8), `byte[]` as unsigned bytes, then by length
            (JavaObject::Bytes(_), JavaObject::Array(_)) => Ordering::Less,
            (JavaObject::Array(_), JavaObject::Bytes(_)) => Ordering::Greater,
            (JavaObject::Bytes(a), JavaObject::Bytes(b)) => a.cmp(b),
            (JavaObject::Array(a), JavaObject::Array(b)) => {
                for (x, y) in a.iter().zip(b) {
                    match x.compare(y) {
                        Ordering::Equal => {}
                        diff => return diff,
                    }
                }
                a.len().cmp(&b.len())
            }
            _ => Ordering::Equal,
        }
    }
}

/// A key or value of a map.
#[derive(Clone, Debug, PartialEq)]
pub enum Datum {
    /// A value of `ObjectDataType`.
    Object(JavaObject),
    Str(String),
    Long(i64),
    Bytes(Vec<u8>),
    /// A data type, as the type registry map (`_`) stores it.
    Type(DataType),
    Versioned(VersionedValue),
    Value(Value),
    /// A row, shared (`Arc`) for the same reason as [`VersionedValue`]'s values.
    Row(Arc<SearchRow>),
    BlobMeta(BlobMeta),
    BlobReference(BlobReference),
    Record(UndoRecord),
    /// A key of an R-tree map (`org.h2.mvstore.rtree.Spatial`).
    Spatial(SpatialKey),
}

impl Datum {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Datum::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_long(&self) -> Option<i64> {
        match self {
            Datum::Long(v) => Some(*v),
            _ => None,
        }
    }
}

impl From<&str> for Datum {
    fn from(s: &str) -> Self {
        Datum::Str(s.to_string())
    }
}
impl From<String> for Datum {
    fn from(s: String) -> Self {
        Datum::Str(s)
    }
}
impl From<i64> for Datum {
    fn from(v: i64) -> Self {
        Datum::Long(v)
    }
}

/// `RowDataType` state (`save` order: column count, sort types, indexes, store-keys flag).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowType {
    pub column_count: i32,
    pub sort_types: Option<Vec<i32>>,
    pub indexes: Option<Vec<i32>>,
    pub store_keys: bool,
}

/// A data type with the identity H2 gives it in the type registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataType {
    /// `org.h2.mvstore.type.ObjectDataType`, as far as [`JavaObject`] goes
    Object,
    /// `org.h2.mvstore.type.StringDataType`
    String,
    /// `org.h2.mvstore.type.LongDataType`
    Long,
    /// `org.h2.mvstore.type.ByteArrayDataType`
    ByteArray,
    /// `org.h2.mvstore.type.MetaType` (values of the type registry)
    Meta,
    /// `org.h2.mvstore.tx.VersionedValueType`
    VersionedValue(Box<DataType>),
    /// `org.h2.mvstore.db.ValueDataType` without row information (`sortTypes == null`)
    Value,
    /// `org.h2.mvstore.db.RowDataType`
    Row(RowType),
    /// `org.h2.mvstore.db.NullValueDataType`
    NullValue,
    /// `org.h2.mvstore.db.LobStorageMap$BlobMeta$Type`
    BlobMeta,
    /// `org.h2.mvstore.db.LobStorageMap$BlobReference$Type`
    BlobReference,
    /// `org.h2.mvstore.tx.Record$Type` (undo log values; never registered)
    Record(RecordTypes),
    /// `org.h2.mvstore.rtree.SpatialDataType` with this many dimensions (the key type of an R-tree map)
    Spatial(SpatialDataType),
}

const OBJECT_CLASS: &str = "org.h2.mvstore.type.ObjectDataType";
const STRING_CLASS: &str = "org.h2.mvstore.type.StringDataType";
const LONG_CLASS: &str = "org.h2.mvstore.type.LongDataType";
const BYTE_ARRAY_CLASS: &str = "org.h2.mvstore.type.ByteArrayDataType";
const META_CLASS: &str = "org.h2.mvstore.type.MetaType";
const VERSIONED_CLASS: &str = "org.h2.mvstore.tx.VersionedValueType";
const VERSIONED_FACTORY: &str = "org.h2.mvstore.tx.VersionedValueType$Factory";
const VALUE_CLASS: &str = "org.h2.mvstore.db.ValueDataType";
const VALUE_FACTORY: &str = "org.h2.mvstore.db.ValueDataType$Factory";
const ROW_CLASS: &str = "org.h2.mvstore.db.RowDataType";
const ROW_FACTORY: &str = "org.h2.mvstore.db.RowDataType$Factory";
const NULL_VALUE_CLASS: &str = "org.h2.mvstore.db.NullValueDataType";
const BLOB_META_CLASS: &str = "org.h2.mvstore.db.LobStorageMap$BlobMeta$Type";
const SPATIAL_CLASS: &str = "org.h2.mvstore.rtree.SpatialDataType";
const BLOB_REFERENCE_CLASS: &str = "org.h2.mvstore.db.LobStorageMap$BlobReference$Type";

/// `CompareMode.getInstance(null, 0).hashCode()`: name "OFF", strength 0.
fn default_compare_mode_hash() -> i32 {
    (31i32.wrapping_add(jstring::hash_code("OFF"))).wrapping_mul(31)
}

fn type_mismatch(t: &DataType, d: &Datum) -> crate::mvstore::error::MvStoreError {
    mv_error!(ERROR_INTERNAL, "{0} can not store {1}", format!("{t:?}"), format!("{d:?}"))
}

impl DataType {
    /// Reads one object (`DataType.read(ByteBuffer)`).
    pub fn read(&self, buff: &mut ByteReader) -> Result<Datum> {
        Ok(match self {
            DataType::Object => Datum::Object(JavaObject::read(buff)?),
            DataType::String => Datum::Str(buff.read_string()?),
            DataType::Long => Datum::Long(buff.read_var_long()?),
            DataType::ByteArray => {
                let n = buff.read_var_int()?;
                Datum::Bytes(buff.get_bytes(n.max(0) as usize)?.to_vec())
            }
            DataType::Meta => Datum::Type(DataType::read_meta(buff)?),
            DataType::VersionedValue(inner) => {
                let operation_id = buff.read_var_long()?;
                if operation_id == 0 {
                    Datum::Versioned(VersionedValue::committed(inner.read(buff)?))
                } else {
                    let flags = buff.get()?;
                    let current = if flags & 1 != 0 { Some(Arc::new(inner.read(buff)?)) } else { None };
                    let committed = if flags & 2 != 0 { Some(Arc::new(inner.read(buff)?)) } else { None };
                    Datum::Versioned(VersionedValue { operation_id, current, committed })
                }
            }
            DataType::Value => Datum::Value(codec::read_value(buff)?),
            DataType::Row(rt) => Datum::Row(Arc::new(codec::read_row(buff, rt)?)),
            DataType::NullValue => Datum::Value(Value::Null),
            DataType::BlobMeta => {
                let n = buff.read_var_int()?;
                let stream_store_id = buff.get_bytes(n.max(0) as usize)?.to_vec();
                let table_id = buff.read_var_int()?;
                let byte_count = buff.read_var_long()?;
                let hash = buff.get_long()?;
                Datum::BlobMeta(BlobMeta { stream_store_id, table_id, byte_count, hash })
            }
            DataType::BlobReference => {
                let n = buff.read_var_int()?;
                let stream_store_id = buff.get_bytes(n.max(0) as usize)?.to_vec();
                let lob_id = buff.read_var_long()?;
                Datum::BlobReference(BlobReference { stream_store_id, lob_id })
            }
            DataType::Spatial(t) => Datum::Spatial(t.read(buff)?),
            DataType::Record(types) => {
                let map_id = buff.read_var_int()?;
                if map_id < 0 {
                    return Ok(Datum::Record(UndoRecord::commit_marker()));
                }
                let (key_type, value_type) = types.get(map_id)?;
                let key = key_type.read(buff)?;
                let old_value = if buff.get()? == 1 { Some(Box::new(value_type.read(buff)?)) } else { None };
                Datum::Record(UndoRecord { map_id, key: Some(Box::new(key)), old_value })
            }
        })
    }

    /// Reads `len` objects of a page (`DataType.read(ByteBuffer, Object storage, int len)`).
    pub fn read_storage(&self, buff: &mut ByteReader, len: usize) -> Result<Vec<Datum>> {
        match self {
            DataType::VersionedValue(inner) => {
                if buff.get()? == 0 {
                    // fast path (no op ids or null entries)
                    (0..len).map(|_| Ok(Datum::Versioned(VersionedValue::committed(inner.read(buff)?)))).collect()
                } else {
                    (0..len).map(|_| self.read(buff)).collect()
                }
            }
            DataType::NullValue => Ok(vec![Datum::Value(Value::Null); len]),
            _ => (0..len).map(|_| self.read(buff)).collect(),
        }
    }

    /// Writes one object.
    pub fn write(&self, buff: &mut WriteBuffer, d: &Datum) -> Result<()> {
        match (self, d) {
            (DataType::Object, Datum::Object(o)) => o.write(buff),
            (DataType::String, Datum::Str(s)) => {
                buff.put_string(s);
            }
            (DataType::Long, Datum::Long(v)) => {
                buff.put_var_long(*v);
            }
            (DataType::ByteArray, Datum::Bytes(b)) => {
                buff.put_var_int(b.len() as i32).put_bytes(b);
            }
            (DataType::Meta, Datum::Type(t)) => t.write_meta(buff),
            (DataType::VersionedValue(inner), Datum::Versioned(v)) => {
                buff.put_var_long(v.operation_id);
                if v.operation_id == 0 {
                    let cur = v.current.as_ref().ok_or_else(|| type_mismatch(self, d))?;
                    inner.write(buff, cur)?;
                } else {
                    let flags = (if v.current.is_some() { 1 } else { 0 }) | (if v.committed.is_some() { 2 } else { 0 });
                    buff.put(flags);
                    if let Some(c) = &v.current {
                        inner.write(buff, c)?;
                    }
                    if let Some(c) = &v.committed {
                        inner.write(buff, c)?;
                    }
                }
            }
            (DataType::Value, Datum::Value(v)) => codec::write_value(buff, v)?,
            (DataType::Row(rt), Datum::Row(r)) => codec::write_row(buff, rt, r)?,
            (DataType::NullValue, Datum::Value(_)) => {}
            (DataType::BlobMeta, Datum::BlobMeta(m)) => {
                buff.put_var_int(m.stream_store_id.len() as i32)
                    .put_bytes(&m.stream_store_id)
                    .put_var_int(m.table_id)
                    .put_var_long(m.byte_count)
                    .put_long(m.hash);
            }
            (DataType::BlobReference, Datum::BlobReference(r)) => {
                buff.put_var_int(r.stream_store_id.len() as i32).put_bytes(&r.stream_store_id).put_var_long(r.lob_id);
            }
            (DataType::Spatial(t), Datum::Spatial(k)) => t.write(buff, k),
            (DataType::Record(types), Datum::Record(r)) => {
                buff.put_var_int(r.map_id);
                if r.map_id >= 0 {
                    let (key_type, value_type) = types.get(r.map_id)?;
                    key_type.write(buff, r.key.as_deref().ok_or_else(|| type_mismatch(self, d))?)?;
                    match &r.old_value {
                        None => {
                            buff.put(0);
                        }
                        Some(v) => {
                            buff.put(1);
                            value_type.write(buff, v)?;
                        }
                    }
                }
            }
            _ => return Err(type_mismatch(self, d)),
        }
        Ok(())
    }

    /// Writes the objects of a page (`DataType.write(WriteBuffer, Object storage, int len)`).
    pub fn write_storage(&self, buff: &mut WriteBuffer, items: &[Datum]) -> Result<()> {
        match self {
            DataType::VersionedValue(inner) => {
                let fast_path = items.iter().all(|d| match d {
                    Datum::Versioned(v) => v.operation_id == 0 && v.current.is_some(),
                    _ => false,
                });
                if fast_path {
                    buff.put(0);
                    for d in items {
                        if let Datum::Versioned(v) = d {
                            inner.write(buff, v.current.as_ref().expect("fast path"))?;
                        }
                    }
                } else {
                    buff.put(1);
                    for d in items {
                        self.write(buff, d)?;
                    }
                }
                Ok(())
            }
            DataType::NullValue => Ok(()),
            _ => {
                for d in items {
                    self.write(buff, d)?;
                }
                Ok(())
            }
        }
    }

    /// `DataType.compare`.
    pub fn compare(&self, a: &Datum, b: &Datum) -> Result<Ordering> {
        match (self, a, b) {
            (DataType::Object, Datum::Object(x), Datum::Object(y)) => Ok(x.compare(y)),
            (DataType::String, Datum::Str(x), Datum::Str(y)) => Ok(jstring::compare(x, y)),
            (DataType::Long, Datum::Long(x), Datum::Long(y)) => Ok(x.cmp(y)),
            (DataType::Value, Datum::Value(x), Datum::Value(y)) => codec::compare_values(x, y, 0),
            (DataType::Row(rt), Datum::Row(x), Datum::Row(y)) => codec::compare_rows(rt, x, y),
            (DataType::NullValue, _, _) => Ok(Ordering::Equal),
            (DataType::Spatial(t), Datum::Spatial(x), Datum::Spatial(y)) => Ok(t.compare(x, y)),
            (DataType::BlobReference, Datum::BlobReference(x), Datum::BlobReference(y)) => Ok(x
                .stream_store_id
                .len()
                .cmp(&y.stream_store_id.len())
                .then_with(|| {
                    let xs: Vec<i8> = x.stream_store_id.iter().map(|&b| b as i8).collect();
                    let ys: Vec<i8> = y.stream_store_id.iter().map(|&b| b as i8).collect();
                    xs.cmp(&ys)
                })
                .then(x.lob_id.cmp(&y.lob_id))),
            (DataType::VersionedValue(inner), Datum::Versioned(x), Datum::Versioned(y)) => {
                match (&x.current, &y.current) {
                    (Some(p), Some(q)) => inner.compare(p, q),
                    _ => Err(mv_error!(ERROR_INTERNAL, "Can not compare")),
                }
            }
            _ => Err(mv_error!(0, "Can not compare")),
        }
    }

    /// `binarySearch`: the index of `key`, or `-(insertion point) - 1`.
    pub fn binary_search(&self, key: &Datum, keys: &[Datum]) -> Result<isize> {
        if let DataType::Row(rt) = self {
            // RowDataType.binarySearch compares with compareSearchRows (index columns, then row key)
            if let Datum::Row(k) = key {
                return binary_search_by(keys, |x| match x {
                    Datum::Row(r) => codec::compare_search_rows(rt, k, r),
                    _ => Err(type_mismatch(self, x)),
                });
            }
        }
        binary_search_by(keys, |x| self.compare(key, x))
    }

    /// `MetaType.read`: a class name, then the state of stateful types.
    pub fn read_meta(buff: &mut ByteReader) -> Result<DataType> {
        let len = buff.read_var_int()?;
        let class_name = buff.read_string_len(len.max(0) as usize)?;
        Ok(match class_name.as_str() {
            OBJECT_CLASS => DataType::Object,
            STRING_CLASS => DataType::String,
            LONG_CLASS => DataType::Long,
            BYTE_ARRAY_CLASS => DataType::ByteArray,
            META_CLASS => DataType::Meta,
            NULL_VALUE_CLASS => DataType::NullValue,
            BLOB_META_CLASS => DataType::BlobMeta,
            BLOB_REFERENCE_CLASS => DataType::BlobReference,
            VERSIONED_FACTORY => DataType::VersionedValue(Box::new(DataType::read_meta(buff)?)),
            VALUE_FACTORY => {
                let sort_types = read_int_array(buff)?;
                let column_count = buff.read_var_int()?;
                let indexes = read_int_array(buff)?;
                let store_keys = buff.get()? != 0;
                // with a database, ValueDataType.Factory returns the row factory's RowDataType when sort types
                // are present
                match sort_types {
                    None => DataType::Value,
                    Some(sort_types) => {
                        DataType::Row(RowType { column_count, sort_types: Some(sort_types), indexes, store_keys })
                    }
                }
            }
            ROW_FACTORY => {
                let column_count = buff.read_var_int()?;
                let sort_types = read_int_array(buff)?;
                let indexes = read_int_array(buff)?;
                let store_keys = buff.get()? != 0;
                DataType::Row(RowType { column_count, sort_types, indexes, store_keys })
            }
            other => {
                return Err(mv_error!(ERROR_UNKNOWN_DATA_TYPE, "Data type {0} is not ported", other));
            }
        })
    }

    /// `MetaType.write`.
    pub fn write_meta(&self, buff: &mut WriteBuffer) {
        let name = match self {
            DataType::Object => OBJECT_CLASS,
            DataType::String => STRING_CLASS,
            DataType::Long => LONG_CLASS,
            DataType::ByteArray => BYTE_ARRAY_CLASS,
            DataType::Meta => META_CLASS,
            DataType::NullValue => NULL_VALUE_CLASS,
            DataType::BlobMeta => BLOB_META_CLASS,
            DataType::BlobReference => BLOB_REFERENCE_CLASS,
            DataType::VersionedValue(_) => VERSIONED_FACTORY,
            DataType::Value => VALUE_FACTORY,
            DataType::Row(_) => ROW_FACTORY,
            // never registered by H2 (its maps are opened with a plain builder)
            DataType::Record(_) => "org.h2.mvstore.tx.Record$Type",
            DataType::Spatial(_) => SPATIAL_CLASS,
        };
        buff.put_string(name);
        match self {
            DataType::VersionedValue(inner) => inner.write_meta(buff),
            DataType::Value => {
                // ValueDataType.save without a row factory: no sort types, 0 columns, no indexes, store keys
                write_int_array(buff, None);
                buff.put_var_int(0);
                write_int_array(buff, None);
                buff.put(1);
            }
            DataType::Row(rt) => {
                buff.put_var_int(rt.column_count);
                write_int_array(buff, rt.sort_types.as_deref());
                write_int_array(buff, rt.indexes.as_deref());
                buff.put(if rt.store_keys { 1 } else { 0 });
            }
            _ => {}
        }
    }

    /// `Objects.hashCode(dataType)`, the base of the type registry key; `None` for `NullValueDataType`, which
    /// keeps `Object.hashCode` (an identity hash that differs per JVM).
    pub fn hash_code(&self) -> Option<i32> {
        Some(match self {
            DataType::Object => jstring::hash_code(OBJECT_CLASS),
            DataType::String => jstring::hash_code(STRING_CLASS),
            DataType::Long => jstring::hash_code(LONG_CLASS),
            DataType::ByteArray => jstring::hash_code(BYTE_ARRAY_CLASS),
            DataType::Meta => jstring::hash_code(META_CLASS),
            DataType::BlobMeta => jstring::hash_code(BLOB_META_CLASS),
            DataType::BlobReference => jstring::hash_code(BLOB_REFERENCE_CLASS),
            DataType::NullValue | DataType::Record(_) | DataType::Spatial(_) => return None,
            DataType::VersionedValue(inner) => jstring::hash_code(VERSIONED_CLASS) ^ inner.hash_code()?,
            DataType::Value => {
                jstring::hash_code(VALUE_CLASS)
                    ^ jstring::int_array_hash_code(None)
                    ^ default_compare_mode_hash()
                    ^ jstring::int_array_hash_code(None)
            }
            DataType::Row(rt) => {
                let value_hash = jstring::hash_code(VALUE_CLASS)
                    ^ jstring::int_array_hash_code(rt.indexes.as_deref())
                    ^ default_compare_mode_hash()
                    ^ jstring::int_array_hash_code(rt.sort_types.as_deref());
                let mut res = jstring::hash_code(ROW_CLASS);
                res = res.wrapping_mul(31).wrapping_add(rt.column_count);
                res = res.wrapping_mul(31).wrapping_add(jstring::int_array_hash_code(rt.indexes.as_deref()));
                res = res.wrapping_mul(31).wrapping_add(jstring::int_array_hash_code(rt.sort_types.as_deref()));
                res.wrapping_mul(31).wrapping_add(value_hash)
            }
        })
    }

    /// `TxMapBuilder.getDataTypeRegistrationKey`: `Integer.toHexString(Objects.hashCode(dataType))`.
    pub fn registration_key(&self) -> Option<String> {
        self.hash_code().map(jstring::to_hex_string)
    }
}

fn binary_search_by(keys: &[Datum], mut cmp: impl FnMut(&Datum) -> Result<Ordering>) -> Result<isize> {
    // compare(key, keys[x]) as H2 does: > 0 means the key is larger
    let mut low: isize = 0;
    let mut high: isize = keys.len() as isize - 1;
    let mut x = high >> 1;
    while low <= high {
        match cmp(&keys[x as usize])? {
            Ordering::Greater => low = x + 1,
            Ordering::Less => high = x - 1,
            Ordering::Equal => return Ok(x),
        }
        x = (low + high) >> 1;
    }
    Ok(-(low + 1))
}

fn read_int_array(buff: &mut ByteReader) -> Result<Option<Vec<i32>>> {
    let len = buff.read_var_int()? - 1;
    if len < 0 {
        return Ok(None);
    }
    (0..len).map(|_| buff.read_var_int()).collect::<Result<Vec<_>>>().map(Some)
}

fn write_int_array(buff: &mut WriteBuffer, a: Option<&[i32]>) {
    match a {
        None => {
            buff.put_var_int(0);
        }
        Some(a) => {
            buff.put_var_int(a.len() as i32 + 1);
            for &i in a {
                buff.put_var_int(i);
            }
        }
    }
}

/// Exposed for row comparison of keys that carry `MATCH_ALL_ROW_KEY`.
pub const MATCH_ALL: i64 = MATCH_ALL_ROW_KEY;
