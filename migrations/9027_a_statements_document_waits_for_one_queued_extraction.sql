-- A statements source's document waits for one untouched queued `extract_statements` per proposer, as 0128 does for
-- `extract_document`: `jobs::enqueue_extractions_tx` folds a second one into the queued one through this index. A job that
-- has failed once (attempts > 0) does not count. Idempotent: the duplicates go first, and the index is created only once.
DELETE FROM jobs later
 USING jobs earlier
 WHERE later.kind = 'extract_statements' AND later.status = 'queued' AND later.attempts = 0
   AND earlier.kind = 'extract_statements' AND earlier.status = 'queued' AND earlier.attempts = 0
   AND earlier.payload->>'document_id' = later.payload->>'document_id'
   AND coalesce(earlier.payload->>'proposed_by', '') = coalesce(later.payload->>'proposed_by', '')
   AND coalesce(earlier.payload->>'proposed_token', '') = coalesce(later.payload->>'proposed_token', '')
   AND earlier.id < later.id;

CREATE UNIQUE INDEX IF NOT EXISTS jobs_one_queued_statements_extraction
    ON jobs ((payload->>'document_id'),
             (coalesce(payload->>'proposed_by', '')),
             (coalesce(payload->>'proposed_token', '')))
 WHERE kind = 'extract_statements' AND status = 'queued' AND attempts = 0;
