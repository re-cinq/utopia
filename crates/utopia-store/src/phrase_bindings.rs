//! Ledger side of binding relation phrases to properties by signature (the second slice of 0044 decision 3, see 0066).
//!
//! Open-statement relations are the document's own phrases (`facts.phrase`), and they do not choose a property. This module does three things: it counts
//! the signatures present in a library (phrase × subject class × object class or "value"), each with a few example sentences; it records what each signature was judged to be
//! (the binding) and which ones have gone stale; and it gives the next slice (materialization) a table of "signature → property, direction". The judgment
//! itself -- asking the model, and binding only when two votes agree -- lives in `phrase_alignment` on the server; this module knows nothing about the model.
//!
//! Phrases are normalized the same way as category words: whitespace collapsed to one space, trimmed at both ends, lowercased; [`normalize`] and [`PHRASE_SQL`]
//! must say the same thing.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::collections::HashMap;
use utopia_core::{AppError, AppResult};
use uuid::Uuid;

/// SQL-side normalization, matching [`normalize`]. `$col` is replaced with a column name by the caller.
const PHRASE_SQL: &str = "lower(btrim(regexp_replace($col, '\\s+', ' ', 'g')))";

pub(crate) fn phrase_sql(col: &str) -> String {
    PHRASE_SQL.replace("$col", col)
}

/// Normalize one phrase: collapse whitespace to one space, trim both ends, lowercase. "Acquired " and "acquired" are one phrase.
pub fn normalize(phrase: &str) -> String {
    phrase
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// One signature: everything the model is shown when judging which property it should bind to.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PhraseSignature {
    /// The normalized phrase
    pub phrase: String,
    /// The subject's class (empty while the category word is not yet bound to a class)
    pub subject_type_id: Option<Uuid>,
    pub subject_type_key: Option<String>,
    /// The object's class; empty when the object is a literal value, in which case `object_is_value` is true
    pub object_type_id: Option<Uuid>,
    pub object_type_key: Option<String>,
    pub object_is_value: bool,
    /// The number of live open statements under this signature
    pub count: i64,
    /// Examples: at most 3 "subject —phrase→ object" entries, each with its own quote
    pub examples: Vec<String>,
    pub quotes: Vec<String>,
    /// Statement identities in the same order as the live examples and quotes.
    pub example_statement_ids: Vec<Uuid>,
}

/// The statement behind [`signatures`], `$1` = the library.
pub(crate) fn signatures_sql() -> String {
    signatures_sql_for(false)
}

/// The statement behind [`signatures_to_judge`] on a base that has a structured source, `$1` = the library.
/// It reads `judged_statements`, so the base's marks have to be complete (`judged_statements::aligner_waits`).
pub(crate) fn judged_signatures_sql() -> String {
    signatures_sql_for(true)
}

/// `judged_only` = false: every live open statement counts. True: a statement counts into `count` and gives an
/// example only when the aligner judges it; a group without such a statement has a `count` of 0 and shows the
/// statements it has. `statements` is the group's whole size either way.
fn signatures_sql_for(judged_only: bool) -> String {
    // Counting and ranking read only the narrow columns of every live statement (a sort of the whole set, no per-statement lookup);
    // the group's total comes from a window over the same partition. Only the (at most three) examples of each group go back to
    // `facts`, the two entities and the evidence by key. A statement can have several pieces of evidence: pick one stable reference
    // per example, preferring evidence with a full position. The evidence used to be looked up for every live statement, 5.3
    // million index lookups on the largest base, although only the three examples of a group are shown (RC-023).
    //
    // Which statements the aligner judges is not worked out here (RC-056). Read off the evidence it is a pass over every
    // evidence row of the base, which ran into a ten-minute timeout on the largest one. It is recorded when the evidence
    // is written (`judged_statements`, migration 9030), and joined here by the statement's key, within the base.
    let (judged, judged_join) = if judged_only {
        (
            "(j.fact_id IS NOT NULL)",
            "LEFT JOIN judged_statements j ON j.kb_id = $1 AND j.fact_id = f.id",
        )
    } else {
        ("true", "")
    };
    format!(
        "WITH live AS (
             SELECT f.id, {phrase} AS phrase,
                    s.type_id AS subject_type_id, o.type_id AS object_type_id,
                    (f.object_id IS NULL) AS object_is_value,
                    f.recorded_at, {judged} AS judged
             FROM facts f
             JOIN entities s ON s.id = f.subject_id
             LEFT JOIN entities o ON o.id = f.object_id
             {judged_join}
             WHERE f.kb_id = $1 AND f.layer = 'open' AND f.invalidated_at IS NULL
               AND f.phrase IS NOT NULL AND btrim(f.phrase) <> ''
         ),
         ranked AS (
             SELECT l.id, l.phrase, l.subject_type_id, l.object_type_id, l.object_is_value, l.judged,
                    row_number() OVER w AS rn,
                    count(*) FILTER (WHERE l.judged)
                        OVER (PARTITION BY l.phrase, l.subject_type_id, l.object_type_id, l.object_is_value) AS total,
                    count(*) OVER (PARTITION BY l.phrase, l.subject_type_id, l.object_type_id, l.object_is_value) AS statements
             FROM live l
             -- judged statements first, so the three examples are judged ones wherever the group has them
             WINDOW w AS (PARTITION BY l.phrase, l.subject_type_id, l.object_type_id, l.object_is_value
                          ORDER BY l.judged DESC, l.recorded_at, l.id)
         ),
         examples AS (
             SELECT r.phrase, r.subject_type_id, r.object_type_id, r.object_is_value, r.total, r.statements, r.rn, r.id,
                    s.canonical_name AS subject_name,
                    coalesce(o.canonical_name, f.object_value #>> '{{value}}', '') AS object_name,
                    f.phrase AS spelling, fe.chunk_id, fe.quote_start, fe.quote_end,
                    (r.judged OR r.total = 0) AS shown
             FROM ranked r
             JOIN facts f ON f.id = r.id
             JOIN entities s ON s.id = f.subject_id
             LEFT JOIN entities o ON o.id = f.object_id
             -- keyed by the ranked row, so the lookup can only run for the rows the filter kept
             LEFT JOIN LATERAL (
                 SELECT chunk_id, quote_start, quote_end FROM fact_evidence
                 WHERE fact_id = r.id
                 ORDER BY (quote_start IS NULL OR quote_end IS NULL), chunk_id
                 LIMIT 1
             ) fe ON true
             WHERE r.rn <= 3
         ),
         grouped AS (
             SELECT e.phrase, e.subject_type_id, e.object_type_id, e.object_is_value, max(e.total) AS count,
                    max(e.statements) AS statements,
                    array_agg(e.subject_name || ' —' || e.spelling || '→ ' || e.object_name ORDER BY e.rn)
                        FILTER (WHERE e.shown) AS examples,
                    array_agg(coalesce(substr(c.text, e.quote_start + 1, e.quote_end - e.quote_start), '') ORDER BY e.rn)
                        FILTER (WHERE e.shown) AS quotes,
                    array_agg(e.id ORDER BY e.rn) FILTER (WHERE e.shown) AS example_statement_ids
             FROM examples e
             LEFT JOIN chunks c ON c.id = e.chunk_id
             GROUP BY e.phrase, e.subject_type_id, e.object_type_id, e.object_is_value
         )
         SELECT g.phrase, g.subject_type_id, st.key AS subject_type_key,
                g.object_type_id, ot.key AS object_type_key, g.object_is_value, g.count, g.statements,
                coalesce(g.examples, '{{}}') AS examples, coalesce(g.quotes, '{{}}') AS quotes,
                coalesce(g.example_statement_ids, '{{}}'::uuid[]) AS example_statement_ids
         FROM grouped g
         LEFT JOIN entity_types st ON st.id = g.subject_type_id
         LEFT JOIN entity_types ot ON ot.id = g.object_type_id
         -- Signatures with the same count and phrase but different classes at the ends also need a fixed order: alignment sends the model batches in this order
         ORDER BY g.count DESC, g.phrase, g.subject_type_id, g.object_type_id, g.object_is_value",
        phrase = phrase_sql("f.phrase")
    )
}

/// Every distinct signature in the library: live open statements, grouped by phrase, the classes at both ends, and whether the object is a literal value.
/// When adopting an existing property this is read inside its own transaction (it does not take another connection), so it accepts any executor
pub async fn signatures<'e>(
    pool: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    kb_id: Uuid,
) -> AppResult<Vec<PhraseSignature>> {
    let sql = signatures_sql();
    Ok(sqlx::query_as(&sql).bind(kb_id).fetch_all(pool).await?)
}

/// A signature as the aligner sees it (RC-056).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct JudgedSignature {
    /// `count` and the examples are of the statements the aligner judges. A `count` of 0 is a signature whose
    /// statements all come from structured sources only: the aligner does not judge it
    #[sqlx(flatten)]
    pub signature: PhraseSignature,
    /// Every live open statement under the signature, those of structured sources included. A binding is by signature,
    /// so this is how many statements a judgment binds ([`binds_too_many`])
    pub statements: i64,
}

/// The signatures as the aligner counts them (RC-056). On a base with a structured source, that is a `statements`
/// source that did not opt in (`judged_statements::STRUCTURED_SOURCE_SQL`), a statement counts only when it is marked
/// in `judged_statements`: it has evidence from a source the aligner reads. A statement only structured sources brought
/// is not counted. A signature with no counted statement comes back with a `count` of 0, last.
///
/// A base without a structured source is read exactly as [`signatures`] reads it, and no mark is looked at.
pub async fn signatures_to_judge(pool: &PgPool, kb_id: Uuid) -> AppResult<Vec<JudgedSignature>> {
    let sql = if crate::judged_statements::has_structured_source(pool, kb_id).await? {
        judged_signatures_sql()
    } else {
        signatures_sql()
    };
    Ok(sqlx::query_as(&sql).bind(kb_id).fetch_all(pool).await?)
}

/// Which signatures the live open statements in one document fall on (keys match [`PhraseSignature::key`]). After a pushed
/// document is extracted, the ontology judges only these signatures (#1242); other signatures belong to the aligner.
///
/// Evidence is found by `fact_evidence.document_id` (`fact_evidence_document_idx`), not through `chunks`:
/// `fact_evidence.chunk_id` has no index, so finding it through chunks scans all the evidence; on a library with 8.3 million rows that took 12 seconds per
/// document, and during a push dozens ran at once and pinned the database's CPU (#1471). Going by the document column through the index
/// takes 0.16 seconds, with the same rows -- the evidence's document_id is set at write time to equal its chunk's document.
pub async fn signature_keys_of_document(
    pool: &PgPool,
    kb_id: Uuid,
    document_id: Uuid,
) -> AppResult<Vec<(String, Option<Uuid>, Option<Uuid>, bool)>> {
    let sql = format!(
        "SELECT DISTINCT {phrase}, s.type_id, o.type_id, (f.object_id IS NULL)
           FROM facts f
           JOIN entities s ON s.id = f.subject_id
      LEFT JOIN entities o ON o.id = f.object_id
          WHERE f.kb_id = $1 AND f.layer = 'open' AND f.invalidated_at IS NULL
            AND f.phrase IS NOT NULL AND btrim(f.phrase) <> ''
            AND EXISTS (SELECT 1 FROM fact_evidence fe
                         WHERE fe.fact_id = f.id AND fe.document_id = $2)",
        phrase = phrase_sql("f.phrase")
    );
    Ok(sqlx::query_as(&sql)
        .bind(kb_id)
        .bind(document_id)
        .fetch_all(pool)
        .await?)
}

/// Fetch one bound signature by id (used when a person decides it in the queue): phrase, the classes at both ends, whether the object is a literal value,
/// examples as recorded at judging time, and the same statement count.
pub async fn signature_of(
    pool: &PgPool,
    kb_id: Uuid,
    id: Uuid,
) -> AppResult<Option<PhraseSignature>> {
    Ok(sqlx::query_as(
        "SELECT b.phrase, b.subject_type_id, st.key AS subject_type_key,
                b.object_type_id, ot.key AS object_type_key, b.object_is_value,
                b.statement_count::bigint AS count, b.examples, '{}'::text[] AS quotes,
                '{}'::uuid[] AS example_statement_ids
           FROM phrase_bindings b
      LEFT JOIN entity_types st ON st.id = b.subject_type_id
      LEFT JOIN entity_types ot ON ot.id = b.object_type_id
          WHERE b.kb_id = $1 AND b.id = $2",
    )
    .bind(kb_id)
    .bind(id)
    .fetch_optional(pool)
    .await?)
}

/// One signature's judgment as a caller outside the alignment queue reads it (RC-072): the id the phrase decision
/// takes, the signature, and what it stands bound to.
#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
pub struct BindingView {
    pub id: Uuid,
    pub phrase: String,
    /// Key of the subject's class; none while its category word is bound to no class
    pub subject_class: Option<String>,
    pub object_class: Option<String>,
    pub object_is_value: bool,
    /// bound / none / undecided
    pub status: String,
    /// Key of the property the signature is bound to; none unless `status` is `bound`
    pub property: Option<String>,
    /// forward / reverse; none unless `status` is `bound`
    pub direction: Option<String>,
    pub marks: Option<String>,
    /// agent / person / ontology
    pub decided_by: String,
    pub decided_at: DateTime<Utc>,
    /// Live statements under the signature when it was judged
    pub statement_count: i32,
    /// Why a machine's judgment did not bind (`votes.reason`): `too_many_statements`, `no_longer_declared`,
    /// `relation_written_as_edges`
    pub reason: Option<String>,
}

/// The judgments of a base, narrowed to one phrase, to the signatures bound to one property, or to both (RC-072).
/// `phrase` is normalized as a judgment's is; a signature a person unbound keeps its phrase and its id, so it is
/// found again by its phrase. Ordered by phrase and id; the second value is the count before paging.
pub async fn find(
    pool: &PgPool,
    kb_id: Uuid,
    phrase: Option<&str>,
    relation_type_id: Option<Uuid>,
    limit: i64,
    offset: i64,
) -> AppResult<(Vec<BindingView>, i64)> {
    const WHERE: &str = "b.kb_id = $1 AND ($2::text IS NULL OR b.phrase = $2)
                         AND ($3::uuid IS NULL OR (b.status = 'bound' AND b.relation_type_id = $3))";
    // The chain a stored phrase went through: Postgres folds it when the signature is read from the statements
    // (`PHRASE_SQL`), then `normalize` when the judgment is written. Folding here only in Rust would miss a
    // character the two lower differently (`İ` under a libc locale).
    let phrase = match phrase {
        None => None,
        Some(raw) => {
            let folded: String = sqlx::query_scalar(&format!("SELECT {}", phrase_sql("$1::text")))
                .bind(raw)
                .fetch_one(pool)
                .await?;
            Some(normalize(&folded))
        }
    };
    let rows = sqlx::query_as(&format!(
        "SELECT b.id, b.phrase, st.key AS subject_class, ot.key AS object_class, b.object_is_value,
                b.status, CASE WHEN b.status = 'bound' THEN p.key END AS property,
                CASE WHEN b.status = 'bound' THEN b.direction END AS direction, b.marks,
                b.decided_by, b.decided_at, b.statement_count, b.votes->>'reason' AS reason
           FROM phrase_bindings b
      LEFT JOIN entity_types st ON st.id = b.subject_type_id
      LEFT JOIN entity_types ot ON ot.id = b.object_type_id
      LEFT JOIN relation_types p ON p.id = b.relation_type_id
          WHERE {WHERE}
          ORDER BY b.phrase, b.id
          LIMIT $4 OFFSET $5"
    ))
    .bind(kb_id)
    .bind(&phrase)
    .bind(relation_type_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?;
    let total = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM phrase_bindings b WHERE {WHERE}"
    ))
    .bind(kb_id)
    .bind(&phrase)
    .bind(relation_type_id)
    .fetch_one(pool)
    .await?;
    Ok((rows, total))
}

/// What a signature was judged to be.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Binding {
    pub phrase: String,
    pub subject_type_id: Option<Uuid>,
    pub object_type_id: Option<Uuid>,
    pub object_is_value: bool,
    /// Has a value when `status = 'bound'`
    pub relation_type_id: Option<Uuid>,
    /// forward / reverse; has a value when `status = 'bound'`
    pub direction: Option<String>,
    /// bound / none / undecided
    pub status: String,
    pub decided_at: DateTime<Utc>,
    /// agent / person / ontology (the phrase is exactly a declared relation, #1242)
    pub decided_by: String,
    /// Fingerprint of the inputs at judging time; NULL = a judgment from before this column existed
    pub basis: Option<String>,
    /// For a statement that states only a single moment: which end of the state that moment marks, start / end / none (#966).
    /// NULL = unknown: judgments from before this column, or the property is not a state
    pub marks: Option<String>,
    /// The time the aligner asked about marks; NULL = never asked. Once asked with no value it is not asked again, it waits for a person (0053 revision)
    pub marks_asked_at: Option<DateTime<Utc>>,
    /// The judgment left this signature to a person because it carries too many statements to bind at once
    /// ([`TOO_MANY_STATEMENTS`])
    pub left_for_size: bool,
    /// The ontology bound this signature and took the binding back once the relation stopped declaring it
    /// ([`NO_LONGER_DECLARED`], RC-056). Nobody is asked about it again: not the aligner, not the ontology agent
    pub withdrawn: bool,
    /// The ontology or the aligner proposed a relation an edge set holds, and the judgment was written as `none`
    /// instead ([`RELATION_WRITTEN_AS_EDGES`], RC-063)
    pub kept_for_edges: bool,
    /// The relation that judgment proposed (`votes.relation_type_id`); none on any other row
    pub kept_off_relation: Option<Uuid>,
}

/// The reason (`votes.reason`) on a binding the ontology made and took back because the relation no longer declares
/// the phrase (RC-056).
pub const NO_LONGER_DECLARED: &str = "no_longer_declared";

impl Binding {
    /// The key that matches a signature: phrase + classes at both ends + whether the object is a literal value
    pub fn key(&self) -> (String, Option<Uuid>, Option<Uuid>, bool) {
        (
            self.phrase.clone(),
            self.subject_type_id,
            self.object_type_id,
            self.object_is_value,
        )
    }
}

impl PhraseSignature {
    pub fn key(&self) -> (String, Option<Uuid>, Option<Uuid>, bool) {
        (
            self.phrase.clone(),
            self.subject_type_id,
            self.object_type_id,
            self.object_is_value,
        )
    }
}

/// All bindings in the library.
pub async fn bindings(pool: &PgPool, kb_id: Uuid) -> AppResult<Vec<Binding>> {
    Ok(sqlx::query_as(
        "SELECT phrase, subject_type_id, object_type_id, object_is_value,
                relation_type_id, direction, status, decided_at, decided_by, basis, marks,
                marks_asked_at,
                COALESCE(votes->>'reason' = 'too_many_statements', false) AS left_for_size,
                COALESCE(votes->>'reason' = 'no_longer_declared', false) AS withdrawn,
                COALESCE(votes->>'reason' = 'relation_written_as_edges', false) AS kept_for_edges,
                CASE WHEN votes->>'reason' = 'relation_written_as_edges'
                     THEN (votes->>'relation_type_id')::uuid END AS kept_off_relation
         FROM phrase_bindings WHERE kb_id = $1 ORDER BY phrase",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?)
}

/// The count of each status (task 18: the ontology page's background progress note).
pub async fn counts_by_status(pool: &PgPool, kb_id: Uuid) -> AppResult<Vec<(String, i64)>> {
    Ok(sqlx::query_as(
        "SELECT status, count(*) FROM phrase_bindings WHERE kb_id = $1 GROUP BY status",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?)
}

/// The fingerprint of the inputs a judgment saw (0053): the ancestor closure of both ends' classes (including itself), whether the object is a literal value,
/// the candidate properties hit by inheritance, and each one's `updated_at`. The worker recomputes this for live signatures each round; a mismatch with the stored value means stale --
/// it compares the **current inputs**, not a timestamp, so adding or removing parent edges, and
/// edits made while a model request is in flight (#795), are all seen; a timestamp would not see them.
///
/// This is only a cache-invalidation key, not for any security purpose: FNV-1a 64-bit is enough, and there is no need to pull in a hash dependency for it.
pub fn basis_of(
    subject_closure: &[Uuid],
    object_closure: &[Uuid],
    object_is_value: bool,
    candidates: &[(Uuid, DateTime<Utc>)],
) -> String {
    let sorted = |ids: &[Uuid]| {
        let mut v: Vec<String> = ids.iter().map(|u| u.to_string()).collect();
        v.sort();
        v.join(",")
    };
    let mut cands: Vec<String> = candidates
        .iter()
        .map(|(id, at)| format!("{id}@{}", at.to_rfc3339()))
        .collect();
    cands.sort();
    let text = format!(
        "s={};o={};v={};c={}",
        sorted(subject_closure),
        sorted(object_closure),
        object_is_value,
        cands.join(",")
    );
    let mut h: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// The last time each property was changed in the library, for the fingerprint. Read once per round, not part of a view -- the view is for the page,
/// and the page does not need this number
pub async fn property_versions(
    pool: &PgPool,
    kb_id: Uuid,
) -> AppResult<HashMap<Uuid, DateTime<Utc>>> {
    let rows: Vec<(Uuid, DateTime<Utc>)> =
        sqlx::query_as("SELECT id, updated_at FROM relation_types WHERE kb_id = $1")
            .bind(kb_id)
            .fetch_all(pool)
            .await?;
    Ok(rows.into_iter().collect())
}

/// A binding that no longer holds: the property it bound to was edited after the judgment; or the judgment was none / undecided and since then a property in the library was created or changed.
/// A negative judgment selected no property, and a new definition of an existing property may now match it.
/// If the property or class was deleted, the row has already gone via cascade.
pub async fn stale(pool: &PgPool, kb_id: Uuid) -> AppResult<Vec<Binding>> {
    Ok(sqlx::query_as(
        "SELECT b.phrase, b.subject_type_id, b.object_type_id, b.object_is_value,
                b.relation_type_id, b.direction, b.status, b.decided_at, b.decided_by, b.basis,
                b.marks, b.marks_asked_at,
                COALESCE(b.votes->>'reason' = 'too_many_statements', false) AS left_for_size,
                COALESCE(b.votes->>'reason' = 'no_longer_declared', false) AS withdrawn,
                COALESCE(b.votes->>'reason' = 'relation_written_as_edges', false) AS kept_for_edges,
                CASE WHEN b.votes->>'reason' = 'relation_written_as_edges'
                     THEN (b.votes->>'relation_type_id')::uuid END AS kept_off_relation
         FROM phrase_bindings b
         LEFT JOIN relation_types r ON r.id = b.relation_type_id
         WHERE b.kb_id = $1
           AND ((b.status = 'bound' AND r.updated_at > b.decided_at)
                OR (b.status IN ('none', 'undecided')
                    AND b.decided_at < (SELECT max(updated_at) FROM relation_types
                                        WHERE kb_id = $1)))
         ORDER BY b.phrase",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?)
}

/// The most statements the aligner or the ontology binds in one judgment (RC-054).
///
/// On the internal cluster the aligner bound a signature of three million statements in a single judgment of two
/// agreeing votes (2026-12-09), and their projection kept the base's recompute busy for twenty hours. A recompute now
/// commits in bounded runs (`materialize::WRITTEN_PER_RUN`), so a large binding no longer stops anything, but it is
/// still hours of work and millions of typed rows: that much is a person's decision. A signature above the limit is
/// recorded as `undecided` for a person, who may bind it.
pub const BIND_AT_ONCE_LIMIT: i64 = 100_000;

/// Whether binding a signature of `statements` live statements to this property and direction would project more than
/// [`BIND_AT_ONCE_LIMIT`] statements at once. The number is the signature's whole size, not only what the aligner
/// judges ([`JudgedSignature::statements`]): a binding projects every statement under the signature.
/// A signature that already stands bound the same way projects nothing new, however many statements it has grown to,
/// so judging it again the same way is always allowed.
pub fn binds_too_many(
    statements: i64,
    standing: Option<&Binding>,
    relation_type_id: Uuid,
    direction: &str,
) -> bool {
    statements > BIND_AT_ONCE_LIMIT
        && !standing.is_some_and(|b| {
            b.status == "bound"
                && b.relation_type_id == Some(relation_type_id)
                && b.direction.as_deref() == Some(direction)
        })
}

/// The reason recorded on a judgment that left a signature to a person for its size (`votes.reason`).
pub const TOO_MANY_STATEMENTS: &str = "too_many_statements";

/// What a judgment writes.
pub struct Decision<'a> {
    pub relation_type_id: Option<Uuid>,
    /// forward / reverse
    pub direction: Option<&'a str>,
    /// bound / none / undecided
    pub status: &'a str,
    pub votes: &'a serde_json::Value,
    /// agent / person / ontology
    pub decided_by: &'a str,
    /// The fingerprint of the inputs at judging time ([`basis_of`]): an agent's judgment must carry it, a person's does not -- a person does not re-judge against a fingerprint
    pub basis: Option<&'a str>,
    /// start / end / none: how a single-moment statement reads under a state property (#966). Only bound carries it;
    /// None = unknown, and such a statement does not count as a typed row
    pub marks: Option<&'a str>,
    /// This judgment asked the marks: the aligner asks this together with the judgment when it binds a signature to a state property (0053 revision). It records the time asked,
    /// so a signature without a value is not asked again and goes to the alignment queue for a person. Only bound carries it
    pub marks_asked: bool,
}

/// Record a signature's judgment (replacing any existing one). Returns whether it was written.
///
/// **A person's judgment is never overwritten by an agent**: if the existing row was judged by a person and this one is from an agent or the ontology, the row is kept as is and false is returned.
/// The reverse is allowed: a person may change an agent's or the ontology's judgment.
pub async fn decide(
    pool: &PgPool,
    kb_id: Uuid,
    sig: &PhraseSignature,
    d: Decision<'_>,
) -> AppResult<bool> {
    validate_decision(sig, &d)?;
    // The observed regression outcome belongs to this decision, not to a later read that
    // could see a different person's binding. Commit both together, as delivery already does.
    let mut tx = pool.begin().await?;
    let changed = decide_on(&mut tx, kb_id, sig, d).await?;
    tx.commit().await?;
    Ok(changed)
}

fn validate_decision(sig: &PhraseSignature, d: &Decision<'_>) -> AppResult<String> {
    if !matches!(d.status, "bound" | "none" | "undecided") {
        return Err(AppError::Validation(format!(
            "unknown binding status {:?}",
            d.status
        )));
    }
    let bound = d.status == "bound";
    if bound != d.relation_type_id.is_some() || bound != d.direction.is_some() {
        return Err(AppError::Validation(
            "a bound signature needs a property and a direction and an unbound one must not have them".into(),
        ));
    }
    if let Some(dir) = d.direction {
        if !matches!(dir, "forward" | "reverse") {
            return Err(AppError::Validation(format!("unknown direction {dir:?}")));
        }
    }
    if (d.marks.is_some() || d.marks_asked) && !bound {
        return Err(AppError::Validation(
            "only a bound signature says which end a moment marks".into(),
        ));
    }
    if let Some(marks) = d.marks {
        if !matches!(marks, "start" | "end" | "none") {
            return Err(AppError::Validation(format!("unknown marks {marks:?}")));
        }
    }
    if !matches!(d.decided_by, "agent" | "person" | "ontology") {
        return Err(AppError::Validation(format!(
            "unknown decider {:?}",
            d.decided_by
        )));
    }
    let phrase = normalize(&sig.phrase);
    if phrase.is_empty() {
        return Err(AppError::Validation("an empty phrase binds nothing".into()));
    }
    Ok(phrase)
}

/// The kind of recompute job queued alongside a person's judgment when it is saved. `main` dispatches on it; the payload carries only `kb_id` --
/// the job reads the **current** binding and does not replay the properties from judgment time (0051: replaying an old payload would overwrite a later person).
pub const MATERIALIZE_KIND: &str = "materialize_typed";

/// A person's judgment and its own recompute job are committed in **one transaction** (0051).
///
/// Why not "save the judgment, then see whether a worker is running": an alignment in progress may already have done its last read, so this judgment would have nothing
/// to project typed rows for it -- it is accepted, yet never projected.
/// One job per judgment, and the job only becomes visible after the judgment commits, so whichever job runs reads the latest binding,
/// and the last judgment is always recomputed. The cost is N judgments and N recomputes, most of the later ones empty runs (0051
/// measured: 100 judgments converge in 593 ms in total); "skip queuing if one is already running" would save exactly the one that gets lost.
///
/// Returns the job id; when an agent may not overwrite a person (the rule in `decide_on`), nothing is written and `None` is returned.
pub async fn decide_with_delivery(
    pool: &PgPool,
    kb_id: Uuid,
    sig: &PhraseSignature,
    d: Decision<'_>,
) -> AppResult<Option<i64>> {
    decide_with_delivery_budget(pool, kb_id, sig, d, 3, None).await
}

/// Who decided through a token, for the audit row [`decide_with_delivery_for_token`] writes.
pub struct TokenAudit {
    /// The token's owner
    pub actor_id: Uuid,
    pub token_id: Uuid,
    /// The binding the request named: the audit row's target
    pub binding_id: Uuid,
    /// What the audit row says of the decision; the job id and the token are added
    pub detail: serde_json::Value,
}

/// [`decide_with_delivery`] for a judgment that arrives through a personal token (RC-072). It is its owner's, a
/// person's, and is written as one, but a service holds the token, so two things differ.
///
/// **It binds no phrase to a relation an edge set of the base holds**, like the ontology and the aligner (RC-063).
/// Such a binding is refused with [`RELATION_WRITTEN_AS_EDGES`] and nothing is written; it is not turned into
/// `none`, since the caller asked for a binding and has to learn that it did not get one. The check runs under the
/// relation's lock, in the judgment's transaction, as a machine's does. An unbinding is never refused.
///
/// **The audit row `alignment.phrase_decided` commits with the judgment and its job.** It is what says which token
/// decided; written after the commit, a failed write would leave a decision nobody can trace to its token.
pub async fn decide_with_delivery_for_token(
    pool: &PgPool,
    kb_id: Uuid,
    sig: &PhraseSignature,
    d: Decision<'_>,
    audit: TokenAudit,
) -> AppResult<Option<i64>> {
    decide_with_delivery_budget(pool, kb_id, sig, d, 3, Some(audit)).await
}

/// The budget is its own parameter only so a test can check that a failed enqueue rolls back the judgment too: 0 is rejected by `enqueue`,
/// which is exactly a real failure occurring after the judgment write. Production always passes 3.
async fn decide_with_delivery_budget(
    pool: &PgPool,
    kb_id: Uuid,
    sig: &PhraseSignature,
    d: Decision<'_>,
    max_attempts: i32,
    token: Option<TokenAudit>,
) -> AppResult<Option<i64>> {
    let mut tx = pool.begin().await?;
    if let (true, Some(relation)) = (token.is_some(), d.relation_type_id) {
        if written_as_edges_locked(&mut tx, kb_id, relation).await? {
            return Err(AppError::invalid(
                RELATION_WRITTEN_AS_EDGES,
                "an edge set of this base holds the relation; a token binds no phrase to it",
            ));
        }
    }
    if !decide_on(&mut tx, kb_id, sig, d).await? {
        tx.rollback().await?;
        return Ok(None);
    }
    let id = crate::jobs::enqueue_queued_once_tx(
        &mut tx,
        MATERIALIZE_KIND,
        serde_json::json!({ "kb_id": kb_id }),
        max_attempts,
    )
    .await?;
    if let Some(TokenAudit {
        actor_id,
        token_id,
        binding_id,
        mut detail,
    }) = token
    {
        if let Some(fields) = detail.as_object_mut() {
            fields.insert("job_id".into(), serde_json::json!(id));
        }
        crate::audit::record_on(
            &mut tx,
            Some(kb_id),
            Some(actor_id),
            "alignment.phrase_decided",
            "phrase_binding",
            Some(binding_id),
            crate::audit::via_token(detail, Some(token_id)),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Some(id))
}

/// The reason a binding the ontology or the aligner proposed was written as `none` instead (RC-063).
pub const RELATION_WRITTEN_AS_EDGES: &str = "relation_written_as_edges";

/// [`written_as_edges`] under the relation's lock (`edge_sets::lock_relation`), held to the end of the caller's
/// transaction: a first set of the relation written at the same time either commits before this reads, and is seen,
/// or waits and then finds this binding and is refused. Without it both could pass their check and commit.
async fn written_as_edges_locked(
    connection: &mut sqlx::PgConnection,
    kb_id: Uuid,
    relation_type_id: Uuid,
) -> AppResult<bool> {
    crate::edge_sets::lock_relation(&mut *connection, kb_id, relation_type_id).await?;
    written_as_edges(connection, kb_id, relation_type_id).await
}

/// Whether an edge set of the base holds a fact of this relation (RC-055): its edges and a statement must not
/// share it, so nothing but a person binds a phrase to it.
async fn written_as_edges(
    connection: &mut sqlx::PgConnection,
    kb_id: Uuid,
    relation_type_id: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM edge_set_members m
               JOIN sources s ON s.id = m.source_id
               JOIN facts f ON f.id = m.fact_id
              WHERE s.kb_id = $1 AND f.predicate_id = $2)",
    )
    .bind(kb_id)
    .bind(relation_type_id)
    .fetch_one(&mut *connection)
    .await?)
}

/// Write on the caller's transaction connection, so related durable work shares its commit.
///
/// **The ontology and the aligner do not bind a phrase to a relation an edge set holds** (RC-063). Such a
/// binding would project statements into the relation the set writes, and the next write of the set would be
/// refused (`predicate_phrase_bound`). The judgment is written as `none` with the reason, and with the basis it
/// came with, so it is not asked again. A person may still bind it.
pub async fn decide_on(
    connection: &mut sqlx::PgConnection,
    kb_id: Uuid,
    sig: &PhraseSignature,
    d: Decision<'_>,
) -> AppResult<bool> {
    let phrase = validate_decision(sig, &d)?;
    let kept_off;
    let d = match d.relation_type_id {
        Some(relation)
            if d.decided_by != "person"
                && written_as_edges_locked(&mut *connection, kb_id, relation).await? =>
        {
            kept_off = serde_json::json!({
                "reason": RELATION_WRITTEN_AS_EDGES,
                "relation_type_id": relation,
                "proposed": d.votes,
            });
            Decision {
                relation_type_id: None,
                direction: None,
                status: "none",
                votes: &kept_off,
                marks: None,
                marks_asked: false,
                ..d
            }
        }
        _ => d,
    };
    let res = sqlx::query(
        "INSERT INTO phrase_bindings
             (id, kb_id, phrase, subject_type_id, object_type_id, object_is_value,
              relation_type_id, direction, status, votes, statement_count, examples,
              decided_at, decided_by, basis, marks, marks_asked_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, now(), $13, $14, $15,
                 CASE WHEN $16 THEN now() END)
         ON CONFLICT (kb_id, phrase, subject_type_id, object_type_id, object_is_value) DO UPDATE
            SET relation_type_id = EXCLUDED.relation_type_id,
                direction = EXCLUDED.direction,
                status = EXCLUDED.status,
                votes = EXCLUDED.votes,
                statement_count = EXCLUDED.statement_count,
                examples = EXCLUDED.examples,
                decided_at = now(),
                decided_by = EXCLUDED.decided_by,
                basis = EXCLUDED.basis,
                marks = EXCLUDED.marks,
                marks_asked_at = EXCLUDED.marks_asked_at
          WHERE NOT (phrase_bindings.decided_by = 'person' AND EXCLUDED.decided_by <> 'person')",
    )
    .bind(Uuid::now_v7())
    .bind(kb_id)
    .bind(&phrase)
    .bind(sig.subject_type_id)
    .bind(if sig.object_is_value {
        None
    } else {
        sig.object_type_id
    })
    .bind(sig.object_is_value)
    .bind(d.relation_type_id)
    .bind(d.direction)
    .bind(d.status)
    .bind(d.votes)
    .bind(i32::try_from(sig.count).unwrap_or(i32::MAX))
    .bind(&sig.examples)
    .bind(d.decided_by)
    .bind(d.basis)
    .bind(d.marks)
    .bind(d.marks_asked)
    .execute(&mut *connection)
    .await?;
    let changed = res.rows_affected() > 0;
    if changed {
        crate::ontology_regressions::record_for_signature(connection, kb_id, sig).await?;
    }
    Ok(changed)
}

/// The result of asking marks for signatures bound before this column existed (0053 revision 2026-09-27). This ask only asks which end a single-moment statement marks,
/// and does not re-judge the binding: `value` is the value when both votes accept the binding's property and direction and it says the same value; that value is written.
/// Otherwise it is None and the binding is left as it is. Both outcomes record the time asked: anything asked is not asked again, and columns without a value go to the alignment queue for a person.
///
/// Only writes if the binding from the time of asking still stands: still agent-bound, property and direction unchanged, still no value. If a person has judged or re-judged it in the meantime,
/// this answer does not count, and it returns false
pub async fn record_marks(
    pool: &PgPool,
    kb_id: Uuid,
    asked: &Binding,
    value: Option<&str>,
) -> AppResult<bool> {
    if let Some(marks) = value {
        if !matches!(marks, "start" | "end" | "none") {
            return Err(AppError::Validation(format!("unknown marks {marks:?}")));
        }
    }
    let res = sqlx::query(
        "UPDATE phrase_bindings
            SET marks = $8, marks_asked_at = now()
          WHERE kb_id = $1 AND phrase = $2
            AND subject_type_id IS NOT DISTINCT FROM $3
            AND object_type_id IS NOT DISTINCT FROM $4
            AND object_is_value = $5
            AND status = 'bound' AND decided_by = 'agent' AND marks IS NULL
            AND relation_type_id = $6 AND direction = $7",
    )
    .bind(kb_id)
    .bind(&asked.phrase)
    .bind(asked.subject_type_id)
    .bind(asked.object_type_id)
    .bind(asked.object_is_value)
    .bind(asked.relation_type_id)
    .bind(asked.direction.as_deref())
    .bind(value)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

#[cfg(test)]
#[path = "phrase_bindings_delivery_tests.rs"]
mod delivery_tests;

#[cfg(test)]
#[path = "phrase_bindings_signatures_plan_tests.rs"]
mod signatures_plan_tests;

#[cfg(test)]
#[path = "phrase_bindings_judged_plan_tests.rs"]
mod judged_plan_tests;

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn a_phrase_is_one_phrase_however_spaced_or_cased() {
        assert_eq!(normalize("  Was   Designed By "), "was designed by");
        assert_eq!(normalize("Revenue"), "revenue");
        assert_eq!(normalize("细化解读"), "细化解读");
        assert_eq!(normalize("   "), "");
    }
}

#[cfg(test)]
mod size_limit_tests {
    use super::*;

    fn signature(count: i64) -> PhraseSignature {
        PhraseSignature {
            phrase: "covers".into(),
            subject_type_id: None,
            subject_type_key: None,
            object_type_id: None,
            object_type_key: None,
            object_is_value: true,
            count,
            examples: Vec::new(),
            quotes: Vec::new(),
            example_statement_ids: Vec::new(),
        }
    }

    fn standing(status: &str, relation: Option<Uuid>, direction: Option<&str>) -> Binding {
        Binding {
            phrase: "covers".into(),
            subject_type_id: None,
            object_type_id: None,
            object_is_value: true,
            relation_type_id: relation,
            direction: direction.map(str::to_string),
            status: status.into(),
            decided_at: Utc::now(),
            decided_by: "agent".into(),
            basis: None,
            marks: None,
            marks_asked_at: None,
            left_for_size: false,
            withdrawn: false,
            kept_for_edges: false,
            kept_off_relation: None,
        }
    }

    /// RC-054: the limit is on what one judgment newly binds. A signature that stands bound to the same property and
    /// direction projects nothing new when it is judged again, however far it has grown; bound another way, or not
    /// bound, it does.
    #[test]
    fn a_judgment_binds_too_many_only_when_it_binds_something_new_over_the_limit() {
        let (property, other) = (Uuid::now_v7(), Uuid::now_v7());
        let at = signature(BIND_AT_ONCE_LIMIT);
        let over = signature(BIND_AT_ONCE_LIMIT + 1);
        assert!(!binds_too_many(at.count, None, property, "forward"));
        assert!(binds_too_many(over.count, None, property, "forward"));
        let same = standing("bound", Some(property), Some("forward"));
        assert!(!binds_too_many(
            over.count,
            Some(&same),
            property,
            "forward"
        ));
        assert!(binds_too_many(over.count, Some(&same), property, "reverse"));
        assert!(binds_too_many(over.count, Some(&same), other, "forward"));
        let undecided = standing("undecided", None, None);
        assert!(binds_too_many(
            over.count,
            Some(&undecided),
            property,
            "forward"
        ));
    }
}
