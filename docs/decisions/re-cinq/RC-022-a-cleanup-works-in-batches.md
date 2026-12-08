# RC-022 · A cleanup works in batches

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

`POST /kbs/{id}/sources/{source_id}/missing/cleanup` deletes every document of the source that is
marked missing (a tombstone only marks one) and returns when the last is gone. Each delete
(`documents::delete`) voids the document's facts, rewrites their timelines, recomputes the
attestations the delete leaves (RC-010: inside the call) and removes the document from the search
index; at the end one derivation run follows.

On the internal cluster on 2026-12-02 (re.66, after RC-020 and RC-021):

- The source `test-coverage` of the largest repository held 15,031 documents marked missing, 28,459
  deleted and 87,359 live. The marked ones are the old items left standing after the stable-parts
  change re-pushed every test; nothing deleted them.
- The caller's coverage mirror runs the cleanup after each test report and gives it 5 minutes (the
  import limit). Every attempt, one every five and a half minutes since 07:39 UTC, ended in "aborted
  due to timeout" at that limit while the pushes themselves (50 per burst, no lock waits, 0 blocked
  sessions in 5 minutes of sampling) succeeded. A mirror that fails is not counted as complete.
- The count of marked and of deleted documents did not move in 100 seconds: the request did not get
  through the backlog before its caller gave up, and a dropped request deletes no more.

## Decision

**A cleanup request deletes as much as its budget allows and says that more is left.**

- The request takes at most 500 documents (`CLEANUP_BATCH`) and keeps deleting for at most 45
  seconds (`CLEANUP_BUDGET`; at least one is always deleted). It answers `{"deleted": n, "more":
  bool}`; `more` is true when documents are still marked missing. A caller that wants the rest
  calls again; the caller that runs after each test report does so with its next report.
- A delete that waits (on a source or timeline lock) past the budget is dropped, which rolls its
  transaction back, and the batch ends with `more` set; the derivation run at the end of the batch
  is dropped after 60 seconds the same way. The request therefore answers within about two
  minutes, far inside its caller's 5.
- The deletes of a cleanup leave the attestation recompute to the `reattest_facts` task each one
  committed (`documents::delete_queueing_reattest`, as RC-021 does for a restore). `documents::delete`
  is unchanged.
- The `reattest_facts` task no longer runs a derivation itself: it queues one `materialize_inferences`
  run for the base unless one is already queued (RC-021 had it run one each, which a batch of 500
  would have turned into 500 full runs). Since RC-033 it queues one only when the recompute wrote
  something or its delete voided facts. The derivation run at the end of the batch stays in the
  request, so a cleanup still retires what its documents concluded (#875).

## Consequences

- A backlog drains over several calls instead of failing as a whole. The pace is what the budget
  allows per call; it was not measured per delete.
- Facts of a marked document stand until its delete runs, as before; with a backlog that is
  longer than it was meant to be, until the calls catch up.
- The reply gains a field. The web client shows a toast with the count when `more` is set.
- Listing the marked documents is a sequential read of the source's documents (6 to 8 seconds in
  the slow-statement log of 2026-12-02); it is done once per call and counts against the budget.
  An index for it is left out.

## Amendments

- 2026-12-08: [RC-037](RC-037-a-cleanup-queues-its-derivation-run.md). The derivation run at the end of a batch is no longer run in the request. The batch queues one `materialize_inferences` run of the base, so the request no longer waits up to 60 seconds for it. ([validated by a_cleanup_retires_what_its_documents_concluded](crates/utopia-server/src/api/sources_cleanup_tests.rs#L280))
