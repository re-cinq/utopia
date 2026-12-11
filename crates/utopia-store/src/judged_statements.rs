//! Which open statements the phrase aligner judges on a base that has a structured source (RC-056).
//!
//! A structured source is a `statements` source that has not opted in with `{"align_phrases": true}`
//! ([`STRUCTURED_SOURCE_SQL`]). The aligner does not judge a statement whose evidence comes only from such sources.
//! Reading that off the evidence when the signatures are counted reads every evidence row of the base, so it is
//! recorded when the evidence is written: `judged_statements` has one row per open statement with evidence from a
//! source the aligner reads (migration 9030, a trigger on `fact_evidence`). `phrase_bindings::signatures_to_judge`
//! joins it by key.
//!
//! This module does what the trigger cannot: it marks the statements written before the migration, and follows a
//! source whose switch changes. Both walk documents in batches and commit each batch, as a job that queues its own
//! continuation ([`run_job`]). Until a base's first walk has finished, and while a walk for it is queued or running,
//! the aligner waits ([`aligner_waits`]).

use sqlx::PgPool;
use std::time::{Duration, Instant};
use utopia_core::AppResult;
use uuid::Uuid;

/// A source whose statements the aligner does not judge: a `statements` source that has not opted in with
/// `{"align_phrases": true}`. `$so` is the alias of a `sources` row. `Source::phrases_are_judged` (utopia-core)
/// decides the same thing, and so does the trigger of migration 9030; changing one means changing all three.
pub(crate) const STRUCTURED_SOURCE_SQL: &str =
    "$so.kind = 'statements' AND $so.config->'align_phrases' IS DISTINCT FROM 'true'::jsonb";

pub(crate) fn structured_source_sql(alias: &str) -> String {
    STRUCTURED_SOURCE_SQL.replace("$so", alias)
}

/// The job that walks a base's documents and marks, or unmarks, the statements they are evidence for. The payload
/// carries `kb_id`; `source_id` when only one source is walked; `unmark` when that source stopped being judged;
/// `after` when it continues an earlier run.
pub const MARK_KIND: &str = "mark_judged_statements";

/// Documents one batch takes, in one transaction.
pub const DOCUMENTS_PER_BATCH: i64 = 200;

/// How long one job walks before it queues its continuation, so no single job holds a worker slot for a whole base.
pub const WALK_BUDGET: Duration = Duration::from_secs(60);

/// Whether the base has a structured source. Only such a base reads its signatures against the marks.
pub async fn has_structured_source(pool: &PgPool, kb_id: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM sources so WHERE so.kb_id = $1 AND {})",
        structured_source_sql("so")
    ))
    .bind(kb_id)
    .fetch_one(pool)
    .await?)
}

/// Whether the statements this base had before migration 9030 are marked.
pub async fn backfilled(pool: &PgPool, kb_id: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM judged_statement_backfills WHERE kb_id = $1)",
    )
    .bind(kb_id)
    .fetch_one(pool)
    .await?)
}

/// Whether the aligner has to wait before it reads this base's signatures: the base has a structured source and its
/// marks are not complete, because a walk is queued or running or because the first walk has not run. In the second
/// case the walk is queued here. A base without a structured source never waits: all its statements are judged.
pub async fn aligner_waits(pool: &PgPool, kb_id: Uuid) -> AppResult<bool> {
    if !has_structured_source(pool, kb_id).await? {
        return Ok(false);
    }
    if crate::jobs::pending_for_kb(pool, MARK_KIND, kb_id).await? {
        return Ok(true);
    }
    if backfilled(pool, kb_id).await? {
        return Ok(false);
    }
    crate::jobs::enqueue_unless_queued(pool, MARK_KIND, serde_json::json!({ "kb_id": kb_id }))
        .await?;
    Ok(true)
}

/// What one walk covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Walk {
    pub kb_id: Uuid,
    /// Only this source's documents; `None` walks every document of the base (the first walk)
    pub source_id: Option<Uuid>,
    /// The source stopped being judged: take the marks back from the statements nothing else the aligner reads says
    pub unmark: bool,
}

impl Walk {
    fn payload(&self, after: Option<Uuid>) -> serde_json::Value {
        let mut payload = serde_json::json!({ "kb_id": self.kb_id });
        if let Some(source_id) = self.source_id {
            payload["source_id"] = serde_json::json!(source_id);
        }
        if self.unmark {
            payload["unmark"] = serde_json::json!(true);
        }
        if let Some(after) = after {
            payload["after"] = serde_json::json!(after);
        }
        payload
    }
}

/// The documents of one batch, in id order: of the base, after the cursor, of the one source if one is named. A walk
/// that marks takes only documents of sources the aligner reads (a document without a source is one).
fn batch_sql(unmark: bool) -> String {
    let judged_only = if unmark {
        String::new()
    } else {
        format!(
            "AND NOT EXISTS (SELECT 1 FROM sources so WHERE so.id = d.source_id AND {})",
            structured_source_sql("so")
        )
    };
    format!(
        "SELECT d.id FROM documents d
          WHERE d.kb_id = $1 AND ($2::uuid IS NULL OR d.source_id = $2) AND ($3::uuid IS NULL OR d.id > $3)
            {judged_only}
          ORDER BY d.id LIMIT $4"
    )
}

/// Marks the open statements the batch's documents are evidence for. The evidence is read by its document
/// (`fact_evidence_document_idx`), each statement by its key.
const MARK_SQL: &str = "INSERT INTO judged_statements (kb_id, fact_id)
     SELECT DISTINCT f.kb_id, f.id
       FROM fact_evidence fe
       JOIN facts f ON f.id = fe.fact_id AND f.layer = 'open'
      WHERE fe.document_id = ANY($1)
     ON CONFLICT DO NOTHING";

/// Takes the mark back from the statements the batch's documents are evidence for, unless a document of a source
/// the aligner reads still says them. Run after the source's switch is committed, so its own documents no longer count.
fn unmark_sql() -> String {
    format!(
        "DELETE FROM judged_statements j
          WHERE j.kb_id = $2
            AND j.fact_id = ANY (ARRAY(SELECT DISTINCT fe.fact_id FROM fact_evidence fe
                                        WHERE fe.document_id = ANY($1)))
            AND NOT EXISTS (
                SELECT 1 FROM fact_evidence o
                  JOIN documents od ON od.id = o.document_id
                 WHERE o.fact_id = j.fact_id
                   AND NOT EXISTS (SELECT 1 FROM sources so WHERE so.id = od.source_id AND {}))",
        structured_source_sql("so")
    )
}

/// Walks from `after` for at most `budget`, one committed batch at a time. Returns the last document covered when
/// documents are left, `None` when the walk reached the end. Every batch can be repeated: a mark that exists is kept,
/// a mark already taken back is gone.
pub async fn walk(
    pool: &PgPool,
    walk: Walk,
    mut after: Option<Uuid>,
    budget: Duration,
) -> AppResult<Option<Uuid>> {
    let started = Instant::now();
    let batch_sql = batch_sql(walk.unmark);
    let unmark_sql = unmark_sql();
    loop {
        let mut tx = pool.begin().await?;
        // The switches of the base's statements sources hold still for this batch: a change waits for its commit, and
        // the walk queued with that change comes after it (`switch_changed`)
        sqlx::query(
            "SELECT pg_advisory_xact_lock_shared(hashtextextended('judged_statements:' || s.id::text, 0))
               FROM (SELECT id FROM sources WHERE kb_id = $1 AND kind = 'statements' ORDER BY id) s",
        )
        .bind(walk.kb_id)
        .execute(&mut *tx)
        .await?;
        let documents: Vec<Uuid> = sqlx::query_scalar(&batch_sql)
            .bind(walk.kb_id)
            .bind(walk.source_id)
            .bind(after)
            .bind(DOCUMENTS_PER_BATCH)
            .fetch_all(&mut *tx)
            .await?;
        let Some(last) = documents.last().copied() else {
            return Ok(None);
        };
        if walk.unmark {
            sqlx::query(&unmark_sql)
                .bind(&documents)
                .bind(walk.kb_id)
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query(MARK_SQL)
                .bind(&documents)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        after = Some(last);
        if (documents.len() as i64) < DOCUMENTS_PER_BATCH {
            return Ok(None);
        }
        if started.elapsed() >= budget {
            return Ok(after);
        }
    }
}

/// One `mark_judged_statements` job: walks for [`WALK_BUDGET`], then queues its continuation or, at the end of a
/// base's first walk, records the base as marked. The continuation is queued before this job ends, so the aligner
/// never finds the base between two jobs with nothing pending.
pub async fn run_job(pool: &PgPool, payload: &serde_json::Value) -> AppResult<()> {
    run_job_within(pool, payload, WALK_BUDGET).await
}

/// The budget is a parameter so a test can see a walk hand over to its continuation.
pub async fn run_job_within(
    pool: &PgPool,
    payload: &serde_json::Value,
    budget: Duration,
) -> AppResult<()> {
    let id = |field: &str| -> Option<Uuid> {
        payload
            .get(field)
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
    };
    let kb_id = id("kb_id")
        .ok_or_else(|| utopia_core::AppError::Validation("the payload is missing kb_id".into()))?;
    let this = Walk {
        kb_id,
        source_id: id("source_id"),
        unmark: payload.get("unmark").and_then(|v| v.as_bool()) == Some(true),
    };
    if let Some(after) = walk(pool, this, id("after"), budget).await? {
        crate::jobs::enqueue(pool, MARK_KIND, this.payload(Some(after))).await?;
        return Ok(());
    }
    if this.source_id.is_none() {
        sqlx::query(
            "INSERT INTO judged_statement_backfills (kb_id) VALUES ($1) ON CONFLICT DO NOTHING",
        )
        .bind(kb_id)
        .execute(pool)
        .await?;
    }
    // Statements that are judged now and were not before wait for the aligner. Without a push or an ontology change
    // nothing else would start it, so the walk that marked them does
    if !this.unmark {
        crate::jobs::enqueue_unless_queued(
            pool,
            "align_phrases",
            serde_json::json!({ "kb_id": kb_id }),
        )
        .await?;
    }
    Ok(())
}

/// A statements source's switch changed, in the transaction that changes it: the walk over its documents is queued
/// with the change. Until that walk has run, the aligner waits for the base.
///
/// Takes the source's advisory lock, the one the trigger of migration 9030 takes shared before it reads the
/// switch: evidence being written under the old switch commits before the change does, so the walk sees it, and
/// evidence written later waits and reads the new switch.
pub async fn switch_changed(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
    source_id: Uuid,
    judged: bool,
) -> AppResult<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('judged_statements:' || $1::text, 0))",
    )
    .bind(source_id)
    .execute(&mut **tx)
    .await?;
    let walk = Walk {
        kb_id,
        source_id: Some(source_id),
        unmark: !judged,
    };
    crate::jobs::enqueue_with_max_attempts_tx(tx, MARK_KIND, walk.payload(None), 5).await?;
    Ok(())
}

/// A structured source is being deleted, in the transaction that deletes it. Its documents stay, without a source, and
/// so their statements are judged from now on (`documents.source_id` is set to NULL). They are found by a walk over
/// the whole base, queued with the deletion, since after it nothing names the source any more. Takes the source's
/// advisory lock as [`switch_changed`] does, so evidence the source is writing commits first and the walk sees it.
pub async fn structured_source_deleted(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
    source_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('judged_statements:' || $1::text, 0))",
    )
    .bind(source_id)
    .execute(&mut **tx)
    .await?;
    let walk = Walk {
        kb_id,
        source_id: None,
        unmark: false,
    };
    crate::jobs::enqueue_with_max_attempts_tx(tx, MARK_KIND, walk.payload(None), 5).await?;
    Ok(())
}

/// Runs the base's queued walks to their end, in this task instead of the worker's. For tests of what happens after
/// them; returns how many jobs ran.
#[doc(hidden)]
pub async fn work_off_queued(pool: &PgPool, kb_id: Uuid, budget: Duration) -> AppResult<usize> {
    let mut ran = 0;
    loop {
        let queued: Vec<(i64, serde_json::Value)> = sqlx::query_as(
            "SELECT id, payload FROM jobs
              WHERE kind = $1 AND status = 'queued' AND payload->>'kb_id' = $2 ORDER BY id",
        )
        .bind(MARK_KIND)
        .bind(kb_id.to_string())
        .fetch_all(pool)
        .await?;
        if queued.is_empty() {
            return Ok(ran);
        }
        for (id, payload) in queued {
            run_job_within(pool, &payload, budget).await?;
            sqlx::query("DELETE FROM jobs WHERE id = $1")
                .bind(id)
                .execute(pool)
                .await?;
            ran += 1;
        }
    }
}

#[cfg(test)]
#[path = "judged_statements_tests.rs"]
mod tests;
