//! The part of a typed recompute that reads only what changed (RC-058).
//!
//! A full recompute cleans up the sources of every live typed row of its base and syncs every row's witness. What
//! those depend on changes in a few places, and migration 9031 records each change in `typed_recompute_marks` as it
//! happens. A marked recompute works out which statements and typed rows the marks reach and does the cleanup and
//! the sync for those alone. A full recompute still runs once a night per base, and as a base's first run after the
//! migration, and takes what no mark records.

use sqlx::{Postgres, Transaction};
use utopia_core::AppResult;
use uuid::Uuid;

/// What a marked recompute reaches from the marks of its base, read once at its start.
#[derive(Debug, Default)]
pub(crate) struct Reach {
    /// The highest mark the run read: the run deletes the base's marks up to here, and leaves the ones written since.
    pub upto: Option<i64>,
    /// Open statements whose sources are checked again and whose followers' witnesses are synced.
    pub statements: Vec<Uuid>,
    /// Typed rows that lost a source outside a recompute: retired here if none is left.
    pub rows: Vec<Uuid>,
}

/// Whether the base has had its first full recompute since migration 9031. Marks exist only from then on, so
/// until it has, a run covers the whole base.
pub(crate) async fn had_full_run(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
) -> AppResult<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM typed_recompute_full WHERE kb_id = $1)")
            .persistent(false)
            .bind(kb_id)
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// The statements and rows the base's marks reach (RC-058):
///
/// - a marked statement ('s') itself;
/// - for a marked entity ('e'), the live open statements it is the subject or the object of, read through
///   `facts_live_subject_idx` and `facts_live_object_idx`;
/// - for a marked relation ('r'), the source statements of the live typed rows of that predicate, read through
///   `facts_live_predicate_idx` and the key of `typed_fact_sources`;
/// - a marked typed row ('t') as a row.
pub(crate) async fn reach(tx: &mut Transaction<'_, Postgres>, kb_id: Uuid) -> AppResult<Reach> {
    let Some(upto) = reach_upto(tx, kb_id).await? else {
        return Ok(Reach::default());
    };
    let statements: Vec<Uuid> = sqlx::query_scalar(
        "WITH marks AS MATERIALIZED (
             SELECT DISTINCT kind, id FROM typed_recompute_marks
              WHERE kb_id = $1 AND seq <= $2 AND kind IN ('s', 'e', 'r'))
         SELECT id FROM marks WHERE kind = 's'
         UNION
         SELECT s.id
           FROM marks m
          CROSS JOIN LATERAL (
                SELECT f.id FROM facts f
                 WHERE f.kb_id = $1 AND f.subject_id = m.id AND f.invalidated_at IS NULL AND f.layer = 'open'
                UNION ALL
                SELECT f.id FROM facts f
                 WHERE f.kb_id = $1 AND f.object_id = m.id AND f.invalidated_at IS NULL AND f.layer = 'open') s
          WHERE m.kind = 'e'
         UNION
         SELECT ts.statement_id
           FROM marks m
           JOIN facts t ON t.kb_id = $1 AND t.predicate_id = m.id AND t.invalidated_at IS NULL
           JOIN typed_fact_sources ts ON ts.fact_id = t.id
          WHERE m.kind = 'r'",
    )
    .persistent(false)
    .bind(kb_id)
    .bind(upto)
    .fetch_all(&mut **tx)
    .await?;
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT id FROM typed_recompute_marks WHERE kb_id = $1 AND seq <= $2 AND kind = 't'",
    )
    .persistent(false)
    .bind(kb_id)
    .bind(upto)
    .fetch_all(&mut **tx)
    .await?;
    Ok(Reach {
        upto: Some(upto),
        statements,
        rows,
    })
}

/// The base's highest mark: a full run reaches everything up to it, and deletes those marks (RC-058).
pub(crate) async fn reach_upto(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
) -> AppResult<Option<i64>> {
    Ok(
        sqlx::query_scalar("SELECT max(seq) FROM typed_recompute_marks WHERE kb_id = $1")
            .persistent(false)
            .bind(kb_id)
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// Deletes the base's marks up to `upto`, the ones the run read. A mark written meanwhile has a higher `seq` and
/// stays for the next run.
pub(crate) async fn forget_marks(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    upto: Option<i64>,
) -> AppResult<()> {
    if let Some(upto) = upto {
        sqlx::query("DELETE FROM typed_recompute_marks WHERE kb_id = $1 AND seq <= $2")
            .persistent(false)
            .bind(kb_id)
            .bind(upto)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Records that the base had a full recompute, so its next runs read marks.
pub(crate) async fn record_full_run(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO typed_recompute_full (kb_id) VALUES ($1)
         ON CONFLICT (kb_id) DO UPDATE SET completed_at = now()",
    )
    .persistent(false)
    .bind(kb_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Step 2 for the reached rows: voids the live computed typed rows among `rows`, and among the rows that follow
/// `statements`, that have no source left. Returns how many it voided.
pub(crate) async fn retire_reached(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    statements: &[Uuid],
    rows: &[Uuid],
) -> AppResult<u64> {
    if statements.is_empty() && rows.is_empty() {
        return Ok(0);
    }
    Ok(sqlx::query(
        "WITH reached AS MATERIALIZED (
             SELECT unnest($3::uuid[]) AS id
             UNION
             SELECT ts.fact_id FROM typed_fact_sources ts WHERE ts.statement_id = ANY($2)
             UNION
             SELECT i.fact_id FROM implied_fact_sources i WHERE i.statement_id = ANY($2))
         UPDATE facts t
            SET invalidated_at = now()
           FROM reached r
          WHERE t.id = r.id AND t.kb_id = $1 AND t.layer = 'typed' AND t.invalidated_at IS NULL
            AND (t.from_statement_id IS NOT NULL OR t.implied)
            AND NOT EXISTS (SELECT 1 FROM typed_fact_sources src WHERE src.fact_id = t.id)
            AND NOT EXISTS (SELECT 1 FROM implied_fact_sources i WHERE i.fact_id = t.id)",
    )
    .persistent(false)
    .bind(kb_id)
    .bind(statements)
    .bind(rows)
    .execute(&mut **tx)
    .await?
    .rows_affected())
}
