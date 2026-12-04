# RC-028 · A new document date recomputes what it moves

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

A fact's witness is the earliest date among its evidence (RC-026). Rows a person wrote, `known_as`
and the other rows that are neither open statements nor typed rows following statements are dated
by the documents that cite them: their witness is the earliest of those documents' dates. An open
statement reads the date its section stated, else the date its document's version kept, else the
document's own date.

A document can take a new date: new content that brings a source date (an upload over an existing
document, a pushed statements document, an RSS item), or a date read from its content. Nothing
recomputed the facts that cite it. A witness the old date held stayed when the new date was later,
and an earlier new date did not move a row dated by its documents.

Before RC-026 an unrelated delete or restore that cited the same fact sometimes corrected this as a
side effect. Since RC-026 it no longer does, because a live piece with the stored date still proves
the stored witness.

A second, smaller gap: when two evidence rows stand for the same date with different section names,
`graph::attest_statement` kept the name of the row dated last, while the recompute
(`documents::reattest_tx`) takes the row with the lowest chunk id. The name a fact showed depended
on the order in which documents were dated, and changed on the next recompute.

## Decision

**A document that takes a new date queues the recompute of the rows dated by it that the date can
move.** `documents::queue_redated_tx` runs in the same transaction as the date change, after the
caller locked the document row. It is called by `replace_content_and_enqueue_processing`,
`upsert_source_document_tx` (both content paths) and `set_content_date`. It looks only at the rows
dated by documents that this document cites. It first runs the check below, which holds the rows it
reads, then compares the new date with the witnesses as held. A row is queued when:

- the new date is earlier than its witness, or its witness is empty;
- or the delete rule of RC-026 would recompute it (`witnesses_that_can_move_tx`): the old date is no
  later than its witness, or no live piece on another document proves the stored witness under
  `FOR SHARE ... SKIP LOCKED`. A document dated for the first time has no old date, so only the
  proof counts.

The proof check holds the documents it counts on. A re-date of one of them waits until this
transaction ends, and a document another re-date is changing right now proves nothing, so two
documents re-dated at the same time never both count on each other's old date. The queue goes
through `defer_reattest_tx` (RC-027) and a worker runs it.

Open statements and the typed rows that follow them are not queued. An open statement reads the date
its section stated or its document's version kept, which a new date of the document changes
neither, and the dating pass that follows new content attests what that content says. Queuing it
here could run the recompute before that pass has written the section dates, and the pass only
moves a witness earlier, so a witness taken from the document's date too early would stay.

`set_content_date` locks the document row with `FOR NO KEY UPDATE`: it changes no key, so it need
not wait for evidence being copied onto the document, which holds a key share on it.

**A tied witness takes the name the recompute would take.** `attest_statement` locks the fact row
(`FOR NO KEY UPDATE`, so a typed row being linked to it does not hold it up), so two passes dating
the same statement take turns. On an earlier date it names the witness as the
caller says, as before. On the same date again it names it after the evidence row with the lowest
chunk id among the rows standing for that date, and keeps the caller's name only when no row stands
for it. It reads the evidence only on a tie: reading it on every earlier date would read all of a
statement's evidence each time its documents are dated from the newest back.

## Consequences

- A fact cited by tens of thousands of documents is not queued when one of them is re-dated, as long
  as another document proves its witness and the new date is not earlier.
- The proof check counts every date the document could have given a row, including the one its
  evidence's version kept. A row can be recomputed once more than needed; its witness does not
  change then.
- Known gap: an open statement whose evidence here kept no date of its own (no section date, and a
  version that recorded none) reads the document's own date. It is not queued, so it keeps the
  witness from before the new date until the next recompute of the fact, as it did before.
- `attest_statement` reads the fact's evidence rows only when the date ties, and holds the fact row
  for the length of the call.
- Two cases keep a name the recompute would not pick until the next recompute of the fact: a pass
  cut short before it attested the lower chunk's row, and a lower chunk's row that later took
  another date from its section.
- No migration. No model calls.
