//! The Cooper LLVM backend.
//!
//! [`emit`] turns a monomorphized [`Program`] into one textual LLVM IR module; the
//! driver compiles that with the system `clang`, linking in the C runtime
//! [`RUNTIME_C`]. Every function instance becomes an LLVM function named by its
//! mangled symbol, and the program's `main` is exported to the runtime as
//! `cooper_main`, returning the process exit status.
//!
//! Runtime errors — integer overflow, division by zero — stop the program through the
//! runtime's `cooper_panic`, with a message naming the source location. Code generation
//! covers a growing subset of the IR; anything outside it is reported as
//! [`CodegenError::Unsupported`] rather than miscompiled.

mod ffi;
mod function;
mod gc;
mod layout;
mod mangle;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::{self, Write};

use cooper_frontend::diag::{line_col, Span};
use cooper_frontend::resolve::Callable;
use cooper_frontend::types::{Type, TypeDefs};
use cooper_frontend::Project;
use cooper_ir::Program;

/// The C runtime every program links against: the process entry point and the
/// operations the IR's intrinsics lower to.
pub const RUNTIME_C: &str = include_str!("../runtime/cooper_rt.c");

/// The runtime's other C sources and its headers, by file name, which the driver writes beside
/// the program and compiles with it: the heap allocator and collector (`gc.c`), the scheduler (`sched.c`), the shared declarations,
/// and the header for a project's own C sources (`cooper_ffi.h`).
pub const RUNTIME_FILES: [(&str, &str); 4] = [
    ("cooper.h", include_str!("../runtime/cooper.h")),
    ("cooper_ffi.h", include_str!("../runtime/cooper_ffi.h")),
    ("cooper_gc.c", include_str!("../runtime/gc.c")),
    ("cooper_sched.c", include_str!("../runtime/sched.c")),
];

/// The module and name of the function a program starts in.
const ENTRY_MODULE: &str = "main";
const ENTRY_NAME: &str = "main";

/// Why a program could not be compiled to LLVM IR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodegenError {
    /// The program has no `main` function in its `main` module.
    NoEntry,
    /// `main` takes parameters, or returns something other than `i32` or unit.
    BadEntry { file: String, span: Span },
    /// A construct code generation does not handle yet.
    Unsupported { what: String, file: String, span: Span },
}

impl CodegenError {
    /// The source file and span the error refers to, if any.
    pub fn location(&self) -> Option<(&str, Span)> {
        match self {
            CodegenError::NoEntry => None,
            CodegenError::BadEntry { file, span } | CodegenError::Unsupported { file, span, .. } => {
                Some((file, *span))
            }
        }
    }
}

impl fmt::Display for CodegenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodegenError::NoEntry => write!(f, "the program has no `main` function in module `main`"),
            CodegenError::BadEntry { .. } => {
                write!(f, "`main` must take no parameters and return `i32` or nothing")
            }
            CodegenError::Unsupported { what, .. } => {
                write!(f, "code generation does not support {what} yet")
            }
        }
    }
}

impl std::error::Error for CodegenError {}

/// A compiled program: its LLVM IR module, and the C source of the wrappers its calls
/// to C functions that pass structs by value go through (empty when there are none),
/// which the driver compiles with it.
pub struct Emitted {
    pub ir: String,
    pub c_shims: String,
}

/// How a program is compiled, beyond what its source says.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Dereferencing nil stops the program with a panic, instead of being inert (a load
    /// yields the zero value and a store is discarded).
    pub nil_panic: bool,
}

/// Emit `program` as a textual LLVM IR module for the target `triple`. `project`
/// supplies the source text that runtime error messages locate their cause in.
pub fn emit(program: &Program, triple: &str, project: &Project, options: Options) -> Result<Emitted, CodegenError> {
    let receivers = program
        .functions
        .iter()
        .filter_map(|f| {
            let receiver = f.receiver.as_ref()?;
            Some((mangle::symbol(&f.item, &f.type_args), receiver.ty.clone()))
        })
        .collect();
    let destinations = program
        .functions
        .iter()
        .filter_map(|f| Some((mangle::symbol(&f.item, &f.type_args), f.escapes.destination.as_ref()?.ty.clone())))
        .collect();
    let local_results = program
        .functions
        .iter()
        .filter(|f| f.escapes.local_results)
        .map(|f| mangle::symbol(&f.item, &f.type_args))
        .collect();
    let mut module = Module {
        project,
        nil_panic: options.nil_panic,
        variadics: program.externs.iter().filter(|e| e.variadic).map(|e| (e.name.clone(), e.params.len())).collect(),
        defs: &program.defs,
        receivers,
        destinations,
        local_results,
        declarations: BTreeSet::new(),
        definitions: Vec::new(),
        constants: HashMap::new(),
        types: BTreeMap::new(),
        thunks: BTreeMap::new(),
        descriptors: BTreeMap::new(),
        c_types: Vec::new(),
        shims: String::new(),
        nil_size: 0,
        c_callbacks: false,
    };
    for declared in &program.externs {
        module.declare_extern(declared).map_err(|what| CodegenError::Unsupported {
            what,
            file: String::new(),
            span: Span::new(0, 0),
        })?;
    }
    let mut variables = String::new();
    // The collector's roots: each module-level variable that can hold a pointer, with its type.
    let mut roots = Vec::new();
    for global in &program.globals {
        let unsupported = |what| CodegenError::Unsupported {
            what,
            file: String::new(),
            span: Span::new(0, 0),
        };
        // A unit-typed variable has no storage.
        if let Some(llvm) = module.llvm_type(&global.ty).map_err(unsupported)? {
            let symbol = mangle::global_symbol(&global.module, &global.name);
            variables.push_str(&format!("@{symbol} = internal global {llvm} zeroinitializer\n"));
            if let Some(desc) = module.type_descriptor(&global.ty) {
                roots.push(format!("{{ ptr, ptr }} {{ ptr @{symbol}, ptr {desc} }}"));
            }
        }
    }
    variables.push_str(&format!(
        "@cooper_root_count = constant i64 {}\n@cooper_roots = constant [{} x {{ ptr, ptr }}] {}\n",
        roots.len(),
        roots.len(),
        if roots.is_empty() { "zeroinitializer".to_string() } else { format!("[{}]", roots.join(", ")) }
    ));
    let mut functions = String::new();
    for function in &program.functions {
        functions.push('\n');
        functions.push_str(&function::emit(&mut module, function)?);
    }
    let mut out = format!("target triple = \"{triple}\"\n");
    if !module.types.is_empty() {
        out.push('\n');
        module.types.values().for_each(|t| {
            out.push_str(t);
            out.push('\n');
        });
    }
    if !module.descriptors.is_empty() {
        out.push('\n');
        module.descriptors.values().for_each(|d| out.push_str(d));
    }
    if module.nil_size > 0 {
        // Loads through nil read the zero buffer; stores through nil land in the sink,
        // which nothing reads. See `function::Place`.
        let size = module.nil_size;
        out.push_str(&format!(
            "\n@cooper.zero = private constant [{size} x i8] zeroinitializer, align 16\n\
             @cooper.sink = private global [{size} x i8] zeroinitializer, align 16\n"
        ));
    }
    if !variables.is_empty() {
        out.push('\n');
        out.push_str(&variables);
    }
    if !module.definitions.is_empty() {
        out.push('\n');
        module.definitions.iter().for_each(|s| out.push_str(s));
    }
    if !module.declarations.is_empty() {
        out.push('\n');
        module.declarations.iter().for_each(|d| {
            out.push_str(d);
            out.push('\n');
        });
    }
    // A frame larger than the guard page below a thread's stack must not step over it: probe it a page at a time.
    out.push_str("\nattributes #0 = { \"probe-stack\"=\"inline-asm\" }\n");
    out.push_str(&functions);
    module.thunks.values().for_each(|t| {
        out.push('\n');
        out.push_str(t);
    });
    out.push('\n');
    out.push_str(&entry(program, module.c_callbacks)?);
    let c_shims = module.c_source();
    Ok(Emitted { ir: out, c_shims })
}

/// Module-wide emission state shared by every function: external declarations and
/// string constants, each emitted once at the top of the module.
struct Module<'p> {
    project: &'p Project,
    /// Whether dereferencing nil panics (see [`Options::nil_panic`]).
    nil_panic: bool,
    /// The variadic C functions, by name, with the number of arguments they declare.
    variadics: HashMap<String, usize>,
    defs: &'p TypeDefs,
    /// Each method instance's symbol to its receiver's type, so a call site can pass
    /// the receiver by value or by address as the method expects.
    receivers: HashMap<String, Type>,
    /// Each function instance's symbol to the type of the destination it takes, if it takes one (see
    /// `cooper_ir::Destination`).
    destinations: HashMap<String, Type>,
    /// The function instances (by symbol) that take `%local` (see `cooper_ir::Escapes::local_results`).
    local_results: HashSet<String>,
    declarations: BTreeSet<String>,
    /// The definitions of the constants, in the order `constant` made them.
    definitions: Vec<String>,
    /// The constants' names, by definition.
    constants: HashMap<String, String>,
    /// Named struct type definitions, by name.
    types: BTreeMap<String, String>,
    /// Adapters giving functions and bound methods the function-value calling
    /// convention (a hidden environment argument first), by name.
    thunks: BTreeMap<String, String>,
    /// The garbage collector's type descriptors, by name (see `gc`).
    descriptors: BTreeMap<String, String>,
    /// The C definitions of the struct types C wrappers pass by value, in an order where
    /// each follows the types it contains, by mangled type name.
    c_types: Vec<(String, String)>,
    /// The C wrappers of extern functions that pass a struct by value (see `ffi`).
    shims: String,
    /// The size of the zero buffer and sink that loads and stores through nil use: the
    /// largest type accessed through a pointer.
    nil_size: usize,
    /// Whether the program passes a Cooper function to C as a callback.
    c_callbacks: bool,
}

impl Module<'_> {
    /// Declare an external function (an LLVM intrinsic or a runtime function).
    fn declare(&mut self, declaration: &str) {
        self.declarations.insert(declaration.to_string());
    }

    /// The hidden arguments of a call to `symbol` that leaves the allocation of its result to it, which
    /// puts it on the heap: a null destination and a zero `%local`, if it takes them.
    fn heap_results(&self, symbol: &str) -> Vec<String> {
        let destination = self.destinations.get(symbol).map(|_| "ptr null".to_string());
        let local = self.local_results.contains(symbol).then(|| "i32 0".to_string());
        destination.into_iter().chain(local).collect()
    }

    /// A private constant of LLVM type `ty` with the initializer `value`, returning its name.
    /// Equal constants share one definition.
    fn constant(&mut self, ty: &str, value: &str) -> String {
        let definition = format!("private unnamed_addr constant {ty} {value}\n");
        if let Some(name) = self.constants.get(&definition) {
            return name.clone();
        }
        let name = format!("@.const.{}", self.constants.len());
        self.definitions.push(format!("{name} = {definition}"));
        self.constants.insert(definition, name.clone());
        name
    }

    /// A private, NUL-terminated string constant holding `text`, returning its name.
    fn string(&mut self, text: &str) -> String {
        let mut bytes = String::new();
        for &b in text.as_bytes() {
            if b.is_ascii_graphic() && b != b'"' && b != b'\\' || b == b' ' {
                bytes.push(b as char);
            } else {
                write!(bytes, "\\{b:02X}").expect("writing to a String cannot fail");
            }
        }
        self.constant(&format!("[{} x i8]", text.len() + 1), &format!("c\"{bytes}\\00\""))
    }

    /// `file:line:column` for a span in one of the project's files.
    fn locate(&self, file: &str, span: Span) -> String {
        let source = self
            .project
            .modules
            .iter()
            .flat_map(|m| &m.files)
            .find(|f| f.name == file)
            .map_or("", |f| f.source.as_str());
        let (line, column) = line_col(source, span.start);
        format!("{file}:{line}:{column}")
    }
}

/// The `cooper_main` export the runtime calls: the module initializers (variables, then
/// `init`), then the program's `main`, with a unit result turned into exit status 0, then the
/// module `deinit`s, once the runtime has checked that no other thread still runs. A program
/// passing callbacks to C tells the runtime first, since C may call them from a thread of its
/// own.
fn entry(program: &Program, c_callbacks: bool) -> Result<String, CodegenError> {
    let calls = |items: &[Callable]| -> String {
        items.iter().map(|item| format!("  call void @{}()\n", mangle::symbol(item, &[]))).collect()
    };
    let mut initializations = String::new();
    if c_callbacks {
        initializations.push_str("  call void @cooper_expect_callbacks()\n");
    }
    initializations.push_str(&calls(&program.initializers));
    let mut declarations = String::new();
    let mut finalizations = calls(&program.finalizers);
    if !finalizations.is_empty() {
        declarations.push_str("declare void @cooper_before_deinit()\n\n");
        finalizations.insert_str(0, "  call void @cooper_before_deinit()\n");
    }
    let tests = &program.tests;
    if !tests.is_empty() {
        // A test program runs the one test the runtime's `COOPER_TEST` selects.
        let labels: String = (0..tests.len()).map(|i| format!(" i32 {i}, label %test{i}")).collect();
        let mut body = format!(
            "{initializations}  %which = call i32 @cooper_test_index()\n  switch i32 %which, label %none [{labels} ]\n"
        );
        for (index, test) in tests.iter().enumerate() {
            body.push_str(&format!(
                "test{index}:\n  call void @{}()\n{finalizations}  ret i32 0\n",
                mangle::symbol(test, &[])
            ));
        }
        body.push_str("none:\n  ret i32 2\n");
        return Ok(format!("{declarations}declare i32 @cooper_test_index()\n\ndefine i32 @cooper_main() {{\n{body}}}\n"));
    }
    let main = program
        .functions
        .iter()
        .find(|f| {
            matches!(&f.item, Callable::Func { module, name }
                if module == ENTRY_MODULE && name == ENTRY_NAME)
        })
        .ok_or(CodegenError::NoEntry)?;
    let symbol = mangle::symbol(&main.item, &main.type_args);
    let call = match &main.return_type {
        _ if !main.params.is_empty() || main.receiver.is_some() => None,
        Type::Primitive(name) if name == "i32" => Some(format!(
            "  %status = call i32 @{symbol}()\n{finalizations}  ret i32 %status\n"
        )),
        Type::Unit => Some(format!("  call void @{symbol}()\n{finalizations}  ret i32 0\n")),
        _ => None,
    };
    let body = call.ok_or_else(|| CodegenError::BadEntry {
        file: main.file.clone(),
        span: main.span,
    })?;
    let body = format!("{initializations}{body}");
    Ok(format!("{declarations}define i32 @cooper_main() {{\n{body}}}\n"))
}
