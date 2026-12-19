//! `org/h2/res/_messages_en.prop` (keyed by SQLState) and the constants of `org.h2.api.ErrorCode`, verbatim.
//! Generated from upstream/h2 at version-2.3.230; do not edit by hand.

/// SQLState -> English message pattern (`java.text.MessageFormat` syntax).
pub const MESSAGES: &[(&str, &str)] = &[
    ("02000", "No data is available"),
    ("07001", "Invalid parameter count for {0}, expected count: {1}"),
    ("08000", "Error opening database: {0}"),
    ("21S02", "Column count does not match"),
    ("22001", "Value too long for column {0}: {1}"),
    ("22003", "Numeric value out of range: {0}"),
    ("22004", "Numeric value out of range: {0} in column {1}"),
    ("22007", "Cannot parse {0} constant {1}"),
    ("2200E", "Null value in array target."),
    ("22012", "Division by zero: {0}"),
    ("22013", "Invalid PRECEDING or FOLLOWING size in window function: {0}"),
    ("22018", "Data conversion error converting {0}"),
    ("22025", "Error in LIKE ESCAPE: {0}"),
    ("2202E", "Array element error: {0}, expected {1}"),
    ("22030", "Value not permitted for column {0}: {1}"),
    ("22031", "Value not a member of enumerators {0}: {1}"),
    ("22032", "Empty enums are not allowed"),
    ("22033", "Duplicate enumerators are not allowed for enum types: {0}"),
    ("23502", "NULL not allowed for column {0}"),
    ("23503", "Referential integrity constraint violation: {0}"),
    ("23505", "Unique index or primary key violation: {0}"),
    ("23506", "Referential integrity constraint violation: {0}"),
    ("23507", "No default value is set for column {0}"),
    ("23513", "Check constraint violation: {0}"),
    ("23514", "Check constraint invalid: {0}"),
    ("28000", "Wrong user name or password"),
    ("40001", "Deadlock detected. The current transaction was rolled back. Details: {0}"),
    ("42000", "Syntax error in SQL statement {0}"),
    ("42001", "Syntax error in SQL statement {0}; expected {1}"),
    ("42602", "Invalid name {0}"),
    ("42622", "The name that starts with {0} is too long. The maximum length is {1}"),
    ("42S01", "Table {0} already exists"),
    ("42S02", "Table {0} not found"),
    ("42S03", "Table {0} not found (candidates are: {1})"),
    ("42S04", "Table {0} not found (this database is empty)"),
    ("42S11", "Index {0} already exists"),
    ("42S12", "Index {0} not found"),
    ("42S21", "Duplicate column name {0}"),
    ("42S22", "Column {0} not found"),
    ("42S31", "Identical expressions should be used; expected {0}, found {1}"),
    ("54011", "Too many columns. The maximum count is {0}"),
    ("57014", "Statement was canceled or the session timed out"),
    ("90000", "Function {0} must return a result set"),
    ("90001", "Method is not allowed for a query. Use execute or executeQuery instead of executeUpdate"),
    ("90002", "Method is only allowed for a query. Use execute or executeUpdate instead of executeQuery"),
    ("90003", "Hexadecimal string with odd number of characters: {0}"),
    ("90004", "Hexadecimal string contains non-hex character: {0}"),
    ("90005", "Invalid trigger flags: {0}"),
    ("90006", "Sequence {0} has run out of numbers"),
    ("90007", "The object is already closed"),
    ("90008", "Invalid value {0} for parameter {1}"),
    (
        "90009",
        "Unable to create or alter sequence {0} because of invalid attributes (base value {1}, start value {2}, min value {3}, max value {4}, increment {5}, cache size {6})",
    ),
    ("90010", "Invalid TO_CHAR format {0}"),
    (
        "90011",
        "A file path that is implicitly relative to the current working directory is not allowed in the database URL {0}. Use an absolute path, ~/name, ./name, or the baseDir setting instead.",
    ),
    ("90012", "Parameter {0} is not set"),
    ("90013", "Database {0} not found"),
    ("90014", "Error parsing {0}"),
    ("90015", "SUM or AVG on wrong data type for {0}"),
    ("90016", "Column {0} must be in the GROUP BY list"),
    ("90017", "Attempt to define a second primary key"),
    ("90018", "The connection was not closed by the application and is garbage collected"),
    ("90019", "Cannot drop the current user"),
    (
        "90020",
        "Database may be already in use: {0}. Possible solutions: close all other connection(s); use the server mode",
    ),
    ("90021", "This combination of database settings is not supported: {0}"),
    ("90022", "Function {0} not found"),
    ("90023", "Column {0} must not be nullable"),
    ("90024", "Error while renaming file {0} to {1}"),
    ("90025", "Cannot delete file {0}"),
    ("90026", "Serialization failed, cause: {0}"),
    ("90027", "Deserialization failed, cause: {0}"),
    ("90028", "IO Exception: {0}"),
    ("90029", "Currently not on an updatable row"),
    ("90030", "File corrupted while reading record: {0}. Possible solution: use the recovery tool"),
    ("90031", "IO Exception: {0}; {1}"),
    ("90032", "User {0} not found"),
    ("90033", "User {0} already exists"),
    ("90034", "Log file error: {0}, cause: {1}"),
    ("90035", "Sequence {0} already exists"),
    ("90036", "Sequence {0} not found"),
    ("90037", "View {0} not found"),
    ("90038", "View {0} already exists"),
    ("90039", "This CLOB or BLOB reference timed out: {0}"),
    ("90040", "Admin rights are required for this operation"),
    ("90041", "Trigger {0} already exists"),
    ("90042", "Trigger {0} not found"),
    ("90043", "Error creating or initializing trigger {0} object, class {1}, cause: {2}; see root cause for details"),
    ("90044", "Error executing trigger {0}, class {1}, cause : {2}; see root cause for details"),
    ("90045", "Constraint {0} already exists"),
    ("90046", "URL format error; must be {0} but is {1}"),
    ("90047", "Version mismatch, driver version is {0} but server version is {1}"),
    ("90048", "Unsupported database file version or invalid file header in file {0}"),
    ("90049", "Encryption error in file {0}"),
    ("90050", "Wrong password format, must be: file password <space> user password"),
    ("90052", "Subquery is not a single column query"),
    ("90053", "Scalar subquery contains more than one row"),
    ("90054", "Invalid use of aggregate function {0}"),
    ("90055", "Unsupported cipher {0}"),
    ("90056", "Function {0}: Invalid date format: {1}"),
    ("90057", "Constraint {0} not found"),
    ("90058", "Commit or rollback is not allowed within a trigger"),
    ("90059", "Ambiguous column name {0}"),
    ("90060", "Unsupported file lock method {0}"),
    ("90061", "Exception opening port {0} (port may be in use), cause: {1}"),
    ("90062", "Error while creating file {0}"),
    ("90063", "Savepoint is invalid: {0}"),
    ("90064", "Savepoint is unnamed"),
    ("90065", "Savepoint is named"),
    ("90066", "Duplicate property {0}"),
    ("90067", "Connection is broken: {0}"),
    ("90068", "Order by expression {0} must be in the result list in this case"),
    ("90069", "Role {0} already exists"),
    ("90070", "Role {0} not found"),
    ("90071", "User or role {0} not found"),
    ("90072", "Roles and rights cannot be mixed"),
    ("90073", "Matching Java methods must have different parameter counts: {0} and {1}"),
    ("90074", "Role {0} already granted"),
    ("90075", "Column is part of the index {0}"),
    ("90076", "Function alias {0} already exists"),
    ("90077", "Function alias {0} not found"),
    ("90078", "Schema {0} already exists"),
    ("90079", "Schema {0} not found"),
    ("90080", "Schema name must match"),
    ("90081", "Column {0} contains null values"),
    ("90082", "Sequence {0} belongs to a table"),
    ("90083", "Column may be referenced by {0}"),
    ("90084", "Cannot drop last column {0}"),
    ("90085", "Index {0} belongs to constraint {1}"),
    ("90086", "Class {0} not found"),
    ("90087", "Method {0} not found"),
    ("90088", "Unknown mode {0}"),
    ("90089", "Collation cannot be changed because there is a data table: {0}"),
    ("90090", "Schema {0} cannot be dropped"),
    ("90091", "Role {0} cannot be dropped"),
    ("90093", "Clustering error - database currently runs in standalone mode"),
    ("90094", "Clustering error - database currently runs in cluster mode, server list: {0}"),
    ("90095", "String format error: {0}"),
    ("90096", "Not enough rights for object {0}"),
    ("90097", "The database is read only"),
    ("90098", "The database has been closed"),
    ("90099", "Error setting database event listener {0}, cause: {1}"),
    ("90101", "Wrong XID format: {0}"),
    ("90102", "Unsupported compression options: {0}"),
    ("90103", "Unsupported compression algorithm: {0}"),
    ("90104", "Compression error"),
    ("90105", "Exception calling user-defined function: {0}"),
    ("90106", "Cannot truncate {0}"),
    ("90107", "Cannot drop {0} because {1} depends on it"),
    ("90108", "Out of memory."),
    ("90109", "View {0} is invalid: {1}"),
    ("90110", "Values of types {0} and {1} are not comparable"),
    ("90111", "Error accessing linked table with SQL statement {0}, cause: {1}"),
    ("90112", "Row not found when trying to delete from index {0}"),
    ("90113", "Unsupported connection setting {0}"),
    ("90114", "Constant {0} already exists"),
    ("90115", "Constant {0} not found"),
    ("90116", "Literals of this kind are not allowed"),
    ("90117", "Remote connections to this server are not allowed, see -tcpAllowOthers"),
    ("90118", "Cannot drop table {0}"),
    ("90119", "Domain {0} already exists"),
    ("90120", "Domain {0} not found"),
    (
        "90121",
        "Database is already closed (to disable automatic closing at VM shutdown, add \";DB_CLOSE_ON_EXIT=FALSE\" to the db URL)",
    ),
    ("90122", "The WITH TIES clause is not allowed without a corresponding ORDER BY clause."),
    ("90123", "Cannot mix indexed and non-indexed parameters"),
    ("90124", "File not found: {0}"),
    ("90125", "Invalid class, expected {0} but got {1}"),
    ("90126", "Database is not persistent"),
    (
        "90127",
        "The result set is not updatable. The query must select all columns from a unique key. Only one table may be selected.",
    ),
    (
        "90128",
        "The result set is not scrollable and can not be reset. You may need to use conn.createStatement(ResultSet.TYPE_SCROLL_INSENSITIVE, ..).",
    ),
    ("90129", "Transaction {0} not found"),
    ("90130", "This method is not allowed for a prepared statement; use a regular statement instead."),
    ("90131", "Concurrent update in table {0}: another transaction has updated or deleted the same row"),
    ("90132", "Aggregate {0} not found"),
    ("90133", "Cannot change the setting {0} when the database is already open"),
    ("90134", "Access to the class {0} is denied"),
    ("90135", "The database is open in exclusive mode; can not open additional connections"),
    ("90136", "Window not found: {0}"),
    ("90137", "Can only assign to a variable, not to: {0}"),
    ("90138", "Invalid database name: {0}"),
    ("90139", "The public static Java method was not found: {0}"),
    ("90140", "The result set is readonly. You may need to use conn.createStatement(.., ResultSet.CONCUR_UPDATABLE)."),
    ("90141", "Serializer cannot be changed because there is a data table: {0}"),
    ("90142", "Step size must not be zero"),
    ("90143", "Row {1} not found in primary index {0}"),
    ("90144", "Authenticator not enabled on database {0}"),
    ("90145", "FOR UPDATE is not allowed in DISTINCT or grouped select"),
    ("90146", "Database {0} not found, and IFEXISTS=true, so we can't auto-create it"),
    ("90147", "Method {0} is not allowed when connection is in auto-commit mode"),
    ("90148", "Current value of sequence {0} is not yet defined in this session"),
    (
        "90149",
        "Database {0} not found, either pre-create it or allow remote database creation (not recommended in secure environments)",
    ),
    ("90150", "Precision ({0}) must be between {1} and {2} inclusive"),
    ("90151", "Scale or fractional seconds precision ({0}) must be between {1} and {2} inclusive"),
    ("90152", "Constraint {0} is used by constraint {1}"),
    ("90153", "Column {0} references uncomparable column {1}"),
    ("90154", "Generated column {0} cannot be assigned"),
    ("90155", "Generated column {0} cannot be updatable by a referential constraint with {1} clause"),
    ("90156", "Column alias is not specified for expression {0}"),
    ("90157", "Column index {0} in GROUP BY clause is outside valid range 1 - {1}"),
    ("HY000", "General error: {0}"),
    ("HY004", "Unknown data type: {0}"),
    ("HYC00", "Feature not supported: {0}"),
    ("HYT00", "Timeout trying to lock table {0}"),
];

pub const NO_DATA_AVAILABLE: i32 = 2000;
pub const INVALID_PARAMETER_COUNT_2: i32 = 7001;
pub const ERROR_OPENING_DATABASE_1: i32 = 8000;
pub const COLUMN_COUNT_DOES_NOT_MATCH: i32 = 21002;
pub const VALUE_TOO_LONG_2: i32 = 22001;
pub const NUMERIC_VALUE_OUT_OF_RANGE_1: i32 = 22003;
pub const NUMERIC_VALUE_OUT_OF_RANGE_2: i32 = 22004;
pub const INVALID_DATETIME_CONSTANT_2: i32 = 22007;
pub const DIVISION_BY_ZERO_1: i32 = 22012;
pub const INVALID_PRECEDING_OR_FOLLOWING_1: i32 = 22013;
pub const DATA_CONVERSION_ERROR_1: i32 = 22018;
pub const LIKE_ESCAPE_ERROR_1: i32 = 22025;
pub const ENUM_VALUE_NOT_PERMITTED: i32 = 22030;
pub const ENUM_EMPTY: i32 = 22032;
pub const ENUM_DUPLICATE: i32 = 22033;
pub const ARRAY_ELEMENT_ERROR_2: i32 = 22034;
pub const NULL_VALUE_IN_ARRAY_TARGET: i32 = 22035;
pub const NULL_NOT_ALLOWED: i32 = 23502;
pub const REFERENTIAL_INTEGRITY_VIOLATED_CHILD_EXISTS_1: i32 = 23503;
pub const DUPLICATE_KEY_1: i32 = 23505;
pub const REFERENTIAL_INTEGRITY_VIOLATED_PARENT_MISSING_1: i32 = 23506;
pub const NO_DEFAULT_SET_1: i32 = 23507;
pub const CHECK_CONSTRAINT_VIOLATED_1: i32 = 23513;
pub const CHECK_CONSTRAINT_INVALID: i32 = 23514;
pub const WRONG_USER_OR_PASSWORD: i32 = 28000;
pub const DEADLOCK_1: i32 = 40001;
pub const SYNTAX_ERROR_1: i32 = 42000;
pub const SYNTAX_ERROR_2: i32 = 42001;
pub const TABLE_OR_VIEW_ALREADY_EXISTS_1: i32 = 42101;
pub const TABLE_OR_VIEW_NOT_FOUND_1: i32 = 42102;
pub const TABLE_OR_VIEW_NOT_FOUND_WITH_CANDIDATES_2: i32 = 42103;
pub const TABLE_OR_VIEW_NOT_FOUND_DATABASE_EMPTY_1: i32 = 42104;
pub const INDEX_ALREADY_EXISTS_1: i32 = 42111;
pub const INDEX_NOT_FOUND_1: i32 = 42112;
pub const DUPLICATE_COLUMN_NAME_1: i32 = 42121;
pub const COLUMN_NOT_FOUND_1: i32 = 42122;
pub const IDENTICAL_EXPRESSIONS_SHOULD_BE_USED: i32 = 42131;
pub const INVALID_NAME_1: i32 = 42602;
pub const NAME_TOO_LONG_2: i32 = 42622;
pub const TOO_MANY_COLUMNS_1: i32 = 54011;
pub const GENERAL_ERROR_1: i32 = 50000;
pub const UNKNOWN_DATA_TYPE_1: i32 = 50004;
pub const FEATURE_NOT_SUPPORTED_1: i32 = 50100;
pub const LOCK_TIMEOUT_1: i32 = 50200;
pub const STATEMENT_WAS_CANCELED: i32 = 57014;
pub const FUNCTION_MUST_RETURN_RESULT_SET_1: i32 = 90000;
pub const METHOD_NOT_ALLOWED_FOR_QUERY: i32 = 90001;
pub const METHOD_ONLY_ALLOWED_FOR_QUERY: i32 = 90002;
pub const HEX_STRING_ODD_1: i32 = 90003;
pub const HEX_STRING_WRONG_1: i32 = 90004;
pub const INVALID_TRIGGER_FLAGS_1: i32 = 90005;
pub const SEQUENCE_EXHAUSTED: i32 = 90006;
pub const OBJECT_CLOSED: i32 = 90007;
pub const INVALID_VALUE_2: i32 = 90008;
pub const SEQUENCE_ATTRIBUTES_INVALID_7: i32 = 90009;
pub const INVALID_TO_CHAR_FORMAT: i32 = 90010;
pub const URL_RELATIVE_TO_CWD: i32 = 90011;
pub const PARAMETER_NOT_SET_1: i32 = 90012;
pub const DATABASE_NOT_FOUND_1: i32 = 90013;
pub const PARSE_ERROR_1: i32 = 90014;
pub const SUM_OR_AVG_ON_WRONG_DATATYPE_1: i32 = 90015;
pub const MUST_GROUP_BY_COLUMN_1: i32 = 90016;
pub const SECOND_PRIMARY_KEY: i32 = 90017;
pub const TRACE_CONNECTION_NOT_CLOSED: i32 = 90018;
pub const CANNOT_DROP_CURRENT_USER: i32 = 90019;
pub const DATABASE_ALREADY_OPEN_1: i32 = 90020;
pub const UNSUPPORTED_SETTING_COMBINATION: i32 = 90021;
pub const FUNCTION_NOT_FOUND_1: i32 = 90022;
pub const COLUMN_MUST_NOT_BE_NULLABLE_1: i32 = 90023;
pub const FILE_RENAME_FAILED_2: i32 = 90024;
pub const FILE_DELETE_FAILED_1: i32 = 90025;
pub const SERIALIZATION_FAILED_1: i32 = 90026;
pub const DESERIALIZATION_FAILED_1: i32 = 90027;
pub const IO_EXCEPTION_1: i32 = 90028;
pub const NOT_ON_UPDATABLE_ROW: i32 = 90029;
pub const FILE_CORRUPTED_1: i32 = 90030;
pub const IO_EXCEPTION_2: i32 = 90031;
pub const USER_NOT_FOUND_1: i32 = 90032;
pub const USER_ALREADY_EXISTS_1: i32 = 90033;
pub const TRACE_FILE_ERROR_2: i32 = 90034;
pub const SEQUENCE_ALREADY_EXISTS_1: i32 = 90035;
pub const SEQUENCE_NOT_FOUND_1: i32 = 90036;
pub const VIEW_NOT_FOUND_1: i32 = 90037;
pub const VIEW_ALREADY_EXISTS_1: i32 = 90038;
pub const LOB_CLOSED_ON_TIMEOUT_1: i32 = 90039;
pub const ADMIN_RIGHTS_REQUIRED: i32 = 90040;
pub const TRIGGER_ALREADY_EXISTS_1: i32 = 90041;
pub const TRIGGER_NOT_FOUND_1: i32 = 90042;
pub const ERROR_CREATING_TRIGGER_OBJECT_3: i32 = 90043;
pub const ERROR_EXECUTING_TRIGGER_3: i32 = 90044;
pub const CONSTRAINT_ALREADY_EXISTS_1: i32 = 90045;
pub const URL_FORMAT_ERROR_2: i32 = 90046;
pub const DRIVER_VERSION_ERROR_2: i32 = 90047;
pub const FILE_VERSION_ERROR_1: i32 = 90048;
pub const FILE_ENCRYPTION_ERROR_1: i32 = 90049;
pub const WRONG_PASSWORD_FORMAT: i32 = 90050;
pub const SUBQUERY_IS_NOT_SINGLE_COLUMN: i32 = 90052;
pub const SCALAR_SUBQUERY_CONTAINS_MORE_THAN_ONE_ROW: i32 = 90053;
pub const INVALID_USE_OF_AGGREGATE_FUNCTION_1: i32 = 90054;
pub const UNSUPPORTED_CIPHER: i32 = 90055;
pub const INVALID_TO_DATE_FORMAT: i32 = 90056;
pub const CONSTRAINT_NOT_FOUND_1: i32 = 90057;
pub const COMMIT_ROLLBACK_NOT_ALLOWED: i32 = 90058;
pub const AMBIGUOUS_COLUMN_NAME_1: i32 = 90059;
pub const UNSUPPORTED_LOCK_METHOD_1: i32 = 90060;
pub const EXCEPTION_OPENING_PORT_2: i32 = 90061;
pub const FILE_CREATION_FAILED_1: i32 = 90062;
pub const SAVEPOINT_IS_INVALID_1: i32 = 90063;
pub const SAVEPOINT_IS_UNNAMED: i32 = 90064;
pub const SAVEPOINT_IS_NAMED: i32 = 90065;
pub const DUPLICATE_PROPERTY_1: i32 = 90066;
pub const CONNECTION_BROKEN_1: i32 = 90067;
pub const ORDER_BY_NOT_IN_RESULT: i32 = 90068;
pub const ROLE_ALREADY_EXISTS_1: i32 = 90069;
pub const ROLE_NOT_FOUND_1: i32 = 90070;
pub const USER_OR_ROLE_NOT_FOUND_1: i32 = 90071;
pub const ROLES_AND_RIGHT_CANNOT_BE_MIXED: i32 = 90072;
pub const METHODS_MUST_HAVE_DIFFERENT_PARAMETER_COUNTS_2: i32 = 90073;
pub const ROLE_ALREADY_GRANTED_1: i32 = 90074;
pub const COLUMN_IS_PART_OF_INDEX_1: i32 = 90075;
pub const FUNCTION_ALIAS_ALREADY_EXISTS_1: i32 = 90076;
pub const FUNCTION_ALIAS_NOT_FOUND_1: i32 = 90077;
pub const SCHEMA_ALREADY_EXISTS_1: i32 = 90078;
pub const SCHEMA_NOT_FOUND_1: i32 = 90079;
pub const SCHEMA_NAME_MUST_MATCH: i32 = 90080;
pub const COLUMN_CONTAINS_NULL_VALUES_1: i32 = 90081;
pub const SEQUENCE_BELONGS_TO_A_TABLE_1: i32 = 90082;
pub const COLUMN_IS_REFERENCED_1: i32 = 90083;
pub const CANNOT_DROP_LAST_COLUMN: i32 = 90084;
pub const INDEX_BELONGS_TO_CONSTRAINT_2: i32 = 90085;
pub const CLASS_NOT_FOUND_1: i32 = 90086;
pub const METHOD_NOT_FOUND_1: i32 = 90087;
pub const UNKNOWN_MODE_1: i32 = 90088;
pub const COLLATION_CHANGE_WITH_DATA_TABLE_1: i32 = 90089;
pub const SCHEMA_CAN_NOT_BE_DROPPED_1: i32 = 90090;
pub const ROLE_CAN_NOT_BE_DROPPED_1: i32 = 90091;
pub const CLUSTER_ERROR_DATABASE_RUNS_ALONE: i32 = 90093;
pub const CLUSTER_ERROR_DATABASE_RUNS_CLUSTERED_1: i32 = 90094;
pub const STRING_FORMAT_ERROR_1: i32 = 90095;
pub const NOT_ENOUGH_RIGHTS_FOR_1: i32 = 90096;
pub const DATABASE_IS_READ_ONLY: i32 = 90097;
pub const DATABASE_IS_CLOSED: i32 = 90098;
pub const ERROR_SETTING_DATABASE_EVENT_LISTENER_2: i32 = 90099;
pub const WRONG_XID_FORMAT_1: i32 = 90101;
pub const UNSUPPORTED_COMPRESSION_OPTIONS_1: i32 = 90102;
pub const UNSUPPORTED_COMPRESSION_ALGORITHM_1: i32 = 90103;
pub const COMPRESSION_ERROR: i32 = 90104;
pub const EXCEPTION_IN_FUNCTION_1: i32 = 90105;
pub const CANNOT_TRUNCATE_1: i32 = 90106;
pub const CANNOT_DROP_2: i32 = 90107;
pub const OUT_OF_MEMORY: i32 = 90108;
pub const VIEW_IS_INVALID_2: i32 = 90109;
pub const TYPES_ARE_NOT_COMPARABLE_2: i32 = 90110;
pub const ERROR_ACCESSING_LINKED_TABLE_2: i32 = 90111;
pub const ROW_NOT_FOUND_WHEN_DELETING_1: i32 = 90112;
pub const UNSUPPORTED_SETTING_1: i32 = 90113;
pub const CONSTANT_ALREADY_EXISTS_1: i32 = 90114;
pub const CONSTANT_NOT_FOUND_1: i32 = 90115;
pub const LITERALS_ARE_NOT_ALLOWED: i32 = 90116;
pub const REMOTE_CONNECTION_NOT_ALLOWED: i32 = 90117;
pub const CANNOT_DROP_TABLE_1: i32 = 90118;
pub const DOMAIN_ALREADY_EXISTS_1: i32 = 90119;
pub const DOMAIN_NOT_FOUND_1: i32 = 90120;
pub const DATABASE_CALLED_AT_SHUTDOWN: i32 = 90121;
pub const WITH_TIES_WITHOUT_ORDER_BY: i32 = 90122;
pub const CANNOT_MIX_INDEXED_AND_UNINDEXED_PARAMS: i32 = 90123;
pub const FILE_NOT_FOUND_1: i32 = 90124;
pub const INVALID_CLASS_2: i32 = 90125;
pub const DATABASE_IS_NOT_PERSISTENT: i32 = 90126;
pub const RESULT_SET_NOT_UPDATABLE: i32 = 90127;
pub const RESULT_SET_NOT_SCROLLABLE: i32 = 90128;
pub const TRANSACTION_NOT_FOUND_1: i32 = 90129;
pub const METHOD_NOT_ALLOWED_FOR_PREPARED_STATEMENT: i32 = 90130;
pub const CONCURRENT_UPDATE_1: i32 = 90131;
pub const AGGREGATE_NOT_FOUND_1: i32 = 90132;
pub const CANNOT_CHANGE_SETTING_WHEN_OPEN_1: i32 = 90133;
pub const ACCESS_DENIED_TO_CLASS_1: i32 = 90134;
pub const DATABASE_IS_IN_EXCLUSIVE_MODE: i32 = 90135;
pub const WINDOW_NOT_FOUND_1: i32 = 90136;
pub const CAN_ONLY_ASSIGN_TO_VARIABLE_1: i32 = 90137;
pub const INVALID_DATABASE_NAME_1: i32 = 90138;
pub const PUBLIC_STATIC_JAVA_METHOD_NOT_FOUND_1: i32 = 90139;
pub const RESULT_SET_READONLY: i32 = 90140;
pub const JAVA_OBJECT_SERIALIZER_CHANGE_WITH_DATA_TABLE: i32 = 90141;
pub const STEP_SIZE_MUST_NOT_BE_ZERO: i32 = 90142;
pub const ROW_NOT_FOUND_IN_PRIMARY_INDEX: i32 = 90143;
pub const AUTHENTICATOR_NOT_AVAILABLE: i32 = 90144;
pub const FOR_UPDATE_IS_NOT_ALLOWED_IN_DISTINCT_OR_GROUPED_SELECT: i32 = 90145;
pub const DATABASE_NOT_FOUND_WITH_IF_EXISTS_1: i32 = 90146;
pub const METHOD_DISABLED_ON_AUTOCOMMIT_TRUE: i32 = 90147;
pub const CURRENT_SEQUENCE_VALUE_IS_NOT_DEFINED_IN_SESSION_1: i32 = 90148;
pub const REMOTE_DATABASE_NOT_FOUND_1: i32 = 90149;
pub const INVALID_VALUE_PRECISION: i32 = 90150;
pub const INVALID_VALUE_SCALE: i32 = 90151;
pub const CONSTRAINT_IS_USED_BY_CONSTRAINT_2: i32 = 90152;
pub const UNCOMPARABLE_REFERENCED_COLUMN_2: i32 = 90153;
pub const GENERATED_COLUMN_CANNOT_BE_ASSIGNED_1: i32 = 90154;
pub const GENERATED_COLUMN_CANNOT_BE_UPDATABLE_BY_CONSTRAINT_2: i32 = 90155;
pub const COLUMN_ALIAS_IS_NOT_SPECIFIED_1: i32 = 90156;
pub const GROUP_BY_NOT_IN_THE_RESULT: i32 = 90157;
