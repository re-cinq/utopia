-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent). RC-017.
--
-- A name with identity evidence gets no vector (0071 decisions 4, 5), so `name_vectors::pending`
-- skipped it on every pass and never wrote anything down. On the internal cluster on 2026-12-01
-- lore-security held 133,351 live names and 30,493 vectors: about 100,000 identity names that
-- every `embed_names` run walked again, checking each one's evidence (the first 2,000 alone had
-- 675,492 evidence rows, one name 173,288). A run took about two hours and held its snapshot that
-- long, which also held back vacuum.
--
-- This table remembers a name the backfill found with identity evidence, together with the one
-- evidence row that showed it (`chunk_id`, the witness). A later batch passes the name over only
-- while that witness still stands: the evidence row exists and its document still belongs to an
-- identity source of the base. That is three key lookups instead of the name's whole evidence.
-- When the witness is gone (evidence deleted or moved, document purged, source switched off
-- identity or deleted), the name is a candidate again and is checked in full. Nothing has to tell
-- this table about a change, so no trigger and no lock is involved.
--
-- An operational record, not part of the semantic ledger: not exported, none of 0070's same-base
-- mechanisms, no foreign key (a row whose fact is gone matches no candidate and is harmless).
CREATE TABLE IF NOT EXISTS name_vector_skips (
    fact_id    UUID PRIMARY KEY,
    kb_id      UUID NOT NULL,
    chunk_id   UUID NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
