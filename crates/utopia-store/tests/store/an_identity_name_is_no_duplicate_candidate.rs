//! RC-065: an entity that holds an identity name (0071) is not offered as a duplicate candidate. The
//! containment search does not return it and is not run for a new one, the name-vector channel does not return it by a prose alias,
//! and a prose mention that attached to it by its exact name proposes no vector neighbours for it.
//! Prose names keep meeting each other as before. Skipped without `UTOPIA_DATABASE_URL`.

use serde_json::json;
use sqlx::PgPool;
use utopia_store::name_vectors;
use utopia_store::names::{record, NameSource};
use utopia_store::resolution::{resolve_identity_name, resolve_mention};
use uuid::Uuid;

/// A kb with one class, a body to run in it, then teardown.
async fn in_kb<F, Fut>(body: F) -> anyhow::Result<()>
where
    F: FnOnce(PgPool, Uuid, Uuid) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let [org, ws, kb, test] = std::array::from_fn(|_| Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations (id, name) VALUES ('{org}', 'no-candidate');
         INSERT INTO workspaces (id, org_id, name) VALUES ('{ws}', '{org}', 'no-candidate');
         INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ('{kb}', '{ws}', 'no-candidate');
         INSERT INTO entity_types (id, kb_id, key, label) VALUES ('{test}', '{kb}', 'test', 'Test');"
    ))
    .execute(&pool)
    .await?;
    let run = body(pool.clone(), kb, test).await;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}

/// One chunk: of a statements source whose names are identities, or of an upload (prose).
async fn chunk(pool: &PgPool, kb: Uuid, identity: bool) -> anyhow::Result<Uuid> {
    let (source, document, chunk) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    if identity {
        sqlx::query("INSERT INTO sources (id, kb_id, kind, name, config) VALUES ($1, $2, 'statements', 's', $3)")
            .bind(source)
            .bind(kb)
            .bind(json!({"names": "identity"}))
            .execute(pool)
            .await?;
    }
    sqlx::query("INSERT INTO documents (id, kb_id, filename, sha256, source_id) VALUES ($1, $2, 'd', $1::text, $3)")
        .bind(document)
        .bind(kb)
        .bind(identity.then_some(source))
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ($1, $2, $3, 0, 'text')",
    )
    .bind(chunk)
    .bind(kb)
    .bind(document)
    .execute(pool)
    .await?;
    Ok(chunk)
}

/// A live entity of the class, known by `name` from `chunk`; returns the entity and its name fact.
async fn entity(
    pool: &PgPool,
    kb: Uuid,
    class: Uuid,
    name: &str,
    chunk_id: Uuid,
) -> anyhow::Result<(Uuid, Uuid)> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO entities (id, kb_id, type_id, canonical_name, profile_embedding, profile_n)
         VALUES ($1, $2, $3, $4, '[1,0,0]'::vector, 1)",
    )
    .bind(id)
    .bind(kb)
    .bind(class)
    .bind(name)
    .execute(pool)
    .await?;
    let fact = named(pool, kb, id, name, chunk_id).await?;
    Ok((id, fact))
}

async fn named(
    pool: &PgPool,
    kb: Uuid,
    entity: Uuid,
    name: &str,
    chunk_id: Uuid,
) -> anyhow::Result<Uuid> {
    record(
        pool,
        kb,
        entity,
        name,
        Some(NameSource {
            chunk_id,
            quote: name,
        }),
        None,
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("no name fact"))
}

fn others(r: &utopia_store::resolution::Resolution, reason: &str) -> Vec<Uuid> {
    r.reviews
        .iter()
        .filter(|v| v.reason.starts_with(reason))
        .map(|v| v.other_id)
        .collect()
}

#[tokio::test]
async fn a_prose_name_contained_in_an_identity_name_pairs_only_with_the_prose_name_that_contains_it(
) -> anyhow::Result<()> {
    in_kb(|pool, kb, test| async move {
        let pushed = chunk(&pool, kb, true).await?;
        let prose = chunk(&pool, kb, false).await?;
        entity(&pool, kb, test, "acme lines item parses a range", pushed).await?;
        let (written, _) = entity(&pool, kb, test, "the lines item of a test", prose).await?;

        let mention =
            resolve_mention(&pool, kb, Some(test), "lines item", None, None, None, &[]).await?;

        assert_eq!(
            (mention.created, others(&mention, "contains|")),
            (true, vec![written])
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_prose_name_an_identity_name_ends_with_pairs_with_it_by_containment() -> anyhow::Result<()>
{
    in_kb(|pool, kb, test| async move {
        let pushed = chunk(&pool, kb, true).await?;
        let (section, _) = entity(
            &pool,
            kb,
            test,
            "re-cinq/otto:specs/x/spec.md#s:fr-105",
            pushed,
        )
        .await?;

        let mention =
            resolve_mention(&pool, kb, Some(test), "FR-105", None, None, None, &[]).await?;

        assert_eq!(
            (mention.created, others(&mention, "contains|")),
            (true, vec![section])
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_new_identity_name_is_not_paired_with_the_prose_names_around_it() -> anyhow::Result<()> {
    in_kb(|pool, kb, test| async move {
        let prose = chunk(&pool, kb, false).await?;
        entity(&pool, kb, test, "lines item", prose).await?;
        entity(
            &pool,
            kb,
            test,
            "notes on acme lines item parses a range",
            prose,
        )
        .await?;

        let pushed = resolve_identity_name(
            &pool,
            kb,
            Some(test),
            "acme lines item parses a range",
            None,
            None,
            &[],
        )
        .await?;

        assert_eq!((pushed.created, pushed.reviews.len()), (true, 0));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_new_identity_name_pairs_with_the_prose_entity_named_by_its_end() -> anyhow::Result<()> {
    in_kb(|pool, kb, test| async move {
        let prose = chunk(&pool, kb, false).await?;
        let (requirement, _) = entity(&pool, kb, test, "FR-105", prose).await?;

        let pushed = resolve_identity_name(
            &pool,
            kb,
            Some(test),
            "re-cinq/otto:specs/x/spec.md#s:fr-105",
            None,
            None,
            &[],
        )
        .await?;

        assert_eq!(
            (pushed.created, others(&pushed, "contains|")),
            (true, vec![requirement])
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_new_identity_name_is_not_paired_with_an_end_of_a_class_that_never_merges_with_it(
) -> anyhow::Result<()> {
    in_kb(|pool, kb, test| async move {
        let prose = chunk(&pool, kb, false).await?;
        let other_class = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO entity_types (id, kb_id, key, label) VALUES ($1, $2, 'other', 'Other')",
        )
        .bind(other_class)
        .bind(kb)
        .execute(&pool)
        .await?;
        entity(&pool, kb, other_class, "FR-105", prose).await?;

        let pushed = resolve_identity_name(
            &pool,
            kb,
            Some(test),
            "re-cinq/otto:specs/x/spec.md#s:fr-105",
            None,
            None,
            &[],
        )
        .await?;

        assert_eq!(
            (pushed.created, others(&pushed, "contains|")),
            (true, Vec::new())
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_identity_name_split_from_two_holders_is_not_paired_by_containment() -> anyhow::Result<()>
{
    in_kb(|pool, kb, test| async move {
        let pushed = chunk(&pool, kb, true).await?;
        let prose = chunk(&pool, kb, false).await?;
        entity(&pool, kb, test, "acme lines item", pushed).await?;
        entity(&pool, kb, test, "acme lines item", pushed).await?;
        entity(&pool, kb, test, "notes on acme lines item", prose).await?;
        let unlike_both = [0.0, 1.0, 0.0];

        let third = resolve_identity_name(
            &pool,
            kb,
            Some(test),
            "acme lines item",
            Some(&unlike_both),
            None,
            &[],
        )
        .await?;

        assert_eq!((third.created, others(&third, "contains|")), (true, vec![]));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_identity_entity_is_not_contained_by_the_prose_alias_it_also_carries(
) -> anyhow::Result<()> {
    in_kb(|pool, kb, test| async move {
        let pushed = chunk(&pool, kb, true).await?;
        let prose = chunk(&pool, kb, false).await?;
        let (file, _) = entity(&pool, kb, test, "acme/src/range.ts", pushed).await?;
        named(&pool, kb, file, "the range reader module", prose).await?;

        let mention =
            resolve_mention(&pool, kb, Some(test), "range reader", None, None, None, &[]).await?;

        assert_eq!(
            (mention.created, others(&mention, "contains|")),
            (true, vec![])
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_identity_entity_is_not_a_neighbour_by_the_vector_of_its_prose_alias(
) -> anyhow::Result<()> {
    in_kb(|pool, kb, test| async move {
        let pushed = chunk(&pool, kb, true).await?;
        let prose = chunk(&pool, kb, false).await?;
        let (file, _) = entity(&pool, kb, test, "acme/src/range.ts", pushed).await?;
        let alias = named(&pool, kb, file, "module reading ranges", prose).await?;
        let (note, note_name) = entity(&pool, kb, test, "notes on reading ranges", prose).await?;
        name_vectors::set(
            &pool,
            kb,
            &[
                (alias, file, vec![1.0, 0.0, 0.0]),
                (note_name, note, vec![0.9, 0.1, 0.0]),
            ],
        )
        .await?;

        let mention = resolve_mention(
            &pool,
            kb,
            Some(test),
            "range reader",
            None,
            Some(&[1.0, 0.0, 0.0]),
            None,
            &[],
        )
        .await?;

        assert_eq!(others(&mention, "name_vector|"), vec![note]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_prose_mention_of_an_identity_name_attaches_to_it_and_proposes_no_neighbour(
) -> anyhow::Result<()> {
    in_kb(|pool, kb, test| async move {
        let pushed = chunk(&pool, kb, true).await?;
        let prose = chunk(&pool, kb, false).await?;
        let (file, _) = entity(&pool, kb, test, "acme/src/range.ts", pushed).await?;
        let (note, note_name) = entity(&pool, kb, test, "acme/src/ranges.md", prose).await?;
        name_vectors::set(&pool, kb, &[(note_name, note, vec![1.0, 0.0, 0.0])]).await?;
        let same_profile = [1.0, 0.0, 0.0];

        let mention = resolve_mention(
            &pool,
            kb,
            Some(test),
            "acme/src/range.ts",
            Some(&same_profile),
            Some(&[1.0, 0.0, 0.0]),
            None,
            &[],
        )
        .await?;

        assert_eq!(
            (mention.entity_id, mention.created, mention.reviews.len()),
            (file, false, 0)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn two_prose_names_still_meet_by_their_name_vectors() -> anyhow::Result<()> {
    in_kb(|pool, kb, test| async move {
        let prose = chunk(&pool, kb, false).await?;
        let (note, note_name) = entity(&pool, kb, test, "range reader notes", prose).await?;
        name_vectors::set(&pool, kb, &[(note_name, note, vec![1.0, 0.0, 0.0])]).await?;

        let mention = resolve_mention(
            &pool,
            kb,
            Some(test),
            "reader of ranges",
            None,
            Some(&[1.0, 0.0, 0.0]),
            None,
            &[],
        )
        .await?;

        assert_eq!(others(&mention, "name_vector|"), vec![note]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_new_identity_name_in_a_numbered_folder_pairs_with_the_prose_entity_named_by_its_end(
) -> anyhow::Result<()> {
    in_kb(|pool, kb, test| async move {
        let prose = chunk(&pool, kb, false).await?;
        let (requirement, _) = entity(&pool, kb, test, "FR-105", prose).await?;

        let pushed = resolve_identity_name(
            &pool,
            kb,
            Some(test),
            "re-cinq/otto:specs/018-external-floor/spec.md#s:fr-105",
            None,
            None,
            &[],
        )
        .await?;

        assert_eq!(
            (pushed.created, others(&pushed, "contains|")),
            (true, vec![requirement])
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_prose_name_an_identity_name_in_a_numbered_folder_ends_with_pairs_with_it_by_containment(
) -> anyhow::Result<()> {
    in_kb(|pool, kb, test| async move {
        let pushed = chunk(&pool, kb, true).await?;
        let (section, _) = entity(
            &pool,
            kb,
            test,
            "re-cinq/otto:specs/018-external-floor/spec.md#s:fr-105",
            pushed,
        )
        .await?;

        let mention =
            resolve_mention(&pool, kb, Some(test), "FR-105", None, None, None, &[]).await?;

        assert_eq!(
            (mention.created, others(&mention, "contains|")),
            (true, vec![section])
        );
        Ok(())
    })
    .await
}
