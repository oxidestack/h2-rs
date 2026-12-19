# H2 2.3.230's JUnit test sources, for the networked harness

`test/` is `upstream/h2/src/test/**/*.java` and `tools/` the 17 files of `upstream/h2/src/tools/` that
`org.h2.test.TestAll` compiles against (`org.h2.build.BuildBase`, `org.h2.dev.*`), copied verbatim from tag
`version-2.3.230` (see docs/upstream-tests.md): CI does not fetch `upstream/`. The `.sql` scripts are in
`tests/fixtures/h2-scripts/` and run through `tests/h2_junit.rs`'s sibling `tests/h2_scripts.rs` instead.

The h2-rs files beside them, read by `tests/h2_junit.rs` (`docs/upstream-tests.md` section 3):

- `classes.txt`: the classes the harness runs, each in the configurations it names (`mem` = TestAll's networked
  memory, `file` = networked file).
- `skip.txt`: `Class.method reason`, methods the agent skips (recorded as skipped, never counted as passing).
- `coverage.txt`: per class and configuration, the methods that passed on h2-rs. It may only grow: a pinned method
  that fails turns the test red; `H2RS_BLESS=1` re-pins.
- `timing.txt`: `Class.method reason`, the methods whose assertion races the clock; a class run is repeated (3 runs at
  most) while one of them fails, because H2's own server loses the same way under a host stall (keycloak-rs 1340).
