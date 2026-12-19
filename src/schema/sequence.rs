//! `org.h2.schema.Sequence` and the bounds of `org.h2.command.ddl.SequenceOptions`.

use super::schema_object_sql;
use crate::message::{self, DbException};
use crate::value::Value;
use crate::value::type_info::{TypeInfo, vt};

type R<T> = Result<T, DbException>;

/// `Sequence.DEFAULT_CACHE_SIZE`.
pub const DEFAULT_CACHE_SIZE: i64 = 32;

/// `Sequence.Cycle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cycle {
    Cycle,
    NoCycle,
    Exhausted,
}

/// The options of CREATE / ALTER SEQUENCE once their expressions are evaluated (`null`: not given).
#[derive(Clone, Debug, Default)]
pub struct SequenceOptions {
    pub data_type: Option<TypeInfo>,
    pub start: Option<i64>,
    /// `RESTART` without `WITH`: the start value.
    pub restart_default: bool,
    pub restart: Option<i64>,
    pub increment: Option<i64>,
    /// `Some(None)`: `NO MINVALUE` (`ValueExpression.NULL`).
    pub min_value: Option<Option<i64>>,
    pub max_value: Option<Option<i64>>,
    pub cycle: Option<Cycle>,
    pub cache: Option<i64>,
}

/// `SequenceOptions.getBounds(dataType)`.
pub fn bounds(t: &TypeInfo) -> R<(i64, i64)> {
    Ok(match t.value_type {
        vt::TINYINT => (i8::MIN as i64, i8::MAX as i64),
        vt::SMALLINT => (i16::MIN as i64, i16::MAX as i64),
        vt::INTEGER => (i32::MIN as i64, i32::MAX as i64),
        vt::BIGINT => (i64::MIN, i64::MAX),
        vt::REAL => (-0x100_0000, 0x100_0000),
        vt::DOUBLE => (-0x20_0000_0000_0000, 0x20_0000_0000_0000),
        vt::NUMERIC => {
            if t.get_scale() != 0 {
                return Err(DbException::unsupported(&t.sql()));
            }
            let p = t.get_precision() - t.get_scale() as i64;
            if p <= 0 {
                return Err(DbException::unsupported(&t.sql()));
            } else if p > 18 {
                (i64::MIN, i64::MAX)
            } else {
                let mut max = 10i64;
                for _ in 1..p {
                    max *= 10;
                }
                max -= 1;
                (-max, max)
            }
        }
        vt::DECFLOAT => {
            let p = t.get_precision();
            if p > 18 {
                (i64::MIN, i64::MAX)
            } else {
                let mut max = 10i64;
                for _ in 1..p {
                    max *= 10;
                }
                (-max, max)
            }
        }
        _ => return Err(DbException::unsupported(&t.sql())),
    })
}

/// `SequenceOptions.check(value)`.
pub fn check(value: Option<i64>, b: (i64, i64)) -> R<Option<i64>> {
    if let Some(v) = value {
        if v < b.0 || v > b.1 {
            return Err(DbException::get(message::NUMERIC_VALUE_OUT_OF_RANGE_1, &[&v.to_string()]));
        }
    }
    Ok(value)
}

/// `Sequence.getDefaultMinValue(startValue, increment, bounds)`.
pub fn default_min_value(start: Option<i64>, increment: i64, b: (i64, i64)) -> i64 {
    let mut v = if increment >= 0 { 1 } else { b.0 };
    if let Some(s) = start {
        if increment >= 0 && s < v {
            v = s;
        }
    }
    v
}

/// `Sequence.getDefaultMaxValue(startValue, increment, bounds)`.
pub fn default_max_value(start: Option<i64>, increment: i64, b: (i64, i64)) -> i64 {
    let mut v = if increment >= 0 { b.1 } else { -1 };
    if let Some(s) = start {
        if increment < 0 && s > v {
            v = s;
        }
    }
    v
}

fn max_cache_size(mut range: i64, increment: i64) -> i64 {
    if increment > 0 {
        if range < 0 {
            range = i64::MAX;
        } else {
            range = range.wrapping_add(increment);
            if range < 0 {
                range = i64::MAX;
            }
        }
    } else {
        range = range.wrapping_neg();
        if range > 0 {
            range = i64::MIN;
        } else {
            range = range.wrapping_add(increment);
            if range >= 0 {
                range = i64::MIN;
            }
        }
    }
    range.wrapping_div(increment)
}

/// `org.h2.schema.Sequence`.
#[derive(Clone, Debug)]
pub struct Sequence {
    pub id: i32,
    pub schema: String,
    pub name: String,
    pub data_type: TypeInfo,
    pub base_value: i64,
    pub margin: i64,
    pub increment: i64,
    pub cache_size: i64,
    pub start_value: i64,
    pub min_value: i64,
    pub max_value: i64,
    pub cycle: Cycle,
    pub belongs_to_table: bool,
    pub write_with_margin: bool,
    pub comment: Option<String>,
}

impl Sequence {
    /// `new Sequence(session, schema, id, name, options, belongsToTable)`; `decimal_sequences` is the mode's.
    pub fn new(
        schema: &str,
        id: i32,
        name: &str,
        options: &SequenceOptions,
        belongs_to_table: bool,
        decimal_sequences: bool,
    ) -> R<Sequence> {
        let data_type = options.data_type.clone().unwrap_or(if decimal_sequences {
            TypeInfo::get(vt::NUMERIC, 19, 0, None)
        } else {
            TypeInfo::BIGINT
        });
        let b = bounds(&data_type)?;
        let increment = check(options.increment, b)?.unwrap_or(1);
        let start = check(options.start, b)?;
        let min = check(options.min_value.flatten(), b)?;
        let max = check(options.max_value.flatten(), b)?;
        let min_value = min.unwrap_or_else(|| default_min_value(start, increment, b));
        let max_value = max.unwrap_or_else(|| default_max_value(start, increment, b));
        let start_value = start.unwrap_or(if increment >= 0 { min_value } else { max_value });
        let restart = check(if options.restart_default { Some(start_value) } else { options.restart }, b)?;
        let mut base_value = restart.unwrap_or(start_value);
        let (cache_size, may_adjust) = match options.cache {
            Some(c) => (c, false),
            None => (DEFAULT_CACHE_SIZE, true),
        };
        let mut s = Sequence {
            id,
            schema: schema.to_string(),
            name: name.to_string(),
            data_type,
            base_value: 0,
            margin: 0,
            increment,
            cache_size: 0,
            start_value,
            min_value,
            max_value,
            cycle: Cycle::NoCycle,
            belongs_to_table,
            write_with_margin: false,
            comment: None,
        };
        let cache_size =
            s.check_options(base_value, start_value, min_value, max_value, increment, cache_size, may_adjust)?;
        let cycle = match options.cycle {
            None => Cycle::NoCycle,
            Some(Cycle::Exhausted) => {
                base_value = start_value;
                Cycle::Exhausted
            }
            Some(c) => c,
        };
        s.base_value = base_value;
        s.margin = base_value;
        s.cache_size = cache_size;
        s.cycle = cycle;
        Ok(s)
    }

    /// `modify(baseValue, startValue, minValue, maxValue, increment, cycle, cacheSize)`.
    #[allow(clippy::too_many_arguments)]
    pub fn modify(
        &mut self,
        base_value: Option<i64>,
        start_value: Option<i64>,
        min_value: Option<i64>,
        max_value: Option<i64>,
        increment: Option<i64>,
        cycle: Option<Cycle>,
        cache_size: Option<i64>,
    ) -> R<()> {
        let mut base = base_value.unwrap_or(self.base_value);
        let start = start_value.unwrap_or(self.start_value);
        let min = min_value.unwrap_or(self.min_value);
        let max = max_value.unwrap_or(self.max_value);
        let inc = increment.unwrap_or(self.increment);
        let (cache, may_adjust) = match cache_size {
            Some(c) => (c, false),
            None => (self.cache_size, true),
        };
        let cache = self.check_options(base, start, min, max, inc, cache, may_adjust)?;
        let cycle = match cycle {
            None => {
                if self.cycle == Cycle::Exhausted && base_value.is_some() {
                    Cycle::NoCycle
                } else {
                    self.cycle
                }
            }
            Some(Cycle::Exhausted) => {
                base = start;
                Cycle::Exhausted
            }
            Some(c) => c,
        };
        self.base_value = base;
        self.margin = base;
        self.start_value = start;
        self.min_value = min;
        self.max_value = max;
        self.increment = inc;
        self.cache_size = cache;
        self.cycle = cycle;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn check_options(
        &self,
        base: i64,
        start: i64,
        min: i64,
        max: i64,
        increment: i64,
        cache_size: i64,
        may_adjust: bool,
    ) -> R<i64> {
        if min <= base && base <= max && min <= start && start <= max && min < max && increment != 0 {
            let range = max.wrapping_sub(min);
            if increment.unsigned_abs() <= range as u64 && cache_size >= 0 {
                if cache_size <= 1 {
                    return Ok(1);
                }
                let max_cache = max_cache_size(range, increment);
                if cache_size <= max_cache {
                    return Ok(cache_size);
                }
                if may_adjust {
                    return Ok(max_cache);
                }
            }
        }
        Err(DbException::get(
            message::SEQUENCE_ATTRIBUTES_INVALID_7,
            &[
                &self.name,
                &base.to_string(),
                &start.to_string(),
                &min.to_string(),
                &max.to_string(),
                &increment.to_string(),
                &cache_size.to_string(),
            ],
        ))
    }

    pub fn sql(&self) -> String {
        schema_object_sql(&self.schema, &self.name)
    }

    /// `getCreateSQL()`.
    pub fn get_create_sql(&self) -> String {
        let mut b = format!("CREATE SEQUENCE {}", self.sql());
        if self.data_type.value_type != vt::BIGINT {
            b.push_str(" AS ");
            self.data_type.get_sql(&mut b);
        }
        b.push(' ');
        b.push_str(&self.options_sql(if self.write_with_margin { self.margin } else { self.base_value }));
        if self.belongs_to_table {
            b.push_str(" BELONGS_TO_TABLE");
        }
        b
    }

    /// `getSequenceOptionsSQL(builder)`.
    pub fn sequence_options_sql(&self) -> String {
        self.options_sql(self.base_value)
    }

    fn options_sql(&self, value: i64) -> String {
        let mut b = format!("START WITH {}", self.start_value);
        if value != self.start_value && self.cycle != Cycle::Exhausted {
            b.push_str(&format!(" RESTART WITH {value}"));
        }
        if self.increment != 1 {
            b.push_str(&format!(" INCREMENT BY {}", self.increment));
        }
        let bnds = bounds(&self.data_type).unwrap_or((i64::MIN, i64::MAX));
        if self.min_value != default_min_value(Some(value), self.increment, bnds) {
            b.push_str(&format!(" MINVALUE {}", self.min_value));
        }
        if self.max_value != default_max_value(Some(value), self.increment, bnds) {
            b.push_str(&format!(" MAXVALUE {}", self.max_value));
        }
        match self.cycle {
            Cycle::Cycle => b.push_str(" CYCLE"),
            Cycle::Exhausted => b.push_str(" EXHAUSTED"),
            Cycle::NoCycle => {}
        }
        if self.cache_size != DEFAULT_CACHE_SIZE {
            if self.cache_size == 1 {
                b.push_str(" NO CACHE");
            } else if self.cache_size > DEFAULT_CACHE_SIZE
                || self.cache_size != max_cache_size(self.max_value.wrapping_sub(self.min_value), self.increment)
            {
                b.push_str(&format!(" CACHE {}", self.cache_size));
            }
        }
        b
    }

    /// `getNext(session)` before the cast: the value and whether the sequence must be flushed.
    pub fn next(&mut self) -> R<(i64, bool)> {
        if self.cycle == Cycle::Exhausted {
            return Err(DbException::get(message::SEQUENCE_EXHAUSTED, &[&self.name]));
        }
        let result = self.base_value;
        let new_base = result.wrapping_add(self.increment);
        let needs_flush = if self.increment > 0 { self.increment_to(result, new_base) } else { self.decrement_to(result, new_base) };
        Ok((result, needs_flush))
    }

    fn increment_to(&mut self, old_base: i64, mut new_base: i64) -> bool {
        let mut needs_flush = false;
        if new_base > self.max_value || (!old_base & new_base) < 0 {
            new_base = self.min_value;
            needs_flush = true;
            if self.cycle == Cycle::Cycle {
                self.margin = new_base.wrapping_add(self.increment.wrapping_mul(self.cache_size.wrapping_sub(1)));
            } else {
                self.margin = new_base;
                self.cycle = Cycle::Exhausted;
            }
        } else if new_base > self.margin {
            let mut new_margin = new_base.wrapping_add(self.increment.wrapping_mul(self.cache_size.wrapping_sub(1)));
            if new_margin > self.max_value || (!new_base & new_margin) < 0 {
                new_margin = new_base;
            }
            self.margin = new_margin;
            needs_flush = true;
        }
        self.base_value = new_base;
        needs_flush
    }

    fn decrement_to(&mut self, old_base: i64, mut new_base: i64) -> bool {
        let mut needs_flush = false;
        if new_base < self.min_value || (old_base & !new_base) < 0 {
            new_base = self.max_value;
            needs_flush = true;
            if self.cycle == Cycle::Cycle {
                self.margin = new_base.wrapping_add(self.increment.wrapping_mul(self.cache_size.wrapping_sub(1)));
            } else {
                self.margin = new_base;
                self.cycle = Cycle::Exhausted;
            }
        } else if new_base < self.margin {
            let mut new_margin = new_base.wrapping_add(self.increment.wrapping_mul(self.cache_size.wrapping_sub(1)));
            if new_margin < self.min_value || (new_base & !new_margin) < 0 {
                new_margin = new_base;
            }
            self.margin = new_margin;
            needs_flush = true;
        }
        self.base_value = new_base;
        needs_flush
    }

    /// `getCurrentValue()`.
    pub fn current_value(&self) -> i64 {
        self.base_value.wrapping_sub(self.increment)
    }

    /// `getEffectivePrecision()`.
    pub fn effective_precision(&self) -> i64 {
        let t = &self.data_type;
        match t.value_type {
            vt::NUMERIC => {
                let p = t.get_precision();
                let s = t.get_scale() as i64;
                if p - s > 19 { 19 + s } else { p }
            }
            vt::DECFLOAT => t.get_precision().min(19),
            _ => t.get_precision(),
        }
    }

    /// `ValueBigint.get(v).castTo(dataType, session)`.
    pub fn cast(&self, v: i64) -> R<Value> {
        crate::value::ops::convert_to(&Value::Bigint(v), &self.data_type, crate::value::ops::Conversion::Cast, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_create_sql() {
        let s = Sequence::new("PUBLIC", 3, "SEQ", &SequenceOptions::default(), false, false).unwrap();
        assert_eq!((s.start_value, s.min_value, s.max_value, s.cache_size), (1, 1, i64::MAX, 32));
        assert_eq!(s.get_create_sql(), "CREATE SEQUENCE \"PUBLIC\".\"SEQ\" START WITH 1");
        let o = SequenceOptions { increment: Some(-1), cache: Some(1), ..SequenceOptions::default() };
        let s = Sequence::new("PUBLIC", 3, "S", &o, false, false).unwrap();
        assert_eq!(s.get_create_sql(), "CREATE SEQUENCE \"PUBLIC\".\"S\" START WITH -1 INCREMENT BY -1 NO CACHE");
    }

    #[test]
    fn next_values_flush_at_the_margin() {
        let mut s = Sequence::new("PUBLIC", 3, "SEQ", &SequenceOptions::default(), false, false).unwrap();
        assert_eq!(s.next().unwrap(), (1, true));
        assert_eq!(s.margin, 33);
        assert_eq!(s.next().unwrap(), (2, false));
        assert_eq!(s.current_value(), 2);
    }
}
