-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent). RC-045.
--
-- After every recompute, the provenance copy (RC-019) walked every live typed row of the base to give
-- each the evidence and role words its source statements had gained. On the internal cluster on
-- 2026-12-09 that was about 3.2 million typed rows of re-cinq/lore-security, 10-25 s per batch of
-- 2,000 and 4-10 hours per pass, even when only a few statements had changed.
--
-- `provenance_marks` records which statements may have something a typed row that follows them
-- lacks: one row per insert statement and fact, written by the triggers below whenever a fact gains an
-- evidence row (`fact_evidence`) or a role word (`statement_qualifiers`), and whenever a typed row gains
-- a source (`typed_fact_sources`, `implied_fact_sources`: the row may lack what that source already
-- had). Every fact is marked, typed rows too: a typed row is the source of the rows a rule implied from
-- it, so a copy onto it marks it and the copy goes on to those rows. The copy reads the oldest marks of
-- a base, copies onto the rows that follow those statements and deletes exactly the marks it read
-- (by `seq`), in one transaction. A mark committed meanwhile is not one it read, so it stays.
--
-- `typed_provenance_walks` says, per base, how far the one full walk has got (`walked_to`, the last
-- typed row id a committed batch covered) and when it finished. Marks exist only from this migration
-- on, so a base copies by marks only after one full walk has covered what was missing before.
--
-- Operational records, not part of the semantic ledger: not exported. Both go with their base.
CREATE TABLE IF NOT EXISTS provenance_marks (
    kb_id        UUID NOT NULL REFERENCES knowledge_bases(id) ON DELETE CASCADE,
    seq          BIGINT GENERATED ALWAYS AS IDENTITY,
    statement_id UUID NOT NULL,
    PRIMARY KEY (kb_id, seq)
);

CREATE TABLE IF NOT EXISTS typed_provenance_walks (
    kb_id        UUID PRIMARY KEY REFERENCES knowledge_bases(id) ON DELETE CASCADE,
    walked_to    UUID NOT NULL,
    completed_at TIMESTAMPTZ
);

-- A fact gained evidence or a role word: mark it. Statement-level with a transition table, so an
-- insert of many rows writes its marks in one statement.
--
-- Each fact is looked up by its key in a LATERAL subquery with LIMIT, which can only run as one
-- index lookup per inserted fact. PL/pgSQL plans these statements once per connection, with the
-- row count of the first call's transition table: written as `f.id IN (SELECT … FROM new_rows)`, a
-- first call with many rows was planned as a hash join over a sequential scan of `facts`, and every
-- later insert on that connection read the whole table again.
CREATE OR REPLACE FUNCTION public.mark_facts_with_new_provenance() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    INSERT INTO public.provenance_marks (kb_id, statement_id)
    SELECT f.kb_id, f.id
      FROM (SELECT DISTINCT n.fact_id FROM new_rows n) n
     CROSS JOIN LATERAL (SELECT kb_id, id FROM public.facts WHERE id = n.fact_id LIMIT 1) f;
    RETURN NULL;
END;
$$;

-- A typed row gained a source: mark the source, so the copy reaches the row through it.
CREATE OR REPLACE FUNCTION public.mark_sources_of_new_links() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    INSERT INTO public.provenance_marks (kb_id, statement_id)
    SELECT f.kb_id, f.id
      FROM (SELECT DISTINCT n.statement_id FROM new_rows n WHERE n.statement_id IS NOT NULL) n
     CROSS JOIN LATERAL (SELECT kb_id, id FROM public.facts WHERE id = n.statement_id LIMIT 1) f;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS fact_evidence_marks_its_fact ON public.fact_evidence;
CREATE TRIGGER fact_evidence_marks_its_fact
    AFTER INSERT ON public.fact_evidence
    REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.mark_facts_with_new_provenance();

DROP TRIGGER IF EXISTS statement_qualifiers_mark_their_fact ON public.statement_qualifiers;
CREATE TRIGGER statement_qualifiers_mark_their_fact
    AFTER INSERT ON public.statement_qualifiers
    REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.mark_facts_with_new_provenance();

DROP TRIGGER IF EXISTS typed_fact_sources_mark_their_source ON public.typed_fact_sources;
CREATE TRIGGER typed_fact_sources_mark_their_source
    AFTER INSERT ON public.typed_fact_sources
    REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.mark_sources_of_new_links();

DROP TRIGGER IF EXISTS implied_fact_sources_mark_their_source ON public.implied_fact_sources;
CREATE TRIGGER implied_fact_sources_mark_their_source
    AFTER INSERT ON public.implied_fact_sources
    REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.mark_sources_of_new_links();
