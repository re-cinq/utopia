# RC-025 · A job that kills the process is not taken up forever

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.
>
> *Revised 2026-12-10 by [RC-051](RC-051-a-paused-worker-checks-the-pool-and-a-job-has-a-time-limit.md): a job whose handler never finishes is stopped at its kind's time limit and recorded as failed, so it spends an attempt like any failure and gives its slot back.*

## Context

On the internal cluster on 2026-12-02 (re.67, then re.68) the app pod was killed at its 8Gi
memory limit about a minute after each start, from shortly after 11:01 UTC until 12:01 UTC; the
re.68 pod alone restarted 10 times. Search, pushes and the coverage mirror failed meanwhile.
Read on the cluster:

- Seven `materialize_inferences` jobs for one base (the largest) existed at once. Five were
  inserted at 11:00:59 UTC within four milliseconds, two at 11:01:18. Each run reads the whole base;
  alone it took 57 s on average that day (32 runs, 117 s at most).
- The inserts came from `reattest_facts` workers: each one, when done, queues an inference run for
  its base with `enqueue_unless_queued` (RC-021, RC-022). That check is a `NOT EXISTS` and an
  insert in one statement, which does not see a twin a concurrent caller has not committed yet;
  with 24 workers finishing together, several callers inserted.
- On every start the worker's orphan reclaim set every running job back to `queued`. The claim
  counts an attempt, but a job that kills the process never reaches the branch that fails it at
  its budget: the seven jobs reached 18 attempts with a budget of 3, claimed together on every
  start (16 `prune_superseded` jobs too, up to 16 attempts).
- Marking six of the seven `failed` by hand (11:55 UTC) ended the loop: the seventh ran alone in
  54 s and the pod has been up since.

## Decision

**Three guards, each against one part of the loop.**

1. **The reclaim keeps the budget.** `jobs::reclaim_orphans` fails a running job whose attempts have
   reached `max_attempts`, with a `last_error` that says the process stopped on attempt n of m,
   and queues the rest as before. A job that kills the process three times is out. What the
   handler would have closed on its own error, the reclaim closes instead:
   - a source sync: its open sync runs (they belong to a process that is gone), and, unless another
     sync of the source is queued, the source's status as a failed sync at this time, as
     `finish_sync` records one. The scheduler and "sync now" skip a running source, and a source is
     due again only after its interval, so a sync that kills the process does not get a fresh budget
     at once. The checkpoint is not touched.
   - an extraction (`extract_document`, `extract_statements`): its document's graph status, to
     `failed` with the reason, unless another extraction of the document is queued;
   - a processing (`process_document`): its document's status, to `failed` with the reason (the
     library offers "process again" for a failed document), unless another processing is queued.

   A document whose extraction and processing are both given up gets both statuses in one update.
   A payload whose id is not a UUID skips only that closing; the job is still failed or queued, so
   one bad row cannot roll back the whole reclaim.
2. **Queuing one job is atomic.** The guarded enqueues (`enqueue_unless_queued(_tx)`,
   `enqueue_unless_pending`, `enqueue_unless_queued_after`, `enqueue_queued_once_tx`) first take a
   transaction advisory lock on kind and payload (without `deferred_since`, as the twin check). A
   second caller's statement then starts after the first committed and sees its row.
3. **One inference run per base at a time.** The `materialize_inferences` handler defers for 30 s
   when a run of the same base that was claimed before it is still running
   (`jobs::running_twin_before`, ordered by claim time, then id). Deferring gives the attempt back.
   The id alone is not the start order: a claim takes the earliest `run_at`, and an older job may be
   waiting out a backoff while a newer one starts. The order is total, so of two runs that check at
   the same moment exactly one goes ahead.

One queued inference run behind a running one stays allowed: it reads the attestations the
running one may have missed (RC-021).

## Consequences

- Tests: a reclaim fails the jobs at or over budget and queues the others; a stopped last sync
  closes its run, and releases its source as synced now without moving the checkpoint unless
  another sync of the source is queued; a stopped last extraction or processing fails its document
  unless another one of it is queued, both at once for one document; a payload id that is not a
  UUID does not stop the reclaim; 48 concurrent callers queue one job once (without the lock 3 were queued in the
  counter-check); an inference run waits for a run of its base claimed before it, also when that
  one has the higher id; another base or kind does not.
- A job that is running when the pod is replaced (a rollout, not a crash) uses an attempt too; a
  long job replaced three times in a row now ends `failed` instead of looping. It is visible in
  the jobs list; an inference run is queued again by the periodic scan, other kinds by whatever
  queues them next.
- The per-base wait covers inference runs only. Other whole-base jobs (`materialize_typed`,
  `prune_superseded`) keep their own locks or none; a start can still claim several of them at
  once.
- Not covered here, each existing before this change: inference runs started directly, not as a
  job (`run_inference`, `settle_derivations`), are not serialized per base; a deferred inference
  job that goes back to the queue is not merged with a twin queued while it was claimed; a sync
  given up by the reclaim raises no `source.sync_failed` alert, its source shows the error.
- An inference run that waits behind an earlier one for more than an hour (`DEFER_WINDOW_SECS`)
  ends `failed` without having run; the base's next periodic run derives what it would have.
