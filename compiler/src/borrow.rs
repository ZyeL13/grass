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
//! Invariants (audit rounds 7-8): (1) a join never narrows — a
//! fact proven on one path only (exact parameter alias, ownership)
//! is widened at the merge, never unioned into a proof; (2) a fresh
//! temporary is never freed while a holder lives — the holder gets
//! a deep clone, or the leak is declared as a decision; (3) an
//! intentional leak is an announced leak (decision + README) and
//! is honoured: declaring it suppresses the temporary's free, it
//! does not merely label it (audit SA8-2); (4) a deep clone at an
//! ownership boundary that changes observable aliasing is
//! announced as a `boundary-clone` decision (audit SA8-4).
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
        | HirExpr::Clone(inner) => unmove(inner),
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
        | HirExpr::Clone(inner) => expr_span(inner),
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
        (AliasParams(mut xs), AliasParams(ys)) => {
            for y in ys {
                if !xs.contains(&y) {
                    xs.push(y);
                }
            }
            AliasParams(xs)
        }
        (Borrowed, AliasParams(_)) | (AliasParams(_), Borrowed) => AliasAny,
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
        HirExpr::Neg(inner) | HirExpr::Len { value: inner, .. } | HirExpr::OwnedTemp(inner) | HirExpr::Clone(inner) => {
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
        HirExpr::Int(_) | HirExpr::Str(_) | HirExpr::Bool(_) => {}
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
    pending_nulls: Vec<String>,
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
    /// stripping the temporary's free (audit SA8-2).
    fn declared_leak(&mut self) {
        self.decision("declared-leak", "leak");
    }

    /// A boundary deep clone that changes observable aliasing:
    /// announced, never silent (audit SA8-4). Clones of pure
    /// temporaries mention no variable and stay silent — nobody
    /// could observe the difference.
    fn boundary_clone(&mut self, value: &HirExpr) {
        let mut vars = Vec::new();
        collect_vars(value, &mut vars);
        if !vars.is_empty() {
            self.decision("boundary-clone", "clone");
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
    fn consume_prov(&mut self, prov: &Prov, state: &mut State, target: &str) {
        match prov {
            Prov::Var(name) => {
                if let Some(usage) = &mut self.usage {
                    let entry = usage.entry(name.clone()).or_insert(Usage::Borrow);
                    *entry = join_usage(*entry, Usage::Consumed);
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
                    if let Some(usage) = &mut self.usage {
                        let entry = usage.entry(name.clone()).or_insert(Usage::Borrow);
                        *entry = join_usage(*entry, Usage::Consumed);
                    }
                    if !self.pending_nulls.contains(name) {
                        self.pending_nulls.push(name.clone());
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
                let branch_pos = if pos == Pos::Borrowing {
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
                    Pos::Owning | Pos::ReturnedArg => {
                        (borrowed_branch && owned_branch)
                            || (fresh_branch && alias_branch)
                    }
                    Pos::Borrowing | Pos::BorrowingBranch => {
                        fresh_branch && (borrowed_branch || owned_branch)
                            && !(then_prov == Prov::Fresh && else_prov == Prov::Fresh)
                    }
                    _ => false,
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
                let multi_alias = matches!(&summary.ret, RetProv::AliasParams(idxs) if idxs.len() >= 2);
                let clone_result = concrete_array(ty)
                    && ((matches!(summary.ret, RetProv::Borrowed)
                        && matches!(
                            pos,
                            Pos::Owning | Pos::ReturnedArg | Pos::ReturnedBorrowed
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
                                && matches!(summary.ret, RetProv::Borrowed | RetProv::AliasAny) =>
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
                    let (arg, prov) =
                        self.expr(arg, arg_pos, state, &format!("function '{}'", name));
                    if arg_pos == Pos::Owning {
                        self.consume_prov(&prov, state, &format!("function '{}'", name));
                    }
                    rewritten_args.push(arg);
                    arg_provs.push(prov);
                }
                // Provenance does not gate on the resolved type:
                // inside a polymorphic body the result type may
                // still be Unknown, but the aliasing is real. The
                // effects of consuming it gate on whether the
                // variables involved actually hold arrays.
                let prov = {
                    match &summary.ret {
                        RetProv::NonArray => Prov::NonArray,
                        RetProv::Fresh => Prov::Fresh,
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
                    }
                };
                let call = HirExpr::Call {
                    name: name.clone(),
                    args: rewritten_args,
                    ty: ty.clone(),
                    line: *line,
                    column: *column,
                };
                if clone_result {
                    // Multi-alias clone changes observable aliasing
                    // when arguments mention variables (SA8-4).
                    if multi_alias {
                        let saved = self.span;
                        self.span = (*line, *column);
                        self.boundary_clone(&call);
                        self.span = saved;
                    }
                    (clone_expr(call), Prov::Fresh)
                } else {
                    // Unproven type where a clone would have run:
                    // the container/untaken argument leaks. Declare
                    // it at the call span; the leak is real because
                    // BorrowedResultArg/ReturnedArg arguments are
                    // not owned temporaries (SA8-2/SEC8-2).
                    let would_clone = (matches!(summary.ret, RetProv::Borrowed)
                        && matches!(
                            pos,
                            Pos::Owning | Pos::ReturnedArg | Pos::ReturnedBorrowed
                        ))
                        || multi_alias;
                    let temp_arg = arg_provs.iter().any(|p| {
                        *p == Prov::Fresh
                            || matches!(p, Prov::Borrowed(ss) if ss.iter().any(|x| x == FRESH_TEMP))
                    });
                    if would_clone && temp_arg && matches!(ty, IrType::Array(_)) {
                        let saved = self.span;
                        self.span = (*line, *column);
                        self.declared_leak();
                        self.span = saved;
                    }
                    (call, prov)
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
                    Pos::Borrowing => Pos::Borrowing,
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
                for elem in elems {
                    let (elem, prov) = self.expr(elem, elem_pos, state, "an array element");
                    if elem_pos == Pos::Owning {
                        self.consume_prov(&prov, state, "an array element");
                    }
                    rewritten.push(elem);
                }
                (
                    HirExpr::ArrayLit {
                        elems: rewritten,
                        ty: ty.clone(),
                    },
                    Prov::Fresh,
                )
            }
            HirExpr::Index { array, index, ty } => {
                // Element of a fresh temporary stored by the caller
                // (`row := [[1], [2]][0]`): clone the element when
                // its type is proven, so the holder owns a copy and
                // the container temp can die (audit SEC6-4/5/1).
                // Unproven type: leak the container instead of
                // freeing it under the element.
                let stored = matches!(pos, Pos::Owning | Pos::ReturnedArg);
                let base_pos = if stored && !concrete_array(ty) {
                    Pos::ReturnedArg
                } else if pos == Pos::BorrowingBranch {
                    Pos::BorrowingBranch
                } else {
                    Pos::Borrowing
                };
                let (array, base_prov) = self.expr(array, base_pos, state, target);
                let (index, _) = self.expr(index, Pos::Borrowing, state, target);
                let index_expr = HirExpr::Index {
                    array: Box::new(array),
                    index: Box::new(index),
                    ty: ty.clone(),
                };
                let base_is_temp = base_prov == Prov::Fresh
                    || matches!(&base_prov, Prov::Borrowed(ss) if ss.iter().any(|s| s == FRESH_TEMP));
                if stored && base_is_temp && concrete_array(ty) {
                    // Deep clone (codegen): a shallow copy at depth
                    // >= 3 still points into freed temporaries
                    // (audit SEC7-3/SA7-2).
                    (clone_expr(index_expr), Prov::Fresh)
                } else {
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
                    if sources.is_empty() {
                        sources.push(FRESH_TEMP.to_string());
                        if let HirExpr::Index { array, .. } = &index_expr {
                            collect_vars(array, &mut sources);
                        }
                    }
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
                let (value, value_prov) = self.expr(value, Pos::Owning, state, target);
                self.consume_prov(&value_prov, state, target);
                let push = HirExpr::Push {
                    array: Box::new(array),
                    value: Box::new(value),
                    ty: ty.clone(),
                };
                // Stored push over a fresh/borrowed-temp base: the
                // shallow copy points into temporaries that die at
                // statement end; deep clone instead (SEC7-3 family).
                let temp_involved = array_prov == Prov::Fresh
                    || matches!(&array_prov, Prov::Borrowed(ss) if ss.iter().any(|s| s == FRESH_TEMP))
                    || matches!(&value_prov, Prov::Borrowed(ss) if ss.iter().any(|s| s == FRESH_TEMP));
                // Audit SA8-1: index got the Owning|ReturnedArg
                // widening, push did not — `id(push([[1]], [2]))`
                // dangled. Same stored positions, same clone.
                if matches!(pos, Pos::Owning | Pos::ReturnedArg) && temp_involved {
                    if concrete_array(ty) {
                        self.boundary_clone(&push);
                        (clone_expr(push), Prov::Fresh)
                    } else {
                        // Unproven type: cannot clone, so the
                        // temporaries leak — declared and honoured
                        // by stripping their frees (SA8-2).
                        self.declared_leak();
                        (strip_owned_temps(push), Prov::Fresh)
                    }
                } else {
                    (push, Prov::Fresh)
                }
            }
            HirExpr::OwnedTemp(_) | HirExpr::Clone(_) => {
                unreachable!("OwnedTemp/Clone are inserted by this pass, never present in its input")
            }
        };
        // A fresh array in a borrowing position is an owned
        // temporary: nobody else will free it, so lowering frees it
        // at the end of the enclosing statement.
        if pos == Pos::Borrowing && prov == Prov::Fresh {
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
    fn stored_state(&self, prov: &Prov, state: &State) -> (Own, Vec<String>, Vec<String>) {
        let mut exact: Vec<String> = Vec::new();
        let push_exact = |exact: &mut Vec<String>, name: &str| {
            if self.params.iter().any(|p| p == name) && !exact.iter().any(|e| e == name) {
                exact.push(name.to_string());
            }
        };
        match prov {
            Prov::Borrowed(sources) => (Own::Borrowed, sources.clone(), exact),
            Prov::Var(name) => {
                if let Some(v) = state.get(name) {
                    for e in &v.exact_alias_of {
                        push_exact(&mut exact, e);
                    }
                }
                push_exact(&mut exact, name);
                if exact.is_empty() {
                    (Own::Owned, Vec::new(), exact)
                } else {
                    (Own::Borrowed, exact.clone(), exact)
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
                if exact.is_empty() {
                    (Own::Owned, Vec::new(), exact)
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
                    (Own::Borrowed, exact.clone(), exact)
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
                    }
                    (Own::Ambiguous, sources, Vec::new())
                }
            }
            _ => (Own::Owned, Vec::new(), exact),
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
                    self.pending_nulls.retain(|n| n != name);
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

    /// Ownership boundary (store/return): a value borrowed from a
    /// fresh temporary, or mentioning a variable that is, gets a
    /// deep clone when its type is proven — the holder owns the
    /// copy and temporaries die on schedule. Unproven type: the
    /// leak is declared as a decision, never silent (SEC7-4).
    fn clone_at_boundary(
        &mut self,
        value: HirExpr,
        prov: Prov,
        state: &State,
    ) -> (HirExpr, Prov) {
        // Effective type: a variable's proven type beats the
        // frozen HIR type of the read (audit SA8-2).
        let ty = match &value {
            HirExpr::Var { name, .. } => match state.get(name) {
                Some(st) if concrete_array(&st.ty) => st.ty.clone(),
                _ => value.ty(),
            },
            _ => value.ty(),
        };
        // Audit SEC8-2: a NonArray result cannot leak an array
        // container; never declare a leak for it (false positive
        // on `for x in [[7]] { s = s + x[0] }`).
        if prov == Prov::NonArray || !matches!(ty, IrType::Array(_) | IrType::Unknown) {
            return (value, prov);
        }
        let mut vars = Vec::new();
        collect_vars(&value, &mut vars);
        let mentions_temp_borrower = vars.iter().any(|v| {
            state
                .get(v)
                .map(|st| st.borrowed_from.iter().any(|s| s == FRESH_TEMP))
                .unwrap_or(false)
        });
        let borrowed_temp = matches!(&prov, Prov::Borrowed(ss) if ss.iter().any(|s| s == FRESH_TEMP));
        if !borrowed_temp && !mentions_temp_borrower {
            return (value, prov);
        }
        if let HirExpr::Var { name, .. } = &value {
            if state.get(name).map(|st| st.leak_declared).unwrap_or(false) {
                return (strip_owned_temps(value), prov);
            }
        }
        if concrete_array(&ty) && (prov != Prov::Fresh || mentions_temp_borrower) {
            self.boundary_clone(&value);
            // Codegen deep-clones by the value's type; a variable
            // read must carry its proven type, not the frozen
            // unproven HIR type (audit SA8-2).
            let mut value = value;
            if let HirExpr::Var { ty: var_ty, .. } = &mut value {
                *var_ty = ty.clone();
            }
            return (clone_expr(value), Prov::Fresh);
        }
        // Unproven type: declare the leak and honour it — strip
        // the temporaries' frees so the container actually leaks
        // instead of dangling the holder (audit SA8-2).
        self.declared_leak();
        (strip_owned_temps(value), prov)
    }


    /// Return boundary (SA7-4/SA7-5): a container or mixed
    /// param/local value that mentions a live owned local would
    /// either free the local under the returned alias or leak it
    /// silently. Deep clone the returned value when proven; the
    /// local drops normally and the caller owns the copy. Direct
    /// `return x` / `return id(x)` transfer without a copy.
    fn clone_return(
        &mut self,
        value: HirExpr,
        prov: Prov,
        state: &State,
    ) -> (HirExpr, Prov) {
        let (value, prov) = self.clone_at_boundary(value, prov, state);
        if matches!(value, HirExpr::Clone(_)) {
            return (value, prov);
        }
        if let HirExpr::Var { name, .. } = &value {
            // Audit SEC8-1a: returning an ambiguous variable
            // (parameter on one path, local on another, via a
            // second local) deep-clones at the boundary, like the
            // direct mixed return. The local drops normally, the
            // caller owns the copy, nothing leaks silently.
            let ambiguous_var = state
                .get(name)
                .map(|st| st.is_array && st.own == Own::Ambiguous)
                .unwrap_or(false);
            if ambiguous_var {
                let proven = concrete_array(&value.ty())
                    || state
                        .get(name)
                        .map(|st| concrete_array(&st.ty))
                        .unwrap_or(false);
                if proven {
                    self.boundary_clone(&value);
                    let proven_ty = state
                        .get(name)
                        .filter(|st| concrete_array(&st.ty))
                        .map(|st| st.ty.clone());
                    let mut value = value.clone();
                    if let (HirExpr::Var { ty: var_ty, .. }, Some(proven_ty)) =
                        (&mut value, proven_ty)
                    {
                        *var_ty = proven_ty;
                    }
                    return (clone_expr(value), Prov::Fresh);
                }
                self.declared_leak();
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
                HirExpr::Clone(inner) | HirExpr::OwnedTemp(inner) => vars_in_calls(inner, out),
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
        if concrete_array(&value.ty()) {
            self.boundary_clone(&value);
            (clone_expr(value), Prov::Fresh)
        } else {
            self.declared_leak();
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
                let (value, prov) = self.expr(value, Pos::Owning, state, &format!("'{}'", name));
                let decisions_before = self.decisions.len();
                let (mut value, prov) = self.clone_at_boundary(value, prov, state);
                let leak_declared = self.decisions[decisions_before..]
                    .iter()
                    .any(|d| d.kind == "declared-leak");
                self.consume_prov(&prov, state, &format!("'{}'", name));
                // Self-redeclaration in a loop: a pending null for
                // this name would null the new value (audit SA-3).
                self.pending_nulls.retain(|n| n != name);
                let (own, borrowed_from, exact_alias_of) = self.stored_state(&prov, state);
                self.restore_ambiguous_locals(&prov, own, state);
                if own == Own::Ambiguous {
                    // The branch read's move flag would null the
                    // local's slot at runtime and leak it under
                    // the alias (audit SEC8-1a).
                    unmove(&mut value);
                }
                let stored_ty = value.ty();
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
                let (value, prov) = self.expr(value, Pos::Owning, state, &format!("'{}'", name));
                let decisions_before = self.decisions.len();
                let (mut value, prov) = self.clone_at_boundary(value, prov, state);
                let leak_declared = self.decisions[decisions_before..]
                    .iter()
                    .any(|d| d.kind == "declared-leak");
                // `a = id(a)` is a no-op move: the array comes back
                // to the same owner. Anything wider is consumed
                // conservatively (and may leak, never double-free).
                let identity = matches!(&prov, Prov::AliasVars(vars) if vars.len() == 1 && vars[0] == *name);
                if !identity {
                    self.consume_prov(&prov, state, &format!("'{}'", name));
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
                self.pending_nulls.retain(|n| n != name);
                let (own, borrowed_from, exact_alias_of) = self.stored_state(&prov, state);
                self.restore_ambiguous_locals(&prov, own, state);
                if own == Own::Ambiguous {
                    unmove(&mut value);
                }
                // Keep the variable's proven type: the assigned
                // value's HIR type may freeze unproven (SA8-2).
                let stored_ty = match state.get(name) {
                    Some(old) if concrete_array(&old.ty) => old.ty.clone(),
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
                let (value, prov) = self.clone_at_boundary(value, prov, state);
                // SA7-3 (latent, not fixed): drop_old suppression
                // does not cover container self-assignment
                // (`c[0] = c`-shaped). Safe today only because
                // self-nesting does not typecheck; if recursive
                // types or `any` ever land, this becomes live.
                self.consume_prov(&prov, state, &format!("an element of '{}'", name));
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
                    .map(|name| HirStmt::MoveNull { name })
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
                        .map(|name| HirStmt::MoveNull { name })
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
                        let cond_null_names: Vec<String> =
                            self.pending_nulls.drain(pending_before..).collect();
                        let cond_nulls: Vec<HirStmt> = cond_null_names
                            .iter()
                            .map(|name| HirStmt::MoveNull { name: name.clone() })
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
                        .map(|name| HirStmt::MoveNull { name }),
                );
                out
            }
            HirStmt::For { var, array, elem_ty, body, line, column } => {
                self.span = (*line, *column);
                // Like `while`, with the loop variable bound to a
                // borrowed element each iteration.
                let (array_out, array_prov) =
                    self.expr(array, Pos::Borrowing, state, target_unused());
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
                if sources.is_empty() {
                    // Element of a fresh temporary container
                    // (audit SEC6-5): borrowed from the temp.
                    sources.push(FRESH_TEMP.to_string());
                    collect_vars(&array_out, &mut sources);
                }
                let is_array = matches!(elem_ty, crate::types::IrType::Array(_));
                let collect = self.collect;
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
                self.consume_prov(&local_prov, state, "the caller");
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
            HirStmt::Drop { .. } | HirStmt::MoveNull { .. } => {
                unreachable!("Drop/MoveNull are inserted by this pass, never present in its input")
            }
        };
        // Null the slots of variables a consumed call result aliased.
        let nulls: Vec<HirStmt> = self
            .pending_nulls
            .drain(pending_before..)
            .map(|name| HirStmt::MoveNull { name })
            .collect();
        out.extend(nulls);
        out
    }

    /// Analyse one `=>` function body under the current summaries,
    /// returning the rewritten body and the summary it implies.
    fn function_body(&mut self, func: &HirFunction) -> (HirBody, Summary) {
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
                let (rewritten, prov) = self.clone_return(rewritten, prov, &state);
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
            HirStmt::Break | HirStmt::Continue | HirStmt::Drop { .. } | HirStmt::MoveNull { .. } => {}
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
        HirExpr::Neg(inner) | HirExpr::OwnedTemp(inner) | HirExpr::Clone(inner) => collect_calls(inner, out),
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
