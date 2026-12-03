-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent).
--
-- A delete or a push leaves a fact out of the `reattest_facts` task it queues when an untried task of
-- the base already waits with it (RC-027). That lookup runs in every such transaction and asks which
-- waiting tasks name any of the facts; without this index it would read the fact list of every waiting
-- task, and on the internal cluster on 2026-12-03 more than 17,000 waited.
--
-- Not CONCURRENTLY: same reason as 9013.
CREATE INDEX IF NOT EXISTS jobs_queued_reattest_facts_idx
    ON jobs USING gin ((payload->'fact_ids'))
    WHERE kind = 'reattest_facts' AND status = 'queued';
