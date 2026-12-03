-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent).
--
-- A delete or a restore leaves a cited fact out of its recompute only when a live piece of
-- evidence elsewhere still carries the fact's witness (RC-026). For a row dated by its documents
-- that piece is found among the base's live documents of that date; the facts this is for are cited
-- by tens of thousands of documents, so walking their evidence instead would cost what the
-- recompute costs. Without this index each lookup would scan the base's documents.
--
-- Not CONCURRENTLY: same reason as 9013.
CREATE INDEX IF NOT EXISTS documents_kb_doc_time_live_idx
    ON documents (kb_id, doc_time)
    WHERE deleted_at IS NULL AND doc_time IS NOT NULL;
