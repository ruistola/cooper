//! Calls, callable references, conversions, and sum-type variants.

use super::*;

impl<'g> TypeChecker<'g> {
    /// Whether `name` can only be a variant of some sum type: no variable, function,
    /// or type of that name is in scope, but a sum type has such a variant.
    pub(super) fn is_bare_variant(&self, name: &str) -> bool {
        self.lookup_var(name).is_none()
            && self.globals.lookup_func(name).is_none()
            && self.globals.lookup_type_value(name).is_none()
            && self.globals.defs.enums.values().any(|def| def.variants.contains_key(name))
    }

    pub(super) fn check_call(&mut self, callee: &Expr, args: &[Expr], span: Span) -> Option<Type> {
        let expected = self.expected.take();
        // A call whose callee is a variant access (`Maybe.Some(5)`) is sum-type
        // construction, not an ordinary call: its type arguments are inferred by
        // unifying the payload slots against the arguments.
        if let ExprKind::Field { target, name, .. } = &callee.kind {
            if let Some(sum @ Type::Enum { .. }) = self.check_expr(target) {
                // A call of a name that is not a variant is a method called across them.
                if self.globals.defs.payload(&sum, name).is_some() {
                    return self.check_variant_construction(&sum, name, args, callee.span);
                }
            }
        }
        // A bare constructor records its payload now and resolves its sum type later.
        if let ExprKind::Ident(name) = &callee.kind {
            if self.is_bare_variant(name) {
                let subject = self.bare_variant_subject(expected);
                let payload = self.variant_arguments(args)?;
                return Some(self.defer_variant(subject, name, Some(payload), true, callee.span));
            }
        }
        // A call whose callee names a numeric type (`i64(x)`, `f32(n)`) is an explicit
        // constructor-style conversion, as is `string(x)`, which formats a number or a
        // bool as text. The result is the named type.
        if let ExprKind::Ident(name) = &callee.kind {
            if is_numeric_name(name) || name == "string" || name == "char" {
                return self.check_conversion(name, args, span);
            }
            if self.type_params.contains(name) && self.lookup_var(name).is_none() {
                return self.check_param_conversion(name, args, span);
            }
        }
        if let Some(target) = self.enum_named(callee) {
            return self.check_enum_conversion(callee, target, args, span);
        }
        self.expected = None;
        let callee_type = self.check_expr(callee)?;
        // Only a type name has a struct type as a callee: `CString(s)` converts a string.
        if crate::stdlib::is_c_string(&callee_type) {
            return self.check_c_string_conversion(callee_type, args, span);
        }
        if let Some(result) = self.check_template_call(callee, &callee_type, args, span) {
            return result;
        }
        let deferred = matches!(callee_type, Type::Infer(_));
        let callee_type = if deferred {
            let signature = Type::Func {
                return_type: Box::new(self.infer.fresh(InferKind::General)),
                param_types: args.iter().map(|_| self.infer.fresh(InferKind::General)).collect(),
            };
            if self.infer.unify(&callee_type, &signature).is_err() {
                let shown = self.shown_type(&callee_type);
                self.err(span, format!("cannot call non-function value of type {shown}"));
                return None;
            }
            self.infer.resolve(&signature)
        } else {
            callee_type
        };
        let Type::Func {
            return_type,
            param_types,
        } = &callee_type
        else {
            self.err(span, format!("cannot call non-function value of type {callee_type}"));
            return None;
        };
        let mut head = callee;
        while let ExprKind::Group(inner) = &head.kind {
            head = inner;
        }
        let kind = self.variadic.get(&head.span).copied();
        if kind == Some(false) {
            return self.check_variadic_call(head.span, param_types, return_type, args, span);
        }
        let variadic = kind.is_some();
        if args.len() < param_types.len() || (args.len() > param_types.len() && !variadic) {
            self.err(
                span,
                format!(
                    "wrong number of arguments, expected {}{}, found {}",
                    if variadic { "at least " } else { "" },
                    param_types.len(),
                    args.len()
                ),
            );
            return None;
        }
        // The arguments a variadic C function takes beyond its declared ones have no
        // declared type; each is passed as its own.
        for arg in &args[param_types.len()..] {
            self.expected = None;
            self.check_expr(arg)?;
        }
        for (i, (arg, param)) in args.iter().zip(param_types).enumerate() {
            self.expected = Some(param.clone());
            let arg_type = self.check_expr(arg)?;
            if let Err(conflict) = self.infer.unify(param, &arg_type) {
                let (param_shown, arg_type_shown) = self.shown_pair(&conflict.left, &conflict.right);
                let hint = slice_hint(&conflict.left, &conflict.right);
                self.err(
                    arg.span,
                    format!("argument {} type mismatch: expected {param_shown}, found {arg_type_shown}{hint}", i + 1),
                );
                return None;
            }
        }
        if deferred {
            let checked = args.iter().map(|arg| {
                (self.types.get(&arg.span).expect("a call argument is typed").clone(), arg.span)
            }).collect();
            let mut head = callee;
            while let ExprKind::Group(inner) = &head.kind {
                head = inner;
            }
            self.body.calls.insert(head.span, DeferredCall { span, args: checked });
        }
        Some((**return_type).clone())
    }

    /// A call of a variadic Cooper function, whose last parameter is an array: the
    /// arguments after the others are its elements, or a final `xs...` is the array itself.
    fn check_variadic_call(
        &mut self,
        callee: Span,
        param_types: &[Type],
        return_type: &Type,
        args: &[Expr],
        span: Span,
    ) -> Option<Type> {
        let fixed = param_types.len() - 1;
        if args.len() < fixed {
            self.err(span, format!("wrong number of arguments, expected at least {fixed}, found {}", args.len()));
            return None;
        }
        let Type::Array(elem) = self.infer.resolve(&param_types[fixed]) else {
            unreachable!("a variadic parameter is an array");
        };
        let mismatch = |this: &mut Self, arg: &Expr, expected: &Type, found: &Type, number: usize| {
            let (expected, found) = this.shown_pair(expected, found);
            this.err(arg.span, format!("argument {number} type mismatch: expected {expected}, found {found}"));
        };
        for (i, (arg, param)) in args.iter().zip(param_types).take(fixed).enumerate() {
            self.expected = Some(param.clone());
            let found = self.check_expr(arg)?;
            if self.infer.unify(param, &found).is_err() {
                mismatch(self, arg, param, &found, i + 1);
                return None;
            }
        }
        let spread = match args.get(fixed..) {
            Some([Expr { kind: ExprKind::Spread(inner), .. }]) => Some(&**inner),
            _ => None,
        };
        if let Some(inner) = spread {
            self.expected = None;
            let found = self.check_expr(inner)?;
            if self.infer.unify(&param_types[fixed], &found).is_err() {
                mismatch(self, inner, &param_types[fixed], &found, fixed + 1);
                return None;
            }
        } else {
            for (i, arg) in args.iter().enumerate().skip(fixed) {
                self.expected = Some((*elem).clone());
                let found = self.check_expr(arg)?;
                if self.infer.unify(&elem, &found).is_err() {
                    mismatch(self, arg, &elem, &found, i + 1);
                    return None;
                }
            }
        }
        self.packed.insert(callee, fixed);
        Some(return_type.clone())
    }

    /// Instantiate a reference at `span` to the function or method `sig`, with one
    /// fresh variable per binder. Matching a method's receiver against the concrete
    /// `receiver` fixes its receiver-pattern variables.
    /// Uses of the reference constrain those variables by equality.
    /// The body's finalization records the resolved reference. Returns its function
    /// type, written in terms of any variables still unsolved.
    pub(super) fn reference(
        &mut self,
        span: Span,
        sig: &Signature,
        label: &str,
        receiver: Option<&Type>,
    ) -> Option<Type> {
        if let Callable::Func { name, .. } = &sig.item {
            if let Some(timing) = crate::resolve::module_hook_timing(name) {
                self.err(span, format!("a module's `{name}` runs once {timing} `main` and cannot be called or referenced"));
                return None;
            }
        }
        let type_args: Vec<_> = sig.type_params.iter()
            .map(|param| (param.clone(), self.infer.fresh(InferKind::General)))
            .collect();
        for requirement in sig.requirements.iter().filter(|r| r.kind == PredicateKind::Float) {
            let (_, arg) = type_args.iter().find(|(param, _)| *param == requirement.param).expect("a requirement names a type parameter");
            self.body.floats.push(arg.clone());
        }
        let subst = type_args.iter().cloned().collect();
        if let (Some(template), Some(actual)) = (&sig.receiver, receiver) {
            let _ = self.infer.unify(&template.substitute(&subst), actual);
        }
        let ty = self.infer.resolve(&sig.ty.substitute(&subst));
        if sig.variadic {
            self.variadic.insert(span, matches!(sig.item, Callable::Extern { .. }));
        }
        let pending = PendingRef {
            span,
            label: label.to_string(),
            item: RefTarget::Item(sig.item.clone()),
            type_args,
        };
        self.body.references.insert(span, pending);
        Some(ty)
    }

    /// Record `pending` with every type argument resolved, or report the first
    /// binder whose argument still contains an unbound inference variable.
    pub(super) fn finish_reference(&mut self, pending: &PendingRef, reported: &mut HashSet<InferId>) {
        let mut unresolved = false;
        for (binder, arg) in &pending.type_args {
            let mut ids = Vec::new();
            self.infer.unbound_ids(arg, &mut ids);
            if !ids.is_empty() {
                unresolved = true;
            }
            if ids.iter().any(|id| !reported.contains(id)) {
                for (_, arg) in &pending.type_args {
                    self.infer.unbound_ids(arg, &mut ids);
                }
                reported.extend(ids);
                self.err(
                    pending.span,
                    format!(
                        "cannot infer type argument {binder} for {}; annotate the expected type",
                        pending.label
                    ),
                );
                return;
            }
        }
        if unresolved {
            return;
        }
        let type_args: Vec<Type> = pending.type_args.iter()
            .map(|(_, arg)| self.infer.resolve(arg))
            .collect();
        if let RefTarget::Item(callee) | RefTarget::Variant(callee, ..) = &pending.item {
            if !type_args.is_empty() {
                self.instantiations.push(Instantiation {
                    caller: self.generic.as_ref().map(|(item, _)| item.clone()),
                    callee: callee.clone(),
                    type_args: pending.type_args.iter().map(|(name, _)| name.clone()).zip(type_args.clone()).collect(),
                    span: pending.span,
                    label: pending.label.clone(),
                });
            }
        }
        match &pending.item {
            RefTarget::Item(item) => {
                self.refs.insert(pending.span, ItemRef { item: item.clone(), type_args });
            }
            RefTarget::Local(decl) => {
                self.local_refs.insert(pending.span, LocalRef { decl: *decl, type_args });
            }
            RefTarget::Variant(item, call, index) => {
                self.dispatch.insert((*call, *index), ItemRef { item: item.clone(), type_args });
            }
        }
    }

    /// Type check a call to a function taking a template (`format`, `print`, `println`)
    /// whose literal template has positional holes or that passes further arguments:
    /// one argument fills each `{}` in order, and is formatted as `string(x)` formats it.
    /// `None` when the call is an ordinary one.
    fn check_template_call(&mut self, callee: &Expr, callee_type: &Type, args: &[Expr], span: Span) -> Option<Option<Type>> {
        let mut head = callee;
        while let ExprKind::Group(inner) = &head.kind {
            head = inner;
        }
        let RefTarget::Item(item) = &self.body.references.get(&head.span)?.item else {
            return None;
        };
        if !crate::stdlib::takes_template(item) {
            return None;
        }
        let (template, rest) = args.split_first()?;
        let Type::Func { return_type, .. } = callee_type else {
            unreachable!("a template function has a function type");
        };
        let positional = match &template.kind {
            ExprKind::Interpolated(parts) => {
                let (string, positional) = self.check_template(parts, template.span);
                if let Some(string) = string {
                    self.body.spans.push(template.span);
                    self.types.insert(template.span, string);
                }
                positional
            }
            _ if rest.is_empty() => return None,
            ExprKind::Str(_) => {
                self.check_expr(template);
                Vec::new()
            }
            _ => {
                self.err(template.span, "a template with further arguments must be a string literal");
                return Some(None);
            }
        };
        for (index, arg) in rest.iter().enumerate() {
            if let Some(ty) = self.check_expr(arg) {
                let spec = positional.get(index).and_then(|(_, spec)| spec.as_ref());
                self.formattable(ty, arg.span, spec);
            }
        }
        if positional.len() != rest.len() {
            let message = match (positional.len(), rest.len()) {
                (holes, args) if holes > args => format!(
                    "{holes} `{{}}` hole{} but {args} argument{} to fill them",
                    if holes == 1 { "" } else { "s" },
                    if args == 1 { "" } else { "s" }
                ),
                (holes, args) => format!(
                    "{args} argument{} but {holes} `{{}}` hole{} to fill",
                    if args == 1 { "" } else { "s" },
                    if holes == 1 { "" } else { "s" }
                ),
            };
            self.err(span, message);
        }
        Some(Some((**return_type).clone()))
    }

    /// Type check `CString(s)`, a NUL-terminated copy of the string `s`.
    fn check_c_string_conversion(&mut self, c_string: Type, args: &[Expr], span: Span) -> Option<Type> {
        let [arg] = args else {
            self.err(span, format!("conversion to CString takes exactly one argument, found {}", args.len()));
            return None;
        };
        let arg_type = self.check_expr(arg)?;
        let string = Type::Primitive("string".to_string());
        if self.infer.unify(&arg_type, &string).is_err() {
            let shown = self.shown_type(&arg_type);
            self.err(arg.span, format!("cannot convert value of type {shown} to CString; source must be string"));
        }
        Some(c_string)
    }

    /// Type check a conversion `T(value)` to the type parameter `T`, which must be numeric,
    /// from a number.
    fn check_param_conversion(&mut self, name: &str, args: &[Expr], span: Span) -> Option<Type> {
        let [arg] = args else {
            self.err(span, format!("conversion to {name} takes exactly one argument, found {}", args.len()));
            return None;
        };
        let target = Type::TypeParam(name.to_string());
        self.expected = None;
        let arg_type = self.check_expr(arg)?;
        let site = || PredicateSite::Conversion(name.to_string());
        self.predicate(PredicateKind::Numeric, target.clone(), span, site());
        self.predicate(PredicateKind::Numeric, arg_type, arg.span, site());
        Some(target)
    }

    /// The enum `callee` names, as `Color` or `geo.Color`, when it names one and not a value.
    fn enum_named(&self, callee: &Expr) -> Option<Type> {
        let not_value = |name: &str| self.lookup_var(name).is_none() && !self.globals.vars.contains_key(name);
        match &callee.kind {
            ExprKind::Ident(name) if not_value(name) => self.globals.lookup_enum(name),
            ExprKind::Field { target, name, .. } => match &target.kind {
                ExprKind::Ident(module) if not_value(module) => self.modules.get(module)?.lookup_enum(name),
                _ => None,
            },
            _ => None,
        }
    }

    /// Type check a conversion `E(n)` of an integer to the enumeration `E`: the variant
    /// whose value is `n`, if there is one, so a `Maybe E`.
    fn check_enum_conversion(&mut self, callee: &Expr, target: Type, args: &[Expr], span: Span) -> Option<Type> {
        let [arg] = args else {
            self.err(span, format!("conversion to {target} takes exactly one argument, found {}", args.len()));
            return None;
        };
        let Type::Enum { id, .. } = &target else { unreachable!("an enum's type") };
        if self.globals.defs.enums.get(id).is_some_and(|def| def.values.is_none()) {
            self.err(span, format!("cannot convert to {target}: only an enum without payloads or type parameters converts from an integer"));
            return None;
        }
        // The callee's recorded type marks the call as a conversion for lowering.
        self.check_expr(callee)?;
        self.expected = None;
        let arg_type = self.check_expr(arg)?;
        self.predicate(PredicateKind::Integer, arg_type, arg.span, PredicateSite::Conversion(target.to_string()));
        Some(crate::builtins::maybe(target))
    }

    /// Type check an explicit conversion `T(value)`: to a numeric type from any numeric
    /// type (to an integer type also from a `char` or an enumeration, and to `u64` from a
    /// pointer, its address), or to `string` from any value, which it formats. The result
    /// is `T`.
    fn check_conversion(&mut self, name: &str, args: &[Expr], span: Span) -> Option<Type> {
        if args.len() != 1 {
            self.err(
                span,
                format!("conversion to {name} takes exactly one argument, found {}", args.len()),
            );
            return None;
        }
        self.expected = None;
        let arg_type = self.check_expr(&args[0])?;
        let kind = match name {
            "string" => PredicateKind::Formattable,
            // A char is made from an integer and unmade into one.
            "char" => PredicateKind::Integer,
            _ if crate::types::is_float_name(name) => PredicateKind::Numeric,
            _ => PredicateKind::Converts(name.to_string()),
        };
        self.predicate(kind, arg_type, args[0].span, PredicateSite::Conversion(name.to_string()));
        Some(Type::Primitive(name.to_string()))
    }

    pub(super) fn solve_variant(
        &mut self, subject: &Type, name: &str, result: &Type,
        payload: Option<&[(Type, Span)]>, bare: bool, span: Span,
    ) {
        let slots = self.globals.defs.payload(subject, name);
        let Type::Enum { id, .. } = subject else {
            self.err(span, format!("cannot infer sum type for bare variant {name}; qualify it as Type.{name} or add a type annotation"));
            return;
        };
        let Some(slots) = slots else {
            let message = if bare {
                format!("cannot infer sum type for bare variant {name}; qualify it as Type.{name} or add a type annotation")
            } else {
                format!("{name} is not a variant of sum type {}", id.name)
            };
            self.err(span, message);
            return;
        };
        if self.abstract_here(id, span) {
            return;
        }
        let actual = if let Some(args) = payload {
            if args.len() != slots.len() {
                self.err(span, format!("variant {}.{name} expects {} argument(s), got {}", id.name, slots.len(), args.len()));
                return;
            }
            for (i, ((arg, arg_span), slot)) in args.iter().zip(&slots).enumerate() {
                if self.infer.unify(slot, arg).is_err() {
                    let (expected, found) = self.shown_pair(slot, arg);
                    self.err(*arg_span, format!(
                        "argument {} to variant {}.{name} type mismatch: expected {expected}, found {found}", i + 1, id.name
                    ));
                    return;
                }
            }
            subject.clone()
        } else if slots.is_empty() {
            subject.clone()
        } else {
            Type::Func { return_type: Box::new(subject.clone()), param_types: slots }
        };
        if payload.is_none() && !self.check_deferred_call(span, &actual) {
            return;
        }
        if self.infer.unify(result, &actual).is_err() {
            let (expected, found) = self.shown_pair(result, &actual);
            self.err(span, format!("variant type mismatch: expected {expected}, found {found}"));
        }
    }

    fn variant_subject(&mut self, sum: &Type) -> Type {
        let Type::Enum { id, type_args } = sum else {
            unreachable!("a qualified variant has a sum type");
        };
        if !type_args.is_empty() {
            return sum.clone();
        }
        let params = self.globals.defs.type_params(sum).to_vec();
        let subst = self.fresh_subst(&params);
        Type::Enum {
            id: id.clone(),
            type_args: params.iter().map(|param| subst[param].clone()).collect(),
        }
    }

    pub(super) fn bare_variant_subject(&mut self, expected: Option<Type>) -> Type {
        match expected.map(|ty| self.infer.resolve(&ty)) {
            Some(ty @ (Type::Enum { .. } | Type::Infer(_))) => ty,
            Some(Type::Func { return_type, .. }) => *return_type,
            _ => self.infer.fresh(InferKind::General),
        }
    }

    pub(super) fn defer_variant(
        &mut self, subject: Type, name: &str, payload: Option<Vec<(Type, Span)>>,
        bare: bool, span: Span,
    ) -> Type {
        let result = if payload.is_some() { subject.clone() } else { self.infer.fresh(InferKind::General) };
        self.body.obligations.push(Obligation {
            subject,
            span,
            kind: ObligationKind::Variant { name: name.to_string(), result: result.clone(), payload, bare },
        });
        result
    }

    fn variant_arguments(&mut self, args: &[Expr]) -> Option<Vec<(Type, Span)>> {
        let mut payload = Vec::with_capacity(args.len());
        for arg in args {
            self.expected = None;
            payload.push((self.check_expr(arg)?, arg.span));
        }
        Some(payload)
    }

    /// Type check a bare variant access `Enum.Variant`. A payload-free variant is a
    /// complete value of the sum type; a variant with a payload yields its
    /// constructor as a function type.
    pub(super) fn check_variant_access(&mut self, sum: &Type, variant: &str, span: Span) -> Option<Type> {
        let subject = self.variant_subject(sum);
        Some(self.defer_variant(subject, variant, None, false, span))
    }

    /// Type check a variant construction `Enum.Variant(args)`, inferring a generic
    /// sum type's arguments by unifying each payload slot against its argument.
    fn check_variant_construction(
        &mut self,
        sum: &Type,
        variant: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<Type> {
        let subject = self.variant_subject(sum);
        let payload = self.variant_arguments(args)?;
        Some(self.defer_variant(subject, variant, Some(payload), false, span))
    }
}

/// The advice for passing a static array where an array is expected: slicing shares it.
fn slice_hint(expected: &Type, found: &Type) -> &'static str {
    match (expected, found) {
        (Type::Array(a), Type::StaticArray(b, _)) if a.equals(b) => "; slice it with `[..]` to pass it as an array",
        _ => "",
    }
}
