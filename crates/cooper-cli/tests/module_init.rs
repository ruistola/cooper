//! Module initialization and finalization: each module's `init` runs after those of the modules
//! it depends on, its `deinit` before theirs, and only for the modules the program's entry
//! depends on.

use std::path::Path;
use std::process::Command;

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

#[test]
fn modules_initialize_and_finalize_in_dependency_order_from_the_entry() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("module_init");
    let _ = std::fs::remove_dir_all(&root);
    write(&root, "project.toml", "name = \"init\"\n");
    write(&root, "main.coop", "use { std.io, store }\nfunc init() { io.println(\"main\") }\nfunc deinit() { io.println(\"main done\") }\nfunc main() { io.println(\"run {store.count}\") }\n");
    write(
        &root,
        "store/store.coop",
        "use { std.io, std.testing, log }\n\
         let count: i32 = 1\n\
         func init() {\n  count += log.level\n  io.println(\"store\")\n}\n\
         func deinit() { io.println(\"store done {count}\") }\n\
         #test\nfunc counts() { testing.check(count == 3, \"count\") }\n",
    );
    write(&root, "log/log.coop", "use { std.io }\nlet level: i32 = 0\nfunc init() {\n  level = 2\n  io.println(\"log\")\n}\nfunc deinit() { io.println(\"log done\") }\n");
    write(&root, "unused/unused.coop", "use { std.io }\nfunc init() { io.println(\"unused\") }\nfunc deinit() { io.println(\"unused done\") }\n");

    let loaded = cooper_cli::load(&root).unwrap();
    let built = cooper_cli::build(&loaded.project, &loaded.native, &loaded.build_dir, Default::default())
        .unwrap_or_else(|e| panic!("{e}"));
    let run = Command::new(&built.executable).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "log\nstore\nmain\nrun 3\nmain done\nstore done 3\nlog done\n");

    let tests = cooper_cli::build_tests(&loaded.project, &loaded.native, &loaded.build_dir, Default::default())
        .unwrap_or_else(|e| panic!("{e}"));
    let run = Command::new(&tests.executable).env("COOPER_TEST", "0").output().unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(String::from_utf8_lossy(&run.stdout), "log\nstore\nstore done 3\nlog done\n");
}
