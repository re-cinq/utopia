//! A source that stays `ok` is not rewritten by every push (RC-013): a success with the count the source already
//! shows is written at most every `OK_STATUS_EVERY_SECS`; a failure, the first success after one and a success
//! with another count are written at once.
//!
//! A row version is its `xmin` and `ctid`. Skipped when `UTOPIA_DATABASE_URL` is not set.

use super::finish_sync;
use sqlx::PgPool;
use uuid::Uuid;

struct Fx {
    org: Uuid,
    source: Uuid,
}

async fn seed(pool: &PgPool) -> anyhow::Result<Fx> {
    let (org, ws, kb, source) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    // Only fixture UUIDs are interpolated into SQL.
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','hot-source-{org}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','hot-source');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','hot-source');
         INSERT INTO sources(id,kb_id,kind,name) VALUES ('{source}','{kb}','statements','pushes');"
    ))
    .execute(pool)
    .await?;
    Ok(Fx { org, source })
}

async fn cleanup(pool: &PgPool, fx: &Fx) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(fx.org)
        .execute(pool)
        .await?;
    Ok(())
}

/// (row version, status, error, added)
async fn state(
    pool: &PgPool,
    source: Uuid,
) -> anyhow::Result<(String, Option<String>, Option<String>, i32)> {
    Ok(sqlx::query_as(
        "SELECT xmin::text || ' ' || ctid::text, last_sync_status, last_sync_error, last_sync_added
           FROM sources WHERE id = $1",
    )
    .bind(source)
    .fetch_one(pool)
    .await?)
}

#[tokio::test]
async fn a_second_success_right_after_the_first_does_not_rewrite_the_source() -> anyhow::Result<()>
{
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let fx = seed(&pool).await?;

    finish_sync(&pool, fx.source, None, 3).await?;
    let first = state(&pool, fx.source).await?;
    finish_sync(&pool, fx.source, None, 3).await?;
    let second = state(&pool, fx.source).await?;

    cleanup(&pool, &fx).await?;
    assert_eq!((first.1.as_deref(), first.3), (Some("ok"), 3));
    assert_eq!(second, first);
    Ok(())
}

#[tokio::test]
async fn a_success_with_another_count_is_written_at_once() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let fx = seed(&pool).await?;

    finish_sync(&pool, fx.source, None, 1).await?;
    finish_sync(&pool, fx.source, None, 0).await?;

    let (_, status, _, added) = state(&pool, fx.source).await?;
    cleanup(&pool, &fx).await?;
    assert_eq!((status.as_deref(), added), (Some("ok"), 0));
    Ok(())
}

#[tokio::test]
async fn a_success_after_the_window_is_written() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let fx = seed(&pool).await?;
    finish_sync(&pool, fx.source, None, 3).await?;
    sqlx::query("UPDATE sources SET last_sync_at = now() - interval '11 seconds' WHERE id = $1")
        .bind(fx.source)
        .execute(&pool)
        .await?;

    let before = state(&pool, fx.source).await?;

    finish_sync(&pool, fx.source, None, 3).await?;

    let after = state(&pool, fx.source).await?;
    cleanup(&pool, &fx).await?;
    assert_eq!((after.1.as_deref(), after.3), (Some("ok"), 3));
    assert_ne!(after.0, before.0, "the source row is written again");
    Ok(())
}

#[tokio::test]
async fn a_failure_and_the_success_after_it_are_written_at_once() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let fx = seed(&pool).await?;
    finish_sync(&pool, fx.source, None, 3).await?;

    let alerted = finish_sync(&pool, fx.source, Some("the push was refused"), 0).await?;
    let failed = state(&pool, fx.source).await?;
    finish_sync(&pool, fx.source, None, 7).await?;
    let recovered = state(&pool, fx.source).await?;

    cleanup(&pool, &fx).await?;
    assert!(alerted);
    assert_eq!(
        (failed.1.as_deref(), failed.2.as_deref()),
        (Some("failed"), Some("the push was refused"))
    );
    assert_eq!(
        (recovered.1.as_deref(), recovered.2, recovered.3),
        (Some("ok"), None, 7)
    );
    Ok(())
}
