/*
 * Runs H2 2.3.230's JUnit classes, unmodified, in TestAll's networked configurations against a TCP server that is
 * already listening (h2-rs's h2-tcp-server; docs/upstream-tests.md section 3, item 2):
 *
 *   java -javaagent:<harness.jar> -Dh2rs.results=<file> [-Dh2rs.skip=<file>] -cp ... org.h2rs.junit.Runner \
 *       <mem|file> <port> <class>...
 *
 * `mem` is TestAll's "networked memory" (`networked = memory = true`, TestAll.java:629-632), `file` its networked
 * file combination (`networked = true`, TestAll.java:574-584 with a = 4). H2's own server is not started: TestAll's
 * `server` field holds an unstarted org.h2.tools.Server configured with the given port, so that `getPort()` (TestAll
 * .java:1085-1087) answers it. Each class runs through `TestBase.runTest(config)`, which honours `isEnabled()`.
 * Results go to the agent's Recorder; this adds `#class` and `#end` lines around each class.
 */
package org.h2rs.junit;

import java.lang.reflect.Field;

import org.h2.Driver;
import org.h2.test.TestAll;
import org.h2.test.TestBase;
import org.h2.tools.Server;

public final class Runner {

    private Runner() {
    }

    public static void main(String[] args) throws Exception {
        String mode = args[0];
        String port = args[1];
        Recorder.open(System.getProperty("h2rs.results"), System.getProperty("h2rs.skip"));
        Driver.load();
        TestAll config = new TestAll();
        config.networked = true;
        config.memory = mode.equals("mem");
        Field server = TestAll.class.getDeclaredField("server");
        server.setAccessible(true);
        server.set(config, Server.createTcpServer("-tcpPort", port));
        if (config.getPort() != Integer.parseInt(port)) {
            throw new IllegalStateException("TestAll.getPort() is " + config.getPort() + ", not " + port);
        }
        Field failed = TestAll.class.getDeclaredField("atLeastOneTestFailed");
        failed.setAccessible(true);
        Field executed = TestAll.class.getDeclaredField("executedTests");
        executed.setAccessible(true);
        for (int i = 2; i < args.length; i++) {
            String name = args[i];
            Recorder.line("#class\t" + name + "\t" + mode);
            failed.set(null, false);
            String state;
            try {
                Class<?> c = Class.forName(name);
                TestBase test = (TestBase) c.getDeclaredConstructor().newInstance();
                test.runTest(config);
                Object ran = ((java.util.Map<?, ?>) executed.get(config)).get(c);
                state = Boolean.TRUE.equals(ran) ? "ran" : "disabled";
            } catch (Throwable t) {
                state = "error " + Recorder.detail(t);
            }
            Recorder.line("#end\t" + name + "\t" + state + (failed.getBoolean(null) ? " failed" : ""));
        }
        // H2's test classes leave threads behind (timers, servers they started); the run is over.
        System.exit(0);
    }
}
