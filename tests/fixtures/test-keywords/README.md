Inputs of tests/test_keywords.rs (keycloak-rs 0664), dumped from H2 2.3.230 itself: a Java program loaded upstream's
`org.h2.test.unit.TestKeywords` (compiled by tests/h2_junit.rs's harness against tools/h2-2.3.230.jar) and wrote its
private static fields and `ParserUtil.isKeyword` through reflection.

- `tokens.txt`: `TOKENS`, `<WORD> <IDENTIFIER|KEYWORD|CONTEXT_SENSITIVE_KEYWORD>`, found upstream by scanning the byte
  code of `Parser`, `ParserUtil`, `Token` and `Tokenizer` for upper-case string constants (592 words).
- `reserved.txt`: `ALL_RESEVED_WORDS`, the SQL:1992 to SQL:2016 reserved words (466).
- `sql2003.txt`: `SQL2003_RESERVED_WORDS` (288), `strict.txt`: `STRICT_MODE_NON_KEYWORDS` (3).
- `iskeyword.txt`: the words of the first two files for which `ParserUtil.isKeyword(word, false)` is true (89).
