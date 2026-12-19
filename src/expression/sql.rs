//! `Expression.getSQL` (`getUnenclosedSQL` / `getEnclosedSQL`) with `DEFAULT_SQL_FLAGS`, for the expression
//! shapes that reach stored SQL (defaults, check constraints).

use super::*;
use crate::schema::quoted;

/// The marker of an expression shape this renderer does not know (its SQL must not be stored).
pub const UNRENDERED: &str = "/* not rendered: ";

/// Whether the expression renders as SQL (no part falls back to [`UNRENDERED`]).
pub fn renders(e: &Expression) -> bool {
    !unenclosed(e).contains(UNRENDERED)
}

thread_local! {
    /// `DomainColumnResolver.name`: the column `VALUE` stands for while a domain check is copied to a column.
    static DOMAIN_VALUE_NAME: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// `getSQL` with `VALUE` rendered as a column name (`ConstraintDomain.getCheckConstraint(session, columnName)`).
pub fn with_domain_value_name<T>(name: &str, f: impl FnOnce() -> T) -> T {
    DOMAIN_VALUE_NAME.with(|n| *n.borrow_mut() = Some(name.to_string()));
    let r = f();
    DOMAIN_VALUE_NAME.with(|n| *n.borrow_mut() = None);
    r
}

/// `SortOrder.typeToString(builder, sortType)`.
pub fn sort_type_sql(t: i32) -> &'static str {
    use crate::command::ast::sort_order::*;
    let desc = t & DESCENDING != 0;
    match (desc, t & NULLS_FIRST != 0, t & NULLS_LAST != 0) {
        (false, true, _) => " NULLS FIRST",
        (false, _, true) => " NULLS LAST",
        (true, true, _) => " DESC NULLS FIRST",
        (true, _, true) => " DESC NULLS LAST",
        (true, _, _) => " DESC",
        _ => "",
    }
}

/// `getUnenclosedSQL(builder, DEFAULT_SQL_FLAGS)`.
pub fn unenclosed(e: &Expression) -> String {
    unenclosed_flags(e, crate::value::ops::sql_flags::DEFAULT)
}

/// `getEnclosedSQL(builder, DEFAULT_SQL_FLAGS)`: parentheses around anything but a primary.
pub fn enclosed(e: &Expression) -> String {
    enclosed_flags(e, crate::value::ops::sql_flags::DEFAULT)
}

pub(crate) fn ident(name: &str, flags: i32) -> String {
    if flags & crate::value::ops::sql_flags::QUOTE_ONLY_WHEN_REQUIRED != 0
        && crate::command::token::is_simple_identifier(name, false, false)
    {
        name.to_string()
    } else {
        quoted(name)
    }
}

fn list(items: &[Expression], flags: i32) -> String {
    items.iter().map(|x| unenclosed_flags(x, flags)).collect::<Vec<_>>().join(", ")
}

pub(crate) fn function_name(kind: FunctionKind) -> &'static str {
    match kind {
        FunctionKind::Lower => "LOWER",
        FunctionKind::Upper => "UPPER",
        FunctionKind::Concat => "CONCAT",
        FunctionKind::ConcatWs => "CONCAT_WS",
        FunctionKind::Replace => "REPLACE",
        FunctionKind::Coalesce => "COALESCE",
        FunctionKind::NullIf => "NULLIF",
        FunctionKind::CharLength => "CHAR_LENGTH",
        FunctionKind::RandomUuid => "RANDOM_UUID",
        FunctionKind::Left => "LEFT",
        FunctionKind::Right => "RIGHT",
        FunctionKind::Substring => "SUBSTRING",
        FunctionKind::Round { mode, .. } => ["ROUND", "TRUNC", "FLOOR", "CEIL"][mode as usize],
        FunctionKind::Abs => "ABS",
        FunctionKind::Mod => "MOD",
        FunctionKind::DateTime(f, _) => f.name(),
        FunctionKind::DayMonthName { month: true } => "MONTHNAME",
        FunctionKind::DayMonthName { month: false } => "DAYNAME",
        FunctionKind::Cardinality => "CARDINALITY",
        FunctionKind::ArrayMaxCardinality(_) => "ARRAY_MAX_CARDINALITY",
        FunctionKind::TrimArray => "TRIM_ARRAY",
        FunctionKind::ArrayContains => "ARRAY_CONTAINS",
        FunctionKind::ArraySlice => "ARRAY_SLICE",
        FunctionKind::Builtin(b) => b.name(),
    }
}

/// `Aggregate.getUnenclosedSQL` without its FILTER and OVER tail: the arguments and sort keys as SQL.
pub fn aggregate_sql(
    kind: AggregateType,
    distinct: bool,
    args: &[String],
    order: &[(String, i32)],
    listagg: Option<&ListaggArgs<String>>,
    flags: i32,
) -> String {
    let order_by = |b: &mut String, force: bool| {
        // Window.appendOrderBy
        if !order.is_empty() || force {
            if !b.ends_with('(') {
                b.push(' ');
            }
            b.push_str("ORDER BY ");
            if order.is_empty() {
                b.push_str("NULL");
            }
            for (i, (e, t)) in order.iter().enumerate() {
                if i > 0 {
                    b.push_str(", ");
                }
                b.push_str(e);
                b.push_str(sort_type_sql(*t));
            }
        }
    };
    let d = if distinct { "DISTINCT " } else { "" };
    match kind {
        AggregateType::CountAll => "COUNT(*)".to_string(),
        // JavaAggregate.getUnenclosedSQL: the name alone, no DISTINCT
        AggregateType::Java(j) => {
            let (_, name) = crate::schema::function_alias::interned_name(j.name);
            format!("{}({})", ident(&name, flags), args.join(", "))
        }
        AggregateType::ArrayAgg => {
            let mut b = format!("ARRAY_AGG({d}{}", args.join(", "));
            order_by(&mut b, false);
            b.push(')');
            b
        }
        AggregateType::JsonObjectagg { absent_on_null, unique } => format!(
            "JSON_OBJECTAGG({}: {}{}{})",
            args.first().map(String::as_str).unwrap_or(""),
            args.get(1).map(String::as_str).unwrap_or(""),
            if absent_on_null { " ABSENT ON NULL" } else { "" },
            if unique { " WITH UNIQUE KEYS" } else { "" }
        ),
        AggregateType::JsonArrayagg { absent_on_null } => {
            let mut b = format!("JSON_ARRAYAGG({d}{}", args.join(", "));
            if !absent_on_null {
                b.push_str(" NULL ON NULL");
            }
            order_by(&mut b, false);
            b.push(')');
            b
        }
        AggregateType::Listagg => {
            let mut b = format!("LISTAGG({d}{}", args.first().map(String::as_str).unwrap_or(""));
            if let Some(l) = listagg {
                if let Some(sep) = &l.separator {
                    b.push_str(", ");
                    b.push_str(sep);
                }
                if l.truncate {
                    b.push_str(" ON OVERFLOW TRUNCATE ");
                    if let Some(f) = &l.filter {
                        b.push_str(f);
                        b.push(' ');
                    }
                    b.push_str(if l.without_count { "WITHOUT COUNT" } else { "WITH COUNT" });
                }
            }
            b.push_str(") WITHIN GROUP (");
            order_by(&mut b, true);
            b.push(')');
            b
        }
        _ => {
            let mut b = format!("{}({d}{})", kind.sql_name(), args.join(", "));
            if !order.is_empty() {
                b.push_str(" WITHIN GROUP (");
                order_by(&mut b, false);
                b.push(')');
            }
            b
        }
    }
}

/// `getUnenclosedSQL(builder, sqlFlags)`.
pub fn unenclosed_flags(e: &Expression, flags: i32) -> String {
    use crate::value::ops::{get_sql_flags, sql_flags::NO_CASTS};
    match e {
        Expression::Value(v) => get_sql_flags(v, flags),
        Expression::TypedValue(v, t) => {
            if v.is_null() {
                format!("CAST(NULL AS {})", t.sql())
            } else {
                get_sql_flags(v, flags)
            }
        }
        Expression::Default => "DEFAULT".to_string(),
        Expression::OnDuplicateValues(c) => format!("VALUES({})", ident(c, flags)),
        Expression::Parameter(i) => format!("?{}", i + 1),
        Expression::Column(c) => column_sql(c, flags),
        Expression::Alias { expr, alias, .. } => {
            format!("{} AS {}", unenclosed_flags(expr, flags), ident(alias, flags))
        }
        Expression::Comparison { compare_type, left, right, .. } => {
            format!("{} {} {}", enclosed_flags(left, flags), compare_op(*compare_type), enclosed_flags(right, flags))
        }
        Expression::AndOr { and, operands } => {
            let op = if *and { " AND " } else { " OR " };
            operands.iter().map(|x| enclosed_flags(x, flags)).collect::<Vec<_>>().join(op)
        }
        Expression::Variable(name) => format!("@{}", ident(name, flags)),
        Expression::SetFunction(l, r) => format!("SET({}, {})", unenclosed_flags(l, flags), unenclosed_flags(r, flags)),
        Expression::Not(x) => format!("NOT {}", enclosed_flags(x, flags)),
        Expression::IsNull { expr, not, .. } => {
            format!("{} IS {}NULL", enclosed_flags(expr, flags), if *not { "NOT " } else { "" })
        }
        // BooleanTest.getWhenSQL
        Expression::BooleanTest { expr, not, value, .. } => format!(
            "{} IS{} {}",
            enclosed_flags(expr, flags),
            if *not { " NOT" } else { "" },
            match value {
                None => "UNKNOWN",
                Some(true) => "TRUE",
                Some(false) => "FALSE",
            }
        ),
        // CompareLike.getWhenSQL
        Expression::Like { left, right, escape, not, like_type, .. } => {
            let mut b = enclosed_flags(left, flags);
            if *not {
                b.push_str(" NOT");
            }
            b.push_str(match like_type {
                LikeType::Like => " LIKE ",
                LikeType::Ilike => " ILIKE ",
                LikeType::Regexp => " REGEXP ",
            });
            b.push_str(&enclosed_flags(right, flags));
            if let Some(x) = escape {
                b.push_str(" ESCAPE ");
                b.push_str(&enclosed_flags(x, flags));
            }
            b
        }
        // BetweenPredicate.getWhenSQL
        Expression::Between { expr, not, symmetric, low, high, .. } => format!(
            "{}{} BETWEEN {}{} AND {}",
            enclosed_flags(expr, flags),
            if *not { " NOT" } else { "" },
            if *symmetric { "SYMMETRIC " } else { "" },
            enclosed_flags(low, flags),
            enclosed_flags(high, flags)
        ),
        // ConditionIn.getWhenSQL
        Expression::In { left, not, values, .. } => {
            format!("{}{} IN({})", enclosed_flags(left, flags), if *not { " NOT" } else { "" }, list(values, flags))
        }
        Expression::BinaryOperation { op, left, right } => {
            let o = match op {
                BinaryOp::Plus => "+",
                BinaryOp::Minus => "-",
                BinaryOp::Multiply => "*",
                BinaryOp::Divide => "/",
            };
            format!("{} {o} {}", enclosed_flags(left, flags), enclosed_flags(right, flags))
        }
        Expression::ArrayElement(a, i) => format!("{}[{}]", enclosed_flags(a, flags), unenclosed_flags(i, flags)),
        // FieldReference: arg.getEnclosedSQL (always in parentheses)
        Expression::Field(a, name) => format!("({}).{}", unenclosed_flags(a, flags), ident(name, flags)),
        Expression::Rownum => "ROWNUM()".to_string(),
        Expression::DomainValue => match DOMAIN_VALUE_NAME.with(|n| n.borrow().clone()) {
            Some(n) => ident(&n, flags),
            None => "VALUE".to_string(),
        },
        Expression::ForcedMinus { left, right, forced } => format!(
            "({} - {}) {}",
            enclosed_flags(left, flags),
            enclosed_flags(right, flags),
            crate::expression::interval_op::forced_type_sql(forced)
        ),
        Expression::Negate(x) => format!("- {}", enclosed_flags(x, flags)),
        Expression::Concatenation(l) => l.iter().map(|x| enclosed_flags(x, flags)).collect::<Vec<_>>().join(" || "),
        Expression::CurrentDateTime { function, scale } => now_sql(*function, *scale),
        Expression::CurrentGeneral(g) => general_sql(*g).to_string(),
        Expression::SequenceValue { schema, name, current } => format!(
            "{} VALUE FOR {}.{}",
            if *current { "CURRENT" } else { "NEXT" },
            ident(schema.as_deref().unwrap_or("PUBLIC"), flags),
            ident(name, flags)
        ),
        // CastSpecification.getUnenclosedSQL
        Expression::Cast { expr, to } if to.domain.is_none() => {
            let f = if matches!(**expr, Expression::Value(_)) { flags | NO_CASTS } else { flags };
            format!("CAST({} AS {})", unenclosed_flags(expr, f), to.type_info.sql())
        }
        Expression::CastFormat { expr, to, format } if to.domain.is_none() => {
            let f = if matches!(**expr, Expression::Value(_)) { flags | NO_CASTS } else { flags };
            format!(
                "CAST({} AS {} FORMAT {})",
                unenclosed_flags(expr, f),
                to.type_info.sql(),
                enclosed_flags(format, flags)
            )
        }
        Expression::Function { kind: FunctionKind::DateTime(f, field), args } => {
            let a: Vec<String> = args.iter().map(|x| unenclosed_flags(x, flags)).collect();
            super::date_time_fn::sql(*f, *field, &a)
        }
        // SubstringFunction.getUnenclosedSQL
        Expression::Function { kind: FunctionKind::Substring, args } => {
            let mut b =
                format!("SUBSTRING({} FROM {}", unenclosed_flags(&args[0], flags), unenclosed_flags(&args[1], flags));
            if let Some(x) = args.get(2) {
                b.push_str(" FOR ");
                b.push_str(&unenclosed_flags(x, flags));
            }
            b.push(')');
            b
        }
        // JavaFunction.getUnenclosedSQL
        Expression::Function { kind: FunctionKind::Builtin(super::builtin::Builtin::Java(j)), args } => {
            j.sql(&args.iter().map(|x| unenclosed_flags(x, flags)).collect::<Vec<_>>(), &|n| ident(n, flags))
        }
        Expression::Function { kind: FunctionKind::Builtin(b), args } => {
            use super::builtin::Builtin as B;
            let operator =
                matches!(b, B::AtTimeZone | B::AtTimeZoneLocalInput | B::AtLocal | B::FormatJson | B::IsJson { .. });
            super::builtin::sql(
                *b,
                &args
                    .iter()
                    .map(|x| if operator { enclosed_flags(x, flags) } else { unenclosed_flags(x, flags) })
                    .collect::<Vec<_>>(),
            )
        }
        Expression::Function { kind, args } => format!("{}({})", function_name(*kind), list(args, flags)),
        Expression::TypePredicate { expr, not, types, .. } => format!(
            "{} IS{} OF ({})",
            enclosed_flags(expr, flags),
            if *not { " NOT" } else { "" },
            types.iter().map(|t| t.sql()).collect::<Vec<_>>().join(", ")
        ),
        // ConditionInArray.getUnenclosedSQL
        Expression::InArray { left, right, all, compare_type, .. } => format!(
            "{} {}{}{})",
            enclosed_flags(left, flags),
            compare_op(*compare_type),
            if *all { " ALL(" } else { " ANY(" },
            enclosed_flags(right, flags)
        ),
        Expression::WindowFunction { kind, args, from_last, ignore_nulls, over } => {
            let mut b = window_function_head(*kind, &list(args, flags), *from_last, *ignore_nulls);
            b.push(' ');
            b.push_str(&window_sql(over, &|x| unenclosed_flags(x, flags), kind.requires_window_ordering()));
            b
        }
        Expression::Aggregate { aggregate_type, args, distinct, filter, order_by, over, listagg } => {
            let f = |x: &Expression| unenclosed_flags(x, flags);
            let order: Vec<(String, i32)> = order_by.iter().map(|(e, t)| (f(e), *t)).collect();
            let la = listagg.as_ref().map(|l| ListaggArgs {
                separator: l.separator.as_ref().map(f),
                truncate: l.truncate,
                filter: l.filter.as_ref().map(f),
                without_count: l.without_count,
            });
            let mut b = aggregate_sql(
                *aggregate_type,
                *distinct,
                &args.iter().map(f).collect::<Vec<_>>(),
                &order,
                la.as_ref(),
                flags,
            );
            if let Some(f) = filter {
                b.push_str(&format!(" FILTER (WHERE {})", unenclosed_flags(f, flags)));
            }
            if let Some(w) = over {
                b.push(' ');
                b.push_str(&window_sql(w, &|x| unenclosed_flags(x, flags), false));
            }
            b
        }
        // SearchedCase / SimpleCase.getUnenclosedSQL
        Expression::SearchedCase { whens, else_result } => {
            let mut b = String::from("CASE");
            for (c, r) in whens {
                b.push_str(&format!(" WHEN {} THEN {}", unenclosed_flags(c, flags), unenclosed_flags(r, flags)));
            }
            if let Some(x) = else_result {
                b.push_str(&format!(" ELSE {}", unenclosed_flags(x, flags)));
            }
            b.push_str(" END");
            b
        }
        Expression::SimpleCase { operand, whens, else_result } => {
            let mut b = format!("CASE {}", unenclosed_flags(operand, flags));
            for (c, r) in whens {
                b.push_str(&format!(" WHEN {} THEN {}", list(c, flags), unenclosed_flags(r, flags)));
            }
            if let Some(x) = else_result {
                b.push_str(&format!(" ELSE {}", unenclosed_flags(x, flags)));
            }
            b.push_str(" END");
            b
        }
        // ExpressionList.getUnenclosedSQL
        Expression::List { items, array } => {
            if *array {
                format!("ARRAY [{}]", list(items, flags))
            } else {
                format!("ROW ({})", list(items, flags))
            }
        }
        // Subquery.getUnenclosedSQL
        Expression::Subquery(q) => match plan_sql(q, flags) {
            Some(p) => format!("({p})"),
            None => format!("{UNRENDERED}{e:?} */"),
        },
        // ExistsPredicate.getUnenclosedSQL
        Expression::Unique(q, nulls) => match plan_sql(q, flags) {
            Some(p) => format!(
                "UNIQUE{}({})",
                match nulls {
                    crate::command::ast::NullsDistinct::Distinct => "",
                    crate::command::ast::NullsDistinct::AllDistinct => " NULLS ALL DISTINCT",
                    crate::command::ast::NullsDistinct::NotDistinct => " NULLS NOT DISTINCT",
                },
                indent(&p)
            ),
            None => format!("{UNRENDERED}{e:?} */"),
        },
        Expression::Exists(q) => match plan_sql(q, flags) {
            Some(p) => format!("EXISTS({})", indent(&p)),
            None => format!("{UNRENDERED}{e:?} */"),
        },
        // ConditionInQuery.getWhenSQL (IN only); the constructor's Query.setDistinctIfPossible makes a plain SELECT
        // read SELECT DISTINCT
        Expression::InQuery { left, not, query, all: false, compare_type: CompareType::Equal, .. } => {
            let distinct = distinct_if_possible(query);
            match plan_sql(distinct.as_ref().unwrap_or(query), flags) {
                Some(p) => {
                    format!("{}{} IN({})", enclosed_flags(left, flags), if *not { " NOT" } else { "" }, indent(&p))
                }
                None => format!("{UNRENDERED}{e:?} */"),
            }
        }
        other => format!("{UNRENDERED}{other:?} */"),
    }
}

/// `StringUtils.indent(builder, s, 4, false)`: every line indented, the empty rest after a final newline not.
pub(crate) fn indent(s: &str) -> String {
    let mut b = String::with_capacity(s.len() + 16);
    for line in s.split_inclusive('\n') {
        b.push_str("    ");
        b.push_str(line);
    }
    b
}

/// `Select.getPlanSQL(sqlFlags)` without plan information, from the parsed query, for the plain shape a stored
/// expression's subquery has (one table, derived table or none, WHERE, no grouping, ordering or joins), and
/// `SelectUnion.getPlanSQL` of two such queries; `None` otherwise.
pub fn plan_sql(q: &crate::command::ast::Query, flags: i32) -> Option<String> {
    use crate::command::ast::{Query, TablePrimary, UnionType};
    // the prepared query's plan SQL a stored expression keeps (`query::plan_stored_queries`)
    if let Some(p) = stored_plan(q) {
        return Some(p.to_string());
    }
    let sel = match q {
        Query::Select(sel) => sel,
        Query::Union { union_type, left, right, end } => {
            if !end.order.is_empty() || end.offset.is_some() || end.fetch.is_some() || end.for_update.is_some() {
                return None;
            }
            let op = match union_type {
                UnionType::UnionAll => "UNION ALL",
                UnionType::Union => "UNION",
                UnionType::Intersect => "INTERSECT",
                UnionType::Except => "EXCEPT",
            };
            return Some(format!("({})\n{op}\n({})", plan_sql(left, flags)?, plan_sql(right, flags)?));
        }
        Query::With { recursive, ctes, body } => return with_plan_sql(*recursive, ctes, body, flags),
        _ => return None,
    };
    if sel.distinct_on.is_some()
        || sel.group_by.is_some()
        || sel.group_query
        || sel.having.is_some()
        || sel.qualify.is_some()
        || sel.explicit_table
        || !sel.end.order.is_empty()
        || sel.end.offset.is_some()
        || sel.end.fetch.is_some()
        || sel.end.for_update.is_some()
    {
        return None;
    }
    let mut b = String::from("SELECT");
    if sel.distinct {
        b.push_str(" DISTINCT");
    }
    for (i, e) in sel.expressions.iter().enumerate() {
        if matches!(e, Expression::Wildcard { .. }) {
            return None;
        }
        if i > 0 {
            b.push(',');
        }
        b.push('\n');
        b.push_str(&indent(&unenclosed_flags(e, flags)));
    }
    let mut first = true;
    for r in &sel.from {
        if !r.joins.is_empty() || r.index_hints.is_some() {
            return None;
        }
        if r.derived_columns.is_some() && !matches!(r.primary, TablePrimary::Derived(_)) {
            return None;
        }
        match &r.primary {
            TablePrimary::Table(t) => {
                if !first {
                    return None;
                }
                b.push_str("\nFROM ");
                match t.schema.as_ref().map_or_else(|| cte_in_scope(&t.name), |_| None) {
                    // CTE.getSQL: the name alone; Parser.buildTableFilter gives a CTE its name as alias when the
                    // FROM gives none, which a recursive CTE's reference to itself (a ShadowTable) does not get
                    Some(shadow) => {
                        b.push_str(&ident(&t.name, flags));
                        let alias = r.alias.as_ref().or((!shadow).then_some(&t.name));
                        if let Some(a) = alias {
                            b.push(' ');
                            b.push_str(&ident(a, flags));
                        }
                    }
                    None => {
                        let schema = t.schema.clone().unwrap_or_else(crate::util::date_time::current_schema);
                        b.push_str(&format!("{}.{}", ident(&schema, flags), ident(&t.name, flags)));
                        if let Some(a) = &r.alias {
                            b.push(' ');
                            b.push_str(&ident(a, flags));
                        }
                    }
                }
                first = false;
            }
            // DerivedTable.getSQL: the query's plan SQL with DEFAULT_SQL_FLAGS, then TableFilter's alias and
            // derived column list (the parser gives an unnamed derived table a system identifier)
            TablePrimary::Derived(dq) => {
                if !first {
                    return None;
                }
                let inner = plan_sql(dq, crate::value::ops::sql_flags::DEFAULT)?;
                b.push_str("\nFROM (\n");
                b.push_str(&indent(&inner));
                b.push_str("\n)");
                let a = r.alias.as_ref()?;
                b.push(' ');
                b.push_str(&ident(a, flags));
                if let Some(cols) = &r.derived_columns {
                    b.push('(');
                    b.push_str(&cols.iter().map(|c| ident(c, flags)).collect::<Vec<_>>().join(", "));
                    b.push(')');
                }
                first = false;
            }
            TablePrimary::Dual | TablePrimary::DualOrTable(_) if r.alias.is_none() => {}
            _ => return None,
        }
    }
    if let Some(c) = &sel.condition {
        b.push_str("\nWHERE ");
        b.push_str(&unenclosed_flags(c, flags));
    }
    if b.contains(UNRENDERED) { None } else { Some(b) }
}

/// The plan SQL kept in a query's end by `query::plan_stored_queries`. A WITH query keeps its plan (WITH list
/// included) in its body's end, which no other query reads: the body is only ever written through the WITH query.
pub fn stored_plan(q: &crate::command::ast::Query) -> Option<&str> {
    q.end().plan.as_deref()
}

thread_local! {
    /// The common table expressions in scope while a query's plan SQL is written (`QueryScope.tableSubqueries`),
    /// innermost last; `true` marks a recursive CTE's reference to itself inside its own query.
    static CTE_SCOPE: std::cell::RefCell<Vec<(String, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Restores [`CTE_SCOPE`] to its length on entry when dropped.
struct CteScope(usize);

impl CteScope {
    fn enter() -> CteScope {
        CteScope(CTE_SCOPE.with(|c| c.borrow().len()))
    }
}

impl Drop for CteScope {
    fn drop(&mut self) {
        CTE_SCOPE.with(|c| c.borrow_mut().truncate(self.0));
    }
}

/// Whether a table name without schema names a common table expression in scope (`getWithSubquery`), and if so
/// whether it is a recursive CTE's reference to itself.
fn cte_in_scope(name: &str) -> Option<bool> {
    CTE_SCOPE.with(|c| c.borrow().iter().rev().find(|(n, _)| n == name).map(|(_, shadow)| *shadow))
}

/// `Query.getPlanSQL` of a query with a WITH clause: `Query.writeWithList`, then the query. Each CTE's query SQL
/// is its plan SQL with DEFAULT_SQL_FLAGS (`parseSingleCommonTableExpression`); its column names are its column
/// list, else its query's (`QueryExpressionTable.createQueryColumnTemplateList`). A CTE of WITH RECURSIVE is
/// recursive when its query reads itself (H2: when it does not compile without itself), and only then is
/// RECURSIVE written.
fn with_plan_sql(
    recursive: bool,
    ctes: &[crate::command::ast::CommonTableExpression],
    body: &crate::command::ast::Query,
    flags: i32,
) -> Option<String> {
    let _scope = CteScope::enter();
    let push = |name: &str, shadow: bool| CTE_SCOPE.with(|c| c.borrow_mut().push((name.to_string(), shadow)));
    let mut list = Vec::new();
    let mut any_recursive = false;
    for c in ctes {
        let reads_itself = recursive && reads_table(&c.query, &c.name);
        let sql = {
            let _own = CteScope::enter();
            if reads_itself {
                push(&c.name, true);
            }
            plan_sql(&c.query, crate::value::ops::sql_flags::DEFAULT)?
        };
        let columns = match &c.columns {
            Some(cols) => cols.clone(),
            None => column_names(&c.query)?,
        };
        push(&c.name, false);
        any_recursive |= reads_itself;
        list.push(format!(
            "{}({}) AS (\n{}\n)",
            ident(&c.name, flags),
            columns.iter().map(|n| ident(n, flags)).collect::<Vec<_>>().join(", "),
            indent(&sql)
        ));
    }
    let body = plan_sql(body, flags)?;
    let mut b = String::from("WITH ");
    if any_recursive {
        b.push_str(" RECURSIVE ");
    }
    b.push_str(&list.join(",\n"));
    b.push('\n');
    b.push_str(&body);
    Some(b)
}

/// Whether a query's FROM items (through joins, derived tables, unions and WITH lists) read a table of this name
/// without schema.
fn reads_table(q: &crate::command::ast::Query, name: &str) -> bool {
    use crate::command::ast::{Query, TablePrimary, TableReference};
    fn reference(r: &TableReference, name: &str) -> bool {
        (match &r.primary {
            TablePrimary::Table(t) => t.schema.is_none() && t.name == name,
            TablePrimary::Derived(q) => reads_table(q, name),
            TablePrimary::Nested(n) => reference(n, name),
            _ => false,
        }) || r.joins.iter().any(|j| reference(&j.table, name))
    }
    match q {
        Query::Select(s) => s.from.iter().any(|r| reference(r, name)),
        Query::Union { left, right, .. } => reads_table(left, name) || reads_table(right, name),
        Query::Values { .. } => false,
        Query::With { ctes, body, .. } => ctes.iter().any(|c| reads_table(&c.query, name)) || reads_table(body, name),
    }
}

/// The result column names of a query as the parser has them: an alias, or a column's name; `None` for any other
/// expression (H2 names it after its optimized SQL, which this renderer does not compute).
fn column_names(q: &crate::command::ast::Query) -> Option<Vec<String>> {
    use crate::command::ast::Query;
    match q {
        Query::Select(s) => s
            .expressions
            .iter()
            .map(|e| match e {
                Expression::Alias { alias, .. } => Some(alias.clone()),
                Expression::Column(c) => c.column.clone(),
                _ => None,
            })
            .collect(),
        Query::Union { left, .. } => column_names(left),
        Query::With { body, .. } => column_names(body),
        Query::Values { .. } => None,
    }
}

/// `Query.setDistinctIfPossible` on the parsed query: a plain SELECT, also after a WITH list, reads SELECT
/// DISTINCT; `None` when it does not apply.
pub(crate) fn distinct_if_possible(q: &crate::command::ast::Query) -> Option<crate::command::ast::Query> {
    use crate::command::ast::Query;
    match q {
        Query::Select(sel) if sel.distinct_on.is_none() => {
            let mut sel = sel.clone();
            sel.distinct = true;
            Some(Query::Select(sel))
        }
        Query::With { recursive, ctes, body } => {
            Some(Query::With { recursive: *recursive, ctes: ctes.clone(), body: Box::new(distinct_if_possible(body)?) })
        }
        _ => None,
    }
}

/// `getEnclosedSQL(builder, sqlFlags)`.
pub fn enclosed_flags(e: &Expression, flags: i32) -> String {
    match e {
        Expression::Function { kind: FunctionKind::Builtin(super::builtin::Builtin::IsJson { .. }), .. } => {
            format!("({})", unenclosed_flags(e, flags))
        }
        Expression::Value(_)
        | Expression::TypedValue(..)
        | Expression::Parameter(_)
        | Expression::Column(_)
        | Expression::CurrentDateTime { .. }
        | Expression::CurrentGeneral(_)
        | Expression::Function { .. }
        | Expression::Aggregate { .. }
        | Expression::WindowFunction { .. }
        | Expression::Cast { .. }
        | Expression::CastFormat { .. }
        | Expression::SearchedCase { .. }
        | Expression::SimpleCase { .. }
        | Expression::List { .. }
        | Expression::SequenceValue { .. }
        | Expression::DomainValue
        | Expression::Rownum
        | Expression::Exists(_)
        | Expression::Unique(..)
        | Expression::Subquery(_)
        | Expression::ArrayQuery(_)
        | Expression::ArrayElement(..)
        | Expression::Field(..)
        | Expression::Default => unenclosed_flags(e, flags),
        _ => format!("({})", unenclosed_flags(e, flags)),
    }
}

pub(crate) fn compare_op(t: CompareType) -> &'static str {
    match t {
        CompareType::Equal => "=",
        CompareType::NotEqual => "<>",
        CompareType::Smaller => "<",
        CompareType::SmallerEqual => "<=",
        CompareType::Bigger => ">",
        CompareType::BiggerEqual => ">=",
        CompareType::EqualNullSafe => "IS NOT DISTINCT FROM",
        CompareType::NotEqualNullSafe => "IS DISTINCT FROM",
        CompareType::SpatialIntersects => "&&",
    }
}

fn column_sql(c: &ExpressionColumn, flags: i32) -> String {
    let mut parts = Vec::new();
    if let Some(s) = &c.schema {
        parts.push(ident(s, flags));
    }
    if let Some(t) = &c.table {
        parts.push(ident(t, flags));
    }
    parts.push(match &c.column {
        Some(n) => ident(n, flags),
        None => "_ROWID_".to_string(),
    });
    parts.join(".")
}

/// `CurrentDateTimeValueFunction.getUnenclosedSQL`.
pub(crate) fn now_sql(function: DateTimeFunction, scale: i32) -> String {
    let name = match function {
        DateTimeFunction::CurrentDate => "CURRENT_DATE",
        DateTimeFunction::CurrentTime => "CURRENT_TIME",
        DateTimeFunction::LocalTime => "LOCALTIME",
        DateTimeFunction::CurrentTimestamp => "CURRENT_TIMESTAMP",
        DateTimeFunction::LocalTimestamp => "LOCALTIMESTAMP",
        DateTimeFunction::SysDate => "SYSDATE",
        DateTimeFunction::SysTimestamp => "SYSTIMESTAMP",
    };
    if scale >= 0 { format!("{name}({scale})") } else { name.to_string() }
}

/// `CurrentGeneralValueSpecification.getUnenclosedSQL`.
pub(crate) fn general_sql(g: GeneralValue) -> &'static str {
    match g {
        GeneralValue::CurrentCatalog => "CURRENT_CATALOG",
        GeneralValue::CurrentPath => "CURRENT_PATH",
        GeneralValue::CurrentRole => "CURRENT_ROLE",
        GeneralValue::CurrentSchema => "CURRENT_SCHEMA",
        GeneralValue::CurrentUser => "CURRENT_USER",
        GeneralValue::SessionUser => "SESSION_USER",
        GeneralValue::SystemUser => "SYSTEM_USER",
    }
}

/// `WindowFunction.getUnenclosedSQL` up to the OVER clause.
pub fn window_function_head(
    kind: super::analysis::WindowFunctionType,
    args: &str,
    from_last: bool,
    ignore_nulls: bool,
) -> String {
    use super::analysis::WindowFunctionType as W;
    let mut b = format!("{}({args})", kind.sql());
    if from_last && kind == W::NthValue {
        b.push_str(" FROM LAST");
    }
    if ignore_nulls && matches!(kind, W::Lead | W::Lag | W::FirstValue | W::LastValue | W::NthValue) {
        b.push_str(" IGNORE NULLS");
    }
    b
}

/// `Window.getSQL(builder, sqlFlags, forceOrderBy)`; `unenclosed` renders an expression without parentheses.
pub fn window_sql<E>(
    w: &super::analysis::WindowSpec<E>,
    unenclosed: &dyn Fn(&E) -> String,
    force_order_by: bool,
) -> String {
    let mut b = String::from("OVER (");
    if let Some(p) = &w.partition_by {
        b.push_str("PARTITION BY ");
        b.push_str(&p.iter().map(unenclosed).collect::<Vec<_>>().join(", "));
    }
    let order_start = |b: &mut String| {
        if !b.ends_with('(') {
            b.push(' ');
        }
        b.push_str("ORDER BY ");
    };
    match &w.order_by {
        Some(o) if !o.is_empty() => {
            order_start(&mut b);
            b.push_str(
                &o.iter()
                    .map(|(e, t)| format!("{}{}", unenclosed(e), sort_type_sql(*t)))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
        _ if force_order_by => {
            order_start(&mut b);
            b.push_str("NULL");
        }
        _ => {}
    }
    if let Some(f) = &w.frame {
        if !b.ends_with('(') {
            b.push(' ');
        }
        let bound = |x: &super::analysis::Bound<E>| match &x.value {
            Some(v) => format!("{} {}", unenclosed(v), x.kind.sql()),
            None => x.kind.sql().to_string(),
        };
        b.push_str(f.units.sql());
        match &f.following {
            None => {
                b.push(' ');
                b.push_str(&bound(&f.starting));
            }
            Some(fo) => {
                b.push_str(" BETWEEN ");
                b.push_str(&bound(&f.starting));
                b.push_str(" AND ");
                b.push_str(&bound(fo));
            }
        }
        if f.exclusion != super::analysis::Exclusion::NoOthers {
            b.push(' ');
            b.push_str(f.exclusion.sql());
        }
    }
    b.push(')');
    b
}
