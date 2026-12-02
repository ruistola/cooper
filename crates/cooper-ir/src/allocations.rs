//! The allocation report: every place a program allocates on the heap, and why.
//!
//! A variable, a closure's environment, an array literal's storage, a grown array, or a built
//! string is on the heap when escape analysis (`escape.rs`) places it neither in the frame
//! nor on the local stack, and the report gives the first reason the analysis found,
//! following it through the variables, closures, and callees it passes through. What a
//! function returns is reported at the calls that put it on the heap. The other sites always
//! allocate on the heap: binding a method to a copy of its receiver, the C string
//! conversions, and `thread`.
//!
//! The same sites check the `#local` and `#noalloc` directives: a `#local` variable must not be
//! on the heap, and a `#noalloc` function must have no site and call no function that has one,
//! nor a function value.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

use cooper_frontend::ast::{AssignOp, BinaryOp, Contracts};
use cooper_frontend::diag::{line_col, Span};
use cooper_frontend::resolve::Callable;
use cooper_frontend::types::Type;
use cooper_frontend::{CheckedProject, Diagnostic, Project};

use crate::escape::{key, Destination, Reason, Site, Storage, Store, Sym, Why};
use crate::{visit_exprs_mut, Function, Intrinsic, IrExprKind, Program};

/// A heap allocation site: where it is, and what allocates there and why.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Allocation {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl fmt::Display for Allocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}: {}", self.file, self.line, self.column, self.message)
    }
}

/// The heap allocation sites of `program`, by position. `project` is the one the program was
/// built from, with the standard library modules it uses.
pub fn allocations(program: &Program, project: &Project) -> Vec<Allocation> {
    let report = Report::new(program, project);
    let mut found = BTreeSet::new();
    for function in &program.functions {
        for (span, message) in report.sites(function) {
            let (line, column) = line_col(report.sources.get(function.file.as_str()).copied().unwrap_or(""), span.start);
            found.insert(Allocation { file: function.file.clone(), line, column, message });
        }
    }
    found.into_iter().collect()
}

/// The `#local` and `#noalloc` assertions of `checked` that `program`, lowered from it, breaks, as
/// diagnostics at their directives. `project` is the one `checked` was checked from. A function
/// `program` does not compile is not checked.
pub fn contracts(program: &Program, checked: &CheckedProject, project: &Project) -> Vec<Diagnostic> {
    let contracts: HashMap<&str, &Contracts> = checked
        .files
        .iter()
        .filter(|f| !f.contracts.local.is_empty() || !f.contracts.noalloc.is_empty())
        .map(|f| (f.name.as_str(), &f.contracts))
        .collect();
    if contracts.is_empty() {
        return Vec::new();
    }
    let report = Report::new(program, project);
    let causes = report.causes(program);
    // One diagnostic per directive, though a generic function is compiled once per instance.
    let mut broken: BTreeMap<(&str, Span), String> = BTreeMap::new();
    for function in &program.functions {
        let file = function.file.as_str();
        let Some(contracts) = contracts.get(file) else { continue };
        let escapes = &function.escapes;
        for contract in &contracts.local {
            for (name, _) in escapes.declarations.iter().filter(|(_, span)| **span == contract.binding) {
                let clause = report.clause(function, &Sym::Local(name.clone()), file, 0);
                broken.entry((file, contract.directive)).or_insert(format!("{} is on the heap: {clause}", local(name)));
            }
            let Some(init) = contract.init else { continue };
            for (sym, storage, what) in [
                (Sym::Env(init), Storage::Env(init), "the function literal's environment"),
                (Sym::Backing(init), Storage::Backing(init), "the array literal"),
            ] {
                if escapes.reasons.contains_key(&sym) && !escapes.placements.contains_key(&storage) {
                    let clause = report.clause(function, &sym, file, 0);
                    broken.entry((file, contract.directive)).or_insert(format!("{what} is on the heap: {clause}"));
                }
            }
        }
        for contract in contracts.noalloc.iter().filter(|c| c.function == function.span) {
            let key = key(&function.item, &function.type_args);
            if causes.contains_key(&key) {
                let message = format!("{} allocates: {}", callable(&function.item), report.cause(&causes, &key, file, 0));
                broken.entry((file, contract.directive)).or_insert(message);
            }
        }
    }
    broken.into_iter().map(|((file, span), message)| Diagnostic::error(span, message).in_file(file)).collect()
}

/// Why a function allocates: the first of its own sites, or a call of a function that
/// allocates or of a function value, which may.
enum Cause {
    Site(Span, String),
    Calls { callee: String, at: Span },
    Unknown(Span),
}

struct Report<'a> {
    functions: HashMap<String, &'a Function>,
    sources: HashMap<&'a str, &'a str>,
    /// The methods (by `key`) whose receiver is a value, which binding copies.
    value_receivers: HashSet<String>,
    /// The closures (by file and span) a `thread` runs.
    threads: HashSet<(String, Span)>,
}

/// Past this many steps, the chain of reasons is cut short.
const DEPTH: usize = 8;

impl<'a> Report<'a> {
    fn new(program: &'a Program, project: &'a Project) -> Self {
        let mut threads = HashSet::new();
        for function in &program.functions {
            let mut body = function.body.clone();
            visit_exprs_mut(&mut body, &mut |expr| {
                if let IrExprKind::Intrinsic { op: Intrinsic::Spawn, args } = &expr.kind {
                    threads.insert((function.file.clone(), args[0].span));
                }
            });
        }
        Report {
            functions: program.functions.iter().map(|f| (key(&f.item, &f.type_args), f)).collect(),
            sources: project.modules.iter().flat_map(|m| &m.files).map(|f| (f.name.as_str(), f.source.as_str())).collect(),
            value_receivers: program
                .functions
                .iter()
                .filter(|f| f.receiver.as_ref().is_some_and(|r| !matches!(r.ty, Type::Pointer(_))))
                .map(|f| key(&f.item, &f.type_args))
                .collect(),
            threads,
        }
    }

    /// Why each function of `program` that allocates does, by [`key`]. Each cause refers only to
    /// causes found before it, so following them ends.
    fn causes(&self, program: &Program) -> HashMap<String, Cause> {
        let mut causes = HashMap::new();
        let mut calls = Vec::new();
        for function in &program.functions {
            let key = key(&function.item, &function.type_args);
            match self.sites(function).into_iter().min_by_key(|(span, _)| span.start) {
                Some((span, message)) => {
                    causes.insert(key, Cause::Site(span, message));
                }
                None => calls.push((key, self.calls(function))),
            }
        }
        loop {
            let mut found = Vec::new();
            for (caller, calls) in calls.iter().filter(|(caller, _)| !causes.contains_key(caller)) {
                let cause = calls.iter().find_map(|(at, callee)| match callee {
                    None => Some(Cause::Unknown(*at)),
                    Some(callee) if causes.contains_key(callee) => Some(Cause::Calls { callee: callee.clone(), at: *at }),
                    Some(_) => None,
                });
                found.extend(cause.map(|cause| (caller.clone(), cause)));
            }
            if found.is_empty() {
                return causes;
            }
            causes.extend(found);
        }
    }

    /// The calls `function` makes, in source order, by the [`key`] of the callee, or `None` for a
    /// call of a function value. C functions are left out, as they do not allocate on the heap.
    fn calls(&self, function: &Function) -> Vec<(Span, Option<String>)> {
        let mut calls = Vec::new();
        let mut body = function.body.clone();
        visit_exprs_mut(&mut body, &mut |expr| {
            let IrExprKind::Call { callee, .. } = &expr.kind else { return };
            let callee_key = match &callee.kind {
                IrExprKind::FuncRef { item: Callable::Extern { .. }, .. } => return,
                IrExprKind::FuncRef { item, type_args }
                | IrExprKind::Method { item, type_args, .. }
                | IrExprKind::Instantiate { item, type_args, .. } => Some(key(item, type_args)),
                _ => None,
            };
            calls.push((callee.span, callee_key.filter(|k| self.functions.contains_key(k))));
        });
        calls.sort_by_key(|(span, _)| span.start);
        calls
    }

    /// Why the function `key` allocates, as a clause, with positions relative to `file`. Past the
    /// first step, the clause continues one about the call that leads there.
    fn cause(&self, causes: &HashMap<String, Cause>, key: &str, file: &str, depth: usize) -> String {
        let function = self.functions[key];
        let locate = |span: Span| self.locate(&function.file, span, file);
        if depth == DEPTH {
            return "(the chain of reasons continues)".to_string();
        }
        let (calls, site) = if depth == 0 { ("it calls", "") } else { ("which calls", "where ") };
        match &causes[key] {
            Cause::Site(span, message) => format!("{site}{message} ({})", locate(*span)),
            Cause::Calls { callee, at } => format!(
                "{calls} {} ({}), {}",
                callable(&self.functions[callee].item),
                locate(*at),
                self.cause(causes, callee, file, depth + 1)
            ),
            Cause::Unknown(at) => format!("{calls} a function value ({}), which may allocate", locate(*at)),
        }
    }

    /// Where `function` allocates, and what allocates there and why.
    fn sites(&self, function: &Function) -> Vec<(Span, String)> {
        let escapes = &function.escapes;
        let file = &function.file;
        let mut sites: Vec<(Span, String)> = Vec::new();
        for name in &escapes.heap_locals {
            // A thread's arguments are reported with the `thread` that copies them.
            if name.starts_with("thread.") {
                continue;
            }
            let sym = Sym::Local(name.clone());
            let message = format!("{} is on the heap: {}", local(name), self.clause(function, &sym, file, 0));
            sites.push((escapes.declarations[name], message));
        }
        // The IR has only a mutable visitor.
        let mut body = function.body.clone();
        let mut called = HashSet::new();
        let mut methods = Vec::new();
        let mut values = Vec::new();
        let forwards = |span: Span| matches!(&escapes.destination, Some(Destination { site: Site::Call(at), .. }) if *at == span);
        let placed = |storage: Storage| escapes.placements.contains_key(&storage);
        visit_exprs_mut(&mut body, &mut |expr| {
            let span = expr.span;
            let always = |what: &str| Some((span, what.to_string()));
            // What an operation builds, unless it is on the local stack, with why it is not.
            let built = |what: &str| {
                if placed(Storage::Built(span)) {
                    return None;
                }
                let sym = Sym::Built(span);
                let message = match escapes.reasons.contains_key(&sym) {
                    true => format!("{what}: {}", self.clause(function, &sym, file, 0)),
                    false => what.to_string(),
                };
                Some((span, message))
            };
            let site = match &expr.kind {
                IrExprKind::Closure { captures, .. } | IrExprKind::GenericClosure { captures, .. }
                    if !captures.is_empty()
                        && !escapes.stack_envs.contains(&span)
                        && !placed(Storage::Env(span))
                        && !self.threads.contains(&(file.clone(), span)) =>
                {
                    let message = format!(
                        "the environment of the function literal is on the heap: {}",
                        self.clause(function, &Sym::Env(span), file, 0)
                    );
                    Some((span, message))
                }
                IrExprKind::Intrinsic { op: Intrinsic::ArrayLiteral, args }
                    if !args.is_empty()
                        && matches!(&expr.ty, Type::Array(elem) if !matches!(**elem, Type::Unit))
                        && !escapes.stack_arrays.contains(&span)
                        && !placed(Storage::Backing(span)) =>
                {
                    let message = format!("the array literal is on the heap: {}", self.clause(function, &Sym::Backing(span), file, 0));
                    Some((span, message))
                }
                IrExprKind::Method { item, type_args, .. } if self.value_receivers.contains(&key(item, type_args)) => {
                    methods.push((span, callable(item)));
                    values.extend(self.builds_result(&key(item, type_args)).map(|(name, ..)| (span, name)));
                    None
                }
                IrExprKind::FuncRef { item, type_args } | IrExprKind::Method { item, type_args, .. } => {
                    values.extend(self.builds_result(&key(item, type_args)).map(|(name, ..)| (span, name)));
                    None
                }
                IrExprKind::Call { callee, .. } => {
                    called.insert(callee.span);
                    let result = callee_key(callee).and_then(|key| self.builds_result(&key));
                    match result {
                        Some((name, destination, local))
                            if (destination && !escapes.stack_results.contains(&span) && !forwards(span))
                                || (local && !placed(Storage::Result(span))) =>
                        {
                            let clause = self.clause(function, &Sym::Result(span), file, 0);
                            Some((span, format!("the result of {name} is on the heap: {clause}")))
                        }
                        _ => None,
                    }
                }
                IrExprKind::Binary { op: BinaryOp::Add, lhs, .. } if is_string(&lhs.ty) => {
                    built("string concatenation allocates the result")
                }
                IrExprKind::Assign { op: AssignOp::Add, target, .. } if is_string(&target.ty) => {
                    built("string concatenation allocates the result")
                }
                IrExprKind::Convert(operand) if is_string(&expr.ty) && !matches!(&operand.ty, Type::Primitive(name) if name == "bool") => {
                    built("conversion to `string` allocates the text")
                }
                IrExprKind::Intrinsic { op, .. } => match op {
                    Intrinsic::Spawn => always("`thread` copies the call's function and arguments to the heap"),
                    Intrinsic::ArrayPush => built("`push` allocates when the array grows"),
                    Intrinsic::ArrayReserve => built("`reserve` allocates when the array grows"),
                    Intrinsic::ArrayPushString => built("`pushString` allocates when the array grows"),
                    Intrinsic::ArrayCopy => built("`copy` allocates the new array"),
                    Intrinsic::ArrayUtf8 => built("`utf8` allocates the string"),
                    Intrinsic::ToCString => always("`CString(s)` allocates the C string"),
                    Intrinsic::FromCString => always("`string(c)` allocates the string"),
                    Intrinsic::CopyBytes => built("`copyBytes` allocates the array"),
                    Intrinsic::FormatTake => built("conversion to `string` allocates the text"),
                    Intrinsic::FormatRadix(_) | Intrinsic::FormatFixed { .. } | Intrinsic::Pad { .. } => {
                        built("formatting allocates the text")
                    }
                    _ => None,
                },
                _ => None,
            };
            sites.extend(site);
        });
        for (span, method) in methods {
            if !called.contains(&span) {
                sites.push((span, format!("binding {method} to a value copies the receiver to the heap")));
            }
        }
        for (span, name) in values {
            if !called.contains(&span) {
                sites.push((span, format!("a call of {name} through a function value allocates its result on the heap")));
            }
        }
        sites
    }

    /// The name of the function `key` if it builds what it returns where its caller asks: whether
    /// in a destination the caller provides, and whether on the local stack when the caller passes `%local`.
    fn builds_result(&self, key: &str) -> Option<(String, bool, bool)> {
        let function = self.functions.get(key)?;
        let (destination, local) = (function.escapes.destination.is_some(), function.escapes.local_results);
        (destination || local).then(|| (callable(&function.item), destination, local))
    }

    /// Why `sym` of `function` escapes, as a clause naming it: the reason found, and the
    /// reasons it leads to. Positions are relative to `file`, the file being reported on.
    fn clause(&self, function: &Function, sym: &Sym, file: &str, depth: usize) -> String {
        let Some(reason) = function.escapes.reasons.get(sym) else {
            return "it escapes".to_string();
        };
        if let (Sym::Param(index), Why::Held(by @ Sym::Local(name))) = (sym, &reason.why) {
            // A parameter is held in its own variable, which says nothing new.
            if function.receiver.iter().chain(&function.params).nth(*index).is_some_and(|p| &p.name == name) {
                return self.clause(function, by, file, depth);
            }
        }
        let captured = matches!(reason.why, Why::Captured { sym: Sym::Local(_), .. } | Why::Held(Sym::Env(_)));
        let subject = match sym {
            // The report's line names the variable already.
            Sym::Local(_) if depth == 0 && captured => "it".to_string(),
            Sym::Local(name) if captured => local(name),
            Sym::Local(name) => address(name),
            Sym::Param(index) => parameter(function, *index),
            Sym::Upvalue(name) => format!("the value of {}", local(name)),
            Sym::Pointee(of) => match &**of {
                Sym::Param(index) => format!("what {} points to", parameter(function, *index)),
                Sym::Upvalue(name) => format!("what {} points to", local(name)),
                _ => "it".to_string(),
            },
            Sym::Env(_) | Sym::Backing(_) | Sym::Built(_) | Sym::Result(_) | Sym::Untracked => "it".to_string(),
        };
        format!("{subject} {}", self.predicate(function, reason, file, depth))
    }

    fn predicate(&self, function: &Function, reason: &Reason, file: &str, depth: usize) -> String {
        if depth == DEPTH {
            return "escapes (the chain of reasons continues)".to_string();
        }
        let locate = |span: Span| self.locate(&function.file, span, file);
        let at = reason.at.map(|span| format!(" at {}", locate(span))).unwrap_or_default();
        match &reason.why {
            Why::Returned => format!("is returned{at}"),
            Why::Stored(Store::Pointer) => format!("is stored through a pointer{at}"),
            Why::Stored(Store::Global) => format!("is stored in a module-level variable{at}"),
            Why::Stored(Store::Element) => format!("is stored in an array element{at}"),
            Why::Stored(Store::Appended) => format!("is appended to an array{at}"),
            Why::Stored(Store::Captured(name)) => format!("is stored in the captured variable {}{at}", local(name)),
            Why::Unknown => format!("is passed to a function value{at}, which may keep it"),
            Why::Thread => format!("is used by the thread started{at}"),
            Why::Kept { callee, sym } => match self.functions.get(callee) {
                Some(callee) => format!(
                    "is passed to {}{at}, where {}",
                    callable(&callee.item),
                    self.clause(callee, sym, file, depth + 1)
                ),
                None => format!("is passed to a function{at} that keeps it"),
            },
            Why::Captured { closure, sym } => {
                let what = match sym {
                    Sym::Upvalue(name) => format!("is reachable from {}, captured", local(name)),
                    Sym::Pointee(of) => match &**of {
                        Sym::Upvalue(name) => format!("is reachable from {}, captured", local(name)),
                        _ => "is captured".to_string(),
                    },
                    _ => "is captured".to_string(),
                };
                match self.functions.get(closure) {
                    Some(literal) => {
                        format!("{what} by the function literal{at}, where {}", self.clause(literal, sym, file, depth + 1))
                    }
                    None => format!("{what} by a function literal{at} that lets it escape"),
                }
            }
            Why::Held(Sym::Env(span)) if self.threads.contains(&(function.file.clone(), *span)) => {
                format!("is used by the thread started at {}", locate(*span))
            }
            Why::Held(by @ Sym::Env(span)) => match function.escapes.reasons.get(by) {
                Some(reason) => format!(
                    "is captured by the function literal at {}, which {}",
                    locate(*span),
                    self.predicate(function, reason, file, depth + 1)
                ),
                None => format!("is captured by the function literal at {}", locate(*span)),
            },
            Why::Held(by @ Sym::Backing(span)) => match function.escapes.reasons.get(by) {
                Some(reason) => format!(
                    "is an element of the array literal at {}, which {}",
                    locate(*span),
                    self.predicate(function, reason, file, depth + 1)
                ),
                None => format!("is an element of the array literal at {}", locate(*span)),
            },
            Why::Held(Sym::Local(name)) if name.starts_with("thread.") => {
                let started = function.escapes.declarations.get(name);
                let at = started.map(|span| format!(" at {}", locate(*span))).unwrap_or_default();
                format!("is passed to the thread started{at}")
            }
            Why::Held(by) => {
                let holder = match by {
                    Sym::Local(name) => local(name),
                    Sym::Result(span) => format!("the result of the call at {}", locate(*span)),
                    _ => "storage".to_string(),
                };
                format!("is held in {holder}, and {}", self.clause(function, by, file, depth + 1))
            }
            Why::Outlives(holder) => {
                format!("can be reached from {}, which is declared outside the loop that makes it", local(holder))
            }
            Why::Pass(at) => format!("is made in a pass of the loop at {} and outlives it", locate(*at)),
            Why::Reset(at) => format!(
                "outlives a pass of the loop at {}, which frees the local stack storage its passes make",
                locate(*at)
            ),
        }
    }

    /// `line:column` of `span` in `in_file`, with the file named when it is not `file`.
    fn locate(&self, in_file: &str, span: Span, file: &str) -> String {
        let (line, column) = line_col(self.sources.get(in_file).copied().unwrap_or(""), span.start);
        if in_file == file { format!("{line}:{column}") } else { format!("{in_file}:{line}:{column}") }
    }
}

/// The source name of a local, which an `is` test's variable, or a declaration of a name
/// declared before, has a suffix after.
fn source_name(name: &str) -> &str {
    name.split(['#', '\'']).next().unwrap_or(name)
}

fn parameter(function: &Function, index: usize) -> String {
    let param = function.receiver.iter().chain(&function.params).nth(index);
    param.map_or("the argument".to_string(), |p| format!("`{}`", p.name))
}

/// How the report names a variable: by its name, or what lowering made it for.
fn local(name: &str) -> String {
    if name.starts_with("thread.") {
        "a `thread` argument".to_string()
    } else if name.contains('.') {
        "a temporary".to_string()
    } else {
        format!("`{}`", source_name(name))
    }
}

fn address(name: &str) -> String {
    if name.contains('.') {
        "its address".to_string()
    } else {
        format!("`&{}`", source_name(name))
    }
}

fn callable(item: &Callable) -> String {
    match item {
        Callable::Func { module, name } if module == "main" => format!("`{name}`"),
        Callable::Func { module, name } => format!("`{module}.{name}`"),
        Callable::Method { receiver, name } => format!("`{}.{name}`", receiver.name),
        Callable::Closure { .. } => "a function literal".to_string(),
        Callable::Extern { name } => format!("`{name}`"),
        Callable::Formatter { .. } => "a formatter".to_string(),
        Callable::Initializer { name, .. } => format!("the initializer of `{name}`"),
        Callable::Specialized { base, .. } => callable(base),
    }
}

fn is_string(ty: &Type) -> bool {
    matches!(ty, Type::Primitive(name) if name == "string")
}

/// The [`key`] of the function a call calls directly, if it does.
fn callee_key(callee: &crate::IrExpr) -> Option<String> {
    match &callee.kind {
        IrExprKind::FuncRef { item, type_args } | IrExprKind::Method { item, type_args, .. } => Some(key(item, type_args)),
        _ => None,
    }
}
