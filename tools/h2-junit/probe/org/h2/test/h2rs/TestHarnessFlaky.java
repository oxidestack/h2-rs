/*
 * Not an H2 class: the self-test of the harness's retry of clock-raced methods (tests/h2_junit.rs,
 * `a_failed_timing_method_reruns_its_class`; tests/fixtures/h2-junit/timing.txt). `testRaceLost` fails in the first
 * run of the class only, as a method that lost a race against the clock does; the marker that tells the runs apart
 * sits beside the skip file (`-Dh2rs.skip`), which the Rust test keeps across the runs. `testAlwaysLost` fails in
 * every run and `testBug` is a plain failure.
 */
package org.h2.test.h2rs;

import java.io.File;
import java.io.IOException;

import org.h2.test.TestDb;

public class TestHarnessFlaky extends TestDb {

    @Override
    public void test() throws Exception {
        testRaceLost();
        testAlwaysLost();
        testBug();
    }

    private void testRaceLost() throws IOException {
        File marker = new File(System.getProperty("h2rs.skip") + ".flaky");
        if (marker.createNewFile()) {
            fail("lost the race against the clock");
        }
    }

    private void testAlwaysLost() {
        fail("always lost");
    }

    private void testBug() {
        fail("a plain failure");
    }
}
