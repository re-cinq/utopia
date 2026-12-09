//! A re-push that carries a statement over moves its evidence (RC-046): the statement's evidence row and role word on the previous
//! version's chunk, and the copies the typed row that follows it took of them, leave that chunk for the new one. No row is added, and the
//! witness the row carried stays on it.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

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
