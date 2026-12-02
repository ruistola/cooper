//! Symbol mangling: the linker-level name of every function instance.
//!
//! A symbol encodes a function's identity and its type arguments, so two instances of a
//! generic, or two same-named functions in different modules, never share a name. The
//! scheme follows the length-prefixed style of Itanium C++ and Rust v0 mangling: every
//! identifier is written as its byte length followed by its bytes, which keeps symbols
//! within `[A-Za-z0-9_]` and makes them unambiguous to decode.
//!
//! ```text
//! symbol   ::= "_C" item [ "I" type+ "E" ]
//! item     ::= "F" path ident             free function: module, name
//!            | "M" path ident ident       method: module, receiver type, name
//!            | "L" item <decimal> "_"     the nth function literal lifted from item
//!            | "S" <decimal> "_"          the formatter of the nth type the program formats
//!            | "V" path ident             the initializer of a module-level variable
//!            | "X" item <decimal> "_"     the nth copy of item specialized on function values
//! path     ::= "N" ident+ "E"             module path segments
//! ident    ::= <decimal byte length> <bytes>
//! type     ::= "p" ident                  primitive, by name (p3i32)
//!            | "u"                        unit
//!            | "P" type                   pointer
//!            | "A" type                   array
//!            | "Y" <decimal> "_" type     static array: length, then element type
//!            | "T" type+ "E"              tuple
//!            | "K" type* "E" type         function: parameters, then return type
//!            | "Q" path ident [ "I" type+ "E" ]   struct or sum type, with arguments
//!            | "G" ident                  type parameter (absent after monomorphization)
//! ```
//!
//! `main.add` mangles to `_CFN4mainE3add`; `Box.get` in module `util` at `i32` to
//! `_CMN4utilE3Box3getIp3i32E`; the first function literal in `main.main` to
//! `_CLFN4mainE4main0_`. An `extern` C function is the exception: its symbol is its bare
//! name, unmangled. A lifted literal takes its declaration's type arguments, so
//! they follow the whole item. Literals are private to their LLVM module, so these
//! symbols never meet a C linker.

use std::fmt::Write;

use cooper_frontend::resolve::Callable;
use cooper_frontend::types::Type;

/// The symbol of the instance of `item` at `type_args`.
pub fn symbol(item: &Callable, type_args: &[Type]) -> String {
    // A C function keeps its own name, which is what the C linker resolves.
    if let Callable::Extern { name } = item {
        return name.clone();
    }
    let mut out = String::from("_C");
    self::item(&mut out, item);
    args(&mut out, type_args);
    out
}

/// The symbol of the module-level variable `name` of `module`.
pub fn global_symbol(module: &str, name: &str) -> String {
    let mut out = String::from("_CG");
    path(&mut out, module);
    ident(&mut out, name);
    out
}

fn item(out: &mut String, item: &Callable) {
    match item {
        Callable::Func { module, name } => {
            out.push('F');
            path(out, module);
            ident(out, name);
        }
        Callable::Method { receiver, name } => {
            out.push('M');
            path(out, &receiver.module);
            ident(out, &receiver.name);
            ident(out, name);
        }
        Callable::Closure { parent, index } => {
            out.push('L');
            self::item(out, parent);
            write!(out, "{index}_").expect("writing to a String cannot fail");
        }
        Callable::Extern { .. } => unreachable!("an extern symbol is its bare name"),
        Callable::Initializer { module, name } => {
            out.push('V');
            path(out, module);
            ident(out, name);
        }
        Callable::Formatter { index } => {
            write!(out, "S{index}_").expect("writing to a String cannot fail");
        }
        Callable::Specialized { base, index } => {
            out.push('X');
            self::item(out, base);
            write!(out, "{index}_").expect("writing to a String cannot fail");
        }
    }
}

/// The mangled encoding of `ty` alone (the `type` production), which names its LLVM
/// struct type.
pub(crate) fn type_name(ty: &Type) -> String {
    let mut out = String::new();
    self::ty(&mut out, ty);
    out
}

fn ident(out: &mut String, name: &str) {
    write!(out, "{}{name}", name.len()).expect("writing to a String cannot fail");
}

/// A dotted module path as its segments.
fn path(out: &mut String, module: &str) {
    out.push('N');
    module.split('.').for_each(|segment| ident(out, segment));
    out.push('E');
}

fn args(out: &mut String, type_args: &[Type]) {
    if type_args.is_empty() {
        return;
    }
    out.push('I');
    type_args.iter().for_each(|t| ty(out, t));
    out.push('E');
}

fn ty(out: &mut String, t: &Type) {
    match t {
        Type::Primitive(name) => {
            out.push('p');
            ident(out, name);
        }
        Type::Unit => out.push('u'),
        Type::Pointer(elem) => {
            out.push('P');
            ty(out, elem);
        }
        Type::Array(elem) => {
            out.push('A');
            ty(out, elem);
        }
        Type::StaticArray(elem, len) => {
            write!(out, "Y{len}_").expect("writing to a String cannot fail");
            ty(out, elem);
        }
        Type::Tuple(elems) => {
            out.push('T');
            elems.iter().for_each(|e| ty(out, e));
            out.push('E');
        }
        Type::Func {
            return_type,
            param_types,
        } => {
            out.push('K');
            param_types.iter().for_each(|p| ty(out, p));
            out.push('E');
            ty(out, return_type);
        }
        Type::Struct { id, type_args } | Type::Union { id, type_args } => {
            out.push('Q');
            path(out, &id.module);
            ident(out, &id.name);
            args(out, type_args);
        }
        Type::TypeParam(name) => {
            out.push('G');
            ident(out, name);
        }
        // None of these names a value a function instance can be generic over.
        Type::Unknown | Type::Nil | Type::Module(_) | Type::Infer(_) => {
            unreachable!("a type argument is a concrete value type, not {t:?}")
        }
    }
}

#[cfg(test)]
mod tests;
