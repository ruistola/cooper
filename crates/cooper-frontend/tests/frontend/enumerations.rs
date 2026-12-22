//! Enumerations: enums without payloads, whose variants have integer values.

use crate::{err, ok};

#[test]
fn variant_values_are_distinct_integers() {
    ok("const BASE: i64 = 8\nenum Signal { Hup = 1, Int, Kill = BASE + 1, Low = -5 }");
    err("enum S { A = 1, B = 1 }", "B has the value 1 of A");
    err("enum S { A = 0, B, C = 1 }", "C has the value 1 of B");
    err("enum S { A = \"a\" }", "a variant's value is an integer, not string");
}

#[test]
fn only_an_enumeration_has_values() {
    err("enum S { A = 1, B(i32) }", "only an enum without payloads or type parameters gives its variants values");
    err("enum S T { A = 1, B }", "only an enum without payloads or type parameters gives its variants values");
    err("enum S { A, B(i32) }\nfunc f(s: S): i32 {\n  return i32(s)\n}", "only an enum without payloads or type parameters converts to an integer");
    err("enum S { A, B(i32) }\nfunc f(): Maybe S {\n  return S(1)\n}", "only an enum without payloads or type parameters converts from an integer");
}

#[test]
fn an_integer_type_must_hold_every_value() {
    ok("enum S { A, B = 255 }\nfunc f(s: S): u8 {\n  return u8(s)\n}");
    err("enum S { A, B = 256 }\nfunc f(s: S): u8 {\n  return u8(s)\n}", "u8 cannot hold the value 256 of B");
    err("enum S { A = -1, B }\nfunc f(s: S): u32 {\n  return u32(s)\n}", "u32 cannot hold the value -1 of A");
}

#[test]
fn a_conversion_from_an_integer_may_find_no_variant() {
    ok("enum S { A, B }\nfunc f(n: u8): Maybe S {\n  return S(n)\n}");
    err("enum S { A, B }\nfunc f(n: u8): S {\n  return S(n)\n}", "expected S, found Maybe S");
    err("enum S { A, B }\nfunc f(x: f64): Maybe S {\n  return S(x)\n}", "source must be an integer");
}

#[test]
fn variants_lists_an_enumeration() {
    ok("enum S { A, B }\nstruct Counts {\n  per: i32[S.VARIANTS.length()],\n}\nfunc f(): S {\n  return S.VARIANTS[1]\n}");
    err("enum S { A, B(i32) }\nfunc f() {\n  x := S.VARIANTS\n}", "S has no VARIANTS");
    err("enum S { A, VARIANTS }", "VARIANTS names the list of an enum's variants, not a variant");
    err("enum S { A, B }\nfunc f() {\n  S.VARIANTS[0] = S.B\n}", "cannot assign to constant VARIANTS");
}

#[test]
fn a_type_parameter_converts_to_and_from_numbers() {
    ok("enum S { A, B }\nfunc bit E (e: E): u64 {\n  return u64(1) << u64(e)\n}\nfunc scale T (x: T): T {\n  return x * T(2.5)\n}\nfunc f(): u64 {\n  return bit(S.B) + bit(i32(3)) + u64(scale(4))\n}");
    err("enum S { A, B(i32) }\nfunc bit E (e: E): u64 {\n  return u64(e)\n}\nfunc f(): u64 {\n  return bit(S.A)\n}", "cannot convert S to u64: only an enum without payloads");
    err("enum S { A, B = 300 }\nfunc low E (e: E): u8 {\n  return u8(e)\n}\nfunc f(): u8 {\n  return low(S.A)\n}", "u8 cannot hold the value 300 of B");
    err("func f T (x: T): T {\n  return T(1)\n}\nfunc g(): string {\n  return f(\"s\")\n}", "string is not a numeric type");
}
