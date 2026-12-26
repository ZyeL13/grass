//! Grass IR: slot-based instructions between the RC placement pass
//! (`rc.rs`, HIR -> IR) and codegen (IR -> Cranelift).
//!
//! Memory model (v2.0.0 reference counting, v2.1.0 maps): every
//! container block starts `[refcount][length][shape]`. An array
//! block is `[refcount][length][shape][capacity][elem0]...`
//! (capacity word v3.9.0, CP4: `capacity >= length`, the
//! allocation holds `capacity` element words, so a push that
//! provably owns the block can append in place); a map header
//! block is
//! `[refcount][length][shape][capacity][entries][index]`, where
//! `entries` points to a separate buffer of `[key][value]` pairs
//! in insertion order (separate so insert can grow the buffer
//! without moving the header aliases point at) and `index`
//! (v3.9.0, CP4) is either null (fewer than 16 entries: linear
//! scan) or a seeded-hash open-addressing index over the entry
//! positions, `[index_capacity][slot...]` with slot = entry
//! position + 1 (0 = empty), freed with the header. Key bytes
//! are copied into map-owned allocations on insert and freed on
//! delete/drop.
//!
//! The shape word generalises v2.0.0's depth word so one release
//! helper can walk arrays and maps nested in any order. A value's
//! shape tag is -1 for a scalar/string (not counted) and >= 0 for
//! a container. A block's header shape is bounded to 0..=3:
//! `kind` (0 = array, 1 = map) plus 2 when its children are
//! counted references — Array(Int) = 0, Map(Int) = 1,
//! Array(Array(Int)) = 2, Map(Array(Int)) = 3, and deeper nesting
//! keeps the same values, because release only needs this block's
//! kind and child counted-ness: it recurses through each child's
//! own header (see OWNERSHIP-FOUNDATION.md §7). The pre-v2.1.2
//! encoding was exponential in depth and overflowed i64 at ~62
//! nesting levels, silently leaking inner blocks (audit F2);
//! the bounded encoding is exact at every depth. Values whose
//! type is not proven travel with a tag in a second
//! slot/argument/return word; conditional retain/release consult
//! only its sign. See OWNERSHIP-FOUNDATION.md §6 for the
//! invariant and placement table.

pub use crate::ast::{HttpOp, JsonOp, SysOp};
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

/// How a container's header shape is computed at runtime.
#[derive(Debug, Clone)]
pub enum ShapeSpec {
    /// Statically known shape (element/value type proven).
    Const(i64),
    /// From a child value's shape tag: `kind + 2` when the tag
    /// proves a counted child (tag >= 0), else `kind`, where kind
    /// is 0 for an array, 1 for a map.
    FromTag { tag: usize, is_map: bool },
}

#[derive(Debug, Clone)]
pub enum IrExpr {
    Int(i64),
    /// An f64 float literal (v3.10, CP5): codegen stores its
    /// bit pattern in the scalar word.
    Float(f64),
    Str(String),
    Bool(bool),
    Var {
        slot: usize,
        ty: IrType,
    },
    Neg {
        value: Box<IrExpr>,
        is_float: bool,
    },
    Bin {
        op: IrBinOp,
        left: Box<IrExpr>,
        right: Box<IrExpr>,
        ty: IrType,
        /// Both operands are floats: emit fadd/fcmp/... (CP5).
        is_float: bool,
    },
    // Calls materialise via IrInstr::CallStore (value+tag slots),
    // never as a bare expression.
    /// Array indexing: bounds-checked load of an element.
    Index {
        array: Box<IrExpr>,
        index: Box<IrExpr>,
        ty: IrType,
    },
    /// Map lookup `m[k]`: helper call; a missing key prints
    /// `grass: key not found: "k"` and exits 1. Both operands are
    /// slots the placement pass materialised.
    MapGet {
        map_slot: usize,
        key_slot: usize,
        ty: IrType,
    },
    /// `has(m, k)`: helper call returning 0/1.
    MapHas {
        map_slot: usize,
        key_slot: usize,
    },
    /// `del(m, k)`: helper call removing in place, returning 0/1
    /// for whether the entry existed. The value stored was already
    /// released by the helper when counted.
    MapDel {
        map_slot: usize,
        key_slot: usize,
    },
    Len {
        value: Box<IrExpr>,
        is_string: bool,
    },
    /// `clone(x)` (v3.16): deep copy via the embedded clone
    /// runtime on materialised slots. `tag_slot` carries the
    /// argument's shape tag (negative = scalar/string, which
    /// the runtime returns as-is for polymorphic values;
    /// proven containers materialise with their header shape).
    /// The result is an owned (+1) reference when counted.
    Clone {
        slot: usize,
        tag_slot: usize,
        ty: IrType,
    },
    /// Shape tag of a container's child: shape >= 2 ? shape - 2
    /// : -1. The slot holds the container block pointer.
    TagFromShape {
        container_slot: usize,
    },
    /// Shape tag of a proven container value: load its header shape.
    ShapeOf {
        slot: usize,
    },
    /// A JSON builtin call (v2.2) on materialised argument slots.
    /// `ty` is the result type; a Json result is an owned (+1)
    /// reference (parse/constructors allocate it, get/at retain
    /// the child, json_set/json_push copy retaining children).
    JsonCall {
        op: JsonOp,
        args: Vec<usize>,
        ty: IrType,
    },
    /// An HTTP builtin call (v2.3) on materialised argument
    /// slots. The result is an owned (+1) JSON tree built by
    /// the embedded C runtime (http_runtime.c).
    HttpCall {
        op: HttpOp,
        args: Vec<usize>,
        ty: IrType,
    },
    /// A usable-pack builtin call (v2.4) on materialised
    /// argument slots. Container results (args array, the
    /// read/write/to_int JSON trees) are owned (+1); string
    /// results are interned scalars (see sys_runtime.c).
    SysCall {
        op: SysOp,
        args: Vec<usize>,
        ty: IrType,
    },
}

impl IrExpr {
    pub fn ty(&self) -> IrType {
        match self {
            IrExpr::Int(_) => IrType::Int,
            IrExpr::Float(_) => IrType::Float,
            IrExpr::Str(_) => IrType::Str,
            IrExpr::Bool(_) => IrType::Bool,
            IrExpr::Var { ty, .. } => ty.clone(),
            IrExpr::Neg { is_float, .. } => {
                if *is_float {
                    IrType::Float
                } else {
                    IrType::Int
                }
            }
            IrExpr::Bin { ty, .. } => ty.clone(),
            IrExpr::Index { ty, .. } => ty.clone(),
            IrExpr::MapGet { ty, .. } => ty.clone(),
            IrExpr::MapHas { .. } | IrExpr::MapDel { .. } => IrType::Bool,
            IrExpr::Len { .. } => IrType::Int,
            IrExpr::Clone { ty, .. } => ty.clone(),
            IrExpr::TagFromShape { .. } | IrExpr::ShapeOf { .. } => IrType::Int,
            IrExpr::JsonCall { ty, .. } => ty.clone(),
            IrExpr::HttpCall { ty, .. } => ty.clone(),
            IrExpr::SysCall { ty, .. } => ty.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum IrInstr {
    Store {
        slot: usize,
        value: IrExpr,
    },
    /// Retain the container pointer in a slot (null-safe).
    Retain {
        slot: usize,
    },
    /// Release the container pointer in a slot (null-safe, recursive).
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
    /// shape per spec; elements already retained/transferred by
    /// the placement pass.
    ArrayLit {
        slot: usize,
        elems: Vec<IrExpr>,
        shape: ShapeSpec,
    },
    /// Allocate a map literal into a slot: header rc=1, length 0,
    /// shape per spec, then one map-put per entry (keys copied,
    /// duplicate keys update in place keeping first position;
    /// values already retained/transferred by the placement pass).
    MapLit {
        slot: usize,
        entries: Vec<(IrExpr, IrExpr)>,
        shape: ShapeSpec,
    },
    /// push: grown array into a slot. Normally a copy: copies
    /// header+elements into a fresh block whose capacity doubles
    /// the new length (at least 4), retains copied elements when
    /// they are counted references, stores value (already
    /// retained/transferred), sets rc=1, length+1, shape; the
    /// original is untouched. When `reuse_rc` is non-zero the
    /// placement pass has proven that the only references to the
    /// base block at this point are ones this push/assignment
    /// itself accounts for (1 = the materialised base temporary
    /// of an owned base value, 2 = that temporary plus the
    /// assignment target slot in `a = push(a, v)`), so codegen
    /// may append in place when the runtime refcount equals
    /// `reuse_rc` exactly and spare capacity exists, retaining
    /// the block once for the result reference. Any other
    /// refcount (an alias, a container element, an in-flight
    /// reference) or a full block takes the copy path, so the
    /// functional semantics are unchanged (v3.9.0, CP4).
    Push {
        slot: usize,
        base: IrExpr,
        value: IrExpr,
        shape: ShapeSpec,
        reuse_rc: i64,
    },
    /// Bounds check for slot[index]; exits 1 with message if bad.
    BoundsCheck {
        slot: usize,
        index: IrExpr,
    },
    /// slot[index] = value, with old-element release and shape
    /// update. Bounds already checked by a preceding BoundsCheck.
    IndexStore {
        slot: usize,
        index: IrExpr,
        value: IrExpr,
        shape: ShapeSpec,
    },
    /// Map insert-or-update: `map_slot[key] = value`, value already
    /// retained/transferred by the placement pass. The helper
    /// copies the key bytes on insert, releases the old value on
    /// update when counted, grows the entries buffer when full,
    /// and stores the new header shape.
    MapPut {
        map_slot: usize,
        key: IrExpr,
        value: IrExpr,
        shape: ShapeSpec,
    },
    /// Load the interned key string at entry `index_slot` of the
    /// map in `map_slot` into `slot` (for-loop over keys). The
    /// interned copy outlives the map, so the loop variable may
    /// escape (stored, returned) without dangling.
    MapKeyAt {
        slot: usize,
        map_slot: usize,
        index_slot: usize,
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
    /// True when the return value carries a shape tag word.
    pub ret_tag: bool,
    pub body: Vec<IrInstr>,
}

#[derive(Debug, Clone)]
pub struct IrModule {
    pub functions: Vec<IrFunction>,
}
