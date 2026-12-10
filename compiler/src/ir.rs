//! Grass IR: the compiler's own intermediate representation, plus
//! the typechecker.
//!
//! WHY a separate IR instead of lowering the AST straight to Cranelift:
//! the AST is syntax (how the programmer wrote it); the IR is meaning
//! (what the program does). The typechecker lives here too: it walks
//! the AST, proves every value has a known type, and only then lowers
//! to IR. A program that typechecks can always be compiled; a program
//! that does not gets a diagnostic naming the exact problem, never a
//! miscompiled binary.
//!
//! v0.3 types: still just 64-bit integers, strings, and booleans —
//! but functions have NO type annotations, so their parameter and
//! return types are INFERRED by unification. Each parameter starts as
//! a fresh type variable; the body and the call sites constrain it
//! (e.g. `x * x` forces `x` to be a number, `f(42)` forces `f`'s
//! parameter to be a number). A variable that nothing constrains
//! stays `Unknown` and accepts any type — that is the honest price of
//! untyped functions, and it is documented, not hidden: where a type
//! genuinely cannot be determined (today only: printing a value
//! whose type nothing pinned down), the compiler says so instead of
//! guessing. Variables live in stack slots (one per variable,
//! function-wide scope); a variable's type is fixed at declaration
//! and checked on every assignment.

use std::collections::HashMap;

use crate::ast::{BinOp, Expr, FnBody, FnDef, Program, Stmt, UnaryOp};
use crate::diag::Diagnostic;

/// A v0.3 value type.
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
pub enum IrBinOp {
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

/// A typed value expression. Every variant knows its type, so codegen
/// never has to guess whether a value is a number, a string pointer,
/// or a boolean — it reads the type off the expression.
#[derive(Debug, Clone)]
pub enum IrExpr {
    Int(i64),
    Str(String),
    Bool(bool),
    /// A variable's stack slot, with the type it was declared as.
    Var { slot: usize, ty: IrType },
    Neg(Box<IrExpr>),
    Bin {
        op: IrBinOp,
        left: Box<IrExpr>,
        right: Box<IrExpr>,
        /// The result type: Int for arithmetic, Bool for comparisons.
        ty: IrType,
    },
    /// A call. `ty` is the callee's return type as resolved at this
    /// call site (the arguments constrain it).
    Call {
        name: String,
        args: Vec<IrExpr>,
        ty: IrType,
    },
}

impl IrExpr {
    /// The type of this value. Codegen reads it to decide how to
    /// print a value and how to store it.
    pub fn ty(&self) -> IrType {
        match self {
            IrExpr::Int(_) => IrType::Int,
            IrExpr::Str(_) => IrType::Str,
            IrExpr::Bool(_) => IrType::Bool,
            IrExpr::Var { ty, .. } => *ty,
            IrExpr::Neg(_) => IrType::Int,
            IrExpr::Bin { ty, .. } => *ty,
            IrExpr::Call { ty, .. } => *ty,
        }
    }
}

/// One IR instruction. Control flow is explicit blocks, not gotos:
/// `If` and `While` carry their bodies as nested instruction lists,
/// and `While` carries the instructions that compute its condition,
/// because the condition is re-evaluated on every iteration.
#[derive(Debug, Clone)]
pub enum IrInstr {
    /// Allocate a stack slot for a variable (zero-initialised). `ty`
    /// is kept so the IR stays self-describing for later passes;
    /// codegen zeroes every slot the same way regardless of type.
    Decl {
        slot: usize,
        #[allow(dead_code)]
        ty: IrType,
    },
    /// `slot = value`.
    Store { slot: usize, value: IrExpr },
    /// `print(value)` — a number, a string, or true/false.
    Print { value: IrExpr },
    /// `if cond { then } else { else }`. An empty `else_body` means
    /// there was no `else`.
    If {
        cond: IrExpr,
        then_body: Vec<IrInstr>,
        else_body: Vec<IrInstr>,
    },
    /// `while cond { body }`. `cond_instrs` computes the condition
    /// (usually empty — only non-empty when the condition itself
    /// contains an `if` value, which needs a temporary).
    While {
        cond_instrs: Vec<IrInstr>,
        cond: IrExpr,
        body: Vec<IrInstr>,
    },
}

/// One IR function: a name, the stack slots of its parameters (in
/// order — codegen stores the incoming arguments there), a list of
/// instructions, and the value it returns (`None` for `main`, which
/// returns the process exit code instead).
#[derive(Debug, Clone)]
pub struct IrFunction {
    pub name: String,
    pub params: Vec<usize>,
    pub body: Vec<IrInstr>,
    pub ret: Option<IrExpr>,
}

/// A whole IR module: the functions of one program.
#[derive(Debug, Clone)]
pub struct IrModule {
    pub functions: Vec<IrFunction>,
}

/// A function's inferred signature: one type variable per parameter
/// plus one for the return value. The variables are bound by
/// unification as the bodies and call sites are checked.
#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<Ty>,
    ret: Ty,
}

/// The typechecker + lowering pass. One instance per program.
/// Type errors point at the line the value came from; the column is
/// 1 because the AST carries lines, not columns (v0.2 limitation,
/// documented in BUILD-REPORT) — the message always names the
/// variable or operator involved, so the line is enough to find it.
struct Checker<'a> {
    file: &'a str,
    /// Type-variable bindings: `None` is an unbound variable,
    /// `Some(ty)` is what it unified to (which may itself be a
    /// variable — `resolve` follows the chain).
    vars: Vec<Option<Ty>>,
    /// Every function except `main`, by name.
    sigs: HashMap<String, FnSig>,
    /// The current function's variables: name -> (stack slot, type).
    /// Reset for every function; slots are per-function.
    env: HashMap<String, (usize, Ty)>,
    next_slot: usize,
}

impl<'a> Checker<'a> {
    fn new(file: &'a str) -> Self {
        Checker {
            file,
            vars: Vec::new(),
            sigs: HashMap::new(),
            env: HashMap::new(),
            next_slot: 0,
        }
    }

    fn err(&self, line: usize, message: impl Into<String>) -> Diagnostic {
        Diagnostic::new(self.file, line, 1, message)
    }

    fn alloc_slot(&mut self) -> usize {
        let slot = self.next_slot;
        self.next_slot += 1;
        slot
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

    /// The concrete IR type for a checker type, for the IR nodes.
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
    fn unify_or(&mut self, a: Ty, b: Ty, line: usize, msg: String) -> Result<(), Diagnostic> {
        self.try_unify(a, b)
            .map_err(|_| self.err(line, msg))
    }

    /// Lower an expression, appending any instructions it needs
    /// (only `if` values need any: a temporary slot plus an `If`)
    /// to `out`. Returns the value and its type.
    fn lower_expr(
        &mut self,
        expr: &Expr,
        out: &mut Vec<IrInstr>,
    ) -> Result<(IrExpr, Ty), Diagnostic> {
        match expr {
            Expr::IntLit { value, .. } => Ok((IrExpr::Int(*value), Ty::Int)),
            Expr::StrLit { value, .. } => Ok((IrExpr::Str(value.clone()), Ty::Str)),
            Expr::BoolLit { value, .. } => Ok((IrExpr::Bool(*value), Ty::Bool)),
            Expr::Var { name, line } => match self.env.get(name) {
                Some((slot, ty)) => Ok((
                    IrExpr::Var {
                        slot: *slot,
                        ty: self.ir_ty(*ty),
                    },
                    *ty,
                )),
                None => Err(self.err(
                    *line,
                    format!(
                        "variable '{}' is not declared (declare it first with '{} := ...')",
                        name, name
                    ),
                )),
            },
            Expr::Unary { op, expr, line } => {
                let (value, ty) = self.lower_expr(expr, out)?;
                match op {
                    UnaryOp::Neg => {
                        let desc = self.describe(ty);
                        self.unify_or(
                            ty,
                            Ty::Int,
                            *line,
                            format!("cannot negate {} (only numbers can be negated with '-')", desc),
                        )?;
                        Ok((IrExpr::Neg(Box::new(value)), Ty::Int))
                    }
                }
            }
            Expr::Binary {
                op, left, right, line,
            } => {
                let (l, lt) = self.lower_expr(left, out)?;
                let (r, rt) = self.lower_expr(right, out)?;
                let ir_op = match op {
                    BinOp::Add => IrBinOp::Add,
                    BinOp::Sub => IrBinOp::Sub,
                    BinOp::Mul => IrBinOp::Mul,
                    BinOp::Div => IrBinOp::Div,
                    BinOp::Mod => IrBinOp::Mod,
                    BinOp::Eq => IrBinOp::Eq,
                    BinOp::Ne => IrBinOp::Ne,
                    BinOp::Lt => IrBinOp::Lt,
                    BinOp::Le => IrBinOp::Le,
                    BinOp::Gt => IrBinOp::Gt,
                    BinOp::Ge => IrBinOp::Ge,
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
                        self.unify_or(lt, Ty::Int, *line, msg.clone())?;
                        self.unify_or(rt, Ty::Int, *line, msg)?;
                        Ok((
                            IrExpr::Bin {
                                op: ir_op,
                                left: Box::new(l),
                                right: Box::new(r),
                                ty: IrType::Int,
                            },
                            Ty::Int,
                        ))
                    }
                    // Equality needs the same type on both sides, and
                    // only numbers and booleans can be compared: v0.3
                    // still has no string comparison.
                    BinOp::Eq | BinOp::Ne => {
                        let ld = self.describe(lt);
                        let rd = self.describe(rt);
                        self.unify_or(
                            lt,
                            rt,
                            *line,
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
                                format!(
                                    "v0.3 cannot compare strings with '{}' (only numbers and true/false)",
                                    op_str(*op)
                                ),
                            ));
                        }
                        Ok((
                            IrExpr::Bin {
                                op: ir_op,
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
                        self.unify_or(lt, Ty::Int, *line, msg.clone())?;
                        self.unify_or(rt, Ty::Int, *line, msg)?;
                        Ok((
                            IrExpr::Bin {
                                op: ir_op,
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
            } => {
                let (cond_ir, cond_ty) = self.lower_expr(cond, out)?;
                let cond_desc = self.describe(cond_ty);
                self.unify_or(
                    cond_ty,
                    Ty::Bool,
                    *line,
                    format!("'if' needs a true/false condition (found {})", cond_desc),
                )?;
                // Each branch lowers into its own list, so a nested
                // `if` value inside a branch lands inside that branch.
                let mut then_out = Vec::new();
                let (then_ir, then_ty) = self.lower_expr(then_expr, &mut then_out)?;
                let mut else_out = Vec::new();
                let (else_ir, else_ty) = self.lower_expr(else_expr, &mut else_out)?;
                let td = self.describe(then_ty);
                let ed = self.describe(else_ty);
                self.unify_or(
                    then_ty,
                    else_ty,
                    *line,
                    format!(
                        "the two sides of 'if' must have the same type (found {} and {})",
                        td, ed
                    ),
                )?;
                let result_ty = self.resolve(then_ty);
                let temp = self.alloc_slot();
                then_out.push(IrInstr::Store {
                    slot: temp,
                    value: then_ir,
                });
                else_out.push(IrInstr::Store {
                    slot: temp,
                    value: else_ir,
                });
                out.push(IrInstr::Decl {
                    slot: temp,
                    ty: self.ir_ty(result_ty),
                });
                out.push(IrInstr::If {
                    cond: cond_ir,
                    then_body: then_out,
                    else_body: else_out,
                });
                Ok((
                    IrExpr::Var {
                        slot: temp,
                        ty: self.ir_ty(result_ty),
                    },
                    result_ty,
                ))
            }
            Expr::Call { name, args, line } => {
                if name == "main" {
                    return Err(self.err(
                        *line,
                        "'main' cannot be called (it is the entry point, not a function)",
                    ));
                }
                let sig = match self.sigs.get(name) {
                    Some(s) => s.clone(),
                    None => {
                        return Err(self.err(
                            *line,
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
                        format!(
                            "function '{}' expects {} argument{} but got {}",
                            name,
                            sig.params.len(),
                            if sig.params.len() == 1 { "" } else { "s" },
                            args.len()
                        ),
                    ));
                }
                let mut ir_args = Vec::new();
                let mut arg_tys = Vec::new();
                for arg in args.iter() {
                    let (ir_arg, arg_ty) = self.lower_expr(arg, out)?;
                    ir_args.push(ir_arg);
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
                    IrExpr::Call {
                        name: name.clone(),
                        args: ir_args,
                        ty: self.ir_ty(ret_ty),
                    },
                    ret_ty,
                ))
            }
        }
    }

    /// Lower one statement, appending its instructions to `out`.
    /// Only `main` has statements (functions are single expressions),
    /// but the code is shared.
    fn lower_stmt(&mut self, stmt: &Stmt, out: &mut Vec<IrInstr>) -> Result<(), Diagnostic> {
        match stmt {
            Stmt::Decl { name, value, line } => {
                if self.env.contains_key(name) {
                    return Err(self.err(
                        *line,
                        format!(
                            "variable '{}' is already declared (use '{} = ...' to change it, or pick another name)",
                            name, name
                        ),
                    ));
                }
                let (ir, ty) = self.lower_expr(value, out)?;
                let slot = self.alloc_slot();
                self.env.insert(name.clone(), (slot, ty));
                out.push(IrInstr::Decl {
                    slot,
                    ty: self.ir_ty(ty),
                });
                out.push(IrInstr::Store { slot, value: ir });
                Ok(())
            }
            Stmt::Assign { name, value, line } => {
                let (slot, declared) = match self.env.get(name) {
                    Some((slot, ty)) => (*slot, *ty),
                    None => {
                        return Err(self.err(
                            *line,
                            format!(
                                "cannot assign to '{}': it is not declared (declare it first with '{} := ...')",
                                name, name
                            ),
                        ))
                    }
                };
                let (ir, ty) = self.lower_expr(value, out)?;
                let dd = self.describe(declared);
                let vd = self.describe(ty);
                self.unify_or(
                    ty,
                    declared,
                    *line,
                    format!("'{}' is {} but this value is {}", name, dd, vd),
                )?;
                out.push(IrInstr::Store { slot, value: ir });
                Ok(())
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                line,
            } => {
                let (cond_ir, cond_ty) = self.lower_expr(cond, out)?;
                let cd = self.describe(cond_ty);
                self.unify_or(
                    cond_ty,
                    Ty::Bool,
                    *line,
                    format!("'if' needs a true/false condition (found {})", cd),
                )?;
                let mut then_out = Vec::new();
                for s in then_body {
                    self.lower_stmt(s, &mut then_out)?;
                }
                let mut else_out = Vec::new();
                for s in else_body {
                    self.lower_stmt(s, &mut else_out)?;
                }
                out.push(IrInstr::If {
                    cond: cond_ir,
                    then_body: then_out,
                    else_body: else_out,
                });
                Ok(())
            }
            Stmt::While { cond, body, line } => {
                // The condition is lowered into its own list, because
                // it is re-evaluated on every iteration: if the
                // condition contains an `if` value, its temporary
                // must be re-set each time around the loop.
                let mut cond_out = Vec::new();
                let (cond_ir, cond_ty) = self.lower_expr(cond, &mut cond_out)?;
                let cd = self.describe(cond_ty);
                self.unify_or(
                    cond_ty,
                    Ty::Bool,
                    *line,
                    format!("'while' needs a true/false condition (found {})", cd),
                )?;
                let mut body_out = Vec::new();
                for s in body {
                    self.lower_stmt(s, &mut body_out)?;
                }
                out.push(IrInstr::While {
                    cond_instrs: cond_out,
                    cond: cond_ir,
                    body: body_out,
                });
                Ok(())
            }
            Stmt::Print { expr, .. } => {
                let (ir, ty) = self.lower_expr(expr, out)?;
                if matches!(self.resolve(ty), Ty::Unknown | Ty::Var(_)) {
                    return Err(self.err(
                        expr_line(expr),
                        "cannot print a value of unknown type (nothing pinned its type down — print a number, a string, or true/false instead)",
                    ));
                }
                out.push(IrInstr::Print { value: ir });
                Ok(())
            }
        }
    }

    /// Check one `=>` function: fresh scope, parameters in slots,
    /// body expression unified with the return variable.
    fn check_function(&mut self, func: &FnDef) -> Result<IrFunction, Diagnostic> {
        let sig = self
            .sigs
            .get(&func.name)
            .expect("signatures are created for every function before checking")
            .clone();
        self.env.clear();
        self.next_slot = 0;
        let mut param_slots = Vec::new();
        for (param, ty) in func.params.iter().zip(sig.params.iter()) {
            let slot = self.alloc_slot();
            self.env.insert(param.clone(), (slot, *ty));
            param_slots.push(slot);
        }
        let body_expr = match &func.body {
            FnBody::Expr(e) => e,
            FnBody::Block(_) => {
                return Err(self.err(
                    func.line,
                    format!(
                        "internal error: function '{}' has a block body (only 'main' does)",
                        func.name
                    ),
                ))
            }
        };
        let mut body = Vec::new();
        let (ret_ir, ret_ty) = self.lower_expr(body_expr, &mut body)?;
        let rd = self.describe(ret_ty);
        let sd = self.describe(sig.ret);
        self.unify_or(
            ret_ty,
            sig.ret,
            func.line,
            format!(
                "function '{}' returns {} but a call treats it as {}",
                func.name, rd, sd
            ),
        )?;
        Ok(IrFunction {
            name: func.name.clone(),
            params: param_slots,
            body,
            ret: Some(ret_ir),
        })
    }

    /// Check `main`: fresh scope, block body, no return value.
    fn check_main(&mut self, main_fn: &FnDef) -> Result<IrFunction, Diagnostic> {
        self.env.clear();
        self.next_slot = 0;
        let stmts = match &main_fn.body {
            FnBody::Block(s) => s,
            FnBody::Expr(_) => {
                return Err(self.err(
                    main_fn.line,
                    "internal error: 'main' has an expression body (it needs a block)",
                ))
            }
        };
        let mut body = Vec::new();
        for stmt in stmts {
            self.lower_stmt(stmt, &mut body)?;
        }
        Ok(IrFunction {
            name: "main".to_string(),
            params: Vec::new(),
            body,
            ret: None,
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

/// The line an expression came from, for diagnostics that point at a
/// whole expression (today only: printing an unknown-typed value).
fn expr_line(expr: &Expr) -> usize {
    match expr {
        Expr::IntLit { line, .. } => *line,
        Expr::StrLit { line, .. } => *line,
        Expr::BoolLit { line, .. } => *line,
        Expr::Var { line, .. } => *line,
        Expr::Unary { line, .. } => *line,
        Expr::Binary { line, .. } => *line,
        Expr::If { line, .. } => *line,
        Expr::Call { line, .. } => *line,
    }
}

/// Typecheck an AST program and lower it to Grass IR. Returns the
/// diagnostics on the first problem found (v0.3 reports one error at
/// a time, clearly, rather than a cascade of guesses).
///
/// Checking order matters for inference: signatures first (fresh
/// variables for every parameter and return), then each function body
/// in definition order, then `main`. A call unifies its arguments
/// with the callee's parameter variables, so by the time `main` is
/// checked, every function's types are as pinned down as the program
/// allows.
pub fn typecheck_and_lower(file: &str, prog: &Program) -> Result<IrModule, Vec<Diagnostic>> {
    if prog.main_fn.name != "main" {
        return Err(vec![Diagnostic::new(
            file,
            prog.main_fn.line,
            1,
            "internal error: expected fn main",
        )]);
    }
    let mut checker = Checker::new(file);
    for func in &prog.functions {
        let params = func.params.iter().map(|_| checker.fresh_var()).collect();
        let ret = checker.fresh_var();
        checker.sigs.insert(func.name.clone(), FnSig { params, ret });
    }
    let mut ir_functions = Vec::new();
    for func in &prog.functions {
        let ir_func = checker.check_function(func).map_err(|d| vec![d])?;
        ir_functions.push(ir_func);
    }
    let main_ir = checker.check_main(&prog.main_fn).map_err(|d| vec![d])?;
    ir_functions.push(main_ir);
    Ok(IrModule {
        functions: ir_functions,
    })
}
