//! RC-058: a recompute cleans up sources and syncs witnesses only for what its base's marks reach, and the nightly full
//! recompute covers the whole base.
//!
//! One base, one binding "is based in" (person → town) to `based_in`, and a statement per case. A first run of the base
//! is full and records it. Then each kind of change is made outside a recompute and a marked run must follow it: a
//! statement voided, a statement's witness moved, an entity's class changed, the binding gone, a mood added. A change
//! no mark records (a typed row's witness set by hand) is left by a marked run and put right by the full run.
//!
//! Skipped rather than failed when there is no `UTOPIA_DATABASE_URL`. Sets up and tears down its own data.

use chrono::{TimeZone, Utc};
use sqlx::PgPool;
use utopia_store::materialize::{
    try_materialize, try_materialize_full, until_next_full_run, FULL_RUN_HOUR_UTC,
};
use uuid::Uuid;

struct Base {
    pool: PgPool,
    org: Uuid,
    kb: Uuid,
    person: Uuid,
    town: Uuid,
    other_class: Uuid,
    based_in: Uuid,
    binding: Uuid,
}

impl Base {
    async fn new(url: &str, name: &str) -> anyhow::Result<Self> {
        let pool = PgPool::connect(url).await?;
        sqlx::query("DELETE FROM organizations WHERE name = $1")
            .bind(name)
            .execute(&pool)
            .await?;
        let [org, ws, kb, person, town, other_class, based_in, binding] =
            std::array::from_fn(|_| Uuid::now_v7());
        sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, $2)")
            .bind(org)
            .bind(name)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, $3)")
            .bind(ws)
            .bind(org)
            .bind(name)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, $3)")
            .bind(kb)
            .bind(ws)
            .bind(name)
            .execute(&pool)
            .await?;
        for (id, key) in [(person, "person"), (town, "town"), (other_class, "thing")] {
            sqlx::query(
                "INSERT INTO entity_types (id, kb_id, key, label, color, shape)
                 VALUES ($1, $2, $3, $3, '#7fd0ff', 'circle')",
            )
            .bind(id)
            .bind(kb)
            .bind(key)
            .execute(&pool)
            .await?;
        }
        sqlx::query(
            "INSERT INTO relation_types (id, kb_id, key, label, temporal)
             VALUES ($1, $2, 'based_in', 'based in', 'state')",
        )
        .bind(based_in)
        .bind(kb)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO phrase_bindings
                 (id, kb_id, phrase, subject_type_id, object_type_id, object_is_value,
                  relation_type_id, direction, status)
             VALUES ($1, $2, 'is based in', $3, $4, false, $5, 'forward', 'bound')",
        )
        .bind(binding)
        .bind(kb)
        .bind(person)
        .bind(town)
        .bind(based_in)
        .execute(&pool)
        .await?;
        Ok(Self {
            pool,
            org,
            kb,
            person,
            town,
            other_class,
            based_in,
            binding,
        })
    }

    async fn entity(&self, class: Uuid, name: &str) -> anyhow::Result<Uuid> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO entities (id, kb_id, type_id, canonical_name) VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(self.kb)
        .bind(class)
        .bind(name)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// A statement "<subject> is based in <town>", witnessed on `day`.
    async fn statement(&self, subject: Uuid, object: Uuid, day: &str) -> anyhow::Result<Uuid> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO facts (id, kb_id, subject_id, object_id, layer, phrase, confidence, attested_from)
             VALUES ($1, $2, $3, $4, 'open', 'is based in', 0.9, $5::date)",
        )
        .bind(id)
        .bind(self.kb)
        .bind(subject)
        .bind(object)
        .bind(day)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// The live typed row that follows `statement`, if any, and its witness.
    async fn row_of(&self, statement: Uuid) -> anyhow::Result<Option<(Uuid, Option<String>)>> {
        Ok(sqlx::query_as(
            "SELECT t.id, t.attested_from::date::text FROM facts t
               JOIN typed_fact_sources ts ON ts.fact_id = t.id
              WHERE ts.statement_id = $1 AND t.invalidated_at IS NULL",
        )
        .bind(statement)
        .fetch_optional(&self.pool)
        .await?)
    }

    async fn is_live(&self, row: Uuid) -> anyhow::Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT invalidated_at IS NULL FROM facts WHERE id = $1")
                .bind(row)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    async fn marks(&self) -> anyhow::Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM typed_recompute_marks WHERE kb_id = $1")
                .bind(self.kb)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    async fn marked_run(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            try_materialize(&self.pool, self.kb).await?.is_some(),
            "the base was busy"
        );
        Ok(())
    }

    async fn full_run(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            try_materialize_full(&self.pool, self.kb).await?.is_some(),
            "the base was busy"
        );
        Ok(())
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
        self.pool.close().await;
        Ok(())
    }
}

#[tokio::test]
async fn a_recompute_follows_each_recorded_change_and_the_full_run_the_rest() -> anyhow::Result<()>
{
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let base = Base::new(&url, "a-recompute-reads-what-changed").await?;
    let result = case(&base).await;
    base.cleanup().await?;
    result
}

async fn case(b: &Base) -> anyhow::Result<()> {
    let port = b.entity(b.town, "Port Ellen").await?;
    let [ada, bea, cid, dan, eve, fay] = [
        b.entity(b.person, "Ada").await?,
        b.entity(b.person, "Bea").await?,
        b.entity(b.person, "Cid").await?,
        b.entity(b.person, "Dan").await?,
        b.entity(b.person, "Eve").await?,
        b.entity(b.person, "Fay").await?,
    ];
    let voided = b.statement(ada, port, "2020-01-01").await?;
    let moved = b.statement(bea, port, "2020-01-01").await?;
    let reclassed = b.statement(cid, port, "2020-01-01").await?;
    let moody = b.statement(dan, port, "2020-01-01").await?;
    let untouched = b.statement(eve, port, "2020-01-01").await?;
    let by_hand = b.statement(fay, port, "2020-01-01").await?;

    // A base's first run is a full one, and later runs read marks
    b.marked_run().await?;
    let recorded: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM typed_recompute_full WHERE kb_id = $1)")
            .bind(b.kb)
            .fetch_one(&b.pool)
            .await?;
    anyhow::ensure!(recorded, "the first run is recorded as full");
    let mut rows = Vec::new();
    for s in [voided, moved, reclassed, moody, untouched, by_hand] {
        let (row, _) = b
            .row_of(s)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no row for {s}"))?;
        rows.push(row);
    }
    let [voided_row, moved_row, reclassed_row, moody_row, untouched_row, by_hand_row] =
        rows.try_into().map_err(|_| anyhow::anyhow!("six rows"))?;
    anyhow::ensure!(b.marks().await? == 0, "the run forgets the marks it read");

    // Changes outside a recompute, each recorded as a mark
    sqlx::query("UPDATE facts SET invalidated_at = now() WHERE id = $1")
        .bind(voided)
        .execute(&b.pool)
        .await?;
    sqlx::query("UPDATE facts SET attested_from = '2018-06-01' WHERE id = $1")
        .bind(moved)
        .execute(&b.pool)
        .await?;
    sqlx::query("UPDATE entities SET type_id = $2 WHERE id = $1")
        .bind(cid)
        .bind(b.other_class)
        .execute(&b.pool)
        .await?;
    let (doc, chunk) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO documents (id, kb_id, filename, sha256) VALUES ($1, $2, 'dan.txt', 'dan.txt')",
    )
    .bind(doc)
    .bind(b.kb)
    .execute(&b.pool)
    .await?;
    sqlx::query("INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ($1, $2, $3, 0, 'Dan may be based in Port Ellen.')")
        .bind(chunk)
        .bind(b.kb)
        .bind(doc)
        .execute(&b.pool)
        .await?;
    sqlx::query("INSERT INTO statement_qualifiers (fact_id, role, value, chunk_id) VALUES ($1, 'mood', '\"possible\"'::jsonb, $2)")
        .bind(moody)
        .bind(chunk)
        .execute(&b.pool)
        .await?;
    // Not recorded: a typed row's witness set by hand moves no mark
    sqlx::query("UPDATE facts SET attested_from = '2001-01-01' WHERE id = $1")
        .bind(by_hand_row)
        .execute(&b.pool)
        .await?;
    anyhow::ensure!(b.marks().await? >= 4, "each change left a mark");

    b.marked_run().await?;
    anyhow::ensure!(
        !b.is_live(voided_row).await?,
        "a voided statement's row is retired"
    );
    let (_, witness) = b
        .row_of(moved)
        .await?
        .ok_or_else(|| anyhow::anyhow!("moved row"))?;
    anyhow::ensure!(
        witness.as_deref() == Some("2018-06-01"),
        "a moved witness reaches its row, got {witness:?}"
    );
    let _ = moved_row;
    anyhow::ensure!(
        !b.is_live(reclassed_row).await?,
        "a row whose subject left the binding's class is retired"
    );
    anyhow::ensure!(
        !b.is_live(moody_row).await?,
        "a row whose statement gained a mood is retired"
    );
    anyhow::ensure!(b.is_live(untouched_row).await?, "an untouched row stays");
    let (_, by_hand_witness) = b
        .row_of(by_hand)
        .await?
        .ok_or_else(|| anyhow::anyhow!("by-hand row"))?;
    anyhow::ensure!(
        by_hand_witness.as_deref() == Some("2001-01-01"),
        "a marked run leaves what no mark reaches, got {by_hand_witness:?}"
    );
    anyhow::ensure!(
        b.marks().await? == 0,
        "the marked run forgets the marks it read"
    );

    // The binding goes: its relation is marked, and the rows of that predicate lose their source
    sqlx::query(
        "UPDATE phrase_bindings SET status = 'none', relation_type_id = NULL, direction = NULL WHERE id = $1",
    )
        .bind(b.binding)
        .execute(&b.pool)
        .await?;
    b.marked_run().await?;
    anyhow::ensure!(
        !b.is_live(untouched_row).await?,
        "a row whose binding went is retired"
    );

    // The full run takes what no mark recorded
    sqlx::query(
        "UPDATE phrase_bindings SET status = 'bound', relation_type_id = $2, direction = 'forward' WHERE id = $1",
    )
    .bind(b.binding)
    .bind(b.based_in)
        .execute(&b.pool)
        .await?;
    b.marked_run().await?;
    sqlx::query("UPDATE facts SET attested_from = '2001-01-01' FROM typed_fact_sources ts
                  WHERE ts.fact_id = facts.id AND ts.statement_id = $1 AND facts.invalidated_at IS NULL")
        .bind(by_hand)
        .execute(&b.pool)
        .await?;
    b.full_run().await?;
    let (_, fixed) = b
        .row_of(by_hand)
        .await?
        .ok_or_else(|| anyhow::anyhow!("by-hand row after the full run"))?;
    anyhow::ensure!(
        fixed.as_deref() == Some("2020-01-01"),
        "the full run puts the unrecorded witness right, got {fixed:?}"
    );
    Ok(())
}

#[test]
fn the_nightly_run_waits_for_the_next_two_o_clock_utc() {
    assert_eq!(FULL_RUN_HOUR_UTC, 2);
    let before = Utc.with_ymd_and_hms(2026, 12, 11, 1, 30, 0).unwrap();
    assert_eq!(until_next_full_run(before).as_secs(), 30 * 60);
    let after = Utc.with_ymd_and_hms(2026, 12, 11, 14, 0, 0).unwrap();
    assert_eq!(until_next_full_run(after).as_secs(), 12 * 3600);
    let at = Utc.with_ymd_and_hms(2026, 12, 11, 2, 0, 0).unwrap();
    assert_eq!(until_next_full_run(at).as_secs(), 24 * 3600);
}

/// Two changes that write no column of the statement's own validity: a merge moves the statement's subject to an
/// entity of another class, and a chunk brought back makes the statement's mood speak again (0070). Both are marked.
#[tokio::test]
async fn a_moved_end_and_a_mood_that_speaks_again_are_followed() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let base = Base::new(&url, "a-recompute-follows-moved-ends-and-moods").await?;
    let result = moved_and_moody(&base).await;
    base.cleanup().await?;
    result
}

async fn moved_and_moody(b: &Base) -> anyhow::Result<()> {
    let port = b.entity(b.town, "Port Ellen").await?;
    let (gus, hal, thing) = (
        b.entity(b.person, "Gus").await?,
        b.entity(b.person, "Hal").await?,
        b.entity(b.other_class, "Gus Ltd").await?,
    );
    let moved = b.statement(gus, port, "2020-01-01").await?;
    let moody = b.statement(hal, port, "2020-01-01").await?;
    // Hal's statement carries a mood on a chunk that is superseded: the mood does not speak, so the statement holds
    let (doc, chunk) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO documents (id, kb_id, filename, sha256) VALUES ($1, $2, 'hal.txt', 'hal.txt')",
    )
    .bind(doc)
    .bind(b.kb)
    .execute(&b.pool)
    .await?;
    sqlx::query(
        "INSERT INTO chunks (id, kb_id, document_id, seq, text, superseded_at)
         VALUES ($1, $2, $3, 0, 'Hal may be based in Port Ellen.', now())",
    )
    .bind(chunk)
    .bind(b.kb)
    .bind(doc)
    .execute(&b.pool)
    .await?;
    sqlx::query(
        "INSERT INTO statement_qualifiers (fact_id, role, value, chunk_id)
         VALUES ($1, 'mood', '\"possible\"'::jsonb, $2)",
    )
    .bind(moody)
    .bind(chunk)
    .execute(&b.pool)
    .await?;
    b.marked_run().await?;
    let (moved_row, _) = b
        .row_of(moved)
        .await?
        .ok_or_else(|| anyhow::anyhow!("Gus's row"))?;
    let (moody_row, _) = b
        .row_of(moody)
        .await?
        .ok_or_else(|| anyhow::anyhow!("Hal's row"))?;
    anyhow::ensure!(b.marks().await? == 0, "the first run forgets its marks");

    // A merge moves the statement's subject to an entity the binding's class does not cover
    sqlx::query("UPDATE facts SET subject_id = $2 WHERE id = $1")
        .bind(moved)
        .bind(thing)
        .execute(&b.pool)
        .await?;
    // The chunk comes back, and the mood on it speaks again
    sqlx::query("UPDATE chunks SET superseded_at = NULL WHERE id = $1")
        .bind(chunk)
        .execute(&b.pool)
        .await?;
    b.marked_run().await?;
    anyhow::ensure!(
        !b.is_live(moved_row).await?,
        "a row whose statement moved to another class is retired"
    );
    anyhow::ensure!(
        !b.is_live(moody_row).await?,
        "a row whose statement's mood speaks again is retired"
    );
    Ok(())
}
