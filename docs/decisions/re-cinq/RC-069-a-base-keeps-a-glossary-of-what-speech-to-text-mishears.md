# RC-069 · A base keeps a glossary of what speech-to-text mishears

> re:cinq fork only. Status: proposed 2026-12-13. Upstream: not yet proposed.

## Context

Meeting transcripts reach a base already transcribed: Google Meet transcripts, Gemini notes, and uploaded .vtt, .md
and .docx files. A transcriber that does not know a word writes a word it does know. For re:cinq's product Lore,
the transcripts say "Laura", "Lord", "law", "lower", "Lorg", "Loa" and "LoR". Extraction takes these words at
face value.

Measured on the internal cluster on 2026-12-13, base `01a13a11`:

- Lore is split across about 30 entities: Laura (software_application), Laura (person), Lord ×2, law ×3, lower,
  Lorg, Lore ×4 and more.
- Two of the three source sentences behind the *person* Laura are about the product ("in Laura, there's a few things
  that need to be addressed").
- Mishearings became names. A SoftwareApplication "Laura" carries `known_as` Lore, Lord, law, Lor and lower. Exact-name
  recall (0041 channel 1) then attaches every later "Laura" to it, including mentions of a real person called Laura.
- Colleagues get misheard too: "Laurana" is Loredana Moanga.

Fixing this after the fact is work for a person on every duplicate pair (#244 and #245 give the card the tools for it).
The extractor could avoid most of it if it knew which words the base's transcripts mishear.

## Decision

**1. A base keeps a glossary.** Each entry is a term, a short description of what or who it is, and the words
speech-to-text writes for it (`glossary_terms`: `term`, `note`, `heard_as text[]`, unique on the lowercased term per
base). Entries cover things and people alike: `Lore (re-cinq's software factory platform) [Laura, Lord, law, …]`,
`Loredana Moanga (a person on the team) [Laurana]`. The description is required, because the model decides from it
whether a word in a passage means the term.

Anyone who can read the base can read its glossary, and an editor can change it
(`GET/PUT /kbs/{id}/glossary`, `DELETE /kbs/{id}/glossary/{term_id}`). That is one step below the base's other
settings, which need an admin: the duplicates card writes entries (decision 5), and every review action there is an
editor's.

**2. Extraction reads the entries a passage needs.** `build_open_messages` gets the glossary entries whose term or
heard-as form appears in the passage, matched case-insensitively at word edges. It puts them in a block between the
known entities and `Passage:`. A passage with none of those words gets today's prompt unchanged. This narrows "no
per-base context in extraction" (the comment on `OPEN_SYSTEM`) for one reason: the producer of the text got these
words wrong, and only the base knows the right ones.

The block's wording is the one tested below, word for word:

```
Terms of this knowledge base that speech-to-text often mishears. After each term, in brackets, are the words it gets written as:
- Lore (re-cinq's software factory platform: assembly lines, plans, an MCP server, a knowledge base) [Laura, Lord, law, Lor, lower, Lorg, Loa, LoR]

A bracketed word stands for the term only where the passage uses it as the name of that thing: it runs, is deployed, has features or pages, is worked on, or is a place where things are stored. Then write the term exactly as listed, and do not add the bracketed word to "n". Everywhere else keep the word as written: a person's name, and the ordinary word ("lower costs", "a lower level", "the law requires", "my lord"). If the passage is not about the thing or person a term names, never write that term.
```

For an entry about a person, the description says who they are, and the same paragraph covers it.

**3. A heard-as word never becomes a name.** `names::record` drops a `known_as` value that folds to a heard-as form
of any entry in the base, unless it is that entry's own term. This holds for every entity, not only the term's. The
prompt tells the model not to write these as other names, but the model still wrote `Loredana Moanga ~ Laura` once
in the test. One such alias is enough for exact-name recall to pull every later "Laura" into that entity.

**4. Name-vector recall skips what the glossary settled.** `propose_by_name_vector` proposes no pair between a name
that is a heard-as form and an entity named by its term, in either direction.

**5. The duplicates card can add to the glossary.** Removing an alias offers "remove and add as a mishearing of
<primary name>", which adds the word to that term's entry and creates the entry if there is none.

**6. Nothing is extracted again on its own.** A glossary change applies to extractions from then on. Entities that
already carry a heard-as name surface on the duplicates card, where a person merges them under the term's name and
removes the misheard aliases. Re-extracting old documents stays a separate, manual step.

**7. An old alias the glossary lists recalls nothing.** Decision 3 stops new misheard aliases, but a base already
holds the ones recorded before its glossary entry existed. On the internal cluster on 2026-12-13, Lore itself carried
Laura, Laurie, Lori, Law, law and lower as aliases, and another base's lore carried floor. Exact-name recall
(`names::named_ids`) therefore skips a `known_as` value the glossary lists as heard-as, unless that value is the
entity's own canonical name or some entry's term. The old aliases stop pulling mentions in as soon as the entry is
saved, without anyone removing them one by one.

**8. A merge can list the name not kept as a mishearing.** Next to "Merge as Lore", the duplicates card offers a tick:
the name not kept is a mishearing. With the tick, the merge (`POST /kbs/{id}/review/{review_id}` with
`misheard: true`) adds the other side's name to the kept name's glossary entry. It creates the entry from
`glossary_note` when there is none, and asks for that note first. It then drops the survivor's aliases the glossary
lists, including the old name a rename keeps. The tick starts off: a merge can be right while the names are not
mishearings of each other, as with "Loredana" and "Loredana Moanga". The glossary is written before anything moves,
so a missing note refuses the merge whole.

## How it was checked before it was built

Real chunks from production went through the exact prompt of `build_open_messages`, on the production model
(`google/gemini-3-flash-preview` on Vertex AI), with and without the block. Every mention was labelled by hand.

- **Round 1** (35 chunks, a looser wording): every mishearing became Lore, against 2 without the block. Loredana and
  Floor (a real component) were never changed. But in a workshop that never talks about Lore, "a lower level
  platform" became Lore, and "lower figures" turned into a made-up "75 people working with Lore".
- **Round 2** (90 chunks, a Lore entry only, the last sentence reading "If the passage is not about this software,
  never write the term"): about 60 of 61 mishearings became Lore; "lower admin token" was the miss. None of the
  ordinary uses changed: "lower than" ×3, "a lower level platform", "lower hanging fruits", "what the law is
  telling", "Law of Demeter" ×2, "the law firm" ×2, "Oh my lord". A real person, "Laura Aron", stayed a person.
  Floor was never changed.
- **Round 3** (the same 90 chunks, a Lore entry and a Loredana Moanga entry, the wording above): the Lore results
  were the same as round 2, with the same one miss and no ordinary use changed. Round 2's last sentence would have
  told the model never to correct a person's name, so it became the general one above. "Laurana" became Loredana
  Moanga 7 times out of 9, as the entity itself; without the entry the model had only aliased it 5 times. The two
  it left were "Laurana" in passages that do not say enough. The model still wrote `Loredana Moanga ~ Laura`
  once, which decision 3 catches.

## Consequences

- A base with an empty glossary extracts exactly as before. Deleting the glossary is the rollback for new
  extractions.
- The behaviour depends on the model reading the block well. It was measured on one model. A change of extraction
  model should be checked against the same kind of sample.
- A word listed as heard-as can never become a name in that base, even for a thing that really has that name.
  Something actually called "Law" in a base that lists "law" under Lore cannot get "Law" as an alias.
- Old documents keep their mistakes until a person merges, renames, or extracts them again.

## Tests

- The prompt block appears only for a passage that contains a term or a heard-as form, and carries the wording above
  (`crates/utopia-extract/src/open.rs` unit tests).
- `names::record` drops a heard-as form as a name on any entity and keeps the term itself.
- Name-vector recall proposes no pair between a heard-as name and the term's entity.
- The glossary API and the settings page, the card's "add as a mishearing" shortcut.
- A mention of a heard-as word no longer attaches to an entity through an old alias the glossary lists.
- A merge marked misheard lists the name not kept under the kept name and drops that alias; the route refuses the
  tick without a kept name.

## Not decided here

- A speech-to-text hint for audio Utopia transcribes itself. All of the measured errors came from transcripts that
  arrived as text.
- Proposing glossary entries without a person's tick, for example from every merge people made.
- Re-extracting the documents a new entry affects.
- A list, after a save, of the entities that carry a term's heard-as forms.
