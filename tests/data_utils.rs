//! Port of `org.h2.test.store.TestDataUtils` (H2 2.3.230).

use h2database::mvstore::data_utils::*;
use h2database::mvstore::error::MvStoreError;

const CHUNK_MAX_ID: i32 = (1 << 26) - 1;

#[test]
fn test_write_buffer() {
    let mut buff = WriteBuffer::new();
    buff.put_bytes(&vec![0u8; 1_500_000]);
    buff.put_bytes(&vec![0u8; 1_900_000]);
    assert_eq!(3_400_000, buff.position());
}

#[test]
fn test_fletcher() {
    let mut data = vec![0u8; 10000];
    for i in (0..10000).step_by(1000) {
        assert_eq!(-1, get_fletcher32(&data, 0, i));
    }
    data.fill(255);
    for i in (0..10000).step_by(1000) {
        assert_eq!(-1, get_fletcher32(&data, 0, i));
    }
    for i in 0..1000usize {
        for j in 0..255u8 {
            data[..i].fill(j);
            data[i] = 0;
            let a = get_fletcher32(&data, 0, i);
            if i % 2 == 1 {
                // add length: same as appending a 0
                let b = get_fletcher32(&data, 0, i + 1);
                assert_eq!(a, b);
            }
            data[i] = 10;
            let c = get_fletcher32(&data, 0, i);
            assert_eq!(a, c);
        }
    }
    let mut last: i64 = 0;
    for i in 1..255u8 {
        data.fill(i);
        for j in (0..10).step_by(2) {
            let x = get_fletcher32(&data, 0, j) as i64;
            assert!(x != last);
            last = x;
        }
    }
    data.fill(10);
    assert_eq!(0x1e1e1414, get_fletcher32(&data, 0, 10000));
    assert_eq!(0x1e3fa7ed, get_fletcher32(b"Fletcher32", 0, 10));
    assert_eq!(0x1e3fa7ed, get_fletcher32(b"XFletcher32", 1, 10));
}

#[test]
fn test_map() {
    let mut buff = String::new();
    append_map_str(&mut buff, "", "");
    append_map_str(&mut buff, "a", "1");
    append_map_str(&mut buff, "b", ",");
    append_map_str(&mut buff, "c", "1,2");
    append_map_str(&mut buff, "d", "\"test\"");
    append_map_str(&mut buff, "e", "}");
    append_map_str(&mut buff, "name", "1:1\",");
    let encoded = buff.clone();
    assert_eq!(":,a:1,b:\",\",c:\"1,2\",d:\"\\\"test\\\"\",e:},name:\"1:1\\\",\"", encoded);

    let m = parse_map(&encoded).unwrap();
    assert_eq!(7, m.len());
    assert_eq!("", m[""]);
    assert_eq!("1", m["a"]);
    assert_eq!(",", m["b"]);
    assert_eq!("1,2", m["c"]);
    assert_eq!("\"test\"", m["d"]);
    assert_eq!("}", m["e"]);
    assert_eq!("1:1\",", m["name"]);
    assert_eq!(Some("1:1\",".to_string()), get_map_name(&encoded).unwrap());

    buff.clear();
    append_map_str(&mut buff, "1", "1");
    append_map_str(&mut buff, "name", "2");
    append_map_str(&mut buff, "3", "3");
    assert_eq!("2", parse_map(&buff).unwrap()["name"]);
    assert_eq!(Some("2".to_string()), get_map_name(&buff).unwrap());

    buff.clear();
    append_map_str(&mut buff, "name", "xx");
    assert_eq!("xx", parse_map(&buff).unwrap()["name"]);
    assert_eq!(Some("xx".to_string()), get_map_name(&buff).unwrap());
}

/// `java.util.Random` (the LCG `TestMapRandomized` seeds with 1).
struct JavaRandom(u64);
impl JavaRandom {
    fn new(seed: i64) -> Self {
        JavaRandom((seed as u64 ^ 0x5DEECE66D) & ((1 << 48) - 1))
    }
    fn next(&mut self, bits: u32) -> i32 {
        self.0 = (self.0.wrapping_mul(0x5DEECE66D).wrapping_add(0xB)) & ((1 << 48) - 1);
        (self.0 >> (48 - bits)) as i32
    }
    fn next_int(&mut self, bound: i32) -> i32 {
        if bound & -bound == bound {
            return ((bound as i64 * self.next(31) as i64) >> 31) as i32;
        }
        loop {
            let bits = self.next(31);
            let val = bits % bound;
            if bits - val + (bound - 1) >= 0 {
                return val;
            }
        }
    }
}

#[test]
fn test_map_randomized() {
    let mut r = JavaRandom::new(1);
    let chars: Vec<char> = "a_1,\\\":".chars().collect();
    for _ in 0..1000 {
        let s: String = (0..20).map(|_| chars[r.next_int(chars.len() as i32) as usize]).collect();
        // ok, or an MVStoreException - but nothing else (no panic)
        let _: Result<_, MvStoreError> = parse_map(&s);
    }
}

#[test]
fn test_max_short_var_int_var_long() {
    let mut buff = WriteBuffer::new();
    buff.put_var_int(COMPRESSED_VAR_INT_MAX);
    assert_eq!(3, buff.position());
    let mut buff = WriteBuffer::new();
    buff.put_var_int(COMPRESSED_VAR_INT_MAX + 1);
    assert_eq!(4, buff.position());
    let mut buff = WriteBuffer::new();
    buff.put_var_long(COMPRESSED_VAR_LONG_MAX);
    assert_eq!(7, buff.position());
    let mut buff = WriteBuffer::new();
    buff.put_var_long(COMPRESSED_VAR_LONG_MAX + 1);
    assert_eq!(8, buff.position());
}

fn check_var_int_var_long(x: i64) {
    let mut buff = WriteBuffer::new();
    buff.put_var_long(x);
    let len = buff.position();
    let data = buff.into_vec();
    let mut r = ByteReader::new(&data);
    assert_eq!(x, r.read_var_long().unwrap());
    assert_eq!(len, r.position());
    assert_eq!(len, get_var_long_len(x));

    let int_x = x as i32;
    let mut buff = WriteBuffer::new();
    buff.put_var_int(int_x);
    let len = buff.position();
    let data = buff.into_vec();
    let mut r = ByteReader::new(&data);
    assert_eq!(int_x, r.read_var_int().unwrap());
    assert_eq!(len, r.position());
    assert_eq!(len, get_var_int_len(int_x));
}

#[test]
fn test_var_int_var_long() {
    for x in 0..1000i64 {
        check_var_int_var_long(x);
        check_var_int_var_long(-x);
    }
    let mut x = i64::MIN;
    for _ in 0..1000 {
        check_var_int_var_long(x);
        x += 1;
    }
    let mut x = i64::MAX;
    for _ in 0..1000 {
        check_var_int_var_long(x);
        x -= 1;
    }
    for shift in 0..64 {
        for x in 250..260i64 {
            check_var_int_var_long(x.wrapping_shl(shift));
            check_var_int_var_long(x.wrapping_shl(shift).wrapping_neg());
        }
    }
    // invalid varInt / varLong: should work, but not read far too much
    let ff = [255u8; 50];
    let mut r = ByteReader::new(&ff);
    assert_eq!(-1, r.read_var_int().unwrap());
    assert_eq!(5, r.position());
    let mut r = ByteReader::new(&ff);
    assert_eq!(-1, r.read_var_long().unwrap());
    assert_eq!(10, r.position());

    check_var_int_var_long(COMPRESSED_VAR_INT_MAX as i64);
    check_var_int_var_long(COMPRESSED_VAR_INT_MAX as i64 + 1);
    check_var_int_var_long(COMPRESSED_VAR_LONG_MAX);
    check_var_int_var_long(COMPRESSED_VAR_LONG_MAX + 1);
}

#[test]
fn test_check_value() {
    assert_eq!(0, get_check_value(0));
    assert_eq!(0, get_check_value(-1));
    assert_eq!(-1i16, get_check_value(((-1i32) as u32 >> 16) as i32));
    assert_eq!(-1i16, get_check_value(-1i32 << 16));
    assert_eq!((1i32 << 15) as i16, get_check_value(1 << 15));
    assert_eq!((1i32 << 15) as i16, get_check_value(1 << 31));
}

#[test]
fn test_parse() {
    let mut i: i64 = -1;
    while i != 0 {
        let x = format!("{:x}", i as u64);
        assert_eq!(i, parse_hex_long(&x).unwrap());
        let x = format!("{:x}", i.wrapping_neg() as u64);
        assert_eq!(i.wrapping_neg(), parse_hex_long(&x).unwrap());
        let j = i as i32;
        let x = format!("{:x}", j as u32);
        assert_eq!(j, parse_hex_int(&x).unwrap());
        let j = i.wrapping_neg() as i32;
        let x = format!("{:x}", j as u32);
        assert_eq!(j, parse_hex_int(&x).unwrap());
        i = ((i as u64) >> 1) as i64;
    }
}

#[test]
fn test_page_pos() {
    assert_eq!(0, PAGE_TYPE_LEAF);
    assert_eq!(1, PAGE_TYPE_NODE);

    let max = compose_page_pos(CHUNK_MAX_ID, i32::MAX, i32::MAX, PAGE_TYPE_NODE);
    let hex = format!("{:x}", max as u64);
    assert_eq!(max, parse_hex_long(&hex).unwrap());
    assert_eq!(CHUNK_MAX_ID, get_page_chunk_id(max));
    assert_eq!(i32::MAX, get_page_offset(max));
    assert_eq!(PAGE_LARGE, get_page_max_length(max));
    assert_eq!(PAGE_TYPE_NODE, get_page_type(max));

    let overflow = compose_page_pos(CHUNK_MAX_ID + 1, i32::MAX, i32::MAX, PAGE_TYPE_NODE);
    assert!(CHUNK_MAX_ID + 1 != get_page_chunk_id(overflow));

    for i in 0..CHUNK_MAX_ID {
        let pos = compose_page_pos(i, 3, 128, 1);
        assert_eq!(i, get_page_chunk_id(pos));
        assert_eq!(3, get_page_offset(pos));
        assert_eq!(128, get_page_max_length(pos));
        assert_eq!(1, get_page_type(pos));
    }
    for t in 0..=1 {
        let mut chunk_id = 0;
        while chunk_id < CHUNK_MAX_ID {
            let mut offset: i64 = 0;
            while offset < i32::MAX as i64 {
                for length in (0..2_000_000).step_by(200_000) {
                    let pos = compose_page_pos(chunk_id, offset as i32, length, t);
                    assert_eq!(chunk_id, get_page_chunk_id(pos));
                    assert_eq!(offset, get_page_offset(pos) as i64);
                    assert!(get_page_max_length(pos) >= length);
                    assert!(get_page_type(pos) == t);
                }
                offset += (i32::MAX / 100) as i64;
            }
            chunk_id += CHUNK_MAX_ID / 100;
        }
    }
}

#[test]
fn test_encode_length() {
    let mut last_code = 0;
    assert_eq!(0, encode_length(32));
    assert_eq!(1, encode_length(33));
    assert_eq!(1, encode_length(48));
    assert_eq!(2, encode_length(49));
    assert_eq!(2, encode_length(64));
    assert_eq!(3, encode_length(65));
    assert_eq!(30, encode_length(1024 * 1024));
    assert_eq!(31, encode_length(1024 * 1024 + 1));
    assert_eq!(31, encode_length(i32::MAX));
    let max_length_for_index = [
        32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024, 1536, 2048, 3072, 4096, 6144, 8192, 12288, 16384, 24576,
        32768, 49152, 65536, 98304, 131072, 196608, 262144, 393216, 524288, 786432, 1048576,
    ];
    for (i, &m) in max_length_for_index.iter().enumerate() {
        assert_eq!(i as i32, encode_length(m));
        assert_eq!(i as i32 + 1, encode_length(m + 1));
    }
    let mut i = 1024 * 1024 + 1;
    while i < 100 * 1024 * 1024 {
        assert_eq!(31, encode_length(i));
        i += 1024;
    }
    for i in 0..2 * 1024 * 1024 {
        let code = encode_length(i);
        assert!((0..=31).contains(&code));
        assert!(code >= last_code);
        if code > last_code {
            last_code = code;
        }
        let max = get_page_max_length((code << 1) as i64);
        assert!(max >= i && max >= 32);
    }
}
