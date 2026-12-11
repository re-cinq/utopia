//! RC-051: a job that needs the typed recompute while another run holds the base's `typed_materialize` lock does not wait for the
//! lock. It hands the recompute to a queued `materialize_typed` job and goes on at once; before, an `align_phrases` job waited eight
//! hours here behind a full recompute, holding its slot and a connection.

use std::time::Duration;
use utopia_store::{materialize, phrase_bindings};

#[tokio::test]
async fn a_busy_recompute_is_left_to_a_queued_job() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    let kb = uuid::Uuid::now_v7();
    // The long recompute: another transaction holds the base's lock
    let mut holder = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))")
        .bind(kb.to_string())
        .execute(&mut *holder)
        .await?;
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        materialize::materialize_or_queue(&pool, kb),
    )
    .await;
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = $1 AND status = 'queued' AND payload = $2",
    )
    .bind(phrase_bindings::MATERIALIZE_KIND)
    .bind(serde_json::json!({ "kb_id": kb }))
    .fetch_one(&pool)
    .await?;
    holder.rollback().await?;
    sqlx::query("DELETE FROM jobs WHERE kind = $1 AND payload->>'kb_id' = $2")
        .bind(phrase_bindings::MATERIALIZE_KIND)
        .bind(kb.to_string())
        .execute(&pool)
        .await?;
    anyhow::ensure!(
        matches!(outcome, Ok(Ok(None))),
        "waited for the lock instead of handing the recompute on: {outcome:?}"
    );
    anyhow::ensure!(queued == 1, "queued recomputes of the base: {queued}");
    Ok(())
}

/// Two jobs that find the base busy queue one recompute between them, not one each.
#[tokio::test]
async fn two_busy_recomputes_queue_one_job() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    let kb = uuid::Uuid::now_v7();
    let mut holder = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))")
        .bind(kb.to_string())
        .execute(&mut *holder)
        .await?;
    let body = async {
        let first = materialize::materialize_or_queue(&pool, kb).await?;
        let second = materialize::materialize_or_queue(&pool, kb).await?;
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM jobs WHERE kind = $1 AND status = 'queued' AND payload = $2",
        )
        .bind(phrase_bindings::MATERIALIZE_KIND)
        .bind(serde_json::json!({ "kb_id": kb }))
        .fetch_one(&pool)
        .await?;
        anyhow::Ok((first, second, queued))
    };
    let result = tokio::time::timeout(Duration::from_secs(30), body).await;
    holder.rollback().await?;
    sqlx::query("DELETE FROM jobs WHERE kind = $1 AND payload->>'kb_id' = $2")
        .bind(phrase_bindings::MATERIALIZE_KIND)
        .bind(kb.to_string())
        .execute(&pool)
        .await?;
    let (first, second, queued) = match result {
        Ok(calls) => calls?,
        Err(_) => anyhow::bail!("waited for the lock instead of handing the recompute on"),
    };
    anyhow::ensure!(
        first.is_none() && second.is_none(),
        "a call recomputed while the base was busy: {first:?} {second:?}"
    );
    anyhow::ensure!(queued == 1, "queued recomputes of the base: {queued}");
    Ok(())
}
