//! A name is a fact about an entity (0041 decision 1).
//!
//! Each name of an entity — its primary name, short name, former name, and spelling in another script — is a value fact on the built-in attribute
//! `known_as`: `object_value = {"value": name}`, with `object_id` empty.
//! It has a source (evidence quote), two clocks, can have a validity period (renaming), can be retracted, and when merging it moves along
//! with other facts, and moves back when the merge is retracted. **It is a value, not a node**: the canvas only draws edges that carry
//! an `object_id`.
//!
//! When reading, two things must be kept apart; this module provides two SQL fragments:
//! - Recall: `has_name_in` — whether this entity has any of these names (including former names: on the world axis a name that has ended
//!   is still recognized in old documents, so only the record axis `invalidated_at` is checked);
//! - Listing facts: `not_a_name` — in the entity panel, review cards, degree counts, and rules, a name does not count
//!   as a "fact": it cannot pass as evidence, and it cannot inflate the count.

use crate::glossary::is_misheard_alias;
use crate::graph::{add_evidence, insert_value_fact, move_evidence, Validity};
use crate::resolution::{fold_markdown_markers, normalize_name};
use sqlx::PgPool;
use std::collections::HashMap;
use utopia_core::models::{NameEvidence, NameExample, NameView};
use utopia_core::AppResult;
use uuid::Uuid;

/// Key of the built-in attribute. Same approach as `is_a`: `builtin = TRUE`, not seeded at store creation, created the first time it is needed
pub const KNOWN_AS: &str = "known_as";

/// Gets (or creates) this store's `known_as` attribute.
pub async fn ensure_known_as(pool: &PgPool, kb_id: Uuid) -> AppResult<Uuid> {
    if let Some((id,)) =
        sqlx::query_as::<_, (Uuid,)>("SELECT id FROM relation_types WHERE kb_id = $1 AND key = $2")
            .bind(kb_id)
            .bind(KNOWN_AS)
            .fetch_optional(pool)
            .await?
    {
        return Ok(id);
    }
    sqlx::query(
        "INSERT INTO relation_types (id, kb_id, key, label, kind, datatype, temporal, builtin, description)
         VALUES ($1, $2, $3, 'known as', 'attribute', 'text', 'state', TRUE, $4)
         ON CONFLICT (kb_id, key) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(kb_id)
    .bind(KNOWN_AS)
    .bind(
        "A name a text uses for this entity. Each name is a fact with its source and both clocks; \
         a name is a value and never becomes a node.",
    )
    .execute(pool)
    .await?;
    // An ON CONFLICT hit means it was created concurrently; fetch that row
    let (id,): (Uuid,) =
        sqlx::query_as("SELECT id FROM relation_types WHERE kb_id = $1 AND key = $2")
            .bind(kb_id)
            .bind(KNOWN_AS)
            .fetch_one(pool)
            .await?;
    Ok(id)
}

/// Source of a name: which chunk, and the quote. Names with no source (written by a person in the UI, or backfilled by migration) pass None
#[derive(Debug, Clone, Copy)]
pub struct NameSource<'a> {
    pub chunk_id: Uuid,
    pub quote: &'a str,
}

/// Records that "this passage calls this entity by this name". Returns the id of the name fact; returns None if the name is empty.
///
/// The same entity with the same name has only one row (`insert_value_fact` deduplicates by subject, predicate, and value),
/// mentioning it again only adds one more piece of evidence and moves the evidence date earlier.
pub async fn record(
    pool: &PgPool,
    kb_id: Uuid,
    entity_id: Uuid,
    name: &str,
    source: Option<NameSource<'_>>,
    attested_at: Option<chrono::DateTime<chrono::Utc>>,
) -> AppResult<Option<Uuid>> {
    let name = normalize_name(name);
    let name = fold_markdown_markers(&name);
    if name.is_empty() {
        return Ok(None);
    }
    if is_misheard_alias(pool, kb_id, entity_id, name).await? {
        return Ok(None);
    }
    let attr = ensure_known_as(pool, kb_id).await?;
    let (fact_id, _) = insert_value_fact(
        pool,
        kb_id,
        entity_id,
        Some(attr),
        &serde_json::json!({ "value": name }),
        Validity {
            attested_at,
            ..Default::default()
        },
        1.0,
    )
    .await?;
    if let Some(s) = source {
        add_evidence(pool, fact_id, s.chunk_id, Some(s.quote), Some(KNOWN_AS)).await?;
    }
    Ok(Some(fact_id))
}

/// [`record`] for a name a re-push carried over unchanged from chunk `from`, its previous version (RC-046): the name's evidence row there
/// moves onto the new chunk instead of a second row being written beside it. Without a row on `from` it is [`record`]
pub async fn record_carried(
    pool: &PgPool,
    kb_id: Uuid,
    entity_id: Uuid,
    name: &str,
    source: NameSource<'_>,
    from: Uuid,
    attested_at: Option<chrono::DateTime<chrono::Utc>>,
) -> AppResult<Option<Uuid>> {
    let Some(fact_id) = record(pool, kb_id, entity_id, name, None, attested_at).await? else {
        return Ok(None);
    };
    move_evidence(
        pool,
        fact_id,
        from,
        source.chunk_id,
        Some(source.quote),
        Some(KNOWN_AS),
    )
    .await
    .inspect_err(|error| {
        // The name fact is written; only its evidence row stays on the previous chunk, as with a failed `add_evidence` in `record`
        tracing::warn!(%fact_id, %from, chunk = %source.chunk_id, %error, "the evidence of a carried-over name did not move");
    })?;
    Ok(Some(fact_id))
}

/// [`record_carried`] for every name a re-push carried over, in one statement (RC-047): `(entity, name)` pairs whose name fact is live and
/// has an evidence row on chunk `from`. Those rows move onto `to`, witness included, and the name facts are not written again. A name fact
/// another transaction holds right now is skipped (`SKIP LOCKED`), and so is one `attested_at` would move earlier, which only [`record`] does. Returns the entities whose name moved; the caller records the rest one
/// at a time with [`record_carried`], as before.
pub async fn carry_sources(
    pool: &PgPool,
    kb_id: Uuid,
    from: Uuid,
    to: Uuid,
    names: &[(Uuid, &str)],
    attested_at: Option<chrono::DateTime<chrono::Utc>>,
) -> AppResult<std::collections::HashSet<Uuid>> {
    let (entities, values): (Vec<Uuid>, Vec<String>) = names
        .iter()
        .map(|(entity, name)| {
            let name = normalize_name(name);
            (*entity, fold_markdown_markers(&name).to_string())
        })
        .filter(|(_, name)| !name.is_empty())
        .unzip();
    if entities.is_empty() {
        return Ok(Default::default());
    }
    let moved: Vec<Uuid> = sqlx::query_scalar(&format!(
        "WITH wanted AS (
             SELECT * FROM unnest($2::uuid[], $3::text[]) AS w(entity_id, name)
         ), named AS (
             SELECT f.id, f.subject_id FROM facts f
               JOIN wanted w ON w.entity_id = f.subject_id
               JOIN relation_types r ON r.id = f.predicate_id
              WHERE f.kb_id = $1 AND r.kb_id = $1 AND r.builtin AND r.key = '{KNOWN_AS}'
                AND f.invalidated_at IS NULL AND f.object_value IS NOT NULL
                AND f.object_value = jsonb_build_object('value', w.name)
                AND ($6::timestamptz IS NULL OR f.attested_from <= $6)
              ORDER BY f.id
                FOR SHARE OF f SKIP LOCKED
         ), old AS (
             DELETE FROM fact_evidence fe USING named
              WHERE fe.fact_id = named.id AND fe.chunk_id = $4
             RETURNING fe.*
         ), moved AS (
             INSERT INTO fact_evidence (fact_id, chunk_id, quote, proposed_predicate, document_id, doc_version,
                                        quote_start, quote_end, attested_at, attested_by)
             SELECT o.fact_id, $5, o.quote, o.proposed_predicate, c.document_id, c.doc_version,
                    o.quote_start, o.quote_end, o.attested_at, o.attested_by
               FROM old o JOIN chunks c ON c.id = $5
             ON CONFLICT (fact_id, chunk_id) DO UPDATE
                   SET attested_by = CASE WHEN fact_evidence.attested_at IS NULL THEN EXCLUDED.attested_by
                                          ELSE fact_evidence.attested_by END,
                       attested_at = COALESCE(fact_evidence.attested_at, EXCLUDED.attested_at)
         )
         SELECT DISTINCT n.subject_id FROM named n JOIN old o ON o.fact_id = n.id"
    ))
    .bind(kb_id)
    .bind(&entities)
    .bind(&values)
    .bind(from)
    .bind(to)
    .bind(attested_at)
    .fetch_all(pool)
    .await?;
    Ok(moved.into_iter().collect())
}

/// For recall: entity `{entity}` has a current name fact, with the store id in parameter `${kb}`,
/// and the lowercase value in parameter `${names}` (text[]).
///
/// Record axis only: names that ended on the world axis (former names) are still recalled — documents from before a rename still use it.
///
/// **Written as an uncorrelated subquery, filtered by store, and carrying the index's predicate** (`facts_value_text_idx` is
/// `(kb_id, lower(value)) WHERE invalidated_at IS NULL AND object_value IS NOT NULL`).
/// A correlated subquery `nf.subject_id = e.id` does not carry the store, so the planner cannot use this index, and every recall would have to
/// scan the facts of every store in the whole table
pub fn has_name_in(entity: &str, kb: usize, names: usize) -> String {
    format!("{entity}.id IN ({})", named_ids(kb, names))
}

/// The subquery for [`has_name_in`] itself: the ids of entities that have one of these names
///
/// **The value lookup runs first inside an `OFFSET 0` fence.** The planner cannot see the expression statistics of the partial index
/// `facts_value_text_idx`, so it estimates any value at 0.5% of the store's rows, and instead picks the
/// `known_as` predicate index, reading every name fact in this store and then filtering by value (in production, 71,665 buffers, versus 23 for looking up by value first).
/// The fence stops the planner from merging the value filter into the following predicate join.
///
/// A value the base's glossary lists as misheard (RC-069) is not a name here, unless it is the entity's own canonical name or some glossary term.
pub fn named_ids(kb: usize, names: usize) -> String {
    format!(
        "SELECT v.subject_id FROM (
                    SELECT nf.subject_id, nf.predicate_id, lower(nf.object_value->>'value') AS name FROM facts nf
                     WHERE nf.kb_id = ${kb} AND nf.invalidated_at IS NULL
                       AND nf.object_value IS NOT NULL
                       AND lower(nf.object_value->>'value') = ANY(${names})
                    OFFSET 0) v
                   JOIN relation_types nr ON nr.id = v.predicate_id
                  WHERE nr.kb_id = ${kb} AND nr.builtin AND nr.key = '{KNOWN_AS}'
                    AND NOT (EXISTS (SELECT 1 FROM glossary_terms g, unnest(g.heard_as) h
                                      WHERE g.kb_id = ${kb} AND lower(h) = v.name)
                             AND NOT EXISTS (SELECT 1 FROM glossary_terms g
                                              WHERE g.kb_id = ${kb} AND lower(g.term) = v.name)
                             AND NOT EXISTS (SELECT 1 FROM entities se
                                              WHERE se.id = v.subject_id AND lower(se.canonical_name) = v.name))"
    )
}

/// For recall: the canonical name of entity `{entity}` (if not merged) or a current name fact is one of the lowercase
/// names in parameter `${names}`.
///
/// Canonical names and aliases are written as one id set, each going through its own index (`entities_kb_name_idx`,
/// `facts_value_text_idx`). Written as `lower(canonical_name) = ANY(..) OR {has_name_in}`, one side is a subquery, so the planner can only scan
/// every entity in the store.
pub fn has_name_or_alias_in(entity: &str, kb: usize, names: usize) -> String {
    format!(
        "{entity}.id IN (SELECT x.id FROM entities x
                       WHERE x.kb_id = ${kb} AND lower(x.canonical_name) = ANY(${names})
                         AND x.merged_into IS NULL
                      UNION ALL {})",
        named_ids(kb, names)
    )
}

/// For substring lookup: the ids of entities with a current name fact matching the pattern in `${pattern}`, the store id in `${kb}`.
///
/// Bound to the store and the name predicate, so it reads this store's name facts (`facts_live_predicate_idx`) and not every fact.
/// `lower() LIKE lower()` rather than `ILIKE`, the same fold as the canonical-name half, whose trigram index only matches that form.
pub fn names_like_ids(kb: usize, pattern: usize) -> String {
    format!(
        "SELECT nf.subject_id FROM facts nf
                    JOIN relation_types nr ON nr.id = nf.predicate_id
                   WHERE nf.kb_id = ${kb} AND nr.kb_id = ${kb} AND nr.builtin AND nr.key = '{KNOWN_AS}'
                     AND nf.invalidated_at IS NULL AND nf.object_value IS NOT NULL
                     AND lower(nf.object_value->>'value') LIKE lower(${pattern})"
    )
}

/// For listing facts: fact `{fact}` is not a name fact.
pub fn not_a_name(fact: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM relation_types nr
                      WHERE nr.id = {fact}.predicate_id AND nr.builtin AND nr.key = '{KNOWN_AS}')"
    )
}

/// How many evidence rows of one name an entity's name column reads for its `document_ids` (RC-038).
///
/// A name fact gathers one evidence row per chunk that mentions it: a source file's name in a mirrored repository has tens of
/// thousands, and `document_id` is not in the evidence key, so listing every document read each row from the table. The name column
/// lists the documents of its first rows in key order (`chunk_id`), so the same evidence always gives the same list; a row without a
/// document is one of them and adds none. `evidence_count` still counts every row, from the key alone, once per name, and
/// `document_ids_partial` says when it is above this number.
pub const NAME_EVIDENCE_READ: i64 = 32;

/// An entity's name column: the primary name first, the rest in the order first recorded. `as_of` replays to the names the store had recorded at that time.
/// Each name lists the documents of at most [`NAME_EVIDENCE_READ`] of its evidence rows and counts all of them.
pub async fn for_entity(
    pool: &PgPool,
    kb_id: Uuid,
    entity_id: Uuid,
    as_of: Option<chrono::DateTime<chrono::Utc>>,
) -> AppResult<Vec<NameView>> {
    Ok(sqlx::query_as(&format!(
        "SELECT f.id AS fact_id, f.object_value->>'value' AS name,
                lower(f.object_value->>'value') = lower(e.canonical_name) AS canonical,
                f.recorded_at, f.valid_from, f.valid_from_precision, f.valid_to, f.valid_to_precision,
                ARRAY(SELECT DISTINCT read.document_id
                        FROM (SELECT fe.document_id FROM fact_evidence fe
                               WHERE fe.fact_id = f.id
                               ORDER BY fe.chunk_id
                               LIMIT {NAME_EVIDENCE_READ}) read
                       WHERE read.document_id IS NOT NULL
                       ORDER BY read.document_id) AS document_ids,
                evidence.n AS evidence_count,
                evidence.n > {NAME_EVIDENCE_READ} AS document_ids_partial
           FROM facts f
           JOIN relation_types r ON r.id = f.predicate_id
           JOIN entities e ON e.id = $2
           CROSS JOIN LATERAL (SELECT count(*) AS n FROM fact_evidence fe
                                WHERE fe.fact_id = f.id) evidence
          WHERE f.kb_id = $1 AND r.builtin AND r.key = '{KNOWN_AS}'
            AND {owner} = $2 AND {held}
          ORDER BY canonical DESC, f.recorded_at",
        owner = crate::record_axis::owner_at("f", "subject_id", as_of.map(|_| 3), false),
        held = crate::record_axis::facts_held_at("f", as_of.map(|_| 3)),
    ))
    .bind(kb_id)
    .bind(entity_id)
    .bind(as_of)
    .fetch_all(pool)
    .await?)
}

/// An alias just read from the source text that another entity already uses: send this pair to adjudication (step one of 0041 decision 5).
///
/// **Only queues, does not merge.** Two entities with the same name may be one thing split in two (a "Haitan 1" that came first,
/// and a document that came later saying "short name Haitan 1"), or they may really be two things. The judgment belongs to the arbiter and the governance gate.
/// Without queuing, the document that arrives later records the name on a new entity, so two entities are both called "Haitan 1" with nothing
/// pairing them — the insertion order decides the outcome once again.
///
/// Paired only when a type side is empty or both sides match: same names with declared different types are the business of the same-name path.
///
/// **Pairs already judged "not the same" are not queued again.** Each time the same short name appears in a chunk, it reaches here once;
/// if a pair a person (or the arbiter) kept apart were re-queued every time, the split decision would be as good as not remembered.
/// Returns the number of pairs queued
pub async fn pair_shared_name(
    pool: &PgPool,
    kb_id: Uuid,
    entity_id: Uuid,
    name: &str,
) -> AppResult<usize> {
    let name = normalize_name(name);
    let others: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT DISTINCT e.id
           FROM entities e
           JOIN entities me ON me.id = $2
           JOIN facts nf ON nf.subject_id = e.id AND nf.kb_id = $1
                        AND nf.invalidated_at IS NULL AND nf.object_value IS NOT NULL
           JOIN relation_types nr ON nr.id = nf.predicate_id AND nr.builtin AND nr.key = $4
          WHERE e.kb_id = $1 AND e.merged_into IS NULL AND e.id <> $2
            AND lower(nf.object_value->>'value') = lower($3)
            AND (e.type_id IS NULL OR me.type_id IS NULL OR e.type_id = me.type_id)
            AND NOT EXISTS (
                SELECT 1 FROM resolution_reviews rr
                 WHERE rr.kb_id = $1 AND rr.status = 'kept'
                   AND least(rr.left_id, rr.right_id) = least(e.id, $2)
                   AND greatest(rr.left_id, rr.right_id) = greatest(e.id, $2))
          LIMIT 4",
    )
    .bind(kb_id)
    .bind(entity_id)
    .bind(&name)
    .bind(KNOWN_AS)
    .fetch_all(pool)
    .await?;
    for (other,) in &others {
        crate::resolution::create_review(
            pool,
            kb_id,
            entity_id,
            *other,
            0.0,
            &format!("shared_name|{name}"),
            crate::resolution::ReviewStage::Adjudicating,
        )
        .await?;
    }
    Ok(others.len())
}

/// Two names that differ beyond case and punctuation (RC-070 decision 4): `Node.js` and `nodejs` do not.
pub fn names_differ_beyond_punctuation(a: &str, b: &str) -> bool {
    fn letters_and_digits(name: &str) -> impl Iterator<Item = char> + '_ {
        name.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
    }
    !letters_and_digits(a).eq(letters_and_digits(b))
}

/// Both names carry numbers, and the numbers differ: recall does not pair them.
///
/// Names that are close and differ only by one number are almost never the same thing: `migration 394` and `migration 395`,
/// `#440` and `#441`, `海洋探测器1号` and `2号`. Name vectors cannot tell them apart — two names differing by one number
/// have cosine above 0.9 under any embedding model — and containment cannot either (`migration 39` is a substring of
/// `migration 395`). On a documentation store of engineering documents, this kind of candidate judged 1,663 pairs, merged only 3, and took
/// forty percent of the queue (#1104).
///
/// **Blocks only when both sides have numbers.** A candidate with no number on one side is still proposed as usual: `沧海` and `沧海分布式推理平台 2.0`
/// are a short name paired with its full name, exactly the containment case that should be caught.
///
/// Compares the sorted digit strings; leading zeros do not count (`0106` is `106`), and full-width digits count as half-width. Chinese numerals
/// are not recognized: the "一" in `一号` and the "一" in `一个` cannot be told apart here, so it is better to propose as usual.
pub fn numbers_differ(a: &str, b: &str) -> bool {
    let (a, b) = (digit_runs(a), digit_runs(b));
    !a.is_empty() && !b.is_empty() && a != b
}

fn digit_runs(name: &str) -> Vec<String> {
    let mut runs: Vec<String> = Vec::new();
    let mut open = false;
    for c in name.chars() {
        let digit = match c {
            '0'..='9' => Some(c),
            '\u{FF10}'..='\u{FF19}' => char::from_u32(c as u32 - 0xFEE0),
            _ => None,
        };
        match digit {
            Some(d) if open => runs.last_mut().expect("an open run").push(d),
            Some(d) => {
                runs.push(d.to_string());
                open = true;
            }
            None => open = false,
        }
    }
    for run in &mut runs {
        let trimmed = run.trim_start_matches('0');
        *run = if trimmed.is_empty() {
            "0".into()
        } else {
            trimmed.into()
        };
    }
    runs.sort();
    runs
}

/// Latin word characters. Ranges are listed one by one: under a UTF-8 locale, Postgres's `\w` and `[[:alnum:]]` count Han characters as letters too.
const LATIN_WORD: &[(char, char)] = &[
    ('0', '9'),
    ('A', 'Z'),
    ('_', '_'),
    ('a', 'z'),
    ('\u{C0}', '\u{D6}'),
    // Combining mark, used for the decomposed spelling of `é`
    ('\u{300}', '\u{36F}'),
    ('\u{D8}', '\u{F6}'),
    ('\u{F8}', '\u{24F}'),
    ('\u{1E00}', '\u{1EFF}'),
];

/// Whether a character belongs to a Latin word; Han characters do not, their words have no separator
pub fn is_latin_word(c: char) -> bool {
    LATIN_WORD.iter().any(|&(lo, hi)| (lo..=hi).contains(&c))
}

/// RC-070: whether `other` equals the last whole segments of an identity name, a GitHub blob URL read as `owner/repo:path`.
pub fn identity_name_ends_with(identity: &str, other: &str) -> bool {
    let identity = name_segments(identity);
    let other = name_segments(other);
    !other.is_empty() && other.len() < identity.len() && identity.ends_with(&other)
}

/// RC-070: the lowercased tails of an identity name that [`identity_name_ends_with`] accepts, for an exact name lookup.
pub fn identity_name_ends(identity: &str) -> Vec<String> {
    let lowered = identity.to_lowercase();
    let readable = github_blob_as_repo_path(&lowered).unwrap_or(lowered);
    let tails = readable
        .match_indices(['/', ':', '#'])
        .map(|(at, separator)| readable[at + separator.len()..].to_owned());
    let last_segment = readable
        .rsplit_once('#')
        .map(|(_, tail)| format!("#{tail}"));
    let mut ends: Vec<String> = tails
        .chain(last_segment)
        .filter(|end| identity_name_ends_with(identity, end))
        .collect();
    ends.sort();
    ends.dedup();
    ends
}

fn name_segments(name: &str) -> Vec<String> {
    let lowered = name.to_lowercase();
    let readable = github_blob_as_repo_path(&lowered).unwrap_or(lowered);
    readable
        .split(['/', ':', '#'])
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .collect()
}

fn github_blob_as_repo_path(name: &str) -> Option<String> {
    let rest = name
        .strip_prefix("https://github.com/")
        .or_else(|| name.strip_prefix("http://github.com/"))?;
    let parts: Vec<&str> = rest.splitn(5, '/').collect();
    let [owner, repo, "blob", _sha, path] = parts[..] else {
        return None;
    };
    Some(format!("{owner}/{repo}:{}", path.split('#').next()?))
}

/// When `shorter` is inside `longer`, and it starts or ends with a Latin character, that side must not touch a Latin word character (#1104).
/// `token` is not inside `service_token`, `holmes` is inside `sherlock holmes`; no rule for Han character edges.
pub fn contains_at_word_edges(longer: &str, shorter: &str) -> bool {
    // Consistent with SQL: an empty name is inside any name
    let (Some(first), Some(last)) = (shorter.chars().next(), shorter.chars().last()) else {
        return true;
    };
    // Not `match_indices`: one hit may overlap a previous hit that failed the boundary check
    longer.char_indices().any(|(at, _)| {
        if !longer[at..].starts_with(shorter) {
            return false;
        }
        let before = longer[..at].chars().next_back();
        let after = longer[at + shorter.len()..].chars().next();
        let joins_before = is_latin_word(first) && before.is_some_and(is_latin_word);
        let joins_after = is_latin_word(last) && after.is_some_and(is_latin_word);
        !(joins_before || joins_after)
    })
}

fn word_class() -> String {
    LATIN_WORD
        .iter()
        .map(|&(lo, hi)| {
            if lo == hi {
                lo.to_string()
            } else {
                format!("{lo}-{hi}")
            }
        })
        .collect()
}

/// The same rule, written as a Postgres regex for `name`.
pub fn word_edges_pattern(name: &str) -> String {
    let (Some(first), Some(last)) = (name.chars().next(), name.chars().last()) else {
        return String::new();
    };
    let class = word_class();
    let mut p = String::new();
    if is_latin_word(first) {
        p.push_str(&format!("(^|[^{class}])"));
    }
    for c in name.chars() {
        if r"\.^$|?*+()[]{}".contains(c) {
            p.push('\\');
        }
        p.push(c);
    }
    if is_latin_word(last) {
        p.push_str(&format!("($|[^{class}])"));
    }
    p
}

/// The same rule, written as SQL, for names in a column. `expr` must be trusted SQL.
pub(crate) fn word_edges_sql(expr: &str) -> String {
    let class = word_class();
    format!(
        r"(CASE WHEN {expr} ~ '^[{class}]' THEN '(^|[^{class}])' ELSE '' END
          || regexp_replace({expr}, '([\\.^$|?*+()[\]{{}}])', '\\\1', 'g')
          || CASE WHEN {expr} ~ '[{class}]$' THEN '($|[^{class}])' ELSE '' END)"
    )
}

/// Current names other than the primary name, in the order first recorded. For the "also known as" line given to the arbiter and review cards.
/// The KB join lets the existing (kb_id, subject_id) indexes serve the lookup.
pub async fn other_names(pool: &PgPool, entity_id: Uuid) -> AppResult<Vec<String>> {
    let names: Vec<(String,)> = sqlx::query_as(
        "SELECT v FROM (
           SELECT DISTINCT ON (lower(f.object_value->>'value'))
                  f.object_value->>'value' AS v, f.recorded_at
             FROM entities e
             JOIN facts f ON f.subject_id = e.id AND f.kb_id = e.kb_id
             JOIN relation_types r ON r.id = f.predicate_id
            WHERE e.id = $1 AND r.builtin AND r.key = $2
              AND f.invalidated_at IS NULL
              AND lower(f.object_value->>'value') <> lower(e.canonical_name)
            ORDER BY lower(f.object_value->>'value'), f.recorded_at
         ) n ORDER BY n.recorded_at",
    )
    .bind(entity_id)
    .bind(KNOWN_AS)
    .fetch_all(pool)
    .await?;
    Ok(names.into_iter().map(|(name,)| name).collect())
}

/// Every current name of each entity, primary first and then in the order first recorded, each with one piece of
/// evidence. A quote that is only the bare name is replaced by the chunk line holding it, cut to its sentence when
/// the line is long.
pub(crate) async fn name_examples_many(
    pool: &PgPool,
    entity_ids: &[Uuid],
) -> AppResult<HashMap<Uuid, Vec<NameExample>>> {
    if entity_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<NameExampleRow> = sqlx::query_as(
        "SELECT n.entity_id, n.fact_id, n.name, n.is_primary,
                CASE WHEN lower(btrim(ev.quote)) <> lower(n.name) THEN ev.quote END AS quote,
                c.text AS chunk_text,
                d.filename, d.id AS document_id, ev.chunk_id
           FROM (
             SELECT DISTINCT ON (f.subject_id, lower(f.object_value->>'value'))
                    f.subject_id AS entity_id, f.id AS fact_id, f.object_value->>'value' AS name,
                    lower(f.object_value->>'value') = lower(e.canonical_name) AS is_primary,
                    f.recorded_at
               FROM entities e
               JOIN facts f ON f.subject_id = e.id AND f.kb_id = e.kb_id
               JOIN relation_types r ON r.id = f.predicate_id
              WHERE e.id = ANY($1) AND r.builtin AND r.key = $2
                AND f.invalidated_at IS NULL
              ORDER BY f.subject_id, lower(f.object_value->>'value'), f.recorded_at
           ) n
           LEFT JOIN LATERAL (
             SELECT fe.quote, fe.chunk_id
               FROM fact_evidence fe
              WHERE fe.fact_id = n.fact_id
              ORDER BY (lower(btrim(coalesce(fe.quote, ''))) NOT IN ('', lower(n.name))) DESC, fe.chunk_id
              LIMIT 1
           ) ev ON true
           LEFT JOIN chunks c ON c.id = ev.chunk_id
           LEFT JOIN documents d ON d.id = c.document_id
          ORDER BY n.entity_id, n.is_primary DESC, n.recorded_at",
    )
    .bind(entity_ids)
    .bind(KNOWN_AS)
    .fetch_all(pool)
    .await?;
    let mut examples: HashMap<Uuid, Vec<NameExample>> = HashMap::new();
    for row in rows {
        let example = row.evidence();
        examples
            .entry(row.entity_id)
            .or_default()
            .push(NameExample {
                fact_id: row.fact_id,
                name: row.name,
                primary: row.is_primary,
                example,
            });
    }
    Ok(examples)
}

/// One source sentence per fact: the evidence quote, else the span its offsets mark, else the chunk line naming the
/// subject.
pub async fn source_examples_for_facts(
    pool: &PgPool,
    fact_ids: &[Uuid],
) -> AppResult<HashMap<Uuid, NameEvidence>> {
    if fact_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<SourceExampleRow> = sqlx::query_as(
        "SELECT f.id AS fact_id, e.canonical_name, ev.chunk_id, c.text AS chunk_text, d.filename,
                d.id AS document_id,
                CASE WHEN btrim(coalesce(ev.quote, '')) <> '' THEN ev.quote
                     WHEN ev.quote_start IS NOT NULL AND ev.quote_end IS NOT NULL
                       THEN substr(c.text, ev.quote_start + 1, ev.quote_end - ev.quote_start)
                END AS quote
           FROM facts f
           JOIN entities e ON e.id = f.subject_id
           CROSS JOIN LATERAL (
             SELECT fe.quote, fe.quote_start, fe.quote_end, fe.chunk_id
               FROM fact_evidence fe
              WHERE fe.fact_id = f.id
              ORDER BY (btrim(coalesce(fe.quote, '')) <> '') DESC,
                       (fe.quote_start IS NOT NULL AND fe.quote_end IS NOT NULL) DESC, fe.chunk_id
              LIMIT 1
           ) ev
           JOIN chunks c ON c.id = ev.chunk_id
           JOIN documents d ON d.id = c.document_id
          WHERE f.id = ANY($1)",
    )
    .bind(fact_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let quote = row
                .quote
                .unwrap_or_else(|| name_context(&row.chunk_text, &row.canonical_name));
            let evidence = NameEvidence {
                quote,
                filename: row.filename,
                document_id: row.document_id,
                chunk_id: row.chunk_id,
            };
            (row.fact_id, evidence)
        })
        .collect())
}

#[derive(sqlx::FromRow)]
struct SourceExampleRow {
    fact_id: Uuid,
    canonical_name: String,
    quote: Option<String>,
    chunk_text: String,
    filename: String,
    document_id: Uuid,
    chunk_id: Uuid,
}

#[derive(sqlx::FromRow)]
struct NameExampleRow {
    entity_id: Uuid,
    fact_id: Uuid,
    name: String,
    is_primary: bool,
    quote: Option<String>,
    chunk_text: Option<String>,
    filename: Option<String>,
    document_id: Option<Uuid>,
    chunk_id: Option<Uuid>,
}

impl NameExampleRow {
    fn evidence(&self) -> Option<NameEvidence> {
        let quote = match (&self.quote, &self.chunk_text) {
            (Some(quote), _) => quote.clone(),
            (None, Some(text)) => name_context(text, &self.name),
            (None, None) => return None,
        };
        Some(NameEvidence {
            quote,
            filename: self.filename.clone()?,
            document_id: self.document_id?,
            chunk_id: self.chunk_id?,
        })
    }
}

const LONG_LINE_CHARS: usize = 300;

/// Splits after '.', '!' or '?' followed by whitespace; slices stay on char boundaries.
fn sentences(line: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut chars = line.char_indices().peekable();
    while let Some((index, mark)) = chars.next() {
        let ends_sentence = matches!(mark, '.' | '!' | '?')
            && chars.peek().is_some_and(|(_, next)| next.is_whitespace());
        if ends_sentence {
            parts.push(&line[start..index + mark.len_utf8()]);
            start = index + mark.len_utf8();
        }
    }
    parts.push(&line[start..]);
    parts
}

fn name_context(text: &str, name: &str) -> String {
    let needle = name.to_lowercase();
    match text
        .lines()
        .find(|line| line.to_lowercase().contains(&needle))
    {
        Some(line) if line.chars().count() > LONG_LINE_CHARS => sentences(line)
            .into_iter()
            .find(|sentence| sentence.to_lowercase().contains(&needle))
            .unwrap_or(line)
            .trim()
            .to_string(),
        Some(line) => line.trim().to_string(),
        None => text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(200)
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        contains_at_word_edges, identity_name_ends_with, name_context, numbers_differ,
        word_edges_pattern, word_edges_sql,
    };

    /// (longer, shorter, whether it contains), shared by Rust and both SQL forms
    const WORD_EDGES: &[(&str, &str, bool)] = &[
        ("service_token", "token", false),
        ("install_scheduled_task.ps1", "task", false),
        ("areascorecard", "area", false),
        ("pumpkin soup", "pump", false),
        ("sherlock holmes", "holmes", true),
        ("mr. holmes", "holmes", true),
        ("install_scheduled_task.ps1", "install_scheduled_task", true),
        ("api/main.py", "main.py", true),
        ("café royal", "café", true),
        ("cafés", "café", false),
        ("zürich ag", "rich", false),
        ("issue#440", "#440", true),
        ("a.b+c (x) d", "b+c (x)", true),
        ("axb", "a.b", false),
        ("星云科技上海研究院", "上海研究院", true),
        ("nebula上海研究院", "上海研究院", true),
        ("openai中国", "openai", true),
        ("tokens token", "token", true),
        ("cafe\u{301}s", "cafe\u{301}", false),
        ("anything", "", true),
        ("x1.1.1", "1.1", true),
        (r"x [a]{2}\b|c? y", r"[a]{2}\b|c?", true),
    ];

    #[test]
    fn the_rust_rule_contains_a_latin_name_only_at_word_edges() {
        for &(longer, shorter, want) in WORD_EDGES {
            assert_eq!(
                contains_at_word_edges(longer, shorter),
                want,
                "{shorter} in {longer}"
            );
        }
    }

    #[tokio::test]
    async fn the_sql_rule_agrees_with_the_rust_rule() -> anyhow::Result<()> {
        let Some(url) = crate::test_db::url() else {
            return Ok(());
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        let sql = format!("SELECT $1 ~ $2, $1 ~ {}", word_edges_sql("$3"));
        for &(longer, shorter, want) in WORD_EDGES {
            let (by_pattern, by_sql): (bool, bool) = sqlx::query_as(&sql)
                .bind(longer)
                .bind(word_edges_pattern(shorter))
                .bind(shorter)
                .fetch_one(&pool)
                .await?;
            assert_eq!((by_pattern, by_sql), (want, want), "{shorter} in {longer}");
        }
        Ok(())
    }

    #[test]
    fn names_with_different_numbers_are_not_a_pair() {
        for (a, b) in [
            ("migration 394", "migration 395"),
            ("#440", "#441"),
            ("海洋探测器1号", "海洋探测器2号"),
            ("api/main.py:84-142", "api/main.py:145-169"),
            ("migration 39", "migration 395"),
            ("v1.2", "v1.3"),
        ] {
            assert!(numbers_differ(a, b), "{a} / {b}");
        }
    }

    #[test]
    fn the_same_numbers_or_none_on_one_side_still_pair() {
        for (a, b) in [
            ("海洋探测器1号", "海探1"),
            ("沧海", "沧海分布式推理平台 2.0"),
            ("migration 0106", "migration 106"),
            ("Ｑ３ ２０２４", "2024 Q3"),
            ("sección 01010101", "Sección 01010101 (Distrito Nacional)"),
            ("Sherlock Holmes", "Mr. Holmes"),
        ] {
            assert!(!numbers_differ(a, b), "{a} / {b}");
        }
    }

    #[test]
    fn an_identity_name_ends_with_a_name_by_whole_segments() {
        const LORE_PG: &str = "re-cinq/lore:libs/shared/src/outbound/db/pg-pool.ts";
        const BLOB: &str = "https://github.com/re-cinq/lore/blob/85d151c9b39efa0f8d701a659638284daa6c946/apps/lore-api/src/app/http-server.ts";
        let rows: [(&str, &str, bool); 15] = [
            ("re-cinq/Otto:specs/x/spec.md#s:fr-105", "FR-105", true),
            ("re-cinq/lore/commit/85d151c9b39efa0f8d701a659638284daa6c946", "85d151c9b39efa0f8d701a659638284daa6c946", true),
            ("re-cinq/Otto/pull/1119", "#1119", true),
            ("re-cinq/lore:apps/web/a.test.ts::returns 401 without a token", "returns 401 without a token", true),
            (LORE_PG, "pg-pool.ts", true),
            (LORE_PG, "db/pg-pool.ts", true),
            (LORE_PG, "libs/shared/src/outbound/db/pg-pool.ts", true),
            ("https://github.com/re-cinq/lore/blob/85d151c9b39efa0f8d701a659638284daa6c946/apps/lore-api/src/app/http-server.ts#L12-L20", "re-cinq/lore:apps/lore-api/src/app/http-server.ts", false),
            (BLOB, "app/http-server.ts", true),
            ("re-cinq/lore:apps/mcp-server/src/transport/api/api-types.ts", "types.ts", false),
            ("re-cinq/lore:scripts/dev/ports.ts", "ports", false),
            ("re-cinq/lore:runbooks/station-consolidation-cutover.md", "lore", false),
            ("re-cinq/lore:a/b.ts", "re-cinq/lore:a/b.ts", false),
            ("re-cinq/lore:a/b.ts", "", false),
            ("re-cinq/lore:a/b.ts", "/", false),
        ];
        for (identity, other, want) in rows {
            assert_eq!(
                identity_name_ends_with(identity, other),
                want,
                "{identity} / {other}"
            );
        }
    }

    #[test]
    fn a_transcript_name_quotes_only_its_own_line() {
        let chunk = "49:32 Sprecher 7\nSo maybe Danil,\n49:35 Sprecher 7\nWe can do this together and provide a list that you can add to Lord and after it.\n49:45 Sprecher 1";
        assert_eq!(
            name_context(chunk, "Lord"),
            "We can do this together and provide a list that you can add to Lord and after it."
        );
    }

    #[test]
    fn a_long_line_quotes_the_sentence_holding_the_name() {
        let filler = "**Ludwig Pfann:** Yep, maybe, maybe regarding the carried over one so. ";
        let target = "Laura does provide some measurements out-of-the-box that we can use for our dashboard.";
        let line = format!("{}{} {}", filler.repeat(5), target, filler.repeat(3));
        assert_eq!(name_context(&line, "Laura"), target);
    }
}
