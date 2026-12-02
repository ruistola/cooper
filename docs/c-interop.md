# C Interop

A Cooper program calls C functions directly, under the C calling convention of its target.

## Declaring a C function

```
extern func abs(v: i32): i32
extern func strlen(s: u8^): u64
extern func moveBy(p: Point^, dx: i32)
```

An `extern func` declares a C function at module level, with no body. It is linked under its
name exactly as written, not mangled. Its signature cannot be generic. Otherwise an extern is
an ordinary module function: it is called, by other modules too, and used as a function
value like any other. Two modules may declare the same C function, but only with the same
signature.

`extern` is the whole boundary. There is no `unsafe` block: a C function can do anything,
and its declaration is the visible marker of that.

## Types at the boundary

| Cooper | C |
|---|---|
| `i8` … `i64`, `u8` … `u64` | `int8_t` … `int64_t`, `uint8_t` … `uint64_t` |
| `f32`, `f64` | `float`, `double` |
| `bool` | `bool` (`_Bool`) |
| `T^` (`nil` is `NULL`) | `T *` |
| a struct of these, nested structs included | the struct with the same members in order |
| an `extern union` of these | the union with the same members |
| no return type | `void` |

C's `char` is a byte: a `u8` (or `i8`) here, and a `char *` a `u8^`. Cooper's `char` is a Unicode
scalar value and does not cross the boundary.

A Cooper struct is laid out in declaration order with C alignment, so it matches the C struct
declaring the same member types in the same order, by value or through a pointer. The member
names need not match. A struct may hold a static array (`rgb: u8[3]`), which is the C array
member. Strings, dynamic arrays, tuples, sum types, and function values cannot cross, nor can a
struct containing one, and neither can a static array on its own, since C passes an array as a
pointer: pass `&a[0]`.

```
struct DivT { quot: i32, rem: i32 }
extern func div(a: i32, b: i32): DivT     # the C library's div_t div(int, int)
```

A C buffer is a `u8^`, and `&xs[0]` points into an array's storage, so C can read or fill
a Cooper buffer. A string's bytes are reached with `s.data()`, a `u8^` to the first byte
(with no terminating NUL) that C must not write through:

```
let bytes: u8[] = [104, 105, 0]
n := strlen(&bytes[0])            # 2
```

C may use a Cooper pointer for the duration of a call, but must not keep it afterwards.

## Unions

An `extern union` declares a C union: its members overlap, each starting at the union's first
byte, and the union is as large as its largest member and aligned as its most aligned one.

```
extern union Value { n: i64, f: f64, p: u8^, bytes: u8[8] }

struct Event { kind: i32, value: Value }   # struct { int32_t kind; union { … } value; }
```

A member is any type that crosses to C, or a static array of such values. There is no tag:
writing a member overwrites the bytes the others read, and reading a member that was not
written last reinterprets those bytes, as in C. A literal sets exactly one member, over zeroed
bytes (`Value{f: 1.5}`), and the zero value is all zero bytes.

An `extern union` is a value type like a struct: it is copied, passed to C by value or through a
pointer, and held in structs, arrays, and other unions. Since its current member is unknown, it
cannot be compared with `==` or used as a map key, and `string(v)` shows only its name
(`Value{...}`). It cannot be generic. A word that is a pointer in some member keeps its target
alive while the union is reachable, whichever member it currently holds.

## Strings and buffers

A Cooper `string` is its bytes and their count, with no terminating NUL, so it does not
cross to C as is. The compiler-provided module `std.ffi` declares the C string type and
copies between the two representations:

```
use { std.ffi }

extern func getenv(name: ffi.CString): ffi.CString

home := string(getenv(ffi.CString("HOME")))
```

* `ffi.CString` is a NUL-terminated C string, `struct CString { data: u8^ }`. It crosses to C as
  a `char *`; its zero value is `NULL`.
* `ffi.CString(s)` converts a string by copying its bytes and a terminating NUL to fresh
  memory. A NUL inside the string ends the C string there. It is a conversion like any
  other, spelled with the type's name.
* `string(c)` converts back, copying the bytes before the NUL. A `NULL` C string yields
  `""`.
* `ffi.copyBytes(p: u8^, n: i64): u8[]` copies `n` bytes into a new array; a negative `n` stops
  the program. Reading through `nil` yields zeros, as any load through nil does.

Each copy is independent of its source: C may free or reuse its memory afterwards, and a
`CString` stays valid however the Cooper string it came from is used.

## Storing Cooper pointers from C

C may read Cooper memory freely and write non-pointer data into it. C that stores a Cooper pointer into Cooper
memory (a heap object, a module-level variable, or a Cooper frame it was given an address in) does it with
`cooper_store_pointer(void **slot, void *value)`, declared in `cooper_ffi.h`, which a project's C sources include
(the build provides it):

```c
#include "cooper_ffi.h"

cooper_store_pointer((void **)&from->next, to);
```

C code that moves Cooper pointers around within Cooper memory itself, such as the C library's `qsort` over an array
of pointers, is not supported: sort in Cooper.

## Linking

The C standard library is always linked, so a single file can call it. A project names
further libraries and its own C sources in a `[c]` table in `project.toml`:

```toml
name = "demo"

[c]
libraries = ["m", "sqlite3"]   # linked as -lm -lsqlite3
sources = ["native/shim.c"]    # relative to the project root, compiled with the program
```

## Variadic functions

A final `...` declares a C function that takes further arguments, as `printf` does. A call
passes any number of extra arguments, each as its own type under C's default promotions:
integers narrower than `int` and `bool` widen to `int`, and `f32` to `double`. Only integers,
floats, `bool`, pointers, and `ffi.CString` can be passed this way, and a variadic function cannot
take or return a struct by value. Number the arguments carefully: an integer literal is an
`i32`, and `%ld` wants an `i64`.

```
extern func snprintf(buf: u8^, n: u64, fmt: ffi.CString, ...): i32
n := snprintf(&buf[0], 64, ffi.CString("%d-%s"), 42, ffi.CString("hi"))
```

## Callbacks

A parameter of a function type is a C function pointer. The argument must be the name of a
function (a module function, or a C function), whose parameters are integers, floats, `bool`,
or pointers and whose result is one of these or nothing. A function literal, a closure, a
nested function, a method, or a variable holding a function value cannot be passed, since a C
function pointer has nowhere to keep an environment: C APIs carry state in a `void *` argument,
which here is a pointer the callback casts back.

```
extern func qsort(base: i32^, n: u64, size: u64, cmp: func(i32^, i32^): i32)

func descending(a: i32^, b: i32^): i32 { … }
qsort(&nums[0], 5, 4, descending)
```

A callback runs on the caller's thread during the C call, or later if C keeps the pointer
(`atexit`). Deferred code and panics behave as anywhere else. C may also call it from an OS
thread of its own: the callback then runs on a new Cooper thread while that OS thread waits
for its result. Since such a call can come at any time, a program that passes callbacks to C
is not stopped as deadlocked when all its threads are blocked.

## Blocking calls

A C function may block (`sleep`, `read`, a lock). While a thread is in a C call, its OS
thread lets other Cooper threads run on the processor it held, and the collector does not
wait for it, so a blocking call stops neither the other threads nor a collection. See
[Concurrency](concurrency.md#scheduling).

## Not supported yet
* A C function returning a function pointer.
* A Cooper function exported under its own name for C to call, and C global variables.
