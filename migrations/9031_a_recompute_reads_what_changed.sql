-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent). RC-058.
--
-- A typed recompute (`materialize_typed`) cleaned up the sources that no longer hold and synced the witnesses of
-- every live typed row of its base, on every run. On the internal cluster on 2026-12-11 the base
-- re-cinq/lore-security held 2.9 million live typed rows and 6.5 million open statements; those two steps took
-- most of each 35 to 60 minute run, nearly all of it waiting on disk reads, and the runs followed one another
-- without a pause from 07:39 UTC on, while each wrote a few hundred to a few thousand rows.
--
-- What a source and a witness depend on changes in a few places, and each change can be recorded as it happens.
-- `typed_recompute_marks` holds one row per change since the base's last recompute:
--
--   kind 's'  an open statement whose `invalidated_at`, `attested_from`, `attested_by`, subject or object changed
--             (a merge moves its ends), or which gained or lost a mood, or whose mood's chunk or document went or came
--             back (a source of it may no longer hold, and the witness of the rows that follow it may move);
--   kind 'e'  an entity whose class (`type_id`) changed or which was merged (the statements it is the subject or
--             object of may no longer match their binding's classes);
--   kind 'r'  a relation type whose binding changed or went (rows of that predicate may no longer have a binding);
--   kind 't'  a typed row that lost a source or a rule source outside a recompute (a statement purged with its
--             document, a rule deleted with its class), or that came back to life: it may have no source left.
--
-- A typed row that comes back to life marks its source statements ('s'): a source of it may no longer hold.
--
-- A recompute reads the marks, works out the statements they reach, cleans up and syncs only those, and deletes
-- the marks it read. A full recompute, once a night per base and the first run of a base after this migration
-- (`typed_recompute_full`), still covers the whole base and also takes what no mark records.
--
-- A recompute's own writes record nothing: it sets the transaction-local flag `utopia.typed_recompute` and every
-- function below returns at once while it is on, as 9028 does for the provenance copy. What a recompute changes it
-- has already taken into account, and its marks would only make the next run read the same rows again.
--
-- Operational records like `provenance_marks` (9026): not exported, and no foreign key to `knowledge_bases`, for
-- the same reason. A statement-level trigger on `knowledge_bases` deletes both tables' rows of a deleted base.
CREATE TABLE IF NOT EXISTS typed_recompute_marks (
    kb_id UUID   NOT NULL,
    seq   BIGINT GENERATED ALWAYS AS IDENTITY,
    kind  CHAR(1) NOT NULL CHECK (kind IN ('s', 'e', 'r', 't')),
    id    UUID   NOT NULL,
    PRIMARY KEY (kb_id, seq)
);

CREATE TABLE IF NOT EXISTS typed_recompute_full (
    kb_id        UUID PRIMARY KEY,
    completed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- An open statement's validity or witness changed. Row-level: the `WHEN` clause keeps every other update of
-- `facts` (typed rows, and the many updates that change neither column) from calling the function.
CREATE OR REPLACE FUNCTION public.mark_changed_statement() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF current_setting('utopia.typed_recompute', true) = 'on' THEN
        RETURN NULL;
    END IF;
    INSERT INTO public.typed_recompute_marks (kb_id, kind, id) VALUES (NEW.kb_id, 's', NEW.id);
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS facts_statement_change_marks_recompute ON public.facts;
CREATE TRIGGER facts_statement_change_marks_recompute
    AFTER UPDATE OF invalidated_at, attested_from, attested_by, subject_id, object_id ON public.facts
    FOR EACH ROW
    WHEN (OLD.layer = 'open'
          AND (OLD.invalidated_at IS DISTINCT FROM NEW.invalidated_at
               OR OLD.attested_from IS DISTINCT FROM NEW.attested_from
               OR OLD.attested_by IS DISTINCT FROM NEW.attested_by
               OR OLD.subject_id IS DISTINCT FROM NEW.subject_id
               OR OLD.object_id IS DISTINCT FROM NEW.object_id))
    EXECUTE FUNCTION public.mark_changed_statement();

-- A typed row was voided or came back to life outside a recompute (a timeline rewrite, a merge, a document restore):
-- mark its source statements, so their sources are checked again (a voided row's sources do not hold), and a revived
-- row itself, so it is retired if none of its sources is left.
CREATE OR REPLACE FUNCTION public.mark_sources_of_revived_typed_row() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF current_setting('utopia.typed_recompute', true) = 'on' THEN
        RETURN NULL;
    END IF;
    INSERT INTO public.typed_recompute_marks (kb_id, kind, id)
    SELECT NEW.kb_id, 's', ts.statement_id FROM public.typed_fact_sources ts WHERE ts.fact_id = NEW.id
    UNION ALL
    SELECT NEW.kb_id, 't', NEW.id WHERE NEW.invalidated_at IS NULL;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS facts_typed_revived_marks_recompute ON public.facts;
CREATE TRIGGER facts_typed_revived_marks_recompute
    AFTER UPDATE OF invalidated_at ON public.facts
    FOR EACH ROW
    WHEN (OLD.layer <> 'open' AND OLD.invalidated_at IS DISTINCT FROM NEW.invalidated_at)
    EXECUTE FUNCTION public.mark_sources_of_revived_typed_row();

-- A typed row lost a source: mark the row. Statement-level; the row is looked up by its key, and a row deleted
-- with its source (a purge, a base delete) is gone and writes no mark.
CREATE OR REPLACE FUNCTION public.mark_rows_that_lost_a_source() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF current_setting('utopia.typed_recompute', true) = 'on' THEN
        RETURN NULL;
    END IF;
    INSERT INTO public.typed_recompute_marks (kb_id, kind, id)
    SELECT f.kb_id, 't', f.id
      FROM (SELECT DISTINCT o.fact_id FROM old_rows o) o
     CROSS JOIN LATERAL (SELECT kb_id, id FROM public.facts WHERE id = o.fact_id LIMIT 1) f;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS typed_fact_sources_gone_marks_recompute ON public.typed_fact_sources;
CREATE TRIGGER typed_fact_sources_gone_marks_recompute
    AFTER DELETE ON public.typed_fact_sources
    REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.mark_rows_that_lost_a_source();

DROP TRIGGER IF EXISTS implied_fact_sources_gone_marks_recompute ON public.implied_fact_sources;
CREATE TRIGGER implied_fact_sources_gone_marks_recompute
    AFTER DELETE ON public.implied_fact_sources
    REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.mark_rows_that_lost_a_source();

-- A mood speaks while its chunk and the chunk's document are live (0070): a chunk superseded or brought back, and a
-- document deleted or restored, mark the statements whose mood sits on them. Row-level with a `WHEN` clause, so
-- every other update of `chunks` and `documents` calls nothing; the moods are found through
-- `statement_qualifiers_chunk_fk_idx`.
CREATE OR REPLACE FUNCTION public.mark_moods_of_changed_chunk() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF current_setting('utopia.typed_recompute', true) = 'on' THEN
        RETURN NULL;
    END IF;
    INSERT INTO public.typed_recompute_marks (kb_id, kind, id)
    SELECT NEW.kb_id, 's', q.fact_id
      FROM public.statement_qualifiers q
     WHERE q.chunk_id = NEW.id AND q.role = 'mood';
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS chunks_mood_marks_recompute ON public.chunks;
CREATE TRIGGER chunks_mood_marks_recompute
    AFTER UPDATE OF superseded_at ON public.chunks
    FOR EACH ROW
    WHEN (OLD.superseded_at IS DISTINCT FROM NEW.superseded_at)
    EXECUTE FUNCTION public.mark_moods_of_changed_chunk();

CREATE OR REPLACE FUNCTION public.mark_moods_of_changed_document() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF current_setting('utopia.typed_recompute', true) = 'on' THEN
        RETURN NULL;
    END IF;
    INSERT INTO public.typed_recompute_marks (kb_id, kind, id)
    SELECT NEW.kb_id, 's', q.fact_id
      FROM public.chunks c
      JOIN public.statement_qualifiers q ON q.chunk_id = c.id AND q.role = 'mood'
     WHERE c.document_id = NEW.id;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS documents_mood_marks_recompute ON public.documents;
CREATE TRIGGER documents_mood_marks_recompute
    AFTER UPDATE OF deleted_at ON public.documents
    FOR EACH ROW
    WHEN (OLD.deleted_at IS DISTINCT FROM NEW.deleted_at)
    EXECUTE FUNCTION public.mark_moods_of_changed_document();

-- A statement gained or lost a mood: a source with a mood does not hold. Statement-level with transition tables;
-- each fact is looked up by its key in a LATERAL subquery with LIMIT, for the reason 9026 gives.
CREATE OR REPLACE FUNCTION public.mark_statements_of_moods() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF current_setting('utopia.typed_recompute', true) = 'on' THEN
        RETURN NULL;
    END IF;
    IF TG_OP = 'INSERT' THEN
        INSERT INTO public.typed_recompute_marks (kb_id, kind, id)
        SELECT f.kb_id, 's', f.id
          FROM (SELECT DISTINCT n.fact_id FROM new_rows n WHERE n.role = 'mood') n
         CROSS JOIN LATERAL (SELECT kb_id, id FROM public.facts WHERE id = n.fact_id LIMIT 1) f;
    ELSE
        INSERT INTO public.typed_recompute_marks (kb_id, kind, id)
        SELECT f.kb_id, 's', f.id
          FROM (SELECT DISTINCT o.fact_id FROM old_rows o WHERE o.role = 'mood') o
         CROSS JOIN LATERAL (SELECT kb_id, id FROM public.facts WHERE id = o.fact_id LIMIT 1) f;
    END IF;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS statement_qualifiers_mood_marks_recompute ON public.statement_qualifiers;
CREATE TRIGGER statement_qualifiers_mood_marks_recompute
    AFTER INSERT ON public.statement_qualifiers
    REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.mark_statements_of_moods();

DROP TRIGGER IF EXISTS statement_qualifiers_mood_gone_marks_recompute ON public.statement_qualifiers;
CREATE TRIGGER statement_qualifiers_mood_gone_marks_recompute
    AFTER DELETE ON public.statement_qualifiers
    REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.mark_statements_of_moods();

-- An entity's class changed, or it was merged away.
CREATE OR REPLACE FUNCTION public.mark_changed_entity() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF current_setting('utopia.typed_recompute', true) = 'on' THEN
        RETURN NULL;
    END IF;
    INSERT INTO public.typed_recompute_marks (kb_id, kind, id) VALUES (NEW.kb_id, 'e', NEW.id);
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS entities_change_marks_recompute ON public.entities;
CREATE TRIGGER entities_change_marks_recompute
    AFTER UPDATE OF type_id, merged_into ON public.entities
    FOR EACH ROW
    WHEN (OLD.type_id IS DISTINCT FROM NEW.type_id OR OLD.merged_into IS DISTINCT FROM NEW.merged_into)
    EXECUTE FUNCTION public.mark_changed_entity();

-- A binding stopped binding a relation, or bound it differently: rows of that predicate may have lost their
-- binding. A binding that starts binding needs no cleanup (the recompute's due statements find it), so only the
-- relation an old bound row named is marked.
CREATE OR REPLACE FUNCTION public.mark_relation_of_changed_binding() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF current_setting('utopia.typed_recompute', true) = 'on' THEN
        RETURN NULL;
    END IF;
    IF OLD.status = 'bound' AND OLD.relation_type_id IS NOT NULL
       AND (TG_OP = 'DELETE'
            OR NEW.status IS DISTINCT FROM OLD.status
            OR NEW.relation_type_id IS DISTINCT FROM OLD.relation_type_id
            OR NEW.direction IS DISTINCT FROM OLD.direction) THEN
        INSERT INTO public.typed_recompute_marks (kb_id, kind, id)
        VALUES (OLD.kb_id, 'r', OLD.relation_type_id);
    END IF;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS phrase_bindings_change_marks_recompute ON public.phrase_bindings;
CREATE TRIGGER phrase_bindings_change_marks_recompute
    AFTER UPDATE OR DELETE ON public.phrase_bindings
    FOR EACH ROW EXECUTE FUNCTION public.mark_relation_of_changed_binding();

-- A deleted base takes its marks and its full-run record with it (as 9026 does for provenance marks).
CREATE OR REPLACE FUNCTION public.forget_recompute_marks_of_deleted_bases() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    DELETE FROM public.typed_recompute_marks m USING old_rows o WHERE m.kb_id = o.id;
    DELETE FROM public.typed_recompute_full r USING old_rows o WHERE r.kb_id = o.id;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS knowledge_bases_forget_recompute_marks ON public.knowledge_bases;
CREATE TRIGGER knowledge_bases_forget_recompute_marks
    AFTER DELETE ON public.knowledge_bases
    REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION public.forget_recompute_marks_of_deleted_bases();
