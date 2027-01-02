//! Parser + AST: turns tokens into the shape of a program.
//!
//! Grass grammar (frozen at v1.0; maps added in v2.1.0 and JSON builtins in v2.2.0 —
//! grammar changes since the freeze, hence the minor bumps):
//!
//! ```text
//! program     := import* fn_def+
//! import      := "import" string ["as" ident]  (v3.8, CP3: local file,
//!                functions merged flat; v3.24: with `as`, a namespace —
//!                its functions are reached only as `alias.fn(...)` and
//!                do not enter the flat namespace. `as` is contextual:
//!                it stays an ordinary identifier everywhere else, so
//!                the keyword count does not move)
//! fn_def      := "fn" "main" "(" ")" "{" statement+ "}"
//!              | ["pub"] "fn" ident "(" [ident ("," ident)*] ")"
//!                ("=>" expr | "{" statement* "}")
//!                (v3.27: `pub` is contextual, like `as` — an
//!                ordinary identifier everywhere else, so the
//!                keyword count does not move. A file with no
//!                `pub fn` exports every function (legacy); a
//!                file with any `pub fn` exports only those,
//!                the rest are private to the file. Visibility
//!                is enforced by the loader, main.rs)
//! statement   := declaration | assignment | index_assignment
//!              | if_stmt | while_stmt | for_stmt | "break" | "continue"
//!              | "return" expr | print_stmt
//! declaration := ident ":=" expr | "let" ["mut"] ident "=" expr
//! assignment  := ident "=" expr
//! index_assignment := ident "[" expr "]" "=" expr
//! if_stmt     := "if" expr "{" statement* "}" ["else" ("if" ... | "{" statement* "}")]
//! while_stmt  := "while" expr "{" statement* "}"
//! for_stmt    := "for" ident "in" expr "{" statement* "}"
//! print_stmt  := "print" "(" expr ")" [";"]
//! expr        := if_expr | or_expr
//! or_expr     := and_expr ("||" and_expr)*
//! and_expr    := comparison ("&&" comparison)*
//! if_expr     := "if" expr "{" expr "}" "else" ("if" ... | "{" expr "}")
//! comparison  := additive (("==" | "!=" | "<" | "<=" | ">" | ">=") additive)?
//! additive    := multiplicative (("+" | "-") multiplicative)*
//! multiplicative := unary (("*" | "/" | "%") unary)*
//! unary       := "-" unary | postfix
//! postfix     := primary ("[" expr "]")*
//! primary     := number | string | "true" | "false" | ident | call
//!              | qualified_call  (v3.24: `alias.fn(args)`)
//!              | array_literal | map_literal | "len" "(" expr ")"
//!              | "push" "(" expr "," expr ")"
//!              | "has" "(" expr "," expr ")" | "del" "(" expr "," expr ")"
//!              | "clone" "(" expr ")"  (v3.16: deep copy)
//!              | json_builtin "(" expr ["," expr] ")"
//!              | "(" expr ")"
//! array_literal := "[" [expr ("," expr)*] "]"
//! map_literal := "{" [expr ":" expr ("," expr ":" expr)*] "}"
//! call        := ident "(" [expr ("," expr)*] ")"
//! qualified_call := ident "." ident "(" [expr ("," expr)*] ")"
//! ```
//!
//! A qualified call (v3.24) is the only use of `.`: an alias is
//! not a value, `alias.fn` without `()` is rejected, and there
//! is no member access on values (maps keep `m["k"]`). The
//! loader (main.rs) resolves aliases per file and rewrites
//! qualified calls to ordinary calls on mangled names before
//! typechecking, so later stages see one call shape.
//!
//! Values are 64-bit integers, strings, booleans, arrays (v0.5:
//! `[1, 2, 3]`, indexed with `a[0]`, measured with the builtin
//! `len(a)`; elements of a mutable array can be assigned with
//! `a[0] = ...`), and maps (v2.1: `{"a": 1}`, string keys,
//! homogeneous values, `m["a"]` reads, `m["a"] = v` inserts or
//! updates, `has(m, "a")` / `del(m, "a")` builtins, `for k in m`
//! walks keys in insertion order; `{}` is the empty map, its value
//! type inferred from use like `[]`). `if` is both a statement and an expression;
//! `else if` chains work in both forms. Functions are untyped: no
//! annotations on parameters or return values — the typechecker
//! infers them (see types.rs). A function's body is one expression
//! after `=>`; only `main` has a block body. Functions may be
//! defined before or after `main`, and may call each other,
//! including recursively.
//!
//! Variables are immutable by default (v0.4): `let x = ...` declares
//! a variable that cannot be assigned to afterwards — including its
//! elements, if it holds an array. `let mut x = ...` declares a
//! mutable one, and `x := ...` is the shorthand for it (option A,
//! decided 10 Dec 2026 — `:=` stays, and keeps its meaning as one of
//! Grass's three visual keepers). Assigning to an immutable variable
//! is a compile error. Every AST node carries `line` and `column`,
//! so diagnostics point at the exact token. What v0.5 deliberately
//! does NOT have: `&&`/`||`, `break`, string comparison, array
//! comparison, string indexing, `push`, type annotations,
//! block-bodied functions, or `main:` as an entry point
//! (`fn main()` stays). Every construct not in this grammar is
//! rejected with a diagnostic that says what was expected, so the
//! compiler never silently accepts a program it cannot compile
//! correctly.

use crate::diag::Diagnostic;
use crate::lexer::{Token, TokenKind};

/// The whole program: `main` plus zero or more functions.
#[derive(Debug, Clone)]
pub struct Program {
    /// Every function except `main`, in definition order.
    pub functions: Vec<FnDef>,
    pub main_fn: FnDef,
    /// `import "..."` lines (v3.8, CP3), in source order.
    /// The loader in main.rs resolves and merges them; the
    /// parser only records them.
    pub imports: Vec<Import>,
}

/// One `import "path.grass"` line (v3.8, CP3), optionally
/// namespaced (v3.24): `import "lib.grass" as lib` binds the
/// alias `lib` in this file only; the module's functions are
/// then reachable only as `lib.fn(...)`.
#[derive(Debug, Clone)]
pub struct Import {
    pub path: String,
    pub line: usize,
    pub column: usize,
    /// The `as <alias>` name, when present (v3.24).
    pub alias: Option<String>,
    /// Where the alias name sits, for collision diagnostics.
    pub alias_line: usize,
    pub alias_column: usize,
}

/// (functions, main if entry, imports) from one file.
type TopLevel = (Vec<FnDef>, Option<FnDef>, Vec<Import>);

/// A parsed module file (imported, so no `main`): its
/// functions plus its own imports.
#[derive(Debug, Clone)]
pub struct Module {
    pub functions: Vec<FnDef>,
    pub imports: Vec<Import>,
}

/// A function body: a block of statements (`main` only) or one
/// expression after `=>` (every other function).
#[derive(Debug, Clone)]
pub enum FnBody {
    Block(Vec<Stmt>),
    Expr(Expr),
}

/// One function definition. `line`/`column` point at the function
/// name, for diagnostics (the typechecker uses them for its internal
/// errors about a function's body).
#[derive(Debug, Clone)]
pub struct FnDef {
    pub name: String,
    /// The name diagnostics show (v3.24): the source name,
    /// even when `name` itself is a loader-mangled module
    /// name (`grass.mod.<n>.<name>`, a shape no user
    /// identifier can spell, since identifiers have no `.`).
    pub display_name: String,
    /// Parameter names, in order. Empty for `main`.
    pub params: Vec<String>,
    pub body: FnBody,
    /// Written `pub fn` (v3.27): exported from its file.
    /// Whether a non-`pub` function is exported too depends
    /// on the file (legacy files export everything); the
    /// loader decides, see main.rs `is_exported`.
    pub is_pub: bool,
    pub line: usize,
    pub column: usize,
    /// Source file this function came from (v3.8, CP3), so
    /// type diagnostics name the imported file, not the
    /// entry file.
    pub file: String,
}

/// A binary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

/// A unary operator. v0.2 has exactly one: numeric negation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
}

/// A JSON builtin (v2.2). Keywords, parsed here rather than as
/// calls, like `len`/`has`/`del` — they can never be shadowed.
/// One dynamic JSON value type; see README for the API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JsonOp {
    Parse,
    Stringify,
    Kind,
    Get,
    At,
    Len,
    Has,
    AsInt,
    AsFloat,
    AsString,
    AsBool,
    IsNull,
    /// Error ergonomics (v3.6, CP1) over {"error": "msg"}
    /// values; JSON ops because the value they consume and
    /// (for with_context/expect_ok) return is a JSON tree.
    IsError,
    ErrorMessage,
    WithContext,
    ExpectOk,
    /// JSON construction (v3.7, CP2): empty/leaf constructors
    /// plus functional json_set/json_push, which return a
    /// shallow copy of the base (aliases never see the
    /// change, cycles cannot form). See README.
    Obj,
    Arr,
    Null,
    FromString,
    FromInt,
    FromFloat,
    FromBool,
    Set,
    Push,
    /// json_del(obj, key) (v3.16): functional removal —
    /// a shallow copy without the entry (missing key is
    /// still a copy, never an error), like json_set.
    Del,
}

impl JsonOp {
    pub fn name(&self) -> &'static str {
        match self {
            JsonOp::Parse => "json_parse",
            JsonOp::Stringify => "json_stringify",
            JsonOp::Kind => "json_kind",
            JsonOp::Get => "json_get",
            JsonOp::At => "json_at",
            JsonOp::Len => "json_len",
            JsonOp::Has => "json_has",
            JsonOp::AsInt => "json_as_int",
            JsonOp::AsFloat => "json_as_float",
            JsonOp::AsString => "json_as_string",
            JsonOp::AsBool => "json_as_bool",
            JsonOp::IsNull => "json_is_null",
            JsonOp::IsError => "is_error",
            JsonOp::ErrorMessage => "error_message",
            JsonOp::WithContext => "with_context",
            JsonOp::ExpectOk => "expect_ok",
            JsonOp::Obj => "json_obj",
            JsonOp::Arr => "json_arr",
            JsonOp::Null => "json_null",
            JsonOp::FromString => "json_from_string",
            JsonOp::FromInt => "json_from_int",
            JsonOp::FromFloat => "json_from_float",
            JsonOp::FromBool => "json_from_bool",
            JsonOp::Set => "json_set",
            JsonOp::Push => "json_push",
            JsonOp::Del => "json_del",
        }
    }
    pub fn arity(&self) -> usize {
        match self {
            JsonOp::Obj | JsonOp::Arr | JsonOp::Null => 0,
            JsonOp::Set => 3,
            JsonOp::Get
            | JsonOp::At
            | JsonOp::Has
            | JsonOp::WithContext
            | JsonOp::ExpectOk
            | JsonOp::Push
            | JsonOp::Del => 2,
            _ => 1,
        }
    }
    /// Whether argument `i` is a counted JSON value (as
    /// opposed to a scalar string/number/bool). The RC pass
    /// materialises counted arguments as containers so the
    /// runtime result can retain what it stores.
    pub fn arg_is_counted_json(&self, i: usize) -> bool {
        match self {
            JsonOp::Parse
            | JsonOp::Obj
            | JsonOp::Arr
            | JsonOp::Null
            | JsonOp::FromString
            | JsonOp::FromInt
            | JsonOp::FromFloat
            | JsonOp::FromBool => false,
            JsonOp::Push => true,
            JsonOp::Set => i != 1,
            _ => i == 0,
        }
    }
}

/// An HTTP builtin (v2.3). Keywords, parsed here rather than
/// as calls, like the JSON builtins — they can never be
/// shadowed. Both return a JSON value: {"status", "body"} on
/// success, {"error"} on network failure. HTTPS only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpOp {
    Get,
    PostJson,
    GetH,
    PostJsonH,
}

impl HttpOp {
    pub fn name(&self) -> &'static str {
        match self {
            HttpOp::Get => "http_get",
            HttpOp::PostJson => "http_post_json",
            HttpOp::GetH => "http_get_h",
            HttpOp::PostJsonH => "http_post_json_h",
        }
    }
    pub fn arity(&self) -> usize {
        match self {
            HttpOp::Get => 1,
            HttpOp::PostJson | HttpOp::GetH => 2,
            HttpOp::PostJsonH => 3,
        }
    }
}

/// A usable-pack builtin (v2.4). Keywords, parsed here rather
/// than as calls, like the JSON/HTTP builtins — they can never
/// be shadowed. `args()` is the program arguments (no program
/// name); `env(name)` is "" when unset; `read_file` /
/// `write_file` / `to_int` return a JSON value ({"ok": ...} or
/// {"error": ...}), never exit on failure; `sleep_ms` clamps
/// to 0..=60000 and returns the clamped value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SysOp {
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
    ExitCode,
    Eprint,
    NowMs,
    ToString,
    Split,
    Join,
    ListDir,
    Substring,
    Replace,
    PathJoin,
    FileExists,
    Mkdir,
    RemoveFile,
    AppendFile,
    ReadStdin,
    FormatMs,
    /// Float conversions (v3.10, CP5): to_float(n) /
    /// float_to_int(x). Lowered in codegen (fcvt), never a
    /// sys-runtime call, so a float-only program links no C
    /// for the conversions themselves.
    ToFloat,
    FloatToInt,
    /// float_to_string(x) (v3.11): float-runtime call,
    /// interned shortest-round-trip text.
    FloatToString,
    /// assert(cond, msg) (v3.11, CP6): returns true, or
    /// flushes stdout and exits 1 naming file:line + msg.
    /// The typechecker appends the location as a hidden
    /// third argument, so user arity stays 2.
    Assert,
    /// exec(cmd, args) (v3.14): argv-array subprocess,
    /// no shell string form exists to reject at runtime —
    /// the grammar only has this shape. Returns a JSON
    /// value: {"ok": true, "code": n, "stdout": s,
    /// "stderr": s} or {"error": ...}; never exits.
    Exec,
    /// Math builtins (v1.2, section 107).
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
    /// RNG (v1.4, section 112): explicit-seed splitmix64.
    RngSeed,
    RngNext,
    RngRange,
    RngFloat,
    /// Internal (v3.3): lowering target of string `==` / `!=`.
    /// Not a user-visible builtin name; the lexer never produces it.
    StrEq,
}

impl SysOp {
    pub fn name(&self) -> &'static str {
        match self {
            SysOp::Args => "args",
            SysOp::Env => "env",
            SysOp::ReadFile => "read_file",
            SysOp::WriteFile => "write_file",
            SysOp::SleepMs => "sleep_ms",
            SysOp::Concat => "concat",
            SysOp::Contains => "contains",
            SysOp::StartsWith => "starts_with",
            SysOp::Trim => "trim",
            SysOp::ToInt => "to_int",
            SysOp::ExitCode => "exit_code",
            SysOp::Eprint => "eprint",
            SysOp::NowMs => "now_ms",
            SysOp::ToString => "to_string",
            SysOp::Split => "split",
            SysOp::Join => "join",
            SysOp::ListDir => "list_dir",
            SysOp::Substring => "substring",
            SysOp::Replace => "replace",
            SysOp::PathJoin => "path_join",
            SysOp::FileExists => "file_exists",
            SysOp::Mkdir => "mkdir",
            SysOp::RemoveFile => "remove_file",
            SysOp::AppendFile => "append_file",
            SysOp::ReadStdin => "read_stdin",
            SysOp::FormatMs => "format_ms",
            SysOp::ToFloat => "to_float",
            SysOp::FloatToInt => "float_to_int",
            SysOp::FloatToString => "float_to_string",
            SysOp::Assert => "assert",
            SysOp::Exec => "exec",
            SysOp::Pow => "pow",
            SysOp::Sqrt => "sqrt",
            SysOp::Log => "log",
            SysOp::Exp => "exp",
            SysOp::Floor => "floor",
            SysOp::Ceil => "ceil",
            SysOp::Round => "round",
            SysOp::Abs => "abs",
            SysOp::Min => "min",
            SysOp::Max => "max",
            SysOp::Sin => "sin",
            SysOp::Cos => "cos",
            SysOp::Tan => "tan",
            SysOp::Atan2 => "atan2",
            SysOp::MathPi => "PI",
            SysOp::MathE => "E",
            SysOp::RngSeed => "rng_seed",
            SysOp::RngNext => "rng_next",
            SysOp::RngRange => "rng_range",
            SysOp::RngFloat => "rng_float",
            SysOp::StrEq => "str_eq",
        }
    }
    pub fn arity(&self) -> usize {
        match self {
            SysOp::Args
            | SysOp::NowMs
            | SysOp::ReadStdin
            | SysOp::MathPi
            | SysOp::MathE
            | SysOp::RngNext
            | SysOp::RngFloat => 0,
            SysOp::Substring | SysOp::Replace => 3,
            SysOp::Assert
            | SysOp::Exec
            | SysOp::WriteFile
            | SysOp::AppendFile
            | SysOp::Concat
            | SysOp::Contains
            | SysOp::StartsWith
            | SysOp::Split
            | SysOp::StrEq
            | SysOp::PathJoin
            | SysOp::Join
            | SysOp::Pow
            | SysOp::Min
            | SysOp::Max
            | SysOp::Atan2 => 2,
            _ => 1,
        }
    }
}

/// One expression. Every variant carries its line and column so the
/// typechecker can point errors at the exact place the value came from.
#[derive(Debug, Clone)]
pub enum Expr {
    // The `line`/`column` on literals is never read by the typechecker (a
    // literal cannot be ill-typed); it is kept so later diagnostics
    // can point at the exact literal, matching the codebase's
    // convention of keeping `line` on AST nodes.
    #[allow(dead_code)]
    IntLit {
        value: i64,
        line: usize,
        column: usize,
    },
    /// An f64 float literal (v3.10, CP5): `1.5`, `1e3`. The
    /// parser rejects a literal that overflows to infinity.
    #[allow(dead_code)]
    FloatLit {
        value: f64,
        line: usize,
        column: usize,
    },
    #[allow(dead_code)]
    StrLit {
        value: String,
        line: usize,
        column: usize,
    },
    #[allow(dead_code)]
    BoolLit {
        value: bool,
        line: usize,
        column: usize,
    },
    /// A variable use. The typechecker proves it was declared.
    Var {
        name: String,
        line: usize,
        column: usize,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
        line: usize,
        column: usize,
    },
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
        line: usize,
        column: usize,
    },
    /// `if cond { a } else { b }` as a value. Both branches must have
    /// the same type; `else` is required, `else if` chains work.
    If {
        cond: Box<Expr>,
        then_expr: Box<Expr>,
        else_expr: Box<Expr>,
        line: usize,
        column: usize,
    },
    /// A function call: `name(arg, ...)`. The typechecker proves the
    /// function exists and the argument count matches. After
    /// loader resolution (v3.24) `name` may be a mangled module
    /// name; `label` then carries what the source wrote
    /// (`lib.double`) for diagnostics.
    Call {
        name: String,
        label: Option<String>,
        args: Vec<Expr>,
        line: usize,
        column: usize,
    },
    /// A qualified module call (v3.24): `alias.member(args)`,
    /// after `import "..." as alias` in the same file. The
    /// loader resolves it to a `Call` on the member's mangled
    /// name; an unresolved one reaching the typechecker (a
    /// program parsed without the loader) is a clean error
    /// there, never a guess.
    QualifiedCall {
        alias: String,
        member: String,
        args: Vec<Expr>,
        line: usize,
        column: usize,
    },
    /// An array literal: `[1, 2, 3]` (v0.5). All elements must have
    /// the same type (the typechecker proves it). `[]` is allowed;
    /// its element type is inferred from how it is used.
    ArrayLit {
        elems: Vec<Expr>,
        line: usize,
        column: usize,
    },
    /// Indexing: `a[i]` (v0.5) or `m["k"]` (v2.1). `line`/`column`
    /// point at the `[`. The typechecker proves the container and
    /// index types agree (array+number, map+string); the bounds /
    /// missing-key check itself is at runtime.
    Index {
        array: Box<Expr>,
        index: Box<Expr>,
        line: usize,
        column: usize,
    },
    /// The builtin `clone(x)` (v3.16): a deep copy of an
    /// array, map or JSON value. Sharing inside the value
    /// is preserved (a shared child stays shared in the
    /// copy); no part of the copy aliases the original.
    /// A keyword, so it can never be shadowed.
    Clone {
        value: Box<Expr>,
        line: usize,
        column: usize,
    },
    /// The builtin `len(x)` (v0.5): the length of an array or a
    /// string. `len` is a keyword, so this can never be shadowed.
    Len {
        value: Box<Expr>,
        line: usize,
        column: usize,
    },
    /// The builtin `push(a, v)` (v0.8): a grown copy of `a` with
    /// `v` appended. Functional on purpose: `a = push(a, v)`.
    Push {
        array: Box<Expr>,
        value: Box<Expr>,
        line: usize,
        column: usize,
    },
    /// A map literal: `{"a": 1, "b": 2}` (v2.1). Keys must be
    /// strings (any string expression, not only literals); all
    /// values must have the same type. `{}` is allowed; its value
    /// type is inferred from how it is used, like `[]`.
    MapLit {
        entries: Vec<(Expr, Expr)>,
        line: usize,
        column: usize,
    },
    /// The builtin `has(m, k)` (v2.1): true/false, is `k` in `m`?
    /// A builtin rather than an `in` operator: `in` already means
    /// iteration in `for`, and `len`/`push` set the builtin
    /// precedent — minimal grammar growth.
    Has {
        map: Box<Expr>,
        key: Box<Expr>,
        line: usize,
        column: usize,
    },
    /// The builtin `del(m, k)` (v2.1): remove the entry in place,
    /// returns true if it existed. An expression (like `push`), so
    /// write `removed := del(m, "a")`; there are no expression
    /// statements in Grass.
    Del {
        map: Box<Expr>,
        key: Box<Expr>,
        line: usize,
        column: usize,
    },
    /// A JSON builtin call (v2.2): `json_parse(s)`,
    /// `json_get(v, "k")`, ... Arity is fixed per op (parser).
    JsonBuiltin {
        op: JsonOp,
        args: Vec<Expr>,
        line: usize,
        column: usize,
    },
    /// An HTTP builtin call (v2.3): `http_get(url)`,
    /// `http_post_json(url, body)`. Arity fixed per op.
    HttpBuiltin {
        op: HttpOp,
        args: Vec<Expr>,
        line: usize,
        column: usize,
    },
    /// A usable-pack builtin call (v2.4): `args()`, `env(name)`,
    /// `read_file(path)`, ... Arity fixed per op.
    SysBuiltin {
        op: SysOp,
        args: Vec<Expr>,
        line: usize,
        column: usize,
    },
}

/// One statement.
#[derive(Debug, Clone)]
pub enum Stmt {
    /// Declares a new variable. `mutable` is true for `x := ...` and
    /// `let mut x = ...`, false for `let x = ...`. Redeclaring the
    /// same name in the same function is an error (the typechecker
    /// says so); assigning to an immutable variable is an error too.
    Decl {
        name: String,
        value: Expr,
        mutable: bool,
        line: usize,
        column: usize,
    },
    /// `x = <expr>` — assigns to a variable declared earlier.
    Assign {
        name: String,
        value: Expr,
        line: usize,
        column: usize,
    },
    /// `a[i] = <expr>` — assigns to an element of an array variable
    /// (v0.5). The variable must be mutable: an immutable array's
    /// elements cannot change either.
    IndexAssign {
        name: String,
        index: Expr,
        value: Expr,
        line: usize,
        column: usize,
    },
    /// `if cond { ... } else { ... }`. An empty `else_body` means
    /// there was no `else` at all; `else if` is stored as a nested
    /// `If` statement as the single statement of the else body.
    If {
        cond: Expr,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
        line: usize,
        column: usize,
    },
    /// `while cond { ... }`.
    While {
        cond: Expr,
        body: Vec<Stmt>,
        line: usize,
        column: usize,
    },
    /// `print(<expr>)` — any value: a string, a number, or true/false.
    /// `line`/`column` is kept for later diagnostics; the typechecker
    /// never rejects a print, so it does not read it yet.
    #[allow(dead_code)]
    Print {
        expr: Expr,
        line: usize,
        column: usize,
    },
    /// `for x in a { ... }` (v0.8).
    For {
        var: String,
        array: Expr,
        body: Vec<Stmt>,
        line: usize,
        column: usize,
    },
    /// `break` (v0.8).
    Break { line: usize, column: usize },
    /// `continue` (v0.8).
    Continue { line: usize, column: usize },
    /// `return <expr>` (v0.9, block-bodied functions only).
    Return {
        value: Expr,
        line: usize,
        column: usize,
    },
}

/// How one token is described in an error message, e.g. `'print'` or
/// `number '42'`. A free function (not a peek-based method) on purpose:
/// some errors are about a token already consumed — the name token in
/// `fn print()`, for example — and describing the *next* token instead
/// produced a misleading message (audit F5). Callers must pass the
/// token the error is actually about.
/// Echo at most 24 chars of a rejected literal (A-DIAG-1):
/// a 100k-digit literal must not flood the diagnostic.
fn truncate_literal(s: &str) -> String {
    if s.len() <= 24 {
        s.to_string()
    } else {
        format!("{}...", &s[..24])
    }
}

fn describe_token(t: &Token) -> String {
    match &t.kind {
        TokenKind::Fn => "'fn'".to_string(),
        TokenKind::Print => "'print'".to_string(),
        TokenKind::If => "'if'".to_string(),
        TokenKind::Else => "'else'".to_string(),
        TokenKind::While => "'while'".to_string(),
        TokenKind::True => "'true'".to_string(),
        TokenKind::False => "'false'".to_string(),
        TokenKind::Let => "'let'".to_string(),
        TokenKind::Mut => "'mut'".to_string(),
        TokenKind::Len => "'len'".to_string(),
        TokenKind::For => "'for'".to_string(),
        TokenKind::In => "'in'".to_string(),
        TokenKind::Break => "'break'".to_string(),
        TokenKind::Continue => "'continue'".to_string(),
        TokenKind::Push => "'push'".to_string(),
        TokenKind::Return => "'return'".to_string(),
        TokenKind::Has => "'has'".to_string(),
        TokenKind::Del => "'del'".to_string(),
        TokenKind::JsonParse => "'json_parse'".to_string(),
        TokenKind::JsonStringify => "'json_stringify'".to_string(),
        TokenKind::JsonKind => "'json_kind'".to_string(),
        TokenKind::JsonGet => "'json_get'".to_string(),
        TokenKind::JsonAt => "'json_at'".to_string(),
        TokenKind::JsonLen => "'json_len'".to_string(),
        TokenKind::JsonHas => "'json_has'".to_string(),
        TokenKind::JsonAsInt => "'json_as_int'".to_string(),
        TokenKind::JsonAsFloat => "'json_as_float'".to_string(),
        TokenKind::JsonAsString => "'json_as_string'".to_string(),
        TokenKind::JsonAsBool => "'json_as_bool'".to_string(),
        TokenKind::JsonIsNull => "'json_is_null'".to_string(),
        TokenKind::HttpGet => "'http_get'".to_string(),
        TokenKind::HttpPostJson => "'http_post_json'".to_string(),
        TokenKind::HttpGetH => "'http_get_h'".to_string(),
        TokenKind::HttpPostJsonH => "'http_post_json_h'".to_string(),
        TokenKind::Args => "'args'".to_string(),
        TokenKind::Env => "'env'".to_string(),
        TokenKind::ReadFile => "'read_file'".to_string(),
        TokenKind::WriteFile => "'write_file'".to_string(),
        TokenKind::SleepMs => "'sleep_ms'".to_string(),
        TokenKind::Concat => "'concat'".to_string(),
        TokenKind::Contains => "'contains'".to_string(),
        TokenKind::StartsWith => "'starts_with'".to_string(),
        TokenKind::Trim => "'trim'".to_string(),
        TokenKind::ToInt => "'to_int'".to_string(),
        TokenKind::ExitCode => "'exit_code'".to_string(),
        TokenKind::Eprint => "'eprint'".to_string(),
        TokenKind::NowMs => "'now_ms'".to_string(),
        TokenKind::ToString => "'to_string'".to_string(),
        TokenKind::Split => "'split'".to_string(),
        TokenKind::Join => "'join'".to_string(),
        TokenKind::ListDir => "'list_dir'".to_string(),
        TokenKind::Substring => "'substring'".to_string(),
        TokenKind::Replace => "'replace'".to_string(),
        TokenKind::PathJoin => "'path_join'".to_string(),
        TokenKind::FileExists => "'file_exists'".to_string(),
        TokenKind::Mkdir => "'mkdir'".to_string(),
        TokenKind::RemoveFile => "'remove_file'".to_string(),
        TokenKind::AppendFile => "'append_file'".to_string(),
        TokenKind::ReadStdin => "'read_stdin'".to_string(),
        TokenKind::FormatMs => "'format_ms'".to_string(),
        TokenKind::IsError => "'is_error'".to_string(),
        TokenKind::ErrorMessage => "'error_message'".to_string(),
        TokenKind::WithContext => "'with_context'".to_string(),
        TokenKind::ExpectOk => "'expect_ok'".to_string(),
        TokenKind::JsonObj => "'json_obj'".to_string(),
        TokenKind::JsonArr => "'json_arr'".to_string(),
        TokenKind::JsonNull => "'json_null'".to_string(),
        TokenKind::JsonFromString => "'json_from_string'".to_string(),
        TokenKind::JsonFromInt => "'json_from_int'".to_string(),
        TokenKind::JsonFromFloat => "'json_from_float'".to_string(),
        TokenKind::JsonFromBool => "'json_from_bool'".to_string(),
        TokenKind::JsonSet => "'json_set'".to_string(),
        TokenKind::JsonPush => "'json_push'".to_string(),
        TokenKind::JsonDel => "'json_del'".to_string(),
        TokenKind::Import => "'import'".to_string(),
        TokenKind::ToFloat => "'to_float'".to_string(),
        TokenKind::FloatToInt => "'float_to_int'".to_string(),
        TokenKind::FloatToString => "'float_to_string'".to_string(),
        TokenKind::Assert => "'assert'".to_string(),
        TokenKind::Exec => "'exec'".to_string(),
        TokenKind::Clone => "'clone'".to_string(),
        TokenKind::Pow => "'pow'".to_string(),
        TokenKind::Sqrt => "'sqrt'".to_string(),
        TokenKind::Log => "'log'".to_string(),
        TokenKind::Exp => "'exp'".to_string(),
        TokenKind::Floor => "'floor'".to_string(),
        TokenKind::Ceil => "'ceil'".to_string(),
        TokenKind::Round => "'round'".to_string(),
        TokenKind::Abs => "'abs'".to_string(),
        TokenKind::Min => "'min'".to_string(),
        TokenKind::Max => "'max'".to_string(),
        TokenKind::Sin => "'sin'".to_string(),
        TokenKind::Cos => "'cos'".to_string(),
        TokenKind::Tan => "'tan'".to_string(),
        TokenKind::Atan2 => "'atan2'".to_string(),
        TokenKind::MathPi => "'PI'".to_string(),
        TokenKind::MathE => "'E'".to_string(),
        TokenKind::RngSeed => "'rng_seed'".to_string(),
        TokenKind::RngNext => "'rng_next'".to_string(),
        TokenKind::RngRange => "'rng_range'".to_string(),
        TokenKind::RngFloat => "'rng_float'".to_string(),
        TokenKind::Ident(s) => format!("identifier '{}'", s),
        TokenKind::Number(s) => format!("number '{}'", s),
        TokenKind::Float(s) => format!("float '{}'", s),
        TokenKind::Str(_) => "a string".to_string(),
        TokenKind::LParen => "'('".to_string(),
        TokenKind::RParen => "')'".to_string(),
        TokenKind::LBrace => "'{'".to_string(),
        TokenKind::RBrace => "'}'".to_string(),
        TokenKind::LBracket => "'['".to_string(),
        TokenKind::RBracket => "']'".to_string(),
        TokenKind::Semi => "';'".to_string(),
        TokenKind::Comma => "','".to_string(),
        TokenKind::Colon => "':'".to_string(),
        TokenKind::ColonEq => "':='".to_string(),
        TokenKind::Assign => "'='".to_string(),
        TokenKind::EqEq => "'=='".to_string(),
        TokenKind::NotEq => "'!='".to_string(),
        TokenKind::Lt => "'<'".to_string(),
        TokenKind::LtEq => "'<='".to_string(),
        TokenKind::Gt => "'>'".to_string(),
        TokenKind::GtEq => "'>='".to_string(),
        TokenKind::Plus => "'+'".to_string(),
        TokenKind::Minus => "'-'".to_string(),
        TokenKind::Star => "'*'".to_string(),
        TokenKind::Slash => "'/'".to_string(),
        TokenKind::Percent => "'%'".to_string(),
        TokenKind::FatArrow => "'=>'".to_string(),
        TokenKind::AndAnd => "'&&'".to_string(),
        TokenKind::OrOr => "'||'".to_string(),
        TokenKind::Dot => "'.'".to_string(),
    }
}

/// A tiny recursive-descent parser over a token slice.
/// Maximum nesting depth (expressions, blocks, else-if chains)
/// and maximum length of a flat operator/index chain, counted
/// together. Past this the parser reports a clean diagnostic
/// instead of recursing until the compiler stack overflows or
/// building a tree deep enough to abort later stages (audit
/// RC-1: depth-10000 literals and 10000-term flat chains used to
/// SIGABRT with no diagnostic; container literals were also
/// superlinear in depth). 256 is far past hand-written code and
/// keeps every later recursive stage (types, rc, codegen, drop)
/// bounded by the same number.
pub const MAX_NESTING: usize = 256;

pub struct Parser<'a> {
    file: &'a str,
    tokens: &'a [Token],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    pub fn new(file: &'a str, tokens: &'a [Token]) -> Self {
        Parser {
            file,
            tokens,
            pos: 0,
            depth: 0,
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
            Some(t) => describe_token(t),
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

    fn too_deep(&self) -> Diagnostic {
        self.err_here(format!(
            "this is nested too deep (limit {} levels of nesting or chained operators) — split it into smaller expressions or statements with intermediate variables",
            MAX_NESTING
        ))
    }

    fn enter(&mut self) -> Result<(), Diagnostic> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            self.depth -= 1;
            return Err(self.too_deep());
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    /// A flat chain (`1 + 1 + ...`, `a[0][0]...`) builds a tree as
    /// deep as the chain is long without parser recursion, so
    /// chain length counts against the same limit.
    fn check_chain(&self, links: usize) -> Result<(), Diagnostic> {
        if links + self.depth > MAX_NESTING {
            return Err(self.too_deep());
        }
        Ok(())
    }

    /// Consume a token of exactly this kind, or report what was expected.
    fn expect(&mut self, kind: &TokenKind, what: &str) -> Result<Token, Diagnostic> {
        match self.peek() {
            Some(t) if &t.kind == kind => Ok(self.next().unwrap().clone()),
            _ => Err(self.err_here(format!("expected {} but found {}", what, self.found_desc()))),
        }
    }

    /// An optional trailing `;` — accepted after any statement, never
    /// required.
    fn optional_semi(&mut self) {
        if let Some(t) = self.peek() {
            if t.kind == TokenKind::Semi {
                self.next();
            }
        }
    }

    /// Parse the whole file: one or more `fn` definitions, in any
    /// order, exactly one of which must be `main`. Nothing outside a
    /// function is allowed: silently dropping code would be a safety
    /// lie, so a stray token is an error, not ignored.
    pub fn parse_program(&mut self) -> Result<Program, Diagnostic> {
        let (functions, main_fn, imports) = self.parse_top_level(true)?;
        Ok(Program {
            functions,
            main_fn: main_fn.expect("entry file checked for main"),
            imports,
        })
    }

    /// Parse an imported module file (v3.8, CP3): imports and
    /// functions, but no `main` — the entry file owns it.
    pub fn parse_module(&mut self) -> Result<Module, Diagnostic> {
        let (functions, _main, imports) = self.parse_top_level(false)?;
        Ok(Module { functions, imports })
    }

    fn parse_top_level(&mut self, is_entry: bool) -> Result<TopLevel, Diagnostic> {
        if self.tokens.is_empty() {
            return Err(Diagnostic::new(
                self.file,
                1,
                1,
                if is_entry {
                    "empty file: expected 'fn main() { ... }'"
                } else {
                    "empty module file: expected at least one 'fn' or 'import'"
                },
            ));
        }
        let mut functions = Vec::new();
        let mut main_fn: Option<FnDef> = None;
        let mut imports = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        while self.peek().is_some() {
            if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Import)) {
                if !functions.is_empty() || main_fn.is_some() {
                    let tok = self.peek().unwrap().clone();
                    return Err(Diagnostic::new(
                        self.file,
                        tok.line,
                        tok.column,
                        "'import' must come before any 'fn' definition (move it to the top of the file)",
                    ));
                }
                imports.push(self.parse_import()?);
                continue;
            }
            // `pub fn` (v3.27): `pub` is contextual — an
            // identifier token recognised only here, before
            // a top-level `fn`, so `fn pub()` and a variable
            // named `pub` keep working and the keyword count
            // does not move. A stray `pub` not followed by
            // `fn` names the fix instead of falling into the
            // generic top-level error.
            let mut is_pub = false;
            if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Ident(word)) if word == "pub")
            {
                let pub_tok = self.peek().unwrap().clone();
                match self.tokens.get(self.pos + 1).map(|t| &t.kind) {
                    Some(TokenKind::Fn) => {
                        self.next(); // contextual 'pub'
                        is_pub = true;
                    }
                    _ => {
                        return Err(Diagnostic::new(
                            self.file,
                            pub_tok.line,
                            pub_tok.column,
                            "'pub' only marks a function definition: write 'pub fn name(...) ...' to export it from this file, or remove 'pub'",
                        ));
                    }
                }
            }
            let func = self.parse_fn_def(&mut seen, is_pub)?;
            if func.name == "main" {
                if !is_entry {
                    return Err(Diagnostic::new(
                        self.file,
                        func.line,
                        func.column,
                        "imported module must not define 'fn main' (only the entry file has main; rename or remove it)",
                    ));
                }
                main_fn = Some(func);
            } else {
                functions.push(func);
            }
        }
        if is_entry && main_fn.is_none() {
            return Err(Diagnostic::new(
                self.file,
                1,
                1,
                "no 'fn main' found: Grass needs exactly one 'fn main() { ... }' as the entry point",
            ));
        }
        Ok((functions, main_fn, imports))
    }

    /// `import "path.grass"` — a string literal path, plus an
    /// optional namespace alias (v3.24): `import "lib.grass" as
    /// lib`, also for packages (`import "math" as m`). `as` is
    /// contextual — an ordinary identifier token, recognised
    /// only here — so existing programs using `as` as a variable
    /// or function name keep working and the keyword count (and
    /// every editor/LSP keyword list) does not move. Resolution,
    /// bounds and cycle checks live in the loader (main.rs); the
    /// parser records the line.
    fn parse_import(&mut self) -> Result<Import, Diagnostic> {
        let tok = self.next().unwrap().clone(); // 'import'
        let path = match self.next().cloned() {
            Some(t) => match &t.kind {
                TokenKind::Str(s) => s.clone(),
                _ => {
                    return Err(Diagnostic::new(
                        self.file,
                        t.line,
                        t.column,
                        format!(
                            "expected a string path after 'import' (e.g. import \"lib.grass\") but found {}",
                            describe_token(&t)
                        ),
                    ))
                }
            },
            None => {
                return Err(self.err_here(
                    "expected a string path after 'import' (e.g. import \"lib.grass\") but found end of file",
                ))
            }
        };
        let mut alias = None;
        let mut alias_line = 0;
        let mut alias_column = 0;
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::Ident(word)) if word == "as" => {
                self.next(); // contextual 'as'
                let alias_tok = match self.next() {
                    Some(t) => t.clone(),
                    None => {
                        return Err(self.err_here(format!(
                            "expected an alias name after 'as' (e.g. import \"{}\" as lib) but found end of file",
                            path
                        )))
                    }
                };
                match &alias_tok.kind {
                    TokenKind::Ident(name) if name != "as" => {
                        alias = Some(name.clone());
                        alias_line = alias_tok.line;
                        alias_column = alias_tok.column;
                    }
                    _ => {
                        return Err(Diagnostic::new(
                            self.file,
                            alias_tok.line,
                            alias_tok.column,
                            format!(
                                "expected an alias name after 'as' (e.g. import \"{}\" as lib) but found {} (an alias is a plain identifier, not a keyword; pick another name)",
                                path,
                                describe_token(&alias_tok)
                            ),
                        ))
                    }
                }
            }
            Some(TokenKind::Ident(word)) if word == "pub" => {
                // `pub fn` may follow a flat import directly
                // (v3.27.2): `pub` is the next top-level item,
                // not a stray identifier. A stray `pub` not
                // followed by `fn` is diagnosed by the
                // top-level loop, which names the real fix.
            }
            Some(TokenKind::Ident(word)) => {
                // A bare identifier after the path is always a
                // mistake at top level; name the namespace form.
                let word = word.clone();
                let t = self.peek().unwrap().clone();
                return Err(Diagnostic::new(
                    self.file,
                    t.line,
                    t.column,
                    format!(
                        "expected 'as <alias>' or the next 'import'/'fn'/'pub fn' after import \"{}\" but found identifier '{}' (write import \"{}\" as {} for a namespace, or remove '{}')",
                        path, word, path, word, word
                    ),
                ));
            }
            _ => {}
        }
        self.optional_semi();
        Ok(Import {
            path,
            line: tok.line,
            column: tok.column,
            alias,
            alias_line,
            alias_column,
        })
    }

    /// Parse one `fn` definition. `main` takes no parameters and has
    /// a block body; every other function takes parameters and has one
    /// expression after `=>`.
    fn parse_fn_def(
        &mut self,
        seen: &mut std::collections::HashSet<String>,
        is_pub: bool,
    ) -> Result<FnDef, Diagnostic> {
        self.expect(&TokenKind::Fn, "'fn'")?;
        let name_tok = match self.next() {
            Some(t) => t.clone(),
            None => return Err(self.err_here("expected a function name after 'fn'")),
        };
        let name = match &name_tok.kind {
            TokenKind::Ident(s) => s.clone(),
            _ => {
                // Describe the name token itself, not the token after
                // it: `fn print()` must say it found 'print', and
                // `fn 42()` must say it found number '42' (audit F5).
                // The old code called `found_desc()` here, which peeks
                // at the *following* token and reported '(' for both.
                return Err(Diagnostic::new(
                    self.file,
                    name_tok.line,
                    name_tok.column,
                    format!(
                        "expected a function name after 'fn' but found {}",
                        describe_token(&name_tok)
                    ),
                ));
            }
        };
        if !seen.insert(name.clone()) {
            return Err(Diagnostic::new(
                self.file,
                name_tok.line,
                name_tok.column,
                format!("function '{}' is already defined", name),
            ));
        }
        if is_pub && name == "main" {
            // `main` is the entry point, never an export
            // (v3.27): in a module it is already rejected,
            // in the entry file `pub` would claim a
            // visibility nothing can use.
            return Err(Diagnostic::new(
                self.file,
                name_tok.line,
                name_tok.column,
                "'pub fn main' is not allowed: 'main' is the entry point, not an exported function (write 'fn main() { ... }')",
            ));
        }
        self.expect(&TokenKind::LParen, "'(' after the function name")?;
        let mut params = Vec::new();
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
            loop {
                let param_tok = match self.next() {
                    Some(t) => t.clone(),
                    None => {
                        return Err(self.err_here("expected a parameter name but found end of file"))
                    }
                };
                let param = match &param_tok.kind {
                    TokenKind::Ident(s) => s.clone(),
                    _ => {
                        return Err(Diagnostic::new(
                            self.file,
                            param_tok.line,
                            param_tok.column,
                            format!(
                                "expected a parameter name but found {}",
                                describe_token(&param_tok)
                            ),
                        ))
                    }
                };
                if params.contains(&param) {
                    return Err(Diagnostic::new(
                        self.file,
                        param_tok.line,
                        param_tok.column,
                        format!("duplicate parameter '{}' in 'fn {}'", param, name),
                    ));
                }
                params.push(param);
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                    self.next();
                    continue;
                }
                break;
            }
        }
        self.expect(&TokenKind::RParen, "')' after the parameter list")?;
        if name == "main" {
            if !params.is_empty() {
                return Err(Diagnostic::new(
                    self.file,
                    name_tok.line,
                    name_tok.column,
                    "'main' takes no parameters (write 'fn main() { ... }')",
                ));
            }
            self.expect(&TokenKind::LBrace, "'{' to open the body of 'main'")?;
            // Where the body was closed, so the empty-main error can
            // point at the closing brace instead of at 1:1 (audit F5).
            let (body, close_brace) = self.parse_block()?;
            if body.is_empty() {
                return Err(Diagnostic::new(
                    self.file,
                    close_brace.line,
                    close_brace.column,
                    "'main' is empty: expected at least one statement",
                ));
            }
            Ok(FnDef {
                display_name: name.clone(),
                name,
                params,
                body: FnBody::Block(body),
                is_pub,
                line: name_tok.line,
                column: name_tok.column,
                file: self.file.to_string(),
            })
        } else if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LBrace)) {
            // Block-bodied function (v0.9): statements + `return`.
            self.next(); // '{'
            let (body, _) = self.parse_block()?;
            self.optional_semi();
            Ok(FnDef {
                display_name: name.clone(),
                name,
                params,
                body: FnBody::Block(body),
                is_pub,
                line: name_tok.line,
                column: name_tok.column,
                file: self.file.to_string(),
            })
        } else {
            self.expect(&TokenKind::FatArrow, "'=>' or '{' after the parameter list")?;
            let expr = self.parse_expr()?;
            // An optional trailing ';' — accepted, never required.
            self.optional_semi();
            Ok(FnDef {
                display_name: name.clone(),
                name,
                params,
                body: FnBody::Expr(expr),
                is_pub,
                line: name_tok.line,
                column: name_tok.column,
                file: self.file.to_string(),
            })
        }
    }

    /// Parse statements until the matching `}`. Returns the statements
    /// and the closing-brace token (so callers can point errors at it).
    /// An empty block is allowed, except for `main` itself, whose
    /// caller checks for that.
    fn parse_block(&mut self) -> Result<(Vec<Stmt>, Token), Diagnostic> {
        let mut body = Vec::new();
        loop {
            match self.peek() {
                Some(t) if t.kind == TokenKind::RBrace => {
                    let close = t.clone();
                    self.next();
                    return Ok((body, close));
                }
                Some(_) => body.push(self.parse_statement()?),
                None => {
                    return Err(
                        self.err_here("expected '}' to close the block but found end of file")
                    );
                }
            }
        }
    }

    fn parse_statement(&mut self) -> Result<Stmt, Diagnostic> {
        self.enter()?;
        let result = self.parse_statement_inner();
        self.leave();
        result
    }

    fn parse_statement_inner(&mut self) -> Result<Stmt, Diagnostic> {
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::Print) => self.parse_print(),
            Some(TokenKind::If) => self.parse_if_stmt(),
            Some(TokenKind::While) => self.parse_while_stmt(),
            Some(TokenKind::For) => self.parse_for_stmt(),
            Some(TokenKind::Break) => {
                let tok = self.next().unwrap().clone();
                self.optional_semi();
                Ok(Stmt::Break { line: tok.line, column: tok.column })
            }
            Some(TokenKind::Continue) => {
                let tok = self.next().unwrap().clone();
                self.optional_semi();
                Ok(Stmt::Continue { line: tok.line, column: tok.column })
            }
            Some(TokenKind::Return) => {
                let tok = self.next().unwrap().clone();
                let value = self.parse_expr()?;
                self.optional_semi();
                Ok(Stmt::Return { value, line: tok.line, column: tok.column })
            }
            Some(TokenKind::Let) => self.parse_let(),
            Some(TokenKind::Ident(_)) => self.parse_decl_or_assign(),
            _ => Err(self.err_here(format!(
                "expected a statement but found {} (statements: 'x := ...', 'let [mut] x = ...', 'x = ...', 'a[i] = ...', 'm[\"k\"] = ...', 'if ...', 'while ...', 'for x in a ...', 'break', 'continue', 'print(...)'; del(...) is a value — write 'removed := del(m, \"k\")')",
                self.found_desc()
            ))),
        }
    }

    /// `let [mut] x = <expr>` — declares a variable. Without `mut`
    /// it is immutable; with `mut` (or `:=`) it may be assigned to.
    fn parse_let(&mut self) -> Result<Stmt, Diagnostic> {
        let let_tok = self.next().unwrap().clone(); // 'let', checked by caller
        let mutable = matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Mut));
        if mutable {
            self.next(); // 'mut'
        }
        let name_tok = match self.next() {
            Some(t) => t.clone(),
            None => {
                return Err(self.err_here("expected a variable name after 'let' (or 'let mut')"))
            }
        };
        let name = match &name_tok.kind {
            TokenKind::Ident(s) => s.clone(),
            _ => {
                return Err(Diagnostic::new(
                    self.file,
                    name_tok.line,
                    name_tok.column,
                    format!(
                        "expected a variable name after 'let' but found {}",
                        describe_token(&name_tok)
                    ),
                ))
            }
        };
        self.expect(&TokenKind::Assign, "'=' after the variable name")?;
        let value = self.parse_expr()?;
        self.optional_semi();
        Ok(Stmt::Decl {
            name,
            value,
            mutable,
            line: let_tok.line,
            column: let_tok.column,
        })
    }

    fn parse_decl_or_assign(&mut self) -> Result<Stmt, Diagnostic> {
        let name_tok = self.next().unwrap().clone(); // identifier, checked by caller
        let name = match &name_tok.kind {
            TokenKind::Ident(s) => s.clone(),
            _ => unreachable!(),
        };
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::ColonEq) => {
                self.next();
                let value = self.parse_expr()?;
                self.optional_semi();
                Ok(Stmt::Decl {
                    name,
                    value,
                    // `:=` is the mutable shorthand (option A, v0.4):
                    // the same as `let mut x = ...`.
                    mutable: true,
                    line: name_tok.line, column: name_tok.column,
                })
            }
            Some(TokenKind::Assign) => {
                self.next();
                let value = self.parse_expr()?;
                self.optional_semi();
                Ok(Stmt::Assign {
                    name,
                    value,
                    line: name_tok.line, column: name_tok.column,
                })
            }
            Some(TokenKind::Dot) => Err(Diagnostic::new(
                self.file,
                name_tok.line,
                name_tok.column,
                format!(
                    "'{}.' cannot start a statement: a qualified call is a value, not a statement (write 'x := {}.fn(...)' or 'print({}.fn(...))'; an alias itself cannot be assigned to)",
                    name, name, name
                ),
            )),
            Some(TokenKind::LBracket) => {
                // `a[i] = <expr>` — assign to an array element. Only a
                // variable can be index-assigned (not `f()[0] = ...`):
                // the variable is what mutability is checked against.
                self.next(); // '['
                let index = self.parse_expr()?;
                self.expect(&TokenKind::RBracket, "']' after the index")?;
                self.expect(
                    &TokenKind::Assign,
                    "'=' after the index (to assign to the element)",
                )?;
                let value = self.parse_expr()?;
                self.optional_semi();
                Ok(Stmt::IndexAssign {
                    name,
                    index,
                    value,
                    line: name_tok.line, column: name_tok.column,
                })
            }
            _ => Err(self.err_here(format!(
                "expected ':=' to declare '{}', '=' to assign to it, or '[...] =' to assign to an element, but found {}",
                name,
                self.found_desc()
            ))),
        }
    }

    fn parse_if_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let if_tok = self.next().unwrap().clone(); // 'if', checked by caller
        let cond = self.parse_expr()?;
        self.expect(&TokenKind::LBrace, "'{' after the 'if' condition")?;
        let (then_body, _) = self.parse_block()?;
        let else_body = if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Else)) {
            self.next(); // 'else'
            if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::If)) {
                // `else if ...`: the nested if is the else body.
                // Via parse_statement so the chain counts against
                // the nesting limit.
                vec![self.parse_statement()?]
            } else {
                self.expect(&TokenKind::LBrace, "'{' after 'else'")?;
                let (body, _) = self.parse_block()?;
                body
            }
        } else {
            Vec::new()
        };
        self.optional_semi();
        Ok(Stmt::If {
            cond,
            then_body,
            else_body,
            line: if_tok.line,
            column: if_tok.column,
        })
    }

    fn parse_while_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let while_tok = self.next().unwrap().clone(); // 'while', checked by caller
        let cond = self.parse_expr()?;
        self.expect(&TokenKind::LBrace, "'{' after the 'while' condition")?;
        let (body, _) = self.parse_block()?;
        self.optional_semi();
        Ok(Stmt::While {
            cond,
            body,
            line: while_tok.line,
            column: while_tok.column,
        })
    }

    fn parse_for_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let for_tok = self.next().unwrap().clone(); // 'for', checked by caller
        let name_tok = match self.next() {
            Some(t) => t.clone(),
            None => return Err(self.err_here("expected a variable name after 'for'")),
        };
        let var = match &name_tok.kind {
            TokenKind::Ident(s) => s.clone(),
            _ => {
                return Err(Diagnostic::new(
                    self.file,
                    name_tok.line,
                    name_tok.column,
                    format!(
                        "expected a variable name after 'for' but found {}",
                        describe_token(&name_tok)
                    ),
                ))
            }
        };
        self.expect(&TokenKind::In, "'in' after the 'for' variable")?;
        let array = self.parse_expr()?;
        self.expect(&TokenKind::LBrace, "'{' after the 'for' array")?;
        let (body, _) = self.parse_block()?;
        self.optional_semi();
        Ok(Stmt::For {
            var,
            array,
            body,
            line: for_tok.line,
            column: for_tok.column,
        })
    }

    fn parse_print(&mut self) -> Result<Stmt, Diagnostic> {
        let print_tok = self.next().unwrap().clone(); // 'print', checked by caller
        self.expect(&TokenKind::LParen, "'(' after 'print'")?;
        let expr = self.parse_expr()?;
        self.expect(&TokenKind::RParen, "')' after the value in print(...)")?;
        self.optional_semi();
        Ok(Stmt::Print {
            expr,
            line: print_tok.line,
            column: print_tok.column,
        })
    }

    /// An expression. `if` starts an if-expression; anything else is
    /// a comparison.
    fn parse_expr(&mut self) -> Result<Expr, Diagnostic> {
        self.enter()?;
        let result = if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::If)) {
            self.parse_if_expr()
        } else {
            self.parse_or()
        };
        self.leave();
        result
    }

    /// `a || b` — lowest precedence, left-associative (v0.8).
    fn parse_or(&mut self) -> Result<Expr, Diagnostic> {
        let mut left = self.parse_and()?;
        let mut links = 0;
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::OrOr)) {
            links += 1;
            self.check_chain(links)?;
            let tok = self.next().unwrap().clone();
            let right = self.parse_and()?;
            left = Expr::Binary {
                op: BinOp::Or,
                left: Box::new(left),
                right: Box::new(right),
                line: tok.line,
                column: tok.column,
            };
        }
        Ok(left)
    }

    /// `a && b` — binds tighter than `||`, looser than comparison.
    fn parse_and(&mut self) -> Result<Expr, Diagnostic> {
        let mut left = self.parse_comparison()?;
        let mut links = 0;
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::AndAnd)) {
            links += 1;
            self.check_chain(links)?;
            let tok = self.next().unwrap().clone();
            let right = self.parse_comparison()?;
            left = Expr::Binary {
                op: BinOp::And,
                left: Box::new(left),
                right: Box::new(right),
                line: tok.line,
                column: tok.column,
            };
        }
        Ok(left)
    }

    /// `if cond { a } else { b }` as a value. `else` is required, and
    /// `else if` chains work, so `if` expressions nest the same way
    /// `if` statements do.
    fn parse_if_expr(&mut self) -> Result<Expr, Diagnostic> {
        let if_tok = self.next().unwrap().clone(); // 'if', checked by caller
        let cond = self.parse_expr()?;
        self.expect(&TokenKind::LBrace, "'{' after the 'if' condition")?;
        let then_expr = self.parse_expr()?;
        self.expect(&TokenKind::RBrace, "'}' after the 'then' value")?;
        self.expect(
            &TokenKind::Else,
            "'else' after the 'then' value of an 'if' expression",
        )?;
        let else_expr = if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::If)) {
            // Via parse_expr so the chain counts against the
            // nesting limit.
            self.parse_expr()?
        } else {
            self.expect(&TokenKind::LBrace, "'{' after 'else'")?;
            let e = self.parse_expr()?;
            self.expect(&TokenKind::RBrace, "'}' after the 'else' value")?;
            e
        };
        Ok(Expr::If {
            cond: Box::new(cond),
            then_expr: Box::new(then_expr),
            else_expr: Box::new(else_expr),
            line: if_tok.line,
            column: if_tok.column,
        })
    }

    /// One comparison at most. `a < b < c` is an error, not a guess:
    /// it reads like a chained test but would silently mean
    /// `(a < b) < c`, which is nonsense for booleans.
    fn parse_comparison(&mut self) -> Result<Expr, Diagnostic> {
        let mut left = self.parse_additive()?;
        if let Some(op) = self.peek_comparison_op() {
            let op_tok = self.next().unwrap().clone();
            let right = self.parse_additive()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
                line: op_tok.line,
                column: op_tok.column,
            };
            if self.peek_comparison_op().is_some() {
                return Err(self.err_here(
                    "chained comparisons like 'a < b < c' are not supported in v0.2 (split the test with 'if' or use parentheses)",
                ));
            }
        }
        Ok(left)
    }

    fn peek_comparison_op(&self) -> Option<BinOp> {
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::EqEq) => Some(BinOp::Eq),
            Some(TokenKind::NotEq) => Some(BinOp::Ne),
            Some(TokenKind::Lt) => Some(BinOp::Lt),
            Some(TokenKind::LtEq) => Some(BinOp::Le),
            Some(TokenKind::Gt) => Some(BinOp::Gt),
            Some(TokenKind::GtEq) => Some(BinOp::Ge),
            _ => None,
        }
    }

    fn parse_additive(&mut self) -> Result<Expr, Diagnostic> {
        let mut left = self.parse_multiplicative()?;
        let mut links = 0;
        loop {
            let op = match self.peek().map(|t| &t.kind) {
                Some(TokenKind::Plus) => BinOp::Add,
                Some(TokenKind::Minus) => BinOp::Sub,
                _ => break,
            };
            links += 1;
            self.check_chain(links)?;
            let op_tok = self.next().unwrap().clone();
            let right = self.parse_multiplicative()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
                line: op_tok.line,
                column: op_tok.column,
            };
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, Diagnostic> {
        let mut left = self.parse_unary()?;
        let mut links = 0;
        loop {
            let op = match self.peek().map(|t| &t.kind) {
                Some(TokenKind::Star) => BinOp::Mul,
                Some(TokenKind::Slash) => BinOp::Div,
                Some(TokenKind::Percent) => BinOp::Mod,
                _ => break,
            };
            links += 1;
            self.check_chain(links)?;
            let op_tok = self.next().unwrap().clone();
            let right = self.parse_unary()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
                line: op_tok.line,
                column: op_tok.column,
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, Diagnostic> {
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Minus)) {
            let minus_tok = self.next().unwrap().clone();
            // `-9223372036854775808` is i64::MIN: the digit string
            // alone overflows i64, so accept it here, under the
            // minus, where it is representable (audit L2).
            if let Some(tok) = self.peek() {
                if matches!(&tok.kind, TokenKind::Number(s) if s == "9223372036854775808") {
                    let tok = self.next().unwrap().clone();
                    return Ok(Expr::IntLit {
                        value: i64::MIN,
                        line: tok.line,
                        column: tok.column,
                    });
                }
            }
            // `-(9223372036854775808)` too (audit L-G): minus,
            // paren, the digit string, paren — nothing else.
            let is_min_paren = matches!(
                self.tokens.get(self.pos).map(|t| &t.kind),
                Some(TokenKind::LParen)
            ) && matches!(
                self.tokens.get(self.pos + 1).map(|t| &t.kind),
                Some(TokenKind::Number(s)) if s == "9223372036854775808"
            ) && matches!(
                self.tokens.get(self.pos + 2).map(|t| &t.kind),
                Some(TokenKind::RParen)
            );
            if is_min_paren {
                self.next();
                let tok = self.next().unwrap().clone();
                self.next();
                return Ok(Expr::IntLit {
                    value: i64::MIN,
                    line: tok.line,
                    column: tok.column,
                });
            }
            // Count each '-' against the nesting limit: a long
            // minus chain recurses here.
            self.enter()?;
            let expr = self.parse_unary();
            self.leave();
            let expr = expr?;
            return Ok(Expr::Unary {
                op: UnaryOp::Neg,
                expr: Box::new(expr),
                line: minus_tok.line,
                column: minus_tok.column,
            });
        }
        self.parse_postfix()
    }

    /// Indexing binds tightest of all: `a[0] + 1` is `(a[0]) + 1`,
    /// `-a[0]` is `-(a[0])`, and `a[0][1]` indexes a nested array.
    fn parse_postfix(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_primary()?;
        let mut links = 0;
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LBracket)) {
            links += 1;
            self.check_chain(links)?;
            let bracket_tok = self.next().unwrap().clone(); // '['
            let index = self.parse_expr()?;
            self.expect(&TokenKind::RBracket, "']' after the index")?;
            expr = Expr::Index {
                array: Box::new(expr),
                index: Box::new(index),
                line: bracket_tok.line,
                column: bracket_tok.column,
            };
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, Diagnostic> {
        let tok = match self.next() {
            Some(t) => t.clone(),
            None => return Err(self.err_here("expected a value but found end of file")),
        };
        match &tok.kind {
            TokenKind::Number(s) => match s.parse::<i64>() {
                Ok(value) => Ok(Expr::IntLit {
                    value,
                    line: tok.line, column: tok.column,
                }),
                Err(_) => Err(Diagnostic::new(
                    self.file,
                    tok.line,
                    tok.column,
                    format!(
                        "integer '{}' is too large (integers are 64-bit, -9223372036854775808 to 9223372036854775807; a float literal with an exponent holds only about 15-17 significant digits, so it is not an exact substitute)",
                        truncate_literal(s)
                    ),
                )),
            },
            TokenKind::Float(s) => match s.parse::<f64>() {
                // CP5 bound: a literal that overflows f64 is a
                // clean diagnostic, never a silent infinity.
                // Underflow to a subnormal or zero is accepted
                // (the value is finite and stated in README).
                Ok(value) if value.is_finite() => Ok(Expr::FloatLit {
                    value,
                    line: tok.line, column: tok.column,
                }),
                _ => Err(Diagnostic::new(
                    self.file,
                    tok.line,
                    tok.column,
                    format!(
                        "float literal '{}' is out of range (floats are finite 64-bit f64, up to about 1.7976931348623157e308; an overflowing literal is rejected, not rounded to infinity)",
                        truncate_literal(s)
                    ),
                )),
            },
            TokenKind::Str(s) => Ok(Expr::StrLit {
                value: s.clone(),
                line: tok.line, column: tok.column,
            }),
            TokenKind::True => Ok(Expr::BoolLit {
                value: true,
                line: tok.line, column: tok.column,
            }),
            TokenKind::False => Ok(Expr::BoolLit {
                value: false,
                line: tok.line, column: tok.column,
            }),
            TokenKind::Ident(name) => {
                // `alias.member(` is a qualified module call
                // (v3.24); `alias.member` without the call is
                // rejected here, since an alias is not a value
                // and Grass has no member access on values.
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Dot)) {
                    self.next(); // '.'
                    let member_tok = match self.next() {
                        Some(t) => t.clone(),
                        None => {
                            return Err(self.err_here(format!(
                                "expected a function name after '{}.' (e.g. '{}.double(21)') but found end of file",
                                name, name
                            )))
                        }
                    };
                    let member = match &member_tok.kind {
                        TokenKind::Ident(m) => m.clone(),
                        _ => {
                            return Err(Diagnostic::new(
                                self.file,
                                member_tok.line,
                                member_tok.column,
                                format!(
                                    "expected a function name after '{}.' (e.g. '{}.double(21)') but found {} (module members are plain identifiers; builtins are called directly, not through an alias)",
                                    name,
                                    name,
                                    describe_token(&member_tok)
                                ),
                            ))
                        }
                    };
                    if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Dot)) {
                        return Err(self.err_here(format!(
                            "only one '.' in a qualified call: '{}.{}' has no nested modules (import the inner module directly with its own alias)",
                            name, member
                        )));
                    }
                    if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LParen)) {
                        return Err(Diagnostic::new(
                            self.file,
                            tok.line,
                            tok.column,
                            format!(
                                "'{}.{}' is not a value: a module function must be called (write '{}.{}(...)'); an alias is not a value either, and Grass has no member access on values (maps use m[\"k\"])",
                                name, member, name, member
                            ),
                        ));
                    }
                    self.next(); // '('
                    let mut args = Vec::new();
                    if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
                        loop {
                            args.push(self.parse_expr()?);
                            if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                                self.next();
                                continue;
                            }
                            break;
                        }
                    }
                    self.expect(&TokenKind::RParen, "')' to close the call arguments")?;
                    if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Dot)) {
                        return Err(self.err_here(format!(
                            "only one '.' in a qualified call: '{}.{}' has no nested modules (import the inner module directly with its own alias)",
                            name, member
                        )));
                    }
                    return Ok(Expr::QualifiedCall {
                        alias: name.clone(),
                        member,
                        args,
                        line: tok.line,
                        column: tok.column,
                    });
                }
                // `name(` is a call; a bare `name` is a variable.
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LParen)) {
                    self.next(); // '('
                    let mut args = Vec::new();
                    if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
                        loop {
                            args.push(self.parse_expr()?);
                            if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                                self.next();
                                continue;
                            }
                            break;
                        }
                    }
                    self.expect(&TokenKind::RParen, "')' to close the call arguments")?;
                    Ok(Expr::Call {
                        name: name.clone(),
                        label: None,
                        args,
                        line: tok.line, column: tok.column,
                    })
                } else {
                    Ok(Expr::Var {
                        name: name.clone(),
                        line: tok.line, column: tok.column,
                    })
                }
            }
            TokenKind::LParen => {
                let expr = self.parse_expr()?;
                self.expect(&TokenKind::RParen, "')' to close the parenthesised value")?;
                Ok(expr)
            }
            TokenKind::LBracket => {
                // An array literal: `[1, 2, 3]`, or `[]` for empty.
                let mut elems = Vec::new();
                if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBracket)) {
                    loop {
                        elems.push(self.parse_expr()?);
                        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                            self.next();
                            continue;
                        }
                        break;
                    }
                }
                self.expect(&TokenKind::RBracket, "']' to close the array literal")?;
                Ok(Expr::ArrayLit {
                    elems,
                    line: tok.line, column: tok.column,
                })
            }
            TokenKind::LBrace => {
                // A map literal: `{"a": 1, "b": 2}`, or `{}` for
                // empty. `{` in expression position can only start
                // a map — blocks appear after `if`/`while`/`for`/
                // `fn` headers, never where a value is expected, so
                // there is no ambiguity to resolve.
                let mut entries = Vec::new();
                if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBrace)) {
                    loop {
                        let key = self.parse_expr()?;
                        self.expect(
                            &TokenKind::Colon,
                            "':' between the key and the value in a map literal",
                        )?;
                        let value = self.parse_expr()?;
                        entries.push((key, value));
                        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                            self.next();
                            continue;
                        }
                        break;
                    }
                }
                self.expect(&TokenKind::RBrace, "'}' to close the map literal")?;
                Ok(Expr::MapLit {
                    entries,
                    line: tok.line, column: tok.column,
                })
            }
            TokenKind::Has | TokenKind::Del => {
                // The builtins `has(m, k)` / `del(m, k)` (v2.1).
                // Keywords, parsed here rather than as calls — they
                // can never be user functions.
                let is_has = matches!(tok.kind, TokenKind::Has);
                let name = if is_has { "has" } else { "del" };
                self.expect(&TokenKind::LParen, &format!("'(' after '{}'", name))?;
                let map = self.parse_expr()?;
                self.expect(
                    &TokenKind::Comma,
                    &format!("',' between the map and the key in {}(...)", name),
                )?;
                let key = self.parse_expr()?;
                self.expect(
                    &TokenKind::RParen,
                    &format!("')' after the key in {}(...)", name),
                )?;
                if is_has {
                    Ok(Expr::Has {
                        map: Box::new(map),
                        key: Box::new(key),
                        line: tok.line, column: tok.column,
                    })
                } else {
                    Ok(Expr::Del {
                        map: Box::new(map),
                        key: Box::new(key),
                        line: tok.line, column: tok.column,
                    })
                }
            }
            TokenKind::JsonParse
            | TokenKind::JsonStringify
            | TokenKind::JsonKind
            | TokenKind::JsonGet
            | TokenKind::JsonAt
            | TokenKind::JsonLen
            | TokenKind::JsonHas
            | TokenKind::JsonAsInt
            | TokenKind::JsonAsFloat
            | TokenKind::JsonAsString
            | TokenKind::JsonAsBool
            | TokenKind::JsonIsNull
            | TokenKind::IsError
            | TokenKind::ErrorMessage
            | TokenKind::WithContext
            | TokenKind::ExpectOk
            | TokenKind::JsonObj
            | TokenKind::JsonArr
            | TokenKind::JsonNull
            | TokenKind::JsonFromString
            | TokenKind::JsonFromInt
            | TokenKind::JsonFromFloat
            | TokenKind::JsonFromBool
            | TokenKind::JsonSet
            | TokenKind::JsonPush
            | TokenKind::JsonDel => {
                let op = match tok.kind {
                    TokenKind::JsonParse => JsonOp::Parse,
                    TokenKind::JsonStringify => JsonOp::Stringify,
                    TokenKind::JsonKind => JsonOp::Kind,
                    TokenKind::JsonGet => JsonOp::Get,
                    TokenKind::JsonAt => JsonOp::At,
                    TokenKind::JsonLen => JsonOp::Len,
                    TokenKind::JsonHas => JsonOp::Has,
                    TokenKind::JsonAsInt => JsonOp::AsInt,
                    TokenKind::JsonAsFloat => JsonOp::AsFloat,
                    TokenKind::JsonAsString => JsonOp::AsString,
                    TokenKind::JsonAsBool => JsonOp::AsBool,
                    TokenKind::JsonIsNull => JsonOp::IsNull,
                    TokenKind::IsError => JsonOp::IsError,
                    TokenKind::ErrorMessage => JsonOp::ErrorMessage,
                    TokenKind::WithContext => JsonOp::WithContext,
                    TokenKind::ExpectOk => JsonOp::ExpectOk,
                    TokenKind::JsonObj => JsonOp::Obj,
                    TokenKind::JsonArr => JsonOp::Arr,
                    TokenKind::JsonNull => JsonOp::Null,
                    TokenKind::JsonFromString => JsonOp::FromString,
                    TokenKind::JsonFromInt => JsonOp::FromInt,
                    TokenKind::JsonFromFloat => JsonOp::FromFloat,
                    TokenKind::JsonFromBool => JsonOp::FromBool,
                    TokenKind::JsonSet => JsonOp::Set,
                    TokenKind::JsonPush => JsonOp::Push,
                    _ => JsonOp::Del,
                };
                let name = op.name();
                self.expect(&TokenKind::LParen, &format!("'(' after '{}'", name))?;
                let mut args = Vec::new();
                for i in 0..op.arity() {
                    if i > 0 {
                        // The two-argument wording is the
                        // established diagnostic; three
                        // arguments (json_set) generalise it.
                        let between = if op.arity() == 2 {
                            "the two arguments"
                        } else {
                            "the arguments"
                        };
                        self.expect(
                            &TokenKind::Comma,
                            &format!("',' between {} in {}(...)", between, name),
                        )?;
                    }
                    args.push(self.parse_expr()?);
                }
                // Zero-argument constructors follow args() /
                // read_stdin() ("after the arguments"); the
                // established one/two-argument wording is
                // singular and stays byte-identical.
                let after = if op.arity() == 0 {
                    "the arguments"
                } else {
                    "the argument"
                };
                self.expect(
                    &TokenKind::RParen,
                    &format!("')' after {} in {}(...)", after, name),
                )?;
                Ok(Expr::JsonBuiltin {
                    op,
                    args,
                    line: tok.line, column: tok.column,
                })
            }
            TokenKind::HttpGet
            | TokenKind::HttpPostJson
            | TokenKind::HttpGetH
            | TokenKind::HttpPostJsonH => {
                let op = match tok.kind {
                    TokenKind::HttpGet => HttpOp::Get,
                    TokenKind::HttpPostJson => HttpOp::PostJson,
                    TokenKind::HttpGetH => HttpOp::GetH,
                    _ => HttpOp::PostJsonH,
                };
                let name = op.name();
                self.expect(&TokenKind::LParen, &format!("'(' after '{}'", name))?;
                let mut args = vec![self.parse_expr()?];
                for _ in 1..op.arity() {
                    self.expect(
                        &TokenKind::Comma,
                        &format!("',' between the arguments in {}(...)", name),
                    )?;
                    args.push(self.parse_expr()?);
                }
                self.expect(&TokenKind::RParen, &format!("')' after the arguments in {}(...)", name))?;
                Ok(Expr::HttpBuiltin {
                    op,
                    args,
                    line: tok.line, column: tok.column,
                })
            }
            TokenKind::MathPi | TokenKind::MathE => Ok(Expr::SysBuiltin {
                op: if tok.kind == TokenKind::MathPi {
                    SysOp::MathPi
                } else {
                    SysOp::MathE
                },
                args: Vec::new(),
                line: tok.line,
                column: tok.column,
            }),
            TokenKind::Args
            | TokenKind::Env
            | TokenKind::ReadFile
            | TokenKind::WriteFile
            | TokenKind::SleepMs
            | TokenKind::Concat
            | TokenKind::Contains
            | TokenKind::StartsWith
            | TokenKind::Trim
            | TokenKind::ToInt
            | TokenKind::ExitCode
            | TokenKind::Eprint
            | TokenKind::NowMs
            | TokenKind::ToString
            | TokenKind::Split
            | TokenKind::Join
            | TokenKind::ListDir
            | TokenKind::Substring
            | TokenKind::Replace
            | TokenKind::PathJoin
            | TokenKind::FileExists
            | TokenKind::Mkdir
            | TokenKind::RemoveFile
            | TokenKind::AppendFile
            | TokenKind::ReadStdin
            | TokenKind::FormatMs
            | TokenKind::ToFloat
            | TokenKind::FloatToInt
            | TokenKind::FloatToString
            | TokenKind::Assert
            | TokenKind::Exec
            | TokenKind::Pow
            | TokenKind::Sqrt
            | TokenKind::Log
            | TokenKind::Exp
            | TokenKind::Floor
            | TokenKind::Ceil
            | TokenKind::Round
            | TokenKind::Abs
            | TokenKind::Min
            | TokenKind::Max
            | TokenKind::Sin
            | TokenKind::Cos
            | TokenKind::Tan
            | TokenKind::Atan2
            | TokenKind::RngSeed
            | TokenKind::RngNext
            | TokenKind::RngRange
            | TokenKind::RngFloat
            => {
                let op = match tok.kind {
                    TokenKind::Args => SysOp::Args,
                    TokenKind::Env => SysOp::Env,
                    TokenKind::ReadFile => SysOp::ReadFile,
                    TokenKind::WriteFile => SysOp::WriteFile,
                    TokenKind::SleepMs => SysOp::SleepMs,
                    TokenKind::Concat => SysOp::Concat,
                    TokenKind::Contains => SysOp::Contains,
                    TokenKind::StartsWith => SysOp::StartsWith,
                    TokenKind::Trim => SysOp::Trim,
                    TokenKind::ToInt => SysOp::ToInt,
                    TokenKind::ExitCode => SysOp::ExitCode,
                    TokenKind::Eprint => SysOp::Eprint,
                    TokenKind::NowMs => SysOp::NowMs,
                    TokenKind::ToString => SysOp::ToString,
                    TokenKind::Split => SysOp::Split,
                    TokenKind::Join => SysOp::Join,
                    TokenKind::Substring => SysOp::Substring,
                    TokenKind::Replace => SysOp::Replace,
                    TokenKind::PathJoin => SysOp::PathJoin,
                    TokenKind::FileExists => SysOp::FileExists,
                    TokenKind::Mkdir => SysOp::Mkdir,
                    TokenKind::RemoveFile => SysOp::RemoveFile,
                    TokenKind::AppendFile => SysOp::AppendFile,
                    TokenKind::ReadStdin => SysOp::ReadStdin,
                    TokenKind::FormatMs => SysOp::FormatMs,
                    TokenKind::ToFloat => SysOp::ToFloat,
                    TokenKind::FloatToInt => SysOp::FloatToInt,
                    TokenKind::FloatToString => SysOp::FloatToString,
                    TokenKind::Assert => SysOp::Assert,
                    TokenKind::Exec => SysOp::Exec,
                    TokenKind::Pow => SysOp::Pow,
                    TokenKind::Sqrt => SysOp::Sqrt,
                    TokenKind::Log => SysOp::Log,
                    TokenKind::Exp => SysOp::Exp,
                    TokenKind::Floor => SysOp::Floor,
                    TokenKind::Ceil => SysOp::Ceil,
                    TokenKind::Round => SysOp::Round,
                    TokenKind::Abs => SysOp::Abs,
                    TokenKind::Min => SysOp::Min,
                    TokenKind::Max => SysOp::Max,
                    TokenKind::Sin => SysOp::Sin,
                    TokenKind::Cos => SysOp::Cos,
                    TokenKind::Tan => SysOp::Tan,
                    TokenKind::Atan2 => SysOp::Atan2,
                    TokenKind::RngSeed => SysOp::RngSeed,
                    TokenKind::RngNext => SysOp::RngNext,
                    TokenKind::RngRange => SysOp::RngRange,
                    TokenKind::RngFloat => SysOp::RngFloat,

                    _ => SysOp::ListDir,
                };
                let name = op.name();
                self.expect(&TokenKind::LParen, &format!("'(' after '{}'", name))?;
                let mut args = Vec::new();
                for i in 0..op.arity() {
                    if i > 0 {
                        self.expect(
                            &TokenKind::Comma,
                            &format!("',' between the arguments in {}(...)", name),
                        )?;
                    }
                    args.push(self.parse_expr()?);
                }
                self.expect(&TokenKind::RParen, &format!("')' after the arguments in {}(...)", name))?;
                Ok(Expr::SysBuiltin {
                    op,
                    args,
                    line: tok.line, column: tok.column,
                })
            }
            TokenKind::Push => {
                self.expect(&TokenKind::LParen, "'(' after 'push'")?;
                let array = self.parse_expr()?;
                self.expect(&TokenKind::Comma, "',' between the array and the value in push(...)")?;
                let value = self.parse_expr()?;
                self.expect(&TokenKind::RParen, "')' after the value in push(...)")?;
                Ok(Expr::Push {
                    array: Box::new(array),
                    value: Box::new(value),
                    line: tok.line, column: tok.column,
                })
            }
            TokenKind::Clone => {
                self.expect(&TokenKind::LParen, "'(' after 'clone'")?;
                let value = self.parse_expr()?;
                self.expect(&TokenKind::RParen, "')' after the value in clone(...)")?;
                Ok(Expr::Clone {
                    value: Box::new(value),
                    line: tok.line, column: tok.column,
                })
            }
            TokenKind::Len => {
                // The builtin `len(x)`. A keyword, so it is parsed
                // here rather than as a call — it can never be a
                // user function.
                self.expect(&TokenKind::LParen, "'(' after 'len'")?;
                let value = self.parse_expr()?;
                self.expect(&TokenKind::RParen, "')' after the value in len(...)")?;
                Ok(Expr::Len {
                    value: Box::new(value),
                    line: tok.line, column: tok.column,
                })
            }
            TokenKind::Dot => Err(Diagnostic::new(
                self.file,
                tok.line,
                tok.column,
                "unexpected '.' here: a float literal starts with a digit (write '0.5', not '.5'), and '.' only separates a module alias from a member in a call like 'lib.double(21)'",
            )),
            _ => Err(Diagnostic::new(
                self.file,
                tok.line,
                tok.column,
                format!(
                    "expected a value but found {} (values: numbers, strings, true/false, variables, arrays '[...]', maps '{{...}}', 'len(...)', 'push(...)', 'has(...)', 'del(...)', 'json_parse(...)', 'http_get(...)', 'args()', 'env(...)', 'read_file(...)', 'concat(...)', '(...)', 'if ...')",
                    describe_token(&tok)
                ),
            )),
        }
    }
}

/// Parse tokens into a program.
pub fn parse(file: &str, tokens: &[Token]) -> Result<Program, Diagnostic> {
    Parser::new(file, tokens).parse_program()
}

/// Parse tokens into an imported module (no `main` allowed).
pub fn parse_module(file: &str, tokens: &[Token]) -> Result<Module, Diagnostic> {
    Parser::new(file, tokens).parse_module()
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

    /// `main`'s statement list (main always has a block body).
    fn main_block(prog: &Program) -> &Vec<Stmt> {
        match &prog.main_fn.body {
            FnBody::Block(body) => body,
            FnBody::Expr(_) => panic!("main must have a block body"),
        }
    }

    #[test]
    fn parses_namespaced_import_and_qualified_call() {
        // v3.24: `import "..." as lib` records the alias,
        // `lib.double(21)` is a QualifiedCall, and the
        // malformed shapes name the fix at parse time.
        let prog = parse_ok(
            "import \"lib.grass\" as lib\nimport \"math\" as m\nfn main() { print(lib.double(m.triple(14))) }\n",
        );
        assert_eq!(prog.imports.len(), 2);
        assert_eq!(prog.imports[0].alias.as_deref(), Some("lib"));
        assert_eq!(prog.imports[1].alias.as_deref(), Some("m"));
        match &main_block(&prog)[0] {
            Stmt::Print { expr, .. } => match expr {
                Expr::QualifiedCall {
                    alias,
                    member,
                    args,
                    ..
                } => {
                    assert_eq!((alias.as_str(), member.as_str()), ("lib", "double"));
                    assert_eq!(args.len(), 1);
                }
                other => panic!("expected qualified call, got {other:?}"),
            },
            other => panic!("expected print, got {other:?}"),
        }
        for (src, want) in [
            (
                "import \"lib.grass\" lib\nfn main() { print(1) }\n",
                "as lib",
            ),
            (
                "import \"lib.grass\" as fn\nfn main() { print(1) }\n",
                "alias name after 'as'",
            ),
            (
                "import \"lib.grass\" as as\nfn main() { print(1) }\n",
                "alias name after 'as'",
            ),
            (
                "import \"lib.grass\" as lib\nfn main() { print(lib.double) }\n",
                "is not a value",
            ),
        ] {
            let d = parse_err(src);
            assert!(d.message.contains(want), "{src:?}: {}", d.message);
        }
    }

    #[test]
    fn parses_pub_fn_contextual() {
        // v3.27: `pub fn` records is_pub; `pub` stays an
        // ordinary identifier elsewhere (function name,
        // variable), and the malformed shapes name the fix.
        let prog = parse_ok(
            "fn helper(x) => x + 1\npub fn api(x) => helper(x)\nfn pub(x) => x + 2\nfn main() {\n    pub := api(40)\n    print(pub)\n}\n",
        );
        let flags: Vec<(&str, bool)> = prog
            .functions
            .iter()
            .map(|f| (f.name.as_str(), f.is_pub))
            .collect();
        assert_eq!(flags, [("helper", false), ("api", true), ("pub", false)]);
        for (src, want) in [
            (
                "pub fn main() { print(1) }\n",
                "'pub fn main' is not allowed",
            ),
            ("pub x := 1\nfn main() { print(1) }\n", "'pub' only marks"),
            (
                "pub pub fn f(x) => x\nfn main() { print(f(1)) }\n",
                "'pub' only marks",
            ),
            // Whitespace does not matter: this is still
            // `pub fn main`.
            ("pub\nfn main() { print(1) }\n", "'pub fn main'"),
        ] {
            let d = parse_err(src);
            assert!(d.message.contains(want), "{src:?}: {}", d.message);
        }
    }

    #[test]
    fn parses_hello_world() {
        let prog = parse_ok("fn main() {\n    print(\"Hello, Grass\")\n}\n");
        assert_eq!(prog.main_fn.name, "main");
        assert!(prog.functions.is_empty());
        match &prog.main_fn.body {
            FnBody::Block(body) => {
                assert_eq!(body.len(), 1);
                match &body[0] {
                    Stmt::Print { expr, .. } => match expr {
                        Expr::StrLit { value, .. } => assert_eq!(value, "Hello, Grass"),
                        other => panic!("expected string literal, got {other:?}"),
                    },
                    other => panic!("expected print, got {other:?}"),
                }
            }
            FnBody::Expr(_) => panic!("main must have a block body"),
        }
    }

    #[test]
    fn parses_any_string_and_multiple_prints() {
        // Audit F4: this superset is intended behaviour.
        let prog = parse_ok("fn main() { print(\"Hi\") print(\"Bye\"); }");
        match &prog.main_fn.body {
            FnBody::Block(body) => assert_eq!(body.len(), 2),
            FnBody::Expr(_) => panic!("main must have a block body"),
        }
    }

    #[test]
    fn parses_function_definition_and_call() {
        let prog = parse_ok("fn square(x) => x * x\nfn main() { print(square(7)) }");
        assert_eq!(prog.functions.len(), 1);
        assert_eq!(prog.functions[0].name, "square");
        assert_eq!(prog.functions[0].params, vec!["x".to_string()]);
        assert!(matches!(prog.functions[0].body, FnBody::Expr(_)));
        match &prog.main_fn.body {
            FnBody::Block(body) => match &body[0] {
                Stmt::Print { expr, .. } => match expr {
                    Expr::Call { name, args, .. } => {
                        assert_eq!(name, "square");
                        assert_eq!(args.len(), 1);
                    }
                    other => panic!("expected a call, got {other:?}"),
                },
                other => panic!("expected print, got {other:?}"),
            },
            FnBody::Expr(_) => panic!("main must have a block body"),
        }
    }

    #[test]
    fn parses_forward_reference() {
        // main may call a function defined AFTER it in the file.
        let prog = parse_ok("fn main() { print(double(21)) }\nfn double(x) => x * 2");
        assert_eq!(prog.functions.len(), 1);
        assert_eq!(prog.functions[0].name, "double");
    }

    #[test]
    fn parses_recursive_function() {
        let prog =
            parse_ok("fn fib(n) => if n < 2 { n } else { fib(n - 1) + fib(n - 2) }\nfn main() { print(fib(10)) }");
        assert_eq!(prog.functions.len(), 1);
        assert_eq!(prog.functions[0].params, vec!["n".to_string()]);
    }

    #[test]
    fn parses_block_bodied_function() {
        // v0.9: block bodies with `return` are legal for any function.
        let prog = parse_ok("fn other() { return 1 }\nfn main() { print(other()) }");
        assert_eq!(prog.functions.len(), 1);
    }

    #[test]
    fn rejects_duplicate_function() {
        let d = parse_err("fn f(x) => x\nfn f(y) => y\nfn main() { print(1) }");
        assert!(d.message.contains("already defined"), "{d:?}");
    }

    #[test]
    fn rejects_duplicate_parameter() {
        let d = parse_err("fn f(x, x) => x\nfn main() { print(1) }");
        assert!(d.message.contains("duplicate parameter"), "{d:?}");
    }

    #[test]
    fn rejects_main_with_parameters() {
        let d = parse_err("fn main(x) { print(x) }");
        assert!(d.message.contains("takes no parameters"), "{d:?}");
    }

    #[test]
    fn rejects_main_with_arrow_body() {
        let d = parse_err("fn main() => 1");
        assert!(d.message.contains("'{'"), "{d:?}");
    }

    #[test]
    fn rejects_missing_main() {
        let d = parse_err("fn f(x) => x");
        assert!(d.message.contains("no 'fn main'"), "{d:?}");
    }

    #[test]
    fn parses_print_of_number() {
        // v0.1 rejected print(42); v0.2 numbers are real values.
        let prog = parse_ok("fn main() { print(42) }");
        match &main_block(&prog)[0] {
            Stmt::Print { expr, .. } => match expr {
                Expr::IntLit { value, .. } => assert_eq!(*value, 42),
                other => panic!("expected int literal, got {other:?}"),
            },
            other => panic!("expected print, got {other:?}"),
        }
    }

    #[test]
    fn parses_declaration_and_precedence() {
        // * binds tighter than +: 1 + 2 * 3 is 1 + (2 * 3).
        let prog = parse_ok("fn main() { x := 1 + 2 * 3 }");
        match &main_block(&prog)[0] {
            Stmt::Decl { name, value, .. } => {
                assert_eq!(name, "x");
                match value {
                    Expr::Binary {
                        op: BinOp::Add,
                        left,
                        right,
                        ..
                    } => {
                        assert!(matches!(&**left, Expr::IntLit { value: 1, .. }));
                        assert!(matches!(&**right, Expr::Binary { op: BinOp::Mul, .. }));
                    }
                    other => panic!("expected + at the top, got {other:?}"),
                }
            }
            other => panic!("expected declaration, got {other:?}"),
        }
    }

    #[test]
    fn parses_let_immutable_and_mut() {
        // v0.4: `let x = ...` is immutable, `let mut x = ...` is not.
        let prog = parse_ok("fn main() { let x = 1 let mut y = 2 }");
        match &main_block(&prog)[..] {
            [Stmt::Decl {
                name: n1,
                mutable: m1,
                ..
            }, Stmt::Decl {
                name: n2,
                mutable: m2,
                ..
            }] => {
                assert_eq!(n1, "x");
                assert!(!m1, "let must be immutable");
                assert_eq!(n2, "y");
                assert!(*m2, "let mut must be mutable");
            }
            other => panic!("expected two declarations, got {other:?}"),
        }
    }

    #[test]
    fn colon_eq_decl_is_mutable() {
        // v0.4 option A: `:=` is the mutable shorthand, same as `let mut`.
        let prog = parse_ok("fn main() { x := 1 }");
        match &main_block(&prog)[0] {
            Stmt::Decl { mutable, .. } => assert!(*mutable, ":= must be mutable"),
            other => panic!("expected declaration, got {other:?}"),
        }
    }

    #[test]
    fn rejects_let_without_equals() {
        let d = parse_err("fn main() { let x 1 }");
        assert!(d.message.contains("'='"), "{d:?}");
    }

    #[test]
    fn rejects_let_without_name() {
        let d = parse_err("fn main() { let = 1 }");
        assert!(d.message.contains("variable name"), "{d:?}");
    }

    #[test]
    fn decl_column_is_accurate() {
        // v0.4: AST nodes carry columns, so a declaration on line 2
        // starting at column 5 reports (2, 5), not (2, 1).
        let prog = parse_ok("fn main() {\n    x := 1\n}");
        match &main_block(&prog)[0] {
            Stmt::Decl { line, column, .. } => assert_eq!((*line, *column), (2, 5)),
            other => panic!("expected declaration, got {other:?}"),
        }
    }

    #[test]
    fn parses_subtraction_left_associative() {
        // 10 - 2 - 3 is (10 - 2) - 3, not 10 - (2 - 3).
        let prog = parse_ok("fn main() { x := 10 - 2 - 3 }");
        match &main_block(&prog)[0] {
            Stmt::Decl { value, .. } => match value {
                Expr::Binary {
                    op: BinOp::Sub,
                    left,
                    ..
                } => assert!(matches!(&**left, Expr::Binary { op: BinOp::Sub, .. })),
                other => panic!("expected - at the top, got {other:?}"),
            },
            other => panic!("expected declaration, got {other:?}"),
        }
    }

    #[test]
    fn parses_if_else_and_while() {
        let prog = parse_ok(
            "fn main() { i := 0 while i < 3 { i = i + 1 } if i == 3 { print(\"three\") } else { print(i) } }",
        );
        let body = main_block(&prog);
        assert_eq!(body.len(), 3);
        assert!(matches!(body[0], Stmt::Decl { .. }));
        assert!(matches!(body[1], Stmt::While { .. }));
        match &body[2] {
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                assert_eq!(then_body.len(), 1);
                assert_eq!(else_body.len(), 1);
            }
            other => panic!("expected if statement, got {other:?}"),
        }
    }

    #[test]
    fn parses_else_if_chain() {
        let prog = parse_ok(
            "fn main() { if x == 1 { print(\"one\") } else if x == 2 { print(\"two\") } else { print(\"other\") } }",
        );
        match &main_block(&prog)[0] {
            Stmt::If { else_body, .. } => {
                assert_eq!(else_body.len(), 1);
                assert!(matches!(else_body[0], Stmt::If { .. }));
            }
            other => panic!("expected if statement, got {other:?}"),
        }
    }

    #[test]
    fn parses_if_expression() {
        let prog = parse_ok("fn main() { s := if x >= 18 { \"adult\" } else { \"minor\" } }");
        match &main_block(&prog)[0] {
            Stmt::Decl { value, .. } => assert!(matches!(value, Expr::If { .. })),
            other => panic!("expected declaration, got {other:?}"),
        }
    }

    #[test]
    fn rejects_if_expression_without_else() {
        let d = parse_err("fn main() { s := if x { 1 } }");
        assert!(d.message.contains("'else'"), "{d:?}");
    }

    #[test]
    fn rejects_chained_comparison() {
        let d = parse_err("fn main() { b := 1 < 2 < 3 }");
        assert!(d.message.contains("chained comparisons"), "{d:?}");
    }

    #[test]
    fn rejects_number_too_large() {
        let d = parse_err("fn main() { x := 99999999999999999999999 }");
        assert!(d.message.contains("too large"), "{d:?}");
    }

    #[test]
    fn rejects_code_after_main() {
        // v0.3: functions may follow main, but a bare statement may not.
        let d = parse_err("fn main() { print(\"x\") } print(\"y\")");
        assert!(d.message.contains("expected 'fn'"), "{d:?}");
    }

    #[test]
    fn rejects_empty_main() {
        let d = parse_err("fn main() {}");
        assert!(d.message.contains("empty"), "{d:?}");
    }

    #[test]
    fn rejects_empty_file() {
        let tokens = lex("test.grass", "").expect("lex empty must succeed");
        let d = parse("test.grass", &tokens).expect_err("empty file must fail");
        assert!(d.message.contains("empty file"), "{d:?}");
    }

    #[test]
    fn rejects_keyword_as_function_name() {
        // Audit F5: the error must name the token found in the name
        // position ('print'), not the token after it ('(').
        let d = parse_err("fn print() { print(\"x\") }");
        assert!(d.message.contains("but found 'print'"), "{d:?}");
        assert_eq!((d.line, d.column), (1, 4));
    }

    #[test]
    fn rejects_number_as_function_name() {
        // Audit F5: same, for a number in the name position.
        let d = parse_err("fn 42() { print(\"x\") }");
        assert!(d.message.contains("but found number '42'"), "{d:?}");
        assert_eq!((d.line, d.column), (1, 4));
    }

    #[test]
    fn parses_array_literal_index_and_len() {
        // v0.5: `[1, 2, 3]`, `a[0]`, `len(a)`.
        let prog = parse_ok("fn main() { a := [1, 2, 3] print(a[0] + len(a)) }");
        let body = main_block(&prog);
        match &body[0] {
            Stmt::Decl { value, .. } => match value {
                Expr::ArrayLit { elems, .. } => assert_eq!(elems.len(), 3),
                other => panic!("expected array literal, got {other:?}"),
            },
            other => panic!("expected declaration, got {other:?}"),
        }
        match &body[1] {
            Stmt::Print { expr, .. } => match expr {
                Expr::Binary { left, right, .. } => {
                    assert!(matches!(&**left, Expr::Index { .. }));
                    assert!(matches!(&**right, Expr::Len { .. }));
                }
                other => panic!("expected +, got {other:?}"),
            },
            other => panic!("expected print, got {other:?}"),
        }
    }

    #[test]
    fn parses_empty_and_nested_arrays() {
        let prog = parse_ok("fn main() { a := [] b := [[1], [2, 3]] print(b[1][0]) }");
        let body = main_block(&prog);
        match &body[0] {
            Stmt::Decl { value, .. } => match value {
                Expr::ArrayLit { elems, .. } => assert!(elems.is_empty()),
                other => panic!("expected empty array, got {other:?}"),
            },
            other => panic!("expected declaration, got {other:?}"),
        }
        match &body[2] {
            Stmt::Print { expr, .. } => match expr {
                Expr::Index { array, .. } => {
                    assert!(matches!(&**array, Expr::Index { .. }), "nested index");
                }
                other => panic!("expected index, got {other:?}"),
            },
            other => panic!("expected print, got {other:?}"),
        }
    }

    #[test]
    fn parses_index_assignment() {
        let prog = parse_ok("fn main() { a := [1, 2] a[0] = 9 }");
        match &main_block(&prog)[1] {
            Stmt::IndexAssign { name, .. } => assert_eq!(name, "a"),
            other => panic!("expected index assignment, got {other:?}"),
        }
    }

    #[test]
    fn rejects_unclosed_array_literal() {
        let d = parse_err("fn main() { a := [1, 2 }");
        assert!(d.message.contains("']'"), "{d:?}");
    }

    #[test]
    fn rejects_len_as_variable() {
        // `len` is a keyword: it cannot name a variable.
        let d = parse_err("fn main() { len := 5 }");
        assert!(d.message.contains("expected a statement"), "{d:?}");
    }

    #[test]
    fn parses_map_literals_and_builtins() {
        // v2.1: literal, empty, nested, dynamic key, has/del, and a
        // map as an if-expression branch value.
        let prog = parse_ok(
            "fn main() { m := {\"a\": 1, \"b\": 2} e := {} n := {\"x\": {\"y\": 3}} \
             k := \"a\" d := {k: m[\"a\"]} print(has(m, \"a\")) r := del(m, \"b\") \
             s := if true { {\"z\": 9} } else { e } print(s) }",
        );
        let body = main_block(&prog);
        match &body[0] {
            Stmt::Decl { value, .. } => match value {
                Expr::MapLit { entries, .. } => assert_eq!(entries.len(), 2),
                other => panic!("expected map literal, got {other:?}"),
            },
            other => panic!("expected declaration, got {other:?}"),
        }
        match &body[1] {
            Stmt::Decl { value, .. } => match value {
                Expr::MapLit { entries, .. } => assert!(entries.is_empty()),
                other => panic!("expected empty map, got {other:?}"),
            },
            other => panic!("expected declaration, got {other:?}"),
        }
        match &body[5] {
            Stmt::Print { expr, .. } => {
                assert!(matches!(expr, Expr::Has { .. }), "has builtin: {expr:?}")
            }
            other => panic!("expected print, got {other:?}"),
        }
        match &body[6] {
            Stmt::Decl { value, .. } => {
                assert!(matches!(value, Expr::Del { .. }), "del builtin: {value:?}")
            }
            other => panic!("expected declaration, got {other:?}"),
        }
    }

    #[test]
    fn rejects_map_literal_without_colon() {
        let d = parse_err("fn main() { m := {\"a\" 1} }");
        assert!(d.message.contains("':'"), "{d:?}");
    }

    #[test]
    fn rejects_has_as_variable() {
        // `has`/`del` are keywords now (v2.1): they cannot name
        // variables — a documented minor-version grammar change.
        let d = parse_err("fn main() { has := 5 }");
        assert!(d.message.contains("expected a statement"), "{d:?}");
    }

    #[test]
    fn empty_main_points_at_closing_brace() {
        // Audit F5 (INFO part): the empty-main error used to point at
        // 1:1; it must point at the closing brace instead.
        let d = parse_err("fn main() {\n}");
        assert!(d.message.contains("empty"), "{d:?}");
        assert_eq!((d.line, d.column), (2, 1));
    }
}
