//! RC-026: a delete or a restore queues the recompute only for the facts whose witness it can move.
//!
//! - A fact whose witness is older than everything a document says, cited by that document among many others, is not in the recompute that
//!   deleting or restoring the document queues; neither is the typed row that follows it. The facts the document voided or revived are, and so is
//!   a fact whose witness the document held, and a typed row that follows a statement the delete voided;
//! - After any delete or restore of any one document, recomputing every fact of the base moves nothing: the facts that were left out had nothing to move;
//! - A fact is left out only while a live piece elsewhere carries its witness: a witness an earlier pass left too early, a row whose dated documents
//!   are all gone, and a fact whose carrying document another transaction is changing right now are recomputed.
//! - An open statement whose witness is empty is recomputed only when the document carries a date that could fill it (RC-062): deleting or
//!   restoring an undated document leaves it out, and restoring a dated document fills it. A typed row with an empty witness is recomputed
//!   as before.
//!
//! Without `UTOPIA_DATABASE_URL` it skips rather than fails. It sets up and tears down its own data and never touches an existing database.

use chrono::{DateTime, TimeZone, Utc};
use sqlx::PgPool;
use utopia_store::graph::{self, FactObject};
use uuid::Uuid;

fn day(y: i32, m: u32, d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap()
}

type Witness<'a> = Option<(DateTime<Utc>, &'a str)>;

/// The base's own small world: an organization, a knowledge base, two entities and one relation type for typed rows
async fn world(pool: &PgPool, org_name: &str) -> anyhow::Result<(Uuid, Uuid, [Uuid; 3])> {
    sqlx::query("DELETE FROM organizations WHERE name = $1")
        .bind(org_name)
        .execute(pool)
        .await?;
    let (org, ws, kb, watch, market, sold_in) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','{org_name}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{org_name}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','{org_name}');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES
             ('{watch}','{kb}','watch'), ('{market}','{kb}','market');
         INSERT INTO relation_types(id,kb_id,key,label,kind,temporal,description) VALUES
             ('{sold_in}','{kb}','sold_in','sold in','relation','state','');"
    ))
    .execute(pool)
    .await?;
    Ok((org, kb, [watch, market, sold_in]))
}

async fn tear_down(pool: &PgPool, org: Uuid, kb: Uuid) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM jobs WHERE kind IN ('reattest_facts', 'narrow_reattest', 'process_document') AND (payload->>'kb_id' = $1 OR payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id = $2))")
        .bind(kb.to_string())
        .bind(kb)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(pool)
        .await?;
    Ok(())
}

/// One document with one chunk; `sha256` is the file name, so uploading that name again restores it from the trash
async fn document(
    pool: &PgPool,
    kb: Uuid,
    own: Option<DateTime<Utc>>,
) -> anyhow::Result<(Uuid, Uuid)> {
    let (doc, chunk) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO documents (id, kb_id, filename, sha256, doc_time, doc_time_source)
         VALUES ($1, $2, $3, $3, $4, $5)",
    )
    .bind(doc)
    .bind(kb)
    .bind(format!("doc-{doc}.md"))
    .bind(own)
    .bind(if own.is_some() { "content" } else { "none" })
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ($1, $2, $3, 0, $4)",
    )
    .bind(chunk)
    .bind(kb)
    .bind(doc)
    .bind("# report\nthe watch is sold in the market.")
    .execute(pool)
    .await?;
    Ok((doc, chunk))
}

/// One open statement with evidence in these chunks; an entry that is `Some` records its section's date
async fn statement(
    pool: &PgPool,
    kb: Uuid,
    subject: Uuid,
    object: Uuid,
    phrase: &str,
    evidence: &[(Uuid, Witness<'_>)],
) -> anyhow::Result<Uuid> {
    let (id, _) = graph::insert_open_statement(
        pool,
        kb,
        subject,
        phrase,
        FactObject::Entity(object),
        None,
        0.9,
    )
    .await?;
    for (chunk, witness) in evidence {
        graph::add_evidence(
            pool,
            id,
            *chunk,
            Some("the watch is sold in the market"),
            None,
        )
        .await?;
        graph::witness_evidence(pool, id, *chunk, *witness).await?;
    }
    Ok(id)
}

/// One typed row materialized from these statements: records the sources and copies their evidence
async fn typed(
    pool: &PgPool,
    kb: Uuid,
    [subject, object, predicate]: [Uuid; 3],
    sources: &[Uuid],
) -> anyhow::Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, predicate_id, layer, from_statement_id)
         VALUES ($1, $2, $3, $4, $5, 'typed', $6)",
    )
    .bind(id)
    .bind(kb)
    .bind(subject)
    .bind(object)
    .bind(predicate)
    .bind(sources[0])
    .execute(pool)
    .await?;
    for source in sources {
        sqlx::query("INSERT INTO typed_fact_sources (fact_id, statement_id) VALUES ($1, $2)")
            .bind(id)
            .bind(source)
            .execute(pool)
            .await?;
        sqlx::query(
            "INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id, doc_version,
                                        proposed_predicate, quote_start, quote_end)
             SELECT $1, chunk_id, quote, document_id, doc_version, proposed_predicate,
                    quote_start, quote_end
               FROM fact_evidence WHERE fact_id = $2
             ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(source)
        .execute(pool)
        .await?;
    }
    Ok(id)
}

async fn all_facts(pool: &PgPool, kb: Uuid) -> anyhow::Result<Vec<Uuid>> {
    Ok(
        sqlx::query_scalar("SELECT id FROM facts WHERE kb_id = $1 ORDER BY id")
            .bind(kb)
            .fetch_all(pool)
            .await?,
    )
}

type Witnesses = Vec<(Uuid, Option<DateTime<Utc>>, Option<String>)>;

async fn witnesses(pool: &PgPool, kb: Uuid) -> anyhow::Result<Witnesses> {
    Ok(sqlx::query_as(
        "SELECT id, attested_from, attested_by FROM facts
          WHERE kb_id = $1 AND invalidated_at IS NULL ORDER BY id",
    )
    .bind(kb)
    .fetch_all(pool)
    .await?)
}

/// Recomputes every fact of the base, statements first so the typed rows read their new witnesses
async fn recompute_everything(pool: &PgPool, kb: Uuid) -> anyhow::Result<()> {
    let facts = all_facts(pool, kb).await?;
    utopia_store::documents::reattest_facts(pool, kb, &facts).await?;
    utopia_store::materialize::sync_typed_attestation(pool, kb, None).await?;
    Ok(())
}

async fn queued_fact_ids(pool: &PgPool, kb: Uuid) -> anyhow::Result<Vec<Uuid>> {
    let payloads: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload FROM jobs
          WHERE kind = 'reattest_facts' AND status = 'queued' AND payload->>'kb_id' = $1",
    )
    .bind(kb.to_string())
    .fetch_all(pool)
    .await?;
    let mut ids = Vec::new();
    for payload in payloads {
        ids.extend(serde_json::from_value::<Vec<Uuid>>(
            payload["fact_ids"].clone(),
        )?);
    }
    ids.sort_unstable();
    Ok(ids)
}

#[tokio::test]
async fn a_witness_older_than_the_document_is_not_recomputed() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, names) = world(&pool, "push-again-reattests-only-what-can-move-test").await?;
    let [watch, market, _] = names;

    let run = async {
        // One old document from April, three pushed in December by one source
        let source = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO sources (id, kb_id, kind, name) VALUES ($1, $2, 'folder', 'mirror')",
        )
        .bind(source)
        .bind(kb)
        .execute(&pool)
        .await?;
        let (_old, old_chunk) = document(&pool, kb, Some(day(2026, 4, 1))).await?;
        let (pushed, pushed_chunk) = document(&pool, kb, Some(day(2026, 12, 1))).await?;
        let (_second, second_chunk) = document(&pool, kb, Some(day(2026, 12, 2))).await?;
        let (_third, third_chunk) = document(&pool, kb, Some(day(2026, 12, 3))).await?;
        sqlx::query("UPDATE documents SET source_id = $2, missing_since = now() WHERE id = $1")
            .bind(pushed)
            .bind(source)
            .execute(&pool)
            .await?;
        // The old fact every document repeats, and the typed row that follows it
        let old_fact = statement(
            &pool,
            kb,
            watch,
            market,
            "is sold in",
            &[
                (old_chunk, None),
                (pushed_chunk, None),
                (second_chunk, None),
                (third_chunk, None),
            ],
        )
        .await?;
        let follows_old = typed(&pool, kb, names, &[old_fact]).await?;
        // A fact the pushed document holds the witness of, and one only it says
        let held_here = statement(
            &pool,
            kb,
            watch,
            market,
            "ships to",
            &[(pushed_chunk, None), (second_chunk, None)],
        )
        .await?;
        let only_here =
            statement(&pool, kb, market, watch, "carries", &[(pushed_chunk, None)]).await?;
        // Only the pushed document says it, and an earlier pass of that document left its witness in March: it goes with the delete,
        // and the typed row that follows it and the old fact moves back to April
        let early_here =
            statement(&pool, kb, market, watch, "imports", &[(pushed_chunk, None)]).await?;
        let follows_early = typed(&pool, kb, names, &[early_here, old_fact]).await?;
        recompute_everything(&pool, kb).await?;
        sqlx::query("UPDATE facts SET attested_from = $2 WHERE id = $1")
            .bind(early_here)
            .bind(day(2026, 3, 1))
            .execute(&pool)
            .await?;
        utopia_store::materialize::sync_typed_attestation(&pool, kb, None).await?;

        // The cleanup deletes it and leaves the recompute queued
        let deleted =
            utopia_store::documents::delete_marked_missing(&pool, kb, source, pushed, None).await?;
        crate::a_delete_narrows_after_its_source::run_queued_narrowings(&pool, kb).await?;
        let on_delete = queued_fact_ids(&pool, kb).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &on_delete).await?;
        sqlx::query("DELETE FROM jobs WHERE kind = 'reattest_facts' AND payload->>'kb_id' = $1")
            .bind(kb.to_string())
            .execute(&pool)
            .await?;
        let after_delete = witnesses(&pool, kb).await?;
        recompute_everything(&pool, kb).await?;
        let delete_left = witnesses(&pool, kb).await? == after_delete;

        // The push finds it in the trash and queues the recompute
        utopia_store::documents::restore_queueing_reattest(&pool, kb, pushed, true).await?;
        crate::a_delete_narrows_after_its_source::run_queued_narrowings(&pool, kb).await?;
        let on_restore = queued_fact_ids(&pool, kb).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &on_restore).await?;
        let after_restore = witnesses(&pool, kb).await?;
        recompute_everything(&pool, kb).await?;
        let restore_left = witnesses(&pool, kb).await? == after_restore;

        let mut expected_delete = vec![held_here, only_here, early_here, follows_early];
        expected_delete.sort_unstable();
        anyhow::Ok((
            deleted,
            on_delete,
            expected_delete,
            on_restore,
            [old_fact, follows_old],
            delete_left,
            restore_left,
        ))
    }
    .await;

    tear_down(&pool, org, kb).await?;
    pool.close().await;
    let (deleted, on_delete, expected_delete, on_restore, left_out, delete_left, restore_left) =
        run?;
    assert!(deleted);
    assert_eq!(
        on_delete, expected_delete,
        "the delete queues only the facts it can move"
    );
    assert!(
        left_out
            .iter()
            .all(|fact| !on_delete.contains(fact) && !on_restore.contains(fact)),
        "the old fact and the row that follows it are left out"
    );
    assert!(
        delete_left && restore_left,
        "recomputing everything afterwards moves nothing"
    );
    Ok(())
}

/// RC-062: an empty witness is a minimum over no date. Taking an undated document away or giving it back cannot fill it, so the open
/// statements that cite it are not recomputed; a document that carries a date still fills it when it comes back. The typed row with an
/// empty witness is recomputed as before.
#[tokio::test]
async fn an_empty_witness_is_recomputed_only_when_the_document_can_fill_it() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, names) = world(&pool, "an-empty-witness-stays-empty-test").await?;
    let [watch, market, _] = names;

    let run = async {
        let source = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO sources (id, kb_id, kind, name) VALUES ($1, $2, 'folder', 'mirror')",
        )
        .bind(source)
        .bind(kb)
        .execute(&pool)
        .await?;
        // Three documents that carry no date, and one from May
        let (undated, undated_chunk) = document(&pool, kb, None).await?;
        let (_second, second_chunk) = document(&pool, kb, None).await?;
        let (_third, third_chunk) = document(&pool, kb, None).await?;
        let (dated, dated_chunk) = document(&pool, kb, Some(day(2026, 5, 1))).await?;
        sqlx::query(
            "UPDATE documents SET source_id = $2, missing_since = now() WHERE id = ANY($1)",
        )
        .bind(vec![undated, dated])
        .bind(source)
        .execute(&pool)
        .await?;
        // No document of this fact carries a date: its witness is empty, and so is that of the row that follows it
        let never_dated = statement(
            &pool,
            kb,
            watch,
            market,
            "is sold in",
            &[
                (undated_chunk, None),
                (second_chunk, None),
                (third_chunk, None),
            ],
        )
        .await?;
        let follows_never_dated = typed(&pool, kb, names, &[never_dated]).await?;
        // Only the May document dates this one
        let dated_in_may = statement(
            &pool,
            kb,
            watch,
            market,
            "ships to",
            &[(undated_chunk, None), (dated_chunk, None)],
        )
        .await?;
        recompute_everything(&pool, kb).await?;
        let before = witnesses(&pool, kb).await?;

        let mut queued = Vec::new();
        let mut left = Vec::new();
        // the undated document goes and comes back, then the dated one
        for document in [undated, dated] {
            utopia_store::documents::delete_marked_missing(&pool, kb, source, document, None)
                .await?;
            for restore in [false, true] {
                if restore {
                    utopia_store::documents::restore_queueing_reattest(&pool, kb, document, true)
                        .await?;
                }
                crate::a_delete_narrows_after_its_source::run_queued_narrowings(&pool, kb).await?;
                let ids = queued_fact_ids(&pool, kb).await?;
                utopia_store::documents::reattest_facts(&pool, kb, &ids).await?;
                sqlx::query(
                    "DELETE FROM jobs WHERE kind = 'reattest_facts' AND payload->>'kb_id' = $1",
                )
                .bind(kb.to_string())
                .execute(&pool)
                .await?;
                let after = witnesses(&pool, kb).await?;
                recompute_everything(&pool, kb).await?;
                left.push(witnesses(&pool, kb).await? == after);
                queued.push(ids);
            }
        }
        let filled_again = witnesses(&pool, kb).await? == before;
        anyhow::Ok((
            before,
            queued,
            left,
            filled_again,
            [never_dated, follows_never_dated, dated_in_may],
        ))
    }
    .await;

    tear_down(&pool, org, kb).await?;
    pool.close().await;
    let (before, queued, left, filled_again, [never_dated, follows_never_dated, dated_in_may]) =
        run?;
    let witness_of = |fact: Uuid| before.iter().find(|(id, ..)| *id == fact).map(|w| w.1);
    assert_eq!(witness_of(never_dated), Some(None));
    assert_eq!(witness_of(follows_never_dated), Some(None));
    assert_eq!(witness_of(dated_in_may), Some(Some(day(2026, 5, 1))));
    assert_eq!(
        queued[0],
        vec![follows_never_dated],
        "deleting an undated document recomputes no open statement"
    );
    assert_eq!(
        queued[1],
        vec![follows_never_dated],
        "restoring an undated document recomputes no open statement"
    );
    assert_eq!(
        queued[2],
        vec![dated_in_may],
        "deleting the document that dates a fact recomputes it"
    );
    assert_eq!(
        queued[3],
        vec![dated_in_may],
        "restoring a dated document recomputes the fact whose empty witness it fills"
    );
    assert!(
        left.iter().all(|same| *same),
        "recomputing everything afterwards moves nothing: {left:?}"
    );
    assert!(filled_again, "the May document dates its fact again");
    Ok(())
}

/// RC-062: a typed row's copied evidence keeps no section date, so its own evidence on an undated document shows no date. When the
/// statement it follows comes back with its section's date, the row's empty witness is filled all the same.
#[tokio::test]
async fn a_typed_row_with_an_empty_witness_follows_its_restored_statement() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, names) = world(&pool, "an-empty-typed-witness-is-filled-test").await?;
    let [watch, market, _] = names;

    let run = async {
        let source = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO sources (id, kb_id, kind, name) VALUES ($1, $2, 'folder', 'mirror')",
        )
        .bind(source)
        .bind(kb)
        .execute(&pool)
        .await?;
        // Neither document carries a date; one section of the first states June
        let (sectioned, sectioned_chunk) = document(&pool, kb, None).await?;
        let (_other, other_chunk) = document(&pool, kb, None).await?;
        sqlx::query("UPDATE documents SET source_id = $2, missing_since = now() WHERE id = $1")
            .bind(sectioned)
            .bind(source)
            .execute(&pool)
            .await?;
        let june = day(2026, 6, 1);
        let dated_by_section = statement(
            &pool,
            kb,
            watch,
            market,
            "is sold in",
            &[(sectioned_chunk, Some((june, "report")))],
        )
        .await?;
        let never_dated =
            statement(&pool, kb, watch, market, "ships to", &[(other_chunk, None)]).await?;
        // the row follows both, so it stays live when the first document goes
        let row = typed(&pool, kb, names, &[dated_by_section, never_dated]).await?;
        recompute_everything(&pool, kb).await?;
        let before = witnesses(&pool, kb).await?;

        utopia_store::documents::delete_marked_missing(&pool, kb, source, sectioned, None).await?;
        crate::a_delete_narrows_after_its_source::run_queued_narrowings(&pool, kb).await?;
        let ids = queued_fact_ids(&pool, kb).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &ids).await?;
        sqlx::query("DELETE FROM jobs WHERE kind = 'reattest_facts' AND payload->>'kb_id' = $1")
            .bind(kb.to_string())
            .execute(&pool)
            .await?;
        let without = witnesses(&pool, kb).await?;

        utopia_store::documents::restore_queueing_reattest(&pool, kb, sectioned, true).await?;
        crate::a_delete_narrows_after_its_source::run_queued_narrowings(&pool, kb).await?;
        let on_restore = queued_fact_ids(&pool, kb).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &on_restore).await?;
        let after = witnesses(&pool, kb).await?;
        recompute_everything(&pool, kb).await?;
        let left = witnesses(&pool, kb).await? == after;
        anyhow::Ok((before, without, after, on_restore, left, row, june))
    }
    .await;

    tear_down(&pool, org, kb).await?;
    pool.close().await;
    let (before, without, after, on_restore, left, row, june) = run?;
    let witness_of =
        |all: &Witnesses, fact: Uuid| all.iter().find(|(id, ..)| *id == fact).map(|w| w.1);
    assert_eq!(witness_of(&before, row), Some(Some(june)));
    assert_eq!(
        witness_of(&without, row),
        Some(None),
        "without the dated section the row has no witness"
    );
    assert!(
        on_restore.contains(&row),
        "the restore recomputes the row whose statement comes back"
    );
    assert_eq!(
        witness_of(&after, row),
        Some(Some(june)),
        "the row is dated by its statement's section again"
    );
    assert!(left, "recomputing everything afterwards moves nothing");
    Ok(())
}

/// A small deterministic generator, so the base is the same on every run
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below
    }
}

#[tokio::test]
async fn after_any_delete_or_restore_a_full_recompute_moves_nothing() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, names) = world(&pool, "full-recompute-moves-nothing-test").await?;
    let [watch, market, _] = names;

    let run = async {
        let mut rng = Lcg(20_261_203);
        // Documents with their own date, or none
        let mut docs = Vec::new();
        for i in 0..6 {
            let own = (i != 2).then(|| day(2026, 1 + (i * 2) as u32 % 12, 1 + i as u32));
            docs.push(document(&pool, kb, own).await?);
        }
        // Two documents were pushed again with an earlier date than they carry now: their evidence reads the version's date
        for i in [1usize, 4] {
            let version: i32 = sqlx::query_scalar("SELECT doc_version FROM chunks WHERE id = $1")
                .bind(docs[i].1)
                .fetch_one(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO document_versions (id, document_id, version, sha256, doc_time)
                 VALUES ($1, $2, $3, 'v', $4)",
            )
            .bind(Uuid::now_v7())
            .bind(docs[i].0)
            .bind(version)
            .bind(day(2010 + i as i32, 3, 1))
            .execute(&pool)
            .await?;
        }
        let sections = [day(2015, 6, 1), day(2020, 6, 1), day(2026, 7, 1)];
        let names_of = ["2015 report", "2020 report", "2026 report"];
        let mut statements = Vec::new();
        for s in 0..14 {
            let mut evidence = Vec::new();
            for (_, chunk) in &docs {
                if rng.next(3) == 0 {
                    let pick = rng.next(4) as usize;
                    let witness = (pick < 3).then(|| (sections[pick], names_of[pick]));
                    evidence.push((*chunk, witness));
                }
            }
            if evidence.is_empty() {
                evidence.push((docs[s % docs.len()].1, None));
            }
            let (subject, object) = if s % 2 == 0 {
                (watch, market)
            } else {
                (market, watch)
            };
            statements.push(
                statement(
                    &pool,
                    kb,
                    subject,
                    object,
                    &format!("phrase {s}"),
                    &evidence,
                )
                .await?,
            );
        }
        // Typed rows following one or two statements each
        for t in 0..10 {
            let first = statements[t];
            let mut sources = vec![first];
            if t % 3 != 0 {
                sources.push(statements[(t + 1 + 2 * (t % 3)) % statements.len()]);
            }
            typed(&pool, kb, names, &sources).await?;
        }
        // Rows a person wrote: no source statements, dated by the earliest of their documents
        for h in 0..3 {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO facts (id, kb_id, subject_id, object_id, predicate_id, layer)
                 VALUES ($1, $2, $3, $4, $5, 'typed')",
            )
            .bind(id)
            .bind(kb)
            .bind(if h % 2 == 0 { watch } else { market })
            .bind(if h % 2 == 0 { market } else { watch })
            .bind(names[2])
            .execute(&pool)
            .await?;
            for (_, chunk) in &docs {
                if rng.next(2) == 0 {
                    graph::add_evidence(
                        &pool,
                        id,
                        *chunk,
                        Some("the watch is sold in the market"),
                        None,
                    )
                    .await?;
                }
            }
        }
        recompute_everything(&pool, kb).await?;

        let mut moved = Vec::new();
        for (doc, _) in &docs {
            utopia_store::documents::delete(&pool, kb, *doc, None).await?;
            let after = witnesses(&pool, kb).await?;
            recompute_everything(&pool, kb).await?;
            if witnesses(&pool, kb).await? != after {
                moved.push(("delete", *doc));
            }
            utopia_store::documents::restore(&pool, kb, *doc).await?;
            let after = witnesses(&pool, kb).await?;
            recompute_everything(&pool, kb).await?;
            if witnesses(&pool, kb).await? != after {
                moved.push(("restore", *doc));
            }
        }
        anyhow::Ok(moved)
    }
    .await;

    tear_down(&pool, org, kb).await?;
    pool.close().await;
    assert_eq!(run?, Vec::<(&str, Uuid)>::new());
    Ok(())
}

#[tokio::test]
async fn a_restored_section_older_than_the_typed_row_moves_it_back() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, names) = world(&pool, "restored-section-moves-the-typed-row-test").await?;
    let [watch, market, _] = names;

    let run = async {
        let (pushed, pushed_chunk) = document(&pool, kb, Some(day(2026, 12, 1))).await?;
        let (_other, other_chunk) = document(&pool, kb, Some(day(2026, 12, 2))).await?;
        // The pushed document's section speaks of 2015; the other's of 2020. The typed row follows both statements
        let from_2015 = statement(
            &pool,
            kb,
            watch,
            market,
            "is sold in",
            &[
                (pushed_chunk, Some((day(2015, 6, 1), "2015 report"))),
                (other_chunk, None),
            ],
        )
        .await?;
        let from_2020 = statement(
            &pool,
            kb,
            watch,
            market,
            "ships to",
            &[(other_chunk, Some((day(2020, 6, 1), "2020 report")))],
        )
        .await?;
        let follows_both = typed(&pool, kb, names, &[from_2015, from_2020]).await?;
        recompute_everything(&pool, kb).await?;
        let first = witnesses(&pool, kb).await?;

        utopia_store::documents::delete(&pool, kb, pushed, None).await?;
        recompute_everything(&pool, kb).await?;
        let row_after_delete: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT attested_from FROM facts WHERE id = $1")
                .bind(follows_both)
                .fetch_one(&pool)
                .await?;
        utopia_store::documents::restore(&pool, kb, pushed).await?;
        let after_restore = witnesses(&pool, kb).await?;
        anyhow::Ok((first, row_after_delete, after_restore))
    }
    .await;

    tear_down(&pool, org, kb).await?;
    pool.close().await;
    let (first, row_after_delete, after_restore) = run?;
    assert_eq!(row_after_delete, Some(day(2020, 6, 1)));
    assert_eq!(
        after_restore, first,
        "the restore brings the 2015 section back to the statement and to the row"
    );
    Ok(())
}

#[tokio::test]
async fn a_witness_no_live_piece_carries_is_recomputed() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, names) = world(&pool, "witness-no-live-piece-carries-test").await?;
    let [watch, market, predicate] = names;

    let run = async {
        // A statement whose 2015 section was dated again as July 2026 by a later pass: the stored witness stays 2015
        let (redated, redated_chunk) = document(&pool, kb, Some(day(2026, 12, 1))).await?;
        let (_other, other_chunk) = document(&pool, kb, Some(day(2026, 12, 2))).await?;
        let stale = statement(
            &pool,
            kb,
            watch,
            market,
            "is sold in",
            &[
                (redated_chunk, Some((day(2015, 6, 1), "2015 report"))),
                (other_chunk, Some((day(2020, 6, 1), "2020 report"))),
            ],
        )
        .await?;
        // The typed row that follows it counts on its 2015 witness
        let follows_stale = typed(&pool, kb, names, &[stale]).await?;
        // Two sections of 2015 under two names; the one stored is the first document's, which a later pass dates as July 2026
        let (renamed, renamed_chunk) = document(&pool, kb, Some(day(2026, 12, 3))).await?;
        let (_named, named_chunk) = document(&pool, kb, Some(day(2026, 12, 4))).await?;
        let named = statement(
            &pool,
            kb,
            market,
            watch,
            "ships to",
            &[
                (renamed_chunk, Some((day(2015, 6, 1), "first 2015 report"))),
                (named_chunk, Some((day(2015, 6, 1), "second 2015 report"))),
            ],
        )
        .await?;
        // A row a person wrote, cited by a March, a January and an undated document
        let (march, march_chunk) = document(&pool, kb, Some(day(2026, 3, 1))).await?;
        let (january, january_chunk) = document(&pool, kb, Some(day(2026, 1, 1))).await?;
        let (_undated, undated_chunk) = document(&pool, kb, None).await?;
        let written = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO facts (id, kb_id, subject_id, object_id, predicate_id, layer)
             VALUES ($1, $2, $3, $4, $5, 'typed')",
        )
        .bind(written)
        .bind(kb)
        .bind(market)
        .bind(watch)
        .bind(predicate)
        .execute(&pool)
        .await?;
        for chunk in [march_chunk, january_chunk, undated_chunk] {
            graph::add_evidence(
                &pool,
                written,
                chunk,
                Some("the watch is sold in the market"),
                None,
            )
            .await?;
        }
        recompute_everything(&pool, kb).await?;
        graph::witness_evidence(
            &pool,
            named,
            renamed_chunk,
            Some((day(2026, 7, 1), "2026 report")),
        )
        .await?;
        let named_before: Option<String> =
            sqlx::query_scalar("SELECT attested_by FROM facts WHERE id = $1")
                .bind(named)
                .fetch_one(&pool)
                .await?;

        let mut moved = Vec::new();
        utopia_store::documents::delete(&pool, kb, renamed, None).await?;
        let after = witnesses(&pool, kb).await?;
        recompute_everything(&pool, kb).await?;
        if witnesses(&pool, kb).await? != after {
            moved.push("delete of the document whose section name was stored");
        }
        graph::witness_evidence(
            &pool,
            stale,
            redated_chunk,
            Some((day(2026, 7, 1), "2026 report")),
        )
        .await?;
        utopia_store::documents::delete(&pool, kb, redated, None).await?;
        let after = witnesses(&pool, kb).await?;
        recompute_everything(&pool, kb).await?;
        if witnesses(&pool, kb).await? != after {
            moved.push("delete of the document dated again");
        }
        // March goes, then January: no dated document is left, the row keeps January; March comes back and dates it
        for (step, doc) in [("delete march", march), ("delete january", january)] {
            utopia_store::documents::delete(&pool, kb, doc, None).await?;
            let after = witnesses(&pool, kb).await?;
            recompute_everything(&pool, kb).await?;
            if witnesses(&pool, kb).await? != after {
                moved.push(step);
            }
        }
        utopia_store::documents::restore(&pool, kb, march).await?;
        let after = witnesses(&pool, kb).await?;
        recompute_everything(&pool, kb).await?;
        if witnesses(&pool, kb).await? != after {
            moved.push("restore march");
        }
        let stale_now: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT attested_from FROM facts WHERE id = $1")
                .bind(stale)
                .fetch_one(&pool)
                .await?;
        let written_now: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT attested_from FROM facts WHERE id = $1")
                .bind(written)
                .fetch_one(&pool)
                .await?;
        let follows_now: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT attested_from FROM facts WHERE id = $1")
                .bind(follows_stale)
                .fetch_one(&pool)
                .await?;
        let named_now: Option<String> =
            sqlx::query_scalar("SELECT attested_by FROM facts WHERE id = $1")
                .bind(named)
                .fetch_one(&pool)
                .await?;
        anyhow::Ok((
            moved,
            stale_now,
            written_now,
            follows_now,
            named_before,
            named_now,
        ))
    }
    .await;

    tear_down(&pool, org, kb).await?;
    pool.close().await;
    let (moved, stale_now, written_now, follows_now, named_before, named_now) = run?;
    assert_eq!(
        moved,
        Vec::<&str>::new(),
        "every step left nothing to recompute"
    );
    assert_eq!(
        (stale_now, written_now, follows_now),
        (
            Some(day(2020, 6, 1)),
            Some(day(2026, 3, 1)),
            Some(day(2020, 6, 1))
        )
    );
    assert_eq!(
        (named_before.as_deref(), named_now.as_deref()),
        (Some("first 2015 report"), Some("second 2015 report"))
    );
    Ok(())
}

#[tokio::test]
async fn a_carrying_document_being_changed_proves_nothing() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, [watch, market, _]) =
        world(&pool, "carrying-document-being-changed-test").await?;

    let run = async {
        let source = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO sources (id, kb_id, kind, name) VALUES ($1, $2, 'folder', 'mirror')",
        )
        .bind(source)
        .bind(kb)
        .execute(&pool)
        .await?;
        let (old, old_chunk) = document(&pool, kb, Some(day(2026, 4, 1))).await?;
        let (pushed, pushed_chunk) = document(&pool, kb, Some(day(2026, 12, 1))).await?;
        sqlx::query("UPDATE documents SET source_id = $2, missing_since = now() WHERE id = $1")
            .bind(pushed)
            .bind(source)
            .execute(&pool)
            .await?;
        let fact = statement(
            &pool,
            kb,
            watch,
            market,
            "is sold in",
            &[(old_chunk, None), (pushed_chunk, None)],
        )
        .await?;
        recompute_everything(&pool, kb).await?;

        // Another transaction is changing the April document, the only piece that carries the witness
        let mut other = pool.begin().await?;
        sqlx::query("SELECT id FROM documents WHERE id = $1 FOR UPDATE")
            .bind(old)
            .execute(&mut *other)
            .await?;
        utopia_store::documents::delete_marked_missing(&pool, kb, source, pushed, None).await?;
        // the narrowing runs while the other transaction still holds the piece
        crate::a_delete_narrows_after_its_source::run_queued_narrowings(&pool, kb).await?;
        other.rollback().await?;
        let piece_changing = queued_fact_ids(&pool, kb).await?;
        sqlx::query("DELETE FROM jobs WHERE kind = 'reattest_facts' AND payload->>'kb_id' = $1")
            .bind(kb.to_string())
            .execute(&pool)
            .await?;
        // A recompute is writing the fact itself while the push comes back
        let mut other = pool.begin().await?;
        sqlx::query("SELECT id FROM facts WHERE id = $1 FOR UPDATE")
            .bind(fact)
            .execute(&mut *other)
            .await?;
        utopia_store::documents::restore_queueing_reattest(&pool, kb, pushed, true).await?;
        crate::a_delete_narrows_after_its_source::run_queued_narrowings(&pool, kb).await?;
        other.rollback().await?;
        let fact_changing = queued_fact_ids(&pool, kb).await?;
        anyhow::Ok(((piece_changing, fact_changing), fact))
    }
    .await;

    tear_down(&pool, org, kb).await?;
    pool.close().await;
    let ((piece_changing, fact_changing), fact) = run?;
    assert_eq!(piece_changing, vec![fact]);
    assert_eq!(fact_changing, vec![fact]);
    Ok(())
}

#[tokio::test]
async fn a_witness_past_the_first_rows_is_found_by_its_date() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, names) = world(&pool, "witness-found-by-its-date-test").await?;
    let [watch, market, predicate] = names;

    let run = async {
        // A row a person wrote, cited by 250 December documents first and by an April one last: its witness sits past its first 200 rows
        let written = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO facts (id, kb_id, subject_id, object_id, predicate_id, layer)
             VALUES ($1, $2, $3, $4, $5, 'typed')",
        )
        .bind(written)
        .bind(kb)
        .bind(watch)
        .bind(market)
        .bind(predicate)
        .execute(&pool)
        .await?;
        let mut december = Vec::new();
        for i in 0..250u32 {
            let (doc, chunk) = document(&pool, kb, Some(day(2026, 12, 1 + i % 28))).await?;
            graph::add_evidence(
                &pool,
                written,
                chunk,
                Some("the watch is sold in the market"),
                None,
            )
            .await?;
            december.push(doc);
        }
        let (_april, april_chunk) = document(&pool, kb, Some(day(2026, 4, 1))).await?;
        graph::add_evidence(
            &pool,
            written,
            april_chunk,
            Some("the watch is sold in the market"),
            None,
        )
        .await?;
        recompute_everything(&pool, kb).await?;

        let pushed = december[0];
        utopia_store::documents::delete(&pool, kb, pushed, None).await?;
        utopia_store::documents::restore_queueing_reattest(&pool, kb, pushed, true).await?;
        crate::a_delete_narrows_after_its_source::run_queued_narrowings(&pool, kb).await?;
        anyhow::Ok(queued_fact_ids(&pool, kb).await?)
    }
    .await;

    tear_down(&pool, org, kb).await?;
    pool.close().await;
    assert_eq!(
        run?,
        Vec::<Uuid>::new(),
        "the April document carries the witness"
    );
    Ok(())
}

#[tokio::test]
async fn a_witness_carried_by_a_section_date_is_found() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, [watch, market, _]) = world(&pool, "witness-carried-by-a-section-test").await?;

    let run = async {
        // The witness is a 2015 section of a December report, not the report's own date
        let (_report, report_chunk) = document(&pool, kb, Some(day(2026, 12, 2))).await?;
        let (pushed, pushed_chunk) = document(&pool, kb, Some(day(2026, 12, 1))).await?;
        let fact = statement(
            &pool,
            kb,
            watch,
            market,
            "is sold in",
            &[
                (report_chunk, Some((day(2015, 6, 1), "2015 report"))),
                (pushed_chunk, None),
            ],
        )
        .await?;
        recompute_everything(&pool, kb).await?;
        utopia_store::documents::delete(&pool, kb, pushed, None).await?;
        utopia_store::documents::restore_queueing_reattest(&pool, kb, pushed, true).await?;
        crate::a_delete_narrows_after_its_source::run_queued_narrowings(&pool, kb).await?;
        let same_content = queued_fact_ids(&pool, kb).await?;
        sqlx::query("DELETE FROM jobs WHERE kind = 'reattest_facts' AND payload->>'kb_id' = $1")
            .bind(kb.to_string())
            .execute(&pool)
            .await?;
        // Pushed again with other bytes: its date is about to change, so every fact citing it is queued
        utopia_store::documents::delete(&pool, kb, pushed, None).await?;
        utopia_store::documents::restore_queueing_reattest(&pool, kb, pushed, false).await?;
        let new_content = queued_fact_ids(&pool, kb).await?;
        anyhow::Ok((same_content, new_content, fact))
    }
    .await;

    tear_down(&pool, org, kb).await?;
    pool.close().await;
    let (same_content, new_content, fact) = run?;
    assert_eq!(
        same_content,
        Vec::<Uuid>::new(),
        "the 2015 section carries the witness"
    );
    assert_eq!(new_content, vec![fact]);
    Ok(())
}
