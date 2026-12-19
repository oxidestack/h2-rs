/*
 * Not an H2 class: the self-test of h2-rs's JUnit harness (tests/h2_junit.rs, `harness_records_...`). Each method
 * shows one rule of docs/upstream-tests.md section 3: a pass over TCP, a failure that does not end the class, a
 * skipped method, a client-only method, a nested `test*` call recorded once, and the engine guard.
 */
package org.h2.test.h2rs;

import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;

import org.h2.test.TestDb;

public class TestHarnessProbe extends TestDb {

    @Override
    public void test() throws Exception {
        testOverTcp();
        testFailsThenContinues();
        testSkipped();
        testClientOnly();
        testNested();
        testEmbeddedEngine();
        testEmbeddedEngineCaught();
    }

    private void testOverTcp() throws SQLException {
        deleteDb("probe");
        try (Connection conn = getConnection("probe")) {
            ResultSet rs = conn.createStatement().executeQuery("SELECT 1 + 1");
            rs.next();
            assertEquals(2, rs.getInt(1));
        }
        deleteDb("probe");
    }

    private void testFailsThenContinues() {
        fail("probe failure");
    }

    private void testSkipped() {
        throw new AssertionError("a skipped method must not run");
    }

    private void testClientOnly() {
        assertEquals("ab", "a" + "b");
    }

    private void testNested() {
        testNestedHelper();
    }

    private void testNestedHelper() {
        throw new IllegalStateException("thrown by a nested test method");
    }

    private void testEmbeddedEngine() throws SQLException {
        DriverManager.getConnection("jdbc:h2:mem:probe").close();
    }

    private void testEmbeddedEngineCaught() {
        try {
            DriverManager.getConnection("jdbc:h2:mem:probe").close();
        } catch (Throwable expected) {
            // a test that expects an error must still not pass on H2's own engine
        }
    }
}
