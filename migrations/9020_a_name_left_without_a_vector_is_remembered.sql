-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent). RC-017.
--
-- A name with identity evidence gets no vector (0071 decisions 4, 5), so `name_vectors::pending`
-- skipped it on every pass and never wrote anything down. On the internal cluster on 2026-12-01
-- lore-security held 133,351 live names and 30,493 vectors: about 100,000 identity names that
-- every `embed_names` run walked again, checking each one's evidence (the first 2,000 alone had
-- 675,492 evidence rows, one name 173,288). A run took about two hours and held its snapshot that
-- long, which also held back vacuum.
--
-- This table remembers a name the backfill found with identity evidence, so the next pass starts
-- after it. A row only ever says "had identity evidence when it was checked"; it is dropped when
-- that may no longer hold, and the name is checked again:
--   - evidence of the name is deleted (a purge, a reverted merge, a base reset, the fact itself
--     going away) or moved to another fact or document: statement triggers on fact_evidence;
--   - a source stops being an identity source, or is deleted: row trigger on sources, which drops
--     the rows of the whole base (cheap to rebuild, and no lookup of which names it touched).
-- There is no foreign key to the fact on purpose: its check would make a batch wait for a row lock
-- while it holds the base lock below, and a transaction holding that row lock (a reverted merge
-- rehoming a name, a delete) would wait for the base lock in its trigger: a deadlock. A skip row
-- implies identity evidence on its fact, and deleting the fact cascades to that evidence, so the
-- evidence trigger removes the row all the same.
--
-- A backfill batch and these triggers take an advisory lock on the base (class 9020): the batch the
-- shared side for its whole transaction, a trigger the exclusive side before it deletes. Whichever
-- comes second waits for the first to commit, so a batch never records a name whose evidence a
-- concurrent transaction is removing, and a trigger always sees the rows a batch wrote.
--
-- An operational record, not part of the semantic ledger: it is not exported and carries none of
-- 0070's same-base mechanisms. `kb_id` is copied from the fact when the row is written (a fact never
-- changes base) so the source trigger can drop a base's rows by index.
CREATE TABLE IF NOT EXISTS name_vector_skips (
    fact_id    UUID PRIMARY KEY,
    kb_id      UUID NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS name_vector_skips_kb_idx ON name_vector_skips (kb_id);

-- Drops the skip rows of the given facts. It first waits for a backfill batch of their base that
-- may still be writing one (the batch holds the shared side of this lock), so the delete sees it.
-- A fact this transaction already deleted has no base to look up and needs no wait: no batch can
-- pick it again, and a row a batch wrote for it in the meantime points at nothing.
CREATE OR REPLACE FUNCTION name_vector_skips_forget(gone_facts uuid[]) RETURNS void
    LANGUAGE plpgsql AS $$
BEGIN
    IF cardinality(gone_facts) = 0 THEN
        RETURN;
    END IF;
    PERFORM pg_advisory_xact_lock(9020, hashtext(x.kb_id::text))
       FROM (SELECT DISTINCT f.kb_id FROM facts f WHERE f.id = ANY (gone_facts) ORDER BY f.kb_id) x;
    DELETE FROM name_vector_skips WHERE fact_id = ANY (gone_facts);
END
$$;

CREATE OR REPLACE FUNCTION name_vector_skips_forget_deleted_evidence() RETURNS trigger
    LANGUAGE plpgsql AS $$
BEGIN
    PERFORM name_vector_skips_forget(ARRAY(SELECT DISTINCT fact_id FROM gone));
    RETURN NULL;
END
$$;

DROP TRIGGER IF EXISTS fact_evidence_delete_forgets_name_vector_skips ON fact_evidence;
CREATE TRIGGER fact_evidence_delete_forgets_name_vector_skips
    AFTER DELETE ON fact_evidence
    REFERENCING OLD TABLE AS gone
    FOR EACH STATEMENT EXECUTE FUNCTION name_vector_skips_forget_deleted_evidence();

-- An update can take identity evidence away only where a row's fact or document changed; an
-- attestation or quote edit matches its old row and forgets nothing.
CREATE OR REPLACE FUNCTION name_vector_skips_forget_moved_evidence() RETURNS trigger
    LANGUAGE plpgsql AS $$
BEGIN
    PERFORM name_vector_skips_forget(ARRAY(
        SELECT DISTINCT o.fact_id FROM gone o
         WHERE NOT EXISTS (SELECT 1 FROM kept n
                            WHERE n.fact_id = o.fact_id AND n.chunk_id = o.chunk_id
                              AND n.document_id IS NOT DISTINCT FROM o.document_id)));
    RETURN NULL;
END
$$;

DROP TRIGGER IF EXISTS fact_evidence_update_forgets_name_vector_skips ON fact_evidence;
CREATE TRIGGER fact_evidence_update_forgets_name_vector_skips
    AFTER UPDATE ON fact_evidence
    REFERENCING OLD TABLE AS gone NEW TABLE AS kept
    FOR EACH STATEMENT EXECUTE FUNCTION name_vector_skips_forget_moved_evidence();

CREATE OR REPLACE FUNCTION name_vector_skips_forget_for_source() RETURNS trigger
    LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(9020, hashtext(OLD.kb_id::text));
    DELETE FROM name_vector_skips WHERE kb_id = OLD.kb_id;
    RETURN NULL;
END
$$;

DROP TRIGGER IF EXISTS sources_leaving_identity_forget_name_vector_skips ON sources;
CREATE TRIGGER sources_leaving_identity_forget_name_vector_skips
    AFTER UPDATE OF kind, config ON sources
    FOR EACH ROW
    WHEN (OLD.kind = 'statements' AND OLD.config->>'names' = 'identity'
          AND NOT (NEW.kind = 'statements' AND NEW.config->>'names' IS NOT DISTINCT FROM 'identity'))
    EXECUTE FUNCTION name_vector_skips_forget_for_source();

-- A deleted source takes no lock here: `sources::delete` takes the base lock before its delete,
-- ahead of any row lock. In the trigger, a base delete would hold it while its cascade still waits
-- for document rows a concurrent purge holds, and that purge waits for it in its evidence trigger.
-- A base delete needs none: its facts go, and with them every name a skip row could stand for.
CREATE OR REPLACE FUNCTION name_vector_skips_forget_for_deleted_source() RETURNS trigger
    LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM name_vector_skips WHERE kb_id = OLD.kb_id;
    RETURN NULL;
END
$$;

DROP TRIGGER IF EXISTS sources_deleted_forget_name_vector_skips ON sources;
CREATE TRIGGER sources_deleted_forget_name_vector_skips
    AFTER DELETE ON sources
    FOR EACH ROW
    WHEN (OLD.kind = 'statements' AND OLD.config->>'names' = 'identity')
    EXECUTE FUNCTION name_vector_skips_forget_for_deleted_source();
