# RC-075 · Errata shows a fact the names it carries

> re:cinq fork only. Status: proposed 2026-12-16. Builds on
> [RC-073](RC-073-errata-reads-the-part-a-fact-came-from.md) decision 1. Upstream: not yet proposed.

## Context

Since RC-073 a request shows, for each fact, a window of `PART_CHARS` (800) characters centred on the fact's quote in
the chunk it was read from. The request lists the fact under its subject and its object, and the prompt lets the model
retract a fact whose name the text does not hold. The quote is often not where the name is. A statement in a
specification stands under a heading that names it, and the chunk opens with that heading; the fact's quote is the
statement's text, or the link at its end. The window then starts after the name, and the model answers that the
document does not name it.

Internal cluster, all bases, the 854 keep, retract and revise verdicts from the deploy of `0.1.0-re.114`
(15 Dec 2026 17:47 UTC) to 16 Dec 08:30 UTC:

| Where the subject's name is | Verdicts | Retract | Share |
| --- | --- | --- | --- |
| inside the window | 573 | 67 | 12 % |
| in the chunk, outside the window | 189 | 94 | 50 % |
| not in the chunk | 92 | 19 | 21 % |

Of the 94 retracts in the second row, 91 are on `validated_by` and 91 give as their reason that the document does not
contain or name the subject; all are held for a person, none was applied. In 185 of the 189 the name lies before the
window: by 90 characters at the median, 437 at the ninth decile, 671 at most. In 115 of the 189 the quote alone is as
long as the window or longer, so the window holds nothing but the quote's first 800 characters. In all 189 the name
occurs once in the chunk: on a heading line in 154, as a list or bold label in 28. The object's name shows the same on
fewer facts (53 verdicts with it in the chunk and outside the window).

## Decision

**The part a fact is shown holds the fact's names where its chunk has them.** The names are the subject and, when the
object is a thing and not a value, the object, as the request lists them. A name is looked for as a name of its own,
ASCII case ignored: `FR-7` is not found in `FR-70` or `FR-7.1`, nor `finding` in `REVIEW_FINDINGS`; Han text needs no
separator (the Latin word edges of `names::contains_at_word_edges`). Of the places it occurs, the one nearest to the quote counts.

1. When the window around the quote holds every such name, the fact is shown that window, as before.
2. Otherwise, when the quote and the names fit in `PART_CHARS`, the fact is shown one window of `PART_CHARS` with
   them in its middle.
3. Otherwise a name the quote's window does not hold is shown in a part of its own, a quarter of `PART_CHARS` from
   where the name starts, and the quote's window is smaller by that part. Two names at most get a part, so the quote
   keeps at least half of `PART_CHARS`. A name longer than a part is left out. Room a name's
   part leaves by overlapping the quote's window goes back to the quote.

A fact's parts are at most `PART_CHARS` characters together, so a request stays within `DOC_CHARS` as RC-073 says.
Parts of one chunk that touch are merged and parts are shown in document order, as before.

Unchanged: which chunk a fact is shown from, which documents are due, which facts are chosen, what is offered for
additions, the prompt, and the store's quote check.

## Consequences

- Applied to the 854 verdicts above, the parts hold the subject's name in all 189 cases and the object's in all 53,
  and every name the window held before is still held. 220 of the 854 facts are shown other text than before, 116 of
  them in two or three parts; no fact is shown more than 800 characters.
- A quote longer than the room left is shown from its start, as a quote longer than the window was before; it loses up
  to a quarter of the window per name shown beside it, less when the name stands right before it.
- A request is as long as before: the window moves or is split, it does not grow.
- A name the chunk does not hold changes nothing. A name the fact's chunk does not hold (92 of the 854 verdicts, 19
  retracts), for example one that stands only in a heading further up, is still not shown.
- The prompt still says the model gets the document, while it gets parts of it. Whether to say so is left open here:
  it changes what the model is asked and belongs with a run of the typed benchmark.
- Proposals already held are not judged again.
- 91 of the 94 retracts measured are on `validated_by` facts read from a specification's text. A relation an edge set
  holds keeps no phrase bound (RC-063), so a base whose `validated_by` has moved to edge sets (RC-072) is expected to
  have no such facts to review; that was not checked here.

## Tests

- `a_name_the_window_around_the_quote_holds_leaves_it_where_it_is` (1).
- `a_name_the_chunk_lacks_leaves_the_window_around_the_quote` (1).
- `a_name_the_window_around_the_quote_misses_is_brought_into_the_window` (2).
- `of_several_places_a_name_occurs_the_one_nearest_the_quote_is_shown` (2).
- `a_name_too_far_from_the_quote_is_shown_in_a_part_of_its_own` (3).
- `a_name_before_a_quote_longer_than_the_window_is_shown_and_the_quote_keeps_the_rest` (3).
- `a_name_right_before_a_long_quote_costs_the_quote_only_the_names_own_characters` (3).
- `a_part_for_one_name_does_not_cost_the_other_name_its_place` (3).
- `a_fact_whose_quote_the_chunk_does_not_hold_is_shown_the_chunks_start_and_its_name` (3).
- `a_name_is_found_whatever_its_case`, `a_longer_identifier_is_not_taken_for_the_name`,
  `a_name_inside_a_longer_word_or_identifier_is_no_occurrence`, `a_name_in_han_text_needs_no_separator`, `a_name_is_placed_by_characters_not_bytes` (how a
  name is looked for).
- `a_fact_is_reviewed_with_the_name_it_carries_in_view` (2, end to end).
