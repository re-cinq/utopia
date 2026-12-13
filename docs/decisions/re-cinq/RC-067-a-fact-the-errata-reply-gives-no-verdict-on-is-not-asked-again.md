# RC-067 · A fact the errata reply gives no verdict on is not asked again

> re:cinq fork only. Status: proposed 2026-12-13. Upstream: not yet proposed.

## Context

The errata agent (0044 decision 7) reviews a document until each of its live typed facts has a row in
`errata_actions`: `errata::documents_due` returns a document as long as one of them has none. A fact gets a row
only when the model's reply has a verdict on it. Two replies leave none:

- a readable reply that skips a fact;
- a reply that is not valid JSON as a whole, for example one row in the middle missing a bracket, or a reply cut
  off at the end. The whole reply was dropped and the job failed and retried.

Either way the document stays due and is sent again, with the same facts and the same 16,000 characters of text,
on every run of the job. Measured on the internal cluster on 2026-12-12 (re.104), errata runs of the last 24 hours:

| runs of one document that day | documents | runs | model cost |
| --- | --- | --- | --- |
| 1 | 1,192 | 1,192 | $3.59 |
| 2 to 10 | 921 | 3,112 | $11.63 |
| 11 or more | 105 | 4,392 | $22.63 |

$13.40 of that day's $37.85 went to runs that recorded nothing at all. One document was reviewed 635 times in a
week. Over 7 days, 560 errata jobs ended as failed and about 155 as done.

## Decision

**A fact the reply gives no verdict on is recorded as reviewed: action `keep`, status `refused`, detail
`no verdict in the reply`.** The fact stays as it is, and the document is not due again because of it.

**A reply that is not valid JSON as a whole still counts its complete rows.** `parse_errata_response` reads each
row after the `"a"` key on its own. A row still needs a known fact id and action, and additions still count only
when every given fact got a verdict. A reply with no readable row counts as a reply with no verdicts.

**An unreadable second vote counts as no vote,** so a fact the first vote wanted to retract or revise is kept, as
for a vote that is missing.

Only a failed call to the model leaves the facts unreviewed and fails the job, as before.

## Consequences

- Each document costs at most the requests of one review per new fact. A document whose facts the model skips is
  no longer reviewed again and again.
- A fact the model skipped is not reviewed. The extracted fact stays live, the same outcome as a `keep`; the row
  says why, so a person can find these facts by `detail`.
- A row's damage no longer drops the verdicts on the other facts of the batch.

## Tests

- `complete_rows_count_when_the_reply_is_damaged_in_the_middle_or_cut_off` (crates/utopia-extract/src/errata.rs).
- `a_fact_the_reply_skips_is_booked_as_a_refused_keep_and_not_asked_again` (crates/utopia-server/src/errata_tests.rs).
- `an_unreadable_reply_books_every_fact_as_a_refused_keep_and_the_job_succeeds`, which replaces
  `an_unreadable_reply_leaves_the_facts_unreviewed_and_the_job_retries`.

## Not decided here

- A document with many typed facts is still reviewed over several runs, a few facts each, and each run sends the
  whole document text again. Whether the unflagged facts after the first sample should be reviewed at all is a
  separate question.
