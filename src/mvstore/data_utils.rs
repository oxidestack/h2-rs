//! `org.h2.mvstore.DataUtils`, `WriteBuffer` and the big-endian `ByteBuffer` reads H2 does.

use std::collections::{BTreeMap, HashMap};

use super::error::{ERROR_FILE_CORRUPT, MvStoreError, Result};
use crate::mv_error;

pub const PAGE_TYPE_LEAF: i32 = 0;
pub const PAGE_TYPE_NODE: i32 = 1;
pub const PAGE_COMPRESSED: i32 = 2;
pub const PAGE_COMPRESSED_HIGH: i32 = 2 + 4;
pub const COMPRESSED_VAR_INT_MAX: i32 = 0x1fffff;
pub const COMPRESSED_VAR_LONG_MAX: i64 = 0x1ffffffffffff;
pub const PAGE_LARGE: i32 = 2 * 1024 * 1024;
pub const META_CHUNK: &str = "chunk.";
pub const META_ROOT: &str = "root.";
pub const META_NAME: &str = "name.";
pub const META_MAP: &str = "map.";

/// `DataUtils.getVarIntLen`.
pub fn get_var_int_len(x: i32) -> usize {
    if (x & (-1i32 << 7)) == 0 {
        1
    } else if (x & (-1i32 << 14)) == 0 {
        2
    } else if (x & (-1i32 << 21)) == 0 {
        3
    } else if (x & (-1i32 << 28)) == 0 {
        4
    } else {
        5
    }
}

/// `DataUtils.getVarLongLen`.
pub fn get_var_long_len(x: i64) -> usize {
    let mut x = x as u64;
    let mut i = 1;
    loop {
        x >>= 7;
        if x == 0 {
            return i;
        }
        i += 1;
    }
}

/// A read cursor over bytes with the semantics of a heap `ByteBuffer` (big-endian, `BufferUnderflowException` on
/// overrun, reported here as a corrupt-file error).
#[derive(Clone, Debug)]
pub struct ByteReader<'a> {
    data: &'a [u8],
    pos: usize,
}

fn underflow() -> MvStoreError {
    mv_error!(ERROR_FILE_CORRUPT, "Buffer underflow")
}

impl<'a> ByteReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        ByteReader { data, pos: 0 }
    }

    pub fn position(&self) -> usize {
        self.pos
    }

    pub fn set_position(&mut self, pos: usize) {
        self.pos = pos;
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    /// Restricts the readable bytes to `[0, limit)` (`ByteBuffer.limit`).
    pub fn limit(&mut self, limit: usize) {
        self.data = &self.data[..limit.min(self.data.len())];
    }

    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.pos.min(self.data.len())..]
    }

    pub fn get(&mut self) -> Result<i8> {
        let b = *self.data.get(self.pos).ok_or_else(underflow)?;
        self.pos += 1;
        Ok(b as i8)
    }

    pub fn get_u8(&mut self) -> Result<u8> {
        Ok(self.get()? as u8)
    }

    pub fn get_bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        if self.remaining() < len {
            return Err(underflow());
        }
        let s = &self.data[self.pos..self.pos + len];
        self.pos += len;
        Ok(s)
    }

    pub fn get_short(&mut self) -> Result<i16> {
        let b = self.get_bytes(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    pub fn get_int(&mut self) -> Result<i32> {
        let b = self.get_bytes(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn get_long(&mut self) -> Result<i64> {
        let b = self.get_bytes(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(i64::from_be_bytes(a))
    }

    /// `DataUtils.readVarInt`.
    pub fn read_var_int(&mut self) -> Result<i32> {
        let b = self.get()? as i32;
        if b >= 0 {
            return Ok(b);
        }
        let mut x = b & 0x7f;
        let b = self.get()? as i32;
        if b >= 0 {
            return Ok(x | (b << 7));
        }
        x |= (b & 0x7f) << 7;
        let b = self.get()? as i32;
        if b >= 0 {
            return Ok(x | (b << 14));
        }
        x |= (b & 0x7f) << 14;
        let b = self.get()? as i32;
        if b >= 0 {
            return Ok(x | (b << 21));
        }
        x |= ((b & 0x7f) << 21) | ((self.get()? as i32) << 28);
        Ok(x)
    }

    /// `DataUtils.readVarLong`.
    pub fn read_var_long(&mut self) -> Result<i64> {
        let mut x = self.get()? as i64;
        if x >= 0 {
            return Ok(x);
        }
        x &= 0x7f;
        let mut s = 7;
        while s < 64 {
            let b = self.get()? as i64;
            x |= (b & 0x7f) << s;
            if b >= 0 {
                break;
            }
            s += 7;
        }
        Ok(x)
    }

    /// `DataUtils.readString(buff)`: a var-int length in UTF-16 units, then the characters.
    pub fn read_string(&mut self) -> Result<String> {
        let len = self.read_var_int()?;
        if len < 0 {
            return Err(underflow());
        }
        self.read_string_len(len as usize)
    }

    /// `DataUtils.readString(buff, len)`: `len` UTF-16 units, each in one to three bytes.
    pub fn read_string_len(&mut self, len: usize) -> Result<String> {
        let mut chars = Vec::with_capacity(len);
        for _ in 0..len {
            let x = self.get_u8()? as u32;
            let c = if x < 0x80 {
                x
            } else if x >= 0xe0 {
                ((x & 0xf) << 12) + (((self.get_u8()? & 0x3f) as u32) << 6) + (self.get_u8()? & 0x3f) as u32
            } else {
                ((x & 0x1f) << 6) + (self.get_u8()? & 0x3f) as u32
            };
            chars.push(c as u16);
        }
        Ok(crate::util::jstring::from_utf16(&chars))
    }
}

const MIN_GROW: usize = 1024 * 1024;

/// `org.h2.mvstore.WriteBuffer`: a growable big-endian buffer with a movable position.
#[derive(Clone, Debug, Default)]
pub struct WriteBuffer {
    buf: Vec<u8>,
    pos: usize,
    limit: Option<usize>,
    /// A pooled buffer (`FileStore.writeBufferPool`): `buf` is its whole capacity, bytes included, and writing past
    /// it grows it as `WriteBuffer.grow` does.
    pooled: bool,
}

impl WriteBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// A `WriteBuffer` over the pooled buffer `bytes` (its length is its capacity; empty: a new buffer of
    /// `WriteBuffer()`'s 1 MiB). `clear()` keeps the bytes, so whatever the buffer held before stays where nothing
    /// is written.
    pub fn from_pool(bytes: Vec<u8>) -> Self {
        let buf = if bytes.is_empty() { vec![0; MIN_GROW] } else { bytes };
        WriteBuffer { buf, pos: 0, limit: None, pooled: true }
    }

    /// The buffer's bytes (its capacity) to put back in the pool.
    pub fn into_pool(self) -> Vec<u8> {
        self.buf
    }

    /// `WriteBuffer.grow`: a pooled buffer that must hold `end` bytes becomes a new zeroed one, at least 1 MiB and
    /// 50% larger, holding what was written so far (up to the position).
    fn ensure(&mut self, end: usize) {
        if !self.pooled {
            if end > self.buf.len() {
                self.buf.resize(end, 0);
            }
            return;
        }
        if end > self.buf.len() {
            let cap = self.buf.len();
            let used = self.pos.min(cap);
            let new_cap = cap + (end - cap).max(MIN_GROW).max(cap / 2);
            let mut grown = vec![0; new_cap];
            grown[..used].copy_from_slice(&self.buf[..used]);
            self.buf = grown;
        }
    }

    pub fn position(&self) -> usize {
        self.pos
    }

    pub fn set_position(&mut self, pos: usize) -> &mut Self {
        self.ensure(pos);
        self.pos = pos;
        self
    }

    /// `limit(n)`: the buffer's content ends at `n`; bytes up to it exist (zero-filled).
    pub fn set_limit(&mut self, limit: usize) {
        self.ensure(limit);
        self.limit = Some(limit);
    }

    pub fn limit(&self) -> usize {
        self.limit.unwrap_or(self.buf.len())
    }

    pub fn put_bytes(&mut self, b: &[u8]) -> &mut Self {
        let end = self.pos + b.len();
        self.ensure(end);
        self.buf[self.pos..end].copy_from_slice(b);
        self.pos = end;
        self
    }

    pub fn put(&mut self, b: u8) -> &mut Self {
        self.put_bytes(&[b])
    }

    pub fn put_short(&mut self, x: i16) -> &mut Self {
        self.put_bytes(&x.to_be_bytes())
    }

    pub fn put_int(&mut self, x: i32) -> &mut Self {
        self.put_bytes(&x.to_be_bytes())
    }

    pub fn put_long(&mut self, x: i64) -> &mut Self {
        self.put_bytes(&x.to_be_bytes())
    }

    /// Absolute `putInt(index, value)`; the position does not move.
    pub fn put_int_at(&mut self, index: usize, x: i32) -> &mut Self {
        let p = self.pos;
        self.set_position(index);
        self.put_int(x);
        self.pos = p;
        self
    }

    /// Absolute `putShort(index, value)`.
    pub fn put_short_at(&mut self, index: usize, x: i16) -> &mut Self {
        let p = self.pos;
        self.set_position(index);
        self.put_short(x);
        self.pos = p;
        self
    }

    /// `DataUtils.writeVarInt`.
    pub fn put_var_int(&mut self, x: i32) -> &mut Self {
        let mut x = x as u32;
        while (x & !0x7f) != 0 {
            self.put((x | 0x80) as u8);
            x >>= 7;
        }
        self.put(x as u8)
    }

    /// `DataUtils.writeVarLong`.
    pub fn put_var_long(&mut self, x: i64) -> &mut Self {
        let mut x = x as u64;
        while (x & !0x7f) != 0 {
            self.put((x | 0x80) as u8);
            x >>= 7;
        }
        self.put(x as u8)
    }

    /// `DataUtils.writeStringData` for the UTF-16 units of `s` (no length prefix).
    pub fn put_string_data(&mut self, units: &[u16]) -> &mut Self {
        for &c in units {
            let c = c as u32;
            if c < 0x80 {
                self.put(c as u8);
            } else if c >= 0x800 {
                self.put((0xe0 | (c >> 12)) as u8);
                self.put(((c >> 6) & 0x3f) as u8);
                self.put((c & 0x3f) as u8);
            } else {
                self.put((0xc0 | (c >> 6)) as u8);
                self.put((c & 0x3f) as u8);
            }
        }
        self
    }

    /// `StringDataType.write`: var-int UTF-16 length, then the string data.
    pub fn put_string(&mut self, s: &str) -> &mut Self {
        let units: Vec<u16> = s.encode_utf16().collect();
        self.put_var_int(units.len() as i32);
        self.put_string_data(&units)
    }

    /// A rewrite that came out shorter leaves the bytes after the position where they are, as H2's
    /// `ByteBuffer.position(int)` does; an unpooled buffer drops them.
    pub fn truncate_to_position(&mut self) {
        if !self.pooled {
            self.buf.truncate(self.pos);
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf[..self.limit()]
    }

    pub fn into_vec(mut self) -> Vec<u8> {
        let l = self.limit();
        self.buf.truncate(l);
        self.buf
    }
}

/// `DataUtils.encodeLength`: the length code 0..31 of a page's maximum length.
pub fn encode_length(len: i32) -> i32 {
    debug_assert!(len >= 0);
    if len <= 32 {
        return 0;
    }
    let mut code = (len as u32).leading_zeros() as i32;
    let remaining = (len as u32).wrapping_shl((code + 1) as u32) as i32;
    code += code;
    if (remaining & (1 << 31)) != 0 {
        code -= 1;
    }
    if (remaining << 1) != 0 {
        code -= 1;
    }
    (52 - code).min(31)
}

/// `DataUtils.getPageChunkId`.
pub fn get_page_chunk_id(pos: i64) -> i32 {
    ((pos as u64) >> 38) as i32
}

/// `DataUtils.getPageMapId` (of a table-of-content element).
pub fn get_page_map_id(toc_element: i64) -> i32 {
    ((toc_element as u64) >> 38) as i32
}

/// `DataUtils.getPageMaxLength`.
pub fn get_page_max_length(pos: i64) -> i32 {
    decode_page_length(((pos >> 1) & 31) as i32)
}

/// `DataUtils.decodePageLength`.
pub fn decode_page_length(code: i32) -> i32 {
    if code == 31 {
        return PAGE_LARGE;
    }
    (2 + (code & 1)) << ((code >> 1) + 4)
}

/// `DataUtils.getPageOffset`.
pub fn get_page_offset(toc_element: i64) -> i32 {
    (toc_element >> 6) as i32
}

/// `DataUtils.getPageType`.
pub fn get_page_type(pos: i64) -> i32 {
    (pos as i32) & 1
}

/// `DataUtils.isLeafPosition`.
pub fn is_leaf_position(pos: i64) -> bool {
    get_page_type(pos) == PAGE_TYPE_LEAF
}

/// `DataUtils.isPageSaved`.
pub fn is_page_saved(pos: i64) -> bool {
    (pos & !1) != 0
}

/// `DataUtils.composePagePos(chunkId, offset, length, type)`.
pub fn compose_page_pos(chunk_id: i32, offset: i32, length: i32, page_type: i32) -> i64 {
    ((chunk_id as i64) << 38) | ((offset as i64) << 6) | ((encode_length(length) as i64) << 1) | page_type as i64
}

/// `DataUtils.composePagePos(chunkId, tocElement)`.
pub fn compose_page_pos_from_toc(chunk_id: i32, toc_element: i64) -> i64 {
    (toc_element & 0x3F_FFFF_FFFF) | ((chunk_id as i64) << 38)
}

/// `DataUtils.composeTocElement`.
pub fn compose_toc_element(map_id: i32, offset: i32, length: i32, page_type: i32) -> i64 {
    ((map_id as i64) << 38) | ((offset as i64) << 6) | ((encode_length(length) as i64) << 1) | page_type as i64
}

/// `DataUtils.getCheckValue`.
pub fn get_check_value(x: i32) -> i16 {
    ((x >> 16) ^ x) as i16
}

/// A value appended with `DataUtils.appendMap`: longs and ints in hex, strings quoted when needed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapValue {
    Long(i64),
    Int(i32),
    Str(String),
}

impl From<i64> for MapValue {
    fn from(v: i64) -> Self {
        MapValue::Long(v)
    }
}
impl From<i32> for MapValue {
    fn from(v: i32) -> Self {
        MapValue::Int(v)
    }
}
impl From<&str> for MapValue {
    fn from(v: &str) -> Self {
        MapValue::Str(v.to_string())
    }
}
impl From<String> for MapValue {
    fn from(v: String) -> Self {
        MapValue::Str(v)
    }
}

impl MapValue {
    /// The value as `DataUtils.readHexLong` would see it.
    pub fn as_hex_long(&self) -> Result<i64> {
        match self {
            MapValue::Long(v) => Ok(*v),
            MapValue::Int(v) => Ok(*v as i64),
            MapValue::Str(s) => parse_hex_long(s),
        }
    }
}

fn append_map_key<'b>(buff: &'b mut String, key: &str) -> &'b mut String {
    if !buff.is_empty() {
        buff.push(',');
    }
    buff.push_str(key);
    buff.push(':');
    buff
}

/// `DataUtils.appendMap(buff, key, String)`.
pub fn append_map_str(buff: &mut String, key: &str, value: &str) {
    append_map_key(buff, key);
    if !value.contains(',') && !value.contains('"') {
        buff.push_str(value);
    } else {
        buff.push('"');
        for c in value.chars() {
            if c == '"' {
                buff.push('\\');
            }
            buff.push(c);
        }
        buff.push('"');
    }
}

/// `DataUtils.appendMap(buff, key, long)`: `Long.toHexString`.
pub fn append_map_long(buff: &mut String, key: &str, value: i64) {
    append_map_key(buff, key).push_str(&format!("{:x}", value as u64));
}

/// `DataUtils.appendMap(buff, key, int)`: `Integer.toHexString`.
pub fn append_map_int(buff: &mut String, key: &str, value: i32) {
    append_map_key(buff, key).push_str(&format!("{:x}", value as u32));
}

pub fn append_map_value(buff: &mut String, key: &str, value: &MapValue) {
    match value {
        MapValue::Long(v) => append_map_long(buff, key, *v),
        MapValue::Int(v) => append_map_int(buff, key, *v),
        MapValue::Str(v) => append_map_str(buff, key, v),
    }
}

/// `DataUtils.appendMap(buff, HashMap)`: entries sorted by key (`String` natural order).
pub fn append_map_sorted(buff: &mut String, map: &HashMap<String, MapValue>) {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort_by(|a, b| crate::util::jstring::compare(a, b));
    for k in keys {
        append_map_value(buff, k, &map[k]);
    }
}

fn not_a_map(s: &str) -> MvStoreError {
    mv_error!(ERROR_FILE_CORRUPT, "Not a map: {0}", s)
}

/// `parseMapValue`: returns the value and the index after it.
fn parse_map_value(s: &[char], mut i: usize, size: usize, whole: &str) -> Result<(String, usize)> {
    let mut buff = String::new();
    while i < size {
        let c = s[i];
        i += 1;
        if c == ',' {
            break;
        } else if c == '"' {
            while i < size {
                let mut c = s[i];
                i += 1;
                if c == '\\' {
                    if i == size {
                        return Err(not_a_map(whole));
                    }
                    c = s[i];
                    i += 1;
                } else if c == '"' {
                    break;
                }
                buff.push(c);
            }
        } else {
            buff.push(c);
        }
    }
    Ok((buff, i))
}

/// `DataUtils.parseMap`. Keeps key order of appearance (H2 uses a `HashMap`; order is never observable).
pub fn parse_map(s: &str) -> Result<BTreeMap<String, String>> {
    let chars: Vec<char> = s.chars().collect();
    let size = chars.len();
    let mut map = BTreeMap::new();
    let mut i = 0;
    while i < size {
        let start_key = i;
        let colon = chars[i..].iter().position(|&c| c == ':').ok_or_else(|| not_a_map(s))? + i;
        let key: String = chars[start_key..colon].iter().collect();
        let (value, next) = parse_map_value(&chars, colon + 1, size, s)?;
        map.insert(key, value);
        i = next;
    }
    Ok(map)
}

/// `DataUtils.parseChecksummedMap`: `None` when the checksum is wrong or the text is not a map. The returned map has
/// no `fletcher` entry.
pub fn parse_checksummed_map(bytes: &[u8]) -> Option<BTreeMap<String, String>> {
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && (bytes[start] as i8) <= b' ' as i8 {
        start += 1;
    }
    while start < end && (bytes[end - 1] as i8) <= b' ' as i8 {
        end -= 1;
    }
    // ISO-8859-1: one char per byte
    let chars: Vec<char> = bytes[start..end].iter().map(|&b| b as char).collect();
    let whole: String = chars.iter().collect();
    let size = chars.len();
    let mut map = BTreeMap::new();
    let mut i = 0;
    while i < size {
        let start_key = i;
        let colon = chars[i..].iter().position(|&c| c == ':')? + i;
        if colon - start_key == 8 && chars[start_key..colon].iter().copied().eq("fletcher".chars()) {
            let (value, _) = parse_map_value(&chars, colon + 1, size, &whole).ok()?;
            let check = i64::from_str_radix(&value, 16).ok()? as i32;
            if check == get_fletcher32(bytes, start, start_key - 1) {
                return Some(map);
            }
            return None;
        }
        let key: String = chars[start_key..colon].iter().collect();
        let (value, next) = parse_map_value(&chars, colon + 1, size, &whole).ok()?;
        map.insert(key, value);
        i = next;
    }
    None
}

/// `DataUtils.getFromMap(s, key)`.
pub fn get_from_map(s: &str, key: &str) -> Result<Option<String>> {
    let map = parse_map(s)?;
    Ok(map.get(key).cloned())
}

/// `DataUtils.getMapName`.
pub fn get_map_name(s: &str) -> Result<Option<String>> {
    get_from_map(s, "name")
}

/// `DataUtils.getFletcher32`.
pub fn get_fletcher32(bytes: &[u8], offset: usize, length: usize) -> i32 {
    let mut s1: u32 = 0xffff;
    let mut s2: u32 = 0xffff;
    let mut i = offset;
    let len = offset + (length & !1);
    while i < len {
        // reduce after 360 words (each word is two bytes)
        let end = (i + 720).min(len);
        while i < end {
            let x = ((bytes[i] as u32) << 8) | bytes[i + 1] as u32;
            i += 2;
            s1 = s1.wrapping_add(x);
            s2 = s2.wrapping_add(s1);
        }
        s1 = (s1 & 0xffff) + (s1 >> 16);
        s2 = (s2 & 0xffff) + (s2 >> 16);
    }
    if (length & 1) != 0 {
        // odd length: append 0
        let x = (bytes[i] as u32) << 8;
        s1 = s1.wrapping_add(x);
        s2 = s2.wrapping_add(s1);
    }
    s1 = (s1 & 0xffff) + (s1 >> 16);
    s2 = (s2 & 0xffff) + (s2 >> 16);
    ((s2 << 16) | s1) as i32
}

/// `DataUtils.parseHexLong`: unsigned hex.
pub fn parse_hex_long(x: &str) -> Result<i64> {
    u64::from_str_radix(x, 16)
        .map(|v| v as i64)
        .or_else(|_| i64::from_str_radix(x, 16))
        .map_err(|_| mv_error!(ERROR_FILE_CORRUPT, "Error parsing the value {0}", x))
}

/// `DataUtils.parseHexInt`: `(int) Long.parseLong(x, 16)`.
pub fn parse_hex_int(x: &str) -> Result<i32> {
    i64::from_str_radix(x, 16)
        .map(|v| v as i32)
        .map_err(|_| mv_error!(ERROR_FILE_CORRUPT, "Error parsing the value {0}", x))
}

/// `DataUtils.readHexLong(map, key, default)`.
pub fn read_hex_long(map: &BTreeMap<String, String>, key: &str, default: i64) -> Result<i64> {
    match map.get(key) {
        None => Ok(default),
        Some(v) => parse_hex_long(v),
    }
}

/// `DataUtils.readHexInt(map, key, default)`.
pub fn read_hex_int(map: &BTreeMap<String, String>, key: &str, default: i32) -> Result<i32> {
    match map.get(key) {
        None => Ok(default),
        Some(v) => parse_hex_int(v),
    }
}

/// `StringUtils.convertHexToBytes`.
pub fn convert_hex_to_bytes(s: &str) -> Result<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return Err(mv_error!(ERROR_FILE_CORRUPT, "Error parsing the value {0}", s));
    }
    (0..b.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&s[i..i + 2], 16)
                .map_err(|_| mv_error!(ERROR_FILE_CORRUPT, "Error parsing the value {0}", s))
        })
        .collect()
}

/// `StringUtils.convertBytesToHex` (lower case).
pub fn convert_bytes_to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `MathUtils.roundUpInt`.
pub fn round_up_int(x: i32, block_size_power_of_two: i32) -> i32 {
    (x + block_size_power_of_two - 1) & -block_size_power_of_two
}
