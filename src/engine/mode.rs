//! `org.h2.engine.Mode`: the compatibility modes and their flags.
//!
//! Every flag of upstream's `Mode` is kept, with upstream's per-mode values, so that a feature reading one finds it
//! already there. The data types a mode adds by name (`typeByNameMap`) are kept as names with the value type, the
//! precision and the scale of the `DataType` upstream registers.

use std::sync::LazyLock;

use crate::value::type_info::vt;

/// `Mode.ModeEnum`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeEnum {
    Regular,
    Strict,
    Legacy,
    Db2,
    Derby,
    MariaDb,
    MsSqlServer,
    HsqlDb,
    MySql,
    Oracle,
    PostgreSql,
}

impl ModeEnum {
    /// `ModeEnum.name()`.
    pub fn name(self) -> &'static str {
        match self {
            ModeEnum::Regular => "REGULAR",
            ModeEnum::Strict => "STRICT",
            ModeEnum::Legacy => "LEGACY",
            ModeEnum::Db2 => "DB2",
            ModeEnum::Derby => "Derby",
            ModeEnum::MariaDb => "MariaDB",
            ModeEnum::MsSqlServer => "MSSQLServer",
            ModeEnum::HsqlDb => "HSQLDB",
            ModeEnum::MySql => "MySQL",
            ModeEnum::Oracle => "Oracle",
            ModeEnum::PostgreSql => "PostgreSQL",
        }
    }
}

/// `Mode.ExpressionNames`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpressionNames {
    OptimizedSql,
    OriginalSql,
    Empty,
    Number,
    CNumber,
    PostgresqlStyle,
}

/// `Mode.ViewExpressionNames`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewExpressionNames {
    AsIs,
    Exception,
    MysqlStyle,
}

/// `Mode.CharPadding`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CharPadding {
    Always,
    InResultSets,
    Never,
}

/// `NullsDistinct` as a mode default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeNullsDistinct {
    Distinct,
    AllDistinct,
    NotDistinct,
}

/// A data type a mode adds by name (`typeByNameMap`): value type, precision, scale, `specialPrecisionScale`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeDataType {
    pub value_type: i32,
    pub precision: i64,
    pub scale: i32,
    pub special_precision_scale: bool,
}

/// `org.h2.engine.Mode`.
#[derive(Clone, Debug)]
pub struct Mode {
    pub mode_enum: ModeEnum,
    pub alias_column_name: bool,
    pub convert_only_to_smaller_scale: bool,
    pub index_definition_in_create_table: bool,
    pub square_bracket_quoted_names: bool,
    pub system_columns: bool,
    pub nulls_distinct: ModeNullsDistinct,
    pub treat_empty_strings_as_null: bool,
    pub greatest_least_ignore_nulls: bool,
    pub sys_dummy1: bool,
    pub allow_plus_for_string_concat: bool,
    pub log_is_log_base10: bool,
    pub swap_log_function_parameters: bool,
    pub regexp_replace_backslash_references: bool,
    pub swap_convert_function_parameters: bool,
    pub isolation_level_in_select_or_insert_statement: bool,
    pub on_duplicate_key_update: bool,
    pub replace_into: bool,
    pub insert_on_conflict: bool,
    /// `supportedClientInfoPropertiesRegEx` as its pattern (`None`: no client info properties).
    pub supported_client_info_properties_reg_ex: Option<&'static str>,
    pub support_pound_symbol_for_column_names: bool,
    pub allow_empty_in_predicate: bool,
    pub char_padding: CharPadding,
    pub allow_db2_timestamp_format: bool,
    pub discard_with_table_hints: bool,
    pub date_time_value_within_transaction: bool,
    pub zero_ex_literals_are_binary_strings: bool,
    pub allow_unrelated_order_by_expressions_in_distinct_queries: bool,
    pub alter_table_extensions_my_sql: bool,
    pub alter_table_modify_column: bool,
    pub alter_table_modify_column_preserve_nullability: bool,
    pub my_sql_table_options: bool,
    pub delete_identifier_from: bool,
    pub truncate_table_restart_identity: bool,
    pub decimal_sequences: bool,
    pub allow_empty_schema_values_as_default_schema: bool,
    pub all_numeric_types_have_precision: bool,
    pub for_bit_data: bool,
    pub char_and_byte_length_units: bool,
    pub nextval_and_currval_pseudo_columns: bool,
    pub next_value_returns_different_values: bool,
    pub update_sequence_on_manual_identity_insertion: bool,
    pub take_inserted_identity: bool,
    pub take_generated_sequence_value: bool,
    pub identity_columns_have_default_on_null: bool,
    pub merge_where: bool,
    pub allow_using_from_clause_in_update_statement: bool,
    pub create_unique_constraint_for_referenced_columns: bool,
    pub expression_names: ExpressionNames,
    pub view_expression_names: ViewExpressionNames,
    pub top_in_select: bool,
    pub top_in_dml: bool,
    pub limit: bool,
    pub minus_is_except: bool,
    pub identity_data_type: bool,
    pub serial_data_types: bool,
    pub identity_clause: bool,
    pub auto_increment_clause: bool,
    pub date_is_timestamp0: bool,
    pub numeric_is_decfloat: bool,
    pub disallowed_types: &'static [&'static str],
    pub type_by_name_map: Vec<(&'static str, ModeDataType)>,
    pub group_by_column_index: bool,
    pub numeric_with_boolean_comparison: bool,
    pub accepts_comma_as_json_key_value_separator: bool,
}

const DB2_CLIENT_INFO: &str = "ApplicationName|ClientAccountingInformation|ClientUser|ClientCorrelationToken";

impl Mode {
    /// `new Mode(modeEnum)`: every flag at its field initializer.
    fn new(mode_enum: ModeEnum) -> Mode {
        Mode {
            mode_enum,
            alias_column_name: false,
            convert_only_to_smaller_scale: false,
            index_definition_in_create_table: false,
            square_bracket_quoted_names: false,
            system_columns: false,
            nulls_distinct: ModeNullsDistinct::Distinct,
            treat_empty_strings_as_null: false,
            greatest_least_ignore_nulls: false,
            sys_dummy1: false,
            allow_plus_for_string_concat: false,
            log_is_log_base10: false,
            swap_log_function_parameters: false,
            regexp_replace_backslash_references: false,
            swap_convert_function_parameters: false,
            isolation_level_in_select_or_insert_statement: false,
            on_duplicate_key_update: false,
            replace_into: false,
            insert_on_conflict: false,
            supported_client_info_properties_reg_ex: None,
            support_pound_symbol_for_column_names: false,
            allow_empty_in_predicate: false,
            char_padding: CharPadding::Always,
            allow_db2_timestamp_format: false,
            discard_with_table_hints: false,
            date_time_value_within_transaction: false,
            zero_ex_literals_are_binary_strings: false,
            allow_unrelated_order_by_expressions_in_distinct_queries: false,
            alter_table_extensions_my_sql: false,
            alter_table_modify_column: false,
            alter_table_modify_column_preserve_nullability: false,
            my_sql_table_options: false,
            delete_identifier_from: false,
            truncate_table_restart_identity: false,
            decimal_sequences: false,
            allow_empty_schema_values_as_default_schema: false,
            all_numeric_types_have_precision: false,
            for_bit_data: false,
            char_and_byte_length_units: false,
            nextval_and_currval_pseudo_columns: false,
            next_value_returns_different_values: false,
            update_sequence_on_manual_identity_insertion: false,
            take_inserted_identity: false,
            take_generated_sequence_value: false,
            identity_columns_have_default_on_null: false,
            merge_where: false,
            allow_using_from_clause_in_update_statement: false,
            create_unique_constraint_for_referenced_columns: false,
            expression_names: ExpressionNames::OptimizedSql,
            view_expression_names: ViewExpressionNames::AsIs,
            top_in_select: false,
            top_in_dml: false,
            limit: false,
            minus_is_except: false,
            identity_data_type: false,
            serial_data_types: false,
            identity_clause: false,
            auto_increment_clause: false,
            date_is_timestamp0: false,
            numeric_is_decfloat: false,
            disallowed_types: &[],
            type_by_name_map: Vec::new(),
            group_by_column_index: false,
            numeric_with_boolean_comparison: false,
            accepts_comma_as_json_key_value_separator: false,
        }
    }

    /// `getName()`.
    pub fn name(&self) -> &'static str {
        self.mode_enum.name()
    }

    /// `Mode.getInstance(name)`: case-insensitive.
    pub fn get_instance(name: &str) -> Option<&'static Mode> {
        let upper = name.to_uppercase();
        MODES.iter().find(|m| m.name().to_uppercase() == upper)
    }

    /// `Mode.getRegular()`.
    pub fn regular() -> &'static Mode {
        &MODES[0]
    }

    /// The tokenizer's view of this mode.
    pub fn tokenizer_mode(&self) -> crate::command::tokenizer::TokenizerMode {
        crate::command::tokenizer::TokenizerMode {
            support_pound_symbol_for_column_names: self.support_pound_symbol_for_column_names,
            zero_ex_literals_are_binary_strings: self.zero_ex_literals_are_binary_strings,
            square_bracket_quoted_names: self.square_bracket_quoted_names,
            limit: self.limit,
            minus_is_except: self.minus_is_except,
        }
    }
}

fn numeric(precision: i64, scale: i32) -> ModeDataType {
    ModeDataType { value_type: vt::NUMERIC, precision, scale, special_precision_scale: true }
}

fn of(value_type: i32) -> ModeDataType {
    ModeDataType { value_type, precision: -1, scale: -1, special_precision_scale: false }
}

/// The static initializer of `Mode`, in upstream's order (REGULAR first).
static MODES: LazyLock<Vec<Mode>> = LazyLock::new(|| {
    let mut modes = Vec::new();

    let mut mode = Mode::new(ModeEnum::Regular);
    mode.allow_empty_in_predicate = true;
    mode.date_time_value_within_transaction = true;
    mode.top_in_select = true;
    mode.limit = true;
    mode.minus_is_except = true;
    mode.identity_data_type = true;
    mode.serial_data_types = true;
    mode.auto_increment_clause = true;
    modes.push(mode);

    let mut mode = Mode::new(ModeEnum::Strict);
    mode.date_time_value_within_transaction = true;
    modes.push(mode);

    let mut mode = Mode::new(ModeEnum::Legacy);
    // Features of REGULAR mode
    mode.allow_empty_in_predicate = true;
    mode.date_time_value_within_transaction = true;
    mode.top_in_select = true;
    mode.limit = true;
    mode.minus_is_except = true;
    mode.identity_data_type = true;
    mode.serial_data_types = true;
    mode.auto_increment_clause = true;
    // Legacy identity and sequence features
    mode.identity_clause = true;
    mode.update_sequence_on_manual_identity_insertion = true;
    mode.take_inserted_identity = true;
    mode.identity_columns_have_default_on_null = true;
    mode.nextval_and_currval_pseudo_columns = true;
    // Legacy DML features
    mode.top_in_dml = true;
    mode.merge_where = true;
    // Legacy DDL features
    mode.create_unique_constraint_for_referenced_columns = true;
    mode.numeric_with_boolean_comparison = true;
    mode.greatest_least_ignore_nulls = true;
    modes.push(mode);

    let mut mode = Mode::new(ModeEnum::Db2);
    mode.alias_column_name = true;
    mode.sys_dummy1 = true;
    mode.isolation_level_in_select_or_insert_statement = true;
    mode.supported_client_info_properties_reg_ex = Some(DB2_CLIENT_INFO);
    mode.allow_db2_timestamp_format = true;
    mode.for_bit_data = true;
    mode.take_inserted_identity = true;
    mode.nextval_and_currval_pseudo_columns = true;
    mode.expression_names = ExpressionNames::Number;
    mode.view_expression_names = ViewExpressionNames::Exception;
    mode.limit = true;
    mode.minus_is_except = true;
    mode.numeric_with_boolean_comparison = true;
    modes.push(mode);

    let mut mode = Mode::new(ModeEnum::Derby);
    mode.alias_column_name = true;
    mode.nulls_distinct = ModeNullsDistinct::NotDistinct;
    mode.sys_dummy1 = true;
    mode.isolation_level_in_select_or_insert_statement = true;
    mode.supported_client_info_properties_reg_ex = None;
    mode.for_bit_data = true;
    mode.take_inserted_identity = true;
    mode.expression_names = ExpressionNames::Number;
    mode.view_expression_names = ViewExpressionNames::Exception;
    modes.push(mode);

    let mut mode = Mode::new(ModeEnum::HsqlDb);
    mode.allow_plus_for_string_concat = true;
    mode.identity_columns_have_default_on_null = true;
    mode.supported_client_info_properties_reg_ex = None;
    mode.expression_names = ExpressionNames::CNumber;
    mode.top_in_select = true;
    mode.limit = true;
    mode.minus_is_except = true;
    mode.numeric_with_boolean_comparison = true;
    modes.push(mode);

    let mut mode = Mode::new(ModeEnum::MsSqlServer);
    mode.alias_column_name = true;
    mode.square_bracket_quoted_names = true;
    mode.nulls_distinct = ModeNullsDistinct::NotDistinct;
    mode.greatest_least_ignore_nulls = true;
    mode.allow_plus_for_string_concat = true;
    mode.swap_log_function_parameters = true;
    mode.swap_convert_function_parameters = true;
    mode.support_pound_symbol_for_column_names = true;
    mode.discard_with_table_hints = true;
    mode.supported_client_info_properties_reg_ex = None;
    mode.zero_ex_literals_are_binary_strings = true;
    mode.truncate_table_restart_identity = true;
    mode.take_inserted_identity = true;
    mode.type_by_name_map.push(("MONEY", numeric(19, 4)));
    mode.type_by_name_map.push(("SMALLMONEY", numeric(10, 4)));
    mode.type_by_name_map.push(("UNIQUEIDENTIFIER", of(vt::UUID)));
    mode.allow_empty_schema_values_as_default_schema = true;
    mode.expression_names = ExpressionNames::Empty;
    mode.view_expression_names = ViewExpressionNames::Exception;
    mode.top_in_select = true;
    mode.top_in_dml = true;
    mode.identity_clause = true;
    mode.numeric_with_boolean_comparison = true;
    modes.push(mode);

    for e in [ModeEnum::MariaDb, ModeEnum::MySql] {
        let mut mode = Mode::new(e);
        mode.index_definition_in_create_table = true;
        mode.regexp_replace_backslash_references = true;
        mode.on_duplicate_key_update = true;
        mode.replace_into = true;
        mode.char_padding = CharPadding::Never;
        mode.supported_client_info_properties_reg_ex = Some(".*");
        mode.zero_ex_literals_are_binary_strings = true;
        mode.allow_unrelated_order_by_expressions_in_distinct_queries = true;
        mode.alter_table_extensions_my_sql = true;
        mode.alter_table_modify_column = true;
        mode.my_sql_table_options = true;
        mode.delete_identifier_from = true;
        mode.truncate_table_restart_identity = true;
        mode.all_numeric_types_have_precision = true;
        mode.next_value_returns_different_values = e == ModeEnum::MariaDb;
        mode.update_sequence_on_manual_identity_insertion = true;
        mode.take_inserted_identity = true;
        mode.identity_columns_have_default_on_null = true;
        mode.create_unique_constraint_for_referenced_columns = e == ModeEnum::MySql;
        mode.expression_names = ExpressionNames::OriginalSql;
        mode.view_expression_names = ViewExpressionNames::MysqlStyle;
        mode.limit = true;
        mode.auto_increment_clause = true;
        mode.type_by_name_map.push(("YEAR", of(vt::SMALLINT)));
        mode.group_by_column_index = true;
        mode.numeric_with_boolean_comparison = true;
        mode.accepts_comma_as_json_key_value_separator = true;
        modes.push(mode);
    }

    let mut mode = Mode::new(ModeEnum::Oracle);
    mode.alias_column_name = true;
    mode.convert_only_to_smaller_scale = true;
    mode.nulls_distinct = ModeNullsDistinct::AllDistinct;
    mode.treat_empty_strings_as_null = true;
    mode.regexp_replace_backslash_references = true;
    mode.support_pound_symbol_for_column_names = true;
    mode.supported_client_info_properties_reg_ex = Some(".*\\..*");
    mode.alter_table_modify_column = true;
    mode.alter_table_modify_column_preserve_nullability = true;
    mode.decimal_sequences = true;
    mode.char_and_byte_length_units = true;
    mode.nextval_and_currval_pseudo_columns = true;
    mode.merge_where = true;
    mode.minus_is_except = true;
    mode.expression_names = ExpressionNames::OriginalSql;
    mode.view_expression_names = ViewExpressionNames::Exception;
    mode.date_is_timestamp0 = true;
    mode.type_by_name_map.push(("BINARY_FLOAT", of(vt::REAL)));
    mode.type_by_name_map.push(("BINARY_DOUBLE", of(vt::DOUBLE)));
    modes.push(mode);

    let mut mode = Mode::new(ModeEnum::PostgreSql);
    mode.alias_column_name = true;
    mode.system_columns = true;
    mode.greatest_least_ignore_nulls = true;
    mode.log_is_log_base10 = true;
    mode.regexp_replace_backslash_references = true;
    mode.insert_on_conflict = true;
    mode.supported_client_info_properties_reg_ex = Some("ApplicationName");
    mode.char_padding = CharPadding::InResultSets;
    mode.next_value_returns_different_values = true;
    mode.take_generated_sequence_value = true;
    mode.expression_names = ExpressionNames::PostgresqlStyle;
    mode.allow_using_from_clause_in_update_statement = true;
    mode.limit = true;
    mode.serial_data_types = true;
    mode.numeric_is_decfloat = true;
    mode.disallowed_types = &["NUMBER", "TINYINT", "BLOB", "VARCHAR_IGNORECASE"];
    mode.type_by_name_map.push(("JSONB", of(vt::JSON)));
    mode.type_by_name_map.push(("MONEY", numeric(19, 2)));
    mode.type_by_name_map.push(("OID", of(vt::INTEGER)));
    mode.date_time_value_within_transaction = true;
    mode.group_by_column_index = true;
    modes.push(mode);

    modes
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_are_found_case_insensitively() {
        assert_eq!(Mode::get_instance("mssqlserver").unwrap().mode_enum, ModeEnum::MsSqlServer);
        assert_eq!(Mode::get_instance("Regular").unwrap().name(), "REGULAR");
        assert!(Mode::get_instance("Sybase").is_none());
        assert!(Mode::regular().allow_empty_in_predicate);
        assert!(!Mode::get_instance("STRICT").unwrap().allow_empty_in_predicate);
    }
}
