//! `getPlanSQL(sqlFlags)` of prepared queries and DML (`Select`, `SelectUnion`, `TableValueConstructor`,
//! `TableFilter`, `IndexCondition`, `Insert` / `Update` / `Delete`) and `getSQL(sqlFlags)` of resolved
//! expressions, as `EXPLAIN` and result labels show them.

use super::ast::{UnionType, sort_order};
use super::query::{
    AggDef, DerivedSource, Ex, Filter, GlobalTarget, IndexCompare, IndexCondition, PreparedSelect, PreparedStatement,
    Qual,
};
use crate::engine::database::Database;
use crate::expression::sql::{compare_op, function_name, general_sql, ident, indent, now_sql};
use crate::expression::{BinaryOp, CompareType, FunctionKind, LikeType};
use crate::value::Value;
use crate::value::ops::{self, sql_flags::*};
use crate::value::type_info::vt;

/// The name scope of one query level: its filters and aggregates.
#[derive(Clone, Copy)]
pub struct Level<'a> {
    pub filters: &'a [Filter],
    pub aggregates: &'a [AggDef],
}

impl<'a> Level<'a> {
    pub fn of(p: &'a PreparedSelect) -> Level<'a> {
        Level { filters: &p.filters, aggregates: &p.aggregates }
    }
}

/// Renders expressions and queries; `levels` are the query levels in scope, innermost last.
pub struct Sql<'a> {
    pub db: &'a Database,
}

/// `StringUtils.indent(builder, s, 4, newline)`.
fn indent_nl(s: &str, newline: bool) -> String {
    let mut b = indent(s);
    if newline && !s.ends_with('\n') {
        b.push('\n');
    }
    b
}

/// `Expression.needParentheses()`.
fn needs_parentheses(e: &Ex) -> bool {
    matches!(
        e,
        Ex::Neg(_)
            | Ex::Bin(..)
            | Ex::NumOp(..)
            | Ex::IntervalOp(_, _, _, None)
            | Ex::Concat(_)
            | Ex::Cmp(..)
            | Ex::And(..)
            | Ex::Or(..)
            | Ex::Not(_)
            | Ex::IsNull(..)
            | Ex::BoolTest(..)
            | Ex::Like { .. }
            | Ex::Between { .. }
            | Ex::InList { .. }
            | Ex::InArray { .. }
            | Ex::WhenOperand(_)
            | Ex::TypePred(..)
            | Ex::InQuery { .. }
            | Ex::Call(crate::expression::builtin::Builtin::IsJson { .. }, ..)
            | Ex::Call(crate::expression::builtin::Builtin::DatePlusTime, ..)
            | Ex::Call(crate::expression::builtin::Builtin::TimeMultiply { .. }, ..)
    )
}

impl<'a> Sql<'a> {
    pub fn new(db: &'a Database) -> Sql<'a> {
        Sql { db }
    }

    /// `getSQL(builder, sqlFlags, AUTO_PARENTHESES)`.
    pub fn auto(&self, lv: &[Level], e: &Ex, flags: i32) -> String {
        if needs_parentheses(e) { format!("({})", self.ex(lv, e, flags)) } else { self.ex(lv, e, flags) }
    }

    fn list(&self, lv: &[Level], items: &[Ex], flags: i32) -> String {
        items.iter().map(|x| self.ex(lv, x, flags)).collect::<Vec<_>>().join(", ")
    }

    fn column_name(&self, f: &Filter, column: usize, flags: i32) -> String {
        match (&f.derived, f.table_id) {
            (Some(d), _) => ident(&d.columns[column].label, flags),
            (None, Some(t)) => ident(&self.db.table(t).columns[column].name, flags),
            (None, None) => String::new(),
        }
    }

    fn qualified(&self, qual: &Qual, name: String, flags: i32) -> String {
        let mut b = String::new();
        if let Some(q) = &qual.0 {
            if let Some(s) = &q.0 {
                b.push_str(&ident(s, flags));
                b.push('.');
            }
            b.push_str(&ident(&q.1, flags));
            b.push('.');
        }
        b.push_str(&name);
        b
    }

    /// `getUnenclosedSQL(builder, sqlFlags)`.
    pub fn ex(&self, lv: &[Level], e: &Ex, flags: i32) -> String {
        match e {
            Ex::Const(v) => ops::get_sql_flags(v, flags),
            Ex::Typed(v, t) => {
                if v.is_null() && t.value_type == vt::BOOLEAN {
                    "UNKNOWN".to_string()
                } else {
                    format!("CAST({} AS {})", ops::get_sql_flags(v, flags | NO_CASTS), t.sql())
                }
            }
            Ex::Default => "DEFAULT".to_string(),
            Ex::OnDuplicate { name, .. } => format!("VALUES({})", ident(name, flags)),
            Ex::SeqValue { id, current } => {
                let s = &self.db.sequences[id];
                format!(
                    "{} VALUE FOR {}.{}",
                    if *current { "CURRENT" } else { "NEXT" },
                    ident(&s.schema, flags),
                    ident(&s.name, flags)
                )
            }
            Ex::Param(i) => format!("?{}", i + 1),
            Ex::Col { filter, column, qual } => {
                let f = &lv[lv.len() - 1].filters[*filter];
                self.qualified(qual, self.column_name(f, *column, flags), flags)
            }
            Ex::RowId { qual, .. } => self.qualified(qual, "_ROWID_".to_string(), flags),
            Ex::Outer { depth, filter, column, qual, .. } => {
                let f = &lv[lv.len() - 1 - depth].filters[*filter];
                self.qualified(qual, self.column_name(f, *column, flags), flags)
            }
            Ex::Neg(x) => format!("- {}", self.auto(lv, x, flags)),
            Ex::Bin(op, a, b) | Ex::NumOp(op, a, b, _) => {
                let o = match op {
                    BinaryOp::Plus => "+",
                    BinaryOp::Minus => "-",
                    BinaryOp::Multiply => "*",
                    BinaryOp::Divide => "/",
                };
                format!("{} {o} {}", self.auto(lv, a, flags), self.auto(lv, b, flags))
            }
            Ex::DomainValue(_) => "VALUE".to_string(),
            Ex::Rownum => "ROWNUM()".to_string(),
            Ex::Variable(name, _) => format!("@{}", ident(name, flags)),
            Ex::SetVariable(name, x, _) => {
                format!("SET(@{}, {})", ident(name, flags), self.ex(lv, x, flags))
            }
            // IntervalOperation.getUnenclosedSQL
            Ex::IntervalOp(o, a, b, t) => {
                let inner = format!(
                    "{} {} {}",
                    self.auto(lv, a, flags),
                    crate::expression::interval_op::token(*o),
                    self.auto(lv, b, flags)
                );
                match t {
                    Some(t) => format!("({inner}) {}", crate::expression::interval_op::forced_type_sql(t)),
                    None => inner,
                }
            }
            Ex::Concat(l) => l.iter().map(|x| self.auto(lv, x, flags)).collect::<Vec<_>>().join(" || "),
            Ex::Cmp(t, a, b) => {
                // Comparison.getWhenSQL: an ANY aggregate on the right is always parenthesized
                let right = match &**b {
                    Ex::Agg { slot }
                        if lv.last().and_then(|l| l.aggregates.get(*slot)).is_some_and(|x| {
                            x.kind == crate::expression::AggregateType::Any
                                && x.window.as_ref().is_none_or(|w| w.function.is_none())
                        }) =>
                    {
                        format!("({})", self.ex(lv, b, flags))
                    }
                    _ => self.auto(lv, b, flags),
                };
                format!("{} {} {}", self.auto(lv, a, flags), compare_op(*t), right)
            }
            Ex::And(l, _) | Ex::Or(l, _) => {
                let op = if matches!(e, Ex::And(..)) { "\n    AND " } else { "\n    OR " };
                l.iter().map(|x| self.auto(lv, x, flags)).collect::<Vec<_>>().join(op)
            }
            Ex::Not(x) => format!("NOT {}", self.auto(lv, x, flags)),
            Ex::IsNull(x, not) => format!("{} IS {}NULL", self.auto(lv, x, flags), if *not { "NOT " } else { "" }),
            Ex::BoolTest(x, not, value) => format!(
                "{} IS{} {}",
                self.auto(lv, x, flags),
                if *not { " NOT" } else { "" },
                match value {
                    None => "UNKNOWN",
                    Some(true) => "TRUE",
                    Some(false) => "FALSE",
                }
            ),
            Ex::Like { left, right, escape, not, kind } => {
                let mut b = self.auto(lv, left, flags);
                if *not {
                    b.push_str(" NOT");
                }
                b.push_str(match kind {
                    LikeType::Like => " LIKE ",
                    LikeType::Ilike => " ILIKE ",
                    LikeType::Regexp => " REGEXP ",
                });
                b.push_str(&self.auto(lv, right, flags));
                if let Some(x) = escape {
                    b.push_str(" ESCAPE ");
                    b.push_str(&self.auto(lv, x, flags));
                }
                b
            }
            Ex::Between { expr, not, symmetric, low, high } => format!(
                "{}{} BETWEEN {}{} AND {}",
                self.auto(lv, expr, flags),
                if *not { " NOT" } else { "" },
                if *symmetric { "SYMMETRIC " } else { "" },
                self.auto(lv, low, flags),
                self.auto(lv, high, flags)
            ),
            Ex::InList { left, not, values } => format!(
                "{}{} IN({})",
                self.auto(lv, left, flags),
                if *not { " NOT" } else { "" },
                self.list(lv, values, flags)
            ),
            Ex::WhenOperand(x) => self.ex(lv, x, flags),
            Ex::TypePred(x, not, types) => format!(
                "{} IS{} OF ({})",
                self.auto(lv, x, flags),
                if *not { " NOT" } else { "" },
                types.iter().map(|t| t.sql()).collect::<Vec<_>>().join(", ")
            ),
            // ConditionInArray.getUnenclosedSQL
            Ex::InArray { left, right, all, compare_type } => format!(
                "{} {}{}{})",
                self.auto(lv, left, flags),
                crate::expression::sql::compare_op(*compare_type),
                if *all { " ALL(" } else { " ANY(" },
                self.auto(lv, right, flags)
            ),
            Ex::Agg { slot } => match lv.last().and_then(|l| l.aggregates.get(*slot)) {
                Some(a) => self.aggregate(lv, a, flags),
                None => "?".to_string(),
            },
            Ex::Func(FunctionKind::DateTime(f, field), args) => {
                let a: Vec<String> = args.iter().map(|x| self.ex(lv, x, flags)).collect();
                crate::expression::date_time_fn::sql(*f, *field, &a)
            }
            Ex::Func(FunctionKind::Substring, args) => {
                let mut b = format!("SUBSTRING({} FROM {}", self.ex(lv, &args[0], flags), self.ex(lv, &args[1], flags));
                if let Some(x) = args.get(2) {
                    b.push_str(" FOR ");
                    b.push_str(&self.ex(lv, x, flags));
                }
                b.push(')');
                b
            }
            Ex::Func(kind, args) => format!("{}({})", function_name(*kind), self.list(lv, args, flags)),
            Ex::Call(crate::expression::builtin::Builtin::Java(j), args, _) => j
                .sql(&args.iter().map(|x| self.ex(lv, x, flags)).collect::<Vec<_>>(), &|n| {
                    crate::expression::sql::ident(n, flags)
                }),
            Ex::Call(b, args, _) => {
                use crate::expression::builtin::Builtin as B;
                let operator = matches!(
                    b,
                    B::AtTimeZone
                        | B::AtTimeZoneLocalInput
                        | B::AtLocal
                        | B::FormatJson
                        | B::IsJson { .. }
                        | B::DatePlusTime
                        | B::TimeMultiply { .. }
                );
                crate::expression::builtin::sql(
                    *b,
                    &args
                        .iter()
                        .map(|x| if operator { self.auto(lv, x, flags) } else { self.ex(lv, x, flags) })
                        .collect::<Vec<_>>(),
                )
            }
            Ex::Now { function, scale } => now_sql(*function, *scale),
            Ex::General(g) => general_sql(*g).to_string(),
            // CastSpecification with a template: getValueWithTemplate under the cast
            Ex::Cast(x, t) if matches!(**x, Ex::Call(crate::expression::builtin::Builtin::CastTemplate { .. }, ..)) => {
                let Ex::Call(_, args, _) = &**x else { unreachable!() };
                let f = if matches!(args[0], Ex::Const(_)) { flags | NO_CASTS } else { flags };
                format!("CAST({} AS {} FORMAT {})", self.ex(lv, &args[0], f), t.sql(), self.auto(lv, &args[1], flags))
            }
            Ex::Cast(x, t) => {
                let f = if matches!(**x, Ex::Const(_)) { flags | NO_CASTS } else { flags };
                format!("CAST({} AS {})", self.ex(lv, x, f), t.sql())
            }
            Ex::DomainCast(x, _, d) => {
                let f = if matches!(**x, Ex::Const(_)) { flags | NO_CASTS } else { flags };
                let d =
                    self.db.domains.get(d).map(|d| format!("{}.{}", ident(&d.schema, flags), ident(&d.name, flags)));
                format!("CAST({} AS {})", self.ex(lv, x, f), d.unwrap_or_default())
            }
            Ex::SearchedCase(whens, else_result, _) => {
                let mut b = String::from("CASE");
                for (c, r) in whens {
                    b.push_str(&format!(" WHEN {} THEN {}", self.ex(lv, c, flags), self.ex(lv, r, flags)));
                }
                if let Some(x) = else_result {
                    b.push_str(&format!(" ELSE {}", self.ex(lv, x, flags)));
                }
                b.push_str(" END");
                b
            }
            Ex::SimpleCase(operand, whens, else_result, _) => {
                let mut b = format!("CASE {}", self.ex(lv, operand, flags));
                for (c, r) in whens {
                    b.push_str(" WHEN");
                    for (i, x) in c.iter().enumerate() {
                        if i > 0 {
                            b.push(',');
                        }
                        b.push_str(&self.when_sql(lv, x, flags));
                    }
                    b.push_str(&format!(" THEN {}", self.ex(lv, r, flags)));
                }
                if let Some(x) = else_result {
                    b.push_str(&format!(" ELSE {}", self.ex(lv, x, flags)));
                }
                b.push_str(" END");
                b
            }
            Ex::Row(items) => format!("ROW ({})", self.list(lv, items, flags)),
            Ex::Array(items, _) => format!("ARRAY [{}]", self.list(lv, items, flags)),
            Ex::ArrayElement(a, i, _) => format!("{}[{}]", self.auto(lv, a, flags), self.ex(lv, i, flags)),
            Ex::ArraySet(_, idx, v) => {
                let idx: String = idx.iter().map(|i| format!("[{}]", self.ex(lv, i, flags))).collect();
                format!("{idx} = {}", self.ex(lv, v, flags))
            }
            Ex::RowAssign { row: Some(r), .. } => self.ex(lv, r, flags),
            Ex::RowAssign { .. } => String::new(),
            Ex::Field(a, _, name, _) => {
                format!("({}).{}", self.ex(lv, a, flags), crate::expression::sql::ident(name, flags))
            }
            // ArrayConstructorByQuery.getUnenclosedSQL
            Ex::ArrayQuery { query, .. } => format!("ARRAY ({})", indent(&self.query(lv, query, flags)).trim_end()),
            // ConditionInQuery.getUnenclosedSQL / getWhenSQL
            Ex::InQuery { left, not, query, all, compare, .. } => {
                let outer_not = *not && (*all || *compare != CompareType::Equal);
                let op = crate::expression::sql::compare_op(*compare);
                let when = if *all {
                    format!("{op} ALL")
                } else if *compare == CompareType::Equal {
                    format!("{} IN", if *not { " NOT" } else { "" })
                } else {
                    format!(" {op} ANY")
                };
                let b = format!("{}{when}({})", self.auto(lv, left, flags), indent(&self.query(lv, query, flags)));
                if outer_not { format!("NOT ({b})") } else { b }
            }
            Ex::Subquery { query, .. } => format!("({})", self.query(lv, query, flags)),
            Ex::Exists { query, .. } => format!("EXISTS({})", indent(&self.query(lv, query, flags))),
            Ex::Unique { query, nulls, .. } => format!(
                "UNIQUE{}({})",
                match nulls {
                    crate::command::ast::NullsDistinct::Distinct => "",
                    crate::command::ast::NullsDistinct::AllDistinct => " NULLS ALL DISTINCT",
                    crate::command::ast::NullsDistinct::NotDistinct => " NULLS NOT DISTINCT",
                },
                indent(&self.query(lv, query, flags))
            ),
        }
    }

    /// `Expression.getWhenSQL`: a simple CASE operand (a plain value is ` <value>`).
    fn when_sql(&self, lv: &[Level], e: &Ex, flags: i32) -> String {
        let Ex::WhenOperand(x) = e else { return format!(" {}", self.ex(lv, e, flags)) };
        // the condition's getWhenSQL: everything after its left operand
        let full = self.ex(lv, x, flags);
        let left = match &**x {
            Ex::Cmp(_, l, _) | Ex::IsNull(l, _) | Ex::BoolTest(l, _, _) | Ex::TypePred(l, _, _) => {
                Some(self.auto(lv, l, flags))
            }
            Ex::Like { left, .. } | Ex::InList { left, .. } | Ex::InQuery { left, .. } | Ex::InArray { left, .. } => {
                Some(self.auto(lv, left, flags))
            }
            Ex::Between { expr, .. } => Some(self.auto(lv, expr, flags)),
            Ex::Call(crate::expression::builtin::Builtin::IsJson { .. }, a, _) => Some(self.auto(lv, &a[0], flags)),
            _ => None,
        };
        match left {
            Some(l) if full.starts_with(&l) => full[l.len()..].to_string(),
            _ => format!(" {full}"),
        }
    }

    /// `Aggregate.getUnenclosedSQL`.
    fn aggregate(&self, lv: &[Level], a: &AggDef, flags: i32) -> String {
        if let Some(w) = &a.window {
            if let Some(f) = &w.function {
                let args = f.args.iter().map(|x| self.ex(lv, x, flags)).collect::<Vec<_>>().join(", ");
                let mut b = crate::expression::sql::window_function_head(f.kind, &args, f.from_last, f.ignore_nulls);
                b.push(' ');
                b.push_str(&crate::expression::sql::window_sql(
                    &w.spec,
                    &|x| self.ex(lv, x, flags),
                    f.kind.requires_window_ordering(),
                ));
                return b;
            }
        }
        let f = |x: &Ex| self.ex(lv, x, flags);
        let mut args: Vec<String> = a.arg.iter().map(f).collect();
        args.extend(a.extra.iter().map(f));
        let order: Vec<(String, i32)> = a.order.iter().map(|(e, t)| (f(e), *t)).collect();
        let la = a.listagg.as_ref().map(|l| crate::expression::ListaggArgs {
            separator: l.separator.as_ref().map(f),
            truncate: l.truncate,
            filter: l.filter.as_ref().map(f),
            without_count: l.without_count,
        });
        let mut b = crate::expression::sql::aggregate_sql(a.kind, a.distinct, &args, &order, la.as_ref(), flags);
        if let Some(f) = &a.filter {
            b.push_str(&format!(" FILTER (WHERE {})", self.ex(lv, f, flags)));
        }
        if let Some(w) = &a.window {
            b.push(' ');
            b.push_str(&crate::expression::sql::window_sql(&w.spec, &|x| self.ex(lv, x, flags), false));
        }
        b
    }

    // ---------------------------------------------------------------------------------------------------
    // queries

    /// `Query.getPlanSQL(sqlFlags)`; `outer` are the enclosing levels.
    pub fn query(&self, outer: &[Level], p: &PreparedSelect, flags: i32) -> String {
        let body = self.query_body(outer, p, flags);
        if p.plan.with.is_empty() {
            return body;
        }
        // Query.writeWithList
        let mut b = String::from("WITH ");
        if p.plan.with.iter().any(|w| w.recursive) {
            b.push_str(" RECURSIVE ");
        }
        for (i, w) in p.plan.with.iter().enumerate() {
            if i > 0 {
                b.push_str(",\n");
            }
            b.push_str(&ident(&w.name, flags));
            b.push('(');
            b.push_str(&w.columns.iter().map(|c| ident(c, flags)).collect::<Vec<_>>().join(", "));
            b.push_str(") AS (\n");
            b.push_str(&indent_nl(&w.sql, true));
            b.push(')');
        }
        b.push('\n');
        b.push_str(&body);
        b
    }

    fn query_body(&self, outer: &[Level], p: &PreparedSelect, flags: i32) -> String {
        let mut lv: Vec<Level> = outer.to_vec();
        lv.push(Level::of(p));
        if p.plan.wrapper {
            return self.wrapper(&lv, p, flags);
        }
        let mut b = String::new();
        if p.plan.explicit_table {
            b.push_str("TABLE ");
            b.push_str(&self.filter(&lv, &p.filters, p.order.first().copied().unwrap_or(0), false, flags));
        } else {
            b.push_str("SELECT");
            // Select.getPlanSQL: DISTINCT ON(...) or DISTINCT
            if p.distinct && p.plan.distinct_on.is_none() {
                b.push_str(" DISTINCT");
            }
            if let Some(on) = &p.plan.distinct_on {
                let list: Vec<String> = on.iter().map(|&i| self.ex(&lv, &p.expressions[i], flags)).collect();
                b.push_str(&format!(" DISTINCT ON({})", list.join(", ")));
            }
            for i in 0..p.visible {
                if i > 0 {
                    b.push(',');
                }
                b.push('\n');
                let mut x = self.ex(&lv, &p.expressions[i], flags);
                if let Some(Some(a)) = p.plan.aliases.get(i) {
                    x.push_str(" AS ");
                    x.push_str(&ident(a, flags));
                }
                b.push_str(&indent(&x));
            }
            if !p.plan.no_from {
                b.push_str("\nFROM ");
                for (k, &f) in p.order.iter().enumerate() {
                    if k > 0 {
                        b.push('\n');
                    }
                    b.push_str(&self.filter(&lv, &p.filters, f, k > 0, flags));
                }
            }
            self.clause(&lv, p, "WHERE", GlobalTarget::Where, &p.condition, flags, &mut b);
            if !p.group_by.is_empty() {
                b.push_str("\nGROUP BY ");
                b.push_str(&self.list(&lv, &p.group_by, flags));
            } else if p.group_query
                && p.having.is_none()
                && !p.plan.global.iter().any(|(t, _)| *t == GlobalTarget::Having)
                // containsAggregate: an Alias has no subexpressions, so an aliased aggregate does not count
                && !p.expressions[..p.visible]
                    .iter()
                    .enumerate()
                    .any(|(i, e)| !matches!(p.plan.aliases.get(i), Some(Some(_))) && contains_aggregate(e))
            {
                b.push_str("\nGROUP BY ()");
            }
            self.clause(&lv, p, "HAVING", GlobalTarget::Having, &p.having, flags, &mut b);
        }
        self.clause(&lv, p, "QUALIFY", GlobalTarget::Qualify, &p.qualify, flags, &mut b);
        self.end_of_query(&lv, p, flags, &mut b);
        if p.for_update {
            b.push_str("\nFOR UPDATE");
        }
        if flags & ADD_PLAN_INFORMATION != 0 {
            if p.plan.quick_aggregate {
                b.push_str("\n/* direct lookup */");
            }
            if p.plan.distinct_query {
                b.push_str("\n/* distinct */");
            }
            if p.plan.index_sorted == i32::MAX {
                b.push_str("\n/* index sorted */");
            } else if p.plan.index_sorted > 0 {
                b.push_str(&format!("\n/* index sorted: {} of {} columns */", p.plan.index_sorted, p.sort.len()));
            }
            if p.group_query && p.plan.group_sorted {
                b.push_str("\n/* group sorted */");
            }
        }
        b
    }

    /// A WHERE, HAVING or QUALIFY clause: the query's own condition and the one `Query.addGlobalCondition` added
    /// (`ConditionLocalAndGlobal.getUnenclosedSQL`).
    #[allow(clippy::too_many_arguments)]
    fn clause(
        &self,
        lv: &[Level],
        p: &PreparedSelect,
        keyword: &str,
        target: GlobalTarget,
        local: &Option<Ex>,
        flags: i32,
        b: &mut String,
    ) {
        let global = p.plan.global.iter().find(|(t, _)| *t == target).map(|(_, g)| g);
        let text = match (local, global) {
            (None, None) => return,
            (Some(l), None) => self.ex(lv, l, flags),
            (None, Some(g)) => self.ex(lv, g, flags),
            (Some(l), Some(g)) => {
                format!("{}\n    _LOCAL_AND_GLOBAL_ {}", self.auto(lv, l, flags), self.auto(lv, g, flags))
            }
        };
        b.push('\n');
        b.push_str(keyword);
        b.push(' ');
        b.push_str(&text);
    }

    /// `SelectUnion.getPlanSQL` / `TableValueConstructor.getPlanSQL` for a query prepared over its derived filter.
    fn wrapper(&self, lv: &[Level], p: &PreparedSelect, flags: i32) -> String {
        let outer = &lv[..lv.len() - 1];
        let d = p.filters[0].derived.as_ref().unwrap();
        let mut b = String::new();
        match &d.source {
            DerivedSource::Union { union_type, left, right } => {
                b.push('(');
                b.push_str(&self.query(outer, left, flags));
                b.push_str(match union_type {
                    UnionType::UnionAll => ")\nUNION ALL\n(",
                    UnionType::Union => ")\nUNION\n(",
                    UnionType::Intersect => ")\nINTERSECT\n(",
                    UnionType::Except => ")\nEXCEPT\n(",
                });
                b.push_str(&self.query(outer, right, flags));
                b.push(')');
            }
            DerivedSource::Values(rows) => b.push_str(&self.values(outer, rows, flags)),
            _ => {}
        }
        self.end_of_query(lv, p, flags, &mut b);
        if p.for_update {
            b.push_str("\nFOR UPDATE");
        }
        b
    }

    /// `TableValueConstructor.getValuesSQL`.
    fn values(&self, lv: &[Level], rows: &[Vec<Ex>], flags: i32) -> String {
        let rows: Vec<String> = rows.iter().map(|r| format!("({})", self.list(lv, r, flags))).collect();
        format!("VALUES {}", rows.join(", "))
    }

    /// `Query.appendEndOfQueryToSQL`.
    fn end_of_query(&self, lv: &[Level], p: &PreparedSelect, flags: i32, b: &mut String) {
        if !p.sort.is_empty() {
            b.push_str("\nORDER BY ");
            for (i, t) in p.sort.iter().enumerate() {
                if i > 0 {
                    b.push_str(", ");
                }
                if t.column < p.visible {
                    b.push_str(&(t.column + 1).to_string());
                } else {
                    b.push_str(&self.ex(lv, &p.expressions[t.column], flags));
                }
                if t.sort_type & sort_order::DESCENDING != 0 {
                    b.push_str(" DESC");
                }
                if t.sort_type & sort_order::NULLS_FIRST != 0 {
                    b.push_str(" NULLS FIRST");
                } else if t.sort_type & sort_order::NULLS_LAST != 0 {
                    b.push_str(" NULLS LAST");
                }
            }
        }
        let outer = &lv[..lv.len() - 1];
        let mut count_lv: Vec<Level> = outer.to_vec();
        count_lv.push(Level { filters: &[], aggregates: &[] });
        if let Some(o) = &p.offset {
            let count = self.ex(&count_lv, o, flags);
            b.push_str(&format!("\nOFFSET {count}{}", if count == "1" { " ROW" } else { " ROWS" }));
        }
        if let Some(f) = &p.fetch {
            b.push_str(&format!("\nFETCH {}", if p.offset.is_some() { "NEXT" } else { "FIRST" }));
            let count = self.ex(&count_lv, f, flags);
            let with_count = p.plan.fetch_percent || count != "1";
            if with_count {
                b.push(' ');
                b.push_str(&count);
                if p.plan.fetch_percent {
                    b.push_str(" PERCENT");
                }
            }
            b.push_str(if with_count { " ROWS" } else { " ROW" });
            b.push_str(if p.plan.with_ties { " WITH TIES" } else { " ONLY" });
        }
    }

    /// `Table.getSQL` of a filter's table.
    fn table_sql(&self, lv: &[Level], f: &Filter, flags: i32) -> String {
        if let Some(name) = &f.cte {
            return ident(name, flags);
        }
        if let Some(v) = f.view.and_then(|v| self.db.views.get(&v)) {
            return format!("{}.{}", ident(&v.schema, flags), ident(&v.name, flags));
        }
        if let Some(t) = f.table_id {
            let t = self.db.table(t);
            return format!("{}.{}", ident(&t.schema, flags), ident(&t.name, flags));
        }
        match f.derived.as_deref().map(|d| &d.source) {
            None => "DUAL".to_string(),
            // TableValueConstructor.toTable: a plain VALUES is its TableValueConstructorTable
            Some(DerivedSource::Query(q)) if tvc_rows(q).is_some() => {
                format!("({})", self.values(&lv[..lv.len() - 1], tvc_rows(q).unwrap(), flags))
            }
            // DerivedTable: the query's SQL as prepared (`DEFAULT_SQL_FLAGS`)
            Some(DerivedSource::Query(q)) => format!("(\n{})", indent_nl(&self.query(&lv[..lv.len() - 1], q, 0), true)),
            Some(DerivedSource::Values(rows)) => format!("({})", self.values(&lv[..lv.len() - 1], rows, flags)),
            Some(DerivedSource::Union { .. }) => String::new(),
            Some(DerivedSource::Range { min, max, step }) => {
                let none = [Level { filters: &[], aggregates: &[] }];
                let mut b = format!("SYSTEM_RANGE({}, {}", self.ex(&none, min, flags), self.ex(&none, max, flags));
                if let Some(s) = step {
                    b.push_str(", ");
                    b.push_str(&self.ex(&none, s, flags));
                }
                b.push(')');
                b
            }
            Some(DerivedSource::Meta(m)) => {
                format!("{}.{}", ident(&f.schema, flags), ident(super::information_schema::name(*m), flags))
            }
            Some(DerivedSource::Recursive { .. }) | Some(DerivedSource::WorkTable(_)) => String::new(),
            // DataChangeDeltaTable.getSQL
            Some(DerivedSource::DeltaTable { option, sql, .. }) => format!("{} TABLE ({sql})", option.name()),
            // CSVReadFunction.getSQL
            Some(DerivedSource::CsvRead { args }) => {
                let none = [Level { filters: &[], aggregates: &[] }];
                format!("CSVREAD({})", self.list(&none, args, flags))
            }
            // FunctionTable.getSQL
            Some(DerivedSource::JavaTable { java, args }) => {
                let none = [Level { filters: &[], aggregates: &[] }];
                let args = args.iter().map(|a| self.list(&none, std::slice::from_ref(a), flags)).collect::<Vec<_>>();
                java.sql(&args, &|n| crate::schema::quoted(n))
            }
            // ArrayTableFunction.getSQL
            Some(DerivedSource::ArrayTable { function, args, ordinality }) => {
                let none = [Level { filters: &[], aggregates: &[] }];
                if *function == 0 {
                    let mut b = format!("UNNEST({})", self.list(&none, args, flags));
                    if *ordinality {
                        b.push_str(" WITH ORDINALITY");
                    }
                    b
                } else {
                    let cols = f.table_function_columns.clone().unwrap_or_default();
                    let parts: Vec<String> = args
                        .iter()
                        .zip(&cols)
                        .map(|(a, (n, t))| {
                            format!(
                                "{} {}={}",
                                ident(n, flags),
                                t.as_ref().map(|t| t.sql()).unwrap_or_default(),
                                self.ex(&none, a, flags)
                            )
                        })
                        .collect();
                    format!("{}({})", if *function == 2 { "TABLE_DISTINCT" } else { "TABLE" }, parts.join(", "))
                }
            }
        }
    }

    /// `Index.getPlanSQL()` of a filter's index.
    fn index_plan(&self, lv: &[Level], f: &Filter) -> String {
        if let Some(i) = f.index {
            let x = &self.db.indexes[&i];
            return format!("{}.{}", ident(&x.schema, TRACE), ident(&x.name, TRACE));
        }
        if let Some(t) = f.table_id {
            let t = self.db.table(t);
            return format!("{}.{}.tableScan", ident(&t.schema, TRACE), ident(&t.name, TRACE));
        }
        match f.derived.as_deref().map(|d| &d.source) {
            None => "dual index".to_string(),
            Some(DerivedSource::Query(q)) if f.view.is_some() => {
                self.query(&lv[..lv.len() - 1], f.pushed.as_deref().unwrap_or(q), TRACE | ADD_PLAN_INFORMATION)
            }
            Some(DerivedSource::Query(q)) if tvc_rows(q).is_some() => "table scan".to_string(),
            Some(DerivedSource::Query(q)) => {
                self.query(&lv[..lv.len() - 1], f.pushed.as_deref().unwrap_or(q), TRACE | ADD_PLAN_INFORMATION)
            }
            Some(DerivedSource::Values(_)) | Some(DerivedSource::Union { .. }) => "table scan".to_string(),
            Some(DerivedSource::Range { .. }) => "range index".to_string(),
            Some(DerivedSource::Meta(_)) => "meta".to_string(),
            // RecursiveIndex.getPlanSQL: its query is prepared when it is read
            Some(DerivedSource::Recursive { .. }) | Some(DerivedSource::WorkTable(_)) => "null".to_string(),
            Some(DerivedSource::DeltaTable { .. }) => "table scan".to_string(),
            Some(DerivedSource::ArrayTable { .. })
            | Some(DerivedSource::CsvRead { .. })
            | Some(DerivedSource::JavaTable { .. }) => "function".to_string(),
        }
    }

    /// `IndexCondition.getSQL(TRACE_SQL_FLAGS | ADD_PLAN_INFORMATION)`.
    fn index_condition(&self, lv: &[Level], f: &Filter, c: &IndexCondition) -> String {
        let flags = TRACE | ADD_PLAN_INFORMATION;
        if matches!(c.compare, IndexCompare::False) {
            return "FALSE".to_string();
        }
        let mut b = match (&f.derived, f.table_id) {
            (None, Some(_)) if c.column == super::query::ROWID => "_ROWID_".to_string(),
            // the table's own column names, not the derived column list's
            (Some(_), _) if f.view.is_none() && super::query::is_values_table(f) => format!("C{}", c.column + 1),
            (Some(d), _) => ident(&d.columns[c.column].label, flags),
            (None, Some(t)) => ident(&self.db.table(t).columns[c.column].name, flags),
            (None, None) => String::new(),
        };
        match &c.compare {
            IndexCompare::False => return "FALSE".to_string(),
            IndexCompare::Cmp(t, e) => {
                let op = match t {
                    CompareType::Equal => " = ",
                    CompareType::EqualNullSafe => {
                        let column_boolean = match (&f.derived, f.table_id) {
                            (Some(d), _) => d.columns[c.column].type_info.value_type == vt::BOOLEAN,
                            (None, Some(t)) => self.db.column_type(t, c.column).value_type == vt::BOOLEAN,
                            (None, None) => false,
                        };
                        let constant = matches!(e, Ex::Const(_) | Ex::Typed(..));
                        let null = matches!(e, Ex::Const(Value::Null) | Ex::Typed(Value::Null, _));
                        if null || column_boolean && constant { " IS " } else { " IS NOT DISTINCT FROM " }
                    }
                    CompareType::BiggerEqual => " >= ",
                    CompareType::Bigger => " > ",
                    CompareType::SmallerEqual => " <= ",
                    CompareType::Smaller => " < ",
                    CompareType::SpatialIntersects => " && ",
                    _ => " ? ",
                };
                b.push_str(op);
                b.push_str(&self.auto(lv, e, flags));
            }
            IndexCompare::InList(l) => {
                b.push_str(" IN(");
                b.push_str(&self.list(lv, l, flags));
                b.push(')');
            }
            // IndexCondition.buildSql of a compound condition: no column, the list only
            IndexCompare::InRows(_, l) => {
                b = String::from(" IN(");
                b.push_str(&self.list(lv, l, flags));
                b.push(')');
            }
            IndexCompare::InQuery(q) => {
                b.push_str(" IN(");
                b.push_str(&self.query(lv, q, flags));
                b.push(')');
            }
            // IndexCondition.getSQL of COMPARE_TYPE_IN_ARRAY
            IndexCompare::InArray(e) => {
                b.push_str(" = ANY(");
                b.push_str(&self.auto(lv, e, flags));
                b.push(')');
            }
        }
        b
    }

    /// `TableFilter.getPlanSQL(builder, isJoin, sqlFlags)`.
    fn filter(&self, lv: &[Level], filters: &[Filter], fi: usize, is_join: bool, flags: i32) -> String {
        let f = &filters[fi];
        let mut b = String::new();
        if is_join {
            b.push_str(if f.outer { "LEFT OUTER JOIN " } else { "INNER JOIN " });
        }
        if let Some(members) = &f.nested {
            // the nested join's chain, indented and enclosed unless it starts with a nested join itself
            let mut nested = String::new();
            for (k, &m) in members.iter().enumerate() {
                nested.push_str(&self.filter(lv, filters, m, k > 0, flags));
                nested.push('\n');
            }
            let enclose = !nested.starts_with('(');
            if enclose {
                b.push_str("(\n");
            }
            b.push_str(&indent(&nested));
            if enclose {
                b.push(')');
            }
            if is_join {
                b.push_str(" ON ");
                match &f.join_condition {
                    Some(j) => b.push_str(&self.ex(lv, j, flags)),
                    None => b.push_str("1=1"),
                }
            }
            return b;
        }
        b.push_str(&self.table_sql(lv, f, flags));
        if f.has_alias {
            b.push(' ');
            b.push_str(&ident(&f.alias, flags));
            if let Some(names) = &f.derived_names {
                let names: Vec<String> = names.iter().map(|n| ident(n, flags)).collect();
                b.push_str(&format!("({})", names.join(", ")));
            }
        }
        if let Some(h) = &f.index_hints {
            let names: Vec<String> = h.iter().map(|n| ident(n, flags)).collect();
            b.push_str(&format!(" USE INDEX ({})", names.join(", ")));
        }
        if flags & ADD_PLAN_INFORMATION != 0 {
            b.push('\n');
            let mut plan = format!("/* {}", self.index_plan(lv, f));
            if !f.index_conditions.is_empty() {
                plan.push_str(": ");
                let conds: Vec<String> = f.index_conditions.iter().map(|c| self.index_condition(lv, f, c)).collect();
                plan.push_str(&conds.join("\n    AND "));
            }
            if plan[3.min(plan.len())..].contains('\n') {
                plan.push('\n');
            }
            plan.push_str(" */");
            b.push_str(&indent(&plan));
        }
        if is_join {
            b.push_str("\n    ON ");
            match &f.join_condition {
                Some(j) => b.push_str(&self.ex(lv, j, flags)),
                None => b.push_str("1=1"),
            }
        }
        if flags & ADD_PLAN_INFORMATION != 0 {
            if let Some(c) = &f.filter_condition {
                b.push('\n');
                let c = self.ex(lv, c, TRACE | ADD_PLAN_INFORMATION);
                b.push_str(&indent(&format!("/* WHERE {c}\n*/")));
            }
            if f.scan_count.get() > 0 {
                b.push_str(&format!("\n    /* scanCount: {} */", f.scan_count.get()));
            }
        }
        b
    }

    /// `Prepared.getPlanSQL(sqlFlags)` of a prepared statement.
    pub fn statement(&self, p: &PreparedStatement, flags: i32) -> String {
        match p {
            PreparedStatement::Select(q) => self.query(&[], q, flags),
            PreparedStatement::Call(e, _) => {
                format!("CALL {}", self.ex(&[Level { filters: &[], aggregates: &[] }], e, flags))
            }
            PreparedStatement::Insert(i) => {
                let t = self.db.table(i.table_id);
                let cols: Vec<String> = i.columns.iter().map(|c| ident(&t.columns[*c].name, flags)).collect();
                let mut b =
                    format!("INSERT INTO {}.{}({})\n", ident(&t.schema, flags), ident(&t.name, flags), cols.join(", "));
                if i.direct {
                    b.push_str("DIRECT ");
                }
                if let Some(q) = &i.query {
                    b.push_str(&self.query(&[], q, flags));
                } else {
                    b.push_str("VALUES ");
                    if i.rows.len() > 1 {
                        b.push('\n');
                    }
                    let none = [Level { filters: &[], aggregates: &[] }];
                    let rows: Vec<String> =
                        i.rows.iter().map(|r| format!("({})", self.list(&none, r, flags))).collect();
                    b.push_str(&rows.join(",\n"));
                }
                b
            }
            PreparedStatement::Update(u) => {
                let lv = [Level { filters: &u.filters, aggregates: &[] }];
                let mut b = format!("UPDATE {}", self.filter(&lv, &u.filters, 0, false, flags));
                let t = self.db.table(u.filters[0].table_id.unwrap_or(0));
                b.push_str("\nSET\n    ");
                let mut first = true;
                for (c, a) in u.actions.iter().enumerate() {
                    let Some(a) = a else { continue };
                    // SetClauseList.getSQL: a row assignment once, at its first column
                    if let Ex::RowAssign { row, columns, .. } = a {
                        let Some(row) = row else { continue };
                        if !first {
                            b.push_str(",\n    ");
                        }
                        first = false;
                        let names: Vec<String> = columns.iter().map(|c| ident(&t.columns[*c].name, flags)).collect();
                        b.push_str(&format!("({}) = {}", names.join(", "), self.ex(&lv, row, flags)));
                        continue;
                    }
                    if !first {
                        b.push_str(",\n    ");
                    }
                    first = false;
                    if let Ex::ArraySet(_, idx, v) = a {
                        let idx: String = idx.iter().map(|i| format!("[{}]", self.ex(&lv, i, flags))).collect();
                        b.push_str(&format!("{}{idx} = {}", ident(&t.columns[c].name, flags), self.ex(&lv, v, flags)));
                        continue;
                    }
                    b.push_str(&format!("{} = {}", ident(&t.columns[c].name, flags), self.ex(&lv, a, flags)));
                }
                self.filter_condition(&lv, &u.condition, &u.fetch, flags, &mut b);
                b
            }
            PreparedStatement::Delete(d) => {
                let lv = [Level { filters: &d.filters, aggregates: &[] }];
                let mut b = format!("DELETE FROM {}", self.filter(&lv, &d.filters, 0, false, flags));
                self.filter_condition(&lv, &d.condition, &d.fetch, flags, &mut b);
                b
            }
            // Merge.getPlanSQL
            PreparedStatement::Merge(m) => {
                let t = self.db.table(m.table_id);
                let cols: Vec<String> = m.columns.iter().map(|c| ident(&t.columns[*c].name, flags)).collect();
                let keys: Vec<String> = m.keys.iter().map(|c| ident(&t.columns[*c].name, flags)).collect();
                let mut b = if m.replace {
                    format!("REPLACE INTO {}.{}({})\n", ident(&t.schema, flags), ident(&t.name, flags), cols.join(", "))
                } else {
                    format!(
                        "MERGE INTO {}.{}({}) KEY({})\n",
                        ident(&t.schema, flags),
                        ident(&t.name, flags),
                        cols.join(", "),
                        keys.join(", ")
                    )
                };
                if let Some(q) = &m.query {
                    b.push_str(&self.query(&[], q, flags));
                } else {
                    b.push_str("VALUES ");
                    let none = [Level { filters: &[], aggregates: &[] }];
                    let rows: Vec<String> =
                        m.rows.iter().map(|r| format!("({})", self.list(&none, r, flags))).collect();
                    b.push_str(&rows.join(", "));
                }
                b
            }
            // MergeUsing.getPlanSQL
            PreparedStatement::MergeUsing(m) => {
                use crate::command::dml::PreparedMergeAction;
                let lv = [Level { filters: &m.filters, aggregates: &[] }];
                let mut b = format!("MERGE INTO {}", self.filter(&lv, &m.filters, 1, false, flags));
                b.push_str(&format!("\nUSING {}", self.filter(&lv, &m.filters, 0, false, flags)));
                if let Some(on) = &m.filters[1].join_condition {
                    b.push_str(&format!("\nON {}", self.auto(&lv, on, flags)));
                }
                let t = self.db.table(m.filters[1].table_id.unwrap_or(0));
                for w in &m.whens {
                    b.push_str(if w.matched { "\nWHEN MATCHED" } else { "\nWHEN NOT MATCHED" });
                    if let Some(c) = &w.and_condition {
                        b.push_str(&format!(" AND {}", self.ex(&lv, c, flags)));
                    }
                    b.push_str(" THEN ");
                    match &w.action {
                        PreparedMergeAction::Delete => b.push_str("DELETE"),
                        PreparedMergeAction::Update(actions) => {
                            b.push_str("UPDATE SET ");
                            let set: Vec<String> = actions
                                .iter()
                                .enumerate()
                                .filter_map(|(c, a)| {
                                    a.as_ref().map(|a| {
                                        format!("{} = {}", ident(&t.columns[c].name, flags), self.ex(&lv, a, flags))
                                    })
                                })
                                .collect();
                            b.push_str(&set.join(", "));
                        }
                        PreparedMergeAction::Insert { columns, values, .. } => {
                            let cols: Vec<String> = columns.iter().map(|c| ident(&t.columns[*c].name, flags)).collect();
                            b.push_str(&format!(
                                "INSERT ({}) VALUES ({})",
                                cols.join(", "),
                                self.list(&lv, values, flags)
                            ));
                        }
                    }
                }
                b
            }
            PreparedStatement::Explain(..) => String::new(),
        }
    }

    /// `FilteredDataChangeStatement.appendFilterCondition`.
    fn filter_condition(&self, lv: &[Level], condition: &Option<Ex>, fetch: &Option<Ex>, flags: i32, b: &mut String) {
        if let Some(c) = condition {
            b.push_str("\nWHERE ");
            b.push_str(&self.ex(lv, c, flags));
        }
        if let Some(f) = fetch {
            let none = [Level { filters: &[], aggregates: &[] }];
            let count = self.ex(&none, f, flags);
            b.push_str("\nFETCH FIRST ");
            if count == "1" {
                b.push_str("ROW ONLY");
            } else {
                b.push_str(&count);
                b.push_str(" ROWS ONLY");
            }
        }
    }
}

/// The rows of a query that is a plain table value constructor (no ORDER BY, OFFSET or FETCH).
pub(super) fn tvc_rows(q: &PreparedSelect) -> Option<&Vec<Vec<Ex>>> {
    if !q.plan.wrapper || !q.sort.is_empty() || q.offset.is_some() || q.fetch.is_some() {
        return None;
    }
    match q.filters.first()?.derived.as_deref().map(|d| &d.source) {
        Some(DerivedSource::Values(rows)) => Some(rows),
        _ => None,
    }
}

/// `Select.containsAggregate`.
fn contains_aggregate(e: &Ex) -> bool {
    let mut found = false;
    super::query::visit(e, &mut |x| {
        if matches!(x, Ex::Agg { .. }) {
            found = true;
        }
    });
    found
}
