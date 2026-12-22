use std::collections::{HashMap, HashSet};
use std::fmt;

/// The identity of a declared struct or sum type: the dotted path of its defining
/// module and its declared name. Two declarations are the same type exactly when
/// their identities match, however an import spells them locally.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TypeId {
    pub module: String,
    pub name: String,
}

/// A struct declaration's body: its type parameters and its members in declaration
/// order, their types written in terms of those parameters. The order is the struct's
/// layout: no pass reorders it.
#[derive(Debug, Clone, Default)]
pub struct StructDef {
    pub type_params: Vec<String>,
    pub members: Vec<(String, Type)>,
    /// An `extern union`: its members overlap, each at offset zero.
    pub extern_union: bool,
    /// Declared in a `#private` file: abstract outside its module.
    pub private: bool,
}

/// A sum type declaration's body: its type parameters and its variants' payload
/// types, with the variants' declaration order.
#[derive(Debug, Clone, Default)]
pub struct EnumDef {
    pub type_params: Vec<String>,
    pub variants: HashMap<String, Vec<Type>>,
    pub variant_order: Vec<String>,
    /// The integer of each variant, in `variant_order`, for an enumeration: an enum without
    /// payloads or type parameters.
    pub values: Option<Vec<i128>>,
    /// Declared in a `#private` file: abstract outside its module.
    pub private: bool,
}

/// Every struct and sum type definition known to the compilation, keyed by
/// identity. A [`Type`] names a declaration by [`TypeId`] only; its members and
/// variants are read here, substituted by the type's arguments.
#[derive(Debug, Clone, Default)]
pub struct TypeDefs {
    pub structs: HashMap<TypeId, StructDef>,
    pub enums: HashMap<TypeId, EnumDef>,
}

impl TypeDefs {
    /// Whether the struct or sum type `id` is abstract in `module`: declared in a
    /// `#private` file of another module, so its members and variants are out of reach.
    pub fn is_abstract_in(&self, id: &TypeId, module: &str) -> bool {
        let private = match self.structs.get(id) {
            Some(def) => def.private,
            None => self.enums.get(id).is_some_and(|def| def.private),
        };
        private && id.module != module
    }

    /// The type parameters of the struct or sum type `ty` names, or none for any
    /// other type.
    pub fn type_params(&self, ty: &Type) -> &[String] {
        match ty {
            Type::Struct { id, .. } => self.structs.get(id).map_or(&[], |d| &d.type_params),
            Type::Enum { id, .. } => self.enums.get(id).map_or(&[], |d| &d.type_params),
            _ => &[],
        }
    }

    /// The members of struct type `ty` in declaration order, substituted by its type
    /// arguments (a template's members keep their type parameters). `None` when `ty`
    /// is no struct.
    pub fn struct_members(&self, ty: &Type) -> Option<Vec<(String, Type)>> {
        let Type::Struct { id, type_args } = ty else {
            return None;
        };
        let def = self.structs.get(id)?;
        let subst = binding(&def.type_params, type_args);
        Some(
            def.members
                .iter()
                .map(|(name, t)| (name.clone(), t.substitute(&subst)))
                .collect(),
        )
    }

    /// The type of member `name` of struct type `ty`, substituted by its arguments.
    pub fn member(&self, ty: &Type, name: &str) -> Option<Type> {
        let Type::Struct { id, type_args } = ty else {
            return None;
        };
        let def = self.structs.get(id)?;
        let (_, member) = def.members.iter().find(|(n, _)| n == name)?;
        Some(member.substitute(&binding(&def.type_params, type_args)))
    }

    /// Whether `ty` is an `extern union`.
    pub fn is_extern_union(&self, ty: &Type) -> bool {
        matches!(ty, Type::Struct { id, .. } if self.structs.get(id).is_some_and(|d| d.extern_union))
    }

    /// The payload of `variant` of sum type `ty`, substituted by its arguments.
    pub fn payload(&self, ty: &Type, variant: &str) -> Option<Vec<Type>> {
        let Type::Enum { id, type_args } = ty else {
            return None;
        };
        let def = self.enums.get(id)?;
        let subst = binding(&def.type_params, type_args);
        let slots = def.variants.get(variant)?;
        Some(slots.iter().map(|t| t.substitute(&subst)).collect())
    }

    /// The variant names of sum type `ty` in declaration order, or none for any
    /// other type.
    pub fn variant_order(&self, ty: &Type) -> &[String] {
        match ty {
            Type::Enum { id, .. } => self.enums.get(id).map_or(&[], |d| &d.variant_order),
            _ => &[],
        }
    }
}

/// Pair declared type parameters with type arguments as a substitution. A template
/// (no arguments) yields an empty substitution, leaving its parameters in place.
fn binding(params: &[String], args: &[Type]) -> HashMap<String, Type> {
    params.iter().cloned().zip(args.iter().cloned()).collect()
}

/// An inference variable's table index and diagnostic class. The class is a hint
/// for display; the inference table owns the variable's current class and binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InferId(pub(crate) u32);

/// A type in the Cooper language. A closed `enum` replaces the Go `Type`
/// interface, so every `match` over it is checked for exhaustiveness at compile
/// time — the class of "forgot a variant" bugs becomes a build error.
#[derive(Debug, Clone)]
pub enum Type {
    /// Placeholder for a binding whose type the checker infers later (walrus and
    /// tuple-destructuring bindings). It satisfies identifier-existence checks
    /// during the resolve pass and never participates in a real equality check.
    Unknown,
    /// A variable solved by the body's inference table before lowering.
    Infer(InferId),
    Unit,
    Primitive(String),
    Array(Box<Type>),
    /// A fixed-length array stored inline: `T[N]`. Assigning or passing one copies it;
    /// slicing it yields an `Array` sharing its elements.
    StaticArray(Box<Type>, u64),
    Pointer(Box<Type>),
    /// The type of the `nil` literal, compatible with any pointer type.
    Nil,
    Tuple(Vec<Type>),
    Func {
        return_type: Box<Type>,
        param_types: Vec<Type>,
    },
    /// A declared struct, by identity. Its members live in the [`TypeDefs`] table,
    /// so a struct may refer to itself (through a pointer or array). An empty
    /// `type_args` on a generic struct denotes its uninstantiated template.
    Struct {
        id: TypeId,
        type_args: Vec<Type>,
    },
    /// A declared sum type, by identity; its variants live in the [`TypeDefs`] table.
    Enum {
        id: TypeId,
        type_args: Vec<Type>,
    },
    /// A reference to a bound type parameter, e.g. `T` inside `struct Box T`.
    /// Substitution replaces it with a concrete argument at instantiation.
    TypeParam(String),
    /// A reference to a `use`-bound module, by its local name (`io`). It is an
    /// intermediate of a qualified access: `.member` resolves it to the member's type.
    /// It is never the type of a value.
    Module(String),
}

impl Type {
    /// Structural equality with the Cooper compatibility rules: a pointer is equal
    /// to a matching-element pointer and to the untyped `nil`; `nil` is equal to
    /// itself and to any pointer; a nominal struct or sum type is equal by identity
    /// and type arguments only. Templates are never compared directly against
    /// instantiations: substitution eliminates every `TypeParam` first.
    pub fn equals(&self, other: &Type) -> bool {
        match (self, other) {
            (Type::Unknown, Type::Unknown) => true,
            (Type::Infer(a), Type::Infer(b)) => a == b,
            (Type::Unit, Type::Unit) => true,
            (Type::Primitive(a), Type::Primitive(b)) => a == b,
            (Type::Array(a), Type::Array(b)) => a.equals(b),
            (Type::StaticArray(a, n), Type::StaticArray(b, m)) => n == m && a.equals(b),
            (Type::Pointer(a), Type::Pointer(b)) => a.equals(b),
            (Type::Pointer(_), Type::Nil) => true,
            (Type::Nil, Type::Nil) => true,
            (Type::Nil, Type::Pointer(_)) => true,
            (Type::Tuple(a), Type::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.equals(y))
            }
            (
                Type::Func {
                    return_type: ra,
                    param_types: pa,
                },
                Type::Func {
                    return_type: rb,
                    param_types: pb,
                },
            ) => ra.equals(rb) && pa.len() == pb.len() && pa.iter().zip(pb).all(|(x, y)| x.equals(y)),
            (Type::Struct { id: ia, type_args: aa }, Type::Struct { id: ib, type_args: ab })
            | (Type::Enum { id: ia, type_args: aa }, Type::Enum { id: ib, type_args: ab }) => {
                ia == ib && aa.len() == ab.len() && aa.iter().zip(ab).all(|(x, y)| x.equals(y))
            }
            (Type::TypeParam(a), Type::TypeParam(b)) => a == b,
            _ => false,
        }
    }

    /// Replace every `TypeParam` in `self` according to `subst` (parameter name to
    /// concrete argument), returning the resulting type. Types with no type
    /// parameters are returned structurally unchanged.
    pub fn substitute(&self, subst: &HashMap<String, Type>) -> Type {
        match self {
            Type::TypeParam(name) => subst.get(name).cloned().unwrap_or_else(|| self.clone()),
            Type::Array(elem) => Type::Array(Box::new(elem.substitute(subst))),
            Type::StaticArray(elem, len) => Type::StaticArray(Box::new(elem.substitute(subst)), *len),
            Type::Pointer(elem) => Type::Pointer(Box::new(elem.substitute(subst))),
            Type::Tuple(elems) => {
                Type::Tuple(elems.iter().map(|e| e.substitute(subst)).collect())
            }
            Type::Func {
                return_type,
                param_types,
            } => Type::Func {
                return_type: Box::new(return_type.substitute(subst)),
                param_types: param_types.iter().map(|p| p.substitute(subst)).collect(),
            },
            Type::Struct { id, type_args } => Type::Struct {
                id: id.clone(),
                type_args: type_args.iter().map(|a| a.substitute(subst)).collect(),
            },
            Type::Enum { id, type_args } => Type::Enum {
                id: id.clone(),
                type_args: type_args.iter().map(|a| a.substitute(subst)).collect(),
            },
            Type::Unknown
            | Type::Infer(_)
            | Type::Unit
            | Type::Primitive(_)
            | Type::Nil
            | Type::Module(_) => self.clone(),
        }
    }
}

/// The signed integer types, narrowest to widest.
pub const SIGNED_INTS: [&str; 4] = ["i8", "i16", "i32", "i64"];
/// The unsigned integer types, narrowest to widest.
pub const UNSIGNED_INTS: [&str; 4] = ["u8", "u16", "u32", "u64"];
/// The floating-point types, narrowest to widest.
pub const FLOATS: [&str; 2] = ["f32", "f64"];
/// The non-numeric primitives.
pub const OTHER_PRIMITIVES: [&str; 3] = ["bool", "string", "char"];

/// The integer type of array lengths and of the positions built-in iteration exposes.
/// Signed, so `length - 1` on an empty array is -1 rather than a wrapped maximum; a
/// signed 64-bit range still exceeds any addressable size.
pub const INDEX_INT: &str = "i64";

/// The type a bare integer literal takes with no contextual type to guide it.
pub const DEFAULT_INT: &str = "i32";
/// The type a bare floating-point literal takes with no contextual type to guide it.
pub const DEFAULT_FLOAT: &str = "f32";

pub fn is_integer_name(name: &str) -> bool {
    SIGNED_INTS.contains(&name) || UNSIGNED_INTS.contains(&name)
}

pub fn is_float_name(name: &str) -> bool {
    FLOATS.contains(&name)
}

/// The least and greatest values of the integer type `name`.
pub fn integer_range(name: &str) -> (i128, i128) {
    let bits = integer_bits(name);
    if SIGNED_INTS.contains(&name) {
        (-(1 << (bits - 1)), (1 << (bits - 1)) - 1)
    } else {
        (0, (1 << bits) - 1)
    }
}

/// The bit width of the integer type `name`.
pub fn integer_bits(name: &str) -> u32 {
    match name {
        "i8" | "u8" => 8,
        "i16" | "u16" => 16,
        "i32" | "u32" => 32,
        "i64" | "u64" => 64,
        _ => unreachable!("not an integer type: {name}"),
    }
}

pub fn is_numeric_name(name: &str) -> bool {
    is_integer_name(name) || is_float_name(name)
}

/// Whether `name` denotes a built-in primitive type recognised without declaration.
pub fn is_primitive_name(name: &str) -> bool {
    is_numeric_name(name) || OTHER_PRIMITIVES.contains(&name)
}

pub fn is_unit(t: &Type) -> bool {
    matches!(t, Type::Unit)
}

pub fn is_primitive(t: &Type, name: &str) -> bool {
    matches!(t, Type::Primitive(n) if n == name)
}

pub fn is_numeric(t: &Type) -> bool {
    matches!(t, Type::Primitive(n) if is_numeric_name(n))
}

pub fn is_integer(t: &Type) -> bool {
    matches!(t, Type::Primitive(n) if is_integer_name(n))
}

pub fn is_float(t: &Type) -> bool {
    matches!(t, Type::Primitive(n) if is_float_name(n))
}

/// The first component of `t` that makes it non-comparable, or `None` when `==` is
/// defined on `t`. Equality is structural, shallow, and field-wise: primitives by
/// value (`string` by content, floats by IEEE), pointers by address, and tuples,
/// structs, and sum types (tag, then payload) when every component is comparable.
/// Functions are excluded (closure identity has no meaning), as are dynamic arrays
/// (a view's identity and its contents are both plausible readings), `extern union`s
/// (which member is current is unknown), and unconstrained
/// type parameters. The same set defines which types are hashable.
pub(crate) fn incomparable_part(t: &Type, defs: &TypeDefs) -> Option<Type> {
    let mut params = Vec::new();
    incomparable_given(t, defs, &mut params).or_else(|| params.first().map(|param| Type::TypeParam(param.clone())))
}

/// The component of `t` that makes it incomparable whatever its type parameters are, if any;
/// otherwise `t` is comparable when each parameter collected into `params` is.
pub(crate) fn incomparable_given(t: &Type, defs: &TypeDefs, params: &mut Vec<String>) -> Option<Type> {
    match t {
        Type::Unknown | Type::Unit | Type::Primitive(_) | Type::Pointer(_) | Type::Nil => None,
        Type::TypeParam(name) => {
            if !params.contains(name) {
                params.push(name.clone());
            }
            None
        }
        Type::Array(_) | Type::StaticArray(..) | Type::Func { .. } | Type::Infer(_) | Type::Module(_) => Some(t.clone()),
        Type::Tuple(elems) => elems.iter().find_map(|e| incomparable_given(e, defs, params)),
        Type::Struct { .. } if defs.is_extern_union(t) => Some(t.clone()),
        Type::Struct { .. } => defs
            .struct_members(t)?
            .iter()
            .find_map(|(_, member)| incomparable_given(member, defs, params)),
        Type::Enum { .. } => defs
            .variant_order(t)
            .iter()
            .flat_map(|v| defs.payload(t, v).unwrap_or_default())
            .find_map(|slot| incomparable_given(&slot, defs, params)),
    }
}

/// What an operation needs of a type: the built-in predicates the checker solves, which a
/// generic function's body may put on its type parameters (see [`crate::resolve::Requirement`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PredicateKind {
    Numeric,
    /// A number or a `char`: what `<` orders.
    Ordered,
    Addable,
    Integer,
    /// `bool` or an integer: the operand of `and`, `or`, `xor`, and `!`.
    Logical,
    Comparable,
    /// Any value: the operand of `string(x)`.
    Formattable,
    Float,
    /// What converts to the integer type it names: a number, a `char`, an enumeration whose
    /// values the type holds, and for `u64` a pointer (its address).
    Converts(String),
    /// A number the integer literal `text`, `negated` or not, fits: what a generic body's
    /// literal needs of the type parameter it takes.
    Literal { text: String, negated: bool },
}

/// Render `a` and `b` for a diagnostic that sets them side by side. Distinct
/// declarations sharing a name are qualified by their module path (`a.Node` versus
/// `b.Node`) so the two never read alike; everything else renders as [`Display`].
///
/// [`Display`]: fmt::Display
pub fn display_pair(a: &Type, b: &Type) -> (String, String) {
    let mut ids = Vec::new();
    a.collect_ids(&mut ids);
    b.collect_ids(&mut ids);
    let mut by_name: HashMap<&str, &TypeId> = HashMap::new();
    let mut qualify = HashSet::new();
    for id in ids {
        if let Some(seen) = by_name.insert(&id.name, id) {
            if seen != id {
                qualify.insert(id.name.clone());
            }
        }
    }
    let render = |ty: &Type| Rendered { ty, qualify: &qualify }.to_string();
    (render(a), render(b))
}

impl Type {
    /// Every declaration identity `self` mentions, including within type arguments.
    fn collect_ids<'a>(&'a self, out: &mut Vec<&'a TypeId>) {
        match self {
            Type::Array(elem) | Type::StaticArray(elem, _) | Type::Pointer(elem) => elem.collect_ids(out),
            Type::Tuple(elems) => elems.iter().for_each(|e| e.collect_ids(out)),
            Type::Func {
                return_type,
                param_types,
            } => {
                param_types.iter().for_each(|p| p.collect_ids(out));
                return_type.collect_ids(out);
            }
            Type::Struct { id, type_args } | Type::Enum { id, type_args } => {
                out.push(id);
                type_args.iter().for_each(|a| a.collect_ids(out));
            }
            Type::Unknown
            | Type::Infer(_)
            | Type::Unit
            | Type::Primitive(_)
            | Type::Nil
            | Type::TypeParam(_)
            | Type::Module(_) => {}
        }
    }
}

/// A type rendered with the declarations named in `qualify` spelled with their
/// module path.
struct Rendered<'a> {
    ty: &'a Type,
    qualify: &'a HashSet<String>,
}

impl fmt::Display for Rendered<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let r = |ty| Rendered { ty, qualify: self.qualify };
        match self.ty {
            Type::Unknown => write!(f, "<unknown>"),
            Type::Infer(id) => write!(f, "{id}"),
            Type::Unit => write!(f, "()"),
            Type::Primitive(name) => write!(f, "{}", name),
            Type::Array(elem) => write!(f, "{}[]", r(elem)),
            Type::StaticArray(elem, len) => write!(f, "{}[{len}]", r(elem)),
            Type::Pointer(elem) => write!(f, "{}^", r(elem)),
            Type::Nil => write!(f, "nil"),
            Type::Tuple(elems) => {
                let parts: Vec<String> = elems.iter().map(|e| r(e).to_string()).collect();
                write!(f, "({})", parts.join(", "))
            }
            Type::Func {
                return_type,
                param_types,
            } => {
                let params: Vec<String> = param_types.iter().map(|p| r(p).to_string()).collect();
                write!(f, "func({}):{}", params.join(","), r(return_type))
            }
            Type::Struct { id, type_args } | Type::Enum { id, type_args } => {
                let name = if self.qualify.contains(&id.name) {
                    format!("{}.{}", id.module, id.name)
                } else {
                    id.name.clone()
                };
                if type_args.is_empty() {
                    write!(f, "{}", name)
                } else {
                    let args: Vec<String> = type_args.iter().map(|a| r(a).to_string()).collect();
                    write!(f, "{} {}", name, args.join(" "))
                }
            }
            Type::TypeParam(name) => write!(f, "{name}"),
            Type::Module(name) => write!(f, "module {name}"),
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Rendered {
            ty: self,
            qualify: &HashSet::new(),
        }
        .fmt(f)
    }
}
