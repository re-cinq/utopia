//! A re-push that carries a statement over moves its evidence (RC-046): the statement's evidence row and role word on the previous
//! version's chunk, and the copies the typed row that follows it took of them, leave that chunk for the new one. No row is added, and the
//! witness the row carried stays on it.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// `(org, kb, doc, old, new, ada, port, based_in)` of [`a_pushed_document`]
type PushedDocument = (Uuid, Uuid, Uuid, Uuid, Uuid, Uuid, Uuid, Uuid);

/// `(chunk, document version, quote, witness date)` of one evidence row
type PlainRow = (Uuid, Option<i32>, Option<String>, Option<DateTime<Utc>>);

/// `(fact, chunk, document version, witness date, witness name)` of one evidence row
type EvidenceRow = (
    Uuid,
    Uuid,
    Option<i32>,
    Option<DateTime<Utc>>,
    Option<String>,
);

#[tokio::test]
async fn carrying_a_statement_over_moves_its_evidence_and_its_typed_rows_copies(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let [org, ws, kb, source, doc, old, new, ada, port, based_in] =
        std::array::from_fn(|_| Uuid::now_v7());
    let [statement, typed] = std::array::from_fn(|_| Uuid::now_v7());
    let witnessed: DateTime<Utc> = "2026-12-01T10:00:00Z".parse()?;
    let run = async {
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','carry-moves');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','carry-moves');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','carry-moves');
             INSERT INTO entities(id,kb_id,canonical_name) VALUES
                  ('{ada}','{kb}','Ada'), ('{port}','{kb}','Port Ellen');
             INSERT INTO relation_types (id,kb_id,key,label,temporal)
                  VALUES ('{based_in}','{kb}','based_in','based in','state');
             INSERT INTO sources(id,kb_id,kind,name) VALUES ('{source}','{kb}','statements','mirror');
             INSERT INTO documents(id,kb_id,filename,sha256,source_id) VALUES
                  ('{doc}','{kb}','a.json','sha-a','{source}');
             INSERT INTO chunks(id,kb_id,document_id,seq,text,doc_version,superseded_at,extracted_at) VALUES
                  ('{old}','{kb}','{doc}',0,'v1',1,now(),now()),
                  ('{new}','{kb}','{doc}',0,'v2',2,NULL,NULL);
             INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase,confidence) VALUES
                  ('{statement}','{kb}','{ada}','{port}','open','is based in',1.0);
             INSERT INTO facts (id,kb_id,subject_id,predicate_id,object_id,layer,confidence) VALUES
                  ('{typed}','{kb}','{ada}','{based_in}','{port}','typed',1.0);
             INSERT INTO typed_fact_sources (fact_id, statement_id) VALUES ('{typed}','{statement}');
             INSERT INTO fact_evidence (fact_id,chunk_id,document_id,doc_version,proposed_predicate,
                                        attested_at,attested_by) VALUES
                  ('{statement}','{old}','{doc}',1,'is based in','{witnessed}','the push'),
                  ('{typed}','{old}','{doc}',1,'is based in','{witnessed}','the push');
             INSERT INTO statement_qualifiers (fact_id,role,value,chunk_id) VALUES
                  ('{statement}','since','\"spring\"','{old}'),
                  ('{typed}','since','\"spring\"','{old}');
             INSERT INTO pushed_statement_writes (chunk_id,ord,key,fact_id)
                  VALUES ('{old}',0,'k','{statement}');"
        ))
        .execute(&pool)
        .await?;

        let carried =
            utopia_store::pushed_memo::carry_over(&pool, doc, new, &["k".to_string()]).await?;

        let evidence: Vec<EvidenceRow> =
            sqlx::query_as(
                "SELECT fact_id, chunk_id, doc_version, attested_at, attested_by
                   FROM fact_evidence WHERE fact_id = ANY($1) ORDER BY fact_id",
            )
            .bind([statement, typed])
            .fetch_all(&pool)
            .await?;
        let role_words: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT fact_id, chunk_id FROM statement_qualifiers
              WHERE fact_id = ANY($1) ORDER BY fact_id",
        )
        .bind([statement, typed])
        .fetch_all(&pool)
        .await?;
        let mut expected = [statement, typed];
        expected.sort();
        assert_eq!(carried.get(&0), Some(&statement));
        assert_eq!(
            evidence,
            expected
                .iter()
                .map(|fact| (*fact, new, Some(2), Some(witnessed), Some("the push".into())))
                .collect::<Vec<_>>(),
            "one row per fact, on the new chunk, with its witness"
        );
        assert_eq!(
            role_words,
            expected.iter().map(|fact| (*fact, new)).collect::<Vec<_>>()
        );
        anyhow::Ok(())
    }
    .await;

    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}

/// One knowledge base with a pushed document whose version 1 (`old`, superseded) and version 2 (`new`) share chunk position 0, and
/// the entities Ada and Port Ellen with the relation `based_in`. Returns `(org, kb, doc, old, new, ada, port, based_in)`
async fn a_pushed_document(pool: &PgPool, name: &str) -> anyhow::Result<PushedDocument> {
    let [org, ws, kb, source, doc, old, new, ada, port, based_in] =
        std::array::from_fn(|_| Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','{name}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{name}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','{name}');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES
              ('{ada}','{kb}','Ada'), ('{port}','{kb}','Port Ellen');
         INSERT INTO relation_types (id,kb_id,key,label,temporal)
              VALUES ('{based_in}','{kb}','based_in','based in','state');
         INSERT INTO sources(id,kb_id,kind,name) VALUES ('{source}','{kb}','statements','mirror');
         INSERT INTO documents(id,kb_id,filename,sha256,source_id) VALUES
              ('{doc}','{kb}','a.json','sha-a','{source}');
         INSERT INTO chunks(id,kb_id,document_id,seq,text,doc_version,superseded_at,extracted_at) VALUES
              ('{old}','{kb}','{doc}',0,'v1',1,now(),now()),
              ('{new}','{kb}','{doc}',0,'v2',2,NULL,NULL);"
    ))
    .execute(pool)
    .await?;
    Ok((org, kb, doc, old, new, ada, port, based_in))
}

async fn evidence_chunks(pool: &PgPool, fact: Uuid) -> anyhow::Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT chunk_id FROM fact_evidence WHERE fact_id = $1 ORDER BY chunk_id",
    )
    .bind(fact)
    .fetch_all(pool)
    .await?)
}

#[tokio::test]
async fn carrying_a_statement_over_also_moves_the_evidence_of_the_fact_it_implies(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, doc, old, new, ada, port, based_in) =
        a_pushed_document(&pool, "carry-implied").await?;
    let [statement, implied, rule] = std::array::from_fn(|_| Uuid::now_v7());
    let run = async {
        sqlx::raw_sql(&format!(
            "INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase,confidence) VALUES
                  ('{statement}','{kb}','{ada}','{port}','open','is based in',1.0);
             INSERT INTO facts (id,kb_id,subject_id,predicate_id,object_id,layer,confidence,implied) VALUES
                  ('{implied}','{kb}','{ada}','{based_in}','{port}','typed',1.0,true);
             INSERT INTO implication_rules (id,kb_id,trigger,phrase,conclude_property_id,status)
                  VALUES ('{rule}','{kb}','phrase','is based in','{based_in}','approved');
             INSERT INTO implied_fact_sources (fact_id,rule_id,statement_id)
                  VALUES ('{implied}','{rule}','{statement}');
             INSERT INTO fact_evidence (fact_id,chunk_id,document_id,doc_version) VALUES
                  ('{statement}','{old}','{doc}',1), ('{implied}','{old}','{doc}',1);
             INSERT INTO pushed_statement_writes (chunk_id,ord,key,fact_id)
                  VALUES ('{old}',0,'k','{statement}');"
        ))
        .execute(&pool)
        .await?;

        utopia_store::pushed_memo::carry_over(&pool, doc, new, &["k".to_string()]).await?;

        assert_eq!(evidence_chunks(&pool, statement).await?, vec![new]);
        assert_eq!(
            evidence_chunks(&pool, implied).await?,
            vec![new],
            "the implied fact's copy moves with its statement"
        );
        anyhow::Ok(())
    }
    .await;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}

#[tokio::test]
async fn a_typed_row_of_a_kept_and_a_dropped_statement_leaves_the_old_chunk_with_the_kept_one(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, doc, old, new, ada, port, based_in) =
        a_pushed_document(&pool, "carry-shared").await?;
    let [kept, dropped, typed] = std::array::from_fn(|_| Uuid::now_v7());
    let run = async {
        sqlx::raw_sql(&format!(
            "INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase,confidence) VALUES
                  ('{kept}','{kb}','{ada}','{port}','open','is based in',1.0),
                  ('{dropped}','{kb}','{ada}','{port}','open','lives in',1.0);
             INSERT INTO facts (id,kb_id,subject_id,predicate_id,object_id,layer,confidence) VALUES
                  ('{typed}','{kb}','{ada}','{based_in}','{port}','typed',1.0);
             INSERT INTO typed_fact_sources (fact_id, statement_id) VALUES
                  ('{typed}','{kept}'), ('{typed}','{dropped}');
             INSERT INTO fact_evidence (fact_id,chunk_id,document_id,doc_version) VALUES
                  ('{kept}','{old}','{doc}',1), ('{dropped}','{old}','{doc}',1),
                  ('{typed}','{old}','{doc}',1);
             INSERT INTO pushed_statement_writes (chunk_id,ord,key,fact_id) VALUES
                  ('{old}',0,'k','{kept}'), ('{old}',1,'d','{dropped}');"
        ))
        .execute(&pool)
        .await?;

        // The new version keeps `k` and no longer states `d`
        utopia_store::pushed_memo::carry_over(&pool, doc, new, &["k".to_string()]).await?;

        assert_eq!(evidence_chunks(&pool, kept).await?, vec![new]);
        assert_eq!(
            evidence_chunks(&pool, dropped).await?,
            vec![old],
            "the dropped statement keeps its row on the old chunk, for RC-006 to close it on"
        );
        assert_eq!(
            evidence_chunks(&pool, typed).await?,
            vec![new],
            "the typed row's one row on the old chunk moves with the kept statement (RC-046, Consequences)"
        );
        anyhow::Ok(())
    }
    .await;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}

#[tokio::test]
async fn moving_evidence_with_nothing_on_the_previous_chunk_writes_one_plain_row(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, _doc, old, new, ada, port, _) = a_pushed_document(&pool, "move-none").await?;
    let fact = Uuid::now_v7();
    let run = async {
        sqlx::raw_sql(&format!(
            "INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase,confidence) VALUES
                  ('{fact}','{kb}','{ada}','{port}','open','is based in',1.0);"
        ))
        .execute(&pool)
        .await?;

        utopia_store::graph::move_evidence(&pool, fact, old, new, Some("Ada is based in Port Ellen"), None)
            .await?;

        let rows: Vec<PlainRow> = sqlx::query_as(
            "SELECT chunk_id, doc_version, quote, attested_at FROM fact_evidence WHERE fact_id = $1",
        )
        .bind(fact)
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            rows,
            vec![(new, Some(2), Some("Ada is based in Port Ellen".into()), None)],
            "one row on the new chunk, written as add_evidence writes it, with no witness to carry"
        );
        anyhow::Ok(())
    }
    .await;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}

#[tokio::test]
async fn a_move_onto_a_chunk_that_already_has_the_row_keeps_the_witness() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, doc, old, new, ada, port, _) = a_pushed_document(&pool, "move-conflict").await?;
    let [statement, name] = std::array::from_fn(|_| Uuid::now_v7());
    let witnessed: DateTime<Utc> = "2026-12-01T10:00:00Z".parse()?;
    let run = async {
        // Both facts already have a row on the new chunk, with no witness (a materialization or an interrupted attempt wrote it first)
        sqlx::raw_sql(&format!(
            "INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase,confidence) VALUES
                  ('{statement}','{kb}','{ada}','{port}','open','is based in',1.0),
                  ('{name}','{kb}','{ada}','{port}','open','is called',1.0);
             INSERT INTO fact_evidence (fact_id,chunk_id,document_id,doc_version,attested_at,attested_by) VALUES
                  ('{statement}','{old}','{doc}',1,'{witnessed}','the push'),
                  ('{statement}','{new}','{doc}',2,NULL,NULL),
                  ('{name}','{old}','{doc}',1,'{witnessed}','the push'),
                  ('{name}','{new}','{doc}',2,NULL,NULL);
             INSERT INTO pushed_statement_writes (chunk_id,ord,key,fact_id)
                  VALUES ('{old}',0,'k','{statement}');"
        ))
        .execute(&pool)
        .await?;

        utopia_store::pushed_memo::carry_over(&pool, doc, new, &["k".to_string()]).await?;
        utopia_store::graph::move_evidence(&pool, name, old, new, Some("Ada"), None).await?;

        for fact in [statement, name] {
            let rows: Vec<(Uuid, Option<DateTime<Utc>>, Option<String>)> = sqlx::query_as(
                "SELECT chunk_id, attested_at, attested_by FROM fact_evidence WHERE fact_id = $1",
            )
            .bind(fact)
            .fetch_all(&pool)
            .await?;
            assert_eq!(
                rows,
                vec![(new, Some(witnessed), Some("the push".into()))],
                "one row, on the new chunk, with the witness of the row that moved"
            );
        }
        anyhow::Ok(())
    }
    .await;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}
