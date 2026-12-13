//! Name vectors: the second recall channel (0041 decision 3, slice 2).
//!
//! Channel 1 is literal equality: a mention's name equals some name fact's after `normalize_name`. It cannot find
//! abbreviations ("Haitan 1" ↔ "Ocean Probe No. 1"), nor the same name written in another script (#709), and those two
//! are precisely the main reason a "multi-name" gets wrongly split into two entities. Here each name fact stores a vector of the name string itself,
//! and at query time the nearest few within the same KB are taken; **it only proposes, it does not decide** — whether the nearest name is the same thing
//! is judged by the resolution side under the existing rules (profiles, the arbiter, and later slice 3's evidence).
//!
//! Vectors follow the embedding model and have no fixed dimension (same as `chunks.embedding`). Queries follow the two rules from 0035:
//! cast both sides of `<=>` to the literal dimension, and put `vector_dims(...) = N` in the predicate; once the HNSW index is built it is used,
//! and without it the exact path is taken, with the same results.

use std::collections::HashMap;

use pgvector::Vector;
use sqlx::PgPool;
use utopia_core::AppResult;
use uuid::Uuid;

use crate::vector_index::{self, Target};

/// At most how many to propose at once. Only a few of the truly relevant nearest neighbours of a name vector ever exceed the first few; more just gives the arbiter
/// noise. The value is to be settled by `identity.mjs`; for now take one that will not flood the queue
pub const TOP_K: usize = 8;

/// Cosine floor. A name string's vector is "tighter" than a whole passage's vector — two unrelated names can still have
/// a cosine around 0.4 — so this threshold sits above the profile's `SIM_ATTACH`. Likewise a provisional value to be measured
pub const SIM_FLOOR: f32 = 0.60;

/// Cosine floor for two names that differ beyond case and punctuation (RC-070 decision 4)
pub const SIM_FLOOR_DIFFERENT_NAMES: f32 = 0.80;

/// Name fact `$fact` has evidence from an identity source (0071 decisions 4, 5). When evidence is written a trigger records it in
/// `identity_names` (0129), and the reading side trusts only that table; this is only checked when evidence is taken back, whether any is left
macro_rules! has_identity_evidence {
    ($fact:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM fact_evidence fe
                       JOIN documents d ON d.id = fe.document_id
                       JOIN sources s ON s.id = d.source_id
                      WHERE fe.fact_id = ",
            $fact,
            " AND s.kind = 'statements' AND s.config->>'names' = 'identity')"
        )
    };
}

/// Take the `known_as` id via a subquery, do not change it back to a JOIN: the subquery computes a value first, so `predicate_id = it` becomes the index
/// condition of `facts_live_predicate_idx` (0115); the scan touches only this KB's name facts, and still walks by id, and
/// `ORDER BY ... LIMIT` does no sort. Written as a JOIN, the planner walks the whole KB in id order along `facts_kb_id_key`,
/// and the predicate can only filter row by row (#1296: on a KB with 200,000 facts it read 200,000 rows; this reads 20,000)
///
/// A name with identity-source evidence gets no vector, even if prose mentions it too (0071 decisions 4, 5): if it is in `identity_names`
/// it is skipped, a primary-key anti-join, no longer evaluating evidence one by one (#1472)
const PENDING_SQL: &str = "SELECT f.id, f.subject_id, f.object_value->>'value'
       FROM facts f
       LEFT JOIN name_vectors v ON v.fact_id = f.id
      WHERE f.kb_id = $1
        AND f.predicate_id = (SELECT nr.id FROM relation_types nr
                               WHERE nr.kb_id = $1 AND nr.builtin AND nr.key = $2)
        AND f.invalidated_at IS NULL AND f.object_value IS NOT NULL
        AND v.fact_id IS NULL
        AND NOT EXISTS (SELECT 1 FROM identity_names m WHERE m.fact_id = f.id)
      ORDER BY f.id
      LIMIT $3";

/// Name facts with no vector yet: the current ones, on `known_as`, with no entry in `name_vectors`, and
/// that are not identity names.
/// Taken in write order (`facts.id` is a uuid v7, so ordering by it is ordering by write time; this table has no created_at —
/// found by running end to end: ordering by a column that does not exist made backfill fail silently on every document), one batch at a time
pub async fn pending(
    pool: &PgPool,
    kb_id: Uuid,
    limit: i64,
) -> AppResult<Vec<(Uuid, Uuid, String)>> {
    let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(PENDING_SQL)
        .bind(kb_id)
        .bind(crate::names::KNOWN_AS)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

/// The vector the base already stores for each of these name texts, matched on the exact text, case kept (RC-071).
/// Looks names up as `crate::names::named_ids` does, lowercase value first, then keeps the exact text and the wanted dimension.
pub async fn stored_for(
    pool: &PgPool,
    kb_id: Uuid,
    names: &[String],
    dims: Option<i32>,
) -> AppResult<HashMap<String, Vec<f32>>> {
    if names.is_empty() {
        return Ok(HashMap::new());
    }
    let lowered: Vec<String> = names.iter().map(|name| name.to_lowercase()).collect();
    let rows: Vec<(String, Vector)> = sqlx::query_as(
        "SELECT DISTINCT ON (f.text) f.text, v.embedding FROM (
                SELECT nf.id, nf.predicate_id, nf.object_value->>'value' AS text FROM facts nf
                 WHERE nf.kb_id = $1 AND nf.invalidated_at IS NULL
                   AND nf.object_value IS NOT NULL
                   AND lower(nf.object_value->>'value') = ANY($2)
                OFFSET 0) f
           JOIN relation_types nr ON nr.id = f.predicate_id
           JOIN name_vectors v ON v.fact_id = f.id
          WHERE nr.kb_id = $1 AND nr.builtin AND nr.key = $3
            AND f.text = ANY($4)
            AND ($5::int IS NULL OR vector_dims(v.embedding) = $5)
          ORDER BY f.text",
    )
    .bind(kb_id)
    .bind(lowered)
    .bind(crate::names::KNOWN_AS)
    .bind(names)
    .bind(dims)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(text, embedding)| (text, embedding.into()))
        .collect())
}

const DROP_FOR_SOURCE_SQL: &str = "DELETE FROM name_vectors v
          USING fact_evidence fe JOIN documents d ON d.id = fe.document_id
          WHERE fe.fact_id = v.fact_id AND d.source_id = $1";

const MARK_FOR_SOURCE_SQL: &str = "INSERT INTO identity_names (fact_id)
          SELECT DISTINCT fe.fact_id FROM fact_evidence fe
            JOIN documents d ON d.id = fe.document_id
            JOIN facts f ON f.id = fe.fact_id
            JOIN relation_types r ON r.id = f.predicate_id AND r.builtin AND r.key = $2
           WHERE d.source_id = $1
          ON CONFLICT DO NOTHING";

const CLEAR_FOR_SOURCE_SQL: &str = concat!(
    "DELETE FROM identity_names m USING fact_evidence fe JOIN documents d ON d.id = fe.document_id
      WHERE fe.fact_id = m.fact_id AND d.source_id = $1 AND NOT ",
    has_identity_evidence!("m.fact_id")
);

/// Runs once per extracted identity document, so it looks up the document's few thousand evidence facts by the primary key instead of joining:
/// as a join the planner hashes the whole `name_vectors` table for every document (internal cluster, 199k vectors: 395 ms against 4 ms for the same rows).
/// `DISTINCT`: a re-pushed document keeps the evidence of its superseded chunks (RC-007), so one fact can appear once per version.
const DROP_FOR_DOCUMENT_SQL: &str = "DELETE FROM name_vectors v
          WHERE v.fact_id = ANY (ARRAY(SELECT DISTINCT fe.fact_id FROM fact_evidence fe
                                        WHERE fe.document_id = $1))";

/// Waits for transactions writing identity-name evidence on this source to commit, and holds back later ones until the transaction changing the switch commits: the same shared lock
/// the 0129 trigger takes. Taken only when the identity-name switch flips; a rename or another config change does not wait for materialization
async fn lock_source_marks(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: Uuid,
) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('identity_names:' || $1::text, 0))")
        .bind(source_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The source just turned identity names on (0071 decision 6): names with its document evidence are marked as identity names and their vectors deleted, in the same transaction as the config change
pub async fn drop_for_source(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: Uuid,
) -> AppResult<()> {
    lock_source_marks(tx, source_id).await?;
    sqlx::query(MARK_FOR_SOURCE_SQL)
        .bind(source_id)
        .bind(crate::names::KNOWN_AS)
        .execute(&mut **tx)
        .await?;
    sqlx::query(DROP_FOR_SOURCE_SQL)
        .bind(source_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The source just turned identity names off (0071 decision 6): names with its document evidence and no evidence from another identity source are no longer identity names,
/// and wait for a vector again. Called in the transaction that changed the config
pub async fn clear_for_source(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: Uuid,
) -> AppResult<()> {
    lock_source_marks(tx, source_id).await?;
    sqlx::query(CLEAR_FOR_SOURCE_SQL)
        .bind(source_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Evidence taken back (undoing a merge, #1426): if these names have no identity evidence left, they are no longer identity names
pub async fn clear_without_identity_evidence(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    facts: &[Uuid],
) -> AppResult<()> {
    sqlx::query(concat!(
        "DELETE FROM identity_names m WHERE m.fact_id = ANY($1) AND NOT ",
        has_identity_evidence!("m.fact_id")
    ))
    .bind(facts)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Identity-source documents have finished extraction (0071 decision 5): a name vector that prose wrote first is deleted once this document provides identity evidence
pub async fn drop_for_document(pool: &PgPool, document_id: Uuid) -> AppResult<()> {
    sqlx::query(DROP_FOR_DOCUMENT_SQL)
        .bind(document_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// A merge copied the duplicate names' evidence onto the surviving name (#1426): if the copied evidence is identity evidence, the trigger has already recorded
/// the name, and here its vector is deleted
pub async fn drop_with_identity_evidence(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    facts: &[Uuid],
) -> AppResult<()> {
    if facts.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "DELETE FROM name_vectors v USING identity_names m
          WHERE v.fact_id = ANY($1) AND m.fact_id = v.fact_id",
    )
    .bind(facts)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Writes a batch of name vectors: `(fact_id, entity_id, embedding)`. Rewriting the same fact overwrites (after a model change it is
/// recomputed). The first time a vector of this dimension is written, the index should kick in (0035).
/// Checked again at write time: while a vector was being computed, the source may have turned identity names on or an identity document may have been extracted and cleared once,
/// this must not write it back
pub async fn set(pool: &PgPool, kb_id: Uuid, items: &[(Uuid, Uuid, Vec<f32>)]) -> AppResult<()> {
    if items.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for (fact_id, entity_id, emb) in items {
        sqlx::query(
            "INSERT INTO name_vectors (fact_id, kb_id, entity_id, embedding)
                 SELECT $1::uuid, $2::uuid, $3::uuid, $4::vector
                  WHERE NOT EXISTS (SELECT 1 FROM identity_names m WHERE m.fact_id = $1)
                 ON CONFLICT (fact_id) DO UPDATE SET embedding = EXCLUDED.embedding",
        )
        .bind(fact_id)
        .bind(kb_id)
        .bind(entity_id)
        .bind(Vector::from(emb.clone()))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    if let Some((_, _, first)) = items.first() {
        vector_index::request(pool, Target::NameVectors, first.len()).await?;
    }
    Ok(())
}

/// One recalled name: which entity it hangs on, what class that entity is, the name itself, and its cosine to the query
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Near {
    pub entity_id: Uuid,
    pub fact_id: Uuid,
    pub name: String,
    pub type_id: Option<Uuid>,
    pub type_label: Option<String>,
    pub similarity: f32,
}

/// SQL condition: the entity at alias `entity` holds a live name that an identity source gave it (0071).
/// Such an entity is no duplicate candidate (RC-065): a prose alias it also carries does not make it one.
/// Reads through `facts_live_subject_idx`, one probe per entity.
pub(crate) fn holds_identity_name(entity: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM facts idf JOIN identity_names im ON im.fact_id = idf.id
                  WHERE idf.kb_id = {entity}.kb_id AND idf.subject_id = {entity}.id
                    AND idf.invalidated_at IS NULL)"
    )
}

/// Whether this entity holds a live identity name (see [`holds_identity_name`]).
pub(crate) async fn is_identity_entity(pool: &PgPool, entity_id: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT {} FROM entities e WHERE e.id = $1",
        holds_identity_name("e")
    ))
    .bind(entity_id)
    .fetch_optional(pool)
    .await?
    .unwrap_or(false))
}

/// The `k` names in the same KB nearest to the query vector, in descending similarity. Only considers current name facts and entities not merged away.
/// It does not filter on `description`: a described thing has no name fact (0044), and the JOIN to facts already
/// excludes it; should a named thing later also carry a description, its name should still be recalled (#877 review).
///
/// The inner layer takes the `k * 4` nearest in a shape the index can serve, and the outer layer then filters on the state of the fact and entity — filtering
/// inside would stop the index being used (0035); taking four times as many leaves headroom for the filter, and name-fact invalidation and entity merges
/// are both uncommon, so usually not a single one gets filtered out
///
/// An entity that holds an identity name is filtered in the outer layer as well (RC-065). Only a prose alias of such an
/// entity has a vector, which is uncommon too; should the nearest `k * 4` all be such aliases, a prose neighbour behind them is missed
pub async fn nearest(pool: &PgPool, kb_id: Uuid, query: &[f32], k: usize) -> AppResult<Vec<Near>> {
    let dims = query.len();
    if dims == 0 || k == 0 {
        return Ok(Vec::new());
    }
    let distance = vector_index::distance("v.embedding", 2, dims);
    let order = vector_index::index_order("v.embedding", 2, dims);
    let same_dims = vector_index::same_dims("v.embedding", dims);
    let sql = format!(
        // The outer ordering follows the `vector_index::RESORT` rule (`distance + 0, id`), and column names are qualified to the CTE:
        // the outer query also joins facts / entities / entity_types, so a bare `id` would be ambiguous
        "WITH near AS MATERIALIZED (
             SELECT v.fact_id AS id, v.entity_id, ({distance}) AS distance
               FROM name_vectors v
              WHERE v.kb_id = $1 AND {same_dims}
              ORDER BY {order}
              LIMIT $3
         )
         SELECT n.entity_id, n.id AS fact_id,
                f.object_value->>'value' AS name,
                e.type_id,
                et.label AS type_label,
                (1 - n.distance)::real AS similarity
           FROM near n
           JOIN facts f ON f.id = n.id AND f.invalidated_at IS NULL
           JOIN entities e ON e.id = n.entity_id AND e.merged_into IS NULL
           LEFT JOIN entity_types et ON et.id = e.type_id
          WHERE NOT {identity}
          ORDER BY n.distance + 0, n.id
          LIMIT $4",
        identity = holds_identity_name("e"),
    );
    // Rule 3: with the index in place, a small KB on a shared table will not fill up without iterative_scan turned on
    let mut tx = pool.begin().await?;
    vector_index::relaxed_order(&mut tx).await?;
    let rows: Vec<Near> = sqlx::query_as(&sql)
        .bind(kb_id)
        .bind(Vector::from(query.to_vec()))
        .bind((k * 4) as i64)
        .bind(k as i64)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(rows)
}

#[cfg(test)]
#[path = "name_vectors_plan_tests.rs"]
mod plan_tests;
