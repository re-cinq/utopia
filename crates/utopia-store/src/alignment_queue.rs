//! Alignment queue (the "Alignment" tier of #725): signatures and category words that the aligner's two votes disagree on, or cannot settle, wait here for a person to decide.
//!
//! Both kinds of entry share this tier: a phrase signature (phrase × the classes at both ends, a few example sentences, what each vote chose) needs a person to decide
//! the attribute and direction, or "none"; a category word (the word, its spellings, example names, both votes) needs a person to decide its class or "none". Once decided, the answer is written back
//! to `phrase_bindings` / `type_bindings` with `decided_by = 'person'`, and the agent does not change it afterwards; once a phrase is decided,
//! the typed graph is recomputed with the new binding; once a category word is decided, the entities under it change class and phrase signatures follow.
//!
//! Cards are assembled from the ledger: this only reads the two binding tables and the category-word signatures, and does not call a model.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;
use std::collections::HashMap;
use utopia_core::models::NameEvidence;
use utopia_core::AppResult;
use uuid::Uuid;

/// An example statement of a card and the sentence it was read from, when a live statement still stands under the card's signature.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AlignmentExample {
    pub statement: String,
    pub source: Option<NameEvidence>,
}

/// An example name of a kind-word card and the sentence it was read from, when the entity has one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KindWordExample {
    pub name: String,
    pub source: Option<NameEvidence>,
}

/// The signature a card stands for, kept beside the item so live statements can be looked up for the listed page.
struct SignatureKey {
    phrase: String,
    subject_type_id: Option<Uuid>,
    object_type_id: Option<Uuid>,
    object_is_value: bool,
}

#[derive(sqlx::FromRow)]
struct LiveExampleRow {
    position: i32,
    fact_id: Uuid,
    statement: String,
}

fn stored_examples(statements: Vec<String>) -> Vec<AlignmentExample> {
    statements
        .into_iter()
        .map(|statement| AlignmentExample {
            statement,
            source: None,
        })
        .collect()
}

/// One queue entry: a phrase signature or a category word.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AlignmentItem {
    Phrase {
        id: Uuid,
        phrase: String,
        subject_class: Option<String>,
        object_class: Option<String>,
        object_is_value: bool,
        statement_count: i32,
        /// Example sentence recorded at judgment time ("subject —phrase→ object")
        examples: Vec<AlignmentExample>,
        /// What each vote chose: `{"first": {...} | null, "second": {...} | null}`
        votes: Option<serde_json::Value>,
        decided_at: DateTime<Utc>,
        /// Signatures that are bound but never marked which end holds at a moment (#966): bound by a person, or the aligner asked and the two votes did not agree on the same
        /// value. The attribute and direction bound now are pre-selected by the UI, waiting only for a person to fill in the marks. For undecided entries both
        /// are None
        bound_to: Option<String>,
        direction: Option<String>,
    },
    KindWord {
        kind_word: String,
        words: Vec<String>,
        examples: Vec<KindWordExample>,
        phrases: Vec<String>,
        entity_count: i64,
        votes: Option<serde_json::Value>,
        decided_at: DateTime<Utc>,
    },
    /// An implication rule proposed by the aligner (0044 decision 3, slice 5): which attribute this shape implies, and how its object is read
    Rule {
        id: Uuid,
        trigger: String,
        phrase: String,
        subject_class: Option<String>,
        object_class: Option<String>,
        object_is_value: bool,
        property: String,
        property_label: String,
        reading: Option<String>,
        statement_count: i32,
        examples: Vec<AlignmentExample>,
        votes: Option<serde_json::Value>,
        decided_at: DateTime<Utc>,
    },
}

#[derive(sqlx::FromRow)]
struct RuleRow {
    id: Uuid,
    trigger: String,
    phrase: String,
    subject_class: Option<String>,
    object_class: Option<String>,
    subject_type_id: Option<Uuid>,
    object_type_id: Option<Uuid>,
    object_is_value: bool,
    property: String,
    property_label: String,
    reading: Option<String>,
    statement_count: i32,
    examples: Vec<String>,
    votes: Option<serde_json::Value>,
    decided_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct PhraseRow {
    id: Uuid,
    phrase: String,
    subject_class: Option<String>,
    object_class: Option<String>,
    subject_type_id: Option<Uuid>,
    object_type_id: Option<Uuid>,
    object_is_value: bool,
    statement_count: i32,
    examples: Vec<String>,
    votes: Option<serde_json::Value>,
    decided_at: DateTime<Utc>,
    bound_to: Option<String>,
    direction: Option<String>,
}

/// Phrase signatures awaiting a person's decision: those where the two votes disagree, plus those bound to a state attribute that never marked which end holds at a moment (#966), including those bound by a person
/// (the agent does not change a person's judgment), and those the aligner asked about where the two votes did not agree on the same value (asked once, 0053 revision). Not listed
/// here, statements under them that only state a moment never count. Entries the agent bound earlier that have not been asked about yet are not listed: the aligner
/// asks them first in the next round
pub(crate) const WAITING_PHRASE: &str = "(b.status = 'undecided'
       OR (b.status = 'bound' AND b.marks IS NULL
           AND (b.decided_by = 'person' OR b.marks_asked_at IS NOT NULL)
           AND EXISTS (SELECT 1 FROM relation_types rt
                        WHERE rt.id = b.relation_type_id AND rt.temporal = 'state')))";

#[derive(sqlx::FromRow)]
struct KindWordRow {
    kind_word: String,
    words: Vec<String>,
    votes: Option<serde_json::Value>,
    decided_at: DateTime<Utc>,
}

/// Entries awaiting a person's decision, oldest first, both kinds mixed.
pub async fn list(
    pool: &PgPool,
    kb_id: Uuid,
    limit: i64,
    offset: i64,
) -> AppResult<Vec<AlignmentItem>> {
    let phrases: Vec<PhraseRow> = sqlx::query_as(&format!(
        "SELECT b.id, b.phrase, st.key AS subject_class, ot.key AS object_class,
                b.subject_type_id, b.object_type_id, b.object_is_value, b.statement_count, b.examples, b.votes, b.decided_at,
                CASE WHEN b.status = 'bound' THEN p.key END AS bound_to,
                CASE WHEN b.status = 'bound' THEN b.direction END AS direction
           FROM phrase_bindings b
      LEFT JOIN entity_types st ON st.id = b.subject_type_id
      LEFT JOIN entity_types ot ON ot.id = b.object_type_id
      LEFT JOIN relation_types p ON p.id = b.relation_type_id
          WHERE b.kb_id = $1 AND {WAITING_PHRASE}"
    ))
    .bind(kb_id)
    .fetch_all(pool)
    .await?;
    let rules: Vec<RuleRow> = sqlx::query_as(
        "SELECT r.id, r.trigger, r.phrase, st.key AS subject_class, ot.key AS object_class,
                r.subject_type_id, r.object_type_id, r.object_is_value, p.key AS property, p.label AS property_label, r.reading,
                r.statement_count, r.examples, r.votes, r.decided_at
           FROM implication_rules r
           JOIN relation_types p ON p.id = r.conclude_property_id
      LEFT JOIN entity_types st ON st.id = r.subject_type_id
      LEFT JOIN entity_types ot ON ot.id = r.object_type_id
          WHERE r.kb_id = $1 AND r.status = 'proposed'",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?;
    let words: Vec<KindWordRow> = sqlx::query_as(
        "SELECT kind_word, words, votes, decided_at
           FROM type_bindings WHERE kb_id = $1 AND status = 'undecided'",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?;
    // Example names and phrases for a category word come from the signatures (counted from live entities), matched by word
    let sigs = if words.is_empty() {
        Vec::new()
    } else {
        crate::type_bindings::signatures(pool, kb_id).await?
    };
    let example_ids: HashMap<String, Vec<Uuid>> = sigs
        .iter()
        .map(|sig| (sig.kind_word.clone(), sig.example_ids.clone()))
        .collect();
    let mut items: Vec<(DateTime<Utc>, AlignmentItem, Option<SignatureKey>)> = phrases
        .into_iter()
        .map(|r| {
            let key = SignatureKey {
                phrase: r.phrase.clone(),
                subject_type_id: r.subject_type_id,
                object_type_id: r.object_type_id,
                object_is_value: r.object_is_value,
            };
            (
                r.decided_at,
                AlignmentItem::Phrase {
                    id: r.id,
                    phrase: r.phrase,
                    subject_class: r.subject_class,
                    object_class: r.object_class,
                    object_is_value: r.object_is_value,
                    statement_count: r.statement_count,
                    examples: stored_examples(r.examples),
                    votes: r.votes,
                    decided_at: r.decided_at,
                    bound_to: r.bound_to,
                    direction: r.direction,
                },
                Some(key),
            )
        })
        .collect();
    for w in words {
        let sig = sigs.iter().find(|s| s.kind_word == w.kind_word);
        items.push((
            w.decided_at,
            AlignmentItem::KindWord {
                kind_word: w.kind_word,
                words: w.words,
                examples: sig
                    .map(|s| {
                        s.examples
                            .iter()
                            .map(|name| KindWordExample {
                                name: name.clone(),
                                source: None,
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                phrases: sig.map(|s| s.phrases.clone()).unwrap_or_default(),
                entity_count: sig.map(|s| s.count).unwrap_or(0),
                votes: w.votes,
                decided_at: w.decided_at,
            },
            None,
        ));
    }
    for r in rules {
        let key = (r.trigger != "kind_word").then(|| SignatureKey {
            phrase: r.phrase.clone(),
            subject_type_id: r.subject_type_id,
            object_type_id: r.object_type_id,
            object_is_value: r.object_is_value,
        });
        items.push((
            r.decided_at,
            AlignmentItem::Rule {
                id: r.id,
                trigger: r.trigger,
                phrase: r.phrase,
                subject_class: r.subject_class,
                object_class: r.object_class,
                object_is_value: r.object_is_value,
                property: r.property,
                property_label: r.property_label,
                reading: r.reading,
                statement_count: r.statement_count,
                examples: stored_examples(r.examples),
                votes: r.votes,
                decided_at: r.decided_at,
            },
            key,
        ));
    }
    items.sort_by_key(|(at, _, _)| *at);
    let mut page: Vec<(AlignmentItem, Option<SignatureKey>)> = items
        .into_iter()
        .map(|(_, item, key)| (item, key))
        .skip(usize::try_from(offset).unwrap_or(0))
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
        .collect();
    attach_live_examples(pool, kb_id, &mut page).await?;
    attach_kind_word_sources(pool, kb_id, &mut page, &example_ids).await?;
    Ok(page.into_iter().map(|(item, _)| item).collect())
}

/// Give each example name of the listed kind-word cards the sentence its entity was read from: the entity's own name example, else its first live statement's evidence.
async fn attach_kind_word_sources(
    pool: &PgPool,
    kb_id: Uuid,
    page: &mut [(AlignmentItem, Option<SignatureKey>)],
    example_ids: &HashMap<String, Vec<Uuid>>,
) -> AppResult<()> {
    let entity_ids: Vec<Uuid> = page
        .iter()
        .filter_map(|(item, _)| match item {
            AlignmentItem::KindWord { kind_word, .. } => example_ids.get(kind_word),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    if entity_ids.is_empty() {
        return Ok(());
    }
    let name_examples = crate::names::name_examples_many(pool, &entity_ids).await?;
    let facts: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT ON (f.subject_id) f.subject_id, f.id FROM facts f
          WHERE f.kb_id = $1 AND f.subject_id = ANY($2) AND f.invalidated_at IS NULL
            AND EXISTS (SELECT 1 FROM fact_evidence fe WHERE fe.fact_id = f.id)
          ORDER BY f.subject_id, f.recorded_at, f.id",
    )
    .bind(kb_id)
    .bind(&entity_ids)
    .fetch_all(pool)
    .await?;
    let fact_ids: Vec<Uuid> = facts.iter().map(|(_, fact_id)| *fact_id).collect();
    let fact_sources = crate::names::source_examples_for_facts(pool, &fact_ids).await?;
    let sources: HashMap<Uuid, NameEvidence> = facts
        .into_iter()
        .filter_map(|(entity_id, fact_id)| {
            fact_sources
                .get(&fact_id)
                .map(|source| (entity_id, source.clone()))
        })
        .collect();
    for (item, _) in page.iter_mut() {
        let AlignmentItem::KindWord {
            kind_word,
            examples,
            ..
        } = item
        else {
            continue;
        };
        let ids = example_ids.get(kind_word).map(Vec::as_slice).unwrap_or(&[]);
        for (example, entity_id) in examples.iter_mut().zip(ids) {
            example.source = name_examples
                .get(entity_id)
                .and_then(|names| names.iter().find_map(|name| name.example.clone()))
                .or_else(|| sources.get(entity_id).cloned());
        }
    }
    Ok(())
}

/// Replace the stored example strings of phrase cards with up to three live statements under the card's signature, each with the sentence it was read from.
async fn attach_live_examples(
    pool: &PgPool,
    kb_id: Uuid,
    page: &mut [(AlignmentItem, Option<SignatureKey>)],
) -> AppResult<()> {
    let keyed: Vec<(usize, &SignatureKey)> = page
        .iter()
        .enumerate()
        .filter_map(|(position, (_, key))| key.as_ref().map(|key| (position, key)))
        .collect();
    if keyed.is_empty() {
        return Ok(());
    }
    let positions: Vec<i32> = keyed.iter().map(|(position, _)| *position as i32).collect();
    let phrases: Vec<String> = keyed.iter().map(|(_, key)| key.phrase.clone()).collect();
    let subject_types: Vec<Option<Uuid>> =
        keyed.iter().map(|(_, key)| key.subject_type_id).collect();
    let object_types: Vec<Option<Uuid>> = keyed.iter().map(|(_, key)| key.object_type_id).collect();
    let are_values: Vec<bool> = keyed.iter().map(|(_, key)| key.object_is_value).collect();
    let rows: Vec<LiveExampleRow> = sqlx::query_as(&format!(
        "SELECT position, id AS fact_id,
                subject_name || ' —' || phrase || '→ ' || object_name AS statement
           FROM (
            SELECT t.position, f.id, f.phrase, f.recorded_at,
                   se.canonical_name AS subject_name,
                   coalesce(oe.canonical_name, f.object_value ->> 'value', '') AS object_name,
                   row_number() OVER (
                     PARTITION BY t.position ORDER BY f.recorded_at, f.id
                   ) AS rank
              FROM unnest($2::int[], $3::text[], $4::uuid[], $5::uuid[], $6::bool[])
                     AS t(position, phrase, subject_type_id, object_type_id, object_is_value)
              JOIN facts f ON {phrase} = t.phrase
              JOIN entities se ON se.id = f.subject_id
         LEFT JOIN entities oe ON oe.id = f.object_id
             WHERE f.kb_id = $1 AND f.layer = 'open' AND f.invalidated_at IS NULL
               AND f.phrase IS NOT NULL
               AND se.type_id IS NOT DISTINCT FROM t.subject_type_id
               AND (f.object_id IS NULL) = t.object_is_value
               AND (f.object_id IS NULL OR oe.type_id IS NOT DISTINCT FROM t.object_type_id)
          ) ranked
          WHERE rank <= 3
          ORDER BY position, recorded_at, id",
        phrase = crate::phrase_bindings::phrase_sql("f.phrase"),
    ))
    .bind(kb_id)
    .bind(&positions)
    .bind(&phrases)
    .bind(&subject_types)
    .bind(&object_types)
    .bind(&are_values)
    .fetch_all(pool)
    .await?;
    let fact_ids: Vec<Uuid> = rows.iter().map(|row| row.fact_id).collect();
    let mut sources: HashMap<Uuid, NameEvidence> =
        crate::names::source_examples_for_facts(pool, &fact_ids).await?;
    let mut live: HashMap<usize, Vec<AlignmentExample>> = HashMap::new();
    for row in rows {
        live.entry(row.position as usize)
            .or_default()
            .push(AlignmentExample {
                statement: row.statement,
                source: sources.remove(&row.fact_id),
            });
    }
    for (position, examples) in live {
        match &mut page[position].0 {
            AlignmentItem::Phrase { examples: slot, .. }
            | AlignmentItem::Rule { examples: slot, .. } => *slot = examples,
            AlignmentItem::KindWord { .. } => {}
        }
    }
    Ok(())
}

/// Number of entries awaiting a person's decision, and since when the oldest one has been waiting.
pub async fn waiting(pool: &PgPool, kb_id: Uuid) -> AppResult<(i64, Option<DateTime<Utc>>)> {
    Ok(sqlx::query_as(&format!(
        "SELECT count(*), min(decided_at) FROM (
            SELECT b.decided_at FROM phrase_bindings b WHERE b.kb_id = $1 AND {WAITING_PHRASE}
            UNION ALL
            SELECT decided_at FROM type_bindings WHERE kb_id = $1 AND status = 'undecided'
            UNION ALL
            SELECT decided_at FROM implication_rules WHERE kb_id = $1 AND status = 'proposed'
         ) q"
    ))
    .bind(kb_id)
    .fetch_one(pool)
    .await?)
}
