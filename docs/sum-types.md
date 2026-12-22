# Enums and Sum Types

`enum` declares a sum type: a nominal tagged union. Variants are not types; each has an optional positional
payload. An enum whose variants have no payloads is an enumeration.

```
enum Color { Red, Green, Blue }

enum Shape {
  Empty,
  Circle(i32),
  Rect(i32, i32),
}
```

* The zero value is the first variant with a zero payload. List a lone payloadless variant first, so that a
  zero-initialized value carries no payload.
* A generic enum binds parameters after its name (`enum Tree T { … }`); each instantiation is a distinct type.
* `Maybe T { None, Some(T) }` and `Result T E { Ok(T), Err(E) }` are always in scope. A module may shadow them, and
  its own enums may reuse the variant names.
* A C union is `extern union` ([C Interop](./c-interop.md#unions)); `union` is reserved for it.

## Construction

```
Shape.Rect(3, 4)            # qualified by the sum type, never by a module path
let x: Result i32 string = Ok(5)
m := None
m = Some(3)                 # fixes m as Maybe i32
```

The qualifier may be dropped wherever some use, before or after, fixes the sum type. A bare variant that nothing
fixes is an error, even if its name is unique.

## Enumerations

An enum without payloads or type parameters is an enumeration: each variant has an integer value, by default its
position. A written value (a [constant expression](./syntax.md#constants)) sets it, and the variants after it count
on from there. Values are distinct and may be negative.

```
enum Signal { Hup = 1, Int, Kill = 9 }      # Int is 2

n := i32(Signal.Kill)                       # 9
s := Signal(n)                              # Maybe Signal: Some(Kill), or None for a value no variant has
```

* `i32(e)`, `u8(e)`, …: the variant's value. An integer type that cannot hold every value of the enum is an error.
* `E(n)`, from any integer type: `Some` of the variant with value `n`, or `None`.
* `E.VARIANTS` is a constant static array of the variants in declaration order (`Color[3]`): `for c in
  Color.VARIANTS`, `Color.VARIANTS.length()`, also as a static array's length (`i32[Color.VARIANTS.length()]`).
* The zero value is still the first variant, whatever its value.
* `bits.Set E` (`crates/cooper-frontend/std/bits/bits.coop`) is a set of an enumeration's variants in a `u64`, each
  variant the bit its value numbers, so its `mask()` matches C's flags. A value outside 0 to 63 stops the program.

## `match`

```
area := match s with {
  Circle(r) => 3 * r * r
  Rect(w, h) => w * h
  Empty => 0
}
```

* Arms are separated like statements (newline or `;`), never by commas. An arm body is one statement or a block.
* As an expression, all arms share one type.
* The scrutinee may be a sum type, struct, tuple, `bool`, or integer.
* A match must be exhaustive: every variant, both `bool`s, or an irrefutable arm (`_`, a binding, or a tuple or
  struct pattern of those). An exhaustive match whose arms all return counts as returning.

### Patterns

| Pattern | Matches |
|---|---|
| `_` | anything |
| `name` | anything, binding it |
| `Variant`, `Variant(a, _)`, `Type.Variant(…)` | a variant; payload slots bind names or `_` |
| `true`, `42`, `-1` | a constant |
| `LIMIT` | a [constant](./syntax.md#constants) in scope |
| `(p, q)` | a tuple, component-wise |
| `Point { x: p }` | listed struct fields; others ignored |

An uppercase identifier is a constant if one is in scope, otherwise a variant. Tuple and struct patterns nest;
variant payloads bind names only.

### Testing one pattern

`value is pattern` is a `bool`. Its bindings are in scope where the test is known to hold: the `then` branch, a
`while` body, and the right operands of `and`.

```
x := if foo is Some(x) then x else 0
if foo is Some(x) and x > 5 then use(x)
while next is Some(item) do next = process(item)
```

* `or`, `!`, `until`, and post-test loops bind nothing.
* One pattern only; use `match` for alternatives. A pattern that matches everything (often a mistyped variant) is an
  error.

### Leaving early

There are no exceptions and no `?`. A `return`, `break`, or `continue` fits any type, so it can be a `match` arm or
an `else` branch:

```
v := match step() with {
  Ok(v) => v
  Err(err) => return Err("step: {err}")
}
user := if findUser(name) is Some(user) and passwordMatches(user, password) then user
        else return Err(LoginFailed)
```

The second form gives checks that must fail alike (an unknown user and a wrong password) one shared `else`.

## Not yet

* Named-field payloads, nested patterns inside payloads, or-patterns (`A | B`), guards.
* A niche layout storing a payloadless zero variant as all-zero bits, as Rust does for `Option` of a pointer.
