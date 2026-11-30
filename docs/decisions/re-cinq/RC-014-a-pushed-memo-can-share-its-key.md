# RC-014 · A pushed memo can share its key

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Statement pushes retain a mapping from each chunk and ordinal to the canonical
statement and its fact. Entity mappings retain the canonical entity entry and
the entity it resolved to. Re-pushing uses these mappings to reuse live facts and
entities from the previous extracted version. Key strings can recur across
versions and documents while their mappings must remain distinct.

## Decision

Store the exact key text once in a database-wide dictionary. Compact mappings
keep their chunk, ordinal where applicable, and fact or entity. The key digest
keeps the lookup index bounded. Confirm the original bytes before reusing its ID.
Resolve original text through read views so the existing re-push matching keeps
its ordering and exact equality. Keep the original tables readable.

The additive migration leaves compact writes disabled and leaves existing rows
in place. This avoids a heap rewrite or a bulk insert during app startup. The
decision to enable compact writes follows a separate rollout with a concurrent
import benchmark, including shared-key locks, ingest throughput, and disk and WAL
headroom. Stop and drain import writers before toggling the storage setting.

## Rollback and existing data

After applying 9020, a rollback build must still include that migration so
startup accepts the database's migration history. If there have been compact
writes, turn them off and keep the read support for both formats until compact
rows have been expanded into the original tables and validated with import
workers and purges stopped. Allow disk and WAL headroom for both copies during expansion.
Compare the full tuples in both directions (including multiplicity) before
removing compact mappings. Disabling compact writes alone does not copy rows.

Entity keys larger than one eighth of a PostgreSQL page still go through the
original table. Its index can store long compressible text and rejects text
that cannot fit. Compact mode therefore preserves the same input and rollback
behavior for wide keys. Statement keys have no legacy text-index limit.

Recovering space from the existing mappings requires a separate, batched
backfill and physical space reclamation plan. Deleting the last mapping also
deletes the unused dictionary key, including when a document or graph is purged.
The purge checks its accumulated keys once per transaction. Under PostgreSQL's
fixed-snapshot isolation, concurrent purges may receive a serialization failure
and must retry the whole transaction.
