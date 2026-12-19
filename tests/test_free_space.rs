//! Port of `org.h2.test.store.TestFreeSpace` (H2 2.3.230): `FreeSpaceBitSet`, which decides where chunks go in the
//! file, against the test's own reference implementations `FreeSpaceList` and `FreeSpaceTree`
//! (`org.h2.test.store.FreeSpaceList` / `FreeSpaceTree`, ported below). `testPerformance` and `testMemoryUsage` run
//! only from `main`, never from `test()`.

mod common;

use std::collections::BTreeMap;

use common::JavaRandom;
use h2database::mvstore::free_space::FreeSpaceBitSet;

/// `MathUtils.roundUpInt(length, blockSize) / blockSize`, with the helpers' "Free space invalid length" check.
fn block_count(length: i32, block_size: i32) -> i32 {
    assert!(length > 0, "Free space invalid length");
    ((length + block_size - 1) & -block_size) / block_size
}

/// `BlockRange.toString()` of both helpers: the last range (up to `Integer.MAX_VALUE`) is open.
fn range_string(start: i32, length: i32) -> String {
    if start + length == i32::MAX { format!("{start:x}-") } else { format!("{start:x}-{:x}", start + length - 1) }
}

/// `org.h2.test.store.FreeSpaceList`: free ranges in a list ordered by start.
struct FreeSpaceList {
    first_free_block: i32,
    block_size: i32,
    /// `(start, length)` in blocks.
    list: Vec<(i32, i32)>,
}

impl FreeSpaceList {
    fn new(first_free_block: i32, block_size: i32) -> Self {
        assert_eq!(1, block_size.count_ones(), "Block size is not a power of 2");
        let mut f = FreeSpaceList { first_free_block, block_size, list: Vec::new() };
        f.clear();
        f
    }

    fn clear(&mut self) {
        self.list.clear();
        self.list.push((self.first_free_block, i32::MAX - self.first_free_block));
    }

    fn allocate(&mut self, length: i32) -> i64 {
        let required = block_count(length, self.block_size);
        let found = self.list.iter().find(|pr| pr.1 >= required).copied();
        let (start, _) = found.expect("Could not find a free page to allocate");
        self.mark_used(start as i64 * self.block_size as i64, length);
        start as i64 * self.block_size as i64
    }

    fn mark_used(&mut self, pos: i64, length: i32) {
        let start = (pos / self.block_size as i64) as i32;
        let required = block_count(length, self.block_size);
        let i = self
            .list
            .iter()
            .position(|pr| start >= pr.0 && start < pr.0 + pr.1)
            .expect("Cannot find spot to mark as used in free list");
        let found = &mut self.list[i];
        assert!(start + required <= found.0 + found.1, "Runs over edge of free space");
        if found.0 == start {
            // if the used space is at the beginning of a free-space-range
            found.0 += required;
            found.1 -= required;
            if found.1 == 0 {
                // if the free-space-range is now empty, remove it
                self.list.remove(i);
            }
        } else if found.0 + found.1 == start + required {
            // if the used space is at the end of a free-space-range
            found.1 -= required;
        } else {
            // it's in the middle, so split the existing entry
            let length1 = start - found.0;
            let start2 = start + required;
            let length2 = found.0 + found.1 - start - required;
            found.1 = length1;
            self.list.insert(i + 1, (start2, length2));
        }
    }

    fn free(&mut self, pos: i64, length: i32) {
        let start = (pos / self.block_size as i64) as i32;
        let required = block_count(length, self.block_size);
        let i = self.list.iter().position(|pr| pr.0 > start).expect("Cannot find spot to mark as unused in free list");
        if start + required == self.list[i].0 {
            // if the used space is adjacent to the beginning of a free-space-range
            self.list[i].0 = start;
            self.list[i].1 += required;
            // compact: merge the previous entry into this one if they are now adjacent
            if i > 0 {
                let previous = self.list[i - 1];
                if previous.0 + previous.1 == self.list[i].0 {
                    self.list[i - 1].1 += self.list[i].1;
                    self.list.remove(i);
                }
            }
            return;
        }
        if i > 0 {
            // if the used space is adjacent to the end of a free-space-range
            let previous = &mut self.list[i - 1];
            if previous.0 + previous.1 == start {
                previous.1 += required;
                return;
            }
        }
        // it is between 2 entries, so add a new one
        self.list.insert(i, (start, required));
    }
}

impl std::fmt::Display for FreeSpaceList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<String> = self.list.iter().map(|&(s, l)| range_string(s, l)).collect();
        write!(f, "[{}]", parts.join(", "))
    }
}

/// `org.h2.test.store.FreeSpaceTree`: free ranges in a `TreeSet` ordered by start (start → blocks here).
struct FreeSpaceTree {
    first_free_block: i32,
    block_size: i32,
    free_space: BTreeMap<i32, i32>,
}

impl FreeSpaceTree {
    fn new(first_free_block: i32, block_size: i32) -> Self {
        assert_eq!(1, block_size.count_ones(), "Block size is not a power of 2");
        let mut f = FreeSpaceTree { first_free_block, block_size, free_space: BTreeMap::new() };
        f.clear();
        f
    }

    fn clear(&mut self) {
        self.free_space.clear();
        self.free_space.insert(self.first_free_block, i32::MAX - self.first_free_block);
    }

    fn allocate(&mut self, length: i32) -> i64 {
        let blocks = block_count(length, self.block_size);
        let (&start, &x_blocks) = self.free_space.iter().find(|(_, b)| **b >= blocks).expect("no free range");
        let pos = start as i64 * self.block_size as i64;
        self.free_space.remove(&start);
        if x_blocks != blocks {
            self.free_space.insert(start + blocks, x_blocks - blocks);
        }
        pos
    }

    fn mark_used(&mut self, pos: i64, length: i32) {
        let start = (pos / self.block_size as i64) as i32;
        let blocks = block_count(length, self.block_size);
        // floor(x)
        let (&prev_start, &prev_blocks) =
            self.free_space.range(..=start).next_back().expect("Free space already marked");
        if prev_start == start {
            self.free_space.remove(&prev_start);
            if prev_blocks != blocks {
                // cut the front
                self.free_space.insert(prev_start + blocks, prev_blocks - blocks);
            }
            // else: match
        } else if prev_start + prev_blocks == start + blocks {
            // cut the end
            self.free_space.insert(prev_start, prev_blocks - blocks);
        } else {
            // insert an entry
            let x_start = start + blocks;
            self.free_space.insert(x_start, prev_start + prev_blocks - x_start);
            self.free_space.insert(prev_start, start - prev_start);
        }
    }

    #[allow(dead_code)] // part of the helper; TestFreeSpace never frees on the tree
    fn free(&mut self, pos: i64, length: i32) {
        let start = (pos / self.block_size as i64) as i32;
        let blocks = block_count(length, self.block_size);
        // ceiling(x)
        let (&next_start, &next_blocks) =
            self.free_space.range(start..).next().expect("Free space sentinel is missing");
        // lower(x)
        if let Some((&prev_start, &prev_blocks)) = self.free_space.range(..start).next_back() {
            if prev_start + prev_blocks == start {
                // extend the previous entry
                let mut b = prev_blocks + blocks;
                if prev_start + b == next_start {
                    // merge with the next entry
                    b += next_blocks;
                    self.free_space.remove(&next_start);
                }
                self.free_space.insert(prev_start, b);
                return;
            }
        }
        if start + blocks == next_start {
            // extend the next entry
            self.free_space.remove(&next_start);
            self.free_space.insert(next_start - blocks, next_blocks + blocks);
            return;
        }
        self.free_space.insert(start, blocks);
    }
}

impl std::fmt::Display for FreeSpaceTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<String> = self.free_space.iter().map(|(&s, &b)| range_string(s, b)).collect();
        write!(f, "[{}]", parts.join(", "))
    }
}

#[test]
fn test_simple() {
    let mut f1 = FreeSpaceBitSet::new(2, 1024);
    let mut f2 = FreeSpaceList::new(2, 1024);
    let mut f3 = FreeSpaceTree::new(2, 1024);
    assert_eq!(f1.to_string(), f2.to_string());
    assert_eq!(f1.to_string(), f3.to_string());
    assert_eq!(2 * 1024, f1.allocate(10240, 0, 0));
    assert_eq!(2 * 1024, f2.allocate(10240));
    assert_eq!(2 * 1024, f3.allocate(10240));
    assert_eq!(f1.to_string(), f2.to_string());
    assert_eq!(f1.to_string(), f3.to_string());
    f1.mark_used(20480, 1024).unwrap();
    f2.mark_used(20480, 1024);
    f3.mark_used(20480, 1024);
    assert_eq!(f1.to_string(), f2.to_string());
    assert_eq!(f1.to_string(), f3.to_string());
}

#[test]
fn test_randomized() {
    let mut f1 = FreeSpaceBitSet::new(2, 8);
    let mut f2 = FreeSpaceList::new(2, 8);
    let mut r = JavaRandom::new(1);
    for i in 0..100000 {
        let pos = r.next_int(1024) as i64;
        let length = 1 + r.next_int(8 * 128);
        match r.next_int(3) {
            0 => {
                let a = f1.allocate(length as i64, 0, 0);
                let b = f2.allocate(length);
                assert_eq!(a, b, "op {i}: allocate({length})");
            }
            1 => {
                if f1.is_used(pos, length as i64) {
                    f1.free(pos, length as i64);
                    f2.free(pos, length);
                }
            }
            2 => {
                if f1.is_free(pos, length as i64) {
                    f1.mark_used(pos, length as i64).unwrap();
                    f2.mark_used(pos, length);
                }
            }
            _ => unreachable!(),
        }
        assert_eq!(f1.to_string(), f2.to_string(), "op {i}");
    }
}
