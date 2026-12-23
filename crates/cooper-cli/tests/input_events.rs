//! Reads as events: a read waits together with other events, so a deadline can pass while no input arrives, a line
//! written in pieces arrives whole, and a thread blocked reading stops when its group is cancelled, which lets the
//! program finish cleanly (its `deinit` runs) while standard input is still open.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

const PROGRAM: &str = r#"use {
    std.io,
    std.sync,
}

enum Got {
    Stop,
    Line(Result (Maybe string) io.Error),
}

func deinit() {
    io.println("deinit")
}

func main() {
    timedOut := sync.wait(sync.choose(
        sync.wrap(io.readlnEvent(), func(r: Result (Maybe string) io.Error): bool { return false }),
        sync.wrap(sync.after(20), func(u: ()): bool { return true })))
    io.println("timed out: {timedOut}")

    let group: sync.ThreadGroup
    lines := sync.channel(0)
    group.start(func() {
        while true do {
            got := sync.wait(sync.choose(
                sync.wrap(io.readlnEvent(), func(r: Result (Maybe string) io.Error): Got { return Line(r) }),
                sync.wrap(group.cancelledEvent(), func(u: ()): Got { return Stop })))
            match got with {
                Stop => return
                Line(r) => if r is Ok(m) and m is Some(line) then lines.send(line) else return
            }
        }
    })
    if lines.recv() is Some(line) then io.println("line: {line}")
    group.cancel()
    group.wait()
    io.println("reader stopped")
}
"#;

#[test]
fn a_blocked_read_gives_way_to_a_deadline_and_to_cancellation() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("input_events");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("project.toml"), "name = \"input\"\n").unwrap();
    std::fs::write(root.join("main.coop"), PROGRAM).unwrap();
    let loaded = cooper_cli::load(&root).unwrap();
    let built = cooper_cli::build(&loaded.project, &loaded.native, &loaded.build_dir, Default::default())
        .unwrap_or_else(|e| panic!("{e}"));

    let mut child = Command::new(&built.executable)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "timed out: true\n");

    stdin.write_all(b"hel").unwrap();
    stdin.flush().unwrap();
    std::thread::sleep(Duration::from_millis(50));
    stdin.write_all(b"lo\n").unwrap();
    stdin.flush().unwrap();
    let mut rest = String::new();
    for _ in 0..3 {
        stdout.read_line(&mut rest).unwrap();
    }
    assert_eq!(rest, "line: hello\nreader stopped\ndeinit\n");
    assert!(child.wait().unwrap().success());
    // Standard input stayed open until the program had ended.
    drop(stdin);
}
