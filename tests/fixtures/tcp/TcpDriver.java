// Interop driver for tests/tcp_server.rs: H2 2.3.230's own JDBC client (the oracle's jar) talking to a TCP server.
//
//   java -cp tools/h2-2.3.230.jar tests/fixtures/tcp/TcpDriver.java <h2|external> <port> <scenario> [server args...]
//
// `h2` starts H2's own TCP server (org.h2.tools.Server, as TestAll.beforeTest does) in this JVM on <port> with the
// server args, then runs the scenario against it: that run is the expected transcript. `external` runs the scenario
// against a server already listening on <port> (h2-rs's). The working directory is the scenario's directory; its
// absolute path is printed as <dir>. Every observable answer is printed one per line.
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.sql.*;
import java.util.*;

public class TcpDriver {
    static int port;
    static String dir;
    static String realDir;
    static PrintStream out;

    public static void main(String[] args) throws Exception {
        out = new PrintStream(new FileOutputStream(FileDescriptor.out), true, "UTF-8");
        String mode = args[0];
        port = Integer.parseInt(args[1]);
        String scenario = args[2];
        dir = new File(".").getAbsoluteFile().getParent();
        realDir = new File(".").getCanonicalPath();
        org.h2.tools.Server server = null;
        if (mode.equals("h2")) {
            List<String> a = new ArrayList<>(List.of("-tcpPort", String.valueOf(port)));
            a.addAll(Arrays.asList(args).subList(3, args.length));
            server = org.h2.tools.Server.createTcpServer(a.toArray(new String[0])).start();
        }
        try {
            switch (scenario) {
                case "mem": mem(); break;
                case "file": file(); break;
                case "lob": lob(); break;
                case "cancel": cancel(); break;
                case "exists": exists(); break;
                case "basedir": basedir(); break;
                case "locks": locks(); break;
                case "waits": waits(); break;
                case "keys": keys(); break;
                case "state": state(); break;
                case "params": params(); break;
                case "meta": meta(); break;
                case "dbsettings": dbsettings(); break;
                case "tablelocks": tablelocks(); break;
                case "tablequeue": tablequeue(); break;
                case "metalocks": metalocks(); break;
                case "shutdown": shutdown(); break;
case "sessions": sessions(); break;
                case "sessioncontrol": sessioncontrol(); break;
                case "sessiondrop": sessiondrop(); break;
                case "sessioncontrolparam": sessioncontrolparam(); break;
                case "sessioncontrolquery": sessioncontrolquery(); break;
                case "shutdownwait": shutdownwait(); break;
                case "exclusive": exclusive(); break;
                case "memreopen": memreopen(); break;
                case "rrdeps": rrdeps(); break;
                case "rcdeps": rcdeps(); break;
                case "forupdate2": forupdate2(); break;
                case "forupdate3": forupdate3(); break;
                case "mvcc4": mvcc4(); break;
                case "analyzetx": analyzetx(); break;
                case "twophase": twophase(); break;
                case "xatwophase": xatwophase(); break;
                default: throw new IllegalArgumentException(scenario);
            }
        } finally {
            if (server != null) {
                server.stop();
            }
        }
    }

    static String url(String name) {
        return "jdbc:h2:tcp://localhost:" + port + "/" + name;
    }

    static String clean(String s) {
        if (s == null) {
            return "null";
        }
        // the two servers listen on different ports; messages quoting the URL (90011) would differ by it
        s = s.replace(realDir, "<dir>").replace(dir, "<dir>").replace("localhost:" + port + "/", "localhost:<port>/");
        // a deadlock's details name the server threads after the server's URL (NetUtils.getLocalAddress(): the
        // host's address, whatever the client connected to)
        s = s.replaceAll("H2 TCP Server \\(tcp://[^)]*:" + port + "\\)", "H2 TCP Server (tcp://<host>:<port>)");
        return s.replace("\r", "\\r").replace("\n", "\\n");
    }

    static void error(String step, SQLException e) {
        out.println(step + " -> ERROR " + e.getErrorCode() + " " + e.getSQLState() + " " + clean(e.getMessage()));
    }

    static Connection connect(String step, String name, String user, String password) {
        try {
            Connection c = DriverManager.getConnection(url(name), user, password);
            out.println(step + " -> connected");
            return c;
        } catch (SQLException e) {
            error(step, e);
            return null;
        }
    }

    static void close(Connection c) throws SQLException {
        if (c != null) {
            c.close();
        }
    }

    static void printResult(ResultSet rs) throws SQLException {
        ResultSetMetaData m = rs.getMetaData();
        StringBuilder b = new StringBuilder("  columns");
        for (int i = 1; i <= m.getColumnCount(); i++) {
            b.append(" | ").append(m.getColumnLabel(i)).append(' ').append(m.getColumnName(i)).append(' ')
                    .append(m.getTableName(i)).append(' ').append(m.getSchemaName(i)).append(' ')
                    .append(m.getColumnTypeName(i)).append('(').append(m.getPrecision(i)).append(',')
                    .append(m.getScale(i)).append(") type=").append(m.getColumnType(i)).append(" null=")
                    .append(m.isNullable(i)).append(" auto=").append(m.isAutoIncrement(i));
        }
        out.println(b);
        int n = 0;
        while (rs.next()) {
            b = new StringBuilder("  row");
            for (int i = 1; i <= m.getColumnCount(); i++) {
                b.append(" | ").append(clean(rs.getString(i)));
            }
            out.println(b);
            n++;
        }
        out.println("  rows=" + n);
    }

    static void exec(Statement st, String sql) {
        try {
            if (st.execute(sql)) {
                out.println(sql + " -> result");
                try (ResultSet rs = st.getResultSet()) {
                    printResult(rs);
                }
            } else {
                out.println(sql + " -> update " + st.getUpdateCount());
            }
        } catch (SQLException e) {
            error(sql, e);
        }
    }

    /**
     * {@link #exec} for a statement on a connection that ABORT_SESSION closed. Which of two answers the client gives
     * depends on how the aborted statement ended (see {@link Waiter#joinAborted}): when that one met the closed session
     * (90067, "session closed") the client has marked the connection closed and the next statement answers 90121
     * ("Database is already closed") before it reaches the server; when it saw the cancel or the closed database
     * (57014, 90098) the next statement meets the closed session itself and answers 90067. Both servers split the
     * same way run to run (CI and local runs under load, keycloak-rs 1192), so the two codes are one answer here;
     * any other answer is still printed as it is.
     */
    static void execGone(Statement st, String sql) {
        try {
            if (st.execute(sql)) {
                out.println(sql + " -> result");
                try (ResultSet rs = st.getResultSet()) {
                    printResult(rs);
                }
            } else {
                out.println(sql + " -> update " + st.getUpdateCount());
            }
        } catch (SQLException e) {
            if (e.getErrorCode() == 90067 || e.getErrorCode() == 90121) {
                out.println(sql + " -> ERROR closed (90067 or 90121)");
            } else {
                error(sql, e);
            }
        }
    }

    static void mem() throws Exception {
        Connection c = connect("connect mem:x", "mem:x", "sa", "");
        Statement st = c.createStatement();
        exec(st, "CREATE TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR(255), D DECIMAL(10, 2), T TIMESTAMP, B BOOLEAN)");
        exec(st, "INSERT INTO TEST VALUES (1, 'Hello', 1.5, TIMESTAMP '2001-02-03 04:05:06.7', TRUE), "
                + "(2, NULL, NULL, NULL, NULL)");
        exec(st, "SELECT * FROM TEST ORDER BY ID");
        exec(st, "SELECT ID + 1 AS N, UPPER(NAME), CAST(1 AS SMALLINT), CAST(2 AS TINYINT), 3.5E0, CAST(1.25 AS REAL), "
                + "DATE '2020-01-02', TIME '10:11:12', X'0102', UUID '01234567-89ab-cdef-0123-456789abcdef', "
                + "ARRAY[1, 2], INTERVAL '1-2' YEAR TO MONTH, TIMESTAMP WITH TIME ZONE '2020-01-02 03:04:05+02:00', "
                + "JSON '{\"a\":1}' FROM TEST WHERE ID = 1");
        exec(st, "SELECT * FROM NOT_THERE");
        exec(st, "SELEC 1");
        exec(st, "INSERT INTO TEST VALUES (1, 'dup', 0, NULL, NULL)");
        PreparedStatement ps = c.prepareStatement("INSERT INTO TEST(ID, NAME, D) VALUES (?, ?, ?)");
        for (int i = 10; i < 210; i++) {
            ps.setInt(1, i);
            ps.setString(2, "n" + i);
            ps.setBigDecimal(3, new java.math.BigDecimal(i + ".25"));
            ps.executeUpdate();
        }
        out.println("prepared inserts -> " + 200);
        ps.setInt(1, 300);
        ps.setString(2, "batch1");
        ps.setNull(3, Types.DECIMAL);
        ps.addBatch();
        ps.setInt(1, 301);
        ps.setString(2, "batch2");
        ps.setNull(3, Types.DECIMAL);
        ps.addBatch();
        out.println("batch -> " + Arrays.toString(ps.executeBatch()));
        PreparedStatement q = c.prepareStatement("SELECT ID, NAME FROM TEST WHERE ID >= ? ORDER BY ID");
        q.setInt(1, 10);
        q.setFetchSize(16);
        try (ResultSet rs = q.executeQuery()) {
            int n = 0;
            long sum = 0;
            String last = null;
            while (rs.next()) {
                n++;
                sum += rs.getInt(1);
                last = rs.getString(2);
            }
            out.println("fetch -> rows=" + n + " sum=" + sum + " last=" + last);
        }
        Connection c2 = connect("connect mem:x again", "mem:x", "sa", "");
        Statement st2 = c2.createStatement();
        exec(st2, "SELECT COUNT(*) FROM TEST");
        c.setAutoCommit(false);
        exec(st, "UPDATE TEST SET NAME = 'changed' WHERE ID = 1");
        exec(st2, "SELECT NAME FROM TEST WHERE ID = 1");
        c.rollback();
        exec(st, "SELECT NAME FROM TEST WHERE ID = 1");
        exec(st, "DELETE FROM TEST WHERE ID >= 300");
        c.commit();
        c.setAutoCommit(true);
        exec(st2, "SELECT COUNT(*) FROM TEST");
        out.println("autocommit -> " + c.getAutoCommit() + " schema=" + c.getSchema() + " isolation="
                + c.getTransactionIsolation());
        connect("wrong password", "mem:x", "sa", "wrong");
        c2.close();
        c.close();
        out.println("closed");
    }

    static void file() throws Exception {
        Connection c = connect("connect ./data/x", "./data/x", "sa", "sa");
        Statement st = c.createStatement();
        exec(st, "CREATE TABLE T(ID INT PRIMARY KEY, V VARCHAR)");
        exec(st, "INSERT INTO T VALUES (1, 'one'), (2, 'two')");
        c.close();
        out.println("file exists -> " + new File("data/x.mv.db").exists());
        c = connect("reconnect ./data/x", "./data/x", "sa", "sa");
        st = c.createStatement();
        exec(st, "SELECT * FROM T ORDER BY ID");
        c.close();
        close(connect("absolute path", dir + "/data/x", "sa", "sa"));
    }

    static String digest(byte[] b) throws Exception {
        byte[] d = MessageDigest.getInstance("SHA-256").digest(b);
        StringBuilder s = new StringBuilder();
        for (int i = 0; i < 8; i++) {
            s.append(String.format("%02x", d[i] & 255));
        }
        return s.toString();
    }

    static void lob() throws Exception {
        Connection c = connect("connect mem:lob", "mem:lob", "sa", "");
        Statement st = c.createStatement();
        exec(st, "CREATE TABLE L(ID INT PRIMARY KEY, C CLOB, B BLOB)");
        StringBuilder big = new StringBuilder();
        for (int i = 0; i < 20000; i++) {
            big.append("line ").append(i).append(" \u00e9\u4e2d\n");
        }
        byte[] bytes = new byte[300000];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = (byte) (i * 31 + i / 7);
        }
        PreparedStatement ps = c.prepareStatement("INSERT INTO L VALUES (?, ?, ?)");
        ps.setInt(1, 1);
        ps.setString(2, "small");
        ps.setBytes(3, new byte[] { 1, 2, 3 });
        ps.executeUpdate();
        ps.setInt(1, 2);
        ps.setCharacterStream(2, new StringReader(big.toString()));
        ps.setBinaryStream(3, new ByteArrayInputStream(bytes));
        ps.executeUpdate();
        out.println("lob inserts -> 2");
        try (ResultSet rs = st.executeQuery("SELECT ID, C, B, LENGTH(C), OCTET_LENGTH(B) FROM L ORDER BY ID")) {
            while (rs.next()) {
                String s = rs.getString(2);
                byte[] b = rs.getBytes(3);
                out.println("  lob " + rs.getInt(1) + " clob=" + s.length() + ":" + digest(s.getBytes(StandardCharsets.UTF_8))
                        + " blob=" + b.length + ":" + digest(b) + " len=" + rs.getLong(4) + " octets=" + rs.getLong(5));
                Clob clob = rs.getClob(2);
                out.println("  clob part " + clean(clob.getSubString(Math.max(1, clob.length() - 20), 10)));
                Blob blob = rs.getBlob(3);
                try (InputStream in = blob.getBinaryStream()) {
                    out.println("  blob stream " + digest(in.readAllBytes()));
                }
            }
        }
        exec(st, "SELECT SUBSTRING(C, 1, 12), CAST(SUBSTRING(B, 1, 4) AS VARBINARY) FROM L WHERE ID = 2");
        c.close();
    }

    static void cancel() throws Exception {
        Connection c = connect("connect mem:cancel", "mem:cancel", "sa", "");
        String sql = "SELECT COUNT(*) FROM SYSTEM_RANGE(1, 100000) A, SYSTEM_RANGE(1, 100000) B WHERE A.X <> B.X";
        Statement st = c.createStatement();
        Thread t = new Thread(() -> {
            try {
                Thread.sleep(1000);
                st.cancel();
            } catch (Exception e) {
                out.println("cancel failed " + e);
            }
        });
        t.start();
        long start = System.nanoTime();
        exec(st, sql);
        t.join();
        out.println("cancelled within 30 s -> " + ((System.nanoTime() - start) < 30_000_000_000L));
        exec(st, "SELECT 1");
        Statement st2 = c.createStatement();
        st2.setQueryTimeout(1);
        exec(st2, sql);
        st2.setQueryTimeout(0);
        exec(st2, "SELECT 2");
        c.close();
    }

    static void exists() throws Exception {
        Connection c = connect("new mem:e", "mem:e", "sa", "");
        Connection c2 = connect("again mem:e", "mem:e", "sa", "");
        if (c2 != null) {
            c2.close();
        }
        if (c != null) {
            c.close();
        }
        connect("new ./data/e", "./data/e", "sa", "");
        out.println("file exists -> " + new File("data/e.mv.db").exists());
        connect("new mem:f IFEXISTS", "mem:f;IFEXISTS=TRUE", "sa", "");
    }

    static void basedir() throws Exception {
        Connection c = connect("relative ./data/b", "./data/b", "sa", "");
        if (c != null) {
            c.close();
        }
        out.println("in base -> " + new File("base/data/b.mv.db").exists() + " in dir -> "
                + new File("data/b.mv.db").exists());
        connect("plain name b2", "b2", "sa", "");
        out.println("b2 in base -> " + new File("base/b2.mv.db").exists());
        connect("absolute outside", dir + "/other/c", "sa", "");
        connect("absolute inside", dir + "/base/d", "sa", "");
        connect("parent escape", "../c", "sa", "");
        connect("memory", "mem:m", "sa", "");
    }

    /** Runs {@code sql} on another thread; {@link Waiter#join} returns the line {@link #exec} would print. */
    static final class Waiter {
        final Thread thread;
        String line;

        Waiter(Statement st, String sql) {
            thread = new Thread(() -> {
                try {
                    if (st.execute(sql)) {
                        try (ResultSet rs = st.getResultSet()) {
                            StringBuilder b = new StringBuilder(sql + " -> result");
                            while (rs.next()) {
                                b.append(" | ").append(clean(rs.getString(1)));
                            }
                            line = b.toString();
                        }
                    } else {
                        line = sql + " -> update " + st.getUpdateCount();
                    }
                } catch (SQLException e) {
                    line = sql + " -> ERROR " + e.getErrorCode() + " " + e.getSQLState() + " " + clean(e.getMessage());
                }
            });
            thread.start();
        }

        String join() throws InterruptedException {
            thread.join();
            return line;
        }

        /**
         * The answer of a statement whose session was aborted by ABORT_SESSION. H2's own transcript is not
         * deterministic there: SessionControlFunction does {@code c.cancel(); s.close()}, so the running statement
         * answers 57014 (it saw the cancel flag first), 90098 (it saw the closed database) or 90067 (it was
         * prepared after the close), depending on which of the two the statement's thread meets first (measured on H2
         * 2.3.230 alone: 4, 34 and 2 of 40 runs of one scenario). No client ordering can fix that, since both signals are
         * set by the one call. These three codes are one answer here; any other one, or a result or an update count,
         * is still printed as it is.
         */
        String joinAborted() throws InterruptedException {
            join();
            for (String code : new String[] {"57014", "90098", "90067"}) {
                if (line.contains("-> ERROR " + code + " " + code + " ")) {
                    return line.substring(0, line.indexOf("-> ERROR ")) + "-> ERROR aborted (57014, 90098 or 90067)";
                }
            }
            // a fourth H2 answer, seen once in 12 loaded local runs of sessioncontrolparam (keycloak-rs 1192): the
            // statement's table-right check ran after the abort had cleared the session's user, a NullPointerException
            // inside H2 that its server sends as a general error
            if (line.contains("-> ERROR 50000 HY000 General error: \"java.lang.NullPointerException")
                    && line.contains("SessionLocal.getUser()")) {
                return line.substring(0, line.indexOf("-> ERROR ")) + "-> ERROR aborted (57014, 90098 or 90067)";
            }
            return line;
        }

        /**
         * Returns when the statement has been sent and the thread waits for the answer (it is in the socket read),
         * then a few of H2's deadlock checks (MVTable.doLock1, every {@code Constants.DEADLOCK_CHECK} = 100 ms) later.
         * A fixed pause alone is not enough: under load the thread can start its statement so late that the next
         * session's reaches the server within a few milliseconds of it, and then H2 itself answers both with a
         * deadlock (the second check runs while the first victim's rollback is still unlocking its tables). The
         * victim is the first waiter only where the waits are told apart by more than that.
         */
        void blocked() throws InterruptedException {
            for (int i = 0; thread.isAlive(); i++) {
                for (StackTraceElement e : thread.getStackTrace()) {
                    if (e.getClassName().contains("Socket") && e.getMethodName().toLowerCase().contains("read")) {
                        Thread.sleep(350);
                        return;
                    }
                }
                if (i > 6000) {
                    throw new IllegalStateException("the statement was never sent");
                }
                Thread.sleep(5);
            }
        }
    }

    /** Lets a waiter reach its lock wait before the holder ends its transaction. */
    static void pause() throws InterruptedException {
        Thread.sleep(500);
    }

    // ---- area 4 (keycloak-rs 1195): upstream methods that return at once when networked (isEnabled / config.networked)
    // and so never reach the JUnit harness, ported with their inputs verbatim.

    /** One query run on its own thread, as TestTransaction.testForUpdate2's `Thread t`: the first column of the first row, or -1. */
    static final class QueryThread {
        final Thread thread;
        int res;
        String error;

        QueryThread(Connection c, PreparedStatement ps) {
            thread = new Thread(() -> {
                try {
                    ResultSet rs = ps.executeQuery();
                    res = rs.next() ? rs.getInt(1) : -1;
                    c.commit();
                } catch (SQLException e) {
                    error = "ERROR " + e.getErrorCode() + " " + e.getSQLState() + " " + clean(e.getMessage());
                }
            });
            thread.start();
        }
    }

    static void tables(Statement b, String... names) {
        for (String n : names) {
            exec(b, "CREATE TABLE " + n + "(ID INT PRIMARY KEY, V INT)");
            exec(b, "INSERT INTO " + n + " VALUES (1, 1)");
        }
    }

    // keycloak-rs 1195: what a REPEATABLE READ statement snapshots at its start is what Command.getDependencies() names
    // (SessionLocal.startStatementWithinTransaction); a table no statement of the transaction has named yet is read
    // as of the reading statement, so a row another session committed in between shows
    static void rrdeps() throws Exception {
        Connection a = connect("connect a", "mem:rrdeps", "sa", "");
        Connection b = connect("connect b", "mem:rrdeps", "sa", "");
        Statement sa = a.createStatement();
        Statement sb = b.createStatement();
        a.setTransactionIsolation(Connection.TRANSACTION_REPEATABLE_READ);
        a.setAutoCommit(false);
        out.println("isolation " + a.getTransactionIsolation());
        // a DML statement names nothing but what its condition and values read
        tables(sb, "T1", "U1");
        exec(sa, "UPDATE T1 SET V = 5 WHERE ID = 1");
        exec(sb, "INSERT INTO U1 VALUES (2, 2)");
        exec(sa, "SELECT COUNT(*) FROM U1");
        exec(sa, "SELECT COUNT(*) FROM T1");
        a.commit();
        // INSERT ... SELECT names the tables of its query, not the target
        tables(sb, "T2", "W2", "Z2");
        exec(sa, "INSERT INTO W2 SELECT ID + 10, V FROM T2");
        exec(sb, "INSERT INTO T2 VALUES (2, 2)");
        exec(sb, "INSERT INTO W2 VALUES (30, 3)");
        exec(sb, "INSERT INTO Z2 VALUES (2, 2)");
        exec(sa, "SELECT COUNT(*) FROM T2");
        exec(sa, "SELECT COUNT(*) FROM W2");
        exec(sa, "SELECT COUNT(*) FROM Z2");
        a.commit();
        // DELETE names the tables of the subqueries of its condition
        tables(sb, "T3", "U3", "Z3");
        exec(sa, "DELETE FROM T3 WHERE ID IN (SELECT ID FROM U3)");
        exec(sb, "INSERT INTO U3 VALUES (2, 2)");
        exec(sb, "INSERT INTO Z3 VALUES (2, 2)");
        exec(sa, "SELECT COUNT(*) FROM U3");
        exec(sa, "SELECT COUNT(*) FROM Z3");
        a.commit();
        // UPDATE names the subqueries of its SET clause
        tables(sb, "T4", "U4", "Z4");
        exec(sa, "UPDATE T4 SET V = (SELECT COUNT(*) FROM U4)");
        exec(sb, "INSERT INTO U4 VALUES (2, 2)");
        exec(sb, "INSERT INTO Z4 VALUES (2, 2)");
        exec(sa, "SELECT COUNT(*) FROM U4");
        exec(sa, "SELECT COUNT(*) FROM Z4");
        a.commit();
        // MERGE USING names its target and its source
        tables(sb, "T5", "U5", "Z5");
        exec(sa, "MERGE INTO T5 USING U5 ON T5.ID = U5.ID WHEN NOT MATCHED THEN INSERT VALUES (U5.ID + 100, U5.V)");
        exec(sb, "INSERT INTO T5 VALUES (2, 2)");
        exec(sb, "INSERT INTO U5 VALUES (2, 2)");
        exec(sb, "INSERT INTO Z5 VALUES (2, 2)");
        exec(sa, "SELECT COUNT(*) FROM T5");
        exec(sa, "SELECT COUNT(*) FROM U5");
        exec(sa, "SELECT COUNT(*) FROM Z5");
        a.commit();
        // a view names itself and the tables of its query
        tables(sb, "Q6", "Z6");
        exec(sb, "CREATE VIEW V6 AS SELECT * FROM Q6");
        exec(sa, "SELECT COUNT(*) FROM V6");
        exec(sb, "INSERT INTO Q6 VALUES (2, 2)");
        exec(sb, "INSERT INTO Z6 VALUES (2, 2)");
        exec(sa, "SELECT COUNT(*) FROM V6");
        exec(sa, "SELECT COUNT(*) FROM Q6");
        exec(sa, "SELECT COUNT(*) FROM Z6");
        a.commit();
        // a view over a view: QueryExpressionTable.addDependencies skips the tables of a view, so nothing is named
        tables(sb, "Q7");
        exec(sb, "CREATE VIEW V7 AS SELECT * FROM Q7");
        exec(sb, "CREATE VIEW W7 AS SELECT * FROM V7");
        exec(sa, "SELECT COUNT(*) FROM W7");
        exec(sb, "INSERT INTO Q7 VALUES (2, 2)");
        exec(sa, "SELECT COUNT(*) FROM W7");
        exec(sa, "SELECT COUNT(*) FROM Q7");
        a.commit();
        // a derived table names the tables of its query; a join with a view too
        tables(sb, "Q8", "R8", "Z8");
        exec(sb, "CREATE VIEW V8 AS SELECT * FROM Q8");
        exec(sa, "SELECT COUNT(*) FROM V8 JOIN R8 ON V8.ID = R8.ID");
        exec(sb, "INSERT INTO Q8 VALUES (2, 2)");
        exec(sb, "INSERT INTO R8 VALUES (2, 2)");
        exec(sb, "INSERT INTO Z8 VALUES (2, 2)");
        exec(sa, "SELECT COUNT(*) FROM Q8");
        exec(sa, "SELECT COUNT(*) FROM R8");
        exec(sa, "SELECT COUNT(*) FROM Z8");
        a.commit();
        // a CALL and a statement with no table name nothing
        tables(sb, "T9");
        exec(sa, "SELECT 1");
        exec(sb, "INSERT INTO T9 VALUES (2, 2)");
        exec(sa, "SELECT COUNT(*) FROM T9");
        a.commit();
        exec(sa, "SELECT COUNT(*) FROM T9");
        a.commit();
    }

    // a statement of a READ COMMITTED transaction that waits for a row lock reads the tables its dependencies name as
    // of its own start (startStatementWithinTransaction hands those maps to markStatementStart at every level)
    static void rcdeps() throws Exception {
        for (int level : new int[] {Connection.TRANSACTION_READ_COMMITTED, Connection.TRANSACTION_REPEATABLE_READ,
                Connection.TRANSACTION_SERIALIZABLE}) {
            String n = "L" + level;
            Connection a = connect("connect a " + level, "mem:rcdeps" + level, "sa", "");
            Connection b = connect("connect b " + level, "mem:rcdeps" + level, "sa", "");
            Statement sa = a.createStatement();
            Statement sb = b.createStatement();
            exec(sb, "CREATE TABLE T(ID INT PRIMARY KEY, V INT)");
            exec(sb, "CREATE TABLE U(ID INT PRIMARY KEY, V INT)");
            exec(sb, "INSERT INTO T VALUES (1, 10), (2, 20)");
            exec(sb, "INSERT INTO U VALUES (1, 1)");
            a.setTransactionIsolation(level);
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            exec(sa, "SET LOCK_TIMEOUT 5000");
            exec(sb, "UPDATE T SET V = 21 WHERE ID = 2");
            Waiter w = new Waiter(sa, "UPDATE T SET V = (SELECT COUNT(*) FROM U)");
            pause();
            exec(sb, "INSERT INTO U VALUES (2, 2)");
            b.commit();
            out.println(w.join());
            exec(sa, "SELECT ID, V FROM T ORDER BY ID");
            a.commit();
            a.close();
            b.close();
        }
    }

    // TestTransaction.testForUpdate2 (`:177`): a reader or FOR UPDATE meets a row another session changed and waits for its commit
    static void forupdate2() throws Exception {
        Connection conn1 = connect("connect 1", "mem:transaction", "sa", "");
        Connection conn2 = connect("connect 2", "mem:transaction", "sa", "");
        Statement stat1 = conn1.createStatement();
        exec(stat1, "CREATE TABLE TEST (ID INT PRIMARY KEY, V INT)");
        conn1.setAutoCommit(false);
        exec(conn2.createStatement(), "SET LOCK_TIMEOUT 2000");
        for (boolean forUpdate : new boolean[] {false, true}) {
            for (boolean window : new boolean[] {false, true}) {
                boolean[][] modes = {{false, false}, {false, true}, {true, false}};
                for (boolean[] m : modes) {
                    boolean deleted = m[0], excluded = m[1];
                    exec(stat1, "MERGE INTO TEST KEY(ID) VALUES (1, 1)");
                    conn1.commit();
                    exec(stat1, deleted ? "DELETE FROM TEST WHERE ID = 1" : "UPDATE TEST SET V = 2 WHERE ID = 1");
                    StringBuilder builder = new StringBuilder("SELECT V");
                    if (window) {
                        builder.append(", RANK() OVER (ORDER BY ID)");
                    }
                    builder.append(" FROM TEST WHERE ID = 1");
                    if (excluded) {
                        builder.append(" AND V = 1");
                    }
                    if (forUpdate) {
                        builder.append(" FOR UPDATE");
                    }
                    String query = builder.toString();
                    PreparedStatement prep2 = conn2.prepareStatement(query);
                    QueryThread t = new QueryThread(conn2, prep2);
                    Thread.sleep(500);
                    conn1.commit();
                    t.thread.join();
                    out.println(query + " (deleted=" + deleted + ") -> " + (t.error != null ? t.error : "res=" + t.res));
                }
            }
        }
        conn1.close();
        conn2.close();
    }

    // TestTransaction.testForUpdate3 (`:250`): FOR UPDATE over a unique index while another session reorders its keys
    static void forupdate3() throws Exception {
        Connection conn1 = connect("connect 1", "mem:transaction3", "sa", "");
        Connection conn2 = connect("connect 2", "mem:transaction3", "sa", "");
        Statement stat1 = conn1.createStatement();
        exec(stat1, "CREATE TABLE TEST (ID INT PRIMARY KEY, V INT UNIQUE)");
        conn1.setAutoCommit(false);
        exec(conn2.createStatement(), "SET LOCK_TIMEOUT 2000");
        exec(stat1, "MERGE INTO TEST KEY(ID) VALUES (1, 1), (2, 2), (3, 3), (4, 4)");
        conn1.commit();
        exec(stat1, "UPDATE TEST SET V = 10 - V");
        PreparedStatement prep2 = conn2.prepareStatement("SELECT V FROM TEST ORDER BY V FOR UPDATE");
        StringBuilder seen = new StringBuilder();
        String[] error = new String[1];
        Thread t = new Thread(() -> {
            try {
                ResultSet resultSet = prep2.executeQuery();
                int previous = -1;
                while (resultSet.next()) {
                    int value = resultSet.getInt(1);
                    seen.append(previous < value ? "" : "UNORDERED ").append(value).append(' ');
                    previous = value;
                }
                conn2.commit();
            } catch (SQLException e) {
                error[0] = "ERROR " + e.getErrorCode() + " " + e.getSQLState() + " " + clean(e.getMessage());
            }
        });
        t.start();
        Thread.sleep(500);
        conn1.commit();
        t.join();
        out.println("for update -> " + seen + (error[0] == null ? "" : error[0]));
        exec(conn1.createStatement(), "SELECT V FROM TEST ORDER BY V");
        conn1.close();
        conn2.close();
    }

    // TestMvcc4.testSelectForUpdateAndUpdateConcurrency (`:49`)
    static void mvcc4() throws Exception {
        Connection setup = connect("connect setup", "mem:mvcc4", "sa", "");
        setup.setAutoCommit(false);
        Statement s = setup.createStatement();
        exec(s, "CREATE TABLE test (entity_id VARCHAR(100) NOT NULL PRIMARY KEY, lastUpdated TIMESTAMP NOT NULL)");
        PreparedStatement ps = setup.prepareStatement("INSERT INTO test (entity_id, lastUpdated) VALUES (?, ?)");
        for (int i = 0; i < 2; i++) {
            ps.setString(1, "" + i);
            ps.setTimestamp(2, new Timestamp(System.currentTimeMillis()));
            out.println("insert " + i + " -> " + ps.executeUpdate());
        }
        setup.commit();
        Connection c1 = connect("connect c1", "mem:mvcc4;LOCK_TIMEOUT=10000", "sa", "");
        c1.setAutoCommit(false);
        java.util.concurrent.CountDownLatch executedUpdate = new java.util.concurrent.CountDownLatch(1);
        String[] other = new String[1];
        Thread th = new Thread(() -> {
            try {
                Connection c2 = DriverManager.getConnection(url("mem:mvcc4"), "sa", "");
                c2.setAutoCommit(false);
                PreparedStatement p = c2.prepareStatement("SELECT * FROM test WHERE entity_id = ? FOR UPDATE");
                p.setString(1, "1");
                p.executeQuery().next();
                executedUpdate.countDown();
                PreparedStatement stmt = c2.prepareStatement(
                        "SELECT * FROM INFORMATION_SCHEMA.SESSIONS WHERE BLOCKER_ID = SESSION_ID()");
                ResultSet resultSet;
                do {
                    resultSet = stmt.executeQuery();
                } while (!resultSet.next());
                c2.commit();
                c2.close();
                other[0] = "blocked then committed";
            } catch (SQLException e) {
                other[0] = "ERROR " + e.getErrorCode() + " " + clean(e.getMessage());
            }
        });
        th.start();
        executedUpdate.await();
        ps = c1.prepareStatement("UPDATE test SET lastUpdated = ?");
        ps.setTimestamp(1, new Timestamp(System.currentTimeMillis()));
        out.println("update -> " + ps.executeUpdate());
        c1.commit();
        c1.close();
        th.join();
        out.println("other session: " + other[0]);
        Connection verify = connect("connect verify", "mem:mvcc4", "sa", "");
        verify.setAutoCommit(false);
        ResultSet rs = verify.prepareStatement("SELECT COUNT(*) FROM test").executeQuery();
        out.println("count " + rs.next() + " " + rs.getInt(1));
        verify.commit();
        verify.close();
        setup.close();
    }

    /**
     * {@code DriverManager.getConnection}, waiting while the client host has no ephemeral port to give. TestAnalyzeTableTx
     * opens 10 000 connections to each server, and the ports of the first run's closed sockets stay in TIME_WAIT
     * (30 s on macOS, whose range has 16 384 ports) while the second run opens its own: {@code BindException: Can't
     * assign requested address} (keycloak-rs 1192, local loops). The ports come free; nothing is answered meanwhile.
     */
    static Connection connectWhenPortsFree(String url) throws Exception {
        for (int i = 0; ; i++) {
            try {
                return DriverManager.getConnection(url, "sa", "");
            } catch (SQLException e) {
                if (i >= 240 || !String.valueOf(e.getMessage()).contains("Can't assign requested address")) {
                    throw e;
                }
                Thread.sleep(500);
            }
        }
    }

    // TestAnalyzeTableTx.test (`:30`): C = 10_000 connections each with an uncommitted insert, one reader sees none of them
    static void analyzetx() throws Exception {
        final int C = 10_000;
        Connection[] connections = new Connection[C];
        try (Connection shared = connect("connect shared", "mem:analyzetx", "sa", "")) {
            Statement statement = shared.createStatement();
            exec(statement, "DROP TABLE IF EXISTS TEST");
            exec(statement, "CREATE TABLE TEST(ID INT PRIMARY KEY)");
            for (int i = 0; i < C; i++) {
                Connection c = connectWhenPortsFree(url("mem:analyzetx"));
                c.createStatement().executeUpdate("INSERT INTO TEST VALUES (" + i + ')');
                connections[i] = c;
            }
            out.println("connections " + C);
            try (ResultSet rs = statement.executeQuery("SELECT * FROM TEST")) {
                int n = 0;
                long sum = 0;
                while (rs.next()) {
                    if (rs.getInt(1) != n) {
                        out.println("row " + n + " is " + rs.getInt(1));
                    }
                    n++;
                    sum += rs.getInt(1);
                }
                out.println("rows " + n + " sum " + sum);
            }
        } finally {
            for (Connection connection : connections) {
                if (connection != null) {
                    try { connection.close(); } catch (Throwable ignore) { }
                }
            }
        }
    }

    static String inDoubt(Statement stat) throws SQLException {
        StringBuilder b = new StringBuilder();
        ResultSet rs = stat.executeQuery("SELECT TRANSACTION_NAME, TRANSACTION_STATE FROM INFORMATION_SCHEMA.IN_DOUBT");
        while (rs.next()) {
            b.append(rs.getString(1)).append('=').append(rs.getString(2)).append(' ');
        }
        return "[" + b + "]";
    }

    static String idsOf(Statement stat, String sql) throws SQLException {
        StringBuilder b = new StringBuilder();
        ResultSet rs = stat.executeQuery(sql);
        while (rs.next()) {
            b.append(rs.getInt(1));
            if (rs.getMetaData().getColumnCount() > 1) {
                b.append(':').append(rs.getString(2));
            }
            b.append(' ');
        }
        return "[" + b + "]";
    }

    // TestTwoPhaseCommit (`:31`, disabled in memory and networked). crash(conn) is SessionLocal.setPowerOffCount, which
    // a remote connection cannot call: SHUTDOWN IMMEDIATELY, as testInDoubtAfterShutdown does, ends the database the same way
    static void twophase() throws Exception {
        // deleteDb(...) is a file delete on the client's disk; each round has a database of its own instead
        String db = "./data/twoPhaseCommit";
        for (boolean rolledBack : new boolean[] {true, false}) {
            db = "./data/twoPhaseCommit" + rolledBack;
            // prepare()
            Connection conn = connect("prepare", db, "sa", "");
            Statement stat = conn.createStatement();
            exec(stat, "SET WRITE_DELAY 0");
            conn.setAutoCommit(false);
            exec(stat, "CREATE TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR)");
            exec(stat, "INSERT INTO TEST VALUES(1, 'Hello')");
            conn.commit();
            exec(stat, "INSERT INTO TEST VALUES(2, 'World')");
            exec(stat, "PREPARE COMMIT XID_TEST_TRANSACTION_WITH_LONG_NAME");
            exec(stat, "SHUTDOWN IMMEDIATELY");
            try { conn.close(); } catch (SQLException e) { error("close", e); }
            // openWith(rollback)
            conn = connect("open", db, "sa", "");
            stat = conn.createStatement();
            ArrayList<String> list = new ArrayList<>();
            ResultSet rs = stat.executeQuery("SELECT * FROM INFORMATION_SCHEMA.IN_DOUBT");
            while (rs.next()) {
                list.add(rs.getString("TRANSACTION_NAME"));
            }
            out.println("in doubt " + list);
            for (String s : list) {
                exec(stat, (rolledBack ? "ROLLBACK TRANSACTION " : "COMMIT TRANSACTION ") + s);
            }
            conn.close();
            // test(rolledBack)
            conn = connect("check", db, "sa", "");
            stat = conn.createStatement();
            exec(stat, "SET WRITE_DELAY 0");
            out.println("rows after " + (rolledBack ? "rollback " : "commit ") + idsOf(stat, "SELECT * FROM TEST ORDER BY ID"));
            exec(stat, "SHUTDOWN");
            try { conn.close(); } catch (SQLException e) { }
        }
        // testInDoubtAfterShutdown
        db = "./data/twoPhaseCommitAfterShutdown";
        Connection conn = connect("c1", db, "sa", "");
        Statement stat = conn.createStatement();
        exec(stat, "CREATE TABLE TEST (ID INT PRIMARY KEY)");
        conn.setAutoCommit(false);
        exec(stat, "INSERT INTO TEST VALUES (1)");
        exec(stat, "PREPARE COMMIT \"#1\"");
        try { conn.commit(); out.println("commit -> ok"); } catch (SQLException e) { error("commit", e); }
        exec(stat, "SHUTDOWN IMMEDIATELY");
        conn = connect("c2", db, "sa", "");
        stat = conn.createStatement();
        out.println("in doubt " + inDoubt(stat));
        out.println("rows " + idsOf(stat, "SELECT ID FROM TEST"));
        conn.setAutoCommit(false);
        exec(stat, "INSERT INTO TEST VALUES (2)");
        exec(stat, "PREPARE COMMIT \"#2\"");
        try { conn.rollback(); out.println("rollback -> ok"); } catch (SQLException e) { error("rollback", e); }
        exec(stat, "SHUTDOWN IMMEDIATELY");
        conn = connect("c3", db, "sa", "");
        stat = conn.createStatement();
        out.println("in doubt " + inDoubt(stat));
        out.println("rows " + idsOf(stat, "SELECT ID FROM TEST"));
        conn.setAutoCommit(false);
        exec(stat, "INSERT INTO TEST VALUES (3)");
        exec(stat, "PREPARE COMMIT \"#3\"");
        exec(stat, "SHUTDOWN IMMEDIATELY");
        conn = connect("c4", db, "sa", "");
        stat = conn.createStatement();
        out.println("in doubt " + inDoubt(stat));
        out.println("rows " + idsOf(stat, "SELECT ID FROM TEST"));
        conn.close();
    }

    static final class Xid implements javax.transaction.xa.Xid {
        final byte[] gtrid, bqual;

        Xid(int n) {
            gtrid = new byte[] {1, 2, (byte) n};
            bqual = new byte[] {3, 4};
        }

        public int getFormatId() { return 4711; }
        public byte[] getGlobalTransactionId() { return gtrid; }
        public byte[] getBranchQualifier() { return bqual; }

        public boolean equals(Object o) {
            return o instanceof javax.transaction.xa.Xid x && x.getFormatId() == 4711
                    && Arrays.equals(gtrid, x.getGlobalTransactionId()) && Arrays.equals(bqual, x.getBranchQualifier());
        }

        public int hashCode() { return Arrays.hashCode(gtrid); }
    }

    // TestXASimple.testTwoPhase (`:39`, returns in memory and networked), the four runs of its two calls
    static void xatwophase() throws Exception {
        String[] names = {"xaSimple2a", "xaSimple2b"};
        boolean[] commits = {true, false};
        for (int k = 0; k < 2; k++) {
            String db = "./data/" + names[k];
            boolean commit = commits[k];
            org.h2.jdbcx.JdbcDataSource ds = new org.h2.jdbcx.JdbcDataSource();
            ds.setPassword("");
            ds.setUser("sa");
            ds.setURL(url(db));
            javax.sql.XAConnection xa = ds.getXAConnection();
            Connection conn = xa.getConnection();
            Statement stat = conn.createStatement();
            exec(stat, "create table test(id int primary key, name varchar(255))");
            Xid xid = new Xid(k);
            xa.getXAResource().start(xid, javax.transaction.xa.XAResource.TMNOFLAGS);
            conn.setAutoCommit(false);
            exec(stat, "insert into test values(1, 'Hello')");
            xa.getXAResource().end(xid, javax.transaction.xa.XAResource.TMSUCCESS);
            out.println("prepare -> " + xa.getXAResource().prepare(xid));
            Connection sd = ds.getConnection();
            exec(sd.createStatement(), "shutdown immediately");
            try { sd.close(); } catch (SQLException e) { }
            xa = ds.getXAConnection();
            javax.transaction.xa.Xid[] list = xa.getXAResource().recover(javax.transaction.xa.XAResource.TMSTARTRSCAN);
            out.println("recover -> " + list.length + " equal=" + (list.length == 1 && xid.equals(list[0])));
            if (commit) {
                xa.getXAResource().commit(list[0], false);
            } else {
                xa.getXAResource().rollback(list[0]);
            }
            conn = xa.getConnection();
            conn.createStatement().executeQuery("select * from test");
            sd = ds.getConnection();
            exec(sd.createStatement(), "shutdown immediately");
            try { sd.close(); } catch (SQLException e) { }
            xa = ds.getXAConnection();
            list = xa.getXAResource().recover(javax.transaction.xa.XAResource.TMSTARTRSCAN);
            out.println("recover after -> " + list.length);
            conn = xa.getConnection();
            ResultSet rs = conn.createStatement().executeQuery("select * from test");
            out.println((commit ? "commit" : "rollback") + " rows -> " + rs.next());
            xa.close();
        }
    }

    // Two sessions on one database: a statement waiting for another session's row lock, released by that session.
    static void locks() throws Exception {
        Connection c1 = connect("connect mem:locks 1", "mem:locks", "sa", "");
        Connection c2 = connect("connect mem:locks 2", "mem:locks", "sa", "");
        Statement s1 = c1.createStatement();
        Statement s2 = c2.createStatement();
        exec(s1, "CREATE TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR)");
        exec(s1, "CREATE TABLE U(ID INT PRIMARY KEY, K INT UNIQUE)");
        exec(s1, "INSERT INTO TEST VALUES (1, 'a'), (2, 'b'), (3, 'c')");
        c1.setAutoCommit(false);
        c2.setAutoCommit(false);
        exec(s2, "SET LOCK_TIMEOUT 300");
        // the holder keeps its locks; the waiter runs out of time
        exec(s1, "UPDATE TEST SET NAME = 'x' WHERE ID = 1");
        exec(s2, "UPDATE TEST SET NAME = 'y' WHERE ID = 1");
        exec(s2, "DELETE FROM TEST WHERE ID = 1");
        exec(s2, "SELECT NAME FROM TEST WHERE ID = 1 FOR UPDATE");
        exec(s2, "SELECT NAME FROM TEST WHERE ID = 1");
        exec(s1, "INSERT INTO TEST VALUES (4, 'd')");
        exec(s2, "INSERT INTO TEST VALUES (4, 'e')");
        exec(s1, "INSERT INTO U VALUES (1, 10)");
        exec(s2, "INSERT INTO U VALUES (2, 10)");
        exec(s2, "UPDATE TEST SET NAME = 'z' WHERE ID = 2");
        exec(s2, "SELECT ID, NAME FROM TEST ORDER BY ID");
        c2.rollback();
        // the holder commits while the waiter waits
        exec(s2, "SET LOCK_TIMEOUT 20000");
        Waiter w = new Waiter(s2, "UPDATE TEST SET NAME = 'y' WHERE ID = 1");
        pause();
        c1.commit();
        out.println(w.join());
        exec(s2, "SELECT NAME FROM TEST WHERE ID = 1");
        c2.commit();
        // the holder rolls back while the waiter waits
        exec(s1, "INSERT INTO TEST VALUES (5, 'e')");
        w = new Waiter(s2, "INSERT INTO TEST VALUES (5, 'f')");
        pause();
        c1.rollback();
        out.println(w.join());
        c2.commit();
        // the holder commits a key the waiter wants to insert
        exec(s1, "INSERT INTO TEST VALUES (6, 'g')");
        w = new Waiter(s2, "INSERT INTO TEST VALUES (6, 'h')");
        pause();
        c1.commit();
        out.println(w.join());
        c2.rollback();
        // a unique index entry of an open transaction
        exec(s1, "INSERT INTO U VALUES (3, 30)");
        w = new Waiter(s2, "INSERT INTO U VALUES (4, 30)");
        pause();
        c1.rollback();
        out.println(w.join());
        c2.commit();
        // FOR UPDATE waits too
        exec(s1, "UPDATE TEST SET NAME = 'p' WHERE ID = 2");
        w = new Waiter(s2, "SELECT NAME FROM TEST WHERE ID = 2 FOR UPDATE");
        pause();
        c1.commit();
        out.println(w.join());
        c2.commit();
        // a waiter whose holder waits for it: a deadlock
        exec(s1, "UPDATE TEST SET NAME = 'q' WHERE ID = 2");
        exec(s2, "UPDATE TEST SET NAME = 'r' WHERE ID = 3");
        w = new Waiter(s1, "UPDATE TEST SET NAME = 'q' WHERE ID = 3");
        pause();
        exec(s2, "UPDATE TEST SET NAME = 'r' WHERE ID = 2");
        c2.rollback();
        out.println(w.join());
        c1.commit();
        c1.setAutoCommit(true);
        exec(s1, "SELECT ID, NAME FROM TEST ORDER BY ID");
        exec(s1, "SELECT ID, K FROM U ORDER BY ID");
        c2.close();
        c1.close();
        out.println("closed");
    }

    /** Runs {@code p.executeBatch()} on another thread; {@link #join} returns what it answered. */
    static final class BatchWaiter {
        final Thread thread;
        String line;

        BatchWaiter(PreparedStatement p, String name) {
            thread = new Thread(() -> {
                try {
                    line = name + " -> counts " + Arrays.toString(p.executeBatch());
                } catch (BatchUpdateException e) {
                    StringBuilder b = new StringBuilder(name + " -> counts " + Arrays.toString(e.getLargeUpdateCounts()));
                    for (SQLException x = e.getNextException(); x != null; x = x.getNextException()) {
                        b.append(" | ").append(x.getErrorCode()).append(' ').append(x.getSQLState()).append(' ')
                                .append(clean(x.getMessage()));
                    }
                    line = b.toString();
                } catch (SQLException e) {
                    line = name + " -> ERROR " + e.getErrorCode() + " " + e.getSQLState() + " " + clean(e.getMessage());
                }
            });
            thread.start();
        }

        String join() throws InterruptedException {
            thread.join();
            return line;
        }
    }

    static void batch(PreparedStatement p, String... names) throws SQLException {
        int id = 1;
        for (String n : names) {
            p.setString(1, n);
            p.setInt(2, id++);
            p.addBatch();
        }
    }

    // The waits a parked statement does beyond a single statement's row lock: batch items, cancel and query timeout
    // during a wait, DDL waiting for the table locks of open transactions.
    static void waits() throws Exception {
        Connection c1 = connect("connect mem:waits 1", "mem:waits", "sa", "");
        Connection c2 = connect("connect mem:waits 2", "mem:waits", "sa", "");
        Statement s1 = c1.createStatement();
        Statement s2 = c2.createStatement();
        exec(s1, "CREATE TABLE TEST(ID INT PRIMARY KEY, NAME VARCHAR)");
        exec(s1, "INSERT INTO TEST VALUES (1, 'a'), (2, 'b'), (3, 'c')");
        c1.setAutoCommit(false);
        c2.setAutoCommit(false);
        exec(s2, "SET LOCK_TIMEOUT 20000");
        PreparedStatement p = c2.prepareStatement("UPDATE TEST SET NAME = ? WHERE ID = ?");
        // a batch item waits for a row lock; the holder commits
        exec(s1, "UPDATE TEST SET NAME = 'x' WHERE ID = 2");
        batch(p, "d", "e", "f");
        BatchWaiter b = new BatchWaiter(p, "batch released by commit");
        pause();
        c1.commit();
        out.println(b.join());
        exec(s2, "SELECT NAME FROM TEST ORDER BY ID");
        c2.commit();
        // a batch item runs out of time; the items after it still run
        exec(s2, "SET LOCK_TIMEOUT 300");
        exec(s1, "UPDATE TEST SET NAME = 'y' WHERE ID = 2");
        batch(p, "g", "h", "i");
        out.println(new BatchWaiter(p, "batch item timed out").join());
        exec(s2, "SELECT NAME FROM TEST ORDER BY ID");
        c2.rollback();
        c1.commit();
        // a cancel during a lock wait; the holder never lets go
        exec(s2, "SET LOCK_TIMEOUT 2000");
        exec(s1, "UPDATE TEST SET NAME = 'z' WHERE ID = 1");
        Waiter w = new Waiter(s2, "UPDATE TEST SET NAME = 'w' WHERE ID = 1");
        pause();
        s2.cancel();
        out.println(w.join());
        exec(s2, "SELECT NAME FROM TEST WHERE ID = 1");
        c2.rollback();
        // a cancel during a lock wait; the holder commits afterwards
        exec(s2, "SET LOCK_TIMEOUT 20000");
        exec(s1, "UPDATE TEST SET NAME = 'z2' WHERE ID = 3");
        w = new Waiter(s2, "UPDATE TEST SET NAME = 'w2' WHERE ID = 3");
        pause();
        s2.cancel();
        pause();
        c1.commit();
        out.println(w.join());
        exec(s2, "SELECT NAME FROM TEST ORDER BY ID");
        c2.rollback();
        // a query timeout shorter than the lock wait
        Statement t2 = c2.createStatement();
        t2.setQueryTimeout(1);
        exec(s1, "UPDATE TEST SET NAME = 'v' WHERE ID = 1");
        w = new Waiter(t2, "UPDATE TEST SET NAME = 'u' WHERE ID = 1");
        Thread.sleep(1500);
        c1.commit();
        out.println(w.join());
        exec(t2, "SELECT NAME FROM TEST WHERE ID = 1");
        c2.rollback();
        t2.setQueryTimeout(0);
        // DDL waits for the table lock of an open transaction; the holder commits
        exec(s1, "INSERT INTO TEST VALUES (4, 'd')");
        w = new Waiter(s2, "ALTER TABLE TEST ADD COLUMN X INT");
        pause();
        c1.commit();
        out.println(w.join());
        exec(s2, "SELECT * FROM TEST ORDER BY ID");
        // DDL runs out of time against an open transaction
        exec(s2, "SET LOCK_TIMEOUT 300");
        exec(s1, "UPDATE TEST SET NAME = 't' WHERE ID = 4");
        exec(s2, "DROP TABLE TEST");
        exec(s2, "CREATE INDEX IDX ON TEST(NAME)");
        exec(s2, "SELECT NAME FROM TEST WHERE ID = 4");
        // a reader does not wait for the table lock
        c1.rollback();
        exec(s2, "SET LOCK_TIMEOUT 20000");
        exec(s1, "INSERT INTO TEST VALUES (5, 'e', 5)");
        w = new Waiter(s2, "TRUNCATE TABLE TEST");
        pause();
        c1.rollback();
        out.println(w.join());
        c1.setAutoCommit(true);
        exec(s1, "SELECT COUNT(*) FROM TEST");
        c2.close();
        c1.close();
        out.println("closed");
    }
    // INFORMATION_SCHEMA.SESSIONS lists every session of the database, with what each one is executing and, for a
    // session waiting for a row lock, the session that blocks it.
    static void sessions() throws Exception {
        Connection c1 = connect("connect mem:sessions 1", "mem:sessions", "sa", "");
        Connection c2 = connect("connect mem:sessions 2", "mem:sessions", "sa", "");
        Connection c3 = connect("connect mem:sessions 3", "mem:sessions", "sa", "");
        Statement s1 = c1.createStatement();
        Statement s2 = c2.createStatement();
        Statement s3 = c3.createStatement();
        exec(s1, "CREATE USER BOB PASSWORD 'b'");
        Connection c4 = DriverManager.getConnection(url("mem:sessions"), "BOB", "b");
        out.println("connect BOB -> connected");
        String q = "SELECT SESSION_ID, USER_NAME, ISOLATION_LEVEL, EXECUTING_STATEMENT, EXECUTING_STATEMENT_START IS NOT NULL, CONTAINS_UNCOMMITTED, "
                + "SESSION_STATE, BLOCKER_ID, SESSION_START IS NOT NULL, SLEEP_SINCE IS NOT NULL, CLIENT_ADDR LIKE '127.0.0.1:%', "
                + "SERVER LIKE 'tcp://127.0.0.1:%', CLIENT_INFO FROM INFORMATION_SCHEMA.SESSIONS ORDER BY SESSION_ID";
        exec(s3, q);
        exec(s1, "CREATE TABLE T(ID INT PRIMARY KEY, V INT)");
        exec(s1, "INSERT INTO T VALUES (1, 1), (2, 2)");
        c1.setAutoCommit(false);
        c2.setAutoCommit(false);
        exec(s1, "UPDATE T SET V = 10 WHERE ID = 1");
        exec(s2, "SET LOCK_TIMEOUT 20000");
        exec(s3, q);
        Waiter w2 = new Waiter(s2, "UPDATE T SET V = 20 WHERE ID = 1");
        w2.blocked();
        exec(s3, q);
        exec(s3, "SELECT SESSION_ID, SESSION_STATE, BLOCKER_ID FROM INFORMATION_SCHEMA.SESSIONS WHERE SESSION_STATE = 'BLOCKED'");
        // another user sees the same sessions
        Statement s4 = c4.createStatement();
        exec(s4, "SELECT SESSION_ID, USER_NAME, SESSION_STATE, BLOCKER_ID FROM INFORMATION_SCHEMA.SESSIONS ORDER BY SESSION_ID");
        c1.commit();
        out.println(w2.join());
        exec(s3, q);
        c2.commit();
        c4.close();
        exec(s3, q);
        c3.close();
        c2.close();
        c1.close();
        out.println("closed");
    }
    static int sessionId(Statement st) throws SQLException {
        try (ResultSet rs = st.executeQuery("SELECT SESSION_ID()")) {
            rs.next();
            return rs.getInt(1);
        }
    }

    /** Calls CANCEL_SESSION / ABORT_SESSION from {@code watcher} until it answers TRUE (the target runs a command). */
    static void callUntilTrue(Statement watcher, String sql) throws Exception {
        for (int i = 0; i < 100; i++) {
            Thread.sleep(100);
            try (ResultSet rs = watcher.executeQuery(sql)) {
                rs.next();
                if (rs.getBoolean(1)) {
                    out.println(sql + " -> true after a running command was seen");
                    return;
                }
            }
        }
        out.println(sql + " -> never true");
    }

    // CANCEL_SESSION and ABORT_SESSION (SessionControlFunction) from another session, against an idle session, one
    // that runs a long statement, an unknown id; a non-admin user.
    static void sessioncontrol() throws Exception {
        Connection c1 = connect("connect mem:sessioncontrol 1", "mem:sessioncontrol", "sa", "");
        Connection c2 = connect("connect mem:sessioncontrol 2", "mem:sessioncontrol", "sa", "");
        Connection c3 = connect("connect mem:sessioncontrol 3", "mem:sessioncontrol", "sa", "");
        Statement s1 = c1.createStatement();
        Statement s2 = c2.createStatement();
        Statement s3 = c3.createStatement();
        exec(s1, "CREATE USER BOB PASSWORD 'b'");
        Connection c4 = DriverManager.getConnection(url("mem:sessioncontrol"), "BOB", "b");
        Statement s4 = c4.createStatement();
        int id1 = sessionId(s1), id2 = sessionId(s2), id3 = sessionId(s3);
        out.println("ids " + id1 + " " + id2 + " " + id3);
        String longQuery = "SELECT COUNT(*) FROM SYSTEM_RANGE(1, 10000000) T1, SYSTEM_RANGE(1, 10000000) T2";
        exec(s1, "CREATE TABLE T(ID INT PRIMARY KEY, V INT)");
        exec(s1, "INSERT INTO T VALUES (1, 1)");
        // nothing to cancel or abort
        exec(s1, "CALL CANCEL_SESSION(" + id3 + ")");
        exec(s1, "CALL CANCEL_SESSION(9999)");
        exec(s1, "CALL ABORT_SESSION(9999)");
        exec(s1, "CALL CANCEL_SESSION(NULL)");
        exec(s1, "CALL ABORT_SESSION(NULL)");
        exec(s1, "SELECT CANCEL_SESSION(" + id3 + "), ABORT_SESSION(9999)");
        // only an admin may
        exec(s4, "CALL CANCEL_SESSION(" + id2 + ")");
        exec(s4, "CALL ABORT_SESSION(" + id2 + ")");
        // a long statement cancelled from a watcher
        exec(s2, "SET THROTTLE 1");
        Waiter w = new Waiter(s2, longQuery);
        callUntilTrue(s1, "CALL CANCEL_SESSION(" + id2 + ")");
        out.println(w.join());
        exec(s2, "SELECT 1");
        exec(s1, "CALL CANCEL_SESSION(" + id2 + ")");
        // the cancelled session is as usable as before and is cancelled again
        w = new Waiter(s2, longQuery);
        callUntilTrue(s1, "SELECT CANCEL_SESSION(" + id2 + ")");
        out.println(w.join());
        // a long statement aborted from a watcher: the session is gone
        w = new Waiter(s2, longQuery);
        callUntilTrue(s1, "CALL ABORT_SESSION(" + id2 + ")");
        out.println(w.joinAborted());
        execGone(s2, "SELECT 1");
        exec(s1, "SELECT SESSION_ID FROM INFORMATION_SCHEMA.SESSIONS ORDER BY 1");
        // an idle session holding a lock is aborted and releases it
        c3.setAutoCommit(false);
        exec(s3, "UPDATE T SET V = 2 WHERE ID = 1");
        exec(s1, "SELECT COUNT(*) FROM INFORMATION_SCHEMA.LOCKS WHERE SESSION_ID = " + id3);
        exec(s1, "CALL ABORT_SESSION(" + id3 + ")");
        exec(s1, "SELECT COUNT(*) FROM INFORMATION_SCHEMA.LOCKS WHERE SESSION_ID = " + id3);
        exec(s1, "CALL ABORT_SESSION(" + id3 + ")");
        exec(s1, "CALL CANCEL_SESSION(" + id3 + ")");
        exec(s3, "SELECT COUNT(*) FROM T");
        exec(s1, "SELECT V FROM T");
        exec(s1, "SELECT SESSION_ID FROM INFORMATION_SCHEMA.SESSIONS ORDER BY 1");
        c3.close();
        c2.close();
        c4.close();
        c1.close();
        out.println("closed");
    }
    // CANCEL_SESSION(?) and ABORT_SESSION(?), prepared while the database is idle and while another session runs a long
    // statement, executed against that statement; the parameter's and the result's metadata; NULL, an unknown id, values
    // of other types; a non-admin user.
    static void sessioncontrolparam() throws Exception {
        Connection c1 = connect("connect mem:sessioncontrolparam 1", "mem:sessioncontrolparam", "sa", "");
        Connection c2 = connect("connect mem:sessioncontrolparam 2", "mem:sessioncontrolparam", "sa", "");
        Statement s1 = c1.createStatement();
        Statement s2 = c2.createStatement();
        exec(s1, "CREATE USER BOB PASSWORD 'b'");
        Connection c3 = DriverManager.getConnection(url("mem:sessioncontrolparam"), "BOB", "b");
        int id1 = sessionId(s1), id2 = sessionId(s2), id3 = sessionId(c3.createStatement());
        out.println("ids " + id1 + " " + id2 + " " + id3);
        String longQuery = "SELECT COUNT(*) FROM SYSTEM_RANGE(1, 10000000) T1, SYSTEM_RANGE(1, 10000000) T2";
        PreparedStatement callCancel = c1.prepareStatement("CALL CANCEL_SESSION(?)");
        PreparedStatement selectCancel = c1.prepareStatement("SELECT CANCEL_SESSION(?)");
        PreparedStatement callAbort = c1.prepareStatement("CALL ABORT_SESSION(?)");
        PreparedStatement bob = c3.prepareStatement("CALL CANCEL_SESSION(?)");
        paramMeta("idle CALL CANCEL_SESSION(?)", callCancel);
        paramMeta("idle SELECT CANCEL_SESSION(?)", selectCancel);
        // nothing running
        for (int round = 0; round < 2; round++) {
            String when = round == 0 ? "idle" : "busy";
            Waiter w = null;
            if (round == 1) {
                exec(s2, "SET THROTTLE 1");
                w = new Waiter(s2, longQuery);
                Thread.sleep(300);
            }
            // an idle session: nothing to cancel
            callCancel.setInt(1, id3);
            query(when + " CALL CANCEL_SESSION(id3)", callCancel);
            callCancel.setInt(1, 9999);
            query(when + " CALL CANCEL_SESSION(9999)", callCancel);
            callAbort.setInt(1, 9999);
            query(when + " CALL ABORT_SESSION(9999)", callAbort);
            callCancel.setNull(1, Types.INTEGER);
            query(when + " CALL CANCEL_SESSION(NULL int)", callCancel);
            callAbort.setNull(1, Types.VARCHAR);
            query(when + " CALL ABORT_SESSION(NULL varchar)", callAbort);
            callCancel.setLong(1, 9999L);
            query(when + " CALL CANCEL_SESSION(9999L)", callCancel);
            callCancel.setShort(1, (short) 9999);
            query(when + " CALL CANCEL_SESSION(9999 short)", callCancel);
            callCancel.setLong(1, 99999999999L);
            query(when + " CALL CANCEL_SESSION(99999999999L)", callCancel);
            callCancel.setString(1, "9999");
            query(when + " CALL CANCEL_SESSION('9999')", callCancel);
            callCancel.setString(1, "x");
            query(when + " CALL CANCEL_SESSION('x')", callCancel);
            selectCancel.setInt(1, 9999);
            query(when + " SELECT CANCEL_SESSION(9999)", selectCancel);
            bob.setInt(1, id1);
            query(when + " BOB CALL CANCEL_SESSION(id1)", bob);
            try {
                callCancel.setInt(1, 9999);
                out.println(when + " executeUpdate -> " + callCancel.executeUpdate());
            } catch (SQLException e) {
                error(when + " executeUpdate", e);
            }
            try {
                selectCancel.setInt(1, 9999);
                out.println(when + " SELECT executeUpdate -> " + selectCancel.executeUpdate());
            } catch (SQLException e) {
                error(when + " SELECT executeUpdate", e);
            }
            if (round == 1) {
                // prepared while the other session runs
                PreparedStatement busyCancel = c1.prepareStatement("CALL CANCEL_SESSION(?)");
                paramMeta("busy CALL CANCEL_SESSION(?)", busyCancel);
                busyCancel.setInt(1, 9999);
                query("busy prepared CALL CANCEL_SESSION(9999)", busyCancel);
                busyCancel.setInt(1, id2);
                untilTrue("busy prepared CALL CANCEL_SESSION(id2)", busyCancel);
                out.println(w.join());
                busyCancel.close();
            }
        }
        // the prepared calls cancel and abort a running statement
        w(s2, longQuery, callCancel, id2, "CALL CANCEL_SESSION(?)");
        w(s2, longQuery, selectCancel, id2, "SELECT CANCEL_SESSION(?)");
        w(s2, longQuery, callAbort, id2, "CALL ABORT_SESSION(?)");
        exec(s2, "SELECT 1");
        exec(s1, "SELECT SESSION_ID FROM INFORMATION_SCHEMA.SESSIONS ORDER BY 1");
        callCancel.close();
        selectCancel.close();
        callAbort.close();
        bob.close();
        c3.close();
        c2.close();
        c1.close();
        out.println("closed");
    }

    // CANCEL_SESSION and ABORT_SESSION called from queries over INFORMATION_SCHEMA.SESSIONS while the target runs a long
    // statement, throttled and not: the call reads the database while the other session's statement runs, and so do
    // a watcher's plain queries meanwhile (keycloak-rs 1166).
    static void sessioncontrolquery() throws Exception {
        Connection c1 = connect("connect mem:sessioncontrolquery 1", "mem:sessioncontrolquery", "sa", "");
        Connection c2 = connect("connect mem:sessioncontrolquery 2", "mem:sessioncontrolquery", "sa", "");
        Statement s1 = c1.createStatement();
        Statement s2 = c2.createStatement();
        int id1 = sessionId(s1), id2 = sessionId(s2);
        out.println("ids " + id1 + " " + id2);
        String longQuery = "SELECT COUNT(*) FROM SYSTEM_RANGE(1, 10000000) T1, SYSTEM_RANGE(1, 10000000) T2";
        exec(s1, "CREATE TABLE T(ID INT PRIMARY KEY, V INT)");
        exec(s1, "INSERT INTO T VALUES (1, 1), (2, 2)");
        exec(s2, "SET THROTTLE 1");
        Waiter w = new Waiter(s2, longQuery);
        callUntilTrue(s1, "SELECT CANCEL_SESSION(SESSION_ID) FROM INFORMATION_SCHEMA.SESSIONS WHERE SESSION_ID = " + id2);
        out.println(w.join());
        exec(s2, "SET THROTTLE 0");
        w = new Waiter(s2, longQuery);
        callUntilTrue(s1, "SELECT CANCEL_SESSION(SESSION_ID) FROM INFORMATION_SCHEMA.SESSIONS"
                + " WHERE SESSION_ID <> SESSION_ID() AND EXECUTING_STATEMENT IS NOT NULL");
        out.println(w.join());
        // the watcher reads and writes a table while the statement runs, then aborts it
        w = new Waiter(s2, longQuery);
        w.blocked();
        exec(s1, "SELECT SUM(V) FROM T");
        exec(s1, "UPDATE T SET V = V + 10 WHERE ID = 2");
        exec(s1, "SELECT SESSION_ID, EXECUTING_STATEMENT FROM INFORMATION_SCHEMA.SESSIONS ORDER BY 1");
        callUntilTrue(s1, "SELECT ABORT_SESSION(SESSION_ID) FROM INFORMATION_SCHEMA.SESSIONS WHERE SESSION_ID = " + id2);
        out.println(w.joinAborted());
        execGone(s2, "SELECT 1");
        exec(s1, "SELECT SESSION_ID FROM INFORMATION_SCHEMA.SESSIONS ORDER BY 1");
        exec(s1, "SELECT ID, V FROM T ORDER BY ID");
        c2.close();
        c1.close();
        out.println("closed");
    }

    static void w(Statement target, String sql, PreparedStatement call, int id, String step) throws Exception {
        Waiter w = new Waiter(target, sql);
        call.setInt(1, id);
        untilTrue(step, call);
        out.println(step.contains("ABORT") ? w.joinAborted() : w.join());
    }

    static void paramMeta(String step, PreparedStatement ps) {
        try {
            ParameterMetaData m = ps.getParameterMetaData();
            StringBuilder b = new StringBuilder(step + " -> params " + m.getParameterCount());
            for (int i = 1; i <= m.getParameterCount(); i++) {
                b.append(" | ").append(m.getParameterTypeName(i)).append(' ').append(m.getParameterType(i)).append(' ')
                        .append(m.getPrecision(i)).append(',').append(m.getScale(i)).append(" null=")
                        .append(m.isNullable(i)).append(" mode=").append(m.getParameterMode(i));
            }
            out.println(b);
        } catch (SQLException e) {
            error(step, e);
        }
    }

    static void query(String step, PreparedStatement ps) {
        try (ResultSet rs = ps.executeQuery()) {
            out.println(step + " -> result");
            printResult(rs);
        } catch (SQLException e) {
            error(step, e);
        }
    }

    static void untilTrue(String step, PreparedStatement ps) throws Exception {
        for (int i = 0; i < 100; i++) {
            Thread.sleep(100);
            try (ResultSet rs = ps.executeQuery()) {
                rs.next();
                if (rs.getBoolean(1)) {
                    out.println(step + " -> true after a running command was seen");
                    return;
                }
            }
        }
        out.println(step + " -> never true");
    }

    // A memory database ends with its last session, after a cancel and after an abort (TestSessionsLocks runs them in
    // turn on the same name).
    static void sessiondrop() throws Exception {
        for (String how : new String[] {"CANCEL", "ABORT", "NONE"}) {
            Connection c1 = connect(how + " connect 1", "mem:sessiondrop", "sa", "");
            Connection c2 = connect(how + " connect 2", "mem:sessiondrop", "sa", "");
            Statement s1 = c1.createStatement();
            Statement s2 = c2.createStatement();
            int id2 = sessionId(s2);
            exec(s1, "CREATE TABLE MARK" + how + "(ID INT)");
            if (!how.equals("NONE")) {
                exec(s2, "SET THROTTLE 1");
                Waiter w = new Waiter(s2, "SELECT COUNT(*) FROM SYSTEM_RANGE(1, 10000000) T1, SYSTEM_RANGE(1, 10000000) T2");
                callUntilTrue(s1, "CALL " + how + "_SESSION(" + id2 + ")");
                out.println(how.equals("ABORT") ? w.joinAborted() : w.join());
            }
            c2.close();
            c1.close();
            Connection c3 = connect(how + " reconnect", "mem:sessiondrop", "sa", "");
            exec(c3.createStatement(), "SELECT TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_NAME LIKE 'MARK%'");
            c3.close();
        }
    }
    // MVTable.waitingSessions: a session whose lock request finds sessions queued ahead of it waits behind them, even
    // when the table's locks would let it in, and the first in the queue gets the lock first.
    static void tablequeue() throws Exception {
        Connection c1 = connect("connect mem:tablequeue 1", "mem:tablequeue", "sa", "");
        Connection c2 = connect("connect mem:tablequeue 2", "mem:tablequeue", "sa", "");
        Connection c3 = connect("connect mem:tablequeue 3", "mem:tablequeue", "sa", "");
        Statement s1 = c1.createStatement();
        Statement s2 = c2.createStatement();
        Statement s3 = c3.createStatement();
        exec(s1, "CREATE TABLE T1(ID INT PRIMARY KEY, NAME VARCHAR)");
        exec(s1, "CREATE TABLE T2(ID INT PRIMARY KEY, NAME VARCHAR)");
        c1.setAutoCommit(false);
        c2.setAutoCommit(false);
        c3.setAutoCommit(false);
        exec(s1, "SET LOCK_TIMEOUT 20000");
        exec(s2, "SET LOCK_TIMEOUT 20000");
        exec(s3, "SET LOCK_TIMEOUT 600");
        // a shared lock, an exclusive request waiting for it, and a shared request behind that
        exec(s1, "INSERT INTO T1 VALUES (1, 'a')");
        Waiter w2 = new Waiter(s2, "ALTER TABLE T1 SET REFERENTIAL_INTEGRITY FALSE");
        w2.blocked();
        exec(s3, "INSERT INTO T1 VALUES (2, 'b')");
        // a reader does not queue
        exec(s3, "SELECT COUNT(*) FROM T1");
        exec(s3, "SET LOCK_TIMEOUT 20000");
        Waiter w3 = new Waiter(s3, "INSERT INTO T1 VALUES (3, 'c')");
        w3.blocked();
        c1.commit();
        out.println(w2.join());
        // the exclusive lock of the first waiter is held until it ends its transaction, the second waiter goes on then
        w3.blocked();
        c2.commit();
        out.println(w3.join());
        c3.commit();
        exec(s1, "SELECT ID, NAME FROM T1 ORDER BY ID");
        // a waiter that gives up leaves the queue
        exec(s1, "INSERT INTO T2 VALUES (1, 'a')");
        exec(s2, "SET LOCK_TIMEOUT 400");
        exec(s2, "ALTER TABLE T2 SET REFERENTIAL_INTEGRITY FALSE");
        exec(s3, "INSERT INTO T2 VALUES (2, 'b')");
        c1.commit();
        exec(s3, "INSERT INTO T2 VALUES (3, 'c')");
        c3.commit();
        exec(s1, "SELECT ID, NAME FROM T2 ORDER BY ID");
        c3.close();
        c2.close();
        c1.close();
        out.println("closed");
    }
    // The SYS table's lock (Database.lockMeta): a transactional DDL statement (CREATE SEQUENCE) keeps it until its
    // transaction ends, and any other DDL statement waits for it, in line with the waiters for any other table.
    static void metalocks() throws Exception {
        Connection c1 = connect("connect mem:metalocks 1", "mem:metalocks", "sa", "");
        Connection c2 = connect("connect mem:metalocks 2", "mem:metalocks", "sa", "");
        Connection c3 = connect("connect mem:metalocks 3", "mem:metalocks", "sa", "");
        Statement s1 = c1.createStatement();
        Statement s2 = c2.createStatement();
        Statement s3 = c3.createStatement();
        exec(s1, "CREATE TABLE T1(ID INT PRIMARY KEY, NAME VARCHAR)");
        c1.setAutoCommit(false);
        c2.setAutoCommit(false);
        c3.setAutoCommit(false);
        exec(s1, "SET LOCK_TIMEOUT 20000");
        exec(s2, "SET LOCK_TIMEOUT 20000");
        exec(s3, "SET LOCK_TIMEOUT 20000");
        // waiters for SYS are served first come first served, each holding it until its transaction ends
        exec(s1, "CREATE SEQUENCE SEQ1");
        Waiter w2 = new Waiter(s2, "CREATE SEQUENCE SEQ2");
        w2.blocked();
        Waiter w3 = new Waiter(s3, "CREATE SEQUENCE SEQ3");
        w3.blocked();
        c1.commit();
        out.println(w2.join());
        w3.blocked();
        c2.commit();
        out.println(w3.join());
        c3.commit();
        exec(s1, "SELECT SEQUENCE_NAME FROM INFORMATION_SCHEMA.SEQUENCES ORDER BY 1");
        // the wait runs out of time on SYS
        exec(s1, "CREATE SEQUENCE SEQ4");
        exec(s2, "SET LOCK_TIMEOUT 300");
        exec(s2, "CREATE SEQUENCE SEQ5");
        exec(s2, "CREATE TABLE T9(ID INT)");
        exec(s2, "ALTER SEQUENCE SEQ1 RESTART WITH 5");
        c1.commit();
        exec(s2, "SET LOCK_TIMEOUT 20000");
        // a cycle through SYS: s1 holds SYS and waits for T1, s2 holds T1 and waits for SYS
        exec(s1, "CREATE SEQUENCE SEQ6");
        exec(s2, "ALTER TABLE T1 SET REFERENTIAL_INTEGRITY FALSE");
        Waiter w = new Waiter(s1, "INSERT INTO T1 VALUES (1, 'a')");
        w.blocked();
        exec(s2, "CREATE SEQUENCE SEQ7");
        out.println(w.join());
        c2.commit();
        c1.commit();
        exec(s1, "SELECT SEQUENCE_NAME FROM INFORMATION_SCHEMA.SEQUENCES ORDER BY 1");
        c3.close();
        c2.close();
        c1.close();
        out.println("closed");
    }
    // Table locks in a cycle (MVTable.checkDeadlock). ALTER TABLE ... SET REFERENTIAL_INTEGRITY is transactional DDL:
    // its exclusive table lock lasts until the transaction ends, and DML waits for it.
    static void tablelocks() throws Exception {
        Connection c1 = connect("connect mem:tablelocks 1", "mem:tablelocks", "sa", "");
        Connection c2 = connect("connect mem:tablelocks 2", "mem:tablelocks", "sa", "");
        Statement s1 = c1.createStatement();
        Statement s2 = c2.createStatement();
        exec(s1, "CREATE TABLE T1(ID INT PRIMARY KEY, NAME VARCHAR)");
        exec(s1, "CREATE TABLE T2(ID INT PRIMARY KEY, NAME VARCHAR)");
        exec(s1, "CREATE TABLE T3(ID INT PRIMARY KEY, NAME VARCHAR)");
        exec(s1, "INSERT INTO T1 VALUES (1, 'a')");
        exec(s1, "INSERT INTO T2 VALUES (1, 'a')");
        exec(s1, "INSERT INTO T3 VALUES (1, 'a')");
        c1.setAutoCommit(false);
        c2.setAutoCommit(false);
        exec(s1, "SET LOCK_TIMEOUT 20000");
        exec(s2, "SET LOCK_TIMEOUT 20000");
        // DML waiting for an exclusive lock, released by commit
        exec(s1, "ALTER TABLE T1 SET REFERENTIAL_INTEGRITY FALSE");
        Waiter w = new Waiter(s2, "INSERT INTO T1 VALUES (2, 'b')");
        w.blocked();
        c1.commit();
        out.println(w.join());
        c2.commit();
        // two exclusive locks, each session's DML waiting for the other's: the first waiter is the victim
        exec(s1, "ALTER TABLE T1 SET REFERENTIAL_INTEGRITY FALSE");
        exec(s2, "ALTER TABLE T2 SET REFERENTIAL_INTEGRITY FALSE");
        w = new Waiter(s1, "INSERT INTO T2 VALUES (3, 'c')");
        w.blocked();
        exec(s2, "INSERT INTO T1 VALUES (3, 'c')");
        out.println(w.join());
        exec(s1, "SELECT ID, NAME FROM T1 ORDER BY ID");
        c2.commit();
        c1.commit();
        // an exclusive lock waiting for a shared one, and DML waiting for that exclusive lock
        exec(s1, "ALTER TABLE T1 SET REFERENTIAL_INTEGRITY FALSE");
        exec(s2, "INSERT INTO T2 VALUES (4, 'd')");
        w = new Waiter(s1, "ALTER TABLE T2 SET REFERENTIAL_INTEGRITY FALSE");
        w.blocked();
        exec(s2, "UPDATE T1 SET NAME = 'x' WHERE ID = 1");
        out.println(w.join());
        c2.commit();
        c1.commit();
        // a row wait does not take part in the table-lock check: both waits run out of time
        exec(s1, "SET LOCK_TIMEOUT 1500");
        exec(s2, "SET LOCK_TIMEOUT 3000");
        exec(s1, "UPDATE T3 SET NAME = 'x' WHERE ID = 1");
        exec(s2, "ALTER TABLE T2 SET REFERENTIAL_INTEGRITY FALSE");
        w = new Waiter(s2, "UPDATE T3 SET NAME = 'y' WHERE ID = 1");
        w.blocked();
        exec(s1, "DELETE FROM T2 WHERE ID = 1");
        c1.rollback();
        out.println(w.join());
        c2.rollback();
        c1.setAutoCommit(true);
        exec(s1, "SELECT ID, NAME FROM T1 ORDER BY ID");
        exec(s1, "SELECT ID, NAME FROM T2 ORDER BY ID");
        exec(s1, "SELECT ID, NAME FROM T3 ORDER BY ID");
        c2.close();
        c1.close();
        out.println("closed");
    }

    /** {@code st.getGeneratedKeys()} as {@link #printResult} prints a result. */
    static void keysOf(String step, Statement st) throws SQLException {
        out.println(step + " -> keys");
        try (ResultSet rs = st.getGeneratedKeys()) {
            printResult(rs);
        }
    }

    interface Update {
        int run(Statement st) throws SQLException;
    }

    static void update(Statement st, String step, Update u) {
        try {
            out.println(step + " -> update " + u.run(st));
            keysOf(step, st);
        } catch (SQLException e) {
            error(step, e);
        }
    }

    // Generated keys (COMMAND_EXECUTE_UPDATE and COMMAND_EXECUTE_BATCH_UPDATE with a generated keys request).
    static void keys() throws Exception {
        Connection c = connect("connect mem:keys", "mem:keys", "sa", "");
        Statement st = c.createStatement();
        exec(st, "CREATE SEQUENCE SEQ START WITH 100");
        exec(st, "CREATE TABLE K(ID BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, "
                + "S INT DEFAULT NEXT VALUE FOR SEQ, V VARCHAR, D INT DEFAULT 5, U TIMESTAMP DEFAULT TIMESTAMP '2001-01-01 00:00:00')");
        exec(st, "CREATE TABLE N(A INT, B VARCHAR)");
        exec(st, "CREATE TABLE C(K1 INT, K2 VARCHAR, V INT, PRIMARY KEY(K2, K1))");
        update(st, "insert auto", s -> s.executeUpdate("INSERT INTO K(V) VALUES ('a'), ('b')",
                Statement.RETURN_GENERATED_KEYS));
        update(st, "insert no keys", s -> s.executeUpdate("INSERT INTO K(V) VALUES ('c')",
                Statement.NO_GENERATED_KEYS));
        update(st, "insert indexes", s -> s.executeUpdate("INSERT INTO K(V) VALUES ('d')", new int[] { 3, 1 }));
        update(st, "insert names", s -> s.executeUpdate("INSERT INTO K(V) VALUES ('e')", new String[] { "v", "Id" }));
        update(st, "insert bad name", s -> s.executeUpdate("INSERT INTO K(V) VALUES ('f')", new String[] { "NOPE" }));
        update(st, "insert bad index", s -> s.executeUpdate("INSERT INTO K(V) VALUES ('g')", new int[] { 9 }));
        update(st, "insert explicit", s -> s.executeUpdate("INSERT INTO K(ID, S, V) VALUES (50, 7, 'h')",
                Statement.RETURN_GENERATED_KEYS));
        update(st, "update auto", s -> s.executeUpdate("UPDATE K SET V = V || '!' WHERE ID <= 2",
                Statement.RETURN_GENERATED_KEYS));
        update(st, "update names", s -> s.executeUpdate("UPDATE K SET D = D + 1 WHERE ID = 50",
                new String[] { "D", "V" }));
        update(st, "update none", s -> s.executeUpdate("UPDATE K SET D = 0 WHERE ID < 0",
                Statement.RETURN_GENERATED_KEYS));
        update(st, "delete auto", s -> s.executeUpdate("DELETE FROM K WHERE ID = 50", Statement.RETURN_GENERATED_KEYS));
        update(st, "merge auto", s -> s.executeUpdate("MERGE INTO K(ID, V) KEY(ID) VALUES (1, 'm'), (60, 'n')",
                Statement.RETURN_GENERATED_KEYS));
        update(st, "merge using", s -> s.executeUpdate("MERGE INTO K USING (VALUES (2, 'o'), (70, 'p')) S2(I, W) "
                + "ON K.ID = S2.I WHEN MATCHED THEN UPDATE SET V = S2.W WHEN NOT MATCHED THEN INSERT (V) VALUES (S2.W)",
                Statement.RETURN_GENERATED_KEYS));
        update(st, "no generated columns", s -> s.executeUpdate("INSERT INTO N VALUES (1, 'x')",
                Statement.RETURN_GENERATED_KEYS));
        update(st, "named on plain table", s -> s.executeUpdate("INSERT INTO N VALUES (2, 'y')",
                new String[] { "B" }));
        update(st, "composite key", s -> s.executeUpdate("INSERT INTO C VALUES (1, 'k', 2)",
                Statement.RETURN_GENERATED_KEYS));
        update(st, "ddl", s -> s.executeUpdate("CREATE TABLE M(ID INT)", Statement.RETURN_GENERATED_KEYS));
        update(st, "insert select", s -> s.executeUpdate("INSERT INTO K(V) SELECT B FROM N ORDER BY A",
                Statement.RETURN_GENERATED_KEYS));
        PreparedStatement ps = c.prepareStatement("INSERT INTO K(V, D) VALUES (?, ?)", Statement.RETURN_GENERATED_KEYS);
        ps.setString(1, "q");
        ps.setInt(2, 1);
        out.println("prepared -> update " + ps.executeUpdate());
        keysOf("prepared", ps);
        ps.setString(1, "r");
        ps.setInt(2, 2);
        ps.addBatch();
        ps.setString(1, "s");
        ps.setString(2, "not a number");
        ps.addBatch();
        ps.setString(1, "t");
        ps.setInt(2, 3);
        ps.addBatch();
        try {
            out.println("batch -> " + Arrays.toString(ps.executeBatch()));
        } catch (BatchUpdateException e) {
            out.println("batch -> counts " + Arrays.toString(e.getLargeUpdateCounts()) + " " + e.getErrorCode());
        }
        keysOf("batch", ps);
        PreparedStatement pn = c.prepareStatement("INSERT INTO K(V) VALUES (?)", new String[] { "ID" });
        pn.setString(1, "u");
        pn.addBatch();
        pn.setString(1, "v");
        pn.addBatch();
        out.println("batch names -> " + Arrays.toString(pn.executeBatch()));
        keysOf("batch names", pn);
        exec(st, "SELECT * FROM K ORDER BY ID");
        c.close();
        out.println("closed");
    }

    /** The statements the client replays after a reconnect: {@code Session.sessionState}, read by reflection. */
    static void clientState(String step, Connection c) throws Exception {
        java.lang.reflect.Field f = org.h2.jdbc.JdbcConnection.class.getDeclaredField("session");
        f.setAccessible(true);
        Object session = f.get(c);
        java.lang.reflect.Field g = org.h2.engine.Session.class.getDeclaredField("sessionState");
        g.setAccessible(true);
        @SuppressWarnings("unchecked")
        List<String> list = (List<String>) g.get(session);
        List<String> sorted = list == null ? null : new ArrayList<>(list);
        if (sorted != null) {
            Collections.sort(sorted);
        }
        out.println(step + " -> client state " + sorted);
    }

    // The session state: STATUS_OK_STATE_CHANGED and INFORMATION_SCHEMA.SESSION_STATE, which the client reads after
    // a statement that changed it.
    static void state() throws Exception {
        Connection c = connect("connect mem:state", "mem:state", "sa", "");
        Statement st = c.createStatement();
        clientState("start", c);
        exec(st, "SELECT STATE_KEY, STATE_COMMAND FROM INFORMATION_SCHEMA.SESSION_STATE ORDER BY STATE_KEY");
        exec(st, "CREATE SCHEMA S2");
        exec(st, "CREATE TABLE S2.T(ID INT, NAME VARCHAR)");
        exec(st, "INSERT INTO S2.T VALUES (1, 'in s2')");
        clientState("no change", c);
        exec(st, "SET SCHEMA S2");
        clientState("set schema", c);
        out.println("getSchema -> " + c.getSchema());
        exec(st, "SELECT * FROM T");
        exec(st, "SET @X = 42");
        exec(st, "SET @NAME = 'it''s'");
        clientState("variables", c);
        exec(st, "SELECT @X, @NAME");
        exec(st, "SET @X = 42");
        clientState("same value", c);
        exec(st, "SET @X = NULL");
        clientState("variable removed", c);
        exec(st, "SET SCHEMA_SEARCH_PATH S2, PUBLIC");
        clientState("search path", c);
        exec(st, "SET TIME ZONE '+03:00'");
        clientState("time zone", c);
        exec(st, "CREATE LOCAL TEMPORARY TABLE TT(A INT PRIMARY KEY, B VARCHAR(10))");
        clientState("temp table", c);
        exec(st, "SELECT STATE_KEY, STATE_COMMAND FROM INFORMATION_SCHEMA.SESSION_STATE ORDER BY STATE_KEY");
        PreparedStatement ps = c.prepareStatement("SET @P = ?");
        ps.setInt(1, 7);
        out.println("prepared set -> update " + ps.executeUpdate());
        clientState("prepared variable", c);
        exec(st, "SELECT @P");
        exec(st, "SELECT @Q := 3");
        clientState("assigned in a query", c);
        exec(st, "DROP TABLE TT");
        c.setSchema("PUBLIC");
        out.println("setSchema -> " + c.getSchema());
        clientState("after setSchema", c);
        exec(st, "SET SCHEMA_SEARCH_PATH PUBLIC");
        exec(st, "SET TIME ZONE LOCAL");
        clientState("reset", c);
        exec(st, "SELECT STATE_KEY, STATE_COMMAND FROM INFORMATION_SCHEMA.SESSION_STATE ORDER BY STATE_KEY");
        Connection c2 = connect("connect mem:state 2", "mem:state", "sa", "");
        Statement st2 = c2.createStatement();
        exec(st2, "SELECT STATE_KEY, STATE_COMMAND FROM INFORMATION_SCHEMA.SESSION_STATE ORDER BY STATE_KEY");
        exec(st2, "SELECT @P");
        out.println("other getSchema -> " + c2.getSchema());
        exec(st, "SET MODE MySQL");
        clientState("mode", c);
        exec(st2, "SELECT 1");
        clientState("other after mode", c2);
        c2.close();
        c.close();
        out.println("closed");
    }

    /** {@code CommandInterface.getCommandType()} of a prepared statement's remote command, read by reflection. */
    static int commandType(PreparedStatement ps) throws Exception {
        java.lang.reflect.Field f = org.h2.jdbc.JdbcPreparedStatement.class.getDeclaredField("command");
        f.setAccessible(true);
        return ((org.h2.command.CommandInterface) f.get(ps)).getCommandType();
    }

    static void paramMeta(Connection c, String sql) throws Exception {
        PreparedStatement ps;
        try {
            ps = c.prepareStatement(sql);
        } catch (SQLException e) {
            error(sql, e);
            return;
        }
        ParameterMetaData m = ps.getParameterMetaData();
        StringBuilder b = new StringBuilder(sql + " -> type " + commandType(ps) + " params " + m.getParameterCount());
        for (int i = 1; i <= m.getParameterCount(); i++) {
            b.append(" | ").append(m.getParameterType(i)).append(' ').append(m.getParameterTypeName(i)).append('(')
                    .append(m.getPrecision(i)).append(',').append(m.getScale(i)).append(") null=")
                    .append(m.isNullable(i)).append(" signed=").append(m.isSigned(i)).append(" class=")
                    .append(m.getParameterClassName(i)).append(" mode=").append(m.getParameterMode(i));
        }
        out.println(b);
        ps.close();
    }

    // Parameter metadata (types bound from the columns the parameters meet) and command types.
    static void params() throws Exception {
        Connection c = connect("connect mem:params", "mem:params", "sa", "");
        Statement st = c.createStatement();
        exec(st, "CREATE TABLE P(ID INT PRIMARY KEY, NAME VARCHAR(20) NOT NULL, D DECIMAL(10, 2), T TIMESTAMP(3), "
                + "B BOOLEAN, A INT ARRAY, X VARBINARY(8))");
        exec(st, "CREATE TABLE Q(ID BIGINT, P_ID INT)");
        String[] sqls = {
            "INSERT INTO P VALUES (?, ?, ?, ?, ?, ?, ?)",
            "INSERT INTO P(NAME, ID) VALUES (?, ?), (?, ?)",
            "INSERT INTO P(ID, NAME) VALUES (? + 1, UPPER(?))",
            "INSERT INTO P(ID, NAME) SELECT ?, ? FROM DUAL",
            "UPDATE P SET NAME = ?, D = ? WHERE ID = ?",
            "UPDATE P SET (NAME, D) = (?, ?) WHERE ? = ID",
            "DELETE FROM P WHERE ID IN (?, ?) OR NAME > ?",
            "SELECT * FROM P WHERE ID = ? AND D < ? AND T >= ? AND ? <> B",
            "SELECT * FROM P WHERE ID BETWEEN ? AND ?",
            "SELECT * FROM P WHERE NAME LIKE ?",
            "SELECT * FROM P JOIN Q ON P.ID = Q.P_ID AND Q.ID = ? WHERE P.ID = ?",
            "SELECT * FROM P WHERE ID = (SELECT P_ID FROM Q WHERE ID = ?)",
            "SELECT * FROM (SELECT ID AS I, NAME FROM P) S WHERE I = ?",
            "SELECT ?, ? + 1, CAST(? AS DATE)",
            "SELECT * FROM P WHERE ID = ? + 1",
            "SELECT COUNT(*) FROM P GROUP BY NAME HAVING NAME = ?",
            "SELECT * FROM P ORDER BY ID LIMIT ? OFFSET ?",
            "MERGE INTO P(ID, NAME) KEY(ID) VALUES (?, ?)",
            "MERGE INTO P USING (SELECT CAST(? AS INT) AS I) S ON P.ID = S.I WHEN MATCHED THEN UPDATE SET NAME = ? "
                + "WHEN NOT MATCHED THEN INSERT (ID, NAME) VALUES (?, ?)",
            "CALL ?",
            "SET @V = ?",
            "CREATE TABLE R(ID INT)",
            "DROP TABLE IF EXISTS R",
            "ALTER TABLE P ADD COLUMN IF NOT EXISTS Z INT",
            "CREATE INDEX IF NOT EXISTS IDX_P ON P(NAME)",
            "COMMIT",
            "ROLLBACK",
            "SET AUTOCOMMIT TRUE",
            "EXPLAIN SELECT * FROM P",
            "SCRIPT NODATA",
            "VALUES (1)",
            "SELECT 1 UNION SELECT 2",
            "WITH W AS (SELECT 1 AS X) SELECT X FROM W",
            "TABLE P",
            "TRUNCATE TABLE Q",
            "CREATE SEQUENCE SQ",
            "CREATE SCHEMA SC",
            "CREATE USER U PASSWORD 'p'",
            "GRANT SELECT ON P TO PUBLIC",
            "SET SCHEMA PUBLIC",
            "SAVEPOINT SP",
            "CHECKPOINT",
            "ANALYZE",
            "SET LOCK_TIMEOUT 1000",
            "SHOW TABLES",
            "SELECT * FROM P WHERE ID = ?1 AND NAME = ?2 OR ID = ?1",
        };
        for (String sql : sqls) {
            paramMeta(c, sql);
        }
        c.close();
        out.println("closed");
    }

    interface MetaCall {
        ResultSet call() throws SQLException;
    }

    interface MetaValue {
        Object call() throws SQLException;
    }

    static void metaRs(String step, MetaCall call) {
        try (ResultSet rs = call.call()) {
            out.println(step + " -> result");
            printResult(rs);
        } catch (SQLException e) {
            error(step, e);
        }
    }

    static void metaValue(String step, MetaValue call) {
        try {
            out.println(step + " -> " + clean(String.valueOf(call.call())));
        } catch (SQLException e) {
            error(step, e);
        }
    }

    static void nullOrdering(DatabaseMetaData m) {
        metaValue("nulls high/low/start/end", () -> m.nullsAreSortedHigh() + "/" + m.nullsAreSortedLow() + "/"
                + m.nullsAreSortedAtStart() + "/" + m.nullsAreSortedAtEnd());
    }

    // Every JdbcDatabaseMetaData method that DatabaseMetaRemote answers through GET_JDBC_META (codes 0-34 of
    // DatabaseMetaServer), over a schema with tables, a view, a synonym, temporary tables, keys, rights and aliases.
    static void meta() throws Exception {
        Connection c = connect("connect mem:meta", "mem:meta", "sa", "");
        Statement st = c.createStatement();
        String[] ddl = {
            "CREATE SCHEMA S2",
            "CREATE TABLE PARENT(ID INT PRIMARY KEY, A VARCHAR(20) DEFAULT 'x' COMMENT 'col a', B DECIMAL(10, 2),"
                    + " H INT INVISIBLE, C CHAR(3) NOT NULL DEFAULT 'abc')",
            "COMMENT ON TABLE PARENT IS 'parent table'",
            "CREATE TABLE CHILD(ID BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, P INT, Q INT,"
                    + " G INT GENERATED ALWAYS AS (Q + 1), T TIMESTAMP(3) WITH TIME ZONE, BIN VARBINARY(8),"
                    + " FOREIGN KEY(P) REFERENCES PARENT(ID) ON DELETE CASCADE ON UPDATE SET NULL)",
            "CREATE TABLE S2.MULTI(K1 INT, K2 VARCHAR(10), D DOUBLE PRECISION, PRIMARY KEY(K1, K2))",
            "CREATE TABLE S2.REF(X INT, Y VARCHAR(10), CONSTRAINT FK_MULTI FOREIGN KEY(X, Y)"
                    + " REFERENCES S2.MULTI(K1, K2) ON DELETE SET DEFAULT)",
            "CREATE TABLE S2.SELFREF(ID INT PRIMARY KEY, UP INT REFERENCES S2.SELFREF(ID))",
            "CREATE HASH INDEX IDX_HASH ON CHILD(Q)",
            "CREATE UNIQUE INDEX IDX_UQ ON PARENT(A DESC, B)",
            "CREATE INDEX IDX_MULTI ON S2.MULTI(D)",
            "CREATE VIEW V AS SELECT ID, A FROM PARENT",
            "COMMENT ON TABLE V IS 'a view'",
            "CREATE SYNONYM SYN FOR PARENT",
            "CREATE GLOBAL TEMPORARY TABLE GT(X INT)",
            "CREATE LOCAL TEMPORARY TABLE LT(Y INT NOT NULL)",
            "CREATE USER U PASSWORD 'p'",
            "CREATE USER ADM PASSWORD 'p' ADMIN",
            "CREATE ROLE R",
            "GRANT SELECT, INSERT ON PARENT TO U",
            "GRANT UPDATE ON S2.MULTI TO U",
            "GRANT DELETE ON CHILD TO R",
            "GRANT ALL ON S2.REF TO ADM",
            "GRANT SELECT ON V TO R",
            "CREATE ALIAS MY_PARSE FOR 'java.lang.Integer.parseInt'",
            "CREATE ALIAS MY_SLEEP FOR 'java.lang.Thread.sleep(long)'",
            "CREATE ALIAS MY_MAX FOR 'java.lang.Math.max(int,int)'",
            "CREATE ALIAS MY_SQRT FOR 'java.lang.Math.sqrt'",
            "COMMENT ON ALIAS MY_SQRT IS 'square root'",
            "INSERT INTO PARENT(ID, A, B) VALUES (1, 'a', 1.5), (2, 'b', 2.5), (3, NULL, NULL)",
            "INSERT INTO CHILD(P, Q) VALUES (1, 10), (1, 20), (2, 30)",
            "INSERT INTO S2.MULTI VALUES (1, 'k', 0.5)",
        };
        for (String sql : ddl) {
            exec(st, sql);
        }
        DatabaseMetaData m = c.getMetaData();
        // 0 DEFAULT_NULL_ORDERING
        nullOrdering(m);
        exec(st, "SET DEFAULT_NULL_ORDERING HIGH");
        nullOrdering(m);
        exec(st, "SET DEFAULT_NULL_ORDERING FIRST");
        nullOrdering(m);
        exec(st, "SET DEFAULT_NULL_ORDERING LAST");
        nullOrdering(m);
        exec(st, "SET DEFAULT_NULL_ORDERING LOW");
        // 1-7
        metaValue("getDatabaseProductVersion", m::getDatabaseProductVersion);
        metaValue("getSQLKeywords", m::getSQLKeywords);
        for (String mode : new String[] { "MySQL", "MSSQLServer", "Oracle", "PostgreSQL", "Regular" }) {
            exec(st, "SET MODE " + mode);
            metaValue("getSQLKeywords " + mode, m::getSQLKeywords);
        }
        metaValue("getNumericFunctions", m::getNumericFunctions);
        metaValue("getStringFunctions", m::getStringFunctions);
        metaValue("getSystemFunctions", m::getSystemFunctions);
        metaValue("getTimeDateFunctions", m::getTimeDateFunctions);
        metaValue("getSearchStringEscape", m::getSearchStringEscape);
        // 8, 9
        metaRs("getProcedures", () -> m.getProcedures(null, null, null));
        metaRs("getProcedures MY_S%", () -> m.getProcedures(null, "PUBLIC", "MY\\_S%"));
        metaRs("getProcedureColumns", () -> m.getProcedureColumns(null, null, null, null));
        metaRs("getProcedureColumns P1", () -> m.getProcedureColumns("META", "", "MY%", "P1"));
        metaRs("getProcedureColumns wrong catalog", () -> m.getProcedureColumns("X", null, null, null));
        // 10
        metaRs("getTables all", () -> m.getTables(null, null, null, null));
        metaRs("getTables PUBLIC TABLE VIEW", () -> m.getTables(null, "PUBLIC", "%", new String[] { "TABLE", "VIEW" }));
        metaRs("getTables SYNONYM", () -> m.getTables(null, null, null, new String[] { "SYNONYM" }));
        metaRs("getTables temporary",
                () -> m.getTables(null, null, null, new String[] { "LOCAL TEMPORARY", "GLOBAL TEMPORARY" }));
        metaRs("getTables unknown type", () -> m.getTables(null, null, null, new String[] { "XYZ" }));
        metaRs("getTables S_ pattern", () -> m.getTables("META", "S_", "%E%", null));
        metaRs("getTables empty schema", () -> m.getTables(null, "", "C%", null));
        metaRs("getTables wrong catalog", () -> m.getTables("X", null, null, null));
        // 11-13
        metaRs("getSchemas", m::getSchemas);
        metaRs("getCatalogs", m::getCatalogs);
        metaRs("getTableTypes", m::getTableTypes);
        // 14
        metaRs("getColumns PUBLIC", () -> m.getColumns(null, "PUBLIC", null, null));
        metaRs("getColumns S2", () -> m.getColumns(null, "S2", "%", "%"));
        metaRs("getColumns SYN", () -> m.getColumns(null, null, "SYN", null));
        metaRs("getColumns LT", () -> m.getColumns(null, null, "LT", null));
        metaRs("getColumns INFORMATION_SCHEMA USERS", () -> m.getColumns(null, "INFORMATION_SCHEMA", "USERS", null));
        metaRs("getColumns %A%", () -> m.getColumns(null, null, "PARENT", "%A%"));
        // 15, 16
        metaRs("getColumnPrivileges PARENT", () -> m.getColumnPrivileges(null, null, "PARENT", null));
        metaRs("getColumnPrivileges REF", () -> m.getColumnPrivileges(null, "S2", "REF", "X"));
        metaRs("getColumnPrivileges V", () -> m.getColumnPrivileges(null, "", "V", null));
        metaRs("getColumnPrivileges null table", () -> m.getColumnPrivileges(null, null, null, null));
        metaRs("getTablePrivileges", () -> m.getTablePrivileges(null, null, null));
        metaRs("getTablePrivileges empty schema", () -> m.getTablePrivileges(null, "", null));
        metaRs("getTablePrivileges S%", () -> m.getTablePrivileges(null, "S%", "%"));
        // 17, 18
        metaRs("getBestRowIdentifier CHILD", () -> m.getBestRowIdentifier(null, null, "CHILD",
                DatabaseMetaData.bestRowSession, false));
        metaRs("getBestRowIdentifier MULTI", () -> m.getBestRowIdentifier(null, "S2", "MULTI",
                DatabaseMetaData.bestRowTemporary, true));
        metaRs("getBestRowIdentifier V", () -> m.getBestRowIdentifier(null, null, "V", 0, true));
        metaRs("getBestRowIdentifier null table", () -> m.getBestRowIdentifier(null, null, null, 0, true));
        metaRs("getVersionColumns", () -> m.getVersionColumns(null, null, "PARENT"));
        // 19
        metaRs("getPrimaryKeys MULTI", () -> m.getPrimaryKeys(null, "S2", "MULTI"));
        metaRs("getPrimaryKeys all schemas", () -> m.getPrimaryKeys(null, null, "PARENT"));
        // 20-22
        metaRs("getImportedKeys CHILD", () -> m.getImportedKeys(null, null, "CHILD"));
        metaRs("getImportedKeys REF", () -> m.getImportedKeys(null, "S2", "REF"));
        metaRs("getImportedKeys SELFREF", () -> m.getImportedKeys(null, "S2", "SELFREF"));
        metaRs("getImportedKeys null table", () -> m.getImportedKeys(null, null, null));
        metaRs("getExportedKeys PARENT", () -> m.getExportedKeys(null, null, "PARENT"));
        metaRs("getExportedKeys MULTI", () -> m.getExportedKeys(null, "S2", "MULTI"));
        metaRs("getCrossReference PARENT CHILD", () -> m.getCrossReference(null, null, "PARENT", null, null, "CHILD"));
        metaRs("getCrossReference MULTI REF",
                () -> m.getCrossReference(null, "S2", "MULTI", "META", "S2", "REF"));
        metaRs("getCrossReference mismatch", () -> m.getCrossReference(null, "", "PARENT", null, "S2", "REF"));
        metaRs("getCrossReference null primary", () -> m.getCrossReference(null, null, null, null, null, "CHILD"));
        metaRs("getCrossReference null foreign", () -> m.getCrossReference(null, null, "PARENT", null, null, null));
        // 23, 24
        metaRs("getTypeInfo", m::getTypeInfo);
        metaRs("getIndexInfo CHILD", () -> m.getIndexInfo(null, null, "CHILD", false, true));
        metaRs("getIndexInfo PARENT unique", () -> m.getIndexInfo(null, null, "PARENT", true, false));
        metaRs("getIndexInfo MULTI", () -> m.getIndexInfo(null, "S2", "MULTI", false, false));
        // 25-28
        metaRs("getUDTs", () -> m.getUDTs(null, null, null, null));
        metaRs("getUDTs types", () -> m.getUDTs(null, "PUBLIC", "%", new int[] { Types.JAVA_OBJECT, Types.STRUCT }));
        metaRs("getSuperTypes", () -> m.getSuperTypes(null, null, null));
        metaRs("getSuperTables", () -> m.getSuperTables(null, null, null));
        metaRs("getAttributes", () -> m.getAttributes(null, null, null, null));
        // 29, 30
        metaValue("getDatabaseMajorVersion", m::getDatabaseMajorVersion);
        metaValue("getDatabaseMinorVersion", m::getDatabaseMinorVersion);
        // 31
        metaRs("getSchemas null null", () -> m.getSchemas(null, null));
        metaRs("getSchemas S%", () -> m.getSchemas("META", "S%"));
        metaRs("getSchemas wrong catalog", () -> m.getSchemas("X", null));
        // 32-34
        metaRs("getFunctions", () -> m.getFunctions(null, null, null));
        metaRs("getFunctionColumns", () -> m.getFunctionColumns(null, null, null, null));
        metaRs("getPseudoColumns", () -> m.getPseudoColumns(null, null, null, null));
        metaRs("getPseudoColumns PARENT H", () -> m.getPseudoColumns(null, "PUBLIC", "PARENT", "H"));
        metaRs("getPseudoColumns SYN", () -> m.getPseudoColumns(null, null, "SYN", "%"));
        c.close();
        metaValue("getSQLKeywords after close", m::getSQLKeywords);
        out.println("closed");
    }

    // DbSettings keys in the URL that opens a database (each database a new one: h2-rs keeps a named memory database
    // open after its last connection closes) (DbSettings, ConnectionInfo.getDbSettings): their rows in
    // INFORMATION_SCHEMA.SETTINGS, what the JDBC client derives from them, and one statement whose meaning each changes.
    static final String DB_SETTINGS = "SELECT SETTING_NAME, SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE "
            + "SETTING_NAME IN ('ANALYZE_AUTO', 'ANALYZE_SAMPLE', 'AUTO_COMPACT_FILL_RATE', 'CASE_INSENSITIVE_IDENTIFIERS', "
            + "'COMPRESS', 'DATABASE_TO_LOWER', 'DATABASE_TO_UPPER', 'DEFAULT_CONNECTION', 'DEFAULT_ESCAPE', "
            + "'DEFAULT_TABLE_ENGINE', 'DEFRAG_ALWAYS', 'DROP_RESTRICT', 'ESTIMATED_FUNCTION_TABLE_ROWS', "
            + "'IGNORE_CATALOGS', 'LOB_TIMEOUT', 'MAX_COMPACT_TIME', 'MAX_QUERY_TIMEOUT', 'MV_STORE', "
            + "'OPTIMIZE_DISTINCT', 'OPTIMIZE_EVALUATABLE_SUBQUERIES', 'OPTIMIZE_INSERT_FROM_SELECT', "
            + "'OPTIMIZE_IN_LIST', 'OPTIMIZE_IN_SELECT', 'OPTIMIZE_OR', 'OPTIMIZE_SIMPLE_SINGLE_ROW_SUBQUERIES', "
            + "'OPTIMIZE_TWO_EQUALS', 'QUERY_CACHE_SIZE', 'QUERY_TIMEOUT', 'RECOMPILE_ALWAYS', 'REUSE_SPACE', "
            + "'SHARE_LINKED_CONNECTIONS', 'ZERO_BASED_ENUMS') ORDER BY SETTING_NAME";

    static Connection open(String name) {
        return connect("connect " + name, name, "sa", "");
    }

    static void identifiers(Connection c) throws SQLException {
        DatabaseMetaData m = c.getMetaData();
        metaValue("storesUpperCaseIdentifiers", m::storesUpperCaseIdentifiers);
        metaValue("storesLowerCaseIdentifiers", m::storesLowerCaseIdentifiers);
        metaValue("storesMixedCaseIdentifiers", m::storesMixedCaseIdentifiers);
        metaValue("supportsMixedCaseIdentifiers", m::supportsMixedCaseIdentifiers);
        metaValue("storesMixedCaseQuotedIdentifiers", m::storesMixedCaseQuotedIdentifiers);
        metaValue("getSearchStringEscape", m::getSearchStringEscape);
        Statement st = c.createStatement();
        metaValue("isSimpleIdentifier abc", () -> st.isSimpleIdentifier("abc"));
        metaValue("isSimpleIdentifier ABC", () -> st.isSimpleIdentifier("ABC"));
        metaValue("enquoteIdentifier Abc", () -> st.enquoteIdentifier("Abc", false));
    }

    static void caseProbe(Connection c) throws SQLException {
        Statement st = c.createStatement();
        exec(st, DB_SETTINGS);
        identifiers(c);
        exec(st, "CREATE TABLE Toast(Id INT, \"Mixed\" INT)");
        exec(st, "CREATE TABLE \"TOAST\"(ID INT)");
        exec(st, "INSERT INTO Toast VALUES (1, 2)");
        exec(st, "SELECT * FROM Toast");
        exec(st, "SELECT id, ID, \"Id\" FROM toast");
        exec(st, "SELECT * FROM \"toast\"");
        exec(st, "SELECT * FROM \"tOAST\"");
        exec(st, "ALTER TABLE \"tOAST\" DROP COLUMN ID");
        exec(st, "SELECT * FROM PUBLIC.\"tOAST\"");
        exec(st, "SELECT TABLE_SCHEMA, TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_TYPE = 'BASE TABLE' "
                + "AND UPPER(TABLE_SCHEMA) <> 'INFORMATION_SCHEMA' ORDER BY TABLE_NAME");
        exec(st, "SELECT \"TABLE_SCHEMA\", \"table_name\" FROM \"information_schema\".\"tables\" "
                + "WHERE \"table_type\" = 'BASE TABLE' AND \"table_schema\" = 'public' ORDER BY 2");
        exec(st, "SELECT SCHEMA_NAME FROM INFORMATION_SCHEMA.SCHEMATA ORDER BY 1");
        exec(st, "SELECT CURRENT_SCHEMA, CURRENT_CATALOG, CURRENT_USER");
        exec(st, "SELECT ROLE_NAME FROM INFORMATION_SCHEMA.ROLES");
        exec(st, "SELECT COLUMN_NAME FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME IN ('Toast', 'toast', 'TOAST') "
                + "ORDER BY TABLE_NAME, ORDINAL_POSITION");
        exec(st, "CREATE SCHEMA Sch");
        exec(st, "CREATE SEQUENCE Sch.Seq");
        exec(st, "SELECT NEXT VALUE FOR sch.seq");
        exec(st, "SELECT NEXT VALUE FOR SCH.SEQ");
        exec(st, "DROP SCHEMA sch CASCADE");
        exec(st, "DROP TABLE toast");
        exec(st, "DROP TABLE TOAST");
        exec(st, "SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_TYPE = 'BASE TABLE'");
    }

    static void dbsettings() throws Exception {
        Connection c = open("mem:defaults");
        Statement st = c.createStatement();
        exec(st, DB_SETTINGS);
        identifiers(c);
        c.close();

        int n = 0;
        for (String settings : new String[] { "", ";DATABASE_TO_UPPER=FALSE", ";DATABASE_TO_LOWER=TRUE",
                ";DATABASE_TO_LOWER=FALSE;DATABASE_TO_UPPER=TRUE", ";DATABASE_TO_UPPER=FALSE;CASE_INSENSITIVE_IDENTIFIERS=TRUE",
                ";CASE_INSENSITIVE_IDENTIFIERS=TRUE", ";DATABASE_TO_LOWER=TRUE;CASE_INSENSITIVE_IDENTIFIERS=TRUE" }) {
            c = open("mem:case" + n++ + settings);
            if (c != null) {
                caseProbe(c);
                c.close();
            }
        }
        // conflicting and malformed values
        close(open("mem:both;DATABASE_TO_LOWER=TRUE;DATABASE_TO_UPPER=TRUE"));
        c = open("mem:lowerwins;DATABASE_TO_LOWER=TRUE;DROP_RESTRICT=no");
        if (c != null) {
            exec(c.createStatement(), DB_SETTINGS);
            c.close();
        }
        close(open("mem:badbool;DROP_RESTRICT=maybe"));
        close(open("mem:badint;MAX_QUERY_TIMEOUT=ten"));
        c = open("mem:hexint;MAX_QUERY_TIMEOUT=0x10;DATABASE_TO_UPPER=False");
        if (c != null) {
            exec(c.createStatement(), DB_SETTINGS);
            c.close();
        }

        // DEFAULT_ESCAPE
        for (String settings : new String[] { "", ";DEFAULT_ESCAPE=!", ";DEFAULT_ESCAPE=", ";DEFAULT_ESCAPE=ab" }) {
            c = open("mem:escape" + n++ + settings);
            if (c != null) {
                st = c.createStatement();
                exec(st, "SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'DEFAULT_ESCAPE'");
                metaValue("getSearchStringEscape", c.getMetaData()::getSearchStringEscape);
                exec(st, "SELECT 'a%' LIKE 'a!%', 'ab' LIKE 'a!%', 'a%' LIKE 'a\\%', 'ab' LIKE 'a\\%', "
                        + "'a!' LIKE 'a!', 'a\\' LIKE 'a\\', 'a%' LIKE 'a#%' ESCAPE '#'");
                exec(st, "SELECT 'Ab' ILIKE 'a!_', 'Ab' ILIKE 'a\\_', REGEXP_LIKE('a', 'a')");
                c.close();
            }
        }

        // DROP_RESTRICT
        for (String settings : new String[] { "", ";DROP_RESTRICT=FALSE", ";DROP_RESTRICT=TRUE" }) {
            c = open("mem:drop" + n++ + settings);
            if (c != null) {
                st = c.createStatement();
                exec(st, "SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'DROP_RESTRICT'");
                exec(st, "CREATE TABLE A(ID INT, CONSTRAINT PK PRIMARY KEY(ID))");
                exec(st, "CREATE TABLE B(ID INT, CONSTRAINT FK FOREIGN KEY(ID) REFERENCES A(ID))");
                exec(st, "CREATE VIEW V AS SELECT * FROM A");
                exec(st, "CREATE VIEW W AS SELECT * FROM V");
                exec(st, "ALTER TABLE A DROP CONSTRAINT PK");
                exec(st, "DROP VIEW V");
                exec(st, "DROP TABLE A");
                exec(st, "SELECT TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1");
                exec(st, "SELECT CONSTRAINT_NAME FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS "
                        + "WHERE TABLE_SCHEMA = 'PUBLIC' ORDER BY 1");
                exec(st, "CREATE SCHEMA S");
                exec(st, "CREATE TABLE S.T(ID INT)");
                exec(st, "DROP SCHEMA S");
                exec(st, "CREATE DOMAIN D AS INT");
                exec(st, "CREATE TABLE U(X D)");
                exec(st, "DROP DOMAIN D");
                exec(st, "SELECT DATA_TYPE, DOMAIN_NAME FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = 'U'");
                c.close();
            }
        }

        // MAX_QUERY_TIMEOUT
        for (String settings : new String[] { "", ";MAX_QUERY_TIMEOUT=100" }) {
            c = open("mem:timeout" + n++ + settings);
            if (c != null) {
                st = c.createStatement();
                String q = "SELECT SETTING_NAME, SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS "
                        + "WHERE SETTING_NAME IN ('QUERY_TIMEOUT', 'MAX_QUERY_TIMEOUT') ORDER BY 1";
                exec(st, q);
                exec(st, "SET QUERY_TIMEOUT 50");
                exec(st, q);
                exec(st, "SET QUERY_TIMEOUT 500");
                exec(st, q);
                exec(st, "SET QUERY_TIMEOUT 0");
                exec(st, q);
                if (!settings.isEmpty()) {
                    exec(st, "SELECT MAX(RAND()) > 0 FROM SYSTEM_RANGE(1, 100000000)");
                }
                c.close();
            }
        }

        // ZERO_BASED_ENUMS
        for (String settings : new String[] { "", ";ZERO_BASED_ENUMS=TRUE" }) {
            c = open("mem:enums" + n++ + settings);
            if (c != null) {
                st = c.createStatement();
                exec(st, "CREATE TABLE E(ID INT, V ENUM('a', 'b', 'c'))");
                exec(st, "INSERT INTO E VALUES (1, 'a'), (2, 'c')");
                exec(st, "INSERT INTO E VALUES (3, 1)");
                exec(st, "INSERT INTO E VALUES (5, 3)");
                // the client reads ENUM values 1-based whatever the server's setting (SessionRemote.zeroBasedEnums), so the
                // values cross as INT and VARCHAR
                exec(st, "SELECT ID, CAST(V AS INT), CAST(V AS VARCHAR) FROM E ORDER BY ID");
                exec(st, "SELECT VALUE_NAME, VALUE_ORDINAL FROM INFORMATION_SCHEMA.ENUM_VALUES ORDER BY 2");
                exec(st, "SELECT CAST(CAST(2 AS ENUM('x', 'y', 'z')) AS VARCHAR), CAST('y' AS ENUM('x', 'y', 'z')) = 1");
                c.close();
            }
        }

        // DEFAULT_TABLE_ENGINE
        c = open("mem:engine;DEFAULT_TABLE_ENGINE=org.example.NoSuchEngine");
        if (c != null) {
            st = c.createStatement();
            exec(st, "SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'DEFAULT_TABLE_ENGINE'");
            exec(st, "CREATE TABLE T(ID INT)");
            exec(st, "CREATE LOCAL TEMPORARY TABLE L(ID INT)");
            exec(st, "CREATE TABLE M(ID INT) ENGINE \"org.example.Other\"");
            exec(st, "SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = 'PUBLIC'");
            c.close();
        }

        // IGNORE_CATALOGS: a database setting, not a SET
        for (String settings : new String[] { "", ";IGNORE_CATALOGS=TRUE" }) {
            c = open("mem:catalogs" + n++ + settings);
            if (c != null) {
                st = c.createStatement();
                exec(st, "SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'IGNORE_CATALOGS'");
                exec(st, "CREATE TABLE T(ID INT)");
                exec(st, "SELECT * FROM OTHER.PUBLIC.T");
                exec(st, "SET IGNORE_CATALOGS FALSE");
                exec(st, "SELECT * FROM OTHER.PUBLIC.T");
                exec(st, "SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'IGNORE_CATALOGS'");
                c.close();
            }
        }

        // a second connection's database settings are ignored: the open database keeps the first one's
        c = open("mem:second;DB_CLOSE_DELAY=-1");
        Connection c2 = open("mem:second;DATABASE_TO_UPPER=FALSE;DROP_RESTRICT=FALSE;DEFAULT_ESCAPE=!");
        if (c2 != null) {
            exec(c2.createStatement(), DB_SETTINGS);
            exec(c2.createStatement(), "SELECT 'a%' LIKE 'a!%'");
            c2.close();
        }
        c.close();
        out.println("done");
    }

    static void closeQuietly(String step, Connection c) {
        if (c == null) {
            return;
        }
        try {
            out.println(step + " -> closed=" + c.isClosed());
            c.close();
            out.println(step + " close -> ok");
        } catch (SQLException e) {
            error(step + " close", e);
        }
    }

    // SHUTDOWN while another session runs a statement (SessionLocal.suspend, Database.closeAllSessionsExcept): the
    // shutting session waits for the others, up to 2 x LOCK_TIMEOUT, and a statement that is parked in a lock wait is
    // suspended and ends; a throttled statement sleeps on its own connection, not in front of the others.
    static void shutdownwait() throws Exception {
        Connection a = connect("connect a", "./data/sdw", "sa", "sa");
        Connection b = connect("connect b", "./data/sdw", "sa", "sa");
        Connection c = connect("connect c", "./data/sdw", "sa", "sa");
        Statement sa = a.createStatement();
        Statement sb = b.createStatement();
        Statement sc = c.createStatement();
        exec(sa, "CREATE TABLE T(ID INT PRIMARY KEY, V INT)");
        exec(sa, "INSERT INTO T VALUES (1, 1), (2, 2)");
        // b holds row 1, c waits for it (20 s, far longer than the scenario), a shuts the database down
        b.setAutoCommit(false);
        c.setAutoCommit(false);
        exec(sb, "UPDATE T SET V = 10 WHERE ID = 1");
        exec(sc, "SET LOCK_TIMEOUT 20000");
        Waiter w = new Waiter(sc, "UPDATE T SET V = 20 WHERE ID = 1");
        pause();
        long t0 = System.nanoTime();
        exec(sa, "SHUTDOWN");
        long ms = (System.nanoTime() - t0) / 1_000_000;
        out.println("shutdown took " + (ms < 5000 ? "less than 5 s" : ms + " ms"));
        out.println(w.join());
        exec(sc, "SELECT 1");
        exec(sb, "SELECT 1");
        closeQuietly("a", a);
        closeQuietly("b", b);
        closeQuietly("c", c);
        a = connect("reopen", "./data/sdw", "sa", "sa");
        exec(a.createStatement(), "SELECT * FROM T ORDER BY ID");
        // a throttled statement of one session does not hold the others up
        Statement sa2 = a.createStatement();
        b = connect("reopen b", "./data/sdw", "sa", "sa");
        sb = b.createStatement();
        exec(sb, "SET THROTTLE 200");
        w = new Waiter(sb, "SELECT COUNT(*) FROM SYSTEM_RANGE(1, 10000000) T1, SYSTEM_RANGE(1, 10000000) T2");
        pause();
        t0 = System.nanoTime();
        for (int i = 0; i < 5; i++) {
            exec(sa2, "SELECT " + i);
        }
        ms = (System.nanoTime() - t0) / 1_000_000;
        out.println("five statements while the other is throttled took " + (ms < 500 ? "less than 0.5 s" : ms + " ms"));
        sb.cancel();
        out.println(w.join());
        closeQuietly("a", a);
        closeQuietly("b", b);
    }

    // SET EXCLUSIVE (Set.update EXCLUSIVE, Database.setExclusiveSession): the answers, new sessions refused, the
    // other sessions' statements waiting until the database is given back or the session closes, mode 2 closing the
    // others, and the URL option
    static void exclusive() throws Exception {
        String show = "SELECT SETTING_NAME || '=' || SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'EXCLUSIVE'";
        Connection a = connect("connect a", "./data/ex", "sa", "sa");
        Connection b = connect("connect b", "./data/ex", "sa", "sa");
        Statement sa = a.createStatement();
        Statement sb = b.createStatement();
        exec(sa, "CREATE TABLE T(ID INT PRIMARY KEY, V INT)");
        exec(sa, "INSERT INTO T VALUES (1, 1), (2, 2)");
        exec(sa, "CREATE USER U PASSWORD 'u'");
        Connection u = connect("connect u", "./data/ex", "U", "u");
        exec(u.createStatement(), "SET EXCLUSIVE 1");
        exec(u.createStatement(), "SET EXCLUSIVE 0");
        exec(sa, show);
        for (String v : new String[] {"1", "1", "TRUE", "= 1", "TO 2", "3", "-1", "'x'", ""}) {
            exec(sa, "SET EXCLUSIVE " + v);
        }
        exec(sa, "SET EXCLUSIVE 1");
        exec(sa, show);
        connect("connect c refused", "./data/ex", "sa", "sa");
        connect("connect c wrong password", "./data/ex", "sa", "bad");
        // b's statements wait for a, which keeps working
        // b was closed by the `SET EXCLUSIVE TO 2` above (mode 2 closes the other sessions), so these two statements
        // meet a dead connection, not a wait. The client learns it from the first statement that touches the socket;
        // a second thread started at once raced it (the main thread's createStatement answered 90121 when the first
        // statement had already failed, and which of the two statements answered 90121 and which 90067 was the
        // scheduler's: keycloak-rs 1192). The statement object is made first, the first statement settles the
        // connection (a live wait is still seen: the join gives up after 3 s), and only then the second one starts.
        Statement sb2 = sb.getConnection().createStatement();
        Waiter w = new Waiter(sb, "SELECT COUNT(*) FROM T");
        w.thread.join(3000);
        out.println("waiting: " + w.thread.isAlive());
        Waiter w2 = new Waiter(sb2, "INSERT INTO T VALUES (3, 3)");
        pause();
        exec(sa, "SELECT COUNT(*) FROM T");
        exec(sa, "INSERT INTO T VALUES (4, 4)");
        exec(sa, "SET EXCLUSIVE 0");
        out.println(w.join());
        w2.join();
        exec(sa, show);
        exec(sb, "SELECT ID FROM T ORDER BY ID");
        connect("connect c after release", "./data/ex", "sa", "sa");
        // a session that closes gives the database back
        exec(sb, "SET EXCLUSIVE 1");
        close(b);
        exec(sa, show);
        // mode 2 closes the other sessions and rolls their transactions back
        b = connect("connect b again", "./data/ex", "sa", "sa");
        sb = b.createStatement();
        b.setAutoCommit(false);
        exec(sb, "INSERT INTO T VALUES (5, 5)");
        exec(sa, "SET EXCLUSIVE 2");
        exec(sa, "SELECT ID FROM T ORDER BY ID");
        exec(sb, "SELECT 1");
        exec(sa, "SELECT COUNT(*) FROM INFORMATION_SCHEMA.SESSIONS");
        exec(sa, "SET EXCLUSIVE 0");
        closeQuietly("a", a);
        // the URL option
        Connection c = connect("url exclusive", "./data/ex2;EXCLUSIVE=1", "sa", "sa");
        exec(c.createStatement(), show);
        connect("url second", "./data/ex2", "sa", "sa");
        connect("url second exclusive", "./data/ex2;EXCLUSIVE=2", "sa", "sa");
        closeQuietly("c", c);
    }

    // SET THROTTLE, and SHUTDOWN with its variants: the database and every session of it closed, the shutting
    // session answered STATUS_CLOSED; what the closed connections answer afterwards; what a reopen finds
    static void shutdown() throws Exception {
        Connection a = connect("connect a", "./data/sd", "sa", "sa");
        Statement sa = a.createStatement();
        exec(sa, "SET THROTTLE 10");
        exec(sa, "SET THROTTLE -1");
        exec(sa, "SET THROTTLE 0");
        exec(sa, "SET THROTTLE 'x'");
        exec(sa, "CREATE USER U PASSWORD 'u'");
        exec(sa, "CREATE TABLE T(ID INT PRIMARY KEY, NAME VARCHAR)");
        exec(sa, "GRANT SELECT ON T TO U");
        exec(sa, "INSERT INTO T VALUES (1, 'committed')");
        Connection u = connect("connect u", "./data/sd", "U", "u");
        Statement su = u.createStatement();
        exec(su, "SHUTDOWN");
        exec(su, "SHUTDOWN IMMEDIATELY");
        exec(su, "SELECT COUNT(*) FROM T");
        Connection b = connect("connect b", "./data/sd", "sa", "sa");
        b.setAutoCommit(false);
        Statement sb = b.createStatement();
        exec(sb, "INSERT INTO T VALUES (2, 'uncommitted by b')");
        a.setAutoCommit(false);
        exec(sa, "INSERT INTO T VALUES (3, 'committed by the shutdown')");
        exec(sa, "SHUTDOWN");
        exec(sa, "SELECT 1");
        exec(sb, "SELECT 1");
        exec(su, "SELECT 1");
        closeQuietly("a", a);
        closeQuietly("b", b);
        closeQuietly("u", u);

        Connection c = connect("reopen", "./data/sd", "sa", "sa");
        Statement sc = c.createStatement();
        exec(sc, "SELECT * FROM T ORDER BY ID");
        c.setAutoCommit(false);
        exec(sc, "INSERT INTO T VALUES (4, 'lost')");
        exec(sc, "SHUTDOWN IMMEDIATELY");
        closeQuietly("c", c);

        for (String sql : new String[] { "SHUTDOWN COMPACT", "SHUTDOWN DEFRAG", "SHUTDOWN SCRIPT", "SHUTDOWN  immediately" }) {
            c = connect("reopen for " + sql, "./data/sd", "sa", "sa");
            sc = c.createStatement();
            exec(sc, "SELECT * FROM T ORDER BY ID");
            exec(sc, "INSERT INTO T SELECT MAX(ID) + 1, '" + sql + "' FROM T");
            exec(sc, sql);
            closeQuietly("c", c);
        }
        c = connect("reopen at the end", "./data/sd", "sa", "sa");
        sc = c.createStatement();
        exec(sc, "SELECT * FROM T ORDER BY ID");
        exec(sc, "SHUTDOWN COMPACT X");
        exec(sc, "SHUTDOWN IMMEDIATELY COMPACT");
        closeQuietly("c", c);

        // a named memory database is gone after a SHUTDOWN, whatever its DB_CLOSE_DELAY
        Connection m = connect("connect mem:sd", "mem:sd;DB_CLOSE_DELAY=-1", "sa", "");
        Connection m2 = connect("connect mem:sd again", "mem:sd", "sa", "");
        exec(m.createStatement(), "CREATE TABLE M(ID INT)");
        exec(m.createStatement(), "SHUTDOWN");
        exec(m2.createStatement(), "SELECT * FROM M");
        closeQuietly("m", m);
        closeQuietly("m2", m2);
        m = connect("reconnect mem:sd", "mem:sd", "sa", "");
        exec(m.createStatement(), "SELECT * FROM M");
        closeQuietly("m", m);

        // THROTTLE in the URL
        m = connect("connect mem:throttle", "mem:throttle;THROTTLE=5", "sa", "");
        exec(m.createStatement(), "SELECT COUNT(*) FROM SYSTEM_RANGE(1, 1000)");
        closeQuietly("m", m);
        out.println("done");
    }

    // A named in-memory database ends with its last session (DB_CLOSE_DELAY 0 is the default), so reconnecting finds
    // an empty one with default settings; `DB_CLOSE_DELAY=-1` in the first URL (or SET DB_CLOSE_DELAY -1) keeps it
    // until a SET DB_CLOSE_DELAY 0 and the last session's close; a second session keeps it open meanwhile
    static void memreopen() throws Exception {
        Connection c = connect("connect m1", "mem:m1", "sa", "");
        Statement st = c.createStatement();
        exec(st, "CREATE TABLE T(ID INT)");
        exec(st, "SET IGNORECASE TRUE");
        close(c);
        c = connect("reconnect m1", "mem:m1", "sa", "");
        st = c.createStatement();
        exec(st, "SELECT COUNT(*) FROM T");
        exec(st, "SELECT SETTING_VALUE FROM INFORMATION_SCHEMA.SETTINGS WHERE SETTING_NAME = 'IGNORECASE'");
        close(c);
        c = connect("connect m2 keep", "mem:m2;DB_CLOSE_DELAY=-1", "sa", "");
        st = c.createStatement();
        exec(st, "CREATE TABLE T(ID INT)");
        exec(st, "INSERT INTO T VALUES 1");
        close(c);
        c = connect("reconnect m2", "mem:m2", "sa", "");
        st = c.createStatement();
        exec(st, "SELECT COUNT(*) FROM T");
        exec(st, "SET DB_CLOSE_DELAY 0");
        close(c);
        c = connect("reconnect m2 again", "mem:m2", "sa", "");
        st = c.createStatement();
        exec(st, "SELECT COUNT(*) FROM T");
        Connection d = connect("second session", "mem:m2", "sa", "");
        close(c);
        exec(d.createStatement(), "CREATE TABLE U(ID INT)");
        exec(d.createStatement(), "SELECT COUNT(*) FROM U");
        close(d);
        c = connect("reconnect m2 last", "mem:m2", "sa", "");
        exec(c.createStatement(), "SELECT COUNT(*) FROM U");
        close(c);
    }
}
