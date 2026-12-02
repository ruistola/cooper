//! Give each local variable declaration of a function a name of its own.
//!
//! Lowering names a local by its source name, and the backend resolves a name through its
//! scopes, so variables of one name in different scopes are told apart only there. The
//! escape analysis keys variables by name, and would decide for all of them at once. This
//! renames every declaration after the first of a name to `name'n`, and its uses with it,
//! resolving them the way the backend's scopes do. A closure's captures name the enclosing
//! function's variables, and are renamed with them; the lifted closure binds them by
//! position, under its own names.

use std::collections::hash_map::Entry;
use std::collections::HashMap;

use crate::{Decision, Function, IrExpr, IrExprKind, IrStmt, IrStmtKind};

pub(crate) fn distinguish(function: &mut Function) {
    let mut renamer = Renamer { scopes: vec![HashMap::new()], count: HashMap::new() };
    for captured in function.env.iter_mut().flatten() {
        renamer.declare(&mut captured.name);
    }
    renamer.scopes.push(HashMap::new());
    for param in function.receiver.iter_mut().chain(&mut function.params) {
        renamer.declare(&mut param.name);
    }
    renamer.stmts(&mut function.body);
}

struct Renamer {
    scopes: Vec<HashMap<String, String>>,
    /// How many declarations of each source name there have been.
    count: HashMap<String, usize>,
}

impl Renamer {
    fn declare(&mut self, name: &mut String) {
        let count = self.count.entry(name.clone()).or_insert(0);
        let unique = if *count == 0 { name.clone() } else { format!("{name}'{count}") };
        *count += 1;
        self.scopes.last_mut().expect("a scope is open").insert(name.clone(), unique.clone());
        *name = unique;
    }

    fn resolve(&self, name: &mut String) {
        if let Some(unique) = self.scopes.iter().rev().find_map(|scope| scope.get(name.as_str())) {
            *name = unique.clone();
        }
    }

    fn scoped(&mut self, body: impl FnOnce(&mut Self)) {
        self.scopes.push(HashMap::new());
        body(self);
        self.scopes.pop();
    }

    fn stmts(&mut self, stmts: &mut [IrStmt]) {
        stmts.iter_mut().for_each(|stmt| self.stmt(stmt));
    }

    fn stmt(&mut self, stmt: &mut IrStmt) {
        match &mut stmt.kind {
            IrStmtKind::Var { name, init, .. } => {
                init.iter_mut().for_each(|init| self.expr(init));
                self.declare(name);
            }
            IrStmtKind::Expr(expr) => self.expr(expr),
            IrStmtKind::Return(value) => value.iter_mut().for_each(|value| self.expr(value)),
            IrStmtKind::While { cond, body, .. } => {
                self.expr(cond);
                self.scoped(|r| r.stmts(body));
            }
            IrStmtKind::ForRange { var, start, end, body, .. } => {
                self.expr(start);
                self.expr(end);
                self.scoped(|r| {
                    r.declare(var);
                    r.stmts(body);
                });
            }
            IrStmtKind::ForEach { array, index, elem, body } => {
                self.expr(array);
                self.scoped(|r| {
                    r.declare(&mut elem.name);
                    if let Some(index) = index {
                        r.declare(&mut index.name);
                    }
                    r.stmts(body);
                });
            }
            IrStmtKind::Block(stmts) => self.scoped(|r| r.stmts(stmts)),
            IrStmtKind::Break | IrStmtKind::Continue => {}
            IrStmtKind::Match { scrutinee, actions, tree } => {
                self.expr(scrutinee);
                self.matching(tree, actions, |r, action| r.stmt(action));
            }
        }
    }

    /// Each action of a `match` sees the bindings of the leaves that select it, one variable
    /// per name however many leaves bind it.
    fn matching<A>(&mut self, tree: &mut Decision, actions: &mut [A], mut action: impl FnMut(&mut Self, &mut A)) {
        let mut renamed: Vec<HashMap<String, String>> = Vec::new();
        for (index, body) in actions.iter_mut().enumerate() {
            let mut names = Vec::new();
            leaf_names(tree, index, &mut names);
            let mut map = HashMap::new();
            self.scoped(|r| {
                for name in names {
                    if let Entry::Vacant(entry) = map.entry(name) {
                        let mut unique = entry.key().clone();
                        r.declare(&mut unique);
                        entry.insert(unique);
                    }
                }
                action(r, body);
            });
            renamed.push(map);
        }
        rename_leaves(tree, &renamed);
    }

    fn expr(&mut self, expr: &mut IrExpr) {
        match &mut expr.kind {
            IrExprKind::Int(_)
            | IrExprKind::Float(_)
            | IrExprKind::Bool(_)
            | IrExprKind::Str(_)
            | IrExprKind::Nil
            | IrExprKind::Unit
            | IrExprKind::Unreachable
            | IrExprKind::Global { .. }
            | IrExprKind::FuncRef { .. } => {}
            IrExprKind::Var(name) => self.resolve(name),
            IrExprKind::Closure { captures, .. } | IrExprKind::GenericClosure { captures, .. } => {
                captures.iter_mut().for_each(|name| self.resolve(name));
            }
            IrExprKind::Instantiate { closure: operand, .. }
            | IrExprKind::Method { receiver: operand, .. }
            | IrExprKind::Unary { operand, .. }
            | IrExprKind::Deref(operand)
            | IrExprKind::AddressOf(operand)
            | IrExprKind::Convert(operand)
            | IrExprKind::Field { target: operand, .. } => self.expr(operand),
            IrExprKind::Tuple(elems) | IrExprKind::Intrinsic { args: elems, .. } | IrExprKind::Variant { args: elems, .. } => {
                elems.iter_mut().for_each(|e| self.expr(e));
            }
            IrExprKind::Binary { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            IrExprKind::Assign { target, value, .. } => {
                self.expr(target);
                self.expr(value);
            }
            IrExprKind::Call { callee, args } => {
                self.expr(callee);
                args.iter_mut().for_each(|e| self.expr(e));
            }
            IrExprKind::Let { name, value } => {
                self.expr(value);
                self.declare(name);
            }
            IrExprKind::LetTuple { bindings, value } => {
                self.expr(value);
                bindings.iter_mut().for_each(|binding| self.declare(&mut binding.name));
            }
            IrExprKind::Block { stmts, result } => self.scoped(|r| {
                r.stmts(stmts);
                r.expr(result);
            }),
            IrExprKind::StructLiteral { members, .. } => members.iter_mut().for_each(|(_, value)| self.expr(value)),
            IrExprKind::Match { scrutinee, actions, tree } => {
                self.expr(scrutinee);
                self.matching(tree, actions, |r, action| r.expr(action));
            }
        }
    }
}

fn leaf_names(tree: &Decision, action: usize, names: &mut Vec<String>) {
    match tree {
        Decision::Leaf { bindings, action: leaf } if *leaf == action => {
            names.extend(bindings.iter().map(|b| b.name.clone()));
        }
        Decision::Leaf { .. } | Decision::Fail => {}
        Decision::Switch { cases, default, .. } => {
            for case in cases {
                leaf_names(&case.tree, action, names);
            }
            if let Some(default) = default {
                leaf_names(default, action, names);
            }
        }
    }
}

fn rename_leaves(tree: &mut Decision, renamed: &[HashMap<String, String>]) {
    match tree {
        Decision::Leaf { bindings, action } => {
            for binding in bindings {
                binding.name = renamed[*action][&binding.name].clone();
            }
        }
        Decision::Fail => {}
        Decision::Switch { cases, default, .. } => {
            for case in cases {
                rename_leaves(&mut case.tree, renamed);
            }
            if let Some(default) = default {
                rename_leaves(default, renamed);
            }
        }
    }
}
