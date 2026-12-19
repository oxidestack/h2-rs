//! `org.h2.mvstore.FreeSpaceBitSet`: which 4 KiB blocks of the file are in use.

use super::error::{ERROR_FILE_CORRUPT, Result};
use crate::mv_error;

/// A `java.util.BitSet`: bits in 64-bit words, so that scans skip whole words.
#[derive(Clone, Debug, Default)]
struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    fn get(&self, i: usize) -> bool {
        self.words.get(i / 64).is_some_and(|w| w & (1u64 << (i % 64)) != 0)
    }

    fn set_range(&mut self, from: usize, to: usize, v: bool) {
        if from >= to {
            return;
        }
        if v && to.div_ceil(64) > self.words.len() {
            self.words.resize(to.div_ceil(64), 0);
        }
        let mut i = from;
        while i < to {
            let w = i / 64;
            if w >= self.words.len() {
                break;
            }
            let lo = i % 64;
            let hi = if to - (w * 64) >= 64 { 64 } else { to - w * 64 };
            let mask = if hi - lo == 64 { u64::MAX } else { ((1u64 << (hi - lo)) - 1) << lo };
            if v {
                self.words[w] |= mask;
            } else {
                self.words[w] &= !mask;
            }
            i = w * 64 + hi;
        }
        while self.words.last() == Some(&0) {
            self.words.pop();
        }
    }

    /// `nextClearBit(from)`.
    fn next_clear_bit(&self, from: usize) -> usize {
        let mut w = from / 64;
        if w >= self.words.len() {
            return from;
        }
        let mut word = !self.words[w] & (u64::MAX << (from % 64));
        loop {
            if word != 0 {
                return w * 64 + word.trailing_zeros() as usize;
            }
            w += 1;
            if w == self.words.len() {
                return w * 64;
            }
            word = !self.words[w];
        }
    }

    /// `nextSetBit(from)`, `None` for -1.
    fn next_set_bit(&self, from: usize) -> Option<usize> {
        let mut w = from / 64;
        if w >= self.words.len() {
            return None;
        }
        let mut word = self.words[w] & (u64::MAX << (from % 64));
        loop {
            if word != 0 {
                return Some(w * 64 + word.trailing_zeros() as usize);
            }
            w += 1;
            if w == self.words.len() {
                return None;
            }
            word = self.words[w];
        }
    }

    /// `previousClearBit(from)`, `None` for -1.
    fn previous_clear_bit(&self, from: isize) -> Option<usize> {
        let mut i = from;
        while i >= 0 {
            if !self.get(i as usize) {
                return Some(i as usize);
            }
            i -= 1;
        }
        None
    }

    /// `previousSetBit(from)`, `None` for -1.
    fn previous_set_bit(&self, from: isize) -> Option<usize> {
        let mut i = from.min(self.length() as isize - 1);
        while i >= 0 {
            if self.get(i as usize) {
                return Some(i as usize);
            }
            i -= 1;
        }
        None
    }

    /// `length()`: the index after the highest set bit.
    fn length(&self) -> usize {
        match self.words.last() {
            None => 0,
            Some(w) => (self.words.len() - 1) * 64 + 64 - w.leading_zeros() as usize,
        }
    }

    /// `cardinality()`.
    fn cardinality(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }
}

#[derive(Clone, Debug)]
pub struct FreeSpaceBitSet {
    first_free_block: usize,
    block_size: i64,
    set: BitSet,
    failure_flags: i32,
}

impl FreeSpaceBitSet {
    pub fn new(first_free_block: usize, block_size: i64) -> Self {
        let mut s = FreeSpaceBitSet { first_free_block, block_size, set: BitSet::default(), failure_flags: 0 };
        s.clear();
        s
    }

    pub fn clear(&mut self) {
        self.set.words.clear();
        self.set.set_range(0, self.first_free_block, true);
    }

    /// `isUsed(pos, length)`: whether every block of the range is in use.
    pub fn is_used(&self, pos: i64, length: i64) -> bool {
        let start = (pos / self.block_size) as usize;
        let blocks = self.block_count(length);
        (start..start + blocks).all(|i| self.set.get(i))
    }

    /// `isFree(pos, length)`: whether every block of the range is free.
    pub fn is_free(&self, pos: i64, length: i64) -> bool {
        let start = (pos / self.block_size) as usize;
        let blocks = self.block_count(length);
        (start..start + blocks).all(|i| !self.set.get(i))
    }

    fn set_range(&mut self, from: usize, to: usize, v: bool) {
        self.set.set_range(from, to, v);
    }

    fn next_clear_bit(&self, from: usize) -> usize {
        self.set.next_clear_bit(from)
    }

    fn next_set_bit(&self, from: usize) -> Option<usize> {
        self.set.next_set_bit(from)
    }

    fn block_count(&self, length: i64) -> usize {
        ((length + self.block_size - 1) / self.block_size) as usize
    }

    /// `allocate(length, reservedLow, reservedHigh)`: the byte position of `length` bytes, first fit.
    pub fn allocate(&mut self, length: i64, reserved_low: i64, reserved_high: i64) -> i64 {
        let blocks = self.block_count(length);
        self.allocate_blocks(blocks, reserved_low, reserved_high, true) as i64 * self.block_size
    }

    /// `predictAllocation(blocks, reservedLow, reservedHigh)`: the block a later allocation would get.
    pub fn predict_allocation(&mut self, blocks: usize, reserved_low: i64, reserved_high: i64) -> i64 {
        self.allocate_blocks(blocks, reserved_low, reserved_high, false) as i64
    }

    fn allocate_blocks(&mut self, blocks: usize, reserved_low: i64, reserved_high: i64, allocate: bool) -> usize {
        let mut free_blocks_total = 0usize;
        let mut i = 0usize;
        loop {
            let start = self.next_clear_bit(i);
            let end = self.next_set_bit(start + 1);
            let free_blocks = end.map(|e| e - start).unwrap_or(usize::MAX);
            if end.is_none() || free_blocks >= blocks {
                if (reserved_high < 0 || (start as i64) < reserved_high)
                    && (start + blocks) as i64 > reserved_low
                    && reserved_high >= 0
                {
                    // overlap with the reserved area
                    free_blocks_total = free_blocks_total.saturating_add(free_blocks);
                    i = reserved_high as usize;
                    continue;
                }
                if allocate {
                    self.set_range(start, start + blocks, true);
                } else {
                    self.failure_flags <<= 1;
                    if end.is_none() && free_blocks_total > 4 * blocks {
                        self.failure_flags |= 1;
                    }
                }
                return start;
            }
            free_blocks_total += free_blocks;
            i = end.expect("checked");
        }
    }

    /// `markUsed(pos, length)`.
    pub fn mark_used(&mut self, pos: i64, length: i64) -> Result<()> {
        let start = (pos / self.block_size) as usize;
        let blocks = self.block_count(length);
        if let Some(n) = self.next_set_bit(start) {
            if n < start + blocks {
                return Err(mv_error!(
                    ERROR_FILE_CORRUPT,
                    "Double mark: {0}/{1}",
                    format!("{start:x}"),
                    format!("{blocks:x}")
                ));
            }
        }
        self.set_range(start, start + blocks, true);
        Ok(())
    }

    /// `free(pos, length)`.
    pub fn free(&mut self, pos: i64, length: i64) {
        let start = (pos / self.block_size) as usize;
        let blocks = self.block_count(length);
        self.set_range(start, start + blocks, false);
    }

    /// `getAfterLastBlock`.
    pub fn after_last_block(&self) -> i64 {
        self.set.length() as i64
    }

    /// `getLastFree`: the byte position after the last used block.
    pub fn last_free(&self) -> i64 {
        self.after_last_block() * self.block_size
    }

    /// `getFirstFree`.
    pub fn first_free(&self) -> i64 {
        self.next_clear_bit(0) as i64 * self.block_size
    }

    /// `getFillRate`.
    pub fn fill_rate(&self) -> i32 {
        let used = self.set.cardinality() - self.first_free_block;
        let total = self.after_last_block() as usize - self.first_free_block;
        if total == 0 { 0 } else { ((100 * used + total - 1) / total) as i32 }
    }

    /// `getMovePriority(block)`: how desirable it is to move the chunk starting at `block`; chunks that sit within a
    /// short span of occupied blocks surrounded by long free spans score highest.
    pub fn move_priority(&self, block: i64) -> i32 {
        let block = block as usize;
        let mut prev_end = match self.set.previous_clear_bit(block as isize) {
            Some(p) => p as i64,
            None => -1,
        };
        let mut free_size: i64;
        if prev_end < 0 {
            prev_end = self.first_free_block as i64;
            free_size = 0;
        } else {
            let psb = self.set.previous_set_bit(prev_end as isize).map(|p| p as i64).unwrap_or(-1);
            free_size = prev_end - psb;
        }
        let next_start = self.set.next_clear_bit(block);
        if let Some(next_end) = self.set.next_set_bit(next_start) {
            free_size += (next_end - next_start) as i64;
        }
        ((next_start as i64 - prev_end - 1) * 1000 / (free_size + 1)) as i32
    }

    /// `isFragmented`.
    pub fn is_fragmented(&self) -> bool {
        (self.failure_flags & 0x0F).count_ones() > 1
    }
}

/// `toString()`: the free ranges in blocks, hexadecimal, the last one open (`[2-5, 9-]`).
impl std::fmt::Display for FreeSpaceBitSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[")?;
        let mut i = 0;
        loop {
            if i > 0 {
                f.write_str(", ")?;
            }
            let start = self.next_clear_bit(i);
            write!(f, "{start:x}-")?;
            let Some(end) = self.next_set_bit(start + 1) else {
                break;
            };
            write!(f, "{:x}", end - 1)?;
            i = end + 1;
        }
        f.write_str("]")
    }
}
