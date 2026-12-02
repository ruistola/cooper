//! Code generation for one function body.
//!
//! Every local — parameters included — lives in an `alloca` in the entry block, which
//! an optimizing build promotes to registers, unless its address is taken: such a
//! local may outlive its frame (per the escape analysis in `cooper-ir`), so it is allocated on
//! the heap where it is bound, or on the thread's local stack when the analysis places it there.
//!
//! The local stack (the runtime's `sched.c`) is bump-allocated through its header, which a function
//! finds from its frame address. A function with a region takes a mark (the header's `top`) on entry
//! and stores it back before it returns, unless its caller passed a nonzero `%local`, asking for what
//! the function returns to be left there; a loop that frees its passes' storage does the same around
//! each pass.
//!
//! Structs and tuples are first-class aggregate values; a *place* (a variable, a field
//! of a place, or a dereference) is addressed by pointer, so fields can be assigned
//! and addressed. Control flow becomes explicit basic blocks. Integer arithmetic is
//! checked: overflow and division by zero branch to the runtime's `cooper_panic`.
//!
//! Nil is inert. A place reached through a pointer is *nullable*: field offsets keep a
//! null base null, and only the final access substitutes a target — a load reads the
//! all-zero `@cooper.zero`, so it yields the zero value, and a store writes the
//! never-read `@cooper.sink`, so it is discarded.
//!
//! With nil panics enabled (`Options::nil_panic`), every dereference of a pointer checks
//! for nil first and stops the program, so no place is nullable.
//!
//! This module holds the emitter's state, values and places, and the expression
//! dispatcher. Its submodules extend `Emitter` by responsibility: `control` (statements,
//! loops, `match`), `operators` (unary, binary, equality, conversions), `calls` (function
//! values and methods), and `arrays` (strings, arrays, intrinsics).

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use cooper_frontend::ast::{AssignOp, BinaryOp, UnaryOp};
use cooper_frontend::diag::Span;
use cooper_frontend::types::Type;
use cooper_ir::{
    Access, Binder, Decision, Function, Intrinsic, IrExpr, IrExprKind, IrStmt, IrStmtKind,
    MatchBinding, Placement, Site, Storage, Test,
};

use crate::layout::{Scalar, ARRAY, FUNC_VALUE, STRING};
use crate::{mangle, CodegenError, Module};

mod arrays;
mod calls;
mod control;
mod operators;

const PANIC_DECL: &str = "declare void @cooper_panic(ptr) noreturn";
const ALLOC_DECL: &str = "declare ptr @cooper_alloc(i64, ptr)";
const CONCAT_DECL: &str = "declare void @cooper_string_concat(ptr, i64, ptr, i64, ptr, i32)";
const STRING_EQ_DECL: &str = "declare i32 @cooper_string_eq(ptr, i64, ptr, i64)";
const GROW_DECL: &str = "declare ptr @cooper_array_grow(ptr, i64, i64, i64, ptr, i32)";
const FORMAT_INT_DECL: &str = "declare void @cooper_format_int(i64, i32, ptr, i32)";
const TO_CSTRING_DECL: &str = "declare ptr @cooper_to_cstring(ptr, i64)";
const FROM_CSTRING_DECL: &str = "declare void @cooper_from_cstring(ptr, ptr)";
const COPY_BYTES_DECL: &str = "declare ptr @cooper_copy_bytes(ptr, i64, i32)";
const FORMAT_FLOAT_DECL: &str = "declare void @cooper_format_float(double, i32, ptr, i32)";

/// Emit `function` as an LLVM function definition.
pub(crate) fn emit(module: &mut Module, function: &Function) -> Result<String, CodegenError> {
    let mut emitter = Emitter {
        module,
        file: function.file.clone(),
        allocas: String::new(),
        body: String::new(),
        next: 0,
        terminated: false,
        current: "entry".to_string(),
        scopes: vec![HashMap::new()],
        loops: Vec::new(),
        heap: HashSet::new(),
        stack_envs: HashSet::new(),
        stack_arrays: HashSet::new(),
        stack_results: function.escapes.stack_results.clone(),
        by_value: function.escapes.by_value.clone(),
        destination: function.escapes.destination.as_ref().map(|d| d.site.clone()),
        placements: function.escapes.placements.clone(),
        resets: function.escapes.resets.clone(),
        local_results: function.escapes.local_results,
        local_header: None,
        region: None,
    };
    emitter.heap = function.escapes.heap_locals.clone();
    emitter.stack_envs = function.escapes.stack_envs.clone();
    emitter.stack_arrays = function.escapes.stack_arrays.clone();
    let ret = emitter.signature_type(&function.return_type, function.span)?;
    let mut params = Vec::new();
    if emitter.destination.is_some() {
        params.push("ptr %dest".to_string());
    }
    if emitter.local_results {
        params.push("i32 %local".to_string());
    }
    if function.escapes.region {
        let header = emitter.local_header();
        writeln!(emitter.allocas, "  %local.mark = load ptr, ptr {header}").expect("writing to a String cannot fail");
        emitter.region = Some("%local.mark".to_string());
    }
    if let Some(env) = &function.env {
        // A lifted literal takes the function-value environment: the body uses a copy it
        // holds, or the storage a pointer it holds points to, as a captured variable's place.
        params.push("ptr %env".to_string());
        let by_value: Vec<bool> = env.iter().map(|captured| emitter.by_value.contains(&captured.name)).collect();
        let layout = calls::environment(env.iter().zip(&by_value).map(|(captured, by_value)| (&captured.ty, *by_value)));
        let shape = emitter.value_type(&layout, function.span)?.expect("an environment has fields");
        for (index, captured) in env.iter().enumerate() {
            let llvm = emitter.value_type(&captured.ty, captured.span)?;
            let ptr = match llvm {
                Some(_) => {
                    let slot = emitter.assign(&format!("getelementptr {shape}, ptr %env, i32 0, i32 {index}"));
                    if by_value[index] { slot } else { emitter.assign(&format!("load ptr, ptr {slot}")) }
                }
                None => String::new(),
            };
            let place = Place {
                ptr,
                ty: captured.ty.clone(),
                llvm,
                nullable: false,
                local: false,
            };
            emitter.scopes[0].insert(captured.name.clone(), place);
        }
        emitter.scopes.push(HashMap::new());
    }
    for (index, param) in function.receiver.iter().chain(&function.params).enumerate() {
        let value = emitter.value_type(&param.ty, param.span)?.map(|ty| {
            let operand = format!("%arg{index}");
            params.push(format!("{ty} {operand}"));
            Value { ty, operand }
        });
        emitter.bind(&param.name, &param.ty, value.as_ref(), param.span)?;
    }
    emitter.safe_point();
    for stmt in &function.body {
        emitter.stmt(stmt)?;
    }
    if !emitter.terminated {
        // A unit function may fall off its end; a valued one cannot, as the checker
        // requires a return on every path.
        if ret == "void" {
            emitter.leave_region();
            emitter.terminate("ret void");
        } else {
            emitter.terminate("unreachable");
        }
    }
    let linkage = if function.env.is_some() { "private " } else { "" };
    Ok(format!(
        "define {linkage}{ret} @{}({}) #0 {{\nentry:\n{}{}}}\n",
        mangle::symbol(&function.item, &function.type_args),
        params.join(", "),
        emitter.allocas,
        emitter.body
    ))
}

/// An SSA value: its LLVM type and operand spelling. Unit-typed expressions have none.
#[derive(Debug, Clone)]
struct Value {
    ty: String,
    operand: String,
}

/// A storage location: a pointer to a value of type `ty` (whose LLVM type is `llvm`,
/// `None` for unit, which has no storage). A local's place is never null; a place
/// reached through a pointer is `nullable`, and accessing it when null is inert. A `local`
/// place is in the frame's own storage, which a store needs no write barrier for.
#[derive(Debug, Clone)]
struct Place {
    ptr: String,
    ty: Type,
    llvm: Option<String>,
    nullable: bool,
    local: bool,
}

/// The targets of `continue` and `break` in an enclosing loop.
struct Loop {
    continue_to: String,
    break_to: String,
}

/// The two kinds of `match` action: statements run for effect, or expressions whose
/// value is the match's.
#[derive(Clone, Copy)]
enum Actions<'a> {
    Stmts(&'a [IrStmt]),
    Exprs(&'a [IrExpr]),
}

struct Emitter<'m, 'p> {
    module: &'m mut Module<'p>,
    file: String,
    /// Entry-block `alloca`s, emitted ahead of the body.
    allocas: String,
    body: String,
    /// The counter that keeps temporaries and labels unique.
    next: usize,
    /// Whether the current block has ended in a terminator.
    terminated: bool,
    /// The label of the block being emitted, for `phi` predecessors.
    current: String,
    scopes: Vec<HashMap<String, Place>>,
    loops: Vec<Loop>,
    /// Names of locals whose address is taken, allocated on the heap.
    heap: HashSet<String>,
    /// The closure environments and array literals (by span) kept in the frame.
    stack_envs: HashSet<Span>,
    stack_arrays: HashSet<Span>,
    /// The calls (by span) whose callee's destination is a slot in this frame.
    stack_results: HashSet<Span>,
    /// The captured variables, its own or its environment's, that closures hold copies of.
    by_value: HashSet<String>,
    /// What this function builds in the destination its caller passes as `%dest`, if it takes one.
    destination: Option<Site>,
    /// The storage on the local stack, or on it when the caller passes `%local`.
    placements: HashMap<Storage, Placement>,
    /// The loops (by span) that free what each pass put on the local stack.
    resets: HashSet<Span>,
    /// Whether the function takes `%local`.
    local_results: bool,
    /// The local stack's header, once computed in the entry block.
    local_header: Option<String>,
    /// The mark taken on entry, if the function frees what it put on the local stack when it returns.
    region: Option<String>,
}

impl Emitter<'_, '_> {
    // --- emission primitives ---

    fn fresh(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}{}", self.next)
    }

    /// Emit an instruction, opening a fresh (unreachable) block first if the current
    /// one has already terminated, so code after `return` or `break` stays valid.
    fn inst(&mut self, instruction: &str) {
        if self.terminated {
            let label = self.fresh("dead");
            writeln!(self.body, "{label}:").expect("writing to a String cannot fail");
            self.current = label;
            self.terminated = false;
        }
        writeln!(self.body, "  {instruction}").expect("writing to a String cannot fail");
    }

    /// Emit an instruction yielding a value, returning the temporary holding it.
    fn assign(&mut self, rhs: &str) -> String {
        let temp = self.fresh("%t");
        self.inst(&format!("{temp} = {rhs}"));
        temp
    }

    fn terminate(&mut self, instruction: &str) {
        self.inst(instruction);
        self.terminated = true;
    }

    /// Begin the block `label`, falling through into it from an open current block.
    fn start_block(&mut self, label: &str) {
        if !self.terminated {
            writeln!(self.body, "  br label %{label}").expect("writing to a String cannot fail");
        }
        writeln!(self.body, "{label}:").expect("writing to a String cannot fail");
        self.current = label.to_string();
        self.terminated = false;
    }

    fn unsupported<T>(&self, what: &str, span: Span) -> Result<T, CodegenError> {
        Err(CodegenError::Unsupported {
            what: what.to_string(),
            file: self.file.clone(),
            span,
        })
    }

    /// Branch to a runtime panic reporting `what` at `span` when `condition` holds,
    /// continuing in a fresh block otherwise.
    fn panic_if(&mut self, condition: &str, what: &str, span: Span) {
        let message = format!("{what} at {}", self.module.locate(&self.file, span));
        let text = self.module.string(&message);
        self.module.declare(PANIC_DECL);
        let fail = self.fresh("panic");
        let ok = self.fresh("ok");
        self.terminate(&format!("br i1 {condition}, label %{fail}, label %{ok}"));
        self.start_block(&fail);
        self.inst(&format!("call void @cooper_panic(ptr {text})"));
        self.terminate("unreachable");
        self.start_block(&ok);
    }

    /// A safe point, at function entry and on loop back-edges: while the runtime stops the world for the
    /// collector (`cooper_poll_word` is set), the thread stops here.
    fn safe_point(&mut self) {
        self.module.declare("@cooper_poll_word = external global i64");
        self.module.declare("declare void @cooper_poll_slow()");
        let word = self.assign("load atomic i64, ptr @cooper_poll_word monotonic, align 8");
        let stop = self.assign(&format!("icmp ne i64 {word}, 0"));
        let poll = self.fresh("poll");
        let go = self.fresh("go");
        self.terminate(&format!("br i1 {stop}, label %{poll}, label %{go}"));
        self.start_block(&poll);
        self.inst("call void @cooper_poll_slow()");
        self.start_block(&go);
    }

    // --- types and variables ---

    /// The LLVM type of a value of type `ty`, or `None` for unit.
    fn value_type(&mut self, ty: &Type, span: Span) -> Result<Option<String>, CodegenError> {
        self.module
            .llvm_type(ty)
            .or_else(|what| self.unsupported(&what, span))
    }

    /// The LLVM type of `ty` as a function's return type, where unit is `void`.
    fn signature_type(&mut self, ty: &Type, span: Span) -> Result<String, CodegenError> {
        Ok(self.value_type(ty, span)?.unwrap_or_else(|| "void".to_string()))
    }

    /// Fresh storage for a value of type `ty`, for the local `name` if it has one: on
    /// the heap when that local's address is taken, on the local stack when placed there,
    /// in the frame otherwise.
    fn slot(&mut self, name: Option<&str>, ty: &Type, span: Span) -> Result<Place, CodegenError> {
        let llvm = self.value_type(ty, span)?;
        let storage = name.map(|n| Storage::Local(n.to_string()));
        let local = !name.is_some_and(|n| self.heap.contains(n))
            && !storage.as_ref().is_some_and(|s| self.placements.contains_key(s));
        let ptr = match &llvm {
            None => String::new(),
            Some(llvm) if !local => {
                let desc = self.module.type_descriptor(ty);
                self.allocate(storage, llvm, desc.as_deref())
            }
            Some(llvm) => {
                let ptr = self.fresh("%v");
                writeln!(self.allocas, "  {ptr} = alloca {llvm}")
                    .expect("writing to a String cannot fail");
                ptr
            }
        };
        Ok(Place {
            ptr,
            ty: ty.clone(),
            llvm,
            nullable: false,
            local,
        })
    }

    /// Declare a new local named `name` in the innermost scope, shadowing any outer one, holding `value`.
    fn bind(&mut self, name: &str, ty: &Type, value: Option<&Value>, span: Span) -> Result<(), CodegenError> {
        if self.destination.as_ref().is_some_and(|site| matches!(site, Site::Local(local) if local == name)) {
            return self.bind_destination(name, ty, value, span);
        }
        let slot = self.slot(Some(name), ty, span)?;
        // A heap local's storage was just allocated, with no safe point since, so the store that initializes it
        // needs no write barrier: it overwrites nothing, and an object allocated during marking is marked.
        self.store(&Place { local: true, ..slot.clone() }, value);
        self.scopes.last_mut().expect("a function body has a scope").insert(name.to_string(), slot);
        Ok(())
    }

    /// Bind the local this function builds its result in: in `%dest`, a slot in a caller's frame, or on the heap
    /// when the caller passed null. Either way the initializing store needs no write barrier, as for [`bind`].
    fn bind_destination(&mut self, name: &str, ty: &Type, value: Option<&Value>, span: Span) -> Result<(), CodegenError> {
        let llvm = self.value_type(ty, span)?.expect("a destination has storage");
        let passed = self.assign("icmp ne ptr %dest, null");
        let [frame, heap, join] = ["given", "alloc", "bound"].map(|label| self.fresh(label));
        self.terminate(&format!("br i1 {passed}, label %{frame}, label %{heap}"));
        self.start_block(&frame);
        let mut place = Place { ptr: "%dest".to_string(), ty: ty.clone(), llvm: Some(llvm.clone()), nullable: false, local: true };
        self.store(&place, value);
        let given = self.current.clone();
        self.terminate(&format!("br label %{join}"));
        self.start_block(&heap);
        let desc = self.module.type_descriptor(ty);
        let fresh = self.heap_alloc(&llvm, desc.as_deref());
        self.store(&Place { ptr: fresh.clone(), ..place.clone() }, value);
        let allocated = self.current.clone();
        self.start_block(&join);
        place.ptr = self.assign(&format!("phi ptr [ %dest, %{given} ], [ {fresh}, %{allocated} ]"));
        place.local = false;
        self.scopes.last_mut().expect("a function body has a scope").insert(name.to_string(), place);
        Ok(())
    }

    fn lookup(&self, name: &str) -> Place {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))
            .cloned()
            .unwrap_or_else(|| unreachable!("a checked program binds `{name}` before use"))
    }

    /// The pointer an access to `place` uses: its own, or `nil_target` when a nullable
    /// place is null. Records the size the nil buffers must cover.
    fn access_ptr(&mut self, place: &Place, nil_target: &str) -> String {
        if !place.nullable {
            return place.ptr.clone();
        }
        let size = self.module.size_bound(&place.ty);
        self.module.nil_size = self.module.nil_size.max(size);
        let is_nil = self.assign(&format!("icmp eq ptr {}, null", place.ptr));
        self.assign(&format!("select i1 {is_nil}, ptr {nil_target}, ptr {}", place.ptr))
    }

    fn load(&mut self, place: &Place) -> Option<Value> {
        let ty = place.llvm.clone()?;
        let ptr = self.access_ptr(place, "@cooper.zero");
        let operand = self.assign(&format!("load {ty}, ptr {ptr}"));
        Some(Value { ty, operand })
    }

    fn store(&mut self, place: &Place, value: Option<&Value>) {
        let Some(value) = value else { return };
        let ptr = self.access_ptr(place, "@cooper.sink");
        if !place.local {
            self.write_barrier(&ptr, &place.ty, value);
        }
        if value.operand == "zeroinitializer" {
            self.store_zero(&value.ty, &ptr);
        } else {
            self.inst(&format!("store {} {}, ptr {ptr}", value.ty, value.operand));
        }
    }

    /// Zero the value of LLVM type `llvm` at `ptr`. A memset, because LLVM's optimizer splits a store of
    /// `zeroinitializer` into a store per element, which takes minutes for a large array.
    fn store_zero(&mut self, llvm: &str, ptr: &str) {
        self.module.declare("declare void @llvm.memset.p0.i64(ptr, i8, i64, i1)");
        let size = self.size_of(llvm);
        self.inst(&format!("call void @llvm.memset.p0.i64(ptr {ptr}, i8 0, i64 {size}, i1 false)"));
    }

    /// Go's hybrid write barrier, ahead of a store of `value` to `ptr`, which holds a value of type `ty` outside
    /// this frame: while the collector marks (`cooper_barrier_on` is set), it shades the pointers of the value
    /// `ptr` holds and those of `value`. A type that holds no pointers needs none. The runtime gets the values,
    /// not `ptr`, so that the place's address does not escape: inlined into a caller whose local it is, the
    /// place can still live in registers.
    fn write_barrier(&mut self, ptr: &str, ty: &Type, value: &Value) {
        let desc = match self.module.type_descriptor(ty) {
            Some(desc) => desc,
            None => return,
        };
        self.module.declare("@cooper_barrier_on = external global i32");
        let on = self.assign("load atomic i32, ptr @cooper_barrier_on monotonic, align 4");
        let marking = self.assign(&format!("icmp ne i32 {on}, 0"));
        let shade = self.fresh("shade");
        let shaded = self.fresh("shaded");
        self.terminate(&format!("br i1 {marking}, label %{shade}, label %{shaded}"));
        self.start_block(&shade);
        let old = self.assign(&format!("load {}, ptr {ptr}", value.ty));
        // A pointer, or a literal struct of pointers and integers (a string, an array, a closure), is shaded word by
        // word; anything else by its descriptor, from copies in memory, which also gives a sum type's tag.
        let fields: Vec<&str> = match value.ty.strip_prefix("{ ").and_then(|t| t.strip_suffix(" }")) {
            Some(fields) => fields.split(", ").collect(),
            None => vec![value.ty.as_str()],
        };
        if fields.iter().all(|field| *field == "ptr" || field.starts_with('i')) {
            self.module.declare("declare void @cooper_barrier_pointer(ptr, ptr)");
            for (i, _) in fields.iter().enumerate().filter(|(_, field)| **field == "ptr") {
                let [old_word, new_word] = [&old, &value.operand].map(|operand| match value.ty.as_str() {
                    "ptr" => operand.clone(),
                    ty => self.assign(&format!("extractvalue {ty} {operand}, {i}")),
                });
                self.inst(&format!("call void @cooper_barrier_pointer(ptr {old_word}, ptr {new_word})"));
            }
        } else {
            let [old_copy, new_copy] = [&old, &value.operand].map(|operand| {
                let copy = self.stack_alloc(&value.ty);
                self.inst(&format!("store {} {operand}, ptr {copy}", value.ty));
                copy
            });
            self.module.declare("declare void @cooper_barrier_typed(ptr, ptr, ptr)");
            self.inst(&format!("call void @cooper_barrier_typed(ptr {old_copy}, ptr {new_copy}, ptr {desc})"));
        }
        self.start_block(&shaded);
    }

    /// The place `expr` denotes, if it is one: a variable, a field of a place, an array
    /// element, or a dereference. `None` for any other expression, which is then left unevaluated.
    fn place(&mut self, expr: &IrExpr) -> Result<Option<Place>, CodegenError> {
        match &expr.kind {
            IrExprKind::Var(name) => Ok(Some(self.lookup(name))),
            IrExprKind::Global { module, name } => {
                let ty = expr.ty.clone();
                let llvm = self.value_type(&ty, expr.span)?;
                let ptr = format!("@{}", mangle::global_symbol(module, name));
                Ok(Some(Place { ptr, ty, llvm, nullable: false, local: false }))
            }
            IrExprKind::Deref(pointer) => self.pointee(pointer).map(Some),
            IrExprKind::Intrinsic {
                op: Intrinsic::ArrayGet,
                args,
            } => {
                let array = self.array_view(&args[0], true)?;
                let index = self.expr(&args[1])?.expect("an index has a value");
                let ptr = self.element(&array, &index, &args[1].ty, &expr.ty, expr.span)?;
                Ok(Some(Place {
                    ptr,
                    llvm: self.value_type(&expr.ty, expr.span)?,
                    ty: expr.ty.clone(),
                    nullable: false,
                    local: false,
                }))
            }
            IrExprKind::Field { target, name } => {
                let base = match &target.ty {
                    Type::Pointer(_) => self.pointee(target)?,
                    _ => match self.place(target)? {
                        Some(base) => base,
                        None => return Ok(None),
                    },
                };
                self.field_place(&base, name, expr.span).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// The nullable place `pointer` (an expression of pointer type) points to.
    fn pointee(&mut self, pointer: &IrExpr) -> Result<Place, CodegenError> {
        let Type::Pointer(target) = &pointer.ty else {
            unreachable!("a dereference is of a pointer");
        };
        let ptr = self.expr(pointer)?.expect("a pointer has a value").operand;
        let llvm = self.value_type(target, pointer.span)?;
        if self.module.nil_panic {
            let is_nil = self.assign(&format!("icmp eq ptr {ptr}, null"));
            self.panic_if(&is_nil, "nil dereference", pointer.span);
        }
        Ok(Place {
            ptr,
            ty: (**target).clone(),
            llvm,
            nullable: !self.module.nil_panic,
            local: false,
        })
    }

    /// The place of field `name` within the struct at `base`, or of a member of the
    /// `extern union` there, which is the union's own storage. A null base yields a
    /// null field place.
    fn field_place(&mut self, base: &Place, name: &str, span: Span) -> Result<Place, CodegenError> {
        let (index, ty) = self.module.field(&base.ty, name);
        let llvm = self.value_type(&ty, span)?;
        if self.module.defs.is_extern_union(&base.ty) {
            return Ok(Place { ptr: base.ptr.clone(), ty, llvm, nullable: base.nullable, local: base.local });
        }
        let aggregate = base.llvm.clone().expect("a struct has an LLVM type");
        let mut ptr = self.assign(&format!(
            "getelementptr {aggregate}, ptr {}, i32 0, i32 {index}",
            base.ptr
        ));
        if base.nullable {
            let is_nil = self.assign(&format!("icmp eq ptr {}, null", base.ptr));
            ptr = self.assign(&format!("select i1 {is_nil}, ptr null, ptr {ptr}"));
        }
        Ok(Place {
            ptr,
            ty,
            llvm,
            nullable: base.nullable,
            local: base.local,
        })
    }

    /// Component `index` (of type `ty`) of the aggregate `value`.
    fn extract(&mut self, value: &Value, index: usize, ty: &Type, span: Span) -> Result<Option<Value>, CodegenError> {
        let Some(llvm) = self.value_type(ty, span)? else {
            return Ok(None);
        };
        let operand = self.assign(&format!("extractvalue {} {}, {index}", value.ty, value.operand));
        Ok(Some(Value { ty: llvm, operand }))
    }

    /// Member `name` of `value`, a struct or `extern union` of type `ty`. A union's
    /// member is read through memory, which reinterprets the union's bytes.
    fn member(&mut self, value: &Value, ty: &Type, name: &str, span: Span) -> Result<Option<Value>, CodegenError> {
        if !self.module.defs.is_extern_union(ty) {
            let (index, member_ty) = self.module.field(ty, name);
            return self.extract(value, index, &member_ty, span);
        }
        let temp = self.slot(None, ty, span)?;
        self.store(&temp, Some(value));
        let member = self.field_place(&temp, name, span)?;
        Ok(self.load(&member))
    }

    /// An aggregate of LLVM type `ty` holding `fields` at their positions; a missing
    /// (unit) field keeps the zero-initialized empty struct.
    fn aggregate(&mut self, ty: &str, fields: Vec<Option<Value>>) -> Value {
        let mut operand = "zeroinitializer".to_string();
        for (index, field) in fields.into_iter().enumerate() {
            if let Some(field) = field {
                operand = self.assign(&format!(
                    "insertvalue {ty} {operand}, {} {}, {index}",
                    field.ty, field.operand
                ));
            }
        }
        Value {
            ty: ty.to_string(),
            operand,
        }
    }

    /// Run `body` in a nested variable scope.
    fn scoped<T>(&mut self, body: impl FnOnce(&mut Self) -> T) -> T {
        self.scopes.push(HashMap::new());
        let result = body(self);
        self.scopes.pop();
        result
    }

    // --- statements ---

    /// The zero value of `ty`, which an uninitialized `let` takes: all bits zero.
    fn zero(&mut self, ty: &Type, span: Span) -> Result<Option<Value>, CodegenError> {
        let Some(llvm) = self.value_type(ty, span)? else {
            return Ok(None);
        };
        let operand = match Scalar::of(ty) {
            Some(Scalar::Bool) => "false",
            Some(Scalar::Int { .. }) => "0",
            Some(Scalar::Float { .. }) => "0.0",
            None if llvm == "ptr" => "null",
            None => "zeroinitializer",
        };
        Ok(Some(Value {
            ty: llvm,
            operand: operand.to_string(),
        }))
    }

    // --- match ---

    // --- expressions ---

    /// Emit `expr`, returning its value, or `None` for a unit-typed expression.
    fn expr(&mut self, expr: &IrExpr) -> Result<Option<Value>, CodegenError> {
        let span = expr.span;
        match &expr.kind {
            IrExprKind::Int(magnitude) => self.literal(&expr.ty, *magnitude as f64, *magnitude as i128, span),
            IrExprKind::Float(value) => self.literal(&expr.ty, *value, 0, span),
            IrExprKind::Bool(b) => Ok(Some(Value {
                ty: "i1".to_string(),
                operand: b.to_string(),
            })),
            IrExprKind::Unit => Ok(None),
            IrExprKind::Unreachable => Ok(self.value_type(&expr.ty, span)?.map(|ty| Value {
                ty,
                operand: "undef".to_string(),
            })),
            IrExprKind::Var(_) | IrExprKind::Global { .. } | IrExprKind::Deref(_) => {
                let place = self.place(expr)?.expect("a variable or dereference is a place");
                Ok(self.load(&place))
            }
            IrExprKind::Field { target, name } => match self.place(expr)? {
                Some(place) => Ok(self.load(&place)),
                None => {
                    let aggregate = self.expr(target)?.expect("a struct has a value");
                    self.member(&aggregate, &target.ty, name, span)
                }
            },
            IrExprKind::AddressOf(operand) => match self.place(operand)? {
                Some(place) if place.llvm.is_some() => Ok(Some(Value {
                    ty: "ptr".to_string(),
                    operand: place.ptr,
                })),
                _ => self.unsupported("taking this address", span),
            },
            IrExprKind::Nil => Ok(Some(Value {
                ty: "ptr".to_string(),
                operand: "null".to_string(),
            })),
            IrExprKind::StructLiteral { members, .. } => {
                let llvm = self.value_type(&expr.ty, span)?.expect("a struct has an LLVM type");
                if self.module.defs.is_extern_union(&expr.ty) {
                    // The one member set is written over zeroed storage.
                    let temp = self.slot(None, &expr.ty, span)?;
                    self.store_zero(&llvm, &temp.ptr);
                    for (name, value) in members {
                        let value = self.expr(value)?;
                        let member = self.field_place(&temp, name, span)?;
                        self.store(&member, value.as_ref());
                    }
                    return Ok(self.load(&temp));
                }
                // Members are evaluated in source order, then placed in layout order.
                let mut values = HashMap::new();
                for (name, value) in members {
                    values.insert(name.as_str(), self.expr(value)?);
                }
                let order = self.module.defs.struct_members(&expr.ty).expect("a defined struct");
                let fields = order
                    .iter()
                    .map(|(name, _)| values.remove(name.as_str()).flatten())
                    .collect();
                Ok(Some(self.aggregate(&llvm, fields)))
            }
            IrExprKind::Tuple(elems) => {
                let llvm = self.value_type(&expr.ty, span)?.expect("a tuple has an LLVM type");
                let fields = elems.iter().map(|e| self.expr(e)).collect::<Result<_, _>>()?;
                Ok(Some(self.aggregate(&llvm, fields)))
            }
            IrExprKind::LetTuple { bindings, value } => {
                let tuple = self.expr(value)?.expect("a tuple has a value");
                for (index, binder) in bindings.iter().enumerate() {
                    let component = self.extract(&tuple, index, &binder.ty, span)?;
                    self.bind(&binder.name, &binder.ty, component.as_ref(), span)?;
                }
                Ok(Some(tuple))
            }
            IrExprKind::Unary { op, operand } => self.unary(*op, operand, &expr.ty, span),
            IrExprKind::Binary { op, lhs, rhs } => self.binary(*op, lhs, rhs, span),
            IrExprKind::Call { callee, args } => self.call(callee, args, &expr.ty, span),
            IrExprKind::Convert(operand) => self.convert(operand, &expr.ty, span),
            IrExprKind::Assign { op, target, value } => self.assignment(*op, target, value, span),
            IrExprKind::Let { name, value } => {
                let value_ir = value;
                let value = self.expr(value_ir)?;
                self.bind(name, &value_ir.ty, value.as_ref(), span)?;
                Ok(value)
            }
            IrExprKind::Block { stmts, result } => self.scoped(|e| {
                e.stmts(stmts)?;
                e.expr(result)
            }),
            IrExprKind::Match {
                scrutinee,
                actions,
                tree,
            } => self.matching(scrutinee, tree, Actions::Exprs(actions), &expr.ty),
            IrExprKind::Str(text) => {
                let bytes = self.module.string(text);
                Ok(Some(Value {
                    ty: STRING.to_string(),
                    operand: format!("{{ ptr {bytes}, i64 {} }}", text.len()),
                }))
            }
            IrExprKind::FuncRef { item, type_args } => {
                let symbol = mangle::symbol(item, type_args);
                self.function_value(&symbol, &expr.ty, span).map(Some)
            }
            IrExprKind::Closure {
                item,
                type_args,
                captures,
            } => self.closure(Some(&mangle::symbol(item, type_args)), captures, span).map(Some),
            IrExprKind::GenericClosure { captures, .. } => self.closure(None, captures, span).map(Some),
            IrExprKind::Instantiate {
                closure,
                item,
                type_args,
            } => {
                let value = self.expr(closure)?.expect("a function value has a value");
                let env = self.assign(&format!("extractvalue {FUNC_VALUE} {}, 1", value.operand));
                let code = Value {
                    ty: "ptr".to_string(),
                    operand: format!("@{}", mangle::symbol(item, type_args)),
                };
                let env = Value { ty: "ptr".to_string(), operand: env };
                Ok(Some(self.aggregate(FUNC_VALUE, vec![Some(code), Some(env)])))
            }
            IrExprKind::Method {
                receiver,
                item,
                type_args,
            } => {
                let symbol = mangle::symbol(item, type_args);
                self.bound_method(receiver, &symbol, &expr.ty, span).map(Some)
            }
            IrExprKind::Intrinsic { op, args } => self.intrinsic(*op, args, &expr.ty, span),
            IrExprKind::Variant { variant, args } => {
                let values = args.iter().map(|a| self.expr(a)).collect::<Result<Vec<_>, _>>()?;
                self.construct(&expr.ty, variant, values, span).map(Some)
            }
        }
    }

    /// A numeric literal of type `ty`: `int` when it is an integer type, `float` when
    /// it is a float type (an integer literal may take a float type).
    fn literal(&mut self, ty: &Type, float: f64, int: i128, span: Span) -> Result<Option<Value>, CodegenError> {
        let operand = match Scalar::of(ty) {
            Some(Scalar::Int { bits, .. }) => int_constant(int, bits),
            Some(Scalar::Float { bits }) => float_constant(float, bits),
            _ => return self.unsupported(&format!("literals of type {ty}"), span),
        };
        Ok(Some(Value {
            ty: Scalar::of(ty).expect("checked above").llvm(),
            operand,
        }))
    }

    /// A value of sum type `ty`: variant `variant` carrying `payload`. The tag and
    /// payload are written into a zeroed temporary, which reinterprets the payload area
    /// as the variant's payload struct.
    fn construct(&mut self, ty: &Type, variant: &str, payload: Vec<Option<Value>>, span: Span) -> Result<Value, CodegenError> {
        let temp = self.slot(None, ty, span)?;
        let llvm = temp.llvm.clone().expect("a sum type has an LLVM type");
        let (tag, slots) = self.module.variant(ty, variant);
        self.store_zero(&llvm, &temp.ptr);
        let tag_ptr = self.assign(&format!("getelementptr {llvm}, ptr {}, i32 0, i32 0", temp.ptr));
        self.inst(&format!("store i32 {tag}, ptr {tag_ptr}"));
        if !slots.is_empty() {
            let payload_ty = self.module.payload_type(&slots).or_else(|what| self.unsupported(&what, span))?;
            let fields = self.aggregate(&payload_ty, payload);
            let area = self.assign(&format!("getelementptr {llvm}, ptr {}, i32 0, i32 1", temp.ptr));
            self.inst(&format!("store {payload_ty} {}, ptr {area}", fields.operand));
        }
        Ok(self.load(&temp).expect("a sum type has a value"))
    }

    /// `target = value` or a compound `target op= value`, yielding the stored value.
    /// The value is evaluated before the target's place. A tuple target assigns each
    /// component to its own place.
    fn assignment(
        &mut self,
        op: AssignOp,
        target: &IrExpr,
        value: &IrExpr,
        span: Span,
    ) -> Result<Option<Value>, CodegenError> {
        let value = self.expr(value)?;
        let Some(binary) = op.binary() else {
            self.assign_to(target, value.as_ref(), span)?;
            return Ok(value);
        };
        let place = self.place(target)?.expect("a checked assignment target is a place");
        let current = self.load(&place).expect("a compound target has a value");
        let value = value.expect("a compound operand has a value");
        let stored = if is_string(&target.ty) {
            self.concat(&current, &value, span)?
        } else {
            let Some(scalar) = Scalar::of(&target.ty) else {
                return self.unsupported(&format!("`{}` on {}", op.symbol(), target.ty), span);
            };
            let operand = self.arithmetic(binary, scalar, &current, &value, span);
            Value {
                ty: current.ty,
                operand,
            }
        };
        self.store(&place, Some(&stored));
        Ok(Some(stored))
    }

    /// Store `value` into the place `target` denotes, or component-wise into a tuple of
    /// places.
    fn assign_to(&mut self, target: &IrExpr, value: Option<&Value>, span: Span) -> Result<(), CodegenError> {
        if let IrExprKind::Tuple(targets) = &target.kind {
            let value = value.expect("a tuple has a value");
            for (index, element) in targets.iter().enumerate() {
                let component = self.extract(value, index, &element.ty, span)?;
                self.assign_to(element, component.as_ref(), span)?;
            }
            return Ok(());
        }
        let place = self.place(target)?.expect("a checked assignment target is a place");
        self.store(&place, value);
        Ok(())
    }

}

/// Whether `ty` is the built-in `char`.
fn is_char(ty: &Type) -> bool {
    matches!(ty, Type::Primitive(name) if name == "char")
}

/// Whether `ty` is the built-in `string`.
fn is_string(ty: &Type) -> bool {
    matches!(ty, Type::Primitive(name) if name == "string")
}

/// Each action's bindings, from every leaf of `tree` that reaches it.
fn collect_bindings<'t>(tree: &'t Decision, out: &mut [Vec<&'t MatchBinding>]) {
    match tree {
        Decision::Leaf { bindings, action } => out[*action].extend(bindings),
        Decision::Switch { cases, default, .. } => {
            cases.iter().for_each(|c| collect_bindings(&c.tree, out));
            if let Some(default) = default {
                collect_bindings(default, out);
            }
        }
        Decision::Fail => {}
    }
}

/// An integer constant at a width of `bits`. LLVM reads integer constants as signed, so
/// the value is written as the signed number with the same low `bits` bits: a `u32`
/// `0xFFFF_FFFF` becomes `-1`.
fn int_constant(value: i128, bits: u32) -> String {
    let shift = 128 - bits;
    ((value << shift) >> shift).to_string()
}

/// A float constant, rounded to the precision of `bits` and written as the hex bits of
/// the equivalent `double`, the exact form LLVM requires for any non-decimal value.
fn float_constant(value: f64, bits: u32) -> String {
    let rounded = if bits == 32 { value as f32 as f64 } else { value };
    format!("0x{:016X}", rounded.to_bits())
}
