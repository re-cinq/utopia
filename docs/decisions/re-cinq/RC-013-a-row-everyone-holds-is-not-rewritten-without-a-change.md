# RC-013 · A row everyone holds is not rewritten without a change

> re:cinq fork only. Status: accepted 2026-11-28. Upstream: not yet proposed.

## Context

A few rows of a base are referenced by almost every job: the source a push arrives through, and entities most documents mention (the repository, a file). Every insert that points at such a row holds it through its foreign key until the transaction ends. When several transactions hold a row at once and one of them updates it, Postgres records the holders together (a MultiXact), and every later reader of the row has to resolve that record before it knows which version it may see.

Three places updated such rows without changing what they say:

- `resolution::refresh_disambiguators` set `disambiguator = NULL` on a uniquely named entity whether or not it carried one, each time the entity was resolved.
- `resolution::touch_entity` stamped `updated_at` on every mention. Nothing in Utopia reads an entity's `updated_at`.
- `sources::finish_sync` wrote status, time and count onto the source row at the end of every sync. A push source finishes a sync per pushed document.

On the internal cluster on 2026-11-28 (re.53, 24 workers), 60 samples of `pg_stat_activity` had 70% of the active sessions waiting on MultiXact locks (`MultiXactMemberSLRU` 40.5%, `MultiXactOffsetSLRU` 14.6%, `MultiXactMemberBuffer` 7.5%, `MultiXactOffsetBuffer` 5.4%); that morning all lightweight locks together were about a quarter. In one minute `entities` took 1,778 updates and `sources` 363, for 145 statements extractions and 181 pushed documents. A statements extraction for `re-cinq/lore-security` took 9.9 s on average, against 5.7 s that morning for documents of the same size. Postgres 16 keeps a small fixed cache for these records.

## Decision

**A row is written when what it says changes.**

- `refresh_disambiguators` clears a disambiguator only on a row that carries one.
- `touch_entity` moves `updated_at` at most once a minute per entity.
- `finish_sync` writes a success onto a source that is already `ok`, with the count it already shows, at most every 10 seconds. A failure is written at once, and so are the first success after a failure or after any other status and a success with another count.

## Consequences

- In a local run (first push of 100 statements, functions and tests, 438 statements extractions, 24 workers, two runs each) the share of samples waiting on MultiXact locks went from 67% and 43% to 0% and 0%, and the queue was empty after 33 s and 35 s instead of 52 s and 38 s. The job times of single runs vary widely (407 s to 762 s unchanged); the MultiXact share is the stable figure. The graph answers of all runs are the same as the unchanged build's (1,099 reads each).
- An entity's `updated_at` can be up to a minute behind its last mention.
- On a source that takes pushes in quick succession, `last_sync_at` can be up to 10 seconds behind the last push. `last_sync_added` is the last push's count. On the cluster the count of the busiest source did not change once in its 50 kept runs.
- A skipped success does not wait for the row. When a push fails and another push to the same source succeeds while the failure is still being written, the success can read the source as `ok` and be skipped; the source then says `failed` until its next push, which is written at once. Before, the two writes queued on the row and the later one stood.
- Foreign keys still hold these rows while a document is written; rows held by several transactions at once still get a MultiXact. What goes away is the update that made every reader resolve it. Freezing MultiXacts earlier and a larger cache for them (configurable from Postgres 17) are settings of the database and are left open.
