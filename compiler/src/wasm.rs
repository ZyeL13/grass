//! WebAssembly target (v3.20): `grass build --target wasm32`.
//!
//! A minimal, honest subset — not the whole language. Cranelift
//! compiles WebAssembly *to* native code; it does not emit a
//! `.wasm` module, so this backend is a small hand-rolled encoder
//! over the typed HIR (no new dependency, which matters on the
//! phone). The native pipeline (RC placement, Grass IR, Cranelift,
//! C runtimes, `cc` link) is untouched; this module is a second
//! consumer of the same HIR the typechecker produced, so inference,
//! mutability and definite-assignment errors are identical on both
//! targets.
//!
//! Supported subset (the whole program, unused functions included —
//! every function is emitted):
//!
//! - Values: 64-bit integers, booleans, f64 floats, strings. Every
//!   value rides in one i64 word, exactly like the native scalar
//!   representation (floats as their bit pattern, strings as a
//!   pointer into linear memory), which is what makes polymorphic
//!   functions (`fn id(x) => x`) work at any scalar/string type
//!   with a single wasm function.
//! - Statements: declarations, assignment, `if`/`else`, `while`,
//!   `break`, `continue`, `return`, `print` of an int, bool, float
//!   or string.
//! - Expressions: literals, variables, unary `-`, arithmetic and
//!   comparisons (int and float), short-circuit `&&`/`||`, string
//!   `==`/`!=`, `if` as a value, calls (recursion included).
//! - Builtins: `len` (string only), `concat`, `contains`,
//!   `starts_with`, `to_string`, `to_float`, `float_to_int`,
//!   `eprint`, `assert`, `exit_code`.
//!
//! Everything else — arrays, maps, JSON, HTTP, `for`, indexing,
//! `push`/`has`/`del`/`clone`, and every other builtin — is a
//! compile error naming the construct (see `check_subset`, which
//! runs on the AST so the diagnostic carries line and column; the
//! HIR walk in `emit` repeats the checks as a backstop). Nothing
//! unsupported is silently dropped or approximated.
//!
//! Host contract: the module exports `memory` and `main`
//! (`() -> ()`) and imports only what the program uses, from module
//! `env`: `print_int(i64)`, `print_bool(i32)`, `print_float(f64)`,
//! `print_string(ptr, len)`, `eprint_string(ptr, len)`,
//! `assert_fail(msg_ptr, msg_len, loc_ptr, loc_len)`,
//! `exit_code(i64)` (argument already clamped to 0..=255; the host
//! must not return), and `fmod(f64, f64) -> f64` (only when float
//! `%` is used — wasm has no fmod instruction). Print imports are
//! expected to add the newline, like native `print`. Float
//! formatting is the host's job; `examples/wasm-host.mjs` is a
//! Node host that reproduces the native shortest-round-trip format.
//! There is no WASI: no files, env, args, clock or network.
//!
//! Strings in linear memory are length-prefixed: an i32 byte length
//! followed by the UTF-8 bytes (no NUL terminator; `len` counts
//! bytes, as native). Literals live in a data segment from offset
//! 1024, deduplicated. `concat`/`to_string` results come from a
//! bump allocator over the exported memory (grown on demand) and
//! are never freed — the instance's lifetime bounds them, the same
//! trade-off native interning states. A `concat` result over
//! 16 MiB traps (`unreachable`) instead of native's message and
//! exit code. Integer division/remainder by zero traps, as native; wasm
//! also traps `i64::MIN / -1` where ARM64 native wraps. Recursion
//! depth is the host's stack: overflow traps instead of native's
//! clean `grass: recursion too deep` message. The module uses
//! `i64.trunc_sat_f64_s` and `memory.copy`, so the host needs
//! WebAssembly 2.0 (Node, current browsers, wasmtime).

use std::collections::HashMap;

use crate::ast::{Expr, FnBody, Program, Stmt, SysOp};
use crate::diag::Diagnostic;
use crate::types::{HirBinOp, HirBody, HirExpr, HirFunction, HirModule, HirStmt, IrType};

/// Where static string data starts. The first KiB stays unused so a
/// null-ish pointer is never a valid string.
const DATA_BASE: u32 = 1024;
/// Native `concat` cap (sys_runtime.c): a result over 16 MiB is an
/// error there, a trap here.
const MAX_STRING: u32 = 16 * 1024 * 1024;
/// Engine limits worth naming instead of emitting a module every
/// host rejects: V8 caps parameters at 1000 and locals at 50000.
const MAX_PARAMS: usize = 1000;
const MAX_LOCALS: usize = 50_000;

const I32: u8 = 0x7f;
const I64: u8 = 0x7e;
const F64: u8 = 0x7c;

fn unsupported(file: &str, line: usize, column: usize, what: &str) -> Diagnostic {
    Diagnostic::new(
        file,
        line,
        column,
        format!(
            "wasm32 target does not support {what} yet (supported subset: int, bool, float and string values, functions, if/while, print, len/concat/contains/starts_with/to_string/to_float/float_to_int/eprint/assert/exit_code; arrays, maps, JSON, HTTP and other builtins stay native-only for now)"
        ),
    )
}

fn sys_supported(op: SysOp) -> bool {
    matches!(
        op,
        SysOp::Concat
            | SysOp::Contains
            | SysOp::StartsWith
            | SysOp::Eprint
            | SysOp::ToString
            | SysOp::ToFloat
            | SysOp::FloatToInt
            | SysOp::Assert
            | SysOp::ExitCode
            | SysOp::StrEq
    )
}

/// AST subset gate: reject everything outside the subset with the
/// construct's own line/column and file (imports included), before
/// any encoding. Runs after typechecking, so a program that is
/// ill-typed gets its type error first, on either target.
pub fn check_subset(program: &Program) -> Result<(), Vec<Diagnostic>> {
    for func in program.functions.iter().chain([&program.main_fn]) {
        match &func.body {
            FnBody::Expr(expr) => check_expr_ast(&func.file, expr)?,
            FnBody::Block(stmts) => {
                for stmt in stmts {
                    check_stmt_ast(&func.file, stmt)?;
                }
            }
        }
    }
    Ok(())
}

fn check_stmt_ast(file: &str, stmt: &Stmt) -> Result<(), Vec<Diagnostic>> {
    match stmt {
        Stmt::Decl { value, .. } | Stmt::Assign { value, .. } => check_expr_ast(file, value),
        Stmt::IndexAssign { line, column, .. } => Err(vec![unsupported(
            file,
            *line,
            *column,
            "index assignment (a[i] = ...)",
        )]),
        Stmt::If {
            cond,
            then_body,
            else_body,
            ..
        } => {
            check_expr_ast(file, cond)?;
            for stmt in then_body.iter().chain(else_body) {
                check_stmt_ast(file, stmt)?;
            }
            Ok(())
        }
        Stmt::While { cond, body, .. } => {
            check_expr_ast(file, cond)?;
            for stmt in body {
                check_stmt_ast(file, stmt)?;
            }
            Ok(())
        }
        Stmt::Print { expr, .. } => check_expr_ast(file, expr),
        Stmt::For { line, column, .. } => Err(vec![unsupported(file, *line, *column, "for loops")]),
        Stmt::Break { .. } | Stmt::Continue { .. } => Ok(()),
        Stmt::Return { value, .. } => check_expr_ast(file, value),
    }
}

fn check_expr_ast(file: &str, expr: &Expr) -> Result<(), Vec<Diagnostic>> {
    match expr {
        Expr::IntLit { .. }
        | Expr::FloatLit { .. }
        | Expr::StrLit { .. }
        | Expr::BoolLit { .. }
        | Expr::Var { .. } => Ok(()),
        Expr::Unary { expr, .. } => check_expr_ast(file, expr),
        Expr::Binary { left, right, .. } => {
            check_expr_ast(file, left)?;
            check_expr_ast(file, right)
        }
        Expr::If {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            check_expr_ast(file, cond)?;
            check_expr_ast(file, then_expr)?;
            check_expr_ast(file, else_expr)
        }
        // A qualified module call (v3.24) is gated exactly
        // like a plain call: the loader rewrites it to one
        // before this gate in the compile path, and the arm
        // here keeps the gate correct on a raw AST too.
        Expr::Call { args, .. } | Expr::QualifiedCall { args, .. } => {
            for arg in args {
                check_expr_ast(file, arg)?;
            }
            Ok(())
        }
        Expr::ArrayLit { line, column, .. } => {
            Err(vec![unsupported(file, *line, *column, "array literals")])
        }
        Expr::Index { line, column, .. } => {
            Err(vec![unsupported(file, *line, *column, "indexing (a[i])")])
        }
        Expr::Clone { line, column, .. } => {
            Err(vec![unsupported(file, *line, *column, "clone(...)")])
        }
        Expr::Len { value, .. } => check_expr_ast(file, value),
        Expr::Push { line, column, .. } => {
            Err(vec![unsupported(file, *line, *column, "push(...)")])
        }
        Expr::MapLit { line, column, .. } => {
            Err(vec![unsupported(file, *line, *column, "map literals")])
        }
        Expr::Has { line, column, .. } => Err(vec![unsupported(file, *line, *column, "has(...)")]),
        Expr::Del { line, column, .. } => Err(vec![unsupported(file, *line, *column, "del(...)")]),
        Expr::JsonBuiltin {
            op, line, column, ..
        } => Err(vec![unsupported(
            file,
            *line,
            *column,
            &format!("'{}()'", op.name()),
        )]),
        Expr::HttpBuiltin {
            op, line, column, ..
        } => Err(vec![unsupported(
            file,
            *line,
            *column,
            &format!("'{}()'", op.name()),
        )]),
        Expr::SysBuiltin {
            op,
            args,
            line,
            column,
        } => {
            if !sys_supported(*op) {
                return Err(vec![unsupported(
                    file,
                    *line,
                    *column,
                    &format!("'{}()'", op.name()),
                )]);
            }
            for arg in args {
                check_expr_ast(file, arg)?;
            }
            Ok(())
        }
    }
}

// ---- LEB128 + section framing -------------------------------------------

fn uleb(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn sleb(out: &mut Vec<u8>, mut value: i64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        let sign = byte & 0x40 != 0;
        if (value == 0 && !sign) || (value == -1 && sign) {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn section(out: &mut Vec<u8>, id: u8, body: &[u8]) {
    out.push(id);
    uleb(out, body.len() as u64);
    out.extend_from_slice(body);
}

fn wasm_name(out: &mut Vec<u8>, name: &str) {
    uleb(out, name.len() as u64);
    out.extend_from_slice(name.as_bytes());
}

// ---- Code builder helpers (one function body at a time) ------------------

fn local_get(code: &mut Vec<u8>, index: u32) {
    code.push(0x20);
    uleb(code, index as u64);
}

fn local_set(code: &mut Vec<u8>, index: u32) {
    code.push(0x21);
    uleb(code, index as u64);
}

fn local_tee(code: &mut Vec<u8>, index: u32) {
    code.push(0x22);
    uleb(code, index as u64);
}

fn i32_const(code: &mut Vec<u8>, value: i32) {
    code.push(0x41);
    sleb(code, value as i64);
}

fn i64_const(code: &mut Vec<u8>, value: i64) {
    code.push(0x42);
    sleb(code, value);
}

fn call(code: &mut Vec<u8>, index: u32) {
    code.push(0x10);
    uleb(code, index as u64);
}

/// i32.load with the length-word alignment (4) at `offset`.
fn i32_load(code: &mut Vec<u8>, offset: u32) {
    code.push(0x28);
    uleb(code, 2);
    uleb(code, offset as u64);
}

fn i32_store(code: &mut Vec<u8>, offset: u32) {
    code.push(0x36);
    uleb(code, 2);
    uleb(code, offset as u64);
}

fn i32_load8_u(code: &mut Vec<u8>) {
    code.push(0x2d);
    uleb(code, 0);
    uleb(code, 0);
}

fn i32_store8(code: &mut Vec<u8>) {
    code.push(0x3a);
    uleb(code, 0);
    uleb(code, 0);
}

/// Push (ptr + 4, len) for the string word on top of the stack
/// being in local `index`: the print/eprint/assert import shape.
fn push_str_parts(code: &mut Vec<u8>, index: u32) {
    local_get(code, index);
    code.push(0xa7); // i32.wrap_i64
    i32_const(code, 4);
    code.push(0x6a); // i32.add
    local_get(code, index);
    code.push(0xa7);
    i32_load(code, 0);
}

// ---- What the program needs (imports, helpers, strings) ------------------

#[derive(Default)]
struct Needs {
    print_int: bool,
    print_bool: bool,
    print_float: bool,
    print_string: bool,
    eprint: bool,
    assert: bool,
    exit: bool,
    fmod: bool,
    concat: bool,
    contains: bool,
    starts_with: bool,
    str_eq: bool,
    to_string: bool,
    /// String literals in first-use order, deduplicated
    /// (the set keeps dedup linear on literal-heavy programs).
    strings: Vec<String>,
    strings_seen: std::collections::HashSet<String>,
}

impl Needs {
    fn alloc(&self) -> bool {
        self.concat || self.to_string
    }
    fn emit_str(&self) -> bool {
        self.print_string
    }
}

struct Emitter<'a> {
    display: &'a str,
    needs: Needs,
    /// String literal -> its address in linear memory.
    string_addr: HashMap<String, u32>,
    heap_start: u32,
    /// Import name -> function index.
    imports: HashMap<&'static str, u32>,
    /// Helper name -> function index.
    helpers: HashMap<&'static str, u32>,
    /// User function name -> function index.
    functions: HashMap<String, u32>,
}

impl<'a> Emitter<'a> {
    fn err(&self, what: &str) -> Vec<Diagnostic> {
        // HIR carries no line/column; the AST gate already pointed
        // at the construct, so this backstop only fires for shapes
        // the AST cannot judge (len of an array, print of an
        // unpinned type).
        vec![unsupported(self.display, 0, 0, what)]
    }

    fn check_ty(&self, ty: &IrType) -> Result<(), Vec<Diagnostic>> {
        match ty {
            IrType::Int | IrType::Float | IrType::Str | IrType::Bool | IrType::Unknown => Ok(()),
            IrType::Array(_) => Err(self.err("arrays")),
            IrType::Map(_) => Err(self.err("maps")),
            IrType::Json => Err(self.err("JSON values")),
        }
    }

    /// Validate one expression, recording imports/helpers/strings.
    fn scan_expr(&mut self, expr: &HirExpr) -> Result<(), Vec<Diagnostic>> {
        match expr {
            HirExpr::Int(_) | HirExpr::Float(_) | HirExpr::Bool(_) => Ok(()),
            HirExpr::Str(value) => {
                if self.needs.strings_seen.insert(value.clone()) {
                    self.needs.strings.push(value.clone());
                }
                Ok(())
            }
            HirExpr::Var { ty, .. } => self.check_ty(ty),
            HirExpr::Neg { value, .. } => self.scan_expr(value),
            HirExpr::Bin {
                op,
                left,
                right,
                ty,
                is_float,
            } => {
                self.check_ty(ty)?;
                if *is_float && *op == HirBinOp::Mod {
                    self.needs.fmod = true;
                }
                self.scan_expr(left)?;
                self.scan_expr(right)
            }
            HirExpr::If {
                cond,
                then_expr,
                else_expr,
                ty,
            } => {
                self.check_ty(ty)?;
                self.scan_expr(cond)?;
                self.scan_expr(then_expr)?;
                self.scan_expr(else_expr)
            }
            HirExpr::Call { name, args, ty } => {
                self.check_ty(ty)?;
                if !self.functions.contains_key(name) && name != "main" {
                    return Err(self.err(&format!("a call to undefined function '{name}'")));
                }
                for arg in args {
                    self.scan_expr(arg)?;
                }
                Ok(())
            }
            HirExpr::Len { value, is_string } => {
                if !is_string {
                    return Err(self.err("len(...) of an array (only len of a string)"));
                }
                self.scan_expr(value)
            }
            HirExpr::SysBuiltin { op, args, ty } => {
                self.check_ty(ty)?;
                match op {
                    SysOp::Concat => self.needs.concat = true,
                    SysOp::Contains => self.needs.contains = true,
                    SysOp::StartsWith => self.needs.starts_with = true,
                    SysOp::StrEq => self.needs.str_eq = true,
                    SysOp::Eprint => self.needs.eprint = true,
                    SysOp::ToString => self.needs.to_string = true,
                    SysOp::Assert => self.needs.assert = true,
                    SysOp::ExitCode => self.needs.exit = true,
                    SysOp::ToFloat | SysOp::FloatToInt => {}
                    other => {
                        return Err(self.err(&format!("'{}()'", other.name())));
                    }
                }
                for arg in args {
                    self.scan_expr(arg)?;
                }
                Ok(())
            }
            HirExpr::ArrayLit { .. } => Err(self.err("array literals")),
            HirExpr::MapLit { .. } => Err(self.err("map literals")),
            HirExpr::Index { .. } => Err(self.err("indexing (a[i])")),
            HirExpr::Clone { .. } => Err(self.err("clone(...)")),
            HirExpr::Push { .. } => Err(self.err("push(...)")),
            HirExpr::Has { .. } => Err(self.err("has(...)")),
            HirExpr::Del { .. } => Err(self.err("del(...)")),
            HirExpr::JsonBuiltin { op, .. } => Err(self.err(&format!("'{}()'", op.name()))),
            HirExpr::HttpBuiltin { op, .. } => Err(self.err(&format!("'{}()'", op.name()))),
        }
    }

    fn scan_stmt(&mut self, stmt: &HirStmt) -> Result<(), Vec<Diagnostic>> {
        match stmt {
            HirStmt::Decl { value, .. } | HirStmt::Assign { value, .. } => self.scan_expr(value),
            HirStmt::IndexAssign { .. } => Err(self.err("index assignment (a[i] = ...)")),
            HirStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                self.scan_expr(cond)?;
                for stmt in then_body.iter().chain(else_body) {
                    self.scan_stmt(stmt)?;
                }
                Ok(())
            }
            HirStmt::While { cond, body } => {
                self.scan_expr(cond)?;
                for stmt in body {
                    self.scan_stmt(stmt)?;
                }
                Ok(())
            }
            HirStmt::Print { value } => {
                match value.ty() {
                    IrType::Int => self.needs.print_int = true,
                    IrType::Bool => self.needs.print_bool = true,
                    IrType::Float => self.needs.print_float = true,
                    IrType::Str => self.needs.print_string = true,
                    IrType::Unknown => return Err(self.err(
                        "print of a value whose type nothing pinned down (pin it at the call site)",
                    )),
                    IrType::Array(_) => return Err(self.err("print of an array")),
                    IrType::Map(_) => return Err(self.err("print of a map")),
                    IrType::Json => return Err(self.err("print of a JSON value")),
                }
                self.scan_expr(value)
            }
            HirStmt::For { .. } => Err(self.err("for loops")),
            HirStmt::Break | HirStmt::Continue => Ok(()),
            HirStmt::Return { value } => self.scan_expr(value),
        }
    }
}

/// One defined function ready for the code section.
struct DefinedFn {
    params: Vec<u8>,
    results: Vec<u8>,
    locals: Vec<u8>,
    code: Vec<u8>,
}

/// Encode a checked program as a `.wasm` module.
pub fn emit(display: &str, module: &HirModule) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let mut emitter = Emitter {
        display,
        needs: Needs::default(),
        string_addr: HashMap::new(),
        heap_start: DATA_BASE,
        imports: HashMap::new(),
        helpers: HashMap::new(),
        functions: HashMap::new(),
    };
    // User function names first, so the scan can resolve calls.
    // Indices are assigned below, once imports/helpers are known;
    // placeholder values are replaced there.
    for func in &module.functions {
        if func.params.len() > MAX_PARAMS {
            return Err(emitter.err(&format!(
                "a function with {} parameters (wasm hosts cap parameters at {MAX_PARAMS})",
                func.params.len()
            )));
        }
        emitter.functions.insert(func.name.clone(), 0);
    }
    if !emitter.functions.contains_key("main") {
        return Err(emitter.err("a program with no main function"));
    }
    for func in &module.functions {
        match &func.body {
            HirBody::Expr(expr) => emitter.scan_expr(expr)?,
            HirBody::Block(stmts) => {
                for stmt in stmts {
                    emitter.scan_stmt(stmt)?;
                }
            }
        }
    }

    // Static string layout: length-prefixed, 8-aligned, from
    // DATA_BASE; the bump heap starts after them.
    let mut offset = DATA_BASE;
    for value in &emitter.needs.strings {
        offset = offset.div_ceil(8) * 8;
        let size = 4u64 + value.len() as u64;
        if offset as u64 + size > 0xffff_0000 {
            return Err(emitter.err("string literals too large for wasm32 memory"));
        }
        emitter.string_addr.insert(value.clone(), offset);
        offset += size as u32;
    }
    emitter.heap_start = offset.div_ceil(8) * 8;
    let pages = (emitter.heap_start.div_ceil(65_536)).max(1);
    if pages > 65_536 {
        return Err(emitter.err("string literals too large for wasm32 memory"));
    }

    // Function index space: imports, then helpers, then user
    // functions, each group in a fixed order and only when used.
    let needs = &emitter.needs;
    let import_defs: [(&'static str, &[u8], &[u8], bool); 8] = [
        ("print_int", &[I64], &[], needs.print_int),
        ("print_bool", &[I32], &[], needs.print_bool),
        ("print_float", &[F64], &[], needs.print_float),
        ("print_string", &[I32, I32], &[], needs.print_string),
        ("eprint_string", &[I32, I32], &[], needs.eprint),
        ("assert_fail", &[I32, I32, I32, I32], &[], needs.assert),
        ("exit_code", &[I64], &[], needs.exit),
        ("fmod", &[F64, F64], &[F64], needs.fmod),
    ];
    let helper_defs: [(&'static str, bool); 10] = [
        ("alloc", needs.alloc()),
        ("emit_str", needs.emit_str()),
        ("eprint_str", needs.eprint),
        ("assert", needs.assert),
        ("exit", needs.exit),
        ("str_eq", needs.str_eq),
        ("contains", needs.contains),
        ("starts_with", needs.starts_with),
        ("concat", needs.concat),
        ("to_string", needs.to_string),
    ];
    let mut next_index = 0u32;
    for (name, _, _, used) in &import_defs {
        if *used {
            emitter.imports.insert(name, next_index);
            next_index += 1;
        }
    }
    for (name, used) in &helper_defs {
        if *used {
            emitter.helpers.insert(name, next_index);
            next_index += 1;
        }
    }
    for func in &module.functions {
        emitter.functions.insert(func.name.clone(), next_index);
        next_index += 1;
    }

    // Defined functions: helpers, then user functions.
    let mut defined: Vec<DefinedFn> = Vec::new();
    for (name, used) in &helper_defs {
        if *used {
            defined.push(emitter.helper(name));
        }
    }
    for func in &module.functions {
        defined.push(emitter.user_function(func)?);
    }

    // Type section, deduplicated in first-use order.
    let mut types: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut type_index = |params: &[u8], results: &[u8]| -> u32 {
        if let Some(i) = types
            .iter()
            .position(|(p, r)| p.as_slice() == params && r.as_slice() == results)
        {
            return i as u32;
        }
        types.push((params.to_vec(), results.to_vec()));
        (types.len() - 1) as u32
    };
    let mut import_type_indices: Vec<u32> = Vec::new();
    for (_, params, results, used) in &import_defs {
        if *used {
            import_type_indices.push(type_index(params, results));
        }
    }
    let mut defined_type_indices: Vec<u32> = Vec::new();
    for func in &defined {
        defined_type_indices.push(type_index(&func.params, &func.results));
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"\0asm");
    out.extend_from_slice(&[1, 0, 0, 0]);

    // 1: types
    let mut body = Vec::new();
    uleb(&mut body, types.len() as u64);
    for (params, results) in &types {
        body.push(0x60);
        uleb(&mut body, params.len() as u64);
        body.extend_from_slice(params);
        uleb(&mut body, results.len() as u64);
        body.extend_from_slice(results);
    }
    section(&mut out, 1, &body);

    // 2: imports (only the used ones, all from `env`)
    if !import_type_indices.is_empty() {
        let mut body = Vec::new();
        uleb(&mut body, import_type_indices.len() as u64);
        let mut type_iter = import_type_indices.iter();
        for (name, _, _, used) in &import_defs {
            if *used {
                wasm_name(&mut body, "env");
                wasm_name(&mut body, name);
                body.push(0x00); // function import
                uleb(&mut body, *type_iter.next().expect("import type") as u64);
            }
        }
        section(&mut out, 2, &body);
    }

    // 3: function declarations
    let mut body = Vec::new();
    uleb(&mut body, defined_type_indices.len() as u64);
    for index in &defined_type_indices {
        uleb(&mut body, *index as u64);
    }
    section(&mut out, 3, &body);

    // 5: memory (one memory, grows without a declared maximum)
    let mut body = Vec::new();
    uleb(&mut body, 1);
    body.push(0x00); // limits: minimum only
    uleb(&mut body, pages as u64);
    section(&mut out, 5, &body);

    // 6: the bump-allocator heap pointer
    let mut body = Vec::new();
    uleb(&mut body, 1);
    body.push(I32);
    body.push(0x01); // mutable
    i32_const(&mut body, emitter.heap_start as i32);
    body.push(0x0b); // end
    section(&mut out, 6, &body);

    // 7: exports — memory and main, nothing else
    let mut body = Vec::new();
    uleb(&mut body, 2);
    wasm_name(&mut body, "memory");
    body.push(0x02);
    uleb(&mut body, 0);
    wasm_name(&mut body, "main");
    body.push(0x00);
    uleb(&mut body, emitter.functions["main"] as u64);
    section(&mut out, 7, &body);

    // 10: code
    let mut body = Vec::new();
    uleb(&mut body, defined.len() as u64);
    for func in &defined {
        let mut entry = Vec::new();
        // Locals as run-length groups of one type.
        let mut groups: Vec<(u32, u8)> = Vec::new();
        for local in &func.locals {
            match groups.last_mut() {
                Some((count, ty)) if *ty == *local => *count += 1,
                _ => groups.push((1, *local)),
            }
        }
        uleb(&mut entry, groups.len() as u64);
        for (count, ty) in groups {
            uleb(&mut entry, count as u64);
            entry.push(ty);
        }
        entry.extend_from_slice(&func.code);
        uleb(&mut body, entry.len() as u64);
        body.extend_from_slice(&entry);
    }
    section(&mut out, 10, &body);

    // 11: static string data (one segment; omitted when empty)
    if !emitter.needs.strings.is_empty() {
        let size = (emitter.heap_start - DATA_BASE) as usize;
        let mut data = vec![0u8; size];
        for value in &emitter.needs.strings {
            let addr = emitter.string_addr[value] as usize;
            let at = addr - DATA_BASE as usize;
            data[at..at + 4].copy_from_slice(&(value.len() as u32).to_le_bytes());
            data[at + 4..at + 4 + value.len()].copy_from_slice(value.as_bytes());
        }
        let mut body = Vec::new();
        uleb(&mut body, 1);
        uleb(&mut body, 0); // active, memory 0
        i32_const(&mut body, DATA_BASE as i32);
        body.push(0x0b);
        uleb(&mut body, data.len() as u64);
        body.extend_from_slice(&data);
        section(&mut out, 11, &body);
    }

    Ok(out)
}

impl<'a> Emitter<'a> {
    fn import_index(&self, name: &str) -> u32 {
        self.imports[name]
    }

    fn helper_index(&self, name: &str) -> u32 {
        self.helpers[name]
    }

    /// Hand-encoded runtime helpers. Each is small enough to audit
    /// instruction by instruction; the node test exercises all of
    /// them through Grass programs.
    fn helper(&self, name: &str) -> DefinedFn {
        let mut code = Vec::new();
        let (params, results, locals): (Vec<u8>, Vec<u8>, Vec<u8>) = match name {
            // alloc(size: i32) -> i32: bump-allocate, growing memory
            // as needed; traps when the host refuses to grow.
            "alloc" => {
                // locals: 1 = result, 2 = aligned end
                code.push(0x23); // global.get 0
                uleb(&mut code, 0);
                local_tee(&mut code, 1);
                local_get(&mut code, 0);
                code.push(0x6a); // i32.add
                i32_const(&mut code, 7);
                code.push(0x6a);
                i32_const(&mut code, -8);
                code.push(0x71); // i32.and
                local_set(&mut code, 2);
                // Overflow wrap: end below the start traps.
                local_get(&mut code, 2);
                local_get(&mut code, 1);
                code.push(0x49); // i32.lt_u
                code.push(0x04); // if
                code.push(0x40);
                code.push(0x00); // unreachable
                code.push(0x0b);
                // end > memory bytes: grow by the shortfall.
                local_get(&mut code, 2);
                code.push(0x3f); // memory.size
                code.push(0x00);
                i32_const(&mut code, 16);
                code.push(0x74); // i32.shl
                code.push(0x4b); // i32.gt_u
                code.push(0x04);
                code.push(0x40);
                local_get(&mut code, 2);
                code.push(0x3f);
                code.push(0x00);
                i32_const(&mut code, 16);
                code.push(0x74);
                code.push(0x6b); // i32.sub
                i32_const(&mut code, 65_535);
                code.push(0x6a);
                i32_const(&mut code, 16);
                code.push(0x76); // i32.shr_u
                code.push(0x40); // memory.grow
                code.push(0x00);
                i32_const(&mut code, -1);
                code.push(0x46); // i32.eq
                code.push(0x04);
                code.push(0x40);
                code.push(0x00);
                code.push(0x0b);
                code.push(0x0b);
                local_get(&mut code, 2);
                code.push(0x24); // global.set 0
                uleb(&mut code, 0);
                local_get(&mut code, 1);
                (vec![I32], vec![I32], vec![I32, I32])
            }
            // emit_str(word) -> (): print_string(ptr + 4, len)
            "emit_str" => {
                push_str_parts(&mut code, 0);
                call(&mut code, self.import_index("print_string"));
                (vec![I64], vec![], vec![])
            }
            // eprint_str(word) -> i64: eprint_string, returns len
            "eprint_str" => {
                push_str_parts(&mut code, 0);
                call(&mut code, self.import_index("eprint_string"));
                local_get(&mut code, 0);
                code.push(0xa7);
                i32_load(&mut code, 0);
                code.push(0xad); // i64.extend_i32_u
                (vec![I64], vec![I64], vec![])
            }
            // assert(cond, msg, loc) -> i64: true, or the host is
            // told (msg, loc) and must not return; if it does, trap.
            "assert" => {
                local_get(&mut code, 0);
                code.push(0x50); // i64.eqz
                code.push(0x04);
                code.push(0x40);
                push_str_parts(&mut code, 1);
                push_str_parts(&mut code, 2);
                call(&mut code, self.import_index("assert_fail"));
                code.push(0x00); // unreachable
                code.push(0x0b);
                i64_const(&mut code, 1);
                (vec![I64, I64, I64], vec![I64], vec![])
            }
            // exit(n) -> i64: clamp to 0..=255, tell the host, trap
            // if the host returns (exit_code never returns native).
            "exit" => {
                local_get(&mut code, 0);
                i64_const(&mut code, 0);
                code.push(0x53); // i64.lt_s
                code.push(0x04);
                code.push(I64);
                i64_const(&mut code, 0);
                code.push(0x05); // else
                local_get(&mut code, 0);
                i64_const(&mut code, 255);
                code.push(0x55); // i64.gt_s
                code.push(0x04);
                code.push(I64);
                i64_const(&mut code, 255);
                code.push(0x05);
                local_get(&mut code, 0);
                code.push(0x0b);
                code.push(0x0b);
                call(&mut code, self.import_index("exit_code"));
                code.push(0x00);
                (vec![I64], vec![I64], vec![])
            }
            // str_eq(a, b) -> i64: exact byte equality.
            "str_eq" => {
                // locals: 2 = len a, 3 = len b, 4 = i
                for (param, local) in [(0, 2), (1, 3)] {
                    local_get(&mut code, param);
                    code.push(0xa7);
                    i32_load(&mut code, 0);
                    local_set(&mut code, local);
                }
                local_get(&mut code, 2);
                local_get(&mut code, 3);
                code.push(0x47); // i32.ne
                code.push(0x04);
                code.push(0x40);
                i64_const(&mut code, 0);
                code.push(0x0f); // return
                code.push(0x0b);
                code.push(0x02); // block
                code.push(0x40);
                code.push(0x03); // loop
                code.push(0x40);
                local_get(&mut code, 4);
                local_get(&mut code, 2);
                code.push(0x4f); // i32.ge_u
                code.push(0x0d); // br_if 1 (done)
                uleb(&mut code, 1);
                byte_at(&mut code, 0, &[4]);
                byte_at(&mut code, 1, &[4]);
                code.push(0x47);
                code.push(0x04);
                code.push(0x40);
                i64_const(&mut code, 0);
                code.push(0x0f);
                code.push(0x0b);
                bump(&mut code, 4);
                code.push(0x0c); // br 0
                uleb(&mut code, 0);
                code.push(0x0b); // end loop
                code.push(0x0b); // end block
                i64_const(&mut code, 1);
                (vec![I64, I64], vec![I64], vec![I32, I32, I32])
            }
            // contains(a, b) -> i64: naive scan; empty needle is
            // true, matching native strstr semantics.
            "contains" => {
                // locals: 2 = len a, 3 = len b, 4 = i, 5 = j
                for (param, local) in [(0, 2), (1, 3)] {
                    local_get(&mut code, param);
                    code.push(0xa7);
                    i32_load(&mut code, 0);
                    local_set(&mut code, local);
                }
                local_get(&mut code, 3);
                code.push(0x45); // i32.eqz
                code.push(0x04);
                code.push(0x40);
                i64_const(&mut code, 1);
                code.push(0x0f);
                code.push(0x0b);
                local_get(&mut code, 3);
                local_get(&mut code, 2);
                code.push(0x4b); // i32.gt_u
                code.push(0x04);
                code.push(0x40);
                i64_const(&mut code, 0);
                code.push(0x0f);
                code.push(0x0b);
                code.push(0x02); // block (outer done)
                code.push(0x40);
                code.push(0x03); // loop (i)
                code.push(0x40);
                local_get(&mut code, 4);
                local_get(&mut code, 2);
                local_get(&mut code, 3);
                code.push(0x6b); // i32.sub
                code.push(0x4b); // i > len a - len b
                code.push(0x0d);
                uleb(&mut code, 1);
                i32_const(&mut code, 0);
                local_set(&mut code, 5);
                code.push(0x02); // block (inner done)
                code.push(0x40);
                code.push(0x03); // loop (j)
                code.push(0x40);
                local_get(&mut code, 5);
                local_get(&mut code, 3);
                code.push(0x4f); // j >= len b
                code.push(0x0d);
                uleb(&mut code, 1);
                byte_at(&mut code, 0, &[4, 5]);
                byte_at(&mut code, 1, &[5]);
                code.push(0x47); // mismatch
                code.push(0x0d);
                uleb(&mut code, 1);
                bump(&mut code, 5);
                code.push(0x0c);
                uleb(&mut code, 0);
                code.push(0x0b);
                code.push(0x0b);
                local_get(&mut code, 5);
                local_get(&mut code, 3);
                code.push(0x46); // j == len b: found
                code.push(0x04);
                code.push(0x40);
                i64_const(&mut code, 1);
                code.push(0x0f);
                code.push(0x0b);
                bump(&mut code, 4);
                code.push(0x0c);
                uleb(&mut code, 0);
                code.push(0x0b);
                code.push(0x0b);
                i64_const(&mut code, 0);
                (vec![I64, I64], vec![I64], vec![I32, I32, I32, I32])
            }
            // starts_with(a, b) -> i64: empty prefix is true.
            "starts_with" => {
                // locals: 2 = len a, 3 = len b, 4 = j
                for (param, local) in [(0, 2), (1, 3)] {
                    local_get(&mut code, param);
                    code.push(0xa7);
                    i32_load(&mut code, 0);
                    local_set(&mut code, local);
                }
                local_get(&mut code, 3);
                local_get(&mut code, 2);
                code.push(0x4b);
                code.push(0x04);
                code.push(0x40);
                i64_const(&mut code, 0);
                code.push(0x0f);
                code.push(0x0b);
                code.push(0x02);
                code.push(0x40);
                code.push(0x03);
                code.push(0x40);
                local_get(&mut code, 4);
                local_get(&mut code, 3);
                code.push(0x4f);
                code.push(0x0d);
                uleb(&mut code, 1);
                byte_at(&mut code, 0, &[4]);
                byte_at(&mut code, 1, &[4]);
                code.push(0x47);
                code.push(0x04);
                code.push(0x40);
                i64_const(&mut code, 0);
                code.push(0x0f);
                code.push(0x0b);
                bump(&mut code, 4);
                code.push(0x0c);
                uleb(&mut code, 0);
                code.push(0x0b);
                code.push(0x0b);
                i64_const(&mut code, 1);
                (vec![I64, I64], vec![I64], vec![I32, I32, I32])
            }
            // concat(a, b) -> i64: fresh bump-allocated string;
            // over the native 16 MiB cap it traps.
            "concat" => {
                // locals: 2 = len a, 3 = len b, 4 = total, 5 = dst
                for (param, local) in [(0, 2), (1, 3)] {
                    local_get(&mut code, param);
                    code.push(0xa7);
                    i32_load(&mut code, 0);
                    local_set(&mut code, local);
                    local_get(&mut code, local);
                    i32_const(&mut code, MAX_STRING as i32);
                    code.push(0x4b); // len > cap
                    code.push(0x04);
                    code.push(0x40);
                    code.push(0x00); // unreachable
                    code.push(0x0b);
                }
                local_get(&mut code, 2);
                local_get(&mut code, 3);
                code.push(0x6a);
                local_tee(&mut code, 4);
                i32_const(&mut code, MAX_STRING as i32);
                code.push(0x4b);
                code.push(0x04);
                code.push(0x40);
                code.push(0x00);
                code.push(0x0b);
                local_get(&mut code, 4);
                i32_const(&mut code, 4);
                code.push(0x6a);
                call(&mut code, self.helper_index("alloc"));
                local_set(&mut code, 5);
                local_get(&mut code, 5);
                local_get(&mut code, 4);
                i32_store(&mut code, 0);
                // memory.copy(dst + 4, a + 4, len a)
                local_get(&mut code, 5);
                i32_const(&mut code, 4);
                code.push(0x6a);
                local_get(&mut code, 0);
                code.push(0xa7);
                i32_const(&mut code, 4);
                code.push(0x6a);
                local_get(&mut code, 2);
                memory_copy(&mut code);
                // memory.copy(dst + 4 + len a, b + 4, len b)
                local_get(&mut code, 5);
                i32_const(&mut code, 4);
                code.push(0x6a);
                local_get(&mut code, 2);
                code.push(0x6a);
                local_get(&mut code, 1);
                code.push(0xa7);
                i32_const(&mut code, 4);
                code.push(0x6a);
                local_get(&mut code, 3);
                memory_copy(&mut code);
                local_get(&mut code, 5);
                code.push(0xad);
                (vec![I64, I64], vec![I64], vec![I32, I32, I32, I32])
            }
            // to_string(n) -> i64: decimal text, i64::MIN included
            // (magnitude taken unsigned, so MIN's bit pattern is
            // exactly 2^63).
            "to_string" => {
                // locals: 1 = dst, 2 = pos, 3 = magnitude (i64),
                // 4 = negative, 5 = len
                i32_const(&mut code, 24);
                call(&mut code, self.helper_index("alloc"));
                local_tee(&mut code, 1);
                i32_const(&mut code, 24);
                code.push(0x6a);
                local_set(&mut code, 2);
                local_get(&mut code, 0);
                i64_const(&mut code, 0);
                code.push(0x53); // n < 0
                local_set(&mut code, 4);
                local_get(&mut code, 4);
                code.push(0x04);
                code.push(I64);
                i64_const(&mut code, 0);
                local_get(&mut code, 0);
                code.push(0x7d); // i64.sub (wraps for MIN, as wanted)
                code.push(0x05);
                local_get(&mut code, 0);
                code.push(0x0b);
                local_set(&mut code, 3);
                code.push(0x03); // loop (digits, at least one)
                code.push(0x40);
                local_get(&mut code, 2);
                i32_const(&mut code, 1);
                code.push(0x6b);
                local_tee(&mut code, 2);
                i32_const(&mut code, 48); // '0'
                local_get(&mut code, 3);
                i64_const(&mut code, 10);
                code.push(0x82); // i64.rem_u
                code.push(0xa7); // wrap
                code.push(0x6a);
                i32_store8(&mut code);
                local_get(&mut code, 3);
                i64_const(&mut code, 10);
                code.push(0x80); // i64.div_u
                local_tee(&mut code, 3);
                code.push(0x50); // i64.eqz
                code.push(0x45); // i32.eqz
                code.push(0x0d); // br_if 0 while magnitude != 0
                uleb(&mut code, 0);
                code.push(0x0b);
                local_get(&mut code, 4);
                code.push(0x04);
                code.push(0x40);
                local_get(&mut code, 2);
                i32_const(&mut code, 1);
                code.push(0x6b);
                local_tee(&mut code, 2);
                i32_const(&mut code, 45); // '-'
                i32_store8(&mut code);
                code.push(0x0b);
                local_get(&mut code, 1);
                i32_const(&mut code, 24);
                code.push(0x6a);
                local_get(&mut code, 2);
                code.push(0x6b);
                local_set(&mut code, 5);
                // memory.copy(dst + 4, pos, len): slide the digits
                // behind the length header (overlap-safe).
                local_get(&mut code, 1);
                i32_const(&mut code, 4);
                code.push(0x6a);
                local_get(&mut code, 2);
                local_get(&mut code, 5);
                memory_copy(&mut code);
                local_get(&mut code, 1);
                local_get(&mut code, 5);
                i32_store(&mut code, 0);
                local_get(&mut code, 1);
                code.push(0xad);
                (vec![I64], vec![I64], vec![I32, I32, I64, I32, I32])
            }
            other => unreachable!("unknown helper {other}"),
        };
        code.push(0x0b); // end
        DefinedFn {
            params,
            results,
            locals,
            code,
        }
    }

    fn user_function(&self, func: &HirFunction) -> Result<DefinedFn, Vec<Diagnostic>> {
        let is_main = func.name == "main";
        let mut ctx = FnCtx {
            emitter: self,
            locals: HashMap::new(),
            frames: Vec::new(),
            is_main,
        };
        for param in &func.params {
            let index = ctx.locals.len() as u32;
            ctx.locals.insert(param.clone(), index);
        }
        if let HirBody::Block(stmts) = &func.body {
            collect_locals(stmts, &mut ctx.locals);
        }
        if ctx.locals.len() > MAX_LOCALS {
            return Err(self.err(&format!(
                "a function with {} locals (wasm hosts cap locals at {MAX_LOCALS})",
                ctx.locals.len()
            )));
        }
        let local_count = ctx.locals.len() - func.params.len();
        let mut code = Vec::new();
        match &func.body {
            HirBody::Expr(expr) => ctx.expr(&mut code, expr)?,
            HirBody::Block(stmts) => {
                for stmt in stmts {
                    ctx.stmt(&mut code, stmt)?;
                }
                if !is_main {
                    // The checker proves every path returns; this
                    // unreachable satisfies the validator on the
                    // fall-through edge and traps if ever reached.
                    code.push(0x00);
                }
            }
        }
        code.push(0x0b); // end
        Ok(DefinedFn {
            params: vec![I64; func.params.len()],
            results: if is_main { vec![] } else { vec![I64] },
            locals: vec![I64; local_count],
            code,
        })
    }
}

/// Push byte `s[4 + locals...]` for the string word in `param`.
fn byte_at(code: &mut Vec<u8>, param: u32, offsets: &[u32]) {
    local_get(code, param);
    code.push(0xa7);
    i32_const(code, 4);
    code.push(0x6a);
    for offset in offsets {
        local_get(code, *offset);
        code.push(0x6a);
    }
    i32_load8_u(code);
}

fn bump(code: &mut Vec<u8>, local: u32) {
    local_get(code, local);
    i32_const(code, 1);
    code.push(0x6a);
    local_set(code, local);
}

fn memory_copy(code: &mut Vec<u8>) {
    code.push(0xfc);
    uleb(code, 10);
    code.push(0x00);
    code.push(0x00);
}

fn collect_locals(stmts: &[HirStmt], locals: &mut HashMap<String, u32>) {
    for stmt in stmts {
        match stmt {
            HirStmt::Decl { name, .. } => {
                if !locals.contains_key(name) {
                    let index = locals.len() as u32;
                    locals.insert(name.clone(), index);
                }
            }
            HirStmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_locals(then_body, locals);
                collect_locals(else_body, locals);
            }
            HirStmt::While { body, .. } => collect_locals(body, locals),
            _ => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Frame {
    Block,
    Loop,
    If,
}

struct FnCtx<'e, 'a> {
    emitter: &'e Emitter<'a>,
    locals: HashMap<String, u32>,
    frames: Vec<Frame>,
    is_main: bool,
}

impl FnCtx<'_, '_> {
    fn local(&self, name: &str) -> Result<u32, Vec<Diagnostic>> {
        self.locals
            .get(name)
            .copied()
            .ok_or_else(|| self.emitter.err(&format!("an unknown variable '{name}'")))
    }

    fn expr(&mut self, code: &mut Vec<u8>, expr: &HirExpr) -> Result<(), Vec<Diagnostic>> {
        match expr {
            HirExpr::Int(value) => i64_const(code, *value),
            HirExpr::Float(value) => {
                code.push(0x44); // f64.const
                code.extend_from_slice(&value.to_bits().to_le_bytes());
                code.push(0xbd); // i64.reinterpret_f64
            }
            HirExpr::Str(value) => {
                let addr = self.emitter.string_addr[value];
                i64_const(code, addr as i64);
            }
            HirExpr::Bool(value) => i64_const(code, *value as i64),
            HirExpr::Var { name, .. } => local_get(code, self.local(name)?),
            HirExpr::Neg { value, is_float } => {
                if *is_float {
                    self.expr(code, value)?;
                    code.push(0xbf); // f64.reinterpret_i64
                    code.push(0x9a); // f64.neg
                    code.push(0xbd);
                } else {
                    i64_const(code, 0);
                    self.expr(code, value)?;
                    code.push(0x7d); // i64.sub (wraps, like native)
                }
            }
            HirExpr::Bin {
                op,
                left,
                right,
                is_float,
                ..
            } => self.bin(code, *op, left, right, *is_float)?,
            HirExpr::If {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                self.expr(code, cond)?;
                code.push(0xa7); // i32.wrap_i64
                code.push(0x04); // if (result i64)
                code.push(I64);
                self.frames.push(Frame::If);
                self.expr(code, then_expr)?;
                code.push(0x05); // else
                self.expr(code, else_expr)?;
                self.frames.pop();
                code.push(0x0b);
            }
            HirExpr::Call { name, args, .. } => {
                for arg in args {
                    self.expr(code, arg)?;
                }
                let index = *self
                    .emitter
                    .functions
                    .get(name)
                    .ok_or_else(|| self.emitter.err(&format!("a call to '{name}'")))?;
                call(code, index);
            }
            HirExpr::Len { value, .. } => {
                self.expr(code, value)?;
                code.push(0xa7);
                i32_load(code, 0);
                code.push(0xad); // i64.extend_i32_u
            }
            HirExpr::SysBuiltin { op, args, .. } => {
                for arg in args {
                    self.expr(code, arg)?;
                }
                match op {
                    SysOp::Concat => call(code, self.emitter.helper_index("concat")),
                    SysOp::Contains => call(code, self.emitter.helper_index("contains")),
                    SysOp::StartsWith => call(code, self.emitter.helper_index("starts_with")),
                    SysOp::StrEq => call(code, self.emitter.helper_index("str_eq")),
                    SysOp::Eprint => call(code, self.emitter.helper_index("eprint_str")),
                    SysOp::ToString => call(code, self.emitter.helper_index("to_string")),
                    SysOp::Assert => call(code, self.emitter.helper_index("assert")),
                    SysOp::ExitCode => call(code, self.emitter.helper_index("exit")),
                    SysOp::ToFloat => {
                        code.push(0xb9); // f64.convert_i64_s
                        code.push(0xbd);
                    }
                    SysOp::FloatToInt => {
                        code.push(0xbf);
                        code.push(0xfc); // i64.trunc_sat_f64_s
                        uleb(code, 6);
                    }
                    other => return Err(self.emitter.err(&format!("'{}()'", other.name()))),
                }
            }
            // The scan in `emit` rejects these before encoding;
            // keep the backstop total rather than unreachable.
            other => {
                let what = match other {
                    HirExpr::ArrayLit { .. } => "array literals",
                    HirExpr::MapLit { .. } => "map literals",
                    HirExpr::Index { .. } => "indexing (a[i])",
                    HirExpr::Clone { .. } => "clone(...)",
                    HirExpr::Push { .. } => "push(...)",
                    HirExpr::Has { .. } => "has(...)",
                    HirExpr::Del { .. } => "del(...)",
                    HirExpr::JsonBuiltin { .. } => "JSON builtins",
                    HirExpr::HttpBuiltin { .. } => "HTTP builtins",
                    _ => "this expression",
                };
                return Err(self.emitter.err(what));
            }
        }
        Ok(())
    }

    fn bin(
        &mut self,
        code: &mut Vec<u8>,
        op: HirBinOp,
        left: &HirExpr,
        right: &HirExpr,
        is_float: bool,
    ) -> Result<(), Vec<Diagnostic>> {
        // Short-circuit: the right side runs only when needed,
        // exactly like native && / ||.
        if op == HirBinOp::And || op == HirBinOp::Or {
            self.expr(code, left)?;
            code.push(0xa7);
            code.push(0x04); // if (result i64)
            code.push(I64);
            self.frames.push(Frame::If);
            if op == HirBinOp::And {
                self.expr(code, right)?;
                code.push(0x05);
                i64_const(code, 0);
            } else {
                i64_const(code, 1);
                code.push(0x05);
                self.expr(code, right)?;
            }
            self.frames.pop();
            code.push(0x0b);
            return Ok(());
        }
        self.expr(code, left)?;
        if is_float {
            code.push(0xbf); // f64.reinterpret_i64
        }
        self.expr(code, right)?;
        if is_float {
            code.push(0xbf);
        }
        let opcode = match (op, is_float) {
            (HirBinOp::Add, false) => 0x7c,
            (HirBinOp::Sub, false) => 0x7d,
            (HirBinOp::Mul, false) => 0x7e,
            (HirBinOp::Div, false) => 0x7f, // traps on 0, like native
            (HirBinOp::Mod, false) => 0x81,
            (HirBinOp::Eq, false) => 0x51,
            (HirBinOp::Ne, false) => 0x52,
            (HirBinOp::Lt, false) => 0x53,
            (HirBinOp::Gt, false) => 0x55,
            (HirBinOp::Le, false) => 0x57,
            (HirBinOp::Ge, false) => 0x59,
            (HirBinOp::Add, true) => 0xa0,
            (HirBinOp::Sub, true) => 0xa1,
            (HirBinOp::Mul, true) => 0xa2,
            (HirBinOp::Div, true) => 0xa3, // IEEE: inf/nan, no trap
            (HirBinOp::Eq, true) => 0x61,
            (HirBinOp::Ne, true) => 0x62,
            (HirBinOp::Lt, true) => 0x63,
            (HirBinOp::Gt, true) => 0x64,
            (HirBinOp::Le, true) => 0x65,
            (HirBinOp::Ge, true) => 0x66,
            (HirBinOp::Mod, true) => {
                call(code, self.emitter.import_index("fmod"));
                code.push(0xbd);
                return Ok(());
            }
            (HirBinOp::And | HirBinOp::Or, _) => unreachable!("handled above"),
        };
        code.push(opcode);
        match op {
            HirBinOp::Add | HirBinOp::Sub | HirBinOp::Mul | HirBinOp::Div | HirBinOp::Mod => {
                if is_float {
                    code.push(0xbd); // back to the i64 word
                }
            }
            _ => code.push(0xad), // comparison i32 -> i64 word
        }
        Ok(())
    }

    fn stmt(&mut self, code: &mut Vec<u8>, stmt: &HirStmt) -> Result<(), Vec<Diagnostic>> {
        match stmt {
            HirStmt::Decl { name, value, .. } | HirStmt::Assign { name, value } => {
                self.expr(code, value)?;
                local_set(code, self.local(name)?);
            }
            HirStmt::IndexAssign { .. } => {
                return Err(self.emitter.err("index assignment (a[i] = ...)"));
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                self.expr(code, cond)?;
                code.push(0xa7);
                code.push(0x04); // if
                code.push(0x40);
                self.frames.push(Frame::If);
                for stmt in then_body {
                    self.stmt(code, stmt)?;
                }
                if !else_body.is_empty() {
                    code.push(0x05); // else
                    for stmt in else_body {
                        self.stmt(code, stmt)?;
                    }
                }
                self.frames.pop();
                code.push(0x0b);
            }
            HirStmt::While { cond, body } => {
                // block { loop { cond == 0 -> br block; body; br loop } }
                code.push(0x02); // block
                code.push(0x40);
                self.frames.push(Frame::Block);
                code.push(0x03); // loop
                code.push(0x40);
                self.frames.push(Frame::Loop);
                self.expr(code, cond)?;
                code.push(0xa7);
                code.push(0x45); // i32.eqz
                code.push(0x0d); // br_if 1 (exit block)
                uleb(code, 1);
                for stmt in body {
                    self.stmt(code, stmt)?;
                }
                code.push(0x0c); // br 0 (loop)
                uleb(code, 0);
                self.frames.pop();
                code.push(0x0b); // end loop
                self.frames.pop();
                code.push(0x0b); // end block
            }
            HirStmt::Print { value } => {
                let ty = value.ty();
                self.expr(code, value)?;
                match ty {
                    IrType::Int => call(code, self.emitter.import_index("print_int")),
                    IrType::Bool => {
                        code.push(0xa7);
                        call(code, self.emitter.import_index("print_bool"));
                    }
                    IrType::Float => {
                        code.push(0xbf);
                        call(code, self.emitter.import_index("print_float"));
                    }
                    IrType::Str => call(code, self.emitter.helper_index("emit_str")),
                    _ => return Err(self.emitter.err("print of a non-scalar value")),
                }
            }
            HirStmt::For { .. } => return Err(self.emitter.err("for loops")),
            HirStmt::Break | HirStmt::Continue => {
                // Nearest enclosing loop: continue branches to it,
                // break to the block wrapped around it.
                let Some(loop_pos) = self.frames.iter().rposition(|f| *f == Frame::Loop) else {
                    return Err(self.emitter.err("break/continue outside a loop"));
                };
                let depth = self.frames.len() - 1 - loop_pos;
                let depth = if matches!(stmt, HirStmt::Break) {
                    depth + 1
                } else {
                    depth
                };
                code.push(0x0c); // br
                uleb(code, depth as u64);
            }
            HirStmt::Return { value } => {
                self.expr(code, value)?;
                if self.is_main {
                    code.push(0x1a); // drop: main returns no value
                }
                code.push(0x0f); // return
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    fn compile_wasm(source: &str) -> Result<Vec<u8>, Vec<Diagnostic>> {
        let tokens = crate::lexer::lex("wasm-test.grass", source).map_err(|d| vec![d])?;
        let program = crate::ast::parse("wasm-test.grass", &tokens).map_err(|d| vec![d])?;
        let hir = crate::types::typecheck("wasm-test.grass", &program)?;
        check_subset(&program)?;
        emit("wasm-test.grass", &hir)
    }

    #[test]
    fn subset_gate_treats_qualified_call_like_call() {
        // v3.24: on a raw AST (before loader resolution)
        // a qualified call is gated exactly like a call —
        // supported arguments pass, an unsupported
        // construct in an argument is rejected by name.
        let tokens = crate::lexer::lex("t.grass", "fn main() { print(lib.double(21)) }").unwrap();
        let program = crate::ast::parse("t.grass", &tokens).unwrap();
        check_subset(&program).expect("qualified call in subset");
        let tokens =
            crate::lexer::lex("t.grass", "fn main() { print(lib.double([1, 2])) }").unwrap();
        let program = crate::ast::parse("t.grass", &tokens).unwrap();
        let diags = check_subset(&program).expect_err("array argument gated");
        assert!(diags[0].message.contains("array literals"), "{diags:?}");
    }

    fn test_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "grassc-wasm-test-{}-{nanos}-{name}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    /// Run a module under Node with the shipped host example.
    /// Returns None when node is not installed (the phone): the
    /// caller then falls back to structural checks, stated in
    /// BUILD-REPORT §82 — never a silent skip of the whole test.
    fn run_in_node(
        dir: &std::path::Path,
        name: &str,
        bytes: &[u8],
    ) -> Option<(String, String, i32)> {
        let wasm_path = dir.join(format!("{name}.wasm"));
        std::fs::write(&wasm_path, bytes).expect("write wasm");
        let host = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../examples/wasm-host.mjs");
        match Command::new("node").arg(&host).arg(&wasm_path).output() {
            Ok(output) => Some((
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
                output.status.code().unwrap_or(-1),
            )),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => panic!("spawn node: {err}"),
        }
    }

    fn read_uleb(bytes: &[u8], pos: &mut usize) -> u64 {
        let mut value = 0u64;
        let mut shift = 0;
        loop {
            let byte = bytes[*pos];
            *pos += 1;
            value |= ((byte & 0x7f) as u64) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
            shift += 7;
        }
    }

    /// (section ids in order, import names, export names)
    fn structure(bytes: &[u8]) -> (Vec<u8>, Vec<String>, Vec<String>) {
        assert_eq!(&bytes[0..4], b"\0asm", "wasm magic");
        assert_eq!(&bytes[4..8], &[1, 0, 0, 0], "wasm version");
        let mut pos = 8;
        let mut sections = Vec::new();
        let mut imports = Vec::new();
        let mut exports = Vec::new();
        while pos < bytes.len() {
            let id = bytes[pos];
            pos += 1;
            let size = read_uleb(bytes, &mut pos) as usize;
            let end = pos + size;
            sections.push(id);
            if id == 2 || id == 7 {
                let count = read_uleb(bytes, &mut pos);
                for _ in 0..count {
                    if id == 2 {
                        let module_len = read_uleb(bytes, &mut pos) as usize;
                        pos += module_len;
                    }
                    let name_len = read_uleb(bytes, &mut pos) as usize;
                    let name =
                        String::from_utf8(bytes[pos..pos + name_len].to_vec()).expect("utf8 name");
                    pos += name_len;
                    if id == 2 {
                        imports.push(name);
                        pos += 1; // kind
                        read_uleb(bytes, &mut pos); // type index
                    } else {
                        exports.push(name);
                        pos += 1; // kind
                        read_uleb(bytes, &mut pos); // index
                    }
                }
            }
            pos = end;
        }
        (sections, imports, exports)
    }

    #[test]
    fn wasm_core_executes_in_node() {
        let dir = test_dir("core");
        let source = r#"
fn fib(n) => if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
fn id(x) => x
fn boom() {
    print("boom")
    return true
}
fn classify(n) {
    if n < 0 {
        return "neg"
    } else if n == 0 {
        return "zero"
    }
    return "pos"
}
fn main() {
    print(fib(15))
    print(id(42))
    print(id("hello"))
    print(id(true))
    print(classify(-3))
    print(classify(0))
    print(classify(9))
    i := 0
    total := 0
    while true {
        i = i + 1
        if i % 2 == 0 {
            continue
        }
        if i > 9 {
            break
        }
        total = total + i
    }
    print(total)
    s := concat("grass", "-wasm")
    print(s)
    print(len(s))
    print(contains(s, "wasm"))
    print(contains(s, ""))
    print(contains(s, "native"))
    print(starts_with(s, "grass"))
    print(starts_with(s, "wasm"))
    print(s == "grass-wasm")
    print(s != "grass")
    print(to_string(-9223372036854775808))
    print(to_string(0))
    print(concat("n=", to_string(fib(10))))
    print(1.5 + 2.25)
    print(0.1 + 0.2)
    print(2.0)
    print(0.0001)
    print(1e16)
    print(-0.0)
    print(1.0 / 0.0)
    print(0.0 / 0.0)
    print(5.5 % 2.0)
    print(-5.5 % 2.0)
    print(to_float(7) / 2.0)
    print(float_to_int(-2.9))
    print(float_to_int(0.0 / 0.0))
    print(3 > 2 && false || true)
    print(false && boom())
    print(true || boom())
    n := eprint("to stderr")
    print(n)
    print(assert(1 < 2, "math holds"))
    print(-9223372036854775808)
    print(9223372036854775807 + 1)
}
"#;
        let bytes = compile_wasm(source).expect("core subset compiles to wasm");
        let (sections, imports, exports) = structure(&bytes);
        assert_eq!(sections, vec![1, 2, 3, 5, 6, 7, 10, 11]);
        assert_eq!(exports, vec!["memory", "main"]);
        for want in [
            "print_int",
            "print_bool",
            "print_float",
            "print_string",
            "eprint_string",
            "assert_fail",
            "fmod",
        ] {
            assert!(
                imports.iter().any(|name| name == want),
                "missing import {want}: {imports:?}"
            );
        }
        assert!(!imports.iter().any(|name| name == "exit_code"));
        match run_in_node(&dir, "core", &bytes) {
            Some((stdout, stderr, code)) => {
                assert_eq!(code, 0, "stderr: {stderr}");
                assert_eq!(stderr, "to stderr\n");
                assert_eq!(
                    stdout,
                    "610\n42\nhello\ntrue\nneg\nzero\npos\n25\ngrass-wasm\n10\ntrue\ntrue\nfalse\ntrue\nfalse\ntrue\ntrue\n-9223372036854775808\n0\nn=55\n3.75\n0.30000000000000004\n2.0\n0.0001\n1e+16\n-0.0\ninf\nnan\n1.5\n-1.5\n3.5\n-2\n0\ntrue\nfalse\ntrue\n9\ntrue\n-9223372036854775808\n-9223372036854775808\n"
                );
            }
            None => {
                // No node on this machine (phone): structure above
                // is the check; execution is verified where node
                // exists. Stated, not hidden (BUILD-REPORT §82).
            }
        }

        // exit_code: clamped, host exits, later prints never run.
        let bytes = compile_wasm(
            "fn main() {\n    print(\"before\")\n    x := exit_code(300)\n    print(x)\n}\n",
        )
        .expect("exit_code compiles");
        if let Some((stdout, _stderr, code)) = run_in_node(&dir, "exit", &bytes) {
            assert_eq!(stdout, "before\n");
            assert_eq!(code, 255);
        }

        // assert failure: host is told the message and location.
        let bytes = compile_wasm("fn main() {\n    print(assert(1 > 2, \"math broke\"))\n}\n")
            .expect("assert compiles");
        if let Some((_stdout, stderr, code)) = run_in_node(&dir, "assert", &bytes) {
            assert_ne!(code, 0);
            assert!(stderr.contains("math broke"), "stderr: {stderr}");
            assert!(stderr.contains("wasm-test.grass:2"), "stderr: {stderr}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasm_rejects_unsupported_clearly() {
        let cases: [(&str, &str); 10] = [
            ("fn main() { a := [1, 2] print(a[0]) }", "array literals"),
            (
                "fn main() { m := {\"a\": 1} print(m[\"a\"]) }",
                "map literals",
            ),
            (
                "fn main() { print(json_as_int(json_parse(\"1\"))) }",
                "json_as_int",
            ),
            (
                "fn main() { print(http_get(\"https://example.com/\")) }",
                "http_get",
            ),
            ("fn main() { for i in [1] { print(i) } }", "for loops"),
            ("fn f(a) => len(a)\nfn main() { print(f([1, 2])) }", "array"),
            ("fn main() { print(env(\"HOME\")) }", "env"),
            (
                "fn main() { print(substring(\"grass\", 0, 2)) }",
                "substring",
            ),
            (
                "fn main() { print(float_to_string(1.5)) }",
                "float_to_string",
            ),
            (
                "fn unused() => [1]\nfn main() { print(1) }",
                "array literals",
            ),
        ];
        for (source, want) in cases {
            let err = compile_wasm(source).expect_err("unsupported must reject");
            assert_eq!(err.len(), 1, "{source}: {err:?}");
            assert!(
                err[0].message.contains("wasm32 target does not support")
                    && err[0].message.contains(want),
                "{source}: message {:?} must name {want}",
                err[0].message
            );
        }
        // The AST gate points at the construct, not at line 0.
        let err = compile_wasm("fn main() {\n    print(1)\n    a := [1]\n    print(a[0])\n}\n")
            .expect_err("array rejects");
        assert_eq!((err[0].line, err[0].column), (3, 10), "{err:?}");
    }

    #[test]
    fn wasm_imports_only_what_is_used() {
        let bytes = compile_wasm("fn main() { print(40 + 2) }\n").expect("int program");
        let (sections, imports, exports) = structure(&bytes);
        assert_eq!(imports, vec!["print_int"]);
        assert_eq!(exports, vec!["memory", "main"]);
        // No strings: no data section.
        assert_eq!(sections, vec![1, 2, 3, 5, 6, 7, 10]);

        let bytes = compile_wasm("fn main() { print(\"hi\") }\n").expect("string program");
        let (_sections, imports, _exports) = structure(&bytes);
        assert_eq!(imports, vec!["print_string"]);

        let bytes = compile_wasm("fn main() { x := 1.5 print(x * 2.0) }\n").expect("float program");
        let (_sections, imports, _exports) = structure(&bytes);
        assert_eq!(imports, vec!["print_float"]);

        // A program that prints nothing imports nothing.
        let bytes = compile_wasm("fn main() { x := 1 x = x + 1 }\n").expect("quiet program");
        let (sections, imports, _exports) = structure(&bytes);
        assert!(imports.is_empty(), "{imports:?}");
        assert_eq!(sections, vec![1, 3, 5, 6, 7, 10]);
    }
}
