//! RC-027: a delete or a restore leaves a fact out of the `reattest_facts` task it queues when an untried task of the base already waits with it.
//!
//! - A fact already in a waiting, untried task of the base is left to that task; the other facts get a new task, and when every fact waits, none is queued;
//! - that waiting task, run after the push, reads what the push changed;
//! - a running task, a task that failed once (also when put back by hand), a task of another base, and a task a worker is claiming right now take over nothing;
//! - while the push has not committed, no worker can claim the waiting task it left a fact to;
//! - a direct delete still recomputes before it returns and leaves no task behind, running or waiting; the task it settles itself takes over nothing;
//! - a typed row and the statement it follows, and the facts on one uniqueness timeline, are left to a waiting task only when that one task holds all of them.
//!
//! Without `UTOPIA_DATABASE_URL` it skips rather than fails. It sets up and tears down its own data and never touches an existing database.

use chrono::{DateTime, TimeZone, Utc};
use sqlx::PgPool;
use std::time::Duration;
use utopia_store::graph::{self, FactObject};
use uuid::Uuid;

const ORG: &str = "a-fact-waits-in-one-reattest-at-a-time-test";

fn day(y: i32, m: u32, d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap()
}

async fn document(pool: &PgPool, kb: Uuid, own: DateTime<Utc>) -> anyhow::Result<(Uuid, Uuid)> {
    let (doc, chunk) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO documents (id, kb_id, filename, sha256, doc_time, doc_time_source)
         VALUES ($1, $2, $3, $3, $4, 'content')",
    )
    .bind(doc)
    .bind(kb)
    .bind(format!("doc-{doc}.md"))
    .bind(own)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ($1, $2, $3, 0, $4)",
    )
    .bind(chunk)
    .bind(kb)
    .bind(doc)
    .bind("the watch is sold in the market and made by the maker")
    .execute(pool)
    .await?;
    Ok((doc, chunk))
}

async fn attested(pool: &PgPool, fact: Uuid) -> anyhow::Result<Option<DateTime<Utc>>> {
    Ok(
        sqlx::query_scalar("SELECT attested_from FROM facts WHERE id = $1")
            .bind(fact)
            .fetch_one(pool)
            .await?,
    )
}

/// A task as a worker would find it: of this base, with these facts, in this state and after this many attempts
async fn waiting_task(
    pool: &PgPool,
    kb: Uuid,
    facts: &[Uuid],
    status: &str,
    attempts: i32,
) -> anyhow::Result<i64> {
    task(
        pool,
        serde_json::json!({ "kb_id": kb, "fact_ids": facts }),
        status,
        attempts,
    )
    .await
}

async fn task(
    pool: &PgPool,
    payload: serde_json::Value,
    status: &str,
    attempts: i32,
) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "INSERT INTO jobs (kind, payload, status, attempts, max_attempts, locked_at)
         VALUES ('reattest_facts', $1, $2, $3, 3, CASE WHEN $2 = 'running' THEN now() END)
         RETURNING id",
    )
    .bind(payload)
    .bind(status)
    .bind(attempts)
    .fetch_one(pool)
    .await?)
}

/// The facts of every `reattest_facts` task of this base except `but`, each task's list sorted, the tasks in the order queued
async fn tasks_besides(pool: &PgPool, kb: Uuid, but: i64) -> anyhow::Result<Vec<Vec<Uuid>>> {
    let payloads: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload FROM jobs
          WHERE kind = 'reattest_facts' AND payload->>'kb_id' = $1 AND id <> $2 ORDER BY id",
    )
    .bind(kb.to_string())
    .bind(but)
    .fetch_all(pool)
    .await?;
    payloads
        .into_iter()
        .map(|p| {
            let mut facts: Vec<Uuid> = serde_json::from_value(p["fact_ids"].clone())?;
            facts.sort();
            Ok(facts)
        })
        .collect()
}

async fn clear_tasks(pool: &PgPool, kbs: &[Uuid]) -> anyhow::Result<()> {
    let kbs: Vec<String> = kbs.iter().map(Uuid::to_string).collect();
    sqlx::query("DELETE FROM jobs WHERE kind = 'reattest_facts' AND payload->>'kb_id' = ANY($1)")
        .bind(&kbs)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_fact_already_waiting_is_left_to_the_waiting_task() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    sqlx::query("DELETE FROM organizations WHERE name = $1")
        .bind(ORG)
        .execute(&pool)
        .await?;
    let (org, ws, kb, other_kb, watch, market, maker) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','{ORG}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{ORG}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','{ORG}'), ('{other_kb}','{ws}','{ORG}-other');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES
             ('{watch}','{kb}','watch'), ('{market}','{kb}','market'), ('{maker}','{kb}','maker');"
    ))
    .execute(&pool)
    .await?;

    let run = async {
        // two facts, each said by an early and a late document; the early one holds both witnesses, so deleting or restoring it moves both
        let (early, early_chunk) = document(&pool, kb, day(2020, 1, 1)).await?;
        let (_late, late_chunk) = document(&pool, kb, day(2021, 1, 1)).await?;
        let mut facts = Vec::new();
        for (predicate, object) in [("sold in", market), ("made by", maker)] {
            let (fact, _) = graph::insert_open_statement(
                &pool,
                kb,
                watch,
                predicate,
                FactObject::Entity(object),
                None,
                0.9,
            )
            .await?;
            for chunk in [early_chunk, late_chunk] {
                graph::add_evidence(&pool, fact, chunk, Some(predicate), None).await?;
            }
            facts.push(fact);
        }
        facts.sort();
        let (f, g) = (facts[0], facts[1]);
        utopia_store::documents::reattest_facts(&pool, kb, &facts).await?;
        let mut seen = Vec::new();

        // a direct delete with `f` waiting: no task of its own left behind, running or waiting, and the witness moved before it returned
        let waiting = waiting_task(&pool, kb, &[f], "queued", 0).await?;
        utopia_store::documents::delete(&pool, kb, early, None).await?;
        seen.push((
            "direct delete",
            tasks_besides(&pool, kb, waiting).await?,
            attested(&pool, g).await?,
        ));

        // the restore a push makes, with each kind of task waiting beside it
        let cases: [(&str, Vec<Uuid>, &str, i32, Uuid); 6] = [
            ("untried, with f", vec![f], "queued", 0, kb),
            ("untried, with f and g", vec![f, g], "queued", 0, kb),
            ("running, with f", vec![f], "running", 0, kb),
            ("failed once, with f", vec![f], "queued", 1, kb),
            ("failed and put back by hand, with f", vec![f], "failed", 0, kb),
            ("of another base, with f", vec![f], "queued", 0, other_kb),
        ];
        for (name, with, status, attempts, base) in cases {
            clear_tasks(&pool, &[kb, other_kb]).await?;
            let waiting = waiting_task(&pool, base, &with, status, attempts).await?;
            if status == "failed" {
                // `requeue_failed` puts a failed task back untried and keeps its error
                sqlx::query("UPDATE jobs SET status = 'queued', last_error = 'it failed' WHERE id = $1")
                    .bind(waiting)
                    .execute(&pool)
                    .await?;
            }
            utopia_store::documents::restore_queueing_reattest(&pool, kb, early, true).await?;
            seen.push((name, tasks_besides(&pool, kb, waiting).await?, None));
            if name == "untried, with f" {
                // the waiting task, run after the push, reads what the push brought back
                seen.push(("before the waiting task", vec![], attested(&pool, f).await?));
                utopia_store::documents::reattest_facts(&pool, kb, &[f]).await?;
                seen.push(("after it", vec![], attested(&pool, f).await?));
            }
            utopia_store::documents::delete(&pool, kb, early, None).await?;
        }

        // a task a direct delete or restore settles itself takes over nothing: its recompute may have read the evidence already
        clear_tasks(&pool, &[kb, other_kb]).await?;
        let waiting = task(
            &pool,
            serde_json::json!({ "kb_id": kb, "fact_ids": [f], "inline": true }),
            "queued",
            0,
        )
        .await?;
        utopia_store::documents::restore_queueing_reattest(&pool, kb, early, true).await?;
        seen.push((
            "settled inline, with f",
            tasks_besides(&pool, kb, waiting).await?,
            None,
        ));
        utopia_store::documents::delete(&pool, kb, early, None).await?;

        // a task a worker is claiming right now proves nothing, and the push does not wait for it
        clear_tasks(&pool, &[kb, other_kb]).await?;
        let waiting = waiting_task(&pool, kb, &[f], "queued", 0).await?;
        let mut claiming = pool.begin().await?;
        sqlx::query("SELECT id FROM jobs WHERE id = $1 FOR UPDATE")
            .bind(waiting)
            .execute(&mut *claiming)
            .await?;
        tokio::time::timeout(
            Duration::from_secs(20),
            utopia_store::documents::restore_queueing_reattest(&pool, kb, early, true),
        )
        .await
        .map_err(|_| anyhow::anyhow!("the push waited for a task being claimed"))??;
        claiming.rollback().await?;
        seen.push((
            "being claimed, with f",
            tasks_besides(&pool, kb, waiting).await?,
            None,
        ));

        // while the push has not committed, no worker can claim the task it left `f` to
        utopia_store::documents::delete(&pool, kb, early, None).await?;
        clear_tasks(&pool, &[kb, other_kb]).await?;
        let waiting = waiting_task(&pool, kb, &[f], "queued", 0).await?;
        let mut hold = pool.begin().await?;
        sqlx::query(
            "SELECT id FROM document_deletions WHERE document_id = $1 AND reverted_at IS NULL FOR UPDATE",
        )
        .bind(early)
        .execute(&mut *hold)
        .await?;
        let push = tokio::spawn({
            let pool = pool.clone();
            async move {
                utopia_store::documents::restore_queueing_reattest(&pool, kb, early, true).await
            }
        });
        let mut parked = false;
        for _ in 0..200 {
            parked = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                                 WHERE wait_event_type = 'Lock' AND query LIKE 'UPDATE document_deletions SET reverted_at%')",
            )
            .fetch_one(&pool)
            .await?;
            if parked {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let claimed: Option<i64> = sqlx::query_scalar(
            "UPDATE jobs SET status = 'running', locked_at = now(), attempts = attempts + 1
              WHERE id = (SELECT id FROM jobs WHERE id = $1 AND status = 'queued' FOR UPDATE SKIP LOCKED)
          RETURNING id",
        )
        .bind(waiting)
        .fetch_optional(&pool)
        .await?;
        hold.rollback().await?;
        push.await??;
        seen.push((
            if parked && claimed.is_none() {
                "held until the push commits"
            } else {
                "claimed while the push was open"
            },
            tasks_besides(&pool, kb, waiting).await?,
            None,
        ));
        anyhow::Ok((seen, f, g))
    }
    .await;

    clear_tasks(&pool, &[kb, other_kb]).await?;
    sqlx::query("DELETE FROM jobs WHERE kind = 'process_document' AND payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id = $1)")
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    let (seen, f, g) = run?;
    let both = vec![f, g];
    assert_eq!(
        seen,
        vec![
            ("direct delete", vec![], Some(day(2021, 1, 1))),
            ("untried, with f", vec![vec![g]], None),
            ("before the waiting task", vec![], Some(day(2021, 1, 1))),
            ("after it", vec![], Some(day(2020, 1, 1))),
            ("untried, with f and g", vec![], None),
            ("running, with f", vec![both.clone()], None),
            ("failed once, with f", vec![both.clone()], None),
            (
                "failed and put back by hand, with f",
                vec![both.clone()],
                None
            ),
            ("of another base, with f", vec![both.clone()], None),
            ("settled inline, with f", vec![both.clone()], None),
            ("being claimed, with f", vec![both.clone()], None),
            ("held until the push commits", vec![vec![g]], None),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_typed_row_waits_only_together_with_its_statement() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let name = format!("{ORG}-typed");
    sqlx::query("DELETE FROM organizations WHERE name = $1")
        .bind(&name)
        .execute(&pool)
        .await?;
    let (org, ws, kb, watch, market, sold_in) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','{name}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{name}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','{name}');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES ('{watch}','{kb}','watch'), ('{market}','{kb}','market');
         INSERT INTO relation_types(id,kb_id,key,label,kind,temporal,description) VALUES
             ('{sold_in}','{kb}','sold_in','sold in','relation','state','');"
    ))
    .execute(&pool)
    .await?;

    let run = async {
        let (early, early_chunk) = document(&pool, kb, day(2020, 1, 1)).await?;
        let (_late, late_chunk) = document(&pool, kb, day(2021, 1, 1)).await?;
        let (statement, _) = graph::insert_open_statement(
            &pool,
            kb,
            watch,
            "sold in",
            FactObject::Entity(market),
            None,
            0.9,
        )
        .await?;
        for chunk in [early_chunk, late_chunk] {
            graph::add_evidence(&pool, statement, chunk, Some("sold in"), None).await?;
        }
        let row = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO facts (id, kb_id, subject_id, object_id, predicate_id, layer, from_statement_id)
             VALUES ($1, $2, $3, $4, $5, 'typed', $6)",
        )
        .bind(row)
        .bind(kb)
        .bind(watch)
        .bind(market)
        .bind(sold_in)
        .bind(statement)
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO typed_fact_sources (fact_id, statement_id) VALUES ($1, $2)")
            .bind(row)
            .bind(statement)
            .execute(&pool)
            .await?;
        // a materialized row carries its statement's evidence too
        sqlx::query(
            "INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id, doc_version,
                                        proposed_predicate, quote_start, quote_end)
             SELECT $1, chunk_id, quote, document_id, doc_version, proposed_predicate,
                    quote_start, quote_end
               FROM fact_evidence WHERE fact_id = $2",
        )
        .bind(row)
        .bind(statement)
        .execute(&pool)
        .await?;
        utopia_store::documents::reattest_facts(&pool, kb, &[statement, row]).await?;
        utopia_store::materialize::sync_typed_attestation(&pool, kb, None).await?;
        utopia_store::documents::delete(&pool, kb, early, None).await?;
        let mut seen = Vec::new();
        for (name, with) in [
            ("waiting with the row alone", vec![row]),
            ("waiting with the statement alone", vec![statement]),
            ("waiting with both", vec![row, statement]),
        ] {
            clear_tasks(&pool, &[kb]).await?;
            let waiting = waiting_task(&pool, kb, &with, "queued", 0).await?;
            utopia_store::documents::restore_queueing_reattest(&pool, kb, early, true).await?;
            seen.push((name, tasks_besides(&pool, kb, waiting).await?));
            utopia_store::documents::delete(&pool, kb, early, None).await?;
        }
        let mut both = vec![row, statement];
        both.sort();
        anyhow::Ok((seen, both))
    }
    .await;

    clear_tasks(&pool, &[kb]).await?;
    sqlx::query("DELETE FROM jobs WHERE kind = 'process_document' AND payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id = $1)")
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    let (seen, both) = run?;
    assert_eq!(
        seen,
        vec![
            ("waiting with the row alone", vec![both.clone()]),
            ("waiting with the statement alone", vec![both.clone()]),
            ("waiting with both", vec![]),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn facts_on_one_timeline_wait_only_together() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let name = format!("{ORG}-timeline");
    sqlx::query("DELETE FROM organizations WHERE name = $1")
        .bind(&name)
        .execute(&pool)
        .await?;
    let (org, ws, kb, watch, first, second, owned_by) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    // one owner at a time: both rows sit on the watch's timeline of this relation
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','{name}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{name}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','{name}');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES
             ('{watch}','{kb}','watch'), ('{first}','{kb}','first owner'), ('{second}','{kb}','second owner');
         INSERT INTO relation_types(id,kb_id,key,label,kind,temporal,functional,description) VALUES
             ('{owned_by}','{kb}','owned_by','owned by','relation','state',true,'');"
    ))
    .execute(&pool)
    .await?;

    let run = async {
        let (early, early_chunk) = document(&pool, kb, day(2020, 1, 1)).await?;
        let (_late, late_chunk) = document(&pool, kb, day(2021, 1, 1)).await?;
        let mut rows = Vec::new();
        for owner in [first, second] {
            let row = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO facts (id, kb_id, subject_id, object_id, predicate_id, layer)
                 VALUES ($1, $2, $3, $4, $5, 'typed')",
            )
            .bind(row)
            .bind(kb)
            .bind(watch)
            .bind(owner)
            .bind(owned_by)
            .execute(&pool)
            .await?;
            for chunk in [early_chunk, late_chunk] {
                graph::add_evidence(&pool, row, chunk, Some("owned by"), None).await?;
            }
            rows.push(row);
        }
        rows.sort();
        utopia_store::documents::delete(&pool, kb, early, None).await?;
        let live: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM facts WHERE kb_id = $1 AND invalidated_at IS NULL ORDER BY id",
        )
        .bind(kb)
        .fetch_all(&pool)
        .await?;
        let mut seen = Vec::new();
        for (name, with) in [
            ("waiting with one row", vec![live[0]]),
            ("waiting with both rows", live.clone()),
        ] {
            clear_tasks(&pool, &[kb]).await?;
            let waiting = waiting_task(&pool, kb, &with, "queued", 0).await?;
            utopia_store::documents::restore_queueing_reattest(&pool, kb, early, true).await?;
            seen.push((name, tasks_besides(&pool, kb, waiting).await?));
            utopia_store::documents::delete(&pool, kb, early, None).await?;
        }
        anyhow::Ok((seen, live))
    }
    .await;

    clear_tasks(&pool, &[kb]).await?;
    sqlx::query("DELETE FROM jobs WHERE kind = 'process_document' AND payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id = $1)")
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    let (seen, live) = run?;
    assert_eq!(live.len(), 2, "both rows stay live on the timeline");
    assert_eq!(
        seen,
        vec![
            ("waiting with one row", vec![live.clone()]),
            ("waiting with both rows", vec![]),
        ]
    );
    Ok(())
}
