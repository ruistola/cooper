# Concurrency

The model follows Go: cheap green threads, no function colors, shared memory with explicit synchronization.
Communication follows Concurrent ML: blocking operations are first-class events. `thread` is the only language
construct; everything else is in `std.sync` (`crates/cooper-frontend/std/sync/sync.coop`) and `std.threads`.

## Threads

```
thread worker(id, &group)          # a function
thread account.deposit(50)         # a method
t := thread fetch(url)             # the handle, a Thread
```

* `thread` takes a call. The callee and arguments are evaluated at once; the call runs later, and its result is
  discarded.
* The value is a `Thread` (`struct Thread { id: i64 }`, always in scope). The main thread is 0.
* Variables the thread may use later, such as one whose address was passed, move to the heap automatically.
* Threads run in parallel, by default one OS thread per core (`COOPER_THREADS`). When `main` returns, the program
  ends, unless a module has a `deinit`: then other threads still running are a panic
  ([Initialization and finalization](./modules-and-projects.md#initialization-and-finalization)).
* A thread switches when it blocks, yields (`threads.yield()`), or sleeps (`threads.sleep(ms)`), and is preempted
  after 10 ms if others are waiting.
* A blocking C call does not hold up other threads or the collector.
* If every thread is blocked, the program stops with a deadlock error (not when C callbacks are registered, since C
  may call in at any time).

## Synchronization

| Type in `sync` | Use |
|---|---|
| `WaitGroup` | `add(n)`, `done()`, `wait()` |
| `Mutex` | `lock()`, `tryLock()`, `unlock()` |
| `Atomic` | an `i64`: `load`, `store`, `add`, `compareAndSwap` |
| `Channel T` | `sync.channel(n)` buffers `n` values; `0` is unbuffered. `send`, `recv` (a `Maybe`, `None` once closed and empty), `close` |
| `Latch` | one-shot broadcast: `release`, `released`, `releasedEvent` |
| `ThreadGroup` | structured concurrency, below |

```
let ch: sync.Channel i32 = sync.channel(4)
thread produce(&ch)
while ch.recv() is Some(v) do use(v)
```

These are used through their addresses and must outlive the threads using them; `&` on a local arranges that.

## Events

An `Event T` describes an operation with a result `T`; nothing happens until a thread waits for it. Each blocking
operation `x()` is `sync.wait(xEvent())`. Because events are values, functions can return them and callers can
combine them, which Go's `select` cannot.

| Function of `sync` | Event |
|---|---|
| `wait(e)` | blocks until one operation in `e` commits; gives its result |
| `choose(e1, e2, ...)` | the first to commit; a random one among those ready |
| `wrap(e, f)` | `e`, with `f` applied to the result |
| `guard(f)` | the event `f()` returns, with `f` run at each wait |
| `withNack(f)` | as `guard`, and `f` gets an event that commits if the wait chooses something else |
| `after(ms)` | commits `ms` after the wait begins |
| `doneEvent(t)` | commits when thread `t` finishes |
| `inputEvent(fd, poll)` | input from a file descriptor; the building block of `std.io`'s read events ([Reads as events](./io.md#reads-as-events)) |
| `always(v)`, `never()` | commits at once; never commits |

```
reply := sync.wait(sync.choose(
    sync.wrap(results.recvEvent(), func(r: Maybe i32): string { return "got {r}" }),
    sync.wrap(sync.after(500), func(late: ()): string { return "gave up" }),
))
```

Exactly one operation of a `wait` commits. `withNack` lets a server notice a client that gave up waiting.

## Thread groups

A `ThreadGroup` owns the threads started through it, so none outlives the code that waits for it:

```
let group: sync.ThreadGroup
defer group.wait()
for url in urls do group.start(func() { fetch(url, &group) })
```

* `wait()` returns the first failure, if any. `fail(message)` records one and cancels; `cancel()` cancels.
* Cancellation is cooperative: threads check `cancelled()` or wait on `cancelledEvent()`.
* Nothing enforces the `wait`; `defer` it right after the declaration.

## Memory model

A data race (two threads accessing one variable without synchronization, at least one writing) is a bug the
language neither prevents nor detects. As in Go, a race on a multiword value (string, array, sum type) can tear it,
and a torn sum type can break memory safety. Each `io.print` writes its text whole.

## Stacks

Each thread has its own stack, a lazily committed 8 MiB reservation (`COOPER_STACK_KIB`), so a shallow thread costs
one page and a deep one has the room of an OS thread. Stacks never move. Overflow stops the program with
`panic: stack overflow in thread N`. Scheduler and stack design: [Runtime](./runtime.md#scheduler).

## Not yet

`RWMutex`, `Once`, an event form of `Mutex.lock`, nested cancelling groups, timers beyond `sleep` and `after`.
