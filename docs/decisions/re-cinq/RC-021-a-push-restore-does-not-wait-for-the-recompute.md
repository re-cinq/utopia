# RC-021 · A push restore does not wait for the recompute

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

A push that names a document in the trash restores it (`ingest_sources`, then `documents::restore`).
The restore commits, then `settle_reattest` runs the `reattest_facts` recompute of the revived
facts' attestations inside the same call, so the caller gets its answer only when attestations and
timelines have caught up (RC-010). The same recompute is also committed as a queued task, which
`settle_reattest` deletes if no worker claimed it first.

On the internal cluster on 2026-12-01 (re.65, after RC-020):

- The recompute of one restore touches 93 to 587 facts (208 on average). Completed `reattest_facts`
  tasks in the last two hours took 38 s on average and 454 s at most; `UPDATE facts SET
  attested_from …` statements were seen running for 99 to 155 s.
- The caller of a push gives it 30 seconds and does not retry a timeout. Its coverage mirror counts
  a test report as mirrored only when no item failed. Test files are swept and pushed again with
  each report, so each report revives documents, and a report was never mirrored whole: the
  attempts every five minutes since 21:46 UTC all ended in "aborted due to timeout".
- After RC-020 the pushes are no longer held by the source row (no `source_sync_runs` insert shows in
  the slow-statement log), and 50 pushes per attempt arrive and finish without error.

## Decision

**A push that revives a document waits for the restore, not for the recompute.**

`documents::restore_queueing_reattest` is `restore` without the call to `settle_reattest`: it
commits the restore and returns. The `reattest_facts` task that `restore_tx` already committed with
the restore stays queued, and a worker runs it. `ingest_sources` uses it where a push finds its
document in the trash. A person's undo (`documents_routes`) and every other caller keep `restore`,
which still recomputes before it returns.

## Consequences

- The attestation of a revived fact moves a little later than the push's answer (when a worker
  claims the task, normally within seconds). Until then it holds the value the delete left, the
  same state a push already sees between the restore's commit and the end of its recompute.
- The task is no longer deleted by the push when it is still queued, so it always runs once. It
  recomputes only values that differ (RC-010), so a second run changes nothing.
- The queue gets one task per restore; 132 were created in the hour measured.
- `reindex` and `settle_derivations` still run inside the push after the restore; they were not
  measured and are left as they are.
- A restore still locks the timelines of its facts, so two pushes whose facts share a timeline wait
  for each other for the restore's own time.
