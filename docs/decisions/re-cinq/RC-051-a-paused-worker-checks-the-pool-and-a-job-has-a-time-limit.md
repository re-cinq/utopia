# RC-051 · A paused worker checks the pool, and a job has a time limit

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

The job worker shares one connection pool with the API. Before each claim its headroom gate
(`jobs::may_claim`, #115) reads the pool's counters: `free_connections` is the pool's maximum minus
its size plus its idle connections, and claiming pauses while fewer than `MIN_FREE_CONNECTIONS` (2)
are free. The pause and the resume were each logged once.

On the internal cluster on 2026-12-10, from 00:33 UTC, the worker claimed nothing for six and a half
hours. Its last line was "job claiming paused: too few free database connections free=0", and no
"resumed" followed. The loop kept going (it started the hourly prune of done jobs twice in that
time), so it stayed in the pause. The pool counted at least 37 more connections in use than the
database had backends for the app (7), and no session had been killed: futures that held
connections and never finished, or a size counter that did not go down. Nothing in the log or the
metrics showed that the pause was still going on.

Two more things made it worse:

- `worker_concurrency` was 64 against a pool of 44 connections. The regular slots and the two slots
  of the no-chat lane could hold more jobs than the pool has connections; only the gate stood
  between them.
- An `align_phrases` job waited eight hours in a blocking
  `pg_advisory_xact_lock(hashtext('typed_materialize'), …)` behind a long full recompute of its
  base, holding its slot and a connection. It was the last job that still waited for that lock:
  `materialize_typed` jobs already take it with a try-lock and defer (0051).

## Decision

**While claiming stays paused, the worker logs "job claiming still paused" once a minute, with the
reason, how long it has been paused, the pool's size, idle and maximum connections, and the jobs
running on the regular slots and on the no-chat lane.** ([validated by a_pause_is_reported_again_once_a_minute_has_passed](crates/utopia-store/src/jobs_stall_tests.rs#L11))

**The same numbers are exported as gauges: `utopia.db.pool.connections` (open, idle, max),
`utopia.jobs.worker.running` (regular, no-chat lane) and `utopia.jobs.claiming.paused`, the
seconds of the current pause, 0 while the worker claims.** ([validated by the_worker_gauges_report_the_pool_the_slots_and_the_pause](crates/utopia-server/src/telemetry_worker_tests.rs#L12), [a_worker_that_claims_reports_no_pause](crates/utopia-server/src/telemetry_worker_tests.rs#L49))

**The regular slots are clamped to what the pool can serve: at most the pool's maximum, less the
connections kept free and the no-chat lane, and at least one (`jobs::claim_cap`); 64 on a pool of
44 runs 40.** ([validated by concurrency_64_on_a_pool_of_44_is_clamped_to_40](crates/utopia-store/src/jobs_stall_tests.rs#L29), [a_concurrency_the_pool_can_serve_is_kept](crates/utopia-store/src/jobs_stall_tests.rs#L36), [a_pool_too_small_for_the_reserve_still_runs_one_job](crates/utopia-store/src/jobs_stall_tests.rs#L42))
The clamp is applied every round, where the worker reads `concurrency`, so a change in the system
settings is clamped too; each clamped value is logged once.

**A pause for connections is checked against the pool itself, not only its counters: at once when
nothing of ours is running, otherwise once the pause has lasted 30 s, and at most once every 5 s.**
([validated by a_pause_with_nothing_of_ours_running_is_checked_against_the_pool_at_once](crates/utopia-store/src/jobs_stall_tests.rs#L48), [a_pause_while_jobs_run_is_checked_against_the_pool_after_30_seconds](crates/utopia-store/src/jobs_stall_tests.rs#L53), [the_pool_is_checked_at_most_once_every_5_seconds](crates/utopia-store/src/jobs_stall_tests.rs#L60))
**The check is a real `acquire` with a 2 s timeout. If a connection comes, it goes straight back and
the worker claims one job; if not, the pause goes on.** ([validated by a_paused_worker_claims_when_the_pool_has_a_connection](crates/utopia-store/tests/a_paused_worker_claims_when_the_pool_has_a_connection.rs#L16))
**Before it claims after such a check, the worker reads memory: the connection gate stops before
memory, so a check that found a connection claims nothing while memory is over its share and a job
of ours runs.** ([validated by a_probe_does_not_claim_while_memory_is_short](crates/utopia-store/tests/a_probe_does_not_claim_while_memory_is_short.rs#L19))
A memory pause is not checked against the pool: memory has no such counter to doubt.

**A job that needs the typed recompute does not wait for the base's `typed_materialize` lock.
`align_phrases` calls `materialize::materialize_or_queue`: it recomputes when it gets the lock, and
otherwise queues a `materialize_typed` job of the base, unless one is queued already, and goes on at
once.** ([validated by a_busy_recompute_is_left_to_a_queued_job](crates/utopia-store/tests/store/a_busy_recompute_is_left_to_a_queued_job.rs#L9), [two_busy_recomputes_queue_one_job](crates/utopia-store/tests/store/a_busy_recompute_is_left_to_a_queued_job.rs#L49))
The queued job reads the binding when it runs, after the run that holds the lock, so nothing the
alignment decided is left unprojected. The blocking `materialize::materialize` stays for tests; no
job calls it.

**Each job runs within a time limit by kind (`jobs::time_limit_for`): 24 h for `materialize_typed`
and `align_phrases`, 12 h for other work over a whole base or source, 6 h for everything else.** ([validated by the_full_recompute_gets_24_hours_whole_base_work_12_and_other_work_6](crates/utopia-store/src/jobs_stall_tests.rs#L67))
**Past it, for a kind that may be aborted, the worker aborts the handler's task and waits until its future is dropped, so a
connection it held goes back to the pool and its transaction rolls back. The job is recorded as
failed with "job exceeded its time limit of N s", the ordinary backoff and attempt budget apply, and
its slot is free for the next job.** ([validated by a_job_past_its_time_limit_fails_and_frees_its_slot](crates/utopia-store/tests/a_job_past_its_time_limit_fails_and_frees_its_slot.rs#L23))
**Only kinds checked to leave nothing behind are aborted (`jobs::aborts_at_time_limit`):
`materialize_typed`, `materialize_inferences` and `reattest_facts`, whose writes run in
transactions under transaction-level locks or batches a later run takes up again, and which hold no
session lock and set no status row. Every other kind, and any kind added later, is logged once past
its limit as "job over its time limit" with its id, kind and limit, counted, and left to finish,
because an unchecked abort could leave a session advisory lock on the pooled connection (every later
run of the base would skip as "already running") or a status row in progress until the next
start.** ([validated by only_kinds_checked_to_leave_nothing_behind_are_aborted](crates/utopia-store/src/jobs_stall_tests.rs#L84), [a_job_that_holds_a_lock_runs_past_its_time_limit](crates/utopia-store/tests/a_job_that_holds_a_lock_runs_past_its_time_limit.rs#L13))

The limits only free futures that hang; they are not speed targets. A limit below a job's real run
time would stop it on every attempt, so it would never finish. The full `materialize_typed` of the
largest base currently runs for more than 8 h, most of it in the source cleanup, and `align_phrases`
ends with that recompute, so both get 24 h until that step is faster. Other whole-base work gets
12 h; model work, an extraction of a large document included, and per-document intake get 6 h.

## Consequences

- A pause that does not end is visible: a WARN line a minute and a gauge that keeps rising.
- When the counters are wrong but the pool has connections, the worker claims one job per check, so
  at least one job every 5 s. It does not claim at full speed until the counters show room again.
- With 64 configured and a pool of 44, 40 regular slots run; the slots kept for lanes 1 and 2
  (RC-030) are 5 each instead of 8. The system settings still show the configured number.
- A job past its time limit uses an attempt like any failure. A run that truly needs longer than its
  kind's limit now fails after its attempts instead of running on; `time_limit_for` is the place to
  raise it. The limits are chosen far above every run seen so far. The handler wrapper in `main` (alerting, job metrics) does not run for a job stopped
  this way; the worker's own "job execution failed" line does.
- A hung job of a kind that is not aborted still holds its slot; the "job over its time limit" line
  and the restart's reclaim (RC-025) are what end it. A kind joins the aborted ones only after its
  handler was checked for session locks and status rows set outside a transaction.
- An abort takes effect at the handler's next `.await`. A handler stuck in code that never yields is
  not stopped; the worker then gives the slot back after 10 s and logs an error. A statement the
  dropped future had sent may still run on the server until it ends.
- `materialize_typed` jobs keep the bounded deferral of 0051: a defer gives its attempt back, but a
  job still deferred an hour after its first defer (`DEFER_WINDOW_SECS`) backs off and spends its
  budget like any failure. A recompute queued behind a run that holds the lock for longer than that
  can end `failed`; it stays visible and can be queued again. Lifting that bound would overturn
  0051's "no infinite hidden retry" and is not done here.
- No migration. No new model calls.
