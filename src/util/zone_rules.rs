//! `java.time.zone.ZoneRules` for region time zones, read from the system time zone database (TZif files under
//! `/usr/share/zoneinfo`, RFC 8536) with the POSIX TZ rule of the file's footer for instants after the last
//! transition. The JDK carries its own copy of the same IANA database.

use std::sync::Arc;

/// A POSIX TZ rule date (`Mm.w.d`, `Jn` or `n`) and the local time of the change, in seconds.
#[derive(Clone, Debug, PartialEq)]
enum RuleDate {
    /// Month 1..=12, week 1..=5 (5 = last), weekday 0..=6 (Sunday = 0).
    MonthWeekDay(u32, u32, u32),
    /// Julian day 1..=365, February 29 never counted.
    Julian(u32),
    /// Zero-based day of the year 0..=365, February 29 counted.
    Zero(u32),
}

#[derive(Clone, Debug, PartialEq)]
struct PosixRule {
    std_offset: i32,
    /// The daylight saving offset and the start and end of daylight saving time (local times).
    dst: Option<(i32, RuleDate, i32, RuleDate, i32)>,
}

/// The rules of one region time zone.
#[derive(Clone, Debug, PartialEq)]
pub struct ZoneRules {
    pub id: String,
    /// Transition instants (epoch seconds) and the offset in effect from each.
    transitions: Vec<(i64, i32)>,
    /// Whether each transition starts daylight saving time (the TZif `isdst` flag of its local time type).
    transition_dst: Vec<bool>,
    /// The offset before the first transition.
    initial_offset: i32,
    initial_dst: bool,
    footer: Option<PosixRule>,
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    // days since 1970-01-01 of a proleptic Gregorian date
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn is_leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
    }
}

fn year_of_epoch_day(day: i64) -> i64 {
    let z = day + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 { y + 1 } else { y }
}

impl RuleDate {
    /// The epoch day of this rule date in `year`.
    fn epoch_day(&self, year: i64) -> i64 {
        match *self {
            RuleDate::MonthWeekDay(m, w, d) => {
                let first = days_from_civil(year, m, 1);
                // 1970-01-01 was a Thursday (4)
                let wd_first = (first + 4).rem_euclid(7) as u32;
                let mut day = 1 + (d + 7 - wd_first) % 7 + (w - 1) * 7;
                let dim = days_in_month(year, m);
                while day > dim {
                    day -= 7;
                }
                first + day as i64 - 1
            }
            RuleDate::Julian(n) => {
                let mut day = n as i64 - 1;
                if is_leap(year) && n >= 60 {
                    day += 1;
                }
                days_from_civil(year, 1, 1) + day
            }
            RuleDate::Zero(n) => days_from_civil(year, 1, 1) + n as i64,
        }
    }
}

impl PosixRule {
    fn offset_at(&self, epoch: i64) -> i32 {
        self.state_at(epoch).0
    }

    /// The offset in effect and whether it is daylight saving time.
    fn state_at(&self, epoch: i64) -> (i32, bool) {
        let Some((dst_offset, start, start_time, end, end_time)) = &self.dst else { return (self.std_offset, false) };
        let year = year_of_epoch_day((epoch + self.std_offset as i64).div_euclid(86_400));
        let s = start.epoch_day(year) * 86_400 + *start_time as i64 - self.std_offset as i64;
        let e = end.epoch_day(year) * 86_400 + *end_time as i64 - *dst_offset as i64;
        let dst = if s < e { epoch >= s && epoch < e } else { !(epoch >= e && epoch < s) };
        // a negative save (tzdata's main form of Europe/Dublin: `IST-1GMT0,...`) is the JDK's standard time, and
        // the rule's standard time its daylight saving time (see `java_dst`)
        let negative = *dst_offset < self.std_offset;
        if dst { (*dst_offset, !negative) } else { (self.std_offset, negative) }
    }

    /// `std offset [dst [offset] [,start[/time],end[/time]]]`.
    fn parse(s: &str) -> Option<PosixRule> {
        let b = s.as_bytes();
        let mut i = 0;
        fn name(b: &[u8], i: &mut usize) -> Option<()> {
            if *i < b.len() && b[*i] == b'<' {
                while *i < b.len() && b[*i] != b'>' {
                    *i += 1;
                }
                if *i >= b.len() {
                    return None;
                }
                *i += 1;
            } else {
                let start = *i;
                while *i < b.len() && b[*i].is_ascii_alphabetic() {
                    *i += 1;
                }
                if *i - start < 3 {
                    return None;
                }
            }
            Some(())
        }
        // [+-]hh[:mm[:ss]] as seconds
        fn time(b: &[u8], i: &mut usize) -> Option<i32> {
            let mut neg = false;
            if *i < b.len() && (b[*i] == b'+' || b[*i] == b'-') {
                neg = b[*i] == b'-';
                *i += 1;
            }
            let mut parts = [0i32; 3];
            for (k, p) in parts.iter_mut().enumerate() {
                if k > 0 {
                    if *i < b.len() && b[*i] == b':' {
                        *i += 1;
                    } else {
                        break;
                    }
                }
                let start = *i;
                while *i < b.len() && b[*i].is_ascii_digit() {
                    *p = *p * 10 + (b[*i] - b'0') as i32;
                    *i += 1;
                }
                if *i == start {
                    return None;
                }
            }
            let v = parts[0] * 3600 + parts[1] * 60 + parts[2];
            Some(if neg { -v } else { v })
        }
        fn number(b: &[u8], i: &mut usize) -> Option<u32> {
            let start = *i;
            let mut v = 0u32;
            while *i < b.len() && b[*i].is_ascii_digit() {
                v = v * 10 + (b[*i] - b'0') as u32;
                *i += 1;
            }
            if *i == start { None } else { Some(v) }
        }
        fn date(b: &[u8], i: &mut usize) -> Option<(RuleDate, i32)> {
            let d = if b.get(*i) == Some(&b'M') {
                *i += 1;
                let m = number(b, i)?;
                if b.get(*i) != Some(&b'.') {
                    return None;
                }
                *i += 1;
                let w = number(b, i)?;
                if b.get(*i) != Some(&b'.') {
                    return None;
                }
                *i += 1;
                let d = number(b, i)?;
                if !(1..=12).contains(&m) || !(1..=5).contains(&w) || d > 6 {
                    return None;
                }
                RuleDate::MonthWeekDay(m, w, d)
            } else if b.get(*i) == Some(&b'J') {
                *i += 1;
                RuleDate::Julian(number(b, i)?)
            } else {
                RuleDate::Zero(number(b, i)?)
            };
            let t = if b.get(*i) == Some(&b'/') {
                *i += 1;
                time(b, i)?
            } else {
                7200
            };
            Some((d, t))
        }
        name(b, &mut i)?;
        let std_offset = -time(b, &mut i)?;
        if i == b.len() {
            return Some(PosixRule { std_offset, dst: None });
        }
        name(b, &mut i)?;
        let dst_offset = if i < b.len() && b[i] != b',' { -time(b, &mut i)? } else { std_offset + 3600 };
        if b.get(i) != Some(&b',') {
            // no rule: POSIX leaves it implementation-defined; the US rules are the usual default
            return Some(PosixRule {
                std_offset,
                dst: Some((dst_offset, RuleDate::MonthWeekDay(3, 2, 0), 7200, RuleDate::MonthWeekDay(11, 1, 0), 7200)),
            });
        }
        i += 1;
        let (start, start_time) = date(b, &mut i)?;
        if b.get(i) != Some(&b',') {
            return None;
        }
        i += 1;
        let (end, end_time) = date(b, &mut i)?;
        if i != b.len() {
            return None;
        }
        Some(PosixRule { std_offset, dst: Some((dst_offset, start, start_time, end, end_time)) })
    }
}

/// The JDK's `isDaylightSavings` of each transition, from the TZif `isdst` flags. The JDK states every save as
/// positive: where tzdata's main form has a negative save (Europe/Dublin since 1971, Africa/Windhoek 1994-2017,
/// Africa/Casablanca and Africa/El_Aaiun since 2019, Europe/Prague's winter of 1946-47), the lower offset is its
/// standard time, and, inside a recurring negative regime, the higher one is daylight saving time. Systems whose
/// tzdata is built in the rearguard form (macOS) carry no negative save, and this leaves their flags as they are.
///
/// An `isdst` transition saves negatively when its offset is below that of the standard time around it (the
/// nearest standard-time transitions before and after it). The standard-time transition next to a negative save
/// is daylight saving time only when that save recurs (the nearest other `isdst` transition on either side is
/// negative too): Prague's single negative winter left the CET around it standard time, Dublin's yearly one made
/// its IST summers daylight saving time. Checked against Java 21 for every zone of Debian's tzdata 2026b.
fn java_dst(transitions: &[(i64, i32)], isdst: &[bool], initial_offset: i32) -> Vec<bool> {
    let n = transitions.len();
    let offset = |i: usize| transitions[i].1;
    let nearest = |i: usize, back: bool, want: bool| -> Option<usize> {
        if back { (0..i).rev().find(|&j| isdst[j] == want) } else { (i + 1..n).find(|&j| isdst[j] == want) }
    };
    let negative: Vec<bool> = (0..n)
        .map(|i| {
            if !isdst[i] {
                return false;
            }
            let before = nearest(i, true, false).map_or(initial_offset, offset);
            let after = nearest(i, false, false).map_or(before, offset);
            offset(i) < before && offset(i) < after
        })
        .collect();
    let recurring: Vec<bool> = (0..n)
        .map(|i| {
            negative[i]
                && (nearest(i, true, true).is_some_and(|j| negative[j])
                    || nearest(i, false, true).is_some_and(|j| negative[j]))
        })
        .collect();
    (0..n)
        .map(|i| if isdst[i] { !negative[i] } else { (i + 1 < n && recurring[i + 1]) || (i > 0 && recurring[i - 1]) })
        .collect()
}

fn be_i32(b: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be_i64(b: &[u8], at: usize) -> Option<i64> {
    Some(i64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// The `SystemV/*` zones of the JDK's tz database, generated from Java's `ZoneRules` (tzdata dropped them in 2020b, so
/// neither macOS nor Debian ships them; the JDK, and so H2, always has them).
const SYSTEM_V: [(&str, &[u8]); 13] = [
    ("AST4", include_bytes!("systemv/AST4.tzif")),
    ("AST4ADT", include_bytes!("systemv/AST4ADT.tzif")),
    ("CST6", include_bytes!("systemv/CST6.tzif")),
    ("CST6CDT", include_bytes!("systemv/CST6CDT.tzif")),
    ("EST5", include_bytes!("systemv/EST5.tzif")),
    ("EST5EDT", include_bytes!("systemv/EST5EDT.tzif")),
    ("HST10", include_bytes!("systemv/HST10.tzif")),
    ("MST7", include_bytes!("systemv/MST7.tzif")),
    ("MST7MDT", include_bytes!("systemv/MST7MDT.tzif")),
    ("PST8", include_bytes!("systemv/PST8.tzif")),
    ("PST8PDT", include_bytes!("systemv/PST8PDT.tzif")),
    ("YST9", include_bytes!("systemv/YST9.tzif")),
    ("YST9YDT", include_bytes!("systemv/YST9YDT.tzif")),
];

impl ZoneRules {
    /// Parses a TZif file.
    pub fn parse(id: &str, b: &[u8]) -> Option<ZoneRules> {
        if b.get(0..4)? != b"TZif" {
            return None;
        }
        let version = b[4];
        let counts = |at: usize| -> Option<[usize; 6]> {
            let mut c = [0usize; 6];
            for (k, x) in c.iter_mut().enumerate() {
                *x = be_i32(b, at + 20 + k * 4)? as usize;
            }
            Some(c)
        };
        let c1 = counts(0)?;
        let v1_len = c1[3] * 4 + c1[3] + c1[4] * 6 + c1[5] + c1[2] * 8 + c1[1] + c1[0];
        let (base, c, time_size) = if version >= b'2' {
            let at = 44 + v1_len;
            (at, counts(at)?, 8)
        } else {
            (0, c1, 4)
        };
        let [isut, isstd, leap, timecnt, typecnt, charcnt] = c;
        let mut p = base + 44;
        let mut times = Vec::with_capacity(timecnt);
        for k in 0..timecnt {
            times.push(if time_size == 8 { be_i64(b, p + k * 8)? } else { be_i32(b, p + k * 4)? as i64 });
        }
        p += timecnt * time_size;
        let idx: Vec<u8> = b.get(p..p + timecnt)?.to_vec();
        p += timecnt;
        let mut types = Vec::with_capacity(typecnt);
        let mut type_dst = Vec::with_capacity(typecnt);
        for k in 0..typecnt {
            types.push(be_i32(b, p + k * 6)?);
            type_dst.push(*b.get(p + k * 6 + 4)? != 0);
        }
        p += typecnt * 6 + charcnt + leap * (time_size + 4) + isstd + isut;
        let footer = if version >= b'2' {
            let rest = b.get(p..)?;
            let text = std::str::from_utf8(rest).ok()?.trim_matches('\n');
            if text.is_empty() { None } else { PosixRule::parse(text) }
        } else {
            None
        };
        let transitions: Vec<(i64, i32)> =
            times.iter().zip(&idx).map(|(t, i)| (*t, types.get(*i as usize).copied().unwrap_or(0))).collect();
        let isdst: Vec<bool> = idx.iter().map(|i| type_dst.get(*i as usize).copied().unwrap_or(false)).collect();
        let initial_offset = types.first().copied().unwrap_or(0);
        let transition_dst = java_dst(&transitions, &isdst, initial_offset);
        let initial_dst = type_dst.first().copied().unwrap_or(false);
        Some(ZoneRules { id: id.to_string(), transitions, transition_dst, initial_offset, initial_dst, footer })
    }

    /// Loads a region zone from the system database (`ZoneId.of(id)`); `None` if it does not exist.
    pub fn load(id: &str) -> Option<Arc<ZoneRules>> {
        if id.is_empty()
            || id.starts_with('/')
            || id.split('/').any(|p| p.is_empty() || p == "." || p == "..")
            || !id.chars().all(|c| c.is_ascii_alphanumeric() || "/_-+".contains(c))
        {
            return None;
        }
        if let Some(name) = id.strip_prefix("SystemV/") {
            return SYSTEM_V.iter().find(|(n, _)| *n == name).and_then(|(_, b)| ZoneRules::parse(id, b)).map(Arc::new);
        }
        for dir in ["/usr/share/zoneinfo", "/var/db/timezone/zoneinfo", "/usr/lib/zoneinfo"] {
            if let Ok(b) = std::fs::read(format!("{dir}/{id}")) {
                return ZoneRules::parse(id, &b).map(Arc::new);
            }
        }
        None
    }

    /// The system default zone (`ZoneId.systemDefault()`): `TZ`, else `/etc/localtime`, else UTC.
    pub fn system_default() -> Option<Arc<ZoneRules>> {
        if let Ok(tz) = std::env::var("TZ") {
            let tz = tz.trim_start_matches(':');
            if let Some(z) = ZoneRules::load(tz) {
                return Some(z);
            }
        }
        let link = std::fs::read_link("/etc/localtime").ok()?;
        let s = link.to_string_lossy().into_owned();
        let id = s.split("zoneinfo/").nth(1)?.to_string();
        if let Some(z) = ZoneRules::load(&id) {
            return Some(z);
        }
        let b = std::fs::read("/etc/localtime").ok()?;
        ZoneRules::parse(&id, &b).map(Arc::new)
    }

    /// Whether the zone has had one offset forever.
    pub fn is_fixed_offset(&self) -> bool {
        self.transitions.is_empty() && self.footer.as_ref().is_none_or(|f| f.dst.is_none())
    }

    /// `isDaylightSavings(Instant)`: from the TZif `isdst` flags and the footer rule.
    pub fn is_daylight_savings(&self, epoch: i64) -> bool {
        match self.transitions.last() {
            None => return self.footer.as_ref().map_or(self.initial_dst, |f| f.state_at(epoch).1),
            Some((t, off)) if epoch >= *t => {
                let last = *self.transition_dst.last().unwrap_or(&false);
                return match &self.footer {
                    Some(f) if f.dst.is_some() => f.state_at(epoch).1,
                    // a footer of one offset continues the last transition: the JDK keeps its flag (the +01 of
                    // Africa/Casablanca after 2087 and the CAT of Africa/Windhoek after 2017 stay daylight saving time)
                    Some(f) => last && f.std_offset == *off,
                    None => last,
                };
            }
            _ => {}
        }
        match self.transitions.binary_search_by(|(t, _)| t.cmp(&epoch)) {
            Ok(i) => self.transition_dst[i],
            Err(0) => self.initial_dst,
            Err(i) => self.transition_dst[i - 1],
        }
    }

    /// `getOffset(Instant)`.
    pub fn offset_utc(&self, epoch: i64) -> i32 {
        match self.transitions.last() {
            None => return self.footer.as_ref().map_or(self.initial_offset, |f| f.offset_at(epoch)),
            Some((t, off)) if epoch >= *t => {
                return self.footer.as_ref().map_or(*off, |f| f.offset_at(epoch));
            }
            _ => {}
        }
        match self.transitions.binary_search_by(|(t, _)| t.cmp(&epoch)) {
            Ok(i) => self.transitions[i].1,
            Err(0) => self.initial_offset,
            Err(i) => self.transitions[i - 1].1,
        }
    }

    /// `ZonedDateTime.of(localDateTime, zone).getOffset()`: in a gap the offset after the transition, in an
    /// overlap the earlier one; both are the larger of the two offsets around the transition.
    pub fn offset_local(&self, local_seconds: i64) -> i32 {
        let a = self.offset_utc(local_seconds - 86_400);
        let b = self.offset_utc(local_seconds + 86_400);
        if a == b {
            // no transition within the window (or several cancelling out): check the exact instant
            let c = self.offset_utc(local_seconds - a as i64);
            if c == a {
                return a;
            }
            let d = self.offset_utc(local_seconds - c as i64);
            return if d == c { c } else { a.max(c) };
        }
        let va = self.offset_utc(local_seconds - a as i64) == a;
        let vb = self.offset_utc(local_seconds - b as i64) == b;
        match (va, vb) {
            (true, false) => a,
            (false, true) => b,
            _ => a.max(b),
        }
    }
}
