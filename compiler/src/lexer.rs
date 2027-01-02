//! Lexer: turns source text into tokens.
//!
//! WHY a hand-written lexer: v0 had five token kinds and v0.2 has
//! under thirty. A generator (logos, etc.) would be a whole
//! dependency for a job a ~200-line loop does clearly, and it would
//! be one more crate to compile on a phone with 4 GB of free RAM.

use crate::diag::Diagnostic;

/// The token kinds the language understands. Anything else is a
/// lexer error.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    /// The keyword `fn`.
    Fn,
    /// The keyword `print`.
    Print,
    /// The keyword `if`.
    If,
    /// The keyword `else`.
    Else,
    /// The keyword `while`.
    While,
    /// The keyword `true`.
    True,
    /// The keyword `false`.
    False,
    /// The keyword `let` (v0.4: immutable declaration, `let x = ...`).
    Let,
    /// The keyword `mut` (v0.4: `let mut x = ...` declares a mutable
    /// variable — the same as `x := ...`).
    Mut,
    /// The keyword `len` (v0.5: the builtin `len(x)` — the length of
    /// an array or a string). A keyword, not an identifier, so it can
    /// never be shadowed by a variable or function of the same name.
    Len,
    /// The keyword `for` (v0.8: `for x in a { ... }`).
    For,
    /// The keyword `in` (v0.8).
    In,
    /// The keyword `break` (v0.8).
    Break,
    /// The keyword `continue` (v0.8).
    Continue,
    /// The keyword `push` (v0.8: builtin `push(a, v)` returns a grown copy).
    Push,
    /// The keyword `return` (v0.9).
    Return,
    /// The keyword `has` (v2.1: builtin `has(m, "k")` — is the key
    /// in the map?). A keyword like `len`/`push`, so it can never be
    /// shadowed.
    Has,
    /// The keyword `del` (v2.1: builtin `del(m, "k")` — remove the
    /// entry, returns true/false for whether it existed).
    Del,
    /// JSON builtins (v2.2): keywords like `len`/`has`, so they can
    /// never be shadowed. `json_parse(s)`, `json_stringify(v)`,
    /// `json_kind(v)`, `json_get(v, k)`, `json_at(v, i)`,
    /// `json_len(v)`, `json_has(v, k)`, `json_as_int(v)`,
    /// `json_as_float(v)` (v3.10, CP5), `json_as_string(v)`,
    /// `json_as_bool(v)`, `json_is_null(v)`.
    JsonParse,
    JsonStringify,
    JsonKind,
    JsonGet,
    JsonAt,
    JsonLen,
    JsonHas,
    JsonAsInt,
    JsonAsFloat,
    JsonAsString,
    JsonAsBool,
    JsonIsNull,
    /// HTTP builtins (v2.3): keywords like the JSON builtins.
    /// `http_get(url)`, `http_post_json(url, body)` — HTTPS
    /// only, return a JSON value (see README).
    HttpGet,
    HttpPostJson,
    /// HTTP with custom headers (v2.4):
    /// `http_get_h(url, headers)`,
    /// `http_post_json_h(url, body, headers)` where headers
    /// is a map of strings.
    HttpGetH,
    HttpPostJsonH,
    /// Usable-pack builtins (v2.4): keywords like the JSON
    /// builtins, so they can never be shadowed. `args()`,
    /// `env(name)`, `read_file(path)`, `write_file(path, s)`,
    /// `sleep_ms(n)`, `concat(a, b)`, `contains(a, b)`,
    /// `starts_with(a, b)`, `trim(s)`, `to_int(s)`.
    Args,
    Env,
    ReadFile,
    WriteFile,
    SleepMs,
    Concat,
    Contains,
    StartsWith,
    Trim,
    ToInt,
    /// Usability builtins (v3.2): exit_code / eprint /
    /// now_ms / to_string / split / join / list_dir.
    ExitCode,
    Eprint,
    NowMs,
    ToString,
    Split,
    Join,
    ListDir,
    /// String/path builtins (v3.4): substring / replace /
    /// path_join / file_exists / mkdir / remove_file.
    Substring,
    Replace,
    PathJoin,
    FileExists,
    Mkdir,
    RemoveFile,
    /// Logging/pipe builtins (v3.5): append_file / read_stdin /
    /// format_ms.
    AppendFile,
    ReadStdin,
    FormatMs,
    /// Error-ergonomics builtins (v3.6, CP1): is_error(v),
    /// error_message(v), with_context(v, ctx),
    /// expect_ok(v, ctx) over {"error": "msg"} JSON values.
    IsError,
    ErrorMessage,
    WithContext,
    ExpectOk,
    /// JSON construction builtins (v3.7, CP2): json_obj(),
    /// json_arr(), json_null(), json_from_string(s),
    /// json_from_int(n), json_from_float(x) (v3.10, CP5),
    /// json_from_bool(b), and the
    /// functional json_set(obj, key, val) /
    /// json_push(arr, val) (each returns a shallow copy).
    JsonObj,
    JsonArr,
    JsonNull,
    JsonFromString,
    JsonFromInt,
    JsonFromFloat,
    JsonFromBool,
    JsonSet,
    JsonPush,
    /// json_del(obj, key) (v3.16): functional removal,
    /// returns a shallow copy without the entry.
    JsonDel,
    /// The keyword `import` (v3.8, CP3): `import "lib.grass"`
    /// at the top of a file, local files only.
    Import,
    /// Float conversion builtins (v3.10, CP5): `to_float(n)`
    /// (integer to f64) and `float_to_int(x)` (f64 to integer,
    /// truncating, saturating). Keywords like the other
    /// builtins, so they can never be shadowed.
    ToFloat,
    FloatToInt,
    /// float_to_string(x) (v3.11): shortest-round-trip text,
    /// the same formatting as print.
    FloatToString,
    /// assert(cond, msg) (v3.11, CP6): testing assertion
    /// with source location in the failure diagnostic.
    Assert,
    /// exec(cmd, args) (v3.14): run another program by
    /// argv array, never through a shell. Keyword like
    /// the other builtins, so it can never be shadowed.
    Exec,
    /// clone(x) (v3.16): deep copy of an array, map or
    /// JSON value; sharing inside the value is preserved.
    Clone,
    /// Math builtins (v1.2, section 107): pow/sqrt/log/exp/
    /// floor/ceil/round/abs/min/max/sin/cos/tan/atan2 plus
    /// the constants PI and E. Keywords like the other
    /// builtins, so they can never be shadowed.
    Pow,
    Sqrt,
    Log,
    Exp,
    Floor,
    Ceil,
    Round,
    Abs,
    Min,
    Max,
    Sin,
    Cos,
    Tan,
    Atan2,
    MathPi,
    MathE,
    /// RNG builtins (v1.4, section 112): explicit-seed
    /// deterministic splitmix64. Keywords like the other
    /// builtins, so they can never be shadowed.
    RngSeed,
    RngNext,
    RngRange,
    RngFloat,
    /// An identifier such as `main` or `count`. Only `main` is
    /// accepted as a function name by the parser, but the lexer does
    /// not decide that.
    Ident(String),
    /// An integer literal such as `42` (64-bit).
    Number(String),
    /// A float literal such as `1.5` or `1e3` (v3.10, CP5):
    /// digits with a fraction and/or an exponent. The parser
    /// converts it to f64 and rejects a non-finite result.
    Float(String),
    /// A string literal, with escapes already resolved
    /// (`"Hello"` -> `Hello`). The quotes are not part of the value.
    Str(String),
    /// `(`
    LParen,
    /// `)`
    RParen,
    /// `{`
    LBrace,
    /// `}`
    RBrace,
    /// `[` — opens an array literal (`[1, 2, 3]`) or an index (`a[0]`).
    LBracket,
    /// `]`
    RBracket,
    /// `;` — optional after a statement, accepted for comfort.
    Semi,
    /// `,` — separates parameters and call arguments.
    Comma,
    /// `:` — separates a map key from its value (`{"a": 1}`, v2.1).
    Colon,
    /// `:=` — declares a variable (`x := 40 + 2`).
    ColonEq,
    /// `=` — assigns to an already-declared variable (`x = x + 1`).
    Assign,
    /// `==`
    EqEq,
    /// `!=`
    NotEq,
    /// `<`
    Lt,
    /// `<=`
    LtEq,
    /// `>`
    Gt,
    /// `>=`
    GtEq,
    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `*`
    Star,
    /// `/`
    Slash,
    /// `%` — remainder, as in `i % 3 == 0`.
    Percent,
    /// `=>` — separates a function's signature from its body
    /// (`fn square(x) => x * x`). Only valid there; anywhere else
    /// it is a parser error, not a silent token.
    FatArrow,
    /// `&&` — logical and, short-circuit (v0.8).
    AndAnd,
    /// `||` — logical or, short-circuit (v0.8).
    OrOr,
    /// `.` — qualified module call separator (v3.24):
    /// `lib.double(21)` after `import "lib.grass" as lib`.
    /// Only valid between an alias and a member name in a
    /// call; there is no member access on values. A float
    /// literal still starts with a digit (`0.5`, not `.5`).
    Dot,
}

/// One token plus where it came from, so errors can point at it.
#[derive(Debug, Clone)]
pub struct Token {
    pub kind: TokenKind,
    pub line: usize,
    pub column: usize,
}

/// Split `source` into tokens. On the first problem it stops and returns
/// a single diagnostic — v0 reports one error at a time, clearly, rather
/// than a cascade of guesses.
pub fn lex(file: &str, source: &str) -> Result<Vec<Token>, Diagnostic> {
    let mut tokens = Vec::new();
    // Work on bytes + a char cursor. `chars` is a Vec so indexing is
    // simple; v0 programs are tiny, so this costs nothing.
    let chars: Vec<char> = source.chars().collect();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;

    // Move one char forward, tracking line/column.
    macro_rules! advance {
        () => {{
            if i < chars.len() {
                if chars[i] == '\n' {
                    line += 1;
                    col = 1;
                } else {
                    col += 1;
                }
                i += 1;
            }
        }};
    }

    while i < chars.len() {
        let c = chars[i];
        match c {
            // Whitespace and comments carry no meaning; skip them.
            ' ' | '\t' | '\r' => advance!(),
            '\n' => advance!(),
            '#' => {
                // `#` starts a comment that runs to end of line.
                while i < chars.len() && chars[i] != '\n' {
                    advance!();
                }
            }
            '(' => {
                tokens.push(Token {
                    kind: TokenKind::LParen,
                    line,
                    column: col,
                });
                advance!();
            }
            ')' => {
                tokens.push(Token {
                    kind: TokenKind::RParen,
                    line,
                    column: col,
                });
                advance!();
            }
            '{' => {
                tokens.push(Token {
                    kind: TokenKind::LBrace,
                    line,
                    column: col,
                });
                advance!();
            }
            '}' => {
                tokens.push(Token {
                    kind: TokenKind::RBrace,
                    line,
                    column: col,
                });
                advance!();
            }
            '[' => {
                tokens.push(Token {
                    kind: TokenKind::LBracket,
                    line,
                    column: col,
                });
                advance!();
            }
            ']' => {
                tokens.push(Token {
                    kind: TokenKind::RBracket,
                    line,
                    column: col,
                });
                advance!();
            }
            ';' => {
                tokens.push(Token {
                    kind: TokenKind::Semi,
                    line,
                    column: col,
                });
                advance!();
            }
            ',' => {
                tokens.push(Token {
                    kind: TokenKind::Comma,
                    line,
                    column: col,
                });
                advance!();
            }
            // Two-character operators share one shape: the first char
            // plus an optional `=`. A lone `!` is an error with a
            // hint, not a silent token. A lone `:` is the map
            // key/value separator (v2.1); `:=` still declares.
            ':' | '=' | '!' | '<' | '>' => {
                let start_col = col;
                let next = chars.get(i + 1).copied();
                // (token kind, does it consume the following char?)
                let (kind, two_char) = match (c, next) {
                    (':', Some('=')) => (TokenKind::ColonEq, true),
                    (':', _) => (TokenKind::Colon, false),
                    ('=', Some('=')) => (TokenKind::EqEq, true),
                    ('=', Some('>')) => (TokenKind::FatArrow, true),
                    ('=', _) => (TokenKind::Assign, false),
                    ('!', Some('=')) => (TokenKind::NotEq, true),
                    ('<', Some('=')) => (TokenKind::LtEq, true),
                    ('<', _) => (TokenKind::Lt, false),
                    ('>', Some('=')) => (TokenKind::GtEq, true),
                    ('>', _) => (TokenKind::Gt, false),
                    ('!', _) => {
                        return Err(Diagnostic::new(
                            file,
                            line,
                            col,
                            "unexpected character '!' (v0.2 only has '!=' for not-equal; there is no 'not' operator yet)",
                        ));
                    }
                    _ => unreachable!(),
                };
                tokens.push(Token {
                    kind,
                    line,
                    column: start_col,
                });
                advance!();
                if two_char {
                    advance!(); // consume the `=` or `>` of a two-character operator
                }
            }
            '&' | '|' => {
                let start_col = col;
                if chars.get(i + 1).copied() != Some(c) {
                    return Err(Diagnostic::new(
                        file,
                        line,
                        col,
                        format!("unexpected character '{}' (did you mean '{}{}'?)", c, c, c),
                    ));
                }
                tokens.push(Token {
                    kind: if c == '&' {
                        TokenKind::AndAnd
                    } else {
                        TokenKind::OrOr
                    },
                    line,
                    column: start_col,
                });
                advance!();
                advance!();
            }
            '+' | '-' | '*' | '/' | '%' => {
                let kind = match c {
                    '+' => TokenKind::Plus,
                    '-' => TokenKind::Minus,
                    '*' => TokenKind::Star,
                    '/' => TokenKind::Slash,
                    _ => TokenKind::Percent,
                };
                tokens.push(Token {
                    kind,
                    line,
                    column: col,
                });
                advance!();
            }
            '"' => {
                // A string literal. It must close on the same line:
                // a missing closing quote is the most common typo, and
                // reporting it at the opening quote is the clearest.
                let start_line = line;
                let start_col = col;
                advance!(); // consume the opening quote
                let mut value = String::new();
                let mut closed = false;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch == '"' {
                        closed = true;
                        advance!();
                        break;
                    }
                    if ch == '\n' {
                        break; // unterminated: do not swallow the next lines
                    }
                    if ch == '\0' {
                        // Strings are NUL-terminated at runtime and
                        // map keys compare with strcmp: an embedded
                        // NUL would silently truncate the value and
                        // collide distinct keys (audit F5). Reject
                        // it instead of guessing.
                        return Err(Diagnostic::new(
                            file,
                            line,
                            col,
                            "NUL byte in string literal is not supported (strings and map keys are NUL-terminated; remove the NUL byte)",
                        ));
                    }
                    if ch == '\\' {
                        // Escape sequences. Only four are supported in
                        // v0; anything else is an error, not a guess.
                        advance!();
                        if i >= chars.len() {
                            break;
                        }
                        match chars[i] {
                            '"' => value.push('"'),
                            '\\' => value.push('\\'),
                            'n' => value.push('\n'),
                            't' => value.push('\t'),
                            other => {
                                return Err(Diagnostic::new(
                                    file,
                                    line,
                                    col,
                                    format!(
                                        "unsupported escape sequence '\\{}' in string literal (v0 supports \\\" \\\\ \\n \\t)",
                                        other
                                    ),
                                ));
                            }
                        }
                        advance!();
                        continue;
                    }
                    value.push(ch);
                    advance!();
                }
                if !closed {
                    return Err(Diagnostic::new(
                        file,
                        start_line,
                        start_col,
                        "unterminated string literal: missing closing quote (\")",
                    ));
                }
                tokens.push(Token {
                    kind: TokenKind::Str(value),
                    line: start_line,
                    column: start_col,
                });
            }
            _ if c.is_ascii_digit() => {
                // A number: digits alone are a 64-bit integer;
                // digits with a fraction (`1.5`) and/or an
                // exponent (`1e3`, `1.5e-3`) are an f64 float
                // (v3.10, CP5). The fraction needs a digit after
                // the dot and the exponent a digit after the
                // optional sign: `1.` and `1e+` are clean lexer
                // errors naming the fix, never a guess. A
                // leading `.5` is not a literal (`.` is not a
                // token at all); write `0.5`.
                let start_col = col;
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    advance!();
                }
                let mut is_float = false;
                if i < chars.len() && chars[i] == '.' {
                    if chars.get(i + 1).is_some_and(|d| d.is_ascii_digit()) {
                        is_float = true;
                        advance!(); // '.'
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            advance!();
                        }
                    } else {
                        return Err(Diagnostic::new(
                            file,
                            line,
                            col,
                            "a float literal needs a digit after '.' (write '1.0', not '1.')",
                        ));
                    }
                }
                if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                    // Only an exponent when digits follow the
                    // optional sign; `1else` stays the integer 1
                    // followed by a keyword, as before, while
                    // `1e+` is a malformed float.
                    let mut j = i + 1;
                    if j < chars.len() && (chars[j] == '+' || chars[j] == '-') {
                        j += 1;
                    }
                    if j < chars.len() && chars[j].is_ascii_digit() {
                        is_float = true;
                        while i <= j {
                            advance!();
                        }
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            advance!();
                        }
                    } else if j > i + 1 {
                        return Err(Diagnostic::new(
                            file,
                            line,
                            col,
                            "a float exponent needs a digit after the sign (write '1e3' or '1e-3')",
                        ));
                    }
                }
                let num: String = chars[start..i].iter().collect();
                tokens.push(Token {
                    kind: if is_float {
                        TokenKind::Float(num)
                    } else {
                        TokenKind::Number(num)
                    },
                    line,
                    column: start_col,
                });
            }
            _ if c.is_ascii_alphabetic() || c == '_' => {
                // An identifier or keyword.
                let start_col = col;
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    advance!();
                }
                let word: String = chars[start..i].iter().collect();
                let kind = match word.as_str() {
                    "fn" => TokenKind::Fn,
                    "print" => TokenKind::Print,
                    "if" => TokenKind::If,
                    "else" => TokenKind::Else,
                    "while" => TokenKind::While,
                    "true" => TokenKind::True,
                    "false" => TokenKind::False,
                    "let" => TokenKind::Let,
                    "mut" => TokenKind::Mut,
                    "len" => TokenKind::Len,
                    "for" => TokenKind::For,
                    "in" => TokenKind::In,
                    "break" => TokenKind::Break,
                    "continue" => TokenKind::Continue,
                    "push" => TokenKind::Push,
                    "return" => TokenKind::Return,
                    "has" => TokenKind::Has,
                    "del" => TokenKind::Del,
                    "json_parse" => TokenKind::JsonParse,
                    "json_stringify" => TokenKind::JsonStringify,
                    "json_kind" => TokenKind::JsonKind,
                    "json_get" => TokenKind::JsonGet,
                    "json_at" => TokenKind::JsonAt,
                    "json_len" => TokenKind::JsonLen,
                    "json_has" => TokenKind::JsonHas,
                    "json_as_int" => TokenKind::JsonAsInt,
                    "json_as_float" => TokenKind::JsonAsFloat,
                    "json_as_string" => TokenKind::JsonAsString,
                    "json_as_bool" => TokenKind::JsonAsBool,
                    "json_is_null" => TokenKind::JsonIsNull,
                    "http_get" => TokenKind::HttpGet,
                    "http_post_json" => TokenKind::HttpPostJson,
                    "http_get_h" => TokenKind::HttpGetH,
                    "http_post_json_h" => TokenKind::HttpPostJsonH,
                    "args" => TokenKind::Args,
                    "env" => TokenKind::Env,
                    "read_file" => TokenKind::ReadFile,
                    "write_file" => TokenKind::WriteFile,
                    "sleep_ms" => TokenKind::SleepMs,
                    "concat" => TokenKind::Concat,
                    "contains" => TokenKind::Contains,
                    "starts_with" => TokenKind::StartsWith,
                    "trim" => TokenKind::Trim,
                    "to_int" => TokenKind::ToInt,
                    "exit_code" => TokenKind::ExitCode,
                    "eprint" => TokenKind::Eprint,
                    "now_ms" => TokenKind::NowMs,
                    "to_string" => TokenKind::ToString,
                    "split" => TokenKind::Split,
                    "join" => TokenKind::Join,
                    "list_dir" => TokenKind::ListDir,
                    "substring" => TokenKind::Substring,
                    "replace" => TokenKind::Replace,
                    "path_join" => TokenKind::PathJoin,
                    "file_exists" => TokenKind::FileExists,
                    "mkdir" => TokenKind::Mkdir,
                    "remove_file" => TokenKind::RemoveFile,
                    "append_file" => TokenKind::AppendFile,
                    "read_stdin" => TokenKind::ReadStdin,
                    "format_ms" => TokenKind::FormatMs,
                    "is_error" => TokenKind::IsError,
                    "error_message" => TokenKind::ErrorMessage,
                    "with_context" => TokenKind::WithContext,
                    "expect_ok" => TokenKind::ExpectOk,
                    "json_obj" => TokenKind::JsonObj,
                    "json_arr" => TokenKind::JsonArr,
                    "json_null" => TokenKind::JsonNull,
                    "json_from_string" => TokenKind::JsonFromString,
                    "json_from_int" => TokenKind::JsonFromInt,
                    "json_from_float" => TokenKind::JsonFromFloat,
                    "json_from_bool" => TokenKind::JsonFromBool,
                    "json_set" => TokenKind::JsonSet,
                    "json_push" => TokenKind::JsonPush,
                    "json_del" => TokenKind::JsonDel,
                    "import" => TokenKind::Import,
                    "to_float" => TokenKind::ToFloat,
                    "float_to_int" => TokenKind::FloatToInt,
                    "float_to_string" => TokenKind::FloatToString,
                    "assert" => TokenKind::Assert,
                    "exec" => TokenKind::Exec,
                    "clone" => TokenKind::Clone,
                    "pow" => TokenKind::Pow,
                    "sqrt" => TokenKind::Sqrt,
                    "log" => TokenKind::Log,
                    "exp" => TokenKind::Exp,
                    "floor" => TokenKind::Floor,
                    "ceil" => TokenKind::Ceil,
                    "round" => TokenKind::Round,
                    "abs" => TokenKind::Abs,
                    "min" => TokenKind::Min,
                    "max" => TokenKind::Max,
                    "sin" => TokenKind::Sin,
                    "cos" => TokenKind::Cos,
                    "tan" => TokenKind::Tan,
                    "atan2" => TokenKind::Atan2,
                    "PI" => TokenKind::MathPi,
                    "E" => TokenKind::MathE,
                    "rng_seed" => TokenKind::RngSeed,
                    "rng_next" => TokenKind::RngNext,
                    "rng_range" => TokenKind::RngRange,
                    "rng_float" => TokenKind::RngFloat,
                    _ => TokenKind::Ident(word),
                };
                tokens.push(Token {
                    kind,
                    line,
                    column: start_col,
                });
            }
            '.' => {
                // v3.24: '.' separates a module alias from a
                // member in a qualified call (`lib.double(21)`).
                // It is not a leading-dot float: the parser
                // rejects '.' anywhere else with the fix named.
                tokens.push(Token {
                    kind: TokenKind::Dot,
                    line,
                    column: col,
                });
                advance!();
            }
            _ => {
                return Err(Diagnostic::new(
                    file,
                    line,
                    col,
                    format!("unexpected character '{}' (Grass understands identifiers, numbers, string literals, ( ) {{ }} [ ] ; , : . # comments, and := = == != < <= > >= + - * / % => && ||)", c),
                ));
            }
        }
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexes_hello_world() {
        let toks = lex(
            "test.grass",
            "fn main() {\n    print(\"Hello, Grass\")\n}\n",
        )
        .unwrap();
        let kinds: Vec<_> = toks.iter().map(|t| t.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::Fn,
                TokenKind::Ident("main".to_string()),
                TokenKind::LParen,
                TokenKind::RParen,
                TokenKind::LBrace,
                TokenKind::Print,
                TokenKind::LParen,
                TokenKind::Str("Hello, Grass".to_string()),
                TokenKind::RParen,
                TokenKind::RBrace,
            ]
        );
    }

    #[test]
    fn lexes_escapes() {
        let toks = lex("test.grass", "print(\"a\\n\\t\\\"b\\\\\")").unwrap();
        match &toks[2].kind {
            TokenKind::Str(s) => assert_eq!(s, "a\n\t\"b\\"),
            other => panic!("expected string, got {other:?}"),
        }
    }

    #[test]
    fn lexes_dot_and_contextual_as() {
        // v3.24: '.' is the qualified-call separator and
        // `as` stays an ordinary identifier (contextual,
        // not a keyword), while floats keep their shape.
        let toks = lex(
            "test.grass",
            "import \"lib.grass\" as lib\nfn main() { print(lib.double(1.5)) }",
        )
        .unwrap();
        let kinds: Vec<_> = toks.iter().map(|t| t.kind.clone()).collect();
        assert!(kinds.contains(&TokenKind::Dot), "{kinds:?}");
        assert!(
            kinds.contains(&TokenKind::Ident("as".to_string())),
            "{kinds:?}"
        );
        assert!(
            kinds.contains(&TokenKind::Float("1.5".to_string())),
            "{kinds:?}"
        );
    }

    #[test]
    fn rejects_unterminated_string_at_opening_quote() {
        let d = lex("test.grass", "print(\"Hello)").expect_err("unterminated string must fail");
        assert!(d.message.contains("unterminated string"), "{d:?}");
        assert_eq!((d.line, d.column), (1, 7));
    }

    #[test]
    fn rejects_unsupported_escape() {
        let d = lex("test.grass", "print(\"\\q\")").expect_err("bad escape must fail");
        assert!(d.message.contains("unsupported escape"), "{d:?}");
    }

    #[test]
    fn rejects_unexpected_character() {
        let d = lex("test.grass", "fn main() { print(\"x\") @ }").expect_err("@ must fail");
        assert!(d.message.contains("unexpected character"), "{d:?}");
    }

    #[test]
    fn lexes_v02_operators_and_keywords() {
        let toks = lex(
            "test.grass",
            "x := 1 + 2 * 3\nif x >= 10 { print(x) } else { print(0) }\nwhile x != 0 { x = x - 1 }",
        )
        .unwrap();
        let kinds: Vec<_> = toks.iter().map(|t| t.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::Ident("x".to_string()),
                TokenKind::ColonEq,
                TokenKind::Number("1".to_string()),
                TokenKind::Plus,
                TokenKind::Number("2".to_string()),
                TokenKind::Star,
                TokenKind::Number("3".to_string()),
                TokenKind::If,
                TokenKind::Ident("x".to_string()),
                TokenKind::GtEq,
                TokenKind::Number("10".to_string()),
                TokenKind::LBrace,
                TokenKind::Print,
                TokenKind::LParen,
                TokenKind::Ident("x".to_string()),
                TokenKind::RParen,
                TokenKind::RBrace,
                TokenKind::Else,
                TokenKind::LBrace,
                TokenKind::Print,
                TokenKind::LParen,
                TokenKind::Number("0".to_string()),
                TokenKind::RParen,
                TokenKind::RBrace,
                TokenKind::While,
                TokenKind::Ident("x".to_string()),
                TokenKind::NotEq,
                TokenKind::Number("0".to_string()),
                TokenKind::LBrace,
                TokenKind::Ident("x".to_string()),
                TokenKind::Assign,
                TokenKind::Ident("x".to_string()),
                TokenKind::Minus,
                TokenKind::Number("1".to_string()),
                TokenKind::RBrace,
            ]
        );
    }

    #[test]
    fn lexes_map_colon_and_has_del_keywords() {
        // v2.1: `:` separates map keys from values; `:=` still
        // declares; `has`/`del` are builtin keywords.
        let toks = lex(
            "test.grass",
            "m := {\"a\": 1}\nprint(has(m, \"a\"))\nprint(del(m, \"a\"))",
        )
        .unwrap();
        let kinds: Vec<_> = toks.iter().map(|t| t.kind.clone()).collect();
        assert!(kinds.contains(&TokenKind::ColonEq));
        assert!(kinds.contains(&TokenKind::Colon));
        assert!(kinds.contains(&TokenKind::Has));
        assert!(kinds.contains(&TokenKind::Del));
        // `:=` is one token, never Colon + Assign.
        let toks = lex("test.grass", "x := 1").unwrap();
        assert!(matches!(toks[1].kind, TokenKind::ColonEq));
    }

    #[test]
    fn rejects_lone_bang_with_a_hint() {
        let d = lex("test.grass", "!x").expect_err("lone ! must fail");
        assert!(d.message.contains("only has '!='"), "{d:?}");
    }

    #[test]
    fn lexes_fat_arrow() {
        // `=>` is one token, not `=` then `>`.
        let toks = lex("test.grass", "fn square(x) => x * x").unwrap();
        let kinds: Vec<_> = toks.iter().map(|t| t.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::Fn,
                TokenKind::Ident("square".to_string()),
                TokenKind::LParen,
                TokenKind::Ident("x".to_string()),
                TokenKind::RParen,
                TokenKind::FatArrow,
                TokenKind::Ident("x".to_string()),
                TokenKind::Star,
                TokenKind::Ident("x".to_string()),
            ]
        );
        // `>=` stays one token too, and is different from `=>`.
        let toks = lex("test.grass", "a >= b").unwrap();
        assert!(matches!(toks[1].kind, TokenKind::GtEq));
    }

    #[test]
    fn lexes_let_and_mut_as_keywords() {
        // v0.4: `let` and `mut` are keywords, not identifiers.
        let toks = lex("test.grass", "let x = 1\nlet mut y = 2").unwrap();
        let kinds: Vec<_> = toks.iter().map(|t| t.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::Let,
                TokenKind::Ident("x".to_string()),
                TokenKind::Assign,
                TokenKind::Number("1".to_string()),
                TokenKind::Let,
                TokenKind::Mut,
                TokenKind::Ident("y".to_string()),
                TokenKind::Assign,
                TokenKind::Number("2".to_string()),
            ]
        );
    }

    #[test]
    fn lexes_brackets_and_len_keyword() {
        // v0.5: `[`/`]` are tokens and `len` is a keyword.
        let toks = lex("test.grass", "a := [1, 2]\nprint(len(a))").unwrap();
        let kinds: Vec<_> = toks.iter().map(|t| t.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::Ident("a".to_string()),
                TokenKind::ColonEq,
                TokenKind::LBracket,
                TokenKind::Number("1".to_string()),
                TokenKind::Comma,
                TokenKind::Number("2".to_string()),
                TokenKind::RBracket,
                TokenKind::Print,
                TokenKind::LParen,
                TokenKind::Len,
                TokenKind::LParen,
                TokenKind::Ident("a".to_string()),
                TokenKind::RParen,
                TokenKind::RParen,
            ]
        );
    }

    #[test]
    fn lexes_true_false_and_modulo() {
        // Tokens: b(0) :=(1) true(2) c(3) :=(4) 7(5) %(6) 3(7) ==(8) 1(9).
        let toks = lex("test.grass", "b := true\nc := 7 % 3 == 1").unwrap();
        assert!(matches!(toks[2].kind, TokenKind::True));
        assert!(matches!(toks[6].kind, TokenKind::Percent));
        assert!(matches!(toks[8].kind, TokenKind::EqEq));
    }
}
