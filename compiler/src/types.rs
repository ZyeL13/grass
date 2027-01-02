//! Name resolution & type inference: the type system (HIR).
//!
//! This module is the v0.4 split of the old `ir.rs` checker: it walks
//! the untyped AST, proves every value has a known type, and produces
//! the HIR (High-level IR / Typed AST) — a tree where every
//! expression already carries its static type. `ir.rs` then lowers
//! the HIR to the flat instruction IR (assigning stack slots); it
//! never has to guess a type. The phase boundary is deliberate:
//! name resolution, inference, and mutability live here; slots and
//! control-flow lowering live there.
//!
//! Types: 64-bit integers, strings, booleans, (v0.5) arrays of
//! any of those, nested, and (v2.1) maps with string keys and a
//! homogeneous value type, nested the same way, and (v2.2) one
//! dynamic JSON value type: `json_parse` produces it, the
//! `json_*` accessors consume it, and it never mixes implicitly
//! with numbers/strings/arrays/maps — extraction is explicit. Functions have NO type annotations, so
//! their parameter and return types are INFERRED by unification
//! (Hindley-Milner style): each parameter starts as a fresh type
//! variable; the body constrains it (`x * x` forces `x` to be a
//! number, `a[0]` forces `a` to be an array). Functions are checked
//! callees-first, in mutually-recursive groups: after a group is
//! checked, the variables nothing pinned down are GENERALIZED, and
//! every later call INSTANTIATES them with fresh copies — so
//! `fn id(x) => x` and `fn first(a) => a[0]` work at a different
//! type on every call, while a parameter the body pinned down must
//! match at every call site (`square("a")` is refused). Checking
//! callees first is also what makes inference sound: before v0.5,
//! bodies were checked in definition order and a call to a
//! not-yet-checked function did not constrain the caller's
//! variables, so `fn f(x) => g(x)` + `fn g(y) => y * 2` accepted
//! `f("hi")` and printed a string pointer times two. With arrays
//! that hole would have been a segfault (`a[0]` on a number), so
//! v0.5 closes it. A variable that nothing constrains stays
//! `Unknown` and accepts any type — the honest price of untyped
//! functions, documented, not hidden: where a type genuinely cannot
//! be determined (printing a value whose type nothing pinned down),
//! the compiler says so instead of guessing.
//!
//! Variables are immutable by default (v0.4): `let x = ...` declares
//! a variable that cannot be assigned to afterwards — including its
//! elements, if it holds an array (v0.5). `let mut x = ...`
//! declares a mutable one, and `x := ...` is the shorthand for it
//! (option A, decided 10 Dec 2026). Assigning to an immutable
//! variable is a compile error, reported at the assignment's exact
//! line and column.
//!
//! Diagnostics point at the exact token: every AST node carries
//! `line` and `column`, and every error here uses both.

use std::collections::HashMap;
use std::rc::{Rc, Weak};

use crate::ast::{BinOp, Expr, FnBody, FnDef, HttpOp, JsonOp, Program, Stmt, SysOp, UnaryOp};
use crate::diag::Diagnostic;

/// A value type, shared by the HIR, the IR, and codegen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrType {
    Int,
    /// An f64 float (v3.10, CP5). At runtime its bits ride in
    /// the same 64-bit word as every scalar, so arrays, maps,
    /// arguments and returns need no new layout; only the
    /// operations and printing reinterpret the word.
    Float,
    Str,
    Bool,
    /// An array of the element type (v0.5). At runtime an array is a
    /// heap pointer; the element type is what codegen needs to print
    /// the elements.
    Array(Box<IrType>),
    /// A map with string keys and homogeneous values (v2.1). At
    /// runtime a map is a heap pointer to a header block; the value
    /// type is what codegen needs to print the values.
    Map(Box<IrType>),
    /// A dynamic JSON value (v2.2): heap node, refcounted like a
    /// container. Its runtime kind (null/bool/int/string/array/
    /// object) is only known at runtime; the `json_*` accessors
    /// check it there.
    Json,
    /// The type could not be pinned down by inference. Compatible
    /// with everything in checks; codegen never has to print one
    /// (the checker rejects printing an unknown-typed value).
    Unknown,
}

impl IrType {
    /// How the type is named in an error message, with an article:
    /// "a number", "an array of strings".
    fn describe(&self) -> String {
        self.describe_at(0)
    }

    // Depth-capped: statement-chained types can nest thousands of
    // levels (audit v2.1.2 residual), and an uncapped recursive
    // description is quadratic string copying on top of an
    // unreadable message. Three levels name the shape; deeper
    // nesting collapses to an ellipsis.
    fn describe_at(&self, depth: usize) -> String {
        match self {
            IrType::Int => "an integer".to_string(),
            IrType::Float => "a float".to_string(),
            IrType::Str => "a string".to_string(),
            IrType::Bool => "true/false".to_string(),
            IrType::Array(elem) if depth < 3 => {
                format!("an array of {}", elem.describe_plural_at(depth + 1))
            }
            IrType::Map(elem) if depth < 3 => {
                format!("a map of {}", elem.describe_plural_at(depth + 1))
            }
            IrType::Array(_) => "a deeply nested array".to_string(),
            IrType::Map(_) => "a deeply nested map".to_string(),
            IrType::Json => "a JSON value".to_string(),
            IrType::Unknown => "a value of unknown type".to_string(),
        }
    }

    fn describe_plural_at(&self, depth: usize) -> String {
        match self {
            IrType::Int => "integers".to_string(),
            IrType::Float => "floats".to_string(),
            IrType::Str => "strings".to_string(),
            IrType::Bool => "true/false values".to_string(),
            IrType::Array(elem) if depth < 3 => {
                format!("arrays of {}", elem.describe_plural_at(depth + 1))
            }
            IrType::Map(elem) if depth < 3 => {
                format!("maps of {}", elem.describe_plural_at(depth + 1))
            }
            IrType::Array(_) => "deeply nested arrays".to_string(),
            IrType::Map(_) => "deeply nested maps".to_string(),
            IrType::Json => "JSON values".to_string(),
            IrType::Unknown => "values of unknown type".to_string(),
        }
    }
}

/// One container level in a compressed deep type (see `Ty::Nest`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum NestKind {
    Array,
    Map,
}

/// Minimum container depth at which `generalize` compresses a
/// signature type into `Ty::Nest`. Below this, rebuilding the
/// chain per call in `substitute` is cheaper than the bookkeeping;
/// above it, per-call rebuilding is the quadratic this fixes.
const NEST_THRESHOLD: usize = 16;

/// Hard bound on occurs-cache entries (audit v2.2.5 cache
/// growth): each entry is one distinct container-element
/// allocation, so growth is linear in distinct type nodes
/// per compile; past this many entries the cache is cleared
/// (correctness unaffected — later checks just re-walk) so
/// memory stays bounded however large the program. A single
/// chain deeper than the bound is not cached at all.
const OCCURS_CACHE_LIMIT: usize = 262_144;

/// A type in the checker: a concrete type, an array of a checker
/// type, a unification variable, or Unknown (a type nothing
/// constrained — compatible with everything, and it never binds a
/// variable, so later information is never lost to it).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ty {
    Int,
    Float,
    Str,
    Bool,
    // Rc, not Box: cloning a statement-chained type must be
    // O(1), or every variable use copies O(depth) nodes and
    // compile time goes polynomial (audit v2.1.2 residual).
    Array(Rc<Ty>),
    Map(Rc<Ty>),
    /// A compressed run of container levels: `kinds[offset..]`
    /// wrapped around `leaf`, outermost first. Invariant:
    /// `offset < kinds.len()`. Created only by `generalize`
    /// (depth >= NEST_THRESHOLD, sequence interned so identical
    /// signatures share one `Rc`), and by peeling/shortening an
    /// existing Nest, which shares the same `Rc` and just moves
    /// the offset — so clone, peel, and substitute are all O(1)
    /// however deep the nesting. Without this, instantiating a
    /// polymorphic function whose signature nests thousands of
    /// levels (fn wrap(x) building [x] 5000 deep) rebuilt the
    /// whole nested tree at every call: 5000 calls compiled
    /// quadratically (~12.9s release, audit v2.2.1 residual).
    /// `leaf` is the non-container tail at creation (a variable
    /// or a scalar); it may later resolve to a container through
    /// a variable binding, and every consumer below handles that
    /// by resolving the leaf like any other type.
    Nest(Rc<[NestKind]>, usize, Rc<Ty>),
    Json,
    // Never constructed today; kept so unify/ir_ty semantics for
    // an unconstrained type stay explicit if a producer appears.
    #[allow(dead_code)]
    Unknown,
    Var(usize),
}

/// The type inside one `Ty::Nest` level, O(1): bump the offset,
/// or hand back the leaf when one level remains.
fn peel_nest(kinds: Rc<[NestKind]>, offset: usize, leaf: Rc<Ty>) -> Ty {
    if kinds.len() - offset <= 1 {
        (*leaf).clone()
    } else {
        Ty::Nest(kinds, offset + 1, leaf)
    }
}

/// A binary operation on already-typed values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HirBinOp {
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

/// A typed value expression (HIR). Every variant knows its type, so
/// lowering never has to guess whether a value is a number, a string
/// pointer, a boolean, or an array pointer — it reads the type off
/// the expression. Unlike `IrExpr`, variables are still named here,
/// not slotted: slot assignment is lowering's job (`ir.rs`).
#[derive(Debug, Clone)]
pub enum HirExpr {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
    /// A variable use, with the type it was declared as.
    Var {
        name: String,
        ty: IrType,
    },
    Neg {
        value: Box<HirExpr>,
        /// True when the operand is a float (fneg), false for
        /// integer negation. Pinned at check time: an operand
        /// nothing else pinned defaults to integer, like
        /// arithmetic (see `numeric_pair`).
        is_float: bool,
    },
    Bin {
        op: HirBinOp,
        left: Box<HirExpr>,
        right: Box<HirExpr>,
        /// The result type: Int/Float for arithmetic, Bool for
        /// comparisons.
        ty: IrType,
        /// True when both operands are floats (v3.10, CP5):
        /// codegen emits fadd/fcmp/... instead of the integer
        /// forms. The result type alone cannot say this for
        /// comparisons (Bool either way).
        is_float: bool,
    },
    /// `if cond { a } else { b }` as a value. `ty` is the type both
    /// branches agreed on.
    If {
        cond: Box<HirExpr>,
        then_expr: Box<HirExpr>,
        else_expr: Box<HirExpr>,
        ty: IrType,
    },
    /// A call. `ty` is the callee's return type as resolved at this
    /// call site (the arguments constrain it).
    Call {
        name: String,
        args: Vec<HirExpr>,
        ty: IrType,
    },
    /// An array literal `[1, 2, 3]` (v0.5). `ty` is the array type;
    /// lowering/codegen allocate it on the heap.
    ArrayLit {
        elems: Vec<HirExpr>,
        ty: IrType,
    },
    /// Indexing `a[i]` (v0.5) / `m["k"]` (v2.1). `ty` is the
    /// element/value type; `is_map` selects bounds-check vs
    /// missing-key lowering (the container's HIR type may be frozen
    /// Unknown for a parameter the index itself pinned).
    Index {
        array: Box<HirExpr>,
        index: Box<HirExpr>,
        ty: IrType,
        is_map: bool,
    },
    /// `clone(x)` (v3.16): deep copy; `ty` is the argument's
    /// type (array, map, JSON, or unproven polymorphic).
    Clone {
        value: Box<HirExpr>,
        ty: IrType,
    },
    /// The builtin `len(x)` (v0.5): array length (a load) or string
    /// length (`strlen`). Always a number.
    Len {
        value: Box<HirExpr>,
        is_string: bool,
    },
    /// `push(a, v)` (v0.8): grown copy. `ty` is the array type.
    Push {
        array: Box<HirExpr>,
        value: Box<HirExpr>,
        ty: IrType,
    },
    /// A map literal `{"a": 1}` (v2.1). `ty` is the map type;
    /// keys are string expressions, evaluated left to right.
    MapLit {
        entries: Vec<(HirExpr, HirExpr)>,
        ty: IrType,
    },
    /// `has(m, k)` (v2.1): true/false.
    Has {
        map: Box<HirExpr>,
        key: Box<HirExpr>,
    },
    /// `del(m, k)` (v2.1): removes in place, true/false for
    /// whether the entry existed.
    Del {
        map: Box<HirExpr>,
        key: Box<HirExpr>,
    },
    /// A JSON builtin (v2.2). `ty` is the result type: Json for
    /// parse/get/at, Str for stringify/kind/as_string, Int for
    /// len/as_int, Bool for has/as_bool/is_null.
    JsonBuiltin {
        op: JsonOp,
        args: Vec<HirExpr>,
        ty: IrType,
    },
    /// An HTTP builtin (v2.3). `ty` is always Json: success
    /// {"status", "body"}, network failure {"error"}.
    HttpBuiltin {
        op: HttpOp,
        args: Vec<HirExpr>,
        ty: IrType,
    },
    /// A usable-pack builtin (v2.4). `ty` is the result type:
    /// array of strings for args, Str for env/concat/trim,
    /// Json for read_file/write_file/to_int, Int for sleep_ms,
    /// Bool for contains/starts_with.
    SysBuiltin {
        op: SysOp,
        args: Vec<HirExpr>,
        ty: IrType,
    },
}

impl HirExpr {
    /// The stored type by reference, when the node carries one.
    /// Kind/shape readers use this instead of `ty()`: cloning a
    /// statement-chained type is O(depth) per read and made
    /// compile time polynomial (audit v2.1.2 residual).
    pub fn ty_ref(&self) -> Option<&IrType> {
        match self {
            HirExpr::Var { ty, .. }
            | HirExpr::Bin { ty, .. }
            | HirExpr::If { ty, .. }
            | HirExpr::Call { ty, .. }
            | HirExpr::ArrayLit { ty, .. }
            | HirExpr::Index { ty, .. }
            | HirExpr::Clone { ty, .. }
            | HirExpr::Push { ty, .. }
            | HirExpr::MapLit { ty, .. }
            | HirExpr::JsonBuiltin { ty, .. }
            | HirExpr::HttpBuiltin { ty, .. }
            | HirExpr::SysBuiltin { ty, .. } => Some(ty),
            _ => None,
        }
    }

    /// The type of this value. Lowering reads it to decide how to
    /// print a value and how to store it.
    pub fn ty(&self) -> IrType {
        match self {
            HirExpr::Int(_) => IrType::Int,
            HirExpr::Float(_) => IrType::Float,
            HirExpr::Str(_) => IrType::Str,
            HirExpr::Bool(_) => IrType::Bool,
            HirExpr::Var { ty, .. } => ty.clone(),
            HirExpr::Neg { is_float, .. } => {
                if *is_float {
                    IrType::Float
                } else {
                    IrType::Int
                }
            }
            HirExpr::Bin { ty, .. } => ty.clone(),
            HirExpr::If { ty, .. } => ty.clone(),
            HirExpr::Call { ty, .. } => ty.clone(),
            HirExpr::ArrayLit { ty, .. } => ty.clone(),
            HirExpr::Index { ty, .. } => ty.clone(),
            HirExpr::Len { .. } => IrType::Int,
            HirExpr::Clone { ty, .. } => ty.clone(),
            HirExpr::Push { ty, .. } => ty.clone(),
            HirExpr::MapLit { ty, .. } => ty.clone(),
            HirExpr::Has { .. } | HirExpr::Del { .. } => IrType::Bool,
            HirExpr::JsonBuiltin { ty, .. } => ty.clone(),
            HirExpr::HttpBuiltin { ty, .. } => ty.clone(),
            HirExpr::SysBuiltin { ty, .. } => ty.clone(),
        }
    }
}

/// One typed statement (HIR).
#[derive(Debug, Clone)]
pub enum HirStmt {
    /// Declares a variable. `mutable` is true for `x := ...` and
    /// `let mut x = ...`, false for `let x = ...`. Lowering does not
    /// read it (slots do not care).
    Decl {
        name: String,
        value: HirExpr,
        #[allow(dead_code)]
        mutable: bool,
    },
    /// `x = <expr>` — assigns to a variable declared earlier. The
    /// checker proves the variable exists and is mutable.
    Assign { name: String, value: HirExpr },
    /// `a[i] = <expr>` (v0.5) / `m["k"] = <expr>` insert-or-update
    /// (v2.1). The checker proves the variable exists, is mutable,
    /// the index/key type agrees, and the value matches the
    /// element/value type. The bounds check (arrays) is emitted by
    /// codegen, at runtime; maps insert when the key is absent.
    IndexAssign {
        name: String,
        index: HirExpr,
        value: HirExpr,
        is_map: bool,
    },
    /// `if cond { ... } else { ... }`. An empty `else_body` means
    /// there was no `else`.
    If {
        cond: HirExpr,
        then_body: Vec<HirStmt>,
        else_body: Vec<HirStmt>,
    },
    /// `while cond { ... }`.
    While { cond: HirExpr, body: Vec<HirStmt> },
    /// `print(<expr>)` — a string, a number, true/false, or an array
    /// of those.
    Print { value: HirExpr },
    /// `for x in a { ... }` (v0.8) / `for k in m { ... }` (v2.1,
    /// keys in insertion order). `elem_ty` is the element type
    /// (string for map keys); `is_map` selects the lowering.
    For {
        var: String,
        array: HirExpr,
        elem_ty: IrType,
        is_map: bool,
        body: Vec<HirStmt>,
    },
    /// `break` (v0.8).
    Break,
    /// `continue` (v0.8).
    Continue,
    /// `return <expr>` (v0.9).
    Return { value: HirExpr },
}

/// A function body (HIR): a block of statements (`main` only) or one
/// expression (every other function).
#[derive(Debug, Clone)]
pub enum HirBody {
    Block(Vec<HirStmt>),
    Expr(HirExpr),
}

/// One HIR function: a name, its parameter names in order, and its
/// body. The return value of an `=>` function is its body
/// expression; `main` has a block body and no return value.
#[derive(Debug, Clone)]
pub struct HirFunction {
    pub name: String,
    pub params: Vec<String>,
    pub body: HirBody,
    /// Written `pub fn` in the entry file (v1.3): exported
    /// from the WASM module under its bare name. Imported
    /// functions are loader-mangled, so name != display
    /// there and this stays false for them.
    pub is_pub: bool,
    /// Inferred signature after the whole program checked
    /// (v1.3, for the WASM FFI manifest/wrappers). Unknown
    /// means inference never pinned it.
    pub param_tys: Vec<IrType>,
    pub ret_ty: IrType,
}

/// A whole HIR module: the functions of one program.
#[derive(Debug, Clone)]
pub struct HirModule {
    pub functions: Vec<HirFunction>,
}

/// A function's inferred signature: one type variable per parameter
/// plus one for the return value. The variables are bound by
/// unification as the bodies are checked. After the function's
/// mutually-recursive group is checked, the still-unbound variables
/// are `quantified` (generalized): every later call instantiates
/// them with fresh copies, which is what makes `id` and `first`
/// work at a different type on every call.
#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<Ty>,
    ret: Ty,
    /// Type variables to freshen at each call site. Empty until the
    /// function is generalized.
    quantified: Vec<usize>,
    /// Quantified variables that appear in a `==`/`!=` comparison
    /// in the body: they must not instantiate to a string or array
    /// (audit H1 — the rejection used to inspect only the resolved
    /// type at body-check time, so `fn eq(a, b) => a == b` accepted
    /// arrays and pointer-compared them).
    eq_vars: Vec<EqVar>,
    /// True once the function's group has been checked and
    /// generalized. Calls before that (inside the group) unify with
    /// the signature directly, so constraints flow both ways.
    generalized: bool,
}

/// Why unification failed.
enum UnifyFail {
    /// Two different concrete types.
    Conflict,
    /// Binding a variable to a type containing itself
    /// (`fn f(a) => f([a])` would need `a` to be an array of `a`,
    /// forever).
    Infinite,
}

/// One equality-constrained variable: (var id, operator,
/// line, column, source file) — file since v3.8 (CP3).
type EqVar = (usize, String, usize, usize, String);

/// The typechecker. One instance per program.
/// Type errors point at the exact line and column the value came
/// from — the AST carries both since v0.4.
struct Checker {
    /// Current function's source file (v3.8, CP3): set per
    /// function so imported-file errors name that file.
    file: String,
    /// Type-variable bindings: `None` is an unbound variable,
    /// `Some(ty)` is what it unified to (which may itself contain
    /// variables — `resolve` follows them).
    vars: Vec<Option<Ty>>,
    /// Every function except `main`, by name.
    sigs: HashMap<String, FnSig>,
    /// The current function's variables: name -> (type, mutable).
    /// Reset for every function. Parameters are recorded as
    /// immutable (function bodies are single expressions, so nothing
    /// can assign to them anyway).
    /// name -> (type, mutable, definitely assigned). Definite
    /// assignment (v2.0.0): a variable declared inside a branch or
    /// loop may not be initialized on the path that reaches a use,
    /// and reading it would load a null slot. The borrow analysis
    /// used to reject this; the checker owns it now.
    env: HashMap<String, (Ty, bool, bool)>,
    /// Pending equality checks: types that must not resolve to a
    /// string or array, with the comparison's span and operator.
    /// Checked once everything is pinned down.
    eq_checks: Vec<(Ty, usize, usize, String, String)>,
    /// Equality-constrained variables per function, collected while
    /// its body is checked; the quantified ones move into the
    /// signature at generalization.
    eq_vars_by_fn: HashMap<String, Vec<EqVar>>,
    current_fn: Option<String>,
    loop_depth: usize,
    /// Enclosing `for` variables, for nested same-name loops (L-A).
    for_vars: Vec<String>,
    /// Return type of the block function being checked (v0.9).
    current_ret: Option<Ty>,
    /// Interned `Ty::Nest` constructor sequences, so two
    /// signatures with the same deep shape share one `Rc` and
    /// Nest-vs-Nest unification can take the pointer-equality
    /// fast path instead of comparing thousands of levels.
    nest_intern: HashMap<Rc<[NestKind]>, Rc<[NestKind]>>,
    /// Occurs-check cache for plain deep types (audit
    /// v2.2.2 sibling; identity fixed v2.2.5; suffix +
    /// var-terminal entries v2.2.6): element-Rc pointer ->
    /// (weak ref proving the allocation is still that same
    /// type, terminal variable of the chain under it, or
    /// None for a concrete chain). A plain chain is linear
    /// containers ending in one terminal (scalar or unbound
    /// variable), so the terminal is the only variable that
    /// can occur in it: a hit answers occurs in O(1) —
    /// found iff terminal == queried var. A var-terminal
    /// entry is valid only while that variable is still
    /// unbound (checked on every hit; bindings are
    /// write-once, so a bound terminal means the chain may
    /// have grown and the entry is re-walked/overwritten).
    /// A concrete entry can never go stale. Every suffix
    /// visited during a walk is cached, not just the
    /// outermost level, so ascending id(a_i) once per level
    /// is O(1) amortized per level instead of O(depth)
    /// each (audit v2.2.5 sibling 2), and var-terminal
    /// chains cache like concrete ones (sibling 1). The
    /// Weak guards against pointer reuse after the cached
    /// type is dropped. Identity is stable because
    /// `try_unify` passes the original type to `occurs`
    /// (clones of a binding's type share the element Rc);
    /// the v2.2.3 version reconstructed `Array(Rc::new(rest))`
    /// per call, so every key was a fresh allocation and the
    /// cache could never hit (audit v2.2.4 warning 5).
    /// Bounded by OCCURS_CACHE_LIMIT entries, cleared when
    /// full.
    occurs_cache: HashMap<usize, (Weak<Ty>, Option<usize>)>,
}

impl Checker {
    fn new(file: &str) -> Self {
        Checker {
            file: file.to_string(),
            vars: Vec::new(),
            sigs: HashMap::new(),
            env: HashMap::new(),
            eq_checks: Vec::new(),
            eq_vars_by_fn: HashMap::new(),
            current_fn: None,
            loop_depth: 0,
            for_vars: Vec::new(),
            current_ret: None,
            nest_intern: HashMap::new(),
            occurs_cache: HashMap::new(),
        }
    }

    fn err(&self, line: usize, column: usize, message: impl Into<String>) -> Diagnostic {
        Diagnostic::new(&self.file, line, column, message)
    }

    /// A fresh, unbound type variable.
    fn fresh_var(&mut self) -> Ty {
        self.vars.push(None);
        Ty::Var(self.vars.len() - 1)
    }

    /// The head of a type after following variable bindings, as
    /// an owned shallow copy: `Array(elem)`/`Map(elem)` keep the
    /// original element `Rc` (O(1) clone), scalars and unbound
    /// variables copy as-is. Every caller only ever inspected
    /// the head (container kind, element type, variable id);
    /// the element itself may still be a bound variable, which
    /// unify/ir_ty/describe already follow. The previous full
    /// resolve rebuilt the whole nested type per call, so
    /// repeated *use* of a deep-typed variable (`yi := x[0]`
    /// 5000 times on a 5000-deep chain) compiled quadratically
    /// (audit v2.1.5 residual: ~13-20s release).
    fn head(&self, ty: &Ty) -> Ty {
        match self.resolve_ref(ty) {
            Ty::Array(elem) => Ty::Array(elem.clone()),
            Ty::Map(elem) => Ty::Map(elem.clone()),
            // Present a Nest as its outermost container, so every
            // caller matching Array/Map (indexing, printing,
            // equality rejection, len, for) sees the same shape
            // as the uncompressed chain. Peeling is O(1).
            Ty::Nest(kinds, offset, leaf) => {
                let inner = Rc::new(peel_nest(kinds.clone(), *offset, leaf.clone()));
                match kinds[*offset] {
                    NestKind::Array => Ty::Array(inner),
                    NestKind::Map => Ty::Map(inner),
                }
            }
            t => t.clone(),
        }
    }

    /// Follow only the head variable bindings, by reference: no
    /// clone of the nested type. Hot paths (ir_ty, occurs,
    /// try_unify, substitute) walk with this; a full `resolve`
    /// clone per nesting level made statement-chained type depth
    /// compile in polynomial time (audit v2.1.2 residual: 800
    /// chained decls ~18s release).
    fn resolve_ref<'s>(&'s self, ty: &'s Ty) -> &'s Ty {
        match ty {
            Ty::Var(i) => match self.vars.get(*i).and_then(|b| b.as_ref()) {
                Some(t) => self.resolve_ref(t),
                None => ty,
            },
            t => t,
        }
    }

    /// The concrete IR type for a checker type, for the HIR nodes.
    /// An unbound variable (or Unknown) becomes `Unknown`.
    /// O(depth), one walk, no intermediate clones.
    fn ir_ty(&self, ty: &Ty) -> IrType {
        self.ir_ty_at(ty, 0)
    }

    /// Depth-capped at 3 container levels: every HIR/IR consumer
    /// (kind proof, header shape, one-level printing, index
    /// element kind) reads at most the top two levels, and the
    /// cap keeps the stored type O(1) however deep the checker
    /// type nests across statements. The innermost capped level
    /// is `Array(Unknown)`/`Map(Unknown)`, which still proves
    /// "counted container children" to shape/kind readers; the
    /// full type lives on in the checker for diagnostics and
    /// print-nesting rejection.
    fn ir_ty_at(&self, ty: &Ty, depth: usize) -> IrType {
        match self.resolve_ref(ty) {
            Ty::Int => IrType::Int,
            Ty::Float => IrType::Float,
            Ty::Str => IrType::Str,
            Ty::Bool => IrType::Bool,
            Ty::Array(elem) if depth < 3 => IrType::Array(Box::new(self.ir_ty_at(elem, depth + 1))),
            Ty::Map(elem) if depth < 3 => IrType::Map(Box::new(self.ir_ty_at(elem, depth + 1))),
            Ty::Array(_) => IrType::Array(Box::new(IrType::Unknown)),
            Ty::Map(_) => IrType::Map(Box::new(IrType::Unknown)),
            // Same capped shape as the uncompressed chain, so
            // diagnostics describe a Nest identically.
            Ty::Nest(kinds, offset, leaf) => {
                let inner = if depth < 3 {
                    let peeled = peel_nest(kinds.clone(), *offset, leaf.clone());
                    self.ir_ty_at(&peeled, depth + 1)
                } else {
                    IrType::Unknown
                };
                match kinds[*offset] {
                    NestKind::Array => IrType::Array(Box::new(inner)),
                    NestKind::Map => IrType::Map(Box::new(inner)),
                }
            }
            Ty::Json => IrType::Json,
            Ty::Unknown | Ty::Var(_) => IrType::Unknown,
        }
    }

    fn describe(&self, ty: &Ty) -> String {
        self.ir_ty(ty).describe()
    }

    /// Does `ty` contain the variable `var` (after resolving)? The
    /// occurs check: binding `var` to a type containing itself
    /// would need an infinite type.
    fn occurs(&mut self, var: usize, ty: &Ty) -> bool {
        // Iterative walk with suffix caching: a plain chain
        // can nest thousands of levels, and a Nest's levels
        // hold no variables at all — only its leaf can
        // contain `var`. Every container level visited is
        // remembered; when the walk reaches the terminal
        // (scalar, unbound variable, or a cached suffix),
        // all visited levels are cached with that terminal.
        // A later check on any of those suffixes — repeated
        // id(deep), or ascending id(a_i) where each level's
        // inner suffix was cached by the previous call —
        // then answers in O(1) instead of re-walking
        // O(depth) (audit v2.2.5 siblings: var-terminal
        // repeated use and each-level-once ascending were
        // both quadratic when only concrete outermost
        // chains were cached).
        let mut visited: Vec<Rc<Ty>> = Vec::new();
        let mut cur = ty.clone();
        let (found, terminal) = loop {
            let next = match self.resolve_ref(&cur) {
                Ty::Var(v) => break (*v == var, Some(*v)),
                Ty::Array(elem) | Ty::Map(elem) => {
                    let ptr = Rc::as_ptr(elem) as usize;
                    if let Some((weak, term)) = self.occurs_cache.get(&ptr) {
                        if weak.upgrade().is_some_and(|live| Rc::ptr_eq(&live, elem)) {
                            match term {
                                // Concrete chain: no variable
                                // occurs in it, ever.
                                None => break (false, None),
                                // Var-terminal chain: the
                                // terminal is the only variable
                                // in it, but only while it is
                                // still unbound — once bound,
                                // the chain may contain more,
                                // so fall through and re-walk
                                // (the insert below overwrites
                                // the stale entry).
                                Some(u) if matches!(self.vars.get(*u), Some(None)) => {
                                    break (*u == var, Some(*u));
                                }
                                Some(_) => {}
                            }
                        }
                    }
                    visited.push(elem.clone());
                    (**elem).clone()
                }
                Ty::Nest(_, _, leaf) => (**leaf).clone(),
                _ => break (false, None),
            };
            cur = next;
        };
        if !visited.is_empty() && visited.len() <= OCCURS_CACHE_LIMIT {
            if self.occurs_cache.len() + visited.len() > OCCURS_CACHE_LIMIT {
                self.occurs_cache.clear();
            }
            for elem in visited {
                let ptr = Rc::as_ptr(&elem) as usize;
                self.occurs_cache
                    .insert(ptr, (Rc::downgrade(&elem), terminal));
            }
        }
        found
    }

    /// Unify two types, binding variables as needed. `Unknown` is
    /// compatible with everything but never binds a variable — an
    /// unknown value carries no information, so it must not erase
    /// information a later unification would provide.
    fn try_unify(&mut self, a: &Ty, b: &Ty) -> Result<(), UnifyFail> {
        // Iterative descent with owned shallow clones (every clone
        // here is O(1): an Rc bump, never a tree rebuild).
        // Resolving both sides into fresh trees first was O(depth)
        // allocation per level and made chained type depth
        // polynomial; recursing per level also spent stack in
        // proportion to depth.
        //
        // A Nest is a run of container levels, so Nest-vs-Nest
        // compares the two constructor sequences at once (O(1)
        // when interning made them the same Rc at the same
        // offset, a slice compare otherwise) and then unifies
        // what is left: the leaves when the runs are equally
        // long, or the longer run's remainder against the other
        // leaf. That remainder case is what keeps depth-mismatch
        // semantics exact — Nest[A,A] of Int against Nest[A] of
        // Var binds the variable to Nest[A] of Int, and against
        // Nest[A] of Int conflicts, exactly as the uncompressed
        // chains would. Nest against a plain Array/Map peels one
        // level from each side per step.
        enum Head {
            Unknown,
            Var(usize),
            Scalar(Ty),
            Container(NestKind, Ty),
            Nest(Rc<[NestKind]>, usize, Rc<Ty>),
        }
        fn head_of(checker: &Checker, ty: &Ty) -> Head {
            match checker.resolve_ref(ty) {
                Ty::Unknown => Head::Unknown,
                Ty::Var(i) => Head::Var(*i),
                Ty::Array(elem) => Head::Container(NestKind::Array, (**elem).clone()),
                Ty::Map(elem) => Head::Container(NestKind::Map, (**elem).clone()),
                Ty::Nest(kinds, offset, leaf) => Head::Nest(kinds.clone(), *offset, leaf.clone()),
                t => Head::Scalar(t.clone()),
            }
        }
        let mut cur_a = a.clone();
        let mut cur_b = b.clone();
        loop {
            match (head_of(self, &cur_a), head_of(self, &cur_b)) {
                (Head::Unknown, _) | (_, Head::Unknown) => return Ok(()),
                // Same variable (possibly reached through a
                // var-to-var binding): already unified. Without
                // this, occurs() sees the variable inside itself.
                (Head::Var(i), Head::Var(j)) if i == j => return Ok(()),
                // Bind the variable to the *original* other
                // type, never a reconstruction of its head:
                // rebuilding `Array(Rc::new(rest))` here minted
                // a fresh element Rc per call, which made the
                // occurs cache key differ every time and the
                // cache dead code (audit v2.2.4 warning 5).
                // The original may itself be a bound variable;
                // binding var-to-var is the same alias every
                // consumer already resolves through.
                (Head::Var(i), _) => {
                    let t = cur_b.clone();
                    if self.occurs(i, &t) {
                        return Err(UnifyFail::Infinite);
                    }
                    self.vars[i] = Some(t);
                    return Ok(());
                }
                (_, Head::Var(i)) => {
                    let t = cur_a.clone();
                    if self.occurs(i, &t) {
                        return Err(UnifyFail::Infinite);
                    }
                    self.vars[i] = Some(t);
                    return Ok(());
                }
                (Head::Container(ka, rest_a), Head::Container(kb, rest_b)) => {
                    if ka != kb {
                        return Err(UnifyFail::Conflict);
                    }
                    cur_a = rest_a;
                    cur_b = rest_b;
                }
                (Head::Nest(kinds_a, off_a, leaf_a), Head::Nest(kinds_b, off_b, leaf_b)) => {
                    let len_a = kinds_a.len() - off_a;
                    let len_b = kinds_b.len() - off_b;
                    if Rc::ptr_eq(&kinds_a, &kinds_b) && off_a == off_b {
                        // Interned identical shape: leaves only.
                        cur_a = (*leaf_a).clone();
                        cur_b = (*leaf_b).clone();
                        continue;
                    }
                    let common = len_a.min(len_b);
                    if kinds_a[off_a..off_a + common] != kinds_b[off_b..off_b + common] {
                        return Err(UnifyFail::Conflict);
                    }
                    if len_a == len_b {
                        cur_a = (*leaf_a).clone();
                        cur_b = (*leaf_b).clone();
                    } else if len_a > len_b {
                        cur_a = Ty::Nest(kinds_a, off_a + common, leaf_a);
                        cur_b = (*leaf_b).clone();
                    } else {
                        cur_a = (*leaf_a).clone();
                        cur_b = Ty::Nest(kinds_b, off_b + common, leaf_b);
                    }
                }
                (Head::Nest(kinds, offset, leaf), Head::Container(kind, rest)) => {
                    if kinds[offset] != kind {
                        return Err(UnifyFail::Conflict);
                    }
                    cur_a = peel_nest(kinds, offset, leaf);
                    cur_b = rest;
                }
                (Head::Container(kind, rest), Head::Nest(kinds, offset, leaf)) => {
                    if kinds[offset] != kind {
                        return Err(UnifyFail::Conflict);
                    }
                    cur_a = rest;
                    cur_b = peel_nest(kinds, offset, leaf);
                }
                (Head::Scalar(x), Head::Scalar(y)) => {
                    // Never derived PartialEq on Ty, which would
                    // deep-compare nested types on a kind mismatch;
                    // scalars carry no payload, so matching the
                    // pair is the whole comparison.
                    return match (x, y) {
                        (Ty::Int, Ty::Int)
                        | (Ty::Float, Ty::Float)
                        | (Ty::Str, Ty::Str)
                        | (Ty::Bool, Ty::Bool)
                        | (Ty::Json, Ty::Json) => Ok(()),
                        _ => Err(UnifyFail::Conflict),
                    };
                }
                // Container (plain or Nest) against a scalar.
                _ => return Err(UnifyFail::Conflict),
            }
        }
    }

    /// `try_unify`, with the caller's message on conflict. An
    /// infinite type gets its own message, because the caller's
    /// "expects X but found Y" would not explain it.
    fn unify_or(
        &mut self,
        a: &Ty,
        b: &Ty,
        line: usize,
        column: usize,
        msg: String,
    ) -> Result<(), Diagnostic> {
        match self.try_unify(a, b) {
            Ok(()) => Ok(()),
            Err(UnifyFail::Conflict) => Err(self.err(line, column, msg)),
            Err(UnifyFail::Infinite) => Err(self.err(
                line,
                column,
                "this would need an infinite type: a value cannot be an array, map or JSON value of itself (reference cycles are impossible by construction; check the recursive call)",
            )),
        }
    }

    /// The conversion hint appended when an integer meets a
    /// float (v3.10, CP5): Grass never mixes them implicitly,
    /// and the diagnostic names the explicit fix instead of
    /// leaving the programmer to guess. Empty for every other
    /// pair, so unrelated type errors stay byte-identical.
    fn mix_hint(&self, a: &Ty, b: &Ty) -> &'static str {
        match (self.head(a), self.head(b)) {
            (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int) => {
                " (Grass does not mix integers and floats; convert with to_float(...) or float_to_int(...))"
            }
            _ => "",
        }
    }

    /// Resolve the operand type of an arithmetic or ordering
    /// operator (v3.10, CP5). Both floats (or one float and an
    /// unpinned variable, which it pins) is a float operation;
    /// both integers likewise. Two unpinned variables default
    /// to integer — the pre-float behaviour, so `fn f(x) =>
    /// x + x` stays an integer function and `f(1.5)` is the
    /// mixing error naming the conversions; write `x + 0.0`
    /// or `to_float(...)` to pin a float. An integer against
    /// a float is that same mixing error. Anything else is
    /// the plain not-a-number error. Returns `is_float`.
    fn numeric_pair(
        &mut self,
        op: BinOp,
        lt: &Ty,
        rt: &Ty,
        line: usize,
        column: usize,
    ) -> Result<bool, Diagnostic> {
        let ld = self.describe(lt);
        let rd = self.describe(rt);
        let pair = (self.head(lt), self.head(rt));
        let is_float = match pair {
            (Ty::Float, Ty::Float) | (Ty::Float, Ty::Var(_)) | (Ty::Var(_), Ty::Float) => true,
            (Ty::Int, Ty::Int)
            | (Ty::Int, Ty::Var(_))
            | (Ty::Var(_), Ty::Int)
            | (Ty::Var(_), Ty::Var(_)) => false,
            (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int) => {
                return Err(self.err(
                    line,
                    column,
                    format!(
                        "'{}' cannot mix an integer and a float (found {} and {}; Grass does not mix integers and floats — convert with to_float(...) or float_to_int(...))",
                        op_str(op),
                        ld,
                        rd
                    ),
                ));
            }
            _ => {
                return Err(self.err(
                    line,
                    column,
                    format!(
                        "'{}' needs two integers or two floats (found {} and {})",
                        op_str(op),
                        ld,
                        rd
                    ),
                ));
            }
        };
        let want = if is_float { Ty::Float } else { Ty::Int };
        // Pin any unpinned side; the concrete side already
        // matches, so this cannot conflict.
        self.unify_or(lt, &want, line, column, String::new())?;
        self.unify_or(rt, &want, line, column, String::new())?;
        Ok(is_float)
    }

    /// Replace quantified variables with fresh copies (instantiation
    /// at a call site). Bound variables resolve first, so a
    /// parameter the body pinned to `Array(Var)` instantiates to
    /// `Array(fresh)` when the element variable is quantified.
    fn substitute(&self, ty: &Ty, map: &HashMap<usize, Ty>) -> Ty {
        // Nothing quantified: the type itself, O(1) shallow
        // clone, however deep it nests.
        if map.is_empty() {
            return ty.clone();
        }
        match self.resolve_ref(ty) {
            Ty::Var(v) => map.get(v).cloned().unwrap_or(Ty::Var(*v)),
            Ty::Array(elem) => Ty::Array(Rc::new(self.substitute(elem, map))),
            Ty::Map(elem) => Ty::Map(Rc::new(self.substitute(elem, map))),
            // The whole point of the compression: substituting
            // into a deep signature touches only the leaf, O(1),
            // however many levels the Nest spans.
            Ty::Nest(kinds, offset, leaf) => {
                Ty::Nest(kinds.clone(), *offset, Rc::new(self.substitute(leaf, map)))
            }
            t => t.clone(),
        }
    }

    /// Instantiate a generalized signature for one call: every
    /// quantified variable gets a fresh copy, so this call's types
    /// are independent of every other call's.
    fn instantiate(&mut self, sig: &FnSig, line: usize, column: usize) -> (Vec<Ty>, Ty) {
        let mut map: HashMap<usize, Ty> = HashMap::new();
        for v in &sig.quantified {
            let fresh = self.fresh_var();
            map.insert(*v, fresh);
        }
        for (v, op, eq_line, eq_column, eq_file) in &sig.eq_vars {
            if let Some(fresh) = map.get(v) {
                // Audit L-F: point at the comparison operator in
                // the body, not at this call site.
                let _ = (line, column);
                self.eq_checks.push((
                    fresh.clone(),
                    *eq_line,
                    *eq_column,
                    op.clone(),
                    eq_file.clone(),
                ));
            }
        }
        let params = sig
            .params
            .iter()
            .map(|p| self.substitute(p, &map))
            .collect();
        let ret = self.substitute(&sig.ret, &map);
        (params, ret)
    }

    /// Generalize a function after its mutually-recursive group has
    /// been checked: the variables in its signature that nothing
    /// pinned down become quantified, to be freshened at each call.
    /// Compress a signature type that nests at least
    /// NEST_THRESHOLD container levels into one `Ty::Nest`, so
    /// instantiating it at every call is O(1) instead of
    /// rebuilding the nested tree (the polymorphic
    /// deep-signature quadratic). The walk follows variable
    /// bindings and flattens plain Array/Map levels and any
    /// existing Nest runs into one constructor sequence ending
    /// at the non-container leaf; bound variables along the way
    /// are stable (a bound variable never rebinds), so the
    /// flattened form denotes exactly the same type. Shallower
    /// types are returned untouched, keeping every existing
    /// shallow-polymorphism path byte-for-byte the same.
    /// Sequences are interned: identical deep shapes from
    /// different functions share one `Rc`.
    fn normalize_deep(&mut self, ty: &Ty) -> Ty {
        enum Step {
            Level(NestKind, Ty),
            Run(Rc<[NestKind]>, usize, Ty),
            Leaf(Ty),
        }
        let mut kinds: Vec<NestKind> = Vec::new();
        let mut cur = ty.clone();
        let leaf = loop {
            let step = match self.resolve_ref(&cur) {
                Ty::Array(elem) => Step::Level(NestKind::Array, (**elem).clone()),
                Ty::Map(elem) => Step::Level(NestKind::Map, (**elem).clone()),
                Ty::Nest(kinds, offset, leaf) => {
                    Step::Run(kinds.clone(), *offset, (**leaf).clone())
                }
                t => Step::Leaf(t.clone()),
            };
            match step {
                Step::Level(kind, next) => {
                    kinds.push(kind);
                    cur = next;
                }
                Step::Run(run, offset, next) => {
                    kinds.extend_from_slice(&run[offset..]);
                    cur = next;
                }
                Step::Leaf(leaf) => break leaf,
            }
        };
        if kinds.len() < NEST_THRESHOLD {
            return ty.clone();
        }
        let kinds: Rc<[NestKind]> = match self.nest_intern.get(kinds.as_slice()) {
            Some(existing) => existing.clone(),
            None => {
                let rc: Rc<[NestKind]> = Rc::from(kinds.into_boxed_slice());
                self.nest_intern.insert(rc.clone(), rc.clone());
                rc
            }
        };
        Ty::Nest(kinds, 0, Rc::new(leaf))
    }

    fn generalize(&mut self, name: &str) {
        let mut sig = self
            .sigs
            .get(name)
            .expect("signatures exist for every function")
            .clone();
        // Compress deep signature types before collecting
        // quantified variables: the leaf variable is the same
        // either way, and every later instantiation is O(1).
        // The vars table itself is untouched, so other
        // signatures in the group that still reference these
        // variables resolve exactly as before.
        let params: Vec<Ty> = sig.params.iter().map(|p| self.normalize_deep(p)).collect();
        sig.params = params;
        let ret = sig.ret.clone();
        sig.ret = self.normalize_deep(&ret);
        let mut quantified: Vec<usize> = Vec::new();
        for ty in sig.params.iter().chain(std::iter::once(&sig.ret)) {
            collect_unbound_vars(&self.vars, ty, &mut quantified);
        }
        let mut eq_vars: Vec<EqVar> = self
            .eq_vars_by_fn
            .get(name)
            .map(|vars| {
                vars.iter()
                    .filter(|(v, _, _, _, _)| quantified.contains(v))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        // Constraints inherited through a call in the body
        // (`fn wrap(x) => eq(x, x)`): the pending check's variable
        // resolved to one of this function's quantified variables,
        // so the constraint becomes this function's too.
        for (ty, eq_line, eq_column, op, eq_file) in &self.eq_checks {
            if let Ty::Var(v) = self.head(ty) {
                if quantified.contains(&v) && !eq_vars.iter().any(|(e, _, _, _, _)| *e == v) {
                    eq_vars.push((v, op.clone(), *eq_line, *eq_column, eq_file.clone()));
                }
            }
        }
        let target = self
            .sigs
            .get_mut(name)
            .expect("signatures exist for every function");
        target.params = sig.params;
        target.ret = sig.ret;
        target.quantified = quantified;
        target.eq_vars = eq_vars;
        target.generalized = true;
    }

    /// Check an expression, returning its HIR form and its type.
    fn check_expr(&mut self, expr: &Expr) -> Result<(HirExpr, Ty), Diagnostic> {
        match expr {
            Expr::IntLit { value, .. } => Ok((HirExpr::Int(*value), Ty::Int)),
            Expr::FloatLit { value, .. } => Ok((HirExpr::Float(*value), Ty::Float)),
            Expr::StrLit { value, .. } => Ok((HirExpr::Str(value.clone()), Ty::Str)),
            Expr::BoolLit { value, .. } => Ok((HirExpr::Bool(*value), Ty::Bool)),
            Expr::Var { name, line, column } => match self.env.get(name) {
                Some((_, _, false)) => Err(self.err(
                    *line,
                    *column,
                    format!(
                        "variable '{}' may not be initialized here (it is declared inside a branch or loop that may not run; declare it before the branch instead)",
                        name
                    ),
                )),
                Some((ty, _, _)) => Ok((
                    HirExpr::Var {
                        name: name.clone(),
                        ty: self.ir_ty(ty),
                    },
                    ty.clone(),
                )),
                None => Err(self.err(
                    *line,
                    *column,
                    format!(
                        "variable '{}' is not declared (declare it first with '{} := ...' or 'let {} = ...')",
                        name, name, name
                    ),
                )),
            },
            Expr::Unary { op, expr, line, column } => {
                let (value, ty) = self.check_expr(expr)?;
                match op {
                    UnaryOp::Neg => {
                        // Integer or float negation (v3.10, CP5);
                        // an unpinned operand defaults to integer,
                        // like arithmetic (see `numeric_pair`).
                        let is_float = match self.head(&ty) {
                            Ty::Float => true,
                            Ty::Int => false,
                            Ty::Var(_) => {
                                self.unify_or(&ty, &Ty::Int, *line, *column, String::new())?;
                                false
                            }
                            _ => {
                                let desc = self.describe(&ty);
                                return Err(self.err(
                                    *line,
                                    *column,
                                    format!(
                                        "cannot negate {} (only an integer or a float can be negated with '-')",
                                        desc
                                    ),
                                ));
                            }
                        };
                        let result = if is_float { Ty::Float } else { Ty::Int };
                        Ok((
                            HirExpr::Neg {
                                value: Box::new(value),
                                is_float,
                            },
                            result,
                        ))
                    }
                }
            }
            Expr::Binary {
                op, left, right, line, column,
            } => {
                let (l, lt) = self.check_expr(left)?;
                let (r, rt) = self.check_expr(right)?;
                let hir_op = match op {
                    BinOp::Add => HirBinOp::Add,
                    BinOp::Sub => HirBinOp::Sub,
                    BinOp::Mul => HirBinOp::Mul,
                    BinOp::Div => HirBinOp::Div,
                    BinOp::Mod => HirBinOp::Mod,
                    BinOp::Eq => HirBinOp::Eq,
                    BinOp::Ne => HirBinOp::Ne,
                    BinOp::Lt => HirBinOp::Lt,
                    BinOp::Le => HirBinOp::Le,
                    BinOp::Gt => HirBinOp::Gt,
                    BinOp::Ge => HirBinOp::Ge,
                    BinOp::And => HirBinOp::And,
                    BinOp::Or => HirBinOp::Or,
                };
                match op {
                    // Arithmetic: two integers or two floats,
                    // never mixed (v3.10, CP5).
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                        let is_float = self.numeric_pair(*op, &lt, &rt, *line, *column)?;
                        let (ir_ty, ty) = if is_float {
                            (IrType::Float, Ty::Float)
                        } else {
                            (IrType::Int, Ty::Int)
                        };
                        Ok((
                            HirExpr::Bin {
                                op: hir_op,
                                left: Box::new(l),
                                right: Box::new(r),
                                ty: ir_ty,
                                is_float,
                            },
                            ty,
                        ))
                    }
                    // Equality needs the same type on both sides.
                    // Float equality is IEEE (v3.10, CP5): NaN is
                    // unequal to everything, -0.0 == 0.0. An
                    // integer against a float is the mixing
                    // error, naming the conversions.
                    BinOp::Eq | BinOp::Ne => {
                        let ld = self.describe(&lt);
                        let rd = self.describe(&rt);
                        if matches!(
                            (self.head(&lt), self.head(&rt)),
                            (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int)
                        ) {
                            return Err(self.err(
                                *line,
                                *column,
                                format!(
                                    "'{}' cannot mix an integer and a float (found {} and {}; Grass does not mix integers and floats — convert with to_float(...) or float_to_int(...))",
                                    op_str(*op),
                                    ld,
                                    rd
                                ),
                            ));
                        }
                        self.unify_or(
                            &lt,
                            &rt,
                            *line,
                            *column,
                            format!(
                                "'{}' needs the same type on both sides (found {} and {})",
                                op_str(*op),
                                ld,
                                rd
                            ),
                        )?;
                        match self.head(&lt) {
                            Ty::Str => {
                                // v3.3: string equality is exact byte
                                // equality (strings are NUL-free), lowered
                                // to the runtime helper. `!=` is
                                // `(a == b) == false`, reusing bool Eq.
                                let eq = HirExpr::SysBuiltin {
                                    op: SysOp::StrEq,
                                    args: vec![l, r],
                                    ty: IrType::Bool,
                                };
                                let hir = if matches!(op, BinOp::Ne) {
                                    HirExpr::Bin {
                                        op: HirBinOp::Eq,
                                        left: Box::new(eq),
                                        right: Box::new(HirExpr::Bool(false)),
                                        ty: IrType::Bool,
                                        is_float: false,
                                    }
                                } else {
                                    eq
                                };
                                return Ok((hir, Ty::Bool));
                            }
                            Ty::Array(_) => {
                                return Err(self.err(
                                    *line,
                                    *column,
                                    format!(
                                        "cannot compare arrays with '{}' (compare elements or lengths instead)",
                                        op_str(*op)
                                    ),
                                ));
                            }
                            Ty::Map(_) => {
                                return Err(self.err(
                                    *line,
                                    *column,
                                    format!(
                                        "cannot compare maps with '{}' (compare values or lengths instead)",
                                        op_str(*op)
                                    ),
                                ));
                            }
                            Ty::Json => {
                                return Err(self.err(
                                    *line,
                                    *column,
                                    format!(
                                        "cannot compare JSON values with '{}' (extract with json_as_int/json_as_float/json_as_string/json_as_bool, or compare json_stringify output lengths)",
                                        op_str(*op)
                                    ),
                                ));
                            }
                            Ty::Var(v) => {
                                // Not pinned yet: it may still
                                // become a string, array, map or
                                // float at a call site (a float
                                // needs IEEE equality, which the
                                // polymorphic word compare is not).
                                // Record the constraint
                                // (audit H1) instead of accepting.
                                self.eq_checks.push((
                                    Ty::Var(v),
                                    *line,
                                    *column,
                                    op_str(*op).to_string(),
                                    self.file.clone(),
                                ));
                                if let Some(current) = &self.current_fn {
                                    self.eq_vars_by_fn
                                        .entry(current.clone())
                                        .or_default()
                                        .push((v, op_str(*op).to_string(), *line, *column, self.file.clone()));
                                }
                            }
                            _ => {}
                        }
                        let is_float = matches!(self.head(&lt), Ty::Float);
                        Ok((
                            HirExpr::Bin {
                                op: hir_op,
                                left: Box::new(l),
                                right: Box::new(r),
                                ty: IrType::Bool,
                                is_float,
                            },
                            Ty::Bool,
                        ))
                    }
                    // Logical operators need booleans (v0.8).
                    BinOp::And | BinOp::Or => {
                        let ld = self.describe(&lt);
                        let rd = self.describe(&rt);
                        let msg = format!(
                            "'{}' needs true/false on both sides (found {} and {})",
                            op_str(*op),
                            ld,
                            rd
                        );
                        self.unify_or(&lt, &Ty::Bool, *line, *column, msg.clone())?;
                        self.unify_or(&rt, &Ty::Bool, *line, *column, msg)?;
                        Ok((
                            HirExpr::Bin {
                                op: hir_op,
                                left: Box::new(l),
                                right: Box::new(r),
                                ty: IrType::Bool,
                                is_float: false,
                            },
                            Ty::Bool,
                        ))
                    }
                    // Ordering: two integers or two floats,
                    // never mixed (v3.10, CP5). Float ordering
                    // is IEEE: every NaN comparison is false.
                    BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        let is_float = self.numeric_pair(*op, &lt, &rt, *line, *column)?;
                        Ok((
                            HirExpr::Bin {
                                op: hir_op,
                                left: Box::new(l),
                                right: Box::new(r),
                                ty: IrType::Bool,
                                is_float,
                            },
                            Ty::Bool,
                        ))
                    }
                }
            }
            Expr::If {
                cond,
                then_expr,
                else_expr,
                line,
                column,
            } => {
                let (cond_hir, cond_ty) = self.check_expr(cond)?;
                let cond_desc = self.describe(&cond_ty);
                self.unify_or(
                    &cond_ty,
                    &Ty::Bool,
                    *line,
                    *column,
                    format!("'if' needs a true/false condition (found {})", cond_desc),
                )?;
                let (then_hir, then_ty) = self.check_expr(then_expr)?;
                let (else_hir, else_ty) = self.check_expr(else_expr)?;
                let td = self.describe(&then_ty);
                let ed = self.describe(&else_ty);
                let hint = self.mix_hint(&then_ty, &else_ty);
                self.unify_or(
                    &then_ty,
                    &else_ty,
                    *line,
                    *column,
                    format!(
                        "the two sides of 'if' must have the same type (found {} and {}){}",
                        td, ed, hint
                    ),
                )?;
                let result_ty = self.head(&then_ty);
                Ok((
                    HirExpr::If {
                        cond: Box::new(cond_hir),
                        then_expr: Box::new(then_hir),
                        else_expr: Box::new(else_hir),
                        ty: self.ir_ty(&result_ty),
                    },
                    result_ty,
                ))
            }
            Expr::QualifiedCall {
                alias,
                member,
                line,
                column,
                ..
            } => Err(self.err(
                *line,
                *column,
                format!(
                    "'{}.{}' cannot be resolved: '{}' is not a module alias in this file (add 'import \"...\" as {}' at the top of the file, or call a function defined here directly)",
                    alias, member, alias, alias
                ),
            )),
            Expr::Call {
                name,
                label,
                args,
                line,
                column,
            } => {
                let shown = display_call_name(name, label);
                if name == "main" {
                    return Err(self.err(
                        *line,
                        *column,
                        "'main' cannot be called (it is the entry point, not a function)",
                    ));
                }
                let sig = match self.sigs.get(name) {
                    Some(s) => s.clone(),
                    None => {
                        return Err(self.err(
                            *line,
                            *column,
                            format!(
                                "function '{}' is not defined (define it with 'fn {}(...) => ...')",
                                shown, shown
                            ),
                        ))
                    }
                };
                if args.len() != sig.params.len() {
                    return Err(self.err(
                        *line,
                        *column,
                        format!(
                            "function '{}' expects {} argument{} but got {}",
                            shown,
                            sig.params.len(),
                            if sig.params.len() == 1 { "" } else { "s" },
                            args.len()
                        ),
                    ));
                }
                let mut hir_args = Vec::new();
                let mut arg_tys = Vec::new();
                for arg in args.iter() {
                    let (hir_arg, arg_ty) = self.check_expr(arg)?;
                    hir_args.push(hir_arg);
                    arg_tys.push(arg_ty);
                }
                // A generalized callee is instantiated: its quantified
                // variables get fresh copies, so `id(42)` is a number
                // and `id("hi")` is a string — same function, different
                // call, different (correct) type — while a parameter
                // the body pinned down must match (`square("a")` is
                // refused). A callee in the same mutually-recursive
                // group is not generalized yet: unify with its
                // signature directly, so constraints flow both ways
                // and a caller's variables are pinned by what the
                // callee's body demands. (Before v0.5, calls never
                // bound the callee's variables, which let
                // `fn f(x) => g(x)` + `fn g(y) => y * 2` accept
                // `f("hi")`.)
                let (param_tys, ret_ty) = if sig.generalized {
                    self.instantiate(&sig, *line, *column)
                } else {
                    (sig.params.clone(), sig.ret.clone())
                };
                for (arg_ty, param_ty) in arg_tys.iter().zip(param_tys.iter()) {
                    let ad = self.describe(arg_ty);
                    let pd = self.describe(param_ty);
                    let hint = self.mix_hint(arg_ty, param_ty);
                    self.unify_or(
                        arg_ty,
                        param_ty,
                        *line,
                        *column,
                        format!(
                            "argument to '{}' is {} but the function expects {}{}",
                            shown, ad, pd, hint
                        ),
                    )?;
                }
                Ok((
                    HirExpr::Call {
                        name: name.clone(),
                        args: hir_args,
                        ty: self.ir_ty(&ret_ty),
                    },
                    ret_ty,
                ))
            }
            Expr::ArrayLit { elems, .. } => {
                let mut hir_elems = Vec::new();
                let mut elem_ty: Option<Ty> = None;
                for elem in elems {
                    let (hir_elem, ty) = self.check_expr(elem)?;
                    match &elem_ty {
                        None => elem_ty = Some(ty),
                        Some(expected) => {
                            let ed = self.describe(expected);
                            let ad = self.describe(&ty);
                            let hint = self.mix_hint(expected, &ty);
                            let (el, ec) = expr_span(elem);
                            self.unify_or(
                                &ty,
                                expected,
                                el,
                                ec,
                                format!(
                                    "array elements must all have the same type (found {} and {}){}",
                                    ed, ad, hint
                                ),
                            )?;
                        }
                    }
                    hir_elems.push(hir_elem);
                }
                // An empty array's element type is a fresh variable:
                // how the array is used pins it down.
                let elem_ty = match elem_ty {
                    Some(t) => t,
                    None => self.fresh_var(),
                };
                let arr_ty = Ty::Array(Rc::new(elem_ty));
                Ok((
                    HirExpr::ArrayLit {
                        elems: hir_elems,
                        ty: self.ir_ty(&arr_ty),
                    },
                    arr_ty,
                ))
            }
            Expr::Index {
                array,
                index,
                line,
                column,
            } => {
                let (hir_array, array_ty) = self.check_expr(array)?;
                let (hir_index, index_ty) = self.check_expr(index)?;
                // The container/index pair decides: array+number or
                // map+string. An unproven container is pinned by a
                // proven index (`m["a"]` makes `m` a map, `a[0]`
                // makes `a` an array); when neither side is proven
                // (`fn get(c, k) => c[k]`) it pins to array+number,
                // the pre-map behaviour — write `m["a"]`, `has` or
                // `del` to pin a map. Documented limitation.
                let (elem_ty, is_map) = match self.head(&array_ty) {
                    Ty::Array(elem) => {
                        let id = self.describe(&index_ty);
                        self.unify_or(
                            &index_ty,
                            &Ty::Int,
                            *line,
                            *column,
                            format!("an array index must be an integer (found {}){}", id, if matches!(self.head(&index_ty), Ty::Float) { " (convert with float_to_int(...))" } else { "" }),
                        )?;
                        ((*elem).clone(), false)
                    }
                    Ty::Map(elem) => {
                        let id = self.describe(&index_ty);
                        self.unify_or(
                            &index_ty,
                            &Ty::Str,
                            *line,
                            *column,
                            format!("a map key must be a string (found {})", id),
                        )?;
                        ((*elem).clone(), true)
                    }
                    Ty::Var(v) => {
                        let elem = self.fresh_var();
                        if matches!(self.head(&index_ty), Ty::Str) {
                            self.vars[v] = Some(Ty::Map(Rc::new(elem.clone())));
                            (elem, true)
                        } else {
                            let id = self.describe(&index_ty);
                            self.unify_or(
                                &index_ty,
                                &Ty::Int,
                                *line,
                                *column,
                                format!("an array index must be an integer (found {}){}", id, if matches!(self.head(&index_ty), Ty::Float) { " (convert with float_to_int(...))" } else { "" }),
                            )?;
                            self.vars[v] = Some(Ty::Array(Rc::new(elem.clone())));
                            (elem, false)
                        }
                    }
                    Ty::Json => {
                        return Err(self.err(
                            *line,
                            *column,
                            "cannot index a JSON value with '[...]' (use json_get(v, \"key\") for objects or json_at(v, i) for arrays)",
                        ));
                    }
                    Ty::Str => {
                        return Err(self.err(
                            *line,
                            *column,
                            "cannot index a string (strings are whole values; len(s) gives the length)",
                        ));
                    }
                    Ty::Unknown => {
                        return Err(self.err(
                            *line,
                            *column,
                            "cannot index a value of unknown type (nothing pinned its type down)",
                        ));
                    }
                    other => {
                        return Err(self.err(
                            *line,
                            *column,
                            format!(
                                "cannot index {} (only arrays and maps can be indexed with '[...]')",
                                self.describe(&other)
                            ),
                        ));
                    }
                };
                Ok((
                    HirExpr::Index {
                        array: Box::new(hir_array),
                        index: Box::new(hir_index),
                        ty: self.ir_ty(&elem_ty),
                        is_map,
                    },
                    elem_ty,
                ))
            }
            Expr::Push { array, value, line, column } => {
                let (hir_array, array_ty) = self.check_expr(array)?;
                let (hir_value, value_ty) = self.check_expr(value)?;
                let elem = self.fresh_var();
                let ad = self.describe(&array_ty);
                self.unify_or(
                    &array_ty,
                    &Ty::Array(Rc::new(elem.clone())),
                    *line,
                    *column,
                    format!("push(...) needs an array first (found {})", ad),
                )?;
                let ed = self.describe(&elem);
                let vd = self.describe(&value_ty);
                let hint = self.mix_hint(&value_ty, &elem);
                self.unify_or(
                    &value_ty,
                    &elem,
                    *line,
                    *column,
                    format!("push(...) value is {} but the array holds {}{}", vd, ed, hint),
                )?;
                let result_ty = Ty::Array(Rc::new(elem));
                Ok((
                    HirExpr::Push {
                        array: Box::new(hir_array),
                        value: Box::new(hir_value),
                        ty: self.ir_ty(&self.head(&result_ty)),
                    },
                    result_ty,
                ))
            }
            Expr::Clone { value, line, column } => {
                let (hir_value, ty) = self.check_expr(value)?;
                match self.head(&ty) {
                    Ty::Array(_) | Ty::Map(_) | Ty::Json | Ty::Var(_) => {}
                    Ty::Unknown => {
                        return Err(self.err(
                            *line,
                            *column,
                            "clone(...) needs an array, a map or a JSON value (found a value of unknown type)",
                        ));
                    }
                    other => {
                        return Err(self.err(
                            *line,
                            *column,
                            format!(
                                "clone(...) needs an array, a map or a JSON value (found {}; numbers, strings and bools already copy freely)",
                                self.describe(&other)
                            ),
                        ));
                    }
                }
                Ok((
                    HirExpr::Clone {
                        value: Box::new(hir_value),
                        ty: self.ir_ty(&self.head(&ty)),
                    },
                    ty,
                ))
            }
            Expr::Len { value, line, column } => {
                let (hir_value, ty) = self.check_expr(value)?;
                let is_string = match self.head(&ty) {
                    Ty::Array(_) | Ty::Map(_) => false,
                    Ty::Json => {
                        return Err(self.err(
                            *line,
                            *column,
                            "len(...) does not measure a JSON value (use json_len(v) for a JSON array or object)",
                        ));
                    }
                    Ty::Str => true,
                    Ty::Var(v) => {
                        // Not pinned down yet: `len` treats the value
                        // as an array. (`len` of a value already
                        // known to be a string or a map still gives
                        // its length; only the unproven case pins,
                        // because inference has no union types.)
                        let elem = self.fresh_var();
                        self.vars[v] = Some(Ty::Array(Rc::new(elem)));
                        false
                    }
                    Ty::Unknown => {
                        return Err(self.err(
                            *line,
                            *column,
                            "len(...) needs an array, a map or a string (found a value of unknown type)",
                        ));
                    }
                    other => {
                        return Err(self.err(
                            *line,
                            *column,
                            format!(
                                "len(...) needs an array, a map or a string (found {})",
                                self.describe(&other)
                            ),
                        ));
                    }
                };
                Ok((
                    HirExpr::Len {
                        value: Box::new(hir_value),
                        is_string,
                    },
                    Ty::Int,
                ))
            }
            Expr::MapLit { entries, .. } => {
                let mut hir_entries = Vec::new();
                let mut elem_ty: Option<Ty> = None;
                for (key, value) in entries {
                    let (hir_key, key_ty) = self.check_expr(key)?;
                    let kd = self.describe(&key_ty);
                    let (kl, kc) = expr_span(key);
                    self.unify_or(
                        &key_ty,
                        &Ty::Str,
                        kl,
                        kc,
                        format!("map keys must be strings (found {})", kd),
                    )?;
                    let (hir_value, ty) = self.check_expr(value)?;
                    match &elem_ty {
                        None => elem_ty = Some(ty),
                        Some(expected) => {
                            let ed = self.describe(expected);
                            let ad = self.describe(&ty);
                            let hint = self.mix_hint(expected, &ty);
                            let (vl, vc) = expr_span(value);
                            self.unify_or(
                                &ty,
                                expected,
                                vl,
                                vc,
                                format!(
                                    "map values must all have the same type (found {} and {}; Grass maps are homogeneous — use json_parse for mixed JSON values){}",
                                    ed, ad, hint
                                ),
                            )?;
                        }
                    }
                    hir_entries.push((hir_key, hir_value));
                }
                // An empty map's value type is a fresh variable:
                // how the map is used pins it down, like `[]`.
                let elem_ty = match elem_ty {
                    Some(t) => t,
                    None => self.fresh_var(),
                };
                let map_ty = Ty::Map(Rc::new(elem_ty));
                Ok((
                    HirExpr::MapLit {
                        entries: hir_entries,
                        ty: self.ir_ty(&map_ty),
                    },
                    map_ty,
                ))
            }
            Expr::Has { map, key, line, column } => {
                let (hir_map, hir_key) =
                    self.check_map_builtin("has", map, key, *line, *column)?;
                Ok((
                    HirExpr::Has {
                        map: Box::new(hir_map),
                        key: Box::new(hir_key),
                    },
                    Ty::Bool,
                ))
            }
            Expr::Del { map, key, line, column } => {
                // Deleting mutates the map in place, so deleting
                // through an immutable variable is refused, exactly
                // like index-assigning one. (Through an alias or a
                // temporary it is allowed — immutability is about
                // the binding, as with arrays.)
                if let Expr::Var { name, .. } = &**map {
                    if let Some((_, false, _)) = self.env.get(name) {
                        return Err(self.err(
                            *line,
                            *column,
                            format!(
                                "cannot delete from '{}': '{}' is immutable (declared with 'let'; use '{} := {{...}}' or 'let mut {} = {{...}}' to make it mutable)",
                                name, name, name, name
                            ),
                        ));
                    }
                }
                let (hir_map, hir_key) =
                    self.check_map_builtin("del", map, key, *line, *column)?;
                Ok((
                    HirExpr::Del {
                        map: Box::new(hir_map),
                        key: Box::new(hir_key),
                    },
                    Ty::Bool,
                ))
            }
            Expr::JsonBuiltin { op, args, line, column } => {
                // (expected arg types, result type) per op. An
                // unproven argument is pinned by unification, like
                // has/del pin a map: `fn f(v) => json_as_int(v)`
                // makes v a JSON value at every call.
                let (expected, result): (&[Ty], Ty) = match op {
                    JsonOp::Parse => (&[Ty::Str], Ty::Json),
                    JsonOp::Stringify
                    | JsonOp::Kind
                    | JsonOp::AsString
                    | JsonOp::ErrorMessage => (&[Ty::Json], Ty::Str),
                    JsonOp::Get | JsonOp::At => {
                        if matches!(op, JsonOp::Get) {
                            (&[Ty::Json, Ty::Str], Ty::Json)
                        } else {
                            (&[Ty::Json, Ty::Int], Ty::Json)
                        }
                    }
                    JsonOp::Len | JsonOp::AsInt => (&[Ty::Json], Ty::Int),
                    JsonOp::AsFloat => (&[Ty::Json], Ty::Float),
                    JsonOp::Has => (&[Ty::Json, Ty::Str], Ty::Bool),
                    JsonOp::AsBool | JsonOp::IsNull | JsonOp::IsError => {
                        (&[Ty::Json], Ty::Bool)
                    }
                    JsonOp::WithContext | JsonOp::ExpectOk => {
                        (&[Ty::Json, Ty::Str], Ty::Json)
                    }
                    JsonOp::Obj | JsonOp::Arr | JsonOp::Null => (&[], Ty::Json),
                    JsonOp::FromString => (&[Ty::Str], Ty::Json),
                    JsonOp::FromInt => (&[Ty::Int], Ty::Json),
                    JsonOp::FromFloat => (&[Ty::Float], Ty::Json),
                    JsonOp::FromBool => (&[Ty::Bool], Ty::Json),
                    JsonOp::Push => (&[Ty::Json, Ty::Json], Ty::Json),
                    JsonOp::Del => (&[Ty::Json, Ty::Str], Ty::Json),
                    JsonOp::Set => (&[Ty::Json, Ty::Str, Ty::Json], Ty::Json),
                };
                let mut hir_args = Vec::new();
                for (i, (arg, want)) in args.iter().zip(expected.iter()).enumerate() {
                    let (hir_arg, arg_ty) = self.check_expr(arg)?;
                    let ad = self.describe(&arg_ty);
                    let wd = self.describe(want);
                    // CP1 ops name the argument that is wrong:
                    // the JSON value first, the context string
                    // second (v3.6).
                    let message = match (op, i) {
                        (JsonOp::WithContext | JsonOp::ExpectOk, 0) => format!(
                            "{}(...) needs a JSON value first (found {})",
                            op.name(),
                            ad
                        ),
                        (JsonOp::WithContext | JsonOp::ExpectOk, _) => format!(
                            "{}(...) second argument (context) must be a string (found {})",
                            op.name(),
                            ad
                        ),
                        // CP2 construction: name the argument
                        // and the fix (wrap scalars with
                        // json_from_* / json_null).
                        (JsonOp::Set, 0) => format!(
                            "json_set(...) first argument (object) must be a JSON value (found {}; build one with json_obj() or json_parse(...))",
                            ad
                        ),
                        (JsonOp::Set, 1) => format!(
                            "json_set(...) second argument (key) must be a string (found {})",
                            ad
                        ),
                        (JsonOp::Set, _) => format!(
                            "json_set(...) third argument (value) must be a JSON value (found {}; wrap a string/integer/float/bool with json_from_string(...)/json_from_int(...)/json_from_float(...)/json_from_bool(...), or use json_null()/json_obj()/json_arr())",
                            ad
                        ),
                        (JsonOp::Push, 0) => format!(
                            "json_push(...) first argument (array) must be a JSON value (found {}; build one with json_arr() or json_parse(...))",
                            ad
                        ),
                        (JsonOp::Push, _) => format!(
                            "json_push(...) second argument (value) must be a JSON value (found {}; wrap a string/integer/float/bool with json_from_string(...)/json_from_int(...)/json_from_float(...)/json_from_bool(...), or use json_null()/json_obj()/json_arr())",
                            ad
                        ),
                        (JsonOp::Del, 0) => format!(
                            "json_del(...) first argument (object) must be a JSON value (found {}; build one with json_obj() or json_parse(...))",
                            ad
                        ),
                        (JsonOp::Del, _) => format!(
                            "json_del(...) second argument (key) must be a string (found {})",
                            ad
                        ),
                        (JsonOp::FromString, _) => format!(
                            "json_from_string(...) argument must be a string (found {}; use json_from_int(...)/json_from_bool(...)/json_null() for other JSON kinds)",
                            ad
                        ),
                        (JsonOp::FromInt, _) => format!(
                            "json_from_int(...) argument must be an integer (found {}; use json_from_float(...) for a float, json_from_string(...)/json_from_bool(...)/json_null() for other JSON kinds)",
                            ad
                        ),
                        (JsonOp::FromFloat, _) => format!(
                            "json_from_float(...) argument must be a float (found {}; use json_from_int(...) for an integer, or to_float(...) to convert first)",
                            ad
                        ),
                        (JsonOp::FromBool, _) => format!(
                            "json_from_bool(...) argument must be a bool (found {}; use json_from_string(...)/json_from_int(...)/json_null() for other JSON kinds)",
                            ad
                        ),
                        _ => format!("{}(...) needs {} (found {})", op.name(), wd, ad),
                    };
                    self.unify_or(&arg_ty, want, *line, *column, message)?;
                    hir_args.push(hir_arg);
                }
                Ok((
                    HirExpr::JsonBuiltin {
                        op: *op,
                        args: hir_args,
                        ty: self.ir_ty(&result),
                    },
                    result,
                ))
            }
            Expr::HttpBuiltin { op, args, line, column } => {
                // URL (and POST body) are strings; the _h forms
                // take a headers map of strings last. The result
                // is always a JSON value, so it mixes with
                // nothing implicitly, exactly like json_parse's
                // result.
                let headers = Ty::Map(Rc::new(Ty::Str));
                let expected: Vec<Ty> = match op {
                    HttpOp::Get => vec![Ty::Str],
                    HttpOp::PostJson => vec![Ty::Str, Ty::Str],
                    HttpOp::GetH => vec![Ty::Str, headers],
                    HttpOp::PostJsonH => vec![Ty::Str, Ty::Str, headers],
                };
                let mut hir_args = Vec::new();
                for (arg, want) in args.iter().zip(expected.iter()) {
                    let (hir_arg, arg_ty) = self.check_expr(arg)?;
                    let ad = self.describe(&arg_ty);
                    let wd = self.describe(want);
                    // Name the headers limit plainly: a map of
                    // non-strings is the likely mistake.
                    let want_desc = if matches!(want, Ty::Map(_)) {
                        "a map of strings".to_string()
                    } else {
                        wd
                    };
                    self.unify_or(
                        &arg_ty,
                        want,
                        *line,
                        *column,
                        format!(
                            "{}(...) needs {} (found {})",
                            op.name(),
                            want_desc,
                            ad
                        ),
                    )?;
                    hir_args.push(hir_arg);
                }
                Ok((
                    HirExpr::HttpBuiltin {
                        op: *op,
                        args: hir_args,
                        ty: self.ir_ty(&Ty::Json),
                    },
                    Ty::Json,
                ))
            }
            Expr::SysBuiltin { op, args, line, column } => {
                // abs/min/max (v1.2): same-type numeric, int or
                // float, result is that type. Mixing is the
                // usual compile error naming the conversion.
                if matches!(op, SysOp::Abs | SysOp::Min | SysOp::Max) {
                    let mut hir_args = Vec::new();
                    let mut result: Option<Ty> = None;
                    for arg in args {
                        let (hir_arg, arg_ty) = self.check_expr(arg)?;
                        match &result {
                            None => {
                                let resolved = self.resolve_ref(&arg_ty).clone();
                                if !matches!(resolved, Ty::Int | Ty::Float) {
                                    // Pin an unproven argument to
                                    // int; reject proven non-numeric.
                                    if matches!(resolved, Ty::Var(_)) {
                                        self.unify_or(
                                            &arg_ty,
                                            &Ty::Int,
                                            *line,
                                            *column,
                                            format!(
                                                "{}(...) needs a number",
                                                op.name()
                                            ),
                                        )?;
                                        result = Some(Ty::Int);
                                    } else {
                                        return Err(Diagnostic::new(
                                            &self.file,
                                            *line,
                                            *column,
                                            format!(
                                                "{}(...) needs an integer or a float (found {})",
                                                op.name(),
                                                self.describe(&arg_ty)
                                            ),
                                        ));
                                    }
                                } else {
                                    result = Some(resolved);
                                }
                            }
                            Some(want) => {
                                let hint = self.mix_hint(&arg_ty, want);
                                self.unify_or(
                                    &arg_ty,
                                    want,
                                    *line,
                                    *column,
                                    format!(
                                        "{}(...) needs {} (found {}){}",
                                        op.name(),
                                        self.describe(want),
                                        self.describe(&arg_ty),
                                        hint
                                    ),
                                )?;
                            }
                        }
                        hir_args.push(hir_arg);
                    }
                    let result = result.expect("abs/min/max arity");
                    return Ok((
                        HirExpr::SysBuiltin {
                            op: *op,
                            args: hir_args,
                            ty: self.ir_ty(&result),
                        },
                        result,
                    ));
                }
                // Fixed signatures (v2.4): an unproven argument
                // is pinned by unification, like the JSON
                // builtins. read_file/write_file/to_int return
                // a JSON value so failure is a value, not exit.
                let (expected, result): (&[Ty], Ty) = match op {
                    SysOp::Args => (&[], Ty::Array(Rc::new(Ty::Str))),
                    SysOp::Env | SysOp::ReadFile | SysOp::Trim | SysOp::ToInt => {
                        let result = match op {
                            SysOp::Env | SysOp::Trim => Ty::Str,
                            _ => Ty::Json,
                        };
                        (&[Ty::Str], result)
                    }
                    SysOp::WriteFile => (&[Ty::Str, Ty::Str], Ty::Json),
                    SysOp::SleepMs => (&[Ty::Int], Ty::Int),
                    SysOp::Concat => (&[Ty::Str, Ty::Str], Ty::Str),
                    SysOp::Contains | SysOp::StartsWith | SysOp::StrEq => {
                        (&[Ty::Str, Ty::Str], Ty::Bool)
                    }
                    SysOp::ExitCode => (&[Ty::Int], Ty::Int),
                    SysOp::Eprint => (&[Ty::Str], Ty::Int),
                    SysOp::NowMs => (&[], Ty::Int),
                    SysOp::ToString => (&[Ty::Int], Ty::Str),
                    SysOp::Split => {
                        (&[Ty::Str, Ty::Str], Ty::Array(Rc::new(Ty::Str)))
                    }
                    SysOp::Join => {
                        (&[Ty::Array(Rc::new(Ty::Str)), Ty::Str], Ty::Str)
                    }
                    SysOp::ListDir => (&[Ty::Str], Ty::Json),
                    SysOp::Substring => (&[Ty::Str, Ty::Int, Ty::Int], Ty::Str),
                    SysOp::Replace => (&[Ty::Str, Ty::Str, Ty::Str], Ty::Str),
                    SysOp::PathJoin => (&[Ty::Str, Ty::Str], Ty::Str),
                    SysOp::FileExists => (&[Ty::Str], Ty::Bool),
                    SysOp::Mkdir | SysOp::RemoveFile => (&[Ty::Str], Ty::Json),
                    SysOp::AppendFile => (&[Ty::Str, Ty::Str], Ty::Json),
                    SysOp::ReadStdin => (&[], Ty::Json),
                    SysOp::FormatMs => (&[Ty::Int], Ty::Str),
                    SysOp::ToFloat => (&[Ty::Int], Ty::Float),
                    SysOp::FloatToInt => (&[Ty::Float], Ty::Int),
                    SysOp::FloatToString => (&[Ty::Float], Ty::Str),
                    SysOp::Assert => (&[Ty::Bool, Ty::Str], Ty::Bool),
                    // exec(cmd, args) (v3.14): argv array of
                    // strings only — there is no shell-string
                    // overload, so exec("ls -la") and
                    // exec("ls", "-la") are compile errors
                    // naming the array shape.
                    SysOp::Exec => {
                        (&[Ty::Str, Ty::Array(Rc::new(Ty::Str))], Ty::Json)
                    }
                    // Math (v1.2): float in, float out; PI/E
                    // are float constants. NaN/Infinity follow
                    // IEEE/libm, stated in the docs.
                    SysOp::Sqrt
                    | SysOp::Log
                    | SysOp::Exp
                    | SysOp::Floor
                    | SysOp::Ceil
                    | SysOp::Round
                    | SysOp::Sin
                    | SysOp::Cos
                    | SysOp::Tan => (&[Ty::Float], Ty::Float),
                    SysOp::Pow | SysOp::Atan2 => {
                        (&[Ty::Float, Ty::Float], Ty::Float)
                    }
                    SysOp::MathPi | SysOp::MathE => (&[], Ty::Float),
                    // RNG (v1.4): seed/range are int, next is
                    // a full-range int, float is [0, 1).
                    SysOp::RngSeed | SysOp::RngRange => (&[Ty::Int], Ty::Int),
                    SysOp::RngNext => (&[], Ty::Int),
                    SysOp::RngFloat => (&[], Ty::Float),
                    SysOp::Abs | SysOp::Min | SysOp::Max => {
                        unreachable!("abs/min/max handled above")
                    }
                };
                let mut hir_args = Vec::new();
                for (arg, want) in args.iter().zip(expected.iter()) {
                    let (hir_arg, arg_ty) = self.check_expr(arg)?;
                    let ad = self.describe(&arg_ty);
                    let wd = self.describe(want);
                    let hint = self.mix_hint(&arg_ty, want);
                    self.unify_or(
                        &arg_ty,
                        want,
                        *line,
                        *column,
                        format!("{}(...) needs {} (found {}){}", op.name(), wd, ad, hint),
                    )?;
                    hir_args.push(hir_arg);
                }
                if *op == SysOp::Assert {
                    // CP6: hidden location argument so the
                    // runtime failure names file:line of the
                    // assert, in the file it was written in
                    // (imports included), not the caller.
                    hir_args.push(HirExpr::Str(format!(
                        "{}:{}",
                        self.file, line
                    )));
                }
                Ok((
                    HirExpr::SysBuiltin {
                        op: *op,
                        args: hir_args,
                        ty: self.ir_ty(&result),
                    },
                    result,
                ))
            }
        }
    }

    /// Shared checking for `has(m, k)` / `del(m, k)`: the first
    /// argument must be a map (an unproven value is pinned as one),
    /// the key must be a string.
    fn check_map_builtin(
        &mut self,
        name: &str,
        map: &Expr,
        key: &Expr,
        line: usize,
        column: usize,
    ) -> Result<(HirExpr, HirExpr), Diagnostic> {
        let (hir_map, map_ty) = self.check_expr(map)?;
        let (hir_key, key_ty) = self.check_expr(key)?;
        let elem = self.fresh_var();
        let md = self.describe(&map_ty);
        self.unify_or(
            &map_ty,
            &Ty::Map(Rc::new(elem)),
            line,
            column,
            format!("{}(...) needs a map first (found {})", name, md),
        )?;
        let kd = self.describe(&key_ty);
        self.unify_or(
            &key_ty,
            &Ty::Str,
            line,
            column,
            format!("{}(...) key must be a string (found {})", name, kd),
        )?;
        Ok((hir_map, hir_key))
    }

    /// Check one statement, returning its HIR form.
    /// Only `main` has statements (functions are single expressions).
    fn check_stmt(&mut self, stmt: &Stmt) -> Result<HirStmt, Diagnostic> {
        match stmt {
            Stmt::Decl {
                name,
                value,
                mutable,
                line,
                column,
            } => {
                if let Some((_, existing_mutable, _)) = self.env.get(name) {
                    if *existing_mutable {
                        return Err(self.err(
                            *line,
                            *column,
                            format!(
                                "variable '{}' is already declared (use '{} = ...' to change it, or pick another name)",
                                name, name
                            ),
                        ));
                    }
                    return Err(self.err(
                        *line,
                        *column,
                        format!(
                            "variable '{}' is already declared (it is immutable — declare it with '{} := ...' or 'let mut {} = ...' to make it changeable, or pick another name)",
                            name, name, name
                        ),
                    ));
                }
                let (hir_value, ty) = self.check_expr(value)?;
                self.env.insert(name.clone(), (ty, *mutable, true));
                Ok(HirStmt::Decl {
                    name: name.clone(),
                    value: hir_value,
                    mutable: *mutable,
                })
            }
            Stmt::Assign {
                name,
                value,
                line,
                column,
            } => {
                let (declared, mutable) = match self.env.get(name) {
                    Some((ty, m, _)) => (ty.clone(), *m),
                    None => {
                        return Err(self.err(
                            *line,
                            *column,
                            format!(
                                "cannot assign to '{}': it is not declared (declare it first with '{} := ...' or 'let mut {} = ...')",
                                name, name, name
                            ),
                        ))
                    }
                };
                let (hir_value, ty) = self.check_expr(value)?;
                if !mutable {
                    return Err(self.err(
                        *line,
                        *column,
                        format!(
                            "cannot assign to '{}': it is immutable (declared with 'let'; use '{} := ...' or 'let mut {} = ...' to make it mutable)",
                            name, name, name
                        ),
                    ));
                }
                let dd = self.describe(&declared);
                let vd = self.describe(&ty);
                let hint = self.mix_hint(&declared, &ty);
                self.unify_or(
                    &ty,
                    &declared,
                    *line,
                    *column,
                    format!("'{}' is {} but this value is {}{}", name, dd, vd, hint),
                )?;
                if let Some(entry) = self.env.get_mut(name) {
                    entry.2 = true;
                }
                Ok(HirStmt::Assign {
                    name: name.clone(),
                    value: hir_value,
                })
            }
            Stmt::IndexAssign {
                name,
                index,
                value,
                line,
                column,
            } => {
                let (declared, mutable, definite) = match self.env.get(name) {
                    Some((ty, m, d)) => (ty.clone(), *m, *d),
                    None => {
                        return Err(self.err(
                            *line,
                            *column,
                            format!(
                                "cannot assign to an element of '{}': it is not declared (declare it first with '{} := [...]')",
                                name, name
                            ),
                        ))
                    }
                };
                let (hir_index, index_ty) = self.check_expr(index)?;
                let (hir_value, value_ty) = self.check_expr(value)?;
                // Wording follows the container kind when it is
                // known (or pinned by a string key).
                let is_map = matches!(self.head(&declared), Ty::Map(_))
                    || (matches!(self.head(&declared), Ty::Var(_))
                        && matches!(self.head(&index_ty), Ty::Str));
                let (part, literal) = if is_map {
                    ("entry", "{...}")
                } else {
                    ("element", "[...]")
                };
                if !mutable {
                    return Err(self.err(
                        *line,
                        *column,
                        format!(
                            "cannot assign to an {} of '{}': '{}' is immutable (declared with 'let'; use '{} := {}' or 'let mut {} = {}' to make it mutable)",
                            part, name, name, name, literal, name, literal
                        ),
                    ));
                }
                if !definite {
                    return Err(self.err(
                        *line,
                        *column,
                        format!(
                            "variable '{}' may not be initialized here (it is declared inside a branch or loop that may not run; declare it before the branch instead)",
                            name
                        ),
                    ));
                }
                let elem_ty = match self.head(&declared) {
                    Ty::Array(elem) => {
                        let id = self.describe(&index_ty);
                        self.unify_or(
                            &index_ty,
                            &Ty::Int,
                            *line,
                            *column,
                            format!(
                                "an array index must be an integer (found {}){}",
                                id,
                                if matches!(self.head(&index_ty), Ty::Float) {
                                    " (convert with float_to_int(...))"
                                } else {
                                    ""
                                }
                            ),
                        )?;
                        (*elem).clone()
                    }
                    Ty::Map(elem) => {
                        let id = self.describe(&index_ty);
                        self.unify_or(
                            &index_ty,
                            &Ty::Str,
                            *line,
                            *column,
                            format!("a map key must be a string (found {})", id),
                        )?;
                        (*elem).clone()
                    }
                    Ty::Var(v) => {
                        // Same pinning rule as index reads: a string
                        // key pins a map, anything else an array.
                        let elem = self.fresh_var();
                        if is_map {
                            self.vars[v] = Some(Ty::Map(Rc::new(elem.clone())));
                        } else {
                            let id = self.describe(&index_ty);
                            self.unify_or(
                                &index_ty,
                                &Ty::Int,
                                *line,
                                *column,
                                format!(
                                    "an array index must be an integer (found {}){}",
                                    id,
                                    if matches!(self.head(&index_ty), Ty::Float) {
                                        " (convert with float_to_int(...))"
                                    } else {
                                        ""
                                    }
                                ),
                            )?;
                            self.vars[v] = Some(Ty::Array(Rc::new(elem.clone())));
                        }
                        elem
                    }
                    other => {
                        return Err(self.err(
                            *line,
                            *column,
                            format!(
                                "'{}' is {} but only arrays and maps have elements or entries to assign",
                                name,
                                self.describe(&other)
                            ),
                        ));
                    }
                };
                let ed = self.describe(&elem_ty);
                let vd = self.describe(&value_ty);
                let hint = self.mix_hint(&elem_ty, &value_ty);
                self.unify_or(
                    &value_ty,
                    &elem_ty,
                    *line,
                    *column,
                    format!(
                        "{} of '{}' are {} but this value is {}{}",
                        if is_map { "values" } else { "elements" },
                        name,
                        ed,
                        vd,
                        hint
                    ),
                )?;
                Ok(HirStmt::IndexAssign {
                    name: name.clone(),
                    index: hir_index,
                    value: hir_value,
                    is_map,
                })
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                line,
                column,
            } => {
                let (cond_hir, cond_ty) = self.check_expr(cond)?;
                let cd = self.describe(&cond_ty);
                self.unify_or(
                    &cond_ty,
                    &Ty::Bool,
                    *line,
                    *column,
                    format!("'if' needs a true/false condition (found {})", cd),
                )?;
                let before: std::collections::HashSet<String> = self.env.keys().cloned().collect();
                let mut then_hir = Vec::new();
                for s in then_body {
                    then_hir.push(self.check_stmt(s)?);
                }
                // Variables declared in the then-branch are not
                // initialized on the else path.
                for (name, entry) in self.env.iter_mut() {
                    if !before.contains(name) {
                        entry.2 = false;
                    }
                }
                let mut else_hir = Vec::new();
                for s in else_body {
                    else_hir.push(self.check_stmt(s)?);
                }
                for (name, entry) in self.env.iter_mut() {
                    if !before.contains(name) {
                        entry.2 = false;
                    }
                }
                Ok(HirStmt::If {
                    cond: cond_hir,
                    then_body: then_hir,
                    else_body: else_hir,
                })
            }
            Stmt::While {
                cond,
                body,
                line,
                column,
            } => {
                let (cond_hir, cond_ty) = self.check_expr(cond)?;
                let cd = self.describe(&cond_ty);
                self.unify_or(
                    &cond_ty,
                    &Ty::Bool,
                    *line,
                    *column,
                    format!("'while' needs a true/false condition (found {})", cd),
                )?;
                let before: std::collections::HashSet<String> = self.env.keys().cloned().collect();
                self.loop_depth += 1;
                let mut body_hir = Vec::new();
                for s in body {
                    body_hir.push(self.check_stmt(s)?);
                }
                self.loop_depth -= 1;
                for (name, entry) in self.env.iter_mut() {
                    if !before.contains(name) {
                        entry.2 = false;
                    }
                }
                Ok(HirStmt::While {
                    cond: cond_hir,
                    body: body_hir,
                })
            }
            Stmt::For {
                var,
                array,
                body,
                line,
                column,
            } => {
                // Nested same-name `for` shadows the outer loop
                // variable (audit L-A); any other redeclaration is
                // still an error.
                let shadowed = if self.for_vars.contains(var) {
                    self.env.get(var).cloned()
                } else if self.env.contains_key(var) {
                    return Err(self.err(
                        *line,
                        *column,
                        format!(
                            "'{}' is already declared (the 'for' variable needs a fresh name)",
                            var
                        ),
                    ));
                } else {
                    None
                };
                let (array_hir, array_ty) = self.check_expr(array)?;
                // Array: walk elements. Map: walk keys (strings) in
                // insertion order. Unproven: pins to array, like
                // `len` — a map must be proven by its literal or by
                // a key operation before it can be walked.
                let (elem, is_map) = match self.head(&array_ty) {
                    Ty::Array(elem) => ((*elem).clone(), false),
                    Ty::Map(_) => (Ty::Str, true),
                    Ty::Var(v) => {
                        let elem = self.fresh_var();
                        self.vars[v] = Some(Ty::Array(Rc::new(elem.clone())));
                        (elem, false)
                    }
                    Ty::Json => {
                        return Err(self.err(
                            *line,
                            *column,
                            "'for' cannot walk a JSON value (walk json_len(v) with json_at(v, i), or extract values first)",
                        ));
                    }
                    other => {
                        return Err(self.err(
                            *line,
                            *column,
                            format!(
                                "'for' needs an array or a map to walk (found {})",
                                self.describe(&other)
                            ),
                        ));
                    }
                };
                let before: std::collections::HashSet<String> = self.env.keys().cloned().collect();
                self.env.insert(var.clone(), (elem.clone(), false, true));
                self.for_vars.push(var.clone());
                self.loop_depth += 1;
                let mut body_hir = Vec::new();
                for s in body {
                    body_hir.push(self.check_stmt(s)?);
                }
                self.loop_depth -= 1;
                self.for_vars.pop();
                // Loop variable is scoped to the loop (audit L-A):
                // the name is free again afterwards, or the outer
                // loop variable is restored when shadowed.
                match shadowed {
                    Some(old) => {
                        self.env.insert(var.clone(), old);
                    }
                    None => {
                        self.env.remove(var);
                    }
                }
                for (name, entry) in self.env.iter_mut() {
                    if !before.contains(name) {
                        entry.2 = false;
                    }
                }
                let elem_ty = self.ir_ty(&self.head(&elem));
                Ok(HirStmt::For {
                    var: var.clone(),
                    array: array_hir,
                    elem_ty,
                    is_map,
                    body: body_hir,
                })
            }
            Stmt::Break { line, column } => {
                if self.loop_depth == 0 {
                    return Err(self.err(*line, *column, "'break' outside a loop"));
                }
                Ok(HirStmt::Break)
            }
            Stmt::Continue { line, column } => {
                if self.loop_depth == 0 {
                    return Err(self.err(*line, *column, "'continue' outside a loop"));
                }
                Ok(HirStmt::Continue)
            }
            Stmt::Return {
                value,
                line,
                column,
            } => {
                let Some(ret_ty) = self.current_ret.clone() else {
                    return Err(self.err(
                        *line,
                        *column,
                        "'return' only works inside a block-bodied function (main has no return value)",
                    ));
                };
                let (hir_value, ty) = self.check_expr(value)?;
                let rd = self.describe(&ret_ty);
                let vd = self.describe(&ty);
                let hint = self.mix_hint(&ret_ty, &ty);
                self.unify_or(
                    &ty,
                    &ret_ty,
                    *line,
                    *column,
                    format!(
                        "this function returns {} but this 'return' gives {}{}",
                        rd, vd, hint
                    ),
                )?;
                Ok(HirStmt::Return { value: hir_value })
            }
            Stmt::Print { expr, .. } => {
                let (hir_value, ty) = self.check_expr(expr)?;
                let (line, column) = expr_span(expr);
                match self.head(&ty) {
                    Ty::Unknown | Ty::Var(_) => {
                        return Err(self.err(
                            line,
                            column,
                            "cannot print a value of unknown type (nothing pinned its type down — print an integer, a float, a string, true/false, an array, a map or a JSON value instead)",
                        ));
                    }
                    Ty::Array(elem) => match self.head(&elem) {
                        Ty::Unknown | Ty::Var(_) => {
                            return Err(self.err(
                                line,
                                column,
                                "cannot print an array whose element type is unknown (nothing pinned it down — put a value in it first, or print len(...) instead)",
                            ));
                        }
                        Ty::Array(_) | Ty::Map(_) => {
                            return Err(self.err(
                                line,
                                column,
                                "cannot print nested arrays (print the elements instead, e.g. print(a[0]))",
                            ));
                        }
                        _ => {}
                    },
                    // Maps print one level, like arrays:
                    // {"a": 1, "b": 2} in insertion order, keys
                    // quoted and escaped, string values raw (as in
                    // arrays). Nested values are refused the same
                    // way nested arrays are.
                    Ty::Map(elem) => match self.head(&elem) {
                        Ty::Unknown | Ty::Var(_) => {
                            return Err(self.err(
                                line,
                                column,
                                "cannot print a map whose value type is unknown (nothing pinned it down — put a value in it first, or print len(...) instead)",
                            ));
                        }
                        Ty::Array(_) | Ty::Map(_) => {
                            return Err(self.err(
                                line,
                                column,
                                "cannot print nested maps (print the values instead, e.g. print(m[\"a\"]))",
                            ));
                        }
                        _ => {}
                    },
                    _ => {}
                }
                Ok(HirStmt::Print { value: hir_value })
            }
        }
    }

    /// Check one `=>` function: fresh scope, parameters recorded,
    /// body expression unified with the return variable.
    fn check_function(&mut self, func: &FnDef) -> Result<HirFunction, Diagnostic> {
        self.current_fn = Some(func.name.clone());
        let sig = self
            .sigs
            .get(&func.name)
            .expect("signatures are created for every function before checking")
            .clone();
        self.env.clear();
        for (param, ty) in func.params.iter().zip(sig.params.iter()) {
            // Parameters are mutable in block bodies (v0.9); in an
            // expression body nothing can assign to them anyway.
            self.env.insert(param.clone(), (ty.clone(), true, true));
        }
        if let FnBody::Block(stmts) = &func.body {
            if !block_returns(stmts) {
                return Err(self.err(
                    func.line,
                    func.column,
                    format!(
                        "function '{}' may finish without returning (every path needs a 'return')",
                        func.display_name
                    ),
                ));
            }
            self.current_ret = Some(sig.ret.clone());
            self.loop_depth = 0;
            let mut body = Vec::new();
            for stmt in stmts {
                body.push(self.check_stmt(stmt)?);
            }
            self.current_ret = None;
            return Ok(HirFunction {
                name: func.name.clone(),
                params: func.params.clone(),
                body: HirBody::Block(body),
                is_pub: false,
                param_tys: Vec::new(),
                ret_ty: IrType::Unknown,
            });
        }
        let body_expr = match &func.body {
            FnBody::Expr(e) => e,
            FnBody::Block(_) => unreachable!("handled above"),
        };
        let (hir_expr, ret_ty) = self.check_expr(body_expr)?;
        let rd = self.describe(&ret_ty);
        let sd = self.describe(&sig.ret);
        self.unify_or(
            &ret_ty,
            &sig.ret,
            func.line,
            func.column,
            format!(
                "function '{}' returns {} but a call treats it as {}",
                func.display_name, rd, sd
            ),
        )?;
        Ok(HirFunction {
            name: func.name.clone(),
            params: func.params.clone(),
            body: HirBody::Expr(hir_expr),
            is_pub: false,
            param_tys: Vec::new(),
            ret_ty: IrType::Unknown,
        })
    }

    /// Check `main`: fresh scope, block body, no return value.
    fn check_main(&mut self, main_fn: &FnDef) -> Result<HirFunction, Diagnostic> {
        self.current_fn = None;
        self.env.clear();
        let stmts = match &main_fn.body {
            FnBody::Block(s) => s,
            FnBody::Expr(_) => {
                return Err(self.err(
                    main_fn.line,
                    main_fn.column,
                    "internal error: 'main' has an expression body (it needs a block)",
                ))
            }
        };
        let mut body = Vec::new();
        for stmt in stmts {
            body.push(self.check_stmt(stmt)?);
        }
        Ok(HirFunction {
            name: "main".to_string(),
            params: Vec::new(),
            body: HirBody::Block(body),
            is_pub: false,
            param_tys: Vec::new(),
            ret_ty: IrType::Unknown,
        })
    }
}

/// Does every path through this block end in `return`? (v0.9)
fn block_returns(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::Return { .. } => true,
        Stmt::If {
            then_body,
            else_body,
            ..
        } => !else_body.is_empty() && block_returns(then_body) && block_returns(else_body),
        _ => false,
    })
}

fn op_str(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
    }
}

/// The line and column an expression came from, for diagnostics that
/// point at a whole expression (printing an unknown-typed value, a
/// mismatched array element).
fn expr_span(expr: &Expr) -> (usize, usize) {
    match expr {
        Expr::IntLit { line, column, .. } => (*line, *column),
        Expr::FloatLit { line, column, .. } => (*line, *column),
        Expr::StrLit { line, column, .. } => (*line, *column),
        Expr::BoolLit { line, column, .. } => (*line, *column),
        Expr::Var { line, column, .. } => (*line, *column),
        Expr::Unary { line, column, .. } => (*line, *column),
        Expr::Binary { line, column, .. } => (*line, *column),
        Expr::If { line, column, .. } => (*line, *column),
        Expr::Call { line, column, .. } => (*line, *column),
        Expr::QualifiedCall { line, column, .. } => (*line, *column),
        Expr::ArrayLit { line, column, .. } => (*line, *column),
        Expr::Index { line, column, .. } => (*line, *column),
        Expr::Clone { line, column, .. } => (*line, *column),
        Expr::Len { line, column, .. } => (*line, *column),
        Expr::Push { line, column, .. } => (*line, *column),
        Expr::MapLit { line, column, .. } => (*line, *column),
        Expr::Has { line, column, .. } => (*line, *column),
        Expr::Del { line, column, .. } => (*line, *column),
        Expr::JsonBuiltin { line, column, .. } => (*line, *column),
        Expr::HttpBuiltin { line, column, .. } => (*line, *column),
        Expr::SysBuiltin { line, column, .. } => (*line, *column),
    }
}

/// Collect the unbound variables in a type, for generalization,
/// following variable bindings by reference (no resolved clone:
/// a deep signature type must not be rebuilt to walk it).
fn collect_unbound_vars(vars: &[Option<Ty>], ty: &Ty, out: &mut Vec<usize>) {
    match ty {
        Ty::Var(v) => match vars.get(*v).and_then(|b| b.as_ref()) {
            Some(t) => collect_unbound_vars(vars, t, out),
            None => {
                if !out.contains(v) {
                    out.push(*v);
                }
            }
        },
        Ty::Array(elem) => collect_unbound_vars(vars, elem, out),
        Ty::Map(elem) => collect_unbound_vars(vars, elem, out),
        // Only the leaf can hold a variable.
        Ty::Nest(_, _, leaf) => collect_unbound_vars(vars, leaf, out),
        _ => {}
    }
}

/// What a diagnostic calls a function (v3.24): the source
/// label when the loader recorded one (`lib.double`), else
/// the name with any loader mangling stripped
/// (`grass.mod.<n>.double` -> `double`; no user identifier
/// contains `.`, so this can never strip a user name).
fn display_call_name(name: &str, label: &Option<String>) -> String {
    if let Some(label) = label {
        return label.clone();
    }
    if let Some(rest) = name.strip_prefix("grass.mod.") {
        if let Some((_, member)) = rest.split_once('.') {
            return member.to_string();
        }
    }
    name.to_string()
}

/// Collect the names of the functions an expression calls.
fn collect_calls(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::Call { name, args, .. } => {
            out.push(name.clone());
            for arg in args {
                collect_calls(arg, out);
            }
        }
        Expr::QualifiedCall { args, .. } => {
            // Unresolved (no loader ran): no callee name to
            // collect; check_expr reports the alias cleanly.
            for arg in args {
                collect_calls(arg, out);
            }
        }
        Expr::Unary { expr, .. } => collect_calls(expr, out),
        Expr::Binary { left, right, .. } => {
            collect_calls(left, out);
            collect_calls(right, out);
        }
        Expr::If {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            collect_calls(cond, out);
            collect_calls(then_expr, out);
            collect_calls(else_expr, out);
        }
        Expr::ArrayLit { elems, .. } => {
            for elem in elems {
                collect_calls(elem, out);
            }
        }
        Expr::Index { array, index, .. } => {
            collect_calls(array, out);
            collect_calls(index, out);
        }
        Expr::Clone { value, .. } => collect_calls(value, out),
        Expr::Len { value, .. } => collect_calls(value, out),
        Expr::Push { array, value, .. } => {
            collect_calls(array, out);
            collect_calls(value, out);
        }
        Expr::MapLit { entries, .. } => {
            for (key, value) in entries {
                collect_calls(key, out);
                collect_calls(value, out);
            }
        }
        Expr::Has { map, key, .. } | Expr::Del { map, key, .. } => {
            collect_calls(map, out);
            collect_calls(key, out);
        }
        Expr::JsonBuiltin { args, .. }
        | Expr::HttpBuiltin { args, .. }
        | Expr::SysBuiltin { args, .. } => {
            for arg in args {
                collect_calls(arg, out);
            }
        }
        _ => {}
    }
}

/// Group functions into mutually-recursive groups (strongly
/// connected components of the call graph), ordered callees-first:
/// a group is checked only after every group it calls, so when a
/// body is checked, every callee outside its group is already
/// generalized. Tarjan's algorithm; programs are tiny, so plain
/// recursion is fine.
pub(crate) fn callee_first_groups(
    names: &[String],
    edges: &HashMap<String, Vec<String>>,
) -> Vec<Vec<String>> {
    struct Tarjan<'a> {
        edges: &'a HashMap<String, Vec<String>>,
        index: HashMap<String, usize>,
        lowlink: HashMap<String, usize>,
        on_stack: std::collections::HashSet<String>,
        stack: Vec<String>,
        next_index: usize,
        groups: Vec<Vec<String>>,
    }
    impl<'a> Tarjan<'a> {
        fn visit(&mut self, v: &str) {
            self.index.insert(v.to_string(), self.next_index);
            self.lowlink.insert(v.to_string(), self.next_index);
            self.next_index += 1;
            self.stack.push(v.to_string());
            self.on_stack.insert(v.to_string());
            let callees = self.edges.get(v).cloned().unwrap_or_default();
            for w in &callees {
                if !self.index.contains_key(w) {
                    self.visit(w);
                    let low_v = self.lowlink[v];
                    let low_w = self.lowlink[w];
                    self.lowlink.insert(v.to_string(), low_v.min(low_w));
                } else if self.on_stack.contains(w) {
                    let low_v = self.lowlink[v];
                    let idx_w = self.index[w];
                    self.lowlink.insert(v.to_string(), low_v.min(idx_w));
                }
            }
            if self.lowlink[v] == self.index[v] {
                // v is the root of a group: pop it off the stack.
                // Groups complete callees-first, because a callee's
                // group finishes before its caller's does.
                let mut group = Vec::new();
                loop {
                    let w = self.stack.pop().expect("stack holds the group");
                    self.on_stack.remove(&w);
                    let done = w == v;
                    group.push(w);
                    if done {
                        break;
                    }
                }
                self.groups.push(group);
            }
        }
    }
    let mut tarjan = Tarjan {
        edges,
        index: HashMap::new(),
        lowlink: HashMap::new(),
        on_stack: std::collections::HashSet::new(),
        stack: Vec::new(),
        next_index: 0,
        groups: Vec::new(),
    };
    for name in names {
        if !tarjan.index.contains_key(name) {
            tarjan.visit(name);
        }
    }
    tarjan.groups
}

/// Typecheck an AST program and produce its HIR. Returns the
/// diagnostics on the first problem found (one error at a time,
/// clearly, rather than a cascade of guesses).
///
/// Checking order matters for inference: signatures first (fresh
/// variables for every parameter and return), then function bodies
/// callees-first in mutually-recursive groups (generalizing each
/// group after it is checked), then `main`. See the module docs for
/// why callees-first is what makes inference sound.
pub fn typecheck(file: &str, prog: &Program) -> Result<HirModule, Vec<Diagnostic>> {
    if prog.main_fn.name != "main" {
        return Err(vec![Diagnostic::new(
            file,
            prog.main_fn.line,
            prog.main_fn.column,
            "internal error: expected fn main",
        )]);
    }
    let mut checker = Checker::new(file);
    for func in &prog.functions {
        let params = func.params.iter().map(|_| checker.fresh_var()).collect();
        let ret = checker.fresh_var();
        checker.sigs.insert(
            func.name.clone(),
            FnSig {
                params,
                ret,
                quantified: Vec::new(),
                eq_vars: Vec::new(),
                generalized: false,
            },
        );
    }
    // The call graph, restricted to defined functions (a call to an
    // undefined function is reported when the body is checked).
    let names: Vec<String> = prog.functions.iter().map(|f| f.name.clone()).collect();
    let mut edges: HashMap<String, Vec<String>> = HashMap::new();
    for func in &prog.functions {
        let mut callees = Vec::new();
        if let FnBody::Expr(body) = &func.body {
            collect_calls(body, &mut callees);
        }
        callees.retain(|c| checker.sigs.contains_key(c));
        callees.sort();
        callees.dedup();
        edges.insert(func.name.clone(), callees);
    }
    let by_name: HashMap<&str, &FnDef> = prog
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f))
        .collect();
    let mut hir_by_name: HashMap<String, HirFunction> = HashMap::new();
    for group in callee_first_groups(&names, &edges) {
        for name in &group {
            checker.file = by_name[name.as_str()].file.clone();
            let hir_func = checker
                .check_function(by_name[name.as_str()])
                .map_err(|d| vec![d])?;
            hir_by_name.insert(name.clone(), hir_func);
        }
        for name in &group {
            checker.generalize(name);
        }
    }
    // HIR functions in definition order, `main` last — checking
    // order is an inference detail, not something later passes
    // should have to know about.
    let mut hir_functions: Vec<HirFunction> = prog
        .functions
        .iter()
        .map(|f| {
            hir_by_name
                .remove(&f.name)
                .expect("every function was checked")
        })
        .collect();
    checker.file = prog.main_fn.file.clone();
    let main_hir = checker.check_main(&prog.main_fn).map_err(|d| vec![d])?;
    hir_functions.push(main_hir);
    // Equality constraints whose type was only pinned down later
    // (a call site instantiating a polymorphic comparison).
    for (ty, line, column, op, eq_file) in &checker.eq_checks {
        match checker.head(ty) {
            Ty::Str => {
                return Err(vec![Diagnostic::new(
                    eq_file,
                    *line,
                    *column,
                    format!(
                        "cannot compare strings with '{}' here: the operand types are only known at a call site (compare where both sides are known strings, e.g. directly on a string variable)",
                        op
                    ),
                )]);
            }
            Ty::Array(_) => {
                return Err(vec![Diagnostic::new(
                    eq_file,
                    *line,
                    *column,
                    format!(
                        "cannot compare arrays with '{}' (compare elements or lengths instead)",
                        op
                    ),
                )]);
            }
            Ty::Map(_) => {
                return Err(vec![Diagnostic::new(
                    eq_file,
                    *line,
                    *column,
                    format!(
                        "cannot compare maps with '{}' (compare values or lengths instead)",
                        op
                    ),
                )]);
            }
            Ty::Json => {
                return Err(vec![Diagnostic::new(
                    eq_file,
                    *line,
                    *column,
                    format!(
                        "cannot compare JSON values with '{}' (extract with json_as_int/json_as_float/json_as_string/json_as_bool, or compare json_stringify output lengths)",
                        op
                    ),
                )]);
            }
            Ty::Float => {
                // CP5: the polymorphic comparison was lowered
                // as a word compare, which is not IEEE float
                // equality (NaN, -0.0). Refuse rather than
                // answer wrongly; pinning either side float
                // in the body selects the float comparison.
                return Err(vec![Diagnostic::new(
                    eq_file,
                    *line,
                    *column,
                    format!(
                        "cannot compare floats with '{}' here: the operand types are only known at a call site (compare where both sides are known floats, e.g. pin one side with '+ 0.0')",
                        op
                    ),
                )]);
            }
            _ => {}
        }
    }
    // Final inferred signatures + entry-file pub marks
    // (v1.3 WASM FFI): filled only now, after main's call
    // sites have pinned what they pin.
    for hir in &mut hir_functions {
        if let Some(def) = by_name.get(hir.name.as_str()) {
            hir.is_pub = def.is_pub && def.name == def.display_name;
        }
        if let Some(sig) = checker.sigs.get(&hir.name) {
            hir.param_tys = sig.params.iter().map(|t| checker.ir_ty(t)).collect();
            hir.ret_ty = checker.ir_ty(&sig.ret);
        }
    }
    Ok(HirModule {
        functions: hir_functions,
    })
}
