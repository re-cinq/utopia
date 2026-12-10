-- RC-045: the evidence and role words the provenance copy writes onto a typed row marked that row
-- (`fact_evidence_marks_its_fact`, `statement_qualifiers_mark_their_fact`, migration 9026), and
-- nothing follows a typed row today: such a mark is read and deleted without copying anything. On
-- a large base 82% of 2.78M marks pointed at a fact that nothing follows.
--
-- The copy's own writes onto a typed row that nothing follows now write no mark. The copy says so
-- with the transaction-local flag `utopia.provenance_copy` ('on' only around its inserts). Only the
-- copy may skip: it runs under the base's `typed_materialize` lock, as do the recomputes that give
-- rows followers, so a follower created while it writes is worked off by a later copy batch, which
-- reads what this one wrote. Every other writer (a person's edit, the errata agent, a statement's
-- new evidence) marks as before, whether or not anything follows yet: a follower may be in a
-- transaction that has not committed, which a check here cannot see, and that follower's link
-- mark may be worked off before the writer's evidence commits.
--
-- The link triggers (`typed_fact_sources_mark_their_source`, `implied_fact_sources_mark_their_source`),
-- the revival trigger (a revived row's sources have it as their follower) and the trigger that
-- forgets a deleted base stay as they are. The copy deletes marks of facts nothing follows in
-- bounded batches (`forget_marks_without_followers`).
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
        OR coalesce(current_setting('utopia.provenance_copy', true), '') <> 'on'
        OR EXISTS (SELECT 1 FROM public.typed_fact_sources s WHERE s.statement_id = f.id)
        OR EXISTS (SELECT 1 FROM public.implied_fact_sources s WHERE s.statement_id = f.id);
    RETURN NULL;
END;
$$;
