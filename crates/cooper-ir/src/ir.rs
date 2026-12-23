//! The typed IR: functions, statements, expressions, patterns, and decision trees.

use super::*;

use cooper_frontend::ast::{Align, FormatSpec, Radix};

/// A lowered function or method: the declaration it lowers, its signature, its body
/// as typed statements, and the span it was lowered from. A method carries its
/// receiver as the first bound place. `type_params` lists every binder of the
/// declaration's signature — its own, then those a generic receiver introduces — in
/// the order a reference supplies type arguments. A generic function as lowered is a
/// template whose types name those binders; [`monomorphize`] stamps out instances,
/// each with `type_args` holding one concrete argument per binder (empty for a
/// non-generic function, and for a template).
///
/// A lifted function literal or nested function has an `env`: the captured variables
/// its environment points to or holds copies of, in order. It inherits every binder of the declaration
/// it is lifted from.
#[derive(Debug, Clone)]
pub struct Function {
    pub item: Callable,
    /// The source file the declaration is in, which its spans index into.
    pub file: String,
    pub receiver: Option<Param>,
    pub env: Option<Vec<Param>>,
    pub type_params: Vec<String>,
    pub type_args: Vec<Type>,
    pub params: Vec<Param>,
    pub return_type: Type,
    pub body: Vec<IrStmt>,
    pub span: Span,
    /// What the backend may keep in the frame (see `escape`); empty until analyzed.
    pub escapes: crate::escape::Escapes,
}

/// A module-level variable: its module, name, and type.
#[derive(Debug, Clone)]
pub struct Global {
    pub module: String,
    pub name: String,
    pub ty: Type,
}

/// A C function the program declares `extern`: its symbol and C-compatible signature.
#[derive(Debug, Clone)]
pub struct Extern {
    pub name: String,
    pub params: Vec<Type>,
    /// Whether the function takes further arguments after `params`.
    pub variadic: bool,
    pub return_type: Type,
}

impl Extern {
    /// Whether two declarations give the symbol the same signature.
    pub fn same_signature(&self, other: &Extern) -> bool {
        self.variadic == other.variadic
            && self.return_type.equals(&other.return_type)
            && self.params.len() == other.params.len()
            && self.params.iter().zip(&other.params).all(|(a, b)| a.equals(b))
    }
}

/// A bound place in a signature: a name, its resolved type, and its source span.
#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub ty: Type,
    pub span: Span,
}

/// A typed statement.
#[derive(Debug, Clone)]
pub struct IrStmt {
    pub kind: IrStmtKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum IrStmtKind {
    /// A local binding; `ty` is the resolved type the name takes.
    Var {
        name: String,
        ty: Type,
        init: Option<IrExpr>,
    },
    Expr(IrExpr),
    Return(Option<IrExpr>),
    While {
        cond: IrExpr,
        body: Vec<IrStmt>,
        post_test: bool,
        until: bool,
    },
    /// Iteration over an integer range. `var` takes successive values of type `ty`
    /// from `start` up to `end` (inclusive when `inclusive`).
    ForRange {
        var: String,
        ty: Type,
        start: Box<IrExpr>,
        end: Box<IrExpr>,
        inclusive: bool,
        body: Vec<IrStmt>,
    },
    /// Iteration over the elements of an array. `elem` takes each element in turn;
    /// when `index` is present it takes the element's position. The loop drives from
    /// the array's length (the `ArrayLength` intrinsic) and reads each element
    /// (`ArrayGet`), but carries the array and binders abstractly so the backend
    /// chooses the lowering.
    ForEach {
        array: Box<IrExpr>,
        index: Option<Binder>,
        elem: Binder,
        body: Vec<IrStmt>,
    },
    Block(Vec<IrStmt>),
    Break,
    Continue,
    /// A `match` run for effect. The scrutinee is evaluated once, then `tree` tests
    /// it to select an `action` (a statement body); `actions` is indexed by the
    /// tree's leaves. A plain-boolean `if` desugars into this form. The checker
    /// verified the arms exhaust the scrutinee, so a reached `Decision::Fail` is
    /// impossible.
    Match {
        scrutinee: IrExpr,
        actions: Vec<IrStmt>,
        tree: Decision,
    },
}

/// A lowered decision tree: the nested tests a `match` compiles to, selecting a
/// leaf action. Built by the usefulness/matrix algorithm so each scrutinee position
/// is tested at most once along any path.
#[derive(Debug, Clone)]
pub enum Decision {
    /// Run the action at `action`, having bound each name in `bindings` to the
    /// subvalue its access reaches.
    Leaf {
        bindings: Vec<MatchBinding>,
        action: usize,
    },
    /// Test the subvalue at `access` (of type `ty`) against each case in turn;
    /// `default` is taken when no case matches (absent when the cases are
    /// exhaustive over the type).
    Switch {
        access: Access,
        ty: Type,
        cases: Vec<Case>,
        default: Option<Box<Decision>>,
    },
    /// No arm matched — unreachable after the checker's exhaustiveness check.
    Fail,
}

/// One arm of a [`Decision::Switch`]: the constructor tested and the subtree taken
/// when it matches.
#[derive(Debug, Clone)]
pub struct Case {
    pub test: Test,
    pub tree: Decision,
}

/// A constructor a [`Switch`](Decision::Switch) discriminates on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Test {
    /// A sum-type variant, selected by name.
    Variant(String),
    /// A boolean constant.
    Bool(bool),
    /// An integer constant: its decoded magnitude and whether it is negated.
    Int { value: u128, negative: bool },
}

/// A name bound by a matched pattern: the subvalue it names (via `access`) and that
/// subvalue's resolved type.
#[derive(Debug, Clone)]
pub struct MatchBinding {
    pub name: String,
    pub access: Access,
    pub ty: Type,
}

/// A path from the `match` scrutinee to a subvalue a decision tree tests or binds.
#[derive(Debug, Clone)]
pub enum Access {
    /// The scrutinee itself.
    Root,
    /// A named field of a struct subvalue.
    Field { parent: Box<Access>, name: String },
    /// A positional component of a tuple subvalue.
    Elem { parent: Box<Access>, index: usize },
    /// A positional payload slot of a sum-type variant subvalue.
    Payload {
        parent: Box<Access>,
        variant: String,
        index: usize,
    },
}

/// A lowered pattern: its shape, the type of the value it matches at this position
/// (so bindings and sub-patterns carry a resolved type for the backend), and the
/// span it was lowered from.
#[derive(Debug, Clone)]
pub struct IrPattern {
    pub kind: IrPatternKind,
    pub ty: Type,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum IrPatternKind {
    /// Matches anything, binds nothing.
    Wildcard,
    /// Matches anything and binds the whole value to a name (its type is on the node).
    Binding(String),
    /// A sum-type variant, binding its payload slots positionally. A binder named
    /// `_` discards its slot.
    Variant {
        variant: String,
        binders: Vec<Binder>,
    },
    /// A boolean literal pattern matching one constant of a `bool` scrutinee.
    Bool(bool),
    /// An integer literal pattern: the decoded magnitude and whether it is negated.
    /// The node's type fixes its width and signedness.
    Int {
        value: u128,
        negative: bool,
    },
    /// A tuple pattern, matching a tuple value component-wise.
    Tuple(Vec<IrPattern>),
    /// A struct pattern, matching the listed fields; unlisted fields are wildcards.
    Struct {
        name: String,
        fields: Vec<(String, IrPattern)>,
    },
}

/// A payload slot bound by a variant pattern: the name introduced and the slot's
/// resolved type.
#[derive(Debug, Clone)]
pub struct Binder {
    pub name: String,
    pub ty: Type,
}

/// A typed expression: a shape, the resolved type it evaluates to, and the source
/// span it was lowered from.
#[derive(Debug, Clone)]
pub struct IrExpr {
    pub kind: IrExprKind,
    pub ty: Type,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum IrExprKind {
    /// An integer literal's decoded magnitude; its resolved type (width and
    /// signedness) is on the node, and any sign is a surrounding `Unary` operator.
    Int(u128),
    /// A floating-point literal's decoded value; its width is on the node.
    Float(f64),
    Bool(bool),
    /// A string literal's decoded contents (escapes resolved).
    Str(String),
    Nil,
    Unit,
    /// A reference to a bound variable or parameter.
    Var(String),
    /// The value of an expression that was left before producing one, of the node's
    /// type. Nothing runs after the jump that precedes it.
    Unreachable,
    /// A reference to the module-level variable `name` of `module`: a place with a
    /// fixed address that lives for the whole program.
    Global { module: String, name: String },
    /// A function value for the lifted function literal `item`, instantiated at
    /// `type_args` (the enclosing declaration's binders), whose environment refers to
    /// the variables named by `captures` — the same variables, not copies, except for those
    /// escape analysis finds nothing writes (`Escapes::by_value`).
    Closure {
        item: Callable,
        type_args: Vec<Type>,
        captures: Vec<String>,
    },
    /// The environment of the generic nested function `item`, as a function value without
    /// code: its variable holds this, and each use makes an [`Instantiate`](Self::Instantiate)
    /// from it. `captures` are as for `Closure`.
    GenericClosure { item: Callable, captures: Vec<String> },
    /// The function value of the lifted generic nested function `item` instantiated at
    /// `type_args`, sharing the environment of `closure`, the value of its variable.
    Instantiate {
        closure: Box<IrExpr>,
        item: Callable,
        type_args: Vec<Type>,
    },
    /// A reference to a free function, instantiated at `type_args` (one per binder of
    /// its signature; none when it is not generic).
    FuncRef { item: Callable, type_args: Vec<Type> },
    /// A method bound to its receiver value, instantiated at `type_args`. Calling it
    /// passes `receiver` as the method's receiver.
    Method {
        receiver: Box<IrExpr>,
        item: Callable,
        type_args: Vec<Type>,
    },
    Tuple(Vec<IrExpr>),
    Unary {
        op: UnaryOp,
        operand: Box<IrExpr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<IrExpr>,
        rhs: Box<IrExpr>,
    },
    Call {
        callee: Box<IrExpr>,
        args: Vec<IrExpr>,
    },
    Field {
        target: Box<IrExpr>,
        name: String,
    },
    /// A call to a runtime-touching built-in operation, modelled abstractly rather
    /// than as a concrete runtime call. Arguments are fixed by `op`: the receiver
    /// array first, then an index, then a value (see [`Intrinsic`]).
    Intrinsic {
        op: Intrinsic,
        args: Vec<IrExpr>,
    },
    /// Postfix `^` load through a pointer.
    Deref(Box<IrExpr>),
    /// Prefix `&`, taking the address of an addressable place.
    AddressOf(Box<IrExpr>),
    Assign {
        op: AssignOp,
        target: Box<IrExpr>,
        value: Box<IrExpr>,
    },
    /// Walrus binding `name := value`, evaluating to the bound value.
    Let {
        name: String,
        value: Box<IrExpr>,
    },
    /// A value block: statements run for effect, then a trailing result expression.
    Block {
        stmts: Vec<IrStmt>,
        result: Box<IrExpr>,
    },
    /// Construction of a nominal struct value. The struct's name and type arguments
    /// are on the node's resolved type; members are carried in source order, each a
    /// field name paired with its lowered value.
    StructLiteral {
        name: String,
        members: Vec<(String, IrExpr)>,
    },
    /// A `match` producing a value: the scrutinee is evaluated once, then `tree`
    /// selects one of `actions` (each an expression of the node's resolved type). A
    /// plain-boolean `if` expression desugars into this form.
    Match {
        scrutinee: Box<IrExpr>,
        actions: Vec<IrExpr>,
        tree: Box<Decision>,
    },
    /// Construction of a sum-type value: a variant name and its payload arguments
    /// (empty for a payload-free variant). The owning sum type and its type arguments
    /// are on the node's resolved type.
    Variant {
        variant: String,
        args: Vec<IrExpr>,
    },
    /// A constructor-style conversion `T(x)` to a number or `string`. The source value
    /// is the operand; the destination type is the node's resolved type. After
    /// [`lower_program`], a conversion to `string` is only of a number or `bool`.
    Convert(Box<IrExpr>),
    /// Tuple-destructuring binding `(a, b) := value`: each name is bound to the
    /// matching component of the tuple `value`, and the whole expression evaluates to
    /// that tuple (the node's resolved type).
    LetTuple {
        bindings: Vec<Binder>,
        value: Box<IrExpr>,
    },
}

/// A runtime-touching built-in operation, on a blessed collection or of the standard
/// library, modelled as an abstract typed intrinsic a backend lowers behind the runtime
/// boundary. Each variant fixes its argument order; a receiver array, where there is
/// one, is first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intrinsic {
    /// A fresh array holding the given elements in order (an `[a, b, c]` literal).
    /// Args: the elements; the array type is on the node.
    ArrayLiteral,
    /// `length(): u64` — the element count of an array. Args: `[array]`.
    ArrayLength,
    /// The element at an index (the `a[i]` read). Args: `[array, index]`.
    ArrayGet,
    /// Store an element at an index (the `a[i] = v` write).
    /// Args: `[array, index, value]`.
    ArraySet,
    /// `push(v): T` — append in place, through the array's place, yielding `v`.
    /// Args: `[array, value]`.
    ArrayPush,
    /// Interior pointer to an element (the `&a[i]` address-of). Args: `[array, index]`.
    ArrayElementPtr,
    /// The elements from `start` up to `end` (exclusive, or inclusive when `inclusive`)
    /// as an array sharing them, with capacity equal to its length so that growing it
    /// never writes into the original (`a[lo..hi]`). Args: `[array, start]` to the
    /// array's end, or `[array, start, end]`.
    ArraySlice { inclusive: bool },
    /// `length(): u64` — the size of a string in bytes. Args: `[string]`.
    StringLength,
    /// `data(): u8^` — a pointer to a string's first byte. Args: `[string]`.
    StringData,
    /// The source location (`file:line:column`) of the node it is on, as a string.
    SourceLocation,
    /// Start a thread running a function value taking no arguments, giving its id as an `i64` (a
    /// `thread` expression lowers to a closure over the call's already evaluated parts). Args: `[function]`.
    Spawn,
    /// `byteAt(i): u8` — the byte at an offset of a string. Args: `[string, index]`.
    StringByteAt,
    /// `charAt(i): char` — the char starting at an offset of a string. Args: `[string, index]`.
    StringCharAt,
    /// The bytes of a string from `start` up to `end` (exclusive, or inclusive when
    /// `inclusive`), sharing the original's storage (`s[lo..hi]`). Args: `[string,
    /// start]` to the string's end, or `[string, start, end]`.
    StringSlice { inclusive: bool },
    /// `copy(): T[]` — a fresh array holding a copy of the elements. Args: `[array]`.
    ArrayCopy,
    /// `utf8(): Maybe string` — a `u8[]` copied into a string, `None` unless it is valid
    /// UTF-8. Args: `[array]`.
    ArrayUtf8,
    /// `f.bits()` and `b.floatFromBits()`: the operand's bits as the node's type, a float
    /// type and the unsigned integer type of its width. Args: `[operand]`.
    BitCast,
    /// `T.MIN` or `T.MAX` of a type parameter `T`, replaced by the constant after
    /// monomorphization. Args: none.
    Limit { max: bool },
    /// One of `std.math`'s [`FLOAT_FUNCTIONS`](cooper_frontend::stdlib::FLOAT_FUNCTIONS), by
    /// name, on floats of the node's type. Args: its parameters.
    FloatMath(&'static str),
    /// `reserve(n): unit` — make room in place for at least `n` more elements,
    /// reallocating if the array lacks it. Args: `[array, n]`.
    ArrayReserve,
    /// `pushString(s): unit` on a `u8[]` — append the string's bytes in place, reserving
    /// room for them first. Args: `[array, string]`.
    ArrayPushString,
    /// The conversion `CString(s)`: a NUL-terminated heap copy of the string, as a
    /// `std.ffi.CString`. Args: `[string]`.
    ToCString,
    /// The conversion `string(c)` of a `CString`: a string copied from the C string up
    /// to its NUL, empty when it is null. Args: `[c_string]`.
    FromCString,
    /// `std.ffi.copyBytes(p, n)`: an array holding a copy of the `n` bytes at `p`.
    /// Args: `[pointer, count]`.
    CopyBytes,
    /// Start formatting a value: empty the formatting buffer that the intrinsics below
    /// append to. A value that can hold pointers is formatted twice, and this pass only
    /// finds the pointer targets it reaches more than once. Args: `[]`.
    FormatBegin,
    /// Start the formatting pass whose text is kept, labelling the targets the first
    /// pass found shared. Args: `[]`.
    FormatPrint,
    /// The formatting buffer's text, as a string. Args: `[]`.
    FormatTake,
    /// The formatting buffer's text, as a string that is only valid until the formatting
    /// ends with `FormatRelease`, for `pushString` to copy. Args: `[]`.
    FormatView,
    /// End the formatting whose text `FormatView` gave. Args: `[]`.
    FormatRelease,
    /// Append a string to the formatting buffer. Args: `[string]`.
    FormatText,
    /// Append a string as a quoted literal, with `"`, `\`, and control characters
    /// escaped. Args: `[string]`.
    FormatQuoted,
    /// Append a number's or `bool`'s text, as `string(x)` gives it. Args: `[value]`.
    FormatScalar,
    /// Whether to expand the target of a non-null pointer being formatted: false when
    /// this pass has already expanded it, or is nested too deeply. Expanding it must
    /// end with `FormatLeave`. Args: `[pointer]`; the result is a `bool`.
    FormatEnter,
    /// End the expansion `FormatEnter` began. Args: `[]`.
    FormatLeave,
    /// Append the label an expanded target is shown with: `#1=` if the value reaches
    /// it more than once, otherwise nothing. Args: `[pointer]`.
    FormatLabel,
    /// Append a target not expanded: its label (`#1`), or `...` past the depth limit.
    /// Args: `[pointer]`.
    FormatReference,
    /// A value formatted as a hole's format spec asks. Args: `[value]`. After
    /// [`lower_program`], it is expanded into the intrinsics below and `string(x)`.
    Format(FormatSpec),
    /// An interpolated string: its pieces, each a string or a value to format as
    /// `string(x)` does, joined. Args: the pieces. After [`lower_program`], it is
    /// expanded into appends to the formatting buffer.
    Interpolate,
    /// An integer's digits in `radix`, a negative one as its two's complement bits.
    /// Args: `[integer]`.
    FormatRadix(Radix),
    /// A float with `precision` digits after its point. Args: `[float]`.
    FormatFixed { precision: u32 },
    /// Text padded to at least `width` characters: with `fill` on the side `align`
    /// leaves, or with zeros after a number's sign when `zero`. Args: `[string]`.
    Pad {
        width: u32,
        align: Align,
        fill: char,
        zero: bool,
    },
}

/// Visit every expression in `stmts` mutably, each after the expressions inside it.
pub(crate) fn visit_exprs_mut(stmts: &mut [IrStmt], visit: &mut dyn FnMut(&mut IrExpr)) {
    for stmt in stmts {
        match &mut stmt.kind {
            IrStmtKind::Var { init, .. } => init.iter_mut().for_each(|e| visit_expr_mut(e, visit)),
            IrStmtKind::Expr(expr) => visit_expr_mut(expr, visit),
            IrStmtKind::Return(value) => value.iter_mut().for_each(|e| visit_expr_mut(e, visit)),
            IrStmtKind::While { cond, body, .. } => {
                visit_expr_mut(cond, visit);
                visit_exprs_mut(body, visit);
            }
            IrStmtKind::ForRange { start, end, body, .. } => {
                visit_expr_mut(start, visit);
                visit_expr_mut(end, visit);
                visit_exprs_mut(body, visit);
            }
            IrStmtKind::ForEach { array, body, .. } => {
                visit_expr_mut(array, visit);
                visit_exprs_mut(body, visit);
            }
            IrStmtKind::Block(stmts) => visit_exprs_mut(stmts, visit),
            IrStmtKind::Break | IrStmtKind::Continue => {}
            IrStmtKind::Match { scrutinee, actions, .. } => {
                visit_expr_mut(scrutinee, visit);
                visit_exprs_mut(actions, visit);
            }
        }
    }
}

fn visit_expr_mut(expr: &mut IrExpr, visit: &mut dyn FnMut(&mut IrExpr)) {
    let all = |exprs: &mut [IrExpr], visit: &mut dyn FnMut(&mut IrExpr)| {
        exprs.iter_mut().for_each(|e| visit_expr_mut(e, visit))
    };
    match &mut expr.kind {
        IrExprKind::Int(_)
        | IrExprKind::Float(_)
        | IrExprKind::Bool(_)
        | IrExprKind::Str(_)
        | IrExprKind::Nil
        | IrExprKind::Unit
        | IrExprKind::Var(_)
        | IrExprKind::Unreachable
        | IrExprKind::Global { .. }
        | IrExprKind::FuncRef { .. }
        | IrExprKind::GenericClosure { .. }
        | IrExprKind::Closure { .. } => {}
        IrExprKind::Instantiate { closure, .. } | IrExprKind::Method { receiver: closure, .. } => {
            visit_expr_mut(closure, visit)
        }
        IrExprKind::Tuple(elems)
        | IrExprKind::Intrinsic { args: elems, .. }
        | IrExprKind::Variant { args: elems, .. } => all(elems, visit),
        IrExprKind::Unary { operand, .. }
        | IrExprKind::Deref(operand)
        | IrExprKind::AddressOf(operand)
        | IrExprKind::Convert(operand)
        | IrExprKind::Field { target: operand, .. }
        | IrExprKind::Let { value: operand, .. }
        | IrExprKind::LetTuple { value: operand, .. } => visit_expr_mut(operand, visit),
        IrExprKind::Binary { lhs, rhs, .. } => {
            visit_expr_mut(lhs, visit);
            visit_expr_mut(rhs, visit);
        }
        IrExprKind::Assign { target, value, .. } => {
            visit_expr_mut(target, visit);
            visit_expr_mut(value, visit);
        }
        IrExprKind::Call { callee, args } => {
            visit_expr_mut(callee, visit);
            all(args, visit);
        }
        IrExprKind::Block { stmts, result } => {
            visit_exprs_mut(stmts, visit);
            visit_expr_mut(result, visit);
        }
        IrExprKind::StructLiteral { members, .. } => {
            members.iter_mut().for_each(|(_, value)| visit_expr_mut(value, visit));
        }
        IrExprKind::Match { scrutinee, actions, .. } => {
            visit_expr_mut(scrutinee, visit);
            all(actions, visit);
        }
    }
    visit(expr);
}
