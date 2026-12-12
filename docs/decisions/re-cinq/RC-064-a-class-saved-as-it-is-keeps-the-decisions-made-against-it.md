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

## Amendment: the fingerprint names what the model was shown

The first part left the fingerprint hanging on `updated_at`. Any write that moves that time without changing the class,
a colour edit for one, still made the decisions against the class due.

**The fingerprint of a category-word decision is made of what the prompt shows.** For each candidate class: its id, its
key, label and description, and its ancestors (`ClassSnapshot::basis`). The time is no longer part of it.
([validated by a_class_edit_the_model_is_not_shown_asks_about_no_word_again](crates/utopia-server/src/type_alignment_tests.rs#L1285))

Each text is trimmed as the prompt trims it, and a label that says the same as the key counts as none, as the prompt
leaves it out.

**It is stored beside the old one.** `type_bindings.basis_content` (migration 9035) holds the new fingerprint.
`type_bindings.basis` keeps the fingerprint by time and is still written with every decision, so a build that reads
only `basis` finds what it expects and judges no base again.

**The fingerprint by time follows a class's time.** When a class's time moved and what the model is shown did not, the
round sets `basis` to the time as it is now, without asking the model, so the build that reads only `basis` finds
these decisions current as well.

**The new fingerprint names the `basis` it was written beside** (`<basis>/<fingerprint>`). A build that reads only
`basis` writes `basis` and leaves `basis_content` as it finds it. One that names another `basis` is the leftover of an
earlier decision and is not read as this one's (`Binding::shown_basis`).
([validated by a_decision_a_build_from_before_rewrote_is_not_read_by_a_leftover_fingerprint](crates/utopia-server/src/type_alignment_tests.rs#L1399))

**A decision from before is not judged because the fingerprint changed.** It has only the fingerprint by time. A round
that finds that one still current knows the classes were not written since the decision, so what they show now is what
the model saw: the decision gets the new fingerprint and the model is not asked. Its `decided_at` stays. All decisions of a round are
adopted with one statement.
([validated by a_decision_from_before_gets_the_new_fingerprint_without_the_model](crates/utopia-server/src/type_alignment_tests.rs#L1336))

**A decision from before whose class was written since is judged once.** The fingerprint by time cannot say whether
that write changed the text.
([validated by a_decision_from_before_whose_class_changed_is_judged_again](crates/utopia-server/src/type_alignment_tests.rs#L1371))

A round in which the candidate search failed adopts nothing: its candidates are the fallback's (RC-057).

## Consequences

- Importing the same ontology twice, or a version that changes only relations, asks the model about no category word.
- A decision is due again when a candidate's key, label, description or ancestors change, or when the search returns
  other candidates for the word. A new class, or a new embedding model, can still move the candidates of many words
  at once.
- Phrase decisions (`phrase_bindings`) still use `relation_types.updated_at`. The import does not write a relation it
  finds unchanged, so the event of 12 Dec does not reach them; moving them to the text is a separate change.
- The way back is a build that keeps migration 9035 and reads `basis` again; it judges nothing anew. The image from
  before the migration does not start against a migrated database (RE-CINQ.md, Migrations), as with every migration.
- `basis` can be dropped once no such build is to be gone back to.
- The round reads the key, label and description of every class of the base once at its start and once per decision it
  writes. With tens of classes that is nothing; a base with thousands of classes would want only the candidates read.
- A round that does have a whole base to judge still runs for hours and holds the base's lock (see RC-057). Nothing
  here stops it or asks a person first.
