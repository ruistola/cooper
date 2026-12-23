# Functions

## Declarations

```
func add(x: i32, y: i32): i32 {
  return x + y
}
```

* No return type means unit. A function body yields a value only through `return`, though other blocks evaluate
  to their trailing expression.
* `main` is `func main()` or `func main(): i32`, whose result is the exit status.
* A module's top-level names share one unordered namespace across its files; a duplicate is an error. Nothing is
  overloaded.

### Variadic parameters

The last parameter may be `name: ...T`, seen in the body as a `T[]`:

```
func max(vals: ...i32): i32 { … }
max(3, 9, 4)
max(nums...)            # passes nums itself, sharing its elements
```

The function's type takes an array (`func(i32[]): i32`). Function literals and nested functions cannot be variadic.

## Function types

`func(A, B): R`. Parameter names may be written as documentation and need not match: `func(buf: u8[]): i32`.
Name a long one with a [type alias](./syntax.md#type-aliases).

## Function literals and nested functions

```
double := func(x: i32): i32 { return x * 2 }
tens := map(xs, func(x) { return x * 10 })   # types left to inference

func fib(n: i32): i32 {                       # nested: may call itself
  if n < 2 then return n
  return fib(n - 1) + fib(n - 2)
}
```

* A literal's parameter and return types may be omitted; uses anywhere in the enclosing body fix them.
* A nested function has a full signature, is in scope from its declaration, and may be generic. Two nested
  functions cannot call each other.
* `return` leaves the innermost function; `break` and `continue` cannot cross a literal.

### Captures

Captures are by reference: the variable is shared and lives as long as any closure that captures it. Each
execution of a binding is a fresh variable, so closures made in a loop each keep their own pass's variable. A
closure holds a copy of a variable that nothing writes after its declaration (assignment, growth, or taking its
address), so the variable need not outlive its frame.

```
count := 0
inc := func() { count += 1 }
inc()                                                  # count is 1
for i in 0..3 do fs.push(func(): i32 { return i })    # fs[k]() is k
```

## Methods

Methods are declared outside their type, with an explicit receiver. Struct declarations hold only fields.

```
(p: Product) func isAffordable(budget: i32): bool { return p.price <= budget }
(p: Product^) func discount(amount: i32) { p.price -= amount }
```

* A value receiver gets a copy; a pointer receiver mutates the caller's value. Calls take the address implicitly.
* Methods are declared only in the module that defines the type. A method name may not equal a field name.
* `product.isAffordable` without a call is a function value bound to the receiver (a pointer, or a copy of a value
  receiver). The receiver is not part of its type.
* A field of function type holds a per-instance function; a method is shared by all instances.

### Methods of built-in types

Each built-in type has a home module in the standard library that declares its methods in ordinary Cooper. Home
modules are part of every program, so the methods need no `use`.

| Type | Methods in |
|---|---|
| `string` | `crates/cooper-frontend/std/strings/strings.coop` (`slice`, `floor`, `contains`, `split`, `trim`, `parseInt`, …; `strings.Builder`, `strings.join`) |
| `T[]` | `crates/cooper-frontend/std/arrays/arrays.coop` (`get`, `slice`, `map`, `filter`, `reduce`, `sort`, `insert`, `remove`, …) |
| `char` | `crates/cooper-frontend/std/strings/chars.coop` (`isLetter`, `toUpper`, `isAsciiDigit`, …) |
| numeric types | `crates/cooper-frontend/std/math/math.coop` (checked conversions `toU8`, …) |

The methods the compiler implements are in `crates/cooper-frontend/src/builtins.rs` (`length`, `push`, `copy`, `byteAt`, `charAt`, …).

* String methods work in byte offsets. Classification and case mapping are Unicode's
  ([Strings and chars](./memory.md#strings-and-chars)); the ASCII-only versions say so in their names
  (`isAsciiLetter`, `toAsciiLower`).
* `contains` and `find` need a comparable element type; `sort` needs numbers or chars. Both sorts are stable.

## Polymorphism

There are no interfaces. A function takes the capability it needs as a function-typed parameter, and any function
value of that type satisfies it: a named function, a bound method, or a literal.

```
func process(read: func(u8[]): (i32, Error)) { … }

process(myFile.read)
process(func(b: u8[]): (i32, Error) { … })
```

* A function value is a code pointer and an environment pointer; a call through it is one indirect call. Where the
  compiler knows the function passed, it compiles a direct call.
* Several capabilities travel as separate parameters or as a struct of function fields. There is no run-time query
  for capabilities; values whose capabilities differ by case are a sum type.

### Methods across variants

If every variant of a sum type has one payload whose type has a method of the same name and signature (with a
value receiver), the method can be called on the sum type value, and dispatches on the variant.

```
enum Attack { Melee(Melee), Ranged(Ranged) }   # both payloads declare isLethal(): bool

func anyLethal(attacks: Attack[]): bool {
  for a in attacks do if a.isLethal() then return true
  return false
}
```

A missing or mismatched method is a compile error naming the variant. The method can be called, not bound as a value.
