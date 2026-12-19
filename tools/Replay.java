// Replays the JDBC program `ConvertTraceFile` derives from a trace (`Test.java`) against the real H2 2.3.230
// (the jar Keycloak 26.5.3 ships), statement by statement, and prints what every call answered.
//
// Run: java -cp tools/h2-2.3.230.jar tools/Replay.java <Test.java> <database directory> <output file>
//
// The connection URL's `jdbc:h2:file:<path>/keycloakdb` is redirected to `<database directory>/keycloakdb`; its
// settings (TRACE_LEVEL_FILE=3 included) are kept, so the replay writes a trace of its own. A database directory of
// `mem:` replays on the in-memory database `jdbc:h2:mem:keycloakdb` instead (Keycloak's `dev-mem`).
//
// Output, one record per line, `<Test.java line>\t<kind>\t<fields...>` (fields escaped: `\\`, `\t`, `\n`, `\r`;
// SQL NULL is `\N`):
//   R  label:type ...   a result set's columns; followed by one `r` record per row
//   r  value ...        a row, each column as `ResultSet.getString`
//   U  count            an update count
//   B  count,count,...  the update counts of a batch
//   X  true|false       what `Statement.execute` returned (then an R or U record follows)
//   V  value            a scalar a getter returned
//   E  code  message    the SQLException a call threw (errorCode, message)
// The Rust harness (src/tools/trace_replay.rs) reads this format and writes it for h2-rs.
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.sql.*;
import java.util.*;

public class Replay {
    static PrintWriter out;
    static int line;
    static final Map<String, Object> vars = new HashMap<>();
    static String dir;
    // `setAutoCommit(true)` on a connection in a transaction calls `commit()`, which the trace records as a call
    // of its own on the next line: that line is the inner call, not one more commit.
    static String innerCommit;

    static String esc(String s) {
        if (s == null) return "\\N";
        StringBuilder b = new StringBuilder(s.length());
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            switch (c) {
                case '\\': b.append("\\\\"); break;
                case '\t': b.append("\\t"); break;
                case '\n': b.append("\\n"); break;
                case '\r': b.append("\\r"); break;
                default: b.append(c);
            }
        }
        return b.toString();
    }

    static void rec(String kind, String... fields) {
        StringBuilder b = new StringBuilder().append(line).append('\t').append(kind);
        for (String f : fields) b.append('\t').append(f);
        out.println(b);
    }

    static final java.lang.reflect.Field RESULT;
    static final java.lang.reflect.Method RI_COLUMNS, RI_TYPE, RI_ALIAS;
    static {
        try {
            Class<?> rs = Class.forName("org.h2.jdbc.JdbcResultSet"), ri = Class.forName("org.h2.result.ResultInterface");
            RESULT = rs.getDeclaredField("result");
            RESULT.setAccessible(true);
            RI_COLUMNS = ri.getMethod("getVisibleColumnCount");
            RI_TYPE = ri.getMethod("getColumnType", int.class);
            RI_ALIAS = ri.getMethod("getAlias", int.class);
        } catch (ReflectiveOperationException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    static void printResult(ResultSet rs) throws Exception {
        // Not `rs.getMetaData()`: H2 builds that with `getCatalog()`, which runs `CALL DATABASE()` on the connection,
        // a statement the oracle's program ran only where Hibernate asked for result metadata. The same labels and type
        // names are read from the result H2 holds (what JdbcResultSetMetaData itself reads).
        Object result = RESULT.get(rs.unwrap(Class.forName("org.h2.jdbc.JdbcResultSet")));
        int n = (Integer) RI_COLUMNS.invoke(result);
        String[] cols = new String[n];
        for (int i = 0; i < n; i++) {
            Object type = RI_TYPE.invoke(result, i);
            cols[i] = esc(RI_ALIAS.invoke(result, i) + ":" + type.getClass().getMethod("getDeclaredTypeName").invoke(type));
        }
        rec("R", cols);
        while (rs.next()) {
            String[] v = new String[n];
            for (int i = 0; i < n; i++) v[i] = esc(rs.getString(i + 1));
            rec("r", v);
        }
    }

    // ---- the statement language of ConvertTraceFile's Java program ----

    static final class Call {
        String type, var, recv, method;
        List<Object> args = new ArrayList<>();
    }

    static int pos;
    static String src;

    static Object literal() {
        char c = src.charAt(pos);
        if (c == '"') {
            StringBuilder b = new StringBuilder();
            pos++;
            while (true) {
                c = src.charAt(pos++);
                if (c == '"') break;
                if (c == '\\') {
                    c = src.charAt(pos++);
                    switch (c) {
                        case 'n': b.append('\n'); break;
                        case 't': b.append('\t'); break;
                        case 'r': b.append('\r'); break;
                        case 'b': b.append('\b'); break;
                        case 'f': b.append('\f'); break;
                        case '"': b.append('"'); break;
                        case '\'': b.append('\''); break;
                        case '\\': b.append('\\'); break;
                        case 'u': b.append((char) Integer.parseInt(src.substring(pos, pos + 4), 16)); pos += 4; break;
                        default:
                            if (c >= '0' && c <= '7') {
                                int v = c - '0';
                                while (src.charAt(pos) >= '0' && src.charAt(pos) <= '7') v = v * 8 + src.charAt(pos++) - '0';
                                b.append((char) v);
                            } else throw new IllegalStateException("escape " + c + " in " + src);
                    }
                } else b.append(c);
            }
            return b.toString();
        }
        if (src.startsWith("new String[]{", pos)) {
            pos += "new String[]{".length();
            List<String> l = new ArrayList<>();
            while (src.charAt(pos) != '}') {
                l.add((String) literal());
                if (src.charAt(pos) == ',') pos++;
                while (src.charAt(pos) == ' ') pos++;
            }
            pos++;
            return l.toArray(new String[0]);
        }
        int start = pos;
        while (pos < src.length() && ",)".indexOf(src.charAt(pos)) < 0) pos++;
        String t = src.substring(start, pos).trim();
        if (t.equals("null")) return null;
        if (t.equals("true")) return Boolean.TRUE;
        if (t.equals("false")) return Boolean.FALSE;
        if (t.endsWith("L")) return Long.parseLong(t.substring(0, t.length() - 1));
        if (t.matches("-?[0-9]+")) return Integer.parseInt(t);
        // a variable reference (Savepoint, Clob)
        if (!vars.containsKey(t)) throw new IllegalStateException("literal " + t + " in " + src);
        return vars.get(t);
    }

    static Call parse(String s) {
        s = s.trim();
        if (!s.endsWith(");")) return null;
        Call c = new Call();
        int eq = s.indexOf(" = ");
        int paren = s.indexOf('(');
        if (eq > 0 && eq < paren) {
            String[] tv = s.substring(0, eq).split(" ");
            c.type = tv[0];
            c.var = tv[1];
            s = s.substring(eq + 3);
            paren = s.indexOf('(');
        }
        String target = s.substring(0, paren);
        int dot = target.lastIndexOf('.');
        c.recv = target.substring(0, dot);
        c.method = target.substring(dot + 1);
        src = s;
        pos = paren + 1;
        while (src.charAt(pos) != ')') {
            c.args.add(literal());
            while (src.charAt(pos) == ',' || src.charAt(pos) == ' ') pos++;
        }
        return c;
    }

    static String redirect(String url) {
        // jdbc:h2:file:<path>/keycloakdb;settings -> jdbc:h2:file:<dir>/keycloakdb;settings
        int semi = url.indexOf(';');
        String head = semi < 0 ? url : url.substring(0, semi);
        String tail = semi < 0 ? "" : url.substring(semi);
        String name = head.substring(head.lastIndexOf('/') + 1);
        if (dir.equals("mem:")) {
            return "jdbc:h2:mem:" + name + tail;
        }
        return "jdbc:h2:file:" + dir + "/" + name + tail;
    }

    static void run(Call c) throws Exception {
        if (c.recv.equals("DriverManager")) {
            List<Object> a = c.args;
            vars.put(c.var, DriverManager.getConnection(redirect((String) a.get(0)), (String) a.get(1), (String) a.get(2)));
            return;
        }
        Object r = vars.get(c.recv);
        String inner = innerCommit;
        innerCommit = null;
        if (c.recv.equals(inner) && c.method.equals("commit") && c.args.isEmpty()) return;
        if (r instanceof Connection && c.method.equals("setAutoCommit") && Boolean.TRUE.equals(c.args.get(0))
                && !((Connection) r).getAutoCommit()) innerCommit = c.recv;
        // result sets of metadata calls are traced by id without a declaration; their reads change nothing
        if (r == null && c.recv.startsWith("rs")) return;
        if (r == null) throw new IllegalStateException("unknown receiver " + c.recv + " at line " + line);
        String m = c.method;
        List<Object> a = c.args;
        Object result;
        if (r instanceof PreparedStatement && (m.startsWith("set") && a.size() == 2 && a.get(0) instanceof Integer
                && !m.equals("setFetchSize"))) {
            PreparedStatement p = (PreparedStatement) r;
            int i = (Integer) a.get(0);
            Object v = a.get(1);
            switch (m) {
                case "setString": p.setString(i, (String) v); break;
                case "setNString": p.setNString(i, (String) v); break;
                case "setInt": p.setInt(i, (Integer) v); break;
                case "setLong": p.setLong(i, (Long) v); break;
                case "setByte": p.setByte(i, (byte) (int) (Integer) v); break;
                case "setShort": p.setShort(i, (short) (int) (Integer) v); break;
                case "setBoolean": p.setBoolean(i, (Boolean) v); break;
                case "setNull": p.setNull(i, (Integer) v); break;
                case "setClob": p.setClob(i, (Clob) v); break;
                case "setNClob": p.setNClob(i, (NClob) v); break;
                default: throw new IllegalStateException("unsupported " + m + " at line " + line);
            }
            return;
        }
        switch (m) {
            case "executeQuery": {
                ResultSet rs = a.isEmpty() ? ((PreparedStatement) r).executeQuery() : ((Statement) r).executeQuery((String) a.get(0));
                vars.put(c.var, rs);
                printResult(rs);
                return;
            }
            case "executeUpdate": {
                int n = a.isEmpty() ? ((PreparedStatement) r).executeUpdate() : ((Statement) r).executeUpdate((String) a.get(0));
                rec("U", Integer.toString(n));
                return;
            }
            case "execute": {
                Statement st = (Statement) r;
                boolean b = a.isEmpty() ? ((PreparedStatement) r).execute() : st.execute((String) a.get(0));
                rec("X", Boolean.toString(b));
                if (b) printResult(st.getResultSet());
                else rec("U", Integer.toString(st.getUpdateCount()));
                return;
            }
            case "executeBatch": {
                try {
                    int[] counts = ((Statement) r).executeBatch();
                    StringBuilder b = new StringBuilder();
                    for (int x : counts) b.append(b.length() == 0 ? "" : ",").append(x);
                    rec("B", b.toString());
                } catch (BatchUpdateException e) {
                    rec("E", Integer.toString(e.getErrorCode()), esc(e.getMessage()));
                    StringBuilder b = new StringBuilder();
                    for (int x : e.getUpdateCounts()) b.append(b.length() == 0 ? "" : ",").append(x);
                    rec("B", b.toString());
                }
                return;
            }
            case "getUpdateCount": case "getMoreResults": case "getWarnings": case "clearWarnings":
                // derived from the execute call already recorded; still performed for their side effects
                r.getClass().getMethod(m).invoke(r);
                return;
            default:
        }
        if (r instanceof ResultSet || r instanceof ResultSetMetaData) {
            // results were printed in full when the statement ran; reads change nothing
            if (m.equals("close")) ((ResultSet) r).close();
            if (c.var != null && m.equals("getMetaData")) vars.put(c.var, ((ResultSet) r).getMetaData());
            return;
        }
        // everything else by reflection: setters, commit/rollback, savepoints, metadata
        Class<?>[] types = new Class<?>[a.size()];
        Object[] args = a.toArray();
        for (int i = 0; i < args.length; i++) {
            Object v = args[i];
            types[i] = v instanceof Integer ? int.class : v instanceof Long ? long.class : v instanceof Boolean ? boolean.class
                    : v instanceof String[] ? String[].class : v instanceof Savepoint ? Savepoint.class : String.class;
        }
        java.lang.reflect.Method method = findMethod(r, m, types);
        result = method.invoke(r, args);
        if (c.var != null) vars.put(c.var, result);
        if (result instanceof ResultSet) {
            printResult((ResultSet) result);
        } else if (method.getReturnType() != void.class && !(result instanceof Statement) && !(result instanceof Connection)
                && !(result instanceof DatabaseMetaData) && !(result instanceof Savepoint) && !(result instanceof Clob)) {
            String v = String.valueOf(result);
            if (dir != null) v = v.replace(dir, "<dir>");
            rec("V", esc(v));
        }
    }

    static java.lang.reflect.Method findMethod(Object r, String name, Class<?>[] types) throws Exception {
        for (Class<?> k : r.getClass().getInterfaces()) {
            try { return k.getMethod(name, types); } catch (NoSuchMethodException e) { /* next */ }
        }
        for (Class<?> k : new Class<?>[] {PreparedStatement.class, Statement.class, Connection.class, DatabaseMetaData.class, Clob.class, NClob.class}) {
            if (k.isInstance(r)) {
                try { return k.getMethod(name, types); } catch (NoSuchMethodException e) { /* next */ }
            }
        }
        throw new NoSuchMethodException(name + Arrays.toString(types) + " on " + r.getClass());
    }

    public static void main(String[] argv) throws Exception {
        List<String> lines = Files.readAllLines(Paths.get(argv[0]), StandardCharsets.UTF_8);
        dir = argv[1].equals("mem:") ? "mem:" : new File(argv[1]).getAbsolutePath();
        out = new PrintWriter(new BufferedWriter(new OutputStreamWriter(new FileOutputStream(argv[2]), StandardCharsets.UTF_8)));
        Class.forName("org.h2.Driver");
        for (int i = 0; i < lines.size(); i++) {
            line = i + 1;
            Call c = parse(lines.get(i));
            if (c == null || c.recv.equals("Class")) continue;
            try {
                run(c);
            } catch (java.lang.reflect.InvocationTargetException e) {
                Throwable t = e.getCause();
                if (!(t instanceof SQLException)) throw e;
                rec("E", Integer.toString(((SQLException) t).getErrorCode()), esc(t.getMessage()));
            } catch (SQLException e) {
                rec("E", Integer.toString(e.getErrorCode()), esc(e.getMessage()));
            }
        }
        out.close();
    }
}
