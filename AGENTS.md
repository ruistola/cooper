# Working title: Cooper

A compiler, written in Rust, for a compiled, statically typed, general purpose programming language. It is a
project for learning language design and compiler implementation, built according to known best practices.

## Documentation

Cooper is not Rust or Go: read the [Language Reference](docs/language-reference.md) before writing Cooper source.
The other documents in `docs/`, read when the task touches their topic:

* [Syntax](docs/syntax.md): lexical rules, strings and formatting, bindings, constants, operators, loops, `defer`
* [Types](docs/types.md): type system, inference, numeric types, generics, equality, formatting
* [Enums and Sum Types](docs/sum-types.md): `enum`, `Maybe`/`Result`, `match`, patterns, `is`
* [Functions](docs/functions.md): functions, closures, methods, polymorphism through function values
* [Values and Memory](docs/memory.md): inline values, arrays, strings, pointers, nil, storage, allocation directives
* [Modules and Projects](docs/modules-and-projects.md): project layout, `use`, visibility, tests
* [Concurrency](docs/concurrency.md): `thread`, `std.sync`, events, thread groups, memory model
* [Input and Output](docs/io.md): `std.io`, standard streams, files, readers, errors
* [C Interop](docs/c-interop.md): `extern func`, `extern union`, linking C
* [Runtime](docs/runtime.md): garbage collector and scheduler design, environment variables, debug modes
* [Compiler Architecture](docs/compiler-architecture.md): pipeline and a map of the source files

Benchmarks and their results are in [`benchmarks/README.md`](benchmarks/README.md).

## Repository map

* `crates/cooper-frontend`: lexer, parser, name resolution, type checking. The standard library's Cooper source is
  in `crates/cooper-frontend/std/<module>/`.
* `crates/cooper-ir`: lowering to a typed IR, monomorphization, escape analysis.
* `crates/cooper-llvm`: LLVM IR emission; the C runtime is in `crates/cooper-llvm/runtime/`.
* `crates/cooper-cli`: the `cooper` binary. Golden programs are `crates/cooper-cli/tests/programs/*.coop`, each
  run by `cargo test` and checked against its `# exit: N` header (`tests/programs.rs` lists the other headers).

Most source files start with a `//!` comment that explains their design; read it before changing the file.
`cargo test` for the workspace takes about 4 minutes.

## Coding guidelines

Agents have **autonomy within reason**. Lean on Rust's type system to make whole categories of error unrepresentable
(exhaustive `match`, `Option`/`Result`, newtypes, non-optional fields) rather than writing tests to police what the
compiler already guarantees. A test earns its place only when it is:

* **documentation** — a runnable example of how a feature is meant to be used; or
* **a requirements specification** — a concrete statement of what the compiler must accept or reject; or
* **an empirical check** — a case where we *believe* the compiler decides one way, but can only be certain by running it.

Do not enumerate technically-plausible permutations that carry little practical value. A handful of representative
cases per feature — the primary happy paths and the diagnostics a user would actually hit — is the target, not
exhaustive coverage of the input space.

Prefer concise code, modifying existing modules by appending them with new functionality when feasible, as long as the
module remains cohesive. Only establish new modules, functions and structures, when it is worth the added complexity
or "glue code" required in order to make new components communicate with the rest of the system.

Only add code comments when it is not obvious **why** something must be done, or must be done in the particular way chosen.

Don't expose module items (`pub`) by default. Only expose the minimum public API. Prefer white-box (same-module) unit
tests for verification of a module's core functionality. Black-box testing across the crate boundary (in `tests/`) should
rely on the public API only. Adding public functions intended for test-only mocking and cleanup is potentially dangerous
and obfuscates the API proper, so only add such extensions when absolutely necessary.

## Documentation guidelines

`docs/` describes what the language and toolchain do and the ideas behind them, not how the code does it: design
detail belongs in the `//!` comment of the file that implements it. Write in the style of the language reference:
a section per topic, short statements, lists and tables where they enumerate, and a few representative examples.
Point to the source for API listings (`std/strings/strings.coop`) instead of copying them. Describe each topic in one
document and link to it from the others. Update the affected document in the same change as the code.
