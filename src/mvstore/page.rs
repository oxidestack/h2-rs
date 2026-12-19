//! `org.h2.mvstore.Page`: B-tree leaf and node pages, their on-disk format and copy-on-write edits.
//!
//! Serialized format: page length (int, including itself), check value (short), page number within the chunk
//! (var int), map id (var int), key count (var int), type (byte: 0 leaf, 1 node, +2 compressed, +4 high
//! compression), for nodes the child positions (longs) and descendant counts (var longs), for compressed pages
//! the number of bytes saved (var int), then keys and, for leaves, values.

use std::sync::Arc;

use super::data_utils::{
    ByteReader, PAGE_COMPRESSED, PAGE_COMPRESSED_HIGH, PAGE_TYPE_LEAF, PAGE_TYPE_NODE, WriteBuffer, get_check_value,
    get_page_chunk_id, get_page_offset, get_page_type, get_var_int_len,
};
use super::error::{ERROR_FILE_CORRUPT, Result};
use super::types::{DataType, Datum};
use crate::compress::Compressor;
use crate::mv_error;

/// A reference from a node to a child: the saved position (0 while unsaved), the number of entries below, and
/// the child itself once loaded or modified.
#[derive(Clone, Debug)]
pub struct ChildRef {
    pub pos: i64,
    pub count: i64,
    pub page: Option<Arc<Page>>,
}

#[derive(Clone, Debug)]
pub enum PageKind {
    Leaf { values: Vec<Datum> },
    Node { children: Vec<ChildRef>, total_count: i64 },
}

#[derive(Clone, Debug)]
pub struct Page {
    pub map_id: i32,
    /// Saved position, or 0 while the page is unsaved.
    pub pos: i64,
    /// Sequential number within the containing chunk, -1 while unsaved.
    pub page_no: i32,
    /// Bytes this page occupies on disk (`diskSpaceUsed`).
    pub disk_space_used: i32,
    pub keys: Vec<Datum>,
    pub kind: PageKind,
}

/// The compressors a page may need, owned by the store (`MVStore.getCompressorFast/High`).
pub struct Compressors {
    pub fast: crate::compress::CompressLZF,
    pub high: crate::compress::CompressDeflate,
}

impl Page {
    pub fn empty_leaf(map_id: i32) -> Page {
        Page {
            map_id,
            pos: 0,
            page_no: -1,
            disk_space_used: 0,
            keys: Vec::new(),
            kind: PageKind::Leaf { values: Vec::new() },
        }
    }

    pub fn is_leaf(&self) -> bool {
        matches!(self.kind, PageKind::Leaf { .. })
    }

    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    pub fn is_saved(&self) -> bool {
        super::data_utils::is_page_saved(self.pos)
    }

    /// `getTotalCount`.
    pub fn total_count(&self) -> i64 {
        match &self.kind {
            PageKind::Leaf { .. } => self.keys.len() as i64,
            PageKind::Node { total_count, .. } => *total_count,
        }
    }

    /// `Page.read(buff, pos, map)`.
    pub fn read(
        bytes: &[u8],
        pos: i64,
        map_id: i32,
        key_type: &DataType,
        value_type: &DataType,
        compressors: &mut Compressors,
    ) -> Result<Page> {
        let leaf = get_page_type(pos) == PAGE_TYPE_LEAF;
        let chunk_id = get_page_chunk_id(pos);
        let offset = get_page_offset(pos);
        let mut buff = ByteReader::new(bytes);
        let page_length = buff.get_int()?;
        let remaining = buff.remaining() as i32 + 4;
        if page_length > remaining || page_length < 4 {
            return Err(mv_error!(
                ERROR_FILE_CORRUPT,
                "File corrupted in chunk {0}, expected page length 4..{1}, got {2}",
                chunk_id,
                remaining,
                page_length
            ));
        }
        let check = buff.get_short()?;
        let check_test = get_check_value(chunk_id) ^ get_check_value(offset) ^ get_check_value(page_length);
        if check != check_test {
            return Err(mv_error!(
                ERROR_FILE_CORRUPT,
                "File corrupted in chunk {0}, expected check value {1}, got {2}",
                chunk_id,
                check_test,
                check
            ));
        }
        let page_no = buff.read_var_int()?;
        if page_no < 0 {
            return Err(mv_error!(
                ERROR_FILE_CORRUPT,
                "File corrupted in chunk {0}, got negative page No {1}",
                chunk_id,
                page_no
            ));
        }
        let read_map_id = buff.read_var_int()?;
        if read_map_id != map_id {
            return Err(mv_error!(
                ERROR_FILE_CORRUPT,
                "File corrupted in chunk {0}, expected map id {1}, got {2}",
                chunk_id,
                map_id,
                read_map_id
            ));
        }
        let key_count = buff.read_var_int()?.max(0) as usize;
        let page_type = buff.get()? as i32;
        if leaf != ((page_type & 1) == PAGE_TYPE_LEAF) {
            return Err(mv_error!(
                ERROR_FILE_CORRUPT,
                "File corrupted in chunk {0}, expected node type {1}, got {2}",
                chunk_id,
                if leaf { "0" } else { "1" },
                page_type
            ));
        }
        buff.limit(page_length as usize);
        let mut node = None;
        if !leaf {
            let mut positions = Vec::with_capacity(key_count + 1);
            for _ in 0..=key_count {
                positions.push(buff.get_long()?);
            }
            let mut children = Vec::with_capacity(key_count + 1);
            let mut total = 0i64;
            for p in positions {
                let s = buff.read_var_long()?;
                total += s;
                children.push(ChildRef { pos: p, count: if p == 0 { 0 } else { s }, page: None });
            }
            node = Some((children, total));
        }
        let expanded;
        let mut content = buff.clone();
        if (page_type & PAGE_COMPRESSED) != 0 {
            let len_add = buff.read_var_int()?;
            let comp = buff.rest();
            let l = comp.len() + len_add.max(0) as usize;
            let mut out = vec![0u8; l];
            if (page_type & PAGE_COMPRESSED_HIGH) == PAGE_COMPRESSED_HIGH {
                compressors.high.expand(comp, &mut out)?;
            } else {
                compressors.fast.expand(comp, &mut out)?;
            }
            expanded = out;
            content = ByteReader::new(&expanded);
        }
        let keys = key_type.read_storage(&mut content, key_count)?;
        let kind = match node {
            Some((children, total_count)) => PageKind::Node { children, total_count },
            None => PageKind::Leaf { values: value_type.read_storage(&mut content, key_count)? },
        };
        Ok(Page { map_id, pos, page_no, disk_space_used: page_length, keys, kind })
    }

    /// `Page.write`: serializes this page (children positions as they are now) at the buffer's position.
    /// Returns (start offset, page length, type, children offset).
    pub fn write(
        &self,
        buff: &mut WriteBuffer,
        page_no: i32,
        key_type: &DataType,
        value_type: &DataType,
        compression_level: i32,
        compressors: &mut Compressors,
    ) -> Result<(usize, i32, i32, usize)> {
        let start = buff.position();
        buff.put_int(0).put_short(0).put_var_int(page_no).put_var_int(self.map_id).put_var_int(self.keys.len() as i32);
        let type_pos = buff.position();
        let page_type = if self.is_leaf() { PAGE_TYPE_LEAF } else { PAGE_TYPE_NODE };
        buff.put(page_type as u8);
        let children_pos = buff.position();
        self.write_children(buff, true);
        let compress_start = buff.position();
        key_type.write_storage(buff, &self.keys)?;
        if let PageKind::Leaf { values } = &self.kind {
            value_type.write_storage(buff, values)?;
        }
        let exp_len = buff.position() - compress_start;
        if exp_len > 16 && compression_level > 0 {
            let exp = buff.as_slice()[compress_start..compress_start + exp_len].to_vec();
            let mut comp = vec![0u8; exp_len * 2];
            let (comp_len, compress_type) = if compression_level == 1 {
                (compressors.fast.compress(&exp, &mut comp, 0), PAGE_COMPRESSED)
            } else {
                (compressors.high.compress(&exp, &mut comp, 0), PAGE_COMPRESSED_HIGH)
            };
            let plus = get_var_int_len(exp_len as i32 - comp_len as i32);
            if comp_len + plus < exp_len {
                buff.set_position(type_pos).put((page_type | compress_type) as u8);
                buff.set_position(compress_start).put_var_int((exp_len - comp_len) as i32).put_bytes(&comp[..comp_len]);
                buff.truncate_to_position();
            }
        }
        let page_length = (buff.position() - start) as i32;
        Ok((start, page_length, page_type, children_pos))
    }

    /// `NonLeaf.writeChildren`.
    pub fn write_children(&self, buff: &mut WriteBuffer, with_counts: bool) {
        if let PageKind::Node { children, .. } = &self.kind {
            for c in children {
                buff.put_long(c.pos);
            }
            if with_counts {
                for c in children {
                    buff.put_var_long(c.count);
                }
            }
        }
    }
}
