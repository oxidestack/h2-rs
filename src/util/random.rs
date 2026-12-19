//! `MathUtils.secureRandom*` / `ValueUuid.getNewRandom()`: random bytes from the operating system.

use std::io::Read;

/// Fills `buf` from the system's secure random source.
pub fn fill(buf: &mut [u8]) {
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(buf).is_ok() {
            return;
        }
    }
    // no system source: a time-seeded xorshift (never expected on the supported platforms)
    let mut x = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15)
        | 1;
    for b in buf.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = x as u8;
    }
}

/// `ValueUuid.getNewRandom()`: a version 4 (random) UUID as its high and low longs.
pub fn uuid_v4() -> (i64, i64) {
    let mut b = [0u8; 16];
    fill(&mut b);
    let high = i64::from_be_bytes(b[..8].try_into().expect("8 bytes"));
    let low = i64::from_be_bytes(b[8..].try_into().expect("8 bytes"));
    ((high & !0xf000) | 0x4000, (low & 0x3fff_ffff_ffff_ffff) | i64::MIN)
}
