-- A merge remembers the edge set rows it moved, so undoing it gives each set its own edge back (RC-055).
--
-- A merge copies the voided duplicates' `edge_set_members` rows onto the surviving fact and deletes the
-- originals. `moved_edge_members` keeps the originals (source_id, set_key, fact_id, subject_lines,
-- object_lines; the ranges as text) and `copied_edge_members` the ids of the rows the merge inserted on
-- the survivors, so the undo can delete the copies and put the originals back.
--
-- Running this again changes nothing.

ALTER TABLE entity_merges ADD COLUMN IF NOT EXISTS moved_edge_members JSONB NOT NULL DEFAULT '[]';
ALTER TABLE entity_merges ADD COLUMN IF NOT EXISTS copied_edge_members BIGINT[] NOT NULL DEFAULT '{}';
