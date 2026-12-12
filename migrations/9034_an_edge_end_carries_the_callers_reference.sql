-- Each end of an edge may carry the caller's own reference (RC-055 amendment, 12 Dec 2026).
--
-- Utopia keeps the text and returns it with the edge; it never reads or resolves it. A caller whose ends
-- are files puts there what tells two edges between the same files at the same lines apart (two sentences
-- on one line of a spec), or what finds the place again once lines have moved (a statement's name, a code
-- link's hash). Absent, an edge is what it was before.
--
-- The edge's identity takes the references in: the same triple at the same lines with two references is
-- two member rows. The unique index is rebuilt with them. On the internal cluster the table was empty when
-- this was written (no relation moved to edges yet), so the rebuild is instant there.
--
-- Running this again changes nothing.

ALTER TABLE edge_set_members ADD COLUMN IF NOT EXISTS subject_ref TEXT;
ALTER TABLE edge_set_members ADD COLUMN IF NOT EXISTS object_ref TEXT;

-- The index keeps the name 9029 gave it, and is rebuilt only while it lacks the references: 9029 run again
-- (an upstream sync re-applies files by name) finds it under its name and leaves it as it is.
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_indexes
         WHERE schemaname = current_schema() AND indexname = 'edge_set_members_edge'
           AND indexdef LIKE '%subject_ref%') THEN
        DROP INDEX IF EXISTS edge_set_members_edge;
        CREATE UNIQUE INDEX edge_set_members_edge
            ON edge_set_members (source_id, set_key, fact_id, subject_lines, object_lines, subject_ref, object_ref)
            NULLS NOT DISTINCT;
    END IF;
END $$;
