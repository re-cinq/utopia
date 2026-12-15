//! RC-073 decisions 2 and 3: a live chunk is offered to the errata model for additions once; the offers are recorded per run.
//! Skipped without `UTOPIA_DATABASE_URL`.

use sqlx::PgPool;
use utopia_store::errata::{self, UnofferedChunk};
use uuid::Uuid;

#[tokio::test]
async fn a_chunk_offered_for_additions_is_not_offered_again() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let org = Uuid::now_v7();
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'offered')")
        .bind(org)
        .execute(&pool)
        .await?;

    let run = async {
        let (ws, kb, doc) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let chunks = [Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()];
        sqlx::raw_sql(&format!(
            "INSERT INTO workspaces (id, org_id, name) VALUES ('{ws}', '{org}', 'offered');
             INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ('{kb}', '{ws}', 'offered');
             INSERT INTO documents (id, kb_id, filename, sha256) VALUES ('{doc}', '{kb}', 'acme.txt', 'x');
             INSERT INTO chunks (id, kb_id, document_id, seq, text, superseded_at) VALUES
                 ('{c0}', '{kb}', '{doc}', 0, 'first', NULL),
                 ('{c1}', '{kb}', '{doc}', 1, 'second', NULL),
                 ('{c2}', '{kb}', '{doc}', 2, 'third', NULL),
                 ('{c3}', '{kb}', '{doc}', 3, 'old', now());",
            c0 = chunks[0],
            c1 = chunks[1],
            c2 = chunks[2],
            c3 = chunks[3],
        ))
        .execute(&pool)
        .await?;

        let run_id = errata::start_run(&pool, kb, doc, 0, 0).await?;
        errata::mark_offered(&pool, run_id, &[chunks[1]]).await?;

        assert_eq!(
            errata::unoffered_chunks(&pool, doc).await?,
            vec![
                UnofferedChunk { chunk_id: chunks[0], seq: 0, text: "first".into() },
                UnofferedChunk { chunk_id: chunks[2], seq: 2, text: "third".into() },
            ]
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;

    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}
