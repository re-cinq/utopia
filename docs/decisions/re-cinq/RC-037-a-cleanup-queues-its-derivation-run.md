# RC-037 · A cleanup queues its derivation run

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

A cleanup of marked-missing documents (`POST …/missing/cleanup` and the `cleanup_missing` task,
RC-022, RC-024) deletes a batch and then brings the derived facts up to date (#875). It did so by
running the inference of the whole base inline, with a 60 s budget.

An inference run reads every live typed fact of the base into memory. The `materialize_inferences`
task lets only one run per base work at a time (RC-025), because several at once had already
killed the pod. The cleanup's inline run did not go through that task, so it ran next to it.

On the internal cluster on 2026-12-07 (re.77), on a base with 2.49 million live typed facts, five
cleanup tasks ran between 18:55 and 19:06 UTC. Twenty inline runs passed their 60 s budget. The
cancelled reads had already held up to 2.2 million rows each. At 19:07:01 and 19:07:04 two full
reads finished at the same time, and at 19:07:22 the pod passed its 8 GiB limit and was
OOMKilled. Twelve hours after the restart the pod used 2.6 GiB again, its idle level: the memory
was a peak, not a leak.

## Decision

**A cleanup batch that deleted a document queues one `materialize_inferences` run of the base,
when the base's switch is on, and does not run the inference itself; a run already queued is not
queued again.** ([validated by a_cleanup_queues_one_run_only_after_a_delete_with_the_switch_on](crates/utopia-server/src/api/sources_cleanup_tests.rs#L612)) ([validated by a_cleanup_retires_what_its_documents_concluded](crates/utopia-server/src/api/sources_cleanup_tests.rs#L280))

The queued run is a normal task, so the one-run-per-base guard of RC-025 applies to it: while an
earlier run of the base is running, it is deferred and reads nothing. ([validated by a_cleanup_retires_what_its_documents_concluded](crates/utopia-server/src/api/sources_cleanup_tests.rs#L280))

**A `materialize_inferences` run reads the base's switch again when it starts; switched off since it
was queued, or whose base was deleted since, it derives nothing, records no run and does not fail.** ([validated by a_queued_run_does_nothing_once_the_switch_is_off](crates/utopia-server/src/api/sources_cleanup_tests.rs#L553))

The inline run read the switch at the moment it ran. A queued run waits, and the switch can change
in between. The check sits in the one handler of every `materialize_inferences` run, so it covers the
runs the periodic scan and `reattest_facts` queue as well. ([validated by a_queued_run_does_nothing_once_the_switch_is_off](crates/utopia-server/src/api/sources_cleanup_tests.rs#L553))

## Consequences

- A cleanup no longer reads the whole base. Its request answers after the deletes, without the
  wait of up to 60 s for the inference. ([validated by a_cleanup_retires_what_its_documents_concluded](crates/utopia-server/src/api/sources_cleanup_tests.rs#L280))
- The derived facts follow a cleanup when a worker runs the queued task, not when the request
  answers. Until then, conclusions that rested on the deleted documents still show. ([validated by a_cleanup_retires_what_its_documents_concluded](crates/utopia-server/src/api/sources_cleanup_tests.rs#L280))
- A single `DELETE /documents/{id}` still runs the inference inline (`settle_derivations`). ([validated by a_cleanup_retires_what_its_documents_concluded](crates/utopia-server/src/api/sources_cleanup_tests.rs#L280))
  This record does not touch an undo or a revival by sync either; they handle one document at a
  time and were not seen in the incident. Moving them to the queue is a separate decision.
- A run the cleanup cannot queue is logged, and the request still answers the deletes it committed.
  The scheduled run and the recomputes the deletes queued bring the derivations up to date. ([validated by a_cleanup_answers_its_deletes_when_the_run_cannot_be_queued](crates/utopia-server/src/api/sources_cleanup_tests.rs#L671))
- The inference itself still reads the whole base at once. Reading it in portions is a separate
  change.
- The switch is read before the run records its start, not in the same statement. A switch turned
  off in the instant between the two still lets that one run go ahead, as before this change.
