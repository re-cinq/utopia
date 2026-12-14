//! A review side lists every name of its entity with one sentence it was read from, so a person can tell
//! a mishearing ("Laura", "law" for "Lore") from a real alias.

use sqlx::PgPool;
use utopia_core::models::{NameEvidence, NameExample};
use utopia_store::names::{self, NameSource};
use utopia_store::resolution::{self, TypeFilter};
use uuid::Uuid;

async fn chunk_of(
    pool: &PgPool,
    kb: Uuid,
    filename: &str,
    text: &str,
) -> anyhow::Result<(Uuid, Uuid)> {
    let (document, chunk) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO documents (id, kb_id, filename, sha256) VALUES ($1, $2, $3, $1::text)",
    )
    .bind(document)
    .bind(kb)
    .bind(filename)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ($1, $2, $3, 0, $4)",
    )
    .bind(chunk)
    .bind(kb)
    .bind(document)
    .bind(text)
    .execute(pool)
    .await?;
    Ok((document, chunk))
}

async fn seed_kb(pool: &PgPool) -> anyhow::Result<(Uuid, Uuid)> {
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'name-examples-test')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'name-examples-test')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'name-examples-test')")
        .bind(kb)
        .bind(ws)
        .execute(pool)
        .await?;
    Ok((org, kb))
}

async fn seed_pair(pool: &PgPool, kb: Uuid) -> anyhow::Result<(Uuid, Uuid)> {
    let (lore, other) = (Uuid::now_v7(), Uuid::now_v7());
    for (id, name) in [(lore, "Lore"), (other, "Lorry")] {
        sqlx::query("INSERT INTO entities (id, kb_id, canonical_name) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(kb)
            .bind(name)
            .execute(pool)
            .await?;
    }
    sqlx::query(
        "INSERT INTO resolution_reviews (id, kb_id, left_id, right_id, stage, status, score, reason)
         VALUES ($1, $2, $3, $4, 'human', 'pending', 0.8, 'namesake')",
    )
    .bind(Uuid::now_v7())
    .bind(kb)
    .bind(lore)
    .bind(other)
    .execute(pool)
    .await?;
    Ok((lore, other))
}

async fn drop_kb(pool: &PgPool, org: Uuid, kb: Uuid) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM knowledge_bases WHERE id = $1")
        .bind(kb)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_bare_name_quote_is_read_in_its_chunk_and_a_sentence_quote_stands() -> anyhow::Result<()>
{
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb) = seed_kb(&pool).await?;

    let run = async {
        let (lore, other) = seed_pair(&pool, kb).await?;
        let transcript =
            "Bogdan Szabo: I will look at what's missing from Laura so we can do another release.";
        let sentence = "The law firm asked us to review the contract before Friday.";
        let (transcript_doc, transcript_chunk) =
            chunk_of(&pool, kb, "standup.txt", transcript).await?;
        let (contract_doc, contract_chunk) = chunk_of(&pool, kb, "contract.md", sentence).await?;

        let lore_fact = names::record(&pool, kb, lore, "Lore", None, None)
            .await?
            .unwrap();
        let laura_fact = names::record(
            &pool,
            kb,
            lore,
            "Laura",
            Some(NameSource {
                chunk_id: transcript_chunk,
                quote: "Laura",
            }),
            None,
        )
        .await?
        .unwrap();
        let law_fact = names::record(
            &pool,
            kb,
            lore,
            "law",
            Some(NameSource {
                chunk_id: contract_chunk,
                quote: sentence,
            }),
            None,
        )
        .await?
        .unwrap();
        names::record(&pool, kb, other, "Lorry", None, None).await?;
        let page = resolution::list_reviews(&pool, kb, TypeFilter::Any, 10, 0).await?;

        let expected = vec![
            NameExample {
                fact_id: lore_fact,
                name: "Lore".into(),
                primary: true,
                example: None,
            },
            NameExample {
                fact_id: laura_fact,
                name: "Laura".into(),
                primary: false,
                example: Some(NameEvidence {
                    quote: transcript.into(),
                    filename: "standup.txt".into(),
                    document_id: transcript_doc,
                    chunk_id: transcript_chunk,
                }),
            },
            NameExample {
                fact_id: law_fact,
                name: "law".into(),
                primary: false,
                example: Some(NameEvidence {
                    quote: sentence.into(),
                    filename: "contract.md".into(),
                    document_id: contract_doc,
                    chunk_id: contract_chunk,
                }),
            },
        ];
        let side = [&page[0].left, &page[0].right]
            .into_iter()
            .find(|side| side.id == lore)
            .expect("the Lore side");
        assert_eq!(side.names, expected);
        anyhow::Ok(())
    }
    .await;

    drop_kb(&pool, org, kb).await?;
    run
}

#[tokio::test]
async fn a_bare_name_quote_shows_only_the_transcript_line_holding_it() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb) = seed_kb(&pool).await?;

    let run = async {
        let (lore, _other) = seed_pair(&pool, kb).await?;
        let transcript = "49:32 Sprecher 7\nSo maybe Danil,\n49:35 Sprecher 7\nWe can do this together and provide a list that you can add to Lord and after it.\n49:45 Sprecher 1";
        let (document, chunk) = chunk_of(&pool, kb, "call.txt", transcript).await?;
        let lord_fact = names::record(
            &pool,
            kb,
            lore,
            "Lord",
            Some(NameSource { chunk_id: chunk, quote: "Lord" }),
            None,
        )
        .await?
        .unwrap();

        let page = resolution::list_reviews(&pool, kb, TypeFilter::Any, 10, 0).await?;

        let side = [&page[0].left, &page[0].right]
            .into_iter()
            .find(|side| side.id == lore)
            .expect("the Lore side");
        let lord = side.names.iter().find(|name| name.fact_id == lord_fact);
        assert_eq!(
            lord,
            Some(&NameExample {
                fact_id: lord_fact,
                name: "Lord".into(),
                primary: false,
                example: Some(NameEvidence {
                    quote: "We can do this together and provide a list that you can add to Lord and after it.".into(),
                    filename: "call.txt".into(),
                    document_id: document,
                    chunk_id: chunk,
                }),
            })
        );
        anyhow::Ok(())
    }
    .await;

    drop_kb(&pool, org, kb).await?;
    run
}
