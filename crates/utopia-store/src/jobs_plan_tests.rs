//! The "already pending or running" lookup before enqueueing should not read tasks that finished long ago: in production the jobs table
//! has 2.6 million rows and 924 MB, nearly all done or failed, and every enqueue scans the whole table in order.
//!
//! The plan targets a temp copy of jobs (statistics come only from seeding), so concurrent writes in the shared database cannot flip the plan.
use super::{base_of_sql, claim_sql, ClaimFrom, ENQUEUE_UNLESS_PENDING_SQL};
use sqlx::postgres::PgPoolOptions;

const FINISHED: u32 = 500_000;
const QUEUED: u32 = 20_000;

#[tokio::test]
async fn a_pending_job_is_found_without_reading_the_finished_ones() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let mut tx = pool.begin().await?;
    sqlx::raw_sql(&format!(
        "CREATE TEMP TABLE jobs (LIKE public.jobs INCLUDING ALL) ON COMMIT DROP;
         INSERT INTO jobs (kind, payload, status)
              SELECT 'kind ' || (n % 12), jsonb_build_object('kb_id', 'kb ' || (n % 4000)),
                     CASE WHEN n % 10 = 0 THEN 'failed' ELSE 'done' END
                FROM generate_series(1, {FINISHED}) n;
         INSERT INTO jobs (kind, payload, status)
              SELECT 'kind ' || (n % 12), jsonb_build_object('kb_id', 'kb ' || (n % 4000)), 'queued'
                FROM generate_series(1, {QUEUED}) n;
         INSERT INTO jobs (kind, payload, status)
              SELECT 'kind ' || n, jsonb_build_object('kb_id', 'running ' || n), 'running'
                FROM generate_series(1, 5) n;
         ANALYZE pg_temp.jobs"
    ))
    .execute(&mut *tx)
    .await?;

    let plan: serde_json::Value = sqlx::query_scalar(&format!(
        "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {ENQUEUE_UNLESS_PENDING_SQL}"
    ))
    .persistent(false)
    .bind("kind 3")
    .bind(serde_json::json!({ "kb_id": "no such kb" }))
    .bind(0.0_f64)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;

    let read = job_rows_read(&plan[0]["Plan"]);
    assert!(read < 1_000, "{read} job rows read: {plan:#}");
    Ok(())
}

/// RC-040: while a worker runs its share of `reattest_facts`, a claim passes over them. A backlog of 20,000 queued ahead of the
/// next other task must not be read at each such claim (9024).
#[tokio::test]
async fn a_claim_past_a_reattest_backlog_reads_only_other_work() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    // any lane, and the lane-2 claim of a slot kept for it (RC-030)
    for from in [ClaimFrom::Any, ClaimFrom::Lane(2)] {
        let mut tx = pool.begin().await?;
        sqlx::raw_sql(&format!(
            "CREATE TEMP TABLE jobs (LIKE public.jobs INCLUDING ALL) ON COMMIT DROP;
             INSERT INTO jobs (kind, payload, status)
                  SELECT 'kind ' || (n % 12), '{{}}', 'done' FROM generate_series(1, {FINISHED}) n;
             INSERT INTO jobs (kind, payload, run_at)
                  SELECT 'reattest_facts', '{{}}', now() - interval '2 hours' FROM generate_series(1, {QUEUED}) n;
             INSERT INTO jobs (kind, payload, run_at)
                  SELECT 'extract_document', '{{}}', now() - interval '1 hour' FROM generate_series(1, 50) n;
             ANALYZE pg_temp.jobs"
        ))
        .execute(&mut *tx)
        .await?;

        let plan: serde_json::Value = sqlx::query_scalar(&format!(
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {}",
            claim_sql(from, true)
        ))
        .persistent(false)
        .fetch_one(&mut *tx)
        .await?;
        let claimed: Option<String> =
            sqlx::query_scalar("SELECT kind FROM jobs WHERE status = 'running'")
                .fetch_optional(&mut *tx)
                .await?;
        tx.rollback().await?;

        assert_eq!(claimed.as_deref(), Some("extract_document"), "{from:?}");
        let read = job_rows_read(&plan[0]["Plan"]);
        assert!(read < 1_000, "{from:?}: {read} job rows read: {plan:#}");
    }
    Ok(())
}

const DOCUMENTS: u32 = 200_000;

/// Every finished job asks which base it belongs to. With the ids compared as text that read every
/// document: 1.8 s per job at 448,000 documents in production.
#[tokio::test]
async fn a_finished_job_finds_its_base_without_reading_every_document() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let mut tx = pool.begin().await?;
    sqlx::raw_sql(&format!(
        "CREATE TEMP TABLE documents (LIKE public.documents INCLUDING ALL) ON COMMIT DROP;
         INSERT INTO documents (id, kb_id, filename, sha256)
              SELECT gen_random_uuid(), gen_random_uuid(), 'd' || n, 's' || n
                FROM generate_series(1, {DOCUMENTS}) n;
         ANALYZE pg_temp.documents"
    ))
    .execute(&mut *tx)
    .await?;
    let (document, base): (uuid::Uuid, uuid::Uuid) =
        sqlx::query_as("SELECT id, kb_id FROM documents OFFSET 1234 LIMIT 1")
            .fetch_one(&mut *tx)
            .await?;
    let payload = serde_json::json!({ "document_id": document });

    let found: Option<uuid::Uuid> = sqlx::query_scalar(&base_of_sql())
        .persistent(false)
        .bind(&payload)
        .fetch_one(&mut *tx)
        .await?;
    let plan: serde_json::Value =
        sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {}", base_of_sql()))
            .persistent(false)
            .bind(&payload)
            .fetch_one(&mut *tx)
            .await?;
    tx.rollback().await?;

    assert_eq!(found, Some(base));
    let read = rows_read(&plan[0]["Plan"], "documents");
    assert!(read < 10, "{read} document rows read: {plan:#}");
    Ok(())
}

/// Rows the plan read from `jobs`, counting what filters threw away, over all loops.
fn job_rows_read(node: &serde_json::Value) -> u64 {
    rows_read(node, "jobs")
}

/// Rows the plan read from `relation`, counting what filters threw away, over all loops.
/// Counts are read as numbers with a fraction too: PostgreSQL 18 reports per-loop rows that way.
fn rows_read(node: &serde_json::Value, relation: &str) -> u64 {
    plan_rows(node, relation).round() as u64
}

fn plan_rows(node: &serde_json::Value, relation: &str) -> f64 {
    let own_rows = if node["Relation Name"].as_str() == Some(relation) {
        ["Actual Rows", "Rows Removed by Filter"]
            .iter()
            .map(|field| node[*field].as_f64().unwrap_or(0.0))
            .sum::<f64>()
            * node["Actual Loops"].as_f64().unwrap_or(0.0)
    } else {
        0.0
    };
    own_rows
        + node["Plans"].as_array().map_or(0.0, |children| {
            children
                .iter()
                .map(|child| plan_rows(child, relation))
                .sum()
        })
}

/// RC-059: the claim for the slot kept for quick lane-2 work reads each quick kind's earliest due task through `jobs_quick_claim_idx`
/// (9032), not the model work and extractions queued ahead of it in lane 2; with the reattest share full it reads only `cleanup_missing`
#[tokio::test]
async fn a_quick_claim_reads_only_quick_work() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    for (reattest_full, expected) in [(false, "reattest_facts"), (true, "cleanup_missing")] {
        let mut tx = pool.begin().await?;
        sqlx::raw_sql(&format!(
            "CREATE TEMP TABLE jobs (LIKE public.jobs INCLUDING ALL) ON COMMIT DROP;
             INSERT INTO jobs (kind, payload, status)
                  SELECT 'kind ' || (n % 12), '{{}}', 'done' FROM generate_series(1, {FINISHED}) n;
             INSERT INTO jobs (kind, payload, run_at)
                  SELECT 'extract_document', '{{}}', now() - interval '3 hours' FROM generate_series(1, {QUEUED}) n;
             INSERT INTO jobs (kind, payload, run_at)
                  SELECT 'reattest_facts', '{{}}', now() - interval '2 hours' FROM generate_series(1, {QUEUED}) n;
             INSERT INTO jobs (kind, payload, run_at)
                  SELECT 'cleanup_missing', '{{}}', now() - interval '1 hour' FROM generate_series(1, 50) n;
             ANALYZE pg_temp.jobs"
        ))
        .execute(&mut *tx)
        .await?;

        let plan: serde_json::Value = sqlx::query_scalar(&format!(
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {}",
            claim_sql(ClaimFrom::Quick, reattest_full)
        ))
        .persistent(false)
        .fetch_one(&mut *tx)
        .await?;
        let claimed: Option<String> =
            sqlx::query_scalar("SELECT kind FROM jobs WHERE status = 'running'")
                .fetch_optional(&mut *tx)
                .await?;
        tx.rollback().await?;

        assert_eq!(claimed.as_deref(), Some(expected), "full {reattest_full}");
        let read = job_rows_read(&plan[0]["Plan"]);
        assert!(
            read < 1_000,
            "full {reattest_full}: {read} job rows read: {plan:#}"
        );
    }
    Ok(())
}
