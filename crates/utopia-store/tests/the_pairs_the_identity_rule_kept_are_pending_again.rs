//! Migration 9037 reopens the pairs RC-066 closed as `kept` with the reason `identity_name`: they are `pending` again, their reason says
//! why they were paired (`contains|<shorter name>` or `name_vector|<score>`), and the rule's ledger decision is `superseded`.
//! A pair a person kept stays as it was.
//!
//! The UPDATE does not filter by kb and touches the reviews of the whole DB, so this is its own binary (for why, see `store/main.rs`).

use sqlx::PgPool;
use uuid::Uuid;

const MIGRATION: &str =
    include_str!("../../../migrations/9037_a_pair_the_identity_rule_kept_is_reopened.sql");

type ReviewRow = (String, Option<String>, bool);

async fn entity(pool: &PgPool, kb: Uuid, kind: Uuid, name: &str) -> anyhow::Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO entities (id, kb_id, type_id, canonical_name) VALUES ($1, $2, $3, $4)",
    )
    .bind(id)
    .bind(kb)
    .bind(kind)
    .bind(name)
    .execute(pool)
    .await?;
    Ok(id)
}

async fn kept_pair(
    pool: &PgPool,
    kb: Uuid,
    kind: Uuid,
    names: (&str, &str),
    score: f32,
    reason: &str,
    decided_by: Option<Uuid>,
) -> anyhow::Result<Uuid> {
    let (left, right) = (
        entity(pool, kb, kind, names.0).await?,
        entity(pool, kb, kind, names.1).await?,
    );
    let review = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO resolution_reviews
             (id, kb_id, left_id, right_id, score, reason, status, decided_at, decided_by)
         VALUES ($1, $2, $3, $4, $5, $6, 'kept', now(), $7)",
    )
    .bind(review)
    .bind(kb)
    .bind(left)
    .bind(right)
    .bind(score)
    .bind(reason)
    .bind(decided_by)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO agent_decisions (id, kb_id, run_id, target_kind, target_id, action, status, calls)
         VALUES ($1, $2, $3, 'review', $4, 'keep', 'applied', 0)",
    )
    .bind(Uuid::now_v7())
    .bind(kb)
    .bind(Uuid::now_v7())
    .bind(review)
    .execute(pool)
    .await?;
    Ok(review)
}

async fn review_row(pool: &PgPool, review: Uuid) -> anyhow::Result<ReviewRow> {
    Ok(sqlx::query_as(
        "SELECT status, reason, decided_at IS NULL FROM resolution_reviews WHERE id = $1",
    )
    .bind(review)
    .fetch_one(pool)
    .await?)
}

async fn ledger_status(pool: &PgPool, review: Uuid) -> anyhow::Result<String> {
    Ok(
        sqlx::query_scalar("SELECT status FROM agent_decisions WHERE target_id = $1")
            .bind(review)
            .fetch_one(pool)
            .await?,
    )
}

#[tokio::test]
async fn the_pairs_the_identity_rule_kept_are_pending_again() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, ws, kb, kind, person) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','reopen-test');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','reopen-test');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','reopen-test');
         INSERT INTO entity_types(id,kb_id,key,label) VALUES ('{kind}','{kb}','requirement','Requirement');
         INSERT INTO users(id,org_id,email,display_name,password_hash)
              VALUES ('{person}','{org}','reopen-{person}@test.local','Decider','x');"
    ))
    .execute(&pool)
    .await?;
    let contained = kept_pair(
        &pool,
        kb,
        kind,
        ("FR-105", "re-cinq/otto:specs/x/spec.md#s:fr-105"),
        0.0,
        "identity_name",
        None,
    )
    .await?;
    let unrelated = kept_pair(
        &pool,
        kb,
        kind,
        ("Google's snapshots", "re-cinq/lore:docs/mongodb-backups.md"),
        0.72,
        "identity_name",
        None,
    )
    .await?;
    let by_person = kept_pair(
        &pool,
        kb,
        kind,
        ("Acme", "Acme Corp"),
        0.6,
        "same company",
        Some(person),
    )
    .await?;

    sqlx::raw_sql(MIGRATION).execute(&pool).await?;
    let reopened = (
        review_row(&pool, contained).await?,
        review_row(&pool, unrelated).await?,
        review_row(&pool, by_person).await?,
    );
    let ledger = (
        ledger_status(&pool, contained).await?,
        ledger_status(&pool, unrelated).await?,
        ledger_status(&pool, by_person).await?,
    );

    sqlx::query("DELETE FROM knowledge_bases WHERE id = $1")
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    assert_eq!(
        reopened,
        (
            ("pending".into(), Some("contains|FR-105".into()), true),
            ("pending".into(), Some("name_vector|0.72".into()), true),
            ("kept".into(), Some("same company".into()), false),
        )
    );
    assert_eq!(
        ledger,
        ("superseded".into(), "superseded".into(), "applied".into())
    );
    Ok(())
}
