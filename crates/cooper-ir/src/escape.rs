//! Escape analysis: which allocations may live in a stack frame.
//!
//! The backend places a local variable, a closure's environment, and an array literal's
//! storage in the frame unless the analysis cannot show that nothing keeps their address
//! past the frame (or past the loop iteration that made them), and puts those that may be
//! kept on the heap. It is a flow-insensitive points-to analysis over the typed IR, in the
//! manner of Go's: every value is the set of *symbols* whose address it may hold, an address
//! that reaches a place that can outlive the frame makes its symbol escape, and what
//! functions do with their pointer parameters is summarized so that a call need not make
//! its arguments escape.
//!
//! A closure's environment points to the variables it captures, except those that nothing
//! writes, of which it holds copies (see `captures`).
//!
//! Symbols: `Local(name)` is the storage of a variable, `Env(site)` a closure's environment,
//! `Backing(site)` an array literal's elements, `Built(site)` what an operation builds (an
//! array's grown storage or copy, a string's text), `Result(site)` the storage a call's callee
//! may make and return (holding whatever the callee may put in it from its arguments),
//! `Param(i)` the value a function was passed,
//! standing for whatever the caller passed, and in a lifted closure, `Upvalue(name)` the value
//! the enclosing function gave the captured variable `name`. `Pointee(s)` is whatever can be
//! reached through the value of such a symbol `s`. `Untracked` is storage the function cannot
//! follow: a global's, or what a C function or a call through a function value returns.
//!
//! * A value's address reaching a `return`, a global, memory written through a pointer, an
//!   argument the callee may keep, or an unknown callee, escapes it. An
//!   escaping symbol's contents escape with it, since what it points to may then be reached.
//! * A value stored into an array's elements is held by the array's storage, if that is all
//!   storage of this function's (an array literal's, a growth's, a call's result); into any
//!   other (a parameter's, `Untracked`) it escapes. A callee whose result may be `Untracked` or
//!   a captured variable's storage, or reach such storage, gives its caller `Untracked` too.
//! * Reading through a pointer gives what the pointed-to variables, array literals, and
//!   environments hold; through a parameter, what it points to.
//! * A symbol reached from a variable declared outside the loop that made it escapes too:
//!   a frame slot is reused by every iteration, while each iteration's variable is its own.
//! * A function's summary says, per parameter, whether it, or what it points to, escapes or
//!   may come back in the result, and for a closure, which captured variables, or values of
//!   them, its body lets escape. Summaries are computed to a fixpoint over the whole program,
//!   from the optimistic start, so recursion is handled.
//! * A C function keeps no pointer it is passed (see the C interop rules), but may return one
//!   derived from an argument.
//!
//! A variable that escapes only by being returned, declared outside any loop, and held by
//! nothing else that escapes, is the function's *destination*: the caller passes storage
//! for it, a slot in its own frame when the call's `Result` does not escape the caller, and
//! null otherwise, when the function allocates it on the heap. A function whose
//! result comes from such a call can pass its own destination on to it instead.
//!
//! Storage that does not escape but cannot be in the frame goes on the thread's local stack
//! (see [`Placement`]): what an operation builds, and, when the caller passes `%local`, the
//! rest of what the function returns. A loop that makes such storage for its passes frees it
//! as each pass ends, so storage made in it that outlives a pass goes on the heap instead.
//! Storage made in a loop that frees nothing may outlive its passes only if it is an array's
//! grown storage that no other growth in the loop grows, on a variable the loop does not assign: each
//! growth then doubles the capacity, so the loop leaves at most twice what the array keeps. So may
//! what the argument of such a growing `push` makes, since each one adds an element.
//!
//! Each escaping symbol keeps the first reason found for it, which the allocation report
//! (`allocations.rs`) shows.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use cooper_frontend::diag::Span;
use cooper_frontend::resolve::Callable;
use cooper_frontend::types::{Type, TypeDefs};

use cooper_frontend::ast::{AssignOp, BinaryOp};

use crate::captures::{self, root};
use crate::{is_string, rename, Access, Decision, Function, Intrinsic, IrExpr, IrExprKind, IrStmt, IrStmtKind};

/// What the backend does with a function's allocations: the names of the variables that
/// live on the heap, the closure environments and array literals (by their span) that
/// live in the frame, the calls (by their span) whose result does not outlive the frame,
/// which a callee with a destination builds there, and the function's own destination. For the allocation report, also where each variable is
/// declared and why each escaping symbol escapes.
#[derive(Debug, Clone, Default)]
pub struct Escapes {
    pub heap_locals: HashSet<String>,
    pub stack_envs: HashSet<Span>,
    pub stack_arrays: HashSet<Span>,
    pub stack_results: HashSet<Span>,
    pub destination: Option<Destination>,
    /// The storage that is neither in the frame nor on the heap.
    pub placements: HashMap<Storage, Placement>,
    /// The loops (by span) that free what each pass put on the local stack as the pass ends.
    pub resets: HashSet<Span>,
    /// Whether the function frees what it put on the local stack when it returns, unless its
    /// caller passed `%local`.
    pub region: bool,
    /// The captured variables, its own or its environment's, that closures hold copies of
    /// (see `captures`).
    pub by_value: HashSet<String>,
    /// Whether the function takes `%local`: whether its caller lets the storage it returns
    /// live in the caller's region of the local stack.
    pub local_results: bool,
    pub(crate) declarations: HashMap<String, Span>,
    pub(crate) reasons: BTreeMap<Sym, Reason>,
}

/// Storage a function allocates, keyed as the analysis keys it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Storage {
    Local(String),
    Env(Span),
    Backing(Span),
    /// What the operation at this span builds: an array's grown storage or copy, or a
    /// string's text.
    Built(Span),
    /// What the callee of the call at this span returns that it can build where its caller
    /// asks (see [`Escapes::local_results`]).
    Result(Span),
}

/// Where storage goes that is neither in the frame nor on the heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// On the thread's local stack, until the loop pass or the call that made it ends (see
    /// [`Escapes::resets`] and [`Escapes::region`]).
    Local,
    /// Part of the function's result: on the local stack, in the caller's region, when the
    /// caller passes `%local`, and on the heap otherwise. A call placed so passes its callee
    /// this function's `%local`.
    Result,
}

/// The storage, of type `ty`, a function builds its result in when its caller provides it.
#[derive(Debug, Clone)]
pub struct Destination {
    pub ty: Type,
    pub site: Site,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Site {
    /// The variable of this name.
    Local(String),
    /// The destination of the call at this span, which the function passes its own to.
    Call(Span),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Sym {
    Local(String),
    Param(usize),
    Upvalue(String),
    /// What can be reached through a `Param` or an `Upvalue`, however deep.
    Pointee(Box<Sym>),
    /// Storage the analysis does not track: a global's, or what a C function, a call through
    /// a function value, or a callee returning such storage gives.
    Untracked,
    Env(Span),
    Backing(Span),
    Built(Span),
    Result(Span),
}

type Set = BTreeSet<Sym>;

/// Why a symbol escapes, and where (in the function that found it) when there is one place.
#[derive(Debug, Clone)]
pub(crate) struct Reason {
    pub(crate) why: Why,
    pub(crate) at: Option<Span>,
}

#[derive(Debug, Clone)]
pub(crate) enum Why {
    Returned,
    Stored(Store),
    /// Passed to the function `callee` (by [`key`]), which lets `sym` (one of its
    /// parameters, or what one points to) escape.
    Kept { callee: String, sym: Sym },
    /// Passed to a call through a function value.
    Unknown,
    /// Captured by the closure `closure` (by [`key`]), whose body lets `sym` (the captured
    /// variable, or its value) escape.
    Captured { closure: String, sym: Sym },
    /// Used by a started thread.
    Thread,
    /// Reached through this symbol, which escapes.
    Held(Sym),
    /// Held by this variable, declared outside the loop that makes the symbol.
    Outlives(String),
    /// Made in the loop at this span, and returned or kept past its pass.
    Pass(Span),
    /// Kept past a pass of the loop at this span, which frees what its passes put on the
    /// local stack.
    Reset(Span),
}

/// Where a stored address goes.
#[derive(Debug, Clone)]
pub(crate) enum Store {
    Pointer,
    Global,
    Element,
    Appended,
    Captured(String),
}

/// What a function does with each parameter (the receiver first) and, for a closure, with
/// the variables it captures.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Summary {
    escapes: Vec<bool>,
    to_result: Vec<bool>,
    pointee_escapes: Vec<bool>,
    pointee_to_result: Vec<bool>,
    /// The captured variables a closure's body lets escape, by position in its environment.
    captured_escapes: BTreeSet<usize>,
    /// The captured variables whose value, or what it points to, a closure's body lets escape.
    upvalue_escapes: BTreeSet<usize>,
    upvalue_pointee_escapes: BTreeSet<usize>,
    /// Per parameter, whether the function may grow an array it reaches through it, which
    /// moves the storage that the caller's copies of the array share.
    grows: Vec<bool>,
    /// Whether what the function returns may be, or reach, storage its caller cannot track: a
    /// global's, or a captured variable's.
    untracked_result: bool,
}

pub(crate) fn key(item: &Callable, type_args: &[Type]) -> String {
    format!("{item:?}/{type_args:?}")
}

/// Run the analysis over a whole monomorphized program, recording the result on each function.
pub(crate) fn analyze(functions: &mut [Function], defs: &TypeDefs) {
    functions.iter_mut().for_each(rename::distinguish);
    let mut by_value = captures::by_value(functions);
    let by_key: HashMap<String, usize> = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (key(&f.item, &f.type_args), i))
        .collect();
    let mut summaries: HashMap<String, Summary> = HashMap::new();
    let mut results: Vec<Result_> = Vec::new();
    // The summaries only grow, so this ends; the bound is a backstop.
    for _ in 0..50 {
        let previous = std::mem::take(&mut results);
        let mut changed = false;
        for (index, function) in functions.iter().enumerate() {
            let copied = &by_value[&key(&function.item, &function.type_args)];
            let mut pass = Pass::new(function, &summaries, &by_key, functions, defs, copied);
            // What escaped before escapes again, as summaries only grow. Keeping its reason
            // makes every reason refer to one found earlier, so no chain of them is a cycle.
            if let Some(before) = previous.get(index) {
                pass.escaped = before.escaped.clone();
                pass.returned = before.returned.clone();
            }
            let result = pass.run();
            let summary = result.summary.clone();
            if summaries.get(&key(&function.item, &function.type_args)) != Some(&summary) {
                summaries.insert(key(&function.item, &function.type_args), summary);
                changed = true;
            }
            results.push(result);
        }
        if !changed {
            break;
        }
    }
    let destinations = destinations(functions, &results);
    let local = local_results(functions, &results);
    for (function, mut result) in functions.iter_mut().zip(results) {
        let key = key(&function.item, &function.type_args);
        let destination = destinations.get(&key).cloned();
        if let Some(Destination { site: Site::Local(name), .. }) = &destination {
            result.escapes.heap_locals.remove(name);
            result.escapes.declarations.remove(name);
        }
        result.escapes.destination = destination;
        result.escapes.local_results = local.contains(&key);
        result.escapes.by_value = by_value.remove(&key).expect("every function is listed");
        place(function, &mut result, &local);
        function.escapes = result.escapes;
    }
}

/// The functions (by [`key`]) that take `%local`: those with storage to return that could be
/// on the local stack, or a call whose result they return to a function that takes it.
fn local_results(functions: &[Function], results: &[Result_]) -> HashSet<String> {
    let mut found = HashSet::new();
    loop {
        let mut changed = false;
        for (function, result) in functions.iter().zip(results) {
            let key = key(&function.item, &function.type_args);
            if function.env.is_some() || found.contains(&key) {
                continue;
            }
            let returns = result.sites.iter().filter(|site| site.result).any(|site| match &site.callee {
                None => true,
                Some(callee) => found.contains(callee),
            });
            if returns {
                found.insert(key);
                changed = true;
            }
        }
        if !changed {
            return found;
        }
    }
}

/// Decide what goes on the local stack in `function`, and which of its loops free their
/// passes' storage, given the functions that take `%local`.
fn place(function: &Function, result: &mut Result_, local: &HashSet<String>) {
    let Result_ { sites, loops, escapes, .. } = result;
    let destination = match &escapes.destination {
        Some(Destination { site: Site::Local(name), .. }) => Some(Sym::Local(name.clone())),
        _ => None,
    };
    let mut active: Vec<&StackSite> = sites
        .iter()
        .filter(|site| !site.result || function.env.is_none())
        .filter(|site| site.callee.as_ref().is_none_or(|callee| local.contains(callee)))
        .filter(|site| Some(&site.sym) != destination.as_ref())
        .collect();
    let mut demoted: Vec<(Sym, Why)> = Vec::new();
    // Only an array's growth, and what it appends, may be made in a pass and outlive it:
    // anything else would pile up.
    active.retain(|site| {
        let keep = site.growth || site.lifetime >= site.path.len();
        if !keep {
            demoted.push((site.sym.clone(), Why::Pass(loops[&site.path[..=site.lifetime]])));
        }
        keep
    });
    // A loop frees its passes' storage when some is needed only for a pass; what outlives a
    // pass then cannot be on the local stack. Inner loops decide first.
    let mut nested: Vec<(&Vec<u32>, Span)> = loops.iter().map(|(path, span)| (path, *span)).collect();
    nested.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
    for (path, span) in nested {
        let depth = path.len();
        let inside = |site: &StackSite| site.path.starts_with(path);
        if !active.iter().any(|site| inside(site) && site.lifetime == depth) {
            continue;
        }
        escapes.resets.insert(span);
        active.retain(|site| {
            let keep = !inside(site) || site.lifetime >= depth;
            if !keep {
                demoted.push((site.sym.clone(), Why::Reset(span)));
            }
            keep
        });
    }
    for site in &active {
        let placement = if site.result { Placement::Result } else { Placement::Local };
        let storage = match &site.sym {
            Sym::Local(name) => {
                escapes.heap_locals.remove(name);
                escapes.declarations.remove(name);
                Storage::Local(name.clone())
            }
            Sym::Env(span) => Storage::Env(*span),
            Sym::Backing(span) => Storage::Backing(*span),
            Sym::Built(span) => Storage::Built(*span),
            Sym::Result(span) => Storage::Result(*span),
            Sym::Param(_) | Sym::Upvalue(_) | Sym::Pointee(_) | Sym::Untracked => continue,
        };
        escapes.placements.insert(storage, placement);
    }
    // Whatever the function leaves on the local stack, its own or its callees', is freed on return:
    // a loop that frees its passes' storage may be left by `return` mid-pass.
    escapes.region = active.iter().any(|site| !site.result);
    for (sym, why) in demoted {
        escapes.reasons.insert(sym, Reason { why, at: None });
    }
}

/// Each function's destination, by [`key`]: its first candidate variable, or else a call
/// it can pass its destination on to, whose callee has one. A closure has none, as it is
/// called only through function values.
fn destinations(functions: &[Function], results: &[Result_]) -> HashMap<String, Destination> {
    let mut found: HashMap<String, Destination> = HashMap::new();
    loop {
        let mut changed = false;
        for (function, result) in functions.iter().zip(results) {
            let key = key(&function.item, &function.type_args);
            if function.env.is_some() || found.contains_key(&key) {
                continue;
            }
            let chosen = result.candidates.iter().find_map(|candidate| match candidate {
                Candidate::Local(name, ty) => Some(Destination { ty: ty.clone(), site: Site::Local(name.clone()) }),
                Candidate::Call(span, callee) => {
                    found.get(callee).map(|d| Destination { ty: d.ty.clone(), site: Site::Call(*span) })
                }
            });
            if let Some(chosen) = chosen {
                found.insert(key, chosen);
                changed = true;
            }
        }
        if !changed {
            return found;
        }
    }
}

/// A symbol that could be the function's destination: a variable and its type, or a call
/// and its callee.
enum Candidate {
    Local(String, Type),
    Call(Span, String),
}

struct Result_ {
    summary: Summary,
    escapes: Escapes,
    escaped: BTreeMap<Sym, Reason>,
    returned: BTreeMap<Sym, Reason>,
    /// Variables first, in name order, then calls.
    candidates: Vec<Candidate>,
    /// The storage that could be on the local stack.
    sites: Vec<StackSite>,
    /// Each loop's span, by its path.
    loops: HashMap<Vec<u32>, Span>,
}

/// Storage that could be on the local stack, made at `path` (a path of loop ids). A result
/// lives past the call; anything else is needed until a pass of the loop at depth `lifetime`
/// ends (or the call, at 0), as variables declared there hold it. `growth` says it is an
/// array's grown storage, or what is appended to it, that may outlive the passes of the loops
/// it is made in. A call's
/// result (`callee` is set) is on the local stack only if its callee takes `%local`.
struct StackSite {
    sym: Sym,
    path: Vec<u32>,
    lifetime: usize,
    result: bool,
    growth: bool,
    callee: Option<String>,
}

struct Pass<'a> {
    function: &'a Function,
    summaries: &'a HashMap<String, Summary>,
    by_key: &'a HashMap<String, usize>,
    all: &'a [Function],
    defs: &'a TypeDefs,
    /// What each variable, array literal, and closure environment may hold.
    holds: HashMap<Sym, Set>,
    escaped: BTreeMap<Sym, Reason>,
    returned: BTreeMap<Sym, Reason>,
    /// The loop nesting (a path of loop ids) each variable is declared at.
    declared: HashMap<String, HashSet<Vec<u32>>>,
    declarations: HashMap<String, Span>,
    /// Where each environment, array literal, and call result is made.
    made: HashMap<Sym, HashSet<Vec<u32>>>,
    /// The type of each variable declared by `let` or `:=`.
    types: HashMap<String, Type>,
    /// Each call of a known function in one walk: its callee, by [`key`], and how many
    /// calls have its span.
    calls: HashMap<Span, (String, usize)>,
    /// The captured variables of this function, if it is a lifted closure.
    captured: HashSet<String>,
    path: Vec<u32>,
    loops: u32,
    /// Each loop's span, by its path.
    loop_spans: HashMap<Vec<u32>, Span>,
    /// The operations (by span) that grow an array, with the variable whose own array it is,
    /// if it is one's.
    growth: HashMap<Span, Option<String>>,
    /// The operations (by span, with their loop nesting) that may grow an array with this
    /// storage: growth operations, and calls of functions that grow what they are passed.
    grows: HashMap<Sym, HashSet<(Span, Vec<u32>)>>,
    /// The loop nestings each variable is assigned at.
    assigned: HashMap<String, HashSet<Vec<u32>>>,
    /// The storage made where it is appended to an array, with the span of the `push`.
    appended: HashMap<Sym, Span>,
    /// The variables whose address is taken, or that a closure captures.
    addressed: HashSet<String>,
    changed: bool,
    pointer_receivers: HashSet<String>,
    /// The captured variables closures hold copies of.
    by_value: &'a HashSet<String>,
}

impl<'a> Pass<'a> {
    fn new(
        function: &'a Function,
        summaries: &'a HashMap<String, Summary>,
        by_key: &'a HashMap<String, usize>,
        all: &'a [Function],
        defs: &'a TypeDefs,
        by_value: &'a HashSet<String>,
    ) -> Self {
        let pointer_receivers = all
            .iter()
            .filter(|f| matches!(f.receiver.as_ref().map(|r| &r.ty), Some(Type::Pointer(_))))
            .map(|f| key(&f.item, &f.type_args))
            .collect();
        Pass {
            function,
            summaries,
            by_key,
            all,
            defs,
            holds: HashMap::new(),
            escaped: BTreeMap::new(),
            returned: BTreeMap::new(),
            declared: HashMap::new(),
            declarations: HashMap::new(),
            made: HashMap::new(),
            types: HashMap::new(),
            calls: HashMap::new(),
            captured: function.env.iter().flatten().map(|p| p.name.clone()).collect(),
            path: Vec::new(),
            loops: 0,
            loop_spans: HashMap::new(),
            growth: HashMap::new(),
            grows: HashMap::new(),
            assigned: HashMap::new(),
            appended: HashMap::new(),
            addressed: HashSet::new(),
            changed: false,
            pointer_receivers,
            by_value,
        }
    }

    fn run(&mut self) -> Result_ {
        // Each walk can add to what variables hold, which later code reads, so walk again
        // until nothing is added.
        for _ in 0..100 {
            self.changed = false;
            self.loops = 0;
            self.path.clear();
            self.calls.clear();
            let function = self.function;
            for (index, param) in function.receiver.iter().chain(&function.params).enumerate() {
                self.declare(&param.name, param.span);
                self.add(&param.name, Set::from([Sym::Param(index)]));
            }
            for captured in function.env.iter().flatten() {
                self.declare(&captured.name, captured.span);
                self.add(&captured.name, Set::from([Sym::Upvalue(captured.name.clone())]));
            }
            self.stmts(&function.body);
            if !self.changed {
                break;
            }
        }
        self.finish()
    }

    // --- state ---

    fn declare(&mut self, name: &str, span: Span) {
        let path = self.path.clone();
        if self.declared.entry(name.to_string()).or_default().insert(path) {
            self.changed = true;
        }
        self.declarations.insert(name.to_string(), span);
    }

    fn add(&mut self, name: &str, set: Set) {
        self.hold(Sym::Local(name.to_string()), set);
    }

    fn hold(&mut self, holder: Sym, set: Set) {
        let held = self.holds.entry(holder).or_default();
        let before = held.len();
        held.extend(set);
        self.changed |= held.len() != before;
    }

    fn holding(&self, holder: &Sym) -> Set {
        self.holds.get(holder).cloned().unwrap_or_default()
    }

    /// What a variable may hold, and what those variables hold in turn.
    fn deep(&self, set: &Set) -> Set {
        self.reach(set).into_keys().collect()
    }

    /// [`deep`](Self::deep), with the symbol each one is reached through, if not in `set`.
    fn reach(&self, set: &Set) -> BTreeMap<Sym, Option<Sym>> {
        let mut all: BTreeMap<Sym, Option<Sym>> = set.iter().map(|sym| (sym.clone(), None)).collect();
        let mut pending: Vec<Sym> = set.iter().cloned().collect();
        while let Some(sym) = pending.pop() {
            for held in self.holds.get(&sym).into_iter().flatten() {
                if !all.contains_key(held) {
                    all.insert(held.clone(), Some(sym.clone()));
                    pending.push(held.clone());
                }
            }
        }
        all
    }

    /// The set a read through a pointer holding `set` yields.
    fn load(&self, set: &Set) -> Set {
        let mut out = Set::new();
        for sym in set {
            match sym {
                Sym::Local(_) | Sym::Env(_) | Sym::Backing(_) | Sym::Built(_) | Sym::Result(_) => {
                    out.extend(self.holding(sym))
                }
                Sym::Param(_) | Sym::Upvalue(_) => {
                    out.insert(Sym::Pointee(Box::new(sym.clone())));
                }
                Sym::Pointee(_) | Sym::Untracked => {
                    out.insert(sym.clone());
                }
            }
        }
        out
    }

    fn sink(&mut self, set: &Set, why: Why, at: Span) {
        let reasons = self.reasons(set, why, at);
        self.changed |= extend(&mut self.escaped, reasons);
    }

    fn send_back(&mut self, set: &Set, at: Span) {
        let reasons = self.reasons(set, Why::Returned, at);
        self.changed |= extend(&mut self.returned, reasons);
    }

    /// The reason each symbol `set` reaches escapes when `set` does for `why`.
    fn reasons(&self, set: &Set, why: Why, at: Span) -> Vec<(Sym, Reason)> {
        self.reach(set)
            .into_iter()
            .map(|(sym, parent)| {
                let why = parent.map_or_else(|| why.clone(), Why::Held);
                (sym, Reason { why, at: Some(at) })
            })
            .collect()
    }

    // --- statements ---

    fn stmts(&mut self, stmts: &[IrStmt]) {
        stmts.iter().for_each(|s| self.stmt(s));
    }

    fn looped(&mut self, span: Span, body: impl FnOnce(&mut Self)) {
        self.loops += 1;
        self.path.push(self.loops);
        self.loop_spans.insert(self.path.clone(), span);
        body(self);
        self.path.pop();
    }

    /// The storage the operation at `span` builds, made here.
    fn build(&mut self, span: Span) -> Sym {
        let sym = Sym::Built(span);
        self.made.entry(sym.clone()).or_default().insert(self.path.clone());
        sym
    }

    /// Record that the operation at `span` may grow an array with any storage in `set`.
    fn may_grow(&mut self, set: &Set, span: Span) {
        for sym in set {
            self.grows.entry(sym.clone()).or_default().insert((span, self.path.clone()));
        }
    }

    /// Record an assignment to `target` here.
    fn note_assigned(&mut self, target: &IrExpr) {
        if let IrExprKind::Tuple(targets) = &target.kind {
            targets.iter().for_each(|t| self.note_assigned(t));
        } else if let Some(root) = root(target) {
            self.assigned.entry(root).or_default().insert(self.path.clone());
        }
    }

    fn stmt(&mut self, stmt: &IrStmt) {
        match &stmt.kind {
            IrStmtKind::Var { name, ty, init } => {
                self.declare(name, stmt.span);
                self.types.insert(name.clone(), ty.clone());
                if let Some(init) = init {
                    let value = self.eval(init);
                    self.add(name, value);
                }
            }
            IrStmtKind::Expr(expr) => {
                self.eval(expr);
            }
            IrStmtKind::Return(value) => {
                if let Some(value) = value {
                    let set = self.eval(value);
                    self.send_back(&set, stmt.span);
                }
            }
            IrStmtKind::While { cond, body, .. } => self.looped(stmt.span, |this| {
                this.eval(cond);
                this.stmts(body);
            }),
            IrStmtKind::ForRange { var, start, end, body, .. } => {
                self.eval(start);
                self.eval(end);
                self.looped(stmt.span, |this| {
                    this.declare(var, stmt.span);
                    this.stmts(body);
                });
            }
            IrStmtKind::ForEach { array, index, elem, body } => {
                let held = self.eval(array);
                let items = self.union(&held, &self.load(&held));
                self.looped(stmt.span, |this| {
                    this.declare(&elem.name, stmt.span);
                    this.add(&elem.name, items);
                    if let Some(index) = index {
                        this.declare(&index.name, stmt.span);
                    }
                    this.stmts(body);
                });
            }
            IrStmtKind::Block(stmts) => self.stmts(stmts),
            IrStmtKind::Break | IrStmtKind::Continue => {}
            IrStmtKind::Match { scrutinee, actions, tree } => {
                let held = self.eval(scrutinee);
                self.bindings(tree, &held, stmt.span);
                self.stmts(actions);
            }
        }
    }

    fn union(&self, a: &Set, b: &Set) -> Set {
        a.union(b).cloned().collect()
    }

    /// Declare the names a decision tree binds, each holding what the scrutinee does.
    fn bindings(&mut self, tree: &Decision, held: &Set, span: Span) {
        match tree {
            Decision::Leaf { bindings, .. } => {
                for binding in bindings {
                    self.declare(&binding.name, span);
                    self.add(&binding.name, held.clone());
                }
            }
            Decision::Switch { cases, default, .. } => {
                cases.iter().for_each(|c| self.bindings(&c.tree, held, span));
                if let Some(default) = default {
                    self.bindings(default, held, span);
                }
            }
            Decision::Fail => {}
        }
    }

    // --- expressions ---

    /// The set an address-of `place` yields.
    fn address_of(&mut self, place: &IrExpr) -> Set {
        if let Some(root) = root(place) {
            // Evaluate subexpressions (an index) for their effects.
            self.eval_children_of_place(place);
            self.addressed.insert(root.clone());
            return Set::from([Sym::Local(root)]);
        }
        match &place.kind {
            IrExprKind::Deref(pointer) => self.eval(pointer),
            IrExprKind::Field { target, .. } => self.eval(target),
            IrExprKind::Intrinsic { op: Intrinsic::ArrayGet, args } => {
                let held = self.eval(&args[0]);
                self.eval(&args[1]);
                held
            }
            IrExprKind::Global { .. } => Set::from([Sym::Untracked]),
            _ => {
                self.eval(place);
                Set::new()
            }
        }
    }

    fn eval_children_of_place(&mut self, place: &IrExpr) {
        match &place.kind {
            IrExprKind::Field { target, .. } => self.eval_children_of_place(target),
            IrExprKind::Intrinsic { op: Intrinsic::ArrayGet, args } => {
                self.eval_children_of_place(&args[0]);
                self.eval(&args[1]);
            }
            _ => {}
        }
    }

    /// Store `value` into the place `target`: into a variable's own storage it is held there,
    /// anywhere else it escapes.
    fn store(&mut self, target: &IrExpr, value: &Set) {
        let root = root(target);
        if root.is_none() {
            if let Some(storage) = self.element_storage(target) {
                self.store_elements(&storage, value, Store::Element, target.span);
                return;
            }
        }
        match root {
            Some(root) if !self.captured.contains(&root) => {
                self.eval_children_of_place(target);
                self.add(&root, value.clone());
            }
            root => {
                // The pointer or array stored through, and the index, are evaluated.
                match &target.kind {
                    IrExprKind::Deref(pointer) => {
                        self.eval(pointer);
                    }
                    IrExprKind::Field { target, .. } => {
                        self.eval(target);
                    }
                    IrExprKind::Intrinsic { op: Intrinsic::ArrayGet, args } => {
                        args.iter().for_each(|a| {
                            self.eval(a);
                        });
                    }
                    _ => {}
                }
                let store = match root {
                    Some(root) => Store::Captured(root),
                    None => store_kind(target),
                };
                self.sink(value, Why::Stored(store), target.span);
            }
        }
    }

    /// The storage of the dynamic array an element of which `place` is, or is part of, if it is
    /// one, evaluating the array and the indices.
    fn element_storage(&mut self, place: &IrExpr) -> Option<Set> {
        match &place.kind {
            IrExprKind::Field { target, .. } if !matches!(target.ty, Type::Pointer(_)) => self.element_storage(target),
            IrExprKind::Intrinsic { op: Intrinsic::ArrayGet, args } => {
                let storage =
                    if matches!(args[0].ty, Type::StaticArray(..)) { self.element_storage(&args[0])? } else { self.eval(&args[0]) };
                self.eval(&args[1]);
                Some(storage)
            }
            _ => None,
        }
    }

    /// Store `value` into elements of an array whose storage is any of `storage`. The storage
    /// holds it when the analysis tracks all of it; otherwise it escapes, unless the storage
    /// holds it already (an array's own elements stored back, as when sorting a parameter).
    fn store_elements(&mut self, storage: &Set, value: &Set, store: Store, at: Span) {
        let value: Set = value.difference(&self.load(storage)).cloned().collect();
        let tracked = |sym: &Sym| match sym {
            Sym::Local(name) => !self.captured.contains(name),
            Sym::Env(_) | Sym::Backing(_) | Sym::Built(_) | Sym::Result(_) => true,
            Sym::Param(_) | Sym::Upvalue(_) | Sym::Pointee(_) | Sym::Untracked => false,
        };
        if !storage.is_empty() && storage.iter().all(tracked) {
            for sym in storage {
                self.hold(sym.clone(), value.clone());
            }
        } else {
            self.sink(&value, Why::Stored(store), at);
        }
    }

    fn eval_all(&mut self, exprs: &[IrExpr]) -> Vec<Set> {
        exprs.iter().map(|e| self.eval(e)).collect()
    }

    /// Whether a value of type `ty` can hold an address: only a pointer, function value, array,
    /// or aggregate of those can.
    fn can_hold(&self, ty: &Type, seen: &mut Vec<Type>) -> bool {
        match ty {
            Type::Pointer(_) | Type::Array(_) | Type::Func { .. } | Type::Nil => true,
            Type::Primitive(name) if name == "string" => true,
            Type::StaticArray(elem, _) => self.can_hold(elem, seen),
            Type::Tuple(elems) => elems.iter().any(|e| self.can_hold(e, seen)),
            Type::Struct { .. } | Type::Enum { .. } => {
                if seen.iter().any(|s| s.equals(ty)) {
                    return false;
                }
                seen.push(ty.clone());
                let parts: Vec<Type> = match ty {
                    Type::Struct { .. } => self.defs.struct_members(ty).unwrap_or_default().into_iter().map(|(_, t)| t).collect(),
                    _ => self.defs.variant_order(ty).iter().flat_map(|v| self.defs.payload(ty, v).unwrap_or_default()).collect(),
                };
                parts.iter().any(|p| self.can_hold(p, seen))
            }
            Type::Primitive(_) | Type::Unit => false,
            // Anything not yet resolved is treated as able to hold one.
            _ => true,
        }
    }

    fn eval(&mut self, expr: &IrExpr) -> Set {
        let set = self.eval_kind(expr);
        if self.can_hold(&expr.ty, &mut Vec::new()) { set } else { Set::new() }
    }

    fn eval_kind(&mut self, expr: &IrExpr) -> Set {
        match &expr.kind {
            IrExprKind::Int(_)
            | IrExprKind::Float(_)
            | IrExprKind::Bool(_)
            | IrExprKind::Str(_)
            | IrExprKind::Nil
            | IrExprKind::Unit
            | IrExprKind::Unreachable
            | IrExprKind::FuncRef { .. } => Set::new(),
            IrExprKind::Global { .. } => Set::from([Sym::Untracked]),
            IrExprKind::Var(name) => self.holding(&Sym::Local(name.clone())),
            IrExprKind::Closure { captures, .. } | IrExprKind::GenericClosure { captures, .. } => {
                let env = Sym::Env(expr.span);
                self.made.entry(env.clone()).or_default().insert(self.path.clone());
                // The environment points to a variable captured by reference, and holds a copy of one
                // captured by value.
                let mut held = Set::new();
                for name in captures {
                    if self.by_value.contains(name) {
                        held.extend(self.holding(&Sym::Local(name.clone())));
                    } else {
                        self.addressed.insert(name.clone());
                        held.insert(Sym::Local(name.clone()));
                    }
                }
                self.hold(env.clone(), held);
                let closures: Vec<String> = match &expr.kind {
                    IrExprKind::Closure { item, type_args, .. } => vec![key(item, type_args)],
                    // Every instance of a generic nested function shares the environment.
                    IrExprKind::GenericClosure { item, .. } => {
                        self.all.iter().filter(|f| f.item == *item).map(|f| key(&f.item, &f.type_args)).collect()
                    }
                    _ => unreachable!("matched above"),
                };
                for closure in closures {
                    self.capture(&closure, captures, expr.span);
                }
                Set::from([env])
            }
            IrExprKind::Instantiate { closure, .. } => self.eval(closure),
            IrExprKind::Method { receiver, item, type_args } => self.method_receiver(receiver, &key(item, type_args)),
            IrExprKind::Tuple(elems) | IrExprKind::Variant { args: elems, .. } => {
                self.eval_all(elems).into_iter().flatten().collect()
            }
            IrExprKind::StructLiteral { members, .. } => {
                members.iter().flat_map(|(_, v)| self.eval(v)).collect()
            }
            // Expanding formatting (`format.rs`) leaves only conversions of a number, a char, or a bool, whose text is static.
            IrExprKind::Convert(operand) if is_string(&expr.ty) => {
                self.eval(operand);
                match &operand.ty {
                    Type::Primitive(name) if name == "bool" => Set::new(),
                    _ => Set::from([self.build(expr.span)]),
                }
            }
            IrExprKind::Unary { operand, .. } | IrExprKind::Convert(operand) => {
                self.eval(operand);
                Set::new()
            }
            IrExprKind::Binary { op, lhs, rhs } => {
                self.eval(lhs);
                self.eval(rhs);
                if *op == BinaryOp::Add && is_string(&lhs.ty) { Set::from([self.build(expr.span)]) } else { Set::new() }
            }
            IrExprKind::Field { target, .. } => {
                let held = self.eval(target);
                if matches!(target.ty, Type::Pointer(_)) { self.load(&held) } else { held }
            }
            IrExprKind::Deref(pointer) => {
                let held = self.eval(pointer);
                self.load(&held)
            }
            IrExprKind::AddressOf(place) => self.address_of(place),
            IrExprKind::Assign { op, target, value } => {
                self.note_assigned(target);
                let mut held = self.eval(value);
                if *op == AssignOp::Add && is_string(&target.ty) {
                    held = Set::from([self.build(expr.span)]);
                }
                self.store(target, &held);
                held
            }
            IrExprKind::Let { name, value } => {
                let held = self.eval(value);
                self.declare(name, expr.span);
                self.types.insert(name.clone(), value.ty.clone());
                self.add(name, held.clone());
                held
            }
            IrExprKind::LetTuple { bindings, value } => {
                let held = self.eval(value);
                for binding in bindings {
                    self.declare(&binding.name, expr.span);
                    self.add(&binding.name, held.clone());
                }
                held
            }
            IrExprKind::Block { stmts, result } => {
                self.stmts(stmts);
                self.eval(result)
            }
            IrExprKind::Match { scrutinee, actions, tree } => {
                let held = self.eval(scrutinee);
                self.bindings(tree, &held, expr.span);
                self.eval_all(actions).into_iter().flatten().collect()
            }
            IrExprKind::Call { callee, args } => self.call(callee, args, expr),
            IrExprKind::Intrinsic { op, args } => self.intrinsic(*op, args, expr),
        }
    }

    /// Let escape what the closure `closure` (by [`key`]), capturing `captures`, lets escape of them.
    fn capture(&mut self, closure: &str, captures: &[String], at: Span) {
        let literal = self.by_key.get(closure).map(|&index| &self.all[index]);
        let (Some(summary), Some(literal)) = (self.summaries.get(closure).cloned(), literal) else { return };
        let env = literal.env.as_deref().unwrap_or_default();
        let why = |sym| Why::Captured { closure: closure.to_string(), sym };
        for index in summary.captured_escapes {
            let local = Sym::Local(captures[index].clone());
            self.sink(&Set::from([local]), why(Sym::Local(env[index].name.clone())), at);
        }
        for index in summary.upvalue_escapes {
            let value = self.holding(&Sym::Local(captures[index].clone()));
            self.sink(&value, why(Sym::Upvalue(env[index].name.clone())), at);
        }
        for index in summary.upvalue_pointee_escapes {
            let pointee = self.load(&self.holding(&Sym::Local(captures[index].clone())));
            let upvalue = Box::new(Sym::Upvalue(env[index].name.clone()));
            self.sink(&pointee, why(Sym::Pointee(upvalue)), at);
        }
    }

    /// The set a method bound to `receiver` holds, and the one passed as its receiver: the
    /// receiver's own address when the method takes a pointer and `receiver` is a variable.
    fn method_receiver(&mut self, receiver: &IrExpr, method: &str) -> Set {
        if self.pointer_receivers.contains(method) && !matches!(receiver.ty, Type::Pointer(_)) {
            return self.address_of(receiver);
        }
        self.eval(receiver)
    }

    fn call(&mut self, callee: &IrExpr, args: &[IrExpr], call: &IrExpr) -> Set {
        let mut passed: Vec<Set> = Vec::new();
        let known = match &callee.kind {
            IrExprKind::FuncRef { item, type_args } => {
                if matches!(item, Callable::Extern { .. }) {
                    // C keeps no pointer it is given, but may return one derived from them.
                    let sets = self.eval_all(args);
                    let mut out: Set = sets.iter().flat_map(|s| self.deep(s)).collect();
                    out.insert(Sym::Untracked);
                    return out;
                }
                Some(key(item, type_args))
            }
            IrExprKind::Method { receiver, item, type_args } => {
                let method = key(item, type_args);
                passed.push(self.method_receiver(receiver, &method));
                Some(method)
            }
            IrExprKind::Instantiate { closure, item, type_args } => {
                self.eval(closure);
                Some(key(item, type_args))
            }
            _ => None,
        };
        // A callee not summarized yet is optimistic, as the fixpoint expects.
        let summary = known.as_ref().and_then(|k| {
            self.summaries.get(k).cloned().or_else(|| self.by_key.get(k).map(|_| Summary::default()))
        });
        passed.extend(self.eval_all(args));
        let (Some(summary), Some(known)) = (summary, known) else {
            // An unknown callee may keep what it is passed, and return that or anything it
            // holds (a closure's captured variables).
            let held = self.eval(callee);
            let mut passed_all: Set = Set::new();
            passed_all.extend(passed.iter().flatten().cloned());
            self.sink(&passed_all, Why::Unknown, callee.span);
            let mut all = held;
            all.extend(passed_all);
            all.insert(Sym::Untracked);
            return self.deep(&all);
        };
        let mut result = Set::new();
        for (index, set) in passed.iter().enumerate() {
            let flag = |flags: &[bool]| flags.get(index).copied().unwrap_or(false);
            if flag(&summary.escapes) {
                self.sink(set, Why::Kept { callee: known.clone(), sym: Sym::Param(index) }, callee.span);
            }
            if flag(&summary.pointee_escapes) {
                let pointee = self.load(set);
                let sym = Sym::Pointee(Box::new(Sym::Param(index)));
                self.sink(&pointee, Why::Kept { callee: known.clone(), sym }, callee.span);
            }
            if flag(&summary.to_result) {
                result.extend(self.deep(set));
            }
            if flag(&summary.pointee_to_result) {
                result.extend(self.deep(&self.load(set)));
            }
            if flag(&summary.grows) {
                let reached = self.union(&self.deep(set), &self.load(set));
                self.may_grow(&reached, call.span);
            }
        }
        if summary.untracked_result {
            result.insert(Sym::Untracked);
        }
        // The callee may also return storage it makes, holding what it was given.
        if self.can_hold(&call.ty, &mut Vec::new()) {
            let site = Sym::Result(call.span);
            self.made.entry(site.clone()).or_default().insert(self.path.clone());
            self.calls.entry(call.span).or_insert((known, 0)).1 += 1;
            self.hold(site.clone(), result.clone());
            result.insert(site);
        }
        result
    }

    fn intrinsic(&mut self, op: Intrinsic, args: &[IrExpr], expr: &IrExpr) -> Set {
        use Intrinsic::*;
        let is_static = |e: &IrExpr| matches!(e.ty, Type::StaticArray(..));
        match op {
            ArrayLiteral => {
                let sets = self.eval_all(args);
                if matches!(expr.ty, Type::StaticArray(..)) {
                    return sets.into_iter().flatten().collect();
                }
                let site = Sym::Backing(expr.span);
                self.made.entry(site.clone()).or_default().insert(self.path.clone());
                self.hold(site.clone(), sets.into_iter().flatten().collect());
                Set::from([site])
            }
            ArrayGet => {
                let held = self.eval(&args[0]);
                self.eval(&args[1]);
                if is_static(&args[0]) { held } else { self.load(&held) }
            }
            ArraySet => {
                let array = self.eval(&args[0]);
                self.eval(&args[1]);
                let value = self.eval(&args[2]);
                match (is_static(&args[0]), root(&args[0])) {
                    (true, Some(root)) if !self.captured.contains(&root) => {
                        self.assigned.entry(root.clone()).or_default().insert(self.path.clone());
                        self.add(&root, value)
                    }
                    (false, _) => self.store_elements(&array, &value, Store::Element, expr.span),
                    _ => self.sink(&value, Why::Stored(Store::Element), expr.span),
                }
                Set::new()
            }
            ArrayPush | ArrayReserve | ArrayPushString => {
                // The array keeps its storage, or moves to storage built here holding its elements.
                let array = self.eval(&args[0]);
                let value = self.eval(&args[1]);
                let grown = self.build(expr.span);
                let root = root(&args[0]);
                self.growth.insert(expr.span, root);
                self.may_grow(&self.union(&array, &Set::from([grown.clone()])), expr.span);
                // Through a parameter, what its array's storage holds is not told apart from that storage.
                if matches!(&args[0].ty, Type::Array(elem) if self.can_hold(elem, &mut Vec::new())) {
                    let elements = self.load(&array);
                    self.hold(grown.clone(), elements);
                }
                if op == ArrayPush {
                    let storage = self.union(&array, &Set::from([grown.clone()]));
                    self.store_elements(&storage, &value, Store::Appended, expr.span);
                    // What the argument makes at each evaluation is appended at once.
                    let within = |span: &Span| args[1].span.start <= span.start && span.end <= args[1].span.end;
                    for sym in &value {
                        if let Sym::Built(span) | Sym::Result(span) = sym {
                            if within(span) && self.made.get(sym).is_some_and(|at| at.contains(&self.path)) {
                                self.appended.insert(sym.clone(), expr.span);
                            }
                        }
                    }
                }
                self.store(&args[0], &Set::from([grown]));
                if op == ArrayPush { value } else { Set::new() }
            }
            ArrayElementPtr => {
                if is_static(&args[0]) {
                    if let Some(root) = root(&args[0]) {
                        self.eval_children_of_place(&args[0]);
                        self.eval(&args[1]);
                        return Set::from([Sym::Local(root)]);
                    }
                }
                let held = self.eval(&args[0]);
                self.eval(&args[1]);
                held
            }
            ArraySlice { .. } => {
                if is_static(&args[0]) {
                    if let Some(root) = root(&args[0]) {
                        self.eval_children_of_place(&args[0]);
                        args[1..].iter().for_each(|a| {
                            self.eval(a);
                        });
                        return Set::from([Sym::Local(root)]);
                    }
                }
                let held = self.eval(&args[0]);
                args[1..].iter().for_each(|a| {
                    self.eval(a);
                });
                held
            }
            ArrayCopy => {
                let held = self.eval(&args[0]);
                let elements = if is_static(&args[0]) { held } else { self.load(&held) };
                let copy = self.build(expr.span);
                self.hold(copy.clone(), elements);
                Set::from([copy])
            }
            ArrayUtf8 | CopyBytes | FormatTake | FormatRadix(_) | FormatFixed { .. } => {
                self.eval_all(args);
                Set::from([self.build(expr.span)])
            }
            // Padding gives its text when it is wide enough.
            Pad { .. } => {
                let mut held = self.eval(&args[0]);
                self.eval_all(&args[1..]);
                held.insert(self.build(expr.span));
                held
            }
            StringData | StringSlice { .. } => {
                let held = self.eval(&args[0]);
                self.eval_all(&args[1..]);
                held
            }
            ArrayLength | StringLength | StringByteAt | StringCharAt | BitCast | FloatMath(_) | Limit { .. } | SourceLocation | ToCString
            | FromCString => {
                self.eval_all(args);
                Set::new()
            }
            // Formatting reads what it is given and keeps nothing.
            FormatBegin | FormatPrint | FormatText | FormatQuoted | FormatScalar | FormatEnter | FormatLeave
            | FormatLabel | FormatReference | Format(_) | Interpolate | FormatView | FormatRelease => {
                self.eval_all(args);
                Set::new()
            }
            Spawn => {
                let sets = self.eval_all(args);
                for set in &sets {
                    self.sink(set, Why::Thread, expr.span);
                }
                Set::new()
            }
        }
    }

    // --- results ---

    fn finish(&mut self) -> Result_ {
        let function = self.function;
        let params = function.receiver.iter().chain(&function.params).count();
        let flags = |syms: &BTreeMap<Sym, Reason>, sym: fn(usize) -> Sym| -> Vec<bool> {
            (0..params).map(|i| syms.contains_key(&sym(i))).collect()
        };
        let pointee = |i| Sym::Pointee(Box::new(Sym::Param(i)));
        let mut summary = Summary {
            escapes: flags(&self.escaped, Sym::Param),
            to_result: flags(&self.returned, Sym::Param),
            pointee_escapes: flags(&self.escaped, pointee),
            pointee_to_result: flags(&self.returned, pointee),
            grows: (0..params)
                .map(|i| self.grows.contains_key(&Sym::Param(i)) || self.grows.contains_key(&pointee(i)))
                .collect(),
            untracked_result: self.deep(&self.returned.keys().cloned().collect()).iter().any(|sym| match sym {
                Sym::Untracked | Sym::Upvalue(_) => true,
                Sym::Pointee(of) => matches!(**of, Sym::Upvalue(_)),
                _ => false,
            }),
            ..Summary::default()
        };

        // A symbol reached from a variable declared outside the loop that made it cannot live
        // in the frame: the frame slot is shared by every iteration.
        let mut outlived: BTreeMap<Sym, Reason> = BTreeMap::new();
        let mut holders: Vec<(&String, Set)> =
            self.declared.keys().map(|name| (name, self.deep(&self.holding(&Sym::Local(name.clone()))))).collect();
        // The reason names the first holder, preferably a variable of the program over a temporary.
        holders.sort_by_key(|(name, _)| (name.contains('.'), name.as_str()));
        for (name, reached) in &holders {
            let declared = &self.declared[*name];
            for sym in reached.iter().cloned() {
                let made: HashSet<Vec<u32>> = match &sym {
                    Sym::Local(local) => self.declared.get(local).cloned().unwrap_or_default(),
                    Sym::Env(_) | Sym::Backing(_) | Sym::Built(_) | Sym::Result(_) => {
                        self.made.get(&sym).cloned().unwrap_or_default()
                    }
                    Sym::Param(_) | Sym::Upvalue(_) | Sym::Pointee(_) | Sym::Untracked => continue,
                };
                let unsafe_ = made.iter().any(|at| declared.iter().any(|holder| !holder.starts_with(at)));
                if unsafe_ {
                    outlived.entry(sym).or_insert(Reason { why: Why::Outlives((*name).clone()), at: None });
                }
            }
        }
        let sites = self.stack_sites(&holders);
        let mut reasons = self.escaped.clone();
        extend(&mut reasons, self.returned.clone().into_iter().chain(outlived).collect());
        let escapes = |sym: &Sym| reasons.contains_key(sym);

        // Storage that is only returned, made once per call, and held by nothing else that
        // escapes, can be built in a destination.
        let once = |made: Option<&HashSet<Vec<u32>>>| made.is_some_and(|m| m.len() == 1 && m.contains(&Vec::new()));
        let candidate = |sym: &Sym| {
            !self.escaped.contains_key(sym)
                && reasons.keys().all(|other| other == sym || !self.holds.get(other).is_some_and(|held| held.contains(sym)))
        };
        let mut candidates = Vec::new();
        for sym in self.returned.keys().filter(|sym| candidate(sym)) {
            match sym {
                Sym::Local(name) if once(self.declared.get(name)) => {
                    if let Some(ty) = self.types.get(name).filter(|ty| !matches!(ty, Type::Unit)) {
                        candidates.push(Candidate::Local(name.clone(), ty.clone()));
                    }
                }
                Sym::Result(span) if once(self.made.get(sym)) => {
                    if let Some((callee, 1)) = self.calls.get(span) {
                        candidates.push(Candidate::Call(*span, callee.clone()));
                    }
                }
                _ => {}
            }
        }
        candidates.sort_by_key(|c| matches!(c, Candidate::Call(..)));

        let mut result = Escapes::default();
        for name in self.declared.keys() {
            if self.captured.contains(name) {
                continue;
            }
            if escapes(&Sym::Local(name.clone())) {
                result.heap_locals.insert(name.clone());
            }
        }
        for sym in self.made.keys() {
            if escapes(sym) {
                continue;
            }
            match sym {
                Sym::Env(span) => {
                    result.stack_envs.insert(*span);
                }
                Sym::Backing(span) => {
                    result.stack_arrays.insert(*span);
                }
                Sym::Result(span) => {
                    result.stack_results.insert(*span);
                }
                _ => {}
            }
        }
        // A site made by several nodes of one span is on the stack only if all are.
        for sym in self.made.keys() {
            if escapes(sym) {
                match sym {
                    Sym::Env(span) => {
                        result.stack_envs.remove(span);
                    }
                    Sym::Backing(span) => {
                        result.stack_arrays.remove(span);
                    }
                    Sym::Result(span) => {
                        result.stack_results.remove(span);
                    }
                    _ => {}
                }
            }
        }
        for (index, captured) in function.env.iter().flatten().enumerate() {
            if escapes(&Sym::Local(captured.name.clone())) {
                summary.captured_escapes.insert(index);
            }
            let upvalue = Sym::Upvalue(captured.name.clone());
            if escapes(&Sym::Pointee(Box::new(upvalue.clone()))) {
                summary.upvalue_pointee_escapes.insert(index);
            }
            if escapes(&upvalue) {
                summary.upvalue_escapes.insert(index);
            }
        }
        result.declarations = result.heap_locals.iter().map(|name| (name.clone(), self.declarations[name])).collect();
        result.reasons = reasons;
        let loops = self.loop_spans.clone();
        Result_ { summary, escapes: result, escaped: self.escaped.clone(), returned: self.returned.clone(), candidates, sites, loops }
    }

    /// The storage that could be on the local stack: what operations build and calls return,
    /// and the variables, environments, and array literals that are only returned, unless any
    /// of it escapes. `holders` is what each variable reaches.
    fn stack_sites(&self, holders: &[(&String, Set)]) -> Vec<StackSite> {
        let variables = self
            .declared
            .iter()
            .filter(|(name, _)| !self.captured.contains(*name))
            .map(|(name, at)| (Sym::Local(name.clone()), at));
        let mut sites = Vec::new();
        for (sym, made) in self.made.iter().map(|(sym, at)| (sym.clone(), at)).chain(variables) {
            let result = self.returned.contains_key(&sym);
            let built = matches!(sym, Sym::Built(_) | Sym::Result(_));
            // Storage made by several nodes at different depths is left on the heap.
            if self.escaped.contains_key(&sym) || made.len() != 1 || !(result || built) {
                continue;
            }
            let path = made.iter().next().expect("one place").clone();
            let lifetime = if result {
                0
            } else {
                holders
                    .iter()
                    .filter(|(_, reached)| reached.contains(&sym))
                    .flat_map(|(name, _)| &self.declared[*name])
                    .map(|at| at.iter().zip(&path).take_while(|(a, b)| a == b).count())
                    .fold(path.len(), usize::min)
            };
            let callee = match &sym {
                Sym::Result(span) => match self.calls.get(span) {
                    Some((callee, _)) => Some(callee.clone()),
                    None => continue,
                },
                _ => None,
            };
            let growth = lifetime < path.len() && {
                let outer = &path[..=lifetime];
                matches!(sym, Sym::Built(span) if self.grows_alone(span, outer))
                    || self.appended.get(&sym).is_some_and(|push| self.grows_alone(*push, outer))
            };
            sites.push(StackSite { sym, path, lifetime, result, growth, callee });
        }
        sites
    }

    /// Whether the growth at `span`, in the loop at `outer`, is the only one of its storage in
    /// that loop, of a variable declared outside it, which the loop does not assign and whose
    /// address is not taken: then in the loop only its own capacity running out moves the
    /// array, and each move doubles it.
    fn grows_alone(&self, span: Span, outer: &[u32]) -> bool {
        let Some(Some(root)) = self.growth.get(&span) else { return false };
        let inside = |at: &Vec<u32>| at.starts_with(outer);
        !self.addressed.contains(root)
            && self.declared.get(root).is_some_and(|at| !at.iter().any(inside))
            && !self.assigned.get(root).is_some_and(|at| at.iter().any(inside))
            && self.grows.get(&Sym::Built(span)).is_none_or(|by| by.iter().all(|(s, at)| *s == span || !inside(at)))
    }
}

/// Add the reasons of symbols `map` has none for, telling whether there were any.
fn extend(map: &mut BTreeMap<Sym, Reason>, reasons: Vec<(Sym, Reason)>) -> bool {
    let before = map.len();
    for (sym, reason) in reasons {
        map.entry(sym).or_insert(reason);
    }
    map.len() != before
}

/// Where a store into `target`, a place outside the frame, goes.
fn store_kind(target: &IrExpr) -> Store {
    match &target.kind {
        IrExprKind::Global { .. } => Store::Global,
        IrExprKind::Field { target, .. } if !matches!(target.ty, Type::Pointer(_)) => store_kind(target),
        IrExprKind::Intrinsic { op: Intrinsic::ArrayGet, args } if matches!(args[0].ty, Type::StaticArray(..)) => {
            store_kind(&args[0])
        }
        IrExprKind::Intrinsic { op: Intrinsic::ArrayGet, .. } => Store::Element,
        _ => Store::Pointer,
    }
}

#[allow(dead_code)]
fn unused(_: Access) {}
