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
-- had), and whenever a typed row comes back to life (`invalidated_at` set back to NULL by a document
-- restore or a merge retraction: a copy may have passed it over while it was void). Every fact is
-- marked, typed rows too: a typed row is the source of the rows a rule implied from it, so a copy
-- onto it marks it and the copy goes on to those rows. The copy reads the oldest marks of a base,
-- copies onto the rows that follow those statements and deletes exactly the marks it read (by
-- `seq`). A mark committed meanwhile is not one it read, so it stays. A mark whose statement has
-- more followers than one batch takes is worked off over several transactions; `copied_to` is the
-- last follower id a committed batch covered.
--
-- `typed_provenance_walks` says, per base, how far the one full walk has got (`walked_to`, the last
-- typed row id a committed batch covered) and when it finished. Marks exist only from this migration
-- on, so a base copies by marks only after one full walk has covered what was missing before.
--
-- Operational records, not part of the semantic ledger: not exported. Neither table has a foreign key
-- to `knowledge_bases`: a mark is written after the writer's insert has locked its fact, and the
-- key-share lock that a foreign key would then take on the base row is the reverse of the order in
-- which deleting a base locks them (the base row first, then the facts its cascade deletes), so the
-- two could deadlock. A statement-level trigger on `knowledge_bases` deletes both tables' rows of
-- every deleted base instead, however the base goes (its own delete, or a workspace's or an
-- organization's cascade): it runs after the delete's cascade has removed the base's facts, so no
-- writer still holds one of them.
CREATE TABLE IF NOT EXISTS provenance_marks (
    kb_id        UUID NOT NULL,
    seq          BIGINT GENERATED ALWAYS AS IDENTITY,
    statement_id UUID NOT NULL,
    copied_to    UUID,
    PRIMARY KEY (kb_id, seq)
);

CREATE TABLE IF NOT EXISTS typed_provenance_walks (
    kb_id        UUID PRIMARY KEY,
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

-- A typed row came back to life: mark its sources, so the copy reaches it through them. Row-level,
-- and only for a typed row whose `invalidated_at` goes from a value back to NULL: every other update
-- of `facts` is filtered out by the `WHEN` clause without calling the function.
CREATE OR REPLACE FUNCTION public.mark_sources_of_a_revived_row() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    INSERT INTO public.provenance_marks (kb_id, statement_id)
    SELECT NEW.kb_id, s.statement_id
      FROM (SELECT statement_id FROM public.typed_fact_sources WHERE fact_id = NEW.id
             UNION
            SELECT statement_id FROM public.implied_fact_sources
             WHERE fact_id = NEW.id AND statement_id IS NOT NULL) s;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS facts_revived_mark_their_sources ON public.facts;
CREATE TRIGGER facts_revived_mark_their_sources
    AFTER UPDATE OF invalidated_at ON public.facts
    FOR EACH ROW
    WHEN (OLD.invalidated_at IS NOT NULL AND NEW.invalidated_at IS NULL AND NEW.layer = 'typed')
    EXECUTE FUNCTION public.mark_sources_of_a_revived_row();

-- A base was deleted: delete its marks and its walk (see above for why there is no foreign key).
CREATE OR REPLACE FUNCTION public.forget_provenance_of_deleted_bases() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    DELETE FROM public.provenance_marks m USING old_rows o WHERE m.kb_id = o.id;
    DELETE FROM public.typed_provenance_walks w USING old_rows o WHERE w.kb_id = o.id;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS knowledge_bases_forget_their_provenance ON public.knowledge_bases;
CREATE TRIGGER knowledge_bases_forget_their_provenance
    AFTER DELETE ON public.knowledge_bases
    REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.forget_provenance_of_deleted_bases();
