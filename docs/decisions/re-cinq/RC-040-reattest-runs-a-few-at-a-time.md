# RC-040 · Reattest runs a few at a time

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

A `reattest_facts` task recomputes the witnesses of a few hundred facts after documents were
pushed, deleted or restored (RC-026, RC-033). Its `UPDATE`s read the evidence rows of those
facts and join them to their documents; a fact can have hundreds of thousands of evidence rows, so
the work reads mostly from disk.

The worker had no limit per kind: every free regular slot of lane 2 could take one. On 8 Dec,
after a burst of document pushes queued 246 of them in an hour, 18 ran at once, every one waiting on
`DataFileRead` or `BufferIO`, and each batch's first `UPDATE` ran for more than 35 minutes. The
interactive reads waited behind them: an entity search took 10 s and an entity's facts 30 s, past
Lore's 10 s limit for coverage reads.

## Decision

**A worker runs at most `REATTEST_AT_ONCE` (4) `reattest_facts` tasks at the same time. While four
run, a claim passes over that kind and takes the next due task of any other kind, even a later
one; when one of the four ends, whether it succeeds or fails, the next claim may take another.** ([validated by reattest_runs_a_few_at_a_time_and_other_work_takes_the_free_slots](crates/utopia-store/tests/reattest_runs_a_few_at_a_time.rs#L13), [a_full_reattest_share_passes_over_reattest_to_later_work](crates/utopia-store/src/jobs_claim_tests.rs#L103), [a_kept_lane_claim_passes_over_reattest_while_the_share_is_full](crates/utopia-store/src/jobs_claim_tests.rs#L136))

**A claim that passes over `reattest_facts`, from any lane or from lane 2 alone, reads only the queued tasks of other kinds, through
`jobs_priority_claim_other_than_reattest_idx` (migration 9024), not the reattest backlog queued
before them.** ([validated by a_claim_past_a_reattest_backlog_reads_only_other_work](crates/utopia-store/src/jobs_plan_tests.rs#L57))

The count is kept by the worker beside its lane counts (RC-030).

Four leaves most of the disk to the interactive reads and to other work, and still moves the
backlog. Tasks that wait on the disk are expected to gain little from running side by side, so the
drain should slow by less than the cut from 18 to 4; this is not measured yet. The number is a
constant, as `NO_CHAT_LANE` is.

## Consequences

- The reattest backlog drains more slowly after a large push. Witnesses (`attested_from`) of the
  affected facts stay at their old value for longer.
- Other heavy kinds (`materialize_inferences`, `prune_superseded`, `cleanup_missing`) are not
  limited here.
