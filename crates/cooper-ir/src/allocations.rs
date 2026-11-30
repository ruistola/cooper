//! The allocation report: every place a program allocates on the heap, and why.
//!
//! A variable, a closure's environment, or an array literal's storage is on the heap when
//! escape analysis (`escape.rs`) finds it may outlive its frame, and the report gives the
//! first reason the analysis found, following it through the variables, closures, and
//! callees it passes through. The other sites are operations the backend always implements
//! with a heap allocation: growing an array, building a string, binding a method to a copy
//! of its receiver.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

use cooper_frontend::ast::{AssignOp, BinaryOp};
use cooper_frontend::diag::{line_col, Span};
use cooper_frontend::resolve::Callable;
use cooper_frontend::types::Type;
use cooper_frontend::Project;

use crate::escape::{key, Reason, Store, Sym, Why};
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
    let mut threads = HashSet::new();
    for function in &program.functions {
        let mut body = function.body.clone();
        visit_exprs_mut(&mut body, &mut |expr| {
            if let IrExprKind::Intrinsic { op: Intrinsic::Spawn, args } = &expr.kind {
                threads.insert((function.file.clone(), args[0].span));
            }
        });
    }
    let report = Report {
        functions: program.functions.iter().map(|f| (key(&f.item, &f.type_args), f)).collect(),
        sources: project.modules.iter().flat_map(|m| &m.files).map(|f| (f.name.as_str(), f.source.as_str())).collect(),
        value_receivers: program
            .functions
            .iter()
            .filter(|f| f.receiver.as_ref().is_some_and(|r| !matches!(r.ty, Type::Pointer(_))))
            .map(|f| key(&f.item, &f.type_args))
            .collect(),
        threads,
    };
    let mut found = BTreeSet::new();
    for function in &program.functions {
        report.function(function, &mut found);
    }
    found.into_iter().collect()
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

impl Report<'_> {
    fn function(&self, function: &Function, found: &mut BTreeSet<Allocation>) {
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
        visit_exprs_mut(&mut body, &mut |expr| {
            let span = expr.span;
            let always = |what: &str| Some((span, what.to_string()));
            let site = match &expr.kind {
                IrExprKind::Closure { captures, .. } | IrExprKind::GenericClosure { captures }
                    if !captures.is_empty()
                        && !escapes.stack_envs.contains(&span)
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
                        && !escapes.stack_arrays.contains(&span) =>
                {
                    let message = format!("the array literal is on the heap: {}", self.clause(function, &Sym::Backing(span), file, 0));
                    Some((span, message))
                }
                IrExprKind::Method { item, type_args, .. } if self.value_receivers.contains(&key(item, type_args)) => {
                    methods.push((span, callable(item)));
                    None
                }
                IrExprKind::Call { callee, .. } => {
                    called.insert(callee.span);
                    None
                }
                IrExprKind::Binary { op: BinaryOp::Add, lhs, .. } if is_string(&lhs.ty) => {
                    always("string concatenation allocates the result")
                }
                IrExprKind::Assign { op: AssignOp::Add, target, .. } if is_string(&target.ty) => {
                    always("string concatenation allocates the result")
                }
                IrExprKind::Convert(operand) if is_string(&expr.ty) && !matches!(&operand.ty, Type::Primitive(name) if name == "bool") => {
                    always("conversion to `string` allocates the text")
                }
                IrExprKind::Intrinsic { op, .. } => match op {
                    Intrinsic::Spawn => always("`thread` copies the call's function and arguments to the heap"),
                    Intrinsic::ArrayPush => always("`push` allocates when the array grows"),
                    Intrinsic::ArrayReserve => always("`reserve` allocates when the array grows"),
                    Intrinsic::ArrayCopy => always("`copy` allocates the new array"),
                    Intrinsic::ArrayUtf8 => always("`utf8` allocates the string"),
                    Intrinsic::ToCString => always("`CString(s)` allocates the C string"),
                    Intrinsic::FromCString => always("`string(c)` allocates the string"),
                    Intrinsic::CopyBytes => always("`copyBytes` allocates the array"),
                    Intrinsic::FormatTake => always("conversion to `string` allocates the text"),
                    Intrinsic::FormatRadix(_) | Intrinsic::FormatFixed { .. } | Intrinsic::Pad { .. } => {
                        always("formatting allocates the text")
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
        for (span, message) in sites {
            let (line, column) = line_col(self.sources.get(file.as_str()).copied().unwrap_or(""), span.start);
            found.insert(Allocation { file: file.clone(), line, column, message });
        }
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
            Sym::Env(_) | Sym::Backing(_) => "it".to_string(),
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
            Why::Stored(Store::Copied) => format!("is copied into a new array{at}"),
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
                    _ => "storage".to_string(),
                };
                format!("is held in {holder}, and {}", self.clause(function, by, file, depth + 1))
            }
            Why::Outlives(holder) => {
                format!("can be reached from {}, which is declared outside the loop that makes it", local(holder))
            }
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
    }
}

fn is_string(ty: &Type) -> bool {
    matches!(ty, Type::Primitive(name) if name == "string")
}
