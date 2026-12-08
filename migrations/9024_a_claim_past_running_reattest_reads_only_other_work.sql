-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent).
--
-- While a worker runs its share of `reattest_facts` tasks (RC-040), a claim passes over that kind. With
-- only `jobs_priority_claim_idx` it would still read every queued reattest task due before the next other
-- task, at each claim: more than 17,000 waited on the internal cluster on 2026-12-03. This index holds the
-- queued tasks of every other kind in claim order, so such a claim reads only those. Its last key, `id`, is
-- in that claim's order too and not in `jobs_priority_claim_idx`, so the planner takes this index for it.
--
-- Not CONCURRENTLY: same reason as 9013.
CREATE INDEX IF NOT EXISTS jobs_priority_claim_other_than_reattest_idx
    ON jobs (job_priority(kind), run_at, id)
    WHERE status = 'queued' AND kind <> 'reattest_facts';
