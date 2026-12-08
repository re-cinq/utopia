# RC-038 · A name lists the documents of its first evidence rows

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Every `GET /kbs/{kb}/entities/{id}` lists the entity's names (`names::for_entity`), and each name
carries the documents its evidence comes from and the number of its evidence rows. A name fact
gathers one evidence row per chunk that mentions it. In a mirrored repository a source file's name
is mentioned by every chunk about that file: on the internal cluster on 2026-12-08 (re.78) one source
file's name had 19,489 evidence rows from 4,220 documents, and its 29 definitions' names 116,218 rows
together. `fact_evidence` holds 179 million rows (36 GB), and `document_id` is not part of its key, so
listing every document read each of those rows from the table.

Lore reads one entity detail per traced file and per definition. For that file the name list alone
ran 7.2 s, waiting on disk reads, and Lore's 10 s limit for a trace read was missed. Warm, the same
read took 87 ms; it is the cold reads of scattered rows that cost the time.

## Decision

**A name lists the documents of at most 32 of its evidence rows (`NAME_EVIDENCE_READ`), the first
in key order, listed in document order, and still counts every row.** ([validated by a_name_with_many_sources_lists_the_documents_of_its_first_rows_and_counts_all](crates/utopia-store/tests/store/a_name_is_a_fact.rs#L124))

The count reads only the evidence key, once per name, so it stays exact without touching the rows.
Taking the first rows in key order keeps the list the same for the same evidence, whatever plan the
database picks. A row without a document is one of those rows and adds no document, so the read
never goes past 32 rows.

**Each name says `document_ids_partial`, true when it has more evidence rows than the list reads, so
a caller knows the list may leave documents out.** ([validated by a_name_with_many_sources_lists_the_documents_of_its_first_rows_and_counts_all](crates/utopia-store/tests/store/a_name_is_a_fact.rs#L124))

- The entity detail route serializes the name as it is, so it carries the flag.
- The MCP entity tool passes the flag and `evidence_count` on. ([validated by entity_facts_says_when_a_names_document_list_is_partial](crates/utopia-server/src/api/mcp_tests.rs#L1156))

## Consequences

- An entity detail reads at most 32 evidence rows per name instead of every one. Measured locally
  with one name of 19,489 evidence rows scattered among 409,000, shared buffers cold: 11,250 pages
  read before, 190 after (92 ms to 3 ms with the files in the OS cache).
- A name with more sources lists only some of their documents; `evidence_count` says how many
  there are. The web UI shows only the count for a name; the MCP entity tool says when its list is
  partial.
- The fact rows of an entity detail (`graph::entity_detail`) still list every document of a fact's
  evidence. That is a separate change if it shows up as slow.
