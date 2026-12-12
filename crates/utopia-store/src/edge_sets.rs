//! A source writes machine-made edges as typed facts, one whole set per request (RC-055).
//!
//! An edge is `subject predicate object`, with optional line ranges at each end. It is machine-made and
//! exact, so it becomes a typed fact directly: no document, chunk, extraction, alignment or recompute, and
//! **no job after a write**. What holds the fact live is its row in `edge_set_members` (9029); a set is
//! replaced as a whole, and a fact that left its last set is retracted unless something else holds it.
//!
//! The order of a write:
//!
//! 1. the door ([`validate`]), the relation rule ([`check_relation_rule`]), the kind words and each
//!    relation's domain and range, all before anything is written, so a refused request leaves nothing behind;
//! 2. the names, **before** the replacing transaction: one query for the names the base holds, then
//!    [`crate::resolution::create_entity`] for each missing one (its own short transaction, its own
//!    advisory lock per name);
//! 3. one transaction under a lock per (source, set) that replaces the set.
//!
//! The other engines find facts by subject, relation and object and do not know the member table. Three
//! of them ask [`HELD_BY_A_SET`] before they void or rewrite a row: the recompute's retire step
//! (`materialize.rs`), document deletion (`documents.rs`) and a person's interval correction
//! (`temporal::correct_interval`).

use std::collections::{BTreeSet, HashMap, HashSet};

use sqlx::{PgPool, Postgres, Transaction};
use utopia_core::models::Source;
use utopia_core::{AppError, AppResult};
use uuid::Uuid;

/// At most this many edges in one set. A caller with more splits its data into more set keys.
pub const MAX_EDGES: usize = 2_000;
/// At most this many bytes in one request body.
pub const MAX_BYTES: usize = 256 * 1024;
/// A set key is a short name of the set (for coverage: test file plus covered file), not a payload.
pub const MAX_SET_KEY_BYTES: usize = 1_024;
/// A revision names the set's content (the caller's hash).
pub const MAX_REVISION_BYTES: usize = 256;
/// An entity name. Longer than any path or symbol name seen; it only keeps a name from being a payload.
pub const MAX_NAME_BYTES: usize = 2_048;
/// A caller's reference on one end of an edge: kept and returned, never read (RC-055 amendment).
pub const MAX_REF_BYTES: usize = 512;
/// The last line a range may name: `int4range` stores the end as `end + 1`.
pub const MAX_LINE: i32 = i32::MAX - 1;
/// At most this many edges on one page of the read by name.
pub const READ_PAGE: i64 = 1_000;

/// `{fact}` has a member row of some edge set, of any source. `$fact` is the fact id expression.
///
/// The one question the other engines ask. Looked up on `edge_set_members_fact`.
#[macro_export]
macro_rules! held_by_a_set {
    ($fact:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM edge_set_members held WHERE held.fact_id = ",
            $fact,
            ")"
        )
    };
}

/// [`held_by_a_set!`] for the alias `f`, for callers that build their SQL with `format!`.
pub const HELD_BY_A_SET: &str = held_by_a_set!("f.id");

/// One end of an edge as the caller names it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub name: String,
    /// The kind word; it must be bound to a class of the base (`type_bindings`).
    pub kind: String,
}

/// One edge of a set. Lines are `[start, end]`, 1-based and inclusive.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub subject: Node,
    pub predicate: String,
    pub object: Node,
    #[serde(default)]
    pub subject_lines: Option<[i32; 2]>,
    #[serde(default)]
    pub object_lines: Option<[i32; 2]>,
    /// The caller's own reference for the subject end: kept and returned with the edge, never read. Two
    /// edges that differ only here are two edges (RC-055 amendment).
    #[serde(default)]
    pub subject_ref: Option<String>,
    /// The same for the object end.
    #[serde(default)]
    pub object_ref: Option<String>,
}

/// What a write did to the set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The source had no such set.
    Created,
    /// The set was replaced.
    Updated,
    /// The recorded revision is this one and every member row stands on a live fact: nothing was written.
    Unchanged,
    /// The set is gone (a delete, or a write with no edges).
    Deleted,
}

/// The answer of a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Written {
    pub result: Outcome,
    /// Edges the set holds now (distinct by triple and ranges).
    pub edges: usize,
    /// Entities created for names the base did not hold.
    pub names_created: usize,
    /// Typed facts written for triples the base did not hold.
    pub facts_created: usize,
    /// Facts retracted because they left their last set and nothing else holds them.
    pub facts_retracted: usize,
}

fn refuse(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::invalid(code, message)
}

fn check_lines(at: usize, end: &str, lines: Option<[i32; 2]>) -> AppResult<()> {
    let Some([start, last]) = lines else {
        return Ok(());
    };
    if start < 1 || last < start || last > MAX_LINE {
        return Err(refuse(
            "bad_lines",
            format!("edges[{at}].{end}_lines must be [start, end] with 1 <= start <= end"),
        ));
    }
    Ok(())
}

fn check_text(what: String, value: &str, limit: usize) -> AppResult<()> {
    if value.trim().is_empty() {
        return Err(refuse("missing_field", format!("{what} is required")));
    }
    if value.len() > limit {
        return Err(refuse(
            "field_too_long",
            format!("{what} is {} bytes; the limit is {limit}", value.len()),
        ));
    }
    // Postgres text holds no NUL
    if value.contains('\0') {
        return Err(refuse("bad_field", format!("{what} holds a NUL character")));
    }
    Ok(())
}

/// The door: the bounds and the shape of one request, read without the database.
///
/// A set over the bound is refused whole, never cut: nothing is staged, so no half-written set can exist.
pub fn validate(set: &str, revision: &str, edges: &[Edge]) -> AppResult<()> {
    check_text("set".into(), set, MAX_SET_KEY_BYTES)?;
    check_text("revision".into(), revision, MAX_REVISION_BYTES)?;
    if edges.len() > MAX_EDGES {
        return Err(refuse(
            "too_many_edges",
            format!(
                "{} edges in one set; the limit is {MAX_EDGES}. Split the data into more set keys",
                edges.len()
            ),
        ));
    }
    for (at, edge) in edges.iter().enumerate() {
        check_text(
            format!("edges[{at}].predicate"),
            &edge.predicate,
            MAX_NAME_BYTES,
        )?;
        for (end, node) in [("subject", &edge.subject), ("object", &edge.object)] {
            check_text(
                format!("edges[{at}].{end}.name"),
                &node.name,
                MAX_NAME_BYTES,
            )?;
            check_text(
                format!("edges[{at}].{end}.kind"),
                &node.kind,
                MAX_NAME_BYTES,
            )?;
        }
        check_lines(at, "subject", edge.subject_lines)?;
        check_lines(at, "object", edge.object_lines)?;
        for (end, reference) in [("subject", &edge.subject_ref), ("object", &edge.object_ref)] {
            if let Some(reference) = reference {
                check_text(format!("edges[{at}].{end}_ref"), reference, MAX_REF_BYTES)?;
            }
        }
    }
    Ok(())
}

/// **Point for agreement 1 of RC-055, kept in this one function so the rule can change here alone.**
///
/// A set accepts a predicate only when it is a relation declared `eternal` and no bound phrase points at
/// it. `eternal` and undated means no timeline engine ever rewrites the row; no bound phrase means no
/// statement of the base is projected into the same relation, so edges and statements never share a fact.
///
/// Answers the relation id of each key, or the first key that fails, by name.
pub async fn check_relation_rule(
    pool: &PgPool,
    kb_id: Uuid,
    predicates: &BTreeSet<&str>,
) -> AppResult<HashMap<String, Uuid>> {
    let keys: Vec<&str> = predicates.iter().copied().collect();
    let rows: Vec<(String, Uuid, String, String, bool)> = sqlx::query_as(
        "SELECT r.key, r.id, r.kind, r.temporal,
                EXISTS (SELECT 1 FROM phrase_bindings b
                         WHERE b.relation_type_id = r.id AND b.status = 'bound') AS phrase_bound
           FROM relation_types r
          WHERE r.kb_id = $1 AND r.key = ANY($2) AND NOT r.builtin",
    )
    .bind(kb_id)
    .bind(&keys)
    .fetch_all(pool)
    .await?;
    let found: HashMap<&str, &(String, Uuid, String, String, bool)> =
        rows.iter().map(|row| (row.0.as_str(), row)).collect();
    let mut accepted = HashMap::new();
    for key in keys {
        let Some((_, id, kind, temporal, phrase_bound)) = found.get(key) else {
            return Err(refuse(
                "unknown_predicate",
                format!("predicate {key:?} is not a relation of this base"),
            ));
        };
        if kind != "relation" {
            return Err(refuse(
                "predicate_not_a_relation",
                format!("predicate {key:?} is an attribute; an edge joins two entities"),
            ));
        }
        if temporal != "eternal" {
            return Err(refuse(
                "predicate_not_eternal",
                format!("predicate {key:?} is declared {temporal}; an edge set takes only eternal relations"),
            ));
        }
        if *phrase_bound {
            return Err(refuse(
                "predicate_phrase_bound",
                format!(
                    "a phrase is bound to predicate {key:?}, so statements are projected into it; \
                     unbind the phrase before the first edge write"
                ),
            ));
        }
        accepted.insert(key.to_string(), *id);
    }
    Ok(accepted)
}

/// The class each kind word is bound to, or the first word that is bound to none, by name.
///
/// The route is node-agnostic (point for agreement 2 of RC-055): any bound kind word is an end.
async fn classes_of_kinds(
    pool: &PgPool,
    kb_id: Uuid,
    kinds: &BTreeSet<&str>,
) -> AppResult<HashMap<String, Uuid>> {
    let bound = crate::type_bindings::bound_map(pool, kb_id).await?;
    let mut classes = HashMap::new();
    for kind in kinds {
        let Some(class) = bound.get(&crate::type_bindings::normalize(kind)) else {
            return Err(refuse(
                "unknown_kind",
                format!("kind {kind:?} is not bound to a class of this base"),
            ));
        };
        classes.insert((*kind).to_string(), *class);
    }
    Ok(classes)
}

/// The entity of each `(class, name)`: the base's live holder of exactly this name under this class, else a
/// new one. Answers the map and how many were created.
///
/// One query finds the names the base holds (the same match `create_entity` repeats under its lock: exact
/// `canonical_name` or a live `known_as` name fact, which a merge leaves on the survivor, the class, not merged, not a described thing). Each missing name goes through the
/// existing creation path, one short transaction each, outside the transaction that replaces the set.
///
/// The `known_as` half probes `facts_value_text_idx` once per name (`LATERAL ... OFFSET 0`): with `= ANY` over a
/// 2,000-name push the planner read every name fact of the base, 40 s on production's largest base (3.4M), where
/// the probes take 0.2 s.
async fn resolve_names(
    pool: &PgPool,
    kb_id: Uuid,
    wanted: &BTreeSet<(Uuid, String)>,
) -> AppResult<(HashMap<(Uuid, String), Uuid>, usize)> {
    let lowered: Vec<String> = wanted
        .iter()
        .map(|(_, name)| name.to_lowercase())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let rows: Vec<(Uuid, String, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT ON (type_id, name) type_id, name, id FROM (
             SELECT e.type_id, e.canonical_name AS name, e.id, 0 AS by_alias
               FROM entities e
              WHERE e.kb_id = $1 AND lower(e.canonical_name) = ANY($2)
                AND e.merged_into IS NULL AND e.description IS NULL AND e.type_id IS NOT NULL
             UNION ALL
             SELECT e.type_id, v.name, e.id, 1
               FROM unnest($2::text[]) AS wanted(name)
              CROSS JOIN LATERAL (SELECT nf.subject_id, nf.predicate_id, nf.object_value->>'value' AS name FROM facts nf
                                   WHERE nf.kb_id = $1 AND nf.invalidated_at IS NULL AND nf.object_value IS NOT NULL
                                     AND lower(nf.object_value->>'value') = wanted.name
                                  OFFSET 0) v
               JOIN relation_types nr ON nr.id = v.predicate_id
               JOIN entities e ON e.id = v.subject_id
              WHERE nr.kb_id = $1 AND nr.builtin AND nr.key = $3
                AND e.merged_into IS NULL AND e.description IS NULL AND e.type_id IS NOT NULL
           ) holders
          ORDER BY type_id, name, by_alias, id",
    )
    .bind(kb_id)
    .bind(&lowered)
    .bind(crate::names::KNOWN_AS)
    .fetch_all(pool)
    .await?;
    let mut held: HashMap<(Uuid, String), Uuid> = rows
        .into_iter()
        .map(|(class, name, id)| ((class, name), id))
        .filter(|(key, _)| wanted.contains(key))
        .collect();
    let mut created = 0;
    for key in wanted {
        if held.contains_key(key) {
            continue;
        }
        let (id, new) =
            crate::resolution::create_entity(pool, kb_id, Some(key.0), &key.1, None, &[]).await?;
        created += usize::from(new);
        held.insert(key.clone(), id);
    }
    Ok((held, created))
}

/// Marks the pushed names as identity names (0071 decisions 4 and 5, 0129).
///
/// An edge name has no evidence, and the 0129 trigger fires on `fact_evidence`, so it never sees one; left
/// unmarked, a later `embed_names` run would give the name a vector. Only the pushed name's own `known_as`
/// fact is marked, not the entity's other names. A name already marked costs no write.
///
/// The same shared lock as the trigger, and the switch is read under it: a source turning identity names
/// off waits for this to commit, or this reads the new setting and marks nothing.
async fn mark_identity_names(
    pool: &PgPool,
    source: &Source,
    names: &HashMap<(Uuid, String), Uuid>,
) -> AppResult<()> {
    let (entities, spellings): (Vec<Uuid>, Vec<String>) = names
        .iter()
        .map(|((_, name), id)| (*id, name.to_lowercase()))
        .unzip();
    let mut tx = pool.begin().await?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(hashtextextended('identity_names:' || $1::text, 0))",
    )
    .bind(source.id)
    .execute(&mut *tx)
    .await?;
    let marked: Vec<(Uuid,)> = sqlx::query_as(
        "INSERT INTO identity_names (fact_id)
         SELECT f.id
           FROM unnest($3::uuid[], $4::text[]) AS pushed(entity_id, name)
           JOIN facts f ON f.kb_id = $1 AND f.subject_id = pushed.entity_id
          WHERE f.invalidated_at IS NULL AND f.object_value IS NOT NULL
            AND f.predicate_id = (SELECT nr.id FROM relation_types nr
                                   WHERE nr.kb_id = $1 AND nr.builtin AND nr.key = $5)
            AND lower(f.object_value->>'value') = pushed.name
            AND EXISTS (SELECT 1 FROM sources s
                         WHERE s.id = $2 AND s.kind = 'statements' AND s.config->>'names' = 'identity')
         ON CONFLICT DO NOTHING
         RETURNING fact_id",
    )
    .bind(source.kb_id)
    .bind(source.id)
    .bind(&entities)
    .bind(&spellings)
    .bind(crate::names::KNOWN_AS)
    .fetch_all(&mut *tx)
    .await?;
    if !marked.is_empty() {
        // A vector that prose wrote first goes, as when an identity document is extracted (0071 decision 5)
        let marked: Vec<Uuid> = marked.into_iter().map(|(id,)| id).collect();
        sqlx::query("DELETE FROM name_vectors v WHERE v.fact_id = ANY($1)")
            .bind(&marked)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// A predicate key with the kind words of its two ends, as the request names them.
type SignatureWords<'a> = (&'a str, &'a str, &'a str);

/// An edge's ends must fit the relation's declared domain and range, as the reasoning run reads them
/// (`reasoning::signature_breaks`): a relation that declares a domain takes a subject of one of those
/// classes or of a subclass, and the same for the range and the object. A relation that declares none takes
/// any class. Without this check the facts would be written and then reported as signature violations.
///
/// `signatures` is `(predicate key, subject kind word, object kind word)` with the ids each resolved to.
async fn check_signatures(
    pool: &PgPool,
    kb_id: Uuid,
    signatures: &[(SignatureWords<'_>, (Uuid, Uuid, Uuid))],
) -> AppResult<()> {
    let ids: Vec<(Uuid, Uuid, Uuid)> = signatures.iter().map(|(_, ids)| *ids).collect();
    let (relations, subjects, objects) = columns(&ids);
    let breaks: Vec<(i64, bool, bool)> = sqlx::query_as(
        "WITH RECURSIVE anc(type_id, anc_id) AS (
             SELECT id, id FROM entity_types WHERE kb_id = $1
             UNION
             SELECT a.type_id, p.parent_id
               FROM anc a JOIN entity_type_parents p ON p.child_id = a.anc_id
         )
         SELECT t.n,
                EXISTS (SELECT 1 FROM relation_type_domains d WHERE d.relation_type_id = t.r)
                  AND NOT EXISTS (SELECT 1 FROM relation_type_domains d
                                    JOIN anc a ON a.anc_id = d.entity_type_id
                                   WHERE d.relation_type_id = t.r AND a.type_id = t.s),
                EXISTS (SELECT 1 FROM relation_type_ranges g WHERE g.relation_type_id = t.r)
                  AND NOT EXISTS (SELECT 1 FROM relation_type_ranges g
                                    JOIN anc a ON a.anc_id = g.entity_type_id
                                   WHERE g.relation_type_id = t.r AND a.type_id = t.o)
           FROM unnest($2::uuid[], $3::uuid[], $4::uuid[]) WITH ORDINALITY AS t(r, s, o, n)
          ORDER BY t.n",
    )
    .bind(kb_id)
    .bind(&relations)
    .bind(&subjects)
    .bind(&objects)
    .fetch_all(pool)
    .await?;
    for (n, outside_domain, outside_range) in breaks {
        let (predicate, subject, object) = signatures[n as usize - 1].0;
        if outside_domain {
            return Err(refuse(
                "outside_domain",
                format!("kind {subject:?} is outside the domain of predicate {predicate:?}"),
            ));
        }
        if outside_range {
            return Err(refuse(
                "outside_range",
                format!("kind {object:?} is outside the range of predicate {predicate:?}"),
            ));
        }
    }
    Ok(())
}

/// One member row to write: the triple, the ranges and the caller's references at each end.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Member {
    triple: (Uuid, Uuid, Uuid),
    subject_lines: Option<[i32; 2]>,
    object_lines: Option<[i32; 2]>,
    subject_ref: Option<String>,
    object_ref: Option<String>,
}

/// The lock a machine's binding of a phrase to a relation takes, exclusive, to the end of the transaction
/// (RC-063). A write of the relation's sets takes it shared ([`lock_relation_shared`]): writes of different sets do
/// not wait for each other, and a binding and a first set do; whichever comes second sees what the first committed.
pub async fn lock_relation(
    connection: &mut sqlx::PgConnection,
    kb_id: Uuid,
    relation_type_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtext('edge-relation:' || $1::text), hashtext($2::text))",
    )
    .bind(kb_id)
    .bind(relation_type_id)
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// [`lock_relation`], shared: what a set write takes.
async fn lock_relation_shared(
    connection: &mut sqlx::PgConnection,
    kb_id: Uuid,
    relation_type_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(hashtext('edge-relation:' || $1::text), hashtext($2::text))",
    )
    .bind(kb_id)
    .bind(relation_type_id)
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// Two writers of one set queue: without this lock two pushes of one set can leave doubled member rows.
async fn lock_set(tx: &mut Transaction<'_, Postgres>, source_id: Uuid, set: &str) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('edge-set:' || $1::text), hashtext($2))")
        .bind(source_id)
        .bind(set)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The live typed fact of each triple that no statement made: `from_statement_id IS NULL` and not
/// `implied`. A row a statement made is never adopted: the recompute's retire step would void it when its
/// statement goes, while the set still holds it.
async fn edge_facts(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    triples: &[(Uuid, Uuid, Uuid)],
) -> AppResult<HashMap<(Uuid, Uuid, Uuid), Uuid>> {
    if triples.is_empty() {
        return Ok(HashMap::new());
    }
    let (subjects, predicates, objects) = columns(triples);
    let rows: Vec<(Uuid, Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT ON (t.s, t.p, t.o) t.s, t.p, t.o, f.id
           FROM unnest($2::uuid[], $3::uuid[], $4::uuid[]) AS t(s, p, o)
           JOIN facts f ON f.kb_id = $1 AND f.subject_id = t.s
                       AND f.predicate_id = t.p AND f.object_id = t.o
          WHERE f.invalidated_at IS NULL AND f.layer = 'typed'
            AND f.from_statement_id IS NULL AND NOT f.implied
          ORDER BY t.s, t.p, t.o, f.id",
    )
    .bind(kb_id)
    .bind(&subjects)
    .bind(&predicates)
    .bind(&objects)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(s, p, o, id)| ((s, p, o), id))
        .collect())
}

fn columns(triples: &[(Uuid, Uuid, Uuid)]) -> (Vec<Uuid>, Vec<Uuid>, Vec<Uuid>) {
    (
        triples.iter().map(|t| t.0).collect(),
        triples.iter().map(|t| t.1).collect(),
        triples.iter().map(|t| t.2).collect(),
    )
}

/// Locks these fact rows in id order and answers the ones still live.
///
/// Another set of another source may hold or drop the same fact at the same moment under its own set lock.
/// Whoever keeps a fact and whoever might retract it both take the row here first, in one order, so the
/// retraction below reads the other writer's committed member rows and a fact voided meanwhile is not kept.
async fn lock_live_facts(
    tx: &mut Transaction<'_, Postgres>,
    facts: &BTreeSet<Uuid>,
) -> AppResult<HashSet<Uuid>> {
    if facts.is_empty() {
        return Ok(HashSet::new());
    }
    let ids: Vec<Uuid> = facts.iter().copied().collect();
    let live: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT f.id FROM facts f
          WHERE f.id = ANY($1) AND f.invalidated_at IS NULL
          ORDER BY f.id FOR UPDATE",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    Ok(live.into_iter().map(|(id,)| id).collect())
}

/// The retraction rule: a fact is voided only when no member row of any set holds it and it has no
/// evidence, no statement behind it (`typed_fact_sources`) and no rule behind it (`implied_fact_sources`).
/// Answers how many were voided. The caller holds the rows ([`lock_live_facts`]).
async fn retract_unheld(tx: &mut Transaction<'_, Postgres>, facts: &[Uuid]) -> AppResult<usize> {
    if facts.is_empty() {
        return Ok(0);
    }
    let voided = sqlx::query(concat!(
        "UPDATE facts f SET invalidated_at = now()
          WHERE f.id = ANY($1) AND f.invalidated_at IS NULL
            AND NOT ",
        held_by_a_set!("f.id"),
        " AND NOT EXISTS (SELECT 1 FROM fact_evidence fe WHERE fe.fact_id = f.id)
            AND NOT EXISTS (SELECT 1 FROM typed_fact_sources ts WHERE ts.fact_id = f.id)
            AND NOT EXISTS (SELECT 1 FROM implied_fact_sources fs WHERE fs.fact_id = f.id)"
    ))
    .bind(facts)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(voided as usize)
}

/// Writes typed facts for triples the base holds no edge fact of, and answers their ids.
///
/// `layer = 'typed'`, `confidence = 1`, no dates: the relation is `eternal`. Two sets may bring the same new
/// triple at once, each under its own set lock, so the writers of one relation in one base queue here, and
/// the lookup is repeated under that lock. A write that brings no new triple never waits here.
async fn write_missing_facts(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    missing: &[(Uuid, Uuid, Uuid)],
) -> AppResult<(HashMap<(Uuid, Uuid, Uuid), Uuid>, usize)> {
    if missing.is_empty() {
        return Ok((HashMap::new(), 0));
    }
    let predicates: BTreeSet<Uuid> = missing.iter().map(|t| t.1).collect();
    for predicate in &predicates {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtext('edge-facts:' || $1::text), hashtext($2::text))",
        )
        .bind(kb_id)
        .bind(predicate)
        .execute(&mut **tx)
        .await?;
    }
    let mut facts = edge_facts(tx, kb_id, missing).await?;
    let new: Vec<(Uuid, Uuid, Uuid)> = missing
        .iter()
        .copied()
        .filter(|t| !facts.contains_key(t))
        .collect();
    if new.is_empty() {
        return Ok((facts, 0));
    }
    let ids: Vec<Uuid> = new.iter().map(|_| Uuid::now_v7()).collect();
    let (subjects, predicates, objects) = columns(&new);
    sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_id, layer, confidence)
         SELECT t.id, $1, t.s, t.p, t.o, 'typed', 1.0
           FROM unnest($2::uuid[], $3::uuid[], $4::uuid[], $5::uuid[]) AS t(id, s, p, o)",
    )
    .bind(kb_id)
    .bind(&ids)
    .bind(&subjects)
    .bind(&predicates)
    .bind(&objects)
    .execute(&mut **tx)
    .await?;
    let created = new.len();
    facts.extend(new.into_iter().zip(ids));
    Ok((facts, created))
}

/// Replaces one whole set of the source (RC-055). `edges` empty is the delete.
///
/// The source must be a `statements` source whose names are identities; the route answers `404` for any
/// other before it calls this. No job is queued: the facts are live when this returns.
///
/// **The revision is equality, not order.** A request that lands late overwrites a newer set with an older
/// one; the caller serializes its writes of one set.
pub async fn write(
    pool: &PgPool,
    source: &Source,
    set: &str,
    revision: &str,
    edges: &[Edge],
) -> AppResult<Written> {
    if edges.is_empty() {
        check_text("set".into(), set, MAX_SET_KEY_BYTES)?;
        return delete(pool, source.id, set).await;
    }
    validate(set, revision, edges)?;
    let kb_id = source.kb_id;

    // 1. The rules, before anything is written
    let predicates: BTreeSet<&str> = edges.iter().map(|e| e.predicate.as_str()).collect();
    let relations = check_relation_rule(pool, kb_id, &predicates).await?;
    let kinds: BTreeSet<&str> = edges
        .iter()
        .flat_map(|e| [e.subject.kind.as_str(), e.object.kind.as_str()])
        .collect();
    let classes = classes_of_kinds(pool, kb_id, &kinds).await?;
    let signatures: Vec<_> = edges
        .iter()
        .map(|e| {
            let (predicate, subject, object) = (
                e.predicate.as_str(),
                e.subject.kind.as_str(),
                e.object.kind.as_str(),
            );
            (
                (predicate, subject, object),
                (relations[predicate], classes[subject], classes[object]),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>()
        .into_iter()
        .collect();
    check_signatures(pool, kb_id, &signatures).await?;

    // 2. The names, outside the replacing transaction. Spelled as every other writer spells a name
    let node_key = |node: &Node| {
        (
            classes[node.kind.as_str()],
            crate::resolution::normalize_name(&node.name),
        )
    };
    let wanted: BTreeSet<(Uuid, String)> = edges
        .iter()
        .flat_map(|e| [node_key(&e.subject), node_key(&e.object)])
        .collect();
    let (entities, names_created) = resolve_names(pool, kb_id, &wanted).await?;
    mark_identity_names(pool, source, &entities).await?;

    // One member row per distinct edge: the same triple at the same lines with the same references is the same edge
    let members: BTreeSet<Member> = edges
        .iter()
        .map(|e| Member {
            triple: (
                entities[&node_key(&e.subject)],
                relations[e.predicate.as_str()],
                entities[&node_key(&e.object)],
            ),
            subject_lines: e.subject_lines,
            object_lines: e.object_lines,
            subject_ref: e.subject_ref.clone(),
            object_ref: e.object_ref.clone(),
        })
        .collect();
    let edge_count = members.len();
    let triples: Vec<(Uuid, Uuid, Uuid)> = members
        .iter()
        .map(|m| m.triple)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    // 3. One bounded transaction replaces the set
    let mut tx = pool.begin().await?;
    lock_set(&mut tx, source.id, set).await?;
    // The relation rule again, under each relation's lock (shared): a phrase a machine bound while this request was
    // on its way is seen here, and one it is about to bind waits for this commit and then sees the set (RC-063). A
    // write refused here has already resolved its names: the entities it created stay, and its next write uses them
    // (the door's refusals come before any name, as RC-055 says)
    let mut relation_ids: Vec<Uuid> = relations.values().copied().collect();
    relation_ids.sort();
    relation_ids.dedup();
    for relation in &relation_ids {
        lock_relation_shared(&mut tx, kb_id, *relation).await?;
    }
    let bound: Option<String> = sqlx::query_scalar(
        "SELECT r.key FROM relation_types r
          WHERE r.id = ANY($1)
            AND EXISTS (SELECT 1 FROM phrase_bindings b
                         WHERE b.relation_type_id = r.id AND b.status = 'bound')
          ORDER BY r.key LIMIT 1",
    )
    .bind(&relation_ids)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(key) = bound {
        return Err(refuse(
            "predicate_phrase_bound",
            format!("a phrase is bound to {key}; its edges and its statements would share facts"),
        ));
    }
    let recorded: Option<(String, i32)> = sqlx::query_as(
        "SELECT revision, edge_count FROM edge_sets WHERE source_id = $1 AND set_key = $2",
    )
    .bind(source.id)
    .bind(set)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((recorded_revision, recorded_count)) = &recorded {
        if recorded_revision == revision && *recorded_count as usize == edge_count {
            // A set damaged from outside (a fact voided by another engine) is written again
            let live: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM edge_set_members m JOIN facts f ON f.id = m.fact_id
                  WHERE m.source_id = $1 AND m.set_key = $2 AND f.invalidated_at IS NULL",
            )
            .bind(source.id)
            .bind(set)
            .fetch_one(&mut *tx)
            .await?;
            if live == i64::from(*recorded_count) {
                tx.commit().await?;
                return Ok(Written {
                    result: Outcome::Unchanged,
                    edges: edge_count,
                    names_created,
                    facts_created: 0,
                    facts_retracted: 0,
                });
            }
        }
    }

    let before = member_facts(&mut tx, source.id, set).await?;
    let found = edge_facts(&mut tx, kb_id, &triples).await?;
    // Every fact this write keeps or may retract is taken in one order; one voided meanwhile is not kept
    let touched: BTreeSet<Uuid> = found.values().chain(before.iter()).copied().collect();
    let live = lock_live_facts(&mut tx, &touched).await?;
    let mut facts: HashMap<(Uuid, Uuid, Uuid), Uuid> = found
        .into_iter()
        .filter(|(_, id)| live.contains(id))
        .collect();
    let missing: Vec<(Uuid, Uuid, Uuid)> = triples
        .iter()
        .copied()
        .filter(|t| !facts.contains_key(t))
        .collect();
    let (written, facts_created) = write_missing_facts(&mut tx, kb_id, &missing).await?;
    facts.extend(written);

    sqlx::query(
        "INSERT INTO edge_sets (source_id, set_key, revision, edge_count)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (source_id, set_key) DO UPDATE
            SET revision = EXCLUDED.revision, edge_count = EXCLUDED.edge_count, written_at = now()",
    )
    .bind(source.id)
    .bind(set)
    .bind(revision)
    .bind(edge_count as i32)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM edge_set_members WHERE source_id = $1 AND set_key = $2")
        .bind(source.id)
        .bind(set)
        .execute(&mut *tx)
        .await?;
    let fact_ids: Vec<Uuid> = members.iter().map(|m| facts[&m.triple]).collect();
    let line = |pick: fn(&Member) -> Option<[i32; 2]>, at: usize| -> Vec<Option<i32>> {
        members.iter().map(|m| pick(m).map(|l| l[at])).collect()
    };
    let reference = |pick: fn(&Member) -> &Option<String>| -> Vec<Option<String>> {
        members.iter().map(|m| pick(m).clone()).collect()
    };
    sqlx::query(
        "INSERT INTO edge_set_members (source_id, set_key, fact_id, subject_lines, object_lines,
                                       subject_ref, object_ref)
         SELECT $1, $2, t.fact_id, int4range(t.s_from, t.s_to, '[]'), int4range(t.o_from, t.o_to, '[]'),
                t.s_ref, t.o_ref
           FROM unnest($3::uuid[], $4::int4[], $5::int4[], $6::int4[], $7::int4[], $8::text[], $9::text[])
                AS t(fact_id, s_from, s_to, o_from, o_to, s_ref, o_ref)",
    )
    .bind(source.id)
    .bind(set)
    .bind(&fact_ids)
    .bind(line(|m| m.subject_lines, 0))
    .bind(line(|m| m.subject_lines, 1))
    .bind(line(|m| m.object_lines, 0))
    .bind(line(|m| m.object_lines, 1))
    .bind(reference(|m| &m.subject_ref))
    .bind(reference(|m| &m.object_ref))
    .execute(&mut *tx)
    .await?;

    let kept: HashSet<Uuid> = fact_ids.into_iter().collect();
    let left: Vec<Uuid> = before.into_iter().filter(|id| !kept.contains(id)).collect();
    let facts_retracted = retract_unheld(&mut tx, &left).await?;
    tx.commit().await?;
    Ok(Written {
        result: if recorded.is_some() {
            Outcome::Updated
        } else {
            Outcome::Created
        },
        edges: edge_count,
        names_created,
        facts_created,
        facts_retracted,
    })
}

/// The distinct facts the set's member rows stand on.
async fn member_facts(
    tx: &mut Transaction<'_, Postgres>,
    source_id: Uuid,
    set: &str,
) -> AppResult<Vec<Uuid>> {
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT DISTINCT fact_id FROM edge_set_members WHERE source_id = $1 AND set_key = $2",
    )
    .bind(source_id)
    .bind(set)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// Deletes one set of the source: the same as writing it with no edges. A set the source does not hold is
/// `unchanged`.
pub async fn delete(pool: &PgPool, source_id: Uuid, set: &str) -> AppResult<Written> {
    let mut tx = pool.begin().await?;
    lock_set(&mut tx, source_id, set).await?;
    let before = member_facts(&mut tx, source_id, set).await?;
    lock_live_facts(&mut tx, &before.iter().copied().collect()).await?;
    // The member rows go with their set (9029)
    let gone = sqlx::query("DELETE FROM edge_sets WHERE source_id = $1 AND set_key = $2")
        .bind(source_id)
        .bind(set)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    let facts_retracted = retract_unheld(&mut tx, &before).await?;
    tx.commit().await?;
    Ok(Written {
        result: if gone == 0 {
            Outcome::Unchanged
        } else {
            Outcome::Deleted
        },
        edges: 0,
        names_created: 0,
        facts_created: 0,
        facts_retracted,
    })
}

/// Before a source is deleted: every set of it goes and the retraction rule runs, in the transaction that
/// deletes the source. Left to the cascade alone, the member rows would go and the facts would stay live
/// with no owner. Answers how many facts were retracted.
pub async fn retract_source(
    tx: &mut Transaction<'_, Postgres>,
    source_id: Uuid,
) -> AppResult<usize> {
    // Writers of this source's sets take their set lock first; this takes the rows, so it waits for them
    let before: Vec<(Uuid,)> =
        sqlx::query_as("SELECT DISTINCT fact_id FROM edge_set_members WHERE source_id = $1")
            .bind(source_id)
            .fetch_all(&mut **tx)
            .await?;
    if before.is_empty() {
        return Ok(0);
    }
    let before: Vec<Uuid> = before.into_iter().map(|(id,)| id).collect();
    lock_live_facts(tx, &before.iter().copied().collect()).await?;
    sqlx::query("DELETE FROM edge_sets WHERE source_id = $1")
        .bind(source_id)
        .execute(&mut **tx)
        .await?;
    retract_unheld(tx, &before).await
}

/// One end of an edge as the read answers it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ReadNode {
    pub id: Uuid,
    pub name: String,
    /// The key of the entity's class. Not the kind word that was pushed: several words may be bound to one class.
    pub kind: Option<String>,
}

/// One edge as the read answers it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ReadEdge {
    pub set: String,
    pub subject: ReadNode,
    pub predicate: String,
    pub object: ReadNode,
    pub subject_lines: Option<[i32; 2]>,
    pub object_lines: Option<[i32; 2]>,
    /// The caller's references as written; absent when the write gave none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object_ref: Option<String>,
}

/// One page of the read by name.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct EdgePage {
    pub edges: Vec<ReadEdge>,
    /// Pass as `after` for the next page; absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ReadRow {
    member_id: i64,
    set_key: String,
    predicate: String,
    subject_id: Uuid,
    subject_name: String,
    subject_kind: Option<String>,
    object_id: Uuid,
    object_name: String,
    object_kind: Option<String>,
    s_from: Option<i32>,
    s_to: Option<i32>,
    o_from: Option<i32>,
    o_to: Option<i32>,
    subject_ref: Option<String>,
    object_ref: Option<String>,
}

/// Every live edge of the source that touches the entity named `name` at either end (RC-055): "all links of
/// this file" in one call, and how a caller finds the sets to rewrite when a file changes.
///
/// The name is matched as the write matches it: exactly, after the same normalization, among live entities
/// of any class. Pages of at most [`READ_PAGE`] in the order the member rows were written; a set replaced
/// between two pages may show an edge twice or not at all, so a caller that needs one consistent view reads
/// again from the start.
pub async fn read_by_name(
    pool: &PgPool,
    kb_id: Uuid,
    source_id: Uuid,
    name: &str,
    after: Option<i64>,
    limit: i64,
) -> AppResult<EdgePage> {
    let name = crate::resolution::normalize_name(name);
    if name.is_empty() || name.contains('\0') {
        return Ok(EdgePage {
            edges: Vec::new(),
            next: None,
        });
    }
    let limit = limit.clamp(1, READ_PAGE);
    let rows: Vec<ReadRow> = sqlx::query_as(
        "WITH named AS MATERIALIZED (
                SELECT e.id FROM entities e
                 WHERE e.kb_id = $1 AND lower(e.canonical_name) = lower($3)
                   AND e.canonical_name = $3 AND e.merged_into IS NULL),
              touching AS MATERIALIZED (
                SELECT f.id, f.subject_id, f.predicate_id, f.object_id FROM facts f
                 WHERE f.kb_id = $1 AND f.invalidated_at IS NULL
                   AND f.subject_id IN (SELECT id FROM named)
                 UNION
                SELECT f.id, f.subject_id, f.predicate_id, f.object_id FROM facts f
                 WHERE f.kb_id = $1 AND f.invalidated_at IS NULL
                   AND f.object_id IN (SELECT id FROM named))
         SELECT m.id AS member_id, m.set_key, r.key AS predicate,
                se.id AS subject_id, se.canonical_name AS subject_name, st.key AS subject_kind,
                oe.id AS object_id, oe.canonical_name AS object_name, ot.key AS object_kind,
                lower(m.subject_lines) AS s_from, upper(m.subject_lines) - 1 AS s_to,
                lower(m.object_lines) AS o_from, upper(m.object_lines) - 1 AS o_to,
                m.subject_ref, m.object_ref
           FROM touching t
           JOIN edge_set_members m ON m.fact_id = t.id AND m.source_id = $2
           JOIN relation_types r ON r.id = t.predicate_id
           JOIN entities se ON se.id = t.subject_id
           JOIN entities oe ON oe.id = t.object_id
           LEFT JOIN entity_types st ON st.id = se.type_id
           LEFT JOIN entity_types ot ON ot.id = oe.type_id
          WHERE m.id > $4
          ORDER BY m.id
          LIMIT $5",
    )
    .bind(kb_id)
    .bind(source_id)
    .bind(&name)
    .bind(after.unwrap_or(0))
    .bind(limit + 1)
    .fetch_all(pool)
    .await?;
    let more = rows.len() as i64 > limit;
    let mut edges = Vec::with_capacity(rows.len().min(limit as usize));
    let mut last = None;
    for row in rows.into_iter().take(limit as usize) {
        last = Some(row.member_id);
        edges.push(ReadEdge {
            set: row.set_key,
            subject: ReadNode {
                id: row.subject_id,
                name: row.subject_name,
                kind: row.subject_kind,
            },
            predicate: row.predicate,
            object: ReadNode {
                id: row.object_id,
                name: row.object_name,
                kind: row.object_kind,
            },
            subject_lines: row.s_from.zip(row.s_to).map(|(a, b)| [a, b]),
            object_lines: row.o_from.zip(row.o_to).map(|(a, b)| [a, b]),
            subject_ref: row.subject_ref,
            object_ref: row.object_ref,
        });
    }
    Ok(EdgePage {
        edges,
        next: last.filter(|_| more).map(|id| id.to_string()),
    })
}

/// A person's edit that mints a new fact id (an interval correction) is refused on a fact a set holds: the
/// member rows would stay on the dead id.
pub async fn refuse_if_held(pool: &PgPool, fact_id: Uuid) -> AppResult<()> {
    let held: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM edge_set_members held WHERE held.fact_id = $1)",
    )
    .bind(fact_id)
    .fetch_one(pool)
    .await?;
    if held {
        return Err(AppError::invalid(
            "edge_fact",
            "This fact is written by a source as an edge; it has no interval to correct",
        ));
    }
    Ok(())
}
