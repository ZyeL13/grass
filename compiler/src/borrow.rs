//! Ownership, borrowing and drop analysis (v0.6) — ROADMAP stage 5.
//!
//! WHY this file exists: v0.5 put arrays on the heap and never freed
//! them. This pass proves who owns every array, inserts the `free`
//! calls (drops), and rejects programs that would use an array after
//! giving it away. It runs on the HIR (typed, named) between the
//! typechecker and lowering, and returns a rewritten HIR with drops
//! and moves made explicit. No interactive dialog yet: where a
//! trade-off exists, v0.6 picks the safe conservative answer and the
//! cost (a possible leak, never a crash) is documented, not hidden.
//!
//! The model, in one paragraph: every array has exactly one owner.
//! Declaring `b := a` *moves* the array from `a` to `b`; using `a`
//! afterwards is a compile error until `a` is assigned a new array.
//! Reading an array without taking it — `len(a)`, `a[0]`, `print(a)`,
//! passing it to a function that only looks — is a *borrow* and
//! changes nothing. Owned arrays are freed at the end of `main`, on
//! reassignment, and (for temporaries like `print([1, 2])`) at the
//! end of the statement. Moving nulls the source slot, and
//! `free(NULL)` is a no-op, so a drop is safe on every control-flow
//! path even when a move happened in only one branch.
//!
//! Functions get a *summary*: for each parameter, whether the
//! function borrows it, consumes it (stores it inside the returned
//! value), or may return it directly (`fn id(x) => x`); and whether
//! the result is fresh, borrowed (an element, `fn first(a) => a[0]`),
//! or aliases some parameters. Summaries are computed callees-first
//! over mutually-recursive groups, widening until stable — the same
//! grouping the typechecker uses. A recursive function's result is
//! conservatively assumed to alias its parameters unless the group
//! proves otherwise by widening from that assumption... it cannot
//! narrow, so recursion stays conservative: the caller moves the
//! argument when it stores the result. That can leak in rare cases;
//! it can never double-free.
//!
//! Interactive decisions (v0.7): where ownership is genuinely
//! ambiguous — an `if` value that is owned on one branch and
//! borrowed on the other — the compiler asks instead of assuming,
//! when the mode allows it. `auto` picks the safe leak and reports
//! the cost; `interactive` leaves the decision undecided for the
//! Go CLI to ask about (this pass never prompts); `strict` refuses
//! without a policy. The project's `grass.policy` file records the
//! answer (`ambiguous-ownership = "clone" | "leak" | "reject"`), so
//! the question is asked once per project, not once per compile.
//! Human confirmation never replaces the safety proof: every
//! strategy on offer is memory-safe; they differ only in cost.
//!
//! Invariants (audit rounds 7-10): (1) a join never narrows — a
//! fact proven on one path only (exact parameter alias, ownership)
//! is widened at the merge, never unioned into a proof; (2) a fresh
//! temporary is never freed while a holder lives — the holder gets
//! a deep clone, or the leak is declared as a decision; (3) an
//! intentional leak is an announced leak (decision + README) and
//! is honoured: declaring it suppresses the temporary's free AND
//! any local drop that would free the leaked value, it does not
//! merely label it (audit SA8-2/SA9-3); (4) a deep clone at an
//! ownership boundary that changes observable aliasing is
//! announced as a `boundary-clone` decision (audit SA8-4/SEC9-5);
//! (5) any value crossing a boundary (return, store, call
//! argument, index-assign, push value/base, container element)
//! whose provenance is not proven owned-fresh on all paths —
//! tracked as a risk marker in its provenance, propagated
//! through containers, calls, push and index; a contained
//! borrowed element mints a borrow marker naming its source, so
//! containment can never launder provenance to Fresh — is
//! deep-cloned when its type is proven (by the value, its
//! elements, or the target, never by an unrelated argument), or
//! declared-leaked and honoured when it is not. Markers attach
//! to containment, not mention. No shape exceptions (audit
//! rounds 9-10).
//!
//! Honest limits (leaks, never unsoundness — audit round 4 found a
//! use-after-free in the first version of this pass, fixed in
//! v0.6.1; see BUILD-REPORT §17): elements of a dropped nested
//! array are not freed (only the outer block), and replacing an
//! element leaks the old element; a variable that owns on one
//! branch and borrows on another is not dropped; an `if` value
//! mixing a moved variable with a borrowed element is treated as
//! borrowed (the variable side leaks); recursive summaries assume
//! the result may alias any parameter. Borrowed-element safety is
//! load-bearing on the nested-element leak: `row := m[0]` stays
//! valid after `m` is reassigned only because the old element
//! block is never freed — if nested freeing is ever implemented,
//! every borrowed-element case must be re-audited. Each limit is a
//! place the interactive compiler will later ask instead of assume.

use std::collections::HashMap;

use crate::diag::Diagnostic;
use crate::types::{
    callee_first_groups, HirBody, HirExpr, HirFunction, HirModule, HirStmt, IrType,
};

/// Where an array value came from — its provenance. The analysis
/// tracks this for every array-valued expression so it knows what
/// consuming the value means: freeing it later, moving a variable,
/// or leaving it alone because somebody else owns it.
#[derive(Debug, Clone, PartialEq)]
enum Prov {
    /// Not an array (number, string, boolean): untracked, copies.
    NonArray,
    /// Newly allocated here: whoever consumes it owns it.
    Fresh,
    /// Exactly this variable's array, read directly.
    Var(String),
    /// Borrowed from inside something else (an array element, or a
    /// function's borrowed result). The source variables it may
    /// point into, when known: while a borrower is live, reassigning
    /// a source leaks the old array instead of freeing it, so the
    /// borrower can never dangle. Borrowed values are never freed
    /// by the borrower.
    Borrowed(Vec<String>),
    /// A call result that may alias one of these variables' arrays
    /// (the function may return its argument). Consuming it moves
    /// those variables.
    AliasVars(Vec<String>),
}

/// Join two provenances at a control-flow merge (the branches of an
/// `if` value). Widening only: the result must cover both.
/// Is this type proven to be an array with concrete elements?
/// Cloning anything else would read a length out of a
/// non-pointer (audit SEC-5-2).
fn concrete_array(ty: &IrType) -> bool {
    match ty {
        IrType::Array(elem) => match &**elem {
            IrType::Unknown => false,
            IrType::Array(_) => concrete_array(elem),
            _ => true,
        },
        _ => false,
    }
}


/// Strip move flags inside a value about to be deep-cloned: the
/// clone is independent, so originals must stay in their slots for
/// their normal drops to free them (otherwise the moved original
/// leaks under the clone — SA7-5).
fn unmove(expr: &mut HirExpr) {
    match expr {
        HirExpr::Var { mv, .. } => *mv = false,
        HirExpr::Neg(inner)
        | HirExpr::Len { value: inner, .. }
        | HirExpr::OwnedTemp(inner)
        | HirExpr::Clone(inner)
        | HirExpr::CloneFree(inner) => unmove(inner),
        HirExpr::CloneChain { base, indices, .. } => {
            unmove(base);
            for index in indices {
                unmove(index);
            }
        }
        HirExpr::Bin { left, right, .. } => {
            unmove(left);
            unmove(right);
        }
        HirExpr::If { cond, then_expr, else_expr, .. } => {
            unmove(cond);
            unmove(then_expr);
            unmove(else_expr);
        }
        HirExpr::Call { args, .. } => {
            for arg in args {
                unmove(arg);
            }
        }
        HirExpr::ArrayLit { elems, .. } => {
            for elem in elems {
                unmove(elem);
            }
        }
        HirExpr::Index { array, index, .. } => {
            unmove(array);
            unmove(index);
        }
        HirExpr::Push { array, value, .. } => {
            unmove(array);
            unmove(value);
        }
        HirExpr::Int(_) | HirExpr::Str(_) | HirExpr::Bool(_) => {}
    }
}

fn clone_expr(mut value: HirExpr) -> HirExpr {
    unmove(&mut value);
    HirExpr::Clone(Box::new(value))
}

/// Deep clone an ownerless temporary expression and free its
/// outer block afterwards (audit SEC9-4): cloning a push or
/// container result without freeing the source leaked it.
fn clone_free_expr(mut value: HirExpr) -> HirExpr {
    unmove(&mut value);
    HirExpr::CloneFree(Box::new(value))
}

/// Stamp a proven type onto a value about to be deep-cloned:
/// codegen clones recursively by the value's type, and the HIR
/// type may have frozen unproven before unification pinned it
/// through a target or an element (audit SA8-2/SEC9-2).
fn set_ty(value: &mut HirExpr, ty: IrType) {
    match value {
        HirExpr::Var { ty: t, .. }
        | HirExpr::If { ty: t, .. }
        | HirExpr::Call { ty: t, .. }
        | HirExpr::ArrayLit { ty: t, .. }
        | HirExpr::Index { ty: t, .. }
        | HirExpr::Push { ty: t, .. }
        | HirExpr::CloneChain { ty: t, .. } => *t = ty,
        HirExpr::OwnedTemp(inner) | HirExpr::Clone(inner) | HirExpr::CloneFree(inner) => {
            set_ty(inner, ty)
        }
        _ => {}
    }
}

/// Risk marker prefix in provenance source lists (audit round
/// 9): a contained value that is not proven owned-fresh on all
/// paths — borrowed from a fresh temporary (`FRESH_TEMP`) or
/// exactly aliasing a local whose drop would free it
/// (`\0risk:<name>`). Markers propagate through containers,
/// calls, push and index so no boundary shape loses them.
const RISK_PREFIX: &str = "\u{0}risk:";

/// Marker for a borrowed value contained in another value
/// (audit SEC10-1/2): `a[0]` inside `[a[0]]` / `wrap(a[0])` /
/// `push([], a[0])` / `c[0] = a[0]`. Direct borrowing aliases
/// truthfully and is tracked by borrower sources; containment
/// laundered provenance to Fresh and the owner (a caller
/// temporary) was freed under the holder. The marker names the
/// borrowed-from source so boundaries clone or declared-leak
/// honoured, and the summary stays Borrowed, never Fresh.
const BORROW_PREFIX: &str = "\u{0}borrow:";

fn risk_marker(name: &str) -> String {
    format!("{RISK_PREFIX}{name}")
}

fn is_risk(source: &str) -> bool {
    source.starts_with('\u{0}')
}

/// Risk markers carried by a provenance.
fn prov_risks(prov: &Prov) -> Vec<String> {
    match prov {
        Prov::Borrowed(sources) => sources.iter().filter(|s| is_risk(s)).cloned().collect(),
        _ => Vec::new(),
    }
}

fn merge_risks(into: &mut Vec<String>, risks: Vec<String>) {
    for risk in risks {
        if !into.contains(&risk) {
            into.push(risk);
        }
    }
}

/// Is this variable moved (slot nulled at runtime) inside the
/// expression? A conditional move transfers ownership on the
/// path that takes it, so it needs no risk marker and no
/// pending null (audit SA9-4).
fn moved_in(expr: &HirExpr, name: &str) -> bool {
    match expr {
        HirExpr::Var { name: n, mv, .. } => *mv && n == name,
        HirExpr::Neg(inner)
        | HirExpr::Len { value: inner, .. }
        | HirExpr::OwnedTemp(inner)
        | HirExpr::Clone(inner)
        | HirExpr::CloneFree(inner) => moved_in(inner, name),
        HirExpr::Bin { left, right, .. } => moved_in(left, name) || moved_in(right, name),
        HirExpr::If { cond, then_expr, else_expr, .. } => {
            moved_in(cond, name) || moved_in(then_expr, name) || moved_in(else_expr, name)
        }
        HirExpr::Call { args, .. } => args.iter().any(|a| moved_in(a, name)),
        HirExpr::ArrayLit { elems, .. } => elems.iter().any(|e| moved_in(e, name)),
        HirExpr::Index { array, index, .. } => moved_in(array, name) || moved_in(index, name),
        HirExpr::Push { array, value, .. } => moved_in(array, name) || moved_in(value, name),
        HirExpr::CloneChain { base, indices, .. } => {
            moved_in(base, name) || indices.iter().any(|i| moved_in(i, name))
        }
        HirExpr::Int(_) | HirExpr::Str(_) | HirExpr::Bool(_) => false,
    }
}

/// Remove `OwnedTemp` wrappers: the temporaries leak instead of
/// being freed at statement end. This is how a declared leak is
/// honoured (audit SA8-2) — the decision and the code agree.
fn strip_owned_temps(expr: HirExpr) -> HirExpr {
    match expr {
        HirExpr::OwnedTemp(inner) => strip_owned_temps(*inner),
        HirExpr::Neg(inner) => HirExpr::Neg(Box::new(strip_owned_temps(*inner))),
        HirExpr::Bin { op, left, right, ty } => HirExpr::Bin {
            op,
            left: Box::new(strip_owned_temps(*left)),
            right: Box::new(strip_owned_temps(*right)),
            ty,
        },
        HirExpr::If { cond, then_expr, else_expr, ty, line, column } => HirExpr::If {
            cond: Box::new(strip_owned_temps(*cond)),
            then_expr: Box::new(strip_owned_temps(*then_expr)),
            else_expr: Box::new(strip_owned_temps(*else_expr)),
            ty,
            line,
            column,
        },
        HirExpr::Call { name, args, ty, line, column } => HirExpr::Call {
            name,
            args: args.into_iter().map(strip_owned_temps).collect(),
            ty,
            line,
            column,
        },
        HirExpr::ArrayLit { elems, ty } => HirExpr::ArrayLit {
            elems: elems.into_iter().map(strip_owned_temps).collect(),
            ty,
        },
        HirExpr::Index { array, index, ty } => HirExpr::Index {
            array: Box::new(strip_owned_temps(*array)),
            index: Box::new(strip_owned_temps(*index)),
            ty,
        },
        HirExpr::Len { value, is_string } => HirExpr::Len {
            value: Box::new(strip_owned_temps(*value)),
            is_string,
        },
        HirExpr::Push { array, value, ty } => HirExpr::Push {
            array: Box::new(strip_owned_temps(*array)),
            value: Box::new(strip_owned_temps(*value)),
            ty,
        },
        HirExpr::Clone(inner) => HirExpr::Clone(Box::new(strip_owned_temps(*inner))),
        HirExpr::CloneFree(inner) => HirExpr::CloneFree(Box::new(strip_owned_temps(*inner))),
        HirExpr::CloneChain { base, indices, ty } => HirExpr::CloneChain {
            base: Box::new(strip_owned_temps(*base)),
            indices: indices.into_iter().map(strip_owned_temps).collect(),
            ty,
        },
        other => other,
    }
}

/// Best available span inside an expression, for decision
/// reporting (audit SEC8-2: never 0:0 when a span exists).
fn expr_span(expr: &HirExpr) -> Option<(usize, usize)> {
    match expr {
        HirExpr::Var { line, column, .. }
        | HirExpr::If { line, column, .. }
        | HirExpr::Call { line, column, .. } => Some((*line, *column)),
        HirExpr::Neg(inner)
        | HirExpr::Len { value: inner, .. }
        | HirExpr::OwnedTemp(inner)
        | HirExpr::Clone(inner)
        | HirExpr::CloneFree(inner) => expr_span(inner),
        HirExpr::CloneChain { base, indices, .. } => {
            expr_span(base).or_else(|| indices.iter().find_map(expr_span))
        }
        HirExpr::Bin { left, right, .. } => expr_span(left).or_else(|| expr_span(right)),
        HirExpr::ArrayLit { elems, .. } => elems.iter().find_map(expr_span),
        HirExpr::Index { array, index, .. } => expr_span(array).or_else(|| expr_span(index)),
        HirExpr::Push { array, value, .. } => expr_span(array).or_else(|| expr_span(value)),
        HirExpr::Int(_) | HirExpr::Str(_) | HirExpr::Bool(_) => None,
    }
}

fn join_prov(a: Prov, b: Prov) -> Prov {
    use Prov::*;
    match (a, b) {
        (NonArray, x) | (x, NonArray) => x,
        (Fresh, Fresh) => Fresh,
        (Fresh, Borrowed(s)) | (Borrowed(s), Fresh) => Borrowed(s),
        (Fresh, Var(v)) | (Var(v), Fresh) => AliasVars(vec![v]),
        (Fresh, AliasVars(vs)) | (AliasVars(vs), Fresh) => AliasVars(vs),
        (Var(x), Var(y)) => {
            if x == y {
                Var(x)
            } else {
                AliasVars(vec![x, y])
            }
        }
        (Var(v), AliasVars(mut vs)) | (AliasVars(mut vs), Var(v)) => {
            if !vs.contains(&v) {
                vs.push(v);
            }
            AliasVars(vs)
        }
        (AliasVars(mut xs), AliasVars(ys)) => {
            for y in ys {
                if !xs.contains(&y) {
                    xs.push(y);
                }
            }
            AliasVars(xs)
        }
        (Borrowed(mut xs), Borrowed(ys)) => {
            for y in ys {
                if !xs.contains(&y) {
                    xs.push(y);
                }
            }
            Borrowed(xs)
        }
        // Audit SEC-1: a value that is a moved variable on one
        // branch and a borrowed element on the other must NOT claim
        // ownership — consuming the variable does not cover the
        // element, which belongs to its own array. Treating the
        // join as borrowed leaks the variable side; claiming it
        // owned freed the element while its owner still used it.
        (Var(v), Borrowed(mut ss)) | (Borrowed(mut ss), Var(v)) => {
            if !ss.contains(&v) {
                ss.push(v);
            }
            Borrowed(ss)
        }
        (AliasVars(vs), Borrowed(mut ss)) | (Borrowed(mut ss), AliasVars(vs)) => {
            for v in vs {
                if !ss.contains(&v) {
                    ss.push(v);
                }
            }
            Borrowed(ss)
        }
    }
}

/// How a function uses one parameter.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Usage {
    /// Only looks at it (`len`, index, print, pass to a borrower).
    Borrow,
    /// Stores it inside the returned value (`fn wrap(x) => [x]`):
    /// the caller moves the argument into the call.
    Consumed,
    /// May return it directly (`fn id(x) => x`): the caller borrows
    /// the argument, and moves it only if it stores the result.
    Returned,
    /// Both, depending on the branch (`if c { [a] } else { a }`):
    /// the caller moves the argument into the call, and the result
    /// may alias it.
    ConsumedOrReturned,
}

fn join_usage(a: Usage, b: Usage) -> Usage {
    use Usage::*;
    match (a, b) {
        (Borrow, x) | (x, Borrow) => x,
        (ConsumedOrReturned, _) | (_, ConsumedOrReturned) => ConsumedOrReturned,
        (Consumed, Consumed) => Consumed,
        (Returned, Returned) => Returned,
        (Consumed, Returned) | (Returned, Consumed) => ConsumedOrReturned,
    }
}

/// What a function's result aliases.
#[derive(Debug, Clone, PartialEq)]
enum RetProv {
    /// Not an array: nothing to own or free.
    NonArray,
    /// A fresh array: the caller owns it.
    Fresh,
    /// Borrowed from inside an argument (an element): the caller
    /// must not free it.
    Borrowed,
    /// A fresh outer block containing borrowed elements
    /// (`[a[0]]`, `push(a, v)` returned): the caller clones or
    /// declared-leaks like Borrowed, but may free the outer
    /// block after cloning (audit SEC10-1; without this the
    /// callee's container leaked per call).
    FreshBorrowed,
    /// May be exactly one of these parameters, returned directly.
    AliasParams(Vec<usize>),
    /// May alias any parameter, or be borrowed: the conservative
    /// assumption for recursive functions.
    AliasAny,
}

fn join_ret(a: RetProv, b: RetProv) -> RetProv {
    use RetProv::*;
    match (a, b) {
        (NonArray, x) | (x, NonArray) => x,
        (Fresh, x) | (x, Fresh) => x,
        (AliasAny, _) | (_, AliasAny) => AliasAny,
        (Borrowed, Borrowed) => Borrowed,
        (FreshBorrowed, FreshBorrowed) => FreshBorrowed,
        (Borrowed, FreshBorrowed) | (FreshBorrowed, Borrowed) => Borrowed,
        (AliasParams(mut xs), AliasParams(ys)) => {
            for y in ys {
                if !xs.contains(&y) {
                    xs.push(y);
                }
            }
            AliasParams(xs)
        }
        (Borrowed, AliasParams(_)) | (AliasParams(_), Borrowed) => AliasAny,
        (FreshBorrowed, AliasParams(_)) | (AliasParams(_), FreshBorrowed) => AliasAny,
    }
}

/// One function's ownership summary.
#[derive(Debug, Clone, PartialEq)]
struct Summary {
    usage: Vec<Usage>,
    ret: RetProv,
}

/// Whether a variable's array is still usable here.
#[derive(Debug, Clone, Copy, PartialEq)]
enum MoveState {
    Live,
    Moved,
    /// Moved on some path (a branch, a loop iteration): using it
    /// here might read a nulled slot, so it is an error too.
    MaybeMoved,
}

/// Whether a variable owns its array (and must drop it) or borrows
/// it (and must not).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Own {
    Owned,
    Borrowed,
    /// Owned on one path, borrowed on another: not dropped (the
    /// owned path leaks; freeing could free a borrowed array).
    Ambiguous,
}

/// What the analysis knows about one variable at one program point.
#[derive(Debug, Clone, PartialEq)]
struct VarState {
    /// Arrays are tracked; numbers/strings/booleans copy freely.
    /// Parameters are conservatively `true`: a parameter may be an
    /// array at some call sites, and the summary must cover those.
    is_array: bool,
    /// Declared on every path to here. A variable declared inside a
    /// branch or loop body is not definitely initialized after it.
    init: bool,
    moved: MoveState,
    own: Own,
    /// Where the array went, for the error message, when known.
    moved_to: Option<String>,
    /// Source variables this variable's borrowed array may point
    /// into. While this borrower exists, reassigning a source
    /// leaks its old array rather than freeing it.
    borrowed_from: Vec<String>,
    /// Parameters this variable exactly aliases (`b := a`), as
    /// opposed to borrowing an element of one (`row := m[0]`).
    /// Exact aliases may transfer ownership back to the caller;
    /// element borrows never may (audit SEC6-2).
    exact_alias_of: Vec<String>,
    /// This variable is a function parameter itself.
    exact_param: bool,
    /// Best known type of the variable. HIR value types freeze at
    /// check time, before later unification pins them (audit
    /// SA8-2: `b = e` where `b: [[0]]` proves `e` concrete only
    /// through `b`); boundaries consult this before declaring a
    /// leak for an unproven type.
    ty: IrType,
    /// A declared-leak decision was already emitted for this
    /// variable's container; later boundaries must not repeat it
    /// (audit SEC8-2 duplicates).
    leak_declared: bool,
    /// Risk markers for values contained in this variable that
    /// are not proven owned-fresh (audit round 9): a temp-borrowed
    /// element or an exact alias of a dropping local. Escaping
    /// through any boundary clones or declared-leaks.
    risky_from: Vec<String>,
}

/// Source marker for an element of a fresh temporary container
/// (`[[1], [2]][0]`): no variable owns the container, so the
/// element holder is borrowed from the temporary itself. The
/// container is leaked (or the element cloned) consciously —
/// never silently freed under the holder (audit SEC6-4/5).
const FRESH_TEMP: &str = "\u{0}fresh-temp";

type State = HashMap<String, VarState>;

/// Join two states at a control-flow merge. Widening only, which is
/// what makes the loop fixpoint terminate.
fn join_state(a: &State, b: &State) -> State {
    let mut out = State::new();
    for (name, x) in a {
        match b.get(name) {
            Some(y) => {
                out.insert(
                    name.clone(),
                    VarState {
                        is_array: x.is_array || y.is_array,
                        init: x.init && y.init,
                        moved: match (x.moved, y.moved) {
                            (MoveState::Live, MoveState::Live) => MoveState::Live,
                            (MoveState::Moved, MoveState::Moved) => MoveState::Moved,
                            _ => MoveState::MaybeMoved,
                        },
                        own: if x.own == y.own { x.own } else { Own::Ambiguous },
                        moved_to: if x.moved_to == y.moved_to {
                            x.moved_to.clone()
                        } else {
                            None
                        },
                        borrowed_from: {
                            let mut sources = x.borrowed_from.clone();
                            for source in &y.borrowed_from {
                                if !sources.contains(source) {
                                    sources.push(source.clone());
                                }
                            }
                            sources
                        },
                        // Audit SEC7-1: exact-alias is a per-path
                        // fact. Joining exact with non-exact must
                        // widen to non-exact (intersection), never
                        // union into a proof of ownership.
                        exact_alias_of: x
                            .exact_alias_of
                            .iter()
                            .filter(|source| y.exact_alias_of.contains(source))
                            .cloned()
                            .collect(),
                        exact_param: x.exact_param && y.exact_param,
                        ty: if concrete_array(&x.ty) {
                            x.ty.clone()
                        } else {
                            y.ty.clone()
                        },
                        leak_declared: x.leak_declared || y.leak_declared,
                        risky_from: {
                            let mut risks = x.risky_from.clone();
                            merge_risks(&mut risks, y.risky_from.clone());
                            risks
                        },
                    },
                );
            }
            None => {
                // Declared on only one path: not definitely
                // initialized after the merge.
                let mut only = x.clone();
                only.init = false;
                out.insert(name.clone(), only);
            }
        }
    }
    for (name, y) in b {
        if !a.contains_key(name) {
            let mut only = y.clone();
            only.init = false;
            out.insert(name.clone(), only);
        }
    }
    out
}

/// Is this expression's value consumed (stored somewhere owning) or
/// only looked at?
#[derive(Debug, Clone, Copy, PartialEq)]
enum Pos {
    Owning,
    Borrowing,
    /// An argument the callee may return directly. Like borrowing
    /// (the variable is not moved), except a fresh array here is
    /// NOT an owned temporary: it may come back as the result, and
    /// freeing it at statement end would free the caller's value.
    /// If the result is only borrowed (`print(id([1]))`), the call
    /// itself is wrapped as the temporary instead.
    ReturnedArg,
    /// A returned argument whose call result is only borrowed
    /// (`print(id([a, b]))`): like `ReturnedArg` for fresh arrays
    /// (the call itself is the owned temporary, so the argument
    /// must not also be one — that double-freed), but array
    /// elements are borrowed, not moved, because the result dies
    /// with the statement.
    ReturnedBorrowed,
    /// An argument whose elements the result may borrow from
    /// (`x := first([a, b])`): elements are borrowed, not moved
    /// (audit M2), but a fresh container is not an owned
    /// temporary either — freeing it would dangle the stored
    /// element (audit SEC6-4). The container leaks consciously.
    BorrowedResultArg,
    /// A branch of an `if` value in borrowing position (audit
    /// SEC7-2): like Borrowing, except a fresh branch is not its
    /// own owned temporary — the whole `if` value is the temporary,
    /// freed once after use. Freeing the branch inside itself
    /// dangled the stored if-temp slot.
    BorrowingBranch,
    /// The array of a `for` loop: like borrowing, except elements
    /// may be stored out of the loop, so a borrowed result here
    /// escapes through its elements (audit SEC9-3). Fresh arrays
    /// are owned temporaries freed after the loop.
    ForArray,
}

/// Every variable mentioned in an expression, for borrower-source
/// tracking.
fn collect_vars(expr: &HirExpr, out: &mut Vec<String>) {
    match expr {
        HirExpr::Var { name, .. } => {
            if !out.contains(name) {
                out.push(name.clone());
            }
        }
        HirExpr::Neg(inner) | HirExpr::Len { value: inner, .. } | HirExpr::OwnedTemp(inner) | HirExpr::Clone(inner) | HirExpr::CloneFree(inner) => {
            collect_vars(inner, out)
        }
        HirExpr::Bin { left, right, .. } => {
            collect_vars(left, out);
            collect_vars(right, out);
        }
        HirExpr::If {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            collect_vars(cond, out);
            collect_vars(then_expr, out);
            collect_vars(else_expr, out);
        }
        HirExpr::Call { args, .. } => {
            for arg in args {
                collect_vars(arg, out);
            }
        }
        HirExpr::ArrayLit { elems, .. } => {
            for elem in elems {
                collect_vars(elem, out);
            }
        }
        HirExpr::Index { array, index, .. } => {
            collect_vars(array, out);
            collect_vars(index, out);
        }
        HirExpr::Push { array, value, .. } => {
            collect_vars(array, out);
            collect_vars(value, out);
        }
        HirExpr::CloneChain { base, indices, .. } => {
            collect_vars(base, out);
            for index in indices {
                collect_vars(index, out);
            }
        }
        HirExpr::Int(_) | HirExpr::Str(_) | HirExpr::Bool(_) => {}
    }
}

/// Variables mentioned outside an already-cloned subtree: a
/// clone already copied them, so they carry no further risk
/// and need no second announcement (audit SA9-7 duplicates).
fn collect_vars_uncloned(expr: &HirExpr, out: &mut Vec<String>) {
    match expr {
        HirExpr::Clone(_) | HirExpr::CloneFree(_) | HirExpr::CloneChain { .. } => {}
        HirExpr::Var { name, .. } => {
            if !out.contains(name) {
                out.push(name.clone());
            }
        }
        HirExpr::Neg(inner)
        | HirExpr::Len { value: inner, .. }
        | HirExpr::OwnedTemp(inner) => collect_vars_uncloned(inner, out),
        HirExpr::Bin { left, right, .. } => {
            collect_vars_uncloned(left, out);
            collect_vars_uncloned(right, out);
        }
        HirExpr::If { cond, then_expr, else_expr, .. } => {
            collect_vars_uncloned(cond, out);
            collect_vars_uncloned(then_expr, out);
            collect_vars_uncloned(else_expr, out);
        }
        HirExpr::Call { args, .. } => {
            for arg in args {
                collect_vars_uncloned(arg, out);
            }
        }
        HirExpr::ArrayLit { elems, .. } => {
            for elem in elems {
                collect_vars_uncloned(elem, out);
            }
        }
        HirExpr::Index { array, index, .. } => {
            collect_vars_uncloned(array, out);
            collect_vars_uncloned(index, out);
        }
        HirExpr::Push { array, value, .. } => {
            collect_vars_uncloned(array, out);
            collect_vars_uncloned(value, out);
        }
        HirExpr::Int(_) | HirExpr::Str(_) | HirExpr::Bool(_) => {}
    }
}

/// Variables whose arrays are contained in this value (audit
/// SA10-4): container elements, push base/value, consumed or
/// returned call arguments, `if` branches. A variable merely
/// mentioned — `len(e)`, `e[0]` as an int, an `if` condition —
/// contributes no risk marker: nothing of it is held.
fn collect_contained_vars(
    expr: &HirExpr,
    summaries: &HashMap<String, Summary>,
    out: &mut Vec<String>,
) {
    match expr {
        HirExpr::Clone(_) | HirExpr::CloneFree(_) | HirExpr::CloneChain { .. } => {}
        HirExpr::Var { name, .. } => {
            if !out.contains(name) {
                out.push(name.clone());
            }
        }
        HirExpr::OwnedTemp(inner) => collect_contained_vars(inner, summaries, out),
        HirExpr::ArrayLit { elems, .. } => {
            for elem in elems {
                collect_contained_vars(elem, summaries, out);
            }
        }
        HirExpr::Push { array, value, .. } => {
            collect_contained_vars(array, summaries, out);
            collect_contained_vars(value, summaries, out);
        }
        HirExpr::Call { name, args, .. } => {
            let summary = summaries.get(name);
            for (i, arg) in args.iter().enumerate() {
                let usage = summary
                    .and_then(|s| s.usage.get(i).copied())
                    .unwrap_or(Usage::Borrow);
                if usage != Usage::Borrow {
                    collect_contained_vars(arg, summaries, out);
                }
            }
        }
        HirExpr::If { then_expr, else_expr, .. } => {
            collect_contained_vars(then_expr, summaries, out);
            collect_contained_vars(else_expr, summaries, out);
        }
        _ => {}
    }
}

/// Variables this value may alias, for boundary-clone
/// announcement (audit SEC9-5/SA10-4): like contained vars,
/// plus borrowed call arguments and index bases whose element
/// the result may be (`first(m)`, `[m[0]][0]`). Number/bool
/// arguments and `len`/condition mentions alias nothing.
fn collect_aliasing_vars(expr: &HirExpr, out: &mut Vec<String>) {
    match expr {
        HirExpr::Clone(_) | HirExpr::CloneFree(_) | HirExpr::CloneChain { .. } => {}
        HirExpr::Var { name, .. } => {
            if !out.contains(name) {
                out.push(name.clone());
            }
        }
        HirExpr::OwnedTemp(inner) => collect_aliasing_vars(inner, out),
        HirExpr::ArrayLit { elems, .. } => {
            for elem in elems {
                collect_aliasing_vars(elem, out);
            }
        }
        HirExpr::Push { array, value, .. } => {
            collect_aliasing_vars(array, out);
            collect_aliasing_vars(value, out);
        }
        HirExpr::Call { args, .. } => {
            for arg in args {
                if matches!(arg.ty(), IrType::Array(_) | IrType::Unknown) {
                    collect_aliasing_vars(arg, out);
                }
            }
        }
        HirExpr::If { then_expr, else_expr, .. } => {
            collect_aliasing_vars(then_expr, out);
            collect_aliasing_vars(else_expr, out);
        }
        HirExpr::Index { array, .. } => collect_aliasing_vars(array, out),
        _ => {}
    }
}

/// How undecided trade-offs are handled (v0.7).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    /// Decide safely (leak), report the cost.
    Auto,
    /// Leave undecided; the Go CLI asks and records policy.
    Interactive,
    /// Refuse to compile without a recorded policy.
    Strict,
}

/// A strategy for ambiguous ownership.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Strategy {
    /// Treat as borrowed: never freed by the holder (may leak).
    Leak,
    /// Copy the borrowed branch: the result is owned (costs a copy).
    Clone,
    /// Refuse the program; the programmer restructures.
    Reject,
}

impl Strategy {
    pub fn name(self) -> &'static str {
        match self {
            Strategy::Leak => "leak",
            Strategy::Clone => "clone",
            Strategy::Reject => "reject",
        }
    }
}

/// Project policy from `grass.policy`.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub ambiguous_ownership: Option<Strategy>,
}

/// One trade-off the analysis met, for the Go CLI to report or ask
/// about. `chosen: None` means interactive mode left it undecided.
#[derive(Debug, Clone)]
pub struct Decision {
    pub kind: String,
    pub line: usize,
    pub column: usize,
    pub chosen: Option<String>,
    pub source: String,
}

/// A slot to null after the current statement because a
/// consumed result aliased the variable. `IfAlias` nulls only
/// when the holder actually holds the variable's array
/// (audit SA10-5 fresh-vs-`id(x)` branch).
#[derive(Debug, Clone, PartialEq)]
enum PendingNull {
    Always(String),
    IfAlias { name: String, holder: String },
}

impl PendingNull {
    fn name(&self) -> &str {
        match self {
            PendingNull::Always(name) => name,
            PendingNull::IfAlias { name, .. } => name,
        }
    }
    fn stmt(&self) -> HirStmt {
        match self {
            PendingNull::Always(name) => HirStmt::MoveNull { name: name.clone() },
            PendingNull::IfAlias { name, holder } => HirStmt::MoveNullIf {
                name: name.clone(),
                holder: holder.clone(),
            },
        }
    }
}

struct Analyzer<'a> {
    file: &'a str,
    summaries: HashMap<String, Summary>,
    diags: Vec<Diagnostic>,
    /// Diagnostics are only collected on the final pass; fixpoint
    /// warm-up iterations would report the same error repeatedly,
    /// and with narrower state than the final one.
    collect: bool,
    /// Variables whose slot must be nulled after the current
    /// statement because a call result aliasing them was consumed.
    pending_nulls: Vec<PendingNull>,
    /// Inside a function body: how each parameter has been used so
    /// far. `None` in `main`.
    usage: Option<HashMap<String, Usage>>,
    /// Declaration order in `main`, for end-of-main drops in reverse.
    decl_order: Vec<String>,
    mode: Mode,
    policy: Policy,
    decisions: Vec<Decision>,
    /// States at `break` / `continue` points, per enclosing loop
    /// (v0.8): break states join the after-loop state, continue
    /// states join the loop-head fixpoint.
    break_states: Vec<Vec<State>>,
    continue_states: Vec<Vec<State>>,
    /// Provenances of `return` values in the block function being
    /// analysed (v0.9), joined into the summary.
    return_provs: Vec<Prov>,
    /// Parameter names of the function being analysed (empty in
    /// main): provenance touching a parameter is never Fresh.
    params: Vec<String>,
    /// Span of the statement/expression being analysed, for
    /// decision reporting (audit SEC8-2).
    span: (usize, usize),
    /// A declared leak was already announced inside the current
    /// statement's expression: outer boundaries honour it
    /// (strip/suppress) without re-declaring (audit SA9-7).
    expr_leak_declared: bool,
    /// Per enclosing `for`: a temp-risk leak was declared in the
    /// body, so the loop container's temporary free must be
    /// stripped after the body is analysed (audit SEC9-2/3).
    for_temp_leak: Vec<bool>,
    /// Variables moved inside the current statement: their slots
    /// are nulled conditionally by the move itself, so an
    /// unconditional pending null would leak the untaken path
    /// (audit SA9-4).
    moved_in_stmt: Vec<String>,
}

impl<'a> Analyzer<'a> {
    fn diag(&mut self, line: usize, column: usize, message: String) {
        if self.collect {
            self.diags.push(Diagnostic::new(self.file, line, column, message));
        }
    }

    /// Record a decision at the current span (audit SEC8-2: real
    /// spans, deduplicated in `analyze`).
    fn decision(&mut self, kind: &str, chosen: &str) {
        if self.collect {
            self.decisions.push(Decision {
                kind: kind.to_string(),
                line: self.span.0,
                column: self.span.1,
                chosen: Some(chosen.to_string()),
                source: "auto".to_string(),
            });
        }
    }

    /// A declared leak: announced, and honoured by the caller
    /// stripping the temporary's free and suppressing local
    /// drops (audit SA8-2/SA9-3). Announced once per statement
    /// expression; outer boundaries honour without repeating
    /// (audit SA9-7).
    fn declared_leak(&mut self) {
        if self.collect && !self.expr_leak_declared {
            self.decision("declared-leak", "leak");
        }
        if self.collect {
            self.expr_leak_declared = true;
        }
    }

    /// Declared leak for a fresh-temporary risk: also strip the
    /// enclosing for-loop container's free, which was emitted
    /// before the body was analysed (audit SEC9-2/3).
    fn declared_leak_temp(&mut self) {
        self.declared_leak();
        if self.collect {
            self.for_temp_leak.fill(true);
        }
    }

    /// Record a decision at a value's own span when it has one
    /// (audit SA9-7: spans name the site, not the last read).
    fn decision_at(&mut self, kind: &str, chosen: &str, value: &HirExpr) {
        let saved = self.span;
        if let Some(span) = expr_span(value) {
            self.span = span;
        }
        self.decision(kind, chosen);
        self.span = saved;
    }

    /// Risk markers crossing with this value: from its
    /// provenance and from variables contained in it (audit
    /// SA10-4: mere mentions — `len(e)`, an `if` condition, an
    /// int element — carry no marker), plus a local alias result
    /// that was not transferred by a move (`[id(x)]` — x's drop
    /// would free the element, SA9-3).
    fn value_risks(&self, value: &HirExpr, prov: &Prov, state: &State, alias_escape: bool) -> Vec<String> {
        if matches!(value.ty(), IrType::Int | IrType::Str | IrType::Bool) {
            return Vec::new();
        }
        let mut risks = prov_risks(prov);
        let mut vars = Vec::new();
        collect_contained_vars(value, &self.summaries, &mut vars);
        for var in &vars {
            if let Some(st) = state.get(var) {
                merge_risks(&mut risks, st.risky_from.clone());
                merge_risks(
                    &mut risks,
                    st.borrowed_from.iter().filter(|s| is_risk(s)).cloned().collect(),
                );
            }
        }
        if alias_escape {
            if let Prov::AliasVars(aliased) = prov {
                for var in aliased {
                    if !self.params.contains(var) && !moved_in(value, var) {
                        merge_risks(&mut risks, vec![risk_marker(var)]);
                    }
                }
            }
        }
        risks
    }

    /// Risks of containing this value inside another (container
    /// element, consumed argument, push value, index-assign
    /// value): a plain borrowed element (`a[0]`, `first([[x]])`,
    /// a for element, an exact-alias local) mints a borrow
    /// marker naming its source, so containment can never
    /// launder provenance to Fresh (audit SEC10-1/2). Direct
    /// borrowing stays unmarked and aliases truthfully.
    fn containment_risks(&self, value: &HirExpr, prov: &Prov, state: &State) -> Vec<String> {
        let mut risks = self.value_risks(value, prov, state, true);
        if !matches!(value.ty(), IrType::Int | IrType::Str | IrType::Bool) {
            if let Prov::Borrowed(sources) = prov {
                for source in sources {
                    if !is_risk(source) {
                        merge_risks(&mut risks, vec![format!("{BORROW_PREFIX}{source}")]);
                    }
                }
            }
        }
        risks
    }

    /// Honour a declared leak: suppress the drop (and pending
    /// null) of every local whose freeing would dangle the
    /// leaked value (audit SA9-3), following borrow markers
    /// through the named variable's own sources (SEC10-2 exact
    /// alias: `b := first([x]); return [b]` must not drop `x`).
    fn suppress_risk_drops(&mut self, risks: &[String], state: &mut State) {
        let mut names: Vec<String> = Vec::new();
        for risk in risks {
            if let Some(name) = risk
                .strip_prefix(RISK_PREFIX)
                .or_else(|| risk.strip_prefix(BORROW_PREFIX))
            {
                if !names.iter().any(|n| n == name) {
                    names.push(name.to_string());
                }
            }
        }
        let mut i = 0;
        while i < names.len() {
            let name = names[i].clone();
            i += 1;
            if let Some(v) = state.get(&name) {
                for source in v.borrowed_from.clone() {
                    if !is_risk(&source) && !names.contains(&source) {
                        names.push(source);
                    }
                }
            }
            self.pending_nulls.retain(|n| n.name() != name);
            if let Some(v) = state.get_mut(&name) {
                if v.own == Own::Owned {
                    v.own = Own::Ambiguous;
                }
            }
        }
    }

    /// Declare a leak and honour it: strip enclosing for
    /// containers when a fresh temporary is involved, suppress
    /// risky local drops, and — when the value escapes to an
    /// unknown owner (index-assign into a borrowed container, a
    /// consumed argument the callee stores outside its result)
    /// — mark borrowed-from parameters consumed so the caller
    /// moves the argument instead of freeing a temporary under
    /// the holder (audit SEC10-1/2).
    fn honour_declared_leak(&mut self, risks: &[String], state: &mut State, escape_unknown: bool) {
        let temp_involved = risks.iter().any(|r| {
            r == FRESH_TEMP
                || r.strip_prefix(BORROW_PREFIX)
                    .or_else(|| r.strip_prefix(RISK_PREFIX))
                    .and_then(|name| state.get(name))
                    .map(|st| {
                        st.borrowed_from.iter().any(|s| s == FRESH_TEMP)
                            || st.risky_from.iter().any(|s| s == FRESH_TEMP)
                    })
                    .unwrap_or(false)
        });
        if temp_involved {
            self.declared_leak_temp();
        } else {
            self.declared_leak();
        }
        self.suppress_risk_drops(risks, state);
        if escape_unknown {
            for risk in risks {
                if let Some(name) = risk.strip_prefix(BORROW_PREFIX) {
                    if self.params.iter().any(|p| p == name) {
                        if let Some(usage) = &mut self.usage {
                            let entry = usage.entry(name.to_string()).or_insert(Usage::Borrow);
                            *entry = join_usage(*entry, Usage::Consumed);
                        }
                    }
                }
            }
        }
    }

    /// Best proven type of a value: its HIR type when concrete,
    /// else derived from a variable's proven type, a container's
    /// element, an identity/borrowed call's argument, an index
    /// base, a push base/value, or an if branch (audit SEC9-2:
    /// `[e]`/`id(e)`/`first([e])` prove their type through `e`
    /// even when the HIR type froze unproven).
    fn effective_ty(&self, value: &HirExpr, state: &State) -> IrType {
        let ty = value.ty();
        if concrete_array(&ty) {
            return ty;
        }
        match value {
            HirExpr::Var { name, .. } => match state.get(name) {
                Some(st) if concrete_array(&st.ty) => st.ty.clone(),
                _ => ty,
            },
            HirExpr::ArrayLit { elems, .. } => match elems.first() {
                Some(elem) => {
                    let elem_ty = self.effective_ty(elem, state);
                    if concrete_array(&elem_ty)
                        || matches!(elem_ty, IrType::Int | IrType::Str | IrType::Bool)
                    {
                        IrType::Array(Box::new(elem_ty))
                    } else {
                        ty
                    }
                }
                None => ty,
            },
            HirExpr::Call { name, args, .. } => {
                let summary = self.summaries.get(name);
                match summary.map(|s| &s.ret) {
                    Some(RetProv::AliasParams(idxs)) => {
                        let mut found: Option<IrType> = None;
                        for i in idxs {
                            if let Some(arg) = args.get(*i) {
                                let arg_ty = self.effective_ty(arg, state);
                                if concrete_array(&arg_ty) {
                                    match &found {
                                        None => found = Some(arg_ty),
                                        Some(prev) if *prev != arg_ty => return ty,
                                        _ => {}
                                    }
                                }
                            }
                        }
                        found.unwrap_or(ty)
                    }
                    // Audit SA10-1: a borrowed result's type is
                    // never proven from an argument — the summary
                    // does not record which argument (or depth)
                    // it borrows from, and an unrelated concrete
                    // argument cloned a non-pointer. Only the
                    // HIR type or a target proves it. (AliasParams
                    // above is sound: the result type unifies the
                    // aliased parameters.)
                    Some(RetProv::Borrowed | RetProv::FreshBorrowed) => ty,
                    _ => ty,
                }
            }
            HirExpr::Index { array, .. } => match self.effective_ty(array, state) {
                IrType::Array(elem) if concrete_array(&elem) => *elem,
                _ => ty,
            },
            HirExpr::Push { array, value, .. } => {
                let array_ty = self.effective_ty(array, state);
                if concrete_array(&array_ty) {
                    return array_ty;
                }
                let value_ty = self.effective_ty(value, state);
                if concrete_array(&value_ty) {
                    IrType::Array(Box::new(value_ty))
                } else {
                    ty
                }
            }
            HirExpr::If { then_expr, else_expr, .. } => {
                let then_ty = self.effective_ty(then_expr, state);
                if concrete_array(&then_ty) {
                    return then_ty;
                }
                let else_ty = self.effective_ty(else_expr, state);
                if concrete_array(&else_ty) {
                    else_ty
                } else {
                    ty
                }
            }
            HirExpr::OwnedTemp(inner) | HirExpr::Clone(inner) | HirExpr::CloneFree(inner) => {
                self.effective_ty(inner, state)
            }
            _ => ty,
        }
    }

    /// A boundary deep clone that changes observable aliasing:
    /// announced, never silent (audit SA8-4). Clones of pure
    /// temporaries mention no variable and stay silent — nobody
    /// could observe the difference.
    fn boundary_clone(&mut self, value: &HirExpr) {
        let mut vars = Vec::new();
        collect_aliasing_vars(value, &mut vars);
        if !vars.is_empty() {
            self.decision_at("boundary-clone", "clone", value);
        }
    }

    /// Check a variable use: definitely initialized, not moved.
    fn check_usable(&mut self, name: &str, line: usize, column: usize, state: &State) {
        let Some(v) = state.get(name) else { return };
        if !v.is_array {
            return;
        }
        if !v.init {
            self.diag(
                line,
                column,
                format!(
                    "'{}' may not be initialized here: it is declared inside a branch or loop (declare it before the branch or loop, then assign inside)",
                    name
                ),
            );
            return;
        }
        match v.moved {
            MoveState::Live => {}
            MoveState::Moved => {
                let message = match &v.moved_to {
                    Some(to) => format!(
                        "cannot use '{}': its array was moved to {} (use that instead, or assign '{}' a new array first)",
                        name, to, name
                    ),
                    None => format!(
                        "cannot use '{}': its array was moved (assign '{}' a new array first)",
                        name, name
                    ),
                };
                self.diag(line, column, message);
            }
            MoveState::MaybeMoved => {
                self.diag(
                    line,
                    column,
                    format!(
                        "cannot use '{}': its array may have been moved in a branch or loop (assign '{}' a new array first)",
                        name, name
                    ),
                );
            }
        }
    }

    /// Record that consuming `prov` takes ownership: alias variables
    /// are moved (their slots nulled after the statement, or their
    /// parameter usage recorded inside a function). A direct `Var`
    /// was already moved by the read itself (`mv` flag); here it
    /// only records parameter usage.
    fn consume_prov(
        &mut self,
        prov: &Prov,
        state: &mut State,
        target: &str,
        holder: Option<&str>,
        record_param_usage: bool,
    ) {
        match prov {
            Prov::Var(name) => {
                if record_param_usage {
                    if let Some(usage) = &mut self.usage {
                    let entry = usage.entry(name.clone()).or_insert(Usage::Borrow);
                        *entry = join_usage(*entry, Usage::Consumed);
                    }
                }
            }
            Prov::AliasVars(vars) => {
                for name in vars {
                    // Numbers copy: consuming a call result that
                    // aliases a number variable moves nothing. (In a
                    // function body every parameter counts as a
                    // possible array, so summaries stay conservative.)
                    if !state.get(name).map(|v| v.is_array).unwrap_or(false) {
                        continue;
                    }
                    if let Some(v) = state.get_mut(name) {
                        v.moved = MoveState::Moved;
                        v.moved_to = Some(target.to_string());
                    }
                    if record_param_usage {
                        if let Some(usage) = &mut self.usage {
                            let entry = usage.entry(name.clone()).or_insert(Usage::Borrow);
                            *entry = join_usage(*entry, Usage::Consumed);
                        }
                    }
                    let pending = match holder {
                        Some(holder) if holder != name => PendingNull::IfAlias {
                            name: name.clone(),
                            holder: holder.to_string(),
                        },
                        _ => PendingNull::Always(name.clone()),
                    };
                    if !self.pending_nulls.iter().any(|n| n.name() == name) {
                        self.pending_nulls.push(pending);
                    } else if pending == PendingNull::Always(name.clone()) {
                        // An unconditional consumption inside the
                        // statement upgrades a conditional one.
                        for n in &mut self.pending_nulls {
                            if n.name() == name {
                                *n = pending.clone();
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Analyse one expression, returning its rewritten form and its
    /// provenance. `target` names where a consumed array goes, for
    /// error messages ("'b'", "an element of 'a'", "function 'f'").
    fn expr(
        &mut self,
        expr: &HirExpr,
        pos: Pos,
        state: &mut State,
        target: &str,
    ) -> (HirExpr, Prov) {
        let (rewritten, prov) = match expr {
            HirExpr::Int(v) => (HirExpr::Int(*v), Prov::NonArray),
            HirExpr::Str(s) => (HirExpr::Str(s.clone()), Prov::NonArray),
            HirExpr::Bool(b) => (HirExpr::Bool(*b), Prov::NonArray),
            HirExpr::Var {
                name,
                ty,
                line,
                column,
                ..
            } => {
                self.span = (*line, *column);
                self.check_usable(name, *line, *column, state);
                let is_array = state.get(name).map(|v| v.is_array).unwrap_or(false);
                // Audit H-B: a borrowed variable does not own its
                // array; reading it yields Borrowed provenance, never
                // a move into full ownership.
                // Audit SEC6-3: Ambiguous means "maybe borrowed";
                // it must never move into full ownership either.
                let borrowed = state
                    .get(name)
                    .map(|v| v.own != Own::Owned)
                    .unwrap_or(false);
                let mut mv = false;
                if is_array && !borrowed && pos == Pos::Owning {
                    // A move: lowering loads the pointer and nulls
                    // the slot, so the end-of-main drop frees
                    // nothing and the new owner frees it once.
                    mv = true;
                    if !self.moved_in_stmt.contains(name) {
                        self.moved_in_stmt.push(name.clone());
                    }
                    if let Some(v) = state.get_mut(name) {
                        v.moved = MoveState::Moved;
                        v.moved_to = Some(target.to_string());
                    }
                }
                let prov = if !is_array {
                    Prov::NonArray
                } else if borrowed {
                    let v = state.get(name);
                    let exact: Vec<String> = match v {
                        Some(v) if v.exact_param => vec![name.clone()],
                        Some(v) => v.exact_alias_of.clone(),
                        None => Vec::new(),
                    };
                    let other_sources = v
                        .map(|v| {
                            v.borrowed_from
                                .iter()
                                .any(|s| !exact.contains(s))
                                || !v.risky_from.is_empty()
                        })
                        .unwrap_or(false);
                    if !exact.is_empty() && !other_sources {
                        // Exact alias of a parameter on every path:
                        // the value may be returned to the caller
                        // as that parameter, never claimed Fresh
                        // (SEC6-2/SEC7-1).
                        Prov::AliasVars(exact)
                    } else {
                        let mut sources = v
                            .map(|v| v.borrowed_from.clone())
                            .unwrap_or_default();
                        if let Some(v) = v {
                            merge_risks(&mut sources, v.risky_from.clone());
                        }
                        if sources.is_empty() {
                            sources.push(FRESH_TEMP.to_string());
                        }
                        Prov::Borrowed(sources)
                    }
                } else {
                    Prov::Var(name.clone())
                };
                (
                    HirExpr::Var {
                        name: name.clone(),
                        ty: ty.clone(),
                        line: *line,
                        column: *column,
                        mv,
                    },
                    prov,
                )
            }
            HirExpr::Neg(inner) => {
                let (inner, _) = self.expr(inner, Pos::Borrowing, state, target);
                (HirExpr::Neg(Box::new(inner)), Prov::NonArray)
            }
            HirExpr::Bin {
                op,
                left,
                right,
                ty,
            } => {
                let (left, _) = self.expr(left, Pos::Borrowing, state, target);
                let (right, _) = self.expr(right, Pos::Borrowing, state, target);
                (
                    HirExpr::Bin {
                        op: *op,
                        left: Box::new(left),
                        right: Box::new(right),
                        ty: ty.clone(),
                    },
                    Prov::NonArray,
                )
            }
            HirExpr::If {
                cond,
                then_expr,
                else_expr,
                ty,
                line,
                column,
            } => {
                let (cond, _) = self.expr(cond, Pos::Borrowing, state, target);
                // Branches take the `if` value's own position: the
                // branch value becomes the `if` value, so it is
                // moved only when the `if` value is consumed.
                // Merely looking through an `if` (`print(if c { a }
                // else { b })`) borrows (audit M1).
                let branch_pos = if matches!(pos, Pos::Borrowing | Pos::ForArray) {
                    Pos::BorrowingBranch
                } else {
                    pos
                };
                let mut then_state = state.clone();
                let (mut then_expr, mut then_prov) =
                    self.expr(then_expr, branch_pos, &mut then_state, target);
                let mut else_state = state.clone();
                let (mut else_expr, mut else_prov) =
                    self.expr(else_expr, branch_pos, &mut else_state, target);
                *state = join_state(&then_state, &else_state);
                // Ambiguous ownership (v0.7 decision point): owned
                // on one branch, borrowed on the other, and the
                // value is stored. Leak, clone, or reject — policy
                // decides, auto leaks and reports, interactive
                // asks, strict refuses.
                // Borrowing position counts too (SEC7-2): a fresh
                // branch next to a borrowed/variable branch cannot
                // be freed as a plain temporary without dangling
                // or leaking silently, so it is the same decision.
                // W1 (audit round 8): in pure borrowing position
                // only a fresh branch needs the decision (it would
                // leak or dangle as a plain temporary). Borrowed
                // vs variable borrows safely with no decision, so
                // strict/interactive must not refuse or prompt.
                // In owning position, fresh vs parameter-alias is
                // ambiguous too: the fresh branch would leak
                // ownerless under an AliasParams summary (SEC8-1b
                // family).
                let fresh_branch = then_prov == Prov::Fresh || else_prov == Prov::Fresh;
                let borrowed_branch = matches!(then_prov, Prov::Borrowed(_))
                    || matches!(else_prov, Prov::Borrowed(_));
                let owned_branch = matches!(
                    then_prov,
                    Prov::Var(_) | Prov::AliasVars(_) | Prov::Fresh
                ) || matches!(
                    else_prov,
                    Prov::Var(_) | Prov::AliasVars(_) | Prov::Fresh
                );
                let alias_branch = matches!(then_prov, Prov::AliasVars(_))
                    || matches!(else_prov, Prov::AliasVars(_))
                    || matches!(&then_prov, Prov::Var(v) if self.params.contains(v))
                    || matches!(&else_prov, Prov::Var(v) if self.params.contains(v));
                let ambiguous = match pos {
                    // Audit SEC9-1/3: borrowed-result arguments are
                    // owning boundaries too — the result escapes
                    // through the call.
                    Pos::Owning | Pos::ReturnedArg | Pos::BorrowedResultArg | Pos::ForArray => {
                        (borrowed_branch && owned_branch)
                            || (fresh_branch && alias_branch)
                    }
                    Pos::Borrowing | Pos::BorrowingBranch | Pos::ReturnedBorrowed => {
                        fresh_branch && (borrowed_branch || owned_branch)
                            && !(then_prov == Prov::Fresh && else_prov == Prov::Fresh)
                    }
                };
                if ambiguous {
                    let (strategy, chosen, source) = match self.policy.ambiguous_ownership {
                        Some(strategy) => (
                            strategy,
                            Some(strategy.name().to_string()),
                            "policy".to_string(),
                        ),
                        None => match self.mode {
                            Mode::Auto => (
                                Strategy::Leak,
                                Some("leak".to_string()),
                                "auto".to_string(),
                            ),
                            Mode::Interactive => {
                                (Strategy::Leak, None, "undecided".to_string())
                            }
                            Mode::Strict => {
                                self.diag(
                                    *line,
                                    *column,
                                    "ambiguous ownership: this 'if' value is owned on one branch and borrowed on the other, and strict mode does not assume (set ambiguous-ownership in grass.policy, or restructure)".to_string(),
                                );
                                (Strategy::Leak, Some("leak".to_string()), "strict".to_string())
                            }
                        },
                    };
                    // Audit SEC-5-2: cloning a value whose type is
                    // not proven to be an array (polymorphic body
                    // instantiated at Int/Str) would read a length
                    // out of a non-pointer. Clone only proven
                    // arrays; otherwise leak (safe).
                    let strategy = if strategy == Strategy::Clone && !concrete_array(ty) {
                        Strategy::Leak
                    } else {
                        strategy
                    };
                    // Audit SA-5: report the strategy that actually
                    // runs. A clone downgraded to leak for an
                    // unproven type must not report "clone".
                    if self.collect {
                        let chosen = chosen.map(|_| strategy.name().to_string());
                        self.decisions.push(Decision {
                            kind: "ambiguous-ownership".to_string(),
                            line: *line,
                            column: *column,
                            chosen,
                            source,
                        });
                    }
                    match strategy {
                        Strategy::Clone => {
                            if matches!(
                                then_prov,
                                Prov::Borrowed(_) | Prov::Var(_) | Prov::AliasVars(_)
                            ) {
                                then_expr = clone_expr(then_expr);
                                then_prov = Prov::Fresh;
                            }
                            if matches!(
                                else_prov,
                                Prov::Borrowed(_) | Prov::Var(_) | Prov::AliasVars(_)
                            ) {
                                else_expr = clone_expr(else_expr);
                                else_prov = Prov::Fresh;
                            }
                        }
                        Strategy::Reject => {
                            self.diag(
                                *line,
                                *column,
                                "ambiguous ownership: this 'if' value is owned on one branch and borrowed on the other, and the project policy rejects it (restructure, or change ambiguous-ownership in grass.policy)".to_string(),
                            );
                        }
                        Strategy::Leak => {}
                    }
                }
                (
                    HirExpr::If {
                        cond: Box::new(cond),
                        then_expr: Box::new(then_expr),
                        else_expr: Box::new(else_expr),
                        ty: ty.clone(),
                        line: *line,
                        column: *column,
                    },
                    join_prov(then_prov, else_prov),
                )
            }
            HirExpr::Call { name, args, ty, line, column } => {
                let summary = self
                    .summaries
                    .get(name)
                    .cloned()
                    .unwrap_or(Summary {
                        usage: vec![Usage::Borrow; args.len()],
                        ret: RetProv::AliasAny,
                    });
                // Stored borrowed result with proven type: deep
                // clone it, so argument temporaries can die at
                // statement end and the holder owns the copy
                // (SEC7-4: no per-call leak, no dangling element).
                // Audit SEC8-1c: the same clone must fire when the
                // result escapes through a wrapper argument
                // (`id(first([[7]]))`, ReturnedArg/ReturnedBorrowed),
                // not only in Owning position — otherwise the
                // container leaks silently per call.
                // Audit SEC8-1b: a result that may alias several
                // parameters (`pick([7], [8], c)`) clones too, so
                // every fresh argument temporary is freed and the
                // holder owns the copy; the untaken argument is
                // not left ownerless.
                // Recursive AliasAny results are not cloned: cloning
                // would break move semantics (`b := grow(a, 2)` must
                // move `a`). Their untaken fresh arguments may leak
                // — documented limit, see README.
                // Effective result type through arguments whose
                // proven type beats the frozen call type
                // (`first([e])` proves through `e`, SEC9-2).
                // Audit SA10-1: borrowed-result type proof comes
                // only from the HIR type, never from an argument
                // (unrelated-argument proof cloned a non-pointer).
                // AliasParams proof is sound: the result type
                // unifies the aliased parameters, and disagreeing
                // concrete arguments prove nothing.
                let eff_ty = {
                    let mut found = ty.clone();
                    if let RetProv::AliasParams(idxs) = &summary.ret {
                        let mut proof: Option<IrType> = None;
                        let mut disagrees = false;
                        for i in idxs {
                            if let Some(arg) = args.get(*i) {
                                let arg_ty = self.effective_ty(arg, state);
                                if concrete_array(&arg_ty) {
                                    match &proof {
                                        None => proof = Some(arg_ty),
                                        Some(prev) if *prev != arg_ty => disagrees = true,
                                        _ => {}
                                    }
                                }
                            }
                        }
                        if !disagrees {
                            if let Some(proof) = proof {
                                found = proof;
                            }
                        }
                    }
                    found
                };
                let multi_alias = matches!(&summary.ret, RetProv::AliasParams(idxs) if idxs.len() >= 2);
                // Audit SEC9-3: BorrowedResultArg is a stored
                // position too (`first(first(push(...)))` was
                // silent and dangling).
                let clone_result = concrete_array(&eff_ty)
                    && ((matches!(summary.ret, RetProv::Borrowed | RetProv::FreshBorrowed)
                        && matches!(
                            pos,
                            Pos::Owning
                                | Pos::ReturnedArg
                                | Pos::ReturnedBorrowed
                                | Pos::BorrowedResultArg
                                | Pos::ForArray
                        ))
                        || multi_alias);
                let mut rewritten_args = Vec::new();
                let mut arg_provs = Vec::new();
                for (i, arg) in args.iter().enumerate() {
                    let usage = summary.usage.get(i).copied().unwrap_or(Usage::Borrow);
                    let arg_pos = match usage {
                        Usage::Consumed | Usage::ConsumedOrReturned => Pos::Owning,
                        // Cloning the result: arguments borrow, so
                        // fresh arguments are owned temporaries
                        // freed after the clone is made.
                        _ if clone_result => Pos::Borrowing,
                        // Result may borrow from inside the argument
                        // (`first([[7]])`): a fresh argument must
                        // not be freed as a temporary under the
                        // stored result (audit SEC6-4). Leak the
                        // container consciously instead.
                        Usage::Borrow
                            if pos != Pos::Borrowing
                                && matches!(summary.ret, RetProv::Borrowed | RetProv::FreshBorrowed | RetProv::AliasAny) =>
                        {
                            Pos::BorrowedResultArg
                        }
                        Usage::Borrow => Pos::Borrowing,
                        // May come back as the result: only a stored
                        // result needs ReturnedArg protection. A
                        // borrowed result dies with the statement,
                        // so the argument is a plain borrow (and a
                        // fresh literal argument is freed as a
                        // temporary, outer block only).
                        Usage::Returned => {
                            if matches!(pos, Pos::Borrowing | Pos::BorrowingBranch) {
                                Pos::ReturnedBorrowed
                            } else {
                                Pos::ReturnedArg
                            }
                        }
                    };
                    let (mut arg, mut prov) =
                        self.expr(arg, arg_pos, state, &format!("function '{}'", name));
                    // Audit SEC9-2/SA9-2: a consumed argument is a
                    // boundary. A risky argument (temp-borrowed or
                    // ambiguous-local) clones here when proven —
                    // the call result's type may not prove it
                    // later (`wrap(e)`, `wrap(b)`) — or declared-
                    // leaks honoured when unproven. Borrowing
                    // positions die with the statement; no gate.
                    if arg_pos == Pos::Owning
                        && matches!(
                            pos,
                            Pos::Owning
                                | Pos::ReturnedArg
                                | Pos::BorrowedResultArg
                                | Pos::ForArray
                        )
                    {
                        let risks = self.containment_risks(&arg, &prov, state);
                        if !risks.is_empty() {
                            let eff_ty = self.effective_ty(&arg, state);
                            if concrete_array(&eff_ty) {
                                self.boundary_clone(&arg);
                                set_ty(&mut arg, eff_ty);
                                arg = if matches!(arg, HirExpr::ArrayLit { .. } | HirExpr::Push { .. }) {
                                    clone_free_expr(arg)
                                } else {
                                    clone_expr(arg)
                                };
                                prov = Prov::Fresh;
                            } else {
                                // A consumed argument stored outside
                                // the result escapes to an unknown
                                // owner: borrowed-from parameters
                                // are consumed too (SEC10-2).
                                let escape_unknown = summary.ret == RetProv::NonArray;
                                self.honour_declared_leak(&risks, state, escape_unknown);
                                arg = strip_owned_temps(arg);
                                prov = Prov::Borrowed(risks);
                            }
                        }
                    }
                    if arg_pos == Pos::Owning {
                        self.consume_prov(&prov, state, &format!("function '{}'", name), None, true);
                    }
                    rewritten_args.push(arg);
                    arg_provs.push(prov);
                }
                // Provenance does not gate on the resolved type:
                // inside a polymorphic body the result type may
                // still be Unknown, but the aliasing is real. The
                // effects of consuming it gate on whether the
                // variables involved actually hold arrays.
                // Audit round 9: risk markers propagate through
                // the call. A fresh-summary result containing a
                // risky consumed argument is not proven fresh;
                // an alias/borrowed result carries the markers
                // of the arguments it may point into.
                let mut arg_risks: Vec<String> = Vec::new();
                for (arg, arg_prov) in rewritten_args.iter().zip(&arg_provs) {
                    merge_risks(&mut arg_risks, self.value_risks(arg, arg_prov, state, false));
                }
                let prov = {
                    let base_prov = match &summary.ret {
                        RetProv::NonArray => Prov::NonArray,
                        RetProv::Fresh => {
                            if arg_risks.is_empty() {
                                Prov::Fresh
                            } else {
                                Prov::Borrowed(arg_risks.clone())
                            }
                        }
                        RetProv::Borrowed => {
                            // The result may point into anything the
                            // arguments mention (`first([a, b])`
                            // aliases `a`): record every variable
                            // in the arguments as a source, so
                            // reassigning one leaks instead of
                            // freeing under the borrower.
                            let mut sources = Vec::new();
                            for arg in &rewritten_args {
                                collect_vars(arg, &mut sources);
                            }
                            merge_risks(&mut sources, arg_risks.clone());
                            if sources.is_empty() {
                                sources.push(FRESH_TEMP.to_string());
                            }
                            Prov::Borrowed(sources)
                        }
                        RetProv::FreshBorrowed => {
                            // Fresh outer, borrowed inner: markers
                            // name the borrowed-from arguments so
                            // the next boundary clones or declares.
                            let mut sources = arg_risks.clone();
                            let mut vars = Vec::new();
                            for arg in &rewritten_args {
                                collect_aliasing_vars(arg, &mut vars);
                            }
                            for var in vars {
                                merge_risks(
                                    &mut sources,
                                    vec![format!("{BORROW_PREFIX}{var}")],
                                );
                            }
                            if sources.is_empty() {
                                sources.push(FRESH_TEMP.to_string());
                            }
                            Prov::Borrowed(sources)
                        }
                        RetProv::AliasParams(idxs) => {
                            // Seed with the join identity: if every
                            // aliased argument is a number, the
                            // result is a number, not a fresh array
                            // to free.
                            let mut prov = Prov::NonArray;
                            for i in idxs {
                                if let Some(arg_prov) = arg_provs.get(*i) {
                                    // A direct variable read becomes an
                                    // alias: the slot is nulled after
                                    // the statement if consumed, not
                                    // before the call.
                                    let mapped = match arg_prov {
                                        Prov::Var(v) => Prov::AliasVars(vec![v.clone()]),
                                        other => other.clone(),
                                    };
                                    prov = join_prov(prov, mapped);
                                }
                            }
                            prov
                        }
                        RetProv::AliasAny => {
                            // Seed with the join identity, not
                            // Borrowed: a fresh argument's ownership
                            // must survive (`c := grow([5], 0)` owns
                            // the array; audit M3). An argument that
                            // is a variable still joins to AliasVars
                            // and moves when consumed.
                            let mut prov = Prov::NonArray;
                            for arg_prov in &arg_provs {
                                let mapped = match arg_prov {
                                    Prov::Var(v) => Prov::AliasVars(vec![v.clone()]),
                                    other => other.clone(),
                                };
                                prov = join_prov(prov, mapped);
                            }
                            if prov == Prov::NonArray && matches!(ty, IrType::Array(_)) {
                                // No argument to alias, but the
                                // result is an array: it is fresh
                                // (or borrowed from nowhere the
                                // caller can name — owning it is
                                // the only non-leaking choice, and
                                // no live variable aliases it).
                                Prov::Fresh
                            } else {
                                prov
                            }
                        }
                    };
                    // Audit SEC10-2: a recursive (AliasAny) result
                    // may be an element of a fresh argument
                    // container (`rfirst([[x]], 2)`): claiming
                    // Fresh laundered the contained borrowed
                    // element and the caller temporary died.
                    // Widen to Borrowed with borrow markers for
                    // variables contained in fresh/borrowed
                    // arguments. A plain variable argument keeps
                    // AliasVars move semantics (`grow(m, 0)`).
                    let base_prov = if summary.ret == RetProv::AliasAny
                        && matches!(base_prov, Prov::Fresh | Prov::AliasVars(_))
                    {
                        let mut markers: Vec<String> = Vec::new();
                        for (arg, arg_prov) in rewritten_args.iter().zip(&arg_provs) {
                            if matches!(arg_prov, Prov::Fresh | Prov::Borrowed(_)) {
                                let mut vars = Vec::new();
                                collect_contained_vars(arg, &self.summaries, &mut vars);
                                for var in vars {
                                    merge_risks(
                                        &mut markers,
                                        vec![format!("{BORROW_PREFIX}{var}")],
                                    );
                                }
                            }
                        }
                        if markers.is_empty() {
                            base_prov
                        } else {
                            let mut sources = match base_prov {
                                Prov::AliasVars(vars) => vars,
                                _ => Vec::new(),
                            };
                            merge_risks(&mut sources, markers);
                            merge_risks(&mut sources, arg_risks.clone());
                            Prov::Borrowed(sources)
                        }
                    } else {
                        base_prov
                    };
                    // Alias results carrying risk markers widen
                    // to Borrowed: the marker must reach the next
                    // boundary (audit SA9-2 `id(b)` in a container).
                    if !arg_risks.is_empty() {
                        match base_prov {
                            Prov::Borrowed(mut sources) => {
                                merge_risks(&mut sources, arg_risks.clone());
                                Prov::Borrowed(sources)
                            }
                            Prov::AliasVars(vars) => {
                                let mut sources = vars;
                                merge_risks(&mut sources, arg_risks.clone());
                                Prov::Borrowed(sources)
                            }
                            Prov::Fresh => Prov::Borrowed(arg_risks.clone()),
                            other => other,
                        }
                    } else {
                        base_prov
                    }
                };
                let call = HirExpr::Call {
                    name: name.clone(),
                    args: rewritten_args,
                    ty: eff_ty.clone(),
                    line: *line,
                    column: *column,
                };
                if clone_result {
                    // Audit SEC9-5: every aliasing-changing clone
                    // is announced, not only multi-alias. Pure
                    // temporaries mention no variable and stay
                    // silent inside boundary_clone.
                    let saved = self.span;
                    self.span = (*line, *column);
                    self.boundary_clone(&call);
                    self.span = saved;
                    if summary.ret == RetProv::FreshBorrowed {
                        (clone_free_expr(call), Prov::Fresh)
                    } else {
                        (clone_expr(call), Prov::Fresh)
                    }
                } else {
                    // Unproven type where a clone would have run:
                    // the container/untaken argument leaks. Declare
                    // it at the call span; the leak is real because
                    // BorrowedResultArg/ReturnedArg arguments are
                    // not owned temporaries (SA8-2/SEC8-2).
                    let would_clone = (matches!(summary.ret, RetProv::Borrowed | RetProv::FreshBorrowed)
                        && matches!(
                            pos,
                            Pos::Owning
                                | Pos::ReturnedArg
                                | Pos::ReturnedBorrowed
                                | Pos::BorrowedResultArg
                                | Pos::ForArray
                        ))
                        || multi_alias;
                    let temp_arg = arg_provs.iter().any(|p| {
                        *p == Prov::Fresh
                            || matches!(p, Prov::Borrowed(ss) if ss.iter().any(|x| is_risk(x)))
                    }) || !arg_risks.is_empty();
                    if would_clone && temp_arg && matches!(eff_ty, IrType::Array(_)) {
                        // Audit SEC9-1: declaring must honour —
                        // strip the argument temporaries' frees.
                        // They were analysed in BorrowedResultArg/
                        // ReturnedArg, but nested positions still
                        // created OwnedTemps that freed under the
                        // result.
                        let saved = self.span;
                        self.span = (*line, *column);
                        self.declared_leak_temp();
                        self.span = saved;
                        (strip_owned_temps(call), prov)
                    } else {
                        (call, prov)
                    }
                }
            }
            HirExpr::ArrayLit { elems, ty } => {
                // Elements are consumed only when the literal is:
                // `len([a, b])` merely looks, so `a` and `b` are
                // borrowed, not moved (audit M2). A stored literal
                // (`c := [a, b]`) still moves its elements, and a
                // borrowed result escaping through a call records
                // the element variables as borrower sources.
                let elem_pos = match pos {
                    Pos::Borrowing | Pos::ForArray => Pos::Borrowing,
                    // Audit SA8-3: elements of a literal in a
                    // borrowing branch borrow too — moving them
                    // falsely rejected valid programs.
                    Pos::BorrowingBranch => Pos::BorrowingBranch,
                    // Elements borrow, fresh elements are not
                    // temporaries: the result may point at them.
                    Pos::ReturnedBorrowed | Pos::BorrowedResultArg => Pos::ReturnedBorrowed,
                    _ => Pos::Owning,
                };
                let mut rewritten = Vec::new();
                let mut risks: Vec<String> = Vec::new();
                for elem in elems {
                    let (elem, prov) = self.expr(elem, elem_pos, state, "an array element");
                    if elem_pos == Pos::Owning {
                        // Audit round 9: a container containing a
                        // risky element is not proven fresh; the
                        // marker propagates to the next boundary
                        // (`[e]`, `[b]`, `[id(x)]`, `[[[x]][0]]`).
                        merge_risks(&mut risks, self.containment_risks(&elem, &prov, state));
                        self.consume_prov(&prov, state, "an array element", None, true);
                    }
                    rewritten.push(elem);
                }
                (
                    HirExpr::ArrayLit {
                        elems: rewritten,
                        ty: ty.clone(),
                    },
                    if risks.is_empty() {
                        Prov::Fresh
                    } else {
                        Prov::Borrowed(risks)
                    },
                )
            }
            HirExpr::Index { array, index, ty } => {
                // Element of a fresh temporary stored by the caller
                // (`row := [[1], [2]][0]`): clone the element when
                // its type is proven, so the holder owns a copy and
                // the container temp can die (audit SEC6-4/5/1).
                // Unproven type: leak the container instead of
                // freeing it under the element.
                // Audit SEC9-1/3: BorrowedResultArg and
                // ReturnedBorrowed are stored positions too — the
                // element escapes through the enclosing call.
                let stored = matches!(
                    pos,
                    Pos::Owning
                        | Pos::ReturnedArg
                        | Pos::ReturnedBorrowed
                        | Pos::BorrowedResultArg
                );
                let base_pos = if stored && !concrete_array(ty) {
                    Pos::ReturnedArg
                } else if pos == Pos::BorrowingBranch {
                    Pos::BorrowingBranch
                } else {
                    Pos::Borrowing
                };
                let (array, base_prov) = self.expr(array, base_pos, state, target);
                let (index, _) = self.expr(index, Pos::Borrowing, state, target);
                let base_risks = self.value_risks(&array, &base_prov, state, false);
                let index_expr = HirExpr::Index {
                    array: Box::new(array),
                    index: Box::new(index),
                    ty: ty.clone(),
                };
                let base_is_temp = base_prov == Prov::Fresh
                    || matches!(&base_prov, Prov::Borrowed(ss) if ss.iter().any(|s| is_risk(s)))
                    || !base_risks.is_empty();
                let eff_ty = self.effective_ty(&index_expr, state);
                if stored && base_is_temp && concrete_array(&eff_ty) {
                    // Deep clone (codegen): a shallow copy at depth
                    // >= 3 still points into freed temporaries
                    // (audit SEC7-3/SA7-2). Announced when it
                    // changes aliasing (SEC9-5 `[m[0]][0]`).
                    self.boundary_clone(&index_expr);
                    // Audit SEC9-4: an index chain over an
                    // ownerless intermediate (call/clone result)
                    // frees every level block after cloning;
                    // a literal base's levels are owned
                    // temporaries and die on schedule.
                    fn chain(expr: HirExpr) -> Option<HirExpr> {
                        match expr {
                            HirExpr::Index { array, index, ty } => {
                                let mut indices = Vec::new();
                                let mut base = *array;
                                indices.push(*index);
                                loop {
                                    match base {
                                        HirExpr::Index { array, index, .. } => {
                                            indices.push(*index);
                                            base = *array;
                                        }
                                        // Only an OwnedTemp-wrapped
                                        // intermediate is ownerless:
                                        // unwrapping it transfers its
                                        // free to the chain. A bare
                                        // call result is a borrowed
                                        // element owned by its
                                        // temporaries — plain clone.
                                        HirExpr::OwnedTemp(inner)
                                            if {
                                                // The chain frees every
                                                // level: only safe when
                                                // no level borrows a
                                                // variable's block
                                                // (`wrap(m[0])[0]`).
                                                let mut vars = Vec::new();
                                                collect_vars_uncloned(&inner, &mut vars);
                                                vars.is_empty()
                                            } && matches!(
                                                *inner,
                                                HirExpr::Call { .. }
                                                    | HirExpr::Clone(_)
                                                    | HirExpr::CloneFree(_)
                                                    | HirExpr::CloneChain { .. }
                                            ) =>
                                        {
                                            indices.reverse();
                                            return Some(HirExpr::CloneChain {
                                                base: inner,
                                                indices,
                                                ty,
                                            });
                                        }
                                        _ => return None,
                                    }
                                }
                            }
                            _ => None,
                        }
                    }
                    let mut index_expr = index_expr;
                    set_ty(&mut index_expr, eff_ty);
                    match chain(index_expr.clone()) {
                        Some(chain_expr) => (chain_expr, Prov::Fresh),
                        None => (clone_expr(index_expr), Prov::Fresh),
                    }
                } else {
                    if stored && base_is_temp && matches!(eff_ty, IrType::Array(_)) {
                        // Unproven element type escaping through a
                        // temporary: declared leak, honoured by
                        // stripping the base temporaries' frees
                        // and suppressing risky local drops.
                        self.declared_leak_temp();
                        self.suppress_risk_drops(&base_risks, state);
                    }
                    // An element is borrowed from its array, whatever
                    // the element type resolved to. Sources are
                    // never empty: a fresh container marks the
                    // element as borrowed from the temporary.
                    let mut sources = match &base_prov {
                        Prov::Var(v) => vec![v.clone()],
                        Prov::Borrowed(ss) => ss.clone(),
                        Prov::AliasVars(vs) => vs.clone(),
                        _ => Vec::new(),
                    };
                    merge_risks(&mut sources, base_risks);
                    if sources.is_empty() {
                        sources.push(FRESH_TEMP.to_string());
                        if let HirExpr::Index { array, .. } = &index_expr {
                            collect_vars(array, &mut sources);
                        }
                    }
                    let index_expr = if stored && base_is_temp {
                        strip_owned_temps(index_expr)
                    } else {
                        index_expr
                    };
                    (index_expr, Prov::Borrowed(sources))
                }
            }
            HirExpr::Len { value, is_string } => {
                let value_pos = if pos == Pos::BorrowingBranch {
                    Pos::BorrowingBranch
                } else {
                    Pos::Borrowing
                };
                let (value, _) = self.expr(value, value_pos, state, target);
                (
                    HirExpr::Len {
                        value: Box::new(value),
                        is_string: *is_string,
                    },
                    Prov::NonArray,
                )
            }
            HirExpr::Push { array, value, ty } => {
                // The array is borrowed (the copy is fresh, so the
                // original keeps its owner); the appended value is
                // consumed into the copy.
                let array_pos = if pos == Pos::BorrowingBranch {
                    Pos::BorrowingBranch
                } else {
                    Pos::Borrowing
                };
                let (array, array_prov) = self.expr(array, array_pos, state, target);
                // Audit SEC10-3: a push result that is only
                // borrowed dies with the statement, so its value
                // borrows too — a fresh value is an owned
                // temporary freed with it, not a nested leak
                // (`len(push(wrap(e), [1]))`), and a variable
                // value is not moved.
                let value_pos = if matches!(pos, Pos::Borrowing | Pos::ReturnedBorrowed) {
                    Pos::Borrowing
                } else {
                    Pos::Owning
                };
                let (value, value_prov) = self.expr(value, value_pos, state, target);
                // Audit SEC9-4: a flat push (`push([1], 2)`)
                // contains no pointers into the base, so cloning
                // it only leaked the source block. Clone only
                // when elements may be arrays.
                let flat = matches!(ty, IrType::Array(elem)
                    if !matches!(&**elem, IrType::Array(_) | IrType::Unknown));
                let mut risks = self.value_risks(&array, &array_prov, state, false);
                if !flat {
                    // Audit SEC10-1: the shallow copy contains the
                    // base's elements. A borrowed/parameter base
                    // mints borrow markers so the result cannot
                    // escape as Fresh while the caller's temporary
                    // dies (`push(a, [9])` returned). A local owned
                    // base is safe: its drop frees only the outer
                    // block, elements leak alive (documented).
                    match &array_prov {
                        Prov::Borrowed(sources) => {
                            for source in sources {
                                if !is_risk(source) {
                                    merge_risks(
                                        &mut risks,
                                        vec![format!("{BORROW_PREFIX}{source}")],
                                    );
                                }
                            }
                        }
                        Prov::AliasVars(vars) => {
                            for var in vars {
                                if self.params.contains(var) {
                                    merge_risks(
                                        &mut risks,
                                        vec![format!("{BORROW_PREFIX}{var}")],
                                    );
                                } else if !moved_in(&array, var) {
                                    merge_risks(&mut risks, vec![risk_marker(var)]);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                merge_risks(&mut risks, self.containment_risks(&value, &value_prov, state));
                if value_pos == Pos::Owning {
                    self.consume_prov(&value_prov, state, target, None, true);
                }
                let push = HirExpr::Push {
                    array: Box::new(array),
                    value: Box::new(value),
                    ty: ty.clone(),
                };
                // Stored push over a fresh/borrowed base or with a
                // borrowed value: the shallow copy points into
                // blocks that may die at statement end; deep clone
                // instead (SEC7-3/SEC10-1 family).
                let temp_involved = array_prov == Prov::Fresh || !risks.is_empty();
                // Audit SA8-1/SEC9-1: every stored position gets
                // the same gate, including BorrowedResultArg
                // (`first(push([[x]], [x]))`) and
                // ReturnedBorrowed.
                let stored = matches!(
                    pos,
                    Pos::Owning
                        | Pos::ReturnedArg
                        | Pos::ReturnedBorrowed
                        | Pos::BorrowedResultArg
                        | Pos::ForArray
                );
                if stored && temp_involved && !flat {
                    let eff_ty = self.effective_ty(&push, state);
                    if concrete_array(&eff_ty) {
                        self.boundary_clone(&push);
                        let mut push = push;
                        set_ty(&mut push, eff_ty);
                        (clone_free_expr(push), Prov::Fresh)
                    } else {
                        // Unproven type: cannot clone, so the
                        // temporaries leak — declared and honoured
                        // by stripping their frees and suppressing
                        // risky local drops (SA8-2/SA9-3). The
                        // marker propagates: the result is not
                        // proven fresh.
                        self.honour_declared_leak(&risks, state, false);
                        merge_risks(&mut risks, vec![FRESH_TEMP.to_string()]);
                        (strip_owned_temps(push), Prov::Borrowed(risks))
                    }
                } else if risks.is_empty() {
                    (push, Prov::Fresh)
                } else {
                    (push, Prov::Borrowed(risks))
                }
            }
            HirExpr::OwnedTemp(_) | HirExpr::Clone(_) | HirExpr::CloneFree(_) | HirExpr::CloneChain { .. } => {
                unreachable!("OwnedTemp/Clone are inserted by this pass, never present in its input")
            }
        };
        // A fresh array in a borrowing position is an owned
        // temporary: nobody else will free it, so lowering frees it
        // at the end of the enclosing statement.
        // Audit SEC10-3: an ownerless fresh outer block whose
        // provenance is Borrowed only because it contains a
        // borrowed element (`len(wrap(b))`, `len(push([], b))`,
        // `print([wrap(e)])`) is the same temporary — freeing
        // the outer block after the statement cannot dangle the
        // inner element, whose owner outlives the statement.
        // AliasAny/Borrowed call results are not ownerless:
        // they may BE the borrowed element (SA10-2).
        fn ownerless_outer(expr: &HirExpr, summaries: &HashMap<String, Summary>) -> bool {
            match expr {
                HirExpr::ArrayLit { .. }
                | HirExpr::Push { .. }
                | HirExpr::Clone(_)
                | HirExpr::CloneFree(_)
                | HirExpr::CloneChain { .. } => true,
                HirExpr::Call { name, .. } => summaries
                    .get(name)
                    .map(|summary| matches!(summary.ret, RetProv::Fresh | RetProv::FreshBorrowed))
                    .unwrap_or(false),
                HirExpr::If { then_expr, else_expr, .. } => {
                    ownerless_outer(then_expr, summaries)
                        && ownerless_outer(else_expr, summaries)
                }
                HirExpr::OwnedTemp(inner) => ownerless_outer(inner, summaries),
                _ => false,
            }
        }
        if (matches!(pos, Pos::Borrowing | Pos::ForArray) && prov == Prov::Fresh)
            || (matches!(pos, Pos::Borrowing | Pos::ReturnedBorrowed | Pos::ForArray)
                && matches!(prov, Prov::Borrowed(_))
                && ownerless_outer(&rewritten, &self.summaries))
        {
            (HirExpr::OwnedTemp(Box::new(rewritten)), prov)
        } else {
            (rewritten, prov)
        }
    }

    /// Ownership a variable gets from storing a value of this
    /// provenance, plus its borrower sources and exact parameter
    /// aliases. Provenance touching a parameter is borrowed, never
    /// owned: the caller may have passed an element it still owns
    /// (audit SEC6-2). Fresh is claimed only when proven.
    fn stored_state(&self, prov: &Prov, state: &State) -> (Own, Vec<String>, Vec<String>, Vec<String>) {
        let mut exact: Vec<String> = Vec::new();
        let push_exact = |exact: &mut Vec<String>, name: &str| {
            if self.params.iter().any(|p| p == name) && !exact.iter().any(|e| e == name) {
                exact.push(name.to_string());
            }
        };
        // Risk markers contained in the stored value (round 9).
        let mut risks = prov_risks(prov);
        match prov {
            Prov::Borrowed(sources) => (Own::Borrowed, sources.clone(), exact, risks),
            Prov::Var(name) => {
                if let Some(v) = state.get(name) {
                    for e in &v.exact_alias_of {
                        push_exact(&mut exact, e);
                    }
                    merge_risks(&mut risks, v.risky_from.clone());
                }
                push_exact(&mut exact, name);
                if exact.is_empty() {
                    (Own::Owned, Vec::new(), exact, risks)
                } else {
                    (Own::Borrowed, exact.clone(), exact, risks)
                }
            }
            Prov::AliasVars(vars) => {
                for name in vars {
                    if let Some(v) = state.get(name) {
                        for e in &v.exact_alias_of {
                            push_exact(&mut exact, e);
                        }
                    }
                    push_exact(&mut exact, name);
                }
                for name in vars {
                    if let Some(v) = state.get(name) {
                        merge_risks(&mut risks, v.risky_from.clone());
                    }
                }
                if exact.is_empty() {
                    (Own::Owned, Vec::new(), exact, risks)
                } else if vars.iter().all(|name| {
                    // Every path is an exact parameter alias.
                    self.params.iter().any(|p| p == name)
                        || state
                            .get(name)
                            .map(|v| {
                                !v.exact_alias_of.is_empty()
                                    && v.own == Own::Borrowed
                                    && v.borrowed_from
                                        .iter()
                                        .all(|src| v.exact_alias_of.contains(src))
                            })
                            .unwrap_or(false)
                }) {
                    (Own::Borrowed, exact.clone(), exact, risks)
                } else {
                    // Audit SEC8-1a: the alias set mixes a parameter
                    // path with a local path (`b := if c { a } else
                    // { x }; return b`). Recording only the exact
                    // parameter erased the local path and leaked it
                    // silently. Widen: ambiguous, no exact proof,
                    // every source named.
                    let mut sources = vars.clone();
                    for name in vars {
                        if let Some(v) = state.get(name) {
                            for src in &v.borrowed_from {
                                if !sources.contains(src) {
                                    sources.push(src.clone());
                                }
                            }
                        }
                        // The local path is a risk marker: escaping
                        // through any boundary clones or declared-
                        // leaks instead of dangling (SA9-2).
                        if !self.params.contains(name) {
                            merge_risks(&mut risks, vec![risk_marker(name)]);
                        }
                    }
                    merge_risks(&mut sources, risks.clone());
                    (Own::Ambiguous, sources, Vec::new(), risks)
                }
            }
            _ => (Own::Owned, Vec::new(), exact, risks),
        }
    }


    /// Audit SEC8-1a: storing an ambiguous alias (parameter on
    /// one path, local on another) must not null the local's
    /// slot — the local still owns its array until the boundary
    /// clone/drop at return, and nulling it leaked it per call.
    fn restore_ambiguous_locals(&mut self, prov: &Prov, own: Own, state: &mut State) {
        if own != Own::Ambiguous {
            return;
        }
        if let Prov::AliasVars(vars) = prov {
            for name in vars {
                if !self.params.contains(name) {
                    self.pending_nulls.retain(|n| n.name() != name);
                    if let Some(v) = state.get_mut(name) {
                        if v.own == Own::Owned {
                            v.moved = MoveState::Live;
                            v.moved_to = None;
                        }
                    }
                }
            }
        }
    }

    /// Ownership boundary (store/return/index-assign): a value
    /// whose provenance is not proven owned-fresh on all paths
    /// (risk marker from a temp borrow, an ambiguous local, or
    /// an untransferred local alias) gets a deep clone when its
    /// type is proven — by the value, its elements, or the
    /// target — and a declared, honoured leak when it is not
    /// (audit round 9: no shape exceptions).
    fn clone_at_boundary(
        &mut self,
        value: HirExpr,
        prov: Prov,
        state: &mut State,
        target_ty: Option<IrType>,
        containment: bool,
        escape_unknown: bool,
    ) -> (HirExpr, Prov) {
        // Audit SEC8-2: a NonArray result cannot leak an array
        // container; never declare a leak for it.
        if prov == Prov::NonArray {
            return (value, prov);
        }
        let risks = if containment {
            self.containment_risks(&value, &prov, state)
        } else {
            self.value_risks(&value, &prov, state, false)
        };
        if risks.is_empty() {
            return (value, prov);
        }
        let ty = match target_ty {
            Some(target) if concrete_array(&target) => target,
            _ => self.effective_ty(&value, state),
        };
        if !matches!(ty, IrType::Array(_) | IrType::Unknown) {
            return (value, prov);
        }
        if let HirExpr::Var { name, .. } = &value {
            if state.get(name).map(|st| st.leak_declared).unwrap_or(false) {
                // Already declared and honoured where the value
                // was stored; do not repeat it (SA9-7).
                return (strip_owned_temps(value), prov);
            }
        }
        if concrete_array(&ty) {
            self.boundary_clone(&value);
            let mut value = value;
            set_ty(&mut value, ty);
            // Free the source outer block only when it is
            // ownerless fresh: a container/push result, or a
            // Fresh-summary call result (`wrap(e)`). An
            // AliasAny/Borrowed call result may BE a borrowed
            // element — freeing it after cloning segfaulted
            // (audit SA10-2); all-risk provenance cannot tell
            // the two apart, the summary can.
            let ownerless = matches!(value, HirExpr::ArrayLit { .. } | HirExpr::Push { .. })
                || match &value {
                    HirExpr::Call { name, .. } => self
                        .summaries
                        .get(name)
                        .map(|summary| matches!(summary.ret, RetProv::Fresh | RetProv::FreshBorrowed))
                        .unwrap_or(false),
                    _ => false,
                };
            if ownerless {
                (clone_free_expr(value), Prov::Fresh)
            } else {
                (clone_expr(value), Prov::Fresh)
            }
        } else {
            // Unproven type: declare the leak and honour it —
            // strip temporaries' frees, suppress risky local
            // drops, strip the enclosing for container's free.
            self.honour_declared_leak(&risks, state, escape_unknown);
            if let HirExpr::Var { name, .. } = &value {
                let name = name.clone();
                if let Some(st) = state.get_mut(&name) {
                    st.leak_declared = true;
                }
            }
            (strip_owned_temps(value), prov)
        }
    }

    /// Return boundary (SA7-4/SA7-5, round 9): a container or
    /// mixed param/local value mentioning a live owned local
    /// would either free the local under the returned alias or
    /// leak it silently. Deep clone when proven; declared-leak
    /// honoured by suppressing the local's drop when not
    /// (SA9-3). Direct `return x` / `return id(x)` transfer.
    fn clone_return(
        &mut self,
        value: HirExpr,
        prov: Prov,
        state: &mut State,
    ) -> (HirExpr, Prov) {
        let (value, prov) = self.clone_at_boundary(value, prov, state, None, false, false);
        if matches!(value, HirExpr::Clone(_) | HirExpr::CloneFree(_) | HirExpr::CloneChain { .. }) {
            return (value, prov);
        }
        if let HirExpr::Var { name, .. } = &value {
            // Audit SEC8-1a: returning an ambiguous variable
            // deep-clones at the boundary. The local drops
            // normally, the caller owns the copy.
            let ambiguous_var = state
                .get(name)
                .map(|st| st.is_array && st.own == Own::Ambiguous)
                .unwrap_or(false);
            if ambiguous_var {
                let eff_ty = self.effective_ty(&value, state);
                if concrete_array(&eff_ty) {
                    self.boundary_clone(&value);
                    let mut value = value.clone();
                    set_ty(&mut value, eff_ty);
                    return (clone_expr(value), Prov::Fresh);
                }
                let risks = state
                    .get(name)
                    .map(|st| st.risky_from.clone())
                    .unwrap_or_default();
                self.declared_leak();
                self.suppress_risk_drops(&risks, state);
                return (value, prov);
            }
            return (value, prov);
        }
        let mut vars = Vec::new();
        collect_vars(&value, &mut vars);
        let mentions_local = vars.iter().any(|v| {
            !self.params.contains(v)
                && state
                    .get(v)
                    .map(|st| st.is_array && st.own == Own::Owned)
                    .unwrap_or(false)
        });
        // A local moved directly into the container (`return [x]`)
        // transferred cleanly; a local reached through a call
        // (`return [id(x)]`) did not — its slot is nulled only
        // after the return, and the drop frees it under the alias.
        fn vars_in_calls(expr: &HirExpr, out: &mut Vec<String>) {
            match expr {
                HirExpr::Call { args, .. } => {
                    for arg in args {
                        collect_vars(arg, out);
                    }
                }
                HirExpr::ArrayLit { elems, .. } => {
                    for e in elems {
                        vars_in_calls(e, out);
                    }
                }
                HirExpr::Push { array, value, .. } => {
                    vars_in_calls(array, out);
                    vars_in_calls(value, out);
                }
                HirExpr::If { then_expr, else_expr, .. } => {
                    vars_in_calls(then_expr, out);
                    vars_in_calls(else_expr, out);
                }
                HirExpr::Index { array, .. } => vars_in_calls(array, out),
                HirExpr::Clone(inner)
                | HirExpr::CloneFree(inner)
                | HirExpr::OwnedTemp(inner) => vars_in_calls(inner, out),
                HirExpr::CloneChain { base, .. } => vars_in_calls(base, out),
                _ => {}
            }
        }
        let mut call_vars = Vec::new();
        vars_in_calls(&value, &mut call_vars);
        let local_via_call = call_vars.iter().any(|v| {
            !self.params.contains(v)
                && state
                    .get(v)
                    .map(|st| st.is_array && st.own == Own::Owned)
                    .unwrap_or(false)
        });
        let mentions_param = vars.iter().any(|v| self.params.contains(v));
        let needs_clone = (mentions_local && mentions_param)
            || (local_via_call && prov == Prov::Fresh);
        if !needs_clone {
            return (value, prov);
        }
        let eff_ty = self.effective_ty(&value, state);
        if concrete_array(&eff_ty) {
            self.boundary_clone(&value);
            let mut value = value;
            set_ty(&mut value, eff_ty);
            if matches!(value, HirExpr::ArrayLit { .. } | HirExpr::Push { .. }) {
                (clone_free_expr(value), Prov::Fresh)
            } else {
                (clone_expr(value), Prov::Fresh)
            }
        } else {
            // Audit SA9-3: declaring must suppress the local
            // drops, not merely strip temporaries.
            self.declared_leak();
            let risks: Vec<String> = vars
                .iter()
                .filter(|v| !self.params.contains(v))
                .map(|v| risk_marker(v))
                .collect();
            self.suppress_risk_drops(&risks, state);
            (strip_owned_temps(value), prov)
        }
    }

    /// Does any live variable borrow from `name`? Then reassigning
    /// `name` must leak its old array: freeing it could dangle the
    /// borrower.
    fn has_borrower(state: &State, name: &str) -> bool {
    // Dead variables (init = false, e.g. a finished for-loop
    // variable) do not suppress drops (audit L-B).
        state
            .values()
            .any(|v| v.init && v.borrowed_from.iter().any(|s| s == name))
    }

    /// Analyse a statement list, threading the state through.
    fn stmts(&mut self, stmts: &[HirStmt], state: &mut State) -> Vec<HirStmt> {
        let mut out = Vec::new();
        for stmt in stmts {
            out.extend(self.stmt(stmt, state));
            // Unreachable after break/continue: do not analyse (it
            // could only produce false errors), do not emit.
            if matches!(stmt, HirStmt::Break | HirStmt::Continue | HirStmt::Return { .. }) {
                break;
            }
        }
        out
    }

    /// Analyse one statement. Returns the rewritten statement(s):
    /// usually one, plus any `MoveNull`s the statement's consumed
    /// call results require after it.
    fn stmt(&mut self, stmt: &HirStmt, state: &mut State) -> Vec<HirStmt> {
        let pending_before = self.pending_nulls.len();
        self.expr_leak_declared = false;
        self.moved_in_stmt.clear();
        let mut out = match stmt {
            HirStmt::Decl { name, value, mutable, line, column, .. } => {
                self.span = (*line, *column);
                if !self.decl_order.contains(name) {
                    self.decl_order.push(name.clone());
                }
                // A declaration inside a loop body re-executes: the
                // previous iteration's array must be dropped before
                // the new one is stored. The state at this point
                // (after the loop fixpoint) knows whether a previous
                // value may exist and be owned.
                let drop_old = state
                    .get(name)
                    .map(|v| v.is_array && v.own == Own::Owned)
                    .unwrap_or(false)
                    && !Self::has_borrower(state, name);
                let decisions_before = self.decisions.len();
                let (value, prov) = self.expr(value, Pos::Owning, state, &format!("'{}'", name));
                let (mut value, prov) = self.clone_at_boundary(value, prov, state, None, false, false);
                // Audit SA9-7: a declared leak inside the value
                // expression counts for this variable too.
                let leak_declared = self.decisions[decisions_before..]
                    .iter()
                    .any(|d| d.kind == "declared-leak");
                let (own, borrowed_from, exact_alias_of, risky_from) =
                    self.stored_state(&prov, state);
                // Audit SEC10-3: storing an exact/ambiguous alias
                // does not consume the parameter — escape sites
                // (containment, return) record usage when the
                // alias actually leaves. Marking it consumed here
                // leaked every caller temporary (`len(wrap(b))`).
                self.consume_prov(
                    &prov,
                    state,
                    &format!("'{}'", name),
                    Some(name),
                    own == Own::Owned,
                );
                // Self-redeclaration in a loop: a pending null for
                // this name would null the new value (audit SA-3).
                self.pending_nulls.retain(|n| n.name() != name);
                self.restore_ambiguous_locals(&prov, own, state);
                if own == Own::Ambiguous {
                    // The branch read's move flag would null the
                    // local's slot at runtime and leak it under
                    // the alias (audit SEC8-1a).
                    unmove(&mut value);
                }
                let eff_ty = self.effective_ty(&value, state);
                let stored_ty = if concrete_array(&eff_ty) {
                    eff_ty
                } else {
                    value.ty()
                };
                state.insert(
                    name.clone(),
                    VarState {
                        is_array: matches!(value.ty(), IrType::Array(_)) || prov != Prov::NonArray,
                        init: true,
                        moved: MoveState::Live,
                        own,
                        moved_to: None,
                        borrowed_from,
                        exact_alias_of,
                        exact_param: false,
                        ty: stored_ty,
                        leak_declared,
                        risky_from,
                    },
                );
                vec![HirStmt::Decl {
                    name: name.clone(),
                    value,
                    mutable: *mutable,
                    drop_old,
                    line: *line,
                    column: *column,
                }]
            }
            HirStmt::Assign { name, value, line, column, .. } => {
                self.span = (*line, *column);
                let decisions_before = self.decisions.len();
                let target_ty = state.get(name).map(|st| st.ty.clone());
                let (value, prov) = self.expr(value, Pos::Owning, state, &format!("'{}'", name));
                let (mut value, prov) =
                    self.clone_at_boundary(value, prov, state, target_ty, false, false);
                let leak_declared = self.decisions[decisions_before..]
                    .iter()
                    .any(|d| d.kind == "declared-leak");
                // `a = id(a)` is a no-op move: the array comes back
                // to the same owner. Anything wider is consumed
                // conservatively (and may leak, never double-free).
                let identity = matches!(&prov, Prov::AliasVars(vars) if vars.len() == 1 && vars[0] == *name);
                let (own, borrowed_from, exact_alias_of, risky_from) =
                    self.stored_state(&prov, state);
                if !identity {
                    self.consume_prov(
                        &prov,
                        state,
                        &format!("'{}'", name),
                        Some(name),
                        own == Own::Owned,
                    );
                }
                // The old array is dropped unless a borrower may
                // point into it. When the new value may BE the old
                // array (`a = pick(a)`), lowering drops conditionally
                // (free only if the pointer changed), so the fresh
                // branch no longer leaks (audit L1).
                // SA7-3 (latent, not fixed): drop_old suppression
                // does not cover container self-assignment
                // (`a = [id(a)]`-shaped, like `c[0] = c` below).
                // Safe today only because self-nesting does not
                // typecheck; if recursive types or `any` ever
                // land, this becomes live.
                let drop_old = state
                    .get(name)
                    .map(|v| v.is_array && v.own == Own::Owned)
                    .unwrap_or(false)
                    && !Self::has_borrower(state, name);
                // Audit SA-3: `row = push([], row)[0]` — consuming
                // the result must not null the slot just stored.
                self.pending_nulls.retain(|n| n.name() != name);
                self.restore_ambiguous_locals(&prov, own, state);
                if own == Own::Ambiguous {
                    unmove(&mut value);
                }
                // Keep the variable's proven type: the assigned
                // value's HIR type may freeze unproven (SA8-2).
                let eff_ty = self.effective_ty(&value, state);
                let stored_ty = match state.get(name) {
                    Some(old) if concrete_array(&old.ty) => old.ty.clone(),
                    _ if concrete_array(&eff_ty) => eff_ty,
                    _ => value.ty(),
                };
                state.insert(
                    name.clone(),
                    VarState {
                        is_array: matches!(value.ty(), IrType::Array(_)) || prov != Prov::NonArray,
                        init: true,
                        moved: MoveState::Live,
                        own,
                        moved_to: None,
                        borrowed_from,
                        exact_alias_of,
                        exact_param: false,
                        ty: stored_ty,
                        leak_declared,
                        risky_from,
                    },
                );
                vec![HirStmt::Assign {
                    name: name.clone(),
                    value,
                    drop_old,
                    line: *line,
                    column: *column,
                }]
            }
            HirStmt::IndexAssign {
                name,
                index,
                value,
                line,
                column,
            } => {
                self.span = (*line, *column);
                self.check_usable(name, *line, *column, state);
                let (index, _) = self.expr(index, Pos::Borrowing, state, target_unused());
                let (value, prov) = self.expr(
                    value,
                    Pos::Owning,
                    state,
                    &format!("an element of '{}'", name),
                );
                let target_ty = match state.get(name).map(|st| &st.ty) {
                    Some(IrType::Array(elem)) => Some((**elem).clone()),
                    _ => None,
                };
                // Audit SEC10-1/2: index-assign contains the
                // value in the target. Containing a borrowed
                // element clones or declared-leaks; into a
                // borrowed/parameter container it escapes to an
                // unknown owner, so borrowed-from parameters are
                // consumed when the leak is declared.
                let escape_unknown = state
                    .get(name)
                    .map(|st| st.own != Own::Owned)
                    .unwrap_or(false);
                let (mut value, prov) =
                    self.clone_at_boundary(value, prov, state, target_ty, true, escape_unknown);
                // Risks that survive the boundary (declared leak,
                // uncloned borrowed element) now live inside the
                // target: escaping the target later must clone or
                // declared-leak again, never launder to Fresh.
                if prov != Prov::Fresh && prov != Prov::NonArray {
                    let risks = self.containment_risks(&value, &prov, state);
                    if !risks.is_empty() {
                        if let Some(st) = state.get_mut(name) {
                            merge_risks(&mut st.risky_from, risks);
                        }
                    }
                }
                // Audit SA9-2: index-assign of an ambiguous value
                // restores/unmoves like Decl/Assign — the local
                // must drop normally under the boundary clone.
                let (own, _, _, _) = self.stored_state(&prov, state);
                self.restore_ambiguous_locals(&prov, own, state);
                if own == Own::Ambiguous {
                    unmove(&mut value);
                }
                // SA7-3 (latent, not fixed): drop_old suppression
                // does not cover container self-assignment
                // (`c[0] = c`-shaped). Safe today only because
                // self-nesting does not typecheck; if recursive
                // types or `any` ever land, this becomes live.
                self.consume_prov(&prov, state, &format!("an element of '{}'", name), None, true);
                vec![HirStmt::IndexAssign {
                    name: name.clone(),
                    index,
                    value,
                    line: *line,
                    column: *column,
                }]
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let (cond, _) = self.expr(cond, Pos::Borrowing, state, target_unused());
                // Moves the condition consumed take effect before
                // either branch runs.
                let cond_nulls: Vec<HirStmt> = self
                    .pending_nulls
                    .drain(pending_before..)
                    .map(|pending| pending.stmt())
                    .collect();
                let mut then_state = state.clone();
                let mut then_out = cond_nulls.clone();
                then_out.extend(self.stmts(then_body, &mut then_state));
                let mut else_state = state.clone();
                let mut else_out = cond_nulls;
                else_out.extend(self.stmts(else_body, &mut else_state));
                *state = join_state(&then_state, &else_state);
                vec![HirStmt::If {
                    cond,
                    then_body: then_out,
                    else_body: else_out,
                }]
            }
            HirStmt::While { cond, body } => {
                // Fixpoint: the state at the loop head is the join
                // of entering and coming around again. Warm-up
                // iterations do not collect diagnostics; the final
                // pass, with the widest state, does — and produces
                // the rewritten loop.
                let collect = self.collect;
                let mut head = state.clone();
                let (cond_out, body_out, after, cond_null_names) = loop {
                    self.collect = false;
                    let mut cond_state = head.clone();
                    let (_, _) =
                        self.expr(cond, Pos::Borrowing, &mut cond_state, target_unused());
                    let cond_nulls: Vec<HirStmt> = self
                        .pending_nulls
                        .drain(pending_before..)
                        .map(|pending| pending.stmt())
                        .collect();
                    let mut body_state = cond_state.clone();
                    let mut body_out = cond_nulls.clone();
                    self.break_states.push(Vec::new());
                    self.continue_states.push(Vec::new());
                    body_out.extend(self.stmts(body, &mut body_state));
                    let _breaks = self.break_states.pop().unwrap_or_default();
                    let continues = self.continue_states.pop().unwrap_or_default();
                    let mut joined = join_state(&head, &body_state);
                    for cs in &continues {
                        joined = join_state(&joined, cs);
                    }
                    if joined == head {
                        // Stable: one final pass that collects
                        // diagnostics and keeps its rewriting.
                        self.collect = collect;
                        let mut cond_state = head.clone();
                        let (cond, _) =
                            self.expr(cond, Pos::Borrowing, &mut cond_state, target_unused());
                        let cond_null_names: Vec<PendingNull> =
                            self.pending_nulls.drain(pending_before..).collect();
                        let cond_nulls: Vec<HirStmt> = cond_null_names
                            .iter()
                            .map(|pending| pending.stmt())
                            .collect();
                        let mut body_state = cond_state.clone();
                        let mut body_out = cond_nulls;
                        self.break_states.push(Vec::new());
                        self.continue_states.push(Vec::new());
                        body_out.extend(self.stmts(body, &mut body_state));
                        let breaks = self.break_states.pop().unwrap_or_default();
                        let _continues = self.continue_states.pop().unwrap_or_default();
                        let mut after = cond_state;
                        for bs in &breaks {
                            after = join_state(&after, bs);
                        }
                        break (cond, body_out, after, cond_null_names);
                    }
                    head = joined;
                };
                self.collect = collect;
                *state = after;
                // The condition's moves also take effect on the
                // exit path, where the body never runs again.
                let mut out = vec![HirStmt::While {
                    cond: cond_out,
                    body: body_out,
                }];
                out.extend(
                    cond_null_names
                        .into_iter()
                        .map(|pending| pending.stmt()),
                );
                out
            }
            HirStmt::For { var, array, elem_ty, body, line, column } => {
                self.span = (*line, *column);
                // Like `while`, with the loop variable bound to a
                // borrowed element each iteration.
                let (array_out, array_prov) =
                    self.expr(array, Pos::ForArray, state, target_unused());
                // Audit SA8-2: elements of a fresh container with
                // unproven element type cannot be cloned at a
                // store-out boundary, so the container must leak
                // — declared, and honoured by stripping the
                // temporary's free. Freeing it after the loop
                // dangled the stored element despite the decision.
                let array_out = if (array_prov == Prov::Fresh
                    || matches!(&array_prov, Prov::Borrowed(ss) if ss.iter().any(|x| x == FRESH_TEMP)))
                    && matches!(elem_ty, IrType::Array(_))
                    && !concrete_array(elem_ty)
                {
                    self.declared_leak();
                    strip_owned_temps(array_out)
                } else {
                    array_out
                };
                let mut sources = match &array_prov {
                    Prov::Borrowed(sources) => sources.clone(),
                    Prov::Var(name) => vec![name.clone()],
                    Prov::AliasVars(names) => names.clone(),
                    _ => Vec::new(),
                };
                // Risk markers in the container reach the element
                // (audit SEC9-3: for over a borrowed result).
                merge_risks(
                    &mut sources,
                    self.value_risks(&array_out, &array_prov, state, false),
                );
                if sources.is_empty() {
                    // Element of a fresh temporary container
                    // (audit SEC6-5): borrowed from the temp.
                    sources.push(FRESH_TEMP.to_string());
                    collect_vars(&array_out, &mut sources);
                }
                let is_array = matches!(elem_ty, crate::types::IrType::Array(_));
                let collect = self.collect;
                self.for_temp_leak.push(false);
                let mut head = state.clone();
                let (body_out, after) = loop {
                    self.collect = false;
                    let mut body_state = head.clone();
                    body_state.insert(
                        var.clone(),
                        VarState {
                            is_array,
                            init: true,
                            moved: MoveState::Live,
                            own: Own::Borrowed,
                            moved_to: None,
                            borrowed_from: sources.clone(),
                            exact_alias_of: Vec::new(),
                            exact_param: false,
                            ty: elem_ty.clone(),
                            leak_declared: false,
                            risky_from: sources.iter().filter(|s| is_risk(s)).cloned().collect(),
                        },
                    );
                    self.break_states.push(Vec::new());
                    self.continue_states.push(Vec::new());
                    let _ = self.stmts(body, &mut body_state);
                    let _breaks = self.break_states.pop().unwrap_or_default();
                    let continues = self.continue_states.pop().unwrap_or_default();
                    let mut joined = join_state(&head, &body_state);
                    for cs in &continues {
                        joined = join_state(&joined, cs);
                    }
                    if joined == head {
                        self.collect = collect;
                        if let Some(flag) = self.for_temp_leak.last_mut() {
                            *flag = false;
                        }
                        let mut body_state = head.clone();
                        body_state.insert(
                            var.clone(),
                            VarState {
                                is_array,
                                init: true,
                                moved: MoveState::Live,
                                own: Own::Borrowed,
                                moved_to: None,
                                borrowed_from: sources.clone(),
                                exact_alias_of: Vec::new(),
                                exact_param: false,
                                ty: elem_ty.clone(),
                                leak_declared: false,
                                risky_from: sources.iter().filter(|s| is_risk(s)).cloned().collect(),
                            },
                        );
                        self.break_states.push(Vec::new());
                        self.continue_states.push(Vec::new());
                        let body_out = self.stmts(body, &mut body_state);
                        let breaks = self.break_states.pop().unwrap_or_default();
                        let _continues = self.continue_states.pop().unwrap_or_default();
                        let mut after = head.clone();
                        for bs in &breaks {
                            after = join_state(&after, bs);
                        }
                        break (body_out, after);
                    }
                    head = joined;
                };
                self.collect = collect;
                *state = after;
                // Audit SEC9-2/3: a temp-risk leak declared in
                // the body honours by stripping this container's
                // temporary free, decided after the body ran.
                let strip_container = self.for_temp_leak.pop().unwrap_or(false);
                let array_out = if strip_container {
                    strip_owned_temps(array_out)
                } else {
                    array_out
                };
                vec![HirStmt::For {
                    var: var.clone(),
                    array: array_out,
                    elem_ty: elem_ty.clone(),
                    body: body_out,
                    line: *line,
                    column: *column,
                }]
            }
            HirStmt::Break => {
                if let Some(top) = self.break_states.last_mut() {
                    top.push(state.clone());
                }
                vec![HirStmt::Break]
            }
            HirStmt::Continue => {
                if let Some(top) = self.continue_states.last_mut() {
                    top.push(state.clone());
                }
                vec![HirStmt::Continue]
            }
            HirStmt::Return { value, line, column, .. } => {
                self.span = (*line, *column);
                let (value, prov) = self.expr(value, Pos::Owning, state, "the caller");
                let (value, prov) = self.clone_return(value, prov, state);
                // Audit SA-6: returning a parameter is Returned
                // usage, same as the `=>` form — not Consumed.
                // Only locals are consumed by the return.
                let local_prov = match &prov {
                    Prov::Var(name) if self.params.contains(name) => Prov::NonArray,
                    Prov::AliasVars(vars) => Prov::AliasVars(
                        vars.iter()
                            .filter(|v| !self.params.contains(v))
                            .cloned()
                            .collect(),
                    ),
                    other => other.clone(),
                };
                self.consume_prov(&local_prov, state, "the caller", None, true);
                self.return_provs.push(prov.clone());
                // Owned locals drop at the return, AFTER the value
                // is evaluated and stored (lowering): each drop is
                // conditional on the slot not being the returned
                // pointer, so `return id(x)` transfers ownership
                // (SEC-5-1) while the untaken branch of
                // `return if c { x } else { y }` is still freed
                // (audit SA-4: exactly one owner per path).
                let drops: Vec<String> = self
                    .decl_order
                    .iter()
                    .rev()
                    .filter(|name| {
                        state
                            .get(*name)
                            .map(|v| v.is_array && v.own == Own::Owned)
                            .unwrap_or(false)
                    })
                    .cloned()
                    .collect();
                vec![HirStmt::Return { value, drops, line: *line, column: *column }]
            }
            HirStmt::Print { value } => {
                let (value, _) = self.expr(value, Pos::Borrowing, state, target_unused());
                vec![HirStmt::Print { value }]
            }
            HirStmt::Drop { .. } | HirStmt::MoveNull { .. } | HirStmt::MoveNullIf { .. } => {
                unreachable!("Drop/MoveNull are inserted by this pass, never present in its input")
            }
        };
        // Null the slots of variables a consumed call result
        // aliased — except variables moved inside this statement:
        // the move nulls conditionally, and an unconditional
        // null leaks the untaken path (audit SA9-4).
        let moved = self.moved_in_stmt.clone();
        let nulls: Vec<HirStmt> = self
            .pending_nulls
            .drain(pending_before..)
            .filter(|pending| !moved.iter().any(|m| m == pending.name()))
            .map(|pending| pending.stmt())
            .collect();
        out.extend(nulls);
        out
    }

    /// Analyse one `=>` function body under the current summaries,
    /// returning the rewritten body and the summary it implies.
    fn function_body(&mut self, func: &HirFunction) -> (HirBody, Summary) {
        self.expr_leak_declared = false;
        self.moved_in_stmt.clear();
        self.params = func.params.clone();
        let mut state = State::new();
        for param in &func.params {
            state.insert(
                param.clone(),
                VarState {
                    is_array: true,
                    init: true,
                    moved: MoveState::Live,
                    own: Own::Borrowed,
                    moved_to: None,
                    borrowed_from: Vec::new(),
                    exact_alias_of: Vec::new(),
                    exact_param: true,
                    ty: IrType::Unknown,
                    leak_declared: false,
                    risky_from: Vec::new(),
                },
            );
        }
        self.usage = Some(HashMap::new());
        self.decl_order.clear();
        let (rewritten, prov) = match &func.body {
            HirBody::Expr(body) => {
                if let Some(span) = expr_span(body) {
                    self.span = span;
                }
                let (rewritten, prov) = self.expr(body, Pos::Owning, &mut state, "the caller");
                let (rewritten, prov) = self.clone_return(rewritten, prov, &mut state);
                (HirBody::Expr(rewritten), prov)
            }
            HirBody::Block(stmts) => {
                self.return_provs.clear();
                let body = self.stmts(stmts, &mut state);
                let prov = self
                    .return_provs
                    .drain(..)
                    .fold(Prov::NonArray, join_prov);
                (HirBody::Block(body), prov)
            }
        };
        let usage_map = self.usage.take().unwrap_or_default();
        self.pending_nulls.clear();
        // Audit M-A/SEC-5-1: returning an owned local transfers
        // ownership to the caller (Fresh), it does not leak as
        // Borrowed. Borrowed-from-parameter aliases that parameter.
        let ret = match &prov {
            Prov::NonArray => RetProv::NonArray,
            Prov::Fresh => RetProv::Fresh,
            // Fresh outer only when a containment (borrow:)
            // marker proves it: a temp-borrowed element alone
            // (`push([], a)[0]` returned) is Borrowed, and
            // freeing it as ownerless dangled the owner.
            Prov::Borrowed(sources)
                if sources.iter().all(|s| is_risk(s))
                    && sources.iter().any(|s| s.starts_with(BORROW_PREFIX)) =>
            {
                RetProv::FreshBorrowed
            }
            Prov::Borrowed(_) => RetProv::Borrowed,
            Prov::Var(name) => match func.params.iter().position(|p| p == name) {
                Some(i) => RetProv::AliasParams(vec![i]),
                None => RetProv::Fresh,
            },
            Prov::AliasVars(vars) => {
                // Audit SEC6-2: Fresh only when proven on every
                // path with no parameter contact. Any parameter in
                // the alias set makes the result alias that
                // parameter; locals in the set leak or transfer
                // through the caller's alias handling, never UAF.
                let idxs: Vec<usize> = vars
                    .iter()
                    .filter_map(|v| func.params.iter().position(|p| p == v))
                    .collect();
                if idxs.is_empty() {
                    RetProv::Fresh
                } else {
                    RetProv::AliasParams(idxs)
                }
            }
        };
        let mut usage: Vec<Usage> = func
            .params
            .iter()
            .map(|p| usage_map.get(p).copied().unwrap_or(Usage::Borrow))
            .collect();
        if let RetProv::AliasParams(idxs) = &ret {
            for i in idxs {
                usage[*i] = join_usage(usage[*i], Usage::Returned);
            }
        }
        (rewritten, Summary { usage, ret })
    }
}

/// The `target` argument only feeds error messages; borrowing
/// positions never move anything, so they pass this.
fn target_unused() -> &'static str {
    "another variable"
}

fn collect_calls_stmts(stmts: &[HirStmt], out: &mut Vec<String>) {
    for stmt in stmts {
        match stmt {
            HirStmt::Decl { value, .. }
            | HirStmt::Assign { value, .. }
            | HirStmt::Print { value }
            | HirStmt::Return { value, .. } => collect_calls(value, out),
            HirStmt::IndexAssign { index, value, .. } => {
                collect_calls(index, out);
                collect_calls(value, out);
            }
            HirStmt::If { cond, then_body, else_body } => {
                collect_calls(cond, out);
                collect_calls_stmts(then_body, out);
                collect_calls_stmts(else_body, out);
            }
            HirStmt::While { cond, body } => {
                collect_calls(cond, out);
                collect_calls_stmts(body, out);
            }
            HirStmt::For { array, body, .. } => {
                collect_calls(array, out);
                collect_calls_stmts(body, out);
            }
            HirStmt::Break | HirStmt::Continue | HirStmt::Drop { .. } | HirStmt::MoveNull { .. } | HirStmt::MoveNullIf { .. } => {}
        }
    }
}

/// Collect the names a HIR expression calls (for the call graph).
fn collect_calls(expr: &HirExpr, out: &mut Vec<String>) {
    match expr {
        HirExpr::Call { name, args, .. } => {
            out.push(name.clone());
            for arg in args {
                collect_calls(arg, out);
            }
        }
        HirExpr::Neg(inner) | HirExpr::OwnedTemp(inner) | HirExpr::Clone(inner) | HirExpr::CloneFree(inner) => collect_calls(inner, out),
        HirExpr::Bin { left, right, .. } => {
            collect_calls(left, out);
            collect_calls(right, out);
        }
        HirExpr::If {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            collect_calls(cond, out);
            collect_calls(then_expr, out);
            collect_calls(else_expr, out);
        }
        HirExpr::ArrayLit { elems, .. } => {
            for elem in elems {
                collect_calls(elem, out);
            }
        }
        HirExpr::Index { array, index, .. } => {
            collect_calls(array, out);
            collect_calls(index, out);
        }
        HirExpr::Len { value, .. } => collect_calls(value, out),
        HirExpr::Push { array, value, .. } => {
            collect_calls(array, out);
            collect_calls(value, out);
        }
        HirExpr::CloneChain { base, indices, .. } => {
            collect_calls(base, out);
            for index in indices {
                collect_calls(index, out);
            }
        }
        _ => {}
    }
}

/// Run ownership/drop analysis over a typechecked module. On success
/// returns the rewritten module (drops and moves explicit); on
/// failure, the diagnostics (use-after-move and friends).
pub fn analyze(
    file: &str,
    module: HirModule,
    mode: Mode,
    policy: Policy,
) -> Result<(HirModule, Vec<Decision>), Vec<Diagnostic>> {
    let names: Vec<String> = module
        .functions
        .iter()
        .filter(|f| f.name != "main")
        .map(|f| f.name.clone())
        .collect();
    let mut edges: HashMap<String, Vec<String>> = HashMap::new();
    for func in &module.functions {
        if func.name == "main" {
            continue;
        }
        let mut calls = Vec::new();
        match &func.body {
            HirBody::Expr(body) => collect_calls(body, &mut calls),
            HirBody::Block(stmts) => collect_calls_stmts(stmts, &mut calls),
        }
        calls.retain(|c| names.contains(c));
        edges.insert(func.name.clone(), calls);
    }
    let groups = callee_first_groups(&names, &edges);

    // Initial summaries: parameters borrowed; results fresh, except
    // in recursive groups, where the result is conservatively
    // assumed to alias a parameter (widening can never narrow it
    // back, which is exactly the sound direction).
    let mut summaries: HashMap<String, Summary> = HashMap::new();
    for group in &groups {
        let recursive = group.len() > 1
            || edges
                .get(&group[0])
                .map(|calls| calls.contains(&group[0]))
                .unwrap_or(false);
        for name in group {
            let func = module
                .functions
                .iter()
                .find(|f| &f.name == name)
                .expect("group names come from the module");
            summaries.insert(
                name.clone(),
                Summary {
                    usage: vec![Usage::Borrow; func.params.len()],
                    ret: if recursive {
                        RetProv::AliasAny
                    } else {
                        RetProv::NonArray
                    },
                },
            );
        }
    }

    let mut analyzer = Analyzer {
        file,
        summaries,
        diags: Vec::new(),
        collect: false,
        pending_nulls: Vec::new(),
        usage: None,
        decl_order: Vec::new(),
        mode,
        policy,
        decisions: Vec::new(),
        break_states: Vec::new(),
        continue_states: Vec::new(),
        return_provs: Vec::new(),
        params: Vec::new(),
        span: (1, 1),
        expr_leak_declared: false,
        for_temp_leak: Vec::new(),
        moved_in_stmt: Vec::new(),
    };

    // Widen summaries group by group, callees first. Updating a
    // summary mid-iteration only ever widens what peers imply, so
    // the fixpoint is the same either way.
    for group in &groups {
        loop {
            let mut changed = false;
            for name in group {
                let func = module
                    .functions
                    .iter()
                    .find(|f| &f.name == name)
                    .expect("group names come from the module");
                let (_, implied) = analyzer.function_body(func);
                let current = analyzer
                    .summaries
                    .get_mut(name)
                    .expect("summary exists");
                let widened = Summary {
                    usage: current
                        .usage
                        .iter()
                        .zip(&implied.usage)
                        .map(|(a, b)| join_usage(*a, *b))
                        .collect(),
                    ret: join_ret(current.ret.clone(), implied.ret),
                };
                if widened != *current {
                    *current = widened;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    // Final pass: rewrite every function with stable summaries,
    // collecting diagnostics; then analyse `main` and append its
    // drops.
    analyzer.collect = true;
    let mut functions = Vec::new();
    for func in &module.functions {
        if func.name == "main" {
            analyzer.params = Vec::new();
            let HirBody::Block(stmts) = &func.body else {
                unreachable!("main has a block body")
            };
            let mut state = State::new();
            let mut body = analyzer.stmts(stmts, &mut state);
            // Drop owned arrays in reverse declaration order. The
            // slot is NULL if the array was moved away, so the drop
            // is safe on every path; borrowed and ambiguous arrays
            // are not dropped (see module docs).
            for name in analyzer.decl_order.iter().rev() {
                if let Some(v) = state.get(name) {
                    if v.is_array && v.own == Own::Owned {
                        body.push(HirStmt::Drop { name: name.clone() });
                    }
                }
            }
            functions.push(HirFunction {
                name: func.name.clone(),
                params: func.params.clone(),
                body: HirBody::Block(body),
            });
        } else {
            let (body, _) = analyzer.function_body(func);
            functions.push(HirFunction {
                name: func.name.clone(),
                params: func.params.clone(),
                body,
            });
        }
    }

    if analyzer.diags.is_empty() {
        // Audit SEC8-2: one decision per site/kind — boundaries
        // on the same value must not report duplicates.
        let mut decisions: Vec<Decision> = Vec::new();
        for decision in analyzer.decisions {
            if !decisions.iter().any(|d: &Decision| {
                d.kind == decision.kind
                    && d.line == decision.line
                    && d.column == decision.column
                    && d.chosen == decision.chosen
                    && d.source == decision.source
            }) {
                decisions.push(decision);
            }
        }
        Ok((HirModule { functions }, decisions))
    } else {
        Err(analyzer.diags)
    }
}
