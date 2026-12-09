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

/// [`remember_entity`] for many named entities at once, `(key, entity_id)` each: the ones a re-push carried over (RC-047).
pub async fn remember_entities(
    pool: &PgPool,
    chunk_id: Uuid,
    entities: &[(String, Uuid)],
) -> AppResult<()> {
    if entities.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO pushed_entity_handles (chunk_id, key, entity_id)
         SELECT $1, e.key, e.entity_id FROM unnest($2::text[], $3::uuid[]) AS e(key, entity_id)
         ON CONFLICT (chunk_id, key) DO NOTHING",
    )
    .bind(chunk_id)
    .bind(entities.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>())
    .bind(entities.iter().map(|(_, e)| *e).collect::<Vec<_>>())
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

/// Named entities recorded in the previous version, and the chunk they were recorded on (where the evidence of their names sits)
#[derive(Debug, Default)]
pub struct CarriedEntities {
    /// The previous version's chunk; `None` when nothing is carried
    pub from: Option<Uuid>,
    /// Canonical key → entity_id still alive (not merged away)
    pub by_key: HashMap<String, Uuid>,
}

/// Named entities recorded in the previous version: canonical key → entity_id still alive (not merged away); with no previous version this is an empty table
pub async fn carried_entities(
    pool: &PgPool,
    document_id: Uuid,
    chunk_id: Uuid,
) -> AppResult<CarriedEntities> {
    let remembered: Vec<(Uuid, String, Uuid)> = sqlx::query_as(&format!(
        "SELECT h.chunk_id, h.key, h.entity_id FROM pushed_entity_handles h
         JOIN entities e ON e.id = h.entity_id
         WHERE h.chunk_id = ({PREVIOUS_CHUNK_SQL}) AND e.merged_into IS NULL"
    ))
    .bind(document_id)
    .bind(chunk_id)
    .fetch_all(pool)
    .await?;
    Ok(CarriedEntities {
        from: remembered.first().map(|(from, _, _)| *from),
        by_key: remembered
            .into_iter()
            .map(|(_, key, entity)| (key, entity))
            .collect(),
    })
}

/// The moves of a carry-over, after a `live` CTE that holds the statements being carried and with `$1` the new chunk and `$2` the
/// previous one (RC-046): a move is a delete on the previous chunk and an insert on the new one in one statement. An insert that finds
/// the row already there (an interrupted attempt, or a materialization that copied it first) keeps that row, and the old one goes either
/// way. The rows of the typed rows that follow a statement are their copies of its rows ([`crate::materialize`]), so they move with them
const MOVE_CTES: &str = "following AS (
                 SELECT live.id AS fact_id FROM live
                 UNION
                 SELECT s.fact_id FROM live JOIN typed_fact_sources s ON s.statement_id = live.id
                 UNION
                 SELECT s.fact_id FROM live JOIN implied_fact_sources s ON s.statement_id = live.id
             ), old_evidence AS (
                 DELETE FROM fact_evidence fe USING following
                  WHERE fe.fact_id = following.fact_id AND fe.chunk_id = $2
                 RETURNING fe.*
             ), evidence AS (
                 INSERT INTO fact_evidence (fact_id, chunk_id, quote, proposed_predicate,
                                            document_id, doc_version, quote_start, quote_end,
                                            attested_at, attested_by)
                 SELECT fe.fact_id, $1, fe.quote, fe.proposed_predicate, c.document_id,
                        c.doc_version, fe.quote_start, fe.quote_end, fe.attested_at, fe.attested_by
                   FROM old_evidence fe JOIN chunks c ON c.id = $1
                 ON CONFLICT (fact_id, chunk_id) DO UPDATE
                   SET attested_by = CASE WHEN fact_evidence.attested_at IS NULL THEN EXCLUDED.attested_by
                                          ELSE fact_evidence.attested_by END,
                       attested_at = COALESCE(fact_evidence.attested_at, EXCLUDED.attested_at)
             ), old_roles AS (
                 DELETE FROM statement_qualifiers q USING following
                  WHERE q.fact_id = following.fact_id AND q.chunk_id = $2
                 RETURNING q.*
             ), roles AS (
                 INSERT INTO statement_qualifiers (fact_id, role, value, entity_id, chunk_id)
                 SELECT q.fact_id, q.role, q.value, q.entity_id, $1 FROM old_roles q
                 ON CONFLICT (fact_id, role, chunk_id) DO NOTHING";

/// Carries over facts from the previous version: the most recent superseded chunk in the same document that was extracted and had statements recorded is paired by canonical key (identical keys are paired
/// one by one in their original order), and statements that are paired and whose facts are still alive move their facts, evidence and role words onto the new chunk, and record for the new chunk
/// the same fact. Returns the original positions of the carried-over statements in the chunk and their facts; with no previous version this is an empty table
///
/// **The evidence moves, it is not copied** (RC-046). The statement's evidence row and role words on the previous chunk, and the copies the
/// typed rows that follow it took of them, leave that chunk and land on the new one, witness included. Before, each re-push copied them and
/// left the old rows behind, so an item with a few hundred statements gained a few hundred evidence rows per version for facts it did not
/// change. A statement the new version no longer states keeps its rows on the old chunk, which is what RC-006 closes it on
pub async fn carry_over(
    pool: &PgPool,
    document_id: Uuid,
    chunk_id: Uuid,
    keys: &[String],
) -> AppResult<HashMap<usize, Uuid>> {
    Ok(carry_over_counted(pool, document_id, chunk_id, keys)
        .await?
        .statements)
}

/// What [`carry_over_counted`] carried over, and what the document's earlier versions remembered (RC-048)
#[derive(Debug, Default)]
pub struct CarriedOver {
    /// Original position in the new chunk → the fact carried onto it
    pub statements: HashMap<usize, Uuid>,
    /// The facts the memos of the document's superseded chunks still hold, live or not; empty without a previous version
    pub earlier: Vec<Uuid>,
}

impl CarriedOver {
    /// Whether this re-push carried over every fact any earlier version of the document still remembers (RC-048). Then no
    /// statement of those versions can be resting only on a superseded chunk: each moved onto the new chunk. A remembered fact
    /// that is no longer live (a person rejected it, a close or a merge voided and rewrote it) is never carried, so the close
    /// runs and looks for what may have taken its place
    pub fn dropped_nothing(&self) -> bool {
        let carried: HashSet<&Uuid> = self.statements.values().collect();
        !self.earlier.is_empty() && self.earlier.iter().all(|f| carried.contains(f))
    }
}

/// The distinct facts the memos of document `$1`'s superseded chunks hold, other than chunk `$2`'s. Read through the
/// document's chunks (`chunks_document_idx`) and each chunk's memo (its primary key); only the versions [`forget_older`]
/// has not reached yet still have one, so this is the previous version's statements and, until the re-push after it,
/// the version before. The chunks are read first, on their own: joined in one step, the planner may weigh a memo of a
/// few hundred rows per chunk against a parallel scan of every chunk of the base, and pick the scan
const EARLIER_FACTS_SQL: &str = "WITH older AS MATERIALIZED (
         SELECT c.id FROM chunks c
          WHERE c.document_id = $1 AND c.id <> $2 AND c.superseded_at IS NOT NULL)
     SELECT DISTINCT w.fact_id FROM older JOIN pushed_statement_writes w ON w.chunk_id = older.id";

/// [`carry_over`], also answering the facts the document's earlier versions remember (RC-048)
pub async fn carry_over_counted(
    pool: &PgPool,
    document_id: Uuid,
    chunk_id: Uuid,
    keys: &[String],
) -> AppResult<CarriedOver> {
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
        return Ok(CarriedOver::default());
    };
    // Read before anything moves or is forgotten: this round's own `forget_older` runs after the carry-over
    let earlier: Vec<Uuid> = sqlx::query_scalar(EARLIER_FACTS_SQL)
        .bind(document_id)
        .bind(chunk_id)
        .fetch_all(pool)
        .await?;
    let counted = |statements| CarriedOver {
        statements,
        earlier,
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
        return Ok(counted(HashMap::new()));
    }
    // First all of them in one statement (RC-047): the statements nobody holds right now are locked, moved and remembered
    // together, so an item that changed a few lines out of a few hundred costs one round trip here instead of one per statement.
    // `SKIP LOCKED` leaves a statement a close or a merge holds to the one-at-a-time step below, which waits for it as before
    let mut carried: HashMap<usize, Uuid> = HashMap::new();
    let in_bulk: Vec<Uuid> = sqlx::query_scalar(&format!(
        "WITH pairs AS (
             SELECT * FROM unnest($3::int[], $4::text[], $5::uuid[]) AS p(ord, key, fact_id)
         ), live AS (
             SELECT f.id FROM facts f
              WHERE f.id IN (SELECT fact_id FROM pairs) AND f.invalidated_at IS NULL
              ORDER BY f.id
                FOR SHARE SKIP LOCKED
         ), {MOVE_CTES}
         ), memo AS (
             INSERT INTO pushed_statement_writes (chunk_id, ord, key, fact_id)
             SELECT $1, p.ord, p.key, p.fact_id FROM pairs p JOIN live ON live.id = p.fact_id
             ON CONFLICT (chunk_id, ord) DO NOTHING
         )
         SELECT id FROM live"
    ))
    .bind(chunk_id)
    .bind(previous)
    .bind(reused.iter().map(|(i, _, _)| *i as i32).collect::<Vec<_>>())
    .bind(reused.iter().map(|(_, k, _)| *k).collect::<Vec<_>>())
    .bind(reused.iter().map(|(_, _, f)| *f).collect::<Vec<_>>())
    .fetch_all(pool)
    .await?;
    let in_bulk: HashSet<Uuid> = in_bulk.into_iter().collect();
    reused.retain(|(raw_index, _, fact_id)| {
        if in_bulk.contains(fact_id) {
            carried.insert(*raw_index, *fact_id);
            false
        } else {
            true
        }
    });
    // The rest one statement at a time, locked `FOR SHARE` before anything is copied onto it: a close in
    // progress locks a statement `FOR NO KEY UPDATE` and no longer waits for the foreign key checks
    // of the copy (RC-018), so the lock is what makes this wait for it; a statement the close
    // voided is not reused and is written anew by the extraction. One SQL statement per statement
    // to reuse, holding one statement's lock at a time, so it never waits for a second one and
    // cannot deadlock with an entity merge, which moves statements in its own order.
    for (raw_index, key, fact_id) in &reused {
        let reused_it: bool = sqlx::query_scalar(&format!(
            "WITH live AS (
                 SELECT id FROM facts WHERE id = $3 AND invalidated_at IS NULL FOR SHARE
             ), {MOVE_CTES}
             ), memo AS (
                 INSERT INTO pushed_statement_writes (chunk_id, ord, key, fact_id)
                 SELECT $1, $4, $5, live.id FROM live
                 ON CONFLICT (chunk_id, ord) DO NOTHING
             )
             SELECT EXISTS (SELECT 1 FROM live)"
        ))
        .bind(chunk_id)
        .bind(previous)
        .bind(fact_id)
        .bind(*raw_index as i32)
        .bind(*key)
        .fetch_one(pool)
        .await?;
        if reused_it {
            carried.insert(*raw_index, *fact_id);
        }
    }
    Ok(counted(carried))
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
