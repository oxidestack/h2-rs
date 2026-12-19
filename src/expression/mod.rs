//! `org.h2.expression`: expression trees as the parser builds them (names unresolved). Each variant names the
//! H2 class it stands for.

pub mod analysis;
pub mod builtin;
pub mod date_time_fn;
pub mod date_time_format;
pub mod interval_op;
pub mod mysql_functions;
pub mod sql;
pub mod to_char;

use crate::command::ast::{Query, TypeDef};
use crate::value::Value;
use crate::value::type_info::TypeInfo;

/// `BinaryOperation.OpType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Plus,
    Minus,
    Multiply,
    Divide,
}

/// `Comparison` compare types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareType {
    Equal,
    NotEqual,
    Smaller,
    SmallerEqual,
    Bigger,
    BiggerEqual,
    EqualNullSafe,
    NotEqualNullSafe,
    SpatialIntersects,
}

/// `CompareLike.LikeType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LikeType {
    Like,
    Ilike,
    Regexp,
}

/// `Aggregate.AggregateType` (the ones the parser reads into a plain aggregate).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggregateType {
    CountAll,
    Count,
    Sum,
    Min,
    Max,
    Avg,
    Any,
    Every,
    BitAnd,
    BitOr,
    BitXor,
    StddevPop,
    StddevSamp,
    VarPop,
    VarSamp,
    ArrayAgg,
    BitNand,
    BitNor,
    BitXnor,
    AnyValue,
    Histogram,
    /// `ENVELOPE`: the union of the geometries' bounding boxes.
    Envelope,
    Listagg,
    CovarPop,
    CovarSamp,
    Corr,
    RegrSlope,
    RegrIntercept,
    RegrCount,
    RegrR2,
    RegrAvgx,
    RegrAvgy,
    RegrSxx,
    RegrSyy,
    RegrSxy,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
    PercentileCont,
    PercentileDisc,
    Median,
    Mode,
    JsonArrayagg {
        absent_on_null: bool,
    },
    JsonObjectagg {
        absent_on_null: bool,
        unique: bool,
    },
    /// `JavaAggregate`: a call of a user-defined aggregate (`CREATE AGGREGATE`).
    Java(JavaAggRef),
}

/// A `JavaAggregate` as an expression holds it (interned: an expression node is `Copy`): the aggregate's schema and
/// name ([`crate::schema::function_alias::intern_name`]); once resolved, its class
/// ([`crate::schema::user_aggregate::intern_class`]) and the value type `getInternalType` named (`None` before).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct JavaAggRef {
    pub name: u32,
    pub resolved: Option<(u32, i32)>,
}

impl AggregateType {
    /// `Aggregate.getAggregateType(name)` for the plain aggregates.
    pub fn by_name(name: &str) -> Option<AggregateType> {
        Some(match name {
            "COUNT" => AggregateType::Count,
            "SUM" => AggregateType::Sum,
            "MIN" => AggregateType::Min,
            "MAX" => AggregateType::Max,
            "AVG" => AggregateType::Avg,
            "EVERY" | "BOOL_AND" => AggregateType::Every,
            "ANY" | "SOME" | "BOOL_OR" => AggregateType::Any,
            "BIT_AND_AGG" | "BIT_AND" => AggregateType::BitAnd,
            "BIT_OR_AGG" | "BIT_OR" => AggregateType::BitOr,
            "BIT_XOR_AGG" => AggregateType::BitXor,
            "STDDEV_POP" | "STDDEVP" => AggregateType::StddevPop,
            "STDDEV_SAMP" | "STDDEV" => AggregateType::StddevSamp,
            "VAR_POP" | "VARP" => AggregateType::VarPop,
            "VAR_SAMP" | "VAR" | "VARIANCE" => AggregateType::VarSamp,
            "ARRAY_AGG" => AggregateType::ArrayAgg,
            "BIT_NAND_AGG" => AggregateType::BitNand,
            "BIT_NOR_AGG" => AggregateType::BitNor,
            "BIT_XNOR_AGG" => AggregateType::BitXnor,
            "ANY_VALUE" => AggregateType::AnyValue,
            "HISTOGRAM" => AggregateType::Histogram,
            "ENVELOPE" => AggregateType::Envelope,
            "LISTAGG" | "GROUP_CONCAT" | "STRING_AGG" => AggregateType::Listagg,
            "COVAR_POP" => AggregateType::CovarPop,
            "COVAR_SAMP" => AggregateType::CovarSamp,
            "CORR" => AggregateType::Corr,
            "REGR_SLOPE" => AggregateType::RegrSlope,
            "REGR_INTERCEPT" => AggregateType::RegrIntercept,
            "REGR_COUNT" => AggregateType::RegrCount,
            "REGR_R2" => AggregateType::RegrR2,
            "REGR_AVGX" => AggregateType::RegrAvgx,
            "REGR_AVGY" => AggregateType::RegrAvgy,
            "REGR_SXX" => AggregateType::RegrSxx,
            "REGR_SYY" => AggregateType::RegrSyy,
            "REGR_SXY" => AggregateType::RegrSxy,
            "PERCENTILE_CONT" => AggregateType::PercentileCont,
            "PERCENTILE_DISC" => AggregateType::PercentileDisc,
            "MEDIAN" => AggregateType::Median,
            "MODE" | "STATS_MODE" => AggregateType::Mode,
            "JSON_ARRAYAGG" => AggregateType::JsonArrayagg { absent_on_null: true },
            "JSON_OBJECTAGG" => AggregateType::JsonObjectagg { absent_on_null: false, unique: false },
            _ => return None,
        })
    }

    /// The SQL name `Aggregate.getSQL` writes.
    pub fn sql_name(self) -> &'static str {
        match self {
            AggregateType::CountAll | AggregateType::Count => "COUNT",
            AggregateType::Sum => "SUM",
            AggregateType::Min => "MIN",
            AggregateType::Max => "MAX",
            AggregateType::Avg => "AVG",
            AggregateType::Any => "ANY",
            AggregateType::Every => "EVERY",
            AggregateType::BitAnd => "BIT_AND_AGG",
            AggregateType::BitOr => "BIT_OR_AGG",
            AggregateType::BitXor => "BIT_XOR_AGG",
            AggregateType::StddevPop => "STDDEV_POP",
            AggregateType::StddevSamp => "STDDEV_SAMP",
            AggregateType::VarPop => "VAR_POP",
            AggregateType::VarSamp => "VAR_SAMP",
            AggregateType::ArrayAgg => "ARRAY_AGG",
            AggregateType::BitNand => "BIT_NAND_AGG",
            AggregateType::BitNor => "BIT_NOR_AGG",
            AggregateType::BitXnor => "BIT_XNOR_AGG",
            AggregateType::AnyValue => "ANY_VALUE",
            AggregateType::Histogram => "HISTOGRAM",
            AggregateType::Envelope => "ENVELOPE",
            AggregateType::Listagg => "LISTAGG",
            AggregateType::CovarPop => "COVAR_POP",
            AggregateType::CovarSamp => "COVAR_SAMP",
            AggregateType::Corr => "CORR",
            AggregateType::RegrSlope => "REGR_SLOPE",
            AggregateType::RegrIntercept => "REGR_INTERCEPT",
            AggregateType::RegrCount => "REGR_COUNT",
            AggregateType::RegrR2 => "REGR_R2",
            AggregateType::RegrAvgx => "REGR_AVGX",
            AggregateType::RegrAvgy => "REGR_AVGY",
            AggregateType::RegrSxx => "REGR_SXX",
            AggregateType::RegrSyy => "REGR_SYY",
            AggregateType::RegrSxy => "REGR_SXY",
            AggregateType::Rank => "RANK",
            AggregateType::DenseRank => "DENSE_RANK",
            AggregateType::PercentRank => "PERCENT_RANK",
            AggregateType::CumeDist => "CUME_DIST",
            AggregateType::PercentileCont => "PERCENTILE_CONT",
            AggregateType::PercentileDisc => "PERCENTILE_DISC",
            AggregateType::Median => "MEDIAN",
            AggregateType::Mode => "MODE",
            AggregateType::JsonArrayagg { .. } => "JSON_ARRAYAGG",
            AggregateType::JsonObjectagg { .. } => "JSON_OBJECTAGG",
            // written by `sql::aggregate_sql` from the aggregate's name
            AggregateType::Java(_) => "",
        }
    }

    /// The aggregates whose ORDER BY is written `WITHIN GROUP (ORDER BY ...)`.
    pub fn within_group(self) -> bool {
        !matches!(self, AggregateType::ArrayAgg)
    }
}

/// `ListaggArguments`: the separator and the ON OVERFLOW clause.
#[derive(Clone, Debug, PartialEq)]
pub struct ListaggArgs<E> {
    pub separator: Option<E>,
    pub truncate: bool,
    pub filter: Option<E>,
    pub without_count: bool,
}

/// `CurrentDateTimeValueFunction` functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateTimeFunction {
    CurrentDate,
    CurrentTime,
    LocalTime,
    CurrentTimestamp,
    LocalTimestamp,
    /// `CompatibilityDateTimeValueFunction.SYSDATE` (HSQLDB, Legacy and Oracle modes).
    SysDate,
    /// `CompatibilityDateTimeValueFunction.SYSTIMESTAMP` (Legacy and Oracle modes).
    SysTimestamp,
}

/// `CurrentGeneralValueSpecification` specifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeneralValue {
    CurrentCatalog,
    CurrentPath,
    CurrentRole,
    CurrentSchema,
    CurrentUser,
    SessionUser,
    SystemUser,
}

/// The built-in functions the corpus needs (`org.h2.expression.function`), by H2 class and kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FunctionKind {
    /// `StringFunction1.LOWER`
    Lower,
    /// `StringFunction1.UPPER`
    Upper,
    /// `ConcatFunction.CONCAT`
    Concat,
    /// `ConcatFunction.CONCAT_WS`
    ConcatWs,
    /// `StringFunction.REPLACE`
    Replace,
    /// `CoalesceFunction.COALESCE`
    Coalesce,
    /// `NullIfFunction`
    NullIf,
    /// `LengthFunction.CHAR_LENGTH`
    CharLength,
    /// `RandomFunction.RANDOM_UUID`
    RandomUuid,
    /// `StringFunction2.LEFT`
    Left,
    /// `StringFunction2.RIGHT`
    Right,
    /// `SubstringFunction`
    Substring,
    /// `MathFunction.ABS`
    Abs,
    /// `MathFunction.MOD`
    Mod,
    /// `DateTimeFunction` with its field.
    DateTime(date_time_fn::DtFunction, i32),
    /// `DayMonthNameFunction.DAYNAME` / `MONTHNAME`.
    DayMonthName { month: bool },
    /// `CardinalityExpression` (`CARDINALITY`, `ARRAY_LENGTH`).
    Cardinality,
    /// `CardinalityExpression` with `max`: the argument's declared cardinality (set when it is resolved; -1 for
    /// an argument that is no array).
    ArrayMaxCardinality(i64),
    /// `ArrayFunction.TRIM_ARRAY`.
    TrimArray,
    /// `ArrayFunction.ARRAY_CONTAINS`.
    ArrayContains,
    /// `ArrayFunction.ARRAY_SLICE`.
    ArraySlice,
    /// `MathFunction` ROUND (`mode` 0), TRUNC (1), FLOOR (2), CEIL (3), with the result type `optimizeRound`
    /// chose (value type, precision, scale; `value_type` -1 until resolved).
    Round { mode: u8, value_type: i32, precision: i64, scale: i32 },
    /// A value function of [`builtin`].
    Builtin(builtin::Builtin),
}

impl FunctionKind {
    /// `isEverything(DETERMINISTIC)`.
    pub fn is_deterministic(self) -> bool {
        match self {
            FunctionKind::RandomUuid => false,
            FunctionKind::Builtin(b) => b.is_deterministic(),
            _ => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExpressionColumn {
    pub schema: Option<String>,
    pub table: Option<String>,
    /// `None` for `_ROWID_`.
    pub column: Option<String>,
    pub quoted: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expression {
    /// `ValueExpression`.
    Value(Value),
    /// `ValueExpression.DEFAULT` (a `DEFAULT` keyword in VALUES / SET).
    Default,
    /// `TypedValueExpression` (`UNKNOWN`).
    TypedValue(Value, TypeInfo),
    /// `OnDuplicateKeyValues`: `VALUES(column)` of an `ON DUPLICATE KEY UPDATE` clause (MySQL-style modes).
    OnDuplicateValues(String),
    /// `Parameter`: 0-based index.
    Parameter(usize),
    Column(ExpressionColumn),
    /// `Wildcard`: `*`, `t.*`, `s.t.*`.
    Wildcard {
        schema: Option<String>,
        table: Option<String>,
        /// `EXCEPT (columns)`.
        except: Option<Vec<ExpressionColumn>>,
    },
    /// `Alias`.
    Alias {
        expr: Box<Expression>,
        alias: String,
        alias_column_name: bool,
    },
    /// `UnaryOperation` (negation).
    Negate(Box<Expression>),
    BinaryOperation {
        op: BinaryOp,
        left: Box<Expression>,
        right: Box<Expression>,
    },
    /// `ArrayElementReference`: `array[index]`.
    ArrayElement(Box<Expression>, Box<Expression>),
    /// `FieldReference`: `(row).field` or `json."key"`.
    Field(Box<Expression>, String),
    /// `ArrayConstructorByQuery`: `ARRAY(query)`.
    ArrayQuery(Box<Query>),
    /// `DomainValueExpression`: `VALUE` in a domain constraint.
    DomainValue,
    /// `Rownum`: `ROWNUM` / `ROWNUM()`.
    Rownum,
    /// A parenthesized subtraction followed by an interval qualifier (`BinaryOperation.setForcedType`).
    ForcedMinus {
        left: Box<Expression>,
        right: Box<Expression>,
        forced: crate::value::type_info::TypeInfo,
    },
    /// `ConcatenationOperation`.
    Concatenation(Vec<Expression>),
    Comparison {
        compare_type: CompareType,
        left: Box<Expression>,
        right: Box<Expression>,
        when_operand: bool,
    },
    /// `ConditionAndOr` / `ConditionAndOrN`: `and` = true for AND.
    AndOr {
        and: bool,
        operands: Vec<Expression>,
    },
    /// `ConditionNot`.
    Not(Box<Expression>),
    /// `NullPredicate`.
    IsNull {
        expr: Box<Expression>,
        not: bool,
        when_operand: bool,
    },
    /// `BooleanTest`.
    BooleanTest {
        expr: Box<Expression>,
        not: bool,
        when_operand: bool,
        value: Option<bool>,
    },
    /// `CompareLike`.
    Like {
        left: Box<Expression>,
        right: Box<Expression>,
        escape: Option<Box<Expression>>,
        not: bool,
        when_operand: bool,
        like_type: LikeType,
    },
    /// `BetweenPredicate`.
    Between {
        expr: Box<Expression>,
        not: bool,
        when_operand: bool,
        symmetric: bool,
        low: Box<Expression>,
        high: Box<Expression>,
    },
    /// `ConditionIn`.
    In {
        left: Box<Expression>,
        not: bool,
        when_operand: bool,
        values: Vec<Expression>,
    },
    /// `ConditionInQuery`.
    InQuery {
        left: Box<Expression>,
        not: bool,
        when_operand: bool,
        query: Box<Query>,
        all: bool,
        compare_type: CompareType,
    },
    /// `TypePredicate`: `IS [NOT] OF (types)`.
    TypePredicate {
        expr: Box<Expression>,
        not: bool,
        when_operand: bool,
        types: Vec<TypeInfo>,
    },
    /// `ConditionInArray`: a quantified comparison with an array (`= ANY(array)`, `> ALL(array)`).
    InArray {
        left: Box<Expression>,
        when_operand: bool,
        right: Box<Expression>,
        all: bool,
        compare_type: CompareType,
    },
    /// `ExistsPredicate`.
    Exists(Box<Query>),
    /// `UniquePredicate`.
    Unique(Box<Query>, crate::command::ast::NullsDistinct),
    /// `Subquery`.
    Subquery(Box<Query>),
    /// `Aggregate`.
    Aggregate {
        aggregate_type: AggregateType,
        args: Vec<Expression>,
        distinct: bool,
        filter: Option<Box<Expression>>,
        /// `orderByList` (ARRAY_AGG): the expressions and their sort types.
        order_by: Vec<(Expression, i32)>,
        /// The OVER clause of a window aggregate.
        over: Option<Box<analysis::WindowSpec<Expression>>>,
        /// LISTAGG's separator and overflow behaviour.
        listagg: Option<Box<ListaggArgs<Expression>>>,
    },
    /// `WindowFunction`.
    WindowFunction {
        kind: analysis::WindowFunctionType,
        args: Vec<Expression>,
        from_last: bool,
        ignore_nulls: bool,
        over: Box<analysis::WindowSpec<Expression>>,
    },
    /// A built-in function.
    Function {
        kind: FunctionKind,
        args: Vec<Expression>,
    },
    /// `CurrentDateTimeValueFunction`.
    CurrentDateTime {
        function: DateTimeFunction,
        scale: i32,
    },
    /// `CurrentGeneralValueSpecification`.
    CurrentGeneral(GeneralValue),
    /// `CastSpecification`.
    Cast {
        expr: Box<Expression>,
        to: Box<TypeDef>,
    },
    /// `CastSpecification` with a datetime template (`FORMAT`).
    CastFormat {
        expr: Box<Expression>,
        to: Box<TypeDef>,
        format: Box<Expression>,
    },
    /// `SearchedCase`: when/then pairs and an else.
    SearchedCase {
        whens: Vec<(Expression, Expression)>,
        else_result: Option<Box<Expression>>,
    },
    /// `SimpleCase`.
    SimpleCase {
        operand: Box<Expression>,
        whens: Vec<(Vec<Expression>, Expression)>,
        else_result: Option<Box<Expression>>,
    },
    /// `ExpressionList`: a row value or an array constructor.
    List {
        items: Vec<Expression>,
        array: bool,
    },
    /// `Variable`: a user variable, `@name`.
    Variable(String),
    /// `SetFunction`: `SET(@name, value)` and `@name := value`.
    SetFunction(Box<Expression>, Box<Expression>),
    /// `SequenceValue`: NEXT VALUE FOR / CURRENT VALUE FOR.
    SequenceValue {
        schema: Option<String>,
        name: String,
        current: bool,
    },
}

impl Expression {
    pub fn boxed(self) -> Box<Expression> {
        Box::new(self)
    }

    /// `ValueExpression.TRUE` / `FALSE`.
    pub fn boolean(b: bool) -> Expression {
        Expression::Value(Value::Boolean(b))
    }
}

impl Expression {
    /// Calls `f` on this node and every node below it, outside subqueries (and outside window specifications).
    pub fn walk_mut(&mut self, f: &mut dyn FnMut(&mut Expression)) {
        f(self);
        use Expression as E;
        match self {
            E::Column(_) => {}
            E::Alias { expr: x, .. }
            | E::Negate(x)
            | E::Not(x)
            | E::IsNull { expr: x, .. }
            | E::BooleanTest { expr: x, .. }
            | E::TypePredicate { expr: x, .. }
            | E::Cast { expr: x, .. }
            | E::InQuery { left: x, .. } => x.walk_mut(f),
            E::BinaryOperation { left, right, .. }
            | E::ForcedMinus { left, right, .. }
            | E::Comparison { left, right, .. }
            | E::InArray { left, right, .. } => {
                left.walk_mut(f);
                right.walk_mut(f);
            }
            E::ArrayElement(a, b) | E::CastFormat { expr: a, format: b, .. } => {
                a.walk_mut(f);
                b.walk_mut(f);
            }
            E::Field(a, _) => a.walk_mut(f),
            E::Like { left, right, escape, .. } => {
                left.walk_mut(f);
                right.walk_mut(f);
                if let Some(e) = escape {
                    e.walk_mut(f);
                }
            }
            E::Between { expr, low, high, .. } => {
                expr.walk_mut(f);
                low.walk_mut(f);
                high.walk_mut(f);
            }
            E::In { left, values, .. } => {
                left.walk_mut(f);
                values.iter_mut().for_each(|x| x.walk_mut(f));
            }
            E::Concatenation(l) | E::AndOr { operands: l, .. } | E::List { items: l, .. } => {
                l.iter_mut().for_each(|x| x.walk_mut(f))
            }
            E::Function { args, .. } | E::WindowFunction { args, .. } => args.iter_mut().for_each(|x| x.walk_mut(f)),
            E::Aggregate { args, filter, order_by, .. } => {
                args.iter_mut().for_each(|x| x.walk_mut(f));
                if let Some(x) = filter {
                    x.walk_mut(f);
                }
                order_by.iter_mut().for_each(|(x, _)| x.walk_mut(f));
            }
            E::SearchedCase { whens, else_result } => {
                for (a, b) in whens {
                    a.walk_mut(f);
                    b.walk_mut(f);
                }
                if let Some(x) = else_result {
                    x.walk_mut(f);
                }
            }
            E::SimpleCase { operand, whens, else_result } => {
                operand.walk_mut(f);
                for (a, b) in whens {
                    a.iter_mut().for_each(|x| x.walk_mut(f));
                    b.walk_mut(f);
                }
                if let Some(x) = else_result {
                    x.walk_mut(f);
                }
            }
            _ => {}
        }
    }

    /// `getSubexpressionCount()` / `getSubexpression(i)`: the operands of this node, outside subqueries.
    pub fn sub_expressions(&self) -> Vec<&Expression> {
        use Expression as E;
        match self {
            E::Alias { expr: x, .. }
            | E::Negate(x)
            | E::Not(x)
            | E::IsNull { expr: x, .. }
            | E::BooleanTest { expr: x, .. }
            | E::TypePredicate { expr: x, .. }
            | E::Cast { expr: x, .. }
            | E::InQuery { left: x, .. } => vec![x],
            E::BinaryOperation { left, right, .. }
            | E::ForcedMinus { left, right, .. }
            | E::Comparison { left, right, .. }
            | E::InArray { left, right, .. } => vec![left, right],
            E::ArrayElement(a, b) | E::CastFormat { expr: a, format: b, .. } => vec![a, b],
            E::Field(a, _) => vec![a],
            E::Like { left, right, escape, .. } => {
                let mut v: Vec<&Expression> = vec![left, right];
                v.extend(escape.as_deref());
                v
            }
            E::Between { expr, low, high, .. } => vec![expr, low, high],
            E::In { left, values, .. } => std::iter::once(&**left).chain(values.iter()).collect(),
            E::Concatenation(l) | E::AndOr { operands: l, .. } | E::List { items: l, .. } => l.iter().collect(),
            E::Function { args, .. } | E::WindowFunction { args, .. } => args.iter().collect(),
            E::Aggregate { args, filter, order_by, .. } => {
                let mut v: Vec<&Expression> = args.iter().collect();
                v.extend(filter.as_deref());
                v.extend(order_by.iter().map(|(x, _)| x));
                v
            }
            E::SearchedCase { whens, else_result } => {
                let mut v: Vec<&Expression> = whens.iter().flat_map(|(a, b)| [a, b]).collect();
                v.extend(else_result.as_deref());
                v
            }
            E::SimpleCase { operand, whens, else_result } => {
                let mut v: Vec<&Expression> = vec![operand];
                for (a, b) in whens {
                    v.extend(a.iter());
                    v.push(b);
                }
                v.extend(else_result.as_deref());
                v
            }
            _ => Vec::new(),
        }
    }

    /// Calls `f` on every column reference outside subqueries.
    pub fn for_each_column_mut(&mut self, f: &mut dyn FnMut(&mut ExpressionColumn)) {
        self.walk_mut(&mut |e| {
            if let Expression::Column(c) = e {
                f(c);
            }
        });
    }

    /// `Parser.readSequence` binds a sequence: an unqualified one is the given schema's.
    pub fn qualify_sequences(&mut self, schema: &str) {
        self.walk_mut(&mut |e| {
            if let Expression::SequenceValue { schema: s @ None, .. } = e {
                *s = Some(schema.to_string());
            }
        });
    }
}
