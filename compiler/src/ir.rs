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
//! v0.2 types are deliberately tiny: 64-bit integers, strings, and
//! booleans. There is no inference beyond "the value's type is what
//! its expression says" — `x := 1` makes `x` an integer, full stop.
//! Variables live in stack slots (one per variable, function-wide
//! scope); a variable's type is fixed at declaration and checked on
//! every assignment.

use std::collections::HashMap;

use crate::ast::{BinOp, Expr, Program, Stmt, UnaryOp};
use crate::diag::Diagnostic;

/// A v0.2 value type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrType {
    Int,
    Str,
    Bool,
}

impl IrType {
    fn describe(self) -> &'static str {
        match self {
            IrType::Int => "a number",
            IrType::Str => "a string",
            IrType::Bool => "true/false",
        }
    }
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

/// One IR function: a name and a flat list of instructions.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct IrFunction {
    pub name: String,
    pub body: Vec<IrInstr>,
}

/// A whole IR module: the functions of one program.
#[derive(Debug, Clone)]
pub struct IrModule {
    pub functions: Vec<IrFunction>,
}

/// The typechecker + lowering pass. One instance per program.
/// Type errors point at the line the value came from; the column is
/// 1 because the AST carries lines, not columns (v0.2 limitation,
/// documented in BUILD-REPORT) — the message always names the
/// variable or operator involved, so the line is enough to find it.
struct Checker<'a> {
    file: &'a str,
    /// Variable name -> (stack slot, declared type).
    env: HashMap<String, (usize, IrType)>,
    next_slot: usize,
}

impl<'a> Checker<'a> {
    fn new(file: &'a str) -> Self {
        Checker {
            file,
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

    /// Lower an expression, appending any instructions it needs
    /// (only `if` values need any: a temporary slot plus an `If`)
    /// to `out`. Returns the value and its type.
    fn lower_expr(
        &mut self,
        expr: &Expr,
        out: &mut Vec<IrInstr>,
    ) -> Result<(IrExpr, IrType), Diagnostic> {
        match expr {
            Expr::IntLit { value, .. } => Ok((IrExpr::Int(*value), IrType::Int)),
            Expr::StrLit { value, .. } => Ok((IrExpr::Str(value.clone()), IrType::Str)),
            Expr::BoolLit { value, .. } => Ok((IrExpr::Bool(*value), IrType::Bool)),
            Expr::Var { name, line } => match self.env.get(name) {
                Some((slot, ty)) => Ok((
                    IrExpr::Var {
                        slot: *slot,
                        ty: *ty,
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
                match (op, ty) {
                    (UnaryOp::Neg, IrType::Int) => Ok((IrExpr::Neg(Box::new(value)), IrType::Int)),
                    (UnaryOp::Neg, other) => Err(self.err(
                        *line,
                        format!(
                            "cannot negate {} (only numbers can be negated with '-')",
                            other.describe()
                        ),
                    )),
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
                        if lt == IrType::Int && rt == IrType::Int {
                            Ok((
                                IrExpr::Bin {
                                    op: ir_op,
                                    left: Box::new(l),
                                    right: Box::new(r),
                                    ty: IrType::Int,
                                },
                                IrType::Int,
                            ))
                        } else {
                            Err(self.err(
                                *line,
                                format!(
                                    "'{}' needs numbers on both sides (found {} and {})",
                                    op_str(*op),
                                    lt.describe(),
                                    rt.describe()
                                ),
                            ))
                        }
                    }
                    // Equality needs the same type on both sides, and
                    // only numbers and booleans can be compared: v0.2
                    // has no string comparison (no `strcmp` yet).
                    BinOp::Eq | BinOp::Ne => {
                        if lt != rt {
                            Err(self.err(
                                *line,
                                format!(
                                    "'{}' needs the same type on both sides (found {} and {})",
                                    op_str(*op),
                                    lt.describe(),
                                    rt.describe()
                                ),
                            ))
                        } else if lt == IrType::Str {
                            Err(self.err(
                                *line,
                                format!(
                                    "v0.2 cannot compare strings with '{}' (only numbers and true/false)",
                                    op_str(*op)
                                ),
                            ))
                        } else {
                            Ok((
                                IrExpr::Bin {
                                    op: ir_op,
                                    left: Box::new(l),
                                    right: Box::new(r),
                                    ty: IrType::Bool,
                                },
                                IrType::Bool,
                            ))
                        }
                    }
                    // Ordering needs numbers on both sides.
                    BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        if lt == IrType::Int && rt == IrType::Int {
                            Ok((
                                IrExpr::Bin {
                                    op: ir_op,
                                    left: Box::new(l),
                                    right: Box::new(r),
                                    ty: IrType::Bool,
                                },
                                IrType::Bool,
                            ))
                        } else {
                            Err(self.err(
                                *line,
                                format!(
                                    "'{}' needs numbers on both sides (found {} and {})",
                                    op_str(*op),
                                    lt.describe(),
                                    rt.describe()
                                ),
                            ))
                        }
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
                if cond_ty != IrType::Bool {
                    return Err(self.err(
                        *line,
                        format!(
                            "'if' needs a true/false condition (found {})",
                            cond_ty.describe()
                        ),
                    ));
                }
                // Each branch lowers into its own list, so a nested
                // `if` value inside a branch lands inside that branch.
                let mut then_out = Vec::new();
                let (then_ir, then_ty) = self.lower_expr(then_expr, &mut then_out)?;
                let mut else_out = Vec::new();
                let (else_ir, else_ty) = self.lower_expr(else_expr, &mut else_out)?;
                if then_ty != else_ty {
                    return Err(self.err(
                        *line,
                        format!(
                            "the two sides of 'if' must have the same type (found {} and {})",
                            then_ty.describe(),
                            else_ty.describe()
                        ),
                    ));
                }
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
                    ty: then_ty,
                });
                out.push(IrInstr::If {
                    cond: cond_ir,
                    then_body: then_out,
                    else_body: else_out,
                });
                Ok((
                    IrExpr::Var {
                        slot: temp,
                        ty: then_ty,
                    },
                    then_ty,
                ))
            }
        }
    }

    /// Lower one statement, appending its instructions to `out`.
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
                out.push(IrInstr::Decl { slot, ty });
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
                if ty != declared {
                    return Err(self.err(
                        *line,
                        format!(
                            "'{}' is {} but this value is {}",
                            name,
                            declared.describe(),
                            ty.describe()
                        ),
                    ));
                }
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
                if cond_ty != IrType::Bool {
                    return Err(self.err(
                        *line,
                        format!(
                            "'if' needs a true/false condition (found {})",
                            cond_ty.describe()
                        ),
                    ));
                }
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
                if cond_ty != IrType::Bool {
                    return Err(self.err(
                        *line,
                        format!(
                            "'while' needs a true/false condition (found {})",
                            cond_ty.describe()
                        ),
                    ));
                }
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
                let (ir, _) = self.lower_expr(expr, out)?;
                out.push(IrInstr::Print { value: ir });
                Ok(())
            }
        }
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

/// Typecheck an AST program and lower it to Grass IR. Returns the
/// diagnostics on the first problem found (v0.2 reports one error at
/// a time, clearly, rather than a cascade of guesses).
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
    let mut body = Vec::new();
    for stmt in &prog.main_fn.body {
        checker.lower_stmt(stmt, &mut body).map_err(|d| vec![d])?;
    }
    Ok(IrModule {
        functions: vec![IrFunction {
            name: "main".to_string(),
            body,
        }],
    })
}
