//! Compaction, as `FileStore` and `RandomAccessStore` do it: rewriting the live pages of chunks that are mostly
//! dead (`MVStore.compact`, `FileStore.rewriteChunks`, `MVMap.rewritePage`), and moving chunks towards the start of
//! the file so that it can shrink (`MVStore.compactFile`, `RandomAccessStore.compactMoveChunks`).
//!
//! H2 runs the same work from its background writer (`doHousekeeping`, in `background.rs`, run by a
//! [`SharedMvStore`](crate::mvstore::shared::SharedMvStore)'s thread); a plain store compacts only when asked, here
//! and on `close_compacting`.

use std::time::{Duration, Instant};

use super::*;
use crate::mvstore::data_utils::{compose_page_pos_from_toc, get_page_map_id};

/// `FileStore.compactStore(maxCompactTime)`'s `maxWriteSize`.
const COMPACT_MAX_WRITE_SIZE: i64 = 16 * 1024 * 1024;

impl MvStore {
    /// The key and value types of a map this store has open.
    pub fn open_map_types(&self, map_id: i32) -> Option<(DataType, DataType)> {
        self.maps.get(&map_id).map(|m| (m.key_type.clone(), m.value_type.clone()))
    }

    /// `MVStoreTool.compact(source, target)`: copies the meta entries (not the map registrations) and every map of
    /// this store, page for page (`MVMap.copyFrom`), into the empty `target`, which then commits once. The target's
    /// maps take new ids after this store's last one, in the order of the map names, as H2's do; each keeps this
    /// store's map configuration. `types` gives the key and value types of every map by name. H2 also commits
    /// whenever the unsaved memory passes the auto-commit buffer (the file then holds several chunks); this copy
    /// writes one chunk.
    pub fn copy_compacted_into(
        &self,
        target: &mut MvStore,
        types: &std::collections::HashMap<String, (DataType, DataType)>,
    ) -> Result<()> {
        target.check_open()?;
        target.current_version = self.current_version;
        target.last_map_id = target.last_map_id.max(self.last_map_id);
        for (key, value) in self.meta_map()? {
            if !key.starts_with(META_MAP) && !key.starts_with(META_NAME) {
                target.meta_put(&key, &value)?;
            }
        }
        for name in self.map_names()? {
            let Some(id) = self.map_id(&name)? else { continue };
            let (key_type, value_type) = types
                .get(&name)
                .cloned()
                .ok_or_else(|| mv_error!(ERROR_INTERNAL, "The types of map {0} are unknown", name))?;
            let source = MapDef { id, key_type: key_type.clone(), value_type: value_type.clone() };
            let source_root = match self.maps.get(&id) {
                Some(m) => m.root.clone(),
                None => {
                    let pos = self.root_pos(id)?;
                    if pos == 0 { Arc::new(Page::empty_leaf(id)) } else { self.read_page(&source, pos)? }
                }
            };
            let target_id = target.open_map(&name, key_type, value_type)?.0;
            let root = self.copy_tree(&source, &source_root, target_id)?;
            let state = target.maps.get_mut(&target_id).expect("just opened");
            state.root = root;
            state.changed = true;
            if let Some(config) = self.meta_get(&format!("{META_MAP}{}", jstring::to_hex_string(id)))? {
                target.meta_put(&format!("{META_MAP}{}", jstring::to_hex_string(target_id)), &config)?;
            }
        }
        // ends the "incomplete pages" mode of the copy: every page is saved
        target.commit()?;
        Ok(())
    }

    /// `MVMap.copy(source, parent, index)`: the page and everything below it as unsaved pages of the target map.
    fn copy_tree(&self, def: &MapDef, page: &Arc<Page>, target_id: i32) -> Result<Arc<Page>> {
        let kind = match &page.kind {
            PageKind::Leaf { values } => PageKind::Leaf { values: values.clone() },
            PageKind::Node { children, total_count } => {
                let mut out = Vec::with_capacity(children.len());
                for (i, c) in children.iter().enumerate() {
                    if c.pos == 0 && c.page.is_none() {
                        // position 0 means no child
                        out.push(ChildRef { pos: 0, count: c.count, page: None });
                    } else {
                        let child = self.child_page(def, page, i)?;
                        out.push(ChildRef { pos: 0, count: c.count, page: Some(self.copy_tree(def, &child, target_id)?) });
                    }
                }
                PageKind::Node { children: out, total_count: *total_count }
            }
        };
        Ok(Arc::new(Page { map_id: target_id, pos: 0, page_no: -1, disk_space_used: 0, keys: page.keys.clone(), kind }))
    }

    /// `FileStore.size()`: the length of the file in bytes.
    pub fn file_size(&self) -> i64 {
        self.size()
    }

    /// `FileStore.backup(out)` without the zip container: the file's content as it is at this moment, copied with
    /// space reuse switched off (as `SingleFileStore.backup` does), which is a store H2 opens as it opens the
    /// original. The caller holds the store (`&self`), so no commit runs while the file is read, which H2's
    /// writers do not wait for. An in-memory store has no file: `ERROR_WRITING_FAILED`.
    pub fn backup(&mut self) -> Result<Vec<u8>> {
        if !self.file.is_file() {
            return Err(mv_error!(ERROR_WRITING_FAILED, "The store has no file to back up"));
        }
        let before = self.reuse_space;
        self.reuse_space = false;
        let size = self.size();
        let r = self.read_fully(0, size as usize);
        self.reuse_space = before;
        r
    }

    /// `RandomAccessStore.setReuseSpace`: with `false` every new chunk goes to the end of the file.
    pub fn set_reuse_space(&mut self, reuse_space: bool) {
        self.reuse_space = reuse_space;
    }

    /// `RandomAccessStore.isSpaceReused`.
    pub fn is_space_reused(&self) -> bool {
        self.reuse_space
    }

    /// `MVStore.getFillRate`: the percentage of the file's blocks in use (before its last block).
    pub fn get_fill_rate(&self) -> i32 {
        self.free_space.fill_rate()
    }

    /// `FileStore.hasPersistentData`.
    fn has_persistent_data(&self) -> bool {
        self.last_chunk.is_some()
    }

    /// `FileStore.isSeasonedChunk`.
    fn is_seasoned_chunk(&self, chunk: &Chunk, time: i64) -> bool {
        let retention = self.config.retention_time;
        retention < 0 || chunk.time + retention <= time
    }

    /// `FileStore.isRewritable` (`Chunk.isRewritable` and seasoned): live, not fully occupied, not pinned.
    fn is_rewritable(&self, chunk: &Chunk, time: i64) -> bool {
        chunk.is_allocated()
            && chunk.is_live()
            && chunk.page_count_live < chunk.page_count
            && chunk.pin_count == 0
            && self.is_seasoned_chunk(chunk, time)
    }

    /// `FileStore.getChunksFillRate`: how much of the chunk data is live; young chunks count as live.
    pub fn get_chunks_fill_rate(&mut self) -> i32 {
        self.chunks_fill_rate(true)
    }

    pub(super) fn chunks_fill_rate(&mut self, all: bool) -> i32 {
        let mut max_length_sum = 1i64;
        let mut max_length_live_sum = 1i64;
        let time = self.time_since_creation();
        for c in self.chunks.borrow().values() {
            if all || self.is_rewritable(c, time) {
                max_length_sum += c.max_len;
                max_length_live_sum += c.max_len_live;
            }
        }
        (100 * max_length_live_sum / max_length_sum) as i32
    }

    /// `FileStore.findOldChunks`: the chunks whose rewrite is most desirable, up to `write_limit` bytes of live data.
    fn find_old_chunks(&mut self, write_limit: i64, target_fill_rate: i32) -> Option<Vec<i32>> {
        let time = self.time_since_creation();
        let latest_version = self.last_chunk_version() + 1;
        // RandomAccessStore.getRewriteCandidates: none when the space is not reused
        if !self.reuse_space {
            return None;
        }
        let mut candidates: Vec<Chunk> = self.chunks.borrow().values().cloned().collect();
        candidates.sort_by_key(|c| c.id);
        // (collectPriority, maxLenLive, id); H2's queue polls the entry with the highest priority first (ties:
        // the most live data), so what remains are the most desirable chunks
        let mut queue: Vec<(i32, i64, i32)> = Vec::new();
        let mut total_size = 0i64;
        for chunk in candidates {
            let fill_rate = chunk.fill_rate();
            if self.is_rewritable(&chunk, time) && fill_rate <= target_fill_rate {
                let age = (latest_version - chunk.version).max(1);
                let priority = (fill_rate as i64 * 1000 / age) as i32;
                total_size += chunk.max_len_live;
                queue.push((priority, chunk.max_len_live, chunk.id));
                while total_size > write_limit {
                    let mut head = 0;
                    for i in 1..queue.len() {
                        if (queue[i].0, queue[i].1) > (queue[head].0, queue[head].1) {
                            head = i;
                        }
                    }
                    let removed = queue.remove(head);
                    total_size -= removed.1;
                    if queue.is_empty() {
                        break;
                    }
                }
            }
        }
        if queue.is_empty() { None } else { Some(queue.into_iter().map(|e| e.2).collect()) }
    }

    /// `MVStore.compact(targetFillRate, write)`: rewrites the live pages of partially dead chunks when the chunks'
    /// fill rate is below `target_fill_rate`. Returns whether any page was rewritten. The rewritten pages are
    /// unsaved changes: they, and the dead chunks left behind, are written by the next commit (or by
    /// `compact_move_chunks`). Only the pages of open maps move.
    pub fn compact(&mut self, target_fill_rate: i32, write: i32) -> Result<bool> {
        self.check_open()?;
        if self.has_persistent_data() && target_fill_rate > 0 && self.get_chunks_fill_rate() < target_fill_rate {
            return self.rewrite_chunks(write as i64, 100);
        }
        Ok(false)
    }

    /// `FileStore.rewriteChunks(writeLimit, targetFillRate)`.
    pub(super) fn rewrite_chunks(&mut self, write_limit: i64, target_fill_rate: i32) -> Result<bool> {
        let (time, version) = (self.time_since_creation(), self.current_version);
        self.accept_chunk_occupancy_changes(time, version)?;
        match self.find_old_chunks(write_limit, target_fill_rate) {
            Some(mut ids) => {
                ids.sort();
                ids.dedup();
                Ok(!ids.is_empty() && self.compact_rewrite(&ids)? > 0)
            }
            None => Ok(false),
        }
    }

    /// `FileStore.compactRewrite`: leaf pages first, then (after the leaves' removal was accounted) inner pages.
    fn compact_rewrite(&mut self, ids: &[i32]) -> Result<i32> {
        let (time, version) = (self.time_since_creation(), self.current_version);
        self.accept_chunk_occupancy_changes(time, version)?;
        let mut rewritten = self.rewrite_chunk_pages(ids, false)?;
        let (time, version) = (self.time_since_creation(), self.current_version);
        self.accept_chunk_occupancy_changes(time, version)?;
        rewritten += self.rewrite_chunk_pages(ids, true)?;
        Ok(rewritten)
    }

    fn rewrite_chunk_pages(&mut self, ids: &[i32], second_pass: bool) -> Result<i32> {
        let mut rewritten = 0;
        for &chunk_id in ids {
            // a chunk can be dropped after the set of chunks to rewrite was determined
            let Some(chunk) = self.chunks.borrow().get(&chunk_id).cloned() else { continue };
            let Some(toc) = self.get_toc(&chunk)? else { continue };
            let mut page_no = 0;
            loop {
                page_no = chunk.occupancy.next_clear_bit(page_no);
                if page_no >= chunk.page_count as usize {
                    break;
                }
                let toc_element = toc[page_no];
                let map_id = get_page_map_id(toc_element);
                let open = map_id == 0 || map_id == self.meta.id || self.maps.contains_key(&map_id);
                if open && (second_pass || is_leaf_position(toc_element)) {
                    let page_pos = compose_page_pos_from_toc(chunk_id, toc_element);
                    let r = self.rewrite_page(map_id, page_pos)?;
                    if r {
                        rewritten += 1;
                    }
                }
                page_no += 1;
            }
        }
        Ok(rewritten)
    }

    /// `MVMap.rewritePage(pagePos)` on the map with `map_id` (layout, meta or a user map).
    fn rewrite_page(&mut self, map_id: i32, page_pos: i64) -> Result<bool> {
        self.check_writable()?;
        let is_layout = map_id == 0;
        let is_meta = map_id == self.meta.id;
        let mut state = if is_layout {
            self.layout.clone()
        } else if is_meta {
            self.meta.clone()
        } else {
            match self.maps.remove(&map_id) {
                Some(s) => s,
                None => return Ok(false),
            }
        };
        let r = self.rewrite_page_in(&mut state, page_pos);
        if is_layout {
            self.layout = state;
        } else if is_meta {
            self.meta = state;
            if let Ok(true) = r {
                self.meta_changed = true;
            }
        } else {
            self.maps.insert(map_id, state);
        }
        r
    }

    /// `MVMap.rewritePage` with `RewriteDecisionMaker`: puts the first key of the page with its own value, which
    /// copies the page and its ancestors; nothing happens unless the page is on that key's path.
    fn rewrite_page_in(&mut self, state: &mut MapState, page_pos: i64) -> Result<bool> {
        let def = MapDef { id: state.id, key_type: state.key_type.clone(), value_type: state.value_type.clone() };
        let page = self.read_page(&def, page_pos)?;
        if page.key_count() == 0 {
            return Ok(true);
        }
        let key = page.keys[0].clone();
        let (path, leaf, index) = self.find_path(&def, &state.root, &key)?;
        let on_path = if is_leaf_position(page_pos) {
            leaf.pos == page_pos
        } else {
            path.iter().any(|(node, _)| node.pos == page_pos)
        };
        if !on_path || index < 0 {
            return Ok(false);
        }
        let value = match &leaf.kind {
            PageKind::Leaf { values } => values[index as usize].clone(),
            PageKind::Node { .. } => return Ok(false),
        };
        self.put_in(state, key, value)?;
        Ok(true)
    }

    /// `MVStore.compactFile(maxCompactTime)`: rewrites chunks with a low fill rate and moves chunks next to each
    /// other, for at most about `max_compact_time` milliseconds (one round is always done).
    pub fn compact_file(&mut self, max_compact_time: i64) -> Result<()> {
        self.check_open()?;
        if self.config.read_only || !self.file.is_file() {
            return Ok(());
        }
        self.set_retention_time(0);
        self.compact_store(self.config.auto_compact_fill_rate, max_compact_time, COMPACT_MAX_WRITE_SIZE)
    }

    /// `RandomAccessStore.compactStore`.
    pub(super) fn compact_store(
        &mut self,
        threshold_fill_rate: i32,
        max_compact_time: i64,
        max_write_size: i64,
    ) -> Result<()> {
        self.set_retention_time(0);
        let stop_at = Instant::now() + Duration::from_millis(max_compact_time.max(0) as u64);
        while self.compact(threshold_fill_rate, max_write_size as i32)? {
            self.sync()?;
            self.compact_move_chunks(threshold_fill_rate, max_write_size)?;
            if Instant::now() > stop_at {
                break;
            }
        }
        Ok(())
    }

    /// `MVStore.close(allowedCompactionTime)`: like `close`, after compacting for up to that many milliseconds
    /// (0: no compaction).
    pub fn close_compacting(mut self, allowed_compaction_time: i64) -> Result<()> {
        self.close_with(allowed_compaction_time)
    }

    /// `RandomAccessStore.compactMoveChunks(targetFillRate, moveSize, mvStore)`: moves chunks next to each other
    /// when the file's fill rate is at most `target_fill_rate`, `move_size` bytes at most; this can temporarily
    /// grow the file. Chunks are overwritten whatever the retention time is.
    pub fn compact_move_chunks(&mut self, target_fill_rate: i32, move_size: i64) -> Result<()> {
        if self.reuse_space {
            self.drop_unused_chunks()?;
            if self.has_persistent_data() && self.get_fill_rate() <= target_fill_rate {
                let start = self.free_space.first_free() / BLOCK_SIZE;
                if let Some(ids) = self.find_chunks_to_move(start, move_size) {
                    self.compact_move_chunk_list(&ids)?;
                }
            }
        }
        Ok(())
    }

    /// `RandomAccessStore.findChunksToMove`, in file order.
    fn find_chunks_to_move(&mut self, start_block: i64, move_size: i64) -> Option<Vec<i32>> {
        let max_blocks_to_move = move_size / BLOCK_SIZE;
        if max_blocks_to_move <= 0 {
            return None;
        }
        let mut chunks: Vec<Chunk> = self.chunks.borrow().values().cloned().collect();
        chunks.sort_by_key(|c| c.id);
        // (movePriority, block, id, len); H2's queue polls the highest priority first (ties: the highest block)
        let mut queue: Vec<(i32, i64, i32, i64)> = Vec::new();
        let mut size = 0i64;
        for chunk in chunks {
            if chunk.is_allocated() && chunk.block > start_block {
                let priority = self.free_space.move_priority(chunk.block);
                queue.push((priority, chunk.block, chunk.id, chunk.len as i64));
                size += chunk.len as i64;
                while size > max_blocks_to_move {
                    if queue.is_empty() {
                        break;
                    }
                    let mut head = 0;
                    for i in 1..queue.len() {
                        if (queue[i].0, queue[i].1) > (queue[head].0, queue[head].1) {
                            head = i;
                        }
                    }
                    size -= queue.remove(head).3;
                }
            }
        }
        if queue.is_empty() {
            return None;
        }
        queue.sort_by_key(|e| e.1);
        Some(queue.into_iter().map(|e| e.2).collect())
    }

    fn chunk_block(&self, id: i32) -> Option<i64> {
        self.chunks.borrow().get(&id).map(|c| c.block)
    }

    fn last_chunk_id_now(&self) -> i32 {
        self.last_chunk.as_ref().map(|c| c.id).expect("persistent data")
    }

    /// `RandomAccessStore.compactMoveChunks(Iterable)`.
    fn compact_move_chunk_list(&mut self, moves: &[i32]) -> Result<()> {
        // this will ensure better recognition of the last chunk in case of power failure, since we are going to
        // move older chunks to the end of the file
        self.write_store_header()?;
        self.sync()?;

        let leftmost_block = self.chunk_block(moves[0]).expect("chunk exists");
        let original_block_count = self.free_space.after_last_block();
        // chunks moved within the following loop must not overlap with space just released by chunks moved before
        // them, hence the reserved area [leftmostBlock, originalBlockCount)
        for &id in moves {
            self.move_chunk(id, leftmost_block, original_block_count)?;
        }
        // update the metadata (hopefully within the file)
        self.store_reserved(leftmost_block, original_block_count)?;
        self.sync()?;

        let chunk_to_move = self.last_chunk_id_now();
        let post_evacuation_block_count = self.free_space.after_last_block();

        let chunk_to_move_is_already_inside = self.chunk_block(chunk_to_move).expect("exists") < leftmost_block;
        let mut moved_to_eof = !chunk_to_move_is_already_inside;
        // move all chunks, which previously did not fit before the reserved area; now the area
        // [leftmostBlock, originalBlockCount) can be used, but [originalBlockCount, postEvacuationBlockCount) is
        // reserved
        for &id in moves {
            if let Some(block) = self.chunk_block(id) {
                if block >= original_block_count
                    && self.move_chunk(id, original_block_count, post_evacuation_block_count)?
                {
                    moved_to_eof = true;
                }
            }
        }

        if moved_to_eof {
            let moved = self.move_chunk_inside(chunk_to_move, original_block_count)?;

            // store a new chunk with updated metadata (hopefully within the file)
            self.store_reserved(original_block_count, post_evacuation_block_count)?;
            self.sync()?;
            // if chunkToMove did not fit within originalBlockCount, and since the previously reserved area can be
            // used now too, try to move that chunk into it, closer to the beginning of the file
            let last_boundary = if moved || chunk_to_move_is_already_inside {
                post_evacuation_block_count
            } else {
                self.chunk_block(chunk_to_move).expect("exists")
            };
            let moved = !moved && self.move_chunk_inside(chunk_to_move, last_boundary)?;
            let last_id = self.last_chunk_id_now();
            if self.move_chunk_inside(last_id, last_boundary)? || moved {
                self.store_reserved(last_boundary, -1)?;
            }
        }

        self.shrink_if_possible(0)?;
        self.sync()
    }

    /// `RandomAccessStore.store(reservedLow, reservedHigh)`: writes a chunk (`MVStore.storeNow`) that avoids the
    /// reserved blocks.
    fn store_reserved(&mut self, reserved_low: i64, reserved_high: i64) -> Result<()> {
        self.reserved_low = reserved_low;
        self.reserved_high = reserved_high;
        self.current_version += 1;
        let version = self.current_version;
        let r = self.store_now(version);
        self.reserved_low = 0;
        self.reserved_high = 0;
        r
    }

    /// `RandomAccessStore.moveChunkInside`.
    fn move_chunk_inside(&mut self, id: i32, boundary: i64) -> Result<bool> {
        let Some(chunk) = self.chunks.borrow().get(&id).cloned() else { return Ok(false) };
        Ok(chunk.block >= boundary
            && self.free_space.predict_allocation(chunk.len as usize, boundary, -1) < boundary
            && self.move_chunk(id, boundary, -1)?)
    }

    /// `RandomAccessStore.moveChunk`: copies the chunk into free space outside `[reserved_low, reserved_high)`
    /// (-1: from the start of the infinite free area) and frees its old space.
    fn move_chunk(&mut self, id: i32, reserved_low: i64, reserved_high: i64) -> Result<bool> {
        // ignore if already removed during the previous store operations
        let Some(mut chunk) = self.chunks.borrow().get(&id).cloned() else { return Ok(false) };
        let start = chunk.block * BLOCK_SIZE;
        let length = chunk.len as i64 * BLOCK_SIZE;
        let pos = self.free_space.allocate(length, reserved_low, reserved_high);
        let block = pos / BLOCK_SIZE;
        let data = self.read_fully(start, length as usize)?;
        self.write_fully(pos, &data)?;
        self.free_space.free(start, length);
        chunk.block = block;
        chunk.next = 0;
        self.chunks.borrow_mut().insert(id, chunk.clone());
        if self.last_chunk.as_ref().is_some_and(|c| c.id == id) {
            self.last_chunk = Some(chunk.clone());
        }
        // FileStore.saveChunkMetadataChanges
        self.layout_put(&Chunk::meta_key(id), &chunk.as_string())?;
        Ok(true)
    }
}
