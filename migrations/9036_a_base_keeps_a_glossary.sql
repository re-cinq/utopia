-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent). RC-069.
--
-- A base's glossary of what speech-to-text mishears: a term, a required description of what or who it is, and
-- the words speech-to-text writes for it. One entry per lowercased term per base.
CREATE TABLE IF NOT EXISTS glossary_terms (
    id         UUID PRIMARY KEY,
    kb_id      UUID        NOT NULL REFERENCES knowledge_bases(id) ON DELETE CASCADE,
    term       TEXT        NOT NULL CHECK (btrim(term) <> ''),
    note       TEXT        NOT NULL CHECK (btrim(note) <> ''),
    heard_as   TEXT[]      NOT NULL DEFAULT '{}',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX IF NOT EXISTS glossary_terms_kb_term_idx ON glossary_terms (kb_id, lower(term));
