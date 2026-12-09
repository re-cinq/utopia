-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent).
--
-- A `reattest_facts` task recomputes the witnesses of a few hundred facts (RC-010, RC-044). Both of its
-- witness `UPDATE`s read every evidence row of those facts for `document_id` (and, for open statements,
-- `doc_version` and `attested_at`), which `fact_evidence_pkey (fact_id, chunk_id)` does not hold.
-- So each row was fetched from the table: on the internal cluster on 2026-12-09 one task's own-witness
-- read was planned at about 414,000 rows, scattered over a 21 GB table, and single statements waited
-- 4 to 6 minutes on `DataFileRead`. This index holds those columns beside the key, so the read is an
-- index-only scan in key order. `attested_by` is left out: it is free text of any length, and a B-tree entry,
-- included columns too, has a size limit; the open step reads it for the one row it picks.
--
-- Not CONCURRENTLY: same reason as 9013. On a large base, build it by hand first with
-- `CREATE INDEX CONCURRENTLY IF NOT EXISTS …` (same definition); this file then changes nothing.
-- A concurrent build that failed leaves an invalid index that `IF NOT EXISTS` skips: drop it before
-- building again.
CREATE INDEX IF NOT EXISTS fact_evidence_witness_idx
    ON fact_evidence (fact_id, chunk_id) INCLUDE (document_id, doc_version, attested_at);
