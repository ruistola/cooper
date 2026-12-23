//! Projects and modules: multi-file namespaces, `use` bindings, and qualified access.

/// A module spanning several source files unites their top-level declarations into
/// one namespace, so a function in one file may call one defined in another.
#[test]
fn module_unites_declarations_across_files() {
    use cooper_frontend::{Module, Project, ProjectKind, SourceFile};

    let project = Project::new(
        "multifile",
        ProjectKind::Program,
        vec![Module::new(
            "main",
            vec![
                SourceFile::new("a", "func one(): i32 {\n  return 1\n}"),
                SourceFile::new("b", "func two(): i32 {\n  return one() + 1\n}"),
            ],
        )],
    );

    let diags = cooper_frontend::analyze_project(&project);
    assert!(
        diags.is_empty(),
        "expected no errors, got: {:?}",
        diags.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
}

/// Build a program from one-file modules, each given as `(module path, source)`, and
/// return its diagnostics.
fn project_diags(modules: &[(&str, &str)]) -> Vec<cooper_frontend::Diagnostic> {
    use cooper_frontend::{Module, Project, ProjectKind, SourceFile};
    let modules = modules
        .iter()
        .map(|(path, src)| Module::new(path, vec![SourceFile::new(*path, *src)]))
        .collect();
    cooper_frontend::analyze_project(&Project::new("multimodule", ProjectKind::Program, modules))
}

/// Assert the multi-module program is clean.
fn project_ok(modules: &[(&str, &str)]) {
    let diags = project_diags(modules);
    assert!(
        diags.is_empty(),
        "expected no errors, got: {:?}",
        diags.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
}

/// Assert some diagnostic of the multi-module program mentions `needle`.
fn project_err(modules: &[(&str, &str)], needle: &str) {
    let diags = project_diags(modules);
    assert!(
        diags.iter().any(|d| d.message.contains(needle)),
        "expected an error containing {needle:?}, got: {:?}",
        diags.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
}

#[test]
fn use_names_modules_not_their_items() {
    project_err(
        &[
            ("util", "func inc(x: i32): i32 {\n  return x + 1\n}"),
            ("main", "use {\n  util.inc,\n}\nfunc main() {}"),
        ],
        "`use` names modules, not their items: use `util`, then write `util.inc`",
    );
}

#[test]
fn use_of_unknown_module_is_reported() {
    project_err(
        &[("main", "use {\n  missing.thing,\n}\nfunc main() {}")],
        "no module `missing.thing` in this project",
    );
}

#[test]
fn imports_do_not_re_export_transitively() {
    // `mid` uses `base`, but does not re-export its items: a module's items reach another
    // module only through that module's own use.
    project_err(
        &[
            ("base", "struct Thing {\n  v: i32,\n}"),
            ("mid", "use {\n  base,\n}\nfunc wrap(t: base.Thing): i32 {\n  return t.v\n}"),
            ("main", "use {\n  mid,\n}\nfunc main() {\n  t := mid.Thing { v: 1 }\n}"),
        ],
        "module `mid` exports no item named `Thing`",
    );
}

#[test]
fn modules_with_the_same_name_collide_unless_renamed() {
    let modules = |uses: &str| {
        project_diags(&[
            ("left.util", "func f(): i32 {\n  return 1\n}"),
            ("right.util", "func f(): i32 {\n  return 2\n}"),
            ("main", &format!("use {{\n  {uses}\n}}\nfunc main() {{}}")),
        ])
    };
    let diags = modules("left.util,\n  right.util,");
    assert!(diags.iter().any(|d| d.message.contains("`util` is bound by more than one use in this file")));
    assert!(modules("left.util,\n  right.util as rightUtil,").is_empty());
}

#[test]
fn import_colliding_with_a_declaration_is_reported_at_the_use() {
    // A module name that shadows one of the importing module's own declarations is
    // rejected at the `use` site, not at the declaration.
    let diags = multifile_main_diags(
        &[(
            "main",
            "use {\n  util,\n}\nfunc util(x: i32): i32 {\n  return x\n}\nfunc main() {}",
        )],
        &[("util", "func inc(x: i32): i32 {\n  return x + 1\n}")],
    );
    let collision = diags
        .iter()
        .find(|d| d.message.contains("collides with a declaration"))
        .expect("expected a collision error");
    assert_eq!(collision.file.as_deref(), Some("main"));
}

#[test]
fn module_dependency_cycle_is_reported() {
    let diags = multifile_main_diags(
        &[("main", "use {\n  b,\n}\nfunc fromA(): i32 {\n  return b.fromB()\n}")],
        &[("b", "use {\n  main,\n}\nfunc fromB(): i32 {\n  return main.fromA()\n}")],
    );
    // The cycle is reported against a real `use` site, tagged with its file, rather
    // than an anonymous zero span.
    let cycle = diags
        .iter()
        .find(|d| d.message.contains("dependency cycle"))
        .expect("expected a dependency-cycle error");
    assert!(cycle.file.is_some(), "cycle error should name its file");
    assert!(
        cycle.span.start != 0 || cycle.span.end != 0,
        "cycle error should carry a real use span"
    );
}

#[test]
fn module_binding_reaches_a_function_qualified() {
    project_ok(&[
        ("util", "func inc(x: i32): i32 {\n  return x + 1\n}"),
        (
            "main",
            "use {\n  util,\n}\nfunc main(): i32 {\n  return util.inc(41)\n}",
        ),
    ]);
}

#[test]
fn module_binding_reaches_a_type_qualified() {
    project_ok(&[
        ("geo", "struct Point {\n  x: i32,\n  y: i32,\n}"),
        (
            "main",
            "use {\n  geo,\n}\nfunc origin(): i32 {\n  p := geo.Point { x: 0, y: 0 }\n  return p.x\n}",
        ),
    ]);
}

#[test]
fn module_binding_reaches_a_variant_qualified() {
    project_ok(&[
        ("shapes", "enum Shape {\n  Circle(i32),\n  Rect(i32, i32),\n}"),
        (
            "main",
            "use {\n  shapes,\n}\nfunc main() {\n  s := shapes.Shape.Circle(5)\n}",
        ),
    ]);
}

#[test]
fn module_binding_may_be_aliased() {
    project_ok(&[
        ("helpers", "func inc(x: i32): i32 {\n  return x + 1\n}"),
        (
            "main",
            "use {\n  helpers as h,\n}\nfunc main(): i32 {\n  return h.inc(41)\n}",
        ),
    ]);
}

#[test]
fn a_module_is_reached_by_its_last_path_segment() {
    project_ok(&[
        ("server.auth", "func token(): i32 {\n  return 7\n}"),
        (
            "main",
            "use {\n  server.auth,\n}\nfunc main(): i32 {\n  return auth.token()\n}",
        ),
    ]);
    project_err(
        &[
            ("server.auth", "func token(): i32 {\n  return 7\n}"),
            ("main", "use {\n  server.auth,\n}\nfunc main(): i32 {\n  return server.auth.token()\n}"),
        ],
        "undefined variable: server",
    );
}

#[test]
fn qualified_types_are_written_in_signatures_patterns_and_type_applications() {
    project_ok(&[
        (
            "geo",
            "struct Point {\n  x: i32,\n  y: i32,\n}\nenum Shape {\n  Dot,\n  Circle(Point, i32),\n}\nstruct Box T {\n  v: T,\n}",
        ),
        (
            "main",
            "use {\n  geo,\n}
func radius(s: geo.Shape): i32 {
  return match s with {
    geo.Shape.Circle(_, r) => r
    geo.Shape.Dot => 0
  }
}
func x(p: geo.Point): i32 {
  return match p with {
    geo.Point { x: x } => x
  }
}
func main() {
  let b: geo.Box i32 = geo.Box { v: 1 }
  let ps: (geo.Point)[] = []
  n := radius(geo.Shape.Circle(geo.Point { x: 1, y: 2 }, 3)) + x(ps[0]) + b.v
}",
        ),
    ]);
}

#[test]
fn qualified_access_to_unknown_member_is_reported() {
    project_err(
        &[
            ("util", "func inc(x: i32): i32 {\n  return x + 1\n}"),
            (
                "main",
                "use {\n  util,\n}\nfunc main(): i32 {\n  return util.dec(41)\n}",
            ),
        ],
        "module `util` exports no item named `dec`",
    );
}

/// Build a program whose `main` module spans several `(file name, source)` files
/// alongside any number of one-file dependency modules, and return its diagnostics.
fn multifile_main_diags(
    main_files: &[(&str, &str)],
    deps: &[(&str, &str)],
) -> Vec<cooper_frontend::Diagnostic> {
    use cooper_frontend::{Module, Project, ProjectKind, SourceFile};
    let main = Module::new(
        "main",
        main_files
            .iter()
            .map(|(name, src)| SourceFile::new(*name, *src))
            .collect(),
    );
    let mut modules = vec![main];
    modules.extend(
        deps.iter()
            .map(|(path, src)| Module::new(path, vec![SourceFile::new(*path, *src)])),
    );
    cooper_frontend::analyze_project(&Project::new("multifile", ProjectKind::Program, modules))
}

#[test]
fn a_use_is_visible_only_in_its_own_file() {
    // `a.coop` uses `util`; `b.coop`, in the same module, may not — a `use` is
    // file-scoped, so the name is undefined there.
    let diags = multifile_main_diags(
        &[
            ("a", "use {\n  util,\n}\nfunc first(): i32 {\n  return util.inc(1)\n}"),
            ("b", "func second(): i32 {\n  return util.inc(2)\n}"),
        ],
        &[("util", "func inc(x: i32): i32 {\n  return x + 1\n}")],
    );
    assert!(
        diags.iter().any(|d| d.message.contains("undefined")
            && d.file.as_deref() == Some("b")),
        "expected an 'undefined' error in file b, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.file, &d.message))
            .collect::<Vec<_>>()
    );
}

#[test]
fn sibling_files_may_use_the_same_module_independently() {
    // The same module used in two files of one module is not a collision: each `use`
    // is file-scoped.
    let diags = multifile_main_diags(
        &[
            ("a", "use {\n  util,\n}\nfunc first(): i32 {\n  return util.inc(1)\n}"),
            ("b", "use {\n  util,\n}\nfunc second(): i32 {\n  return util.inc(2)\n}"),
        ],
        &[("util", "func inc(x: i32): i32 {\n  return x + 1\n}")],
    );
    assert!(
        diags.is_empty(),
        "expected no errors, got: {:?}",
        diags.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
}

#[test]
fn a_declaration_in_one_file_is_visible_across_the_module() {
    // A type of a module `a.coop` uses is used there; a function declared in `b.coop`
    // (module-global) is callable from `a.coop`, confirming declarations unite while
    // uses do not.
    let diags = multifile_main_diags(
        &[
            (
                "a",
                "use {\n  geo,\n}\nfunc origin(): i32 {\n  p := geo.Point { x: 0, y: 0 }\n  return helper(p.x)\n}",
            ),
            ("b", "func helper(n: i32): i32 {\n  return n + 1\n}"),
        ],
        &[("geo", "struct Point {\n  x: i32,\n  y: i32,\n}")],
    );
    assert!(
        diags.is_empty(),
        "expected no errors, got: {:?}",
        diags.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
}

// --- control flow ---

#[test]
fn same_named_types_from_two_modules_stay_distinct() {
    project_err(
        &[
            ("a", "struct Node {\n  x: i32,\n}"),
            ("b", "struct Node {\n  x: i32,\n}"),
            (
                "main",
                "use {\n  a,\n  b,\n}\nfunc f(x: a.Node): b.Node {\n  return x\n}",
            ),
        ],
        "return type mismatch: expected b.Node, found a.Node",
    );
}

#[test]
fn a_type_reaches_another_it_names_without_importing_it() {
    project_ok(&[
        ("a", "struct Item {\n  tag: i32,\n}\nstruct Node {\n  item: Item,\n}"),
        ("main", "use {\n  a,\n}\nfunc f(n: a.Node): i32 {\n  return n.item.tag\n}"),
    ]);
}

#[test]
fn a_generic_function_is_called_through_a_module_binding() {
    project_ok(&[
        ("util", "func id T (x: T): T {\n  return x\n}"),
        ("main", "use {\n  util,\n}\nfunc f(): i32 {\n  return util.id(1)\n}"),
    ]);
}

#[test]
fn the_standard_io_module_is_provided_by_the_compiler() {
    project_ok(&[(
        "main",
        "use {\n  std.io,\n}\nfunc main() {\n  io.print(\"a\")\n  io.println(\"b\")\n}",
    )]);
    project_err(
        &[("main", "use {\n  std.io,\n}\nfunc main() {\n  io.shout(\"a\")\n}")],
        "module `io` exports no item named `shout`",
    );
}

#[test]
fn uses_of_a_deprecated_declaration_in_other_modules_are_warned_of() {
    let geo = "#deprecated(\"use size\")
func area(): i32 {
  return 1
}
#deprecated
struct Point { x: i32 }
(p: Point) func len(): i32 { return area() }
#deprecated(\"gone\")
(p: Point) func old(): i32 { return 0 }
#deprecated
const LIMIT: i32 = 3
#test
func areaIsOne() {
  n := area()
}";
    let main = "use {\n  geo,\n}
func main() {
  n := geo.area()
  let p: geo.Point
  m := p.old() + p.len()
  k := match n with {
    geo.LIMIT => 1
    _ => 0
  }
  s := \"{geo.area()}\"
}
#deprecated
func legacy(): i32 {
  return geo.area()
}";
    let diags = project_diags(&[("geo", geo), ("main", main)]);
    assert!(diags.iter().all(|d| d.severity == cooper_frontend::diag::Severity::Warning && d.file.as_deref() == Some("main")));
    let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        messages,
        [
            "`geo.area` is deprecated: use size",
            "`geo.Point` is deprecated",
            "`Point.old` is deprecated: gone",
            "`geo.LIMIT` is deprecated",
            "`geo.area` is deprecated: use size",
        ]
    );
}

#[test]
fn a_module_init_and_deinit_take_nothing_and_cannot_be_called() {
    let calls = "a module's `init` runs once before `main` and cannot be called or referenced";
    project_err(&[("db", "func init() {}"), ("main", "use {\n  db,\n}\nfunc main() {\n  db.init()\n}")], calls);
    project_err(&[("main", "func init() {}\nfunc main() {\n  f := init\n}")], calls);
    project_err(&[("main", "func init(n: i32) {}\nfunc main() {}")], "a module's `init` takes no parameters and returns nothing");
    project_err(&[("main", "#test\nfunc init() {}\nfunc main() {}")], "a module's `init` runs before the tests and cannot be one");
    project_err(&[("main", "func deinit() {}\nfunc main() {\n  deinit()\n}")], "a module's `deinit` runs once after `main` and cannot be called or referenced");
    project_err(&[("main", "#test\nfunc deinit() {}\nfunc main() {}")], "a module's `deinit` runs after the tests and cannot be one");
    project_ok(&[("main", "struct Pool { size: i32 }\n(p: Pool^) func init() { p.size = 4 }\nfunc main() {\n  let p: Pool\n  p.init()\n}")]);
}

#[test]
fn constants_are_used_across_modules_qualified() {
    project_ok(&[
        ("sizes", "const PAGE: i64 = 4096\nconst PAGES: i64 = 4\ntype Size = i64"),
        (
            "main",
            "use {\n  sizes,\n}
const TOTAL: sizes.Size = sizes.PAGES * sizes.PAGE
struct Buffer {
  bytes: u8[TOTAL],
}
func main() {
  let b: Buffer
  n := b.bytes.length() + sizes.PAGE
}",
        ),
    ]);
}

/// The `geo` module of the visibility tests: a public file, and a `#private` file holding
/// an abstract struct, an abstract sum type, a helper function, a helper method, and a constant.
const GEO_PUBLIC: &str = "func area(s: Shape): i32 {
  return match s with {
    Square(side) => side * side
    Rect(r) => r.w * r.h
  }
}
func square(side: i32): Shape {
  return Square(side)
}
(r: Rect) func width(): i32 {
  return r.w
}
func doubled(n: i32): i32 {
  return twice(n) + OFFSET
}";
const GEO_PRIVATE: &str = "#private
struct Rect {
  w: i32,
  h: i32,
}
enum Shape {
  Square(i32),
  Rect(Rect),
}
const OFFSET: i32 = 0
func twice(n: i32): i32 {
  return n * 2
}
(r: Rect) func height(): i32 {
  return r.h
}";

/// The diagnostics of a program whose `geo` module is [`GEO_PUBLIC`] and
/// [`GEO_PRIVATE`], and whose `main` module is `main`.
fn geo_diags(main: &str) -> Vec<String> {
    use cooper_frontend::{Module, Project, ProjectKind, SourceFile};
    let geo = Module::new(
        "geo",
        vec![SourceFile::new("geo", GEO_PUBLIC), SourceFile::new("geo_private", GEO_PRIVATE)],
    );
    let main = Module::new("main", vec![SourceFile::new("main", main)]);
    let project = Project::new("visibility", ProjectKind::Program, vec![geo, main]);
    cooper_frontend::analyze_project(&project).into_iter().map(|d| d.message).collect()
}

#[test]
fn a_private_file_is_visible_to_its_module_only() {
    // The module's public file uses the private declarations freely.
    assert!(geo_diags("func main() {\n}").is_empty());
    let use_geo = "use {\n  geo,\n}\n";
    let main = format!("{use_geo}func f(): i32 {{\n  return geo.doubled(2) + geo.twice(2)\n}}");
    assert!(geo_diags(&main).iter().any(|m| m.contains("module `geo` exports no item named `twice`")));
    let main = format!("{use_geo}func f(): i32 {{\n  return geo.OFFSET\n}}");
    assert!(geo_diags(&main).iter().any(|m| m.contains("module `geo` exports no item named `OFFSET`")));
}

#[test]
fn a_type_of_a_private_file_is_abstract_outside_its_module() {
    // Named, held, passed, zero-initialized, and given to the public functions and methods.
    let main = "use {\n  geo,\n}
func f(r: geo.Rect): i32 {
  let s: geo.Shape = geo.square(3)
  let zero: geo.Rect
  return geo.area(s) + r.width() + zero.width()
}";
    let diags = geo_diags(main);
    assert!(diags.is_empty(), "expected no errors, got: {diags:?}");

    let abstract_error = "is abstract outside module geo: its contents are private";
    let looks = [
        "func f(r: geo.Rect): i32 {\n  return r.w\n}",
        "func f(): geo.Rect {\n  return geo.Rect{w: 1, h: 2}\n}",
        "func f(): geo.Shape {\n  return Square(1)\n}",
        "func f(): geo.Shape {\n  return geo.Shape.Square(1)\n}",
        "func f(s: geo.Shape): i32 {\n  return match s with {\n    Square(n) => n\n    _ => 0\n  }\n}",
        "func f(r: geo.Rect): i32 {\n  return match r with {\n    geo.Rect{w: w} => w\n  }\n}",
    ];
    for look in looks {
        let main = format!("use {{\n  geo,\n}}\n{look}");
        let diags = geo_diags(&main);
        assert!(diags.iter().any(|m| m.contains(abstract_error)), "{look}: expected {abstract_error:?}, got: {diags:?}");
    }
    // A method declared in the private file is not part of the type outside the module.
    let main = "use {\n  geo,\n}\nfunc f(r: geo.Rect): i32 {\n  return r.height()\n}";
    assert!(geo_diags(main).iter().any(|m| m.contains("height is not a member of struct Rect")));
}

#[test]
fn private_is_a_file_directive_before_the_use_block() {
    project_err(
        &[("main", "use {\n  std.io,\n}\n#private\nfunc main() {\n}")],
        "`#private` applies to the whole file and goes before the `use` block",
    );
}

/// The diagnostics of a program with test code: `counter` keeps its state in a `#private`
/// `#testAccess` file, and `main` has a test case beside its production code, `extra`, and a
/// `#testOnly` file of helpers and tests.
fn test_code_diags(extra: &str) -> Vec<String> {
    use cooper_frontend::{Module, Project, ProjectKind, SourceFile};
    let counter = Module::new(
        "counter",
        vec![
            SourceFile::new("counter", "func next(): i32 {\n  state.n += 1\n  return state.n\n}"),
            SourceFile::new(
                "state",
                "#private\n#testAccess\nstruct State {\n  n: i32,\n}\nlet state: State\nfunc reset() {\n  state.n = 0\n}",
            ),
        ],
    );
    let main = format!("use {{\n  counter,\n}}\nfunc main() {{\n  counter.next()\n}}\n#test\nfunc nextCounts() {{\n  reset()\n}}\n{extra}");
    let checks = "#testOnly
use {
  counter,
}
func reset() {
  counter.reset()
  counter.state = counter.State{n: 0}
}
#test
func resets() {
  reset()
}";
    let main = Module::new("main", vec![SourceFile::new("main", &main), SourceFile::new("checks", checks)]);
    let project = Project::new("tests", ProjectKind::Program, vec![counter, main]);
    cooper_frontend::analyze_project(&project).into_iter().map(|d| d.message).collect()
}

#[test]
fn test_code_is_visible_only_to_test_code() {
    let diags = test_code_diags("");
    assert!(diags.is_empty(), "expected no errors, got: {diags:?}");
    let uses = [
        ("func f() {\n  reset()\n}", "`reset` is test code: only test code can use it"),
        ("func f() {\n  nextCounts()\n}", "`nextCounts` is test code"),
        ("func f() {\n  counter.reset()\n}", "`counter.reset` is visible only to test code"),
        ("func f(s: counter.State): i32 {\n  return s.n\n}", "State is abstract outside module counter"),
    ];
    for (extra, error) in uses {
        let diags = test_code_diags(extra);
        assert!(diags.iter().any(|m| m.contains(error)), "{extra}: expected {error:?}, got: {diags:?}");
    }
}

#[test]
fn a_module_of_test_code_is_used_only_from_test_files() {
    let helpers = ("testutil", "#testOnly\nfunc helper() {\n}");
    project_ok(&[helpers, ("main", "func main() {\n}"), ("checks", "#testOnly\nuse {\n  testutil,\n}\n#test\nfunc t() {\n  testutil.helper()\n}")]);
    project_err(
        &[helpers, ("main", "use {\n  testutil,\n}\nfunc main() {\n}\n#test\nfunc t() {\n  testutil.helper()\n}")],
        "module `testutil` is test code: only `#testOnly` files can use it",
    );
}
