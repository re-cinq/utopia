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
    /// The marks the run read, by `seq`: the run deletes exactly these. A mark another transaction committs after the
    /// read is not among them, even with a lower `seq` (it was assigned at insert, not at commit), so it stays.
    pub read: Vec<i64>,
    /// Open statements whose sources are checked again and whose followers' witnesses are synced.
    pub statements: Vec<Uuid>,
    /// Typed rows that lost a source outside a recompute, or came back to life: retired here if none is left.
    pub rows: Vec<Uuid>,
    /// The run read [`MARKS_PER_RUN`] marks and more may be left: it queues the next run.
    pub more: bool,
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

/// The most marks one marked run reads (RC-058). A large re-push or a backlog can leave millions; a run reads the
/// oldest this many and leaves the rest to the run it queues, so it holds a bounded set in memory, as a run writes a
/// bounded number of rows (RC-054).
pub(crate) const MARKS_PER_RUN: i64 = 100_000;

/// The base's oldest marks, at most `limit`: `(seq, kind, id)`.
async fn marks(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    limit: i64,
) -> AppResult<Vec<(i64, String, Uuid)>> {
    Ok(sqlx::query_as(
        "SELECT seq, kind::text, id FROM typed_recompute_marks WHERE kb_id = $1 ORDER BY seq LIMIT $2",
    )
    .persistent(false)
    .bind(kb_id)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?)
}

/// For a full run: the marks it covers, which it deletes. It reaches everything, so it needs nothing else.
pub(crate) async fn read_all(tx: &mut Transaction<'_, Postgres>, kb_id: Uuid) -> AppResult<Reach> {
    Ok(Reach {
        read: sqlx::query_scalar("SELECT seq FROM typed_recompute_marks WHERE kb_id = $1")
            .persistent(false)
            .bind(kb_id)
            .fetch_all(&mut **tx)
            .await?,
        ..Default::default()
    })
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
    let read = marks(tx, kb_id, MARKS_PER_RUN).await?;
    let more = read.len() as i64 >= MARKS_PER_RUN;
    let of = |kind: &str| -> Vec<Uuid> {
        let mut ids: Vec<Uuid> = read
            .iter()
            .filter(|(_, k, _)| k == kind)
            .map(|(_, _, id)| *id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    };
    let (marked, entities, relations, rows) = (of("s"), of("e"), of("r"), of("t"));
    let mut statements: Vec<Uuid> = if entities.is_empty() && relations.is_empty() {
        Vec::new()
    } else {
        sqlx::query_scalar(
            "SELECT f.id FROM facts f
              WHERE f.kb_id = $1 AND f.subject_id = ANY($2) AND f.invalidated_at IS NULL AND f.layer = 'open'
             UNION
             SELECT f.id FROM facts f
              WHERE f.kb_id = $1 AND f.object_id = ANY($2) AND f.invalidated_at IS NULL AND f.layer = 'open'
             UNION
             SELECT ts.statement_id
               FROM facts t JOIN typed_fact_sources ts ON ts.fact_id = t.id
              WHERE t.kb_id = $1 AND t.predicate_id = ANY($3) AND t.invalidated_at IS NULL",
        )
        .persistent(false)
        .bind(kb_id)
        .bind(&entities)
        .bind(&relations)
        .fetch_all(&mut **tx)
        .await?
    };
    statements.extend(marked);
    statements.sort_unstable();
    statements.dedup();
    Ok(Reach {
        read: read.into_iter().map(|(seq, _, _)| seq).collect(),
        statements,
        rows,
        more,
    })
}

/// Deletes the marks the run read, by their `seq`.
pub(crate) async fn forget_marks(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    read: &[i64],
) -> AppResult<()> {
    if !read.is_empty() {
        sqlx::query("DELETE FROM typed_recompute_marks WHERE kb_id = $1 AND seq = ANY($2)")
            .persistent(false)
            .bind(kb_id)
            .bind(read)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Takes the base row `FOR KEY SHARE` before a full run writes any fact (RC-058): a base delete holds that row and then
/// waits for the base's facts, so a full run that locked facts first and the base row last could deadlock with it.
/// `false` when the base is gone, and the run writes nothing.
pub(crate) async fn hold_base(tx: &mut Transaction<'_, Postgres>, kb_id: Uuid) -> AppResult<bool> {
    Ok(
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM knowledge_bases WHERE id = $1 FOR KEY SHARE")
            .persistent(false)
            .bind(kb_id)
            .fetch_optional(&mut **tx)
            .await?
            .is_some(),
    )
}

/// Records that the base had a full recompute, so its next runs read marks.
pub(crate) async fn record_full_run(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
) -> AppResult<()> {
    // Only while the base exists: the full run holds its row since its start ([`hold_base`]), so a base delete waits
    // for this commit, and a base deleted before the run has no row (no foreign key, as for the marks)
    sqlx::query(
        "INSERT INTO typed_recompute_full (kb_id)
         SELECT id FROM knowledge_bases WHERE id = $1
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
            AND NOT EXISTS (SELECT 1 FROM implied_fact_sources i WHERE i.fact_id = t.id)
            -- A row an edge set holds is the source's, whatever a statement did to it since (RC-055)
            AND NOT EXISTS (SELECT 1 FROM edge_set_members held WHERE held.fact_id = t.id)",
    )
    .persistent(false)
    .bind(kb_id)
    .bind(statements)
    .bind(rows)
    .execute(&mut **tx)
    .await?
    .rows_affected())
}
