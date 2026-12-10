//! Worker entry point. Commit one source window, including evidence, witnesses and its
//! cursor. A crash either rolls back that window or leaves the next delivery its successor.
use super::*;
use sqlx::{types::Json, Postgres, Transaction};

const PAGE: i64 = 256;

#[derive(Debug, PartialEq, Eq)]
pub enum BatchOutcome {
    /// The advisory lock is held, with no known live competing checkpoint.
    Busy,
    /// Another queued or running job owns this base's unfinished projection.
    Waiting,
    More,
    Done(Outcome),
}

#[derive(Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
enum Phase {
    Cleanup,
    Due,
    Phrase,
    Kind,
    Attest,
    Reconcile,
    Tidy,
    Done,
}

#[derive(sqlx::FromRow)]
struct Run {
    phase: Phase,
    after_id: Option<Uuid>,
    after_rule: Option<Uuid>,
    upper_id: Option<Uuid>,
    outcome: Json<Outcome>,
}

impl Run {
    fn advance(&mut self, phase: Phase) {
        self.phase = phase;
        self.after_id = None;
        self.after_rule = None;
        self.upper_id = None;
    }
}

/// How long one dispatch keeps committing pages before it returns its slot to the queue.
///
/// A page covers [`PAGE`] source rows and a parked job waits at least a second for its next
/// claim. One page per dispatch therefore caps a pass at [`PAGE`] rows a second: a base with
/// six million statements would need more than half a day for a pass that writes nothing.
/// Within the budget every page still commits with its checkpoint, so memory use and the
/// work lost to a crash stay those of a single page.
pub const DISPATCH_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

/// Commit pages for an actual queue row until the pass ends, another run holds the base, or
/// `budget` is used. The budget is checked after every committed page, so a dispatch commits
/// at least one page and overruns the budget by at most one page.
pub async fn try_materialize_batches(
    pool: &PgPool,
    kb_id: Uuid,
    job_id: i64,
    budget: std::time::Duration,
) -> AppResult<BatchOutcome> {
    let started = std::time::Instant::now();
    loop {
        match try_materialize_batch(pool, kb_id, job_id).await? {
            BatchOutcome::More if started.elapsed() < budget => {}
            outcome => return Ok(outcome),
        }
    }
}

/// Process one durable step for an actual queue row. Retrying a finished job returns the
/// original totals until that job is pruned. A different job starts a fresh pass.
pub async fn try_materialize_batch(
    pool: &PgPool,
    kb_id: Uuid,
    job_id: i64,
) -> AppResult<BatchOutcome> {
    let mut tx = pool.begin().await?;
    page_statement_timeout(&mut tx).await?;
    let acquired: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))",
    )
    .bind(kb_id.to_string())
    .fetch_one(&mut *tx)
    .await?;
    if !acquired {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM typed_materialize_runs r JOIN jobs j ON j.id=r.job_id
                 WHERE r.kb_id=$1 AND r.job_id<>$2 AND r.phase<>'done' AND j.status IN ('queued','running'))"
        ).bind(kb_id).bind(job_id).fetch_one(&mut *tx).await?;
        tx.rollback().await?;
        return Ok(if waiting {
            BatchOutcome::Waiting
        } else {
            BatchOutcome::Busy
        });
    }
    // Queue payloads can outlive their KB. Its cascading deletion already removed
    // all graph and staging rows, so there is no projection or copy left to deliver.
    let base: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM knowledge_bases WHERE id=$1 FOR KEY SHARE")
            .bind(kb_id)
            .fetch_optional(&mut *tx)
            .await?;
    if base.is_none() {
        tx.commit().await?;
        return Ok(BatchOutcome::Done(Outcome::default()));
    }
    let existing: Option<Run> = sqlx::query_as(
        "SELECT phase, after_id, after_rule, upper_id, outcome FROM typed_materialize_runs
          WHERE kb_id=$1 AND job_id=$2",
    )
    .bind(kb_id)
    .bind(job_id)
    .fetch_optional(&mut *tx)
    .await?;
    let mut run = if let Some(run) = existing {
        run
    } else {
        // Old drop aggregates can be discarded: their report has not been published.
        // The separate reconciliation queue survives a failed owner's job retention.
        let inherited: Option<Json<Outcome>> = sqlx::query_scalar(
            "DELETE FROM typed_materialize_runs r USING jobs j
             WHERE r.kb_id=$1 AND r.phase <> 'done' AND j.id=r.job_id AND j.status IN ('failed','done')
             RETURNING r.outcome"
        ).bind(kb_id).fetch_optional(&mut *tx).await?;
        let busy: bool = sqlx::query_scalar(
            "SELECT EXISTS (
            SELECT 1 FROM typed_materialize_runs WHERE kb_id=$1 AND phase <> 'done')",
        )
        .bind(kb_id)
        .fetch_one(&mut *tx)
        .await?;
        if busy {
            tx.rollback().await?;
            return Ok(BatchOutcome::Waiting);
        }
        // The abandoned job has committed graph writes but never published the graph event,
        // audit and errata requests. Its successor reports those writes with its own.
        let outcome = inherited.unwrap_or_else(|| Json(Outcome::default()));
        // New decisions must be able to enqueue a fresh sweep even if this delivery crashes
        // before the queue parks it for the next page. Ordinary producers dedupe by payload.
        sqlx::query(
            "UPDATE jobs SET payload = payload || '{\"materialize_continuation\":true}'::jsonb
            WHERE id=$1",
        )
        .bind(job_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO typed_materialize_runs (job_id,kb_id,phase,outcome) VALUES ($1,$2,'cleanup',$3)")
            .bind(job_id).bind(kb_id).bind(outcome).execute(&mut *tx).await?;
        Run {
            phase: Phase::Cleanup,
            after_id: None,
            after_rule: None,
            upper_id: None,
            outcome,
        }
    };
    if run.phase == Phase::Done {
        tx.commit().await?;
        return Ok(BatchOutcome::Done(run.outcome.0));
    }
    match run.phase {
        Phase::Reconcile => {
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT fact_id FROM typed_materialize_reconcile WHERE kb_id=$1 ORDER BY fact_id LIMIT $2",
            ).bind(kb_id).bind(PAGE).fetch_all(&mut *tx).await?;
            if !ids.is_empty() {
                let (report, timelines) =
                    crate::temporal::materialized_arrivals_tx(&mut tx, kb_id, &ids).await?;
                run.outcome.conflicts += report.conflicts;
                if !timelines.is_empty() {
                    let holders: Vec<_> = timelines.iter().map(|t| t.holder).collect();
                    let predicates: Vec<_> = timelines.iter().map(|t| t.predicate_id).collect();
                    let sides: Vec<_> = timelines
                        .iter()
                        .map(|t| t.side == crate::temporal::Uniqueness::ObjectSide)
                        .collect();
                    sqlx::query("INSERT INTO typed_materialize_timelines (kb_id,holder,predicate_id,object_side)
                        SELECT $1,* FROM unnest($2::uuid[],$3::uuid[],$4::boolean[]) ON CONFLICT DO NOTHING")
                        .bind(kb_id).bind(&holders).bind(&predicates).bind(&sides).execute(&mut *tx).await?;
                }
                sqlx::query(
                    "DELETE FROM typed_materialize_reconcile WHERE kb_id=$1 AND fact_id=ANY($2)",
                )
                .bind(kb_id)
                .bind(&ids)
                .execute(&mut *tx)
                .await?;
            }
            if ids.len() < PAGE as usize {
                run.advance(Phase::Tidy);
            }
        }
        Phase::Tidy => {
            if tidy_page(&mut tx, kb_id, &mut run.outcome).await? {
                publish_drops(&mut tx, kb_id, job_id).await?;
                // Store replayable graph results and hand the whole-base copy to its normal worker.
                run.outcome.provenance = ProvenanceCopy::More;
                run.advance(Phase::Done);
            }
        }
        _ => source_page(&mut tx, kb_id, job_id, &mut run).await?,
    }
    sqlx::query(
        "UPDATE typed_materialize_runs SET phase=$2, after_id=$3, after_rule=$4,
                  upper_id=$5, outcome=$6 WHERE job_id=$1",
    )
    .bind(job_id)
    .bind(run.phase)
    .bind(run.after_id)
    .bind(run.after_rule)
    .bind(run.upper_id)
    .bind(run.outcome)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(if run.phase == Phase::Done {
        BatchOutcome::Done(run.outcome.0)
    } else {
        BatchOutcome::More
    })
}

async fn source_page(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    job_id: i64,
    run: &mut Run,
) -> AppResult<()> {
    // Limit the input IDs *before* projecting wide fact columns, joins or rule fan-out.
    // Capturing the high-water mark lets a pass finish even during continuing imports.
    let (source, next) = match run.phase {
        Phase::Cleanup => ("facts WHERE kb_id=$1 AND layer='typed'", Phase::Due),
        Phase::Due => (
            "facts WHERE kb_id=$1 AND layer='open' AND invalidated_at IS NULL",
            Phase::Phrase,
        ),
        Phase::Phrase => (
            "facts WHERE kb_id=$1 AND layer='open' AND invalidated_at IS NULL",
            Phase::Kind,
        ),
        Phase::Kind => (
            "entities WHERE kb_id=$1 AND merged_into IS NULL",
            Phase::Attest,
        ),
        Phase::Attest => (
            "facts WHERE kb_id=$1 AND layer='typed' AND invalidated_at IS NULL",
            Phase::Reconcile,
        ),
        _ => unreachable!("not a source phase"),
    };
    if run.upper_id.is_none() {
        let prerequisite = match run.phase {
            Phase::Due => Some("SELECT EXISTS (SELECT 1 FROM phrase_bindings WHERE kb_id=$1 AND status='bound')"),
            Phase::Phrase => Some("SELECT EXISTS (SELECT 1 FROM implication_rules WHERE kb_id=$1 AND status='approved' AND trigger='phrase')"),
            Phase::Kind => Some("SELECT EXISTS (SELECT 1 FROM implication_rules WHERE kb_id=$1 AND status='approved' AND trigger='kind_word')"),
            _ => None,
        };
        if let Some(sql) = prerequisite {
            if !sqlx::query_scalar::<_, bool>(sql)
                .bind(kb_id)
                .fetch_one(&mut **tx)
                .await?
            {
                run.advance(next);
                return Ok(());
            }
        }
        run.upper_id =
            sqlx::query_scalar(&format!("SELECT id FROM {source} ORDER BY id DESC LIMIT 1"))
                .persistent(false)
                .bind(kb_id)
                .fetch_optional(&mut **tx)
                .await?;
    }
    // A non-null rule means that the last source had another possible rule after this page.
    let ids: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT id FROM {source} AND id <= $2 AND ($3::uuid IS NULL OR id > $3 OR ($4 AND id=$3))
            ORDER BY id LIMIT $5"
    ))
    .persistent(false)
    .bind(kb_id)
    .bind(run.upper_id)
    .bind(run.after_id)
    .bind(run.after_rule.is_some())
    .bind(PAGE)
    .fetch_all(&mut **tx)
    .await?;
    if ids.is_empty() {
        run.advance(next);
        return Ok(());
    }

    let mut written = Vec::new();
    let mut drops = UnreadableRows::default();
    let mut partial = None;
    match run.phase {
        Phase::Cleanup => run.outcome.retired += cleanup(tx, kb_id, Some(&ids)).await?,
        Phase::Due => {
            // phrase_bindings has one row per signature, hence at most one match per source.
            let rows: Vec<Due> = sqlx::query_as(&due_sql_for(true))
                .persistent(false)
                .bind(kb_id)
                .bind(&ids)
                .fetch_all(&mut **tx)
                .await?;
            for d in rows {
                apply_due(tx, kb_id, d, &mut run.outcome, &mut written, &mut drops).await?;
            }
        }
        Phase::Phrase | Phase::Kind => {
            let sql = if run.phase == Phase::Phrase {
                implied_statement_sql(
                    "AND s.id = ANY($2) AND ($4::uuid IS NULL OR (s.id,r.id)>($3,$4))",
                    "LIMIT $5",
                )
            } else {
                implied_entity_sql(
                    "AND e.id = ANY($2) AND ($4::uuid IS NULL OR (e.id,r.id)>($3,$4))",
                    "LIMIT $5",
                )
            };
            let rows: Vec<Implied> = sqlx::query_as(&sql)
                .persistent(false)
                .bind(kb_id)
                .bind(&ids)
                .bind(run.after_id)
                .bind(run.after_rule)
                .bind(PAGE)
                .fetch_all(&mut **tx)
                .await?;
            if rows.len() == PAGE as usize {
                let last = rows.last().expect("full implication page");
                partial = Some((last.statement.or(last.entity), Some(last.rule)));
            }
            for d in rows {
                run.outcome.implied +=
                    apply_implied(tx, kb_id, d, &mut written, &mut drops).await?;
            }
        }
        Phase::Attest => written = sync_typed_attestation(&mut **tx, kb_id, Some(&ids)).await?,
        _ => unreachable!("not a source phase"),
    }
    if !written.is_empty() {
        if run.phase != Phase::Attest {
            copy_written(tx, &written).await?;
            sync_typed_attestation(&mut **tx, kb_id, Some(&written)).await?;
        }
        sqlx::query(
            "INSERT INTO typed_materialize_reconcile (kb_id,fact_id)
            SELECT $1, f.id FROM facts f JOIN relation_types r ON r.id=f.predicate_id
             WHERE f.id=ANY($2) AND f.kb_id=$1 AND r.temporal='state'
               AND (r.functional OR (r.inverse_functional AND f.object_id IS NOT NULL))
            ON CONFLICT DO NOTHING",
        )
        .bind(kb_id)
        .bind(&written)
        .execute(&mut **tx)
        .await?;
    }
    stage_drops(tx, kb_id, job_id, drops).await?;
    if let Some((id, rule)) = partial {
        run.after_id = id;
        run.after_rule = rule;
    } else if ids.last() == run.upper_id.as_ref() || ids.len() < PAGE as usize {
        run.advance(next);
    } else {
        run.after_id = ids.last().copied();
        run.after_rule = None;
    }
    Ok(())
}

/// The arrival passes have now examined every queued fact. Only now may tidy replace the
/// observed rows. The acknowledgement shares the transaction with the resulting corrections.
async fn tidy_page(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    outcome: &mut Outcome,
) -> AppResult<bool> {
    use crate::temporal::{self, Timeline, Uniqueness};
    let rows: Vec<(Uuid,Uuid,bool,bool)> = sqlx::query_as(
        "WITH page AS (SELECT holder, predicate_id, object_side FROM typed_materialize_timelines
                         WHERE kb_id=$1 ORDER BY holder,predicate_id,object_side LIMIT 16),
         taken AS (DELETE FROM typed_materialize_timelines t USING page p
                    WHERE t.kb_id=$1 AND (t.holder,t.predicate_id,t.object_side)=(p.holder,p.predicate_id,p.object_side)
                    RETURNING t.holder,t.predicate_id,t.object_side)
         SELECT t.holder,t.predicate_id,t.object_side,r.functional AND r.inverse_functional
           FROM taken t JOIN relation_types r ON r.id=t.predicate_id AND r.kb_id=$1
          WHERE r.temporal='state' AND CASE WHEN t.object_side THEN r.inverse_functional ELSE r.functional END")
        .bind(kb_id).fetch_all(&mut **tx).await?;
    let timelines: Vec<_> = rows
        .into_iter()
        .map(|(holder, predicate_id, object_side, both_sides)| Timeline {
            holder,
            predicate_id,
            both_sides,
            side: if object_side {
                Uniqueness::ObjectSide
            } else {
                Uniqueness::SubjectSide
            },
        })
        .collect();
    temporal::lock_timelines(tx, kb_id, &timelines).await?;
    let report = temporal::tidy_timelines_tx(tx, kb_id, &timelines).await?;
    // A rewritten row inherits source links but its role words also need copying onto
    // the replacement itself. Publish them before this correction is visible.
    copy_written(tx, &report.corrected).await?;
    outcome.corrected += report.corrected.len() as u64;
    outcome.conflicts += report.conflicts;
    Ok(sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM typed_materialize_timelines WHERE kb_id=$1)",
    )
    .bind(kb_id)
    .fetch_one(&mut **tx)
    .await?)
}

async fn stage_drops(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    job_id: i64,
    mut drops: UnreadableRows,
) -> AppResult<()> {
    drops.flush(tx).await?;
    if drops.staged {
        // Keep only the earliest sample and a count per published document/detail.
        sqlx::query(&format!("{UNREADABLE_CANDIDATES}
            INSERT INTO typed_materialize_drops AS d (job_id, document_id, detail, first_statement, example, count)
            SELECT DISTINCT ON (document_id, detail) $2, document_id, detail, statement, example,
                   count(*) OVER (PARTITION BY document_id, detail) FROM candidates
            ORDER BY document_id, detail, statement
            ON CONFLICT (job_id, document_id, detail) DO UPDATE SET count=d.count+EXCLUDED.count,
              example=CASE WHEN EXCLUDED.first_statement<d.first_statement THEN EXCLUDED.example ELSE d.example END,
              first_statement=least(d.first_statement, EXCLUDED.first_statement)"))
            .persistent(false).bind(kb_id).bind(job_id).execute(&mut **tx).await?;
    }
    Ok(())
}

async fn publish_drops(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    job_id: i64,
) -> AppResult<()> {
    let reason = crate::extraction_drops::reason::ATTR_DATATYPE;
    crate::extraction_drops::replace_reason_tx(tx, kb_id, reason, &[]).await?;
    sqlx::query(
        "WITH staged AS (DELETE FROM typed_materialize_drops WHERE job_id=$3
                    RETURNING document_id, detail, example, count)
        INSERT INTO extraction_drops (kb_id, document_id, reason, detail, example, count)
        SELECT $1, document_id, $2, detail, example, count FROM staged",
    )
    .bind(kb_id)
    .bind(reason)
    .bind(job_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
