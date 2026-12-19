//! `TestGeometryUtils` (H2 2.3.230 `org.h2.test.unit.TestGeometryUtils`), ported over `util::geometry` (`EWKTUtils`,
//! `EWKBUtils` and `GeometryUtils`). Upstream builds each geometry with JTS (`WKTReader`, `WKBWriter`) and compares H2's
//! conversions with JTS's. JTS is not a dependency of the database, so the JTS side is replaced by values taken from
//! H2 2.3.230 itself: `CASES` lists, for each upstream WKT, what `EWKTUtils.ewkt2ewkb` and `ewkb2ewkt`,
//! `EWKBUtils.ewkb2ewkb`, `GeometryUtils.getEnvelope`, `EWKBUtils.envelope2wkb` and `DimensionSystemTarget` answered on
//! tools/h2-2.3.230.jar (a scratch probe of the same calls; it also checked upstream's `h2Wkt` column: 0 differences;
//! upstream asserts the JTS WKB equals `ewkt2ewkb`'s answer, so these are the bytes it compares with). `POLYGON EMPTY`
//! is the one case upstream runs without the EWKB comparisons; its bytes are JTS's (`00 00000003 00000000`).
//! Out of scope (tests/upstream-methods.txt): the assertions on JTS objects (`JTSUtils.ewkb2geometry`,
//! `geometry2ewkb`, `WKTWriter`, `CoordinateSequence`, `GeometryTarget`) and `ValueGeometry` objects of the client.

use h2database::util::geometry::*;

mod common;

use common::JavaRandom;

fn hex_bytes(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn ewkb2ewkt_auto(ewkb: &[u8]) -> Result<String, ()> {
    let d = ewkb_dimension_system(ewkb)?;
    ewkb2ewkt(ewkb, d)
}

/// (WKT, H2's WKT, WKB, numOfDimensions, withEWKB, envelope, envelope as WKB, dimension system of the parse)
type Case = (&'static str, &'static str, &'static str, i32, bool, Option<[f64; 4]>, &'static str, i32);

const CASES: &[Case] = &[
    (
        "POINT (1 2)",
        "POINT (1 2)",
        "00000000013ff00000000000004000000000000000",
        2,
        true,
        Some([1.0, 1.0, 2.0, 2.0]),
        "00000000013ff00000000000004000000000000000",
        0,
    ),
    (
        "POINT (-1.3 15)",
        "POINT (-1.3 15)",
        "0000000001bff4cccccccccccd402e000000000000",
        2,
        true,
        Some([-1.3, -1.3, 15.0, 15.0]),
        "0000000001bff4cccccccccccd402e000000000000",
        0,
    ),
    (
        "POINT Z (2.7 -3 34)",
        "POINT Z (2.7 -3 34)",
        "0080000001400599999999999ac0080000000000004041000000000000",
        3,
        true,
        Some([2.7, 2.7, -3.0, -3.0]),
        "0000000001400599999999999ac008000000000000",
        1,
    ),
    (
        "LINESTRING (-1 -2, 10 1, 2 20)",
        "LINESTRING (-1 -2, 10 1, 2 20)",
        "000000000200000003bff0000000000000c00000000000000040240000000000003ff000000000000040000000000000004034000000000000",
        2,
        true,
        Some([-1.0, 10.0, -2.0, 20.0]),
        "00000000030000000100000005bff0000000000000c000000000000000bff00000000000004034000000000000402400000000000040340000000000004024000000000000c000000000000000bff0000000000000c000000000000000",
        0,
    ),
    (
        "LINESTRING (1 2, 1 3)",
        "LINESTRING (1 2, 1 3)",
        "0000000002000000023ff000000000000040000000000000003ff00000000000004008000000000000",
        2,
        true,
        Some([1.0, 1.0, 2.0, 3.0]),
        "0000000002000000023ff000000000000040000000000000003ff00000000000004008000000000000",
        0,
    ),
    (
        "LINESTRING (1 2, 2 2)",
        "LINESTRING (1 2, 2 2)",
        "0000000002000000023ff0000000000000400000000000000040000000000000004000000000000000",
        2,
        true,
        Some([1.0, 2.0, 2.0, 2.0]),
        "0000000002000000023ff0000000000000400000000000000040000000000000004000000000000000",
        0,
    ),
    ("LINESTRING EMPTY", "LINESTRING EMPTY", "000000000200000000", 2, true, None, "", 0),
    (
        "LINESTRING Z (-1 -2 -3, 10 15.7 3)",
        "LINESTRING Z (-1 -2 -3, 10 15.7 3)",
        "008000000200000002bff0000000000000c000000000000000c0080000000000004024000000000000402f6666666666664008000000000000",
        3,
        true,
        Some([-1.0, 10.0, -2.0, 15.7]),
        "00000000030000000100000005bff0000000000000c000000000000000bff0000000000000402f6666666666664024000000000000402f6666666666664024000000000000c000000000000000bff0000000000000c000000000000000",
        1,
    ),
    (
        "POLYGON ((-1 -2, 10 1, 2 20, -1 -2))",
        "POLYGON ((-1 -2, 10 1, 2 20, -1 -2))",
        "00000000030000000100000004bff0000000000000c00000000000000040240000000000003ff000000000000040000000000000004034000000000000bff0000000000000c000000000000000",
        2,
        true,
        Some([-1.0, 10.0, -2.0, 20.0]),
        "00000000030000000100000005bff0000000000000c000000000000000bff00000000000004034000000000000402400000000000040340000000000004024000000000000c000000000000000bff0000000000000c000000000000000",
        0,
    ),
    (
        "POLYGON ((-1 -2, 10 1, 2 20, -1 -2), (0.5 0.5, 1 0.5, 1 1, 0.5 0.5))",
        "POLYGON ((-1 -2, 10 1, 2 20, -1 -2), (0.5 0.5, 1 0.5, 1 1, 0.5 0.5))",
        "00000000030000000200000004bff0000000000000c00000000000000040240000000000003ff000000000000040000000000000004034000000000000bff0000000000000c000000000000000000000043fe00000000000003fe00000000000003ff00000000000003fe00000000000003ff00000000000003ff00000000000003fe00000000000003fe0000000000000",
        2,
        true,
        Some([-1.0, 10.0, -2.0, 20.0]),
        "00000000030000000100000005bff0000000000000c000000000000000bff00000000000004034000000000000402400000000000040340000000000004024000000000000c000000000000000bff0000000000000c000000000000000",
        0,
    ),
    (
        "POLYGON ((-1 -2, 10 1, 2 20, -1 -2), EMPTY)",
        "POLYGON ((-1 -2, 10 1, 2 20, -1 -2), EMPTY)",
        "00000000030000000200000004bff0000000000000c00000000000000040240000000000003ff000000000000040000000000000004034000000000000bff0000000000000c00000000000000000000000",
        2,
        true,
        Some([-1.0, 10.0, -2.0, 20.0]),
        "00000000030000000100000005bff0000000000000c000000000000000bff00000000000004034000000000000402400000000000040340000000000004024000000000000c000000000000000bff0000000000000c000000000000000",
        0,
    ),
    (
        "POLYGON Z ((-1 -2 7, 10 1 7, 2 20 7, -1 -2 7), (0.5 0.5 7, 1 0.5 7, 1 1 7, 0.5 0.5 7))",
        "POLYGON Z ((-1 -2 7, 10 1 7, 2 20 7, -1 -2 7), (0.5 0.5 7, 1 0.5 7, 1 1 7, 0.5 0.5 7))",
        "00800000030000000200000004bff0000000000000c000000000000000401c00000000000040240000000000003ff0000000000000401c00000000000040000000000000004034000000000000401c000000000000bff0000000000000c000000000000000401c000000000000000000043fe00000000000003fe0000000000000401c0000000000003ff00000000000003fe0000000000000401c0000000000003ff00000000000003ff0000000000000401c0000000000003fe00000000000003fe0000000000000401c000000000000",
        3,
        true,
        Some([-1.0, 10.0, -2.0, 20.0]),
        "00000000030000000100000005bff0000000000000c000000000000000bff00000000000004034000000000000402400000000000040340000000000004024000000000000c000000000000000bff0000000000000c000000000000000",
        1,
    ),
    (
        "MULTIPOINT ((1 2), (3 4))",
        "MULTIPOINT ((1 2), (3 4))",
        "00000000040000000200000000013ff00000000000004000000000000000000000000140080000000000004010000000000000",
        2,
        true,
        Some([1.0, 3.0, 2.0, 4.0]),
        "000000000300000001000000053ff000000000000040000000000000003ff0000000000000401000000000000040080000000000004010000000000000400800000000000040000000000000003ff00000000000004000000000000000",
        0,
    ),
    ("MULTIPOINT EMPTY", "MULTIPOINT EMPTY", "000000000400000000", 2, true, None, "", 0),
    (
        "MULTIPOINT Z ((1 2 0.5), (3 4 -3))",
        "MULTIPOINT Z ((1 2 0.5), (3 4 -3))",
        "00800000040000000200800000013ff000000000000040000000000000003fe0000000000000008000000140080000000000004010000000000000c008000000000000",
        3,
        true,
        Some([1.0, 3.0, 2.0, 4.0]),
        "000000000300000001000000053ff000000000000040000000000000003ff0000000000000401000000000000040080000000000004010000000000000400800000000000040000000000000003ff00000000000004000000000000000",
        1,
    ),
    (
        "MULTILINESTRING ((1 2, 3 4, 5 7))",
        "MULTILINESTRING ((1 2, 3 4, 5 7))",
        "0000000005000000010000000002000000033ff00000000000004000000000000000400800000000000040100000000000004014000000000000401c000000000000",
        2,
        true,
        Some([1.0, 5.0, 2.0, 7.0]),
        "000000000300000001000000053ff000000000000040000000000000003ff0000000000000401c0000000000004014000000000000401c000000000000401400000000000040000000000000003ff00000000000004000000000000000",
        0,
    ),
    (
        "MULTILINESTRING ((1 2, 3 4, 5 7), (-1 -1, 0 0, 2 2, 4 6.01))",
        "MULTILINESTRING ((1 2, 3 4, 5 7), (-1 -1, 0 0, 2 2, 4 6.01))",
        "0000000005000000020000000002000000033ff00000000000004000000000000000400800000000000040100000000000004014000000000000401c000000000000000000000200000004bff0000000000000bff00000000000000000000000000000000000000000000040000000000000004000000000000000401000000000000040180a3d70a3d70a",
        2,
        true,
        Some([-1.0, 5.0, -1.0, 7.0]),
        "00000000030000000100000005bff0000000000000bff0000000000000bff0000000000000401c0000000000004014000000000000401c0000000000004014000000000000bff0000000000000bff0000000000000bff0000000000000",
        0,
    ),
    ("MULTILINESTRING EMPTY", "MULTILINESTRING EMPTY", "000000000500000000", 2, true, None, "", 0),
    (
        "MULTILINESTRING Z ((1 2 0.5, 3 4 -3, 5 7 10))",
        "MULTILINESTRING Z ((1 2 0.5, 3 4 -3, 5 7 10))",
        "0080000005000000010080000002000000033ff000000000000040000000000000003fe000000000000040080000000000004010000000000000c0080000000000004014000000000000401c0000000000004024000000000000",
        3,
        true,
        Some([1.0, 5.0, 2.0, 7.0]),
        "000000000300000001000000053ff000000000000040000000000000003ff0000000000000401c0000000000004014000000000000401c000000000000401400000000000040000000000000003ff00000000000004000000000000000",
        1,
    ),
    (
        "MULTIPOLYGON (((-1 -2, 10 1, 2 20, -1 -2)))",
        "MULTIPOLYGON (((-1 -2, 10 1, 2 20, -1 -2)))",
        "00000000060000000100000000030000000100000004bff0000000000000c00000000000000040240000000000003ff000000000000040000000000000004034000000000000bff0000000000000c000000000000000",
        2,
        true,
        Some([-1.0, 10.0, -2.0, 20.0]),
        "00000000030000000100000005bff0000000000000c000000000000000bff00000000000004034000000000000402400000000000040340000000000004024000000000000c000000000000000bff0000000000000c000000000000000",
        0,
    ),
    (
        "MULTIPOLYGON (((-1 -2, 10 1, 2 20, -1 -2)), ((1 2, 2 2, 3 3, 1 2)))",
        "MULTIPOLYGON (((-1 -2, 10 1, 2 20, -1 -2)), ((1 2, 2 2, 3 3, 1 2)))",
        "00000000060000000200000000030000000100000004bff0000000000000c00000000000000040240000000000003ff000000000000040000000000000004034000000000000bff0000000000000c000000000000000000000000300000001000000043ff0000000000000400000000000000040000000000000004000000000000000400800000000000040080000000000003ff00000000000004000000000000000",
        2,
        true,
        Some([-1.0, 10.0, -2.0, 20.0]),
        "00000000030000000100000005bff0000000000000c000000000000000bff00000000000004034000000000000402400000000000040340000000000004024000000000000c000000000000000bff0000000000000c000000000000000",
        0,
    ),
    ("MULTIPOLYGON EMPTY", "MULTIPOLYGON EMPTY", "000000000600000000", 2, true, None, "", 0),
    (
        "MULTIPOLYGON (((-1 -2, 10 1, 2 20, -1 -2), (0.5 0.5, 1 0.5, 1 1, 0.5 0.5)))",
        "MULTIPOLYGON (((-1 -2, 10 1, 2 20, -1 -2), (0.5 0.5, 1 0.5, 1 1, 0.5 0.5)))",
        "00000000060000000100000000030000000200000004bff0000000000000c00000000000000040240000000000003ff000000000000040000000000000004034000000000000bff0000000000000c000000000000000000000043fe00000000000003fe00000000000003ff00000000000003fe00000000000003ff00000000000003ff00000000000003fe00000000000003fe0000000000000",
        2,
        true,
        Some([-1.0, 10.0, -2.0, 20.0]),
        "00000000030000000100000005bff0000000000000c000000000000000bff00000000000004034000000000000402400000000000040340000000000004024000000000000c000000000000000bff0000000000000c000000000000000",
        0,
    ),
    (
        "MULTIPOLYGON Z (((-1 -2 7, 10 1 7, 2 20 7, -1 -2 7), (0.5 1 7, 1 0.5 7, 1 1 7, 0.5 1 7)))",
        "MULTIPOLYGON Z (((-1 -2 7, 10 1 7, 2 20 7, -1 -2 7), (0.5 1 7, 1 0.5 7, 1 1 7, 0.5 1 7)))",
        "00800000060000000100800000030000000200000004bff0000000000000c000000000000000401c00000000000040240000000000003ff0000000000000401c00000000000040000000000000004034000000000000401c000000000000bff0000000000000c000000000000000401c000000000000000000043fe00000000000003ff0000000000000401c0000000000003ff00000000000003fe0000000000000401c0000000000003ff00000000000003ff0000000000000401c0000000000003fe00000000000003ff0000000000000401c000000000000",
        3,
        true,
        Some([-1.0, 10.0, -2.0, 20.0]),
        "00000000030000000100000005bff0000000000000c000000000000000bff00000000000004034000000000000402400000000000040340000000000004024000000000000c000000000000000bff0000000000000c000000000000000",
        1,
    ),
    (
        "GEOMETRYCOLLECTION (POINT (1 2))",
        "GEOMETRYCOLLECTION (POINT (1 2))",
        "00000000070000000100000000013ff00000000000004000000000000000",
        2,
        true,
        Some([1.0, 1.0, 2.0, 2.0]),
        "00000000013ff00000000000004000000000000000",
        0,
    ),
    (
        "GEOMETRYCOLLECTION (POINT (1 2), MULTILINESTRING ((1 2, 3 4, 5 7), (-1 -1, 0 0, 2 2, 4 6.01)), POINT (100 130))",
        "GEOMETRYCOLLECTION (POINT (1 2), MULTILINESTRING ((1 2, 3 4, 5 7), (-1 -1, 0 0, 2 2, 4 6.01)), POINT (100 130))",
        "00000000070000000300000000013ff000000000000040000000000000000000000005000000020000000002000000033ff00000000000004000000000000000400800000000000040100000000000004014000000000000401c000000000000000000000200000004bff0000000000000bff00000000000000000000000000000000000000000000040000000000000004000000000000000401000000000000040180a3d70a3d70a000000000140590000000000004060400000000000",
        2,
        true,
        Some([-1.0, 100.0, -1.0, 130.0]),
        "00000000030000000100000005bff0000000000000bff0000000000000bff00000000000004060400000000000405900000000000040604000000000004059000000000000bff0000000000000bff0000000000000bff0000000000000",
        0,
    ),
    ("GEOMETRYCOLLECTION EMPTY", "GEOMETRYCOLLECTION EMPTY", "000000000700000000", 2, true, None, "", 0),
    (
        "GEOMETRYCOLLECTION (GEOMETRYCOLLECTION (POINT (1 3)), MULTIPOINT ((4 8)), GEOMETRYCOLLECTION EMPTY)",
        "GEOMETRYCOLLECTION (GEOMETRYCOLLECTION (POINT (1 3)), MULTIPOINT ((4 8)), GEOMETRYCOLLECTION EMPTY)",
        "00000000070000000300000000070000000100000000013ff00000000000004008000000000000000000000400000001000000000140100000000000004020000000000000000000000700000000",
        2,
        true,
        Some([1.0, 4.0, 3.0, 8.0]),
        "000000000300000001000000053ff000000000000040080000000000003ff0000000000000402000000000000040100000000000004020000000000000401000000000000040080000000000003ff00000000000004008000000000000",
        0,
    ),
    (
        "GEOMETRYCOLLECTION Z (POINT Z (1 2 3))",
        "GEOMETRYCOLLECTION Z (POINT Z (1 2 3))",
        "00800000070000000100800000013ff000000000000040000000000000004008000000000000",
        3,
        true,
        Some([1.0, 1.0, 2.0, 2.0]),
        "00000000013ff00000000000004000000000000000",
        1,
    ),
    (
        "POINT (-1E32 1.000001)",
        "POINT (-1E32 1.000001)",
        "0000000001c693b8b5b5056e173ff000010c6f7a0b",
        2,
        true,
        Some([-1.0E32, -1.0E32, 1.000001, 1.000001]),
        "0000000001c693b8b5b5056e173ff000010c6f7a0b",
        0,
    ),
    (
        "MULTIPOINT (1 2, 3 4)",
        "MULTIPOINT ((1 2), (3 4))",
        "00000000040000000200000000013ff00000000000004000000000000000000000000140080000000000004010000000000000",
        2,
        true,
        Some([1.0, 3.0, 2.0, 4.0]),
        "000000000300000001000000053ff000000000000040000000000000003ff0000000000000401000000000000040080000000000004010000000000000400800000000000040000000000000003ff00000000000004000000000000000",
        0,
    ),
    (
        "MULTIPOINT (1 2)",
        "MULTIPOINT ((1 2))",
        "00000000040000000100000000013ff00000000000004000000000000000",
        2,
        true,
        Some([1.0, 1.0, 2.0, 2.0]),
        "00000000013ff00000000000004000000000000000",
        0,
    ),
    ("POLYGON EMPTY", "POLYGON EMPTY", "000000000300000000", 2, false, None, "", 0),
];

fn dimensions(expected: i32, ewkb: &[u8]) {
    let mut dst = DimensionSystemTarget::default();
    parse_ewkb(ewkb, &mut dst).unwrap();
    assert_eq!(dst.dimension_system(), expected);
}

/// `testValueGeometryProperties`, over the header fields `ValueGeometry` reads.
fn value_geometry_properties(ewkb: &[u8]) {
    let mut target = DimensionSystemTarget::default();
    parse_ewkb(ewkb, &mut target).unwrap();
    let dimension_system = target.dimension_system();
    let (type_and_dimension_system, srid) = type_and_srid(ewkb).unwrap();
    assert_eq!(type_and_dimension_system / 1_000, dimension_system);
    let formatted = format_geometry_type(type_and_dimension_system);
    assert!(ewkb2ewkt_auto(ewkb).unwrap().starts_with(&formatted));
    match dimension_system {
        DIMENSION_SYSTEM_XY => assert!(!formatted.contains(' ')),
        DIMENSION_SYSTEM_XYZ => assert!(formatted.ends_with(" Z")),
        DIMENSION_SYSTEM_XYM => assert!(formatted.ends_with(" M")),
        _ => assert!(formatted.ends_with(" ZM")),
    }
    assert_eq!(type_and_dimension_system, type_and_dimension_system % 1_000 + dimension_system * 1_000);
    assert_eq!(srid, 0);
}

fn geometry(case: &Case) {
    let (wkt, h2_wkt, wkb_hex, num_of_dimensions, with_ewkb, envelope_expected, envelope_wkb, dimension_system) = *case;
    let wkb = hex_bytes(wkb_hex);
    // WKB->WKT
    assert_eq!(ewkb2ewkt_auto(&wkb).unwrap(), h2_wkt, "{wkt}");
    if with_ewkb {
        // WKT->WKB
        assert_eq!(ewkt2ewkb(wkt).unwrap(), wkb, "{wkt}");
        // WKB->WKB no-op normalization
        assert_eq!(ewkb2ewkb(&wkb).unwrap(), wkb, "{wkt}");
    }
    // Envelope
    assert_eq!(envelope(&wkb).unwrap(), envelope_expected, "{wkt}");
    let mut target = EnvelopeTarget::default();
    parse_ewkb(&wkb, &mut target).unwrap();
    assert_eq!(target.envelope(), envelope_expected, "{wkt}");
    if let Some(e) = envelope_expected {
        assert_eq!(envelope2wkb(e), hex_bytes(envelope_wkb), "{wkt}");
    }
    // dimensions
    let expected = if num_of_dimensions > 2 { DIMENSION_SYSTEM_XYZ } else { DIMENSION_SYSTEM_XY };
    assert_eq!(dimension_system, expected, "{wkt}");
    dimensions(expected, &wkb);
    value_geometry_properties(&wkb);
}

fn geometries(prefix: &str) {
    let mut n = 0;
    for case in CASES.iter().filter(|c| c.0.starts_with(prefix)) {
        geometry(case);
        n += 1;
    }
    assert!(n > 0);
}

#[test]
fn test_point() {
    geometries("POINT");
    assert_eq!(ewkb2ewkt_auto(&ewkt2ewkb("POINTZ(1 2 3)").unwrap()).unwrap(), "POINT Z (1 2 3)");
    assert_eq!(ewkb2ewkt_auto(&ewkt2ewkb("pointz(1 2 3)").unwrap()).unwrap(), "POINT Z (1 2 3)");
}

#[test]
fn test_line_string() {
    geometries("LINESTRING");
}

#[test]
fn test_polygon() {
    geometries("POLYGON");
}

#[test]
fn test_multi_point() {
    geometries("MULTIPOINT");
}

#[test]
fn test_multi_line_string() {
    geometries("MULTILINESTRING");
}

#[test]
fn test_multi_polygon() {
    geometries("MULTIPOLYGON");
}

#[test]
fn test_geometry_collection() {
    geometries("GEOMETRYCOLLECTION");
}

#[test]
fn test_empty_point() {
    let ewkt = "POINT EMPTY";
    let ewkb = ewkt2ewkb(ewkt).unwrap();
    assert_eq!(ewkb, hex_bytes("00000000017ff80000000000007ff8000000000000"));
    assert_eq!(ewkb2ewkt_auto(&ewkb).unwrap(), ewkt);
    assert_eq!(envelope(&ewkb).unwrap(), None);
}

/// `testDimensionXY`/`Z`/`M`/`ZM`, the EWKT and EWKB parts: `(EWKT, spelling without space, lower case, dimension
/// system, the EWKB bytes H2 wrote)`.
fn dimension_case(ewkt: &str, joined: &str, lower: &str, dimension_system: i32, ewkb_hex: &str) {
    let ewkb = ewkt2ewkb(ewkt).unwrap();
    assert_eq!(ewkb, hex_bytes(ewkb_hex), "{ewkt}");
    assert_eq!(ewkb2ewkt_auto(&ewkb).unwrap(), ewkt);
    for spelling in [joined, lower] {
        assert_eq!(ewkb2ewkt_auto(&ewkt2ewkb(spelling).unwrap()).unwrap(), ewkt, "{spelling}");
    }
    dimensions(dimension_system, &ewkb);
    value_geometry_properties(&ewkb);
}

#[test]
fn test_dimension_xy() {
    dimension_case(
        "POINT (1 2)",
        "POINT (1 2)",
        "POINT (1 2)",
        DIMENSION_SYSTEM_XY,
        "00000000013ff00000000000004000000000000000",
    );
}

#[test]
fn test_dimension_z() {
    dimension_case(
        "POINT Z (1 2 3)",
        "POINTZ(1 2 3)",
        "pointz(1 2 3)",
        DIMENSION_SYSTEM_XYZ,
        "00800000013ff000000000000040000000000000004008000000000000",
    );
}

#[test]
fn test_dimension_m() {
    dimension_case(
        "POINT M (1 2 3)",
        "POINTM(1 2 3)",
        "pointm(1 2 3)",
        DIMENSION_SYSTEM_XYM,
        "00400000013ff000000000000040000000000000004008000000000000",
    );
}

#[test]
fn test_dimension_zm() {
    dimension_case(
        "POINT ZM (1 2 3 4)",
        "POINTZM(1 2 3 4)",
        "pointzm(1 2 3 4)",
        DIMENSION_SYSTEM_XYZM,
        "00c00000013ff0000000000000400000000000000040080000000000004010000000000000",
    );
}

#[test]
fn test_finite_only() {
    // XY, XY, XYZ, XYM: a NaN coordinate that is not an empty point is rejected by every target
    let non_finite = [
        ("0000000001".to_string() + "0000000000000000" + "7ff8000000000000", DIMENSION_SYSTEM_XY),
        ("0000000001".to_string() + "7ff8000000000000" + "0000000000000000", DIMENSION_SYSTEM_XY),
        ("0080000001".to_string() + "0000000000000000" + "0000000000000000" + "7ff8000000000000", DIMENSION_SYSTEM_XYZ),
        ("0040000001".to_string() + "0000000000000000" + "0000000000000000" + "7ff8000000000000", DIMENSION_SYSTEM_XYM),
    ];
    for (ewkb, dimension_system) in &non_finite {
        let ewkb = hex_bytes(ewkb);
        assert!(parse_ewkb(&ewkb, &mut EwkbTarget::new(*dimension_system)).is_err());
        assert!(parse_ewkb(&ewkb, &mut EwktTarget::new(*dimension_system)).is_err());
    }
}

#[test]
fn test_srid() {
    let ewkb = ewkt2ewkb("SRID=10;GEOMETRYCOLLECTION (POINT (1 2))").unwrap();
    assert_eq!(
        ewkb,
        hex_bytes(concat!(
            // ******** Geometry collection ********
            // BOM (BigEndian)
            "00",
            // Only top-level object has a SRID; type (SRID | GEOMETRYCOLLECTION)
            "20000007",
            // SRID = 10
            "0000000a",
            // 1 item
            "00000001",
            // ******** Point ********
            "00",
            // type (POINT)
            "00000001",
            // 1.0
            "3ff0000000000000",
            // 2.0
            "4000000000000000"
        ))
    );
    assert_eq!(ewkb2ewkt_auto(&ewkb).unwrap(), "SRID=10;GEOMETRYCOLLECTION (POINT (1 2))");
    let (type_and_dimension_system, srid) = type_and_srid(&ewkb).unwrap();
    assert_eq!(srid, 10);
    assert_eq!(type_and_dimension_system, GEOMETRY_COLLECTION);
    assert_eq!(ewkb2ewkt_auto(&ewkt2ewkb(" srid=-1  ; POINT  EMPTY ").unwrap()).unwrap(), "SRID=-1;POINT EMPTY");
}

fn get_envelope(r: &mut JavaRandom) -> [f64; 4] {
    let mut min_x = r.next_double();
    let mut max_x = r.next_double();
    if min_x > max_x {
        std::mem::swap(&mut min_x, &mut max_x);
    }
    let mut min_y = r.next_double();
    let mut max_y = r.next_double();
    if min_y > max_y {
        std::mem::swap(&mut min_y, &mut max_y);
    }
    [min_x, max_x, min_y, max_y]
}

#[test]
fn test_intersection_and_union() {
    let zero = [0.0; 4];
    assert!(!intersects(None, None));
    assert!(!intersects(None, Some(zero)));
    assert!(!intersects(Some(zero), None));
    assert_eq!(union(None, None), None);
    assert_eq!(union(None, Some(zero)), Some(zero));
    assert_eq!(union(Some(zero), None), Some(zero));
    // upstream compares with JTS's Envelope (`intersects`, `expandToInclude`); these are its definitions, written
    // out here: closed intervals overlap on both axes, and the union is the bounding box. 30 pairs with seed 0.
    let mut r = JavaRandom::new(0);
    for _ in 0..30 {
        let e1 = get_envelope(&mut r);
        let e2 = get_envelope(&mut r);
        let jts_intersects = !(e2[0] > e1[1] || e2[1] < e1[0] || e2[2] > e1[3] || e2[3] < e1[2]);
        assert_eq!(intersects(Some(e1), Some(e2)), jts_intersects);
        let expanded = [e1[0].min(e2[0]), e1[1].max(e2[1]), e1[2].min(e2[2]), e1[3].max(e2[3])];
        assert_eq!(union(Some(e1), Some(e2)), Some(expanded));
    }
}

#[test]
fn test_mixed_geometries() {
    let mixed_wkt = "LINESTRING (1 2, 3 4 5)";
    let mixed_wkb = hex_bytes(concat!(
        // BOM (BigEndian)
        "00",
        // Z | LINESTRING
        "80000002",
        // 2 items
        "00000002",
        // 1.0
        "3ff0000000000000",
        // 2.0
        "4000000000000000",
        // NaN
        "7ff8000000000000",
        // 3.0
        "4008000000000000",
        // 4.0
        "4010000000000000",
        // 5.0
        "4014000000000000"
    ));
    assert!(ewkt2ewkb(mixed_wkt).is_err());
    assert!(ewkb2ewkt_auto(&mixed_wkb).is_err());
}
