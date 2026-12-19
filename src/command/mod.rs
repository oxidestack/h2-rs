//! `org.h2.command`: parsing (`Tokenizer`, `Parser`), prepared commands (`CommandContainer`, `Prepared`) and
//! their execution.

pub mod aggregate;
pub mod analyze;
pub mod ast;
pub mod csv_function;
pub mod ddl;
pub mod dml;
pub mod domain;
pub mod generated_keys;
pub mod help;
pub mod information_schema;
mod join_order;
pub mod matview;
pub mod optimizer;
pub mod parser;
pub mod plan;
pub mod query;
pub mod rights;
pub mod runscript;
pub mod script;
pub mod token;
pub mod tokenizer;
pub mod view;

use std::time::{Duration, Instant};

use ast::{Parsed, SetValue, ShutdownMode, Statement, TransactionKind};
use parser::{Parser, ParserSettings};

use crate::engine::database::{Database, R};
use crate::engine::session::SessionState;
use crate::message::{self, DbException};
use crate::result::LocalResult;
use crate::value::Value;

/// `CommandContainer`: a parsed statement with what preparing it resolved, ready to run with parameter values.
#[derive(Clone, Debug)]
pub struct CommandContainer {
    /// The statement's SQL (up to its end).
    pub sql: String,
    pub parsed: Parsed,
    /// `Prepared.modificationMetaId`: the schema version the statement was prepared against.
    pub meta_id: i64,
    /// What preparing a query or DML statement resolved.
    pub prepared: Option<query::PreparedStatement>,
    /// `Command.canReuse`, shared by every copy of this command (the copy a client holds and the one in its
    /// session's query cache): false from preparing until `close()`, and again once the cache hands it out.
    pub can_reuse: CanReuse,
    /// `Parameter.getType()` of each parameter after preparing: the type of the column it was bound to
    /// (`Parameter.setColumn`), `None` for an unbound one (`TypeInfo.TYPE_UNKNOWN`).
    pub parameter_types: Vec<Option<crate::value::type_info::TypeInfo>>,
    /// `CommandList.commands`: the statements after the first that parsed together with it (up to and including
    /// the first DDL statement, `DefineCommand`), run in order after it.
    pub list: Vec<Parsed>,
    /// `CommandList.remaining`: the text after those, parsed and run when its turn comes.
    pub tail: Option<String>,
    /// For `EXECUTE name`: whether the procedure's statement was a query when this command was prepared.
    pub procedure_query: std::collections::HashMap<String, bool>,
}

/// The `Command.canReuse` flag of one prepared command, shared by its copies.
#[derive(Clone, Debug, Default)]
pub struct CanReuse(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl CommandContainer {
    /// `Command.close()`: the command may be handed out again by its session's query cache.
    pub fn close(&self) {
        self.can_reuse.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// `Command.canReuse()`.
    pub fn can_reuse(&self) -> bool {
        self.can_reuse.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// `Command.reuse()`: in use again (the parameter values a Java command keeps are passed per execution here).
    pub fn reuse(&self) {
        self.can_reuse.0.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// `CommandContainer.isCacheable()` (`Prepared.isCacheable()`): a SELECT without FOR UPDATE
    /// (`Select.isCacheable`), a data change statement (`DataChangeStatement`; an INSERT only without ON DUPLICATE
    /// KEY UPDATE, `Insert.isCacheable`), CALL of a value (`Call.isCacheable`; h2-rs reads `CALL` of a table function
    /// as a query) and a transaction command (`TransactionCommand`); nothing else (`Prepared.isCacheable`: unions,
    /// `VALUES`, DDL, `SET`, `EXPLAIN`, `SCRIPT`). A WITH query is cacheable in H2 but never reused
    /// (`CommandContainer.canReuse`: its CTE cleanups), so it is not cached here.
    pub fn is_cacheable(&self) -> bool {
        match &self.parsed.statement {
            Statement::Query(q) => matches!(&**q, ast::Query::Select(sel) if sel.end.for_update.is_none()),
            Statement::Insert(i) => i.on_duplicate.is_none(),
            Statement::Update(_)
            | Statement::Delete(_)
            | Statement::Merge(_)
            | Statement::MergeUsing(_)
            | Statement::Call(_)
            | Statement::Transaction(_) => true,
            _ => false,
        }
    }

    /// `Command.getParameters().size()`: a `CommandList` has the parameters of every statement it parsed.
    pub fn parameter_count(&self) -> usize {
        // PrepareProcedure: the statement's parameters belong to the procedure, set by EXECUTE
        if matches!(self.parsed.statement, Statement::Prepare { .. }) {
            return 0;
        }
        // CommandContainer.getParameters: a statement that carries its parameter values has none for the client
        if !self.parsed.param_values.is_empty() {
            return 0;
        }
        // the statements of a list are numbered over the whole text
        self.list.iter().map(|p| p.parameter_count).fold(self.parsed.parameter_count, usize::max)
    }

    /// `Prepared.getType()`: the statement's `CommandInterface` type, which `SESSION_PREPARE_READ_PARAMS2` sends.
    pub fn command_type(&self) -> i32 {
        use ast::{AlterColumnKind as K, AlterUserAction, ConstraintKind};
        match &self.parsed.statement {
            Statement::NoOperation => 63,
            Statement::Script(_) => 65,
            Statement::RunScript(_) => 64,
            Statement::Backup { .. } => 56,
            Statement::ExecuteImmediate(_) => 91,
            Statement::Prepare { .. } => 51,
            Statement::Execute { .. } => 59,
            Statement::Deallocate { .. } => 35,
            Statement::Query(_) => 66,
            Statement::Explain { analyze, .. } => {
                if *analyze {
                    86
                } else {
                    60
                }
            }
            Statement::Insert(_) => 61,
            Statement::Update(_) => 68,
            Statement::Delete(_) => 58,
            Statement::CreateTable(_) => 30,
            Statement::CreateIndex(_) => 25,
            Statement::AddConstraint(c) => match c.kind {
                ConstraintKind::Check(_) => 3,
                ConstraintKind::Unique { .. } => 4,
                ConstraintKind::Referential { .. } => 5,
                ConstraintKind::PrimaryKey { .. } => 6,
            },
            Statement::AlterColumn(a) => match a.kind {
                // parseAlterTableAlterColumnIdentity and MySQL's AUTO_INCREMENT are an AlterSequence
                K::Identity { .. } | K::AutoIncrement { .. } => 54,
                K::AddColumn { .. } => 7,
                K::NotNull { .. } => 8,
                K::DropNotNull { .. } => 9,
                K::Default { .. } => 10,
                K::ChangeType { .. } | K::SetDataType { .. } => 11,
                K::DropColumns { .. } => 12,
                K::Selectivity { .. } => 13,
                K::Visibility { .. } => 87,
                K::OnUpdate { .. } => 90,
                K::DropExpression { .. } => 98,
                K::DropIdentity { .. } => 99,
                K::DefaultOnNull { .. } => 100,
            },
            Statement::DropConstraint { .. } | Statement::DropIndexOrConstraint { .. } => 14,
            Statement::DropPrimaryKey { .. } | Statement::DropIndex { .. } => 40,
            Statement::RenameColumn { .. } => 16,
            Statement::RenameConstraint { .. } => 85,
            // ALTER VIEW ... RENAME TO is an AlterTableRename
            Statement::RenameTable { .. } | Statement::AlterViewRename { .. } => 15,
            Statement::DropTable { .. } => 44,
            Statement::CreateSchema { .. } => 28,
            Statement::AlterTableSetReferentialIntegrity { .. } => 55,
            Statement::CreateConstant { .. } => 23,
            Statement::CreateSynonym { .. } => 88,
            Statement::DropSynonym { .. } => 89,
            Statement::CreateFunctionAlias { .. } => 24,
            Statement::CreateTrigger { .. } => 31,
            Statement::DropTrigger { .. } => 45,
            Statement::DropFunctionAlias { .. } => 39,
            Statement::CreateAggregate { .. } => 22,
            Statement::DropAggregate { .. } => 36,
            Statement::DropConstant { .. } => 37,
            Statement::CreateUser { .. } => 32,
            Statement::AlterUser { action, .. } => match action {
                AlterUserAction::Admin(_) => 17,
                AlterUserAction::Rename(_) => 18,
                AlterUserAction::SetPassword(_) => 19,
            },
            Statement::DropUser { .. } => 46,
            Statement::CreateRole { .. } => 27,
            Statement::DropRole { .. } => 41,
            Statement::GrantRevoke(g) => {
                if g.grant {
                    49
                } else {
                    50
                }
            }
            Statement::DropSchema { .. } => 42,
            Statement::RenameSchema { .. } => 2,
            Statement::RenameIndex { .. } => 1,
            Statement::CreateSequence { .. } => 29,
            Statement::AlterSequence { .. } => 54,
            Statement::DropSequence { .. } => 43,
            Statement::Merge(m) => {
                if m.replace {
                    63
                } else {
                    62
                }
            }
            Statement::MergeUsing(_) => 62,
            Statement::CreateDomain { .. } => 33,
            Statement::AlterDomainAddConstraint { .. } => 92,
            Statement::AlterDomainDropConstraint { .. } => 93,
            Statement::AlterDomainExpressions { on_update, .. } => {
                if *on_update {
                    95
                } else {
                    94
                }
            }
            Statement::AlterDomainRename { .. } => 96,
            Statement::AlterDomainRenameConstraint { .. } => 101,
            Statement::DropDomain { .. } => 47,
            Statement::CreateView { .. } => 34,
            Statement::AlterViewRecompile { .. } => 20,
            Statement::Comment { .. } => 52,
            Statement::Analyze { .. } => 21,
            Statement::TruncateTable { .. } => 53,
            Statement::DropView { .. } => 48,
            Statement::CreateMaterializedView { .. } => 102,
            Statement::RefreshMaterializedView { .. } => 103,
            Statement::DropMaterializedView { .. } => 104,
            Statement::DropAllObjects { .. } => 38,
            Statement::Transaction(t) => match t {
                TransactionKind::SetAutocommit(true) => 69,
                TransactionKind::SetAutocommit(false) => 70,
                TransactionKind::Commit => 71,
                TransactionKind::Rollback => 72,
                TransactionKind::Checkpoint => 73,
                TransactionKind::Savepoint(_) => 74,
                TransactionKind::RollbackToSavepoint(_) => 75,
                TransactionKind::PrepareCommit(_) => 77,
                TransactionKind::CommitTransaction(_) => 78,
                TransactionKind::RollbackTransaction(_) => 79,
                TransactionKind::Shutdown(ShutdownMode::Normal) => 80,
                TransactionKind::Shutdown(ShutdownMode::Immediately) => 81,
                TransactionKind::Shutdown(ShutdownMode::Compact) => 82,
                TransactionKind::Shutdown(ShutdownMode::Defrag) => 84,
                TransactionKind::Begin => 83,
            },
            Statement::Set { .. } | Statement::SetIsolation(_) => 67,
            Statement::Call(_) => 57,
        }
    }

    /// `isQuery()`.
    pub fn is_query(&self) -> bool {
        // ExecuteProcedure.isQuery: the procedure's statement
        if let Statement::Execute { name, .. } = &self.parsed.statement {
            return self.procedure_query.get(name).copied().unwrap_or(false);
        }
        matches!(
            self.parsed.statement,
            Statement::Query(_) | Statement::Call(_) | Statement::Explain { .. } | Statement::Script(_)
        )
    }

    /// `Query.hasOrder()` when the command is a query.
    pub fn has_order(&self) -> Option<bool> {
        match &self.parsed.statement {
            // Query.cleanupOrder dropped the constant terms of a prepared select
            Statement::Query(_) if matches!(self.prepared, Some(query::PreparedStatement::Select(_))) => {
                let Some(query::PreparedStatement::Select(p)) = &self.prepared else { unreachable!() };
                Some(!p.sort.is_empty())
            }
            Statement::Query(q) => Some(!q.end().order.is_empty()),
            _ => None,
        }
    }

    /// `isTransactional()`.
    pub fn is_transactional(&self) -> bool {
        match &self.parsed.statement {
            Statement::Query(_)
            | Statement::Script(_)
            | Statement::RunScript(_)
            | Statement::Backup { .. }
            | Statement::Explain { .. }
            | Statement::Insert(_)
            | Statement::Update(_)
            | Statement::Delete(_)
            | Statement::Merge(_)
            | Statement::MergeUsing(_)
            | Statement::Transaction(_)
            | Statement::NoOperation
            | Statement::Call(_)
            | Statement::Prepare { .. }
            | Statement::Execute { .. }
            | Statement::CreateSequence { .. }
            | Statement::AlterSequence { .. }
            // AlterTableSet
            | Statement::AlterTableSetReferentialIntegrity { .. } => true,
            // CreateTable.isTransactional(): `CREATE LOCAL TEMPORARY TABLE ... TRANSACTIONAL`
            Statement::CreateTable(c) => c.transactional,
            Statement::Set { setting, .. } => matches!(
                setting.as_str(),
                "CLUSTER"
                    | "@"
                    | "QUERY_TIMEOUT"
                    | "LOCK_TIMEOUT"
                    | "TRACE_LEVEL_SYSTEM_OUT"
                    | "TRACE_LEVEL_FILE"
                    | "THROTTLE"
                    | "SCHEMA"
                    | "SCHEMA_SEARCH_PATH"
                    | "CATALOG"
                    | "RETENTION_TIME"
                    | "LAZY_QUERY_EXECUTION"
                    | "NON_KEYWORDS"
                    | "TIME ZONE"
                    | "VARIABLE_BINARY"
                    | "TRUNCATE_LARGE_LENGTH"
                    | "WRITE_DELAY"
            ),
            _ => false,
        }
    }

    /// The parameter values the command's SQL carries (`{1: 'Hello'}`, `Command.setWithParamValues`) in place of
    /// those a client passes; those a client passes when the SQL has none.
    pub fn with_param_values<'a>(
        &self,
        db: &mut Database,
        s: &mut SessionState,
        params: &'a [Value],
    ) -> R<std::borrow::Cow<'a, [Value]>> {
        if self.parsed.param_values.is_empty() {
            return Ok(std::borrow::Cow::Borrowed(params));
        }
        eval_param_values(db, s, &self.parsed).map(std::borrow::Cow::Owned)
    }

    /// `CommandContainer.recompileIfRequired()`: a statement prepared before the schema changed is parsed and
    /// prepared again.
    pub fn recompile_if_required(
        &self,
        db: &mut Database,
        s: &mut SessionState,
        params: &[Value],
    ) -> R<CommandContainer> {
        if self.meta_id < db.modification_meta_id() {
            return prepare(db, s, &self.parsed.sql);
        }
        // Prepared.needRecompile: prepareAlways; the parameters keep their values for the new preparation
        // (`Parser.setSuppliedParameters`), which `CompareLike.optimize` reads
        if self.parsed.prepare_always {
            if params.is_empty() {
                return prepare(db, s, &self.parsed.sql);
            }
            let saved = query::PREPARE_PARAMS.with(|p| p.replace(Some(params.to_vec())));
            let r = prepare(db, s, &self.parsed.sql);
            query::PREPARE_PARAMS.with(|p| p.replace(saved));
            return r;
        }
        Ok(self.clone())
    }
}

/// The values of a statement's own `{1: 'Hello'}` parameters (`Parser.prepareCommand`: `expr.optimize(session)`,
/// `getValue(session)`).
fn eval_param_values(db: &mut Database, s: &mut SessionState, parsed: &Parsed) -> R<Vec<Value>> {
    let mut out = vec![Value::Null; parsed.parameter_count];
    for (i, e) in &parsed.param_values {
        let ex = query::Scope { db, filters: &[], aggregates: None, session: Some(&*s) }.resolve(e)?;
        out[*i] = match ex {
            query::Ex::Const(v) | query::Ex::Typed(v, _) => v,
            other => {
                let mut ctx = query::new_ctx(db, s, &[], &[])?;
                query::eval(&mut ctx, &other)?
            }
        };
    }
    Ok(out)
}

/// The parser settings of a session.
pub fn parser_settings(db: &Database, s: &SessionState) -> ParserSettings {
    ParserSettings {
        default_table_cached: db.default_table_type == 0,
        non_keywords: s.non_keywords.clone(),
        procedures: s.procedures.iter().map(|(n, (_, q, _))| (n.clone(), *q)).collect(),
        database_short_name: db.short_name.clone(),
        mode: db.mode.tokenizer_mode(),
        db_mode: db.mode,
        truncate_large_length: s.truncate_large_length,
        quirks_mode: db.starting || s.quirks_mode,
        variable_binary: s.variable_binary,
        current_schema_domains: db
            .schemas
            .get(&s.current_schema)
            .map(|sc| sc.domains.keys().cloned().collect())
            .unwrap_or_default(),
        current_schema: s.current_schema.clone(),
        schema_search_path: s.schema_search_path.clone(),
        schemas: db.schemas.keys().cloned().collect(),
        function_aliases: db.function_aliases.values().cloned().collect(),
        user_aggregates: db.user_aggregates.values().map(|a| (a.schema.clone(), a.name.clone())).collect(),
        allow_builtin_alias_override: db.allow_builtin_alias_override,
        ignore_case: db.ignore_case && !db.starting,
        ignore_catalogs: db.ignore_catalogs,
        identifiers_to_upper: db.db_settings.database_to_upper,
        identifiers_to_lower: db.db_settings.database_to_lower,
        table_named_top: db
            .schemas
            .get(&s.current_schema)
            .is_some_and(|sc| sc.tables.contains_key("TOP") || sc.views.contains_key("TOP")),
        ..ParserSettings::default()
    }
}

/// `Parser.prepareCommand(sql)`: parse, then prepare (resolve the tables and columns a query or DML statement
/// names, as H2's parser does while it reads).
pub fn prepare(db: &mut Database, s: &mut SessionState, sql: &str) -> R<CommandContainer> {
    crate::value::compare_mode::set_current(&db.compare_mode);
    crate::engine::db_settings::set_current(&db.db_settings);
    information_schema::set_old(s.old_information_schema);
    crate::value::codec::set_default_null_ordering(db.default_null_ordering);
    db.current_session = s.id;
    let settings = parser_settings(db, s);
    // ParserBase.checkLiterals: Database.getAllowLiterals() is ALL while the database starts
    let allow_literals = if db.starting || s.allow_literals { 2 } else { db.allow_literals };
    let mut parser = Parser::new(ParserSettings { system_identifier: s.system_identifier, allow_literals, ..settings });
    let parsed = parser.parse_command(sql);
    s.system_identifier = parser.system_identifier();
    let parsed = parsed?;
    let (list, tail) = parse_list(db, s, &parsed, sql)?;
    let mut c = container(db, s, parsed, sql)?;
    c.list = list;
    c.tail = tail;
    Ok(c)
}

/// What preparing a parsed statement resolves (`Prepared.prepare()`).
fn container(db: &mut Database, s: &mut SessionState, parsed: Parsed, sql: &str) -> R<CommandContainer> {
    let meta_id = db.modification_meta_id();
    let parsed_statement_name = match &parsed.statement {
        Statement::Execute { name, .. } => Some(name.clone()),
        _ => None,
    };
    let sql_values = if parsed.param_values.is_empty() { None } else { Some(eval_param_values(db, s, &parsed)?) };
    let saved = query::SQL_PARAM_VALUES.with(|p| p.replace(sql_values));
    let (prepared, parameter_types) = query::with_parameter_types(|| query::prepare(db, s, &parsed.statement));
    query::SQL_PARAM_VALUES.with(|p| p.replace(saved));
    let prepared = prepared.map_err(|e| e.add_sql(sql))?;
    Ok(CommandContainer {
        sql: parsed.sql.clone(),
        parsed,
        meta_id,
        prepared,
        can_reuse: CanReuse::default(),
        parameter_types,
        list: Vec::new(),
        tail: None,
        procedure_query: match &parsed_statement_name {
            Some(n) => s.procedures.get(n).map(|(_, q, _)| (n.clone(), *q)).into_iter().collect(),
            None => Default::default(),
        },
    })
}

/// `DefineCommand`: a DDL statement. The statements after one are not parsed with it (they may depend on what it
/// creates): `Parser.prepareCommandList` leaves them as text.
fn is_define(statement: &Statement) -> bool {
    !matches!(
        statement,
        Statement::Query(_)
            | Statement::Script(_)
            | Statement::RunScript(_)
            | Statement::Backup { .. }
            | Statement::ExecuteImmediate(_)
            | Statement::Prepare { .. }
            | Statement::Execute { .. }
            | Statement::Explain { .. }
            | Statement::Insert(_)
            | Statement::Update(_)
            | Statement::Delete(_)
            | Statement::Merge(_)
            | Statement::MergeUsing(_)
            | Statement::Transaction(_)
            | Statement::NoOperation
            | Statement::Call(_)
            | Statement::Set { .. }
            | Statement::SetIsolation(_)
    )
}

/// `Parser.prepareCommandList`: the statements after the first are parsed along with it until a DDL statement or
/// one that does not parse; what is left stays text.
fn parse_list(db: &mut Database, s: &mut SessionState, first: &Parsed, sql: &str) -> R<(Vec<Parsed>, Option<String>)> {
    let Some(mut text) = first.remaining.clone() else { return Ok((Vec::new(), None)) };
    let total = sql.encode_utf16().count();
    let mut define = is_define(&first.statement);
    let mut list = Vec::new();
    loop {
        if define {
            return Ok((list, Some(text)));
        }
        let settings = parser_settings(db, s);
        let allow_literals = if db.starting || s.allow_literals { 2 } else { db.allow_literals };
        let mut parser =
            Parser::new(ParserSettings { system_identifier: s.system_identifier, allow_literals, ..settings });
        let offset = total - text.encode_utf16().count();
        let Ok(next) = parser.parse_command_at(sql, offset) else { return Ok((list, Some(text))) };
        define = is_define(&next.statement);
        let rest = next.remaining.clone();
        list.push(next);
        match rest {
            None => return Ok((list, None)),
            Some(t) => text = t,
        }
    }
}

/// `Prepared.checkParameters()`: every parameter of the command (of every statement of a list) has a value.
fn check_parameters(c: &CommandContainer, params: &[Value]) -> R<()> {
    // PrepareProcedure.checkParameters: the statement's parameters are set by EXECUTE
    if matches!(c.parsed.statement, Statement::Prepare { .. }) {
        return Ok(());
    }
    // `Explain` has no parameter list of its own: only EXPLAIN ANALYZE, which runs the statement, needs the values
    if matches!(c.parsed.statement, Statement::Explain { analyze: false, .. }) {
        return Ok(());
    }
    if params.len() < c.parameter_count() {
        return Err(
            DbException::get(message::PARAMETER_NOT_SET_1, &[&format!("#{}", params.len() + 1)]).add_sql(&c.sql)
        );
    }
    Ok(())
}

/// `Prepared.update()`.
pub fn update(db: &mut Database, s: &mut SessionState, c: &CommandContainer, params: &[Value]) -> R<i64> {
    check_parameters(c, params)?;
    let count = update_one(db, s, c, params)?;
    execute_remaining(db, s, c, params)?;
    Ok(count)
}

fn update_one(db: &mut Database, s: &mut SessionState, c: &CommandContainer, params: &[Value]) -> R<i64> {
    let started = db.query_statistics.then(Instant::now);
    let r = update_statement(db, s, c, params);
    apply_pending_variables(s);
    if let Ok(count) = &r {
        trace_statistics(db, c, started, *count);
    }
    r
}

/// `CommandList.executeRemaining()`: the statements after the first run in order, their answers dropped.
///
/// H2 runs a statement of the list that is a query through `this.executeQuery(0, false)`, the list's own command,
/// not the statement's: with a query first that recurses until the stack overflows (GeneralError, 50000), with
/// anything else first it asks the first statement for a query (90002, after the first has run).
fn execute_remaining(db: &mut Database, s: &mut SessionState, c: &CommandContainer, params: &[Value]) -> R<()> {
    for parsed in &c.list {
        let next = container(db, s, parsed.clone(), &parsed.sql).map_err(|e| e.add_sql(&c.sql))?;
        if next.is_query() {
            let e = if c.is_query() {
                let mut e = DbException::get(message::GENERAL_ERROR_1, &[""]);
                e.original_message = "GeneralError".to_string();
                e
            } else {
                DbException::get(message::METHOD_ONLY_ALLOWED_FOR_QUERY, &[])
            };
            // the nested `executeQuery` ends with `stop(true)`: the work so far is committed (auto-commit) before the
            // error reaches the outer `rollbackTo`
            if s.auto_commit {
                s.commit(db, false)?;
            }
            return Err(e.add_sql(&c.sql));
        }
        update_one(db, s, &next, params).map_err(|e| e.add_sql(&next.sql))?;
    }
    let Some(rest) = &c.tail else { return Ok(()) };
    let next = prepare(db, s, rest)?;
    if next.is_query() {
        query(db, s, &next, &[])?;
    } else {
        update(db, s, &next, &[])?;
    }
    Ok(())
}

/// `Prepared.trace`: the statement's time and row count into the query statistics. A statement that started while
/// the statistics were off (the `SET QUERY_STATISTICS TRUE` itself) is not counted (`startTimeNanos` is 0).
fn trace_statistics(db: &mut Database, c: &CommandContainer, started: Option<Instant>, row_count: i64) {
    if let Some(start) = started
        && db.query_statistics
    {
        let nanos = start.elapsed().as_nanos() as i64;
        let max = db.query_statistics_max_entries;
        db.query_statistics_data
            .get_or_insert_with(|| crate::engine::query_statistics::QueryStatisticsData::new(max))
            .update(&c.sql, nanos, row_count);
    }
}

/// `SessionLocal.setVariable` for the `SET(...)` calls the statement made (a NULL value removes the variable).
fn apply_pending_variables(s: &mut SessionState) {
    for (name, v) in query::PENDING_VARIABLES.with(|p| std::mem::take(&mut *p.borrow_mut())) {
        s.set_variable(name, v);
    }
}

fn update_statement(db: &mut Database, s: &mut SessionState, c: &CommandContainer, params: &[Value]) -> R<i64> {
    crate::value::compare_mode::set_current(&db.compare_mode);
    crate::engine::db_settings::set_current(&db.db_settings);
    information_schema::set_old(s.old_information_schema);
    crate::value::codec::set_default_null_ordering(db.default_null_ordering);
    db.current_session = s.id;
    match &c.parsed.statement {
        Statement::NoOperation => Ok(0),
        // Call.update(): the value's getInt(), 0 for NULL (a CALL of a table function is a query here)
        Statement::Call(_) => {
            let r = query::query(db, s, c, params)?;
            match r.rows.first().and_then(|row| row.first()) {
                None | Some(Value::Null) => Ok(0),
                Some(v) => Ok(crate::expression::builtin::get_int(v)? as i64),
            }
        }
        Statement::Query(_) | Statement::Explain { .. } | Statement::Script(_) => {
            Err(DbException::get(message::METHOD_NOT_ALLOWED_FOR_QUERY, &[]))
        }
        Statement::Transaction(kind) => transaction(db, s, kind),
        Statement::RunScript(o) => runscript::run_script(db, s, o),
        Statement::Backup { file } => runscript::backup(db, s, file),
        // PrepareProcedure.update: the statement is prepared now and kept under the name
        Statement::Prepare { name, sql } => {
            let inner = prepare(db, s, sql)?;
            s.procedures.insert(name.clone(), (sql.clone(), inner.is_query(), Vec::new()));
            Ok(0)
        }
        // DeallocateProcedure.update
        Statement::Deallocate { name } => {
            s.procedures.remove(name);
            Ok(0)
        }
        // ExecuteProcedure.update
        Statement::Execute { name, args } => {
            let (inner, values) = execute_procedure(db, s, name, args, params)?;
            update(db, s, &inner, &values)
        }
        // ExecuteImmediate.update
        Statement::ExecuteImmediate(e) => {
            let ex = query::Scope { db, filters: &[], aggregates: None, session: Some(&*s) }.resolve(e)?;
            let v = {
                let filters: Vec<query::Filter> = Vec::new();
                let mut ctx = query::new_ctx(db, s, &filters, params)?;
                query::eval(&mut ctx, &ex)?
            };
            let Some(sql) = (if v.is_null() { None } else { Some(crate::value::ops::string_of(&v)?) }) else {
                return Err(DbException::get(message::INVALID_VALUE_2, &["null", "SQL command"]));
            };
            let inner = prepare(db, s, &sql)?;
            if inner.is_query() {
                return Err(DbException::get(message::SYNTAX_ERROR_2, &[&sql, "<not a query>"]));
            }
            update(db, s, &inner, &[])
        }
        Statement::Set { setting, value } => {
            // Set.update: the value is an expression, a parameter (`SET QUERY_TIMEOUT ?` from
            // JdbcConnection.setQueryTimeout) included
            if let SetValue::Expression(e) = value {
                if query::constant_value(e).is_err() && !params.is_empty() {
                    let v = session_value_with(db, s, e, params)?;
                    return set(db, s, setting, &SetValue::Expression(crate::expression::Expression::Value(v)));
                }
            }
            // `SET @name = ?`
            if let SetValue::Variable(name, e) = value {
                if query::constant_value(e).is_err() && !params.is_empty() {
                    let v = session_value_with(db, s, e, params)?;
                    let value = SetValue::Variable(name.clone(), crate::expression::Expression::Value(v));
                    return set(db, s, setting, &value);
                }
            }
            set(db, s, setting, value)
        }
        Statement::SetIsolation(level) => {
            // SessionLocal.setIsolationLevel: `commit(false)` first, the next statement begins at the new level
            s.commit(db, false)?;
            s.isolation_level = *level;
            Ok(0)
        }
        Statement::Insert(_)
        | Statement::Update(_)
        | Statement::Delete(_)
        | Statement::Merge(_)
        | Statement::MergeUsing(_) => dml::update(db, s, c, params),
        other if !params.is_empty() => {
            // the parameters of a DDL command's sequence options (ALTER SEQUENCE ... RESTART WITH ?)
            let mut st = other.clone();
            let subst = |o: &mut ast::SequenceOptionsDef| {
                for e in
                    [&mut o.start, &mut o.restart, &mut o.increment, &mut o.min_value, &mut o.max_value, &mut o.cache]
                        .into_iter()
                        .flatten()
                {
                    e.walk_mut(&mut |x| {
                        if let crate::expression::Expression::Parameter(i) = x {
                            if let Some(v) = params.get(*i) {
                                *x = crate::expression::Expression::Value(v.clone());
                            }
                        }
                    });
                }
            };
            match &mut st {
                Statement::CreateSequence { options, .. } | Statement::AlterSequence { options, .. } => subst(options),
                Statement::AlterColumn(ast::AlterColumn {
                    kind: ast::AlterColumnKind::Identity { options, .. },
                    ..
                }) => subst(options),
                _ => {}
            }
            ddl::update_with_params(db, s, &st, params)
        }
        other => ddl::update(db, s, other),
    }
}

/// `Prepared.query(maxRows)`.
pub fn query(db: &mut Database, s: &mut SessionState, c: &CommandContainer, params: &[Value]) -> R<LocalResult> {
    check_parameters(c, params)?;
    let started = db.query_statistics.then(Instant::now);
    let r = query_statement(db, s, c, params);
    apply_pending_variables(s);
    if let Ok(result) = &r {
        trace_statistics(db, c, started, result.rows.len() as i64);
    }
    let mut result = r?;
    execute_remaining(db, s, c, params)?;
    // Command.executeQuery: CharPadding.IN_RESULT_SETS wraps the result in ResultWithPaddedStrings
    if db.mode.char_padding == crate::engine::mode::CharPadding::InResultSets {
        pad_char_columns(&mut result);
    }
    Ok(result)
}

/// `ResultWithPaddedStrings.currentRow`: the values of CHAR columns right-padded with spaces to the precision
/// (CHAR without a length is CHAR(1)); a `VARCHAR` value, as H2 uses, so that the spaces stay.
fn pad_char_columns(result: &mut LocalResult) {
    use crate::value::type_info::vt;
    for (i, col) in result.columns.iter().enumerate() {
        if col.type_info.value_type != vt::CHAR {
            continue;
        }
        let precision = col.type_info.get_precision();
        let precision = if precision >= i32::MAX as i64 { 1 } else { precision } as usize;
        for row in &mut result.rows {
            if let Some(Value::Char(text) | Value::Varchar(text)) = row.get(i) {
                let len = text.chars().count();
                if len < precision {
                    let padded = format!("{text}{}", " ".repeat(precision - len));
                    row[i] = Value::Varchar(padded);
                }
            }
        }
    }
}

fn query_statement(db: &mut Database, s: &mut SessionState, c: &CommandContainer, params: &[Value]) -> R<LocalResult> {
    crate::value::compare_mode::set_current(&db.compare_mode);
    crate::engine::db_settings::set_current(&db.db_settings);
    information_schema::set_old(s.old_information_schema);
    crate::value::codec::set_default_null_ordering(db.default_null_ordering);
    db.current_session = s.id;
    if !c.is_query() {
        return Err(DbException::get(message::METHOD_ONLY_ALLOWED_FOR_QUERY, &[]));
    }
    if let Statement::Script(o) = &c.parsed.statement {
        return script::script(db, s, o);
    }
    // ExecuteProcedure.query
    if let Statement::Execute { name, args } = &c.parsed.statement {
        let (inner, values) = execute_procedure(db, s, name, args, params)?;
        return query(db, s, &inner, &values);
    }
    query::query(db, s, c, params)
}

/// `TransactionCommand.update()`.
fn transaction(db: &mut Database, s: &mut SessionState, kind: &TransactionKind) -> R<i64> {
    match kind {
        TransactionKind::SetAutocommit(b) => s.auto_commit = *b,
        TransactionKind::Begin => s.begin(),
        TransactionKind::Commit => s.commit(db, false)?,
        TransactionKind::Rollback => s.rollback(db)?,
        TransactionKind::Savepoint(name) => {
            let sp = s.set_savepoint(db)?;
            s.savepoints.insert(name.clone(), sp);
        }
        TransactionKind::RollbackToSavepoint(name) => {
            let Some(&sp) = s.savepoints.get(name) else {
                return Err(DbException::get(message::SAVEPOINT_IS_INVALID_1, &[name]));
            };
            s.rollback_to(db, Some(sp))?;
        }
        TransactionKind::PrepareCommit(name) => s.prepare_commit(db, name)?,
        TransactionKind::CommitTransaction(name) => s.set_prepared_transaction(db, name, true)?,
        TransactionKind::RollbackTransaction(name) => s.set_prepared_transaction(db, name, false)?,
        TransactionKind::Checkpoint => {
            db.store.store_mut().commit().map_err(crate::engine::database::store_error)?;
        }
        TransactionKind::Shutdown(mode) => {
            if *mode != ShutdownMode::Immediately {
                s.commit(db, false)?;
            }
            rights::check_admin(db, s)?;
            // throttle, to allow testing concurrent execution of shutdown and query
            s.throttle.throttle();
            // db.setExclusiveSession(session, true) (no session holds h2-rs's databases exclusively), then
            // setCompactMode, setCloseDelay(0) and session.close(); the database closes when the command is over
            db.close_sessions_except(s.id)?;
            // the sessions parked in a lock wait end their statements first, on their own threads, for up to
            // 2 x LOCK_TIMEOUT (Database.closeAllSessionsExcept)
            let sleep = Duration::from_millis((db.lock_timeout / 10).max(1) as u64);
            let timeout = Duration::from_millis(db.lock_timeout.max(0) as u64 * 2);
            let start = Instant::now();
            while db.suspended_sessions_left() > 0 && start.elapsed() <= timeout {
                crate::engine::shared::offer(db, sleep);
            }
            db.close_suspended_sessions()?;
            db.shutdown = Some(*mode);
            db.close_delay = 0;
            s.close(db)?;
        }
    }
    Ok(0)
}

/// `Set.update()` for the settings the corpus uses.
fn set(db: &mut Database, s: &mut SessionState, setting: &str, value: &SetValue) -> R<i64> {
    let int_value = |v: &SetValue| -> R<i32> {
        match v {
            SetValue::Expression(e) => match query::constant_value(e)? {
                Value::Integer(i) => Ok(i),
                Value::Bigint(i) => Ok(i as i32),
                // ValueStringBase.getInt: Integer.parseInt(value.trim()), the error quoting the value as it is
                Value::Varchar(v) | Value::Char(v) | Value::VarcharIgnorecase(v) => {
                    v.trim().parse::<i32>().map_err(|_| DbException::get(message::DATA_CONVERSION_ERROR_1, &[&v]))
                }
                other => crate::value::ops::get_long(&other).map(|x| x as i32),
            },
            SetValue::Int(i) => Ok(*i),
            _ => Err(DbException::internal("setting value")),
        }
    };
    match setting {
        // Set.update, SetTypes.VARIABLE: SessionLocal.setVariable (a NULL value removes the variable)
        "@" => {
            if let SetValue::Variable(name, e) = value {
                let v = session_value(db, s, e)?;
                s.set_variable(name.clone(), v);
            }
        }
        "NON_KEYWORDS" => {
            if let SetValue::Strings(list) = value {
                s.non_keywords = token::non_keyword_types(list);
            }
        }
        "TRACE_LEVEL_FILE" | "TRACE_LEVEL_SYSTEM_OUT" => {
            int_value(value)?;
        }
        // Set CREATE_BUILD: only while the database starts (SYS replay)
        "CREATE_BUILD" => {
            if db.starting {
                let v = int_value(value)?;
                add_or_update_setting(db, s, "CREATE_BUILD", v)?;
            }
        }
        // Set.update TRACE_MAX_FILE_SIZE: stored as given (in MB); h2-rs keeps no trace file for the size to bound
        "TRACE_MAX_FILE_SIZE" => {
            let v = int_value(value)?;
            if v < 0 {
                return Err(DbException::get_invalid_value("TRACE_MAX_FILE_SIZE", &v.to_string()));
            }
            add_or_update_setting(db, s, "TRACE_MAX_FILE_SIZE", v)?;
        }
        // Set.update CACHE_SIZE: checked and stored (`Database.setCacheSize` sizes the page cache of H2's store; h2-rs's
        // MVStore keeps its own chunk cache and reads no setting)
        "CACHE_SIZE" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            if v < 0 {
                return Err(DbException::get_invalid_value("CACHE_SIZE", &v.to_string()));
            }
            add_or_update_setting(db, s, "CACHE_SIZE", v)?;
        }
        // Set.update WRITE_DELAY: Database.setWriteDelay (the MVStore's auto-commit delay) and the persisted setting;
        // 0 makes every commit write the store, as it does without a background writer
        "WRITE_DELAY" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            if v < 0 {
                return Err(DbException::get_invalid_value("WRITE_DELAY", &v.to_string()));
            }
            db.set_write_delay(v);
            add_or_update_setting(db, s, "WRITE_DELAY", v)?;
        }
        // Set.update RETENTION_TIME: `Database.setRetentionTime` (the store keeps unused chunks that long, in ms) and
        // the persisted setting
        "RETENTION_TIME" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            if v < 0 {
                return Err(DbException::get_invalid_value("RETENTION_TIME", &v.to_string()));
            }
            db.set_retention_time(v);
            add_or_update_setting(db, s, "RETENTION_TIME", v)?;
        }
        // Set.update MAX_LOG_SIZE: validated and ignored (the MVStore has no transaction log file)
        "MAX_LOG_SIZE" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            if v < 0 {
                return Err(DbException::get_invalid_value("MAX_LOG_SIZE", &v.to_string()));
            }
        }
        // Set.update MAX_MEMORY_ROWS: stored; the batch size of CREATE INDEX on a table with rows (results stay in memory)
        "MAX_MEMORY_ROWS" => {
            let v = int_value(value)?;
            if v < 0 {
                return Err(DbException::get_invalid_value("MAX_MEMORY_ROWS", &v.to_string()));
            }
            db.max_memory_rows = v;
            add_or_update_setting(db, s, "MAX_MEMORY_ROWS", v)?;
        }
        // Set.update MAX_MEMORY_UNDO: validated and stored; the MVStore has no undo log to bound
        "MAX_MEMORY_UNDO" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            if v < 0 {
                return Err(DbException::get_invalid_value("MAX_MEMORY_UNDO", &v.to_string()));
            }
            add_or_update_setting(db, s, "MAX_MEMORY_UNDO", v)?;
        }
        // Set.update OPTIMIZE_REUSE_RESULTS: Database.setOptimizeReuseResults, not persistent
        "OPTIMIZE_REUSE_RESULTS" => {
            rights::check_admin(db, s)?;
            db.optimize_reuse_results = int_value(value)? != 0;
        }
        // Set.update MAX_OPERATION_MEMORY: Database.setMaxOperationMemory, not persistent; h2-rs buffers no large
        // update or delete to disk, so the value is validated and nothing else changes
        "MAX_OPERATION_MEMORY" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            if v < 0 {
                return Err(DbException::get_invalid_value("MAX_OPERATION_MEMORY", &v.to_string()));
            }
        }
        // Set.update EXCLUSIVE: 0 gives the database back, 1 takes it for this session (the others' statements wait
        // and no session can open), 2 also closes the other sessions
        "EXCLUSIVE" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            let held = match v {
                0 => db.unset_exclusive_session(s.id),
                1 => db.set_exclusive_session(s.id, false)?,
                2 => {
                    let held = db.set_exclusive_session(s.id, true)?;
                    if held {
                        // Database.closeAllSessionsExcept: the sessions parked in a lock wait end their statements
                        // on their own threads, for up to 2 x LOCK_TIMEOUT
                        let sleep = Duration::from_millis((db.lock_timeout / 10).max(1) as u64);
                        let timeout = Duration::from_millis(db.lock_timeout.max(0) as u64 * 2);
                        let start = Instant::now();
                        while db.suspended_sessions_left() > 0 && start.elapsed() <= timeout {
                            crate::engine::shared::offer(db, sleep);
                        }
                        db.close_suspended_sessions()?;
                    }
                    held
                }
                _ => return Err(DbException::get_invalid_value("EXCLUSIVE", &v.to_string())),
            };
            if !held {
                return Err(DbException::get(message::DATABASE_IS_IN_EXCLUSIVE_MODE, &[]));
            }
        }
        // Set.update MAX_LENGTH_INPLACE_LOB: Database.setMaxLengthInplaceLob and the persisted setting; h2-rs has no
        // inline/out-of-line LOB split to tune, so only the setting is stored
        "MAX_LENGTH_INPLACE_LOB" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            if v < 0 {
                return Err(DbException::get_invalid_value("MAX_LENGTH_INPLACE_LOB", &v.to_string()));
            }
            add_or_update_setting(db, s, "MAX_LENGTH_INPLACE_LOB", v)?;
        }
        // Set.update DEFAULT_TABLE_TYPE: Database.setDefaultTableType (0 CACHED, 1 MEMORY) and the persisted setting
        "DEFAULT_TABLE_TYPE" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            db.default_table_type = v;
            add_or_update_setting(db, s, "DEFAULT_TABLE_TYPE", v)?;
        }
        // Set.update ALLOW_LITERALS: Database.setAllowLiterals and the persisted setting
        "ALLOW_LITERALS" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            if !(0..=2).contains(&v) {
                return Err(DbException::get_invalid_value("ALLOW_LITERALS", &v.to_string()));
            }
            db.allow_literals = v;
            add_or_update_setting(db, s, "ALLOW_LITERALS", v)?;
        }
        // Set.update QUERY_STATISTICS: Database.setQueryStatistics (off drops the collected data)
        "QUERY_STATISTICS" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            if !(0..=1).contains(&v) {
                return Err(DbException::get_invalid_value("QUERY_STATISTICS", &v.to_string()));
            }
            db.query_statistics = v == 1;
            if v == 0 {
                db.query_statistics_data = None;
            }
        }
        // Set.update QUERY_STATISTICS_MAX_ENTRIES
        "QUERY_STATISTICS_MAX_ENTRIES" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            if v < 1 {
                return Err(DbException::get_invalid_value("QUERY_STATISTICS_MAX_ENTRIES", &v.to_string()));
            }
            db.query_statistics_max_entries = v;
            if let Some(d) = &mut db.query_statistics_data {
                d.set_max_query_entries(v);
            }
        }
        "DB_CLOSE_DELAY" => {
            let v = int_value(value)?;
            db.close_delay = v;
            add_or_update_setting(db, s, "DB_CLOSE_DELAY", v)?;
        }
        "LOCK_TIMEOUT" => s.lock_timeout = int_value(value)?,
        // Set.update THROTTLE: SessionLocal.setThrottle
        "THROTTLE" => {
            let v = int_value(value)?;
            if v < 0 {
                return Err(DbException::get_invalid_value("THROTTLE", &v.to_string()));
            }
            s.throttle.set(v);
        }
        // Set.update QUERY_TIMEOUT: SessionLocal.setQueryTimeout (at most MAX_QUERY_TIMEOUT when that is set)
        "QUERY_TIMEOUT" => {
            let mut v = int_value(value)?;
            if v < 0 {
                return Err(DbException::get_invalid_value("QUERY_TIMEOUT", &v.to_string()));
            }
            let max = db.db_settings.max_query_timeout;
            if max != 0 && (max < v || v == 0) {
                v = max;
            }
            s.query_timeout = v;
        }
        // Set.update IGNORE_CATALOGS
        "IGNORE_CATALOGS" => {
            rights::check_admin(db, s)?;
            let v = int_value(value)?;
            db.ignore_catalogs = v == 1;
            add_or_update_setting(db, s, "IGNORE_CATALOGS", v)?;
        }
        // Set.update LAZY_QUERY_EXECUTION: 0 or 1, per session
        "LAZY_QUERY_EXECUTION" => {
            let v = int_value(value)?;
            if v != 0 && v != 1 {
                return Err(DbException::get_invalid_value("LAZY_QUERY_EXECUTION", &v.to_string()));
            }
            s.lazy_query_execution = v == 1;
        }
        "VARIABLE_BINARY" => {
            if let SetValue::Expression(e) = value {
                s.variable_binary = crate::value::ops::get_boolean(&query::constant_value(e)?)?.unwrap_or(false);
            }
        }
        // Database.setLockMode: 0 (off) or 3 (read committed; 1 and 2 become 3)
        "LOCK_MODE" => {
            let v = int_value(value)?;
            if !(0..=3).contains(&v) {
                return Err(DbException::get_invalid_value("lock mode", &v.to_string()));
            }
            add_or_update_setting(db, s, "LOCK_MODE", v)?;
        }
        // Set.update REFERENTIAL_INTEGRITY
        "REFERENTIAL_INTEGRITY" => {
            let v = match value {
                SetValue::Expression(e) => match query::constant_value(e)? {
                    Value::Boolean(b) => b as i32,
                    other => crate::value::ops::get_long(&other)? as i32,
                },
                _ => 1,
            };
            if !(0..=1).contains(&v) {
                return Err(DbException::get_invalid_value("REFERENTIAL_INTEGRITY", &v.to_string()));
            }
            db.referential_integrity = v == 1;
        }
        // Set.update BUILTIN_ALIAS_OVERRIDE (not persisted)
        "BUILTIN_ALIAS_OVERRIDE" => {
            let v = int_value(value)?;
            if v != 0 && v != 1 {
                return Err(DbException::get_invalid_value("BUILTIN_ALIAS_OVERRIDE", &v.to_string()));
            }
            db.allow_builtin_alias_override = v == 1;
        }
        // Set.update COLLATION
        "COLLATION" => {
            let SetValue::Collation(name, strength) = value else {
                return Err(DbException::internal("SET COLLATION value"));
            };
            use crate::value::compare_mode as cm;
            let mut text = name.clone();
            let mode = if name == "OFF" {
                cm::CompareMode::off()
            } else {
                text.push_str(" STRENGTH ");
                text.push_str(match *strength {
                    cm::IDENTICAL => "IDENTICAL",
                    cm::PRIMARY => "PRIMARY",
                    cm::SECONDARY => "SECONDARY",
                    _ => "TERTIARY",
                });
                cm::CompareMode::get_instance(name, *strength)?
            };
            if !db.compare_mode.same_as(&mode) {
                if let Some(table) = first_user_table(db) {
                    return Err(DbException::get(
                        message::COLLATION_CHANGE_WITH_DATA_TABLE_1,
                        &[&view::trace_sql(db, table)],
                    ));
                }
                add_or_update_string_setting(db, s, "COLLATION", &text)?;
                db.compare_mode = mode;
                cm::set_current(&db.compare_mode);
            }
        }
        // Set.update IGNORECASE
        "IGNORECASE" => {
            let v = int_value(value)?;
            db.ignore_case = v == 1;
            add_or_update_setting(db, s, "IGNORECASE", v)?;
        }
        "TRUNCATE_LARGE_LENGTH" => {
            if let SetValue::Expression(e) = value {
                s.truncate_large_length = crate::value::ops::get_boolean(&query::constant_value(e)?)?.unwrap_or(false);
            }
        }
        "DEFAULT_NULL_ORDERING" => {
            let SetValue::String(name) = value else {
                return Err(DbException::internal("DEFAULT_NULL_ORDERING value"));
            };
            let v = match crate::util::string_utils::to_upper_english(name).as_str() {
                "LOW" => 0,
                "HIGH" => 1,
                "FIRST" => 2,
                "LAST" => 3,
                _ => return Err(DbException::get_invalid_value("DEFAULT_NULL_ORDERING", name)),
            };
            db.default_null_ordering = v;
            crate::value::codec::set_default_null_ordering(v);
        }
        "SCHEMA_SEARCH_PATH" => {
            if let SetValue::Strings(list) = value {
                s.schema_search_path = if list.is_empty() { None } else { Some(list.clone()) };
                s.modification_id += 1;
            }
        }
        "SCHEMA" => {
            if let SetValue::Expression(e) = value {
                let name = session_value(db, s, e)?.get_string().unwrap_or_default();
                if name != information_schema::schema_name() {
                    db.schema(&name)?;
                }
                s.current_schema = name;
                s.modification_id += 1;
            }
        }
        "CATALOG" => {
            // Set.update, SetTypes.CATALOG: only the database's own name (equalsIdentifiers; the
            // CASE_INSENSITIVE_IDENTIFIERS setting is not ported) is accepted; the message names `stringValue`, null
            if let SetValue::Expression(e) = value {
                let v = session_value(db, s, e)?;
                let ok = v.get_string().is_some_and(|name| name == db.short_name || name.trim() == db.short_name);
                if !ok {
                    return Err(DbException::get_opt(message::DATABASE_NOT_FOUND_1, &[None]));
                }
            }
        }
        "MODE" => {
            // Set.update, SetTypes.MODE (the script sessions are admins; the admin check is not ported)
            let SetValue::String(name) = value else { return Err(DbException::internal("SET MODE value")) };
            let mode = crate::engine::mode::Mode::get_instance(name)
                .ok_or_else(|| DbException::get(message::UNKNOWN_MODE_1, &[name]))?;
            db.mode = mode;
            db.remote_settings_id += 1;
        }
        "TIME ZONE" => {
            use crate::util::date_time::{TimeZoneProvider, default_time_zone};
            let tz = match value {
                SetValue::Expression(e) => {
                    let v = query::constant_value(e)?;
                    let invalid =
                        |v: &Value| DbException::get_invalid_value("TIME ZONE", &crate::value::ops::get_trace_sql(v));
                    match &v {
                        Value::Null => return Err(invalid(&v)),
                        Value::Varchar(t) | Value::Char(t) | Value::VarcharIgnorecase(t) => {
                            TimeZoneProvider::of_id(t).map_err(|_| DbException::get_invalid_value("TIME ZONE", t))?
                        }
                        // Set.parseTimeZone: an interval is a fixed offset
                        _ => TimeZoneProvider::Simple(crate::expression::builtin::parse_interval_offset(&v)?),
                    }
                }
                _ => default_time_zone(),
            };
            s.set_time_zone(tz);
        }
        other => return Err(DbException::unsupported(&format!("SET {other}"))),
    }
    // Set.update: "query caches might be affected as well, for example when changing the compatibility mode"
    db.next_modification_meta_id();
    Ok(0)
}

/// `expression.optimize(session).getValue(session)` of a SET command's value.
pub(crate) fn session_value(db: &mut Database, s: &mut SessionState, e: &crate::expression::Expression) -> R<Value> {
    session_value_with(db, s, e, &[])
}

/// [`session_value`] with the command's parameter values.
/// `ExecuteProcedure.setParameters`: the procedure's statement and the argument values, by parameter index.
fn execute_procedure(
    db: &mut Database,
    s: &mut SessionState,
    name: &str,
    args: &[crate::expression::Expression],
    params: &[Value],
) -> R<(CommandContainer, Vec<Value>)> {
    let Some((sql, _, mut last)) = s.procedures.get(name).cloned() else {
        return Err(DbException::get(message::FUNCTION_ALIAS_NOT_FOUND_1, &[name]));
    };
    let inner = prepare(db, s, &sql)?;
    let n = inner.parameter_count();
    last.resize(n, None);
    for (i, e) in args.iter().take(n).enumerate() {
        last[i] = Some(session_value_with(db, s, e, params)?);
    }
    if let Some(p) = s.procedures.get_mut(name) {
        p.2 = last.clone();
    }
    // a parameter nothing has set yet stays unset (Prepared.checkParameters)
    let values: Vec<Value> = last.into_iter().map_while(|v| v).collect();
    Ok((inner, values))
}

fn session_value_with(
    db: &mut Database,
    s: &mut SessionState,
    e: &crate::expression::Expression,
    params: &[Value],
) -> R<Value> {
    if let Ok(v) = query::constant_value(e) {
        return Ok(v);
    }
    let ex = query::Scope { db, filters: &[], aggregates: None, session: Some(&*s) }.resolve(e)?;
    let filters: Vec<query::Filter> = Vec::new();
    let mut ctx = query::new_ctx(db, s, &filters, params)?;
    query::eval(&mut ctx, &ex)
}

/// `Database.getFirstUserTable()`: the first table or view of a user or system schema, by schema and name.
fn first_user_table(db: &Database) -> Option<crate::engine::database::ObjectRef> {
    use crate::engine::database::ObjectRef;
    let mut found: Vec<(&str, &str, ObjectRef)> = Vec::new();
    for t in db.tables.values() {
        found.push((&t.schema, &t.name, ObjectRef::Table(t.id)));
    }
    for v in db.views.values() {
        found.push((&v.schema, &v.name, ObjectRef::View(v.id)));
    }
    found.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    found.into_iter().next().map(|x| x.2)
}

/// `Set.addOrUpdateSetting(session, name, s, v)` with a string value.
fn add_or_update_string_setting(db: &mut Database, s: &mut SessionState, name: &str, v: &str) -> R<()> {
    let t = s.transaction(db)?;
    if let Some(setting) = db.settings.get_mut(name) {
        if setting.string_value.as_deref() == Some(v) {
            return Ok(());
        }
        setting.string_value = Some(v.to_string());
        let id = setting.id;
        db.update_meta(t, crate::engine::database::ObjectRef::Setting(id))?;
    } else {
        let id = db.object_id();
        db.settings.insert(
            name.to_string(),
            crate::schema::Setting { id, name: name.to_string(), int_value: 0, string_value: Some(v.to_string()) },
        );
        db.add_meta(t, crate::engine::database::ObjectRef::Setting(id))?;
    }
    Ok(())
}

/// `Set.addOrUpdateSetting(session, name, s, v)`.
fn add_or_update_setting(db: &mut Database, s: &mut SessionState, name: &str, v: i32) -> R<()> {
    // Set.addOrUpdateSetting: a read only database keeps its settings
    if db.is_read_only() {
        return Ok(());
    }
    let t = s.transaction(db)?;
    if let Some(setting) = db.settings.get_mut(name) {
        setting.int_value = v;
        let id = setting.id;
        db.update_meta(t, crate::engine::database::ObjectRef::Setting(id))?;
    } else {
        let id = db.object_id();
        db.settings.insert(
            name.to_string(),
            crate::schema::Setting { id, name: name.to_string(), int_value: v, string_value: None },
        );
        db.add_meta(t, crate::engine::database::ObjectRef::Setting(id))?;
    }
    Ok(())
}

/// Syntax-only parse of one statement (the corpus coverage's "parsed").
pub fn parse_check(sql: &str) -> Result<(), crate::message::DbException> {
    parser::parse_check(sql).map(|_| ())
}
