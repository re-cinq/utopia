# RC-031 · A waiting backlog keeps each fact once

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

RC-027 keeps a new delete or restore from queuing a fact that already waits in an untried task. The tasks
queued before RC-027 still each hold their facts. On the internal cluster on 2026-12-04, 20,815 tasks
waited, with 4.8 million fact entries for 2.5 million facts. One typed fact with 291,987 evidence rows
was in 10,005 of them. Each copy recomputed the fact from all its evidence. The recomputes did not wait on
locks; they waited on reading `fact_evidence` (31 GB) from disk. About 20,000 fact recomputes finished
per hour however many tasks ran at once, so the backlog would have taken about three weeks.

## Decision

**A one-off task leaves each fact in one waiting `reattest_facts` task.** Migration 9023 queues a
`compact_reattest_facts` task when `reattest_facts` tasks wait. A worker runs it.

- It visits every waiting, untried task (the same tasks RC-027 counts: `queued`, `attempts = 0`, no
  `last_error`, not `inline`), base by base and newest first, each in its own transaction under a
  `FOR UPDATE SKIP LOCKED` row lock.
- The task's facts split into the groups of RC-027 (a typed row with the statements it follows, the
  facts on one uniqueness timeline). A group leaves the task when an **older** waiting, untried task of
  the same base holds all of it, the same rule a delete or a restore applies when it queues.
- Every cause of a waiting task committed before that task was queued. The older task has read nothing
  yet and reads the evidence when it runs, after this commit, so it covers them. It is held
  `FOR SHARE` until this commit, so no worker claims it in between; a task being claimed right now is
  skipped and the group stays where it is.
- A task left without facts is removed.
- A group only moves to an older task, and that task gives its own group (which holds the same links)
  only to one older still, so every group ends in the oldest task that holds it.
- The migration's row runs before every waiting task of its lane. It is not queued again while one
  waits or runs, and a second run changes nothing.

## Consequences

- The backlog shrinks to one entry per fact (on the internal cluster, from 4.8 to about 2.5 million),
  and a fact with hundreds of thousands of evidence rows is recomputed once instead of thousands of
  times. No model calls are added; recomputes are removed.
- A fact now waits in the oldest task that held it, which runs first. No recompute is delayed.
- The task reads the groups of each waiting task and looks up one older holder per group (the GIN index
  of 9022). It takes one lane-2 worker slot while it runs and holds one task row at a time.
- `CURRENT_SCHEMA_VERSION` 137. The migration inserts one row into `jobs` and nothing else. Rolling back
  needs no migration: the work is done or not; removed copies are not restored, and a fact that should
  run again is queued again by the next delete or restore.
- Tasks that a worker claimed while the compaction ran keep their facts, as before.
