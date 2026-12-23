//! Declaration resolution: the first semantic pass.
//!
//! This pass collects every top-level struct, sum type, function, method, and
//! variable into a global symbol table ([`Globals`]) and validates each declaration's
//! signature in isolation — duplicate names, duplicate members or variants, undefined
//! types in signatures, generic arity, value-recursive (infinitely sized) types, and
//! receiver/method well-formedness. Function *bodies* are not walked here; the type
//! checker does that against the finished [`Globals`].
//!
//! Resolution is order-insensitive. It runs in phases over a module's files:
//! [`declare_types`] registers every struct and sum type name first, so
//! [`define_types`] can resolve members and variants that refer to any type of the
//! module — forward, mutually, or self-referentially. [`check_type_sizes`] then
//! rejects a type containing itself by value, and [`resolve_signatures`] resolves
//! functions, methods, and variables against the complete type table.

use std::collections::{HashMap, HashSet};

use crate::ast::{Expr, ExprKind, FuncDecl, Stmt, StmtKind, TypeExpr, TypeExprKind, TypedIdent, VariantDef};
use crate::diag::{Diagnostic, Span};
use crate::types::{is_primitive_name, StructDef, Type, TypeDefs, TypeId, EnumDef};

/// The module-wide symbol table produced by resolution. Structs, sum types, and
/// functions are global (only variables are block-scoped), so later passes read
/// declarations directly from here rather than from a scope tree.
/// The identity of a callable declaration: a free function by its defining module
/// and name, or a method by its receiver struct and name. Two references call the same
/// declaration exactly when their identities match, however an import spells them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Callable {
    Func { module: String, name: String },
    Method { receiver: TypeId, name: String },
    /// A function literal or nested function, which lowering lifts out of the
    /// top-level declaration `parent`: the `index`th in its body, in source order.
    /// No name resolves to one.
    Closure { parent: Box<Callable>, index: u32 },
    /// A C function declared `extern`: the C symbol `name`, one function however many
    /// modules declare it.
    Extern { name: String },
    /// The function lowering generates to format values of one type as `string(x)`
    /// does: the `index`th type the program formats.
    Formatter { index: u32 },
    /// The function that evaluates the initializer of the module-level variable `name`
    /// of `module` and stores it.
    Initializer { module: String, name: String },
    /// The copy of `base` that compilation makes for calls passing it known function values
    /// (see `cooper-ir`'s `specialize`): the `index`th such copy in the program. No name
    /// resolves to one.
    Specialized { base: Box<Callable>, index: u32 },
}

/// A module-level variable: the module that declares it and its declared type.
#[derive(Debug, Clone)]
pub struct GlobalVar {
    pub module: String,
    pub ty: Type,
}

/// A resolved function or method signature. `type_params` lists every binder in
/// scope for the signature — the declaration's own, then any a generic receiver
/// pattern introduces — and is the order in which a reference supplies type
/// arguments.
#[derive(Debug, Clone)]
pub struct Signature {
    pub item: Callable,
    pub type_params: Vec<String>,
    /// A method's receiver struct type, pointer stripped, written in terms of the
    /// receiver-pattern binders; matching it against a concrete receiver fixes them.
    pub receiver: Option<Type>,
    /// The function type, receiver excluded.
    pub ty: Type,
    /// Whether a method declares its receiver as a pointer, so it may change the value
    /// it is called on.
    pub by_pointer: bool,
    /// Whether a C function takes further arguments after those of `ty`.
    pub variadic: bool,
    /// What the body needs of the type parameters, inferred from what it does with them;
    /// each instantiation must meet them.
    pub requirements: Vec<Requirement>,
}

/// A predicate a generic declaration's body puts on one of its type parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct Requirement {
    pub param: String,
    pub kind: crate::types::PredicateKind,
    /// How the body comes to need it, for diagnostics at an instantiation that does not meet
    /// it: `uses < on T at std/math/math.coop:8:12`.
    pub origin: String,
}

/// The name of a module's initialization function, which runs once, after the module's
/// variables are initialized and before any module depending on it is initialized.
pub const MODULE_INIT: &str = "init";

/// The name of a module's finalization function, which runs once, after `main` returns and
/// before the modules it depends on are finalized.
pub const MODULE_DEINIT: &str = "deinit";

/// Whether a module-level function named `name` is the module's `init` (runs "before" the
/// program) or `deinit` (runs "after" it), for diagnostics.
pub fn module_hook_timing(name: &str) -> Option<&'static str> {
    match name {
        MODULE_INIT => Some("before"),
        MODULE_DEINIT => Some("after"),
        _ => None,
    }
}

/// A declaration as other modules reach it: a module-level item by its name, or a method by
/// the type it is declared on and its name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Declared {
    Item(String),
    Method(TypeId, String),
}

#[derive(Debug, Default, Clone)]
pub struct Globals {
    /// The dotted path of the module whose declarations this table resolves; new
    /// type and function identities are minted under it.
    pub module: String,
    /// Struct names in scope, by local spelling, to their identities.
    pub structs: HashMap<String, TypeId>,
    /// Sum type names in scope, by local spelling, to their identities.
    pub enums: HashMap<String, TypeId>,
    /// The definitions of every type reachable from this table, including those
    /// only reachable through another type's members.
    pub defs: TypeDefs,
    pub funcs: HashMap<String, Signature>,
    /// Receiver struct identity -> method name -> bound signature (receiver excluded).
    pub methods: HashMap<TypeId, HashMap<String, Signature>>,
    /// Module-level variables in scope, by local spelling. Top-level `let` bindings
    /// occupy the module namespace alongside structs, sum types, and functions; unlike
    /// a block-scoped `let` — an ordered sequence where a re-binding shadows its
    /// predecessor — the module namespace is an unordered union across a module's
    /// files, so a repeated name is a redeclaration, never a shadow.
    pub vars: HashMap<String, GlobalVar>,
    /// Constants in scope, by local spelling, with their values.
    pub consts: HashMap<String, crate::consts::Constant>,
    /// Type aliases in scope, by local spelling, to the type each names. An alias is
    /// transparent: it is the type itself, so nothing after resolution sees it.
    pub aliases: HashMap<String, Type>,
    /// The names declared by the module's code that only test code can see, which the
    /// production view leaves out; for a better diagnostic when production code uses one.
    pub test_code: HashSet<String>,
    /// The module's declarations marked `#deprecated`, with each one's message.
    pub deprecated: HashMap<Declared, Option<String>>,
    /// The aliases this module declares, by name, to the span of the declaration, whether
    /// resolved yet or not.
    alias_spans: HashMap<String, Span>,
    /// Types registered by [`declare_types`] whose bodies [`define_types`] has not yet
    /// resolved. A redeclared name is never registered, so its body is skipped.
    pending: HashSet<TypeId>,
}

impl Globals {
    /// The struct named `name` in scope, as its type (a generic struct's template).
    pub fn lookup_struct(&self, name: &str) -> Option<Type> {
        self.structs.get(name).map(|id| Type::Struct {
            id: id.clone(),
            type_args: Vec::new(),
        })
    }

    /// The sum type named `name` in scope, as its type (a generic one's template).
    pub fn lookup_enum(&self, name: &str) -> Option<Type> {
        self.enums.get(name).map(|id| Type::Enum {
            id: id.clone(),
            type_args: Vec::new(),
        })
    }

    /// The identity of the struct `name` names: a struct, or an alias of one.
    pub fn struct_id(&self, name: &str) -> Option<TypeId> {
        match self.aliases.get(name) {
            Some(Type::Struct { id, .. }) => Some(id.clone()),
            _ => self.structs.get(name).cloned(),
        }
    }

    /// The identity of the sum type `name` names: a sum type, or an alias of one.
    pub fn enum_id(&self, name: &str) -> Option<TypeId> {
        match self.aliases.get(name) {
            Some(Type::Enum { id, .. }) => Some(id.clone()),
            _ => self.enums.get(name).cloned(),
        }
    }

    /// The struct or sum type `name` names as a value in an expression (`Point{…}`,
    /// `Maybe.Some`): the declaration, or the type an alias of one stands for.
    pub fn lookup_type_value(&self, name: &str) -> Option<Type> {
        self.lookup_struct(name)
            .or_else(|| self.lookup_enum(name))
            .or_else(|| self.aliases.get(name).filter(|t| matches!(t, Type::Struct { .. } | Type::Enum { .. })).cloned())
    }

    pub fn lookup_func(&self, name: &str) -> Option<&Signature> {
        self.funcs.get(name)
    }

    pub fn lookup_method(&self, recv: &TypeId, name: &str) -> Option<&Signature> {
        self.methods.get(recv).and_then(|m| m.get(name))
    }

    pub(crate) fn type_name_taken(&self, name: &str) -> bool {
        self.structs.contains_key(name)
            || self.enums.contains_key(name)
            || self.aliases.contains_key(name)
            || self.alias_spans.contains_key(name)
    }
}

/// Resolve one file's declarations — every phase in turn — into a symbol table
/// already seeded with imported names, minting identities under `module`. A
/// multi-file module runs the phases itself, each across all its files.
pub fn resolve_into(mut globals: Globals, module: &str, decls: &[Stmt]) -> (Globals, Vec<Diagnostic>) {
    let mut diags = Vec::new();
    globals.module = module.to_string();
    declare_types(&mut globals, decls, false, &mut diags);
    define_types(&mut globals, decls, &mut diags);
    check_type_sizes(&globals, decls, &mut diags);
    resolve_signatures(&mut globals, decls, &mut diags);
    (globals, diags)
}

/// Phase one: register every struct and sum type `decls` declares, under an
/// identity in the table's module, with its type parameters but no body yet. A name already
/// taken by a type is a redeclaration. Seeded imports never collide here: an import
/// shadowing one of the module's own declarations is rejected at its `use`. `private`
/// marks the types of a `#private` file.
pub fn declare_types(globals: &mut Globals, decls: &[Stmt], private: bool, diags: &mut Vec<Diagnostic>) {
    for stmt in decls {
        if let StmtKind::TypeAlias { name, .. } = &stmt.kind {
            if globals.type_name_taken(name) {
                diags.push(Diagnostic::error(stmt.span, format!("redeclared type {name} in the same scope")));
            } else {
                globals.alias_spans.insert(name.clone(), stmt.span);
            }
            continue;
        }
        let (StmtKind::StructDecl { name, type_params, .. } | StmtKind::EnumDecl { name, type_params, .. }) = &stmt.kind else {
            continue;
        };
        if globals.type_name_taken(name) {
            diags.push(Diagnostic::error(
                stmt.span,
                format!("redeclared type {name} in the same scope"),
            ));
            continue;
        }
        let id = TypeId {
            module: globals.module.clone(),
            name: name.clone(),
        };
        let type_params = type_params.clone();
        match &stmt.kind {
            StmtKind::StructDecl { extern_union, .. } => {
                globals.structs.insert(name.clone(), id.clone());
                let def = StructDef { type_params, extern_union: *extern_union, private, ..Default::default() };
                globals.defs.structs.insert(id.clone(), def);
            }
            StmtKind::EnumDecl { variants, .. } => {
                // The variants' names are known here, before any type is defined, so that a
                // constant expression such as an array length can count them.
                let mut variant_order: Vec<String> = Vec::new();
                for variant in variants {
                    if variant_order.contains(&variant.name) {
                        diags.push(Diagnostic::error(variant.span, format!("duplicate variant {} in sum type {name}", variant.name)));
                    } else if variant.name == "VARIANTS" {
                        diags.push(Diagnostic::error(variant.span, "VARIANTS names the list of an enum's variants, not a variant"));
                    } else {
                        variant_order.push(variant.name.clone());
                    }
                }
                globals.enums.insert(name.clone(), id.clone());
                globals.defs.enums.insert(id.clone(), EnumDef { type_params, variant_order, private, ..Default::default() });
            }
            _ => unreachable!("a struct or enum declaration"),
        }
        globals.pending.insert(id);
    }
}

/// Resolve each alias `decls` declares whose type is now known. Aliases may refer to one
/// another in any order, so this repeats until nothing more resolves. It reports nothing:
/// [`resolve_aliases`], which runs once every file has had this pass, does.
pub fn resolve_known_aliases(globals: &mut Globals, decls: &[Stmt], _diags: &mut Vec<Diagnostic>) {
    loop {
        let mut progress = false;
        for stmt in decls {
            let StmtKind::TypeAlias { name, ty, .. } = &stmt.kind else { continue };
            if globals.alias_spans.get(name) != Some(&stmt.span) || globals.aliases.contains_key(name) {
                continue;
            }
            if let Some(resolved) = resolve_type(ty, &HashSet::new(), globals, &mut Vec::new()) {
                globals.aliases.insert(name.clone(), resolved);
                progress = true;
            }
        }
        if !progress {
            return;
        }
    }
}

/// Report each alias of `decls` that could not be resolved: an undefined type, or a cycle of
/// aliases.
pub fn resolve_aliases(globals: &mut Globals, decls: &[Stmt], diags: &mut Vec<Diagnostic>) {
    resolve_known_aliases(globals, decls, diags);
    for stmt in decls {
        let StmtKind::TypeAlias { name, ty, .. } = &stmt.kind else { continue };
        if globals.alias_spans.get(name) != Some(&stmt.span) || globals.aliases.contains_key(name) {
            continue;
        }
        let mut mentioned = Vec::new();
        named_in(ty, &mut mentioned);
        if mentioned.iter().any(|n| globals.alias_spans.contains_key(n) && !globals.aliases.contains_key(n)) {
            diags.push(Diagnostic::error(stmt.span, format!("type alias {name} refers to itself, directly or through other aliases")));
        } else {
            resolve_type(ty, &HashSet::new(), globals, diags);
        }
    }
}

/// The names a type expression mentions, those in its array lengths included.
pub(crate) fn named_in(ty: &TypeExpr, out: &mut Vec<String>) {
    match &ty.kind {
        TypeExprKind::Named(name) => out.push(name.clone()),
        TypeExprKind::StaticArray(elem, length) => {
            named_in_expr(length, out);
            named_in(elem, out);
        }
        TypeExprKind::Array(elem)
        | TypeExprKind::Variadic(elem)
        | TypeExprKind::Pointer(elem) => named_in(elem, out),
        TypeExprKind::Func { params, ret } => {
            params.iter().for_each(|p| named_in(p, out));
            named_in(ret, out);
        }
        TypeExprKind::Application { constructor, args } => {
            named_in(constructor, out);
            args.iter().for_each(|a| named_in(a, out));
        }
        TypeExprKind::Tuple(elems) => elems.iter().for_each(|e| named_in(e, out)),
        TypeExprKind::Unit => {}
    }
}

/// The names a constant expression mentions.
fn named_in_expr(expr: &Expr, out: &mut Vec<String>) {
    match &expr.kind {
        ExprKind::Ident(name) => out.push(name.clone()),
        ExprKind::Group(inner) | ExprKind::Unary { operand: inner, .. } | ExprKind::Field { target: inner, .. } => {
            named_in_expr(inner, out)
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            named_in_expr(lhs, out);
            named_in_expr(rhs, out);
        }
        ExprKind::Chain { operands, .. } | ExprKind::Array(operands) => operands.iter().for_each(|e| named_in_expr(e, out)),
        ExprKind::Call { callee, args } => {
            named_in_expr(callee, out);
            args.iter().for_each(|e| named_in_expr(e, out));
        }
        _ => {}
    }
}

/// Phase two: resolve the members and variants of the types `decls` declares. Every
/// type of the module is already registered, so a body may name any of them.
pub fn define_types(globals: &mut Globals, decls: &[Stmt], diags: &mut Vec<Diagnostic>) {
    for stmt in decls {
        match &stmt.kind {
            StmtKind::StructDecl {
                name,
                type_params,
                members,
                ..
            } => define_struct(globals, diags, name, type_params, members, stmt.span),
            StmtKind::EnumDecl {
                name,
                type_params,
                variants,
                ..
            } => define_enum(globals, diags, name, type_params, variants, stmt.span),
            _ => {}
        }
    }
}

/// Phase four: resolve the functions, methods, and module-level variables `decls`
/// declares, against the complete type table.
pub fn resolve_signatures(globals: &mut Globals, decls: &[Stmt], diags: &mut Vec<Diagnostic>) {
    for stmt in decls {
        match &stmt.kind {
            StmtKind::FuncDecl(func) => resolve_func_decl(globals, diags, func),
            StmtKind::ExternFunc {
                name,
                params,
                variadic,
                return_type,
                ..
            } => resolve_extern_func(globals, diags, name, params, *variadic, return_type, stmt.span),
            StmtKind::VarDecl { name, ty, .. } => resolve_var_decl(globals, diags, name, ty.as_ref(), stmt.span),
            _ => {}
        }
    }
}

/// Phase three: reject every type `decls` declares that contains itself by value —
/// through members, tuple elements, or variant payloads, possibly via other types
/// or type arguments — since such a value would be infinitely large. Recursion is
/// legal only through a pointer or an array, which store their target out of line.
/// An `extern union` must also have members, each of a type that crosses to C.
pub fn check_type_sizes(globals: &Globals, decls: &[Stmt], diags: &mut Vec<Diagnostic>) {
    for stmt in decls {
        let ty = match &stmt.kind {
            StmtKind::StructDecl { name, .. } => globals.lookup_struct(name),
            StmtKind::EnumDecl { name, .. } => globals.lookup_enum(name),
            _ => continue,
        };
        let Some(ty) = ty else { continue };
        let mut path = Vec::new();
        if contains_by_value(&ty, &ty, &globals.defs, &mut path) {
            // Name the type as written at a use site: a generic one applied to its own
            // parameters, parenthesised since juxtaposition binds looser than `^`/`[]`.
            let params = globals.defs.type_params(&ty);
            let spelled = if params.is_empty() {
                ty.to_string()
            } else {
                format!("({ty} {})", params.join(" "))
            };
            diags.push(Diagnostic::error(
                stmt.span,
                format!(
                    "type {ty} contains itself by value and would be infinitely large; \
                     recurse through a pointer `{spelled}^` or an array `{spelled}[]`"
                ),
            ));
        } else if let StmtKind::StructDecl { members, extern_union: true, .. } = &stmt.kind {
            if members.is_empty() {
                diags.push(Diagnostic::error(stmt.span, format!("extern union {ty} has no members")));
            }
            for member in members {
                let Some(member_ty) = globals.defs.member(&ty, &member.name) else { continue };
                if !c_compatible(&member_ty, &globals.defs) {
                    diags.push(
                        Diagnostic::error(member.ty.span, format!("type {member_ty} cannot be a member of an extern union"))
                            .with_note("an extern union holds integers, floats, bool, pointers, arrays, structs, and unions of these"),
                    );
                }
            }
        }
    }
}

/// How deep [`contains_by_value`] follows nested instantiations before treating the
/// nesting as unbounded: a generic type instantiating itself by value with ever
/// larger arguments (`struct S T { s: S (T, T) }`) never repeats an instantiation.
const MAX_VALUE_NESTING: usize = 64;

/// Whether `ty`'s by-value layout reaches the declaration `root` names. `path`
/// holds the instantiations being expanded, so an unrelated cycle elsewhere ends the
/// walk rather than looping (it is reported at its own declaration).
fn contains_by_value(ty: &Type, root: &Type, defs: &TypeDefs, path: &mut Vec<Type>) -> bool {
    let components: Vec<Type> = match ty {
        Type::Tuple(elems) => elems.clone(),
        Type::Struct { .. } => defs
            .struct_members(ty)
            .unwrap_or_default()
            .into_iter()
            .map(|(_, member)| member)
            .collect(),
        Type::Enum { .. } => defs
            .variant_order(ty)
            .iter()
            .flat_map(|v| defs.payload(ty, v).unwrap_or_default())
            .collect(),
        Type::StaticArray(elem, _) => vec![(**elem).clone()],
        _ => return false,
    };
    if path.iter().any(|seen| seen.equals(ty)) || path.len() > MAX_VALUE_NESTING {
        return path.len() > MAX_VALUE_NESTING;
    }
    path.push(ty.clone());
    let found = components.iter().any(|c| {
        same_declaration(c, root) || contains_by_value(c, root, defs, path)
    });
    path.pop();
    found
}

/// Whether two struct or sum types name the same declaration, whatever their
/// type arguments.
fn same_declaration(a: &Type, b: &Type) -> bool {
    match (a, b) {
        (Type::Struct { id: x, .. }, Type::Struct { id: y, .. })
        | (Type::Enum { id: x, .. }, Type::Enum { id: y, .. }) => x == y,
        _ => false,
    }
}

/// Convert an AST type expression to a concrete [`Type`], recording a diagnostic
/// and returning `None` on any undefined type or generic-arity error. A named type
/// matching one of `type_params` resolves to a [`Type::TypeParam`] rather than a
/// concrete declaration. Shared by this pass (for signatures) and the type checker
/// (for local annotations).
pub fn resolve_type(
    type_expr: &TypeExpr,
    type_params: &HashSet<String>,
    globals: &Globals,
    diags: &mut Vec<Diagnostic>,
) -> Option<Type> {
    match &type_expr.kind {
        TypeExprKind::Named(name) => {
            if type_params.contains(name) {
                return Some(Type::TypeParam(name.clone()));
            }
            if is_primitive_name(name) {
                return Some(Type::Primitive(name.clone()));
            }
            if let Some(alias) = globals.aliases.get(name) {
                return Some(alias.clone());
            }
            if let Some(ty) = globals.lookup_struct(name).or_else(|| globals.lookup_enum(name)) {
                let arity = globals.defs.type_params(&ty).len();
                if arity > 0 {
                    diags.push(Diagnostic::error(
                        type_expr.span,
                        format!("generic type {name} requires {arity} type argument(s)"),
                    ));
                    return None;
                }
                return Some(ty);
            }
            diags.push(Diagnostic::error(
                type_expr.span,
                format!("undefined type: {name}"),
            ));
            None
        }
        TypeExprKind::Application { constructor, args } => {
            resolve_type_application(constructor, args, type_expr.span, type_params, globals, diags)
        }
        TypeExprKind::Array(elem) => Some(Type::Array(Box::new(resolve_type(
            elem,
            type_params,
            globals,
            diags,
        )?))),
        TypeExprKind::Variadic(elem) => Some(Type::Array(Box::new(resolve_type(
            elem,
            type_params,
            globals,
            diags,
        )?))),
        TypeExprKind::StaticArray(elem, len) => {
            let elem = resolve_type(elem, type_params, globals, diags)?;
            let len = crate::consts::array_length(len, globals, diags)?;
            Some(Type::StaticArray(Box::new(elem), len))
        }
        TypeExprKind::Pointer(elem) => Some(Type::Pointer(Box::new(resolve_type(
            elem,
            type_params,
            globals,
            diags,
        )?))),
        TypeExprKind::Tuple(elems) => {
            let mut resolved = Vec::with_capacity(elems.len());
            for e in elems {
                resolved.push(resolve_type(e, type_params, globals, diags)?);
            }
            Some(Type::Tuple(resolved))
        }
        TypeExprKind::Unit => Some(Type::Unit),
        TypeExprKind::Func { params, ret } => {
            let mut param_types = Vec::with_capacity(params.len());
            for p in params {
                param_types.push(resolve_type(p, type_params, globals, diags)?);
            }
            let ret = resolve_type(ret, type_params, globals, diags)?;
            Some(Type::Func {
                return_type: Box::new(ret),
                param_types,
            })
        }
    }
}

/// Resolve a juxtaposition type application such as `Box i32` or `Map string i32`
/// into an instantiation of the named generic declaration.
fn resolve_type_application(
    constructor: &TypeExpr,
    args: &[TypeExpr],
    span: Span,
    type_params: &HashSet<String>,
    globals: &Globals,
    diags: &mut Vec<Diagnostic>,
) -> Option<Type> {
    let TypeExprKind::Named(name) = &constructor.kind else {
        diags.push(Diagnostic::error(
            span,
            "type application requires a named type constructor",
        ));
        return None;
    };

    if globals.aliases.contains_key(name) {
        diags.push(Diagnostic::error(span, format!("type alias {name} takes no type arguments")));
        return None;
    }
    let Some(template) = globals.lookup_struct(name).or_else(|| globals.lookup_enum(name)) else {
        diags.push(Diagnostic::error(
            span,
            format!("undefined generic type: {name}"),
        ));
        return None;
    };

    let arity = globals.defs.type_params(&template).len();
    if arity == 0 {
        diags.push(Diagnostic::error(
            span,
            format!("type {name} is not generic and takes no type arguments"),
        ));
        return None;
    }
    if args.len() != arity {
        diags.push(Diagnostic::error(
            span,
            format!(
                "generic type {name} expects {arity} type argument(s), got {}",
                args.len()
            ),
        ));
        return None;
    }

    let mut arg_types = Vec::with_capacity(args.len());
    for arg in args {
        arg_types.push(resolve_type(arg, type_params, globals, diags)?);
    }
    Some(match template {
        Type::Struct { id, .. } => Type::Struct { id, type_args: arg_types },
        Type::Enum { id, .. } => Type::Enum { id, type_args: arg_types },
        other => other,
    })
}

/// The identity `name` was registered under by [`declare_types`], claimed for body
/// resolution. `None` for a redeclaration, whose body is not resolved.
fn claim_pending(globals: &mut Globals, id: Option<TypeId>) -> Option<TypeId> {
    let id = id?;
    globals.pending.remove(&id).then_some(id)
}

fn define_struct(
    globals: &mut Globals,
    diags: &mut Vec<Diagnostic>,
    name: &str,
    type_params: &[String],
    members: &[TypedIdent],
    span: Span,
) {
    let Some(id) = claim_pending(globals, globals.structs.get(name).cloned()) else {
        return;
    };
    check_type_param_binders(type_params, span, globals, diags);
    let params: HashSet<String> = type_params.iter().cloned().collect();
    let mut resolved: Vec<(String, Type)> = Vec::new();
    for member in members {
        if resolved.iter().any(|(name, _)| name == &member.name) {
            diags.push(Diagnostic::error(
                member.span,
                format!("duplicate member {} in struct {name}", member.name),
            ));
            continue;
        }
        if let Some(t) = resolve_type(&member.ty, &params, globals, diags) {
            resolved.push((member.name.clone(), t));
        }
    }
    if let Some(def) = globals.defs.structs.get_mut(&id) {
        def.members = resolved;
    }
}

fn define_enum(
    globals: &mut Globals,
    diags: &mut Vec<Diagnostic>,
    name: &str,
    type_params: &[String],
    variants: &[VariantDef],
    span: Span,
) {
    let Some(id) = claim_pending(globals, globals.enums.get(name).cloned()) else {
        return;
    };
    check_type_param_binders(type_params, span, globals, diags);
    let params: HashSet<String> = type_params.iter().cloned().collect();
    let mut resolved: HashMap<String, Vec<Type>> = HashMap::new();
    for variant in variants {
        // A duplicate is reported where the variants are declared.
        if resolved.contains_key(&variant.name) {
            continue;
        }
        let mut slots = Vec::new();
        for slot_expr in &variant.payload {
            if let Some(t) = resolve_type(slot_expr, &params, globals, diags) {
                slots.push(t);
            }
        }
        resolved.insert(variant.name.clone(), slots);
    }
    if let Some(def) = globals.defs.enums.get_mut(&id) {
        def.variants = resolved;
    }
}

/// Record a module-level variable declaration in the global namespace. A top-level
/// `let` shares the module namespace with structs, sum types, and functions across
/// all of a module's files, so a name already claimed there — by an earlier variable,
/// a function, a struct, or a sum type — is a redeclaration, not a shadow. Block-local
/// shadowing does not apply here: that is an ordered-sequence rule, whereas the module
/// namespace is an unordered union.
fn resolve_var_decl(
    globals: &mut Globals,
    diags: &mut Vec<Diagnostic>,
    name: &str,
    ty: Option<&TypeExpr>,
    span: Span,
) {
    if globals.vars.contains_key(name)
        || globals.funcs.contains_key(name)
        || globals.consts.contains_key(name)
        || globals.structs.contains_key(name)
        || globals.enums.contains_key(name)
    {
        diags.push(Diagnostic::error(
            span,
            format!("redeclared name {name} in the same scope"),
        ));
        return;
    }
    let Some(ty) = ty else {
        diags.push(Diagnostic::error(
            span,
            format!("module-level variable {name} needs a type annotation: `let {name}: Type = value`"),
        ));
        return;
    };
    let Some(ty) = resolve_type(ty, &HashSet::new(), globals, diags) else {
        return;
    };
    let module = globals.module.clone();
    globals.vars.insert(name.to_string(), GlobalVar { module, ty });
}

/// Resolve an `extern func`, whose parameter and return types must have a C
/// counterpart (see [`c_compatible`]).
fn resolve_extern_func(
    globals: &mut Globals,
    diags: &mut Vec<Diagnostic>,
    name: &str,
    params: &[TypedIdent],
    variadic: bool,
    return_type: &Option<TypeExpr>,
    span: Span,
) {
    let binders = HashSet::new();
    let c_type = |ty: &TypeExpr, globals: &Globals, diags: &mut Vec<Diagnostic>| {
        let resolved = resolve_type(ty, &binders, globals, diags)?;
        // C passes an array as a pointer, so only a struct may hold one.
        if !matches!(resolved, Type::StaticArray(..)) && c_compatible(&resolved, &globals.defs) {
            return Some(resolved);
        }
        diags.push(
            Diagnostic::error(ty.span, format!("type {resolved} cannot cross to C"))
                .with_note("C functions take and return integers, floats, bool, pointers, and structs of these"),
        );
        None
    };
    let mut param_types = Vec::with_capacity(params.len());
    for param in params {
        // A function-typed parameter is a C function pointer.
        let callback = resolve_type(&param.ty, &binders, globals, &mut Vec::new())
            .filter(|ty| matches!(ty, Type::Func { .. }));
        param_types.push(match callback {
            Some(ty) if c_callback(&ty) => Some(ty),
            Some(ty) => {
                diags.push(
                    Diagnostic::error(param.ty.span, format!("type {ty} cannot cross to C"))
                        .with_note("a callback takes integers, floats, bool, and pointers, and returns one of these or nothing"),
                );
                None
            }
            None => c_type(&param.ty, globals, diags),
        });
    }
    let return_type = match return_type {
        Some(ty) if matches!(ty.kind, TypeExprKind::Unit) => Some(Type::Unit),
        Some(ty) => c_type(ty, globals, diags),
        None => Some(Type::Unit),
    };
    let (Some(param_types), Some(return_type)) = (param_types.into_iter().collect::<Option<Vec<_>>>(), return_type)
    else {
        return;
    };
    if globals.funcs.contains_key(name)
        || globals.vars.contains_key(name)
        || globals.consts.contains_key(name)
        || globals.type_name_taken(name)
    {
        diags.push(Diagnostic::error(span, format!("redeclared function {name} in the same scope")));
        return;
    }
    globals.funcs.insert(
        name.to_string(),
        Signature {
            item: Callable::Extern { name: name.to_string() },
            type_params: Vec::new(),
            receiver: None,
            ty: Type::Func {
                return_type: Box::new(return_type),
                param_types,
            },
            by_pointer: false,
            variadic,
            requirements: Vec::new(),
        },
    );
}

/// Whether the function type `ty` is a C function pointer: its parameters are integers,
/// floats, `bool`, or pointers, and it returns one of these or nothing.
fn c_callback(ty: &Type) -> bool {
    let scalar = |ty: &Type| matches!(ty, Type::Primitive(name) if name != "string" && name != "char") || matches!(ty, Type::Pointer(_));
    match ty {
        Type::Func { return_type, param_types } => {
            param_types.iter().all(scalar) && (matches!(**return_type, Type::Unit) || scalar(return_type))
        }
        _ => false,
    }
}

/// Whether a value of type `ty` has a C counterpart with the same layout: an integer, a
/// float, `bool`, a pointer, a non-empty array of such values (as a member), or a struct or
/// `extern union` of at least one member, every member such a value. A struct that
/// contains itself by value is reported elsewhere, and has no counterpart here.
fn c_compatible(ty: &Type, defs: &TypeDefs) -> bool {
    fn walk(ty: &Type, defs: &TypeDefs, visiting: &mut Vec<Type>) -> bool {
        match ty {
            Type::Primitive(name) => name != "string" && name != "char",
            Type::Pointer(_) => true,
            Type::StaticArray(elem, len) => *len > 0 && walk(elem, defs, visiting),
            Type::Struct { .. } if visiting.iter().any(|seen| seen.equals(ty)) => false,
            Type::Struct { .. } => {
                let Some(members) = defs.struct_members(ty) else { return false };
                visiting.push(ty.clone());
                let compatible = !members.is_empty() && members.iter().all(|(_, m)| walk(m, defs, visiting));
                visiting.pop();
                compatible
            }
            _ => false,
        }
    }
    walk(ty, defs, &mut Vec::new())
}

fn resolve_func_decl(globals: &mut Globals, diags: &mut Vec<Diagnostic>, func: &FuncDecl) {
    // The declaration's binders — its own type parameters plus any bound by a
    // generic receiver pattern — are in scope for the receiver, parameter, and
    // return types. Each must be a fresh name (checked together so a receiver and
    // method-local binder cannot clash either).
    let mut binders = func.type_params.clone();
    if let Some(receiver) = &func.receiver {
        binders.extend(receiver_pattern_params(&receiver.ty));
    }
    check_type_param_binders(&binders, func.span, globals, diags);
    let params: HashSet<String> = binders.iter().cloned().collect();

    let return_type = match &func.return_type {
        Some(rt) => match resolve_type(rt, &params, globals, diags) {
            Some(t) => t,
            None => return,
        },
        None => Type::Unit,
    };

    let variadic = func.params.last().is_some_and(|p| matches!(p.ty.kind, TypeExprKind::Variadic(_)));
    let mut param_types = Vec::with_capacity(func.params.len());
    for param in &func.params {
        match resolve_type(&param.ty, &params, globals, diags) {
            Some(t) => param_types.push(t),
            None => return,
        }
    }

    // The bound signature excludes the receiver: it is captured as the method's
    // environment, so `product.isAffordable` has a plain function type.
    let func_type = Type::Func {
        return_type: Box::new(return_type),
        param_types,
    };

    let Some(receiver) = &func.receiver else {
        let malformed_hook = !(func.params.is_empty() && func.type_params.is_empty() && func.return_type.is_none());
        if module_hook_timing(&func.name).is_some() && malformed_hook {
            diags.push(Diagnostic::error(
                func.name_span,
                format!("a module's `{}` takes no parameters and returns nothing", func.name),
            ));
            return;
        }
        if globals.funcs.contains_key(&func.name)
            || globals.vars.contains_key(&func.name)
            || globals.consts.contains_key(&func.name)
            || globals.type_name_taken(&func.name)
        {
            diags.push(Diagnostic::error(
                func.span,
                format!("redeclared function {} in the same scope", func.name),
            ));
            return;
        }
        let item = Callable::Func {
            module: globals.module.clone(),
            name: func.name.clone(),
        };
        globals.funcs.insert(
            func.name.clone(),
            Signature {
                item,
                type_params: binders,
                receiver: None,
                ty: func_type,
                by_pointer: false,
                variadic,
                requirements: Vec::new(),
            },
        );
        return;
    };

    let recv_type = match resolve_type(&receiver.ty, &params, globals, diags) {
        Some(t) => t,
        None => return,
    };
    // A built-in type takes methods in its home module only.
    let pointee = match &recv_type {
        Type::Pointer(inner) => inner.as_ref(),
        ty => ty,
    };
    let (id, receiver_struct) = if let Some(owner) = crate::stdlib::builtin_owner(pointee) {
        if crate::stdlib::home(&owner.name) != Some(globals.module.as_str()) {
            diags.push(Diagnostic::error(
                receiver.span,
                format!("methods of {recv_type} are declared in the standard library, not here"),
            ));
            return;
        }
        if crate::builtins::primitive_method(&owner.name, &func.name).is_some() {
            diags.push(Diagnostic::error(func.span, format!("{} is a built-in method of {recv_type}", func.name)));
            return;
        }
        (owner, pointee.clone())
    } else if let Some(receiver_struct @ Type::Struct { id, .. }) = underlying_struct(&recv_type) {
        (id.clone(), receiver_struct.clone())
    } else {
        diags.push(Diagnostic::error(
            receiver.span,
            format!(
                "method receiver {} must be a struct or pointer-to-struct type, found {recv_type}",
                receiver.name
            ),
        ));
        return;
    };
    let struct_name = &id.name;
    if globals
        .defs
        .structs
        .get(&id)
        .is_some_and(|def| def.members.iter().any(|(name, _)| name == &func.name))
    {
        diags.push(Diagnostic::error(
            func.span,
            format!("method {} collides with a field of struct {struct_name}", func.name),
        ));
        return;
    }
    if globals.lookup_method(&id, &func.name).is_some() {
        diags.push(Diagnostic::error(
            func.span,
            format!("redeclared method {} on struct {struct_name}", func.name),
        ));
        return;
    }
    let item = Callable::Method {
        receiver: id.clone(),
        name: func.name.clone(),
    };
    globals.methods.entry(id).or_default().insert(
        func.name.clone(),
        Signature {
            item,
            type_params: binders,
            receiver: Some(receiver_struct),
            ty: func_type,
            by_pointer: matches!(recv_type, Type::Pointer(_)),
            variadic,
            requirements: Vec::new(),
        },
    );
}

/// The type-parameter names a method receiver binds through the receiver-pattern
/// rule: the bare-identifier arguments of a generic receiver such as `(m: Map K
/// V)`, or the element of an array receiver `(xs: T[])`. A pointer receiver is
/// unwrapped first; a non-generic receiver binds none.
pub fn receiver_pattern_params(type_expr: &TypeExpr) -> Vec<String> {
    let inner = match &type_expr.kind {
        TypeExprKind::Pointer(inner) => inner.as_ref(),
        _ => type_expr,
    };
    match &inner.kind {
        TypeExprKind::Application { args, .. } => args
            .iter()
            .filter_map(|arg| match &arg.kind {
                TypeExprKind::Named(name) => Some(name.clone()),
                _ => None,
            })
            .collect(),
        TypeExprKind::Array(elem) => match &elem.kind {
            TypeExprKind::Named(name) => vec![name.clone()],
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// Validate a declaration's type-parameter binders: each must introduce a *fresh*
/// name — distinct from its siblings and from any type already in scope (a primitive
/// or any declared type, wherever it is declared). This keeps every name in a signature unambiguously
/// either a type parameter or a concrete type, never both, so the distinction rests
/// on the binder rather than on identifier casing. A receiver pattern's slots are
/// binders too, so `(m: Map string i32)` — which would otherwise bind phantom
/// parameters named after concrete types — is rejected here. Binders carry no
/// individual span, so diagnostics point at the declaration (or receiver).
pub(crate) fn check_type_param_binders(
    names: &[String],
    span: Span,
    globals: &Globals,
    diags: &mut Vec<Diagnostic>,
) {
    let mut seen: HashSet<&str> = HashSet::new();
    for name in names {
        if !seen.insert(name) {
            diags.push(Diagnostic::error(
                span,
                format!("duplicate type parameter {name}"),
            ));
            continue;
        }
        if is_primitive_name(name) || globals.type_name_taken(name) {
            diags.push(Diagnostic::error(
                span,
                format!(
                    "type parameter {name} collides with a type of the same name; \
                     a type parameter must introduce a fresh name"
                ),
            ));
        }
    }
}

/// Unwrap a single level of pointer indirection and report the struct type a
/// receiver keys on, so both `Product` and `Product^` receivers resolve to the
/// same method set. Returns `None` for non-struct receivers.
pub fn underlying_struct(t: &Type) -> Option<&Type> {
    let inner = match t {
        Type::Pointer(elem) => elem.as_ref(),
        other => other,
    };
    matches!(inner, Type::Struct { .. }).then_some(inner)
}

/// The struct name a receiver type expression keys on, unwrapping a pointer and a
/// generic application. Used to look a method up in the global table by receiver.
pub fn underlying_struct_name(type_expr: &TypeExpr) -> Option<&str> {
    let inner = match &type_expr.kind {
        TypeExprKind::Pointer(inner) => inner.as_ref(),
        _ => type_expr,
    };
    let named = match &inner.kind {
        TypeExprKind::Application { constructor, .. } => &constructor.kind,
        other => other,
    };
    match named {
        TypeExprKind::Named(name) => Some(name),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
