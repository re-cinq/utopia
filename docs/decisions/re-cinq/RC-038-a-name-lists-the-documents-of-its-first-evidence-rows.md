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

**A name lists the documents of its first 32 evidence rows in key order (`NAME_EVIDENCE_READ`, by
`chunk_id`), each document once and in document order.** ([validated by a_name_with_many_sources_lists_the_documents_of_its_first_rows_and_counts_all](crates/utopia-store/tests/store/a_name_is_a_fact.rs#L124))

- A row without a document is one of those 32 rows and adds no document, so the read never goes
  past 32 rows. ([validated by a_name_with_many_sources_lists_the_documents_of_its_first_rows_and_counts_all](crates/utopia-store/tests/store/a_name_is_a_fact.rs#L124))
- The same evidence always gives the same list, whatever plan the database picks. ([validated by a_name_with_many_sources_lists_the_documents_of_its_first_rows_and_counts_all](crates/utopia-store/tests/store/a_name_is_a_fact.rs#L124))

**A name still counts every evidence row, those without a document included.** ([validated by a_name_with_many_sources_lists_the_documents_of_its_first_rows_and_counts_all](crates/utopia-store/tests/store/a_name_is_a_fact.rs#L124))

**Each name says `document_ids_partial`: true when it has more evidence rows than the list reads,
false when it has at most that many, so a caller knows the list may leave documents out.** ([validated by the_entity_detail_and_entity_facts_say_when_a_names_document_list_is_partial](crates/utopia-server/src/api/mcp_tests.rs#L1179))

- The entity detail route and the MCP entity tool (`entity_facts`) both give each name its
  `evidence_count` and this flag. ([validated by the_entity_detail_and_entity_facts_say_when_a_names_document_list_is_partial](crates/utopia-server/src/api/mcp_tests.rs#L1179))
