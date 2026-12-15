# RC-073 · Errata reads the part a fact came from, and offers each part for additions once

> re:cinq fork only. Status: proposed 2026-12-15. Builds on [0044](../0044-the-ontology-is-a-view-over-what-documents-say.md)
> decision 7 (the errata agent) and on [RC-067](RC-067-a-fact-the-errata-reply-gives-no-verdict-on-is-not-asked-again.md).
> Upstream: not yet proposed.

## Context

The errata agent shows the model the first 16,000 characters of a document (`DOC_CHARS`) with up to 20 of its facts,
and reviews at most 40 facts a run. A document with more facts is due again until each one has a verdict. For a long
document that goes wrong in three ways:

- **A fact is judged against text it was not read from.** A fact read from page 20 is checked against page 1, so
  the model proposes retracting it. One document of 374,000 characters got 568 retract proposals in a day. They are
  held for a person, and in the 30 days to 13 Dec 2026 34,421 errata proposals were held and none was decided.
- **The same additions are asked for again on every run.** Every run asks for additions from the same 16,000
  characters. On that document 1,606 additions in a day came down to 100 distinct facts; one sentence was added 52
  times. The store merges them, so nothing is corrupted, but each one is paid output.
- **Most of a long document is never offered for additions,** because only its head is ever shown.

Internal cluster, 13 Dec 2026: errata cost about $48 of the day's model spend; $34 of it went to documents reviewed
more than once that day. On 14 Dec, 759 documents were reviewed more than once, in 2,797 runs; they used 17.6M of
the day's 27.0M prompt tokens and 2.8M of its 4.2M completion tokens.

Chunks vary widely: the median live chunk is 1,347 characters, but one in ten is over 41,000.

## Decision

**1. A request shows the parts of the document its facts were read from.** For each fact, one evidence chunk that
`fact_evidence` records for it in this document (for the typed fact or for its source statement): the first, in document
order, in which its quote occurs, or its first when no quote is found. From that chunk the request carries a window of
`PART_CHARS` characters around the fact's quote: the whole chunk when it is that short, otherwise the window centred on
where the quote occurs, or the chunk's start when the quote is not found. Windows of
one chunk that touch are merged; parts are shown in document order, separated by a line `…`. `PART_CHARS` is
`DOC_CHARS / FACTS_PER_REQUEST` (800), so the facts' parts of one request never exceed `DOC_CHARS`.

**2. The rest of the request's room goes to text not yet offered for additions.** Live chunks of the document that no
earlier request offered are added in document order, each from its start, until the text reaches `DOC_CHARS`.

**3. Each chunk is offered for additions once.** A request asks for additions only when it shows text of at least one
chunk no earlier request offered; the chunks it shows are then recorded as offered (`errata_offered_chunks`). A
request that shows no new chunk tells the model to add nothing. An addition whose quote is in the document but not in
the text of a chunk this request offered for the first time is dropped before the store sees it. An addition whose quote
is not in the document at all still reaches the store, which refuses it and records why, as before.

**4. The second vote reads the same text as the request it checks.**

Unchanged: which documents are due, which facts are chosen and in what order, the 0027 gate, and the check that a
quote is the document's own words (it reads the whole current text, as before). A document with no typed facts is
still reviewed once for additions; its request shows the text of step 2, which for a new document is its head, as
today.

## Consequences

- A retract or revise vote is about the text the fact came from, so a correct fact on page 20 is no longer proposed for
  retraction because page 1 does not mention it.
- Additions are asked for once per chunk, so a long document's repeated runs stop paying for the same additions.
  Across runs, the whole document is offered for additions, not only its head.
- A request is at most as long as today's (`DOC_CHARS`) and is often shorter, once a document has been offered whole.
- A chunk counts as offered once any of its text was shown: a long chunk shown only as a window around a quote, or cut
  where the room ran out, is not offered again for the rest of its text. Today nothing past the first 16,000 characters
  is offered at all.
- A fact whose evidence chunk was superseded by a newer version of the document is judged against the text it was read
  from. A retract or revise quoting text that is no longer in the document is refused by the existing quote check.

## Tests

- `a_fact_is_shown_the_window_around_its_quote_in_a_long_chunk` (1).
- `two_chunks_are_shown_in_document_order_separated_by_an_ellipsis_line` (1).
- `windows_of_one_chunk_that_touch_are_shown_once` (1).
- `a_fact_read_from_several_chunks_is_shown_one_part` (1).
- `the_room_left_is_filled_with_chunks_not_yet_offered_in_document_order` (2).
- `fillers_are_cut_where_the_text_reaches_the_room` (2).
- `a_request_lists_the_chunks_it_shows_for_the_first_time` (3).
- `a_chunk_offered_for_additions_is_not_offered_again` (3, store).
- `a_request_that_shows_no_new_text_asks_for_no_additions` (3, prompt).
- `a_long_document_is_reviewed_against_the_part_each_fact_came_from` (1, end to end).
- `an_addition_quoting_a_chunk_offered_before_is_dropped` (3, end to end).
