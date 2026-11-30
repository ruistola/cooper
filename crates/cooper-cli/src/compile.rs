//! Building native executables: checking, lowering, code generation, and the C
//! toolchain.
//!
//! A program is checked by the frontend, lowered and monomorphized into the IR,
//! emitted as one textual LLVM IR module, and compiled together with the C runtime by
//! the system `clang` (or the compiler named by `COOPER_CC`). Every intermediate file
//! is kept in the build directory, so the emitted IR can be read when debugging.

use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use cooper_frontend::diag::Span;
use cooper_frontend::{Diagnostic, Project, ProjectKind};
use cooper_ir::ProgramError;
use cooper_llvm::CodegenError;

use crate::Native;

/// The environment variable naming the C compiler, overriding `clang`.
const CC_VAR: &str = "COOPER_CC";
const DEFAULT_CC: &str = "clang";
const RUNTIME_FILE: &str = "cooper_rt.c";
const SHIMS_FILE: &str = "cooper_shims.c";

/// How a program is built, beyond what its source says.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Dereferencing nil stops the program with a panic, instead of being inert (a load
    /// yields the zero value and a store is discarded).
    pub nil_panic: bool,
    /// Optimize the program and the C sources it links (`-O2`). The runtime is optimized either way, as a
    /// distributed one would be.
    pub release: bool,
}

/// Why a program could not be built.
#[derive(Debug)]
pub enum BuildError {
    /// The program has errors, reported as diagnostics against its sources.
    Diagnostics(Vec<Diagnostic>),
    /// The project is a library, which has no entry point to build an executable from.
    Library,
    Lower(ProgramError),
    Codegen(CodegenError),
    /// The C toolchain could not be run, or rejected the generated code.
    Toolchain(String),
    Io { path: PathBuf, source: std::io::Error },
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::Diagnostics(diags) => write!(f, "{} error(s) reported", diags.len()),
            BuildError::Library => write!(f, "a library has no `main` to build an executable from"),
            BuildError::Lower(error) => write!(f, "{error}"),
            BuildError::Codegen(error) => write!(f, "{error}"),
            BuildError::Toolchain(message) => write!(f, "{message}"),
            BuildError::Io { path, source } => write!(f, "cannot write {}: {source}", path.display()),
        }
    }
}

impl BuildError {
    /// The source file and span the error refers to, if it is a located error other
    /// than diagnostics (which carry their own).
    pub fn location(&self) -> Option<(&str, Span)> {
        match self {
            BuildError::Lower(error) => Some(error.location()),
            BuildError::Codegen(error) => error.location(),
            _ => None,
        }
    }
}

impl std::error::Error for BuildError {}

/// Build `project` into an executable in `build_dir`, returning the executable's path.
/// The emitted IR (`<name>.ll`) and the runtime source are left beside it. The program
/// is linked with the C code `native` names.
pub fn build(project: &Project, native: &Native, build_dir: &Path, options: Options) -> Result<PathBuf, BuildError> {
    if project.manifest.kind == ProjectKind::Library {
        return Err(BuildError::Library);
    }
    // The standard library modules the program uses compile with it.
    let project = &cooper_frontend::stdlib::with_source_modules(project);
    let checked = cooper_frontend::check_project(project).map_err(BuildError::Diagnostics)?;
    let program = lower(&checked, &cooper_ir::Entry::Main, project)?;
    link(project, &program, native, build_dir, options, &project.manifest.name)
}

/// Check `project` as building it would, short of generating code: the frontend's checks, and
/// when its files use `#local` or `#noalloc`, those directives, of the program `main` starts
/// and of the test program.
pub fn check(project: &Project) -> Result<(), BuildError> {
    let project = &cooper_frontend::stdlib::with_source_modules(project);
    let checked = cooper_frontend::check_project(project).map_err(BuildError::Diagnostics)?;
    if checked.files.iter().all(|f| f.contracts.local.is_empty() && f.contracts.noalloc.is_empty()) {
        return Ok(());
    }
    if project.manifest.kind != ProjectKind::Library {
        lower(&checked, &cooper_ir::Entry::Main, project)?;
    }
    let tests = discover_tests(&checked)?;
    if !tests.is_empty() {
        lower(&checked, &cooper_ir::Entry::Tests(tests), project)?;
    }
    Ok(())
}

/// Lower `checked`, built from `project`, starting at `entry`, rejecting a program that breaks
/// a `#local` or `#noalloc` directive.
fn lower(
    checked: &cooper_frontend::CheckedProject,
    entry: &cooper_ir::Entry,
    project: &Project,
) -> Result<cooper_ir::Program, BuildError> {
    let program = cooper_ir::lower_program_for(checked, entry).map_err(BuildError::Lower)?;
    let broken = cooper_ir::contracts(&program, checked, project);
    if broken.is_empty() { Ok(program) } else { Err(BuildError::Diagnostics(broken)) }
}

/// The heap allocation sites of the program `project` builds, in its own files (not the
/// standard library's); see `cooper_ir::allocations`.
pub fn allocations(project: &Project) -> Result<Vec<cooper_ir::Allocation>, BuildError> {
    if project.manifest.kind == ProjectKind::Library {
        return Err(BuildError::Library);
    }
    let full = cooper_frontend::stdlib::with_source_modules(project);
    let checked = cooper_frontend::check_project(&full).map_err(BuildError::Diagnostics)?;
    let program = cooper_ir::lower_program(&checked).map_err(BuildError::Lower)?;
    let own: HashSet<&str> = project.modules.iter().flat_map(|m| &m.files).map(|f| f.name.as_str()).collect();
    let mut allocations = cooper_ir::allocations(&program, &full);
    allocations.retain(|a| own.contains(a.file.as_str()));
    Ok(allocations)
}

/// A built test program: the executable, and the name of each test, in the order the
/// executable numbers them (`COOPER_TEST=n` runs the `n`th).
pub struct TestBuild {
    pub executable: PathBuf,
    pub tests: Vec<String>,
}

/// Build the test program of `project`, which holds its `*_test.coop` sources: every function
/// `testName()` of those files is a test. The executable runs one test, chosen by the
/// `COOPER_TEST` environment variable, and exits with status 0 if it returns.
pub fn build_tests(project: &Project, native: &Native, build_dir: &Path, options: Options) -> Result<TestBuild, BuildError> {
    let project = &cooper_frontend::stdlib::with_source_modules(project);
    let checked = cooper_frontend::check_project(project).map_err(BuildError::Diagnostics)?;
    let tests = discover_tests(&checked)?;
    let names = tests.iter().map(|t| match t {
        cooper_frontend::resolve::Callable::Func { module, name } => format!("{module}.{name}"),
        _ => unreachable!("a test is a function"),
    });
    let names: Vec<String> = names.collect();
    if tests.is_empty() {
        return Ok(TestBuild { executable: PathBuf::new(), tests: names });
    }
    let program = lower(&checked, &cooper_ir::Entry::Tests(tests), project)?;
    let name = format!("{}-test", project.manifest.name);
    let executable = link(project, &program, native, build_dir, options, &name)?;
    Ok(TestBuild { executable, tests: names })
}

/// The tests of a checked project: the functions named `test` and a capital letter or digit
/// (`testParse`) in its `*_test.coop` files, which take nothing and return nothing.
fn discover_tests(checked: &cooper_frontend::CheckedProject) -> Result<Vec<cooper_frontend::resolve::Callable>, BuildError> {
    use cooper_frontend::ast::StmtKind;
    let mut tests = Vec::new();
    let mut errors = Vec::new();
    for file in checked.files.iter().filter(|f| f.name.ends_with(crate::loader::TEST_SUFFIX)) {
        for decl in &file.decls {
            let StmtKind::FuncDecl(func) = &decl.kind else { continue };
            let named = func.name.strip_prefix("test").and_then(|rest| rest.chars().next());
            if func.receiver.is_some() || !named.is_some_and(|c| c.is_uppercase() || c.is_ascii_digit()) {
                continue;
            }
            if !func.params.is_empty() || func.return_type.is_some() || !func.type_params.is_empty() {
                errors.push(
                    Diagnostic::error(func.name_span, "a test function takes no parameters, has no type parameters, and returns nothing")
                        .in_file(&file.name),
                );
                continue;
            }
            tests.push(cooper_frontend::resolve::Callable::Func { module: file.module.to_string(), name: func.name.clone() });
        }
    }
    if errors.is_empty() { Ok(tests) } else { Err(BuildError::Diagnostics(errors)) }
}

/// Compile and link `program` into the executable `name` in `build_dir`.
fn link(
    project: &Project,
    program: &cooper_ir::Program,
    native: &Native,
    build_dir: &Path,
    options: Options,
    name: &str,
) -> Result<PathBuf, BuildError> {
    let cc = std::env::var(CC_VAR).unwrap_or_else(|_| DEFAULT_CC.to_string());
    let triple = target_triple(&cc)?;
    let codegen = cooper_llvm::Options { nil_panic: options.nil_panic };
    let emitted = cooper_llvm::emit(program, &triple, project, codegen).map_err(BuildError::Codegen)?;

    let ir_path = build_dir.join(format!("{name}.ll"));
    let runtime_path = build_dir.join(RUNTIME_FILE);
    let executable = build_dir.join(name);
    create_dir(build_dir)?;
    write(&ir_path, &emitted.ir)?;
    write(&runtime_path, cooper_llvm::RUNTIME_C)?;
    let mut runtime_sources = vec![RUNTIME_FILE];
    for (file, text) in cooper_llvm::RUNTIME_FILES {
        write(&build_dir.join(file), text)?;
        if file.ends_with(".c") {
            runtime_sources.push(file);
        }
    }
    let runtime_objects = compile_runtime(&cc, build_dir, &runtime_sources)?;
    // Wrappers for C functions that pass structs by value, compiled with the program.
    let shims_path = build_dir.join(SHIMS_FILE);
    let shims = (!emitted.c_shims.is_empty()).then_some(&shims_path);
    if shims.is_some() {
        write(&shims_path, &emitted.c_shims)?;
    }

    // A project's C sources include the runtime's `cooper_ffi.h` from the build directory.
    let output = Command::new(&cc)
        .args(options.release.then_some("-O2"))
        .arg("-I")
        .arg(build_dir)
        .arg("-o")
        .arg(&executable)
        .arg(&ir_path)
        .args(&runtime_objects)
        .args(shims)
        .args(&native.sources)
        // The C math library, for `std.math`.
        .arg("-lm")
        .args(native.libraries.iter().map(|library| format!("-l{library}")))
        .output()
        .map_err(|e| BuildError::Toolchain(format!("cannot run `{cc}`: {e}")))?;
    if !output.status.success() {
        // Generated code the toolchain rejects is a compiler bug, unless it is the
        // program's own C code or libraries that fail.
        return Err(BuildError::Toolchain(format!(
            "`{cc}` failed to compile or link the program ({}):\n{}",
            ir_path.display(),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(executable)
}

/// Compile the runtime's C `sources` in `build_dir` with optimization, giving their object files.
fn compile_runtime(cc: &str, build_dir: &Path, sources: &[&str]) -> Result<Vec<PathBuf>, BuildError> {
    let output = Command::new(cc)
        .current_dir(build_dir)
        .args(["-O2", "-c"])
        .args(sources)
        .output()
        .map_err(|e| BuildError::Toolchain(format!("cannot run `{cc}`: {e}")))?;
    if !output.status.success() {
        return Err(BuildError::Toolchain(format!(
            "`{cc}` failed to compile the runtime:\n{}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(sources.iter().map(|source| build_dir.join(Path::new(source).with_extension("o"))).collect())
}

/// The target triple `cc` compiles for by default: the host.
fn target_triple(cc: &str) -> Result<String, BuildError> {
    let output = Command::new(cc)
        .arg("-print-target-triple")
        .output()
        .map_err(|e| {
            BuildError::Toolchain(format!(
                "cannot run `{cc}` (set {CC_VAR} to a clang-compatible compiler): {e}"
            ))
        })?;
    if !output.status.success() {
        return Err(BuildError::Toolchain(format!("`{cc} -print-target-triple` failed")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn create_dir(path: &Path) -> Result<(), BuildError> {
    std::fs::create_dir_all(path).map_err(|source| BuildError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn write(path: &Path, contents: &str) -> Result<(), BuildError> {
    std::fs::write(path, contents).map_err(|source| BuildError::Io {
        path: path.to_path_buf(),
        source,
    })
}
