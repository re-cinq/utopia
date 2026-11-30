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

Before enabling compact writes, the previous app version can use the original
tables. After enabling them, turning the setting off returns new writes to the
original format. Keep an app version that reads both formats until compact rows
have been expanded back into the original tables and validated with the import
workers stopped.

Recovering space from the existing mappings requires a separate, batched
backfill and physical space reclamation plan. Dictionary keys remain available
when their mappings are deleted. Measure dictionary growth before defining a
pruning policy.
