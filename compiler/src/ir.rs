//! Grass IR: the compiler's own intermediate representation, plus
//! the lowering pass from HIR.
//!
//! WHY a separate IR instead of lowering the HIR straight to
//! Cranelift: the HIR is meaning with names (how the programmer's
//! values relate); the IR is meaning with slots (what the machine
//! does). Lowering assigns every variable and temporary a stack
//! slot, so codegen never has to resolve a name. The typechecker
//! lives in `types.rs` since v0.4: it walks the AST, proves every
//! value has a known type, and only then does this module lower the
//! HIR. A program that typechecks can always be compiled.
//!
//! Values live in stack slots (one per variable, function-wide
//! scope). Control flow is explicit blocks, not gotos: `If` and
//! `While` carry their bodies as nested instruction lists, and
//! `While` carries the instructions that compute its condition,
//! because the condition is re-evaluated on every iteration.

use std::collections::HashMap;

use crate::types::{HirBody, HirExpr, HirFunction, HirModule, HirStmt};
pub use crate::types::IrType;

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
    /// An array literal `[1, 2, 3]` (v0.5): codegen allocates it on
    /// the heap. `ty` is the array type.
    ArrayLit { elems: Vec<IrExpr>, ty: IrType },
    /// Indexing `a[i]` (v0.5). `ty` is the element type; codegen
    /// emits the bounds check.
    Index {
        array: Box<IrExpr>,
        index: Box<IrExpr>,
        ty: IrType,
    },
    /// The builtin `len(x)` (v0.5): array length or string length.
    Len { value: Box<IrExpr>, is_string: bool },
}

impl IrExpr {
    /// The type of this value. Codegen reads it to decide how to
    /// print a value and how to store it.
    pub fn ty(&self) -> IrType {
        match self {
            IrExpr::Int(_) => IrType::Int,
            IrExpr::Str(_) => IrType::Str,
            IrExpr::Bool(_) => IrType::Bool,
            IrExpr::Var { ty, .. } => ty.clone(),
            IrExpr::Neg(_) => IrType::Int,
            IrExpr::Bin { ty, .. } => ty.clone(),
            IrExpr::Call { ty, .. } => ty.clone(),
            IrExpr::ArrayLit { ty, .. } => ty.clone(),
            IrExpr::Index { ty, .. } => ty.clone(),
            IrExpr::Len { .. } => IrType::Int,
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
    /// `a[i] = value` — assign to an array element (v0.5). `slot`
    /// holds the array pointer; codegen emits the bounds check.
    IndexAssign {
        slot: usize,
        index: IrExpr,
        value: IrExpr,
    },
    /// `print(value)` — a number, a string, true/false, or an array
    /// of those.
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

/// The lowering pass: HIR (names + types) -> IR (slots + instructions).
/// One instance per program; the environment is reset per function.
/// Lowering cannot fail: the typechecker already proved every
/// variable exists, every call matches, and every value has a type —
/// so a missing slot here is an internal error, not a user error.
struct Lower {
    /// The current function's variables: name -> stack slot.
    /// Reset for every function; slots are per-function.
    env: HashMap<String, usize>,
    next_slot: usize,
}

impl Lower {
    fn new() -> Self {
        Lower {
            env: HashMap::new(),
            next_slot: 0,
        }
    }

    fn alloc_slot(&mut self) -> usize {
        let slot = self.next_slot;
        self.next_slot += 1;
        slot
    }

    /// Lower an expression, appending any instructions it needs
    /// (only `if` values need any: a temporary slot plus an `If`)
    /// to `out`. Returns the value.
    fn lower_expr(&mut self, expr: &HirExpr, out: &mut Vec<IrInstr>) -> IrExpr {
        match expr {
            HirExpr::Int(value) => IrExpr::Int(*value),
            HirExpr::Str(value) => IrExpr::Str(value.clone()),
            HirExpr::Bool(value) => IrExpr::Bool(*value),
            HirExpr::Var { name, ty } => {
                let slot = *self
                    .env
                    .get(name)
                    .expect("typechecker proved the variable exists");
                IrExpr::Var { slot, ty: ty.clone() }
            }
            HirExpr::Neg(inner) => IrExpr::Neg(Box::new(self.lower_expr(inner, out))),
            HirExpr::Bin {
                op,
                left,
                right,
                ty,
            } => {
                let l = self.lower_expr(left, out);
                let r = self.lower_expr(right, out);
                let ir_op = match op {
                    crate::types::HirBinOp::Add => IrBinOp::Add,
                    crate::types::HirBinOp::Sub => IrBinOp::Sub,
                    crate::types::HirBinOp::Mul => IrBinOp::Mul,
                    crate::types::HirBinOp::Div => IrBinOp::Div,
                    crate::types::HirBinOp::Mod => IrBinOp::Mod,
                    crate::types::HirBinOp::Eq => IrBinOp::Eq,
                    crate::types::HirBinOp::Ne => IrBinOp::Ne,
                    crate::types::HirBinOp::Lt => IrBinOp::Lt,
                    crate::types::HirBinOp::Le => IrBinOp::Le,
                    crate::types::HirBinOp::Gt => IrBinOp::Gt,
                    crate::types::HirBinOp::Ge => IrBinOp::Ge,
                };
                IrExpr::Bin {
                    op: ir_op,
                    left: Box::new(l),
                    right: Box::new(r),
                    ty: ty.clone(),
                }
            }
            HirExpr::If {
                cond,
                then_expr,
                else_expr,
                ty,
            } => {
                let cond_ir = self.lower_expr(cond, out);
                // Each branch lowers into its own list, so a nested
                // `if` value inside a branch lands inside that branch.
                let mut then_out = Vec::new();
                let then_ir = self.lower_expr(then_expr, &mut then_out);
                let mut else_out = Vec::new();
                let else_ir = self.lower_expr(else_expr, &mut else_out);
                let temp = self.alloc_slot();
                then_out.push(IrInstr::Store {
                    slot: temp,
                    value: then_ir,
                });
                else_out.push(IrInstr::Store {
                    slot: temp,
                    value: else_ir,
                });
                out.push(IrInstr::Decl { slot: temp, ty: ty.clone() });
                out.push(IrInstr::If {
                    cond: cond_ir,
                    then_body: then_out,
                    else_body: else_out,
                });
                IrExpr::Var { slot: temp, ty: ty.clone() }
            }
            HirExpr::Call { name, args, ty } => {
                let mut ir_args = Vec::new();
                for arg in args {
                    ir_args.push(self.lower_expr(arg, out));
                }
                IrExpr::Call {
                    name: name.clone(),
                    args: ir_args,
                    ty: ty.clone(),
                }
            }
            HirExpr::ArrayLit { elems, ty } => {
                let mut ir_elems = Vec::new();
                for elem in elems {
                    ir_elems.push(self.lower_expr(elem, out));
                }
                IrExpr::ArrayLit {
                    elems: ir_elems,
                    ty: ty.clone(),
                }
            }
            HirExpr::Index { array, index, ty } => {
                let ir_array = self.lower_expr(array, out);
                let ir_index = self.lower_expr(index, out);
                IrExpr::Index {
                    array: Box::new(ir_array),
                    index: Box::new(ir_index),
                    ty: ty.clone(),
                }
            }
            HirExpr::Len { value, is_string } => {
                let ir_value = self.lower_expr(value, out);
                IrExpr::Len {
                    value: Box::new(ir_value),
                    is_string: *is_string,
                }
            }
        }
    }

    /// Lower one statement, appending its instructions to `out`.
    fn lower_stmt(&mut self, stmt: &HirStmt, out: &mut Vec<IrInstr>) {
        match stmt {
            HirStmt::Decl { name, value, .. } => {
                // The declared type comes from the HIR, not the
                // lowered value — they agree, but reading it here
                // keeps `HirExpr::ty` honest.
                let ty = value.ty();
                let ir = self.lower_expr(value, out);
                let slot = self.alloc_slot();
                self.env.insert(name.clone(), slot);
                out.push(IrInstr::Decl { slot, ty });
                out.push(IrInstr::Store { slot, value: ir });
            }
            HirStmt::Assign { name, value } => {
                let slot = *self
                    .env
                    .get(name)
                    .expect("typechecker proved the variable exists");
                let ir = self.lower_expr(value, out);
                out.push(IrInstr::Store { slot, value: ir });
            }
            HirStmt::IndexAssign { name, index, value } => {
                let slot = *self
                    .env
                    .get(name)
                    .expect("typechecker proved the variable exists");
                let ir_index = self.lower_expr(index, out);
                let ir_value = self.lower_expr(value, out);
                out.push(IrInstr::IndexAssign {
                    slot,
                    index: ir_index,
                    value: ir_value,
                });
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let cond_ir = self.lower_expr(cond, out);
                let mut then_out = Vec::new();
                for s in then_body {
                    self.lower_stmt(s, &mut then_out);
                }
                let mut else_out = Vec::new();
                for s in else_body {
                    self.lower_stmt(s, &mut else_out);
                }
                out.push(IrInstr::If {
                    cond: cond_ir,
                    then_body: then_out,
                    else_body: else_out,
                });
            }
            HirStmt::While { cond, body } => {
                // The condition is lowered into its own list, because
                // it is re-evaluated on every iteration: if the
                // condition contains an `if` value, its temporary
                // must be re-set each time around the loop.
                let mut cond_out = Vec::new();
                let cond_ir = self.lower_expr(cond, &mut cond_out);
                let mut body_out = Vec::new();
                for s in body {
                    self.lower_stmt(s, &mut body_out);
                }
                out.push(IrInstr::While {
                    cond_instrs: cond_out,
                    cond: cond_ir,
                    body: body_out,
                });
            }
            HirStmt::Print { value } => {
                let ir = self.lower_expr(value, out);
                out.push(IrInstr::Print { value: ir });
            }
        }
    }

    /// Lower one HIR function: parameters get slots first (in
    /// order — codegen stores the incoming arguments there), then
    /// the body.
    fn lower_function(&mut self, func: &HirFunction) -> IrFunction {
        self.env.clear();
        self.next_slot = 0;
        let mut param_slots = Vec::new();
        for param in &func.params {
            let slot = self.alloc_slot();
            self.env.insert(param.clone(), slot);
            param_slots.push(slot);
        }
        let mut body = Vec::new();
        let ret = match &func.body {
            HirBody::Block(stmts) => {
                for stmt in stmts {
                    self.lower_stmt(stmt, &mut body);
                }
                None
            }
            HirBody::Expr(expr) => Some(self.lower_expr(expr, &mut body)),
        };
        IrFunction {
            name: func.name.clone(),
            params: param_slots,
            body,
            ret,
        }
    }
}

/// Lower a typechecked HIR module to Grass IR.
pub fn lower(module: &HirModule) -> IrModule {
    let mut lower = Lower::new();
    let functions = module
        .functions
        .iter()
        .map(|f| lower.lower_function(f))
        .collect();
    IrModule { functions }
}
