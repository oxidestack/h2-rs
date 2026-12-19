/*
 * The Java agent of h2-rs's JUnit harness (docs/upstream-tests.md section 3, items 3 and 4). It rewrites classes as
 * they load, leaving the sources untouched:
 *
 * - every `test*` method of a class under org.h2.test (TestBase, TestDb, TestAll and org.h2.test.utils aside) is
 *   renamed `h2rs$<name>` and replaced by a wrapper that asks Recorder whether to run it, records pass or fail, and
 *   swallows a failure so the class goes on with its next method; a nested `test*` call passes its exception through
 *   to the method that called it. `test()` itself is wrapped too, to record a failure outside any `test*` method.
 * - org.h2.value.Transfer.flush reports each request the client sends over TCP (Recorder.request): a method that
 *   sent none exercised only the client jar (a connection opened by test() and used by the method counts, through
 *   the requests the method sends on it).
 * - org.h2.engine.Engine.createSession throws (Recorder.engineGuard): H2's own engine must never run in the client
 *   JVM, so a class that passes a full jdbc:h2:mem: / jdbc:h2:file: URL fails loudly instead of passing on H2.
 * - the connecting constructor of org.h2.jdbc.JdbcConnection reports each connection it opened (Recorder.opened), so
 *   that the connections a failed method left open are closed when it fails (Recorder.end).
 */
package org.h2rs.junit;

import java.lang.instrument.ClassFileTransformer;
import java.lang.instrument.Instrumentation;
import java.security.ProtectionDomain;
import java.util.ArrayList;
import java.util.List;

import org.objectweb.asm.ClassReader;
import org.objectweb.asm.ClassVisitor;
import org.objectweb.asm.ClassWriter;
import org.objectweb.asm.Label;
import org.objectweb.asm.MethodVisitor;
import org.objectweb.asm.Opcodes;
import org.objectweb.asm.Type;

public final class Agent implements ClassFileTransformer {

    static final String RECORDER = "org/h2rs/junit/Recorder";

    public static void premain(String args, Instrumentation inst) {
        inst.addTransformer(new Agent());
    }

    @Override
    public byte[] transform(ClassLoader loader, String name, Class<?> redefined, ProtectionDomain pd, byte[] bytes) {
        if (name == null) {
            return null;
        }
        try {
            if (name.equals("org/h2/engine/Engine")) {
                return rewrite(bytes, cv -> new EntryHook(cv, "createSession", true));
            }
            if (name.equals("org/h2/jdbc/JdbcConnection")) {
                return rewrite(bytes, ConnectionHook::new);
            }
            if (name.equals("org/h2/value/Transfer")) {
                return rewrite(bytes, cv -> new EntryHook(cv, "flush", false));
            }
            if (isTestClass(name)) {
                return rewrite(bytes, Wrapper::new);
            }
        } catch (Throwable t) {
            System.err.println("h2-rs harness agent: cannot rewrite " + name + ": " + t);
            t.printStackTrace();
        }
        return null;
    }

    static boolean isTestClass(String name) {
        return name.startsWith("org/h2/test/") && !name.startsWith("org/h2/test/utils/")
                && !name.equals("org/h2/test/TestBase") && !name.startsWith("org/h2/test/TestBase$")
                && !name.equals("org/h2/test/TestDb") && !name.startsWith("org/h2/test/TestDb$")
                && !name.startsWith("org/h2/test/TestAll");
    }

    interface Visitors {
        ClassVisitor make(ClassVisitor next);
    }

    static byte[] rewrite(byte[] bytes, Visitors v) {
        ClassReader reader = new ClassReader(bytes);
        ClassWriter writer = new ClassWriter(reader, ClassWriter.COMPUTE_MAXS);
        reader.accept(v.make(writer), 0);
        return writer.toByteArray();
    }

    /** Inserts a call at the entry of one method: the guard (throw) or the request count. */
    static final class EntryHook extends ClassVisitor {
        private final String method;
        private final boolean guard;

        EntryHook(ClassVisitor cv, String method, boolean guard) {
            super(Opcodes.ASM9, cv);
            this.method = method;
            this.guard = guard;
        }

        @Override
        public MethodVisitor visitMethod(int access, String name, String desc, String sig, String[] exc) {
            MethodVisitor mv = super.visitMethod(access, name, desc, sig, exc);
            if (!name.equals(method)) {
                return mv;
            }
            return new MethodVisitor(Opcodes.ASM9, mv) {
                @Override
                public void visitCode() {
                    super.visitCode();
                    if (guard) {
                        // if (Recorder.guardOn()) throw Recorder.engineGuard();
                        Label cont = new Label();
                        super.visitMethodInsn(Opcodes.INVOKESTATIC, RECORDER, "guardOn", "()Z", false);
                        super.visitJumpInsn(Opcodes.IFEQ, cont);
                        super.visitMethodInsn(Opcodes.INVOKESTATIC, RECORDER, "engineGuard",
                                "()Ljava/lang/RuntimeException;", false);
                        super.visitInsn(Opcodes.ATHROW);
                        super.visitLabel(cont);
                        super.visitFrame(Opcodes.F_SAME, 0, null, 0, null);
                    } else {
                        super.visitMethodInsn(Opcodes.INVOKESTATIC, RECORDER, "request", "()V", false);
                    }
                }
            };
        }
    }

    /**
     * Calls Recorder.opened(this) before every return of JdbcConnection's connecting constructor (the one that opens a
     * session from a URL; the copy and embedded-session constructors open none).
     */
    static final class ConnectionHook extends ClassVisitor {
        static final String CONNECTING = "(Ljava/lang/String;Ljava/util/Properties;Ljava/lang/String;Ljava/lang/Object;Z)V";

        ConnectionHook(ClassVisitor cv) {
            super(Opcodes.ASM9, cv);
        }

        @Override
        public MethodVisitor visitMethod(int access, String name, String desc, String sig, String[] exc) {
            MethodVisitor mv = super.visitMethod(access, name, desc, sig, exc);
            if (!name.equals("<init>") || !desc.equals(CONNECTING)) {
                return mv;
            }
            return new MethodVisitor(Opcodes.ASM9, mv) {
                @Override
                public void visitInsn(int opcode) {
                    if (opcode == Opcodes.RETURN) {
                        super.visitVarInsn(Opcodes.ALOAD, 0);
                        super.visitMethodInsn(Opcodes.INVOKESTATIC, RECORDER, "opened", "(Ljava/sql/Connection;)V",
                                false);
                    }
                    super.visitInsn(opcode);
                }
            };
        }
    }

    /** Renames each `test*` method and adds a recording wrapper under its name. */
    static final class Wrapper extends ClassVisitor {
        private String owner;
        private boolean skip;
        private final List<String[]> wrapped = new ArrayList<>();

        Wrapper(ClassVisitor cv) {
            super(Opcodes.ASM9, cv);
        }

        @Override
        public void visit(int version, int access, String name, String sig, String sup, String[] itf) {
            owner = name;
            skip = (access & Opcodes.ACC_INTERFACE) != 0;
            super.visit(version, access, name, sig, sup, itf);
        }

        static boolean isTestMethod(int access, String name) {
            if ((access & (Opcodes.ACC_ABSTRACT | Opcodes.ACC_NATIVE | Opcodes.ACC_BRIDGE
                    | Opcodes.ACC_SYNTHETIC)) != 0) {
                return false;
            }
            return name.startsWith("test");
        }

        @Override
        public MethodVisitor visitMethod(int access, String name, String desc, String sig, String[] exc) {
            if (skip || !isTestMethod(access, name)) {
                return super.visitMethod(access, name, desc, sig, exc);
            }
            wrapped.add(new String[] { Integer.toString(access), name, desc, sig,
                    exc == null ? null : String.join(",", exc) });
            int renamed = (access & ~(Opcodes.ACC_PUBLIC | Opcodes.ACC_PROTECTED)) | Opcodes.ACC_PRIVATE
                    | Opcodes.ACC_SYNTHETIC;
            return super.visitMethod(renamed, "h2rs$" + name, desc, sig, exc);
        }

        @Override
        public void visitEnd() {
            for (String[] w : wrapped) {
                writeWrapper(Integer.parseInt(w[0]), w[1], w[2], w[3], w[4] == null ? null : w[4].split(","));
            }
            super.visitEnd();
        }

        private void writeWrapper(int access, String name, String desc, String sig, String[] exc) {
            MethodVisitor mv = super.visitMethod(access, name, desc, sig, exc);
            boolean isStatic = (access & Opcodes.ACC_STATIC) != 0;
            Type[] args = Type.getArgumentTypes(desc);
            Type ret = Type.getReturnType(desc);
            List<Object> locals = new ArrayList<>();
            int slot = 0;
            if (!isStatic) {
                locals.add(owner);
                slot++;
            }
            for (Type a : args) {
                locals.add(frameType(a));
                slot += a.getSize();
            }
            int tok = slot;
            int res = slot + 1;
            String declaring = owner.substring(owner.lastIndexOf('/') + 1);
            Label run = new Label(), start = new Label(), end = new Label(), handler = new Label(),
                    swallow = new Label();
            mv.visitCode();
            mv.visitTryCatchBlock(start, end, handler, "java/lang/Throwable");
            // int tok = Recorder.begin(declaring, name); if (tok == SKIP) return default;
            mv.visitLdcInsn(declaring);
            // an overload of test() with parameters (TestRunscript.test(boolean)) is recorded as a method of its own,
            // as `test(boolean)`: a failure there no longer ends the class's test() body
            String recorded = name;
            if (name.equals("test") && args.length > 0) {
                StringBuilder b = new StringBuilder("test(");
                for (int i = 0; i < args.length; i++) {
                    String c = args[i].getClassName();
                    b.append(i > 0 ? "," : "").append(c.substring(c.lastIndexOf('.') + 1));
                }
                recorded = b.append(')').toString();
            }
            mv.visitLdcInsn(recorded);
            mv.visitMethodInsn(Opcodes.INVOKESTATIC, RECORDER, "begin", "(Ljava/lang/String;Ljava/lang/String;)I",
                    false);
            mv.visitVarInsn(Opcodes.ISTORE, tok);
            mv.visitVarInsn(Opcodes.ILOAD, tok);
            mv.visitInsn(Opcodes.ICONST_2);
            mv.visitJumpInsn(Opcodes.IF_ICMPNE, run);
            returnDefault(mv, ret);
            mv.visitLabel(run);
            List<Object> withTok = new ArrayList<>(locals);
            withTok.add(Opcodes.INTEGER);
            mv.visitFrame(Opcodes.F_NEW, withTok.size(), withTok.toArray(), 0, new Object[0]);
            // result = h2rs$name(args...)
            mv.visitLabel(start);
            int s = 0;
            if (!isStatic) {
                mv.visitVarInsn(Opcodes.ALOAD, 0);
                s++;
            }
            for (Type a : args) {
                mv.visitVarInsn(a.getOpcode(Opcodes.ILOAD), s);
                s += a.getSize();
            }
            mv.visitMethodInsn(isStatic ? Opcodes.INVOKESTATIC : Opcodes.INVOKESPECIAL, owner, "h2rs$" + name,
                    desc, false);
            mv.visitLabel(end);
            if (ret.getSort() != Type.VOID) {
                mv.visitVarInsn(ret.getOpcode(Opcodes.ISTORE), res);
            }
            // Recorder.end(tok, null); return result;
            mv.visitVarInsn(Opcodes.ILOAD, tok);
            mv.visitInsn(Opcodes.ACONST_NULL);
            mv.visitMethodInsn(Opcodes.INVOKESTATIC, RECORDER, "end", "(ILjava/lang/Throwable;)Z", false);
            mv.visitInsn(Opcodes.POP);
            if (ret.getSort() != Type.VOID) {
                mv.visitVarInsn(ret.getOpcode(Opcodes.ILOAD), res);
            }
            mv.visitInsn(ret.getOpcode(Opcodes.IRETURN));
            // catch (Throwable t) { if (Recorder.end(tok, t)) throw t; return default; }
            mv.visitLabel(handler);
            mv.visitFrame(Opcodes.F_NEW, withTok.size(), withTok.toArray(), 1, new Object[] { "java/lang/Throwable" });
            mv.visitVarInsn(Opcodes.ASTORE, res);
            mv.visitVarInsn(Opcodes.ILOAD, tok);
            mv.visitVarInsn(Opcodes.ALOAD, res);
            mv.visitMethodInsn(Opcodes.INVOKESTATIC, RECORDER, "end", "(ILjava/lang/Throwable;)Z", false);
            mv.visitJumpInsn(Opcodes.IFEQ, swallow);
            mv.visitVarInsn(Opcodes.ALOAD, res);
            mv.visitInsn(Opcodes.ATHROW);
            mv.visitLabel(swallow);
            List<Object> withT = new ArrayList<>(withTok);
            withT.add("java/lang/Throwable");
            mv.visitFrame(Opcodes.F_NEW, withT.size(), withT.toArray(), 0, new Object[0]);
            returnDefault(mv, ret);
            mv.visitMaxs(0, 0);
            mv.visitEnd();
        }

        private static Object frameType(Type t) {
            switch (t.getSort()) {
            case Type.BOOLEAN:
            case Type.BYTE:
            case Type.CHAR:
            case Type.SHORT:
            case Type.INT:
                return Opcodes.INTEGER;
            case Type.LONG:
                return Opcodes.LONG;
            case Type.FLOAT:
                return Opcodes.FLOAT;
            case Type.DOUBLE:
                return Opcodes.DOUBLE;
            case Type.ARRAY:
                return t.getDescriptor();
            default:
                return t.getInternalName();
            }
        }

        private static void returnDefault(MethodVisitor mv, Type ret) {
            switch (ret.getSort()) {
            case Type.VOID:
                mv.visitInsn(Opcodes.RETURN);
                return;
            case Type.LONG:
                mv.visitInsn(Opcodes.LCONST_0);
                break;
            case Type.FLOAT:
                mv.visitInsn(Opcodes.FCONST_0);
                break;
            case Type.DOUBLE:
                mv.visitInsn(Opcodes.DCONST_0);
                break;
            case Type.ARRAY:
            case Type.OBJECT:
                mv.visitInsn(Opcodes.ACONST_NULL);
                break;
            default:
                mv.visitInsn(Opcodes.ICONST_0);
            }
            mv.visitInsn(ret.getOpcode(Opcodes.IRETURN));
        }
    }
}
