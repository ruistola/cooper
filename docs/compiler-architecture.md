# Compiler Architecture

A Cargo workspace of four crates. The pipeline:

1. **Load** (`cooper-cli`): read the project from disk into an in-memory `Project`.
2. **Frontend** (`cooper-frontend`), per module in dependency order: lex, parse, resolve declarations, type-check
   bodies, check control flow.
3. **IR** (`cooper-ir`): lower to a typed IR, monomorphize, specialize calls on known function values, run escape
   analysis, expand formatting.
4. **Backend** (`cooper-llvm`): emit textual LLVM IR; `clang` compiles it with the C runtime.

Most files start with a `//!` comment explaining their design. This document is a map, not a description.

## Design principles

* **The frontend is pure.** It touches neither the filesystem nor the host, so it runs anywhere (WebAssembly
  included), and tests drive it from in-memory sources. All filesystem, process, and `toml` use is in `cooper-cli`.
* **Modules are checked against interfaces.** A module sees only the exported signatures of its dependencies, never
  their bodies, to keep separate compilation possible.
* **Types are nominal references.** A struct or enum `Type` is its identity (`TypeId`: module and name) plus type
  arguments; members live once in `TypeDefs`.
* **Nothing is inferred twice.** Lowering reads the checker's `span → Type` and `span → ItemRef` tables, and never
  sees an unresolved type.
* **The runtime stays behind the IR.** Allocation, array growth, and copies are abstract typed intrinsics, so memory
  and concurrency choices need no IR change.
* **The standard library is Cooper source** embedded in the compiler and compiled with the programs that use it.
  Only `std.ffi` and some of `std.math` are provided by the compiler.
* **Unsupported constructs are reported, never miscompiled.**
* **AST, not CST.** Nodes keep spans; the lexer keeps only doc comments, so a formatter would need to re-lex.

## Source map

### `cooper-frontend/src`

| File | Responsibility |
|---|---|
| `lib.rs` | entry points: `analyze_project`, `check_project`, `analyze`, `analyze_lenient` (for tools) |
| `project.rs` | the input model: manifest, modules, source files |
| `modules.rs` | module graph, `use` resolution, interfaces, `#private`, the production and test views |
| `lexer.rs` | tokens (`logos`) |
| `parser.rs`, `parser/` | recursive descent with Pratt expressions, error recovery, semicolon inference, directive placement |
| `ast.rs` | `{ kind, span }` nodes with closed `*Kind` enums |
| `types.rs` | `Type`, identities, substitution, `TypeDefs` |
| `resolve.rs` | pass 1: symbol table and declaration signatures, in phases so declaration order never matters |
| `consts.rs` | `const` evaluation, before types are resolved (constants may size static arrays) |
| `typecheck.rs`, `typecheck/` | pass 2: HM(X) inference per body ([Types](./types.md#inference)); `solve.rs` obligations and predicates, `requirements.rs` generic requirements, `patterns.rs` exhaustiveness, `calls.rs`, `access.rs`, `literals.rs` |
| `infer.rs` | union-find type variables and unification |
| `semantic.rs` | pass 3: every path returns, no unreachable code |
| `builtins.rs` | methods the compiler implements on built-in types |
| `stdlib.rs` | the standard library modules, home modules of built-in types, compiler-provided functions |
| `deprecated.rs` | warnings at uses of `#deprecated` declarations of other modules |
| `index.rs` | position index for tools: references, declarations, documentation |
| `diag.rs` | spans and diagnostics |

The standard library's source is `cooper-frontend/std/<module>/`.

### `cooper-ir/src`

| File | Responsibility |
|---|---|
| `ir.rs` | the IR types |
| `lib.rs` | lowering: desugaring, closures lifted with their captures, `defer` expanded at exits, variant-method dispatch |
| `decision.rs` | patterns to decision trees |
| `init.rs` | module initialization order (variables, then `init`) and finalization order (`deinit`) |
| `mono.rs` | monomorphization, from `main` and the initializers and finalizers |
| `specialize.rs` | direct calls and function copies for known function values |
| `rename.rs` | unique local names, for escape analysis |
| `captures.rs` | captured variables nothing writes, which closures hold copies of |
| `escape.rs` | escape analysis: frame, local stack, caller's storage, or heap |
| `allocations.rs` | the allocation report and the `#local`/`#noalloc` checks |
| `format.rs` | `string(x)` for every type, as generated formatter functions; interpolated strings |

### `cooper-llvm`

| File | Responsibility |
|---|---|
| `src/lib.rs` | `emit`: a monomorphized program to one LLVM IR module |
| `src/function.rs`, `src/function/` | one function body; `control.rs`, `operators.rs`, `calls.rs`, `arrays.rs` |
| `src/layout.rs` | LLVM types of Cooper types |
| `src/mangle.rs` | symbol names from identity and type arguments |
| `src/gc.rs` | type descriptors for the collector |
| `src/ffi.rs` | C ABI for `extern` calls, with generated C wrappers for structs by value |
| `runtime/` | the C runtime ([Runtime](./runtime.md)) |

### `cooper-cli/src`

| File | Responsibility |
|---|---|
| `main.rs` | the `cooper` command: `check`, `build`, `run`, `test` |
| `loader.rs` | filesystem to `Project` |
| `compile.rs` | build: frontend, IR, backend, then `clang`; the test program |

## Build

`cooper build` writes the LLVM IR, runtime source, and executable to a `build/` directory beside the file or in the
project. The runtime is always compiled with `-O2`; `--release` also optimizes the program and the project's C
sources. `COOPER_CC` overrides `clang`. A runtime error prints `panic: <error> at <file>:<line>:<column>` and exits
with status 101.

## Tests

* Unit tests sit beside the code; `cooper-frontend/tests/` and `cooper-ir/tests/` test through the public API.
* Golden programs: `cooper-cli/tests/programs/*.coop`, built and run by `cargo test` and checked against their
  `# exit: N` header and other headers (`tests/programs.rs`).
* Runtime tests: `cooper-llvm/tests/` ([Runtime](./runtime.md#testing)).
