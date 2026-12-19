//! Just enough of H2's DDL, as `SYS` stores it (`CREATE CACHED TABLE "PUBLIC"."T"("C" ... , ...)`), to name a
//! table's columns in order. The full SQL parser is not ported.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableDef {
    /// The table's object id; its rows are in `table.<id>`.
    pub id: i32,
    pub schema: String,
    pub name: String,
    /// Column names and their declared types, in column order.
    pub columns: Vec<(String, String)>,
}

impl TableDef {
    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|(c, _)| c == name)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Ident(String),
    Quoted(String),
    Str(String),
    Sym(char),
}

fn tokenize(sql: &str) -> Vec<Token> {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '"' || c == '\'' {
            let mut s = String::new();
            i += 1;
            while i < chars.len() {
                if chars[i] == c {
                    if i + 1 < chars.len() && chars[i + 1] == c {
                        s.push(c);
                        i += 2;
                        continue;
                    }
                    break;
                }
                s.push(chars[i]);
                i += 1;
            }
            i += 1;
            out.push(if c == '"' { Token::Quoted(s) } else { Token::Str(s) });
        } else if c.is_alphanumeric() || c == '_' || c == '$' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '$') {
                i += 1;
            }
            out.push(Token::Ident(chars[start..i].iter().collect()));
        } else {
            out.push(Token::Sym(c));
            i += 1;
        }
    }
    out
}

fn token_text(t: &Token) -> String {
    match t {
        Token::Ident(s) => s.clone(),
        Token::Quoted(s) => format!("\"{}\"", s.replace('"', "\"\"")),
        Token::Str(s) => format!("'{}'", s.replace('\'', "''")),
        Token::Sym(c) => c.to_string(),
    }
}

fn name_of(t: &Token) -> Option<String> {
    match t {
        Token::Quoted(s) => Some(s.clone()),
        Token::Ident(s) => Some(s.to_uppercase()),
        _ => None,
    }
}

/// Parses `CREATE [CACHED|MEMORY] [TEMP...] TABLE [IF NOT EXISTS] schema.name(column defs, constraints)`.
pub fn parse_create_table(id: i32, sql: &str) -> Option<TableDef> {
    let tokens = tokenize(sql);
    let mut i = 0;
    let is_kw = |t: &Token, kw: &str| matches!(t, Token::Ident(s) if s.eq_ignore_ascii_case(kw));
    if !is_kw(tokens.first()?, "CREATE") {
        return None;
    }
    while i < tokens.len() && !is_kw(&tokens[i], "TABLE") {
        if matches!(tokens[i], Token::Sym(_)) {
            return None;
        }
        i += 1;
    }
    i += 1;
    if i + 2 < tokens.len() && is_kw(&tokens[i], "IF") {
        i += 3;
    }
    let first = name_of(tokens.get(i)?)?;
    i += 1;
    let (schema, name) = if tokens.get(i) == Some(&Token::Sym('.')) {
        i += 1;
        let n = name_of(tokens.get(i)?)?;
        i += 1;
        (first, n)
    } else {
        ("PUBLIC".to_string(), first)
    };
    if tokens.get(i) != Some(&Token::Sym('(')) {
        return Some(TableDef { id, schema, name, columns: Vec::new() });
    }
    i += 1;
    let mut columns = Vec::new();
    let mut depth = 0;
    let mut current: Vec<Token> = Vec::new();
    while i < tokens.len() {
        let t = tokens[i].clone();
        i += 1;
        match t {
            Token::Sym('(') => {
                depth += 1;
                current.push(t);
            }
            Token::Sym(')') if depth == 0 => {
                push_column(&mut columns, &current);
                break;
            }
            Token::Sym(')') => {
                depth -= 1;
                current.push(t);
            }
            Token::Sym(',') if depth == 0 => {
                push_column(&mut columns, &current);
                current.clear();
            }
            _ => current.push(t),
        }
    }
    Some(TableDef { id, schema, name, columns })
}

fn push_column(columns: &mut Vec<(String, String)>, def: &[Token]) {
    let Some(first) = def.first() else { return };
    // table constraints start with a keyword, columns with an identifier
    if let Token::Ident(kw) = first {
        let kw = kw.to_uppercase();
        if ["CONSTRAINT", "PRIMARY", "UNIQUE", "FOREIGN", "CHECK"].contains(&kw.as_str()) {
            return;
        }
    }
    let Some(name) = name_of(first) else { return };
    let ty: Vec<String> = def[1..].iter().map(token_text).collect();
    columns.push((name, ty.join(" ")));
}

/// `NullsDistinct` of a unique index (`CREATE UNIQUE [NULLS [NOT|ALL] DISTINCT] INDEX`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NullsDistinct {
    Distinct,
    AllDistinct,
    NotDistinct,
}

/// What an index enforces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexKind {
    /// `CREATE PRIMARY KEY`: unique, effective nulls-not-distinct.
    PrimaryKey,
    Unique(NullsDistinct),
    NonUnique,
}

/// An index as `SYS` stores it (`CREATE [UNIQUE ...] INDEX` / `CREATE PRIMARY KEY s.name ON s.table(columns)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexDef {
    /// The index's object id; its entries are in `index.<id>` (no map for a primary key that delegates to the
    /// row key).
    pub id: i32,
    pub schema: String,
    pub name: String,
    pub table_schema: String,
    pub table: String,
    pub kind: IndexKind,
    pub columns: Vec<String>,
}

impl IndexDef {
    /// `IndexType.getEffectiveNullsDistinct()`: `None` for a non-unique index.
    pub fn effective_nulls_distinct(&self) -> Option<NullsDistinct> {
        match self.kind {
            IndexKind::PrimaryKey => Some(NullsDistinct::NotDistinct),
            IndexKind::Unique(n) => Some(n),
            IndexKind::NonUnique => None,
        }
    }
}

/// Parses the `CREATE ... INDEX` / `CREATE PRIMARY KEY` statements H2 writes to `SYS`.
pub fn parse_create_index(id: i32, sql: &str) -> Option<IndexDef> {
    let tokens = tokenize(sql);
    let is_kw = |t: Option<&Token>, kw: &str| matches!(t, Some(Token::Ident(s)) if s.eq_ignore_ascii_case(kw));
    if !is_kw(tokens.first(), "CREATE") {
        return None;
    }
    let mut i = 1;
    let kind;
    if is_kw(tokens.get(i), "PRIMARY") && is_kw(tokens.get(i + 1), "KEY") {
        kind = IndexKind::PrimaryKey;
        i += 2;
    } else {
        let mut unique = None;
        if is_kw(tokens.get(i), "UNIQUE") {
            i += 1;
            let mut n = NullsDistinct::Distinct;
            if is_kw(tokens.get(i), "NULLS") {
                i += 1;
                if is_kw(tokens.get(i), "NOT") {
                    n = NullsDistinct::NotDistinct;
                    i += 1;
                } else if is_kw(tokens.get(i), "ALL") {
                    n = NullsDistinct::AllDistinct;
                    i += 1;
                }
                if !is_kw(tokens.get(i), "DISTINCT") {
                    return None;
                }
                i += 1;
            }
            unique = Some(n);
        }
        // HASH / SPATIAL variants are not written for Keycloak's schema
        if !is_kw(tokens.get(i), "INDEX") {
            return None;
        }
        i += 1;
        kind = match unique {
            Some(n) => IndexKind::Unique(n),
            None => IndexKind::NonUnique,
        };
    }
    if is_kw(tokens.get(i), "IF") {
        i += 3;
    }
    let qualified = |i: &mut usize| -> Option<(String, String)> {
        let first = name_of(tokens.get(*i)?)?;
        *i += 1;
        if tokens.get(*i) == Some(&Token::Sym('.')) {
            *i += 1;
            let n = name_of(tokens.get(*i)?)?;
            *i += 1;
            Some((first, n))
        } else {
            Some(("PUBLIC".to_string(), first))
        }
    };
    let (schema, name) = qualified(&mut i)?;
    if !is_kw(tokens.get(i), "ON") {
        return None;
    }
    i += 1;
    let (table_schema, table) = qualified(&mut i)?;
    if tokens.get(i) != Some(&Token::Sym('(')) {
        return None;
    }
    i += 1;
    let mut columns = Vec::new();
    let mut expect_name = true;
    while let Some(t) = tokens.get(i) {
        i += 1;
        match t {
            Token::Sym(')') => break,
            Token::Sym(',') => expect_name = true,
            t if expect_name => {
                columns.push(name_of(t)?);
                expect_name = false;
            }
            _ => {}
        }
    }
    Some(IndexDef { id, schema, name, table_schema, table, kind, columns })
}
