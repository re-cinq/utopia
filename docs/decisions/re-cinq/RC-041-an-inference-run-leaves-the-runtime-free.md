# RC-041 · An inference run leaves the runtime free

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

`reasoning::materialize` reads every asserted fact of a base, then checks axioms and evaluates rules over them in memory.
That work runs as an async task on the server's tokio runtime, and it does not yield between the reads and while it
computes. The runtime has as many worker threads as the pod has CPUs; on the internal cluster that is two.

On 8 Dec, while one run read and processed 2.5 million facts, Utopia started no request for about 40 s: no token was
checked, its health check failed six times, and every coverage read of Lore gave up after 10 s. Jobs that wrote a status in
that time saw their statement take 11 to 13 s, measured from the client, while the database did nothing for them.

## Decision

**`reasoning::materialize` runs on a thread of the blocking pool (`spawn_blocking`), which drives the run with the
runtime's handle. The worker threads stay free to serve requests while it reads and computes.** ([validated by an_inference_run_leaves_the_runtime_free_to_serve](crates/utopia-store/tests/store/an_inference_run_leaves_the_runtime_free.rs#L31))

The run still uses the same connection pool and the same IO driver. All callers get it: the scheduled job and the direct runs
after a delete or a restore. A panic inside the run reaches the caller as before.

**The process runs one inference at a time, for every caller, from before the read until the run has really ended.** Each run
holds the whole base in memory, two overlapping runs on the large base were killed for memory ([RC-037](RC-037-a-cleanup-queues-its-derivation-run.md)),
and the blocking pool has many threads where the runtime had two. A scheduled run does not wait for the permit: without it the
job is deferred, so waiting runs hold no worker slot, and the switch it read stays the one it goes by. ([validated by a_run_whose_caller_stopped_waiting_writes_nothing](crates/utopia-store/tests/store/an_inference_run_leaves_the_runtime_free.rs#L77))

**A run whose caller stopped waiting writes nothing.** On its own thread a run goes on when a request handler is dropped; it
checks before its first write and again before it commits, and gives up, so no derived rows land without the handler's audit entry and graph event. ([validated by a_run_whose_caller_stopped_waiting_writes_nothing](crates/utopia-store/tests/store/an_inference_run_leaves_the_runtime_free.rs#L77))

## Consequences

- Requests and the health check are answered while a run computes. The run itself is not faster.
- Runs for different bases now wait for each other; a request that starts a run can wait for the one before it.
- A dropped request still holds its run's memory until the run reaches its first write. Rules for new axioms are still
  compiled by a dropped run, as before; they are the same rows the next run would write.
- Memory per run is unchanged: a run still holds the whole base. Streaming the facts and not re-reading the whole base on every run
  are separate steps.
- Other long in-memory work (`materialize::materialize` for typed rows) is not moved here.
