# h2-rs

A port of the H2 Database Engine 2.3.230 (`org.h2`): its storage layer and the SQL engine subset Keycloak uses, faithful to the files H2 writes: the version
Keycloak 26.5.3 bundles for its `start-dev` dev-file store (`data/h2/keycloakdb.mv.db`).

`upstream/` is the original source, pinned to tag `version-2.3.230` and read-only. Built for keycloak-rs
(an ADR there), which needs to read and write Keycloak's H2 files as Keycloak does.

## Scope (so far)

- `org.h2.mvstore`: the MVStore file format, read and written. Store header, chunks (header, pages, table of
  content, footer), the layout and meta maps, B-tree pages with LZF or Deflate compression, copy-on-write puts and
  removes with H2's split rule, chunk occupancy bookkeeping, dead-chunk reclamation, the clean-shutdown mark, and
  H2's recovery path for files left without one. File locking uses POSIX record locks, as the JVM does.
- `org.h2.mvstore.type`, `org.h2.mvstore.tx.VersionedValueType`, `org.h2.mvstore.db.ValueDataType` /
  `RowDataType` / `NullValueDataType` / LOB map types, and `MetaType` with the type registry (`_`) keys.
- `org.h2.mvstore.db.Store` layout: the `SYS` table, table rows (`table.<id>`), LOBs through `lobMap` and the
  stream store; committed state only.
- `org.h2.compress.CompressLZF` (output byte-identical to H2's) and `CompressDeflate`.
- `org.h2.mvstore.tx`: `TransactionStore`, `Transaction`, `TransactionMap` and their decision makers: undo logs,
  the commit marker, recovery of open and committed transactions on open, savepoints, snapshots, isolation
  levels. `TransactionStore` is driven by one thread: a write that meets another open transaction's entry fails at
  once with `ERROR_TRANSACTION_LOCKED`. `SharedTransactionStore` is the store behind a mutex for threads, with H2's
  lock waits (`Transaction.waitFor`: wait up to the timeout for the other transaction to end) and deadlock detection
  (the youngest transaction of a cycle is the victim, `ERROR_TRANSACTIONS_DEADLOCK`).
- `MVTable` row writes (`src/db/table.rs`): the primary index and every secondary index of a table kept in step in
  one transaction, unique checks, savepoint rollback; errors are structural (SQL messages are not ported yet).
- `org.h2.tools.ConvertTraceFile` and the `org.h2.util.StringUtils` parts it uses.
- `org.h2.server.TcpServer` / `TcpServerThread` and the server half of `org.h2.value.Transfer` (`src/server/`,
  `src/value/transfer.rs`, binary `h2-tcp-server`): H2's own JDBC client connects over `jdbc:h2:tcp://`. Test
  infrastructure for running H2's JUnit classes networked (`docs/upstream-tests.md` section 3), not used by
  Keycloak; `tests/tcp_server.rs` compares it with H2's own server.
- The SQL engine for the statements Keycloak runs (`src/command`, `src/engine`, `src/jdbc`): `Tokenizer` and
  `Parser` (H2's `readIf` order, expected lists and error positions), `DbException` with H2's messages,
  `Database` / `SessionLocal` with the `Command` protocol (statement savepoints, DDL commits, auto-commit,
  savepoints), DDL (CREATE/DROP TABLE and INDEX, primary key, unique and referential constraints, renames,
  `ALTER COLUMN` in place and through H2's copy-table rewrite), `Select` with H2's cost-based planner (join order
  search, index conditions and cursors, LEFT joins, derived tables, `VALUES`, `SYSTEM_RANGE`, set operations,
  GROUP BY / HAVING, COUNT / MIN / MAX / SUM / AVG, DISTINCT, ORDER BY, OFFSET/FETCH, FOR UPDATE), scalar, `EXISTS`
  and `IN (query)` subqueries, correlated or not, `CREATE TABLE ... AS`, row values, `Insert` / `Update` / `Delete` with H2's row
  conversion and referential checks (RESTRICT, CASCADE, SET NULL, SET DEFAULT), and the `DatabaseMetaData` result
  sets Keycloak reads. Also: the DATE / TIME / TIMESTAMP [WITH TIME ZONE] values with H2's `DateTimeUtils`, region
  time zones from the system TZif database and `SET TIME ZONE`; the date/time functions (`EXTRACT`, `DATE_TRUNC`,
  `DATEADD`, `DATEDIFF`, `LAST_DAY`, `DAYNAME`, `MONTHNAME`); `Mode` with every compatibility mode and `SET MODE`;
  sequences (`CREATE` / `ALTER` / `DROP SEQUENCE`, `NEXT` / `CURRENT VALUE FOR`, margin flushes to `SYS`) and
  identity columns; schemas (`CREATE` / `DROP` / `ALTER SCHEMA ... RENAME`); CHECK constraints; domains
  (`CREATE` / `ALTER` / `DROP DOMAIN` with their constraints); the `INFORMATION_SCHEMA` tables over the objects h2-rs
  holds; `EXPLAIN` with H2's plan SQL and its condition optimizer; INTERVAL values and interval / date-time
  arithmetic; NUMERIC, DOUBLE PRECISION and REAL arithmetic; arrays (constructors, element references, comparison,
  concatenation, the array functions, `ARRAY_AGG`); `MERGE` (with `KEY` and `USING`); window functions and window aggregates (`OVER` with partitions, ordering and
  ROWS / RANGE / GROUPS frames, the `WINDOW` clause, `QUALIFY`); views (`CREATE [OR REPLACE] [FORCE] VIEW`,
  `ALTER VIEW ... RENAME`, `DROP VIEW`, dependent views on `DROP TABLE`, their `INFORMATION_SCHEMA` rows); `WITH [RECURSIVE]` queries; `DISTINCT ON`, `FETCH ... PERCENT` and `WITH TIES`; `TRUNCATE TABLE`; quantified comparisons with arrays (`= ANY(array)`) and condition operands of simple
  `CASE`; generated columns on INSERT, UPDATE and MERGE; RIGHT, NATURAL and USING joins and inner joins after
  outer ones (join chains); `COMMENT ON` (with H2's `Comment` objects for schemas, sequences and domains); data change delta tables
  (`OLD` / `NEW` / `FINAL TABLE`); `UPDATE ... SET (columns) = (values)`; `ROUND` / `TRUNC` /
  `FLOOR` / `CEIL` and `IS [NOT] OF` type predicates; row values as values (`ROW (...)`, row IN lists, row
  IS NULL); the `TABLE` / `TABLE_DISTINCT` / `UNNEST` table functions; constant folding with H2's
  result labels; and user password hashes as H2 computes them. Further: the built-in value functions
  (`src/expression/builtin.rs`: math with fdlibm results, bit, string, XML, REGEXP over `fancy-regex`, HASH /
  ORA_HASH, GREATEST / LEAST, system information, the compatibility-mode functions ported), DECFLOAT
  arithmetic, every aggregate (`src/command/aggregate.rs`: statistics, MEDIAN / PERCENTILE /
  MODE, LISTAGG, hypothetical sets, HISTOGRAM, JSON aggregates), JSON (`src/util/json.rs`: literals,
  FORMAT JSON, IS JSON, JSON_OBJECT / JSON_ARRAY), AT TIME ZONE, quantified comparisons with subqueries,
  UNIQUE predicates, `SCRIPT` (to a result), `DROP ALL OBJECTS`, `EXECUTE IMMEDIATE`, identity column
  alterations, ON UPDATE expressions, and CHAR values padded and compared as H2 does. Further: opening existing
  database files (`Database.open` with `executeMeta`: the `SYS` records replayed in H2's order with their persisted
  ids over the existing table and index maps; the oracle's `keycloakdb.mv.db` included), users, roles and rights
  (`CREATE` / `ALTER` / `DROP USER` and `ROLE`, `GRANT` / `REVOKE`, `SET PASSWORD`), ENUM and ROW values (typed on
  read, field references, row-valued subqueries, `UPDATE SET (columns) = row`), GEOMETRY (EWKB / EWKT / GeoJSON in
  `src/util/geometry.rs`, typed GEOMETRY columns, `&&`, ENVELOPE), constants, `ROWNUM`, `DB_OBJECT_ID` / `SQL`,
  `DATA_TYPE_SQL`, Oracle date arithmetic, `INSERT IGNORE` / `ON DUPLICATE KEY UPDATE` / `ON CONFLICT DO NOTHING`,
  `REPLACE INTO`, `NEXTVAL` / `CURRVAL`, `SET` / `ALTER TABLE SET REFERENTIAL_INTEGRITY`, the SESSIONS and SETTINGS
  tables, and stored LOBs read for results.

Since the tenth pass also: in-memory databases (`jdbc:h2:mem:`, Keycloak's `dev-mem`; the store keeps its chunks
in a buffer), nested joins (parenthesized and chained joined tables hang on a `DualTable` nested join as H2's
`addJoin` does), the per-group check of columns outside GROUP BY (`ExpressionColumn.updateAggregate`), COMPRESS /
EXPAND, ENCRYPT / DECRYPT (AES, XTEA, FOG), BETWEEN SYMMETRIC, `0x` binary literals and the mode functions
SCOPE_IDENTITY / IDENTITY_VAL_LOCAL / LASTVAL.

`SET COLLATION` (also `SET DATABASE COLLATION`, `STRENGTH PRIMARY|SECONDARY|TERTIARY|IDENTICAL`, `OFF`) takes H2's
names (`DE`, `DE_DE`, `GERMAN`, `DEFAULT_DE`, the JDK's locale names, `CHARSET_<name>`) and persists as a database
setting; `VARCHAR`, `CHAR` and `VARCHAR_IGNORECASE` comparisons, `ORDER BY` and indexes follow it. `CHARSET_` collations
(UTF-8, US-ASCII, ISO-8859-1, UTF-16 variants and `cp500`) are exact; locale collations are ICU4X's CLDR collations
(`icu_collator` 2.4, Unicode-3.0), not the JDK's `RuleBasedCollator` tables (GPL with Classpath Exception, not
ported). `tests/set_collation.rs` pins 78 `ORDER BY` results against H2 2.3.230: Latin text in the usual locales and
Turkish agree; known differences are Danish (upper case first), Chinese (accents) and Korean (`ß`) orderings, Turkish
`ä`, the order among strings that differ only in spaces or hyphens (`ab`, `a b`, `a-b`), the JDK's treatment of a
dotless `ı` outside Turkish, and `ß` against `ss` in `TURKISH STRENGTH PRIMARY`. `ICU4J_` names fail with
`CLASS_NOT_FOUND_1` as H2 does without ICU4J, the `COLLATION` JDBC URL parameter is not read, and `LIKE` and
hash-index lookups compare by H2's default rules whatever the collation (the compare mode is ambient per thread: set
on each command and when a database opens).

Not ported yet in the SQL engine: spatial indexes (H2 keeps them in an R-tree map), Java-source aliases, triggers and
aggregates (`AS '...'`; the class-name forms `CREATE ALIAS ... FOR`, `CREATE TRIGGER ... CALL 'class'` and
`CREATE AGGREGATE ... FOR 'class'` resolve through a class registry, and calls through it work), the rows of a global
temporary table (H2 drops the table with the database; here only its definition goes, its rows stay in the file), local
temporary tables are ported (a session's own, outside the schema and `SYS`, dropped when it closes; they do not
show in `INFORMATION_SCHEMA` yet, and their indexes and constraints keep their names in the schema), FORMATDATETIME / PARSEDATETIME locales other than English and German, region zone names (`z`) in German (English ones come from `src/util/zone_names.rs`, generated by `tools/ZoneNames.java` from JDK 21), `EXPLAIN ANALYZE` of anything but a query, stored LOBs
inside expressions, lock waits between sessions of the embedded engine (the TCP server waits: `src/server/mod.rs`), access checks for non-admin users, the session state of other
sessions in INFORMATION_SCHEMA.SESSIONS, and QUERY_STATISTICS. Each of these fails with H2's `FEATURE_NOT_SUPPORTED`
(`h2-rs does not support ...`). `SHUTDOWN COMPACT` and `SHUTDOWN DEFRAG` rewrite the file into a compacted copy as H2 does (`Store.compact` with
`MVStoreTool.compact`: every map copied page for page into `<file>.tempFile`, compressed, then moved over the file;
H2 commits the copy whenever the unsaved memory passes the auto-commit buffer, this one writes a single chunk). The store's background writer is [`SharedMvStore`](src/mvstore/shared.rs) (the store behind a mutex and the thread
that commits changes older than `autoCommitDelay` and runs `doHousekeeping`: compaction and chunk moves); a plain
`MvStore`, which the SQL engine uses, has none (the TCP server's engine thread ticks it for the file databases it
serves, with H2's default write delay; embedded, every commit writes the store), so outside the server compaction
runs only when asked (`compact`, `compact_file`,
`compact_move_chunks`, `close_compacting`; for a file: `mvstore::tool::compact` and `compact_in_place`). Both auto-commit by unsaved memory (`autoCommitBufferSize`, with H2's
page memory accounting for what it models; `unsaved_memory`) and open an encrypted file (`MvStore::open_encrypted`:
H2's `FileEncrypt`, XTS-AES with PBKDF2-HMAC-SHA256, files interchangeable with H2's `encryptionKey`).

- `tests/h2_scripts.rs`: H2's own SQL test scripts (`org.h2.test.scripts`, copied verbatim to
  `tests/fixtures/h2-scripts`) run through a port of `TestScript` (`src/tools/test_script.rs`), each file in its
  own child process on a fresh database. `tests/fixtures/h2-scripts/coverage.txt` pins per file the statements
  answering exactly as the script expects and whether the file passes; they may only go up (re-pin with
  `H2RS_BLESS=1`; `H2RS_SCRIPT=<substring>` prints one file's mismatches, `H2RS_SCRIPT_DIFFS=<dir>` writes all).
  The runner compares answers exactly except one rule: runs of non-primary-key `SCRIPT` constraint lines are compared
  as a set (H2 lists them in Java hash order; `docs/upstream-tests.md` section 6).
  Pinned now: 9249 of 9333 statements, 304 of 314 files.
- `tests/h2_junit.rs`: H2's own JUnit classes (`org.h2.test.*`, copied verbatim to `tests/fixtures/h2-junit`), run
  unmodified in TestAll's networked memory and networked file configurations with H2's client jar against
  `h2-tcp-server` (`docs/upstream-tests.md` section 3). A Java agent (`tools/h2-junit/Agent.java`) records each
  `test*` method, goes on after a failure, applies `tests/fixtures/h2-junit/skip.txt` (a reason per method), counts the
  requests a method sends to the server (one that sends none is client-only and not counted) and makes H2's own engine throw
  in the client JVM. The compile dependencies (`tools/h2-junit/deps.txt`: ASM, JTS, servlet APIs) are fetched from
  Maven Central with pinned SHA-256s. Per class it prints methods run on h2-rs out of those declared and how many
  pass; `tests/fixtures/h2-junit/coverage.txt` pins the passing methods, which may only grow (`H2RS_BLESS=1`;
  `H2RS_JUNIT_CLASS=<substring>` runs one class).
- `tests/oracle_corpus.rs`, `tests/convert_trace_file.rs`: the JDBC program Keycloak 26.5.3 ran, replayed on H2 and on
  h2-rs and compared answer by answer, per corpus: `tests/fixtures/oracle-trace` (startup plus the default workload)
  and `oracle-trace-groups`, `oracle-trace-authz`, `oracle-trace-ldap`, `oracle-trace-import-export`, `oracle-trace-saml-broker` (further workloads; `saml-broker` runs SAML browser logins and logout, an OIDC identity provider pointing at a second realm on the same server (first and second broker login), and offline sessions with short lifetimes while the scheduled cleanup task runs every 5 s (`--spi-scheduled--interval`); `ldap`
  federates users from an ApacheDS sidecar, `tools/workloads/ldap/`; `import-export` is process-level: `start-dev
  --import-realm` with two realm files, then three `kc.sh export` processes on the same file database, one trace;
  the in-memory replay runs its first process only, as a memory database ends with its JVM; `tools/workloads/<name>.sh`, recorded with
  `WORKLOAD=<name> tools/capture-trace.sh`); `coverage.txt` beside each pins the equality, which may only grow.
- `tests/oracle_open.rs`: the SQL engine opens the oracle's `keycloakdb.mv.db` and reads every table and its
  INFORMATION_SCHEMA as H2 does; H2 reads what it writes there; databases it wrote reopen with the same SCRIPT.
- `tests/sequence_interop.rs`: H2 opens databases the SQL engine created and continues their sequences, identity
  columns, schemas, check constraints, SET NULL foreign keys, views and comments, users / roles / rights,
  ENUM / ROW and GEOMETRY columns.
- `tests/tokenizer.rs`, `tests/parser.rs`: every corpus statement tokenizes as H2's `Tokenizer` does and parses;
  malformed statements fail with H2's code, position and expected list.
- `tests/oracle_read.rs`, `tests/db_read.rs`: `tests/fixtures/oracle/keycloakdb.mv.db`, written by a fresh
  Keycloak 26.5.3 `start-dev`: layout and meta maps, tables and columns, and every row equal what H2 itself
  returns; a row changed here is what H2's SQL engine then reads.
- `tests/test_mvstore.rs`, `tests/test_transaction_store.rs`, `tests/test_free_space.rs`, `tests/test_stream_store.rs`,
  `tests/data_utils.rs`, `tests/compress.rs`: ports of H2's JUnit classes `TestMVStore`, `TestTransactionStore`,
  `TestFreeSpace`, `TestStreamStore`, `TestDataUtils` and `TestCompress` (`TestMVStore`'s version history, `rollbackTo`
  and `openVersion` included; its compaction methods too), and `tests/test_random_map_ops.rs`: `TestRandomMapOps`, `tests/test_mvstore_stop_compact.rs`: `TestMVStoreStopCompact` (the
  background writer's compaction stops), `tests/test_mvstore_tool.rs`: `TestMVStoreTool` (`compact`, `rollback`; the tool is
  `mvstore::tool`).
  `tests/upstream-methods.txt` lists each class's upstream methods and which Rust tests port them.

`make test` (CI's `test` job) runs `cargo test` and then `tools/upstream-tallies`, which prints from its output how
much of H2's own suites passes: TestScript's per-file results and TOTAL, per JUnit class run through the networked
harness its methods run on h2-rs and passing, and per ported JUnit class the ported/total upstream methods and how many
of them pass.

Host requirements for `make test`: a JDK 21 (the networked JUnit harness and the zone-name generator), and on
Debian and Ubuntu 24.04 or newer the `tzdata-legacy` package (`apt-get install tzdata-legacy`). Ubuntu 24.04 moved the
backward-compatibility zone links (`America/Fort_Wayne`, `Africa/Asmera`, ...) out of `tzdata` into it; without it
`TestDateStorage.testAllTimeZones` and `tests/test_time_stamp_with_time_zone.rs` fail with `Invalid value "..." for
parameter "TIME ZONE"`. Put it in any CI image that runs the suite.
