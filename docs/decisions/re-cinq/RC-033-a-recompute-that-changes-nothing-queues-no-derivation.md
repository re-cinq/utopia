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

**The task queues a derivation run only when its recompute wrote something, or when one is owed.**

- `documents::reattest_facts` returns whether it wrote: a witness (either evidence step, or
  `sync_typed_attestation`), or a row a timeline rewrote or sent to review
  (`tidy_timelines_tx`).
- A delete that voids facts and a restore that revives facts owe a derivation whether or not a
  witness moves: the facts are premises no more, or again. Their `reattest_facts` task is marked
  `"derive": true`. When a waiting task took all the facts (RC-027), a task without facts is still
  queued to carry the mark. A new document date voids and revives nothing and sets no mark.
- `documents::reattest_facts_task` is what the worker runs: the recompute, then
  `enqueue_unless_queued` for the base, after the recompute's commit as before, when the recompute
  wrote something, the task is marked, or it is a second attempt (the first may have written and
  stopped before it queued the run).

## Consequences

- A backlog of recomputes that change nothing no longer drives derivation runs; the base's own
  interval still runs one. No model calls are added or removed.
- A push restore or a cleanup delete still gets its derivation after its recompute, as in RC-021
  and RC-022.
- A marked task that a waiting task relieved of its facts can run before that task; the run it
  queues then reads witnesses not yet recomputed, and the waiting task queues another when it moves
  one.
- A `reattest_facts` task queued before this change carries no mark. One left by a delete or a
  restore that writes nothing queues no run; every such cause was committed before derivation runs
  that have since read it, except in the minutes before the rollout, and the base's interval
  covers those.
- The compaction of RC-031 keeps a marked task, without facts, when it hands all of them on.
- Two cases wait for the base's interval where a waiting task used to queue a run by the way: a
  task that wrote, failed for good before it queued its run and was put back by hand (its attempts
  start again), and a recompute settled inside a caller that derives nothing itself, beside an
  unmarked waiting task of the same fact.
- `timed_edges` still reads the whole of `facts` for a large base on each run. That is left as it
  is.
