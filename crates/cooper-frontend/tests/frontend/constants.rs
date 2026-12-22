//! Constants: `const` declarations, their compile-time evaluation, and their uses.

use super::{err, ok};

#[test]
fn constants_give_values_array_lengths_and_patterns() {
    ok("const K: i64 = 1 << 10
const BUF_SIZE: i64 = 4 * K
const MIN: i8 = -128
const RATIO: f64 = f64(BUF_SIZE) / 3
const GREETING: string = \"hello, \" + \"world\"
const VERBOSE: bool = BUF_SIZE > 1000 and MIN < 0
struct Buffer {
  bytes: u8[BUF_SIZE],
}
func kind(n: i64): string {
  return match n with {
    K => \"kilo\"
    BUF_SIZE => \"buffer\"
    _ => \"other\"
  }
}
func main() {
  let b: Buffer
  n := b.bytes.length() + BUF_SIZE
  s := GREETING + kind(n)
  r := RATIO * 2.0
}");
}

#[test]
fn a_local_constant_is_scoped_like_a_variable() {
    ok("const SIZE: i64 = 8
func main() {
  const SIZE: i64 = 2 * 3
  let buf: u8[SIZE]
  show := func(): i64 {
    const INNER: i64 = SIZE + 1
    let more: i32[INNER]
    return buf.length() + more.length()
  }
  n := show()
}");
    err("func main() {\n  x := LIMIT\n  const LIMIT: i32 = 1\n}", "undefined variable: LIMIT");
    err("func main() {\n  n := 3\n  const N: i32 = n\n}", "a constant expression uses only literals");
}

#[test]
fn a_constant_is_evaluated_in_its_declared_type() {
    err("const BIG: i8 = 100 + 28", "constant overflows i8");
    err("const ZERO: i32 = 0\nconst BAD: i32 = 1 / ZERO", "division by zero");
    err("const WIDE: i64 = 1\nconst NARROW: i32 = WIDE", "cannot assign i64 to a constant of type i32");
    err("const HALF: i32 = 1.5", "cannot assign f32 to a constant of type i32");
}

#[test]
fn a_constant_initializer_is_a_constant_expression() {
    err("func one(): i32 {\n  return 1\n}\nconst ONE: i32 = one()", "a constant expression cannot call a function");
    err("let x: i32 = 1\nconst X: i32 = x", "a constant expression uses only literals");
    err("const A: i32 = B + 1\nconst B: i32 = A", "is defined in terms of itself");
}

#[test]
fn a_constant_type_may_be_an_alias() {
    ok("const BYTES: Buffer = [1, 2, 3, 4]
const COUNT: Count = BYTES.length()
type Buffer = Byte[SIZE]
type Byte = u8
type Count = i64
const SIZE: i64 = 4
func main() {
  const LOCAL: Byte = 7
  let b: Buffer = BYTES
  n := COUNT + 1
}");
    err("type A = B\ntype B = A\nconst X: A = 1", "type alias A refers to itself");
    err("type Pair = (i32, i32)\nconst P: Pair = 1", "a constant is a number, bool, char, string, or a static array of these");
    err("type Row = u8[LEN]\nconst LEN: i64 = R.length()\nconst R: Row = [1]", "is defined in terms of itself");
}

#[test]
fn a_constant_is_a_named_value_not_storage() {
    err("const N: i32 = 1\nfunc main() {\n  N = 2\n}", "cannot assign to constant N");
    err("const N: i32 = 1\nfunc main() {\n  p := &N\n}", "cannot take the address");
    err("func main() {\n  const N: i32 = 1\n  N += 1\n}", "cannot assign to constant N");
    err("const SIZES: i32[] = 1", "a constant is a number, bool, char, string, or a static array of these");
    err("const SIZES: i32[3] = [1, 2]", "i32[3] needs 3 elements, not 2");
    err("const SIZES: i32[2] = [1, 2]\nfunc main() {\n  SIZES[0] = 3\n}", "cannot assign to constant SIZES");
    err("const size: i32 = 1", "a constant's name is SCREAMING_SNAKE_CASE");
    err("const BufSize: i32 = 1", "a constant's name is SCREAMING_SNAKE_CASE");
}

#[test]
fn an_array_length_constant_is_a_non_negative_integer() {
    err("const NAME: string = \"n\"\nstruct S {\n  a: u8[NAME],\n}", "an array length is a non-negative integer");
    err("struct S {\n  a: u8[MISSING],\n}", "undefined constant MISSING");
    err("func main() {\n  n := 2\n  let a: u8[n]\n}", "a constant expression uses only literals");
}
