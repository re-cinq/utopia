-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent). RC-056.
--
-- The aligner does not judge a statement whose evidence comes only from structured sources, that is
-- `statements` sources that have not opted in with `{"align_phrases": true}`. Whether a statement has
-- evidence from any other source is a question about its evidence. Worked out when the signatures are
-- read, it reads every evidence row of the base: on the internal cluster on 2026-12-11 that part alone
-- ran into a ten-minute timeout and wrote 4.4 GB of temporary files for re-cinq/lore-security.
--
-- Where a piece of evidence comes from is known when it is written, and changes only when a source's
-- switch does. So it is recorded then, as `identity_names` is (0129): `judged_statements` has one row
-- per open statement that has evidence from a source the aligner reads. The signatures join it by key.
--
-- A table beside `facts`, not a column on it: the hot table does not get a column for this (0129).
-- The base is part of the key, so the signatures of one base read only that base's rows.
--
-- The trigger takes care of "evidence written". "Evidence gone" is not followed: a statement that a
-- document said stays marked when that document's evidence is deleted, until the statement itself goes
-- (ON DELETE CASCADE). The switch of a source is followed in code (`judged_statements::switch_changed`).
--
-- Statements written before this migration are marked by a job that walks the base's documents in
-- batches (`judged_statements::walk`), not here: one statement over a large base would keep Utopia
-- from starting (0129's first backfill ran for hours). `judged_statement_backfills` records the bases
-- whose walk finished; until then the aligner waits for that base.
CREATE TABLE IF NOT EXISTS public.judged_statements (
    kb_id   UUID NOT NULL,
    fact_id UUID NOT NULL REFERENCES public.facts (id) ON DELETE CASCADE,
    PRIMARY KEY (kb_id, fact_id)
);
-- The cascade from `facts` finds its row by the fact alone
CREATE INDEX IF NOT EXISTS judged_statements_fact_idx ON public.judged_statements (fact_id);

CREATE TABLE IF NOT EXISTS public.judged_statement_backfills (
    kb_id        UUID PRIMARY KEY REFERENCES public.knowledge_bases (id) ON DELETE CASCADE,
    completed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Statement-level with a transition table: a push writes the evidence of one document, so the source
-- is looked up once per document and not once per row. Every lookup is by key in a LATERAL subquery
-- with LIMIT, for the reason 9026 gives: PL/pgSQL plans these statements once per connection, and a
-- join against the transition table planned for a large first call would scan `facts` on every later
-- one.
--
-- Only an open statement is marked: evidence copied onto typed rows writes nothing here.
--
-- For a `statements` source the switch is read under the source's advisory lock (shared), and the
-- transaction that changes the switch takes the same lock (exclusive), as 0129 does for identity
-- names: evidence written first is committed before the switch changes and the job queued with the
-- change sees it; evidence written after reads the new switch. The source row is not locked (0129).
CREATE OR REPLACE FUNCTION public.mark_judged_statements() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    doc RECORD;
BEGIN
    FOR doc IN
        SELECT n.document_id, s.id AS source_id, s.kind
          FROM (SELECT DISTINCT document_id FROM new_rows WHERE document_id IS NOT NULL) n
         CROSS JOIN LATERAL (SELECT source_id FROM public.documents WHERE id = n.document_id LIMIT 1) d
          LEFT JOIN LATERAL (SELECT id, kind FROM public.sources WHERE id = d.source_id LIMIT 1) s ON true
    LOOP
        IF doc.kind = 'statements' THEN
            PERFORM pg_advisory_xact_lock_shared(
                hashtextextended('judged_statements:' || doc.source_id::text, 0));
            CONTINUE WHEN NOT EXISTS (
                SELECT 1 FROM public.sources
                 WHERE id = doc.source_id AND config->'align_phrases' = 'true'::jsonb);
        END IF;
        INSERT INTO public.judged_statements (kb_id, fact_id)
        SELECT f.kb_id, f.id
          FROM (SELECT DISTINCT fact_id FROM new_rows WHERE document_id = doc.document_id) n
         CROSS JOIN LATERAL (SELECT kb_id, id FROM public.facts
                              WHERE id = n.fact_id AND layer = 'open' LIMIT 1) f
        ON CONFLICT DO NOTHING;
    END LOOP;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS fact_evidence_marks_judged_statements ON public.fact_evidence;
CREATE TRIGGER fact_evidence_marks_judged_statements
    AFTER INSERT ON public.fact_evidence
    REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.mark_judged_statements();
