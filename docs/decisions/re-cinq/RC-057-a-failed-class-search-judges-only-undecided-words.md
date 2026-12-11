# RC-057 · A failed class search judges only undecided words

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Category-word alignment (`align_types`) binds the words documents use for kinds of things ("leader", "company") to
classes. Each decision stores a fingerprint of the candidate classes the model was shown (`type_bindings.basis`). A
round judges a word again when the fingerprint it computes now differs from the stored one.

The candidates come from a search by embedding. When that search fails, the round falls back to the whole class list,
so new words still get a class while the embedding endpoint is down (#894). The fallback list is not the list the
search returns, so its fingerprint differs from every stored one, and every decided word counted as expired.

Measured on the internal cluster on 11 Dec 2026, base re-cinq/lore-security, 18 classes, about 8,800 category words:

- One round started at 09:04:30 UTC with a failed search. All 6,203 decisions it had written by 12:00 carry one and the
  same fingerprint; the 2,585 decisions before it carry 1,722 different ones. The classes had not changed since
  26 Nov.
- It judged about 40 words a minute with two model calls each, so the round ran about four hours instead of seconds.
- It holds the base's advisory lock the whole time. More than 400 other `align_types` jobs of the base ended at once
  as "already running", 74 new words waited without a class, and phrase alignment for the base, which is queued only
  when category-word alignment ends, did not run.
- The next round with a working search would have found every one of these fingerprints expired again and judged the
  whole base a second time.

## Decision

**A round whose class search failed judges only words that have no decision yet.** A decided word keeps its decision
and its fingerprint: it was judged against the retrieved candidates, and nothing says those changed.
([validated by a_retrieval_error_judges_only_words_without_a_decision](crates/utopia-server/src/type_alignment_tests.rs#L1080))

**Such a round checks only the words it decided when it ends.** The others were left out on purpose; comparing them with
the fallback candidates would find them all expired and queue the base again at once.
([validated by a_retrieval_error_judges_only_words_without_a_decision](crates/utopia-server/src/type_alignment_tests.rs#L1080))

**A word decided in such a round carries the fallback's fingerprint.** Once the search works again, its fingerprint
differs and only that word is judged again. This needs no new state: the stored fingerprint already says which
candidates a decision saw.

**The decided words left out are checked again ten minutes later.** Such a round may be the only one an ontology edit
queued, so it queues one later round (`{"kb_id", "search_retry": true}`), deduplicated against queued rounds. A retry
that finds the search still failing asks the model nothing about decided words and queues the next one, so the retries
cost one failed search every ten minutes and end with the outage. A plain round queued by a document keeps running at
once. ([validated by a_retrieval_error_judges_only_words_without_a_decision](crates/utopia-server/src/type_alignment_tests.rs#L1080))

**A base without classes does not search.** Every word is recorded as "none" without the model, as before, whether or
not the embedding endpoint answers.

**The failure stays visible.** The round logs that the search failed and how many words it judged and kept.

New words still get a class while the search is down, as #894 requires.
([validated by a_retrieval_error_falls_back_to_the_whole_class_list](crates/utopia-server/src/type_alignment_tests.rs#L1004))

## Consequences

- A class changed while the search is down is not seen by decided words until a round with a working search runs: at
  the latest the retry ten minutes after the search works again.
- A round still holds the base's lock for as long as it has words to judge. A base whose classes really change, or a
  first alignment of a large base, can still run for hours. Ending a round after a bounded number of words and queueing
  its continuation, as RC-054 does for recomputes, is a separate change.
- Phrase alignment does not search candidates by embedding and has no such fallback; it is not changed.
