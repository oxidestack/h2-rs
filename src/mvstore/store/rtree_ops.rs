//! `org.h2.mvstore.rtree.MVRTreeMap`: an R-tree over the store's pages. Its pages are the B-tree's, with the R-tree's
//! shape: a node's keys are bounding boxes (one per child) and it has one more child reference than keys, the last
//! one empty (`getChildPageCount` is the raw count minus one); a leaf's keys are the entries' rectangles. Entries
//! are found by rectangle, never by key order, so `put`, `get` and `remove` of [`MvStore`] on a map whose key type is
//! [`DataType::Spatial`] come here instead of the B-tree's binary search.

use super::*;
use crate::mvstore::rtree::{SpatialDataType, SpatialKey};

/// `MVMap.DecisionMaker`'s `PUT` and `REMOVE`, the two an R-tree map is driven with.
pub(super) enum RtDecision {
    Put(Datum),
    Remove,
    /// `Decision.ABORT` (and a probe): the leaf stays as it is.
    Abort,
}

/// Which keys a [`RTreeCursor`] returns (`IntersectsRTreeCursor`, `ContainsRTreeCursor`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RTreeFilter {
    /// `findIntersectingKeys`
    Intersecting,
    /// `findContainedKeys`
    Contained,
}

fn sk(d: &Datum) -> &SpatialKey {
    match d {
        Datum::Spatial(k) => k,
        other => unreachable!("an R-tree page holds spatial keys, not {other:?}"),
    }
}

fn spatial_type(def: &MapDef) -> Result<SpatialDataType> {
    match &def.key_type {
        DataType::Spatial(t) => Ok(*t),
        other => {
            Err(mv_error!(ERROR_INTERNAL, "Map {0} is not an R-tree map: key type {1}", def.id, format!("{other:?}")))
        }
    }
}

fn spatial_key(d: &Datum) -> Result<&SpatialKey> {
    match d {
        Datum::Spatial(k) => Ok(k),
        other => Err(mv_error!(ERROR_INTERNAL, "An R-tree map takes spatial keys, not {0}", format!("{other:?}"))),
    }
}

/// An empty node: no keys, the one empty child reference (`createEmptyNode`).
fn empty_node(map_id: i32) -> Page {
    Page {
        map_id,
        pos: 0,
        page_no: -1,
        disk_space_used: 0,
        keys: Vec::new(),
        kind: PageKind::Node { children: vec![ChildRef { pos: 0, count: 0, page: None }], total_count: 0 },
    }
}

/// `Page.setChild(index, c)`.
fn set_child(p: &mut Page, index: usize, c: Arc<Page>) {
    if let PageKind::Node { children, total_count } = &mut p.kind {
        let count = c.total_count();
        *total_count += count - children[index].count;
        let pos = if c.is_saved() { c.pos } else { 0 };
        children[index] = ChildRef { pos, count, page: Some(c) };
    }
}

/// `Page.insertNode(index, key, childPage)`.
fn insert_node(p: &mut Page, index: usize, key: Datum, c: Arc<Page>) {
    if let PageKind::Node { children, total_count } = &mut p.kind {
        let count = c.total_count();
        let pos = if c.is_saved() { c.pos } else { 0 };
        *total_count += count;
        children.insert(index, ChildRef { pos, count, page: Some(c) });
        p.keys.insert(index, key);
    }
}

/// `Page.remove(index)`: a node drops the key and the child at `index`, a leaf the key and the value.
fn remove_entry(p: &mut Page, index: usize) {
    match &mut p.kind {
        PageKind::Leaf { values } => {
            p.keys.remove(index);
            values.remove(index);
        }
        PageKind::Node { children, total_count } => {
            p.keys.remove(index);
            *total_count -= children[index].count;
            children.remove(index);
        }
    }
}

/// `MVRTreeMap.move(source, target, sourceIndex)`: the entry goes to the front of `target`.
fn move_entry(source: &mut Page, target: &mut Page, index: usize) {
    let k = source.keys[index].clone();
    match (&mut source.kind, &mut target.kind) {
        (PageKind::Leaf { values: sv }, PageKind::Leaf { values: tv }) => {
            tv.insert(0, sv[index].clone());
        }
        (PageKind::Node { children: sc, .. }, PageKind::Node { children: tc, total_count: tt }) => {
            *tt += sc[index].count;
            tc.insert(0, sc[index].clone());
        }
        _ => unreachable!("pages of one level"),
    }
    target.keys.insert(0, k);
    remove_entry(source, index);
}

fn bounds_of(dt: &SpatialDataType, x: &Page) -> SpatialKey {
    let mut bounds = dt.create_bounding_box(sk(&x.keys[0]));
    for k in &x.keys[1..] {
        dt.increase_bounds(&mut bounds, sk(k));
    }
    bounds
}

impl MvStore {
    /// The map is an R-tree map (its key type is the spatial key type).
    pub(super) fn is_rtree(def: &MapDef) -> bool {
        matches!(def.key_type, DataType::Spatial(_))
    }

    /// `MVRTreeMap.get(p, key)`: the value of the entry with this id and a rectangle that `key`'s is within.
    fn rt_get(&self, def: &MapDef, dt: &SpatialDataType, p: &Page, key: &SpatialKey) -> Result<Option<Datum>> {
        match &p.kind {
            PageKind::Node { .. } => {
                for i in 0..p.keys.len() {
                    if dt.contains(sk(&p.keys[i]), key) {
                        let child = self.child_page(def, p, i)?;
                        if let Some(o) = self.rt_get(def, dt, &child, key)? {
                            return Ok(Some(o));
                        }
                    }
                }
                Ok(None)
            }
            PageKind::Leaf { values } => {
                for i in 0..p.keys.len() {
                    if dt.equals(sk(&p.keys[i]), key) {
                        return Ok(Some(values[i].clone()));
                    }
                }
                Ok(None)
            }
        }
    }

    /// `MVRTreeMap.get(key)`.
    pub(super) fn rtree_get(&self, def: &MapDef, root: &Arc<Page>, key: &Datum) -> Result<Option<Datum>> {
        let dt = spatial_type(def)?;
        self.rt_get(def, &dt, root, spatial_key(key)?)
    }

    fn rt_new_page(&mut self, map_id: i32, leaf: bool) -> Page {
        self.mem_delta += if leaf { PAGE_LEAF_MEMORY } else { PAGE_NODE_MEMORY + PAGE_MEMORY_CHILD } as i64;
        if leaf { Page::empty_leaf(map_id) } else { empty_node(map_id) }
    }

    fn rt_too_big(&self, p: &Page, min_keys: usize) -> bool {
        p.key_count() > self.config.keys_per_page
            || (estimate_memory(p) > self.max_page_size() && p.key_count() > min_keys)
    }

    /// `MVRTreeMap.split`: the new page takes part of `p`'s entries; `p` keeps the rest.
    fn rt_split(&mut self, dt: &SpatialDataType, quadratic: bool, p: &mut Page) -> Result<Page> {
        if quadratic { self.rt_split_quadratic(dt, p) } else { self.rt_split_linear(dt, p) }
    }

    fn rt_split_linear(&mut self, dt: &SpatialDataType, p: &mut Page) -> Result<Page> {
        let keys: Vec<SpatialKey> = p.keys.iter().map(|k| sk(k).clone()).collect();
        let Some((e0, e1)) = dt.extremes(&keys) else {
            return self.rt_split_quadratic(dt, p);
        };
        let (e0, mut e1) = (e0, e1);
        if e0 < 0 || e1 < 0 {
            return Err(mv_error!(ERROR_INTERNAL, "Array index out of bounds: {0}", e0.min(e1)));
        }
        let mut split_a = self.rt_new_page(p.map_id, p.is_leaf());
        let mut split_b = self.rt_new_page(p.map_id, p.is_leaf());
        move_entry(p, &mut split_a, e0 as usize);
        if e1 > e0 {
            e1 -= 1;
        }
        move_entry(p, &mut split_b, e1 as usize);
        let mut bounds_a = dt.create_bounding_box(sk(&split_a.keys[0]));
        let mut bounds_b = dt.create_bounding_box(sk(&split_b.keys[0]));
        while p.key_count() > 0 {
            let o = sk(&p.keys[0]).clone();
            let a = dt.area_increase(&bounds_a, &o);
            let b = dt.area_increase(&bounds_b, &o);
            if a < b {
                dt.increase_bounds(&mut bounds_a, &o);
                move_entry(p, &mut split_a, 0);
            } else {
                dt.increase_bounds(&mut bounds_b, &o);
                move_entry(p, &mut split_b, 0);
            }
        }
        while split_b.key_count() > 0 {
            move_entry(&mut split_b, p, 0);
        }
        Ok(split_a)
    }

    fn rt_split_quadratic(&mut self, dt: &SpatialDataType, p: &mut Page) -> Result<Page> {
        let mut split_a = self.rt_new_page(p.map_id, p.is_leaf());
        let mut split_b = self.rt_new_page(p.map_id, p.is_leaf());
        // Float.MIN_VALUE, the smallest positive float
        let mut largest = f32::from_bits(1);
        let (mut ia, mut ib) = (0usize, 0usize);
        let key_count = p.key_count();
        for a in 0..key_count {
            for b in 0..key_count {
                if a == b {
                    continue;
                }
                let area = dt.combined_area(sk(&p.keys[a]), sk(&p.keys[b]));
                if area > largest {
                    largest = area;
                    ia = a;
                    ib = b;
                }
            }
        }
        move_entry(p, &mut split_a, ia);
        if ia < ib {
            ib -= 1;
        }
        move_entry(p, &mut split_b, ib);
        let mut bounds_a = dt.create_bounding_box(sk(&split_a.keys[0]));
        let mut bounds_b = dt.create_bounding_box(sk(&split_b.keys[0]));
        while p.key_count() > 0 {
            let (mut diff, mut best_a, mut best_b) = (0f32, 0f32, 0f32);
            let mut best = 0usize;
            for i in 0..p.key_count() {
                let o = sk(&p.keys[i]);
                let inc_a = dt.area_increase(&bounds_a, o);
                let inc_b = dt.area_increase(&bounds_b, o);
                let d = (inc_a - inc_b).abs();
                if d > diff {
                    diff = d;
                    best_a = inc_a;
                    best_b = inc_b;
                    best = i;
                }
            }
            let o = sk(&p.keys[best]).clone();
            if best_a < best_b {
                dt.increase_bounds(&mut bounds_a, &o);
                move_entry(p, &mut split_a, best);
            } else {
                dt.increase_bounds(&mut bounds_b, &o);
                move_entry(p, &mut split_b, best);
            }
        }
        while split_b.key_count() > 0 {
            move_entry(&mut split_b, p, 0);
        }
        Ok(split_a)
    }

    /// `MVRTreeMap.operate(p, key, value, decisionMaker, removedPages)` on a copy `p` of a page.
    fn rt_operate_page(
        &mut self,
        def: &MapDef,
        dt: &SpatialDataType,
        quadratic: bool,
        p: &mut Page,
        key: &SpatialKey,
        decision: &RtDecision,
    ) -> Result<Option<Datum>> {
        if p.is_leaf() {
            let mut index: Option<usize> = None;
            for i in 0..p.keys.len() {
                if dt.equals(sk(&p.keys[i]), key) {
                    index = Some(i);
                }
            }
            let result = match (&p.kind, index) {
                (PageKind::Leaf { values }, Some(i)) => Some(values[i].clone()),
                _ => None,
            };
            match decision {
                RtDecision::Abort => {}
                RtDecision::Remove => {
                    if let Some(i) = index {
                        self.mem_delta -= (estimate_memory(p) / p.key_count()) as i64;
                        remove_entry(p, i);
                    }
                }
                RtDecision::Put(value) => match index {
                    None => {
                        self.mem_delta += (2 * MEMORY_POINTER + dt.memory() + datum_size(value, false)) as i64;
                        p.keys.push(Datum::Spatial(key.clone()));
                        if let PageKind::Leaf { values } = &mut p.kind {
                            values.push(value.clone());
                        }
                    }
                    Some(i) => {
                        p.keys[i] = Datum::Spatial(key.clone());
                        if let PageKind::Leaf { values } = &mut p.kind {
                            values[i] = value.clone();
                        }
                    }
                },
            }
            return Ok(result);
        }
        loop {
            // p is an internal node
            let mut index: Option<usize> = None;
            for i in 0..p.keys.len() {
                if dt.contains(sk(&p.keys[i]), key) {
                    let c = self.child_page(def, p, i)?;
                    if self.rt_get(def, dt, &c, key)?.is_some() {
                        index = Some(i);
                        break;
                    }
                    if index.is_none() {
                        index = Some(i);
                    }
                }
            }
            if index.is_none() {
                // a new entry, we don't know where to add yet
                let mut min = f32::MAX;
                for i in 0..p.keys.len() {
                    let area_increase = dt.area_increase(sk(&p.keys[i]), key);
                    if area_increase < min {
                        index = Some(i);
                        min = area_increase;
                    }
                }
            }
            let index = index.ok_or_else(|| mv_error!(ERROR_INTERNAL, "Array index out of bounds: -1"))?;
            let child = self.child_page(def, p, index)?;
            let mut c = self.unsaved_copy((*child).clone());
            if self.rt_too_big(&c, 4) {
                // split on the way down
                let split = self.rt_split(dt, quadratic, &mut c)?;
                p.keys[index] = Datum::Spatial(bounds_of(dt, &c));
                let bounds_split = bounds_of(dt, &split);
                set_child(p, index, Arc::new(c));
                self.mem_delta += (PAGE_MEMORY_CHILD + MEMORY_POINTER + dt.memory()) as i64;
                insert_node(p, index, Datum::Spatial(bounds_split), Arc::new(split));
                // now we are not sure where to add
                continue;
            }
            let result = self.rt_operate_page(def, dt, quadratic, &mut c, key, decision)?;
            let mut bounds = sk(&p.keys[index]).clone();
            if !dt.contains(&bounds, key) {
                bounds = dt.create_bounding_box(&bounds);
                dt.increase_bounds(&mut bounds, key);
                p.keys[index] = Datum::Spatial(bounds);
            }
            if c.total_count() > 0 {
                set_child(p, index, Arc::new(c));
            } else {
                self.account_dropped(&c);
                remove_entry(p, index);
            }
            return Ok(result);
        }
    }

    /// `MVRTreeMap.operate(key, value, decisionMaker)`: copies the path, changes the leaf, grows the bounds and splits
    /// pages on the way down, and a root that is too large above.
    pub(super) fn rtree_operate(
        &mut self,
        state: &mut MapState,
        key: &Datum,
        decision: RtDecision,
    ) -> Result<Option<Datum>> {
        let def = state.def();
        let dt = spatial_type(&def)?;
        let key = spatial_key(key)?;
        let mut p = self.unsaved_copy((*state.root).clone());
        let result = self.rt_operate_page(&def, &dt, state.quadratic_split, &mut p, key, &decision)?;
        if !p.is_leaf() && p.total_count() == 0 {
            self.account_dropped(&p);
            p = self.rt_new_page(state.id, true);
        } else if self.rt_too_big(&p, 3) {
            // only possible if this is the root, else we would have split earlier
            let total_count = p.total_count();
            let split = self.rt_split(&dt, state.quadratic_split, &mut p)?;
            let k1 = bounds_of(&dt, &p);
            let k2 = bounds_of(&dt, &split);
            let children = vec![
                ChildRef { pos: 0, count: p.total_count(), page: Some(Arc::new(p)) },
                ChildRef { pos: 0, count: split.total_count(), page: Some(Arc::new(split)) },
                ChildRef { pos: 0, count: 0, page: None },
            ];
            self.mem_delta += (PAGE_NODE_MEMORY + 3 * PAGE_MEMORY_CHILD + 2 * (MEMORY_POINTER + dt.memory())) as i64;
            p = Page {
                map_id: state.id,
                pos: 0,
                page_no: -1,
                disk_space_used: 0,
                keys: vec![Datum::Spatial(k1), Datum::Spatial(k2)],
                kind: PageKind::Node { children, total_count },
            };
        }
        state.root = Arc::new(p);
        state.changed = true;
        Ok(result)
    }

    /// What `MVRTreeMap.operate`'s leaf sees for `key`, the value a decision maker is given as `existingValue`: the
    /// entry of the leaf the descent chooses, by id (a tree that holds the id in another leaf, under another box, gives
    /// none). The map is left as it was.
    pub fn rtree_probe(&mut self, map: MapId, key: &Datum) -> Result<Option<Datum>> {
        let state = self.maps.get(&map.0).ok_or_else(|| mv_error!(ERROR_CLOSED, "Map {0} is closed", map.0))?;
        let (def, quadratic, root) = (state.def(), state.quadratic_split, state.root.clone());
        let dt = spatial_type(&def)?;
        let key = spatial_key(key)?;
        let (delta, removed) = (self.mem_delta, self.removed_pages.len());
        let mut p = self.unsaved_copy((*root).clone());
        let r = self.rt_operate_page(&def, &dt, quadratic, &mut p, key, &RtDecision::Abort);
        self.mem_delta = delta;
        self.removed_pages.truncate(removed);
        r
    }

    /// `MVRTreeMap.operate` with `Decision.ABORT`: the splits on the way down stay, the entries do not change.
    pub fn rtree_abort(&mut self, map: MapId, key: &Datum) -> Result<()> {
        self.check_open()?;
        let mut state = self.maps.remove(&map.0).ok_or_else(|| mv_error!(ERROR_CLOSED, "Map {0} is closed", map.0))?;
        let r = self.rtree_operate(&mut state, key, RtDecision::Abort).map(|_| ());
        self.maps.insert(map.0, state);
        r
    }

    /// Whether the map is an R-tree map.
    pub fn is_rtree_map(&self, map: MapId) -> bool {
        self.maps.get(&map.0).is_some_and(|s| matches!(s.key_type, DataType::Spatial(_)))
    }

    /// `MVStore.openMap(name, new MVRTreeMap.Builder<V>().dimensions(n).valueType(...))`: a map of `type:rtree` whose
    /// keys are [`SpatialKey`]s of `dimensions` dimensions (H2 does not compare the stored type on opening).
    pub fn open_rtree_map(&mut self, name: &str, dimensions: usize, value_type: DataType) -> Result<MapId> {
        let key_type = DataType::Spatial(SpatialDataType::new(dimensions)?);
        self.open_map_with_config(name, key_type, value_type, &[("type", "rtree")])
    }

    /// `MVRTreeMap.setQuadraticSplit`: the split algorithm for the pages split from now on (the default is the linear
    /// one; the flag is not stored in the file).
    pub fn rtree_set_quadratic_split(&mut self, map: MapId, quadratic: bool) -> Result<()> {
        let state = self.maps.get_mut(&map.0).ok_or_else(|| mv_error!(ERROR_CLOSED, "Map {0} is closed", map.0))?;
        state.quadratic_split = quadratic;
        Ok(())
    }

    /// `MVRTreeMap.isQuadraticSplit`.
    pub fn rtree_is_quadratic_split(&self, map: MapId) -> Result<bool> {
        Ok(self.state(map)?.quadratic_split)
    }

    /// `MVRTreeMap.add(key, value)`: like `put` (a key that exists is replaced).
    pub fn rtree_add(&mut self, map: MapId, key: SpatialKey, value: Datum) -> Result<()> {
        self.put(map, Datum::Spatial(key), value).map(|_| ())
    }

    /// `MVRTreeMap.get(key)`.
    pub fn rtree_get_value(&self, map: MapId, key: &SpatialKey) -> Result<Option<Datum>> {
        self.get(map, &Datum::Spatial(key.clone()))
    }

    /// `MVRTreeMap.findIntersectingKeys(x)`: the keys whose rectangle overlaps `x`, in tree order.
    pub fn rtree_find_intersecting_keys(&self, map: MapId, x: &SpatialKey) -> Result<RTreeCursor<'_>> {
        self.rtree_cursor(map, x, RTreeFilter::Intersecting)
    }

    /// `MVRTreeMap.findContainedKeys(x)`: the keys whose rectangle lies strictly within `x`, in tree order.
    pub fn rtree_find_contained_keys(&self, map: MapId, x: &SpatialKey) -> Result<RTreeCursor<'_>> {
        self.rtree_cursor(map, x, RTreeFilter::Contained)
    }

    fn rtree_cursor(&self, map: MapId, x: &SpatialKey, filter: RTreeFilter) -> Result<RTreeCursor<'_>> {
        let s = self.state(map)?;
        let def = s.def();
        let dt = spatial_type(&def)?;
        Ok(RTreeCursor { store: self, def, dt, filter, test: x.clone(), stack: vec![(s.root.clone(), 0)], done: false })
    }

    /// `MVRTreeMap.addNodeKeys(list, p)` on the root: the bounding boxes of every node page, depth first.
    pub fn rtree_node_keys(&self, map: MapId) -> Result<Vec<SpatialKey>> {
        let s = self.state(map)?;
        let def = s.def();
        let mut out = Vec::new();
        self.rt_node_keys(&def, &s.root, &mut out)?;
        Ok(out)
    }

    fn rt_node_keys(&self, def: &MapDef, p: &Arc<Page>, out: &mut Vec<SpatialKey>) -> Result<()> {
        if !p.is_leaf() {
            for i in 0..p.keys.len() {
                out.push(sk(&p.keys[i]).clone());
                let child = self.child_page(def, p, i)?;
                self.rt_node_keys(def, &child, out)?;
            }
        }
        Ok(())
    }
}

/// `MVRTreeMap.RTreeCursor`: walks the tree and returns the leaf keys that pass the filter, skipping subtrees whose
/// bounding box fails it.
pub struct RTreeCursor<'a> {
    store: &'a MvStore,
    def: MapDef,
    dt: SpatialDataType,
    filter: RTreeFilter,
    test: SpatialKey,
    /// `CursorPos` chain, root first: (page, next index).
    stack: Vec<(Arc<Page>, usize)>,
    done: bool,
}

impl RTreeCursor<'_> {
    /// `check(leaf, key, test)`.
    fn check(&self, leaf: bool, key: &SpatialKey) -> bool {
        match self.filter {
            RTreeFilter::Intersecting => self.dt.is_overlap(key, &self.test),
            RTreeFilter::Contained => {
                if leaf {
                    self.dt.is_inside(key, &self.test)
                } else {
                    self.dt.is_overlap(key, &self.test)
                }
            }
        }
    }

    /// `RTreeCursor.fetchNext` and `next`.
    fn advance(&mut self) -> Result<Option<SpatialKey>> {
        if self.done {
            return Ok(None);
        }
        while let Some((page, index)) = self.stack.last().cloned() {
            let top = self.stack.len() - 1;
            if page.is_leaf() {
                let mut i = index;
                while i < page.keys.len() {
                    let c = sk(&page.keys[i]);
                    i += 1;
                    if self.check(true, c) {
                        self.stack[top].1 = i;
                        return Ok(Some(c.clone()));
                    }
                }
            } else {
                let mut i = index;
                let mut found = None;
                while i < page.keys.len() {
                    let at = i;
                    i += 1;
                    if self.check(false, sk(&page.keys[at])) {
                        found = Some(at);
                        break;
                    }
                }
                self.stack[top].1 = i;
                if let Some(at) = found {
                    let child = self.store.child_page(&self.def, &page, at)?;
                    self.stack.push((child, 0));
                    continue;
                }
            }
            self.stack.pop();
        }
        self.done = true;
        Ok(None)
    }

    /// `RTreeCursor.skip(n)`: steps over `n` keys.
    pub fn skip_keys(&mut self, mut n: i64) -> Result<()> {
        while n > 0 && self.advance()?.is_some() {
            n -= 1;
        }
        Ok(())
    }
}

impl Iterator for RTreeCursor<'_> {
    type Item = Result<SpatialKey>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.advance() {
            Ok(Some(k)) => Some(Ok(k)),
            Ok(None) => None,
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}
