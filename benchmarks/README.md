# Benchmarks

`benchmarks/run.sh [name ...]` builds and times each benchmark in Cooper (unoptimized and `--release`), Go, and
Java where a version and a JDK exist, reporting the best of three wall times and the peak resident memory. Every
implementation prints the same output. `pair.sh` runs two builds alternately for A/B comparisons.

## Results

Measured 2026-12-02 on an Apple M5 (ten cores) with Go 1.27, one processor per core. Rerun before relying on them.

| Benchmark | Cooper (unoptimized) | Cooper (`--release`) | Go |
|---|---|---|---|
| `binary_trees`: 33M short-lived 16-byte nodes, one 8 MB long-lived tree | 0.43 s, 23 MiB | 0.34 s, 22 MiB | 0.30 s, 28 MiB |
| `live_heap`: 128 MB live tree, 50M short-lived allocations | 0.62 s, 265 MiB | 0.50 s, 263 MiB | 0.43 s, 276 MiB |
| `strings`: building, joining, and splitting 1.2M small strings | 0.33 s, 11 MiB | 0.17 s, 7 MiB | 0.09 s, 10 MiB |
| `scattered`: 3M-node random graph, 120M short-lived allocations | 2.08 s, 297 MiB | 2.32 s, 184 MiB | 4.11 s, 185 MiB |
| `results`: 100M `Vec3^` and 24M `Token^` returned by constructors and dropped | 0.82 s, 11 MiB | 0.18 s, 11 MiB | 0.22 s, 17 MiB |
| `variable_results`: 10M each of a grown array, a formatted string, and a closure returned and dropped | 0.89 s, 1 MiB | 0.61 s, 1 MiB | 0.55 s, 11 MiB |

* `results` and `variable_results` allocate nothing on the heap in their loops: results are built in the caller's
  frame or local stack. Go keeps the `Vec3` results on its stack only by inlining.
* `strings` keeps its strings on the heap, since a string stored into an array escapes.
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
