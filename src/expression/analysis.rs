//! `org.h2.expression.analysis`: window specifications (`Window`, `WindowFrame`, `WindowFrameBound`), the window
//! functions (`WindowFunction`, `WindowFunctionType`) and the frame arithmetic window aggregates share. The types
//! are generic over the expression type: the parser builds them over `Expression`, preparation over the resolved
//! expressions.

use std::cmp::Ordering;

use crate::message::{self, DbException};
use crate::value::Value;
use crate::value::codec::compare_values;
use crate::value::ops::{self, Conversion};
use crate::value::type_info::{TypeInfo, vt};

type R<T> = Result<T, DbException>;

/// `WindowFunctionType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowFunctionType {
    RowNumber,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
    Ntile,
    Lead,
    Lag,
    FirstValue,
    LastValue,
    NthValue,
    RatioToReport,
}

impl WindowFunctionType {
    /// `WindowFunctionType.get(name)`.
    pub fn get(name: &str) -> Option<WindowFunctionType> {
        use WindowFunctionType::*;
        Some(match name {
            "ROW_NUMBER" => RowNumber,
            "RANK" => Rank,
            "DENSE_RANK" => DenseRank,
            "PERCENT_RANK" => PercentRank,
            "CUME_DIST" => CumeDist,
            "NTILE" => Ntile,
            "LEAD" => Lead,
            "LAG" => Lag,
            "FIRST_VALUE" => FirstValue,
            "LAST_VALUE" => LastValue,
            "NTH_VALUE" => NthValue,
            "RATIO_TO_REPORT" => RatioToReport,
            _ => return None,
        })
    }

    pub fn sql(self) -> &'static str {
        use WindowFunctionType::*;
        match self {
            RowNumber => "ROW_NUMBER",
            Rank => "RANK",
            DenseRank => "DENSE_RANK",
            PercentRank => "PERCENT_RANK",
            CumeDist => "CUME_DIST",
            Ntile => "NTILE",
            Lead => "LEAD",
            Lag => "LAG",
            FirstValue => "FIRST_VALUE",
            LastValue => "LAST_VALUE",
            NthValue => "NTH_VALUE",
            RatioToReport => "RATIO_TO_REPORT",
        }
    }

    /// `requiresWindowOrdering()`.
    pub fn requires_window_ordering(self) -> bool {
        use WindowFunctionType::*;
        matches!(self, Rank | DenseRank | Ntile | Lead | Lag)
    }

    /// `WindowFunction.getMinArgumentCount`.
    pub fn min_args(self) -> usize {
        use WindowFunctionType::*;
        match self {
            Ntile | Lead | Lag | FirstValue | LastValue | RatioToReport => 1,
            NthValue => 2,
            _ => 0,
        }
    }

    /// `WindowFunction.getMaxArgumentCount`.
    pub fn max_args(self) -> usize {
        use WindowFunctionType::*;
        match self {
            Ntile | FirstValue | LastValue | RatioToReport => 1,
            Lead | Lag => 3,
            NthValue => 2,
            _ => 0,
        }
    }
}

/// `WindowFrameUnits`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameUnits {
    Rows,
    Range,
    Groups,
}

impl FrameUnits {
    pub fn sql(self) -> &'static str {
        match self {
            FrameUnits::Rows => "ROWS",
            FrameUnits::Range => "RANGE",
            FrameUnits::Groups => "GROUPS",
        }
    }
}

/// `WindowFrameBoundType` (declaration order is `compareTo` order).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BoundType {
    UnboundedPreceding,
    Preceding,
    CurrentRow,
    Following,
    UnboundedFollowing,
}

impl BoundType {
    pub fn sql(self) -> &'static str {
        match self {
            BoundType::UnboundedPreceding => "UNBOUNDED PRECEDING",
            BoundType::Preceding => "PRECEDING",
            BoundType::CurrentRow => "CURRENT ROW",
            BoundType::Following => "FOLLOWING",
            BoundType::UnboundedFollowing => "UNBOUNDED FOLLOWING",
        }
    }
}

/// `WindowFrameExclusion`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exclusion {
    CurrentRow,
    Group,
    Ties,
    NoOthers,
}

impl Exclusion {
    pub fn sql(self) -> &'static str {
        match self {
            Exclusion::CurrentRow => "EXCLUDE CURRENT ROW",
            Exclusion::Group => "EXCLUDE GROUP",
            Exclusion::Ties => "EXCLUDE TIES",
            Exclusion::NoOthers => "EXCLUDE NO OTHERS",
        }
    }

    /// `isGroupOrNoOthers()`.
    pub fn is_group_or_no_others(self) -> bool {
        matches!(self, Exclusion::Group | Exclusion::NoOthers)
    }
}

/// `WindowFrameBound`: the value of a PRECEDING / FOLLOWING bound and, once prepared, whether it is variable.
#[derive(Clone, Debug, PartialEq)]
pub struct Bound<E> {
    pub kind: BoundType,
    pub value: Option<Box<E>>,
    pub variable: bool,
}

impl<E> Bound<E> {
    pub fn new(kind: BoundType, value: Option<E>) -> Self {
        let value =
            if matches!(kind, BoundType::Preceding | BoundType::Following) { value.map(Box::new) } else { None };
        Bound { kind, value, variable: false }
    }

    /// `isParameterized()`.
    pub fn is_parameterized(&self) -> bool {
        matches!(self.kind, BoundType::Preceding | BoundType::Following)
    }
}

/// `WindowFrame`.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame<E> {
    pub units: FrameUnits,
    pub starting: Bound<E>,
    /// `None` for a frame with only a start, or one that ends at CURRENT ROW.
    pub following: Option<Bound<E>>,
    pub exclusion: Exclusion,
}

impl<E> Frame<E> {
    pub fn new(units: FrameUnits, starting: Bound<E>, following: Option<Bound<E>>, exclusion: Exclusion) -> Self {
        let following = following.filter(|f| f.kind != BoundType::CurrentRow);
        Frame { units, starting, following, exclusion }
    }

    /// `isValid()`.
    pub fn is_valid(&self) -> bool {
        let s = self.starting.kind;
        let f = self.following.as_ref().map_or(BoundType::CurrentRow, |b| b.kind);
        s != BoundType::UnboundedFollowing && f != BoundType::UnboundedPreceding && s <= f
    }

    /// `isVariableBounds()`.
    pub fn is_variable_bounds(&self) -> bool {
        self.starting.variable || self.following.as_ref().is_some_and(|f| f.variable)
    }
}

/// `Window`: a window specification; `parent` names an existing window (`OVER w` / `OVER (w ...)`) until it is
/// resolved. `None` lists are absent (`null`), as H2 keeps them.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowSpec<E> {
    pub parent: Option<String>,
    pub partition_by: Option<Vec<E>>,
    pub order_by: Option<Vec<(E, i32)>>,
    pub frame: Option<Frame<E>>,
}

impl<E> WindowSpec<E> {
    /// `isOrdered()`.
    pub fn is_ordered(&self) -> bool {
        if self.order_by.is_some() {
            return true;
        }
        if let Some(frame) = &self.frame {
            if frame.units == FrameUnits::Rows {
                if frame.starting.kind == BoundType::UnboundedPreceding
                    && frame.following.as_ref().is_some_and(|f| f.kind == BoundType::UnboundedFollowing)
                {
                    return false;
                }
                return true;
            }
        }
        false
    }
}

// -------------------------------------------------------------------------------------------------------
// rows of a partition

/// One row of a partition as `updateOrderedAggregate` remembers it: the operation's expressions, the window's
/// ORDER BY values, the values of the frame bounds, and the row id.
#[derive(Clone, Debug)]
pub struct WRow {
    pub args: Vec<Value>,
    /// The values the window's sort order compares (`overOrderBySort`).
    pub keys: Vec<Value>,
    pub start_bound: Value,
    pub following_bound: Value,
    pub id: usize,
}

/// `overOrderBySort`: sort types per key (`None`: H2 has no sort order, every row is a peer).
pub struct Sort<'a> {
    pub types: Option<&'a [i32]>,
}

impl Sort<'_> {
    pub fn compare(&self, a: &WRow, b: &WRow) -> Ordering {
        let Some(types) = self.types else { return Ordering::Equal };
        for (i, t) in types.iter().enumerate() {
            let c = compare_values(&a.keys[i], &b.keys[i], *t).unwrap_or(Ordering::Equal);
            if c != Ordering::Equal {
                return c;
            }
        }
        Ordering::Equal
    }
}

/// `BinaryOperation(PLUS | MINUS, current, offset).optimize(session).getValue(session)` for RANGE frames.
pub type RangeOp<'a> = dyn FnMut(bool, &Value, &Value) -> R<Value> + 'a;

fn to_group_start(rows: &[WRow], sort: &Sort, mut offset: usize, min: usize) -> usize {
    while offset > min && sort.compare(&rows[offset], &rows[offset - 1]) == Ordering::Equal {
        offset -= 1;
    }
    offset
}

fn to_group_end(rows: &[WRow], sort: &Sort, mut offset: usize, max: usize) -> usize {
    while offset < max && sort.compare(&rows[offset], &rows[offset + 1]) == Ordering::Equal {
        offset += 1;
    }
    offset
}

/// `getIntOffset`.
fn int_offset(v: &Value) -> R<i64> {
    let err = || DbException::get(message::INVALID_PRECEDING_OR_FOLLOWING_1, &[&ops::get_trace_sql(v)]);
    if v.is_null() {
        return Err(err());
    }
    let i = match ops::convert_to(v, &TypeInfo::INTEGER, Conversion::Convert, None)? {
        Value::Integer(i) => i,
        _ => return Err(err()),
    };
    if i < 0 {
        return Err(err());
    }
    Ok(i as i64)
}

fn signum(v: &Value) -> R<i32> {
    Ok(match v {
        Value::Interval { negative, leading, remaining, .. } => {
            if *leading == 0 && *remaining == 0 {
                0
            } else if *negative {
                -1
            } else {
                1
            }
        }
        _ => match ops::compare(v, &Value::Integer(0))? {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        },
    })
}

/// `getCompareRow`: the current row with its first sort key moved by the bound's offset, or `None` when the
/// result is out of range (treated as unlimited).
fn compare_row(
    rows: &[WRow],
    sort: &Sort,
    current: usize,
    bound: &Value,
    add: bool,
    op: &mut RangeOp,
) -> R<Option<WRow>> {
    let row = &rows[current];
    let current_value = &row.keys[0];
    let t = ops::value_type(current_value);
    // getValueOffset
    if bound.is_null() || signum(bound)? < 0 {
        return Err(DbException::get(message::INVALID_PRECEDING_OR_FOLLOWING_1, &[&ops::get_trace_sql(bound)]));
    }
    let new_value = match t {
        vt::NULL => Value::Null,
        vt::TINYINT..=vt::DECFLOAT | vt::DATE..=vt::INTERVAL_MINUTE_TO_SECOND => {
            let desc = sort.types.and_then(|x| x.first()).is_some_and(|t| t & 1 != 0);
            let plus = add ^ desc;
            let r = op(plus, current_value, bound)
                .and_then(|v| ops::convert_to(&v, &TypeInfo::get(t, -1, -1, None), Conversion::Convert, None));
            match r {
                Ok(v) => v,
                Err(e)
                    if e.error_code == message::NUMERIC_VALUE_OUT_OF_RANGE_1
                        || e.error_code == message::NUMERIC_VALUE_OUT_OF_RANGE_2 =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
        }
        _ => {
            return Err(DbException::get_invalid_value(
                "unsupported type of sort key for RANGE units",
                &ops::get_trace_sql(current_value),
            ));
        }
    };
    let mut r = row.clone();
    r.keys[0] = new_value;
    Ok(Some(r))
}

/// The frame of one row: `Window` / `WindowFrame` iterators flattened to row indexes, in forward order.
pub struct FrameCtx<'a, E> {
    pub frame: Option<&'a Frame<E>>,
    pub has_order: bool,
    pub rows: &'a [WRow],
    pub sort: Sort<'a>,
}

impl<E> FrameCtx<'_, E> {
    /// `WindowFrame.getIndex`.
    fn index(
        &self,
        current: usize,
        bound: &Bound<E>,
        bound_value: &Value,
        for_following: bool,
        op: &mut RangeOp,
    ) -> R<i64> {
        let rows = self.rows;
        let size = rows.len() as i64;
        let last = rows.len() - 1;
        let units = self.frame.unwrap().units;
        let sort = &self.sort;
        Ok(match bound.kind {
            BoundType::UnboundedPreceding => -1,
            BoundType::Preceding => match units {
                FrameUnits::Rows => {
                    let value = int_offset(bound_value)?;
                    if value > current as i64 { -1 } else { current as i64 - value }
                }
                FrameUnits::Groups => {
                    let mut value = int_offset(bound_value)?;
                    if !for_following {
                        let mut index = to_group_start(rows, sort, current, 0);
                        while value > 0 && index > 0 {
                            value -= 1;
                            index = to_group_start(rows, sort, index - 1, 0);
                        }
                        if value > 0 { -1 } else { index as i64 }
                    } else if value == 0 {
                        to_group_end(rows, sort, current, last) as i64
                    } else {
                        let mut index = current as i64;
                        while value > 0 && index >= 0 {
                            value -= 1;
                            index = to_group_start(rows, sort, index as usize, 0) as i64 - 1;
                        }
                        index
                    }
                }
                FrameUnits::Range => match compare_row(rows, sort, current, bound_value, false, op)? {
                    Some(row) => self.search(&row, for_following, false),
                    None => -1,
                },
            },
            BoundType::CurrentRow => match units {
                FrameUnits::Rows => current as i64,
                _ => {
                    if for_following {
                        to_group_end(rows, sort, current, last) as i64
                    } else {
                        to_group_start(rows, sort, current, 0) as i64
                    }
                }
            },
            BoundType::Following => match units {
                FrameUnits::Rows => {
                    let value = int_offset(bound_value)?;
                    let rem = (last - current) as i64;
                    if value > rem { size } else { current as i64 + value }
                }
                FrameUnits::Groups => {
                    let mut value = int_offset(bound_value)?;
                    if for_following {
                        let mut index = to_group_end(rows, sort, current, last);
                        while value > 0 && index < last {
                            value -= 1;
                            index = to_group_end(rows, sort, index + 1, last);
                        }
                        if value > 0 { size } else { index as i64 }
                    } else if value == 0 {
                        to_group_start(rows, sort, current, 0) as i64
                    } else {
                        let mut index = current as i64;
                        while value > 0 && index <= last as i64 {
                            value -= 1;
                            index = to_group_end(rows, sort, index as usize, last) as i64 + 1;
                        }
                        index
                    }
                }
                FrameUnits::Range => match compare_row(rows, sort, current, bound_value, true, op)? {
                    Some(row) => self.search(&row, for_following, true),
                    None => size,
                },
            },
            BoundType::UnboundedFollowing => size,
        })
    }

    /// The RANGE bound search of `getIndex` (`Collections.binarySearch` and the walk to the group edge).
    fn search(&self, row: &WRow, for_following: bool, following_bound: bool) -> i64 {
        let rows = self.rows;
        let size = rows.len();
        let last = size - 1;
        let sort = &self.sort;
        match rows.binary_search_by(|x| sort.compare(x, row)) {
            Ok(mut index) => {
                if for_following {
                    while index < last && sort.compare(row, &rows[index + 1]) == Ordering::Equal {
                        index += 1;
                    }
                } else {
                    while index > 0 && sort.compare(row, &rows[index - 1]) == Ordering::Equal {
                        index -= 1;
                    }
                }
                index as i64
            }
            Err(index) => {
                let index = index as i64;
                if !following_bound {
                    // PRECEDING
                    if !for_following { if index == 0 { -1 } else { index } } else { index - 1 }
                } else if for_following {
                    if index != size as i64 { index - 1 } else { index }
                } else {
                    index
                }
            }
        }
    }

    fn end_of_frame(&self, current: usize, op: &mut RangeOp) -> R<i64> {
        let frame = self.frame.unwrap();
        let row = &self.rows[current];
        Ok(match &frame.following {
            Some(f) => self.index(current, f, &row.following_bound, true, op)?,
            None if frame.units == FrameUnits::Rows => current as i64,
            None => to_group_end(self.rows, &self.sort, current, self.rows.len() - 1) as i64,
        })
    }

    /// `WindowFrame.getStartIndex` (EXCLUDE NO OTHERS only).
    pub fn start_index(&self, current: usize, op: &mut RangeOp) -> R<usize> {
        let frame = self.frame.unwrap();
        let s = self.index(current, &frame.starting, &self.rows[current].start_bound, false, op)?;
        Ok(s.max(0) as usize)
    }

    /// `Window.getEndIndex` / `WindowFrame.getEndIndex` (EXCLUDE NO OTHERS only).
    pub fn end_index(&self, current: usize, op: &mut RangeOp) -> R<i64> {
        let size = self.rows.len() as i64;
        if self.frame.is_none() {
            let end = size - 1;
            return Ok(if !self.has_order {
                end
            } else {
                to_group_end(self.rows, &self.sort, current, end as usize) as i64
            });
        }
        Ok(self.end_of_frame(current, op)?.min(size - 1))
    }

    /// `Window.iterator` / `WindowFrame.iterator`: the frame's row indexes in forward order.
    pub fn indexes(&self, current: usize, op: &mut RangeOp) -> R<Vec<usize>> {
        let rows = self.rows;
        let size = rows.len() as i64;
        let Some(frame) = self.frame else {
            let end = size - 1;
            let end = if !self.has_order { end } else { to_group_end(rows, &self.sort, current, end as usize) as i64 };
            return Ok((0..=end).map(|i| i as usize).collect());
        };
        let mut start = self.index(current, &frame.starting, &rows[current].start_bound, false, op)?;
        let mut end = self.end_of_frame(current, op)?;
        if end < start || start >= size || end < 0 {
            return Ok(Vec::new());
        }
        start = start.max(0);
        end = end.min(size - 1);
        let (start, end) = (start as usize, end as usize);
        if frame.exclusion == Exclusion::NoOthers {
            return Ok((start..=end).collect());
        }
        Ok(self.complex(current, start, end))
    }

    /// `complexIterator`.
    fn complex(&self, current: usize, mut start: usize, mut end: usize) -> Vec<usize> {
        let frame = self.frame.unwrap();
        let range =
            |a: i64, b: i64| -> Vec<usize> { if b < a { Vec::new() } else { (a as usize..=b as usize).collect() } };
        if frame.exclusion == Exclusion::CurrentRow {
            if current < start || current > end {
                // nothing to exclude
            } else if current == start {
                if start == end {
                    return Vec::new();
                }
                start += 1;
            } else if current == end {
                end -= 1;
            } else {
                let mut v = range(start as i64, current as i64 - 1);
                v.extend(range(current as i64 + 1, end as i64));
                return v;
            }
            return range(start as i64, end as i64);
        }
        let rows = self.rows;
        let mut ex_start = to_group_start(rows, &self.sort, current, start) as i64;
        let mut ex_end = to_group_end(rows, &self.sort, current, end) as i64;
        let mut include_current = frame.exclusion == Exclusion::Ties;
        let current_i = current as i64;
        if include_current {
            if current_i == ex_start {
                ex_start += 1;
                include_current = false;
            } else if current_i == ex_end {
                ex_end -= 1;
                include_current = false;
            }
        }
        let (start_i, end_i) = (start as i64, end as i64);
        if ex_start > ex_end || ex_end < start_i || ex_start > end_i {
            // empty range or nothing to exclude
        } else if include_current {
            let mut v;
            if start_i == ex_start {
                v = vec![current];
                if end_i != ex_end {
                    v.extend(range(ex_end + 1, end_i));
                }
            } else {
                v = range(start_i, ex_start - 1);
                v.push(current);
                if end_i != ex_end {
                    v.extend(range(ex_end + 1, end_i));
                }
            }
            return v;
        } else if start_i >= ex_start {
            return range(ex_end + 1, end_i);
        } else if end_i <= ex_end {
            return range(start_i, ex_start - 1);
        } else {
            let mut v = range(start_i, ex_start - 1);
            v.extend(range(ex_end + 1, end_i));
            return v;
        }
        range(start_i, end_i)
    }
}

// -------------------------------------------------------------------------------------------------------
// window functions

fn nth_value(rows: &[WRow], indexes: impl Iterator<Item = usize>, number: i64, ignore_nulls: bool) -> Value {
    let mut cnt = 0;
    for i in indexes {
        let t = &rows[i].args[0];
        if !ignore_nulls || !t.is_null() {
            if cnt == number {
                return t.clone();
            }
            cnt += 1;
        }
    }
    Value::Null
}

fn get_int(v: &Value) -> R<i64> {
    match ops::convert_to(v, &TypeInfo::INTEGER, Conversion::Convert, None)? {
        Value::Integer(i) => Ok(i as i64),
        _ => Ok(0),
    }
}

/// `WindowFunction.getOrderedResultLoop` over a partition already in window order; results by row id.
#[allow(clippy::too_many_arguments)]
pub fn window_function_results<E>(
    kind: WindowFunctionType,
    fc: &FrameCtx<E>,
    from_last: bool,
    ignore_nulls: bool,
    num_args: usize,
    data_type: &TypeInfo,
    op: &mut RangeOp,
    out: &mut Vec<(usize, Value)>,
) -> R<()> {
    use WindowFunctionType::*;
    let ordered = fc.rows;
    let size = ordered.len();
    match kind {
        RowNumber => {
            for (i, r) in ordered.iter().enumerate() {
                out.push((r.id, Value::Bigint(i as i64 + 1)));
            }
        }
        Rank | DenseRank | PercentRank => {
            let mut number = 0i64;
            for i in 0..size {
                if i == 0 {
                    number = 1;
                } else if fc.sort.compare(&ordered[i - 1], &ordered[i]) != Ordering::Equal {
                    if kind == DenseRank {
                        number += 1;
                    } else {
                        number = i as i64 + 1;
                    }
                }
                let v = if kind == PercentRank {
                    let nm = number - 1;
                    if nm == 0 { Value::Double(0.0) } else { Value::Double(nm as f64 / (size - 1) as f64) }
                } else {
                    Value::Bigint(number)
                };
                out.push((ordered[i].id, v));
            }
        }
        CumeDist => {
            let mut start = 0;
            while start < size {
                let mut end = start + 1;
                while end < size && fc.sort.compare(&ordered[start], &ordered[end]) == Ordering::Equal {
                    end += 1;
                }
                let v = Value::Double(end as f64 / size as f64);
                for r in &ordered[start..end] {
                    out.push((r.id, v.clone()));
                }
                start = end;
            }
        }
        Ntile => {
            for (i, r) in ordered.iter().enumerate() {
                let buckets = ops::get_long(&r.args[0])?;
                if buckets <= 0 {
                    return Err(DbException::get_invalid_value("number of tiles", &buckets.to_string()));
                }
                let size = size as i64;
                let i = i as i64;
                let per_tile = size / buckets;
                let num_larger = size - per_tile * buckets;
                let larger_group = num_larger * (per_tile + 1);
                let v = if i >= larger_group {
                    (i - larger_group) / per_tile + num_larger + 1
                } else {
                    i / (per_tile + 1) + 1
                };
                out.push((r.id, Value::Bigint(v)));
            }
        }
        Lead | Lag => {
            for i in 0..size {
                let row = &ordered[i];
                let mut n = if num_args >= 2 {
                    let n = get_int(&row.args[1])?;
                    if n < 0 {
                        return Err(DbException::get_invalid_value("nth row", &n.to_string()));
                    }
                    n
                } else {
                    1
                };
                let mut v: Option<Value> = None;
                if n == 0 {
                    v = Some(row.args[0].clone());
                } else if kind == Lead {
                    if ignore_nulls {
                        let mut j = i + 1;
                        while n > 0 && j < size {
                            let x = &ordered[j].args[0];
                            v = Some(x.clone());
                            if !x.is_null() {
                                n -= 1;
                            }
                            j += 1;
                        }
                        if n > 0 {
                            v = None;
                        }
                    } else if n <= (size - i - 1) as i64 {
                        v = Some(ordered[i + n as usize].args[0].clone());
                    }
                } else if ignore_nulls {
                    let mut j = i as i64 - 1;
                    while n > 0 && j >= 0 {
                        let x = &ordered[j as usize].args[0];
                        v = Some(x.clone());
                        if !x.is_null() {
                            n -= 1;
                        }
                        j -= 1;
                    }
                    if n > 0 {
                        v = None;
                    }
                } else if n <= i as i64 {
                    v = Some(ordered[i - n as usize].args[0].clone());
                }
                let v = match v {
                    Some(v) => v,
                    None if num_args >= 3 => ops::convert_to(&row.args[2], data_type, Conversion::Convert, None)?,
                    None => Value::Null,
                };
                out.push((row.id, v));
            }
        }
        FirstValue | LastValue | NthValue => {
            for i in 0..size {
                let row = &ordered[i];
                let idx = fc.indexes(i, op)?;
                let v = match kind {
                    FirstValue => nth_value(ordered, idx.into_iter(), 0, ignore_nulls),
                    LastValue => nth_value(ordered, idx.into_iter().rev(), 0, ignore_nulls),
                    _ => {
                        let n = get_int(&row.args[1])?;
                        if n <= 0 {
                            return Err(DbException::get_invalid_value("nth row", &n.to_string()));
                        }
                        if from_last {
                            nth_value(ordered, idx.into_iter().rev(), n - 1, ignore_nulls)
                        } else {
                            nth_value(ordered, idx.into_iter(), n - 1, ignore_nulls)
                        }
                    }
                };
                out.push((row.id, v));
            }
        }
        RatioToReport => {
            let mut total: Option<f64> = None;
            for r in ordered {
                let v = &r.args[0];
                if !v.is_null() {
                    let d = to_double(v)?;
                    total = Some(total.map_or(d, |t| t + d));
                }
            }
            if total == Some(0.0) {
                total = None;
            }
            for r in ordered {
                let v = match total {
                    None => Value::Null,
                    Some(t) => {
                        if r.args[0].is_null() {
                            Value::Null
                        } else {
                            Value::Double(to_double(&r.args[0])? / t)
                        }
                    }
                };
                out.push((r.id, v));
            }
        }
    }
    Ok(())
}

fn to_double(v: &Value) -> R<f64> {
    match ops::convert_to(v, &TypeInfo::DOUBLE, Conversion::Convert, None)? {
        Value::Double(d) => Ok(d),
        _ => Err(DbException::internal("DOUBLE conversion")),
    }
}
