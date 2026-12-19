//! Queries and the expression machinery DML shares: name resolution (`ExpressionColumn.mapColumns`), H2's
//! cost-based planner (`Optimizer`, `Plan`, `TableFilter.getBestPlanItem`, `Index.getCostRangeIndex`),
//! index cursors (`IndexCursor`), nested-loop joins (`TableFilter.next`), `Select` (flat and aggregate),
//! `LocalResult` (DISTINCT through a sorted map, ORDER BY, OFFSET / FETCH), and `Call`.

use crate::engine::db_settings::names_equal;
use std::cmp::Ordering;
use std::collections::HashMap;

use super::CommandContainer;
use super::aggregate::Accumulator;
use super::ast::NullsDistinct;
use super::ast::{self, ForUpdate, Query, Select, Statement, TablePrimary, TableReference, sort_order};
use crate::engine::database::{Database, R};
use crate::engine::session::SessionState;
use crate::expression::analysis::{
    Bound, BoundType, Exclusion, Frame, FrameCtx, FrameUnits, Sort, WRow, WindowFunctionType, WindowSpec,
};
use crate::expression::builtin::{self, Builtin, Shape};
use crate::expression::interval_op::IntervalOpType;
use crate::expression::*;
use crate::message::{self, DbException};
use crate::mvstore::tx::Tx;
use crate::result::{LocalResult, ResultColumn};
use crate::schema::function_alias::SessionHelper;
use crate::schema::{IndexStorage, RightObject, quoted, right};
use crate::value::ops::{self, Conversion};
use crate::value::type_info::{ExtTypeInfo, TypeInfo, vt};
use crate::value::{SearchRow, Value};

/// A resolved expression.
#[derive(Clone, Debug)]
pub enum Ex {
    Const(Value),
    /// `TypedValueExpression`: a constant with a declared type other than its value's own.
    Typed(Value, TypeInfo),
    /// `ValueExpression.DEFAULT` in INSERT / UPDATE.
    Default,
    /// `OnDuplicateKeyValues`: `VALUES(column)`, the column (by index) of the row the INSERT tried to add.
    OnDuplicate {
        column: usize,
        name: String,
        ty: TypeInfo,
    },
    /// `SequenceValue`: NEXT VALUE FOR (`current` false) / CURRENT VALUE FOR a sequence, by id.
    SeqValue {
        id: i32,
        current: bool,
    },
    Param(usize),
    /// A column of a table filter.
    Col {
        filter: usize,
        column: usize,
        qual: Qual,
    },
    /// `_ROWID_` of a table filter.
    RowId {
        filter: usize,
        qual: Qual,
    },
    Neg(Box<Ex>),
    Bin(BinaryOp, Box<Ex>, Box<Ex>),
    /// `ExpressionList` with `isArray`: the elements and the ARRAY type (component: their higher type).
    Array(Vec<Ex>, TypeInfo),
    /// `ArrayConstructorByQuery`: the query's first column as an array of its type.
    ArrayQuery {
        query: Box<PreparedSelect>,
        correlated: bool,
        type_info: TypeInfo,
    },
    /// `ArrayElementReference`: the element at a 1-based index, of the component type.
    ArrayElement(Box<Ex>, Box<Ex>, TypeInfo),
    /// `SetClauseList.SetMultiple`: column `position` of an UPDATE's row assignment `(columns) = row`; the row
    /// expression is kept by the action of the assignment's first column (the lowest column id), which evaluates
    /// it for the other columns of the same `set`.
    RowAssign {
        set: usize,
        position: usize,
        columns: Vec<usize>,
        row: Option<Box<Ex>>,
    },
    /// `SetClauseList.SetAction.updateArray`: the value assigned to an array element of the column's old value,
    /// by the 1-based indexes (the column's own reference is the first expression).
    ArraySet(Box<Ex>, Vec<Ex>, Box<Ex>),
    /// `Variable`: a user variable and its type when the statement was prepared.
    Variable(String, TypeInfo),
    /// `SetFunction`: assigns the value to the user variable and returns it.
    SetVariable(String, Box<Ex>, TypeInfo),
    /// `Rownum`: the current row number of the statement (`Prepared.getCurrentRowNumber()`).
    Rownum,
    /// `FieldReference`: a ROW's field by ordinal (`None`: a JSON object's member), its name and type.
    Field(Box<Ex>, Option<usize>, String, TypeInfo),
    /// `CastSpecification` to a domain: the cast to its type, then its constraints.
    DomainCast(Box<Ex>, TypeInfo, i32),
    /// `DomainValueExpression`: the value a domain constraint checks, of the domain's type.
    DomainValue(TypeInfo),
    /// `BinaryOperation` of NUMERIC, DOUBLE PRECISION or REAL operands, with its result type.
    NumOp(BinaryOp, Box<Ex>, Box<Ex>, TypeInfo),
    /// `IntervalOperation`: the operands in its order and the forced type of a date-time subtraction.
    IntervalOp(IntervalOpType, Box<Ex>, Box<Ex>, Option<TypeInfo>),
    Concat(Vec<Ex>),
    Cmp(CompareType, Box<Ex>, Box<Ex>),
    And(Vec<Ex>, AndOr),
    Or(Vec<Ex>, AndOr),
    Not(Box<Ex>),
    IsNull(Box<Ex>, bool),
    BoolTest(Box<Ex>, bool, Option<bool>),
    Like {
        left: Box<Ex>,
        right: Box<Ex>,
        escape: Option<Box<Ex>>,
        not: bool,
        kind: LikeType,
    },
    Between {
        expr: Box<Ex>,
        not: bool,
        symmetric: bool,
        low: Box<Ex>,
        high: Box<Ex>,
    },
    InList {
        left: Box<Ex>,
        not: bool,
        values: Vec<Ex>,
    },
    /// `TypePredicate`: NOT and the types.
    TypePred(Box<Ex>, bool, Vec<TypeInfo>),
    /// A condition of a simple CASE written after WHEN without its left operand (`isWhenConditionOperand`): its
    /// left operand is the CASE operand; it holds when the condition is TRUE.
    WhenOperand(Box<Ex>),
    /// `ConditionInArray`.
    InArray {
        left: Box<Ex>,
        right: Box<Ex>,
        all: bool,
        compare_type: CompareType,
    },
    /// An aggregate: its slot in the group's accumulators.
    Agg {
        slot: usize,
    },
    Func(FunctionKind, Vec<Ex>),
    /// A value function of `expression::builtin` with the type `optimize` chose.
    Call(Builtin, Vec<Ex>, TypeInfo),
    Now {
        function: DateTimeFunction,
        scale: i32,
    },
    General(GeneralValue),
    Cast(Box<Ex>, TypeInfo),
    /// `SearchedCase`: when/then pairs, an else, and the combined type of the results (`None` while built).
    SearchedCase(Vec<(Ex, Ex)>, Option<Box<Ex>>, Option<TypeInfo>),
    SimpleCase(Box<Ex>, Vec<(Vec<Ex>, Ex)>, Option<Box<Ex>>, Option<TypeInfo>),
    /// `ExpressionList` (a row value).
    Row(Vec<Ex>),
    /// `ConditionInQuery` (`IN (query)`, quantified comparisons `op ALL / ANY (query)`).
    InQuery {
        left: Box<Ex>,
        not: bool,
        query: Box<PreparedSelect>,
        correlated: bool,
        all: bool,
        compare: CompareType,
    },
    /// A column of an enclosing query's filter (`depth` 1: the immediately enclosing query).
    Outer {
        depth: usize,
        filter: usize,
        column: usize,
        type_info: TypeInfo,
        qual: Qual,
    },
    /// `Subquery` (a scalar subquery).
    Subquery {
        query: Box<PreparedSelect>,
        correlated: bool,
    },
    /// `ExistsPredicate`.
    Exists {
        query: Box<PreparedSelect>,
        correlated: bool,
    },
    /// `UniquePredicate`.
    Unique {
        query: Box<PreparedSelect>,
        correlated: bool,
        nulls: NullsDistinct,
    },
}

/// The shape of an AND / OR: `ConditionAndOr` (two operands) or `ConditionAndOrN` (`n`), and for AND the
/// conditions it derives (`A = B AND B = 1` adds `A = 1`), which only make index conditions.
#[derive(Clone, Debug, Default)]
pub struct AndOr {
    pub n: bool,
    pub added: Vec<Ex>,
}

/// How a column reference was written (`ExpressionColumn.schemaName` / `tableAlias`), which its SQL repeats.
/// It is not part of an expression's identity: its `Debug` form is empty, so structural keys ignore it.
#[derive(Clone, Default, PartialEq)]
pub struct Qual(pub Option<Box<(Option<String>, String)>>);

impl std::fmt::Debug for Qual {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Ok(())
    }
}

impl Qual {
    /// The qualifiers of a parsed column reference.
    pub fn of(c: &ExpressionColumn) -> Qual {
        Qual(c.table.as_ref().map(|t| Box::new((c.schema.clone(), t.clone()))))
    }

    /// `Select.expandColumnList`: a wildcard's column names the filter's schema (`TableFilter.getSchemaName`)
    /// and alias.
    pub fn wildcard(f: &Filter) -> Qual {
        let schema = if f.has_alias || f.schema.is_empty() { None } else { Some(f.schema.clone()) };
        Qual(Some(Box::new((schema, f.alias.clone()))))
    }
}

/// The filters of the enclosing query levels being prepared, outermost first.
pub(crate) fn outer_filters() -> Vec<Vec<Filter>> {
    OUTER.with(|o| o.borrow().iter().map(|l| l.filters.clone()).collect())
}

/// An expression of a subquery without FROM moved to the enclosing level (`getDecrementQueryLevelVisitor`):
/// `None` if it reads its own level, has subqueries or aggregates.
fn decrement_level(e: &Ex) -> Option<Ex> {
    let mut ok = true;
    visit(e, &mut |x| {
        if matches!(
            x,
            Ex::Col { .. }
                | Ex::RowId { .. }
                | Ex::Agg { .. }
                | Ex::Subquery { .. }
                | Ex::Exists { .. }
                | Ex::Unique { .. }
                | Ex::InQuery { .. }
        ) {
            ok = false;
        }
    });
    if !ok {
        return None;
    }
    fn down(e: &Ex) -> Ex {
        match e {
            // Rownum.isEverything(DECREMENT_QUERY_LEVEL): the single row of the subquery, so its ROWNUM is 1
            Ex::Rownum => Ex::Const(Value::Bigint(1)),
            Ex::Outer { depth: 1, filter, column, qual, .. } => {
                Ex::Col { filter: *filter, column: *column, qual: qual.clone() }
            }
            Ex::Outer { depth, filter, column, type_info, qual } => Ex::Outer {
                depth: depth - 1,
                filter: *filter,
                column: *column,
                type_info: type_info.clone(),
                qual: qual.clone(),
            },
            other => map_children(other, &down),
        }
    }
    Some(down(e))
}

/// A copy of an expression with its direct subexpressions mapped.
fn map_children(e: &Ex, f: &dyn Fn(&Ex) -> Ex) -> Ex {
    let b = |x: &Ex| Box::new(f(x));
    let l = |v: &[Ex]| v.iter().map(f).collect::<Vec<_>>();
    match e {
        Ex::Neg(x) => Ex::Neg(b(x)),
        Ex::Not(x) => Ex::Not(b(x)),
        Ex::IsNull(x, n) => Ex::IsNull(b(x), *n),
        Ex::BoolTest(x, n, v) => Ex::BoolTest(b(x), *n, *v),
        Ex::Cast(x, t) => Ex::Cast(b(x), t.clone()),
        Ex::DomainCast(x, t, d) => Ex::DomainCast(b(x), t.clone(), *d),
        Ex::Bin(o, x, y) => Ex::Bin(*o, b(x), b(y)),
        Ex::IntervalOp(o, x, y, t) => Ex::IntervalOp(*o, b(x), b(y), t.clone()),
        Ex::NumOp(o, x, y, t) => Ex::NumOp(*o, b(x), b(y), t.clone()),
        Ex::Cmp(t, x, y) => Ex::Cmp(*t, b(x), b(y)),
        Ex::Concat(v) => Ex::Concat(l(v)),
        Ex::And(v, s) => Ex::And(l(v), AndOr { n: s.n, added: l(&s.added) }),
        Ex::Or(v, s) => Ex::Or(l(v), AndOr { n: s.n, added: l(&s.added) }),
        Ex::Func(k, v) => Ex::Func(*k, l(v)),
        Ex::Call(k, v, t) => Ex::Call(*k, l(v), t.clone()),
        Ex::Row(v) => Ex::Row(l(v)),
        Ex::Array(v, t) => Ex::Array(l(v), t.clone()),
        Ex::ArrayElement(a, i, t) => Ex::ArrayElement(b(a), b(i), t.clone()),
        Ex::Field(a, o, n, t) => Ex::Field(b(a), *o, n.clone(), t.clone()),
        Ex::ArraySet(old, idx, v) => Ex::ArraySet(b(old), l(idx), b(v)),
        Ex::RowAssign { set, position, columns, row } => {
            Ex::RowAssign { set: *set, position: *position, columns: columns.clone(), row: row.as_deref().map(b) }
        }
        Ex::Like { left, right, escape, not, kind } => {
            Ex::Like { left: b(left), right: b(right), escape: escape.as_deref().map(b), not: *not, kind: *kind }
        }
        Ex::Between { expr, not, symmetric, low, high } => {
            Ex::Between { expr: b(expr), not: *not, symmetric: *symmetric, low: b(low), high: b(high) }
        }
        Ex::InList { left, not, values } => Ex::InList { left: b(left), not: *not, values: l(values) },
        Ex::InArray { left, right, all, compare_type } => {
            Ex::InArray { left: b(left), right: b(right), all: *all, compare_type: *compare_type }
        }
        Ex::WhenOperand(x) => Ex::WhenOperand(b(x)),
        Ex::TypePred(x, not, t) => Ex::TypePred(b(x), *not, t.clone()),
        Ex::SearchedCase(w, x, t) => {
            Ex::SearchedCase(w.iter().map(|(a, c)| (f(a), f(c))).collect(), x.as_deref().map(b), t.clone())
        }
        Ex::SimpleCase(o, w, x, t) => {
            Ex::SimpleCase(b(o), w.iter().map(|(a, c)| (l(a), f(c))).collect(), x.as_deref().map(b), t.clone())
        }
        other => other.clone(),
    }
}

/// The enclosing queries of the subquery being prepared, innermost last (`Query.prepare` resolves a column
/// it cannot find in its own filters in the outer resolvers).
struct OuterLevel {
    filters: Vec<Filter>,
    /// The subquery prepared inside this level reads this level or one further out.
    inner_correlated: bool,
}

thread_local! {
    /// `SET(@name, value)` / `@name := value` evaluated by the running statement, in order: the entry points
    /// apply them to the session (`SessionLocal.setVariable`).
    pub static PENDING_VARIABLES: std::cell::RefCell<Vec<(String, Value)>> = const { std::cell::RefCell::new(Vec::new()) };
    static OUTER: std::cell::RefCell<Vec<OuterLevel>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The WINDOW clauses of the selects being prepared, innermost last (`Select.getWindow`, then the parent
    /// select's).
    static WINDOWS: std::cell::RefCell<Vec<Vec<(String, WindowSpec<Expression>)>>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The `mapColumns` state of the expression being resolved: 0 `MAP_INITIAL`, 1 `MAP_IN_AGGREGATE`,
    /// 2 `MAP_IN_WINDOW`.
    static MAP_STATE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    /// The common table expressions in scope (`QueryScope.tableSubqueries`), innermost last.
    static CTES: std::cell::RefCell<Vec<CteEntry>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The rows of the previous step of the recursive common table expressions being evaluated, by work table id
    /// (`CTE.getRecursiveResult()`).
    static WORK_TABLES: std::cell::RefCell<HashMap<usize, Vec<Vec<Value>>>> =
        std::cell::RefCell::new(HashMap::new());
    static NEXT_WORK_TABLE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The rows of the data change delta tables of the query being run, by the address of their source.
    static DELTA_ROWS: std::cell::RefCell<HashMap<usize, Vec<Vec<Value>>>> = std::cell::RefCell::new(HashMap::new());
    /// `deltaChangeCollector` of the data change statement being run for a delta table.
    static DELTA_COLLECTOR: std::cell::RefCell<Option<(ast::DeltaOption, Vec<Vec<Value>>)>> =
        const { std::cell::RefCell::new(None) };
    /// The data type of `VALUE` while a domain constraint is resolved (`DomainColumnResolver`).
    static DOMAIN_TYPE: std::cell::RefCell<Option<TypeInfo>> = const { std::cell::RefCell::new(None) };
    /// While a command is prepared: the column type each parameter was bound to (`Parameter.setColumn`).
    static PARAMETER_COLUMNS: std::cell::RefCell<Option<Vec<Option<TypeInfo>>>> =
        const { std::cell::RefCell::new(None) };
}

/// `Parameter.setColumn(column)`: parameter `index` takes the type of the column it is compared with or assigned
/// to, which its metadata shows (`Parameter.getType()` before a value is set). The last binding wins.
pub fn bind_parameter(index: usize, t: &TypeInfo) {
    PARAMETER_COLUMNS.with(|p| {
        if let Some(types) = &mut *p.borrow_mut() {
            if types.len() <= index {
                types.resize(index + 1, None);
            }
            types[index] = Some(t.clone());
        }
    });
}

thread_local! {
    /// The parameter values of the execution that prepares its command again (`Prepared.prepareAlways`).
    pub static PREPARE_PARAMS: std::cell::RefCell<Option<Vec<Value>>> = const { std::cell::RefCell::new(None) };
}

thread_local! {
    /// The values of a statement's own `{1: 'Hello'}` parameters while it is prepared: `Parameter.getType()` is the
    /// type of the value once it is set.
    pub static SQL_PARAM_VALUES: std::cell::RefCell<Option<Vec<Value>>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f` (preparing a command) and returns the column types its parameters were bound to.
pub fn with_parameter_types<T>(f: impl FnOnce() -> T) -> (T, Vec<Option<TypeInfo>>) {
    let saved = PARAMETER_COLUMNS.with(|p| p.replace(Some(Vec::new())));
    let r = f();
    let types = PARAMETER_COLUMNS.with(|p| p.replace(saved)).unwrap_or_default();
    (r, types)
}

/// A common table expression in scope: its definition and how many entries before it its query sees, or, while
/// a recursive one's step is prepared, the work table that stands for itself.
#[derive(Clone, Debug)]
struct CteEntry {
    name: String,
    columns: Option<Vec<String>>,
    query: Query,
    recursive: bool,
    scope_len: usize,
    work: Option<(usize, Vec<ResultColumn>)>,
}

/// Restores the CTE stack to its length on entry when dropped.
struct CteLevel(usize);

impl CteLevel {
    fn enter() -> CteLevel {
        CteLevel(CTES.with(|c| c.borrow().len()))
    }
}

impl Drop for CteLevel {
    fn drop(&mut self) {
        CTES.with(|c| c.borrow_mut().truncate(self.0));
    }
}

/// Runs `f` with only the first `len` common table expressions in scope (the scope a CTE was defined in).
fn with_cte_scope<T>(len: usize, f: impl FnOnce() -> T) -> T {
    let tail: Vec<CteEntry> = CTES.with(|c| c.borrow_mut().split_off(len));
    let r = f();
    CTES.with(|c| {
        let mut c = c.borrow_mut();
        c.truncate(len);
        c.extend(tail);
    });
    r
}

/// The common table expression a table name without schema names, innermost first (`getWithSubquery`).
fn find_cte(name: &str) -> Option<usize> {
    CTES.with(|c| c.borrow().iter().rposition(|e| e.name == name))
}

/// The column names of a CTE: its column list, else its query's (`createQueryColumnTemplateList`).
fn cte_columns(e: &CteEntry, columns: &[ResultColumn]) -> R<Vec<ResultColumn>> {
    let mut columns = columns.to_vec();
    if let Some(names) = &e.columns {
        if names.len() != columns.len() {
            return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
        }
        for (c, n) in columns.iter_mut().zip(names) {
            c.label = n.clone();
        }
    }
    Ok(columns)
}

/// `Table.setColumns`: a derived table or common table expression whose column has no data type (a bare `?`)
/// cannot be built (UNKNOWN_DATA_TYPE_1 with the column's SQL).
fn check_column_types(columns: &[ResultColumn]) -> R<()> {
    match columns.iter().find(|c| c.type_info.value_type == vt::UNKNOWN) {
        Some(c) => {
            let mut q = String::new();
            crate::util::string_utils::quote_identifier(&mut q, &c.label);
            Err(DbException::get(message::UNKNOWN_DATA_TYPE_1, &[&q]))
        }
        None => Ok(()),
    }
}

/// A FROM item naming a common table expression (`CTE` with its `RegularQueryExpressionIndex` or
/// `RecursiveIndex`), or a recursive one's work table inside its own step.
fn cte_filter(db: &Database, s: &SessionState, index: usize, alias: Option<&String>) -> R<Filter> {
    let e = CTES.with(|c| c.borrow()[index].clone());
    if let Some((id, columns)) = &e.work {
        let mut f = Filter::derived(
            alias.unwrap_or(&e.name),
            Derived { columns: columns.clone(), source: DerivedSource::WorkTable(*id) },
        );
        f.has_alias = alias.is_some();
        f.cte = Some(e.name.clone());
        return Ok(f);
    }
    let mut f = with_cte_scope(e.scope_len, || -> R<Filter> {
        if !e.recursive {
            let p = prepare_query(db, s, &e.query)?;
            let columns = cte_columns(&e, &p.columns[..p.visible])?;
            check_column_types(&columns)?;
            return Ok(Filter::derived(
                alias.unwrap_or(&e.name),
                Derived { columns, source: DerivedSource::Query(Box::new(p)) },
            ));
        }
        let Query::Union { union_type, left, right, .. } = &e.query else {
            return Err(crate::message::syntax_error_expected(&e.name, 0, "recursive queries without UNION"));
        };
        let union_all = match union_type {
            ast::UnionType::UnionAll => true,
            ast::UnionType::Union => false,
            _ => return Err(DbException::unsupported("recursive queries with EXCEPT or INTERSECT")),
        };
        let anchor = prepare_query(db, s, left)?;
        let work_columns = cte_columns(&e, &anchor.columns[..anchor.visible])?;
        let id = NEXT_WORK_TABLE.with(|n| {
            let id = n.get();
            n.set(id + 1);
            id
        });
        CTES.with(|c| {
            c.borrow_mut().push(CteEntry { work: Some((id, work_columns.clone())), ..e.clone() });
        });
        let step = prepare_query(db, s, right);
        CTES.with(|c| c.borrow_mut().pop());
        let step = step?;
        if step.visible != anchor.visible {
            return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
        }
        let mut columns = Vec::with_capacity(anchor.visible);
        for (i, c) in work_columns.iter().enumerate() {
            let mut c = c.clone();
            c.type_info = TypeInfo::higher(&anchor.columns[i].type_info, &step.columns[i].type_info)?;
            columns.push(c);
        }
        Ok(Filter::derived(
            alias.unwrap_or(&e.name),
            Derived {
                columns,
                source: DerivedSource::Recursive { id, union_all, anchor: Box::new(anchor), step: Box::new(step) },
            },
        ))
    })?;
    // the CTE's filter always has an alias (its name, when none is given)
    f.has_alias = true;
    f.cte = Some(e.name.clone());
    Ok(f)
}

/// `Query.writeWithList`: one common table expression's name, column names and query SQL.
#[derive(Clone, Debug)]
pub struct WithItem {
    pub name: String,
    pub columns: Vec<String>,
    pub sql: String,
    pub recursive: bool,
}

/// Prepares a query with a WITH clause: the common table expressions are in scope while the query (and each
/// later expression) is prepared.
fn prepare_with(
    db: &Database,
    s: &SessionState,
    recursive: bool,
    ctes: &[ast::CommonTableExpression],
    body: &Query,
) -> R<PreparedSelect> {
    let _level = CteLevel::enter();
    let mut items = Vec::new();
    for c in ctes {
        let scope_len = CTES.with(|x| x.borrow().len());
        let mut e = CteEntry {
            name: c.name.clone(),
            columns: c.columns.clone(),
            query: (*c.query).clone(),
            recursive: false,
            scope_len,
            work: None,
        };
        // a CTE of WITH RECURSIVE is recursive when its query does not compile without itself
        if recursive && prepare_query(db, s, &c.query).is_err() {
            e.recursive = true;
        }
        CTES.with(|x| x.borrow_mut().push(e.clone()));
        let f = cte_filter(db, s, scope_len, None)?;
        let d = f.derived.as_deref().expect("derived");
        let sql = match &d.source {
            DerivedSource::Query(p) => super::plan::Sql::new(db).query(&[], p, 0),
            DerivedSource::Recursive { union_all, anchor, step, .. } => {
                let sql = super::plan::Sql::new(db);
                format!(
                    "({})\n{}\n({})",
                    sql.query(&[], anchor, 0),
                    if *union_all { "UNION ALL" } else { "UNION" },
                    sql.query(&[], step, 0)
                )
            }
            _ => String::new(),
        };
        items.push(WithItem {
            name: c.name.clone(),
            columns: d.columns.iter().map(|x| x.label.clone()).collect(),
            sql,
            recursive: e.recursive,
        });
    }
    let mut p = prepare_query(db, s, body)?;
    p.plan.with = items;
    Ok(p)
}

/// Sets the `mapColumns` state while an operation's arguments resolve; the previous state comes back on drop.
struct MapState(u8);

impl MapState {
    fn enter(state: u8) -> MapState {
        MapState(MAP_STATE.with(|c| c.replace(state)))
    }
}

impl Drop for MapState {
    fn drop(&mut self) {
        MAP_STATE.with(|c| c.set(self.0));
    }
}

/// The WINDOW clause of a select for the time it is prepared, with the initial `mapColumns` state.
struct SelectLevel(u8);

impl SelectLevel {
    fn enter(windows: &[(String, WindowSpec<Expression>)]) -> SelectLevel {
        WINDOWS.with(|w| w.borrow_mut().push(windows.to_vec()));
        SelectLevel(MAP_STATE.with(|c| c.replace(0)))
    }
}

impl Drop for SelectLevel {
    fn drop(&mut self) {
        WINDOWS.with(|w| w.borrow_mut().pop());
        MAP_STATE.with(|c| c.set(self.0));
    }
}

/// `Window.resolveWindows`: a window naming an existing window takes the PARTITION BY, ORDER BY and frame it
/// does not have from it (looked up in this select, then in the enclosing ones).
fn merge_window(w: &WindowSpec<Expression>, depth: usize) -> R<WindowSpec<Expression>> {
    let mut w = w.clone();
    let Some(parent) = w.parent.take() else { return Ok(w) };
    let found = WINDOWS.with(|levels| {
        levels.borrow().iter().rev().find_map(|l| l.iter().find(|(n, _)| *n == parent).map(|(_, x)| x.clone()))
    });
    let Some(p) = found.filter(|_| depth < 64) else {
        return Err(DbException::get(message::WINDOW_NOT_FOUND_1, &[&parent]));
    };
    let p = merge_window(&p, depth + 1)?;
    if w.partition_by.is_none() {
        w.partition_by = p.partition_by;
    }
    if w.order_by.is_none() {
        w.order_by = p.order_by;
    }
    if w.frame.is_none() {
        w.frame = p.frame;
    }
    Ok(w)
}

/// `ConstraintDomain.check(session, value)` of one constraint: its expression evaluated with `VALUE` = `v`.
pub fn check_domain_constraint(ctx: &mut Ctx, ex: &Ex, v: &Value) -> R<()> {
    let saved = std::mem::replace(&mut ctx.domain_value, v.clone());
    let r = eval(ctx, ex);
    ctx.domain_value = saved;
    // both TRUE and NULL are OK
    if bool_of(&r?)? == Some(false) {
        let trace = crate::command::plan::Sql::new(ctx.db).ex(&[], ex, ops::sql_flags::TRACE);
        return Err(DbException::get(message::CHECK_CONSTRAINT_VIOLATED_1, &[&trace]));
    }
    Ok(())
}

/// `Domain.checkConstraints(session, value)`: the domain's constraints, then its parent's.
pub fn check_domain(ctx: &mut Ctx, domain: i32, v: &Value) -> R<()> {
    let mut next = Some(domain);
    while let Some(id) = next {
        let Some(d) = ctx.db.domains.get(&id) else { break };
        let (constraints, t) = (d.constraints.clone(), d.type_info.clone());
        next = d.parent.as_ref().map(|p| p.0);
        for cid in constraints {
            let Some(crate::schema::ConstraintKind::Domain { expression, .. }) =
                ctx.db.constraints.get(&cid).map(|c| c.kind.clone())
            else {
                continue;
            };
            let ex = resolve_domain_check(ctx.db, None, &expression, &t)?;
            check_domain_constraint(ctx, &ex, v)?;
        }
    }
    Ok(())
}

/// A domain constraint's expression resolved with `VALUE` of the domain's type (`ConstraintDomain.setExpression`).
pub fn resolve_domain_check(db: &Database, s: Option<&SessionState>, e: &Expression, t: &TypeInfo) -> R<Ex> {
    DOMAIN_TYPE.with(|d| *d.borrow_mut() = Some(t.clone()));
    let r = Scope { db, filters: &[], aggregates: None, session: s }.resolve(e);
    DOMAIN_TYPE.with(|d| *d.borrow_mut() = None);
    r
}

/// Prepares a subquery with `filters` as its innermost enclosing level; returns it and whether it is correlated.
fn prepare_subquery(db: &Database, s: &SessionState, filters: &[Filter], q: &Query) -> R<(PreparedSelect, bool)> {
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            OUTER.with(|o| o.borrow_mut().pop());
        }
    }
    OUTER.with(|o| o.borrow_mut().push(OuterLevel { filters: filters.to_vec(), inner_correlated: false }));
    let _pop = Pop;
    let p = prepare_query(db, s, q)?;
    let correlated = OUTER.with(|o| o.borrow().last().is_some_and(|l| l.inner_correlated));
    Ok((p, correlated))
}

/// `Subquery.optimize` (`Query.prepare`) of a stored expression's queries when its column, check constraint or
/// domain is created: each query directly in the expression (a scalar subquery, EXISTS, UNIQUE, IN) that the
/// parsed-query renderer (`sql::plan_sql`) cannot write keeps the prepared query's plan SQL in `QueryEnd.plan`, as
/// H2 keeps the prepared query whose `getPlanSQL` it writes (joins in the optimizer's order, inner join conditions
/// in WHERE, ORDER BY result columns as their index). `filters` are the outer level (a check's table). A query that
/// does not prepare fails the statement, as in H2.
pub fn plan_stored_queries(db: &Database, s: &SessionState, filters: &[Filter], e: &mut Expression) -> R<()> {
    use crate::expression::sql;
    let mut result = Ok(());
    e.walk_mut(&mut |x| {
        if result.is_err() {
            return;
        }
        let (q, distinct) = match x {
            Expression::Subquery(q) | Expression::Exists(q) | Expression::Unique(q, _) => (q, None),
            // ConditionInQuery: Query.setDistinctIfPossible before the query is prepared
            Expression::InQuery { query, all: false, compare_type: CompareType::Equal, .. } => {
                let d = sql::distinct_if_possible(query);
                (query, d)
            }
            _ => return,
        };
        let planned = distinct.as_ref().unwrap_or(&**q);
        if sql::plan_sql(planned, 0).is_some() {
            return;
        }
        result = prepare_subquery(db, s, filters, planned).map(|(p, _)| {
            let level = super::plan::Level { filters, aggregates: &[] };
            q.end_mut().plan = Some(super::plan::Sql::new(db).query(&[level], &p, 0));
        });
    });
    result
}

/// One aggregate of a group query.
#[derive(Clone, Debug)]
pub struct AggDef {
    pub kind: AggregateType,
    pub arg: Option<Ex>,
    pub distinct: bool,
    pub filter: Option<Ex>,
    pub type_info: TypeInfo,
    /// `orderByList`.
    pub order: Vec<(Ex, i32)>,
    /// The arguments after the first (the X of a binary set function, the rest of a hypothetical row).
    pub extra: Vec<Ex>,
    /// LISTAGG's separator and ON OVERFLOW clause.
    pub listagg: Option<Box<crate::expression::ListaggArgs<Ex>>>,
    /// The window of a window aggregate or window function (`DataAnalysisOperation.over`); its value is computed
    /// per row after the rows (or groups) are gathered, not accumulated per group.
    pub window: Option<Box<WinDef>>,
}

impl AggDef {
    /// What a row passes besides its argument: the ORDER BY keys, the further arguments, then LISTAGG's
    /// separator and filter.
    pub fn key_exprs(&self) -> impl Iterator<Item = &Ex> {
        let la = self.listagg.as_deref();
        self.order
            .iter()
            .map(|(e, _)| e)
            .chain(self.extra.iter())
            .chain(la.and_then(|l| l.separator.as_ref()))
            .chain(la.and_then(|l| l.filter.as_ref()))
    }
}

/// A window operation: the resolved window specification and, for a window function, the function (`kind` of
/// its `AggDef` is then unused).
#[derive(Clone, Debug)]
pub struct WinDef {
    pub function: Option<WinFn>,
    pub spec: WindowSpec<Ex>,
}

/// `WindowFunction`.
#[derive(Clone, Debug)]
pub struct WinFn {
    pub kind: WindowFunctionType,
    pub args: Vec<Ex>,
    pub from_last: bool,
    pub ignore_nulls: bool,
}

/// `TableFilter`: a table in a FROM clause.
#[derive(Clone, Debug)]
pub struct Filter {
    /// `TableFilter.scanCount`: the cursor reads of the last execution, shown by `EXPLAIN ANALYZE`.
    pub scan_count: std::cell::Cell<i64>,
    /// `None` for `DUAL` / SELECT without FROM.
    pub table_id: Option<i32>,
    /// The alias the filter answers to (the table name without one).
    pub alias: String,
    /// Whether the FROM clause gave an alias (`TableFilter.alias` is set; a derived table always has one).
    pub has_alias: bool,
    pub schema: String,
    pub outer: bool,
    /// The ON condition of an outer join.
    pub join_condition: Option<Ex>,
    /// The index chosen by the planner (`None`: the scan / primary index).
    pub index: Option<i32>,
    /// `TableFilter.indexHints`: the index names (as the table names them) `USE INDEX (...)` allows the planner.
    pub index_hints: Option<Vec<String>>,
    /// The index is read backwards (`TableFilter.setIndex(index, reverse)` for an ORDER BY it serves).
    pub reverse: bool,
    pub index_conditions: Vec<IndexCondition>,
    /// A derived table, table value constructor, set operation or table function (`table_id` is `None`).
    pub derived: Option<Box<Derived>>,
    /// `derivedColumnMap`: the column names a FROM item renamed (`T(A, B)`), as EXPLAIN shows them.
    pub derived_names: Option<Vec<String>>,
    /// `filterCondition`: the parts of the WHERE condition checked as soon as this filter has a row (shown by
    /// EXPLAIN).
    pub filter_condition: Option<Ex>,
    /// The view a derived filter reads (`TableView`), by object id.
    pub view: Option<i32>,
    /// The common table expression a derived filter reads, by name.
    pub cte: Option<String>,
    /// The filters the join order must place before this one (`None`: the filters before it in the FROM clause
    /// when it is joined with a join condition, none otherwise).
    pub join_deps: Option<Vec<usize>>,
    /// `commonJoinColumns` of USING / NATURAL joins: this filter's column, the filter and column `SELECT *`
    /// shows in its place.
    pub common_join_columns: Vec<(usize, usize, usize)>,
    /// `commonJoinColumnsToExclude`: columns `SELECT *` leaves out (shown through the other filter).
    pub common_join_exclude: Vec<usize>,
    /// The declared columns of a TABLE function, for its SQL.
    pub table_function_columns: Option<Vec<(String, Option<TypeInfo>)>>,
    /// `nestedJoin`: this filter is the `DualTable` a parenthesized or chained join hangs on, and these are the
    /// filters of that join in its chain order (each with its own join condition and outer flag).
    pub nested: Option<Vec<usize>>,
    /// `RegularQueryExpressionIndex.query`: the view's (or derived table's) query with the outer conditions added as
    /// `?n` parameters (`Query.addGlobalCondition`), planned again; shown by EXPLAIN, never run.
    pub pushed: Option<Box<PreparedSelect>>,
    /// The values of `pushed`'s extra parameters (from the first one on), when each is a single comparison; set only
    /// for a union view with its own limit, whose rows depend on the pushed conditions (run in place of the query).
    pub pushed_args: Option<(usize, Vec<PushedArg>)>,
    /// The view index `pushed` came from (`ViewIndexes`): the view's id and the masks.
    pub pushed_key: Option<(i32, Vec<i32>)>,
}

impl Filter {
    pub fn dual() -> Filter {
        Filter {
            table_id: None,
            alias: "DUAL".to_string(),
            has_alias: false,
            schema: String::new(),
            outer: false,
            join_condition: None,
            index: None,
            index_hints: None,
            reverse: false,
            index_conditions: Vec::new(),
            derived: None,
            derived_names: None,
            filter_condition: None,
            view: None,
            cte: None,
            join_deps: None,
            common_join_columns: Vec::new(),
            common_join_exclude: Vec::new(),
            table_function_columns: None,
            nested: None,
            pushed: None,
            pushed_args: None,
            pushed_key: None,
            scan_count: std::cell::Cell::new(0),
        }
    }

    /// A filter over a derived source.
    pub fn derived(alias: &str, d: Derived) -> Filter {
        Filter { alias: alias.to_string(), has_alias: true, derived: Some(Box::new(d)), ..Filter::dual() }
    }
}

/// A table whose rows are computed when a query reads it (`TableView`, `RangeTable`, the table of a
/// `TableValueConstructor` or a `SelectUnion`).
#[derive(Clone, Debug)]
pub struct Derived {
    /// Column names and types.
    pub columns: Vec<ResultColumn>,
    pub source: DerivedSource,
}

#[derive(Clone, Debug)]
pub enum DerivedSource {
    /// A query (a derived table).
    Query(Box<PreparedSelect>),
    /// `TableValueConstructor` rows.
    Values(Vec<Vec<Ex>>),
    /// `SelectUnion`.
    Union { union_type: ast::UnionType, left: Box<PreparedSelect>, right: Box<PreparedSelect> },
    /// `RangeTable` (`SYSTEM_RANGE` / `GENERATE_SERIES`).
    Range { min: Ex, max: Ex, step: Option<Ex> },
    /// An `INFORMATION_SCHEMA` table, by its type.
    Meta(usize),
    /// A recursive common table expression (`RecursiveIndex.find`): the anchor's rows, then the step's rows over
    /// the previous step's until a step returns none.
    Recursive { id: usize, union_all: bool, anchor: Box<PreparedSelect>, step: Box<PreparedSelect> },
    /// A recursive common table expression read inside its own step: the previous step's rows.
    WorkTable(usize),
    /// `ArrayTableFunction`: the arguments' elements as rows (`function` 0 UNNEST, 1 TABLE, 2 TABLE_DISTINCT).
    ArrayTable { function: u8, args: Vec<Ex>, ordinality: bool },
    /// `CSVReadFunction`: the rows of the file the arguments name, read when the query runs.
    CsvRead { args: Vec<Ex> },
    /// `FunctionTable` of a user-defined function returning a `ResultSet`: the rows it makes when the query runs.
    JavaTable { java: crate::schema::function_alias::JavaRef, args: Vec<Ex> },
    /// `DataChangeDeltaTable`: the rows a data change statement collects when the query runs.
    DeltaTable { option: ast::DeltaOption, statement: Box<Statement>, sql: String },
}

/// `IndexCondition`.
#[derive(Clone, Debug)]
pub struct IndexCondition {
    pub column: usize,
    pub compare: IndexCompare,
}

/// The value of one parameter `view_pushdown` adds: a comparison's, or an IN list's (one query run per distinct value).
#[derive(Clone, Debug)]
pub enum PushedArg {
    One(Ex),
    /// The column and the values.
    List(usize, Vec<Ex>),
}

#[derive(Clone, Debug)]
pub enum IndexCompare {
    /// `Comparison.FALSE`: the filter has no rows (`column` is unused).
    False,
    Cmp(CompareType, Ex),
    InList(Vec<Ex>),
    InQuery(Box<PreparedSelect>),
    /// `IndexCondition.getInArray`: the elements of an array expression.
    InArray(Ex),
    /// `IndexCondition.getCompoundInList`: `(a, b) IN ((1, 2), ...)` on the columns (the condition's `column` is the
    /// first of them), each value a row expression.
    InRows(Vec<usize>, Vec<Ex>),
}

const EQUALITY: i32 = 1;
const START: i32 = 2;
const END: i32 = 4;
const RANGE: i32 = START | END;
/// `IndexCondition.SPATIAL_INTERSECTS`.
const SPATIAL_INTERSECTS: i32 = 16;
/// The `column` of an index condition on `_ROWID_` (`Column.getColumnId() < 0`).
pub const ROWID: usize = usize::MAX;

impl IndexCondition {
    /// `getMask(indexConditions)`.
    fn mask(&self) -> i32 {
        match &self.compare {
            IndexCompare::InList(_) | IndexCompare::InQuery(_) | IndexCompare::InArray(_) | IndexCompare::InRows(..) => {
                EQUALITY
            }
            IndexCompare::False => 8,
            IndexCompare::Cmp(t, _) => match t {
                CompareType::Equal | CompareType::EqualNullSafe => EQUALITY,
                CompareType::BiggerEqual | CompareType::Bigger => START,
                CompareType::SmallerEqual | CompareType::Smaller => END,
                CompareType::SpatialIntersects => SPATIAL_INTERSECTS,
                _ => 0,
            },
        }
    }

    fn expressions(&self) -> Vec<&Ex> {
        match &self.compare {
            IndexCompare::Cmp(_, e) => vec![e],
            IndexCompare::InList(l) | IndexCompare::InRows(_, l) => l.iter().collect(),
            IndexCompare::InArray(e) => vec![e],
            IndexCompare::InQuery(_) | IndexCompare::False => Vec::new(),
        }
    }
}

/// An ORDER BY term: a result column index and the sort type.
#[derive(Clone, Debug)]
pub struct SortTerm {
    pub column: usize,
    pub sort_type: i32,
    /// `ORDER BY ?`: the parameter holding the (1-based, negative: descending) result column, read when the
    /// query runs (`Query.prepareOrder`).
    pub param: Option<usize>,
}

/// `Select` after preparation.
#[derive(Clone, Debug)]
pub struct PreparedSelect {
    pub filters: Vec<Filter>,
    /// The filters in join order (indexes into `filters`).
    pub order: Vec<usize>,
    pub expressions: Vec<Ex>,
    pub columns: Vec<ResultColumn>,
    /// Result columns shown (the rest are ORDER BY helpers).
    pub visible: usize,
    pub condition: Option<Ex>,
    pub distinct: bool,
    pub aggregates: Vec<AggDef>,
    pub group_query: bool,
    /// GROUP BY expressions (empty: one group over every row when `group_query`).
    pub group_by: Vec<Ex>,
    /// HAVING, evaluated per group.
    pub having: Option<Ex>,
    pub sort: Vec<SortTerm>,
    pub offset: Option<Ex>,
    pub fetch: Option<Ex>,
    pub for_update: bool,
    /// `ForUpdate.getTimeoutMillis()`: -1 the transaction's lock timeout, 0 NOWAIT, -2 SKIP LOCKED.
    pub for_update_timeout: i32,
    /// QUALIFY, evaluated per row after the window operations.
    pub qualify: Option<Ex>,
    pub plan: PlanInfo,
}

/// What `getPlanSQL` shows beyond the clauses, set while preparing and planning.
#[derive(Clone, Debug, Default)]
pub struct PlanInfo {
    /// `Select.groupIndex`: per GROUP BY key, the select expression it stands for.
    pub group_found: Vec<Option<usize>>,
    /// `Select.groupByCopies`: per select expression, the one it copies (-1: none).
    pub group_copies: Vec<i32>,
    /// `Select.groupByExpression`: select expressions that are group keys.
    pub group_expr: Vec<bool>,
    /// A table value constructor or a set operation, prepared as a select over its one derived filter.
    pub wrapper: bool,
    /// `TABLE name` (`isExplicitTable`).
    pub explicit_table: bool,
    /// No FROM clause (`TableFilter.isNoFromClauseFilter`).
    pub no_from: bool,
    /// The aliases of the select list (`Alias` expressions), by visible column.
    pub aliases: Vec<Option<String>>,
    /// `isQuickAggregateQuery`.
    pub quick_aggregate: bool,
    /// `isDistinctQuery`.
    pub distinct_query: bool,
    /// `indexSortedColumns` (`IndexSort.FULLY_SORTED` is `i32::MAX`).
    pub index_sorted: i32,
    /// `isGroupSortedQuery`.
    pub group_sorted: bool,
    /// `Query.getCost()`: the plan's cost.
    pub cost: f64,
    /// The WITH clause (`Query.withClause`).
    pub with: Vec<WithItem>,
    /// `FETCH ... PERCENT`.
    pub fetch_percent: bool,
    /// `FETCH ... WITH TIES`.
    pub with_ties: bool,
    /// `distinctIndexes`: the result columns of DISTINCT ON.
    pub distinct_on: Option<Vec<usize>>,
    /// Columns of a group query outside its GROUP BY expressions and aggregates, with their trace SQL: H2 checks
    /// them per group as rows arrive (`ExpressionColumn.updateAggregate`), they must not change within a group.
    pub lazy_grouped: Vec<(Ex, String)>,
    /// The trace SQL of the column the window stage of a group query reads first (`getValue` in
    /// `isGroupWindowStage2`); its error answers an empty implicit group, before the select list is evaluated.
    pub window_grouped: Option<String>,
    /// `ConditionLocalAndGlobal`: conditions added to the query by `Query.addGlobalCondition`, shown after the
    /// query's own WHERE / HAVING / QUALIFY (`condition` / `having` / `qualify`) as `_LOCAL_AND_GLOBAL_`.
    pub global: Vec<(GlobalTarget, Ex)>,
}

/// The clause `Select.addGlobalCondition` adds a condition to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GlobalTarget {
    Where,
    Having,
    Qualify,
}

/// What preparing a query or DML statement resolved.
#[derive(Clone, Debug)]
pub enum PreparedStatement {
    Select(Box<PreparedSelect>),
    Call(Ex, ResultColumn),
    Insert(Box<super::dml::PreparedInsert>),
    Update(Box<super::dml::PreparedUpdate>),
    Delete(Box<super::dml::PreparedDelete>),
    Merge(Box<super::dml::PreparedMerge>),
    MergeUsing(Box<super::dml::PreparedMergeUsing>),
    /// `Explain` of a prepared statement.
    /// `Explain`: the statement, and whether it is run first (`EXPLAIN ANALYZE`).
    Explain(Box<PreparedStatement>, bool),
}

/// Name resolution scope: the filters of a query.
pub struct Scope<'a> {
    pub db: &'a Database,
    pub filters: &'a [Filter],
    /// Aggregates collected while resolving (None when aggregates are not allowed here).
    pub aggregates: Option<&'a mut Vec<AggDef>>,
    /// The session, for subqueries (`None` where none can appear).
    pub session: Option<&'a SessionState>,
}

pub fn quote_if_required(s: &str) -> String {
    if crate::command::token::is_simple_identifier(s, false, false) { s.to_string() } else { quoted(s) }
}

fn column_trace_name(c: &ExpressionColumn) -> String {
    let mut parts = Vec::new();
    if let Some(s) = &c.schema {
        parts.push(quote_if_required(s));
    }
    if let Some(t) = &c.table {
        parts.push(quote_if_required(t));
    }
    parts.push(match &c.column {
        Some(n) => quote_if_required(n),
        None => "_ROWID_".to_string(),
    });
    parts.join(".")
}

impl Scope<'_> {
    /// `Parameter.setColumn` from `Comparison.optimize`: one side a column, the other a parameter.
    fn bind_compared_parameter(&self, l: &Ex, r: &Ex) {
        match (l, r) {
            (Ex::Col { .. }, Ex::Param(i)) => bind_parameter(*i, &self.type_of(l)),
            (Ex::Param(i), Ex::Col { .. }) => bind_parameter(*i, &self.type_of(r)),
            _ => {}
        }
    }

    /// `ExpressionColumn.mapColumns` over the filters.
    fn resolve_column(&self, c: &ExpressionColumn) -> R<Ex> {
        let mut found: Option<Ex> = None;
        for (i, f) in self.filters.iter().enumerate() {
            if let Some(t) = &c.table {
                if !names_equal(t, &f.alias) {
                    continue;
                }
                if let Some(s) = &c.schema {
                    if !names_equal(s, &f.schema) {
                        continue;
                    }
                }
            }
            if let Some(d) = &f.derived {
                if let Some(name) = &c.column {
                    if let Some(col) = d.columns.iter().position(|x| names_equal(&x.label, name)) {
                        if found.is_some() {
                            return Err(DbException::get(message::AMBIGUOUS_COLUMN_NAME_1, &[name]));
                        }
                        found = Some(Ex::Col { filter: i, column: col, qual: Qual::of(c) });
                    }
                }
                continue;
            }
            let Some(table_id) = f.table_id else { continue };
            let table = self.db.table(table_id);
            match &c.column {
                None => {
                    if c.table.is_some() || found.is_none() {
                        found = Some(Ex::RowId { filter: i, qual: Qual::of(c) });
                    }
                }
                Some(name) => {
                    let col = match &f.derived_names {
                        Some(names) => names.iter().position(|n| names_equal(n, name)),
                        None => table.column_index(name),
                    };
                    if let Some(col) = col {
                        if found.is_some() {
                            return Err(DbException::get(message::AMBIGUOUS_COLUMN_NAME_1, &[name]));
                        }
                        found = Some(Ex::Col { filter: i, column: col, qual: Qual::of(c) });
                    }
                }
            }
        }
        if let Some(f) = found {
            return Ok(f);
        }
        if let Some(f) = self.resolve_outer(c)? {
            return Ok(f);
        }
        // readIfSequencePseudoColumn (Mode.nextvalAndCurrvalPseudoColumns): SEQ.NEXTVAL, SCHEMA.SEQ.CURRVAL
        if let (Some(seq), Some(col)) = (&c.table, &c.column) {
            let upper = crate::util::string_utils::to_upper_english(col);
            if self.db.mode.nextval_and_currval_pseudo_columns
                && !c.quoted
                && (upper == "NEXTVAL" || upper == "CURRVAL")
            {
                let current_schema = self.session.map(|s| s.current_schema.clone()).unwrap_or_default();
                let schema = c.schema.clone().unwrap_or(current_schema);
                if let Some(id) = self.db.find_sequence(&schema, seq) {
                    return Ok(Ex::SeqValue { id, current: upper == "CURRVAL" });
                }
            }
        }
        // ExpressionColumn.optimize: a constant of the schema the qualifier names (or of the current schema)
        if let (None, Some(name)) = (&c.schema, &c.column) {
            let schema = match &c.table {
                Some(t) => t.clone(),
                None => self.session.map(|s| s.current_schema.clone()).unwrap_or_else(|| "PUBLIC".into()),
            };
            if let Some(id) = self.db.schemas.get(&schema).and_then(|sc| sc.constants.get(name)) {
                return Ok(Ex::Const(self.db.constants[id].value.clone()));
            }
        }
        // ExpressionColumn.optimizeOther: SYSDATE, SYSTIMESTAMP and TODAY without parentheses
        if let (None, None, Some(name), false) = (&c.schema, &c.table, &c.column, c.quoted) {
            let upper = crate::util::string_utils::to_upper_english(name);
            if matches!(upper.as_str(), "SYSDATE" | "SYSTIMESTAMP" | "TODAY")
                && super::parser::Parser::mode_function_in(self.db.mode.mode_enum, &upper)
            {
                if let Expression::CurrentDateTime { function, scale } =
                    super::parser::Parser::compat_date_time(&upper, -1)
                {
                    return Ok(Ex::Now { function, scale });
                }
            }
        }
        Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[&column_trace_name(c)]))
    }

    /// A column of an enclosing query, innermost level first.
    fn resolve_outer(&self, c: &ExpressionColumn) -> R<Option<Ex>> {
        let Some(name) = &c.column else { return Ok(None) };
        OUTER.with(|o| {
            let mut levels = o.borrow_mut();
            let n = levels.len();
            for k in (0..n).rev() {
                let mut found: Option<(usize, usize, TypeInfo)> = None;
                for (i, f) in levels[k].filters.iter().enumerate() {
                    if c.table.as_ref().is_some_and(|t| !names_equal(t, &f.alias))
                        || c.schema.as_ref().is_some_and(|sc| c.table.is_some() && !names_equal(sc, &f.schema))
                    {
                        continue;
                    }
                    let hit = match (&f.derived, f.table_id) {
                        (Some(d), _) => d
                            .columns
                            .iter()
                            .position(|x| names_equal(&x.label, name))
                            .map(|ci| (ci, d.columns[ci].type_info.clone())),
                        (None, Some(t)) => match &f.derived_names {
                            Some(names) => names.iter().position(|n| names_equal(n, name)),
                            None => self.db.table(t).column_index(name),
                        }
                        .map(|ci| (ci, self.db.column_type(t, ci))),
                        (None, None) => None,
                    };
                    if let Some((ci, ti)) = hit {
                        if found.is_some() {
                            return Err(DbException::get(message::AMBIGUOUS_COLUMN_NAME_1, &[name]));
                        }
                        found = Some((i, ci, ti));
                    }
                }
                if let Some((filter, column, type_info)) = found {
                    for l in levels[k..].iter_mut() {
                        l.inner_correlated = true;
                    }
                    return Ok(Some(Ex::Outer { depth: n - k, filter, column, type_info, qual: Qual::of(c) }));
                }
            }
            Ok(None)
        })
    }

    fn resolve_opt(&mut self, e: &Option<Box<Expression>>) -> R<Option<Box<Ex>>> {
        Ok(match e {
            Some(x) => Some(Box::new(self.resolve(x)?)),
            None => None,
        })
    }

    /// `Window.mapColumns` and `Window.optimize` of a merged window specification (constant PARTITION BY and
    /// ORDER BY expressions are dropped, bounds that are not constant become variable), then
    /// `DataAnalysisOperation.checkOrderBy` for parameterized bounds; `sql` is the operation's trace SQL.
    fn resolve_window(&mut self, w: &WindowSpec<Expression>, sql: &str) -> R<WindowSpec<Ex>> {
        let mut partition_by = Vec::new();
        for x in w.partition_by.iter().flatten() {
            let r = self.resolve(x)?;
            if !is_const(&r) {
                partition_by.push(r);
            }
        }
        let mut order_by = Vec::new();
        for (x, t) in w.order_by.iter().flatten() {
            let r = self.resolve(x)?;
            if !is_const(&r) {
                order_by.push((r, *t));
            }
        }
        let mut bound = |b: &Bound<Expression>| -> R<Bound<Ex>> {
            let value = match &b.value {
                Some(v) => Some(self.resolve(v)?),
                None => None,
            };
            let variable = value.as_ref().is_some_and(|v| !is_const(v));
            let mut r = Bound::new(b.kind, value);
            r.variable = variable;
            Ok(r)
        };
        let frame = match &w.frame {
            Some(f) => {
                let starting = bound(&f.starting)?;
                let following = match &f.following {
                    Some(x) => Some(bound(x)?),
                    None => None,
                };
                Some(Frame { units: f.units, starting, following, exclusion: f.exclusion })
            }
            None => None,
        };
        if let Some(f) = &frame {
            let at = sql.encode_utf16().count().saturating_sub(1);
            for b in std::iter::once(&f.starting).chain(f.following.iter()) {
                if !b.is_parameterized() {
                    continue;
                }
                match f.units {
                    FrameUnits::Range if order_by.len() != 1 => {
                        return Err(crate::message::syntax_error_expected(
                            sql,
                            at,
                            "exactly one sort key is required for RANGE units",
                        ));
                    }
                    FrameUnits::Groups if order_by.is_empty() => {
                        return Err(crate::message::syntax_error_expected(
                            sql,
                            at,
                            "a sort key is required for GROUPS units",
                        ));
                    }
                    _ => {}
                }
            }
        }
        Ok(WindowSpec {
            parent: None,
            partition_by: if partition_by.is_empty() { None } else { Some(partition_by) },
            order_by: if order_by.is_empty() { None } else { Some(order_by) },
            frame,
        })
    }

    /// `MathFunction.optimize` of ROUND / TRUNC / FLOOR / CEIL (`optimizeRoundWithScale`, `optimizeRound`).
    fn resolve_round(&mut self, mode: u8, mut args: Vec<Ex>) -> R<Ex> {
        let name = ["ROUND", "TRUNC", "FLOOR", "CEIL"][mode as usize];
        let left = self.type_of(&args[0]);
        if mode == 1 && matches!(left.value_type, vt::VARCHAR | vt::TIMESTAMP | vt::TIMESTAMP_TZ | vt::DATE) {
            // MathFunction.optimize, TRUNC of a date-time value: the day it starts
            if args.len() > 1 {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &["TRUNC", "1"]));
            }
            let a = args.swap_remove(0);
            let timestamp = TypeInfo::get(vt::TIMESTAMP, -1, 0, None);
            if left.value_type == vt::DATE {
                return Ok(Ex::Cast(Box::new(a), timestamp));
            }
            let a =
                if left.value_type == vt::VARCHAR { self.optimize_node(Ex::Cast(Box::new(a), timestamp))? } else { a };
            let t = self.type_of(&a);
            date_time_fn::result_type(date_time_fn::DtFunction::DateTrunc, date_time_fn::DAY, &t, None, "")?;
            return Ok(Ex::Func(
                FunctionKind::DateTime(date_time_fn::DtFunction::DateTrunc, date_time_fn::DAY),
                vec![a],
            ));
        }
        let (mut scale, known, is_null) = match args.get(1) {
            None => (0, true, false),
            Some(r) if is_const(r) => {
                let v = fold(r)?;
                if v.is_null() {
                    (-1, true, true)
                } else {
                    match ops::convert_to(&v, &TypeInfo::INTEGER, Conversion::Convert, None)? {
                        Value::Integer(i) => (i, true, false),
                        _ => (0, true, false),
                    }
                }
            }
            Some(_) => (-1, false, false),
        };
        // possibleRoundUp: ROUND, FLOOR and CEIL may need one more digit
        let round_up = mode != 1;
        let t = match left.value_type {
            vt::NULL => TypeInfo::get(vt::NUMERIC, crate::value::type_info::MAX_NUMERIC_PRECISION, 0, None),
            vt::TINYINT | vt::SMALLINT | vt::INTEGER | vt::BIGINT => {
                if known && scale >= 0 {
                    return Ok(args.swap_remove(0));
                }
                left.clone()
            }
            vt::REAL | vt::DOUBLE | vt::DECFLOAT => left.clone(),
            vt::NUMERIC => {
                let original = left.scale;
                let precision;
                if known {
                    if original <= scale {
                        return Ok(args.swap_remove(0));
                    }
                    scale = scale.clamp(0, 100_000);
                    precision = left.get_precision() - original as i64 + scale as i64 + round_up as i64;
                } else {
                    precision = left.get_precision() + round_up as i64;
                    scale = original;
                }
                TypeInfo::get(vt::NUMERIC, precision, scale, None)
            }
            vt::UNKNOWN => return Err(DbException::get(message::UNKNOWN_DATA_TYPE_1, &["?"])),
            _ => {
                return Err(DbException::get(message::INVALID_VALUE_2, &[&left.sql(), &format!("{name} argument")]));
            }
        };
        if is_null {
            return Ok(Ex::Typed(Value::Null, t));
        }
        let kind = FunctionKind::Round { mode, value_type: t.value_type, precision: t.precision, scale: t.scale };
        Ok(Ex::Func(kind, args))
    }

    /// Resolves and optimizes an expression (`optimize(session)`: operations on constants are folded).
    pub fn resolve(&mut self, e: &Expression) -> R<Ex> {
        let ex = self.resolve_node(e)?;
        self.optimize_node(ex)
    }

    /// The trace SQL of a resolved expression (`getTraceSQL()`).
    fn trace_sql(&self, e: &Ex) -> String {
        let sql = crate::command::plan::Sql::new(self.db);
        let aggregates = self.aggregates.as_deref().map(|v| v.as_slice()).unwrap_or(&[]);
        // the enclosing queries' levels too, for a column of one of them (`Ex::Outer`)
        OUTER.with(|o| {
            let outer = o.borrow();
            let mut lv: Vec<crate::command::plan::Level> =
                outer.iter().map(|l| crate::command::plan::Level { filters: &l.filters, aggregates: &[] }).collect();
            lv.push(crate::command::plan::Level { filters: self.filters, aggregates });
            sql.ex(&lv, e, ops::sql_flags::TRACE)
        })
    }

    /// `optimize(session)` of a function of `expression::builtin` whose arguments are optimized.
    fn resolve_builtin(&mut self, b: Builtin, mut args: Vec<Ex>) -> R<Ex> {
        if b == Builtin::BitNot && args.len() == 1 {
            // BitFunction.optimizeNot
            if let Ex::Call(inner, _, _) = &args[0] {
                if *inner == Builtin::BitNot {
                    let Ex::Call(_, mut a, _) = args.swap_remove(0) else { unreachable!() };
                    return Ok(a.swap_remove(0));
                }
                if let Some(n) = builtin::not_of(*inner) {
                    let Ex::Call(_, a, _) = args.swap_remove(0) else { unreachable!() };
                    return self.resolve_builtin(n, a);
                }
            }
            // BITNOT of a bitwise aggregate is the complementary aggregate
            if let Ex::Agg { slot } = &args[0] {
                if let Some(a) = self.aggregates.as_deref_mut().and_then(|v| v.get_mut(*slot)) {
                    let k = match a.kind {
                        AggregateType::BitAnd => Some(AggregateType::BitNand),
                        AggregateType::BitOr => Some(AggregateType::BitNor),
                        AggregateType::BitXor => Some(AggregateType::BitXnor),
                        AggregateType::BitNand => Some(AggregateType::BitAnd),
                        AggregateType::BitNor => Some(AggregateType::BitOr),
                        AggregateType::BitXnor => Some(AggregateType::BitXor),
                        _ => None,
                    };
                    if let (Some(k), true) = (k, a.window.as_ref().is_none_or(|w| w.function.is_none())) {
                        a.kind = k;
                        return Ok(args.swap_remove(0));
                    }
                }
            }
        }
        let infos: Vec<builtin::Arg> = args
            .iter()
            .map(|a| builtin::Arg {
                type_info: self.type_of(a),
                sql: self.trace_sql(a),
                constant: match a {
                    Ex::Const(v) | Ex::Typed(v, _) => Some(v),
                    _ => None,
                },
            })
            .collect();
        let t = builtin::result_type(b, &infos)?;
        // TimeZoneOperation.isEverything(DETERMINISTIC): a TIME / TIMESTAMP operand reads the session's zone
        let b = if b == Builtin::AtTimeZone && matches!(infos[0].type_info.value_type, vt::TIME | vt::TIMESTAMP) {
            Builtin::AtTimeZoneLocalInput
        } else {
            b
        };
        Ok(Ex::Call(b, args, t))
    }

    /// `BinaryOperation.optimizeDateTime` for the cases that are not interval operations: a date-time value plus or
    /// minus a number of days (Oracle date arithmetic, as `DATEADD`), and a date-time value plus a TIME
    /// (`CompatibilityDatePlusTimeOperation`).
    #[allow(clippy::too_many_arguments)]
    fn date_time_operation(
        &mut self,
        op: BinaryOp,
        left: &Expression,
        right: &Expression,
        l: &Ex,
        r: &Ex,
        lt: i32,
        rt: i32,
    ) -> R<Option<Ex>> {
        use crate::expression::date_time_fn::{DAY, DtFunction, SECOND};
        let is_dt = |t: i32| (vt::DATE..=vt::TIMESTAMP_TZ).contains(&t);
        if !is_dt(lt) && !is_dt(rt) {
            return Ok(None);
        }
        let date_add = |field: i32, count: Expression, date: &Expression| Expression::Function {
            kind: FunctionKind::DateTime(DtFunction::DateAdd, field),
            args: vec![count, date.clone()],
        };
        let seconds = |factor: i32, n: &Expression| Expression::BinaryOperation {
            op: BinaryOp::Multiply,
            left: Box::new(Expression::Value(Value::Integer(factor))),
            right: Box::new(n.clone()),
        };
        let e = match op {
            BinaryOp::Plus => {
                if is_dt(lt) && is_dt(rt) {
                    // the larger type first
                    let (a, b) = if lt > rt { (l, r) } else { (r, l) };
                    let infos: Vec<builtin::Arg> = [a, b]
                        .iter()
                        .map(|x| builtin::Arg { type_info: self.type_of(x), sql: self.trace_sql(x), constant: None })
                        .collect();
                    let t = builtin::result_type(Builtin::DatePlusTime, &infos)?;
                    let call = Ex::Call(Builtin::DatePlusTime, vec![a.clone(), b.clone()], t.clone());
                    if is_const(a) && is_const(b) {
                        return Ok(Some(Ex::Typed(fold(&call)?, t)));
                    }
                    return Ok(Some(call));
                }
                let (n, nt, date) = if is_dt(lt) { (right, rt, left) } else { (left, lt, right) };
                match nt {
                    vt::INTEGER => date_add(DAY, n.clone(), date),
                    vt::NUMERIC | vt::REAL | vt::DOUBLE | vt::DECFLOAT => date_add(SECOND, seconds(86_400, n), date),
                    _ => return Ok(None),
                }
            }
            // MULTIPLY / DIVIDE: a TIME scaled by a number
            BinaryOp::Multiply | BinaryOp::Divide if lt == vt::TIME || (op == BinaryOp::Multiply && rt == vt::TIME) => {
                let (a, b) = if lt == vt::TIME { (l, r) } else { (r, l) };
                let b_ = Builtin::TimeMultiply { divide: op == BinaryOp::Divide };
                let call = Ex::Call(b_, vec![a.clone(), b.clone()], TypeInfo::TIME);
                if is_const(a) && is_const(b) {
                    return Ok(Some(Ex::Typed(fold(&call)?, TypeInfo::TIME)));
                }
                return Ok(Some(call));
            }
            BinaryOp::Minus if matches!(lt, vt::DATE | vt::TIMESTAMP | vt::TIMESTAMP_TZ) => match rt {
                vt::INTEGER => date_add(DAY, Expression::Negate(Box::new(right.clone())), left),
                vt::NUMERIC | vt::REAL | vt::DOUBLE | vt::DECFLOAT => date_add(SECOND, seconds(-86_400, right), left),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        Ok(Some(self.resolve(&e)?))
    }

    /// `SimpleCase.combineTypes` over the results (VARCHAR when none has a type).
    fn case_type<'b>(&self, results: impl Iterator<Item = &'b Ex>) -> TypeInfo {
        let mut t = TypeInfo::UNKNOWN;
        for r in results {
            if matches!(r, Ex::Const(Value::Null) | Ex::Typed(Value::Null, _)) {
                continue;
            }
            let rt = self.type_of(r);
            if rt.value_type != vt::UNKNOWN && rt.value_type != vt::NULL {
                t = TypeInfo::higher(&t, &rt).unwrap_or(rt);
            }
        }
        if t.value_type == vt::UNKNOWN { TypeInfo::VARCHAR } else { t }
    }

    fn resolve_node(&mut self, e: &Expression) -> R<Ex> {
        Ok(match e {
            Expression::Value(v) => Ex::Const(v.clone()),
            Expression::TypedValue(v, t) => Ex::Typed(v.clone(), t.clone()),
            Expression::Default => Ex::Default,
            Expression::OnDuplicateValues(name) => {
                // Parser.readTableColumn over the insert's table
                let Some(table_id) = self.filters.first().and_then(|f| f.table_id) else {
                    return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[name]));
                };
                let table = self.db.table(table_id);
                let Some(column) = table.column_index(name) else {
                    return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[name]));
                };
                Ex::OnDuplicate {
                    column,
                    name: table.columns[column].name.clone(),
                    ty: table.columns[column].type_info.clone(),
                }
            }
            Expression::Parameter(i) => match SQL_PARAM_VALUES.with(|p| p.borrow().as_ref().map(|v| v[*i].clone())) {
                Some(v) => Ex::Const(v),
                None => Ex::Param(*i),
            },
            Expression::Column(c) => self.resolve_column(c)?,
            // Wildcard.optimize
            Expression::Wildcard { table, .. } => {
                return Err(DbException::get_opt(message::SYNTAX_ERROR_1, &[table.as_deref()]));
            }
            Expression::Alias { expr, .. } => self.resolve(expr)?,
            Expression::Negate(x) => Ex::Neg(Box::new(self.resolve(x)?)),
            Expression::BinaryOperation { op, left, right } => {
                let (l, r) = (self.resolve(left)?, self.resolve(right)?);
                let (lt, rt) = (self.type_of(&l).value_type, self.type_of(&r).value_type);
                if let Some(e) = self.date_time_operation(*op, left, right, &l, &r, lt, rt)? {
                    return Ok(e);
                }
                match interval_op::choose(*op, lt, rt)? {
                    Some((o, true)) => Ex::IntervalOp(o, Box::new(r), Box::new(l), None),
                    Some((o, false)) => Ex::IntervalOp(o, Box::new(l), Box::new(r), None),
                    // BinaryOperation.optimize: `+` concatenates where the mode allows it (Mode.allowPlusForStringConcat)
                    None if *op == BinaryOp::Plus
                        && self.db.mode.allow_plus_for_string_concat
                        && ((lt == vt::NULL && rt == vt::NULL)
                            || (lt == vt::UNKNOWN && rt == vt::UNKNOWN)
                            || matches!(
                                ops::higher_order(lt, rt),
                                vt::CHAR | vt::VARCHAR | vt::CLOB | vt::VARCHAR_IGNORECASE
                            )) =>
                    {
                        Ex::Concat(vec![l, r])
                    }
                    None => {
                        let t = binary_operation_type(*op, &self.type_of(&l), &self.type_of(&r));
                        if matches!(t.value_type, vt::NUMERIC | vt::DOUBLE | vt::REAL | vt::DECFLOAT) {
                            Ex::NumOp(*op, Box::new(l), Box::new(r), t)
                        } else {
                            Ex::Bin(*op, Box::new(l), Box::new(r))
                        }
                    }
                }
            }
            Expression::Rownum => Ex::Rownum,
            Expression::Variable(name) => {
                // Variable's constructor reads the value: its type is the current value's
                let t = self.session.and_then(|s| s.variables.get(name)).map_or(TypeInfo::NULL, ops::type_of);
                Ex::Variable(name.clone(), t)
            }
            Expression::SetFunction(l, r) => {
                // SetFunction.optimize
                let (l, r) = (self.resolve(l)?, self.resolve(r)?);
                let Ex::Variable(name, _) = l else {
                    return Err(DbException::get(message::CAN_ONLY_ASSIGN_TO_VARIABLE_1, &[&self.trace_sql(&l)]));
                };
                let t = self.type_of(&r);
                Ex::SetVariable(name, Box::new(r), t)
            }
            Expression::DomainValue => match DOMAIN_TYPE.with(|d| d.borrow().clone()) {
                Some(t) => Ex::DomainValue(t),
                None => return Err(DbException::internal("VALUE outside a domain constraint")),
            },
            Expression::ForcedMinus { left, right, forced } => {
                let (l, r) = (self.resolve(left)?, self.resolve(right)?);
                let (lt, rt) = (self.type_of(&l).value_type, self.type_of(&r).value_type);
                match interval_op::choose(BinaryOp::Minus, lt, rt)? {
                    Some((o @ IntervalOpType::DatetimeMinusDatetime, _)) => {
                        Ex::IntervalOp(o, Box::new(l), Box::new(r), Some(forced.clone()))
                    }
                    _ => {
                        // BinaryOperation.getUnexpectedForcedTypeException
                        let sql = crate::command::plan::Sql::new(self.db);
                        let lv = [crate::command::plan::Level { filters: self.filters, aggregates: &[] }];
                        let e = Ex::Bin(BinaryOp::Minus, Box::new(l), Box::new(r));
                        let mut b = sql.ex(&lv, &e, ops::sql_flags::TRACE);
                        let index = b.len();
                        b.push(' ');
                        b.push_str(&interval_op::forced_type_sql(forced));
                        return Err(crate::message::syntax_error_expected(&b, index, ""));
                    }
                }
            }
            Expression::Concatenation(list) => Ex::Concat(list.iter().map(|x| self.resolve(x)).collect::<R<_>>()?),
            Expression::Comparison { compare_type, left, right, when_operand } => {
                let (l, r) = (self.resolve(left)?, self.resolve(right)?);
                if !*when_operand {
                    // Comparison.optimize: a parameter compared with a column (swapped to the right) takes its type
                    self.bind_compared_parameter(&l, &r);
                }
                // Comparison.optimize
                let (lt, rt) = (self.type_of(&l), self.type_of(&r));
                let numeric_with_boolean = self.db.mode.numeric_with_boolean_comparison
                    && matches!(
                        compare_type,
                        CompareType::Equal
                            | CompareType::NotEqual
                            | CompareType::EqualNullSafe
                            | CompareType::NotEqualNullSafe
                    )
                    && ((lt.value_type == vt::BOOLEAN && ops::is_numeric_type(rt.value_type))
                        || (ops::is_numeric_type(lt.value_type) && rt.value_type == vt::BOOLEAN));
                if !numeric_with_boolean {
                    ops::check_comparable(&lt, &rt)?;
                }
                Ex::Cmp(*compare_type, Box::new(l), Box::new(r))
            }
            Expression::AndOr { and, operands } => {
                let ops = operands.iter().map(|x| self.resolve(x)).collect::<R<Vec<_>>>()?;
                let shape = AndOr { n: ops.len() > 2, added: Vec::new() };
                if *and { Ex::And(ops, shape) } else { Ex::Or(ops, shape) }
            }
            // ConditionNot.optimize: NOT NOT x is x as a boolean (getNotIfPossible of the inner, unoptimized NOT)
            Expression::Not(x) if matches!(&**x, Expression::Not(_)) => {
                let Expression::Not(y) = &**x else { unreachable!() };
                let e = self.resolve(y)?;
                self.cast_to_boolean(e)
            }
            Expression::Not(x) => Ex::Not(Box::new(self.resolve(x)?)),
            Expression::IsNull { expr, not, .. } => Ex::IsNull(Box::new(self.resolve(expr)?), *not),
            Expression::BooleanTest { expr, not, value, .. } => {
                Ex::BoolTest(Box::new(self.resolve(expr)?), *not, *value)
            }
            Expression::Like { left, right, escape, not, like_type, .. } => Ex::Like {
                left: Box::new(self.resolve(left)?),
                right: Box::new(self.resolve(right)?),
                escape: self.resolve_opt(escape)?,
                not: *not,
                kind: *like_type,
            },
            Expression::Between { expr, not, symmetric, low, high, .. } => {
                let (expr, low, high) = (self.resolve(expr)?, self.resolve(low)?, self.resolve(high)?);
                // BetweenPredicate.optimize
                let lt = self.type_of(&expr);
                ops::check_comparable(&lt, &self.type_of(&low))?;
                ops::check_comparable(&lt, &self.type_of(&high))?;
                Ex::Between {
                    expr: Box::new(expr),
                    not: *not,
                    symmetric: *symmetric,
                    low: Box::new(low),
                    high: Box::new(high),
                }
            }
            Expression::In { left, not, values, .. } if values.len() == 1 => {
                // ConditionIn.optimize2: one value is a comparison
                let t = if *not { CompareType::NotEqual } else { CompareType::Equal };
                let (l, r) = (self.resolve(left)?, self.resolve(&values[0])?);
                ops::check_comparable(&self.type_of(&l), &self.type_of(&r))?;
                // ConditionIn.optimize binds before optimize2 makes it a comparison
                if matches!(l, Ex::Col { .. }) {
                    self.bind_compared_parameter(&l, &r);
                }
                Ex::Cmp(t, Box::new(l), Box::new(r))
            }
            Expression::List { items, array: false } => {
                // ExpressionList.optimize -> getType: ExtTypeInfoRow allows Constants.MAX_COLUMNS fields
                if items.len() > 16384 {
                    return Err(DbException::get(message::TOO_MANY_COLUMNS_1, &["16384"]));
                }
                Ex::Row(items.iter().map(|x| self.resolve(x)).collect::<R<_>>()?)
            }
            Expression::List { items, array: true } => {
                let items: Vec<Ex> = items.iter().map(|x| self.resolve(x)).collect::<R<_>>()?;
                let types: Vec<TypeInfo> = items.iter().map(|x| self.type_of(x)).collect();
                let component = TypeInfo::higher_of(&types)?;
                let t = TypeInfo::get(vt::ARRAY, items.len() as i64, 0, Some(ExtTypeInfo::Array(Box::new(component))));
                Ex::Array(items, t)
            }
            Expression::ArrayQuery(query) => {
                let Some(session) = self.session else { return Err(DbException::unsupported("subqueries here")) };
                let (q, correlated) = prepare_subquery(self.db, session, self.filters, query)?;
                if q.visible != 1 {
                    return Err(DbException::get(message::SUBQUERY_IS_NOT_SINGLE_COLUMN, &[]));
                }
                let component = q.columns[0].type_info.clone();
                let type_info = TypeInfo::get(vt::ARRAY, -1, -1, Some(ExtTypeInfo::Array(Box::new(component))));
                Ex::ArrayQuery { query: Box::new(q), correlated, type_info }
            }
            // FieldReference.optimize
            Expression::Field(a, name) => {
                let a = self.resolve(a)?;
                let t = self.type_of(&a);
                let field = match (&t.value_type, &t.ext) {
                    (&vt::JSON, _) => Ex::Field(Box::new(a), None, name.clone(), TypeInfo::get(vt::JSON, -1, -1, None)),
                    (&vt::ROW, Some(ExtTypeInfo::Row(fields))) => match fields.iter().position(|(n, _)| n == name) {
                        Some(o) => Ex::Field(Box::new(a), Some(o), name.clone(), fields[o].1.clone()),
                        None => return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[name])),
                    },
                    // Store.getInvalidExpressionTypeException
                    (&vt::UNKNOWN, _) => {
                        let sql = crate::command::plan::Sql::new(self.db);
                        let lv = [crate::command::plan::Level { filters: self.filters, aggregates: &[] }];
                        return Err(DbException::get(
                            message::UNKNOWN_DATA_TYPE_1,
                            &[&sql.ex(&lv, &a, crate::value::ops::sql_flags::TRACE)],
                        ));
                    }
                    _ => return Err(DbException::get(message::INVALID_VALUE_2, &[&t.sql(), "JSON | ROW"])),
                };
                if is_const(&field) {
                    let v = fold(&field)?;
                    let t = self.type_of(&field);
                    return Ok(Ex::Typed(v, t));
                }
                field
            }
            Expression::ArrayElement(a, i) => {
                let (a, i) = (self.resolve(a)?, self.resolve(i)?);
                let t = self.type_of(&a);
                match t.value_type {
                    vt::NULL => Ex::Const(Value::Null),
                    vt::ARRAY => {
                        let c = t.component();
                        Ex::ArrayElement(Box::new(a), Box::new(i), c)
                    }
                    vt::JSON => Ex::ArrayElement(Box::new(a), Box::new(i), TypeInfo::get(vt::JSON, -1, -1, None)),
                    _ if matches!(a, Ex::Row(_)) => {
                        let sql = crate::command::plan::Sql::new(self.db);
                        let lv = [crate::command::plan::Level { filters: self.filters, aggregates: &[] }];
                        let trace = format!(
                            "ROW({})",
                            match &a {
                                Ex::Row(items) =>
                                    items.iter().map(|x| self.type_of(x).sql()).collect::<Vec<_>>().join(", "),
                                _ => sql.ex(&lv, &a, ops::sql_flags::TRACE),
                            }
                        );
                        return Err(DbException::get(message::INVALID_VALUE_2, &[&trace, "Array"]));
                    }
                    vt::UNKNOWN => {
                        let sql = crate::command::plan::Sql::new(self.db);
                        let lv = [crate::command::plan::Level { filters: self.filters, aggregates: &[] }];
                        return Err(DbException::get(
                            message::UNKNOWN_DATA_TYPE_1,
                            &[&sql.ex(&lv, &a, ops::sql_flags::TRACE)],
                        ));
                    }
                    _ => return Err(DbException::get(message::INVALID_VALUE_2, &[&t.sql(), "Array"])),
                }
            }
            Expression::InQuery { left, not, query, all, compare_type, .. } => {
                let Some(session) = self.session else { return Err(DbException::unsupported("subqueries here")) };
                let (mut q, correlated) = prepare_subquery(self.db, session, self.filters, query)?;
                let l = self.resolve(left)?;
                // ConditionInQuery.optimize: TypeInfo.checkComparable(left type, query.getRowDataType())
                let row_type = if q.visible == 1 {
                    q.columns[0].type_info.clone()
                } else {
                    TypeInfo::get(
                        vt::ROW,
                        -1,
                        -1,
                        Some(ExtTypeInfo::Row(
                            q.columns[..q.visible]
                                .iter()
                                .enumerate()
                                .map(|(i, c)| (format!("C{}", i + 1), c.type_info.clone()))
                                .collect(),
                        )),
                    )
                };
                let lt = self.type_of(&l);
                let lt = match (&l, lt.value_type) {
                    (Ex::Row(items), vt::ROW) if items.len() == 1 && q.visible == 1 => self.type_of(&items[0]),
                    _ => lt,
                };
                ops::check_comparable(&lt, &row_type)?;
                // ConditionInQuery: query.setDistinctIfPossible()
                if !q.distinct && q.offset.is_none() && q.fetch.is_none() && q.sort.iter().all(|t| t.column < q.visible)
                {
                    q.distinct = true;
                }
                Ex::InQuery {
                    left: Box::new(l),
                    not: *not,
                    query: Box::new(q),
                    correlated,
                    all: *all,
                    compare: *compare_type,
                }
            }
            Expression::Subquery(query) => {
                let Some(session) = self.session else { return Err(DbException::unsupported("subqueries here")) };
                let (q, correlated) = prepare_subquery(self.db, session, self.filters, query)?;
                if q.visible > 16384 {
                    return Err(DbException::get(message::TOO_MANY_COLUMNS_1, &["16384"]));
                }
                // Subquery.optimize: a constant query is its value; a single row without FROM is its expression
                // (several columns: an ExpressionList)
                if q.plan.no_from
                    && !q.plan.wrapper
                    && q.condition.is_none()
                    && !q.group_query
                    && q.offset.is_none()
                    && q.fetch.is_none()
                    && q.qualify.is_none()
                    && q.aggregates.iter().all(|a| a.window.is_none())
                {
                    let e = if q.visible == 1 {
                        q.expressions[0].clone()
                    } else {
                        Ex::Row(q.expressions[..q.visible].to_vec())
                    };
                    // Select.isConstantQuery: no DISTINCT ON, no ORDER BY, constant columns
                    if is_const(&e) && q.sort.is_empty() && !q.distinct && q.plan.distinct_on.is_none() {
                        return Ok(Ex::Const(fold(&e)?));
                    }
                    // Select.getIfSingleRow
                    if let Some(x) = decrement_level(&e) {
                        return Ok(x);
                    }
                } else if q.plan.wrapper
                    && q.condition.is_none()
                    && q.sort.is_empty()
                    && !q.plan.with_ties
                    && !q.plan.fetch_percent
                {
                    if let Some(DerivedSource::Values(rows)) = q.filters[0].derived.as_deref().map(|d| &d.source) {
                        // TableValueConstructor.isConstantQuery / getIfSingleRow
                        let one = |r: &Vec<Ex>| -> Ex {
                            if q.visible == 1 { r[0].clone() } else { Ex::Row(r[..q.visible].to_vec()) }
                        };
                        if rows.iter().all(|r| r[..q.visible].iter().all(is_const))
                            && q.offset.as_ref().is_none_or(is_const)
                            && q.fetch.as_ref().is_none_or(is_const)
                        {
                            let off = match &q.offset {
                                Some(e) => ops::get_long(&fold(e)?).unwrap_or(0).max(0) as usize,
                                None => 0,
                            };
                            let fetch = match &q.fetch {
                                Some(e) => Some(ops::get_long(&fold(e)?).unwrap_or(0).max(0) as usize),
                                None => None,
                            };
                            let left = rows.len().saturating_sub(off).min(fetch.unwrap_or(usize::MAX));
                            if left == 0 {
                                return Ok(Ex::Typed(Value::Null, self.type_of(&one(&rows[0]))));
                            }
                            if left == 1 {
                                return Ok(Ex::Const(fold(&one(&rows[off]))?));
                            }
                        } else if rows.len() == 1 && q.offset.is_none() && q.fetch.is_none() {
                            if let Some(x) = decrement_level(&one(&rows[0])) {
                                return Ok(x);
                            }
                        }
                    }
                }
                Ex::Subquery { query: Box::new(q), correlated }
            }
            Expression::Unique(query, nulls) => {
                let Some(session) = self.session else { return Err(DbException::unsupported("subqueries here")) };
                let (q, correlated) = prepare_subquery(self.db, session, self.filters, query)?;
                // UniquePredicate.optimize: a DISTINCT query has no duplicates
                if q.distinct {
                    return Ok(Ex::Const(Value::Boolean(true)));
                }
                Ex::Unique { query: Box::new(q), correlated, nulls: *nulls }
            }
            Expression::Exists(query) => {
                let Some(session) = self.session else { return Err(DbException::unsupported("subqueries here")) };
                let (q, correlated) = prepare_subquery(self.db, session, self.filters, query)?;
                Ex::Exists { query: Box::new(q), correlated }
            }
            Expression::TypePredicate { expr, not, when_operand, types } => {
                // TypePredicate.optimize: a constant one is its value
                let x = self.resolve(expr)?;
                let e = Ex::TypePred(Box::new(x), *not, types.clone());
                if !*when_operand && children(&e).iter().all(|x| is_const(x)) {
                    // ValueExpression.getBoolean(Value): a NULL answer is the typed UNKNOWN
                    let v = fold(&e)?;
                    return Ok(if v.is_null() { Ex::Typed(v, TypeInfo::BOOLEAN) } else { Ex::Const(v) });
                }
                e
            }
            Expression::InArray { left, right, all, compare_type, when_operand } => {
                // ConditionInArray.optimize: a constant one is its value
                let right = self.resolve(right)?;
                let left = self.resolve(left)?;
                let e = Ex::InArray {
                    left: Box::new(left),
                    right: Box::new(right),
                    all: *all,
                    compare_type: *compare_type,
                };
                if !*when_operand && children(&e).iter().all(|x| is_const(x)) {
                    return Ok(Ex::Const(fold(&e)?));
                }
                e
            }
            Expression::In { left, not, values, .. } => {
                let left = self.resolve(left)?;
                let values = values.iter().map(|x| self.resolve(x)).collect::<R<Vec<_>>>()?;
                // ConditionIn.optimize
                let lt = self.type_of(&left);
                for v in &values {
                    ops::check_comparable(&lt, &self.type_of(v))?;
                    if matches!(left, Ex::Col { .. }) {
                        self.bind_compared_parameter(&left, v);
                    }
                }
                Ex::InList { left: Box::new(left), not: *not, values }
            }
            Expression::WindowFunction { kind, args, from_last, ignore_nulls, over } => {
                // DataAnalysisOperation.mapColumns: a window operation only at the initial level
                if MAP_STATE.with(|c| c.get()) != 0 {
                    return Err(DbException::get(
                        message::INVALID_USE_OF_AGGREGATE_FUNCTION_1,
                        &[&crate::expression::sql::unenclosed(e)],
                    ));
                }
                let _state = MapState::enter(2);
                if self.aggregates.is_none() {
                    return Err(DbException::unsupported("window functions here"));
                }
                let args = args.iter().map(|x| self.resolve(x)).collect::<R<Vec<_>>>()?;
                let merged = merge_window(over, 0)?;
                // WindowFunction.optimize
                let sql = crate::expression::sql::unenclosed(e);
                let at = sql.encode_utf16().count().saturating_sub(1);
                if merged.frame.is_some()
                    && !matches!(
                        kind,
                        WindowFunctionType::FirstValue | WindowFunctionType::LastValue | WindowFunctionType::NthValue
                    )
                {
                    return Err(crate::message::syntax_error(&sql, at));
                }
                if merged.order_by.is_none() {
                    if kind.requires_window_ordering() {
                        return Err(crate::message::syntax_error_expected(&sql, at, "ORDER BY"));
                    }
                } else if *kind == WindowFunctionType::RatioToReport {
                    return Err(crate::message::syntax_error(&sql, at));
                }
                let spec = self.resolve_window(&merged, &sql)?;
                if spec.order_by.is_none() {
                    match kind {
                        WindowFunctionType::Rank | WindowFunctionType::DenseRank => {
                            return Ok(Ex::Const(Value::Bigint(1)));
                        }
                        WindowFunctionType::PercentRank => return Ok(Ex::Const(Value::Double(0.0))),
                        WindowFunctionType::CumeDist => return Ok(Ex::Const(Value::Double(1.0))),
                        _ => {}
                    }
                }
                let type_info = match kind {
                    WindowFunctionType::RowNumber
                    | WindowFunctionType::Rank
                    | WindowFunctionType::DenseRank
                    | WindowFunctionType::Ntile => TypeInfo::BIGINT,
                    WindowFunctionType::PercentRank
                    | WindowFunctionType::CumeDist
                    | WindowFunctionType::RatioToReport => TypeInfo::DOUBLE,
                    _ => self.type_of(&args[0]),
                };
                let Some(aggs) = self.aggregates.as_deref_mut() else {
                    return Err(DbException::unsupported("window functions here"));
                };
                aggs.push(AggDef {
                    kind: AggregateType::CountAll,
                    arg: None,
                    distinct: false,
                    filter: None,
                    type_info,
                    order: Vec::new(),
                    extra: Vec::new(),
                    listagg: None,
                    window: Some(Box::new(WinDef {
                        function: Some(WinFn { kind: *kind, args, from_last: *from_last, ignore_nulls: *ignore_nulls }),
                        spec,
                    })),
                });
                Ex::Agg { slot: aggs.len() - 1 }
            }
            Expression::Aggregate { aggregate_type, args, distinct, filter, order_by, over, listagg } => {
                // DataAnalysisOperation.mapColumns: no aggregate inside an aggregate, no window operation inside
                // any other
                let state = MAP_STATE.with(|c| c.get());
                if (over.is_some() && state != 0) || (over.is_none() && state == 1) {
                    return Err(DbException::get(
                        message::INVALID_USE_OF_AGGREGATE_FUNCTION_1,
                        &[&crate::expression::sql::unenclosed(e)],
                    ));
                }
                let _state = MapState::enter(if over.is_some() { 2 } else { 1 });
                let arg = match args.first() {
                    Some(a) => Some(self.resolve(a)?),
                    None => None,
                };
                let extra = args.iter().skip(1).map(|x| self.resolve(x)).collect::<R<Vec<_>>>()?;
                // AbstractAggregate.optimize: the FILTER condition is optimized as a condition
                let filter = match filter {
                    Some(f) => optimize_condition(self.resolve(f)?),
                    None => None,
                };
                // Aggregate.optimize: COUNT of a constant is COUNT(*), or 0 for NULL
                let java_kind;
                let mut aggregate_type = aggregate_type;
                if *aggregate_type == AggregateType::Count && arg.as_ref().is_some_and(is_const) {
                    let Some(aggs) = self.aggregates.as_deref_mut() else {
                        return Err(DbException::get(
                            message::INVALID_USE_OF_AGGREGATE_FUNCTION_1,
                            &[&crate::expression::sql::unenclosed(e)],
                        ));
                    };
                    if matches!(arg, Some(Ex::Const(Value::Null)) | Some(Ex::Typed(Value::Null, _))) {
                        if over.is_some() {
                            return Ok(Ex::Const(Value::Bigint(0)));
                        }
                        // the select stays a group query (`Parser.readAggregate` set it)
                        aggs.push(AggDef {
                            kind: AggregateType::CountAll,
                            arg: None,
                            distinct: false,
                            filter: None,
                            type_info: TypeInfo::BIGINT,
                            order: Vec::new(),
                            extra: Vec::new(),
                            listagg: None,
                            window: None,
                        });
                        return Ok(Ex::Const(Value::Bigint(0)));
                    }
                    if !*distinct {
                        aggregate_type = &AggregateType::CountAll;
                    }
                }
                let arg = if *aggregate_type == AggregateType::CountAll { None } else { arg };
                // JavaAggregate.optimize: a fresh instance's getInternalType(argTypes) is the result type
                if let AggregateType::Java(j) = aggregate_type {
                    let (schema, name) = crate::schema::function_alias::interned_name(j.name);
                    let Some(ua) = self.db.user_aggregates.values().find(|a| a.schema == schema && a.name == name)
                    else {
                        return Err(DbException::get(message::FUNCTION_NOT_FOUND_1, &[&name]));
                    };
                    let arg_types: Vec<i32> =
                        arg.iter().chain(extra.iter()).map(|x| self.type_of(x).value_type).collect();
                    let resolved = crate::schema::user_aggregate::java_optimize(&ua.class_name, &arg_types)?;
                    java_kind =
                        AggregateType::Java(crate::expression::JavaAggRef { name: j.name, resolved: Some(resolved) });
                    aggregate_type = &java_kind;
                }
                let mut order = Vec::new();
                for (e, t) in order_by {
                    let r = self.resolve(e)?;
                    // Aggregate.optimize: constant sort keys of ARRAY_AGG and LISTAGG are dropped
                    if matches!(
                        *aggregate_type,
                        AggregateType::ArrayAgg | AggregateType::Listagg | AggregateType::JsonArrayagg { .. }
                    ) && is_const(&r)
                    {
                        continue;
                    }
                    order.push((r, *t));
                }
                let arg_type = arg.as_ref().map(|a| self.type_of(a)).unwrap_or(TypeInfo::NULL);
                let wrong = |me: &Self| -> DbException {
                    let _ = me;
                    DbException::get(message::SUM_OR_AVG_ON_WRONG_DATATYPE_1, &[&crate::expression::sql::unenclosed(e)])
                };
                use super::aggregate::{avg_type, histogram_type, sum_type};
                // Aggregate.optimize: the result type
                let numeric_floating = |t: TypeInfo| -> TypeInfo {
                    if matches!(
                        t.value_type,
                        vt::TINYINT
                            | vt::SMALLINT
                            | vt::INTEGER
                            | vt::BIGINT
                            | vt::NUMERIC
                            | vt::REAL
                            | vt::DOUBLE
                            | vt::DECFLOAT
                    ) {
                        TypeInfo::NUMERIC_FLOATING_POINT
                    } else {
                        t
                    }
                };
                let order_type = order.first().map(|(x, _)| self.type_of(x)).unwrap_or(TypeInfo::NULL);
                let type_info = match aggregate_type {
                    AggregateType::CountAll | AggregateType::Count | AggregateType::RegrCount => TypeInfo::BIGINT,
                    AggregateType::Listagg => TypeInfo::VARCHAR,
                    AggregateType::Histogram => histogram_type(&arg_type),
                    AggregateType::Envelope => TypeInfo::get(vt::GEOMETRY, -1, -1, None),
                    AggregateType::Min | AggregateType::Max | AggregateType::AnyValue => arg_type,
                    AggregateType::Any | AggregateType::Every => TypeInfo::BOOLEAN,
                    AggregateType::ArrayAgg => {
                        TypeInfo::get(vt::ARRAY, -1, 0, Some(ExtTypeInfo::Array(Box::new(arg_type))))
                    }
                    AggregateType::Sum => sum_type(&arg_type).ok_or_else(|| wrong(self))?,
                    AggregateType::Avg => avg_type(&arg_type).ok_or_else(|| wrong(self))?,
                    AggregateType::RegrAvgy => avg_type(&arg_type).ok_or_else(|| wrong(self))?,
                    AggregateType::RegrAvgx => {
                        let t = extra.first().map(|x| self.type_of(x)).unwrap_or(TypeInfo::NULL);
                        avg_type(&t).ok_or_else(|| wrong(self))?
                    }
                    AggregateType::StddevPop
                    | AggregateType::StddevSamp
                    | AggregateType::VarPop
                    | AggregateType::VarSamp
                    | AggregateType::CovarPop
                    | AggregateType::CovarSamp
                    | AggregateType::Corr
                    | AggregateType::RegrSlope
                    | AggregateType::RegrIntercept
                    | AggregateType::RegrR2
                    | AggregateType::RegrSxx
                    | AggregateType::RegrSyy
                    | AggregateType::RegrSxy
                    | AggregateType::PercentRank
                    | AggregateType::CumeDist => TypeInfo::DOUBLE,
                    AggregateType::Rank | AggregateType::DenseRank => TypeInfo::BIGINT,
                    AggregateType::PercentileCont => numeric_floating(order_type),
                    AggregateType::Median => numeric_floating(arg_type),
                    AggregateType::PercentileDisc | AggregateType::Mode => order_type,
                    AggregateType::JsonArrayagg { .. } | AggregateType::JsonObjectagg { .. } => {
                        TypeInfo::get(vt::JSON, -1, -1, None)
                    }
                    AggregateType::Java(j) => TypeInfo::of(j.resolved.map_or(vt::NULL, |r| r.1)),
                    AggregateType::BitAnd
                    | AggregateType::BitOr
                    | AggregateType::BitXor
                    | AggregateType::BitNand
                    | AggregateType::BitNor
                    | AggregateType::BitXnor => match arg_type.value_type {
                        vt::NULL
                        | vt::BINARY
                        | vt::VARBINARY
                        | vt::TINYINT
                        | vt::SMALLINT
                        | vt::INTEGER
                        | vt::BIGINT => arg_type,
                        _ => {
                            let sql = args.first().map(crate::expression::sql::unenclosed).unwrap_or_default();
                            return Err(builtin::invalid_expression_type("bit function argument", &arg_type, &sql));
                        }
                    },
                };
                let listagg = match listagg {
                    Some(l) => Some(Box::new(crate::expression::ListaggArgs {
                        separator: l.separator.as_ref().map(|x| self.resolve(x)).transpose()?,
                        truncate: l.truncate,
                        filter: l.filter.as_ref().map(|x| self.resolve(x)).transpose()?,
                        without_count: l.without_count,
                    })),
                    None => None,
                };
                if self.aggregates.is_none() {
                    return Err(DbException::get(
                        message::INVALID_USE_OF_AGGREGATE_FUNCTION_1,
                        &[&crate::expression::sql::unenclosed(e)],
                    ));
                }
                let window = match over {
                    Some(w) => {
                        let merged = merge_window(w, 0)?;
                        let sql = crate::expression::sql::unenclosed(e);
                        Some(Box::new(WinDef { function: None, spec: self.resolve_window(&merged, &sql)? }))
                    }
                    None => None,
                };
                let Some(aggs) = self.aggregates.as_deref_mut() else {
                    return Err(DbException::get(
                        message::INVALID_USE_OF_AGGREGATE_FUNCTION_1,
                        &[&crate::expression::sql::unenclosed(e)],
                    ));
                };
                aggs.push(AggDef {
                    kind: *aggregate_type,
                    arg,
                    distinct: *distinct,
                    filter,
                    type_info,
                    order,
                    extra,
                    listagg,
                    window,
                });
                Ex::Agg { slot: aggs.len() - 1 }
            }
            Expression::Function { kind: FunctionKind::Builtin(b), args } => {
                let resolved: Vec<Ex> = args.iter().map(|x| self.resolve(x)).collect::<R<_>>()?;
                return self.resolve_builtin(*b, resolved);
            }
            Expression::Function { kind, args } => {
                let resolved: Vec<Ex> = args.iter().map(|x| self.resolve(x)).collect::<R<_>>()?;
                if let FunctionKind::DateTime(f, field) = kind {
                    // DateTimeFunction.optimize: DATE_TRUNC checks its argument's type
                    let left = resolved.first().map(|a| self.type_of(a)).unwrap_or(TypeInfo::NULL);
                    let right = resolved.get(1).map(|a| self.type_of(a));
                    let left_sql = args.first().map(sql_quote_when_required).unwrap_or_default();
                    date_time_fn::result_type(*f, *field, &left, right.as_ref(), &left_sql)?;
                }
                match kind {
                    FunctionKind::Round { mode, .. } => return self.resolve_round(*mode, resolved),
                    FunctionKind::ArrayMaxCardinality(_) => {
                        let t = self.type_of(&resolved[0]);
                        let p = if t.value_type == vt::ARRAY { t.get_precision() } else { -1 };
                        return Ok(Ex::Func(FunctionKind::ArrayMaxCardinality(p), resolved));
                    }
                    FunctionKind::TrimArray | FunctionKind::ArraySlice => {
                        // ArrayFunction.optimize: the array argument's type
                        let t = self.type_of(&resolved[0]);
                        if t.value_type != vt::ARRAY && t.value_type != vt::NULL {
                            let name = if *kind == FunctionKind::TrimArray { "TRIM_ARRAY" } else { "ARRAY_SLICE" };
                            let param = format!("{name} array argument");
                            return Err(if t.value_type == vt::UNKNOWN {
                                DbException::get(message::UNKNOWN_DATA_TYPE_1, &["?"])
                            } else {
                                DbException::get(message::INVALID_VALUE_2, &[&t.sql(), &param])
                            });
                        }
                    }
                    _ => {}
                }
                Ex::Func(*kind, resolved)
            }
            Expression::CurrentDateTime { function, scale } => Ex::Now { function: *function, scale: *scale },
            Expression::CurrentGeneral(g) => Ex::General(*g),
            Expression::SequenceValue { schema, name, current } => {
                // Parser.readSequence
                let current_schema = self.session.map(|s| s.current_schema.clone()).unwrap_or_default();
                let id = match schema {
                    Some(sc) => {
                        // getSchema(): SCHEMA_NOT_FOUND_1 first
                        self.db.schema(sc)?;
                        self.db.find_sequence(sc, name)
                    }
                    None => self.db.find_sequence(&current_schema, name).or_else(|| {
                        // Parser.readSequence: then the schema search path, in order
                        let path = self.session.and_then(|s| s.schema_search_path.clone()).unwrap_or_default();
                        path.iter().find_map(|sc| self.db.find_sequence(sc, name))
                    }),
                };
                let Some(id) = id else { return Err(DbException::get(message::SEQUENCE_NOT_FOUND_1, &[name])) };
                Ex::SeqValue { id, current: *current }
            }
            Expression::Cast { expr, to } => match &to.domain {
                None => Ex::Cast(Box::new(self.resolve(expr)?), to.type_info.clone()),
                // CastSpecification with a domain: the cast, then Domain.checkConstraints
                Some((schema, name)) => {
                    let current = self.session.map(|s| s.current_schema.clone()).unwrap_or_default();
                    let schema = schema.clone().unwrap_or(current);
                    self.db.schema(&schema)?;
                    let Some(&id) = self.db.schemas[&schema].domains.get(name) else {
                        return Err(DbException::get(message::DOMAIN_NOT_FOUND_1, &[name]));
                    };
                    let t = self.db.domains[&id].type_info.clone();
                    Ex::DomainCast(Box::new(self.resolve(expr)?), t, id)
                }
            },
            // CastSpecification.getValueWithTemplate, then the cast (a domain's constraints are checked as without
            // a template)
            Expression::CastFormat { expr, to, format } => {
                let inner = Expression::Function {
                    kind: FunctionKind::Builtin(Builtin::CastTemplate { target: to.type_info.value_type }),
                    args: vec![(**expr).clone(), (**format).clone()],
                };
                return self.resolve(&Expression::Cast { expr: Box::new(inner), to: to.clone() });
            }
            Expression::SearchedCase { whens, else_result } => {
                let mut ws = Vec::new();
                for (c, r) in whens {
                    ws.push((self.resolve(c)?, self.resolve(r)?));
                }
                let e = self.resolve_opt(else_result)?;
                let t = self.case_type(ws.iter().map(|(_, r)| r).chain(e.as_deref()));
                Ex::SearchedCase(ws, e, Some(t))
            }
            Expression::SimpleCase { operand, whens, else_result } => {
                let op = Box::new(self.resolve(operand)?);
                let mut ws = Vec::new();
                for (conds, r) in whens {
                    let mut cs = Vec::new();
                    for c in conds {
                        let x = self.resolve(c)?;
                        if is_when_condition_operand(c) {
                            cs.push(Ex::WhenOperand(Box::new(x)));
                        } else {
                            // SimpleCase.optimize: TypeInfo.checkComparable(operandType, e.getType())
                            ops::check_comparable(&self.type_of(&op), &self.type_of(&x))?;
                            cs.push(x);
                        }
                    }
                    ws.push((cs, self.resolve(r)?));
                }
                let e = self.resolve_opt(else_result)?;
                let t = self.case_type(ws.iter().map(|(_, r)| r).chain(e.as_deref()));
                Ex::SimpleCase(op, ws, e, Some(t))
            }
        })
    }

    /// `Expression.getType()`.
    pub fn type_of(&self, e: &Ex) -> TypeInfo {
        match e {
            Ex::Const(v) => ops::type_of(v),
            Ex::Typed(_, t) => t.clone(),
            Ex::Default | Ex::Param(_) => TypeInfo::UNKNOWN,
            Ex::OnDuplicate { ty, .. } => ty.clone(),
            Ex::SeqValue { id, .. } => {
                self.db.sequences.get(id).map(|s| s.data_type.clone()).unwrap_or(TypeInfo::BIGINT)
            }
            Ex::Col { filter, column, .. } => match &self.filters[*filter].derived {
                Some(d) => d.columns[*column].type_info.clone(),
                None => self.db.column_type(self.filters[*filter].table_id.unwrap_or(0), *column),
            },
            Ex::RowId { .. } => TypeInfo::BIGINT,
            Ex::Outer { type_info, .. } => type_info.clone(),
            Ex::Subquery { query, .. } if query.visible == 1 => query.columns[0].type_info.clone(),
            // Subquery.setType: an ExpressionList of the columns
            Ex::Subquery { query, .. } => TypeInfo::get(
                vt::ROW,
                -1,
                -1,
                Some(ExtTypeInfo::Row(
                    query.columns[..query.visible]
                        .iter()
                        .enumerate()
                        .map(|(i, c)| (format!("C{}", i + 1), c.type_info.clone()))
                        .collect(),
                )),
            ),
            Ex::Exists { .. } | Ex::Unique { .. } => TypeInfo::BOOLEAN,
            // UnaryOperation / BinaryOperation: ENUM operands make INTEGER operations
            Ex::Neg(x) => {
                let t = self.type_of(x);
                if t.value_type == vt::ENUM { TypeInfo::INTEGER } else { t }
            }
            Ex::Bin(_, a, b) => {
                let (ta, tb) = (self.type_of(a), self.type_of(b));
                let t = ops::higher_order(ta.value_type, tb.value_type);
                TypeInfo::of(if t == vt::ENUM { vt::INTEGER } else { t })
            }
            Ex::IntervalOp(o, a, b, t) => interval_op::result_type(*o, &self.type_of(a), &self.type_of(b), t.as_ref()),
            Ex::NumOp(_, _, _, t) => t.clone(),
            Ex::DomainValue(t) => t.clone(),
            Ex::Rownum => TypeInfo::BIGINT,
            Ex::Variable(_, t) | Ex::SetVariable(_, _, t) => t.clone(),
            Ex::DomainCast(_, t, _) => t.clone(),
            Ex::Array(_, t) | Ex::ArrayElement(_, _, t) | Ex::Field(_, _, _, t) => t.clone(),
            Ex::RowAssign { .. } => TypeInfo::UNKNOWN,
            Ex::ArraySet(_, _, v) => self.type_of(v),
            Ex::ArrayQuery { type_info, .. } => type_info.clone(),
            Ex::Concat(l) => {
                let types: Vec<TypeInfo> = l.iter().map(|x| self.type_of(x)).collect();
                if types.iter().any(|t| t.value_type == vt::ARRAY) {
                    let c = TypeInfo::higher_of(&types).map(|t| t.component()).unwrap_or(TypeInfo::UNKNOWN);
                    TypeInfo::get(vt::ARRAY, -1, 0, Some(ExtTypeInfo::Array(Box::new(c))))
                } else {
                    // ConcatenationOperation.determineType: binary strings concatenate to VARBINARY, character
                    // strings to VARCHAR, both with the sum of the precisions; anything else to VARCHAR
                    let typed = types.iter().filter(|t| t.value_type != vt::NULL);
                    let all_binary = typed.clone().all(|t| (vt::BINARY..=vt::BLOB).contains(&t.value_type));
                    let all_character =
                        typed.clone().all(|t| (vt::CHAR..=vt::VARCHAR_IGNORECASE).contains(&t.value_type));
                    let precision = || {
                        types.iter().map(|t| if t.value_type == vt::NULL { 0 } else { t.get_precision() }).reduce(
                            |a, b| {
                                let sum = a.wrapping_add(b);
                                if (a | b | sum) < 0 { i64::MAX } else { sum }
                            },
                        )
                    };
                    if all_binary {
                        TypeInfo::get(vt::VARBINARY, precision().unwrap_or(-1), 0, None)
                    } else if all_character {
                        TypeInfo::get(vt::VARCHAR, precision().unwrap_or(-1), 0, None)
                    } else {
                        TypeInfo::VARCHAR
                    }
                }
            }
            Ex::Cmp(..)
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
            | Ex::InQuery { .. } => TypeInfo::BOOLEAN,
            // ExpressionList.getType: ROW with fields C1, C2, ...
            Ex::Row(items) => TypeInfo::get(
                vt::ROW,
                -1,
                -1,
                Some(ExtTypeInfo::Row(
                    items.iter().enumerate().map(|(i, x)| (format!("C{}", i + 1), self.type_of(x))).collect(),
                )),
            ),
            Ex::Agg { slot } => {
                self.aggregates.as_ref().and_then(|a| a.get(*slot)).map_or(TypeInfo::UNKNOWN, |a| a.type_info.clone())
            }
            Ex::Func(kind, args) => match kind {
                // StringFunction1.optimize: UPPER and LOWER may change the length, TYPE_VARCHAR
                FunctionKind::Lower | FunctionKind::Upper => TypeInfo::VARCHAR,
                FunctionKind::Replace => args
                    .first()
                    .map(|a| self.type_of(a))
                    .filter(|t| t.value_type != vt::UNKNOWN)
                    .unwrap_or(TypeInfo::VARCHAR),
                // ConcatFunction.optimize: VARCHAR of the sum of the arguments' precisions (a character string's own,
                // anything else unbounded), a NULL constant counting for nothing; CONCAT_WS adds the separator's
                // precision between the others
                FunctionKind::Concat | FunctionKind::ConcatWs => {
                    let ws = matches!(kind, FunctionKind::ConcatWs);
                    let precision_of = |x: &Ex| {
                        let t = self.type_of(x);
                        if t.value_type == vt::NULL {
                            0
                        } else if (vt::CHAR..=vt::VARCHAR_IGNORECASE).contains(&t.value_type) {
                            t.get_precision()
                        } else {
                            i64::MAX
                        }
                    };
                    let add = |a: i64, b: i64| {
                        let sum = a.wrapping_add(b);
                        if (a | b | sum) < 0 { i64::MAX } else { sum }
                    };
                    let extra = if ws { args.first().map_or(0, precision_of) } else { 0 };
                    let mut precision = 0i64;
                    let mut first = false;
                    for x in args.iter().skip(usize::from(ws)) {
                        if matches!(x, Ex::Const(Value::Null)) {
                            continue;
                        }
                        precision = add(precision, precision_of(x));
                        if extra != 0 && first {
                            precision = add(precision, extra);
                        }
                        first = true;
                    }
                    TypeInfo::get(vt::VARCHAR, precision, 0, None)
                }
                FunctionKind::Left | FunctionKind::Right | FunctionKind::Substring => TypeInfo::VARCHAR,
                FunctionKind::CharLength => TypeInfo::BIGINT,
                FunctionKind::RandomUuid => TypeInfo::UUID,
                FunctionKind::Coalesce | FunctionKind::NullIf | FunctionKind::Abs => {
                    args.first().map(|a| self.type_of(a)).unwrap_or(TypeInfo::NULL)
                }
                // MathFunction.optimize: the divisor's type
                FunctionKind::Mod => args.get(1).map(|a| self.type_of(a)).unwrap_or(TypeInfo::NULL),
                FunctionKind::Round { value_type, precision, scale, .. } => {
                    TypeInfo::get(*value_type, *precision, *scale, None)
                }
                FunctionKind::DateTime(f, field) => {
                    let left = args.first().map(|a| self.type_of(a)).unwrap_or(TypeInfo::NULL);
                    let right = args.get(1).map(|a| self.type_of(a));
                    date_time_fn::result_type(*f, *field, &left, right.as_ref(), "").unwrap_or_else(|_| left.clone())
                }
                FunctionKind::DayMonthName { .. } => TypeInfo::get(vt::VARCHAR, 20, 0, None),
                FunctionKind::Cardinality | FunctionKind::ArrayMaxCardinality(_) => TypeInfo::INTEGER,
                FunctionKind::ArrayContains => TypeInfo::BOOLEAN,
                FunctionKind::TrimArray | FunctionKind::ArraySlice => {
                    args.first().map(|a| self.type_of(a)).unwrap_or(TypeInfo::NULL)
                }
                // resolved to Ex::Call
                FunctionKind::Builtin(_) => TypeInfo::UNKNOWN,
            },
            Ex::Call(_, _, t) => t.clone(),
            Ex::Now { function, scale } => now_type(*function, *scale),
            Ex::General(_) => TypeInfo::VARCHAR,
            Ex::Cast(_, t) => t.clone(),
            Ex::SearchedCase(_, _, Some(t)) | Ex::SimpleCase(_, _, _, Some(t)) => t.clone(),
            Ex::SearchedCase(w, e, None) => self.case_type(w.iter().map(|(_, r)| r).chain(e.as_deref())),
            Ex::SimpleCase(_, w, e, None) => self.case_type(w.iter().map(|(_, r)| r).chain(e.as_deref())),
        }
    }
}

/// `Expression.isWhenConditionOperand()` of a parsed WHEN operand.
fn is_when_condition_operand(e: &Expression) -> bool {
    matches!(
        e,
        Expression::Comparison { when_operand: true, .. }
            | Expression::IsNull { when_operand: true, .. }
            | Expression::BooleanTest { when_operand: true, .. }
            | Expression::Like { when_operand: true, .. }
            | Expression::Between { when_operand: true, .. }
            | Expression::In { when_operand: true, .. }
            | Expression::InQuery { when_operand: true, .. }
            | Expression::InArray { when_operand: true, .. }
            | Expression::TypePredicate { when_operand: true, .. }
            | Expression::Function { kind: FunctionKind::Builtin(Builtin::IsJson { when_operand: true, .. }), .. }
    )
}

pub(crate) fn is_const(e: &Ex) -> bool {
    matches!(e, Ex::Const(_) | Ex::Typed(..))
}

/// `Expression.optimizeCondition`: a constant condition is dropped when it is TRUE and is FALSE otherwise.
pub fn optimize_condition(e: Ex) -> Option<Ex> {
    match &e {
        Ex::Const(v) | Ex::Typed(v, _) => match bool_of(v) {
            Ok(Some(true)) => None,
            Ok(_) => Some(Ex::Const(Value::Boolean(false))),
            Err(_) => Some(e),
        },
        _ => Some(e),
    }
}

/// `optimize(session)` of a resolved node whose operands are optimized: an operation on constants is evaluated
/// now (so that its errors are raised while preparing, as in H2).
pub(crate) fn optimize(ex: Ex, type_of: impl Fn(&Ex) -> TypeInfo) -> R<Ex> {
    let foldable = match &ex {
        // CastSpecification.optimize: a cast that reads the session's time zone stays
        Ex::Cast(x, t) => match &**x {
            Ex::Const(v) | Ex::Typed(v, _) => {
                let src = match &**x {
                    Ex::Typed(_, st) => st.value_type,
                    _ => ops::value_type(v),
                };
                v.is_null() || can_optimize_cast(src, t.value_type)
            }
            _ => false,
        },
        Ex::Neg(x) | Ex::Not(x) | Ex::IsNull(x, _) | Ex::BoolTest(x, _, _) => is_const(x),
        Ex::Bin(_, a, b) | Ex::Cmp(_, a, b) => is_const(a) && is_const(b) && !matches!(**a, Ex::Row(_)),
        Ex::NumOp(_, a, b, _) => is_const(a) && is_const(b),
        // BinaryOperation.optimize returns a new IntervalOperation without optimizing it: never folded
        Ex::Array(l, _) => l.iter().all(is_const),
        Ex::ArrayElement(a, i, _) => is_const(a) && is_const(i),
        Ex::Field(a, ..) => is_const(a),
        Ex::Concat(l) | Ex::And(l, _) | Ex::Or(l, _) => l.iter().all(is_const),
        Ex::Like { left, right, escape, .. } => {
            is_const(left) && is_const(right) && escape.as_deref().is_none_or(is_const)
        }
        Ex::Between { expr, low, high, .. } => is_const(expr) && is_const(low) && is_const(high),
        Ex::InList { left, values, .. } => is_const(left) && values.iter().all(is_const),
        Ex::Func(kind, args) => kind.is_deterministic() && args.iter().all(is_const),
        Ex::Call(b, args, _) => b.is_deterministic() && args.iter().all(is_const),
        Ex::SearchedCase(w, e, _) => {
            w.iter().all(|(a, b)| is_const(a) && is_const(b)) && e.as_deref().is_none_or(is_const)
        }
        Ex::SimpleCase(o, w, e, _) => {
            is_const(o)
                && w.iter().all(|(a, b)| a.iter().all(is_const) && is_const(b))
                && e.as_deref().is_none_or(is_const)
        }
        _ => false,
    };
    if !foldable {
        return Ok(ex);
    }
    let v = fold(&ex)?;
    let t = type_of(&ex);
    Ok(match &ex {
        // CastSpecification: TypedValueExpression.get(v, type)
        Ex::Cast(..) => typed_value(v, t, true),
        // functions: TypedValueExpression.getTypedIfNull
        // Format / IsJsonPredicate.optimize: ValueExpression.get
        Ex::Call(Builtin::FormatJson | Builtin::IsJson { .. }, ..) => Ex::Const(v),
        Ex::Func(..) | Ex::Call(..) | Ex::SearchedCase(..) | Ex::SimpleCase(..) => typed_value(v, t, false),
        _ => Ex::Const(v),
    })
}

/// `CastSpecification.canOptimizeCast`: whether a cast of a constant does not depend on the session's time zone.
fn can_optimize_cast(src: i32, dst: i32) -> bool {
    !matches!(
        (src, dst),
        (vt::TIME, vt::TIME_TZ | vt::TIMESTAMP | vt::TIMESTAMP_TZ)
            | (vt::TIME_TZ, vt::TIME | vt::TIMESTAMP | vt::TIMESTAMP_TZ)
            | (vt::DATE, vt::TIMESTAMP_TZ)
            | (vt::TIMESTAMP, vt::TIME_TZ | vt::TIMESTAMP_TZ)
            | (vt::TIMESTAMP_TZ, vt::TIME | vt::DATE | vt::TIMESTAMP)
    )
}

/// `TypedValueExpression.get` / `getTypedIfNull`.
fn typed_value(v: Value, t: TypeInfo, preserve_strict_type: bool) -> Ex {
    if v.is_null() {
        return if t.value_type == vt::NULL || t.value_type == vt::UNKNOWN { Ex::Const(v) } else { Ex::Typed(v, t) };
    }
    if preserve_strict_type {
        let vt_ = ops::type_of(&v);
        if t.get_precision() != vt_.get_precision() || t.get_scale() != vt_.get_scale() || t.ext != vt_.ext {
            return Ex::Typed(v, t);
        }
    }
    Ex::Const(v)
}

/// `getAlias(session, i)` of the optimized expression: a constant folded while preparing is labelled with its own
/// SQL; anything else with the label of its source expression.
const LABEL_FLAGS: i32 = ops::sql_flags::QUOTE_ONLY_WHEN_REQUIRED | ops::sql_flags::NO_CASTS;

/// `Expression.getAlias()` of a resolved select expression: an alias or column name, otherwise the optimized
/// expression's `getSQL(QUOTE_ONLY_WHEN_REQUIRED | NO_CASTS, WITHOUT_PARENTHESES)`.
fn label_of(db: &Database, filters: &[Filter], aggregates: &[AggDef], e: &Expression, ex: &Ex, index: usize) -> String {
    use crate::engine::mode::ExpressionNames as N;
    // ExpressionColumn.getAlias / Alias.getAlias: the name whatever the mode (a column folded to a constant is a
    // ValueExpression by now)
    let named =
        matches!(e, Expression::Alias { .. }) || (matches!(e, Expression::Column(_)) && !matches!(ex, Ex::Const(_)));
    // ExpressionColumn.getAlias: the resolved column's name, which differs from the written one only under
    // CASE_INSENSITIVE_IDENTIFIERS
    if let (Expression::Column(_), Ex::Col { filter, column, .. }) = (e, ex) {
        if crate::engine::db_settings::current().case_insensitive_identifiers {
            if let Some(f) = filters.get(*filter) {
                if let Some(n) = filter_column_names(db, f).into_iter().nth(*column) {
                    if !matches!(db.mode.expression_names, N::OriginalSql | N::PostgresqlStyle) || named {
                        return n;
                    }
                }
            }
        }
    }
    match db.mode.expression_names {
        N::OptimizedSql => {}
        _ if named => return alias_of(e),
        N::CNumber => return format!("C{}", index + 1),
        N::Empty => return String::new(),
        N::Number => return (index + 1).to_string(),
        // Select.optimizeExpressionsAndPreserveAliases: the label of the expression as written
        N::PostgresqlStyle => return postgresql_style_name(e),
        N::OriginalSql => {
            let label = sql_quote_when_required(e);
            return if label.encode_utf16().count() <= 256 { label } else { format!("C{}", index + 1) };
        }
    }
    let label = match e {
        // a column that named a constant became its value (ValueExpression.getAlias)
        Expression::Column(_) if matches!(ex, Ex::Const(_)) => {
            super::plan::Sql::new(db).ex(&[super::plan::Level { filters, aggregates }], ex, LABEL_FLAGS)
        }
        Expression::Alias { .. } | Expression::Column(_) => alias_of(e),
        _ => {
            let outer: Vec<Vec<Filter>> = OUTER.with(|o| o.borrow().iter().map(|l| l.filters.clone()).collect());
            let mut lv: Vec<super::plan::Level> =
                outer.iter().map(|f| super::plan::Level { filters: f, aggregates: &[] }).collect();
            lv.push(super::plan::Level { filters, aggregates });
            super::plan::Sql::new(db).ex(&lv, ex, LABEL_FLAGS)
        }
    };
    // Expression.getAlias: an expression SQL longer than MAX_IDENTIFIER_LENGTH is labelled C<n>
    if matches!(e, Expression::Alias { .. } | Expression::Column(_)) || label.encode_utf16().count() <= 256 {
        label
    } else {
        format!("C{}", index + 1)
    }
}

/// `Expression.getAlias()` under `ExpressionNames.POSTGRESQL_STYLE`: a `NamedExpression` (a function, CAST, a
/// current value specification) is labelled with its lower-case name, anything else `?column?`.
fn postgresql_style_name(e: &Expression) -> String {
    use crate::expression::sql::{function_name, general_sql, now_sql};
    let name = match e {
        Expression::Function { kind, .. } => function_name(*kind).to_string(),
        Expression::CurrentDateTime { function, .. } => now_sql(*function, -1),
        Expression::CurrentGeneral(g) => general_sql(*g).to_string(),
        Expression::Cast { .. } | Expression::CastFormat { .. } => "CAST".to_string(),
        _ => return "?column?".to_string(),
    };
    name.to_ascii_lowercase()
}

/// `Expression.getAlias()`: the JDBC column label.
fn alias_of(e: &Expression) -> String {
    match e {
        Expression::Alias { alias, .. } => alias.clone(),
        Expression::Column(c) => c.column.clone().unwrap_or_else(|| "_ROWID_".to_string()),
        other => sql_quote_when_required(other),
    }
}

/// `getUnenclosedSQL(QUOTE_ONLY_WHEN_REQUIRED | NO_CASTS)` for result labels (an alias is its name).
pub fn sql_quote_when_required(e: &Expression) -> String {
    match e {
        Expression::Alias { alias, .. } => quote_if_required(alias),
        other => crate::expression::sql::unenclosed_flags(other, LABEL_FLAGS),
    }
}

// -------------------------------------------------------------------------------------------------------
// preparation

/// A function table of a method that runs statements (a ported `ResultSet select(Connection, String)`) needs its
/// columns from a call at prepare time, which runs statements on the session: that takes the database and the
/// session mutably, which the resolution of tables ([`read_table_primary`]) does not hold. It leaves the call it
/// needs here and fails; [`prepare`] makes the call and resolves again.
struct PendingFunctionTable {
    method: u32,
    values: Vec<Value>,
}

thread_local! {
    static PENDING_FUNCTION_TABLE: std::cell::RefCell<Option<PendingFunctionTable>> =
        const { std::cell::RefCell::new(None) };
    /// The function tables made at prepare time of the outermost statement being prepared, by method and
    /// argument values.
    static FUNCTION_TABLES: std::cell::RefCell<HashMap<(u32, String), crate::schema::function_alias::JavaTable>> =
        std::cell::RefCell::new(HashMap::new());
}

/// Prepare-time resolution of queries and DML (H2 resolves tables and columns while parsing).
pub fn prepare(db: &mut Database, s: &mut SessionState, st: &Statement) -> R<Option<PreparedStatement>> {
    let saved = FUNCTION_TABLES.with(|t| std::mem::take(&mut *t.borrow_mut()));
    let result = (|| loop {
        PENDING_FUNCTION_TABLE.with(|p| p.borrow_mut().take());
        let r = prepare_resolved(db, s, st);
        let pending = PENDING_FUNCTION_TABLE.with(|p| p.borrow_mut().take());
        let (Err(_), Some(pending)) = (&r, pending) else { return r };
        let mut conn = super::dml::PreparingSession { db: &mut *db, session: &mut *s };
        let table = crate::schema::function_alias::call_table(pending.method, &pending.values, true, Some(&mut conn))?;
        FUNCTION_TABLES.with(|t| t.borrow_mut().insert((pending.method, format!("{:?}", pending.values)), table));
    })();
    FUNCTION_TABLES.with(|t| *t.borrow_mut() = saved);
    result
}

fn prepare_resolved(db: &mut Database, s: &mut SessionState, st: &Statement) -> R<Option<PreparedStatement>> {
    Ok(match st {
        Statement::Query(q) => Some(PreparedStatement::Select(Box::new(prepare_query(db, s, q)?))),
        Statement::Call(e) => {
            let filters: Vec<Filter> = Vec::new();
            let mut scope = Scope { db, filters: &filters, aggregates: None, session: Some(&*s) };
            let ex = scope.resolve(e)?;
            let t = scope.type_of(&ex);
            let label = label_of(db, &[], &[], e, &ex, 0);
            Some(PreparedStatement::Call(ex, ResultColumn::new(&label, t)))
        }
        Statement::Insert(i) => Some(PreparedStatement::Insert(Box::new(super::dml::prepare_insert(db, s, i)?))),
        Statement::Update(u) => Some(PreparedStatement::Update(Box::new(super::dml::prepare_update(db, s, u)?))),
        Statement::Delete(d) => Some(PreparedStatement::Delete(Box::new(super::dml::prepare_delete(db, s, d)?))),
        Statement::Merge(m) => Some(PreparedStatement::Merge(Box::new(super::dml::prepare_merge(db, s, m)?))),
        Statement::MergeUsing(m) => {
            Some(PreparedStatement::MergeUsing(Box::new(super::dml::prepare_merge_using(db, s, m)?)))
        }
        Statement::CreateTable(c) => {
            super::ddl::prepare_create_table(db, s, c)?;
            None
        }
        Statement::Explain { analyze, statement } => {
            let Some(inner) = prepare(db, s, statement)? else { return Err(DbException::internal("EXPLAIN")) };
            if *analyze && !matches!(inner, PreparedStatement::Select(_)) {
                return Err(DbException::unsupported("EXPLAIN ANALYZE of this statement"));
            }
            Some(PreparedStatement::Explain(Box::new(inner), *analyze))
        }
        _ => None,
    })
}

/// A table filter for a table name (`readTableOrView`).
/// Whether `t` names something `table_filter` finds (a CTE, a view, a table, a synonym or an INFORMATION_SCHEMA table).
fn is_existing_table(db: &Database, s: &SessionState, t: &ast::TableName) -> bool {
    table_filter_unchecked(db, s, t, None).is_ok()
}

thread_local! {
    /// `Parser.rightsChecked`: set while a stored view's query is compiled (its tables were checked when the view was
    /// created).
    pub(crate) static RIGHTS_CHECKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A table filter with `TableFilter`'s SELECT right check (`Parser.readTableOrView` + `new TableFilter(..., rightsChecked)`).
pub fn table_filter(db: &Database, s: &SessionState, t: &ast::TableName, alias: Option<&String>) -> R<Filter> {
    table_filter_rights(db, s, t, alias, !RIGHTS_CHECKED.with(|c| c.get()))
}

/// [`table_filter`] without the rights check (a data change statement's target, whose own right the statement checks).
pub fn table_filter_unchecked(
    db: &Database,
    s: &SessionState,
    t: &ast::TableName,
    alias: Option<&String>,
) -> R<Filter> {
    table_filter_rights(db, s, t, alias, false)
}

fn table_filter_rights(
    db: &Database,
    s: &SessionState,
    t: &ast::TableName,
    alias: Option<&String>,
    check: bool,
) -> R<Filter> {
    let f = table_filter_inner(db, s, t, alias, check)?;
    if check {
        let object = match (f.table_id, f.view) {
            (Some(id), _) => Some(RightObject::Table(id)),
            (None, Some(v)) => Some(RightObject::View(v)),
            _ => None,
        };
        if let Some(o) = object {
            super::rights::check_table_right(db, s, o, right::SELECT)?;
        }
    }
    Ok(f)
}

fn table_filter_inner(
    db: &Database,
    s: &SessionState,
    t: &ast::TableName,
    alias: Option<&String>,
    check: bool,
) -> R<Filter> {
    let mut schema = t.schema.clone().unwrap_or_else(|| s.current_schema.clone());
    // Parser.findSchema: SESSION, where no such schema exists, is the current schema (for local temporary tables)
    if schema.eq_ignore_ascii_case("SESSION") && !db.schemas.contains_key(&schema) {
        schema = s.current_schema.clone();
    }
    if schema == super::information_schema::schema_name() && !db.schemas.contains_key(&schema) {
        let Some(meta) = super::information_schema::find(&t.name) else {
            return Err(super::ddl::table_not_found(db, &schema, &t.name));
        };
        // MetaTable columns: nullable, of the meta table, as an ExpressionColumn shows them
        let columns = super::information_schema::columns(meta)
            .into_iter()
            .map(|(n, t)| {
                let mut c = ResultColumn::new(&n, t);
                c.table_name = crate::engine::db_settings::sys(super::information_schema::name(meta));
                c.schema_name = super::information_schema::schema_name();
                c.nullable = 1;
                c
            })
            .collect();
        let has_alias = alias.is_some();
        let alias = alias.cloned().unwrap_or_else(|| t.name.clone());
        let mut f = Filter::derived(&alias, Derived { columns, source: DerivedSource::Meta(meta) });
        f.schema = schema;
        f.has_alias = has_alias;
        return Ok(f);
    }
    if !db.schemas.contains_key(&schema) {
        return Err(DbException::get(message::SCHEMA_NOT_FOUND_1, &[&schema]));
    }
    if t.schema.is_none() {
        if let Some(i) = find_cte(&t.name) {
            return cte_filter(db, s, i, alias);
        }
    }
    if let Some(v) = db.find_view(&schema, &t.name) {
        return super::view::view_filter(db, s, v, alias);
    }
    if db.find_table(&schema, &t.name).is_none() {
        // Schema.resolveTableOrView: a synonym stands for its table or view (named as the target)
        if let Some((for_schema, for_name)) = db.resolve_synonym(&schema, &t.name) {
            let target = ast::TableName { schema: Some(for_schema), name: for_name };
            return table_filter_inner(db, s, &target, alias, check);
        }
    }
    if t.schema.is_none() && db.find_table(&schema, &t.name).is_none() {
        // Parser.readTableOrView: the schema search path after the current schema
        for name in s.schema_search_path.iter().flatten() {
            // INFORMATION_SCHEMA is not among the database's schemas here: its tables are found by name
            if *name == super::information_schema::schema_name()
                && !db.schemas.contains_key(name)
                && super::information_schema::find(&t.name).is_some()
            {
                return table_filter_inner(
                    db,
                    s,
                    &ast::TableName { schema: Some(name.clone()), name: t.name.clone() },
                    alias,
                    check,
                );
            }
            if db.schemas.contains_key(name)
                && (db.find_table(name, &t.name).is_some()
                    || db.find_view(name, &t.name).is_some()
                    || db.resolve_synonym(name, &t.name).is_some())
            {
                return table_filter_inner(
                    db,
                    s,
                    &ast::TableName { schema: Some(name.clone()), name: t.name.clone() },
                    alias,
                    check,
                );
            }
        }
    }
    let id = db.find_table(&schema, &t.name).ok_or_else(|| super::ddl::table_not_found(db, &schema, &t.name))?;
    Ok(Filter {
        table_id: Some(id),
        alias: alias.cloned().unwrap_or_else(|| t.name.clone()),
        has_alias: alias.is_some(),
        schema,
        outer: false,
        join_condition: None,
        index: None,
        index_hints: None,
        reverse: false,
        index_conditions: Vec::new(),
        derived: None,
        derived_names: None,
        filter_condition: None,
        view: None,
        cte: None,
        join_deps: None,
        common_join_columns: Vec::new(),
        common_join_exclude: Vec::new(),
        table_function_columns: None,
        nested: None,
        pushed: None,
        pushed_args: None,
        pushed_key: None,
        scan_count: std::cell::Cell::new(0),
    })
}

/// Flattens a table reference into filters (`Select.parseSelectFromPart` for inner joins, keeping outer
/// joins), collecting join conditions.
pub(crate) fn add_filters(
    db: &Database,
    s: &SessionState,
    r: &TableReference,
    filters: &mut Vec<Filter>,
    conditions: &mut Vec<(Expression, Option<usize>)>,
) -> R<()> {
    let chain = read_table_reference(db, s, r, filters, conditions)?;
    // Select.parseSelectFromPart: the inner joins up to the first outer join are made flat (their conditions
    // join the WHERE condition); the rest of the chain stays attached to the filter before it (`deps`: that
    // filter and the ones joined after it)
    let mut outer_seen = false;
    let mut deps: Vec<usize> = Vec::new();
    let mut prev = chain[0].filter;
    for link in chain.into_iter().skip(1) {
        let f = link.filter;
        if !outer_seen && !link.outer {
            if let Some(on) = link.on {
                conditions.push((on, None));
            }
        } else {
            if !outer_seen {
                deps = vec![prev];
                outer_seen = true;
            }
            filters[f].outer = link.outer;
            filters[f].join_deps = Some(deps.clone());
            deps.push(f);
            if let Some(on) = link.on {
                conditions.push((on, Some(f)));
            }
        }
        prev = f;
    }
    Ok(())
}

/// A member of a `TableFilter` join chain: the filter, whether it is outer joined, and its join condition.
struct Link {
    filter: usize,
    outer: bool,
    on: Option<Expression>,
}

/// `Parser.readTableReference`: the join chain a FROM item reads as (its first link is the top filter). Joined
/// tables that are chains themselves hang on a nested join (`addJoin`).
fn read_table_reference(
    db: &Database,
    s: &SessionState,
    r: &TableReference,
    filters: &mut Vec<Filter>,
    conditions: &mut Vec<(Expression, Option<usize>)>,
) -> R<Vec<Link>> {
    let mut chain = read_table_primary(db, s, r, filters, conditions)?;
    let mut last = chain[0].filter;
    for j in &r.joins {
        let top = chain[0].filter;
        match j.join_type {
            ast::JoinType::Right => {
                // the right hand side becomes the top, the chain so far is outer joined to it
                let mut right = read_table_reference(db, s, &j.table, filters, conditions)?;
                let jf = right[0].filter;
                let on = join_specification(db, filters, top, jf, j, true)?;
                add_join(db, s, filters, conditions, &mut right, chain, true, on)?;
                chain = right;
                last = jf;
            }
            ast::JoinType::Left | ast::JoinType::Inner => {
                let right = read_table_reference(db, s, &j.table, filters, conditions)?;
                let jf = right[0].filter;
                let on = join_specification(db, filters, top, jf, j, false)?;
                add_join(db, s, filters, conditions, &mut chain, right, j.join_type == ast::JoinType::Left, on)?;
                last = jf;
            }
            ast::JoinType::Cross | ast::JoinType::Natural => {
                let right = read_table_primary(db, s, &j.table, filters, conditions)?;
                let jf = right[0].filter;
                let on = if j.join_type == ast::JoinType::Natural {
                    natural_join_condition(db, filters, last, jf)?
                } else {
                    join_specification(db, filters, top, jf, j, false)?
                };
                add_join(db, s, filters, conditions, &mut chain, right, false, on)?;
                last = jf;
            }
        }
    }
    Ok(chain)
}

/// `Parser.addJoin(top, join, outer, on)` then `TableFilter.addJoin`: a joined chain of more than one filter
/// hangs on a nested join (a `DualTable` filter), and the join goes to the end of the chain.
#[allow(clippy::too_many_arguments)]
fn add_join(
    db: &Database,
    s: &SessionState,
    filters: &mut Vec<Filter>,
    conditions: &mut Vec<(Expression, Option<usize>)>,
    chain: &mut Vec<Link>,
    join: Vec<Link>,
    outer: bool,
    on: Option<Expression>,
) -> R<()> {
    if let Some(on) = &on {
        // TableFilter.addJoin maps the condition's columns to the filters of the chain so far and of the joined
        // chain only: `a JOIN b LEFT JOIN c ON c.id = a.id` cannot see A in the nested join's condition
        fn collect(filters: &[Filter], f: usize, out: &mut Vec<usize>) {
            out.push(f);
            for &m in filters[f].nested.iter().flatten() {
                collect(filters, m, out);
            }
        }
        let mut visible = Vec::new();
        for l in chain.iter().chain(join.iter()) {
            collect(filters, l.filter, &mut visible);
        }
        let scoped: Vec<Filter> = visible.iter().map(|&i| filters[i].clone()).collect();
        let mut aggregates = Vec::new();
        Scope { db, filters: &scoped, aggregates: Some(&mut aggregates), session: Some(s) }.resolve(on)?;
    }
    let filter = if join.len() > 1 {
        let mut members = Vec::with_capacity(join.len());
        for (k, link) in join.into_iter().enumerate() {
            if k > 0 {
                filters[link.filter].outer = link.outer;
                if let Some(on) = link.on {
                    conditions.push((on, Some(link.filter)));
                }
            }
            members.push(link.filter);
        }
        let mut n = Filter::dual();
        n.alias = format!("SYSTEM_JOIN_{}", filters.len());
        n.nested = Some(members);
        filters.push(n);
        filters.len() - 1
    } else {
        join[0].filter
    };
    chain.push(Link { filter, outer, on });
    Ok(())
}

/// `Parser.readTablePrimary`: one filter, or for a parenthesized joined table the chain it reads as (with the
/// correlation on its top filter).
fn read_table_primary(
    db: &Database,
    s: &SessionState,
    r: &TableReference,
    filters: &mut Vec<Filter>,
    conditions: &mut Vec<(Expression, Option<usize>)>,
) -> R<Vec<Link>> {
    if let TablePrimary::Nested(inner) = &r.primary {
        let chain = read_table_reference(db, s, inner, filters, conditions)?;
        // readCorrelation
        if let Some(alias) = &r.alias {
            let top = chain[0].filter;
            if r.derived_columns.is_some() {
                let names = r.derived_columns.clone();
                match filters[top].derived.as_deref_mut() {
                    Some(d) => rename_derived_columns(&mut d.columns, names.as_ref())?,
                    None => {
                        let n = filters[top].table_id.map(|t| db.table(t).columns.len());
                        if n != names.as_ref().map(Vec::len) {
                            return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
                        }
                    }
                }
                filters[top].derived_names = names;
            }
            filters[top].alias = alias.clone();
            filters[top].has_alias = true;
        }
        return Ok(chain);
    }
    let first = filters.len();
    // Parser.isDualTable: a table or view of that name wins over DualTable
    let primary = match &r.primary {
        TablePrimary::DualOrTable(t) if is_existing_table(db, s, t) => TablePrimary::Table(t.clone()),
        p => p.clone(),
    };
    match &primary {
        TablePrimary::Table(t) => {
            let mut f = table_filter(db, s, t, r.alias.as_ref())?;
            if let (Some(hints), Some(tid)) = (&r.index_hints, f.table_id) {
                // Parser.parseIndexHints: `Table.getIndex(name)` by the index's own name, in the order given
                let mut allowed: Vec<String> = Vec::new();
                for h in hints {
                    let found = db.table(tid).indexes.iter().map(|i| &db.indexes[i].name).find(|n| *n == h);
                    match found {
                        Some(n) if !allowed.contains(n) => allowed.push(n.clone()),
                        Some(_) => {}
                        None => return Err(DbException::get(message::INDEX_NOT_FOUND_1, &[h])),
                    }
                }
                f.index_hints = Some(allowed);
            }
            if let (Some(names), Some(tid)) = (&r.derived_columns, f.table_id) {
                // TableFilter.setDerivedColumns: the count must match
                if names.len() != db.table(tid).columns.len() {
                    return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
                }
                let mut seen = std::collections::HashSet::new();
                for n in names {
                    if !seen.insert(n.as_str()) {
                        return Err(DbException::get(message::DUPLICATE_COLUMN_NAME_1, &[n]));
                    }
                }
                f.derived_names = Some(names.clone());
            }
            filters.push(f)
        }
        TablePrimary::Dual | TablePrimary::DualOrTable(_) => {
            let mut f = Filter::dual();
            if let Some(a) = &r.alias {
                f.alias = a.clone();
                f.has_alias = true;
            }
            filters.push(f);
        }
        TablePrimary::Derived(q) => {
            let p = prepare_query(db, s, q)?;
            let mut columns: Vec<ResultColumn> = p.columns[..p.visible].to_vec();
            let alias = r.alias.clone().unwrap_or_else(|| format!("_{}", filters.len()));
            rename_derived_columns(&mut columns, r.derived_columns.as_ref())?;
            check_column_types(&columns)?;
            let mut f = Filter::derived(&alias, Derived { columns, source: DerivedSource::Query(Box::new(p)) });
            f.derived_names = r.derived_columns.clone();
            filters.push(f);
        }
        TablePrimary::ArrayTable { function, columns, args, ordinality } => {
            let mut scope = Scope { db, filters: &[], aggregates: None, session: Some(s) };
            let resolved = args.iter().map(|a| scope.resolve(a)).collect::<R<Vec<_>>>()?;
            let mut cols = Vec::with_capacity(columns.len());
            for (i, (name, t)) in columns.iter().enumerate() {
                let t = match t {
                    Some(t) => t.clone(),
                    // readUnnestFunction: the component type of an array argument, else NULL
                    None => {
                        let at = resolved.get(i).map(|a| scope.type_of(a)).unwrap_or(TypeInfo::NULL);
                        match at.value_type {
                            vt::ARRAY => at.component(),
                            vt::JSON => at,
                            _ => TypeInfo::NULL,
                        }
                    }
                };
                cols.push(ResultColumn::new(name, t));
            }
            rename_derived_columns(&mut cols, r.derived_columns.as_ref())?;
            let name = ["UNNEST", "TABLE", "TABLE_DISTINCT"][*function as usize];
            let alias = r.alias.clone().unwrap_or_else(|| name.to_string());
            let mut f = Filter::derived(
                &alias,
                Derived {
                    columns: cols,
                    source: DerivedSource::ArrayTable { function: *function, args: resolved, ordinality: *ordinality },
                },
            );
            f.has_alias = r.alias.is_some();
            f.derived_names = r.derived_columns.clone();
            f.table_function_columns = Some(columns.clone());
            filters.push(f);
        }
        TablePrimary::DeltaTable { option, statement, sql } => {
            // DataChangeDeltaTable: the target table's columns, named after the statement
            let (target, statement_name) = match &**statement {
                Statement::Insert(i) => (&i.table, "INSERT"),
                Statement::Update(u) => (&u.table, "UPDATE"),
                Statement::Delete(d) => (&d.table, "DELETE"),
                Statement::Merge(m) => (&m.table, "MERGE"),
                Statement::MergeUsing(m) => (&m.target, "MERGE"),
                _ => return Err(DbException::internal("data change statement")),
            };
            let t = table_filter(db, s, target, None)?;
            let mut columns: Vec<ResultColumn> = match (t.table_id, &t.derived) {
                (Some(tid), _) => {
                    db.table(tid).columns.iter().map(|c| ResultColumn::new(&c.name, c.type_info.clone())).collect()
                }
                // a view: its columns (TableView, written through its INSTEAD OF triggers)
                (None, Some(d)) if t.view.is_some() => {
                    d.columns.iter().map(|c| ResultColumn::new(&c.label, c.type_info.clone())).collect()
                }
                _ => return Err(DbException::unsupported("data change delta tables over this table")),
            };
            rename_derived_columns(&mut columns, r.derived_columns.as_ref())?;
            let alias = r.alias.clone().unwrap_or_else(|| statement_name.to_string());
            let mut f = Filter::derived(
                &alias,
                Derived {
                    columns,
                    source: DerivedSource::DeltaTable {
                        option: *option,
                        statement: statement.clone(),
                        sql: sql.clone(),
                    },
                },
            );
            f.has_alias = r.alias.is_some();
            f.derived_names = r.derived_columns.clone();
            filters.push(f);
        }
        TablePrimary::JavaTable { java, args } => {
            // FunctionTable: the columns come from a call with the constant arguments (a parameter is NULL)
            let mut scope = Scope { db, filters: &[], aggregates: None, session: Some(s) };
            let resolved = args.iter().map(|a| scope.resolve(a)).collect::<R<Vec<_>>>()?;
            let values = resolved
                .iter()
                .map(|a| if matches!(a, Ex::Param(_)) { Ok(Value::Null) } else { fold(a) })
                .collect::<R<Vec<_>>>()?;
            let table = if crate::schema::function_alias::needs_connection(java.method) {
                let key = (java.method, format!("{values:?}"));
                match FUNCTION_TABLES.with(|t| t.borrow().get(&key).cloned()) {
                    Some(t) => t,
                    None => {
                        PENDING_FUNCTION_TABLE
                            .with(|p| *p.borrow_mut() = Some(PendingFunctionTable { method: java.method, values }));
                        return Err(DbException::unsupported("function table columns"));
                    }
                }
            } else {
                crate::schema::function_alias::call_table(java.method, &values, true, None)?
            };
            let mut columns: Vec<ResultColumn> =
                table.columns.iter().map(|(n, t)| ResultColumn::new(n, t.clone())).collect();
            rename_derived_columns(&mut columns, r.derived_columns.as_ref())?;
            let (_, name) = crate::schema::function_alias::interned_name(java.alias);
            let alias = r.alias.clone().unwrap_or(name);
            let mut f = Filter::derived(
                &alias,
                Derived { columns, source: DerivedSource::JavaTable { java: *java, args: resolved } },
            );
            f.has_alias = r.alias.is_some();
            f.derived_names = r.derived_columns.clone();
            filters.push(f);
        }
        TablePrimary::Function { name, args } if name == "CSVREAD" => {
            // CSVReadFunction.optimize and getValueTemplate: the argument count, then the header read now
            if args.is_empty() || args.len() > 7 {
                return Err(DbException::get(message::INVALID_PARAMETER_COUNT_2, &["CSVREAD", "1..7"]));
            }
            let mut scope = Scope { db, filters: &[], aggregates: None, session: Some(s) };
            let resolved = args.iter().map(|a| scope.resolve(a)).collect::<R<Vec<_>>>()?;
            super::rights::check_admin(db, s)?;
            // an unset parameter is NULL here (`Parameter.getValue` without a value)
            let values = resolved
                .iter()
                .map(|a| if matches!(a, Ex::Param(_)) { Ok(Value::Null) } else { fold(a) })
                .collect::<R<Vec<_>>>()?;
            let mut columns = super::csv_function::csv_read_columns(&values)?;
            rename_derived_columns(&mut columns, r.derived_columns.as_ref())?;
            let alias = r.alias.clone().unwrap_or_else(|| name.clone());
            let mut f = Filter::derived(&alias, Derived { columns, source: DerivedSource::CsvRead { args: resolved } });
            f.has_alias = r.alias.is_some();
            f.derived_names = r.derived_columns.clone();
            filters.push(f);
        }
        TablePrimary::Function { name, args } if name == "SYSTEM_RANGE" => {
            let mut scope = Scope { db, filters: &[], aggregates: None, session: Some(s) };
            let min = scope.resolve(&args[0])?;
            let max = scope.resolve(&args[1])?;
            let step = match args.get(2) {
                Some(e) => Some(scope.resolve(e)?),
                None => None,
            };
            let mut columns = vec![ResultColumn::new("X", TypeInfo::BIGINT)];
            rename_derived_columns(&mut columns, r.derived_columns.as_ref())?;
            let alias = r.alias.clone().unwrap_or_else(|| name.clone());
            let mut f = Filter::derived(&alias, Derived { columns, source: DerivedSource::Range { min, max, step } });
            f.has_alias = r.alias.is_some();
            f.derived_names = r.derived_columns.clone();
            filters.push(f);
        }
        TablePrimary::Nested(_) => unreachable!("read above"),
        _ => return Err(DbException::unsupported("derived and nested tables")),
    }
    let _ = conditions;
    Ok(vec![Link { filter: first, outer: false, on: None }])
}

/// The table a `RangeTable` or the `FunctionTable` of `CSVREAD` reports for its columns.
fn function_table_name(d: &Derived) -> Option<&'static str> {
    match d.source {
        DerivedSource::Range { .. } => Some("SYSTEM_RANGE"),
        DerivedSource::CsvRead { .. } => Some("CSVREAD"),
        _ => None,
    }
}

/// A column of a FROM item by name (`TableFilter.getColumn`): its index.
fn filter_column(db: &Database, f: &Filter, name: &str) -> Option<usize> {
    match (&f.derived, f.table_id) {
        (Some(d), _) => d.columns.iter().position(|c| names_equal(&c.label, name)),
        (None, Some(t)) => match &f.derived_names {
            Some(names) => names.iter().position(|n| names_equal(n, name)),
            None => db.table(t).column_index(name),
        },
        (None, None) => None,
    }
}

fn filter_column_names(db: &Database, f: &Filter) -> Vec<String> {
    match (&f.derived, f.table_id) {
        (Some(d), _) => d.columns.iter().map(|c| c.label.clone()).collect(),
        (None, Some(t)) => match &f.derived_names {
            Some(names) => names.clone(),
            None => db.table(t).columns.iter().map(|c| c.name.clone()).collect(),
        },
        (None, None) => Vec::new(),
    }
}

/// `addJoinColumn`: records the common column and returns `on AND filter1.c1 = filter2.c2`.
fn add_join_column(
    db: &Database,
    filters: &mut [Filter],
    on: Option<Expression>,
    f1: usize,
    f2: usize,
    c1: usize,
    c2: usize,
    right_join: bool,
) -> Expression {
    if right_join {
        filters[f1].common_join_columns.push((c1, f2, c2));
    } else {
        filters[f1].common_join_columns.push((c1, f1, c1));
    }
    filters[f2].common_join_exclude.push(c2);
    let column = |f: &Filter, c: usize| {
        // TableFilter.getSchemaName(): the schema of a table without an alias
        let schema = if !f.has_alias && f.table_id.is_some() { Some(f.schema.clone()) } else { None };
        Expression::Column(ExpressionColumn {
            schema,
            table: Some(f.alias.clone()),
            column: Some(filter_column_names(db, f)[c].clone()),
            quoted: false,
        })
    };
    let equal = Expression::Comparison {
        compare_type: CompareType::Equal,
        left: Box::new(column(&filters[f1], c1)),
        right: Box::new(column(&filters[f2], c2)),
        when_operand: false,
    };
    match on {
        None => equal,
        Some(on) => Expression::AndOr { and: true, operands: vec![on, equal] },
    }
}

/// `readJoinSpecification(filter1, filter2, rightJoin)`: ON, or USING (the common columns).
fn join_specification(
    db: &Database,
    filters: &mut [Filter],
    f1: usize,
    f2: usize,
    j: &ast::Join,
    right_join: bool,
) -> R<Option<Expression>> {
    if let Some(on) = &j.on {
        return Ok(Some(on.clone()));
    }
    let Some(names) = &j.using else { return Ok(None) };
    let mut on = None;
    for name in names {
        let c1 = filter_column(db, &filters[f1], name)
            .ok_or_else(|| DbException::get(message::COLUMN_NOT_FOUND_1, &[name]))?;
        let c2 = filter_column(db, &filters[f2], name)
            .ok_or_else(|| DbException::get(message::COLUMN_NOT_FOUND_1, &[name]))?;
        on = Some(add_join_column(db, filters, on, f1, f2, c1, c2, right_join));
    }
    Ok(on)
}

/// NATURAL JOIN: the columns of the previous FROM item that the joined one has too.
fn natural_join_condition(db: &Database, filters: &mut [Filter], last: usize, jf: usize) -> R<Option<Expression>> {
    let mut on = None;
    for (c1, name) in filter_column_names(db, &filters[last]).iter().enumerate() {
        if let Some(c2) = filter_column(db, &filters[jf], name) {
            on = Some(add_join_column(db, filters, on, last, jf, c1, c2, false));
        }
    }
    Ok(on)
}

/// Derived column names (`AS alias(c1, c2)`) replace the source's names.
fn rename_derived_columns(columns: &mut [ResultColumn], names: Option<&Vec<String>>) -> R<()> {
    let Some(names) = names else { return Ok(()) };
    if names.len() != columns.len() {
        return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
    }
    let mut seen = std::collections::HashSet::new();
    for n in names {
        if !seen.insert(n.as_str()) {
            return Err(DbException::get(message::DUPLICATE_COLUMN_NAME_1, &[n]));
        }
    }
    for (c, n) in columns.iter_mut().zip(names) {
        c.label = n.clone();
        c.column_name = n.clone();
    }
    Ok(())
}

/// `Query.prepare()`. A table value constructor and a set operation become a select over one derived filter,
/// with the query's ORDER BY / OFFSET / FETCH applied to it.
pub fn prepare_query(db: &Database, s: &SessionState, q: &Query) -> R<PreparedSelect> {
    match q {
        Query::Select(sel) => prepare_select(db, s, sel),
        Query::With { recursive, ctes, body } => prepare_with(db, s, *recursive, ctes, body),
        Query::Values { rows, end } => {
            let mut resolved = Vec::with_capacity(rows.len());
            let mut types: Vec<TypeInfo> = Vec::new();
            for row in rows {
                let mut scope = Scope { db, filters: &[], aggregates: None, session: Some(s) };
                let r: Vec<Ex> = row.iter().map(|e| scope.resolve(e)).collect::<R<_>>()?;
                for (i, e) in r.iter().enumerate() {
                    let t = scope.type_of(e);
                    if i == types.len() {
                        types.push(t);
                    } else {
                        types[i] = TypeInfo::higher(&types[i], &t)?;
                    }
                }
                resolved.push(r);
            }
            let columns = types
                .into_iter()
                .enumerate()
                .map(|(i, t)| {
                    ResultColumn::new(
                        &format!("C{}", i + 1),
                        if t.value_type == vt::UNKNOWN { TypeInfo::VARCHAR } else { t },
                    )
                })
                .collect();
            prepare_over_derived(db, s, Derived { columns, source: DerivedSource::Values(resolved) }, end)
        }
        Query::Union { union_type, left, right, end } => {
            let mut l = prepare_query(db, s, left)?;
            let mut r = prepare_query(db, s, right)?;
            // SelectUnion.setForUpdate: both sides are FOR UPDATE too
            if let Some(f) = &end.for_update {
                let timeout = for_update_timeout(f);
                set_for_update(&mut l, timeout);
                set_for_update(&mut r, timeout);
            }
            if l.visible != r.visible {
                return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
            }
            let mut columns = Vec::with_capacity(l.visible);
            for i in 0..l.visible {
                let t = TypeInfo::higher(&l.columns[i].type_info, &r.columns[i].type_info)?;
                let mut c = l.columns[i].clone();
                c.type_info = t;
                columns.push(c);
            }
            let d = Derived {
                columns,
                source: DerivedSource::Union { union_type: *union_type, left: Box::new(l), right: Box::new(r) },
            };
            prepare_over_derived(db, s, d, end)
        }
    }
}

fn for_update_timeout(f: &ForUpdate) -> i32 {
    match f {
        ForUpdate::Default => -1,
        ForUpdate::NoWait => 0,
        ForUpdate::Wait(ms) => *ms,
        ForUpdate::SkipLocked => -2,
    }
}

fn set_for_update(p: &mut PreparedSelect, timeout: i32) {
    p.for_update = true;
    p.for_update_timeout = timeout;
    if p.plan.wrapper {
        if let Some(DerivedSource::Union { left, right, .. }) =
            p.filters[0].derived.as_deref_mut().map(|d| &mut d.source)
        {
            set_for_update(left, timeout);
            set_for_update(right, timeout);
        }
    }
}

/// `SELECT * FROM <derived> ORDER BY ... OFFSET ... FETCH ...` (the ORDER BY terms must be result columns).
fn prepare_over_derived(db: &Database, s: &SessionState, d: Derived, end: &ast::QueryEnd) -> R<PreparedSelect> {
    let is_values = matches!(d.source, DerivedSource::Values(_));
    let n = d.columns.len();
    let mut columns = d.columns.clone();
    // SelectUnion.getCost / TableValueConstructor.preparePlan
    let wrapper_cost = match &d.source {
        DerivedSource::Union { left, right, .. } => left.plan.cost + right.plan.cost,
        DerivedSource::Values(rows) => {
            rows.iter().map(|r| r.iter().map(super::optimizer::cost).sum::<i32>() as f64).sum::<f64>()
                + rows.len() as f64
        }
        _ => 0.0,
    };
    let filters = vec![Filter::derived("", d)];
    let mut expressions: Vec<Ex> = (0..n).map(|i| Ex::Col { filter: 0, column: i, qual: Qual::default() }).collect();
    let mut sort = Vec::new();
    for o in &end.order {
        let mut param = None;
        let column = if let Some(ci) = &o.column_index {
            match ci {
                Expression::Parameter(n) => {
                    param = Some(*n);
                    0
                }
                Expression::Value(Value::Integer(i)) if *i >= 1 && (*i as usize) <= n => *i as usize - 1,
                Expression::Value(Value::Integer(i)) => {
                    return Err(DbException::get(message::ORDER_BY_NOT_IN_RESULT, &[&i.to_string()]));
                }
                _ => return Err(DbException::unsupported("ORDER BY ?")),
            }
        } else {
            let e = o.expression.as_ref().unwrap();
            let mut scope = Scope { db, filters: &filters, aggregates: None, session: Some(s) };
            match scope.resolve(e) {
                Ok(Ex::Col { column, .. }) => column,
                // Query.initExpression: any other expression is appended to the result as a hidden column
                Ok(ex) if is_values && !matches!(e, Expression::Column(_)) => {
                    let t = scope.type_of(&ex);
                    columns.push(ResultColumn::new(&crate::expression::sql::unenclosed(e), t));
                    expressions.push(ex);
                    expressions.len() - 1
                }
                _ => {
                    return Err(DbException::get(
                        message::ORDER_BY_NOT_IN_RESULT,
                        &[&crate::expression::sql::unenclosed(e)],
                    ));
                }
            }
        };
        sort.push(SortTerm { column, sort_type: o.sort_type, param });
    }
    let offset = match &end.offset {
        Some(e) => Some(Scope { db, filters: &[], aggregates: None, session: Some(s) }.resolve(e)?),
        None => None,
    };
    let fetch = match &end.fetch {
        Some(e) => Some(Scope { db, filters: &[], aggregates: None, session: Some(s) }.resolve(e)?),
        None => None,
    };
    if end.with_ties && end.order.is_empty() {
        return Err(DbException::get(message::WITH_TIES_WITHOUT_ORDER_BY, &[]));
    }
    Ok(PreparedSelect {
        filters,
        order: vec![0],
        expressions,
        columns,
        visible: n,
        condition: None,
        distinct: false,
        aggregates: Vec::new(),
        group_query: false,
        group_by: Vec::new(),
        having: None,
        sort,
        offset,
        fetch,
        for_update: end.for_update.is_some(),
        for_update_timeout: end.for_update.as_ref().map_or(-1, for_update_timeout),
        qualify: None,
        plan: PlanInfo {
            wrapper: true,
            cost: wrapper_cost,
            fetch_percent: end.fetch_percent,
            with_ties: end.with_ties,
            ..PlanInfo::default()
        },
    })
}

fn prepare_select(db: &Database, s: &SessionState, sel: &Select) -> R<PreparedSelect> {
    // Select.setForUpdate, as far as the parser knows the select (aggregates are checked once resolved)
    if sel.end.for_update.is_some()
        && (sel.distinct || sel.distinct_on.is_some() || sel.group_query || sel.group_by.is_some())
    {
        return Err(DbException::get(message::FOR_UPDATE_IS_NOT_ALLOWED_IN_DISTINCT_OR_GROUPED_SELECT, &[]));
    }
    let _level = SelectLevel::enter(&sel.windows);
    let mut filters = Vec::new();
    let mut joins: Vec<(Expression, Option<usize>)> = Vec::new();
    if sel.from.is_empty() {
        filters.push(Filter::dual());
    }
    for r in &sel.from {
        add_filters(db, s, r, &mut filters, &mut joins)?;
    }
    let mut aggregates = Vec::new();
    // select list (wildcards expanded)
    let mut exprs: Vec<Ex> = Vec::new();
    let mut columns: Vec<ResultColumn> = Vec::new();
    let mut source_exprs: Vec<Expression> = Vec::new();
    for e in &sel.expressions {
        if let Expression::Wildcard { schema, table, except } = e {
            // Wildcard.mapExceptColumns
            let mut skip_cols: Vec<(usize, usize)> = Vec::new();
            for c in except.iter().flatten() {
                // t.* EXCEPT: the columns are those of filter t only
                let ex = match table {
                    Some(t) => {
                        let fi = filters
                            .iter()
                            .position(|f| f.alias == *t && schema.as_ref().is_none_or(|sc| *sc == f.schema));
                        let found = fi.and_then(|fi| {
                            let f = &filters[fi];
                            if c.table.as_ref().is_some_and(|ct| *ct != f.alias) {
                                return None;
                            }
                            let names = filter_column_names(db, f);
                            names.iter().position(|n| Some(n) == c.column.as_ref()).map(|ci| (fi, ci))
                        });
                        match found {
                            Some((filter, column)) => Ex::Col { filter, column, qual: Qual::default() },
                            None => Ex::Const(Value::Null),
                        }
                    }
                    None => Scope { db, filters: &filters, aggregates: None, session: Some(s) }.resolve_column(c)?,
                };
                let name = crate::expression::sql::unenclosed(&Expression::Column(c.clone()));
                match ex {
                    Ex::Col { filter, column, .. } => {
                        if skip_cols.contains(&(filter, column)) {
                            return Err(DbException::get(message::DUPLICATE_COLUMN_NAME_1, &[&name]));
                        }
                        skip_cols.push((filter, column));
                    }
                    _ => return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[&name])),
                }
            }
            for (fi, f) in filters.iter().enumerate() {
                if table.as_ref().is_some_and(|t| *t != f.alias) || schema.as_ref().is_some_and(|sc| *sc != f.schema) {
                    continue;
                }
                // expandColumnList(filter, .., forAlias = false): the common join columns first, then the
                // filter's own columns but those
                let common =
                    table.is_none() && (!f.common_join_columns.is_empty() || !f.common_join_exclude.is_empty());
                if common {
                    let mut skip: Vec<usize> = f.common_join_exclude.clone();
                    for &(left, rf, rc) in &f.common_join_columns {
                        skip.push(left);
                        if f.common_join_exclude.contains(&rc) && rf == fi {
                            continue;
                        }
                        if skip_cols.contains(&(fi, left)) || skip_cols.contains(&(rf, rc)) {
                            continue;
                        }
                        let r = &filters[rf];
                        let (label, t) = match (&r.derived, r.table_id) {
                            (Some(d), _) => (d.columns[rc].label.clone(), d.columns[rc].type_info.clone()),
                            (None, Some(tid)) => {
                                let c = &db.table(tid).columns[rc];
                                (c.name.clone(), c.type_info.clone())
                            }
                            _ => continue,
                        };
                        let left_type = match (&f.derived, f.table_id) {
                            (Some(d), _) => d.columns[left].type_info.clone(),
                            (None, Some(tid)) => db.table(tid).columns[left].type_info.clone(),
                            _ => continue,
                        };
                        // expandColumnList: COALESCE of the two columns unless equal values are identical
                        if !(rf == fi && rc == left)
                            && !(has_total_ordering(left_type.value_type) && has_total_ordering(t.value_type))
                        {
                            let left_name = filter_column_names(db, f)[left].clone();
                            let column = |fl: &Filter, name: &str| {
                                Expression::Column(ExpressionColumn {
                                    schema: if !fl.has_alias && fl.table_id.is_some() {
                                        Some(fl.schema.clone())
                                    } else {
                                        None
                                    },
                                    table: Some(fl.alias.clone()),
                                    column: Some(name.to_string()),
                                    quoted: false,
                                })
                            };
                            exprs.push(Ex::Func(
                                FunctionKind::Coalesce,
                                vec![
                                    Ex::Col { filter: fi, column: left, qual: Qual::wildcard(f) },
                                    Ex::Col { filter: rf, column: rc, qual: Qual::wildcard(r) },
                                ],
                            ));
                            columns.push(ResultColumn::new(&left_name, left_type));
                            source_exprs.push(Expression::Alias {
                                expr: Box::new(Expression::Function {
                                    kind: FunctionKind::Coalesce,
                                    args: vec![column(f, &left_name), column(r, &label)],
                                }),
                                alias: left_name,
                                alias_column_name: true,
                            });
                            continue;
                        }
                        exprs.push(Ex::Col { filter: rf, column: rc, qual: Qual::wildcard(r) });
                        let mut rcol = ResultColumn::new(&label, t);
                        if let Some(tid) = r.table_id {
                            rcol.table_name = db.table(tid).name.clone();
                            rcol.schema_name = db.table(tid).schema.clone();
                            rcol.nullable = db.table(tid).columns[rc].nullable as i32;
                            rcol.identity = db.table(tid).columns[rc].is_identity();
                        }
                        columns.push(rcol);
                        source_exprs.push(Expression::Column(ExpressionColumn {
                            schema: None,
                            table: Some(r.alias.clone()),
                            column: Some(label),
                            quoted: false,
                        }));
                    }
                    let names = filter_column_names(db, f);
                    for (ci, name) in names.iter().enumerate() {
                        if skip.contains(&ci) || skip_cols.contains(&(fi, ci)) {
                            continue;
                        }
                        let (t, visible, table_name, nullable, identity) = match (&f.derived, f.table_id) {
                            (Some(d), _) => {
                                let c = &d.columns[ci];
                                let meta = matches!(d.source, DerivedSource::Meta(_));
                                (c.type_info.clone(), true, None, if meta { 1 } else { 2 }, false)
                            }
                            (None, Some(tid)) => {
                                let c = &db.table(tid).columns[ci];
                                (
                                    c.type_info.clone(),
                                    c.visible,
                                    Some(db.table(tid)),
                                    c.nullable as i32,
                                    c.is_identity(),
                                )
                            }
                            _ => continue,
                        };
                        if !visible {
                            continue;
                        }
                        exprs.push(Ex::Col { filter: fi, column: ci, qual: Qual::wildcard(f) });
                        let mut rcol = ResultColumn::new(name, t);
                        if let Some(tb) = table_name {
                            rcol.table_name = tb.name.clone();
                            rcol.schema_name = tb.schema.clone();
                        }
                        rcol.nullable = nullable;
                        rcol.identity = identity;
                        if let Some(d) = f.derived.as_deref().filter(|d| matches!(d.source, DerivedSource::Meta(_))) {
                            rcol.table_name = d.columns[ci].table_name.clone();
                            rcol.schema_name = d.columns[ci].schema_name.clone();
                        }
                        if let Some(t) = f.derived.as_deref().and_then(function_table_name) {
                            rcol.table_name = t.to_string();
                            rcol.schema_name = db.main_schema_name();
                            rcol.nullable = 1;
                        }
                        columns.push(rcol);
                        source_exprs.push(Expression::Column(ExpressionColumn {
                            schema: None,
                            table: Some(f.alias.clone()),
                            column: Some(name.clone()),
                            quoted: false,
                        }));
                    }
                    continue;
                }
                if let Some(d) = &f.derived {
                    for (ci, c) in d.columns.iter().enumerate() {
                        if skip_cols.contains(&(fi, ci)) {
                            continue;
                        }
                        exprs.push(Ex::Col { filter: fi, column: ci, qual: Qual::wildcard(f) });
                        if matches!(d.source, DerivedSource::Meta(_)) {
                            // an INFORMATION_SCHEMA table's column (MetaTable)
                            columns.push(c.clone());
                        } else if let Some(t) = function_table_name(d) {
                            // RangeTable / FunctionTable: the table of the main schema, its column nullable
                            let mut rc = ResultColumn::new(&c.label, c.type_info.clone());
                            rc.table_name = t.to_string();
                            rc.schema_name = db.main_schema_name();
                            rc.nullable = 1;
                            columns.push(rc);
                        } else {
                            columns.push(ResultColumn::new(&c.label, c.type_info.clone()));
                        }
                        source_exprs.push(Expression::Column(ExpressionColumn {
                            schema: None,
                            table: Some(f.alias.clone()),
                            column: Some(c.label.clone()),
                            quoted: false,
                        }));
                    }
                    continue;
                }
                let Some(tid) = f.table_id else { continue };
                let t = db.table(tid);
                for (ci, c) in t.columns.iter().enumerate() {
                    if !c.visible || skip_cols.contains(&(fi, ci)) {
                        continue;
                    }
                    exprs.push(Ex::Col { filter: fi, column: ci, qual: Qual::wildcard(f) });
                    let name = f.derived_names.as_ref().map_or(&c.name, |n| &n[ci]);
                    let mut rc = ResultColumn::new(name, c.type_info.clone());
                    rc.table_name = t.name.clone();
                    rc.schema_name = t.schema.clone();
                    // ExpressionColumn.getNullable
                    rc.nullable = c.nullable as i32;
                    // ExpressionColumn.isIdentity
                    rc.identity = c.is_identity();
                    columns.push(rc);
                    source_exprs.push(Expression::Column(ExpressionColumn {
                        schema: None,
                        table: Some(f.alias.clone()),
                        column: Some(name.clone()),
                        quoted: false,
                    }));
                }
            }
            continue;
        }
        let mut scope = Scope { db, filters: &filters, aggregates: Some(&mut aggregates), session: Some(s) };
        let ex = scope.resolve(e)?;
        let t = scope.type_of(&ex);
        let t = if let Ex::Agg { slot } = &ex { aggregates[*slot].type_info.clone() } else { t };
        let mut rcol = ResultColumn::new(&label_of(db, &filters, &aggregates, e, &ex, columns.len()), t);
        // ExpressionColumn.getTableName / getSchemaName / getColumnName / getNullable, through an Alias that does
        // not name the column
        if let Ex::Col { filter, column, .. } = &ex {
            // Alias.isIdentity: the column's, whatever the alias
            let column_or_alias = match e {
                Expression::Column(_) => true,
                Expression::Alias { expr, .. } => matches!(**expr, Expression::Column(_)),
                _ => false,
            };
            if let (true, Some(tid)) = (column_or_alias, filters.get(*filter).and_then(|f| f.table_id)) {
                rcol.identity = db.table(tid).columns.get(*column).is_some_and(|c| c.is_identity());
            }
            let plain = match e {
                Expression::Column(_) => true,
                Expression::Alias { expr, alias_column_name, .. } => {
                    !*alias_column_name && matches!(**expr, Expression::Column(_))
                }
                _ => false,
            };
            if let (true, Some(tid)) = (plain, filters.get(*filter).and_then(|f| f.table_id)) {
                let tb = db.table(tid);
                if let Some(c) = tb.columns.get(*column) {
                    rcol.table_name = tb.name.clone();
                    rcol.schema_name = tb.schema.clone();
                    rcol.column_name = c.name.clone();
                    rcol.nullable = c.nullable as i32;
                }
            } else if let (true, Some(d)) = (plain, filters.get(*filter).and_then(|f| f.derived.as_deref())) {
                // a column of an INFORMATION_SCHEMA table (MetaTable)
                if let (DerivedSource::Meta(_), Some(c)) = (&d.source, d.columns.get(*column)) {
                    rcol.table_name = c.table_name.clone();
                    rcol.schema_name = c.schema_name.clone();
                    rcol.column_name = c.column_name.clone();
                    rcol.nullable = c.nullable;
                }
                // RangeTable: the table SYSTEM_RANGE of the main schema, its column nullable
                if let (Some(t), Some(c)) = (function_table_name(d), d.columns.get(*column)) {
                    rcol.table_name = t.to_string();
                    rcol.schema_name = db.main_schema_name();
                    rcol.column_name = c.label.clone();
                    rcol.nullable = 1;
                }
            }
        }
        columns.push(rcol);
        exprs.push(ex);
        source_exprs.push(e.clone());
    }
    let visible = exprs.len();
    // Select.init: Constants.MAX_COLUMNS
    if visible > 16384 {
        return Err(DbException::get(message::TOO_MANY_COLUMNS_1, &["16384"]));
    }
    // conditions: inner join ON plus WHERE
    let mut condition_parts: Vec<Ex> = Vec::new();
    for (on, outer) in &joins {
        let ex = Scope { db, filters: &filters, aggregates: None, session: Some(s) }.resolve(on)?;
        match outer {
            None => condition_parts.push(ex),
            // TableFilter.prepare: the ON is `optimizeCondition`ed, a constant TRUE leaves none (plans print `1=1`)
            Some(i) => filters[*i].join_condition = optimize_condition(ex),
        }
    }
    if let Some(w) = &sel.condition {
        condition_parts.push(Scope { db, filters: &filters, aggregates: None, session: Some(s) }.resolve(w)?);
    }
    // Select.addCondition: each condition is ANDed in front of the ones before (`AND(new, old)`)
    let mut condition: Option<Ex> = None;
    for part in condition_parts {
        condition = Some(match condition.take() {
            None => part,
            Some(c) => Scope { db, filters: &filters, aggregates: None, session: Some(s) }.optimize_and_or(
                true,
                vec![part, c],
                AndOr::default(),
            )?,
        });
    }
    let condition = condition.and_then(optimize_condition);
    // GROUP BY: a select expression it equals, a select alias, or an expression over the filters (`Select.init`)
    let mut group_by = Vec::new();
    // `Select.groupIndex` / `groupByCopies`: the select expression each key stands for, and the select
    // expressions that equal it (copies of its value)
    let mut group_found: Vec<Option<usize>> = Vec::new();
    let mut group_copies: Vec<i32> = vec![-1; visible];
    let non_alias = |x: &Expression| -> Expression {
        match x {
            Expression::Alias { expr, .. } => (**expr).clone(),
            x => x.clone(),
        }
    };
    for g in sel.group_by.iter().flatten() {
        let mut scan_previous = false;
        let direct = source_exprs[..visible].iter().position(|x| non_alias(x) == *g);
        let source = direct.or_else(|| match g {
            Expression::Column(c) if c.table.is_none() && c.schema.is_none() => {
                let name = c.column.as_deref()?;
                if (Scope { db, filters: &filters, aggregates: None, session: Some(s) }).resolve(g).is_ok() {
                    return None;
                }
                scan_previous = true;
                source_exprs[..visible]
                    .iter()
                    .position(|x| matches!(x, Expression::Alias { alias, .. } if alias == name))
            }
            _ => None,
        });
        let ex = match source {
            Some(i) => exprs[i].clone(),
            None => Scope { db, filters: &filters, aggregates: None, session: Some(s) }.resolve(g)?,
        };
        // `mergeGroupByExpressions`
        let found = source.map(|mut index| {
            if group_copies[index] >= 0 {
                return group_copies[index] as usize;
            }
            if group_copies[index] == -2 {
                return index;
            }
            if scan_previous {
                if let Some(i) = (0..index).find(|&i| non_alias(&source_exprs[i]) == non_alias(&source_exprs[index])) {
                    index = i;
                }
            }
            for i in index + 1..visible {
                if non_alias(&source_exprs[i]) == non_alias(&source_exprs[index]) {
                    group_copies[i] = index as i32;
                }
            }
            group_copies[index] = -2;
            index
        });
        group_found.push(found);
        group_by.push(ex);
    }
    let mut group_expr = vec![false; visible];
    for i in group_found.iter().flatten() {
        group_expr[*i] = true;
    }
    if !group_copies.iter().any(|&c| c >= 0) {
        group_copies = vec![-1; visible];
    }
    let having = match &sel.having {
        Some(h) => {
            // HAVING also sees the select list's aliases (`SelectListColumnResolver`)
            // (a plain column is not substituted: an ungrouped one in HAVING is MUST_GROUP_BY_COLUMN_1)
            fn has_aggregate(e: &Expression) -> bool {
                matches!(e, Expression::Aggregate { .. }) || e.sub_expressions().into_iter().any(has_aggregate)
            }
            let aggregated: Vec<Expression> = source_exprs[..visible]
                .iter()
                .map(|x| match x {
                    Expression::Alias { expr, .. } if !has_aggregate(expr) => {
                        Expression::Alias { expr: expr.clone(), alias: String::new(), alias_column_name: false }
                    }
                    x => x.clone(),
                })
                .collect();
            let h = substitute_select_aliases(db, s, &filters, h, &aggregated);
            let mut scope = Scope { db, filters: &filters, aggregates: Some(&mut aggregates), session: Some(s) };
            match scope.resolve(&h) {
                Ok(h) => Some(h),
                // H2 resolves the alias of a non-aggregate select list expression (`SelectListColumnResolver`) to
                // a column without a value in the group: MUST_GROUP_BY_COLUMN_1 where the name is no column at all
                Err(e) if e.error_code == message::COLUMN_NOT_FOUND_1 => {
                    let name = e.message();
                    let hit = source_exprs[..visible].iter().find_map(|x| match x {
                        Expression::Alias { expr, alias, .. }
                            if !has_aggregate(expr) && name.contains(&format!("\"{alias}\"")) =>
                        {
                            Some(alias.clone())
                        }
                        _ => None,
                    });
                    return Err(match hit {
                        Some(alias) => DbException::get(message::MUST_GROUP_BY_COLUMN_1, &[&alias]),
                        None => e,
                    });
                }
                Err(e) => return Err(e),
            }
        }
        None => None,
    };
    let group_query = aggregates.iter().any(|a| a.window.is_none()) || sel.group_query || !group_by.is_empty();
    // Select.setForUpdate
    if sel.end.for_update.is_some() && (sel.distinct || sel.distinct_on.is_some() || group_query) {
        return Err(DbException::get(message::FOR_UPDATE_IS_NOT_ALLOWED_IN_DISTINCT_OR_GROUPED_SELECT, &[]));
    }
    let mut lazy_grouped: Vec<(Ex, String)> = Vec::new();
    let mut window_grouped: Option<String> = None;
    if group_query {
        let keys: Vec<String> = group_by.iter().map(|g| format!("{g:?}")).collect();
        for e in exprs.iter().chain(having.iter()) {
            collect_grouped(db, &filters, &aggregates, e, &keys, &mut lazy_grouped);
        }
    }
    // DISTINCT ON: select list columns, or hidden columns after them (`initExpression(.., false, ..)`)
    let mut distinct_on = None;
    if let Some(list) = &sel.distinct_on {
        let mut set = std::collections::BTreeSet::new();
        for e in list {
            let pos = source_exprs.iter().position(|x| {
                x == e
                    || matches!((x, e), (Expression::Alias { alias, .. }, Expression::Column(c))
                        if c.table.is_none() && c.column.as_deref() == Some(alias.as_str()))
                    || matches!(x, Expression::Alias { expr, .. } if **expr == *e)
            });
            let index = match pos {
                Some(p) => p,
                None => {
                    let mut scope =
                        Scope { db, filters: &filters, aggregates: Some(&mut aggregates), session: Some(s) };
                    let ex = scope.resolve(e)?;
                    let same = exprs.iter().position(|x| {
                        matches!((x, &ex), (Ex::Col { filter: a, column: b, .. }, Ex::Col { filter: c, column: d, .. })
                            if a == c && b == d)
                    });
                    match same {
                        Some(p) => p,
                        None => {
                            let t = scope.type_of(&ex);
                            columns.push(ResultColumn::new(
                                &label_of(db, &filters, &aggregates, e, &ex, columns.len()),
                                t,
                            ));
                            exprs.push(ex);
                            source_exprs.push(e.clone());
                            exprs.len() - 1
                        }
                    }
                }
            };
            set.insert(index);
        }
        distinct_on = Some(set.into_iter().collect::<Vec<_>>());
    }
    let any_distinct = sel.distinct || sel.distinct_on.is_some();
    // Select.init's expressionSQL: the select list without aliases
    let select_sql: Vec<String> = source_exprs[..visible]
        .iter()
        .map(|x| match x {
            Expression::Alias { expr, .. } => crate::expression::sql::unenclosed(expr),
            x => crate::expression::sql::unenclosed(x),
        })
        .collect();
    // ORDER BY
    let mut sort = Vec::new();
    for o in &sel.end.order {
        let mut param = None;
        let column = if let Some(ci) = &o.column_index {
            match ci {
                Expression::Parameter(n) => {
                    param = Some(*n);
                    0
                }
                Expression::Value(Value::Integer(i)) => {
                    let i = *i;
                    if i < 1 || i as usize > visible {
                        return Err(DbException::get(message::ORDER_BY_NOT_IN_RESULT, &[&i.to_string()]));
                    }
                    i as usize - 1
                }
                _ => return Err(DbException::unsupported("ORDER BY ?")),
            }
        } else {
            let e = o.expression.as_ref().unwrap();
            let pos = source_exprs[..visible]
                .iter()
                .position(|x| {
                    x == e
                    || matches!((x, e), (Expression::Alias { alias, .. }, Expression::Column(c))
                        if c.table.is_none() && c.column.as_deref() == Some(alias.as_str()))
                    || matches!(x, Expression::Alias { expr, .. } if **expr == *e)
                    // Query.initExpression: a bare column name matches a selected column of that name
                    || matches!((x, e), (Expression::Column(a), Expression::Column(c))
                        if c.table.is_none() && c.schema.is_none() && a.column == c.column)
                })
                .or_else(|| source_exprs[visible..].iter().position(|x| x == e).map(|p| p + visible));
            match pos {
                Some(p) => p,
                None => {
                    let mut scope =
                        Scope { db, filters: &filters, aggregates: Some(&mut aggregates), session: Some(s) };
                    let ex = scope.resolve(e)?;
                    let same = exprs.iter().position(|x| {
                        matches!((x, &ex), (Ex::Col { filter: a, column: b, .. }, Ex::Col { filter: c, column: d, .. })
                            if a == c && b == d)
                    });
                    match same {
                        Some(p) => p,
                        None => {
                            if any_distinct
                                && !db.mode.allow_unrelated_order_by_expressions_in_distinct_queries
                                && !(super::optimizer::deterministic(&ex) && check_order_other(e, &select_sql))
                            {
                                return Err(DbException::get(
                                    message::ORDER_BY_NOT_IN_RESULT,
                                    &[&crate::expression::sql::unenclosed(e)],
                                ));
                            }
                            let t = scope.type_of(&ex);
                            columns.push(ResultColumn::new(
                                &label_of(db, &filters, &aggregates, e, &ex, columns.len()),
                                t,
                            ));
                            exprs.push(ex);
                            source_exprs.push(e.clone());
                            exprs.len() - 1
                        }
                    }
                }
            }
        };
        sort.push(SortTerm { column, sort_type: o.sort_type, param });
    }
    // Query.cleanupOrder: constant ORDER BY terms are dropped
    // (an aliased constant is an Alias, which is not constant)
    sort.retain(|t| {
        let aliased = t.column < visible && matches!(source_exprs[t.column], Expression::Alias { .. });
        aliased || !is_const(&exprs[t.column])
    });
    let offset = match &sel.end.offset {
        Some(e) => Some(Scope { db, filters: &[], aggregates: None, session: Some(s) }.resolve(e)?),
        None => None,
    };
    let fetch = match &sel.end.fetch {
        Some(e) => Some(Scope { db, filters: &[], aggregates: None, session: Some(s) }.resolve(e)?),
        None => None,
    };
    if sel.end.with_ties && sel.end.order.is_empty() {
        return Err(DbException::get(message::WITH_TIES_WITHOUT_ORDER_BY, &[]));
    }
    // QUALIFY: resolved over the filters, then names of the select list (`SelectListColumnResolver`)
    let qualify = match &sel.qualify {
        Some(q) => {
            let q = substitute_select_aliases(db, s, &filters, q, &source_exprs[..visible]);
            let mut scope = Scope { db, filters: &filters, aggregates: Some(&mut aggregates), session: Some(s) };
            Some(scope.resolve(&q)?)
        }
        None => None,
    };
    if group_query {
        let keys: Vec<String> = group_by.iter().map(|g| format!("{g:?}")).collect();
        for e in exprs[visible..].iter().chain(qualify.iter()) {
            collect_grouped(db, &filters, &aggregates, e, &keys, &mut lazy_grouped);
        }
        // the window stage reads the window operations' columns before the select list
        let mut stage: Vec<(Ex, String)> = Vec::new();
        for a in aggregates.iter().filter(|a| a.window.is_some()) {
            for e in window_stage_parts(a) {
                collect_grouped(db, &filters, &aggregates, e, &keys, &mut stage);
            }
        }
        window_grouped = stage.into_iter().next().map(|(_, name)| name);
    }
    let aliases = source_exprs[..visible]
        .iter()
        .map(|e| match e {
            Expression::Alias { alias, .. } => Some(alias.clone()),
            _ => None,
        })
        .collect();
    let mut p = PreparedSelect {
        filters,
        order: Vec::new(),
        expressions: exprs,
        columns,
        visible,
        condition,
        distinct: sel.distinct,
        aggregates,
        group_query,
        group_by,
        having,
        sort,
        offset,
        fetch,
        for_update: sel.end.for_update.is_some(),
        for_update_timeout: sel.end.for_update.as_ref().map_or(-1, for_update_timeout),
        qualify,
        plan: PlanInfo {
            explicit_table: sel.explicit_table,
            no_from: sel.from.is_empty()
                // TableFilter.isNoFromClauseFilter: a lone DUAL without joins
                || matches!(&sel.from[..], [r] if r.joins.is_empty()
                    && match &r.primary {
                        TablePrimary::Dual => true,
                        TablePrimary::DualOrTable(t) => !is_existing_table(db, s, t),
                        _ => false,
                    }),
            aliases,
            fetch_percent: sel.end.fetch_percent,
            with_ties: sel.end.with_ties,
            distinct_on,
            lazy_grouped,
            window_grouped,
            group_found,
            group_copies,
            group_expr,
            ..PlanInfo::default()
        },
    };
    plan(db, &mut p, false);
    // Select.prepareExpressions: isQuickAggregateQuery
    if p.group_query && p.group_by.is_empty() && p.having.is_none() && p.condition.is_none() && p.filters.len() == 1 {
        p.plan.quick_aggregate = p.expressions.iter().all(|e| optimizable_aggregate(db, &p, e));
    }
    Ok(p)
}

/// A QUALIFY condition with the unqualified column names that are no column of the filters but name a select list
/// alias replaced by that alias' expression.
fn substitute_select_aliases(
    db: &Database,
    s: &SessionState,
    filters: &[Filter],
    e: &Expression,
    select: &[Expression],
) -> Expression {
    fn walk(e: &Expression, f: &mut dyn FnMut(&ExpressionColumn) -> Option<Expression>) -> Expression {
        match e {
            Expression::Column(c) => f(c).unwrap_or_else(|| e.clone()),
            Expression::Comparison { compare_type, left, right, when_operand } => Expression::Comparison {
                compare_type: *compare_type,
                left: Box::new(walk(left, f)),
                right: Box::new(walk(right, f)),
                when_operand: *when_operand,
            },
            Expression::AndOr { and, operands } => {
                Expression::AndOr { and: *and, operands: operands.iter().map(|x| walk(x, f)).collect() }
            }
            Expression::Not(x) => Expression::Not(Box::new(walk(x, f))),
            Expression::BinaryOperation { op, left, right } => {
                Expression::BinaryOperation { op: *op, left: Box::new(walk(left, f)), right: Box::new(walk(right, f)) }
            }
            Expression::IsNull { expr, not, when_operand } => {
                Expression::IsNull { expr: Box::new(walk(expr, f)), not: *not, when_operand: *when_operand }
            }
            Expression::In { left, not, when_operand, values } => Expression::In {
                left: Box::new(walk(left, f)),
                not: *not,
                when_operand: *when_operand,
                values: values.iter().map(|x| walk(x, f)).collect(),
            },
            Expression::Between { expr, not, when_operand, symmetric, low, high } => Expression::Between {
                expr: Box::new(walk(expr, f)),
                not: *not,
                when_operand: *when_operand,
                symmetric: *symmetric,
                low: Box::new(walk(low, f)),
                high: Box::new(walk(high, f)),
            },
            other => other.clone(),
        }
    }
    walk(e, &mut |c| {
        if c.table.is_some() || c.schema.is_some() {
            return None;
        }
        let name = c.column.as_deref()?;
        let probe = Expression::Column(c.clone());
        if (Scope { db, filters, aggregates: None, session: Some(s) }).resolve(&probe).is_ok() {
            return None;
        }
        select.iter().find_map(|x| match x {
            Expression::Alias { expr, alias, .. } if alias == name => Some((**expr).clone()),
            _ => None,
        })
    })
}

/// `isEverything(ExpressionVisitor.getOptimizableVisitor(table))` over a single-filter query.
fn optimizable_aggregate(db: &Database, p: &PreparedSelect, e: &Ex) -> bool {
    let f = &p.filters[0];
    let can_get_row_count = || match (&f.derived, f.table_id) {
        (None, _) => true,
        (Some(d), _) => match &d.source {
            DerivedSource::Range { .. } | DerivedSource::Values(_) => true,
            DerivedSource::Meta(m) => matches!(
                super::information_schema::name(*m),
                "INFORMATION_SCHEMA_CATALOG_NAME" | "COLLATIONS" | "SCHEMATA" | "IN_DOUBT" | "SESSIONS" | "USERS"
            ),
            DerivedSource::Query(_)
            | DerivedSource::Union { .. }
            | DerivedSource::Recursive { .. }
            | DerivedSource::WorkTable(_)
            | DerivedSource::ArrayTable { .. }
            | DerivedSource::CsvRead { .. }
            | DerivedSource::JavaTable { .. }
            | DerivedSource::DeltaTable { .. } => false,
        },
    };
    match e {
        Ex::Col { .. } | Ex::RowId { .. } | Ex::Outer { .. } => false,
        Ex::Agg { slot } => {
            let a = &p.aggregates[*slot];
            if a.window.is_some() {
                return false;
            }
            if a.filter.as_ref().is_some_and(|x| !optimizable_aggregate(db, p, x)) {
                return false;
            }
            match a.kind {
                AggregateType::Count => {
                    let not_null = match &a.arg {
                        Some(Ex::Col { filter: 0, column, .. }) => match f.table_id {
                            Some(t) => !db.table(t).columns[*column].nullable,
                            None => false,
                        },
                        _ => false,
                    };
                    !a.distinct && not_null && can_get_row_count()
                }
                AggregateType::CountAll => can_get_row_count(),
                // Aggregate.getMinMaxColumnIndex: an index whose first column is the argument
                // RangeTable: its RangeIndex serves MIN / MAX of X
                AggregateType::Min | AggregateType::Max
                    if matches!(f.derived.as_deref().map(|d| &d.source), Some(DerivedSource::Range { .. })) =>
                {
                    matches!(&a.arg, Some(Ex::Col { filter: 0, .. }))
                }
                AggregateType::Min | AggregateType::Max => match (&a.arg, f.table_id) {
                    (Some(Ex::Col { filter: 0, column, .. }), Some(t)) => db
                        .table(t)
                        .indexes
                        .iter()
                        .any(|i| {
                            // MVSpatialIndex can not get its first or last entry
                            !matches!(db.indexes[i].storage, IndexStorage::Spatial(_))
                                && db.indexes[i].columns.first().is_some_and(|c| c.column_id == *column)
                        }),
                    _ => false,
                },
                // AggregateDataEnvelope.getGeometryColumnIndex: a spatial index on the geometry column
                AggregateType::Envelope => match (&a.arg, f.table_id) {
                    (Some(Ex::Col { filter: 0, column, .. }), Some(t)) => {
                        db.table(t).columns[*column].type_info.value_type == vt::GEOMETRY
                            && db.table(t).indexes.iter().any(|i| {
                                matches!(db.indexes[i].storage, IndexStorage::Spatial(_))
                                    && db.indexes[i].columns.first().is_some_and(|c| c.column_id == *column)
                            })
                    }
                    _ => false,
                },
                _ => false,
            }
        }
        Ex::Subquery { query, .. } | Ex::Exists { query, .. } | Ex::Unique { query, .. } => query
            .expressions
            .iter()
            .chain(query.condition.iter())
            .chain(query.having.iter())
            .all(|x| !matches!(x, Ex::Col { .. } | Ex::RowId { .. }) && optimizable_aggregate(db, query, x)),
        Ex::InQuery { left, query, .. } => {
            optimizable_aggregate(db, p, left)
                && query.expressions.iter().chain(query.condition.iter()).all(|x| optimizable_aggregate(db, query, x))
        }
        _ => children(e).into_iter().all(|x| optimizable_aggregate(db, p, x)),
    }
}

// -------------------------------------------------------------------------------------------------------
// planning

/// The parts of a window operation in the order its group stage passes them to `updateAggregate`
/// (`AbstractAggregate` / `DataAnalysisOperation.updateGroupAggregates`): FILTER, the window (PARTITION BY,
/// ORDER BY, frame bounds), then the arguments and the aggregate's own ORDER BY.
fn window_group_parts(a: &AggDef) -> Vec<&Ex> {
    let Some(w) = &a.window else { return Vec::new() };
    let mut out: Vec<&Ex> = a.filter.iter().collect();
    out.extend(w.spec.partition_by.iter().flatten());
    out.extend(window_order_and_frame(&w.spec));
    out.extend(window_args(a));
    out
}

/// The parts of a window operation in the order its window stage reads them (`AbstractAggregate.updateAggregate`,
/// `updateOrderedAggregate`, `rememberExpressions`, `getWindowData`).
fn window_stage_parts(a: &AggDef) -> Vec<&Ex> {
    let Some(w) = &a.window else { return Vec::new() };
    let mut out: Vec<&Ex> = a.filter.iter().collect();
    if w.function.is_some() || w.spec.is_ordered() {
        out.extend(window_args(a));
        out.extend(window_order_and_frame(&w.spec));
        out.extend(w.spec.partition_by.iter().flatten());
    } else {
        out.extend(w.spec.partition_by.iter().flatten());
        out.extend(window_args(a));
    }
    out
}

fn window_order_and_frame(spec: &WindowSpec<Ex>) -> Vec<&Ex> {
    let mut out: Vec<&Ex> = spec.order_by.iter().flatten().map(|(x, _)| x).collect();
    if let Some(f) = &spec.frame {
        out.extend(f.starting.value.as_deref());
        out.extend(f.following.iter().filter_map(|b| b.value.as_deref()));
    }
    out
}

/// A window operation's arguments: the window function's, or the aggregate's argument, further arguments and
/// ORDER BY.
fn window_args(a: &AggDef) -> Vec<&Ex> {
    match a.window.as_deref().and_then(|w| w.function.as_ref()) {
        Some(f) => f.args.iter().collect(),
        None => a.arg.iter().chain(a.extra.iter()).chain(a.order.iter().map(|(x, _)| x)).collect(),
    }
}

/// The columns of a group query's expression outside GROUP BY expressions and aggregates (checked per group
/// while the rows are grouped, as `ExpressionColumn.updateAggregate` does). A window operation's own parts
/// count too: the group stage updates them as well (`DataAnalysisOperation.updateAggregate` in a window query).
fn collect_grouped(
    db: &Database,
    filters: &[Filter],
    aggregates: &[AggDef],
    e: &Ex,
    keys: &[String],
    out: &mut Vec<(Ex, String)>,
) {
    if keys.iter().any(|k| *k == format!("{e:?}")) {
        return;
    }
    let name = match e {
        Ex::Agg { slot } => {
            for c in window_group_parts(&aggregates[*slot]) {
                collect_grouped(db, filters, aggregates, c, keys, out);
            }
            return;
        }
        // getTraceSQL(): with its qualifier, quoted only when required (`DbException.translate` quotes it)
        Ex::Col { .. } | Ex::RowId { .. } => {
            let level = crate::command::plan::Level { filters, aggregates };
            crate::command::plan::Sql::new(db).ex(&[level], e, ops::sql_flags::TRACE)
        }
        _ => {
            for c in children(e) {
                collect_grouped(db, filters, aggregates, c, keys, out);
            }
            return;
        }
    };
    let key = format!("{e:?}");
    if !out.iter().any(|(x, _)| format!("{x:?}") == key) {
        out.push((e.clone(), name));
    }
}

/// `SessionLocal.areEqual` for the group check: NULL equals NULL.
fn group_values_equal(a: &Value, b: &Value) -> bool {
    if a.is_null() || b.is_null() {
        return a.is_null() && b.is_null();
    }
    ops::compare(a, b).map(|o| o == std::cmp::Ordering::Equal).unwrap_or(false)
}

/// The direct subexpressions of an expression.
pub(crate) fn children(e: &Ex) -> Vec<&Ex> {
    let mut out = Vec::new();
    match e {
        Ex::Neg(x)
        | Ex::Not(x)
        | Ex::IsNull(x, _)
        | Ex::BoolTest(x, _, _)
        | Ex::Cast(x, _)
        | Ex::DomainCast(x, _, _) => out.push(&**x),
        Ex::Bin(_, a, b) | Ex::Cmp(_, a, b) | Ex::IntervalOp(_, a, b, _) | Ex::NumOp(_, a, b, _) => {
            out.extend([&**a, &**b])
        }
        Ex::Concat(l)
        | Ex::And(l, _)
        | Ex::Or(l, _)
        | Ex::Func(_, l)
        | Ex::Call(_, l, _)
        | Ex::Row(l)
        | Ex::Array(l, _) => out.extend(l.iter()),
        Ex::ArrayElement(a, i, _) => out.extend([&**a, &**i]),
        Ex::Field(a, ..) => out.push(&**a),
        Ex::ArraySet(old, idx, v) => {
            out.push(&**old);
            out.extend(idx.iter());
            out.push(&**v);
        }
        Ex::RowAssign { row, .. } => out.extend(row.as_deref()),
        Ex::InQuery { left, .. } => out.push(&**left),
        Ex::Like { left, right, escape, .. } => {
            out.extend([&**left, &**right]);
            out.extend(escape.as_deref());
        }
        Ex::Between { expr, low, high, .. } => out.extend([&**expr, &**low, &**high]),
        Ex::InList { left, values, .. } => {
            out.push(&**left);
            out.extend(values.iter());
        }
        Ex::InArray { left, right, .. } => out.extend([&**left, &**right]),
        Ex::WhenOperand(x) | Ex::TypePred(x, _, _) => out.push(&**x),
        Ex::SearchedCase(w, e, _) => {
            for (a, b) in w {
                out.extend([a, b]);
            }
            out.extend(e.as_deref());
        }
        Ex::SimpleCase(o, w, e, _) => {
            out.push(&**o);
            for (a, b) in w {
                out.extend(a.iter());
                out.push(b);
            }
            out.extend(e.as_deref());
        }
        _ => {}
    }
    out
}

/// The filters an expression reads.
fn filters_of(e: &Ex, out: &mut Vec<usize>) {
    outer_refs(e, 0, &mut |filter| {
        if !out.contains(&filter) {
            out.push(filter);
        }
    });
}

/// The filters of the query level `depth` levels out that an expression reads: its own columns at depth 0,
/// and the correlated columns of its subqueries (`Ex::Outer` pointing back to that level).
fn outer_refs(e: &Ex, depth: usize, f: &mut dyn FnMut(usize)) {
    visit(e, &mut |x| match x {
        Ex::Col { filter, .. } | Ex::RowId { filter, .. } if depth == 0 => f(*filter),
        Ex::Outer { depth: d, filter, .. } if *d == depth && depth > 0 => f(*filter),
        Ex::Subquery { query, .. }
        | Ex::Exists { query, .. }
        | Ex::Unique { query, .. }
        | Ex::InQuery { query, .. } => query_outer_refs(query, depth + 1, f),
        _ => {}
    });
}

fn query_outer_refs(q: &PreparedSelect, depth: usize, f: &mut dyn FnMut(usize)) {
    for e in q.expressions.iter().chain(q.condition.iter()).chain(q.having.iter()).chain(q.group_by.iter()) {
        outer_refs(e, depth, f);
    }
    for a in &q.aggregates {
        for e in a.arg.iter().chain(a.filter.iter()).chain(a.order.iter().map(|(x, _)| x)) {
            outer_refs(e, depth, f);
        }
        if let Some(w) = &a.window {
            let parts = w
                .function
                .iter()
                .flat_map(|x| x.args.iter())
                .chain(w.spec.partition_by.iter().flatten())
                .chain(w.spec.order_by.iter().flatten().map(|(x, _)| x));
            for e in parts {
                outer_refs(e, depth, f);
            }
        }
    }
    if let Some(e) = &q.qualify {
        outer_refs(e, depth, f);
    }
    for fl in &q.filters {
        if let Some(j) = &fl.join_condition {
            outer_refs(j, depth, f);
        }
        if let Some(d) = &fl.derived {
            match &d.source {
                DerivedSource::Query(sub) => query_outer_refs(sub, depth + 1, f),
                DerivedSource::Recursive { anchor, step, .. } => {
                    query_outer_refs(anchor, depth + 1, f);
                    query_outer_refs(step, depth + 1, f);
                }
                DerivedSource::Union { left, right, .. } => {
                    query_outer_refs(left, depth + 1, f);
                    query_outer_refs(right, depth + 1, f);
                }
                _ => {}
            }
        }
    }
}

/// Visits an expression and its subexpressions.
pub(crate) fn visit(e: &Ex, f: &mut dyn FnMut(&Ex)) {
    f(e);
    match e {
        Ex::Neg(x)
        | Ex::Not(x)
        | Ex::IsNull(x, _)
        | Ex::BoolTest(x, _, _)
        | Ex::Cast(x, _)
        | Ex::DomainCast(x, _, _) => visit(x, f),
        Ex::Bin(_, a, b) | Ex::Cmp(_, a, b) | Ex::IntervalOp(_, a, b, _) | Ex::NumOp(_, a, b, _) => {
            visit(a, f);
            visit(b, f);
        }
        Ex::Concat(l)
        | Ex::And(l, _)
        | Ex::Or(l, _)
        | Ex::Func(_, l)
        | Ex::Call(_, l, _)
        | Ex::Row(l)
        | Ex::Array(l, _) => l.iter().for_each(|x| visit(x, f)),
        Ex::ArrayElement(a, i, _) => {
            visit(a, f);
            visit(i, f);
        }
        Ex::Field(a, ..) => visit(a, f),
        Ex::ArraySet(old, idx, v) => {
            visit(old, f);
            idx.iter().for_each(|x| visit(x, f));
            visit(v, f);
        }
        Ex::RowAssign { row: Some(r), .. } => visit(r, f),
        Ex::InQuery { left, .. } => visit(left, f),
        Ex::Like { left, right, escape, .. } => {
            visit(left, f);
            visit(right, f);
            if let Some(x) = escape {
                visit(x, f);
            }
        }
        Ex::Between { expr, low, high, .. } => {
            visit(expr, f);
            visit(low, f);
            visit(high, f);
        }
        Ex::InList { left, values, .. } => {
            visit(left, f);
            values.iter().for_each(|x| visit(x, f));
        }
        Ex::InArray { left, right, .. } => {
            visit(left, f);
            visit(right, f);
        }
        Ex::WhenOperand(x) | Ex::TypePred(x, _, _) => visit(x, f),
        Ex::SearchedCase(w, e, _) => {
            for (a, b) in w {
                visit(a, f);
                visit(b, f);
            }
            if let Some(x) = e {
                visit(x, f);
            }
        }
        Ex::SimpleCase(o, w, e, _) => {
            visit(o, f);
            for (a, b) in w {
                a.iter().for_each(|x| visit(x, f));
                visit(b, f);
            }
            if let Some(x) = e {
                visit(x, f);
            }
        }
        _ => {}
    }
}

/// Whether an expression reads none of the given filter (`getNotFromResolverVisitor`).
fn not_from(e: &Ex, filter: usize) -> bool {
    let mut fs = Vec::new();
    filters_of(e, &mut fs);
    let mut agg = false;
    visit(e, &mut |x| {
        if matches!(x, Ex::Agg { .. }) {
            agg = true;
        }
    });
    !agg && !fs.contains(&filter)
}

fn reversed(t: CompareType) -> CompareType {
    match t {
        CompareType::Bigger => CompareType::Smaller,
        CompareType::BiggerEqual => CompareType::SmallerEqual,
        CompareType::Smaller => CompareType::Bigger,
        CompareType::SmallerEqual => CompareType::BiggerEqual,
        other => other,
    }
}

/// `TypeInfo.haveSameOrdering(columnType, higherType)` for the column/value pairs of the corpus.
fn same_ordering(col: &TypeInfo, other: &TypeInfo) -> bool {
    // TypeInfo.haveSameOrdering(colType, TypeInfo.getHigherType(colType, other))
    let higher = ops::higher_order(col.value_type, other.value_type);
    ops::have_same_ordering(col.value_type, higher)
}

/// `DataType.hasTotalOrdering`: equal values of the type are identical.
fn has_total_ordering(t: i32) -> bool {
    matches!(
        t,
        vt::BOOLEAN
            | vt::TINYINT
            | vt::SMALLINT
            | vt::INTEGER
            | vt::BIGINT
            | vt::DOUBLE
            | vt::REAL
            | vt::TIME
            | vt::DATE
            | vt::TIMESTAMP
            | vt::VARBINARY
            | vt::JAVA_OBJECT
            | vt::UUID
            | vt::GEOMETRY
            | vt::ENUM
            | vt::BINARY
    ) || (vt::INTERVAL_YEAR..=vt::INTERVAL_MINUTE_TO_SECOND).contains(&t)
}

/// `Expression.createIndexConditions(session, filter)`.
fn create_index_conditions(db: &Database, filters: &[Filter], e: &Ex, filter: usize, out: &mut Vec<IndexCondition>) {
    let scope = Scope { db, filters, aggregates: None, session: None };
    let column_of = |x: &Ex| match x {
        Ex::Col { filter: f, column, .. } if *f == filter => Some(*column),
        // `_ROWID_`: the column with id -1; the condition shows in the plan, counts in the cost and makes no mask
        Ex::RowId { filter: f, .. } if *f == filter && filters[filter].table_id.is_some() => Some(ROWID),
        _ => None,
    };
    match e {
        Ex::And(list, shape) => {
            for x in list.iter().chain(shape.added.iter()) {
                create_index_conditions(db, filters, x, filter, out);
            }
        }
        // Comparison.createIndexConditions(filter, ExpressionList, ExpressionList / ValueExpression)
        Ex::Cmp(t, left, right)
            if matches!((&**left, &**right), (Ex::Row(_), Ex::Row(_)) | (Ex::Row(_), Ex::Const(_))) =>
        {
            let a = match &**left {
                Ex::Row(a) => a,
                _ => unreachable!(),
            };
            let pairs: Vec<(Ex, Ex)> = match &**right {
                Ex::Row(b) if b.len() == a.len() && !a.is_empty() => a.iter().cloned().zip(b.iter().cloned()).collect(),
                Ex::Const(v) if a.len() == 1 => vec![(a[0].clone(), Ex::Const(v.clone()))],
                _ => return,
            };
            let mut t = *t;
            let mut c = pairs.len();
            if !matches!(t, CompareType::Equal | CompareType::EqualNullSafe) {
                if c > 1 {
                    t = match t {
                        CompareType::Bigger => CompareType::BiggerEqual,
                        CompareType::Smaller => CompareType::SmallerEqual,
                        t => t,
                    };
                }
                c = 1;
            }
            for (x, y) in pairs.into_iter().take(c) {
                create_index_conditions(db, filters, &Ex::Cmp(t, Box::new(x), Box::new(y)), filter, out);
            }
        }
        // BetweenPredicate.createIndexConditions
        Ex::Between { expr, not: false, symmetric: false, low, high } => {
            let le = |a: &Ex, b: &Ex| Ex::Cmp(CompareType::SmallerEqual, Box::new(a.clone()), Box::new(b.clone()));
            create_index_conditions(db, filters, &le(low, expr), filter, out);
            create_index_conditions(db, filters, &le(expr, high), filter, out);
        }
        // NullPredicate.createIndexConditions over a row value
        Ex::IsNull(x, false) if matches!(&**x, Ex::Row(_)) => {
            let Ex::Row(items) = &**x else { unreachable!() };
            for item in items {
                if let Some(c) = column_of(item) {
                    out.push(IndexCondition {
                        column: c,
                        compare: IndexCompare::Cmp(CompareType::EqualNullSafe, Ex::Const(Value::Null)),
                    });
                }
            }
        }
        Ex::InQuery { left, not: false, query, correlated: false, all: false, compare: CompareType::Equal } => {
            if let Some(c) = column_of(left) {
                let qt = query.columns[0].type_info.clone();
                let ct = scope.type_of(left);
                // ... and DataType.hasTotalOrdering(leftType) or the same value type
                if same_ordering(&ct, &qt) && (has_total_ordering(ct.value_type) || ct.value_type == qt.value_type) {
                    out.push(IndexCondition { column: c, compare: IndexCompare::InQuery(query.clone()) });
                }
            }
        }
        Ex::Cmp(t, left, right) => {
            let (l, r) = (column_of(left), column_of(right));
            if l.is_some() == r.is_some() {
                return;
            }
            if matches!(t, CompareType::NotEqual | CompareType::NotEqualNullSafe) {
                return;
            }
            if let Some(c) = l {
                if not_from(right, filter) && same_ordering(&scope.type_of(left), &scope.type_of(right)) {
                    out.push(IndexCondition { column: c, compare: IndexCompare::Cmp(*t, (**right).clone()) });
                }
            } else if let Some(c) = r {
                if not_from(left, filter) && same_ordering(&scope.type_of(right), &scope.type_of(left)) {
                    out.push(IndexCondition { column: c, compare: IndexCompare::Cmp(reversed(*t), (**left).clone()) });
                }
            }
        }
        // ValueExpression.createIndexConditions
        Ex::Const(Value::Boolean(false)) => {
            out.push(IndexCondition { column: usize::MAX, compare: IndexCompare::False });
        }
        // ExpressionColumn.createIndexConditions: a BOOLEAN column is `column = TRUE`
        Ex::Col { filter: f, column, .. } if *f == filter && scope.type_of(e).value_type == vt::BOOLEAN => {
            out.push(IndexCondition {
                column: *column,
                compare: IndexCompare::Cmp(CompareType::Equal, Ex::Const(Value::Boolean(true))),
            });
        }
        // BooleanTest.createIndexConditions
        Ex::BoolTest(x, not, value) => {
            if let Some(c) = column_of(x) {
                if scope.type_of(x).value_type == vt::BOOLEAN {
                    if *not {
                        let nullable = filters[filter].table_id.is_some_and(|t| db.table(t).columns[c].nullable);
                        if value.is_none() && nullable {
                            out.push(IndexCondition {
                                column: c,
                                compare: IndexCompare::InList(vec![
                                    Ex::Const(Value::Boolean(false)),
                                    Ex::Const(Value::Boolean(true)),
                                ]),
                            });
                        }
                    } else {
                        let v = match value {
                            None => super::optimizer::unknown(),
                            Some(b) => Ex::Const(Value::Boolean(*b)),
                        };
                        out.push(IndexCondition {
                            column: c,
                            compare: IndexCompare::Cmp(CompareType::EqualNullSafe, v),
                        });
                    }
                }
            }
        }
        Ex::IsNull(x, false) => {
            if let Some(c) = column_of(x) {
                out.push(IndexCondition {
                    column: c,
                    compare: IndexCompare::Cmp(CompareType::EqualNullSafe, Ex::Const(Value::Null)),
                });
            }
        }
        // ConditionIn.createIndexConditions of a row on the left: the compound condition first (TableFilter.prepare
        // drops it without a matching index), then one per column
        Ex::InList { left, not: false, values } if matches!(&**left, Ex::Row(_)) && filters[filter].table_id.is_some() => {
            let Ex::Row(items) = &**left else { return };
            let cols: Vec<Option<usize>> = items.iter().map(&column_of).collect();
            if values.iter().all(|v| not_from(v, filter)) && cols.iter().all(|c| c.is_some_and(|c| c != ROWID)) {
                let cols: Vec<usize> = cols.iter().flatten().copied().collect();
                out.push(IndexCondition { column: cols[0], compare: IndexCompare::InRows(cols, values.clone()) });
            }
            let width = items.len();
            for (i, c) in cols.iter().enumerate() {
                let Some(c) = *c else { continue };
                let mut sub = Vec::with_capacity(values.len());
                for row in values {
                    match row {
                        Ex::Row(r) if r.len() == width => sub.push(r[i].clone()),
                        Ex::Const(Value::Row(r)) if r.len() == width => sub.push(Ex::Const(r[i].clone())),
                        _ => return,
                    }
                }
                let ct = scope.type_of(&items[i]);
                if sub.iter().all(|v| not_from(v, filter) && same_ordering(&ct, &scope.type_of(v))) {
                    out.push(IndexCondition { column: c, compare: IndexCompare::InList(sub) });
                }
            }
        }
        Ex::InList { left, not: false, values } => {
            if let Some(c) = column_of(left) {
                let ct = scope.type_of(left);
                if values.iter().all(|v| not_from(v, filter) && same_ordering(&ct, &scope.type_of(v))) {
                    out.push(IndexCondition { column: c, compare: IndexCompare::InList(values.clone()) });
                }
            }
        }
        // ConditionInArray.createIndexConditions
        Ex::InArray { left, right, all: false, compare_type: CompareType::Equal } => {
            let Some(c) = column_of(left) else { return };
            let ct = scope.type_of(left);
            match &**right {
                Ex::Const(r) | Ex::Typed(r, _) => {
                    if let Value::Array(values) = r {
                        if values.is_empty() {
                            out.push(IndexCondition { column: usize::MAX, compare: IndexCompare::False });
                        } else {
                            let mut t = ct.clone();
                            for v in values {
                                t = TypeInfo::higher(&t, &ops::type_of(v)).unwrap_or(t);
                            }
                            if same_ordering(&ct, &t) {
                                let list = values.iter().map(|v| Ex::Const(v.clone())).collect();
                                out.push(IndexCondition { column: c, compare: IndexCompare::InList(list) });
                            }
                        }
                    }
                }
                Ex::Param(_) => {
                    out.push(IndexCondition { column: c, compare: IndexCompare::InArray((**right).clone()) });
                }
                r if not_from(r, filter) => {
                    let at = scope.type_of(r);
                    if at.value_type == vt::ARRAY {
                        let higher = TypeInfo::higher(&ct, &at.component()).unwrap_or(ct.clone());
                        if same_ordering(&ct, &higher) {
                            out.push(IndexCondition { column: c, compare: IndexCompare::InArray(r.clone()) });
                        }
                    }
                }
                _ => {}
            }
        }
        Ex::Like { left, right, escape, not: false, kind: LikeType::Like } => {
            let Some(c) = column_of(left) else { return };
            if !scope.type_of(left).is_character_string() {
                return;
            }
            // constant patterns, and parameters that have a value (CompareLike.optimize: Parameter.isValueSet)
            let pattern = match &**right {
                Ex::Const(Value::Varchar(p)) => p.clone(),
                Ex::Param(i) => match PREPARE_PARAMS.with(|p| p.borrow().as_ref().and_then(|v| v.get(*i).cloned())) {
                    Some(Value::Varchar(p)) => p,
                    _ => return,
                },
                _ => return,
            };
            let p = &pattern;
            let esc = match escape.as_deref() {
                None => crate::engine::db_settings::current().default_escape,
                Some(Ex::Const(Value::Varchar(e))) => e.chars().next(),
                _ => return,
            };
            let Some((begin, whole)) = like_prefix(p, esc) else { return };
            if whole {
                out.push(IndexCondition {
                    column: c,
                    compare: IndexCompare::Cmp(CompareType::Equal, Ex::Const(Value::Varchar(begin))),
                });
            } else if !begin.is_empty() {
                out.push(IndexCondition {
                    column: c,
                    compare: IndexCompare::Cmp(CompareType::BiggerEqual, Ex::Const(Value::Varchar(begin.clone()))),
                });
                let mut u: Vec<u16> = begin.encode_utf16().collect();
                let last = u.pop().unwrap();
                u.push(last + 1);
                out.push(IndexCondition {
                    column: c,
                    compare: IndexCompare::Cmp(
                        CompareType::Smaller,
                        Ex::Const(Value::Varchar(String::from_utf16_lossy(&u))),
                    ),
                });
            }
        }
        _ => {}
    }
}

/// The literal prefix of a LIKE pattern and whether it is the whole pattern (`CompareLike.initPattern`).
fn like_prefix(p: &str, esc: Option<char>) -> Option<(String, bool)> {
    let mut begin = String::new();
    let mut chars = p.chars();
    let mut whole = true;
    let mut first = true;
    while let Some(c) = chars.next() {
        if Some(c) == esc {
            begin.push(chars.next()?);
        } else if c == '%' || c == '_' {
            if first {
                return None;
            }
            whole = false;
            break;
        } else {
            begin.push(c);
        }
        first = false;
    }
    if begin.is_empty() && whole {
        return None;
    }
    Some((begin, whole))
}

/// `Index.getCostRangeIndex` for one index of a table (`None`: the scan index over all columns).
fn cost_range_index(
    db: &Database,
    table_id: i32,
    index: Option<i32>,
    masks: Option<&[i32]>,
    row_count: i64,
    sort: Option<&[(usize, i32)]>,
    all_columns: &[usize],
) -> i64 {
    let table = db.table(table_id);
    let (columns, unique_column_count, is_scan, index_columns): (Vec<usize>, usize, bool, Vec<(usize, i32)>) =
        match index {
            None => ((0..table.columns.len()).collect(), 0, true, Vec::new()),
            Some(i) => {
                let idx = &db.indexes[&i];
                let is_scan = matches!(idx.storage, IndexStorage::Delegate | IndexStorage::Spatial(_));
                let cols: Vec<usize> = idx.columns.iter().map(|c| c.column_id).collect();
                (
                    cols,
                    idx.unique_column_count,
                    is_scan,
                    idx.columns.iter().map(|c| (c.column_id, c.sort_type)).collect(),
                )
            }
        };
    let row_count = row_count + 1000;
    let mut total_selectivity: i64 = 0;
    let mut rows_cost = row_count;
    if let Some(masks) = masks {
        let len = columns.len();
        let mut i = 0;
        let mut try_additional = false;
        while i < len {
            let column = columns[i];
            i += 1;
            let mask = masks[column];
            if mask & EQUALITY == EQUALITY {
                if i > 0 && i == unique_column_count {
                    rows_cost = 3;
                    break;
                }
                let sel = match table.columns[column].selectivity {
                    0 => 50,
                    s => s as i64,
                };
                total_selectivity = 100 - ((100 - total_selectivity) * (100 - sel) / 100);
                let mut distinct_rows = row_count * total_selectivity / 100;
                if distinct_rows <= 0 {
                    distinct_rows = 1;
                }
                rows_cost = 2 + (row_count / distinct_rows).max(1);
            } else if mask & RANGE == RANGE {
                rows_cost = 2 + rows_cost / 4;
                try_additional = true;
                break;
            } else if mask & START == START {
                rows_cost = 2 + rows_cost / 3;
                try_additional = true;
                break;
            } else if mask & END == END {
                rows_cost /= 3;
                try_additional = true;
                break;
            } else if mask & SPATIAL_INTERSECTS == SPATIAL_INTERSECTS {
                rows_cost = 2 + rows_cost / 4;
                try_additional = true;
                break;
            } else {
                if mask == 0 {
                    i -= 1;
                }
                break;
            }
        }
        if try_additional {
            while i < len && masks[columns[i]] != 0 {
                i += 1;
                rows_cost -= 1;
            }
        }
        rows_cost += (len - i) as i64;
    }
    let mut sorting_cost = 0;
    if let Some(sort) = sort {
        sorting_cost = 100 + row_count / 10;
        if !is_scan {
            let mut matches = true;
            let mut covering = 0;
            for (i, (col, st)) in sort.iter().enumerate() {
                if i >= index_columns.len() {
                    break;
                }
                if *col == usize::MAX || index_columns[i].0 != *col || index_columns[i].1 != *st {
                    matches = false;
                    break;
                }
                covering += 1;
            }
            if matches {
                sorting_cost = 100 - covering;
            }
        }
    }
    let needs_scan_index = if !is_scan {
        let main = table.primary.main_index_column;
        all_columns.iter().any(|c| Some(*c) != main && !columns.contains(c))
    } else {
        true
    };
    if is_scan {
        rows_cost + sorting_cost + 20
    } else if needs_scan_index {
        rows_cost + rows_cost + sorting_cost + 20
    } else {
        rows_cost + sorting_cost + columns.len() as i64
    }
}

/// The columns of a filter the query reads (`AllColumnsForPlan`).
fn all_columns(p: &PreparedSelect, filter: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut add = |e: &Ex| {
        visit(e, &mut |x| {
            if let Ex::Col { filter: f, column, .. } = x {
                if *f == filter && !out.contains(column) {
                    out.push(*column);
                }
            }
        })
    };
    for e in &p.expressions {
        add(e);
    }
    if let Some(c) = &p.condition {
        add(c);
    }
    for f in &p.filters {
        if let Some(j) = &f.join_condition {
            add(j);
        }
    }
    for a in &p.aggregates {
        if let Some(x) = &a.arg {
            add(x);
        }
    }
    out
}

fn row_count_max(db: &Database, table_id: i32) -> i64 {
    db.store.store().size_of(db.table(table_id).primary.map).unwrap_or(0)
}

fn index_size_max(db: &Database, index_id: i32) -> i64 {
    match db.indexes[&index_id].storage {
        IndexStorage::Secondary(m) => db.store.store().size_of(m).unwrap_or(0),
                IndexStorage::Spatial(m) => db.store.store().size_of(m).unwrap_or(0),
        IndexStorage::Delegate => 0,
    }
}

/// `TableFilter.getBestPlanItem`: (cost, index) of one filter at a position of the join order.
#[allow(clippy::too_many_arguments)]
fn best_plan_item(
    db: &Database,
    p: &PreparedSelect,
    filter: usize,
    conditions: &[IndexCondition],
    evaluatable: &[bool],
    position: usize,
    dml: bool,
    view_costs: &ViewCosts,
) -> (f64, Option<i32>) {
    let f = &p.filters[filter];
    let Some(table_id) = f.table_id else {
        return match view_plan_cost(db, p, filter, conditions, evaluatable, position, dml, view_costs) {
            Some(cost) => (cost, None),
            None => (1.0, None),
        };
    };
    let table = db.table(table_id);
    let row_count = row_count_max(db, table_id);
    let sort: Option<Vec<(usize, i32)>> = if p.sort.is_empty() {
        None
    } else {
        Some(
            p.sort
                .iter()
                .map(|t| {
                    let col = match &p.expressions[t.column] {
                        Ex::Col { filter: fi, column, .. } if *fi == filter => *column,
                        _ => usize::MAX,
                    };
                    // getSortTypesWithNullOrdering
                    let mut st = t.sort_type;
                    if st & (sort_order::NULLS_FIRST | sort_order::NULLS_LAST) == 0 {
                        st |= db.explicit_null_ordering(st & sort_order::DESCENDING != 0);
                    }
                    (col, st)
                })
                .collect(),
        )
    };
    let cols = if dml { Vec::new() } else { all_columns(p, filter) };
    let usable = conditions.iter().filter(|c| {
        c.expressions().iter().all(|e| {
            let mut fs = Vec::new();
            filters_of(e, &mut fs);
            fs.iter().all(|x| evaluatable[*x])
        })
    });
    let mut item1: Option<(f64, Option<i32>)> = None;
    if conditions.is_empty() {
        let cost = 10.0 * cost_range_index(db, table_id, None, None, row_count, sort.as_deref(), &cols) as f64;
        item1 = Some((cost, None));
    }
    // an always-false condition leaves the indexes without masks
    let mut masks = Some(vec![0; table.columns.len()]);
    for c in usable {
        match (&c.compare, masks.as_mut()) {
            (IndexCompare::False, _) => {
                masks = None;
                break;
            }
            // TableFilter.getBestPlanItem: `if (id >= 0) masks[id] |= ...`
            (_, Some(_)) if c.column == ROWID => {}
            (IndexCompare::InRows(cols, _), Some(m)) => {
                for &col in cols {
                    m[col] |= c.mask();
                }
            }
            (_, Some(m)) => m[c.column] |= c.mask(),
            (_, None) => {}
        }
    }
    let mut best = (10.0 * cost_range_index(db, table_id, None, None, row_count, None, &cols) as f64, None);
    // Table.getBestPlanItem: without masks only the scan index is a candidate
    let candidates: &[i32] = if masks.is_some() { &table.indexes } else { &[] };
    for &i in candidates {
        // Table.isIndexExcludedByHints
        if let Some(h) = &f.index_hints {
            if !h.contains(&db.indexes[&i].name) {
                continue;
            }
        }
        let rc = match db.indexes[&i].storage {
            IndexStorage::Delegate => row_count,
            IndexStorage::Secondary(_) | IndexStorage::Spatial(_) => index_size_max(db, i),
        };
        // MVSpatialIndex.getCost: never without a spatial filter on its column
        if matches!(db.indexes[&i].storage, IndexStorage::Spatial(_)) {
            let m = masks.as_deref().unwrap_or(&[]);
            if db.indexes[&i].columns.iter().any(|c| m.get(c.column_id).is_none_or(|x| x & SPATIAL_INTERSECTS == 0)) {
                continue;
            }
        }
        let cost = 10.0 * cost_range_index(db, table_id, Some(i), masks.as_deref(), rc, sort.as_deref(), &cols) as f64;
        if cost < best.0 {
            best = (cost, Some(i));
        }
    }
    best.0 -= best.0 * conditions.len() as f64 / 100.0 / (position + 1) as f64;
    if let Some(i1) = item1 {
        if i1.0 < best.0 {
            best = i1;
        }
    }
    best
}

/// `Select.preparePlan`: index conditions, the join order (`Optimizer`), and each filter's index.
pub fn plan_dml(db: &Database, p: &mut PreparedSelect) {
    plan(db, p, true);
}

fn plan(db: &Database, p: &mut PreparedSelect, dml: bool) {
    let n = p.filters.len();
    // the filters of nested joins: not planned at the top level, and outer joined indirectly when their nested
    // join is (`joinOuterIndirect`)
    let mut parent: Vec<Option<usize>> = vec![None; n];
    for (i, f) in p.filters.iter().enumerate() {
        for &m in f.nested.iter().flatten() {
            parent[m] = Some(i);
        }
    }
    let outer_indirect = |mut i: usize| -> bool {
        while let Some(w) = parent[i] {
            if p.filters[w].outer {
                return true;
            }
            i = w;
        }
        false
    };
    let mut conditions: Vec<Vec<IndexCondition>> = vec![Vec::new(); n];
    for (i, cond) in conditions.iter_mut().enumerate() {
        if let Some(j) = &p.filters[i].join_condition {
            create_index_conditions(db, &p.filters, j, i, cond);
        }
        if !p.filters[i].outer && !outer_indirect(i) {
            if let Some(c) = &p.condition {
                create_index_conditions(db, &p.filters, c, i, cond);
            }
        }
    }
    // TableFilter.addJoin/mapAndAddFilter: the ON of an outer joined nested join is also a join condition of the
    // nested join's first filter (`nestedJoin`), which gets its index conditions
    for i in 0..n {
        let (Some(j), Some(members)) = (&p.filters[i].join_condition, &p.filters[i].nested) else { continue };
        let mut first = members[0];
        while let Some(m) = p.filters[first].nested.as_ref() {
            first = m[0];
        }
        let mut extra = Vec::new();
        create_index_conditions(db, &p.filters, j, first, &mut extra);
        conditions[first].extend(extra);
    }
    // Table.isQueryComparable: Comparison, IS NULL and boolean tests make no index condition for a table that is not
    // (a derived table inside a query with a ROWNUM or window column, a view over one); IN conditions still do
    for (i, cond) in conditions.iter_mut().enumerate() {
        if !cond.is_empty() && !filter_query_comparable(p, i) {
            cond.retain(|c| matches!(c.compare, IndexCompare::InList(_) | IndexCompare::InQuery(_) | IndexCompare::InArray(_)));
        }
    }
    // Select.topFilters, each with its join chain (`TableFilter.join`): the filters joined after the first outer
    // join of a FROM item ride with the filter before it, in chain order, and so does an outer joined filter
    // without a chain of its own (the MERGE target joined to its source)
    let mut units: Vec<Vec<usize>> = Vec::new();
    let mut members: Vec<(usize, usize, usize)> = Vec::new();
    for i in (0..n).filter(|&i| parent[i].is_none()) {
        match &p.filters[i].join_deps {
            Some(d) => members.push((d[0], d.len(), i)),
            None if p.filters[i].outer && !units.is_empty() => {
                units.last_mut().expect("checked").push(i);
            }
            None => units.push(vec![i]),
        }
    }
    members.sort_unstable();
    for (head, _, f) in members {
        units.iter_mut().find(|u| u[0] == head).expect("a chain hangs on a top filter").push(f);
    }
    // the costs of the views by (filter, masks): each is a planned query
    let view_costs: ViewCosts = ViewCosts::default();
    // Plan.calculateCost of the units in an order (a prefix of the units for a partial plan)
    let calculate = |unit_order: &[usize]| -> (f64, Vec<usize>, Vec<Option<i32>>) {
        let order: Vec<usize> = unit_order.iter().flat_map(|&u| units[u].iter().copied()).collect();
        let mut evaluatable = vec![false; n];
        let mut cost = 1.0;
        let mut indexes = vec![None; n];
        let mut invalid = false;
        for (pos, &f) in order.iter().enumerate() {
            let (c, idx) = plan_item_nested(db, p, f, &conditions, &mut evaluatable, &mut indexes, pos, dml, &view_costs);
            indexes[f] = idx;
            cost += cost * c;
            // a join condition that reads a filter not joined yet makes the plan invalid
            invalid |= p.filters[f].join_condition.as_ref().is_some_and(|on| {
                let mut fs = Vec::new();
                filters_of(on, &mut fs);
                fs.iter().any(|x| !evaluatable[*x])
            });
        }
        (if invalid { f64::INFINITY } else { cost }, order, indexes)
    };
    let (_, unit_order) = super::join_order::best_order(units.len(), |l| calculate(l).0);
    let (cost, order, indexes) = calculate(&unit_order);
    p.plan.cost = cost;
    // the join order with the filters of nested joins after their nested join, in chain order
    fn expand(filters: &[Filter], f: usize, out: &mut Vec<usize>) {
        out.push(f);
        for &m in filters[f].nested.iter().flatten() {
            expand(filters, m, out);
        }
    }
    let mut full_order = Vec::with_capacity(n);
    for &f in &order {
        expand(&p.filters, f, &mut full_order);
    }
    // Plan.removeUnusableIndexConditions: a condition must be evaluatable once the filters before it are set
    let condition_counts: Vec<usize> = conditions.iter().map(Vec::len).collect();
    let mut evaluatable = vec![false; n];
    for &f in &full_order {
        evaluatable[f] = true;
        conditions[f].retain(|c| {
            c.expressions().iter().all(|e| {
                let mut fs = Vec::new();
                filters_of(e, &mut fs);
                fs.iter().all(|x| evaluatable[*x])
            })
        });
    }
    // TableFilter.prepare: conditions on columns the chosen index lacks are dropped
    for f in 0..n {
        let keep: Vec<IndexCondition> = match (indexes[f], p.filters[f].table_id) {
            (Some(i), _) => {
                let index_columns: Vec<usize> = db.indexes[&i].columns.iter().map(|c| c.column_id).collect();
                let mut compound_found = false;
                let mut keep = Vec::new();
                for c in &conditions[f] {
                    if matches!(c.compare, IndexCompare::False) {
                        keep.push(c.clone());
                    } else if compound_found {
                        // a compound condition is found: nothing else is used with it
                    } else if let IndexCompare::InRows(cols, rows) = &c.compare {
                        if matches!(db.indexes[&i].storage, IndexStorage::Delegate) {
                            continue;
                        }
                        if *cols == index_columns {
                            compound_found = true;
                            keep.push(c.clone());
                        } else if let Some(fixed) = reorder_rows(cols, rows, &index_columns) {
                            compound_found = true;
                            keep.push(IndexCondition { column: fixed.0[0], compare: IndexCompare::InRows(fixed.0, fixed.1) });
                        }
                    } else if c.column == ROWID {
                        keep.push(c.clone());
                    } else {
                        // TableFilter.prepare: the first column of the index always matches; any other only for a
                        // comparison, an IN list needs the first column (IndexCursor.canUseIndexFor)
                        match db.indexes[&i].column_position(c.column) {
                            Some(0) => keep.push(c.clone()),
                            Some(_) if !matches!(c.compare, IndexCompare::InList(_)) => keep.push(c.clone()),
                            _ => {}
                        }
                    }
                }
                keep
            }
            (None, Some(t)) => {
                let main = db.table(t).primary.main_index_column;
                conditions[f]
                    .iter()
                    .filter(|c| !matches!(c.compare, IndexCompare::InRows(..)))
                    .filter(|c| matches!(c.compare, IndexCompare::False) || c.column == ROWID || Some(c.column) == main)
                    .cloned()
                    .collect()
            }
            // RangeIndex: every condition on X is kept
            (None, None)
                if matches!(p.filters[f].derived.as_deref().map(|d| &d.source), Some(DerivedSource::Range { .. })) =>
            {
                conditions[f].clone()
            }
            // VirtualConstructedTableIndex of a table value constructor: the first column always matches, any other
            // except an IN list stays (TableFilter.prepare); an IN list next to other conditions makes no mask
            (None, None) if p.filters[f].view.is_none() && is_values_table(&p.filters[f]) => conditions[f]
                .iter()
                .filter(|c| {
                    matches!(c.compare, IndexCompare::False)
                        || view_mask(c, condition_counts[f]) != 0
                            && (c.column == 0 || !matches!(c.compare, IndexCompare::InList(_)))
                })
                .cloned()
                .collect(),
            // RegularQueryExpressionIndex: the conditions pushed into the view's query, the ones its index columns keep
            (None, None) if !dml => match view_pushdown(db, p, f, &conditions[f], condition_counts[f]) {
                Some((pushed, keep, masks)) => {
                    p.filters[f].pushed_args = pushed.as_ref().and_then(|_| {
                        let first = if p.filters[f].view.is_some() { 0 } else { max_parameter(p) };
                        pushed_arguments(p, f, &conditions[f], condition_counts[f]).map(|a| (first, a))
                    });
                    p.filters[f].pushed_key = p.filters[f].view.zip(masks);
                    p.filters[f].pushed = pushed;
                    keep
                }
                None => Vec::new(),
            },
            (None, None) => Vec::new(),
        };
        p.filters[f].index = indexes[f];
        p.filters[f].index_conditions = keep;
    }
    p.order = order;
    if !dml && n > 1 {
        filter_conditions(db, p);
    }
    if !dml && n > 0 {
        sorted_index(db, p);
    }
}

/// `IndexCondition.cloneWithIndexColumns`: the compound condition over the index's columns in its order, `None`
/// when the index does not match the columns exactly.
fn reorder_rows(cols: &[usize], rows: &[Ex], index_columns: &[usize]) -> Option<(Vec<usize>, Vec<Ex>)> {
    if cols.len() != index_columns.len() {
        return None;
    }
    let mut order = Vec::with_capacity(cols.len());
    for ic in index_columns {
        order.push(cols.iter().position(|c| c == ic)?);
    }
    // every condition column is found exactly once
    if cols.iter().any(|c| index_columns.iter().filter(|ic| *ic == c).count() != 1) {
        return None;
    }
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(match r {
            Ex::Row(items) => Ex::Row(order.iter().map(|&j| items[j].clone()).collect()),
            Ex::Const(Value::Row(vs)) => Ex::Const(Value::Row(order.iter().map(|&j| vs[j].clone()).collect())),
            _ => return None,
        });
    }
    Some((order.iter().map(|&j| cols[j]).collect(), out))
}

/// A derived table over `VALUES` rows (`TableValueConstructorTable`), no view and no ORDER BY / limit.
pub(super) fn is_values_table(f: &Filter) -> bool {
    matches!(f.derived.as_deref().map(|d| &d.source), Some(DerivedSource::Query(q)) if super::plan::tvc_rows(q).is_some())
}

/// `IndexCondition.getMask` of a condition on a column of a view or derived table: an `IN` next to other
/// conditions makes no mask there (only a regular table's column can use it).
fn view_mask(c: &IndexCondition, conditions: usize) -> i32 {
    match &c.compare {
        IndexCompare::InList(_) | IndexCompare::InQuery(_) | IndexCompare::InArray(_) if conditions > 1 => 0,
        _ => c.mask(),
    }
}

/// The highest parameter index plus one of a query (`Parameter.getMaxIndex` of the parameters its parse found).
fn max_parameter(q: &PreparedSelect) -> usize {
    fn ex(e: &Ex, max: &mut usize) {
        visit(e, &mut |x| match x {
            Ex::Param(i) => *max = (*max).max(i + 1),
            Ex::Subquery { query, .. }
            | Ex::Exists { query, .. }
            | Ex::Unique { query, .. }
            | Ex::InQuery { query, .. }
            | Ex::ArrayQuery { query, .. } => query_max(query, max),
            _ => {}
        });
    }
    fn query_max(q: &PreparedSelect, max: &mut usize) {
        let parts = q
            .expressions
            .iter()
            .chain(q.condition.iter())
            .chain(q.having.iter())
            .chain(q.qualify.iter())
            .chain(q.group_by.iter())
            .chain(q.offset.iter())
            .chain(q.fetch.iter());
        for e in parts {
            ex(e, max);
        }
        for a in &q.aggregates {
            for e in a.arg.iter().chain(a.filter.iter()).chain(a.order.iter().map(|(x, _)| x)) {
                ex(e, max);
            }
        }
        for f in &q.filters {
            if let Some(j) = &f.join_condition {
                ex(j, max);
            }
            match f.derived.as_deref().map(|d| &d.source) {
                Some(DerivedSource::Query(inner)) => query_max(inner, max),
                Some(DerivedSource::Union { left, right, .. }) => {
                    query_max(left, max);
                    query_max(right, max);
                }
                Some(DerivedSource::Values(rows)) => rows.iter().flatten().for_each(|e| ex(e, max)),
                _ => {}
            }
        }
    }
    let mut max = 0;
    query_max(q, &mut max);
    max
}

/// `Expression.isEverything(QUERY_COMPARABLE_VISITOR)` of a select list expression: ROWNUM, a window function and a
/// user variable assignment are not comparable.
fn query_comparable(q: &PreparedSelect, e: &Ex) -> bool {
    let mut ok = true;
    visit(e, &mut |x| match x {
        Ex::Rownum | Ex::SetVariable(..) => ok = false,
        Ex::Agg { slot } if q.aggregates.get(*slot).is_some_and(|a| a.window.is_some()) => ok = false,
        _ => {}
    });
    ok
}

/// `RegularQueryExpressionIndex` for the filter `f` of `p`, a view or a derived table over a plain query, with the
/// usable index `conditions` of the filter (`total` of them before the unusable ones were dropped): the query with
/// the conditions added as `?n` parameters by `Query.addGlobalCondition` and planned again, and the conditions
/// `TableFilter.prepare` keeps. `None` for a filter that is no such table.
fn view_pushdown(
    db: &Database,
    p: &PreparedSelect,
    f: usize,
    conditions: &[IndexCondition],
    total: usize,
) -> Option<(Option<Box<PreparedSelect>>, Vec<IndexCondition>, Option<Vec<i32>>)> {
    let flt = &p.filters[f];
    if flt.cte.is_some() || flt.nested.is_some() {
        return None;
    }
    let Some(DerivedSource::Query(_)) = flt.derived.as_deref().map(|d| &d.source) else { return None };
    let always_false: Vec<IndexCondition> =
        conditions.iter().filter(|c| matches!(c.compare, IndexCompare::False)).cloned().collect();
    // an always false condition leaves the index without masks
    if !always_false.is_empty() {
        let (_, pushed) = view_index(db, p, f, None);
        apply_cached_scans(db, p, f, &[], pushed.is_none());
        return Some((pushed, always_false, None));
    }
    let columns = flt.derived.as_deref()?.columns.len();
    let mut masks = vec![0; columns];
    for c in conditions {
        masks[c.column] |= view_mask(c, total);
    }
    let params = mask_parameters(&masks);
    let (_, pushed) = view_index(db, p, f, Some(masks.clone()));
    apply_cached_scans(db, p, f, &masks, pushed.is_none());
    if params.is_empty() || !allow_global_conditions(match &flt.derived.as_deref()?.source {
        DerivedSource::Query(q) => q,
        _ => return None,
    }) {
        return Some((pushed, always_false, Some(masks)));
    }
    // the index columns: TableFilter.prepare keeps a condition on the first one, any other except an IN list
    let keep: Vec<IndexCondition> = conditions
        .iter()
        .filter(|c| match params.iter().position(|(column, _)| *column == c.column) {
            None => false,
            Some(0) => true,
            Some(_) => !matches!(c.compare, IndexCompare::InList(_)),
        })
        .cloned()
        .collect();
    Some((pushed, keep, Some(masks)))
}

/// The cached `RegularQueryExpressionIndex` of a view or derived table over a plain query for `masks` (`None`: an
/// always false condition): its cost and its query, the outer conditions added as `?n` parameters and planned.
/// `QueryExpressionTable.getBestPlanItem` keeps one per (view, masks) in the session, its query planned once, for
/// 10 s (`VIEW_COST_CACHE_MAX_AGE`); a derived table's lives for the statement.
fn view_index(db: &Database, p: &PreparedSelect, f: usize, masks: Option<Vec<i32>>) -> (f64, Option<Box<PreparedSelect>>) {
    let flt = &p.filters[f];
    let Some(DerivedSource::Query(q)) = flt.derived.as_deref().map(|d| &d.source) else { return (1.0, None) };
    let key = flt.view.map(|v| (db.current_session, v, masks.clone().unwrap_or_default()));
    if let Some(key) = &key {
        let mut cache = db.view_indexes.borrow_mut();
        if let Some(e) = cache.map.get(key) {
            if e.created.elapsed() < VIEW_COST_CACHE_MAX_AGE {
                let pushed = e.pushed.clone();
                if let Some(pushed) = &pushed {
                    set_scan_counts(pushed, &mut e.scans.iter().copied());
                }
                return (e.cost, pushed);
            }
            cache.map.remove(key);
        }
    }
    let params = masks.as_deref().map(mask_parameters).unwrap_or_default();
    // a query without conditions to take runs as it is, and is printed as it is
    let pushed = if !params.is_empty() && allow_global_conditions(q) {
        let first = if flt.view.is_some() { 0 } else { max_parameter(p) };
        let globals: Vec<(usize, CompareType, usize)> =
            params.iter().enumerate().map(|(i, (column, compare))| (*column, *compare, first + i)).collect();
        let mut inner = (**q).clone();
        if push_global_conditions(db, &mut inner, &globals).is_none() {
            None
        } else {
            Some(Box::new(inner))
        }
    } else {
        None
    };
    let cost = query_cost(pushed.as_deref().unwrap_or(q));
    if let Some(key) = key {
        let mut cache = db.view_indexes.borrow_mut();
        // SmallLRUCache(VIEW_INDEX_CACHE_SIZE): the oldest entry goes
        if cache.map.len() >= 64 {
            if let Some(old) = cache.map.iter().min_by_key(|(_, e)| e.created).map(|(k, _)| k.clone()) {
                cache.map.remove(&old);
            }
        }
        cache.map.insert(key, ViewIndex { cost, pushed: pushed.clone(), created: std::time::Instant::now(), scans: Vec::new() });
    }
    (cost, pushed)
}

/// The cached run's scan counts onto the view's own query, which is what is printed when no conditions were pushed.
fn apply_cached_scans(db: &Database, p: &PreparedSelect, f: usize, masks: &[i32], on_query: bool) {
    let flt = &p.filters[f];
    let (true, Some(view)) = (on_query, flt.view) else { return };
    let Some(DerivedSource::Query(q)) = flt.derived.as_deref().map(|d| &d.source) else { return };
    if let Some(e) = db.view_indexes.borrow().map.get(&(db.current_session, view, masks.to_vec())) {
        if !e.scans.is_empty() {
            set_scan_counts(q, &mut e.scans.iter().copied());
        }
    }
}

/// `Constants.VIEW_COST_CACHE_MAX_AGE`.
const VIEW_COST_CACHE_MAX_AGE: std::time::Duration = std::time::Duration::from_millis(10_000);

/// A cached view index (`RegularQueryExpressionIndex`).
#[derive(Clone, Debug)]
pub struct ViewIndex {
    cost: f64,
    pushed: Option<Box<PreparedSelect>>,
    created: std::time::Instant,
    /// The scan counts of the last run of the query (`scan_counts` order).
    scans: Vec<i64>,
}

/// `SessionLocal.viewIndexCache` of every session: (session id, view id, masks) to the index.
#[derive(Debug, Default)]
pub struct ViewIndexes {
    map: HashMap<(i32, i32, Vec<i32>), ViewIndex>,
}

impl ViewIndexes {
    /// `TableView.clearIndexCaches`: every session's cache.
    pub fn clear(&mut self) {
        self.map.clear();
    }
}

/// The `scanCount` of every filter of a query and the queries it runs (a derived table, the sides of a set operation).
fn scan_counts(q: &PreparedSelect, out: &mut Vec<i64>) {
    for f in &q.filters {
        out.push(f.scan_count.get());
        match f.derived.as_deref().map(|d| &d.source) {
            // the query that ran: the pushed copy when the view took conditions
            Some(DerivedSource::Query(i)) => scan_counts(f.pushed.as_deref().unwrap_or(i), out),
            Some(DerivedSource::Union { left, right, .. }) => {
                scan_counts(left, out);
                scan_counts(right, out);
            }
            _ => {}
        }
    }
}

/// [`scan_counts`] the other way.
fn set_scan_counts(q: &PreparedSelect, it: &mut dyn Iterator<Item = i64>) {
    for f in &q.filters {
        f.scan_count.set(it.next().unwrap_or(0));
        match f.derived.as_deref().map(|d| &d.source) {
            Some(DerivedSource::Query(i)) => set_scan_counts(f.pushed.as_deref().unwrap_or(i), it),
            Some(DerivedSource::Union { left, right, .. }) => {
                set_scan_counts(left, it);
                set_scan_counts(right, it);
            }
            _ => {}
        }
    }
}

/// The parameters `RegularQueryExpressionIndex.addConditions` adds for `masks`, column by column: equality, start,
/// end, spatial intersection.
fn mask_parameters(masks: &[i32]) -> Vec<(usize, CompareType)> {
    let mut params: Vec<(usize, CompareType)> = Vec::new();
    for (column, &mask) in masks.iter().enumerate() {
        for (bit, compare) in [
            (EQUALITY, CompareType::EqualNullSafe),
            (START, CompareType::BiggerEqual),
            (END, CompareType::SmallerEqual),
            (SPATIAL_INTERSECTS, CompareType::SpatialIntersects),
        ] {
            if mask & bit != 0 {
                params.push((column, compare));
            }
        }
    }
    params
}

/// `Query.getCost()`: a `Select`'s plan cost, a set operation's two sides added.
fn query_cost(q: &PreparedSelect) -> f64 {
    if q.plan.wrapper {
        if let Some(DerivedSource::Union { left, right, .. }) = q.filters[0].derived.as_deref().map(|d| &d.source) {
            return query_cost(left) + query_cost(right);
        }
    }
    q.plan.cost
}

/// The costs of views and derived tables by filter and masks, within one planning.
type ViewCosts = std::cell::RefCell<HashMap<(usize, Vec<i32>), f64>>;

/// `QueryExpressionTable.getBestPlanItem` of a view or derived table over a plain query as `TableFilter
/// .getBestPlanItem` calls it: `RegularQueryExpressionIndex.getCost` is the cost of the query with the usable
/// conditions pushed into it, less `TableFilter`'s share for the filter's index conditions. `None` for any other
/// filter.
#[allow(clippy::too_many_arguments)]
fn view_plan_cost(
    db: &Database,
    p: &PreparedSelect,
    filter: usize,
    conditions: &[IndexCondition],
    evaluatable: &[bool],
    position: usize,
    dml: bool,
    view_costs: &ViewCosts,
) -> Option<f64> {
    let flt = &p.filters[filter];
    if dml || flt.cte.is_some() || flt.nested.is_some() {
        return None;
    }
    let Some(DerivedSource::Query(_)) = flt.derived.as_deref().map(|d| &d.source) else { return None };
    let columns = flt.derived.as_deref()?.columns.len();
    let mut masks = Some(vec![0; columns]);
    for c in conditions.iter().filter(|c| {
        c.expressions().iter().all(|e| {
            let mut fs = Vec::new();
            filters_of(e, &mut fs);
            fs.iter().all(|x| evaluatable[*x])
        })
    }) {
        match (&c.compare, masks.as_mut()) {
            (IndexCompare::False, _) => masks = None,
            (_, Some(m)) => m[c.column] |= view_mask(c, conditions.len()),
            (_, None) => {}
        }
    }
    let key = (filter, masks.clone().unwrap_or_default());
    let cached = view_costs.borrow().get(&key).copied();
    let mut cost = match cached {
        Some(cost) => cost,
        None => {
            let (cost, _) = view_index(db, p, filter, masks);
            view_costs.borrow_mut().insert(key, cost);
            cost
        }
    };
    // TableFilter.getBestPlanItem: the more index conditions, the earlier the table
    cost -= cost * conditions.len() as f64 / 100.0 / (position + 1) as f64;
    Some(cost)
}

/// `Table.isQueryComparable` of filter `f` of `p`: a view is comparable when every table of its query is, a derived
/// table (`DerivedTable`) also when its top query, the one that holds it, has no ROWNUM, window function or variable
/// assignment in its expressions, conditions, HAVING and QUALIFY.
fn filter_query_comparable(p: &PreparedSelect, f: usize) -> bool {
    let flt = &p.filters[f];
    let Some(d) = flt.derived.as_deref() else { return true };
    if flt.view.is_none() && !select_comparable(p) {
        return false;
    }
    source_tables_comparable(&d.source)
}

fn source_tables_comparable(source: &DerivedSource) -> bool {
    match source {
        DerivedSource::Query(q) => query_tables_comparable(q),
        DerivedSource::Union { left, right, .. } => query_tables_comparable(left) && query_tables_comparable(right),
        _ => true,
    }
}

/// The tables of a query (`Query.getTables`) are all query-comparable.
fn query_tables_comparable(q: &PreparedSelect) -> bool {
    // a set operation's wrapper holds its sides as one derived filter: the sides are the queries
    if q.plan.wrapper {
        return match q.filters[0].derived.as_deref().map(|d| &d.source) {
            Some(DerivedSource::Union { left, right, .. }) => query_tables_comparable(left) && query_tables_comparable(right),
            _ => true,
        };
    }
    (0..q.filters.len()).all(|i| filter_query_comparable(q, i))
}

/// `Select.isEverything(QUERY_COMPARABLE_VISITOR)` (a set operation: both sides).
fn select_comparable(q: &PreparedSelect) -> bool {
    if q.plan.wrapper {
        return match q.filters[0].derived.as_deref().map(|d| &d.source) {
            Some(DerivedSource::Union { left, right, .. }) => select_comparable(left) && select_comparable(right),
            _ => true,
        };
    }
    q.expressions
        .iter()
        .chain(q.condition.iter())
        .chain(q.having.iter())
        .chain(q.qualify.iter())
        .chain(q.filters.iter().filter_map(|f| f.join_condition.as_ref()))
        .all(|e| query_comparable(q, e))
}

/// The values of the parameters `view_pushdown` adds, for a derived query that is a union with its own limit (the only
/// view whose rows change with the pushed conditions): one single comparison per parameter, `None` otherwise.
fn pushed_arguments(p: &PreparedSelect, f: usize, conditions: &[IndexCondition], total: usize) -> Option<Vec<PushedArg>> {
    let Some(DerivedSource::Query(q)) = p.filters[f].derived.as_deref().map(|d| &d.source) else { return None };
    // a query that takes no global conditions runs as it is
    if !allow_global_conditions(q) {
        return Some(Vec::new());
    }
    let columns = p.filters[f].derived.as_deref()?.columns.len();
    let mut out = Vec::new();
    for column in 0..columns {
        let on: Vec<&IndexCondition> = conditions.iter().filter(|c| c.column == column).collect();
        for bit in [EQUALITY, START, END, SPATIAL_INTERSECTS] {
            let mut hit = on.iter().filter(|c| view_mask(c, total) & bit != 0);
            let Some(c) = hit.next() else { continue };
            if hit.next().is_some() {
                return None;
            }
            match &c.compare {
                IndexCompare::Cmp(_, e) => out.push(PushedArg::One(e.clone())),
                IndexCompare::InList(l) => out.push(PushedArg::List(column, l.clone())),
                _ => return None,
            }
        }
    }
    // one IN list at most (the index cursor runs the query once per value)
    if out.iter().filter(|a| matches!(a, PushedArg::List(..))).count() > 1 {
        return None;
    }
    Some(out)
}

/// Makes the conditions `Query.addGlobalCondition` added part of the WHERE, HAVING and QUALIFY the query evaluates
/// (EXPLAIN shows them apart as `_LOCAL_AND_GLOBAL_`), in each side of a set operation.
fn bake_global_conditions(q: &mut PreparedSelect) {
    if q.plan.wrapper {
        if let Some(DerivedSource::Union { left, right, .. }) = q.filters[0].derived.as_deref_mut().map(|d| &mut d.source)
        {
            bake_global_conditions(left);
            bake_global_conditions(right);
        }
        return;
    }
    let and = |old: &mut Option<Ex>, g: Ex| {
        *old = Some(match old.take() {
            Some(l) => Ex::And(vec![l, g], AndOr::default()),
            None => g,
        });
    };
    for (target, g) in std::mem::take(&mut q.plan.global) {
        match target {
            GlobalTarget::Where => and(&mut q.condition, g),
            GlobalTarget::Having => and(&mut q.having, g),
            GlobalTarget::Qualify => and(&mut q.qualify, g),
        }
    }
}

/// `Query.allowGlobalConditions`: `Select` refuses OFFSET, FETCH and DISTINCT ON, `TableValueConstructor` always,
/// `SelectUnion` asks both sides (its own ORDER BY and limits are not asked).
fn allow_global_conditions(q: &PreparedSelect) -> bool {
    if q.plan.wrapper {
        return match q.filters[0].derived.as_deref().map(|d| &d.source) {
            Some(DerivedSource::Union { left, right, .. }) => allow_global_conditions(left) && allow_global_conditions(right),
            _ => false,
        };
    }
    q.offset.is_none() && q.fetch.is_none() && q.plan.distinct_on.is_none()
}

/// `Query.addGlobalCondition` for each `(column, comparison, parameter)`: `SelectUnion` adds it to both sides
/// (to the left one for EXCEPT), `Select` to its WHERE, HAVING or QUALIFY; the query is planned again.
fn push_global_conditions(db: &Database, q: &mut PreparedSelect, params: &[(usize, CompareType, usize)]) -> Option<()> {
    if q.plan.wrapper {
        let Some(DerivedSource::Union { union_type, left, right }) =
            q.filters[0].derived.as_deref_mut().map(|d| &mut d.source)
        else {
            return Some(());
        };
        push_global_conditions(db, left, params)?;
        if !matches!(union_type, ast::UnionType::Except) {
            push_global_conditions(db, right, params)?;
        }
        return Some(());
    }
    let inner = q;
    let window = inner.aggregates.iter().any(|a| a.window.is_some());
    let mut globals: [Vec<Ex>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for &(column, compare, index) in params {
        let param = Ex::Param(index);
        let expr = &inner.expressions[column];
        let comp = if query_comparable(&inner, expr) {
            Ex::Cmp(compare, Box::new(expr.clone()), Box::new(param))
        } else {
            // the condition is always true, but its parameter must exist
            Ex::Cmp(CompareType::EqualNullSafe, Box::new(param.clone()), Box::new(param))
        };
        let target = if window {
            GlobalTarget::Qualify
        } else if inner.group_query {
            // a GROUP BY key is filtered before grouping, anything else after it
            if inner.plan.group_found.iter().any(|g| *g == Some(column)) {
                GlobalTarget::Where
            } else {
                GlobalTarget::Having
            }
        } else {
            GlobalTarget::Where
        };
        globals[target as usize].push(comp);
    }
    let mut added: Vec<(GlobalTarget, Ex)> = Vec::new();
    {
        let mut scope = Scope { db, filters: &inner.filters, aggregates: None, session: None };
        for (target, list) in
            [GlobalTarget::Where, GlobalTarget::Having, GlobalTarget::Qualify].into_iter().zip(globals)
        {
            let mut it = list.into_iter();
            let Some(mut acc) = it.next() else { continue };
            // Select.addGlobalCondition: ConditionAndOr(AND, old, new), parsed again and optimized
            for next in it {
                acc = scope.optimize_and_or(true, vec![acc, next], AndOr::default()).ok()?;
            }
            added.push((target, acc));
        }
    }
    for fl in &mut inner.filters {
        fl.index = None;
        fl.reverse = false;
        fl.index_conditions.clear();
        fl.filter_condition = None;
        fl.pushed = None;
    }
    inner.plan.index_sorted = 0;
    inner.plan.distinct_query = false;
    inner.plan.group_sorted = false;
    inner.plan.quick_aggregate = false;
    // ConditionLocalAndGlobal.createIndexConditions / addFilterConditions: both parts of the WHERE
    let local = inner.condition.clone();
    if let Some((_, g)) = added.iter().find(|(t, _)| *t == GlobalTarget::Where) {
        inner.condition = Some(match &local {
            Some(l) => Ex::And(vec![l.clone(), g.clone()], AndOr::default()),
            None => g.clone(),
        });
    }
    plan(db, inner, false);
    inner.condition = local;
    inner.plan.global = added;
    Some(())
}

/// `TableFilter.getBestPlanItem` of a filter with its nested join (the `DualTable` cost, plus that times the nested
/// join chain's cost); marks the filter and its nested filters evaluatable and records their indexes.
#[allow(clippy::too_many_arguments)]
fn plan_item_nested(
    db: &Database,
    p: &PreparedSelect,
    f: usize,
    conditions: &[Vec<IndexCondition>],
    evaluatable: &mut Vec<bool>,
    indexes: &mut Vec<Option<i32>>,
    pos: usize,
    dml: bool,
    view_costs: &ViewCosts,
) -> (f64, Option<i32>) {
    let (mut c, idx) = best_plan_item(db, p, f, &conditions[f], evaluatable, pos, dml, view_costs);
    evaluatable[f] = true;
    if let Some(members) = &p.filters[f].nested {
        // the chain: each item's cost plus that times the cost of the rest of the chain
        let mut costs = Vec::with_capacity(members.len());
        for (k, &m) in members.iter().enumerate() {
            let (cm, im) = plan_item_nested(db, p, m, conditions, evaluatable, indexes, pos + k, dml, view_costs);
            indexes[m] = im;
            costs.push(cm);
        }
        let chain = costs.iter().rev().fold(0.0, |rest, &cm| cm + cm * rest);
        c += c * chain;
    }
    (c, idx)
}

/// `Plan.removeUnusableIndexConditions` / `TableFilter.optimizeFullCondition`: every filter but the last in join
/// order takes the AND parts of the condition that can be evaluated once it and the filters before it have a row.
fn filter_conditions(db: &Database, p: &mut PreparedSelect) {
    let Some(condition) = p.condition.clone() else { return };
    fn parts(e: &Ex, out: &mut Vec<Ex>) {
        match e {
            Ex::And(l, _) => l.iter().for_each(|x| parts(x, out)),
            other => out.push(other.clone()),
        }
    }
    let mut all = Vec::new();
    parts(&condition, &mut all);
    let mut added = vec![false; all.len()];
    let n = p.order.len();
    let mut evaluatable = vec![false; p.filters.len()];
    fn set_evaluatable(filters: &[Filter], f: usize, evaluatable: &mut [bool]) {
        evaluatable[f] = true;
        for &m in filters[f].nested.iter().flatten() {
            set_evaluatable(filters, m, evaluatable);
        }
    }
    for k in 0..n {
        let f = p.order[k];
        set_evaluatable(&p.filters, f, &mut evaluatable);
        if k == n - 1 || p.filters[f].outer {
            continue;
        }
        let mut cond: Option<Ex> = None;
        for (i, part) in all.iter().enumerate() {
            if added[i] {
                continue;
            }
            let mut fs = Vec::new();
            filters_of(part, &mut fs);
            if fs.iter().all(|x| evaluatable[*x]) {
                added[i] = true;
                cond = Some(match cond.take() {
                    None => part.clone(),
                    Some(c) => Ex::And(vec![c, part.clone()], AndOr::default()),
                });
            }
        }
        // TableFilter.prepare: filterCondition.optimizeCondition(session)
        p.filters[f].filter_condition = cond.and_then(|c| {
            let mut scope = Scope { db, filters: &p.filters, aggregates: None, session: None };
            reoptimize(&mut scope, c).ok().and_then(optimize_condition)
        });
    }
}

/// Optimizes a condition tree built from optimized parts again, bottom-up.
fn reoptimize(scope: &mut Scope, e: Ex) -> R<Ex> {
    match e {
        Ex::And(l, s) => {
            let l = l.into_iter().map(|x| reoptimize(scope, x)).collect::<R<Vec<_>>>()?;
            scope.optimize_and_or(true, l, s)
        }
        other => Ok(other),
    }
}

/// `Select.preparePlan`: an index that returns the rows in ORDER BY order (`getIndexSorts`), an index that
/// returns DISTINCT values (`isDistinctQuery`) or one the groups come sorted by (`getGroupSortedIndex`).
fn sorted_index(db: &Database, p: &mut PreparedSelect) {
    let top = p.order[0];
    let Some(table_id) = p.filters[top].table_id else { return };
    let table = db.table(table_id);
    // isDistinctQuery (optimizeDistinct)
    if p.distinct && !p.group_query && p.filters.len() == 1 && p.expressions.len() == 1 && p.condition.is_none() {
        if let Ex::Col { filter: 0, column, .. } = &p.expressions[0] {
            // Column.getSelectivity(): 0 (not set) is SELECTIVITY_DEFAULT
            let selectivity = match table.columns[*column].selectivity {
                0 => 50,
                x => x,
            };
            // getIndexForColumn(column, false, true): a secondary index (canFindNext), the fewest columns
            let mut found: Option<i32> = None;
            for &i in &table.indexes {
                let x = &db.indexes[&i];
                if matches!(x.storage, IndexStorage::Secondary(_))
                    && x.columns.first().is_some_and(|c| c.column_id == *column)
                    && found.is_none_or(|f| db.indexes[&f].columns.len() > x.columns.len())
                {
                    found = Some(i);
                }
            }
            if let Some(i) = found {
                if selectivity != 50 && selectivity < 20 {
                    let current = p.filters[0].index;
                    if current.is_none() || current == Some(i) {
                        p.filters[0].index = Some(i);
                        p.filters[0].reverse = false;
                        p.plan.distinct_query = true;
                    }
                }
            }
        }
    }
    if !p.sort.is_empty() && !p.group_query {
        let has_in = p.filters[top]
            .index_conditions
            .iter()
            .any(|c| matches!(c.compare, IndexCompare::InList(_) | IndexCompare::InQuery(_) | IndexCompare::InRows(..)));
        if let Some(sorts) = index_sorts(db, p, top, table_id) {
            let current = p.filters[top].index;
            for (index, sorted, reverse) in sorts {
                if current.is_none() || current == index {
                    p.filters[top].index = index;
                    p.filters[top].reverse = reverse;
                    if !has_in {
                        p.plan.index_sorted = sorted;
                        break;
                    }
                } else if let (Some(i), Some(c)) = (index, current) {
                    let (sort_cols, cur_cols) = (&db.indexes[&i].columns, &db.indexes[&c].columns);
                    if sort_cols.len() < cur_cols.len() {
                        continue;
                    }
                    let mut swap = false;
                    let mut mismatch = false;
                    for k in 0..cur_cols.len() {
                        if sort_cols[k].column_id != cur_cols[k].column_id {
                            mismatch = true;
                            break;
                        }
                        if sort_cols[k].sort_type != cur_cols[k].sort_type {
                            swap = true;
                        }
                    }
                    if mismatch {
                        continue;
                    }
                    if swap {
                        p.filters[top].index = index;
                        p.filters[top].reverse = reverse;
                        p.plan.index_sorted = sorted;
                        break;
                    }
                }
            }
        }
        // FOR UPDATE: only a row id index keeps the sort
        if p.plan.index_sorted > 0
            && p.for_update
            && p.filters[top].index.is_some_and(|i| !matches!(db.indexes[&i].storage, IndexStorage::Delegate))
        {
            p.plan.index_sorted = 0;
        }
    }
    if p.group_query && !p.group_by.is_empty() && !p.plan.quick_aggregate {
        // getGroupSortedIndex: every GROUP BY expression is a column of the index, its leading columns grouped
        let keys: Vec<usize> = p
            .group_by
            .iter()
            .map(|g| match g {
                Ex::Col { filter, column, .. } if *filter == top => Some(*column),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default();
        if keys.len() == p.group_by.len() {
            for &i in &table.indexes {
                let x = &db.indexes[&i];
                if x.index_type.hash {
                    continue;
                }
                let grouped: Vec<bool> = x.columns.iter().map(|c| keys.contains(&c.column_id)).collect();
                let all_in = keys.iter().all(|k| x.columns.iter().any(|c| c.column_id == *k));
                if all_in && !(1..grouped.len()).any(|j| !grouped[j - 1] && grouped[j]) {
                    let current = p.filters[top].index;
                    if current.is_none() || current == Some(i) {
                        p.filters[top].index = Some(i);
                        p.filters[top].reverse = false;
                        p.plan.group_sorted = true;
                    }
                    break;
                }
            }
        }
    }
}

/// `Select.getIndexSorts()`: (index, sorted columns, reverse), most sorted columns first; `None` index is the
/// scan.
fn index_sorts(db: &Database, p: &PreparedSelect, top: usize, table_id: i32) -> Option<Vec<(Option<i32>, i32, bool)>> {
    const FULLY_SORTED: i32 = i32::MAX;
    let table = db.table(table_id);
    // sort columns (usize::MAX: _ROWID_) and the ORDER BY term each comes from
    let mut sort_cols: Vec<usize> = Vec::new();
    let mut sort_index: Vec<usize> = Vec::new();
    let mut need_more = false;
    for (i, t) in p.sort.iter().enumerate() {
        let e = &p.expressions[t.column];
        if is_const(e) {
            continue;
        }
        match e {
            Ex::Col { filter, column, .. } if *filter == top => sort_cols.push(*column),
            Ex::RowId { filter, .. } if *filter == top => sort_cols.push(usize::MAX),
            _ => {
                need_more = true;
                break;
            }
        }
        sort_index.push(i);
    }
    if sort_cols.is_empty() {
        return if need_more { None } else { Some(vec![(None, FULLY_SORTED, false)]) };
    }
    // getSortTypesWithNullOrdering
    let with_nulls = |st: i32| {
        if st & (sort_order::NULLS_FIRST | sort_order::NULLS_LAST) == 0 {
            st | db.explicit_null_ordering(st & sort_order::DESCENDING != 0)
        } else {
            st
        }
    };
    let inverse = |st: i32| st ^ (sort_order::DESCENDING | sort_order::NULLS_FIRST | sort_order::NULLS_LAST);
    let sort_types: Vec<i32> = p.sort.iter().map(|t| with_nulls(t.sort_type)).collect();
    if sort_cols.len() == 1 && sort_cols[0] == usize::MAX {
        let desc = sort_types[sort_index[0]] & sort_order::DESCENDING != 0;
        return Some(vec![(None, if need_more { 1 } else { FULLY_SORTED }, desc)]);
    }
    let mut out: Vec<(Option<i32>, i32, bool)> = Vec::new();
    'indexes: for &i in &table.indexes {
        let x = &db.indexes[&i];
        if x.index_type.hash {
            continue;
        }
        let count = x.columns.len().min(sort_cols.len());
        let mut reverse = false;
        for j in 0..count {
            let idx_col = &x.columns[j];
            let sort_col = sort_cols[j];
            let mut mismatch = idx_col.column_id != sort_col;
            if !mismatch {
                let st = sort_types[sort_index[j]];
                if sort_col != usize::MAX && table.columns[sort_col].nullable {
                    let o1 = with_nulls(idx_col.sort_type);
                    if j == 0 {
                        if o1 != st {
                            if o1 == inverse(st) {
                                reverse = true;
                            } else {
                                mismatch = true;
                            }
                        }
                    } else if o1 != if reverse { inverse(st) } else { st } {
                        mismatch = true;
                    }
                } else {
                    let different = (idx_col.sort_type & sort_order::DESCENDING) != (st & sort_order::DESCENDING);
                    if j == 0 {
                        reverse = different;
                    } else {
                        mismatch = different != reverse;
                    }
                }
            }
            if mismatch {
                if j > 0 {
                    out.push((Some(i), j as i32, reverse));
                }
                continue 'indexes;
            }
        }
        out.push((Some(i), if need_more || count < sort_cols.len() { count as i32 } else { FULLY_SORTED }, reverse));
    }
    // List.sort: stable, most sorted columns first
    out.sort_by(|a, b| b.1.cmp(&a.1));
    Some(out)
}

// -------------------------------------------------------------------------------------------------------
// evaluation

/// The row expressions of a DML statement's target table resolved with the session when the statement was prepared:
/// its check constraints (`ConstraintCheck.expr`), and the column DEFAULT and ON UPDATE expressions that read a query
/// (`Column.setDefaultExpression` optimizes them with the session; h2-rs resolves them per statement).
#[derive(Clone, Debug, Default)]
pub struct PreparedRowExprs {
    pub checks: Vec<(i32, Ex)>,
    /// Table, column, whether ON UPDATE (else DEFAULT), and the resolved expression.
    pub defaults: Vec<(i32, usize, bool, Ex)>,
}

/// What evaluating an expression needs.
pub struct Ctx<'a> {
    pub db: &'a mut Database,
    pub tx: Tx,
    pub params: &'a [Value],
    pub rows: Vec<Option<SearchRow>>,
    pub tables: Vec<Option<i32>>,
    pub aggregate_values: Vec<Value>,
    pub now: Value,
    pub schema: String,
    pub search_path: Option<Vec<String>>,
    pub catalog: String,
    pub user: String,
    pub lock_timeout: i32,
    /// Results of uncorrelated subqueries, by the prepared query's address.
    pub subqueries: HashMap<usize, Vec<Value>>,
    /// The rows of the derived tables `Query.lastResult` would hand out again (`SET OPTIMIZE_REUSE_RESULTS`), by the
    /// prepared query's address; see `derived_query_reusable`.
    pub derived_results: HashMap<usize, Vec<SearchRow>>,
    /// `SessionLocal.isLazyQueryExecution` (`SET LAZY_QUERY_EXECUTION`): a lazy query does not reuse results.
    pub lazy_query_execution: bool,
    /// The current rows of the enclosing queries, innermost last (read by `Ex::Outer`).
    pub outer: Vec<Vec<Option<SearchRow>>>,
    pub session_id: i32,
    pub auto_commit: bool,
    /// `Prepared.getCurrentRowNumber()`.
    pub row_number: i64,
    /// `SessionLocal.nextValueFor` of this command: by sequence, the row and the value.
    pub next_value_for: HashMap<i32, (i64, Value)>,
    /// The check constraints and query-reading column expressions of the DML statement's table, resolved when it
    /// was prepared.
    pub prepared_checks: PreparedRowExprs,
    /// `INSERT INTO t(_ROWID_, ...)`: the row key of the row being added (taken by `add_row`).
    pub insert_key: Option<i64>,
    /// `Update.getOnDuplicateKeyInsert()`: the row an `INSERT ... ON DUPLICATE KEY UPDATE` tried to add.
    pub on_duplicate_row: Option<Vec<Option<Value>>>,
    /// `SessionLocal.variables`.
    pub variables: HashMap<String, Value>,
    /// `DomainColumnResolver.value`: what `VALUE` reads while a domain constraint is checked.
    pub domain_value: Value,
    /// `Prepared.currentRowNumber` as ROWNUM reads it: the candidate row's number while the condition is checked,
    /// then the accepted row's.
    pub rownum: i64,
    /// The rows the statement's condition accepted so far.
    pub rownum_accepted: i64,
    /// The session state INFORMATION_SCHEMA.SESSIONS / SETTINGS show.
    pub session_meta: super::information_schema::SessionMeta,
}

/// The type of a `CurrentDateTimeValueFunction`.
pub fn now_type(function: DateTimeFunction, scale: i32) -> TypeInfo {
    let t = match function {
        DateTimeFunction::CurrentDate => vt::DATE,
        DateTimeFunction::CurrentTime => vt::TIME_TZ,
        DateTimeFunction::LocalTime => vt::TIME,
        DateTimeFunction::CurrentTimestamp => vt::TIMESTAMP_TZ,
        DateTimeFunction::LocalTimestamp => vt::TIMESTAMP,
        // CompatibilityDateTimeValueFunction: SYSDATE is a TIMESTAMP(0)
        DateTimeFunction::SysDate => return TypeInfo::get(vt::TIMESTAMP, 0, 0, None),
        DateTimeFunction::SysTimestamp => vt::TIMESTAMP_TZ,
    };
    let scale = if scale >= 0 {
        scale
    } else if matches!(t, vt::TIMESTAMP | vt::TIMESTAMP_TZ) {
        6
    } else {
        0
    };
    TypeInfo::get(t, 0, scale, None)
}

/// The current local timestamp (`LOCALTIMESTAMP` before rounding to its scale).
pub fn local_now() -> Value {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = now.as_secs() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&secs, &mut tm);
    }
    let date_value = (((tm.tm_year + 1900) as i64) << 9) | (((tm.tm_mon + 1) as i64) << 5) | tm.tm_mday as i64;
    let micros = (now.subsec_nanos() / 1000) as i64;
    let nanos = ((tm.tm_hour as i64 * 60 + tm.tm_min as i64) * 60 + tm.tm_sec as i64) * 1_000_000_000 + micros * 1000;
    Value::Timestamp { date_value, time_nanos: nanos }
}

pub fn bool_of(v: &Value) -> R<Option<bool>> {
    ops::get_boolean(v)
}

/// `CompareLike.test(value)`: a pattern that ends with its escape character matches nothing.
pub fn like_match(text: &str, pattern: &str, esc: Option<char>, ignore_case: bool) -> R<bool> {
    Ok(like_match_or_invalid(text, pattern, esc, ignore_case)?.unwrap_or(false))
}

/// `CompareLike` matching with `%`, `_` and an escape character; `None` for a pattern that ends with its escape
/// character (`initPattern`'s `invalidPattern`: the predicate is UNKNOWN).
pub fn like_match_or_invalid(text: &str, pattern: &str, esc: Option<char>, ignore_case: bool) -> R<Option<bool>> {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    // compiled: (char, kind) with kind 0 literal, 1 any one, 2 any sequence
    let mut compiled: Vec<(char, u8)> = Vec::new();
    let mut i = 0;
    while i < p.len() {
        let c = p[i];
        if Some(c) == esc {
            i += 1;
            if i >= p.len() {
                return Ok(None);
            }
            compiled.push((p[i], 0));
        } else if c == '%' {
            if compiled.last().map(|x| x.1) != Some(2) {
                compiled.push((c, 2));
            }
        } else if c == '_' {
            compiled.push((c, 1));
        } else {
            compiled.push((c, 0));
        }
        i += 1;
    }
    fn m(t: &[char], p: &[(char, u8)], ic: bool) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some((c, 0)) => !t.is_empty() && equals_chars(*c, t[0], ic) && m(&t[1..], &p[1..], ic),
            Some((_, 1)) => !t.is_empty() && m(&t[1..], &p[1..], ic),
            Some(_) => (0..=t.len()).any(|k| m(&t[k..], &p[1..], ic)),
        }
    }
    Ok(Some(m(&t, &compiled, ignore_case)))
}

/// `CompareMode.equalsChars`: equal, or (ignoring case) equal upper or lower case per character (Java's
/// `Character.toUpperCase` / `toLowerCase`, the simple one-character mappings).
fn equals_chars(a: char, b: char, ignore_case: bool) -> bool {
    fn simple(c: char, upper: bool) -> char {
        // the one full mapping longer than a character whose simple mapping differs from the character itself
        if !upper && c == '\u{130}' {
            return 'i';
        }
        let mut it: Box<dyn Iterator<Item = char>> =
            if upper { Box::new(c.to_uppercase()) } else { Box::new(c.to_lowercase()) };
        match (it.next(), it.next()) {
            (Some(x), None) => x,
            _ => c,
        }
    }
    // CompareLike.compare: the characters themselves, then `compareMode.equalsChars` (the collator's, when set)
    a == b
        || match crate::value::compare_mode::collated_equals_chars(a, b, ignore_case) {
            Some(equal) => equal,
            None => ignore_case && (simple(a, true) == simple(b, true) || simple(a, false) == simple(b, false)),
        }
}

/// The negation of an integer value of the given type, `None` when it overflows the type.
fn negate_in(x: i64, value_type: i32) -> Option<i64> {
    let min = match value_type {
        vt::TINYINT => i8::MIN as i64,
        vt::SMALLINT => i16::MIN as i64,
        vt::INTEGER => i32::MIN as i64,
        _ => i64::MIN,
    };
    if x == min { None } else { Some(-x) }
}

fn overflow(s: &str) -> DbException {
    DbException::get(message::NUMERIC_VALUE_OUT_OF_RANGE_1, &[s])
}

/// Evaluates a constant expression (`Expression.optimize` folding constants).
pub fn fold(e: &Ex) -> R<Value> {
    eval_pure(e, &mut |x| fold(x))
}

/// `Expression.getValue(session)`.
pub fn eval(ctx: &mut Ctx, e: &Ex) -> R<Value> {
    Ok(match e {
        Ex::Const(v) | Ex::Typed(v, _) => v.clone(),
        Ex::Default => return Err(DbException::internal("DEFAULT outside VALUES")),
        Ex::OnDuplicate { column, .. } => match ctx.on_duplicate_row.as_ref().and_then(|r| r.get(*column)) {
            Some(Some(v)) => v.clone(),
            Some(None) => Value::Null,
            // OnDuplicateKeyValues.getValue: no INSERT row (a plain UPDATE)
            None => {
                let t = ctx.tables.first().copied().flatten().unwrap_or(0);
                return Err(DbException::get(
                    message::FEATURE_NOT_SUPPORTED_1,
                    &[&format!("VALUES({})", ctx.db.table(t).columns[*column].name)],
                ));
            }
        },
        Ex::Param(i) => ctx
            .params
            .get(*i)
            .cloned()
            .ok_or_else(|| DbException::get(message::PARAMETER_NOT_SET_1, &[&format!("#{}", i + 1)]))?,
        Ex::Col { filter, column, .. } => match &ctx.rows[*filter] {
            Some(r) => r.values.get(*column).cloned().flatten().unwrap_or(Value::Null),
            None => Value::Null,
        },
        Ex::RowId { filter, .. } => match &ctx.rows[*filter] {
            Some(r) => Value::Bigint(r.key),
            None => Value::Null,
        },
        Ex::Outer { depth, filter, column, .. } => {
            let level = ctx.outer.len().checked_sub(*depth).ok_or_else(|| DbException::internal("outer level"))?;
            match &ctx.outer[level][*filter] {
                Some(r) => r.values.get(*column).cloned().flatten().unwrap_or(Value::Null),
                None => Value::Null,
            }
        }
        Ex::Subquery { query, correlated } => {
            // `Subquery.getValue`: no row is NULL, more than one an error
            let n = query.visible;
            let rows = if *correlated {
                run_correlated(ctx, query)?.into_iter().map(|r| subquery_row_value(r, n)).collect()
            } else {
                subquery_values(ctx, query)?
            };
            match rows.len() {
                // nullValue: NULL, or a row of NULLs
                0 if n == 1 => Value::Null,
                0 => Value::Row(vec![Value::Null; n]),
                1 => rows.into_iter().next().unwrap(),
                _ => return Err(DbException::get(message::SCALAR_SUBQUERY_CONTAINS_MORE_THAN_ONE_ROW, &[])),
            }
        }
        // UniquePredicate.getValue
        Ex::Unique { query, nulls, .. } => {
            let rows = run_correlated(ctx, query)?;
            let n = query.visible;
            let mut seen: Vec<Vec<Value>> = Vec::new();
            for mut r in rows {
                r.truncate(n);
                match nulls {
                    NullsDistinct::Distinct if r.iter().any(Value::is_null) => continue,
                    NullsDistinct::AllDistinct if r.iter().all(Value::is_null) => continue,
                    _ => {}
                }
                let pos = seen.binary_search_by(|x| compare_rows_values(x, &r));
                match pos {
                    Ok(_) => return Ok(Value::Boolean(false)),
                    Err(i) => seen.insert(i, r),
                }
            }
            Value::Boolean(true)
        }
        Ex::Exists { query, correlated } => {
            let any = if *correlated {
                !run_correlated(ctx, query)?.is_empty()
            } else {
                let key = &**query as *const PreparedSelect as usize;
                match ctx.subqueries.get(&key) {
                    Some(v) => !v.is_empty(),
                    None => {
                        let n = run_correlated(ctx, query)?.len();
                        ctx.subqueries.insert(key, vec![Value::Null; n.min(1)]);
                        n > 0
                    }
                }
            };
            Value::Boolean(any)
        }
        Ex::InQuery { left, not, query, correlated, all, compare } => {
            let (not, all) = (*not, *all);
            let single = query.visible == 1;
            let rows: Vec<Value> = if single {
                if *correlated {
                    run_correlated(ctx, query)?.into_iter().map(|mut r| r.swap_remove(0)).collect()
                } else {
                    subquery_values(ctx, query)?
                }
            } else {
                run_correlated(ctx, query)?
                    .into_iter()
                    .map(|mut r| {
                        r.truncate(query.visible);
                        Value::Row(r)
                    })
                    .collect()
            };
            if rows.is_empty() {
                return Ok(Value::Boolean(not ^ all));
            }
            let mut l = eval(ctx, left)?;
            // a one-field row value against a one-column query is its field
            if let Value::Row(vs) = &l {
                if vs.len() == 1 && single {
                    l = vs[0].clone();
                }
            }
            // ConditionInQuery.getNullSafeValueSlow
            if matches!(compare, CompareType::EqualNullSafe | CompareType::NotEqualNullSafe) {
                let searched = all == (*compare == CompareType::NotEqualNullSafe);
                for v in &rows {
                    // SessionLocal.areEqual
                    let equal = compare_values_bool(CompareType::EqualNullSafe, &l, v)? == Value::Boolean(true);
                    if equal == searched {
                        return Ok(Value::Boolean(not == all));
                    }
                }
                return Ok(Value::Boolean(not ^ all));
            }
            // ConditionInQuery.getValue: Value.containsNull
            if ops::contains_null(&l) {
                return Ok(Value::Null);
            }
            // getValueSlow
            let searched = !all;
            let mut has_null = false;
            for v in &rows {
                match compare_values_bool(*compare, &l, v)? {
                    Value::Null => has_null = true,
                    Value::Boolean(b) if b == searched => return Ok(Value::Boolean(not == all)),
                    _ => {}
                }
            }
            if has_null { Value::Null } else { Value::Boolean(not ^ all) }
        }
        Ex::Agg { slot } => ctx.aggregate_values.get(*slot).cloned().unwrap_or(Value::Null),
        Ex::DomainValue(_) => ctx.domain_value.clone(),
        Ex::Rownum => Value::Bigint(ctx.rownum),
        Ex::Variable(name, _) => ctx.variables.get(name).cloned().unwrap_or(Value::Null),
        Ex::SetVariable(name, e, _) => {
            let v = eval(ctx, e)?;
            // SessionLocal.setVariable: a NULL value removes the variable
            if v.is_null() {
                ctx.variables.remove(name);
            } else {
                ctx.variables.insert(name.clone(), v.clone());
            }
            PENDING_VARIABLES.with(|p| p.borrow_mut().push((name.clone(), v.clone())));
            v
        }
        Ex::ArrayQuery { query, type_info, .. } => {
            let rows = run_correlated(ctx, query)?;
            let c = type_info.component();
            let list = rows
                .into_iter()
                .map(|mut r| ops::convert_to(&r.swap_remove(0), &c, Conversion::Cast, None))
                .collect::<R<Vec<_>>>()?;
            Value::Array(list)
        }
        Ex::DomainCast(x, t, d) => {
            let v = eval(ctx, x)?;
            let v = ops::convert_to(&v, t, Conversion::Cast, None)?;
            check_domain(ctx, *d, &v)?;
            v
        }
        Ex::SeqValue { id, current: true } => {
            // SessionLocal.getCurrentValueFor
            match ctx.db.current_value_for.get(&(ctx.session_id, *id)) {
                Some(v) => v.clone(),
                None => {
                    let sql = ctx.db.sequences.get(id).map(|s| s.sql()).unwrap_or_default();
                    return Err(DbException::get(message::CURRENT_SEQUENCE_VALUE_IS_NOT_DEFINED_IN_SESSION_1, &[&sql]));
                }
            }
        }
        Ex::SeqValue { id, current: false } => {
            // SessionLocal.getNextValueFor: one value per sequence and row of the command
            let key = *id;
            let value = match ctx.next_value_for.get(&key) {
                Some((row, v)) if *row == ctx.row_number && !ctx.db.mode.next_value_returns_different_values => {
                    v.clone()
                }
                _ => {
                    let v = ctx.db.sequence_next(*id, ctx.tx)?;
                    ctx.next_value_for.insert(key, (ctx.row_number, v.clone()));
                    v
                }
            };
            ctx.db.current_value_for.insert((ctx.session_id, *id), value.clone());
            value
        }
        Ex::Now { function: f @ (DateTimeFunction::SysDate | DateTimeFunction::SysTimestamp), scale } => {
            // CompatibilityDateTimeValueFunction.getValue: the command's timestamp at the JVM default zone's offset
            let mut v = ctx.now.clone();
            if let Value::TimestampTz { date_value, time_nanos, offset_seconds } = v {
                let epoch = crate::util::date_time::get_epoch_seconds(date_value, time_nanos, offset_seconds);
                let new = crate::util::date_time::default_time_zone().offset_utc(epoch);
                if offset_seconds != new {
                    v = crate::util::date_time::timestamp_time_zone_at_offset(
                        date_value,
                        time_nanos,
                        offset_seconds,
                        new,
                    );
                }
            }
            if *f == DateTimeFunction::SysDate {
                match v {
                    Value::TimestampTz { date_value, time_nanos, .. } => {
                        Value::Timestamp { date_value, time_nanos: time_nanos / 1_000_000_000 * 1_000_000_000 }
                    }
                    other => other,
                }
            } else {
                ops::convert_to(&v, &now_type(*f, *scale), Conversion::Cast, None)?
            }
        }
        Ex::Now { function, scale } => ops::convert_to(&ctx.now, &now_type(*function, *scale), Conversion::Cast, None)?,
        // JsonConstructorFunction.jsonArray: a single subquery argument contributes all its rows
        Ex::Call(Builtin::JsonArray { absent_on_null }, args, _)
            if args.len() == 1
                && match &args[0] {
                    Ex::Subquery { .. } => true,
                    Ex::Call(Builtin::FormatJson, a, _) => matches!(a.first(), Some(Ex::Subquery { .. })),
                    _ => false,
                } =>
        {
            let (query, format) = match &args[0] {
                Ex::Subquery { query, .. } => (query, false),
                Ex::Call(_, a, _) => match &a[0] {
                    Ex::Subquery { query, .. } => (query, true),
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            };
            let rows = run_correlated(ctx, query)?;
            let mut out = vec![b'['];
            for mut r in rows {
                let mut v = r.swap_remove(0);
                if format {
                    v = builtin::format_json(&v)?;
                }
                builtin::json_array_append(&mut out, &v, *absent_on_null)?;
            }
            out.push(b']');
            Value::Json(out)
        }
        Ex::Call(b, args, _) if b.needs_session() => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval(ctx, a)?);
            }
            eval_session(ctx, *b, &vals)?
        }
        Ex::General(g) => match g {
            GeneralValue::CurrentSchema => Value::Varchar(ctx.schema.clone()),
            GeneralValue::CurrentCatalog => Value::Varchar(ctx.catalog.clone()),
            // CurrentGeneralValueSpecification: the user and the public role, in lower case under DATABASE_TO_LOWER
            GeneralValue::CurrentUser | GeneralValue::SessionUser | GeneralValue::SystemUser => {
                Value::Varchar(crate::engine::db_settings::sys(&ctx.user))
            }
            GeneralValue::CurrentRole => Value::Varchar(crate::engine::db_settings::sys("PUBLIC")),
            // CurrentGeneralValueSpecification.CURRENT_PATH: the quoted schemas of the search path
            GeneralValue::CurrentPath => {
                Value::Varchar(ctx.search_path.iter().flatten().map(|n| quoted(n)).collect::<Vec<_>>().join(","))
            }
        },
        _ => return eval_pure(e, &mut |x| eval(ctx, x)),
    })
}

/// `ScriptCommand.combineClob` / `combineBlob(conn, id)`: the parts of the LOB `id` in the session's
/// `SYSTEM_LOB_STREAM` temporary table (`SELECT CDATA|BDATA FROM SYSTEM_LOB_STREAM WHERE ID = ? AND ... IS NOT NULL
/// ORDER BY PART`), joined; a negative id is NULL.
fn combine_lob(ctx: &mut Ctx, helper: SessionHelper, id: &Value) -> R<Value> {
    let id = builtin::get_int(id)?;
    if id < 0 {
        return Ok(Value::Null);
    }
    let table = ctx.db.temp_tables.get(&ctx.session_id).and_then(|m| m.get("SYSTEM_LOB_STREAM")).copied();
    let Some(table) = table else {
        return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &["SYSTEM_LOB_STREAM"]));
    };
    let mut parts: Vec<(i32, Value)> = Vec::new();
    for row in ctx.db.table_rows(ctx.tx, table)? {
        let col = |i: usize| row.values.get(i).cloned().flatten().unwrap_or(Value::Null);
        if builtin::get_int(&col(0))? != id {
            continue;
        }
        let data = col(if helper == SessionHelper::CombineClob { 2 } else { 3 });
        if !data.is_null() {
            parts.push((builtin::get_int(&col(1))?, data));
        }
    }
    parts.sort_by_key(|p| p.0);
    Ok(match helper {
        SessionHelper::CombineClob => {
            let mut text = String::new();
            for (_, d) in &parts {
                text.push_str(&ops::string_of(d)?);
            }
            Value::Clob {
                char_length: text.chars().count() as i64,
                octet_length: text.len() as i64,
                data: crate::value::LobData::Small(text.into_bytes()),
            }
        }
        SessionHelper::CombineBlob => {
            let mut bytes = Vec::new();
            for (_, d) in &parts {
                if let Value::Varbinary(b) = d {
                    bytes.extend_from_slice(b);
                }
            }
            Value::Blob { octet_length: bytes.len() as i64, data: crate::value::LobData::Small(bytes) }
        }
    })
}

/// `getValue(session)` of a function of `expression::builtin` that reads the session.
fn eval_session(ctx: &mut Ctx, b: Builtin, v: &[Value]) -> R<Value> {
    if !matches!(b, Builtin::LastInsertId | Builtin::CsvWrite | Builtin::FileRead | Builtin::FileWrite)
        && v.first().is_some_and(Value::is_null)
    {
        return Ok(Value::Null);
    }
    Ok(match b {
        Builtin::Java(j) if crate::schema::function_alias::needs_connection(j.method) => {
            let mut conn = super::dml::FiringSession::for_method(ctx);
            crate::schema::function_alias::call_with_connection(j.method, v, &mut conn)?
        }
        Builtin::Java(j) => {
            let helper = crate::schema::function_alias::method(j.method).session.expect("a session helper");
            combine_lob(ctx, helper, &v[0])?
        }
        Builtin::Rand => {
            let random = ctx.db.randoms.entry(ctx.session_id).or_insert_with(builtin::JavaRandom::unseeded);
            if let Some(seed) = v.first() {
                random.set_seed(builtin::get_int(seed)? as i64);
            }
            Value::Double(random.next_double())
        }
        Builtin::CsvWrite => super::csv_function::csv_write(ctx, v)?,
        Builtin::FileRead => super::csv_function::file_read(ctx, v)?,
        Builtin::FileWrite => super::csv_function::file_write(ctx, v)?,
        Builtin::Autocommit => Value::Boolean(ctx.auto_commit),
        Builtin::H2Version => Value::Varchar("2.3.230".into()),
        // Database.lockMode: LOCK_MODE_OFF or LOCK_MODE_READ_COMMITTED
        Builtin::LockMode => Value::Integer(if ctx.db.lock_mode_off() { 0 } else { 3 }),
        Builtin::LockTimeout => Value::Integer(ctx.lock_timeout),
        Builtin::ReadOnly => Value::Boolean(ctx.db.is_read_only()),
        Builtin::SessionId => Value::Integer(ctx.session_id),
        // SessionLocal.getTransactionId: the sequence number of a transaction with changes
        Builtin::TransactionId => {
            if ctx.db.store.has_changes(ctx.tx).map_err(crate::engine::database::store_error)? {
                Value::Varchar(ctx.tx.sequence_num.to_string())
            } else {
                Value::Null
            }
        }
        // SessionControlFunction.getValue
        Builtin::AbortSession | Builtin::CancelSession => {
            if !ctx.db.users.get(&ctx.user).is_some_and(|u| u.admin) {
                return Err(DbException::get(message::ADMIN_RIGHTS_REQUIRED, &[]));
            }
            let target = builtin::get_int(&v[0])?;
            let abort = b == Builtin::AbortSession;
            // a session with a command: running one, or waiting for a lock in it
            let busy = ctx.db.session_infos.get(&target).is_some_and(|i| i.statement.is_some());
            let control = crate::engine::cancel::Control::find(&ctx.db.name, target);
            if !ctx.db.session_infos.contains_key(&target) || (!abort && !busy) {
                return Ok(Value::Boolean(false));
            }
            if busy {
                if let Some(c) = &control {
                    c.cancel_current();
                }
            }
            if abort {
                match &control {
                    // its operation runs (this call is its guest at a checkpoint): the operation ends first, with
                    // DATABASE_IS_CLOSED, then the TCP server closes the session
                    Some(c) if c.is_running() => c.abort_later(),
                    c => {
                        if let Some(c) = c {
                            c.mark_aborted();
                        }
                        ctx.db.abort_session(target)?;
                    }
                }
            }
            Value::Boolean(true)
        }
        // CompatibilitySequenceValueFunction.getValue
        Builtin::CompatSeqValue { current } => {
            let text = |v: &Value| ops::string_of(v);
            let (schema, name) = match v.get(1) {
                Some(b) => (text(&v[0])?, text(b)?),
                None => {
                    let sql = text(&v[0])?;
                    let settings = super::parser::ParserSettings::default();
                    let e = super::parser::Parser::new(settings).parse_expression(&sql, false)?;
                    match e {
                        Expression::Column(crate::expression::ExpressionColumn {
                            table: Some(t),
                            column: Some(c),
                            ..
                        }) => (t, c),
                        Expression::Column(crate::expression::ExpressionColumn {
                            table: None,
                            column: Some(_),
                            ..
                        }) => (ctx.schema.clone(), sql),
                        _ => return Err(crate::message::syntax_error_expected(&sql, 1, "")),
                    }
                }
            };
            let schema = if ctx.db.schemas.contains_key(&schema) {
                schema
            } else {
                let upper = crate::util::string_utils::to_upper_english(&schema);
                ctx.db.schema(&upper)?;
                upper
            };
            let id = match ctx.db.find_sequence(&schema, &name) {
                Some(id) => id,
                None => {
                    let upper = crate::util::string_utils::to_upper_english(&name);
                    ctx.db
                        .find_sequence(&schema, &upper)
                        .ok_or_else(|| DbException::get(message::SEQUENCE_NOT_FOUND_1, &[&upper]))?
                }
            };
            let value = if current {
                eval(ctx, &Ex::SeqValue { id, current: true })?
            } else {
                // getNextValueFor(sequence, null): a new value each time
                let v = ctx.db.sequence_next(id, ctx.tx)?;
                ctx.db.current_value_for.insert((ctx.session_id, id), v.clone());
                v
            };
            let t =
                if ctx.db.mode.decimal_sequences { TypeInfo::get(vt::NUMERIC, 19, 0, None) } else { TypeInfo::BIGINT };
            ops::convert_to(&value, &t, Conversion::Convert, None)?
        }
        // TableInfoFunction.getValue
        Builtin::TableInfo { function } => {
            if v.get(1).is_some_and(Value::is_null) {
                return Ok(Value::Null);
            }
            let text = ops::string_of(&v[0])?;
            let (schema, name) = split_table_name(&text, &ctx.db.db_settings);
            let schema = schema.unwrap_or_else(|| ctx.schema.clone());
            let Some(table) = ctx.db.find_table(&schema, &name) else {
                return Err(DbException::get(message::TABLE_OR_VIEW_NOT_FOUND_1, &[&text]));
            };
            if function == 0 {
                let size = ctx
                    .db
                    .store
                    .store()
                    .disk_space_used(ctx.db.table(table).primary.map, false)
                    .map_err(crate::engine::database::store_error)?;
                return Ok(Value::Bigint(size));
            }
            let column_name = ops::string_of(&v[1])?;
            let Some(column) = ctx.db.table(table).column_index(&column_name) else {
                return Err(DbException::get(message::COLUMN_NOT_FOUND_1, &[&column_name]));
            };
            // MVSpatialIndex.getEstimatedBounds: the bounds of the keys of the root page, single precision
            let spatial = ctx.db.table(table).indexes.iter().copied().find(|i| {
                let x = &ctx.db.indexes[i];
                matches!(x.storage, IndexStorage::Spatial(_)) && x.columns.first().is_some_and(|c| c.column_id == column)
            });
            let Some(index) = spatial else { return Ok(Value::Null) };
            let bounds = ctx.db.spatial_estimated_bounds(ctx.tx, index)?;
            match bounds {
                Some(b) => Value::Geometry(crate::util::geometry::envelope2wkb(b.map(f64::from))),
                None => Value::Null,
            }
        }
        // DBObjectFunction.getValue
        Builtin::DbObject { function } => {
            if !ctx.db.users.get(&ctx.user).is_some_and(|u| u.admin) {
                return Err(DbException::get(message::ADMIN_RIGHTS_REQUIRED, &[]));
            }
            let s = |v: &Value| if v.is_null() { None } else { ops::string_of(v).ok() };
            let (Some(object_type), Some(a)) = (s(&v[0]), s(&v[1])) else { return Ok(Value::Null) };
            let found = match v.get(2) {
                Some(x) => match s(x) {
                    Some(name) => ctx.db.find_db_object(&object_type, Some(&a), &name),
                    None => None,
                },
                None => ctx.db.find_db_object(&object_type, None, &a),
            };
            match (found, function) {
                (None, _) => Value::Null,
                (Some(Err(id)), 0) => Value::Integer(id),
                (Some(Err(_)), 1) => Value::Null,
                (Some(obj), _) if function >= 2 => {
                    // getDbObjectSize: MVTable.getDiskSpaceUsed(total, approximate) / MVIndex.getDiskSpaceUsed
                    let (total, approximate) = (function == 3 || function == 5, function >= 4);
                    let size = |map| {
                        ctx.db
                            .store
                            .store()
                            .disk_space_used(map, approximate)
                            .map_err(crate::engine::database::store_error)
                    };
                    let mut n = 0i64;
                    match obj {
                        Ok(crate::engine::database::ObjectRef::Table(id)) => {
                            let t = ctx.db.table(id);
                            n += size(t.primary.map)?;
                            if total {
                                for ix in &t.indexes {
                                    if let crate::schema::IndexStorage::Secondary(m) | crate::schema::IndexStorage::Spatial(m) = ctx.db.indexes[ix].storage {
                                        n += size(m)?;
                                    }
                                }
                            }
                        }
                        Ok(crate::engine::database::ObjectRef::Index(id)) => {
                            let ix = &ctx.db.indexes[&id];
                            n += match ix.storage {
                                crate::schema::IndexStorage::Secondary(m) => size(m)?,
                                crate::schema::IndexStorage::Delegate => size(ctx.db.table(ix.table_id).primary.map)?,
                                crate::schema::IndexStorage::Spatial(m) => size(m)?,
                            };
                        }
                        _ => {}
                    }
                    Value::Bigint(n)
                }
                (Some(Err(_)), _) => Value::Null,
                (Some(Ok(obj)), 0) => Value::Integer(ctx.db.meta_row(obj).0),
                (Some(Ok(obj)), _) => Value::Varchar(ctx.db.meta_row(obj).2),
            }
        }
        // DataTypeSQLFunction.getValue
        Builtin::DataTypeSql => {
            let s = |v: &Value| if v.is_null() { None } else { ops::string_of(v).ok() };
            let (Some(schema), Some(name), Some(object_type), Some(id)) = (s(&v[0]), s(&v[1]), s(&v[2]), s(&v[3]))
            else {
                return Ok(Value::Null);
            };
            let Some(sc) = ctx.db.schemas.get(&schema) else { return Ok(Value::Null) };
            let t = match object_type.as_str() {
                "CONSTANT" if id == "TYPE" => sc.constants.get(&name).map(|k| ops::type_of(&ctx.db.constants[k].value)),
                "DOMAIN" if id == "TYPE" => sc.domains.get(&name).map(|d| ctx.db.domains[d].type_info.clone()),
                "TABLE" => {
                    let types: Option<Vec<TypeInfo>> = match (sc.tables.get(&name), sc.views.get(&name)) {
                        (Some(t), _) => Some(ctx.db.table(*t).columns.iter().map(|c| c.type_info.clone()).collect()),
                        (None, Some(v)) => Some(ctx.db.views[v].columns.iter().map(|c| c.1.clone()).collect()),
                        _ => None,
                    };
                    match (types, id.parse::<usize>()) {
                        (Some(ts), Ok(o)) if o >= 1 && o <= ts.len() => Some(ts[o - 1].clone()),
                        _ => None,
                    }
                }
                // a routine is named <alias>_<ordinal of its Java method>; registered methods take no connection
                "ROUTINE" => name.rfind('_').and_then(|idx| {
                    let alias = ctx.db.function_aliases.get(sc.functions.get(&name[..idx])?)?;
                    let ordinal = name[idx + 1..].parse::<i32>().ok()?;
                    let methods = alias.java_methods().ok()?;
                    if ordinal < 1 || ordinal as usize > methods.len() {
                        return None;
                    }
                    let m = crate::schema::function_alias::method(methods[ordinal as usize - 1]);
                    if id == "RESULT" {
                        return Some(m.ret.type_info());
                    }
                    let o = id.parse::<i32>().ok()?;
                    if o < 1 {
                        return None;
                    }
                    m.params.get(o as usize - 1).map(|p| p.type_info())
                }),
                _ => None,
            };
            match t {
                Some(t) => Value::Varchar(t.sql()),
                None => Value::Null,
            }
        }
        Builtin::Identity { .. } => ctx.db.last_identity.get(&ctx.session_id).cloned().unwrap_or(Value::Null),
        Builtin::LastIdentity { kind } => {
            let last = ctx.db.last_identity.get(&ctx.session_id).cloned().unwrap_or(Value::Null);
            if kind == 2 {
                if last.is_null() {
                    return Err(DbException::get(
                        message::CURRENT_SEQUENCE_VALUE_IS_NOT_DEFINED_IN_SESSION_1,
                        &["lastval()"],
                    ));
                }
                ops::convert_to(&last, &TypeInfo::BIGINT, Conversion::Convert, None)?
            } else {
                let t = TypeInfo::get(vt::NUMERIC, if kind == 0 { 38 } else { 31 }, 0, None);
                ops::convert_to(&last, &t, Conversion::Convert, None)?
            }
        }
        // FunctionsMySQL.LAST_INSERT_ID
        Builtin::LastInsertId => match v.first() {
            None => match ctx.db.last_identity.get(&ctx.session_id) {
                None | Some(Value::Null) => Value::Bigint(0),
                Some(x) => ops::convert_to(x, &TypeInfo::BIGINT, Conversion::Convert, None)?,
            },
            Some(Value::Null) => {
                ctx.db.last_identity.insert(ctx.session_id, Value::Null);
                Value::Null
            }
            Some(x) => {
                let r = ops::convert_to(x, &TypeInfo::BIGINT, Conversion::Convert, None)?;
                ctx.db.last_identity.insert(ctx.session_id, r.clone());
                r
            }
        },
        Builtin::SysGuid => {
            let mut bytes = vec![0u8; 16];
            builtin::JavaRandom::unseeded().next_bytes(&mut bytes);
            // ValueUuid.getNewRandom: version 4, IETF variant
            bytes[6] = (bytes[6] & 0x0f) | 0x40;
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            Value::Varbinary(bytes)
        }
        Builtin::SecureRand => {
            // MathUtils.secureRandomBytes: at least one byte
            let n = builtin::get_int(&v[0])?.max(1) as usize;
            let mut bytes = vec![0u8; n];
            builtin::JavaRandom::unseeded().next_bytes(&mut bytes);
            Value::Varbinary(bytes)
        }
        _ => return Err(DbException::internal("not a session function")),
    })
}

/// `Value.negate()`.
fn negate_value(v: Value) -> R<Value> {
    Ok(match v {
        Value::Null => Value::Null,
        Value::Integer(i) | Value::Enum { ordinal: i, .. } => {
            Value::Integer(i.checked_neg().ok_or_else(|| overflow(&i.to_string()))?)
        }
        Value::Bigint(i) => Value::Bigint(i.checked_neg().ok_or_else(|| overflow(&i.to_string()))?),
        Value::Tinyint(i) => Value::Tinyint(i.checked_neg().ok_or_else(|| overflow(&i.to_string()))?),
        Value::Smallint(i) => Value::Smallint(i.checked_neg().ok_or_else(|| overflow(&i.to_string()))?),
        // ValueDouble.get / ValueReal.get: -0.0 is 0.0
        Value::Double(d) => Value::Double(-d + 0.0),
        Value::Real(f) => Value::Real(-f + 0.0),
        Value::Numeric { unscaled, scale } => {
            let bd = crate::util::big_decimal::BigDecimal::from_unscaled_bytes(&unscaled, scale).negate();
            Value::Numeric { unscaled: bd.unscaled_bytes(), scale: bd.scale }
        }
        // ValueInterval.negate
        Value::Interval { qualifier, negative, leading, remaining } => {
            Value::Interval { qualifier, negative: !negative && (leading != 0 || remaining != 0), leading, remaining }
        }
        Value::Decfloat { unscaled, scale, special: 0 } => {
            let bd = crate::util::big_decimal::BigDecimal::from_unscaled_bytes(&unscaled, scale).negate();
            ops::decfloat_of(&bd)
        }
        // infinities change sign, NaN stays
        Value::Decfloat { unscaled, scale, special } => {
            Value::Decfloat { unscaled, scale, special: if special == -1 { -1 } else { -5 - special } }
        }
        // ValueBoolean.negate
        Value::Boolean(b) => Value::Boolean(!b),
        _ => return Err(DbException::unsupported("negating this type")),
    })
}

/// Evaluates an expression that does not read the context, its operands through `ev`.
fn eval_pure(e: &Ex, ev: &mut dyn FnMut(&Ex) -> R<Value>) -> R<Value> {
    Ok(match e {
        Ex::Const(v) | Ex::Typed(v, _) => v.clone(),
        Ex::Neg(x) => negate_value(ev(x)?)?,
        Ex::Bin(op, a, b) => {
            let (x, y) = (ev(a)?, ev(b)?);
            if x.is_null() || y.is_null() {
                return Ok(Value::Null);
            }
            let t = ops::higher_order(ops::value_type(&x), ops::value_type(&y));
            let t = if t == vt::ENUM { vt::INTEGER } else { t };
            match t {
                vt::TINYINT | vt::SMALLINT | vt::INTEGER | vt::BIGINT => {
                    let (p, q) = (ops::get_long(&x)?, ops::get_long(&y)?);
                    let r = match op {
                        BinaryOp::Plus => p.checked_add(q),
                        BinaryOp::Minus => p.checked_sub(q),
                        BinaryOp::Multiply => p.checked_mul(q),
                        BinaryOp::Divide => {
                            if q == 0 {
                                return Err(DbException::get(message::DIVISION_BY_ZERO_1, &[&ops::get_trace_sql(&x)]));
                            }
                            p.checked_div(q)
                        }
                    }
                    .ok_or_else(|| overflow(&format!("{p} {q}")))?;
                    // ValueTinyint / ValueSmallint / ValueInteger checkRange: the result keeps the operation's type
                    ops::convert_to(&Value::Bigint(r), &TypeInfo::of(t), Conversion::Convert, None)?
                }
                _ => return Err(DbException::unsupported("arithmetic on this type")),
            }
        }
        Ex::NumOp(op, a, b, t) => {
            let (x, y) = (ev(a)?, ev(b)?);
            if x.is_null() || y.is_null() {
                return Ok(Value::Null);
            }
            numeric_operation(*op, &x, &y, t)?
        }
        Ex::IntervalOp(o, a, b, t) => {
            let (x, y) = (ev(a)?, ev(b)?);
            let rt = interval_op::result_type(*o, &ops::type_of(&x), &ops::type_of(&y), t.as_ref());
            interval_op::get_value(*o, &x, &y, t.as_ref(), &rt)?
        }
        Ex::Concat(list) if list.len() >= 2 => {
            let values = list.iter().map(|x| ev(x)).collect::<R<Vec<_>>>()?;
            if values.iter().any(|v| matches!(v, Value::Array(_))) {
                // ConcatenationOperation of arrays: every operand converted to ARRAY
                if values.iter().any(Value::is_null) {
                    return Ok(Value::Null);
                }
                let mut out = Vec::new();
                for v in values {
                    match v {
                        Value::Array(l) => out.extend(l),
                        other => out.push(other),
                    }
                }
                let types: Vec<TypeInfo> = out.iter().map(ops::type_of).collect();
                let c = TypeInfo::higher_of(&types)?;
                let out = out.iter().map(|x| ops::convert_to(x, &c, Conversion::Cast, None)).collect::<R<Vec<_>>>()?;
                return Ok(Value::Array(out));
            }
            if values.iter().any(Value::is_null) {
                return Ok(Value::Null);
            }
            // ConcatenationOperation.getValue of a VARBINARY concatenation (every operand a binary string)
            if values.iter().all(|v| matches!(v, Value::Varbinary(_) | Value::Binary(_))) {
                let mut b = Vec::new();
                for v in values {
                    if let Value::Varbinary(x) | Value::Binary(x) = v {
                        b.extend(x);
                    }
                }
                return Ok(Value::Varbinary(b));
            }
            let mut s = String::new();
            for v in values {
                s.push_str(&ops::string_of(&v)?);
            }
            Value::Varchar(s)
        }
        Ex::Concat(list) => {
            let mut s = String::new();
            for x in list {
                let v = ev(x)?;
                if v.is_null() {
                    return Ok(Value::Null);
                }
                s.push_str(&ops::string_of(&v)?);
            }
            Value::Varchar(s)
        }
        Ex::Cmp(t, a, b) => {
            if let (Ex::Row(ra), Ex::Row(rb)) = (&**a, &**b) {
                return compare_rows(ev, *t, ra, rb);
            }
            let (x, y) = (ev(a)?, ev(b)?);
            compare_values_bool(*t, &x, &y)?
        }
        // ExpressionList (not an array): a row value
        Ex::Row(items) => {
            let mut vs = Vec::with_capacity(items.len());
            for x in items {
                vs.push(ev(x)?);
            }
            Value::Row(vs)
        }
        // ExpressionList.getValue: ValueArray.get(componentType, values)
        Ex::Array(items, t) => {
            let c = t.component();
            let mut list = Vec::with_capacity(items.len());
            for x in items {
                let v = ev(x)?;
                list.push(if c.value_type == vt::UNKNOWN {
                    v
                } else {
                    ops::convert_to(&v, &c, Conversion::Cast, None)?
                });
            }
            Value::Array(list)
        }
        // FieldReference.getValue
        Ex::Field(a, ordinal, name, _) => match (ev(a)?, ordinal) {
            (Value::Null, _) => Value::Null,
            (Value::Row(items), Some(o)) => items.get(*o).cloned().unwrap_or(Value::Null),
            (v, _) => {
                let j = ops::convert_to(&v, &TypeInfo::get(vt::JSON, -1, -1, None), Conversion::Convert, None)?;
                match &j {
                    Value::Json(b) => match crate::util::json::parse_bytes(b) {
                        Some(crate::util::json::Json::Object(members)) => {
                            match members.iter().find(|(k, _)| k == name) {
                                Some((_, x)) => Value::Json(crate::util::json::to_bytes(x)),
                                None => Value::Null,
                            }
                        }
                        _ => Value::Null,
                    },
                    _ => Value::Null,
                }
            }
        },
        Ex::ArrayElement(a, i, _) => {
            let (l, r) = (ev(a)?, ev(i)?);
            if l.is_null() || r.is_null() {
                return Ok(Value::Null);
            }
            let element = ops::get_long(&ops::convert_to(&r, &TypeInfo::INTEGER, Conversion::Convert, None)?)?;
            match l {
                Value::Array(list) => {
                    let n = list.len() as i64;
                    if element >= 1 && element <= n {
                        list[(element - 1) as usize].clone()
                    } else {
                        return Err(DbException::get(
                            message::ARRAY_ELEMENT_ERROR_2,
                            &[&element.to_string(), &format!("1..{n}")],
                        ));
                    }
                }
                // a JSON array's element (NULL when there is none)
                Value::Json(b) => match crate::util::json::parse_bytes(&b) {
                    Some(crate::util::json::Json::Array(items)) if element >= 1 && element as usize <= items.len() => {
                        Value::Json(crate::util::json::to_bytes(&items[element as usize - 1]))
                    }
                    _ => Value::Null,
                },
                _ => Value::Null,
            }
        }
        Ex::And(list, _) => {
            let mut result = Some(true);
            for x in list {
                match bool_of(&ev(x)?)? {
                    Some(false) => return Ok(Value::Boolean(false)),
                    None => result = None,
                    _ => {}
                }
            }
            result.map_or(Value::Null, Value::Boolean)
        }
        Ex::Or(list, _) => {
            let mut result = Some(false);
            for x in list {
                match bool_of(&ev(x)?)? {
                    Some(true) => return Ok(Value::Boolean(true)),
                    None => result = None,
                    _ => {}
                }
            }
            result.map_or(Value::Null, Value::Boolean)
        }
        Ex::Not(x) => match bool_of(&ev(x)?)? {
            None => Value::Null,
            Some(b) => Value::Boolean(!b),
        },
        Ex::IsNull(x, not) => {
            // NullPredicate.getValue: a row value is NULL when every field is (NOT NULL: none is)
            match ev(x)? {
                Value::Row(vs) => Value::Boolean(vs.iter().all(|v| v.is_null() != *not)),
                v => Value::Boolean(v.is_null() != *not),
            }
        }
        Ex::BoolTest(x, not, value) => {
            let b = bool_of(&ev(x)?)?;
            Value::Boolean((b == *value) != *not)
        }
        Ex::Like { left, right, escape, not, kind } => {
            let l = ev(left)?;
            let r = ev(right)?;
            if l.is_null() || r.is_null() {
                return Ok(Value::Null);
            }
            let esc = match escape {
                None => crate::engine::db_settings::current().default_escape,
                Some(e) => match ev(e)? {
                    Value::Null => return Ok(Value::Null),
                    v => {
                        let s = ops::string_of(&v)?;
                        let mut cs = s.chars();
                        match (cs.next(), cs.next()) {
                            (None, _) => None,
                            (Some(c), None) => Some(c),
                            _ => return Err(DbException::get(message::LIKE_ESCAPE_ERROR_1, &[&s])),
                        }
                    }
                },
            };
            if *kind == LikeType::Regexp {
                // CompareLike.initPattern / getValue: Pattern.compile(p[, CASE_INSENSITIVE]).matcher(s).find()
                let p = ops::string_of(&r)?;
                let ignore_case = matches!(l, Value::VarcharIgnorecase(_));
                let flags = if ignore_case { crate::util::java_regex::CASE_INSENSITIVE } else { 0 };
                let re = crate::util::java_regex::compile(&p, flags)
                    .ok_or_else(|| DbException::get(message::LIKE_ESCAPE_ERROR_1, &[&p]))?;
                let m = crate::util::java_regex::find_from(&re, &ops::string_of(&l)?, 0).is_some();
                return Ok(Value::Boolean(m != *not));
            }
            // CompareLike.optimize: ILIKE, or a VARCHAR_IGNORECASE left operand, ignores case
            let ignore_case = *kind == LikeType::Ilike || matches!(l, Value::VarcharIgnorecase(_));
            match like_match_or_invalid(&ops::string_of(&l)?, &ops::string_of(&r)?, esc, ignore_case)? {
                Some(m) => Value::Boolean(m != *not),
                None => Value::Null,
            }
        }
        // BetweenPredicate.getValue
        Ex::Between { expr, not, symmetric, low, high } => {
            let v = ev(expr)?;
            if v.is_null() {
                return Ok(Value::Null);
            }
            let (a, b) = (ev(low)?, ev(high)?);
            let cmp1 = ops::compare_with_null_for(&a, &v, false)?;
            let cmp2 = ops::compare_with_null_for(&v, &b, false)?;
            use std::cmp::Ordering::*;
            match (cmp1, cmp2) {
                (None, c2) => {
                    if *symmetric || c2 != Some(Greater) {
                        Value::Null
                    } else {
                        Value::Boolean(*not)
                    }
                }
                (c1, None) => {
                    if *symmetric || c1 != Some(Greater) {
                        Value::Null
                    } else {
                        Value::Boolean(*not)
                    }
                }
                (Some(c1), Some(c2)) => {
                    let inside = if *symmetric {
                        c1 != Greater && c2 != Greater || c1 != Less && c2 != Less
                    } else {
                        c1 != Greater && c2 != Greater
                    };
                    Value::Boolean(*not ^ inside)
                }
            }
        }
        // ConditionIn.getValue
        Ex::InList { left, not, values } => {
            let l = ev(left)?;
            if ops::contains_null(&l) {
                return Ok(Value::Null);
            }
            let mut has_null = false;
            for x in values {
                let v = ev(x)?;
                match compare_values_bool(CompareType::Equal, &l, &v)? {
                    Value::Null => has_null = true,
                    Value::Boolean(true) => return Ok(Value::Boolean(!*not)),
                    _ => {}
                }
            }
            if has_null { Value::Null } else { Value::Boolean(*not) }
        }
        // ConditionInArray.getValue
        Ex::InArray { left, right, all, compare_type } => {
            let l = ev(left)?;
            let r = ev(right)?;
            if r.is_null() {
                return Ok(Value::Null);
            }
            let array = any_array(&r);
            if array.is_empty() {
                return Ok(Value::Boolean(*all));
            }
            if matches!(compare_type, CompareType::EqualNullSafe | CompareType::NotEqualNullSafe) {
                // getNullSafeValueSlow
                let searched = *all == (*compare_type == CompareType::NotEqualNullSafe);
                for v in &array {
                    let equal = if l.is_null() || v.is_null() {
                        l.is_null() && v.is_null()
                    } else {
                        ops::compare(&l, v)? == Ordering::Equal
                    };
                    if equal == searched {
                        return Ok(Value::Boolean(!*all));
                    }
                }
                return Ok(Value::Boolean(*all));
            }
            if ops::contains_null(&l) {
                return Ok(Value::Null);
            }
            let mut has_null = false;
            for v in &array {
                match compare_values_bool(*compare_type, &l, v)? {
                    Value::Null => has_null = true,
                    Value::Boolean(b) if b != *all => return Ok(Value::Boolean(!*all)),
                    _ => {}
                }
            }
            if has_null { Value::Null } else { Value::Boolean(*all) }
        }
        Ex::Func(kind, args) => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(ev(a)?);
            }
            func(*kind, vals)?
        }
        Ex::Call(b, args, t) => {
            let mut vals = Vec::with_capacity(args.len());
            let limit = match b.shape() {
                Shape::Operation => usize::MAX,
                Shape::OperationN => 3,
                Shape::Optional | Shape::CustomN => 0,
            };
            for (i, a) in args.iter().enumerate() {
                let v = ev(a)?;
                if v.is_null() && i < limit {
                    return Ok(Value::Null);
                }
                vals.push(v);
            }
            builtin::eval(*b, &vals, t)?
        }
        Ex::Cast(x, t) => {
            let v = ev(x)?;
            ops::convert_to(&v, t, Conversion::Cast, None)?
        }
        // SearchedCase.getValue: the result converted to the CASE's type
        Ex::SearchedCase(whens, else_result, t) => {
            let conv = |v: Value| -> R<Value> {
                match t {
                    Some(t) if t.value_type != vt::UNKNOWN && !v.is_null() => {
                        ops::convert_to(&v, t, Conversion::Convert, None)
                    }
                    _ => Ok(v),
                }
            };
            for (c, r) in whens {
                if bool_of(&ev(c)?)? == Some(true) {
                    return conv(ev(r)?);
                }
            }
            match else_result {
                Some(x) => conv(ev(x)?)?,
                None => Value::Null,
            }
        }
        Ex::WhenOperand(x) => ev(x)?,
        Ex::TypePred(x, not, types) => {
            let l = ev(x)?;
            if l.is_null() {
                return Ok(Value::Null);
            }
            let t = ops::value_type(&l);
            Value::Boolean(types.iter().any(|x| x.value_type == t) ^ *not)
        }
        Ex::SimpleCase(op, whens, else_result, t) => {
            let conv = |v: Value| -> R<Value> {
                match t {
                    Some(t) if t.value_type != vt::UNKNOWN && !v.is_null() => {
                        ops::convert_to(&v, t, Conversion::Convert, None)
                    }
                    _ => Ok(v),
                }
            };
            let v = ev(op)?;
            for (conds, r) in whens {
                for c in conds {
                    if let Ex::WhenOperand(x) = c {
                        if bool_of(&ev(x)?)? == Some(true) {
                            return conv(ev(r)?);
                        }
                        continue;
                    }
                    let w = ev(c)?;
                    if bool_of(&compare_values_bool(CompareType::Equal, &v, &w)?)? == Some(true) {
                        return conv(ev(r)?);
                    }
                }
            }
            match else_result {
                Some(x) => conv(ev(x)?)?,
                None => Value::Null,
            }
        }
        _ => return Err(DbException::internal("an expression that reads the context")),
    })
}

/// `ValueRow.compareWithNull` under a comparison (row values of equal length).
fn compare_rows(ev: &mut dyn FnMut(&Ex) -> R<Value>, t: CompareType, a: &[Ex], b: &[Ex]) -> R<Value> {
    if a.len() != b.len() {
        return Err(DbException::get(message::COLUMN_COUNT_DOES_NOT_MATCH, &[]));
    }
    let mut has_null = false;
    let mut result = Ordering::Equal;
    for (x, y) in a.iter().zip(b) {
        let (vx, vy) = (ev(x)?, ev(y)?);
        if vx.is_null() || vy.is_null() {
            if matches!(t, CompareType::EqualNullSafe | CompareType::NotEqualNullSafe) && vx.is_null() && vy.is_null() {
                continue;
            }
            has_null = true;
            if !matches!(t, CompareType::Equal | CompareType::NotEqual) {
                break;
            }
            continue;
        }
        let c = ops::compare(&vx, &vy)?;
        if c != Ordering::Equal {
            result = c;
            break;
        }
    }
    let null_safe = matches!(t, CompareType::EqualNullSafe | CompareType::NotEqualNullSafe);
    if result == Ordering::Equal && has_null {
        return Ok(if null_safe { Value::Boolean(t == CompareType::NotEqualNullSafe) } else { Value::Null });
    }
    Ok(Value::Boolean(match t {
        CompareType::Equal | CompareType::EqualNullSafe => result == Ordering::Equal,
        CompareType::NotEqual | CompareType::NotEqualNullSafe => result != Ordering::Equal,
        CompareType::Smaller => result == Ordering::Less,
        CompareType::SmallerEqual => result != Ordering::Greater,
        CompareType::Bigger => result == Ordering::Greater,
        CompareType::BiggerEqual => result != Ordering::Less,
        _ => return Err(DbException::unsupported("this comparison")),
    }))
}

/// `Subquery.readRow`: the value of a result row (a ROW of the visible columns when there are several).
fn subquery_row_value(mut r: Vec<Value>, visible: usize) -> Value {
    if visible == 1 {
        return r.swap_remove(0);
    }
    r.truncate(visible);
    Value::Row(r)
}

/// The first column of an uncorrelated subquery's result, computed once per statement execution.
fn subquery_values(ctx: &mut Ctx, q: &PreparedSelect) -> R<Vec<Value>> {
    let key = q as *const PreparedSelect as usize;
    if let Some(v) = ctx.subqueries.get(&key) {
        return Ok(v.clone());
    }
    let mut sub = Ctx {
        db: &mut *ctx.db,
        tx: ctx.tx,
        params: ctx.params,
        rows: vec![None; q.filters.len()],
        tables: q.filters.iter().map(|f| f.table_id).collect(),
        aggregate_values: Vec::new(),
        now: ctx.now.clone(),
        schema: ctx.schema.clone(),
        search_path: ctx.search_path.clone(),
        catalog: ctx.catalog.clone(),
        user: ctx.user.clone(),
        lock_timeout: ctx.lock_timeout,
        subqueries: HashMap::new(),
        derived_results: HashMap::new(),
        lazy_query_execution: ctx.lazy_query_execution,
        outer: ctx.outer.clone(),
        session_id: ctx.session_id,
        auto_commit: ctx.auto_commit,
        row_number: ctx.row_number,
        next_value_for: HashMap::new(),
        prepared_checks: PreparedRowExprs::default(),
        insert_key: None,
        on_duplicate_row: None,
        variables: ctx.variables.clone(),
        domain_value: Value::Null,
        session_meta: ctx.session_meta.clone(),
        rownum: 0,
        rownum_accepted: 0,
    };
    let result = run_select_in(&mut sub, q)?;
    let values: Vec<Value> = result.rows.into_iter().map(|r| subquery_row_value(r, q.visible)).collect();
    ctx.subqueries.insert(key, values.clone());
    Ok(values)
}

/// `Comparison.compare(session, l, r, compareType)`.
pub fn compare_values_bool(t: CompareType, x: &Value, y: &Value) -> R<Value> {
    // SPATIAL_INTERSECTS: the bounding boxes intersect
    if t == CompareType::SpatialIntersects {
        if x.is_null() || y.is_null() {
            return Ok(Value::Null);
        }
        let g = TypeInfo::get(vt::GEOMETRY, -1, -1, None);
        let (Value::Geometry(a), Value::Geometry(b)) =
            (ops::convert_to(x, &g, Conversion::Convert, None)?, ops::convert_to(y, &g, Conversion::Convert, None)?)
        else {
            return Err(DbException::internal("geometry expected"));
        };
        let env = |e: &[u8]| crate::util::geometry::envelope(e).ok().flatten();
        return Ok(Value::Boolean(crate::util::geometry::intersects(env(&a), env(&b))));
    }
    if matches!(t, CompareType::EqualNullSafe | CompareType::NotEqualNullSafe) {
        let eq = if x.is_null() || y.is_null() {
            x.is_null() && y.is_null()
        } else {
            ops::compare(x, y)? == Ordering::Equal
        };
        return Ok(Value::Boolean(eq == (t == CompareType::EqualNullSafe)));
    }
    let for_equality = matches!(t, CompareType::Equal | CompareType::NotEqual);
    let Some(c) = ops::compare_with_null_for(x, y, for_equality)? else { return Ok(Value::Null) };
    Ok(Value::Boolean(match t {
        CompareType::Equal => c == Ordering::Equal,
        CompareType::NotEqual => c != Ordering::Equal,
        CompareType::Smaller => c == Ordering::Less,
        CompareType::SmallerEqual => c != Ordering::Greater,
        CompareType::Bigger => c == Ordering::Greater,
        CompareType::BiggerEqual => c != Ordering::Less,
        _ => return Err(DbException::unsupported("this comparison")),
    }))
}

/// `BinaryOperation.optimize`: the type of an arithmetic operation that is not an interval or date-time one.
pub fn binary_operation_type(op: BinaryOp, lt: &TypeInfo, rt: &TypeInfo) -> TypeInfo {
    let (l, r) = (lt.value_type, rt.value_type);
    if (l == vt::NULL && r == vt::NULL) || (l == vt::UNKNOWN && r == vt::UNKNOWN) {
        return TypeInfo::NUMERIC_FLOATING_POINT;
    }
    let dt = ops::higher_order(l, r);
    match dt {
        vt::NUMERIC => {
            // optimizeNumeric
            let (lt, rt) = (lt.to_numeric_type(), rt.to_numeric_type());
            let (mut lp, mut rp) = (lt.get_precision(), rt.get_precision());
            let (ls, rs) = (lt.get_scale() as i64, rt.get_scale() as i64);
            const MAX_PRECISION: i64 = crate::value::type_info::MAX_NUMERIC_PRECISION;
            const MAX_SCALE: i64 = crate::value::type_info::NUMERIC_MAXIMUM_SCALE as i64;
            let (precision, scale) = match op {
                BinaryOp::Plus | BinaryOp::Minus => {
                    let scale = if ls < rs {
                        lp += rs - ls;
                        rs
                    } else {
                        rp += ls - rs;
                        ls
                    };
                    (lp.max(rp) + 1, scale)
                }
                BinaryOp::Multiply => (lp + rp, ls + rs),
                BinaryOp::Divide => {
                    let scale_long = ls - rs + rp * 2;
                    let mut scale = scale_long.clamp(0, MAX_SCALE);
                    let mut precision = lp + rs - ls + scale;
                    if precision > MAX_PRECISION {
                        let sub = (precision - MAX_PRECISION).min(scale);
                        precision -= sub;
                        scale -= sub;
                    }
                    (precision, scale)
                }
            };
            TypeInfo::get(vt::NUMERIC, precision, scale as i32, None)
        }
        vt::DECFLOAT => {
            // optimizeDecfloat
            let (lp, rp) = (lt.to_decfloat_type().get_precision(), rt.to_decfloat_type().get_precision());
            let precision = match op {
                BinaryOp::Multiply => lp + rp,
                _ => lp.max(rp) + 1,
            };
            TypeInfo::get(vt::DECFLOAT, precision, 0, None)
        }
        vt::ENUM => TypeInfo::INTEGER,
        _ => TypeInfo::of(dt),
    }
}

/// `BinaryOperation.getValue` of NUMERIC, DOUBLE PRECISION and REAL operations: both operands converted to the
/// operation's type.
fn numeric_operation(op: BinaryOp, x: &Value, y: &Value, t: &TypeInfo) -> R<Value> {
    // ValueDouble.get / ValueReal.get: -0.0 is 0.0
    Ok(match numeric_operation_raw(op, x, y, t)? {
        Value::Double(d) => Value::Double(d + 0.0),
        Value::Real(f) => Value::Real(f + 0.0),
        v => v,
    })
}

fn numeric_operation_raw(op: BinaryOp, x: &Value, y: &Value, t: &TypeInfo) -> R<Value> {
    use crate::util::big_decimal::{BigDecimal, Rounding};
    let l = ops::convert_to(x, t, Conversion::Convert, None)?;
    let r = ops::convert_to(y, t, Conversion::Convert, None)?;
    let division_by_zero = || DbException::get(message::DIVISION_BY_ZERO_1, &[&ops::get_trace_sql(&l)]);
    Ok(match (&l, &r) {
        (Value::Numeric { unscaled: u1, scale: s1 }, Value::Numeric { unscaled: u2, scale: s2 }) => {
            let (a, b) = (BigDecimal::from_unscaled_bytes(u1, *s1), BigDecimal::from_unscaled_bytes(u2, *s2));
            let v = match op {
                BinaryOp::Plus => a.add(&b),
                BinaryOp::Minus => a.subtract(&b),
                BinaryOp::Multiply => a.multiply(&b).unwrap_or(a),
                BinaryOp::Divide => a.divide(&b, t.get_scale(), Rounding::HalfDown).ok_or_else(division_by_zero)?,
            };
            Value::Numeric { unscaled: v.unscaled_bytes(), scale: v.scale }
        }
        (Value::Double(a), Value::Double(b)) => Value::Double(match op {
            BinaryOp::Plus => a + b,
            BinaryOp::Minus => a - b,
            BinaryOp::Multiply => a * b,
            BinaryOp::Divide => {
                if *b == 0.0 {
                    return Err(division_by_zero());
                }
                a / b
            }
        }),
        (Value::Real(a), Value::Real(b)) => Value::Real(match op {
            BinaryOp::Plus => a + b,
            BinaryOp::Minus => a - b,
            BinaryOp::Multiply => a * b,
            BinaryOp::Divide => {
                if *b == 0.0 {
                    return Err(division_by_zero());
                }
                a / b
            }
        }),
        (Value::Decfloat { .. }, Value::Decfloat { .. }) => decfloat_operation(op, &l, &r, t)?,
        _ => return Err(DbException::unsupported("arithmetic on this type")),
    })
}

/// `ValueDecfloat.add` / `subtract` / `multiply` / `divide`, with the infinities and NaN.
pub(crate) fn decfloat_operation(op: BinaryOp, l: &Value, r: &Value, t: &TypeInfo) -> R<Value> {
    use crate::util::big_decimal::{BigDecimal, Rounding};
    const NAN: i32 = -1;
    const POS: i32 = -2;
    const NEG: i32 = -3;
    let parts = |v: &Value| match v {
        Value::Decfloat { unscaled, scale, special: 0 } => (Some(BigDecimal::from_unscaled_bytes(unscaled, *scale)), 0),
        Value::Decfloat { special, .. } => (None, *special),
        _ => (None, NAN),
    };
    let special = |s: i32| Value::Decfloat { unscaled: vec![0], scale: 0, special: s };
    let (a, sa) = parts(l);
    let (b, sb) = parts(r);
    let inf_by_sign = |pos: bool| special(if pos { POS } else { NEG });
    Ok(match op {
        BinaryOp::Plus => match (&a, &b) {
            (Some(x), Some(y)) => ops::decfloat_of(&x.add(y)),
            (Some(_), None) => r.clone(),
            (None, Some(_)) => l.clone(),
            (None, None) if sa == sb => l.clone(),
            _ => special(NAN),
        },
        BinaryOp::Minus => match (&a, &b) {
            (Some(x), Some(y)) => ops::decfloat_of(&x.subtract(y)),
            (Some(_), None) => special(match sb {
                POS => NEG,
                NEG => POS,
                _ => NAN,
            }),
            (None, Some(_)) => l.clone(),
            (None, None) if sa == POS && sb == NEG => special(POS),
            (None, None) if sa == NEG && sb == POS => special(NEG),
            _ => special(NAN),
        },
        BinaryOp::Multiply => match (&a, &b) {
            (Some(x), Some(y)) => ops::decfloat_of(&x.multiply(y).unwrap_or_else(|| x.clone())),
            (Some(x), None) | (None, Some(x)) => {
                let s = if a.is_some() { sb } else { sa };
                match (x.signum(), s) {
                    (0, _) | (_, NAN) => special(NAN),
                    (n, POS) => inf_by_sign(n > 0),
                    (n, _) => inf_by_sign(n < 0),
                }
            }
            (None, None) if sa != NAN && sb != NAN => inf_by_sign(sa == sb),
            _ => special(NAN),
        },
        BinaryOp::Divide => {
            if b.as_ref().is_some_and(|y| y.signum() == 0) {
                return Err(DbException::get(message::DIVISION_BY_ZERO_1, &[&ops::get_trace_sql(l)]));
            }
            match (&a, &b) {
                (Some(x), Some(y)) => {
                    // ValueDecfloat.divide(dividend, divisor, quotientType)
                    let qp = t.get_precision() as i32;
                    let scale = x.scale - x.precision() + y.precision() - y.scale + qp;
                    let mut q = x.divide(y, scale, Rounding::HalfDown).unwrap_or_else(|| x.clone());
                    let p = q.precision();
                    if p > qp {
                        q = q.set_scale(q.scale - p + qp, Rounding::HalfUp);
                    }
                    ops::decfloat_of(&q)
                }
                (Some(_), None) if sb != NAN => ops::decfloat_of(&BigDecimal::from_i64(0)),
                (None, Some(y)) if sa != NAN => inf_by_sign((sa == POS) == (y.signum() > 0)),
                _ => special(NAN),
            }
        }
    })
}

/// `Value.convertToAnyArray`: an array, or a one-element array of any other value.
fn any_array(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(l) => l.clone(),
        other => vec![other.clone()],
    }
}

/// The built-in functions.
fn func(kind: FunctionKind, v: Vec<Value>) -> R<Value> {
    let s = |x: &Value| ops::string_of(x);
    Ok(match kind {
        FunctionKind::DateTime(f, field) => return date_time_fn::get_value(f, field, &v[0], v.get(1)),
        FunctionKind::DayMonthName { month } => return date_time_fn::day_month_name(&v[0], month),
        FunctionKind::RandomUuid => {
            let (high, low) = crate::util::random::uuid_v4();
            Value::Uuid { high, low }
        }
        FunctionKind::Cardinality => match &v[0] {
            Value::Null => Value::Null,
            Value::Array(l) => Value::Integer(l.len() as i32),
            Value::Json(b) => match crate::util::json::parse_bytes(&b) {
                Some(crate::util::json::Json::Array(items)) => Value::Integer(items.len() as i32),
                _ => Value::Null,
            },
            x => return Err(DbException::get_invalid_value("array", &ops::get_trace_sql(x))),
        },
        FunctionKind::ArrayMaxCardinality(p) => {
            // a parameter's type is its value's once set (Parameter.getType): an array has the precision of its length
            let p = match (&v[0], p) {
                (Value::Array(items), p) if p < 0 => items.len() as i64,
                _ => p,
            };
            if p < 0 {
                return Err(DbException::get_invalid_value("array", &ops::get_trace_sql(&v[0])));
            }
            Value::Integer(p.min(i32::MAX as i64) as i32)
        }
        FunctionKind::TrimArray => {
            let (v1, v2) = (&v[0], &v[1]);
            if v2.is_null() {
                return Ok(Value::Null);
            }
            let trim = ops::get_long(&ops::convert_to(v2, &TypeInfo::INTEGER, Conversion::Convert, None)?)?;
            if trim < 0 {
                // thrown even when the array is null
                return Err(DbException::get(
                    message::ARRAY_ELEMENT_ERROR_2,
                    &[&trim.to_string(), "0..CARDINALITY(array)"],
                ));
            }
            if v1.is_null() {
                return Ok(Value::Null);
            }
            let mut list = any_array(v1);
            if trim as usize > list.len() {
                return Err(DbException::get(
                    message::ARRAY_ELEMENT_ERROR_2,
                    &[&trim.to_string(), &format!("0..{}", list.len())],
                ));
            }
            list.truncate(list.len() - trim as usize);
            Value::Array(list)
        }
        FunctionKind::ArrayContains => match &v[0] {
            Value::Array(l) | Value::Row(l) => {
                let mut found = false;
                for x in l {
                    if ops::compare(x, &v[1])? == Ordering::Equal {
                        found = true;
                        break;
                    }
                }
                Value::Boolean(found)
            }
            _ => Value::Null,
        },
        FunctionKind::ArraySlice => {
            if v.iter().any(Value::is_null) {
                return Ok(Value::Null);
            }
            let list = any_array(&v[0]);
            let int = |x: &Value| -> R<i64> {
                ops::get_long(&ops::convert_to(x, &TypeInfo::INTEGER, Conversion::Convert, None)?)
            };
            // SQL is 1-based; the end is inclusive
            let (mut i1, mut i2) = (int(&v[1])? - 1, int(&v[2])?);
            // PostgreSQL ignores invalid indexes
            let pg = crate::util::date_time::current_mode().mode_enum == crate::engine::mode::ModeEnum::PostgreSql;
            if i1 > i2 {
                return Ok(if pg { Value::Array(Vec::new()) } else { Value::Null });
            }
            if i1 < 0 {
                if !pg {
                    return Ok(Value::Null);
                }
                i1 = 0;
            }
            if i2 > list.len() as i64 {
                if !pg {
                    return Ok(Value::Null);
                }
                i2 = list.len() as i64;
            }
            Value::Array(list[i1 as usize..i2 as usize].to_vec())
        }
        FunctionKind::Lower | FunctionKind::Upper => {
            let x = &v[0];
            if x.is_null() {
                return Ok(Value::Null);
            }
            let t = s(x)?;
            let r = if kind == FunctionKind::Lower { t.to_lowercase() } else { t.to_uppercase() };
            match x {
                Value::Clob { .. } => ops::convert_to(&Value::Varchar(r), &TypeInfo::CLOB, Conversion::Convert, None)?,
                _ => Value::Varchar(r),
            }
        }
        FunctionKind::Concat => {
            let mut out = String::new();
            for x in &v {
                if !x.is_null() {
                    out.push_str(&s(x)?);
                }
            }
            Value::Varchar(out)
        }
        FunctionKind::ConcatWs => {
            let sep = if v[0].is_null() { String::new() } else { s(&v[0])? };
            let parts: Vec<String> = v[1..].iter().filter(|x| !x.is_null()).map(s).collect::<R<_>>()?;
            Value::Varchar(parts.join(&sep))
        }
        FunctionKind::Replace => {
            if v[0].is_null() || v[1].is_null() {
                return Ok(Value::Null);
            }
            let to = match v.get(2) {
                Some(x) if x.is_null() => return Ok(Value::Null),
                Some(x) => s(x)?,
                None => String::new(),
            };
            let from = s(&v[1])?;
            let text = s(&v[0])?;
            Value::Varchar(if from.is_empty() { text } else { text.replace(&from, &to) })
        }
        FunctionKind::Coalesce => v.into_iter().find(|x| !x.is_null()).unwrap_or(Value::Null),
        FunctionKind::NullIf => {
            // NullIfFunction: session.compareWithNull(v, right, true) == 0
            if ops::compare_with_null_for(&v[0], &v[1], true)? == Some(Ordering::Equal) {
                Value::Null
            } else {
                v[0].clone()
            }
        }
        FunctionKind::CharLength => match v.first() {
            None | Some(Value::Null) => Value::Null,
            Some(x) => Value::Bigint(s(x)?.encode_utf16().count() as i64),
        },
        FunctionKind::Abs if v[0].is_null() => Value::Null,
        FunctionKind::Abs
            if matches!(ops::value_type(&v[0]), vt::TINYINT | vt::SMALLINT | vt::INTEGER | vt::BIGINT) =>
        {
            let x = ops::get_long(&v[0])?;
            let t = ops::type_of(&v[0]);
            let r = if x < 0 {
                negate_in(x, t.value_type).ok_or_else(|| overflow(&ops::get_trace_sql(&v[0])))?
            } else {
                x
            };
            ops::convert_to(&Value::Bigint(r), &t, Conversion::Convert, None)?
        }
        // MathFunction.ABS: v1.getSignum() < 0 ? v1.negate() : v1
        FunctionKind::Abs => {
            if builtin::signum(&v[0])? < 0 {
                negate_value(v[0].clone())?
            } else {
                v[0].clone()
            }
        }
        FunctionKind::Round { .. } if v.iter().any(Value::is_null) => Value::Null,
        // MathFunction.round
        FunctionKind::Round { mode, value_type, precision, scale: target_scale } => {
            use crate::util::big_decimal::{BigDecimal, Rounding, java_float_to_string};
            let rm = match mode {
                0 => Rounding::HalfUp,
                1 => Rounding::Down,
                2 => Rounding::Floor,
                _ => Rounding::Ceiling,
            };
            let s = match v.get(1) {
                Some(x) => match ops::convert_to(x, &TypeInfo::INTEGER, Conversion::Convert, None)? {
                    Value::Integer(i) => i,
                    _ => 0,
                },
                None => 0,
            };
            let t = TypeInfo::get(value_type, precision, target_scale, None);
            let bd = |x: &Value| -> R<BigDecimal> {
                Ok(match x {
                    Value::Numeric { unscaled, scale } | Value::Decfloat { unscaled, scale, .. } => {
                        BigDecimal::from_unscaled_bytes(unscaled, *scale)
                    }
                    Value::Double(d) => BigDecimal::from_f64(*d)
                        .ok_or_else(|| DbException::get(message::DATA_CONVERSION_ERROR_1, &[&ops::get_trace_sql(x)]))?,
                    Value::Real(f) => BigDecimal::parse(&java_float_to_string(*f))
                        .ok_or_else(|| DbException::get(message::DATA_CONVERSION_ERROR_1, &[&ops::get_trace_sql(x)]))?,
                    other => BigDecimal::from_i64(ops::get_long(other)?),
                })
            };
            let v1 = &v[0];
            match value_type {
                vt::TINYINT | vt::SMALLINT | vt::INTEGER | vt::BIGINT => {
                    if s < 0 {
                        let original = ops::get_long(v1)?;
                        let scaled =
                            BigDecimal::from_i64(original).set_scale(s, rm).to_big_integer().unwrap_or(0) as i64;
                        if scaled != original {
                            return ops::convert_to(&Value::Bigint(scaled), &t, Conversion::Convert, None);
                        }
                    }
                    v1.clone()
                }
                vt::NUMERIC => {
                    let mut b = bd(v1)?;
                    if s < target_scale {
                        b = b.set_scale(s, rm);
                    }
                    let b = b.set_scale(target_scale, rm);
                    Value::Numeric { unscaled: b.unscaled_bytes(), scale: b.scale }
                }
                vt::REAL | vt::DOUBLE => {
                    let d = match v1 {
                        Value::Real(f) => *f as f64,
                        Value::Double(d) => *d,
                        other => ops::get_long(other)? as f64,
                    };
                    let r = if s == 0 && mode != 0 {
                        match mode {
                            1 => d.trunc(),
                            2 => d.floor(),
                            _ => d.ceil(),
                        }
                    } else {
                        bd(v1)?.set_scale(s, rm).to_f64()
                    };
                    if value_type == vt::REAL { Value::Real(r as f32) } else { Value::Double(r) }
                }
                _ => ops::decfloat_of(&bd(v1)?.set_scale(s, rm)),
            }
        }
        FunctionKind::Mod if v[0].is_null() || v[1].is_null() => Value::Null,
        FunctionKind::Mod
            if [&v[0], &v[1]]
                .iter()
                .all(|x| matches!(ops::value_type(x), vt::TINYINT | vt::SMALLINT | vt::INTEGER | vt::BIGINT)) =>
        {
            let (a, b) = (ops::get_long(&v[0])?, ops::get_long(&v[1])?);
            if b == 0 {
                return Err(DbException::get(message::DIVISION_BY_ZERO_1, &[&ops::get_trace_sql(&v[0])]));
            }
            ops::convert_to(&Value::Bigint(a.wrapping_rem(b)), &ops::type_of(&v[1]), Conversion::Convert, None)?
        }
        // MathFunction.MOD: both converted to their higher type, `modulus`, then the divisor's type
        FunctionKind::Mod => {
            use crate::util::big_decimal::{BigDecimal, Rounding};
            let common = ops::higher_order(ops::value_type(&v[0]), ops::value_type(&v[1]));
            let ct = TypeInfo::of(common);
            let (a, b) = (
                ops::convert_to(&v[0], &ct, Conversion::Convert, None)?,
                ops::convert_to(&v[1], &ct, Conversion::Convert, None)?,
            );
            let zero = || DbException::get(message::DIVISION_BY_ZERO_1, &[&ops::get_trace_sql(&a)]);
            let rem = |x: &BigDecimal, y: &BigDecimal| -> BigDecimal {
                let q = x.divide(y, 0, Rounding::Down).unwrap_or_else(|| BigDecimal::from_i64(0));
                x.subtract(&q.multiply(y).unwrap_or_else(|| BigDecimal::from_i64(0)))
            };
            let r = match (&a, &b) {
                (Value::Numeric { unscaled: u1, scale: s1 }, Value::Numeric { unscaled: u2, scale: s2 }) => {
                    let (x, y) = (BigDecimal::from_unscaled_bytes(u1, *s1), BigDecimal::from_unscaled_bytes(u2, *s2));
                    if y.is_zero() {
                        return Err(zero());
                    }
                    let r = rem(&x, &y);
                    Value::Numeric { unscaled: r.unscaled_bytes(), scale: r.scale }
                }
                (Value::Double(x), Value::Double(y)) => {
                    if *y == 0.0 {
                        return Err(zero());
                    }
                    // ValueDouble.get: -0.0 is 0.0
                    Value::Double(x % y + 0.0)
                }
                (Value::Real(x), Value::Real(y)) => {
                    if *y == 0.0 {
                        return Err(zero());
                    }
                    Value::Real(x % y + 0.0)
                }
                (
                    Value::Decfloat { unscaled: u1, scale: s1, special: p1 },
                    Value::Decfloat { unscaled: u2, scale: s2, special: p2 },
                ) => {
                    let y = BigDecimal::from_unscaled_bytes(u2, *s2);
                    if *p2 == 0 && y.is_zero() {
                        return Err(zero());
                    }
                    let nan = Value::Decfloat { unscaled: vec![0], scale: 0, special: -1 };
                    match (*p1, *p2) {
                        (0, 0) => ops::decfloat_of(&rem(&BigDecimal::from_unscaled_bytes(u1, *s1), &y)),
                        (0, p) if p != -1 => a.clone(),
                        _ => nan,
                    }
                }
                _ => return Err(DbException::unsupported("MOD of this type")),
            };
            ops::convert_to(&r, &ops::type_of(&v[1]), Conversion::Convert, None)?
        }
        _ => return Err(DbException::unsupported("this function")),
    })
}

// -------------------------------------------------------------------------------------------------------
// execution

fn store(e: crate::mvstore::MvStoreError) -> DbException {
    crate::engine::database::store_error(e)
}

/// The bounds usable by an index: values for its leading columns while each has a bound.
fn prefix_bounds(m: &HashMap<usize, Value>, cols: &[usize]) -> HashMap<usize, Value> {
    let mut out = HashMap::new();
    for c in cols {
        match m.get(c) {
            Some(v) => {
                out.insert(*c, v.clone());
            }
            None => break,
        }
    }
    out
}

/// `new TreeSet<>(compareMode)` filled in order: sorted, and of values comparing equal (`'a'` and `'A'` as
/// VARCHAR_IGNORECASE) the first one kept.
fn sorted_set(mut values: Vec<Value>) -> Vec<Value> {
    let cmp = |a: &Value, b: &Value| crate::value::codec::compare_values(a, b, 0).unwrap_or(Ordering::Equal);
    values.sort_by(cmp);
    values.dedup_by(|b, a| cmp(a, b) == Ordering::Equal);
    values
}

/// `IndexCursor.canUseIndexFor`: an IN list drives the cursor only through the index's first column.
fn can_use_in(ctx: &Ctx, f: &Filter, column: usize) -> bool {
    match f.index.map(|i| &ctx.db.indexes[&i]) {
        Some(x) if matches!(x.storage, IndexStorage::Secondary(_)) => {
            x.columns.first().is_none_or(|c| c.column_id == column)
        }
        _ => true,
    }
}

/// Row keys a filter's index cursor visits (`IndexCursor.prepare` / `find`), in index order; `None` for a
/// full scan of the primary index.
fn cursor_keys(ctx: &mut Ctx, f: &Filter) -> R<Option<Vec<i64>>> {
    let Some(table_id) = f.table_id else { return Ok(None) };
    let mut in_list: Option<(usize, Vec<Value>)> = None;
    // IndexCursor: a compound IN list (the columns, the converted rows sorted)
    let mut in_rows: Option<(Vec<usize>, Vec<Value>)> = None;
    let mut start: HashMap<usize, Value> = HashMap::new();
    let mut end: HashMap<usize, Value> = HashMap::new();
    // IndexCursor: the `&&` condition's value (`intersection`)
    let mut intersection: Option<Value> = None;
    if f.index_conditions.iter().any(|c| matches!(c.compare, IndexCompare::False)) {
        return Ok(Some(Vec::new()));
    }
    // `_ROWID_` conditions bound the scan index's key range (`ScanCursor`): an equality finds the row by key; a
    // strict comparison starts at its value too (the condition rejects the equal row afterwards, as in H2)
    let mut rowid_lo: Option<i64> = None;
    let mut rowid_hi: Option<i64> = None;
    for c in &f.index_conditions {
        if c.column == ROWID {
            if let IndexCompare::Cmp(t, x) = &c.compare {
                let Some(v) = eval(ctx, x)?.as_i64() else { continue };
                if matches!(t, CompareType::Equal | CompareType::Bigger | CompareType::BiggerEqual) {
                    rowid_lo = Some(rowid_lo.map_or(v, |o| o.max(v)));
                }
                if matches!(t, CompareType::Equal | CompareType::Smaller | CompareType::SmallerEqual) {
                    rowid_hi = Some(rowid_hi.map_or(v, |o| o.min(v)));
                }
            }
            continue;
        }
        let ct = ctx.db.column_type(table_id, c.column);
        match &c.compare {
            IndexCompare::False => {}
            IndexCompare::InList(values) => {
                if start.is_empty() && end.is_empty() && in_list.is_none() && in_rows.is_none() && can_use_in(ctx, f, c.column) {
                    let mut sorted: Vec<Value> = Vec::new();
                    for x in values {
                        let v = ops::convert_to(&eval(ctx, x)?, &ct, Conversion::Convert, None)?;
                        if !v.is_null() {
                            sorted.push(v);
                        }
                    }
                    in_list = Some((c.column, sorted_set(sorted)));
                }
            }
            IndexCompare::InRows(cols, rows) => {
                if start.is_empty() && end.is_empty() && in_list.is_none() && in_rows.is_none() {
                    let mut sorted: Vec<Value> = Vec::new();
                    for x in rows {
                        let Value::Row(vs) = eval(ctx, x)? else { continue };
                        let mut converted = Vec::with_capacity(vs.len());
                        for (v, col) in vs.iter().zip(cols) {
                            let t = ctx.db.column_type(table_id, *col);
                            converted.push(ops::convert_to(v, &t, Conversion::Convert, None)?);
                        }
                        sorted.push(Value::Row(converted));
                    }
                    in_rows = Some((cols.clone(), sorted_set(sorted)));
                }
            }
            IndexCompare::InArray(x) => {
                if start.is_empty() && end.is_empty() && in_list.is_none() && in_rows.is_none() && can_use_in(ctx, f, c.column) {
                    let a = eval(ctx, x)?;
                    let mut sorted: Vec<Value> = Vec::new();
                    if !a.is_null() {
                        for v in any_array(&a) {
                            let v = ops::convert_to(&v, &ct, Conversion::Convert, None)?;
                            if !v.is_null() {
                                sorted.push(v);
                            }
                        }
                    }
                    in_list = Some((c.column, sorted_set(sorted)));
                }
            }
            IndexCompare::InQuery(q) => {
                if start.is_empty() && end.is_empty() && in_list.is_none() && in_rows.is_none() && can_use_in(ctx, f, c.column) {
                    // the query is distinct (setDistinctIfPossible): its rows come sorted
                    let mut sorted: Vec<Value> = Vec::new();
                    for v in subquery_values(ctx, q)? {
                        let v = ops::convert_to(&v, &ct, Conversion::Convert, None)?;
                        if !v.is_null() {
                            sorted.push(v);
                        }
                    }
                    in_list = Some((c.column, sorted_set(sorted)));
                }
            }
            IndexCompare::Cmp(t, x) => {
                let original = eval(ctx, x)?;
                let v = match ops::convert_to(&original, &ct, Conversion::Convert, None) {
                    Ok(v) => v,
                    Err(_) => return Ok(None),
                };
                // H2 searches the index with the value itself; a conversion that changes it (a fraction or NaN
                // to an integer column) cannot bound the search
                if !v.is_null()
                    && ops::value_type(&v) != ops::value_type(&original)
                    && !matches!(ops::compare(&original, &v), Ok(Ordering::Equal))
                {
                    return Ok(None);
                }
                // IndexCursor.prepare: a NULL value is a search row like any other (NULL sorts first), so the index is
                // scanned and the condition rejects its rows afterwards; `getMax` never lets a NULL bound win
                if *t == CompareType::SpatialIntersects {
                    intersection = Some(v);
                    continue;
                }
                let (mut is_start, mut is_end) = match t {
                    CompareType::Equal | CompareType::EqualNullSafe => (true, true),
                    CompareType::Bigger | CompareType::BiggerEqual => (true, false),
                    CompareType::Smaller | CompareType::SmallerEqual => (false, true),
                    _ => (false, false),
                };
                // IndexCursor.prepare: a descending index column swaps start and end
                if let Some(i) = f.index {
                    let x = &ctx.db.indexes[&i];
                    if matches!(x.storage, IndexStorage::Secondary(_))
                        && x.columns
                            .iter()
                            .any(|ic| ic.column_id == c.column && ic.sort_type & sort_order::DESCENDING != 0)
                    {
                        std::mem::swap(&mut is_start, &mut is_end);
                    }
                }
                if is_start {
                    let keep = match start.get(&c.column) {
                        Some(old) if old.is_null() => true,
                        Some(_) if v.is_null() => false,
                        Some(old) => {
                            crate::value::codec::compare_values(&v, old, 0).map_err(store)? == Ordering::Greater
                        }
                        None => true,
                    };
                    if keep {
                        start.insert(c.column, v.clone());
                    }
                }
                if is_end {
                    let keep = match end.get(&c.column) {
                        Some(old) if old.is_null() => true,
                        Some(_) if v.is_null() => false,
                        Some(old) => crate::value::codec::compare_values(&v, old, 0).map_err(store)? == Ordering::Less,
                        None => true,
                    };
                    if keep {
                        end.insert(c.column, v.clone());
                    }
                }
                // IndexCursor.prepare: an X=? condition produces fewer rows than an X IN(..) condition, unless the IN
                // condition can use the index
                if (is_start || is_end) && in_list.as_ref().is_some_and(|(c, _)| !can_use_in(ctx, f, *c)) {
                    in_list = None;
                }
            }
        }
    }
    let n = ctx.db.table(table_id).columns.len();
    let make_row = |m: &HashMap<usize, Value>| -> Option<SearchRow> {
        if m.is_empty() {
            return None;
        }
        let mut values = vec![None; n];
        for (k, v) in m {
            values[*k] = Some(v.clone());
        }
        Some(SearchRow { key: 0, values })
    };
    match f.index {
        // MVSpatialIndex.findByGeometry: the keys whose bounding box intersects the condition's (single precision, as
        // the R-tree keys are), all of them without a condition
        Some(index_id) if matches!(ctx.db.indexes[&index_id].storage, IndexStorage::Spatial(_)) => {
            let wanted: Option<[f32; 4]> = match &intersection {
                Some(Value::Geometry(g)) => match crate::util::geometry::envelope(g) {
                    Ok(Some(e)) => Some([e[0] as f32, e[1] as f32, e[2] as f32, e[3] as f32]),
                    // a key without an envelope intersects nothing
                    _ => return Ok(Some(Vec::new())),
                },
                _ => None,
            };
            Ok(Some(ctx.db.spatial_find(ctx.tx, index_id, wanted)?.into_iter().map(|(key, _)| key).collect()))
        }
        Some(index_id) if matches!(ctx.db.indexes[&index_id].storage, IndexStorage::Secondary(_)) => {
            let cols: Vec<usize> = ctx.db.indexes[&index_id].columns.iter().map(|c| c.column_id).collect();
            if let Some((columns, rows)) = in_rows {
                let mut out = Vec::new();
                for r in rows {
                    let Value::Row(vs) = r else { continue };
                    let mut m = HashMap::new();
                    for (c, v) in columns.iter().zip(vs) {
                        m.insert(*c, v);
                    }
                    let row = make_row(&m);
                    out.extend(ctx.db.index_scan(ctx.tx, index_id, row.as_ref(), row.as_ref())?);
                }
                return Ok(Some(out));
            }
            if let Some((column, values)) = in_list {
                let mut out = Vec::new();
                for v in values {
                    // each value of the list bounds the search together with the other columns' conditions
                    let (mut s2, mut e2) = (start.clone(), end.clone());
                    s2.insert(column, v.clone());
                    e2.insert(column, v);
                    let first = make_row(&prefix_bounds(&s2, &cols));
                    let last = make_row(&prefix_bounds(&e2, &cols));
                    out.extend(ctx.db.index_scan(ctx.tx, index_id, first.as_ref(), last.as_ref())?);
                }
                return Ok(Some(out));
            }
            let first = make_row(&prefix_bounds(&start, &cols));
            let last = make_row(&prefix_bounds(&end, &cols));
            Ok(Some(ctx.db.index_scan(ctx.tx, index_id, first.as_ref(), last.as_ref())?))
        }
        _ if (rowid_lo.is_some() || rowid_hi.is_some())
            && start.is_empty()
            && end.is_empty()
            && in_list.is_none()
            && in_rows.is_none() =>
        {
            let (lo, hi) = (rowid_lo, rowid_hi);
            if let (Some(l), Some(h)) = (lo, hi) {
                if l == h {
                    return Ok(Some(if ctx.db.get_row(ctx.tx, table_id, l)?.is_some() { vec![l] } else { Vec::new() }));
                }
            }
            let rows = ctx.db.table_rows(ctx.tx, table_id)?;
            Ok(Some(
                rows.into_iter()
                    .map(|r| r.key)
                    .filter(|k| lo.is_none_or(|l| *k >= l) && hi.is_none_or(|h| *k <= h))
                    .collect(),
            ))
        }
        _ => {
            // primary / delegate index: key bounds from the main index column
            let Some(m) = ctx.db.table(table_id).primary.main_index_column else { return Ok(None) };
            if let Some((column, values)) = &in_list {
                if *column == m {
                    let mut keys: Vec<i64> = values.iter().filter_map(Value::as_i64).collect();
                    keys.sort();
                    keys.dedup();
                    let mut out = Vec::new();
                    for k in keys {
                        if ctx.db.get_row(ctx.tx, table_id, k)?.is_some() {
                            out.push(k);
                        }
                    }
                    return Ok(Some(out));
                }
            }
            // the key column is never NULL: IS NULL finds no row; a NULL start key is Long.MIN_VALUE (every row)
            if end.get(&m).is_some_and(Value::is_null) || (start.get(&m).is_some_and(Value::is_null) && end.contains_key(&m)) {
                return Ok(Some(Vec::new()));
            }
            let lo = start.get(&m).and_then(Value::as_i64);
            let hi = end.get(&m).and_then(Value::as_i64);
            if lo.is_none() && hi.is_none() {
                return Ok(None);
            }
            if lo.is_some() && lo == hi {
                let k = lo.unwrap();
                return Ok(Some(if ctx.db.get_row(ctx.tx, table_id, k)?.is_some() { vec![k] } else { Vec::new() }));
            }
            let rows = ctx.db.table_rows(ctx.tx, table_id)?;
            Ok(Some(
                rows.into_iter()
                    .map(|r| r.key)
                    .filter(|k| lo.is_none_or(|l| *k >= l) && hi.is_none_or(|h| *k <= h))
                    .collect(),
            ))
        }
    }
}

/// The rows a filter produces, in its cursor's order.
/// The rows of a filter as the join loops read them: a `SYSTEM_RANGE` is produced one row at a time, as H2's
/// `RangeIndex` cursor does, so a huge range neither fills memory nor escapes the cancel check of each row
/// (`TestCancel.testQueryTimeout` over `SYSTEM_RANGE(1, 100000000)`); every other source is materialized.
pub enum FilterRows {
    Rows(std::vec::IntoIter<SearchRow>),
    Range { next: i64, end: i64, step: i64, key: i64, done: bool },
}

impl Iterator for FilterRows {
    type Item = SearchRow;

    fn next(&mut self) -> Option<SearchRow> {
        match self {
            FilterRows::Rows(it) => it.next(),
            FilterRows::Range { next, end, step, key, done } => {
                if *done || (*step > 0 && *next > *end) || (*step < 0 && *next < *end) {
                    return None;
                }
                let x = *next;
                match x.checked_add(*step) {
                    Some(n) => *next = n,
                    None => *done = true,
                }
                *key += 1;
                Some(SearchRow { key: *key, values: vec![Some(Value::Bigint(x))] })
            }
        }
    }
}

/// [`filter_rows`] for the join loops.
fn filter_rows_lazy(ctx: &mut Ctx, f: &Filter) -> R<FilterRows> {
    if let Some(d) = &f.derived {
        // IndexCursor.find: an always false condition reads nothing, the view's query is not run
        if matches!(d.source, DerivedSource::Query(_))
            && f.index_conditions.iter().any(|c| matches!(c.compare, IndexCompare::False))
        {
            return Ok(FilterRows::Rows(Vec::new().into_iter()));
        }
        if let DerivedSource::Range { min, max, step } = &d.source {
            return match range_bounds(ctx, min, max, step.as_ref())? {
                Some((next, end, step)) => Ok(FilterRows::Range { next, end, step, key: 0, done: false }),
                None => Ok(FilterRows::Rows(Vec::new().into_iter())),
            };
        }
    }
    Ok(FilterRows::Rows(filter_rows(ctx, f)?.into_iter()))
}

/// `RangeTable`'s bounds and step; `None` when one is NULL (no rows).
fn range_bounds(ctx: &mut Ctx, min: &Ex, max: &Ex, step: Option<&Ex>) -> R<Option<(i64, i64, i64)>> {
    let a = eval(ctx, min)?;
    let b = eval(ctx, max)?;
    let st = match step {
        Some(e) => eval(ctx, e)?,
        None => Value::Bigint(1),
    };
    if a.is_null() || b.is_null() || st.is_null() {
        return Ok(None);
    }
    let (a, b, st) = (ops::get_long(&a)?, ops::get_long(&b)?, ops::get_long(&st)?);
    if st == 0 {
        return Err(DbException::get(message::STEP_SIZE_MUST_NOT_BE_ZERO, &[]));
    }
    Ok(Some((a, b, st)))
}

pub fn filter_rows(ctx: &mut Ctx, f: &Filter) -> R<Vec<SearchRow>> {
    if let Some(d) = &f.derived {
        if let (Some(pushed), Some((first, args))) = (&f.pushed, &f.pushed_args) {
            // a limited union view: the outer conditions filter the sides before the limit; an IN list runs the
            // query once per distinct value (IndexCursor), the rows following each other
            let mut fixed: Vec<Option<Value>> = Vec::with_capacity(args.len());
            let mut list: Option<(usize, usize, Vec<Value>)> = None;
            for (i, a) in args.iter().enumerate() {
                match a {
                    PushedArg::One(e) => fixed.push(Some(eval(ctx, e)?)),
                    PushedArg::List(column, l) => {
                        let mut values: Vec<Value> = Vec::new();
                        for e in l {
                            let v = eval(ctx, e)?;
                            if !v.is_null() {
                                values.push(v);
                            }
                        }
                        values.sort_by(|a, b| compare_rows_values(std::slice::from_ref(a), std::slice::from_ref(b)));
                        values.dedup_by(|a, b| compare_rows_values(std::slice::from_ref(a), std::slice::from_ref(b)) == Ordering::Equal);
                        list = Some((i, *column, values));
                        fixed.push(None);
                    }
                }
            }
            // QueryExpressionCursor.next: the rows of a run are compared with the search rows of the index, so a column
            // whose condition H2 could not push (ROWNUM, window) still gives each IN value its own rows
            let in_column = list.as_ref().map(|(at, column, _)| (*at, *column));
            let runs: Vec<Vec<Value>> = match list {
                None => vec![fixed.into_iter().flatten().collect()],
                Some((at, _, values)) => values
                    .into_iter()
                    .map(|v| fixed.iter().enumerate().map(|(i, x)| if i == at { v.clone() } else { x.clone().unwrap() }).collect())
                    .collect(),
            };
            let mut runnable = (**pushed).clone();
            bake_global_conditions(&mut runnable);
            let pushed = &runnable;
            let mut out = Vec::new();
            for run in runs {
                // a view has no parameters of its own: the pushed ones are all its query reads
                let mut params: Vec<Value> = if f.view.is_some() { Vec::new() } else { ctx.params.to_vec() };
                if params.len() < *first {
                    params.resize(*first, Value::Null);
                }
                params.extend(run);
                // TableFilter.startQuery: the pushed query's scan counts start again with each run
                set_scan_counts(pushed, &mut std::iter::repeat(0));
                                let mut rows = run_sub_params(ctx, pushed, &params)?.rows;
                if let Some((at, column)) = in_column {
                    let wanted = &params[params.len() - args.len() + at];
                    rows.retain(|r| {
                        r.get(column).is_some_and(|v| {
                            compare_rows_values(std::slice::from_ref(v), std::slice::from_ref(wanted)) == Ordering::Equal
                        })
                    });
                }
                out.extend(rows);
                let mut counts = Vec::new();
                scan_counts(pushed, &mut counts);
                // EXPLAIN ANALYZE of this statement prints the plan's own copy
                if let Some(plan_copy) = &f.pushed {
                    set_scan_counts(plan_copy, &mut counts.iter().copied());
                }
                if let Some((view, masks)) = &f.pushed_key {
                    let key = (ctx.session_id, *view, masks.clone());
                    if let Some(e) = ctx.db.view_indexes.borrow_mut().map.get_mut(&key) {
                        e.scans = counts;
                    }
                }
            }
            return Ok(to_search_rows(out));
        }
        let rows = derived_rows(ctx, d)?;
        // the view's own query ran: its scan counts are the view index's (no conditions were pushed)
        if let (Some((view, masks)), DerivedSource::Query(q), None) = (&f.pushed_key, &d.source, &f.pushed) {
            let mut counts = Vec::new();
            scan_counts(q, &mut counts);
            let key = (ctx.session_id, *view, masks.clone());
            if let Some(e) = ctx.db.view_indexes.borrow_mut().map.get_mut(&key) {
                e.scans = counts;
            }
        }
        return Ok(rows);
    }
    let Some(table_id) = f.table_id else {
        return Ok(vec![SearchRow { key: 0, values: Vec::new() }]);
    };
    let mut rows = match cursor_keys(ctx, f)? {
        None => ctx.db.table_rows(ctx.tx, table_id)?,
        Some(keys) => {
            let mut out = Vec::with_capacity(keys.len());
            let spatial = f.index.is_some_and(|i| matches!(ctx.db.indexes[&i].storage, IndexStorage::Spatial(_)));
            for k in keys {
                match ctx.db.get_row(ctx.tx, table_id, k)? {
                    Some(r) => out.push(r),
                    // MVSpatialIndex.MVStoreCursor.get: MVTable.getRow throws for an entry whose row is gone
                    None if spatial => {
                        let t = ctx.db.table(table_id);
                        return Err(DbException::get(
                            message::ROW_NOT_FOUND_IN_PRIMARY_INDEX,
                            &[&format!("\"{}.{}_DATA\"", t.schema, t.name), &format!("\"{k}\"")],
                        ));
                    }
                    None => {}
                }
            }
            out
        }
    };
    if f.reverse {
        rows.reverse();
    }
    Ok(rows)
}

/// Runs a prepared query inside a statement (a derived table, one side of a set operation, a subquery).
fn run_sub(ctx: &mut Ctx, q: &PreparedSelect) -> R<LocalResult> {
    run_sub_params(ctx, q, ctx.params)
}

/// `run_sub` with other parameter values.
fn run_sub_params(ctx: &mut Ctx, q: &PreparedSelect, params: &[Value]) -> R<LocalResult> {
    let mut sub = Ctx {
        db: &mut *ctx.db,
        tx: ctx.tx,
        params,
        rows: vec![None; q.filters.len()],
        tables: q.filters.iter().map(|f| f.table_id).collect(),
        aggregate_values: Vec::new(),
        now: ctx.now.clone(),
        schema: ctx.schema.clone(),
        search_path: ctx.search_path.clone(),
        catalog: ctx.catalog.clone(),
        user: ctx.user.clone(),
        lock_timeout: ctx.lock_timeout,
        subqueries: HashMap::new(),
        derived_results: HashMap::new(),
        lazy_query_execution: ctx.lazy_query_execution,
        outer: ctx.outer.clone(),
        session_id: ctx.session_id,
        auto_commit: ctx.auto_commit,
        row_number: ctx.row_number,
        next_value_for: HashMap::new(),
        prepared_checks: PreparedRowExprs::default(),
        insert_key: None,
        on_duplicate_row: None,
        variables: ctx.variables.clone(),
        domain_value: Value::Null,
        session_meta: ctx.session_meta.clone(),
        rownum: 0,
        rownum_accepted: 0,
    };
    run_select_in(&mut sub, q)
}

/// Runs a subquery with the current rows as its innermost enclosing level.
fn run_correlated(ctx: &mut Ctx, q: &PreparedSelect) -> R<Vec<Vec<Value>>> {
    let mut outer = ctx.outer.clone();
    outer.push(ctx.rows.clone());
    let mut sub = Ctx {
        db: &mut *ctx.db,
        tx: ctx.tx,
        params: ctx.params,
        rows: vec![None; q.filters.len()],
        tables: q.filters.iter().map(|f| f.table_id).collect(),
        aggregate_values: Vec::new(),
        now: ctx.now.clone(),
        schema: ctx.schema.clone(),
        search_path: ctx.search_path.clone(),
        catalog: ctx.catalog.clone(),
        user: ctx.user.clone(),
        lock_timeout: ctx.lock_timeout,
        subqueries: HashMap::new(),
        derived_results: HashMap::new(),
        lazy_query_execution: ctx.lazy_query_execution,
        outer,
        session_id: ctx.session_id,
        auto_commit: ctx.auto_commit,
        row_number: ctx.row_number,
        next_value_for: HashMap::new(),
        prepared_checks: PreparedRowExprs::default(),
        insert_key: None,
        on_duplicate_row: None,
        variables: ctx.variables.clone(),
        domain_value: Value::Null,
        session_meta: ctx.session_meta.clone(),
        rownum: 0,
        rownum_accepted: 0,
    };
    Ok(run_select_in(&mut sub, q)?.rows)
}

fn to_search_rows(rows: Vec<Vec<Value>>) -> Vec<SearchRow> {
    rows.into_iter()
        .enumerate()
        .map(|(i, r)| SearchRow { key: i as i64 + 1, values: r.into_iter().map(Some).collect() })
        .collect()
}

/// Compares two result rows by their values (`ValueRow` order in a distinct `LocalResult`).
fn compare_rows_values(a: &[Value], b: &[Value]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let c = crate::value::codec::compare_values(x, y, 0).or_else(|_| ops::compare(x, y)).unwrap_or(Ordering::Equal);
        if c != Ordering::Equal {
            return c;
        }
    }
    Ordering::Equal
}

/// The rows of a derived source.
/// Whether a derived table's query gives the same rows each time it runs within one execution: it reads no column of
/// an enclosing query, and nothing in it is non-deterministic (`isEverything(DETERMINISTIC_VISITOR)`) or locks rows.
fn derived_query_reusable(q: &PreparedSelect) -> bool {
    use super::optimizer::deterministic;
    let mut correlated = false;
    query_outer_refs(q, 1, &mut |_| correlated = true);
    !correlated
        && !q.for_update
        && q.expressions.iter().chain(q.condition.iter()).chain(q.having.iter()).chain(q.group_by.iter()).chain(q.qualify.iter()).all(deterministic)
        && q.aggregates.iter().all(|a| {
            a.window.is_none()
                && a.arg.iter().chain(a.filter.iter()).chain(a.extra.iter()).chain(a.order.iter().map(|(x, _)| x)).all(deterministic)
        })
        && q.filters.iter().all(|f| {
            f.join_condition.iter().all(deterministic)
                && match f.derived.as_deref().map(|d| &d.source) {
                    None => true,
                    Some(DerivedSource::Range { min, max, step }) => {
                        deterministic(min) && deterministic(max) && step.iter().all(deterministic)
                    }
                    Some(_) => false,
                }
        })
}

fn derived_rows(ctx: &mut Ctx, d: &Derived) -> R<Vec<SearchRow>> {
    let convert = |rows: Vec<Vec<Value>>, columns: &[ResultColumn]| -> R<Vec<Vec<Value>>> {
        rows.into_iter()
            .map(|r| {
                r.into_iter()
                    .zip(columns)
                    .map(|(v, c)| ops::convert_to(&v, &c.type_info, Conversion::Convert, None))
                    .collect::<R<Vec<_>>>()
            })
            .collect()
    };
    Ok(match &d.source {
        DerivedSource::Query(q) => {
            // Query.query: a deterministic query asked again with the same parameters over unchanged data gives its
            // last result; within one execution the data and the parameters do not change, so an uncorrelated
            // derived table read once per row of the outer loop runs once
            if ctx.db.optimize_reuse_results && !ctx.lazy_query_execution && ctx.outer.is_empty() && derived_query_reusable(q) {
                let key = &**q as *const PreparedSelect as usize;
                if let Some(rows) = ctx.derived_results.get(&key) {
                    return Ok(rows.clone());
                }
                let rows = to_search_rows(run_sub(ctx, q)?.rows);
                ctx.derived_results.insert(key, rows.clone());
                rows
            } else {
                to_search_rows(run_sub(ctx, q)?.rows)
            }
        }
        DerivedSource::Meta(meta) => {
            let user = ctx.user.clone();
            let state = super::information_schema::SessionStateView {
                session_id: ctx.session_id,
                variables: &ctx.variables,
                schema_search_path: ctx.search_path.as_deref(),
                current_schema: &ctx.schema,
            };
            let mut cx = super::information_schema::MetaContext {
                db: &mut *ctx.db,
                tx: ctx.tx,
                user: &user,
                session: Some(&ctx.session_meta),
                state: Some(state),
            };
            to_search_rows(super::information_schema::generate_rows(*meta, &mut cx)?)
        }
        DerivedSource::Values(rows) => {
            let mut out = Vec::with_capacity(rows.len());
            for r in rows {
                ctx.row_number += 1;
                let mut values = Vec::with_capacity(r.len());
                for (e, c) in r.iter().zip(&d.columns) {
                    values.push(ops::convert_to(&eval(ctx, e)?, &c.type_info, Conversion::Convert, None)?);
                }
                out.push(values);
            }
            to_search_rows(out)
        }
        DerivedSource::Union { union_type, left, right } => {
            let l = convert(run_sub(ctx, left)?.rows, &d.columns)?;
            let r = convert(run_sub(ctx, right)?.rows, &d.columns)?;
            let distinct = |rows: Vec<Vec<Value>>| -> Vec<Vec<Value>> {
                let mut out: Vec<Vec<Value>> = Vec::new();
                for row in rows {
                    if let Err(pos) = out.binary_search_by(|x| compare_rows_values(x, &row)) {
                        out.insert(pos, row);
                    }
                }
                out
            };
            let rows = match union_type {
                ast::UnionType::UnionAll => l.into_iter().chain(r).collect(),
                ast::UnionType::Union => distinct(l.into_iter().chain(r).collect()),
                ast::UnionType::Except => {
                    let r = distinct(r);
                    distinct(l)
                        .into_iter()
                        .filter(|x| r.binary_search_by(|y| compare_rows_values(y, x)).is_err())
                        .collect()
                }
                ast::UnionType::Intersect => {
                    let r = distinct(r);
                    distinct(l)
                        .into_iter()
                        .filter(|x| r.binary_search_by(|y| compare_rows_values(y, x)).is_ok())
                        .collect()
                }
            };
            to_search_rows(rows)
        }
        // ArrayTableFunction.getTable
        DerivedSource::ArrayTable { function, args, ordinality } => {
            let unnest = *function == 0;
            let mut lists: Vec<Vec<Value>> = Vec::with_capacity(args.len());
            let mut n = 0;
            for a in args {
                let v = eval(ctx, a)?;
                let l = match v {
                    Value::Null => Vec::new(),
                    Value::Array(l) | Value::Row(l) => l,
                    Value::Json(b) => match crate::util::json::parse_bytes(&b) {
                        Some(crate::util::json::Json::Array(items)) => {
                            items.iter().map(|x| Value::Json(crate::util::json::to_bytes(x))).collect()
                        }
                        _ => Vec::new(),
                    },
                    other => vec![other],
                };
                n = n.max(l.len());
                lists.push(l);
            }
            let mut out: Vec<Vec<Value>> = Vec::with_capacity(n);
            for row in 0..n {
                let mut r = Vec::with_capacity(d.columns.len());
                for (j, l) in lists.iter().enumerate() {
                    let v = match l.get(row) {
                        None => Value::Null,
                        Some(v) if unnest => v.clone(),
                        Some(v) => {
                            let c = &d.columns[j];
                            ops::convert_to(v, &c.type_info, Conversion::Assign, Some(&c.label))?
                        }
                    };
                    r.push(v);
                }
                if *ordinality {
                    r.push(Value::Integer(row as i32 + 1));
                }
                if *function == 2 {
                    if let Err(pos) = out.binary_search_by(|x| compare_rows_values(x, &r)) {
                        out.insert(pos, r);
                    }
                } else {
                    out.push(r);
                }
            }
            to_search_rows(out)
        }
        DerivedSource::CsvRead { args } => {
            let mut values = Vec::with_capacity(args.len());
            for a in args {
                values.push(eval(ctx, a)?);
            }
            if !ctx.db.users.get(&ctx.user).is_some_and(|u| u.admin) {
                return Err(DbException::get(message::ADMIN_RIGHTS_REQUIRED, &[]));
            }
            to_search_rows(super::csv_function::csv_read_rows(&values)?)
        }
        DerivedSource::JavaTable { java, args } => {
            let mut values = Vec::with_capacity(args.len());
            for a in args {
                values.push(eval(ctx, a)?);
            }
            let table = if crate::schema::function_alias::needs_connection(java.method) {
                let mut conn = super::dml::FiringSession::for_method(ctx);
                crate::schema::function_alias::call_table(java.method, &values, false, Some(&mut conn))?
            } else {
                crate::schema::function_alias::call_table(java.method, &values, false, None)?
            };
            to_search_rows(convert(table.rows, &d.columns)?)
        }
        DerivedSource::DeltaTable { .. } => {
            let key = d as *const Derived as usize;
            to_search_rows(DELTA_ROWS.with(|x| x.borrow().get(&key).cloned().unwrap_or_default()))
        }
        DerivedSource::WorkTable(id) => {
            to_search_rows(WORK_TABLES.with(|w| w.borrow().get(id).cloned().unwrap_or_default()))
        }
        DerivedSource::Recursive { id, union_all, anchor, step } => {
            let mut result: Vec<Vec<Value>> = Vec::new();
            let mut add = |rows: &[Vec<Value>]| {
                for r in rows {
                    if *union_all {
                        result.push(r.clone());
                    } else if let Err(pos) = result.binary_search_by(|x| compare_rows_values(x, r)) {
                        result.insert(pos, r.clone());
                    }
                }
            };
            let mut working = convert(run_sub(ctx, anchor)?.rows, &d.columns)?;
            add(&working);
            let saved = WORK_TABLES.with(|w| w.borrow().get(id).cloned());
            let r = (|| -> R<()> {
                loop {
                    WORK_TABLES.with(|w| w.borrow_mut().insert(*id, std::mem::take(&mut working)));
                    let rows = convert(run_sub(ctx, step)?.rows, &d.columns)?;
                    if rows.is_empty() {
                        return Ok(());
                    }
                    add(&rows);
                    working = rows;
                }
            })();
            WORK_TABLES.with(|w| {
                let mut w = w.borrow_mut();
                match saved {
                    Some(x) => w.insert(*id, x),
                    None => w.remove(id),
                }
            });
            r?;
            to_search_rows(result)
        }
        DerivedSource::Range { min, max, step } => match range_bounds(ctx, min, max, step.as_ref())? {
            Some((next, end, step)) => FilterRows::Range { next, end, step, key: 0, done: false }.collect(),
            None => Vec::new(),
        },
    })
}

/// `TableFilter.next()` over the join order: calls `emit` for every combination that passes the conditions.
fn join(
    ctx: &mut Ctx,
    filters: &[Filter],
    order: &[usize],
    condition: Option<&Ex>,
    depth: usize,
    emit: &mut dyn FnMut(&mut Ctx) -> R<bool>,
) -> R<bool> {
    if depth == order.len() {
        // Select.queryFlat: setCurrentRowNumber(rowNumber + 1), then ++rowNumber for an accepted row
        ctx.rownum = ctx.rownum_accepted + 1;
        // Prepared.setCurrentRowNumber: every 128th row checks for cancellation (Command.cancel, the query timeout)
        crate::engine::cancel::row_scanned(ctx.db)?;
        if let Some(c) = condition {
            if bool_of(&eval(ctx, c)?)? != Some(true) {
                return Ok(true);
            }
        }
        ctx.rownum_accepted += 1;
        return emit(ctx);
    }
    let fi = order[depth];
    let f = &filters[fi];
    if let Some(members) = &f.nested {
        return join_nested(ctx, filters, order, condition, depth, emit, fi, members);
    }
    let rows = filter_rows_lazy(ctx, f)?;
    // TableFilter.next: every cursor read counts, the one that finds no more rows too (not for an always false
    // index condition)
    let always_false = f.index_conditions.iter().any(|c| matches!(c.compare, IndexCompare::False));
    let mut scanned = 0i64;
    let mut matched = false;
    for r in rows {
        scanned += 1;
        ctx.rows[fi] = Some(r);
        if let Some(j) = &f.join_condition {
            if bool_of(&eval(ctx, j)?)? != Some(true) {
                continue;
            }
        }
        matched = true;
        if !join(ctx, filters, order, condition, depth + 1, emit)? {
            ctx.rows[fi] = None;
            f.scan_count.set(f.scan_count.get() + scanned);
            return Ok(false);
        }
    }
    if !always_false {
        scanned += 1;
    }
    f.scan_count.set(f.scan_count.get() + scanned);
    if !matched && f.outer {
        ctx.rows[fi] = None;
        if !join(ctx, filters, order, condition, depth + 1, emit)? {
            return Ok(false);
        }
    }
    ctx.rows[fi] = None;
    Ok(true)
}

/// `TableFilter.next()` of a nested join: every row of its join chain that passes the nested join's condition
/// continues the outer join order; an outer joined nested join without one continues with the null row of every
/// filter in it.
#[allow(clippy::too_many_arguments)]
fn join_nested(
    ctx: &mut Ctx,
    filters: &[Filter],
    order: &[usize],
    condition: Option<&Ex>,
    depth: usize,
    emit: &mut dyn FnMut(&mut Ctx) -> R<bool>,
    fi: usize,
    members: &[usize],
) -> R<bool> {
    let f = &filters[fi];
    ctx.rows[fi] = filter_rows_lazy(ctx, f)?.next();
    let mut matched = false;
    let mut stop = false;
    join_chain(ctx, filters, members, 0, &mut |ctx: &mut Ctx| {
        if let Some(j) = &f.join_condition {
            if bool_of(&eval(ctx, j)?)? != Some(true) {
                return Ok(true);
            }
        }
        matched = true;
        if !join(ctx, filters, order, condition, depth + 1, emit)? {
            stop = true;
            return Ok(false);
        }
        Ok(true)
    })?;
    if !stop && !matched && f.outer {
        fn null_rows(ctx: &mut Ctx, filters: &[Filter], members: &[usize]) {
            for &m in members {
                ctx.rows[m] = None;
                if let Some(n) = &filters[m].nested {
                    null_rows(ctx, filters, n);
                }
            }
        }
        null_rows(ctx, filters, members);
        if !join(ctx, filters, order, condition, depth + 1, emit)? {
            stop = true;
        }
    }
    ctx.rows[fi] = None;
    Ok(!stop)
}

/// The join chain of a nested join: [`join`] without the statement's condition and row numbering.
fn join_chain(
    ctx: &mut Ctx,
    filters: &[Filter],
    chain: &[usize],
    depth: usize,
    emit: &mut dyn FnMut(&mut Ctx) -> R<bool>,
) -> R<bool> {
    if depth == chain.len() {
        return emit(ctx);
    }
    let fi = chain[depth];
    let f = &filters[fi];
    if let Some(members) = &f.nested {
        // a nested join inside a nested join: its rows, then the rest of this chain
        let f_outer = f.outer;
        let join_condition = f.join_condition.clone();
        ctx.rows[fi] = filter_rows_lazy(ctx, f)?.next();
        let mut matched = false;
        let mut stop = false;
        join_chain(ctx, filters, members, 0, &mut |ctx: &mut Ctx| {
            if let Some(j) = &join_condition {
                if bool_of(&eval(ctx, j)?)? != Some(true) {
                    return Ok(true);
                }
            }
            matched = true;
            if !join_chain(ctx, filters, chain, depth + 1, emit)? {
                stop = true;
                return Ok(false);
            }
            Ok(true)
        })?;
        if !stop && !matched && f_outer {
            for &m in members {
                ctx.rows[m] = None;
            }
            if !join_chain(ctx, filters, chain, depth + 1, emit)? {
                stop = true;
            }
        }
        ctx.rows[fi] = None;
        return Ok(!stop);
    }
    let rows = filter_rows_lazy(ctx, f)?;
    let mut matched = false;
    for r in rows {
        ctx.rows[fi] = Some(r);
        if let Some(j) = &f.join_condition {
            if bool_of(&eval(ctx, j)?)? != Some(true) {
                continue;
            }
        }
        matched = true;
        if !join_chain(ctx, filters, chain, depth + 1, emit)? {
            ctx.rows[fi] = None;
            return Ok(false);
        }
    }
    if !matched && f.outer {
        ctx.rows[fi] = None;
        if !join_chain(ctx, filters, chain, depth + 1, emit)? {
            return Ok(false);
        }
    }
    ctx.rows[fi] = None;
    Ok(true)
}

/// Visits the rows of a single-table statement (UPDATE / DELETE) that pass its condition.
pub fn for_each_row(
    ctx: &mut Ctx,
    filters: &[Filter],
    condition: Option<&Ex>,
    emit: &mut dyn FnMut(&mut Ctx) -> R<bool>,
) -> R<()> {
    let order: Vec<usize> = (0..filters.len()).collect();
    join(ctx, filters, &order, condition, 0, emit)?;
    Ok(())
}

/// A context for evaluating expressions over filters.
pub fn new_ctx<'a>(db: &'a mut Database, s: &mut SessionState, filters: &[Filter], params: &'a [Value]) -> R<Ctx<'a>> {
    let tx = s.transaction(db)?;
    let catalog = db.short_name.clone();
    Ok(Ctx {
        tx,
        params,
        rows: vec![None; filters.len()],
        tables: filters.iter().map(|f| f.table_id).collect(),
        aggregate_values: Vec::new(),
        now: s.now(),
        schema: s.current_schema.clone(),
        search_path: s.schema_search_path.clone(),
        catalog,
        user: s.user.clone(),
        lock_timeout: s.lock_timeout,
        subqueries: HashMap::new(),
        derived_results: HashMap::new(),
        lazy_query_execution: s.lazy_query_execution,
        outer: Vec::new(),
        session_id: s.id,
        auto_commit: s.auto_commit,
        row_number: 0,
        next_value_for: HashMap::new(),
        prepared_checks: PreparedRowExprs::default(),
        insert_key: None,
        on_duplicate_row: None,
        variables: s.variables.clone(),
        domain_value: Value::Null,
        rownum: 0,
        rownum_accepted: 0,
        session_meta: super::information_schema::SessionMeta {
            id: s.id,
            isolation_level: s.isolation_level,
            query_timeout: s.query_timeout,
            truncate_large_length: s.truncate_large_length,
            variable_binary: s.variable_binary,
            non_keywords: s.non_keywords.clone(),
            session_start: s.session_start.clone(),
            auto_commit_at_transaction_end: s.auto_commit_at_transaction_end,
            trigger_depth: s.trigger_depth,
        },
        db,
    })
}

/// `Select.queryWithoutCache` → `LocalResult`.
pub fn run_select(db: &mut Database, s: &mut SessionState, p: &PreparedSelect, params: &[Value]) -> R<LocalResult> {
    // TableFilter.startQuery: the scan counts start again
    for f in &p.filters {
        f.scan_count.set(0);
    }
    if p.sort.iter().any(|t| t.param.is_some()) {
        // Query.prepareOrder: the parameter names the result column (a NULL one, the first)
        let mut q = p.clone();
        for t in &mut q.sort {
            let Some(n) = t.param.take() else { continue };
            let v = params.get(n).cloned().unwrap_or(Value::Null);
            let (mut idx, mut reverse) = (0i64, false);
            if !v.is_null() {
                let i = ops::get_long(&ops::convert_to(&v, &TypeInfo::INTEGER, Conversion::Convert, None)?)?;
                reverse = i < 0;
                idx = i.abs() - 1;
                if idx < 0 || idx as usize >= q.expressions.len() {
                    return Err(DbException::get(message::ORDER_BY_NOT_IN_RESULT, &[&(idx + 1).to_string()]));
                }
            }
            t.column = idx as usize;
            if reverse {
                t.sort_type ^= sort_order::DESCENDING;
            }
        }
        return run_select(db, s, &q, params);
    }
    run_delta_tables(db, s, p, params)?;
    let mut ctx = new_ctx(db, s, &p.filters, params)?;
    let mut r = run_select_in(&mut ctx, p)?;
    // Parameter.getType(): a bare parameter's column has the type of the value it holds when the query runs
    for (c, e) in r.columns.iter_mut().zip(&p.expressions) {
        if let (Ex::Param(i), true) = (e, c.type_info.value_type == vt::UNKNOWN) {
            if let Some(v) = params.get(*i) {
                c.type_info = ops::type_of(v);
            }
        }
    }
    Ok(r)
}

/// Runs `f` with no delta collector: the statements a trigger runs in the firing session do not feed the
/// delta table of the statement that fired it (each command has its own `deltaChangeCollector`).
pub fn without_delta_collector<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(Option<(ast::DeltaOption, Vec<Vec<Value>>)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let saved = self.0.take();
            DELTA_COLLECTOR.with(|d| *d.borrow_mut() = saved);
        }
    }
    let _restore = Restore(DELTA_COLLECTOR.with(|d| d.borrow_mut().take()));
    f()
}

/// Runs `f` with a collector of the rows its data change statement leaves in the target table
/// (`ResultOption.FINAL`), as `CommandContainer.executeUpdateWithGeneratedKeys` hands one to the statement.
pub fn with_final_rows<T>(f: impl FnOnce() -> T) -> (T, Vec<Vec<Value>>) {
    let saved = DELTA_COLLECTOR.with(|d| d.replace(Some((ast::DeltaOption::Final, Vec::new()))));
    let r = f();
    let rows = DELTA_COLLECTOR.with(|d| d.replace(saved)).map(|(_, rows)| rows).unwrap_or_default();
    (r, rows)
}

/// `deltaChangeCollector.addRow`: a row of the running data change statement, when a delta table collects
/// rows of this kind.
pub fn collect_delta_row(option: ast::DeltaOption, values: &[Option<Value>]) {
    DELTA_COLLECTOR.with(|d| {
        if let Some((o, rows)) = &mut *d.borrow_mut() {
            if *o == option {
                rows.push(values.iter().map(|v| v.clone().unwrap_or(Value::Null)).collect());
            }
        }
    });
}

/// `DataChangeDeltaTable.getResult`: runs the data change statements of a query's delta tables (before the
/// query reads them) and keeps the rows each collects.
fn run_delta_tables(db: &mut Database, s: &mut SessionState, p: &PreparedSelect, params: &[Value]) -> R<()> {
    fn find<'a>(p: &'a PreparedSelect, out: &mut Vec<&'a Derived>) {
        for f in &p.filters {
            let Some(d) = &f.derived else { continue };
            match &d.source {
                DerivedSource::DeltaTable { .. } => out.push(d),
                DerivedSource::Query(q) => find(q, out),
                DerivedSource::Union { left, right, .. } => {
                    find(left, out);
                    find(right, out);
                }
                DerivedSource::Recursive { anchor, step, .. } => {
                    find(anchor, out);
                    find(step, out);
                }
                _ => {}
            }
        }
    }
    let mut found = Vec::new();
    find(p, &mut found);
    for d in found {
        let DerivedSource::DeltaTable { option, statement, sql } = &d.source else { continue };
        let key = d as *const Derived as usize;
        let prepared = prepare(db, s, statement)?;
        let c = super::CommandContainer {
            sql: sql.clone(),
            parsed: ast::Parsed {
                statement: (**statement).clone(),
                sql: sql.clone(),
                parameter_count: 0,
                remaining: None,
                prepare_always: false,
                param_values: Vec::new(),
            },
            meta_id: db.modification_meta_id(),
            prepared,
            can_reuse: Default::default(),
            parameter_types: Vec::new(),
            list: Vec::new(),
            tail: None,
            procedure_query: Default::default(),
        };
        let saved = DELTA_COLLECTOR.with(|x| x.replace(Some((*option, Vec::new()))));
        let r = super::dml::update(db, s, &c, params);
        let collected = DELTA_COLLECTOR.with(|x| x.replace(saved)).map(|(_, rows)| rows).unwrap_or_default();
        r?;
        DELTA_ROWS.with(|x| x.borrow_mut().insert(key, collected));
    }
    Ok(())
}

/// The row count of a lone range table read only by `COUNT(*)` (`RangeTable.getRowCount()`), `None` otherwise.
fn quick_range_count(ctx: &mut Ctx, p: &PreparedSelect) -> R<Option<i64>> {
    if p.filters.len() != 1 || p.condition.is_some() || p.aggregates.is_empty() {
        return Ok(None);
    }
    if p.aggregates.iter().any(|a| a.window.is_some()) {
        return Ok(None);
    }
    if !p.aggregates.iter().all(|a| a.kind == AggregateType::CountAll && a.filter.is_none() && !a.distinct) {
        return Ok(None);
    }
    let Some(DerivedSource::Range { min, max, step }) = p.filters[0].derived.as_deref().map(|d| &d.source) else {
        return Ok(None);
    };
    let a = eval(ctx, min)?;
    let b = eval(ctx, max)?;
    let st = match step {
        Some(e) => eval(ctx, e)?,
        None => Value::Bigint(1),
    };
    if a.is_null() || b.is_null() || st.is_null() {
        return Ok(Some(0));
    }
    let (a, b, st) = (ops::get_long(&a)? as i128, ops::get_long(&b)? as i128, ops::get_long(&st)? as i128);
    if st == 0 {
        return Err(DbException::get(message::STEP_SIZE_MUST_NOT_BE_ZERO, &[]));
    }
    let n = if (st > 0 && a > b) || (st < 0 && a < b) { 0 } else { (b - a) / st + 1 };
    Ok(Some(n.min(i64::MAX as i128) as i64))
}

fn run_select_in(ctx: &mut Ctx, p: &PreparedSelect) -> R<LocalResult> {
    // topTableFilter.lock(session): a READ lock of each table read
    for id in p.filters.iter().filter_map(|f| f.table_id) {
        ctx.db.lock_table_read(ctx.session_id, id)?;
    }
    let mut rows: Vec<Vec<Value>> = Vec::new();
    // `isWindowQuery`: rows (or groups) are gathered first, the window operations computed over them, and the
    // select list evaluated last
    let window = p.aggregates.iter().any(|a| a.window.is_some()) || p.qualify.is_some();
    let mut bases: Vec<(Vec<Option<SearchRow>>, Vec<Value>)> = Vec::new();
    if p.group_query && !p.group_by.is_empty() {
        // `SelectGroups.Grouped`: groups ordered by their key values (a TreeMap of ValueRow)
        struct Group {
            key: Vec<Value>,
            acc: Vec<Accumulator>,
            rows: Vec<Option<SearchRow>>,
            lazy: Vec<Value>,
        }
        let mut groups: Vec<Group> = Vec::new();
        join(ctx, &p.filters, &p.order, p.condition.as_ref(), 0, &mut |ctx| {
            let mut key = Vec::with_capacity(p.group_by.len());
            for g in &p.group_by {
                key.push(eval(ctx, g)?);
            }
            let gi = match groups.binary_search_by(|x| compare_rows_values(&x.key, &key)) {
                Ok(i) => {
                    check_lazy_grouped(ctx, p, &groups[i].lazy)?;
                    i
                }
                Err(i) => {
                    let acc = p.aggregates.iter().map(|_| Accumulator::default()).collect();
                    let lazy = p.plan.lazy_grouped.iter().map(|(e, _)| eval(ctx, e)).collect::<R<Vec<_>>>()?;
                    groups.insert(i, Group { key, acc, rows: ctx.rows.clone(), lazy });
                    i
                }
            };
            for (i, a) in p.aggregates.iter().enumerate() {
                if a.window.is_some() {
                    continue;
                }
                if let Some(f) = &a.filter {
                    if bool_of(&eval(ctx, f)?)? != Some(true) {
                        continue;
                    }
                }
                let v = match &a.arg {
                    Some(x) => Some(eval(ctx, x)?),
                    None => None,
                };
                let keys = a.key_exprs().map(|e| eval(ctx, e)).collect::<R<Vec<_>>>()?;
                groups[gi].acc[i].add(a, v, keys)?;
            }
            Ok(true)
        })?;
        for g in groups {
            ctx.aggregate_values = p.aggregates.iter().zip(&g.acc).map(|(a, x)| x.value(a)).collect::<R<Vec<_>>>()?;
            ctx.rows = g.rows;
            if let Some(h) = &p.having {
                if bool_of(&eval(ctx, h)?)? != Some(true) {
                    continue;
                }
            }
            if window {
                bases.push((ctx.rows.clone(), ctx.aggregate_values.clone()));
                continue;
            }
            // `Select.constructGroupResultRow`: the keys fill their select expressions, copies repeat the
            // original, the rest are evaluated in order
            let mut row = vec![Value::Null; p.expressions.len()];
            for (k, f) in p.plan.group_found.iter().enumerate() {
                if let Some(i) = f {
                    row[*i] = g.key[k].clone();
                }
            }
            for (i, e) in p.expressions.iter().enumerate() {
                if p.plan.group_expr.get(i).copied().unwrap_or(false) {
                    continue;
                }
                match p.plan.group_copies.get(i) {
                    Some(&c) if c >= 0 => row[i] = row[c as usize].clone(),
                    _ => row[i] = eval(ctx, e)?,
                }
            }
            rows.push(row);
        }
        ctx.rows = vec![None; p.filters.len()];
    } else if p.group_query {
        // one group over every row
        let mut acc: Vec<Accumulator> = p.aggregates.iter().map(|_| Accumulator::default()).collect();
        let mut first: Option<(Vec<Option<SearchRow>>, Vec<Value>)> = None;
        if let Some(n) = quick_range_count(ctx, p)? {
            // `Select.isQuickAggregateQuery`: COUNT(*) over a range table answers `RangeTable.getRowCount()`
            for a in &mut acc {
                a.count = n;
            }
        } else {
            join(ctx, &p.filters, &p.order, p.condition.as_ref(), 0, &mut |ctx| {
                // the group's first row keeps the values of its columns outside aggregates
                match &first {
                    None => {
                        let lazy = p.plan.lazy_grouped.iter().map(|(e, _)| eval(ctx, e)).collect::<R<Vec<_>>>()?;
                        first = Some((ctx.rows.clone(), lazy));
                    }
                    Some((_, lazy)) => check_lazy_grouped(ctx, p, lazy)?,
                }
                for (i, a) in p.aggregates.iter().enumerate() {
                    if a.window.is_some() {
                        continue;
                    }
                    if let Some(f) = &a.filter {
                        if bool_of(&eval(ctx, f)?)? != Some(true) {
                            continue;
                        }
                    }
                    let v = match &a.arg {
                        Some(x) => Some(eval(ctx, x)?),
                        None => None,
                    };
                    let keys = a.key_exprs().map(|e| eval(ctx, e)).collect::<R<Vec<_>>>()?;
                    acc[i].add(a, v, keys)?;
                }
                Ok(true)
            })?;
        }
        ctx.aggregate_values = p.aggregates.iter().zip(&acc).map(|(a, x)| x.value(a)).collect::<R<Vec<_>>>()?;
        ctx.rows = match first {
            Some((rows, _)) => rows,
            None => {
                // ExpressionColumn.getValue: a column of the group without rows has no value
                let name = p.plan.window_grouped.as_ref().or(p.plan.lazy_grouped.first().map(|(_, n)| n));
                if let Some(name) = name {
                    return Err(DbException::get(message::MUST_GROUP_BY_COLUMN_1, &[name]));
                }
                vec![None; p.filters.len()]
            }
        };
        let keep = match &p.having {
            Some(h) => bool_of(&eval(ctx, h)?)? == Some(true),
            None => true,
        };
        if keep && window {
            bases.push((ctx.rows.clone(), ctx.aggregate_values.clone()));
        } else if keep {
            let mut row = Vec::with_capacity(p.expressions.len());
            for e in &p.expressions {
                row.push(eval(ctx, e)?);
            }
            rows.push(row);
        }
    } else {
        join(ctx, &p.filters, &p.order, p.condition.as_ref(), 0, &mut |ctx| {
            // Select.isConditionMetForUpdate: every row of the join is locked as the scan meets it; a row that is
            // gone, or held under SKIP LOCKED, drops out of the result
            if p.for_update {
                let held: Vec<(usize, i32)> = ctx
                    .rows
                    .iter()
                    .enumerate()
                    .filter_map(|(i, r)| Some((i, ctx.tables[i]?)).filter(|_| r.is_some()))
                    .collect();
                let mut changed = false;
                for (i, t) in held {
                    let Some(old) = ctx.rows[i].clone() else { continue };
                    let Some(locked) = ctx.db.lock_row_latest(ctx.tx, t, &old, p.for_update_timeout)? else {
                        return Ok(true);
                    };
                    if locked != old {
                        ctx.rows[i] = Some(locked);
                        changed = true;
                    }
                }
                // a row another session changed while this one waited is read again, and the condition with it
                if changed {
                    if let Some(c) = p.condition.as_ref() {
                        if bool_of(&eval(ctx, c)?)? != Some(true) {
                            return Ok(true);
                        }
                    }
                }
            }
            ctx.row_number += 1;
            if window {
                bases.push((ctx.rows.clone(), Vec::new()));
                return Ok(true);
            }
            let mut row = Vec::with_capacity(p.expressions.len());
            for e in &p.expressions {
                row.push(eval(ctx, e)?);
            }
            rows.push(row);
            Ok(true)
        })?;
    }
    if window {
        rows = run_windows(ctx, p, bases)?;
    }
    // Query.getOffsetFetch: a NULL OFFSET or FETCH is as invalid as a negative one
    let offset = match &p.offset {
        Some(e) => Some(offset_fetch_value(&eval(ctx, e)?, "result OFFSET")?),
        None => None,
    };
    let fetch = match &p.fetch {
        Some(e) => Some(offset_fetch_value(&eval(ctx, e)?, "result FETCH")?),
        None => None,
    };
    finish_result(p, rows, offset, fetch)
}

/// `ExpressionColumn.updateAggregate` for a further row of a group: its columns outside aggregates must equal
/// the group's.
fn check_lazy_grouped(ctx: &mut Ctx, p: &PreparedSelect, values: &[Value]) -> R<()> {
    for ((e, name), v) in p.plan.lazy_grouped.iter().zip(values) {
        if !group_values_equal(&eval(ctx, e)?, v) {
            return Err(DbException::get(message::MUST_GROUP_BY_COLUMN_1, &[name]));
        }
    }
    Ok(())
}

/// The window stage of `Select.queryWindow` / `queryGroupWindow` and `processGroupResult`: the window operations
/// over the gathered rows (or groups), then QUALIFY and the select list per row.
fn run_windows(
    ctx: &mut Ctx,
    p: &PreparedSelect,
    bases: Vec<(Vec<Option<SearchRow>>, Vec<Value>)>,
) -> R<Vec<Vec<Value>>> {
    let n = bases.len();
    let width = p.aggregates.len();
    let bases: Vec<(Vec<Option<SearchRow>>, Vec<Value>)> = bases
        .into_iter()
        .map(|(r, mut a)| {
            a.resize(width, Value::Null);
            (r, a)
        })
        .collect();
    let mut values: Vec<Vec<Value>> = bases.iter().map(|b| b.1.clone()).collect();
    for (slot, a) in p.aggregates.iter().enumerate() {
        let Some(w) = &a.window else { continue };
        let r = window_values(ctx, a, w, &bases)?;
        for (i, v) in r.into_iter().enumerate().take(n) {
            values[i][slot] = v;
        }
    }
    let mut rows = Vec::with_capacity(n);
    for (i, (r, _)) in bases.into_iter().enumerate() {
        ctx.rows = r;
        ctx.aggregate_values = std::mem::take(&mut values[i]);
        if let Some(q) = &p.qualify {
            if bool_of(&eval(ctx, q)?)? != Some(true) {
                continue;
            }
        }
        let mut row = Vec::with_capacity(p.expressions.len());
        for e in &p.expressions {
            row.push(eval(ctx, e)?);
        }
        rows.push(row);
    }
    ctx.rows = vec![None; p.filters.len()];
    ctx.aggregate_values = Vec::new();
    Ok(rows)
}

/// The value of one window operation for every gathered row (`DataAnalysisOperation.updateAggregate` at
/// `STAGE_WINDOW`, then `getWindowResult`).
fn window_values(
    ctx: &mut Ctx,
    a: &AggDef,
    w: &WinDef,
    bases: &[(Vec<Option<SearchRow>>, Vec<Value>)],
) -> R<Vec<Value>> {
    let spec = &w.spec;
    let has_order = spec.order_by.is_some();
    let ordered = w.function.is_some() || spec.is_ordered();
    let eval_bound = |ctx: &mut Ctx, b: Option<&Bound<Ex>>| -> R<Value> {
        match b.and_then(|b| b.value.as_deref()) {
            Some(x) => eval(ctx, x),
            None => Ok(Value::Null),
        }
    };
    // partitions in the order their first row came, with the rows of an ordered operation or the running
    // aggregate of an unordered one
    struct Partition {
        key: Vec<Value>,
        rows: Vec<WRow>,
        acc: Accumulator,
    }
    let mut parts: Vec<Partition> = Vec::new();
    let mut row_part = Vec::with_capacity(bases.len());
    for (i, (r, aggs)) in bases.iter().enumerate() {
        ctx.rows = r.clone();
        ctx.aggregate_values = aggs.clone();
        let mut key = Vec::new();
        for x in spec.partition_by.iter().flatten() {
            key.push(eval(ctx, x)?);
        }
        let pi = match parts.iter().position(|x| compare_rows_values(&x.key, &key) == Ordering::Equal) {
            Some(pi) => pi,
            None => {
                parts.push(Partition { key, rows: Vec::new(), acc: Accumulator::default() });
                parts.len() - 1
            }
        };
        row_part.push(pi);
        match &w.function {
            Some(f) => {
                let mut args = Vec::with_capacity(f.args.len());
                for x in &f.args {
                    args.push(eval(ctx, x)?);
                }
                let keys = if has_order {
                    spec.order_by.iter().flatten().map(|(x, _)| eval(ctx, x)).collect::<R<Vec<_>>>()?
                } else {
                    vec![args.first().cloned().unwrap_or(Value::Null); args.len()]
                };
                let start_bound = eval_bound(ctx, spec.frame.as_ref().map(|f| &f.starting))?;
                let following_bound = eval_bound(ctx, spec.frame.as_ref().and_then(|f| f.following.as_ref()))?;
                parts[pi].rows.push(WRow { args, keys, start_bound, following_bound, id: i });
            }
            None => {
                let pass = match &a.filter {
                    Some(f) => bool_of(&eval(ctx, f)?)? == Some(true),
                    None => true,
                };
                if !ordered && !pass {
                    continue;
                }
                let arg = match &a.arg {
                    Some(x) => eval(ctx, x)?,
                    None => Value::Null,
                };
                let mut args = vec![arg, Value::Boolean(pass)];
                for (x, _) in &a.order {
                    args.push(eval(ctx, x)?);
                }
                for x in a.key_exprs().skip(a.order.len()) {
                    args.push(eval(ctx, x)?);
                }
                if !ordered {
                    let v = if a.arg.is_some() { Some(args[0].clone()) } else { None };
                    parts[pi].acc.add(a, v, args.split_off(2))?;
                    continue;
                }
                let keys = spec.order_by.iter().flatten().map(|(x, _)| eval(ctx, x)).collect::<R<Vec<_>>>()?;
                let start_bound = eval_bound(ctx, spec.frame.as_ref().map(|f| &f.starting))?;
                let following_bound = eval_bound(ctx, spec.frame.as_ref().and_then(|f| f.following.as_ref()))?;
                parts[pi].rows.push(WRow { args, keys, start_bound, following_bound, id: i });
            }
        }
    }
    let mut result = vec![Value::Null; bases.len()];
    if !ordered {
        // window aggregate without ORDER BY: one value per partition
        for (i, pi) in row_part.iter().enumerate() {
            result[i] = parts[*pi].acc.value(a)?;
        }
        return Ok(result);
    }
    let order_types: Vec<i32> = match (&w.function, &spec.order_by) {
        (_, Some(o)) => o.iter().map(|(_, t)| *t).collect(),
        (Some(f), None) => vec![0; f.args.len()],
        (None, None) => Vec::new(),
    };
    let db: &Database = &*ctx.db;
    let mut op = |plus: bool, x: &Value, y: &Value| -> R<Value> {
        let e = Expression::BinaryOperation {
            op: if plus { BinaryOp::Plus } else { BinaryOp::Minus },
            left: Box::new(Expression::Value(x.clone())),
            right: Box::new(Expression::Value(y.clone())),
        };
        let ex = Scope { db, filters: &[], aggregates: None, session: None }.resolve(&e)?;
        fold(&ex)
    };
    let mut out: Vec<(usize, Value)> = Vec::new();
    for part in &mut parts {
        if part.rows.is_empty() {
            continue;
        }
        let sort_types = if w.function.is_some() || has_order { Some(order_types.as_slice()) } else { None };
        if has_order {
            let sort = Sort { types: sort_types };
            part.rows.sort_by(|x, y| sort.compare(x, y));
        }
        let fc = FrameCtx { frame: spec.frame.as_ref(), has_order, rows: &part.rows, sort: Sort { types: sort_types } };
        match &w.function {
            Some(f) => crate::expression::analysis::window_function_results(
                f.kind,
                &fc,
                f.from_last,
                f.ignore_nulls,
                f.args.len(),
                &a.type_info,
                &mut op,
                &mut out,
            )?,
            None => aggregate_over(a, &fc, &mut op, &mut out)?,
        }
    }
    for (id, v) in out {
        result[id] = v;
    }
    // rows whose partition collected nothing (a FILTER excluded every row): the empty aggregate
    for (i, pi) in row_part.iter().enumerate() {
        if parts[*pi].rows.is_empty() {
            result[i] = Accumulator::default().value(a)?;
        }
    }
    Ok(result)
}

/// Adds a remembered row to an aggregate (`Aggregate.updateFromExpressions`: rows the FILTER rejected stay out).
fn add_window_row(acc: &mut Accumulator, a: &AggDef, row: &WRow) -> R<()> {
    if row.args[1] != Value::Boolean(true) {
        return Ok(());
    }
    let v = if a.arg.is_some() { Some(row.args[0].clone()) } else { None };
    acc.add(a, v, row.args[2..].to_vec())
}

/// `AbstractAggregate.getOrderedResultLoop`: a window aggregate over each row's frame, through the same
/// evaluation paths as H2 (they differ in the order rows are added).
fn aggregate_over(
    a: &AggDef,
    fc: &FrameCtx<Ex>,
    op: &mut crate::expression::analysis::RangeOp,
    out: &mut Vec<(usize, Value)>,
) -> R<()> {
    let rows = fc.rows;
    let size = rows.len();
    let frame = fc.frame;
    let mut grouped = frame.is_none_or(|f| f.units != FrameUnits::Rows && f.exclusion.is_group_or_no_others());
    let process_group = |out: &mut Vec<(usize, Value)>, r: &Value, mut i: usize, grouped: bool| -> usize {
        let first = i;
        loop {
            out.push((rows[i].id, r.clone()));
            i += 1;
            if !(i < size && grouped && fc.sort.compare(&rows[first], &rows[i]) == Ordering::Equal) {
                break;
            }
        }
        i
    };
    let fast = |out: &mut Vec<(usize, Value)>, op: &mut crate::expression::analysis::RangeOp, grouped: bool| -> R<()> {
        let mut acc = Accumulator::default();
        let mut last_included: i64 = -1;
        let mut r: Option<Value> = None;
        let mut i = 0;
        while i < size {
            let new_last = fc.end_index(i, op)?;
            if new_last > last_included {
                for j in (last_included + 1)..=new_last {
                    add_window_row(&mut acc, a, &rows[j as usize])?;
                }
                last_included = new_last;
                r = Some(acc.value(a)?);
            } else if r.is_none() {
                r = Some(acc.value(a)?);
            }
            i = process_group(out, r.as_ref().unwrap(), i, grouped);
        }
        Ok(())
    };
    let Some(frame) = frame else {
        return fast(out, op, grouped);
    };
    let mut variable = frame.is_variable_bounds();
    if variable {
        // checkVariableBounds
        let differs = |get: &dyn Fn(&WRow) -> &Value| rows.iter().skip(1).any(|x| get(x) != get(&rows[0]));
        variable = (frame.starting.variable && differs(&|x| &x.start_bound))
            || (frame.following.as_ref().is_some_and(|f| f.variable) && differs(&|x| &x.following_bound));
    }
    if variable {
        grouped = false;
    } else if frame.exclusion == Exclusion::NoOthers {
        let unbounded_following = frame.following.as_ref().is_some_and(|f| f.kind == BoundType::UnboundedFollowing);
        if frame.starting.kind == BoundType::UnboundedPreceding {
            if unbounded_following {
                // aggregateWholePartition
                let mut acc = Accumulator::default();
                for row in rows {
                    add_window_row(&mut acc, a, row)?;
                }
                let v = acc.value(a)?;
                for row in rows {
                    out.push((row.id, v.clone()));
                }
                return Ok(());
            }
            return fast(out, op, grouped);
        }
        if unbounded_following {
            // aggregateFastPartitionInReverse
            let mut acc = Accumulator::default();
            let mut first_included = size;
            let mut r: Option<Value> = None;
            let mut i = size as i64 - 1;
            while i >= 0 {
                let new_last = fc.start_index(i as usize, op)?;
                if new_last < first_included {
                    for j in (new_last..first_included).rev() {
                        add_window_row(&mut acc, a, &rows[j])?;
                    }
                    first_included = new_last;
                    r = Some(acc.value(a)?);
                } else if r.is_none() {
                    r = Some(acc.value(a)?);
                }
                let last_in_group = i as usize;
                loop {
                    out.push((rows[i as usize].id, r.clone().unwrap()));
                    i -= 1;
                    if !(i >= 0
                        && grouped
                        && fc.sort.compare(&rows[last_in_group], &rows[i as usize]) == Ordering::Equal)
                    {
                        break;
                    }
                }
            }
            return Ok(());
        }
    }
    // all other frames (slow)
    let mut i = 0;
    while i < size {
        let mut acc = Accumulator::default();
        for j in fc.indexes(i, op)? {
            add_window_row(&mut acc, a, &rows[j])?;
        }
        let r = acc.value(a)?;
        i = process_group(out, &r, i, grouped);
    }
    Ok(())
}

fn offset_fetch_value(v: &Value, param: &str) -> R<i64> {
    if v.is_null() {
        return Err(DbException::get_invalid_value(param, "null"));
    }
    ops::get_long(v)
}

/// `LocalResult.done()`: DISTINCT (rows ordered by their values), ORDER BY, OFFSET / FETCH.
fn finish_result(
    p: &PreparedSelect,
    mut rows: Vec<Vec<Value>>,
    offset: Option<i64>,
    fetch: Option<i64>,
) -> R<LocalResult> {
    if let Some(o) = offset.filter(|o| *o < 0) {
        return Err(DbException::get_invalid_value("result OFFSET", &o.to_string()));
    }
    if let Some(f) = fetch.filter(|f| *f < 0) {
        return Err(DbException::get_invalid_value("result FETCH", &f.to_string()));
    }
    // Query.getOffsetFetch: FETCH PERCENT over 100 fails, 0 PERCENT is 0 rows
    let mut fetch_percent = p.plan.fetch_percent;
    if fetch_percent {
        if let Some(f) = fetch {
            if f > 100 {
                return Err(DbException::get_invalid_value("result FETCH PERCENT", &f.to_string()));
            }
            if f == 0 {
                fetch_percent = false;
            }
        }
    }
    let row_cmp = |a: &Vec<Value>, b: &Vec<Value>| -> Ordering {
        for t in &p.sort {
            let c =
                crate::value::codec::compare_values(&a[t.column], &b[t.column], t.sort_type).unwrap_or(Ordering::Equal);
            if c != Ordering::Equal {
                return c;
            }
        }
        Ordering::Equal
    };
    if let Some(keys) = &p.plan.distinct_on {
        // LocalResult.addRowInternal with distinctIndexes: per key the row the sort order puts first
        let key = |r: &Vec<Value>| -> Vec<Value> { keys.iter().map(|&i| r[i].clone()).collect() };
        let mut distinct: Vec<(Vec<Value>, Vec<Value>)> = Vec::new();
        for r in rows {
            let k = key(&r);
            match distinct.binary_search_by(|x| compare_rows_values(&x.0, &k)) {
                Ok(i) => {
                    if !p.sort.is_empty() && row_cmp(&distinct[i].1, &r) == Ordering::Greater {
                        distinct[i].1 = r;
                    }
                }
                Err(i) => distinct.insert(i, (k, r)),
            }
        }
        rows = distinct.into_iter().map(|(_, r)| r).collect();
    }
    if p.distinct {
        let visible = p.visible;
        let cmp = |a: &Vec<Value>, b: &Vec<Value>| -> Ordering {
            for (x, y) in a[..visible].iter().zip(&b[..visible]) {
                let c = crate::value::codec::compare_values(x, y, 0).unwrap_or(Ordering::Equal);
                if c != Ordering::Equal {
                    return c;
                }
            }
            Ordering::Equal
        };
        let mut distinct: Vec<Vec<Value>> = Vec::new();
        for r in rows {
            if let Err(pos) = distinct.binary_search_by(|x| cmp(x, &r)) {
                distinct.insert(pos, r);
            }
        }
        rows = distinct;
    }
    if !p.sort.is_empty() {
        rows.sort_by(|a, b| {
            for t in &p.sort {
                let c = crate::value::codec::compare_values(&a[t.column], &b[t.column], t.sort_type)
                    .unwrap_or(Ordering::Equal);
                if c != Ordering::Equal {
                    return c;
                }
            }
            Ordering::Equal
        });
    }
    // LocalResult.applyOffsetAndLimit
    let start = offset.unwrap_or(0).max(0) as usize;
    let mut limit = fetch;
    if fetch_percent {
        if let Some(l) = limit {
            limit = Some(((l as i128 * rows.len() as i128 + 99) / 100) as i64);
        }
    }
    let mut end = match limit {
        Some(l) => start.saturating_add(l as usize).min(rows.len()),
        None => rows.len(),
    };
    if p.plan.with_ties && limit.is_some_and(|l| l > 0) && end > start {
        while end < rows.len() && row_cmp(&rows[end - 1], &rows[end]) == Ordering::Equal {
            end += 1;
        }
    }
    let rows: Vec<Vec<Value>> = rows
        .into_iter()
        .take(end)
        .skip(start)
        .map(|mut r| {
            r.truncate(p.visible);
            r
        })
        .collect();
    Ok(LocalResult { columns: p.columns[..p.visible].to_vec(), rows })
}

/// `Prepared.query(maxRows)` of a query or CALL.
pub fn query(db: &mut Database, s: &mut SessionState, c: &CommandContainer, params: &[Value]) -> R<LocalResult> {
    match &c.prepared {
        Some(PreparedStatement::Select(p)) => run_select(db, s, p, params),
        Some(PreparedStatement::Call(e, col)) => {
            let filters: Vec<Filter> = Vec::new();
            let mut ctx = new_ctx(db, s, &filters, params)?;
            // Call.query: setCurrentRowNumber(1)
            ctx.rownum = 1;
            let v = eval(&mut ctx, e)?;
            Ok(LocalResult { columns: vec![col.clone()], rows: vec![vec![v]] })
        }
        // Explain.query: one row, the plan
        Some(PreparedStatement::Explain(inner, analyze)) => {
            // Explain.query: EXPLAIN ANALYZE runs the query first, the plan then shows what it scanned
            if let (true, PreparedStatement::Select(p)) = (*analyze, &**inner) {
                run_select(db, s, p, params)?;
            }
            let plan = super::plan::Sql::new(db).statement(inner, ops::sql_flags::ADD_PLAN_INFORMATION);
            Ok(LocalResult {
                columns: vec![ResultColumn::new("PLAN", TypeInfo::VARCHAR)],
                rows: vec![vec![Value::Varchar(plan)]],
            })
        }
        _ => Err(DbException::get(message::METHOD_ONLY_ALLOWED_FOR_QUERY, &[])),
    }
}

/// The value of a constant expression (literals, negated literals).
pub fn constant_value(e: &Expression) -> R<Value> {
    match e {
        Expression::Value(v) | Expression::TypedValue(v, _) => Ok(v.clone()),
        Expression::Negate(x) => match constant_value(x)? {
            Value::Integer(i) => Ok(Value::Integer(-i)),
            Value::Bigint(i) => Ok(Value::Bigint(-i)),
            _ => Err(DbException::unsupported("non-constant expressions here")),
        },
        _ => Err(DbException::unsupported("non-constant expressions here")),
    }
}

/// `Query.checkOrderOther`: an ORDER BY expression of a DISTINCT query that is built only from selected expressions.
fn check_order_other(e: &Expression, select_sql: &[String]) -> bool {
    if matches!(e, Expression::Value(_) | Expression::TypedValue(..)) {
        return true;
    }
    let sql = crate::expression::sql::unenclosed(e);
    if select_sql.contains(&sql) {
        return true;
    }
    let subs = e.sub_expressions();
    !subs.is_empty() && subs.into_iter().all(|x| check_order_other(x, select_sql))
}

/// `Parser.parseTableName(name)` for a name that may carry a schema: its parts, unquoted identifiers converted to
/// the case of the database, quoted ones as written (`""` is a quote).
fn split_table_name(text: &str, settings: &crate::engine::db_settings::DbSettings) -> (Option<String>, String) {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = text.trim().chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = true;
                while let Some(q) = chars.next() {
                    if q == '"' {
                        if chars.peek() == Some(&'"') {
                            chars.next();
                            cur.push('"');
                            continue;
                        }
                        break;
                    }
                    cur.push(q);
                }
            }
            '.' => {
                parts.push(std::mem::take(&mut cur));
                quoted = false;
            }
            c => {
                cur.push(if quoted {
                    c
                } else if settings.database_to_lower {
                    c.to_lowercase().next().unwrap_or(c)
                } else if settings.database_to_upper {
                    c.to_uppercase().next().unwrap_or(c)
                } else {
                    c
                });
            }
        }
    }
    parts.push(cur);
    let name = parts.pop().unwrap_or_default();
    (parts.pop(), name)
}
