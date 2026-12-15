//! Skipped when `UTOPIA_DATABASE_URL` is not set.
use super::*;

async fn test_pool() -> anyhow::Result<Option<PgPool>> {
    match crate::test_db::url() {
        Some(url) => Ok(Some(PgPool::connect(&url).await?)),
        None => Ok(None),
    }
}

fn unique_host() -> String {
    format!("github-{}.com", Uuid::now_v7().simple())
}

fn installation(host: &str, installation_id: i64, login: &str) -> Installation {
    Installation {
        host: host.into(),
        installation_id,
        account_login: login.into(),
        account_type: "Organization".into(),
        repository_selection: "all".into(),
        suspended: false,
    }
}

async fn clear_host(pool: &PgPool, host: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM github_installations WHERE host = $1")
        .bind(host)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn an_owner_installed_on_another_host_is_not_found() -> anyhow::Result<()> {
    let Some(pool) = test_pool().await? else {
        return Ok(());
    };
    let host = unique_host();
    upsert(&pool, &installation(&host, 42, "acme"), None).await?;

    let found = for_owner(&pool, &unique_host(), "acme").await?;

    clear_host(&pool, &host).await?;
    assert_eq!(found, None);
    Ok(())
}

#[tokio::test]
async fn a_reinstall_with_a_new_id_replaces_the_old_installation() -> anyhow::Result<()> {
    let Some(pool) = test_pool().await? else {
        return Ok(());
    };
    let host = unique_host();
    let reinstalled = installation(&host, 2, "ACME");
    upsert(&pool, &installation(&host, 1, "acme"), None).await?;

    upsert(&pool, &reinstalled, None).await?;
    let installations = list(&pool, &host).await?;

    clear_host(&pool, &host).await?;
    assert_eq!(installations, vec![reinstalled]);
    Ok(())
}

#[tokio::test]
async fn an_owner_is_found_whatever_the_case_of_its_login() -> anyhow::Result<()> {
    let Some(pool) = test_pool().await? else {
        return Ok(());
    };
    let host = unique_host();
    let acme = installation(&host, 1, "Acme");
    upsert(&pool, &acme, None).await?;

    let found = for_owner(&pool, &host, "aCME").await?;

    clear_host(&pool, &host).await?;
    assert_eq!(found, Some(acme));
    Ok(())
}

#[tokio::test]
async fn a_removed_installation_is_not_found() -> anyhow::Result<()> {
    let Some(pool) = test_pool().await? else {
        return Ok(());
    };
    let host = unique_host();
    upsert(&pool, &installation(&host, 1, "acme"), None).await?;

    remove(&pool, &host, 1).await?;
    let found = for_owner(&pool, &host, "acme").await?;

    clear_host(&pool, &host).await?;
    assert_eq!(found, None);
    Ok(())
}

#[tokio::test]
async fn a_suspended_installation_is_found_marked_suspended_until_resumed() -> anyhow::Result<()> {
    let Some(pool) = test_pool().await? else {
        return Ok(());
    };
    let host = unique_host();
    let acme = installation(&host, 1, "acme");
    upsert(&pool, &acme, None).await?;

    set_suspended(&pool, &host, 1, true).await?;
    let suspended = for_owner(&pool, &host, "acme").await?;
    set_suspended(&pool, &host, 1, false).await?;
    let resumed = for_owner(&pool, &host, "acme").await?;

    clear_host(&pool, &host).await?;
    assert_eq!(
        (suspended, resumed),
        (
            Some(Installation {
                suspended: true,
                ..acme.clone()
            }),
            Some(acme)
        )
    );
    Ok(())
}

#[tokio::test]
async fn a_second_upsert_of_the_same_installation_keeps_one_row() -> anyhow::Result<()> {
    let Some(pool) = test_pool().await? else {
        return Ok(());
    };
    let host = unique_host();
    let mut narrowed = installation(&host, 1, "acme");
    upsert(&pool, &narrowed, None).await?;
    narrowed.repository_selection = "selected".into();

    upsert(&pool, &narrowed, None).await?;
    let installations = list(&pool, &host).await?;

    clear_host(&pool, &host).await?;
    assert_eq!(installations, vec![narrowed]);
    Ok(())
}
