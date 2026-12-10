-- A committed projection page and its checkpoint always advance together. Finished
-- checkpoints replay the same counts until normal retention removes their job.
CREATE TABLE typed_materialize_runs (
    job_id bigint PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    kb_id uuid NOT NULL REFERENCES knowledge_bases(id) ON DELETE CASCADE,
    phase text NOT NULL CHECK (phase IN ('cleanup','due','phrase','kind','attest','reconcile','tidy','done')),
    after_id uuid,
    after_rule uuid,
    upper_id uuid,
    outcome jsonb NOT NULL
);
CREATE UNIQUE INDEX typed_materialize_active ON typed_materialize_runs (kb_id) WHERE phase <> 'done';

-- A new run can reconcile rows committed by a failed or pruned predecessor.
CREATE TABLE typed_materialize_reconcile (
    kb_id uuid NOT NULL REFERENCES knowledge_bases(id) ON DELETE CASCADE,
    fact_id uuid NOT NULL,
    PRIMARY KEY (kb_id, fact_id)
);

-- Arrival checks precede any timeline corrections: a correction can replace another
-- arriving fact. A timeline shared by several pages is tidied exactly once.
CREATE TABLE typed_materialize_timelines (
    kb_id uuid NOT NULL REFERENCES knowledge_bases(id) ON DELETE CASCADE,
    holder uuid NOT NULL,
    predicate_id uuid NOT NULL,
    object_side boolean NOT NULL,
    PRIMARY KEY (kb_id, holder, predicate_id, object_side)
);

-- Keep the published drop report intact while the worker builds its replacement.
CREATE TABLE typed_materialize_drops (
    job_id bigint NOT NULL REFERENCES typed_materialize_runs(job_id) ON DELETE CASCADE,
    document_id uuid NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    detail text NOT NULL,
    first_statement uuid NOT NULL,
    example text NOT NULL,
    count bigint NOT NULL,
    PRIMARY KEY (job_id, document_id, detail)
);
