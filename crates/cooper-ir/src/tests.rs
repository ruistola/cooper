use super::*;
use cooper_frontend::resolve::resolve_into;
use cooper_frontend::{lexer, parser, typecheck};

/// Run the frontend over a snippet and return its declarations, the resolved
/// globals, and the tables the checker hands off.
fn check(source: &str) -> (Vec<Stmt>, Globals, Typed) {
    let tokens = lexer::tokenize(source).expect("snippet lexes");
    let parsed = parser::parse(tokens);
    assert!(parsed.errors.is_empty(), "snippet parses: {:?}", parsed.errors);
    let (globals, diags) = resolve_into(Globals::default(), "main", &parsed.decls);
    assert!(diags.is_empty(), "snippet resolves: {diags:?}");
    let checked = typecheck::check(&parsed.decls, &globals, &Default::default());
    assert!(checked.diags.is_empty(), "snippet checks: {:?}", checked.diags);
    (parsed.decls, globals, checked)
}

/// The expression returned by the sole function's trailing `return`.
fn return_expr(decls: &[Stmt]) -> &Expr {
    let StmtKind::FuncDecl(func) = &decls[0].kind else {
        panic!("expected a function declaration");
    };
    for stmt in &func.body {
        if let StmtKind::Return(Some(expr)) = &stmt.kind {
            return expr;
        }
    }
    panic!("expected a return statement");
}

fn is_primitive(ty: &Type, name: &str) -> bool {
    matches!(ty, Type::Primitive(n) if n == name)
}

/// The switch case testing a given sum-type variant.
fn case_for<'a>(cases: &'a [Case], variant: &str) -> &'a Case {
    cases
        .iter()
        .find(|c| matches!(&c.test, Test::Variant(v) if v == variant))
        .expect("a case for the variant")
}

#[test]
fn lowers_a_typed_arithmetic_expression() {
    let (decls, globals, checked) = check("func add(a: i32, b: i32): i32 { return a + b }");
    let ir = lower_expr(return_expr(&decls), &globals, &checked).expect("lowers");

    assert!(is_primitive(&ir.ty, "i32"), "result type carried: {:?}", ir.ty);
    let IrExprKind::Binary { op, lhs, rhs } = &ir.kind else {
        panic!("expected a binary node, got {:?}", ir.kind);
    };
    assert_eq!(*op, BinaryOp::Add);
    assert!(matches!(&lhs.kind, IrExprKind::Var(n) if n == "a"));
    assert!(is_primitive(&lhs.ty, "i32"));
    assert!(matches!(&rhs.kind, IrExprKind::Var(n) if n == "b"));
    assert!(is_primitive(&rhs.ty, "i32"));
}

#[test]
fn grouping_is_collapsed_and_literals_keep_their_inferred_width() {
    let (decls, globals, checked) = check("func f(x: i64): i64 { return (x + 1) }");
    let ir = lower_expr(return_expr(&decls), &globals, &checked).expect("lowers");

    // The parenthesised group is gone; the binary is the root.
    let IrExprKind::Binary { rhs, .. } = &ir.kind else {
        panic!("expected a binary node, got {:?}", ir.kind);
    };
    // The bare literal `1` adopted the i64 width from `x`.
    assert!(matches!(&rhs.kind, IrExprKind::Int(1)));
    assert!(is_primitive(&rhs.ty, "i64"), "literal width: {:?}", rhs.ty);
}

#[test]
fn lowers_a_function_signature_and_a_conditional_body() {
    let (decls, globals, checked) = check(
        "func max(a: i32, b: i32): i32 {\n\
         \tif a > b then { return a } else { return b }\n\
         \treturn a\n\
         }",
    );
    let functions = lower_module("main", &decls, &globals, &checked).expect("module lowers");

    assert_eq!(functions.len(), 1);
    let max = &functions[0];
    assert!(matches!(&max.item, Callable::Func { name, .. } if name == "max"));
    assert!(max.receiver.is_none());
    assert_eq!(max.params.len(), 2);
    assert_eq!(max.params[0].name, "a");
    assert!(is_primitive(&max.params[0].ty, "i32"));
    assert!(is_primitive(&max.return_type, "i32"));

    // The body is an `if` statement (desugared to a boolean `match`) followed
    // by a trailing return. The match tests the condition and selects between a
    // `then` action and an `else` action.
    let IrStmtKind::Match {
        scrutinee,
        actions,
        tree,
    } = &max.body[0].kind
    else {
        panic!("expected a match, got {:?}", max.body[0].kind);
    };
    assert!(is_primitive(&scrutinee.ty, "bool"));
    assert_eq!(actions.len(), 2);
    assert!(matches!(actions[0].kind, IrStmtKind::Block(_)));
    assert!(matches!(actions[1].kind, IrStmtKind::Block(_)));
    // The tree switches on the boolean and is exhaustive (no default).
    let Decision::Switch { cases, default, .. } = tree else {
        panic!("expected a switch, got {tree:?}");
    };
    assert_eq!(cases.len(), 2);
    assert!(default.is_none());
    assert!(matches!(max.body[1].kind, IrStmtKind::Return(Some(_))));
}

#[test]
fn lowers_a_local_binding_taking_its_type_from_the_initializer() {
    let (decls, globals, checked) =
        check("func f(n: i32): i32 { x := n + 1\n\treturn x }");
    let functions = lower_module("main", &decls, &globals, &checked).expect("module lowers");

    // `x := n + 1` lowers to an expression statement holding the walrus binding,
    // carrying the i32 type flowing from the initializer.
    let IrStmtKind::Expr(expr) = &functions[0].body[0].kind else {
        panic!("expected an expression statement, got {:?}", functions[0].body[0].kind);
    };
    let IrExprKind::Let { name, value } = &expr.kind else {
        panic!("expected a walrus binding, got {:?}", expr.kind);
    };
    assert_eq!(name, "x");
    assert!(is_primitive(&value.ty, "i32"));
}

#[test]
fn numeric_literals_are_decoded_to_their_values() {
    // A hexadecimal integer with separators and a float both decode exactly.
    let (decls, globals, checked) =
        check("func f(): u16 { return 0xFF_FF }");
    let ir = lower_expr(return_expr(&decls), &globals, &checked).expect("lowers");
    assert!(matches!(ir.kind, IrExprKind::Int(0xFFFF)));
    assert!(is_primitive(&ir.ty, "u16"));

    let (decls, globals, checked) = check("func g(): f64 { return 1.5 }");
    let ir = lower_expr(return_expr(&decls), &globals, &checked).expect("lowers");
    let IrExprKind::Float(v) = ir.kind else {
        panic!("expected a float literal, got {:?}", ir.kind);
    };
    assert_eq!(v, 1.5);
    assert!(is_primitive(&ir.ty, "f64"));
}

#[test]
fn lowers_a_struct_literal_with_its_members_in_source_order() {
    let (decls, globals, checked) = check(
        "struct Point { x: i32, y: i32 }\n\
         func origin(): Point { return Point { x: 1, y: 2 } }",
    );
    // The function whose body returns the literal is the second declaration.
    let StmtKind::FuncDecl(func) = &decls[1].kind else {
        panic!("expected the origin function");
    };
    let StmtKind::Return(Some(expr)) = &func.body[0].kind else {
        panic!("expected a return");
    };
    let ir = lower_expr(expr, &globals, &checked).expect("lowers");

    let IrExprKind::StructLiteral { name, members } = &ir.kind else {
        panic!("expected a struct literal, got {:?}", ir.kind);
    };
    assert_eq!(name, "Point");
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].0, "x");
    assert!(is_primitive(&members[0].1.ty, "i32"));
    assert_eq!(members[1].0, "y");
}

#[test]
fn lowers_a_match_expression_binding_variant_payloads() {
    let (decls, globals, checked) = check(
        "union Shape { Circle(i32), Rect(i32, i32) }\n\
         func area(s: Shape): i32 {\n\
         \ta := match s with {\n\
         \t\tShape.Circle(r) => { r }\n\
         \t\tShape.Rect(w, h) => { w }\n\
         \t}\n\
         \treturn a\n\
         }",
    );
    // The match is the value of the `a := …` binding in the second declaration.
    let StmtKind::FuncDecl(func) = &decls[1].kind else {
        panic!("expected the area function");
    };
    let StmtKind::Expression(Expr { kind: ExprKind::Let { value, .. }, .. }) =
        &func.body[0].kind
    else {
        panic!("expected a walrus binding");
    };
    let ir = lower_expr(value, &globals, &checked).expect("lowers");

    let IrExprKind::Match {
        scrutinee,
        actions,
        tree,
    } = &ir.kind
    else {
        panic!("expected a match, got {:?}", ir.kind);
    };
    assert!(matches!(&scrutinee.kind, IrExprKind::Var(n) if n == "s"));
    assert!(is_primitive(&ir.ty, "i32"), "match result type: {:?}", ir.ty);
    assert_eq!(actions.len(), 2);

    // The tree switches on the sum type, exhaustively (no default), with a case
    // per variant whose leaf binds its payload slots by access.
    let Decision::Switch { cases, default, .. } = tree.as_ref() else {
        panic!("expected a switch, got {tree:?}");
    };
    assert!(default.is_none(), "all variants covered");
    assert_eq!(cases.len(), 2);

    let circle = case_for(cases, "Circle");
    let Decision::Leaf { bindings, action } = &circle.tree else {
        panic!("expected a leaf");
    };
    assert_eq!(*action, 0);
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].name, "r");
    assert!(is_primitive(&bindings[0].ty, "i32"));
    assert!(matches!(
        &bindings[0].access,
        Access::Payload { variant, index: 0, .. } if variant == "Circle"
    ));

    let rect = case_for(cases, "Rect");
    let Decision::Leaf { bindings, action } = &rect.tree else {
        panic!("expected a leaf");
    };
    assert_eq!(*action, 1);
    assert_eq!(bindings.len(), 2);
    assert_eq!(bindings[1].name, "h");
    assert!(matches!(
        &bindings[1].access,
        Access::Payload { variant, index: 1, .. } if variant == "Rect"
    ));
}

#[test]
fn generic_variant_binders_lower_with_instantiated_slot_types() {
    // A scrutinee of an instantiated generic sum type binds payload slots at
    // their substituted types, not the sum type's parameters.
    let (decls, globals, checked) = check(
        "union Maybe T { None, Some(T) }\n\
         func unwrap(m: Maybe i32): i32 {\n\
         \ta := match m with {\n\
         \t\tMaybe.Some(x) => { x }\n\
         \t\tMaybe.None => { 0 }\n\
         \t}\n\
         \treturn a\n\
         }",
    );
    let StmtKind::FuncDecl(func) = &decls[1].kind else {
        panic!("expected the unwrap function");
    };
    let StmtKind::Expression(Expr { kind: ExprKind::Let { value, .. }, .. }) =
        &func.body[0].kind
    else {
        panic!("expected a walrus binding");
    };
    let ir = lower_expr(value, &globals, &checked).expect("lowers");
    let IrExprKind::Match { tree, .. } = &ir.kind else {
        panic!("expected a match");
    };
    let Decision::Switch { cases, .. } = tree.as_ref() else {
        panic!("expected a switch");
    };
    let some = case_for(cases, "Some");
    let Decision::Leaf { bindings, .. } = &some.tree else {
        panic!("expected a leaf");
    };
    assert_eq!(bindings[0].name, "x");
    assert!(
        is_primitive(&bindings[0].ty, "i32"),
        "payload slot instantiated to i32, got {:?}",
        bindings[0].ty
    );
}

#[test]
fn lowers_a_tuple_match_into_a_nested_decision_tree() {
    // A tuple scrutinee is deconstructed into its components; a literal in the
    // first position becomes a switch on that component, and the irrefutable
    // catch-all supplies the default (binding both components by access).
    let (decls, globals, checked) = check(
        "func classify(p: (i32, i32)): i32 {\n\
         \treturn match p with {\n\
         \t\t(0, y) => { y }\n\
         \t\t(x, y) => { x }\n\
         \t}\n\
         }",
    );
    let ir = lower_expr(return_expr(&decls), &globals, &checked).expect("lowers");
    let IrExprKind::Match { actions, tree, .. } = &ir.kind else {
        panic!("expected a match, got {:?}", ir.kind);
    };
    assert_eq!(actions.len(), 2);

    // The root tuple is deconstructed: the switch tests the first component.
    let Decision::Switch {
        access,
        ty,
        cases,
        default,
    } = tree.as_ref()
    else {
        panic!("expected a switch, got {tree:?}");
    };
    assert!(matches!(access, Access::Elem { index: 0, .. }));
    assert!(is_primitive(ty, "i32"));
    assert_eq!(cases.len(), 1);
    assert_eq!(
        cases[0].test,
        Test::Int {
            value: 0,
            negative: false
        }
    );

    // Matching `0` leaves the first arm, binding `y` to the second component.
    let Decision::Leaf { bindings, action } = &cases[0].tree else {
        panic!("expected a leaf under the matched literal");
    };
    assert_eq!(*action, 0);
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].name, "y");
    assert!(matches!(&bindings[0].access, Access::Elem { index: 1, .. }));

    // Any other first component falls through to the catch-all, binding both.
    let Some(default) = default else {
        panic!("an integer switch needs a default");
    };
    let Decision::Leaf { bindings, action } = default.as_ref() else {
        panic!("expected a leaf default");
    };
    assert_eq!(*action, 1);
    assert_eq!(bindings.len(), 2);
    assert_eq!(bindings[0].name, "x");
    assert!(matches!(&bindings[0].access, Access::Elem { index: 0, .. }));
    assert_eq!(bindings[1].name, "y");
}

#[test]
fn lowers_variant_construction_and_payload_free_access() {
    let (decls, globals, checked) = check(
        "union Maybe T { None, Some(T) }\n\
         func some(): Maybe i32 { return Maybe.Some(5) }\n\
         func none(): Maybe i32 { return Maybe.None }",
    );
    let variant_return = |idx: usize| {
        let StmtKind::FuncDecl(func) = &decls[idx].kind else {
            panic!("expected a function at {idx}");
        };
        let StmtKind::Return(Some(expr)) = &func.body[0].kind else {
            panic!("expected a return");
        };
        lower_expr(expr, &globals, &checked).expect("lowers")
    };

    // `Maybe.Some(5)` is a payloaded construction carrying the instantiated type.
    let some = variant_return(1);
    let IrExprKind::Variant { variant, args } = &some.kind else {
        panic!("expected a variant, got {:?}", some.kind);
    };
    assert_eq!(variant, "Some");
    assert_eq!(args.len(), 1);
    assert!(is_primitive(&args[0].ty, "i32"));
    assert!(matches!(&some.ty, Type::Union { id, .. } if id.name == "Maybe"));

    // `Maybe.None` is a payload-free variant value, not a field access.
    let none = variant_return(2);
    let IrExprKind::Variant { variant, args } = &none.kind else {
        panic!("expected a variant, got {:?}", none.kind);
    };
    assert_eq!(variant, "None");
    assert!(args.is_empty());
}

#[test]
fn numeric_conversions_lower_to_a_convert_node() {
    let (decls, globals, checked) = check("func widen(x: i32): i64 { return i64(x) }");
    let ir = lower_expr(return_expr(&decls), &globals, &checked).expect("lowers");
    let IrExprKind::Convert(value) = &ir.kind else {
        panic!("expected a conversion, got {:?}", ir.kind);
    };
    assert!(is_primitive(&ir.ty, "i64"), "destination type: {:?}", ir.ty);
    assert!(is_primitive(&value.ty, "i32"), "source type: {:?}", value.ty);
    assert!(matches!(&value.kind, IrExprKind::Var(n) if n == "x"));
}

#[test]
fn lowers_array_iteration_to_a_foreach() {
    let (decls, globals, checked) = check(
        "func sum(xs: i32[]): i32 {\n\
         \ttotal := 0\n\
         \tfor x in xs do { total += x }\n\
         \treturn total\n\
         }",
    );
    let functions = lower_module("main", &decls, &globals, &checked).expect("module lowers");
    let IrStmtKind::ForEach {
        array, index, elem, body,
    } = &functions[0].body[1].kind
    else {
        panic!("expected an array loop, got {:?}", functions[0].body[1].kind);
    };
    assert!(matches!(&array.kind, IrExprKind::Var(n) if n == "xs"));
    assert!(index.is_none(), "single binding has no index");
    assert_eq!(elem.name, "x");
    assert!(is_primitive(&elem.ty, "i32"), "element type: {:?}", elem.ty);
    assert_eq!(body.len(), 1);
}

#[test]
fn lowers_indexed_array_iteration_with_an_index_binder() {
    let (decls, globals, checked) = check(
        "func sum(xs: i32[]): i32 {\n\
         \ttotal := 0\n\
         \tfor (i, x) in xs do { total += x }\n\
         \treturn total\n\
         }",
    );
    let functions = lower_module("main", &decls, &globals, &checked).expect("module lowers");
    let IrStmtKind::ForEach { index, elem, .. } = &functions[0].body[1].kind else {
        panic!("expected an array loop, got {:?}", functions[0].body[1].kind);
    };
    let index = index.as_ref().expect("an index binder");
    assert_eq!(index.name, "i");
    assert!(is_primitive(&index.ty, INDEX_INT), "index type: {:?}", index.ty);
    assert_eq!(elem.name, "x");
}

#[test]
fn lowers_array_index_read_to_an_intrinsic() {
    let (decls, globals, checked) = check("func first(xs: i32[]): i32 { return xs[0] }");
    let ir = lower_expr(return_expr(&decls), &globals, &checked).expect("lowers");
    let IrExprKind::Intrinsic { op, args } = &ir.kind else {
        panic!("expected an intrinsic, got {:?}", ir.kind);
    };
    assert_eq!(*op, Intrinsic::ArrayGet);
    assert_eq!(args.len(), 2);
    assert!(matches!(&args[0].kind, IrExprKind::Var(n) if n == "xs"));
}

#[test]
fn lowers_array_length_method_to_an_intrinsic() {
    let (decls, globals, checked) = check("func size(xs: i32[]): i64 { return xs.length() }");
    let ir = lower_expr(return_expr(&decls), &globals, &checked).expect("lowers");
    let IrExprKind::Intrinsic { op, args } = &ir.kind else {
        panic!("expected an intrinsic, got {:?}", ir.kind);
    };
    assert_eq!(*op, Intrinsic::ArrayLength);
    assert_eq!(args.len(), 1);
    assert!(matches!(&args[0].kind, IrExprKind::Var(n) if n == "xs"));
}

#[test]
fn lowers_a_range_for_loop_with_a_typed_counter() {
    let (decls, globals, checked) = check(
        "func count(): i32 {\n\
         \ttotal := 0\n\
         \tfor i in 0..10 do { total += i }\n\
         \treturn total\n\
         }",
    );
    let functions = lower_module("main", &decls, &globals, &checked).expect("module lowers");
    let IrStmtKind::ForRange {
        var, ty, inclusive, body, ..
    } = &functions[0].body[1].kind
    else {
        panic!("expected a range loop, got {:?}", functions[0].body[1].kind);
    };
    assert_eq!(var, "i");
    assert!(is_primitive(ty, "i32"), "counter type: {ty:?}");
    assert!(!inclusive);
    assert_eq!(body.len(), 1);
}

#[test]
fn module_qualified_reference_names_the_declaration() {
    // A dependency exports a function; the main module reaches it qualified as
    // `dep.helper(..)`. The module prefix carries no runtime value: the callee lowers
    // to a reference naming the function by its defining module and name.
    let dep_tokens = lexer::tokenize("func helper(): i32 { return 1 }").expect("dep lexes");
    let dep = parser::parse(dep_tokens);
    assert!(dep.errors.is_empty(), "dep parses: {:?}", dep.errors);
    let (dep_globals, dep_diags) = resolve_into(Globals::default(), "dep", &dep.decls);
    assert!(dep_diags.is_empty(), "dep resolves: {dep_diags:?}");

    let main_tokens =
        lexer::tokenize("func main(): i32 { return dep.helper() }").expect("main lexes");
    let main = parser::parse(main_tokens);
    assert!(main.errors.is_empty(), "main parses: {:?}", main.errors);
    let (globals, diags) = resolve_into(Globals::default(), "main", &main.decls);
    assert!(diags.is_empty(), "main resolves: {diags:?}");

    let modules = HashMap::from([("dep".to_string(), dep_globals)]);
    let checked = typecheck::check(&main.decls, &globals, &modules);
    assert!(checked.diags.is_empty(), "main checks: {:?}", checked.diags);

    let ir = lower_expr(return_expr(&main.decls), &globals, &checked).expect("lowers");
    let IrExprKind::Call { callee, args } = &ir.kind else {
        panic!("expected a call, got {:?}", ir.kind);
    };
    assert!(args.is_empty());
    assert!(
        matches!(
            &callee.kind,
            IrExprKind::FuncRef { item: Callable::Func { module, name }, type_args }
                if module == "dep" && name == "helper" && type_args.is_empty()
        ),
        "callee names dep.helper, got {:?}",
        callee.kind
    );
}

#[test]
fn lowers_tuple_destructuring_into_typed_bindings() {
    let (decls, globals, checked) = check(
        "func f(): i32 {\n\
         \tp := (1, 2)\n\
         \t(a, b) := p\n\
         \treturn a + b\n\
         }",
    );
    let StmtKind::FuncDecl(func) = &decls[0].kind else {
        panic!("expected a function");
    };
    let StmtKind::Expression(expr) = &func.body[1].kind else {
        panic!("expected the destructuring statement");
    };
    let ir = lower_expr(expr, &globals, &checked).expect("lowers");
    let IrExprKind::LetTuple { bindings, value } = &ir.kind else {
        panic!("expected a tuple destructuring, got {:?}", ir.kind);
    };
    assert_eq!(bindings.len(), 2);
    assert_eq!(bindings[0].name, "a");
    assert!(is_primitive(&bindings[0].ty, "i32"));
    assert_eq!(bindings[1].name, "b");
    assert!(matches!(&value.kind, IrExprKind::Var(n) if n == "p"));
}

/// Check, lower, and monomorphize a one-file program.
fn monomorphized(source: &str) -> Vec<Function> {
    let (decls, globals, checked) = check(source);
    let functions = lower_module("main", &decls, &globals, &checked).expect("program lowers");
    monomorphize(&functions).expect("program monomorphizes")
}

/// The instances of the function or method named `name`, by type arguments.
fn instances_of<'f>(functions: &'f [Function], name: &str) -> Vec<&'f Function> {
    functions
        .iter()
        .filter(|f| match &f.item {
            Callable::Func { name: n, .. } | Callable::Method { name: n, .. } => n == name,
            Callable::Closure { .. }
            | Callable::Extern { .. }
            | Callable::Formatter { .. }
            | Callable::Initializer { .. }
            | Callable::Specialized { .. } => false,
        })
        .collect()
}

/// Whether `ty` mentions a type parameter anywhere.
fn mentions_type_param(ty: &Type) -> bool {
    match ty {
        Type::TypeParam(_) => true,
        Type::Array(e) | Type::Pointer(e) => mentions_type_param(e),
        Type::Tuple(es) => es.iter().any(mentions_type_param),
        Type::Func {
            return_type,
            param_types,
        } => mentions_type_param(return_type) || param_types.iter().any(mentions_type_param),
        Type::Struct { type_args, .. } | Type::Union { type_args, .. } => {
            type_args.iter().any(mentions_type_param)
        }
        _ => false,
    }
}

#[test]
fn a_generic_call_lowers_to_a_reference_carrying_its_type_arguments() {
    let (decls, globals, checked) = check(
        "func id T (x: T): T { return x }\nfunc f(): i64 { return id(3) }",
    );
    let functions = lower_module("main", &decls, &globals, &checked).expect("module lowers");
    let f = &functions[1];
    let IrStmtKind::Return(Some(ret)) = &f.body[0].kind else {
        panic!("expected a return");
    };
    let IrExprKind::Call { callee, .. } = &ret.kind else {
        panic!("expected a call, got {:?}", ret.kind);
    };
    let IrExprKind::FuncRef { type_args, .. } = &callee.kind else {
        panic!("expected a function reference, got {:?}", callee.kind);
    };
    assert!(is_primitive(&type_args[0], "i64"), "inferred from the return type");
    assert!(!mentions_type_param(&callee.ty), "callee type is solved: {}", callee.ty);
}

#[test]
fn monomorphization_instantiates_each_distinct_use_once() {
    let functions = monomorphized(concat!(
        "func id T (x: T): T { return x }\n",
        "func f(): i32 { return id(id(1)) }\n",
        "func g(): string { return id(\"s\") }\n",
        "func unused T (x: T): T { return x }\n",
    ));
    let ids = instances_of(&functions, "id");
    assert_eq!(ids.len(), 2, "one instance per type argument, shared between calls");
    let args: Vec<String> = ids.iter().map(|f| f.type_args[0].to_string()).collect();
    assert_eq!(args, ["i32", "string"]);
    assert!(instances_of(&functions, "unused").is_empty(), "unreached templates are dropped");
    for id in ids {
        assert!(!mentions_type_param(&id.params[0].ty));
        assert!(!mentions_type_param(&id.return_type));
    }
}

#[test]
fn monomorphization_follows_generic_calls_through_generic_bodies() {
    // `twice` reaches `id` only through its own type parameter; instantiating `twice`
    // at `bool` makes that reference concrete.
    let functions = monomorphized(concat!(
        "func id T (x: T): T { return x }\n",
        "func twice U (x: U): U { return id(id(x)) }\n",
        "func f(): bool { return twice(true) }\n",
    ));
    let twice = instances_of(&functions, "twice");
    assert_eq!(twice.len(), 1);
    assert!(is_primitive(&twice[0].type_args[0], "bool"));
    let ids = instances_of(&functions, "id");
    assert_eq!(ids.len(), 1);
    assert!(is_primitive(&ids[0].type_args[0], "bool"));
}

#[test]
fn monomorphization_instantiates_methods_of_generic_structs() {
    let functions = monomorphized(concat!(
        "struct Box T { v: T }\n",
        "(b: Box T) func get(): T { return b.v }\n",
        "(b: Box T) func map U (f: func(T): U): Box U { return Box{v: f(b.v)} }\n",
        "func len(s: string): i32 { return 1 }\n",
        "func f(b: Box string): i32 { return b.map(len).get() }\n",
    ));
    let map = instances_of(&functions, "map");
    assert_eq!(map.len(), 1);
    // `map`'s own binder comes first, then the receiver's: U = i32, T = string.
    let args: Vec<String> = map[0].type_args.iter().map(Type::to_string).collect();
    assert_eq!(args, ["i32", "string"]);
    let get = instances_of(&functions, "get");
    assert_eq!(get.len(), 1);
    assert!(is_primitive(&get[0].type_args[0], "i32"));
    let receiver = get[0].receiver.as_ref().expect("a method has a receiver");
    assert_eq!(receiver.ty.to_string(), "Box i32");
}

#[test]
fn polymorphic_recursion_is_reported_as_unbounded() {
    let (decls, globals, checked) = check(concat!(
        "func grow T (x: T): i32 { return grow((x, x)) }\n",
        "func f(): i32 { return grow(1) }\n",
    ));
    let functions = lower_module("main", &decls, &globals, &checked).expect("module lowers");
    let result = monomorphize(&functions);
    assert!(
        matches!(&result, Err(MonoError::UnboundedInstantiation { item: Callable::Func { name, .. }, .. }) if name == "grow"),
        "got {result:?}"
    );
}

#[test]
fn a_negative_literal_lowers_to_a_typed_negation() {
    // The checker folds the sign into the literal for range checking; the literal
    // beneath still carries the type, so lowering finds it.
    let (decls, globals, checked) = check("func f(): i32 { let d = -1\n return d }");
    let functions = lower_module("main", &decls, &globals, &checked).expect("module lowers");
    let IrStmtKind::Var { init: Some(init), .. } = &functions[0].body[0].kind else {
        panic!("expected a variable");
    };
    let IrExprKind::Unary { operand, .. } = &init.kind else {
        panic!("expected a negation, got {:?}", init.kind);
    };
    assert!(matches!(operand.kind, IrExprKind::Int(1)));
    assert!(is_primitive(&operand.ty, "i32"));
}

// --- escape analysis ---

/// What escape analysis decides for each function of a program, by function name. `main` is the root.
fn escapes_of(source: &str) -> std::collections::HashMap<String, Escapes> {
    let (decls, globals, checked) = check(source);
    let functions = lower_module("main", &decls, &globals, &checked).expect("program lowers");
    let roots: Vec<Callable> = functions.iter().map(|f| f.item.clone()).filter(|i| !matches!(i, Callable::Closure { .. })).collect();
    let functions = monomorphize_from(&functions, &roots).expect("program monomorphizes");
    let mut functions = specialize::specialize(functions, &roots);
    escape::analyze(&mut functions, &Default::default());
    functions
        .into_iter()
        .map(|f| {
            let name = match &f.item {
                Callable::Func { name, .. } | Callable::Method { name, .. } => name.clone(),
                Callable::Closure { index, .. } => format!("closure{index}"),
                _ => "other".to_string(),
            };
            (name, f.escapes)
        })
        .collect()
}

/// The variables a function of a program keeps on the heap, in name order.
fn heap(source: &str, function: &str) -> Vec<String> {
    let escapes = escapes_of(source).remove(function).unwrap_or_else(|| panic!("no function {function}"));
    let mut heap: Vec<String> = escapes.heap_locals.into_iter().collect();
    heap.sort();
    heap
}

const POINT: &str = "struct Point { x: i32 }\n(p: Point^) func bump() { p.x += 1 }\nfunc read(p: Point^): i32 { return p.x }\nfunc keep(p: Point^): Point^ { return p }\n";

#[test]
fn an_address_used_only_for_a_call_that_keeps_nothing_stays_in_the_frame() {
    let source = format!("{POINT}func main() {{ let a: Point\n a.bump()\n b := &a\n read(b) }}");
    assert!(heap(&source, "main").is_empty());
}

/// Where the escape analysis puts the storage `storage` of a function of a program on the local stack, if it does.
fn placement(source: &str, function: &str, storage: Storage) -> Option<Placement> {
    escapes_of(source).remove(function).unwrap_or_else(|| panic!("no function {function}")).placements.get(&storage).copied()
}

#[test]
fn what_a_known_function_value_is_passed_escapes_only_if_its_body_lets_it() {
    // `each` is compiled for the literal, so its call of `f` is a call of the literal.
    let source = format!(
        "{POINT}func each(ps: Point^[], f: func(Point^)) {{ for p in ps do f(p) }}\n\
         func main() {{ let a: Point\n each([&a], func(p: Point^) {{ p.bump() }}) }}"
    );
    assert!(heap(&source, "main").is_empty());
    // A generic nested function lets escape what it captures in each of its instances.
    let generic = format!("{POINT}let kept: Point^\nfunc f() {{ let a: Point\n func keep T (v: T): T {{ kept = &a\n return v }}\n keep(1) }}\nfunc main() {{ f() }}");
    assert_eq!(heap(&generic, "f"), ["a"]);
}

#[test]
fn an_address_that_is_stored_or_returned_through_a_callee_escapes() {
    // A callee that returns its parameter returns the caller's variable too, which goes where the caller asks.
    let through = format!("{POINT}func f(): Point^ {{ let a: Point\n return keep(&a) }}\nfunc main() {{ f() }}");
    assert!(heap(&through, "f").is_empty());
    assert_eq!(placement(&through, "f", Storage::Local("a".to_string())), Some(Placement::Result));
    let stored = format!("{POINT}struct Holder {{ p: Point^ }}\nfunc f(h: Holder^) {{ let a: Point\n h.p = &a }}\nfunc main() {{ f(nil) }}");
    assert_eq!(heap(&stored, "f"), ["a"]);
}

#[test]
fn a_variable_that_is_only_returned_is_built_in_storage_its_caller_provides() {
    let source = format!(
        "{POINT}let kept: Point^\nfunc make(): Point^ {{ let a: Point\n return &a }}\nfunc wrap(): Point^ {{ return make() }}\n\
         func main() {{ read(wrap())\n kept = make() }}"
    );
    let found = escapes_of(&source);
    let site = |name: &str| found[name].destination.as_ref().map(|d| d.site.clone());
    assert_eq!(site("make"), Some(Site::Local("a".to_string())));
    assert!(found["make"].heap_locals.is_empty());
    // `wrap` passes its destination on to `make`.
    assert!(matches!(site("wrap"), Some(Site::Call(_))));
    // The result of `wrap` stays in `main`'s frame; the one of `make` it keeps does not.
    assert_eq!(found["main"].stack_results.len(), 1);
}

#[test]
fn what_a_callee_stores_in_storage_it_returns_escapes_with_that_storage() {
    let source = format!(
        "{POINT}struct Box {{ p: Point^ }}\nlet kept: Point^\nfunc wrap(p: Point^): Box^ {{ let b: Box\n b.p = p\n return &b }}\n\
         func main() {{ let a: Point\n w := wrap(&a)\n kept = w.p }}"
    );
    assert_eq!(heap(&source, "main"), ["a"]);
}

#[test]
fn a_callee_that_keeps_its_parameter_makes_the_argument_escape() {
    let source = "struct Point { x: i32 }\nstruct Box { p: Point^ }\nfunc stash(b: Box^, p: Point^) { b.p = p }\nfunc f(b: Box^) { let a: Point\n stash(b, &a) }\nfunc main() { f(nil) }";
    assert_eq!(heap(source, "f"), ["a"]);
}

#[test]
fn a_callee_that_keeps_only_what_its_parameter_points_to_makes_only_that_escape() {
    let source = "struct Node { next: Node^ }\nlet kept: Node^\nfunc keepNext(n: Node^) { kept = n.next }\n\
        func main() { let inner: Node\n let outer: Node\n outer.next = &inner\n keepNext(&outer) }";
    assert_eq!(heap(source, "main"), ["inner"]);
}

#[test]
fn variables_of_one_name_are_decided_apart() {
    let source = "func main() { let kept: i32^\n for i in 0..3 do { a := i\n kept = &a }\n for i in 0..3 do { a := i\n b := &a } }";
    assert_eq!(heap(source, "main"), ["a"]);
}

#[test]
fn a_closure_that_is_only_called_keeps_its_environment_and_variables_in_the_frame() {
    let local = "func main() { n := 0\n add := func() { n += 1 }\n add()\n add() }";
    let found = escapes_of(local);
    assert!(found["main"].heap_locals.is_empty());
    assert_eq!(found["main"].stack_envs.len(), 1);
    // A returned closure's environment and variables go where the caller asks.
    let returned = "func make(): func(): i32 { n := 0\n return func(): i32 { n += 1\n return n } }\nfunc main() { make() }";
    assert!(heap(returned, "make").is_empty());
    assert!(escapes_of(returned)["make"].stack_envs.is_empty());
    assert_eq!(placement(returned, "make", Storage::Local("n".to_string())), Some(Placement::Result));
}

#[test]
fn a_closure_made_in_a_loop_and_kept_outside_it_escapes() {
    let source = "func main() { let last: func(): i32\n for i in 0..3 do { n := i\n last = func(): i32 { n += 1\n return n } }\n last() }";
    assert_eq!(heap(source, "main"), ["n"]);
    let inside = "func main() { for i in 0..3 do { n := i\n f := func(): i32 { n += 1\n return n }\n f() } }";
    assert!(heap(inside, "main").is_empty());
}

#[test]
fn a_closure_holds_a_copy_of_a_variable_nothing_writes() {
    let kept = "let fs: (func(): i32)[]\nfunc main() { for i in 0..3 do fs.push(func(): i32 { return i }) }";
    assert!(heap(kept, "main").is_empty());
    // A write anywhere, in a closure that captures the variable or through a pointer, shares it.
    let written = "let fs: (func(): i32)[]\nfunc main() { for i in 0..3 do { n := i\n fs.push(func(): i32 { return n })\n fs.push(func(): i32 { n += 1\n return n }) } }";
    assert_eq!(heap(written, "main"), ["n"]);
    let pointed = "let fs: (func(): i32)[]\nfunc main() { n := 1\n p := &n\n fs.push(func(): i32 { return n })\n p^ = 2 }";
    assert_eq!(heap(pointed, "main"), ["n"]);
}

#[test]
fn a_slice_of_a_static_array_follows_the_same_rules() {
    let stored = "let kept: i32[]\nfunc f() { let a: i32[3]\n kept = a[..] }\nfunc main() { f() }";
    assert_eq!(heap(stored, "f"), ["a"]);
    let local = "func main() { let a: i32[3]\n s := a[..]\n s[0] = 1 }";
    assert!(heap(local, "main").is_empty());
}

#[test]
fn array_literals_and_their_elements_stay_in_the_frame_until_they_are_kept() {
    let local = "func main() { a := 1\n xs := [&a, nil]\n p := xs[0]\n xs[1] = nil }";
    let found = escapes_of(local);
    assert!(found["main"].heap_locals.is_empty());
    assert_eq!(found["main"].stack_arrays.len(), 1);
    let returned = "func f(): (i32^)[] { a := 1\n return [&a] }\nfunc main() { f() }";
    assert!(escapes_of(returned)["f"].stack_arrays.is_empty());
    assert_eq!(placement(returned, "f", Storage::Local("a".to_string())), Some(Placement::Result));
}

#[test]
fn a_loop_frees_what_its_passes_make_unless_an_array_grows_across_them() {
    let pass = "func main() { total := 0\n for i in 0..3 do { s := \"{i}\"\n total += s.length() } }";
    let found = escapes_of(pass).remove("main").expect("main");
    assert_eq!(found.resets.len(), 1);
    assert_eq!(found.placements.values().collect::<Vec<_>>(), [&Placement::Local]);
    // The array's growth stays on the local stack across passes, which then free nothing. A
    // growth outside the loop does not change that.
    let grown = "func main() { let xs: i64[]\n xs.reserve(2)\n for i in 0..3 do xs.push(i)\n xs.length() }";
    let found = escapes_of(grown).remove("main").expect("main");
    assert!(found.resets.is_empty());
    assert_eq!(found.placements.values().collect::<Vec<_>>(), [&Placement::Local, &Placement::Local]);
    // When passes free what they make, the growth that outlives them goes to the heap.
    let both = "func main() { let xs: i64[]\n for i in 0..3 do { s := \"{i}\"\n xs.push(s.length()) }\n xs.length() }";
    let found = escapes_of(both).remove("main").expect("main");
    assert_eq!(found.resets.len(), 1);
    assert_eq!(found.placements.len(), 1);
}

#[test]
fn a_value_stored_into_an_array_escapes_only_with_the_array() {
    let local = format!("{POINT}func main() {{ let a: Point\n let b: Point\n let ps: Point^[]\n ps.push(&a)\n ps[0] = &b\n read(ps[0]) }}");
    assert!(heap(&local, "main").is_empty());
    // Storage the analysis does not follow (a global's, here through a variable and a call's
    // result) keeps what is stored in it.
    let global = format!(
        "{POINT}let kept: Point^[]\nfunc all(): Point^[] {{ return kept }}\n\
        func main() {{ let a: Point\n let b: Point\n mine := [&b]\n xs := if kept.length() > 0 then kept else mine\n xs[0] = &a\n all()[0] = &b }}"
    );
    assert_eq!(heap(&global, "main"), ["a", "b"]);
    let captured = format!(
        "{POINT}let kept: Point^[]\n\
        func main() {{ let a: Point\n let arr: Point^[1]\n kept = arr[..]\n slice := func(): Point^[] {{ return arr[..] }}\n slice()[0] = &a }}"
    );
    assert_eq!(heap(&captured, "main"), ["a", "arr"]);
}

#[test]
fn what_a_loop_appends_to_an_array_outside_it_stays_on_the_local_stack() {
    let appended = "func main() { let xs: string[]\n for i in 0..3 do xs.push(\"{i}\")\n xs.length() }";
    let found = escapes_of(appended).remove("main").expect("main");
    assert!(found.resets.is_empty());
    assert_eq!(found.placements.values().collect::<Vec<_>>(), [&Placement::Local, &Placement::Local]);
    // Made before it is appended, it may not be appended at all, and would pile up.
    let bound = "func main() { let xs: string[]\n for i in 0..3 do { s := \"{i}\"\n if i > 1 then xs.push(s) }\n xs.length() }";
    let found = escapes_of(bound).remove("main").expect("main");
    assert_eq!(found.placements.len(), 1);
}

// --- allocation report ---

/// The allocation report of a one-file program, each site as `line:column: message`.
fn report(source: &str) -> Vec<String> {
    let project = stdlib::with_source_modules(&cooper_frontend::Project::snippet(source));
    let checked = cooper_frontend::check_project(&project).expect("program checks");
    let program = lower_program(&checked).expect("program lowers");
    allocations(&program, &project)
        .into_iter()
        .filter(|a| a.file == "main")
        .map(|a| format!("{}:{}: {}", a.line, a.column, a.message))
        .collect()
}

#[test]
fn the_allocation_report_lists_each_heap_allocation_with_its_reason() {
    let source = "\
use { std.io }
struct Point { x: i32, y: i32 }
let keep: Point^
(p: Point) func norm(): i32 { return p.x * p.x + p.y * p.y }
func origin(): Point^ {
    p := Point{x: 0, y: 0}
    return &p
}
func remember(p: Point^) { keep = p }
func counter(): func(): i32 {
    n := 0
    return func(): i32 { n += 1; return n }
}
let names: string[]
func main() {
    a := Point{x: 1, y: 2}
    remember(&a)
    f := a.norm
    let xs: i32[]
    xs.push(f())
    words := [\"a\", \"b\"]
    io.println(\"{origin().x} {words[0]} {counter()()}\")
    keep = origin()
    make := origin
    let last: string
    for i in 0..3 do last = \"{i}\"
    io.println(last)
    names.push(words[1])
}";
    assert_eq!(
        report(source),
        [
            "16:5: `a` is on the heap: `&a` is passed to `remember` at 17:5, where `p` is stored in a module-level variable at 9:28",
            "18:10: binding `Point.norm` to a value copies the receiver to the heap",
            "23:12: the result of `origin` is on the heap: it is stored in a module-level variable at 23:5",
            "24:13: a call of `origin` through a function value allocates its result on the heap",
            "26:29: conversion to `string` allocates the text: it is made in a pass of the loop at 26:5 and outlives it",
            "28:5: `push` allocates when the array grows: it is stored in a module-level variable at 28:5",
        ]
    );
}

#[test]
fn the_allocation_report_names_the_variable_outside_a_loop_and_tells_apart_variables_of_one_name() {
    let source = "\
struct Node { next: Node^ }
func main() {
    let head: Node^
    for i in 0..3 do {
        n := Node{next: head}
        head = &n
    }
    for i in 0..3 do {
        n := Node{next: nil}
    }
}";
    assert_eq!(
        report(source),
        ["5:9: `n` is on the heap: `&n` can be reached from `head`, which is declared outside the loop that makes it"]
    );
}

/// The broken `#local` and `#noalloc` directives of a one-file program, as
/// `line:column: message` at each directive.
fn broken(source: &str) -> Vec<String> {
    let project = stdlib::with_source_modules(&cooper_frontend::Project::snippet(source));
    let checked = cooper_frontend::check_project(&project).expect("program checks");
    let program = lower_program(&checked).expect("program lowers");
    contracts(&program, &checked, &project)
        .into_iter()
        .map(|d| {
            let (line, column) = cooper_frontend::diag::line_col(source, d.span.start);
            format!("{line}:{column}: {}", d.message)
        })
        .collect()
}

#[test]
fn local_and_noalloc_directives_hold_or_give_the_first_reason_they_do_not() {
    let source = "\
use { std.io }
let kept: i32^
let held: func(i32): i32
func keep(p: i32^) { kept = p }
func sum(xs: i32[]): i32 {
    total := 0
    for x in xs do total += x
    return total
}
#noalloc
func total(xs: i32[]): i32 { return sum(xs) }
func grow(xs: i32[]^) { xs.push(0) }
#noalloc
func refill(xs: i32[]^) { grow(xs) }
#noalloc
func apply(f: func(i32): i32): i32 { return f(1) }
func main() {
    #local a := 1
    #local b := 2
    keep(&b)
    n := 3
    #local f := func(x: i32): i32 { return x + a }
    #local g := func(x: i32): i32 { return x + n }
    held = g
    #local xs := [1, 2]
    #local ys := [3, 4]
    keep(&ys[0])
    refill(&xs)
    io.println(\"{total(xs)} {apply(f)} {apply(held)} {increment(1)}\")
}
#noalloc
func increment(n: i32): i32 {
    add := func(x: i32): i32 { return x + n }
    return add(n)
}";
    // `apply` breaks its directive through `held` alone: the copy compiled for `f` calls the literal, which does
    // not allocate. `increment` calls its literal through the variable.
    assert_eq!(
        broken(source),
        [
            "13:1: `refill` allocates: it calls `grow` (14:27), where `push` allocates when the array grows: it is stored through a pointer at 12:25 (12:25)",
            "15:1: `apply` allocates: it calls a function value (16:45), which may allocate",
            "19:5: `b` is on the heap: `&b` is passed to `keep` at 20:5, where `p` is stored in a module-level variable at 4:22",
            "23:5: the function literal's environment is on the heap: it is stored in a module-level variable at 24:5",
            "26:5: the array literal is on the heap: it is passed to `keep` at 27:5, where `p` is stored in a module-level variable at 4:22",
        ]
    );
}
