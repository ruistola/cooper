# Modules and Projects

## Projects

* A project is a directory with a `project.toml`. A root `main.coop` makes it a program; otherwise it is a library.
* Each subdirectory is a module named by its path: `server/auth/` is `server.auth`. Root files form the module
  `main`. `module_root = "src"` in `project.toml` moves the root.
* Every `.coop` file in a directory belongs to its module; sources never declare their module. A module's files share
  one namespace.
* A subdirectory with its own `project.toml` is a sub-project. How a parent uses it is not decided.
* C libraries and sources are listed in a `[c]` table ([C Interop](./c-interop.md#linking)).
* Planned: external dependencies declared by source location and version (`http = "github.com/fast/http@v2.1.0"`),
  with no central registry, and distributed libraries with generated interface files. The loader does not support
  them yet.

## `use`

```
use {
  std.io,
  std.sync,
  http as web,
}

func main() {
  let wg: sync.WaitGroup
  io.println("waiting")
  wg.wait()
}
```

* A `use` names a module, never an item. The module is bound under its last path segment or its `as` alias, and
  everything from it is qualified with that name: `io.println`, `sync.Channel i32`, `geo.Shape.Circle(r)`.
  `std.io.println` is an error.
* Methods are reached through values, unqualified. A variant whose type inference fixes is written bare.
* `use` is file-scoped and does not propagate: `use { server }` does not bring in `server.auth`, and nothing is
  re-exported.
* A module name shares the file's top-level namespace; a collision is an error at the `use`. A local variable may
  shadow it.
* A dependency cycle between modules is an error.
* Because names always appear qualified, they are chosen to read well that way: `strings.Builder`, not
  `strings.StringBuilder`.

Path resolution: `std.…` is the standard library (Cooper source in `crates/cooper-frontend/std/`, compiled with the
programs that use it); otherwise a module of this project under the module root.

## Visibility

Everything a module declares is public, except the declarations of a file that starts with `#private`:

* Its functions, methods, variables, constants, and aliases are visible only within the module (tests included).
* Its structs and unions are **abstract** outside the module: other modules can name, hold, copy, compare, and
  format them, and call the methods other files declare on them, but not access fields, write literals, construct
  variants, or match them.

## Tests

`cooper test <project-dir | file_test.coop> [name-filter]` builds and runs a project's tests.

```
# mathx/mathx_test.coop
use { std.testing }

func testAdd() {
  testing.check(add(2, 3) == 5, "2 + 3")
}
```

* A test is a function named `test` followed by a capital letter or digit, with no parameters or result, in a file
  ending in `_test.coop`. It belongs to its directory's module and sees all of it. Other functions there are helpers.
* `testing.check(ok, message)` and `testing.fail(message)` fail a test, reporting their source location. A panic
  fails it too.
* `build` and `run` leave test files out; `check` includes them. A library needs no `main` to be tested.
* Each test runs in its own process, so a failure ends only that test. The filter selects tests whose name contains
  it. The exit status is nonzero if any test failed.
* Not yet: parallel runs, timeouts, set-up and tear-down, benchmarks.
