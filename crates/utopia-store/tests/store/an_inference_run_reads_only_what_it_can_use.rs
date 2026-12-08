//! RC-042: an inference run reads only the relation facts it can use.
//!
//! A run used to read every asserted relation fact of a base into memory, about 2.5 million on a large base, although most
//! predicates carry no axiom and no rule reads them. Those facts can neither be extended nor block anything, so the run now
//! reads only facts of a predicate that has an axiom, that an axiom lands on (an inverse or a super-property), or that an
//! enabled rule joins over or concludes. The report's `edges` counts the facts the run read.

use sqlx::PgPool;
use utopia_store::reasoning;
use uuid::Uuid;

struct Fixture {
    kb: Uuid,
    /// Transitive
    part_of: Uuid,
    /// No axiom; no rule reads it
    mentions: Uuid,
    /// A sub-property of `employed_by`
    works_at: Uuid,
    /// No axiom of its own: only the target of `works_at`
    employed_by: Uuid,
    a: Uuid,
    b: Uuid,
    c: Uuid,
}

async fn seed(pool: &PgPool) -> anyhow::Result<Fixture> {
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let etype = Uuid::now_v7();
    let (part_of, mentions, works_at, employed_by) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());

    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'reads-what-it-uses')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'reads-what-it-uses')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'reads-what-it-uses')",
    )
    .bind(kb)
    .bind(ws)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO entity_types (id, kb_id, key, label) VALUES ($1, $2, 'thing', 'Thing')",
    )
    .bind(etype)
    .bind(kb)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO relation_types (id, kb_id, key, label, is_transitive)
         VALUES ($1, $2, 'part_of', 'part of', TRUE),
                ($3, $2, 'mentions', 'mentions', FALSE),
                ($4, $2, 'employed_by', 'employed by', FALSE)",
    )
    .bind(part_of)
    .bind(kb)
    .bind(mentions)
    .bind(employed_by)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO relation_types (id, kb_id, key, label, sub_property_of)
         VALUES ($1, $2, 'works_at', 'works at', $3)",
    )
    .bind(works_at)
    .bind(kb)
    .bind(employed_by)
    .execute(pool)
    .await?;
    for (id, name) in [(a, "Acme"), (b, "Beta"), (c, "Cyrus")] {
        sqlx::query(
            "INSERT INTO entities (id, kb_id, type_id, canonical_name) VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(kb)
        .bind(etype)
        .bind(name)
        .execute(pool)
        .await?;
    }
    Ok(Fixture {
        kb,
        part_of,
        mentions,
        works_at,
        employed_by,
        a,
        b,
        c,
    })
}

async fn fact(pool: &PgPool, kb: Uuid, (s, p, o): (Uuid, Uuid, Uuid)) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_id, attested_from)
         VALUES ($1, $2, $3, $4, $5, '2026-01-01T00:00:00Z'::timestamptz)",
    )
    .bind(Uuid::now_v7())
    .bind(kb)
    .bind(s)
    .bind(p)
    .bind(o)
    .execute(pool)
    .await?;
    Ok(())
}

/// Live derived facts: (subject, predicate, object)
async fn live_derived(pool: &PgPool, kb: Uuid) -> anyhow::Result<Vec<(Uuid, Uuid, Uuid)>> {
    Ok(sqlx::query_as(
        "SELECT subject_id, predicate_id, object_id FROM derived_facts
          WHERE kb_id = $1 AND invalidated_at IS NULL
          ORDER BY subject_id, predicate_id, object_id",
    )
    .bind(kb)
    .fetch_all(pool)
    .await?)
}

#[tokio::test]
async fn a_run_leaves_facts_no_axiom_or_rule_can_use_unread() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let f = seed(&pool).await?;

    fact(&pool, f.kb, (f.a, f.part_of, f.b)).await?;
    fact(&pool, f.kb, (f.b, f.part_of, f.c)).await?;
    for (s, o) in [(f.a, f.b), (f.b, f.c), (f.c, f.a)] {
        fact(&pool, f.kb, (s, f.mentions, o)).await?;
    }

    let r = reasoning::materialize(&pool, f.kb).await?;
    assert_eq!(
        r.edges, 2,
        "only the two part_of facts are read, not the three mentions facts"
    );
    assert_eq!(
        live_derived(&pool, f.kb).await?,
        vec![(f.a, f.part_of, f.c)],
        "the transitive step still lands"
    );

    // An axiom declared later makes the next run read that predicate's facts: nothing else needs to change
    sqlx::query("UPDATE relation_types SET is_symmetric = TRUE WHERE id = $1")
        .bind(f.mentions)
        .execute(&pool)
        .await?;
    let r = reasoning::materialize(&pool, f.kb).await?;
    assert_eq!(
        r.edges, 5,
        "mentions now has an axiom, so its three facts are read too"
    );
    Ok(())
}

#[tokio::test]
async fn a_base_with_no_axiom_and_no_rule_reads_no_facts() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let f = seed(&pool).await?;
    // Like the Lore repository bases: relation types without a single axiom, and no rule
    sqlx::query(
        "UPDATE relation_types SET is_transitive = FALSE, sub_property_of = NULL WHERE kb_id = $1",
    )
    .bind(f.kb)
    .execute(&pool)
    .await?;
    for (s, o) in [(f.a, f.b), (f.b, f.c)] {
        fact(&pool, f.kb, (s, f.part_of, o)).await?;
        fact(&pool, f.kb, (s, f.mentions, o)).await?;
    }

    let r = reasoning::materialize(&pool, f.kb).await?;
    assert_eq!(r.edges, 0, "no predicate is usable, so no fact is read");
    assert!(live_derived(&pool, f.kb).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_assertion_on_an_inverse_still_blocks_its_derivation() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let f = seed(&pool).await?;
    let (parent_of, child_of) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO relation_types (id, kb_id, key, label) VALUES ($1, $2, 'child_of', 'child of')",
    )
    .bind(child_of)
    .bind(f.kb)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO relation_types (id, kb_id, key, label, inverse_of)
         VALUES ($1, $2, 'parent_of', 'parent of', $3)",
    )
    .bind(parent_of)
    .bind(f.kb)
    .bind(child_of)
    .execute(&pool)
    .await?;

    // `child_of` is the inverse an axiom lands on: its assertion is read and stops a derived copy
    fact(&pool, f.kb, (f.a, parent_of, f.b)).await?;
    fact(&pool, f.kb, (f.b, child_of, f.a)).await?;
    fact(&pool, f.kb, (f.c, parent_of, f.b)).await?;

    let r = reasoning::materialize(&pool, f.kb).await?;
    assert_eq!(r.edges, 3);
    assert_eq!(
        live_derived(&pool, f.kb).await?,
        vec![(f.b, child_of, f.c)],
        "only the derivation with no matching assertion lands"
    );
    Ok(())
}

#[tokio::test]
async fn an_assertion_on_a_super_property_still_blocks_its_derivation() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let f = seed(&pool).await?;

    // `employed_by` has no axiom, but `works_at` lands on it: its assertion must be read, or the
    // run would store a second, derived copy of a fact that is already asserted
    fact(&pool, f.kb, (f.a, f.works_at, f.b)).await?;
    fact(&pool, f.kb, (f.a, f.employed_by, f.b)).await?;
    fact(&pool, f.kb, (f.c, f.works_at, f.b)).await?;

    let r = reasoning::materialize(&pool, f.kb).await?;
    assert_eq!(r.edges, 3);
    assert_eq!(
        live_derived(&pool, f.kb).await?,
        vec![(f.c, f.employed_by, f.b)],
        "only the derivation with no matching assertion lands"
    );
    Ok(())
}
