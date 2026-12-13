# RC-071 · A name is embedded once per base

> re:cinq fork only. Status: proposed 2026-12-13. Builds on [0041](../0041-a-name-is-a-claim-about-an-entity.md) decision 3 (a name has
> a vector) and on the `embed_names` task (#1296). Upstream: not yet proposed.

## Context

Each chunk sends the name of every named thing it lists to the embedding endpoint (`extraction_open::embed_names`,
one call per 16 names), whether or not the base already holds a vector for that name. The `embed_names` task then
embeds each new name fact again (`embed_pending_names`): its own comment says one call was not worth avoiding.

Internal cluster, 13 Dec 2026, last 24 hours: 97,019 chunks read, 12,730 name vectors stored for 11,588 distinct
names. In all, 238,245 vectors hold 217,166 distinct names per base. Nearly every name a chunk sends has a vector
already. Names are short, so the money is small (well under a dollar a day with `gemini-embedding-001`); what costs
is the round trip in each chunk and the slots of the embedding gate it holds while the chat model waits behind it.

## Decision

**A name that already has a vector in its base is not embedded again.** The vector of the same name text is reused.

1. `name_vectors::stored_for(pool, kb_id, names, dims)` returns, for each name, a vector the base already stores for
   a live name fact with exactly that text (case kept: the endpoint was sent the text as written), of the given dimension
   when one is configured. Looked up by value first (`facts_value_text_idx`, as `names::named_ids`), one query per
   batch.
2. A chunk sends to the endpoint only the names `stored_for` does not return; the vectors it returns stand for the
   others.
3. The `embed_names` task copies a stored vector to a pending name fact with the same text, and embeds the rest.

Nothing changes for an identity name (it gets no vector, 0071) or for a base without an embedding model.

## Consequences

- About one embedding call per chunk fewer on a base that has seen its names before, and about half the calls of the
  `embed_names` task.
- A vector is reused across entities that share a name text. It is the vector the endpoint would have returned for
  that text, so recall does not change.
- A base whose embedding model changed keeps reusing vectors of the old model of the same dimension, as it already
  keeps them for its existing names today. Re-embedding a base after a model change is not decided here.

## Tests

- `a_stored_vector_is_found_by_its_exact_name_text` (1).
- `a_chunk_embeds_only_the_names_without_a_stored_vector` (2).
- `the_embed_names_task_copies_a_stored_vector_to_a_pending_name_with_the_same_text` (3).
- `the_embed_names_task_embeds_a_new_name_text_once_for_all_its_pending_facts` (3: several pending facts of one new text
  are embedded in one call).
