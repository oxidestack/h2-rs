//! `org.h2.compress.CompressLZF`, byte for byte. The hash table survives between calls, as in H2, so a
//! compressor instance produces the same output as H2's instance fed the same sequence of inputs.

use super::Compressor;
use crate::mv_error;
use crate::mvstore::error::{ERROR_FILE_CORRUPT, Result};

const HASH_SIZE: usize = 1 << 14;
const MAX_LITERAL: i32 = 1 << 5;
const MAX_OFF: i32 = 1 << 13;
const MAX_REF: i32 = (1 << 8) + (1 << 3);

#[derive(Default)]
pub struct CompressLZF {
    cached_hash_table: Option<Vec<i32>>,
}

impl CompressLZF {
    pub fn new() -> Self {
        Self::default()
    }
}

#[inline]
fn first(input: &[u8], in_pos: usize) -> i32 {
    ((input[in_pos] as i8 as i32) << 8) | input[in_pos + 1] as i32
}

#[inline]
fn next(v: i32, input: &[u8], in_pos: usize) -> i32 {
    (v << 8) | input[in_pos + 2] as i32
}

#[inline]
fn hash(h: i32) -> usize {
    ((h.wrapping_mul(2777) >> 9) & (HASH_SIZE as i32 - 1)) as usize
}

impl Compressor for CompressLZF {
    fn compress(&mut self, input: &[u8], out: &mut [u8], out_pos: usize) -> usize {
        // positions are kept as i32 like the Java code (input offset 0)
        let offset: i32 = 0;
        let in_len = input.len() as i32;
        let hash_tab = self.cached_hash_table.get_or_insert_with(|| vec![0; HASH_SIZE]);
        let mut in_pos: i32 = 0;
        let mut out_pos = out_pos as i32;
        let mut literals: i32 = 0;
        out_pos += 1;
        let mut future = first(input, 0);
        while in_pos < in_len - 4 {
            let p2 = input[(in_pos + 2) as usize] as i8;
            future = (future << 8).wrapping_add(p2 as u8 as i32);
            let mut off = hash(future) as i32;
            let r = hash_tab[off as usize];
            hash_tab[off as usize] = in_pos;
            let matched = r < in_pos
                && r > offset
                && {
                    off = in_pos - r - 1;
                    off < MAX_OFF
                }
                && input[(r + 2) as usize] as i8 == p2
                && input[(r + 1) as usize] as i8 == (future >> 8) as i8
                && input[r as usize] as i8 == (future >> 16) as i8;
            if matched {
                let mut max_len = in_len - in_pos - 2;
                if max_len > MAX_REF {
                    max_len = MAX_REF;
                }
                if literals == 0 {
                    out_pos -= 1;
                } else {
                    out[(out_pos - literals - 1) as usize] = (literals - 1) as u8;
                    literals = 0;
                }
                let mut len = 3;
                while len < max_len && input[(r + len) as usize] == input[(in_pos + len) as usize] {
                    len += 1;
                }
                len -= 2;
                if len < 7 {
                    out[out_pos as usize] = ((off >> 8) + (len << 5)) as u8;
                    out_pos += 1;
                } else {
                    out[out_pos as usize] = ((off >> 8) + (7 << 5)) as u8;
                    out_pos += 1;
                    out[out_pos as usize] = (len - 7) as u8;
                    out_pos += 1;
                }
                out[out_pos as usize] = off as u8;
                out_pos += 1;
                out_pos += 1;
                in_pos += len;
                future = first(input, in_pos as usize);
                future = next(future, input, in_pos as usize);
                hash_tab[hash(future)] = in_pos;
                in_pos += 1;
                future = next(future, input, in_pos as usize);
                hash_tab[hash(future)] = in_pos;
                in_pos += 1;
            } else {
                out[out_pos as usize] = input[in_pos as usize];
                out_pos += 1;
                in_pos += 1;
                literals += 1;
                if literals == MAX_LITERAL {
                    out[(out_pos - literals - 1) as usize] = (literals - 1) as u8;
                    literals = 0;
                    out_pos += 1;
                }
            }
        }
        while in_pos < in_len {
            out[out_pos as usize] = input[in_pos as usize];
            out_pos += 1;
            in_pos += 1;
            literals += 1;
            if literals == MAX_LITERAL {
                out[(out_pos - literals - 1) as usize] = (literals - 1) as u8;
                literals = 0;
                out_pos += 1;
            }
        }
        out[(out_pos - literals - 1) as usize] = (literals - 1) as u8;
        if literals == 0 {
            out_pos -= 1;
        }
        out_pos as usize
    }

    fn expand(&mut self, input: &[u8], out: &mut [u8]) -> Result<()> {
        let corrupt = || mv_error!(ERROR_FILE_CORRUPT, "LZF data corrupt");
        let out_len = out.len();
        let mut in_pos = 0usize;
        let mut out_pos = 0usize;
        loop {
            let mut ctrl = *input.get(in_pos).ok_or_else(corrupt)? as i32;
            in_pos += 1;
            if ctrl < MAX_LITERAL {
                // literal run of length = ctrl + 1
                let n = (ctrl + 1) as usize;
                if in_pos + n > input.len() || out_pos + n > out_len {
                    return Err(corrupt());
                }
                out[out_pos..out_pos + n].copy_from_slice(&input[in_pos..in_pos + n]);
                out_pos += n;
                in_pos += n;
            } else {
                // back reference: the highest 3 bits are the match length
                let mut len = ctrl >> 5;
                if len == 7 {
                    len += *input.get(in_pos).ok_or_else(corrupt)? as i32;
                    in_pos += 1;
                }
                len += 2;
                ctrl = -((ctrl & 0x1f) << 8) - 1;
                ctrl -= *input.get(in_pos).ok_or_else(corrupt)? as i32;
                in_pos += 1;
                let mut from = ctrl + out_pos as i32;
                if out_pos + len as usize >= out_len || from < 0 {
                    // H2: ArrayIndexOutOfBoundsException ("reduce array bounds checking"); its compressor
                    // always ends with a literal run, so a back reference never reaches the last byte.
                    return Err(corrupt());
                }
                for _ in 0..len {
                    out[out_pos] = out[from as usize];
                    out_pos += 1;
                    from += 1;
                }
            }
            if out_pos >= out_len {
                break;
            }
        }
        Ok(())
    }
}
