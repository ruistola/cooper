//! Specialization of functions on the function values they are passed.
//!
//! Escape analysis cannot see into a call through a function value, so everything such a call
//! passes escapes, and `#noalloc` must assume that the call allocates. Where the function value
//! is known when compiling, the call can be made direct instead:
//!
//! * A call through a variable that holds one known function value makes it direct: a named
//!   function is called by name, and a function literal's lifted function is called with the
//!   environment the variable holds (`Instantiate`). Such a variable is bound once, to a function
//!   literal, a named function, or a parameter of the kind below, and is never assigned again,
//!   has no address taken, and is not captured, since a closure could assign it.
//! * A call of a function that passes known function values for parameters it calls through, or
//!   passes on to other calls, and never assigns, calls a copy of the function specialized on
//!   them, whose parameters are then such variables. There is one copy per function and set of
//!   known values, as for the instances of a generic function.
//!
//! A specialized copy still takes the function value as its argument, for the environment.
//! Functions nothing reaches any longer are dropped.

use std::collections::{HashMap, HashSet, VecDeque};

use cooper_frontend::ast::AssignOp;
use cooper_frontend::resolve::Callable;
use cooper_frontend::types::Type;

use crate::escape::key;
use crate::{rename, visit_exprs_mut, Function, IrExpr, IrExprKind, IrStmt, IrStmtKind};

/// A function value known when compiling.
#[derive(Debug, Clone)]
enum Known {
    /// A named function, called directly.
    Func { item: Callable, type_args: Vec<Type> },
    /// A lifted function literal, called with the environment of the value that holds it.
    Literal { item: Callable, type_args: Vec<Type> },
}

impl Known {
    fn key(&self) -> String {
        match self {
            Known::Func { item, type_args } => format!("F{}", key(item, type_args)),
            Known::Literal { item, type_args } => format!("L{}", key(item, type_args)),
        }
    }
}

/// Specialize the monomorphized program `functions` on known function values, keeping what the
/// functions `roots` (without type arguments) reach.
pub(crate) fn specialize(mut functions: Vec<Function>, roots: &[Callable]) -> Vec<Function> {
    functions.iter_mut().for_each(rename::distinguish);
    let templates: HashMap<String, Function> =
        functions.iter().map(|f| (key(&f.item, &f.type_args), f.clone())).collect();
    let mut pass = Specializer { templates: &templates, eligible: HashMap::new(), copies: HashMap::new(), queue: VecDeque::new() };
    let mut done = Vec::new();
    for mut function in functions {
        pass.rewrite(&mut function, HashMap::new());
        done.push(function);
    }
    while let Some((mut function, known)) = pass.queue.pop_front() {
        pass.rewrite(&mut function, known);
        done.push(function);
    }
    reachable(done, roots)
}

struct Specializer<'a> {
    /// The functions as they were before specializing, by [`key`].
    templates: &'a HashMap<String, Function>,
    /// Per function, by [`key`], which of its parameters (receiver excluded) it can be specialized on.
    eligible: HashMap<String, Vec<bool>>,
    /// The specialized copies made, by function and the values they are specialized on.
    copies: HashMap<String, Callable>,
    /// The copies to rewrite in turn, with the values of their parameters.
    queue: VecDeque<(Function, HashMap<String, Known>)>,
}

impl Specializer<'_> {
    /// Make the calls of `function` through known function values direct, and its calls passing
    /// them call specialized copies, given the values of its parameters that are known.
    fn rewrite(&mut self, function: &mut Function, params: HashMap<String, Known>) {
        let uses = Uses::of(&function.body);
        let mut known = params;
        for (name, init) in &uses.inits {
            if let Some(value) = self.value(init, &known) {
                if uses.stable(name) {
                    known.insert(name.clone(), value);
                }
            }
        }
        visit_exprs_mut(&mut function.body, &mut |expr| {
            let IrExprKind::Call { callee, args } = &mut expr.kind else { return };
            match &mut callee.kind {
                IrExprKind::Var(name) => match known.get(name) {
                    Some(Known::Func { item, type_args }) => {
                        callee.kind = IrExprKind::FuncRef { item: item.clone(), type_args: type_args.clone() };
                    }
                    Some(Known::Literal { item, type_args }) => {
                        let closure = Box::new((**callee).clone());
                        callee.kind = IrExprKind::Instantiate { closure, item: item.clone(), type_args: type_args.clone() };
                    }
                    None => {}
                },
                IrExprKind::FuncRef { item, type_args } | IrExprKind::Method { item, type_args, .. } => {
                    if let Some(copy) = self.copy(item, type_args, args, &known) {
                        *item = copy;
                    }
                }
                _ => {}
            }
        });
    }

    /// The function value `expr` is, if it is known.
    fn value(&self, expr: &IrExpr, known: &HashMap<String, Known>) -> Option<Known> {
        match &expr.kind {
            IrExprKind::Closure { item, type_args, .. } | IrExprKind::Instantiate { item, type_args, .. } => {
                Some(Known::Literal { item: item.clone(), type_args: type_args.clone() })
            }
            IrExprKind::FuncRef { item, type_args } => {
                let target = self.templates.get(&key(item, type_args))?;
                (target.receiver.is_none() && target.env.is_none())
                    .then(|| Known::Func { item: item.clone(), type_args: type_args.clone() })
            }
            IrExprKind::Var(name) => known.get(name).cloned(),
            _ => None,
        }
    }

    /// The copy of the function `item` at `type_args` specialized on the known values among
    /// `args`, made if it is new, unless it takes none it can be specialized on.
    fn copy(&mut self, item: &Callable, type_args: &[Type], args: &[IrExpr], known: &HashMap<String, Known>) -> Option<Callable> {
        let callee = key(item, type_args);
        let template = self.templates.get(&callee)?;
        let eligible = self.eligible.entry(callee.clone()).or_insert_with(|| eligible(template)).clone();
        let values: Vec<(usize, Known)> = args
            .iter()
            .enumerate()
            .filter(|(index, _)| eligible.get(*index).copied().unwrap_or(false))
            .filter_map(|(index, arg)| self.value(arg, known).map(|value| (index, value)))
            .collect();
        if values.is_empty() {
            return None;
        }
        let specialization = values.iter().fold(callee, |key, (index, value)| format!("{key}|{index}={}", value.key()));
        if let Some(copy) = self.copies.get(&specialization) {
            return Some(copy.clone());
        }
        let copy = Callable::Specialized { base: Box::new(item.clone()), index: self.copies.len() as u32 };
        self.copies.insert(specialization, copy.clone());
        let mut function = template.clone();
        function.item = copy.clone();
        let params = values.into_iter().map(|(index, value)| (function.params[index].name.clone(), value)).collect();
        self.queue.push_back((function, params));
        Some(copy)
    }
}

/// Which parameters of `function`, receiver excluded, a copy of it can be specialized on: those of
/// function type that it calls through or passes on to a call, and whose value stays the one passed.
fn eligible(function: &Function) -> Vec<bool> {
    let uses = Uses::of(&function.body);
    function
        .params
        .iter()
        .map(|param| {
            matches!(param.ty, Type::Func { .. })
                && uses.stable(&param.name)
                && (uses.called.contains(&param.name) || uses.forwarded.contains(&param.name))
        })
        .collect()
}

/// How a function body uses its variables, which [`rename::distinguish`] has named apart.
#[derive(Default)]
struct Uses {
    /// The value each variable is bound to where it is declared: its initializer, or for a nested
    /// function, the closure assigned to it in the next statement.
    inits: Vec<(String, IrExpr)>,
    /// How many times each variable is assigned, the assignment of a nested function included.
    assigned: HashMap<String, usize>,
    /// The nested functions' variables, assigned once, right after their declaration.
    nested: HashSet<String>,
    /// The variables whose address is taken, or that a closure captures.
    exposed: HashSet<String>,
    called: HashSet<String>,
    forwarded: HashSet<String>,
}

impl Uses {
    fn of(body: &[IrStmt]) -> Uses {
        let mut uses = Uses::default();
        uses.statements(body);
        // The IR has only a mutable visitor.
        visit_exprs_mut(&mut body.to_vec(), &mut |expr| match &expr.kind {
            IrExprKind::Block { stmts, .. } => uses.statements(stmts),
            IrExprKind::Let { name, value } => uses.inits.push((name.clone(), (**value).clone())),
            IrExprKind::Assign { target, .. } => uses.assign(target),
            IrExprKind::AddressOf(place) => {
                if let IrExprKind::Var(name) = &place.kind {
                    uses.exposed.insert(name.clone());
                }
            }
            IrExprKind::Closure { captures, .. } | IrExprKind::GenericClosure { captures, .. } => {
                uses.exposed.extend(captures.iter().cloned());
            }
            IrExprKind::Call { callee, args } => {
                if let IrExprKind::Var(name) = &callee.kind {
                    uses.called.insert(name.clone());
                }
                for arg in args {
                    if let IrExprKind::Var(name) = &arg.kind {
                        uses.forwarded.insert(name.clone());
                    }
                }
            }
            _ => {}
        });
        uses
    }

    /// Whether the variable `name` keeps the value it is bound to.
    fn stable(&self, name: &str) -> bool {
        let assigned = self.assigned.get(name).copied().unwrap_or(0);
        !self.exposed.contains(name) && assigned == usize::from(self.nested.contains(name))
    }

    fn assign(&mut self, target: &IrExpr) {
        match &target.kind {
            IrExprKind::Var(name) => *self.assigned.entry(name.clone()).or_default() += 1,
            IrExprKind::Tuple(targets) => targets.iter().for_each(|t| self.assign(t)),
            _ => {}
        }
    }

    /// Record the declarations in `stmts` and the statement lists nested in them, but not those in
    /// expressions, which the caller finds.
    fn statements(&mut self, stmts: &[IrStmt]) {
        for (index, stmt) in stmts.iter().enumerate() {
            match &stmt.kind {
                IrStmtKind::Var { name, init: Some(init), .. } => self.inits.push((name.clone(), init.clone())),
                IrStmtKind::Var { name, init: None, .. } => {
                    let next = stmts.get(index + 1).map(|s| &s.kind);
                    if let Some(IrStmtKind::Expr(IrExpr { kind: IrExprKind::Assign { op: AssignOp::Assign, target, value }, .. })) = next {
                        if matches!(&target.kind, IrExprKind::Var(assigned) if assigned == name) {
                            self.inits.push((name.clone(), (**value).clone()));
                            self.nested.insert(name.clone());
                        }
                    }
                }
                IrStmtKind::While { body, .. } | IrStmtKind::ForRange { body, .. } | IrStmtKind::ForEach { body, .. } => {
                    self.statements(body)
                }
                IrStmtKind::Block(body) | IrStmtKind::Match { actions: body, .. } => self.statements(body),
                IrStmtKind::Expr(_) | IrStmtKind::Return(_) | IrStmtKind::Break | IrStmtKind::Continue => {}
            }
        }
    }
}

/// The functions `roots` reach, by the references their bodies make.
fn reachable(functions: Vec<Function>, roots: &[Callable]) -> Vec<Function> {
    let by_key: HashMap<String, usize> = functions.iter().enumerate().map(|(i, f)| (key(&f.item, &f.type_args), i)).collect();
    let mut reached: HashSet<usize> = HashSet::new();
    let mut pending: Vec<usize> = roots.iter().filter_map(|root| by_key.get(&key(root, &[])).copied()).collect();
    while let Some(index) = pending.pop() {
        if !reached.insert(index) {
            continue;
        }
        visit_exprs_mut(&mut functions[index].body.clone(), &mut |expr| match &expr.kind {
            IrExprKind::FuncRef { item, type_args }
            | IrExprKind::Closure { item, type_args, .. }
            | IrExprKind::Instantiate { item, type_args, .. }
            | IrExprKind::Method { item, type_args, .. } => pending.extend(by_key.get(&key(item, type_args))),
            _ => {}
        });
    }
    functions.into_iter().enumerate().filter(|(index, _)| reached.contains(index)).map(|(_, f)| f).collect()
}
