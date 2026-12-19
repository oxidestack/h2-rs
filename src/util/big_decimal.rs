//! The parts of `java.math.BigDecimal` H2's values use: parsing (`new BigDecimal(String)`), `toString`,
//! `toPlainString`, and the unscaled two's complement bytes `ValueDataType` stores.

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BigDecimal {
    pub negative: bool,
    /// Decimal digits of the unscaled value, without leading zeros ("0" for zero).
    pub digits: String,
    pub scale: i32,
}

impl BigDecimal {
    /// `new BigDecimal(s)`.
    pub fn parse(s: &str) -> Option<BigDecimal> {
        let b = s.as_bytes();
        let mut i = 0;
        let mut negative = false;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            negative = b[i] == b'-';
            i += 1;
        }
        let mut digits = String::new();
        let mut scale: i64 = 0;
        let mut seen_digit = false;
        let mut seen_dot = false;
        while i < b.len() {
            let c = b[i];
            if c.is_ascii_digit() {
                digits.push(c as char);
                seen_digit = true;
                if seen_dot {
                    scale += 1;
                }
            } else if c == b'.' && !seen_dot {
                seen_dot = true;
            } else {
                break;
            }
            i += 1;
        }
        if !seen_digit {
            return None;
        }
        if i < b.len() {
            if b[i] != b'e' && b[i] != b'E' {
                return None;
            }
            i += 1;
            let exp: i64 = std::str::from_utf8(&b[i..]).ok()?.parse().ok()?;
            scale -= exp;
        }
        if scale > i32::MAX as i64 || scale < i32::MIN as i64 {
            return None;
        }
        let trimmed = digits.trim_start_matches('0');
        let digits = if trimmed.is_empty() { "0".to_string() } else { trimmed.to_string() };
        Some(BigDecimal { negative: negative && digits != "0", digits, scale: scale as i32 })
    }

    pub fn from_i64(v: i64) -> BigDecimal {
        BigDecimal { negative: v < 0, digits: v.unsigned_abs().to_string(), scale: 0 }
    }

    pub fn is_zero(&self) -> bool {
        self.digits == "0"
    }

    /// `signum()`.
    pub fn signum(&self) -> i32 {
        if self.is_zero() {
            0
        } else if self.negative {
            -1
        } else {
            1
        }
    }

    /// `precision()`.
    pub fn precision(&self) -> i32 {
        self.digits.len() as i32
    }

    /// `toPlainString()`.
    pub fn to_plain_string(&self) -> String {
        let mut s = String::new();
        if self.negative {
            s.push('-');
        }
        if self.scale <= 0 {
            s.push_str(&self.digits);
            if !self.is_zero() || self.scale < 0 {
                for _ in 0..(-self.scale) {
                    s.push('0');
                }
            }
            return s;
        }
        let scale = self.scale as usize;
        if self.digits.len() > scale {
            let (a, b) = self.digits.split_at(self.digits.len() - scale);
            s.push_str(a);
            s.push('.');
            s.push_str(b);
        } else {
            s.push_str("0.");
            for _ in 0..(scale - self.digits.len()) {
                s.push('0');
            }
            s.push_str(&self.digits);
        }
        s
    }

    /// `toString()`: scientific notation when the adjusted exponent is below -6 or the scale is negative.
    pub fn to_java_string(&self) -> String {
        let adjusted = -(self.scale as i64) + (self.digits.len() as i64 - 1);
        if self.scale >= 0 && adjusted >= -6 {
            return self.to_plain_string();
        }
        let mut s = String::new();
        if self.negative {
            s.push('-');
        }
        s.push_str(&self.digits[..1]);
        if self.digits.len() > 1 {
            s.push('.');
            s.push_str(&self.digits[1..]);
        }
        s.push('E');
        if adjusted >= 0 {
            s.push('+');
        }
        s.push_str(&adjusted.to_string());
        s
    }

    /// The unscaled value as `BigInteger.toByteArray()`: big-endian two's complement, minimal length.
    pub fn unscaled_bytes(&self) -> Vec<u8> {
        // decimal digits to base 2^32 limbs, nine digits per step (a digit at a time over bytes is quadratic with a
        // large constant: a NUMERIC(100000) took half a minute), then little endian bytes without high zeros
        let d = self.digits.as_bytes();
        let mut limbs: Vec<u32> = Vec::new();
        let head = d.len() % 9;
        let chunks = (head > 0).then(|| &d[..head]).into_iter().chain(d[head..].chunks(9));
        for chunk in chunks {
            let mut carry = chunk.iter().fold(0u64, |v, &c| v * 10 + (c - b'0') as u64);
            let factor = 10u64.pow(chunk.len() as u32);
            for l in limbs.iter_mut() {
                let v = *l as u64 * factor + carry;
                *l = v as u32;
                carry = v >> 32;
            }
            if carry > 0 {
                limbs.push(carry as u32);
            }
        }
        let mut mag: Vec<u8> = limbs.iter().flat_map(|l| l.to_le_bytes()).collect();
        while mag.last() == Some(&0) {
            mag.pop();
        }
        if mag.is_empty() {
            return vec![0];
        }
        if self.negative {
            // two's complement of the magnitude
            let mut carry = 1u16;
            for byte in mag.iter_mut() {
                let v = (!*byte) as u16 + carry;
                *byte = v as u8;
                carry = v >> 8;
            }
            if mag.last().is_some_and(|b| b & 0x80 == 0) {
                mag.push(0xff);
            }
            while mag.len() > 1 && mag[mag.len() - 1] == 0xff && mag[mag.len() - 2] & 0x80 != 0 {
                mag.pop();
            }
        } else if mag.last().is_some_and(|b| b & 0x80 != 0) {
            mag.push(0);
        }
        mag.reverse();
        mag
    }

    /// From `BigInteger(bytes)` and a scale.
    pub fn from_unscaled_bytes(bytes: &[u8], scale: i32) -> BigDecimal {
        let negative = bytes.first().is_some_and(|b| b & 0x80 != 0);
        let mut mag: Vec<u8> = bytes.to_vec();
        if negative {
            let mut carry = 1u16;
            for byte in mag.iter_mut().rev() {
                let v = (!*byte) as u16 + carry;
                *byte = v as u8;
                carry = v >> 8;
            }
        }
        // base 256 big-endian to base 10^9 limbs, four bytes per step (see `unscaled_bytes`)
        let mut limbs: Vec<u32> = vec![0];
        let head = mag.len() % 4;
        let chunks = (head > 0).then(|| &mag[..head]).into_iter().chain(mag[head..].chunks(4));
        for chunk in chunks {
            let mut carry = chunk.iter().fold(0u64, |v, &b| v << 8 | b as u64);
            let factor = 1u64 << (8 * chunk.len());
            for l in limbs.iter_mut() {
                let v = *l as u64 * factor + carry;
                *l = (v % 1_000_000_000) as u32;
                carry = v / 1_000_000_000;
            }
            while carry > 0 {
                limbs.push((carry % 1_000_000_000) as u32);
                carry /= 1_000_000_000;
            }
        }
        let mut s = limbs.last().unwrap().to_string();
        for l in limbs.iter().rev().skip(1) {
            s.push_str(&format!("{l:09}"));
        }
        BigDecimal { negative: negative && s != "0", digits: s, scale }
    }

    /// The value as an `i128` when it is an integer that fits.
    pub fn to_i128(&self) -> Option<i128> {
        if self.scale > 0 {
            let s = self.scale as usize;
            if self.digits.len() <= s || !self.digits[self.digits.len() - s..].bytes().all(|b| b == b'0') {
                if self.is_zero() {
                    return Some(0);
                }
                return None;
            }
            let v: i128 = self.digits[..self.digits.len() - s].parse().ok()?;
            return Some(if self.negative { -v } else { v });
        }
        let mut v: i128 = self.digits.parse().ok()?;
        for _ in 0..(-self.scale) {
            v = v.checked_mul(10)?;
        }
        Some(if self.negative { -v } else { v })
    }

    /// `doubleValue()` (via the decimal text).
    pub fn to_f64(&self) -> f64 {
        self.to_java_string().parse().unwrap_or(f64::NAN)
    }

    /// `compareTo(other)`: numeric comparison, scale ignored.
    pub fn compare(&self, o: &BigDecimal) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        let (sa, sb) = (self.signum(), o.signum());
        if sa != sb {
            return sa.cmp(&sb);
        }
        if sa == 0 {
            return Ordering::Equal;
        }
        let mag = self.compare_magnitude(o);
        if sa < 0 { mag.reverse() } else { mag }
    }

    fn compare_magnitude(&self, o: &BigDecimal) -> std::cmp::Ordering {
        let (a, b) = align(self, o);
        if a.len() != b.len() {
            return a.len().cmp(&b.len());
        }
        a.cmp(&b)
    }

    /// `stripTrailingZeros()` (zero becomes `0` with scale 0).
    pub fn strip_trailing_zeros(&self) -> BigDecimal {
        if self.is_zero() {
            return BigDecimal { negative: false, digits: "0".into(), scale: 0 };
        }
        let t = self.digits.trim_end_matches('0');
        let removed = (self.digits.len() - t.len()) as i32;
        BigDecimal { negative: self.negative, digits: t.to_string(), scale: self.scale - removed }
    }

    /// `BigDecimal.valueOf(double)`: the decimal of `Double.toString(d)`; `None` for NaN and infinities.
    pub fn from_f64(d: f64) -> Option<BigDecimal> {
        if !d.is_finite() {
            return None;
        }
        BigDecimal::parse(&java_double_to_string(d))
    }

    pub fn negate(&self) -> BigDecimal {
        BigDecimal { negative: !self.negative && !self.is_zero(), digits: self.digits.clone(), scale: self.scale }
    }

    /// `new BigDecimal(BigInteger.valueOf(unscaled), scale)`.
    pub fn from_i128(unscaled: i128, scale: i32) -> BigDecimal {
        BigDecimal { negative: unscaled < 0, digits: unscaled.unsigned_abs().to_string(), scale }
    }

    /// `unscaledValue()` when it fits an `i128`.
    pub fn unscaled_i128(&self) -> Option<i128> {
        let v: i128 = self.digits.parse().ok()?;
        Some(if self.negative { -v } else { v })
    }

    /// `setScale(scale, roundingMode)`.
    pub fn set_scale(&self, scale: i32, mode: Rounding) -> BigDecimal {
        if scale >= self.scale {
            let mut digits = self.digits.clone();
            if !self.is_zero() {
                for _ in 0..(scale - self.scale) {
                    digits.push('0');
                }
            }
            return BigDecimal { negative: self.negative, digits, scale };
        }
        let k = (self.scale - scale) as usize;
        let (kept, dropped) = if k >= self.digits.len() {
            ("0".to_string(), format!("{}{}", "0".repeat(k - self.digits.len()), self.digits))
        } else {
            let (a, b) = self.digits.split_at(self.digits.len() - k);
            (a.to_string(), b.to_string())
        };
        let first = dropped.as_bytes()[0] - b'0';
        let rest_nonzero = dropped.bytes().skip(1).any(|c| c != b'0');
        let any_dropped = first != 0 || rest_nonzero;
        let up = match mode {
            Rounding::Down => false,
            Rounding::HalfUp => first >= 5,
            Rounding::HalfDown => first > 5 || (first == 5 && rest_nonzero),
            Rounding::Floor => self.negative && any_dropped,
            Rounding::Ceiling => !self.negative && any_dropped,
        };
        let mut digits = kept.into_bytes();
        if up {
            let mut i = digits.len();
            loop {
                if i == 0 {
                    digits.insert(0, b'1');
                    break;
                }
                i -= 1;
                if digits[i] == b'9' {
                    digits[i] = b'0';
                } else {
                    digits[i] += 1;
                    break;
                }
            }
        }
        let s = String::from_utf8(digits).unwrap_or_default();
        let t = s.trim_start_matches('0');
        let digits = if t.is_empty() { "0".to_string() } else { t.to_string() };
        BigDecimal { negative: self.negative && digits != "0", digits, scale }
    }

    /// `toBigInteger()` (truncation toward zero) when it fits an `i128`.
    pub fn to_big_integer(&self) -> Option<i128> {
        self.set_scale(0, Rounding::Down).unscaled_i128()
    }

    /// `multiply(other)`.
    pub fn multiply(&self, o: &BigDecimal) -> Option<BigDecimal> {
        Some(BigDecimal::of(self.negative != o.negative, mag::mul(&self.digits, &o.digits), self.scale + o.scale))
    }

    fn of(negative: bool, digits: String, scale: i32) -> BigDecimal {
        let t = digits.trim_start_matches('0');
        let digits = if t.is_empty() { "0".to_string() } else { t.to_string() };
        BigDecimal { negative: negative && digits != "0", digits, scale }
    }

    /// The unscaled digits at a larger scale.
    fn digits_at(&self, scale: i32) -> String {
        let mut d = self.digits.clone();
        if d != "0" {
            d.extend(std::iter::repeat_n('0', (scale - self.scale).max(0) as usize));
        }
        d
    }

    /// `add(other)`.
    pub fn add(&self, o: &BigDecimal) -> BigDecimal {
        let scale = self.scale.max(o.scale);
        let (a, b) = (self.digits_at(scale), o.digits_at(scale));
        if self.negative == o.negative {
            return BigDecimal::of(self.negative, mag::add(&a, &b), scale);
        }
        match mag::cmp(&a, &b) {
            std::cmp::Ordering::Less => BigDecimal::of(o.negative, mag::sub(&b, &a), scale),
            _ => BigDecimal::of(self.negative, mag::sub(&a, &b), scale),
        }
    }

    /// `subtract(other)`.
    pub fn subtract(&self, o: &BigDecimal) -> BigDecimal {
        self.add(&o.negate())
    }

    /// `divide(divisor, scale, roundingMode)`; `None` for a zero divisor.
    pub fn divide(&self, o: &BigDecimal, scale: i32, mode: Rounding) -> Option<BigDecimal> {
        if o.is_zero() {
            return None;
        }
        // self / o = (u1 / 10^s1) / (u2 / 10^s2); the quotient's unscaled value at `scale` is
        // u1 * 10^(scale - s1 + s2) / u2
        let shift = scale as i64 - self.scale as i64 + o.scale as i64;
        let (mut num, mut den) = (self.digits.clone(), o.digits.clone());
        if shift >= 0 {
            if num != "0" {
                num.extend(std::iter::repeat_n('0', shift as usize));
            }
        } else {
            den.extend(std::iter::repeat_n('0', (-shift) as usize));
        }
        let (q, r) = mag::divmod(&num, &den);
        let twice = mag::add(&r, &r);
        let c = mag::cmp(&twice, &den);
        let up = match mode {
            Rounding::Down => false,
            Rounding::HalfUp => c != std::cmp::Ordering::Less,
            Rounding::HalfDown => c == std::cmp::Ordering::Greater,
            Rounding::Floor => (self.negative != o.negative) && r != "0",
            Rounding::Ceiling => (self.negative == o.negative) && r != "0",
        };
        let q = if up { mag::add(&q, "1") } else { q };
        Some(BigDecimal::of(self.negative != o.negative, q, scale))
    }
}

/// Arithmetic on non-negative decimal digit strings.
mod mag {
    use std::cmp::Ordering;

    fn trim(s: String) -> String {
        let t = s.trim_start_matches('0');
        if t.is_empty() { "0".to_string() } else { t.to_string() }
    }

    pub fn cmp(a: &str, b: &str) -> Ordering {
        let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
        a.len().cmp(&b.len()).then_with(|| a.cmp(b))
    }

    pub fn add(a: &str, b: &str) -> String {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        let mut out = Vec::with_capacity(a.len().max(b.len()) + 1);
        let (mut i, mut j, mut carry) = (a.len(), b.len(), 0u8);
        while i > 0 || j > 0 || carry > 0 {
            let mut d = carry;
            if i > 0 {
                i -= 1;
                d += a[i] - b'0';
            }
            if j > 0 {
                j -= 1;
                d += b[j] - b'0';
            }
            out.push(b'0' + d % 10);
            carry = d / 10;
        }
        out.reverse();
        trim(String::from_utf8(out).unwrap_or_default())
    }

    /// `a - b` for `a >= b`.
    pub fn sub(a: &str, b: &str) -> String {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        let mut out = Vec::with_capacity(a.len());
        let (mut i, mut j, mut borrow) = (a.len(), b.len(), 0i8);
        while i > 0 {
            i -= 1;
            let mut d = (a[i] - b'0') as i8 - borrow;
            if j > 0 {
                j -= 1;
                d -= (b[j] - b'0') as i8;
            }
            borrow = if d < 0 {
                d += 10;
                1
            } else {
                0
            };
            out.push(b'0' + d as u8);
        }
        out.reverse();
        trim(String::from_utf8(out).unwrap_or_default())
    }

    pub fn mul(a: &str, b: &str) -> String {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        let mut acc = vec![0u32; a.len() + b.len()];
        for (i, x) in a.iter().enumerate().rev() {
            for (j, y) in b.iter().enumerate().rev() {
                acc[i + j + 1] += ((x - b'0') as u32) * ((y - b'0') as u32);
            }
        }
        for k in (1..acc.len()).rev() {
            let c = acc[k] / 10;
            acc[k] %= 10;
            acc[k - 1] += c;
        }
        trim(acc.iter().map(|d| char::from(b'0' + *d as u8)).collect())
    }

    /// Quotient and remainder by long division.
    pub fn divmod(a: &str, b: &str) -> (String, String) {
        let mut q = String::with_capacity(a.len());
        let mut r = String::from("0");
        for c in a.chars() {
            r = trim(format!("{r}{c}"));
            let mut d = 0;
            while cmp(&r, b) != Ordering::Less {
                r = sub(&r, b);
                d += 1;
            }
            q.push(char::from(b'0' + d));
        }
        (trim(q), r)
    }
}

/// `java.math.RoundingMode` values H2's value conversions use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    Down,
    HalfUp,
    HalfDown,
    /// `RoundingMode.FLOOR`.
    Floor,
    /// `RoundingMode.CEILING`.
    Ceiling,
}

/// The two magnitudes' digit strings at a common scale.
fn align(a: &BigDecimal, b: &BigDecimal) -> (String, String) {
    let scale = a.scale.max(b.scale);
    let pad = |x: &BigDecimal| {
        let mut s = x.digits.clone();
        for _ in 0..(scale - x.scale) {
            s.push('0');
        }
        let t = s.trim_start_matches('0');
        if t.is_empty() { "0".to_string() } else { t.to_string() }
    };
    (pad(a), pad(b))
}

/// `Float.toString(f)`.
pub fn java_float_to_string(f: f32) -> String {
    if !f.is_finite() || f == 0.0 {
        return java_double_to_string(f as f64);
    }
    layout(f < 0.0, f.abs() as f64, &format!("{:e}", f.abs()))
}

/// `Double.toString(d)` (shortest round-trip digits, Java's layout).
pub fn java_double_to_string(d: f64) -> String {
    if d.is_nan() {
        return "NaN".into();
    }
    if d.is_infinite() {
        return if d > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if d == 0.0 {
        return if d.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    layout(d < 0.0, d.abs(), &format!("{:e}", d.abs()))
}

fn layout(negative: bool, a: f64, e: &str) -> String {
    let (mantissa, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if (1e-3..1e7).contains(&a) {
        if exp >= 0 {
            let int_len = exp as usize + 1;
            if digits.len() <= int_len {
                out.push_str(&digits);
                for _ in digits.len()..int_len {
                    out.push('0');
                }
                out.push_str(".0");
            } else {
                out.push_str(&digits[..int_len]);
                out.push('.');
                out.push_str(&digits[int_len..]);
            }
        } else {
            out.push_str("0.");
            for _ in 0..(-exp - 1) {
                out.push('0');
            }
            out.push_str(&digits);
        }
    } else {
        out.push_str(&digits[..1]);
        out.push('.');
        if digits.len() > 1 {
            out.push_str(&digits[1..]);
        } else {
            out.push('0');
        }
        out.push('E');
        out.push_str(&exp.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::BigDecimal;

    fn bd(s: &str) -> BigDecimal {
        BigDecimal::parse(s).unwrap()
    }

    /// `BigInteger.toByteArray()`: minimal big-endian two's complement.
    #[test]
    fn unscaled_bytes_are_java_big_integer_bytes() {
        for (s, bytes) in [
            ("0", vec![0x00]),
            ("1", vec![0x01]),
            ("127", vec![0x7f]),
            ("128", vec![0x00, 0x80]),
            ("255", vec![0x00, 0xff]),
            ("256", vec![0x01, 0x00]),
            ("-1", vec![0xff]),
            ("-128", vec![0x80]),
            ("-129", vec![0xff, 0x7f]),
            ("-256", vec![0xff, 0x00]),
            ("4294967296", vec![0x01, 0x00, 0x00, 0x00, 0x00]),
            ("1000000000", vec![0x3b, 0x9a, 0xca, 0x00]),
            ("-9223372036854775808", vec![0x80, 0, 0, 0, 0, 0, 0, 0]),
            ("18446744073709551615", vec![0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
        ] {
            assert_eq!(bd(s).unscaled_bytes(), bytes, "{s}");
            let back = BigDecimal::from_unscaled_bytes(&bytes, 0);
            assert_eq!(back, bd(s), "{s} back");
        }
    }

    /// Values of every length up to a few limbs, both signs, survive the round trip through bytes.
    #[test]
    fn unscaled_bytes_round_trip() {
        let mut digits = String::new();
        for i in 0..120u32 {
            digits.push(char::from(b'0' + ((i * 7 + 3) % 10) as u8));
            for (sign, scale) in [("", 0), ("-", 3)] {
                let s = format!("{sign}{}", digits.trim_start_matches('0'));
                if s == sign {
                    continue;
                }
                let v = BigDecimal { scale, ..bd(&s) };
                assert_eq!(BigDecimal::from_unscaled_bytes(&v.unscaled_bytes(), scale), v, "{s}");
            }
        }
        for s in ["9".repeat(100), format!("1{}", "0".repeat(99)), format!("-1{}", "0".repeat(99))] {
            let v = bd(&s);
            assert_eq!(BigDecimal::from_unscaled_bytes(&v.unscaled_bytes(), 0), v, "{s}");
        }
    }

    /// Powers of two have an obvious byte form, so long values are checked against something other than the inverse.
    #[test]
    fn powers_of_two_are_a_one_bit_and_zero_bytes() {
        let mut decimal = vec![1u8]; // little-endian decimal digits of 2^k
        for k in 1..=2000usize {
            let mut carry = 0;
            for d in decimal.iter_mut() {
                let v = *d * 2 + carry;
                *d = v % 10;
                carry = v / 10;
            }
            if carry > 0 {
                decimal.push(carry);
            }
            if k % 97 != 0 && k % 8 != 7 {
                continue;
            }
            let s: String = decimal.iter().rev().map(|d| char::from(b'0' + d)).collect();
            let mut bytes = vec![0u8; k / 8 + 1];
            bytes[0] = 1 << (k % 8);
            if k % 8 == 7 {
                bytes.insert(0, 0);
            }
            assert_eq!(bd(&s).unscaled_bytes(), bytes, "2^{k}");
            assert_eq!(BigDecimal::from_unscaled_bytes(&bytes, 0), bd(&s), "2^{k} back");
            let mut negative = bytes.clone();
            if k % 8 == 7 {
                negative.remove(0);
            } else {
                negative[0] = (!0u8) << (k % 8);
            }
            assert_eq!(bd(&format!("-{s}")).unscaled_bytes(), negative, "-2^{k}");
            assert_eq!(BigDecimal::from_unscaled_bytes(&negative, 0), bd(&format!("-{s}")), "-2^{k} back");
        }
    }
}
