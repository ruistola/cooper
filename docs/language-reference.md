# Language Reference

A compact reference for reading and writing Cooper source: lexical rules, a grammar sketch,
and the constructs most often written wrongly. It is a quick aid, not a specification. The
other documents in this directory give the design and its reasons, and the programs in
`crates/cooper-cli/tests/programs/` are known-good examples.

**Cooper is its own language.** It resembles Go, Rust, and Kotlin in places, and those
resemblances mislead. Keywords delimit headers and bodies (`if … then`, `while … do`,
`match … with`), and curly braces mean a block of several statements or a data declaration,
never a single branch. `cooper run file.coop` builds and runs a file, `cooper check`
only reports diagnostics, and `cooper test dir` runs the tests of a project
([Testing](./testing.md)).

## Not Rust, not Go

| Instead of | Write |
|---|---|
| `fn add(x: i32, y: i32) -> i32 { … }` | `func add(x: i32, y: i32): i32 { … }` |
| `let mut x = 5;`, `var x = 5` | `x := 5` or `let x: i32 = 5` (bindings are mutable; there is no `mut`) |
| `if x > 0 { … } else { … }` | `if x > 0 then … else …` (a body is one statement or a `{ … }` block) |
| `while x < 9 { … }`, `for i in 0..9 { … }` | `while x < 9 do …`, `for i in 0..9 do …` |
| `if let Some(x) = foo { … }`, `matches!(foo, Some(_))` | `if foo is Some(x) then …`, `foo is Some(_)` (see below) |
| `match x { A => 1, B => 2 }` | `match x with {`, then arms `A => 1`, separated like statements (a newline or `;`), never by commas |
| `impl Point { fn len(&self) … }` | `(p: Point) func len(): i32 { … }`, declared outside the struct |
| `*p`, `&mut x`, `Box<T>` | `p^`, `&x`, `T^` (`^` is the pointer sigil in types and values) |
| `Vec<i32>`, `[]int`, `Option<T>`, `Map<K, V>` | `i32[]`, `Maybe T`, `Map K V` (type application by juxtaposition) |
| `fn id<T>(x: T) -> T` | `func id T (x: T): T` (binders follow the name; no angle brackets) |
| `enum Shape { Circle(i32), Empty }` | `union Shape { Empty, Circle(i32) }` (list a lone payloadless variant first); `Maybe` and `Result` are built in |
| `Maybe::Some(5)` | `Maybe.Some(5)`, or bare `Some(5)` where inference fixes the sum type |
| `use std::io;`, `import "fmt"` | `use { std.io }` (a braced block of module paths); everything from it is written `io.name`, types included |
| `println!("{}", n)`, `fmt.Println(n)` | `io.println("n = {n}")` (every string literal interpolates) |
| `x as i64`, `int64(x)` | `i64(x)` (a conversion is a call on the target type) |
| `a && b`, `a \|\| b` | `a and b`, `a or b` (`!a` is prefix not) |
| `i++`, `i--` | `i += 1`, `i -= 1` |
| `// comment` | `# comment` (with the space: `#name` is a directive) |
| `pub fn`, `private`, Go's capitalization | everything is public; a file starting with `#private` is visible only within its module |
| `null`, `None` for a missing pointer | `nil` |
| `cond ? a : b` | `if cond then a else b` (an expression; `else` is required) |
| `t.0` on a tuple | destructure: `(a, b) := t` |
| `try`, `?`, exceptions | none; model failure with a sum type such as `Result T E` |

## A tour

```
use {
    std.io,
}

struct Point {
    x: i32,
    y: i32,
}

union Shape {
    Empty,
    Circle(i32),
    Rect(i32, i32),
}

(p: Point) func sum(): i32 {         # value receiver: operates on a copy
    return p.x + p.y
}

(p: Point^) func shift(dx: i32) {    # pointer receiver: mutates the caller's value
    p.x += dx
}

func area(s: Shape): i32 {
    return match s with {
        Circle(r) => 3 * r * r
        Rect(w, h) => w * h
        Empty => 0
    }
}

func first T (xs: T[]): Maybe T {    # generic: binder `T` after the name
    if xs.length() == 0 then return None
    return Some(xs[0])
}

func main(): i32 {
    p := Point{x: 1, y: 2}
    p.shift(10)
    total := p.sum()
    xs := [3, 4, 5]
    xs.push(6)                       # grows xs in place
    for (i, v) in xs do total += i32(i) + v
    n := 0
    while n < 3 do n += 1
    if area(Rect(n, 2)) != 6 then return 1
    if first(xs) == Some(3) then io.println("ok: " + string(total))
    return 0
}
```

## Common forms

```
x := 3                               # declare, infer the type
let y: i64 = 3                       # annotate; `let z: i32` alone holds the zero value
(lo, hi) := (1, 2)                   # destructure a tuple; `(lo, hi) = (hi, lo)` reassigns
biggest := if a > b then a else b    # `if` as an expression
if a < b then a = 10 else a = 20     # `if` as a statement
while n < 3 do n += 1                # also `until … repeat`, `do … while`, `repeat … until`
for i in 0..10 do total += i         # `..` is half-open, `..=` inclusive
for (i, v) in xs do total += i32(i) + v   # index (an `i64`) and element
tail := xs[1..]                      # a slice shares elements: `xs[1..=2]`, `xs[..n]`
p := &a                              # `p^ += 1` writes through it; `p.field` dereferences
let box: Box i32 = Box{v: 7}         # struct literal; generic types apply by juxtaposition
let f: func(i32): i32 = inc          # function type; a bound method is a value too
add := func(x: i32): i32 { return x + k }   # a function literal, capturing `k` by reference
tens := map(xs, func(x) { return x * 10 })   # a literal's types may be left to inference
kind := match n with {               # integer, bool, tuple, struct, or sum-type scrutinee
    5 => 1
    _ => 0
}
```

## Lexical structure

* Comments run from `#` to the end of the line, and need a space after the `#`: `#name` is a
  directive ([Syntax Fundamentals](./syntax-fundamentals.md#directives)): `#private`, `#local`, or
  `#noalloc`. Source is UTF-8; only comments, strings, and
  rune literals (`'x'`, `'\n'`, `'\u{1F600}'`) may hold non-ASCII text.
* Identifiers are `[A-Za-z_][A-Za-z0-9_]*`. Types are PascalCase, constants are
  SCREAMING_SNAKE_CASE, and everything else is camelCase. Casing matters to the compiler only in patterns (below).
* A final parameter `vals: ...T` receives its arguments as a `T[]`; `f(xs...)` passes an array
  as them ([Methods and Functions](./methods-and-functions.md#variadic-parameters)).
* Reserved words: `and as break const continue defer do else extern false for func if in is let match nil or
  repeat return struct then thread true type union until use while with xor`.
* `thread f(args)` starts a green thread running the call and gives its `Thread` handle ([Concurrency](./concurrency.md)).
* `type Name = T` names a type, transparently ([Syntax Fundamentals](./syntax-fundamentals.md#type-aliases)). A comment block directly above a declaration is its documentation.
* Numbers: `42`, `1_000`, `0xFF`, `0b1010`, `3.14`, `1e9`, `2.5e-3`. A float needs digits on
  both sides of the point. Strings are `"…"` with the escapes `\n \t \r \0 \\ \" \' \{`, and interpolate:
  `"X is {x}"` formats any expression in braces.
* A newline ends a statement when the token before it can end one and the token after it can
  begin one; `;` also separates. Newlines are ignored inside `()` and `[]`, inside `if`, loop,
  and `match` headers, and before a closing `}`. A line starting with `-`, `+`, or `!` begins
  a new statement, so continue an expression by ending the line with its operator or by
  parenthesising it.

## Grammar sketch

Notation: `"x"` is a literal token, `a*` zero or more, `a+` one or more, `a?` optional, `|` a
choice. `ident`, `number`, and `string` are tokens. Lists are comma-separated with an
optional trailing comma.

```
file       ::= "#private"? useBlock* decl*                # #private: visible only within the module
directive  ::= "#local" | "#noalloc"                  # prefixes a local variable's declaration | a module-level func
useBlock   ::= "use" "{" useItem* "}"                 # items: comma-separated
useItem    ::= path ("as" ident)?                     # a module
path       ::= ident ("." ident)*
typeName   ::= (ident ".")? ident                     # another module's type: `sync.WaitGroup`

decl       ::= struct | union | func | extern | "let" ident ":" type ("=" expr)?   # a module-level variable
             | "const" ident ":" type "=" expr        # a compile-time constant
struct     ::= "struct" ident ident* "{" member* "}"  # ident* are type-parameter binders
member     ::= ident ":" type
union      ::= "union" ident ident* "{" variant* "}"
variant    ::= ident ("(" type* ")")?
func       ::= receiver? "func" ident ident* "(" param* ")" (":" type)? block
extern     ::= "extern" "func" ident "(" param* ")" (":" type)?   # a C function
             | "extern" "union" ident "{" member* "}"            # a C union
receiver   ::= "(" ident ":" type ")"
param      ::= ident ":" type

type       ::= typeAtom typeAtom*                     # juxtaposition: `Map string i32`
typeAtom   ::= (typeName | "(" type* ")" | funcType) ("[" "]" | "^")*
funcType   ::= "func" "(" type* ")" (":" type)?       # `()` is unit; `(A, B)` a tuple

block      ::= "{" stmt* "}"
body       ::= block | stmt
stmt       ::= "let" ident (":" type)? ("=" expr)?
             | "const" ident ":" type "=" expr
             | "let" "(" ident+ ")" (":" type)? "=" expr
             | ident ":=" expr | "(" ident+ ")" ":=" expr
             | "if" expr "then" body ("else" body)?
             | "while" expr "do" body | "until" expr "repeat" body
             | "do" body "while" expr | "repeat" body "until" expr
             | "for" bindings "in" expr "do" body
             | "match" expr "with" "{" arm* "}"
             | "return" expr? | "break" | "continue"
             | "defer" stmt                           # run stmt when the enclosing block is left
             | "func" ident "(" param* ")" (":" type)? block   # nested function
             | expr                                   # a call, an assignment, …
bindings   ::= ident | "(" ident "," ident ")"
arm        ::= pattern "=>" body                      # arms are separated like statements: a newline or ";", never ","

expr       ::= number | string | "true" | "false" | "nil" | ident | "(" ")"
             | "(" expr ")" | "(" expr ("," expr)+ ")" | "[" expr* "]"
             | expr "(" expr* ")"                     # call
             | expr "is" pattern                       # pattern test, a `bool`
             | expr "." ident | expr "^"              # field, dereference
             | expr "[" expr "]"                      # index
             | expr "[" expr? (".." | "..=") expr? "]"   # slice
             | expr "{" (ident ":" expr)* "}"         # struct literal: Point{x: 1, y: 2}
             | ("-" | "+" | "!" | "&") expr | expr binop expr
             | "if" expr "then" expr "else" expr
             | "match" expr "with" "{" (pattern "=>" expr)* "}"
             | "{" stmt* expr "}"                     # a value block
             | "func" "(" (ident (":" type)?)* ")" (":" type)? block   # literal; types may be inferred

pattern    ::= "_" | ident | "true" | "false" | "-"? number
             | (typeName ".")? ident ("(" (ident | "_")* ")")?   # variant: `Some(x)`, `None`
             | "(" pattern ("," pattern)+ ")"                    # tuple
             | typeName "{" (ident ":" pattern)* "}"             # struct: `Point { x: a }`
```

In a pattern, a lowercase identifier alone binds the value. An uppercase one is a constant if
one is in scope, and otherwise a variant.

## Operators

From loosest to tightest binding:

| Level | Operators |
|---|---|
| 1 | `=` `+=` `-=` `*=` `/=` `%=` and `:=` (right-associative) |
| 2 | `..` `..=` (valid only as a `for` iterable or a slice bound) |
| 3 | `or` |
| 4 | `xor` |
| 5 | `and` |
| 6 | `==` `!=` |
| 7 | `<` `<=` `>` `>=` (chainable in one direction: `a <= x < b`), and `is` (takes a pattern, not an expression) |
| 8 | `<<` `>>` |
| 9 | `+` `-` |
| 10 | `*` `/` `%` |
| 11 | prefix `-` `+` `!` `&` |
| 12 | postfix call `f(…)`, index `a[i]`, struct literal `T{…}`, field `.x`, dereference `^` |

A tighter level binds first, so `1 + 2 * 3` is `7`. Binary operators on the same level
group left to right, so `10 - 3 - 2` is `5`, and assignment groups right to left. A run of
level-7 comparisons is a chain instead (`a <= x < b`).

`!`, `and`, `or`, and `xor` are logical on `bool` and bitwise on integers; only the logical
`and` and `or` short-circuit, and `xor` and the bitwise operators evaluate both operands.
Comparisons bind tighter than all three, so `x != nil and x.count > 10` needs no parentheses
([why](./syntax-fundamentals.md#logical-and-bitwise-operators)).

## Types

* Primitives: `i8 i16 i32 i64`, `u8 u16 u32 u64`, `f32 f64`, `bool`, `rune` (a Unicode scalar value), `string`. Unit is `()`.
* Composites: tuple `(A, B)`, array `T[]`, static array `T[3]` or `T[Size]` with a constant (a
  copied value; `a[..]` slices it to a `T[]`), pointer `T^`, function `func(A, B): R`.
* Declared types are nominal: `struct` and `union`, optionally generic (`Box T`, `Result T E`).
* There is no implicit numeric conversion. Arithmetic needs both operands to share one type,
  and a literal takes the type its uses give it ([Numeric Types](./numeric-types.md)).

## Behaviors worth remembering

* Values are stored inline and copied on assignment. Arrays share their elements, and
  pointers share their target. `xs.push(v)` grows `xs` alone; to grow a caller's array, pass `T[]^`,
  which indexes, slices, and iterates like the array itself.
* Every type has a zero value, and `let x: T` alone holds it. Dereferencing `nil` yields zero
  values and discards writes; it does not fault. A sum type's zero value is its first variant,
  so list a lone payloadless variant first.
* Integer overflow, division by zero, an out-of-range shift count, and an out-of-range index
  stop the program with a runtime error (exit status 101).
* A function body leaves with a value only through `return`. A block evaluates to its trailing
  expression, and ending it with `;` makes it unit. `main` is `func main()` or
  `func main(): i32`, whose result is the exit status.
* `match` must be exhaustive: name every variant, or end with `_` or a binding.
* A module-level variable is declared `let name: Type = value`; the annotation is required
  and the initializer optional (the zero value otherwise). It is mutable, and `&name` is
  its address. A module's initializers run depth-first before `main`: those of the modules it
  uses first, then its own in declaration order, except that a variable is initialized after
  every variable its initializer reaches, directly or through the functions it calls. An
  initializer that reaches its own variable is an error. Another module's variable is reached
  as `module.name`.
* `const BUF_SIZE: i64 = 4 * 1024` is a constant: a typed value computed at compile time, not a
  variable. It is declared at module level, or in a body, where it is scoped like a variable. Its
  initializer uses literals, operators, numeric conversions, and other constants (`module.NAME`
  too), and overflow there is a compile error. A constant is a number, `bool`, `rune`, or
  `string`, cannot be assigned or have its address taken, and may give a static array's length
  or, if an integer, rune, or `bool`, be a pattern.
* `value is pattern` is a `bool`: whether the value matches, as `match value with { pattern =>
  true; _ => false }` would say. The names the pattern binds are in scope where the test is
  known to have held: the `then` branch of an `if`, the body of a `while`, and the operands of
  `and` to its right (`if foo is Some(x) and x > 5 then use(x)`). Nowhere else: `or` and `!`
  bind nothing, so `x` is undefined in `foo is Some(x) or x > 5`, and `until` and the
  post-test loops have no body that runs on success. The pattern is a single pattern, as in
  `match`; for several alternatives or any larger logic, write a `match`. A pattern that
  matches everything (`foo is x`, which a mistyped variant name becomes) is an error.
* To leave early on a failed step, `return` (or `break`, `continue`) may be the arm of a
  `match` or the `else` of an `if` expression, and it fits any type. There is no `?`
  operator; an error can be given context on the way out:
  `x := if m is Some(x) then x else return None`, or
  `v := match step() with { Ok(v) => v; Err(err) => return Err("step: {err}") }`. Checks
  that should fail as one, such as a login that must not reveal whether the user or the
  password was wrong, share one `else`: `user := if findUser(name) is Some(user) and
  passwordMatches(user, password) then user else return Err(LoginFailed)`.
* A method name may not collide with a field name, functions are never overloaded, and a
  module's top-level names share one unordered namespace across its files.
* `==` works on comparable types only: not function types, arrays (static ones included), or
  types containing them.
* A function literal or nested function captures the variables it names by reference: they
  are shared with the enclosing body, not copied. Each execution of a binding, including
  each pass's loop variable, is a fresh variable, so a closure made in a loop keeps its own.
* `for r in s` and `for (i, r) in s` iterate a string by rune and byte offset.
* A `string` is an immutable, always valid UTF-8 byte buffer: `s.length()` is its size in
  bytes, `s.byteAt(i)` the byte at an offset (a `u8`), and `s[lo..hi]` (also `..=`, `s[lo..]`,
  `s[..hi]`) a view of those bytes. Offsets panic when out of range or inside a rune, so a
  slice never splits a character. Bytes from C that are not valid UTF-8 become U+FFFD.
* More methods of `string` (`contains`, `split`, `trim`, `replace`, `parseInt`, …) come from
  `std.strings`, those of arrays (`contains`, `find`, `map`, `filter`, `reduce`, `sort`, `sortBy`, …)
  from `std.arrays`, those of `rune` (`isAsciiDigit`, …) from `std.runes`, and the checked
  conversions of the numeric types (`n.toU8()`, `f.toI32()`, `n.toRune()`, each a `Maybe`)
  from `std.math`, all in scope everywhere
  ([Methods and Functions](./methods-and-functions.md#methods-of-built-in-types)). `std.math`
  also has the generic math functions (`math.min`, `math.abs`, `math.sqrt`, …) and constants
  (`math.PI`) ([Numeric Types](./numeric-types.md#math-functions)).
* Output goes through `std.io` (`io.print` and `io.println`, each taking a `string`), and
  `string(x)` formats any value: `Point{x: 1, y: 2}`, `[1, 2]`, `Some("a")`. Every string
  literal interpolates the same formatting: `io.println("p is {p}")`, or positionally,
  `io.println("p is {}", p)` (also `fmt.format`). `fmt.list(xs, show)` formats an array
  of values that a function shows ([Type System](./type-system.md#formatting)). C functions
  are declared `extern func`, and strings convert to and from C with `ffi.CString(s)` and
  `string(c)` ([C Interop](./c-interop.md)).

## Not implemented yet

These are designed or reserved but rejected today. Do not write them:

* Named-field variant payloads, nested patterns inside variant payloads, or-patterns, guards.

## Where to read more

[Syntax Fundamentals](./syntax-fundamentals.md), [Control Flow](./control-flow.md),
[Methods and Functions](./methods-and-functions.md), [Sum Types](./sum-types.md),
[Generics](./generics.md), [Numeric Types](./numeric-types.md),
[Modules and Projects](./modules-and-projects.md), [Type System](./type-system.md),
[Memory and the Object Model](./memory-and-object-model.md),
[Polymorphism](./polymorphism.md), and [C Interop](./c-interop.md).
