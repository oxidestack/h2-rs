//! Port of the compressor parts of `org.h2.test.unit.TestCompress` (H2 2.3.230) that MVStore pages use:
//! `CompressLZF` (compression level 1) and `CompressDeflate` (level 2). `CompressTool`'s SQL-function framing
//! is not part of the storage format and is not ported. LZF output is also checked byte for byte against the
//! real H2 compressor.

mod common;

use common::JavaRandom;
use h2database::compress::{CompressDeflate, CompressLZF, Compressor};

/// The four patterns of `testByteArray(len)`, with the random noise step.
fn patterns(len: usize) -> Vec<Vec<u8>> {
    let mut r = JavaRandom::new(len as i64);
    let mut out = Vec::new();
    for pattern in 0..4 {
        let mut b = vec![0u8; len];
        match pattern {
            1 => r.next_bytes(&mut b),
            2 => (0..len).for_each(|x| b[x] = (x & 10) as u8),
            3 => (0..len).for_each(|x| b[x] = (x / 10) as u8),
            _ => {}
        }
        if r.next_int(2) < 1 {
            for x in b.iter_mut() {
                if r.next_int(20) < 1 {
                    *x = r.next_int(255) as u8;
                }
            }
        }
        out.push(b);
    }
    out
}

fn round_trip(c: &mut dyn Compressor, b: &[u8]) -> Vec<u8> {
    let mut comp = vec![0u8; b.len() * 2 + 16];
    let n = c.compress(b, &mut comp, 0);
    let mut test = vec![0u8; b.len()];
    c.expand(&comp[..n], &mut test).unwrap();
    test
}

// LZF reads two bytes ahead (`first(in, 0)`); H2 only compresses pages with more than 16 bytes of payload.
const LENGTHS: [usize; 5] = [7, 50, 200, 4000, 4_000_000];

#[test]
fn test_lzf_round_trip() {
    let mut lzf = CompressLZF::new();
    for len in LENGTHS {
        for b in patterns(len) {
            assert_eq!(b, round_trip(&mut lzf, &b), "len {len}");
        }
    }
}

#[test]
fn test_deflate_round_trip() {
    let mut d = CompressDeflate;
    for len in LENGTHS {
        for b in patterns(len) {
            assert_eq!(b, round_trip(&mut d, &b), "len {len}");
        }
    }
}

#[test]
fn test_variable_end() {
    let mut lzf = CompressLZF::new();
    let prefix = "0".repeat(90);
    for i in 0..100u8 {
        let mut s = prefix.clone().into_bytes();
        for j in 0..i {
            s.push(b'1'.wrapping_add(j));
        }
        assert_eq!(s, round_trip(&mut lzf, &s));
    }
}

/// One `CompressLZF` instance fed the same sequence of inputs as H2's must produce identical bytes, including
/// the effect of the hash table that survives between calls.
#[test]
fn test_lzf_output_identical_to_h2() {
    let mut inputs = Vec::new();
    for len in [7usize, 50, 200, 4000, 70_000] {
        inputs.extend(patterns(len));
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lzf.bin");
    let mut data = Vec::new();
    for b in &inputs {
        data.extend_from_slice(&(b.len() as i32).to_be_bytes());
        data.extend_from_slice(b);
    }
    std::fs::write(&file, data).unwrap();
    let expected = common::h2_tool(&["lzf", common::path_str(&file)]);
    let mut lzf = CompressLZF::new();
    for (b, line) in inputs.iter().zip(expected.lines()) {
        let mut comp = vec![0u8; b.len() * 2 + 16];
        let n = lzf.compress(b, &mut comp, 0);
        let hex: String = comp[..n].iter().map(|x| format!("{x:02x}")).collect();
        assert_eq!(line, hex, "input of length {}", b.len());
    }
    assert_eq!(inputs.len(), expected.lines().count());
}
