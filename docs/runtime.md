# Runtime

The runtime is C, linked into every program: `crates/cooper-llvm/runtime/` (`cooper_rt.c` entry point and
operations, `gc.c` allocator and collector, `sched.c` scheduler and stacks). Both the collector and the scheduler
follow Go's design closely; the header comments of `gc.c` and `sched.c` describe them in detail.

## Garbage collector

A non-moving tracing collector, modelled on Go's:

* **Allocator**: Go's arenas, pages, spans, and 67 size classes, with a per-processor cache so most allocations take
  no lock.
* **Precise heap, conservative stacks**: every allocation carries a compiler-generated type descriptor
  (`crates/cooper-llvm/src/gc.rs`) saying which words are pointers, including per-variant layouts of sum types.
  Stacks and registers are scanned conservatively, so a stale word can only retain extra memory.
* **Concurrent marking** between two short stops of the world (well under 1 ms on the benchmarks), on a quarter of
  the processors' time, plus idle processors.
* **Green Tea marking**: small objects are marked a span at a time, which helps when the heap is scattered in memory.
* **Hybrid write barrier** (Go's): a flag test before every store that may write a pointer outside the frame. Each
  stack is scanned once per cycle. C code that stores a Cooper pointer uses `cooper_store_pointer`.
* **Pacer** (Go's): the heap may grow by a percentage of the live heap (default 100%, minimum 4 MiB) before the
  next cycle, which starts early enough to finish at that goal. Allocating threads assist with marking in proportion
  to what they allocate.
* **Concurrent sweep**; free memory is returned to the OS.

Safe points are polls at function entries and loop back edges.

### Controls

`std.gc` (`crates/cooper-frontend/std/gc/gc.coop`), after Go's `runtime.GC` and `debug.SetGCPercent`:
`gc.collect()`, `gc.setGrowth(Some(n))` or `gc.setGrowth(None)` to turn automatic collection off, and `gc.stats()`.

## Scheduler

Go's G-M-P structure: `COOPER_THREADS` processors (Ps), each with a run queue, run by OS threads (Ms) with work
stealing. A monitor thread preempts long-running threads at safe points and hands the processor of a thread blocked
in C to another OS thread. A poller thread waits in `poll(2)` for input on the descriptors that threads wait to read
([Reads as events](./io.md#reads-as-events)), and wakes those threads to read it.

Stacks differ from Go's: each thread has a fixed virtual reservation, committed lazily by the OS, instead of a small
stack grown by copying. This keeps pointers into stacks stable and C calls cheap, at the cost of at least one page
per thread. The other end of the reservation holds the thread's local stack ([Storage](./memory.md#storage)), with a
guard page between them.

## Panics

A runtime error (overflow, an out-of-range index, stack overflow, …) is a panic. It prints
`panic: <error> at <file>:<line>:<column>` to stderr and ends the whole process with status 101, whichever thread
panicked.

* No program code runs on the way out: not `defer`, not a hook. Threads share memory, so code run after a panic
  could see data the panicking code left half-updated, or wait forever on a lock it held.
* A program must cope with cleanup that did not happen, such as a lock file left behind, as it must after being
  killed. Whatever started the process sees the status and stderr, as `cooper test` does with each test.

## Environment variables

| Variable | Effect |
|---|---|
| `COOPER_THREADS=n` | processors (default: one per core) |
| `COOPER_STACK_KIB=n` | stack reservation per thread (default 8192) |
| `COOPER_HEAP_GROWTH=n` or `off` | heap growth percentage (default 100), or no automatic collection |
| `COOPER_GC_STATS=1` | print collector statistics at exit |
| `COOPER_GC=trace` | print one line per collection |
| `COOPER_GC=stress` | collect at every allocation |
| `COOPER_GC=markstress` | keep marking on almost all the time |
| `COOPER_GC=poison` | fill freed memory with `0xDB` (also implied by the stress modes) |
| `COOPER_GC=checkmark` | after each mark, mark again serially and panic on any missed object |

Modes combine: `COOPER_GC=stress,checkmark`.

## Testing

* The golden-program harness (`crates/cooper-cli/tests/programs.rs`) runs each program unoptimized and with
  `--release`, and each build under stress and markstress with checkmark, on four processors. It also checks the
  LLVM IR for pointer stores without a write barrier.
* `gc_test.c` and `sched_test.c` test the collector and scheduler alone (`crates/cooper-llvm/tests/`), also under
  ThreadSanitizer.

## Known limits

* Conservative stack scanning keeps stale pointers alive, more in unoptimized builds.
* Objects allocated while marking survive the cycle, so a heap of mostly garbage collects more often.
* An allocation that takes the heap far past its goal makes the thread wait for the cycle to end (about 10 to 20 ms
  on `scattered`).
* Refills, large allocations, and sweeping share one heap lock.
