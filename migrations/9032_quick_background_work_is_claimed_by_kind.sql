-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent). RC-059.
--
-- The slot kept for quick lane-2 work claims the earliest due task of each quick kind (`jobs::quick_claim_sql`). Read
-- through `jobs_priority_claim_idx`, such a claim would pass over every model task and extraction queued ahead of them
-- in lane 2, at each claim; extractions queue per document. This index holds only the queued quick tasks, by kind and
-- claim order, so each kind's earliest due task is one index read.
--
-- Not CONCURRENTLY: same reason as 9013. The index holds only queued rows of three kinds.
CREATE INDEX IF NOT EXISTS jobs_quick_claim_idx
    ON jobs (kind, run_at, id)
    WHERE status = 'queued' AND kind IN ('reattest_facts', 'narrow_reattest', 'cleanup_missing');
