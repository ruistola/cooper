# Memory and the Object Model

## Values live inline

Every type has a well-defined zero value, and values are stored inline. A struct field of
struct type is embedded in the enclosing struct, and an array of structs is one contiguous
run of struct bytes. Indirection is opt-in, through a pointer.

```
struct Point { x: i32, y: i32 }

let p: Point          # two i32 fields, inline
let line: Point[]     # contiguous Points
```

## Storage

Storage location is not part of a type. Escape analysis, modelled on Go's, places a value on
the (green-thread) stack when its lifetime is bounded by its scope, and on the heap only when
it must outlive it; keeping as much as possible off the heap is a goal. Storage whose size is
known only at run time, such as a string a function builds or an array it grows, goes on the
thread's *local stack*, a second stack in the same reservation, which a function frees when it
returns, and a loop when each pass ends if the storage was needed only for that pass. A function
that returns storage it made (a variable whose address it returns, a closure, an array, a string)
builds it where its caller asks: in the caller's frame, or on the caller's local stack, when the
caller does not keep the result past its own frame, otherwise on the heap. Storage made in a loop
pass that outlives the pass is on the heap, except an array that the loop grows. When the local
stack is out of room, storage goes to the heap. A tracing garbage
collector, modelled on Go's Green Tea collector, reclaims heap memory; there is no manual
free. The collector does not relocate objects, and it resolves an interior address to its
containing allocation through span metadata. `cooper check --allocations` lists what a program puts on the
heap, and why ([Performance](./performance.md#allocation-report)).

## Pointers and addressability

A pointer `T^` refers to a value of type `T`. `&x` takes the address of an **addressable**
operand: a variable, a struct field, a built-in array element, or a dereference. Temporaries
are not addressable. Because values are inline, a pointer may point into an aggregate:

```
let mid: Point^ = &line[line.length() / 2]   # into an array
let yp: i32^ = &mid.y                         # into a field
```

An interior pointer keeps its whole containing allocation alive.

Pointers are safe: there is no pointer arithmetic and no integer–pointer conversion. Raw
pointers, if offered, will belong to a separate `unsafe` facility.

## Nil is inert

`nil` is a valid value of every pointer type and means "no target". Dereferencing nil does
not fault. A nil pointer behaves as a stateless stand-in for its pointee type: reads yield
zero values, and writes are discarded.

```
let p: Point^ = nil
let x: i32 = p.x     # 0
p.x = 10             # discarded
let y: i32 = p.x     # still 0
```

Chains propagate: `a.b.c.value` through a nil link yields the zero value of `value`. Code
that depends on a pointer being live checks for nil explicitly. Building with `--nil-panic`
offers the traditional treatment instead: every dereference of a pointer stops the program
with a panic naming the source location. It is a choice about how an application treats nil,
independent of debug or release builds. Nil models only referential absence. Optional values and failures use sum types (`Maybe T`, `Result T E`).
