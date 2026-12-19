//! H2's expression optimizations that shape conditions (`optimize(session)` of `Comparison`, `ConditionAndOr`,
//! `ConditionAndOrN`, `ConditionNot`, `ConditionIn`, `BetweenPredicate`, `CompareLike`), `getNotIfPossible`,
//! `getCost`, and the deterministic visitor. They decide the order conditions are evaluated in, the conditions
//! an AND derives for indexes, and what `EXPLAIN` shows.

use super::query::{AndOr, Ex, Filter, PreparedSelect, Scope, children, fold, is_const};
use crate::engine::database::R;
use crate::expression::{CompareType, FunctionKind, LikeType};
use crate::value::Value;
use crate::value::ops::{self, Conversion};
use crate::value::type_info::{TypeInfo, vt};

/// `TypedValueExpression.UNKNOWN`.
pub fn unknown() -> Ex {
    Ex::Typed(Value::Null, TypeInfo::BOOLEAN)
}

/// `ValueExpression.getBoolean(value)`.
fn boolean(v: &Value) -> R<Ex> {
    Ok(match super::query::bool_of(v)? {
        None => unknown(),
        Some(b) => Ex::Const(Value::Boolean(b)),
    })
}

fn const_value(e: &Ex) -> Option<&Value> {
    match e {
        Ex::Const(v) | Ex::Typed(v, _) => Some(v),
        _ => None,
    }
}

fn is_null_const(e: &Ex) -> bool {
    const_value(e).is_some_and(Value::is_null)
}

/// An `ExpressionColumn` (of this query or an enclosing one).
fn is_column(e: &Ex) -> bool {
    matches!(e, Ex::Col { .. } | Ex::RowId { .. } | Ex::Outer { .. })
}

/// `Comparison.getReversedCompareType`.
pub fn reversed(t: CompareType) -> CompareType {
    match t {
        CompareType::Bigger => CompareType::Smaller,
        CompareType::BiggerEqual => CompareType::SmallerEqual,
        CompareType::Smaller => CompareType::Bigger,
        CompareType::SmallerEqual => CompareType::BiggerEqual,
        t => t,
    }
}

/// `Comparison.getNotCompareType`.
fn not_compare_type(t: CompareType) -> CompareType {
    match t {
        CompareType::Equal => CompareType::NotEqual,
        CompareType::NotEqual => CompareType::Equal,
        CompareType::EqualNullSafe => CompareType::NotEqualNullSafe,
        CompareType::NotEqualNullSafe => CompareType::EqualNullSafe,
        CompareType::Bigger => CompareType::SmallerEqual,
        CompareType::BiggerEqual => CompareType::Smaller,
        CompareType::Smaller => CompareType::BiggerEqual,
        CompareType::SmallerEqual => CompareType::Bigger,
        t => t,
    }
}

fn null_safe(t: CompareType) -> bool {
    matches!(t, CompareType::EqualNullSafe | CompareType::NotEqualNullSafe)
}

/// `Query.getCostAsExpression()`.
fn query_cost(q: &PreparedSelect) -> i32 {
    (10.0f64 + 10.0 * q.plan.cost).min(1_000_000.0) as i32
}

/// `Expression.getCost()`.
pub fn cost(e: &Ex) -> i32 {
    let sum = |l: &[Ex]| l.iter().map(cost).sum::<i32>();
    match e {
        Ex::Const(_) | Ex::Typed(..) | Ex::Param(_) | Ex::Default => 0,
        Ex::SeqValue { .. } | Ex::OnDuplicate { .. } | Ex::Now { .. } | Ex::General(_) | Ex::DomainValue(_) => 1,
        Ex::Rownum | Ex::Variable(..) => 0,
        Ex::SetVariable(_, x, _) => cost(x) + 1,
        Ex::Col { .. } | Ex::RowId { .. } | Ex::Outer { .. } => 2,
        Ex::Neg(x) | Ex::Cast(x, _) | Ex::DomainCast(x, _, _) => cost(x) + 1,
        Ex::Bin(_, a, b) | Ex::Cmp(_, a, b) | Ex::IntervalOp(_, a, b, _) | Ex::NumOp(_, a, b, _) => {
            cost(a) + cost(b) + 1
        }
        Ex::Concat(l) => l.len() as i32 + 1 + sum(l),
        Ex::And(l, _) | Ex::Or(l, _) => sum(l),
        Ex::Not(x) => cost(x),
        Ex::IsNull(x, _) | Ex::BoolTest(x, _, _) => cost(x) + 1,
        Ex::Like { left, right, .. } => cost(left) + cost(right) + 3,
        Ex::Between { expr, low, high, .. } => cost(expr) + cost(low) + cost(high) + 1,
        Ex::InList { left, values, .. } => {
            if values.iter().all(is_const) {
                cost(left)
            } else {
                cost(left) + sum(values)
            }
        }
        Ex::InArray { left, right, .. } => cost(left) + cost(right) + 10,
        Ex::WhenOperand(x) => cost(x),
        Ex::TypePred(x, _, _) => cost(x) + 1,
        Ex::Agg { .. } => 1,
        Ex::Func(kind, args) => match kind {
            // Function1
            FunctionKind::Lower
            | FunctionKind::Upper
            | FunctionKind::CharLength
            | FunctionKind::DayMonthName { .. }
            | FunctionKind::Cardinality
            | FunctionKind::ArrayMaxCardinality(_) => sum(args) + 1,
            // Function0_1
            FunctionKind::RandomUuid => 1 + sum(args),
            // Function2 / Function1_2
            FunctionKind::NullIf
            | FunctionKind::Left
            | FunctionKind::Right
            | FunctionKind::Abs
            | FunctionKind::Mod
            | FunctionKind::DateTime(..) => sum(args) + 1,
            // FunctionN
            _ => args.len() as i32 + 1 + sum(args),
        },
        Ex::Call(b, args, _) => b.cost(&args.iter().map(cost).collect::<Vec<_>>()),
        Ex::SearchedCase(w, x, _) => {
            let n = w.len() as i32 * 2 + x.is_some() as i32;
            let c: i32 = w.iter().map(|(a, b)| cost(a) + cost(b)).sum::<i32>() + x.as_deref().map(cost).unwrap_or(0);
            n + 1 + c
        }
        Ex::SimpleCase(o, w, x, _) => {
            let mut c = 1 + cost(o);
            let mut result = 0;
            for (ops, r) in w {
                c += sum(ops);
                result = result.max(cost(r));
            }
            if let Some(x) = x {
                result = result.max(cost(x));
            }
            c + result
        }
        Ex::Row(l) | Ex::Array(l, _) => 1 + sum(l),
        Ex::ArrayElement(a, i, _) => cost(a) + cost(i) + 1,
        Ex::Field(a, ..) => cost(a) + 1,
        Ex::RowAssign { row, .. } => row.as_deref().map_or(1, cost),
        Ex::ArraySet(_, idx, v) => sum(idx) + cost(v),
        Ex::ArrayQuery { query, .. } => query_cost(query),
        Ex::InQuery { left, query, .. } => cost(left) + query_cost(query),
        Ex::Subquery { query, .. } | Ex::Exists { query, .. } | Ex::Unique { query, .. } => query_cost(query),
    }
}

/// `isEverything(ExpressionVisitor.DETERMINISTIC_VISITOR)`.
pub fn deterministic(e: &Ex) -> bool {
    match e {
        Ex::Now { .. } | Ex::General(_) | Ex::SeqValue { .. } | Ex::Variable(..) | Ex::SetVariable(..) => false,
        Ex::Func(kind, args) => kind.is_deterministic() && args.iter().all(deterministic),
        Ex::Call(b, args, _) => b.is_deterministic() && args.iter().all(deterministic),
        Ex::Subquery { query, .. }
        | Ex::Exists { query, .. }
        | Ex::Unique { query, .. }
        | Ex::ArrayQuery { query, .. } => query_deterministic(query),
        Ex::InQuery { left, query, .. } => deterministic(left) && query_deterministic(query),
        _ => children(e).into_iter().all(deterministic),
    }
}

fn query_deterministic(q: &PreparedSelect) -> bool {
    !q.for_update && q.expressions.iter().chain(q.condition.iter()).chain(q.having.iter()).all(deterministic)
}

/// A pattern's characters with escapes resolved, or `None` when it uses `%` or `_` (`CompareLike.isFullMatch`);
/// `Err(())` for an escape character at the end (`invalidPattern`).
fn full_match(p: &str, esc: Option<char>) -> Result<Option<String>, ()> {
    let chars: Vec<char> = p.chars().collect();
    let mut out = String::new();
    let mut wildcard = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if esc == Some(c) {
            if i + 1 >= chars.len() {
                return Err(());
            }
            i += 1;
            out.push(chars[i]);
        } else if c == '%' || c == '_' {
            wildcard = true;
        } else {
            out.push(c);
        }
        i += 1;
    }
    Ok(if wildcard { None } else { Some(out) })
}

impl Scope<'_> {
    /// `getSQL(DEFAULT_SQL_FLAGS)` of an expression of this scope.
    fn sql_of(&self, e: &Ex) -> String {
        let outer: Vec<Vec<Filter>> = super::query::outer_filters();
        let aggs: &[super::query::AggDef] = self.aggregates.as_deref().map(|v| v.as_slice()).unwrap_or(&[]);
        let mut lv: Vec<super::plan::Level> =
            outer.iter().map(|f| super::plan::Level { filters: f, aggregates: &[] }).collect();
        lv.push(super::plan::Level { filters: self.filters, aggregates: aggs });
        super::plan::Sql::new(self.db).ex(&lv, e, 0)
    }

    /// `Condition.castToBoolean`.
    pub(crate) fn cast_to_boolean(&self, e: Ex) -> Ex {
        if self.type_of(&e).value_type == vt::BOOLEAN { e } else { Ex::Cast(Box::new(e), TypeInfo::BOOLEAN) }
    }

    /// `optimize(session)` of a node whose operands are optimized.
    pub(crate) fn optimize_node(&mut self, e: Ex) -> R<Ex> {
        match e {
            Ex::Cmp(t, l, r) => self.optimize_comparison(t, *l, *r),
            Ex::And(l, s) => self.optimize_and_or(true, l, s),
            Ex::Or(l, s) => self.optimize_and_or(false, l, s),
            Ex::Not(x) => self.optimize_not(*x),
            Ex::InList { left, not, values } => self.optimize_in(*left, not, values),
            Ex::Between { expr, not, symmetric, low, high } => {
                self.optimize_between(*expr, not, symmetric, *low, *high)
            }
            Ex::Like { left, right, escape, not, kind } => self.optimize_like(*left, *right, escape, not, kind),
            Ex::IsNull(x, not) if matches!(*x, Ex::Row(_)) => {
                // NullPredicate.optimize: NULL constants of a row value are dropped (IS NOT NULL is FALSE)
                let Ex::Row(items) = *x else { unreachable!() };
                if items.iter().any(is_null_const) {
                    if not {
                        return Ok(Ex::Const(Value::Boolean(false)));
                    }
                    let mut rest: Vec<Ex> = items.into_iter().filter(|e| !is_null_const(e)).collect();
                    let left = if rest.len() == 1 { rest.pop().unwrap() } else { Ex::Row(rest) };
                    return super::query::optimize(Ex::IsNull(Box::new(left), not), |x| self.type_of(x));
                }
                super::query::optimize(Ex::IsNull(Box::new(Ex::Row(items)), not), |x| self.type_of(x))
            }
            Ex::SearchedCase(w, e, t) => self.optimize_searched_case(w, e, t),
            Ex::Concat(l) => self.optimize_concat(l),
            other => super::query::optimize(other, |x| self.type_of(x)),
        }
    }

    /// `SearchedCase.optimize`: while the conditions are constant, the first TRUE one's result is the expression
    /// (the ELSE result or NULL when none is); a condition that is not constant keeps the whole CASE.
    fn optimize_searched_case(&mut self, w: Vec<(Ex, Ex)>, e: Option<Box<Ex>>, t: Option<TypeInfo>) -> R<Ex> {
        let mut decided = None;
        for (i, (c, _)) in w.iter().enumerate() {
            let (Ex::Const(v) | Ex::Typed(v, _)) = c else { break };
            if super::query::bool_of(v)? == Some(true) {
                decided = Some(Some(i));
                break;
            }
            if i + 1 == w.len() {
                decided = Some(None);
            }
        }
        match decided {
            Some(Some(i)) => Ok(w.into_iter().nth(i).expect("when").1),
            Some(None) => Ok(e.map_or(Ex::Const(Value::Null), |x| *x)),
            None => super::query::optimize(Ex::SearchedCase(w, e, t), |x| self.type_of(x)),
        }
    }

    /// `ConcatenationOperation.optimize` of a character string concatenation with constant and other operands:
    /// each run of constants becomes one value (empty strings dropped, a NULL makes the whole a typed NULL).
    /// Binary, JSON and array concatenations, the empty-string-as-NULL modes and a run that would leave a single
    /// operand (`CAST(x AS type)` unless the types are the same) are left as they are.
    fn optimize_concat(&mut self, l: Vec<Ex>) -> R<Ex> {
        let t = self.type_of(&Ex::Concat(l.clone()));
        // inlineArguments: a nested concatenation of the same type contributes its operands
        let mut flat: Vec<Ex> = Vec::with_capacity(l.len());
        for x in l {
            match x {
                Ex::Concat(inner) if self.type_of(&Ex::Concat(inner.clone())).value_type == t.value_type => {
                    flat.extend(inner)
                }
                other => flat.push(other),
            }
        }
        let l = flat;
        if self.db.mode.treat_empty_strings_as_null && t.value_type == vt::VARCHAR {
            return super::query::optimize(Ex::Func(FunctionKind::Concat, l), |x| self.type_of(x));
        }
        let partly_constant = l.iter().any(is_const) && !l.iter().all(is_const);
        if !partly_constant {
            return super::query::optimize(Ex::Concat(l), |x| self.type_of(x));
        }
        let is_empty = |v: &Value| match v {
            Value::Varchar(s) => s.is_empty(),
            Value::Varbinary(b) => b.is_empty(),
            Value::Array(a) => a.is_empty(),
            _ => false,
        };
        let combine = |a: Value, b: Value| -> R<Value> {
            Ok(match (a, b) {
                (Value::Varbinary(mut x), Value::Varbinary(y)) => {
                    x.extend(y);
                    Value::Varbinary(x)
                }
                (Value::Array(mut x), Value::Array(y)) => {
                    x.extend(y);
                    Value::Array(x)
                }
                (a, b) => Value::Varchar(format!("{}{}", ops::string_of(&a)?, ops::string_of(&b)?)),
            })
        };
        let const_of = |x: &Ex| -> R<Option<Value>> {
            match x {
                Ex::Const(v) | Ex::Typed(v, _) => {
                    Ok(Some(if v.is_null() { Value::Null } else { ops::convert_to(v, &t, Conversion::Convert, None)? }))
                }
                _ => Ok(None),
            }
        };
        let mut out: Vec<Ex> = Vec::new();
        let mut i = 0;
        while i < l.len() {
            let mut arg = l[i].clone();
            if let Some(mut v1) = const_of(&l[i])? {
                if v1.is_null() {
                    return Ok(Ex::Typed(Value::Null, t));
                }
                if is_empty(&v1) {
                    i += 1;
                    continue;
                }
                while i + 1 < l.len() {
                    let Some(v2) = const_of(&l[i + 1])? else { break };
                    if v2.is_null() {
                        return Ok(Ex::Typed(Value::Null, t));
                    }
                    if !is_empty(&v2) {
                        v1 = combine(v1, v2)?;
                    }
                    i += 1;
                }
                arg = Ex::Const(v1);
            }
            out.push(arg);
            i += 1;
        }
        if out.len() == 1 {
            let arg = out.pop().unwrap_or(Ex::Const(Value::Null));
            return Ok(if are_same_types(&self.type_of(&arg), &t) { arg } else { Ex::Cast(Box::new(arg), t) });
        }
        Ok(Ex::Concat(out))
    }

    /// `Comparison.optimize` (the operand types were checked when it was resolved).
    pub(crate) fn optimize_comparison(&mut self, mut t: CompareType, mut l: Ex, mut r: Ex) -> R<Ex> {
        if is_column(&r) && (is_const(&l) || matches!(l, Ex::Param(_))) {
            std::mem::swap(&mut l, &mut r);
            t = reversed(t);
        }
        if is_column(&l) {
            if let Some(v) = const_value(&r).cloned() {
                if v.is_null() && !null_safe(t) {
                    return Ok(unknown());
                }
                let col_type = self.type_of(&l);
                let const_type = ops::type_of(&v);
                let cvt = const_type.value_type;
                if cvt != col_type.value_type || cvt >= vt::ARRAY {
                    let res = TypeInfo::higher(&col_type, &const_type)?;
                    if cvt != res.value_type || cvt >= vt::ARRAY {
                        r = Ex::Const(ops::convert_to(&v, &res, Conversion::Convert, None)?);
                    }
                }
            }
        }
        if is_const(&l) && is_const(&r) {
            return boolean(&fold(&Ex::Cmp(t, Box::new(l), Box::new(r)))?);
        }
        if is_null_const(&l) || is_null_const(&r) {
            if !null_safe(t) {
                return Ok(unknown());
            }
            let e = if is_null_const(&l) { r } else { l };
            let ty = self.type_of(&e).value_type;
            if ty != vt::UNKNOWN && ty != vt::ROW {
                return Ok(Ex::IsNull(Box::new(e), t == CompareType::NotEqualNullSafe));
            }
            let (l, r) = (e, Ex::Const(Value::Null));
            return Ok(Ex::Cmp(t, Box::new(l), Box::new(r)));
        }
        Ok(Ex::Cmp(t, Box::new(l), Box::new(r)))
    }

    /// `ConditionNot.optimize`.
    pub(crate) fn optimize_not(&mut self, x: Ex) -> R<Ex> {
        if let Some(e) = self.not_if_possible(&x)? {
            return Ok(e);
        }
        if let Some(v) = const_value(&x) {
            if v.is_null() {
                return Ok(unknown());
            }
            return Ok(match super::query::bool_of(v)? {
                Some(b) => Ex::Const(Value::Boolean(!b)),
                None => unknown(),
            });
        }
        Ok(Ex::Not(Box::new(x)))
    }

    /// `getNotIfPossible(session)`, optimized; `None` when the negation stays a `ConditionNot`.
    fn not_if_possible(&mut self, e: &Ex) -> R<Option<Ex>> {
        Ok(Some(match e {
            Ex::Cmp(CompareType::SpatialIntersects, ..) => return Ok(None),
            Ex::Cmp(t, l, r) => self.optimize_comparison(not_compare_type(*t), (**l).clone(), (**r).clone())?,
            Ex::And(list, shape) | Ex::Or(list, shape) => {
                let and = matches!(e, Ex::And(..));
                let mut negated = Vec::with_capacity(list.len());
                for x in list {
                    negated.push(match self.not_if_possible(x)? {
                        Some(n) => n,
                        None => self.optimize_not(x.clone())?,
                    });
                }
                self.optimize_and_or(!and, negated, AndOr { n: shape.n, added: Vec::new() })?
            }
            Ex::IsNull(x, not) => {
                let t = self.type_of(x).value_type;
                if t == vt::UNKNOWN || t == vt::ROW {
                    return Ok(None);
                }
                Ex::IsNull(x.clone(), !not)
            }
            Ex::BoolTest(x, not, v) => Ex::BoolTest(x.clone(), !not, *v),
            Ex::Between { expr, not, symmetric, low, high } => {
                self.optimize_between((**expr).clone(), !not, *symmetric, (**low).clone(), (**high).clone())?
            }
            Ex::Like { left, right, escape, not, kind } => {
                self.optimize_like((**left).clone(), (**right).clone(), escape.clone(), !not, *kind)?
            }
            Ex::InList { left, not, values } => self.optimize_in((**left).clone(), !not, values.clone())?,
            Ex::TypePred(x, not, t) => Ex::TypePred(x.clone(), !not, t.clone()),
            // IsJsonPredicate.getNotIfPossible
            Ex::Call(crate::expression::builtin::Builtin::IsJson { not, unique, item, when_operand }, a, t) => Ex::Call(
                crate::expression::builtin::Builtin::IsJson { not: !not, unique: *unique, item: *item, when_operand: *when_operand },
                a.clone(),
                t.clone(),
            ),
            Ex::InArray { left, right, all, compare_type } => Ex::InArray {
                left: left.clone(),
                right: right.clone(),
                all: !all,
                compare_type: not_compare_type(*compare_type),
            },
            Ex::InQuery { left, not, query, correlated, all, compare } => Ex::InQuery {
                left: left.clone(),
                not: !not,
                query: query.clone(),
                correlated: *correlated,
                all: *all,
                compare: *compare,
            },
            Ex::Const(v) | Ex::Typed(v, _) => {
                if v.is_null() {
                    unknown()
                } else {
                    match super::query::bool_of(v)? {
                        Some(b) => Ex::Const(Value::Boolean(!b)),
                        None => unknown(),
                    }
                }
            }
            // ExpressionColumn.getNotIfPossible: column = FALSE / 0
            Ex::Col { .. } | Ex::Outer { .. } => {
                let zero = match self.type_of(e).value_type {
                    vt::BOOLEAN => Value::Boolean(false),
                    vt::TINYINT => Value::Tinyint(0),
                    vt::SMALLINT => Value::Smallint(0),
                    vt::INTEGER => Value::Integer(0),
                    vt::BIGINT => Value::Bigint(0),
                    vt::NUMERIC => Value::Numeric { unscaled: vec![0], scale: 0 },
                    vt::REAL => Value::Real(0.0),
                    vt::DOUBLE => Value::Double(0.0),
                    vt::DECFLOAT => Value::Decfloat { unscaled: vec![0], scale: 0, special: 0 },
                    _ => return Ok(None),
                };
                self.optimize_comparison(CompareType::Equal, e.clone(), Ex::Const(zero))?
            }
            Ex::Param(_) => {
                self.optimize_comparison(CompareType::Equal, e.clone(), Ex::Const(Value::Boolean(false)))?
            }
            // ConditionNot.getNotIfPossible
            Ex::Not(x) => self.cast_to_boolean((**x).clone()),
            _ => return Ok(None),
        }))
    }

    /// `ConditionAndOr.optimize` (two operands) and `ConditionAndOrN.optimize`.
    pub(crate) fn optimize_and_or(&mut self, and: bool, list: Vec<Ex>, shape: AndOr) -> R<Ex> {
        if shape.n || list.len() != 2 {
            return self.optimize_n(and, list, shape.added);
        }
        let mut it = list.into_iter();
        let (mut l, mut r) = (it.next().unwrap(), it.next().unwrap());
        if cost(&r) < cost(&l) {
            std::mem::swap(&mut l, &mut r);
        }
        let mut added = Vec::new();
        if and {
            if let (Ex::Cmp(..), Ex::Cmp(..)) = (&l, &r) {
                if let Some(a) = self.additional_and(&l, &r) {
                    added.push(self.optimize_node(a)?);
                }
            }
        } else if let Some(reduced) = self.reduce_or(&l, &r)? {
            return self.optimize_node(reduced);
        }
        let e = match self.optimize_if_constant(and, &l, &r)? {
            None => Ex::make(and, vec![l, r], AndOr { n: false, added }),
            Some(e) => e,
        };
        Ok(optimize_n_shape(e))
    }

    /// `ConditionAndOrN.optimize`.
    fn optimize_n(&mut self, and: bool, mut list: Vec<Ex>, mut added: Vec<Ex>) -> R<Ex> {
        list.sort_by_key(cost);
        merge(and, &mut list, 0);
        let mut i = 1;
        while i < list.len() {
            let (left, right) = (list[i - 1].clone(), list[i].clone());
            if and {
                if let (Ex::Cmp(..), Ex::Cmp(..)) = (&left, &right) {
                    if let Some(a) = self.additional_and(&left, &right) {
                        added.push(self.optimize_node(a)?);
                    }
                }
            } else if let Some(reduced) = self.reduce_or(&left, &right)? {
                list.remove(i);
                list[i - 1] = self.optimize_node(reduced)?;
                continue;
            }
            if let Some(e) = self.optimize_if_constant(and, &left, &right)? {
                list.remove(i);
                list[i - 1] = e;
                continue;
            }
            if merge(and, &mut list, i) {
                continue;
            }
            i += 1;
        }
        list.sort_by_key(cost);
        if list.len() == 1 {
            let e = list.pop().unwrap();
            return Ok(self.cast_to_boolean(e));
        }
        Ok(Ex::make(and, list, AndOr { n: true, added }))
    }

    /// The OR reductions of `ConditionAndOr` / `ConditionAndOrN` (`optimizeOr`, `ConditionIn.getAdditional`,
    /// `optimizeConditionAndOr`), not optimized yet.
    fn reduce_or(&mut self, l: &Ex, r: &Ex) -> R<Option<Ex>> {
        Ok(match (l, r) {
            (Ex::Cmp(..), Ex::Cmp(..)) => self.optimize_or(l, r),
            (Ex::InList { .. }, Ex::Cmp(..)) => self.in_additional(l, r),
            (Ex::Cmp(..), Ex::InList { .. }) => self.in_additional(r, l),
            (Ex::And(a, sa), Ex::And(b, sb)) if !sa.n && !sb.n => self.optimize_condition_and_or(a, b),
            _ => None,
        })
    }

    /// `Comparison.getAdditionalAnd`.
    fn additional_and(&self, a: &Ex, b: &Ex) -> Option<Ex> {
        let (Ex::Cmp(CompareType::Equal, l, r), Ex::Cmp(CompareType::Equal, l2, r2)) = (a, b) else { return None };
        let (lc, rc, l2c, r2c) = (is_const(l), is_const(r), is_const(l2), is_const(r2));
        let (ls, l2s, rs, r2s) = (self.sql_of(l), self.sql_of(l2), self.sql_of(r), self.sql_of(r2));
        let eq = |x: &Ex, y: &Ex| Some(Ex::Cmp(CompareType::Equal, Box::new(x.clone()), Box::new(y.clone())));
        if !(rc && r2c) && ls == l2s {
            eq(r, r2)
        } else if !(rc && l2c) && ls == r2s {
            eq(r, l2)
        } else if !(lc && r2c) && rs == l2s {
            eq(l, r2)
        } else if !(lc && l2c) && rs == r2s {
            eq(l, l2)
        } else {
            None
        }
    }

    /// `Comparison.optimizeOr`: `A = 1 OR A = 2` is `A IN(1, 2)`.
    fn optimize_or(&self, a: &Ex, b: &Ex) -> Option<Ex> {
        let (Ex::Cmp(CompareType::Equal, l, r), Ex::Cmp(CompareType::Equal, l2, r2)) = (a, b) else { return None };
        let (l2s, r2s) = (self.sql_of(l2), self.sql_of(r2));
        let in_list = |left: &Ex, x: &Ex, y: &Ex| {
            Some(Ex::InList { left: Box::new(left.clone()), not: false, values: vec![x.clone(), y.clone()] })
        };
        if deterministic(l) {
            let ls = self.sql_of(l);
            if ls == l2s {
                return in_list(l, r, r2);
            } else if ls == r2s {
                return in_list(l, r, l2);
            }
        }
        if deterministic(r) {
            let rs = self.sql_of(r);
            if rs == l2s {
                return in_list(r, l, r2);
            } else if rs == r2s {
                return in_list(r, l, l2);
            }
        }
        None
    }

    /// `ConditionIn.getAdditional` / `ConditionInConstantSet.getAdditional`: `A IN(1, 2) OR A = 3`.
    fn in_additional(&self, in_list: &Ex, cmp: &Ex) -> Option<Ex> {
        let Ex::InList { left, not: false, values } = in_list else { return None };
        if !deterministic(left) {
            return None;
        }
        let constant_set = values.iter().all(is_const);
        // Comparison.getIfEquals
        let Ex::Cmp(CompareType::Equal, cl, cr) = cmp else { return None };
        let sql = self.sql_of(left);
        let add = if self.sql_of(cl) == sql {
            (**cr).clone()
        } else if self.sql_of(cr) == sql {
            (**cl).clone()
        } else {
            return None;
        };
        if constant_set && !is_const(&add) {
            return None;
        }
        let mut v = values.clone();
        v.push(add);
        Some(Ex::InList { left: left.clone(), not: false, values: v })
    }

    /// `ConditionAndOr.optimizeConditionAndOr`: `(A AND B) OR (C AND B)` is `B AND (A OR C)`.
    fn optimize_condition_and_or(&self, left: &[Ex], right: &[Ex]) -> Option<Ex> {
        let (ll, lr, rl, rr) = (&left[0], &left[1], &right[0], &right[1]);
        let (rls, rrs) = (self.sql_of(rl), self.sql_of(rr));
        let and_or = |a: &Ex, b: &Ex, c: &Ex| {
            Ex::make(
                true,
                vec![a.clone(), Ex::make(false, vec![b.clone(), c.clone()], AndOr::default())],
                AndOr::default(),
            )
        };
        if deterministic(ll) {
            let lls = self.sql_of(ll);
            if lls == rls {
                return Some(and_or(ll, lr, rr));
            }
            if lls == rrs {
                return Some(and_or(ll, lr, rl));
            }
        }
        if deterministic(lr) {
            let lrs = self.sql_of(lr);
            if lrs == rls {
                return Some(and_or(lr, ll, rr));
            } else if lrs == rrs {
                return Some(and_or(lr, ll, rl));
            }
        }
        None
    }

    /// `ConditionAndOr.optimizeIfConstant`.
    fn optimize_if_constant(&self, and: bool, l: &Ex, r: &Ex) -> R<Option<Ex>> {
        let (lv, rv) = (const_value(l), const_value(r));
        let (lv, other) = match (lv, rv) {
            (None, None) => return Ok(None),
            (None, Some(v)) => (v, l),
            (Some(v), None) => (v, r),
            (Some(a), Some(b)) => {
                let (a, b) = (super::query::bool_of(a)?, super::query::bool_of(b)?);
                return Ok(Some(if and {
                    if a == Some(false) || b == Some(false) {
                        Ex::Const(Value::Boolean(false))
                    } else if a.is_none() || b.is_none() {
                        unknown()
                    } else {
                        Ex::Const(Value::Boolean(true))
                    }
                } else if a == Some(true) || b == Some(true) {
                    Ex::Const(Value::Boolean(true))
                } else if a.is_none() || b.is_none() {
                    unknown()
                } else {
                    Ex::Const(Value::Boolean(false))
                }));
            }
        };
        // optimizeConstant
        if lv.is_null() {
            return Ok(None);
        }
        let b = super::query::bool_of(lv)?.unwrap_or(false);
        Ok(Some(match (and, b) {
            (true, true) | (false, false) => self.cast_to_boolean(other.clone()),
            (true, false) => Ex::Const(Value::Boolean(false)),
            (false, true) => Ex::Const(Value::Boolean(true)),
        }))
    }

    /// `ConditionIn.optimize` (`optimize2`); the value types were checked when it was resolved.
    pub(crate) fn optimize_in(&mut self, left: Ex, not: bool, values: Vec<Ex>) -> R<Ex> {
        let constant = is_const(&left);
        if constant && is_null_const(&left) {
            return Ok(unknown());
        }
        let lt = self.type_of(&left);
        for v in &values {
            ops::check_comparable(&lt, &self.type_of(v))?;
        }
        let all_constant = values.iter().all(is_const);
        if constant && all_constant {
            return boolean(&fold(&Ex::InList { left: Box::new(left), not, values })?);
        }
        if values.len() == 1 {
            let t = if not { CompareType::NotEqual } else { CompareType::Equal };
            return self.optimize_comparison(t, left, values.into_iter().next().unwrap());
        }
        Ok(Ex::InList { left: Box::new(left), not, values })
    }

    /// `BetweenPredicate.optimize` (the operand types were checked when it was resolved).
    fn optimize_between(&mut self, expr: Ex, not: bool, symmetric: bool, low: Ex, high: Ex) -> R<Ex> {
        let (v, a, b) = (const_value(&expr).cloned(), const_value(&low).cloned(), const_value(&high).cloned());
        if let Some(v) = &v {
            if v.is_null() {
                return Ok(unknown());
            }
            if a.is_some() && b.is_some() {
                let e = Ex::Between { expr: Box::new(expr), not, symmetric, low: Box::new(low), high: Box::new(high) };
                return boolean(&fold(&e)?);
            }
        }
        if symmetric {
            if a.as_ref().is_some_and(Value::is_null) || b.as_ref().is_some_and(Value::is_null) {
                return Ok(unknown());
            }
        } else if a.as_ref().is_some_and(Value::is_null) && b.as_ref().is_some_and(Value::is_null) {
            return Ok(unknown());
        }
        if let (Some(a), Some(b)) = (&a, &b) {
            if !a.is_null()
                && !b.is_null()
                && crate::value::codec::compare_values(a, b, 0).ok() == Some(std::cmp::Ordering::Equal)
            {
                let t = if not { CompareType::NotEqual } else { CompareType::Equal };
                return self.optimize_comparison(t, expr, low);
            }
        }
        Ok(Ex::Between { expr: Box::new(expr), not, symmetric, low: Box::new(low), high: Box::new(high) })
    }

    /// `CompareLike.optimize`.
    fn optimize_like(&mut self, left: Ex, right: Ex, escape: Option<Box<Ex>>, not: bool, kind: LikeType) -> R<Ex> {
        if is_null_const(&left) {
            return Ok(unknown());
        }
        let escape_const = escape.as_deref().is_none_or(is_const);
        if is_const(&right) && escape_const {
            if is_const(&left) {
                let e = Ex::Like { left: Box::new(left), right: Box::new(right), escape, not, kind };
                return boolean(&fold(&e)?);
            }
            let r = const_value(&right).unwrap();
            if r.is_null() {
                return Ok(unknown());
            }
            let esc = match escape.as_deref().and_then(const_value) {
                Some(Value::Null) => return Ok(unknown()),
                Some(v) => v.get_string().and_then(|s| s.chars().next()),
                None => Some('\\'),
            };
            if kind != LikeType::Regexp {
                let Some(p) = r.get_string() else {
                    return Ok(Ex::Like { left: Box::new(left), right: Box::new(right), escape, not, kind });
                };
                let ignore_case = kind == LikeType::Ilike || self.type_of(&left).value_type == vt::VARCHAR_IGNORECASE;
                match full_match(&p, esc) {
                    Err(()) => return Ok(unknown()),
                    Ok(_) if p == "%" => {
                        // X LIKE '%': CASE WHEN X IS NOT NULL THEN TRUE ELSE UNKNOWN END
                        let case = Ex::SearchedCase(
                            vec![(Ex::IsNull(Box::new(left), true), Ex::Const(Value::Boolean(!not)))],
                            Some(Box::new(unknown())),
                            Some(TypeInfo::BOOLEAN),
                        );
                        return super::query::optimize(case, |x| self.type_of(x));
                    }
                    Ok(Some(s)) => {
                        let v = if ignore_case { Value::VarcharIgnorecase(s) } else { Value::Varchar(s) };
                        let t = if not { CompareType::NotEqual } else { CompareType::Equal };
                        return self.optimize_comparison(t, left, Ex::Const(v));
                    }
                    Ok(None) => {}
                }
            }
        }
        Ok(Ex::Like { left: Box::new(left), right: Box::new(right), escape, not, kind })
    }
}

/// `ConditionAndOrN.optimizeMerge(i)`: an operand of the same kind is spliced in.
fn merge(and: bool, list: &mut Vec<Ex>, i: usize) -> bool {
    let same = matches!((&list[i], and), (Ex::And(..), true) | (Ex::Or(..), false));
    if !same {
        return false;
    }
    let (Ex::And(inner, _) | Ex::Or(inner, _)) = list.remove(i) else { unreachable!() };
    for (k, x) in inner.into_iter().enumerate() {
        list.insert(i + k, x);
    }
    true
}

/// `ConditionAndOr.optimizeN`: `A AND (B AND C)` becomes one `ConditionAndOrN`.
fn optimize_n_shape(e: Ex) -> Ex {
    let (and, list, shape) = match e {
        Ex::And(l, s) if !s.n => (true, l, s),
        Ex::Or(l, s) if !s.n => (false, l, s),
        other => return other,
    };
    let mut it = list.into_iter();
    let (left, right) = (it.next().unwrap(), it.next().unwrap());
    let same = matches!((&right, and), (Ex::And(..), true) | (Ex::Or(..), false));
    if !same {
        return Ex::make(and, vec![left, right], shape);
    }
    let (Ex::And(r, rs) | Ex::Or(r, rs)) = right else { unreachable!() };
    let mut l = vec![left];
    l.extend(r);
    // a binary right side makes a new ConditionAndOrN; an N right side takes the left operand first
    let added = if rs.n { rs.added } else { Vec::new() };
    Ex::make(and, l, AndOr { n: true, added })
}

impl Ex {
    /// An AND (`and`) or OR node.
    pub fn make(and: bool, list: Vec<Ex>, shape: AndOr) -> Ex {
        if and { Ex::And(list, shape) } else { Ex::Or(list, shape) }
    }
}

/// `TypeInfo.areSameTypes`: the value types (and, for an array, its component's) and the extended type
/// information, whatever the precision and scale.
pub(crate) fn are_same_types(a: &TypeInfo, b: &TypeInfo) -> bool {
    use crate::value::type_info::ExtTypeInfo;
    let (mut a, mut b) = (a, b);
    loop {
        if a.value_type != b.value_type {
            return false;
        }
        if a.value_type != vt::ARRAY {
            return a.ext == b.ext;
        }
        match (&a.ext, &b.ext) {
            (Some(ExtTypeInfo::Array(x)), Some(ExtTypeInfo::Array(y))) => {
                a = x;
                b = y;
            }
            (x, y) => return x == y,
        }
    }
}
