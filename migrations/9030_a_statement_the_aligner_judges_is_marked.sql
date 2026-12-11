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

-- Statement-level with a transition table, and one pass over it. The open statements are picked out first,
-- each by its key: most writes of evidence mark nothing, and they must stay cheap. The provenance copy
-- (`materialize::copy_batch_rows`) writes evidence from thousands of documents onto typed rows in one
-- statement; a trigger that went through the documents first and read the transition table once per
-- document read millions of rows for such a statement and wrote no mark (RC-045, RC-053). Only the
-- documents of open statements are looked up, each source once.
--
-- Every lookup is by key in a LATERAL subquery with LIMIT, for the reason 9026 gives: PL/pgSQL plans
-- these statements once per connection, and a join against the transition table planned for a large
-- first call would scan `facts` on every later one.
--
-- For a `statements` source the switch is read under the source's advisory lock (shared), and the
-- transaction that changes the switch takes the same lock (exclusive), as 0129 does for identity
-- names: evidence written first is committed before the switch changes and the job queued with the
-- change sees it; evidence written after reads the new switch. The locks are taken in source order
-- before the switches are read; the source row is not locked (0129).
CREATE OR REPLACE FUNCTION public.mark_judged_statements() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    open_kbs   UUID[];
    open_facts UUID[];
    open_docs  UUID[];
BEGIN
    SELECT array_agg(f.kb_id), array_agg(f.id), array_agg(n.document_id)
      INTO open_kbs, open_facts, open_docs
      FROM (SELECT DISTINCT fact_id, document_id FROM new_rows WHERE document_id IS NOT NULL) n
     CROSS JOIN LATERAL (SELECT kb_id, id FROM public.facts
                          WHERE id = n.fact_id AND layer = 'open' LIMIT 1) f;
    IF open_facts IS NULL THEN
        RETURN NULL;
    END IF;
    PERFORM pg_advisory_xact_lock_shared(hashtextextended('judged_statements:' || s.id::text, 0))
       FROM (SELECT DISTINCT s.id
               FROM (SELECT DISTINCT doc FROM unnest(open_docs) doc) o
              CROSS JOIN LATERAL (SELECT source_id FROM public.documents WHERE id = o.doc LIMIT 1) d
              CROSS JOIN LATERAL (SELECT id FROM public.sources
                                   WHERE id = d.source_id AND kind = 'statements' LIMIT 1) s
              ORDER BY s.id) s;
    INSERT INTO public.judged_statements (kb_id, fact_id)
    SELECT DISTINCT m.kb_id, m.fact_id
      FROM (SELECT DISTINCT doc FROM unnest(open_docs) doc) o
     CROSS JOIN LATERAL (SELECT source_id FROM public.documents WHERE id = o.doc LIMIT 1) d
      LEFT JOIN LATERAL (SELECT kind, config FROM public.sources WHERE id = d.source_id LIMIT 1) s ON true
      JOIN unnest(open_kbs, open_facts, open_docs) m(kb_id, fact_id, doc) ON m.doc = o.doc
     WHERE s.kind IS DISTINCT FROM 'statements' OR s.config->'align_phrases' = 'true'::jsonb
    ON CONFLICT DO NOTHING;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS fact_evidence_marks_judged_statements ON public.fact_evidence;
CREATE TRIGGER fact_evidence_marks_judged_statements
    AFTER INSERT ON public.fact_evidence
    REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.mark_judged_statements();
