# Input and Output

`std.io` reads and writes through the system calls `read` and `write`. Its source is
`crates/cooper-frontend/std/io/io.coop`.

## Output

* `io.print(s)` and `io.println(s)` write to standard output, `io.eprint` and `io.eprintln` to standard error.
  Each call writes its text whole, never interleaved with another thread's.
* A template call fills holes positionally: `io.println("x is {}", x)` ([Formatting](./types.md#formatting)).

## Input

```
while true do {
    line := match io.readln() with {
        Ok(m) => if m is Some(line) then line else break
        Err(e) => return Err(io.message(e))
    }
    handle(line)
}
```

* `io.readln()` gives the next line of standard input without its line ending (`\n` or `\r\n`), `None` at the end
  of the input, or an error. A last line without a line ending is a line. `io.readAll()` gives the rest of the input.
  Threads reading at once each get whole lines.
* Where input becomes text, bytes that are not valid UTF-8 become U+FFFD. Code that needs the bytes reads them.
* `while io.readln() is Ok(m) and m is Some(line) do …` is the short form, which stops at an error as at the end.

## Files and readers

* An `io.File` is an open file or another source of bytes; `io.stdin` is standard input. Copies share the file.
  A zero `File` is not open.
* `f.read(buf)` is one system call: it fills at most `buf.length()` bytes of `buf` and gives the number read, 0 at
  the end of the file.
* `io.reader(f)` gives an `io.Reader`, which reads `f` in large blocks however little each call takes:
  `r.readln()`, `r.readAll()`, and `r.read(buf)`. `io.readln` and `io.readAll` read through one of their own, so
  reading `io.stdin` directly as well can miss input they have buffered.
* A `Reader` is not safe for use by several threads at once; share one through a lock or a channel
  ([Concurrency](./concurrency.md)). A `File` is, as each operation is one system call.

## Errors

Fallible operations give a `Result T io.Error`. `io.Error` names the common causes (`NotFound`,
`PermissionDenied`, `AlreadyExists`, `IsDirectory`, `NotDirectory`, `BrokenPipe`, and `Closed`, for a file not
open) and carries any other C `errno` value as `Other(code)`. `io.message(e)` is the system's description.
