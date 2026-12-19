//! `TestScriptReader` (H2 2.3.230 `org.h2.test.unit.TestScriptReader`), ported over `command::runscript::ScriptReader`
//! (the statement splitter of `RUNSCRIPT`). `testCommon` is upstream's inputs and expected statements verbatim;
//! `testRandom` is upstream's generator on a `java.util.Random` with upstream's seed (10), the statements it builds
//! being the expected values (as upstream compares). Upstream's `Reader`/`close()` have no counterpart: the reader
//! takes the text.

mod common;

use common::JavaRandom;
use h2database::command::runscript::ScriptReader;

fn statements(text: &str, expected: &[Option<&str>]) -> ScriptReader {
    let mut source = ScriptReader::new(text);
    for e in expected {
        assert_eq!(source.read_statement().as_deref(), *e, "input {text:?}");
    }
    source
}

#[test]
fn test_common() {
    statements("$$;$$;", &[Some("$$;$$"), None]);
    statements(
        "a;';';\";\";--;\n;/*;\n*/;//;\na;",
        &[Some("a"), Some("';'"), Some("\";\""), Some("--;\n"), Some("/*;\n*/"), Some("//;\na"), None],
    );
    statements("/\n$ \n\n $';$$a$$ $\n;'", &[Some("/\n$ \n\n $';$$a$$ $\n;'"), None]);

    let source = statements("//", &[Some("//")]);
    assert!(source.is_inside_remark());
    assert!(!source.is_block_remark());

    // check handling of unclosed block comments
    for s in ["/*xxx", "/*xxx*", "/*xxx* ", "/*xxx/"] {
        let source = statements(s, &[Some(s)]);
        assert!(source.is_block_remark(), "{s}");
    }

    // nested comments
    for s in ["/*/**/SCRIPT;*/", "/* /* */ SCRIPT; */"] {
        let source = statements(s, &[Some(s)]);
        assert!(source.is_block_remark(), "{s}");
    }
}

fn pick<'a>(random: &mut JavaRandom, ch: &[&'a str]) -> &'a str {
    ch[random.next_int(ch.len() as i32) as usize]
}

fn random_statement(random: &mut JavaRandom) -> String {
    let mut buff = String::new();
    let len = random.next_int(5);
    for _ in 0..len {
        match random.next_int(10) {
            0 => {
                let l = random.next_int(4);
                let ch = ["\n", "\r", " ", "*", "a", "0", "$ "];
                for _ in 0..l {
                    buff.push_str(pick(random, &ch));
                }
            }
            1 => {
                buff.push('\'');
                let l = random.next_int(4);
                let ch = [";", "\n", "\r", "--", "//", "/", "-", "*", "/*", "*/", "\"", "$ "];
                for _ in 0..l {
                    buff.push_str(pick(random, &ch));
                }
                buff.push('\'');
            }
            2 => {
                buff.push('"');
                let l = random.next_int(4);
                let ch = [";", "\n", "\r", "--", "//", "/", "-", "*", "/*", "*/", "'", "$"];
                for _ in 0..l {
                    buff.push_str(pick(random, &ch));
                }
                buff.push('"');
            }
            3 => {
                buff.push('-');
                if random.next_boolean() {
                    let ch = ["\n", "\r", "*", "a", " ", "$ "];
                    let l = 1 + random.next_int(4);
                    for _ in 0..l {
                        buff.push_str(pick(random, &ch));
                    }
                } else {
                    buff.push('-');
                    let ch = [";", "-", "//", "/*", "*/", "a", "$"];
                    let l = random.next_int(4);
                    for _ in 0..l {
                        buff.push_str(pick(random, &ch));
                    }
                    buff.push('\n');
                }
            }
            4 => {
                buff.push('/');
                if random.next_boolean() {
                    let ch = ["\n", "\r", "a", " ", "- ", "$ "];
                    let l = 1 + random.next_int(4);
                    for _ in 0..l {
                        buff.push_str(pick(random, &ch));
                    }
                } else {
                    buff.push('*');
                    let ch = [";", "-", "//", "/* ", "--", "\n", "\r", "a", "$"];
                    let l = random.next_int(4);
                    let mut comments = 0;
                    for _ in 0..l {
                        let s = pick(random, &ch);
                        buff.push_str(s);
                        if s == "/* " {
                            comments += 1;
                        }
                    }
                    // `while (comments-- >= 0)`
                    loop {
                        let more = comments >= 0;
                        comments -= 1;
                        if !more {
                            break;
                        }
                        buff.push_str("*/");
                    }
                }
            }
            5 => {
                if !buff.is_empty() {
                    buff.push(' ');
                }
                buff.push('$');
                if random.next_boolean() {
                    let ch = ["\n", "\r", "a", " ", "- ", "/ "];
                    let l = 1 + random.next_int(4);
                    for _ in 0..l {
                        buff.push_str(pick(random, &ch));
                    }
                } else {
                    buff.push('$');
                    let ch = [";", "-", "//", "/* ", "--", "\n", "\r", "a", "$ "];
                    let l = random.next_int(4);
                    for _ in 0..l {
                        buff.push_str(pick(random, &ch));
                    }
                    buff.push_str("$$");
                }
            }
            _ => {}
        }
    }
    buff
}

#[test]
fn test_random() {
    // getSize(1000, 10000): the full size (config.big is not set, so 1000)
    let len = 1000;
    let mut random = JavaRandom::new(10);
    for _ in 0..len {
        let l = random.next_int(10) as usize;
        let mut sql = Vec::new();
        let mut buff = String::new();
        for j in 0..l {
            sql.push(random_statement(&mut random));
            buff.push_str(&sql[j]);
            if j + 1 < l {
                buff.push(';');
            }
        }
        let mut source = ScriptReader::new(&buff);
        for j in 0..l {
            let e = source.read_statement();
            let c = if sql[j].is_empty() && j == l - 1 { None } else { Some(sql[j].as_str()) };
            assert_eq!(c, e.as_deref(), "script {buff:?} statement {j}");
        }
        assert_eq!(None, source.read_statement(), "script {buff:?}");
    }
}
