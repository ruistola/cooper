use std::path::Path;
use std::process::ExitCode;

use cooper_cli::{BuildError, Loaded, Options};
use cooper_frontend::diag::Severity;
use cooper_frontend::{Diagnostic, Project};

const USAGE: &str = "usage: cooper check [--allocations] <source-file.coop | project-dir>\n       cooper <build|run> [--nil-panic] [--release] <source-file.coop | project-dir>\n       cooper test [--nil-panic] [--release] <project-dir | source-file.coop> [name-filter]";

/// The command-line driver. `check` reports diagnostics (or, with `--allocations`, the
/// program's heap allocations), `build` produces an
/// executable in the build directory, and `run` builds and then runs it, exiting with
/// its status. A directory is loaded as a project via its `project.toml`; a single
/// file as a one-module program.
fn main() -> ExitCode {
    let (flags, args): (Vec<String>, Vec<String>) = std::env::args().skip(1).partition(|arg| arg.starts_with("--"));
    let mut options = Options::default();
    let mut allocations = false;
    for flag in &flags {
        match flag.as_str() {
            "--nil-panic" => options.nil_panic = true,
            "--release" => options.release = true,
            "--allocations" => allocations = true,
            _ => {
                eprintln!("unknown option {flag}\n{USAGE}");
                return ExitCode::FAILURE;
            }
        }
    }
    let (command, path, filter) = match args.as_slice() {
        [command, path] => (command, path, None),
        [command, path, filter] if command == "test" => (command, path, Some(filter.as_str())),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    if allocations && command != "check" {
        eprintln!("--allocations is an option of `check`\n{USAGE}");
        return ExitCode::FAILURE;
    }
    let loaded = match cooper_cli::load(Path::new(path)) {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    match command.as_str() {
        "check" if allocations => report_allocations(&loaded.project),
        "check" => check(&loaded.project),
        "build" => match build(&loaded, options) {
            Some(executable) => {
                println!("{}", executable.display());
                ExitCode::SUCCESS
            }
            None => ExitCode::FAILURE,
        },
        "test" => test(&loaded, options, filter),
        "run" => match build(&loaded, options) {
            Some(executable) => run(&executable),
            None => ExitCode::FAILURE,
        },
        _ => {
            eprintln!("{USAGE}");
            ExitCode::FAILURE
        }
    }
}

/// Build the test program and run each test (those whose name contains `filter`) in a process of
/// its own, reporting each, then the totals. Fails when any test does.
fn test(loaded: &Loaded, options: Options, filter: Option<&str>) -> ExitCode {
    let built = match cooper_cli::build_tests(&loaded.project, &loaded.native, &loaded.build_dir, options) {
        Ok(built) => built,
        Err(error) => {
            report_build_error(&loaded.project, error);
            return ExitCode::FAILURE;
        }
    };
    report(&loaded.project, &built.warnings);
    if built.tests.is_empty() {
        println!("no tests: a test is a function marked `#test`");
        return ExitCode::SUCCESS;
    }
    let (mut passed, mut failed) = (0, 0);
    for (index, name) in built.tests.iter().enumerate() {
        if filter.is_some_and(|f| !name.contains(f)) {
            continue;
        }
        let output = std::process::Command::new(&built.executable).env("COOPER_TEST", index.to_string()).output();
        match output {
            Ok(output) if output.status.success() => {
                passed += 1;
                println!("ok    {name}");
            }
            Ok(output) => {
                failed += 1;
                println!("FAIL  {name}");
                for stream in [&output.stdout, &output.stderr] {
                    for line in String::from_utf8_lossy(stream).lines() {
                        println!("        {line}");
                    }
                }
            }
            Err(error) => {
                failed += 1;
                println!("FAIL  {name}\n        cannot run {}: {error}", built.executable.display());
            }
        }
    }
    println!("\n{passed} passed, {failed} failed");
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn check(project: &Project) -> ExitCode {
    match cooper_cli::check(project) {
        Ok(warnings) => {
            report(project, &warnings);
            println!("no errors.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            report_build_error(project, error);
            ExitCode::FAILURE
        }
    }
}

/// Print the heap allocation sites of the program in its own files.
fn report_allocations(project: &Project) -> ExitCode {
    match cooper_cli::allocations(project) {
        Ok(allocations) => {
            for allocation in &allocations {
                println!("{allocation}");
            }
            println!("{} heap allocation site(s).", allocations.len());
            ExitCode::SUCCESS
        }
        Err(error) => {
            report_build_error(project, error);
            ExitCode::FAILURE
        }
    }
}

/// Build the loaded program, reporting its warnings or any failure, and return its executable.
fn build(loaded: &Loaded, options: Options) -> Option<std::path::PathBuf> {
    match cooper_cli::build(&loaded.project, &loaded.native, &loaded.build_dir, options) {
        Ok(built) => {
            report(&loaded.project, &built.warnings);
            Some(built.executable)
        }
        Err(error) => {
            report_build_error(&loaded.project, error);
            None
        }
    }
}

/// Report why a build failed.
fn report_build_error(project: &Project, error: BuildError) {
    match error {
        BuildError::Diagnostics(diagnostics) => report(project, &diagnostics),
        error if error.location().is_some() => {
            let (file, span) = error.location().expect("checked by the guard");
            report(project, &[Diagnostic::error(span, error.to_string()).in_file(file)]);
        }
        error => eprintln!("error: {error}"),
    }
}

/// Run `executable`, exiting with its status (failure if a signal ended it).
fn run(executable: &Path) -> ExitCode {
    match std::process::Command::new(executable).status() {
        Ok(status) => match status.code() {
            Some(code) => ExitCode::from(code as u8),
            None => ExitCode::FAILURE,
        },
        Err(error) => {
            eprintln!("error: cannot run {}: {error}", executable.display());
            ExitCode::FAILURE
        }
    }
}

/// Render every diagnostic against the source file it refers to, then their count.
fn report(project: &Project, diagnostics: &[Diagnostic]) {
    if diagnostics.is_empty() {
        return;
    }
    for diag in diagnostics {
        let source = diag.file.as_deref().and_then(|name| {
            project
                .modules
                .iter()
                .flat_map(|m| &m.files)
                .find(|f| f.name == name)
        });
        let (name, text) = source
            .map(|f| (f.name.as_str(), f.source.as_str()))
            .unwrap_or(("<unknown>", ""));
        eprint!("{}", diag.render(name, text));
    }
    let errors = diagnostics.iter().filter(|d| d.severity == Severity::Error).count();
    let summary = match (errors, diagnostics.len() - errors) {
        (errors, 0) => format!("{errors} error(s)"),
        (0, warnings) => format!("{warnings} warning(s)"),
        (errors, warnings) => format!("{errors} error(s) and {warnings} warning(s)"),
    };
    eprintln!("\n{summary} reported.");
}
