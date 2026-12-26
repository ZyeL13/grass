//! Reference-counting placement pass (v2.0.0, maps v2.1.0): HIR -> IR.
//!
//! Replaces the v0.6-v1.0.6 provenance/borrow analysis
//! (`borrow.rs`, deleted). Seven audit rounds (4-11) showed that
//! model failing structurally: summaries lossy, containment
//! laundering provenance, joins erasing distinctions. See
//! OWNERSHIP-FOUNDATION.md for the audit and §6 for this design.
//!
//! Invariant: at every program point, each live container block's
//! refcount equals the number of live references to it (variable
//! slots + container elements/values + temporaries + in-flight
//! arguments/returns), and a block is freed exactly when that
//! count reaches zero. Reference cycles are impossible (the type
//! checker's occurs check rejects `T = Array<T>` and `T = Map<T>`),
//! so counts always reach zero. Map key bytes are map-owned copies,
//! freed on delete/drop; they are not references and are not
//! counted (see ir.rs for the header/shape layout).
//!
//! Placement is syntactic, one rule for every store (decl/assign
//! slot, container element, map value, push value, index-assign
//! value, call argument, return value): an owned reference
//! transfers, a borrowed reference retains, a scalar does nothing.
//! Values whose type is not proven travel with a runtime shape tag
//! (-1 scalar/string, >= 0 container shape); retain/release of such
//! a value is conditional on the tag, so polymorphic values are
//! exact too — no declared-leak corner, no boundary clones, no
//! dialog. JSON values (v2.2) are counted containers (node
//! shape at least 4, see ir.rs): the same store rule
//! applies, get/at return a retained child, parse and the
//! v3.7 constructors return a fresh tree, and functional
//! json_set/json_push return a shallow copy retaining what
//! they store.
//! `--interactive` / `--strict` / `grass.policy` are
//! accepted but inert: there is no ownership trade-off left to
//! ask about.

use std::collections::HashMap;

use crate::ast::{HttpOp, SysOp};
use crate::ir::{IrBinOp, IrExpr, IrFunction, IrInstr, IrModule, IrParam, ShapeSpec};
use crate::types::{HirBody, HirExpr, HirFunction, HirModule, HirStmt, IrType};

/// Accepted-but-inert compatibility types (v0.7 dialog retired).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Interactive,
    Strict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    Leak,
    Clone,
    Reject,
}

#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub ambiguous_ownership: Option<Strategy>,
}

/// Ownership decisions are always empty under RC; the type stays
/// so the JSON protocol with the Go CLI is unchanged.
#[derive(Debug, Clone)]
pub struct Decision {
    pub kind: String,
    pub line: usize,
    pub column: usize,
    pub chosen: Option<String>,
    pub source: String,
}

/// What is proven about a value's counted-ness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Proven container (array or map) pointer: retain/release
    /// unconditional. Which container kind it is lives in the
    /// block's header shape, not here.
    Container,
    /// Proven scalar/string: never counted.
    Scalar,
    /// Not proven: travels with a shape tag, conditional count.
    Unknown,
}

/// Proof bits accumulated by kind inference. Both bits set means
/// conflicting proofs (merged shadow variables) -> Unknown/tagged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Proof {
    container: bool,
    scalar: bool,
}

impl Proof {
    fn container() -> Self {
        Proof {
            container: true,
            scalar: false,
        }
    }
    fn scalar() -> Self {
        Proof {
            container: false,
            scalar: true,
        }
    }
    fn join(&mut self, other: Proof) -> bool {
        let before = *self;
        self.container |= other.container;
        self.scalar |= other.scalar;
        *self != before
    }
    fn kind(&self) -> Kind {
        match (self.container, self.scalar) {
            (true, false) => Kind::Container,
            (false, true) => Kind::Scalar,
            _ => Kind::Unknown,
        }
    }
}

fn ty_proof(ty: &IrType) -> Proof {
    match ty {
        IrType::Array(_) | IrType::Map(_) | IrType::Json => Proof::container(),
        IrType::Int | IrType::Float | IrType::Str | IrType::Bool => Proof::scalar(),
        IrType::Unknown => Proof::default(),
    }
}

/// Shape tag of a proven type (see ir.rs): scalar/string -1;
/// container `kind + 2` when its children are counted references,
/// `kind` when they are scalars (kind 0 = array, 1 = map). The
/// encoding is bounded (0..=3) at any nesting depth: release only
/// needs this block's kind and whether its children are counted,
/// because it recurses through each child's own header. The
/// pre-v2.1.2 encoding `2 * (child_tag + 1) + kind` was
/// exponential in depth and overflowed i64 at ~62 levels,
/// silently leaking inner blocks (audit F2). An `Unknown` child
/// contributes scalar here; callers that must be exact about
/// child counted-ness use the child's runtime tag instead
/// (`ShapeSpec::FromTag`) whenever the child type is unproven.
fn shape_of_ty(ty: &IrType) -> i64 {
    match ty {
        IrType::Array(elem) => {
            if matches!(**elem, IrType::Array(_) | IrType::Map(_) | IrType::Json) {
                2
            } else {
                0
            }
        }
        IrType::Map(elem) => {
            if matches!(**elem, IrType::Array(_) | IrType::Map(_) | IrType::Json) {
                3
            } else {
                1
            }
        }
        // Tag only: a JSON node's header shape is >= 4 (even
        // branch encoding depth, 5 leaf); counted either way.
        // The exact value travels in the header, never the tag.
        IrType::Json => 4,
        _ => -1,
    }
}

/// Shape spec for a container being built or updated: statically
/// known when the child type is proven, otherwise from the child
/// value's runtime tag slot. `child_ty` is the element/value type
/// as far as it is known; `tag_slot` is the materialised child's
/// tag slot, present whenever the child may be unproven.
fn shape_spec(
    container_ty: &IrType,
    child_ty: &IrType,
    tag_slot: Option<usize>,
    has_children: bool,
) -> ShapeSpec {
    let is_map = matches!(container_ty, IrType::Map(_));
    match child_ty {
        IrType::Unknown => match tag_slot {
            Some(ts) => ShapeSpec::FromTag { tag: ts, is_map },
            // No children yet (empty literal): scalar-children is
            // exact, and the first push/index-assign rewrites the
            // header shape from the stored value. With children,
            // an unproven child is always materialised with a tag
            // slot; defaulting to scalar-children would silently
            // leak counted children if that invariant ever broke
            // (audit F3), so fail loudly.
            None if !has_children => ShapeSpec::Const(if is_map { 1 } else { 0 }),
            None => panic!("unproven child without a tag slot"),
        },
        _ => ShapeSpec::Const(shape_of_ty(container_ty)),
    }
}

/// The tag slot of a materialised value, if it carries one.
fn tag_slot_of(eval: &Eval) -> Option<usize> {
    match &eval.tag {
        Some(IrExpr::Var { slot, .. }) => Some(*slot),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct FnKinds {
    params: Vec<Proof>,
    ret: Proof,
}

/// Kind inference: monotone proof accumulation over the whole
/// program. A variable/parameter/return is proven-container if any
/// use or initializer pins it as a container (index base, len,
/// push base, for container, index-assign target, has/del map,
/// container-typed context); proven-scalar likewise (arithmetic,
/// boolean ops, scalar context). Sound because each rule mirrors a
/// type unification the checker already performed: if a value is
/// used as a container anywhere, its type is a container at every
/// instantiation. Array-vs-map is not tracked here — that lives in
/// the block's header shape and in the HIR `is_map` flags.
struct Infer<'a> {
    module: &'a HirModule,
    fns: HashMap<String, FnKinds>,
    /// Per function: binding id -> (proof, declared HIR type).
    /// Proofs are per-binding, never name-global: a for-loop
    /// variable and a later same-name declaration are different
    /// bindings, and the loop variable's proof must not poison
    /// the declaration (audit v2.1 F1 — the name-global version
    /// released a scalar as a container and leaked a container
    /// as a scalar). Binding ids are allocated in scan order:
    /// params first, then each Decl and For in traversal order.
    /// Lowering allocates ids in the same order.
    vars: HashMap<String, Vec<(Proof, IrType)>>,
    /// Scan state for the function being scanned: name -> binding
    /// id currently in scope (mirrors the typechecker's env: decls
    /// persist after their block, a for variable shadows and is
    /// restored/removed after its loop).
    env: HashMap<String, usize>,
    next_binding: usize,
}

impl<'a> Infer<'a> {
    fn new(module: &'a HirModule) -> Self {
        let mut fns = HashMap::new();
        let mut vars = HashMap::new();
        for f in &module.functions {
            fns.insert(
                f.name.clone(),
                FnKinds {
                    params: vec![Proof::default(); f.params.len()],
                    ret: Proof::default(),
                },
            );
            vars.insert(
                f.name.clone(),
                vec![(Proof::default(), IrType::Unknown); f.params.len()],
            );
        }
        Infer {
            module,
            fns,
            vars,
            env: HashMap::new(),
            next_binding: 0,
        }
    }

    fn binding_proof(&self, func: &str, id: usize) -> Proof {
        self.vars
            .get(func)
            .and_then(|v| v.get(id))
            .map(|(p, _)| *p)
            .unwrap_or_default()
    }

    fn var_proof(&self, func: &str, name: &str) -> Proof {
        match self.env.get(name) {
            Some(&id) => self.binding_proof(func, id),
            None => Proof::default(),
        }
    }

    fn prove_binding(&mut self, func: &str, id: usize, proof: Proof) -> bool {
        let bindings = self.vars.entry(func.to_string()).or_default();
        if bindings.len() <= id {
            bindings.resize(id + 1, (Proof::default(), IrType::Unknown));
        }
        bindings[id].0.join(proof)
    }

    fn prove_var(&mut self, func: &str, name: &str, proof: Proof) -> bool {
        match self.env.get(name).copied() {
            Some(id) => self.prove_binding(func, id, proof),
            None => false,
        }
    }

    /// Allocate the next binding id in scan order (see `vars`).
    fn alloc_binding(&mut self, func: &str, ty: IrType) -> usize {
        let id = self.next_binding;
        self.next_binding += 1;
        let bindings = self.vars.entry(func.to_string()).or_default();
        if bindings.len() <= id {
            bindings.resize(id + 1, (Proof::default(), IrType::Unknown));
        }
        bindings[id].1 = ty;
        id
    }

    fn expr_proof(&self, func: &str, expr: &HirExpr) -> Proof {
        let mut p = match expr.ty_ref() {
            Some(t) => ty_proof(t),
            None => Proof::scalar(),
        };
        match expr {
            HirExpr::Var { name, .. } => {
                p.join(self.var_proof(func, name));
            }
            HirExpr::If {
                then_expr,
                else_expr,
                ..
            } => {
                p.join(self.expr_proof(func, then_expr));
                p.join(self.expr_proof(func, else_expr));
            }
            HirExpr::Call { name, .. } => {
                if let Some(fk) = self.fns.get(name) {
                    p.join(fk.ret);
                }
            }
            HirExpr::Clone { value, .. } => {
                // The copy has exactly the argument's kind.
                p.join(self.expr_proof(func, value));
            }
            _ => {}
        }
        p
    }

    fn scan_expr(&mut self, func: &str, expr: &HirExpr, ctx: Proof) -> bool {
        let mut changed = false;
        match expr {
            HirExpr::Var { name, .. } => {
                changed |= self.prove_var(func, name, ctx);
            }
            HirExpr::Neg { value, .. } => {
                changed |= self.scan_expr(func, value, Proof::scalar());
            }
            HirExpr::Bin { left, right, .. } => {
                changed |= self.scan_expr(func, left, Proof::scalar());
                changed |= self.scan_expr(func, right, Proof::scalar());
            }
            HirExpr::If {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                changed |= self.scan_expr(func, cond, Proof::scalar());
                changed |= self.scan_expr(func, then_expr, ctx);
                changed |= self.scan_expr(func, else_expr, ctx);
            }
            HirExpr::Call { name, args, .. } => {
                let param_proofs: Vec<Proof> = self
                    .fns
                    .get(name)
                    .map(|fk| fk.params.clone())
                    .unwrap_or_default();
                for (i, arg) in args.iter().enumerate() {
                    let pctx = param_proofs.get(i).copied().unwrap_or_default();
                    // Only a proven parameter kind is a context;
                    // an unproven parameter proves nothing.
                    let pctx = match pctx.kind() {
                        Kind::Container => Proof::container(),
                        Kind::Scalar => Proof::scalar(),
                        Kind::Unknown => Proof::default(),
                    };
                    changed |= self.scan_expr(func, arg, pctx);
                }
            }
            HirExpr::ArrayLit { elems, ty } => {
                let ectx = match ty {
                    IrType::Array(elem) => ty_proof(elem),
                    _ => Proof::default(),
                };
                for e in elems {
                    changed |= self.scan_expr(func, e, ectx);
                }
            }
            HirExpr::Index { array, index, .. } => {
                changed |= self.scan_expr(func, array, Proof::container());
                changed |= self.scan_expr(func, index, Proof::scalar());
            }
            HirExpr::Push { array, value, ty } => {
                changed |= self.scan_expr(func, array, Proof::container());
                let vctx = match ty {
                    IrType::Array(elem) => ty_proof(elem),
                    _ => Proof::default(),
                };
                changed |= self.scan_expr(func, value, vctx);
            }
            HirExpr::Clone { value, .. } => {
                // Result context is argument context: the copy
                // has the argument's kind either way.
                changed |= self.scan_expr(func, value, ctx);
            }
            HirExpr::Len { value, is_string } => {
                let ctx = if *is_string {
                    Proof::scalar()
                } else {
                    Proof::container()
                };
                changed |= self.scan_expr(func, value, ctx);
            }
            HirExpr::MapLit { entries, ty } => {
                let vctx = match ty {
                    IrType::Map(elem) => ty_proof(elem),
                    _ => Proof::default(),
                };
                for (key, value) in entries {
                    changed |= self.scan_expr(func, key, Proof::scalar());
                    changed |= self.scan_expr(func, value, vctx);
                }
            }
            HirExpr::Has { map, key } | HirExpr::Del { map, key } => {
                changed |= self.scan_expr(func, map, Proof::container());
                changed |= self.scan_expr(func, key, Proof::scalar());
            }
            HirExpr::HttpBuiltin { op, args, .. } => {
                // URL/body arguments are strings (scalars); the
                // _h headers map is a counted container.
                for (i, arg) in args.iter().enumerate() {
                    let is_headers =
                        matches!(op, HttpOp::GetH | HttpOp::PostJsonH) && i == args.len() - 1;
                    let ctx = if is_headers {
                        Proof::container()
                    } else {
                        Proof::scalar()
                    };
                    changed |= self.scan_expr(func, arg, ctx);
                }
            }
            HirExpr::SysBuiltin { op, args, .. } => {
                // Usable-pack arguments are scalars (string
                // or number) except join's array (v3.2) and
                // exec's argv array (v3.14); results are
                // proven by their declared type
                // (args/split array / JSON tree counted,
                // interned strings scalar).
                for (i, arg) in args.iter().enumerate() {
                    let ctx = if (*op == SysOp::Join && i == 0) || (*op == SysOp::Exec && i == 1) {
                        Proof::container()
                    } else {
                        Proof::scalar()
                    };
                    changed |= self.scan_expr(func, arg, ctx);
                }
            }
            HirExpr::JsonBuiltin { op, args, .. } => {
                for (i, arg) in args.iter().enumerate() {
                    // Counted JSON arguments per op (json_set's
                    // value and json_push's value are counted
                    // too, v3.7); scalars are strings/numbers/
                    // bools (json_parse, json_from_*, keys).
                    let ctx = if op.arg_is_counted_json(i) {
                        Proof::container()
                    } else {
                        Proof::scalar()
                    };
                    changed |= self.scan_expr(func, arg, ctx);
                }
            }
            HirExpr::Int(_) | HirExpr::Float(_) | HirExpr::Str(_) | HirExpr::Bool(_) => {}
        }
        changed
    }

    fn scan_stmt(&mut self, func: &str, stmt: &HirStmt) -> bool {
        let mut changed = false;
        match stmt {
            HirStmt::Decl { name, value, .. } => {
                // A fresh binding: proofs from any earlier
                // same-name binding (a for variable) do not carry
                // over (audit F1).
                let p = self.expr_proof(func, value);
                let id = self.alloc_binding(func, value.ty());
                changed |= self.prove_binding(func, id, p);
                self.env.insert(name.clone(), id);
                let ctx = self.binding_proof(func, id);
                let ctx = match ctx.kind() {
                    Kind::Container => Proof::container(),
                    Kind::Scalar => Proof::scalar(),
                    Kind::Unknown => Proof::default(),
                };
                changed |= self.scan_expr(func, value, ctx);
            }
            HirStmt::Assign { name, value, .. } => {
                let p = self.expr_proof(func, value);
                changed |= self.prove_var(func, name, p);
                let ctx = self.var_proof(func, name);
                let ctx = match ctx.kind() {
                    Kind::Container => Proof::container(),
                    Kind::Scalar => Proof::scalar(),
                    Kind::Unknown => Proof::default(),
                };
                changed |= self.scan_expr(func, value, ctx);
            }
            HirStmt::IndexAssign {
                name, index, value, ..
            } => {
                changed |= self.prove_var(func, name, Proof::container());
                changed |= self.scan_expr(func, index, Proof::scalar());
                let elem_ctx = match self
                    .env
                    .get(name)
                    .copied()
                    .and_then(|id| self.vars.get(func).and_then(|v| v.get(id)).map(|(_, t)| t))
                {
                    Some(IrType::Array(elem)) => ty_proof(elem),
                    Some(IrType::Map(elem)) => ty_proof(elem),
                    _ => Proof::default(),
                };
                changed |= self.scan_expr(func, value, elem_ctx);
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                changed |= self.scan_expr(func, cond, Proof::scalar());
                for s in then_body.iter().chain(else_body.iter()) {
                    changed |= self.scan_stmt(func, s);
                }
            }
            HirStmt::While { cond, body } => {
                changed |= self.scan_expr(func, cond, Proof::scalar());
                for s in body {
                    changed |= self.scan_stmt(func, s);
                }
            }
            HirStmt::For {
                var,
                array,
                elem_ty,
                body,
                ..
            } => {
                // The container expression still sees any outer
                // same-name binding; the loop variable is a fresh
                // binding that shadows it for the body only.
                changed |= self.scan_expr(func, array, Proof::container());
                let id = self.alloc_binding(func, elem_ty.clone());
                changed |= self.prove_binding(func, id, ty_proof(elem_ty));
                let shadowed = self.env.insert(var.clone(), id);
                for s in body {
                    changed |= self.scan_stmt(func, s);
                }
                match shadowed {
                    Some(outer) => {
                        self.env.insert(var.clone(), outer);
                    }
                    None => {
                        self.env.remove(var);
                    }
                }
            }
            HirStmt::Print { value } => {
                let p = match value.ty_ref() {
                    Some(t) => ty_proof(t),
                    None => Proof::scalar(),
                };
                changed |= self.scan_expr(func, value, p);
            }
            HirStmt::Return { value, .. } => {
                let p = self.expr_proof(func, value);
                if let Some(fk) = self.fns.get_mut(func) {
                    changed |= fk.ret.join(p);
                }
                let ctx = self.fns.get(func).map(|fk| fk.ret).unwrap_or_default();
                let ctx = match ctx.kind() {
                    Kind::Container => Proof::container(),
                    Kind::Scalar => Proof::scalar(),
                    Kind::Unknown => Proof::default(),
                };
                changed |= self.scan_expr(func, value, ctx);
            }
            HirStmt::Break | HirStmt::Continue => {}
        }
        changed
    }

    fn run(&mut self) {
        // Proofs only gain bits; bounded by 2 bits per variable,
        // parameter and return. Iterate to fixpoint.
        loop {
            let mut changed = false;
            // References, not clones: cloning the HIR every
            // fixpoint iteration copies every stored type.
            let funcs: Vec<&HirFunction> = self.module.functions.iter().collect();
            for f in funcs {
                // Fresh scan state: params are bindings
                // 0..params.len(), Decl/For allocate after them in
                // traversal order (deterministic per iteration).
                self.env = f
                    .params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (p.clone(), i))
                    .collect();
                self.next_binding = f.params.len();
                // Parameter proofs mirror binding proofs.
                for i in 0..f.params.len() {
                    let vp = self.binding_proof(&f.name, i);
                    if let Some(fk) = self.fns.get_mut(&f.name) {
                        if let Some(pp) = fk.params.get_mut(i) {
                            changed |= pp.join(vp);
                        }
                    }
                }
                match &f.body {
                    HirBody::Expr(expr) => {
                        let p = self.expr_proof(&f.name, expr);
                        if let Some(fk) = self.fns.get_mut(&f.name) {
                            changed |= fk.ret.join(p);
                        }
                        let ctx = self.fns.get(&f.name).map(|fk| fk.ret).unwrap_or_default();
                        let ctx = match ctx.kind() {
                            Kind::Container => Proof::container(),
                            Kind::Scalar => Proof::scalar(),
                            Kind::Unknown => Proof::default(),
                        };
                        changed |= self.scan_expr(&f.name, expr, ctx);
                    }
                    HirBody::Block(stmts) => {
                        for s in stmts {
                            changed |= self.scan_stmt(&f.name, s);
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Own {
    /// +1 reference transferred to the consumer.
    Owned,
    /// Reference counted by a live slot/element; store retains.
    Borrowed,
    Scalar,
}

struct Eval {
    value: IrExpr,
    /// Shape tag expression, present when the source may be
    /// scalar-or-container (unproven source).
    tag: Option<IrExpr>,
    own: Own,
    kind: Kind,
    /// Materialised temp slot holding the value, if any.
    temp: Option<usize>,
}

#[derive(Clone)]
struct VarSlot {
    slot: usize,
    tag: Option<usize>,
    kind: Kind,
    ty: IrType,
}

struct Lower<'a> {
    infer: &'a Infer<'a>,
    func: String,
    env: HashMap<String, VarSlot>,
    next_slot: usize,
    /// Next binding id, allocated in the same order as Infer's
    /// scan (params, then Decl/For in traversal order) so Decl/For
    /// kinds come from their own binding's proof (audit F1).
    next_binding: usize,
    /// Owned temporaries to release at flush: (slot, tag slot).
    pending: Vec<(usize, Option<usize>)>,
    /// All param/decl slots to release at return/main exit.
    releasable: Vec<(usize, Option<usize>, Kind)>,
    /// Enclosing for loops: (var slot, var tag, var kind, container slot).
    for_stack: Vec<(usize, Option<usize>, Kind, usize)>,
    ret_kind: Kind,
    /// Set by an assignment `a = push(a, v)` immediately before
    /// evaluating its right-hand side, consumed by that push:
    /// the refcount at which in-place append is provably
    /// unobserved (v3.9.0, CP4; see IrInstr::Push). Cleared on
    /// consumption so a nested push never inherits it.
    push_reuse_rc: Option<i64>,
}

impl<'a> Lower<'a> {
    fn alloc(&mut self) -> usize {
        let s = self.next_slot;
        self.next_slot += 1;
        s
    }

    fn alloc_binding_kind(&mut self, expected_ty: &IrType) -> Kind {
        let id = self.next_binding;
        self.next_binding += 1;
        // Binding-id agreement assertion (audit v2.1.2 warning):
        // Infer and Lower allocate ids by duplicated scan-order
        // counters; if the traversals ever diverge, the declared
        // type Infer recorded for this id will not match the
        // binding Lower is allocating, and proofs would silently
        // misbind. Fail loudly instead.
        let recorded = self
            .infer
            .vars
            .get(&self.func)
            .and_then(|v| v.get(id))
            .map(|(_, t)| t);
        assert_eq!(
            recorded,
            Some(expected_ty),
            "binding id {id} in {}: Infer/Lower scan order diverged",
            self.func
        );
        self.infer.binding_proof(&self.func, id).kind()
    }

    fn fn_kinds(&self, name: &str) -> (Vec<Kind>, Kind) {
        match self.infer.fns.get(name) {
            Some(fk) => (fk.params.iter().map(|p| p.kind()).collect(), fk.ret.kind()),
            None => (Vec::new(), Kind::Unknown),
        }
    }

    fn flush(&mut self, mark: usize, out: &mut Vec<IrInstr>) {
        for (slot, tag) in self.pending.drain(mark..).rev() {
            match tag {
                Some(t) => out.push(IrInstr::ReleaseCond { slot, tag: t }),
                None => out.push(IrInstr::Release { slot }),
            }
        }
    }

    fn transfer(&mut self, eval: &Eval) {
        if let Some(temp) = eval.temp {
            self.pending.retain(|(s, _)| *s != temp);
        }
    }

    /// Store an evaluated value into a destination slot (the one
    /// store rule): owned transfers, borrowed retains (conditional
    /// on tag), scalar does nothing. `dest_tag` is Some when the
    /// destination is unproven and must record the shape tag.
    fn store_into(
        &mut self,
        eval: Eval,
        slot: usize,
        dest_tag: Option<usize>,
        out: &mut Vec<IrInstr>,
    ) {
        // Materialise the tag into a slot first if we need it for
        // a conditional retain or the destination records it.
        let mut tag_slot: Option<usize> = None;
        if let Some(tag_expr) = &eval.tag {
            let ts = dest_tag.unwrap_or_else(|| self.alloc());
            out.push(IrInstr::Store {
                slot: ts,
                value: tag_expr.clone(),
            });
            tag_slot = Some(ts);
        }
        out.push(IrInstr::Store {
            slot,
            value: eval.value.clone(),
        });
        if let Some(ts) = dest_tag {
            if eval.tag.is_none() {
                let tag_value = match eval.kind {
                    Kind::Container => IrExpr::ShapeOf { slot },
                    _ => IrExpr::Int(-1),
                };
                out.push(IrInstr::Store {
                    slot: ts,
                    value: tag_value,
                });
            }
        }
        match eval.own {
            Own::Owned => self.transfer(&eval),
            Own::Borrowed => match eval.kind {
                Kind::Container => match tag_slot {
                    Some(ts) => out.push(IrInstr::RetainCond { slot, tag: ts }),
                    None => out.push(IrInstr::Retain { slot }),
                },
                Kind::Unknown => {
                    let ts = tag_slot.expect("unproven borrowed value carries a tag");
                    out.push(IrInstr::RetainCond { slot, tag: ts });
                }
                Kind::Scalar => {}
            },
            Own::Scalar => {}
        }
    }

    /// Materialise an eval into a fresh temp slot via the store
    /// rule, returning an owned eval referencing the temp. Used
    /// where a slot is required (call args, elements, return).
    fn materialise(&mut self, eval: Eval, dest_kind: Kind, out: &mut Vec<IrInstr>) -> Eval {
        let slot = self.alloc();
        let tag_slot = if dest_kind == Kind::Unknown || eval.tag.is_some() {
            Some(self.alloc())
        } else {
            None
        };
        let kind = eval.kind;
        let own = eval.own;
        self.store_into(eval, slot, tag_slot, out);
        let new_own = match own {
            Own::Scalar => Own::Scalar,
            _ => Own::Owned,
        };
        if new_own == Own::Owned && kind != Kind::Scalar {
            self.pending.push((slot, tag_slot));
        }
        Eval {
            value: IrExpr::Var {
                slot,
                ty: IrType::Unknown,
            },
            tag: tag_slot.map(|ts| IrExpr::Var {
                slot: ts,
                ty: IrType::Int,
            }),
            own: new_own,
            kind,
            temp: Some(slot),
        }
    }

    fn eval(&mut self, expr: &HirExpr, out: &mut Vec<IrInstr>) -> Eval {
        match expr {
            HirExpr::Float(x) => Eval {
                value: IrExpr::Float(*x),
                tag: None,
                own: Own::Scalar,
                kind: Kind::Scalar,
                temp: None,
            },
            HirExpr::Int(n) => Eval {
                value: IrExpr::Int(*n),
                tag: None,
                own: Own::Scalar,
                kind: Kind::Scalar,
                temp: None,
            },
            HirExpr::Str(s) => Eval {
                value: IrExpr::Str(s.clone()),
                tag: None,
                own: Own::Scalar,
                kind: Kind::Scalar,
                temp: None,
            },
            HirExpr::Bool(b) => Eval {
                value: IrExpr::Bool(*b),
                tag: None,
                own: Own::Scalar,
                kind: Kind::Scalar,
                temp: None,
            },
            HirExpr::Var { name, ty, .. } => {
                let vs = self
                    .env
                    .get(name)
                    .cloned()
                    .expect("typechecker proved the variable exists");
                Eval {
                    value: IrExpr::Var {
                        slot: vs.slot,
                        ty: ty.clone(),
                    },
                    tag: vs.tag.map(|ts| IrExpr::Var {
                        slot: ts,
                        ty: IrType::Int,
                    }),
                    own: if vs.kind == Kind::Scalar {
                        Own::Scalar
                    } else {
                        Own::Borrowed
                    },
                    kind: vs.kind,
                    temp: None,
                }
            }
            HirExpr::Neg { value, is_float } => {
                let e = self.eval(value, out);
                Eval {
                    value: IrExpr::Neg {
                        value: Box::new(e.value),
                        is_float: *is_float,
                    },
                    tag: None,
                    own: Own::Scalar,
                    kind: Kind::Scalar,
                    temp: None,
                }
            }
            HirExpr::Bin {
                op,
                left,
                right,
                ty,
                is_float,
            } => {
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
                if matches!(ir_op, IrBinOp::And | IrBinOp::Or) {
                    // Short-circuit: materialise the result and
                    // flush right-side temporaries inside the
                    // right branch, where they were created.
                    let mark = self.pending.len();
                    let l = self.eval(left, out);
                    let l_temp = self.materialise(l, Kind::Scalar, out);
                    self.flush(mark, out);
                    let result = self.alloc();
                    let mut rhs_out = Vec::new();
                    let rmark = self.pending.len();
                    let r = self.eval(right, &mut rhs_out);
                    let r_temp = self.materialise(r, Kind::Scalar, &mut rhs_out);
                    rhs_out.push(IrInstr::Store {
                        slot: result,
                        value: IrExpr::Bin {
                            op: IrBinOp::Ne,
                            left: Box::new(r_temp.value),
                            right: Box::new(IrExpr::Int(0)),
                            ty: IrType::Bool,
                            is_float: false,
                        },
                    });
                    self.flush(rmark, &mut rhs_out);
                    let decided = if matches!(ir_op, IrBinOp::Or) { 1 } else { 0 };
                    out.push(IrInstr::If {
                        cond: IrExpr::Bin {
                            op: IrBinOp::Ne,
                            left: Box::new(l_temp.value),
                            right: Box::new(IrExpr::Int(0)),
                            ty: IrType::Bool,
                            is_float: false,
                        },
                        then_body: if matches!(ir_op, IrBinOp::Or) {
                            vec![IrInstr::Store {
                                slot: result,
                                value: IrExpr::Int(decided),
                            }]
                        } else {
                            rhs_out.clone()
                        },
                        else_body: if matches!(ir_op, IrBinOp::Or) {
                            rhs_out
                        } else {
                            vec![IrInstr::Store {
                                slot: result,
                                value: IrExpr::Int(decided),
                            }]
                        },
                    });
                    return Eval {
                        value: IrExpr::Var {
                            slot: result,
                            ty: IrType::Bool,
                        },
                        tag: None,
                        own: Own::Scalar,
                        kind: Kind::Scalar,
                        temp: None,
                    };
                }
                let l = self.eval(left, out);
                let r = self.eval(right, out);
                Eval {
                    value: IrExpr::Bin {
                        op: ir_op,
                        left: Box::new(l.value),
                        right: Box::new(r.value),
                        ty: ty.clone(),
                        is_float: *is_float,
                    },
                    tag: None,
                    own: Own::Scalar,
                    kind: Kind::Scalar,
                    temp: None,
                }
            }
            HirExpr::If {
                cond,
                then_expr,
                else_expr,
                ty,
                ..
            } => {
                let mark = self.pending.len();
                let c = self.eval(cond, out);
                let c_temp = self.materialise(c, Kind::Scalar, out);
                self.flush(mark, out);
                let kind = {
                    let mut p = ty_proof(ty);
                    p.join(self.infer.expr_proof(&self.func, then_expr));
                    p.join(self.infer.expr_proof(&self.func, else_expr));
                    p.kind()
                };
                let slot = self.alloc();
                let tag_slot = self.alloc();
                let mut then_out = Vec::new();
                let bmark = self.pending.len();
                let t = self.eval(then_expr, &mut then_out);
                self.store_into(t, slot, Some(tag_slot), &mut then_out);
                self.flush(bmark, &mut then_out);
                let mut else_out = Vec::new();
                let bmark = self.pending.len();
                let e = self.eval(else_expr, &mut else_out);
                self.store_into(e, slot, Some(tag_slot), &mut else_out);
                self.flush(bmark, &mut else_out);
                out.push(IrInstr::If {
                    cond: c_temp.value,
                    then_body: then_out,
                    else_body: else_out,
                });
                let own = if kind == Kind::Scalar {
                    Own::Scalar
                } else {
                    Own::Owned
                };
                if own == Own::Owned {
                    self.pending.push((slot, Some(tag_slot)));
                }
                Eval {
                    value: IrExpr::Var {
                        slot,
                        ty: ty.clone(),
                    },
                    tag: Some(IrExpr::Var {
                        slot: tag_slot,
                        ty: IrType::Int,
                    }),
                    own,
                    kind,
                    temp: Some(slot),
                }
            }
            HirExpr::Call { name, args, ty, .. } => {
                let mark = self.pending.len();
                let (param_kinds, ret_kind) = self.fn_kinds(name);
                let mut flat_args: Vec<IrExpr> = Vec::new();
                for (i, arg) in args.iter().enumerate() {
                    let pk = param_kinds.get(i).copied().unwrap_or(Kind::Unknown);
                    let e = self.eval(arg, out);
                    let m = self.materialise(e, pk, out);
                    // The argument reference transfers to the
                    // parameter slot; the callee releases it.
                    self.transfer(&m);
                    flat_args.push(m.value);
                    if pk == Kind::Unknown {
                        flat_args.push(m.tag.expect("unproven arg materialised with tag"));
                    }
                }
                let slot = self.alloc();
                let tag_slot = if ret_kind == Kind::Unknown {
                    Some(self.alloc())
                } else {
                    None
                };
                out.push(IrInstr::CallStore {
                    slot,
                    tag: tag_slot,
                    name: name.clone(),
                    args: flat_args,
                });
                // Argument sub-temporaries die after the call.
                self.flush(mark, out);
                let kind = {
                    let mut p = ty_proof(ty);
                    if ret_kind == Kind::Container {
                        p.join(Proof::container());
                    } else if ret_kind == Kind::Scalar {
                        p.join(Proof::scalar());
                    }
                    p.kind()
                };
                let own = if kind == Kind::Scalar && ret_kind != Kind::Unknown {
                    Own::Scalar
                } else {
                    Own::Owned
                };
                if own == Own::Owned {
                    self.pending.push((slot, tag_slot));
                }
                Eval {
                    value: IrExpr::Var {
                        slot,
                        ty: ty.clone(),
                    },
                    tag: tag_slot.map(|ts| IrExpr::Var {
                        slot: ts,
                        ty: IrType::Int,
                    }),
                    own,
                    kind,
                    temp: Some(slot),
                }
            }
            HirExpr::ArrayLit { elems, ty } => {
                let mark = self.pending.len();
                let elem_kind = match ty {
                    IrType::Array(elem) => ty_proof(elem).kind(),
                    _ => Kind::Unknown,
                };
                let mut elem_values = Vec::new();
                let mut first_tag: Option<usize> = None;
                for elem in elems {
                    let e = self.eval(elem, out);
                    let m = self.materialise(e, elem_kind, out);
                    self.transfer(&m);
                    if first_tag.is_none() {
                        if let Some(IrExpr::Var { slot: ts, .. }) = &m.tag {
                            first_tag = Some(*ts);
                        }
                    }
                    elem_values.push(m.value);
                }
                let elem_ty = match ty {
                    IrType::Array(elem) => (**elem).clone(),
                    _ => IrType::Unknown,
                };
                let shape = shape_spec(ty, &elem_ty, first_tag, !elems.is_empty());
                let slot = self.alloc();
                out.push(IrInstr::ArrayLit {
                    slot,
                    elems: elem_values,
                    shape,
                });
                self.flush(mark, out);
                self.pending.push((slot, None));
                Eval {
                    value: IrExpr::Var {
                        slot,
                        ty: ty.clone(),
                    },
                    tag: None,
                    own: Own::Owned,
                    kind: Kind::Container,
                    temp: Some(slot),
                }
            }
            HirExpr::Index {
                array,
                index,
                ty,
                is_map,
            } => {
                let base = self.eval(array, out);
                let base_slot = match &base.value {
                    IrExpr::Var { slot, .. } if base.temp.is_none() => *slot,
                    _ => {
                        let m = self.materialise(base, Kind::Container, out);
                        // If the base was owned, its pending release
                        // stays: the element/value is borrowed from
                        // it until the statement ends. materialise
                        // registered a pending entry for the temp;
                        // keep exactly one.
                        m.temp.expect("materialised base has a temp slot")
                    }
                };
                let idx = self.eval(index, out);
                let idx_temp = self.materialise(idx, Kind::Scalar, out);
                let kind = ty_proof(ty).kind();
                if *is_map {
                    // Load the value into a temp NOW: a missing key
                    // must error at this point in evaluation order
                    // (before later subexpressions run), and the
                    // temp's retain keeps the value alive if a later
                    // subexpression deletes the entry. The temp is
                    // owned; the consumer's store transfers it.
                    let slot = self.alloc();
                    let key_slot = idx_temp.temp.expect("materialised key has a temp slot");
                    out.push(IrInstr::Store {
                        slot,
                        value: IrExpr::MapGet {
                            map_slot: base_slot,
                            key_slot,
                            ty: ty.clone(),
                        },
                    });
                    let tag_slot = if kind == Kind::Unknown {
                        let ts = self.alloc();
                        out.push(IrInstr::Store {
                            slot: ts,
                            value: IrExpr::TagFromShape {
                                container_slot: base_slot,
                            },
                        });
                        out.push(IrInstr::RetainCond { slot, tag: ts });
                        Some(ts)
                    } else {
                        if kind == Kind::Container {
                            out.push(IrInstr::Retain { slot });
                        }
                        None
                    };
                    let own = if kind == Kind::Scalar {
                        Own::Scalar
                    } else {
                        Own::Owned
                    };
                    if own == Own::Owned {
                        self.pending.push((slot, tag_slot));
                    }
                    return Eval {
                        value: IrExpr::Var {
                            slot,
                            ty: ty.clone(),
                        },
                        tag: tag_slot.map(|ts| IrExpr::Var {
                            slot: ts,
                            ty: IrType::Int,
                        }),
                        own,
                        kind,
                        temp: Some(slot),
                    };
                }
                out.push(IrInstr::BoundsCheck {
                    slot: base_slot,
                    index: idx_temp.value.clone(),
                });
                Eval {
                    value: IrExpr::Index {
                        array: Box::new(IrExpr::Var {
                            slot: base_slot,
                            ty: IrType::Unknown,
                        }),
                        index: Box::new(idx_temp.value),
                        ty: ty.clone(),
                    },
                    tag: if kind == Kind::Unknown {
                        Some(IrExpr::TagFromShape {
                            container_slot: base_slot,
                        })
                    } else {
                        None
                    },
                    own: if kind == Kind::Scalar {
                        Own::Scalar
                    } else {
                        Own::Borrowed
                    },
                    kind,
                    temp: None,
                }
            }
            HirExpr::Push { array, value, ty } => {
                // Consume the self-assignment reuse hint before
                // evaluating subexpressions, so no nested push
                // can inherit it (v3.9.0, CP4).
                let self_assign_rc = self.push_reuse_rc.take();
                let mark = self.pending.len();
                let base = self.eval(array, out);
                // In-place append is allowed only when the
                // runtime refcount proves no other observer:
                // an owned base's materialised temporary is the
                // one accounted reference (reuse_rc 1); a
                // self-assignment `a = push(a, v)` accounts for
                // the target slot plus that temporary (2). The
                // value evaluation below may add references
                // (e.g. `push(a, a)`), which raises the count
                // past the hint and forces the copy path.
                let reuse_rc = match self_assign_rc {
                    Some(rc) => rc,
                    None if base.own == Own::Owned && base.kind != Kind::Scalar => 1,
                    None => 0,
                };
                let base_m = self.materialise(base, Kind::Container, out);
                let elem_kind = match ty {
                    IrType::Array(elem) => ty_proof(elem).kind(),
                    _ => Kind::Unknown,
                };
                let v = self.eval(value, out);
                let v_m = self.materialise(v, elem_kind, out);
                self.transfer(&v_m);
                // The new block's shape comes from the value: base
                // elements share the value's type instantiation, so
                // their shape is the value's shape (an empty base
                // has no elements to disagree). This replaces
                // v2.0.0's max(base depth, value depth), which the
                // shape encoding cannot express and type consistency
                // makes unnecessary.
                let elem_ty = match ty {
                    IrType::Array(elem) => (**elem).clone(),
                    _ => IrType::Unknown,
                };
                let shape = shape_spec(ty, &elem_ty, tag_slot_of(&v_m), true);
                let slot = self.alloc();
                out.push(IrInstr::Push {
                    slot,
                    base: base_m.value,
                    value: v_m.value,
                    shape,
                    reuse_rc,
                });
                // Base temporary (if owned) dies after the copy.
                self.flush(mark, out);
                self.pending.push((slot, None));
                Eval {
                    value: IrExpr::Var {
                        slot,
                        ty: ty.clone(),
                    },
                    tag: None,
                    own: Own::Owned,
                    kind: Kind::Container,
                    temp: Some(slot),
                }
            }
            HirExpr::Clone { value, ty } => {
                // Materialise with a tag always: proven
                // containers record their header shape, an
                // unproven value records its travelling tag
                // (negative for a scalar/string, which the
                // runtime returns unchanged — clone of a
                // polymorphic scalar is the scalar, since
                // scalars already copy freely; a statically
                // known scalar is a compile error in types.rs).
                // Emit NOW so the copy happens at the source
                // position, before later subexpressions can
                // mutate the original.
                let e = self.eval(value, out);
                let kind = {
                    let mut p = ty_proof(ty);
                    p.join(match e.kind {
                        Kind::Container => Proof::container(),
                        Kind::Scalar => Proof::scalar(),
                        Kind::Unknown => Proof::default(),
                    });
                    p.kind()
                };
                let m = self.materialise(e, Kind::Unknown, out);
                let arg_slot = m.temp.expect("materialised clone argument");
                let arg_tag = tag_slot_of(&m).expect("clone argument carries a tag");
                let slot = self.alloc();
                let tag_slot = self.alloc();
                out.push(IrInstr::Store {
                    slot,
                    value: IrExpr::Clone {
                        slot: arg_slot,
                        tag_slot: arg_tag,
                        ty: ty.clone(),
                    },
                });
                out.push(IrInstr::Store {
                    slot: tag_slot,
                    value: IrExpr::Var {
                        slot: arg_tag,
                        ty: IrType::Int,
                    },
                });
                self.pending.push((slot, Some(tag_slot)));
                Eval {
                    value: IrExpr::Var {
                        slot,
                        ty: ty.clone(),
                    },
                    tag: Some(IrExpr::Var {
                        slot: tag_slot,
                        ty: IrType::Int,
                    }),
                    own: Own::Owned,
                    kind,
                    temp: Some(slot),
                }
            }
            HirExpr::Len { value, is_string } => {
                let e = self.eval(value, out);
                Eval {
                    value: IrExpr::Len {
                        value: Box::new(e.value),
                        is_string: *is_string,
                    },
                    tag: None,
                    own: Own::Scalar,
                    kind: Kind::Scalar,
                    temp: None,
                }
            }
            HirExpr::MapLit { entries, ty } => {
                let mark = self.pending.len();
                let elem_kind = match ty {
                    IrType::Map(elem) => ty_proof(elem).kind(),
                    _ => Kind::Unknown,
                };
                let mut entry_values = Vec::new();
                let mut first_tag: Option<usize> = None;
                for (key, value) in entries {
                    let k = self.eval(key, out);
                    let k_m = self.materialise(k, Kind::Scalar, out);
                    let v = self.eval(value, out);
                    let v_m = self.materialise(v, elem_kind, out);
                    self.transfer(&v_m);
                    if first_tag.is_none() {
                        first_tag = tag_slot_of(&v_m);
                    }
                    entry_values.push((k_m.value, v_m.value));
                }
                let elem_ty = match ty {
                    IrType::Map(elem) => (**elem).clone(),
                    _ => IrType::Unknown,
                };
                let shape = shape_spec(ty, &elem_ty, first_tag, !entries.is_empty());
                let slot = self.alloc();
                out.push(IrInstr::MapLit {
                    slot,
                    entries: entry_values,
                    shape,
                });
                self.flush(mark, out);
                self.pending.push((slot, None));
                Eval {
                    value: IrExpr::Var {
                        slot,
                        ty: ty.clone(),
                    },
                    tag: None,
                    own: Own::Owned,
                    kind: Kind::Container,
                    temp: Some(slot),
                }
            }
            HirExpr::Has { map, key } | HirExpr::Del { map, key } => {
                let is_del = matches!(expr, HirExpr::Del { .. });
                let base = self.eval(map, out);
                let base_m = self.materialise(base, Kind::Container, out);
                let map_slot = base_m.temp.expect("materialised map has a temp slot");
                let k = self.eval(key, out);
                let k_m = self.materialise(k, Kind::Scalar, out);
                let key_slot = k_m.temp.expect("materialised key has a temp slot");
                // Emit the query/delete NOW into a result temp, so
                // its timing is its position in evaluation order
                // (del's side effect must not drift after later
                // subexpressions). The map temp stays pending until
                // the enclosing flush, keeping the map alive.
                let slot = self.alloc();
                out.push(IrInstr::Store {
                    slot,
                    value: if is_del {
                        IrExpr::MapDel { map_slot, key_slot }
                    } else {
                        IrExpr::MapHas { map_slot, key_slot }
                    },
                });
                Eval {
                    value: IrExpr::Var {
                        slot,
                        ty: IrType::Bool,
                    },
                    tag: None,
                    own: Own::Scalar,
                    kind: Kind::Scalar,
                    temp: Some(slot),
                }
            }
            HirExpr::JsonBuiltin { op, args, ty } => {
                // Materialise arguments (the JSON argument as a
                // counted container, scalars as scalars) and emit
                // the call NOW into a result temp, so errors and
                // evaluation order match the source position. A
                // Json result is owned: parse allocates a fresh
                // tree, get/at retain the child in the runtime,
                // with_context allocates a fresh error object or
                // retains its argument on passthrough, and
                // expect_ok retains its argument, so the result
                // survives the argument temp's release at the
                // enclosing flush. Construction (v3.7) is the
                // same shape: constructors allocate a fresh
                // node, json_set/json_push allocate a shallow
                // copy retaining every child they store
                // (copied children and the new value), so the
                // result survives both argument temps.
                let mut arg_slots = Vec::new();
                for (i, arg) in args.iter().enumerate() {
                    let e = self.eval(arg, out);
                    let dest = if op.arg_is_counted_json(i) {
                        Kind::Container
                    } else {
                        Kind::Scalar
                    };
                    let m = self.materialise(e, dest, out);
                    arg_slots.push(m.temp.expect("materialised json argument"));
                }
                let slot = self.alloc();
                out.push(IrInstr::Store {
                    slot,
                    value: IrExpr::JsonCall {
                        op: *op,
                        args: arg_slots,
                        ty: ty.clone(),
                    },
                });
                let kind = ty_proof(ty).kind();
                let own = if kind == Kind::Container {
                    Own::Owned
                } else {
                    Own::Scalar
                };
                if own == Own::Owned {
                    self.pending.push((slot, None));
                }
                Eval {
                    value: IrExpr::Var {
                        slot,
                        ty: ty.clone(),
                    },
                    tag: None,
                    own,
                    kind,
                    temp: Some(slot),
                }
            }
            HirExpr::HttpBuiltin { op, args, ty } => {
                // Like a Json result: the runtime builds a fresh
                // owned JSON tree; URL/body are strings, the _h
                // headers map is a counted container (the
                // runtime only reads it). Emit the call NOW so
                // the network exchange happens at the source
                // position.
                let mut arg_slots = Vec::new();
                for (i, arg) in args.iter().enumerate() {
                    let e = self.eval(arg, out);
                    let is_headers =
                        matches!(op, HttpOp::GetH | HttpOp::PostJsonH) && i == args.len() - 1;
                    let dest = if is_headers {
                        Kind::Container
                    } else {
                        Kind::Scalar
                    };
                    let m = self.materialise(e, dest, out);
                    arg_slots.push(m.temp.expect("materialised http argument"));
                }
                let slot = self.alloc();
                out.push(IrInstr::Store {
                    slot,
                    value: IrExpr::HttpCall {
                        op: *op,
                        args: arg_slots,
                        ty: ty.clone(),
                    },
                });
                self.pending.push((slot, None));
                Eval {
                    value: IrExpr::Var {
                        slot,
                        ty: ty.clone(),
                    },
                    tag: None,
                    own: Own::Owned,
                    kind: Kind::Container,
                    temp: Some(slot),
                }
            }
            HirExpr::SysBuiltin { op, args, ty } => {
                // Arguments are scalars; emit NOW so file/env/
                // sleep effects happen at the source position.
                // Container results (args array, JSON trees) are
                // owned fresh allocations; string results are
                // interned scalars, never released.
                let mut arg_slots = Vec::new();
                for arg in args {
                    let e = self.eval(arg, out);
                    let m = self.materialise(e, Kind::Scalar, out);
                    arg_slots.push(m.temp.expect("materialised sys argument"));
                }
                let slot = self.alloc();
                out.push(IrInstr::Store {
                    slot,
                    value: IrExpr::SysCall {
                        op: *op,
                        args: arg_slots,
                        ty: ty.clone(),
                    },
                });
                let kind = ty_proof(ty).kind();
                let own = if kind == Kind::Container {
                    Own::Owned
                } else {
                    Own::Scalar
                };
                if own == Own::Owned {
                    self.pending.push((slot, None));
                }
                Eval {
                    value: IrExpr::Var {
                        slot,
                        ty: ty.clone(),
                    },
                    tag: None,
                    own,
                    kind,
                    temp: Some(slot),
                }
            }
        }
    }

    fn release_slot(&self, slot: usize, tag: Option<usize>, kind: Kind, out: &mut Vec<IrInstr>) {
        match kind {
            Kind::Container => out.push(IrInstr::Release { slot }),
            Kind::Unknown => {
                // An unproven slot always carries a tag slot;
                // silently skipping the release would leak if that
                // invariant ever broke (audit F3).
                let ts = tag.expect("unproven slot without a tag slot");
                out.push(IrInstr::ReleaseCond { slot, tag: ts });
            }
            Kind::Scalar => {}
        }
    }

    fn release_for_stack(&self, out: &mut Vec<IrInstr>) {
        for (var_slot, var_tag, var_kind, arr_slot) in self.for_stack.iter().rev() {
            self.release_slot(*var_slot, *var_tag, *var_kind, out);
            out.push(IrInstr::Release { slot: *arr_slot });
        }
    }

    fn stmt(&mut self, stmt: &HirStmt, out: &mut Vec<IrInstr>) {
        let mark = self.pending.len();
        match stmt {
            HirStmt::Decl { name, value, .. } => {
                let kind = self.alloc_binding_kind(&value.ty());
                let e = self.eval(value, out);
                let m = self.materialise(e, kind, out);
                let slot = self.alloc();
                let tag = if kind == Kind::Unknown {
                    Some(self.alloc())
                } else {
                    None
                };
                // Release the previous iteration's value (slot is
                // null on first execution; release is null-safe).
                self.release_slot(slot, tag, kind, out);
                self.transfer(&m);
                out.push(IrInstr::Store {
                    slot,
                    value: m.value,
                });
                if let (Some(ts), Some(tag_expr)) = (tag, m.tag) {
                    out.push(IrInstr::Store {
                        slot: ts,
                        value: tag_expr,
                    });
                }
                self.env.insert(
                    name.clone(),
                    VarSlot {
                        slot,
                        tag,
                        kind,
                        ty: value.ty(),
                    },
                );
                self.releasable.push((slot, tag, kind));
            }
            HirStmt::Assign { name, value, .. } => {
                let vs = self.env.get(name).cloned().expect("declared variable");
                // `a = push(a, v)`: the target slot is about to
                // be overwritten and the base temporary is
                // released right after the push, so a runtime
                // refcount of exactly 2 proves no alias or
                // container observes the block and in-place
                // append cannot change any visible value
                // (v3.9.0, CP4). Any other shape copies.
                if let HirExpr::Push { array, .. } = value {
                    if let HirExpr::Var {
                        name: base_name, ..
                    } = &**array
                    {
                        if base_name == name {
                            self.push_reuse_rc = Some(2);
                        }
                    }
                }
                let e = self.eval(value, out);
                self.push_reuse_rc = None;
                let m = self.materialise(e, vs.kind, out);
                self.release_slot(vs.slot, vs.tag, vs.kind, out);
                self.transfer(&m);
                out.push(IrInstr::Store {
                    slot: vs.slot,
                    value: m.value,
                });
                if let (Some(ts), Some(tag_expr)) = (vs.tag, m.tag) {
                    out.push(IrInstr::Store {
                        slot: ts,
                        value: tag_expr,
                    });
                }
            }
            HirStmt::IndexAssign {
                name,
                index,
                value,
                is_map,
            } => {
                let vs = self.env.get(name).cloned().expect("declared variable");
                let idx = self.eval(index, out);
                let idx_m = self.materialise(idx, Kind::Scalar, out);
                if !is_map {
                    out.push(IrInstr::BoundsCheck {
                        slot: vs.slot,
                        index: idx_m.value.clone(),
                    });
                }
                let elem_ty = match &vs.ty {
                    IrType::Array(elem) => (**elem).clone(),
                    IrType::Map(elem) => (**elem).clone(),
                    _ => IrType::Unknown,
                };
                let elem_kind = ty_proof(&elem_ty).kind();
                let e = self.eval(value, out);
                let m = self.materialise(e, elem_kind, out);
                self.transfer(&m);
                // Header shape after the store comes from the new
                // value (proven type, or its runtime tag): every
                // other element/value shares its type instantiation.
                let container_ty = if *is_map {
                    IrType::Map(Box::new(elem_ty.clone()))
                } else {
                    IrType::Array(Box::new(elem_ty.clone()))
                };
                let shape = shape_spec(&container_ty, &elem_ty, tag_slot_of(&m), true);
                if *is_map {
                    out.push(IrInstr::MapPut {
                        map_slot: vs.slot,
                        key: idx_m.value,
                        value: m.value,
                        shape,
                    });
                } else {
                    out.push(IrInstr::IndexStore {
                        slot: vs.slot,
                        index: idx_m.value,
                        value: m.value,
                        shape,
                    });
                }
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let c = self.eval(cond, out);
                let c_m = self.materialise(c, Kind::Scalar, out);
                self.flush(mark, out);
                let mut then_out = Vec::new();
                for s in then_body {
                    self.stmt(s, &mut then_out);
                }
                let mut else_out = Vec::new();
                for s in else_body {
                    self.stmt(s, &mut else_out);
                }
                out.push(IrInstr::If {
                    cond: c_m.value,
                    then_body: then_out,
                    else_body: else_out,
                });
                return;
            }
            HirStmt::While { cond, body } => {
                let mut cond_out = Vec::new();
                let cmark = self.pending.len();
                let c = self.eval(cond, &mut cond_out);
                let c_m = self.materialise(c, Kind::Scalar, &mut cond_out);
                self.flush(cmark, &mut cond_out);
                let mut body_out = Vec::new();
                for s in body {
                    self.stmt(s, &mut body_out);
                }
                out.push(IrInstr::While {
                    cond_instrs: cond_out,
                    cond: c_m.value,
                    body: body_out,
                });
                return;
            }
            HirStmt::For {
                var,
                array,
                elem_ty,
                is_map,
                body,
            } => {
                let arr = self.eval(array, out);
                let arr_m = self.materialise(arr, Kind::Container, out);
                self.transfer(&arr_m);
                let arr_slot = arr_m.temp.expect("array materialised");
                let idx_slot = self.alloc();
                let first_slot = self.alloc();
                out.push(IrInstr::Store {
                    slot: idx_slot,
                    value: IrExpr::Int(0),
                });
                out.push(IrInstr::Store {
                    slot: first_slot,
                    value: IrExpr::Int(1),
                });
                // The loop variable is its own binding; a map
                // loop variable holds an interned key string and
                // is always scalar.
                let binding_kind = self.alloc_binding_kind(elem_ty);
                let var_kind = if *is_map { Kind::Scalar } else { binding_kind };
                let var_slot = self.alloc();
                let var_tag = if var_kind == Kind::Unknown {
                    Some(self.alloc())
                } else {
                    None
                };
                let shadowed = self.env.insert(
                    var.clone(),
                    VarSlot {
                        slot: var_slot,
                        tag: var_tag,
                        kind: var_kind,
                        ty: elem_ty.clone(),
                    },
                );
                // Condition instructions advance the index (so
                // continue still advances), guarded by first flag.
                let cond_instrs = vec![IrInstr::If {
                    cond: IrExpr::Bin {
                        op: IrBinOp::Eq,
                        left: Box::new(IrExpr::Var {
                            slot: first_slot,
                            ty: IrType::Int,
                        }),
                        right: Box::new(IrExpr::Int(1)),
                        ty: IrType::Bool,
                        is_float: false,
                    },
                    then_body: vec![IrInstr::Store {
                        slot: first_slot,
                        value: IrExpr::Int(0),
                    }],
                    else_body: vec![IrInstr::Store {
                        slot: idx_slot,
                        value: IrExpr::Bin {
                            op: IrBinOp::Add,
                            left: Box::new(IrExpr::Var {
                                slot: idx_slot,
                                ty: IrType::Int,
                            }),
                            right: Box::new(IrExpr::Int(1)),
                            ty: IrType::Int,
                            is_float: false,
                        },
                    }],
                }];
                let cond = IrExpr::Bin {
                    op: IrBinOp::Lt,
                    left: Box::new(IrExpr::Var {
                        slot: idx_slot,
                        ty: IrType::Int,
                    }),
                    right: Box::new(IrExpr::Len {
                        value: Box::new(IrExpr::Var {
                            slot: arr_slot,
                            ty: IrType::Unknown,
                        }),
                        is_string: false,
                    }),
                    ty: IrType::Bool,
                    is_float: false,
                };
                let mut body_out = Vec::new();
                // Element/key store: retain new, release old, store.
                // Map keys are interned copies (scalar strings that
                // outlive the map), so there is nothing to retain;
                // the index walks the live entries, so inserting
                // during iteration appends keys that will be visited
                // and deleting shifts later keys left (deleting the
                // current key skips the next one) — defined, and
                // documented as do-not-mutate-during-iteration.
                let elem_temp = self.alloc();
                if *is_map {
                    body_out.push(IrInstr::MapKeyAt {
                        slot: elem_temp,
                        map_slot: arr_slot,
                        index_slot: idx_slot,
                    });
                } else {
                    body_out.push(IrInstr::Store {
                        slot: elem_temp,
                        value: IrExpr::Index {
                            array: Box::new(IrExpr::Var {
                                slot: arr_slot,
                                ty: IrType::Unknown,
                            }),
                            index: Box::new(IrExpr::Var {
                                slot: idx_slot,
                                ty: IrType::Int,
                            }),
                            ty: elem_ty.clone(),
                        },
                    });
                }
                let elem_tag_temp = self.alloc();
                body_out.push(IrInstr::Store {
                    slot: elem_tag_temp,
                    value: if *is_map {
                        IrExpr::Int(-1)
                    } else {
                        IrExpr::TagFromShape {
                            container_slot: arr_slot,
                        }
                    },
                });
                match var_kind {
                    Kind::Container if !is_map => {
                        body_out.push(IrInstr::Retain { slot: elem_temp })
                    }
                    Kind::Unknown => body_out.push(IrInstr::RetainCond {
                        slot: elem_temp,
                        tag: elem_tag_temp,
                    }),
                    _ => {}
                }
                self.release_slot(var_slot, var_tag, var_kind, &mut body_out);
                body_out.push(IrInstr::Store {
                    slot: var_slot,
                    value: IrExpr::Var {
                        slot: elem_temp,
                        ty: elem_ty.clone(),
                    },
                });
                if let Some(ts) = var_tag {
                    body_out.push(IrInstr::Store {
                        slot: ts,
                        value: IrExpr::Var {
                            slot: elem_tag_temp,
                            ty: IrType::Int,
                        },
                    });
                }
                self.for_stack.push((var_slot, var_tag, var_kind, arr_slot));
                for s in body {
                    self.stmt(s, &mut body_out);
                }
                self.for_stack.pop();
                out.push(IrInstr::While {
                    cond_instrs,
                    cond,
                    body: body_out,
                });
                self.release_slot(var_slot, var_tag, var_kind, out);
                out.push(IrInstr::Release { slot: arr_slot });
                match shadowed {
                    Some(old) => {
                        self.env.insert(var.clone(), old);
                    }
                    None => {
                        self.env.remove(var);
                    }
                }
                self.flush(mark, out);
                return;
            }
            HirStmt::Print { value } => {
                let e = self.eval(value, out);
                out.push(IrInstr::Print { value: e.value });
            }
            HirStmt::Return { value, .. } => {
                let e = self.eval(value, out);
                let m = self.materialise(e, self.ret_kind, out);
                self.transfer(&m);
                self.flush(mark, out);
                self.release_for_stack(out);
                for (slot, tag, kind) in self.releasable.clone().iter().rev() {
                    self.release_slot(*slot, *tag, *kind, out);
                }
                out.push(IrInstr::Return {
                    value: m.value,
                    tag: if self.ret_kind == Kind::Unknown {
                        m.tag
                    } else {
                        None
                    },
                });
                return;
            }
            HirStmt::Break => out.push(IrInstr::Break),
            HirStmt::Continue => out.push(IrInstr::Continue),
        }
        self.flush(mark, out);
    }

    fn function(&mut self, func: &HirFunction) -> IrFunction {
        self.func = func.name.clone();
        self.env.clear();
        self.next_slot = 0;
        self.next_binding = func.params.len();
        self.pending.clear();
        self.releasable.clear();
        self.for_stack.clear();
        let (param_kinds, ret_kind) = self.fn_kinds(&func.name);
        self.ret_kind = if func.name == "main" {
            Kind::Scalar
        } else {
            ret_kind
        };
        let mut params = Vec::new();
        for (i, name) in func.params.iter().enumerate() {
            let kind = param_kinds.get(i).copied().unwrap_or(Kind::Unknown);
            let slot = self.alloc();
            let tag = if kind == Kind::Unknown {
                Some(self.alloc())
            } else {
                None
            };
            params.push(IrParam { slot, tag });
            self.env.insert(
                name.clone(),
                VarSlot {
                    slot,
                    tag,
                    kind,
                    ty: IrType::Unknown,
                },
            );
            self.releasable.push((slot, tag, kind));
        }
        let mut body = Vec::new();
        match &func.body {
            HirBody::Expr(expr) => {
                let mark = self.pending.len();
                let e = self.eval(expr, &mut body);
                let m = self.materialise(e, self.ret_kind, &mut body);
                self.transfer(&m);
                self.flush(mark, &mut body);
                for (slot, tag, kind) in self.releasable.clone().iter().rev() {
                    self.release_slot(*slot, *tag, *kind, &mut body);
                }
                body.push(IrInstr::Return {
                    value: m.value,
                    tag: if self.ret_kind == Kind::Unknown {
                        m.tag
                    } else {
                        None
                    },
                });
            }
            HirBody::Block(stmts) => {
                for s in stmts {
                    self.stmt(s, &mut body);
                }
                if func.name == "main" {
                    for (slot, tag, kind) in self.releasable.clone().iter().rev() {
                        self.release_slot(*slot, *tag, *kind, &mut body);
                    }
                } else {
                    // Fallthrough (unreachable when every path
                    // returns): release and return a scalar.
                    for (slot, tag, kind) in self.releasable.clone().iter().rev() {
                        self.release_slot(*slot, *tag, *kind, &mut body);
                    }
                    body.push(IrInstr::Return {
                        value: IrExpr::Int(0),
                        tag: if self.ret_kind == Kind::Unknown {
                            Some(IrExpr::Int(-1))
                        } else {
                            None
                        },
                    });
                }
            }
        }
        IrFunction {
            name: func.name.clone(),
            params,
            ret_tag: func.name != "main" && self.ret_kind == Kind::Unknown,
            body,
        }
    }
}

/// Lower a typechecked HIR module to RC IR.
pub fn lower(module: &HirModule) -> IrModule {
    let mut infer = Infer::new(module);
    infer.run();
    let mut lower = Lower {
        infer: &infer,
        func: String::new(),
        env: HashMap::new(),
        next_slot: 0,
        next_binding: 0,
        pending: Vec::new(),
        releasable: Vec::new(),
        for_stack: Vec::new(),
        ret_kind: Kind::Scalar,
        push_reuse_rc: None,
    };
    let functions = module.functions.iter().map(|f| lower.function(f)).collect();
    IrModule { functions }
}
