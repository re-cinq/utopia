//! A typed row copies its statements' evidence and role words a batch of rows at a time, superseded
//! chunks included, and a second pass copies nothing twice.
use super::{copy_batch, copy_provenance, copy_provenance_between, materialize};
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

        // The copy one batch of one row at a time: every row gets its copy back, once. Deleting a
        // typed row's own copy marks no statement (RC-045), so the base is put back to before its
        // full walk, which reads every row
        let ids: Vec<Uuid> = typed.iter().map(|(id, _)| *id).collect();
        sqlx::query("DELETE FROM typed_provenance_walks WHERE kb_id = $1")
            .bind(kb)
            .execute(&pool)
            .await?;
        sqlx::query("DELETE FROM fact_evidence WHERE fact_id = ANY($1)")
            .bind(&ids)
            .execute(&pool)
            .await?;
        sqlx::query("DELETE FROM statement_qualifiers WHERE fact_id = ANY($1)")
            .bind(&ids)
            .execute(&pool)
            .await?;
        assert_eq!(copy_provenance(&pool, kb, 1).await?, Some(6));
        for (id, subject) in &typed {
            let evidence = sorted(copied(*id).await?.0);
            let want = if *subject == ada { both.clone() } else { vec![live] };
            assert_eq!(evidence, want);
        }
        assert_eq!(copy_provenance(&pool, kb, 1).await?, Some(0));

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

/// The copy after a recompute commits batch by batch (RC-019): between two batches nobody waits
/// to lock a typed row, a chunk or a document it copied evidence onto; while a recompute holds the
/// base the copy stops without waiting; and `materialize` fills in, after commit, a row it did not
/// write. The statements gain evidence from new chunks, so the copy reaches the rows through their
/// marks (RC-045).
#[tokio::test]
async fn the_provenance_copy_holds_no_lock_between_its_batches() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let [org, ws, kb, person, town, based_in, binding, doc, live] =
        std::array::from_fn(|_| Uuid::now_v7());
    let [live2, live3] = std::array::from_fn(|_| Uuid::now_v7());
    let [ada, bea, cy, port] = std::array::from_fn(|_| Uuid::now_v7());
    let [says_ada, says_bea, says_cy] = std::array::from_fn(|_| Uuid::now_v7());
    let run = async {
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','provenance-locks');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','provenance-locks');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','provenance-locks');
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
             INSERT INTO documents(id,kb_id,filename,sha256) VALUES ('{doc}','{kb}','a.md','sha-locks');
             INSERT INTO chunks(id,kb_id,document_id,seq,text) VALUES ('{live}','{kb}','{doc}',0,'v1'),
                  ('{live2}','{kb}','{doc}',1,'v2'), ('{live3}','{kb}','{doc}',2,'v3');
             INSERT INTO facts(id,kb_id,subject_id,object_id,layer,phrase,confidence) VALUES
                  ('{says_ada}','{kb}','{ada}','{port}','open','is based in',0.9),
                  ('{says_bea}','{kb}','{bea}','{port}','open','is based in',0.9),
                  ('{says_cy}','{kb}','{cy}','{port}','open','is based in',0.9);
             INSERT INTO fact_evidence(fact_id,chunk_id,document_id,quote) VALUES
                  ('{says_ada}','{live}','{doc}','q'), ('{says_bea}','{live}','{doc}','q'),
                  ('{says_cy}','{live}','{doc}','q');"
        ))
        .execute(&pool)
        .await?;
        materialize(&pool, kb).await?;
        let typed: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM facts WHERE kb_id = $1 AND layer = 'typed' AND invalidated_at IS NULL",
        )
        .bind(kb)
        .fetch_all(&pool)
        .await?;
        assert_eq!(typed.len(), 3);
        let evidence_of_typed = || {
            let (pool, typed) = (pool.clone(), typed.clone());
            async move {
                let n: i64 =
                    sqlx::query_scalar("SELECT count(*) FROM fact_evidence WHERE fact_id = ANY($1)")
                        .bind(&typed)
                        .fetch_one(&pool)
                        .await?;
                anyhow::Ok(n)
            }
        };
        // The three statements gain evidence from a new chunk of the document
        let gain = |chunk: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "INSERT INTO fact_evidence(fact_id,chunk_id,document_id,quote)
                     SELECT s, $2, $3, 'q' FROM unnest($1::uuid[]) s",
                )
                .bind(vec![says_ada, says_bea, says_cy])
                .bind(chunk)
                .bind(doc)
                .execute(&pool)
                .await?;
                anyhow::Ok(())
            }
        };
        assert_eq!(evidence_of_typed().await?, 3);

        // Between two batches, the rows a batch pointed its evidence at lock at once: `NOWAIT`
        // fails with `lock_not_available` while a transaction still holds their key share
        gain(live2).await?;
        let checks = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let copied = copy_provenance_between(&pool, kb, 1, || {
            let (pool, typed, checks) = (pool.clone(), typed.clone(), checks.clone());
            async move {
                // Each row kind on its own, so a failure names every kind still held
                let held = [
                    ("typed row", "SELECT id FROM facts WHERE id = ANY($1) FOR UPDATE NOWAIT"),
                    ("chunk", "SELECT id FROM chunks WHERE id = ANY($1) FOR UPDATE NOWAIT"),
                    (
                        "document",
                        "SELECT id FROM documents WHERE id = ANY($1) AND deleted_at IS NULL FOR UPDATE NOWAIT",
                    ),
                ];
                let mut found = Vec::new();
                for ((kind, sql), ids) in held.into_iter().zip([typed, vec![live2], vec![doc]]) {
                    let mut other = pool.begin().await?;
                    let locked = sqlx::query(sql).bind(&ids).execute(&mut *other).await;
                    other.rollback().await?;
                    match locked {
                        Ok(_) => {}
                        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("55P03") => {
                            found.push(format!("{kind} still locked"))
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                checks.lock().unwrap().push(found.join(", "));
                Ok(())
            }
        })
        .await?;
        assert_eq!(copied, Some(3));
        // One check after each batch: the three statements' marks, one mark a batch (the evidence
        // the copy writes onto the typed rows marks nothing: no row follows them, migration 9028)
        assert_eq!(*checks.lock().unwrap(), vec![String::new(); 3]);
        assert_eq!(evidence_of_typed().await?, 6);

        // While a recompute holds the base, the copy stops at once, copies nothing and gives its
        // connection back (`None`, 0051); it does not wait for the recompute
        gain(live3).await?;
        let mut recompute = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))")
            .bind(kb.to_string())
            .execute(&mut *recompute)
            .await?;
        let stopped = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            copy_provenance(&pool, kb, 1),
        )
        .await??;
        assert_eq!(stopped, None);
        recompute.rollback().await?;
        assert_eq!(evidence_of_typed().await?, 6);

        // A recompute that writes no row still fills in, after it commits, the rows it did not write
        materialize(&pool, kb).await?;
        assert_eq!(evidence_of_typed().await?, 9);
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

/// A row a rule implied reads as described from a picture through its rule's statements, before
/// the copy after the recompute has given it that evidence (RC-019): reconciliation must not let it
/// close an earlier state on its own.
#[tokio::test]
async fn a_rule_row_is_described_before_its_evidence_is_copied() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let [org, ws, kb, person, town, based_in, rule, doc, picture] =
        std::array::from_fn(|_| Uuid::now_v7());
    let [ada, port, says, implied] = std::array::from_fn(|_| Uuid::now_v7());
    let run = async {
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','described-rule');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','described-rule');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','described-rule');
             INSERT INTO entity_types(id,kb_id,key,label,color,shape) VALUES
                  ('{person}','{kb}','person','person','#7fd0ff','circle'),
                  ('{town}','{kb}','town','town','#7fd0ff','circle');
             INSERT INTO relation_types(id,kb_id,key,label,temporal)
                  VALUES ('{based_in}','{kb}','based_in','based in','state');
             INSERT INTO entities(id,kb_id,type_id,canonical_name) VALUES
                  ('{ada}','{kb}','{person}','Ada'), ('{port}','{kb}','{town}','Port Ellen');
             INSERT INTO implication_rules
                  (id,kb_id,trigger,phrase,subject_type_id,object_type_id,object_is_value,
                   conclude_property_id,status,decided_by)
                  VALUES ('{rule}','{kb}','phrase','moved to','{person}','{town}',false,
                          '{based_in}','approved','person');
             INSERT INTO documents(id,kb_id,filename,sha256) VALUES ('{doc}','{kb}','map.png','sha-map');
             INSERT INTO chunks(id,kb_id,document_id,seq,text,origin,origin_model,anchor)
                  VALUES ('{picture}','{kb}','{doc}',0,'Ada moved to Port Ellen','described','vision',
                          '{{\"page\":1,\"figure\":1}}');
             INSERT INTO facts(id,kb_id,subject_id,object_id,layer,phrase,confidence)
                  VALUES ('{says}','{kb}','{ada}','{port}','open','moved to',0.9);
             INSERT INTO fact_evidence(fact_id,chunk_id,document_id,quote)
                  VALUES ('{says}','{picture}','{doc}','q');
             INSERT INTO facts(id,kb_id,subject_id,object_id,predicate_id,layer,implied)
                  VALUES ('{implied}','{kb}','{ada}','{port}','{based_in}','typed',true);
             INSERT INTO implied_fact_sources(fact_id,rule_id,statement_id)
                  VALUES ('{implied}','{rule}','{says}');"
        ))
        .execute(&pool)
        .await?;
        let own: i64 = sqlx::query_scalar("SELECT count(*) FROM fact_evidence WHERE fact_id = $1")
            .bind(implied)
            .fetch_one(&pool)
            .await?;
        assert_eq!(own, 0, "the copy has not reached the row");
        let described: bool = sqlx::query_scalar(&format!(
            "SELECT {} FROM facts f WHERE f.id = $1",
            crate::temporal::described_sql("f")
        ))
        .bind(implied)
        .fetch_one(&pool)
        .await?;
        assert!(described);
        anyhow::Ok(())
    }
    .await;
    sqlx::raw_sql(&format!(
        "DELETE FROM knowledge_bases WHERE id = '{kb}';
         DELETE FROM organizations WHERE id = '{org}';"
    ))
    .execute(&pool)
    .await?;
    run
}
