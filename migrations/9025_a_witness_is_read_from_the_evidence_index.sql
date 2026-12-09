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
-- Not CONCURRENTLY: same reason as 9013. Utopia runs its migrations before it opens its port, as a role that cannot raise
-- `temp_file_limit` (4GB), and the internal cluster replaces its one pod (`Recreate`). So on a large base (over 5 million
-- evidence rows by the planner's count) this file does not build the index: the build would keep Utopia down, and sorting
-- that many rows can pass the limit and fail. It warns instead, and an admin builds it by hand as RE-CINQ.md (Releases) says;
-- until then the witness reads stay as slow as before. On a smaller base it builds the index here.
--
-- A concurrent build that failed leaves an invalid index, which `IF NOT EXISTS` would skip and the planner never uses: it is
-- found through the table, whatever the search path, and dropped first.
DO $$
DECLARE
    tbl regclass := 'fact_evidence'::regclass;
    stale regclass;
BEGIN
    SELECT i.indexrelid::regclass INTO stale
      FROM pg_index i
      JOIN pg_class c ON c.oid = i.indexrelid
     WHERE i.indrelid = tbl AND c.relname = 'fact_evidence_witness_idx' AND NOT i.indisvalid;
    IF stale IS NOT NULL THEN
        EXECUTE format('DROP INDEX %s', stale);
    END IF;

    IF EXISTS (SELECT 1 FROM pg_index i
                 JOIN pg_class c ON c.oid = i.indexrelid
                WHERE i.indrelid = tbl AND c.relname = 'fact_evidence_witness_idx') THEN
        RETURN;
    END IF;

    IF (SELECT reltuples FROM pg_class WHERE oid = tbl) > 5000000 THEN
        RAISE WARNING 'fact_evidence_witness_idx is not built on a base this large: build it by hand with '
                      'CREATE INDEX CONCURRENTLY (RE-CINQ.md, Releases)';
        RETURN;
    END IF;

    EXECUTE format('CREATE INDEX fact_evidence_witness_idx ON %s (fact_id, chunk_id) '
                   'INCLUDE (document_id, doc_version, attested_at)', tbl);
END
$$;
