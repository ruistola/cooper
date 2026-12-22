use cooper_frontend::ast::{ExprKind, Stmt, StmtKind};
use cooper_frontend::{lexer, parser};

/// Lex and parse `src` (without resolution), asserting it produces no diagnostics,
/// and return the module.
fn ok(src: &str) -> Vec<Stmt> {
    let tokens = lexer::tokenize(src).expect("lexing succeeds");
    let result = parser::parse(tokens);
    assert!(
        result.errors.is_empty(),
        "expected no errors, got: {:?}",
        result.errors.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
    result.decls
}

/// Lex and parse `src`, asserting at least one diagnostic mentions `needle`.
fn err(src: &str, needle: &str) {
    let tokens = lexer::tokenize(src).expect("lexing succeeds");
    let result = parser::parse(tokens);
    assert!(
        result.errors.iter().any(|d| d.message.contains(needle)),
        "expected an error containing {needle:?}, got: {:?}",
        result.errors.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
}

#[test]
fn parses_free_function() {
    let m = ok("func add(x: i32, y: i32): i32 {\n  return x + y\n}");
    assert_eq!(m.len(), 1);
    assert!(matches!(&m[0].kind, StmtKind::FuncDecl(f) if f.name == "add" && f.params.len() == 2));
}

#[test]
fn parses_method_declaration() {
    let m = ok("(p: Point) func norm(): i32 {\n  return p.x\n}");
    assert!(matches!(&m[0].kind, StmtKind::FuncDecl(f) if f.receiver.is_some()));
}

#[test]
fn parses_if_expression() {
    let m = ok("func f(b: bool): i32 {\n  x := if b then 1 else 2\n  return x\n}");
    assert_eq!(m.len(), 1);
}

#[test]
fn parses_if_expression_with_block_branches() {
    ok("func f(b: bool): i32 {\n  x := if b then {\n    y := 1\n    y\n  } else {\n    2\n  }\n  return x\n}");
}

#[test]
fn parses_value_block_with_statements() {
    ok("func f(): i32 {\n  x := {\n    y := 1\n    y\n  }\n  return x\n}");
}

#[test]
fn parses_union_and_match_expression_with_braced_arms() {
    ok("enum Shape {\n  Circle(i32),\n  Rect(i32, i32),\n}\nfunc area(s: Shape): i32 {\n  a := match s with {\n    Shape.Circle(r) => { r }\n    Shape.Rect(w, h) => { w }\n  }\n  return a\n}");
}

#[test]
fn parses_generics_and_tuples() {
    let m = ok("struct Pair K V {\n  key: K,\n  val: V,\n}");
    assert!(matches!(&m[0].kind, StmtKind::StructDecl { type_params, .. } if type_params.len() == 2));
}

#[test]
fn missing_terminator_is_reported_not_panicked() {
    // `y := 1 y` lacks a separator between the two expressions.
    err("func f(): i32 {\n  x := { y := 1 y }\n  return x\n}", "terminator");
}

#[test]
fn recovers_and_reports_multiple_errors() {
    // Two separate malformed declarations (missing binding name); recovery should
    // surface both and still recover the well-formed third.
    let tokens = lexer::tokenize("let = 1\nlet = 2\nlet z = 3\n").expect("lexing succeeds");
    let result = parser::parse(tokens);
    assert!(
        result.errors.len() >= 2,
        "expected multiple errors, got {}: {:?}",
        result.errors.len(),
        result.errors.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
    // Recovery still recovered the well-formed final declaration.
    assert!(result
        .decls
        .iter()
        .any(|s| matches!(&s.kind, StmtKind::VarDecl { name, .. } if name == "z")));
}

#[test]
fn rejects_bare_top_level_expression() {
    // A file's top level admits only declarations; a bare expression is rejected.
    err("2 + 2\n", "top-level declaration");
}

/// Parse a use block and return its flattened bindings.
fn uses(src: &str) -> Vec<cooper_frontend::ast::UseSpec> {
    let tokens = lexer::tokenize(src).expect("lexing succeeds");
    let result = parser::parse(tokens);
    assert!(
        result.errors.is_empty(),
        "expected no errors, got: {:?}",
        result.errors.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
    result.uses
}

#[test]
fn parses_use_paths_and_aliases() {
    // `as` renames the local name; a bare path defaults its local name to the final
    // segment.
    let specs = uses(
        "use {\n  std.io,\n  http as web,\n  std.strings as text,\n}\n",
    );
    let bindings: Vec<(Vec<&str>, &str)> = specs
        .iter()
        .map(|s| {
            (
                s.path.iter().map(String::as_str).collect::<Vec<_>>(),
                s.local_name(),
            )
        })
        .collect();
    assert_eq!(
        bindings,
        vec![
            (vec!["std", "io"], "io"),
            (vec!["http"], "web"),
            (vec!["std", "strings"], "text"),
        ]
    );
}

#[test]
fn use_after_declaration_is_rejected() {
    err(
        "func f() {}\nuse {\n  std.io,\n}\n",
        "use declarations must appear at the top of the file",
    );
}

#[test]
fn walrus_binds_identifier() {
    let m = ok("func f() {\n  x := 41 + 1\n}");
    let StmtKind::FuncDecl(f) = &m[0].kind else {
        panic!("expected a function declaration");
    };
    assert!(matches!(
        &f.body[0].kind,
        StmtKind::Expression(e) if matches!(&e.kind, ExprKind::Let { name, .. } if name == "x")
    ));
}

/// The statements of a single function `f`, for inspecting loop bodies.
fn body_of(src: &str) -> Vec<Stmt> {
    let m = ok(src);
    let StmtKind::FuncDecl(f) = &m[0].kind else {
        panic!("expected a function declaration");
    };
    f.body.clone()
}

#[test]
fn parses_range_for_with_tuple_and_single_bindings() {
    let body = body_of("func f() {\n  for i in 0..10 do {}\n  for (idx, val) in xs do {}\n}");
    assert!(matches!(
        &body[0].kind,
        StmtKind::ForIn { bindings, iterable, .. }
            if bindings == &["i"] && matches!(&iterable.kind, ExprKind::Range { inclusive: false, .. })
    ));
    assert!(matches!(
        &body[1].kind,
        StmtKind::ForIn { bindings, .. } if bindings == &["idx", "val"]
    ));
}

#[test]
fn inclusive_range_sets_the_inclusive_flag() {
    let body = body_of("func f() {\n  for i in 0..=10 do {}\n}");
    assert!(matches!(
        &body[0].kind,
        StmtKind::ForIn { iterable, .. }
            if matches!(&iterable.kind, ExprKind::Range { inclusive: true, .. })
    ));
}

#[test]
fn parses_all_four_conditional_loops() {
    let body = body_of(
        "func f() {\n  while a do {}\n  until b repeat {}\n  do {} while c\n  repeat {} until d\n}",
    );
    let flags: Vec<(bool, bool)> = body
        .iter()
        .map(|s| match &s.kind {
            StmtKind::While { post_test, until, .. } => (*post_test, *until),
            other => panic!("expected a while-family loop, got {other:?}"),
        })
        .collect();
    assert_eq!(flags, vec![(false, false), (false, true), (true, false), (true, true)]);
}

#[test]
fn parses_break_and_continue_and_single_statement_body() {
    let body = body_of("func f() {\n  while a do break\n  while a do continue\n}");
    let StmtKind::While { body: first, .. } = &body[0].kind else {
        panic!("expected a while loop");
    };
    assert!(matches!(first[0].kind, StmtKind::Break));
    let StmtKind::While { body: second, .. } = &body[1].kind else {
        panic!("expected a while loop");
    };
    assert!(matches!(second[0].kind, StmtKind::Continue));
}

#[test]
fn header_expressions_span_multiple_lines() {
    // A condition or iterable may wrap across lines, and its delimiter keyword may
    // sit on a later line, because newlines are insignificant inside a header.
    ok("func f() {\n  while a\n    and b\n  do total += 1\n  for i in\n    0..10\n  do total += i\n}");
}

#[test]
fn malformed_variant_payload_recovers_without_hanging() {
    // A sum-type payload must be parenthesised (`Some(T)`); the juxtaposition
    // `Some T` is rejected. Recovery must terminate: the stray closing brace that
    // ends the declaration cannot begin a top-level declaration, so the parser has
    // to consume it rather than retry it forever.
    err("enum Maybe T { Some T, None }", "expected");
}

#[test]
fn parses_an_array_literal_across_lines_with_a_trailing_comma() {
    let m = ok("func f() {\n  let xs: i32[] = [\n    1,\n    2,\n  ]\n  let e: i32[] = []\n}");
    let StmtKind::FuncDecl(f) = &m[0].kind else { panic!("expected a function") };
    let lens: Vec<usize> = f
        .body
        .iter()
        .map(|s| match &s.kind {
            StmtKind::VarDecl { init: Some(init), .. } => match &init.kind {
                ExprKind::Array(elems) => elems.len(),
                other => panic!("expected an array literal, got {other:?}"),
            },
            other => panic!("expected a variable declaration, got {other:?}"),
        })
        .collect();
    assert_eq!(lens, [2, 0]);
}

#[test]
fn a_post_test_loop_may_have_a_single_statement_body() {
    // The closing `while`/`until` ends the body statement, as `else` ends a `then`
    // branch; nesting the two still pairs each keyword with its own construct.
    ok("func f() {\n  do n += 1 while n < 3\n  repeat n -= 1 until n == 0\n  do if a then b() else c() while d\n}");
}

#[test]
fn a_match_arm_ends_at_a_newline_before_a_negative_pattern() {
    let m = ok("func f(n: i32): i32 {\n  return match n with {\n    1 => 10\n    -1 => 20\n    _ => 0\n  }\n}");
    let StmtKind::FuncDecl(f) = &m[0].kind else { panic!("expected a function") };
    let StmtKind::Return(Some(ret)) = &f.body[0].kind else { panic!("expected a return") };
    let ExprKind::Match { arms, .. } = &ret.kind else { panic!("expected a match") };
    assert_eq!(arms.len(), 3, "`10` and `-1` are separate arms, not `10 - 1`");
}

#[test]
fn a_line_may_begin_with_negation() {
    let m = ok("func f() {\n  x := ready\n  !x\n}");
    let StmtKind::FuncDecl(f) = &m[0].kind else { panic!("expected a function") };
    assert_eq!(f.body.len(), 2);
}

#[test]
fn parses_slices_with_either_bound_optional() {
    let m = ok("func f() {\n  a := xs[1..3]\n  b := xs[2..]\n  c := xs[..n]\n  d := xs[..]\n  e := xs[0..=k]\n  g := xs[i]\n}");
    let StmtKind::FuncDecl(f) = &m[0].kind else { panic!("expected a function") };
    let shapes: Vec<(bool, bool, bool)> = f
        .body
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Expression(e) => match &e.kind {
                ExprKind::Let { value, .. } => match &value.kind {
                    ExprKind::Slice { start, end, inclusive, .. } => {
                        Some((start.is_some(), end.is_some(), *inclusive))
                    }
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        shapes,
        [(true, true, false), (true, false, false), (false, true, false), (false, false, false), (true, true, true)]
    );
}

#[test]
fn an_inclusive_slice_needs_an_end() {
    err("func f() {\n  a := xs[1..=]\n}", "an inclusive slice `..=` needs an end bound");
}

#[test]
fn a_line_starting_with_a_sign_begins_a_new_statement() {
    // `1` can end a statement and `-` can begin one, so the newline between them
    // separates two statements; a trailing operator continues the expression instead.
    let m = ok("func f() {\n  a := 1\n  -2\n  b := 1 -\n    2\n  c := (1\n    - 2)\n}");
    let StmtKind::FuncDecl(f) = &m[0].kind else { panic!("expected a function") };
    assert_eq!(f.body.len(), 4, "a := 1; -2; b := 1 - 2; c := (1 - 2)");
}

#[test]
fn local_and_noalloc_directives_prefix_what_they_assert_of() {
    let src = "# Does nothing.\n#noalloc\nfunc f() {\n  #local xs := [1]\n  #local\n  let y: i32 = 0\n}";
    let (tokens, docs) = lexer::tokenize_with_docs(src).expect("lexing succeeds");
    let result = parser::parse_with_docs(tokens, docs);
    assert!(result.errors.is_empty());
    // The doc comment above the directive documents the function.
    assert_eq!(result.docs.get(&result.decls[0].span.start).map(String::as_str), Some("Does nothing."));
    assert_eq!(result.contracts.noalloc.len(), 1);
    let inits: Vec<bool> = result.contracts.local.iter().map(|c| c.init.is_some()).collect();
    assert_eq!(inits, [true, false]);
    err("#noalloc\nstruct T { n: i32 }", "`#noalloc` goes before a module-level function");
    err("func f() {\n  #noalloc\n  func g() {}\n}", "`#noalloc` goes before a module-level function");
    err("#local\nlet x: i32 = 0", "`#local` goes before the declaration of a local variable");
    err("func f() {\n  #local\n  return\n}", "`#local` goes before the declaration of a local variable");
    err("func f() {\n  #private\n  x := 1\n}", "`#private` applies to the whole file");
}

#[test]
fn deprecated_directive_takes_an_optional_message() {
    let src = "# Does nothing.\n#deprecated(\"use g\")\nfunc f() {}\n#deprecated\nstruct T { n: i32 }";
    let (tokens, docs) = lexer::tokenize_with_docs(src).expect("lexing succeeds");
    let result = parser::parse_with_docs(tokens, docs);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let messages: Vec<Option<&str>> = result.contracts.deprecated.iter().map(|d| d.message.as_deref()).collect();
    assert_eq!(messages, [Some("use g"), None]);
    assert_eq!(result.docs.get(&result.decls[0].span.start).map(String::as_str), Some("Does nothing."));
    err("func f() {\n  #deprecated\n  x := 1\n}", "`#deprecated` goes before a module-level declaration");
    err("#noalloc(\"why\")\nfunc f() {}", "`#noalloc` takes no argument");
    err("#deprecated(\"use {g}\")\nfunc f() {}", "a directive's argument is a string without holes");
}

#[test]
fn test_directive_marks_a_function_without_parameters_or_result() {
    let src = "# Comments may open a file.\n\n#private\n#testOnly\nuse { std.testing }\n#test\nfunc adds() {}\nfunc helper() {}";
    let (tokens, docs) = lexer::tokenize_with_docs(src).expect("lexing succeeds");
    let result = parser::parse_with_docs(tokens, docs);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.directives.private && result.directives.test_only && !result.directives.test_access);
    assert_eq!(result.contracts.tests, [result.decls[0].span]);
    err("#test\nfunc f(n: i32) {}", "a test takes no parameters, has no type parameters, and returns nothing");
    err("#test\n(p: P) func f() {}", "`#test` goes before a module-level function");
    err("func f() {}\n#testOnly\nfunc g() {}", "`#testOnly` applies to the whole file");
}
