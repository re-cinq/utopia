//! A typed row copies its statements' evidence and role words a batch of rows at a time, superseded
//! chunks included, and a second pass copies nothing twice.
use super::{copy_batch, copy_provenance, materialize};
use sqlx::PgPool;
use uuid::Uuid;

#[tokio::test]
async fn a_typed_row_copies_its_statements_evidence_in_batches() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let [org, ws, kb, person, town, based_in, binding, doc] =
        std::array::from_fn(|_| Uuid::now_v7());
    let [ada, bea, cy, port] = std::array::from_fn(|_| Uuid::now_v7());
    let [old, live] = std::array::from_fn(|_| Uuid::now_v7());
    let [says_ada, says_bea, says_cy] = std::array::from_fn(|_| Uuid::now_v7());
    let run = async {
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','provenance-copy');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','provenance-copy');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','provenance-copy');
             INSERT INTO entity_types(id,kb_id,key,label,color,shape) VALUES
                  ('{person}','{kb}','person','person','#7fd0ff','circle'),
                  ('{town}','{kb}','town','town','#7fd0ff','circle');
             INSERT INTO relation_types(id,kb_id,key,label,temporal)
                  VALUES ('{based_in}','{kb}','based_in','based in','state');
             INSERT INTO entities(id,kb_id,type_id,canonical_name) VALUES
                  ('{ada}','{kb}','{person}','Ada'), ('{bea}','{kb}','{person}','Bea'),
                  ('{cy}','{kb}','{person}','Cy'), ('{port}','{kb}','{town}','Port Ellen');
             INSERT INTO phrase_bindings
                  (id,kb_id,phrase,subject_type_id,object_type_id,object_is_value,
                   relation_type_id,direction,status)
                  VALUES ('{binding}','{kb}','is based in','{person}','{town}',false,
                          '{based_in}','forward','bound');
             INSERT INTO documents(id,kb_id,filename,sha256) VALUES ('{doc}','{kb}','a.md','sha-a');
             INSERT INTO chunks(id,kb_id,document_id,seq,text,superseded_at) VALUES
                  ('{old}','{kb}','{doc}',0,'v1',now()),
                  ('{live}','{kb}','{doc}',1,'v2',NULL);
             INSERT INTO facts(id,kb_id,subject_id,object_id,layer,phrase,confidence) VALUES
                  ('{says_ada}','{kb}','{ada}','{port}','open','is based in',0.9),
                  ('{says_bea}','{kb}','{bea}','{port}','open','is based in',0.9),
                  ('{says_cy}','{kb}','{cy}','{port}','open','is based in',0.9);
             INSERT INTO fact_evidence(fact_id,chunk_id,document_id,quote) VALUES
                  ('{says_ada}','{old}','{doc}','q'), ('{says_ada}','{live}','{doc}','q'),
                  ('{says_bea}','{live}','{doc}','q'), ('{says_cy}','{live}','{doc}','q');
             INSERT INTO statement_qualifiers(fact_id,role,value,chunk_id) VALUES
                  ('{says_ada}','lines','\"1-2\"','{old}'), ('{says_ada}','lines','\"3-4\"','{live}');"
        ))
        .execute(&pool)
        .await?;

        materialize(&pool, kb).await?;
        let typed: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT t.id, t.subject_id FROM facts t
              WHERE t.kb_id = $1 AND t.layer = 'typed' AND t.invalidated_at IS NULL
              ORDER BY t.id",
        )
        .bind(kb)
        .fetch_all(&pool)
        .await?;
        assert_eq!(typed.len(), 3);
        let of_ada = typed.iter().find(|(_, subject)| *subject == ada).unwrap().0;
        let copied = |fact: Uuid| {
            let pool = pool.clone();
            async move {
                let evidence: Vec<Uuid> =
                    sqlx::query_scalar("SELECT chunk_id FROM fact_evidence WHERE fact_id = $1")
                        .bind(fact)
                        .fetch_all(&pool)
                        .await?;
                let roles: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT chunk_id FROM statement_qualifiers WHERE fact_id = $1",
                )
                .bind(fact)
                .fetch_all(&pool)
                .await?;
                anyhow::Ok((evidence, roles))
            }
        };
        let sorted = |mut v: Vec<Uuid>| {
            v.sort();
            v
        };
        let both = sorted(vec![old, live]);
        let (evidence, roles) = copied(of_ada).await?;
        assert_eq!((sorted(evidence), sorted(roles)), (both.clone(), both.clone()));

        // The copy one batch of one row at a time: every row gets its copy back, once
        let ids: Vec<Uuid> = typed.iter().map(|(id, _)| *id).collect();
        sqlx::query("DELETE FROM fact_evidence WHERE fact_id = ANY($1)")
            .bind(&ids)
            .execute(&pool)
            .await?;
        sqlx::query("DELETE FROM statement_qualifiers WHERE fact_id = ANY($1)")
            .bind(&ids)
            .execute(&pool)
            .await?;
        let mut tx = pool.begin().await?;
        assert_eq!(copy_provenance(&mut tx, kb, 1).await?, 6);
        tx.commit().await?;
        for (id, subject) in &typed {
            let evidence = sorted(copied(*id).await?.0);
            let want = if *subject == ada { both.clone() } else { vec![live] };
            assert_eq!(evidence, want);
        }
        let mut tx = pool.begin().await?;
        assert_eq!(copy_provenance(&mut tx, kb, 1).await?, 0);
        tx.commit().await?;

        // A row retired after its batch was chosen gets nothing: the copy checks it again
        let of_bea = typed.iter().find(|(_, subject)| *subject == bea).unwrap().0;
        sqlx::query("DELETE FROM fact_evidence WHERE fact_id = $1")
            .bind(of_bea)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE facts SET invalidated_at = now() WHERE id = $1")
            .bind(of_bea)
            .execute(&pool)
            .await?;
        let mut tx = pool.begin().await?;
        assert_eq!(copy_batch(&mut tx, &[of_bea]).await?, 0);
        tx.commit().await?;
        assert_eq!(copied(of_bea).await?.0, Vec::<Uuid>::new());
        anyhow::Ok(())
    }
    .await;
    sqlx::raw_sql(&format!(
        "DELETE FROM jobs WHERE payload->>'kb_id' = '{kb}';
         DELETE FROM knowledge_bases WHERE id = '{kb}';
         DELETE FROM organizations WHERE id = '{org}';"
    ))
    .execute(&pool)
    .await?;
    run
}
