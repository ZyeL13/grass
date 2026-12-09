//! Lexer: turns source text into tokens.
//!
//! WHY a hand-written lexer: v0 has five token kinds. A generator
//! (logos, etc.) would be a whole dependency for a job a ~150-line
//! loop does clearly, and it would be one more crate to compile on a
//! phone with 4 GB of free RAM.

use crate::diag::Diagnostic;

/// The token kinds v0 understands. Anything else is a lexer error.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    /// The keyword `fn`.
    Fn,
    /// The keyword `print`.
    Print,
    /// An identifier such as `main`. Only `main` is accepted by the
    /// parser in v0, but the lexer does not decide that.
    Ident(String),
    /// A number such as `42`. v0 has no numbers — the lexer still
    /// produces this token so the parser can reject it with a clear
    /// "print() takes a string" error instead of a confusing
    /// "unexpected character" error.
    Number(String),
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
    /// `;` — optional after a statement in v0, accepted for comfort.
    Semi,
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
            ';' => {
                tokens.push(Token {
                    kind: TokenKind::Semi,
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
                // A number. v0 has no numeric values; tokenising it
                // here lets the parser explain that properly.
                let start_col = col;
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    advance!();
                }
                let num: String = chars[start..i].iter().collect();
                tokens.push(Token {
                    kind: TokenKind::Number(num),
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
                    _ => TokenKind::Ident(word),
                };
                tokens.push(Token {
                    kind,
                    line,
                    column: start_col,
                });
            }
            _ => {
                return Err(Diagnostic::new(
                    file,
                    line,
                    col,
                    format!("unexpected character '{}' (v0 only understands identifiers, numbers, string literals, ( ) {{ }} ; and # comments)", c),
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
        let toks = lex("test.grass", "fn main() {\n    print(\"Hello, Grass\")\n}\n").unwrap();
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
    fn numbers_are_tokens_for_the_parser_to_reject() {
        let toks = lex("test.grass", "print(42)").unwrap();
        assert!(matches!(toks[2].kind, TokenKind::Number(_)));
    }
}
