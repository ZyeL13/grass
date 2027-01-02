//! WebAssembly target (v3.29): `grass build --target wasm32`.
//!
//! Full parity: every Grass construct and builtin compiles
//! to wasm32 and runs with native semantics given a
//! conforming host (contract below). Cranelift compiles
//! WebAssembly *to* native code; it does not emit a `.wasm`
//! module, so this backend is a hand-rolled encoder over
//! the typed HIR plus a merged runtime: `wasm_runtime.c`
//! is compiled once, offline, to a freestanding wasm32
//! module (`scripts/build-wasm-runtime.sh`), embedded as
//! base64 text (`wasm_runtime_blob.rs`, so every tracked
//! file stays UTF-8; decoded back to the exact bytes by a
//! const fn below), and at program-build time this
//! module parses it, tree-shakes it to the entry points
//! the program uses (plus their call graph), remaps
//! function/type/global indices, and merges it with the
//! user functions encoded here. No clang, `cc`, or new
//! dependency is needed to build a `.wasm` on the phone.
//! The native pipeline (RC placement, Grass IR, Cranelift,
//! C runtimes, `cc` link) is untouched; this is a second
//! consumer of the same HIR the typechecker produced, so
//! inference, mutability, definite-assignment, print-shape
//! and every other type error are identical on both
//! targets — wasm accepts nothing native rejects.
//!
//! Values are pairs `(word, tag)`, mirroring the native
//! shape tag: `word` is the scalar itself (int, bool, f64
//! bits) or a pointer into linear memory (string, array,
//! map, JSON); `tag` is -1 for a scalar/string, otherwise
//! the container shape (0/2 array, 1/3 map, >= 4 JSON).
//! The tag travels through parameters, returns, array
//! elements and map values, which is what makes
//! polymorphic functions exact: `fn c(x) => clone(x)` called
//! with an int whose bits look like a heap pointer returns
//! the int, never a misread container, because dispatch
//! reads the tag, never the word. Arrays/maps/JSON share
//! a header (`len` at offset 0, `shape` at offset 8), so a
//! container result's tag is read from its header. Strings
//! are length-prefixed (i32 byte length + UTF-8 bytes;
//! `len` counts bytes, as native); literals are
//! deduplicated in a data segment.
//!
//! Host contract: the module exports `memory` and `main`
//! (`() -> ()`), the FFI ABI accessors
//! `grass_abi_version`/`grass_abi_manifest_ptr`/`_len`
//! (v1.3, section 108; entry-file `pub fn`s are exported
//! under their bare names, plus `grass_init` and
//! `grass_last_error_ptr`/`_len` when any exist), plus the
//! memory controls `grass_alloc`,
//! `grass_free`, `grass_arena_mark`, `grass_arena_reset`
//! and `grass_memory_*` when the runtime is merged. It
//! imports only what the program uses, from module `env`:
//! `print_int(i64)`, `print_bool(i32)`, `print_float(f64)`,
//! `print_string(ptr, len)`, `eprint_string(ptr, len)`,
//! `assert_fail(msg_ptr, msg_len, loc_ptr, loc_len)`,
//! `exit_code(i64)` (clamped to 0..=255; must not return),
//! `fmod(f64, f64) -> f64` (float `%` only),
//! `fatal(ptr, len)` (clean fatal message, newline
//! included; must not return — the Node host prints it to
//! stderr and exits 1, mirroring native fatals instead of
//! bare traps), `format_float(f64) -> ptr` (length-prefixed
//! native-format float text, allocated via `grass_alloc`;
//! float formatting is the host's job, as `print_float`
//! already was), `parse_float(ptr, len) -> f64` (correctly
//! rounded conversion of a validated JSON number token;
//! overflow is +/-inf, turned into the native
//! out-of-range error), and `host_call(op_ptr, op_len,
//! req_ptr, req_len) -> ptr` for the host-dependent
//! builtins (args/env/files/stdin/clock/sleep/exec/HTTP):
//! the request is JSON text, the response is a
//! length-prefixed JSON text allocated via `grass_alloc`
//! and parsed by the module's own JSON parser, with the
//! native `{"ok": ...}` / `{"error": ...}` /
//! `{"status": n, "body": s}` shapes. Print imports add
//! the newline, like native `print`. A malformed host
//! response is a clean fatal naming the contract
//! violation, never a guess. `grass_alloc` may only be
//! called from inside `host_call`/`format_float`
//! callbacks, after `main` has started.
//! `examples/wasm-host.mjs` is a Node host implementing
//! the whole contract for real (fs, exec without a shell,
//! HTTPS via curl); its stated limits are in that file
//! and the README. There is no WASI.
//!
//! Bounds, stated: allocation is a boundary-tag free-list
//! allocator with arena watermarks (v1.1, section 106):
//! runtime temporaries are freed and reused, and the host
//! can reset to a watermark between frames/calls so
//! repeated allocation is bounded by the live set plus
//! fragmentation; Grass values are arena-owned and must
//! be copied out before a reset that reclaims them. The
//! runtime shadow stack is the
//! first 1 MiB of memory when the runtime is merged (a
//! core-only program keeps the small layout: literals at
//! 1024, one page); clone nesting is capped at 8192 levels
//! with the native recursion message past it; user
//! recursion depth is the host's stack, so overflow traps
//! instead of native's clean `grass: recursion too deep`;
//! integer division/remainder by zero traps, as native,
//! and wasm also traps `i64::MIN / -1` where ARM64 native
//! wraps; a function over 500 parameters (pairs ride in
//! two i64s, hosts cap parameters at 1000) or over 50000
//! locals is a compile error naming the limit. The module
//! uses multi-value returns, `i64.trunc_sat_f64_s` and
//! `memory.copy`, so the host needs WebAssembly 2.0
//! (Node, current browsers, wasmtime). The hash index
//! seed is fixed (deterministic output), where native
//! seeds from `/dev/urandom`: crafted keys can degrade
//! map/JSON lookups toward quadratic, correctness and
//! insertion order unaffected.

use std::collections::{BTreeSet, HashMap};

use crate::ast::{HttpOp, JsonOp, Program, SysOp};
use crate::diag::Diagnostic;
use crate::types::{HirBinOp, HirBody, HirExpr, HirFunction, HirModule, HirStmt, IrType};

/// Where static string data starts in a core-only module.
/// The first KiB stays unused so a null-ish pointer is
/// never a valid string.
const DATA_BASE: u32 = 1024;
/// Engine limits worth naming instead of emitting a module
/// every host rejects: V8 caps parameters at 1000 (values
/// are pairs, so 500 Grass parameters) and locals at 50000.
const MAX_PARAMS: usize = 500;
const MAX_LOCALS: usize = 50_000;

// The embedded runtime module (see the header), stored
// as base64 text so no tracked file is binary (the raw
// `.wasm` broke the snapshot push, which is UTF-8 only).
// Decoded here, in a const fn, so the bytes the encoder
// parses are exactly the module clang produced — the
// blob header pins their length and sha256, and a wrong
// length or alphabet fails the Rust build, never a
// program build. Parsed, tree-shaken and merged by
// `emit` when the program uses any runtime entry point.
include!("wasm_runtime_blob.rs");

const fn b64_value(byte: u8) -> u32 {
    match byte {
        b'A'..=b'Z' => (byte - b'A') as u32,
        b'a'..=b'z' => (byte - b'a' + 26) as u32,
        b'0'..=b'9' => (byte - b'0' + 52) as u32,
        b'+' => 62,
        b'/' => 63,
        // Padding contributes zero bits; the byte count
        // check below keeps it to the final chunk.
        b'=' => 0,
        _ => panic!("wasm_runtime_blob.rs: invalid base64 byte"),
    }
}

const fn decode_runtime_wasm() -> [u8; RUNTIME_WASM_LEN] {
    let src = RUNTIME_WASM_B64.as_bytes();
    assert!(
        src.len() == RUNTIME_WASM_LEN.div_ceil(3) * 4,
        "wasm_runtime_blob.rs: base64 length does not match RUNTIME_WASM_LEN"
    );
    let mut out = [0u8; RUNTIME_WASM_LEN];
    let mut chunk = 0;
    while chunk * 4 < src.len() {
        let bits = (b64_value(src[chunk * 4]) << 18)
            | (b64_value(src[chunk * 4 + 1]) << 12)
            | (b64_value(src[chunk * 4 + 2]) << 6)
            | b64_value(src[chunk * 4 + 3]);
        let mut i = 0;
        while i < 3 {
            let index = chunk * 3 + i;
            if index < RUNTIME_WASM_LEN {
                out[index] = (bits >> (16 - 8 * i)) as u8;
            }
            i += 1;
        }
        chunk += 1;
    }
    out
}

static RUNTIME_WASM_BYTES: [u8; RUNTIME_WASM_LEN] = decode_runtime_wasm();
const RUNTIME_WASM: &[u8] = &RUNTIME_WASM_BYTES;

const I32: u8 = 0x7f;
const I64: u8 = 0x7e;
const F64: u8 = 0x7c;

fn unsupported(file: &str, line: usize, column: usize, what: &str) -> Diagnostic {
    Diagnostic::new(
        file,
        line,
        column,
        format!("wasm32 target does not support {what}"),
    )
}

/// AST gate: full parity means every construct is
/// supported; the one shape rejected here is a function
/// whose parameter pairs would pass the wasm host limit,
/// pointed at the function definition. Everything else is
/// judged by the shared typechecker (which runs first, so
/// ill-typed programs get their type error on either
/// target) and the total HIR scan in `emit`.
pub fn check_program(program: &Program) -> Result<(), Vec<Diagnostic>> {
    for func in program.functions.iter().chain([&program.main_fn]) {
        if func.params.len() > MAX_PARAMS {
            return Err(vec![unsupported(
                &func.file,
                func.line,
                func.column,
                &format!(
                    "a function with {} parameters (values ride in pairs and wasm hosts cap parameters at 1000, so the limit is {MAX_PARAMS})",
                    func.params.len()
                ),
            )]);
        }
    }
    Ok(())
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

fn drop(code: &mut Vec<u8>) {
    code.push(0x1a);
}

/// The scalar/string tag: every scalar pair carries -1.
fn tag_scalar(code: &mut Vec<u8>) {
    i64_const(code, -1);
}

// ---- What the program needs (imports, runtime, strings) ------------------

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
    /// Math host imports used (v1.2): math_pow/log/exp/
    /// sin/cos/tan/atan2/round. sqrt/floor/ceil/abs/min/max
    /// are wasm instructions, no import.
    math: BTreeSet<&'static str>,
    /// A multi-value block type `(i64, i64)` is emitted
    /// (if-expression or short-circuit operator).
    pair_block: bool,
    /// Runtime entry points (`gr_*` exports) the program
    /// calls directly; the merge adds their call graph.
    runtime_roots: BTreeSet<&'static str>,
    /// String literals in first-use order, deduplicated.
    strings: Vec<String>,
    strings_seen: std::collections::HashSet<String>,
}

impl Needs {
    fn runtime(&self) -> bool {
        !self.runtime_roots.is_empty()
    }
}

/// Element kind suffix for the split print variants, or
/// `None` for a shape the typechecker already rejects
/// (nested containers, unknown element type).
fn elem_kind(ty: &IrType) -> Option<&'static str> {
    match ty {
        IrType::Int => Some("int"),
        IrType::Float => Some("float"),
        IrType::Str => Some("string"),
        IrType::Bool => Some("bool"),
        IrType::Json => Some("json"),
        _ => None,
    }
}

struct Emitter<'a> {
    display: &'a str,
    needs: Needs,
    string_addr: HashMap<String, u32>,
    heap_start: u32,
    /// Import name -> function index.
    imports: HashMap<&'static str, u32>,
    /// Hand-encoded helper name -> function index.
    helpers: HashMap<&'static str, u32>,
    /// Runtime entry name -> function index (included only).
    runtime: HashMap<String, u32>,
    /// User function name -> function index.
    functions: HashMap<String, u32>,
    /// Type index of `() -> (i64, i64)` for pair blocks.
    pair_type: Option<u32>,
}

impl<'a> Emitter<'a> {
    fn err(&self, what: &str) -> Vec<Diagnostic> {
        // HIR carries no line/column; this backstop fires
        // only for shapes the AST gate cannot judge (host
        // limits, undefined calls on a raw HIR).
        vec![unsupported(self.display, 0, 0, what)]
    }

    fn err_plain(&self, message: &str) -> Vec<Diagnostic> {
        vec![Diagnostic::new(self.display, 0, 0, message)]
    }

    fn root(&mut self, name: &'static str) {
        self.needs.runtime_roots.insert(name);
    }

    /// Validate one expression, recording imports, runtime
    /// roots and strings. Total over HIR shapes: every
    /// variant is handled, nothing falls through to a
    /// panic.
    fn scan_expr(&mut self, expr: &HirExpr) -> Result<(), Vec<Diagnostic>> {
        match expr {
            HirExpr::Int(_) | HirExpr::Float(_) | HirExpr::Bool(_) | HirExpr::Var { .. } => Ok(()),
            HirExpr::Str(value) => {
                if self.needs.strings_seen.insert(value.clone()) {
                    self.needs.strings.push(value.clone());
                }
                Ok(())
            }
            HirExpr::Neg { value, .. } => self.scan_expr(value),
            HirExpr::Bin {
                op,
                left,
                right,
                is_float,
                ..
            } => {
                if *is_float && *op == HirBinOp::Mod {
                    self.needs.fmod = true;
                }
                if matches!(op, HirBinOp::And | HirBinOp::Or) {
                    self.needs.pair_block = true;
                }
                self.scan_expr(left)?;
                self.scan_expr(right)
            }
            HirExpr::If {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                self.needs.pair_block = true;
                self.scan_expr(cond)?;
                self.scan_expr(then_expr)?;
                self.scan_expr(else_expr)
            }
            HirExpr::Call { name, args, .. } => {
                if !self.functions.contains_key(name) {
                    return Err(self.err(&format!("a call to undefined function '{name}'")));
                }
                for arg in args {
                    self.scan_expr(arg)?;
                }
                Ok(())
            }
            HirExpr::ArrayLit { elems, .. } => {
                self.root("gr_array_new");
                self.root("gr_array_set");
                for elem in elems {
                    self.scan_expr(elem)?;
                }
                Ok(())
            }
            HirExpr::MapLit { entries, .. } => {
                self.root("gr_map_new");
                self.root("gr_map_put");
                for (key, value) in entries {
                    self.scan_expr(key)?;
                    self.scan_expr(value)?;
                }
                Ok(())
            }
            HirExpr::Index {
                array,
                index,
                is_map,
                ..
            } => {
                self.root(if *is_map {
                    "gr_map_get"
                } else {
                    "gr_array_get"
                });
                self.root("gr_last_tag");
                self.scan_expr(array)?;
                self.scan_expr(index)
            }
            HirExpr::Clone { value, .. } => {
                self.root("gr_clone");
                self.scan_expr(value)
            }
            HirExpr::Len { value, .. } => self.scan_expr(value),
            HirExpr::Push { array, value, .. } => {
                self.root("gr_array_push");
                self.scan_expr(array)?;
                self.scan_expr(value)
            }
            HirExpr::Has { map, key } => {
                self.root("gr_map_has");
                self.scan_expr(map)?;
                self.scan_expr(key)
            }
            HirExpr::Del { map, key } => {
                self.root("gr_map_del");
                self.scan_expr(map)?;
                self.scan_expr(key)
            }
            HirExpr::JsonBuiltin { op, args, .. } => {
                self.root(json_root(*op));
                for arg in args {
                    self.scan_expr(arg)?;
                }
                Ok(())
            }
            HirExpr::HttpBuiltin { op, args, .. } => {
                self.root(http_root(*op));
                for arg in args {
                    self.scan_expr(arg)?;
                }
                Ok(())
            }
            HirExpr::SysBuiltin { op, args, .. } => {
                match op {
                    SysOp::Eprint => self.needs.eprint = true,
                    SysOp::Assert => self.needs.assert = true,
                    SysOp::ExitCode => self.needs.exit = true,
                    SysOp::ToFloat
                    | SysOp::FloatToInt
                    | SysOp::Sqrt
                    | SysOp::Floor
                    | SysOp::Ceil
                    | SysOp::Abs
                    | SysOp::Min
                    | SysOp::Max
                    | SysOp::MathPi
                    | SysOp::MathE => {}
                    SysOp::Pow => {
                        self.needs.math.insert("math_pow");
                    }
                    SysOp::Log => {
                        self.needs.math.insert("math_log");
                    }
                    SysOp::Exp => {
                        self.needs.math.insert("math_exp");
                    }
                    SysOp::Round => {
                        self.needs.math.insert("math_round");
                    }
                    SysOp::Sin => {
                        self.needs.math.insert("math_sin");
                    }
                    SysOp::Cos => {
                        self.needs.math.insert("math_cos");
                    }
                    SysOp::Tan => {
                        self.needs.math.insert("math_tan");
                    }
                    SysOp::Atan2 => {
                        self.needs.math.insert("math_atan2");
                    }
                    other => self.root(sys_root(*other)),
                }
                for arg in args {
                    self.scan_expr(arg)?;
                }
                Ok(())
            }
        }
    }

    fn scan_stmt(&mut self, stmt: &HirStmt) -> Result<(), Vec<Diagnostic>> {
        match stmt {
            HirStmt::Decl { value, .. } | HirStmt::Assign { value, .. } => self.scan_expr(value),
            HirStmt::IndexAssign {
                index,
                value,
                is_map,
                ..
            } => {
                self.root(if *is_map {
                    "gr_map_put"
                } else {
                    "gr_array_assign"
                });
                self.scan_expr(index)?;
                self.scan_expr(value)
            }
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
                    IrType::Array(elem) => {
                        let kind = elem_kind(&elem).ok_or_else(|| {
                            self.err_plain(
                                "cannot print this array (the typechecker rejects nested or unknown-typed array print on both targets)",
                            )
                        })?;
                        self.root(print_root("array", kind));
                    }
                    IrType::Map(elem) => {
                        let kind = elem_kind(&elem).ok_or_else(|| {
                            self.err_plain(
                                "cannot print this map (the typechecker rejects nested or unknown-typed map print on both targets)",
                            )
                        })?;
                        self.root(print_root("map", kind));
                    }
                    IrType::Json => self.root("gr_print_json"),
                    IrType::Unknown => {
                        return Err(self.err_plain(
                            "cannot print a value of unknown type (the typechecker rejects this on both targets)",
                        ));
                    }
                }
                self.scan_expr(value)
            }
            HirStmt::For {
                array,
                is_map,
                body,
                ..
            } => {
                if *is_map {
                    self.root("gr_map_key_at");
                } else {
                    self.root("gr_array_get");
                    self.root("gr_last_tag");
                }
                self.scan_expr(array)?;
                for stmt in body {
                    self.scan_stmt(stmt)?;
                }
                Ok(())
            }
            HirStmt::Break | HirStmt::Continue => Ok(()),
            HirStmt::Return { value } => self.scan_expr(value),
        }
    }
}

fn print_root(container: &str, kind: &str) -> &'static str {
    match (container, kind) {
        ("array", "int") => "gr_print_array_int",
        ("array", "float") => "gr_print_array_float",
        ("array", "string") => "gr_print_array_string",
        ("array", "bool") => "gr_print_array_bool",
        ("array", _) => "gr_print_array_json",
        ("map", "int") => "gr_print_map_int",
        ("map", "float") => "gr_print_map_float",
        ("map", "string") => "gr_print_map_string",
        ("map", "bool") => "gr_print_map_bool",
        _ => "gr_print_map_json",
    }
}

fn json_root(op: JsonOp) -> &'static str {
    match op {
        JsonOp::Parse => "gr_json_parse",
        JsonOp::Stringify => "gr_json_stringify",
        JsonOp::Kind => "gr_json_kind",
        JsonOp::Get => "gr_json_get",
        JsonOp::At => "gr_json_at",
        JsonOp::Len => "gr_json_len",
        JsonOp::Has => "gr_json_has",
        JsonOp::AsInt => "gr_json_as_int",
        JsonOp::AsFloat => "gr_json_as_float",
        JsonOp::AsString => "gr_json_as_string",
        JsonOp::AsBool => "gr_json_as_bool",
        JsonOp::IsNull => "gr_json_is_null",
        JsonOp::IsError => "gr_is_error",
        JsonOp::ErrorMessage => "gr_error_message",
        JsonOp::WithContext => "gr_with_context",
        JsonOp::ExpectOk => "gr_expect_ok",
        JsonOp::Obj => "gr_json_obj",
        JsonOp::Arr => "gr_json_arr",
        JsonOp::Null => "gr_json_null",
        JsonOp::FromString => "gr_json_from_string",
        JsonOp::FromInt => "gr_json_from_int",
        JsonOp::FromFloat => "gr_json_from_float",
        JsonOp::FromBool => "gr_json_from_bool",
        JsonOp::Set => "gr_json_set",
        JsonOp::Push => "gr_json_push",
        JsonOp::Del => "gr_json_del",
    }
}

fn http_root(op: HttpOp) -> &'static str {
    match op {
        HttpOp::Get => "gr_http_get",
        HttpOp::PostJson => "gr_http_post_json",
        HttpOp::GetH => "gr_http_get_h",
        HttpOp::PostJsonH => "gr_http_post_json_h",
    }
}

fn sys_root(op: SysOp) -> &'static str {
    match op {
        SysOp::Args => "gr_host_args",
        SysOp::Env => "gr_host_env",
        SysOp::ReadFile => "gr_host_read_file",
        SysOp::WriteFile => "gr_host_write_file",
        SysOp::SleepMs => "gr_host_sleep_ms",
        SysOp::Concat => "gr_concat",
        SysOp::Contains => "gr_contains",
        SysOp::StartsWith => "gr_starts_with",
        SysOp::Trim => "gr_trim",
        SysOp::ToInt => "gr_to_int",
        SysOp::NowMs => "gr_host_now_ms",
        SysOp::ToString => "gr_to_string",
        SysOp::Split => "gr_split",
        SysOp::Join => "gr_join",
        SysOp::ListDir => "gr_host_list_dir",
        SysOp::Substring => "gr_substring",
        SysOp::Replace => "gr_replace",
        SysOp::PathJoin => "gr_path_join",
        SysOp::FileExists => "gr_host_file_exists",
        SysOp::Mkdir => "gr_host_mkdir",
        SysOp::RemoveFile => "gr_host_remove_file",
        SysOp::AppendFile => "gr_host_append_file",
        SysOp::ReadStdin => "gr_host_read_stdin",
        SysOp::FormatMs => "gr_format_ms",
        SysOp::FloatToString => "gr_float_to_string",
        SysOp::Exec => "gr_host_exec",
        SysOp::RngSeed => "gr_rng_seed",
        SysOp::RngNext => "gr_rng_next",
        SysOp::RngRange => "gr_rng_range",
        SysOp::RngFloat => "gr_rng_float",
        SysOp::StrEq => "gr_str_eq",
        // Handled without the runtime by the caller.
        SysOp::ExitCode
        | SysOp::Eprint
        | SysOp::ToFloat
        | SysOp::FloatToInt
        | SysOp::Assert
        | SysOp::Pow
        | SysOp::Sqrt
        | SysOp::Log
        | SysOp::Exp
        | SysOp::Floor
        | SysOp::Ceil
        | SysOp::Round
        | SysOp::Abs
        | SysOp::Min
        | SysOp::Max
        | SysOp::Sin
        | SysOp::Cos
        | SysOp::Tan
        | SysOp::Atan2
        | SysOp::MathPi
        | SysOp::MathE => {
            unreachable!("sys_root for a non-runtime builtin")
        }
    }
}

// ---- The embedded runtime module: parse, shake, rewrite ------------------

#[derive(Clone, PartialEq, Eq, Hash)]
struct Sig {
    params: Vec<u8>,
    results: Vec<u8>,
}

struct RuntimeFn {
    locals: Vec<(u32, u8)>,
    code: Vec<u8>,
}

struct RuntimeModule {
    types: Vec<Sig>,
    /// Import names in order; every import is a function
    /// from `env` (checked at parse).
    import_names: Vec<String>,
    import_types: Vec<u32>,
    /// Defined function type indices, in order.
    func_types: Vec<u32>,
    /// (value type, mutable, init expression bytes incl. end)
    globals: Vec<(u8, bool, Vec<u8>)>,
    /// Export name -> (kind, index).
    exports: HashMap<String, (u8, u32)>,
    code: Vec<RuntimeFn>,
    /// Active data segments (offset, bytes).
    data: Vec<(u32, Vec<u8>)>,
    /// End of runtime data + BSS (`__data_end` export value
    /// is read from the global init; this is the max data
    /// end, and the literal base uses the larger).
    data_end: u32,
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Reader { bytes, pos: 0 }
    }
    fn done(&self) -> bool {
        self.pos >= self.bytes.len()
    }
    fn byte(&mut self) -> Result<u8, String> {
        let byte = *self.bytes.get(self.pos).ok_or("unexpected end")?;
        self.pos += 1;
        Ok(byte)
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).ok_or("overflow")?;
        let slice = self.bytes.get(self.pos..end).ok_or("unexpected end")?;
        self.pos = end;
        Ok(slice)
    }
    fn uleb(&mut self) -> Result<u64, String> {
        let mut value: u64 = 0;
        let mut shift = 0;
        loop {
            let byte = self.byte()?;
            value |= ((byte & 0x7f) as u64) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
            if shift >= 64 {
                return Err("LEB128 too long".to_string());
            }
        }
    }
    fn sleb(&mut self) -> Result<i64, String> {
        let mut value: i64 = 0;
        let mut shift = 0;
        loop {
            let byte = self.byte()?;
            value |= ((byte & 0x7f) as i64) << shift;
            shift += 7;
            if byte & 0x80 == 0 {
                if shift < 64 && byte & 0x40 != 0 {
                    value |= -1i64 << shift;
                }
                return Ok(value);
            }
            if shift >= 64 {
                return Err("LEB128 too long".to_string());
            }
        }
    }
    fn name(&mut self) -> Result<String, String> {
        let len = self.uleb()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| "invalid UTF-8 name".to_string())
    }
    fn valtypes(&mut self) -> Result<Vec<u8>, String> {
        let count = self.uleb()? as usize;
        let bytes = self.take(count)?;
        for &ty in bytes {
            if ![I32, I64, F64, 0x7d].contains(&ty) {
                return Err(format!("unsupported value type {ty:#x}"));
            }
        }
        Ok(bytes.to_vec())
    }
}

/// Parse the embedded runtime. Total: any shape the merge
/// does not understand (tables, elements, call_indirect
/// data count, passive data, unknown imports/globals) is
/// an error, never a panic — it would mean the blob was
/// regenerated with different flags than
/// `scripts/build-wasm-runtime.sh` states.
fn parse_runtime(bytes: &[u8]) -> Result<RuntimeModule, String> {
    let mut reader = Reader::new(bytes);
    if reader.take(4)? != b"\0asm" || reader.take(4)? != [1, 0, 0, 0] {
        return Err("bad magic/version".to_string());
    }
    let mut module = RuntimeModule {
        types: Vec::new(),
        import_names: Vec::new(),
        import_types: Vec::new(),
        func_types: Vec::new(),
        globals: Vec::new(),
        exports: HashMap::new(),
        code: Vec::new(),
        data: Vec::new(),
        data_end: 0,
    };
    let mut last_section = 0u8;
    while !reader.done() {
        let id = reader.byte()?;
        let size = reader.uleb()? as usize;
        let body = reader.take(size)?;
        if id == 0 {
            continue; // custom section (names etc.): dropped
        }
        if id <= last_section {
            return Err(format!("section {id} out of order"));
        }
        last_section = id;
        let mut r = Reader::new(body);
        match id {
            1 => {
                for _ in 0..r.uleb()? {
                    if r.byte()? != 0x60 {
                        return Err("non-function type".to_string());
                    }
                    let params = r.valtypes()?;
                    let results = r.valtypes()?;
                    module.types.push(Sig { params, results });
                }
            }
            2 => {
                for _ in 0..r.uleb()? {
                    let module_name = r.name()?;
                    let name = r.name()?;
                    let kind = r.byte()?;
                    if module_name != "env" || kind != 0 {
                        return Err(format!("unsupported import {module_name}.{name}"));
                    }
                    module.import_names.push(name);
                    module.import_types.push(r.uleb()? as u32);
                }
            }
            3 => {
                for _ in 0..r.uleb()? {
                    module.func_types.push(r.uleb()? as u32);
                }
            }
            5 => {
                // Memory: exactly one, declared by us in the
                // merged module; only its presence is noted.
                if r.uleb()? != 1 {
                    return Err("runtime memory count is not 1".to_string());
                }
                let flags = r.uleb()?;
                r.uleb()?; // minimum pages (recomputed)
                if flags & 1 != 0 {
                    r.uleb()?; // maximum (dropped: ours is unbounded)
                }
                if flags > 1 {
                    return Err("shared/memory64 runtime memory".to_string());
                }
            }
            6 => {
                for _ in 0..r.uleb()? {
                    let ty = r.byte()?;
                    let mutable = r.byte()? != 0;
                    if ty != I32 {
                        return Err("non-i32 runtime global".to_string());
                    }
                    let start = r.pos;
                    // Init expression: i32.const <sleb> end.
                    if r.byte()? != 0x41 {
                        return Err("runtime global init is not i32.const".to_string());
                    }
                    r.sleb()?;
                    if r.byte()? != 0x0b {
                        return Err("runtime global init has no end".to_string());
                    }
                    module
                        .globals
                        .push((ty, mutable, body[start..r.pos].to_vec()));
                }
            }
            7 => {
                for _ in 0..r.uleb()? {
                    let name = r.name()?;
                    let kind = r.byte()?;
                    let index = r.uleb()? as u32;
                    module.exports.insert(name, (kind, index));
                }
            }
            10 => {
                for _ in 0..r.uleb()? {
                    let size = r.uleb()? as usize;
                    let fn_body = r.take(size)?;
                    let mut fr = Reader::new(fn_body);
                    let mut locals = Vec::new();
                    for _ in 0..fr.uleb()? {
                        let count = fr.uleb()? as u32;
                        let ty = fr.byte()?;
                        locals.push((count, ty));
                    }
                    let code = fn_body[fr.pos..].to_vec();
                    module.code.push(RuntimeFn { locals, code });
                }
            }
            11 => {
                for _ in 0..r.uleb()? {
                    let flags = r.uleb()?;
                    if flags != 0 {
                        return Err("passive/declared runtime data".to_string());
                    }
                    if r.byte()? != 0x41 {
                        return Err("runtime data offset is not i32.const".to_string());
                    }
                    let offset = r.sleb()?;
                    if r.byte()? != 0x0b {
                        return Err("runtime data offset has no end".to_string());
                    }
                    let len = r.uleb()? as usize;
                    let segment = r.take(len)?.to_vec();
                    let offset = u32::try_from(offset).map_err(|_| "data offset")?;
                    module.data_end = module
                        .data_end
                        .max(offset.saturating_add(segment.len() as u32));
                    module.data.push((offset, segment));
                }
            }
            other => return Err(format!("unsupported runtime section {other}")),
        }
        if !r.done() {
            return Err(format!("trailing bytes in runtime section {id}"));
        }
    }
    if module.code.len() != module.func_types.len() {
        return Err("runtime function/code count mismatch".to_string());
    }
    // __data_end covers BSS past the last data segment.
    if let Some(&(kind, index)) = module.exports.get("__data_end") {
        if kind != 3 {
            return Err("__data_end is not a global".to_string());
        }
        let (_, _, init) = module
            .globals
            .get(index as usize)
            .ok_or("__data_end global out of range")?;
        let mut r = Reader::new(init);
        r.byte()?;
        let value = r.sleb()?;
        let value = u32::try_from(value).map_err(|_| "__data_end value")?;
        module.data_end = module.data_end.max(value);
    }
    Ok(module)
}

/// One decoded instruction, for reachability + rewriting.
enum Instr {
    /// Copy verbatim (opcode + immediates already in `raw`).
    Raw(Vec<u8>),
    Block {
        opcode: u8,
        block_type: i64,
    },
    Call(u32),
    Global {
        opcode: u8,
        index: u32,
    },
    RefFunc(u32),
}

fn decode_instrs(code: &[u8]) -> Result<Vec<Instr>, String> {
    let mut r = Reader::new(code);
    let mut out = Vec::new();
    while !r.done() {
        let start = r.pos;
        let opcode = r.byte()?;
        let instr = match opcode {
            0x02..=0x04 => Instr::Block {
                opcode,
                block_type: r.sleb()?,
            },
            0x0c | 0x0d => {
                r.uleb()?;
                Instr::Raw(code[start..r.pos].to_vec())
            }
            0x0e => {
                let count = r.uleb()?;
                for _ in 0..=count {
                    r.uleb()?;
                }
                Instr::Raw(code[start..r.pos].to_vec())
            }
            0x10 => Instr::Call(r.uleb()? as u32),
            0x11 => return Err("call_indirect in runtime".to_string()),
            0x1b => Instr::Raw(code[start..r.pos].to_vec()),
            0x1c => {
                let count = r.uleb()? as usize;
                r.take(count)?;
                Instr::Raw(code[start..r.pos].to_vec())
            }
            0x20..=0x22 => {
                r.uleb()?;
                Instr::Raw(code[start..r.pos].to_vec())
            }
            0x23 | 0x24 => Instr::Global {
                opcode,
                index: r.uleb()? as u32,
            },
            0x25 | 0x26 => return Err("table instruction in runtime".to_string()),
            0x28..=0x3e => {
                r.uleb()?; // align
                r.uleb()?; // offset
                Instr::Raw(code[start..r.pos].to_vec())
            }
            0x3f | 0x40 => {
                r.byte()?;
                Instr::Raw(code[start..r.pos].to_vec())
            }
            0x41 | 0x42 => {
                r.sleb()?;
                Instr::Raw(code[start..r.pos].to_vec())
            }
            0x43 => {
                r.take(4)?;
                Instr::Raw(code[start..r.pos].to_vec())
            }
            0x44 => {
                r.take(8)?;
                Instr::Raw(code[start..r.pos].to_vec())
            }
            0xd0 => {
                r.byte()?;
                Instr::Raw(code[start..r.pos].to_vec())
            }
            0xd2 => Instr::RefFunc(r.uleb()? as u32),
            0xfc => {
                let sub = r.uleb()?;
                match sub {
                    // Saturating truncations: no immediates.
                    0..=7 => {}
                    // memory.init / data.drop / memory.copy /
                    // memory.fill / table.* — only the memory
                    // forms are expected from clang here.
                    8 => {
                        r.uleb()?;
                        r.byte()?;
                    }
                    9 => {
                        r.uleb()?;
                    }
                    10 | 11 => {
                        r.byte()?;
                        r.byte()?;
                    }
                    _ => return Err(format!("unsupported 0xfc sub-opcode {sub}")),
                }
                Instr::Raw(code[start..r.pos].to_vec())
            }
            0xfb | 0xfd | 0xfe => {
                return Err(format!("unsupported opcode prefix {opcode:#x} in runtime"));
            }
            // Everything else in the MVP numeric/control set
            // has no immediates. An opcode outside the known
            // ranges is an error, not a guess.
            0x00 | 0x01 | 0x05 | 0x0b | 0x0f | 0x1a | 0x45..=0xc4 => {
                Instr::Raw(code[start..r.pos].to_vec())
            }
            other => return Err(format!("unsupported runtime opcode {other:#x}")),
        };
        out.push(instr);
    }
    Ok(out)
}

// ---- User function encoding (pairs) ---------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Frame {
    Break,
    Loop,
    Continue,
    If,
}

struct FnCtx<'e, 'a> {
    emitter: &'e Emitter<'a>,
    /// Named local base index (word at base, tag at base+1).
    locals: HashMap<String, u32>,
    /// First scratch local index; scratch grows upward and
    /// is freed LIFO by restoring `scratch_used`.
    scratch_base: u32,
    scratch_used: u32,
    scratch_max: u32,
    frames: Vec<Frame>,
    is_main: bool,
}

impl<'e, 'a> FnCtx<'e, 'a> {
    fn scratch(&mut self, count: u32) -> u32 {
        let base = self.scratch_base + self.scratch_used;
        self.scratch_used += count;
        self.scratch_max = self.scratch_max.max(self.scratch_used);
        base
    }

    fn free_scratch(&mut self, mark: u32) {
        self.scratch_used = mark;
    }

    fn branch_depth(&self, target: Frame) -> u32 {
        for (index, frame) in self.frames.iter().rev().enumerate() {
            if *frame == target {
                return index as u32;
            }
        }
        // break/continue outside a loop is a typechecker
        // error; this depth is never emitted for checked HIR.
        0
    }

    fn call_runtime(&self, code: &mut Vec<u8>, name: &str) {
        let index = *self
            .emitter
            .runtime
            .get(name)
            .expect("runtime root included by scan");
        call(code, index);
    }

    fn call_helper(&self, code: &mut Vec<u8>, name: &str) {
        let index = *self
            .emitter
            .helpers
            .get(name)
            .expect("helper included by scan");
        call(code, index);
    }

    /// Store the pair on the stack into a named local
    /// (tag first: it is on top).
    fn store_pair(&self, code: &mut Vec<u8>, base: u32) {
        local_set(code, base + 1);
        local_set(code, base);
    }

    fn load_pair(&self, code: &mut Vec<u8>, base: u32) {
        local_get(code, base);
        local_get(code, base + 1);
    }

    /// Evaluate and keep only the word (scalar/container
    /// pointer), dropping the tag.
    fn eval_word(&mut self, code: &mut Vec<u8>, expr: &HirExpr) -> Result<(), Vec<Diagnostic>> {
        self.expr(code, expr)?;
        drop(code);
        Ok(())
    }

    /// Evaluate a pointer-valued expression to an i32.
    fn eval_ptr(&mut self, code: &mut Vec<u8>, expr: &HirExpr) -> Result<(), Vec<Diagnostic>> {
        self.eval_word(code, expr)?;
        code.push(0xa7); // i32.wrap_i64
        Ok(())
    }

    /// Stack: i32 container pointer. Produce the pair by
    /// reading the shape tag from the header.
    fn finish_container(&mut self, code: &mut Vec<u8>) {
        let mark = self.scratch_used;
        let tmp = self.scratch(1);
        code.push(0xad); // i64.extend_i32_u (scratch is i64)
        local_tee(code, tmp);
        local_get(code, tmp);
        code.push(0xa7); // i32.wrap_i64
        code.push(0x29); // i64.load
        uleb(code, 3);
        uleb(code, 8);
        self.free_scratch(mark);
    }

    fn expr(&mut self, code: &mut Vec<u8>, expr: &HirExpr) -> Result<(), Vec<Diagnostic>> {
        match expr {
            HirExpr::Int(value) => {
                i64_const(code, *value);
                tag_scalar(code);
            }
            HirExpr::Float(value) => {
                // Word is the f64 bit pattern; arithmetic
                // reinterprets. Constants are never NaN/inf
                // (the lexer rejects them).
                i64_const(code, value.to_bits() as i64);
                tag_scalar(code);
            }
            HirExpr::Bool(value) => {
                i64_const(code, i64::from(*value));
                tag_scalar(code);
            }
            HirExpr::Str(value) => {
                let addr = *self
                    .emitter
                    .string_addr
                    .get(value)
                    .expect("string collected by scan");
                i64_const(code, i64::from(addr));
                tag_scalar(code);
            }
            HirExpr::Var { name, .. } => {
                let base = *self
                    .locals
                    .get(name)
                    .expect("local collected before encoding");
                self.load_pair(code, base);
            }
            HirExpr::Neg { value, is_float } => {
                if *is_float {
                    self.eval_word(code, value)?;
                    code.push(0xbf); // f64.reinterpret_i64
                    code.push(0x9a); // f64.neg
                    code.push(0xbd); // i64.reinterpret_f64
                } else {
                    // 0 - x, so i64::MIN wraps like native.
                    i64_const(code, 0);
                    self.eval_word(code, value)?;
                    code.push(0x7d); // i64.sub
                }
                tag_scalar(code);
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
                self.eval_word(code, cond)?;
                code.push(0xa7); // i32.wrap_i64
                code.push(0x04); // if
                sleb(code, i64::from(self.emitter.pair_type.expect("pair type")));
                self.frames.push(Frame::If);
                self.expr(code, then_expr)?;
                code.push(0x05); // else
                self.expr(code, else_expr)?;
                self.frames.pop();
                code.push(0x0b); // end
            }
            HirExpr::Call { name, args, .. } => {
                for arg in args {
                    self.expr(code, arg)?;
                }
                let index = *self
                    .emitter
                    .functions
                    .get(name)
                    .expect("call checked by scan");
                call(code, index);
            }
            HirExpr::ArrayLit { elems, .. } => {
                // Elements evaluate left to right into
                // scratch before allocation, so side effects
                // and allocation order match native.
                let mark = self.scratch_used;
                let temps = self.scratch(2 * elems.len() as u32);
                for (i, elem) in elems.iter().enumerate() {
                    self.expr(code, elem)?;
                    self.store_pair(code, temps + 2 * i as u32);
                }
                let ptr = self.scratch(1);
                i64_const(code, elems.len() as i64);
                self.call_runtime(code, "gr_array_new");
                code.push(0xad); // extend (scratch is i64)
                local_set(code, ptr);
                for i in 0..elems.len() {
                    local_get(code, ptr);
                    code.push(0xa7); // wrap
                    i64_const(code, i as i64);
                    self.load_pair(code, temps + 2 * i as u32);
                    self.call_runtime(code, "gr_array_set");
                }
                local_get(code, ptr);
                code.push(0xa7);
                self.finish_container(code);
                self.free_scratch(mark);
            }
            HirExpr::MapLit { entries, .. } => {
                let mark = self.scratch_used;
                let temps = self.scratch(3 * entries.len() as u32);
                for (i, (key, value)) in entries.iter().enumerate() {
                    self.eval_word(code, key)?;
                    local_set(code, temps + 3 * i as u32);
                    self.expr(code, value)?;
                    self.store_pair(code, temps + 3 * i as u32 + 1);
                }
                let ptr = self.scratch(1);
                self.call_runtime(code, "gr_map_new");
                code.push(0xad);
                local_set(code, ptr);
                for i in 0..entries.len() {
                    local_get(code, ptr);
                    code.push(0xa7);
                    local_get(code, temps + 3 * i as u32);
                    code.push(0xa7);
                    self.load_pair(code, temps + 3 * i as u32 + 1);
                    self.call_runtime(code, "gr_map_put");
                }
                local_get(code, ptr);
                code.push(0xa7);
                self.finish_container(code);
                self.free_scratch(mark);
            }
            HirExpr::Index {
                array,
                index,
                is_map,
                ..
            } => {
                self.eval_ptr(code, array)?;
                if *is_map {
                    self.eval_ptr(code, index)?;
                    self.call_runtime(code, "gr_map_get");
                } else {
                    self.eval_word(code, index)?;
                    self.call_runtime(code, "gr_array_get");
                }
                // Element tag was stashed by the runtime.
                self.call_runtime(code, "gr_last_tag");
            }
            HirExpr::Clone { value, .. } => {
                // Clone preserves shape, so the result tag
                // is the input tag; the runtime dispatches
                // on it (scalar/string pass through).
                let mark = self.scratch_used;
                let tmp = self.scratch(2);
                self.expr(code, value)?;
                self.store_pair(code, tmp);
                self.load_pair(code, tmp);
                self.call_runtime(code, "gr_clone");
                local_get(code, tmp + 1);
                self.free_scratch(mark);
            }
            HirExpr::Len { value, is_string } => {
                self.eval_ptr(code, value)?;
                if *is_string {
                    code.push(0x28); // i32.load
                    uleb(code, 2);
                    uleb(code, 0);
                    code.push(0xad); // i64.extend_i32_u
                } else {
                    code.push(0x29); // i64.load (array/map len)
                    uleb(code, 3);
                    uleb(code, 0);
                }
                tag_scalar(code);
            }
            HirExpr::Push { array, value, .. } => {
                self.eval_ptr(code, array)?;
                self.expr(code, value)?;
                self.call_runtime(code, "gr_array_push");
                self.finish_container(code);
            }
            HirExpr::Has { map, key } => {
                self.eval_ptr(code, map)?;
                self.eval_ptr(code, key)?;
                self.call_runtime(code, "gr_map_has");
                tag_scalar(code);
            }
            HirExpr::Del { map, key } => {
                // del removes in place and returns whether
                // the entry existed, like native.
                self.eval_ptr(code, map)?;
                self.eval_ptr(code, key)?;
                self.call_runtime(code, "gr_map_del");
                tag_scalar(code);
            }
            HirExpr::JsonBuiltin { op, args, .. } => self.json_call(code, *op, args)?,
            HirExpr::HttpBuiltin { op, args, .. } => {
                for arg in args {
                    self.eval_ptr(code, arg)?;
                }
                self.call_runtime(code, http_root(*op));
                self.finish_container(code);
            }
            HirExpr::SysBuiltin { op, args, ty } => self.sys_call(code, *op, args, ty)?,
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
        match op {
            // Short-circuit: the right side runs only when
            // the left does not decide, like native.
            HirBinOp::And | HirBinOp::Or => {
                self.eval_word(code, left)?;
                code.push(0xa7);
                code.push(0x04); // if
                sleb(code, i64::from(self.emitter.pair_type.expect("pair type")));
                self.frames.push(Frame::If);
                if op == HirBinOp::And {
                    self.expr(code, right)?;
                    code.push(0x05);
                    i64_const(code, 0);
                    tag_scalar(code);
                } else {
                    i64_const(code, 1);
                    tag_scalar(code);
                    code.push(0x05);
                    self.expr(code, right)?;
                }
                self.frames.pop();
                code.push(0x0b);
                return Ok(());
            }
            _ => {}
        }
        if is_float {
            self.eval_word(code, left)?;
            code.push(0xbf); // f64.reinterpret_i64
            self.eval_word(code, right)?;
            code.push(0xbf); // f64.reinterpret_i64
            match op {
                HirBinOp::Add => code.push(0xa0),
                HirBinOp::Sub => code.push(0xa1),
                HirBinOp::Mul => code.push(0xa2),
                HirBinOp::Div => code.push(0xa3),
                HirBinOp::Mod => {
                    let index = *self.emitter.imports.get("fmod").expect("fmod scanned");
                    call(code, index);
                }
                HirBinOp::Eq => code.push(0x61),
                HirBinOp::Ne => code.push(0x62),
                HirBinOp::Lt => code.push(0x63),
                HirBinOp::Gt => code.push(0x64),
                HirBinOp::Le => code.push(0x65),
                HirBinOp::Ge => code.push(0x66),
                _ => unreachable!("float binop outside the float set"),
            }
            if matches!(
                op,
                HirBinOp::Eq
                    | HirBinOp::Ne
                    | HirBinOp::Lt
                    | HirBinOp::Gt
                    | HirBinOp::Le
                    | HirBinOp::Ge
            ) {
                code.push(0xad); // i64.extend_i32_u (bool)
            } else {
                code.push(0xbd); // i64.reinterpret_f64
            }
            tag_scalar(code);
            return Ok(());
        }
        self.eval_word(code, left)?;
        self.eval_word(code, right)?;
        let (opcode, is_bool) = match op {
            HirBinOp::Add => (0x7c, false),
            HirBinOp::Sub => (0x7d, false),
            HirBinOp::Mul => (0x7e, false),
            // div_s/rem_s trap on zero, like native; wasm
            // also traps i64::MIN / -1 (stated bound).
            HirBinOp::Div => (0x7f, false),
            HirBinOp::Mod => (0x81, false),
            HirBinOp::Eq => (0x51, true),
            HirBinOp::Ne => (0x52, true),
            HirBinOp::Lt => (0x53, true),
            HirBinOp::Gt => (0x55, true),
            HirBinOp::Le => (0x57, true),
            HirBinOp::Ge => (0x59, true),
            _ => unreachable!("int binop outside the int set"),
        };
        code.push(opcode);
        if is_bool {
            code.push(0xad); // i64.extend_i32_u
        }
        tag_scalar(code);
        Ok(())
    }

    /// JSON builtin dispatch. Argument conversions mirror
    /// the runtime signatures; results are finished by
    /// kind (container header, scalar tag, string tag).
    fn json_call(
        &mut self,
        code: &mut Vec<u8>,
        op: JsonOp,
        args: &[HirExpr],
    ) -> Result<(), Vec<Diagnostic>> {
        // (arg kinds, result kind): P pointer, W word,
        // F f64-from-bits; result C container, S scalar.
        let (kinds, result): (&[u8], u8) = match op {
            JsonOp::Parse => (b"P", b'C'),
            JsonOp::Stringify => (b"P", b'S'),
            JsonOp::Kind => (b"P", b'S'),
            JsonOp::Get => (b"PP", b'C'),
            JsonOp::At => (b"PW", b'C'),
            JsonOp::Len => (b"P", b'S'),
            JsonOp::Has => (b"PP", b'S'),
            JsonOp::AsInt => (b"P", b'S'),
            JsonOp::AsFloat => (b"P", b'S'),
            JsonOp::AsString => (b"P", b'S'),
            JsonOp::AsBool => (b"P", b'S'),
            JsonOp::IsNull => (b"P", b'S'),
            JsonOp::IsError => (b"P", b'S'),
            JsonOp::ErrorMessage => (b"P", b'S'),
            JsonOp::WithContext => (b"PP", b'C'),
            JsonOp::ExpectOk => (b"PP", b'C'),
            JsonOp::Obj | JsonOp::Arr | JsonOp::Null => (b"", b'C'),
            JsonOp::FromString => (b"P", b'C'),
            JsonOp::FromInt => (b"W", b'C'),
            JsonOp::FromFloat => (b"W", b'C'),
            JsonOp::FromBool => (b"W", b'C'),
            JsonOp::Set => (b"PPP", b'C'),
            JsonOp::Push => (b"PP", b'C'),
            JsonOp::Del => (b"PP", b'C'),
        };
        for (arg, kind) in args.iter().zip(kinds.iter()) {
            match kind {
                b'P' => self.eval_ptr(code, arg)?,
                b'F' => {
                    self.eval_word(code, arg)?;
                    code.push(0xbf); // f64.reinterpret_i64
                }
                _ => self.eval_word(code, arg)?,
            }
        }
        self.call_runtime(code, json_root(op));
        match result {
            b'C' => self.finish_container(code),
            b'F' => {
                code.push(0xbd); // i64.reinterpret_f64
                tag_scalar(code);
            }
            _ => {
                // Scalar word or string pointer (i32):
                // extend pointers, keep words. Pointer
                // results: stringify/as_string/error_message.
                if matches!(
                    op,
                    JsonOp::Stringify | JsonOp::Kind | JsonOp::AsString | JsonOp::ErrorMessage
                ) {
                    code.push(0xad); // i64.extend_i32_u
                }
                tag_scalar(code);
            }
        }
        Ok(())
    }

    fn sys_call(
        &mut self,
        code: &mut Vec<u8>,
        op: SysOp,
        args: &[HirExpr],
        ty: &IrType,
    ) -> Result<(), Vec<Diagnostic>> {
        match op {
            SysOp::ToFloat => {
                self.eval_word(code, &args[0])?;
                code.push(0xb9); // f64.convert_i64_s
                code.push(0xbd); // i64.reinterpret_f64
                tag_scalar(code);
            }
            SysOp::FloatToInt => {
                self.eval_word(code, &args[0])?;
                code.push(0xbf); // f64.reinterpret_i64
                                 // i64.trunc_sat_f64_s: saturating, like native.
                code.push(0xfc);
                uleb(code, 6);
                tag_scalar(code);
            }
            SysOp::MathPi => {
                i64_const(code, std::f64::consts::PI.to_bits() as i64);
                tag_scalar(code);
            }
            SysOp::MathE => {
                i64_const(code, std::f64::consts::E.to_bits() as i64);
                tag_scalar(code);
            }
            SysOp::Sqrt
            | SysOp::Floor
            | SysOp::Ceil
            | SysOp::Log
            | SysOp::Exp
            | SysOp::Round
            | SysOp::Sin
            | SysOp::Cos
            | SysOp::Tan => {
                self.eval_word(code, &args[0])?;
                code.push(0xbf); // f64.reinterpret_i64
                match op {
                    SysOp::Sqrt => code.push(0x9f),
                    SysOp::Floor => code.push(0x9c),
                    SysOp::Ceil => code.push(0x9b),
                    other => {
                        let name = match other {
                            SysOp::Log => "math_log",
                            SysOp::Exp => "math_exp",
                            SysOp::Round => "math_round",
                            SysOp::Sin => "math_sin",
                            SysOp::Cos => "math_cos",
                            _ => "math_tan",
                        };
                        let index = *self.emitter.imports.get(name).expect("math import scanned");
                        call(code, index);
                    }
                }
                code.push(0xbd); // i64.reinterpret_f64
                tag_scalar(code);
            }
            SysOp::Pow | SysOp::Atan2 => {
                for arg in args {
                    self.eval_word(code, arg)?;
                    code.push(0xbf);
                }
                let name = if matches!(op, SysOp::Pow) {
                    "math_pow"
                } else {
                    "math_atan2"
                };
                let index = *self.emitter.imports.get(name).expect("math import scanned");
                call(code, index);
                code.push(0xbd);
                tag_scalar(code);
            }
            SysOp::Abs | SysOp::Min | SysOp::Max => {
                if *ty == IrType::Float {
                    for arg in args {
                        self.eval_word(code, arg)?;
                        code.push(0xbf);
                    }
                    code.push(match op {
                        SysOp::Abs => 0x99, // f64.abs
                        SysOp::Min => 0xa4, // f64.min (NaN propagates)
                        _ => 0xa5,          // f64.max
                    });
                    code.push(0xbd);
                } else if matches!(op, SysOp::Abs) {
                    let mark = self.scratch_used;
                    let tmp = self.scratch(1);
                    self.eval_word(code, &args[0])?;
                    local_set(code, tmp);
                    i64_const(code, 0);
                    local_get(code, tmp);
                    code.push(0x7d); // i64.sub (0 - v, wraps at MIN)
                    local_get(code, tmp);
                    local_get(code, tmp);
                    i64_const(code, 0);
                    code.push(0x53); // i64.lt_s
                    code.push(0x1b); // select
                    self.free_scratch(mark);
                } else {
                    let mark = self.scratch_used;
                    let a_tmp = self.scratch(1);
                    let b_tmp = self.scratch(1);
                    self.eval_word(code, &args[0])?;
                    local_set(code, a_tmp);
                    self.eval_word(code, &args[1])?;
                    local_set(code, b_tmp);
                    local_get(code, a_tmp);
                    local_get(code, b_tmp);
                    local_get(code, a_tmp);
                    local_get(code, b_tmp);
                    code.push(if matches!(op, SysOp::Min) {
                        0x57 // i64.le_s
                    } else {
                        0x59 // i64.ge_s
                    });
                    code.push(0x1b); // select
                    self.free_scratch(mark);
                }
                tag_scalar(code);
            }
            SysOp::Eprint => {
                self.eval_ptr(code, &args[0])?;
                self.call_helper(code, "eprint_str");
                tag_scalar(code);
            }
            SysOp::Assert => {
                self.eval_word(code, &args[0])?;
                self.eval_ptr(code, &args[1])?;
                self.eval_ptr(code, &args[2])?;
                self.call_helper(code, "assert");
                tag_scalar(code);
            }
            SysOp::ExitCode => {
                self.eval_word(code, &args[0])?;
                self.call_helper(code, "exit");
                // Helper traps if the host returns; the pair
                // after it is unreachable-polymorphic.
                code.push(0x00); // unreachable
            }
            _ => {
                let (kinds, result): (&[u8], u8) = match op {
                    SysOp::Args => (b"", b'C'),
                    SysOp::Env => (b"P", b'S'),
                    SysOp::ReadFile => (b"P", b'C'),
                    SysOp::WriteFile => (b"PP", b'C'),
                    SysOp::SleepMs => (b"W", b'S'),
                    SysOp::Concat => (b"PP", b'S'),
                    SysOp::Contains => (b"PP", b'S'),
                    SysOp::StartsWith => (b"PP", b'S'),
                    SysOp::Trim => (b"P", b'S'),
                    SysOp::ToInt => (b"P", b'C'),
                    SysOp::NowMs => (b"", b'S'),
                    SysOp::ToString => (b"W", b'S'),
                    SysOp::Split => (b"PP", b'C'),
                    SysOp::Join => (b"PP", b'S'),
                    SysOp::ListDir => (b"P", b'C'),
                    SysOp::Substring => (b"PWW", b'S'),
                    SysOp::Replace => (b"PPP", b'S'),
                    SysOp::PathJoin => (b"PP", b'S'),
                    SysOp::FileExists => (b"P", b'S'),
                    SysOp::Mkdir => (b"P", b'C'),
                    SysOp::RemoveFile => (b"P", b'C'),
                    SysOp::AppendFile => (b"PP", b'C'),
                    SysOp::ReadStdin => (b"", b'C'),
                    SysOp::FormatMs => (b"W", b'S'),
                    SysOp::FloatToString => (b"W", b'S'),
                    SysOp::Exec => (b"PP", b'C'),
                    SysOp::RngSeed => (b"W", b'S'),
                    SysOp::RngNext => (b"", b'S'),
                    SysOp::RngRange => (b"W", b'S'),
                    SysOp::RngFloat => (b"", b'S'),
                    SysOp::StrEq => (b"PP", b'S'),
                    _ => unreachable!("non-runtime sys builtin above"),
                };
                for (arg, kind) in args.iter().zip(kinds.iter()) {
                    match kind {
                        b'P' => self.eval_ptr(code, arg)?,
                        b'F' => {
                            self.eval_word(code, arg)?;
                            code.push(0xbf); // f64.reinterpret_i64
                        }
                        _ => self.eval_word(code, arg)?,
                    }
                }
                self.call_runtime(code, sys_root(op));
                if result == b'C' {
                    self.finish_container(code);
                } else {
                    // Pointer results extend; word results
                    // (bool/int) are already i64.
                    if matches!(
                        op,
                        SysOp::Env
                            | SysOp::Concat
                            | SysOp::Trim
                            | SysOp::ToString
                            | SysOp::Join
                            | SysOp::Substring
                            | SysOp::Replace
                            | SysOp::PathJoin
                            | SysOp::FormatMs
                            | SysOp::FloatToString
                    ) {
                        code.push(0xad); // i64.extend_i32_u
                    }
                    tag_scalar(code);
                }
            }
        }
        Ok(())
    }

    fn stmt(&mut self, code: &mut Vec<u8>, stmt: &HirStmt) -> Result<(), Vec<Diagnostic>> {
        match stmt {
            HirStmt::Decl { name, value, .. } | HirStmt::Assign { name, value } => {
                self.expr(code, value)?;
                let base = *self
                    .locals
                    .get(name)
                    .expect("local collected before encoding");
                self.store_pair(code, base);
            }
            HirStmt::IndexAssign {
                name,
                index,
                value,
                is_map,
            } => {
                // Index evaluates before value, like native.
                let mark = self.scratch_used;
                let index_tmp = self.scratch(1);
                self.eval_word(code, index)?;
                local_set(code, index_tmp);
                let value_tmp = self.scratch(2);
                self.expr(code, value)?;
                self.store_pair(code, value_tmp);
                let base = *self
                    .locals
                    .get(name)
                    .expect("local collected before encoding");
                local_get(code, base);
                code.push(0xa7); // container pointer
                local_get(code, index_tmp);
                if *is_map {
                    code.push(0xa7); // key pointer
                }
                self.load_pair(code, value_tmp);
                self.call_runtime(
                    code,
                    if *is_map {
                        "gr_map_put"
                    } else {
                        "gr_array_assign"
                    },
                );
                self.free_scratch(mark);
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                self.eval_word(code, cond)?;
                code.push(0xa7);
                code.push(0x04); // if
                code.push(0x40); // void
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
                code.push(0x0b); // end
            }
            HirStmt::While { cond, body } => {
                code.push(0x02); // block (break target)
                code.push(0x40);
                code.push(0x03); // loop (continue target)
                code.push(0x40);
                self.frames.push(Frame::Break);
                self.frames.push(Frame::Loop);
                self.eval_word(code, cond)?;
                code.push(0xa7);
                code.push(0x45); // i32.eqz
                code.push(0x0d); // br_if
                uleb(code, 1); // out of the block
                for stmt in body {
                    self.stmt(code, stmt)?;
                }
                code.push(0x0c); // br
                uleb(code, 0); // loop head
                self.frames.pop();
                self.frames.pop();
                code.push(0x0b); // end loop
                code.push(0x0b); // end block
            }
            HirStmt::Print { value } => {
                match value.ty() {
                    IrType::Int => {
                        self.eval_word(code, value)?;
                        let index = *self.emitter.imports.get("print_int").expect("scanned");
                        call(code, index);
                    }
                    IrType::Bool => {
                        self.eval_word(code, value)?;
                        code.push(0xa7);
                        let index = *self.emitter.imports.get("print_bool").expect("scanned");
                        call(code, index);
                    }
                    IrType::Float => {
                        self.eval_word(code, value)?;
                        code.push(0xbf); // f64.reinterpret_i64
                        let index = *self.emitter.imports.get("print_float").expect("scanned");
                        call(code, index);
                    }
                    IrType::Str => {
                        self.eval_ptr(code, value)?;
                        self.call_helper(code, "emit_str");
                    }
                    IrType::Array(elem) => {
                        self.eval_ptr(code, value)?;
                        let kind = elem_kind(&elem).expect("print kind checked by scan");
                        self.call_runtime(code, print_root("array", kind));
                    }
                    IrType::Map(elem) => {
                        self.eval_ptr(code, value)?;
                        let kind = elem_kind(&elem).expect("print kind checked by scan");
                        self.call_runtime(code, print_root("map", kind));
                    }
                    IrType::Json => {
                        self.eval_ptr(code, value)?;
                        self.call_runtime(code, "gr_print_json");
                    }
                    IrType::Unknown => unreachable!("unknown print checked by scan"),
                }
            }
            HirStmt::For {
                var,
                array,
                is_map,
                body,
                ..
            } => self.for_stmt(code, var, array, *is_map, body)?,
            HirStmt::Break => {
                code.push(0x0c);
                uleb(code, self.branch_depth(Frame::Break) as u64);
            }
            HirStmt::Continue => {
                // In a for, Continue is the inner block whose
                // exit lands on the increment; in a while it
                // is the loop head. Both are the nearest
                // Continue/Loop frame.
                let depth = self
                    .frames
                    .iter()
                    .rev()
                    .position(|frame| matches!(frame, Frame::Continue | Frame::Loop))
                    .unwrap_or(0);
                code.push(0x0c);
                uleb(code, depth as u64);
            }
            HirStmt::Return { value } => {
                self.expr(code, value)?;
                if self.is_main {
                    drop(code);
                    drop(code);
                }
                code.push(0x0f); // return
            }
        }
        Ok(())
    }

    fn for_stmt(
        &mut self,
        code: &mut Vec<u8>,
        var: &str,
        array: &HirExpr,
        is_map: bool,
        body: &[HirStmt],
    ) -> Result<(), Vec<Diagnostic>> {
        // Live index walk, like native: the length is
        // re-read every iteration, so map inserts during
        // the body are visited and deleting the current key
        // skips the next. The loop variable is saved and
        // restored (a nested for may reuse the name).
        let mark = self.scratch_used;
        let container = self.scratch(1);
        let index = self.scratch(1);
        let saved = self.scratch(2);
        let var_base = *self
            .locals
            .get(var)
            .expect("loop variable collected before encoding");
        self.eval_word(code, array)?;
        local_set(code, container);
        i64_const(code, 0);
        local_set(code, index);
        self.load_pair(code, var_base);
        self.store_pair(code, saved);
        code.push(0x02); // block (break)
        code.push(0x40);
        code.push(0x03); // loop
        code.push(0x40);
        self.frames.push(Frame::Break);
        self.frames.push(Frame::Loop);
        // index >= len -> break
        local_get(code, index);
        local_get(code, container);
        code.push(0xa7);
        code.push(0x29); // i64.load len
        uleb(code, 3);
        uleb(code, 0);
        code.push(0x59); // i64.ge_s
        code.push(0x0d); // br_if
        uleb(code, 1);
        // Bind the loop variable.
        if is_map {
            local_get(code, container);
            code.push(0xa7);
            local_get(code, index);
            self.call_runtime(code, "gr_map_key_at");
            code.push(0xad); // extend key pointer
            tag_scalar(code);
        } else {
            local_get(code, container);
            code.push(0xa7);
            local_get(code, index);
            self.call_runtime(code, "gr_array_get");
            self.call_runtime(code, "gr_last_tag");
        }
        self.store_pair(code, var_base);
        code.push(0x02); // block (continue lands here)
        code.push(0x40);
        self.frames.push(Frame::Continue);
        for stmt in body {
            self.stmt(code, stmt)?;
        }
        self.frames.pop();
        code.push(0x0b); // end continue block
        local_get(code, index);
        i64_const(code, 1);
        code.push(0x7c); // i64.add
        local_set(code, index);
        code.push(0x0c); // br loop
        uleb(code, 0);
        self.frames.pop();
        self.frames.pop();
        code.push(0x0b); // end loop
        code.push(0x0b); // end block
        self.load_pair(code, saved);
        self.store_pair(code, var_base);
        self.free_scratch(mark);
        Ok(())
    }
}

// ---- Hand-encoded helpers (core surface, unchanged) -----------------------

struct DefinedFn {
    sig: Sig,
    /// Local declarations (count, type), params excluded.
    locals: Vec<(u32, u8)>,
    code: Vec<u8>,
}

fn helper_sig(name: &str) -> Sig {
    match name {
        // (ptr) -> () / (ptr) -> i64 / (i64, ptr, ptr) -> i64
        // / (i64) -> ()
        "emit_str" => Sig {
            params: vec![I32],
            results: vec![],
        },
        "eprint_str" => Sig {
            params: vec![I32],
            results: vec![I64],
        },
        "assert" => Sig {
            params: vec![I64, I32, I32],
            results: vec![I64],
        },
        _ => Sig {
            params: vec![I64],
            results: vec![],
        },
    }
}

/// Encode one helper; `imports` resolves host indices.
fn encode_helper(name: &str, imports: &HashMap<&'static str, u32>) -> DefinedFn {
    let mut code = Vec::new();
    match name {
        "emit_str" | "eprint_str" => {
            // print_string(ptr + 4, len); eprint returns len.
            local_get(&mut code, 0);
            i32_const(&mut code, 4);
            code.push(0x6a); // i32.add
            local_get(&mut code, 0);
            code.push(0x28); // i32.load len
            uleb(&mut code, 2);
            uleb(&mut code, 0);
            let import = if name == "emit_str" {
                "print_string"
            } else {
                "eprint_string"
            };
            call(
                &mut code,
                *imports.get(import).expect("helper import scanned"),
            );
            // eprint_string itself returns the byte length,
            // which is eprint_str's result; emit_str's
            // print_string returns nothing.
        }
        "assert" => {
            local_get(&mut code, 0);
            code.push(0xa7); // cond
            code.push(0x04); // if
            code.push(0x40);
            code.push(0x05); // else
                             // assert_fail(msg+4, msg_len, loc+4, loc_len)
            local_get(&mut code, 1);
            i32_const(&mut code, 4);
            code.push(0x6a);
            local_get(&mut code, 1);
            code.push(0x28);
            uleb(&mut code, 2);
            uleb(&mut code, 0);
            local_get(&mut code, 2);
            i32_const(&mut code, 4);
            code.push(0x6a);
            local_get(&mut code, 2);
            code.push(0x28);
            uleb(&mut code, 2);
            uleb(&mut code, 0);
            call(
                &mut code,
                *imports.get("assert_fail").expect("helper import scanned"),
            );
            code.push(0x00); // unreachable: host must not return
            code.push(0x0b); // end if
            i64_const(&mut code, 1); // true
        }
        _ => {
            // exit: clamp to 0..=255, call host, trap if it
            // returns (the contract says it must not).
            local_get(&mut code, 0);
            i64_const(&mut code, 0);
            code.push(0x53); // i64.lt_s
            code.push(0x04); // if
            code.push(0x40);
            i64_const(&mut code, 0);
            local_set(&mut code, 0);
            code.push(0x0b);
            local_get(&mut code, 0);
            i64_const(&mut code, 255);
            code.push(0x55); // i64.gt_s
            code.push(0x04);
            code.push(0x40);
            i64_const(&mut code, 255);
            local_set(&mut code, 0);
            code.push(0x0b);
            local_get(&mut code, 0);
            call(
                &mut code,
                *imports.get("exit_code").expect("helper import scanned"),
            );
            code.push(0x00); // unreachable
        }
    }
    code.push(0x0b); // end function
    DefinedFn {
        sig: helper_sig(name),
        locals: Vec::new(),
        code,
    }
}

// ---- User functions --------------------------------------------------------

fn collect_locals(body: &HirBody, names: &mut Vec<String>) {
    fn from_stmt(stmt: &HirStmt, names: &mut Vec<String>) {
        match stmt {
            HirStmt::Decl { name, .. } => {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
            HirStmt::For { var, body, .. } => {
                if !names.contains(var) {
                    names.push(var.clone());
                }
                for stmt in body {
                    from_stmt(stmt, names);
                }
            }
            HirStmt::If {
                then_body,
                else_body,
                ..
            } => {
                for stmt in then_body.iter().chain(else_body) {
                    from_stmt(stmt, names);
                }
            }
            HirStmt::While { body, .. } => {
                for stmt in body {
                    from_stmt(stmt, names);
                }
            }
            _ => {}
        }
    }
    match body {
        HirBody::Block(stmts) => {
            for stmt in stmts {
                from_stmt(stmt, names);
            }
        }
        HirBody::Expr(_) => {}
    }
}

fn encode_user_fn(
    emitter: &Emitter,
    func: &HirFunction,
    is_main: bool,
) -> Result<DefinedFn, Vec<Diagnostic>> {
    let mut locals: HashMap<String, u32> = HashMap::new();
    for (i, param) in func.params.iter().enumerate() {
        locals.insert(param.clone(), 2 * i as u32);
    }
    let mut names = Vec::new();
    collect_locals(&func.body, &mut names);
    let mut next = 2 * func.params.len() as u32;
    for name in names {
        if let std::collections::hash_map::Entry::Vacant(entry) = locals.entry(name) {
            entry.insert(next);
            next += 2;
        }
    }
    let mut ctx = FnCtx {
        emitter,
        locals,
        scratch_base: next,
        scratch_used: 0,
        scratch_max: 0,
        frames: Vec::new(),
        is_main,
    };
    let mut code = Vec::new();
    match &func.body {
        HirBody::Block(stmts) => {
            for stmt in stmts {
                ctx.stmt(&mut code, stmt)?;
            }
            if is_main {
                // Falling off main returns nothing.
            } else {
                // Falling off a value function is unreachable
                // for checked HIR (definite return is the
                // typechecker's job); trap rather than emit
                // an invalid stack.
                code.push(0x00);
            }
        }
        HirBody::Expr(expr) => {
            ctx.expr(&mut code, expr)?;
            if is_main {
                drop(&mut code);
                drop(&mut code);
            }
        }
    }
    code.push(0x0b); // end function
    let total_locals = next + ctx.scratch_max;
    if total_locals as usize > MAX_LOCALS {
        return Err(emitter.err(&format!(
            "function '{}' with {total_locals} wasm locals (host limit {MAX_LOCALS})",
            func.name
        )));
    }
    let declared = total_locals - 2 * func.params.len() as u32;
    Ok(DefinedFn {
        sig: Sig {
            params: vec![I64; 2 * func.params.len()],
            results: if is_main { vec![] } else { vec![I64, I64] },
        },
        locals: if declared == 0 {
            Vec::new()
        } else {
            vec![(declared, I64)]
        },
        code,
    })
}

// ---- Module assembly --------------------------------------------------------

/// Host imports in fixed order; a program imports the
/// subset it uses (directly or through included runtime
/// functions), in this order, deterministically.
const IMPORT_ORDER: &[(&str, &[u8], &[u8])] = &[
    ("print_int", &[I64], &[]),
    ("print_bool", &[I32], &[]),
    ("print_float", &[F64], &[]),
    ("print_string", &[I32, I32], &[]),
    ("eprint_string", &[I32, I32], &[I64]),
    ("assert_fail", &[I32, I32, I32, I32], &[]),
    ("exit_code", &[I64], &[]),
    ("fmod", &[F64, F64], &[F64]),
    ("math_pow", &[F64, F64], &[F64]),
    ("math_log", &[F64], &[F64]),
    ("math_exp", &[F64], &[F64]),
    ("math_round", &[F64], &[F64]),
    ("math_sin", &[F64], &[F64]),
    ("math_cos", &[F64], &[F64]),
    ("math_tan", &[F64], &[F64]),
    ("math_atan2", &[F64, F64], &[F64]),
    ("fatal", &[I32, I32], &[]),
    ("format_float", &[F64], &[I32]),
    ("parse_float", &[I32, I32], &[F64]),
    ("host_call", &[I32, I32, I32, I32], &[I32]),
];

const HELPER_ORDER: &[&str] = &["emit_str", "eprint_str", "assert", "exit"];

/// WASM FFI ABI version (v1.3, section 108). Bump only
/// on a breaking change to the exported-function
/// contract; hosts check `grass_abi_version()` first and
/// read `grass_abi_manifest_ptr/len` (JSON) for the
/// exported signatures, so new exports/types can be
/// added without breaking older hosts.
const ABI_VERSION: i32 = 1;

fn ffi_type_name(ty: &IrType) -> Option<&'static str> {
    match ty {
        IrType::Int => Some("int"),
        IrType::Float => Some("float"),
        IrType::Bool => Some("bool"),
        IrType::Str => Some("string"),
        IrType::Json => Some("json"),
        _ => None,
    }
}

fn ffi_wasm_types(ty: &IrType) -> Vec<u8> {
    match ty {
        IrType::Int => vec![I64],
        IrType::Float => vec![F64],
        IrType::Bool => vec![I32],
        // string/json cross as (ptr, len) byte buffers.
        _ => vec![I32, I32],
    }
}

fn ffi_sig(func: &HirFunction) -> Sig {
    Sig {
        params: func.param_tys.iter().flat_map(ffi_wasm_types).collect(),
        results: ffi_wasm_types(&func.ret_ty),
    }
}

pub fn emit(display: &str, module: &HirModule) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let mut emitter = Emitter {
        display,
        needs: Needs::default(),
        string_addr: HashMap::new(),
        heap_start: 0,
        imports: HashMap::new(),
        helpers: HashMap::new(),
        runtime: HashMap::new(),
        functions: HashMap::new(),
        pair_type: None,
    };
    // User function names first (call scan checks them);
    // indices are assigned after imports/runtime/helpers.
    for func in &module.functions {
        emitter.functions.insert(func.name.clone(), 0);
    }
    if !emitter.functions.contains_key("main") {
        return Err(emitter.err("a program with no main function"));
    }
    for func in &module.functions {
        if func.params.len() > MAX_PARAMS {
            return Err(emitter.err(&format!(
                "a function with {} parameters (values ride in pairs and wasm hosts cap parameters at 1000, so the limit is {MAX_PARAMS})",
                func.params.len()
            )));
        }
        match &func.body {
            HirBody::Block(stmts) => {
                for stmt in stmts.iter() {
                    emitter.scan_stmt(stmt)?;
                }
            }
            HirBody::Expr(expr) => emitter.scan_expr(expr)?,
        }
    }
    // WASM FFI exports (v1.3): entry-file `pub fn`s are
    // exported under their bare names. Types must be
    // pinned and crossable (int/float/bool/string/json);
    // arrays/maps/unknown are a named compile error, use
    // json for structured data. Reserved names would
    // collide with the module contract exports.
    let ffi_exports: Vec<&HirFunction> = module.functions.iter().filter(|f| f.is_pub).collect();
    for func in &ffi_exports {
        if func.name == "memory" || func.name.starts_with("grass_") {
            return Err(emitter.err_plain(&format!(
                "exported function '{}' collides with a reserved wasm export name (rename it; 'memory' and 'grass_*' belong to the module contract)",
                func.name
            )));
        }
        for ty in func.param_tys.iter().chain([&func.ret_ty]) {
            if ffi_type_name(ty).is_none() {
                return Err(emitter.err_plain(&format!(
                    "exported function '{}' has a type the wasm FFI cannot cross yet (only int, float, bool, string and json cross; pass structured data as json, and pin polymorphic types by using the function in main)",
                    func.name
                )));
            }
        }
        emitter.root("gr_ffi_clear_error");
        emitter.root("gr_last_error_ptr");
        emitter.root("gr_last_error_len");
        if func.param_tys.contains(&IrType::Str) {
            emitter.root("gr_ffi_string");
        }
        if func.param_tys.contains(&IrType::Json) {
            emitter.root("gr_ffi_json");
        }
        if func.ret_ty == IrType::Json {
            emitter.root("gr_ffi_json_text");
        }
    }
    let runtime_needed = emitter.needs.runtime();
    if runtime_needed {
        emitter.root("gr_init");
        for name in [
            "gr_alloc",
            "gr_free",
            "gr_arena_mark",
            "gr_arena_reset",
            "gr_memory_heap_bytes",
            "gr_memory_live_bytes",
            "gr_memory_free_bytes",
            "gr_memory_high_water_bytes",
            "gr_memory_allocations",
            "gr_memory_frees",
            "gr_memory_resets",
        ] {
            emitter.root(name);
        }
    }

    // Runtime: parse + tree-shake from the roots.
    let runtime = if runtime_needed {
        Some(parse_runtime(RUNTIME_WASM).map_err(|e| {
            emitter.err_plain(&format!(
                "internal error: embedded wasm runtime is malformed ({e}); regenerate it with scripts/build-wasm-runtime.sh"
            ))
        })?)
    } else {
        None
    };
    // Included defined runtime functions (defined-index
    // set, emitted in original order) and the host imports
    // they reference.
    let mut included: BTreeSet<usize> = BTreeSet::new();
    let mut runtime_imports: BTreeSet<String> = BTreeSet::new();
    if let Some(runtime) = &runtime {
        let import_count = runtime.import_names.len() as u32;
        let mut stack: Vec<usize> = Vec::new();
        for root in &emitter.needs.runtime_roots {
            let (kind, index) = runtime.exports.get(*root).ok_or_else(|| {
                emitter.err_plain(&format!(
                    "internal error: embedded wasm runtime has no {root} export; regenerate it with scripts/build-wasm-runtime.sh"
                ))
            })?;
            if *kind != 0 || *index < import_count {
                return Err(emitter.err_plain(&format!(
                    "internal error: runtime root {root} is not a defined function"
                )));
            }
            stack.push((index - import_count) as usize);
        }
        while let Some(defined) = stack.pop() {
            if !included.insert(defined) {
                continue;
            }
            let instrs = decode_instrs(&runtime.code[defined].code).map_err(|e| {
                emitter.err_plain(&format!(
                    "internal error: embedded wasm runtime is malformed ({e})"
                ))
            })?;
            for instr in instrs {
                match instr {
                    Instr::Call(target) | Instr::RefFunc(target) => {
                        if target < import_count {
                            runtime_imports.insert(runtime.import_names[target as usize].clone());
                        } else {
                            let callee = (target - import_count) as usize;
                            if callee >= runtime.code.len() {
                                return Err(emitter.err_plain(
                                    "internal error: runtime call target out of range",
                                ));
                            }
                            stack.push(callee);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Imports: fixed order, only what is used.
    let direct = |name: &str, needs: &Needs| match name {
        "print_int" => needs.print_int,
        "print_bool" => needs.print_bool,
        "print_float" => needs.print_float,
        "print_string" => needs.print_string,
        "eprint_string" => needs.eprint,
        "assert_fail" => needs.assert,
        "exit_code" => needs.exit,
        "fmod" => needs.fmod,
        name if name.starts_with("math_") => needs.math.contains(name),
        _ => false,
    };
    let mut import_list: Vec<(&'static str, Sig)> = Vec::new();
    for (name, params, results) in IMPORT_ORDER {
        if direct(name, &emitter.needs) || runtime_imports.contains(*name) {
            emitter.imports.insert(name, import_list.len() as u32);
            import_list.push((
                name,
                Sig {
                    params: params.to_vec(),
                    results: results.to_vec(),
                },
            ));
        }
    }
    // A runtime import the contract does not know is a
    // regeneration mistake, named rather than dropped.
    for name in &runtime_imports {
        if !IMPORT_ORDER.iter().any(|(known, _, _)| known == name) {
            return Err(emitter.err_plain(&format!(
                "internal error: embedded wasm runtime imports unknown env.{name}"
            )));
        }
    }

    // Defined function index space: runtime (original
    // order), helpers, user functions, main wrapper.
    let mut next_index = import_list.len() as u32;
    let mut runtime_index: HashMap<usize, u32> = HashMap::new();
    if let Some(runtime) = &runtime {
        let import_count = runtime.import_names.len() as u32;
        for &defined in &included {
            runtime_index.insert(defined, next_index);
            next_index += 1;
        }
        for (name, (kind, index)) in &runtime.exports {
            if *kind == 0 && *index >= import_count {
                let defined = (index - import_count) as usize;
                if let Some(&mapped) = runtime_index.get(&defined) {
                    emitter.runtime.insert(name.clone(), mapped);
                }
            }
        }
    }
    let helper_needed = |name: &str, needs: &Needs| match name {
        "emit_str" => needs.print_string,
        "eprint_str" => needs.eprint,
        "assert" => needs.assert,
        _ => needs.exit,
    };
    let mut helper_list: Vec<&'static str> = Vec::new();
    for name in HELPER_ORDER {
        if helper_needed(name, &emitter.needs) {
            emitter.helpers.insert(name, next_index);
            helper_list.push(name);
            next_index += 1;
        }
    }
    for func in &module.functions {
        emitter.functions.insert(func.name.clone(), next_index);
        next_index += 1;
    }
    let user_main_index = emitter.functions["main"];
    let wrapper_index = if runtime_needed {
        let index = next_index;
        next_index += 1;
        Some(index)
    } else {
        None
    };
    let mut ffi_indices: Vec<u32> = Vec::new();
    for _ in &ffi_exports {
        ffi_indices.push(next_index);
        next_index += 1;
    }
    let abi_version_index = next_index;
    let manifest_ptr_index = next_index + 1;
    let manifest_len_index = next_index + 2;
    let ffi_init_index = if ffi_exports.is_empty() {
        None
    } else {
        let index = next_index + 3;
        next_index += 1;
        Some(index)
    };
    next_index += 3;
    let _ = next_index;

    // String layout: core programs keep literals at 1024;
    // runtime programs place them after runtime data/BSS
    // (the first 1 MiB is the shadow stack). The heap
    // starts after the literals, 8-aligned.
    let literal_base = match &runtime {
        Some(runtime) => (runtime.data_end + 7) & !7,
        None => DATA_BASE,
    };
    let mut offset = literal_base;
    let mut literal_bytes: Vec<u8> = Vec::new();
    for value in &emitter.needs.strings {
        emitter.string_addr.insert(value.clone(), offset);
        let len = value.len();
        if len > i32::MAX as usize {
            return Err(emitter.err("a string literal over 2 GiB"));
        }
        literal_bytes.extend_from_slice(&(len as i32).to_le_bytes());
        literal_bytes.extend_from_slice(value.as_bytes());
        offset += 4 + len as u32;
    }
    // ABI manifest (v1.3): JSON describing the exported
    // functions, in a data segment after the literals.
    let manifest = {
        let mut text = format!("{{\"abi\":{ABI_VERSION},\"exports\":[");
        for (i, func) in ffi_exports.iter().enumerate() {
            if i > 0 {
                text.push(',');
            }
            let params: Vec<String> = func
                .param_tys
                .iter()
                .map(|t| format!("\"{}\"", ffi_type_name(t).expect("validated")))
                .collect();
            text.push_str(&format!(
                "{{\"name\":\"{}\",\"params\":[{}],\"returns\":\"{}\"}}",
                func.name,
                params.join(","),
                ffi_type_name(&func.ret_ty).expect("validated")
            ));
        }
        text.push_str("]}");
        text
    };
    let manifest_addr = offset;
    literal_bytes.extend_from_slice(manifest.as_bytes());
    offset += manifest.len() as u32;
    emitter.heap_start = (offset + 7) & !7;

    // Defined functions in index order.
    let mut defined: Vec<DefinedFn> = Vec::new();
    if let Some(runtime) = &runtime {
        // Type remap for block types: every runtime type is
        // carried into the merged type section below, so a
        // block type index remaps through this map (filled
        // after type assignment; rewrite happens after).
        for &defined_index in &included {
            defined.push(DefinedFn {
                sig: runtime.types[runtime.func_types[defined_index] as usize].clone(),
                locals: runtime.code[defined_index].locals.clone(),
                code: Vec::new(), // rewritten below
            });
        }
    }
    for name in &helper_list {
        defined.push(encode_helper(name, &emitter.imports));
    }
    // Pair block type must exist before user encoding; its
    // index depends on the full type list, so user
    // functions are encoded after type assignment below.

    // Type section: deduplicated, first-use order —
    // imports, runtime types, helpers, user, wrapper, pair.
    let mut types: Vec<Sig> = Vec::new();
    let mut type_index: HashMap<Sig, u32> = HashMap::new();
    let mut intern = |types: &mut Vec<Sig>, sig: Sig| -> u32 {
        if let Some(&index) = type_index.get(&sig) {
            return index;
        }
        let index = types.len() as u32;
        type_index.insert(sig.clone(), index);
        types.push(sig);
        index
    };
    let import_type_indices: Vec<u32> = import_list
        .iter()
        .map(|(_, sig)| intern(&mut types, sig.clone()))
        .collect();
    let mut runtime_type_remap: Vec<u32> = Vec::new();
    if let Some(runtime) = &runtime {
        for sig in &runtime.types {
            runtime_type_remap.push(intern(&mut types, sig.clone()));
        }
    }
    let defined_sigs: Vec<Sig> = defined.iter().map(|f| f.sig.clone()).collect();
    let mut defined_type_indices: Vec<u32> = defined_sigs
        .iter()
        .map(|sig| intern(&mut types, sig.clone()))
        .collect();
    // User signatures (params are pairs; main returns ()).
    let user_sig = |func: &HirFunction, is_main: bool| Sig {
        params: vec![I64; 2 * func.params.len()],
        results: if is_main { vec![] } else { vec![I64, I64] },
    };
    for func in &module.functions {
        defined_type_indices.push(intern(&mut types, user_sig(func, func.name == "main")));
    }
    let wrapper_sig = Sig {
        params: vec![],
        results: vec![],
    };
    if wrapper_index.is_some() {
        defined_type_indices.push(intern(&mut types, wrapper_sig.clone()));
    }
    for func in &ffi_exports {
        defined_type_indices.push(intern(&mut types, ffi_sig(func)));
    }
    let abi_sig = Sig {
        params: vec![],
        results: vec![I32],
    };
    for _ in 0..3 {
        defined_type_indices.push(intern(&mut types, abi_sig.clone()));
    }
    if ffi_init_index.is_some() {
        defined_type_indices.push(intern(&mut types, wrapper_sig.clone()));
    }
    if emitter.needs.pair_block {
        emitter.pair_type = Some(intern(
            &mut types,
            Sig {
                params: vec![],
                results: vec![I64, I64],
            },
        ));
    }

    // Rewrite runtime bodies now that indices are known.
    if let Some(runtime) = &runtime {
        let import_count = runtime.import_names.len() as u32;
        for (slot, &defined_index) in included.iter().enumerate() {
            let instrs = decode_instrs(&runtime.code[defined_index].code).map_err(|e| {
                emitter.err_plain(&format!(
                    "internal error: embedded wasm runtime is malformed ({e})"
                ))
            })?;
            let mut code = Vec::new();
            for instr in instrs {
                match instr {
                    Instr::Raw(raw) => code.extend_from_slice(&raw),
                    Instr::Block { opcode, block_type } => {
                        code.push(opcode);
                        if block_type >= 0 {
                            let remapped =
                                runtime_type_remap.get(block_type as usize).ok_or_else(|| {
                                    emitter.err_plain(
                                        "internal error: runtime block type out of range",
                                    )
                                })?;
                            sleb(&mut code, i64::from(*remapped));
                        } else {
                            sleb(&mut code, block_type);
                        }
                    }
                    Instr::Call(target) => {
                        let mapped = if target < import_count {
                            *emitter
                                .imports
                                .get(runtime.import_names[target as usize].as_str())
                                .expect("runtime import included")
                        } else {
                            *runtime_index
                                .get(&((target - import_count) as usize))
                                .expect("runtime callee included by shake")
                        };
                        call(&mut code, mapped);
                    }
                    Instr::Global { opcode, index } => {
                        // Runtime globals keep their order and
                        // indices in the merged module.
                        code.push(opcode);
                        uleb(&mut code, index as u64);
                    }
                    Instr::RefFunc(target) => {
                        let mapped = if target < import_count {
                            *emitter
                                .imports
                                .get(runtime.import_names[target as usize].as_str())
                                .expect("runtime import included")
                        } else {
                            *runtime_index
                                .get(&((target - import_count) as usize))
                                .expect("runtime callee included by shake")
                        };
                        code.push(0xd2);
                        uleb(&mut code, mapped as u64);
                    }
                }
            }
            defined[slot].code = code;
        }
    }

    // User functions + wrapper.
    for func in &module.functions {
        defined.push(encode_user_fn(&emitter, func, func.name == "main")?);
    }
    if wrapper_index.is_some() {
        // Exported main: initialise the heap, run user main.
        let mut code = Vec::new();
        i32_const(&mut code, emitter.heap_start as i32);
        call(
            &mut code,
            *emitter.runtime.get("gr_init").expect("gr_init root"),
        );
        call(&mut code, user_main_index);
        code.push(0x0b);
        defined.push(DefinedFn {
            sig: wrapper_sig.clone(),
            locals: Vec::new(),
            code,
        });
    }

    // FFI wrappers (v1.3): initialise the heap (so an
    // exported call may precede main), clear the last
    // error, convert each argument to a (word, tag) pair,
    // call the Grass function, convert the result back.
    // Invalid string/json bytes trap after the runtime
    // records the reason (grass_last_error_ptr/len).
    for func in &ffi_exports {
        let sig = ffi_sig(func);
        let param_count = sig.params.len() as u32;
        let word_local = param_count;
        let tag_local = param_count + 1;
        let ptr_local = param_count + 2;
        let mut code = Vec::new();
        i32_const(&mut code, emitter.heap_start as i32);
        call(
            &mut code,
            *emitter.runtime.get("gr_init").expect("ffi runtime"),
        );
        call(
            &mut code,
            *emitter.runtime.get("gr_ffi_clear_error").expect("ffi root"),
        );
        let mut arg = 0u32;
        for ty in &func.param_tys {
            match ty {
                IrType::Int => {
                    local_get(&mut code, arg);
                    arg += 1;
                }
                IrType::Float => {
                    local_get(&mut code, arg);
                    arg += 1;
                    code.push(0xbd); // i64.reinterpret_f64
                }
                IrType::Bool => {
                    local_get(&mut code, arg);
                    arg += 1;
                    // Normalise any nonzero i32 to the
                    // canonical Grass bool 1 (audit LOW):
                    // the host may pass 2 or -1, Grass code
                    // and print_bool only ever see 0/1.
                    code.push(0x45); // i32.eqz
                    code.push(0x45); // i32.eqz
                    code.push(0xad); // i64.extend_i32_u
                }
                IrType::Str | IrType::Json => {
                    local_get(&mut code, arg);
                    local_get(&mut code, arg + 1);
                    arg += 2;
                    let root = if *ty == IrType::Str {
                        "gr_ffi_string"
                    } else {
                        "gr_ffi_json"
                    };
                    call(&mut code, *emitter.runtime.get(root).expect("ffi root"));
                    code.push(0x22); // local.tee
                    uleb(&mut code, u64::from(ptr_local));
                    code.push(0x45); // i32.eqz
                    code.push(0x04); // if
                    code.push(0x40); // void
                    code.push(0x00); // unreachable
                    code.push(0x0b); // end
                    local_get(&mut code, ptr_local);
                    code.push(0xad); // i64.extend_i32_u
                    if *ty == IrType::Json {
                        local_get(&mut code, ptr_local);
                        code.push(0x29); // i64.load
                        uleb(&mut code, 0); // align
                        uleb(&mut code, 8); // shape offset
                        continue;
                    }
                }
                _ => unreachable!("ffi types validated"),
            }
            i64_const(&mut code, -1); // scalar/string tag
        }
        call(&mut code, emitter.functions[&func.name]);
        code.push(0x21); // local.set tag
        uleb(&mut code, u64::from(tag_local));
        code.push(0x21); // local.set word
        uleb(&mut code, u64::from(word_local));
        match func.ret_ty {
            IrType::Int => local_get(&mut code, word_local),
            IrType::Float => {
                local_get(&mut code, word_local);
                code.push(0xbf); // f64.reinterpret_i64
            }
            IrType::Bool => {
                local_get(&mut code, word_local);
                code.push(0xa7); // i32.wrap_i64
                code.push(0x45); // i32.eqz
                code.push(0x45); // i32.eqz (canonical 0/1 out)
            }
            IrType::Str | IrType::Json => {
                local_get(&mut code, word_local);
                code.push(0xa7); // i32.wrap_i64
                if func.ret_ty == IrType::Json {
                    call(
                        &mut code,
                        *emitter.runtime.get("gr_ffi_json_text").expect("ffi root"),
                    );
                }
                code.push(0x22); // local.tee ptr
                uleb(&mut code, u64::from(ptr_local));
                i32_const(&mut code, 4);
                code.push(0x6a); // i32.add
                local_get(&mut code, ptr_local);
                code.push(0x28); // i32.load (byte length)
                uleb(&mut code, 0);
                uleb(&mut code, 0);
            }
            _ => unreachable!("ffi types validated"),
        }
        let _ = tag_local;
        code.push(0x0b);
        defined.push(DefinedFn {
            sig,
            locals: vec![(2, I64), (1, I32)],
            code,
        });
    }
    // ABI version + manifest accessors (always exported).
    for value in [ABI_VERSION, manifest_addr as i32, manifest.len() as i32] {
        let mut code = Vec::new();
        i32_const(&mut code, value);
        code.push(0x0b);
        defined.push(DefinedFn {
            sig: abi_sig.clone(),
            locals: Vec::new(),
            code,
        });
    }

    if ffi_init_index.is_some() {
        // grass_init: heap initialisation for hosts that
        // allocate argument buffers before the first call.
        let mut code = Vec::new();
        i32_const(&mut code, emitter.heap_start as i32);
        call(
            &mut code,
            *emitter.runtime.get("gr_init").expect("ffi runtime"),
        );
        code.push(0x0b);
        defined.push(DefinedFn {
            sig: wrapper_sig.clone(),
            locals: Vec::new(),
            code,
        });
    }

    // Assemble sections.
    let mut out = Vec::new();
    out.extend_from_slice(b"\0asm\x01\0\0\0");
    // Type section.
    {
        let mut body = Vec::new();
        uleb(&mut body, types.len() as u64);
        for sig in &types {
            body.push(0x60);
            uleb(&mut body, sig.params.len() as u64);
            body.extend_from_slice(&sig.params);
            uleb(&mut body, sig.results.len() as u64);
            body.extend_from_slice(&sig.results);
        }
        section(&mut out, 1, &body);
    }
    // Import section (only when something is imported).
    if !import_list.is_empty() {
        let mut body = Vec::new();
        uleb(&mut body, import_list.len() as u64);
        for ((name, _), type_index) in import_list.iter().zip(&import_type_indices) {
            wasm_name(&mut body, "env");
            wasm_name(&mut body, name);
            body.push(0x00); // function
            uleb(&mut body, *type_index as u64);
        }
        section(&mut out, 2, &body);
    }
    // Function section.
    {
        let mut body = Vec::new();
        uleb(&mut body, defined.len() as u64);
        for type_index in &defined_type_indices {
            uleb(&mut body, *type_index as u64);
        }
        section(&mut out, 3, &body);
    }
    // Memory section: enough pages for data + heap start.
    {
        let pages = u64::from(emitter.heap_start).div_ceil(65536);
        let pages = pages.max(1);
        let mut body = Vec::new();
        uleb(&mut body, 1);
        body.push(0x00); // no maximum
        uleb(&mut body, pages);
        section(&mut out, 5, &body);
    }
    // Global section: runtime globals in order, or the
    // core heap pointer.
    {
        let mut body = Vec::new();
        match &runtime {
            Some(runtime) => {
                uleb(&mut body, runtime.globals.len() as u64);
                for (ty, mutable, init) in &runtime.globals {
                    body.push(*ty);
                    body.push(u8::from(*mutable));
                    body.extend_from_slice(init);
                }
            }
            None => {
                uleb(&mut body, 1);
                body.push(I32);
                body.push(0x01); // mutable
                body.push(0x41);
                sleb(&mut body, i64::from(emitter.heap_start));
                body.push(0x0b);
            }
        }
        section(&mut out, 6, &body);
    }
    // Export section: memory, main, and the memory
    // controls when the runtime is merged (v1.1).
    {
        const MEMORY_EXPORTS: &[(&str, &str)] = &[
            ("grass_alloc", "gr_alloc"),
            ("grass_free", "gr_free"),
            ("grass_arena_mark", "gr_arena_mark"),
            ("grass_arena_reset", "gr_arena_reset"),
            ("grass_memory_heap_bytes", "gr_memory_heap_bytes"),
            ("grass_memory_live_bytes", "gr_memory_live_bytes"),
            ("grass_memory_free_bytes", "gr_memory_free_bytes"),
            (
                "grass_memory_high_water_bytes",
                "gr_memory_high_water_bytes",
            ),
            ("grass_memory_allocations", "gr_memory_allocations"),
            ("grass_memory_frees", "gr_memory_frees"),
            ("grass_memory_resets", "gr_memory_resets"),
        ];
        let mut body = Vec::new();
        uleb(
            &mut body,
            2 + 3
                + ffi_exports.len() as u64
                + if runtime_needed {
                    MEMORY_EXPORTS.len() as u64 + if ffi_exports.is_empty() { 0 } else { 3 }
                } else {
                    0
                },
        );
        wasm_name(&mut body, "memory");
        body.push(0x02);
        uleb(&mut body, 0);
        wasm_name(&mut body, "main");
        body.push(0x00);
        uleb(&mut body, wrapper_index.unwrap_or(user_main_index) as u64);
        for (name, index) in [
            ("grass_abi_version", abi_version_index),
            ("grass_abi_manifest_ptr", manifest_ptr_index),
            ("grass_abi_manifest_len", manifest_len_index),
        ] {
            wasm_name(&mut body, name);
            body.push(0x00);
            uleb(&mut body, u64::from(index));
        }
        for (func, index) in ffi_exports.iter().zip(&ffi_indices) {
            wasm_name(&mut body, &func.name);
            body.push(0x00);
            uleb(&mut body, u64::from(*index));
        }
        if runtime_needed {
            if !ffi_exports.is_empty() {
                wasm_name(&mut body, "grass_init");
                body.push(0x00);
                uleb(&mut body, u64::from(ffi_init_index.expect("ffi init")));
                for (export, root) in [
                    ("grass_last_error_ptr", "gr_last_error_ptr"),
                    ("grass_last_error_len", "gr_last_error_len"),
                ] {
                    wasm_name(&mut body, export);
                    body.push(0x00);
                    uleb(
                        &mut body,
                        *emitter.runtime.get(root).expect("ffi root") as u64,
                    );
                }
            }
            for (export, root) in MEMORY_EXPORTS {
                wasm_name(&mut body, export);
                body.push(0x00);
                uleb(
                    &mut body,
                    *emitter.runtime.get(*root).expect("memory root") as u64,
                );
            }
        }
        section(&mut out, 7, &body);
    }
    // Code section.
    {
        let mut body = Vec::new();
        uleb(&mut body, defined.len() as u64);
        for func in &defined {
            let mut fn_body = Vec::new();
            uleb(&mut fn_body, func.locals.len() as u64);
            for (count, ty) in &func.locals {
                uleb(&mut fn_body, *count as u64);
                fn_body.push(*ty);
            }
            fn_body.extend_from_slice(&func.code);
            uleb(&mut body, fn_body.len() as u64);
            body.extend_from_slice(&fn_body);
        }
        section(&mut out, 10, &body);
    }
    // Data section: runtime segments + user literals.
    {
        let mut segments: Vec<(u32, &[u8])> = Vec::new();
        if let Some(runtime) = &runtime {
            for (offset, bytes) in &runtime.data {
                segments.push((*offset, bytes));
            }
        }
        if !literal_bytes.is_empty() {
            segments.push((literal_base, &literal_bytes));
        }
        if !segments.is_empty() {
            let mut body = Vec::new();
            uleb(&mut body, segments.len() as u64);
            for (offset, bytes) in segments {
                uleb(&mut body, 0); // active, memory 0
                body.push(0x41);
                sleb(&mut body, i64::from(offset));
                body.push(0x0b);
                uleb(&mut body, bytes.len() as u64);
                body.extend_from_slice(bytes);
            }
            section(&mut out, 11, &body);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    fn compile_wasm(source: &str) -> Result<Vec<u8>, Vec<Diagnostic>> {
        let tokens = crate::lexer::lex("wasm-test.grass", source).map_err(|d| vec![d])?;
        let program = crate::ast::parse("wasm-test.grass", &tokens).map_err(|d| vec![d])?;
        check_program(&program)?;
        let hir = crate::types::typecheck("wasm-test.grass", &program)?;
        emit("wasm-test.grass", &hir)
    }

    #[test]
    fn wasm_gate_accepts_full_surface() {
        // v3.29: the AST gate rejects nothing but the
        // parameter-pair host limit; a qualified call with
        // a container argument is fine on a raw AST (the
        // loader resolves it before HIR in real builds).
        let tokens =
            crate::lexer::lex("t.grass", "fn main() { print(lib.double([1, 2])) }").unwrap();
        let program = crate::ast::parse("t.grass", &tokens).unwrap();
        check_program(&program).expect("qualified call with array argument");
        // Every construct that v3.28 rejected now compiles.
        for source in [
            "fn main() { a := [1, 2] print(a[0]) }",
            "fn main() { m := {\"a\": 1} print(m[\"a\"]) }",
            "fn main() { print(json_as_int(json_parse(\"1\"))) }",
            "fn main() { print(http_get(\"https://example.com/\")) }",
            "fn main() { for i in [1] { print(i) } }",
            "fn main() { print(env(\"HOME\")) }",
            "fn main() { print(substring(\"grass\", 0, 2)) }",
            "fn unused() => [1]\nfn main() { print(1) }",
        ] {
            compile_wasm(source).unwrap_or_else(|e| panic!("{source}: {e:?}"));
        }
        // Over 500 parameters: named diagnostic at the fn.
        let params: Vec<String> = (0..501).map(|i| format!("p{i}")).collect();
        let source = format!(
            "fn wide({}) => 1\nfn main() {{ print(1) }}",
            params.join(", ")
        );
        let err = compile_wasm(&source).expect_err("501 params must reject");
        assert!(err[0].message.contains("501 parameters"), "{err:?}");
        assert_eq!(err[0].line, 1, "{err:?}");
        // Print of an unpinned value stays a typechecker
        // error, exactly as native.
        let err = compile_wasm(
            "fn show(x) {\n    print(x)\n    return 1\n}\nfn main() { print(show(1)) }",
        )
        .expect_err("unpinned print rejects");
        assert!(err.iter().any(|d| d.message.contains("print")), "{err:?}");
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

    /// Run a module under Node with the shipped host.
    /// Returns None when node is not installed (the phone):
    /// callers then fall back to structural checks, stated
    /// in BUILD-REPORT — never a silent skip of the test.
    fn run_in_node(
        dir: &std::path::Path,
        name: &str,
        bytes: &[u8],
    ) -> Option<(String, String, i32)> {
        run_in_node_full(dir, name, bytes, &[], &[], None)
    }

    fn run_in_node_full(
        dir: &std::path::Path,
        name: &str,
        bytes: &[u8],
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&str>,
    ) -> Option<(String, String, i32)> {
        use std::io::Write;
        use std::process::Stdio;
        let wasm_path = dir.join(format!("{name}.wasm"));
        std::fs::write(&wasm_path, bytes).expect("write wasm");
        let host = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../examples/wasm-host.mjs");
        let mut command = Command::new("node");
        command.arg(&host).arg(&wasm_path).args(args);
        for (key, value) in envs {
            command.env(key, value);
        }
        if stdin.is_some() {
            command.stdin(Stdio::piped());
        }
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        match command.spawn() {
            Ok(mut child) => {
                if let Some(text) = stdin {
                    child
                        .stdin
                        .as_mut()
                        .expect("stdin piped")
                        .write_all(text.as_bytes())
                        .expect("write stdin");
                }
                let output = child.wait_with_output().expect("wait node");
                Some((
                    String::from_utf8_lossy(&output.stdout).into_owned(),
                    String::from_utf8_lossy(&output.stderr).into_owned(),
                    output.status.code().unwrap_or(-1),
                ))
            }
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
        let bytes = compile_wasm(source).expect("core program compiles to wasm");
        let (sections, imports, exports) = structure(&bytes);
        assert_eq!(sections, vec![1, 2, 3, 5, 6, 7, 10, 11]);
        assert_eq!(&exports[..2], ["memory", "main"]);
        assert!(
            exports.iter().any(|n| n == "grass_arena_reset"),
            "{exports:?}"
        );
        for want in [
            "print_int",
            "print_bool",
            "print_float",
            "print_string",
            "eprint_string",
            "assert_fail",
            "fmod",
            "fatal",
        ] {
            assert!(
                imports.iter().any(|name| name == want),
                "missing import {want}: {imports:?}"
            );
        }
        assert!(!imports.iter().any(|name| name == "exit_code"));
        assert!(!imports.iter().any(|name| name == "host_call"));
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
                // No node on this machine (phone): structure
                // above is the check; execution is verified
                // where node exists. Stated, not hidden.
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

        // assert failure: native message shape on stderr.
        let bytes = compile_wasm("fn main() {\n    print(assert(1 > 2, \"math broke\"))\n}\n")
            .expect("assert compiles");
        if let Some((_stdout, stderr, code)) = run_in_node(&dir, "assert", &bytes) {
            assert_eq!(code, 1);
            assert_eq!(
                stderr,
                "grass: assertion failed at wasm-test.grass:2: math broke\n"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasm_containers_execute_in_node() {
        let dir = test_dir("containers");
        let source = r#"
fn main() {
    a := [3, 1, 2]
    print(a)
    print(len(a))
    a[1] = 9
    print(a)
    b := push(a, 4)
    print(b)
    print(a)
    print(["x", "y"])
    print([true, false])
    print([1.5, 2.0])
    print([[1, 2], [3]][0][1])
    total := 0
    for x in b {
        if x == 9 {
            continue
        }
        total = total + x
    }
    print(total)
    m := {"b": 2, "a": 1, "b": 5}
    print(m)
    print(len(m))
    m["c"] = 3
    m["a"] = 7
    print(m)
    print(has(m, "c"))
    print(has(m, "zz"))
    print(del(m, "b"))
    print(del(m, "zz"))
    print(m)
    print({"s": "v"})
    print({"t": true})
    for k in m {
        print(k)
    }
    live := {"a": 1, "b": 2, "c": 3}
    for k in live {
        print(k)
        if k == "a" {
            live["d"] = 4
            gone := del(live, "a")
        }
    }
    inner := [1, 2]
    outer := [inner, inner]
    c := clone(outer)
    first := c[0]
    first[0] = 99
    print(c[1][0])
    print(outer[0][0])
    nested := {"xs": [10, 20]}
    d := clone(nested)
    xs := d["xs"]
    xs[1] = 21
    print(nested["xs"][1])
    print(d["xs"][1])
}
"#;
        let bytes = compile_wasm(source).expect("containers compile");
        if let Some((stdout, stderr, code)) = run_in_node(&dir, "containers", &bytes) {
            assert_eq!(code, 0, "stderr: {stderr}");
            assert_eq!(
                stdout,
                "[3, 1, 2]\n3\n[3, 9, 2]\n[3, 9, 2, 4]\n[3, 9, 2]\n[x, y]\n[true, false]\n[1.5, 2.0]\n2\n9\n{\"b\": 5, \"a\": 1}\n2\n{\"b\": 5, \"a\": 7, \"c\": 3}\ntrue\nfalse\ntrue\nfalse\n{\"a\": 7, \"c\": 3}\n{\"s\": v}\n{\"t\": true}\na\nc\na\nc\nd\n99\n1\n20\n21\n"
            );
        }
        // Missing key: clean fatal, prior stdout kept.
        let bytes = compile_wasm(
            "fn main() {\n    print(\"before\")\n    m := {\"a\": 1}\n    print(m[\"zz\"])\n}\n",
        )
        .expect("missing key compiles");
        if let Some((stdout, stderr, code)) = run_in_node(&dir, "missing", &bytes) {
            assert_eq!(stdout, "before\n");
            assert_eq!(stderr, "grass: key not found: \"zz\"\n");
            assert_eq!(code, 1);
        }
        // Index out of bounds: clean fatal with both numbers.
        let bytes = compile_wasm("fn main() { a := [1] print(a[5]) }").expect("oob compiles");
        if let Some((_stdout, stderr, code)) = run_in_node(&dir, "oob", &bytes) {
            assert_eq!(stderr, "grass: index 5 out of bounds (array length 1)\n");
            assert_eq!(code, 1);
        }
        // Integer division by zero traps in wasm: the
        // Node host reports one clean line, exit 1, and
        // never a stacktrace.
        let bytes = compile_wasm("fn main() { x := 0 print(1 / x) }").expect("div compiles");
        if let Some((_stdout, stderr, code)) = run_in_node(&dir, "trap", &bytes) {
            assert_eq!(code, 1, "trap exit: {stderr}");
            assert!(
                stderr.starts_with("grass: wasm trap:"),
                "trap line: {stderr}"
            );
            assert_eq!(stderr.lines().count(), 1, "trap one line: {stderr}");
            assert!(!stderr.contains("    at "), "trap stacktrace: {stderr}");
        }
        // Unbounded recursion overflows the host stack
        // as a RangeError; the host still labels it the
        // program's trap, one line, exit 1.
        let bytes = compile_wasm("fn f(n) => f(n + 1)\nfn main() { print(f(0) + 1) }")
            .expect("recursion compiles");
        if let Some((_stdout, stderr, code)) = run_in_node(&dir, "overflow", &bytes) {
            assert_eq!(code, 1, "overflow exit: {stderr}");
            assert!(
                stderr.starts_with("grass: wasm trap:"),
                "overflow line: {stderr}"
            );
            assert_eq!(stderr.lines().count(), 1, "overflow one line: {stderr}");
        }
        // A corrupt module is labelled the module's
        // failure, not a trap and not the host's, still
        // one line with no stacktrace.
        if let Some((_, stderr, code)) = run_in_node(&dir, "corrupt", b"not a wasm module") {
            assert_eq!(code, 1, "corrupt exit: {stderr}");
            assert!(
                stderr.starts_with("grass: wasm module:"),
                "corrupt line: {stderr}"
            );
            assert_eq!(stderr.lines().count(), 1, "corrupt one line: {stderr}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasm_json_execute_in_node() {
        let dir = test_dir("json");
        let source = r#"
fn main() {
    j := json_parse("{\"a\": [1, 2.0, \"x\", true, null], \"a\": [9]}")
    print(j)
    print(json_kind(j))
    print(json_len(json_get(j, "a")))
    print(json_as_int(json_at(json_get(j, "a"), 0)))
    print(json_has(j, "a"))
    print(json_has(j, "zz"))
    k := json_parse("[1, 2.0, \"\\u00e9\\ud83d\\ude00\", -0.0]")
    print(json_stringify(k))
    print(json_kind(json_at(k, 0)))
    print(json_kind(json_at(k, 1)))
    print(json_as_string(json_at(k, 2)))
    print(json_as_float(json_at(k, 1)))
    print(json_is_null(json_parse("null")))
    print(json_as_bool(json_parse("true")))
    o := json_obj()
    o = json_set(o, "n", json_from_int(3))
    o = json_set(o, "f", json_from_float(0.1 + 0.2))
    o = json_set(o, "s", json_from_string("hi"))
    o = json_set(o, "b", json_from_bool(false))
    o = json_set(o, "z", json_null())
    print(o)
    arr := json_push(json_arr(), json_from_int(1))
    arr2 := json_push(arr, json_from_int(2))
    print(arr)
    print(arr2)
    o2 := json_del(o, "n")
    print(json_has(o, "n"))
    print(json_has(o2, "n"))
    err := json_parse("{\"error\": \"boom\", \"code\": 3}")
    print(is_error(err))
    print(error_message(err))
    print(error_message(o))
    print(with_context(err, "loading"))
    print(json_kind(with_context(o, "loading")))
    print(json_kind(expect_ok(o, "loading")))
    print([json_parse("1"), json_parse("\"s\"")])
}
"#;
        let bytes = compile_wasm(source).expect("json compiles");
        if let Some((stdout, stderr, code)) = run_in_node(&dir, "json", &bytes) {
            assert_eq!(code, 0, "stderr: {stderr}");
            assert_eq!(
                stdout,
                "{\"a\":[9]}\nobject\n1\n9\ntrue\nfalse\n[1,2.0,\"é😀\",-0.0]\nint\nfloat\né😀\n2.0\ntrue\ntrue\n{\"n\":3,\"f\":0.30000000000000004,\"s\":\"hi\",\"b\":false,\"z\":null}\n[1]\n[1,2]\ntrue\nfalse\ntrue\nboom\n\n{\"error\":\"loading: boom\"}\nobject\nobject\n[1, \"s\"]\n"
            );
        }
        // Malformed / wrong-kind / NUL: clean fatals.
        for (name, source, want) in [
            (
                "badjson",
                "fn main() { print(json_parse(\"{\\\"a\\\":}\")) }",
                "grass: json parse error at byte ",
            ),
            (
                "nul",
                "fn main() { print(json_parse(\"\\\"\\\\u0000\\\"\")) }",
                "NUL",
            ),
            (
                "wrongkind",
                "fn main() { print(json_get(json_parse(\"[1]\"), \"a\")) }",
                "grass: json_get needs an object (found array)\n",
            ),
            (
                "expect",
                "fn main() { print(expect_ok(json_parse(\"{\\\"error\\\": \\\"nope\\\"}\"), \"ctx\")) }",
                "grass: ctx: nope\n",
            ),
        ] {
            let bytes = compile_wasm(source).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            if let Some((_stdout, stderr, code)) = run_in_node(&dir, name, &bytes) {
                assert_eq!(code, 1, "{name} stderr: {stderr}");
                assert!(stderr.contains(want), "{name} stderr: {stderr}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasm_strings_and_host_execute_in_node() {
        let dir = test_dir("host");
        let base = dir.display().to_string();
        let source = format!(
            r#"
fn main() {{
    print(trim("  grass \t\n"))
    print(substring("grass", 1, 4))
    print(substring("grass", -5, 99))
    print(replace("aaa", "aa", "b"))
    print(split("a,b,,c", ","))
    print(split("", ","))
    print(join(["a", "b"], "-"))
    print(path_join("/tmp/", "x.txt"))
    print(path_join("/tmp", "/etc/passwd"))
    print(to_int(" 42 "))
    print(to_int("4x"))
    print(float_to_string(0.1 + 0.2))
    print(format_ms(0))
    print(format_ms(1700000000123))
    print(args())
    print(env("GRASS_WASM_TEST"))
    print(env("GRASS_WASM_TEST_UNSET_XYZ"))
    print(sleep_ms(1))
    print(now_ms() > 0)
    w := write_file("{base}/note.txt", "hello")
    print(json_get(w, "ok"))
    r := read_file("{base}/note.txt")
    print(json_as_string(json_get(r, "content")))
    a := append_file("{base}/note.txt", "!")
    print(json_get(a, "ok"))
    r2 := read_file("{base}/note.txt")
    print(json_as_string(json_get(r2, "content")))
    print(file_exists("{base}/note.txt"))
    mk := mkdir("{base}/sub")
    print(json_get(mk, "ok"))
    w2 := write_file("{base}/sub/a.txt", "a")
    print(json_get(w2, "ok"))
    entries := list_dir("{base}")
    print(json_get(entries, "entries"))
    rm := remove_file("{base}/sub/a.txt")
    print(json_get(rm, "ok"))
    print(file_exists("{base}/sub/a.txt"))
    missing := read_file("{base}/nope.txt")
    print(is_error(missing))
    print(error_message(missing))
    e := exec("echo", ["hi", "there"])
    print(json_as_int(json_get(e, "code")))
    print(trim(json_as_string(json_get(e, "stdout"))))
    h := http_get("http://example.com/")
    print(is_error(h))
    print(error_message(h))
    s := read_stdin()
    print(json_as_string(json_get(s, "content")))
}}
"#
        );
        let bytes = compile_wasm(&source).expect("strings/host compile");
        let (_sections, imports, exports) = structure(&bytes);
        assert!(imports.iter().any(|n| n == "host_call"), "{imports:?}");
        assert!(exports.iter().any(|n| n == "grass_alloc"), "{exports:?}");
        if let Some((stdout, stderr, code)) = run_in_node_full(
            &dir,
            "host",
            &bytes,
            &["alpha", "beta"],
            &[("GRASS_WASM_TEST", "from-env")],
            Some("stdin-data"),
        ) {
            assert_eq!(code, 0, "stderr: {stderr}");
            assert_eq!(
                stdout,
                "grass\nras\ngrass\nba\n[a, b, , c]\n[]\na-b\n/tmp/x.txt\n/etc/passwd\n{\"ok\":true,\"value\":42}\n{\"error\":\"to_int failed: not an integer\"}\n0.30000000000000004\n1970-01-01T00:00:00.000Z\n2023-11-14T22:13:20.123Z\n[alpha, beta]\nfrom-env\n\n1\ntrue\ntrue\nhello\ntrue\nhello!\ntrue\ntrue\ntrue\n[\"host.wasm\",\"note.txt\",\"sub\"]\ntrue\nfalse\ntrue\nread_file failed: No such file or directory\n0\nhi there\ntrue\nplain http:// is not supported (https only)\nstdin-data\n"
            );
        }
        // UTF-8 split in substring: clean fatal.
        let bytes = compile_wasm("fn main() { print(substring(\"é\", 0, 1)) }")
            .expect("substring compiles");
        if let Some((_stdout, stderr, code)) = run_in_node(&dir, "utf8", &bytes) {
            assert_eq!(code, 1);
            assert!(stderr.contains("UTF-8"), "stderr: {stderr}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasm_clone_dispatch_never_confuses_scalars() {
        let dir = test_dir("clone");
        // The tag, never the word, decides: an int whose
        // bits look like a heap pointer clones as an int.
        let source = r#"
fn c(x) => clone(x)
fn id(x) => x
fn main() {
    print(c(1048576))
    print(c(0))
    print(c(-1))
    print(c("hi"))
    print(c(true))
    print(c(1.5))
    print(c([1, 2])[1])
    print(c({"a": 3})["a"])
    print(json_as_int(c(json_parse("7"))))
    print(id([1, 2])[0])
    print(id({"k": "v"})["k"])
    print(id(1048576))
}
"#;
        let bytes = compile_wasm(source).expect("clone dispatch compiles");
        if let Some((stdout, stderr, code)) = run_in_node(&dir, "clone", &bytes) {
            assert_eq!(code, 0, "stderr: {stderr}");
            assert_eq!(
                stdout,
                "1048576\n0\n-1\nhi\ntrue\n1.5\n2\n3\n7\n1\nv\n1048576\n"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasm_imports_only_what_is_used() {
        let bytes = compile_wasm("fn main() { print(40 + 2) }\n").expect("int program");
        let (sections, imports, exports) = structure(&bytes);
        assert_eq!(imports, vec!["print_int"]);
        assert_eq!(
            exports,
            vec![
                "memory",
                "main",
                "grass_abi_version",
                "grass_abi_manifest_ptr",
                "grass_abi_manifest_len"
            ]
        );
        // No strings, no runtime: data section holds only
        // the ABI manifest (v1.3).
        assert_eq!(sections, vec![1, 2, 3, 5, 6, 7, 10, 11]);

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
        assert_eq!(sections, vec![1, 3, 5, 6, 7, 10, 11]);

        // Runtime tree-shaking: containers pull fatal +
        // print_string only — no host_call, no float
        // formatting. Memory controls are always exported
        // with the runtime (v1.1).
        let bytes = compile_wasm("fn main() { print([1, 2]) }\n").expect("array program");
        let (_sections, imports, exports) = structure(&bytes);
        assert_eq!(imports, vec!["print_string", "fatal"]);
        assert_eq!(
            exports,
            vec![
                "memory",
                "main",
                "grass_abi_version",
                "grass_abi_manifest_ptr",
                "grass_abi_manifest_len",
                "grass_alloc",
                "grass_free",
                "grass_arena_mark",
                "grass_arena_reset",
                "grass_memory_heap_bytes",
                "grass_memory_live_bytes",
                "grass_memory_free_bytes",
                "grass_memory_high_water_bytes",
                "grass_memory_allocations",
                "grass_memory_frees",
                "grass_memory_resets",
            ]
        );

        // JSON parse/stringify pulls the float host pair.
        let bytes =
            compile_wasm("fn main() { print(json_parse(\"1.5\")) }\n").expect("json program");
        let (_sections, imports, exports) = structure(&bytes);
        assert_eq!(
            imports,
            vec!["print_string", "fatal", "format_float", "parse_float"]
        );
        assert!(exports.iter().any(|n| n == "grass_alloc"), "{exports:?}");
        assert!(
            exports.iter().any(|n| n == "grass_arena_reset"),
            "{exports:?}"
        );

        // Deterministic: same source, same bytes.
        let again = compile_wasm("fn main() { print(json_parse(\"1.5\")) }\n").expect("json again");
        assert_eq!(bytes, again);

        // The base64 text blob (§98) decodes to the exact
        // runtime module: wasm magic + version, pinned
        // length. A corrupted blob fails here (or the
        // const decode), never silently at program build.
        assert!(RUNTIME_WASM.len() > 10_000);
        assert_eq!(&RUNTIME_WASM[..8], b"\0asm\x01\0\0\0");
    }
    #[test]
    fn wasm_math_parity_with_native() {
        let dir = test_dir("math");
        let bytes = compile_wasm("fn main() { print(pow(2.0, 3.0)) print(sqrt(16.0)) print(log(10.0)) print(exp(2.0)) print(floor(3.8)) print(ceil(3.2)) print(round(-2.5)) print(round(2.5)) print(abs(-10)) print(abs(-1.5)) print(min(10, 20)) print(max(1.5, 2.5)) print(sin(0.0)) print(cos(0.0)) print(tan(0.0)) print(atan2(1.0, 1.0)) print(PI) print(E) print(sqrt(-1.0)) print(log(0.0)) }\n").expect("math compiles");
        if let Some((stdout, stderr, code)) = run_in_node(&dir, "math", &bytes) {
            assert_eq!(code, 0, "stderr: {stderr}");
            assert_eq!(stdout, "8.0\n4.0\n2.302585092994046\n7.38905609893065\n3.0\n4.0\n-3.0\n3.0\n10\n1.5\n10\n2.5\n0.0\n1.0\n0.0\n0.7853981633974483\n3.141592653589793\n2.718281828459045\nnan\n-inf\n");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasm_rng_golden_parity_with_native() {
        // v1.4: identical golden output to the native RNG
        // test, including the 10000-tick replay.
        let dir = test_dir("rng");
        let bytes = compile_wasm("fn simulate(seed, ticks, actions) {\n saved := rng_seed(seed)\n gold := 100\n hp := 1000\n kills := 0\n i := 0\n while i < ticks {\n  act := actions[i % len(actions)]\n  if act == 0 { gold = gold + rng_range(10) } else { if act == 1 { hp = hp - rng_range(7) if hp <= 0 { kills = kills + 1 hp = 1000 } } else { gold = gold - 3 hp = hp + rng_range(5) } }\n  i = i + 1\n }\n restored := rng_seed(saved)\n return [gold, hp, kills, restored]\n}\nfn main() {\n print(rng_seed(42))\n print(rng_next()) print(rng_next()) print(rng_next())\n print(rng_seed(42))\n i := 0 while i < 5 { print(rng_range(100)) i = i + 1 }\n print(rng_seed(42)) print(rng_float())\n a := simulate(1234, 10000, [0, 1, 1, 2, 0, 1])\n b := simulate(1234, 10000, [0, 1, 1, 2, 0, 1])\n print(a) print(b)\n print(assert(a[0] == b[0] && a[1] == b[1] && a[2] == b[2], \"replay diverged\"))\n}\n").expect("rng compiles");
        if let Some((stdout, stderr, code)) = run_in_node(&dir, "rng", &bytes) {
            assert_eq!(code, 0, "stderr: {stderr}");
            assert_eq!(stdout, "0\n-4767286540954276203\n2949826092126892291\n5139283748462763858\n-2691343689449507735\n13\n91\n58\n64\n50\n1663341875487337619\n0.7415648787718233\n[10257, 529, 11, 6269817706955864354]\n[10257, 529, 11, 6269817706955864354]\ntrue\n");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasm_ffi_exports_abi_and_errors() {
        // v1.3: pub fn exports, ABI version + manifest,
        // string/json crossing, invalid bytes trap with a
        // readable last error, repeated calls bounded by
        // arena reset.
        let source = "pub fn calculate_damage(base, armor) => base - armor\npub fn greet(name) => concat(\"hello, \", name)\npub fn scale(x) => x * 2.5\npub fn bump(doc) => json_set(doc, \"count\", json_from_int(json_as_int(json_get(doc, \"count\")) + 1))\npub fn flag(b) => if b { 1 } else { 0 }\npub fn negate(b) => if b { false } else { true }\nfn main() { print(calculate_damage(100, 20)) print(flag(true)) print(negate(false)) }\n";
        let bytes = compile_wasm(source).expect("ffi compiles");
        let (_s, _i, exports) = structure(&bytes);
        for name in [
            "grass_abi_version",
            "grass_abi_manifest_ptr",
            "calculate_damage",
            "greet",
            "scale",
            "bump",
            "grass_init",
            "grass_last_error_ptr",
        ] {
            assert!(exports.iter().any(|n| n == name), "{name} in {exports:?}");
        }
        // Uncrossable / reserved exports are named errors.
        let err = compile_wasm("pub fn f(a) => a[0]\nfn main() { print(f([1])) }\n")
            .expect_err("array param must reject");
        assert!(err[0].message.contains("cannot cross"), "{err:?}");
        let err = compile_wasm("pub fn grass_x(a) => a + 1\nfn main() { print(grass_x(1)) }\n")
            .expect_err("reserved name must reject");
        assert!(err[0].message.contains("reserved"), "{err:?}");
        let dir = test_dir("ffi");
        let wasm_path = dir.join("ffi.wasm");
        std::fs::write(&wasm_path, &bytes).expect("write wasm");
        let script = dir.join("ffi.mjs");
        std::fs::write(
            &script,
            r#"
import { readFileSync } from "node:fs";
const bytes = readFileSync(process.argv[2]);
let e;
const read = (ptr, len) => new TextDecoder().decode(new Uint8Array(e.memory.buffer, ptr, len));
const { instance } = await WebAssembly.instantiate(bytes, { env: {
  print_int: () => {},
  print_bool: () => {},
  fatal: (ptr, len) => { throw new Error(read(ptr, len)); },
  format_float: () => { throw new Error("no float format expected"); },
  parse_float: (ptr, len) => Number(read(ptr, len)),
}});
e = instance.exports;
if (e.grass_abi_version() !== 1) throw new Error("abi");
const manifest = JSON.parse(read(e.grass_abi_manifest_ptr(), e.grass_abi_manifest_len()));
if (manifest.abi !== 1 || manifest.exports.length !== 6) throw new Error("manifest " + JSON.stringify(manifest));
e.grass_init();
const write = (text) => {
  const data = new TextEncoder().encode(text);
  const ptr = e.grass_alloc(data.length);
  new Uint8Array(e.memory.buffer).set(data, ptr);
  return [ptr, data.length];
};
if (e.calculate_damage(100n, 20n) !== 80n) throw new Error("damage");
if (e.scale(4) !== 10) throw new Error("scale");
let [ptr, len] = e.greet(...write("zyel"));
if (read(ptr, len) !== "hello, zyel") throw new Error("greet");
[ptr, len] = e.bump(...write('{"count":41}'));
if (read(ptr, len) !== '{"count":42}') throw new Error("bump " + read(ptr, len));
// Invalid UTF-8 traps and records the reason.
const bad = e.grass_alloc(2);
new Uint8Array(e.memory.buffer).set([0xff, 0xfe], bad);
let trapped = false;
try { e.greet(bad, 2); } catch { trapped = true; }
if (!trapped) throw new Error("invalid utf8 accepted");
const reason = read(e.grass_last_error_ptr(), e.grass_last_error_len());
if (!reason.includes("UTF-8")) throw new Error("last error: " + reason);
// Invalid JSON likewise.
trapped = false;
try { e.bump(...write("{nope")); } catch { trapped = true; }
if (!trapped) throw new Error("invalid json accepted");
if (!read(e.grass_last_error_ptr(), e.grass_last_error_len()).includes("invalid json")) throw new Error("json last error");
// Inbound ptr/len bounds (audit D2): out-of-memory,
// wrapping, and huge-length pairs trap with a recorded
// reason, never read past the buffer.
for (const [p, l] of [[e.memory.buffer.byteLength + 100, 4], [0xffffffff, 4], [bad, 0xffffffff], [e.memory.buffer.byteLength, 1]]) {
  trapped = false;
  try { e.greet(p, l); } catch { trapped = true; }
  if (!trapped) throw new Error(`oob accepted ${p}/${l}`);
  if (!read(e.grass_last_error_ptr(), e.grass_last_error_len()).includes("outside module memory")) throw new Error("oob last error");
}
trapped = false;
try { e.bump(0xffffffff, 8); } catch { trapped = true; }
if (!trapped) throw new Error("oob json accepted");
// Bool normalisation (audit LOW): any nonzero i32 is
// canonical true inside, and 0/1 on the way out.
if (e.flag(2) !== 1n || e.flag(-1) !== 1n || e.flag(0) !== 0n) throw new Error("bool in");
if (e.negate(2) !== 0 || e.negate(0) !== 1) throw new Error("bool out");
// Bounded repeated calls with arena reset per call.
const warm = e.memory.buffer.byteLength;
for (let i = 0; i < 20000; i++) {
  const mark = e.grass_arena_mark();
  const [p, l] = e.greet(...write("bounded"));
  if (read(p, l) !== "hello, bounded") throw new Error("repeat greet");
  if (e.grass_arena_reset(mark) !== 1) throw new Error("reset");
}
const after = e.memory.buffer.byteLength;
if (after > warm + 65536) throw new Error(`grew ${warm} -> ${after}`);
console.log("ffi ok");
"#,
        )
        .expect("write ffi script");
        match Command::new("node").arg(&script).arg(&wasm_path).output() {
            Ok(output) => {
                assert_eq!(
                    output.status.code(),
                    Some(0),
                    "stderr: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(String::from_utf8_lossy(&output.stdout).contains("ffi ok"));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // No node (phone): structural checks above
                // still ran; stated, never silent.
                assert!(exports.iter().any(|n| n == "greet"));
            }
            Err(err) => panic!("spawn node: {err}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasm_memory_allocator_arena_stress() {
        // v1.1: free-list reuse + arena reset bound growth.
        // 200k alloc/free cycles and 20k arena frames must
        // not grow linear memory past the warm-up size, and
        // double-free / foreign free are refused.
        let dir = test_dir("memory");
        let bytes =
            compile_wasm("fn main() { print(concat(\"a\", \"b\")) }\n").expect("memory program");
        let wasm_path = dir.join("memory.wasm");
        std::fs::write(&wasm_path, &bytes).expect("write wasm");
        let script = dir.join("stress.mjs");
        std::fs::write(
            &script,
            r#"
import { readFileSync } from "node:fs";
const bytes = readFileSync(process.argv[2]);
const { instance } = await WebAssembly.instantiate(bytes, {
  env: {
    print_string: () => {},
    fatal: (ptr, len) => { throw new Error("fatal " + len); },
  },
});
const e = instance.exports;
e.main();
const warm = e.memory.buffer.byteLength;
for (let i = 0; i < 200000; i++) {
  const p = e.grass_alloc(64 + (i % 7) * 32);
  if (!p) throw new Error("alloc null");
  if (e.grass_free(p) !== 1) throw new Error("free refused");
  if (e.grass_free(p) !== 0) throw new Error("double-free accepted");
}
if (e.grass_free(1024) !== 0) throw new Error("foreign free accepted");
const mark = e.grass_arena_mark();
if (!mark) throw new Error("mark null");
for (let frame = 0; frame < 20000; frame++) {
  for (let i = 0; i < 32; i++) e.grass_alloc(128);
  if (e.grass_arena_reset(mark) !== 1) throw new Error("reset refused");
}
if (e.grass_arena_reset(12345) !== 0) throw new Error("bad reset accepted");
const after = e.memory.buffer.byteLength;
console.log(JSON.stringify({
  warm, after,
  heap: e.grass_memory_heap_bytes(),
  live: e.grass_memory_live_bytes(),
  free: e.grass_memory_free_bytes(),
  high: e.grass_memory_high_water_bytes(),
  allocs: e.grass_memory_allocations(),
  frees: e.grass_memory_frees(),
  resets: e.grass_memory_resets(),
}));
"#,
        )
        .expect("write stress script");
        match Command::new("node").arg(&script).arg(&wasm_path).output() {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
                // Bounded: at most one extra page past warm-up.
                let warm: u64 = stdout
                    .split("\"warm\":")
                    .nth(1)
                    .and_then(|t| t.split(',').next())
                    .and_then(|t| t.parse().ok())
                    .expect("warm in stress output");
                let after: u64 = stdout
                    .split("\"after\":")
                    .nth(1)
                    .and_then(|t| t.split(',').next())
                    .and_then(|t| t.parse().ok())
                    .expect("after in stress output");
                assert!(
                    after <= warm + 65536,
                    "memory grew {warm} -> {after}: {stdout}"
                );
                assert!(stdout.contains("\"resets\":20000"), "{stdout}");
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // No node (phone): structural fallback only.
                let (_s, _i, exports) = structure(&bytes);
                assert!(exports.iter().any(|n| n == "grass_arena_reset"));
            }
            Err(err) => panic!("spawn node: {err}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
