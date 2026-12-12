# RC-064 · A class saved as it is keeps the decisions made against it

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Category-word alignment (`align_types`) stores, with each decision, a fingerprint of the candidate classes the model
was shown (`type_bindings.basis`): each class's id, its `updated_at` and its ancestors. A round judges a word again
when the fingerprint it computes now differs from the stored one (RC-057 describes the same mechanism).

`updated_at` stands in for "what the model saw of this class". An ontology import wrote every class the file names and
set `updated_at = now()`, whether or not the file said anything new about it. So an import that changed no class made
every decision of the base expire.

Measured on the internal cluster on 12 Dec 2026:

- Between 13:34 and 13:51 UTC a source imported a new version of its ontology into four bases. The version changed
  the domains and comments of some relations and no class. All 18 classes of each base got a new `updated_at`; before
  that the classes had not changed since 26 Nov.
- The two large bases were judged again as a whole: 8,946 of 9,019 category words in one, 8,280 of 8,360 in the other.
  A normal hour decides 1 to 13 words.
- The main round of the largest base ran from 13:50 to 16:38 UTC, two model calls a word. Until the evening
  `align_types` had run for 543 minutes in total and the recomputes that follow it (`materialize_typed`) for 249.

This is the second time in two days that a whole base was judged again without a class having changed. RC-057 was the
first: there the fingerprint moved because the candidate search failed.

## Decision

**An import that says nothing new about a class leaves its `updated_at`.** `update_type_from_import` sets the time
only when the label, the description or the display hints differ from what is stored. An empty description in the file
keeps the stored one, as before, and is no change.
([validated by an_import_that_changes_no_class_asks_the_model_about_no_word_again](crates/utopia-server/src/type_alignment_tests.rs#L1172))

**An import that changes a class still makes its words due.** A new description moves `updated_at`, the fingerprint
differs, and the words judged against that class are judged again.
([validated by an_import_that_changes_a_class_description_asks_about_its_words_again](crates/utopia-server/src/type_alignment_tests.rs#L1217))

**Saving a class in the editor without changing it does the same.** `update_entity_type` sets the time only when the
label, the colour, the shape or the description differ. A change of parents alone did not need the time before either:
the ancestors are part of the fingerprint on their own.
([validated by saving_a_class_unchanged_asks_the_model_about_no_word_again](crates/utopia-server/src/type_alignment_tests.rs#L1251))

## Consequences

- Importing the same ontology twice, or a version that changes only relations, asks the model about no category word.
- The fingerprint still hangs on a time, not on the text the model was shown. Anything else that sets
  `entity_types.updated_at` without changing the class would expire the base again; today the one other writer is
  `adopt_iri_onto_key`, which writes only when a class gets an IRI for the first time. Fingerprinting the label, the
  description and the key the prompt shows, for category words and for phrases (`phrase_bindings`, which uses
  `relation_types.updated_at` the same way), is a separate change. It needs a one-time rewrite of the stored
  fingerprints so that it does not expire every base itself.
- A change of colour or shape still moves the time and expires the decisions against that class, although the model is
  shown neither. Left as it is until the fingerprint hangs on the text.
- A round that does have a whole base to judge still runs for hours and holds the base's lock (see RC-057). Nothing
  here stops it or asks a person first.
