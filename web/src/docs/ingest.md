# Ingest interfaces

Utopia pulls or receives documents through **sources**. Two source kinds speak JSON and are meant for integration: **Custom** (Utopia polls your service) and **API** (your service pushes to Utopia). Both share the same identity semantics: every item has a stable ID, and pushing or returning the same ID again **updates the same document in place** — the previous content is kept as a version, search re-indexes, and the knowledge graph re-extracts.

## Choosing between them

| | Custom (pull) | API (push) | Statements (push) |
|---|---|---|---|
| Who initiates | Utopia, on a schedule | Your service, any time | Your service, any time |
| Auth | Optional header you configure | Per-source Bearer token | Per-source Bearer token |
| What you send | Items with text | Documents with text | Statements already in the extraction contract; no model reads them |
| Fits | Feeds, exports, periodic snapshots | Event-driven systems, scripts, CI | Sensors, event buses, anything that already knows `{thing, relation, value, when}` |
| Deletion signal | `deleted` array in the response | `deleted: true` in a push | `deleted: true` in a push |

---

## RSS sources

RSS sources keep the existing `rss` source kind and can run in either mode:

- **Feed content only** (`content_mode: "feed"`) preserves compatibility. Utopia stores the feed body or summary and does not request the linked article.
- **Full article content for new items** (`content_mode: "full_new_items"`) is opt-in. The first successful sync records the current feed as a baseline and imports no documents. Later entries are discovered durably and hydrated in the background.

Full-content hydration prefers substantive feed-native HTML (`content:encoded`) and converts it to safe Markdown. If that is absent or too thin, Utopia fetches the first alternate HTTP(S) article link through a bounded SSRF-resistant client, applies readability extraction, and converts the result to Markdown. A failed linked fetch or summary-only entry stays retryable or terminal with a typed diagnostic; it is never marked as completed full content. The source bar shows labeled pending, queued, retrying, complete, and terminal counts; per-entry troubleshooting data remains internal.

Only newly observed entries after activation are eligible for hydration. Changing from feed mode to full mode, or changing the feed URL while full mode is active, starts a new baseline generation; changing back stops new hydration work but preserves the ledger history. Browser rendering, authenticated pages, cookies, paywall bypass, challenge solving, recursive links, assets, and transcription are not part of this path.

---

## Custom source — the pull interface

Create a **Custom** source and point it at any URL you control. On every sync (manual, interval, or cron) Utopia sends:

```
GET {endpoint}?since=2026-08-26T19:43:24Z
Authorization: <your configured header, if any>
```

- `since` is the last successful sync time (RFC 3339). It is **omitted on the first sync** — return everything then; afterwards you may return only what changed since that moment. Returning unchanged items again is harmless: they are skipped by content hash.
- If you configured an *Authorization header* on the source, it is sent verbatim in the `Authorization` header. It is stored server-side and never shown again in any API response.

Respond with JSON:

```json
{
  "items": [
    {
      "id": "note-42",
      "title": "Deployment runbook",
      "content": "# Runbook\nRestart the ingest worker before each release.",
      "doc_time": "2026-08-20T09:00:00Z",
      "mime": "text/markdown"
    }
  ],
  "deleted": ["note-17"]
}
```

Field reference:

| Field | Required | Meaning |
|---|---|---|
| `id` | yes | Stable identity within this source. Same `id` + new `content` → the document is updated in place. |
| `title` | no | Display name; the file extension is inferred from `mime` when missing. Defaults to `id`. |
| `content` | yes | Full text of the item (not a diff). |
| `doc_time` | no | RFC 3339. Becomes the document's time axis position — feed the real publish/effective time whenever you have it. |
| `mime` | no | `text/markdown` (default), `text/plain`, or `text/html`. |
| `deleted` | no | Array of `id`s your source has retired. Matching documents are **marked "Not in source"**, never auto-deleted — a person decides in the Library. Returning an item again clears the mark. |

Notes:

- Items missing from a response are **not** treated as deleted (the response may be incremental). Only the `deleted` array signals retirement.
- Endpoints on `localhost` are fetched directly, bypassing any system HTTP proxy.

---

## API source — the push interface

Create an **API** source; it gets its own push token (view or rotate it from the source's Token dialog). Then:

```
POST {your-utopia-base}/api/v1/sources/{source_id}/ingest
Authorization: Bearer utp_…
Content-Type: application/json
```

```json
{
  "filename": "runbook.md",
  "content": "# Runbook\nRestart the ingest worker before each release.",
  "doc_time": "2026-08-20T09:00:00Z",
  "external_id": "note-42"
}
```

| Field | Required | Meaning |
|---|---|---|
| `filename` | yes* | Display name; also the fallback identity when `external_id` is absent. *Optional on a tombstone that has `external_id`.* |
| `content` | yes* | Full text. *Optional when `deleted` is `true`.* |
| `doc_time` | no | RFC 3339; the document's position on the time axis. |
| `external_id` | no | Stable identity. Same identity + new content → update in place. Without it, `filename` is the identity. |
| `deleted` | no | `true` marks the identified document "Not in source" (tombstone). A later normal push of the same identity revives it. |

The response tells you what happened:

```json
{ "action": "created" }
```

`created` · `updated` · `moved` (same content, new name) · `unchanged` · `marked_missing` · `duplicate` (the base already holds this exact content as another document, named by `duplicate_of`, which may be a document in the trash; nothing was created or changed).

With `external_id`, the id is the identity: the same content under a new id never takes over a live id's document. To rename an id, tombstone the old one (`"deleted": true`), then push the new id with the same content; the new id takes over the document, with its history, and answers `moved`.

Example with curl:

```bash
curl -X POST "https://utopia.example.com/api/v1/sources/01a0…/ingest" \
  -H "Authorization: Bearer utp_…" \
  -H "Content-Type: application/json" \
  -d '{"filename":"runbook.md","content":"# Runbook v2 …","external_id":"note-42"}'
```

---

## Statements source — the structured push interface

Create a **Statements** source; it gets its own push token like an API source. Use it when your system already holds the statement and would otherwise have to write it out as prose for a model to read back. Nothing here calls a model: the body is stored as the document and read by the same parser that reads the extractor's reply, so a pushed statement is an open statement in every respect a document's is. It reaches the typed graph the same way, through alignment, never before.

```
POST {your-utopia-base}/api/v1/sources/{source_id}/statements
Authorization: Bearer utp_…
Content-Type: application/json
```

```json
{
  "external_id": "obs-000412",
  "doc_time": "2026-09-23T08:14:03Z",
  "e": [["cup-7", "cup", true], ["kitchen table", "table", true]],
  "s": [[null, "cup-7", "is on", "kitchen table", null, {}, "08:14:03", null]],
  "n": []
}
```

| Field | Required | Meaning |
|---|---|---|
| `external_id` | yes | Stable identity. Same identity + new content → update in place, with a version recorded. One observation, one identity: the same payload under a new identity is a second observation with its own `doc_time`, never a rename. |
| `doc_time` | no | RFC 3339; the observation's own time. Without it the item is undated. |
| `e` | yes | Things: `[name, kind word, named]`. `named` is `true` for a name, `false` for a description. |
| `s` | yes | Statements: `[quote, subject, phrase, object, value, qualifiers, when, ended]`. `quote` must be `null`; `subject` and `object` name things listed in `e`; give `object` or `value`, not both; `qualifiers` is an object keyed by your own role words; `when` / `ended` are time words as you would write them. |
| `n` | yes | Other names: `[entity name, other name, quote]`, `quote` null. May be empty. |
| `deleted` | no | `true` marks the identified item "Not in source". |

Any other key is refused with `422`, so a mistaken `predicate` or `class` field cannot pass as a typed fact: the contract has no slot for one. A `subject`, or the entity of an `n` row, that is not listed in `e` is refused the same way, rather than dropped later in silence. A body over 64 KiB or with more than 200 statements is refused too.

If every name your system pushes is already unique, such as `owner/repo:src/a.ts#parseDate`, set `{"names": "identity"}` in the source's config. A name from that source attaches to the entity with the same name (ignoring case, in the same class or none) and is created when there is none, whatever the surrounding text. It gets no name vector, so it queues no near-name pairs. A name that exists only under another class is created in this source's class, and still queues the type-drift review unless the two classes are declared disjoint.

The phrase aligner does not judge what a statements source pushes: no model is asked which property a pushed phrase means, and the phrase does not wait in the review queue. A pushed phrase that is exactly the key or label of a declared relation, with both ends inside its domain and range, is still bound without a model. Everything else stays an open statement. To have the aligner judge a source's phrases like a document's, put `"align_phrases": true` in the source's config, when you create the source or with an update (an update replaces the whole config, so send its other keys too, such as `names`). A statement that a document also says is judged either way. After the switch changes, the base's statements are sorted again in the background, and the aligner starts once that is done. For now, change the switch, or delete a statements source, only while nothing is pushed to the base and no alignment runs: a change during either can leave some statements sorted by the old switch.

Two things to know before wiring a system to it:

- **Send events, not state.** A row that *is* the current state of a system belongs on a mounted database, read at query time. Pushing it here copies state into the ledger and the two drift.
- **A new push under the same identity does not close the old statement.** The earlier one becomes stale and goes to review; deciding that an interval ended is done on the typed layer, by alignment and the temporal engine, not by the push. A typed fact is judged by the statements it was built from: while one of them is still stated, it does not go to review.

The response is the API push's: `{ "action": "created" }` · `updated` · `unchanged` · `marked_missing` · `duplicate` (with `duplicate_of`). It is never `moved`: the stored document carries its `external_id`, so two identities never share content.

### Closing what a source stopped stating

The stale statements a source leaves behind can be closed in batches by the system that pushes them:

```
POST {your-utopia-base}/api/v1/kbs/{kb_id}/sources/{source_id}/close-unconfirmed
Authorization: Bearer utp_pat_…
Content-Type: application/json

{ "limit": 1000 }
```

It closes up to `limit` (1–5000, default 1000) facts that are still open and that this source alone attested, in versions it has since replaced. Each one ends at the moment its last attesting version was replaced, to the second, the same way closing it on the Review page does: the old row stays in history. Facts with evidence from another source, Utopia's own name facts, and typed facts that follow an open statement are left alone; the typed facts are rebuilt closed by the recompute this queues. The credential is a write token (or session) of an editor of the base. The answer is `{ "closed": n, "skipped": n, "remaining": n }`: `skipped` counts facts that start after that moment and are left for a person, and `remaining` counts what a further call would close. Call it until `remaining` is `0`.

---

## Reading a pushed document back

An API or Statements source's document can be read back by the identity it was pushed under: its `external_id`, or for an API push without one, its `filename`. The identity goes in the query string, URL-encoded, so it may contain `/`.

```
GET {your-utopia-base}/api/v1/kbs/{kb_id}/sources/{source_id}/documents/by-external-id?external_id=note-42
Authorization: Bearer utp_pat_…
```

The credential is a personal access token (or a signed-in session) of someone who can view the base; a token limited to other bases gets `404`. The source's push token is **not** accepted here, so a leaked push token can only push.

```json
{
  "id": "0199…",
  "external_id": "note-42",
  "filename": "runbook.md",
  "mime": "text/plain",
  "sha256": "9f2c…",
  "size_bytes": 57,
  "status": "ready",
  "doc_time": "2026-08-20T09:00:00Z",
  "updated_at": "2026-08-20T09:00:04Z",
  "version": 2,
  "content": "# Runbook v2 …",
  "versions": [
    { "version": 1, "sha256": "41aa…", "size_bytes": 54, "ingested_at": "2026-08-19T10:00:00Z" },
    { "version": 2, "sha256": "9f2c…", "size_bytes": 57, "ingested_at": "2026-08-20T09:00:04Z" }
  ]
}
```

`content` is the current version's text; older versions are at `GET /api/v1/documents/{id}/content?version=N`. An identity marked "Not in source", a document in the trash or purged, and an identity this source never pushed are all `404`.

To read many identities at once, send up to 500 of them in one request:

```
POST {your-utopia-base}/api/v1/kbs/{kb_id}/sources/{source_id}/documents/by-external-ids
Authorization: Bearer utp_pat_…
Content-Type: application/json

{ "external_ids": ["note-42", "note-43", "note-44"] }
```

```json
{
  "documents": [
    { "external_id": "note-42", "id": "0199…", "sha256": "9f2c…", "version": 2,
      "updated_at": "2026-08-20T09:00:04Z", "content": "# Runbook v2 …" }
  ],
  "missing": ["note-43", "note-44"]
}
```

It takes the same credentials as the single read. Identities are trimmed of surrounding spaces, as in the single read. Each identity that is live under this source comes back once in `documents`, in the order first asked, with its current version's text; every other one (never pushed, marked "Not in source", in the trash or purged) is listed under `missing`. There is no `versions` list. More than 500 identities is `400`. When the documents asked for hold more than 32 MiB together, the request answers `413` with `"code": "batch_too_large"`; ask for fewer at once. A request that finds a single document is always answered, whatever its size. A source that is not an API or Statements source is `404` for the whole request. When too many reads by external id run at once, the request answers `503` with `Retry-After: 1`.

## Searching what you pushed

A service can search the base's chunks with the same personal access token. The push token is not accepted here either.

```
POST {your-utopia-base}/api/v1/kbs/{kb_id}/search
Authorization: Bearer utp_pat_…
Content-Type: application/json

{ "q": "harvest report", "top_k": 20, "offset": 0 }
```

`q` is required. `top_k` defaults to 10 and is capped at 50; `offset` defaults to 0. `as_of` (an RFC 3339 instant) reads the base as it was then; ranks are counted before `as_of` filters the hits. Any other field is a `422`.

To search one source, add its `source_id`; a source of another base is a `404`. To search part of what you pushed, add `external_id_prefix` as well, for example `"docs/"`: only documents whose `external_id` starts with it are searched, and `_` or `%` in it are plain characters. The prefix needs the `source_id` of an API or Statements source, otherwise it is a `422` (`prefix_needs_push_source`). For one exact `external_id`, read the document back as above. Both filters apply inside each channel before the hits are fused, so paging works the same with them as without.

```json
{
  "results": [
    {
      "id": "0199…", "document_id": "0199…", "seq": 3, "text": "…", "filename": "obs-000412.json",
      "source_id": "0199…", "external_id": "obs-000412",
      "score": 0.0328, "bm25_rank": 1, "vector_rank": 2
    }
  ],
  "offset": 0, "top_k": 20, "has_more": true, "vector_used": true
}
```

`external_id` is the identity you pushed the document under, so you can match a hit to your own record; it is `null` for documents that did not come from an API or Statements push. `score` orders hits within this one query and means nothing across queries. `bm25_rank` and `vector_rank` count from 1 and are `null` when the hit was not in that channel. `vector_used` is `false` when no embedding model answered and the hits are keyword-only.

Page by raising `offset` by `top_k` while `has_more` is `true`. Pages stop at a depth of 100: a request with `offset + top_k` above 100 is a `422` (`page_too_deep`), and the page that reaches 100 has `has_more: false`. Pages join without repeats only while the base does not change between requests.

## Reading an entity's neighbours

When a service needs only which entities are linked to some entities by one relation, it can ask for that alone instead of reading each entity's detail. It takes the same personal access token.

```
POST {your-utopia-base}/api/v1/kbs/{kb_id}/entities/neighbours
Authorization: Bearer utp_pat_…
Content-Type: application/json

{ "entity_ids": ["0199…a1", "0199…a2"], "predicate": "covers", "direction": "in" }
```

```json
{
  "neighbours": [
    { "entity_id": "0199…a1", "id": "0199…c7", "name": "adds an item" },
    { "entity_id": "0199…a1", "id": "0199…c8", "name": "adds two items" }
  ]
}
```

`entity_id` is the entity you asked about; `id` and `name` are the entity on the other side of the fact. `direction` is `"out"` for facts where the asked entity is the subject and `"in"` for facts where it is the object; a fact from an entity to itself is `"out"` only. `predicate` is matched against the `predicate_key` that `GET /api/v1/kbs/{kb_id}/entities/{entity_id}` shows for the fact: the relation's key, or the source's wording for a fact without a relation.

The rows are the other entities of exactly the facts the entity detail lists now with that `predicate_key` and `direction`: facts that were retracted are left out, facts whose validity has ended are kept, and a fact whose object is a value has no row. Each pair of `entity_id` and `id` is answered once, however many facts link the two. An entity with no such fact, or an id this base does not hold, has no rows; that is not a `404`. An empty `entity_ids` answers an empty list. More than 200 ids is `400` with `"code": "too_many_entity_ids"`; an id asked twice counts twice towards the 200 and is answered once.

---

## Shared semantics

- **Identity, not filenames.** Documents are tracked by `custom:{id}` / `api:{external_id}` / `statements:{external_id}` keys. Renames are recognized as moves; content changes update the same document.
- **Updates keep history.** Every content change records a version; earlier extracted knowledge keeps its provenance.
- **Deletion is a marker.** Tombstones set a "Not in source" flag; the Library shows a cleanup action, and a human confirms actual deletion.
- **`doc_time` drives the time axis.** Documents without it fall back to their ingestion time — real timestamps make the temporal graph meaningfully better.
