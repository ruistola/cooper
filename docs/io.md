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

## Files

```
f := match io.create(path) with {
    Ok(f) => f
    Err(e) => return Err(e)
}
defer f.close()
w := io.writer(f)
for row in rows do w.write("{row.name},{row.count}\n")
w.flush()
```

* An `io.File` is an open file or another source or destination of bytes: `io.open(path)` opens one to read,
  `io.create(path)` to write (created, or emptied if it exists), and `io.stdin`, `io.stdout`, and `io.stderr` are
  the standard streams. Copies share the file. A zero `File` is not open.
* Each operation is one system call: `f.read(buf)` fills at most `buf.length()` bytes of `buf` and gives the
  number read, 0 at the end of the file; `f.write(s)` and `f.writeBytes(bytes)` write all they are given.
* `f.close()` closes the file for every copy; using it afterwards gives `Closed`. Nothing closes a file
  implicitly: `defer f.close()`. Close a file only once no other thread uses it.
* `io.readFile(path)` and `io.writeFile(path, s)` read or replace a whole file.

## Buffering

A system call costs around a microsecond, so reading a line a byte at a time, or writing many short pieces, is slow.
A reader or writer moves data in large blocks however little each call takes; a `File` gives exact control of when
data moves.

* `io.reader(f)` gives an `io.Reader`: `r.readln()`, `r.readAll()`, and `r.read(buf)`. It reads ahead, so reading
  the file directly as well can miss input the reader holds. `io.readln` and `io.readAll` read through a reader of
  their own.
* `io.writer(f)` gives an `io.Writer`: `w.write(s)` and `w.writeBytes(bytes)`. Nothing reaches the file until the
  buffer fills or `w.flush()` is called, which must also be done before closing the file. An error discards what
  was buffered.
* A `Reader` or `Writer` is not safe for use by several threads at once; share one through a lock or a channel
  ([Concurrency](./concurrency.md)). A `File` is, as each operation is one system call, and so are the functions
  on the standard streams.

## Errors

Fallible operations give a `Result T io.Error`. `io.Error` names the common causes (`NotFound`,
`PermissionDenied`, `AlreadyExists`, `IsDirectory`, `NotDirectory`, `BrokenPipe`, and `Closed`, for a file not
open) and carries any other C `errno` value as `Other(code)`. `io.message(e)` is the system's description.
