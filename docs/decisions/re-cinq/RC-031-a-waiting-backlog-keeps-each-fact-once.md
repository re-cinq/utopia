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

- Base by base, it first notes for every fact its **first holder**: the waiting, untried task (the
  tasks RC-027 counts: `queued`, `attempts = 0`, no `last_error`, not `inline`) that a worker claims
  first among those holding it, by the claim order (`run_at`, then id). It keeps the notes in a
  temporary table of its connection, so each later step is a key lookup and not a scan of `jobs`.
- Then it visits every such task once, the last to be claimed first, each in its own transaction under
  a `FOR UPDATE SKIP LOCKED` row lock. The task's facts split into the groups of RC-027 (a typed row with
  the statements it follows, the facts on one uniqueness timeline). A group leaves the task when one
  other task is the first holder of every fact in it, still waits untried and holds all of it.
- That holder is locked `FOR SHARE` until this commit, as in RC-027, so no worker starts it in between.
  It reads the evidence when it runs, after this commit, so it covers every cause of the task, including
  a delete or a restore that left a group to the task in the meantime. A holder being claimed right now
  is skipped, and the group stays where it is.
- A task left without facts is removed. A task skipped because another transaction held it is tried once
  more at the end.
- The first holder is never thinned itself: it is the first holder of the facts it keeps, and a group
  of its own that holds one of them stays. So every fact ends in the task a worker claims first.
- Migration 9023 queues the task once. Its run time is set before every waiting task, so a worker of
  its lane takes it next. A second run changes nothing.

## Consequences

- The backlog shrinks to one entry per fact (on the internal cluster, from 4.8 to about 2.5 million),
  and a fact with hundreds of thousands of evidence rows is recomputed once instead of thousands of
  times. No model calls are added; recomputes are removed.
- A fact now waits in the task that a worker claims first among those that held it. No recompute is
  delayed.
- The task reads every waiting fact list once to take its notes, then the groups of each waiting task
  and a key lookup per fact. It takes one lane-2 worker slot while it runs and locks one task, and the
  holders it hands groups to, at a time.
- `CURRENT_SCHEMA_VERSION` 137. The migration inserts one row into `jobs` and nothing else. Rolling back
  needs no migration: the work is done or not; removed copies are not restored, and a fact that should
  run again is queued again by the next delete or restore.
- Tasks that a worker claimed while the compaction ran keep their facts, as before.
- Groups that overlap across tasks without one task holding all of them (a typed row with a different
  statement in each task) stay where they are, as in RC-027. The facts that weigh most on the internal
  cluster are typed rows of their own, with no statement and no timeline.
