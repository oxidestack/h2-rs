//! A column DEFAULT / ON UPDATE or a CHECK constraint whose subquery has GROUP BY, HAVING, ORDER BY, OFFSET /
//! FETCH, DISTINCT ON, QUALIFY or joins. H2 optimizes the expression when the column or
//! constraint is created (`Subquery.optimize` prepares the query), so the SQL it keeps is the prepared query's
//! `getPlanSQL`: joins in the optimizer's order with inner join conditions moved to WHERE (`ON 1=1`), ORDER BY
//! terms that are result columns written as their index, GROUP BY aliases expanded. Every expected answer here
//! was taken from H2 2.3.230 (tools/h2-2.3.230.jar).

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

fn rows(st: &mut JdbcStatement, sql: &str) -> Vec<String> {
    assert!(st.execute(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message())));
    let rs = st.get_result_set().unwrap();
    let cols = rs.columns().len();
    (0..rs.row_count())
        .map(|r| (0..cols).map(|c| rs.get_string(r, c).unwrap_or_else(|| "null".into())).collect::<Vec<_>>().join("|"))
        .collect()
}

fn default_of(st: &mut JdbcStatement, table: &str) -> String {
    let sql = format!("SELECT COLUMN_DEFAULT FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = '{table}'");
    let mut r = rows(st, &sql);
    assert_eq!(r.len(), 1, "{table}");
    r.remove(0)
}

const FROM_S: &str = "FROM \"PUBLIC\".\"S\"";

#[test]
fn defaults_are_kept_as_the_prepared_query_plan() {
    let c = conn("stored_subquery_plan_defaults");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE S(Y INT, Z INT)");
    let cases: &[(&str, &str)] = &[
        ("T1", "SELECT MAX(Y) FROM S GROUP BY Y"),
        ("T2", "SELECT MAX(Y) FROM S GROUP BY Y HAVING COUNT(*) > 1"),
        ("T3", "SELECT MAX(Y) FROM S HAVING COUNT(*) > 1"),
        ("T4", "SELECT Y FROM S ORDER BY Y"),
        ("T5", "SELECT Y FROM S ORDER BY Y DESC NULLS LAST, Z"),
        ("T6", "SELECT Y FROM S ORDER BY 1"),
        ("T7", "SELECT Y FROM S ORDER BY Z FETCH FIRST ROW ONLY"),
        ("T9", "SELECT Y FROM S ORDER BY Y LIMIT 1"),
        ("T10", "SELECT MAX(A.Y) FROM S A JOIN S B ON A.Y = B.Y"),
        ("T11", "SELECT MAX(A.Y) FROM S A LEFT JOIN S B ON A.Y = B.Y"),
        ("T12", "SELECT MAX(A.Y) FROM S A RIGHT JOIN S B ON A.Y = B.Y"),
        ("T13", "SELECT MAX(A.Y) FROM S A CROSS JOIN S B"),
        ("T14", "SELECT MAX(A.Y) FROM S A, S B WHERE A.Y = B.Z"),
        ("T15", "SELECT MAX(A.Y) FROM S A NATURAL JOIN S B"),
        ("T16", "SELECT MAX(A.Y) FROM S A JOIN S B USING (Y)"),
        ("T17", "SELECT MAX(Y) FROM S GROUP BY Y, Z"),
        ("T18", "SELECT Y FROM S GROUP BY 1"),
        ("T19", "SELECT DISTINCT ON (Y) Z FROM S ORDER BY Y"),
        ("T20", "SELECT Y + 1 AS Q FROM S GROUP BY Q ORDER BY Q"),
        ("T21", "SELECT COUNT(*) FROM S GROUP BY ()"),
        ("T22", "SELECT Y FROM S QUALIFY ROW_NUMBER() OVER (ORDER BY Y) = 1"),
        ("T23", "SELECT MAX(A.Y) FROM S A JOIN S B ON A.Y = B.Y JOIN S C ON B.Z = C.Z"),
        ("T24", "SELECT MAX(A.Y) FROM S A LEFT JOIN S B ON A.Y = B.Y WHERE A.Z > 0"),
        ("T25", "SELECT MAX(Y) FROM S GROUP BY Y ORDER BY MAX(Y) DESC"),
        ("T29", "SELECT Y FROM S UNION SELECT Z FROM S ORDER BY 1"),
        ("T30", "SELECT MAX(A.Y) FROM S A INNER JOIN (S B JOIN S C ON B.Y = C.Y) ON A.Y = B.Y"),
        ("T31", "SELECT Y FROM S ORDER BY Y FETCH FIRST 10 PERCENT ROWS ONLY"),
    ];
    let a = "FROM \"PUBLIC\".\"S\" \"A\"";
    let b = "\"PUBLIC\".\"S\" \"B\"";
    let expected = [
        format!("(SELECT\n    MAX(\"Y\")\n{FROM_S}\nGROUP BY \"Y\")"),
        format!("(SELECT\n    MAX(\"Y\")\n{FROM_S}\nGROUP BY \"Y\"\nHAVING COUNT(*) > 1)"),
        format!("(SELECT\n    MAX(\"Y\")\n{FROM_S}\nHAVING COUNT(*) > 1)"),
        format!("(SELECT\n    \"Y\"\n{FROM_S}\nORDER BY 1)"),
        format!("(SELECT\n    \"Y\"\n{FROM_S}\nORDER BY 1 DESC NULLS LAST, \"Z\")"),
        format!("(SELECT\n    \"Y\"\n{FROM_S}\nORDER BY 1)"),
        format!("(SELECT\n    \"Y\"\n{FROM_S}\nORDER BY \"Z\"\nFETCH FIRST ROW ONLY)"),
        format!("(SELECT\n    \"Y\"\n{FROM_S}\nORDER BY 1\nFETCH FIRST ROW ONLY)"),
        format!("(SELECT\n    MAX(\"A\".\"Y\")\n{a}\nINNER JOIN {b}\n    ON 1=1\nWHERE \"A\".\"Y\" = \"B\".\"Y\")"),
        format!("(SELECT\n    MAX(\"A\".\"Y\")\n{a}\nLEFT OUTER JOIN {b}\n    ON \"A\".\"Y\" = \"B\".\"Y\")"),
        "(SELECT\n    MAX(\"A\".\"Y\")\nFROM \"PUBLIC\".\"S\" \"B\"\nLEFT OUTER JOIN \"PUBLIC\".\"S\" \"A\"\n    ON \"A\".\"Y\" = \"B\".\"Y\")"
            .to_string(),
        format!("(SELECT\n    MAX(\"A\".\"Y\")\n{a}\nINNER JOIN {b}\n    ON 1=1)"),
        format!("(SELECT\n    MAX(\"A\".\"Y\")\n{a}\nINNER JOIN {b}\n    ON 1=1\nWHERE \"A\".\"Y\" = \"B\".\"Z\")"),
        format!(
            "(SELECT\n    MAX(\"A\".\"Y\")\n{a}\nINNER JOIN {b}\n    ON 1=1\nWHERE (\"A\".\"Y\" = \"B\".\"Y\")\n    AND (\"A\".\"Z\" = \"B\".\"Z\"))"
        ),
        format!("(SELECT\n    MAX(\"A\".\"Y\")\n{a}\nINNER JOIN {b}\n    ON 1=1\nWHERE \"A\".\"Y\" = \"B\".\"Y\")"),
        format!("(SELECT\n    MAX(\"Y\")\n{FROM_S}\nGROUP BY \"Y\", \"Z\")"),
        format!("(SELECT\n    \"Y\"\n{FROM_S}\nGROUP BY 1)"),
        format!("(SELECT DISTINCT ON(\"Y\")\n    \"Z\"\n{FROM_S}\nORDER BY \"Y\")"),
        format!("(SELECT\n    \"Y\" + 1 AS \"Q\"\n{FROM_S}\nGROUP BY \"Y\" + 1\nORDER BY 1)"),
        format!("(SELECT\n    COUNT(*)\n{FROM_S})"),
        format!("(SELECT\n    \"Y\"\n{FROM_S}\nQUALIFY ROW_NUMBER() OVER (ORDER BY \"Y\") = 1)"),
        "(SELECT\n    MAX(\"A\".\"Y\")\nFROM \"PUBLIC\".\"S\" \"B\"\nINNER JOIN \"PUBLIC\".\"S\" \"A\"\n    ON 1=1\nINNER JOIN \"PUBLIC\".\"S\" \"C\"\n    ON 1=1\nWHERE (\"B\".\"Z\" = \"C\".\"Z\")\n    AND (\"A\".\"Y\" = \"B\".\"Y\"))"
            .to_string(),
        format!(
            "(SELECT\n    MAX(\"A\".\"Y\")\n{a}\nLEFT OUTER JOIN {b}\n    ON \"A\".\"Y\" = \"B\".\"Y\"\nWHERE \"A\".\"Z\" > 0)"
        ),
        format!("(SELECT\n    MAX(\"Y\")\n{FROM_S}\nGROUP BY \"Y\"\nORDER BY 1 DESC)"),
        format!("((SELECT\n    \"Y\"\n{FROM_S})\nUNION\n(SELECT\n    \"Z\"\n{FROM_S})\nORDER BY 1)"),
        "(SELECT\n    MAX(\"A\".\"Y\")\nFROM (\n    \"PUBLIC\".\"S\" \"B\"\n    INNER JOIN \"PUBLIC\".\"S\" \"C\"\n        ON \"B\".\"Y\" = \"C\".\"Y\"\n)\nINNER JOIN \"PUBLIC\".\"S\" \"A\"\n    ON 1=1\nWHERE \"A\".\"Y\" = \"B\".\"Y\")"
            .to_string(),
        format!("(SELECT\n    \"Y\"\n{FROM_S}\nORDER BY 1\nFETCH FIRST 10 PERCENT ROWS ONLY)"),
    ];
    let mut failures = Vec::new();
    for ((table, query), want) in cases.iter().zip(&expected) {
        if let Err(e) = st.execute_update(&format!("CREATE TABLE {table}(X INT DEFAULT ({query}))")) {
            failures.push(format!("{table}: {}", e.message()));
            continue;
        }
        let got = default_of(&mut st, table);
        if &got != want {
            failures.push(format!("{table}: got\n{got}\nwant\n{want}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    // the jar's refusals among the probe's shapes
    assert_eq!(
        err(&mut st, "CREATE TABLE T8(X INT DEFAULT (SELECT Y FROM S OFFSET 1 ROW FETCH NEXT 2 ROWS WITH TIES))").0,
        90122
    );
}

#[test]
fn checks_are_kept_as_the_prepared_query_plan() {
    let c = conn("stored_subquery_plan_checks");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE S(Y INT, Z INT)");
    ok(&mut st, "CREATE TABLE T26(X INT, CHECK (X > (SELECT MAX(Y) FROM S GROUP BY Z)))");
    ok(&mut st, "CREATE TABLE T27(X INT, CHECK (X IN (SELECT A.Y FROM S A JOIN S B ON A.Y = B.Y ORDER BY 1)))");
    ok(&mut st, "CREATE TABLE T28(X INT, CHECK (EXISTS (SELECT Y FROM S WHERE Y = X GROUP BY Y HAVING COUNT(*) > 0)))");
    assert_eq!(
        rows(&mut st, "SELECT CONSTRAINT_NAME, CHECK_CLAUSE FROM INFORMATION_SCHEMA.CHECK_CONSTRAINTS ORDER BY 1"),
        [
            format!("CONSTRAINT_1|\"X\" > (SELECT\n    MAX(\"Y\")\n{FROM_S}\nGROUP BY \"Z\")"),
            "CONSTRAINT_14|\"X\" IN(    SELECT DISTINCT\n        \"A\".\"Y\"\n    FROM \"PUBLIC\".\"S\" \"A\"\n    INNER JOIN \"PUBLIC\".\"S\" \"B\"\n        ON 1=1\n    WHERE \"A\".\"Y\" = \"B\".\"Y\"\n    ORDER BY 1)".to_string(),
            "CONSTRAINT_141|EXISTS(    SELECT\n        \"Y\"\n    FROM \"PUBLIC\".\"S\"\n    WHERE \"Y\" = \"X\"\n    GROUP BY \"Y\"\n    HAVING COUNT(*) > 0)".to_string(),
        ]
    );
}

#[test]
fn such_defaults_and_checks_are_evaluated() {
    let c = conn("stored_subquery_plan_eval");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE S(Y INT, Z INT)");
    ok(&mut st, "INSERT INTO S VALUES (1, 10), (2, 20), (2, 30)");
    ok(&mut st, "CREATE TABLE T1(K INT, X INT DEFAULT (SELECT MAX(Y) FROM S GROUP BY Y HAVING COUNT(*) > 1))");
    ok(&mut st, "INSERT INTO T1(K) VALUES 1");
    ok(&mut st, "CREATE TABLE T2(K INT, X INT DEFAULT (SELECT Y FROM S ORDER BY Z DESC FETCH FIRST ROW ONLY))");
    ok(&mut st, "INSERT INTO T2(K) VALUES 1");
    ok(
        &mut st,
        "CREATE TABLE T3(K INT, X INT DEFAULT (SELECT MAX(A.Z) FROM S A JOIN S B ON A.Y = B.Y AND A.Z <> B.Z))",
    );
    ok(&mut st, "INSERT INTO T3(K) VALUES 1");
    ok(&mut st, "CREATE TABLE T4(X INT CHECK X < (SELECT MAX(Y) FROM S GROUP BY Z ORDER BY 1 LIMIT 1))");
    for v in [1, 5] {
        let sql = format!("INSERT INTO T4 VALUES {v}");
        assert_eq!(
            err(&mut st, &sql),
            (23513, format!("Check constraint violation: \"CONSTRAINT_A: \"; SQL statement:\n{sql} [23513-230]"))
        );
    }
    ok(&mut st, "CREATE TABLE T5(X INT CHECK EXISTS (SELECT Y FROM S WHERE Y = X GROUP BY Y HAVING COUNT(*) > 1))");
    ok(&mut st, "INSERT INTO T5 VALUES 2");
    assert_eq!(
        err(&mut st, "INSERT INTO T5 VALUES 1"),
        (
            23513,
            "Check constraint violation: \"CONSTRAINT_A6: \"; SQL statement:\nINSERT INTO T5 VALUES 1 [23513-230]"
                .to_string()
        )
    );
    assert_eq!(rows(&mut st, "SELECT * FROM T1"), ["1|2"]);
    assert_eq!(rows(&mut st, "SELECT * FROM T2"), ["1|2"]);
    assert_eq!(rows(&mut st, "SELECT * FROM T3"), ["1|30"]);
    assert!(rows(&mut st, "SELECT * FROM T4").is_empty());
    assert_eq!(rows(&mut st, "SELECT * FROM T5"), ["2"]);
}

#[test]
fn alter_table_and_domains_keep_the_plan_too() {
    let c = conn("stored_subquery_plan_alter");
    let mut st = c.create_statement();
    ok(&mut st, "CREATE TABLE S(Y INT, Z INT)");
    ok(&mut st, "CREATE TABLE T1(K INT, X INT DEFAULT (SELECT MAX(Y) FROM S GROUP BY Y HAVING COUNT(*) > 1))");
    ok(&mut st, "ALTER TABLE T1 ADD COLUMN W INT DEFAULT (SELECT MIN(Z) FROM S GROUP BY Y ORDER BY 1 LIMIT 1)");
    ok(&mut st, "ALTER TABLE T1 ALTER COLUMN K SET DEFAULT (SELECT COUNT(*) FROM S A JOIN S B ON A.Y = B.Y)");
    ok(&mut st, "ALTER TABLE T1 ADD CONSTRAINT C1 CHECK (K < (SELECT COUNT(*) FROM S A LEFT JOIN S B ON A.Y = B.Y))");
    ok(
        &mut st,
        "CREATE DOMAIN D AS INT DEFAULT (SELECT MAX(Y) FROM S GROUP BY Y ORDER BY 1 LIMIT 1) \
         CHECK (VALUE < (SELECT MAX(Y) FROM S GROUP BY Y ORDER BY 1 LIMIT 1))",
    );
    assert_eq!(
        rows(
            &mut st,
            "SELECT COLUMN_NAME, COLUMN_DEFAULT FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = 'T1' \
             ORDER BY ORDINAL_POSITION"
        ),
        [
            "K|(SELECT\n    COUNT(*)\nFROM \"PUBLIC\".\"S\" \"A\"\nINNER JOIN \"PUBLIC\".\"S\" \"B\"\n    ON 1=1\nWHERE \"A\".\"Y\" = \"B\".\"Y\")".to_string(),
            format!("X|(SELECT\n    MAX(\"Y\")\n{FROM_S}\nGROUP BY \"Y\"\nHAVING COUNT(*) > 1)"),
            format!("W|(SELECT\n    MIN(\"Z\")\n{FROM_S}\nGROUP BY \"Y\"\nORDER BY 1\nFETCH FIRST ROW ONLY)"),
        ]
    );
    assert_eq!(
        rows(&mut st, "SELECT DOMAIN_DEFAULT FROM INFORMATION_SCHEMA.DOMAINS"),
        [format!("(SELECT\n    MAX(\"Y\")\n{FROM_S}\nGROUP BY \"Y\"\nORDER BY 1\nFETCH FIRST ROW ONLY)")]
    );
    assert_eq!(
        rows(
            &mut st,
            "SELECT CONSTRAINT_NAME, CHECK_CLAUSE FROM INFORMATION_SCHEMA.CHECK_CONSTRAINTS \
             WHERE CONSTRAINT_NAME NOT LIKE 'CONSTRAINT%' ORDER BY 1"
        ),
        [
            "C1|\"K\" < (SELECT\n    COUNT(*)\nFROM \"PUBLIC\".\"S\" \"A\"\nLEFT OUTER JOIN \"PUBLIC\".\"S\" \"B\"\n    ON \"A\".\"Y\" = \"B\".\"Y\")"
        ]
    );
}
