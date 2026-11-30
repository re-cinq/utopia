-- Keep compact writes opt-in until all import workers can read both formats.
CREATE TABLE IF NOT EXISTS pushed_memo_storage (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    compact_writes boolean NOT NULL DEFAULT false
);
INSERT INTO pushed_memo_storage (singleton) VALUES (true) ON CONFLICT DO NOTHING;

CREATE TABLE IF NOT EXISTS pushed_memo_keys (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    digest bytea NOT NULL UNIQUE,
    key text NOT NULL
);

CREATE TABLE IF NOT EXISTS pushed_memo_prune_queue (
    transaction_id xid8 NOT NULL,
    key_id bigint NOT NULL,
    PRIMARY KEY (transaction_id, key_id)
);

-- Schedule one deferred drain per transaction, regardless of its number of keys.
CREATE TABLE IF NOT EXISTS pushed_memo_prune_batches (
    transaction_id xid8 PRIMARY KEY
);

CREATE TABLE IF NOT EXISTS compact_pushed_statement_writes (
    chunk_id uuid NOT NULL REFERENCES chunks(id) ON DELETE CASCADE,
    ord int NOT NULL,
    key_id bigint NOT NULL REFERENCES pushed_memo_keys(id),
    fact_id uuid NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
    PRIMARY KEY (chunk_id, ord)
);
CREATE INDEX IF NOT EXISTS compact_pushed_statement_writes_fact
    ON compact_pushed_statement_writes (fact_id);
CREATE INDEX IF NOT EXISTS compact_pushed_statement_writes_key
    ON compact_pushed_statement_writes (key_id);

CREATE TABLE IF NOT EXISTS compact_pushed_entity_handles (
    chunk_id uuid NOT NULL REFERENCES chunks(id) ON DELETE CASCADE,
    key_id bigint NOT NULL REFERENCES pushed_memo_keys(id),
    entity_id uuid NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
    PRIMARY KEY (chunk_id, key_id)
);
CREATE INDEX IF NOT EXISTS compact_pushed_entity_handles_entity
    ON compact_pushed_entity_handles (entity_id);
CREATE INDEX IF NOT EXISTS compact_pushed_entity_handles_key
    ON compact_pushed_entity_handles (key_id);

CREATE OR REPLACE VIEW pushed_statement_memos AS
SELECT chunk_id, ord, key, fact_id FROM pushed_statement_writes
UNION ALL
SELECT w.chunk_id, w.ord, k.key, w.fact_id
FROM compact_pushed_statement_writes w JOIN pushed_memo_keys k ON k.id = w.key_id;

CREATE OR REPLACE VIEW pushed_entity_memos AS
SELECT chunk_id, key, entity_id FROM pushed_entity_handles
UNION ALL
SELECT h.chunk_id, k.key, h.entity_id
FROM compact_pushed_entity_handles h JOIN pushed_memo_keys k ON k.id = h.key_id;

CREATE OR REPLACE FUNCTION find_or_add_pushed_memo_key(
    memo_key text, OUT key_id bigint, OUT created boolean
)
LANGUAGE plpgsql AS $$
DECLARE
    key_digest bytea := sha256(convert_to(memo_key, 'UTF8'));
    existing pushed_memo_keys%ROWTYPE;
BEGIN
    LOOP
        SELECT * INTO existing FROM pushed_memo_keys WHERE digest = key_digest FOR KEY SHARE;
        EXIT WHEN FOUND;
        INSERT INTO pushed_memo_keys (digest, key) VALUES (key_digest, memo_key)
        ON CONFLICT (digest) DO NOTHING RETURNING id INTO key_id;
        IF FOUND THEN
            created := true;
            RETURN;
        END IF;
        -- READ COMMITTED sees the winning insertion on the next statement.
    END LOOP;
    IF convert_to(existing.key, 'UTF8') <> convert_to(memo_key, 'UTF8') THEN
        RAISE EXCEPTION 'pushed memo key digest collision';
    END IF;
    key_id := existing.id;
    created := false;
END;
$$;

CREATE OR REPLACE FUNCTION intern_pushed_memo_key(memo_key text) RETURNS bigint
LANGUAGE sql AS $$ SELECT key_id FROM find_or_add_pushed_memo_key(memo_key) $$;

CREATE OR REPLACE FUNCTION prune_pushed_memo_key(memo_key_id bigint) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    -- Serialize final-reference checks, including concurrent deletions that
    -- would each otherwise still see the other's reference.
    PERFORM 1 FROM pushed_memo_keys WHERE id = memo_key_id FOR UPDATE;
    IF FOUND THEN
        DELETE FROM pushed_memo_keys k
        WHERE k.id = memo_key_id
          AND NOT EXISTS (SELECT 1 FROM compact_pushed_statement_writes WHERE key_id = k.id)
          AND NOT EXISTS (SELECT 1 FROM compact_pushed_entity_handles WHERE key_id = k.id);
        IF NOT FOUND THEN
            -- Publish a row version even when another reference still exists.
            -- A concurrent fixed-snapshot purge must retry on 40001 instead of
            -- overlooking our deletion when it checks the last reference.
            UPDATE pushed_memo_keys SET digest = digest WHERE id = memo_key_id;
        END IF;
    END IF;
END;
$$;

CREATE OR REPLACE FUNCTION enqueue_pushed_memo_prune(memo_key_id bigint) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    current_tx xid8 := pg_current_xact_id();
BEGIN
    INSERT INTO pushed_memo_prune_queue VALUES (current_tx, memo_key_id)
    ON CONFLICT DO NOTHING;
    IF FOUND THEN
        INSERT INTO pushed_memo_prune_batches VALUES (current_tx) ON CONFLICT DO NOTHING;
    END IF;
END;
$$;

CREATE OR REPLACE FUNCTION queue_unused_pushed_memo_key() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM enqueue_pushed_memo_prune(OLD.key_id);
    RETURN NULL;
END;
$$;

CREATE OR REPLACE FUNCTION prune_queued_pushed_memo_keys() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    queued_key bigint;
BEGIN
    -- Match carry_over's UTF-8 byte order. Key IDs reflect insertion order,
    -- which can be the reverse of the order used by a concurrent import.
    FOR queued_key IN
        SELECT q.key_id FROM pushed_memo_prune_queue q
        JOIN pushed_memo_keys k ON k.id = q.key_id
        WHERE q.transaction_id = NEW.transaction_id
        ORDER BY convert_to(k.key, 'UTF8'), q.key_id
    LOOP
        PERFORM prune_pushed_memo_key(queued_key);
    END LOOP;
    DELETE FROM pushed_memo_prune_queue WHERE transaction_id = NEW.transaction_id;
    DELETE FROM pushed_memo_prune_batches WHERE transaction_id = NEW.transaction_id;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER queue_unused_pushed_memo_key
AFTER DELETE ON compact_pushed_statement_writes
FOR EACH ROW EXECUTE FUNCTION queue_unused_pushed_memo_key();

CREATE OR REPLACE TRIGGER queue_unused_pushed_memo_key
AFTER DELETE ON compact_pushed_entity_handles
FOR EACH ROW EXECUTE FUNCTION queue_unused_pushed_memo_key();

DROP TRIGGER IF EXISTS prune_queued_pushed_memo_keys ON pushed_memo_prune_batches;
CREATE CONSTRAINT TRIGGER prune_queued_pushed_memo_keys
AFTER INSERT ON pushed_memo_prune_batches DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION prune_queued_pushed_memo_keys();

-- A cascading purge locks the referenced rows before pruning dictionary keys.
-- An import that will write several statements locks its entire parent set first.
-- A graph rebuild can delete many facts in heap order. Separate it from
-- compact multi-fact imports in the same knowledge base, before either writes.
CREATE OR REPLACE FUNCTION lock_pushed_memo_graph(memo_kb uuid, rebuilding boolean)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    lock_id bigint := hashtextextended('utopia:pushed-memo-graph:' || memo_kb::text, 0);
BEGIN
    IF rebuilding THEN
        PERFORM pg_advisory_xact_lock(lock_id);
    ELSIF (SELECT compact_writes FROM pushed_memo_storage WHERE singleton) THEN
        RETURN pg_try_advisory_xact_lock_shared(lock_id);
    END IF;
    RETURN true;
END;
$$;

CREATE OR REPLACE FUNCTION lock_pushed_statement_parents(memo_chunk uuid, memo_facts uuid[])
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1 FROM chunks WHERE id = memo_chunk FOR KEY SHARE;
    PERFORM 1 FROM facts WHERE id = ANY(memo_facts) ORDER BY id FOR KEY SHARE;
END;
$$;

CREATE OR REPLACE FUNCTION remember_pushed_statement(
    memo_chunk uuid, memo_ord int, memo_key text, memo_fact uuid
) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    compact_key bigint;
    created_key boolean;
BEGIN
    -- A purge can have deleted the visible tuple in an uncommitted transaction.
    -- Wait for its outcome before treating the mapping as already stored.
    IF EXISTS (SELECT 1 FROM compact_pushed_statement_writes
               WHERE chunk_id = memo_chunk AND ord = memo_ord FOR KEY SHARE)
    THEN RETURN;
    END IF;

    IF (SELECT compact_writes FROM pushed_memo_storage WHERE singleton) THEN
        IF EXISTS (SELECT 1 FROM pushed_statement_writes
                   WHERE chunk_id = memo_chunk AND ord = memo_ord FOR KEY SHARE) THEN
            RETURN;
        END IF;
        PERFORM lock_pushed_statement_parents(memo_chunk, ARRAY[memo_fact]);
        SELECT key_id, created INTO compact_key, created_key FROM find_or_add_pushed_memo_key(memo_key);
        INSERT INTO compact_pushed_statement_writes (chunk_id, ord, key_id, fact_id)
        VALUES (memo_chunk, memo_ord, compact_key, memo_fact)
        ON CONFLICT (chunk_id, ord) DO NOTHING;
        -- Retry losers can share an existing key lock. Trying to prune that
        -- key would make them upgrade their compatible locks against each other.
        IF NOT FOUND AND created_key THEN
            PERFORM enqueue_pushed_memo_prune(compact_key);
        END IF;
    ELSE
        INSERT INTO pushed_statement_writes (chunk_id, ord, key, fact_id)
        VALUES (memo_chunk, memo_ord, memo_key, memo_fact)
        ON CONFLICT (chunk_id, ord) DO NOTHING;
    END IF;
END;
$$;

CREATE OR REPLACE FUNCTION remember_pushed_entity(
    memo_chunk uuid, memo_key text, memo_entity uuid
) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (
            SELECT 1 FROM compact_pushed_entity_handles h JOIN pushed_memo_keys k ON k.id = h.key_id
            WHERE h.chunk_id = memo_chunk AND k.digest = sha256(convert_to(memo_key, 'UTF8')) AND k.key = memo_key
            FOR KEY SHARE OF h
        )
    THEN RETURN;
    END IF;

    -- Keep wide keys subject to the original (chunk_id, key) B-tree constraint.
    -- The legacy index can accept some long, compressible strings. Let it decide
    -- for these keys so every compact reference can still be expanded on rollback.
    IF (SELECT compact_writes FROM pushed_memo_storage WHERE singleton)
       AND octet_length(memo_key) <= current_setting('block_size')::int / 8 THEN
        IF EXISTS (SELECT 1 FROM pushed_entity_handles
                   WHERE chunk_id = memo_chunk AND key = memo_key FOR KEY SHARE) THEN
            RETURN;
        END IF;
        PERFORM 1 FROM chunks WHERE id = memo_chunk FOR KEY SHARE;
        PERFORM 1 FROM entities WHERE id = memo_entity FOR KEY SHARE;
        INSERT INTO compact_pushed_entity_handles (chunk_id, key_id, entity_id)
        VALUES (memo_chunk, intern_pushed_memo_key(memo_key), memo_entity)
        ON CONFLICT (chunk_id, key_id) DO NOTHING;
    ELSE
        INSERT INTO pushed_entity_handles (chunk_id, key, entity_id)
        VALUES (memo_chunk, memo_key, memo_entity)
        ON CONFLICT (chunk_id, key) DO NOTHING;
    END IF;
END;
$$;
