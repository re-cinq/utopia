//! After tombstone cleanup, derivations must catch up (#875). `DELETE /documents/{id}` re-pushes derivations per the library's switch after deleting one document
//! (`settle_derivations`, shared by deletion, revocation and sync revival); `POST .../missing/cleanup` deletes a batch of
//! tombstone documents at once. Previously, deleting them did not re-push: conclusions resting on those documents stayed in place until the next scheduled derivation run.
//! The batch queues that run instead of running it inline (RC-037), so a worker settles it under the one-run-per-base guard.
//! The same fixture walks both paths; single-document deletion is the control.
//!
//! A test that connects to the database; skipped without `UTOPIA_DATABASE_URL` (same as documents_routes_tests).

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;
use utopia_core::models::RelationAxioms;
use utopia_store::business_rules::ConditionInput;
use utopia_store::graph::Validity;
use uuid::Uuid;

struct Fixture {
    pool: sqlx::PgPool,
    app: axum::Router,
    state: crate::state::AppState,
    org: Uuid,
    kb: Uuid,
    source: Uuid,
    token: String,
    cup: Uuid,
    location: Uuid,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        utopia_store::db::migrate(&pool).await?;
        let (org, ws, kb, user, source) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        // Only locally generated UUIDs are interpolated into fixture SQL.
        // The base keeps the column default: materialized inference is on (0050).
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','cleanup-settle-test');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','cleanup-settle-test');
             INSERT INTO users(id,org_id,email,display_name,password_hash)
                 VALUES ('{user}','{org}','{user}@cleanup.test','cleanup-test','unused');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','observations');
             INSERT INTO kb_members(kb_id,user_id,role) VALUES ('{kb}','{user}','editor');
             INSERT INTO sources(id,kb_id,kind,name) VALUES ('{source}','{kb}','api','robot-1');"
        ))
        .execute(&pool)
        .await?;
        let cup = utopia_store::ontology::create_entity_type(
            &pool,
            kb,
            "cup",
            "Cup",
            "#7fd0ff",
            "circle",
            &[],
            "",
        )
        .await?;
        let ready = utopia_store::ontology::create_entity_type(
            &pool,
            kb,
            "step_ready",
            "Step precondition holds",
            "#7fd0ff",
            "circle",
            &[],
            "",
        )
        .await?;
        let location = utopia_store::ontology::create_relation_type(
            &pool,
            kb,
            "location",
            "location",
            "state",
            RelationAxioms {
                functional: true,
                ..Default::default()
            },
            "",
            "attribute",
            &[cup],
            &[],
            Some("text"),
            None,
        )
        .await?;
        utopia_store::business_rules::create(
            &pool,
            kb,
            "pick cup from desk",
            "",
            cup,
            "typing",
            Some(ready),
            None,
            None,
            None,
            None,
            &[ConditionInput {
                group: 0,
                predicate_id: location,
                op: "in".into(),
                operand: Some(json!(["desk"])),
                side: "x".into(),
            }],
        )
        .await?;
        let dir = tempfile::tempdir()?;
        let cfg = utopia_core::config::AppConfig {
            data_dir: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        let search = Arc::new(utopia_search::SearchIndex::open(
            &dir.path().join("search"),
        )?);
        let state = crate::state::AppState::new(pool.clone(), &cfg, search, "test-only".into());
        let token = crate::auth::issue_token(&state, user)?;
        let app = super::super::router(state.clone(), &cfg);
        Ok(Some(Self {
            pool,
            app,
            state,
            org,
            kb,
            source,
            token,
            cup,
            location,
            _dir: dir,
        }))
    }

    /// A thing, one document attached under a source, and one reading whose only evidence is that document, "on the table"
    async fn reading(&self, name: &str) -> anyhow::Result<(Uuid, Uuid, Uuid)> {
        let (doc, chunk, thing) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(
            "INSERT INTO documents (id, kb_id, source_id, filename, sha256, external_key, status)
             VALUES ($1, $2, $3, $4, $5, $6, 'ready')",
        )
        .bind(doc)
        .bind(self.kb)
        .bind(self.source)
        .bind(format!("{name}.json"))
        .bind(format!("sha-{doc}"))
        .bind(format!("api:{name}"))
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ($1, $2, $3, 0, $4)",
        )
        .bind(chunk)
        .bind(self.kb)
        .bind(doc)
        .bind(format!("{name} is on desk"))
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "INSERT INTO entities (id, kb_id, type_id, canonical_name) VALUES ($1, $2, $3, $4)",
        )
        .bind(thing)
        .bind(self.kb)
        .bind(self.cup)
        .bind(name)
        .execute(&self.pool)
        .await?;
        let (fact, _) = utopia_store::graph::insert_value_fact(
            &self.pool,
            self.kb,
            thing,
            Some(self.location),
            &json!({ "value": "desk" }),
            Validity::default().attested(Some("2026-09-23T08:00:00Z".parse()?)),
            1.0,
        )
        .await?;
        utopia_store::graph::add_evidence(&self.pool, fact, chunk, None, Some("is on")).await?;
        Ok((doc, thing, fact))
    }

    async fn call(&self, method: &str, uri: &str) -> anyhow::Result<(StatusCode, Value)> {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("Authorization", format!("Bearer {}", self.token))
                    .body(Body::empty())?,
            )
            .await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }

    /// Does this thing still carry a rule-derived conclusion right now?
    async fn concluded(&self, thing: Uuid) -> anyhow::Result<bool> {
        let (n,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM derived_facts WHERE subject_id = $1 AND invalidated_at IS NULL",
        )
        .bind(thing)
        .fetch_one(&self.pool)
        .await?;
        Ok(n > 0)
    }

    async fn conclusion_ids(&self, thing: Uuid) -> anyhow::Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM derived_facts WHERE subject_id = $1 AND invalidated_at IS NULL ORDER BY id",
        )
        .bind(thing)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Inference runs of this base waiting in the queue.
    async fn queued_inference(&self) -> anyhow::Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT count(*) FROM jobs WHERE kind = 'materialize_inferences' AND status = 'queued' AND payload->>'kb_id' = $1",
        )
        .bind(self.kb.to_string())
        .fetch_one(&self.pool)
        .await?)
    }

    /// The inference and recompute tasks this fixture's deletes and cleanups queued: deleting the base does not take them along.
    async fn drop_jobs(&self) -> anyhow::Result<()> {
        sqlx::query(
            "DELETE FROM jobs WHERE kind IN ('materialize_inferences', 'reattest_facts', 'narrow_reattest') AND payload->>'kb_id' = $1",
        )
        .bind(self.kb.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn drop_queued_inference(&self) -> anyhow::Result<()> {
        sqlx::query(
            "DELETE FROM jobs WHERE kind = 'materialize_inferences' AND payload->>'kb_id' = $1",
        )
        .bind(self.kb.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn cleanup(self) -> anyhow::Result<()> {
        self.drop_jobs().await?;
        // Library first: the deletion records (document_deletions) cascade with the library, and they remember who deleted, so that person must be kept until last
        sqlx::query("DELETE FROM knowledge_bases WHERE id = $1")
            .bind(self.kb)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM organizations WHERE id = $1")
            .bind(self.org)
            .execute(&self.pool)
            .await?;
        self.pool.close().await;
        Ok(())
    }
}

#[tokio::test]
async fn a_cleanup_retires_what_its_documents_concluded() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let run = async {
        let (deleted, by_delete, _) = f.reading("cup-1").await?;
        let (_, by_cleanup, reading) = f.reading("cup-2").await?;
        let (_, unrelated, _) = f.reading("cup-3").await?;
        utopia_store::reasoning::materialize(&f.pool, f.kb).await?;
        assert!(f.concluded(by_delete).await? && f.concluded(by_cleanup).await?);
        let cleanup_before = f.conclusion_ids(by_cleanup).await?;
        let unrelated_before = f.conclusion_ids(unrelated).await?;
        assert_eq!(unrelated_before.len(), 1);

        // Control: delete one document, re-push per the switch right after deleting
        let (status, body) = f
            .call("DELETE", &format!("/api/v1/documents/{deleted}"))
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            !f.concluded(by_delete).await?,
            "a single delete settles the derivations"
        );
        assert_eq!(f.conclusion_ids(by_cleanup).await?, cleanup_before);
        assert_eq!(f.conclusion_ids(unrelated).await?, unrelated_before);

        // Tombstone + cleanup: the same thing, done as a batch
        utopia_store::documents::mark_missing_keys(&f.pool, f.source, &["api:cup-2".into()])
            .await?;
        f.drop_queued_inference().await?;
        let (status, body) = f
            .call(
                "POST",
                &format!("/api/v1/kbs/{}/sources/{}/missing/cleanup", f.kb, f.source),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["deleted"], json!(1));
        let (gone,): (bool,) =
            sqlx::query_as("SELECT invalidated_at IS NOT NULL FROM facts WHERE id = $1")
                .bind(reading)
                .fetch_one(&f.pool)
                .await?;
        assert!(gone, "the reading's only evidence was deleted");
        // RC-037: the batch queues the base's inference run and does not run it itself, so the one-run-per-base guard applies to it
        assert_eq!(
            f.queued_inference().await?,
            1,
            "the cleanup queues one inference run of the base"
        );
        assert!(
            f.concluded(by_cleanup).await?,
            "the cleanup did not run the inference itself"
        );
        // the worker claims the queued run and dispatches it, as it would any task
        let job: utopia_store::jobs::Job = sqlx::query_as(
            "DELETE FROM jobs WHERE kind = 'materialize_inferences' AND status = 'queued' AND payload->>'kb_id' = $1
             RETURNING id, kind, payload, attempts, max_attempts, now() AS locked_at",
        )
        .bind(f.kb.to_string())
        .fetch_one(&f.pool)
        .await?;
        // while an earlier run of the same base is running, the queued run waits its turn (RC-025) and reads nothing
        let (twin,): (i64,) = sqlx::query_as(
            "INSERT INTO jobs (kind, payload, status, locked_at)
             VALUES ('materialize_inferences', jsonb_build_object('kb_id', $1::text), 'running', now() - interval '1 minute')
             RETURNING id",
        )
        .bind(f.kb.to_string())
        .fetch_one(&f.pool)
        .await?;
        let waited = crate::dispatch(&f.state, &job)
            .await
            .expect_err("the run waits behind the running one");
        assert!(
            utopia_core::is_deferred(&waited).is_some(),
            "it is deferred, which uses up no attempt: {waited:#}"
        );
        let (ran,): (bool,) = sqlx::query_as(
            "SELECT last_inference_at IS NOT NULL FROM knowledge_bases WHERE id = $1",
        )
        .bind(f.kb)
        .fetch_one(&f.pool)
        .await?;
        assert!(
            f.concluded(by_cleanup).await? && !ran,
            "a deferred run derives nothing and records no run"
        );
        sqlx::query("DELETE FROM jobs WHERE id = $1")
            .bind(twin)
            .execute(&f.pool)
            .await?;
        crate::dispatch_in_turn::dispatch_in_turn(&f.state, &job).await?;
        assert!(
            !f.concluded(by_cleanup).await?,
            "the conclusion that reading supported must be retired as after a single delete"
        );
        assert_eq!(
            f.conclusion_ids(unrelated).await?,
            unrelated_before,
            "cleanup must preserve the pre-existing unrelated conclusion row"
        );
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    run
}

/// RC-022: a cleanup that runs out of its budget stops, says that more is left, and the next call goes on; a delete in it leaves its recompute to a worker.
#[tokio::test]
async fn a_cleanup_stops_at_its_budget_and_the_next_call_goes_on() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let run = async {
        for name in ["cup-a", "cup-b", "cup-c"] {
            f.reading(name).await?;
        }
        let keys: Vec<String> = ["cup-a", "cup-b", "cup-c"]
            .iter()
            .map(|n| format!("api:{n}"))
            .collect();
        utopia_store::documents::mark_missing_keys(&f.pool, f.source, &keys).await?;
        let first = super::cleanup_batch(
            &f.state,
            f.kb,
            f.source,
            None,
            std::time::Duration::ZERO,
            500,
        )
        .await?;
        let left = utopia_store::documents::list_missing_batch(&f.pool, f.source, 10)
            .await?
            .len();
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM jobs WHERE kind = 'narrow_reattest' AND status = 'queued' AND payload->>'kb_id' = $1",
        )
        .bind(f.kb.to_string())
        .fetch_one(&f.pool)
        .await?;
        let (status, body) = f
            .call(
                "POST",
                &format!("/api/v1/kbs/{}/sources/{}/missing/cleanup", f.kb, f.source),
            )
            .await?;
        anyhow::Ok((first, left, queued, status, body))
    }
    .await;
    sqlx::query("DELETE FROM jobs WHERE kind IN ('reattest_facts', 'narrow_reattest') AND payload->>'kb_id' = $1")
        .bind(f.kb.to_string())
        .execute(&f.pool)
        .await?;
    f.cleanup().await?;
    let (first, left, queued, status, body) = run?;
    assert_eq!(first, (1, true), "one document, then the budget is spent");
    assert_eq!(left, 2);
    assert_eq!(
        queued, 1,
        "the delete queued its narrowing and ran neither it nor the recompute"
    );
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["deleted"].clone(), body["more"].clone()),
        (json!(2), json!(false))
    );
    Ok(())
}

/// RC-024: a cleanup that leaves documents behind queues one task that goes on, and the task queues the next run until none is marked.
#[tokio::test]
async fn a_cleanup_left_unfinished_goes_on_in_a_task() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let queued = |pool: sqlx::PgPool, source: Uuid| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM jobs WHERE kind = 'cleanup_missing' AND status = 'queued' AND payload->>'source_id' = $1",
        )
        .bind(source.to_string())
        .fetch_one(&pool)
        .await
    };
    let run = async {
        let mut things = Vec::new();
        for name in ["cup-x", "cup-y", "cup-z"] {
            things.push(f.reading(name).await?.1);
        }
        utopia_store::reasoning::materialize(&f.pool, f.kb).await?;
        let keys: Vec<String> = ["cup-x", "cup-y", "cup-z"]
            .iter()
            .map(|n| format!("api:{n}"))
            .collect();
        utopia_store::documents::mark_missing_keys(&f.pool, f.source, &keys).await?;
        let before = queued(f.pool.clone(), f.source).await?;
        let budget = std::time::Duration::from_secs(45);
        f.drop_queued_inference().await?;
        let first = super::continue_cleanup_within(&f.state, f.kb, f.source, budget, 1).await?;
        let after_first = queued(f.pool.clone(), f.source).await?;
        // RC-037: the task's batch queues the base's inference run, as the request's does
        let inference_queued = f.queued_inference().await?;
        // and does not run the derivation itself: every conclusion still stands, the deleted document's included
        let mut still_concluded = true;
        for thing in &things {
            still_concluded &= f.concluded(*thing).await?;
        }
        // a document found again after the cleanup listed it is not deleted
        let (found_again, _, _) = f.reading("cup-live").await?;
        let spared = !utopia_store::documents::delete_marked_missing(
            &f.pool,
            f.kb,
            f.source,
            found_again,
            None,
        )
        .await?;
        // the worker claims the queued task and runs it through its dispatch, as it would any task
        let job: utopia_store::jobs::Job = sqlx::query_as(
            "DELETE FROM jobs WHERE kind = 'cleanup_missing' AND payload->>'source_id' = $1
             RETURNING id, kind, payload, attempts, max_attempts, now() AS locked_at",
        )
        .bind(f.source.to_string())
        .fetch_one(&f.pool)
        .await?;
        crate::dispatch_in_turn::dispatch_in_turn(&f.state, &job).await?;
        let second = spared;
        let after_last = queued(f.pool.clone(), f.source).await?;
        let left = utopia_store::documents::list_missing_batch(&f.pool, f.source, 10)
            .await?
            .len();
        anyhow::Ok((
            before,
            first,
            after_first,
            second,
            after_last,
            left,
            inference_queued,
            still_concluded,
        ))
    }
    .await;
    sqlx::query("DELETE FROM jobs WHERE kind IN ('cleanup_missing', 'reattest_facts', 'narrow_reattest') AND (payload->>'source_id' = $1 OR payload->>'kb_id' = $2)")
        .bind(f.source.to_string())
        .bind(f.kb.to_string())
        .execute(&f.pool)
        .await?;
    f.cleanup().await?;
    let (before, first, after_first, second, after_last, left, inference_queued, still_concluded) =
        run?;
    assert_eq!(before, 0);
    assert_eq!(
        inference_queued, 1,
        "the task's batch queues one inference run of the base"
    );
    assert!(
        still_concluded,
        "the task's batch leaves the derivation to the queued run"
    );
    assert_eq!(
        (first, after_first),
        ((1, true), 1),
        "more is left, so one task is queued"
    );
    assert_eq!(
        (second, after_last, left),
        (true, 0, 0),
        "a document not marked is spared; the dispatched run deletes the rest and queues nothing"
    );
    Ok(())
}

/// RC-037: a run the cleanup queued checks the base's switch when it starts; switched off in between, it derives nothing.
#[tokio::test]
async fn a_queued_run_does_nothing_once_the_switch_is_off() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let run = async {
        let (_, concluded_by, _) = f.reading("cup-off").await?;
        utopia_store::reasoning::materialize(&f.pool, f.kb).await?;
        assert!(f.concluded(concluded_by).await?);
        utopia_store::documents::mark_missing_keys(&f.pool, f.source, &["api:cup-off".into()])
            .await?;
        f.drop_queued_inference().await?;
        let (status, body) = f
            .call(
                "POST",
                &format!("/api/v1/kbs/{}/sources/{}/missing/cleanup", f.kb, f.source),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(f.queued_inference().await?, 1);
        sqlx::query("UPDATE knowledge_bases SET materialize_inferences = false WHERE id = $1")
            .bind(f.kb)
            .execute(&f.pool)
            .await?;
        let job: utopia_store::jobs::Job = sqlx::query_as(
            "DELETE FROM jobs WHERE kind = 'materialize_inferences' AND status = 'queued' AND payload->>'kb_id' = $1
             RETURNING id, kind, payload, attempts, max_attempts, now() AS locked_at",
        )
        .bind(f.kb.to_string())
        .fetch_one(&f.pool)
        .await?;
        crate::dispatch_in_turn::dispatch_in_turn(&f.state, &job).await?;
        let (ran,): (bool,) =
            sqlx::query_as("SELECT last_inference_at IS NOT NULL FROM knowledge_bases WHERE id = $1")
                .bind(f.kb)
                .fetch_one(&f.pool)
                .await?;
        assert!(
            f.concluded(concluded_by).await? && !ran,
            "a run whose base switched inference off derives nothing and records no run"
        );
        // a run whose base was deleted since it was queued ends without error, so it is not retried
        let gone = utopia_store::jobs::Job {
            id: 0,
            kind: "materialize_inferences".into(),
            payload: json!({ "kb_id": Uuid::now_v7() }),
            attempts: 0,
            max_attempts: 3,
            locked_at: chrono::Utc::now(),
        };
        crate::dispatch_in_turn::dispatch_in_turn(&f.state, &gone).await?;
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    run
}

/// RC-037: a cleanup queues an inference run only when it deleted a document and the base's switch is on, and a run already queued covers the next batch.
#[tokio::test]
async fn a_cleanup_queues_one_run_only_after_a_delete_with_the_switch_on() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let cleanup = || async {
        let (status, body) = f
            .call(
                "POST",
                &format!("/api/v1/kbs/{}/sources/{}/missing/cleanup", f.kb, f.source),
            )
            .await?;
        anyhow::ensure!(status == StatusCode::OK, "{body}");
        anyhow::Ok(body["deleted"].clone())
    };
    let switch = |on: bool| {
        sqlx::query("UPDATE knowledge_bases SET materialize_inferences = $2 WHERE id = $1")
            .bind(f.kb)
            .bind(on)
            .execute(&f.pool)
    };
    let run = async {
        for name in ["cup-off", "cup-first", "cup-second"] {
            f.reading(name).await?;
        }
        f.drop_queued_inference().await?;
        assert_eq!(cleanup().await?, json!(0));
        assert_eq!(
            f.queued_inference().await?,
            0,
            "a batch that deleted nothing queues no run"
        );
        switch(false).await?;
        utopia_store::documents::mark_missing_keys(&f.pool, f.source, &["api:cup-off".into()])
            .await?;
        assert_eq!(cleanup().await?, json!(1));
        assert_eq!(
            f.queued_inference().await?,
            0,
            "with the switch off a batch queues no run"
        );
        switch(true).await?;
        for key in ["api:cup-first", "api:cup-second"] {
            utopia_store::documents::mark_missing_keys(&f.pool, f.source, &[key.into()]).await?;
            assert_eq!(cleanup().await?, json!(1));
        }
        assert_eq!(
            f.queued_inference().await?,
            1,
            "a run already queued covers the next batch"
        );
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    run
}

/// RC-037: a run the cleanup cannot queue is logged; the committed deletes are still answered, with their count.
#[tokio::test]
async fn a_cleanup_answers_its_deletes_when_the_run_cannot_be_queued() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    // Refuses inference runs for this fixture's base only, so tests sharing the database are not touched
    let refuse = format!(
        "CREATE FUNCTION refuse_inference_{k}() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF NEW.kind = 'materialize_inferences' AND NEW.payload->>'kb_id' = '{kb}' THEN
             RAISE EXCEPTION 'refused for the test';
           END IF;
           RETURN NEW;
         END $$;
         CREATE TRIGGER refuse_inference_{k} BEFORE INSERT ON jobs
           FOR EACH ROW EXECUTE FUNCTION refuse_inference_{k}();",
        k = f.kb.simple(),
        kb = f.kb
    );
    let allow = format!(
        "DROP TRIGGER IF EXISTS refuse_inference_{k} ON jobs; DROP FUNCTION IF EXISTS refuse_inference_{k}();",
        k = f.kb.simple()
    );
    let run = async {
        f.reading("cup-refused").await?;
        f.drop_queued_inference().await?;
        utopia_store::documents::mark_missing_keys(&f.pool, f.source, &["api:cup-refused".into()])
            .await?;
        utopia_store::test_db::change_jobs_schema(&f.pool, &refuse).await?;
        let (status, body) = f
            .call(
                "POST",
                &format!("/api/v1/kbs/{}/sources/{}/missing/cleanup", f.kb, f.source),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (body["deleted"].clone(), body["more"].clone()),
            (json!(1), json!(false))
        );
        assert_eq!(f.queued_inference().await?, 0);
        anyhow::Ok(())
    }
    .await;
    utopia_store::test_db::change_jobs_schema(&f.pool, &allow).await?;
    f.cleanup().await?;
    run
}
