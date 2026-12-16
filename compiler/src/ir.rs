//! Grass IR: slot-based instructions between the RC placement pass
//! (`rc.rs`, HIR -> IR) and codegen (IR -> Cranelift).
//!
//! Memory model (v2.0.0, reference counting): every array block is
//! `[refcount][length][depth][elem0]...`. Retain/release are
//! explicit instructions inserted by the placement pass at syntactic
//! sites; codegen transcribes them. Values whose type is not proven
//! (polymorphic parameter/local/return/element) travel with a
//! runtime depth tag in a second slot: -1 = scalar/string (not
//! counted), >= 0 = array of that depth. Conditional retain/release
//! consult the tag. See OWNERSHIP-FOUNDATION.md §6 for the
//! invariant and placement table.

pub use crate::types::IrType;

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

/// How a new container's header depth is computed at runtime.
#[derive(Debug, Clone)]
pub enum DepthSpec {
    /// Statically known depth (element type proven).
    Const(i64),
    /// From an element's depth tag: tag >= 0 ? tag + 1 : 0.
    FromTag(usize),
    /// push: max(base depth, value tag depth).
    MaxBaseTag { base: Box<IrExpr>, tag: usize },
    /// index-assign: max(old depth, value tag depth).
    MaxOldTag(usize),
}

#[derive(Debug, Clone)]
pub enum IrExpr {
    Int(i64),
    Str(String),
    Bool(bool),
    Var {
        slot: usize,
        ty: IrType,
    },
    Neg(Box<IrExpr>),
    Bin {
        op: IrBinOp,
        left: Box<IrExpr>,
        right: Box<IrExpr>,
        ty: IrType,
    },
    // Calls materialise via IrInstr::CallStore (value+tag slots),
    // never as a bare expression.
    /// Indexing: bounds-checked load of an element.
    Index {
        array: Box<IrExpr>,
        index: Box<IrExpr>,
        ty: IrType,
    },
    Len {
        value: Box<IrExpr>,
        is_string: bool,
    },
    /// Depth tag of an element: container depth > 0 ? depth - 1 : -1.
    /// `array` is the container slot holding the block pointer.
    TagFromDepth {
        array_slot: usize,
    },
    /// Static depth tag for a proven array value: load header depth.
    DepthOf {
        slot: usize,
    },
}

impl IrExpr {
    pub fn ty(&self) -> IrType {
        match self {
            IrExpr::Int(_) => IrType::Int,
            IrExpr::Str(_) => IrType::Str,
            IrExpr::Bool(_) => IrType::Bool,
            IrExpr::Var { ty, .. } => ty.clone(),
            IrExpr::Neg(_) => IrType::Int,
            IrExpr::Bin { ty, .. } => ty.clone(),
            IrExpr::Index { ty, .. } => ty.clone(),
            IrExpr::Len { .. } => IrType::Int,
            IrExpr::TagFromDepth { .. } | IrExpr::DepthOf { .. } => IrType::Int,
        }
    }
}

#[derive(Debug, Clone)]
pub enum IrInstr {
    Store {
        slot: usize,
        value: IrExpr,
    },
    /// Retain the array pointer in a slot (null-safe).
    Retain {
        slot: usize,
    },
    /// Release the array pointer in a slot (null-safe, recursive).
    Release {
        slot: usize,
    },
    /// Retain slot value iff tag slot >= 0.
    RetainCond {
        slot: usize,
        tag: usize,
    },
    /// Release slot value iff tag slot >= 0.
    ReleaseCond {
        slot: usize,
        tag: usize,
    },
    /// Call returning (value, tag) into slots.
    CallStore {
        slot: usize,
        tag: Option<usize>,
        name: String,
        args: Vec<IrExpr>,
    },
    /// Allocate an array literal into a slot: header rc=1, length,
    /// depth per spec; elements already retained/transferred by
    /// the placement pass.
    ArrayLit {
        slot: usize,
        elems: Vec<IrExpr>,
        depth: DepthSpec,
    },
    /// push: grown copy into a slot. Copies header+elements,
    /// retains copied elements when base depth > 0, stores value
    /// (already retained/transferred), sets rc=1, length+1, depth.
    Push {
        slot: usize,
        base: IrExpr,
        value: IrExpr,
        depth: DepthSpec,
    },
    /// Bounds check for slot[index]; exits 1 with message if bad.
    BoundsCheck {
        slot: usize,
        index: IrExpr,
    },
    /// slot[index] = value, with old-element release and depth
    /// update. Bounds already checked by a preceding BoundsCheck.
    /// `depth` is the new header depth spec, or None to keep.
    IndexStore {
        slot: usize,
        index: IrExpr,
        value: IrExpr,
        depth: Option<DepthSpec>,
    },
    Print {
        value: IrExpr,
    },
    If {
        cond: IrExpr,
        then_body: Vec<IrInstr>,
        else_body: Vec<IrInstr>,
    },
    While {
        cond_instrs: Vec<IrInstr>,
        cond: IrExpr,
        body: Vec<IrInstr>,
    },
    Break,
    Continue,
    /// Return value, plus tag word when the function's return is
    /// unproven.
    Return {
        value: IrExpr,
        tag: Option<IrExpr>,
    },
}

/// One parameter: value slot, plus tag slot when unproven.
#[derive(Debug, Clone)]
pub struct IrParam {
    pub slot: usize,
    pub tag: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct IrFunction {
    pub name: String,
    pub params: Vec<IrParam>,
    /// True when the return value carries a depth tag word.
    pub ret_tag: bool,
    pub body: Vec<IrInstr>,
}

#[derive(Debug, Clone)]
pub struct IrModule {
    pub functions: Vec<IrFunction>,
}
