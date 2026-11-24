//! Persisted knowledge: entities, directed relations and source evidence.
//!
//! The model is domain-neutral: kinds are free text, there is no hierarchy,
//! no single parent and no academic or software rule in the schema. The same
//! API stores "Parcial 1 covers Unidad 2" and "MCP server uses SQLite/FTS5".
//!
//! - **Identity.** An entity is identified by its caller-chosen `key`; a
//!   relation by its `(from, kind, to)` triple ([`RelationKey`]). Neither
//!   depends on titles, insertion order or export paths. Evidence ids are
//!   SQLite row ids, kept on every replay of the same batch.
//! - **Evidence.** Each item cites an indexed source at the revision hash it
//!   was resolved against, by PDF page or 1-based line range. Its
//!   [`Basis`] (declared, observed, inferred) is fixed; its [`Review`] is a
//!   separate, explicit human decision.
//! - **Currency.** Derived, never stored: evidence is current while its hash
//!   equals the source's indexed hash. A successful reingest that changes the
//!   hash makes older evidence historical without deleting or re-resolving it.
//!   [`EvidenceView::Current`] hides it; [`EvidenceView::History`] shows it,
//!   flagged. A failed or incomplete scan leaves the hash, and so currency,
//!   untouched.
//! - **Support.** A citation that resolves and a matching hash never verify
//!   anything by themselves: [`Support::verified`] counts only current,
//!   explicitly accepted, non-inferred evidence.
//!
//! [`Store::record_knowledge`] writes a batch in one transaction: any invalid
//! item rejects the whole batch and nothing is written.

use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};

use crate::store::{unix_now, Store};

/// Upper bound on entities + relations + evidence in one batch.
pub const MAX_BATCH_ITEMS: usize = 1000;

/// Longest accepted key or kind, in bytes.
pub const MAX_NAME_BYTES: usize = 256;
/// Longest accepted title, in Unicode scalar values.
pub const MAX_TITLE_CHARS: usize = 1024;

/// Relations with entity `?1` at either end, ordered by `(from, kind, to)` keys.
/// Current graph only (here and below): retired relations (v4) and
/// relations with an archived end are left out; their rows are kept.
const RELATIONS_OF_SQL: &str = "SELECT r.id, f.key, r.kind, t.key
     FROM kg_relations r
     JOIN kg_entities f ON f.id = r.from_id
     JOIN kg_entities t ON t.id = r.to_id
     WHERE (r.from_id = ?1 OR r.to_id = ?1)
       AND r.retired_at IS NULL AND f.archived_at IS NULL AND t.archived_at IS NULL
     ORDER BY f.key, r.kind, t.key";

/// Outgoing relations of entity `?1` (via the `(from_id, kind, to_id)`
/// unique index), at most `?2` rows.
const RELATIONS_FROM_SQL: &str = "SELECT r.id, f.key, r.kind, t.key
     FROM kg_relations r
     JOIN kg_entities f ON f.id = r.from_id
     JOIN kg_entities t ON t.id = r.to_id
     WHERE r.from_id = ?1
       AND r.retired_at IS NULL AND f.archived_at IS NULL AND t.archived_at IS NULL
     ORDER BY r.kind, t.key
     LIMIT ?2";

/// Incoming relations of entity `?1` (via `kg_relations_to`), at most `?2`.
const RELATIONS_TO_SQL: &str = "SELECT r.id, f.key, r.kind, t.key
     FROM kg_relations r
     JOIN kg_entities f ON f.id = r.from_id
     JOIN kg_entities t ON t.id = r.to_id
     WHERE r.to_id = ?1
       AND r.retired_at IS NULL AND f.archived_at IS NULL AND t.archived_at IS NULL
     ORDER BY f.key, r.kind
     LIMIT ?2";

/// A bounded read: the first rows and whether more exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bounded<T> {
    pub items: Vec<T>,
    /// More rows matched than were returned.
    pub more: bool,
}

impl<T> Default for Bounded<T> {
    fn default() -> Self {
        Bounded { items: Vec::new(), more: false }
    }
}

impl<T> Bounded<T> {
    /// `rows` was read with [`sql_limit`]`(limit)`, i.e. one extra row.
    fn cut(mut rows: Vec<T>, limit: usize) -> Self {
        let more = rows.len() > limit;
        rows.truncate(limit);
        Bounded { items: rows, more }
    }
}

/// One row beyond `limit`, so a bounded read can tell whether more exist.
fn sql_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX - 1).saturating_add(1)
}

/// How the cited source supports the claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// The source states it (e.g. a syllabus listing a tentative topic).
    Declared,
    /// The source shows it happening (e.g. an exercise in a real midterm).
    Observed,
    /// Derived by a person or model from the source; never a stated fact.
    Inferred,
}

/// Explicit review decision, independent of basis and currency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Review {
    Pending,
    Accepted,
    Rejected,
}

/// Where in the source the evidence is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locator {
    /// 1-based PDF page with indexed text.
    Page(usize),
    /// 1-based inclusive line range of a text/Markdown/code source.
    Lines { start: usize, end: usize },
}

/// Identity of a directed relation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelationKey {
    pub from: String,
    pub kind: String,
    pub to: String,
}

impl RelationKey {
    pub fn new(from: &str, kind: &str, to: &str) -> Self {
        Self { from: from.into(), kind: kind.into(), to: to.into() }
    }
}

/// What a piece of evidence supports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Entity(String),
    Relation(RelationKey),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEntity {
    pub key: String,
    pub kind: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvidence {
    pub target: Target,
    /// Source key exactly as indexed (canonical path).
    pub source: String,
    /// Hash of the revision the locator was resolved against. Must be the
    /// source's current indexed hash when the batch is recorded.
    pub sha256: String,
    pub locator: Locator,
    pub basis: Basis,
    pub review: Review,
}

/// A small batch. Items are applied in order: entities, relations, evidence.
/// Relations and evidence may reference items from this batch or already
/// stored in the vault.
#[derive(Debug, Clone, Default)]
pub struct KnowledgeBatch {
    pub entities: Vec<NewEntity>,
    pub relations: Vec<RelationKey>,
    pub evidence: Vec<NewEvidence>,
}

/// Counts of what a batch changed. Replaying a batch reports everything as
/// unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchReport {
    pub entities_added: usize,
    /// Existing keys whose title changed.
    pub entities_updated: usize,
    pub relations_added: usize,
    pub evidence_added: usize,
    /// Existing evidence whose review decision changed.
    pub evidence_updated: usize,
    pub unchanged: usize,
}

/// Derived from **current** evidence only (hash matches the indexed source).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Support {
    /// Current evidence not rejected (pending or accepted, any basis).
    pub current: usize,
    /// Current evidence explicitly accepted (any basis, including inferred).
    pub accepted: usize,
    /// Current, accepted, declared or observed evidence. Inferred evidence
    /// never counts here, whatever its citation or review.
    pub verified: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entity {
    pub key: String,
    pub kind: String,
    pub title: String,
    pub support: Support,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    pub key: RelationKey,
    pub support: Support,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub id: i64,
    pub target: Target,
    pub source: String,
    /// Revision hash the citation was resolved against.
    pub sha256: String,
    pub locator: Locator,
    pub basis: Basis,
    pub review: Review,
    /// `sha256` equals the source's current indexed hash.
    pub current: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceView {
    /// Only evidence whose revision is the source's current one.
    Current,
    /// All evidence ever recorded, each flagged with [`Evidence::current`].
    History,
}

impl Store {
    /// Record a batch atomically and idempotently.
    ///
    /// Errors (nothing is written): more than [`MAX_BATCH_ITEMS`] items;
    /// empty or malformed keys, kinds or titles; an existing key with a
    /// different kind; a relation or evidence naming an unknown entity or
    /// relation; a source that is not indexed; a hash other than the
    /// source's current one; a page without indexed text, a line locator on
    /// a PDF, a page locator on a text source, lines beyond the indexed
    /// text, or a line range that overlaps no indexed chunk.
    pub fn record_knowledge(&mut self, batch: &KnowledgeBatch) -> Result<BatchReport> {
        self.record(batch, false)
    }

    /// [`Store::record_knowledge`] restricted to additions: an existing key
    /// must keep both its kind **and** its title (checked under the write
    /// lock), and the batch may not carry evidence (no declarations or
    /// review changes). Relations are only inserted, never replaced.
    pub fn record_additions(&mut self, batch: &KnowledgeBatch) -> Result<BatchReport> {
        if !batch.evidence.is_empty() {
            bail!("additions cannot declare or review evidence");
        }
        self.record(batch, true)
    }

    fn record(&mut self, batch: &KnowledgeBatch, additions_only: bool) -> Result<BatchReport> {
        let items = batch.entities.len() + batch.relations.len() + batch.evidence.len();
        if items > MAX_BATCH_ITEMS {
            bail!("knowledge batch has {items} items (limit {MAX_BATCH_ITEMS})");
        }
        // Immediate: take the write lock before the first read so the
        // validation reads and the writes see the same snapshot.
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut report = BatchReport::default();
        for (i, e) in batch.entities.iter().enumerate() {
            put_entity(&tx, e, additions_only, &mut report).with_context(|| format!("entities[{i}]"))?;
        }
        for (i, r) in batch.relations.iter().enumerate() {
            put_relation(&tx, r, &mut report).with_context(|| format!("relations[{i}]"))?;
        }
        for (i, ev) in batch.evidence.iter().enumerate() {
            put_evidence(&tx, ev, &mut report).with_context(|| format!("evidence[{i}]"))?;
        }
        tx.commit()?;
        Ok(report)
    }

    /// Entity by key, with support from current evidence.
    pub fn entity(&self, key: &str) -> Result<Option<Entity>> {
        let row: Option<(i64, String, String)> = self
            .conn
            .query_row("SELECT id, kind, title FROM kg_entities WHERE key = ?1", [key], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let Some((id, kind, title)) = row else { return Ok(None) };
        let support = self.support("entity_id", id)?;
        Ok(Some(Entity { key: key.into(), kind, title, support }))
    }

    /// Relation by its key triple, with support from current evidence.
    pub fn relation(&self, key: &RelationKey) -> Result<Option<Relation>> {
        let Some(id) = relation_id(&self.conn, key)? else { return Ok(None) };
        Ok(Some(Relation { key: key.clone(), support: self.support("relation_id", id)? }))
    }

    /// Relations with `key` at either end, ordered by `(from, kind, to)`.
    /// Empty for an unknown key. Relations are listed even when no current
    /// evidence supports them; check [`Relation::support`].
    pub fn relations_of(&self, key: &str) -> Result<Vec<Relation>> {
        let Some(id) = entity_id(&self.conn, key)? else { return Ok(Vec::new()) };
        // Filtering on the relation's own columns lets SQLite use the
        // (from_id, kind, to_id) and to_id indexes; the OR yields one row
        // for a self-link.
        let mut stmt = self.conn.prepare(RELATIONS_OF_SQL)?;
        let rows = stmt
            .query_map([id], |r| {
                Ok((r.get::<_, i64>(0)?, RelationKey { from: r.get(1)?, kind: r.get(2)?, to: r.get(3)? }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|(id, key)| Ok(Relation { key, support: self.support("relation_id", id)? }))
            .collect()
    }

    /// Evidence attached to `target`, ordered by source, locator and basis.
    /// Empty for an unknown target.
    pub fn evidence_for(&self, target: &Target, view: EvidenceView) -> Result<Vec<Evidence>> {
        // SQLite treats a negative LIMIT as "no limit".
        self.evidence_rows(target, view, -1)
    }

    /// [`Store::evidence_for`], at most `limit` rows (same order), with
    /// [`Bounded::more`] set when further rows exist.
    pub fn evidence_for_bounded(&self, target: &Target, view: EvidenceView, limit: usize) -> Result<Bounded<Evidence>> {
        Ok(Bounded::cut(self.evidence_rows(target, view, sql_limit(limit))?, limit))
    }

    /// Whether `key` names an archived entity (v4). Unknown keys are not.
    pub fn entity_archived(&self, key: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT archived_at IS NOT NULL FROM kg_entities WHERE key = ?1", [key], |r| r.get(0))
            .optional()?
            .unwrap_or(false))
    }

    /// Whether `key` is a Kortex-managed note (`knowledge_note_put`).
    pub fn is_managed_note(&self, key: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM kg_notes n JOIN kg_entities e ON e.id = n.entity_id WHERE e.key = ?1)",
            [key],
            |r| r.get(0),
        )?)
    }

    /// Entities whose key equals `query`, or whose key or title contains it
    /// (ASCII case-insensitive; other letters match exactly). Exact key
    /// first, then key matches, then title matches, each by key. At most
    /// `limit` results, with [`Bounded::more`] set when further ones exist.
    /// Archived entities are not current and never match.
    pub fn find_entities(&self, query: &str, limit: usize) -> Result<Bounded<Entity>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, key, kind, title FROM kg_entities
             WHERE archived_at IS NULL
               AND (key = ?1 OR instr(lower(key), lower(?1)) > 0 OR instr(lower(title), lower(?1)) > 0)
             ORDER BY key <> ?1, instr(lower(key), lower(?1)) = 0, key
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![query, sql_limit(limit)], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let entities = rows
            .into_iter()
            .map(|(id, key, kind, title)| Ok(Entity { key, kind, title, support: self.support("entity_id", id)? }))
            .collect::<Result<Vec<_>>>()?;
        Ok(Bounded::cut(entities, limit))
    }

    /// Relations leaving `key`, ordered by `(kind, to)`; at most `limit`.
    /// Empty for an unknown key.
    pub fn relations_from(&self, key: &str, limit: usize) -> Result<Bounded<Relation>> {
        self.relations_bounded(key, RELATIONS_FROM_SQL, limit)
    }

    /// Relations arriving at `key`, ordered by `(from, kind)`; at most
    /// `limit`. A self-link is both outgoing and incoming.
    pub fn relations_to(&self, key: &str, limit: usize) -> Result<Bounded<Relation>> {
        self.relations_bounded(key, RELATIONS_TO_SQL, limit)
    }

    fn relations_bounded(&self, key: &str, sql: &str, limit: usize) -> Result<Bounded<Relation>> {
        let Some(id) = entity_id(&self.conn, key)? else { return Ok(Bounded::default()) };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map(params![id, sql_limit(limit)], |r| {
                Ok((r.get::<_, i64>(0)?, RelationKey { from: r.get(1)?, kind: r.get(2)?, to: r.get(3)? }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let relations = rows
            .into_iter()
            .map(|(id, key)| Ok(Relation { key, support: self.support("relation_id", id)? }))
            .collect::<Result<Vec<_>>>()?;
        Ok(Bounded::cut(relations, limit))
    }

    fn evidence_rows(&self, target: &Target, view: EvidenceView, limit: i64) -> Result<Vec<Evidence>> {
        let (column, id) = match target {
            Target::Entity(k) => ("entity_id", entity_id(&self.conn, k)?),
            Target::Relation(k) => ("relation_id", relation_id(&self.conn, k)?),
        };
        let Some(id) = id else { return Ok(Vec::new()) };
        let mut stmt = self.conn.prepare(&format!(
            "SELECT ev.id, s.path, ev.sha256, ev.page, ev.start_line, ev.end_line,
                    ev.basis, ev.review, ev.sha256 = s.sha256
             FROM kg_evidence ev JOIN sources s ON s.id = ev.source_id
             WHERE ev.{column} = ?1 AND (?2 OR ev.sha256 = s.sha256)
             ORDER BY s.path, coalesce(ev.page, 0), coalesce(ev.start_line, 0),
                      coalesce(ev.end_line, 0), ev.basis, ev.id
             LIMIT ?3"
        ))?;
        let history = view == EvidenceView::History;
        let rows = stmt.query_map(params![id, history, limit], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, bool>(8)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, source, sha256, page, start, end, basis, review, current) = row?;
            let locator = match (page, start, end) {
                (Some(p), None, None) => Locator::Page(p as usize),
                (None, Some(s), Some(e)) => Locator::Lines { start: s as usize, end: e as usize },
                _ => bail!("evidence {id} has a malformed locator"),
            };
            out.push(Evidence {
                id,
                target: target.clone(),
                source,
                sha256,
                locator,
                basis: parse_basis(&basis)?,
                review: parse_review(&review)?,
                current,
            });
        }
        Ok(out)
    }

    fn support(&self, column: &str, id: i64) -> Result<Support> {
        let (current, accepted, verified): (i64, i64, i64) = self.conn.query_row(
            &format!(
                "SELECT count(*) FILTER (WHERE ev.review <> 'rejected'),
                        count(*) FILTER (WHERE ev.review = 'accepted'),
                        count(*) FILTER (WHERE ev.review = 'accepted' AND ev.basis <> 'inferred')
                 FROM kg_evidence ev JOIN sources s ON s.id = ev.source_id
                 WHERE ev.{column} = ?1 AND ev.sha256 = s.sha256"
            ),
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        Ok(Support { current: current as usize, accepted: accepted as usize, verified: verified as usize })
    }
}

fn put_entity(tx: &Transaction, e: &NewEntity, additions_only: bool, report: &mut BatchReport) -> Result<()> {
    check_name("key", &e.key)?;
    check_name("kind", &e.kind)?;
    check_title(&e.title)?;
    let existing: Option<(i64, String, String)> = tx
        .query_row("SELECT id, kind, title FROM kg_entities WHERE key = ?1", [&e.key], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    match existing {
        None => {
            tx.execute(
                "INSERT INTO kg_entities (key, kind, title) VALUES (?1, ?2, ?3)",
                params![e.key, e.kind, e.title],
            )?;
            report.entities_added += 1;
        }
        Some((_, kind, _)) if kind != e.kind => {
            bail!("entity {:?} already exists with kind {kind:?}, not {:?}", e.key, e.kind)
        }
        Some((_, _, title)) if title == e.title => report.unchanged += 1,
        Some((_, _, title)) if additions_only => {
            bail!("entity {:?} already exists with title {title:?}; titles are not changed here", e.key)
        }
        Some((id, _, _)) if is_note(tx, id)? => bail!(
            "entity {:?} is a Kortex-managed note; its title changes only through a new revision \
             (knowledge_note_put)",
            e.key
        ),
        Some((id, _, _)) => {
            tx.execute("UPDATE kg_entities SET title = ?1 WHERE id = ?2", params![e.title, id])?;
            report.entities_updated += 1;
        }
    }
    Ok(())
}

fn put_relation(tx: &Transaction, r: &RelationKey, report: &mut BatchReport) -> Result<()> {
    check_name("relation kind", &r.kind)?;
    let from = entity_id(tx, &r.from)?.ok_or_else(|| anyhow!("unknown entity {:?}", r.from))?;
    let to = entity_id(tx, &r.to)?.ok_or_else(|| anyhow!("unknown entity {:?}", r.to))?;
    let n = tx.execute(
        "INSERT INTO kg_relations (from_id, kind, to_id) VALUES (?1, ?2, ?3)
         ON CONFLICT (from_id, kind, to_id) DO NOTHING",
        params![from, r.kind, to],
    )?;
    if n == 1 {
        report.relations_added += 1;
    } else {
        report.unchanged += 1;
    }
    Ok(())
}

fn put_evidence(tx: &Transaction, ev: &NewEvidence, report: &mut BatchReport) -> Result<()> {
    let (entity, relation) = match &ev.target {
        Target::Entity(k) => {
            (Some(entity_id(tx, k)?.ok_or_else(|| anyhow!("unknown entity {k:?}"))?), None)
        }
        Target::Relation(k) => (
            None,
            Some(relation_id(tx, k)?.ok_or_else(|| {
                anyhow!("unknown relation {:?} -{}-> {:?}", k.from, k.kind, k.to)
            })?),
        ),
    };
    let (source_id, current_hash): (i64, String) = tx
        .query_row("SELECT id, sha256 FROM sources WHERE path = ?1", [&ev.source], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?
        .ok_or_else(|| anyhow!("source {:?} is not indexed", ev.source))?;
    if ev.sha256 != current_hash {
        bail!(
            "source {:?} is indexed at revision {current_hash}, not {}; resolve the citation again",
            ev.source,
            ev.sha256
        );
    }
    check_locator(tx, source_id, &ev.source, ev.locator)?;
    let (page, start, end) = match ev.locator {
        Locator::Page(p) => (Some(p as i64), None, None),
        Locator::Lines { start, end } => (None, Some(start as i64), Some(end as i64)),
    };
    let basis = basis_str(ev.basis);
    let review = review_str(ev.review);
    let existing: Option<(i64, String)> = tx
        .query_row(
            "SELECT id, review FROM kg_evidence
             WHERE entity_id IS ?1 AND relation_id IS ?2 AND source_id = ?3 AND sha256 = ?4
               AND page IS ?5 AND start_line IS ?6 AND end_line IS ?7 AND basis = ?8",
            params![entity, relation, source_id, ev.sha256, page, start, end, basis],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match existing {
        None => {
            tx.execute(
                "INSERT INTO kg_evidence (entity_id, relation_id, source_id, sha256, page,
                                          start_line, end_line, basis, review, recorded_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![entity, relation, source_id, ev.sha256, page, start, end, basis, review, unix_now()],
            )?;
            report.evidence_added += 1;
        }
        Some((_, r)) if r == review => report.unchanged += 1,
        Some((id, _)) => {
            tx.execute("UPDATE kg_evidence SET review = ?1 WHERE id = ?2", params![review, id])?;
            report.evidence_updated += 1;
        }
    }
    Ok(())
}

/// The locator must point at text indexed for this revision of the source.
fn check_locator(tx: &Transaction, source_id: i64, path: &str, loc: Locator) -> Result<()> {
    let (paged, max_line): (bool, Option<i64>) = tx.query_row(
        "SELECT count(page) > 0, max(end_line) FROM chunks WHERE source_id = ?1",
        [source_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    match loc {
        Locator::Page(p) => {
            if !paged {
                bail!("page locator on {path:?}, which is cited by line range");
            }
            let found: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM chunks WHERE source_id = ?1 AND page = ?2)",
                params![source_id, p as i64],
                |r| r.get(0),
            )?;
            if p == 0 || !found {
                bail!("page {p} of {path:?} has no indexed text");
            }
        }
        Locator::Lines { start, end } => {
            if paged {
                bail!("line locator on {path:?}, which is cited by page");
            }
            if start == 0 || end < start {
                bail!("invalid line range {start}-{end}");
            }
            let last = max_line.unwrap_or(0) as usize;
            if end > last {
                bail!("line range {start}-{end} is beyond the indexed text of {path:?} (last line {last})");
            }
            // A range may span several chunks, but must overlap at least one;
            // chunks never hold blank-only text, so overlap means indexed text.
            let overlaps: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM chunks
                                WHERE source_id = ?1 AND start_line <= ?3 AND end_line >= ?2)",
                params![source_id, start as i64, end as i64],
                |r| r.get(0),
            )?;
            if !overlaps {
                bail!("line range {start}-{end} of {path:?} has no indexed text");
            }
        }
    }
    Ok(())
}

fn is_note(conn: &rusqlite::Connection, id: i64) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS (SELECT 1 FROM kg_notes WHERE entity_id = ?1)", [id], |r| r.get(0))?)
}

pub(crate) fn entity_id(conn: &rusqlite::Connection, key: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row("SELECT id FROM kg_entities WHERE key = ?1", [key], |r| r.get(0))
        .optional()?)
}

fn relation_id(conn: &rusqlite::Connection, k: &RelationKey) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT r.id FROM kg_relations r
             JOIN kg_entities f ON f.id = r.from_id
             JOIN kg_entities t ON t.id = r.to_id
             WHERE f.key = ?1 AND r.kind = ?2 AND t.key = ?3",
            params![k.from, k.kind, k.to],
            |r| r.get(0),
        )
        .optional()?)
}

/// Keys and kinds: non-empty, no surrounding whitespace, no control
/// characters, at most [`MAX_NAME_BYTES`].
pub(crate) fn check_name(field: &str, s: &str) -> Result<()> {
    if s.is_empty() || s.trim() != s || s.chars().any(char::is_control) || s.len() > MAX_NAME_BYTES {
        bail!(
            "invalid {field} {s:?}: must be non-empty, without leading or trailing whitespace \
             or control characters, and at most {MAX_NAME_BYTES} bytes"
        );
    }
    Ok(())
}

pub(crate) fn check_title(s: &str) -> Result<()> {
    if s.trim().is_empty() || s.chars().count() > MAX_TITLE_CHARS {
        bail!("invalid title {s:?}: must be non-blank and at most {MAX_TITLE_CHARS} characters");
    }
    Ok(())
}

/// Parse a reviewed batch from its JSON interchange form (as loaded by
/// `kortex knowledge import`). Structure only: names, sources, hashes and
/// locators are validated by [`Store::record_knowledge`].
///
/// ```json
/// {"entities": [{"key": "...", "kind": "...", "title": "..."}],
///  "relations": [{"from": "...", "kind": "...", "to": "..."}],
///  "evidence": [{"entity": "...",                      // or "relation": {from, kind, to}
///                "source": "/canonical/path", "sha256": "...",
///                "basis": "declared|observed|inferred",
///                "review": "pending|accepted|rejected",
///                "page": 1}]}                         // or "start_line" + "end_line"
/// ```
///
/// All three arrays are required. Unknown keys, wrong types, both or
/// neither target, and mixed or partial locators are errors naming the
/// offending item (e.g. `evidence[2]`).
pub fn parse_batch_json(text: &str) -> Result<KnowledgeBatch> {
    use serde_json::{Map, Value};

    fn object<'a>(v: &'a Value, at: &str, keys: &[&str]) -> Result<&'a Map<String, Value>> {
        let m = v.as_object().ok_or_else(|| anyhow!("{at}: expected an object"))?;
        if let Some(k) = m.keys().find(|k| !keys.contains(&k.as_str())) {
            bail!("{at}: unknown key {k:?} (allowed: {})", keys.join(", "));
        }
        Ok(m)
    }
    fn string(m: &Map<String, Value>, key: &str, at: &str) -> Result<String> {
        match m.get(key) {
            Some(Value::String(s)) => Ok(s.clone()),
            Some(_) => bail!("{at}.{key}: expected a string"),
            None => bail!("{at}.{key}: required string is missing"),
        }
    }
    fn array<'a>(m: &'a Map<String, Value>, key: &str) -> Result<&'a Vec<Value>> {
        match m.get(key) {
            Some(Value::Array(a)) => Ok(a),
            Some(_) => bail!("{key}: expected an array"),
            None => bail!("{key}: required array is missing (it may be empty)"),
        }
    }
    fn positive(m: &Map<String, Value>, key: &str, at: &str) -> Result<usize> {
        m[key]
            .as_u64()
            .filter(|n| (1..=i64::MAX as u64).contains(n))
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| anyhow!("{at}.{key}: expected a positive integer, got {}", m[key]))
    }

    let root: Value = serde_json::from_str(text).context("batch is not valid JSON")?;
    let m = object(&root, "batch", &["entities", "relations", "evidence"])?;
    let (entities, relations, evidence) = (array(m, "entities")?, array(m, "relations")?, array(m, "evidence")?);
    let items = entities.len() + relations.len() + evidence.len();
    if items > MAX_BATCH_ITEMS {
        bail!("knowledge batch has {items} items (limit {MAX_BATCH_ITEMS})");
    }
    let relation_key = |v: &Value, at: &str| -> Result<RelationKey> {
        let r = object(v, at, &["from", "kind", "to"])?;
        Ok(RelationKey { from: string(r, "from", at)?, kind: string(r, "kind", at)?, to: string(r, "to", at)? })
    };

    let mut batch = KnowledgeBatch::default();
    for (i, v) in entities.iter().enumerate() {
        let at = format!("entities[{i}]");
        let e = object(v, &at, &["key", "kind", "title"])?;
        batch.entities.push(NewEntity {
            key: string(e, "key", &at)?,
            kind: string(e, "kind", &at)?,
            title: string(e, "title", &at)?,
        });
    }
    for (i, v) in relations.iter().enumerate() {
        batch.relations.push(relation_key(v, &format!("relations[{i}]"))?);
    }
    for (i, v) in evidence.iter().enumerate() {
        let at = format!("evidence[{i}]");
        let e = object(
            v,
            &at,
            &["entity", "relation", "source", "sha256", "basis", "review", "page", "start_line", "end_line"],
        )?;
        let target = match (e.contains_key("entity"), e.contains_key("relation")) {
            (true, false) => Target::Entity(string(e, "entity", &at)?),
            (false, true) => Target::Relation(relation_key(&e["relation"], &format!("{at}.relation"))?),
            (true, true) => bail!("{at}: has both `entity` and `relation`; give exactly one"),
            (false, false) => bail!("{at}: missing target; give exactly one of `entity` or `relation`"),
        };
        let has = |k: &str| e.contains_key(k);
        let locator = match (has("page"), has("start_line"), has("end_line")) {
            (true, false, false) => Locator::Page(positive(e, "page", &at)?),
            (false, true, true) => Locator::Lines {
                start: positive(e, "start_line", &at)?,
                end: positive(e, "end_line", &at)?,
            },
            (false, false, false) => {
                bail!("{at}: missing locator; give `page`, or both `start_line` and `end_line`")
            }
            (true, _, _) => bail!("{at}: `page` cannot be combined with `start_line`/`end_line`"),
            _ => bail!("{at}: a line locator needs both `start_line` and `end_line`"),
        };
        let basis = parse_basis(&string(e, "basis", &at)?).with_context(|| format!("{at}.basis (allowed: declared, observed, inferred)"))?;
        let review = parse_review(&string(e, "review", &at)?).with_context(|| format!("{at}.review (allowed: pending, accepted, rejected)"))?;
        let source = string(e, "source", &at)?;
        if !std::path::Path::new(&source).is_absolute() {
            bail!("{at}.source: expected the canonical absolute path of an indexed source");
        }
        batch.evidence.push(NewEvidence {
            target,
            source,
            sha256: string(e, "sha256", &at)?,
            locator,
            basis,
            review,
        });
    }
    Ok(batch)
}

pub(crate) fn basis_str(b: Basis) -> &'static str {
    match b {
        Basis::Declared => "declared",
        Basis::Observed => "observed",
        Basis::Inferred => "inferred",
    }
}

fn parse_basis(s: &str) -> Result<Basis> {
    Ok(match s {
        "declared" => Basis::Declared,
        "observed" => Basis::Observed,
        "inferred" => Basis::Inferred,
        _ => bail!("unknown evidence basis {s:?}"),
    })
}

pub(crate) fn review_str(r: Review) -> &'static str {
    match r {
        Review::Pending => "pending",
        Review::Accepted => "accepted",
        Review::Rejected => "rejected",
    }
}

fn parse_review(s: &str) -> Result<Review> {
    Ok(match s {
        "pending" => Review::Pending,
        "accepted" => Review::Accepted,
        "rejected" => Review::Rejected,
        _ => bail!("unknown review state {s:?}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `relations_of` reaches relations through the indexes on both ends,
    /// never by scanning `kg_relations`.
    #[test]
    fn relations_of_uses_endpoint_indexes() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("k.db")).unwrap();
        let mut stmt = s.conn.prepare(&format!("EXPLAIN QUERY PLAN {RELATIONS_OF_SQL}")).unwrap();
        let plan: Vec<String> = stmt
            .query_map([1], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let text = plan.join("\n");
        assert!(!plan.iter().any(|l| l.starts_with("SCAN r")), "{text}");
        assert!(text.contains("MULTI-INDEX OR"), "{text}");
        assert!(text.contains("from_id=?") && text.contains("kg_relations_to"), "{text}");
    }

    /// The bounded directional reads also use the endpoint indexes.
    #[test]
    fn bounded_relation_reads_use_endpoint_indexes() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("k.db")).unwrap();
        for (sql, needle) in [(RELATIONS_FROM_SQL, "from_id=?"), (RELATIONS_TO_SQL, "kg_relations_to")] {
            let mut stmt = s.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let plan: Vec<String> = stmt
                .query_map([1, 2], |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let text = plan.join("\n");
            assert!(!plan.iter().any(|l| l.starts_with("SCAN r")), "{text}");
            assert!(text.contains(needle), "{text}");
        }
    }

    #[test]
    fn bounded_cut_reports_more() {
        assert_eq!(Bounded::cut(vec![1, 2, 3], 2), Bounded { items: vec![1, 2], more: true });
        assert_eq!(Bounded::cut(vec![1, 2], 2), Bounded { items: vec![1, 2], more: false });
        assert_eq!(sql_limit(20), 21);
    }
}
