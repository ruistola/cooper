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

## Initialization and finalization

A module is initialized once, before `main`: its variables' initializers run, then its `init`, if it declares one.
When `main` returns, each initialized module's `deinit` runs, if it declares one.

```
# store/store.coop
use { db }

let conn: db.Conn
let ready: bool

func init() {
  conn = db.open("store")
  ready = conn.ping()
}

func deinit() {
  conn.close()
}
```

* `init` is a module-level `func init()`, with no parameters or result, in any one file of the module.
* A module initializes after every module it depends on, so its `init` can use them. Only the modules the program's
  `main`, or a test program's tests, depend on (directly or not) are initialized.
* `init` cannot be called or referenced. A failure in it is a panic, which ends the program.
* `deinit` is declared as `init` is. It is for releasing what lives outside the process: closing a remote session,
  flushing buffered output. Modules finalize in the reverse of their initialization order, so a module's `deinit`
  can still use the modules it depends on.
* The `deinit`s run only when `main` returns, then the program exits with `main`'s status. A panic or a C `exit`
  skips them, since the program may then be in an inconsistent state where running more code could deadlock or
  panic again. A resource that must be released even then needs a process outside the program to watch it.
* The `deinit`s release what other threads may be using, so no other thread may still be running when they start:
  `main` stops its threads and waits for them before it returns ([Thread groups](./concurrency.md#thread-groups)).
  Otherwise the program panics instead of running the `deinit`s: as soon as every thread left is blocked (waiting
  for input or in a C call counts as blocked), or after a second if some keep running. A thread that reads input
  can be stopped by waiting for the input together with its group's cancellation
  ([Reads as events](./io.md#reads-as-events)). Without any `deinit`, the other threads simply end with the program.
* A test program initializes before each test and finalizes after a test that passes.
* To set a module up again in a test, put the work in a function that `init` calls, and expose that through a
  `#testAccess` file ([Tests](#tests)).

## Visibility

Everything a module declares is public, except the declarations of a file marked `#private`:

* Its functions, methods, variables, constants, and aliases are visible only within the module (tests included).
* Its structs and enums are **abstract** outside the module: other modules can name, hold, copy, compare, and
  format them, and call the methods other files declare on them, but not access fields, write literals, construct
  variants, or match them.

File directives (`#private`, `#testOnly`, `#testAccess`) go before the file's `use` block, after any opening
comments.

## Tests

`cooper test <project-dir | file.coop> [name-filter]` builds and runs a project's tests.

```
# mathx/math.coop
use { std.testing }

func add(a: i32, b: i32): i32 { return a + b }

#test
func addsNegatives() {
  testing.check(add(-2, 3) == 1, "-2 + 3")
}
```

* `#test` marks a test: a module-level function with no parameters or result. It can be in any file of the module
  and sees all of the module.
* A file marked `#testOnly` is test code: helpers, and tests. A module whose files are all `#testOnly` holds helpers
  for the tests of other modules; only `#testOnly` files can `use` it.
* Test code, the tests and the `#testOnly` files, is visible only to test code. `build` and `run` leave it out;
  `check` and `test` check the program without it first, so production code cannot depend on it.
* `#testAccess` on a `#private` file makes it public to test code in other modules. It is for hooks such as a reset
  of module state or an initializer with test arguments: the module can call them in production, other modules
  only in tests.

```
# counter/state.coop
# Module state, and a reset for the tests of other modules.

#private
#testAccess

let count: i32 = 0

func reset() { count = 0 }
```

* `testing.check(ok, message)` and `testing.fail(message)` fail a test, reporting their source location. A panic
  fails it too.
* Each test runs in its own process, so a failure ends only that test, and module state starts afresh in each. The
  filter selects tests whose name (`module.function`) contains it. The exit status is nonzero if any test failed.
* Not yet: parallel runs, timeouts, subtests, benchmarks.
