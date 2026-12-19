//! `org.h2.util.geometry`: the GEOMETRY formats H2 reads and writes without JTS — EWKB (`EWKBUtils`, the stored
//! form), EWKT (`EWKTUtils`, the text form), GeoJSON (`GeoJsonUtils`) — and the envelope and dimension system
//! helpers of `GeometryUtils`. Every format goes through the same callbacks (`GeometryUtils.Target`), as in H2.
//!
//! Malformed input is `Err(())` (`IllegalArgumentException`); callers turn it into the SQL error H2 reports.

/// `GeometryUtils` type codes.
pub const POINT: i32 = 1;
pub const LINE_STRING: i32 = 2;
pub const POLYGON: i32 = 3;
pub const MULTI_POINT: i32 = 4;
pub const MULTI_LINE_STRING: i32 = 5;
pub const MULTI_POLYGON: i32 = 6;
pub const GEOMETRY_COLLECTION: i32 = 7;

/// `GeometryUtils` dimension systems.
pub const DIMENSION_SYSTEM_XY: i32 = 0;
pub const DIMENSION_SYSTEM_XYZ: i32 = 1;
pub const DIMENSION_SYSTEM_XYM: i32 = 2;
pub const DIMENSION_SYSTEM_XYZM: i32 = 3;

/// `EWKBUtils` type flags.
const EWKB_Z: i32 = 0x8000_0000u32 as i32;
const EWKB_M: i32 = 0x4000_0000;
const EWKB_SRID: i32 = 0x2000_0000;

type G<T> = Result<T, ()>;

/// `EWKTUtils.TYPES`.
const TYPES: [&str; 7] =
    ["POINT", "LINESTRING", "POLYGON", "MULTIPOINT", "MULTILINESTRING", "MULTIPOLYGON", "GEOMETRYCOLLECTION"];
/// `EWKTUtils.DIMENSION_SYSTEMS`.
const DIMENSION_SYSTEMS: [&str; 4] = ["XY", "Z", "M", "ZM"];
/// `GeoJsonUtils.TYPES`.
const GEO_JSON_TYPES: [&str; 7] =
    ["Point", "LineString", "Polygon", "MultiPoint", "MultiLineString", "MultiPolygon", "GeometryCollection"];

/// `GeometryUtils.Target`: the callbacks of a geometry walk. A collection's items go to the same target.
pub trait Target {
    fn init(&mut self, _srid: i32) {}
    fn dimension_system(&mut self, _dimension_system: i32) {}
    fn start_point(&mut self) -> G<()> {
        Ok(())
    }
    fn start_line_string(&mut self, _num_points: usize) -> G<()> {
        Ok(())
    }
    fn start_polygon(&mut self, _num_inner: usize, _num_points: usize) -> G<()> {
        Ok(())
    }
    fn start_polygon_inner(&mut self, _num_inner: usize) {}
    fn end_non_empty_polygon(&mut self) {}
    fn start_collection(&mut self, _type: i32, _num_items: usize) -> G<()> {
        Ok(())
    }
    fn start_collection_item(&mut self, _index: usize, _total: usize) {}
    fn end_collection_item(&mut self, _type: i32, _index: usize, _total: usize) {}
    fn end_object(&mut self, _type: i32) {}
    fn add_coordinate(&mut self, x: f64, y: f64, z: f64, m: f64, index: usize, total: usize) -> G<()>;
}

/// `GeometryUtils.toCanonicalDouble`: one NaN, no negative zero.
fn canonical(d: f64) -> f64 {
    if d.is_nan() {
        f64::NAN
    } else if d == 0.0 {
        0.0
    } else {
        d
    }
}

fn check_finite(d: f64) -> G<f64> {
    if d.is_finite() { Ok(d) } else { Err(()) }
}

// -----------------------------------------------------------------------------------------------------------
// targets

/// `GeometryUtils.EnvelopeTarget`: min X, max X, min Y, max Y of the outer shells.
#[derive(Default)]
pub struct EnvelopeTarget {
    enabled: bool,
    set: bool,
    env: [f64; 4],
}

impl EnvelopeTarget {
    pub fn envelope(&self) -> Option<[f64; 4]> {
        self.set.then_some(self.env)
    }
}

impl Target for EnvelopeTarget {
    fn start_point(&mut self) -> G<()> {
        self.enabled = true;
        Ok(())
    }
    fn start_line_string(&mut self, _n: usize) -> G<()> {
        self.enabled = true;
        Ok(())
    }
    fn start_polygon(&mut self, _i: usize, _n: usize) -> G<()> {
        self.enabled = true;
        Ok(())
    }
    fn start_polygon_inner(&mut self, _n: usize) {
        self.enabled = false;
    }
    fn add_coordinate(&mut self, x: f64, y: f64, _z: f64, _m: f64, _index: usize, _total: usize) -> G<()> {
        if self.enabled && !x.is_nan() && !y.is_nan() {
            if !self.set {
                self.env = [x, x, y, y];
                self.set = true;
            } else {
                let e = &mut self.env;
                if e[0] > x {
                    e[0] = x;
                }
                if e[1] < x {
                    e[1] = x;
                }
                if e[2] > y {
                    e[2] = y;
                }
                if e[3] < y {
                    e[3] = y;
                }
            }
        }
        Ok(())
    }
}

/// `GeometryUtils.DimensionSystemTarget`.
#[derive(Default)]
pub struct DimensionSystemTarget {
    has_z: bool,
    has_m: bool,
}

impl DimensionSystemTarget {
    pub fn dimension_system(&self) -> i32 {
        (if self.has_z { DIMENSION_SYSTEM_XYZ } else { 0 }) | (if self.has_m { DIMENSION_SYSTEM_XYM } else { 0 })
    }
}

impl Target for DimensionSystemTarget {
    fn dimension_system(&mut self, d: i32) {
        if d & DIMENSION_SYSTEM_XYZ != 0 {
            self.has_z = true;
        }
        if d & DIMENSION_SYSTEM_XYM != 0 {
            self.has_m = true;
        }
    }
    fn add_coordinate(&mut self, _x: f64, _y: f64, z: f64, m: f64, _index: usize, _total: usize) -> G<()> {
        if !z.is_nan() {
            self.has_z = true;
        }
        if !m.is_nan() {
            self.has_m = true;
        }
        Ok(())
    }
}

/// `EWKBUtils.EWKBTarget`: big-endian EWKB with the given dimension system.
pub struct EwkbTarget {
    out: Vec<u8>,
    dimension_system: i32,
    type_: i32,
    srid: i32,
}

impl EwkbTarget {
    pub fn new(dimension_system: i32) -> Self {
        EwkbTarget { out: Vec::new(), dimension_system, type_: 0, srid: 0 }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.out
    }

    fn write_header(&mut self, t: i32) {
        self.type_ = t;
        let mut t = t;
        match self.dimension_system {
            DIMENSION_SYSTEM_XYZ => t |= EWKB_Z,
            DIMENSION_SYSTEM_XYZM => t |= EWKB_Z | EWKB_M,
            DIMENSION_SYSTEM_XYM => t |= EWKB_M,
            _ => {}
        }
        if self.srid != 0 {
            t |= EWKB_SRID;
        }
        self.out.push(0);
        self.write_int(t);
        if self.srid != 0 {
            self.write_int(self.srid);
            // never in inner objects
            self.srid = 0;
        }
    }

    fn write_int(&mut self, v: i32) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    fn write_double(&mut self, v: f64) {
        self.out.extend_from_slice(&canonical(v).to_be_bytes());
    }
}

impl Target for EwkbTarget {
    fn init(&mut self, srid: i32) {
        self.srid = srid;
    }
    fn start_point(&mut self) -> G<()> {
        self.write_header(POINT);
        Ok(())
    }
    fn start_line_string(&mut self, n: usize) -> G<()> {
        self.write_header(LINE_STRING);
        self.write_int(n as i32);
        Ok(())
    }
    fn start_polygon(&mut self, num_inner: usize, num_points: usize) -> G<()> {
        self.write_header(POLYGON);
        if num_inner == 0 && num_points == 0 {
            // POLYGON EMPTY: no rings
            self.write_int(0);
        } else {
            self.write_int(num_inner as i32 + 1);
            self.write_int(num_points as i32);
        }
        Ok(())
    }
    fn start_polygon_inner(&mut self, n: usize) {
        self.write_int(n as i32);
    }
    fn start_collection(&mut self, t: i32, n: usize) -> G<()> {
        self.write_header(t);
        self.write_int(n as i32);
        Ok(())
    }
    fn add_coordinate(&mut self, x: f64, y: f64, z: f64, m: f64, _index: usize, _total: usize) -> G<()> {
        let check = self.type_ != POINT || !x.is_nan() || !y.is_nan() || !z.is_nan() || !m.is_nan();
        if check {
            check_finite(x)?;
            check_finite(y)?;
        }
        self.write_double(x);
        self.write_double(y);
        if self.dimension_system & DIMENSION_SYSTEM_XYZ != 0 {
            let z = if check { check_finite(z)? } else { z };
            self.write_double(z);
        } else if check && !z.is_nan() {
            return Err(());
        }
        if self.dimension_system & DIMENSION_SYSTEM_XYM != 0 {
            let m = if check { check_finite(m)? } else { m };
            self.write_double(m);
        } else if check && !m.is_nan() {
            return Err(());
        }
        Ok(())
    }
}

/// `EWKTUtils.EWKTTarget`.
pub struct EwktTarget {
    out: String,
    dimension_system: i32,
    type_: i32,
    in_multi: bool,
}

impl EwktTarget {
    pub fn new(dimension_system: i32) -> Self {
        EwktTarget { out: String::new(), dimension_system, type_: 0, in_multi: false }
    }

    pub fn into_string(self) -> String {
        self.out
    }

    fn write_header(&mut self, t: i32) {
        self.type_ = t;
        if self.in_multi {
            return;
        }
        self.out.push_str(TYPES[(t - 1) as usize]);
        match self.dimension_system {
            DIMENSION_SYSTEM_XYZ => self.out.push_str(" Z"),
            DIMENSION_SYSTEM_XYM => self.out.push_str(" M"),
            DIMENSION_SYSTEM_XYZM => self.out.push_str(" ZM"),
            _ => {}
        }
        self.out.push(' ');
    }

    fn write_double(&mut self, v: f64) -> G<()> {
        let s = crate::util::big_decimal::java_double_to_string(check_finite(v)?);
        if let Some(stripped) = s.strip_suffix(".0") {
            self.out.push_str(stripped);
        } else if let Some(idx) = s.find(".0E") {
            self.out.push_str(&s[..idx]);
            self.out.push_str(&s[idx + 2..]);
        } else {
            self.out.push_str(&s);
        }
        Ok(())
    }
}

impl Target for EwktTarget {
    fn init(&mut self, srid: i32) {
        if srid != 0 {
            self.out.push_str(&format!("SRID={srid};"));
        }
    }
    fn start_point(&mut self) -> G<()> {
        self.write_header(POINT);
        Ok(())
    }
    fn start_line_string(&mut self, n: usize) -> G<()> {
        self.write_header(LINE_STRING);
        if n == 0 {
            self.out.push_str("EMPTY");
        }
        Ok(())
    }
    fn start_polygon(&mut self, _num_inner: usize, num_points: usize) -> G<()> {
        self.write_header(POLYGON);
        self.out.push_str(if num_points == 0 { "EMPTY" } else { "(" });
        Ok(())
    }
    fn start_polygon_inner(&mut self, n: usize) {
        self.out.push_str(if n > 0 { ", " } else { ", EMPTY" });
    }
    fn end_non_empty_polygon(&mut self) {
        self.out.push(')');
    }
    fn start_collection(&mut self, t: i32, n: usize) -> G<()> {
        self.write_header(t);
        if n == 0 {
            self.out.push_str("EMPTY");
        }
        if t != GEOMETRY_COLLECTION {
            self.in_multi = true;
        }
        Ok(())
    }
    fn start_collection_item(&mut self, index: usize, _total: usize) {
        self.out.push_str(if index == 0 { "(" } else { ", " });
    }
    fn end_collection_item(&mut self, _t: i32, index: usize, total: usize) {
        if index + 1 == total {
            self.out.push(')');
        }
    }
    fn end_object(&mut self, t: i32) {
        if matches!(t, MULTI_POINT | MULTI_LINE_STRING | MULTI_POLYGON) {
            self.in_multi = false;
        }
    }
    fn add_coordinate(&mut self, x: f64, y: f64, z: f64, m: f64, index: usize, total: usize) -> G<()> {
        if self.type_ == POINT && x.is_nan() && y.is_nan() && z.is_nan() && m.is_nan() {
            self.out.push_str("EMPTY");
            return Ok(());
        }
        self.out.push_str(if index == 0 { "(" } else { ", " });
        self.write_double(x)?;
        self.out.push(' ');
        self.write_double(y)?;
        if self.dimension_system & DIMENSION_SYSTEM_XYZ != 0 {
            self.out.push(' ');
            self.write_double(z)?;
        }
        if self.dimension_system & DIMENSION_SYSTEM_XYM != 0 {
            self.out.push(' ');
            self.write_double(m)?;
        }
        if index + 1 == total {
            self.out.push(')');
        }
        Ok(())
    }
}

/// `JSONByteArrayTarget`: compact JSON text, commas between the values of an array or object.
#[derive(Default)]
struct JsonWriter {
    out: String,
    /// Per open array / object: whether a value was written (a comma comes before the next one).
    stack: Vec<bool>,
    after_name: bool,
}

impl JsonWriter {
    fn before_value(&mut self) {
        if self.after_name {
            self.after_name = false;
            return;
        }
        if let Some(written) = self.stack.last_mut() {
            if *written {
                self.out.push(',');
            }
            *written = true;
        }
    }
    fn start_object(&mut self) {
        self.before_value();
        self.out.push('{');
        self.stack.push(false);
    }
    fn end_object(&mut self) {
        self.stack.pop();
        self.out.push('}');
    }
    fn start_array(&mut self) {
        self.before_value();
        self.out.push('[');
        self.stack.push(false);
    }
    fn end_array(&mut self) {
        self.stack.pop();
        self.out.push(']');
    }
    fn member(&mut self, name: &str) {
        self.before_value();
        self.out.push('"');
        self.out.push_str(name);
        self.out.push_str("\":");
        self.after_name = true;
    }
    fn value_string(&mut self, s: &str) {
        self.before_value();
        self.out.push('"');
        self.out.push_str(s);
        self.out.push('"');
    }
    fn value_null(&mut self) {
        self.before_value();
        self.out.push_str("null");
    }
    fn value_number(&mut self, text: &str) {
        self.before_value();
        self.out.push_str(text);
    }
}

/// `GeoJsonUtils.GeoJsonTarget`.
pub struct GeoJsonTarget {
    out: JsonWriter,
    dimension_system: i32,
    type_: i32,
    in_multi: bool,
    in_multi_line: bool,
    was_empty: bool,
}

impl GeoJsonTarget {
    /// `None`: the M dimension system has no GeoJSON form.
    pub fn new(dimension_system: i32) -> Option<Self> {
        if dimension_system == DIMENSION_SYSTEM_XYM {
            return None;
        }
        Some(GeoJsonTarget {
            out: JsonWriter::default(),
            dimension_system,
            type_: 0,
            in_multi: false,
            in_multi_line: false,
            was_empty: false,
        })
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.out.out.into_bytes()
    }

    fn write_header(&mut self, t: i32) {
        self.type_ = t;
        self.was_empty = false;
        if !self.in_multi {
            self.write_start_object(t);
        }
    }

    fn write_start_object(&mut self, t: i32) {
        self.out.start_object();
        self.out.member("type");
        self.out.value_string(GEO_JSON_TYPES[(t - 1) as usize]);
        self.out.member(if t != GEOMETRY_COLLECTION { "coordinates" } else { "geometries" });
        if t != POINT {
            self.out.start_array();
        }
    }

    /// `BigDecimal.valueOf(d).stripTrailingZeros()` as `JSONByteArrayTarget.valueNumber` writes it.
    fn write_double(&mut self, v: f64) -> G<()> {
        let s = crate::util::big_decimal::java_double_to_string(check_finite(v)?);
        let bd = crate::util::big_decimal::BigDecimal::parse(&s).ok_or(())?.strip_trailing_zeros();
        self.out.value_number(&bd.to_java_string().replace("E+", "E"));
        Ok(())
    }
}

impl Target for GeoJsonTarget {
    fn start_point(&mut self) -> G<()> {
        self.type_ = POINT;
        self.was_empty = false;
        Ok(())
    }
    fn start_line_string(&mut self, n: usize) -> G<()> {
        self.write_header(LINE_STRING);
        if n == 0 {
            self.out.end_array();
        }
        Ok(())
    }
    fn start_polygon(&mut self, _num_inner: usize, num_points: usize) -> G<()> {
        self.write_header(POLYGON);
        if num_points == 0 {
            self.out.end_array();
        } else {
            self.out.start_array();
        }
        Ok(())
    }
    fn start_polygon_inner(&mut self, n: usize) {
        self.out.start_array();
        if n == 0 {
            self.out.end_array();
        }
    }
    fn end_non_empty_polygon(&mut self) {
        self.out.end_array();
    }
    fn start_collection(&mut self, t: i32, _n: usize) -> G<()> {
        self.write_header(t);
        if t != GEOMETRY_COLLECTION {
            self.in_multi = true;
            if t == MULTI_LINE_STRING || t == MULTI_POLYGON {
                self.in_multi_line = true;
            }
        }
        Ok(())
    }
    fn start_collection_item(&mut self, _index: usize, _total: usize) {
        if self.in_multi_line {
            self.out.start_array();
        }
    }
    fn end_object(&mut self, t: i32) {
        match t {
            MULTI_POINT | MULTI_LINE_STRING | MULTI_POLYGON => {
                self.in_multi_line = false;
                self.in_multi = false;
                self.out.end_array();
            }
            GEOMETRY_COLLECTION => self.out.end_array(),
            _ => {}
        }
        if !self.in_multi && !self.was_empty {
            self.out.end_object();
        }
    }
    fn add_coordinate(&mut self, x: f64, y: f64, z: f64, m: f64, index: usize, total: usize) -> G<()> {
        if self.type_ == POINT {
            if x.is_nan() && y.is_nan() && z.is_nan() && m.is_nan() {
                self.was_empty = true;
                self.out.value_null();
                return Ok(());
            }
            if !self.in_multi {
                self.write_start_object(POINT);
            }
        }
        self.out.start_array();
        self.write_double(x)?;
        self.write_double(y)?;
        if self.dimension_system & DIMENSION_SYSTEM_XYZ != 0 {
            self.write_double(z)?;
        }
        if self.dimension_system & DIMENSION_SYSTEM_XYM != 0 {
            self.write_double(m)?;
        }
        self.out.end_array();
        if self.type_ != POINT && index + 1 == total {
            self.out.end_array();
        }
        Ok(())
    }
}

// -----------------------------------------------------------------------------------------------------------
// EWKB

struct EwkbSource<'a> {
    b: &'a [u8],
    offset: usize,
    big_endian: bool,
}

impl EwkbSource<'_> {
    fn byte(&mut self) -> G<u8> {
        let v = *self.b.get(self.offset).ok_or(())?;
        self.offset += 1;
        Ok(v)
    }
    fn int(&mut self) -> G<i32> {
        let s: [u8; 4] = self.b.get(self.offset..self.offset + 4).ok_or(())?.try_into().map_err(|_| ())?;
        self.offset += 4;
        Ok(if self.big_endian { i32::from_be_bytes(s) } else { i32::from_le_bytes(s) })
    }
    fn coordinate(&mut self) -> G<f64> {
        let s: [u8; 8] = self.b.get(self.offset..self.offset + 8).ok_or(())?.try_into().map_err(|_| ())?;
        self.offset += 8;
        Ok(canonical(if self.big_endian { f64::from_be_bytes(s) } else { f64::from_le_bytes(s) }))
    }
}

/// `EWKBUtils.type2dimensionSystem(type)`.
pub fn type2dimension_system(t: i32) -> i32 {
    let mut use_z = t & EWKB_Z != 0;
    let mut use_m = t & EWKB_M != 0;
    match (t & 0xffff) / 1_000 {
        DIMENSION_SYSTEM_XYZ => use_z = true,
        DIMENSION_SYSTEM_XYZM => {
            use_z = true;
            use_m = true;
        }
        DIMENSION_SYSTEM_XYM => use_m = true,
        _ => {}
    }
    (if use_z { DIMENSION_SYSTEM_XYZ } else { 0 }) | (if use_m { DIMENSION_SYSTEM_XYM } else { 0 })
}

/// `EWKBUtils.parseEWKB(ewkb, target)`.
pub fn parse_ewkb(ewkb: &[u8], target: &mut dyn Target) -> G<()> {
    parse_ewkb_in(&mut EwkbSource { b: ewkb, offset: 0, big_endian: false }, target, 0)
}

fn parse_ewkb_in(source: &mut EwkbSource, target: &mut dyn Target, parent_type: i32) -> G<()> {
    source.big_endian = match source.byte()? {
        0 => true,
        1 => false,
        _ => return Err(()),
    };
    let t = source.int()?;
    let srid = if t & EWKB_SRID != 0 { source.int()? } else { 0 };
    if parent_type == 0 {
        target.init(srid);
    }
    let dimension_system = type2dimension_system(t);
    let (use_z, use_m) = (dimension_system & DIMENSION_SYSTEM_XYZ != 0, dimension_system & DIMENSION_SYSTEM_XYM != 0);
    target.dimension_system(dimension_system);
    let t = (t & 0xffff) % 1_000;
    let coordinate = |source: &mut EwkbSource, target: &mut dyn Target, index: usize, total: usize| -> G<()> {
        let (x, y) = (source.coordinate()?, source.coordinate()?);
        let z = if use_z { source.coordinate()? } else { f64::NAN };
        let m = if use_m { source.coordinate()? } else { f64::NAN };
        target.add_coordinate(x, y, z, m, index, total)
    };
    let ring = |source: &mut EwkbSource, target: &mut dyn Target, size: usize| -> G<()> {
        if size >= 4 {
            let (sx, sy) = (source.coordinate()?, source.coordinate()?);
            let z = if use_z { source.coordinate()? } else { f64::NAN };
            let m = if use_m { source.coordinate()? } else { f64::NAN };
            target.add_coordinate(sx, sy, z, m, 0, size)?;
            for i in 1..size - 1 {
                coordinate(source, target, i, size)?;
            }
            let (ex, ey) = (source.coordinate()?, source.coordinate()?);
            if sx != ex || sy != ey {
                return Err(());
            }
            let z = if use_z { source.coordinate()? } else { f64::NAN };
            let m = if use_m { source.coordinate()? } else { f64::NAN };
            target.add_coordinate(ex, ey, z, m, size - 1, size)?;
        }
        Ok(())
    };
    match t {
        POINT => {
            if parent_type != 0 && parent_type != MULTI_POINT && parent_type != GEOMETRY_COLLECTION {
                return Err(());
            }
            target.start_point()?;
            coordinate(source, target, 0, 1)?;
        }
        LINE_STRING => {
            if parent_type != 0 && parent_type != MULTI_LINE_STRING && parent_type != GEOMETRY_COLLECTION {
                return Err(());
            }
            let n = source.int()?;
            if n < 0 || n == 1 {
                return Err(());
            }
            target.start_line_string(n as usize)?;
            for i in 0..n as usize {
                coordinate(source, target, i, n as usize)?;
            }
        }
        POLYGON => {
            if parent_type != 0 && parent_type != MULTI_POLYGON && parent_type != GEOMETRY_COLLECTION {
                return Err(());
            }
            let num_rings = source.int()?;
            if num_rings == 0 {
                target.start_polygon(0, 0)?;
            } else {
                if num_rings < 0 {
                    return Err(());
                }
                let num_inner = (num_rings - 1) as usize;
                let size = source.int()?;
                if size < 0 || (1..=3).contains(&size) || (size == 0 && num_inner > 0) {
                    return Err(());
                }
                target.start_polygon(num_inner, size as usize)?;
                if size > 0 {
                    ring(source, target, size as usize)?;
                    for _ in 0..num_inner {
                        let size = source.int()?;
                        if size < 0 || (1..=3).contains(&size) {
                            return Err(());
                        }
                        target.start_polygon_inner(size as usize);
                        ring(source, target, size as usize)?;
                    }
                    target.end_non_empty_polygon();
                }
            }
        }
        MULTI_POINT | MULTI_LINE_STRING | MULTI_POLYGON | GEOMETRY_COLLECTION => {
            if parent_type != 0 && parent_type != GEOMETRY_COLLECTION {
                return Err(());
            }
            let n = source.int()?;
            if n < 0 {
                return Err(());
            }
            target.start_collection(t, n as usize)?;
            for i in 0..n as usize {
                target.start_collection_item(i, n as usize);
                parse_ewkb_in(source, target, t)?;
                target.end_collection_item(t, i, n as usize);
            }
        }
        _ => return Err(()),
    }
    target.end_object(t);
    Ok(())
}

/// `EWKBUtils.getDimensionSystem(ewkb)`.
pub fn ewkb_dimension_system(ewkb: &[u8]) -> G<i32> {
    let mut s = EwkbSource { b: ewkb, offset: 0, big_endian: false };
    s.big_endian = match s.byte()? {
        0 => true,
        1 => false,
        _ => return Err(()),
    };
    Ok(type2dimension_system(s.int()?))
}

/// `EWKBUtils.ewkb2ewkb(ewkb)`: normalized big-endian EWKB with the smallest dimension system it declares.
pub fn ewkb2ewkb(ewkb: &[u8]) -> G<Vec<u8>> {
    let mut t = EwkbTarget::new(ewkb_dimension_system(ewkb)?);
    parse_ewkb(ewkb, &mut t)?;
    Ok(t.into_bytes())
}

/// `EWKTUtils.ewkb2ewkt(ewkb, dimensionSystem)`.
pub fn ewkb2ewkt(ewkb: &[u8], dimension_system: i32) -> G<String> {
    let mut t = EwktTarget::new(dimension_system);
    parse_ewkb(ewkb, &mut t)?;
    Ok(t.into_string())
}

/// `GeometryUtils.getEnvelope(ewkb)`.
pub fn envelope(ewkb: &[u8]) -> G<Option<[f64; 4]>> {
    let mut t = EnvelopeTarget::default();
    parse_ewkb(ewkb, &mut t)?;
    Ok(t.envelope())
}

/// `GeometryUtils.intersects(envelope1, envelope2)`.
pub fn intersects(a: Option<[f64; 4]>, b: Option<[f64; 4]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a[1] >= b[0] && a[0] <= b[1] && a[3] >= b[2] && a[2] <= b[3],
        _ => false,
    }
}

/// `GeometryUtils.union(envelope1, envelope2)`.
pub fn union(a: Option<[f64; 4]>, b: Option<[f64; 4]>) -> Option<[f64; 4]> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(a), Some(b)) => Some([a[0].min(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].max(b[3])]),
    }
}

/// `EWKBUtils.envelope2wkb(envelope)`: a POINT, a LINESTRING or a POLYGON.
pub fn envelope2wkb(e: [f64; 4]) -> Vec<u8> {
    let (min_x, max_x, min_y, max_y) = (e[0], e[1], e[2], e[3]);
    let mut out = vec![0u8];
    let d = |out: &mut Vec<u8>, v: f64| out.extend_from_slice(&v.to_be_bytes());
    if min_x == max_x && min_y == max_y {
        out.extend_from_slice(&POINT.to_be_bytes());
        d(&mut out, min_x);
        d(&mut out, min_y);
    } else if min_x == max_x || min_y == max_y {
        out.extend_from_slice(&LINE_STRING.to_be_bytes());
        out.extend_from_slice(&2i32.to_be_bytes());
        for v in [min_x, min_y, max_x, max_y] {
            d(&mut out, v);
        }
    } else {
        out.extend_from_slice(&POLYGON.to_be_bytes());
        out.extend_from_slice(&1i32.to_be_bytes());
        out.extend_from_slice(&5i32.to_be_bytes());
        for v in [min_x, min_y, min_x, max_y, max_x, max_y, max_x, min_y, min_x, min_y] {
            d(&mut out, v);
        }
    }
    out
}

// -----------------------------------------------------------------------------------------------------------
// EWKT

struct EwktSource<'a> {
    s: &'a [u8],
    text: &'a str,
    offset: usize,
}

impl<'a> EwktSource<'a> {
    fn new(text: &'a str) -> Self {
        EwktSource { s: text.as_bytes(), text, offset: 0 }
    }
    fn skip_ws(&mut self) {
        while self.offset < self.s.len() && self.s[self.offset] <= b' ' {
            self.offset += 1;
        }
    }
    fn matches(&self, token: &str) -> bool {
        let l = token.len();
        self.offset + l <= self.s.len() && self.s[self.offset..self.offset + l].eq_ignore_ascii_case(token.as_bytes())
    }
    fn read_srid(&mut self) -> G<i32> {
        self.skip_ws();
        if self.matches("SRID=") {
            self.offset += 5;
            let idx = self.text[5..].find(';').map(|i| i + 5).ok_or(())?;
            let mut end = idx;
            while end > 0 && self.s[end - 1] <= b' ' {
                end -= 1;
            }
            let v = self.text.get(self.offset..end).ok_or(())?.trim_matches(|c: char| c <= ' ');
            let srid = v.parse::<i32>().map_err(|_| ())?;
            self.offset = idx + 1;
            Ok(srid)
        } else {
            Ok(0)
        }
    }
    fn read(&mut self, symbol: u8) -> G<()> {
        self.skip_ws();
        if self.offset >= self.s.len() || self.s[self.offset] != symbol {
            return Err(());
        }
        self.offset += 1;
        Ok(())
    }
    fn match_token(&mut self, token: &str, code: i32) -> i32 {
        if self.matches(token) {
            self.offset += token.len();
            code
        } else {
            0
        }
    }
    fn read_type(&mut self) -> G<i32> {
        self.skip_ws();
        if self.offset >= self.s.len() {
            return Err(());
        }
        let r = match self.s[self.offset] {
            b'P' | b'p' => {
                let r = self.match_token("POINT", POINT);
                if r == 0 { self.match_token("POLYGON", POLYGON) } else { r }
            }
            b'L' | b'l' => self.match_token("LINESTRING", LINE_STRING),
            b'M' | b'm' => {
                if self.match_token("MULTI", 1) != 0 {
                    let mut r = self.match_token("POINT", MULTI_POINT);
                    if r == 0 {
                        r = self.match_token("POLYGON", MULTI_POLYGON);
                        if r == 0 {
                            r = self.match_token("LINESTRING", MULTI_LINE_STRING);
                        }
                    }
                    r
                } else {
                    0
                }
            }
            b'G' | b'g' => self.match_token("GEOMETRYCOLLECTION", GEOMETRY_COLLECTION),
            _ => 0,
        };
        if r == 0 { Err(()) } else { Ok(r) }
    }
    fn read_dimension_system(&mut self) -> G<i32> {
        let o = self.offset;
        self.skip_ws();
        let len = self.s.len();
        if self.offset >= len {
            return Err(());
        }
        let r = match self.s[self.offset] {
            b'M' | b'm' => {
                self.offset += 1;
                DIMENSION_SYSTEM_XYM
            }
            b'Z' | b'z' => {
                self.offset += 1;
                if self.offset < len && (self.s[self.offset] == b'M' || self.s[self.offset] == b'm') {
                    self.offset += 1;
                    DIMENSION_SYSTEM_XYZM
                } else {
                    DIMENSION_SYSTEM_XYZ
                }
            }
            _ => {
                if o != self.offset {
                    // the token is already terminated by a whitespace
                    return Ok(DIMENSION_SYSTEM_XY);
                }
                DIMENSION_SYSTEM_XY
            }
        };
        self.check_string_end()?;
        Ok(r)
    }
    fn read_empty(&mut self) -> G<bool> {
        self.skip_ws();
        if self.offset >= self.s.len() {
            return Err(());
        }
        if self.s[self.offset] == b'(' {
            self.offset += 1;
            return Ok(false);
        }
        if self.match_token("EMPTY", 1) != 0 {
            self.check_string_end()?;
            return Ok(true);
        }
        Err(())
    }
    fn check_string_end(&self) -> G<()> {
        if self.offset < self.s.len() {
            let c = self.s[self.offset];
            if c > b' ' && c != b'(' && c != b')' && c != b',' {
                return Err(());
            }
        }
        Ok(())
    }
    fn has_coordinate(&mut self) -> bool {
        self.skip_ws();
        self.offset < self.s.len() && is_number_start(self.s[self.offset])
    }
    fn read_coordinate(&mut self) -> G<f64> {
        self.skip_ws();
        let len = self.s.len();
        if self.offset >= len || !is_number_start(self.s[self.offset]) {
            return Err(());
        }
        let start = self.offset;
        self.offset += 1;
        while self.offset < len && is_number_part(self.s[self.offset]) {
            self.offset += 1;
        }
        if self.offset < len {
            let c = self.s[self.offset];
            if c > b' ' && c != b')' && c != b',' {
                return Err(());
            }
        }
        // Double.parseDouble
        let d = parse_java_double(&self.text[start..self.offset]).ok_or(())?;
        Ok(if d == 0.0 { 0.0 } else { d })
    }
    fn has_more_coordinates(&mut self) -> G<bool> {
        self.skip_ws();
        if self.offset >= self.s.len() {
            return Err(());
        }
        match self.s[self.offset] {
            b',' => {
                self.offset += 1;
                Ok(true)
            }
            b')' => {
                self.offset += 1;
                Ok(false)
            }
            _ => Err(()),
        }
    }
    fn has_data(&mut self) -> bool {
        self.skip_ws();
        self.offset < self.s.len()
    }
    fn item_count(&self) -> G<usize> {
        let (mut result, mut offset, mut level) = (1usize, self.offset, 0i32);
        while offset < self.s.len() {
            let c = self.s[offset];
            offset += 1;
            match c {
                b',' if level == 0 => result += 1,
                b'(' => level += 1,
                b')' => {
                    level -= 1;
                    if level < 0 {
                        return Ok(result);
                    }
                }
                _ => {}
            }
        }
        Err(())
    }
}

fn is_number_start(c: u8) -> bool {
    c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'.')
}

fn is_number_part(c: u8) -> bool {
    c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'.' | b'E' | b'e')
}

/// `Double.parseDouble` for the number syntax EWKT allows.
fn parse_java_double(s: &str) -> Option<f64> {
    let t = s.strip_prefix('+').unwrap_or(s);
    if t.is_empty() || t.starts_with(['+', '-']) && s.starts_with('+') {
        return None;
    }
    t.parse::<f64>().ok()
}

type Coordinate = [f64; 4];

fn read_coordinate(source: &mut EwktSource, d: i32) -> G<Coordinate> {
    let x = source.read_coordinate()?;
    let y = source.read_coordinate()?;
    let z = if d & DIMENSION_SYSTEM_XYZ != 0 { source.read_coordinate()? } else { f64::NAN };
    let m = if d & DIMENSION_SYSTEM_XYM != 0 { source.read_coordinate()? } else { f64::NAN };
    Ok([x, y, z, m])
}

fn read_ring(source: &mut EwktSource, d: i32) -> G<Vec<Coordinate>> {
    if source.read_empty()? {
        return Ok(Vec::new());
    }
    let mut result = vec![read_coordinate(source, d)?];
    while source.has_more_coordinates()? {
        result.push(read_coordinate(source, d)?);
    }
    let size = result.len();
    if size < 4 {
        return Err(());
    }
    if result[0][0] != result[size - 1][0] || result[0][1] != result[size - 1][1] {
        return Err(());
    }
    Ok(result)
}

fn add_ring(ring: &[Coordinate], target: &mut dyn Target) -> G<()> {
    let n = ring.len();
    for (i, c) in ring.iter().enumerate() {
        target.add_coordinate(c[0], c[1], c[2], c[3], i, n)?;
    }
    Ok(())
}

/// `EWKTUtils.parseEWKT(ewkt, target)`.
pub fn parse_ewkt(ewkt: &str, target: &mut dyn Target) -> G<()> {
    parse_ewkt_in(&mut EwktSource::new(ewkt), target, 0, 0)
}

fn parse_ewkt_in(source: &mut EwktSource, target: &mut dyn Target, parent_type: i32, dimension_system: i32) -> G<()> {
    if parent_type == 0 {
        let srid = source.read_srid()?;
        target.init(srid);
    }
    let mut d = dimension_system;
    let t = match parent_type {
        MULTI_POINT => POINT,
        MULTI_LINE_STRING => LINE_STRING,
        MULTI_POLYGON => POLYGON,
        _ => {
            let t = source.read_type()?;
            d = source.read_dimension_system()?;
            t
        }
    };
    target.dimension_system(d);
    match t {
        POINT => {
            if parent_type != 0 && parent_type != MULTI_POINT && parent_type != GEOMETRY_COLLECTION {
                return Err(());
            }
            let empty = source.read_empty()?;
            target.start_point()?;
            if empty {
                target.add_coordinate(f64::NAN, f64::NAN, f64::NAN, f64::NAN, 0, 1)?;
            } else {
                let c = read_coordinate(source, d)?;
                target.add_coordinate(c[0], c[1], c[2], c[3], 0, 1)?;
                source.read(b')')?;
            }
        }
        LINE_STRING => {
            if parent_type != 0 && parent_type != MULTI_LINE_STRING && parent_type != GEOMETRY_COLLECTION {
                return Err(());
            }
            if source.read_empty()? {
                target.start_line_string(0)?;
            } else {
                let mut coordinates = vec![read_coordinate(source, d)?];
                while source.has_more_coordinates()? {
                    coordinates.push(read_coordinate(source, d)?);
                }
                let n = coordinates.len();
                if n == 1 {
                    return Err(());
                }
                target.start_line_string(n)?;
                add_ring(&coordinates, target)?;
            }
        }
        POLYGON => {
            if parent_type != 0 && parent_type != MULTI_POLYGON && parent_type != GEOMETRY_COLLECTION {
                return Err(());
            }
            if source.read_empty()? {
                target.start_polygon(0, 0)?;
            } else {
                let outer = read_ring(source, d)?;
                let mut inner = Vec::new();
                while source.has_more_coordinates()? {
                    inner.push(read_ring(source, d)?);
                }
                let size = outer.len();
                if (1..=3).contains(&size) || (size == 0 && !inner.is_empty()) {
                    return Err(());
                }
                target.start_polygon(inner.len(), size)?;
                if size > 0 {
                    add_ring(&outer, target)?;
                    for ring in &inner {
                        if (1..=3).contains(&ring.len()) {
                            return Err(());
                        }
                        target.start_polygon_inner(ring.len());
                        add_ring(ring, target)?;
                    }
                    target.end_non_empty_polygon();
                }
            }
        }
        MULTI_POINT | MULTI_LINE_STRING | MULTI_POLYGON => parse_collection(source, target, t, parent_type, d)?,
        GEOMETRY_COLLECTION => parse_collection(source, target, GEOMETRY_COLLECTION, parent_type, 0)?,
        _ => return Err(()),
    }
    target.end_object(t);
    if parent_type == 0 && source.has_data() {
        return Err(());
    }
    Ok(())
}

fn parse_collection(source: &mut EwktSource, target: &mut dyn Target, t: i32, parent_type: i32, d: i32) -> G<()> {
    if parent_type != 0 && parent_type != GEOMETRY_COLLECTION {
        return Err(());
    }
    if source.read_empty()? {
        return target.start_collection(t, 0);
    }
    if t == MULTI_POINT && source.has_coordinate() {
        // MULTIPOINT (1 2, 3 4)
        let mut points = vec![read_coordinate(source, d)?];
        while source.has_more_coordinates()? {
            points.push(read_coordinate(source, d)?);
        }
        let n = points.len();
        target.start_collection(MULTI_POINT, n)?;
        for (i, c) in points.iter().enumerate() {
            target.start_collection_item(i, n);
            target.start_point()?;
            target.add_coordinate(c[0], c[1], c[2], c[3], 0, 1)?;
            target.end_collection_item(MULTI_POINT, i, n);
        }
        return Ok(());
    }
    let n = source.item_count()?;
    target.start_collection(t, n)?;
    for i in 0..n {
        if i > 0 {
            source.read(b',')?;
        }
        target.start_collection_item(i, n);
        parse_ewkt_in(source, target, t, d)?;
        target.end_collection_item(t, i, n);
    }
    source.read(b')')
}

/// `EWKTUtils.getDimensionSystem(ewkt)`.
pub fn ewkt_dimension_system(ewkt: &str) -> G<i32> {
    let mut s = EwktSource::new(ewkt);
    s.read_srid()?;
    s.read_type()?;
    s.read_dimension_system()
}

/// `EWKTUtils.ewkt2ewkb(ewkt)`.
pub fn ewkt2ewkb(ewkt: &str) -> G<Vec<u8>> {
    let mut t = EwkbTarget::new(ewkt_dimension_system(ewkt)?);
    parse_ewkt(ewkt, &mut t)?;
    Ok(t.into_bytes())
}

/// `EWKTUtils.parseGeometryType(s)`: the type and dimension system (`type + dimensionSystem * 1000`).
pub fn parse_geometry_type(s: &str) -> G<i32> {
    let mut source = EwktSource::new(s);
    let t = source.read_type()?;
    let mut d = 0;
    if source.has_data() {
        d = source.read_dimension_system()?;
        if source.has_data() {
            return Err(());
        }
    }
    Ok(d * 1_000 + t)
}

/// `EWKTUtils.parseDimensionSystem(s)`: Z, M or ZM.
pub fn parse_dimension_system(s: &str) -> G<i32> {
    let mut source = EwktSource::new(s);
    let d = source.read_dimension_system()?;
    if source.has_data() || d == DIMENSION_SYSTEM_XY {
        return Err(());
    }
    Ok(d)
}

/// `EWKTUtils.formatGeometryTypeAndDimensionSystem(builder, type)`.
pub fn format_geometry_type(t: i32) -> String {
    let (g, d) = (t % 1_000, t / 1_000);
    let mut b = TYPES.get((g - 1).max(0) as usize).copied().unwrap_or("GEOMETRY").to_string();
    if d != DIMENSION_SYSTEM_XY {
        b.push(' ');
        b.push_str(DIMENSION_SYSTEMS.get(d as usize).copied().unwrap_or(""));
    }
    b
}

// -----------------------------------------------------------------------------------------------------------
// GeoJSON

/// `GeoJsonUtils.ewkbToGeoJson(ewkb, dimensionSystem)`; `None` for the M dimension system.
pub fn ewkb_to_geo_json(ewkb: &[u8], dimension_system: i32) -> Option<G<Vec<u8>>> {
    let mut t = GeoJsonTarget::new(dimension_system)?;
    Some(parse_ewkb(ewkb, &mut t).map(|_| t.into_bytes()))
}

/// `GeoJsonUtils.geoJsonToEwkb(json, srid)`.
pub fn geo_json_to_ewkb(json: &[u8], srid: i32) -> G<Vec<u8>> {
    let v = crate::util::json::parse_bytes(json).ok_or(())?;
    let mut dst = DimensionSystemTarget::default();
    parse_geo_json(&v, &mut dst)?;
    let mut t = EwkbTarget::new(dst.dimension_system());
    t.init(srid);
    parse_geo_json(&v, &mut t)?;
    Ok(t.into_bytes())
}

use crate::util::json::Json;

fn member<'a>(o: &'a [(String, Json)], name: &str) -> Option<&'a Json> {
    o.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

fn parse_geo_json(v: &Json, target: &mut dyn Target) -> G<()> {
    match v {
        Json::Null => {
            target.start_point()?;
            target.add_coordinate(f64::NAN, f64::NAN, f64::NAN, f64::NAN, 0, 1)?;
            target.end_object(POINT);
            Ok(())
        }
        Json::Object(o) => {
            let Some(Json::String(t)) = member(o, "type") else { return Err(()) };
            let t = match t.as_str() {
                "Point" => POINT,
                "LineString" => LINE_STRING,
                "Polygon" => POLYGON,
                "MultiPoint" => MULTI_POINT,
                "MultiLineString" => MULTI_LINE_STRING,
                "MultiPolygon" => MULTI_POLYGON,
                "GeometryCollection" => {
                    let Some(Json::Array(a)) = member(o, "geometries") else { return Err(()) };
                    target.start_collection(GEOMETRY_COLLECTION, a.len())?;
                    for (i, g) in a.iter().enumerate() {
                        parse_geo_json(g, target)?;
                        target.end_collection_item(GEOMETRY_COLLECTION, i, a.len());
                    }
                    target.end_object(GEOMETRY_COLLECTION);
                    return Ok(());
                }
                _ => return Err(()),
            };
            let Some(Json::Array(a)) = member(o, "coordinates") else { return Err(()) };
            match t {
                POINT => {
                    target.start_point()?;
                    // a coordinates array of a point
                    geo_json_coordinate(&Json::Array(a.clone()), target, 0, 1)?;
                    target.end_object(POINT);
                }
                LINE_STRING => geo_json_line_string(a, target)?,
                POLYGON => geo_json_polygon(a, target)?,
                MULTI_POINT => {
                    target.start_collection(MULTI_POINT, a.len())?;
                    for (i, p) in a.iter().enumerate() {
                        target.start_point()?;
                        geo_json_coordinate(p, target, 0, 1)?;
                        target.end_object(POINT);
                        target.end_collection_item(MULTI_POINT, i, a.len());
                    }
                    target.end_object(MULTI_POINT);
                }
                _ => {
                    target.start_collection(t, a.len())?;
                    for (i, x) in a.iter().enumerate() {
                        let Json::Array(x) = x else { return Err(()) };
                        if t == MULTI_LINE_STRING {
                            geo_json_line_string(x, target)?;
                        } else {
                            geo_json_polygon(x, target)?;
                        }
                        target.end_collection_item(t, i, a.len());
                    }
                    target.end_object(t);
                }
            }
            Ok(())
        }
        _ => Err(()),
    }
}

fn geo_json_line_string(a: &[Json], target: &mut dyn Target) -> G<()> {
    target.start_line_string(a.len())?;
    for (i, p) in a.iter().enumerate() {
        geo_json_coordinate(p, target, i, a.len())?;
    }
    target.end_object(LINE_STRING);
    Ok(())
}

fn geo_json_polygon(rings: &[Json], target: &mut dyn Target) -> G<()> {
    if rings.is_empty() {
        target.start_polygon(0, 0)?;
    } else {
        let Json::Array(points) = &rings[0] else { return Err(()) };
        target.start_polygon(rings.len() - 1, points.len())?;
        geo_json_ring(points, target)?;
        for r in &rings[1..] {
            let Json::Array(points) = r else { return Err(()) };
            target.start_polygon_inner(points.len());
            geo_json_ring(points, target)?;
        }
        target.end_non_empty_polygon();
    }
    target.end_object(POLYGON);
    Ok(())
}

fn geo_json_ring(points: &[Json], target: &mut dyn Target) -> G<()> {
    for (i, p) in points.iter().enumerate() {
        geo_json_coordinate(p, target, i, points.len())?;
    }
    Ok(())
}

fn geo_json_coordinate(v: &Json, target: &mut dyn Target, index: usize, total: usize) -> G<()> {
    match v {
        Json::Null => target.add_coordinate(f64::NAN, f64::NAN, f64::NAN, f64::NAN, 0, 1),
        Json::Array(values) => {
            if values.len() < 2 {
                return Err(());
            }
            let c = |i: usize| -> G<f64> {
                match values.get(i) {
                    None => Ok(f64::NAN),
                    Some(Json::Number(n)) => {
                        crate::util::big_decimal::BigDecimal::parse(n).map(|b| b.to_f64()).ok_or(())
                    }
                    Some(_) => Err(()),
                }
            };
            target.add_coordinate(c(0)?, c(1)?, c(2)?, c(3)?, index, total)
        }
        _ => Err(()),
    }
}

/// `ValueGeometry`'s header fields: (type and dimension system as `type + dimensionSystem * 1000`, SRID).
pub fn type_and_srid(ewkb: &[u8]) -> Option<(i32, i32)> {
    if ewkb.len() < 9 || ewkb[0] != 0 {
        return None;
    }
    let t = i32::from_be_bytes(ewkb[1..5].try_into().ok()?);
    let srid = if t & EWKB_SRID != 0 { i32::from_be_bytes(ewkb[5..9].try_into().ok()?) } else { 0 };
    Some(((t & 0xffff) % 1_000 + type2dimension_system(t) * 1_000, srid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ewkt_round_trips() {
        for (input, expected) in [
            ("POINT EMPTY", "POINT EMPTY"),
            ("SRID=1;POINT(1 2)", "SRID=1;POINT (1 2)"),
            ("POINT Z (1 2 3)", "POINT Z (1 2 3)"),
            ("POLYGON ((-1 -2, 10 1, 2 20, -1 -2), (0.5 0.5, 1 0.5, 1 1, 0.5 0.5), EMPTY)",
                "POLYGON ((-1 -2, 10 1, 2 20, -1 -2), (0.5 0.5, 1 0.5, 1 1, 0.5 0.5), EMPTY)"),
            ("MULTIPOINT (1 2, 3 4)", "MULTIPOINT ((1 2), (3 4))"),
            ("GEOMETRYCOLLECTION (GEOMETRYCOLLECTION (POINT (1 3)), MULTIPOINT ((4 8)))",
                "GEOMETRYCOLLECTION (GEOMETRYCOLLECTION (POINT (1 3)), MULTIPOINT ((4 8)))"),
        ] {
            let b = ewkt2ewkb(input).unwrap();
            let d = ewkb_dimension_system(&b).unwrap();
            assert_eq!(ewkb2ewkt(&b, d).unwrap(), expected);
        }
        assert_eq!(
            crate::mvstore::data_utils::convert_bytes_to_hex(&ewkt2ewkb("POINT EMPTY").unwrap()),
            "00000000017ff80000000000007ff8000000000000"
        );
    }
}
