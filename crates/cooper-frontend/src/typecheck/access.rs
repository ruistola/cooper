//! Struct construction, member and element access, and assignment.

use super::*;

impl<'g> TypeChecker<'g> {
    pub(super) fn check_struct_literal(&mut self, target: &Expr, members: &[MemberInit]) -> Option<Type> {
        let target_type = self.check_expr(target)?;
        let Type::Struct { id, type_args } = &target_type else {
            self.err(
                target.span,
                format!("expression of type {target_type} cannot be used as a struct"),
            );
            return None;
        };
        let id = id.clone();
        if self.abstract_here(&id, target.span) {
            return None;
        }
        let name = id.name.clone();
        // A generic struct's members constrain fresh variables for its type arguments.
        let type_params = self.globals.defs.type_params(&target_type).to_vec();
        let is_generic = !type_params.is_empty() && type_args.is_empty();
        let subst = if is_generic { self.fresh_subst(&type_params) } else { HashMap::new() };
        let struct_members: Vec<_> = self.globals.defs.struct_members(&target_type)
            .unwrap_or_default().into_iter()
            .map(|(name, ty)| (name, ty.substitute(&subst)))
            .collect();
        let mut assigned: HashSet<String> = HashSet::new();
        for member in members {
            let Some((_, member_type)) = struct_members.iter().find(|(name, _)| name == &member.name)
            else {
                self.err(
                    member.span,
                    format!("{} is not a member of struct {name}", member.name),
                );
                continue;
            };
            if !assigned.insert(member.name.clone()) {
                self.err(
                    member.span,
                    format!("struct member {} assigned multiple times", member.name),
                );
                continue;
            }
            let Some(value_type) = self.check_expr_expecting(&member.value, Some(member_type.clone()))
            else {
                continue;
            };
            if self.infer.unify(member_type, &value_type).is_err() {
                let (value_type_shown, member_type_shown) = self.shown_pair(&value_type, member_type);
                let message = if is_generic {
                    format!("cannot assign {value_type_shown} to member {} of generic struct {name}", member.name)
                } else {
                    format!("cannot assign {value_type_shown} to {member_type_shown} of struct member {}", member.name)
                };
                self.err(member.value.span, message);
            }
        }
        if self.globals.defs.is_extern_union(&target_type) {
            if assigned.len() != 1 {
                self.err(target.span, format!("a literal of extern union {name} sets exactly one member"));
            }
        } else {
            for (member_name, _) in &struct_members {
                if !assigned.contains(member_name) {
                    self.err(target.span, format!("struct member {member_name} is not assigned a value"));
                }
            }
        }
        if is_generic {
            return self.instantiate_struct(&id, &type_params, &subst, target.span);
        }
        Some(target_type)
    }

    fn instantiate_struct(
        &mut self,
        id: &TypeId,
        type_params: &[String],
        subst: &HashMap<String, Type>,
        span: Span,
    ) -> Option<Type> {
        let mut type_args = Vec::with_capacity(type_params.len());
        for param in type_params {
            let Some(arg) = subst.get(param) else {
                self.err(
                    span,
                    format!("cannot infer type argument {param} for generic struct {}", id.name),
                );
                return None;
            };
            type_args.push(arg.clone());
        }
        Some(Type::Struct {
            id: id.clone(),
            type_args,
        })
    }

    pub(super) fn check_field(&mut self, target: &Expr, field: &str, span: Span) -> Option<Type> {
        if let ExprKind::Ident(name) = &target.kind {
            let names_type = (is_numeric_name(name) || self.type_params.contains(name))
                && self.lookup_var(name).is_none()
                && !self.globals.vars.contains_key(name);
            if names_type {
                return self.check_limit(name, field, span);
            }
        }
        let target_type = self.check_expr(target)?;
        let effective = match &target_type {
            Type::Pointer(elem) => elem.as_ref(),
            _ => &target_type,
        };
        if !self.infer.is_bound(effective) {
            let result = self.infer.fresh(InferKind::General);
            self.body.obligations.push(Obligation {
                subject: target_type,
                span,
                kind: ObligationKind::Field { name: field.to_string(), result: result.clone(), target_span: target.span },
            });
            return Some(result);
        }
        // A type name (`Shape.Circle`, `geo.Shape.Circle`) names a variant or `VARIANTS`; a value
        // (`shape.area()`) may call a method across its variants.
        let type_name = match &target.kind {
            ExprKind::Ident(name) => self.lookup_var(name).is_none() && self.globals.enum_id(name).is_some(),
            // Imported types are in the symbol table by their qualified name.
            ExprKind::Field { target, name, .. } => match &target.kind {
                ExprKind::Ident(module) => self.lookup_var(module).is_none() && self.globals.enum_id(&format!("{module}.{name}")).is_some(),
                _ => false,
            },
            _ => false,
        };
        self.resolve_field(target_type, field, span, target.span, type_name)
    }

    pub(super) fn resolve_field(
        &mut self, mut target_type: Type, field: &str, span: Span,
        target_span: Span,
        type_name: bool,
    ) -> Option<Type> {
        // A member access whose base is a module reference selects an exported item,
        // distinct from struct-field and variant access.
        if let Type::Module(module) = &target_type {
            let module = module.clone();
            return self.check_module_access(&module, field, span);
        }
        // A member access whose base is a sum type names a variant constructor.
        if matches!(target_type, Type::Enum { .. }) {
            if type_name && field == "VARIANTS" {
                return self.check_variants(&target_type, span);
            }
            if type_name || self.globals.defs.payload(&target_type, field).is_some() {
                return self.check_variant_access(&target_type, field, span);
            }
            return self.check_enum_method(&target_type, field, span);
        }
        // Auto-deref: `p.field` works transparently through a pointer-to-struct.
        if let Type::Pointer(elem) = target_type {
            target_type = *elem;
        }
        if matches!(target_type, Type::Enum { .. }) {
            return self.check_enum_method(&target_type, field, span);
        }
        // An array exposes a compiler-blessed method set (`xs.length()`, `xs.push(v)`, …)
        // rather than data fields; these resolve by name against the builtin registry.
        if let Type::StaticArray(..) = &target_type {
            if field == "length" {
                return Some(crate::builtins::array_method(field, &Type::Unit).expect("arrays have a length"));
            }
            self.err(span, format!("{field} is not a method of static array type {target_type}; it has only length()"));
            return None;
        }
        if let Type::Array(elem) = &target_type {
            if let Some(method) = crate::builtins::array_method(field, elem) {
                return Some(method);
            }
        }
        if let Some(owner) = crate::stdlib::builtin_owner(&target_type) {
            if let Some(method) = crate::builtins::primitive_method(&owner.name, field) {
                return Some(method);
            }
            // The rest are declared in the type's home modules.
            if let Some(sig) = self.globals.lookup_method(&owner, field) {
                let sig = sig.clone();
                let label = format!("method {field}");
                return self.reference(span, &sig, &label, Some(&target_type));
            }
            self.err(span, format!("{field} is not a method of {target_type}"));
            return None;
        }
        let Type::Struct { id, .. } = &target_type else {
            self.err(
                target_span,
                format!("expression of type {target_type} cannot be used as a struct"),
            );
            return None;
        };
        let name = &id.name;
        if let Some(member_type) = self.globals.defs.member(&target_type, field) {
            if self.abstract_here(id, span) {
                return None;
            }
            return Some(member_type);
        }
        // Not a data field: fall back to a method on this struct type. A bound
        // method has its receiver stripped, so it is usable wherever a matching
        // function type is expected.
        if let Some(sig) = self.globals.lookup_method(id, field) {
            let sig = sig.clone();
            let label = format!("method {field}");
            return self.reference(span, &sig, &label, Some(&target_type));
        }
        self.err(span, format!("{field} is not a member of struct {name}"));
        None
    }

    /// A method `name` called on a sum type's value: every variant must carry one payload,
    /// a struct whose method `name` takes its receiver by value, and all of them must
    /// agree on the signature. The call branches on the variant, so each variant's method is
    /// recorded for lowering. Returns the shared signature.
    fn check_enum_method(&mut self, sum: &Type, name: &str, span: Span) -> Option<Type> {
        let Type::Enum { id, .. } = sum else {
            unreachable!("checked by the caller");
        };
        let enum_name = id.name.clone();
        let mut shared: Option<Type> = None;
        for (index, variant) in self.globals.defs.variant_order(sum).to_vec().into_iter().enumerate() {
            let payload = self.globals.defs.payload(sum, &variant).unwrap_or_default();
            let method = match payload.as_slice() {
                [owner @ Type::Struct { id, .. }] => {
                    self.globals.lookup_method(id, name).cloned().map(|sig| (sig, owner.clone()))
                }
                _ => None,
            };
            let Some((sig, owner)) = method else {
                self.err(span, format!("not all variants of {enum_name} define {name}: variant {variant} does not"));
                return None;
            };
            if sig.by_pointer {
                self.err(span, format!(
                    "method {name} of variant {variant} takes a pointer receiver; a method called across the variants of {enum_name} takes its receiver by value"
                ));
                return None;
            }
            let type_args: Vec<_> = sig.type_params.iter()
                .map(|param| (param.clone(), self.infer.fresh(InferKind::General)))
                .collect();
            let subst = type_args.iter().cloned().collect();
            if let Some(template) = &sig.receiver {
                let _ = self.infer.unify(&template.substitute(&subst), &owner);
            }
            let ty = self.infer.resolve(&sig.ty.substitute(&subst));
            self.body.dispatches.push(PendingRef {
                span,
                label: format!("method {name} of variant {variant}"),
                item: RefTarget::Variant(sig.item.clone(), span, index),
                type_args,
            });
            match &shared {
                None => shared = Some(ty),
                Some(first) if self.infer.unify(first, &ty).is_err() => {
                    let (first, other) = self.shown_pair(first, &ty);
                    self.err(span, format!(
                        "the variants of {enum_name} define {name} with different signatures: {first} and {other}"
                    ));
                    return None;
                }
                Some(_) => {}
            }
        }
        if shared.is_none() {
            self.err(span, format!("{enum_name} has no variants to call {name} on"));
        }
        shared
    }

    /// Index syntax is a built-in-array privilege: `a[i]` reads and `a[i] = v` writes an
    /// array element at an integer index. User-defined collections are not indexable and
    /// expose ordinary methods (`at`, `set`, …) instead; array method-call forms
    /// (`xs.length()`, `xs.push(v)`) go through the builtins registry via `check_field`.
    pub(super) fn check_index(&mut self, array: &Expr, index: &Expr) -> Option<Type> {
        let array_type = self.check_expr(array)?;
        // Index syntax is a built-in-array privilege: `a[i]` reads like `a.get(i)` but
        // takes an index of any integer type. User-defined collections are not
        // indexable — they expose ordinary methods (`at`, `set`, …), visibly userspace.
        let Some(element) = self.array_element(&array_type) else {
            let shown = self.shown_type(&array_type);
            self.err(array.span, format!("type {shown} cannot be indexed"));
            return None;
        };
        self.check_index_value(index)?;
        Some(element)
    }

    /// Index and slice bounds require an integer type; literal widths follow their uses.
    fn check_index_value(&mut self, index: &Expr) -> Option<Type> {
        let index_type = self.check_expr(index)?;
        self.predicate(PredicateKind::Integer, index_type.clone(), index.span, PredicateSite::Index);
        Some(index_type)
    }

    /// Check a slice `array[start..end]`: the array must be a built-in array and the
    /// bounds integers. A slice is an array of the same type sharing the elements.
    pub(super) fn check_slice(&mut self, array: &Expr, start: Option<&Expr>, end: Option<&Expr>) -> Option<Type> {
        let array_type = self.check_expr(array)?;
        let elem = self.array_element(&array_type);
        if elem.is_none() && !self.is_string(&array_type) {
            let shown = self.shown_type(&array_type);
            self.err(array.span, format!("type {shown} cannot be sliced"));
            return None;
        }
        for bound in start.into_iter().chain(end) {
            self.check_index_value(bound)?;
        }
        let array_type = self.through_pointer(&array_type);
        let Some(elem) = elem.filter(|_| matches!(array_type, Type::StaticArray(..))) else {
            return Some(array_type);
        };
        // A slice shares the array's elements, so the array must be stored somewhere.
        if !self.is_addressable(array) {
            self.err(
                array.span,
                "cannot slice an array that is not stored in a variable; assign it to one first",
            );
            return None;
        }
        Some(Type::Array(Box::new(elem)))
    }

    /// `ty.MIN` or `ty.MAX`, for the numeric type or type parameter `ty`. A type parameter's limit
    /// is the instantiation's, filled in after monomorphization; it requires a numeric type.
    fn check_limit(&mut self, ty: &str, field: &str, span: Span) -> Option<Type> {
        if self.type_params.contains(ty) {
            if !matches!(field, "MIN" | "MAX") {
                self.err(span, crate::consts::no_limit(ty, field));
                return None;
            }
            let param = Type::TypeParam(ty.to_string());
            self.predicate(PredicateKind::Numeric, param.clone(), span, PredicateSite::Limit(field.to_string()));
            return Some(param);
        }
        let Some(value) = crate::consts::limit(ty, field) else {
            self.err(span, crate::consts::no_limit(ty, field));
            return None;
        };
        self.constants.insert(span, value);
        Some(Type::Primitive(ty.to_string()))
    }

    /// `E.VARIANTS`: a constant static array of the enumeration `E`'s variants.
    fn check_variants(&mut self, sum: &Type, span: Span) -> Option<Type> {
        let Type::Enum { id, .. } = sum else { unreachable!("an enum's type") };
        let def = self.globals.defs.enums.get(id)?;
        if def.values.is_none() {
            self.err(span, format!("{sum} has no VARIANTS: {}", crate::consts::NO_VARIANTS));
            return None;
        }
        let constant = crate::consts::variants(sum.clone(), &def.variant_order);
        self.constants.insert(span, constant.value);
        Some(constant.ty)
    }

    pub(super) fn check_address_of(&mut self, operand: &Expr, span: Span) -> Option<Type> {
        // A slice already shares its array's elements, so there is nothing to address.
        if let ExprKind::Slice { .. } = &operand.kind {
            self.err(
                span,
                "a slice already shares its array's elements; write `a[lo..hi]`, or `a[lo..hi].copy()` for a copy",
            );
            return None;
        }
        // Type-check the operand first so addressability can consult its type (the
        // receiver of an index must be a built-in array). A well-typed operand is
        // re-probed without emitting further diagnostics.
        let operand_type = self.check_expr(operand)?;
        if !self.is_addressable(operand) {
            self.err(span, "cannot take the address of a non-addressable expression");
            return None;
        }
        Some(Type::Pointer(Box::new(operand_type)))
    }

    pub(super) fn check_deref(&mut self, operand: &Expr) -> Option<Type> {
        let operand_type = self.check_expr(operand)?;
        let elem = self.infer.fresh(InferKind::General);
        if self.infer.unify(&operand_type, &Type::Pointer(Box::new(elem.clone()))).is_err() {
            let shown = self.shown_type(&operand_type);
            self.err(operand.span, format!("cannot dereference non-pointer type {shown}"));
            return None;
        }
        Some(elem)
    }

    /// Whether an expression denotes a storage location whose address can be taken.
    /// Temporaries (literals, call results, arithmetic) are not addressable. Indexing is
    /// a place only on a built-in array, whose element lives in the backing buffer.
    fn is_addressable(&mut self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Ident(name) => match self.scopes.iter().rev().find_map(|scope| scope.get(name)) {
                Some(binding) => binding.constant.is_none(),
                None => self.globals.vars.contains_key(name),
            },
            ExprKind::Deref(_) => true,
            ExprKind::Field { target, .. } => match self.check_expr(target) {
                Some(Type::Pointer(_)) => true,
                Some(Type::Module(_)) => self.variables.contains_key(&expr.span),
                Some(_) => self.is_addressable(target),
                None => false,
            },
            ExprKind::Index { array, .. } => match self.check_expr(array) {
                Some(Type::Array(_) | Type::Pointer(_)) => true,
                Some(Type::StaticArray(..)) => self.is_addressable(array),
                _ => false,
            },
            ExprKind::Group(inner) => self.is_addressable(inner),
            _ => false,
        }
    }

    /// Whether an assignment can write to `expr`: an addressable place, or a tuple of them.
    fn is_assignable(&mut self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Tuple(elems) => elems.iter().all(|elem| self.is_assignable(elem)),
            _ => self.is_addressable(expr),
        }
    }

    pub(super) fn check_assign(&mut self, op: AssignOp, target: &Expr, value: &Expr) -> Option<Type> {
        // `a[i] = v` writes an array element through the built-in index sugar; only a
        // built-in array is index-assignable.
        if let ExprKind::Index { array, index } = &target.kind {
            return self.check_index_assign(op, array, index, value, target.span);
        }
        let target_type = self.check_expr(target)?;
        if !self.is_assignable(target) {
            match &target.kind {
                ExprKind::Ident(name) | ExprKind::Field { name, .. } if self.constants.contains_key(&target.span) => {
                    self.err(target.span, format!("cannot assign to constant {name}"))
                }
                _ => self.err(target.span, "cannot assign to a non-addressable expression"),
            }
            return None;
        }
        // The hint supplies a bare variant's subject; assignment equality constrains
        // the value's type, including literal variables.
        self.expected = Some(target_type.clone());
        let value_type = self.check_expr(value)?;
        self.check_assign_op(op, &target_type, &value_type, target.span);
        Some(target_type)
    }

    /// Check an index assignment `a[i] <op>= v`: the receiver must be a built-in array,
    /// the index is an integer, and a compound operator relates the element and value.
    fn check_index_assign(
        &mut self,
        op: AssignOp,
        array: &Expr,
        index: &Expr,
        value: &Expr,
        span: Span,
    ) -> Option<Type> {
        let recv = self.check_expr(array)?;
        let Some(element) = self.array_element(&recv) else {
            let shown = self.shown_type(&recv);
            self.err(span, format!("type {shown} cannot be assigned by index"));
            return None;
        };
        self.check_index_value(index)?;
        if matches!(recv, Type::StaticArray(..)) && !self.is_addressable(array) {
            let mut root = array;
            while let ExprKind::Index { array, .. } | ExprKind::Group(array) = &root.kind {
                root = array;
            }
            match &root.kind {
                ExprKind::Ident(name) | ExprKind::Field { name, .. } if self.constants.contains_key(&root.span) => {
                    self.err(span, format!("cannot assign to constant {name}"))
                }
                _ => self.err(span, "cannot assign to an element of a static array that is not stored in a variable"),
            }
            return None;
        }
        self.expected = Some(element.clone());
        let value_type = self.check_expr(value)?;
        self.check_assign_op(op, &element, &value_type, span);
        Some(element)
    }

    /// Apply an assignment operator's type rule, reporting a diagnostic on mismatch. A
    /// plain assignment requires equal types. A compound operator follows its binary
    /// operator: two values of one numeric type, or two strings for `+=`.
    fn check_assign_op(&mut self, op: AssignOp, target_type: &Type, value_type: &Type, span: Span) {
        if self.infer.unify(target_type, value_type).is_err() {
            let (value_shown, target_shown) = self.shown_pair(value_type, target_type);
            let message = match op {
                AssignOp::Assign => format!("cannot assign {value_shown} to {target_shown}"),
                _ => format!("invalid operands for {}: {target_shown} and {value_shown}", op.symbol()),
            };
            self.err(span, message);
            return;
        }
        let kind = match op {
            AssignOp::Assign => return,
            AssignOp::Add => PredicateKind::Addable,
            AssignOp::Sub | AssignOp::Mul | AssignOp::Div | AssignOp::Rem => PredicateKind::Numeric,
        };
        self.predicate(kind, target_type.clone(), span, PredicateSite::Assignment(op, value_type.clone()));
    }
}
