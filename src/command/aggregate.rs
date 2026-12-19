//! `org.h2.expression.aggregate`: the per-group state of an aggregate (`AggregateData*`) and its value
//! (`Aggregate.getAggregatedValue`, `Percentile`).

use std::cmp::Ordering;

use super::query::AggDef;
use crate::engine::database::R;
use crate::expression::AggregateType as A;
use crate::message::{self, DbException};
use crate::util::big_decimal::{BigDecimal, Rounding};
use crate::value::Value;
use crate::value::ops::{self, Conversion};
use crate::value::type_info::{ExtTypeInfo, TypeInfo, vt};

/// `JavaAggregate.getInstance()` of a resolved call.
fn java_instance(j: crate::expression::JavaAggRef) -> R<Box<dyn crate::schema::user_aggregate::Aggregate>> {
    let Some((class, _)) = j.resolved else {
        return Err(DbException::get(message::GENERAL_ERROR_1, &["JavaAggregate not optimized"]));
    };
    crate::schema::user_aggregate::java_instance(class)
}

/// `Constants.MAX_STRING_LENGTH`.
const MAX_STRING_LENGTH: usize = 1_000_000;

/// An aggregate's running state for one group (or window frame).
#[derive(Default)]
pub struct Accumulator {
    pub count: i64,
    /// MIN / MAX / ANY / EVERY / bitwise aggregates, and the running SUM / AVG total.
    value: Option<Value>,
    /// Values a DISTINCT aggregate has seen, in arrival order.
    seen: Vec<Value>,
    /// Collected values with their ORDER BY keys (ARRAY_AGG, LISTAGG, ordered-set and hypothetical-set
    /// aggregates).
    items: Vec<(Value, Vec<Value>)>,
    /// The argument every row shares (PERCENTILE_* fraction, hypothetical row).
    shared: Option<Value>,
    /// Distinct values with their counts, sorted by value (MODE, HISTOGRAM).
    counts: Vec<(Value, i64)>,
    /// Welford's running mean and sum of squared deviations (`AggregateDataStdVar`).
    mean: f64,
    m2: f64,
    /// `AggregateDataCorr` / `AggregateDataCovar`.
    sum_x: f64,
    sum_y: f64,
    sum_yx: f64,
    mean_x: f64,
    mean_y: f64,
    m2x: f64,
    m2y: f64,
    /// A `JavaAggregate`'s instance (`createAggregateData()` without DISTINCT), created by the first row.
    java: std::cell::RefCell<Option<Box<dyn crate::schema::user_aggregate::Aggregate>>>,
}

fn double(v: &Value) -> R<f64> {
    crate::expression::builtin::get_double(v)
}

fn big_decimal(v: &Value) -> R<BigDecimal> {
    Ok(match v {
        Value::Numeric { unscaled, scale } | Value::Decfloat { unscaled, scale, special: 0 } => {
            BigDecimal::from_unscaled_bytes(unscaled, *scale)
        }
        Value::Double(_) | Value::Real(_) => {
            match ops::convert_to(v, &TypeInfo::get(vt::NUMERIC, -1, -1, None), Conversion::Convert, None)? {
                Value::Numeric { unscaled, scale } => BigDecimal::from_unscaled_bytes(&unscaled, scale),
                _ => BigDecimal::from_i64(0),
            }
        }
        other => BigDecimal::from_i64(ops::get_long(other)?),
    })
}

fn numeric(bd: &BigDecimal) -> Value {
    Value::Numeric { unscaled: bd.unscaled_bytes(), scale: bd.scale }
}

/// `LongDataCounter` insertion into a TreeMap ordered by the database's compare mode.
fn count_value(counts: &mut Vec<(Value, i64)>, v: Value) {
    match counts.binary_search_by(|(x, _)| crate::value::codec::compare_values(x, &v, 0).unwrap_or(Ordering::Equal)) {
        Ok(i) => counts[i].1 += 1,
        Err(i) => counts.insert(i, (v, 1)),
    }
}

impl Accumulator {
    fn welford(&mut self, x: f64) {
        self.count += 1;
        if self.count == 1 {
            self.mean = x;
            self.m2 = 0.0;
        } else {
            let delta = x - self.mean;
            self.mean += delta / self.count as f64;
            self.m2 += delta * (x - self.mean);
        }
    }

    /// `AggregateDataCorr.add` (also feeds the sums `AggregateDataCovar` reads).
    fn add_pair(&mut self, y: f64, x: f64) {
        self.sum_y += y;
        self.sum_x += x;
        self.sum_yx += y * x;
        self.count += 1;
        if self.count == 1 {
            self.mean_y = y;
            self.mean_x = x;
            self.m2x = 0.0;
            self.m2y = 0.0;
        } else {
            let n = self.count as f64;
            let delta = y - self.mean_y;
            self.mean_y += delta / n;
            self.m2y += delta * (y - self.mean_y);
            let delta = x - self.mean_x;
            self.mean_x += delta / n;
            self.m2x += delta * (x - self.mean_x);
        }
    }

    /// SUM / AVG: `AggregateDataDefault.add` (SUM) and `AggregateDataAvg.add`, the running total in the
    /// aggregate's type (AVG: the type the total is kept in).
    fn add_sum(&mut self, a: &AggDef, v: Value) -> R<()> {
        let t = sum_type_of(a);
        let v = ops::convert_to(&v, &TypeInfo::of(t.value_type), Conversion::Convert, None)?;
        // AggregateDataAvg: intervals are summed as their absolute values (BigInteger), without overflow
        let v = if a.kind == A::Avg && crate::value::interval::is_interval_type(t.value_type) {
            numeric(&BigDecimal::parse(&crate::value::interval::to_absolute(&v).to_string()).expect("integer"))
        } else {
            v
        };
        self.count += 1;
        let next = match self.value.take() {
            None => v,
            Some(acc) => add_values(&acc, &v, &t)?,
        };
        self.value = Some(next);
        Ok(())
    }

    /// `AggregateDataCollecting.setSharedArgument`: every row must pass the same argument.
    fn set_shared(&mut self, v: Value) -> R<()> {
        match &self.shared {
            None => self.shared = Some(v),
            Some(old) if *old != v => {
                return Err(DbException::get(
                    message::INVALID_VALUE_2,
                    &[
                        "Inverse distribution function argument",
                        &format!("{}<>{}", ops::get_trace_sql(old), ops::get_trace_sql(&v)),
                    ],
                ));
            }
            Some(_) => {}
        }
        Ok(())
    }

    /// `AggregateDataCollecting` with `NullCollectionMode.IGNORED` (a TreeSet when DISTINCT).
    fn collect_ignoring_nulls(&mut self, a: &AggDef, v: Value) {
        if v.is_null() {
            return;
        }
        if a.distinct && self.items.iter().any(|x| x.0 == v) {
            return;
        }
        self.items.push((v, Vec::new()));
    }

    /// `updateData`: one row's argument `v`, its ORDER BY keys and further arguments in `keys`.
    pub fn add(&mut self, a: &AggDef, v: Option<Value>, keys: Vec<Value>) -> R<()> {
        if let A::Java(j) = a.kind {
            return self.add_java(a, j, v.unwrap_or(Value::Null), keys);
        }
        let n_order = a.order.len().min(keys.len());
        let (order, extra) = keys.split_at(n_order);
        let order = order.to_vec();
        let second = extra.first().cloned().unwrap_or(Value::Null);
        let v = v.unwrap_or(Value::Null);
        match a.kind {
            A::ArrayAgg => {
                // AggregateDataCollecting (NULL values are collected); DISTINCT keeps the first of equal values
                let item = (v, order);
                if a.distinct && self.items.iter().any(|x| x.0 == item.0) {
                    return Ok(());
                }
                self.items.push(item);
            }
            A::JsonArrayagg { absent_on_null } => {
                // NullCollectionMode.EXCLUDED: a NULL row makes the result non-NULL without being collected
                self.count += 1;
                if absent_on_null && v.is_null() {
                    return Ok(());
                }
                let item = (v, order);
                if a.distinct && self.items.iter().any(|x| x.0 == item.0) {
                    return Ok(());
                }
                self.items.push(item);
            }
            A::JsonObjectagg { .. } => {
                if v.is_null() {
                    return Err(DbException::get_invalid_value("JSON_OBJECTAGG key", "NULL"));
                }
                self.items.push((Value::Row(vec![v, second]), Vec::new()));
            }
            A::Listagg => {
                if v.is_null() {
                    return Ok(());
                }
                let v = ops::convert_to(&v, &TypeInfo::VARCHAR, Conversion::Convert, None)?;
                // the separator and filter values (constants or parameters)
                if self.shared.is_none() {
                    self.shared = Some(Value::Row(extra.to_vec()));
                }
                if a.distinct && self.items.iter().any(|x| x.0 == v) {
                    return Ok(());
                }
                self.items.push((v, order));
            }
            A::CountAll => self.count += 1,
            A::Count => {
                if v.is_null() {
                    return Ok(());
                }
                if a.distinct {
                    if self.seen.contains(&v) {
                        return Ok(());
                    }
                    self.seen.push(v);
                }
                self.count += 1;
            }
            A::Max | A::Min => {
                if v.is_null() {
                    return Ok(());
                }
                let replace = match &self.value {
                    None => true,
                    Some(old) => {
                        let c = ops::compare(&v, old)?;
                        if a.kind == A::Max { c == Ordering::Greater } else { c == Ordering::Less }
                    }
                };
                if replace {
                    self.value = Some(v);
                }
            }
            A::Any | A::Every => {
                if v.is_null() {
                    return Ok(());
                }
                let b = ops::get_boolean(&ops::convert_to(&v, &TypeInfo::BOOLEAN, Conversion::Convert, None)?)?
                    .unwrap_or(false);
                let r = match &self.value {
                    None => b,
                    Some(Value::Boolean(old)) => {
                        if a.kind == A::Any {
                            *old || b
                        } else {
                            *old && b
                        }
                    }
                    Some(_) => b,
                };
                self.value = Some(Value::Boolean(r));
            }
            A::BitAnd | A::BitOr | A::BitXor | A::BitNand | A::BitNor | A::BitXnor => {
                if v.is_null() {
                    return Ok(());
                }
                if a.distinct && matches!(a.kind, A::BitXor | A::BitXnor) {
                    if self.seen.contains(&v) {
                        return Ok(());
                    }
                    self.seen.push(v.clone());
                }
                use crate::expression::builtin::{Builtin, bitwise};
                let op = match a.kind {
                    A::BitAnd | A::BitNand => Builtin::BitAnd,
                    A::BitOr | A::BitNor => Builtin::BitOr,
                    _ => Builtin::BitXor,
                };
                self.value = Some(match self.value.take() {
                    None => v,
                    Some(old) => bitwise(op, &a.type_info, &old, Some(&v))?,
                });
            }
            A::Sum | A::Avg => {
                if v.is_null() {
                    return Ok(());
                }
                if a.distinct {
                    // AggregateDataCollecting (a TreeSet), summed when the value is read
                    if !self.seen.contains(&v) {
                        self.seen.push(v);
                    }
                    return Ok(());
                }
                self.add_sum(a, v)?;
            }
            A::StddevPop | A::StddevSamp | A::VarPop | A::VarSamp => {
                if v.is_null() {
                    return Ok(());
                }
                if a.distinct {
                    if !self.seen.contains(&v) {
                        self.seen.push(v);
                    }
                    return Ok(());
                }
                self.welford(double(&v)?);
            }
            A::AnyValue => {
                if v.is_null() {
                    return Ok(());
                }
                if self.value.is_none() {
                    self.value = Some(v);
                }
            }
            A::Histogram => count_value(&mut self.counts, v),
            // AggregateDataEnvelope.add
            A::Envelope => {
                if v.is_null() {
                    return Ok(());
                }
                let g = ops::convert_to(&v, &TypeInfo::get(vt::GEOMETRY, -1, -1, None), Conversion::Convert, None)?;
                let Value::Geometry(b) = g else { return Ok(()) };
                let e = crate::util::geometry::envelope(&b).ok().flatten();
                let current = match &self.value {
                    Some(Value::Geometry(c)) => crate::util::geometry::envelope(c).ok().flatten(),
                    _ => None,
                };
                if let Some(u) = crate::util::geometry::union(current, e) {
                    self.value = Some(Value::Geometry(crate::util::geometry::envelope2wkb(u)));
                }
            }
            A::Mode => {
                let v = order.into_iter().next().unwrap_or(Value::Null);
                if !v.is_null() {
                    count_value(&mut self.counts, v);
                }
            }
            A::CovarPop | A::CovarSamp | A::Corr | A::RegrSlope | A::RegrIntercept | A::RegrR2 | A::RegrSxy => {
                if v.is_null() || second.is_null() {
                    return Ok(());
                }
                let (y, x) = (double(&v)?, double(&second)?);
                self.add_pair(y, x);
            }
            A::RegrCount | A::RegrAvgy | A::RegrSyy | A::RegrAvgx | A::RegrSxx => {
                if v.is_null() || second.is_null() {
                    return Ok(());
                }
                let x = if matches!(a.kind, A::RegrAvgx | A::RegrSxx) { second } else { v };
                match a.kind {
                    A::RegrCount => self.count += 1,
                    A::RegrAvgy | A::RegrAvgx => self.add_sum(a, x)?,
                    _ => self.welford(double(&x)?),
                }
            }
            A::Rank | A::DenseRank | A::PercentRank | A::CumeDist => {
                // the hypothetical row is shared; the sort keys of every row are collected
                let mut args = vec![v];
                args.extend(extra.iter().cloned());
                self.set_shared(Value::Row(args))?;
                self.items.push((Value::Row(order), Vec::new()));
            }
            A::PercentileCont | A::PercentileDisc => {
                self.set_shared(v)?;
                let key = order.into_iter().next().unwrap_or(Value::Null);
                self.collect_ignoring_nulls(a, key);
            }
            A::Median => self.collect_ignoring_nulls(a, v),
            A::Java(_) => unreachable!("add_java"),
        }
        Ok(())
    }

    /// `JavaAggregate.updateData`: the arguments of one row (the first, then `keys`, as no ORDER BY precedes them).
    /// DISTINCT collects them (`AggregateDataCollecting` with NULLs ignored: a single argument's NULL, never a row
    /// of several); otherwise the instance gets `valueToDefaultObject` of the argument, an `Object[]` of them when
    /// there are several.
    fn add_java(&mut self, a: &AggDef, j: crate::expression::JavaAggRef, v: Value, keys: Vec<Value>) -> R<()> {
        let v = if keys.is_empty() {
            v
        } else {
            let mut list = Vec::with_capacity(keys.len() + 1);
            list.push(v);
            list.extend(keys);
            if a.distinct { Value::Row(list) } else { Value::Array(list) }
        };
        if a.distinct {
            if !v.is_null() && !self.items.iter().any(|x| x.0 == v) {
                self.items.push((v, Vec::new()));
            }
            return Ok(());
        }
        let java = self.java.get_mut();
        if java.is_none() {
            *java = Some(java_instance(j)?);
        }
        java.as_mut().unwrap().add(v).map_err(crate::schema::user_aggregate::convert)
    }

    /// `JavaAggregate.getAggregatedValue`: DISTINCT hands a new instance the collected values in their order (a
    /// TreeSet's); otherwise the rows' instance, or a new one when no row came, gives the result.
    fn java_value(&self, a: &AggDef, j: crate::expression::JavaAggRef) -> R<Value> {
        let data_type = j.resolved.map_or(vt::NULL, |r| r.1);
        if a.distinct {
            let mut agg = java_instance(j)?;
            let mut values: Vec<&Value> = self.items.iter().map(|x| &x.0).collect();
            values.sort_by(|x, y| ops::compare(x, y).unwrap_or(Ordering::Equal));
            for v in values {
                let v = match v {
                    Value::Row(list) => Value::Array(list.clone()),
                    v => v.clone(),
                };
                agg.add(v).map_err(crate::schema::user_aggregate::convert)?;
            }
            return crate::schema::user_aggregate::java_result(agg.as_mut(), data_type);
        }
        let mut java = self.java.borrow_mut();
        if java.is_none() {
            *java = Some(java_instance(j)?);
        }
        crate::schema::user_aggregate::java_result(java.as_mut().unwrap().as_mut(), data_type)
    }

    /// `getAggregatedValue`.
    pub fn value(&self, a: &AggDef) -> R<Value> {
        if let A::Java(j) = a.kind {
            return self.java_value(a, j);
        }
        Ok(match a.kind {
            A::CountAll | A::Count | A::RegrCount => Value::Bigint(self.count),
            A::Sum | A::Avg | A::RegrAvgx | A::RegrAvgy => {
                if a.distinct && matches!(a.kind, A::Sum | A::Avg) {
                    let mut sorted = self.seen.clone();
                    sorted.sort_by(|x, y| crate::value::codec::compare_values(x, y, 0).unwrap_or(Ordering::Equal));
                    let mut acc = Accumulator::default();
                    for v in sorted {
                        acc.add_sum(a, v)?;
                    }
                    return acc.sum_value(a);
                }
                self.sum_value(a)?
            }
            A::StddevPop | A::StddevSamp | A::VarPop | A::VarSamp | A::RegrSxx | A::RegrSyy => {
                if a.distinct && !matches!(a.kind, A::RegrSxx | A::RegrSyy) {
                    let mut sorted = self.seen.clone();
                    sorted.sort_by(|x, y| crate::value::codec::compare_values(x, y, 0).unwrap_or(Ordering::Equal));
                    let mut acc = Accumulator::default();
                    for v in sorted {
                        acc.welford(double(&v)?);
                    }
                    return acc.std_var(a.kind);
                }
                self.std_var(a.kind)?
            }
            A::CovarPop | A::CovarSamp | A::RegrSxy => {
                let n = self.count as f64;
                let base = self.sum_yx - self.sum_x * self.sum_y / n;
                match a.kind {
                    A::CovarPop if self.count >= 1 => dbl(base / n),
                    A::CovarSamp if self.count >= 2 => dbl(base / (n - 1.0)),
                    A::RegrSxy if self.count >= 1 => dbl(base),
                    _ => Value::Null,
                }
            }
            A::Corr | A::RegrSlope | A::RegrIntercept | A::RegrR2 => {
                if self.count < 1 {
                    return Ok(Value::Null);
                }
                let n = self.count as f64;
                let base = self.sum_yx - self.sum_x * self.sum_y / n;
                match a.kind {
                    A::Corr => {
                        if self.m2y == 0.0 || self.m2x == 0.0 {
                            return Ok(Value::Null);
                        }
                        dbl(base / (self.m2y * self.m2x).sqrt())
                    }
                    A::RegrSlope => {
                        if self.m2x == 0.0 {
                            return Ok(Value::Null);
                        }
                        dbl(base / self.m2x)
                    }
                    A::RegrIntercept => {
                        if self.m2x == 0.0 {
                            return Ok(Value::Null);
                        }
                        dbl(self.mean_y - base / self.m2x * self.mean_x)
                    }
                    _ => {
                        if self.m2x == 0.0 {
                            return Ok(Value::Null);
                        }
                        if self.m2y == 0.0 {
                            return Ok(Value::Double(1.0));
                        }
                        dbl(base * base / (self.m2y * self.m2x))
                    }
                }
            }
            A::BitNand | A::BitNor | A::BitXnor | A::BitAnd | A::BitOr | A::BitXor => {
                let value = if a.distinct && matches!(a.kind, A::BitXor | A::BitXnor) {
                    let mut acc = Accumulator::default();
                    let mut sorted = self.seen.clone();
                    sorted.sort_by(|x, y| crate::value::codec::compare_values(x, y, 0).unwrap_or(Ordering::Equal));
                    let plain = AggDef { distinct: false, ..a.clone() };
                    for v in sorted {
                        acc.add(&plain, Some(v), Vec::new())?;
                    }
                    acc.value
                } else {
                    self.value.clone()
                };
                let Some(mut v) = value else { return Ok(Value::Null) };
                if matches!(a.kind, A::BitNand | A::BitNor | A::BitXnor) {
                    use crate::expression::builtin::{Builtin, bitwise};
                    v = bitwise(Builtin::BitNot, &a.type_info, &v, None)?;
                }
                ops::convert_to(&v, &a.type_info, Conversion::Convert, None)?
            }
            A::Any | A::Every | A::AnyValue | A::Max | A::Min | A::Envelope => match &self.value {
                Some(v) => ops::convert_to(v, &a.type_info, Conversion::Convert, None)?,
                None => Value::Null,
            },
            A::ArrayAgg => {
                if self.items.is_empty() {
                    return Ok(Value::Null);
                }
                let items = self.sorted_items(a);
                let c = a.type_info.component();
                Value::Array(
                    items
                        .into_iter()
                        .map(|(v, _)| ops::convert_to(&v, &c, Conversion::Cast, None).unwrap_or(v))
                        .collect(),
                )
            }
            A::Listagg => self.listagg(a)?,
            A::JsonArrayagg { absent_on_null } => {
                if self.count == 0 {
                    return Ok(Value::Null);
                }
                let mut out = vec![b'['];
                for (v, _) in self.sorted_items(a) {
                    let v = if v.is_null() { Value::Json(b"null".to_vec()) } else { v };
                    crate::expression::builtin::json_array_append(&mut out, &v, absent_on_null)?;
                }
                out.push(b']');
                Value::Json(out)
            }
            A::JsonObjectagg { absent_on_null, unique } => {
                if self.items.is_empty() {
                    return Ok(Value::Null);
                }
                let mut out = vec![b'{'];
                for (row, _) in &self.items {
                    let Value::Row(kv) = row else { continue };
                    let key = kv[0].get_string().unwrap_or_default();
                    let mut value = kv[1].clone();
                    if value.is_null() || value == Value::Json(b"null".to_vec()) {
                        if absent_on_null {
                            continue;
                        }
                        value = Value::Json(b"null".to_vec());
                    }
                    crate::expression::builtin::json_object_append(&mut out, &key, &value)?;
                }
                crate::expression::builtin::json_object_finish(out, unique)?
            }
            A::Histogram => {
                Value::Array(self.counts.iter().map(|(v, c)| Value::Row(vec![v.clone(), Value::Bigint(*c)])).collect())
            }
            A::Mode => self.mode(a),
            A::Java(_) => unreachable!("java_value"),
            A::Rank | A::DenseRank | A::PercentRank | A::CumeDist => self.hypothetical(a)?,
            A::PercentileCont | A::PercentileDisc | A::Median => {
                if self.items.is_empty() {
                    return Ok(Value::Null);
                }
                let fraction = if a.kind == A::Median {
                    BigDecimal::parse("0.5").unwrap()
                } else {
                    let v = self.shared.clone().unwrap_or(Value::Null);
                    if v.is_null() {
                        return Ok(Value::Null);
                    }
                    let f = big_decimal(&v)?;
                    if f.signum() < 0 || f.subtract(&BigDecimal::from_i64(1)).signum() > 0 {
                        let name = if a.kind == A::PercentileCont {
                            "PERCENTILE_CONT argument"
                        } else {
                            "PERCENTILE_DISC argument"
                        };
                        return Err(DbException::get_invalid_value(name, &f.to_java_string()));
                    }
                    f
                };
                let desc = a.order.first().is_some_and(|(_, t)| t & crate::command::ast::sort_order::DESCENDING != 0);
                // Percentile.getValue reads the aggregate's own type
                let data_type = a.type_info.value_type;
                let values: Vec<Value> = self.items.iter().map(|(v, _)| v.clone()).collect();
                percentile(values, data_type, desc, &fraction, a.kind != A::PercentileDisc)?
            }
        })
    }

    fn std_var(&self, kind: A) -> R<Value> {
        let n = self.count as f64;
        Ok(match kind {
            A::StddevSamp | A::VarSamp => {
                if self.count < 2 {
                    return Ok(Value::Null);
                }
                let v = self.m2 / (n - 1.0);
                dbl(if kind == A::StddevSamp { v.sqrt() } else { v })
            }
            A::StddevPop | A::VarPop => {
                if self.count < 1 {
                    return Ok(Value::Null);
                }
                let v = self.m2 / n;
                dbl(if kind == A::StddevPop { v.sqrt() } else { v })
            }
            _ => {
                if self.count < 1 {
                    return Ok(Value::Null);
                }
                dbl(self.m2)
            }
        })
    }

    /// SUM (`AggregateDataDefault.getValue`) and AVG (`AggregateDataAvg.getValue`).
    fn sum_value(&self, a: &AggDef) -> R<Value> {
        let Some(total) = &self.value else { return Ok(Value::Null) };
        if a.kind == A::Sum {
            return ops::convert_to(total, &a.type_info, Conversion::Convert, None);
        }
        let t = &a.type_info;
        let n = self.count;
        let v = match t.value_type {
            vt::DOUBLE => Value::Double(double(total)? / n as f64),
            vt::NUMERIC => {
                let q = big_decimal(total)?
                    .divide(&BigDecimal::from_i64(n), t.get_scale(), Rounding::HalfDown)
                    .unwrap_or_else(|| BigDecimal::from_i64(0));
                numeric(&q)
            }
            vt::DECFLOAT => super::query::decfloat_operation(
                crate::expression::BinaryOp::Divide,
                &ops::convert_to(total, &TypeInfo::of(vt::DECFLOAT), Conversion::Convert, None)?,
                &ops::decfloat_of(&BigDecimal::from_i64(n)),
                t,
            )?,
            q if crate::value::interval::is_interval_type(q) => {
                let quotient = big_decimal(total)?
                    .divide(&BigDecimal::from_i64(n), 0, Rounding::Down)
                    .unwrap_or_else(|| BigDecimal::from_i64(0));
                let abs = quotient.unscaled_i128().ok_or_else(|| {
                    DbException::get(message::NUMERIC_VALUE_OUT_OF_RANGE_1, &[&quotient.to_plain_string()])
                })?;
                crate::value::interval::from_absolute(q - vt::INTERVAL_YEAR, abs)?
            }
            _ => return Err(DbException::unsupported("AVG of this type")),
        };
        ops::convert_to(&v, t, Conversion::Cast, None)
    }

    /// The collected items sorted by their ORDER BY keys (or by value for DISTINCT without one).
    fn sorted_items(&self, a: &AggDef) -> Vec<(Value, Vec<Value>)> {
        let mut items = self.items.clone();
        if !a.order.is_empty() {
            items.sort_by(|x, y| {
                for (i, (_, t)) in a.order.iter().enumerate() {
                    let c = crate::value::codec::compare_values(&x.1[i], &y.1[i], *t).unwrap_or(Ordering::Equal);
                    if c != Ordering::Equal {
                        return c;
                    }
                }
                Ordering::Equal
            });
        } else if a.distinct {
            items.sort_by(|x, y| ops::compare(&x.0, &y.0).unwrap_or(Ordering::Equal));
        }
        items
    }

    /// `Aggregate.getListagg`.
    fn listagg(&self, a: &AggDef) -> R<Value> {
        if self.items.is_empty() {
            return Ok(Value::Null);
        }
        if self.items.len() == 1 {
            return ops::convert_to(&self.items[0].0, &TypeInfo::VARCHAR, Conversion::Convert, None);
        }
        let items = self.sorted_items(a);
        let la = a.listagg.as_deref();
        // ListaggArguments.getEffectiveSeparator / getEffectiveFilter
        let passed: Vec<Value> = match &self.shared {
            Some(Value::Row(l)) => l.clone(),
            _ => Vec::new(),
        };
        let mut it = passed.into_iter();
        let separator = match la.and_then(|l| l.separator.as_ref()) {
            Some(_) => it.next().and_then(|v| v.get_string()).unwrap_or_default(),
            None => ",".to_string(),
        };
        let filter_value = match la.and_then(|l| l.filter.as_ref()) {
            Some(_) => it.next().and_then(|v| v.get_string()).unwrap_or_default(),
            None => "...".to_string(),
        };
        let strings: Vec<String> = items.iter().map(|(v, _)| v.get_string().unwrap_or_default()).collect();
        let len16 = |s: &str| s.encode_utf16().count();
        if la.is_some_and(|l| l.truncate) {
            let l = la.unwrap();
            return Ok(Value::Varchar(listagg_truncate(&strings, &separator, &filter_value, l.without_count)));
        }
        let mut b = strings[0].clone();
        let mut blen = len16(&b);
        for s in &strings[1..] {
            let length = blen + len16(&separator) + len16(s);
            if length > MAX_STRING_LENGTH {
                let mut text: Vec<u16> = b.encode_utf16().collect();
                text.extend(separator.encode_utf16());
                text.extend(s.encode_utf16());
                text.truncate(81);
                return Err(DbException::get(
                    message::VALUE_TOO_LONG_2,
                    &["CHARACTER VARYING", &format!("{} ({})", String::from_utf16_lossy(&text), length)],
                ));
            }
            b.push_str(&separator);
            b.push_str(s);
            blen = length;
        }
        Ok(Value::Varchar(b))
    }

    /// `Aggregate.getMode`.
    fn mode(&self, a: &AggDef) -> Value {
        let mut v = Value::Null;
        let mut count = 0;
        let desc = a.order.first().is_some_and(|(_, t)| t & crate::command::ast::sort_order::DESCENDING != 0);
        for (key, c) in &self.counts {
            if *c > count {
                v = key.clone();
                count = *c;
            } else if *c == count && !a.order.is_empty() {
                let cmp = ops::compare(&v, key).unwrap_or(Ordering::Equal);
                let keep = if desc { cmp != Ordering::Less } else { cmp != Ordering::Greater };
                if !keep {
                    v = key.clone();
                }
            }
        }
        v
    }

    /// `Aggregate.getHypotheticalSet`.
    fn hypothetical(&self, a: &AggDef) -> R<Value> {
        let Some(arg) = &self.shared else {
            return Ok(match a.kind {
                A::Rank | A::DenseRank => Value::Integer(1),
                A::PercentRank => Value::Double(0.0),
                _ => Value::Double(1.0),
            });
        };
        let mut rows: Vec<Value> = self.items.iter().map(|(v, _)| v.clone()).collect();
        rows.push(arg.clone());
        let sort = |x: &Value, y: &Value| -> Ordering {
            let (Value::Row(l), Value::Row(r)) = (x, y) else { return Ordering::Equal };
            for (i, (_, t)) in a.order.iter().enumerate() {
                let c = crate::value::codec::compare_values(&l[i], &r[i], *t).unwrap_or(Ordering::Equal);
                if c != Ordering::Equal {
                    return c;
                }
            }
            Ordering::Equal
        };
        rows.sort_by(sort);
        let size = rows.len();
        if a.kind == A::CumeDist {
            let mut start = 0;
            while start < size {
                let mut end = start + 1;
                while end < size && sort(&rows[start], &rows[end]) == Ordering::Equal {
                    end += 1;
                }
                if rows[start..end].iter().any(|r| sort(r, arg) == Ordering::Equal) {
                    return Ok(dbl(end as f64 / size as f64));
                }
                start = end;
            }
            return Err(DbException::internal("CUME_DIST"));
        }
        let mut number = 0i64;
        for i in 0..size {
            if i == 0 {
                number = 1;
            } else if sort(&rows[i - 1], &rows[i]) != Ordering::Equal {
                if a.kind == A::DenseRank {
                    number += 1;
                } else {
                    number = i as i64 + 1;
                }
            }
            if sort(&rows[i], arg) == Ordering::Equal {
                return Ok(if a.kind == A::PercentRank {
                    let nm = number - 1;
                    if nm == 0 { Value::Double(0.0) } else { dbl(nm as f64 / (size - 1) as f64) }
                } else {
                    Value::Bigint(number)
                });
            }
        }
        Err(DbException::internal("RANK"))
    }
}

/// `ValueDouble.get`: -0.0 is 0.0.
fn dbl(d: f64) -> Value {
    Value::Double(d + 0.0)
}

/// The type the running SUM / AVG total is kept in: SUM's own type; for AVG the sum type of the argument.
fn sum_type_of(a: &AggDef) -> TypeInfo {
    if a.kind == A::Sum {
        return a.type_info.clone();
    }
    match a.type_info.value_type {
        vt::DOUBLE => TypeInfo::DOUBLE,
        vt::NUMERIC => TypeInfo::get(vt::NUMERIC, -1, -1, None),
        vt::DECFLOAT => TypeInfo::get(vt::DECFLOAT, -1, -1, None),
        t => TypeInfo::of(t),
    }
}

/// `Value.add` of two values of the total's type.
fn add_values(x: &Value, y: &Value, t: &TypeInfo) -> R<Value> {
    Ok(match (x, y) {
        (Value::Bigint(p), Value::Bigint(q)) => Value::Bigint(p.checked_add(*q).ok_or_else(|| {
            DbException::get(message::NUMERIC_VALUE_OUT_OF_RANGE_1, &[&(*p as i128 + *q as i128).to_string()])
        })?),
        (Value::Double(p), Value::Double(q)) => Value::Double(p + q),
        (Value::Real(p), Value::Real(q)) => Value::Real(p + q),
        (Value::Numeric { .. }, _) => numeric(&big_decimal(x)?.add(&big_decimal(y)?)),
        (Value::Decfloat { .. }, Value::Decfloat { .. }) => {
            super::query::decfloat_operation(crate::expression::BinaryOp::Plus, x, y, t)?
        }
        (Value::Interval { qualifier, .. }, Value::Interval { .. }) => crate::value::interval::from_absolute(
            *qualifier,
            crate::value::interval::to_absolute(x) + crate::value::interval::to_absolute(y),
        )?,
        _ => return Err(DbException::unsupported("SUM of this type")),
    })
}

/// `getListaggTruncate`.
fn listagg_truncate(strings: &[String], separator: &str, filter: &str, without_count: bool) -> String {
    let count = strings.len();
    let len16 = |s: &str| s.encode_utf16().count();
    let mut builder: Vec<u16> = strings[0].encode_utf16().collect();
    let mut i = 1;
    while i < count {
        let s = &strings[i];
        let mut length = builder.len();
        let long_length = length + len16(separator) + len16(s);
        if long_length > MAX_STRING_LENGTH {
            if long_length - len16(s) >= MAX_STRING_LENGTH {
                i -= 1;
            } else {
                builder.extend(separator.encode_utf16());
                length = long_length;
            }
            while i > 0 {
                length -= len16(&strings[i]);
                builder.truncate(length);
                // StringUtils.appendToLength(builder, filter, MAX_STRING_LENGTH + 1)
                let room = (MAX_STRING_LENGTH + 1).saturating_sub(builder.len());
                builder.extend(filter.encode_utf16().take(room));
                if !without_count {
                    builder.extend(format!("({})", count - i).encode_utf16());
                }
                if builder.len() <= MAX_STRING_LENGTH {
                    return String::from_utf16_lossy(&builder);
                }
                i -= 1;
            }
            builder.clear();
            let room = MAX_STRING_LENGTH + 1;
            builder.extend(filter.encode_utf16().take(room));
            if !without_count {
                builder.extend(format!("({count})").encode_utf16());
            }
            return String::from_utf16_lossy(&builder);
        }
        builder.extend(separator.encode_utf16());
        builder.extend(s.encode_utf16());
        i += 1;
    }
    String::from_utf16_lossy(&builder)
}

/// `Percentile.getValue`.
fn percentile(
    mut array: Vec<Value>,
    data_type: i32,
    desc: bool,
    fraction: &BigDecimal,
    mut interpolate: bool,
) -> R<Value> {
    array.sort_by(|x, y| ops::compare(x, y).unwrap_or(Ordering::Equal));
    let count = array.len();
    let fp_row = BigDecimal::from_i64(count as i64 - 1).multiply(fraction).unwrap_or_else(|| BigDecimal::from_i64(0));
    let mut idx1 = fp_row.set_scale(0, Rounding::Down).to_big_integer().unwrap_or(0) as i64;
    let factor = fp_row.subtract(&BigDecimal::from_i64(idx1));
    let mut idx2;
    if factor.signum() == 0 {
        interpolate = false;
        idx2 = idx1;
    } else {
        idx2 = idx1 + 1;
        if !interpolate {
            if factor.subtract(&BigDecimal::parse("0.5").unwrap()).signum() > 0 {
                idx1 = idx2;
            } else {
                idx2 = idx1;
            }
        }
    }
    if desc {
        idx1 = count as i64 - 1 - idx1;
        idx2 = count as i64 - 1 - idx2;
    }
    let v = array[idx1 as usize].clone();
    if !interpolate {
        return Ok(v);
    }
    interpolate_values(v, array[idx2 as usize].clone(), &factor, data_type)
}

fn interpolate_decimal(d0: &BigDecimal, d1: &BigDecimal, factor: &BigDecimal) -> BigDecimal {
    let one_minus = BigDecimal::from_i64(1).subtract(factor);
    let a = d0.multiply(&one_minus).unwrap_or_else(|| d0.clone());
    let b = d1.multiply(factor).unwrap_or_else(|| d1.clone());
    a.add(&b)
}

/// `Percentile.interpolate`.
fn interpolate_values(v0: Value, v1: Value, factor: &BigDecimal, data_type: i32) -> R<Value> {
    if ops::compare(&v0, &v1)? == Ordering::Equal {
        return Ok(v0);
    }
    Ok(match data_type {
        vt::TINYINT | vt::SMALLINT | vt::INTEGER | vt::BIGINT | vt::NUMERIC | vt::DECFLOAT => {
            numeric(&interpolate_decimal(&big_decimal(&v0)?, &big_decimal(&v1)?, factor))
        }
        vt::REAL | vt::DOUBLE => {
            // BigDecimal.valueOf(getDouble())
            let p = |v: &Value| -> R<BigDecimal> {
                let d = double(v)?;
                Ok(BigDecimal::parse(&crate::util::big_decimal::java_double_to_string(d))
                    .unwrap_or(BigDecimal::from_i64(0)))
            };
            numeric(&interpolate_decimal(&p(&v0)?, &p(&v1)?, factor))
        }
        vt::TIME => {
            let (Value::Time(a), Value::Time(b)) = (&v0, &v1) else { return Ok(v0) };
            let r = interpolate_decimal(&BigDecimal::from_i64(*a), &BigDecimal::from_i64(*b), factor);
            Value::Time(r.set_scale(0, Rounding::Down).to_big_integer().unwrap_or(0) as i64)
        }
        vt::DATE => {
            let (Value::Date(a), Value::Date(b)) = (&v0, &v1) else { return Ok(v0) };
            use crate::util::date_time as dt;
            let (a0, a1) = (dt::absolute_day_from_date_value(*a), dt::absolute_day_from_date_value(*b));
            let r = interpolate_decimal(&BigDecimal::from_i64(a0), &BigDecimal::from_i64(a1), factor);
            Value::Date(dt::date_value_from_absolute_day(
                r.set_scale(0, Rounding::Down).to_big_integer().unwrap_or(0) as i64
            ))
        }
        vt::TIMESTAMP => {
            let (
                Value::Timestamp { date_value: d0, time_nanos: n0 },
                Value::Timestamp { date_value: d1, time_nanos: n1 },
            ) = (&v0, &v1)
            else {
                return Ok(v0);
            };
            use crate::util::date_time as dt;
            const NANOS_PER_DAY: i128 = 86_400_000_000_000;
            let a0 = dt::absolute_day_from_date_value(*d0) as i128 * NANOS_PER_DAY + *n0 as i128;
            let a1 = dt::absolute_day_from_date_value(*d1) as i128 * NANOS_PER_DAY + *n1 as i128;
            let r = interpolate_decimal(&BigDecimal::from_i128(a0, 0), &BigDecimal::from_i128(a1, 0), factor);
            let total = r.set_scale(0, Rounding::Down).to_big_integer().unwrap_or(0);
            let mut day = total / NANOS_PER_DAY;
            let mut nanos = total % NANOS_PER_DAY;
            if nanos < 0 {
                nanos += NANOS_PER_DAY;
                day -= 1;
            }
            Value::Timestamp { date_value: dt::date_value_from_absolute_day(day as i64), time_nanos: nanos as i64 }
        }
        vt::TIME_TZ | vt::TIMESTAMP_TZ => {
            use crate::util::date_time as dt;
            const NANOS_PER_DAY: i128 = 86_400_000_000_000;
            const NANOS_PER_SECOND: i128 = 1_000_000_000;
            let parts = |v: &Value| -> Option<(i128, i32)> {
                match v {
                    Value::TimeTz { nanos, offset_seconds } => Some((*nanos as i128, *offset_seconds)),
                    Value::TimestampTz { date_value, time_nanos, offset_seconds } => Some((
                        dt::absolute_day_from_date_value(*date_value) as i128 * NANOS_PER_DAY + *time_nanos as i128,
                        *offset_seconds,
                    )),
                    _ => None,
                }
            };
            let (Some((n0, o0)), Some((n1, o1))) = (parts(&v0), parts(&v1)) else { return Ok(v0) };
            let one_minus = BigDecimal::from_i64(1).subtract(factor);
            let offset = BigDecimal::from_i64(o0 as i64)
                .multiply(&one_minus)
                .unwrap_or_else(|| BigDecimal::from_i64(0))
                .add(&BigDecimal::from_i64(o1 as i64).multiply(factor).unwrap_or_else(|| BigDecimal::from_i64(0)));
            let mut int_offset = offset.set_scale(0, Rounding::Down).to_big_integer().unwrap_or(0) as i32;
            let mut bd = interpolate_decimal(&BigDecimal::from_i128(n0, 0), &BigDecimal::from_i128(n1, 0), factor);
            let frac = offset.subtract(&BigDecimal::from_i64(int_offset as i64));
            if frac.signum() != 0 {
                bd = bd.add(
                    &frac
                        .multiply(&BigDecimal::from_i128(NANOS_PER_SECOND, 0))
                        .unwrap_or_else(|| BigDecimal::from_i64(0)),
                );
            }
            let total = bd.set_scale(0, Rounding::Down).to_big_integer().unwrap_or(0);
            if data_type == vt::TIME_TZ {
                let mut nanos = total;
                if nanos < 0 {
                    nanos += NANOS_PER_SECOND;
                    int_offset += 1;
                } else if nanos >= NANOS_PER_DAY {
                    nanos -= NANOS_PER_SECOND;
                    int_offset -= 1;
                }
                Value::TimeTz { nanos: nanos as i64, offset_seconds: int_offset }
            } else {
                let mut day = total / NANOS_PER_DAY;
                let mut nanos = total % NANOS_PER_DAY;
                if nanos < 0 {
                    nanos += NANOS_PER_DAY;
                    day -= 1;
                }
                Value::TimestampTz {
                    date_value: dt::date_value_from_absolute_day(day as i64),
                    time_nanos: nanos as i64,
                    offset_seconds: int_offset,
                }
            }
        }
        q if crate::value::interval::is_interval_type(q) => {
            let (a0, a1) = (crate::value::interval::to_absolute(&v0), crate::value::interval::to_absolute(&v1));
            let r = interpolate_decimal(&BigDecimal::from_i128(a0, 0), &BigDecimal::from_i128(a1, 0), factor);
            crate::value::interval::from_absolute(
                q - vt::INTERVAL_YEAR,
                r.set_scale(0, Rounding::Down).to_big_integer().unwrap_or(0),
            )?
        }
        _ => {
            if factor.subtract(&BigDecimal::parse("0.5").unwrap()).signum() > 0 {
                v1
            } else {
                v0
            }
        }
    })
}

/// `getAvgType`: `None` where H2 refuses the argument type.
pub fn avg_type(t: &TypeInfo) -> Option<TypeInfo> {
    const ADDITIONAL: i64 = 10;
    Some(match t.value_type {
        vt::TINYINT | vt::SMALLINT | vt::INTEGER | vt::REAL => TypeInfo::DOUBLE,
        vt::BIGINT => TypeInfo::get(vt::NUMERIC, 19 + ADDITIONAL, ADDITIONAL as i32, None),
        vt::NUMERIC => {
            let add = (crate::value::type_info::NUMERIC_MAXIMUM_SCALE as i64 - t.get_scale() as i64)
                .min(crate::value::type_info::MAX_NUMERIC_PRECISION - t.get_precision())
                .min(ADDITIONAL);
            TypeInfo::get(vt::NUMERIC, t.get_precision() + add, t.get_scale() + add as i32, None)
        }
        vt::DOUBLE => TypeInfo::get(vt::DECFLOAT, 17 + ADDITIONAL, -1, None),
        vt::DECFLOAT => TypeInfo::get(vt::DECFLOAT, t.get_precision() + ADDITIONAL, -1, None),
        vt::INTERVAL_YEAR | vt::INTERVAL_YEAR_TO_MONTH => {
            TypeInfo::get(vt::INTERVAL_YEAR_TO_MONTH, t.declared_precision(), 0, None)
        }
        vt::INTERVAL_MONTH => TypeInfo::get(vt::INTERVAL_MONTH, t.declared_precision(), 0, None),
        vt::INTERVAL_DAY | vt::INTERVAL_DAY_TO_HOUR | vt::INTERVAL_DAY_TO_MINUTE | vt::INTERVAL_DAY_TO_SECOND => {
            TypeInfo::get(vt::INTERVAL_DAY_TO_SECOND, t.declared_precision(), 9, None)
        }
        vt::INTERVAL_HOUR | vt::INTERVAL_HOUR_TO_MINUTE | vt::INTERVAL_HOUR_TO_SECOND => {
            TypeInfo::get(vt::INTERVAL_HOUR_TO_SECOND, t.declared_precision(), 9, None)
        }
        vt::INTERVAL_MINUTE | vt::INTERVAL_MINUTE_TO_SECOND => {
            TypeInfo::get(vt::INTERVAL_MINUTE_TO_SECOND, t.declared_precision(), 9, None)
        }
        vt::INTERVAL_SECOND => TypeInfo::get(vt::INTERVAL_SECOND, t.declared_precision(), 9, None),
        _ => return None,
    })
}

/// `getSumType`: `None` where H2 refuses the argument type.
pub fn sum_type(t: &TypeInfo) -> Option<TypeInfo> {
    const ADDITIONAL: i64 = 10;
    Some(match t.value_type {
        vt::BOOLEAN | vt::TINYINT | vt::SMALLINT | vt::INTEGER => TypeInfo::BIGINT,
        vt::BIGINT => TypeInfo::get(vt::NUMERIC, 19 + ADDITIONAL, -1, None),
        vt::NUMERIC => TypeInfo::get(vt::NUMERIC, t.get_precision() + ADDITIONAL, t.scale, None),
        vt::REAL => TypeInfo::DOUBLE,
        vt::DOUBLE => TypeInfo::get(vt::DECFLOAT, 17 + ADDITIONAL, -1, None),
        vt::DECFLOAT => TypeInfo::get(vt::DECFLOAT, t.get_precision() + ADDITIONAL, -1, None),
        q if crate::value::interval::is_interval_type(q) => TypeInfo::get(q, 18, t.scale, None),
        _ => return None,
    })
}

/// HISTOGRAM's type: an array of ROW(VALUE, COUNT).
pub fn histogram_type(arg: &TypeInfo) -> TypeInfo {
    let row = TypeInfo::get(
        vt::ROW,
        -1,
        -1,
        Some(ExtTypeInfo::Row(vec![("VALUE".to_string(), arg.clone()), ("COUNT".to_string(), TypeInfo::BIGINT)])),
    );
    TypeInfo::get(vt::ARRAY, -1, 0, Some(ExtTypeInfo::Array(Box::new(row))))
}
