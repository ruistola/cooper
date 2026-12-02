# C Interop

A Cooper program calls C functions directly under the target's C calling convention. `extern` is the whole
boundary: there is no `unsafe` block, and the declaration is the visible marker.

## Declaring C functions

```
extern func abs(v: i32): i32
extern func strlen(s: u8^): u64
extern func snprintf(buf: u8^, n: u64, fmt: ffi.CString, ...): i32
```

* Module level, no body, linked under its exact name. Not generic.
* Otherwise an ordinary function: callable from other modules and usable as a value. Two modules may declare the
  same C function with the same signature.
* A final `...` makes it variadic. Extra arguments follow C's default promotions and may be integers, floats,
  `bool`, pointers, or `ffi.CString`. An integer literal is an `i32`, so `%ld` needs `i64(…)`.

## Types at the boundary

| Cooper | C |
|---|---|
| `i8` … `i64`, `u8` … `u64` | `int8_t` … `uint64_t` |
| `f32`, `f64` | `float`, `double` |
| `bool` | `bool` |
| `T^` (`nil` is `NULL`) | `T *` |
| struct of these (static array members included) | the struct with the same member types in order |
| `extern union` of these | the union |
| no return type | `void` |
| `ffi.CString` | `char *` |

* C's `char` is a `u8`. Cooper's `char` does not cross.
* Strings, dynamic arrays, tuples, sum types, function values (except callbacks below), and structs containing them
  do not cross. Pass a buffer as `&xs[0]`, and a string's bytes as `s.data()` (no NUL; C must not write).
* C may use a Cooper pointer during the call but must not keep it.

## Unions

```
extern union Value { n: i64, f: f64, p: u8^, bytes: u8[8] }
```

An untagged C union: members overlap, and reading one that was not written last reinterprets the bytes. A literal
sets one member over zeroed bytes (`Value{f: 1.5}`). It is a copied value type, not comparable, not generic, and
formats as `Value{...}`. A pointer in any member keeps its target alive.

## Strings

`std.ffi` converts between Cooper strings and NUL-terminated C strings, copying each time:

```
use { std.ffi }

extern func getenv(name: ffi.CString): ffi.CString
home := string(getenv(ffi.CString("HOME")))
```

* `ffi.CString(s)` copies to fresh memory; an embedded NUL ends the C string.
* `string(c)` copies back; `NULL` gives `""`.
* `ffi.copyBytes(p, n)` copies `n` bytes into a `u8[]`.

## Callbacks

A parameter of function type is a C function pointer. The argument must be a named module function or C function
with integer, float, `bool`, or pointer parameters and result. Closures, methods, and function variables cannot be
passed; C APIs carry state in a `void *` argument instead.

```
extern func qsort(base: i32^, n: u64, size: u64, cmp: func(i32^, i32^): i32)
qsort(&nums[0], 5, 4, descending)
```

A callback runs on the calling thread, or, if C calls it from its own OS thread, on a new Cooper thread.

## Pointers written by C

C may read Cooper memory and write non-pointer data into it. C that stores a Cooper pointer into Cooper memory calls
`cooper_store_pointer(void **slot, void *value)` from `cooper_ffi.h`, which the build provides, so the collector sees
the store. C that moves Cooper pointers itself (`qsort` over an array of pointers) is not supported.

## Blocking calls

A C call may block (`sleep`, `read`). Other threads keep running and the collector does not wait for it
([Concurrency](./concurrency.md#threads)).

## Linking

The C standard library is always linked. A project adds libraries and sources in `project.toml`:

```toml
[c]
libraries = ["m", "sqlite3"]   # -lm -lsqlite3
sources = ["native/shim.c"]    # relative to the project root
```

## Not yet

C functions returning function pointers, exporting Cooper functions to C by name, C global variables.
