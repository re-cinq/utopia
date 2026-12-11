-- A source writes machine-made edges as typed facts, one whole set per request (RC-055).
--
-- `edge_sets` holds one row per set a source wrote: the revision the caller gave (equality, not order) and
-- how many edges the set had, so the next push of the same revision writes nothing.
--
-- `edge_set_members` holds one row per edge of a set: the typed fact it stands on and the optional line
-- ranges at each end. Two edges between the same two entities at different lines are one fact with two
-- member rows. A member row is what holds an edge fact live: no document, no evidence, no statement.
-- The ranges are stored as `int4range` (canonical form `[start, end + 1)`); the route reads and writes
-- them as `[start, end]`, 1-based and inclusive.
--
-- Running this again changes nothing.

CREATE TABLE IF NOT EXISTS edge_sets (
    source_id   UUID        NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    set_key     TEXT        NOT NULL,
    revision    TEXT        NOT NULL,
    edge_count  INTEGER     NOT NULL CHECK (edge_count > 0),
    written_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (source_id, set_key)
);

CREATE TABLE IF NOT EXISTS edge_set_members (
    id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    source_id     UUID NOT NULL,
    set_key       TEXT NOT NULL,
    fact_id       UUID NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
    subject_lines INT4RANGE CHECK (subject_lines IS NULL OR lower(subject_lines) >= 1),
    object_lines  INT4RANGE CHECK (object_lines IS NULL OR lower(object_lines) >= 1),
    FOREIGN KEY (source_id, set_key) REFERENCES edge_sets (source_id, set_key) ON DELETE CASCADE
);

-- One row per edge of a set: the same triple at the same lines is the same edge. Also the index that
-- reads and replaces a set's rows.
CREATE UNIQUE INDEX IF NOT EXISTS edge_set_members_edge
    ON edge_set_members (source_id, set_key, fact_id, subject_lines, object_lines) NULLS NOT DISTINCT;

-- "Does a member row hold this fact": the retraction rule, the recompute's retire step, document deletion,
-- and the read by name all look a fact's rows up by its id.
CREATE INDEX IF NOT EXISTS edge_set_members_fact ON edge_set_members (fact_id);
