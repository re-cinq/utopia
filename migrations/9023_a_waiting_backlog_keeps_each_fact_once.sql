-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent).
--
-- Queues one `compact_reattest_facts` task (RC-031). A worker runs it and leaves each fact in one waiting
-- `reattest_facts` task; the tasks queued before RC-027 each hold their facts, and on the internal cluster
-- on 2026-12-04 the 20,815 waiting tasks held 4.8 million fact entries for 2.5 million facts. This
-- migration changes no task itself and writes no table besides this one row.
--
-- Its run time is set before every waiting task, so a worker of its lane takes it next. Queued only when
-- a `reattest_facts` task waits, and only once: a second run of this file (an upstream copy under another
-- number) finds 9023 in `_sqlx_migrations` and queues nothing.
INSERT INTO jobs (kind, payload, max_attempts, run_at)
SELECT 'compact_reattest_facts', '{}'::jsonb, 3,
       LEAST(now(), (SELECT min(run_at) FROM jobs WHERE status = 'queued')) - interval '1 second'
 WHERE EXISTS (SELECT 1 FROM jobs WHERE kind = 'reattest_facts' AND status = 'queued')
   AND NOT EXISTS (SELECT 1 FROM jobs WHERE kind = 'compact_reattest_facts')
   AND NOT EXISTS (SELECT 1 FROM _sqlx_migrations WHERE version = 9023);
