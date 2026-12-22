//! `#deprecated`: warnings at the uses other modules make of a deprecated declaration.
//!
//! A module lists its deprecated declarations in its interface ([`Globals::deprecated`]).
//! Another module can name a module-level item only qualified with the module's name
//! (`geo.area`, `geo.Shape.Circle(r)`, `geo.Point{…}`, `let s: geo.Shape`), so its uses are
//! the qualified names a file spells, in expressions, types, and patterns alike; the walk
//! asks the checker only whether a name is a module or a local variable shadowing it.
//! Methods, reached through values, are found among the checker's references instead. A
//! variant written bare (`Circle(r)`, where inference fixes its type) names no type, so it is
//! not a use of a deprecated enum.
//!
//! Uses within the declaring module are never reported, so that it can keep implementing
//! and testing what it deprecates, and neither are uses inside a declaration that is
//! itself deprecated.

use std::collections::{HashMap, HashSet};

use crate::ast::{Deprecation, Expr, ExprKind, Pattern, PatternKind, Stmt, StmtKind, StrPart, TypeExpr, TypeExprKind};
use crate::diag::{Diagnostic, Span};
use crate::project::ModulePath;
use crate::resolve::{Callable, Declared, Globals};
use crate::typecheck::Typed;
use crate::types::Type;

/// Record the declarations of `decls` that `deprecated` marks in `interface`, the module's
/// table, which already has the module's types.
pub(crate) fn mark(decls: &[Stmt], deprecated: &[Deprecation], interface: &mut Globals) {
    for deprecation in deprecated {
        let Some(stmt) = decls.iter().find(|d| d.span == deprecation.declaration) else { continue };
        let declared = match &stmt.kind {
            StmtKind::FuncDecl(func) => match &func.receiver {
                None => Declared::Item(func.name.clone()),
                Some(receiver) => match crate::modules::receiver_owner(&receiver.ty, interface) {
                    Some(owner) => Declared::Method(owner, func.name.clone()),
                    None => continue,
                },
            },
            StmtKind::ExternFunc { name, .. }
            | StmtKind::StructDecl { name, .. }
            | StmtKind::EnumDecl { name, .. }
            | StmtKind::TypeAlias { name, .. }
            | StmtKind::ConstDecl { name, .. }
            | StmtKind::VarDecl { name, .. } => Declared::Item(name.clone()),
            _ => continue,
        };
        interface.deprecated.insert(declared, deprecation.message.clone());
    }
}

/// The warnings of a checked file: each use its declarations make of a deprecated declaration
/// of another module. `deprecated` marks the file's own deprecated declarations, `modules` are
/// the modules the file binds, and `interfaces` those of every module checked before.
pub(crate) fn warnings(
    decls: &[Stmt],
    deprecated: &[Deprecation],
    typed: &Typed,
    modules: &HashMap<String, Globals>,
    interfaces: &HashMap<ModulePath, Globals>,
) -> Vec<Diagnostic> {
    let exempt: HashSet<Span> = deprecated.iter().map(|d| d.declaration).collect();
    let decls: Vec<&Stmt> = decls.iter().filter(|d| !exempt.contains(&d.span)).collect();
    let mut uses = Uses { modules, typed, warnings: Vec::new() };
    for stmt in &decls {
        uses.stmt(stmt);
    }
    let mut warnings = uses.warnings;
    for (span, reference) in &typed.refs {
        let Callable::Method { receiver, name } = &reference.item else { continue };
        if !decls.iter().any(|d| d.span.start <= span.start && span.end <= d.span.end) {
            continue;
        }
        let declared = Declared::Method(receiver.clone(), name.clone());
        if let Some(message) = interfaces.values().find_map(|i| i.deprecated.get(&declared)) {
            warnings.push(warning(*span, &format!("{}.{name}", receiver.name), message));
        }
    }
    warnings.sort_by_key(|w| w.span);
    warnings
}

fn warning(span: Span, spelled: &str, message: &Option<String>) -> Diagnostic {
    match message {
        Some(message) => Diagnostic::warning(span, format!("`{spelled}` is deprecated: {message}")),
        None => Diagnostic::warning(span, format!("`{spelled}` is deprecated")),
    }
}

/// The walk over a file's declarations for the qualified names they spell.
struct Uses<'a> {
    modules: &'a HashMap<String, Globals>,
    typed: &'a Typed,
    warnings: Vec<Diagnostic>,
}

impl Uses<'_> {
    /// A name as spelled, `geo.Shape` or `Shape`, at `span`.
    fn name(&mut self, spelled: &str, span: Span) {
        let Some((module, rest)) = spelled.split_once('.') else { return };
        let item = rest.split('.').next().unwrap_or(rest);
        let Some(interface) = self.modules.get(module) else { return };
        if let Some(message) = interface.deprecated.get(&Declared::Item(item.to_string())) {
            self.warnings.push(warning(span, &format!("{module}.{item}"), message));
        }
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Block(stmts) => stmts.iter().for_each(|s| self.stmt(s)),
            StmtKind::Expression(expr) => self.expr(expr),
            StmtKind::VarDecl { ty, init, .. } => {
                ty.iter().for_each(|t| self.ty(t));
                init.iter().for_each(|e| self.expr(e));
            }
            StmtKind::FuncDecl(func) => {
                func.receiver.iter().for_each(|r| self.ty(&r.ty));
                func.params.iter().for_each(|p| self.ty(&p.ty));
                func.return_type.iter().for_each(|t| self.ty(t));
                func.body.iter().for_each(|s| self.stmt(s));
            }
            StmtKind::ConstDecl { ty, value, .. } => {
                self.ty(ty);
                self.expr(value);
            }
            StmtKind::TypeAlias { ty, .. } => self.ty(ty),
            StmtKind::ExternFunc { params, return_type, .. } => {
                params.iter().for_each(|p| self.ty(&p.ty));
                return_type.iter().for_each(|t| self.ty(t));
            }
            StmtKind::StructDecl { members, .. } => members.iter().for_each(|m| self.ty(&m.ty)),
            StmtKind::EnumDecl { variants, .. } => {
                for variant in variants {
                    variant.payload.iter().for_each(|t| self.ty(t));
                    variant.value.iter().for_each(|e| self.expr(e));
                }
            }
            StmtKind::If { cond, then, els } => {
                self.expr(cond);
                self.stmt(then);
                els.iter().for_each(|s| self.stmt(s));
            }
            StmtKind::ForIn { iterable, body, .. } => {
                self.expr(iterable);
                body.iter().for_each(|s| self.stmt(s));
            }
            StmtKind::While { cond, body, .. } => {
                self.expr(cond);
                body.iter().for_each(|s| self.stmt(s));
            }
            StmtKind::Defer(inner) => self.stmt(inner),
            StmtKind::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                for arm in arms {
                    self.pattern(&arm.pattern);
                    self.stmt(&arm.body);
                }
            }
            StmtKind::Return(value) => value.iter().for_each(|e| self.expr(e)),
            StmtKind::Break | StmtKind::Continue => {}
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Field { target, name, .. } => match &target.kind {
                // A local variable may shadow a module's name.
                ExprKind::Ident(module) if matches!(self.typed.types.get(&target.span), None | Some(Type::Module(_))) => {
                    self.name(&format!("{module}.{name}"), expr.span)
                }
                _ => self.expr(target),
            },
            ExprKind::Unit
            | ExprKind::Bool(_)
            | ExprKind::Str(_)
            | ExprKind::Char(_)
            | ExprKind::Ident(_)
            | ExprKind::Number(_)
            | ExprKind::Nil
            | ExprKind::Break
            | ExprKind::Continue => {}
            ExprKind::Tuple(exprs) | ExprKind::Array(exprs) => exprs.iter().for_each(|e| self.expr(e)),
            ExprKind::Chain { operands, .. } => operands.iter().for_each(|e| self.expr(e)),
            ExprKind::Interpolated(parts) => {
                for part in parts {
                    if let StrPart::Hole { expr, .. } = part {
                        self.expr(expr);
                    }
                }
            }
            ExprKind::AddressOf(inner)
            | ExprKind::Thread(inner)
            | ExprKind::Deref(inner)
            | ExprKind::Group(inner)
            | ExprKind::Spread(inner)
            | ExprKind::Unary { operand: inner, .. }
            | ExprKind::Let { value: inner, .. } => self.expr(inner),
            ExprKind::LetTuple { ty, value, .. } => {
                ty.iter().for_each(|t| self.ty(t));
                self.expr(value);
            }
            ExprKind::Return(value) => value.iter().for_each(|e| self.expr(e)),
            ExprKind::Binary { lhs, rhs, .. }
            | ExprKind::Range { start: lhs, end: rhs, .. }
            | ExprKind::Index { array: lhs, index: rhs }
            | ExprKind::Assign { target: lhs, value: rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            ExprKind::Slice { array, start, end, .. } => {
                self.expr(array);
                start.iter().chain(end).for_each(|e| self.expr(e));
            }
            ExprKind::Block(block) => {
                block.statements.iter().for_each(|s| self.stmt(s));
                self.expr(&block.result);
            }
            ExprKind::Func { params, return_type, body } => {
                params.iter().flat_map(|p| &p.ty).for_each(|t| self.ty(t));
                return_type.iter().for_each(|t| self.ty(t));
                body.iter().for_each(|s| self.stmt(s));
            }
            ExprKind::Call { callee, args } => {
                self.expr(callee);
                args.iter().for_each(|e| self.expr(e));
            }
            ExprKind::StructLiteral { target, members } => {
                self.expr(target);
                members.iter().for_each(|m| self.expr(&m.value));
            }
            ExprKind::If { cond, then, els } => {
                self.expr(cond);
                self.expr(then);
                self.expr(els);
            }
            ExprKind::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                for arm in arms {
                    self.pattern(&arm.pattern);
                    self.expr(&arm.body);
                }
            }
            ExprKind::Is { value, pattern } => {
                self.expr(value);
                self.pattern(pattern);
            }
        }
    }

    fn ty(&mut self, ty: &TypeExpr) {
        match &ty.kind {
            TypeExprKind::Named(name) => self.name(name, ty.span),
            TypeExprKind::Array(elem) | TypeExprKind::Variadic(elem) | TypeExprKind::Pointer(elem) => self.ty(elem),
            TypeExprKind::StaticArray(elem, length) => {
                self.ty(elem);
                self.expr(length);
            }
            TypeExprKind::Func { params, ret } => {
                params.iter().for_each(|t| self.ty(t));
                self.ty(ret);
            }
            TypeExprKind::Unit => {}
            TypeExprKind::Application { constructor, args } => {
                self.ty(constructor);
                args.iter().for_each(|t| self.ty(t));
            }
            TypeExprKind::Tuple(elems) => elems.iter().for_each(|t| self.ty(t)),
        }
    }

    fn pattern(&mut self, pattern: &Pattern) {
        match &pattern.kind {
            // `type_name` is `None` for a bare variant. A qualified constant, `geo.LIMIT`, parses as
            // a binding.
            PatternKind::Variant { type_name, variant, .. } => self.name(type_name.as_deref().unwrap_or(variant), pattern.span),
            PatternKind::Binding(name) => self.name(name, pattern.span),
            PatternKind::Struct { name, fields } => {
                self.name(name, pattern.span);
                fields.iter().for_each(|f| self.pattern(&f.pattern));
            }
            PatternKind::Tuple(patterns) => patterns.iter().for_each(|p| self.pattern(p)),
            PatternKind::Wildcard | PatternKind::Bool(_) | PatternKind::Char(_) | PatternKind::Int { .. } => {}
        }
    }
}
