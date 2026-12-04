# RC-027 · A fact waits in one recompute at a time

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

A delete, and a restore from the trash, queue one `reattest_facts` task with the facts it can move
(RC-010, RC-021, RC-026). Every push of the same document queues another, and nothing looks at the
tasks already waiting. On the internal cluster on 2026-12-03 one fact was in 10,139 of the 17,178
waiting tasks of its base. Each of them recomputed it from all of its evidence. A waiting task has
read nothing yet, so every copy after the first recomputes the same evidence again.

## Decision

**A delete or a restore leaves a fact out of the task it queues when an untried task of the same base
already waits with it.** That task reads the evidence when it runs, after this commit, so it sees
what this delete or restore changed.

- Only tasks that wait (`queued`) and have never been tried count: `attempts = 0` and no
  `last_error` (a failed task put back by hand starts again at 0 attempts but keeps its error). A
  running task may have read the evidence already, and a task that failed once may fail for good,
  so neither takes over a fact.
- Among the facts this delete or restore recomputes, a typed row (materialized or implied) and the
  source statements it follows form one group, and so do the facts on one uniqueness timeline. A
  group is left to a waiting task only when one task holds all of it. One task recomputes the
  statements before the rows that follow them, and every fact of a timeline before it tidies that
  timeline. Split across two tasks that run in either order, a row could read a statement's old
  witness, or a tidy could rewrite a fact that is not yet recomputed into a new row that the other
  task does not know.
- For each group one waiting task is enough. That one task is locked `FOR SHARE` until the delete
  or restore commits. A worker's claim skips a locked row (`FOR UPDATE SKIP LOCKED`), so it does not
  start before this commit. A task being claimed right now is skipped here (`SKIP LOCKED`), and the
  next waiting task, or the new one, takes the group. Locking every waiting task that names a fact
  would lock thousands of rows per push while the old queue drains.
- When every group already waits, no task is queued.
- A direct delete or restore still recomputes all its facts before it returns and then removes its
  task, as before (RC-010). Its task is marked `inline` and never takes over another delete's or
  push's facts: once its recompute has read the evidence, nothing would run them again. If the
  request stops before that, the task stays queued for a worker, as before.
- Migration 9022 adds a GIN index on the fact list of waiting `reattest_facts` tasks, so the lookup
  reads only the tasks that name one of the facts.

## Consequences

- The waiting queue holds each fact once, plus at most the tasks that were claimed while it was
  queued. A burst of pushes of the same document queues one recompute instead of one per push.
- Two deletes that both find nothing waiting can still queue a fact twice, as before. That costs a
  repeat recompute but loses nothing. A group that is split across waiting tasks is queued again
  as a whole.
- A delete or restore runs two more queries inside its transaction: one reads the typed-row links
  among its facts, one looks up a waiting task per group (under a millisecond per group in the lab
  with 18,000 waiting tasks). It holds a share lock on at most one waiting task per group until it
  commits, so a worker leaves those tasks alone for that time.
- Migration 9022 builds the index on `jobs` (`CURRENT_SCHEMA_VERSION` 136). Like 9021 it is not built
  concurrently and holds writes to `jobs` while it builds, so no task is queued or claimed during that
  time: 15 seconds in the lab for 18,000 waiting tasks of 281 facts each (374 MB). Rolling back means
  a forward migration that drops it.
- Tasks that were queued before this change still each run once, until RC-031 leaves each fact in one of them.
- A recompute that tidies a timeline can rewrite a fact it did not recompute into a new row, and a
  task still waiting with the old id then misses the new row. That was possible before this change
  between any two tasks on one timeline; resolving rewritten ids before a recompute is a separate
  change.
- No model calls.
