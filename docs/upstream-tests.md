# H2 2.3.230's own tests: what h2-rs must pass, and how each runs

Status: research, 2026-10-27. Sources, all read-only:

- H2 2.3.230: `upstream/h2` (tag `version-2.3.230`). `test:` paths are under `upstream/h2/src/test/org/h2/test/`,
  `main:` under `upstream/h2/src/main/org/h2/`, `tools:` under `upstream/h2/src/tools/org/h2/`.
- Keycloak 26.5.3: `upstream/keycloak` in keycloak-rs (paths start `quarkus/`).
- h2-rs at `7502ea2`: `tests/`, `tests/fixtures/h2-scripts/coverage.txt` (pinned at `80344d7`).

Verdicts, used for every class and script below:

- **run**: the class runs unmodified, from its verbatim source, against h2-rs, through the harness of section 3
  (H2's own JDBC client in TestAll's `networked` configuration, h2-rs as the server). `TestScript` is the
  exception: its `.sql` files already run end to end through the Rust port of its runner (`tests/h2_scripts.rs`).
  **run (partial)** names the methods that stay out and why.
- **ported** / **ported (partial)**: the class tests internal Java APIs that have no JDBC surface (MVStore,
  `DataUtils`, date-time utilities, ...). Its methods are ported to Rust tests with their inputs and expected values
  verbatim, as `tests/test_mvstore.rs` and `tests/test_transaction_store.rs` do now.
- **out of scope**: excluded, with its reason. The tallies count these apart from failures.

The yardstick is what Keycloak's `dev-file` and `dev-mem` stores use, plus what a user's own SQL against `data/h2`
can reach. Everything that needs a JVM inside the database (Java functions, triggers, aggregates, table engines,
event listeners, serializers), a network service other than the test harness, H2's command-line tools, or a fault
simulation of the JVM is out, except where section 5 says otherwise.

## 1. Counts (the ticket's figures checked)

The ticket's per-directory counts of `Test*.java` are right: `db/` 71, `unit/` 64, `synth/` 30 (24 + `sql/` 1 +
`thread/` 5), `store/` 22, `jdbc/` 21, `mvcc/` 6, `server/` 5, `poweroff/` 5, `todo/` 5, `jdbcx/` 4, `bench/` 2,
`auth/` 1, `ap/` 1, `rowlock/` 1, `scripts/` 1, plus `recover/RecoverLobTest.java` (its name does not start with
`Test`) and the four root files `TestAll`, `TestAllJunit`, `TestBase`, `TestDb`. That is 240 class files below the
root.

Not all of them are tests:

- Helpers, not tests: `db/TestLobObject` (a serializable value for `TestLob`), `ap/TestAnnotationProcessor` (a
  `javac` annotation processor), `synth/TestHalt` (abstract base of `TestHaltApp`), `synth/TestKillProcess` (the
  child `main` of `TestKill`), `synth/thread/TestMultiThread` (a `Thread` base) and its workloads `TestMultiNews`,
  `TestMultiNewsSimple`, `TestMultiOrder`, and the stand-alone `main` programs `poweroff/Test`, `poweroff/TestWrite`,
  `poweroff/TestRecover`.
- `unit/TestMultiThreadedKernel` is never run: TestAll imports `db.TestMultiThreadedKernel` (`test:TestAll.java:63`)
  for both its registrations (`:747`, `:878`).

Upstream's gate is `TestAllJunit`, which runs `TestAll.main("ci")` (`test:TestAllJunit.java`), i.e. `runTests()` with
`ci = true` (`test:TestAll.java:490-492`). `runTests()` (`:592-683`) calls three lists:

- `test()` (`:704-858`): 119 classes, `TestScript` first. Run in these configurations under `ci`: memory (`:606-607`),
  lazy memory (`:619-621`), file (`:625-626`), networked memory (`:629-632`), networked lazy file (`:633-636`), and
  file with `diskUndo`, `diskResult`, trace level 3, throttle, `SOFT_LRU` and `CIPHER=AES` (`:641-647`). The
  non-`ci` block (`:656-676`) adds SSL, `big` and AES runs.
- `testAdditional()` (`:863-898`): 25 classes (`TestServlet` and `TestJakartaServlet` by name, `:883-884`), memory
  and file, never networked (`:864-866`).
- `testUtils()` (`:903-974`): 58 classes, once (`:614-616`).

That is 201 distinct classes. Seven more run only in named manual modes (`:496-533`): `TestReopen`, `TestSynth`,
`TestKill`, `TestJoin`, `TestMulti`, `TestHaltApp`, `TestTimer` (`TestCrashAPI`, `TestRandomSQL`, `TestBtreeIndex`
are also in `test()`). `bench/TestPerformance` runs after the suites outside `ci` (`:552-561`). Twenty-two test
classes are never registered at all (section 4.9).

## 2. The yardstick: what Keycloak opens

Keycloak builds the H2 URL as `jdbc:h2:file:<home>/data/h2/keycloakdb` for `dev-file` and `jdbc:h2:mem:keycloakdb`
for `dev-mem` (`quarkus/config-api/src/main/java/org/keycloak/config/database/Database.java:108-121`), and appends
`NON_KEYWORDS=VALUE`, `DB_CLOSE_ON_EXIT=FALSE` and `DB_CLOSE_DELAY=0` unless the URL already has them
(`quarkus/runtime/src/main/java/org/keycloak/quarkus/runtime/configuration/mappers/DatabasePropertyMappers.java:161-183`).
The driver is used embedded (`org.h2.Driver`, `org.h2.jdbcx.JdbcDataSource`, `Database.java:101-103`): no TCP
server, no `AUTO_SERVER`, no `CIPHER`, no `LAZY_QUERY_EXECUTION`, no Java functions or triggers, through Agroal's
pool (many sessions on one database, concurrent transactions) and Liquibase (DDL). h2-rs's corpus of what Keycloak
actually sends is `tests/fixtures/oracle-trace` (README).

Consequences for the configurations:

- In scope: memory and file databases, MVStore, default settings, multi-session concurrency. TestAll's
  `networked memory` (`:629-632`) and `networked file` (a `testEverything()` combination, `:574-584` with `a = 4`)
  are the two configurations the harness runs.
- Out: `lazy` (`LAZY_QUERY_EXECUTION`, `test:TestDb.java:114-116`), `cipher` (`:124-126`), `big` and `diskResult`
  (`MAX_OPERATION_MEMORY=1`, `MAX_MEMORY_ROWS=100`, `CACHE_SIZE=0`, `:110-123`), `traceLevelFile`, `throttle`,
  `cacheType`, `ssl`, `smallLog`. Each is a tuning knob, not behaviour Keycloak reaches; a class run in the two
  in-scope configurations covers the same assertions.

## 3. How the JUnit classes run: the harness

h2-rs is an embedded Rust library; H2's test classes are Java and talk JDBC (`TestDb.getConnection`,
`test:TestDb.java:31-45`). Upstream already has a configuration where every connection goes over the wire: with
`config.networked`, `getURL` turns `name` into `jdbc:h2:tcp://localhost:<port>/<name>` (`test:TestDb.java:75-80`),
and `beforeTest` starts H2's TCP server with `-ifNotExists` (`test:TestAll.java:1062-1071`). If h2-rs serves H2's
TCP protocol, the classes run unmodified, with H2's own client jar (the oracle's, `tools/h2-2.3.230.jar`), against
h2-rs. Porting the JDBC classes to Rust instead would mean rewriting about 50 000 lines of Java test code (`db/`, `jdbc/`, `jdbcx/`, `mvcc/`, `rowlock/`, `server/` and
`synth/` hold 53 262 lines) by hand,
and the translation itself would be untested. So:

1. **h2-rs TCP server** (test infrastructure, not shipped to Keycloak): a port of `main:server/TcpServer.java`
   (527 lines), `main:server/TcpServerThread.java` (735) and the server half of `main:value/Transfer.java` (1360):
   sessions, prepare/execute/fetch, LOB reads, cancel, `-ifNotExists`, `-baseDir` matching the client's working
   directory (`getBaseDir()` is `./data`, `test:TestBase.java:57`, and classes check files there). `getPort()` is
   9192 when TestAll started no server (`test:TestAll.java:1085-1087`), so h2-rs listens on 9192.
2. **Java runner** (`tools/`): compiles the verbatim test sources (they are not in the jar, and neither is
   `tools:dev/`, which some tests import) against the oracle jar plus upstream's test dependencies
   (`upstream/h2/pom.xml:59-140`: JTS, servlet APIs, ASM, Lucene, PostgreSQL JDBC), sets `networked = true` and
   `memory` per configuration, does not start H2's server, and calls `runTest(config)` per class
   (`test:TestBase.java:133-143`, which honours `isEnabled()`). CI does not fetch `upstream/` (the GitRiver file's
   header), so the sources are copied verbatim into `tests/fixtures/h2-junit/` as the scripts were.
3. **Tallies per method.** H2's `test()` calls private `test*` methods in sequence and the first failure ends the
   class. A Java agent (byte-code instrumentation, sources untouched) wraps each `test*` method: it records
   pass/fail, continues after a failure (closing the connections the failed method leaked, see section 5 item 3),
   and turns the methods of a skip list into recorded skips. A method that
   opened no connection is reported as client-only (it exercised the jar, not h2-rs) and is not counted for h2-rs.
4. **Guard against the real engine.** A class that passes a full `jdbc:h2:mem:` / `jdbc:h2:file:` URL bypasses
   `getURL` (`test:TestDb.java:58-61`) and would open H2's own engine inside the client JVM; 28 classes do (section
   4 marks them). The agent makes `main:engine/Engine.java` `createSession` (`:199`) throw, so such a method fails
   loudly instead of passing on H2.
5. Classes whose methods return early under `config.networked` (43 classes, listed per class below where it
   matters) lose those methods; where the method is in scope, it is ported instead.

## 4. The JUnit classes

Columns: TestAll registration line (`-` for none), declared `test*` methods (a `rg` count of method declarations,
so overloads count twice), verdict, reason. "Java in the db" means the methods create Java functions, triggers,
aggregates, table engines or listeners, which need a JVM inside the database.

### 4.1 `db/` (71 files)

| Class | TestAll | Methods | Verdict | Reason |
|---|---|---|---|---|
| TestAlter | 712 | 12 | run | ALTER TABLE: Liquibase's core. |
| TestAlterSchemaRename | 713 | 6 | run (partial) | `testAlias` is Java in the db. |
| TestAlterTableNotFound | 752 | 10 | run | error messages for missing tables. |
| TestAnalyzeTableTx | 815 | 1 | ported | `isEnabled` is false when networked (`db/TestAnalyzeTableTx.java:29`); ANALYZE inside an open transaction. |
| TestAutoRecompile | 714 | 1 | run | prepared statements after DDL (Keycloak caches statements). |
| TestBackup | 715 | 5 | run (partial) | `BACKUP TO` is user SQL; `testConcurrentBackup` needs `big` and a Java listener (`:56`). |
| TestBigDb | 716 | 4 | run | large tables; skipped only under `networked && big` (`:38`). |
| TestBigResult | 717 | 16 | run | sorting, DISTINCT and large results. |
| TestCases | 718 | 67 | run (partial) | regression cases; `testCheckConstraintWithFunction`, `testDependencies` use Java aliases; `testDisconnect` and `testDoubleRecovery` return under networked (`:825`, `:1353`) and are ported in `tests/test_cases_1316.rs` (`testDisconnect` cancels through the command's cancel flag, since the embedded connection is not shareable between threads, and over TCP H2's own `close` waits for the running query; `testDoubleRecovery` crashes with `SHUTDOWN IMMEDIATELY`, h2-rs has no power-off counter). |
| TestCheckpoint | 719 | 1 | run | `CHECKPOINT`. |
| TestCluster | 890 | 8 | out of scope | H2 clustering over TCP between two servers; `isEnabled` false in memory/networked (`:40`). |
| TestCompatibility | 720 | 24 | run | compatibility modes (h2-rs ports `Mode`). |
| TestCompatibilityOracle | 721 | 10 | run | Oracle mode. |
| TestCompatibilitySQLServer | 722 | 3 | run | SQL Server mode. |
| TestCompoundIndexParamSearch | 738 | 1 | run | planner over compound indexes. |
| TestCompoundIndexSearch | 737 | 1 | run | same. |
| TestCsv | 723 | 27 | run (partial) | `CSVREAD`/`CSVWRITE` are user SQL (`src/tools/csv.rs`, `src/command/csv_function.rs`); the methods that drive `org.h2.tools.Csv` directly are client-only; `testCsvQuotedString1`..`6` and `testReadEmptyNumbers2` open a direct `jdbc:h2:mem:` URL (engine guard, skipped; their statements run on both engines in `tests/csv.rs`). |
| TestDateStorage | 834 | 6 | run | date-time values across time zones. |
| TestDeadlock | 724 | 5 | run (partial) | lock waits; `testDeadlockInFulltextSearch` is Java in the db (FullText). |
| TestDuplicateKeyUpdate | 728 | 10 | run | `ON DUPLICATE KEY UPDATE`, MySQL mode. |
| TestEncryptedDb | 729 | 1 | out of scope | `CIPHER=AES` file encryption; Keycloak's URL has none. |
| TestExclusive | 730 | 3 | run | `SET EXCLUSIVE`. |
| TestFullText | 731 | 13 | out of scope | FullText and Lucene are Java functions and triggers in the db. |
| TestFunctionOverload | 732 | 6 | out of scope | overloading of Java function aliases. |
| TestFunctions | 733 | 39 | run (partial) | built-ins in scope; Java-alias methods out (`testFunctionTable`, `testFunctionTableVarArgs`, `testSource`, `testDeterministic`, `testDynamicArgumentAndReturn`, `testFunctionInSchema`, `testPrecision`, `testValue`, `testDefaultConnection`, `testUUID`, ...); `testAggregate`, `testAggregateType` ported (tests/test_functions.rs); `testToCharFromDateTime`, `testToCharFromNumber` ported (datetime formats, currency elements; the JVM's time zone and locale taken as UTC and English; `TZD` of a region zone: JVM short names). |
| TestGeneralCommonTableQueries | 751 | 17 | run | `WITH` queries; `testSimple3RowRecursiveQueryWithLazyEval` swaps in an embedded lazy config (engine guard on the harness, in `skip.txt`) and is ported in `tests/test_general_common_table_queries_1316.rs` (`SET LAZY_QUERY_EXECUTION` is a session flag now, h2-rs materialises every result). |
| TestIgnoreCatalogs | 851 | 1 | run | `IGNORE_CATALOGS`. |
| TestIndex | 735 | 23 | run (partial) | index use and errors; `testEnumIndex` returns under memory/networked (`:761`) and is ported in `tests/test_index_1316.rs` (red first: an index key with a small ENUM ordinal is read back as an INTEGER and compared with the ENUM search key, `Value::compare_to`); `testFunctionIndex` uses a Java alias. |
| TestIndexHints | 736 | 9 | run | `USE INDEX`. |
| TestIssue_3040 | - | 1 | run | not registered upstream, but a file-corruption regression (CTE plus sequence ids) in exactly Keycloak's shape; it runs in the same harness. |
| TestLargeBlob | 739 | 1 | out of scope | runs only when `big`, file, not networked (`:32`). |
| TestLinkedTable | 740 | 23 | out of scope | `CREATE LINKED TABLE` / `LINK_SCHEMA` need a JDBC driver inside the server. |
| TestLIRSMemoryConsumption | - | 2 | out of scope | not registered; JVM heap measurement of the cache. |
| TestListener | 741 | 1 | out of scope | a Java `DatabaseEventListener`; disabled when networked (`:43`). |
| TestLob | 742 | 47 | run (partial) | LOB storage (Keycloak stores LOBs); `testJavaObject` is Java serialization; `testLobDrop`, `testLobNoClose` and the block at `:1005` return under networked and are ported. |
| TestLobObject | - | - | not a test | helper of `TestLob`. |
| TestMaterializedView | 743 | 2 | run | `CREATE MATERIALIZED VIEW`. |
| TestMemoryUsage | 838 | 6 | out of scope | asserts JVM heap use. |
| TestMergeUsing | 744 | 4 | run | `MERGE USING`; the trigger class of the test is ported (`src/tools/junit_classes.rs`). |
| TestMultiConn | 745 | 5 | run | concurrent sessions, `SET THROTTLE` and `SHUTDOWN`; `SLEEP` is `java.lang.Thread.sleep` (`:49`, served by the class-name registry of section 6); `testConcurrentOpen`'s connection with a Java `DatabaseEventListener` fails and is only logged (`TestBase.logError`), as the method itself does. |
| TestMultiDimension | 746 | 4 | out of scope | `org.h2.tools.MultiDimension` called as Java functions; performance-timed. |
| TestMultiThread | 839 | 10 | run | concurrent schema changes, inserts, updates, views (Agroal's pattern); direct `jdbc:h2:` URL in one method. |
| TestMultiThreadedKernel | 747, 878 | 3 | run | concurrent reads. |
| TestOpenClose | 748 | 9 | run (partial) | open/close, `DB_CLOSE_DELAY`, locked-file messages (Keycloak's lifecycle); `testReconnectFast` uses a Java listener, `test1_1`, `testErrorMessageLocked` and `testErrorMessageWrongSplit` open direct URLs (ported in `tests/test_open_close.rs`, area 8, session 8d); `testBackup*` use `org.h2.tools.Backup` client-side. |
| TestOptimizations | 849 | 40 | run (partial) | planner; the networked block (everything before `if (config.networked) return;`) passes in both configurations (mem 23/23, file 24/24, an earlier change: `_ROWID_` conditions bound the scan cursor, `tests/rowid_scan_count.rs`); the 15 methods after that return are not reached by TestAll's networked configurations; they are ported in `tests/test_optimizations_1316.rs` (15 Rust tests over a file database; `testOptimizeInJoinSelect` uses a Java alias, ported without it; red first: `SET OPTIMIZE_REUSE_RESULTS` was unsupported, and now an uncorrelated deterministic derived table runs once per execution, `derived_query_reusable`, which `testQueryCacheSpeed` measures). |
| TestOutOfMemory | 850 | 5 | out of scope | JVM `OutOfMemoryError` handling. |
| TestPersistentCommonTableExpressions | 756 | 6 | run | file only (`:754-757`); recursive CTEs in views across reconnects. |
| TestPowerOff | 840 | 7 | ported | `setPowerOffCount` is an in-process fault hook on `memFS:` (`:53-79`); crash safety of the file store (section 5, area 11). |
| TestQueryCache | 843 | 3 | run | `QUERY_CACHE_SIZE`, cache reset on DDL; the session query cache (`SessionLocal.prepareLocal`) is ported, both methods pinned. |
| TestReadOnly | 749 | 6 | run (partial) | read-only files and `ACCESS_MODE_DATA=r`; `testReadOnlyInZip` needs the `zip:` file system (out). |
| TestRecursiveQueries | 750 | 5 | run | recursive `WITH`. |
| TestRights | 758 | 22 | run | users, roles, `GRANT`, the access checks of non-admin users; `testLinkedTableMeta` (linked table, legacy INFORMATION_SCHEMA) and `testSchemaOwner` (Java aggregate and trigger classes of the test) skipped with a reason, the latter's other statements in `tests/rights.rs`; `java.lang.Math.max` is served by the registry of section 6. |
| TestRunscript | 759 | 18 | run (partial) | `SCRIPT` / `RUNSCRIPT`; `testScriptExcludeTrigger`, `testScriptExcludeFunctionAlias`, `testDropReferencedUserDefinedFunction` are Java in the db; `testRunscriptFromClasspath` reads the client's classpath (out). |
| TestSelectTableNotFound | 753 | 9 | run | error messages. |
| TestSequence | 762 | 15 | run (partial) | sequences; `testConcurrentCreate` uses a Java alias. |
| TestSessionsLocks | 761 | 4 | run | `INFORMATION_SCHEMA.SESSIONS`/`LOCKS`, `CANCEL_SESSION`, `ABORT_SESSION`; expects `CONNECTION_BROKEN_1` when networked (`:174`). |
| TestSetCollation | 795 | 9 | run | `SET COLLATION`: `testDefaultCollator`, `testDeCollator`, `testCp500Collator` and the reopen tests are in `tests/set_collation.rs`; `testUrlParameter` and the four reopen tests (the URL's `COLLATION` on a file database) are in the same file (session 9e-3). Locale collations are ICU4X's CLDR ones, measured against the oracle in the same file. |
| TestSpaceReuse | 763 | 1 | run | file size after delete/insert cycles (the store's compaction landed with an earlier change; the SQL layer is untested here). |
| TestSpatial | 764 | 33 | run (1/1 on the harness) | `testSpatial` (all 30 sub-methods, file configuration; the memory one is disabled by the class) passes on the harness: the spatial indexes over the R-tree map (sections 10h, 10i) and the test class's Java aliases `geomFromText`, `getRandomGeometryTable`, `getObjectString`, `pointTable` and the `TableEnvelope` aggregate, ported in `junit_classes` (section 10j). `tests/test_spatial.rs` has the alias statements. |
| TestSpeed | 765 | 1 | out of scope | a timing printout, no assertion. |
| TestSQLInjection | 760 | 1 | run | `ALLOW_LITERALS`. |
| TestSubqueryPerformanceOnLazyExecutionMode | 895 | 6 | out of scope | lazy execution and wall-clock assertions. |
| TestSynonymForTable | 774 | 17 | run | `CREATE SYNONYM` (user SQL; ported by 0473). |
| TestTableEngines | 766 | 9 | out of scope | Java `TableEngine` implementations. |
| TestTempTables | 767 | 12 | run | local temporary tables ported (session-local, outside the schema and SYS; `tests/local_temporary_tables.rs`); global temporary tables not ported. |
| TestTransaction | 768 | 41 | run | commit/rollback, savepoints, `FOR UPDATE`, isolation: Keycloak's transactions; `testForUpdate2/3` skip when networked to save time (`:178`, `:251`) and are ported. |
| TestTriggersConstraints | 769 | 17 | run (partial) | constraint methods in scope (`testConstraints`, `testCheckConstraintErrorMessage`, `testMultiPartForeignKeys`, `testWrongDataType`); `testTriggers` ported (tests/test_triggers_constraints.rs, with `checkCommit`); other trigger methods not yet; `testTriggerAsSource` / `testTriggerAsJavascript` out (source triggers). |
| TestTwoPhaseCommit | 770 | 3 | ported | `PREPARE COMMIT` / in-doubt transactions after restart; disabled in memory/networked (`:32`). |
| TestView | 771 | 15 | run (partial) | views; `testSubQueryViewIndexCache` returns when networked (`:70`, ported); `testCacheFunction` uses a Java alias. |
| TestViewAlterTable | 772 | 12 | run | ALTER TABLE under views. |
| TestViewDropView | 773 | 8 | run | DROP VIEW behaviours. |

### 4.2 `jdbc/` (21) and `jdbcx/` (4)

In networked mode the JDBC objects are H2's client classes; what h2-rs answers is the server side (results, types,
generated keys, metadata queries, errors). Methods that touch only client classes are reported client-only.

| Class | TestAll | Methods | Verdict | Reason |
|---|---|---|---|---|
| TestBatchUpdates | 777 | 17 | run (partial) | batches (Hibernate batches inserts); `testExecuteCall` uses a Java alias. |
| TestCallableStatement | 778 | 11 | run (partial) | `CALL`; Java-alias methods out (`testClassLoader`, `testArrayArgument`, `testArrayReturnValue`, ...). |
| TestCancel | 779 | 7 | run | `Statement.cancel`, query timeouts. |
| TestConcurrentConnectionUsage | 780 | 2 | run | one connection from several threads. |
| TestConnection | 781 | 19 | run | auto-commit, isolation, client info. |
| TestDatabaseEventListener | 782 | 7 | out of scope | Java `DatabaseEventListener`. |
| TestDriver | 835 | 4 | out of scope | `org.h2.Driver` URL handling is client code; direct `jdbc:h2:` URLs. |
| TestGetGeneratedKeys | 791 | 43 | run | generated keys (Hibernate identity inserts). |
| TestJavaObjectSerializer | 836 | 3 | out of scope | Java serialization in the db. |
| TestLobApi | 783 | 6 | run | Blob/Clob over a session. |
| TestManyJdbcObjects | 785 | 4 | run | many connections and nested results. |
| TestMetaData | 786 | 24 | run | `DatabaseMetaData` (Hibernate/Liquibase read it; h2-rs ports the result sets). |
| TestNativeSQL | 787 | 6 | out of scope | `Connection.nativeSQL` is client-only text rewriting. |
| TestPreparedStatement | 788 | 60 | run (partial) | parameters and types; Java-alias and `JAVA_OBJECT` serialization methods out (`testUUIDAsJavaObject`, ...). |
| TestResultSet | 789 | 37 | run | result types and conversions. |
| TestSQLXML | 784 | 5 | run | SQLXML over CLOB. |
| TestStatement | 790 | 11 | run | statements, savepoints, identifiers; `testTraceError` returns when networked (`:82`, trace file: out). |
| TestTransactionIsolation | 792 | 5 | run | isolation levels and row locks. |
| TestUpdatableResultSet | 793 | 11 | run | updatable results (server-side row identity). |
| TestUrlJavaObjectSerializer | 844 | 1 | out of scope | Java serialization in the db. |
| TestZloty | 794 | 3 | run | `NUMERIC` edge values. |
| TestConnectionPool | 798 | 10 | out of scope | `JdbcConnectionPool` is client code; Keycloak pools with Agroal. |
| TestDataSource | 799 | 6 | out of scope | `JdbcDataSource` / XA data source objects are client code; direct URLs. |
| TestXA | 800 | 6 | run | XA maps to `PREPARE COMMIT` / `COMMIT TRANSACTION` on the server. |
| TestXASimple | 801 | 4 | run (partial) | `testTwoPhase` returns in memory/networked (`:41`) and is ported with `TestTwoPhaseCommit`. |

### 4.3 `mvcc/` (6), `rowlock/` (1), `recover/` (1), `scripts/` (1), `auth/` (1)

| Class | TestAll | Methods | Verdict | Reason |
|---|---|---|---|---|
| TestMvcc1 | 808 | 2 | run | MVCC visibility between sessions. |
| TestMvcc2 | 809 | 6 | run | concurrent insert/update, `FOR UPDATE`. |
| TestMvcc3 | 810 | 7 | run | failed updates, rollback, `CREATE TABLE AS`. |
| TestMvcc4 | 811 | 2 | ported | returns at once when networked (`:37`); `FOR UPDATE` with concurrent updates. |
| TestMvccMultiThreaded | 812 | 5 | run | concurrent `MERGE`, `FOR UPDATE`, updates. |
| TestMvccMultiThreaded2 | 813 | 2 | run | `FOR UPDATE` under concurrency. |
| TestRowLocks | 814 | 2 | run | row-level locks. |
| RecoverLobTest | 882 | 2 | out of scope | the `org.h2.tools.Recover` command-line tool. |
| TestScript | 711 | 3 | run | already run by `tests/h2_scripts.rs` (section 6). |
| TestAuthentication | 971 | 11 | out of scope | external authenticators (JAAS realms, Java credential validators, XML config). |

### 4.4 `server/` (5)

| Class | TestAll | Methods | Verdict | Reason |
|---|---|---|---|---|
| TestAutoServer | 804 | 5 | out of scope | `AUTO_SERVER` mixed mode; Keycloak's URL has none. |
| TestInit | 734 | 1 | run | the `INIT=` URL setting runs a script on connect (user-reachable through `db-url`). |
| TestJakartaWeb | 846 | 2 | out of scope | the web console. |
| TestNestedLoop | 805 | 1 | run | nested result sets on one session. |
| TestWeb | 845 | 10 | out of scope | the web console. |

### 4.5 `store/` (22)

| Class | TestAll | Methods | Verdict | Reason |
|---|---|---|---|---|
| TestBenchmark | - | 7 | out of scope | not registered; benchmarks. |
| TestCacheConcurrentLIRS | 908 | 2 | out of scope | the page cache is not visible in files or results (keycloak-rs testing seam 5: unit tests only for wire-visible modules). |
| TestCacheLIRS | 909 | 14 | out of scope | `tools:dev/cache`, not in the jar; same reason. |
| TestCacheLongKeyLIRS | 910 | 13 | out of scope | same reason. |
| TestDataUtils | 911 | 12 | ported | `tests/data_utils.rs`, all methods. |
| TestDefrag | 892 | 2 | out | `SHUTDOWN DEFRAG` itself works now (`tests/compact.rs` compares file sizes with H2's), but the test is enabled only for `config.big` (10 million rows, a 4 GB file) and repeats with `cipher=AES`, which h2-rs's databases do not support. |
| TestFreeSpace | 912 | 5 | ported | `FreeSpaceBitSet` decides where chunks go in the file; `tests/test_free_space.rs` ports `testSimple` and `testRandomized` (2 of 2 that `test()` runs) with the reference `FreeSpaceList` / `FreeSpaceTree`; the performance and memory methods run only from `main`. |
| TestKillProcessWhileWriting | 913 | 3 | ported | MVStore under `FilePathUnstable` write failures (area 11). |
| TestMVRTree | 914 | 10 | ported | `tests/test_mv_rtree.rs`: the 8 methods `test()` runs, all pass (section 10i); `render` (a PNG) is a debugging aid and out. Own tests exchange R-tree map files with H2. |
| TestMVStore | 915 | 61 | ported (partial) | 50 ported in `tests/test_mvstore.rs` (all pass; an earlier change added `testWriteBuffer`, `testWriteDelay`, `testBackgroundExceptionListener`, `testEncryptedFile`, `testVolatileMap` and `testFastDelete`: auto-commit by unsaved memory, `SharedMvStore`'s background writer, `FileEncrypt`; an earlier change added `testCompact`, `testCompactFully`, `testCompactMapNotOpen`, `testTruncateFile`, `testFileHeaderCorruption` and made `testReuseSpace` green; the version history and rollback methods `testRollback`, `testRollbackInMemory`, `testRollbackStored`, `testRemoveMapRollback`, `testRenameMapRollback`, `testVersionsToKeep`, `testVersionsToKeep2`, `testOldVersion`, `testExampleMvcc`, `testVersion` came with an earlier change); `testObjects`, `testLargeImport`, `testCustomMapType` (ObjectDataType, test map types), `testProvidedFileStoreNotOpenedAndClosed`, `testInvalidSettings` (pluggable file store), `testCloseTwice` (close by value) out; the rest that concern the file format, maps, versions, compaction, rollback and recovery are in scope; `testOffHeapStorage`, `testCacheInfo`, `testCacheSize` and the performance methods are out (no off-heap store, cache not visible). |
| TestMVStoreBenchmark | 916 | 3 | out of scope | performance and heap comparisons. |
| TestMVStoreCachePerformance | - | 2 | out of scope | not registered; performance. |
| TestMVStoreConcurrent | 966 | 19 | ported (partial) | `tests/test_mvstore_concurrent.rs`: 14 of the 16 methods `test()` reaches, with upstream's inputs; the threads share a `SharedMvStore` and take its lock per call, so interleavings are between calls (the file header lists the per-test differences: temporary files for `memFS:`, no version-usage tokens, `FileStore.backup` as `MvStore::backup` without the zip container, `close()` between two calls of the other thread). The `testInterruptReopen*` methods depend on Java thread interruption of NIO channels (out). New in the store: `ObjectDataType` `Long` and `byte[]`, `MvStore::backup`, `MvStore::close_in_place` / `SharedMvStore::close_shared`. |
| TestMVStoreStopCompact | 917 | 2 | ported | `tests/test_mvstore_stop_compact.rs`: with the background writer (`SharedMvStore`, `autoCommitDelay` 100) the file stops being written within a few seconds and compaction costs fewer than 90 writes; passed without a store change. |
| TestMVStoreTool | 918 | 4 | ported (partial) | `tests/test_mvstore_tool.rs`: `compact` and `rollback` ported over `mvstore::tool` (new: `compact`, `compact_in_place`, `rollback`); `testCompact` fills its R-tree map since an earlier change (the compactions are given the map's types) and compares the stores properly (upstream's `assertEquals` compares `a` with itself); H2 reads the tool's files (own test). `dump` is a tool's text output (out). |
| TestMVTableEngine | 868 | 36 | run (partial) | the SQL layer on MVStore: LOB reuse, many transactions, unique and secondary indexes, `RETENTION_TIME`; methods that open `MVStore` on the file read with H2's own classes, which is interop and stays in; `testNoRetentionTime` uses a Java listener. Runs in `testAdditional` only, which is never networked; the harness runs it networked like the rest. |
| TestObjectDataType | 919 | 3 | out of scope | `ObjectDataType` serializes Java objects; H2's database maps never use it (h2-rs's ports use `ValueDataType`). |
| TestRandomMapOps | 920 | 3 | ported | random map operations against a reference `TreeMap`, with the same `Random` seeds. |
| TestShardedMap | - | 4 | out of scope | not registered; `tools:dev/cluster`. |
| TestSpinLock | 921 | 1 | out of scope | a Java memory-model check, no H2 code. |
| TestStreamStore | 922 | 14 | ported | the stream store holds LOBs in the file; `src/mvstore/stream_store.rs`, `tests/test_stream_store.rs`: 11 of the 12 `test()` runs ported and passing (`testSaveCount` since an earlier change: auto-commit by unsaved memory, with the buffer halved because this port's map holds `ByteArray` values where H2's `ObjectDataType` counts a `byte[]` twice), `testReadCount` out (page cache size). |
| TestTransactionStore | 923 | 19 | ported (partial) | 16 tests ported in `tests/test_transaction_store.rs` (`testTwoPhaseCommit` and `testHCLFKey` in session 2: prepared and named transactions through an `ObjectDataType` subset: null, Integer, String, Object[]; the four tests that run threads on one store, `testConcurrentAdd`, `testConcurrentAddRemove`, `testStoreMultiThreadedReads`, `testDeadLock`, in session 3 through `SharedTransactionStore`: the store behind a mutex with H2's lock waits and deadlock detection); `testCompareWithPostgreSQL` needs a PostgreSQL server (out). |

### 4.6 `unit/` (64)

| Class | TestAll | Methods | Verdict | Reason |
|---|---|---|---|---|
| TestAnsCompression | 928 | 4 | out of scope | `tools:dev/util`, not in H2's database. |
| TestAutoReconnect | 869 | 3 | out of scope | `AUTO_RECONNECT` over TCP / `AUTO_SERVER`. |
| TestBinaryArithmeticStream | 929 | 7 | out of scope | `tools:dev/util`. |
| TestBinaryOperation | 930 | 4 | ported | result types of `+ - * /` (`BinaryOperation` type inference, visible in result metadata). |
| TestBitStream | 931 | 6 | out of scope | `tools:dev/util`. |
| TestBnf | 870 | 3 | out of scope | BNF auto-completion for the console. |
| TestCache | 871 | 4 | out of scope | `CacheLRU` and heap sizes; `testCacheDb` only times `CACHE_SIZE`. |
| TestCharsetCollator | 932 | 7 | ported | `CHARSET_` collations of `SET COLLATION` (`tests/set_collation.rs`: byte order of the charset, signed bytes, SECONDARY ignoring case). |
| TestClassLoaderLeak | - | 1 | out of scope | not registered; JVM class loaders. |
| TestCollation | 872 | 1 | run | `SET COLLATION` errors (`tests/set_collation.rs::errors`). |
| TestCompress | 873 | 9 | ported (partial) | LZF/Deflate parts ported (`tests/compress.rs`); `testDatabase` (SQL `COMPRESS`) runs in the harness; `CompressTool` stream framing and `testMultiThreaded` out. |
| TestConcurrentJdbc | 927 | 1 | out of scope | Java thread interruption of JDBC calls; direct URL. |
| TestConnectionInfo | 874 | 5 | ported | URL and settings parsing (`ConnectionInfo`; h2-rs `src/engine/session.rs`). |
| TestDate | 964 | 10 | ported (partial; tests/test_date.rs) | `DateTimeUtils` and the date-time values; the `java.sql.Date`/`Time` conversion methods are client-only (out). |
| TestDateIso8601 | 933 | 16 | ported | ISO week and day-of-week functions. |
| TestDateTimeTemplate | 934 | 20 | ported (tests/test_date_time_template.rs) | `TO_CHAR`/`TO_DATE`-style templates (`CAST ... FORMAT`). |
| TestDateTimeUtils | 965 | 14 | ported (partial; tests/test_date_time_utils.rs) | date values, intervals, time-zone offsets. |
| TestDbException | 935 | 2 | out of scope | the mapping to `java.sql` exception classes is client code. |
| TestExit | 875 | 1 | out of scope | JVM shutdown hooks (`DB_CLOSE_ON_EXIT`; Keycloak sets FALSE); a child JVM. |
| TestFile | 936 | 1 | out of scope | the legacy `FileStore` random-access test. |
| TestFileLock | 876 | 6 | ported (partial; an earlier change: `testFsFileLock` in `tests/test_file_lock.rs`) | a second Keycloak on the same `data/h2`: `testFsFileLock` (`FILE_LOCK=FS`, the default without `AUTO_SERVER`, `main:engine/Database.java:244-246`) is in scope; `testFutureModificationDate`, `testSimple` and `test(boolean)` drive `org.h2.store.FileLock`'s `.lock` file protocol (`FILE`/`SOCKET`), which only `AUTO_SERVER` or an explicit `FILE_LOCK` selects (out). |
| TestFileLockProcess | 891 | 2 | ported (`tests/test_file_lock_process.rs`, children are `src/bin/h2-lock-child.rs`) | the same lock across processes (Rust child processes instead of child JVMs); disabled when networked (`:52`). |
| TestFileSystem | 937 | 24 | out of scope | H2's pluggable `FilePath` (zip, split, memFS, nio, encrypt, classpath); Keycloak opens a plain file. |
| TestFtp | 938 | 2 | out of scope | `tools:dev/ftp`. |
| TestGeometryUtils | 939 | 27 | ported (tests/test_geometry_utils.rs, 16 of 16) | EWKB/EWKT parsing and output (h2-rs `src/util/geometry.rs`); JTS is replaced by H2's own answers on the jar, the JTS-object assertions are out. |
| TestIntArray | 941 | 4 | out of scope | a Java collection helper. |
| TestIntPerfectHash | 942 | 2 | out of scope | `tools:dev/hash`. |
| TestInterval | 940 | 45 | ported (tests/test_interval.rs) | `org.h2.api.Interval` factories and limits, the same rules as INTERVAL values. |
| TestJakartaServlet | 884 | 1 | out of scope | the console servlet. |
| TestJmx | 877 | 1 | out of scope | JMX. |
| TestJsonUtils | 943 | 14 | ported (tests/test_json_utils.rs, 4 of 5) | JSON parsing and output (`src/util/json.rs`); `testTargetErrorDetection` (the targets as event consumers) is out. |
| TestKeywords | 944 | 5 | ported (partial) | keywords and identifiers in the `Tokenizer`/`Parser`; the method that scans compiled classes with ASM is out. |
| TestLocale | 837 | 3 | run | upper/lower case under the Turkish locale, dates in the Japanese locale. |
| TestMathUtils | 945 | 3 | out of scope | Java random/`nextPowerOf2` helpers. |
| TestMemoryEstimator | - | 3 | out of scope | not registered; heap estimates. |
| TestMemoryUnmapper | 946 | 1 | out of scope | Java NIO buffer unmapping. |
| TestMode | 947 | 8 | out of scope | client-info property names per mode, a client-side JDBC table. |
| TestMultiThreadedKernel | - | 1 | out of scope | never run (TestAll imports the `db` class). |
| TestMVTempResult | 924 | 1 | out of scope | spills results to disk inside a child JVM with `-Xmx` (heap-driven). |
| TestNetUtils | 967 | 6 | out of scope | TCP socket helpers. |
| TestObjectDeserialization | 948 | 2 | out of scope | Java deserialization. |
| TestOverflow | 949 | 3 | ported | arithmetic overflow rules of values. |
| TestPageStoreCoverage | 879 | 8 | run | persistent databases through SQL: long transactions, read-only, `BACKUP`, trim (the name is historical). |
| TestPattern | 968 | 4 | ported | `LIKE` pattern compilation (`CompareLike`). |
| TestPerfectHash | 950 | 2 | out of scope | `tools:dev/hash`. |
| TestPgServer | 880 | 13 | out of scope | the PostgreSQL wire server. |
| TestRecovery | 881 | 6 | out of scope | the `Recover` tool. |
| TestReopen | 503 (mode) | 1 | out of scope | the `reopen` mode over `FilePathRec`. |
| TestSampleApps | 894 | 2 | out of scope | runs `org.h2.samples` programs (Java functions, triggers, tools). |
| TestScriptReader | 951 | 3 | ported (tests/test_script_reader.rs, 2 of 2) | statement splitting of `RUNSCRIPT` input (`command::runscript::ScriptReader`). |
| TestSecurity | 952 | 10 | ported | SHA-256, SHA3, PBKDF2, HMAC, AES/XTEA block ciphers (password hashes, `HASH`, `ENCRYPT`); `testConnectWithHash` runs through SQL. |
| TestServlet | 883 | 1 | out of scope | the console servlet. |
| TestShell | 953 | 2 | out of scope | the `Shell` tool. |
| TestSort | 954 | 2 | out of scope | `tools:dev/sort`. |
| TestStreams | 955 | 3 | out of scope | `LZFInputStream`/`LZFOutputStream` are not used by the database. |
| TestStringCache | 969 | 6 | out of scope | a JVM string interning cache. |
| TestStringUtils | 956 | 14 | ported (tests/test_string_utils.rs, 6 of 11) | `StringUtils` parts with SQL-visible output (hex, padding, `XML*` functions, trim, truncate); URL and Java-string helpers out except what `ConvertTraceFile` uses (`tests/convert_trace_file.rs`). |
| TestTimeStampWithTimeZone | 885 | 9 | run | `TIMESTAMP WITH TIME ZONE` through SQL. |
| TestTools | 893 | 20 | out of scope | command-line tools (Server, Console, Backup, Restore, Recover, ChangeFileEncryption, Script, RunScript, ConvertTraceFile, DeleteDbFiles). `ConvertTraceFile` is ported separately and checked against the real H2 (`tests/convert_trace_file.rs`). |
| TestTraceSystem | 957 | 6 | out of scope | the trace file writer (`TRACE_LEVEL_FILE`; Keycloak sets none). |
| TestUpgrade | 959 | 2 | out of scope | downloads older H2 jars to upgrade 1.x files. |
| TestUtils | 958 | 10 | out of scope | Java reflection and I/O helpers. |
| TestValue | 886 | 21 | run (partial) | value conversion and comparison through SQL; methods that build `Value` objects on a client-side `SessionLocal` are ported where their inputs and outputs are SQL-visible (`testTypeInfo*`, `testModulus*`); `testDataType` with Java classes out. |
| TestValueMemory | 970 | 3 | out of scope | JVM heap estimates of values. |

### 4.7 `synth/` (30)

| Class | TestAll | Methods | Verdict | Reason |
|---|---|---|---|---|
| TestBtreeIndex | 818, 521 | 4 | run | random index operations checked against expectations. |
| TestConcurrentUpdate | 819 | 3 | run | concurrent updates and shutdown. |
| TestCrashAPI | 821, 509 | 2 | out of scope | random JDBC API calls with Java triggers and tools; skips networked (`:146`, `:159`). |
| TestDiskFull | 820 | 1 | ported | write failures under `FilePathUnstable` (area 11). |
| TestFuzzOptimizations | 822 | 4 | run | random queries, with and without indexes, compared. |
| TestHalt / TestHaltApp | 530 (mode) | - | out of scope | manual `halt` mode, child JVMs. |
| TestJoin | 518 (mode) | 2 | out of scope | manual `join` mode, compares with other databases. |
| TestKill / TestKillProcess | 513 (mode) | 1 | out of scope | manual `kill` mode. |
| TestKillRestart | 825 | 1 | ported | killed child process, then reopen; returns when networked (`:30`); Rust child processes (area 11). |
| TestKillRestartMulti | 826 | 3 | ported | same, with several connections (`:70`). |
| TestLimit | 823 | 1 | run | `LIMIT`/`OFFSET` combinations. |
| TestMultiThreaded | 827 | 1 | run | random multi-threaded statements. |
| TestNestedJoins | 829 | 4 | run (2/2 on the harness) | `testCases`, `testRandom` pass; `testCases2` is commented out of H2's own `test()` and is run as `tests/nested_join_plans.rs` against H2. A constant-true `ON` of an outer join leaves no join condition, so the plan prints `1=1`. |
| TestOuterJoins | 828 | 3 | run (2/2 on the harness) | `testCases`, `testRandom` pass (PostgreSQL comparison only if one is configured). |
| TestPowerOffFs / TestPowerOffFs2 | - | 1 / 4 | out of scope | not registered. |
| TestRandomCompare | 824 | 3 | run (1/2 on the harness) | `testRandom` passes; `testCases` is in `skip.txt` (direct `jdbc:h2:mem:temp` URL and a linked table); its part up to the linked table is `tests/nested_join_plans.rs` against H2. |
| TestRandomSQL | 842, 516 | 3 | out of scope | grammar fuzzing from the BNF; returns when networked (`:35`). |
| TestReleaseSelectLock, TestSimpleIndex, TestThreads | - | 1 / 3 / 1 | out of scope | not registered. |
| TestTimer | 532 (mode) | 1 | out of scope | manual endless mode. |
| sql/TestSynth | 511 (mode) | 3 | out of scope | manual mode comparing with other databases. |
| thread/TestMulti (+ TestMultiThread, TestMultiNews, TestMultiNewsSimple, TestMultiOrder) | 528 (mode) | 1 | out of scope | manual `multiThread` mode and its workloads. |

### 4.8 `poweroff/` (5)

`TestReorderWrites` (`:841`): **ported (partial)**: `testMVStore` (MVStore under reordered, partly lost writes;
area 11); `testFileSystem` tests `FilePathReorderWrites` itself (out). `Test`, `TestWrite`, `TestRecover`,
`TestRecoverKillLoop`: **out of scope**: stand-alone programs for real power-off experiments, not registered.

### 4.9 Never registered

Out of scope because upstream never runs them, except `TestIssue_3040` (run, 4.1): `db/TestLIRSMemoryConsumption`,
`store/TestBenchmark`, `store/TestMVStoreCachePerformance`, `store/TestShardedMap`, `synth/TestPowerOffFs`,
`synth/TestPowerOffFs2`, `synth/TestReleaseSelectLock`, `synth/TestSimpleIndex`, `synth/TestThreads`,
`unit/TestClassLoaderLeak`, `unit/TestMemoryEstimator`, `unit/TestMultiThreadedKernel`, `bench/TestPerformance`,
`bench/TestScalability`, the four `poweroff` programs, and `todo/` (`TestDiskSpaceLeak`, `TestDropTableLarge`,
`TestLinkedTableFullCondition`, `TestTempTableCrash`, `TestUndoLogLarge`: upstream's own open problems).

### 4.10 Tally

Of the 201 classes TestAll registers: **run** 94 (25 of them partial), **ported** 38 (11 partial; `TestDataUtils`
and `TestFreeSpace` done, `TestStreamStore` all but one, `TestMVStore`, `TestTransactionStore`, `TestCompress` started), **out of scope** 69. Plus `TestIssue_3040`
(run). The counts are by class; per-method counts come from the harness (section 3) and the ports.

## 5. The in-scope classes as areas (proposed children of 0472, in order)

Each area is one ticket. The `run` areas start with a measured run on the harness; an area that proves larger than
a session splits by class. Method counts are declared `test*` methods.

1. **MVStore and TransactionStore ports** (ported; no harness needed; the file format Keycloak's data lives in):
   the remaining in-scope methods of `TestMVStore` (53 left), `TestTransactionStore` (`testTwoPhaseCommit` and the
   multi-threaded ones), `TestStreamStore` (14), `TestRandomMapOps` (3), `TestFreeSpace` (2). Likely two sessions;
   split MVStore from the rest if so. Session 1: `TestFreeSpace` and `TestStreamStore` done,
   `TestMVStore` 8 → 29; left: `TestMVStore`'s versions, rollback, compaction, encryption, background writer and
   memory-accounting methods, `TestRandomMapOps` (compaction), `TestTransactionStore`'s multi-threaded methods.
   Session 3: `TestTransactionStore`'s four threaded methods (`SharedTransactionStore`).
   Session 4: `TestMVStore`'s version history and rollback (`MapState`'s root history,
   `MvStore::rollback_to`, `open_version`): 10 methods, `TestMVStore` 29 -> 39 of its 61.
   Session 4: `TestMVStore`'s version history and rollback (`MapState`'s root history,
   `MvStore::rollback_to`, `open_version`): 10 methods, `TestMVStore` 29 → 39 of its 61.
   Session 2: `TestTransactionStore` `testTwoPhaseCommit` and `testHCLFKey` (prepared transactions need
   `ObjectDataType` for the `openTransactions` map: a subset is ported); every method left in `TestMVStore` waits
   for version history, compaction or the auto-commit and unsaved-memory accounting.
   Session 5: auto-commit by unsaved memory, the background writer (`SharedMvStore`), `FileEncrypt`
   file encryption, volatile maps; `testWriteBuffer`, `testWriteDelay`, `testBackgroundExceptionListener`,
   `testEncryptedFile`, `testVolatileMap`, `testFastDelete` and `TestStreamStore.testSaveCount`: `TestMVStore` 44 -> 50
   of its 60.
2. **h2-rs TCP server** (code): section 3 item 1. Done when H2's client jar connects with
   `jdbc:h2:tcp://localhost:9192/mem:x` and `..././data/x`, runs statements, fetches results and LOBs, cancels.
   Status: `src/server/` and the `h2-tcp-server` binary (`-tcpPort`, `-baseDir`, `-ifExists`,
   `-ifNotExists`, `-tcpAllowOthers`; `cargo run --bin h2-tcp-server -- -tcpPort 9192 -ifNotExists` for the
   harness). `tests/tcp_server.rs` drives H2's client jar against `org.h2.tools.Server` and against h2-rs with the
   same script (`tests/fixtures/tcp/TcpDriver.java`) and requires identical transcripts: statements, errors,
   prepared statements, batches, fetch-size paging, two sessions and a rollback, inline and fetch-on-demand LOBs,
   cancel and query timeout, `-ifNotExists` / default refusal / `IFEXISTS`, absolute and relative `-baseDir`.
   Lock waits between sessions: every session still runs on the one engine thread, so a statement
   that meets a row or key held by another session's open transaction fails at once, rolled back to its savepoint;
   the store keeps the conflict (`TransactionStore::take_conflict`), the engine thread parks the operation as
   `Transaction.waitFor` (registered, so deadlock detection sees it) and serves the other connections, and runs it
   again when the holder commits, rolls back or rolls back to a savepoint; a deadlock victim gets `DEADLOCK_1` with
   its transaction rolled back, a wait past the lock timeout gets H2's error (`LOCK_TIMEOUT_1` of the row lock, or
   `filterConcurrentUpdate`'s `LOCK_TIMEOUT_1` for an insert). UPDATE, DELETE and MERGE USING lock each row as H2's
   `table.lockRow(session, row, -1)` does. `tests/tcp_server.rs`'s `locks` scenario checks it against H2's server.
   Differences by construction: a waiting statement runs again from its start (a sequence or identity value it took
   before the wait is taken again). Since an earlier change a batch item that meets a lock waits (the batch parks at
   that item), and DDL that H2 locks exclusively (CREATE INDEX, ADD CONSTRAINT, ALTER TABLE ... COLUMN, TRUNCATE,
   DROP TABLE) waits for the open transactions of other sessions on its table; `tests/tcp_server.rs`'s `waits`
   scenario checks both, and that a cancel or query timeout does not end a wait in H2 either. Since an earlier change
   DML and readers wait for a table another session holds exclusively (transactional DDL: `ALTER TABLE ... SET
   REFERENTIAL_INTEGRITY`), and a table lock wait runs `MVTable.checkDeadlock` from its second attempt: a cycle of
   table lock waits answers `DEADLOCK_1` with `getDeadlockDetails` (session serial ids, server thread names) to the
   session that finds it, the first waiter as in H2; row lock waits take no part in it (`tablelocks` scenario). Not
   ported: the FIFO order of `waitingSessions` between two waiters for one table, and waits for the `SYS` meta lock
   (`lockMeta` never conflicts here). The engine thread also ticks the background writer of
   the file databases it serves (H2's default `WRITE_DELAY` of 500 ms), so a commit no longer writes a chunk: before,
   TestMultiThread `file` (25 x 1000 committed inserts) wrote 25 000 chunks and outlasted the class timeout.
   Since an earlier change the server answers generated keys (`CommandContainer.executeUpdateWithGeneratedKeys`:
   identity, non-constant default and primary key columns, or the requested column numbers / names, from the
   statement's FINAL rows; a batch merges its items' keys as `MergedResult`), sends each parameter's type as
   `Parameter.setColumn` binds it (comparison with a column, IN list, INSERT values, UPDATE SET, MERGE USING insert
   values) and the statement's `Prepared.getType()`, and ports `SessionLocal.modificationId` /
   `Database.remoteSettingsId` with `getState(old)` per operation and `INFORMATION_SCHEMA.SESSION_STATE`, which the
   client reads after a state change; `tests/tcp_server.rs`'s `keys`, `state` and `params` scenarios check them.
   Since an earlier change `GET_JDBC_META` answers every `DatabaseMetaRemote` code as `DatabaseMetaServer` does
   (the scalar codes as one `RESULT` row, the result sets from `jdbc::meta`'s port of `DatabaseMetaLocal`, which now
   covers views, synonyms, temporary and INFORMATION_SCHEMA tables, rights, keys, `getTypeInfo` and procedure
   columns); `tests/tcp_server.rs`'s `meta` scenario checks every code.
   Gaps, all recorded for the harness: `COMMAND_GET_META_DATA` runs the query with NULL parameters; generated keys of a
   data change statement on a view are empty; no SSL, no `-tcpPassword` shutdown, no `CIPHER`.
3. **JUnit harness and tallies** (code): section 3 items 2 to 5; verbatim sources in `tests/fixtures/h2-junit/`,
   the agent, the skip list with a reason per method, the engine guard, the two configurations, a per-class
   ported/total/passing line in CI.
   Status: `tests/h2_junit.rs`, `tools/h2-junit/` (agent, recorder, runner, `deps.txt` +
   `fetch-deps`), sources in `tests/fixtures/h2-junit/{test,tools}` (all 338 test sources and the 17 tools sources
   TestAll compiles against), `classes.txt` (73 run classes of areas 4-8 and 10, both configurations; TestMultiThread
   was out until 1119 because it hung on lock waits, its `file` configuration until 1123 because of a chunk write
   per commit; TestMvccMultiThreaded and TestMvccMultiThreaded2 are `alone` since an earlier change: run after the
   others with nothing beside them, as TestAll runs every test, because their `LOCK_TIMEOUT=50` waits lose to CPU
   and JVM stalls when four class runs share the machine, H2 2.3.230's own server more often than h2-rs: 16 of 16
   vs 10 of 16 for testConcurrentUpdate in that shape; run alone, file, 12 CPU spinners: 0 of 25 each),
   a SIGSTOP/SIGCONT stall of the server (80 ms every 40 ms) makes testConcurrentUpdate hang in H2 2.3.230's own
   server just as in h2-rs (`mem`, 10 runs each, 25 s limit: jar 6 failed with the lock timeout
   and 4 hung, h2-rs 3 failed, 5 hung, 2 passed; every hang has `tasks[0]` at the test's `CyclicBarrier.await`
   (TestMvccMultiThreaded.java:162) and the main thread in `tasks[0].get()`, because `tasks[1]` died on `Timeout
   trying to lock table "TEST"` and nothing in H2 breaks or times out the barrier: it is the test, not the engine),
   `skip.txt`, `coverage.txt`. Per class `make test` prints `run <n>/<declared> upstream
   methods on h2-rs, passing <p>/<n>; <c> client-only, <s> skipped, <r> not reached`. Findings of the first run: every
   URL TestDb builds carries `MAX_COMPACT_TIME=0`, which h2-rs turned into a `SET` H2 never issues (fixed: the
   `DbSettings` keys are left to the database, `src/engine/session.rs`; since an earlier change every key is read as
   H2's `DbSettings` reads it, `src/engine/db_settings.rs`, the TCP interop scenario `dbsettings` checks them against
   H2's own server: identifier case, `CASE_INSENSITIVE_IDENTIFIERS`, `DEFAULT_ESCAPE`, `DROP_RESTRICT`,
   `MAX_QUERY_TIMEOUT`, `ZERO_BASED_ENUMS`, `IGNORE_CATALOGS`; `DEFAULT_TABLE_ENGINE` refuses to open the database
   because h2-rs runs no Java table engine); TestView.testManyViews overflowed the engine
   thread's stack (fixed: 256 MiB reserved, `src/server/mod.rs`). How the harness counts: a method is the worst of its
   top-level calls; a `test*` method called from another one belongs to its caller; a method that sent no request
   to the server (`Transfer.flush`, so a connection `test()` opened and the method only used counts) is
   client-only; `not reached` are declared methods never called at top level (early returns under
   `networked`, helpers with arguments called only from other methods, a class aborted by a failure in `test()`).
   A failure can leave connections open, and H2's own run, which stops at the first failure, never runs a later
   method beside them. Left open, they kept the failed method's database open on the server (later methods failed on
   its leftovers, `Table "TEST" already exists`), and when a GC let H2's client close them (`JdbcConnection.closeOld`)
   in the middle of a later method that had deleted the database files, a file database reopened empty: the pins
   `TestLob file TestLob.testLob` and `TestMultiConn file TestMultiConn.testCommitRollback` failed on GC timing. So when a method fails, the agent closes what it leaked at once, as `closeOld` would
   after a GC: it runs a GC and closes the session of every connection the method opened that the GC cleared
   (`tools/h2-junit/Recorder.java`). A connection the class still holds (a field the next method goes on with) stays
   open, and a passing method's unclosed connection stays the GC's, as in H2.
   Two methods assert against the clock and lose to a stall of the host (the pins
   `TestQueryCache file test1`/`testClearingCacheWithTableStructureChanges` and `TestMvccMultiThreaded testConcurrentUpdate`
   went red in one `make test` on a loaded host, and green alone minutes later; the five `TestPersistentCommonTableExpressions
   [mem]` lines in the same log are not pins: a `mem:` database closes with its last session, so they fail every time).
   `TestQueryCache.test1` asserts that two of the last three of 1005 prepares, which hit the query cache (~2.5 ms),
   beat the one that parsed (~6 ms); `testConcurrentUpdate` runs under `LOCK_TIMEOUT=50`. H2 2.3.230's own server fails
   both under a stall of its process (`SIGSTOP`/`SIGCONT`, 20 ms every 1 ms: `a: 2 is not smaller than b: 1`; 80 ms
   every 40 ms: `Timeout trying to lock table "TEST"`), and neither fails under 30 CPU spinners or 8 parallel runs, so
   no engine or GC mechanism is behind them. `tests/fixtures/h2-junit/timing.txt` lists them with that evidence;
   when a listed method fails, or the class is killed by the time limit without it (the barrier of
   `testConcurrentUpdate` leaves a thread waiting for ever when the other loses), `tests/h2_junit.rs` runs the class
   again in a fresh directory against a fresh server, at most 3 runs in all. The last run is the result (nothing is
   mixed between runs), so a method that fails every time fails, and a failure of any unlisted method is final in its
   first run. The tally line says `(attempt n of 3: a timing-listed method failed)` when it took more than one.
4. **Transactions, locking and concurrency** (run): `TestTransaction`, `TestMvcc1`-`3`, `TestMvccMultiThreaded`,
   `TestMvccMultiThreaded2`, `TestRowLocks`, `TestTransactionIsolation`, `TestMultiConn`, `TestMultiThread`,
   `TestMultiThreadedKernel`, `TestConcurrentUpdate`, `TestMultiThreaded`, `TestConcurrentConnectionUsage`,
   `TestSessionsLocks`, `TestDeadlock`, `TestExclusive`, `TestCancel`, `TestXA`, `TestXASimple`; ported:
   `TestMvcc4`, `TestAnalyzeTableTx`, `TestTwoPhaseCommit`. README's "lock waits between sessions" gap is here.
   Status: every run class of the area is in `classes.txt` (`TestMultiThreadedKernel`, `TestXA`,
   `TestXASimple`, `TestConcurrentUpdate`, `synth.TestMultiThreaded` joined; the last declares no `test*` method). Fixed:
   `SET CACHE_SIZE` (stored); `SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL` commits first
   (`SessionLocal.setIsolationLevel`); `FOR UPDATE` locks each row of the join as the scan meets it, a window query
   included, and takes `NOWAIT`, `WAIT n` (parsed; the wait of the statement, not the session's `LOCK_TIMEOUT`) and
   `SKIP LOCKED`; `startStatementWithinTransaction` hands the maps of the statement to `markStatementStart` for
   REPEATABLE READ (the SELECT's tables and the tables their constraints reach), SNAPSHOT and SERIALIZABLE (every
   table), so those levels read a snapshot (1195: at REPEATABLE READ the tables are those of `Command.getDependencies()`
   for every statement: a DML statement's condition, SET clause, VALUES or query, a view's tables but not those of a
   view under it, a MERGE USING's target and source, nothing for a CALL or DDL); `MVPrimaryIndex.getRow` reads `getFromSnapshot` (READ UNCOMMITTED dirty reads by key).
   `TestTransaction` and `TestTransactionIsolation` pass in full. Skipped with a reason (`skip.txt`): `TestCancel.testCancelStatement`
   (a Java alias in the test class), `TestDeadlock.testDeadlockInFulltextSearch` (FullText), and three methods that open a
   direct `jdbc:h2:` URL (engine guard): `TestMultiThread.testConcurrentInsertUpdateSelect`, `TestXA.testMixedXaNormal`,
   `TestXA.testXAAutoCommit`. Ported rather than run (done): `TestMvcc4`, `TestAnalyzeTableTx` (C = 10 000 verbatim),
   `TestTwoPhaseCommit`, `TestTransaction.testForUpdate2/3` and `TestXASimple.testTwoPhase` are scenarios of
   `tests/fixtures/tcp/TcpDriver.java` (`mvcc4`, `analyzetx`, `twophase`, `forupdate2`, `forupdate3`, `xatwophase`) run by
   `tests/tcp_server.rs` on H2's own server and on h2-rs, transcripts equal; their methods return at once on the harness
   (networked), so the pin is that test and not `coverage.txt`. `crash(conn)` of `TestTwoPhaseCommit` is
   `setPowerOffCount`, which a remote connection cannot call: `SHUTDOWN IMMEDIATELY` ends the database instead, as
   `testInDoubtAfterShutdown` does, and each round has its own database instead of `deleteDb`. Fixed on the way:
   `SET WRITE_DELAY`, `INFORMATION_SCHEMA.IN_DOUBT` (was empty), the store commit after an in-doubt transaction is
   committed or rolled back (`MVInDoubtTransaction.setState`). The methods the harness reports "not reached" in
   `TestTransaction` (7) and `TestTransactionIsolation` (3) are helpers named `test*` (`testDeleteImpl`, `testIt`, `testRowLocks`, ...)
   that the reached methods call; the agent records top-level calls only, so none of them is lost. A statement that waits for a row lock keeps its snapshot
   (`rcdeps`): READ COMMITTED / READ UNCOMMITTED statements take their dependencies' snapshot as in H2, and a
   parked statement runs again on the start of its first attempt; a row it locked that changed meanwhile is read again (UPDATE, DELETE,
   FOR UPDATE), as `MVTable.lockRow` does.
   Not ported: `DROP ALL OBJECTS DELETE FILES` (the files are not deleted), so the ported tests do not use it.
5. **DDL and schema objects** (run): `TestAlter`, `TestAlterSchemaRename`, `TestAlterTableNotFound`,
   `TestSelectTableNotFound`, `TestView`, `TestViewAlterTable`, `TestViewDropView`, `TestSequence`,
   `TestSynonymForTable`, `TestTempTables`, `TestMaterializedView`, `TestAutoRecompile`, `TestRights`,
   `TestTriggersConstraints` (constraints).
   Status: every class runs on the harness. Passing: `TestAlter` 10/10, `TestAlterTableNotFound` 9/9,
   `TestSelectTableNotFound` 8/8, `TestViewAlterTable` 11/11, `TestViewDropView` 7/7, `TestSynonymForTable`, `TestTempTables`
   10/10, `TestAlterSchemaRename` 4/4, `TestView` 10/10 (mem), `TestSequence` 11/11, `TestTriggersConstraints` 4/4; each
   with the methods `skip.txt` names (a Java alias or trigger class, or `$$` source, which a Rust engine cannot run). `TestAutoRecompile`
   declares no `test*` method (its `test()` runs, nothing to count). `TestMaterializedView` passes 1/1 on both
   configurations: `CREATE` / `REFRESH` / `DROP MATERIALIZED VIEW` (`command/matview.rs`; the view is a `Synonym` carrying its query, standing for
   the underlying table `NAME$1`; its SYS row is `CREATE FORCE MATERIALIZED VIEW ... AS <query>`; a source table keeps it with CANNOT_DROP_2, the
   `tests/materialized_view.rs` answers were taken from H2). Not reproduced: H2 2.3.230's own failures on a view whose source was dropped with
   CASCADE (NullPointerException on REFRESH / SCRIPT), `INFORMATION_SCHEMA.COLUMNS` (NullPointerException in H2; the view has no rows there),
   `ALTER TABLE` / `DROP TABLE` on the view's own name. `TestRights` passes: 9/9 (mem; 7 methods
   are client-only, `testSchemaAdminRole` and the other file-only ones return at once there) and 16/16 (file). Ported: `User.checkTableRight`
   / `hasSchemaRight` / `checkSchemaOwner` (`rights.rs`: SELECT at `table_filter`, the data change rights in the `prepare_*` of DML,
   `check_ddl` for every DDL class, a stored view's own tables unchecked as H2 compiles them with `rightsChecked`), `SET DEFAULT_TABLE_TYPE`,
   the admin-only `property.*` rows of INFORMATION_SCHEMA.SETTINGS, `SCRIPT TO 'file'` (plain; `CIPHER AES` through h2-rs's file
   encryption, not H2's legacy `FileStore` format; `COMPRESSION` and non-UTF-8 `CHARSET` are refused), a failed login closing a database
   it opened, and `ALTER SCHEMA RENAME` rewriting the rights granted on the schema. Skipped with a reason (`skip.txt`):
   `testLinkedTableMeta` (a linked table needs a JDBC client inside the engine, and `OLD_INFORMATION_SCHEMA` the legacy layout) and
   `testSchemaOwner` (its CREATE AGGREGATE / CREATE TRIGGER load Java classes of the test); the rest of it is `tests/rights.rs`.
   Fixed on the way: `ALTER TABLE DROP COLUMN` asks each constraint for its referenced columns (`Constraint.getReferencedColumns`);
   `ADD COLUMN` identity options; the copy behind `ALTER TABLE` keeps the dependent views (`copyData`: `removeDependentView`,
   views created again) and refuses temporary tables (`TEMP TABLE`); `CREATE OR REPLACE VIEW` recompiles the dependent views and
   keeps the old one when they fail; parameters in views and a foreign key to a view are refused as in H2; `ALTER SCHEMA RENAME`
   renames its views; several statements in one command (`CommandList`: the rest runs after the first); `TRUNCATE` through a
   synonym; the names of a local temporary table's indexes and constraints are per session. Pinned by
   `tests/ddl_schema_objects.rs` and `tests/fixtures/h2-junit/coverage.txt`.
6. **Queries and the planner** (run): `TestCases`, `TestOptimizations`, `TestIndex`, `TestIndexHints`,
   `TestCompoundIndexSearch`, `TestCompoundIndexParamSearch`, `TestRecursiveQueries`,
   `TestGeneralCommonTableQueries`, `TestPersistentCommonTableExpressions`, `TestBigResult`, `TestQueryCache`,
   `TestNestedLoop`, `TestSQLInjection`, `TestIgnoreCatalogs`, `TestBtreeIndex`, `TestFuzzOptimizations`,
   `TestLimit`, `TestNestedJoins`, `TestOuterJoins`, `TestRandomCompare`, `TestIssue_3040`. Over 200 methods: expect
   to split into "regression cases" (`TestCases`, `TestBigResult`, ...) and "planner" (`TestOptimizations`, index
   classes, synth comparisons).
7. **JDBC surface** (run): `TestPreparedStatement`, `TestResultSet`, `TestStatement`, `TestGetGeneratedKeys`,
   `TestBatchUpdates`, `TestMetaData`, `TestConnection`, `TestCallableStatement`, `TestManyJdbcObjects`,
   `TestUpdatableResultSet`, `TestLobApi`, `TestSQLXML`, `TestZloty`.
   Session 1: every class of the area runs on the harness; all their `test*` methods pass on h2-rs
   (`TestPreparedStatement` 54/54, `TestResultSet` 32/32, `TestConnection` 15/15, `TestCallableStatement` 6/6, others
   as before) except five that need a Java method of the test class (`CREATE ALIAS ... FOR 'org.h2.test.jdbc...'`, in
   `skip.txt`: `TestBatchUpdates.testExecuteCall`, `TestCallableStatement.testPrepare`, `testClassLoader`,
   `testArrayArgument`, `testArrayReturnValue`). Fixed on the way: `IGNORE_UNKNOWN_SETTINGS`, `getMetaData` no longer
   advances a sequence, `SYSTEM_RANGE` and `CONCAT` result metadata, a bare `?` column's type from its value, a derived
   table or CTE column without a type (50004), `JAVA_OBJECT` to `UUID`, `PREPARE`/`EXECUTE`/`DEALLOCATE`, `LIKE ?`
   prepared again with the value (index plans), one parameter list across the statements of a command list.
8. **Persistence and lifecycle** (run): `TestOpenClose`, `TestLob`, `TestBigDb`, `TestCheckpoint`,
   `TestSpaceReuse`, `TestDefrag`, `TestReadOnly`, `TestBackup`, `TestRunscript`, `TestInit`, `TestPageStoreCoverage`,
   `TestMVTableEngine`; ported: `TestMVStoreStopCompact`, `TestMVStoreTool` (compact, rollback), `TestFileLock`,
   `TestFileLockProcess`. README's "file compaction" gap is here (closed for files by an earlier change:
   `TestMVStoreStopCompact` and `TestMVStoreTool` are ported).
   Session 1: the harness runs the run classes of the area (`TestInit`, `TestPageStoreCoverage` and
   `TestMVTableEngine` were added to `classes.txt`; `TestMVTableEngine`'s `test()` calls only `testDataTypes`, the rest
   is commented out upstream; `TestDefrag` stays out, section 4.5). Before: `TestSpaceReuse` failed on `SET
   RETENTION_TIME`, `TestReadOnly` on `ACCESS_MODE_DATA=r` and read-only files, `TestBackup`, `TestOpenClose` and
   `TestPageStoreCoverage` on `BACKUP`, `TestInit` and `TestRunscript` on `RUNSCRIPT`. Now: `SET RETENTION_TIME`, `SET
   MAX_LOG_SIZE`, `INIT=` (run after the session opens; a backslash escapes `;` in a URL setting as
   `StringUtils.arraySplit` does), `OPEN_NEW=TRUE` (the store's file lock answers `DATABASE_ALREADY_OPEN_1`),
   `ACCESS_MODE_DATA=r` (`Database.readOnly`: `DATABASE_IS_READ_ONLY` from the DDL and DML paths, `READONLY()`,
   `IO_EXCEPTION_1` for a missing file; the store accepts in-memory writes when read-only, as `MVStore` does),
   `RUNSCRIPT FROM` (`ScriptReader`'s statement splitting, `CIPHER AES`, the count of statements, a cancel every 128
   statements, what ran before a failure is committed in auto-commit mode), `BACKUP TO` (the database file as the one
   zip entry `<name>.mv.db`; H2's `Restore` reads it), `DROP ALL OBJECTS DELETE FILES`, `Integer.decode`, a cancel in
   `SCRIPT`'s row loop. The harness records `test(boolean)`-style overloads of `test()` as methods of their own and
   pins a class whose `test()` body does all the work (`TestSpaceReuse`, `TestCheckpoint`, `TestInit`) as
   `<Class>.test`. Left: see.
   Session 8c: `ScriptCommand.combineClob` / `combineBlob` (the `SYSTEM_COMBINE_CLOB` /
   `SYSTEM_COMBINE_BLOB` aliases a script of a LOB longer than its block size creates) are registered methods that
   take the session's `Connection` as their first parameter (`SessionHelper`), evaluated with the command's context:
   they read the session's `SYSTEM_LOB_STREAM` temporary table, so `TestRunscript` is 14/14 (3 skipped for Java
   members of the test class and a class-path resource). `RUNSCRIPT ... FROM_1X` (quirks mode, variable binary, the
   comment line before a statement dropped, the string parts of `SYSTEM_LOB_STREAM` turned into binary) and
   `SCRIPT`/`RUNSCRIPT ... COMPRESSION GZIP | DEFLATE` (plain files; the fixtures in `tests/fixtures/runscript/` are
   H2's own output) work. Still unsupported, each with `UNSUPPORTED`: `COMPRESSION ZIP | LZF`, `COMPRESSION` with
   `CIPHER` (the encrypted file store's own block compression), a non-UTF-8 `CHARSET`: no JUnit method runs them.
   `TestReadOnly.testReadOnlyDbCreate` is in `skip.txt`: `CREATE LOCAL TEMPORARY LINKED TABLE` to `jdbc:h2:mem:`
   makes the engine a JDBC client (`TableLink`).
   Session 8d: `TestOpenClose`'s skipped methods are in `tests/test_open_close.rs`:
   `testErrorMessageLocked` (90020; the other half of it is `tests/read_only_database.rs`) and `test1_1` (a 1.x
   `<name>.data.db` with no `.mv.db` or `.h2.db` beside it is `FILE_VERSION_ERROR_1`, 90048; red first, the open
   succeeded; fixed in the open path of `engine/session.rs`). `SET MAX_MEMORY_UNDO` (validated, stored, admin only; `testReconnectFast`'s
   statements ran into 50100) is new. Out: `testReconnectFast` (a `DatabaseEventListener` Java
   class named in the URL; no listener seam, its statements run in the test `reconnect_fast_statements`) and
   `testErrorMessageWrongSplit` (the `split:` file system). They stay in `skip.txt` for the networked harness. Not
   a method of the harness: `testBackupWithYoungDeadChunks` only runs with `config.big`.
9. **Values, types and utilities** (ported): `TestDate`, `TestDateIso8601`, `TestDateTimeUtils`,
   `TestDateTimeTemplate`, `TestInterval`, `TestOverflow`, `TestBinaryOperation`, `TestJsonUtils`, `TestPattern`,
   `TestScriptReader`, `TestKeywords`, `TestStringUtils`, `TestSecurity`, `TestConnectionInfo`,
   `TestCharsetCollator`, `TestGeometryUtils`, `TestValue` (ported part); run: `TestValue`, `TestDateStorage`,
   `TestTimeStampWithTimeZone`, `TestLocale`, `TestCollation`, `TestSetCollation`, `TestCompress` (`testDatabase`).
   Session 9a: the run classes `TestValue`, `TestLocale`, `TestCollation` and
   `TestTimeStampWithTimeZone` are in `classes.txt` now and pass (`TestValue` 2/2 on h2-rs with 11 client-only methods,
   `TestLocale` 2/2, `TestCollation` its `test` body, `TestTimeStampWithTimeZone` 3/3 with 4 client-only; +16 pins);
   `TestValue.testLobComparison` builds `Value`s on H2's own engine (engine guard), so it is in `skip.txt` and ported as
   `tests/test_value.rs` (red first: BLOB values did not compare, `ops::compare_same`). Ported to Rust, expected
   values from H2 2.3.230 (jar probes of the same SQL): `TestBinaryOperation` (`tests/test_binary_operation.rs`, result
   metadata of `NUMERIC`/`DECFLOAT` operations), `TestPattern` (`LIKE ... ESCAPE` against a regular expression, 10000
   seeded pairs; `testCompareModeReuse` out), `TestOverflow` (35344 statements), `TestDateIso8601` (15 methods,
   `EXTRACT(ISODOW | ISO_WEEK | ISO_WEEK_YEAR ...)` over five literal types), `TestKeywords` (H2's `TOKENS` and the
   reserved-word lists dumped from the real classes into `tests/fixtures/test-keywords/`; red first: `getSQLKeywords`
   of a session opened with `OLD_INFORMATION_SCHEMA=TRUE`, now `SessionState::old_information_schema`),
   `TestConnectionInfo` (red first: an embedded `jdbc:h2:name` with a path implicitly relative to the working
   directory opened, now `URL_RELATIVE_TO_CWD` in `ConnectionInfo::parse`; `testName` out), `TestSecurity` (`HASH`
   vectors and `PASSWORD_HASH=TRUE`, which was ignored and is now the hex of the user-password hash; PBKDF2, HMAC, AES
   and the block ciphers out) and `TestCharsetCollator` (registered: its ports sit in `tests/set_collation.rs`).
   Session 9b: `TestDate` (`tests/test_date.rs`, 7 of 8 methods) and `TestDateTimeUtils`
   (`tests/test_date_time_utils.rs`, 6 of 8): both drive H2's `Value` and `DateTimeUtils` classes in the test JVM, so each
   assertion SQL can reach is a statement over upstream's inputs. The calendar loops (2,000,001 days of
   `DAYOFWEEK`/`ISODOW`/`WEEK`/`WEEK_YEAR`/`DAY_OF_YEAR`; 2,100,000 date literals of `testValidDate`) were checked on
   tools/h2-2.3.230.jar against `java.util.GregorianCalendar` (no mismatch), and h2-rs against the same Rust reference.
   Everything was green on arrival: no engine change. Out: `testCalculateLocalMillis` (`java.sql.Date`, only prints),
   `testDateValueFromDenormalizedDate` (internal helper), `testUTC2Value` (`java.sql.Timestamp`); inside the ported
   methods the identity-cache, `hashCode`, `getTraceSQL` and `java.sql.*` assertions, and the 48 first-day/minimal-days
   combinations of `testWeekOfYear` other than the default locale's (not reachable from SQL). h2-rs has no
   `getColumnDisplaySize`; the tests compare the precision, which is H2's display size for DATE, TIME and TIMESTAMP.
   Session 9c: `TestDateTimeTemplate` (`tests/test_date_time_template.rs`, 11 of 11: upstream's
   inputs and expected values verbatim over `DateTimeTemplate::of/format/parse`, the fixed `CastDataProvider` as
   `date_time::with_provider`; all green on arrival) and `TestInterval` (`tests/test_interval.rs`, 15 of 15, 191 cases:
   `org.h2.api.Interval` is a client class, so each factory call is translated line by line up to the constructor
   (`value::interval::from`) and the good cases are checked as `interval::format`, the getters, the SQL literal read
   back with `getString` and `EXTRACT`; the bad cases must be rejected there and as a SQL error). A Java probe ran the
   same 191 cases through the real `Interval` on tools/h2-2.3.230.jar: no mismatch. Red first: `EXTRACT(SECOND |
   NANOSECOND ...)` of an `INTERVAL SECOND(18)` overflowed in `interval::nanos` (Java's long arithmetic wraps; the jar
   answers 1659035764 and -444486145 for `999999999999999999` seconds), fixed. Quirks confirmed identical on the jar
   and h2-rs, kept in the tests: `EXTRACT` answers an INTEGER (the long fields narrow), and `Long.MIN_VALUE` as an
   `INTERVAL` literal wraps to 0 (no error), so that one digit string is not a SQL error case.
   Session 9d: `TestScriptReader` (`tests/test_script_reader.rs`, 2 of 2: `split_statements` became
   `command::runscript::ScriptReader` with `read_statement`, `is_inside_remark` and `is_block_remark`; `testRandom` is
   upstream's generator on `java.util.Random` seed 10; a jar probe agreed on `testCommon` and the flags),
   `TestStringUtils` (`tests/test_string_utils.rs`, 6 of 11, through the SQL functions that call `StringUtils`: the
   `X'..'` literal, `RAWTOHEX`, `LPAD`/`RPAD`, `XML*`, `TRIM`, `REPLACE`, plus `util::string_utils` for `javaEncode` and
   `javaDecode`; out: `parseUInt31`, `arraySplit`/`arrayCombine`, `urlDecode`, `trimSubstring`, `truncateString`, which
   no SQL function or embedded API reaches; every SQL form probed on the jar first), `TestJsonUtils`
   (`tests/test_json_utils.rs`, 4 of 5 over `util::json`; out: `testTargetErrorDetection`, the targets as event
   consumers, and the Java strings with a lone surrogate, which a Rust `&str` cannot hold; red first: `to_text` and
   `encode_string_text` turned supplementary characters into U+FFFD pairs when not escaping, fixed) and
   `TestGeometryUtils` (`tests/test_geometry_utils.rs`, 16 of 16; JTS is not a dependency, so the expected WKB,
   envelope, dimension system and `h2Wkt` are what H2's own `EWKTUtils`/`EWKBUtils`/`GeometryUtils` answered on the jar,
   0 differences with upstream's `h2Wkt` column; the assertions on JTS objects are not ported; green on arrival).
   Not started: the 15 client-only methods of `TestValue` and
   `TestTimeStampWithTimeZone` (H2's `Value` classes in the client JVM), `TestDateStorage`'s and `TestSetCollation`'s
   skipped methods.
10. **Compatibility modes, CSV, spatial** (run): `TestCompatibility`, `TestCompatibilityOracle`,
    `TestCompatibilitySQLServer`, `TestDuplicateKeyUpdate`, `TestMergeUsing`, `TestCsv`, `TestFunctions`
    (built-ins), `TestSpatial`; ported: `TestMVRTree`, `TestMVStoreConcurrent`.

    Session 10a, measured on the harness (passing/run, mem): TestCompatibility 7/17 (file 8/18),
    TestCompatibilityOracle 4/8 -> 6/8, TestCompatibilitySQLServer 1/2 -> 2/2, TestDuplicateKeyUpdate 3/9 -> 9/9
    (`VALUES(column)` in `ON DUPLICATE KEY UPDATE` as `Expression::OnDuplicateValues`, an update to the current
    values counts 0), TestMergeUsing 2/3 (the rest is a Java trigger class), TestCsv 2/20 (`CSVREAD`/`CSVWRITE`
    absent), TestFunctions 11/34 (Java aliases, FILE_READ, SYSTIMESTAMP, TRANSACTION_ID, ARRAY_MAX_CARDINALITY),
    TestSpatial 0/1 (spatial index). Parser additions from `Parser.java`: `discardWithTableHints`, DB2's
    isolation clause, Oracle `NOT NULL ENABLE|DISABLE`, `VARCHAR(n BYTE|CHAR)`. `TestMVRTree` and
    `TestMVStoreConcurrent` are not ported (no R-tree map).

    Session 10c, TestCsv: `CSVREAD` (table function, in `FROM` and as `CALL CSVREAD(...)`;
    `DerivedSource::CsvRead`, columns from the header when the statement is prepared, rows when it runs, VARCHAR
    columns of the table `CSVREAD`; the statement is prepared again on every execution, as the parser's
    `recompileAlways` makes `Prepared.needRecompile` answer) and `CSVWRITE` (`Builtin::CsvWrite`: the query runs in
    the calling session as `session.createConnection(false)` does, the file is created with its parent directories)
    over a port of `org.h2.tools.Csv` (options, quoting and escaping, the pseudo-BOM, unique column names). TestCsv
    2/20 -> 13/13 in both configurations; 5 methods are client-only (they call `Csv` in the client JVM) and 7 are
    skipped (engine guard, `skip.txt`), which `tests/csv.rs` covers by running the same statements, errors and written
    files on H2 and h2-rs. Character sets: UTF-8, ISO-8859-1, US-ASCII and UTF-16 only (a name `Charset.forName` knows
    but h2-rs does not is an `UnsupportedCharsetException` answer).

    Session 10e, TestMVStoreConcurrent: ported as 14 Rust tests (`tests/test_mvstore_concurrent.rs`); the two `testInterruptReopen*` methods are out. All 14 pass; the store needed `ObjectDataType` `Long` and `byte[]` (type ids, order, encoding checked against H2's bytes by an own test), a file backup and a closing that other threads can see.
    Session 10b, mode functions and compatibility leftovers (harness, passing/run, mem, was ->
    now): TestCompatibility 7/17 -> 15/16 (file 8/18 -> 16/17), TestCompatibilityOracle 6/8 -> 8/8 (testDate,
    testTreatEmptyStringsAsNull), TestFunctions 11/34 -> 13/32 (file 14/33; testArray, testFileWrite, testTransactionId).
    New: `SYSDATE`, `SYSTIMESTAMP[(n)]` and `TODAY` as `CompatibilityDateTimeValueFunction` (`DateTimeFunction::SysDate`,
    `SysTimestamp`: the command's timestamp at the JVM default zone's offset, `SYSDATE` cut to seconds) by function name
    and, as `ExpressionColumn.optimizeOther` does, as a bare name; `TRANSACTION_ID` (the transaction's sequence number
    once it has changes); `FILE_READ`/`FILE_WRITE` (a BLOB, or a CLOB in the encoding; admin only; no `classpath:`);
    `ARRAY_MAX_CARDINALITY(?)` takes the array parameter's length; `CREATE TABLE ... AS SELECT ?` binds its
    parameters; MySQL `USE schema`; `+` concatenating strings where `Mode.allowPlusForStringConcat`; the DB2 timestamp
    `2014-04-05-09.48.28.020005` and special registers (`CURRENT TIMESTAMP [WITH TIME ZONE]`, `CURRENT TIME|DATE`);
    `Mode.dateIsTimestamp0` (Oracle `DATE` is `TIMESTAMP(0)`); empty strings as NULL in every string function of the
    Oracle mode (`ValueVarchar.get(s, session)`); `nullsDistinct` of the mode for `UNIQUE` and `CREATE UNIQUE INDEX`;
    the URL's `MODE=unknown` as `UNKNOWN_MODE_1`; the column alias flag `aliasColumnName` of the mode (PostgreSQL
    reports the alias as column name); `CharPadding.IN_RESULT_SETS` (`ResultWithPaddedStrings`); `readSetCompatibility`
    (`SET STATEMENT_TIMEOUT`, `foreign_key_checks`, `NAMES`, `CLIENT_ENCODING`, `DATESTYLE`, Derby `CREATE`); the Sybase
    `FROM test (index idx)`. `tests/mode_functions.rs` runs the statements on H2 and h2-rs and compares the answers.
    Left: `testMySQL` (skipped: the rest of MySQL mode, which also leaves its TEST table behind for the next methods),
    `testFileRead` and `testCompatibilityDateTime` (skipped: they need the client JVM's class path and time zone),
    `testSchemaSearchPath` and `testSignal` (done in 10d), the Java-alias methods (named out in 10d).

    Session 10b-1, `testOldInformationSchema`. Under `OLD_INFORMATION_SCHEMA=TRUE` a session sees the
    legacy meta tables (`InformationSchemaTableLegacy`) instead of the new list: `information_schema.rs` keeps
    `LEGACY_TABLES` (`TABLE_TYPES`, `CATALOGS`, `SETTINGS(NAME, VALUE)`; the others of the legacy list are not ported),
    picked per command by the session's flag. The TCP client's own settings query
    (`SessionRemote.getSettingsCommand`) reads `SETTINGS` by `NAME`/`VALUE` once the flag is on, which is what failed.
    A name missing from either list answers as H2 does (`MetaSchema.getAllTablesAndViews`, candidates of the other case).
    `tests/old_information_schema.rs` compares the answers with H2's. Left of 10b: the other legacy tables.

    Session 10b-2, `TestCompatibility.testMySQL` (mem 16 -> 17 passing, file 17 -> 18; removed from
    `skip.txt`, pinned). `UNIX_TIMESTAMP`, `FROM_UNIXTIME` and `DATE` of `FunctionsMySQL` (`src/expression/mysql_functions.rs`;
    `FROM_UNIXTIME` formats as `SimpleDateFormat` after the `%` letters are replaced, the letters `w W Y X z` are not
    ported); `SHOW TABLES` names the main schema as it is spelled (`public` under `DATABASE_TO_LOWER`);
    `parseCreateTableMySQLTableOptions` (`AUTO_INCREMENT` sets the identity start of the primary key's column, `DEFAULT`
    `CHARACTER SET`/`CHARSET`/`COLLATE`, `COMMENT`, `ENGINE`, `ROW_FORMAT`, comma separated); a column's `CHARACTER SET` and
    `COLLATE`; `KEY`/`INDEX name (cols) [USING BTREE]` as a `CreateIndex` of the table (`CreateTable.indexes`, created
    after the constraints, which H2 does in source order) and `UNIQUE [KEY|INDEX] [name] (...) [USING BTREE]`.
    `tests/mysql_mode.rs` runs the method's statements and a few more on H2 and h2-rs and compares the answers.
    Left to 1259, now done: see the next paragraph.

    Session 10b-2b, the leftovers of 10b-2, each compared with H2 in `tests/mysql_mode.rs`:
    `FROM_UNIXTIME` letters `w W Y X z` (Gregorian week of year / week of month / week year with Sunday as first day and a
    one-day first week as `Locale.ENGLISH` has it, ISO 8601 zone `X`/`XX`/`XXX` with `Z` for UTC, `z`/`zzzz` from
    `zone_names`); `KEY`/`INDEX` and `UNIQUE KEY` inside `ALTER TABLE ... ADD (...)` (`AlterColumnKind::AddColumn.indexes`);
    `ALTER TABLE IF EXISTS t ADD KEY` (`CreateIndex.if_table_exists`); CREATE TABLE and ADD COLUMN create constraints and
    index definitions in source order (each index records how many constraints precede it), so object ids and generated
    names match H2. The row order of `INFORMATION_SCHEMA.TABLE_CONSTRAINTS` without ORDER BY differs from H2's (its
    schema hash map) and is not ported.

    Session 10d, Java-class-dependent methods. The class-name registry of section 5 was reachable
    for more than the notes said: `src/tools/junit_classes.rs` ports the test classes the JUnit methods name inside
    the database (`TestMergeUsing` as a trigger on `PARENT`, `TestFunctions$MedianString` and `$MedianStringType`
    as aggregates, the static `TestFunctions.currentTimestampOverride`) and `h2-tcp-server` registers them, so the
    harness reaches them over TCP; `tests/test_functions.rs` registers the same ports for the embedded API. Also
    fixed: function aliases are found through `SET SCHEMA_SEARCH_PATH` (`Parser.findUserDefinedFunctionWithinPath`),
    `BUILTIN_ALIAS_OVERRIDE` lets an alias stand for `CURRENT_TIMESTAMP`, `CURRENT_DATE`, `CURRENT_TIME`,
    `LOCALTIME`, `LOCALTIMESTAMP`, and `SIGNAL(sqlstate, message)` (error code 0, the given SQLSTATE; not folded).
    Measured (passing/run, mem): TestMergeUsing 2/3 -> 3/3, TestFunctions 13/32 -> 18/18 (file 14/33 -> 19/19; 14 methods newly in
    `skip.txt`; `testAggregate`, `testAggregateType`, `testSchemaSearchPath`,
    `testOverrideAlias`, `testSignal` pass). Named out in `skip.txt`, each with its reason: Java source compiled by
    the engine (`testSource`, `testArrayParameters`, `testFunctionInSchema`, `testAnnotationProcessorsOutput`);
    `DriverManager` inside the engine (`testDefaultConnection`); state of the test class that the client JVM sets
    (`testDeterministic`); methods whose Java parameter or return classes the registry's `JavaType` lacks
    (`Connection`, `ResultSet`, varargs, arrays, `BigDecimal`, `UUID`, `Blob`/`Clob`: `testFunctionTable`,
    `testFunctionTableVarArgs`, `testFunctions`, `testPrecision`, `testUUID`, `testVarArgs`,
    `testDynamicArgumentAndReturn`), and H2's internal `Value` class (`testValue`).
11. **Crash safety** (ported): a fault-injecting file layer in h2-rs's tests (H2's `FilePathUnstable`,
    `FilePathReorderWrites`, the power-off counter) and Rust child processes: `TestPowerOff`,
    `TestKillProcessWhileWriting`, `TestDiskFull`, `TestReorderWrites` (`testMVStore`), `TestKillRestart`,
    `TestKillRestartMulti`. Last because it needs new test infrastructure and covers failure paths only.

Areas 1 and 9 need no harness and can run in parallel with 2 and 3. Areas 4 to 8 and 10 are blocked by 3 (which
is blocked by 2).

## 6. `TestScript` files

`TestScript.test()` (`test:scripts/TestScript.java:127-247`) runs 314 files; `testSimple.sql` only in a file,
non-big, non-networked run (`:131`), which is how `tests/h2_scripts.rs` runs everything (a fresh file database per
file). At h2-rs `80344d7`'s pin, 248 files pass and 66 fail (`tests/fixtures/h2-scripts/coverage.txt`); after
an earlier change (ddl/ files), 256 pass and 58 fail, 8732 of 9334 statements; after an earlier change (function aliases through the class-name registry), 257 pass and 57 fail, 8797 of 9334 statements; after
an earlier change (class-name triggers), 257 pass and 57 fail, 8836 of 9334 statements; after
an earlier change (class-name user aggregates), 257 pass and 57 fail, 8839 of 9334 statements; after
an earlier change (trigger statements in the firing session, INSTEAD OF triggers on views), 258 pass and 56
fail, 8864 of 9333 statements (`other/data-change-delta-table.sql` passes; its parameter block at `:304` now runs
as the one statement it is, hence one statement fewer in the total); after an earlier change
(`Database.getDependentTable`: CANNOT_DROP_2 for a table, view or sequence another table's expressions read), 258
pass and 56 fail, 8871 of 9333 statements (`ddl/createTrigger.sql` 42 of 49: what is left is its Java source
triggers); after an earlier change (`SearchedCase` and `ConcatenationOperation` optimize their constant
operands; generated column expressions optimized as `Column.prepareExpressions`), 258 pass and 56 fail, 8873 of
9333 statements (`predicates/in.sql` 96 of 97); after an earlier change (datatypes/ files: mode data type names,
`numericIsDecfloat` and expression names, binary `||`, JAVA_OBJECT conversions, ignorecase IN-list index values),
264 pass and 50 fail, 8904 of 9333 statements (`datatypes/row.sql` 53 of 59 waits for temporary tables,
`datatypes/varchar-ignorecase.sql` 44 of 49 for `SET COLLATION`, `datatypes/geometry.sql` 89 of 90 for spatial
indexes); after an earlier change (functions/ files: `CAST ... FORMAT` (`DateTimeTemplate`), FORMATDATETIME /
PARSEDATETIME, TO_CHAR of numbers, GREATEST / LEAST / NULLIF of rows with NULL fields, row types of `VALUES`,
`CURRENT_TIMESTAMP` kept for the transaction, SET CATALOG, `DB_OBJECT_*SIZE`, `CALL TABLE` / `CALL UNNEST`),
279 pass and 35 fail, 8961 of 9333 statements (`functions/aggregate/envelope.sql` 29 of 34 waits for spatial
indexes); after an earlier change (local temporary tables, `Index.checkIndexColumnTypes`, ROW comparison),
280 pass and 34 fail, 8979 of 9333 statements (`datatypes/row.sql` 59 of 59; `testScript.sql` 1533, `information_schema.sql` 36); after
an earlier change (`SET COLLATION`), 281 pass and 33 fail, 8984 of 9333 statements (`datatypes/varchar-ignorecase.sql` 49 of 49); after an earlier change (queries and DML files: `IS OF` folded to the typed UNKNOWN, DISTINCT ORDER BY through `checkOrderOther`, ORDER BY expressions and parameters of `VALUES`, derived column lists on base tables, array element assignment in UPDATE, `SHOW`, `INSERT INTO t(_ROWID_, ...)`, IN lists by the index's first column, `CONCAT` for `||` in the empty-string-as-NULL modes, COALESCE columns of USING joins, user variables `@x` and `SET @x`, scalar subqueries of `VALUES` and single-row `ROWNUM`), 291 pass and 23 fail, 9064 of 9333 statements. Left of its 13 files: `dml/with.sql` 48 of 49 (the plan of a derived table with pushed-down view index conditions), `queries/query-optimisations.sql` 77 of 82 (`EXPLAIN ANALYZE`, the same pushed-down plan, a decremented nested subquery's label, row `IN` index conditions) and `queries/select.sql` 268 of 270 (the evaluation order of seeded `RAND()` in a grouped query). After an earlier change (other and compatibility files, first part: `IS JSON` and comparability checks of a simple `CASE`, nested one-field rows in comparisons, `DUAL` / `SYSDUMMY1` only when no table of that name exists, Oracle `ADD_MONTHS`, `GROUP BY` column indexes in the MySQL / MariaDB / PostgreSQL modes, `ConcatenationOperation.optimize` for binary and array operands and nested concatenations, INSERT without a column list skipping INVISIBLE columns, `HELP` from `help.csv`), 299 pass and 15 fail, 9100 of 9333 statements; then (`SET SCHEMA_SEARCH_PATH` with `CURRENT_PATH` and `SHOW SEARCH_PATH`, `SET DEFAULT_NULL_ORDERING` for index columns and sorting, `PREPARE COMMIT` / `COMMIT TRANSACTION` / `ROLLBACK TRANSACTION` over a reconnect, character strings converted to binary strings as UTF-8 bytes), 301 pass and 13 fail, 9120 of 9333 statements. Then (`SELECT TOP` only where the mode has `topInSelect`, `CONSTRAINT_COLUMN_USAGE` of a check constraint with subqueries, the row counts of the INFORMATION_SCHEMA tables that give them, the constraints of the session's local temporary tables), 303 pass and 11 fail, 9136 of 9333 statements. Then (`ALTER INDEX ... RENAME TO`, the `~`, `~*`, `!~` and `!~*` regular expression operators), 9144 of 9333 statements. Then (the select list of a grouped query takes its GROUP BY keys' values and repeats equal expressions, `Select.constructGroupResultRow` with `groupIndex` / `groupByCopies`, so seeded `RAND()` runs in H2's order), `queries/select.sql` 270 of 270, 304 pass and 10 fail, 9146 of 9333 statements. Then an earlier change (the `testScript.sql` tail, below), 304 pass and 10 fail, 9246 of 9333 statements (`testScript.sql` 1648 of 1655, `queries/query-optimisations.sql` 78 of 82, `compatibility/compatibility.sql` 198 of 232).

What an earlier change leaves of its 17 files (the 11 failing files in all, with the other children's: `datatypes/geometry.sql`, `functions/aggregate/envelope.sql`, `dml/with.sql`, `queries/query-optimisations.sql`, `queries/select.sql`, `ddl/createAlias.sql`, `ddl/createTrigger.sql`):
- `compatibility/compatibility.sql` 197 of 232: **not aimed to pass**, `MY_NO_ARG` is Java source compiled by the database (above).
- `indexes.sql` 234 of 234 (an earlier change took the four statements of spatial indexes: `CREATE SPATIAL INDEX` and the plans that read one; section 10h).
- `testSimple.sql` 383 of 393: **not aimed to pass**, it creates a linked table over JDBC (`CREATE LINKED TABLE ... 'jdbc:h2:mem:'`, `:1000-1028`, 9 failing statements, excluded with that reason); the tenth failing statement is the plan of a view over `HAVING` (`:661`, the planner). an earlier change took the rest: the JDBC escapes `{fn ...}` and `{ts '...'}` (`:54`, `:57`; `JdbcConnection.translateSQL`, `src/jdbc/translate.rs`, applied to every statement text the connection is given), `CREATE CACHED TEMP TABLE ... NOT PERSISTENT` / `NOT LOGGED` (`:78`), and the rows of a `NOT PERSISTENT` table being gone after a reopen (`:191`; its maps are volatile, and a file database now closes with its last session, `DB_CLOSE_DELAY` 0, as H2's does; a `mem:` database still stays).
- `testScript.sql` 1651 of 1655 (an earlier change took `:691` and `:2857` / `:6425`, below; an earlier change took the tail: `UPDATE TOP (n)` outside MSSQLServer as a table name, a NULL `OFFSET` / `FETCH` as `INVALID_VALUE_2`, `SET(@v, x)` and `@v := x` (applied to the session after the statement), `ALTER VIEW ... RECOMPILE`, `ROWNUM` in `INSERT` / `MERGE ... VALUES` and `CALL`, the message of a referential violation found when a constraint is added, `SET IGNORECASE` (persisted as a setting), a join's `ON` seeing only the filters of its chain (`TableFilter.addJoin`), a duplicate column of `ADD COLUMN`, `CAST ... AS BOOLEAN` of numbers and numeric strings, negating a `BOOLEAN`, a wildcard outside a select list, the legacy `ALTER COLUMN c IDENTITY` adding the primary key, `INFORMATION_SCHEMA` tables through `SCHEMA_SEARCH_PATH` and their `DROP` / `RENAME` errors, an aggregate outside a group query, `ConstraintReferential.skipOwnTable`, `SCRIPT ... BLOCKSIZE` LOB streams, `DECLARE GLOBAL TEMPORARY TABLE`, `EXPLAIN ANALYZE` with `scanCount`, the index cursor keeping an `IN` list beside `X = ?`). What is left, 4 statements, all the planner's:
  - taken by an earlier change: `:691` (`GROUP BY x HAVING x > 2`, `x` the alias of a non-aggregate expression, is `MUST_GROUP_BY_COLUMN_1`: H2's `SelectListColumnResolver` hands HAVING a column without a value in the group; a HAVING that names such an alias and finds no column answers it instead of `COLUMN_NOT_FOUND_1`), and `:2857` / `:6425` under **the runner's one set rule**: `Schema.getAllConstraints()` iterates a Java `ConcurrentHashMap`, so H2 lists the non-primary-key constraints in `SCRIPT` in the hash order of their names, which is no contract and which h2-rs does not emulate. In `h2database::tools::test_script` (`Runner::align_constraint_runs`), a maximal run of consecutive answer lines `ALTER TABLE ... ADD CONSTRAINT ...` that are not `PRIMARY KEY` is compared with the same number of expected lines as a multiset; when both hold the same lines the run takes the expected order and the line-by-line comparison passes, otherwise nothing changes and the lines fail. Every other line, the primary key constraints included, stays exact;
  - `:1180`, `:4779`, `:4791`, `:4802`: the plan of a view or derived table with conditions pushed into it (`HAVING COUNT(*) <= ?1`, `IS NOT DISTINCT FROM ?1` index conditions on a union's members): the planner, an earlier change.

Java code inside the database appears in 10 files. Two kinds:

- **A Java class by name** (`CREATE ALIAS ... FOR 'java.lang.Math.sqrt'`, `CREATE TRIGGER ... CALL
  'org.h2.test.scripts.Trigger1'`, `CREATE AGGREGATE ... FOR 'org.h2.test.scripts.Aggregate1'`): `testScript.sql`
  (`:1794-1795` in SCRIPT output, `:2060`, `:3121`), `testSimple.sql` (`:813`, `:832`), `ddl/dropSchema.sql`
  (`:83`), `other/data-change-delta-table.sql` (`:9`, `:243`), `functions/system/db_object.sql` (`:127`, `:130`,
  `:185`, `:200`), `functions/timeanddate/current_timestamp.sql` (`:35`), `functions/system/data_type_sql.sql`
  (`:14`), and parts of the three files below. These stay **aimed to pass**: h2-rs resolves a class name through a
  registry of Rust implementations (as H2 resolves it through `JdbcUtils.loadUserClass`), and the test runner
  registers Rust ports of the fixtures (`test:scripts/Trigger1.java`, `Trigger2.java`, `Aggregate1.java`,
  `test:db/TestTriggersConstraints.java` as `testSimple.sql` uses it) and of the JDK static methods the scripts name
  (`Math.sqrt`, `Math.IEEEremainder`, `Math.max(long,long)`, `Math.floor`, `Math.round`, `Integer.parseInt`,
  `Long.parseLong`, `System.currentTimeMillis`, `Thread.sleep`) and `ScriptCommand.combineClob`/`combineBlob`.
  The same registry serves the JUnit classes through the TCP server: JDK statics such as `Thread.sleep`
  (`test:db/TestMultiConn.java:49`, `test:jdbc/TestPreparedStatement.java:413`) resolve; methods of the test
  classes themselves (`test:db/TestIndex.java:745`, `test:jdbc/TestBatchUpdates.java:118`, ...) stay out.
- **Java source compiled by the database** (`CREATE ALIAS ... AS '<java source>'`, `CREATE TRIGGER ... AS
  '<java source>'`): h2-rs cannot compile Java. The files that contain such statements are the ones h2-rs **does
  not aim to pass**; every other statement in them is still aimed at, and their pinned statement counts still only
  go up:
  - `ddl/createAlias.sql`: `MY_SUM` (`:36`, and its SCRIPT/INFORMATION_SCHEMA output at `:47`, `:56`) and `FTBL`
    (`:145`).
  - `ddl/createTrigger.sql`: four source triggers (`:83`, `:147`, `:156`, `:165`) and the statements that fire or
    list them (`:95-98`, `:174-194`); the three at `:202`, `:211`, `:220` fail on their flags before the source is
    read, as in H2, and pass.
  - `compatibility/compatibility.sql`: `MY_NO_ARG` (`:8`) and its call.

Every other failing file is in scope: none of them needs a JVM, another server or an
out-of-scope configuration. `datatypes/java_object.sql` stays in scope: it only casts bytes and checks errors and
lengths (`:6-45`), with no Java serialization; `other/help.sql` needs H2's `main:res/help.csv` as data.

## 7. What this inventory does not settle

- The method-level skip lists of the `run (partial)` classes are named above by example; the harness's first run
  per area pins the exact list (with a reason per method) in that area's ticket.
- `java.text.Collator` for `SET COLLATION` names other than the `CHARSET_` ones: measured by an earlier change.
  h2-rs uses ICU4X's CLDR collations under H2's names and strengths; `tests/set_collation.rs` pins 78 oracle orderings
  and the README lists where the JDK's rule tables differ.

Session 9e (SystemV zones): `TestDateStorage.testAllTimeZones` sets every zone the JDK lists, among them the 13
`SystemV/*` ones, which tzdata dropped in 2020b: macOS and Debian (the container base) have no such file. Decision:
bundle them. `src/util/systemv/*.tzif` are TZif files generated from Java 25's `ZoneRules` (history to 1977 plus the
POSIX footer `M4.5.0,M10.5.0`, the JDK's "Sunday on or after April 24 / October 25"), served by `ZoneRules::load`
before the host database, so a zone answers as on a JDK on every host. `tests/system_v_zones.rs` checks offset and
daylight-saving flag against `tests/fixtures/systemv/java.txt` (JDK, about 13,000 instants). The method itself is
client-only in the harness tally (`TimeZone.setDefault` in the client JVM).

Session 9e-1 (`TestValue`'s client-only methods): of the 11 the harness cannot count, 10 are ported in
`tests/test_value.rs` and `testDataType` is out (`ValueToObjectConverter2.classToType` maps Java `Class` objects, no
SQL or embedded-API form). `testCastTrim`, `testArray`, `testDouble` (DOUBLE and REAL), `testTimestamp`, `testUUID`,
`testModulusDouble` and `testModulusDecimal` are statements over upstream's inputs, reading off the result or its
column type what upstream reads off a `Value` (a `ValueClob`'s own precision of 100 is not a column's, so only the
casts' precisions and contents are checked; `LegacyDateTimeUtils.toTimestamp` of a time-zone timestamp is
`EXTRACT(EPOCH ...)`, upstream's Calendar instant 1521939540 s; the serialized `java.util.UUID` and `String` are the
bytes `ObjectOutputStream` writes on the JDK). `testTypeInfo`, `testHigherType` and `testH2Type` run over h2-rs's
`TypeInfo`, the port of the class they call, with upstream's expected values verbatim; `H2Type` has no Rust form, so
`testH2Type` pins the `Value` constants against the numbers `H2Type.X.getVendorTypeNumber()` answers on the jar.
Evidence: upstream's `TestValue.test()` itself, with a stub `TestBase`, ran green on tools/h2-2.3.230.jar (no
assertion failed), so the expected values are H2's. Red first and fixed: `TypeInfo::display_size`,
`TypeInfo::get_type_info` (throws `UNKNOWN_DATA_TYPE_1` for `UNKNOWN`) and `interval::display_size` did not exist
(`testTypeInfo` did not compile; the display sizes of 14 column types are also checked against the jar's
`getColumnDisplaySize`), and `CAST(<clob> AS CLOB(10))` kept all 100 characters of the value (only the column
precision was 10): `Value.convertToClob` in CAST mode cuts the value (`ValueClob.convertPrecision`), now done in
`convert_to`. Still open from 9e: `TestDateStorage`'s and
`TestSetCollation`'s skipped methods.

Session 9e-3 (`TestSetCollation`'s client-only methods and `getColumnDisplaySize`): the four reopen methods and
`testUrlParameter` (the harness counts them client-only in `mem`: `config.memory` returns early) are ported in
`tests/set_collation.rs` over file databases whose URL carries `;COLLATION=...`; all eight of the class are in the tally.
The jar (a probe of upstream's methods on tools/h2-2.3.230.jar) gives the same orders and 90089 for a different
collation on a database with a table; h2-rs was green on arrival (the URL setting is run as `SET COLLATION` already).
`JdbcResultSet::get_column_display_size` (additive, `TypeInfo::display_size`) is new, checked against the jar's
10/18/29/35/24 for DATE, TIME, TIMESTAMP, TIMESTAMP WITH TIME ZONE and TIME WITH TIME ZONE; `tests/test_date.rs` now
asserts it beside the precision.

Session 9e-2 (`TestTimeStampWithTimeZone`'s client-only methods): all four ported in
tests/test_time_stamp_with_time_zone.rs: `test2`..`test4` (instant order of two `TIMESTAMP WITH TIME ZONE` values) and
`testConversions` (631 JDK zone ids, `SET TIME ZONE`, casts between TIMESTAMP, DATE, TIME and TIMESTAMP WITH TIME ZONE;
the `java.sql.Timestamp` comparison is folded into the TIMESTAMP one). Upstream's class with a stub `TestBase` ran green
on tools/h2-2.3.230.jar (FAILS=0); the SQL form was green on h2-rs on arrival, no engine change.

### 10b-3: PARSE_INT2 verified, nothing left

`CREATE ALIAS PARSE_INT2 FOR "java.lang.Integer.parseInt(java.lang.String, int)"` is served by the class-name registry in all three places it occurs: `TestFunctions.testSchemaSearchPath` (harness, mem and file, pinned; its statements are also compared against the jar in `tests/mode_functions.rs`), `testSignal`, and `testScript.sql` (the `PUBLIC.PARSE_INT2(...)` column label and the `min(8=bitand(12, PARSE_INT2(...)))` query, within its 1651 of 1655; the four left are planner text). No code change was needed.

### 10f: Java parameter and return types in the class-name registry

`schema::function_alias::JavaType` gained `UUID`, `BigDecimal`, `String[]`, `int[]`, `double[]` and `ResultSet`; a
`JavaMethod` has `conn` (a first `java.sql.Connection` parameter, not an SQL argument and not in `params`), `var_args`
(the last parameter is `...`; `accepts(count)` is `FunctionAlias.findJavaMethod`'s test) and `table` (the port of a
method returning a `ResultSet`: `JavaTable` columns and rows). `FROM alias(args)` and `CALL alias(args)` of such a
method run as a function table (`DerivedSource::JavaTable`): the columns come from a call made when the statement is
prepared (a parameter is NULL, a NULL for a primitive its default, as `getValueForColumnList` does), the rows from the
call made when it runs. `src/tools/junit_classes.rs` ports `mean`, `mean2`, `printMean`, `noOp`, `xorUUID`, `dynamic`,
`simpleFunctionTable`, `functionTableWithParameter`, `varArgsFunctionTable` and `TestFunctions` as `AggregateFunction`
(`agg_sum`). `tests/test_functions.rs` carries the six methods' statements and expected values.

Passing and pinned (mem and file): `testFunctionTable`, `testFunctionTableVarArgs`, `testPrecision`, `testUUID`,
`testVarArgs`, `testDynamicArgumentAndReturn`. TestFunctions 18 -> 24 run and passing in mem, 19 -> 25 in file.
`testFunctions` stays in `skip.txt` for a reason the ticket missed: it ends with `CREATE ALIAS sql AS 'ResultSet
sql(Connection conn, String sql) ...'`, Java source (TestFunctions.java:1019). What else it needs is a `Connection`
that runs SQL (`addRow`, `select`, `selectMaxId`), `SimpleResultSet` column types, `Blob`/`Clob`/`InputStream`
parameters and `getArray`.

### 10g: methods that run SQL on the session's Connection

`testFunctions` itself cannot pass on the harness: it ends with `CREATE ALIAS sql AS 'ResultSet sql(Connection conn,
String sql) ...'` (TestFunctions.java:1019), Java source a Rust engine cannot compile. What precedes it (lines
832-1017) is ported as `tests/test_functions.rs::test_functions`, with the Java statements and expected values.

- `JavaMethod.sql` / `sql_table` (`SqlCall`, `SqlTableCall`): the port of a method that takes the `Connection` and
  runs statements on it. A `CALL`/expression runs it with the statement's own transaction (`FiringSession::for_method`,
  the session a trigger gets); an `SQLException` of its statements reaches the caller with its code (`select('ERROR')`
  is 42001), anything else is `EXCEPTION_IN_FUNCTION_1`. `TriggerConnection::query_with_columns` answers rows and
  column labels/types.
- A function table of such a method needs its columns at prepare time from a real call (`SELECT_F('ERROR')` fails
  when prepared, as in H2). Resolution holds the database and session shared, so it records the call it needs and
  fails; `query::prepare` makes the call on the preparing session (`PreparingSession`) and resolves again.
- `JavaType` gained `boolean`, `byte`, `short`, `Integer`, `Blob`, `Clob`. Ported: `addRow`, `select`, `selectMaxId`,
  `resultSetWithNull`, `simpleResultSet`, `getArray`, `root` (a negative argument counts as `TestBase.logError`:
  `junit_classes::logged_errors`), `blob`, `clob`.
- Not in the Rust test: lines 934-989 (`java.sql.Array` calls `getArray(1, -1)`, `getResultSet(map)`, `free()`), which
  are methods of the JDBC client's `JdbcArray`; h2-rs's Rust JDBC layer has no Array object. The harness runs them
  with H2's own client, so they are not lost once the alias at line 1019 is out of the way.
- `blob2stream`/`stream2stream` (after line 1019) are not ported.

### 10h: spatial indexes

`datatypes/geometry.sql` 90 of 90, `functions/aggregate/envelope.sql` 34 of 34, `indexes.sql` 234 of 234 (the three
pins moved from 89, 29 and 230). `tests/spatial_index.rs` compares h2-rs with H2 2.3.230 on the statements of those
scripts and of `TestSpatial`'s index methods, and has H2 and h2-rs open each other's file.

- `IndexStorage::Spatial(map)` (`MVSpatialIndex`): `index.<id>` is an R-tree map (section 10i) of
  `VersionedValue(NullValue)`s, opened as H2 opens it (`type:rtree`, no `key`/`val` entries; volatile when the table or
  the index is not persistent). `add`/`remove`/`update` put and remove `SpatialKey(rowKey, minx, maxx, miny, maxy)`
  (single precision; a NULL or empty geometry has a null key and is not added) through the transaction layer, so the
  entries carry undo records, commit and roll back like any other map's. `Index.update` is remove then add. Reads
  are `MVSpatialIndex.find` / `findByGeometry`: `keyIterator(null)` or `findIntersectingKeys` over the current root in
  tree order, each key kept when `TransactionMap.containsKey` (`TransactionStore::spatial_keys`), so the order of a
  scan without `ORDER BY` and `ESTIMATED_ENVELOPE` (the union of the root page's keys, `spatial_root_keys`) are H2's.
  `TRUNCATE` clears the map. An index whose map is empty on a table with rows is rebuilt (`needRebuild`); an R-tree
  map H2 wrote is read as it is, and the other way round (`tests/spatial_index.rs`: both sides read each other's file
  with the same entries in the same order, and each extends the other's).
- The decision maker of a write sees what `MVRTreeMap.operate`'s leaf sees (`MvStore::rtree_probe`: the entry of the
  leaf the descent chooses, by id), not `get`'s: an `UPDATE` that moves a geometry puts the new key beside the old one
  in another leaf, the rollback leaves both (402 entries for 400 rows in 2.3.230), and the next read through the stale
  entry fails as H2's does: `MVTable.getRow` throws `ROW_NOT_FOUND_IN_PRIMARY_INDEX`, which an embedded statement ends
  as `LOCK_TIMEOUT_1` once `Command.filterConcurrentUpdate`'s retries run out (`JdbcStatement`; the TCP server keeps
  retrying). `tests/spatial_index.rs::rollback_of_moved_geometries` pins it.
- `MVSpatialIndex`'s constructor errors (`Can only index one column`, descending, `NULLS FIRST`/`LAST`, non-geometry
  column) as `FEATURE_NOT_SUPPORTED_1`.
- Planner: `IndexCondition.SPATIAL_INTERSECTS` (16) for `&&`, in both operand orders; `MVSpatialIndex.getCost` (never
  without a `&&` on its column); `Index.getCostRangeIndex`'s spatial branch; the spatial index as a scan index for the
  cost; `MIN`/`MAX` do not use it (`canGetFirstOrLast`); `ENVELOPE(col)` over it is a quick aggregate (`direct lookup`).
- `TableInfoFunction`: `ESTIMATED_ENVELOPE(table, column)` (the single-precision union of the keys of the map's root page) and `DISK_SPACE_USED(table)`.

### 10i: the R-tree map (`MVRTreeMap`)

`org.h2.mvstore.rtree.{MVRTreeMap, SpatialDataType, Spatial/DefaultSpatial, RTreeCursor}` and
`org.h2.mvstore.db.SpatialKey` are ported (`src/mvstore/rtree.rs` for the key and the rectangle arithmetic,
`src/mvstore/store/rtree_ops.rs` for the map). `tests/test_mv_rtree.rs` has `TestMVRTree`'s 8 methods with the Java
inputs (`Random` seeds, `float` arithmetic) and own tests that exchange R-tree map files with H2 2.3.230.

- A map opened with `MvStore::open_rtree_map(name, dimensions, value_type)` has `type:rtree` in its meta entry (as
  `MVRTreeMap.asString`) and the key type `DataType::Spatial(SpatialDataType)` (`Datum::Spatial(SpatialKey)`). Its
  pages are the B-tree's pages with the R-tree's shape: a node's keys are bounding boxes (id 0) and it has one more
  child reference than keys, the last one empty (position 0, count 0), which `Page::read`/`write` already handled;
  the cursors count children minus one (`getChildPageCount`). `MvStore::put`, `get` and `remove` route to the R-tree
  operations when the key type is spatial (no binary search: keys are found by rectangle, then compared by id).
- `rtree_add`, `rtree_find_intersecting_keys`, `rtree_find_contained_keys` (a cursor with `skip_keys`),
  `rtree_node_keys` (`addNodeKeys`), `rtree_set_quadratic_split` (the linear split is the default; the flag is not
  stored). `entries`/`cursor` walk in tree order.
- The same inputs build the same tree as H2: `tree_shape_equals_the_one_h2_builds` compares the node pages' bounding
  boxes and the order of the entries of a file H2 writes (1500 entries, commits, removals) with this port's file and
  with its read of H2's. Splits are decided by the key count (48 per page); the memory-based split (16 KiB) is H2's
  rule with this port's stand-in size estimate (section on `estimate_memory`), so a map of very large values may split
  at other points than H2's. `SpatialDataType` is a registered type nowhere (H2 opens such maps with a builder), so
  the type registry never names it.
- `TestMVStoreTool.testCompact` now fills its `rtree` map (`compact_with_types` names the map's types).
- The transactional map over it is `IndexStorage::Spatial` (section 10h).
- Not done: `MVRTreeMap` with decision makers of its own (the transaction layer probes the leaf, decides, then puts or
  removes), and `MVMap.rewritePage`-style compaction of R-tree pages.

### 10j: `TestSpatial`'s Java aliases

JTS has no Rust twin; only what the test class's aliases need is ported. `JavaType::Geometry` (`org.locationtech.jts.geom.Geometry`)
is a GEOMETRY value (its EWKB) as a parameter, a result and a column type. `junit_classes::TEST_SPATIAL` registers
`geomFromText(String, int)` (JTS `WKTReader` without the `SRID=` prefix, then `setSRID`), `getObjectString(Geometry)`
(`Geometry.toString()`, the WKT without the SRID), `pointTable(double, double)` (column `THE_GEOM`) and
`getRandomGeometryTable(long, long, double x5)` (column `the_geom`, `getRandomGeometry`'s line strings from
`java.util.Random(seed)`, `JavaRandom`); `TableEnvelope` (`org.h2.test.db.TestSpatial$TableEnvelope`) is an `Aggregate`
whose result is `GeometryFactory.toGeometry(envelope)`. Everything else `testSpatial` does with JTS (WKB writers, `Envelope`,
`GeometryFactory`) runs in the client JVM. With them the class's one top-level method passes and is pinned in
`coverage.txt`.

### 10k: planner leftovers of 10h

`_ROWID_` is an index condition column (`query::ROWID`, H2's column id -1): `_ROWID_ = c`, `<`, `>`, `BETWEEN`, ... show in
a plan after the index (`tableScan: _ROWID_ = CAST(5 AS BIGINT)`, also beside a spatial index's `&&`), count in the cost
(`indexConditions.size()`), make no mask (`TableFilter.getBestPlanItem`: `id >= 0`), and survive `TableFilter.prepare`'s
removal of conditions the index lacks. They do not narrow the cursor: the `WHERE` still filters. `tests/planner_leftovers.rs`
compares plans with H2 2.3.230.

### 10l: view condition pushdown, `Query.addGlobalCondition` on a `Select`

A view or derived table over a plain query (not a UNION or VALUES, not a CTE) takes the outer filter's index conditions
into its own plan, as H2's `QueryExpressionTable.getBestPlanItem` / `RegularQueryExpressionIndex` do. `view_pushdown`
(`src/command/query.rs`), called from `plan()` for each such filter after the join order: the usable conditions give the
masks (`TableFilter.getBestPlanItem`; an `IN` next to other conditions makes no mask on a view column), the masks give
one `?n` parameter per set bit in column order (equality `IS NOT DISTINCT FROM`, start `>=`, end `<=`, spatial `&&`;
numbered after the parameters of the outer statement for a derived table, from 1 for a view), each is
`Select.addGlobalCondition`ed to a copy of the query (WHERE; a GROUP BY key to WHERE and any other column of a group
query to HAVING; a window query to QUALIFY; a column that is not query-comparable gets `?n IS NOT DISTINCT FROM ?n`) and
the copy is planned again (`Filter.pushed`, printed by `index_plan`; `PlanInfo.global` prints
`local _LOCAL_AND_GLOBAL_ global`). The filter keeps the conditions `TableFilter.prepare` keeps (first index column, or
any but an IN list; always false ones only when there are no masks). The view is still run as before: the pushed query is
only planned and printed. A view or derived table with OFFSET/FETCH or DISTINCT ON takes no conditions. An always false
condition reads nothing from a view (`IndexCursor.find`). `EXPLAIN` without `ANALYZE` needs no parameter values.

Not done (patch-queue of 1286): a view index is cached by its masks per session, so
H2's plan after a run of the same view shows that run's `scanCount` and ours does not, and view costs still feed the join
order as 1.0 (class (c)); non-comparable columns other than ROWNUM, window functions and `@x := ...`.

### 10m: view condition pushdown over UNION and VALUES

`view_pushdown` also takes a view or derived table over a set operation (`Query.allowGlobalConditions`: `SelectUnion`
asks both sides, its own ORDER BY / LIMIT is not asked; a side with OFFSET, FETCH or DISTINCT ON, or any `VALUES`, refuses).
`push_global_conditions` (`src/command/query.rs`) is `SelectUnion.addGlobalCondition`: the same `?n` parameter is added
to both sides (to the left one only for EXCEPT, nested set operations recurse), each side is a `Select` handled as in 10l
and planned again. A refusing view prints its query unpushed, with only an always false condition after `:`. A derived
table over `VALUES` rows (not a view: `TableValueConstructorTable`, `VirtualConstructedTableIndex`) keeps the conditions
`TableFilter.prepare` keeps on its scan (`table scan: C1 = 1`, the table's own column names `C1`.., an IN list only when it
is the sole condition).

A union view or derived table with its own LIMIT / OFFSET / FETCH (a wrapper query) is *run* with the conditions: H2 passes the outer conditions to the view's query as parameters, so the sides are filtered before the limit.
`Filter.pushed_args` holds the parameter values (the comparison's expression; an IN list runs the query once per
distinct non-NULL value, sorted, as `IndexCursor` does; two IN lists or an unusable condition keep the old path), and
`bake_global_conditions` turns the `_LOCAL_AND_GLOBAL_` conditions of the pushed query into its WHERE / HAVING / QUALIFY
for the run. Other views are not run pushed: their rows are the same either way. `limited_union_view_filters_before_the_limit`
covers equality, range, IN (with and without a second condition, duplicates, NULL), GROUP BY sides and OFFSET/FETCH.

### 10n: view index cache and view costs in the join order

`QueryExpressionTable.getBestPlanItem` keeps a `RegularQueryExpressionIndex` per (view, masks) in the session
(`SessionLocal.viewIndexCache`, 64 entries, 10 s `VIEW_COST_CACHE_MAX_AGE`; a derived table's index lives for its
statement) and costs the view with its query's `getCost()`. `view_index` (`src/command/query.rs`) is that index: the
view's query with the usable conditions pushed (10l, 10m) and planned once, cached in `Database.view_indexes` by
(session id, view id, masks) and cleared by the DDL that H2 clears it for (`TableView.clearIndexCaches`: view and table
changes, `ddl::update`). A later plan reuses the cached plan, so DML does not change it.

- Join order: `best_plan_item` of a view or derived table over a plain query is `view_plan_cost`: the pushed query's
  `Query.getCost()` (`query_cost`: a select's plan cost, a set operation's sides added) for the masks the usable conditions
  give, less `TableFilter`'s `cost * conditions / 100 / (position + 1)`. A view over a big table sorts after one over a
  small table, as in H2 (`join_order_follows_the_costs_of_views`).
- `scanCount`: a view's pushed query is now what runs (every view over a plain query or set operation, with arguments
  from the outer conditions; `pushed_arguments`). Its filters' scan counts of the last run are kept in the cached index
  (`ViewIndex.pushed`), so an `EXPLAIN` after a run of the same view and masks shows them inside the pushed query
  (`view_index_cache_shows_the_scan_counts_of_earlier_runs`).


### 10o: leftovers of 10n

All four in `tests/planner_leftovers.rs`, compared with H2 2.3.230 exactly.

- Nested views (`nested_views_keep_their_scan_counts`): a view inside a pushed view runs pushed too, with its own
  conditions, and `scan_counts` / `set_scan_counts` follow the pushed copy a filter holds instead of the view's own query,
  so the inner `scanCount`s of the last run print inside the outer pushed query.
- NULL values (`null_values_of_view_conditions`, `null_bounds_on_a_table_index`): `IndexCursor` does not skip a
  comparison with NULL: the NULL is a search row (it sorts first), the index is scanned from or to it, and the condition
  rejects the rows afterwards, so `scanCount` counts those rows. `cursor_keys` did return no rows for a NULL bound;
  `getMax` never lets a NULL bound win over another. A primary key's NULL start is `Long.MIN_VALUE`: every row.
- `Table.isQueryComparable` (`explain_of_non_comparable_views`): decided per table, not per column. A derived table is
  comparable when the query that holds it (its top query: select list, joins, WHERE, HAVING, QUALIFY) has no
  `ROWNUM()`, window function or variable assignment, and every table of its query is; a view when every table of its
  query is. Comparison, `IS NULL` and boolean tests then make no index condition for a table that is not (`IN` still
  does). A view with a ROWNUM column is comparable itself: `Select.addGlobalCondition` turns the condition on that
  column into an always true one, and the conditions on its other columns are pushed (`R` counts after them). The old rule
  ("a column that is not comparable stops every push") ran such views unpushed.
- Expiry (`view_index_expires_after_ten_seconds`): a plan 9 s after a run shows its scan counts, one after 11.5 s does
  not (`--SLEEP <ms>` statements pause both sessions; `H2Tool exec` knows the directive).

### 10m: crash safety, the fault-injecting file layer

Area 11 (section 5) starts with the file layer. `MvStore::open_on_file(name, Box<dyn StoreFile>, size, config)` and
`MvStore::sync_file` (cargo feature `fault-injection`, off in every build except this crate's own tests, which switch it
on through a dev-dependency on the crate itself; the embedded API is unchanged) put any file under the store.
`tests/common/fault_fs.rs` has `MemFs` (`memFS:`), `UnstableFile` (`FilePathUnstable`: the call that takes the countdown
to 0 fails with "Disk full", once; partial writes write a random head of what is left) and `ReorderFile`
(`FilePathReorderWrites`: operations reach the read view at once and the base file on `force`, on overlap, by chance or
after 45 s; dropping the file is the power failure), with H2's counting and `java.util.Random` use. The countdown, seed and
partial-writes flag are per `Faults` value, not Java's statics, so tests of a binary do not share them.

- `TestReorderWrites.testMVStore` (`tests/test_reorder_writes.rs`): both runs (partial writes off and on), 100 rounds each.
  `testFileSystem` tests `FilePathReorderWrites` itself: out.
- `TestKillProcessWhileWriting` (`tests/test_kill_process_while_writing.rs`): `test()` over 10 seeds and every failing
  operation. Upstream's `verify()` deletes the file before opening it, so it only checks that an empty store opens;
  `reopen_keeps_a_consistent_store` (h2-rs's own) reopens the failed file as it is and reads every entry. A file cut
  short inside the two header blocks (a partial header write on creation) is refused, by H2 2.3.230 too (checked on the jar).
- `TestPowerOff` and `TestDiskFull` are in 10q; `TestKillRestart` and `TestKillRestartMulti` in 10p.

### 10p: `TestKillRestart` and `TestKillRestartMulti`, child processes

Upstream starts `java -cp ... <TestClass> -url ...`, kills the child once it prints `#Running`, and reopens the file
database it left. The Rust ports need no pluggable file layer: the child is the test binary itself
(`tests/common/child_process.rs`; a `#[test]` that runs only when `H2RS_CHILD_URL` is set), so no extra binary target
exists. The parent reads the child's `#` protocol lines (libtest's own lines are dropped) with upstream's timeouts.

- `TestKillRestart` (`tests/test_kill_restart.rs`): the child's statements and `Random(0)` choices verbatim, 2 rounds
  (`getSize(2, 15)` without `config.big`), 100 ms before the kill. h2-rs's own check at the end: the reopened database
  holds the table the killed child created.
- `TestKillRestartMulti` (`tests/test_kill_restart_multi.rs`): the child's statement mix over 1 to 5 connections with
  `RETENTION_TIME=0`, 3 rounds, 10..110 ms before the kill; the parent copies the database files (upstream zips them with
  `Backup.execute`; kept as `...-backup-<i>.error` on a failed round, dropped on success), reopens (retrying
  `DATABASE_ALREADY_OPEN_1` three times), reads every `TEST<i>` in both scan orders, `DROP ALL OBJECTS`, reopens, closes.
- Differences from upstream, both on the harsher side: the kill is SIGKILL (Java's `destroy()` is SIGTERM, which runs the
  JVM's shutdown hooks); the child's `Random` in the multi test is unseeded, as upstream's, so a run is not reproducible.
- Both pass on h2-rs as it is; no engine change.

### 10q: the SQL engine on the file layer; `TestDiskFull`, `TestPowerOff`

The engine opened its store with `MvStore::open_with(path)` on the real file system. `h2database::engine::file_layer`
(cargo feature `fault-injection`, as 10m; nothing is registered unless a test does it, the embedded API is unchanged)
is H2's `FilePath.get`: a test registers a `FileLayer` under a prefix (`memFS:`, `unstable:memFS:`), and a database whose
name starts with it keeps its `<name>.mv.db` on that layer (`exists`, `open` through `MvStore::open_on_file`, `delete`
for a database deleted on disconnect, `write_file` for `SCRIPT TO 'memFS:..'`); `ConnectionInfo` accepts such a
name as absolute. `tests/common/fault_fs.rs` has `MemLayer` for it (`unstable:` is dropped from a file's key, so both
prefixes name the same memory files). The seam has tests of its own (`tests/test_file_layer.rs`).

`setPowerOffCount` is not a file-layer fault: H2's MVStore never calls `checkPowerOff`, `Command.executeUpdate` /
`executeQuery` and `SessionLocal.close` do. `Database.power_off_count` (feature-gated) counts those in
`SessionLocal::execute_update` / `execute_query` / `close`; at the end of the countdown the store is closed without
writing and the call ends with `DATABASE_IS_CLOSED` (90098), as it does from then on. `set_initial_power_off_count` is
`Database.setInitialPowerOffCount`. The counts match H2: a whole `testLobCrash` insert counts 1 and a whole
`testRun` 15 (measured on the jar with the same statements and URL).

Two engine fixes the ports found (both real divergences, red first):

- `MvStore::commit`: a failed chunk write is a panic in H2 (`MVStore.storeNow`: `panic(e)`, then `closeImmediately()`);
  h2-rs left the store open after the failed chunk write, and the next statement failed with `Chunk 5 not
  found` (`TestDiskFull`, x = 46). The store is now closed, and every later call finds it closed.
- `store_error`: `ERROR_CLOSED` is `DATABASE_IS_CLOSED` (`Store.convertMVStoreException`), not `GENERAL_ERROR_1`.

- `TestDiskFull.test()` (`tests/test_disk_full.rs`): `test(MAX_VALUE)`, then every `x` below the writes a clean run
  makes plus 10, with partial writes on; the statements, URL options and the error codes allowed after a failure are
  upstream's. After a failure the database is reopened and `SCRIPT TO 'memFS:test.sql'` runs; the test asserts that
  this happened for more than 10 values of `x` .
- `TestPowerOff` (`tests/test_power_off.rs`): `testLobCrash`, `testSummaryCrash`, `testCrash`, `testShutdown`,
  `testMemoryTables`, `testPersistentTables` (with `testRun`, `runTest`, `recoverAndCheckConsistency`) on `memFS:/powerOff`
  with upstream's URL options. Upstream's default configuration: `getSize(1, 20)` is 1 and `getSize(3, 100)` is 3.
- Left over: a failed write in a statement ends with `GENERAL_ERROR_1` where H2 answers `IO_EXCEPTION_1` with the file
  name (`store_error` has no file name; the codes `TestDiskFull` accepts do not need it). `CreateTable`'s extra
  `checkPowerOff` on its failure path is not ported.
