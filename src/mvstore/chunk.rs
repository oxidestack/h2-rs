//! `org.h2.mvstore.Chunk` / `SFChunk`: a unit of data written to the file at once, with its header, footer and
//! the metadata line kept in the layout map.

use std::collections::BTreeMap;

use super::data_utils::{
    ByteReader, WriteBuffer, append_map_int, append_map_long, append_map_str, convert_bytes_to_hex,
    convert_hex_to_bytes, get_fletcher32, parse_map, read_hex_int, read_hex_long,
};
use super::error::{ERROR_FILE_CORRUPT, ERROR_INTERNAL, Result};
use crate::mv_error;
use crate::util::bitset::BitSet;

/// `Chunk.MAX_ID`.
pub const MAX_ID: i32 = (1 << 26) - 1;
/// `Chunk.MAX_HEADER_LENGTH`.
pub const MAX_HEADER_LENGTH: usize = 1024;
/// `Chunk.FOOTER_LENGTH`.
pub const FOOTER_LENGTH: usize = 128;

const ATTR_CHUNK: &str = "chunk";
const ATTR_BLOCK: &str = "block";
const ATTR_LEN: &str = "len";
const ATTR_MAP: &str = "map";
const ATTR_MAX: &str = "max";
const ATTR_NEXT: &str = "next";
const ATTR_PAGES: &str = "pages";
const ATTR_ROOT: &str = "root";
const ATTR_TIME: &str = "time";
const ATTR_VERSION: &str = "version";
const ATTR_LIVE_MAX: &str = "liveMax";
const ATTR_LIVE_PAGES: &str = "livePages";
const ATTR_UNUSED: &str = "unused";
const ATTR_UNUSED_AT_VERSION: &str = "unusedAtVersion";
const ATTR_PIN_COUNT: &str = "pinCount";
const ATTR_TOC: &str = "toc";
const ATTR_OCCUPANCY: &str = "occupancy";
const ATTR_FLETCHER: &str = "fletcher";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    pub id: i32,
    /// The start block number within the file.
    pub block: i64,
    /// The length in number of blocks.
    pub len: i32,
    pub page_count: i32,
    pub page_count_live: i32,
    /// Byte offset of the table of content within the chunk.
    pub toc_pos: i32,
    /// Pages removed from the chunk, by sequential page number.
    pub occupancy: BitSet,
    pub max_len: i64,
    pub max_len_live: i64,
    pub collect_priority: i32,
    pub layout_root_pos: i64,
    pub version: i64,
    /// Milliseconds since the store was created.
    pub time: i64,
    pub unused: i64,
    pub unused_at_version: i64,
    /// The last used map id.
    pub map_id: i32,
    /// The predicted position of the next chunk.
    pub next: i64,
    pub pin_count: i32,
}

impl Chunk {
    /// `Chunk(int id)`.
    pub fn new(id: i32) -> Result<Self> {
        if !(0..=MAX_ID).contains(&id) {
            return Err(mv_error!(ERROR_FILE_CORRUPT, "Invalid chunk id {0}", id));
        }
        Ok(Chunk {
            id,
            block: 0,
            len: 0,
            page_count: 0,
            page_count_live: 0,
            toc_pos: 0,
            occupancy: BitSet::new(),
            max_len: 0,
            max_len_live: 0,
            collect_priority: 0,
            layout_root_pos: 0,
            version: 0,
            time: 0,
            unused: 0,
            unused_at_version: 0,
            map_id: 0,
            next: 0,
            pin_count: 0,
        })
    }

    /// `Chunk(String s)`: a full metadata line from the layout map or a chunk header.
    pub fn from_string(s: &str) -> Result<Self> {
        Self::from_map(&parse_map(s)?, true)
    }

    /// `Chunk(Map, full)`; `full == false` reads only what a footer carries.
    pub fn from_map(map: &BTreeMap<String, String>, full: bool) -> Result<Self> {
        let mut c = Chunk::new(read_hex_int(map, ATTR_CHUNK, -1)?)?;
        c.block = read_hex_long(map, ATTR_BLOCK, 0)?;
        c.len = read_hex_int(map, ATTR_LEN, 0)?;
        c.version = read_hex_long(map, ATTR_VERSION, c.id as i64)?;
        if full {
            c.page_count = read_hex_int(map, ATTR_PAGES, 0)?;
            c.page_count_live = read_hex_int(map, ATTR_LIVE_PAGES, c.page_count)?;
            c.map_id = read_hex_int(map, ATTR_MAP, 0)?;
            c.max_len = read_hex_long(map, ATTR_MAX, 0)?;
            c.max_len_live = read_hex_long(map, ATTR_LIVE_MAX, c.max_len)?;
            c.layout_root_pos = read_hex_long(map, ATTR_ROOT, 0)?;
            c.time = read_hex_long(map, ATTR_TIME, 0)?;
            c.unused = read_hex_long(map, ATTR_UNUSED, 0)?;
            c.unused_at_version = read_hex_long(map, ATTR_UNUSED_AT_VERSION, 0)?;
            c.next = read_hex_long(map, ATTR_NEXT, 0)?;
            c.pin_count = read_hex_int(map, ATTR_PIN_COUNT, 0)?;
            c.toc_pos = read_hex_int(map, ATTR_TOC, 0)?;
            match map.get(ATTR_OCCUPANCY) {
                None => c.occupancy = BitSet::new(),
                Some(hex) => {
                    c.occupancy = BitSet::value_of(&convert_hex_to_bytes(hex)?);
                    if (c.page_count - c.page_count_live) as usize != c.occupancy.cardinality() {
                        return Err(mv_error!(
                            ERROR_FILE_CORRUPT,
                            "Inconsistent occupancy info {0} - {1} != {2} {3}",
                            c.page_count,
                            c.page_count_live,
                            c.occupancy.cardinality(),
                            c.as_string()
                        ));
                    }
                }
            }
        }
        Ok(c)
    }

    /// `Chunk.readChunkHeader`: the text up to the first newline; returns it and the offset after it.
    pub fn read_chunk_header(buff: &[u8]) -> Result<(String, usize)> {
        let data = &buff[..buff.len().min(MAX_HEADER_LENGTH)];
        for (i, &b) in data.iter().enumerate() {
            if b == b'\n' {
                let s: String = data[..i].iter().map(|&b| b as char).collect();
                return Ok((s.trim_matches(|c: char| c <= ' ').to_string(), i + 1));
            }
        }
        Err(mv_error!(ERROR_FILE_CORRUPT, "Not a valid chunk header"))
    }

    /// `Chunk.estimateHeaderSize`.
    pub fn estimate_header_size(&self) -> usize {
        self.header_bytes().len() + 104 + 1
    }

    /// `Chunk.writeChunkHeader`: the header padded with spaces to `max_length - 1`, then a newline.
    pub fn write_chunk_header(&self, buff: &mut WriteBuffer, max_length: usize) -> Result<()> {
        let terminator_position = buff.position() + max_length - 1;
        let header = self.header_bytes();
        buff.put_bytes(&header);
        while buff.position() < terminator_position {
            buff.put(b' ');
        }
        if max_length != 0 && buff.position() > terminator_position {
            return Err(mv_error!(
                ERROR_INTERNAL,
                "Chunk metadata too long {0} {1} {2}",
                terminator_position,
                buff.position(),
                self.header()
            ));
        }
        buff.put(b'\n');
        Ok(())
    }

    /// `Chunk.getMetaKey`: `chunk.<hex id>`.
    pub fn meta_key(chunk_id: i32) -> String {
        format!("{ATTR_CHUNK}.{:x}", chunk_id as u32)
    }

    /// `Chunk.getFillRate`.
    pub fn fill_rate(&self) -> i32 {
        if self.max_len_live <= 0 {
            0
        } else if self.max_len_live == self.max_len {
            100
        } else {
            1 + (98 * self.max_len_live / self.max_len) as i32
        }
    }

    /// `Chunk.asString()` / `dump`: the line stored in the layout map.
    pub fn as_string(&self) -> String {
        let mut buff = String::with_capacity(240);
        append_map_int(&mut buff, ATTR_CHUNK, self.id);
        append_map_long(&mut buff, ATTR_BLOCK, self.block);
        append_map_int(&mut buff, ATTR_LEN, self.len);
        append_map_int(&mut buff, ATTR_PAGES, self.page_count);
        if self.page_count != self.page_count_live {
            append_map_int(&mut buff, ATTR_LIVE_PAGES, self.page_count_live);
        }
        append_map_long(&mut buff, ATTR_MAX, self.max_len);
        if self.max_len != self.max_len_live {
            append_map_long(&mut buff, ATTR_LIVE_MAX, self.max_len_live);
        }
        append_map_int(&mut buff, ATTR_MAP, self.map_id);
        if self.next != 0 {
            append_map_long(&mut buff, ATTR_NEXT, self.next);
        }
        append_map_long(&mut buff, ATTR_ROOT, self.layout_root_pos);
        append_map_long(&mut buff, ATTR_TIME, self.time);
        if self.unused != 0 {
            append_map_long(&mut buff, ATTR_UNUSED, self.unused);
        }
        if self.unused_at_version != 0 {
            append_map_long(&mut buff, ATTR_UNUSED_AT_VERSION, self.unused_at_version);
        }
        append_map_long(&mut buff, ATTR_VERSION, self.version);
        if self.pin_count > 0 {
            append_map_int(&mut buff, ATTR_PIN_COUNT, self.pin_count);
        }
        if self.toc_pos > 0 {
            append_map_int(&mut buff, ATTR_TOC, self.toc_pos);
        }
        if !self.occupancy.is_empty() {
            append_map_str(&mut buff, ATTR_OCCUPANCY, &convert_bytes_to_hex(&self.occupancy.to_byte_array()));
        }
        buff
    }

    /// `Chunk.getHeader()`.
    pub fn header(&self) -> String {
        String::from_utf8_lossy(&self.header_bytes()).into_owned()
    }

    fn header_bytes(&self) -> Vec<u8> {
        let mut buff = String::with_capacity(240);
        append_map_int(&mut buff, ATTR_CHUNK, self.id);
        append_map_int(&mut buff, ATTR_LEN, self.len);
        append_map_int(&mut buff, ATTR_PAGES, self.page_count);
        if self.pin_count > 0 {
            append_map_int(&mut buff, ATTR_PIN_COUNT, self.pin_count);
        }
        append_map_long(&mut buff, ATTR_MAX, self.max_len);
        append_map_int(&mut buff, ATTR_MAP, self.map_id);
        append_map_long(&mut buff, ATTR_ROOT, self.layout_root_pos);
        append_map_long(&mut buff, ATTR_TIME, self.time);
        append_map_long(&mut buff, ATTR_VERSION, self.version);
        if self.next != 0 {
            append_map_long(&mut buff, ATTR_NEXT, self.next);
        }
        if self.toc_pos > 0 {
            append_map_int(&mut buff, ATTR_TOC, self.toc_pos);
        }
        buff.into_bytes()
    }

    /// `Chunk.getFooterBytes()`: `chunk,len,version,fletcher`, padded to 127 bytes and a newline.
    pub fn footer_bytes(&self) -> Vec<u8> {
        let mut buff = String::with_capacity(FOOTER_LENGTH);
        append_map_int(&mut buff, ATTR_CHUNK, self.id);
        append_map_int(&mut buff, ATTR_LEN, self.len);
        append_map_long(&mut buff, ATTR_VERSION, self.version);
        let checksum = get_fletcher32(buff.as_bytes(), 0, buff.len());
        append_map_int(&mut buff, ATTR_FLETCHER, checksum);
        while buff.len() < FOOTER_LENGTH - 1 {
            buff.push(' ');
        }
        buff.push('\n');
        buff.into_bytes()
    }

    pub fn is_allocated(&self) -> bool {
        self.block != 0
    }

    pub fn is_live(&self) -> bool {
        self.page_count_live > 0
    }

    /// `Chunk.readToC`: the table of content longs from the chunk image.
    pub fn parse_toc(&self, bytes: &[u8]) -> Result<Vec<i64>> {
        let mut r = ByteReader::new(bytes);
        (0..self.page_count).map(|_| r.get_long()).collect()
    }

    /// `Chunk.accountForWrittenPage`.
    pub fn account_for_written_page(&mut self, page_length_on_disk: i32, single_writer: bool) {
        self.max_len += page_length_on_disk as i64;
        self.page_count += 1;
        self.max_len_live += page_length_on_disk as i64;
        self.page_count_live += 1;
        if single_writer {
            self.pin_count += 1;
        }
    }

    /// `Chunk.accountForRemovedPage`; returns true when no page of the chunk is live any more.
    pub fn account_for_removed_page(
        &mut self,
        page_no: i32,
        page_length: i32,
        pinned: bool,
        now: i64,
        version: i64,
    ) -> bool {
        // legacy chunks do not have a table of content, therefore pageNo is not valid, skip
        if self.toc_pos > 0 {
            self.occupancy.set(page_no as usize);
        }
        self.max_len_live -= page_length as i64;
        self.page_count_live -= 1;
        if pinned {
            self.pin_count -= 1;
        }
        if self.unused_at_version < version {
            self.unused_at_version = version;
        }
        if !self.is_live() {
            self.unused = now;
            return true;
        }
        false
    }
}
