//! Compiler-blessed methods on built-in non-primitive types.
//!
//! A built-in type such as an array carries a fixed method set the compiler knows by
//! name rather than from a declaration: `xs.length()`, `xs.push(v)` and the rest resolve
//! here, not through a user-written method. Index and slice syntax (`a[i]`, `a[i] = v`,
//! `a[lo..hi]`) is a *built-in privilege*, not extended to user types. A user-defined
//! collection stays explicit — it exposes ordinary methods (`at`, `set`, …), visibly
//! userspace — because the ergonomic surface (addressable elements, copy/view slicing) is
//! reachable only for types whose representation the compiler controls. The planned
//! built-in set that carries this sugar is static and dynamic arrays, hashmaps, and
//! hashsets. Growth (`push`, `reserve`) changes the array in place, as a pointer-receiver
//! method does, and `copy` makes the independent copy that assignment and slicing, which
//! share elements, do not. The checked forms of indexing and slicing, `get` and `slice`,
//! are ordinary methods in `std.arrays`. The bodies are intrinsics the lowering IR
//! realises behind the runtime boundary; only the signatures live here, so a call site
//! type-checks through the same method-access path as any other method.
//!
//! `string` carries a blessed set too: `s.length()` is its size in bytes, `s.byteAt(i)` the
//! byte at an offset, `s.charAt(i)` the char starting there, and slicing `s[lo..hi]` takes
//! byte offsets (a string is an immutable byte buffer, so a slice shares its bytes safely).
//! A string is always valid UTF-8, so a slice must start and end on a char boundary, and
//! `charAt` must be given one. Both panic otherwise, at the caller's location, which is why
//! they are intrinsics while the checked `slice` and the boundary-snapping `floor` and
//! `ceil` are in `std.strings`.
//!
//! A `u8[]` also has `utf8()`, which reads the bytes as text, and `pushString(s)`, which
//! appends a string's bytes.
//!
//! The only array type modelled today is the dynamic `T[]`, which carries the full set
//! including `push`. A fixed-size static array `T[N]` — not yet a distinct type — would
//! carry the static subset (everything but growth), realising the static- vs
//! dynamic-array-like split once it exists.

use crate::types::{Type, INDEX_INT};

/// The integer type of an array's length and of the blessed methods' index parameters.
/// Index syntax (`a[i]`) accepts any integer type.
pub(crate) fn index_type() -> Type {
    Type::Primitive(INDEX_INT.to_string())
}

/// The bound signature of the blessed method `name` on an array of `elem`, or `None`
/// when arrays carry no such method. The receiver is excluded, as for any bound
/// method.
pub(crate) fn array_method(name: &str, elem: &Type) -> Option<Type> {
    let func = |param_types: Vec<Type>, return_type: Type| Type::Func {
        return_type: Box::new(return_type),
        param_types,
    };
    match name {
        "length" => Some(func(Vec::new(), index_type())),
        // Growth changes the receiver's length (and storage) in place, so the receiver is
        // taken by address as for a pointer-receiver method. `push` gives back the element,
        // for using it after appending it.
        "push" => Some(func(vec![elem.clone()], elem.clone())),
        // A fresh array holding a copy of the elements, as assignment and slicing share
        // them.
        "copy" => Some(func(Vec::new(), Type::Array(Box::new(elem.clone())))),
        // Room for at least `n` more elements.
        "reserve" => Some(func(vec![index_type()], Type::Unit)),
        // A byte array read as UTF-8 text, copied: `None` unless every byte sequence is valid.
        "utf8" if is_u8(elem) => Some(func(Vec::new(), maybe(Type::Primitive("string".to_string())))),
        // Appends a string's bytes, growing as `reserve` does.
        "pushString" if is_u8(elem) => Some(func(vec![Type::Primitive("string".to_string())], Type::Unit)),
        _ => None,
    }
}

fn is_u8(ty: &Type) -> bool {
    matches!(ty, Type::Primitive(name) if name == "u8")
}

pub(crate) fn maybe(ty: Type) -> Type {
    let id = crate::types::TypeId { module: crate::stdlib::PRELUDE_MODULE.to_string(), name: "Maybe".to_string() };
    Type::Enum { id, type_args: vec![ty] }
}

/// The bound signature of the blessed method `name` on the primitive type `ty`, or `None`
/// when `ty` carries no such method.
pub(crate) fn primitive_method(ty: &str, name: &str) -> Option<Type> {
    let primitive = |name: &str| Type::Primitive(name.to_string());
    let reinterpret = |to: &str| Some(Type::Func { return_type: Box::new(primitive(to)), param_types: Vec::new() });
    match (ty, name) {
        // A float's IEEE 754 representation, and back.
        ("f32", "bits") => return reinterpret("u32"),
        ("f64", "bits") => return reinterpret("u64"),
        ("u32", "floatFromBits") => return reinterpret("f32"),
        ("u64", "floatFromBits") => return reinterpret("f64"),
        ("string", _) => {}
        _ => return None,
    }
    match name {
        "length" => Some(Type::Func {
            return_type: Box::new(index_type()),
            param_types: Vec::new(),
        }),
        // A pointer to the first byte, for C. The bytes must not be written through it.
        "data" => Some(Type::Func {
            return_type: Box::new(Type::Pointer(Box::new(Type::Primitive("u8".to_string())))),
            param_types: Vec::new(),
        }),
        // The byte at an offset; the way to read bytes, since `s[i]` is not an index.
        "byteAt" => Some(Type::Func {
            return_type: Box::new(Type::Primitive("u8".to_string())),
            param_types: vec![index_type()],
        }),
        "charAt" => Some(Type::Func {
            return_type: Box::new(Type::Primitive("char".to_string())),
            param_types: vec![index_type()],
        }),
        _ => None,
    }
}
