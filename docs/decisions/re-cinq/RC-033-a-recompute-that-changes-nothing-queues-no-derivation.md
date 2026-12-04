# RC-033 · A recompute that changes nothing queues no derivation

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

The `reattest_facts` task queues one `materialize_inferences` run for its base when it finishes,
unless one is queued already (RC-021, RC-022): a derivation reads the attestations the task just
recomputed. It did so after every run, whether or not the recompute wrote anything.

On the internal cluster on 2026-12-04 (re.75), with about 20,000 `reattest_facts` tasks waiting:

- The largest base (2.38 million typed edges, derivation interval 60 minutes) ran
  `materialize_inferences` back to back, a new run every 2.5 to 3.5 minutes, 62 runs in three
  hours, 129 s each on average.
- Each run loads every typed edge of the base (`reasoning::timed_edges`), which the planner does as
  a sequential scan of `facts` (4.5 GB heap, 21.6 million rows): 5 such scans in 45 seconds.
  `facts` was read from disk at 3.7 GB a minute, `fact_evidence`, which the recomputes need, at
  1.6 GB a minute. The recomputes waited on disk (`DataFileRead`, `BufferIO`).
- In a sample of 217 waiting recomputes of facts with their own witness, 215 left the witness as
  it was.

## Decision

**The task queues a derivation run only when its recompute wrote something.**

- `documents::reattest_facts` returns whether it wrote: a witness (either evidence step, or
  `sync_typed_attestation`), or a row a timeline rewrote or sent to review
  (`tidy_timelines_tx`).
- `documents::reattest_facts_task` is what the worker runs: the recompute, then
  `enqueue_unless_queued` for the base when it wrote something and the base derives.
- A push restore (`restore_queueing_reattest`, RC-021) left its own derivation to the task. The
  revived facts are premises again whether or not their witnesses move, so the restore now queues
  that run itself, in its transaction. When the recompute then moves a witness, the task queues
  another, as before.

## Consequences

- A backlog of recomputes that change nothing no longer drives derivation runs; the base's own
  interval still runs one. No model calls are added or removed.
- A push restore whose recompute moves a witness can get two derivation runs, one from the restore
  and one after the recompute, where it got one.
- A `reattest_facts` task that was left by a restore before this change and writes nothing queues
  no run; its base is derived at its next interval.
- `timed_edges` still reads the whole of `facts` for a large base on each run. That is left as it
  is.
