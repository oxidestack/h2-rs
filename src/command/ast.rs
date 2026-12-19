//! Parsed statements: what `org.h2.command.Parser` builds before `Prepared.prepare()`, with table and column
//! names still unresolved. Each type names the H2 command class it stands for.

use crate::expression::Expression;
use crate::value::type_info::TypeInfo;

/// `NullsDistinct`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NullsDistinct {
    Distinct,
    AllDistinct,
    NotDistinct,
}

/// `ConstraintActionType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConstraintAction {
    Restrict,
    Cascade,
    SetDefault,
    SetNull,
}

/// `SortOrder` flags.
pub mod sort_order {
    pub const ASCENDING: i32 = 0;
    pub const DESCENDING: i32 = 1;
    pub const NULLS_FIRST: i32 = 2;
    pub const NULLS_LAST: i32 = 4;
}

/// `IndexColumn` as parsed: a column name and its sort type.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexColumnDef {
    pub name: String,
    pub sort_type: i32,
}

/// A data type as `parseColumnWithType` reads it: a type, or a domain.
#[derive(Clone, Debug, PartialEq)]
pub struct TypeDef {
    pub type_info: TypeInfo,
    pub domain: Option<(Option<String>, String)>,
}

/// `SequenceOptions` as parsed (expressions unevaluated).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SequenceOptionsDef {
    pub start: Option<Expression>,
    pub restart: Option<Expression>,
    pub increment: Option<Expression>,
    pub min_value: Option<Expression>,
    pub max_value: Option<Expression>,
    /// 0 cycle, 1 no cycle, 2 exhausted.
    pub cycle: Option<i32>,
    pub cache: Option<Expression>,
    pub data_type: Option<TypeInfo>,
    /// `CreateSequence.belongsToTable` (`BELONGS_TO_TABLE`).
    pub belongs_to_table: bool,
}

/// A column definition (`Parser.parseColumnForTable`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnDef {
    pub name: String,
    pub type_def: TypeDef,
    pub visible: Option<bool>,
    /// The NULL / NOT NULL constraint read, if any (`NO_NULL_CONSTRAINT_FOUND` is `None`).
    pub nullable: Option<bool>,
    pub default_expression: Option<Expression>,
    pub on_update_expression: Option<Expression>,
    pub generated_expression: Option<Expression>,
    /// `GENERATED ... AS IDENTITY` options and whether it is ALWAYS.
    pub identity: Option<(SequenceOptionsDef, bool)>,
    /// `Column.isPrimaryKey()` from compatibility syntax (`IDENTITY` data type).
    pub primary_key: bool,
    pub default_on_null: bool,
    pub sequence: Option<(Option<String>, String)>,
    pub selectivity: Option<i32>,
    pub comment: Option<String>,
}

impl ColumnDef {
    pub fn new(name: &str, type_def: TypeDef) -> Self {
        ColumnDef {
            name: name.to_string(),
            type_def,
            visible: None,
            nullable: None,
            default_expression: None,
            on_update_expression: None,
            generated_expression: None,
            identity: None,
            primary_key: false,
            default_on_null: false,
            sequence: None,
            selectivity: None,
            comment: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConstraintKind {
    PrimaryKey {
        hash: bool,
    },
    Unique {
        nulls_distinct: NullsDistinct,
    },
    Referential {
        ref_schema: Option<String>,
        /// `None`: the constrained table itself (`REFERENCES (cols)`).
        ref_table: Option<String>,
        ref_columns: Option<Vec<IndexColumnDef>>,
        ref_index: Option<String>,
        delete_action: ConstraintAction,
        update_action: ConstraintAction,
    },
    Check(Expression),
}

/// `AlterTableAddConstraint`.
#[derive(Clone, Debug, PartialEq)]
pub struct AddConstraint {
    pub schema: Option<String>,
    pub table_name: String,
    pub if_table_exists: bool,
    pub if_not_exists: bool,
    pub constraint_name: Option<String>,
    pub comment: Option<String>,
    pub kind: ConstraintKind,
    /// `None` for `UNIQUE (VALUE)`.
    pub columns: Option<Vec<IndexColumnDef>>,
    pub index: Option<String>,
    pub check_existing: bool,
}

/// `CreateTable`.
#[derive(Clone, Debug, PartialEq)]
pub struct CreateTable {
    pub schema: Option<String>,
    pub table_name: String,
    pub if_not_exists: bool,
    pub temporary: bool,
    pub global_temporary: bool,
    /// `ON COMMIT DROP` / `ON COMMIT DELETE ROWS` of a temporary table.
    pub on_commit_drop: bool,
    pub on_commit_truncate: bool,
    /// `TRANSACTIONAL` (temporary tables): the statement neither commits before nor after itself.
    pub transactional: bool,
    /// `CACHED` (or the default table type) as opposed to `MEMORY`.
    pub persist_indexes: bool,
    pub persist_data: bool,
    pub comment: Option<String>,
    pub columns: Vec<ColumnDef>,
    pub constraints: Vec<AddConstraint>,
    /// `KEY name (cols)` / `INDEX name (cols)` of the MySQL modes (`CreateIndex` in `constraintCommands`).
    /// Each with the number of constraints defined before it, so that they are created in source order.
    pub indexes: Vec<(usize, CreateIndex)>,
    pub table_engine: Option<String>,
    pub query: Option<Box<Query>>,
    pub with_no_data: bool,
}

/// `CreateIndex`.
#[derive(Clone, Debug, PartialEq)]
pub struct CreateIndex {
    pub schema: Option<String>,
    pub index_name: Option<String>,
    pub table_name: String,
    pub if_not_exists: bool,
    /// `ALTER TABLE IF EXISTS t ADD KEY ...`: a missing table is no error.
    pub if_table_exists: bool,
    pub primary_key: bool,
    pub unique: Option<NullsDistinct>,
    pub unique_column_count: usize,
    pub hash: bool,
    pub spatial: bool,
    pub columns: Vec<IndexColumnDef>,
    pub comment: Option<String>,
}

/// `AlterTableAlterColumn` command types.
#[derive(Clone, Debug, PartialEq)]
pub enum AlterColumnKind {
    /// `parseAlterTableAlterColumnIdentity`: `AlterSequence` of the column's identity sequence.
    Identity {
        column: String,
        if_exists: bool,
        always: Option<bool>,
        options: SequenceOptionsDef,
    },
    /// MySQL `ALTER TABLE t AUTO_INCREMENT [=] n`: restarts the identity column of the primary key.
    AutoIncrement {
        restart: Expression,
    },
    /// `ALTER_TABLE_ADD_COLUMN`.
    AddColumn {
        columns: Vec<ColumnDef>,
        constraints: Vec<AddConstraint>,
        /// `KEY` / `INDEX` definitions (MySQL modes), each with the number of constraints before it.
        indexes: Vec<(usize, CreateIndex)>,
        if_not_exists: bool,
        before: Option<String>,
        after: Option<String>,
        first: bool,
    },
    /// `ALTER_TABLE_ALTER_COLUMN_CHANGE_TYPE` from `ALTER COLUMN c <column definition>`: when the definition
    /// has no NULL constraint, nullability follows the old column if `preserve_not_null`.
    ChangeType {
        column: String,
        if_exists: bool,
        new_column: ColumnDef,
        preserve_not_null: bool,
    },
    /// `ALTER_TABLE_ALTER_COLUMN_CHANGE_TYPE` from `SET DATA TYPE` / `TYPE`: the old column's attributes stay.
    SetDataType {
        column: String,
        if_exists: bool,
        type_def: TypeDef,
    },
    NotNull {
        column: String,
        if_exists: bool,
    },
    DropNotNull {
        column: String,
        if_exists: bool,
    },
    Default {
        column: String,
        if_exists: bool,
        expression: Option<Expression>,
    },
    OnUpdate {
        column: String,
        if_exists: bool,
        expression: Option<Expression>,
    },
    DefaultOnNull {
        column: String,
        if_exists: bool,
        value: bool,
    },
    Visibility {
        column: String,
        if_exists: bool,
        visible: bool,
    },
    Selectivity {
        column: String,
        if_exists: bool,
        expression: Expression,
    },
    DropExpression {
        column: String,
        if_exists: bool,
    },
    DropIdentity {
        column: String,
        if_exists: bool,
    },
    /// `ALTER_TABLE_DROP_COLUMN`.
    DropColumns {
        columns: Vec<String>,
        if_exists: bool,
    },
}

/// `AlterTableAlterColumn`.
#[derive(Clone, Debug, PartialEq)]
pub struct AlterColumn {
    pub schema: Option<String>,
    pub table_name: String,
    pub if_table_exists: bool,
    pub kind: AlterColumnKind,
    pub using: Option<Expression>,
}

/// `TransactionCommand` types.
#[derive(Clone, Debug, PartialEq)]
pub enum TransactionKind {
    Begin,
    Commit,
    Rollback,
    Savepoint(String),
    RollbackToSavepoint(String),
    SetAutocommit(bool),
    Checkpoint,
    /// `SHUTDOWN [IMMEDIATELY | COMPACT | DEFRAG | SCRIPT]`.
    Shutdown(ShutdownMode),
    CommitTransaction(String),
    RollbackTransaction(String),
    PrepareCommit(String),
}

/// The variant of a `SHUTDOWN` statement (`CommandInterface.SHUTDOWN*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownMode {
    /// `SHUTDOWN` (and `SHUTDOWN SCRIPT`): commit, close the database.
    Normal,
    /// `SHUTDOWN IMMEDIATELY`: close the store without writing it.
    Immediately,
    /// `SHUTDOWN COMPACT`: close with the store compacted fully.
    Compact,
    /// `SHUTDOWN DEFRAG`: as `COMPACT`.
    Defrag,
}

/// The value of a `SET` command.
#[derive(Clone, Debug, PartialEq)]
pub enum SetValue {
    Expression(Expression),
    /// `SET @name = expression`.
    Variable(String, Expression),
    String(String),
    Strings(Vec<String>),
    Int(i32),
    /// `SET COLLATION name [STRENGTH s]`: the name, and the `Collator` strength (`PRIMARY` 0 .. `IDENTICAL` 3).
    Collation(String, i32),
    /// No value (`SET TIME ZONE LOCAL`).
    Default,
}

/// `CreateUser` / `AlterUser` credentials: a password, or a salt and hash.
#[derive(Clone, Debug, PartialEq)]
pub enum UserCredentials {
    Password(Expression),
    SaltHash(Expression, Expression),
}

/// `AlterUser` types.
#[derive(Clone, Debug, PartialEq)]
pub enum AlterUserAction {
    SetPassword(UserCredentials),
    Rename(String),
    Admin(bool),
}

/// `GrantRevoke`: roles, or a right mask on the database (ALTER ANY SCHEMA), a schema or tables.
#[derive(Clone, Debug, PartialEq)]
pub struct GrantRevoke {
    pub grant: bool,
    pub roles: Vec<String>,
    pub mask: i32,
    pub alter_any_schema: bool,
    pub schema: Option<String>,
    pub tables: Vec<TableName>,
    pub grantee: String,
}

/// A table named in DML (`readSimpleTableFilter`).
#[derive(Clone, Debug, PartialEq)]
pub struct TableName {
    pub schema: Option<String>,
    pub name: String,
}

/// A column named in DML: `[[schema.]alias.]column`, or `_ROWID_` (`column == None`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnName {
    pub schema: Option<String>,
    pub table_alias: Option<String>,
    pub column: Option<String>,
}

/// `Insert`.
#[derive(Clone, Debug, PartialEq)]
pub struct Insert {
    pub table: TableName,
    pub columns: Option<Vec<ColumnName>>,
    pub overriding_system: Option<bool>,
    pub rows: Vec<Vec<Expression>>,
    pub query: Option<Box<Query>>,
    pub insert_from_select: bool,
    /// `INSERT IGNORE` (MySQL) / `ON CONFLICT DO NOTHING` (PostgreSQL): rows with duplicate keys are skipped.
    pub ignore: bool,
    /// `ON DUPLICATE KEY UPDATE` assignments (MySQL).
    pub on_duplicate: Option<Vec<SetClause>>,
}

/// One assignment of an UPDATE's SET clause (`SetClauseList.addSingle` / `addMultiple`).
#[derive(Clone, Debug, PartialEq)]
pub struct SetClause {
    pub columns: Vec<ColumnName>,
    /// Per column: the array indexes of an element assignment (`A[2][3] = ...`), if any.
    pub indexes: Vec<Option<Vec<Expression>>>,
    pub multiple: bool,
    pub value: Expression,
}

/// `Update`.
#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub table: TableName,
    pub alias: Option<String>,
    pub set: Vec<SetClause>,
    pub condition: Option<Expression>,
    pub fetch: Option<Expression>,
}

/// `Merge` (MERGE INTO ... KEY ... VALUES / query).
#[derive(Clone, Debug, PartialEq)]
pub struct Merge {
    /// `REPLACE INTO` (MySQL): `Merge(session, isReplace = true)`.
    pub replace: bool,
    pub table: TableName,
    pub columns: Option<Vec<ColumnName>>,
    pub keys: Option<Vec<ColumnName>>,
    pub rows: Vec<Vec<Expression>>,
    pub query: Option<Box<Query>>,
}

/// What a `MergeUsing.When` does.
#[derive(Clone, Debug, PartialEq)]
pub enum MergeAction {
    Update(Vec<SetClause>),
    Delete,
    Insert { columns: Option<Vec<ColumnName>>, overriding_system: Option<bool>, values: Vec<Expression> },
}

/// `MergeUsing.When`: WHEN [NOT] MATCHED [AND condition] THEN action.
#[derive(Clone, Debug, PartialEq)]
pub struct MergeWhen {
    pub matched: bool,
    pub and_condition: Option<Expression>,
    pub action: MergeAction,
}

/// `MergeUsing`.
#[derive(Clone, Debug, PartialEq)]
pub struct MergeUsing {
    pub target: TableName,
    pub alias: Option<String>,
    pub source: TableReference,
    pub on: Expression,
    pub whens: Vec<MergeWhen>,
}

/// `Delete`.
#[derive(Clone, Debug, PartialEq)]
pub struct Delete {
    pub table: TableName,
    pub alias: Option<String>,
    pub condition: Option<Expression>,
    pub fetch: Option<Expression>,
}

/// `QueryOrderBy`.
#[derive(Clone, Debug, PartialEq)]
pub struct OrderBy {
    pub expression: Option<Expression>,
    /// An integer literal or a parameter naming a result column.
    pub column_index: Option<Expression>,
    pub sort_type: i32,
}

/// `ForUpdate`.
#[derive(Clone, Debug, PartialEq)]
pub enum ForUpdate {
    Default,
    NoWait,
    Wait(i32),
    SkipLocked,
}

/// The clauses `parseEndOfQuery` reads, common to every query expression.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QueryEnd {
    pub order: Vec<OrderBy>,
    pub offset: Option<Expression>,
    pub fetch: Option<Expression>,
    pub fetch_percent: bool,
    pub with_ties: bool,
    pub for_update: Option<ForUpdate>,
    /// The plan SQL of the query this end closes, kept when a stored expression (a column default, a check
    /// constraint) is created: H2 keeps the prepared query and writes its `getPlanSQL`, which the parsed query
    /// cannot give once the optimizer has ordered joins. Not part of the query's meaning.
    pub plan: Option<String>,
}

/// `SelectUnion.UnionType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnionType {
    Union,
    UnionAll,
    Except,
    Intersect,
}

/// `Query`.
#[derive(Clone, Debug, PartialEq)]
pub enum Query {
    Select(Box<Select>),
    Union {
        union_type: UnionType,
        left: Box<Query>,
        right: Box<Query>,
        end: QueryEnd,
    },
    /// `TableValueConstructor`.
    Values {
        rows: Vec<Vec<Expression>>,
        end: QueryEnd,
    },
    /// A query with a WITH clause (`Query.setWithClause`): the common table expressions, then the query.
    With {
        recursive: bool,
        ctes: Vec<CommonTableExpression>,
        body: Box<Query>,
    },
}

/// One common table expression of a WITH clause (`parseSingleCommonTableExpression`).
#[derive(Clone, Debug, PartialEq)]
pub struct CommonTableExpression {
    pub name: String,
    pub columns: Option<Vec<String>>,
    pub query: Box<Query>,
}

impl Query {
    pub fn end_mut(&mut self) -> &mut QueryEnd {
        match self {
            Query::Select(s) => &mut s.end,
            Query::Union { end, .. } | Query::Values { end, .. } => end,
            Query::With { body, .. } => body.end_mut(),
        }
    }

    pub fn end(&self) -> &QueryEnd {
        match self {
            Query::Select(s) => &s.end,
            Query::Union { end, .. } | Query::Values { end, .. } => end,
            Query::With { body, .. } => body.end(),
        }
    }
}

/// What a FROM item reads (`readTablePrimary`).
#[derive(Clone, Debug, PartialEq)]
pub enum TablePrimary {
    Table(TableName),
    /// A derived table (subquery).
    Derived(Box<Query>),
    /// `DUAL` (and SELECT without FROM).
    Dual,
    /// `DUAL` (or `SYSDUMMY1` in the DB2 modes, with or without `SYS` / `SYSIBM`) read as a table: a table of that name
    /// wins, `DualTable` stands for it otherwise (`Parser.isDualTable`).
    DualOrTable(TableName),
    /// A parenthesized joined table.
    Nested(Box<TableReference>),
    /// `ArrayTableFunction` (`function` 0 UNNEST, 1 TABLE, 2 TABLE_DISTINCT): columns (UNNEST: `None` types,
    /// taken from the arguments), arguments, and WITH ORDINALITY.
    ArrayTable {
        function: u8,
        columns: Vec<(String, Option<TypeInfo>)>,
        args: Vec<Expression>,
        ordinality: bool,
    },
    /// `DataChangeDeltaTable`: OLD / NEW / FINAL TABLE (data change statement), with the statement's SQL.
    DeltaTable {
        option: DeltaOption,
        statement: Box<Statement>,
        sql: String,
    },
    /// `FunctionTable` of a user-defined function returning a `ResultSet`.
    JavaTable {
        java: crate::schema::function_alias::JavaRef,
        args: Vec<Expression>,
    },
    /// A table function (`RangeTable` for `SYSTEM_RANGE` / `GENERATE_SERIES`, `FunctionTable` otherwise).
    Function {
        name: String,
        args: Vec<Expression>,
    },
}

/// `DataChangeDeltaTable.ResultOption`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeltaOption {
    Old,
    New,
    Final,
}

impl DeltaOption {
    pub fn name(self) -> &'static str {
        match self {
            DeltaOption::Old => "OLD",
            DeltaOption::New => "NEW",
            DeltaOption::Final => "FINAL",
        }
    }
}

/// Join types of `readTableReference`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinType {
    Inner,
    Left,
    Right,
    Cross,
    Natural,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Join {
    pub join_type: JoinType,
    pub table: TableReference,
    pub on: Option<Expression>,
    pub using: Option<Vec<String>>,
}

/// A table reference with its correlation and joins.
#[derive(Clone, Debug, PartialEq)]
pub struct TableReference {
    pub primary: TablePrimary,
    pub alias: Option<String>,
    pub derived_columns: Option<Vec<String>>,
    pub index_hints: Option<Vec<String>>,
    pub joins: Vec<Join>,
}

/// `Select`.
#[derive(Clone, Debug, PartialEq)]
pub struct Select {
    pub distinct: bool,
    pub distinct_on: Option<Vec<Expression>>,
    pub expressions: Vec<Expression>,
    /// Empty for SELECT without FROM.
    pub from: Vec<TableReference>,
    pub condition: Option<Expression>,
    pub group_by: Option<Vec<Expression>>,
    pub group_query: bool,
    pub having: Option<Expression>,
    pub qualify: Option<Expression>,
    /// The WINDOW clause: named window specifications.
    pub windows: Vec<(String, crate::expression::analysis::WindowSpec<Expression>)>,
    pub explicit_table: bool,
    pub end: QueryEnd,
}

/// A parsed statement.
#[derive(Clone, Debug, PartialEq)]
pub enum Statement {
    NoOperation,
    /// `ScriptCommand` (to a result; `TO` a file is not ported).
    Script(ScriptOptions),
    /// `ExecuteImmediate`.
    ExecuteImmediate(Expression),
    /// `RunScriptCommand`: `RUNSCRIPT FROM 'file' [CIPHER AES [PASSWORD 'p']] [CHARSET 'UTF-8'] [QUIRKS_MODE]
    /// [VARIABLE_BINARY]`.
    RunScript(RunScriptOptions),
    /// `BackupCommand`: `BACKUP TO 'file.zip'`.
    Backup { file: Expression },
    /// `PrepareProcedure` (`PREPARE name [(types)] AS statement`): the statement's SQL.
    Prepare { name: String, sql: String },
    /// `ExecuteProcedure` (`EXECUTE name [(arguments)]`).
    Execute { name: String, args: Vec<Expression> },
    /// `DeallocateProcedure` (`DEALLOCATE [PLAN] name`).
    Deallocate { name: String },
    Query(Box<Query>),
    /// `Explain` (`analyze`: `EXPLAIN ANALYZE` runs the command first).
    Explain { analyze: bool, statement: Box<Statement> },
    Insert(Insert),
    Update(Update),
    Delete(Delete),
    CreateTable(CreateTable),
    CreateIndex(CreateIndex),
    AddConstraint(AddConstraint),
    AlterColumn(AlterColumn),
    /// `AlterTableDropConstraint`.
    DropConstraint {
        schema: Option<String>,
        table_name: String,
        if_table_exists: bool,
        constraint_name: String,
        if_exists: bool,
        drop_action: Option<ConstraintAction>,
    },
    /// `ALTER TABLE ... DROP INDEX name` (MariaDB, `parseAlterTableDropCompatibility`): `DropIndex` when the table's
    /// schema has an index of that name (if the table exists), otherwise `AlterTableDropConstraint`.
    DropIndexOrConstraint {
        schema: Option<String>,
        table_name: String,
        if_table_exists: bool,
        name_schema: Option<String>,
        name: String,
        if_exists: bool,
    },
    /// `ALTER TABLE ... DROP PRIMARY KEY` (`DropIndex` of the primary key).
    DropPrimaryKey {
        schema: Option<String>,
        table_name: String,
        if_table_exists: bool,
    },
    /// `AlterTableRenameColumn`.
    RenameColumn {
        schema: Option<String>,
        table_name: String,
        if_table_exists: bool,
        if_exists: bool,
        old_name: String,
        new_name: String,
    },
    /// `AlterTableRenameConstraint`.
    RenameConstraint {
        schema: Option<String>,
        table_name: String,
        if_table_exists: bool,
        old_name: String,
        new_name: String,
    },
    /// `AlterTableRename`.
    RenameTable {
        schema: Option<String>,
        table_name: String,
        if_table_exists: bool,
        new_name: String,
    },
    /// `DropTable`.
    DropTable {
        tables: Vec<TableName>,
        if_exists: bool,
        drop_action: Option<ConstraintAction>,
    },
    /// `CreateSchema` (`authorization`: `None` for the session's user).
    CreateSchema { name: String, if_not_exists: bool, authorization: Option<String> },
    /// `AlterTableSet` REFERENTIAL_INTEGRITY (`check`: CHECK / NOCHECK / neither).
    AlterTableSetReferentialIntegrity { schema: Option<String>, table: String, if_exists: bool, value: bool, check: Option<bool> },
    /// `CreateConstant`.
    CreateConstant { schema: Option<String>, name: String, if_not_exists: bool, value: Expression },
    /// `CreateSynonym`.
    CreateSynonym {
        schema: Option<String>,
        name: String,
        for_schema: Option<String>,
        for_name: String,
        comment: Option<String>,
        if_not_exists: bool,
        or_replace: bool,
    },
    /// `DropSynonym`.
    DropSynonym { schema: Option<String>, name: String, if_exists: bool },
    /// `CreateFunctionAlias` of a Java method (`java_class_method`: `class.method`, spaces removed).
    CreateFunctionAlias {
        schema: Option<String>,
        name: String,
        if_not_exists: bool,
        force: bool,
        deterministic: bool,
        java_class_method: String,
    },
    /// `CreateTrigger`; `class_name` is `None` for a trigger compiled from Java source (`AS '...'`).
    CreateTrigger {
        schema: Option<String>,
        name: String,
        if_not_exists: bool,
        force: bool,
        insteadof: bool,
        before: bool,
        type_mask: i32,
        on_rollback: bool,
        table_schema: Option<String>,
        table: String,
        row_based: bool,
        queue_size: i32,
        no_wait: bool,
        class_name: Option<String>,
    },
    /// `DropTrigger`.
    DropTrigger { schema: Option<String>, name: String, if_exists: bool },
    /// `DropFunctionAlias`.
    DropFunctionAlias { schema: Option<String>, name: String, if_exists: bool },
    /// `CreateAggregate` (`class_name`: the `FOR` string or identifier).
    CreateAggregate { schema: Option<String>, name: String, if_not_exists: bool, force: bool, class_name: String },
    /// `DropAggregate`.
    DropAggregate { schema: Option<String>, name: String, if_exists: bool },
    /// `DropConstant`.
    DropConstant { schema: Option<String>, name: String, if_exists: bool },
    /// `CreateUser`.
    CreateUser { name: String, if_not_exists: bool, comment: Option<String>, credentials: UserCredentials, admin: bool },
    /// `AlterUser` (`name`: `None` for the session's user, `SET PASSWORD` / `SET SALT`).
    AlterUser { name: Option<String>, action: AlterUserAction },
    /// `DropUser`.
    DropUser { name: String, if_exists: bool },
    /// `CreateRole`.
    CreateRole { name: String, if_not_exists: bool },
    /// `DropRole`.
    DropRole { name: String, if_exists: bool },
    /// `GrantRevoke` (`grant`: GRANT or REVOKE).
    GrantRevoke(GrantRevoke),
    /// `DropSchema`.
    DropSchema { name: String, if_exists: bool, drop_action: Option<ConstraintAction> },
    /// `AlterSchemaRename`.
    RenameSchema { name: String, if_exists: bool, new_name: String },
    /// `AlterIndexRename`.
    RenameIndex { schema: Option<String>, name: String, if_exists: bool, new_name: String },
    /// `CreateSequence`.
    CreateSequence { schema: Option<String>, name: String, if_not_exists: bool, options: SequenceOptionsDef },
    /// `AlterSequence`.
    AlterSequence { schema: Option<String>, name: String, if_exists: bool, options: SequenceOptionsDef },
    /// `DropSequence`.
    DropSequence { schema: Option<String>, name: String, if_exists: bool },
    Merge(Merge),
    MergeUsing(Box<MergeUsing>),
    /// `CreateDomain`: a data type or a parent domain, default and on-update expressions, constraints.
    CreateDomain {
        schema: Option<String>,
        name: String,
        if_not_exists: bool,
        type_def: TypeDef,
        default_expression: Option<Expression>,
        on_update_expression: Option<Expression>,
        comment: Option<String>,
        constraints: Vec<(Option<String>, Expression)>,
    },
    /// `AlterDomainAddConstraint`.
    AlterDomainAddConstraint {
        schema: Option<String>,
        domain: String,
        if_domain_exists: bool,
        constraint_name: Option<String>,
        if_not_exists: bool,
        expression: Expression,
        comment: Option<String>,
        check_existing: bool,
    },
    /// `AlterDomainDropConstraint`.
    AlterDomainDropConstraint {
        schema: Option<String>,
        domain: String,
        if_domain_exists: bool,
        constraint_name: String,
        if_exists: bool,
    },
    /// `AlterDomainExpressions` (`on_update`: ALTER_DOMAIN_ON_UPDATE, else ALTER_DOMAIN_DEFAULT).
    AlterDomainExpressions {
        schema: Option<String>,
        domain: String,
        if_domain_exists: bool,
        on_update: bool,
        expression: Option<Expression>,
    },
    /// `AlterDomainRename`.
    AlterDomainRename { schema: Option<String>, domain: String, if_domain_exists: bool, new_name: String },
    /// `AlterDomainRenameConstraint`.
    AlterDomainRenameConstraint {
        schema: Option<String>,
        domain: String,
        if_domain_exists: bool,
        old_name: String,
        new_name: String,
    },
    /// `DropDomain`.
    DropDomain { schema: Option<String>, name: String, if_exists: bool, drop_action: Option<ConstraintAction> },
    /// `CreateView`: `query` is `None` when a FORCE view's query did not parse (`select_sql` is its text).
    CreateView {
        schema: Option<String>,
        name: String,
        if_not_exists: bool,
        or_replace: bool,
        force: bool,
        comment: Option<String>,
        columns: Option<Vec<String>>,
        query: Option<Box<Query>>,
        select_sql: String,
        /// The statement has `?` parameters (CreateView.update refuses them).
        has_parameters: bool,
    },
    /// `ALTER VIEW ... RENAME TO` (`parseAlterView`, then `AlterTableRename`).
    AlterViewRecompile { schema: Option<String>, name: String, if_exists: bool },
    /// `ALTER VIEW ... RENAME TO` (`parseAlterView`, then `AlterTableRename`).
    AlterViewRename { schema: Option<String>, name: String, if_exists: bool, new_name: String },
    /// `SetComment`: the object type (`DbObject` type, `column` for COMMENT ON COLUMN), names and comment.
    Comment {
        object_type: i32,
        schema: Option<String>,
        name: String,
        column: Option<String>,
        expression: Expression,
    },
    /// `Analyze` (`table`: `None` analyzes every table; `sample`: `SAMPLE_SIZE`).
    Analyze { table: Option<TableName>, sample: Option<i32> },
    /// `TruncateTable` (`restart`: `None` takes the mode's default).
    TruncateTable { table: TableName, restart: Option<bool> },
    /// `CreateMaterializedView`: `query` is `None` for FORCE (the SYS row), where only `select_sql` is kept.
    CreateMaterializedView {
        schema: Option<String>,
        name: String,
        if_not_exists: bool,
        or_replace: bool,
        force: bool,
        query: Option<Box<Query>>,
        select_sql: String,
    },
    /// `RefreshMaterializedView`.
    RefreshMaterializedView { schema: Option<String>, name: String },
    /// `DropMaterializedView`.
    DropMaterializedView { schema: Option<String>, name: String, if_exists: bool },
    /// `DropView`.
    DropView { schema: Option<String>, name: String, if_exists: bool, drop_action: Option<ConstraintAction> },
    /// `DropDatabase` (`DROP ALL OBJECTS [DELETE FILES]`): with `delete_files` the database files are deleted when
    /// the database closes.
    DropAllObjects { delete_files: bool },
    /// `DropIndex`.
    DropIndex {
        schema: Option<String>,
        index_name: String,
        if_exists: bool,
    },
    Transaction(TransactionKind),
    /// `Set` (`SetTypes` name and value).
    Set {
        setting: String,
        value: SetValue,
    },
    /// `SetSessionCharacteristics`.
    SetIsolation(crate::engine::session::IsolationLevel),
    /// `Call`.
    Call(Expression),
}

/// `Prepared` before `prepare()`: the statement, its SQL (`Prepared.getSQL()`), and its parameter count.
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    pub statement: Statement,
    pub sql: String,
    pub parameter_count: usize,
    /// `CommandList.remaining`: the SQL after the statement's `;`, parsed and run after it.
    pub remaining: Option<String>,
    /// `Prepared.prepareAlways`: prepared again on every execution (`Parser.recompileAlways`).
    pub prepare_always: bool,
    /// `Parser.prepareCommand`'s `{1: 'Hello', 2: 'World'}` after the statement: the parameter values the SQL itself
    /// carries (`Command.setWithParamValues`), by parameter index, run in place of those a client sets.
    pub param_values: Vec<(usize, Expression)>,
}

/// The options of `RUNSCRIPT`.
#[derive(Clone, Debug, PartialEq)]
pub struct RunScriptOptions {
    pub file: Expression,
    pub cipher: Option<String>,
    pub password: Option<Expression>,
    pub quirks_mode: bool,
    pub variable_binary: bool,
    /// `COMPRESSION algorithm`.
    pub compression: Option<String>,
    /// `FROM_1X`: a script of H2 1.x (quirks mode, variable binary, the LOB stream rows rewritten).
    pub from_1x: bool,
}

/// The options of `SCRIPT`.
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptOptions {
    pub data: bool,
    pub passwords: bool,
    pub settings: bool,
    pub version: bool,
    pub drop: bool,
    pub simple: bool,
    pub with_columns: bool,
    /// `BLOCKSIZE`: LOBs longer than this are written in parts of this size (default `Constants.IO_BUFFER_SIZE`).
    pub block_size: i64,
    pub schemas: Option<Vec<String>>,
    pub tables: Option<Vec<TableName>>,
    /// `TO 'file'`: the script is written to the file as well.
    pub file: Option<Expression>,
    /// `CIPHER AES [PASSWORD 'p']`.
    pub cipher: Option<String>,
    pub password: Option<Expression>,
    /// `COMPRESSION algorithm`.
    pub compression: Option<String>,
}
