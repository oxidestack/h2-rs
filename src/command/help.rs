//! `org.h2.command.dml.Help`: `HELP [ anything [...] ]` reads H2's `help.csv` (the `main:res/help.csv` resource,
//! copied verbatim to `src/command/help.csv`).

use std::sync::OnceLock;

const HELP_CSV: &str = include_str!("help.csv");

/// One help topic: the CSV's SECTION, TOPIC, SYNTAX and TEXT columns (EXAMPLE is not read by `Help`).
pub struct Topic {
    pub section: String,
    pub topic: String,
    pub syntax: String,
    pub text: String,
}

/// `Csv.read` with `setLineCommentCharacter('#')`: the first record is the header, a record's fields are quoted
/// with `"` (`""` inside) or run to the next comma.
fn read_csv(input: &str) -> Vec<Vec<String>> {
    let chars: Vec<char> = input.chars().collect();
    let mut records = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        // a line comment, or an empty line
        if chars[i] == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            i += 1;
            continue;
        }
        if chars[i] == '\n' || chars[i] == '\r' {
            i += 1;
            continue;
        }
        let mut fields = Vec::new();
        loop {
            let mut field = String::new();
            if i < chars.len() && chars[i] == '"' {
                i += 1;
                while i < chars.len() {
                    if chars[i] == '"' {
                        if chars.get(i + 1) == Some(&'"') {
                            field.push('"');
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    field.push(chars[i]);
                    i += 1;
                }
            } else {
                while i < chars.len() && chars[i] != ',' && chars[i] != '\n' && chars[i] != '\r' {
                    field.push(chars[i]);
                    i += 1;
                }
            }
            fields.push(field);
            if i < chars.len() && chars[i] == ',' {
                i += 1;
                continue;
            }
            break;
        }
        while i < chars.len() && (chars[i] == '\n' || chars[i] == '\r') {
            i += 1;
        }
        records.push(fields);
    }
    records
}

pub(crate) fn topics() -> &'static Vec<Topic> {
    static TOPICS: OnceLock<Vec<Topic>> = OnceLock::new();
    TOPICS.get_or_init(|| {
        read_csv(HELP_CSV)
            .into_iter()
            .skip(1)
            .filter(|r| r.len() >= 4)
            .map(|mut r| {
                r.truncate(4);
                let text = r.pop().unwrap_or_default();
                let syntax = r.pop().unwrap_or_default();
                let topic = r.pop().unwrap_or_default();
                let section = r.pop().unwrap_or_default();
                Topic { section, topic, syntax, text }
            })
            .collect()
    })
}

/// `Help.stripAnnotationsFromSyntax`.
fn strip_annotations_from_syntax(s: &str) -> String {
    s.replace("@c@ ", "").replace("@h2@ ", "").replace("@c@", "").replace("@h2@", "").trim().to_string()
}

/// `Help.processHelpText`: up to and including the first full stop outside double quotes.
fn process_help_text(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len();
    let mut end = 0;
    while end < len {
        let ch = chars[end];
        if ch == '.' {
            end += 1;
            break;
        }
        if ch == '"' {
            loop {
                end += 1;
                if end >= len || chars[end] == '"' {
                    break;
                }
            }
        }
        end += 1;
    }
    chars[..end.min(len)].iter().collect::<String>().trim().to_string()
}

/// The rows `Help.query` returns for the (upper-case) conditions: SECTION, TOPIC, SYNTAX, TEXT.
pub fn rows(conditions: &[String]) -> Vec<[String; 4]> {
    let mut out = Vec::new();
    for t in topics() {
        let topic = t.topic.trim();
        if conditions.iter().all(|c| topic.contains(c.as_str())) {
            out.push([
                t.section.trim().to_string(),
                topic.to_string(),
                strip_annotations_from_syntax(&t.syntax),
                process_help_text(&t.text),
            ]);
        }
    }
    out
}
