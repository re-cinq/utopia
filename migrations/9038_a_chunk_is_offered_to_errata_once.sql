-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent). RC-073 decisions 2 and 3.
--
-- A live chunk is offered to the errata model for additions once; the row says which run offered it. A chunk that is superseded or deleted takes its row with it.
CREATE TABLE IF NOT EXISTS errata_offered_chunks (
    chunk_id   UUID PRIMARY KEY REFERENCES chunks(id) ON DELETE CASCADE,
    run_id     UUID NOT NULL REFERENCES errata_runs(id) ON DELETE CASCADE,
    offered_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS errata_offered_chunks_run_idx ON errata_offered_chunks (run_id);
