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
//! Types: 64-bit integers, strings, booleans, and (v0.5) arrays of
//! any of those, nested. Functions have NO type annotations, so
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

use crate::ast::{BinOp, Expr, FnBody, FnDef, Program, Stmt, UnaryOp};
use crate::diag::Diagnostic;

/// A value type, shared by the HIR, the IR, and codegen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrType {
    Int,
    Str,
    Bool,
    /// An array of the element type (v0.5). At runtime an array is a
    /// heap pointer; the element type is what codegen needs to print
    /// the elements.
    Array(Box<IrType>),
    /// The type could not be pinned down by inference. Compatible
    /// with everything in checks; codegen never has to print one
    /// (the checker rejects printing an unknown-typed value).
    Unknown,
}

impl IrType {
    /// How the type is named in an error message, with an article:
    /// "a number", "an array of strings".
    fn describe(&self) -> String {
        match self {
            IrType::Int => "a number".to_string(),
            IrType::Str => "a string".to_string(),
            IrType::Bool => "true/false".to_string(),
            IrType::Array(elem) => format!("an array of {}", elem.describe_plural()),
            IrType::Unknown => "a value of unknown type".to_string(),
        }
    }

    fn describe_plural(&self) -> String {
        match self {
            IrType::Int => "numbers".to_string(),
            IrType::Str => "strings".to_string(),
            IrType::Bool => "true/false values".to_string(),
            IrType::Array(elem) => format!("arrays of {}", elem.describe_plural()),
            IrType::Unknown => "values of unknown type".to_string(),
        }
    }
}

/// A type in the checker: a concrete type, an array of a checker
/// type, a unification variable, or Unknown (a type nothing
/// constrained — compatible with everything, and it never binds a
/// variable, so later information is never lost to it).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ty {
    Int,
    Str,
    Bool,
    Array(Box<Ty>),
    Unknown,
    Var(usize),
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
    Str(String),
    Bool(bool),
    /// A variable use, with the type it was declared as. `mv` is
    /// set by the borrow analysis (v0.6) when this use *consumes*
    /// the variable's array (a move): lowering then loads the
    /// pointer and nulls the slot, so the later drop frees nothing.
    /// `line`/`column` let the borrow analysis point at the exact
    /// use in a use-after-move error.
    Var {
        name: String,
        ty: IrType,
        line: usize,
        column: usize,
        mv: bool,
    },
    Neg(Box<HirExpr>),
    Bin {
        op: HirBinOp,
        left: Box<HirExpr>,
        right: Box<HirExpr>,
        /// The result type: Int for arithmetic, Bool for comparisons.
        ty: IrType,
    },
    /// `if cond { a } else { b }` as a value. `ty` is the type both
    /// branches agreed on.
    If {
        cond: Box<HirExpr>,
        then_expr: Box<HirExpr>,
        else_expr: Box<HirExpr>,
        ty: IrType,
        /// Span of the `if`, for ownership-decision reporting (v0.7).
        line: usize,
        column: usize,
    },
    /// A call. `ty` is the callee's return type as resolved at this
    /// call site (the arguments constrain it).
    Call {
        name: String,
        args: Vec<HirExpr>,
        ty: IrType,
        /// Span of the call, for ownership-decision reporting.
        line: usize,
        column: usize,
    },
    /// An array literal `[1, 2, 3]` (v0.5). `ty` is the array type;
    /// lowering/codegen allocate it on the heap.
    ArrayLit { elems: Vec<HirExpr>, ty: IrType },
    /// Indexing `a[i]` (v0.5). `ty` is the element type. The bounds
    /// check is emitted by codegen, at runtime.
    Index {
        array: Box<HirExpr>,
        index: Box<HirExpr>,
        ty: IrType,
    },
    /// The builtin `len(x)` (v0.5): array length (a load) or string
    /// length (`strlen`). Always a number.
    Len { value: Box<HirExpr>, is_string: bool },
    /// `push(a, v)` (v0.8): grown copy. `ty` is the array type.
    Push { array: Box<HirExpr>, value: Box<HirExpr>, ty: IrType },
    /// An owned temporary (v0.6, inserted by the borrow analysis):
    /// a fresh array used in a borrowing position — `print([1, 2])`,
    /// `len([1, 2])`, an argument the callee only borrows. Lowering
    /// stores it in a temporary slot and frees it at the end of the
    /// enclosing statement (or loop condition), so temporaries do
    /// not leak either.
    OwnedTemp(Box<HirExpr>),
    /// A shallow copy of an array block (v0.7, inserted by the
    /// borrow analysis when the project's policy chooses "clone"
    /// for an ambiguous-ownership decision): the result is owned,
    /// the source is untouched. Elements are copied by value, so
    /// nested element blocks are still shared.
    Clone(Box<HirExpr>),
    /// Deep clone, then free the source's outer block (audit
    /// SEC9-4): the source is an ownerless temporary expression
    /// (a push/container/call result), so cloning it without
    /// freeing the source leaks one block per execution.
    CloneFree(Box<HirExpr>),
    /// Deep clone the element at the end of an index chain over
    /// an ownerless intermediate (`id([[[7]]])[0][0]`), then free
    /// every level block of the chain (audit SEC9-4 depth leak).
    CloneChain {
        base: Box<HirExpr>,
        indices: Vec<HirExpr>,
        ty: IrType,
    },
}

impl HirExpr {
    /// The type of this value. Lowering reads it to decide how to
    /// print a value and how to store it.
    pub fn ty(&self) -> IrType {
        match self {
            HirExpr::Int(_) => IrType::Int,
            HirExpr::Str(_) => IrType::Str,
            HirExpr::Bool(_) => IrType::Bool,
            HirExpr::Var { ty, .. } => ty.clone(),
            HirExpr::Neg(_) => IrType::Int,
            HirExpr::Bin { ty, .. } => ty.clone(),
            HirExpr::If { ty, .. } => ty.clone(),
            HirExpr::Call { ty, .. } => ty.clone(),
            HirExpr::ArrayLit { ty, .. } => ty.clone(),
            HirExpr::Index { ty, .. } => ty.clone(),
            HirExpr::Len { .. } => IrType::Int,
            HirExpr::Push { ty, .. } => ty.clone(),
            HirExpr::OwnedTemp(inner) | HirExpr::Clone(inner) | HirExpr::CloneFree(inner) => {
                inner.ty()
            }
            HirExpr::CloneChain { ty, .. } => ty.clone(),
        }
    }
}

/// One typed statement (HIR).
#[derive(Debug, Clone)]
pub enum HirStmt {
    /// Declares a variable. `mutable` is true for `x := ...` and
    /// `let mut x = ...`, false for `let x = ...`. Lowering does not
    /// read it (slots do not care), but it is kept so later passes
    /// can — the borrow analysis will need to know which locals may
    /// change.
    Decl {
        name: String,
        value: HirExpr,
        #[allow(dead_code)]
        mutable: bool,
        /// Set by the borrow analysis (v0.6): free the slot's old
        /// array before storing. A declaration inside a loop body
        /// executes every iteration, so the previous iteration's
        /// array must be dropped, not leaked. `free(NULL)` on the
        /// first iteration is a no-op (slots start zeroed).
        drop_old: bool,
        /// Span, for ownership-decision reporting (audit SEC8-2).
        line: usize,
        column: usize,
    },
    /// `x = <expr>` — assigns to a variable declared earlier. The
    /// checker proves the variable exists and is mutable.
    /// `drop_old` (v0.6, borrow analysis): free the variable's old
    /// array before storing the new value.
    Assign {
        name: String,
        value: HirExpr,
        drop_old: bool,
        line: usize,
        column: usize,
    },
    /// `a[i] = <expr>` — assigns to an array element (v0.5). The
    /// checker proves the variable exists, is a mutable array, the
    /// index is a number, and the value matches the element type.
    /// The bounds check is emitted by codegen, at runtime.
    IndexAssign {
        name: String,
        index: HirExpr,
        value: HirExpr,
        /// Where the statement starts, for borrow-analysis errors
        /// (index-assigning into a moved array).
        line: usize,
        column: usize,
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
    /// Free the array a variable owns (v0.6, inserted by the borrow
    /// analysis at the end of `main`). The slot holds NULL if the
    /// array was moved away, and `free(NULL)` is a no-op — that is
    /// what makes drops safe on every control-flow path.
    Drop { name: String },
    /// Null a variable's slot (v0.6, inserted by the borrow
    /// analysis after a call whose result aliases the variable's
    /// array and was stored somewhere owning: the ownership moved
    /// through the call, so the variable must not free it later).
    MoveNull { name: String },
    /// Null a variable's slot only if it holds the same array
    /// as `holder` (audit SA10-5): `b := if c { [4] } else
    /// { id(x) }` aliases `x` on one path only — an
    /// unconditional null leaked `x` on the fresh path, and no
    /// null would double-free on the alias path.
    MoveNullIf { name: String, holder: String },
    /// `for x in a { ... }` (v0.8). `elem_ty` is the element type.
    For {
        var: String,
        array: HirExpr,
        elem_ty: IrType,
        body: Vec<HirStmt>,
        line: usize,
        column: usize,
    },
    /// `break` (v0.8).
    Break,
    /// `continue` (v0.8).
    Continue,
    /// `return <expr>` (v0.9).
    Return { value: HirExpr, drops: Vec<String>, line: usize, column: usize },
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
    eq_vars: Vec<(usize, String, usize, usize)>,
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

/// The typechecker. One instance per program.
/// Type errors point at the exact line and column the value came
/// from — the AST carries both since v0.4.
struct Checker<'a> {
    file: &'a str,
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
    env: HashMap<String, (Ty, bool)>,
    /// Pending equality checks: types that must not resolve to a
    /// string or array, with the comparison's span and operator.
    /// Checked once everything is pinned down.
    eq_checks: Vec<(Ty, usize, usize, String)>,
    /// Equality-constrained variables per function, collected while
    /// its body is checked; the quantified ones move into the
    /// signature at generalization.
    eq_vars_by_fn: HashMap<String, Vec<(usize, String, usize, usize)>>,
    current_fn: Option<String>,
    loop_depth: usize,
    /// Enclosing `for` variables, for nested same-name loops (L-A).
    for_vars: Vec<String>,
    /// Return type of the block function being checked (v0.9).
    current_ret: Option<Ty>,
}

impl<'a> Checker<'a> {
    fn new(file: &'a str) -> Self {
        Checker {
            file,
            vars: Vec::new(),
            sigs: HashMap::new(),
            env: HashMap::new(),
            eq_checks: Vec::new(),
            eq_vars_by_fn: HashMap::new(),
            current_fn: None,
            loop_depth: 0,
            for_vars: Vec::new(),
            current_ret: None,
        }
    }

    fn err(&self, line: usize, column: usize, message: impl Into<String>) -> Diagnostic {
        Diagnostic::new(self.file, line, column, message)
    }

    /// A fresh, unbound type variable.
    fn fresh_var(&mut self) -> Ty {
        self.vars.push(None);
        Ty::Var(self.vars.len() - 1)
    }

    /// Follow a type's variable bindings to what it actually is,
    /// recursing into arrays: a variable bound to `Array(Var)` whose
    /// element later binds to `Int` resolves to `Array(Int)`. An
    /// unbound variable stays a variable.
    fn resolve(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Var(i) => match self.vars.get(*i).and_then(|b| b.as_ref()) {
                Some(t) => self.resolve(t),
                None => Ty::Var(*i),
            },
            Ty::Array(elem) => Ty::Array(Box::new(self.resolve(elem))),
            t => t.clone(),
        }
    }

    /// The concrete IR type for a checker type, for the HIR nodes.
    /// An unbound variable (or Unknown) becomes `Unknown`.
    fn ir_ty(&self, ty: &Ty) -> IrType {
        match self.resolve(ty) {
            Ty::Int => IrType::Int,
            Ty::Str => IrType::Str,
            Ty::Bool => IrType::Bool,
            Ty::Array(elem) => IrType::Array(Box::new(self.ir_ty(&elem))),
            Ty::Unknown | Ty::Var(_) => IrType::Unknown,
        }
    }

    fn describe(&self, ty: &Ty) -> String {
        self.ir_ty(ty).describe()
    }

    /// Does `ty` contain the variable `var` (after resolving)? The
    /// occurs check: binding `var` to a type containing itself
    /// would need an infinite type.
    fn occurs(&self, var: usize, ty: &Ty) -> bool {
        match self.resolve(ty) {
            Ty::Var(v) => v == var,
            Ty::Array(elem) => self.occurs(var, &elem),
            _ => false,
        }
    }

    /// Unify two types, binding variables as needed. `Unknown` is
    /// compatible with everything but never binds a variable — an
    /// unknown value carries no information, so it must not erase
    /// information a later unification would provide.
    fn try_unify(&mut self, a: &Ty, b: &Ty) -> Result<(), UnifyFail> {
        let a = self.resolve(a);
        let b = self.resolve(b);
        match (&a, &b) {
            (x, y) if x == y => Ok(()),
            (Ty::Array(x), Ty::Array(y)) => self.try_unify(x, y),
            (Ty::Var(i), t) | (t, Ty::Var(i)) if *t != Ty::Unknown => {
                if self.occurs(*i, t) {
                    return Err(UnifyFail::Infinite);
                }
                self.vars[*i] = Some(t.clone());
                Ok(())
            }
            (Ty::Unknown, _) | (_, Ty::Unknown) => Ok(()),
            _ => Err(UnifyFail::Conflict),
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
                "this would need an infinite type: a value cannot be an array of itself (check the recursive call)",
            )),
        }
    }

    /// Replace quantified variables with fresh copies (instantiation
    /// at a call site). Bound variables resolve first, so a
    /// parameter the body pinned to `Array(Var)` instantiates to
    /// `Array(fresh)` when the element variable is quantified.
    fn substitute(&self, ty: &Ty, map: &HashMap<usize, Ty>) -> Ty {
        match self.resolve(ty) {
            Ty::Var(v) => map.get(&v).cloned().unwrap_or(Ty::Var(v)),
            Ty::Array(elem) => Ty::Array(Box::new(self.substitute(&elem, map))),
            t => t,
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
        for (v, op, eq_line, eq_column) in &sig.eq_vars {
            if let Some(fresh) = map.get(v) {
                // Audit L-F: point at the comparison operator in
                // the body, not at this call site.
                let _ = (line, column);
                self.eq_checks
                    .push((fresh.clone(), *eq_line, *eq_column, op.clone()));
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
    fn generalize(&mut self, name: &str) {
        let sig = self
            .sigs
            .get(name)
            .expect("signatures exist for every function")
            .clone();
        let mut quantified: Vec<usize> = Vec::new();
        for ty in sig.params.iter().chain(std::iter::once(&sig.ret)) {
            collect_unbound_vars(&self.resolve(ty), &mut quantified);
        }
        let mut eq_vars: Vec<(usize, String, usize, usize)> = self
            .eq_vars_by_fn
            .get(name)
            .map(|vars| {
                vars.iter()
                    .filter(|(v, _, _, _)| quantified.contains(v))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        // Constraints inherited through a call in the body
        // (`fn wrap(x) => eq(x, x)`): the pending check's variable
        // resolved to one of this function's quantified variables,
        // so the constraint becomes this function's too.
        for (ty, eq_line, eq_column, op) in &self.eq_checks {
            if let Ty::Var(v) = self.resolve(ty) {
                if quantified.contains(&v) && !eq_vars.iter().any(|(e, _, _, _)| *e == v) {
                    eq_vars.push((v, op.clone(), *eq_line, *eq_column));
                }
            }
        }
        let sig = self
            .sigs
            .get_mut(name)
            .expect("signatures exist for every function");
        sig.quantified = quantified;
        sig.eq_vars = eq_vars;
        sig.generalized = true;
    }

    /// Check an expression, returning its HIR form and its type.
    fn check_expr(&mut self, expr: &Expr) -> Result<(HirExpr, Ty), Diagnostic> {
        match expr {
            Expr::IntLit { value, .. } => Ok((HirExpr::Int(*value), Ty::Int)),
            Expr::StrLit { value, .. } => Ok((HirExpr::Str(value.clone()), Ty::Str)),
            Expr::BoolLit { value, .. } => Ok((HirExpr::Bool(*value), Ty::Bool)),
            Expr::Var { name, line, column } => match self.env.get(name) {
                Some((ty, _)) => Ok((
                    HirExpr::Var {
                        name: name.clone(),
                        ty: self.ir_ty(ty),
                        line: *line,
                        column: *column,
                        mv: false,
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
                        let desc = self.describe(&ty);
                        self.unify_or(
                            &ty,
                            &Ty::Int,
                            *line,
                            *column,
                            format!("cannot negate {} (only numbers can be negated with '-')", desc),
                        )?;
                        Ok((HirExpr::Neg(Box::new(value)), Ty::Int))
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
                    // Arithmetic needs numbers on both sides.
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                        let ld = self.describe(&lt);
                        let rd = self.describe(&rt);
                        let msg = format!(
                            "'{}' needs numbers on both sides (found {} and {})",
                            op_str(*op),
                            ld,
                            rd
                        );
                        self.unify_or(&lt, &Ty::Int, *line, *column, msg.clone())?;
                        self.unify_or(&rt, &Ty::Int, *line, *column, msg)?;
                        Ok((
                            HirExpr::Bin {
                                op: hir_op,
                                left: Box::new(l),
                                right: Box::new(r),
                                ty: IrType::Int,
                            },
                            Ty::Int,
                        ))
                    }
                    // Equality needs the same type on both sides, and
                    // only numbers and booleans can be compared: v0.5
                    // still has no string or array comparison.
                    BinOp::Eq | BinOp::Ne => {
                        let ld = self.describe(&lt);
                        let rd = self.describe(&rt);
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
                        match self.resolve(&lt) {
                            Ty::Str => {
                                return Err(self.err(
                                    *line,
                                    *column,
                                    format!(
                                        "cannot compare strings with '{}' (only numbers and true/false)",
                                        op_str(*op)
                                    ),
                                ));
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
                            Ty::Var(v) => {
                                // Not pinned yet: it may still
                                // become a string or array at a
                                // call site. Record the constraint
                                // (audit H1) instead of accepting.
                                self.eq_checks.push((
                                    Ty::Var(v),
                                    *line,
                                    *column,
                                    op_str(*op).to_string(),
                                ));
                                if let Some(current) = &self.current_fn {
                                    self.eq_vars_by_fn
                                        .entry(current.clone())
                                        .or_default()
                                        .push((v, op_str(*op).to_string(), *line, *column));
                                }
                            }
                            _ => {}
                        }
                        Ok((
                            HirExpr::Bin {
                                op: hir_op,
                                left: Box::new(l),
                                right: Box::new(r),
                                ty: IrType::Bool,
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
                            },
                            Ty::Bool,
                        ))
                    }
                    // Ordering needs numbers on both sides.
                    BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        let ld = self.describe(&lt);
                        let rd = self.describe(&rt);
                        let msg = format!(
                            "'{}' needs numbers on both sides (found {} and {})",
                            op_str(*op),
                            ld,
                            rd
                        );
                        self.unify_or(&lt, &Ty::Int, *line, *column, msg.clone())?;
                        self.unify_or(&rt, &Ty::Int, *line, *column, msg)?;
                        Ok((
                            HirExpr::Bin {
                                op: hir_op,
                                left: Box::new(l),
                                right: Box::new(r),
                                ty: IrType::Bool,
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
                self.unify_or(
                    &then_ty,
                    &else_ty,
                    *line,
                    *column,
                    format!(
                        "the two sides of 'if' must have the same type (found {} and {})",
                        td, ed
                    ),
                )?;
                let result_ty = self.resolve(&then_ty);
                Ok((
                    HirExpr::If {
                        cond: Box::new(cond_hir),
                        then_expr: Box::new(then_hir),
                        else_expr: Box::new(else_hir),
                        ty: self.ir_ty(&result_ty),
                        line: *line,
                        column: *column,
                    },
                    result_ty,
                ))
            }
            Expr::Call { name, args, line, column } => {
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
                                name, name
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
                            name,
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
                    self.unify_or(
                        arg_ty,
                        param_ty,
                        *line,
                        *column,
                        format!(
                            "argument to '{}' is {} but the function expects {}",
                            name, ad, pd
                        ),
                    )?;
                }
                Ok((
                    HirExpr::Call {
                        name: name.clone(),
                        args: hir_args,
                        ty: self.ir_ty(&ret_ty),
                        line: *line,
                        column: *column,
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
                            let (el, ec) = expr_span(elem);
                            self.unify_or(
                                &ty,
                                expected,
                                el,
                                ec,
                                format!(
                                    "array elements must all have the same type (found {} and {})",
                                    ed, ad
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
                let arr_ty = Ty::Array(Box::new(elem_ty));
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
                let id = self.describe(&index_ty);
                self.unify_or(
                    &index_ty,
                    &Ty::Int,
                    *line,
                    *column,
                    format!("an array index must be a number (found {})", id),
                )?;
                let elem_ty = match self.resolve(&array_ty) {
                    Ty::Array(elem) => *elem,
                    Ty::Var(v) => {
                        // Indexing pins the value down as an array:
                        // `fn first(a) => a[0]` makes `a` an array of
                        // a still-free element type.
                        let elem = self.fresh_var();
                        self.vars[v] = Some(Ty::Array(Box::new(elem.clone())));
                        elem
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
                                "cannot index {} (only arrays can be indexed with '[...]')",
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
                    &Ty::Array(Box::new(elem.clone())),
                    *line,
                    *column,
                    format!("push(...) needs an array first (found {})", ad),
                )?;
                let ed = self.describe(&elem);
                let vd = self.describe(&value_ty);
                self.unify_or(
                    &value_ty,
                    &elem,
                    *line,
                    *column,
                    format!("push(...) value is {} but the array holds {}", vd, ed),
                )?;
                let result_ty = Ty::Array(Box::new(elem));
                Ok((
                    HirExpr::Push {
                        array: Box::new(hir_array),
                        value: Box::new(hir_value),
                        ty: self.ir_ty(&self.resolve(&result_ty)),
                    },
                    result_ty,
                ))
            }
            Expr::Len { value, line, column } => {
                let (hir_value, ty) = self.check_expr(value)?;
                let is_string = match self.resolve(&ty) {
                    Ty::Array(_) => false,
                    Ty::Str => true,
                    Ty::Var(v) => {
                        // Not pinned down yet: `len` treats the value
                        // as an array, the same way indexing does.
                        // (`len` of a value already known to be a
                        // string still gives the string length.)
                        let elem = self.fresh_var();
                        self.vars[v] = Some(Ty::Array(Box::new(elem)));
                        false
                    }
                    Ty::Unknown => {
                        return Err(self.err(
                            *line,
                            *column,
                            "len(...) needs an array or a string (found a value of unknown type)",
                        ));
                    }
                    other => {
                        return Err(self.err(
                            *line,
                            *column,
                            format!(
                                "len(...) needs an array or a string (found {})",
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
        }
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
                if let Some((_, existing_mutable)) = self.env.get(name) {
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
                self.env.insert(name.clone(), (ty, *mutable));
                Ok(HirStmt::Decl {
                    name: name.clone(),
                    value: hir_value,
                    mutable: *mutable,
                    drop_old: false,
                    line: *line,
                    column: *column,
                })
            }
            Stmt::Assign { name, value, line, column } => {
                let (declared, mutable) = match self.env.get(name) {
                    Some((ty, m)) => (ty.clone(), *m),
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
                self.unify_or(
                    &ty,
                    &declared,
                    *line,
                    *column,
                    format!("'{}' is {} but this value is {}", name, dd, vd),
                )?;
                Ok(HirStmt::Assign {
                    name: name.clone(),
                    value: hir_value,
                    drop_old: false,
                    line: *line,
                    column: *column,
                })
            }
            Stmt::IndexAssign {
                name,
                index,
                value,
                line,
                column,
            } => {
                let (declared, mutable) = match self.env.get(name) {
                    Some((ty, m)) => (ty.clone(), *m),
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
                if !mutable {
                    return Err(self.err(
                        *line,
                        *column,
                        format!(
                            "cannot assign to an element of '{}': '{}' is immutable (declared with 'let'; use '{} := [...]' or 'let mut {} = [...]' to make it mutable)",
                            name, name, name, name
                        ),
                    ));
                }
                let id = self.describe(&index_ty);
                self.unify_or(
                    &index_ty,
                    &Ty::Int,
                    *line,
                    *column,
                    format!("an array index must be a number (found {})", id),
                )?;
                let elem_ty = match self.resolve(&declared) {
                    Ty::Array(elem) => *elem,
                    Ty::Var(v) => {
                        let elem = self.fresh_var();
                        self.vars[v] = Some(Ty::Array(Box::new(elem.clone())));
                        elem
                    }
                    other => {
                        return Err(self.err(
                            *line,
                            *column,
                            format!(
                                "'{}' is {} but only arrays have elements to assign",
                                name,
                                self.describe(&other)
                            ),
                        ));
                    }
                };
                let ed = self.describe(&elem_ty);
                let vd = self.describe(&value_ty);
                self.unify_or(
                    &value_ty,
                    &elem_ty,
                    *line,
                    *column,
                    format!(
                        "elements of '{}' are {} but this value is {}",
                        name, ed, vd
                    ),
                )?;
                Ok(HirStmt::IndexAssign {
                    name: name.clone(),
                    index: hir_index,
                    value: hir_value,
                    line: *line,
                    column: *column,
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
                let mut then_hir = Vec::new();
                for s in then_body {
                    then_hir.push(self.check_stmt(s)?);
                }
                let mut else_hir = Vec::new();
                for s in else_body {
                    else_hir.push(self.check_stmt(s)?);
                }
                Ok(HirStmt::If {
                    cond: cond_hir,
                    then_body: then_hir,
                    else_body: else_hir,
                })
            }
            Stmt::While { cond, body, line, column } => {
                let (cond_hir, cond_ty) = self.check_expr(cond)?;
                let cd = self.describe(&cond_ty);
                self.unify_or(
                    &cond_ty,
                    &Ty::Bool,
                    *line,
                    *column,
                    format!("'while' needs a true/false condition (found {})", cd),
                )?;
                self.loop_depth += 1;
                let mut body_hir = Vec::new();
                for s in body {
                    body_hir.push(self.check_stmt(s)?);
                }
                self.loop_depth -= 1;
                Ok(HirStmt::While {
                    cond: cond_hir,
                    body: body_hir,
                })
            }
            Stmt::For { var, array, body, line, column } => {
                // Nested same-name `for` shadows the outer loop
                // variable (audit L-A); any other redeclaration is
                // still an error.
                let shadowed = if self.for_vars.contains(var) {
                    self.env.get(var).cloned()
                } else if self.env.contains_key(var) {
                    return Err(self.err(
                        *line,
                        *column,
                        format!("'{}' is already declared (the 'for' variable needs a fresh name)", var),
                    ));
                } else {
                    None
                };
                let (array_hir, array_ty) = self.check_expr(array)?;
                let elem = self.fresh_var();
                let ad = self.describe(&array_ty);
                self.unify_or(
                    &array_ty,
                    &Ty::Array(Box::new(elem.clone())),
                    *line,
                    *column,
                    format!("'for' needs an array to walk (found {})", ad),
                )?;
                self.env.insert(var.clone(), (elem.clone(), false));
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
                let elem_ty = self.ir_ty(&self.resolve(&elem));
                Ok(HirStmt::For {
                    var: var.clone(),
                    array: array_hir,
                    elem_ty,
                    body: body_hir,
                    line: *line,
                    column: *column,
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
            Stmt::Return { value, line, column } => {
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
                self.unify_or(
                    &ty,
                    &ret_ty,
                    *line,
                    *column,
                    format!("this function returns {} but this 'return' gives {}", rd, vd),
                )?;
                Ok(HirStmt::Return { value: hir_value, drops: Vec::new(), line: *line, column: *column })
            }
            Stmt::Print { expr, .. } => {
                let (hir_value, ty) = self.check_expr(expr)?;
                let (line, column) = expr_span(expr);
                match self.resolve(&ty) {
                    Ty::Unknown | Ty::Var(_) => {
                        return Err(self.err(
                            line,
                            column,
                            "cannot print a value of unknown type (nothing pinned its type down — print a number, a string, true/false, or an array instead)",
                        ));
                    }
                    Ty::Array(elem) => match self.resolve(&elem) {
                        Ty::Unknown | Ty::Var(_) => {
                            return Err(self.err(
                                line,
                                column,
                                "cannot print an array whose element type is unknown (nothing pinned it down — put a value in it first, or print len(...) instead)",
                            ));
                        }
                        Ty::Array(_) => {
                            return Err(self.err(
                                line,
                                column,
                                "cannot print nested arrays (print the elements instead, e.g. print(a[0]))",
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
            self.env.insert(param.clone(), (ty.clone(), true));
        }
        if let FnBody::Block(stmts) = &func.body {
            if !block_returns(stmts) {
                return Err(self.err(
                    func.line,
                    func.column,
                    format!(
                        "function '{}' may finish without returning (every path needs a 'return')",
                        func.name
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
                func.name, rd, sd
            ),
        )?;
        Ok(HirFunction {
            name: func.name.clone(),
            params: func.params.clone(),
            body: HirBody::Expr(hir_expr),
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
        })
    }
}

/// Does every path through this block end in `return`? (v0.9)
fn block_returns(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::Return { .. } => true,
        Stmt::If { then_body, else_body, .. } => {
            !else_body.is_empty() && block_returns(then_body) && block_returns(else_body)
        }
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
        Expr::StrLit { line, column, .. } => (*line, *column),
        Expr::BoolLit { line, column, .. } => (*line, *column),
        Expr::Var { line, column, .. } => (*line, *column),
        Expr::Unary { line, column, .. } => (*line, *column),
        Expr::Binary { line, column, .. } => (*line, *column),
        Expr::If { line, column, .. } => (*line, *column),
        Expr::Call { line, column, .. } => (*line, *column),
        Expr::ArrayLit { line, column, .. } => (*line, *column),
        Expr::Index { line, column, .. } => (*line, *column),
        Expr::Len { line, column, .. } => (*line, *column),
        Expr::Push { line, column, .. } => (*line, *column),
    }
}

/// Collect the unbound variables in a resolved type, for
/// generalization. (The type is resolved first, so every `Var`
/// found here is unbound.)
fn collect_unbound_vars(ty: &Ty, out: &mut Vec<usize>) {
    match ty {
        Ty::Var(v) => {
            if !out.contains(v) {
                out.push(*v);
            }
        }
        Ty::Array(elem) => collect_unbound_vars(elem, out),
        _ => {}
    }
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
        Expr::Len { value, .. } => collect_calls(value, out),
        Expr::Push { array, value, .. } => {
            collect_calls(array, out);
            collect_calls(value, out);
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
    let main_hir = checker.check_main(&prog.main_fn).map_err(|d| vec![d])?;
    hir_functions.push(main_hir);
    // Equality constraints whose type was only pinned down later
    // (a call site instantiating a polymorphic comparison).
    for (ty, line, column, op) in &checker.eq_checks {
        match checker.resolve(ty) {
            Ty::Str => {
                return Err(vec![Diagnostic::new(
                    file,
                    *line,
                    *column,
                    format!(
                        "cannot compare strings with '{}' (only numbers and true/false)",
                        op
                    ),
                )]);
            }
            Ty::Array(_) => {
                return Err(vec![Diagnostic::new(
                    file,
                    *line,
                    *column,
                    format!(
                        "cannot compare arrays with '{}' (compare elements or lengths instead)",
                        op
                    ),
                )]);
            }
            _ => {}
        }
    }
    Ok(HirModule {
        functions: hir_functions,
    })
}
