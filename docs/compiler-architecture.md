# Compiler Architecture

The compiler is a Rust Cargo workspace.

## Crates

* **cooper-frontend** — lexing, parsing, and every semantic pass over an in-memory `Project`.
  It touches neither the filesystem nor the host, so it runs anywhere (including WebAssembly)
  and tests drive it from in-memory sources.
* **cooper-ir** — the typed lowering IR and monomorphization: the seam between the frontend
  and a backend.
* **cooper-llvm** — the backend: emits a monomorphized program as textual LLVM IR, and holds
  the C runtime (`runtime/cooper_rt.c`) every program links against. `layout.rs` maps types
  to LLVM layouts, `mangle.rs` names symbols, and `function.rs` emits one function body, with
  `function/` extending it by responsibility (control flow, operators, calls, arrays).
* **cooper-cli** (binary `cooper`) — the host driver: the filesystem loader, the build
  pipeline, and the `check` (with `--allocations`, the allocation report), `build`, and `run` commands. All filesystem, process, and `toml`
  use lives here.

## Frontend

* **lib.rs** — Pipeline entry points. [`analyze_project`] runs the frontend over a `Project` and
  returns every diagnostic. `check_project` does the same and, for a clean project, returns its
  checked form (each file's declarations, symbol table, and checker tables, plus all type
  definitions) for lowering. [`analyze`] wraps one source snippet as a program.
* **project.rs** — The input model: a `Project` is a manifest plus `Module`s, and a module is
  one or more `SourceFile`s whose top-level declarations share one namespace.
* **modules.rs** — Module-graph analysis. It parses every file, resolves `use` bindings,
  orders modules topologically (rejecting cycles), and analyzes each module against its
  dependencies' exported interfaces, never their bodies. Imports are file-scoped and
  stripped from the interface a module exports, as are the functions, methods, variables,
  constants, and aliases of its `#private` files. Their types stay in it, flagged in `TypeDefs`, and the
  checker rejects field access, literals, variants, and patterns of them in other modules. A
  used module's types join the file's symbol table under their qualified name (`sync.WaitGroup`),
  which the parser reads as one name in types and patterns, so resolving a type name needs no
  notion of modules; qualified expressions (`io.println`) go through `Type::Module` instead.
* **lexer.rs** — Tokenization with [`logos`].
* **parser.rs** — Hand-written recursive descent with Pratt expression parsing. It recovers at
  statement boundaries to report many errors per run. The token cursor, recovery, and
  semicolon inference live in `parser.rs`; `parser/` extends it by syntactic category:
  `exprs.rs`, `stmts.rs`, `patterns.rs` (with `match`), and `decls.rs` (declarations, `use`
  blocks, and type expressions). It also checks where each directive stands, and records what
  `#local` and `#noalloc` assert (`ast::Contracts`, by span) for the IR to check.
* **ast.rs** — Every node is a `{ kind, span }` pair with a closed `*Kind` enum, so every
  `match` is exhaustiveness-checked.
* **types.rs** — The `Type` enum, nominal identities, equality, substitution, and the
  `TypeDefs` table. `Type::Infer` denotes a body-local inference variable.
* **infer.rs** — Union-find variables and structural unification, with an occurs check,
  literal classes, deep resolution, and literal defaulting.
* **builtins.rs** — The fixed method sets of built-in types (array `length`, `get`, `set`,
  `push`).
* **consts.rs** — Evaluates a module's `const` initializers, after type names are registered and
  before any type is resolved, since a constant may give a static array's length. The checker
  records each use of a constant by span, and lowering emits its value as a literal.
* **diag.rs** — Diagnostics, each with the [`Span`] and file it refers to.
* The semantic passes run per module, each only if the previous one reported no errors:
  1. **resolve.rs** — Builds the symbol table (`Globals`) and checks declaration signatures.
     It runs in phases across all of a module's files: register every type name, resolve
     member and variant types, reject types that contain themselves by value, then resolve
     functions, methods, and variables. Declaration order therefore never matters.
  2. **typecheck.rs** — HM(X)-style constraint inference per function body and for module-level
     statements; the model is described in [Type System](./type-system.md#inference). Expressions
     generate constraints (equalities, predicates, and member obligations) that
     `finish_body` solves at the end of each body.

     `finish_body` runs obligations to a fixed point, defaults unbound literals, runs
     obligations again, reports unresolved obligations, and checks predicates and literal
     ranges. It resolves the per-file `span → Type` and `span → ItemRef` tables, including
     callable type arguments. Unbound variables are diagnosed, and lowering never sees
     `Type::Infer`.

     A predicate or literal on a generic declaration's own type parameter is recorded as a
     requirement rather than checked, and every instantiation of a generic declaration is
     recorded. Once all of a module's files are checked, `typecheck/requirements.rs` passes
     requirements from callees on to generic callers until none is added, checks every
     instantiation against them, and stores them in the module's `Signature`s for the
     modules that import it.

     The checker's state, statements, and core expressions live in `typecheck.rs`; submodules
     in `typecheck/` extend it by responsibility: `solve.rs` (obligations, predicates,
     `finish_body`), `requirements.rs` (the requirements of generic declarations), `patterns.rs` (`match` and exhaustiveness), `literals.rs` (numeric
     literals and their decoding), `calls.rs` (calls, references, variants), and `access.rs`
     (struct construction, members, elements, assignment).
  3. **semantic.rs** — Control-flow checks: every path returns a value where the function
     needs one, and no code follows a `return`.

**Types are nominal references.** A struct or sum `Type` holds only its identity (`TypeId`:
defining module and name) and type arguments. Members and variants live once in `TypeDefs`
and are read substituted by those arguments. This allows self-reference through pointers,
keeps same-named types from different modules distinct, and makes equality cheap. Callables
have identities too (`Callable`: module and name, receiver type and name, or a function
literal's index within the declaration it is lifted from).

**Closures.** The checker checks a function literal's body (and a nested function's) inline,
sharing the enclosing body's constraints, and records each literal's *captures*: the
variables of enclosing bodies it names, found below the literal's own scopes. `Typed` hands
them to lowering keyed by the literal's span.

## Lowering IR

`cooper-ir` lowers a checked program from the frontend's tables, so nothing is re-resolved or
re-inferred. Every node carries its resolved type, and every callee names its declaration.
Lowering also desugars: `if` to `match`, `match` to a decision tree, and index syntax and array
methods to intrinsics. The IR types live in `ir.rs`, the lowering in `lib.rs`, and the
compilation of patterns to decision trees in `decision.rs`.

Lowering lifts every function literal and nested function out as a `Function` of its own,
numbered in source order within its top-level declaration, inheriting that declaration's
binders and listing its captures as an `env`. In its place stays a `Closure` node naming the
lifted function and the captured variables. A nested function lowers to its variable, then
an assignment of its closure, so the closure can capture the variable and recurse. A generic
nested function is lifted with its own binders appended to the declaration's. Its variable
holds only the environment (`GenericClosure`), and each use builds the function value of one
instantiation from it (`Instantiate`), so every instance shares the captured variables.

A module-level variable lowers to a `Global` place and an `Initializer` function that
evaluates its initializer and stores the result. `init.rs` orders the initializers module by
module (dependencies first), and within a module by the dependencies between variables found
by following references through function bodies; the backend zero-initializes each global and
runs the initializers before `main`.

An `is` test lowers to a boolean `Match` whose success arm assigns the pattern's bindings to
locals the condition's consumer (`if`, `while`, or the enclosing expression) declares around
it. The checker names each such variable uniquely and records every use under that name, so
shadowing and closure captures need no scope tracking in lowering. A `while` whose condition
binds becomes `while true` testing inside its body, so the variables are fresh each pass.

A `return`, `break`, or `continue` in expression position lowers to a block that runs the
jump, then an `Unreachable` value of the expression's type. The checker types it as a fresh
inference variable that the surrounding arm or branch determines.

A `defer` lowers like a function literal: its function value is bound to a local at the
`defer`, and lowering expands a call of it at every exit from the block. It keeps a stack of
the deferred calls of each block being lowered, and a `return` (after saving its value), `break`,
or `continue` runs those of every block it leaves. The backend sees only ordinary calls.

A call of a method across a sum type's variants lowers to a `match` on the receiver, whose
arm for each variant calls that variant's method on its payload. The checker records the
method each variant supplies, keyed by the callee and the variant's position, and the
receiver and arguments are evaluated once before the `match`.

A static array is an LLVM `[N x T]` value, copied like any aggregate. The array operations
take a `{ pointer, length, capacity }` view of their operand, which for a static array is built
over its storage (the variable, field, or element it is, or a temporary when it is none), so
indexing, `for`, `length()`, and slicing share the code of dynamic arrays.

**Escape analysis** (`escape.rs`) runs over the monomorphized program and decides, per function,
which local variables must live on the heap (`Function::escapes`); the backend keeps every other
local, closure environment, and array literal's storage in the frame. It is a flow-insensitive
points-to analysis in the manner of Go's: each value is the set of storage whose address it may
hold, and an address that reaches a `return`, a global, memory written through a pointer or into a
heap array, an argument a callee may keep, or an unknown callee makes that storage escape, along
with whatever it points to. Reads through a pointer yield what the pointed-to variables, array
literals, and closure environments hold. What an operation builds (`Built`: an array's grown storage or `copy`, a
string's text) is storage of its own, holding what its elements point to. Storage reachable from a variable
declared outside the loop that made it escapes too, since a frame slot is shared by every iteration
while each pass binds a fresh variable. The analysis keys variables by name, so it first renames
(`rename.rs`) every declaration after the first of a name to `name'n`, resolving uses as the
backend's scopes do. Summaries say, per parameter, whether it escapes or flows to the result, and
separately whether what it points to does, so that a call such as a pointer-receiver method keeps
its argument in the caller's frame even when the callee keeps something read through it. A
closure's summary says the same of each captured variable, by position. Summaries are computed to
a fixpoint over the whole program, so recursion is handled. A C function keeps no pointer it is
passed, but may return one derived from an argument. A call's result may also be storage the callee
made, holding what the callee was given, which the analysis models as a symbol per call site.
A variable that escapes only by being returned, is declared outside any loop, and is held by nothing
else that escapes, is the function's *destination* (`Escapes::destination`): the function takes a
hidden first argument, `%dest`, and builds the variable there, or on the heap when it is null. A
caller passes a slot in its frame when the call's result symbol does not escape it, and null
otherwise; a function whose result is such a call's can pass its own `%dest` on instead. Thunks and
C callbacks pass null.
Storage that does not escape but cannot be in the frame, because its size is known only at run time or it is
returned, goes on the thread's *local stack* (`Escapes::placements`), which the runtime bump-allocates at the low end
of each thread's stack reservation (`sched.c`); compiled code finds its header from the frame address. A function
with such storage takes a mark (the header's `top`) on entry and stores it back on return (`Escapes::region`). A
loop whose passes make storage needed only for that pass does the same for each pass (`Escapes::resets`), so storage
made in it that outlives a pass goes on the heap; elsewhere only an array's growth may outlive the pass that makes
it, when the array is a variable declared outside the loop, which the loop neither assigns nor grows otherwise: each
move doubles its capacity, so the loop leaves at most twice what the array keeps. A function whose returned storage
could be on the local stack (`Escapes::local_results`, a fixpoint over the calls whose results functions return)
takes a hidden `i32 %local`: when it is nonzero, the function leaves that storage on the local stack, in its
caller's region, instead of on the heap. Thunks and C callbacks pass zero.
The analysis keeps the first reason it finds for each escaping symbol (returned, stored where, passed to
which callee, captured by which closure), and `allocations.rs` turns those reasons, with the operations that
always allocate, into the allocation report of `cooper check --allocations`
([Performance](./performance.md#allocation-report)). The same sites check the `#local` and `#noalloc`
directives after lowering (`allocations::contracts`): a function allocates when it has a site of its own, or
calls one that allocates or a function value, found by a fixpoint over the calls.

**Garbage collection.** The backend gives every heap allocation a type descriptor (`gc.rs`) and the driver writes the
runtime's `cooper.h` and `cooper_gc.c` beside the program; see [Garbage Collector](./garbage-collector.md).

**Monomorphization** (`mono.rs`) is an IR-to-IR pass. Lowering keeps a generic function as a
template. Starting from the non-generic functions, the pass instantiates each referenced
declaration once per distinct set of type arguments and follows the references each instance
makes. Unreached templates are dropped, and polymorphic recursion is an error once type
arguments exceed a size bound. `lower_program` runs lowering and monomorphization over a
whole project, producing a `Program` of concrete functions plus the `TypeDefs` a backend needs
for layout.

**Specialization** (`specialize.rs`) runs after monomorphization, before escape analysis, which
otherwise has to assume that a call through a function value keeps everything it passes. A call
through a variable whose function value is known becomes direct: a named function's call, or a
call of a function literal's lifted function with the environment the variable holds
(`Instantiate`). Such a variable is bound once, to a function literal, a named function, or
another such variable, and is never assigned again, has no address taken, and is not captured.
A call that passes known function values to parameters that the callee calls or passes on,
and never assigns, calls a copy of the callee specialized on them
(`Callable::Specialized`), in which those parameters are such variables, one copy per callee
and set of values. The copy still takes the function value, for its environment. Functions no
longer reached are dropped.

**The runtime stays behind the IR boundary.** Runtime-touching operations (allocation, array
growth, copies) are abstract typed *intrinsics*, not runtime calls. A backend realises them
under whatever memory and concurrency model it adopts, so those choices need no IR change.

## Backend and build

`cooper build <file | project-dir>` checks, lowers, and monomorphizes the program, emits one
LLVM IR module, and compiles it with the runtime using the system `clang` (overridable with
`COOPER_CC`). The runtime is always compiled with `-O2`, as a distributed runtime would be; the
program, and the C sources of a project, are optimized with `--release`. The IR, runtime source,
and executable are written to a `build/` directory beside the file or in the project. `cooper run`
builds and runs, exiting with the program's status.

The runtime owns the process entry point: its C `main` calls `cooper_main`, which the backend
exports as a wrapper around the program's `main` (returning `i32`, or unit for status 0).
Structs are named LLVM struct types laid out in declaration order, and tuples are literal
struct types; both are first-class values. Locals live in stack slots, except a local that
escape analysis moves to the heap, where it is allocated when it is bound; the collector
reclaims the heap ([Garbage Collector](./garbage-collector.md)). Inert nil costs no
branch: an access through a pointer that is null is redirected to a zero-filled buffer for
loads and to a discard buffer for stores.

A function value is a `{ code, env }` pointer pair, and a call through one passes `env` as a
hidden first argument. A function used as a value gets a private thunk with that convention
and a null `env`; a bound method's `env` is its receiver pointer, or a heap copy of a value
receiver taken when it is bound. Calling a function value that was never assigned is a
runtime error. A closure's `code` is the lifted function itself, defined `private`, and its
`env` an array of pointers to the captured variables' storage, which the lifted function
uses as those variables' places. Captured locals are heap-allocated like address-taken
ones, and every binding is allocated where it executes, so a closure created in a loop
pass captures that pass's variables. A range loop drives a hidden counter and binds its
variable afresh on each pass.

A string is a `{ data, length }` pair of immutable bytes, and an array a `{ data, length,
capacity }` triple whose copies share elements. Concatenation, string equality, and array
growth are runtime functions; growth doubles the length (at least 4). Storage with spare
capacity ends in an ownership word, the address after the last element appended, so a push
writes into spare capacity only from the copy whose length ends there.

The rest of the standard library is Cooper source embedded in the compiler (`std/`, listed in
`stdlib.rs`). `with_source_modules` adds the ones a project's `use` declarations reach, and
those they reach in turn, as ordinary modules before checking, so they are checked, lowered, and
reported on like user code, and the others cost nothing. Monomorphization starts from `main`
and the module initializers rather than from every non-generic function, so a function nothing
reaches is not compiled. A built-in type's home modules (`std.strings` for `string`, `std.arrays`
for `T[]`, `std.runes` for `rune`, `std.math` for the numeric types; one each, by `home`) are always added, and every other module follows them in the
dependency order; a home follows the homes listed before it in `HOMES`. The checked conversions
of `std.math`, one method per pair of types, are generated source (`math_conversions`). Its methods are keyed under
a synthetic identity for the type, merged into every other module's method table, and called
like a struct's methods. A linked binary library with generated interface files is meant to
replace building std from source.

`std.io`, `std.fmt`, and the home modules are such source modules; `std.io` calls the C library's
`write` (after `fflush(NULL)`, so output C code buffered stays in order). Only `std.ffi` is
compiler-provided: `stdlib.rs` supplies its interface (`copyBytes`, and the `CString` struct) to
the module graph, lowering turns its calls into the `CopyBytes` intrinsic, and the runtime
implements it. `std.math` is source with compiler-provided functions added
(`stdlib::provide`): the `FLOAT_FUNCTIONS`, each generic with a `Float` requirement, lower to
the `FloatMath` intrinsic, which calls LLVM's intrinsic where it has one and otherwise the C
library's function (`sin`, or `sinf` for `f32`); programs link with `-lm`. A call to `print` or `println` with a template lowers the template to its text
and calls the function; `format` is the text itself.
The conversions `CString(s)` and `string(c)` lower to the intrinsics `ToCString` and
`FromCString`; a callee of struct type can only be a type name, which is how `CString(s)`
is recognized however the type is spelled. Used as a value, such a function lowers to a lifted function that calls the
intrinsic, like a function literal capturing nothing.

`string(x)` lowers to a conversion, and so does each hole of an interpolated string, which
the lexer scans whole (holes may hold strings and braces), the parser parses hole by hole
with spans inside the literal, and lowering joins with its text by concatenation. A call to
`fmt.format`, `io.print`, or `io.println` with a literal template fills the template's
positional holes `{}` with its further arguments: the checker matches their number, and
lowering binds the holes' and arguments' values in order before joining. A hole with a
format spec lowers to `Intrinsic::Format(spec)`, which `format.rs` expands into the radix,
fixed-precision, and padding intrinsics around the value's formatting. After monomorphization, `format.rs` expands every
conversion to `string` of a value other than a number or `bool` (which the backend formats
through the runtime): a `string` is itself, a `CString` is copied, and anything else calls a
generated formatter, one IR function per type (`Callable::Formatter`), built from field
access, `match`, and loops, which appends the value's text to the runtime's formatting
buffer and calls the formatters of the types inside it; the formatting then takes the
buffer's text as a string. For a type that can hold a pointer, the formatter runs twice: a
first pass, whose text is discarded, finds the pointer targets reached more than once, and
the second labels them (`#1=…`, then `#1`). The runtime also does the bookkeeping: which
targets each pass has expanded, how deep, and their labels.

A runtime error (integer overflow, division by zero, an index out of bounds) calls the
runtime's `cooper_panic`, which
prints `panic: <error> at <file>:<line>:<column>` to standard error and exits with status 101.

Function symbols are mangled from the declaration's identity and type arguments in a
length-prefixed scheme (see `cooper-llvm/src/mangle.rs`), so instances and same-named
functions from different modules never collide.

An `extern func` resolves to `Callable::Extern`, whose symbol is the bare C name. Lowering
collects the program's externs into `Program::externs`, once per symbol, and a call to one
stays a direct call; used as a value, it lowers to a lifted wrapper like a standard library
function. The backend (`ffi.rs`) declares each with the C ABI's extension attributes (`signext`,
`zeroext`) on small integers and `bool`, and passes a one-member struct of an integer,
`bool`, or pointer as that member. Any other struct crosses through a generated C wrapper
taking the struct arguments and result by pointer, so the C compiler implements the
target's rules for structs by value; `emit` returns the wrappers' C source beside the IR,
and the CLI compiles it (`build/cooper_shims.c`) with the program, the runtime, and the C
sources and libraries of the manifest's `[c]` table. Constructs the backend does not handle yet
are reported, never miscompiled.

Golden programs in `cooper-cli/tests/programs/` are built and run by `cargo test`, each
checked against the exit status declared on its first line (`# exit: N`) and any text its
`# stderr:` lines require.

## AST, not CST

The parser builds an AST. Every node keeps its full source span, and declarations, members,
variants, parameters, and field accesses also keep the span of their name. The lexer drops
comments except the block directly above a token, which it records by the token's offset; the
parser keeps those that sit above a declaration, member, or variant (`ParsedFile::docs`, and
`CheckedFile::docs`). A formatter would also need the other comments, and would re-lex a span to
recover them.

**Tooling.** `analyze_lenient` runs the pipeline for a tool: a file that fails to parse still
contributes the declarations the parser recovered, and the checked files of every module that
resolved are returned whatever the diagnostics. `index::Index` answers from the checker's tables
what a name at a position refers to (functions, methods, `extern`s, module-level variables), where
it is declared, its type, and its documentation. Local variables, parameters, fields, and names in
type annotations are not indexed yet, and type parameters have no name spans.

[`analyze`]: ../crates/cooper-frontend/src/lib.rs
[`analyze_project`]: ../crates/cooper-frontend/src/lib.rs
[`logos`]: https://crates.io/crates/logos
[`Span`]: ../crates/cooper-frontend/src/diag.rs
