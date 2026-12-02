# Benchmarks

`benchmarks/run.sh [name ...]` builds and times each benchmark in Cooper (unoptimized and `--release`), Go, and
Java where a version and a JDK exist, reporting the best of three wall times and the peak resident memory. Every
implementation prints the same output. `pair.sh` runs two builds alternately for A/B comparisons.

## Results

Measured 2026-12-02 on an Apple M5 (ten cores) with Go 1.27, one processor per core. Rerun before relying on them.

| Benchmark | Cooper (unoptimized) | Cooper (`--release`) | Go |
|---|---|---|---|
| `binary_trees`: 33M short-lived 16-byte nodes, one 8 MB long-lived tree | 0.44 s, 24 MiB | 0.36 s, 23 MiB | 0.29 s, 29 MiB |
| `live_heap`: 128 MB live tree, 50M short-lived allocations | 0.63 s, 264 MiB | 0.53 s, 261 MiB | 0.44 s, 275 MiB |
| `strings`: building, joining, and splitting 1.2M small strings | 0.07 s, 10 MiB | 0.05 s, 8 MiB | 0.08 s, 10 MiB |
| `scattered`: 3M-node random graph, 120M short-lived allocations | 2.11 s, 291 MiB | 2.38 s, 191 MiB | 4.19 s, 222 MiB |
| `results`: 100M `Vec3^` and 24M `Token^` returned by constructors and dropped | 0.86 s, 9 MiB | 0.16 s, 9 MiB | 0.22 s, 16 MiB |
| `variable_results`: 10M each of a grown array, a formatted string, and a closure returned and dropped | 0.63 s, 1 MiB | 0.40 s, 1 MiB | 0.54 s, 10 MiB |

* `results` and `variable_results` allocate nothing on the heap in their loops: results are built in the caller's
  frame or local stack. Go keeps the `Vec3` results on its stack only by inlining.
* `strings` allocates nothing on the heap: the strings appended to `parts`, and those `split` returns, are on the
  local stack until the pass of the outer loop ends.
* Unoptimized `scattered` beats `--release` because stale stack words keep more alive, so the heap goal is larger and
  it collects less often.

Longest stop of the world per collection (`--release`, ten processors; Go from `GODEBUG=gctrace=1`):

| Benchmark | Live heap | Cooper | Go |
|---|---|---|---|
| `binary_trees` | 10 MiB | 0.04 to 0.05 ms | 0.02 ms |
| `live_heap` | 140 MiB | 0.03 to 0.04 ms | 0.02 ms |
| `strings` | 1.2 MiB | 0.02 to 0.06 ms | 0.02 ms |
| `scattered` | 80 MiB | 0.10 to 0.14 ms | 0.7 to 1.4 ms |

Allocating threads are also held up by assists, at most 0.5 ms each, except when `scattered` grows its 3M-node array
far past the heap goal and waits 9 to 11 ms for the cycle to end.

## Threads

`threads.coop` measures the scheduler (`--release`, `COOPER_THREADS=1`; Go with one OS thread):

| Measure | Cooper | Go |
|---|---|---|
| 5M switches between two threads | 0.11 s (22 ns each) | |
| 1M short-lived threads, in bursts of 1000 | 0.10 s (0.1 µs each) | |
| 100k threads alive at once | 0.73 s, 1.65 GB | |
| All three | 0.95 s | 0.51 s |

The memory is the cost of a stack of at least one page per thread (16 KiB here, Go's 2 KiB).

`alloc_parallel.coop` has 8 threads each allocate 33M short-lived nodes: 2.5 s with one processor, 0.81 s with
four, 0.74 s with ten. There is no Go version.
