-- RC-045: the evidence and role words the provenance copy writes onto a typed row marked that row
-- (`fact_evidence_marks_its_fact`, `statement_qualifiers_mark_their_fact`, migration 9026), and
-- nothing follows a typed row today: such a mark is read and deleted without copying anything. On
-- a large base 82% of 2.78M marks pointed at a fact that nothing follows.
--
-- A typed row is now marked only when a typed or implied row follows it. A statement (layer
-- 'open') is still always marked: a recompute may give it its first follower in a transaction
-- that has not committed yet, and a check here could not see that follower, so the statement's
-- new evidence would get no mark and never reach the new row. The copy deletes the marks of facts
-- that nothing follows in bounded batches instead (`forget_marks_without_followers`): such a mark's
-- evidence is committed, and a follower added later marks the fact again, after which the copy
-- reads all of the fact's evidence. A typed row that gains a follower later is marked by
-- the link triggers (`typed_fact_sources_mark_their_source`, `implied_fact_sources_mark_their_source`),
-- which stay as they are, as do the revival trigger (a revived row's sources have it as their
-- follower) and the trigger that forgets a deleted base.
--
-- The way back is a forward migration that restores the function body of 9026.
CREATE OR REPLACE FUNCTION public.mark_facts_with_new_provenance() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    INSERT INTO public.provenance_marks (kb_id, statement_id)
    SELECT f.kb_id, f.id
      FROM (SELECT DISTINCT n.fact_id FROM new_rows n) n
     CROSS JOIN LATERAL (SELECT kb_id, id, layer FROM public.facts WHERE id = n.fact_id LIMIT 1) f
     WHERE f.layer <> 'typed'
        OR EXISTS (SELECT 1 FROM public.typed_fact_sources s WHERE s.statement_id = f.id)
        OR EXISTS (SELECT 1 FROM public.implied_fact_sources s WHERE s.statement_id = f.id);
    RETURN NULL;
END;
$$;
