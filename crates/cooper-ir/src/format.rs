//! Formatting: `string(x)` for every type, and interpolated strings.
//!
//! A number or `bool` converts to text in the backend. Every other conversion to
//! `string` is expanded here, after monomorphization, when every type is concrete: a
//! `CString` is copied, a `string` is itself, and any other value is formatted by a
//! generated function, one per type, which appends the value's text to the runtime's
//! formatting buffer and calls the functions of the types it contains.
//! The text mirrors the literal syntax: `Point{x: 1, y: "a"}`, `[1, 2]`, `(1, 2)`,
//! `Some(3)`, `None`, `()`. A string inside a value is quoted. A function value is
//! `<func>`. A pointer is `nil`, or `&` and its target's text. A target the value reaches
//! more than once, through a cycle or sharing, is expanded once, labelled, and referred
//! to by its label afterwards: `#1=&Node{value: 1, next: &Node{value: 2, next: #1}}`.
//! Finding those targets takes a first pass over the value, whose text is discarded. A
//! target nested too deeply is `...`.
//!
//! An interpolated string appends its pieces to the same buffer, so that only its result
//! and the pieces that need the buffer for themselves allocate, and its literal pieces
//! are folded into the text at compile time. Formatted text appended to a `u8[]` with
//! `pushString`, or written to a `strings.Builder`, is copied from the buffer without
//! becoming a string first: `sb.write("{k}: {v}")` allocates nothing but the growth of `sb`.

use super::*;

use cooper_frontend::ast::Align;
use cooper_frontend::types::is_integer;

/// Expand every conversion to `string` in `functions`, returning them with the
/// formatting functions they need appended.
pub(crate) fn expand_formatting(mut functions: Vec<Function>, defs: &TypeDefs) -> Vec<Function> {
    let mut formatters = Formatters {
        defs,
        types: Vec::new(),
    };
    for function in &mut functions {
        let file = function.file.clone();
        visit_exprs_mut(&mut function.body, &mut |expr| formatters.rewrite(expr, &file));
    }
    // Generating one formatter may name the formatters of the types inside its type.
    let mut generated = 0;
    while generated < formatters.types.len() {
        let (ty, file) = formatters.types[generated].clone();
        let function = formatters.formatter(generated as u32, &ty, &file);
        functions.push(function);
        generated += 1;
    }
    functions
}

struct Formatters<'d> {
    defs: &'d TypeDefs,
    /// Each formatted type, by formatter index, with a file for its formatter's spans.
    types: Vec<(Type, String)>,
}

/// The parameter every formatter takes: the value to format.
const VALUE: &str = "value";

impl Formatters<'_> {
    /// Replace `expr` if it is a conversion to `string` of a value no backend
    /// instruction formats, or a value formatted by a format spec.
    fn rewrite(&mut self, expr: &mut IrExpr, file: &str) {
        let span = expr.span;
        match &mut expr.kind {
            IrExprKind::Convert(operand) if is_string(&expr.ty) && !is_scalar(&operand.ty) => {
                let operand = std::mem::replace(operand.as_mut(), unit(span));
                *expr = self.format_value(operand, file, span);
            }
            IrExprKind::Intrinsic {
                op: Intrinsic::Format(spec),
                args,
            } => {
                let spec = *spec;
                let value = args.pop().expect("a formatted value");
                *expr = self.format_spec(value, &spec, file, span);
            }
            IrExprKind::Intrinsic {
                op: Intrinsic::Interpolate,
                args,
            } => {
                let pieces = std::mem::take(args);
                *expr = self.interpolate(pieces, file, span);
            }
            IrExprKind::Intrinsic { op: Intrinsic::ArrayPushString, args } if is_taken(&args[1]) => {
                view_buffer(&mut args[1]);
                *expr = released(std::mem::replace(expr, unit(span)));
            }
            IrExprKind::Call { callee, args } if is_builder_write(callee) && is_taken(&args[0]) => {
                view_buffer(&mut args[0]);
                let IrExprKind::Method { receiver, .. } = std::mem::replace(&mut callee.kind, IrExprKind::Unit) else {
                    unreachable!("a method call's callee")
                };
                let bytes = IrExpr {
                    kind: IrExprKind::Field { target: receiver, name: "bytes".to_string() },
                    ty: Type::Array(Box::new(Type::Primitive("u8".to_string()))),
                    span,
                };
                let text = args.pop().expect("write takes a string");
                *expr = released(intrinsic(Intrinsic::ArrayPushString, vec![bytes, text], Type::Unit, span));
            }
            _ => {}
        }
    }

    /// An interpolated string's pieces appended to the formatting buffer, which then
    /// gives the string. Literals are folded into the text. A piece that needs the buffer
    /// for itself (a value that formats in two passes, or a string a spec formats) is
    /// made into a string of its own first, with its own span, so that escape analysis
    /// places it apart from the result.
    fn interpolate(&mut self, pieces: Vec<IrExpr>, file: &str, span: Span) -> IrExpr {
        let mut before = Vec::new();
        let mut appends = Vec::new();
        let mut pending = String::new();
        for (i, piece) in pieces.into_iter().enumerate() {
            if let Some(folded) = literal_text(&piece) {
                pending.push_str(&folded);
                continue;
            }
            if !pending.is_empty() {
                appends.push(append_text(&std::mem::take(&mut pending), span));
            }
            let piece = match piece.kind {
                IrExprKind::Convert(operand) if is_scalar(&operand.ty) => *operand,
                _ => piece,
            };
            let ty = piece.ty.clone();
            let is_var = matches!(piece.kind, IrExprKind::Var(_));
            // A char inside a value is quoted, so only `string(c)` gives its bare text.
            let is_char = matches!(&ty, Type::Primitive(name) if name == "char");
            let direct = if is_scalar(&ty) {
                !is_char
            } else {
                is_var && !stdlib::is_c_string(&ty) && !reaches_pointer(self.defs, &ty, &mut Vec::new())
            };
            if is_string(&ty) && is_var {
                appends.push(append(Intrinsic::FormatText, piece));
            } else if direct {
                appends.push(self.append(&ty, piece, file, span));
            } else {
                let name = format!("fmt.piece.{i}");
                let own = piece.span;
                let value = if is_string(&ty) {
                    piece
                } else if is_char {
                    IrExpr { kind: IrExprKind::Convert(Box::new(piece)), ty: string_type(), span: own }
                } else {
                    self.format_value(piece, file, own)
                };
                before.push(let_stmt(&name, value, own));
                appends.push(append(Intrinsic::FormatText, var(&name, &string_type(), span)));
            }
        }
        if appends.is_empty() {
            return text(&pending, span);
        }
        if !pending.is_empty() {
            appends.push(append_text(&pending, span));
        }
        before.push(expr_stmt(intrinsic(Intrinsic::FormatBegin, Vec::new(), Type::Unit, span)));
        before.extend(appends);
        block(before, intrinsic(Intrinsic::FormatTake, Vec::new(), string_type(), span))
    }

    /// `value` formatted as `spec` asks: its digits in a radix, a float's to a
    /// precision, or `string(x)`, then padded to a width.
    fn format_spec(&mut self, value: IrExpr, spec: &FormatSpec, file: &str, span: Span) -> IrExpr {
        let numeric = is_scalar(&value.ty) && !matches!(&value.ty, Type::Primitive(name) if name == "bool" || name == "char");
        let text = if let Some(radix) = spec.radix {
            intrinsic(Intrinsic::FormatRadix(radix), vec![value], string_type(), span)
        } else if let Some(precision) = spec.precision {
            intrinsic(Intrinsic::FormatFixed { precision }, vec![value], string_type(), span)
        } else if is_scalar(&value.ty) {
            IrExpr {
                kind: IrExprKind::Convert(Box::new(value)),
                ty: string_type(),
                span,
            }
        } else {
            self.format_value(value, file, span)
        };
        let Some(width) = spec.width else {
            return text;
        };
        let align = spec.align.unwrap_or(if numeric { Align::Right } else { Align::Left });
        let pad = Intrinsic::Pad {
            width,
            align,
            fill: spec.fill,
            zero: spec.zero,
        };
        intrinsic(pad, vec![text], string_type(), span)
    }

    /// `string(operand)` for an operand that is not a number or `bool`.
    fn format_value(&mut self, operand: IrExpr, file: &str, span: Span) -> IrExpr {
        if is_string(&operand.ty) {
            operand
        } else if stdlib::is_c_string(&operand.ty) {
            intrinsic(Intrinsic::FromCString, vec![operand], string_type(), span)
        } else {
            // The value is evaluated first: formatting it must not interleave with any
            // other formatting the evaluation does. A value that can hold a pointer is
            // formatted twice, the first pass finding shared targets.
            let ty = operand.ty.clone();
            let name = "fmt.value".to_string();
            let append = self.append(&ty, var(&name, &ty, span), file, span);
            let mut stmts = vec![
                let_stmt(&name, operand, span),
                expr_stmt(intrinsic(Intrinsic::FormatBegin, Vec::new(), Type::Unit, span)),
            ];
            if reaches_pointer(self.defs, &ty, &mut Vec::new()) {
                stmts.push(append.clone());
                stmts.push(expr_stmt(intrinsic(Intrinsic::FormatPrint, Vec::new(), Type::Unit, span)));
            }
            stmts.push(append);
            block(stmts, intrinsic(Intrinsic::FormatTake, Vec::new(), string_type(), span))
        }
    }

    /// A statement appending the text of `value`, of type `ty`, to the formatting
    /// buffer: directly for a number, `bool`, or string, otherwise through its type's
    /// formatter.
    fn append(&mut self, ty: &Type, value: IrExpr, file: &str, span: Span) -> IrStmt {
        if is_scalar(ty) {
            return append(Intrinsic::FormatScalar, value);
        }
        if is_string(ty) {
            return append(Intrinsic::FormatQuoted, value);
        }
        let index = match self.types.iter().position(|(known, _)| known.equals(ty)) {
            Some(index) => index,
            None => {
                self.types.push((ty.clone(), file.to_string()));
                self.types.len() - 1
            }
        };
        let callee = IrExpr {
            kind: IrExprKind::FuncRef {
                item: Callable::Formatter { index: index as u32 },
                type_args: Vec::new(),
            },
            ty: Type::Func {
                return_type: Box::new(Type::Unit),
                param_types: vec![ty.clone()],
            },
            span,
        };
        expr_stmt(IrExpr {
            kind: IrExprKind::Call {
                callee: Box::new(callee),
                args: vec![value],
            },
            ty: Type::Unit,
            span,
        })
    }

    /// The formatter of `ty`: a function appending the text of its one parameter.
    fn formatter(&mut self, index: u32, ty: &Type, file: &str) -> Function {
        let span = Span::new(0, 0);
        let value = var(VALUE, ty, span);
        let body = match ty {
            Type::Unit => vec![append_text("()", span)],
            Type::Nil => vec![append_text("nil", span)],
            Type::Func { .. } => vec![append_text("<func>", span)],
            Type::Tuple(elems) => {
                let names: Vec<String> = (0..elems.len()).map(|i| format!("e.{i}")).collect();
                let bindings = names
                    .iter()
                    .zip(elems)
                    .map(|(name, ty)| Binder {
                        name: name.clone(),
                        ty: ty.clone(),
                    })
                    .collect();
                let destructure = IrExpr {
                    kind: IrExprKind::LetTuple {
                        bindings,
                        value: Box::new(value),
                    },
                    ty: ty.clone(),
                    span,
                };
                let parts = names
                    .iter()
                    .zip(elems)
                    .map(|(name, elem)| self.append(elem, var(name, elem, span), file, span))
                    .collect();
                let mut body = vec![expr_stmt(destructure)];
                body.extend(enclose("(", parts, ")", span));
                body
            }
            // Which member is current is unknown, and reading a pointer member that holds
            // another member's bits would follow a stray address.
            Type::Struct { id, .. } if self.defs.is_extern_union(ty) => vec![append_text(&format!("{}{{...}}", id.name), span)],
            Type::Struct { id, .. } => {
                let members = self.defs.struct_members(ty).expect("a formatted struct is defined");
                let parts = members
                    .into_iter()
                    .map(|(name, member)| {
                        let field = IrExpr {
                            kind: IrExprKind::Field {
                                target: Box::new(value.clone()),
                                name: name.clone(),
                            },
                            ty: member.clone(),
                            span,
                        };
                        vec![append_text(&format!("{name}: "), span), self.append(&member, field, file, span)]
                    })
                    .collect();
                enclose_all(&format!("{}{{", id.name), parts, "}", span)
            }
            Type::Enum { .. } => self.variants(ty, value, file, span),
            Type::Array(elem) | Type::StaticArray(elem, _) => self.array(elem, value, file, span),
            Type::Pointer(target) => self.pointer(target, value, file, span),
            _ => unreachable!("a value of type {ty} is never formatted by a formatter"),
        };
        Function {
            item: Callable::Formatter { index },
            file: file.to_string(),
            receiver: None,
            env: None,
            type_params: Vec::new(),
            type_args: Vec::new(),
            params: vec![Param {
                name: VALUE.to_string(),
                ty: ty.clone(),
                span,
            }],
            return_type: Type::Unit,
            body,
            span,
            escapes: Default::default(),
        }
    }

    /// `match value { V(p0, p1) => { "V(" p0 ", " p1 ")" }, … }`.
    fn variants(&mut self, ty: &Type, value: IrExpr, file: &str, span: Span) -> Vec<IrStmt> {
        let mut patterns = Vec::new();
        let mut actions = Vec::new();
        for variant in self.defs.variant_order(ty).to_vec() {
            let slots = self.defs.payload(ty, &variant).expect("a listed variant has a payload");
            let binders: Vec<Binder> = slots
                .iter()
                .enumerate()
                .map(|(i, slot)| Binder {
                    name: format!("p.{i}"),
                    ty: slot.clone(),
                })
                .collect();
            let action = if binders.is_empty() {
                vec![append_text(&variant, span)]
            } else {
                let parts = binders
                    .iter()
                    .map(|b| self.append(&b.ty, var(&b.name, &b.ty, span), file, span))
                    .collect();
                enclose(&format!("{variant}("), parts, ")", span)
            };
            patterns.push(IrPattern {
                kind: IrPatternKind::Variant { variant, binders },
                ty: ty.clone(),
                span,
            });
            actions.push(IrStmt {
                kind: IrStmtKind::Block(action),
                span,
            });
        }
        let tree = compile_match(self.defs, ty, &patterns);
        vec![IrStmt {
            kind: IrStmtKind::Match {
                scrutinee: value,
                actions,
                tree,
            },
            span,
        }]
    }

    /// `"["; sep := ""; for e in value { sep; e; sep = ", " }; "]"`.
    fn array(&mut self, elem: &Type, value: IrExpr, file: &str, span: Span) -> Vec<IrStmt> {
        let sep = var("sep", &string_type(), span);
        let body = vec![
            append(Intrinsic::FormatText, sep.clone()),
            self.append(elem, var("e", elem, span), file, span),
            assign(sep, text(", ", span)),
        ];
        vec![
            append_text("[", span),
            let_stmt("sep", text("", span), span),
            IrStmt {
                kind: IrStmtKind::ForEach {
                    array: Box::new(value),
                    index: None,
                    elem: Binder {
                        name: "e".to_string(),
                        ty: elem.clone(),
                    },
                    body,
                },
                span,
            },
            append_text("]", span),
        ]
    }

    /// `nil`; a label (if shared), `&`, and the target's text; or, for a target already
    /// expanded or nested too deeply, its label or `...`.
    fn pointer(&mut self, target: &Type, value: IrExpr, file: &str, span: Span) -> Vec<IrStmt> {
        let boolean = Type::Primitive("bool".to_string());
        let is_nil = IrExpr {
            kind: IrExprKind::Binary {
                op: BinaryOp::Eq,
                lhs: Box::new(value.clone()),
                rhs: Box::new(IrExpr {
                    kind: IrExprKind::Nil,
                    ty: Type::Nil,
                    span,
                }),
            },
            ty: boolean.clone(),
            span,
        };
        let deref = IrExpr {
            kind: IrExprKind::Deref(Box::new(value.clone())),
            ty: target.clone(),
            span,
        };
        let done = IrStmt {
            kind: IrStmtKind::Return(None),
            span,
        };
        let enter = intrinsic(Intrinsic::FormatEnter, vec![value.clone()], boolean, span);
        vec![
            if_stmt(self.defs, is_nil, vec![append_text("nil", span), done.clone()], span),
            if_stmt(
                self.defs,
                enter,
                vec![
                    append(Intrinsic::FormatLabel, value.clone()),
                    append_text("&", span),
                    self.append(target, deref, file, span),
                    expr_stmt(intrinsic(Intrinsic::FormatLeave, Vec::new(), Type::Unit, span)),
                    done,
                ],
                span,
            ),
            append(Intrinsic::FormatReference, value),
        ]
    }
}

/// Whether `callee` is `strings.Builder`'s `write` bound to its receiver.
fn is_builder_write(callee: &IrExpr) -> bool {
    matches!(&callee.kind, IrExprKind::Method { item: Callable::Method { receiver, name }, .. }
        if receiver.module == "std.strings" && receiver.name == "Builder" && name == "write")
}

/// Whether `text` is formatted text taken from the formatting buffer as a string: a block
/// whose result is, after any blocks it nests in.
fn is_taken(text: &IrExpr) -> bool {
    match &text.kind {
        IrExprKind::Block { result, .. } => is_taken(result),
        IrExprKind::Intrinsic { op, .. } => *op == Intrinsic::FormatTake,
        _ => false,
    }
}

/// Make `text`, [taken](is_taken) from the formatting buffer, a view of the buffer instead,
/// for appending to a `u8[]` (a `strings.Builder`'s bytes) without making a string of it
/// first. The append must be [`released`].
fn view_buffer(text: &mut IrExpr) {
    match &mut text.kind {
        IrExprKind::Block { result, .. } => view_buffer(result),
        IrExprKind::Intrinsic { op, .. } => *op = Intrinsic::FormatView,
        _ => unreachable!("text taken from the formatting buffer"),
    }
}

/// `append`, a `pushString` of a [view](view_buffer) of the formatting buffer, followed by
/// the end of the formatting.
fn released(append: IrExpr) -> IrExpr {
    let span = append.span;
    block(vec![expr_stmt(append)], intrinsic(Intrinsic::FormatRelease, Vec::new(), Type::Unit, span))
}

/// A statement appending through the formatting intrinsic `op` with the one argument
/// `value`.
fn append(op: Intrinsic, value: IrExpr) -> IrStmt {
    let span = value.span;
    expr_stmt(intrinsic(op, vec![value], Type::Unit, span))
}

fn append_text(s: &str, span: Span) -> IrStmt {
    append(Intrinsic::FormatText, text(s, span))
}

/// `open`, then `parts` separated by `, `, then `close`.
fn enclose(open: &str, parts: Vec<IrStmt>, close: &str, span: Span) -> Vec<IrStmt> {
    enclose_all(open, parts.into_iter().map(|p| vec![p]).collect(), close, span)
}

/// `open`, then each group of statements separated by `, `, then `close`.
fn enclose_all(open: &str, parts: Vec<Vec<IrStmt>>, close: &str, span: Span) -> Vec<IrStmt> {
    let mut out = vec![append_text(open, span)];
    for (i, part) in parts.into_iter().enumerate() {
        if i > 0 {
            out.push(append_text(", ", span));
        }
        out.extend(part);
    }
    out.push(append_text(close, span));
    out
}

/// Whether a value of type `ty` can hold a pointer, which is all that can make a
/// formatting reach one target twice: without one, formatting takes a single pass.
/// `visiting` holds the types being examined, which a type may contain through an array.
fn reaches_pointer(defs: &TypeDefs, ty: &Type, visiting: &mut Vec<Type>) -> bool {
    if visiting.iter().any(|seen| seen.equals(ty)) {
        return false;
    }
    match ty {
        Type::Pointer(_) => true,
        Type::Array(elem) | Type::StaticArray(elem, _) => reaches_pointer(defs, elem, visiting),
        Type::Tuple(elems) => elems.iter().any(|e| reaches_pointer(defs, e, visiting)),
        Type::Struct { .. } | Type::Enum { .. } => {
            visiting.push(ty.clone());
            let parts: Vec<Type> = match ty {
                Type::Struct { .. } => defs.struct_members(ty).unwrap_or_default().into_iter().map(|(_, t)| t).collect(),
                _ => defs
                    .variant_order(ty)
                    .iter()
                    .flat_map(|v| defs.payload(ty, v).unwrap_or_default())
                    .collect(),
            };
            let found = parts.iter().any(|p| reaches_pointer(defs, p, visiting));
            visiting.pop();
            found
        }
        _ => false,
    }
}

fn string_type() -> Type {
    Type::Primitive("string".to_string())
}

fn is_string(ty: &Type) -> bool {
    matches!(ty, Type::Primitive(name) if name == "string")
}

/// Whether the backend formats a value of type `ty` itself: a number or `bool`.
fn is_scalar(ty: &Type) -> bool {
    matches!(ty, Type::Primitive(name) if name == "bool" || name == "char" || is_numeric_name(name))
}

fn unit(span: Span) -> IrExpr {
    IrExpr {
        kind: IrExprKind::Unit,
        ty: Type::Unit,
        span,
    }
}

fn text(s: &str, span: Span) -> IrExpr {
    IrExpr {
        kind: IrExprKind::Str(s.to_string()),
        ty: string_type(),
        span,
    }
}

/// The text of a literal piece of an interpolated string, as `string(x)` gives it.
fn literal_text(piece: &IrExpr) -> Option<String> {
    match &piece.kind {
        IrExprKind::Str(s) => Some(s.clone()),
        IrExprKind::Bool(b) => Some(b.to_string()),
        IrExprKind::Int(v) if is_integer(&piece.ty) => Some(v.to_string()),
        IrExprKind::Unary { op: UnaryOp::Neg, operand } if is_integer(&piece.ty) => match operand.kind {
            IrExprKind::Int(0) => Some("0".to_string()),
            IrExprKind::Int(v) => Some(format!("-{v}")),
            _ => None,
        },
        _ => None,
    }
}

fn var(name: &str, ty: &Type, span: Span) -> IrExpr {
    IrExpr {
        kind: IrExprKind::Var(name.to_string()),
        ty: ty.clone(),
        span,
    }
}

fn intrinsic(op: Intrinsic, args: Vec<IrExpr>, ty: Type, span: Span) -> IrExpr {
    IrExpr {
        kind: IrExprKind::Intrinsic { op, args },
        ty,
        span,
    }
}

fn block(stmts: Vec<IrStmt>, result: IrExpr) -> IrExpr {
    let (ty, span) = (result.ty.clone(), result.span);
    IrExpr {
        kind: IrExprKind::Block {
            stmts,
            result: Box::new(result),
        },
        ty,
        span,
    }
}

fn let_stmt(name: &str, value: IrExpr, span: Span) -> IrStmt {
    IrStmt {
        kind: IrStmtKind::Var {
            name: name.to_string(),
            ty: value.ty.clone(),
            init: Some(value),
        },
        span,
    }
}

fn expr_stmt(expr: IrExpr) -> IrStmt {
    let span = expr.span;
    IrStmt {
        kind: IrStmtKind::Expr(expr),
        span,
    }
}

fn assign(target: IrExpr, value: IrExpr) -> IrStmt {
    let (ty, span) = (target.ty.clone(), target.span);
    expr_stmt(IrExpr {
        kind: IrExprKind::Assign {
            op: AssignOp::Assign,
            target: Box::new(target),
            value: Box::new(value),
        },
        ty,
        span,
    })
}

/// `if cond { then }`, with no `else`.
fn if_stmt(defs: &TypeDefs, cond: IrExpr, then: Vec<IrStmt>, span: Span) -> IrStmt {
    let patterns = bool_patterns(&cond.ty, span);
    let tree = compile_match(defs, &cond.ty, &patterns);
    IrStmt {
        kind: IrStmtKind::Match {
            scrutinee: cond,
            actions: vec![
                IrStmt {
                    kind: IrStmtKind::Block(then),
                    span,
                },
                IrStmt {
                    kind: IrStmtKind::Block(Vec::new()),
                    span,
                },
            ],
            tree,
        },
        span,
    }
}
