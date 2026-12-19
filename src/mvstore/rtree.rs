//! `org.h2.mvstore.rtree`: the spatial key (`Spatial`, `DefaultSpatial`, and `org.h2.mvstore.db.SpatialKey`, which has
//! the same fields) and `SpatialDataType`, the key type of an R-tree map: how a key is stored in a page and the
//! rectangle arithmetic the R-tree map ([`MvStore`](super::MvStore)'s `rtree_*` methods) is built from.

use std::cmp::Ordering;

use super::data_utils::{ByteReader, WriteBuffer};
use super::error::{ERROR_FILE_CORRUPT, ERROR_INTERNAL, Result};
use crate::mv_error;
use crate::util::big_decimal::java_float_to_string;

/// A rectangle with an id: `min`/`max` per dimension, stored as `min0, max0, min1, max1, ...`. An empty `min_max` is
/// the null key (`isNull()`), which intersects and contains nothing.
#[derive(Clone, Debug)]
pub struct SpatialKey {
    pub id: i64,
    pub min_max: Vec<f32>,
}

impl SpatialKey {
    /// `new SpatialKey(id, minMax...)`: `min0, max0, min1, max1, ...`.
    pub fn new(id: i64, min_max: &[f32]) -> Self {
        SpatialKey { id, min_max: min_max.to_vec() }
    }

    /// A key without a rectangle (`SpatialDataType.create(id)`).
    pub fn null(id: i64) -> Self {
        SpatialKey { id, min_max: Vec::new() }
    }

    pub fn min(&self, dim: usize) -> f32 {
        self.min_max[dim + dim]
    }

    pub fn set_min(&mut self, dim: usize, x: f32) {
        self.min_max[dim + dim] = x;
    }

    pub fn max(&self, dim: usize) -> f32 {
        self.min_max[dim + dim + 1]
    }

    pub fn set_max(&mut self, dim: usize, x: f32) {
        self.min_max[dim + dim + 1] = x;
    }

    /// `clone(id)`: the same rectangle under another id.
    pub fn clone_with_id(&self, id: i64) -> SpatialKey {
        SpatialKey { id, min_max: self.min_max.clone() }
    }

    pub fn is_null(&self) -> bool {
        self.min_max.is_empty()
    }

    /// `equalsIgnoringId`: `Arrays.equals(float[], float[])`, which compares the bits (`NaN` equals `NaN`, `0.0` is not
    /// `-0.0`).
    pub fn equals_ignoring_id(&self, other: &SpatialKey) -> bool {
        self.min_max.len() == other.min_max.len()
            && self.min_max.iter().zip(&other.min_max).all(|(a, b)| float_bits(*a) == float_bits(*b))
    }

    /// `hashCode()`: `(int) ((id >>> 32) ^ id)`.
    pub fn hash_code(&self) -> i32 {
        (((self.id as u64) >> 32) as i64 ^ self.id) as i32
    }

    /// `getSQL` / `toString`: `id: (min/max, min/max)`, floats as `Float.toString`.
    pub fn to_java_string(&self) -> String {
        let mut s = format!("{}: (", self.id);
        for (i, pair) in self.min_max.chunks(2).enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(&java_float_to_string(pair[0]));
            s.push('/');
            s.push_str(&java_float_to_string(pair[1]));
        }
        s.push(')');
        s
    }
}

/// `Float.floatToIntBits`.
fn float_bits(f: f32) -> u32 {
    if f.is_nan() { 0x7fc0_0000 } else { f.to_bits() }
}

impl PartialEq for SpatialKey {
    /// `SpatialKey.equals`: the same id and the same rectangle.
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.equals_ignoring_id(other)
    }
}

/// `SpatialDataType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpatialDataType {
    dimensions: usize,
}

impl SpatialDataType {
    /// `new SpatialDataType(dimensions)`: 1 to 31 (the flags of a key are one int).
    pub fn new(dimensions: usize) -> Result<Self> {
        if !(1..32).contains(&dimensions) {
            return Err(mv_error!(ERROR_INTERNAL, "Dimensions must be between 1 and 31, is {0}", dimensions));
        }
        Ok(SpatialDataType { dimensions })
    }

    pub fn dimensions(&self) -> usize {
        self.dimensions
    }

    /// `compare`: by id only.
    pub fn compare(&self, a: &SpatialKey, b: &SpatialKey) -> Ordering {
        a.id.cmp(&b.id)
    }

    /// `equals`: the same id.
    pub fn equals(&self, a: &SpatialKey, b: &SpatialKey) -> bool {
        a.id == b.id
    }

    /// `getMemory`: `40 + dimensions * 4`.
    pub fn memory(&self) -> usize {
        40 + self.dimensions * 4
    }

    /// `write`: the flags (bit `i` set when `min(i) == max(i)`, or `-1` for the null key), per dimension the min and, when
    /// it differs, the max, then the id as a var long.
    pub fn write(&self, buff: &mut WriteBuffer, k: &SpatialKey) {
        if k.is_null() {
            buff.put_var_int(-1);
            buff.put_var_long(k.id);
            return;
        }
        let mut flags = 0i32;
        for i in 0..self.dimensions {
            if k.min(i) == k.max(i) {
                flags |= 1 << i;
            }
        }
        buff.put_var_int(flags);
        for i in 0..self.dimensions {
            buff.put_int(k.min(i).to_bits() as i32);
            if flags & (1 << i) == 0 {
                buff.put_int(k.max(i).to_bits() as i32);
            }
        }
        buff.put_var_long(k.id);
    }

    /// `read`.
    pub fn read(&self, buff: &mut ByteReader) -> Result<SpatialKey> {
        let flags = buff.read_var_int()?;
        if flags == -1 {
            return Ok(SpatialKey::null(buff.read_var_long()?));
        }
        if flags < 0 {
            return Err(mv_error!(ERROR_FILE_CORRUPT, "Spatial key flags {0} are not valid", flags));
        }
        let mut min_max = vec![0f32; self.dimensions * 2];
        for i in 0..self.dimensions {
            let min = f32::from_bits(buff.get_int()? as u32);
            let max = if flags & (1 << i) != 0 { min } else { f32::from_bits(buff.get_int()? as u32) };
            min_max[i + i] = min;
            min_max[i + i + 1] = max;
        }
        Ok(SpatialKey { id: buff.read_var_long()?, min_max })
    }

    /// `isOverlap`.
    pub fn is_overlap(&self, a: &SpatialKey, b: &SpatialKey) -> bool {
        if a.is_null() || b.is_null() {
            return false;
        }
        for i in 0..self.dimensions {
            if a.max(i) < b.min(i) || a.min(i) > b.max(i) {
                return false;
            }
        }
        true
    }

    /// `increaseBounds`: grows `bounds` to hold `add`.
    pub fn increase_bounds(&self, bounds: &mut SpatialKey, add: &SpatialKey) {
        if add.is_null() || bounds.is_null() {
            return;
        }
        for i in 0..self.dimensions {
            let v = add.min(i);
            if v < bounds.min(i) {
                bounds.set_min(i, v);
            }
            let v = add.max(i);
            if v > bounds.max(i) {
                bounds.set_max(i, v);
            }
        }
    }

    /// `getAreaIncrease`: the area `bounds` gains by holding `add` (single precision, as H2's `float`s).
    pub fn area_increase(&self, bounds: &SpatialKey, add: &SpatialKey) -> f32 {
        if bounds.is_null() || add.is_null() {
            return 0.0;
        }
        let mut min = bounds.min(0);
        let mut max = bounds.max(0);
        let mut area_old = max - min;
        min = java_min(min, add.min(0));
        max = java_max(max, add.max(0));
        let mut area_new = max - min;
        for i in 1..self.dimensions {
            min = bounds.min(i);
            max = bounds.max(i);
            area_old *= max - min;
            min = java_min(min, add.min(i));
            max = java_max(max, add.max(i));
            area_new *= max - min;
        }
        area_new - area_old
    }

    /// `getCombinedArea`.
    pub fn combined_area(&self, a: &SpatialKey, b: &SpatialKey) -> f32 {
        if a.is_null() {
            return self.area(b);
        } else if b.is_null() {
            return self.area(a);
        }
        let mut area = 1f32;
        for i in 0..self.dimensions {
            let min = java_min(a.min(i), b.min(i));
            let max = java_max(a.max(i), b.max(i));
            area *= max - min;
        }
        area
    }

    fn area(&self, a: &SpatialKey) -> f32 {
        if a.is_null() {
            return 0.0;
        }
        let mut area = 1f32;
        for i in 0..self.dimensions {
            area *= a.max(i) - a.min(i);
        }
        area
    }

    /// `contains(bounds, object)`: `object` lies within `bounds`, edges included.
    pub fn contains(&self, bounds: &SpatialKey, object: &SpatialKey) -> bool {
        if bounds.is_null() || object.is_null() {
            return false;
        }
        for i in 0..self.dimensions {
            if bounds.min(i) > object.min(i) || bounds.max(i) < object.max(i) {
                return false;
            }
        }
        true
    }

    /// `isInside(object, bounds)`: `object` lies strictly within `bounds`.
    pub fn is_inside(&self, object: &SpatialKey, bounds: &SpatialKey) -> bool {
        if object.is_null() || bounds.is_null() {
            return false;
        }
        for i in 0..self.dimensions {
            if object.min(i) <= bounds.min(i) || object.max(i) >= bounds.max(i) {
                return false;
            }
        }
        true
    }

    /// `createBoundingBox`: a copy of the rectangle under id 0 (the null key stays as it is).
    pub fn create_bounding_box(&self, object: &SpatialKey) -> SpatialKey {
        if object.is_null() { object.clone() } else { object.clone_with_id(0) }
    }

    /// `getExtremes`: the two keys of `list` that are farthest apart along the best dimension, for the linear split;
    /// `None` when there is no such pair.
    pub fn extremes(&self, list: &[SpatialKey]) -> Option<(isize, isize)> {
        let list: Vec<&SpatialKey> = list.iter().filter(|o| !o.is_null()).collect();
        if list.is_empty() {
            return None;
        }
        let mut bounds = self.create_bounding_box(list[0]);
        let mut bounds_inner = self.create_bounding_box(&bounds);
        for i in 0..self.dimensions {
            let t = bounds_inner.min(i);
            bounds_inner.set_min(i, bounds_inner.max(i));
            bounds_inner.set_max(i, t);
        }
        for o in &list {
            self.increase_bounds(&mut bounds, o);
            self.increase_max_inner_bounds(&mut bounds_inner, o);
        }
        let mut best = 0f64;
        let mut best_dim = 0;
        for i in 0..self.dimensions {
            let inner = bounds_inner.max(i) - bounds_inner.min(i);
            if inner < 0.0 {
                continue;
            }
            let outer = bounds.max(i) - bounds.min(i);
            let d = (inner / outer) as f64;
            if d > best {
                best = d;
                best_dim = i;
            }
        }
        if best <= 0.0 {
            return None;
        }
        let min = bounds_inner.min(best_dim);
        let max = bounds_inner.max(best_dim);
        let (mut first, mut last) = (-1isize, -1isize);
        let mut i = 0;
        while i < list.len() && (first < 0 || last < 0) {
            let o = list[i];
            if first < 0 && o.max(best_dim) == min {
                first = i as isize;
            } else if last < 0 && o.min(best_dim) == max {
                last = i as isize;
            }
            i += 1;
        }
        Some((first, last))
    }

    fn increase_max_inner_bounds(&self, bounds: &mut SpatialKey, add: &SpatialKey) {
        for i in 0..self.dimensions {
            bounds.set_min(i, java_min(bounds.min(i), add.max(i)));
            bounds.set_max(i, java_max(bounds.max(i), add.min(i)));
        }
    }
}

/// `Math.min(float, float)`: `NaN` wins, `-0.0` is below `0.0`.
fn java_min(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        return f32::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() { a } else { b };
    }
    if a <= b { a } else { b }
}

/// `Math.max(float, float)`: `NaN` wins, `0.0` is above `-0.0`.
fn java_max(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        return f32::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() { b } else { a };
    }
    if a >= b { a } else { b }
}
