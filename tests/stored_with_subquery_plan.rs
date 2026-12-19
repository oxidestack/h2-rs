//! A column DEFAULT or a CHECK constraint whose subquery has a WITH clause and GROUP BY, HAVING, ORDER BY, FETCH or
//! joins, in its body or in a common table expression. As for a subquery without WITH (//! tests/stored_subquery_plan.rs), H2 keeps the prepared query's `getPlanSQL`: `Query.writeWithList` with each CTE's
//! prepared SQL, then the body with joins in the optimizer's order and inner join conditions in WHERE, ORDER BY
//! result columns as their index, RIGHT JOIN flipped. Every expected answer here was taken from H2 2.3.230
//! (tools/h2-2.3.230.jar).

use h2database::jdbc::{JdbcConnection, JdbcStatement};

fn conn(name: &str) -> JdbcConnection {
    JdbcConnection::connect(&format!("jdbc:h2:mem:{name}"), "", "").unwrap()
}

fn ok(st: &mut JdbcStatement, sql: &str) {
    st.execute_update(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message()));
}

fn err(st: &mut JdbcStatement, sql: &str) -> (i32, String) {
    let e = st.execute_update(sql).expect_err(sql);
    (e.error_code, e.message())
}

fn rows(st: &mut JdbcStatement, sql: &str) -> Vec<(String, String)> {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    let get = |r, c| rs.get_string(r, c).unwrap_or_else(|| "null".into());
    (0..rs.row_count()).map(|r| (get(r, 0), get(r, 1))).collect()
}

fn expect(st: &mut JdbcStatement, sql: &str, expected: &[(&str, &str)]) {
    let got = rows(st, sql);
    assert_eq!(got.len(), expected.len(), "{sql}: {got:?}");
    for ((n, v), (en, ev)) in got.iter().zip(expected) {
        assert_eq!((n.as_str(), v.as_str()), (*en, *ev), "{sql}");
    }
}

#[test]
fn defaults_and_checks_keep_the_prepared_with_query_plan() {
    let c = conn("stored_with_subquery_plan_text");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE S(Y INT, Z INT)");
    for sql in [
        "CREATE TABLE T1(X INT DEFAULT (WITH W AS (SELECT Y, Z FROM S) SELECT MAX(Y) FROM W GROUP BY Z))",
        "CREATE TABLE T2(X INT DEFAULT (WITH W AS (SELECT Y FROM S) SELECT Y FROM W ORDER BY Y FETCH FIRST ROW ONLY))",
        "CREATE TABLE T3(X INT DEFAULT (WITH W AS (SELECT Y FROM S) SELECT MAX(A.Y) FROM W A JOIN S B ON A.Y = B.Y))",
        "CREATE TABLE T4(X INT DEFAULT (WITH W AS (SELECT Y FROM S GROUP BY Y) SELECT MAX(Y) FROM W))",
        "CREATE TABLE T5(X INT DEFAULT (WITH W AS (SELECT A.Y FROM S A JOIN S B ON A.Z = B.Z) SELECT MAX(Y) FROM W))",
        "CREATE TABLE T6(X INT DEFAULT (WITH W AS (SELECT Y FROM S ORDER BY Y) SELECT MAX(Y) FROM W))",
        "CREATE TABLE T7(X INT DEFAULT (WITH W AS (SELECT Y FROM S) SELECT MAX(Y) FROM W GROUP BY Y HAVING COUNT(*) > 1))",
        "CREATE TABLE T8(X INT DEFAULT (WITH W AS (SELECT Y FROM S) SELECT MAX(A.Y) FROM W A LEFT JOIN W B ON A.Y = B.Y))",
        "CREATE TABLE T9(X INT DEFAULT (WITH W AS (SELECT Y FROM S), V AS (SELECT Y FROM W GROUP BY Y) SELECT MAX(Y) FROM V))",
        "CREATE TABLE T10(X INT DEFAULT (WITH W AS (SELECT Y FROM S) SELECT Y FROM W ORDER BY 1))",
        "CREATE TABLE T11(X INT DEFAULT (WITH W(Q) AS (SELECT Y FROM S) SELECT MAX(Q) FROM W GROUP BY Q))",
        "CREATE TABLE T12(X INT DEFAULT (WITH W AS (SELECT Y FROM S) SELECT Y FROM W UNION SELECT Z FROM S ORDER BY 1))",
        "CREATE TABLE T13(X INT DEFAULT (WITH RECURSIVE R(N) AS (SELECT 1 UNION ALL SELECT N + 1 FROM R WHERE N < 3) SELECT MAX(N) FROM R GROUP BY N))",
        "CREATE TABLE T14(X INT, CHECK (X > (WITH W AS (SELECT Y, Z FROM S) SELECT MAX(Y) FROM W GROUP BY Z)))",
        "CREATE TABLE T15(X INT, CHECK (X IN (WITH W AS (SELECT Y FROM S) SELECT A.Y FROM W A JOIN S B ON A.Y = B.Y ORDER BY 1)))",
        "CREATE TABLE T16(X INT, CHECK (EXISTS (WITH W AS (SELECT Y FROM S) SELECT Y FROM W WHERE Y = X GROUP BY Y HAVING COUNT(*) > 0)))",
        "CREATE TABLE T19(X INT DEFAULT (WITH W AS (SELECT Y FROM S) SELECT MAX(A.Y) FROM W A RIGHT JOIN S B ON A.Y = B.Y))",
    ] {
        ok(&mut st, sql);
    }
    let defaults = "SELECT TABLE_NAME, COLUMN_DEFAULT FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_SCHEMA = 'PUBLIC' \
                    AND COLUMN_DEFAULT IS NOT NULL ORDER BY TABLE_NAME";
    expect(
        &mut st,
        defaults,
        &[
            (
                "T1",
                "(WITH \"W\"(\"Y\", \"Z\") AS (\n    SELECT\n        \"Y\",\n        \"Z\"\n    FROM \"PUBLIC\".\"S\"\n)\nSELECT\n    MAX(\"Y\")\nFROM \"W\" \"W\"\nGROUP BY \"Z\")",
            ),
            (
                "T10",
                "(WITH \"W\"(\"Y\") AS (\n    SELECT\n        \"Y\"\n    FROM \"PUBLIC\".\"S\"\n)\nSELECT\n    \"Y\"\nFROM \"W\" \"W\"\nORDER BY 1)",
            ),
            (
                "T11",
                "(WITH \"W\"(\"Q\") AS (\n    SELECT\n        \"Y\"\n    FROM \"PUBLIC\".\"S\"\n)\nSELECT\n    MAX(\"Q\")\nFROM \"W\" \"W\"\nGROUP BY \"Q\")",
            ),
            (
                "T12",
                "(WITH \"W\"(\"Y\") AS (\n    SELECT\n        \"Y\"\n    FROM \"PUBLIC\".\"S\"\n)\n(SELECT\n    \"Y\"\nFROM \"W\" \"W\")\nUNION\n(SELECT\n    \"Z\"\nFROM \"PUBLIC\".\"S\")\nORDER BY 1)",
            ),
            (
                "T13",
                "(WITH  RECURSIVE \"R\"(\"N\") AS (\n    (SELECT\n        1)\n    UNION ALL\n    (SELECT\n        \"N\" + 1\n    FROM \"R\"\n    WHERE \"N\" < 3)\n)\nSELECT\n    MAX(\"N\")\nFROM \"R\" \"R\"\nGROUP BY \"N\")",
            ),
            (
                "T19",
                "(WITH \"W\"(\"Y\") AS (\n    SELECT\n        \"Y\"\n    FROM \"PUBLIC\".\"S\"\n)\nSELECT\n    MAX(\"A\".\"Y\")\nFROM \"PUBLIC\".\"S\" \"B\"\nLEFT OUTER JOIN \"W\" \"A\"\n    ON \"A\".\"Y\" = \"B\".\"Y\")",
            ),
            (
                "T2",
                "(WITH \"W\"(\"Y\") AS (\n    SELECT\n        \"Y\"\n    FROM \"PUBLIC\".\"S\"\n)\nSELECT\n    \"Y\"\nFROM \"W\" \"W\"\nORDER BY 1\nFETCH FIRST ROW ONLY)",
            ),
            (
                "T3",
                "(WITH \"W\"(\"Y\") AS (\n    SELECT\n        \"Y\"\n    FROM \"PUBLIC\".\"S\"\n)\nSELECT\n    MAX(\"A\".\"Y\")\nFROM \"PUBLIC\".\"S\" \"B\"\nINNER JOIN \"W\" \"A\"\n    ON 1=1\nWHERE \"A\".\"Y\" = \"B\".\"Y\")",
            ),
            (
                "T4",
                "(WITH \"W\"(\"Y\") AS (\n    SELECT\n        \"Y\"\n    FROM \"PUBLIC\".\"S\"\n    GROUP BY \"Y\"\n)\nSELECT\n    MAX(\"Y\")\nFROM \"W\" \"W\")",
            ),
            (
                "T5",
                "(WITH \"W\"(\"Y\") AS (\n    SELECT\n        \"A\".\"Y\"\n    FROM \"PUBLIC\".\"S\" \"A\"\n    INNER JOIN \"PUBLIC\".\"S\" \"B\"\n        ON 1=1\n    WHERE \"A\".\"Z\" = \"B\".\"Z\"\n)\nSELECT\n    MAX(\"Y\")\nFROM \"W\" \"W\")",
            ),
            (
                "T6",
                "(WITH \"W\"(\"Y\") AS (\n    SELECT\n        \"Y\"\n    FROM \"PUBLIC\".\"S\"\n    ORDER BY 1\n)\nSELECT\n    MAX(\"Y\")\nFROM \"W\" \"W\")",
            ),
            (
                "T7",
                "(WITH \"W\"(\"Y\") AS (\n    SELECT\n        \"Y\"\n    FROM \"PUBLIC\".\"S\"\n)\nSELECT\n    MAX(\"Y\")\nFROM \"W\" \"W\"\nGROUP BY \"Y\"\nHAVING COUNT(*) > 1)",
            ),
            (
                "T8",
                "(WITH \"W\"(\"Y\") AS (\n    SELECT\n        \"Y\"\n    FROM \"PUBLIC\".\"S\"\n)\nSELECT\n    MAX(\"A\".\"Y\")\nFROM \"W\" \"A\"\nLEFT OUTER JOIN \"W\" \"B\"\n    ON \"A\".\"Y\" = \"B\".\"Y\")",
            ),
            (
                "T9",
                "(WITH \"W\"(\"Y\") AS (\n    SELECT\n        \"Y\"\n    FROM \"PUBLIC\".\"S\"\n),\n\"V\"(\"Y\") AS (\n    SELECT\n        \"Y\"\n    FROM \"W\" \"W\"\n    GROUP BY \"Y\"\n)\nSELECT\n    MAX(\"Y\")\nFROM \"V\" \"V\")",
            ),
        ],
    );
    let checks = "SELECT CONSTRAINT_NAME, CHECK_CLAUSE FROM INFORMATION_SCHEMA.CHECK_CONSTRAINTS ORDER BY CHECK_CLAUSE";
    expect(
        &mut st,
        checks,
        &[
            (
                "CONSTRAINT_1",
                "\"X\" > (WITH \"W\"(\"Y\", \"Z\") AS (\n    SELECT\n        \"Y\",\n        \"Z\"\n    FROM \"PUBLIC\".\"S\"\n)\nSELECT\n    MAX(\"Y\")\nFROM \"W\" \"W\"\nGROUP BY \"Z\")",
            ),
            (
                "CONSTRAINT_14",
                "\"X\" IN(    WITH \"W\"(\"Y\") AS (\n        SELECT\n            \"Y\"\n        FROM \"PUBLIC\".\"S\"\n    )\n    SELECT DISTINCT\n        \"A\".\"Y\"\n    FROM \"PUBLIC\".\"S\" \"B\"\n    INNER JOIN \"W\" \"A\"\n        ON 1=1\n    WHERE \"A\".\"Y\" = \"B\".\"Y\"\n    ORDER BY 1)",
            ),
            (
                "CONSTRAINT_141",
                "EXISTS(    WITH \"W\"(\"Y\") AS (\n        SELECT\n            \"Y\"\n        FROM \"PUBLIC\".\"S\"\n    )\n    SELECT\n        \"Y\"\n    FROM \"W\" \"W\"\n    WHERE \"Y\" = \"X\"\n    GROUP BY \"Y\"\n    HAVING COUNT(*) > 0)",
            ),
        ],
    );
    // a WITH query that does not prepare fails the DDL
    let (code, msg) = err(
        &mut st,
        "CREATE TABLE T17(X INT DEFAULT (WITH W AS (SELECT Y FROM S) SELECT Y FROM W FETCH FIRST ROW WITH TIES))",
    );
    assert_eq!(code, 90122, "{msg}");
    let (code, msg) = err(
        &mut st,
        "CREATE TABLE T18(X INT DEFAULT (WITH W AS (SELECT Y FROM S) SELECT MAX(Y) FROM W, S B WHERE W.Y = B.Z))",
    );
    assert_eq!(code, 90059, "{msg}");
    assert!(msg.starts_with("Ambiguous column name \"Y\""), "{msg}");
}

#[test]
fn such_defaults_and_checks_are_evaluated() {
    let c = conn("stored_with_subquery_plan_eval");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE S(Y INT, Z INT)");
    ok(&mut st, "INSERT INTO S VALUES (1, 10), (2, 10), (3, 20), (3, 30)");
    ok(
        &mut st,
        "CREATE TABLE T1(I INT, X INT DEFAULT (WITH W AS (SELECT Y, Z FROM S) SELECT MAX(Y) FROM W GROUP BY Z ORDER BY 1 DESC FETCH FIRST ROW ONLY))",
    );
    ok(&mut st, "INSERT INTO T1(I) VALUES 1");
    ok(
        &mut st,
        "CREATE TABLE T3(I INT, X INT DEFAULT (WITH W AS (SELECT Y FROM S) SELECT MAX(A.Y) FROM W A JOIN S B ON A.Y = B.Z))",
    );
    ok(&mut st, "INSERT INTO T3(I) VALUES 1");
    ok(
        &mut st,
        "CREATE TABLE T4(I INT, X INT DEFAULT (WITH W AS (SELECT Y FROM S GROUP BY Y) SELECT COUNT(*) FROM W))",
    );
    ok(&mut st, "INSERT INTO T4(I) VALUES 1");
    expect(
        &mut st,
        "SELECT * FROM T1 UNION ALL SELECT * FROM T3 UNION ALL SELECT * FROM T4",
        &[("1", "3"), ("1", "null"), ("1", "3")],
    );
    ok(
        &mut st,
        "CREATE TABLE T14(X INT, CHECK (X > (WITH W AS (SELECT Y, Z FROM S) SELECT MAX(Y) FROM W GROUP BY Z ORDER BY 1 FETCH FIRST ROW ONLY)))",
    );
    ok(&mut st, "INSERT INTO T14 VALUES 3");
    assert_eq!(err(&mut st, "INSERT INTO T14 VALUES 1").0, 23513);
    ok(
        &mut st,
        "CREATE TABLE T15(X INT, CHECK (X IN (WITH W AS (SELECT Y FROM S) SELECT A.Y FROM W A JOIN S B ON A.Y = B.Y WHERE B.Z > 10)))",
    );
    ok(&mut st, "INSERT INTO T15 VALUES 3");
    assert_eq!(err(&mut st, "INSERT INTO T15 VALUES 1").0, 23513);
    ok(
        &mut st,
        "CREATE TABLE T16(X INT, CHECK (EXISTS (WITH W AS (SELECT Y FROM S) SELECT Y FROM W WHERE Y = X GROUP BY Y HAVING COUNT(*) > 1)))",
    );
    ok(&mut st, "INSERT INTO T16 VALUES 3");
    let (code, msg) = err(&mut st, "INSERT INTO T16 VALUES 2");
    assert_eq!(code, 23513);
    assert!(msg.starts_with("Check constraint violation: \"CONSTRAINT_141: \""), "{msg}");
    // the tables a CTE reads are dependencies
    let (code, msg) = err(&mut st, "DROP TABLE S");
    assert_eq!(code, 90107, "{msg}");
    // the jar names T4: Database.getDependentTable walks the schema's tables in ConcurrentHashMap order, which is
    // not contract (keycloak-rs: collection order is not emulated); any of the dependents is H2's answer for some
    // order
    let named = ["T1", "T3", "T4"].map(|t| format!("Cannot drop \"PUBLIC.S\" because \"PUBLIC.{t}\" depends on it"));
    assert!(named.iter().any(|m| msg.starts_with(m.as_str())), "{msg}");
}

#[test]
fn alter_table_and_domains_keep_the_plan_too() {
    let c = conn("stored_with_subquery_plan_alter");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE T1(I INT, X INT)");
    ok(&mut st, "CREATE TABLE U(X INT)");
    assert_eq!(
        err(
            &mut st,
            "ALTER TABLE U ADD COLUMN D INT DEFAULT (WITH W AS (SELECT Y FROM T1) SELECT Y FROM W ORDER BY Y)"
        )
        .0,
        42122
    );
    for sql in [
        "ALTER TABLE U ADD COLUMN D INT DEFAULT (WITH W AS (SELECT X FROM T1) SELECT X FROM W ORDER BY X)",
        "ALTER TABLE U ALTER COLUMN X SET DEFAULT (WITH W AS (SELECT I FROM T1) SELECT MAX(I) FROM W GROUP BY I)",
        "ALTER TABLE U ADD CONSTRAINT C1 CHECK (X < (WITH W AS (SELECT I FROM T1) SELECT MAX(I) + 5 FROM W GROUP BY I))",
        "CREATE DOMAIN DD AS INT DEFAULT (WITH W AS (SELECT I FROM T1) SELECT MAX(I) FROM W GROUP BY I)",
        "CREATE DOMAIN DC AS INT CHECK (VALUE IN (WITH W AS (SELECT I FROM T1) SELECT I FROM W ORDER BY I))",
    ] {
        ok(&mut st, sql);
    }
    expect(
        &mut st,
        "SELECT COLUMN_NAME, COLUMN_DEFAULT FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = 'U' ORDER BY COLUMN_NAME",
        &[
            (
                "D",
                "(WITH \"W\"(\"X\") AS (\n    SELECT\n        \"X\"\n    FROM \"PUBLIC\".\"T1\"\n)\nSELECT\n    \"X\"\nFROM \"W\" \"W\"\nORDER BY 1)",
            ),
            (
                "X",
                "(WITH \"W\"(\"I\") AS (\n    SELECT\n        \"I\"\n    FROM \"PUBLIC\".\"T1\"\n)\nSELECT\n    MAX(\"I\")\nFROM \"W\" \"W\"\nGROUP BY \"I\")",
            ),
        ],
    );
    expect(
        &mut st,
        "SELECT DOMAIN_NAME, DOMAIN_DEFAULT FROM INFORMATION_SCHEMA.DOMAINS ORDER BY 1",
        &[
            ("DC", "null"),
            (
                "DD",
                "(WITH \"W\"(\"I\") AS (\n    SELECT\n        \"I\"\n    FROM \"PUBLIC\".\"T1\"\n)\nSELECT\n    MAX(\"I\")\nFROM \"W\" \"W\"\nGROUP BY \"I\")",
            ),
        ],
    );
    expect(
        &mut st,
        "SELECT CONSTRAINT_NAME, CHECK_CLAUSE FROM INFORMATION_SCHEMA.CHECK_CONSTRAINTS ORDER BY 1",
        &[
            (
                "C1",
                "\"X\" < (WITH \"W\"(\"I\") AS (\n    SELECT\n        \"I\"\n    FROM \"PUBLIC\".\"T1\"\n)\nSELECT\n    MAX(\"I\") + 5\nFROM \"W\" \"W\"\nGROUP BY \"I\")",
            ),
            (
                "CONSTRAINT_8",
                "VALUE IN(    WITH \"W\"(\"I\") AS (\n        SELECT\n            \"I\"\n        FROM \"PUBLIC\".\"T1\"\n    )\n    SELECT DISTINCT\n        \"I\"\n    FROM \"W\" \"W\"\n    ORDER BY 1)",
            ),
        ],
    );
}
