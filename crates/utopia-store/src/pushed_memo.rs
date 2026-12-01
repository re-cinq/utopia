//! For pushed statements, remember the facts they wrote: position within the chunk + the statement's canonical key → fact (9012).
//!
//! A re-push reads the memo of one chunk only, the previous version ([`PREVIOUS_CHUNK_SQL`]). The memos of
//! the versions before it are never read again, so [`forget_older`] drops them (RC-016).

use std::collections::{HashMap, HashSet, VecDeque};

use sqlx::PgPool;
use uuid::Uuid;

use utopia_core::AppResult;

/// Records the facts written by the `ord`-th statement in the chunk (canonical key `key`).
pub async fn remember(
    pool: &PgPool,
    chunk_id: Uuid,
    ord: i32,
    key: &str,
    fact_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO pushed_statement_writes (chunk_id, ord, key, fact_id)
         VALUES ($1, $2, $3, $4) ON CONFLICT (chunk_id, ord) DO NOTHING",
    )
    .bind(chunk_id)
    .bind(ord)
    .bind(key)
    .bind(fact_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Records the entity_id corresponding to the named entity with canonical key `key`.
pub async fn remember_entity(
    pool: &PgPool,
    chunk_id: Uuid,
    key: &str,
    entity_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO pushed_entity_handles (chunk_id, key, entity_id)
         VALUES ($1, $2, $3) ON CONFLICT (chunk_id, key) DO NOTHING",
    )
    .bind(chunk_id)
    .bind(key)
    .bind(entity_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// The most recent chunk in the same document (`$1`, other than chunk `$2`) that was superseded,
/// extracted, and had statements recorded: the previous version carried over. The callers read it and
/// its memo in one statement, so a [`forget_older`] committing in between cannot empty what they read.
const PREVIOUS_CHUNK_SQL: &str = "SELECT c.id FROM chunks c
     WHERE c.document_id = $1 AND c.id <> $2
       AND c.superseded_at IS NOT NULL AND c.extracted_at IS NOT NULL
       AND EXISTS (SELECT 1 FROM pushed_statement_writes w WHERE w.chunk_id = c.id)
     ORDER BY c.superseded_at DESC LIMIT 1";

/// Named entities recorded in the previous version: canonical key → entity_id still alive (not merged away); with no previous version this is an empty table
pub async fn carried_entities(
    pool: &PgPool,
    document_id: Uuid,
    chunk_id: Uuid,
) -> AppResult<HashMap<String, Uuid>> {
    let remembered: Vec<(String, Uuid)> = sqlx::query_as(&format!(
        "SELECT h.key, h.entity_id FROM pushed_entity_handles h
         JOIN entities e ON e.id = h.entity_id
         WHERE h.chunk_id = ({PREVIOUS_CHUNK_SQL}) AND e.merged_into IS NULL"
    ))
    .bind(document_id)
    .bind(chunk_id)
    .fetch_all(pool)
    .await?;
    Ok(remembered.into_iter().collect())
}

/// Carries over facts from the previous version: the most recent superseded chunk in the same document that was extracted and had statements recorded is paired by canonical key (identical keys are paired
/// one by one in their original order), and statements that are paired and whose facts are still alive move their facts, evidence and role words onto the new chunk, and record for the new chunk
/// the same fact. Returns the original positions of the carried-over statements in the chunk and their facts; with no previous version this is an empty table
pub async fn carry_over(
    pool: &PgPool,
    document_id: Uuid,
    chunk_id: Uuid,
    keys: &[String],
) -> AppResult<HashMap<usize, Uuid>> {
    let remembered: Vec<(Uuid, String, Uuid)> = sqlx::query_as(&format!(
        "SELECT w.chunk_id, w.key, w.fact_id FROM pushed_statement_writes w
         JOIN facts f ON f.id = w.fact_id
         WHERE w.chunk_id = ({PREVIOUS_CHUNK_SQL}) AND f.invalidated_at IS NULL
         ORDER BY w.ord"
    ))
    .bind(document_id)
    .bind(chunk_id)
    .fetch_all(pool)
    .await?;
    let Some(&(previous, _, _)) = remembered.first() else {
        return Ok(HashMap::new());
    };
    let mut available: HashMap<&str, VecDeque<Uuid>> = HashMap::new();
    for (_, key, fact_id) in &remembered {
        available.entry(key).or_default().push_back(*fact_id);
    }
    let mut reused: Vec<(usize, &str, Uuid)> = Vec::new();
    for (raw_index, key) in keys.iter().enumerate() {
        if let Some(fact_id) = available
            .get_mut(key.as_str())
            .and_then(VecDeque::pop_front)
        {
            reused.push((raw_index, key, fact_id));
        }
    }
    if reused.is_empty() {
        return Ok(HashMap::new());
    }
    let mut tx = pool.begin().await?;
    // Lock the statements to reuse `FOR SHARE` and keep only those still live: a close in progress
    // locks a statement `FOR NO KEY UPDATE` and no longer waits for this transaction's foreign key
    // checks (RC-018), so without this the evidence and memo copied here could land on a statement
    // the close voided meanwhile. `SKIP LOCKED`: a statement another transaction is closing or
    // moving (an entity merge) is not reused rather than waited for, so this never waits while
    // holding another statement's lock. A statement dropped here is written anew by the extraction.
    let candidates: Vec<Uuid> = reused.iter().map(|(_, _, fact_id)| *fact_id).collect();
    let live: HashSet<Uuid> = sqlx::query_scalar(
        "SELECT id FROM facts WHERE id = ANY($1) AND invalidated_at IS NULL FOR SHARE SKIP LOCKED",
    )
    .bind(&candidates)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .collect();
    reused.retain(|(_, _, fact_id)| live.contains(fact_id));
    if reused.is_empty() {
        return Ok(HashMap::new());
    }
    let fact_ids: Vec<Uuid> = reused.iter().map(|(_, _, fact_id)| *fact_id).collect();
    sqlx::query(
        "INSERT INTO fact_evidence (fact_id, chunk_id, quote, proposed_predicate, document_id,
                                    doc_version, quote_start, quote_end)
         SELECT fe.fact_id, $1, fe.quote, fe.proposed_predicate, c.document_id, c.doc_version,
                fe.quote_start, fe.quote_end
         FROM fact_evidence fe JOIN chunks c ON c.id = $1
         WHERE fe.chunk_id = $2 AND fe.fact_id = ANY($3)
         ON CONFLICT (fact_id, chunk_id) DO NOTHING",
    )
    .bind(chunk_id)
    .bind(previous)
    .bind(&fact_ids)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO statement_qualifiers (fact_id, role, value, entity_id, chunk_id)
         SELECT fact_id, role, value, entity_id, $1
         FROM statement_qualifiers WHERE chunk_id = $2 AND fact_id = ANY($3)
         ON CONFLICT (fact_id, role, chunk_id) DO NOTHING",
    )
    .bind(chunk_id)
    .bind(previous)
    .bind(&fact_ids)
    .execute(&mut *tx)
    .await?;
    for (raw_index, key, fact_id) in &reused {
        sqlx::query(
            "INSERT INTO pushed_statement_writes (chunk_id, ord, key, fact_id)
             VALUES ($1, $2, $3, $4) ON CONFLICT (chunk_id, ord) DO NOTHING",
        )
        .bind(chunk_id)
        .bind(*raw_index as i32)
        .bind(*key)
        .bind(fact_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(reused
        .iter()
        .map(|(raw_index, _, fact_id)| (*raw_index, *fact_id))
        .collect())
}

/// Whether a later version of chunk `c`'s document is one [`PREVIOUS_CHUNK_SQL`] can return: superseded
/// after `c`, extracted, with statements recorded. Then no re-push reads `c`'s memo again.
const HAS_LATER_PREVIOUS_SQL: &str = "EXISTS (SELECT 1 FROM chunks p
     WHERE p.document_id = c.document_id AND p.superseded_at > c.superseded_at
       AND p.extracted_at IS NOT NULL
       AND EXISTS (SELECT 1 FROM pushed_statement_writes w WHERE w.chunk_id = p.id))";

/// How many superseded chunks of a base one page of [`forget_older_in_base`] reads.
const SWEEP_PAGE: i64 = 2_000;

/// Drops the memos of a document's versions older than its previous one and returns how many
/// rows went. The live chunks and the previous version keep theirs, so the next re-push carries
/// over exactly what it would have. A deleted document is left whole, as a restore makes its
/// chunks live again.
pub async fn forget_older(pool: &PgPool, document_id: Uuid) -> AppResult<u64> {
    let mut tx = pool.begin().await?;
    // FOR SHARE holds off a soft delete (which supersedes the live chunks, so the previous version
    // would look older than it is) and a purge (which would meet this halfway through its cascade).
    let live: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM documents WHERE id = $1 AND deleted_at IS NULL FOR SHARE",
    )
    .bind(document_id)
    .fetch_optional(&mut *tx)
    .await?;
    if live.is_none() {
        return Ok(0);
    }
    let older: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT c.id FROM chunks c
          WHERE c.document_id = $1 AND c.superseded_at IS NOT NULL
            AND (EXISTS (SELECT 1 FROM pushed_statement_writes w WHERE w.chunk_id = c.id)
                 OR EXISTS (SELECT 1 FROM pushed_entity_handles h WHERE h.chunk_id = c.id))
            AND {HAS_LATER_PREVIOUS_SQL}"
    ))
    .persistent(false)
    .bind(document_id)
    .fetch_all(&mut *tx)
    .await?;
    if older.is_empty() {
        return Ok(0);
    }
    let mut forgotten = 0;
    // In the order a chunk's deletion cascades into them, so this and a purge take rows in one order.
    for table in ["pushed_statement_writes", "pushed_entity_handles"] {
        forgotten += sqlx::query(&format!("DELETE FROM {table} WHERE chunk_id = ANY($1)"))
            .bind(&older)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    }
    tx.commit().await?;
    Ok(forgotten)
}

/// [`forget_older`] for every document of the base that still holds such a memo: the documents
/// no push reaches any more. One pass over the base's superseded chunks, oldest first, a
/// document at a time; a base with nothing to forget costs the pass and writes nothing.
/// Returns how many rows went.
pub async fn forget_older_in_base(pool: &PgPool, kb_id: Uuid) -> AppResult<u64> {
    let mut forgotten = 0;
    let mut after: Option<(chrono::DateTime<chrono::Utc>, Uuid)> = None;
    loop {
        let page: Vec<(Uuid, chrono::DateTime<chrono::Utc>, Uuid, bool)> =
            sqlx::query_as(&format!(
                "SELECT c.id, c.superseded_at, c.document_id,
                        (EXISTS (SELECT 1 FROM pushed_statement_writes w WHERE w.chunk_id = c.id)
                         OR EXISTS (SELECT 1 FROM pushed_entity_handles h WHERE h.chunk_id = c.id))
                        AND {HAS_LATER_PREVIOUS_SQL}
                   FROM chunks c
                  WHERE c.kb_id = $1 AND c.superseded_at IS NOT NULL
                    AND ($2::timestamptz IS NULL OR (c.superseded_at, c.id) > ($2, $3))
                  ORDER BY c.superseded_at, c.id LIMIT $4"
            ))
            .persistent(false)
            .bind(kb_id)
            .bind(after.map(|(at, _)| at))
            .bind(after.map(|(_, id)| id))
            .bind(SWEEP_PAGE)
            .fetch_all(pool)
            .await?;
        let Some(&(last, last_at, _, _)) = page.last() else {
            return Ok(forgotten);
        };
        after = Some((last_at, last));
        let mut seen = std::collections::HashSet::new();
        for (_, _, document_id, forgettable) in page {
            if forgettable && seen.insert(document_id) {
                forgotten += forget_older(pool, document_id).await?;
            }
        }
    }
}
