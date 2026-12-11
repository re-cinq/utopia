//! The marks the aligner reads are written with the evidence, caught up for older statements by a walk in batches,
//! and follow a source's switch (RC-056). Real tables: the trigger of migration 9030 is what is tested.
use super::*;
use crate::phrase_bindings::signatures_to_judge;

/// One base with a statements source (`coverage`) and a folder (`handbook`).
struct Base {
    pool: PgPool,
    org: Uuid,
    kb: Uuid,
    coverage: Uuid,
    handbook: Uuid,
    subject: Uuid,
    property: Uuid,
}

impl Base {
    async fn new() -> anyhow::Result<Option<Self>> {
        let Some(url) = crate::test_db::url() else {
            return Ok(None);
        };
        let pool = PgPool::connect(&url).await?;
        crate::db::migrate(&pool).await?;
        let (org, ws, kb, coverage, handbook, subject, property) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','judged-statements');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','judged-statements');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','judged-statements');
             INSERT INTO sources(id,kb_id,kind,name) VALUES
                 ('{coverage}','{kb}','statements','coverage'), ('{handbook}','{kb}','folder','handbook');
             INSERT INTO entities(id,kb_id,canonical_name) VALUES ('{subject}','{kb}','a.ts');
             INSERT INTO relation_types(id,kb_id,key,label,kind,temporal,description) VALUES
                 ('{property}','{kb}','lines','lines','attribute','eternal','');"
        ))
        .execute(&pool)
        .await?;
        Ok(Some(Self {
            pool,
            org,
            kb,
            coverage,
            handbook,
            subject,
            property,
        }))
    }

    /// An open statement `a.ts —phrase→ value`. Returns it
    async fn statement(&self, phrase: &str) -> anyhow::Result<Uuid> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO facts(id,kb_id,subject_id,object_value,layer,phrase)
             VALUES ($1,$2,$3,'{\"value\": \"40\"}','open',$4)",
        )
        .bind(id)
        .bind(self.kb)
        .bind(self.subject)
        .bind(phrase)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// A new document of the source, with one piece of evidence for each of the statements
    async fn says(&self, source: Option<Uuid>, statements: &[Uuid]) -> anyhow::Result<Uuid> {
        let (document, chunk) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(
            "INSERT INTO documents(id,kb_id,filename,sha256,source_id) VALUES ($1,$2,'d',$3,$4)",
        )
        .bind(document)
        .bind(self.kb)
        .bind(format!("x{document}"))
        .bind(source)
        .execute(&self.pool)
        .await?;
        sqlx::query("INSERT INTO chunks(id,kb_id,document_id,seq,text) VALUES ($1,$2,$3,0,'t')")
            .bind(chunk)
            .bind(self.kb)
            .bind(document)
            .execute(&self.pool)
            .await?;
        sqlx::query(
            "INSERT INTO fact_evidence(fact_id,chunk_id,document_id)
             SELECT s, $2, $3 FROM unnest($1::uuid[]) s",
        )
        .bind(statements)
        .bind(chunk)
        .bind(document)
        .execute(&self.pool)
        .await?;
        Ok(document)
    }

    async fn marked(&self) -> anyhow::Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar(
            "SELECT fact_id FROM judged_statements WHERE kb_id = $1 ORDER BY fact_id",
        )
        .bind(self.kb)
        .fetch_all(&self.pool)
        .await?)
    }

    async fn queued(&self) -> anyhow::Result<Vec<serde_json::Value>> {
        Ok(sqlx::query_scalar(
            "SELECT payload FROM jobs WHERE kind = $1 AND status = 'queued'
                AND payload->>'kb_id' = $2 ORDER BY id",
        )
        .bind(MARK_KIND)
        .bind(self.kb.to_string())
        .fetch_all(&self.pool)
        .await?)
    }

    /// Takes the queued `align_phrases` jobs of the base off the queue and returns how many there were
    async fn aligner_queued(&self) -> anyhow::Result<u64> {
        Ok(sqlx::query(
            "DELETE FROM jobs WHERE kind = 'align_phrases' AND status = 'queued' AND payload->>'kb_id' = $1",
        )
        .bind(self.kb.to_string())
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    async fn switch(&self, config: serde_json::Value) -> anyhow::Result<()> {
        crate::sources::update(
            &self.pool,
            self.coverage,
            None,
            Some(&config),
            None,
            None,
            None,
        )
        .await?;
        Ok(())
    }

    /// (judged count, all statements) of each signature, by phrase
    async fn counts(&self) -> anyhow::Result<Vec<(String, i64, i64)>> {
        let mut found: Vec<_> = signatures_to_judge(&self.pool, self.kb)
            .await?
            .into_iter()
            .map(|j| (j.signature.phrase, j.signature.count, j.statements))
            .collect();
        found.sort();
        Ok(found)
    }

    async fn cleanup(self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM jobs WHERE payload->>'kb_id' = $1")
            .bind(self.kb.to_string())
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM organizations WHERE id = $1")
            .bind(self.org)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

fn sorted(mut ids: Vec<Uuid>) -> Vec<Uuid> {
    ids.sort();
    ids
}

/// A statement is marked when evidence from a source the aligner reads is written: a document source, or no
/// source. Evidence from a statements source marks nothing, and neither does evidence on a typed row.
#[tokio::test]
async fn evidence_from_a_document_marks_its_statement_and_evidence_from_a_statements_source_does_not(
) -> anyhow::Result<()> {
    let Some(base) = Base::new().await? else {
        return Ok(());
    };
    let run = async {
        let pushed = base.statement("line_end").await?;
        let read = base.statement("describes").await?;
        let both = base.statement("covers").await?;
        let uploaded = base.statement("mentions").await?;
        let typed = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_value)
             VALUES ($1,$2,$3,$4,'{\"value\": \"40\"}')",
        )
        .bind(typed)
        .bind(base.kb)
        .bind(base.subject)
        .bind(base.property)
        .execute(&base.pool)
        .await?;

        base.says(Some(base.coverage), &[pushed, both]).await?;
        assert!(base.marked().await?.is_empty());
        base.says(Some(base.handbook), &[read, both, typed]).await?;
        base.says(None, &[uploaded]).await?;
        // Said twice: still one mark
        base.says(Some(base.handbook), &[read]).await?;
        assert_eq!(base.marked().await?, sorted(vec![read, both, uploaded]));

        assert_eq!(
            base.counts().await?,
            vec![
                ("covers".to_string(), 1, 1),
                ("describes".to_string(), 1, 1),
                ("line_end".to_string(), 0, 1),
                ("mentions".to_string(), 1, 1),
            ]
        );
        anyhow::Ok(())
    }
    .await;
    base.cleanup().await?;
    run
}

/// Statements from before the migration have no mark. The aligner waits and queues the base's walk; the walk marks
/// them in batches, each job queuing the next, and records the base when it reaches the end.
#[tokio::test]
async fn a_base_is_marked_by_a_walk_in_batches_and_the_aligner_waits_for_it() -> anyhow::Result<()>
{
    let Some(base) = Base::new().await? else {
        return Ok(());
    };
    let run = async {
        // More documents than two batches take: one statement each from the handbook, and one the coverage pushed
        let documents = 2 * DOCUMENTS_PER_BATCH + 7;
        let mut read = Vec::new();
        for n in 0..documents {
            let statement = base.statement(&format!("describes {n}")).await?;
            base.says(Some(base.handbook), &[statement]).await?;
            read.push(statement);
        }
        let pushed = base.statement("line_end").await?;
        base.says(Some(base.coverage), &[pushed]).await?;
        // As it was before the migration
        sqlx::query("DELETE FROM judged_statements WHERE kb_id = $1")
            .bind(base.kb)
            .execute(&base.pool)
            .await?;

        assert!(!backfilled(&base.pool, base.kb).await?);
        assert!(aligner_waits(&base.pool, base.kb).await?);
        assert_eq!(
            base.queued().await?,
            vec![serde_json::json!({ "kb_id": base.kb })]
        );
        // Asked again, it waits on the same job
        assert!(aligner_waits(&base.pool, base.kb).await?);
        assert_eq!(base.queued().await?.len(), 1);

        // With no time left a job takes one batch and hands over
        let jobs = work_off_queued(&base.pool, base.kb, Duration::ZERO).await?;
        assert_eq!(jobs, 3, "two full batches and the rest");
        assert_eq!(base.marked().await?, sorted(read.clone()));
        assert!(backfilled(&base.pool, base.kb).await?);
        assert!(!aligner_waits(&base.pool, base.kb).await?);
        assert!(base.queued().await?.is_empty());
        anyhow::Ok(())
    }
    .await;
    base.cleanup().await?;
    run
}

/// A base without a structured source is never walked for the aligner: all its statements are judged.
#[tokio::test]
async fn a_base_of_documents_does_not_wait_for_marks() -> anyhow::Result<()> {
    let Some(base) = Base::new().await? else {
        return Ok(());
    };
    let run = async {
        base.switch(serde_json::json!({ "align_phrases": true }))
            .await?;
        work_off_queued(&base.pool, base.kb, WALK_BUDGET).await?;
        assert!(!has_structured_source(&base.pool, base.kb).await?);
        assert!(!backfilled(&base.pool, base.kb).await?);
        assert!(!aligner_waits(&base.pool, base.kb).await?);
        assert!(base.queued().await?.is_empty());
        anyhow::Ok(())
    }
    .await;
    base.cleanup().await?;
    run
}

/// The switch of a statements source, set like its other settings. Opting in queues a walk over its documents with
/// the change, and the aligner waits for it; from then on its evidence marks as a document's does. Opting out takes
/// the marks back, except from a statement a document says too. Only the boolean `true` opts in.
#[tokio::test]
async fn a_source_that_changes_its_switch_has_its_statements_marked_or_unmarked(
) -> anyhow::Result<()> {
    let Some(base) = Base::new().await? else {
        return Ok(());
    };
    let run = async {
        let pushed = base.statement("line_end").await?;
        let both = base.statement("covers").await?;
        base.says(Some(base.coverage), &[pushed, both]).await?;
        base.says(Some(base.handbook), &[both]).await?;
        work_off_queued(&base.pool, base.kb, WALK_BUDGET).await?;
        run_job(&base.pool, &serde_json::json!({ "kb_id": base.kb })).await?;
        assert_eq!(base.marked().await?, vec![both]);
        base.aligner_queued().await?;

        base.switch(serde_json::json!({ "align_phrases": true }))
            .await?;
        assert_eq!(
            base.queued().await?,
            vec![serde_json::json!({ "kb_id": base.kb, "source_id": base.coverage })]
        );
        work_off_queued(&base.pool, base.kb, WALK_BUDGET).await?;
        assert_eq!(base.marked().await?, sorted(vec![pushed, both]));
        // The statements just marked are judged without waiting for the next push: the walk queued the aligner
        assert_eq!(base.aligner_queued().await?, 1);
        // Evidence written after the change is marked as it is written
        let later = base.statement("line_start").await?;
        base.says(Some(base.coverage), &[later]).await?;
        assert_eq!(base.marked().await?, sorted(vec![pushed, both, later]));
        assert_eq!(
            base.counts().await?,
            vec![
                ("covers".to_string(), 1, 1),
                ("line_end".to_string(), 1, 1),
                ("line_start".to_string(), 1, 1),
            ]
        );

        // A change of something else queues nothing
        base.switch(serde_json::json!({ "align_phrases": true, "names": "identity" }))
            .await?;
        assert!(base.queued().await?.is_empty());

        // Anything but the boolean is unset: the source is structured again
        base.switch(serde_json::json!({ "align_phrases": "yes" }))
            .await?;
        assert_eq!(
            base.queued().await?,
            vec![
                serde_json::json!({ "kb_id": base.kb, "source_id": base.coverage, "unmark": true })
            ]
        );
        assert!(aligner_waits(&base.pool, base.kb).await?);
        work_off_queued(&base.pool, base.kb, WALK_BUDGET).await?;
        assert_eq!(base.marked().await?, vec![both]);
        // Nothing new to judge after an opt-out
        assert_eq!(base.aligner_queued().await?, 0);
        assert!(!aligner_waits(&base.pool, base.kb).await?);
        assert_eq!(
            base.counts().await?,
            vec![
                ("covers".to_string(), 1, 1),
                ("line_end".to_string(), 0, 1),
                ("line_start".to_string(), 0, 1),
            ]
        );
        anyhow::Ok(())
    }
    .await;
    base.cleanup().await?;
    run
}

/// A deleted source leaves its documents, without a source (`documents.source_id` is set to NULL). The statements they
/// say are judged from then on, also while another structured source stays: a walk over the base, queued with the
/// deletion, marks them, and the aligner waits for it (RC-056).
#[tokio::test]
async fn the_statements_of_a_deleted_structured_source_are_judged() -> anyhow::Result<()> {
    let Some(base) = Base::new().await? else {
        return Ok(());
    };
    let run = async {
        let other = Uuid::now_v7();
        sqlx::query("INSERT INTO sources(id,kb_id,kind,name) VALUES ($1,$2,'statements','other')")
            .bind(other)
            .bind(base.kb)
            .execute(&base.pool)
            .await?;
        let pushed = base.statement("line_end").await?;
        let kept = base.statement("line_start").await?;
        base.says(Some(base.coverage), &[pushed]).await?;
        base.says(Some(other), &[kept]).await?;
        run_job(&base.pool, &serde_json::json!({ "kb_id": base.kb })).await?;
        assert!(base.marked().await?.is_empty());

        crate::sources::delete(&base.pool, base.coverage).await?;
        assert_eq!(
            base.queued().await?,
            vec![serde_json::json!({ "kb_id": base.kb })]
        );
        assert!(aligner_waits(&base.pool, base.kb).await?);
        work_off_queued(&base.pool, base.kb, WALK_BUDGET).await?;
        assert_eq!(base.marked().await?, vec![pushed]);
        assert!(!aligner_waits(&base.pool, base.kb).await?);
        assert_eq!(
            base.counts().await?,
            vec![
                ("line_end".to_string(), 1, 1),
                ("line_start".to_string(), 0, 1),
            ]
        );
        anyhow::Ok(())
    }
    .await;
    base.cleanup().await?;
    run
}

/// The provenance copy writes evidence from thousands of documents onto typed rows in one statement
/// (`materialize::copy_batch_rows`). The trigger picks the open statements out first, so its cost grows with the rows
/// of such a statement and not faster. The first version went through the documents and read the whole insert again
/// for each one: ten times the documents took about a hundred times as long (98 ms for 2,000 documents locally).
///
/// Measured as the trigger's own time, which `EXPLAIN ANALYZE` reports per trigger, the faster of three runs for 200
/// and for 2,000 documents. Table counters cannot tell the two versions apart: the documents of one source share one
/// cached source lookup (Memoize), every row's foreign key reads `documents`, and with statistics on `sources` merely
/// planning the identity-name trigger of migration 0129 probes its index (6 scans in CI, none of them a row read).
/// After `ANALYZE`, as the database has in CI.
#[tokio::test]
async fn evidence_from_many_documents_on_typed_rows_costs_the_trigger_no_more_per_document(
) -> anyhow::Result<()> {
    let Some(base) = Base::new().await? else {
        return Ok(());
    };
    const DOCUMENTS: i64 = 2_000;
    const FEW: i64 = 200;
    let run = async {
        let open = base.statement("describes").await?;
        sqlx::query(
            "WITH d AS (INSERT INTO documents(id,kb_id,filename,sha256,source_id)
                        SELECT gen_random_uuid(), $1, 'd', 'many' || n, $2 FROM generate_series(1, $3) n
                        RETURNING id)
             INSERT INTO chunks(id,kb_id,document_id,seq,text) SELECT gen_random_uuid(), $1, d.id, 0, 't' FROM d",
        )
        .bind(base.kb)
        .bind(base.handbook)
        .bind(DOCUMENTS)
        .execute(&base.pool)
        .await?;
        sqlx::query(
            "INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_value)
             SELECT gen_random_uuid(), $1, $2, $3, jsonb_build_object('value', n::text)
               FROM generate_series(1, $4) n",
        )
        .bind(base.kb)
        .bind(base.subject)
        .bind(base.property)
        .bind(DOCUMENTS)
        .execute(&base.pool)
        .await?;
        // The first `documents` typed rows each get the evidence of one document, all in one statement, as the copy
        // writes them; `with_open` adds one piece of evidence for an open statement from the first document. Returns
        // the trigger's time in milliseconds and the marks written, and rolls back
        let write = |documents: i64, with_open: bool| {
            let pool = base.pool.clone();
            let kb = base.kb;
            async move {
                let mut tx = pool.begin().await?;
                // Inside the transaction, so the statistics go with the rollback: the plan tests beside this one read the same
                // tables, and statistics left on them changed their plans (three of them failed in CI by turns)
                sqlx::query("ANALYZE sources, documents, chunks, facts, relation_types")
                    .execute(&mut *tx)
                    .await?;
                let plan: serde_json::Value = sqlx::query_scalar(
                    "EXPLAIN (ANALYZE, FORMAT JSON)
                     INSERT INTO fact_evidence(fact_id,chunk_id,document_id)
                     SELECT t.id, c.id, c.document_id
                       FROM (SELECT id, row_number() OVER (ORDER BY id) n FROM facts
                              WHERE kb_id = $1::uuid AND layer = 'typed') t
                       JOIN (SELECT c.id, c.document_id, row_number() OVER (ORDER BY c.id) n
                               FROM chunks c JOIN documents d ON d.id = c.document_id
                              WHERE d.kb_id = $1::uuid AND d.sha256 LIKE 'many%') c ON c.n = t.n
                      WHERE t.n <= $4::bigint
                     UNION ALL
                     SELECT $2::uuid, c.id, c.document_id FROM chunks c JOIN documents d ON d.id = c.document_id
                      WHERE $3::boolean AND d.kb_id = $1::uuid AND d.sha256 = 'many1'",
                )
                .bind(kb)
                .bind(open)
                .bind(with_open)
                .bind(documents)
                .fetch_one(&mut *tx)
                .await?;
                let took = plan[0]["Triggers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|t| t["Trigger Name"] == "fact_evidence_marks_judged_statements")
                    .and_then(|t| t["Time"].as_f64())
                    .ok_or_else(|| anyhow::anyhow!("no time for the trigger in {plan}"))?;
                let marked: i64 =
                    sqlx::query_scalar("SELECT count(*) FROM judged_statements WHERE kb_id = $1")
                        .bind(kb)
                        .fetch_one(&mut *tx)
                        .await?;
                tx.rollback().await?;
                anyhow::Ok((took, marked))
            }
        };
        for with_open in [false, true] {
            let (mut few, mut many) = (f64::MAX, f64::MAX);
            for _ in 0..3 {
                let (took, marked) = write(FEW, with_open).await?;
                assert_eq!(marked, i64::from(with_open));
                few = few.min(took);
                let (took, marked) = write(DOCUMENTS, with_open).await?;
                assert_eq!(marked, i64::from(with_open));
                many = many.min(took);
            }
            // Ten times the rows: about ten times the time. A pass over the insert per document would be a hundred
            assert!(
                many <= 25.0 * few + 10.0,
                "open statement {with_open}: the trigger took {few:.2} ms for {FEW} documents, {many:.2} ms for {DOCUMENTS}"
            );
        }
        anyhow::Ok(())
    }
    .await;
    base.cleanup().await?;
    run
}
