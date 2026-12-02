# Performance and instrumentation

## Pauses

The collector marks while the program runs and stops the world twice per collection: once to begin marking, and
once to end it. Sweeping follows while the program runs. On the benchmarks below (`--release`, ten processors, Apple M5;
stops range over ten runs, assists over three) the longest stop is under 0.2 ms. Go's stops (measured with
`GODEBUG=gctrace=1`, the longer of a cycle's two) are shorter on the tree benchmarks and `strings`, and longer on
`scattered`:

| Benchmark | Live heap | Cooper longest stop | Go longest stop | Cooper longest assist |
|---|---|---|---|---|
| `binary_trees` | 10 MiB | 0.04 to 0.05 ms | 0.02 ms | 0.3 ms |
| `live_heap` | 140 MiB | 0.03 to 0.04 ms | 0.02 ms | 0.5 ms |
| `strings` | 1.2 MiB | 0.02 to 0.06 ms | 0.02 ms | 0.11 to 0.13 ms |
| `scattered` | 80 MiB | 0.10 to 0.14 ms | 0.7 to 1.4 ms | 9 to 11 ms (while building the graph), 1.3 to 1.6 ms after |

In one run in ten, Go's longest stop on `binary_trees` and `strings` was 0.13 to 0.15 ms. With one processor the
stops are shorter (0.01 ms on `scattered`). A thread is held up for longer by an assist: an allocation made
while marking pays for itself in marking work. The cost lands only on the thread that allocates, in proportion to
what it allocates, and one assist stops after 0.5 ms, leaving the rest as debt. A thread that does not allocate
while marking never assists. The exception is an allocation that takes the heap a whole runway past its goal: the
thread then waits for the cycle to end. `scattered` does this while it builds its graph, when growing its array
of 3M nodes takes the heap past the limit (9 to 11 ms with ten processors, 17 to 20 ms with one).

The wall times below include marking. With one program thread on ten processors, most marking runs on idle
processors, so the wall time does not show its CPU cost. The CPU time is close to Go's (user time with `--release`:
`binary_trees` 0.75 s against 0.74 s, `live_heap` 1.38 s against 1.26 s, `scattered` 17 s against 29 s). A program
that keeps every processor busy gives a quarter of the processors' time to marking while a cycle runs.

## Garbage collector controls

A program controls the collector with `std.gc`, after Go's `runtime.GC` and `debug.SetGCPercent`: `gc.collect()`
collects now, `gc.setGrowth(Some(n))` sets the growth percentage, `gc.setGrowth(None)` turns automatic collection off
(`gc.collect` still works), each giving the previous setting, and `gc.stats()` gives the collections, the stops of the
world and their time, and the bytes allocated, live, and in the heap. A game, for one, can turn collection off
during a level and collect at a transition.

Environment variables read by every Cooper program's runtime:

| Variable | Effect |
|---|---|
| `COOPER_GC_STATS=1` | At exit, print the number of collections and of stops of the world, the time the world was stopped (in all, and the longest pause), the time spent sweeping, how long marking ran and the time summed over the mark workers (assists, with the longest an allocation spent assisting; background workers; idle processors), bytes allocated, peak heap and the most the heap went over its goal, live bytes after the last collection, and memory returned to the system |
| `COOPER_GC=trace` | Print one line per collection: how long marking ran and the time summed over the workers (assists, with the longest; background workers; idle processors), the cycle's stops (how many, the longest, the last), the heap when marking began, when it ended, and its goal, then live bytes, the next trigger and goal, and heap size |
| `COOPER_GC=stress` | Run a whole collection at every allocation and poison freed memory |
| `COOPER_GC=markstress` | Keep marking on almost all the time (a collection begins at the first allocation after one ends, and each allocation marks a little), and poison freed memory |
| `COOPER_GC=poison` | Fill freed memory with `0xDB`, so a missed root crashes instead of silently reusing memory |
| `COOPER_GC=checkmark` | At the end of every collection, mark again serially and panic on any object the mark missed (combine with a stress mode as `stress,checkmark`; the test harness runs every golden program this way) |
| `COOPER_HEAP_GROWTH=n` or `off` | The heap may grow to `n` percent over what survived the last collection (default 100); `off` disables automatic collection |
| `COOPER_STACK_KIB=n` | Reserve `n` KiB of stack for each thread (default 8192) |
| `COOPER_THREADS=n` | Run threads on `n` processors, each an OS thread while busy (default: one per core); the collector marks on as many |

The pacer follows Go's: the heap may reach the live bytes plus the growth percentage of the live bytes and the
roots (stack and module-level variables), but at least 4 MiB scaled by the percentage. Marking begins early enough
to end at the goal with a quarter of the processors' time, and allocations assist in proportion to their bytes
([Garbage Collector](./garbage-collector.md)).
Statistics cost nothing while allocating: bytes allocated are derived at each collection. Once a collection's
sweep is done, free runs of 128 KiB or more are returned to the operating system (`madvise`) while the heap keeps
more than a tenth over its next goal.

## Allocation report

`cooper check --allocations <file | project-dir>` lists every place the program allocates on the heap, with the
reason, one line per site, without building or running it:

```
main.coop:16:5: `a` is on the heap: `&a` is passed to `remember` at 17:5, where `p` is stored in a module-level variable at 9:28
main.coop:23:12: the result of `origin` is on the heap: it is stored in a module-level variable at 23:5
main.coop:26:29: conversion to `string` allocates the text: it is made in a pass of the loop at 26:5 and outlives it
main.coop:28:5: `push` allocates when the array grows: it is stored in a module-level variable at 28:5
```

A variable, a closure's environment, an array literal's storage, and what an operation builds (an array's grown
storage or `copy`, a string from concatenation, conversion, or formatting) are on the heap when escape analysis
finds they may outlive the frame that makes them. Otherwise they are in the frame or, when their size is known only
at run time, on the thread's local stack ([Memory](./memory-and-object-model.md#storage)), and not reported. What a
function returns, such as `p` in `func origin(): Point^ { p := Point{x: 0, y: 0}; return &p }` or a string it
builds, goes where its caller asks, so it is reported at each call whose result the caller keeps past its own frame
(as above), and at each use of the function as a value, since a call through a function value always puts the
result on the heap. Storage made in a loop pass that outlives the pass is on the heap, except an array that the
loop grows, if the loop makes nothing it needs only for a pass. The reason is the first one the analysis found,
followed through the variables, closures, and functions it reaches, into the standard library if that is where it
is kept. Fixing that reason may reveal another. The other sites always allocate: the C string conversions, binding a
method to a value receiver (which copies the receiver), and `thread` (which copies the call's function and
arguments).

The report covers the code `main` reaches, in the program's own files. Calls into the standard library show only
as reasons, so the allocations inside a library function that allocates do not appear.

## Allocation directives

Two directives turn what the allocation report shows into assertions the compiler checks. `cooper build`,
`cooper test`, and `cooper check` reject a program that breaks one, giving the report's reason. This program

```
func grow(xs: i32[]^) { xs.push(0) }

#noalloc
func refill(xs: i32[]^) { grow(xs) }
```

is rejected at the directive (3:1) with "`refill` allocates: it calls `grow` (4:27), where `push` allocates when
the array grows: it is stored through a pointer at 1:25 (1:25)". With `xs: i32[]`, `grow` would grow only its own
copy of the array, on its local stack, and `refill` would not allocate.

* `#local`, before the declaration of a local variable (`x := …` or `let x …`), asserts that the variable stays in
  its frame, and so does the allocation its initializer makes itself: a function literal's environment or an array
  literal's storage. It says nothing of what the variable points to later, such as the storage a `push` grows.
* `#noalloc`, before a module-level function or method, asserts that neither it nor anything it calls allocates on
  the heap. Every site the report lists counts, in the function and in everything it calls, the standard library
  included. A call of a function value counts too, unless the compiler knows which function it calls: a function
  literal or named function bound to a variable that is never assigned again, or passed to a parameter that the
  callee does not assign, in which case the callee is compiled for that function, as a generic function is for
  its type arguments. A generic function is checked in every instance the program uses, and so is each such copy.
  What a function returns counts at the call that puts it on the heap, not in the function that returns it.
  Storage on the local stack does not count, though it goes to the heap when the local stack is out of room. A
  `#noalloc` function can still be stopped by a collection another thread starts.

Neither directive changes where anything is allocated: deleting one only removes the check. Both are checked in the
program that `main` starts and in the test program, so a function that neither reaches is not checked.

## Benchmarks

`benchmarks/run.sh [name ...]` builds and times each benchmark in Cooper (as built by default, and with
`--release`, which compiles it with `clang -O2`), Go, and Java when a JDK is installed, reporting the best of three wall times and the peak
resident memory. Every implementation prints the same output. The runtime is always optimized, so an unoptimized
build pays only for its own code: 1.2x to 2x the time of `--release`, and 4.4x on `results`. With `--release`, Cooper
takes 1.1x to 1.2x Go's time on the tree benchmarks, 2x on `strings`, 0.6x on `scattered`, 0.8x on `results`, and
1.1x on `variable_results`. The unoptimized `scattered` is faster
than its `--release` build: its frames keep more stale pointers, so more survives each collection (108 to 151 MiB
against 82 to 85 MiB at the end), the heap goal grows with it, and it collects 54 to 61 times instead of 84 or 85,
with a peak heap of 290 to 310 MiB instead of 170 to 180 MiB.

Apple M5 with ten cores, Go 1.27, and Cooper with one processor per core:

| Benchmark | Cooper (unoptimized) | Cooper (`--release`) | Go |
|---|---|---|---|
| `binary_trees`: 33M short-lived 16-byte nodes, one 8 MB long-lived tree | 0.43 s, 23 MiB | 0.34 s, 22 MiB | 0.30 s, 28 MiB |
| `live_heap`: 128 MB live tree, 50M short-lived allocations | 0.62 s, 265 MiB | 0.50 s, 263 MiB | 0.43 s, 276 MiB |
| `strings`: building, joining, and splitting 1.2M small strings | 0.33 s, 11 MiB | 0.17 s, 7 MiB | 0.09 s, 10 MiB |
| `scattered`: 3M-node random graph, 120M short-lived allocations | 2.08 s, 297 MiB | 2.32 s, 184 MiB | 4.11 s, 185 MiB |
| `results`: 100M fresh `Vec3^` and 24M fresh `Token^` from constructors, each read and dropped by the caller | 0.82 s, 11 MiB | 0.18 s, 11 MiB | 0.22 s, 17 MiB |
| `variable_results`: 10M each of a grown array, a formatted string, and a closure returned and dropped by the caller | 0.89 s, 1 MiB | 0.61 s, 1 MiB | 0.55 s, 11 MiB |

In `results` every constructor's result stays in its caller's frame, so nothing is allocated on the heap in the
loops. Go keeps the `Vec3` results on its stack only by inlining the small constructors; its lexer's `next` is not
inlined, so each token is allocated on the heap. In `variable_results` the results are on the caller's local stack,
which each pass of its loop frees; Go allocates them on the heap. In `strings`, the strings stay on the heap, since
a string appended to an array escapes whatever happens to the array.

Marking works a span at a time, after Go's Green Tea collector ([Garbage Collector](./garbage-collector.md)). On
`scattered`, where tracing jumps around memory, this makes marking 2.6x faster than scanning object by object. On
the tree benchmarks a collection costs about 6 ns per object, the cost of chasing pointers across a heap bigger
than the cache. Objects allocated while marking survive the cycle, so a heap that is mostly garbage is
collected more often than its live bytes alone would need.

The write barrier costs little with `--release` (best of five alternating runs against a build without it): nothing
measurable on `binary_trees`, `strings` and `alloc_parallel`, and 4% on `live_heap` and `scattered`. That includes the
shading the barrier does while marking runs (three fifths of the time on `scattered`), and code layout alone moves
times by a few percent. Unoptimized builds pay for the inline flag test: 2 to 5% on every benchmark, 4% on
`alloc_parallel`, which stores two pointers into every tree node it allocates.
Pushing into spare capacity writes only the array's length, and a store that initializes a fresh object needs no
barrier, so neither pays for one. Because stacks are scanned conservatively, extra frame slots can retain stale pointers and change the
number of collections noticeably.

## Threads

`benchmarks/threads.coop` (with a Go version, run with one OS thread) measures the scheduler. Cooper `--release` with
`COOPER_THREADS=1`, Go 1.27, Apple M5:

| Measure | Cooper | Go |
|---|---|---|
| 5M switches between two threads | 0.11 s (22 ns each) | included below |
| 1M short-lived threads, in bursts of 1000 | 0.10 s (0.1 µs each) | included below |
| 100k threads alive at once, each holding a stack | 0.73 s, 1.65 GB | included below |
| All three | 0.95 s | 0.51 s |

The memory is the cost of the design: a stack is at least one page, 16 KiB on this machine, against Go's 2 KiB.
Time is mostly the kernel zero-filling those pages. With one P per core (ten here) all three take 0.78 s.

The safe-point polls the collector needs (a load and a branch at every function entry and loop iteration) cost
little where the work is in calls, and most in tight loops they keep LLVM from rewriting: `strings` with `--release` takes
0.18 s with them and 0.17 s without.

`benchmarks/alloc_parallel.coop` has 8 threads each allocate 33M short-lived 16-byte nodes (`--release`, Apple M5, ten
cores; Go's version is not written). Each P allocates from its own spans without a lock: 2.5 s with one P, 0.81 s
with four, 0.74 s with ten. Beyond four Ps, a collection of the 4 MiB heap every few milliseconds limits the gain; with
collections made rare (`COOPER_HEAP_GROWTH=5000`) eight Ps take 0.57 s.
