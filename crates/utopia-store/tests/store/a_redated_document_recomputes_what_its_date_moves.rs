//! RC-028: a dated document that takes a new date queues the recompute of the witnesses its date can move; a tied witness has one name.
//!
//! - New content with a later date queues the facts whose witness the old date held, and running that task moves them to the next document;
//! - a new content date that is earlier than a witness queues that fact, and the task moves it to the new date;
//! - a fact whose witness is older than both dates is not queued, nor is anything when the date stays;
//! - open statements and the typed rows that follow them are not queued, also one whose evidence kept no date of its own (a known gap);
//! - a proof on another document that is being re-dated at the same time counts for nothing, and a re-date waits for one that holds its document as proof;
//! - a document dated for the first time queues the facts its date is earlier than and those it is the only date of;
//! - when two evidence rows stand for the same date and both attest, the name is the one the recompute picks, whichever row was dated last.
//!
//! Without `UTOPIA_DATABASE_URL` it skips rather than fails. It sets up and tears down its own data and never touches an existing database.

use chrono::{DateTime, TimeZone, Utc};
use sqlx::PgPool;
use utopia_store::graph::{self, FactObject};
use uuid::Uuid;

const ORG: &str = "a-redated-document-recomputes-what-its-date-moves-test";

fn day(y: i32, m: u32, d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap()
}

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
    // its first version keeps the date it had then, as an upload records it
    sqlx::query(
        "INSERT INTO document_versions (id, document_id, version, sha256, size_bytes, doc_time)
         VALUES ($1, $2, 1, $3, 1, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(doc)
    .bind(format!("doc-{doc}.md"))
    .bind(own)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ($1, $2, $3, 0, $4)",
    )
    .bind(chunk)
    .bind(kb)
    .bind(doc)
    .bind("the watch is sold in the market")
    .execute(pool)
    .await?;
    Ok((doc, chunk))
}

async fn witness(
    pool: &PgPool,
    fact: Uuid,
) -> anyhow::Result<(Option<DateTime<Utc>>, Option<String>)> {
    Ok(
        sqlx::query_as("SELECT attested_from, attested_by FROM facts WHERE id = $1")
            .bind(fact)
            .fetch_one(pool)
            .await?,
    )
}

/// The facts of every waiting `reattest_facts` task of this base, sorted; the tasks are removed, as a worker would after running them
async fn take_queued(pool: &PgPool, kb: Uuid) -> anyhow::Result<Vec<Uuid>> {
    let payloads: Vec<serde_json::Value> = sqlx::query_scalar(
        "DELETE FROM jobs WHERE kind = 'reattest_facts' AND status = 'queued' AND payload->>'kb_id' = $1
         RETURNING payload",
    )
    .bind(kb.to_string())
    .fetch_all(pool)
    .await?;
    let mut facts = Vec::new();
    for p in payloads {
        let ids: Vec<Uuid> = serde_json::from_value(p["fact_ids"].clone())?;
        facts.extend(ids);
    }
    facts.sort();
    facts.dedup();
    Ok(facts)
}

async fn world(pool: &PgPool, name: &str) -> anyhow::Result<(Uuid, Uuid, [Uuid; 3])> {
    sqlx::query("DELETE FROM organizations WHERE name = $1")
        .bind(name)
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
        "INSERT INTO organizations(id,name) VALUES ('{org}','{name}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{name}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','{name}');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES ('{watch}','{kb}','watch'), ('{market}','{kb}','market');
         INSERT INTO relation_types(id,kb_id,key,label,kind,temporal,description) VALUES
             ('{sold_in}','{kb}','sold_in','sold in','relation','state','');"
    ))
    .execute(pool)
    .await?;
    Ok((org, kb, [watch, market, sold_in]))
}

async fn tear_down(pool: &PgPool, org: Uuid, kb: Uuid) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM jobs WHERE kind IN ('reattest_facts', 'process_document') AND (payload->>'kb_id' = $1 OR payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id = $2))")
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

/// Waits until some connection is waiting for a lock that `holder` holds.
async fn until_blocked_by(pool: &PgPool, holder: i32) -> anyhow::Result<()> {
    for _ in 0..500 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
              WHERE wait_event_type = 'Lock' AND $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(holder)
        .fetch_one(pool)
        .await?;
        if waiting {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    anyhow::bail!("nothing waited for the lock")
}

/// A row a person wrote: dated by the earliest of the documents that cite it
async fn written(
    pool: &PgPool,
    kb: Uuid,
    [watch, market, sold_in]: [Uuid; 3],
    chunks: &[Uuid],
) -> anyhow::Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, predicate_id, layer)
         VALUES ($1, $2, $3, $4, $5, 'typed')",
    )
    .bind(id)
    .bind(kb)
    .bind(watch)
    .bind(market)
    .bind(sold_in)
    .execute(pool)
    .await?;
    for chunk in chunks {
        graph::add_evidence(pool, id, *chunk, Some("sold in"), None).await?;
    }
    Ok(id)
}

#[tokio::test]
async fn a_new_date_queues_the_witnesses_it_can_move() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, names) = world(&pool, ORG).await?;
    let [watch, market, _] = names;

    let run = async {
        let (a, a_chunk) = document(&pool, kb, Some(day(2021, 1, 1))).await?;
        let (b, b_chunk) = document(&pool, kb, Some(day(2022, 1, 1))).await?;
        let (c, c_chunk) = document(&pool, kb, Some(day(2019, 1, 1))).await?;
        let (undated, undated_chunk) = document(&pool, kb, None).await?;
        let (later, later_chunk) = document(&pool, kb, None).await?;
        // a row a person wrote, dated by `a` until it moves
        let row = written(&pool, kb, names, &[a_chunk, b_chunk]).await?;
        // an open statement reads the date its document's version kept, which a new date of the document does not change
        let (statement, _) = graph::insert_open_statement(
            &pool,
            kb,
            watch,
            "sold in",
            FactObject::Entity(market),
            None,
            0.9,
        )
        .await?;
        for chunk in [a_chunk, b_chunk] {
            graph::add_evidence(&pool, statement, chunk, Some("sold in"), None).await?;
        }
        // an open statement whose evidence on `a` kept no date of its own (no section date, a version that recorded none) reads `a`'s date,
        // but is left to the dating pass like the statement above (a known gap: the next recompute of the fact brings it up to date)
        let (unversioned, _) = graph::insert_open_statement(
            &pool,
            kb,
            watch,
            "on sale in",
            FactObject::Entity(market),
            None,
            0.9,
        )
        .await?;
        for chunk in [a_chunk, b_chunk] {
            graph::add_evidence(&pool, unversioned, chunk, Some("on sale in"), None).await?;
        }
        sqlx::query(
            "UPDATE fact_evidence SET doc_version = 99 WHERE fact_id = $1 AND chunk_id = $2",
        )
        .bind(unversioned)
        .bind(a_chunk)
        .execute(&pool)
        .await?;
        // a typed row that follows the statement: it moves with the statement, not with the document
        let follower = written(&pool, kb, names, &[a_chunk, b_chunk]).await?;
        sqlx::query("INSERT INTO typed_fact_sources (fact_id, statement_id) VALUES ($1, $2)")
            .bind(follower)
            .bind(statement)
            .execute(&pool)
            .await?;
        // older than anything `a` can say
        let old = written(&pool, kb, names, &[c_chunk, a_chunk]).await?;
        // cited by a document that has no date yet
        let first = written(&pool, kb, names, &[undated_chunk, b_chunk]).await?;
        // cited only by the document that has no date yet, on a timeline of its own (which no other row's recompute tidies)
        let lonely = written(&pool, kb, [market, watch, names[2]], &[undated_chunk]).await?;
        utopia_store::documents::reattest_facts(
            &pool,
            kb,
            &[row, statement, unversioned, follower, old, first, lonely],
        )
        .await?;
        take_queued(&pool, kb).await?;
        // cited by `b` and by a document that has no date yet, on a timeline of its own
        let pair = written(&pool, kb, [watch, watch, names[2]], &[later_chunk, b_chunk]).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &[pair]).await?;
        // a row no pass has dated yet (a recompute would give it the upload moment of its document)
        sqlx::query("UPDATE facts SET attested_from = NULL, attested_by = NULL WHERE id = $1")
            .bind(lonely)
            .execute(&pool)
            .await?;
        let moved = vec![row];
        let mut seen = Vec::new();

        // new content with a later date: the witnesses `a` held go to `b`
        utopia_store::documents::replace_content_and_enqueue_processing(
            &pool,
            a,
            "a.md",
            "text/markdown",
            1,
            "new-bytes",
            Some(day(2023, 1, 1)),
        )
        .await?;
        let queued = take_queued(&pool, kb).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &queued).await?;
        seen.push((
            "later date",
            queued == moved,
            [
                witness(&pool, row).await?.0,
                witness(&pool, statement).await?.0,
            ],
        ));
        seen.push((
            "later date: statement without its own date",
            true,
            [witness(&pool, unversioned).await?.0, None],
        ));

        // the content then states an earlier date than the witnesses
        utopia_store::documents::set_content_date(&pool, a, day(2020, 1, 1)).await?;
        let queued = take_queued(&pool, kb).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &queued).await?;
        seen.push((
            "earlier date",
            queued == moved,
            [
                witness(&pool, row).await?.0,
                witness(&pool, statement).await?.0,
            ],
        ));
        seen.push((
            "earlier date: statement without its own date",
            true,
            [witness(&pool, unversioned).await?.0, None],
        ));

        // the same date again: nothing to queue
        utopia_store::documents::set_content_date(&pool, a, day(2020, 1, 1)).await?;
        seen.push((
            "same date",
            take_queued(&pool, kb).await?.is_empty(),
            [None, None],
        ));

        // another transaction is re-dating `c`, which proves the witness of `old`: that proof counts for nothing, `old` is recomputed too
        let mut other = pool.begin().await?;
        sqlx::query("SELECT 1 FROM documents WHERE id = $1 FOR UPDATE")
            .bind(c)
            .execute(&mut *other)
            .await?;
        utopia_store::documents::set_content_date(&pool, a, day(2024, 1, 1)).await?;
        other.rollback().await?;
        let queued = take_queued(&pool, kb).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &queued).await?;
        let mut both = vec![row, old];
        both.sort();
        seen.push((
            "proof being re-dated",
            queued == both,
            [witness(&pool, row).await?.0, witness(&pool, old).await?.0],
        ));

        seen.push((
            "older witness",
            true,
            [
                witness(&pool, old).await?.0,
                witness(&pool, follower).await?.0,
            ],
        ));

        // another re-date holds `a` as proof while it moves `c`, the proof of `old`, to an earlier date: the re-date of `a` waits for it
        // and then finds the proof gone (deciding first would have counted on the old date of `c`, and the two would deadlock)
        let mut other = pool.begin().await?;
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *other)
            .await?;
        sqlx::query("SELECT 1 FROM documents WHERE id = $1 FOR SHARE")
            .bind(a)
            .execute(&mut *other)
            .await?;
        let redate = tokio::spawn({
            let pool = pool.clone();
            async move {
                utopia_store::documents::replace_content_and_enqueue_processing(
                    &pool,
                    a,
                    "a.md",
                    "text/markdown",
                    1,
                    "newer-bytes",
                    Some(day(2025, 1, 1)),
                )
                .await
            }
        });
        until_blocked_by(&pool, holder).await?;
        sqlx::query("UPDATE documents SET doc_time = $2 WHERE id = $1")
            .bind(c)
            .bind(day(2018, 6, 1))
            .execute(&mut *other)
            .await?;
        other.commit().await?;
        redate.await??;
        let queued = take_queued(&pool, kb).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &queued).await?;
        // `row` goes too: the check counts every date `a` could have given it, and its evidence sits on the first version, dated 2021
        let mut expected = vec![row, old];
        expected.sort();
        seen.push((
            "proof re-dated meanwhile",
            queued == expected,
            [witness(&pool, old).await?.0, None],
        ));

        // a first date, later than the witness of `pair`, while another transaction is re-dating `b`, which proves it: recomputed too
        let mut other = pool.begin().await?;
        sqlx::query("SELECT 1 FROM documents WHERE id = $1 FOR UPDATE")
            .bind(b)
            .execute(&mut *other)
            .await?;
        utopia_store::documents::set_content_date(&pool, later, day(2023, 1, 1)).await?;
        other.rollback().await?;
        let queued = take_queued(&pool, kb).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &queued).await?;
        seen.push((
            "first date, proof being re-dated",
            queued == vec![pair],
            [witness(&pool, pair).await?.0, None],
        ));

        // a first date for a document without one, earlier than a witness it is cited for, and the only date of another
        utopia_store::documents::set_content_date(&pool, undated, day(2018, 1, 1)).await?;
        let queued = take_queued(&pool, kb).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &queued).await?;
        let mut dated = vec![first, lonely];
        dated.sort();
        seen.push((
            "first date",
            queued == dated,
            [
                witness(&pool, first).await?.0,
                witness(&pool, lonely).await?.0,
            ],
        ));
        anyhow::Ok(seen)
    }
    .await;

    tear_down(&pool, org, kb).await?;
    pool.close().await;
    let y = |year| Some(day(year, 1, 1));
    assert_eq!(
        run?,
        vec![
            ("later date", true, [y(2022), y(2021)]),
            (
                "later date: statement without its own date",
                true,
                [y(2021), None]
            ),
            ("earlier date", true, [y(2020), y(2021)]),
            (
                "earlier date: statement without its own date",
                true,
                [y(2021), None]
            ),
            ("same date", true, [None, None]),
            ("proof being re-dated", true, [y(2022), y(2019)]),
            ("older witness", true, [y(2019), y(2021)]),
            (
                "proof re-dated meanwhile",
                true,
                [Some(day(2018, 6, 1)), None]
            ),
            ("first date, proof being re-dated", true, [y(2022), None]),
            ("first date", true, [y(2018), y(2018)]),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_tied_witness_has_the_name_the_recompute_picks() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let name = format!("{ORG}-tie");
    let (org, kb, [watch, market, _]) = world(&pool, &name).await?;

    let run = async {
        let mut seen = Vec::new();
        for order in [
            "first chunk dated first",
            "first chunk dated last",
            "only the last chunk attests",
        ] {
            let (_one, one_chunk) = document(&pool, kb, Some(day(2021, 1, 1))).await?;
            let (_two, two_chunk) = document(&pool, kb, Some(day(2021, 1, 1))).await?;
            let (statement, _) = graph::insert_open_statement(
                &pool,
                kb,
                watch,
                &format!("sold in ({order})"),
                FactObject::Entity(market),
                None,
                0.9,
            )
            .await?;
            let mut steps = vec![(one_chunk, "chapter one"), (two_chunk, "chapter two")];
            if order == "first chunk dated last" {
                steps.reverse();
            }
            for (chunk, _) in &steps {
                graph::add_evidence(&pool, statement, *chunk, Some("sold in"), None).await?;
            }
            // as a dating pass does: record the section's date on the row, then attest. In the last order both rows record their date, but only
            // the later chunk's pass attests (the other was cut short)
            for (i, (chunk, by)) in steps.into_iter().enumerate() {
                graph::witness_evidence(&pool, statement, chunk, Some((day(2021, 6, 1), by)))
                    .await?;
                if order != "only the last chunk attests" || i == 1 {
                    graph::attest_statement(&pool, statement, day(2021, 6, 1), by).await?;
                }
            }
            let attested = witness(&pool, statement).await?;
            utopia_store::documents::reattest_facts(&pool, kb, &[statement]).await?;
            seen.push((order, attested.1, witness(&pool, statement).await?.1));
        }
        anyhow::Ok(seen)
    }
    .await;

    tear_down(&pool, org, kb).await?;
    pool.close().await;
    let one = Some("chapter one".to_string());
    assert_eq!(
        run?,
        vec![
            ("first chunk dated first", one.clone(), one.clone()),
            ("first chunk dated last", one.clone(), one.clone()),
            // the pass that attests an earlier date names it; the recompute settles it
            (
                "only the last chunk attests",
                Some("chapter two".to_string()),
                one.clone()
            ),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_source_item_with_new_content_and_date_queues_what_it_moves() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let name = format!("{ORG}-source");
    let (org, kb, names) = world(&pool, &name).await?;

    let run = async {
        let source = Uuid::now_v7();
        sqlx::query("INSERT INTO sources (id, kb_id, kind, name) VALUES ($1, $2, 'folder', 'f')")
            .bind(source)
            .bind(kb)
            .execute(&pool)
            .await?;
        let (item, item_chunk) = document(&pool, kb, Some(day(2021, 1, 1))).await?;
        sqlx::query("UPDATE documents SET source_id = $2, external_key = 'item-1' WHERE id = $1")
            .bind(item)
            .bind(source)
            .execute(&pool)
            .await?;
        let (_b, b_chunk) = document(&pool, kb, Some(day(2022, 1, 1))).await?;
        let row = written(&pool, kb, names, &[item_chunk, b_chunk]).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &[row]).await?;
        take_queued(&pool, kb).await?;

        let mut tx = pool.begin().await?;
        utopia_store::documents::upsert_source_document_tx(
            &mut tx,
            kb,
            source,
            "item-1",
            "item-1.md",
            "text/markdown",
            1,
            "item-new-bytes",
            Some(day(2023, 1, 1)),
        )
        .await?;
        tx.commit().await?;
        let queued = take_queued(&pool, kb).await?;
        utopia_store::documents::reattest_facts(&pool, kb, &queued).await?;
        anyhow::Ok((queued == vec![row], witness(&pool, row).await?.0))
    }
    .await;

    tear_down(&pool, org, kb).await?;
    pool.close().await;
    assert_eq!(run?, (true, Some(day(2022, 1, 1))));
    Ok(())
}
