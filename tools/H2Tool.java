// Interop helper for h2-rs tests: drives the real H2 2.3.230 (the jar Keycloak 26.5.3 ships).
// Run: java -cp tools/h2-2.3.230.jar tools/H2Tool.java <command> <args>
import java.util.*;
import org.h2.mvstore.*;
import org.h2.mvstore.type.*;

public class H2Tool {
    @SuppressWarnings({"rawtypes", "unchecked"})
    static DataType type(String t) {
        switch (t) {
            case "string": return StringDataType.INSTANCE;
            case "long": return LongDataType.INSTANCE;
            case "bytes": return ByteArrayDataType.INSTANCE;
            default: throw new IllegalArgumentException(t);
        }
    }

    static String str(Object o) {
        if (o instanceof byte[]) {
            StringBuilder sb = new StringBuilder();
            for (byte x : (byte[]) o) sb.append(String.format("%02x", x & 255));
            return sb.toString();
        }
        return String.valueOf(o);
    }

    static String unescape(String s) {
        StringBuilder b = new StringBuilder();
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c == '\\' && i + 1 < s.length()) {
                char d = s.charAt(++i);
                b.append(d == 'n' ? '\n' : d == 't' ? '\t' : d == 'r' ? '\r' : d);
            } else b.append(c);
        }
        return b.toString();
    }

    static String escapeLine(String s) {
        return s.replace("\\", "\\\\").replace("\n", "\\n").replace("\r", "\\r");
    }

    static void futureCreation(MVStore s) throws Exception {
        Object fs = field(s, "fileStore");
        java.lang.reflect.Field ct = null;
        for (Class<?> k = fs.getClass(); ct == null; k = k.getSuperclass()) {
            try { ct = k.getDeclaredField("creationTime"); } catch (NoSuchFieldException e) { /* superclass */ }
        }
        ct.setAccessible(true);
        ct.setLong(fs, System.currentTimeMillis() + 3600_000L);
    }

    static Object field(Object o, String name) throws Exception {
        for (Class<?> k = o.getClass(); k != null; k = k.getSuperclass()) {
            try {
                java.lang.reflect.Field f = k.getDeclaredField(name);
                f.setAccessible(true);
                return f.get(o);
            } catch (NoSuchFieldException e) { /* superclass */ }
        }
        throw new NoSuchFieldException(name);
    }

    // One token as tests/tokenizer.rs prints it: start, kind, content.
    static String describeToken(Object t) throws Exception {
        String k = t.getClass().getSimpleName();
        int start = (Integer) field(t, "start");
        java.lang.reflect.Method type = null;
        for (Class<?> c = t.getClass(); type == null; c = c.getSuperclass()) {
            try { type = c.getDeclaredMethod("tokenType"); } catch (NoSuchMethodException e) { /* superclass */ }
        }
        type.setAccessible(true);
        int tt = (Integer) type.invoke(t);
        String body;
        switch (k) {
            case "IdentifierToken": body = "I " + field(t, "quoted") + " " + field(t, "identifier"); break;
            case "KeywordToken": body = "K " + tt; break;
            case "KeywordOrIdentifierToken": body = "KI " + tt + " " + field(t, "identifier"); break;
            case "IntegerToken": body = "INT " + field(t, "number"); break;
            case "BigintToken": body = "BIGINT " + field(t, "number"); break;
            case "CharacterStringToken": body = "STR " + field(t, "string"); break;
            case "BinaryStringToken": body = "BIN " + org.h2.util.StringUtils.convertBytesToHex((byte[]) field(t, "string")); break;
            case "ValueToken": {
                Object v = field(t, "value");
                body = (v instanceof org.h2.value.ValueNumeric ? "NUMERIC " : "DECFLOAT ") + ((org.h2.value.Value) v).getString();
                break;
            }
            case "ParameterToken": body = "P " + field(t, "index"); break;
            case "EndOfInputToken": body = "END"; break;
            default: body = "? " + k;
        }
        return start + " " + body;
    }

    @SuppressWarnings({"unchecked", "rawtypes"})
    public static void main(String[] a) throws Exception {
        if (a.length == 1 && a[0].equals("-")) {
            // the arguments as NUL-separated UTF-8 on stdin: one statement may exceed Linux's 128 KiB argument limit
            String all = new String(System.in.readAllBytes(), java.nio.charset.StandardCharsets.UTF_8);
            a = all.split("\0", -1);
        }
        switch (a[0]) {
            case "meta": { // print layout and meta maps of a store, read-only
                MVStore s = new MVStore.Builder().fileName(a[1]).readOnly().open();
                for (Map.Entry<String, String> e : new TreeMap<>(s.getLayoutMap()).entrySet())
                    System.out.println("layout " + e.getKey() + " = " + e.getValue());
                for (Map.Entry<String, String> e : new TreeMap<>(s.getMetaMap()).entrySet())
                    System.out.println("meta " + e.getKey() + " = " + e.getValue());
                s.close();
                break;
            }
            case "lzf": { // compress each length-prefixed record of a file with ONE CompressLZF; print hex per line
                java.io.DataInputStream in = new java.io.DataInputStream(new java.io.FileInputStream(a[1]));
                org.h2.compress.CompressLZF lzf = new org.h2.compress.CompressLZF();
                while (in.available() > 0) {
                    byte[] b = new byte[in.readInt()];
                    in.readFully(b);
                    byte[] out = new byte[b.length * 2 + 16];
                    int len = lzf.compress(b, 0, b.length, out, 0);
                    StringBuilder sb = new StringBuilder();
                    for (int i = 0; i < len; i++) sb.append(String.format("%02x", out[i] & 255));
                    System.out.println(sb);
                }
                break;
            }
            case "put": { // put <file> <map> <key> <value>: one String entry written by H2, then close
                MVStore s = new MVStore.Builder().fileName(a[1]).open();
                MVMap<String, String> m = s.openMap(a[2],
                        new MVMap.Builder<String, String>().keyType(StringDataType.INSTANCE).valueType(StringDataType.INSTANCE));
                m.put(a[3], a[4]);
                s.close();
                break;
            }
            case "gen": { // gen <file> <compress> <n> [password]: maps written by H2 for the read tests
                MVStore.Builder b = new MVStore.Builder().fileName(a[1]).autoCommitDisabled();
                int level = Integer.parseInt(a[2]);
                if (level == 1) b.compress();
                if (level == 2) b.compressHigh();
                if (a.length > 4) b.encryptionKey(a[4].toCharArray()); // optional password: an encrypted file
                MVStore s = b.open();
                int n = Integer.parseInt(a[3]);
                MVMap<String, String> strings = s.openMap("strings",
                        new MVMap.Builder<String, String>().keyType(StringDataType.INSTANCE).valueType(StringDataType.INSTANCE));
                MVMap<Long, byte[]> longs = s.openMap("longs",
                        new MVMap.Builder<Long, byte[]>().keyType(LongDataType.INSTANCE).valueType(ByteArrayDataType.INSTANCE));
                for (int i = 0; i < n; i++) {
                    strings.put("key" + i, "value " + i * i + " \u00e9\u4e2d\ud83d\ude00");
                    longs.put((long) i * 7919 - 1000, new byte[] { (byte) i, (byte) (i >> 8), 0, -1 });
                    if (i % 1000 == 999) s.commit();
                }
                s.commit();
                for (int i = 0; i < n; i += 3) strings.remove("key" + i);
                for (int i = 0; i < n; i += 5) longs.put((long) i * 7919 - 1000, new byte[i % 7]);
                s.commit();
                s.close();
                break;
            }
            case "genfixed": { // genfixed <file> <n>: `gen` (no compression) with FileStore.creationTime moved into the
                // future, so every chunk's time is 0 (the byte-identity tests mask only the header's created and fletcher)
                MVStore s = new MVStore.Builder().fileName(a[1]).autoCommitDisabled().open();
                Object fs = field(s, "fileStore");
                java.lang.reflect.Field ct = null;
                for (Class<?> k = fs.getClass(); ct == null; k = k.getSuperclass()) {
                    try { ct = k.getDeclaredField("creationTime"); } catch (NoSuchFieldException e) { /* superclass */ }
                }
                ct.setAccessible(true);
                ct.setLong(fs, System.currentTimeMillis() + 3600_000L);
                int n = Integer.parseInt(a[2]);
                MVMap<String, String> strings = s.openMap("strings",
                        new MVMap.Builder<String, String>().keyType(StringDataType.INSTANCE).valueType(StringDataType.INSTANCE));
                MVMap<Long, byte[]> longs = s.openMap("longs",
                        new MVMap.Builder<Long, byte[]>().keyType(LongDataType.INSTANCE).valueType(ByteArrayDataType.INSTANCE));
                for (int i = 0; i < n; i++) {
                    strings.put("key" + i, "value " + i * i + " \u00e9\u4e2d\ud83d\ude00");
                    longs.put((long) i * 7919 - 1000, new byte[] { (byte) i, (byte) (i >> 8), 0, -1 });
                    if (i % 1000 == 999) s.commit();
                }
                s.commit();
                for (int i = 0; i < n; i += 3) strings.remove("key" + i);
                for (int i = 0; i < n; i += 5) longs.put((long) i * 7919 - 1000, new byte[i % 7]);
                s.commit();
                s.close();
                break;
            }
            case "sqlscript": { // sqlscript <db path without .mv.db> <rows> [future [statement]]: the SQL script of the cadence test
                // (create table, <rows> single-row inserts in autocommit, create index, delete a third, shutdown) through
                // JDBC; with "future" FileStore.creationTime is moved into the future once the database is open
                Class.forName("org.h2.Driver");
                java.sql.Connection c = java.sql.DriverManager.getConnection("jdbc:h2:" + a[1], "sa", "");
                if (a.length > 3 && a[3].equals("future")) {
                    Object session = field(c, "session");
                    Object db = field(session, "database");
                    Object store = field(db, "store");
                    MVStore mv = (MVStore) field(store, "mvStore");
                    futureCreation(mv);
                }
                int n = Integer.parseInt(a[2]);
                java.sql.Statement st = c.createStatement();
                if (a.length > 4) st.execute(a[4]); // an optional statement before the script, e.g. SET MAX_MEMORY_ROWS 2000
                st.execute("CREATE TABLE T(ID INT PRIMARY KEY, NAME VARCHAR(100))");
                for (int i = 0; i < n; i++) st.execute("INSERT INTO T VALUES(" + i + ", 'name " + i + "')");
                st.execute("CREATE INDEX IDX_NAME ON T(NAME)");
                st.execute("DELETE FROM T WHERE MOD(ID, 3) = 0");
                // the SA user's random salt (User.setUserPasswordHash: ThreadLocalRandom), for the test to give h2-rs
                System.out.println("salt=" + str(field(field(field(c, "session"), "user"), "salt")));
                // NullValueDataType keeps Object.hashCode, an identity hash that differs on every JVM run; it is the registry key
                // of the lobRef / index value types (`val:` in the layout map), so the test gives it to h2-rs
                Class<?> nv = Class.forName("org.h2.mvstore.db.NullValueDataType");
                java.lang.reflect.Field inst = nv.getDeclaredField("INSTANCE");
                inst.setAccessible(true);
                System.out.println("nullidentity=" + Integer.toHexString(System.identityHashCode(inst.get(null))));
                st.execute("SHUTDOWN");
                break;
            }
            case "genvar": { // genvar <file> <scenario> <compress>: scenarios of the byte-identity tests (tests/byte_identical.rs),
                // creationTime moved into the future as in genfixed; scenario "reopen" closes and reopens once
                MVStore.Builder b = new MVStore.Builder().fileName(a[1]).autoCommitDisabled();
                int level = Integer.parseInt(a[3]);
                if (level == 1) b.compress();
                if (level == 2) b.compressHigh();
                MVStore s = b.open();
                futureCreation(s);
                MVMap<String, String> m = s.openMap("m",
                        new MVMap.Builder<String, String>().keyType(StringDataType.INSTANCE).valueType(StringDataType.INSTANCE));
                StringBuilder filler = new StringBuilder();
                for (int k = 0; k < 700; k++) filler.append((char) ('a' + k % 26));
                switch (a[2]) {
                case "big": // values of 700 characters: pages split by memory before keysPerPage
                    for (int i = 0; i < 400; i++) {
                        m.put("k" + i, i + filler.toString());
                        if (i % 100 == 99) s.commit();
                    }
                    s.commit();
                    break;
                case "churn": // many chunks, then most entries removed: compaction on close
                    for (int i = 0; i < 3000; i++) {
                        m.put("key" + i, "v" + i);
                        if (i % 300 == 299) s.commit();
                    }
                    s.commit();
                    for (int i = 0; i < 3000; i++) if (i % 10 != 0) m.remove("key" + i);
                    s.commit();
                    break;
                case "reopen": {
                    for (int i = 0; i < 500; i++) {
                        m.put("key" + i, "value " + i);
                        if (i % 100 == 99) s.commit();
                    }
                    s.commit();
                    s.close();
                    s = b.open();
                    futureCreation(s);
                    m = s.openMap("m",
                            new MVMap.Builder<String, String>().keyType(StringDataType.INSTANCE).valueType(StringDataType.INSTANCE));
                    for (int i = 0; i < 500; i += 2) m.remove("key" + i);
                    for (int i = 500; i < 700; i++) m.put("key" + i, "later " + i);
                    s.commit();
                    break;
                }
                default: throw new IllegalArgumentException(a[2]);
                }
                s.close();
                break;
            }
            case "rtgen": { // rtgen <file> <compress> <n>: an R-tree map "rt" (String values) written by H2, then close
                MVStore.Builder b = new MVStore.Builder().fileName(a[1]).autoCommitDisabled();
                int level = Integer.parseInt(a[2]);
                if (level == 1) b.compress();
                if (level == 2) b.compressHigh();
                MVStore s = b.open();
                int n = Integer.parseInt(a[3]);
                org.h2.mvstore.rtree.MVRTreeMap<String> r = s.openMap("rt",
                        new org.h2.mvstore.rtree.MVRTreeMap.Builder<String>().dimensions(2)
                                .valueType(StringDataType.INSTANCE));
                java.util.Random rand = new java.util.Random(7);
                for (int i = 0; i < n; i++) {
                    float x = rand.nextFloat() * 100, y = rand.nextFloat() * 100;
                    float w = rand.nextFloat() * 3, h = i % 5 == 0 ? 0 : rand.nextFloat() * 3;
                    r.add(new org.h2.mvstore.db.SpatialKey(i, x, x + w, y, y + h), "v" + i);
                    if (i % 400 == 399) s.commit();
                }
                s.commit();
                java.util.List<org.h2.mvstore.rtree.Spatial> keys = new java.util.ArrayList<>();
                for (org.h2.mvstore.rtree.Spatial k : r.keySet()) keys.add(k);
                for (org.h2.mvstore.rtree.Spatial k : keys) if (k.getId() % 3 == 0) r.remove(k);
                s.commit();
                s.close();
                break;
            }
            case "rtdump":   // rtdump <file> <map> [rw]: id TAB min0 max0 min1 max1 TAB value, sorted by id, then
            case "rtdumprw": { // the 'intersect' and 'contained' answers of three fixed windows
                MVStore.Builder sb = new MVStore.Builder().fileName(a[1]);
                if (a[0].equals("rtdump")) sb.readOnly();
                MVStore s = sb.open();
                org.h2.mvstore.rtree.MVRTreeMap<String> r = s.openMap(a[2],
                        new org.h2.mvstore.rtree.MVRTreeMap.Builder<String>().dimensions(2)
                                .valueType(StringDataType.INSTANCE));
                TreeMap<Long, String> all = new TreeMap<>();
                for (org.h2.mvstore.rtree.Spatial k : r.keySet()) {
                    all.put(k.getId(), k.getId() + "\t" + k.min(0) + " " + k.max(0) + " " + k.min(1) + " " + k.max(1)
                            + "\t" + r.get(k));
                }
                for (String line : all.values()) System.out.println(line);
                System.out.println("size " + r.size());
                float[][] windows = { { 10, 30, 10, 30 }, { 0, 100, 50, 60 }, { 90, 120, 90, 120 } };
                for (float[] w : windows) {
                    for (int mode = 0; mode < 2; mode++) {
                        java.util.TreeSet<Long> ids = new java.util.TreeSet<>();
                        java.util.Iterator<org.h2.mvstore.rtree.Spatial> it = mode == 0
                                ? r.findIntersectingKeys(new org.h2.mvstore.db.SpatialKey(0, w))
                                : r.findContainedKeys(new org.h2.mvstore.db.SpatialKey(0, w));
                        while (it.hasNext()) ids.add(it.next().getId());
                        System.out.println((mode == 0 ? "intersect " : "contained ") + java.util.Arrays.toString(w)
                                + " " + ids);
                    }
                }
                s.close();
                break;
            }
            case "rtnodes": { // rtnodes <file> <map>: the bounding boxes of every node page (addNodeKeys), then the key
                // ids in tree order (entrySet order), so two files with the same tree shape print the same
                MVStore s = new MVStore.Builder().fileName(a[1]).readOnly().open();
                org.h2.mvstore.rtree.MVRTreeMap<String> r = s.openMap(a[2],
                        new org.h2.mvstore.rtree.MVRTreeMap.Builder<String>().dimensions(2)
                                .valueType(StringDataType.INSTANCE));
                ArrayList<org.h2.mvstore.rtree.Spatial> list = new ArrayList<>();
                r.addNodeKeys(list, r.getRootPage());
                for (org.h2.mvstore.rtree.Spatial k : list)
                    System.out.println("node " + k.min(0) + " " + k.max(0) + " " + k.min(1) + " " + k.max(1));
                StringBuilder ids = new StringBuilder("ids");
                for (org.h2.mvstore.rtree.Spatial k : r.keySet()) ids.append(' ').append(k.getId());
                System.out.println(ids);
                s.close();
                break;
            }
            case "rtadd": { // rtadd <file> <map> <id> <minx> <maxx> <miny> <maxy> <value>: one entry, then close
                MVStore s = new MVStore.Builder().fileName(a[1]).open();
                org.h2.mvstore.rtree.MVRTreeMap<String> r = s.openMap(a[2],
                        new org.h2.mvstore.rtree.MVRTreeMap.Builder<String>().dimensions(2)
                                .valueType(StringDataType.INSTANCE));
                r.add(new org.h2.mvstore.db.SpatialKey(Long.parseLong(a[3]), Float.parseFloat(a[4]),
                        Float.parseFloat(a[5]), Float.parseFloat(a[6]), Float.parseFloat(a[7])), a[8]);
                s.close();
                break;
            }
            case "dump":   // dump <file> <map> <keyType> <valueType> [password]: entries as key TAB value (bytes in hex)
            case "dumprw": { // the same, with the store opened read-write (H2 writes on close)
                MVStore.Builder sb = new MVStore.Builder().fileName(a[1]);
                if (a[0].equals("dump")) sb.readOnly();
                if (a.length > 5) sb.encryptionKey(a[5].toCharArray()); // optional password: an encrypted file
                MVStore s = sb.open();
                MVMap<Object, Object> m = s.openMap(a[2],
                        new MVMap.Builder<Object, Object>().keyType(type(a[3])).valueType(type(a[4])));
                for (Map.Entry<Object, Object> e : m.entrySet())
                    System.out.println(str(e.getKey()) + "\t" + str(e.getValue()));
                s.close();
                break;
            }
            case "sql":   // sql <db path without .mv.db> <user> <password> <query>...: rows as TAB-separated getString
            case "sqlrw": { // the same with the database opened read-write
                String mode = a[0].equals("sql") ? ";ACCESS_MODE_DATA=r" : "";
                try (java.sql.Connection c = java.sql.DriverManager.getConnection(
                        "jdbc:h2:file:" + a[1] + mode, a[2], a[3])) {
                    for (int q = 4; q < a.length; q++) {
                        String query = a[q].startsWith("@") ? new String(java.nio.file.Files.readAllBytes(
                                java.nio.file.Paths.get(a[q].substring(1))), "UTF-8") : a[q];
                        for (String one : query.split("\n")) {
                            if (one.isEmpty()) continue;
                            try (java.sql.ResultSet rs = c.createStatement().executeQuery(one)) {
                                int n = rs.getMetaData().getColumnCount();
                                while (rs.next()) {
                                    StringBuilder sb = new StringBuilder();
                                    for (int i = 1; i <= n; i++) {
                                        if (i > 1) sb.append('\t');
                                        sb.append(rs.getString(i));
                                    }
                                    System.out.println(sb);
                                }
                            }
                        }
                    }
                }
                break;
            }
            case "txgen": { // txgen <file>: committed a=1 b=2 c=3, then an open transaction (b=20, -c, d=4)
                MVStore s = new MVStore.Builder().fileName(a[1]).open();
                org.h2.mvstore.tx.TransactionStore ts = new org.h2.mvstore.tx.TransactionStore(s);
                ts.init();
                org.h2.mvstore.tx.Transaction t1 = ts.begin();
                org.h2.mvstore.tx.TransactionMap<String, String> m1 =
                        t1.openMap("data", StringDataType.INSTANCE, StringDataType.INSTANCE);
                m1.put("a", "1"); m1.put("b", "2"); m1.put("c", "3");
                t1.commit();
                org.h2.mvstore.tx.Transaction t2 = ts.begin();
                org.h2.mvstore.tx.TransactionMap<String, String> m2 =
                        t2.openMap("data", StringDataType.INSTANCE, StringDataType.INSTANCE);
                m2.put("b", "20"); m2.remove("c"); m2.put("d", "4");
                s.commit();
                s.close();
                break;
            }
            case "txdump": { // txdump <file>: open transactions, visible entries, then after endLeftoverTransactions
                MVStore s = new MVStore.Builder().fileName(a[1]).open();
                org.h2.mvstore.tx.TransactionStore ts = new org.h2.mvstore.tx.TransactionStore(s);
                ts.init();
                for (org.h2.mvstore.tx.Transaction t : ts.getOpenTransactions())
                    System.out.println("open " + t.getId() + " " + t.getStatus());
                org.h2.mvstore.tx.Transaction t = ts.begin();
                org.h2.mvstore.tx.TransactionMap<String, String> m =
                        t.openMap("data", StringDataType.INSTANCE, StringDataType.INSTANCE);
                for (Map.Entry<String, String> e : m.entrySet()) System.out.println("before " + e.getKey() + "=" + e.getValue());
                t.commit();
                ts.endLeftoverTransactions();
                t = ts.begin();
                m = t.openMap("data", StringDataType.INSTANCE, StringDataType.INSTANCE);
                for (Map.Entry<String, String> e : m.entrySet()) System.out.println("after " + e.getKey() + "=" + e.getValue());
                System.out.println("raw " + s.openMap("data").size());
                t.commit();
                s.close();
                break;
            }
            case "exec": { // exec <db path without .mv.db> <user> <password> <statement>...: rows, update counts, errors
                try (java.sql.Connection c = java.sql.DriverManager.getConnection("jdbc:h2:file:" + a[1], a[2], a[3])) {
                    for (int q = 4; q < a.length; q++) {
                        if (a[q].startsWith("--SLEEP ")) { // a pause in the session (time-dependent caches)
                            Thread.sleep(Long.parseLong(a[q].substring(8)));
                            continue;
                        }
                        try (java.sql.Statement st = c.createStatement()) {
                            if (st.execute(a[q])) {
                                java.sql.ResultSet rs = st.getResultSet();
                                int n = rs.getMetaData().getColumnCount();
                                while (rs.next()) {
                                    StringBuilder sb = new StringBuilder();
                                    for (int i = 1; i <= n; i++) {
                                        if (i > 1) sb.append('\t');
                                        sb.append(rs.getString(i));
                                    }
                                    System.out.println(sb);
                                }
                            } else {
                                System.out.println("count " + st.getUpdateCount());
                            }
                        } catch (java.sql.SQLException e) {
                            System.out.println("error " + e.getErrorCode());
                        }
                    }
                }
                break;
            }
            case "tokens": { // tokens <file>: H2's Tokenizer over each statement (one per line, escaped \\ \t \n \r)
                java.sql.Connection c = java.sql.DriverManager.getConnection("jdbc:h2:mem:tokens;NON_KEYWORDS=VALUE");
                Object session = ((org.h2.jdbc.JdbcConnection) c).getSession();
                Class<?> tk = Class.forName("org.h2.command.Tokenizer");
                java.lang.reflect.Constructor<?> ctor = tk.getDeclaredConstructors()[0];
                ctor.setAccessible(true);
                java.util.BitSet nonKeywords = (java.util.BitSet) session.getClass().getMethod("getNonKeywords").invoke(session);
                Object tokenizer = ctor.newInstance(session, true, false, nonKeywords);
                java.lang.reflect.Method tokenize = tk.getDeclaredMethod("tokenize", String.class, boolean.class, java.util.BitSet.class);
                tokenize.setAccessible(true);
                for (String line : java.nio.file.Files.readAllLines(java.nio.file.Paths.get(a[1]), java.nio.charset.StandardCharsets.UTF_8)) {
                    String sql = unescape(line);
                    StringBuilder out = new StringBuilder();
                    try {
                        java.util.List<?> tokens = (java.util.List<?>) tokenize.invoke(tokenizer, sql, false, new java.util.BitSet());
                        for (Object t : tokens) out.append(describeToken(t)).append('\t');
                    } catch (java.lang.reflect.InvocationTargetException e) {
                        Throwable x = e.getCause();
                        if (x instanceof org.h2.message.DbException) {
                            java.sql.SQLException q = ((org.h2.message.DbException) x).getSQLException();
                            out.append("E ").append(q.getErrorCode()).append(' ').append(q.getMessage());
                        } else throw e;
                    }
                    System.out.println(escapeLine(out.toString()));
                }
                break;
            }
            case "prepare": { // prepare <file>: prepareStatement each statement (one per line, escaped) on an empty database
                java.sql.Connection c = java.sql.DriverManager.getConnection("jdbc:h2:mem:prepare;NON_KEYWORDS=VALUE");
                for (String line : java.nio.file.Files.readAllLines(java.nio.file.Paths.get(a[1]), java.nio.charset.StandardCharsets.UTF_8)) {
                    try {
                        c.prepareStatement(unescape(line)).close();
                        System.out.println("OK");
                    } catch (java.sql.SQLException e) {
                        System.out.println(escapeLine("E " + e.getErrorCode() + " " + e.getMessage()));
                    }
                }
                break;
            }
            case "getstring": { // getstring <statement>...: on an empty in-memory database, each query's rows with every
                // cell as ResultSet.getString encoded back to UTF-8 in hex, "null", or "error <code>" when getString throws
                java.sql.Connection c = java.sql.DriverManager.getConnection("jdbc:h2:mem:getstring");
                for (int q = 1; q < a.length; q++) {
                    try (java.sql.Statement st = c.createStatement()) {
                        if (!st.execute(a[q])) continue;
                        java.sql.ResultSet rs = st.getResultSet();
                        int n = rs.getMetaData().getColumnCount();
                        while (rs.next()) {
                            StringBuilder sb = new StringBuilder();
                            for (int i = 1; i <= n; i++) {
                                if (i > 1) sb.append('\t');
                                try {
                                    String s = rs.getString(i);
                                    if (s == null) sb.append("null");
                                    else for (byte b : s.getBytes(java.nio.charset.StandardCharsets.UTF_8))
                                        sb.append(String.format("%02x", b));
                                } catch (java.sql.SQLException e) {
                                    sb.append("error ").append(e.getErrorCode());
                                }
                            }
                            System.out.println(sb);
                        }
                    }
                }
                break;
            }
            default: throw new IllegalArgumentException(a[0]);
        }
    }
}
