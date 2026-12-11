# RC-059 · Quick background work keeps a slot

> re:cinq fork only. Status: proposed. Upstream: not yet proposed. Amends [RC-030](RC-030-later-lanes-keep-a-slot.md).

## Context

RC-030 keeps one regular slot in eight for each of lanes 1 and 2, so a lane-0 delivery cannot leave them without a
slot. Lane 2 holds two kinds of work that take very different times. Measured on the internal cluster over the 24
hours to 11 Dec 2026 16:00 UTC, 95th percentile of the run time:

| Kind | Runs | p95 |
| --- | ---: | ---: |
| `govern` | 1,593 | 575 s |
| `align_types` | 2,121 | 394 s |
| `errata_review` | 140 | 366 s |
| `propose_ontology` | 880 | 310 s |
| `cleanup_missing` | 955 | 46 s |
| `reattest_facts` | 12,949 | 25 s |

On 11 Dec 2026 a lore-tests delivery queued about 8,300 lane-0 and lane-1 jobs between 15:25 and 15:45 UTC. Lane 2
kept 5 of 40 slots. One was held by an `align_types` run that had started at 13:10, and `govern` held about one and
a half more on average with runs of up to 27 minutes. From 15:35 to 15:48 lane 2 finished 38 jobs.
`reattest_facts` tasks of a few seconds waited up to 13 min 46 s, and `utopia_jobs_queue_oldest_wait_seconds`
stood above ten minutes in lane 2 for six bases, up to 14 minutes for re-cinq/lore-security.

## Decision

**While lane 2 keeps at least two slots and long tasks already hold all but one of them, the last kept slot takes
only quick tasks.** Quick are `reattest_facts`, `narrow_reattest` (the same work, RC-050) and `cleanup_missing`
(`QUICK_KINDS`). A claim for that slot reads only those kinds (`ClaimFrom::Quick`). When none is due, the slot is
not given to model work: the claim falls through to the priority order, as a kept slot with nothing due does under
RC-030, so a lane-0 delivery takes it.
([validated by the_last_kept_slot_of_lane_two_takes_a_quick_task_before_earlier_model_work](crates/utopia-store/src/jobs_claim_tests.rs#L928))

**A quick task does not wait for model work that lane 2 already runs beyond its kept slots.** Lane 2 can hold more
than it keeps: tasks it took in priority order before a delivery came. While lane 0 runs something, no quick task
runs and long tasks hold at least all but one of the kept slots, a regular claim tries quick tasks first, so the next
free slot goes to one instead of to the delivery. Lane 1's kept slot still comes first: when lane 1 runs fewer
tasks than it keeps, a due lane-1 task is claimed before the quick one, so the quick slot never takes lane 1's place.
([validated by the_last_kept_slot_of_lane_two_takes_a_quick_task_before_earlier_model_work](crates/utopia-store/src/jobs_claim_tests.rs#L928))

**The quick claim reads only quick tasks.** It takes the earliest due task of each quick kind through
`jobs_quick_claim_idx` (9032, by kind and claim order, queued quick tasks only), then the earliest of those, so model
work and extractions queued ahead of them in lane 2 are not read at each claim.
([validated by a_quick_claim_reads_only_quick_work](crates/utopia-store/src/jobs_plan_tests.rs#L182))

**With one kept slot there is nothing to split.** A worker with 8 to 15 slots keeps one slot for lane 2, and model
work keeps it, as before; otherwise a steady stream of quick tasks could leave model work without a slot, which is
what RC-030 was written against.
([validated by the_last_slot_kept_for_lane_two_is_for_quick_tasks](crates/utopia-store/src/jobs_claim_tests.rs#L910))

The worker counts running quick tasks as it counts running `reattest_facts` tasks (RC-040). The share of
`reattest_facts` still applies inside the quick slot: with four running, the quick claim reads only
`cleanup_missing`.

## Consequences

- Under a lane-0 delivery with 40 slots, model work in lane 2 gets four kept slots instead of five. Without a
  delivery nothing changes: kept slots only apply while lane 0 runs something.
- A quick task waits at most for one quick task ahead of it in that slot, not for model work.
- The list of quick kinds is fixed in code. A kind whose run time grows past a minute belongs in model work and should
  leave the list.
- Migration 9032 builds `jobs_quick_claim_idx` without `CONCURRENTLY`, as 9024 does: writes to `jobs` wait while it
  reads the table once at the deploy.
- A worker may run one task more in lane 2 than it keeps while a delivery runs (the quick one beside long ones it
  already ran). That slot comes from lane 0.
