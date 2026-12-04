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

- Base by base, it first notes which waiting, untried task (the tasks RC-027 counts: `queued`,
  `attempts = 0`, no `last_error`, not `inline`) holds which fact, with the task's place in the claim
  order (`run_at`, then id). It keeps the notes in a temporary table of its connection, indexed by fact,
  so each later step reads the holders of one fact in claim order instead of scanning `jobs`.
- Then it visits every such task once, the last to be claimed first, each in its own transaction under
  a `FOR UPDATE SKIP LOCKED` row lock. The task's facts split into the groups of RC-027 (a typed row with
  the statements it follows, the facts on one uniqueness timeline). A group with a typed row that follows
  source statements stays: moved ahead, the row could run before a waiting task that recomputes one of
  its statements and read that statement's old witness, because a statement's own recompute does not
  redo the rows that follow it. Any other group leaves the task when a task claimed before it still waits
  untried and holds all of the group. The first such task in claim order takes it.
- That task is locked `FOR SHARE` until this commit, as in RC-027, so no worker starts it in between.
  It reads the evidence when it runs, after this commit, so it covers every cause of the visited task,
  including a delete or a restore that left a group to it in the meantime. A task being claimed right
  now is skipped and the next waiting holder is tried.
- A task left without facts is removed. A task skipped because another transaction held it is tried once
  more at the end.
- A group only moves to a task claimed earlier, so it ends in the earliest waiting task that holds it.
- A task whose fact list is not a list of ids (a worker would fail on it) is left alone and takes no
  group over. A base whose pass fails is logged and the next base runs, so the task itself does not
  fail: a retry would be due only after the backlog it is meant to thin.
- Migration 9023 queues the task once. Its run time is set before every waiting task, so a worker of
  its lane takes it next. A second run of the file queues nothing while that task's row is left.

## Consequences

- The backlog shrinks to one entry per fact (on the internal cluster, from 4.8 to about 2.5 million),
  and a fact with hundreds of thousands of evidence rows is recomputed once instead of thousands of
  times. No model calls are added; recomputes are removed.
- A fact now waits in the earliest waiting task that held it. No recompute is delayed.
- The task reads every waiting fact list once to take its notes (one row per fact and task, 4.8 million
  on the internal cluster, in a temporary table), then the groups of each waiting task and one index
  lookup per group. In the lab, 20,000 tasks with 4.6 million entries took 139 seconds and left 2.1 million. It takes one
  lane-2 worker slot while it runs and locks one task, and the holders it hands groups to, at a time.
- `CURRENT_SCHEMA_VERSION` 138. The migration inserts one row into `jobs` and nothing else. Once it ran,
  an image without 9023 no longer starts against the database (RE-CINQ.md), so a rollback is a new
  build that keeps 9023, and the compaction cannot be undone: removed copies are not restored. Nothing
  is lost by that; a fact that has to be recomputed again is queued again by the next delete or restore.
- Tasks that a worker claimed while the compaction ran keep their facts, as before.
- Two tasks with the same `run_at` count in id order here, while a worker's claim does not order by id.
  The fact can then run with the other of the two, at the same due time.
- The migration guard knows only its own task's row, which the job cleanup removes after its retention.
  A later copy of the file would then queue the compaction once more; that run finds nothing to change.
- Typed rows that follow statements keep their copies. The facts that weigh most on the internal cluster
  are typed rows without source statements and are not affected.
- A group whose first fact sits in many earlier tasks that lack the rest of the group is checked against
  each of them. Those are timeline groups now; a cheaper lookup for them is a follow-up.
- Groups that overlap across tasks without one task holding all of them (a typed row with a different
  statement in each task) stay where they are, as in RC-027. The facts that weigh most on the internal
  cluster are typed rows of their own, with no statement and no timeline.
