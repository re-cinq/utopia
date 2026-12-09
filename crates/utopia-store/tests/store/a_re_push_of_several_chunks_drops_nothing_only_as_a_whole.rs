//! Whether a re-push dropped nothing (RC-048) is answered for the whole version: each new chunk carries over from the previous
//! version's chunk at its own position, and the version dropped nothing only when its chunks together carried every fact the
//! document's earlier versions remember.

use sqlx::PgPool;
use utopia_store::pushed_memo;
use uuid::Uuid;

/// A document whose first version stated `k0` at position 0 and `k1` at position 1, and whose second version has one live chunk at
/// each position. Returns `(org, doc, new chunks)`
async fn two_chunks(pool: &PgPool, name: &str) -> anyhow::Result<(Uuid, Uuid, [Uuid; 2])> {
    let [org, ws, kb, source, doc, old0, old1, new0, new1, ada, a, b, f0, f1] =
        std::array::from_fn(|_| Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','{name}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{name}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','{name}');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES
              ('{ada}','{kb}','Ada'), ('{a}','{kb}','A'), ('{b}','{kb}','B');
         INSERT INTO sources(id,kb_id,kind,name) VALUES ('{source}','{kb}','statements','mirror');
         INSERT INTO documents(id,kb_id,filename,sha256,source_id) VALUES
              ('{doc}','{kb}','a.json','sha-a','{source}');
         INSERT INTO chunks(id,kb_id,document_id,seq,text,doc_version,superseded_at,extracted_at) VALUES
              ('{old0}','{kb}','{doc}',0,'v1 #0',1,now(),now()),
              ('{old1}','{kb}','{doc}',1,'v1 #1',1,now(),now()),
              ('{new0}','{kb}','{doc}',0,'v2 #0',2,NULL,NULL),
              ('{new1}','{kb}','{doc}',1,'v2 #1',2,NULL,NULL);
         INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase,confidence) VALUES
              ('{f0}','{kb}','{ada}','{a}','open','knows',1.0),
              ('{f1}','{kb}','{ada}','{b}','open','knows',1.0);
         INSERT INTO fact_evidence (fact_id,chunk_id,document_id,doc_version) VALUES
              ('{f0}','{old0}','{doc}',1), ('{f1}','{old1}','{doc}',1);
         INSERT INTO pushed_statement_writes (chunk_id,ord,key,fact_id) VALUES
              ('{old0}',0,'k0','{f0}'), ('{old1}',0,'k1','{f1}');"
    ))
    .execute(pool)
    .await?;
    Ok((org, doc, [new0, new1]))
}

/// Carries each new chunk over with its keys, the way the extraction does, and answers whether the version dropped nothing
async fn re_push(pool: &PgPool, doc: Uuid, chunks: [(Uuid, &[&str]); 2]) -> anyhow::Result<bool> {
    let earlier = pushed_memo::earlier_facts(pool, doc).await?;
    let mut carried = Vec::new();
    for (chunk, keys) in chunks {
        let keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
        carried.push(pushed_memo::carry_over(pool, doc, chunk, &keys).await?);
    }
    Ok(pushed_memo::dropped_nothing(&earlier, &carried))
}

#[tokio::test]
async fn a_re_push_of_two_chunks_that_only_adds_drops_nothing() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, doc, [new0, new1]) = two_chunks(&pool, "several-chunks-add").await?;

    let dropped_nothing = re_push(&pool, doc, [(new0, &["k0", "k2"]), (new1, &["k1"])]).await;

    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    assert!(dropped_nothing?, "each chunk kept what its position stated");
    Ok(())
}

#[tokio::test]
async fn a_re_push_of_two_chunks_that_drops_in_the_second_drops_something() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, doc, [new0, new1]) = two_chunks(&pool, "several-chunks-drop").await?;

    let dropped_nothing = re_push(&pool, doc, [(new0, &["k0"]), (new1, &["k3"])]).await;

    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    assert!(!dropped_nothing?, "the second chunk no longer states k1");
    Ok(())
}
