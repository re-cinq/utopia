-- Each end of an edge may carry the caller's own reference (RC-055 amendment, 12 Dec 2026).
--
-- Utopia keeps the text and returns it with the edge; it never reads or resolves it. A caller whose ends
-- are files puts there what tells two edges between the same files at the same lines apart (two sentences
-- on one line of a spec), or what finds the place again once lines have moved (a statement's name, a code
-- link's hash). Absent, an edge is what it was before.
--
-- The edge's identity takes the references in: the same triple at the same lines with two references is
-- two member rows. The unique index is rebuilt with them, in the migration and under its lock: no deployment
-- held edge rows when this was written (Lore's switch to edges is still blocked; the internal cluster's table
-- was empty), so the rebuild is instant. A deployment that already holds millions of rows would build the new
-- index concurrently by hand first; then this finds it and does nothing.
--
-- Running this again changes nothing.

ALTER TABLE edge_set_members ADD COLUMN IF NOT EXISTS subject_ref TEXT;
ALTER TABLE edge_set_members ADD COLUMN IF NOT EXISTS object_ref TEXT;

-- The index keeps the name 9029 gave it, and is rebuilt only while it is not the valid index over all seven
-- columns: 9029 run again (an upstream sync re-applies files by name) finds it under its name and leaves it.
DO $$
DECLARE
    found regclass;
    ready boolean;
BEGIN
    -- Looked up through the table the name resolves to, whatever schema comes first in the search path. A
    -- valid unique index over the seven columns counts as done, also one a person built concurrently first;
    -- an invalid one (a concurrent build cut short) enforces nothing and is rebuilt.
    SELECT i.indexrelid::regclass,
           i.indisvalid AND i.indisunique
             AND pg_get_indexdef(i.indexrelid) LIKE '%(source_id, set_key, fact_id, subject_lines, object_lines, subject_ref, object_ref) NULLS NOT DISTINCT'
      INTO found, ready
      FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
     WHERE i.indrelid = to_regclass('edge_set_members') AND c.relname = 'edge_set_members_edge';
    IF ready IS NOT TRUE THEN
        IF found IS NOT NULL THEN
            EXECUTE format('DROP INDEX %s', found);
        END IF;
        CREATE UNIQUE INDEX edge_set_members_edge
            ON edge_set_members (source_id, set_key, fact_id, subject_lines, object_lines, subject_ref, object_ref)
            NULLS NOT DISTINCT;
    END IF;
END $$;
