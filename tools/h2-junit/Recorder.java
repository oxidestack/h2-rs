/*
 * What the agent's wrappers report to (Agent.java). One result line per top-level `test*` call, appended and flushed
 * at once so a JVM killed by the harness's timeout keeps what it finished:
 *
 *   <Declaring>.<method> TAB <pass|fail|skip|guard> TAB <requests sent to the server> TAB <millis> TAB <detail>
 *
 * `guard` is a failure caused by the engine guard (H2's own engine opened in the client JVM), recorded as such even
 * when the test swallowed the exception. `<Declaring>.test` with `fail` is a failure of the class's test() body outside
 * any `test*` method. The skip list is read from the file named by -Dh2rs.skip (lines `Class.method reason`).
 *
 * When a top-level method fails, the connections it leaked are closed before the next method starts, the way H2's
 * client closes them after a GC (JdbcConnection.closeOld closes the session of a connection that became unreachable
 * unclosed), only at a fixed point instead of whenever a GC happens: every connection opened while the method ran (on
 * any thread) is held weakly with a strong hold on its session; after the failure a GC runs, and the session of each
 * connection the GC cleared is closed. A connection the class still reaches (a field another method goes on with) is
 * left open. H2's own runner stops a class at its first failure, so no later method ever runs beside a failed one's
 * leftovers; this harness goes on, and when the leaked sessions were left to GC timing they kept the method's database
 * open on the server and could close it in the middle of a later method that had deleted its files, which reopened a
 * file database empty. A passing method's unclosed connection stays the GC's, as in H2.
 */
package org.h2rs.junit;

import java.io.FileOutputStream;
import java.io.IOException;
import java.io.OutputStreamWriter;
import java.io.PrintWriter;
import java.lang.ref.WeakReference;
import java.lang.reflect.Field;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.sql.Connection;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.concurrent.atomic.AtomicLong;

public final class Recorder {

    static final int RECORD = 0, NESTED = 1, SKIP = 2, BODY = 4;

    private static final AtomicLong REQUESTS = new AtomicLong();
    private static final AtomicLong GUARD_HITS = new AtomicLong();
    private static final ThreadLocal<int[]> DEPTH = ThreadLocal.withInitial(() -> new int[1]);
    private static final ThreadLocal<long[]> STARTED = ThreadLocal.withInitial(() -> new long[3]);
    private static final ThreadLocal<String> CURRENT = new ThreadLocal<>();
    private static final Set<String> SKIPS = new HashSet<>();
    private static final List<Opened> OPENED = new ArrayList<>();
    private static final Field SESSION_FIELD = sessionField();
    private static boolean tracking;
    private static PrintWriter out;

    private Recorder() {
    }

    static synchronized void open(String results, String skipFile) throws IOException {
        out = new PrintWriter(new OutputStreamWriter(new FileOutputStream(results, true), StandardCharsets.UTF_8));
        if (skipFile != null) {
            for (String line : Files.readAllLines(Paths.get(skipFile), StandardCharsets.UTF_8)) {
                line = line.trim();
                if (line.isEmpty() || line.startsWith("#")) {
                    continue;
                }
                int sp = line.indexOf(' ');
                SKIPS.add(sp < 0 ? line : line.substring(0, sp));
            }
        }
    }

    static synchronized void line(String s) {
        if (out != null) {
            out.println(s);
            out.flush();
        } else {
            System.err.println("h2rs: " + s);
        }
    }

    private static final ThreadLocal<Object[]> BODY_START = new ThreadLocal<>();

    public static int begin(String declaring, String method) {
        if (method.equals("test")) {
            BODY_START.set(new Object[] {declaring, REQUESTS.get()});
            return BODY;
        }
        int[] depth = DEPTH.get();
        if (depth[0] > 0) {
            depth[0]++;
            return NESTED;
        }
        String key = declaring + "." + method;
        if (SKIPS.contains(key)) {
            line(key + "\tskip\t0\t0\t");
            return SKIP;
        }
        depth[0] = 1;
        CURRENT.set(key);
        synchronized (OPENED) {
            OPENED.clear();
            tracking = true;
        }
        long[] st = STARTED.get();
        st[0] = REQUESTS.get();
        st[1] = GUARD_HITS.get();
        st[2] = System.nanoTime();
        return RECORD;
    }

    /** Returns true when the caller must rethrow {@code t}. */
    public static boolean end(int token, Throwable t) {
        if (token == BODY) {
            if (t != null) {
                line(bodyName(t) + "\tfail\t0\t0\t" + detail(t));
            } else {
                // a passing test() body, with the requests it sent: a class whose test() does all the work has no
                // test* method to count
                Object[] start = BODY_START.get();
                if (start != null) {
                    String c = (String) start[0];
                    line(c.substring(c.lastIndexOf('.') + 1) + ".test\tpass\t" + (REQUESTS.get() - (Long) start[1])
                            + "\t0\t");
                }
            }
            return true;
        }
        int[] depth = DEPTH.get();
        depth[0]--;
        if (token == NESTED) {
            return true;
        }
        long[] st = STARTED.get();
        long conns = REQUESTS.get() - st[0];
        boolean guard = GUARD_HITS.get() != st[1];
        long millis = (System.nanoTime() - st[2]) / 1_000_000;
        String status = guard ? "guard" : t == null ? "pass" : "fail";
        line(CURRENT.get() + "\t" + status + "\t" + conns + "\t" + millis + "\t" + (t == null ? "" : detail(t)));
        CURRENT.remove();
        List<Opened> opened;
        synchronized (OPENED) {
            tracking = false;
            opened = new ArrayList<>(OPENED);
            OPENED.clear();
        }
        if (t != null && !opened.isEmpty()) {
            closeLeaked(opened);
        }
        return false;
    }

    /** A connection a method opened, held weakly, and its session, held strongly so it can be closed. */
    private static final class Opened {
        final WeakReference<Connection> connection;
        final AutoCloseable session;

        Opened(Connection c, AutoCloseable session) {
            this.connection = new WeakReference<>(c);
            this.session = session;
        }
    }

    private static void closeLeaked(List<Opened> opened) {
        System.gc();
        for (Opened o : opened) {
            if (o.connection.get() != null || o.session == null) {
                continue;
            }
            try {
                o.session.close();
            } catch (Throwable ignored) {
                // a session the server already dropped
            }
        }
    }

    /** Called by JdbcConnection's connecting constructor (Agent.ConnectionHook). */
    public static void opened(Connection c) {
        AutoCloseable session = null;
        try {
            session = SESSION_FIELD == null ? null : (AutoCloseable) SESSION_FIELD.get(c);
        } catch (ReflectiveOperationException e) {
            // left to the GC
        }
        synchronized (OPENED) {
            if (tracking) {
                OPENED.add(new Opened(c, session));
            }
        }
    }

    private static Field sessionField() {
        try {
            Field f = Class.forName("org.h2.jdbc.JdbcConnection").getDeclaredField("session");
            f.setAccessible(true);
            return f;
        } catch (ReflectiveOperationException e) {
            System.err.println("h2-rs harness: no JdbcConnection.session: " + e);
            return null;
        }
    }

    private static String bodyName(Throwable t) {
        for (StackTraceElement e : t.getStackTrace()) {
            if (e.getMethodName().equals("h2rs$test")) {
                String c = e.getClassName();
                return c.substring(c.lastIndexOf('.') + 1) + ".test";
            }
        }
        return "?.test";
    }

    static String detail(Throwable t) {
        String s = String.valueOf(t);
        for (StackTraceElement e : t.getStackTrace()) {
            if (e.getClassName().startsWith("org.h2.test.") && !e.getClassName().startsWith("org.h2.test.TestBase")
                    && !e.getClassName().startsWith("org.h2.test.TestDb")) {
                s += " at " + e.getClassName().substring("org.h2.test.".length()) + ":" + e.getLineNumber();
                break;
            }
        }
        s = s.replace('\t', ' ').replace('\r', ' ').replace('\n', ' ');
        return s.length() > 400 ? s.substring(0, 400) + "..." : s;
    }

    public static void request() {
        REQUESTS.incrementAndGet();
    }

    public static boolean guardOn() {
        return true;
    }

    public static RuntimeException engineGuard() {
        GUARD_HITS.incrementAndGet();
        return new IllegalStateException("h2-rs JUnit harness: H2's own engine (org.h2.engine.Engine.createSession)"
                + " opened in the client JVM; a test must reach h2-rs over jdbc:h2:tcp://");
    }
}
