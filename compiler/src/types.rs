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
//! v0.4 types: still just 64-bit integers, strings, and booleans —
//! but functions have NO type annotations, so their parameter and
//! return types are INFERRED by unification. Each parameter starts as
//! a fresh type variable; the body and the call sites constrain it
//! (e.g. `x * x` forces `x` to be a number, `f(42)` forces `f`'s
//! parameter to be a number). A variable that nothing constrains
//! stays `Unknown` and accepts any type — that is the honest price of
//! untyped functions, and it is documented, not hidden: where a type
//! genuinely cannot be determined (today only: printing a value
//! whose type nothing pinned down), the compiler says so instead of
//! guessing.
//!
//! Variables are immutable by default (v0.4): `let x = ...` declares
//! a variable that cannot be assigned to afterwards. `let mut x = ...`
//! declares a mutable one, and `x := ...` is the shorthand for it
//! (option A, decided 10 Dec 2026). Assigning to an immutable
//! variable is a compile error, reported at the assignment's exact
//! line and column.
//!
//! Diagnostics point at the exact token (v0.4): every AST node
//! carries `line` and `column`, and every error here uses both —
//! fixing the v0.2/v0.3 limitation where type errors always pointed
//! at column 1.

use std::collections::HashMap;

use crate::ast::{BinOp, Expr, FnBody, FnDef, Program, Stmt, UnaryOp};
use crate::diag::Diagnostic;

/// A value type, shared by the HIR, the IR, and codegen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrType {
    Int,
    Str,
    Bool,
    /// The type could not be pinned down by inference. Compatible
    /// with everything in checks; codegen never has to print one
    /// (the checker rejects printing an unknown-typed value).
    Unknown,
}

impl IrType {
    fn describe(self) -> &'static str {
        match self {
            IrType::Int => "a number",
            IrType::Str => "a string",
            IrType::Bool => "true/false",
            IrType::Unknown => "a value of unknown type",
        }
    }
}

/// A type in the checker: a concrete type, a unification variable,
/// or Unknown (a type nothing constrained — compatible with
/// everything, and it never binds a variable, so later information
/// is never lost to it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ty {
    Int,
    Str,
    Bool,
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
}

/// A typed value expression (HIR). Every variant knows its type, so
/// lowering never has to guess whether a value is a number, a string
/// pointer, or a boolean — it reads the type off the expression.
/// Unlike `IrExpr`, variables are still named here, not slotted:
/// slot assignment is lowering's job (`ir.rs`).
#[derive(Debug, Clone)]
pub enum HirExpr {
    Int(i64),
    Str(String),
    Bool(bool),
    /// A variable use, with the type it was declared as.
    Var { name: String, ty: IrType },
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
    },
    /// A call. `ty` is the callee's return type as resolved at this
    /// call site (the arguments constrain it).
    Call {
        name: String,
        args: Vec<HirExpr>,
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
            HirExpr::Var { ty, .. } => *ty,
            HirExpr::Neg(_) => IrType::Int,
            HirExpr::Bin { ty, .. } => *ty,
            HirExpr::If { ty, .. } => *ty,
            HirExpr::Call { ty, .. } => *ty,
        }
    }
}

/// One typed statement (HIR).
#[derive(Debug, Clone)]
pub enum HirStmt {
    /// Declares a variable. `mutable` is true for `x := ...` and
    /// `let mut x = ...`, false for `let x = ...`. Lowering does not
    /// read it (slots do not care), but it is kept so later passes
    /// can — v0.5's borrow analysis will need to know which locals
    /// may change.
    Decl {
        name: String,
        value: HirExpr,
        #[allow(dead_code)]
        mutable: bool,
    },
    /// `x = <expr>` — assigns to a variable declared earlier. The
    /// checker proves the variable exists and is mutable.
    Assign { name: String, value: HirExpr },
    /// `if cond { ... } else { ... }`. An empty `else_body` means
    /// there was no `else`.
    If {
        cond: HirExpr,
        then_body: Vec<HirStmt>,
        else_body: Vec<HirStmt>,
    },
    /// `while cond { ... }`.
    While { cond: HirExpr, body: Vec<HirStmt> },
    /// `print(<expr>)` — any value: a string, a number, or true/false.
    Print { value: HirExpr },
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
/// unification as the bodies and call sites are checked.
#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<Ty>,
    ret: Ty,
}

/// The typechecker. One instance per program.
/// Type errors point at the exact line and column the value came
/// from — the AST carries both since v0.4.
struct Checker<'a> {
    file: &'a str,
    /// Type-variable bindings: `None` is an unbound variable,
    /// `Some(ty)` is what it unified to (which may itself be a
    /// variable — `resolve` follows the chain).
    vars: Vec<Option<Ty>>,
    /// Every function except `main`, by name.
    sigs: HashMap<String, FnSig>,
    /// The current function's variables: name -> (type, mutable).
    /// Reset for every function. Parameters are recorded as
    /// immutable (function bodies are single expressions, so nothing
    /// can assign to them anyway).
    env: HashMap<String, (Ty, bool)>,
}

impl<'a> Checker<'a> {
    fn new(file: &'a str) -> Self {
        Checker {
            file,
            vars: Vec::new(),
            sigs: HashMap::new(),
            env: HashMap::new(),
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

    /// Follow a type variable's bindings to what it actually is.
    /// An unbound variable stays a variable; anything else resolves
    /// to itself.
    fn resolve(&self, mut ty: Ty) -> Ty {
        while let Ty::Var(i) = ty {
            match self.vars.get(i).and_then(|b| *b) {
                Some(t) => ty = t,
                None => break,
            }
        }
        ty
    }

    /// The concrete IR type for a checker type, for the HIR nodes.
    /// An unbound variable (or Unknown) becomes `Unknown`.
    fn ir_ty(&self, ty: Ty) -> IrType {
        match self.resolve(ty) {
            Ty::Int => IrType::Int,
            Ty::Str => IrType::Str,
            Ty::Bool => IrType::Bool,
            Ty::Unknown | Ty::Var(_) => IrType::Unknown,
        }
    }

    fn describe(&self, ty: Ty) -> &'static str {
        self.ir_ty(ty).describe()
    }

    /// Unify two types, binding variables as needed. `Unknown` is
    /// compatible with everything but never binds a variable — an
    /// unknown value carries no information, so it must not erase
    /// information a later unification would provide. Returns `Err`
    /// on a genuine conflict (two different concrete types).
    fn try_unify(&mut self, a: Ty, b: Ty) -> Result<(), ()> {
        let a = self.resolve(a);
        let b = self.resolve(b);
        match (a, b) {
            (x, y) if x == y => Ok(()),
            (Ty::Var(i), t) | (t, Ty::Var(i)) if t != Ty::Unknown => {
                self.vars[i] = Some(t);
                Ok(())
            }
            (Ty::Unknown, _) | (_, Ty::Unknown) => Ok(()),
            _ => Err(()),
        }
    }

    /// `try_unify`, with the caller's message on conflict.
    fn unify_or(
        &mut self,
        a: Ty,
        b: Ty,
        line: usize,
        column: usize,
        msg: String,
    ) -> Result<(), Diagnostic> {
        self.try_unify(a, b)
            .map_err(|_| self.err(line, column, msg))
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
                        ty: self.ir_ty(*ty),
                    },
                    *ty,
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
                        let desc = self.describe(ty);
                        self.unify_or(
                            ty,
                            Ty::Int,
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
                };
                match op {
                    // Arithmetic needs numbers on both sides.
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                        let ld = self.describe(lt);
                        let rd = self.describe(rt);
                        let msg = format!(
                            "'{}' needs numbers on both sides (found {} and {})",
                            op_str(*op),
                            ld,
                            rd
                        );
                        self.unify_or(lt, Ty::Int, *line, *column, msg.clone())?;
                        self.unify_or(rt, Ty::Int, *line, *column, msg)?;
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
                    // only numbers and booleans can be compared: v0.4
                    // still has no string comparison.
                    BinOp::Eq | BinOp::Ne => {
                        let ld = self.describe(lt);
                        let rd = self.describe(rt);
                        self.unify_or(
                            lt,
                            rt,
                            *line,
                            *column,
                            format!(
                                "'{}' needs the same type on both sides (found {} and {})",
                                op_str(*op),
                                ld,
                                rd
                            ),
                        )?;
                        if self.resolve(lt) == Ty::Str {
                            return Err(self.err(
                                *line,
                                *column,
                                format!(
                                    "v0.4 cannot compare strings with '{}' (only numbers and true/false)",
                                    op_str(*op)
                                ),
                            ));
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
                    // Ordering needs numbers on both sides.
                    BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        let ld = self.describe(lt);
                        let rd = self.describe(rt);
                        let msg = format!(
                            "'{}' needs numbers on both sides (found {} and {})",
                            op_str(*op),
                            ld,
                            rd
                        );
                        self.unify_or(lt, Ty::Int, *line, *column, msg.clone())?;
                        self.unify_or(rt, Ty::Int, *line, *column, msg)?;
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
                let cond_desc = self.describe(cond_ty);
                self.unify_or(
                    cond_ty,
                    Ty::Bool,
                    *line,
                    *column,
                    format!("'if' needs a true/false condition (found {})", cond_desc),
                )?;
                let (then_hir, then_ty) = self.check_expr(then_expr)?;
                let (else_hir, else_ty) = self.check_expr(else_expr)?;
                let td = self.describe(then_ty);
                let ed = self.describe(else_ty);
                self.unify_or(
                    then_ty,
                    else_ty,
                    *line,
                    *column,
                    format!(
                        "the two sides of 'if' must have the same type (found {} and {})",
                        td, ed
                    ),
                )?;
                let result_ty = self.resolve(then_ty);
                Ok((
                    HirExpr::If {
                        cond: Box::new(cond_hir),
                        then_expr: Box::new(then_hir),
                        else_expr: Box::new(else_hir),
                        ty: self.ir_ty(result_ty),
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
                // Check arguments against the callee's parameters.
                // A parameter whose type the body pinned down must
                // match (that is how `square("a")` is refused). A
                // parameter the body left unconstrained is a free
                // type variable: it accepts ANY argument type, and it
                // is deliberately NOT bound here — binding it would
                // make `fn id(x) => x` usable with only one type per
                // program, which is the opposite of what "untyped"
                // means. Instead, the call's result type is computed
                // from the arguments below (a per-call substitution).
                // Two parameters the body forced to be the same type
                // (e.g. `x == y`) still need matching arguments.
                let mut var_first_arg: HashMap<usize, (usize, Ty)> = HashMap::new();
                for (i, (arg_ty, param_ty)) in arg_tys.iter().zip(sig.params.iter()).enumerate()
                {
                    match self.resolve(*param_ty) {
                        Ty::Var(v) => {
                            if let Some((j, first_ty)) = var_first_arg.get(&v) {
                                let fd = self.describe(*first_ty);
                                let ad = self.describe(*arg_ty);
                                self.unify_or(
                                    *arg_ty,
                                    *first_ty,
                                    *line,
                                    *column,
                                    format!(
                                        "function '{}' needs arguments {} and {} to have the same type (found {} and {})",
                                        name,
                                        j + 1,
                                        i + 1,
                                        fd,
                                        ad
                                    ),
                                )?;
                            } else {
                                var_first_arg.insert(v, (i, *arg_ty));
                            }
                        }
                        Ty::Unknown => {}
                        concrete => {
                            let ad = self.describe(*arg_ty);
                            let pd = self.describe(concrete);
                            self.unify_or(
                                *arg_ty,
                                concrete,
                                *line,
                                *column,
                                format!(
                                    "argument to '{}' is {} but the function expects {}",
                                    name, ad, pd
                                ),
                            )?;
                        }
                    }
                }
                // The call's result type: the callee's return type,
                // with every still-unbound parameter variable
                // replaced by the type of the argument it received
                // at THIS call site. `id(42)` is a number,
                // `id("hi")` is a string — same function, different
                // call, different (correct) type.
                let mut subst: HashMap<usize, Ty> = HashMap::new();
                for (arg_ty, param_ty) in arg_tys.iter().zip(sig.params.iter()) {
                    if let Ty::Var(v) = self.resolve(*param_ty) {
                        subst.insert(v, *arg_ty);
                    }
                }
                let ret_ty = match self.resolve(sig.ret) {
                    Ty::Var(v) => subst.get(&v).copied().unwrap_or(Ty::Var(v)),
                    t => t,
                };
                Ok((
                    HirExpr::Call {
                        name: name.clone(),
                        args: hir_args,
                        ty: self.ir_ty(ret_ty),
                    },
                    ret_ty,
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
                })
            }
            Stmt::Assign { name, value, line, column } => {
                let (declared, mutable) = match self.env.get(name) {
                    Some((ty, m)) => (*ty, *m),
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
                let dd = self.describe(declared);
                let vd = self.describe(ty);
                self.unify_or(
                    ty,
                    declared,
                    *line,
                    *column,
                    format!("'{}' is {} but this value is {}", name, dd, vd),
                )?;
                Ok(HirStmt::Assign {
                    name: name.clone(),
                    value: hir_value,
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
                let cd = self.describe(cond_ty);
                self.unify_or(
                    cond_ty,
                    Ty::Bool,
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
                let cd = self.describe(cond_ty);
                self.unify_or(
                    cond_ty,
                    Ty::Bool,
                    *line,
                    *column,
                    format!("'while' needs a true/false condition (found {})", cd),
                )?;
                let mut body_hir = Vec::new();
                for s in body {
                    body_hir.push(self.check_stmt(s)?);
                }
                Ok(HirStmt::While {
                    cond: cond_hir,
                    body: body_hir,
                })
            }
            Stmt::Print { expr, .. } => {
                let (hir_value, ty) = self.check_expr(expr)?;
                if matches!(self.resolve(ty), Ty::Unknown | Ty::Var(_)) {
                    let (line, column) = expr_span(expr);
                    return Err(self.err(
                        line,
                        column,
                        "cannot print a value of unknown type (nothing pinned its type down — print a number, a string, or true/false instead)",
                    ));
                }
                Ok(HirStmt::Print { value: hir_value })
            }
        }
    }

    /// Check one `=>` function: fresh scope, parameters recorded,
    /// body expression unified with the return variable.
    fn check_function(&mut self, func: &FnDef) -> Result<HirFunction, Diagnostic> {
        let sig = self
            .sigs
            .get(&func.name)
            .expect("signatures are created for every function before checking")
            .clone();
        self.env.clear();
        for (param, ty) in func.params.iter().zip(sig.params.iter()) {
            // Parameters are immutable: function bodies are single
            // expressions, so nothing can assign to them anyway.
            self.env.insert(param.clone(), (*ty, false));
        }
        let body_expr = match &func.body {
            FnBody::Expr(e) => e,
            FnBody::Block(_) => {
                return Err(self.err(
                    func.line,
                    func.column,
                    format!(
                        "internal error: function '{}' has a block body (only 'main' does)",
                        func.name
                    ),
                ))
            }
        };
        let (hir_expr, ret_ty) = self.check_expr(body_expr)?;
        let rd = self.describe(ret_ty);
        let sd = self.describe(sig.ret);
        self.unify_or(
            ret_ty,
            sig.ret,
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
    }
}

/// The line and column an expression came from, for diagnostics that
/// point at a whole expression (today only: printing an
/// unknown-typed value).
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
    }
}

/// Typecheck an AST program and produce its HIR. Returns the
/// diagnostics on the first problem found (v0.4 reports one error at
/// a time, clearly, rather than a cascade of guesses).
///
/// Checking order matters for inference: signatures first (fresh
/// variables for every parameter and return), then each function body
/// in definition order, then `main`. A call unifies its arguments
/// with the callee's parameter variables, so by the time `main` is
/// checked, every function's types are as pinned down as the program
/// allows.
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
        checker.sigs.insert(func.name.clone(), FnSig { params, ret });
    }
    let mut hir_functions = Vec::new();
    for func in &prog.functions {
        let hir_func = checker.check_function(func).map_err(|d| vec![d])?;
        hir_functions.push(hir_func);
    }
    let main_hir = checker.check_main(&prog.main_fn).map_err(|d| vec![d])?;
    hir_functions.push(main_hir);
    Ok(HirModule {
        functions: hir_functions,
    })
}
