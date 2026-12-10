use serde_json::{json, Value};
use sqlx::PgPool;
use std::time::Duration;
use utopia_store::{
    jobs,
    materialize::{self, BatchOutcome},
    phrase_bindings::MATERIALIZE_KIND,
};
use uuid::Uuid;

const VALID_BOUND_SOURCES: i64 = 518;
const MAX_STEPS: usize = 40;
const TIMEOUT: Duration = Duration::from_secs(10);

struct Fixture {
    org: Uuid,
    kb: Uuid,
}

impl Fixture {
    async fn seed(pool: &PgPool) -> anyhow::Result<Self> {
        let [org, ws, kb, subject, document, bound, implied, category, status] =
            std::array::from_fn(|_| Uuid::new_v4());
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations (id, name) VALUES ('{org}', 'resumable projection');
             INSERT INTO workspaces (id, org_id, name) VALUES ('{ws}', '{org}', 'projection');
             INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ('{kb}', '{ws}', 'projection');
             INSERT INTO entities (id, kb_id, canonical_name, specific_type)
                 VALUES ('{subject}', '{kb}', 'Acme', 'factory');
             INSERT INTO relation_types (id, kb_id, key, label, temporal, kind, datatype, functional)
                 VALUES ('{bound}', '{kb}', 'employee_count', 'Employee count', 'state', 'attribute', 'number', false),
                        ('{implied}', '{kb}', 'implied_count', 'Implied count', 'state', 'attribute', 'number', false),
                        ('{category}', '{kb}', 'factory_code', 'Factory code', 'state', 'attribute', 'number', false),
                        ('{status}', '{kb}', 'status_code', 'Status code', 'state', 'attribute', 'number', true);
             INSERT INTO phrase_bindings (id, kb_id, phrase, object_is_value, relation_type_id, direction, status)
                 VALUES (gen_random_uuid(), '{kb}', 'employs', true, '{bound}', 'forward', 'bound'),
                        (gen_random_uuid(), '{kb}', 'has status code', true, '{status}', 'forward', 'bound');
             INSERT INTO implication_rules
                 (id, kb_id, trigger, phrase, object_is_value, conclude_property_id, reading, status)
                 VALUES (gen_random_uuid(), '{kb}', 'phrase', 'implies count', true, '{implied}', NULL, 'approved'),
                        (gen_random_uuid(), '{kb}', 'kind_word', 'factory', false, '{category}', 'factory code', 'approved');
             INSERT INTO phrase_readings (kb_id, reading, phrase, value)
                 VALUES ('{kb}', 'factory code', 'factory', '{{\"value\":1003}}');
             INSERT INTO documents (id, kb_id, filename, sha256, status, graph_status)
                 VALUES ('{document}', '{kb}', 'count.txt', 'fixture', 'ready', 'done');
             INSERT INTO chunks (id, kb_id, document_id, seq, text)
                 SELECT gen_random_uuid(), '{kb}', '{document}', n, 'source ' || n
                   FROM generate_series(1, 522) n;
             INSERT INTO facts
                 (id, kb_id, subject_id, object_value, layer, phrase, attested_from, valid_from, valid_from_precision)
                 SELECT (left('{kb}', 24) || lpad(to_hex(n), 12, '0'))::uuid,
                        '{kb}', '{subject}', jsonb_build_object('value', CASE n
                            WHEN 255 THEN to_jsonb('超过2000人'::text)
                            WHEN 516 THEN to_jsonb('not a number'::text)
                            WHEN 522 THEN to_jsonb('unknown'::text)
                            WHEN 18 THEN to_jsonb(17)
                            ELSE to_jsonb(n)
                        END), 'open',
                        CASE WHEN n > 520 THEN 'implies count'
                             WHEN n IN (3, 519) THEN 'has status code'
                             ELSE 'employs' END,
                        '2025-01-02T00:00:00Z'::timestamptz,
                        CASE n WHEN 3 THEN '2025-02-01T00:00:00Z'::timestamptz
                               WHEN 519 THEN '2025-01-01T00:00:00Z'::timestamptz END,
                        CASE WHEN n IN (3, 519) THEN 'month' END
                   FROM generate_series(1, 522) n;
             INSERT INTO fact_evidence (fact_id, chunk_id, document_id, quote)
                 SELECT (left('{kb}', 24) || lpad(to_hex(seq), 12, '0'))::uuid,
                        id, document_id, 'quote ' || seq
                   FROM chunks WHERE kb_id = '{kb}';
             INSERT INTO statement_qualifiers (fact_id, chunk_id, role, value)
                 SELECT (left('{kb}', 24) || lpad(to_hex(seq), 12, '0'))::uuid,
                        id, 'lines', to_jsonb(seq)
                   FROM chunks WHERE kb_id = '{kb}';",
        ))
        .execute(pool)
        .await?;
        Ok(Self { org, kb })
    }

    async fn cleanup(&self, pool: &PgPool) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM jobs WHERE payload->>'kb_id' = $1")
            .bind(self.kb.to_string())
            .execute(pool)
            .await?;
        sqlx::query("DELETE FROM organizations WHERE id = $1")
            .bind(self.org)
            .execute(pool)
            .await?;
        Ok(())
    }

    async fn job(&self, pool: &PgPool) -> anyhow::Result<jobs::Job> {
        let id = jobs::enqueue(pool, MATERIALIZE_KIND, json!({ "kb_id": self.kb })).await?;
        claim(pool, id).await
    }

    async fn bound_sources(&self, pool: &PgPool) -> anyhow::Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT count(*) FROM typed_fact_sources src JOIN facts f ON f.id = src.fact_id
              WHERE f.kb_id = $1 AND f.invalidated_at IS NULL",
        )
        .bind(self.kb)
        .fetch_one(pool)
        .await?)
    }

    async fn first_bound_page(&self, pool: &PgPool, job_id: i64) -> anyhow::Result<i64> {
        for _ in 0..MAX_STEPS {
            assert!(matches!(
                materialize::try_materialize_batch(pool, self.kb, job_id).await?,
                BatchOutcome::More
            ));
            let linked = self.bound_sources(pool).await?;
            if linked > 0 {
                assert!(
                    linked < VALID_BOUND_SOURCES,
                    "{linked} committed source links"
                );
                return Ok(linked);
            }
        }
        anyhow::bail!("projection did not commit its first bound page")
    }

    async fn snapshot(&self, pool: &PgPool) -> anyhow::Result<Vec<(String, Value)>> {
        // Compare semantic fields and source paths in two otherwise identical bases with different IDs.
        Ok(sqlx::query_as(
            "WITH typed AS (
                 SELECT f.*, rt.key FROM facts f JOIN relation_types rt ON rt.id = f.predicate_id
                  WHERE f.kb_id = $1 AND f.layer = 'typed' AND f.invalidated_at IS NULL
             )
             SELECT 'typed' AS relation, jsonb_build_array(t.key, t.object_value, t.implied,
                    t.valid_from, t.valid_to, t.attested_from, t.confidence) AS entry FROM typed t
             UNION ALL
             SELECT 'bound source', jsonb_build_array(t.key, t.object_value, c.seq)
               FROM typed t JOIN typed_fact_sources s ON s.fact_id = t.id
               JOIN fact_evidence e ON e.fact_id = s.statement_id JOIN chunks c ON c.id = e.chunk_id
             UNION ALL
             SELECT 'implied source', jsonb_build_array(t.key, t.object_value, r.trigger, c.seq,
                                                       se.canonical_name)
               FROM typed t JOIN implied_fact_sources s ON s.fact_id = t.id
               JOIN implication_rules r ON r.id = s.rule_id
               LEFT JOIN fact_evidence e ON e.fact_id = s.statement_id
               LEFT JOIN chunks c ON c.id = e.chunk_id LEFT JOIN entities se ON se.id = s.entity_id
             UNION ALL
             SELECT 'copied evidence', jsonb_build_array(t.key, t.object_value, c.seq, e.quote)
               FROM typed t JOIN fact_evidence e ON e.fact_id = t.id JOIN chunks c ON c.id = e.chunk_id
             UNION ALL
             SELECT 'copied role', jsonb_build_array(t.key, t.object_value, c.seq, q.role, q.value)
               FROM typed t JOIN statement_qualifiers q ON q.fact_id = t.id JOIN chunks c ON c.id = q.chunk_id
             UNION ALL
             SELECT 'drop', jsonb_build_array(reason, detail, example, count)
               FROM extraction_drops WHERE kb_id = $1
             ORDER BY relation, entry",
        )
        .bind(self.kb)
        .fetch_all(pool)
        .await?)
    }
}

async fn claim(pool: &PgPool, id: i64) -> anyhow::Result<jobs::Job> {
    // Restrict the claim to the fixture's job so tests in a shared database cannot steal work.
    Ok(sqlx::query_as(
        "UPDATE jobs SET status = 'running', attempts = attempts + 1, locked_at = now()
          WHERE id = $1 AND status = 'queued'
          RETURNING id, kind, payload, attempts, max_attempts, locked_at",
    )
    .bind(id)
    .fetch_one(pool)
    .await?)
}

async fn finish(pool: &PgPool, kb: Uuid, job: i64) -> anyhow::Result<materialize::Outcome> {
    for _ in 0..MAX_STEPS {
        match materialize::try_materialize_batch(pool, kb, job).await? {
            BatchOutcome::Done(outcome) => return Ok(outcome),
            BatchOutcome::More => {}
            BatchOutcome::Busy | BatchOutcome::Waiting => {
                anyhow::bail!("projection was busy after the blocker released")
            }
        }
    }
    anyhow::bail!("projection did not reach completion")
}

async fn blocking_backend(pool: &PgPool, blocker_pid: i32) -> anyhow::Result<i32> {
    loop {
        if let Some(pid) = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))",
        )
        .bind(blocker_pid)
        .fetch_optional(pool)
        .await?
        {
            return Ok(pid);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn assert_same_snapshot(left: &[(String, Value)], right: &[(String, Value)]) {
    let first_difference = left.iter().zip(right).position(|(a, b)| a != b);
    assert!(
        left == right,
        "snapshot lengths {} and {}, first difference {:?}",
        left.len(),
        right.len(),
        first_difference.map(|i| (&left[i], &right[i])),
    );
}

fn assert_closed_status(snapshot: &[(String, Value)]) {
    let statuses: Vec<_> = snapshot
        .iter()
        .filter(|(kind, row)| kind == "typed" && row[0] == "status_code")
        .map(|(_, row)| row)
        .collect();
    assert_eq!(statuses.len(), 2);
    assert!(statuses
        .iter()
        .any(|older| { !older[4].is_null() && statuses.iter().any(|newer| older[4] == newer[3]) }));
}

#[tokio::test]
async fn a_cancelled_projection_page_rolls_back_and_retries_from_committed_progress(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let resumed = Fixture::seed(&pool).await?;
    let baseline = Fixture::seed(&pool).await?;
    let check = async {
        let job = resumed.job(&pool).await?;
        let linked = resumed.first_bound_page(&pool, job.id).await?;

        // A second transaction can take the same advisory lock between pages. Competing work
        // yields while it is held and leaves the checkpoint and source links alone.
        let mut blocker = pool.begin().await?;
        let acquired: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))",
        )
        .bind(resumed.kb.to_string())
        .fetch_one(&mut *blocker)
        .await?;
        assert!(acquired);
        assert!(matches!(
            tokio::time::timeout(
                TIMEOUT,
                materialize::try_materialize_batch(&pool, resumed.kb, job.id)
            )
            .await??,
            BatchOutcome::Busy
        ));
        assert_eq!(resumed.bound_sources(&pool).await?, linked);
        blocker.rollback().await?;

        // Lock the second still-unlinked numeric statement to cancel inside the next write page.
        // The foreign key on typed_fact_sources will wait for this row's lock.
        let mut blocker = pool.begin().await?;
        let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *blocker)
            .await?;
        sqlx::query_scalar::<_, Uuid>(
            "SELECT f.id FROM facts f
              WHERE f.kb_id = $1 AND f.layer = 'open' AND f.phrase = 'employs'
                AND jsonb_typeof(f.object_value->'value') = 'number'
                AND NOT EXISTS (SELECT 1 FROM typed_fact_sources src WHERE src.statement_id = f.id)
              ORDER BY f.id OFFSET 1 LIMIT 1 FOR UPDATE",
        )
        .bind(resumed.kb)
        .fetch_one(&mut *blocker)
        .await?;
        let before = resumed.snapshot(&pool).await?;
        let step = materialize::try_materialize_batch(&pool, resumed.kb, job.id);
        tokio::pin!(step);
        let worker_pid = tokio::time::timeout(TIMEOUT, async {
            tokio::select! {
                result = &mut step => {
                    result?;
                    anyhow::bail!("write page returned before reaching the fixture lock")
                },
                pid = blocking_backend(&pool, blocker_pid) => pid,
            }
        })
        .await??;
        let cancelled: bool = sqlx::query_scalar("SELECT pg_cancel_backend($1)")
            .bind(worker_pid)
            .fetch_one(&pool)
            .await?;
        assert!(cancelled);
        let Err(failure) = tokio::time::timeout(TIMEOUT, step).await? else {
            anyhow::bail!("the cancelled PostgreSQL page returned success");
        };
        assert!(failure.is_timeout(), "{failure}");
        assert_same_snapshot(&resumed.snapshot(&pool).await?, &before);
        blocker.rollback().await?;

        // Claim the same queue row on a separate pool, as a new worker would. The prior
        // committed page is visible and the cancelled page is picked up exactly once.
        jobs::mark_failed(&pool, &job, &anyhow::Error::new(failure)).await?;
        let new_pool = PgPool::connect(&url).await?;
        let retry = claim(&new_pool, job.id).await?;
        assert_eq!(retry.attempts, job.attempts + 1);
        finish(&new_pool, resumed.kb, retry.id).await?;
        assert_eq!(resumed.bound_sources(&new_pool).await?, VALID_BOUND_SOURCES);
        let after = resumed.snapshot(&new_pool).await?;
        materialize::materialize(&pool, baseline.kb).await?;
        assert_same_snapshot(&after, &baseline.snapshot(&pool).await?);
        let count = |relation: &str| after.iter().filter(|(kind, _)| kind == relation).count();
        assert_eq!(count("typed"), 519);
        assert_eq!(count("implied source"), 2);
        assert_eq!(count("copied evidence"), 519);
        assert_eq!(count("copied role"), 519);
        assert_closed_status(&after);
        assert!(after.contains(&(
            "drop".to_string(),
            json!(["attr_datatype", "employee_count", "Acme → 超过2000人", 2]),
        )));
        assert!(after.contains(&(
            "drop".to_string(),
            json!(["attr_datatype", "implied_count", "Acme → unknown", 1]),
        )));
        anyhow::Ok(())
    }
    .await;
    resumed.cleanup(&pool).await?;
    baseline.cleanup(&pool).await?;
    check
}

#[tokio::test]
async fn a_new_projection_cannot_publish_while_an_older_checkpoint_owns_the_kb(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let fixture = Fixture::seed(&pool).await?;
    let check = async {
        let old = fixture.job(&pool).await?;
        fixture.first_bound_page(&pool, old.id).await?;
        let staged: i64 = sqlx::query_scalar(
            "SELECT count FROM typed_materialize_drops WHERE job_id = $1 AND detail = 'employee_count'",
        )
        .bind(old.id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(staged, 1);
        sqlx::query("UPDATE relation_types SET datatype = 'text' WHERE kb_id = $1 AND key = 'employee_count'")
            .bind(fixture.kb)
            .execute(&pool)
            .await?;
        let fresh = fixture.job(&pool).await?;
        assert!(matches!(
            materialize::try_materialize_batch(&pool, fixture.kb, fresh.id).await?,
            BatchOutcome::Waiting
        ));
        finish(&pool, fixture.kb, old.id).await?;
        finish(&pool, fixture.kb, fresh.id).await?;
        assert_eq!(fixture.bound_sources(&pool).await?, 520);
        let published = fixture.snapshot(&pool).await?;
        assert!(!published.iter().any(|(kind, row)| kind == "drop" && row[1] == "employee_count"));

        // A replay of the completed job after a newer publication must not restore its older
        // aggregate, even though its queue acknowledgement could have been lost.
        assert!(matches!(
            materialize::try_materialize_batch(&pool, fixture.kb, old.id).await?,
            BatchOutcome::Done(_)
        ));
        assert_same_snapshot(&fixture.snapshot(&pool).await?, &published);
        anyhow::Ok(())
    }
    .await;
    fixture.cleanup(&pool).await?;
    check
}

#[tokio::test]
async fn a_failed_and_pruned_projection_leaves_its_pending_timeline_to_the_successor(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let fixture = Fixture::seed(&pool).await?;
    let check = async {
        let old = fixture.job(&pool).await?;
        let mut staged = false;
        for _ in 0..MAX_STEPS {
            assert!(matches!(
                materialize::try_materialize_batch(&pool, fixture.kb, old.id).await?,
                BatchOutcome::More
            ));
            staged = sqlx::query_scalar(
                "SELECT phase = 'tidy' FROM typed_materialize_runs WHERE job_id = $1",
            )
            .bind(old.id)
            .fetch_one(&pool)
            .await?;
            if staged {
                break;
            }
        }
        assert!(
            staged,
            "the owner did not reach its pending timeline corrections"
        );
        let pending: i64 =
            sqlx::query_scalar("SELECT count(*) FROM typed_materialize_timelines WHERE kb_id = $1")
                .bind(fixture.kb)
                .fetch_one(&pool)
                .await?;
        assert_eq!(pending, 1);
        assert_eq!(fixture.bound_sources(&pool).await?, VALID_BOUND_SOURCES);

        jobs::mark_failed(
            &pool,
            &old,
            &anyhow::anyhow!("test owner stopped").context(utopia_core::Terminal),
        )
        .await?;
        let successor = fixture.job(&pool).await?;
        assert!(matches!(
            materialize::try_materialize_batch(&pool, fixture.kb, successor.id).await?,
            BatchOutcome::More
        ));
        // A terminal owner's job and staged drop counts can go away while its already
        // committed rows still await timeline work.
        sqlx::query("DELETE FROM jobs WHERE id = $1 AND status = 'failed'")
            .bind(old.id)
            .execute(&pool)
            .await?;

        let outcome = finish(&pool, fixture.kb, successor.id).await?;
        assert!(
            outcome.added > 0,
            "the successor must report the original committed writes"
        );
        assert_eq!(outcome.corrected, 1);
        assert_eq!(fixture.bound_sources(&pool).await?, VALID_BOUND_SOURCES);
        assert_closed_status(&fixture.snapshot(&pool).await?);
        Ok(())
    }
    .await;
    fixture.cleanup(&pool).await?;
    check
}

#[tokio::test]
async fn a_dispatch_commits_pages_until_its_budget_is_used() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let paged = Fixture::seed(&pool).await?;
    let baseline = Fixture::seed(&pool).await?;
    let check = async {
        let job = paged.job(&pool).await?;
        // A used budget still commits one page: the empty cleanup, which moves on to the
        // bound statements without linking any.
        assert!(matches!(
            materialize::try_materialize_batches(&pool, paged.kb, job.id, Duration::ZERO).await?,
            BatchOutcome::More
        ));
        let phase: String =
            sqlx::query_scalar("SELECT phase FROM typed_materialize_runs WHERE job_id = $1")
                .bind(job.id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(phase, "due");
        assert_eq!(paged.bound_sources(&pool).await?, 0);

        // Within its budget the same dispatch takes every remaining page, three of them over
        // the bound statements alone, and ends where a full recompute does.
        let BatchOutcome::Done(outcome) =
            materialize::try_materialize_batches(&pool, paged.kb, job.id, TIMEOUT * 6).await?
        else {
            anyhow::bail!("the dispatch returned before the pass ended");
        };
        assert!(outcome.added > 0);
        assert_eq!(paged.bound_sources(&pool).await?, VALID_BOUND_SOURCES);
        materialize::materialize(&pool, baseline.kb).await?;
        assert_same_snapshot(
            &paged.snapshot(&pool).await?,
            &baseline.snapshot(&pool).await?,
        );
        anyhow::Ok(())
    }
    .await;
    paged.cleanup(&pool).await?;
    baseline.cleanup(&pool).await?;
    check
}
