//! RC-031: the recompute tasks queued before RC-027 keep each fact in one waiting task.
//!
//! - A fact that an older waiting, untried task of the base holds leaves the newer task; the oldest task keeps it, and a task left without facts is removed;
//! - a running task, a task that failed once, a task put back by hand, a task a direct delete settles itself (`inline`) and a task of another base take over nothing;
//! - a typed row that follows a statement stays in its task, with that statement; a statement on its own moves like any fact;
//! - the task a worker claims first (by `run_at`, then id) keeps the fact; a task being claimed right now takes over nothing, and the next waiting task takes its place;
//! - a task whose fact list is not a list of ids is left alone, takes over nothing and stops nothing;
//! - a second pass changes nothing.
//!
//! Without `UTOPIA_DATABASE_URL` it skips rather than fails. It sets up and tears down its own data and never touches an existing database.

use sqlx::PgPool;
use utopia_store::documents::{compact_waiting_reattests_of, Compacted};
use utopia_store::graph::{self, FactObject};
use uuid::Uuid;

const ORG: &str = "a-waiting-backlog-keeps-each-fact-once-test";

/// A task as a worker would find it: of this base, with these facts, in this state and after this many attempts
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

async fn waiting(pool: &PgPool, kb: Uuid, facts: &[Uuid]) -> anyhow::Result<i64> {
    task(
        pool,
        serde_json::json!({ "kb_id": kb, "fact_ids": facts }),
        "queued",
        0,
    )
    .await
}

/// The facts of each task, sorted, or `None` when the task is gone
async fn facts_of(pool: &PgPool, tasks: &[i64]) -> anyhow::Result<Vec<Option<Vec<Uuid>>>> {
    let mut out = Vec::new();
    for id in tasks {
        let payload: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT payload FROM jobs WHERE id = $1")
                .bind(id)
                .fetch_optional(pool)
                .await?;
        out.push(match payload {
            Some(p) => {
                let mut facts: Vec<Uuid> = serde_json::from_value(p["fact_ids"].clone())?;
                facts.sort();
                Some(facts)
            }
            None => None,
        });
    }
    Ok(out)
}

async fn clear_tasks(pool: &PgPool, kbs: &[Uuid]) -> anyhow::Result<()> {
    let kbs: Vec<String> = kbs.iter().map(Uuid::to_string).collect();
    sqlx::query("DELETE FROM jobs WHERE kind = 'reattest_facts' AND payload->>'kb_id' = ANY($1)")
        .bind(&kbs)
        .execute(pool)
        .await?;
    Ok(())
}

async fn base(pool: &PgPool, name: &str) -> anyhow::Result<(Uuid, Uuid, Uuid, Uuid)> {
    sqlx::query("DELETE FROM organizations WHERE name = $1")
        .bind(name)
        .execute(pool)
        .await?;
    let (org, ws, kb, other_kb) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','{name}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{name}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','{name}'), ('{other_kb}','{ws}','{name}-other');"
    ))
    .execute(pool)
    .await?;
    Ok((org, kb, other_kb, ws))
}

/// Open statements about one entity, one per object
async fn statements(pool: &PgPool, kb: Uuid, n: usize) -> anyhow::Result<Vec<Uuid>> {
    let watch = Uuid::now_v7();
    sqlx::query("INSERT INTO entities(id,kb_id,canonical_name) VALUES ($1,$2,'watch')")
        .bind(watch)
        .bind(kb)
        .execute(pool)
        .await?;
    let mut out = Vec::new();
    for i in 0..n {
        let object = Uuid::now_v7();
        sqlx::query("INSERT INTO entities(id,kb_id,canonical_name) VALUES ($1,$2,$3)")
            .bind(object)
            .bind(kb)
            .bind(format!("thing {i}"))
            .execute(pool)
            .await?;
        let (fact, _) = graph::insert_open_statement(
            pool,
            kb,
            watch,
            &format!("relates {i}"),
            FactObject::Entity(object),
            None,
            0.9,
        )
        .await?;
        out.push(fact);
    }
    Ok(out)
}

#[tokio::test]
async fn a_fact_stays_only_in_the_oldest_waiting_task() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, other_kb, _) = base(&pool, ORG).await?;

    let run = async {
        let f = statements(&pool, kb, 8).await?;
        let (a, b, c, d, e, g, h, i) = (f[0], f[1], f[2], f[3], f[4], f[5], f[6], f[7]);
        // an older task of another base that holds `d`
        let other_base = waiting(&pool, other_kb, &[d]).await?;
        // older tasks whose fact list a worker could not read: left alone, and they stop nothing
        let no_list = task(
            &pool,
            serde_json::json!({ "kb_id": kb, "fact_ids": null }),
            "queued",
            0,
        )
        .await?;
        let not_ids = task(
            &pool,
            serde_json::json!({ "kb_id": kb, "fact_ids": ["not an id", a.to_string()] }),
            "queued",
            0,
        )
        .await?;
        let with_null = task(
            &pool,
            serde_json::json!({ "kb_id": kb, "fact_ids": [a.to_string(), null] }),
            "queued",
            0,
        )
        .await?;
        let first = waiting(&pool, kb, &[a, b]).await?;
        let second = waiting(&pool, kb, &[a, c]).await?;
        let third = waiting(&pool, kb, &[b, c, d]).await?;
        let fourth = waiting(&pool, kb, &[a]).await?;
        // older tasks that must take over nothing, each with a newer waiting task beside it
        let running = task(
            &pool,
            serde_json::json!({ "kb_id": kb, "fact_ids": [e] }),
            "running",
            0,
        )
        .await?;
        let failed_once = task(
            &pool,
            serde_json::json!({ "kb_id": kb, "fact_ids": [g] }),
            "queued",
            1,
        )
        .await?;
        let put_back = waiting(&pool, kb, &[h]).await?;
        sqlx::query("UPDATE jobs SET last_error = 'it failed' WHERE id = $1")
            .bind(put_back)
            .execute(&pool)
            .await?;
        let inline = task(
            &pool,
            serde_json::json!({ "kb_id": kb, "fact_ids": [i], "inline": true }),
            "queued",
            0,
        )
        .await?;
        let after_running = waiting(&pool, kb, &[e]).await?;
        let after_failed = waiting(&pool, kb, &[g]).await?;
        let after_put_back = waiting(&pool, kb, &[h]).await?;
        let after_inline = waiting(&pool, kb, &[i]).await?;

        let done = compact_waiting_reattests_of(&pool, kb).await?;
        let tasks = [
            first,
            second,
            third,
            fourth,
            running,
            failed_once,
            put_back,
            inline,
            other_base,
            after_running,
            after_failed,
            after_put_back,
            after_inline,
        ];
        let after = facts_of(&pool, &tasks).await?;
        let unreadable: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload->'fact_ids' FROM jobs WHERE id = ANY($1) ORDER BY id",
        )
        .bind([no_list, not_ids, with_null])
        .fetch_all(&pool)
        .await?;
        let again = compact_waiting_reattests_of(&pool, kb).await?;
        let sorted = |mut v: Vec<Uuid>| {
            v.sort();
            Some(v)
        };
        let expected = vec![
            sorted(vec![a, b]),
            sorted(vec![c]),
            sorted(vec![d]),
            None,
            sorted(vec![e]),
            sorted(vec![g]),
            sorted(vec![h]),
            sorted(vec![i]),
            sorted(vec![d]),
            sorted(vec![e]),
            sorted(vec![g]),
            sorted(vec![h]),
            sorted(vec![i]),
        ];
        anyhow::Ok((done, after, again, expected, unreadable, a))
    }
    .await;

    clear_tasks(&pool, &[kb, other_kb]).await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    let (done, after, again, expected, unreadable, a) = run?;
    assert_eq!(
        unreadable,
        vec![
            serde_json::Value::Null,
            serde_json::json!(["not an id", a.to_string()]),
            serde_json::json!([a.to_string(), null])
        ]
    );
    assert_eq!(after, expected);
    assert_eq!(
        done,
        Compacted {
            shrunk: 2,
            removed: 1,
            facts: 4,
            failed_bases: 0
        }
    );
    assert_eq!(again, Compacted::default());
    Ok(())
}

#[tokio::test]
async fn a_typed_row_that_follows_a_statement_stays_in_its_task() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, other_kb, _) = base(&pool, &format!("{ORG}-typed")).await?;

    let run = async {
        let f = statements(&pool, kb, 2).await?;
        let (statement, other) = (f[0], f[1]);
        let (watch, market, sold_in): (Uuid, Uuid, Uuid) = (
            sqlx::query_scalar("SELECT subject_id FROM facts WHERE id = $1")
                .bind(statement)
                .fetch_one(&pool)
                .await?,
            sqlx::query_scalar("SELECT object_id FROM facts WHERE id = $1")
                .bind(statement)
                .fetch_one(&pool)
                .await?,
            Uuid::now_v7(),
        );
        sqlx::query(
            "INSERT INTO relation_types(id,kb_id,key,label,kind,temporal,description)
             VALUES ($1,$2,'sold_in','sold in','relation','state','')",
        )
        .bind(sold_in)
        .bind(kb)
        .execute(&pool)
        .await?;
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
        let mut seen = Vec::new();
        for (name, older, newer) in [
            ("older holds the statement alone", vec![statement], vec![row, statement]),
            ("older holds both and more", vec![row, statement, other], vec![row, statement]),
            ("newer holds the statement alone", vec![row, statement], vec![statement]),
        ] {
            clear_tasks(&pool, &[kb]).await?;
            let older_task = waiting(&pool, kb, &older).await?;
            let newer_task = waiting(&pool, kb, &newer).await?;
            compact_waiting_reattests_of(&pool, kb).await?;
            seen.push((name, facts_of(&pool, &[older_task, newer_task]).await?));
        }
        let mut both = vec![row, statement];
        both.sort();
        let mut all = vec![row, statement, other];
        all.sort();
        anyhow::Ok((seen, both, all, statement, row))
    }
    .await;

    clear_tasks(&pool, &[kb, other_kb]).await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    let (seen, both, all, statement, _row) = run?;
    assert_eq!(
        seen,
        vec![
            (
                "older holds the statement alone",
                vec![Some(vec![statement]), Some(both.clone())]
            ),
            (
                "older holds both and more",
                vec![Some(all), Some(both.clone())]
            ),
            ("newer holds the statement alone", vec![Some(both), None]),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_task_claimed_first_keeps_the_fact_and_a_task_being_claimed_takes_none(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, other_kb, _) = base(&pool, &format!("{ORG}-order")).await?;

    let run = async {
        let f = statements(&pool, kb, 2).await?;
        let (k, m) = (f[0], f[1]);
        // queued later but due earlier: a worker claims it first
        let queued_first = waiting(&pool, kb, &[k]).await?;
        let due_first = waiting(&pool, kb, &[k]).await?;
        sqlx::query("UPDATE jobs SET run_at = now() - interval '1 hour' WHERE id = $1")
            .bind(due_first)
            .execute(&pool)
            .await?;
        // a first holder that a worker is claiming right now
        let being_claimed = waiting(&pool, kb, &[m]).await?;
        let after_it = waiting(&pool, kb, &[m]).await?;
        let last = waiting(&pool, kb, &[m]).await?;
        let mut claim = pool.begin().await?;
        sqlx::query("SELECT id FROM jobs WHERE id = $1 FOR UPDATE")
            .bind(being_claimed)
            .execute(&mut *claim)
            .await?;
        compact_waiting_reattests_of(&pool, kb).await?;
        claim.rollback().await?;
        anyhow::Ok((
            facts_of(
                &pool,
                &[queued_first, due_first, being_claimed, after_it, last],
            )
            .await?,
            k,
            m,
        ))
    }
    .await;

    clear_tasks(&pool, &[kb, other_kb]).await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    let (after, k, m) = run?;
    assert_eq!(
        after,
        vec![None, Some(vec![k]), Some(vec![m]), Some(vec![m]), None]
    );
    Ok(())
}
