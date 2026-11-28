//! An entity most documents mention is not rewritten without a change (RC-013).
//!
//! A row version is its `xmin` and `ctid`: an `UPDATE` that matches the row gives it new ones, even when it writes the
//! value that was already there. Skipped when `UTOPIA_DATABASE_URL` is not set.

use super::{refresh_disambiguators, touch_entity};
use sqlx::PgPool;
use uuid::Uuid;

struct Fx {
    org: Uuid,
    kb: Uuid,
    entity: Uuid,
}

async fn seed(pool: &PgPool, name: &str) -> anyhow::Result<Fx> {
    let (org, ws, kb, entity) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    // Only fixture UUIDs and a fixed name are interpolated into SQL.
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','hot-row-{org}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','hot-row');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','hot-row');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES ('{entity}','{kb}','{name}');"
    ))
    .execute(pool)
    .await?;
    Ok(Fx { org, kb, entity })
}

async fn cleanup(pool: &PgPool, fx: &Fx) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(fx.org)
        .execute(pool)
        .await?;
    Ok(())
}

async fn row_version(pool: &PgPool, entity: Uuid) -> anyhow::Result<String> {
    Ok(
        sqlx::query_scalar("SELECT xmin::text || ' ' || ctid::text FROM entities WHERE id = $1")
            .bind(entity)
            .fetch_one(pool)
            .await?,
    )
}

#[tokio::test]
async fn a_uniquely_named_entity_without_a_disambiguator_is_not_rewritten() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let fx = seed(&pool, "Repository").await?;
    let before = row_version(&pool, fx.entity).await?;

    refresh_disambiguators(&pool, fx.kb, "Repository").await?;

    let after = row_version(&pool, fx.entity).await?;
    cleanup(&pool, &fx).await?;
    assert_eq!(after, before);
    Ok(())
}

#[tokio::test]
async fn a_uniquely_named_entity_loses_the_disambiguator_it_still_carries() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let fx = seed(&pool, "Repository").await?;
    sqlx::query("UPDATE entities SET disambiguator = 'the other one' WHERE id = $1")
        .bind(fx.entity)
        .execute(&pool)
        .await?;

    refresh_disambiguators(&pool, fx.kb, "Repository").await?;

    let disambiguator: Option<String> =
        sqlx::query_scalar("SELECT disambiguator FROM entities WHERE id = $1")
            .bind(fx.entity)
            .fetch_one(&pool)
            .await?;
    cleanup(&pool, &fx).await?;
    assert_eq!(disambiguator, None);
    Ok(())
}

#[tokio::test]
async fn an_entity_touched_within_the_minute_is_not_rewritten_and_one_touched_longer_ago_is(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let fx = seed(&pool, "Repository").await?;
    let fresh = row_version(&pool, fx.entity).await?;

    touch_entity(&pool, fx.entity).await?;
    let touched_at_once = row_version(&pool, fx.entity).await?;

    sqlx::query("UPDATE entities SET updated_at = now() - interval '2 minutes' WHERE id = $1")
        .bind(fx.entity)
        .execute(&pool)
        .await?;
    touch_entity(&pool, fx.entity).await?;
    let seconds_since: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM now() - updated_at)::float8 FROM entities WHERE id = $1",
    )
    .bind(fx.entity)
    .fetch_one(&pool)
    .await?;

    cleanup(&pool, &fx).await?;
    assert_eq!(touched_at_once, fresh);
    assert!(
        seconds_since < 30.0,
        "an entity last touched two minutes ago is stamped again, got {seconds_since} s"
    );
    Ok(())
}
