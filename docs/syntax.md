# Syntax

The [Language Reference](./language-reference.md) has the grammar sketch and the operator table. This document
covers the rules behind them.

## Comments, documentation, directives

* `# text` is a comment, to the end of the line. The space matters: `#name` is a directive.
* A comment block directly above a declaration is its documentation, as in Go. A blank line detaches it. Tools show
  it; other comments are dropped.
* Directives add checks, limit visibility, and mark what is deprecated. Deleting one never changes what a program
  that still compiles does. An unknown directive is an error.

| Directive | Placement | Asserts |
|---|---|---|
| `#private` | file | the file's declarations are visible only within its module ([Visibility](./modules-and-projects.md#visibility)) |
| `#testAccess` | file | with `#private`: test code of other modules sees the file as public ([Tests](./modules-and-projects.md#tests)) |
| `#testOnly` | file | the file is test code (same) |
| `#local` | before a local variable's declaration | the variable stays in its frame ([Allocation directives](./memory.md#allocation-directives)) |
| `#noalloc` | before a module-level function or method | it allocates nothing on the heap (same) |
| `#test` | before a module-level function | the function is a test that passes ([Tests](./modules-and-projects.md#tests)) |
| `#deprecated`, `#deprecated("message")` | before a module-level declaration | other modules should stop using it (below) |

A file directive goes before the file's `use` block and declarations, after any opening comments. Any other
directive goes after the doc comment, on the lines above its target or earlier on the same line:

```
# The next state, computed without allocating.
#noalloc
func step(s: State^) {
    #local scratch := [0, 0, 0]
    …
}
```

A directive's argument is a plain string in parentheses that touch its name. A use of a `#deprecated` declaration
from another module is a warning, with the message if there is one; warnings are reported but do not stop the
build. Uses within the declaring module, and inside another deprecated declaration, are not reported.

```
#deprecated("use geometry.size")
func area(s: Shape): i32 { … }
```

## Source text

* Source is UTF-8. Only comments, string literals, and char literals may hold non-ASCII text.
* Naming: types PascalCase, constants SCREAMING_SNAKE_CASE, everything else camelCase. Casing has meaning only in
  patterns ([Enums and Sum Types](./sum-types.md#patterns)), not for visibility.
* Escapes in string and char literals: `\n \t \r \0 \\ \" \' \{ \u{HEX}`.
* A char literal holds one character or escape: `'x'`, `'é'`, `'\u{1F600}'`.

## Semicolon inference

A newline ends a statement when the token before it can end one and the token after it can begin one (Ahnfelt's
variant of Scala's rule). `;` separates explicitly.

* Newlines are ignored inside `()` and `[]`, inside `if`/loop/`match` headers, and before a closing `}`.
* A line starting with `-`, `+`, or `!` begins a new statement. To continue an expression, end the line with its
  operator or wrap it in parentheses.
* A block evaluates to its trailing expression: `{ foo }` has `foo`'s type, `{ foo; }` is unit.
* A post-test loop condition ends at its newline; parenthesise a multi-line one.

```
while a
  and b
do total += 1
```

## String interpolation

Every string literal interpolates. `{expr}` formats the value as `string(x)` does
([Formatting](./types.md#formatting)) and splices it in. `\{` is a literal brace; a lone `}` is literal.

```
io.println("X is {x}, doubled {x * 2}")
io.println("{greet("bob")} \{literal}")    # a hole may hold strings and braces
```

* A hole is one expression on one line. A string on its own in a hole is spliced as is; inside a value it is quoted
  (`"{[name]}"` gives `["Q"]`).
* An interpolated string is built in one buffer, not piece by piece. Holes holding literals or constants are part of
  the text at compile time.
* An empty hole `{}` is positional: it takes the next extra argument of `io.print`, `io.println`, or `fmt.format`.
  The template must be a literal, and the counts must match at compile time.

```
io.println("{} + {} = {}", a, b, a + b)
label := fmt.format("total {} of {limit}", sum(xs))
```

### Format specs

After `:` in a hole, a spec in Rust's syntax: `[[fill]align][0][width][.precision][radix]`.

| Spec | Meaning | Example |
|---|---|---|
| width | at least this many characters | `"{n:5}"` → `  255` |
| `<` `>` `^` | align left, right, center (numbers default right, others left) | `"{s:>5}"` → `   ab` |
| fill | padding character, before the alignment | `"{n:*^7}"` → `**255**` |
| `0` | zero padding after a number's sign | `"{-42:06}"` → `-00042` |
| `.precision` | digits after a float's point | `"{f:.2}"` → `3.14` |
| `x` `X` `b` `o` | integer radix; negatives as two's complement bits | `"{n:08x}"` → `000000ff` |

* A spec is part of the literal. For run-time widths use `s.padStart(w)`, `s.padEnd(w)`, `fmt.fixed(f, digits)`.
* A radix on a non-integer, a precision on a non-float, or zero padding on a non-number is a compile error.
  `"{1:.2}"` makes `1` a float literal.

## Bindings

```
let count: i32 = 0          # annotated
let name: string            # the zero value
total := 0                  # inferred
(x, y) := origin()          # destructure a tuple
let (a, b): (i32, string) = row
(a, b) = (b, a)             # reassign
```

* Bindings are mutable; there is no `mut`.
* A later `let` in a block may shadow an earlier name, and may use it.
* A module-level variable is `let name: Type = value`; the type is required. Initializers run before `main`,
  dependencies first, so declaration order does not matter; a cycle between initializers is an error. A module's
  `init` runs after them ([Initialization](./modules-and-projects.md#initialization-and-finalization)).

## Constants

```
const PAGE_SIZE: i64 = 4096
const BUF_SIZE: i64 = 4 * PAGE_SIZE
const GREETING: string = "hello, " + "world"
const PRIMES: i32[4] = [2, 3, 5, 7]
```

* Computed at compile time from literals, operators, numeric conversions, other constants (`sizes.PAGE_SIZE`
  too), and a static array constant's `length()`. No other calls. Overflow or division by zero is a compile error.
* A number, `bool`, `char`, `string`, or a static array of these. Not assignable, not addressable; each use is a copy,
  except that a static array constant only read (indexed, iterated, formatted) is read in place from read-only data.
* A static array's length is a constant expression (`u8[BUF_SIZE]`, `i32[PRIMES.length() - 1]`); an integer, char,
  or `bool` constant may be a pattern.
* Declared at module level, or in a body, where it is scoped like a variable.

## Type aliases

`type Name = T` names a type transparently: the alias is the type. Use it to document tuples and function types,
whose parts have no names in a signature.

```
# A rectangle: left, top, width, height.
type Rect = (i32, i32, i32, i32)
```

* An alias of a struct or sum type works wherever the type's name does: literals, variants, patterns, receivers.
* Module level only, no type parameters, no self-reference. Another module writes `geometry.Rect`.
* A distinct nominal type over an existing one (`LengthMm` over `i32`) is planned, with its own keyword.

## Operators

* `!` is prefix not; `and`, `or`, `xor` are binary. Each is logical on `bool` and bitwise on integers (`!0` is `-1`).
  Only the logical `and` and `or` short-circuit.
* `and` binds tighter than `xor`, which binds tighter than `or` (C's order for the bitwise operators). All three bind
  looser than comparison, so `x != nil and x.count > 10` needs no parentheses, and `mask and 0xFF == 0` is a type
  error rather than a silent misparse: write `(mask and 0xFF) == 0`.
* Shifts `<<` `>>` bind between comparison and `+`/`-`, as in C ([Numeric Types](./types.md#arithmetic)).
* Compound assignment exists only for arithmetic: `+= -= *= /= %=`.
* Comparisons chain in one direction: `lo <= x < hi` is `lo <= x and x < hi`, evaluating `x` once and
  short-circuiting. Mixing directions is a syntax error; `(a < b) < c` is not a chain.

## Loops

`for` iterates; four conditional loops form a pre-test/post-test × while/until matrix. A body is one statement or a
`{ }` block.

```
while COND do BODY            # pre-test, while true
until COND repeat BODY        # pre-test, while false
do BODY while COND            # post-test, runs at least once
repeat BODY until COND        # post-test, runs at least once
for BINDINGS in ITER do BODY
```

| Iterable | Bindings |
|---|---|
| `a..b`, `a..=b` (half-open, inclusive) | the integer; both ends share one type |
| array `T[]`, `T[N]`, `T[]^` | the element, or `(i, v)` with an `i64` index |
| `string` | the char, or `(i, r)` with its `i64` byte offset |

* Loop variables are bound afresh each pass: assigning one does not affect iteration, and a closure keeps its pass's
  variable.
* An array loop iterates a copy of the array taken at the start, as `ys := xs` makes one: the length is fixed, so
  elements pushed in the body are not visited. Writes to elements not yet visited are seen, unless a push has moved
  the array to new storage ([Arrays](./memory.md#arrays)). To act on elements after the loop, collect them first;
  to remove the elements a loop would find, use `xs.removeWhere(p)`.
* `break` and `continue` target the innermost loop of the same function.
* A `while` condition may bind with `is` ([Testing one pattern](./sum-types.md#testing-one-pattern)).

## `defer`

`defer STMT` runs `STMT` when the enclosing block is left by any route: falling off the end, `return`, `break`,
`continue`. Deferred statements run last to first. The scope is the block, so a `defer` in a loop body runs each
pass.

```
f := open(path)
defer close(f)
```

* The statement captures variables by reference, like a closure, and sees their values at exit.
* A `return` evaluates its value before deferred code runs, so deferred code cannot change it.
* Only as a statement of a `{ }` block; not nested in another `defer`. Deferred code does not run on panic.
