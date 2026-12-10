# RC-030 · Later lanes keep a slot

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.
>
> *Revised 2026-12-10 by [RC-051](RC-051-a-paused-worker-checks-the-pool-and-a-job-has-a-time-limit.md): the target concurrency the kept slots are counted from is first clamped to what the connection pool can serve (40 of 64 on a pool of 44, so 5 kept slots each).*

## Context

The worker claims queued jobs in `job_priority` order (migration 9018): lane 0 is intake without the
chat model (`sync_source`, `process_document`, `hydrate_rss_entry`, embedding and materialization
jobs), lane 1 is `resolve_time`, `prune_superseded` and `extract_statements`, lane 2 is everything
else, mostly model work (`align_phrases`, `align_types`, `govern`, `errata_review`) and
`reattest_facts`. A claim takes the lowest lane first, so a lane is claimed only while every lower
lane has nothing due.

On the internal cluster on 2026-12-03, lore-tests uploads kept lane 0 full all day: 25 jobs running
in lane 0, 1 in lane 1, none in lane 2. Lane 2 held 17,821 queued jobs on one base, and its oldest
job had waited about 24.6 hours (`utopia_jobs_queue_oldest_wait_seconds`).

## Decision

**Lanes 1 and 2 each keep one regular slot in eight.** `jobs::kept_for_later_lanes` is the target
concurrency divided by eight, rounded down: 3 each at 25 slots, 1 each at 8, none below 8. The
worker counts running jobs per lane (the claim returns the lane). Before a regular claim, it looks
at lane 1, then lane 2: the first that runs fewer jobs than it keeps is claimed from alone
(`job_priority(kind) = n`, an index condition). When lane 1 keeps a slot but has nothing due, lane
2 is tried for its own. Otherwise, and when the kept lane has nothing due, the claim takes the
lowest lane first, as before.

Lane 0 keeps every other regular slot and the two slots of the no-chat lane (`NO_CHAT_LANE`). A
kept slot is not left empty: when its lane has nothing due, lane 0 takes it.

Slots are kept only while lane 0 runs something. A worker that runs nothing, at start or while memory
is short and it takes one job at a time, claims in plain priority order, so intake still comes
first there. A finished job leaves its lane count before its slot, so the claim loop never sees a
free slot that its lane still counts.

Age-based priority was the other option. It would also let lane 2 pass lane 0 under a flood, but how
many slots that takes depends on queue ages, which is harder to bound for model use. A fixed share
bounds it.

## Consequences

- Lane-2 work runs while lane 0 is busy: 3 slots are kept for it at 25, 1 at 8. That is a share
  kept against competing work, not a cap: when lanes 0 and 1 have nothing due, lane 2 takes more
  slots, as before.
- Model calls: while lane 0 is busy, lane 2 now runs on its kept slots, where it had none. The calls
  per hour are those slots times the calls one job makes per hour. They come from work that was
  queued anyway, which no longer waits for lane 0 to empty; no new work is created. `reattest_facts`
  makes no model calls.
- When memory or connections allow fewer tasks than the target, the short lane that runs fewer goes
  first, so lanes 1 and 2 both move on.
- A regular claim makes up to two more indexed lookups while a kept lane runs short.
- A worker with fewer than eight slots keeps the plain priority order.
- No migration.
