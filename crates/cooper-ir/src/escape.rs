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
//! Symbols: `Local(name)` is the storage of a variable, `Env(site)` a closure's environment,
//! `Backing(site)` an array literal's elements, `Result(site)` the storage a call's callee
//! may make and return (holding whatever the callee may put in it from its arguments),
//! `Param(i)` the value a function was passed,
//! standing for whatever the caller passed, and in a lifted closure, `Upvalue(name)` the value
//! the enclosing function gave the captured variable `name`. `Pointee(s)` is whatever can be
//! reached through the value of such a symbol `s`.
//!
//! * A value's address reaching a `return`, a global, memory written through a pointer or
//!   into a heap array, an argument the callee may keep, or an unknown callee, escapes it. An
//!   escaping symbol's contents escape with it, since what it points to may then be reached.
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
//! Each escaping symbol keeps the first reason found for it, which the allocation report
//! (`allocations.rs`) shows.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use cooper_frontend::diag::Span;
use cooper_frontend::resolve::Callable;
use cooper_frontend::types::{Type, TypeDefs};

use crate::{rename, Access, Decision, Function, Intrinsic, IrExpr, IrExprKind, IrStmt, IrStmtKind};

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
    pub(crate) declarations: HashMap<String, Span>,
    pub(crate) reasons: BTreeMap<Sym, Reason>,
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
    Env(Span),
    Backing(Span),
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
}

/// Where a stored address goes.
#[derive(Debug, Clone)]
pub(crate) enum Store {
    Pointer,
    Global,
    Element,
    Appended,
    Copied,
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
}

pub(crate) fn key(item: &Callable, type_args: &[Type]) -> String {
    format!("{item:?}/{type_args:?}")
}

/// Run the analysis over a whole monomorphized program, recording the result on each function.
pub(crate) fn analyze(functions: &mut [Function], defs: &TypeDefs) {
    functions.iter_mut().for_each(rename::distinguish);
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
            let mut pass = Pass::new(function, &summaries, &by_key, functions, defs);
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
    for (function, mut result) in functions.iter_mut().zip(results) {
        let destination = destinations.get(&key(&function.item, &function.type_args)).cloned();
        if let Some(Destination { site: Site::Local(name), .. }) = &destination {
            result.escapes.heap_locals.remove(name);
            result.escapes.declarations.remove(name);
        }
        result.escapes.destination = destination;
        function.escapes = result.escapes;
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
    changed: bool,
    pointer_receivers: HashSet<String>,
}

impl<'a> Pass<'a> {
    fn new(
        function: &'a Function,
        summaries: &'a HashMap<String, Summary>,
        by_key: &'a HashMap<String, usize>,
        all: &'a [Function],
        defs: &'a TypeDefs,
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
            changed: false,
            pointer_receivers,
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
                Sym::Local(_) | Sym::Env(_) | Sym::Backing(_) | Sym::Result(_) => out.extend(self.holding(sym)),
                Sym::Param(_) | Sym::Upvalue(_) => {
                    out.insert(Sym::Pointee(Box::new(sym.clone())));
                }
                Sym::Pointee(_) => {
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

    fn looped(&mut self, body: impl FnOnce(&mut Self)) {
        self.loops += 1;
        self.path.push(self.loops);
        body(self);
        self.path.pop();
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
            IrStmtKind::While { cond, body, .. } => self.looped(|this| {
                this.eval(cond);
                this.stmts(body);
            }),
            IrStmtKind::ForRange { var, start, end, body, .. } => {
                self.eval(start);
                self.eval(end);
                self.looped(|this| {
                    this.declare(var, stmt.span);
                    this.stmts(body);
                });
            }
            IrStmtKind::ForEach { array, index, elem, body } => {
                let held = self.eval(array);
                let items = self.union(&held, &self.load(&held));
                self.looped(|this| {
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

    /// The variable whose own storage a place expression is, if it is one: a variable, a
    /// field of one, or an element of a static array in one.
    fn root(&self, expr: &IrExpr) -> Option<String> {
        match &expr.kind {
            IrExprKind::Var(name) => Some(name.clone()),
            IrExprKind::Field { target, .. } if !matches!(target.ty, Type::Pointer(_)) => self.root(target),
            IrExprKind::Intrinsic { op: Intrinsic::ArrayGet, args }
                if matches!(args[0].ty, Type::StaticArray(..)) =>
            {
                self.root(&args[0])
            }
            _ => None,
        }
    }

    /// The set an address-of `place` yields.
    fn address_of(&mut self, place: &IrExpr) -> Set {
        if let Some(root) = self.root(place) {
            // Evaluate subexpressions (an index) for their effects.
            self.eval_children_of_place(place);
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
        match self.root(target) {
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

    fn eval_all(&mut self, exprs: &[IrExpr]) -> Vec<Set> {
        exprs.iter().map(|e| self.eval(e)).collect()
    }

    /// Whether a value of type `ty` can hold an address: only a pointer, function value, array,
    /// or aggregate of those can.
    fn can_hold(&self, ty: &Type, seen: &mut Vec<Type>) -> bool {
        match ty {
            Type::Pointer(_) | Type::Array(_) | Type::Func { .. } | Type::Nil => true,
            Type::StaticArray(elem, _) => self.can_hold(elem, seen),
            Type::Tuple(elems) => elems.iter().any(|e| self.can_hold(e, seen)),
            Type::Struct { .. } | Type::Union { .. } => {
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
            | IrExprKind::Global { .. }
            | IrExprKind::FuncRef { .. } => Set::new(),
            IrExprKind::Var(name) => self.holding(&Sym::Local(name.clone())),
            IrExprKind::Closure { captures, .. } | IrExprKind::GenericClosure { captures } => {
                let env = Sym::Env(expr.span);
                self.made.entry(env.clone()).or_default().insert(self.path.clone());
                self.hold(env.clone(), captures.iter().map(|c| Sym::Local(c.clone())).collect());
                if let IrExprKind::Closure { item, type_args, .. } = &expr.kind {
                    let closure = key(item, type_args);
                    let literal = self.by_key.get(&closure).map(|&index| &self.all[index]);
                    if let (Some(summary), Some(literal)) = (self.summaries.get(&closure).cloned(), literal) {
                        let env = literal.env.as_deref().unwrap_or_default();
                        let why = |sym| Why::Captured { closure: closure.clone(), sym };
                        for index in summary.captured_escapes {
                            let local = Sym::Local(captures[index].clone());
                            self.sink(&Set::from([local]), why(Sym::Local(env[index].name.clone())), expr.span);
                        }
                        for index in summary.upvalue_escapes {
                            let value = self.holding(&Sym::Local(captures[index].clone()));
                            self.sink(&value, why(Sym::Upvalue(env[index].name.clone())), expr.span);
                        }
                        for index in summary.upvalue_pointee_escapes {
                            let pointee = self.load(&self.holding(&Sym::Local(captures[index].clone())));
                            let upvalue = Box::new(Sym::Upvalue(env[index].name.clone()));
                            self.sink(&pointee, why(Sym::Pointee(upvalue)), expr.span);
                        }
                    }
                }
                Set::from([env])
            }
            IrExprKind::Instantiate { closure, .. } => self.eval(closure),
            IrExprKind::Method { receiver, item, type_args } => {
                let held = self.method_receiver(receiver, &key(item, type_args));
                held
            }
            IrExprKind::Tuple(elems) | IrExprKind::Variant { args: elems, .. } => {
                self.eval_all(elems).into_iter().flatten().collect()
            }
            IrExprKind::StructLiteral { members, .. } => {
                members.iter().flat_map(|(_, v)| self.eval(v)).collect()
            }
            IrExprKind::Unary { operand, .. } | IrExprKind::Convert(operand) => {
                self.eval(operand);
                Set::new()
            }
            IrExprKind::Binary { lhs, rhs, .. } => {
                self.eval(lhs);
                self.eval(rhs);
                Set::new()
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
            IrExprKind::Assign { target, value, .. } => {
                let held = self.eval(value);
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
                    return sets.iter().flat_map(|s| self.deep(s)).collect();
                }
                Some(key(item, type_args))
            }
            IrExprKind::Method { receiver, item, type_args } => {
                let method = key(item, type_args);
                passed.push(self.method_receiver(receiver, &method));
                Some(method)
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
                match (is_static(&args[0]), self.root(&args[0])) {
                    (true, Some(root)) if !self.captured.contains(&root) => self.add(&root, value),
                    _ => self.sink(&value, Why::Stored(Store::Element), expr.span),
                }
                let _ = array;
                Set::new()
            }
            ArrayPush => {
                self.eval(&args[0]);
                let value = self.eval(&args[1]);
                self.sink(&value, Why::Stored(Store::Appended), expr.span);
                value
            }
            ArrayReserve => {
                self.eval_all(args);
                Set::new()
            }
            ArrayElementPtr => {
                if is_static(&args[0]) {
                    if let Some(root) = self.root(&args[0]) {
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
                    if let Some(root) = self.root(&args[0]) {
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
                self.sink(&elements, Why::Stored(Store::Copied), expr.span);
                Set::new()
            }
            ArrayLength | ArrayUtf8 | StringLength | StringData | StringByteAt | StringSlice { .. }
            | BitCast | FloatMath(_) | SourceLocation | ToCString | FromCString | CopyBytes => {
                self.eval_all(args);
                Set::new()
            }
            // Formatting reads what it is given and keeps nothing.
            FormatBegin | FormatPrint | FormatTake | FormatText | FormatQuoted | FormatScalar | FormatEnter
            | FormatLeave | FormatLabel | FormatReference | Format(_) | FormatRadix(_) | FormatFixed { .. } | Pad { .. } => {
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
            ..Summary::default()
        };

        // A symbol reached from a variable declared outside the loop that made it cannot live
        // in the frame: the frame slot is shared by every iteration.
        let mut outlived: BTreeMap<Sym, Reason> = BTreeMap::new();
        let mut holders: Vec<&String> = self.declared.keys().collect();
        // The reason names the first holder, preferably a variable of the program over a temporary.
        holders.sort_by_key(|name| (name.contains('.'), name.as_str()));
        for name in holders {
            let declared = &self.declared[name];
            for sym in self.deep(&self.holding(&Sym::Local(name.clone()))) {
                let made: HashSet<Vec<u32>> = match &sym {
                    Sym::Local(local) => self.declared.get(local).cloned().unwrap_or_default(),
                    Sym::Env(_) | Sym::Backing(_) | Sym::Result(_) => self.made.get(&sym).cloned().unwrap_or_default(),
                    Sym::Param(_) | Sym::Upvalue(_) | Sym::Pointee(_) => continue,
                };
                let unsafe_ = made.iter().any(|at| declared.iter().any(|holder| !holder.starts_with(at)));
                if unsafe_ {
                    outlived.entry(sym).or_insert(Reason { why: Why::Outlives(name.clone()), at: None });
                }
            }
        }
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
        Result_ { summary, escapes: result, escaped: self.escaped.clone(), returned: self.returned.clone(), candidates }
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
