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
//!
//! Since v0.6 the HIR arriving here has been through ownership
//! analysis (`borrow.rs`): moves, drops and owned temporaries are
//! explicit, and lowering turns them into `MoveVar` reads, `Drop`
//! instructions and temporary slots freed at statement end.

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
    And,
    Or,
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
    /// A consuming read of a variable's slot (v0.6 move): load the
    /// pointer, then null the slot so the variable's drop frees
    /// nothing — ownership has moved to the consumer.
    MoveVar { slot: usize, ty: IrType },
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
    /// A shallow copy of an array block (v0.7 policy "clone").
    Clone(Box<IrExpr>, IrType),
    /// Deep clone, then free the source outer block (SEC9-4).
    CloneFree(Box<IrExpr>, IrType),
    /// Deep clone an index-chain element, freeing every level
    /// block of the chain (SEC9-4).
    CloneChain {
        base: Box<IrExpr>,
        indices: Vec<IrExpr>,
        ty: IrType,
    },
    /// `push(a, v)` (v0.8): grown copy.
    Push { array: Box<IrExpr>, value: Box<IrExpr>, ty: IrType },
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
            IrExpr::MoveVar { ty, .. } => ty.clone(),
            IrExpr::Neg(_) => IrType::Int,
            IrExpr::Bin { ty, .. } => ty.clone(),
            IrExpr::Call { ty, .. } => ty.clone(),
            IrExpr::ArrayLit { ty, .. } => ty.clone(),
            IrExpr::Index { ty, .. } => ty.clone(),
            IrExpr::Len { .. } => IrType::Int,
            IrExpr::Clone(_, ty) | IrExpr::CloneFree(_, ty) => ty.clone(),
            IrExpr::CloneChain { ty, .. } => ty.clone(),
            IrExpr::Push { ty, .. } => ty.clone(),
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
    /// Free the array pointer in a slot (v0.6 drop). The slot holds
    /// NULL if the array was moved away; `free(NULL)` is a no-op.
    Drop { slot: usize },
    /// Free the array pointer in `slot` only if it differs from
    /// the pointer in `new_slot` (v0.6.1, audit L1): on reassignment
    /// the new value may BE the old array (`a = pick(a)`), and
    /// freeing it would dangle the variable; when it is a fresh
    /// array, the old one must still be freed.
    DropOld { slot: usize, new_slot: usize },
    /// Null a slot (v0.6): ownership moved through a call whose
    /// result was stored elsewhere, so this variable must not free
    /// the array at its drop.
    NullSlot { slot: usize },
    /// Null `slot` only if it holds the same pointer as
    /// `other` (audit SA10-5 conditional alias transfer).
    NullSlotIf { slot: usize, other: usize },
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
    /// `break` (v0.8): jump to the enclosing loop's exit.
    Break,
    /// `continue` (v0.8): jump to the enclosing loop's header.
    Continue,
    /// `return value` (v0.9).
    Return { value: IrExpr },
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
    /// Temporary slots holding owned temporaries (v0.6) that must be
    /// freed at the end of the enclosing statement or condition.
    pending_drops: Vec<usize>,
}

impl Lower {
    fn new() -> Self {
        Lower {
            env: HashMap::new(),
            next_slot: 0,
            pending_drops: Vec::new(),
        }
    }

    /// Emit drops for pending owned temporaries added since `mark`,
    /// newest first. The mark matters: a temporary created by an
    /// enclosing expression must not be freed by an inner
    /// construct's flush — its value is not consumed yet.
    fn flush_drops(&mut self, mark: usize, out: &mut Vec<IrInstr>) {
        for slot in self.pending_drops.drain(mark..).rev() {
            out.push(IrInstr::Drop { slot });
        }
    }

    /// If owned temporaries were created since `mark`, materialise
    /// `value` into a slot first so their drops can run after it is
    /// computed but before it is consumed (a condition, a return
    /// value).
    fn materialise(&mut self, mark: usize, value: IrExpr, out: &mut Vec<IrInstr>) -> IrExpr {
        if self.pending_drops.len() == mark {
            return value;
        }
        let ty = value.ty();
        let slot = self.alloc_slot();
        out.push(IrInstr::Decl { slot, ty: ty.clone() });
        out.push(IrInstr::Store { slot, value });
        self.flush_drops(mark, out);
        IrExpr::Var { slot, ty }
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
            HirExpr::Var { name, ty, mv, .. } => {
                let slot = *self
                    .env
                    .get(name)
                    .expect("typechecker proved the variable exists");
                if *mv {
                    IrExpr::MoveVar { slot, ty: ty.clone() }
                } else {
                    IrExpr::Var { slot, ty: ty.clone() }
                }
            }
            HirExpr::OwnedTemp(inner) => {
                // A fresh array nobody owns: store it in a temporary
                // slot and free it when the enclosing statement (or
                // condition) finishes.
                let ty = inner.ty();
                let ir = self.lower_expr(inner, out);
                let slot = self.alloc_slot();
                out.push(IrInstr::Decl { slot, ty: ty.clone() });
                out.push(IrInstr::Store { slot, value: ir });
                self.pending_drops.push(slot);
                IrExpr::Var { slot, ty }
            }
            HirExpr::Neg(inner) => IrExpr::Neg(Box::new(self.lower_expr(inner, out))),
            HirExpr::Clone(inner) => {
                let ty = inner.ty();
                IrExpr::Clone(Box::new(self.lower_expr(inner, out)), ty)
            }
            HirExpr::CloneFree(inner) => {
                let ty = inner.ty();
                IrExpr::CloneFree(Box::new(self.lower_expr(inner, out)), ty)
            }
            HirExpr::CloneChain { base, indices, ty } => IrExpr::CloneChain {
                base: Box::new(self.lower_expr(base, out)),
                indices: indices.iter().map(|i| self.lower_expr(i, out)).collect(),
                ty: ty.clone(),
            },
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
                    crate::types::HirBinOp::And => IrBinOp::And,
                    crate::types::HirBinOp::Or => IrBinOp::Or,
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
                ..
            } => {
                let mark = self.pending_drops.len();
                let cond_ir = self.lower_expr(cond, out);
                let cond_ir = self.materialise(mark, cond_ir, out);
                // Each branch lowers into its own list, so a nested
                // `if` value inside a branch lands inside that branch.
                // Owned temporaries created inside a branch are freed
                // inside that branch, after its value is stored.
                let temp = self.alloc_slot();
                let mark = self.pending_drops.len();
                let mut then_out = Vec::new();
                let then_ir = self.lower_expr(then_expr, &mut then_out);
                then_out.push(IrInstr::Store {
                    slot: temp,
                    value: then_ir,
                });
                self.flush_drops(mark, &mut then_out);
                let mut else_out = Vec::new();
                let else_ir = self.lower_expr(else_expr, &mut else_out);
                else_out.push(IrInstr::Store {
                    slot: temp,
                    value: else_ir,
                });
                self.flush_drops(mark, &mut else_out);
                out.push(IrInstr::Decl { slot: temp, ty: ty.clone() });
                out.push(IrInstr::If {
                    cond: cond_ir,
                    then_body: then_out,
                    else_body: else_out,
                });
                IrExpr::Var { slot: temp, ty: ty.clone() }
            }
            HirExpr::Call { name, args, ty, .. } => {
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
            HirExpr::Push { array, value, ty } => IrExpr::Push {
                array: Box::new(self.lower_expr(array, out)),
                value: Box::new(self.lower_expr(value, out)),
                ty: ty.clone(),
            },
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
        let mark = self.pending_drops.len();
        match stmt {
            HirStmt::Decl {
                name,
                value,
                drop_old,
                ..
            } => {
                // The declared type comes from the HIR, not the
                // lowered value — they agree, but reading it here
                // keeps `HirExpr::ty` honest.
                let ty = value.ty();
                let slot = self.alloc_slot();
                self.env.insert(name.clone(), slot);
                let ir = self.lower_expr(value, out);
                // A declaration inside a loop body re-executes: drop
                // the previous iteration's array. The new value is
                // materialised first, because computing it may read
                // (or move) the very slot being dropped.
                let ir = if *drop_old {
                    let temp = self.alloc_slot();
                    out.push(IrInstr::Decl { slot: temp, ty: ty.clone() });
                    out.push(IrInstr::Store { slot: temp, value: ir });
                    out.push(IrInstr::Drop { slot });
                    IrExpr::Var { slot: temp, ty: ty.clone() }
                } else {
                    ir
                };
                out.push(IrInstr::Decl { slot, ty });
                out.push(IrInstr::Store { slot, value: ir });
            }
            HirStmt::Assign {
                name,
                value,
                drop_old,
                ..
            } => {
                let slot = *self
                    .env
                    .get(name)
                    .expect("typechecker proved the variable exists");
                let ir = self.lower_expr(value, out);
                // Drop the old array before storing the new one,
                // materialising the new value first: `a = wrap(a)`
                // moves `a` while computing the right-hand side, so
                // by drop time the slot is already NULL.
                let ir = if *drop_old {
                    let ty = ir.ty();
                    let temp = self.alloc_slot();
                    out.push(IrInstr::Decl { slot: temp, ty: ty.clone() });
                    out.push(IrInstr::Store { slot: temp, value: ir });
                    out.push(IrInstr::DropOld {
                        slot,
                        new_slot: temp,
                    });
                    IrExpr::Var { slot: temp, ty }
                } else {
                    ir
                };
                out.push(IrInstr::Store { slot, value: ir });
            }
            HirStmt::IndexAssign {
                name,
                index,
                value,
                ..
            } => {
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
                let cond_ir = self.materialise(mark, cond_ir, out);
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
                // condition contains an `if` value or an owned
                // temporary, it must be re-set (and re-freed) each
                // time around the loop.
                let mut cond_out = Vec::new();
                let cond_ir = self.lower_expr(cond, &mut cond_out);
                let cond_ir = self.materialise(mark, cond_ir, &mut cond_out);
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
            HirStmt::Return { value, drops, .. } => {
                let ir = self.lower_expr(value, out);
                let ir = self.materialise(mark, ir, out);
                // Store the value before dropping locals: a drop
                // may free the slot the value came from.
                let ty = ir.ty();
                let slot = self.alloc_slot();
                out.push(IrInstr::Decl { slot, ty: ty.clone() });
                out.push(IrInstr::Store { slot, value: ir });
                for name in drops {
                    if let Some(drop_slot) = self.env.get(name) {
                        // Conditional: free only if this slot is not
                        // the returned pointer (audit SA-4/SEC-5-1).
                        out.push(IrInstr::DropOld {
                            slot: *drop_slot,
                            new_slot: slot,
                        });
                    }
                }
                out.push(IrInstr::Return {
                    value: IrExpr::Var { slot, ty },
                });
            }
            HirStmt::Break => out.push(IrInstr::Break),
            HirStmt::Continue => out.push(IrInstr::Continue),
            HirStmt::For { var, array, elem_ty, body, .. } => {
                // Desugar to a while over a hidden index. The array
                // is materialised once into a hidden slot (so a call
                // result is not re-evaluated), the index increments
                // in the condition instructions (so `continue` still
                // advances), guarded by a first-iteration flag.
                let array_ty = array.ty();
                let array_ir = self.lower_expr(array, out);
                let arr_slot = self.alloc_slot();
                out.push(IrInstr::Decl { slot: arr_slot, ty: array_ty.clone() });
                out.push(IrInstr::Store { slot: arr_slot, value: array_ir });
                let idx_slot = self.alloc_slot();
                out.push(IrInstr::Decl { slot: idx_slot, ty: IrType::Int });
                out.push(IrInstr::Store { slot: idx_slot, value: IrExpr::Int(0) });
                let first_slot = self.alloc_slot();
                out.push(IrInstr::Decl { slot: first_slot, ty: IrType::Int });
                out.push(IrInstr::Store { slot: first_slot, value: IrExpr::Int(1) });
                let var_slot = self.alloc_slot();
                // Nested same-name `for` (audit L-A): restore the
                // outer loop variable's slot after this loop.
                let shadowed_slot = self.env.insert(var.clone(), var_slot);
                out.push(IrInstr::Decl { slot: var_slot, ty: elem_ty.clone() });
                let cond_instrs = vec![IrInstr::If {
                    cond: IrExpr::Bin {
                        op: IrBinOp::Eq,
                        left: Box::new(IrExpr::Var { slot: first_slot, ty: IrType::Int }),
                        right: Box::new(IrExpr::Int(1)),
                        ty: IrType::Bool,
                    },
                    then_body: vec![IrInstr::Store {
                        slot: first_slot,
                        value: IrExpr::Int(0),
                    }],
                    else_body: vec![IrInstr::Store {
                        slot: idx_slot,
                        value: IrExpr::Bin {
                            op: IrBinOp::Add,
                            left: Box::new(IrExpr::Var { slot: idx_slot, ty: IrType::Int }),
                            right: Box::new(IrExpr::Int(1)),
                            ty: IrType::Int,
                        },
                    }],
                }];
                let cond = IrExpr::Bin {
                    op: IrBinOp::Lt,
                    left: Box::new(IrExpr::Var { slot: idx_slot, ty: IrType::Int }),
                    right: Box::new(IrExpr::Len {
                        value: Box::new(IrExpr::Var { slot: arr_slot, ty: array_ty.clone() }),
                        is_string: false,
                    }),
                    ty: IrType::Bool,
                };
                let mut body_out = vec![IrInstr::Store {
                    slot: var_slot,
                    value: IrExpr::Index {
                        array: Box::new(IrExpr::Var { slot: arr_slot, ty: array_ty }),
                        index: Box::new(IrExpr::Var { slot: idx_slot, ty: IrType::Int }),
                        ty: elem_ty.clone(),
                    },
                }];
                for stmt in body {
                    self.lower_stmt(stmt, &mut body_out);
                }
                out.push(IrInstr::While { cond_instrs, cond, body: body_out });
                match shadowed_slot {
                    Some(slot) => {
                        self.env.insert(var.clone(), slot);
                    }
                    None => {
                        self.env.remove(var);
                    }
                }
            }
            HirStmt::Drop { name } => {
                let slot = *self
                    .env
                    .get(name)
                    .expect("borrow analysis only drops declared variables");
                out.push(IrInstr::Drop { slot });
            }
            HirStmt::MoveNull { name } => {
                let slot = *self
                    .env
                    .get(name)
                    .expect("borrow analysis only nulls declared variables");
                out.push(IrInstr::NullSlot { slot });
            }
            HirStmt::MoveNullIf { name, holder } => {
                let slot = *self
                    .env
                    .get(name)
                    .expect("borrow analysis only nulls declared variables");
                let other = *self
                    .env
                    .get(holder)
                    .expect("borrow analysis only nulls declared variables");
                out.push(IrInstr::NullSlotIf { slot, other });
            }
        }
        // Owned temporaries created by this statement die with it.
        self.flush_drops(mark, out);
    }

    /// Lower one HIR function: parameters get slots first (in
    /// order — codegen stores the incoming arguments there), then
    /// the body.
    fn lower_function(&mut self, func: &HirFunction) -> IrFunction {
        self.env.clear();
        self.next_slot = 0;
        self.pending_drops.clear();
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
                if func.name != "main" {
                    // Unreachable when the typechecker proved every
                    // path returns; a safe fallthrough regardless.
                    body.push(IrInstr::Return { value: IrExpr::Int(0) });
                }
                None
            }
            HirBody::Expr(expr) => {
                let ret = self.lower_expr(expr, &mut body);
                // Owned temporaries in the body (`len([1, 2])`) are
                // freed before returning, after the return value is
                // materialised.
                Some(self.materialise(0, ret, &mut body))
            }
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
