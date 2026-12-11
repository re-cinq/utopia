//! Step 1 of the recompute deletes exactly the sources that no longer hold, in the base it is given.
//!
//! One seeded base holds a source for every way a source can hold or fail: forward, reverse, a value
//! object, a normalized phrase, a mood that no longer speaks, a binding without classes, and, failing,
//! a dead statement or row, a binding that is not bound, another predicate, the wrong direction, the
//! wrong class at either end, a value where an entity is bound and the other way round, a mood that
//! speaks, and a phrase bound only in another base. A second base keeps a source that would not hold.
use std::collections::BTreeSet;
use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

/// One typed row and its source statement. `object: None` is a value object.
struct Source {
    name: &'static str,
    kb: Uuid,
    statement_subject: Uuid,
    phrase: &'static str,
    statement_object: Option<Uuid>,
    statement_dead: bool,
    row_subject: Uuid,
    predicate: Uuid,
    row_object: Option<Uuid>,
    row_dead: bool,
}

#[tokio::test]
async fn the_source_cleanup_deletes_exactly_the_sources_that_no_longer_hold_in_its_base(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    tokio::time::timeout(Duration::from_secs(30), cleanup_case(&url)).await?
}

async fn cleanup_case(url: &str) -> anyhow::Result<()> {
    let pool = PgPool::connect(url).await?;
    let [org, ws, kb, other] = std::array::from_fn(|_| Uuid::now_v7());
    let [person, town, company, other_class] = std::array::from_fn(|_| Uuid::now_v7());
    let [based_in, works_at, revenue, lives_on, moved_to] = std::array::from_fn(|_| Uuid::now_v7());
    let [ada, bea, port, acme, nobody, elsewhere] = std::array::from_fn(|_| Uuid::now_v7());
    let [doc, live_chunk, old_chunk] = std::array::from_fn(|_| Uuid::now_v7());

    let held = |name, statement_subject, phrase, statement_object, row_subject, predicate| Source {
        name,
        kb,
        statement_subject,
        phrase,
        statement_object,
        statement_dead: false,
        row_subject,
        predicate,
        row_object: statement_object,
        row_dead: false,
    };
    let sources = [
        held("forward", ada, "is based in", Some(port), ada, based_in),
        held(
            "normalized phrase",
            bea,
            "  Is   BASED in ",
            Some(port),
            bea,
            based_in,
        ),
        Source {
            row_object: Some(port),
            ..held("reverse", port, "is home to", Some(ada), ada, based_in)
        },
        held("value object", acme, "reports revenue", None, acme, revenue),
        held("old mood", ada, "is based in", Some(port), ada, based_in),
        held(
            "binding without classes",
            nobody,
            "lives on",
            None,
            nobody,
            lives_on,
        ),
        Source {
            statement_dead: true,
            ..held(
                "dead statement",
                ada,
                "is based in",
                Some(port),
                ada,
                based_in,
            )
        },
        Source {
            row_dead: true,
            ..held("dead row", ada, "is based in", Some(port), ada, based_in)
        },
        held("not bound", ada, "visited", Some(port), ada, based_in),
        held(
            "other predicate",
            ada,
            "is based in",
            Some(port),
            ada,
            works_at,
        ),
        Source {
            row_object: Some(ada),
            ..held(
                "forward the wrong way",
                ada,
                "is based in",
                Some(port),
                port,
                based_in,
            )
        },
        Source {
            row_object: Some(ada),
            ..held(
                "reverse the wrong way",
                port,
                "is home to",
                Some(ada),
                port,
                based_in,
            )
        },
        held(
            "subject class",
            acme,
            "is based in",
            Some(port),
            acme,
            based_in,
        ),
        held(
            "object class",
            ada,
            "is based in",
            Some(acme),
            ada,
            based_in,
        ),
        held(
            "value where an entity is bound",
            ada,
            "is based in",
            None,
            ada,
            based_in,
        ),
        held(
            "entity where a value is bound",
            acme,
            "reports revenue",
            Some(port),
            acme,
            revenue,
        ),
        held("mood", ada, "is based in", Some(port), ada, based_in),
        held(
            "bound in another base",
            nobody,
            "moved to",
            None,
            nobody,
            lives_on,
        ),
        Source {
            kb: other,
            statement_dead: true,
            ..held(
                "another base",
                elsewhere,
                "moved to",
                None,
                elsewhere,
                moved_to,
            )
        },
    ];

    let mut tx = pool.begin().await?;
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','source-cleanup');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','source-cleanup');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES
              ('{kb}','{ws}','source-cleanup'), ('{other}','{ws}','source-cleanup-other');
         INSERT INTO entity_types(id,kb_id,key,label,color,shape) VALUES
              ('{person}','{kb}','person','person','#7fd0ff','circle'),
              ('{town}','{kb}','town','town','#7fd0ff','circle'),
              ('{company}','{kb}','company','company','#7fd0ff','circle'),
              ('{other_class}','{other}','thing','thing','#7fd0ff','circle');
         INSERT INTO relation_types(id,kb_id,key,label,temporal) VALUES
              ('{based_in}','{kb}','based_in','based in','state'),
              ('{works_at}','{kb}','works_at','works at','state'),
              ('{revenue}','{kb}','revenue','revenue','state'),
              ('{lives_on}','{kb}','lives_on','lives on','state'),
              ('{moved_to}','{other}','moved_to','moved to','state');
         INSERT INTO entities(id,kb_id,type_id,canonical_name) VALUES
              ('{ada}','{kb}','{person}','Ada'), ('{bea}','{kb}','{person}','Bea'),
              ('{port}','{kb}','{town}','Port Ellen'), ('{acme}','{kb}','{company}','Acme'),
              ('{nobody}','{kb}',NULL,'Nobody'), ('{elsewhere}','{other}','{other_class}','Elsewhere');
         INSERT INTO phrase_bindings
              (id,kb_id,phrase,subject_type_id,object_type_id,object_is_value,relation_type_id,direction,status)
              VALUES
              (gen_random_uuid(),'{kb}','is based in','{person}','{town}',false,'{based_in}','forward','bound'),
              (gen_random_uuid(),'{kb}','is home to','{town}','{person}',false,'{based_in}','reverse','bound'),
              (gen_random_uuid(),'{kb}','reports revenue','{company}',NULL,true,'{revenue}','forward','bound'),
              (gen_random_uuid(),'{kb}','lives on',NULL,NULL,true,'{lives_on}','forward','bound'),
              (gen_random_uuid(),'{other}','moved to',NULL,NULL,true,'{moved_to}','forward','bound');
         INSERT INTO phrase_bindings (id,kb_id,phrase,subject_type_id,object_type_id,object_is_value,status)
              VALUES (gen_random_uuid(),'{kb}','visited','{person}','{town}',false,'none');
         INSERT INTO documents(id,kb_id,filename,sha256) VALUES ('{doc}','{kb}','a.md','source-cleanup');
         INSERT INTO chunks(id,kb_id,document_id,seq,text,superseded_at) VALUES
              ('{old_chunk}','{kb}','{doc}',0,'v1',now()), ('{live_chunk}','{kb}','{doc}',1,'v2',NULL);"
    ))
    .execute(&mut *tx)
    .await?;

    let mut links: Vec<(&str, Uuid, Uuid)> = Vec::new();
    for source in &sources {
        let (statement, row) = (Uuid::now_v7(), Uuid::now_v7());
        let object = |object: Option<Uuid>| match object {
            Some(entity) => format!("'{entity}', NULL"),
            None => "NULL, '{\"value\": \"5\"}'::jsonb".to_string(),
        };
        let dead = |dead: bool| if dead { "now()" } else { "NULL" };
        sqlx::raw_sql(&format!(
            "INSERT INTO facts(id,kb_id,subject_id,object_id,object_value,layer,phrase,invalidated_at)
                  VALUES ('{statement}','{kb}','{subject}',{object},'open','{phrase}',{dead});
             INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_id,object_value,layer,from_statement_id,invalidated_at)
                  VALUES ('{row}','{kb}','{row_subject}','{predicate}',{row_object},'typed','{statement}',{row_dead});
             INSERT INTO fact_evidence(fact_id,chunk_id,document_id,quote)
                  SELECT '{statement}','{live_chunk}','{doc}','q' WHERE '{kb}' = '{base}';
             INSERT INTO typed_fact_sources(fact_id,statement_id) VALUES ('{row}','{statement}');",
            kb = source.kb,
            base = kb,
            subject = source.statement_subject,
            object = object(source.statement_object),
            phrase = source.phrase,
            dead = dead(source.statement_dead),
            row_subject = source.row_subject,
            predicate = source.predicate,
            row_object = object(source.row_object),
            row_dead = dead(source.row_dead),
        ))
        .execute(&mut *tx)
        .await?;
        links.push((source.name, row, statement));
    }
    let statement_of = |name: &str| links.iter().find(|(n, ..)| *n == name).unwrap().2;
    sqlx::raw_sql(&format!(
        "INSERT INTO statement_qualifiers(fact_id,role,value,chunk_id) VALUES
              ('{mood}','mood','\"hypothetical\"','{live_chunk}'),
              ('{old_mood}','mood','\"hypothetical\"','{old_chunk}');",
        mood = statement_of("mood"),
        old_mood = statement_of("old mood"),
    ))
    .execute(&mut *tx)
    .await?;

    sqlx::query(&super::source_cleanup_sql(false))
        .persistent(false)
        .bind(kb)
        .execute(&mut *tx)
        .await?;
    let left: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT fact_id, statement_id FROM typed_fact_sources WHERE fact_id = ANY($1)",
    )
    .bind(links.iter().map(|(_, row, _)| *row).collect::<Vec<_>>())
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;

    let kept: BTreeSet<&str> = links
        .iter()
        .filter(|(_, row, statement)| left.contains(&(*row, *statement)))
        .map(|(name, ..)| *name)
        .collect();
    assert_eq!(
        kept,
        BTreeSet::from([
            "forward",
            "normalized phrase",
            "reverse",
            "value object",
            "old mood",
            "binding without classes",
            "another base",
        ])
    );
    Ok(())
}
