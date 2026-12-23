# Values and Memory

## Values are inline

* Values are stored inline and copied on assignment. A struct field of struct type is embedded; an array of structs
  is one contiguous run. Indirection is opt-in, through a pointer.
* Structs are laid out in declaration order with C alignment, with no hidden fields or reordering.
* Storage location is not part of a type: the compiler decides where each value lives ([Storage](#storage)).

## Arrays

`T[]` is a growable array. An array value is a header (data pointer, length, capacity) that shares its elements:
assigning, passing, or slicing an array copies the header, not the elements.

```
let xs: i32[] = [0, 1, 2, 4, 8]
ys := [1, 2.5]                 # f32[]: an all-literal list with a float is float
tail := xs[2..]                # shares elements: tail[0] = 99 writes xs[2]
copied := xs[2..].copy()       # independent
xs.push(9)                     # grows xs; returns the element
```

* Indices may be any integer type. Lengths and iteration indices are `i64`. Out-of-range indices and slice bounds
  stop the program. The checked forms return a `Maybe` instead: `xs.get(i)` and `xs.slice(lo, hi)`, for indices the
  program has not already checked, such as ones from input.
* Slices: `xs[lo..hi]`, `xs[lo..=hi]`, `xs[lo..]`, `xs[..hi]`, `xs[..]`.
* `xs.insert(i, x)`, `xs.remove(i)`, `xs.swapRemove(i)`, and `xs.removeWhere(p)` change the length in place, as `push`
  does. Removal shifts elements within the shared storage and zeroes the vacated slots, so other copies see both. It
  leaves no spare capacity, since other copies may still hold the vacated slots, so the next `push` moves the array.
* `push` and `reserve` change only the array they are called on. A function that takes `T[]` can write the caller's
  elements; one that grows the caller's array takes `T[]^` or returns the array.
* Growing never overwrites another copy's elements. A slice's capacity is its length, so growing a slice always
  moves it. Of several copies sharing spare capacity, the first to push uses it and the others move. Once copies are
  in different storage, element writes are no longer shared.
* `&xs[i]` points to an element; `&xs` to the array variable.

### Static arrays

`T[N]` has a fixed length (a [constant expression](./syntax.md#constants)) and is a value stored inline, copied on
assignment.

```
let rgb: u8[3] = [10, 20, 30]
let grid: i32[3][2]            # 2 arrays of 3: grid[row][col]
sum(rgb[..])                   # a slice is a T[] sharing the elements
```

* Indexing, `for`, and `length()`; no `push`, `reserve`, or `copy()`.
* A literal is static only where the expected type says so; otherwise it is a `T[]`.
* Only a stored array can be sliced; assign a function's result first.

## Strings and chars

* A `string` is an immutable, always valid UTF-8 byte buffer. `s.length()` is its size in bytes, `s.byteAt(i)` a
  byte (`u8`), `s.charAt(i)` the char starting at offset `i`, and `s[lo..hi]` a view of those bytes. Offsets that are
  out of range or inside a char stop the program; within ASCII text every offset is a char boundary.
* `s.slice(lo, hi)` is the checked form of `s[lo..hi]`, returning a `Maybe string`. `s.floor(i)` and `s.ceil(i)` give
  the nearest char boundary at or before and at or after `i`, clamped to `0..=s.length()`, so `s[..s.floor(80)]`
  keeps at most 80 bytes and never cuts a char.

```
s := "héllo"                   # `é` is bytes 1 and 2
s.slice(1, 3)                  # Some("é"); s.slice(2, 3) is None
s[s.floor(2)..s.ceil(2)]       # "é"
r := s.charAt(1)               # 'é'; the next char is at 1 + r.utf8Length()
```

* `for r in s` yields chars; `for (i, r) in s` also yields byte offsets.
* A `char` is a Unicode scalar value, not a byte and not necessarily one visible character (`é` may be two chars).
  It has comparisons but no arithmetic. `u32(r)` is its value; `string(r)` its text.
* `u8[]`'s `utf8()` gives a `Maybe string`, and `pushString(s)` appends a string's bytes. Invalid UTF-8 from C
  becomes U+FFFD.

## Pointers

`T^` is a pointer. `&x` takes an address, postfix `^` dereferences, and field access, indexing, slicing, and `for`
dereference automatically.

```
let p: Point^ = &line[line.length() / 2]   # into an array
let yp: i32^ = &p.y                         # into a field
p^.x = 10
sp[0] = p^                                  # sp: Point[]^
```

* Addressable: variables, fields, array elements, dereferences. Temporaries are not.
* An interior pointer keeps its whole containing allocation alive.
* No pointer arithmetic and no integer-to-pointer conversion.

### Nil is inert

`nil` is a valid value of every pointer type. Dereferencing it does not fault: reads yield zero values and writes
are discarded, through chains too (`a.b.c.value`).

```
let p: Point^ = nil
p.x = 10             # discarded
x := p.x             # 0
```

`--nil-panic` (on `build`, `run`, `test`) makes every dereference of nil panic instead. Nil models only referential
absence; optional values and failures use `Maybe` and `Result`.

## Storage

Keeping values off the heap is a design goal. Escape analysis, modelled on Go's, places each variable, closure
environment, and array literal:

* **Frame**: a value whose lifetime is bounded by its scope.
* **Local stack**: a value that dies with its frame or loop pass but whose size is known only at run time (a built
  string, a grown array). Each thread has one, at the far end of its stack reservation; a function frees what it
  made on return, a loop at the end of each pass.
* **Caller's storage**: a function that returns storage it made (a returned `&p`, a closure, an array, a string)
  builds it where the caller asks, in the caller's frame or local stack when the caller does not keep it longer.
* **Heap**: everything that may outlive its frame or pass, and anything the local stack has no room for. A tracing
  collector reclaims it; there is no manual free ([Runtime](./runtime.md#garbage-collector)).

A value stored into an array element escapes only when the array does, and a loop may append what it makes to an
array that outlives its passes without moving it to the heap. Calls through function values the compiler cannot
identify make their arguments escape. The analysis is described
in the `//!` comment of `crates/cooper-ir/src/escape.rs`.

### Allocation report

`cooper check --allocations <file | project-dir>` lists every heap allocation site in the program's own files, with
the first reason the analysis found:

```
main.coop:16:5: `a` is on the heap: `&a` is passed to `remember` at 17:5, where `p` is stored in a module-level variable at 9:28
main.coop:28:5: `push` allocates when the array grows: it is stored in a module-level variable at 28:5
```

What a function returns is reported at the calls that put it on the heap. Binding a method to a value receiver, the
C string conversions, and `thread` always allocate.

### Allocation directives

The directives turn the report into assertions. `build`, `test`, and `check` reject a program that breaks one, with
the report's reason.

* `#local` before a local variable: the variable, and what its initializer allocates (a closure environment, an array
  literal), stay in the frame. It says nothing about what the variable points to later.
* `#noalloc` before a module-level function or method: neither it nor anything it calls, the standard library
  included, allocates on the heap. A call through an unknown function value counts as allocating. Local-stack
  storage does not count.

Neither directive changes where anything is allocated. They are checked in the code reachable from `main` or from
the tests.
