//! The abstract syntax tree.
//!
//! Every node records the [`Span`] of the source it was parsed from, so later
//! passes can attach precise diagnostics. Each syntactic category is split into a
//! `*Kind` enum (the shape) paired with a wrapper struct that adds the span; the
//! closed enums make every downstream `match` exhaustiveness-checked.

use crate::diag::Span;

/// A binary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Xor,
    Shl,
    Shr,
}

impl BinaryOp {
    pub fn symbol(self) -> &'static str {
        match self {
            BinaryOp::Add => "+",
            BinaryOp::Sub => "-",
            BinaryOp::Mul => "*",
            BinaryOp::Div => "/",
            BinaryOp::Rem => "%",
            BinaryOp::Eq => "==",
            BinaryOp::Ne => "!=",
            BinaryOp::Lt => "<",
            BinaryOp::Le => "<=",
            BinaryOp::Gt => ">",
            BinaryOp::Ge => ">=",
            BinaryOp::And => "and",
            BinaryOp::Or => "or",
            BinaryOp::Xor => "xor",
            BinaryOp::Shl => "<<",
            BinaryOp::Shr => ">>",
        }
    }
}

/// A prefix unary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Pos,
    Not,
}

impl UnaryOp {
    pub fn symbol(self) -> &'static str {
        match self {
            UnaryOp::Neg => "-",
            UnaryOp::Pos => "+",
            UnaryOp::Not => "!",
        }
    }
}

/// A (possibly compound) assignment operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl AssignOp {
    pub fn symbol(self) -> &'static str {
        match self {
            AssignOp::Assign => "=",
            AssignOp::Add => "+=",
            AssignOp::Sub => "-=",
            AssignOp::Mul => "*=",
            AssignOp::Div => "/=",
            AssignOp::Rem => "%=",
        }
    }

    /// The binary operator a compound assignment applies; `None` for plain `=`.
    pub fn binary(self) -> Option<BinaryOp> {
        match self {
            AssignOp::Assign => None,
            AssignOp::Add => Some(BinaryOp::Add),
            AssignOp::Sub => Some(BinaryOp::Sub),
            AssignOp::Mul => Some(BinaryOp::Mul),
            AssignOp::Div => Some(BinaryOp::Div),
            AssignOp::Rem => Some(BinaryOp::Rem),
        }
    }
}

/// A type expression, e.g. `i32`, `T^`, `Map string i32`, or `(A, B)`.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeExpr {
    pub kind: TypeExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeExprKind {
    Named(String),
    Array(Box<TypeExpr>),
    /// `...T`, a function's final parameter: it takes any number of `T` arguments, which
    /// the body receives as a `T[]`.
    Variadic(Box<TypeExpr>),
    /// `T[N]`: a fixed-length array of `N` elements, `N` a constant expression.
    StaticArray(Box<TypeExpr>, Box<Expr>),
    /// Postfix `^` pointer, e.g. `T^`.
    Pointer(Box<TypeExpr>),
    Func {
        params: Vec<TypeExpr>,
        ret: Box<TypeExpr>,
    },
    Unit,
    /// Juxtaposition type application, e.g. `Map string i32`.
    Application {
        constructor: Box<TypeExpr>,
        args: Vec<TypeExpr>,
    },
    /// Anonymous product type `(A, B, ...)` with at least two elements.
    Tuple(Vec<TypeExpr>),
}

/// A name paired with its declared type (struct member, parameter, or receiver).
#[derive(Debug, Clone, PartialEq)]
pub struct TypedIdent {
    pub name: String,
    /// The span of the name alone; `span` covers the whole `name: type`.
    pub name_span: Span,
    pub ty: TypeExpr,
    pub span: Span,
}

/// A piece of an interpolated string literal.
#[derive(Debug, Clone, PartialEq)]
pub enum StrPart {
    /// Literal text as written, escapes undecoded.
    Text(String),
    /// A hole: an expression formatted as `string(x)` formats it, or as `spec` says.
    Hole { expr: Expr, spec: Option<FormatSpec> },
    /// A positional hole `{}`, filled by the next argument of the call the literal is
    /// the template of (`format("X is {}", x)`).
    Positional { span: Span, spec: Option<FormatSpec> },
}

/// How a hole formats its value, after a `:` in the hole: `[[fill]align][0][width]
/// [.precision][radix]`, as in `{x:>8}`, `{f:.2}`, `{n:08x}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatSpec {
    /// The character padding to `width`, a space unless given.
    pub fill: char,
    /// Where the text sits within `width`: by default right for a number, else left.
    pub align: Option<Align>,
    /// Pad a number with zeros after its sign, instead of with `fill`.
    pub zero: bool,
    /// The least number of characters.
    pub width: Option<u32>,
    /// Digits after a float's point.
    pub precision: Option<u32>,
    /// An integer's base, other than ten.
    pub radix: Option<Radix>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
    Center,
}

/// An integer's digits in base 16 (`x`, or `X` for uppercase), 2 (`b`), or 8 (`o`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Radix {
    pub base: u32,
    pub upper: bool,
}

/// A function literal's parameter, whose type may be left to inference.
#[derive(Debug, Clone, PartialEq)]
pub struct LiteralParam {
    pub name: String,
    pub name_span: Span,
    pub ty: Option<TypeExpr>,
    pub span: Span,
}

/// One variant of a sum type: a name and its positional payload slot types.
#[derive(Debug, Clone, PartialEq)]
pub struct VariantDef {
    pub name: String,
    pub name_span: Span,
    pub payload: Vec<TypeExpr>,
    /// The integer written for the variant of an enum without payloads: `Kill = 9`.
    pub value: Option<Expr>,
    pub span: Span,
}

/// A `name: value` initializer inside a struct literal.
#[derive(Debug, Clone, PartialEq)]
pub struct MemberInit {
    pub name: String,
    pub value: Expr,
    pub span: Span,
}

/// A value block: statements followed by a trailing result expression (unit when
/// the block produces no value).
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub statements: Vec<Stmt>,
    pub result: Box<Expr>,
}

/// A match-arm pattern. A pattern is either irrefutable (the wildcard `_` or a
/// camelCase binding that always matches and names the value) or refutable (a
/// sum-type variant, a primitive literal, or a structured tuple/struct pattern whose
/// sub-patterns are matched position- or field-wise). The flat shape leaves room for
/// further kinds to join.
#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PatternKind {
    /// The wildcard `_`: matches anything, binds nothing.
    Wildcard,
    /// A camelCase name: matches anything and binds the whole value.
    Binding(String),
    Variant {
        type_name: Option<String>,
        variant: String,
        binders: Vec<String>,
    },
    /// A boolean literal pattern matching one constant of a `bool` scrutinee.
    Bool(bool),
    /// A char literal pattern matching one constant of a `char` scrutinee.
    Char(char),
    /// An integer literal pattern matching one constant of an integer scrutinee.
    /// The magnitude keeps the source spelling (decoded once downstream) and the
    /// sign is held separately, since a literal carries no sign of its own.
    Int {
        negative: bool,
        magnitude: String,
    },
    /// A tuple pattern, matching a tuple scrutinee component-wise.
    Tuple(Vec<Pattern>),
    /// A struct pattern naming its struct type and matching a subset of fields;
    /// unlisted fields are implicitly wildcards.
    Struct {
        name: String,
        fields: Vec<FieldPattern>,
    },
}

/// One `field: pattern` entry inside a struct pattern.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldPattern {
    pub name: String,
    pub pattern: Pattern,
    pub span: Span,
}

/// A match arm whose body is an expression.
#[derive(Debug, Clone, PartialEq)]
pub struct ExprArm {
    pub pattern: Pattern,
    pub body: Expr,
}

/// A match arm whose body is a statement.
#[derive(Debug, Clone, PartialEq)]
pub struct StmtArm {
    pub pattern: Pattern,
    pub body: Stmt,
}

/// An expression.
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Unit,
    Tuple(Vec<Expr>),
    /// An array literal `[a, b, c]`: a homogeneous, bracketed element list.
    Array(Vec<Expr>),
    Bool(bool),
    /// A string literal without holes, as written (quotes and escapes included).
    Str(String),
    /// A char literal: one Unicode scalar value.
    Char(char),
    /// A string literal with holes, `"X is {x}"` or `"X is {}"`: its text and holes in
    /// order.
    Interpolated(Vec<StrPart>),
    Ident(String),
    /// A numeric literal, kept as its source text pending literal typing.
    Number(String),
    Nil,
    /// Prefix `&`.
    AddressOf(Box<Expr>),
    /// `thread CALL`: start a thread running the call, with its callee and arguments evaluated
    /// now. Its value is the new thread's `Thread` handle; the call's result is discarded.
    Thread(Box<Expr>),
    /// Postfix `^`.
    Deref(Box<Expr>),
    Unary {
        op: UnaryOp,
        operand: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// A comparison chain `a < b <= c` of at least three operands, all `<`/`<=` or all
    /// `>`/`>=`: the conjunction of its adjacent pairs, each operand evaluated at most
    /// once and the chain stopping at the first false pair. `ops[i]` relates
    /// `operands[i]` and `operands[i + 1]`.
    Chain {
        operands: Vec<Expr>,
        ops: Vec<BinaryOp>,
    },
    /// Range `start..end` (exclusive) or `start..=end` (inclusive of `end`). Valid
    /// only as a `for` iterable.
    Range {
        start: Box<Expr>,
        end: Box<Expr>,
        inclusive: bool,
    },
    /// `array[start..end]` (or `..=`), either bound omitted to mean the array's start
    /// or end: an array sharing the selected elements.
    Slice {
        array: Box<Expr>,
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
    },
    Block(Block),
    /// A function literal `func(x: i32): i32 { … }`, capturing by reference the
    /// variables of enclosing function bodies it names. An omitted parameter type is
    /// inferred, and an omitted return type is inferred from the `return` values (unit
    /// when there are none).
    Func {
        params: Vec<LiteralParam>,
        return_type: Option<TypeExpr>,
        body: Vec<Stmt>,
    },
    Group(Box<Expr>),
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    StructLiteral {
        target: Box<Expr>,
        members: Vec<MemberInit>,
    },
    Field {
        target: Box<Expr>,
        name: String,
        name_span: Span,
    },
    Index {
        array: Box<Expr>,
        index: Box<Expr>,
    },
    If {
        cond: Box<Expr>,
        then: Box<Expr>,
        els: Box<Expr>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<ExprArm>,
    },
    /// `value is pattern`: whether `value` matches the pattern, a `bool`. The names the
    /// pattern binds are in scope where the test is known to have succeeded.
    Is {
        value: Box<Expr>,
        pattern: Pattern,
    },
    /// `return`, `break`, and `continue` as expressions, in a `match` arm or a branch of
    /// an `if` expression. They leave the enclosing function or loop, so they never
    /// produce a value, and fit any type.
    Return(Option<Box<Expr>>),
    /// `xs...`, the last argument of a call of a variadic function: an array passed as the
    /// variadic arguments themselves.
    Spread(Box<Expr>),
    Break,
    Continue,
    Assign {
        op: AssignOp,
        target: Box<Expr>,
        value: Box<Expr>,
    },
    /// Walrus binding `name := value`.
    Let {
        name: String,
        value: Box<Expr>,
    },
    /// Tuple-destructuring binding `(a, b) := value` or `let (a, b): T = value`.
    LetTuple {
        names: Vec<String>,
        ty: Option<TypeExpr>,
        value: Box<Expr>,
    },
}

/// A free function or method declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct FuncDecl {
    /// `None` for free functions, `Some` for methods.
    pub receiver: Option<TypedIdent>,
    pub name: String,
    pub name_span: Span,
    pub type_params: Vec<String>,
    pub params: Vec<TypedIdent>,
    pub return_type: Option<TypeExpr>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

/// What a file's `#local`, `#noalloc`, `#test`, and `#deprecated` directives assert, for the
/// compiler to check once it has decided where each allocation goes, to run as tests, or to
/// warn of at uses. Each assertion keeps the directive's span, where a broken one is reported.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Contracts {
    pub local: Vec<LocalContract>,
    pub noalloc: Vec<NoallocContract>,
    /// The spans of the functions marked `#test`.
    pub tests: Vec<Span>,
    pub deprecated: Vec<Deprecation>,
}

/// `#deprecated` on the module-level declaration at `declaration`: other modules' uses of it
/// are warned of, with the directive's message if it has one.
#[derive(Debug, Clone, PartialEq)]
pub struct Deprecation {
    pub declaration: Span,
    pub message: Option<String>,
}

/// `#local` on a binding: the variable declared at `binding` stays in its frame, and so does
/// the allocation its initializer makes directly (a function literal's environment, an array
/// literal's storage) at `init`.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalContract {
    pub directive: Span,
    pub binding: Span,
    pub init: Option<Span>,
}

/// `#noalloc` on the function or method declared at `function`: neither it nor anything it
/// calls allocates on the heap.
#[derive(Debug, Clone, PartialEq)]
pub struct NoallocContract {
    pub directive: Span,
    pub function: Span,
}

/// A single `use` binding of a module: its dotted path as written, and the explicit
/// `as` rename, if any; otherwise the local name is the path's final segment.
#[derive(Debug, Clone, PartialEq)]
pub struct UseSpec {
    pub path: Vec<String>,
    pub alias: Option<String>,
    pub span: Span,
}

impl UseSpec {
    /// The local surface name this binding introduces: its explicit alias, or the
    /// final path segment.
    pub fn local_name(&self) -> &str {
        self.alias.as_deref().unwrap_or_else(|| {
            self.path
                .last()
                .map(String::as_str)
                .expect("a use path has at least one segment")
        })
    }
}

/// A statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    Block(Vec<Stmt>),
    Expression(Expr),
    VarDecl {
        name: String,
        name_span: Span,
        ty: Option<TypeExpr>,
        init: Option<Expr>,
    },
    FuncDecl(FuncDecl),
    /// `const NAME: T = value`: a named value computed at compile time.
    ConstDecl {
        name: String,
        name_span: Span,
        ty: TypeExpr,
        value: Expr,
    },
    /// `type Name = T`: a transparent alias, a name for a type.
    TypeAlias {
        name: String,
        name_span: Span,
        ty: TypeExpr,
    },
    /// `extern func name(params): R`, a module-level declaration of a C function with
    /// no body, linked under the symbol `name`.
    ExternFunc {
        name_span: Span,
        name: String,
        params: Vec<TypedIdent>,
        /// Whether the C function takes further arguments after `params` (`...`).
        variadic: bool,
        return_type: Option<TypeExpr>,
    },
    StructDecl {
        name: String,
        name_span: Span,
        type_params: Vec<String>,
        members: Vec<TypedIdent>,
        /// An `extern union`: C's untagged union, every member at offset zero.
        extern_union: bool,
    },
    EnumDecl {
        name: String,
        name_span: Span,
        type_params: Vec<String>,
        variants: Vec<VariantDef>,
    },
    If {
        cond: Expr,
        then: Box<Stmt>,
        els: Option<Box<Stmt>>,
    },
    /// Ranged iteration `for BINDINGS in ITER do BODY`. One binding binds the
    /// element; two bind `(index, element)` when iterating an array.
    ForIn {
        bindings: Vec<String>,
        iterable: Expr,
        body: Vec<Stmt>,
    },
    /// The four condition loops. `post_test` runs the body before the first test
    /// (`do`/`repeat`); `until` loops while the condition is false rather than true.
    ///
    /// | post_test | until | form                    |
    /// |-----------|-------|-------------------------|
    /// | false     | false | `while COND do BODY`     |
    /// | false     | true  | `until COND repeat BODY` |
    /// | true      | false | `do BODY while COND`     |
    /// | true      | true  | `repeat BODY until COND` |
    While {
        cond: Expr,
        body: Vec<Stmt>,
        post_test: bool,
        until: bool,
    },
    Break,
    Continue,
    /// `defer STMT`: run `STMT` when the enclosing block is left, after the statements
    /// deferred later. It is the body of a function literal created here and called there.
    Defer(Box<Stmt>),
    Match {
        scrutinee: Expr,
        arms: Vec<StmtArm>,
    },
    Return(Option<Expr>),
}
