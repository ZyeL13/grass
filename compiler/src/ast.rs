//! Parser + AST: turns tokens into the shape of a program.
//!
//! v0 grammar (the whole language, for now):
//!
//! ```text
//! program   := "fn" "main" "(" ")" "{" statement+ "}"
//! statement := "print" "(" string ")" [";"]
//! ```
//!
//! That is deliberate, and precise: one function, `main`, with ONE OR
//! MORE `print` statements, each printing any string literal. The
//! earlier docs said "exactly one program" / "only hello.grass
//! compiles", which was wrong — the parser always accepted any string
//! and several prints, and that is the intended behaviour (audit F4:
//! the docs were wrong, not the parser). A compiler that only accepts
//! one fixed string is a party trick, not a compiler; the general
//! shape above costs nothing and is what the codegen loop already
//! implements. Every construct not in this grammar is rejected with a
//! diagnostic that says what was expected, so the compiler never
//! silently accepts a program it cannot compile correctly.

use crate::diag::Diagnostic;
use crate::lexer::{Token, TokenKind};

/// The whole program: exactly one function, `main`.
#[derive(Debug, Clone)]
pub struct Program {
    pub main_fn: FnDef,
}

/// One function definition.
// `line` is kept for diagnostics in later versions; v0 does not read it yet.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct FnDef {
    pub name: String,
    pub body: Vec<Stmt>,
    pub line: usize,
}

/// The only statement v0 has.
// `line` is kept for diagnostics in later versions; v0 does not read it yet.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum Stmt {
    /// `print("...")` — the text is the resolved string value.
    Print { text: String, line: usize },
}

/// A tiny recursive-descent parser over a token slice.
pub struct Parser<'a> {
    file: &'a str,
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> Parser<'a> {
    pub fn new(file: &'a str, tokens: &'a [Token]) -> Self {
        Parser {
            file,
            tokens,
            pos: 0,
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&Token> {
        let t = self.tokens.get(self.pos);
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    /// What the parser saw when it expected something else, for the
    /// error message. `end of file` when there is nothing left.
    fn found_desc(&self) -> String {
        match self.peek() {
            None => "end of file".to_string(),
            Some(t) => match &t.kind {
                TokenKind::Fn => "'fn'".to_string(),
                TokenKind::Print => "'print'".to_string(),
                TokenKind::Ident(s) => format!("identifier '{}'", s),
                TokenKind::Number(s) => format!("number '{}'", s),
                TokenKind::Str(_) => "a string".to_string(),
                TokenKind::LParen => "'('".to_string(),
                TokenKind::RParen => "')'".to_string(),
                TokenKind::LBrace => "'{'".to_string(),
                TokenKind::RBrace => "'}'".to_string(),
                TokenKind::Semi => "';'".to_string(),
            },
        }
    }

    fn err_here(&self, message: impl Into<String>) -> Diagnostic {
        match self.peek() {
            Some(t) => Diagnostic::new(self.file, t.line, t.column, message),
            None => {
                // End of file: point at the last token, or line 1 if
                // the file was empty.
                match self.tokens.last() {
                    Some(t) => Diagnostic::new(self.file, t.line, t.column, message),
                    None => Diagnostic::new(self.file, 1, 1, message),
                }
            }
        }
    }

    /// Consume a token of exactly this kind, or report what was expected.
    fn expect(&mut self, kind: &TokenKind, what: &str) -> Result<Token, Diagnostic> {
        match self.peek() {
            Some(t) if &t.kind == kind => Ok(self.next().unwrap().clone()),
            _ => Err(self.err_here(format!("expected {} but found {}", what, self.found_desc()))),
        }
    }

    /// Parse the whole file. Extra tokens after the program are an error,
    /// not ignored: silently dropping code would be a safety lie.
    pub fn parse_program(&mut self) -> Result<Program, Diagnostic> {
        if self.tokens.is_empty() {
            return Err(Diagnostic::new(
                self.file,
                1,
                1,
                "empty file: v0 expects 'fn main() { print(\"...\") }'",
            ));
        }
        self.expect(&TokenKind::Fn, "'fn'")?;
        let name_tok = match self.next() {
            Some(t) => t.clone(),
            None => return Err(self.err_here("expected a function name after 'fn'")),
        };
        let name = match &name_tok.kind {
            TokenKind::Ident(s) => s.clone(),
            _ => {
                return Err(Diagnostic::new(
                    self.file,
                    name_tok.line,
                    name_tok.column,
                    format!(
                        "expected a function name after 'fn' but found {}",
                        self.found_desc()
                    ),
                ))
            }
        };
        if name != "main" {
            return Err(Diagnostic::new(
                self.file,
                name_tok.line,
                name_tok.column,
                format!(
                    "v0 only supports 'fn main' (found 'fn {}'); other functions are not in v0",
                    name
                ),
            ));
        }
        self.expect(&TokenKind::LParen, "'(' after 'main'")?;
        self.expect(&TokenKind::RParen, "')' after 'main('")?;
        self.expect(&TokenKind::LBrace, "'{' to open the body of 'main'")?;

        let mut body = Vec::new();
        loop {
            match self.peek() {
                Some(t) if t.kind == TokenKind::RBrace => {
                    self.next();
                    break;
                }
                Some(t) if t.kind == TokenKind::Print => {
                    body.push(self.parse_print()?);
                }
                Some(_) => {
                    return Err(self.err_here(format!(
                        "expected 'print(...)' or '}}' inside 'main' but found {} (v0 only supports print)",
                        self.found_desc()
                    )));
                }
                None => {
                    return Err(self.err_here("expected '}' to close 'main' but found end of file"));
                }
            }
        }
        if body.is_empty() {
            return Err(Diagnostic::new(
                self.file,
                1,
                1,
                "'main' is empty: v0 expects at least one print statement",
            ));
        }
        if let Some(t) = self.peek() {
            return Err(Diagnostic::new(
                self.file,
                t.line,
                t.column,
                format!(
                    "unexpected {} after the end of 'main' (v0 supports exactly one function)",
                    self.found_desc()
                ),
            ));
        }
        Ok(Program {
            main_fn: FnDef {
                name,
                body,
                line: name_tok.line,
            },
        })
    }

    fn parse_print(&mut self) -> Result<Stmt, Diagnostic> {
        let print_tok = self.next().unwrap().clone(); // 'print', checked by caller
        self.expect(&TokenKind::LParen, "'(' after 'print'")?;
        let arg = match self.next() {
            Some(t) => t.clone(),
            None => return Err(self.err_here("expected a string after 'print('")),
        };
        let text =
            match &arg.kind {
                TokenKind::Str(s) => s.clone(),
                _ => return Err(Diagnostic::new(
                    self.file,
                    arg.line,
                    arg.column,
                    "print() in v0 takes exactly one string literal, e.g. print(\"Hello, Grass\")",
                )),
            };
        self.expect(&TokenKind::RParen, "')' after the string in print(...)")?;
        // An optional trailing ';' — accepted, never required.
        if let Some(t) = self.peek() {
            if t.kind == TokenKind::Semi {
                self.next();
            }
        }
        Ok(Stmt::Print {
            text,
            line: print_tok.line,
        })
    }
}

/// Parse tokens into a program.
pub fn parse(file: &str, tokens: &[Token]) -> Result<Program, Diagnostic> {
    Parser::new(file, tokens).parse_program()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    fn parse_ok(source: &str) -> Program {
        let tokens = lex("test.grass", source).expect("lex must succeed");
        parse("test.grass", &tokens).expect("parse must succeed")
    }

    fn parse_err(source: &str) -> Diagnostic {
        let tokens = lex("test.grass", source).expect("lex must succeed");
        parse("test.grass", &tokens).expect_err("parse must fail")
    }

    #[test]
    fn parses_hello_world() {
        let prog = parse_ok("fn main() {\n    print(\"Hello, Grass\")\n}\n");
        assert_eq!(prog.main_fn.name, "main");
        assert_eq!(prog.main_fn.body.len(), 1);
        match &prog.main_fn.body[0] {
            Stmt::Print { text, .. } => assert_eq!(text, "Hello, Grass"),
        }
    }

    #[test]
    fn parses_any_string_and_multiple_prints() {
        // Audit F4: this superset is intended behaviour.
        let prog = parse_ok("fn main() { print(\"Hi\") print(\"Bye\"); }");
        assert_eq!(prog.main_fn.body.len(), 2);
    }

    #[test]
    fn rejects_wrong_function_name() {
        let d = parse_err("fn other() { print(\"x\") }");
        assert!(d.message.contains("only supports 'fn main'"), "{d:?}");
    }

    #[test]
    fn rejects_number_argument() {
        let d = parse_err("fn main() { print(42) }");
        assert!(d.message.contains("exactly one string literal"), "{d:?}");
    }

    #[test]
    fn rejects_empty_main() {
        let d = parse_err("fn main() {}");
        assert!(d.message.contains("empty"), "{d:?}");
    }

    #[test]
    fn rejects_code_after_main() {
        let d = parse_err("fn main() { print(\"x\") } print(\"y\")");
        assert!(d.message.contains("after the end of 'main'"), "{d:?}");
    }

    #[test]
    fn rejects_empty_file() {
        let tokens = lex("test.grass", "").expect("lex empty must succeed");
        let d = parse("test.grass", &tokens).expect_err("empty file must fail");
        assert!(d.message.contains("empty file"), "{d:?}");
    }
}
