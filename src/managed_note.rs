//! Kortex-managed, versioned Markdown notes: `knowledge_note_get`,
//! `knowledge_note_put` and `knowledge_note_publish` on a server bound with
//! `kortex mcp --write-vault VAULT --obsidian VAULT_DIR`.
//!
//! - **One graph.** A managed note is an ordinary `kg_entities` row (same
//!   key rules) plus schema-v4 rows: `kg_notes` (fixed path, latest and
//!   published revision), `kg_note_revisions` and `kg_note_links` (immutable
//!   history). Its outgoing links are ordinary `kg_relations` rows marked
//!   `managed`; legacy relations are never retired or taken over.
//! - **Revisions.** `expected_revision` 0 creates, and the key must be new
//!   (no adoption of existing entities or notes); otherwise it must equal
//!   the latest revision. A change appends a revision; the kind is fixed.
//!   Repeating the request that produced the latest revision (same
//!   `expected_revision`, same resulting content) is a no-op, so retrying
//!   after a lost reply is safe; any other stale request is refused before
//!   anything is written.
//! - **Authorship.** Revisions are `user-requested` content, never source
//!   evidence: no `kg_evidence` row is written and support is unchanged.
//! - **Archive.** `archived: true` retires the note's own relations, hides
//!   the entity from current reads and withdraws its projected Markdown.
//!   It is refused while other active entities link to it.
//!   Every revision stays readable; `archived: false` restores the note.
//! - **Projection.** SQLite commits first. Then, holding the SQLite write
//!   lock (which serializes publishers across processes, so an older
//!   revision never wins), the latest revision is rendered and written to
//!   its fixed path: created without clobbering, or replaced atomically only
//!   while the file still holds the exact bytes Kortex last published there
//!   (their SHA-256 is in `kg_notes`). Anything else (a human edit, a
//!   symlink, a missing link target note) leaves the file untouched and is
//!   reported as `pending`; `knowledge_note_publish` retries from the latest
//!   SQLite state. A file deleted by hand is written again.
//! - **No paths, SQL or source writes from callers**: paths derive from the
//!   key, and only `Kortex/<vault>/Notas/` is written.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::ingest::sha256_hex;
use crate::knowledge::{check_name, check_title, entity_id};
use crate::knowledge_note::{anchor_in, note_filename, scan_kortex_ids, yaml_quote, WriteBinding, TAG_ADDITION};
use crate::obsidian::{md_escape, write_once, Outcome};
use crate::obsidian_link::replace_note;
use crate::obsidian_map::KORTEX_DIR;
use crate::store::{unix_now, Store};
use crate::vault;

/// Folder of managed notes, under `Kortex/<vault>/`.
pub const NOTES_DIR: &str = "Notas";
pub const TAG_NOTE: &str = "kortex/nota";
/// Longest accepted Markdown body, in bytes.
pub const MAX_MARKDOWN_BYTES: usize = 64 * 1024;
/// Most outgoing links one revision may have.
pub const MAX_LINKS: usize = 32;
/// Authorship of every revision: asked for by the user, not source evidence.
pub const ORIGIN: &str = "user-requested";
/// Publication attempts while other sessions keep committing newer revisions.
const PUBLISH_ATTEMPTS: usize = 3;

/// `Kortex/<vault>/Notas`, relative to the Obsidian root.
pub fn notes_dir_rel(vault: &str) -> String {
    format!("{KORTEX_DIR}/{vault}/{NOTES_DIR}")
}

/// One typed outgoing link: relation `kind` to the entity `to`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Link {
    pub kind: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    pub revision: i64,
    pub title: String,
    pub markdown: String,
    pub archived: bool,
    /// Outgoing links of this revision, sorted by `(kind, to)`.
    pub links: Vec<Link>,
    pub origin: String,
    /// Unix seconds.
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct Note {
    pub key: String,
    pub kind: String,
    /// Vault-relative note path, fixed when the note was created.
    pub path: String,
    pub latest: i64,
    /// The entity is archived now (latest revision).
    pub archived: bool,
    pub published_revision: Option<i64>,
    pub published_sha256: Option<String>,
    /// The requested revision (the latest unless an exact one was asked for).
    pub revision: Revision,
}

impl Note {
    /// The latest revision has not been published yet.
    pub fn pending(&self) -> bool {
        self.published_revision != Some(self.latest)
    }
}

/// `knowledge_note_put` arguments; `None` keeps the base revision's value.
#[derive(Debug, Clone, Default)]
pub struct PutRequest {
    pub vault: String,
    pub key: String,
    pub expected_revision: i64,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub markdown: Option<String>,
    /// The complete outgoing list (replaces the previous one).
    pub links: Option<Vec<Link>>,
    pub archived: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutStatus {
    Created,
    Updated,
    Unchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOutcome {
    Created,
    Replaced,
    Archived,
    Unchanged,
}

/// `Ok`: the file now holds the latest revision. `Err`: why it was left as
/// it was (SQLite stays committed; the projection is pending).
pub type Publication = std::result::Result<FileOutcome, String>;

#[derive(Debug)]
pub struct PutReport {
    pub status: PutStatus,
    pub added: Vec<Link>,
    pub retired: Vec<Link>,
    /// Latest state, read after the publication attempt.
    pub note: Note,
    pub publication: Publication,
}

/// The authored state a put asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Desired {
    title: String,
    markdown: String,
    archived: bool,
    links: Vec<Link>,
}

impl Desired {
    fn of(r: &Revision) -> Self {
        Desired { title: r.title.clone(), markdown: r.markdown.clone(), archived: r.archived, links: r.links.clone() }
    }

    /// `base` with the request's fields applied. An archived note has no
    /// active links: omitted `links` with `archived` means none.
    fn from(base: Option<&Revision>, req: &PutRequest) -> Result<Self> {
        let archived = req.archived.or(base.map(|b| b.archived)).unwrap_or(false);
        let mut links = match &req.links {
            Some(l) => l.clone(),
            None if archived => Vec::new(),
            None => base.map(|b| b.links.clone()).unwrap_or_default(),
        };
        if archived && !links.is_empty() {
            bail!(
                "an archived note has no active links: give `links: []` or omit `links` together with \
                 `archived: true`. Nothing was written"
            );
        }
        links.sort();
        let title = req
            .title
            .clone()
            .or_else(|| base.map(|b| b.title.clone()))
            .ok_or_else(|| anyhow!("`title` is required to create a note"))?;
        let markdown = req
            .markdown
            .clone()
            .or_else(|| base.map(|b| b.markdown.clone()))
            .ok_or_else(|| anyhow!("`markdown` is required to create a note"))?;
        Ok(Desired { title, markdown, archived, links })
    }
}

/// Markdown bodies: at most [`MAX_MARKDOWN_BYTES`], LF line ends, no
/// control characters other than tab and newline.
pub fn check_markdown(m: &str) -> Result<()> {
    if m.len() > MAX_MARKDOWN_BYTES {
        bail!("`markdown` is {} bytes (limit {MAX_MARKDOWN_BYTES})", m.len());
    }
    if let Some(c) = m.chars().find(|c| c.is_control() && *c != '\n' && *c != '\t') {
        bail!("`markdown` contains the control character U+{:04X}; use LF line ends only", c as u32);
    }
    Ok(())
}

fn validate(req: &PutRequest) -> Result<()> {
    check_name("key", &req.key)?;
    if req.expected_revision < 0 {
        bail!("`expected_revision` must be 0 (create) or the latest revision");
    }
    if let Some(k) = &req.kind {
        check_name("kind", k)?;
    }
    if let Some(t) = &req.title {
        check_title(t)?;
    }
    if let Some(m) = &req.markdown {
        check_markdown(m)?;
    }
    if let Some(links) = &req.links {
        if links.len() > MAX_LINKS {
            bail!("`links` has {} items (limit {MAX_LINKS})", links.len());
        }
        let mut seen = BTreeSet::new();
        for (i, l) in links.iter().enumerate() {
            check_name("link kind", &l.kind).with_context(|| format!("links[{i}]"))?;
            check_name("link target", &l.to).with_context(|| format!("links[{i}]"))?;
            if l.to == req.key {
                bail!("links[{i}]: a note cannot link to itself");
            }
            if !seen.insert(l) {
                bail!("links[{i}]: duplicate link {:?} -> {:?}", l.kind, l.to);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- SQLite

impl Store {
    /// The managed note `key` at `revision` (the latest when `None`).
    /// `Ok(None)`: `key` is not a managed note. An unknown revision of an
    /// existing note is an error.
    pub fn note(&self, key: &str, revision: Option<i64>) -> Result<Option<Note>> {
        note_in(&self.conn, key, revision)
    }

    /// Append one revision and apply its link list, in one immediate
    /// transaction; the expected revision is checked again under the lock.
    fn write_note_revision(&mut self, n: &NewRevision) -> Result<(Vec<Link>, Vec<Link>)> {
        let d = n.desired;
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = unix_now();
        let current: Option<(i64, i64)> = tx
            .query_row(
                "SELECT n.entity_id, n.revision FROM kg_notes n JOIN kg_entities e ON e.id = n.entity_id
                 WHERE e.key = ?1",
                [n.key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (id, revision, previous) = match current {
            None if n.expected == 0 => {
                if entity_id(&tx, n.key)?.is_some() {
                    bail!("entity {:?} already exists and is not a Kortex-managed note", n.key);
                }
                tx.execute(
                    "INSERT INTO kg_entities (key, kind, title) VALUES (?1, ?2, ?3)",
                    params![n.key, n.kind, d.title],
                )?;
                let id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO kg_notes (entity_id, path, revision, created_at) VALUES (?1, ?2, 1, ?3)",
                    params![id, n.path, now],
                )?;
                (id, 1, Vec::new())
            }
            Some((id, latest)) if latest == n.expected => {
                let previous = read_revision(&tx, id, latest)?
                    .ok_or_else(|| anyhow!("note {:?} has no revision {latest}", n.key))?
                    .links;
                tx.execute("UPDATE kg_notes SET revision = ?1 WHERE entity_id = ?2", params![latest + 1, id])?;
                tx.execute(
                    "UPDATE kg_entities SET title = ?1,
                            archived_at = CASE WHEN ?2 THEN coalesce(archived_at, ?3) ELSE NULL END
                     WHERE id = ?4",
                    params![d.title, d.archived, now, id],
                )?;
                (id, latest + 1, previous)
            }
            Some((_, latest)) => bail!(
                "stale expected_revision {}: note {:?} is now at revision {latest} (another session wrote it)",
                n.expected,
                n.key
            ),
            None => bail!("note {:?} does not exist", n.key),
        };
        tx.execute(
            "INSERT INTO kg_note_revisions (entity_id, revision, title, markdown, archived, origin, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, revision, d.title, d.markdown, d.archived, ORIGIN, now],
        )?;
        for l in &d.links {
            let to = entity_id(&tx, &l.to)?.ok_or_else(|| anyhow!("link target {:?} does not exist", l.to))?;
            let archived: bool =
                tx.query_row("SELECT archived_at IS NOT NULL FROM kg_entities WHERE id = ?1", [to], |r| r.get(0))?;
            if archived {
                bail!("link target {:?} is archived", l.to);
            }
            tx.execute(
                "INSERT INTO kg_note_links (entity_id, revision, kind, to_id) VALUES (?1, ?2, ?3, ?4)",
                params![id, revision, l.kind, to],
            )?;
        }
        if d.archived {
            let incoming: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT f.key, r.kind FROM kg_relations r JOIN kg_entities f ON f.id = r.from_id
                     WHERE r.to_id = ?1 AND r.from_id <> ?1 AND r.retired_at IS NULL AND f.archived_at IS NULL
                     ORDER BY f.key, r.kind LIMIT 6",
                )?;
                let rows = stmt.query_map([id], |r| {
                    Ok(format!("{:?} ({})", r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            if !incoming.is_empty() {
                bail!(
                    "note {:?} cannot be archived while active entities link to it: {}{}. Remove those links \
                     first (knowledge_note_put on each linking note without the link)",
                    n.key,
                    incoming.iter().take(5).cloned().collect::<Vec<_>>().join(", "),
                    if incoming.len() > 5 { ", …" } else { "" }
                );
            }
        }

        // The relation rows follow the explicit list: links dropped from it
        // are retired, new ones inserted or reactivated. Only rows this note
        // wrote (`managed = 1`) are ever touched.
        let new: BTreeSet<&Link> = d.links.iter().collect();
        let old: BTreeSet<&Link> = previous.iter().collect();
        let mut retired = Vec::new();
        for l in old.difference(&new) {
            let to = entity_id(&tx, &l.to)?.ok_or_else(|| anyhow!("link target {:?} does not exist", l.to))?;
            let changed = tx.execute(
                "UPDATE kg_relations SET retired_at = ?1
                 WHERE from_id = ?2 AND kind = ?3 AND to_id = ?4 AND managed = 1 AND retired_at IS NULL",
                params![now, id, l.kind, to],
            )?;
            if changed == 1 {
                retired.push((*l).clone());
            }
        }
        let mut added = Vec::new();
        for l in new.difference(&old) {
            let to = entity_id(&tx, &l.to)?.ok_or_else(|| anyhow!("link target {:?} does not exist", l.to))?;
            let existing: Option<(i64, bool, bool)> = tx
                .query_row(
                    "SELECT id, managed = 1, retired_at IS NOT NULL FROM kg_relations
                     WHERE from_id = ?1 AND kind = ?2 AND to_id = ?3",
                    params![id, l.kind, to],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            match existing {
                None => {
                    tx.execute(
                        "INSERT INTO kg_relations (from_id, kind, to_id, managed) VALUES (?1, ?2, ?3, 1)",
                        params![id, l.kind, to],
                    )?;
                }
                Some((rid, true, true)) => {
                    tx.execute("UPDATE kg_relations SET retired_at = NULL WHERE id = ?1", [rid])?;
                }
                Some((_, true, false)) => {}
                Some((_, false, _)) => bail!(
                    "relation {:?} -{}-> {:?} already exists outside this note (knowledge import or \
                     knowledge_add); a note never takes over existing relations",
                    n.key,
                    l.kind,
                    l.to
                ),
            }
            added.push((*l).clone());
        }
        tx.commit()?;
        Ok((added, retired))
    }
}

struct NewRevision<'a> {
    key: &'a str,
    kind: &'a str,
    path: &'a str,
    expected: i64,
    desired: &'a Desired,
}

fn note_in(conn: &Connection, key: &str, revision: Option<i64>) -> Result<Option<Note>> {
    let row: Option<(i64, String, bool, String, i64, Option<i64>, Option<String>)> = conn
        .query_row(
            "SELECT e.id, e.kind, e.archived_at IS NOT NULL, n.path, n.revision, n.published_revision,
                    n.published_sha256
             FROM kg_notes n JOIN kg_entities e ON e.id = n.entity_id WHERE e.key = ?1",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .optional()?;
    let Some((id, kind, archived, path, latest, published_revision, published_sha256)) = row else {
        return Ok(None);
    };
    let want = revision.unwrap_or(latest);
    let revision = read_revision(conn, id, want)?
        .ok_or_else(|| anyhow!("note {key:?} has no revision {want} (its revisions are 1 to {latest})"))?;
    Ok(Some(Note { key: key.to_string(), kind, path, latest, archived, published_revision, published_sha256, revision }))
}

fn read_revision(conn: &Connection, id: i64, revision: i64) -> Result<Option<Revision>> {
    let row: Option<(String, String, bool, String, i64)> = conn
        .query_row(
            "SELECT title, markdown, archived, origin, created_at FROM kg_note_revisions
             WHERE entity_id = ?1 AND revision = ?2",
            params![id, revision],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((title, markdown, archived, origin, created_at)) = row else { return Ok(None) };
    let mut stmt = conn.prepare(
        "SELECT l.kind, t.key FROM kg_note_links l JOIN kg_entities t ON t.id = l.to_id
         WHERE l.entity_id = ?1 AND l.revision = ?2 ORDER BY l.kind, t.key",
    )?;
    let links = stmt
        .query_map(params![id, revision], |r| Ok(Link { kind: r.get(0)?, to: r.get(1)? }))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some(Revision { revision, title, markdown, archived, links, origin, created_at }))
}

/// `knowledge_note_get`: read only; any vault.
pub fn note_get(data_dir: &Path, vault_name: &str, key: &str, revision: Option<i64>) -> Result<Note> {
    let store = vault::open(data_dir, vault_name)?;
    store.note(key, revision)?.ok_or_else(|| {
        anyhow!("{key:?} is not a Kortex-managed note in vault {vault_name:?}; use knowledge_get for other entities")
    })
}

// ---------------------------------------------------------------- writes

impl WriteBinding {
    /// Validate (arguments, revision, link targets, destination), commit one
    /// revision to SQLite, then publish. `Err`: nothing was written. After
    /// the commit, a publication problem is in [`PutReport::publication`].
    pub fn note_put(&self, req: &PutRequest) -> Result<PutReport> {
        if req.vault != self.vault {
            bail!("this server writes only to vault {:?}; nothing was written", self.vault);
        }
        validate(req)?;
        let mut store = vault::open(&self.data_dir, &self.vault)?;
        self.check_targets(&store)?;
        let latest = store.note(&req.key, None)?;
        let stale = |at: i64| {
            anyhow!(
                "stale expected_revision {}: note {:?} is at revision {at}. Read it with knowledge_note_get, \
                 apply your change to that revision and retry with expected_revision {at}. Nothing was written",
                req.expected_revision,
                req.key
            )
        };
        let (kind, path, desired, replay) = match (&latest, req.expected_revision) {
            (None, 0) => {
                if store.entity(&req.key)?.is_some() {
                    bail!(
                        "entity {:?} already exists and is not a Kortex-managed note; knowledge_note_put never \
                         adopts or replaces existing entities or their Markdown. Link to it from a note with a \
                         new key. Nothing was written",
                        req.key
                    );
                }
                let kind = req.kind.clone().ok_or_else(|| anyhow!("`kind` is required to create a note"))?;
                if req.archived == Some(true) {
                    bail!("a new note cannot be archived; nothing was written");
                }
                let path = format!("{}/{}", notes_dir_rel(&self.vault), note_filename(&req.key));
                (kind, path, Desired::from(None, req)?, false)
            }
            (None, _) => bail!(
                "note {:?} does not exist in vault {:?}; create it with expected_revision 0. Nothing was written",
                req.key,
                self.vault
            ),
            (Some(n), e) => {
                if let Some(k) = &req.kind {
                    if *k != n.kind {
                        bail!("note {:?} has kind {:?}; a note's kind never changes. Nothing was written", req.key, n.kind);
                    }
                }
                let replay = if e == n.latest {
                    false
                } else if e.checked_add(1) == Some(n.latest) {
                    true
                } else {
                    return Err(stale(n.latest));
                };
                let base = match e {
                    0 => {
                        if req.kind.is_none() {
                            return Err(stale(n.latest));
                        }
                        None
                    }
                    _ if replay => Some(
                        store.note(&req.key, Some(e))?.ok_or_else(|| anyhow!("note {:?} vanished", req.key))?.revision,
                    ),
                    _ => Some(n.revision.clone()),
                };
                let desired = Desired::from(base.as_ref(), req)?;
                // A replay must have produced exactly the latest revision.
                if replay && Desired::of(&n.revision) != desired {
                    return Err(stale(n.latest));
                }
                (n.kind.clone(), n.path.clone(), desired, replay)
            }
        };
        let unchanged = replay || latest.as_ref().is_some_and(|n| Desired::of(&n.revision) == desired);

        let (status, added, retired) = if unchanged {
            (PutStatus::Unchanged, Vec::new(), Vec::new())
        } else {
            self.resolve_links(&store, &req.key, &desired.links)?;
            if latest.is_none() {
                self.check_new_note(&req.key, &path)?;
            }
            let new = NewRevision { key: &req.key, kind: &kind, path: &path, expected: req.expected_revision, desired: &desired };
            let (added, retired) = store.write_note_revision(&new).context("rejected; nothing was written")?;
            (if latest.is_none() { PutStatus::Created } else { PutStatus::Updated }, added, retired)
        };
        let publication = self.publish(&mut store, &req.key);
        let note = store
            .note(&req.key, None)
            .context("saved in SQLite, but the result could not be read back; use knowledge_note_get")?
            .ok_or_else(|| anyhow!("note {:?} is missing after it was saved", req.key))?;
        Ok(PutReport { status, added, retired, note, publication })
    }

    /// `knowledge_note_publish`: project the latest SQLite revision again.
    pub fn note_publish(&self, vault_name: &str, key: &str) -> Result<(Note, Publication)> {
        if vault_name != self.vault {
            bail!("this server writes only to vault {:?}; nothing was written", self.vault);
        }
        check_name("key", key)?;
        let mut store = vault::open(&self.data_dir, &self.vault)?;
        self.check_targets(&store)?;
        if !store.is_managed_note(key)? {
            bail!("{key:?} is not a Kortex-managed note in vault {:?}; nothing was written", self.vault);
        }
        let publication = self.publish(&mut store, key);
        let note = store.note(key, None)?.ok_or_else(|| anyhow!("note {key:?} is missing"))?;
        Ok((note, publication))
    }

    fn publish(&self, store: &mut Store, key: &str) -> Publication {
        self.try_publish(store, key).map_err(|e| format!("{e:#}"))
    }

    fn try_publish(&self, store: &mut Store, key: &str) -> Result<FileOutcome> {
        for _ in 0..PUBLISH_ATTEMPTS {
            // Rendered outside the lock (the anchor lookup walks the vault)...
            let snapshot = store.note(key, None)?.ok_or_else(|| anyhow!("{key:?} is not a managed note"))?;
            let anchors = if snapshot.revision.archived {
                Vec::new()
            } else {
                self.resolve_links(store, key, &snapshot.revision.links)?
            };
            let content = (!snapshot.revision.archived)
                .then(|| render_note(&self.vault, &snapshot, &anchors));
            // ...and written under it, only if it is still the latest revision.
            let tx = store.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = note_in(&tx, key, None)?.ok_or_else(|| anyhow!("{key:?} is not a managed note"))?;
            if now.latest != snapshot.latest {
                continue;
            }
            let dest = self.obsidian.join(&now.path);
            if dest.parent() != Some(self.obsidian.join(notes_dir_rel(&self.vault)).as_path()) {
                bail!("the stored note path is outside the managed notes directory");
            }
            let last = now.published_sha256.as_deref();
            let outcome = match &content {
                Some(text) => project(&self.obsidian, &self.vault, &now.path, text.as_bytes(), last)?,
                None => withdraw(&dest, last)?,
            };
            tx.execute(
                "UPDATE kg_notes SET published_revision = ?1, published_sha256 = ?2
                 WHERE entity_id = (SELECT id FROM kg_entities WHERE key = ?3)",
                params![now.latest, content.as_deref().map(|text| sha256_hex(text.as_bytes())), key],
            )?;
            tx.commit()?;
            return Ok(outcome);
        }
        bail!("other sessions kept writing newer revisions of {key:?}; call knowledge_note_publish again")
    }

    /// Each target exists, is not archived, and has one note: a managed
    /// note's fixed path, or else the one note whose frontmatter has its
    /// `kortex_id` (as for `knowledge_add`).
    fn resolve_links(&self, store: &Store, key: &str, links: &[Link]) -> Result<Vec<(Link, String)>> {
        let mut scan = None;
        let mut out = Vec::with_capacity(links.len());
        for l in links {
            if l.to == key {
                bail!("a note cannot link to itself");
            }
            if store.entity(&l.to)?.is_none() {
                bail!("link target {:?} does not exist in vault {:?}; nothing was written", l.to, self.vault);
            }
            if store.entity_archived(&l.to)? {
                bail!("link target {:?} is archived; nothing was written", l.to);
            }
            let anchor = match store.note(&l.to, None)? {
                Some(target) => target.path,
                None => {
                    if scan.is_none() {
                        scan = Some(scan_kortex_ids(&self.obsidian).context("link target notes were not resolved")?);
                    }
                    let found = scan.as_ref().expect("scanned above");
                    anchor_in(found, &l.to).with_context(|| format!("link target {:?}", l.to))?
                }
            };
            out.push((l.clone(), anchor));
        }
        Ok(out)
    }

    /// A new note never adopts existing Markdown: its path must be free and
    /// no note may already claim its key.
    fn check_new_note(&self, key: &str, rel: &str) -> Result<()> {
        let dest = self.obsidian.join(rel);
        match fs::symlink_metadata(&dest) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("checking {}", dest.display())),
            Ok(_) => bail!(
                "{rel} already exists; knowledge_note_put never adopts or replaces existing Markdown. \
                 Nothing was written"
            ),
        }
        let scan = scan_kortex_ids(&self.obsidian)?;
        if let Some((other, _)) = scan.notes.iter().find(|(_, ids)| ids.iter().any(|v| v.as_deref() == Some(key))) {
            bail!(
                "{other} already has `kortex_id: {key}`; a new managed note never adopts an existing note. \
                 Use another key. Nothing was written"
            );
        }
        Ok(())
    }
}

/// Remove the exact published projection of an archived note. Its authored
/// revisions remain in SQLite, so restoring republishes the same path.
fn withdraw(dest: &Path, last: Option<&str>) -> Result<FileOutcome> {
    let meta = match fs::symlink_metadata(dest) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(FileOutcome::Unchanged),
        Err(e) => return Err(e).with_context(|| format!("checking {}", dest.display())),
    };
    let dir = dest.parent().ok_or_else(|| anyhow!("{} has no parent", dest.display()))?;
    if !meta.file_type().is_file() || dir.canonicalize().as_deref().ok() != Some(dir) {
        bail!("{} is not a managed regular file; it was left untouched", dest.display());
    }
    let matches = last.is_some_and(|sha| {
        fs::read(dest).is_ok_and(|bytes| sha256_hex(&bytes) == sha)
    });
    if !matches {
        bail!("{} was changed outside Kortex; resolve the conflict and retry publication", dest.display());
    }
    fs::remove_file(dest).with_context(|| format!("withdrawing {}", dest.display()))?;
    Ok(FileOutcome::Archived)
}

/// Write `content` to `root/rel`: create it without clobbering, keep it if
/// identical, or replace it atomically only while it holds the bytes whose
/// SHA-256 is `last` (what Kortex published there). Folders must be real
/// directories (created if missing).
fn project(root: &Path, vault_name: &str, rel: &str, content: &[u8], last: Option<&str>) -> Result<FileOutcome> {
    let mut dir = root.to_path_buf();
    for part in [KORTEX_DIR, vault_name, NOTES_DIR] {
        dir.push(part);
        match fs::symlink_metadata(&dir) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => bail!("{} exists but is not a directory (or is a symlink); nothing was written", dir.display()),
            Err(e) if e.kind() == ErrorKind::NotFound => match fs::create_dir(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::AlreadyExists && dir.symlink_metadata()?.is_dir() => {}
                Err(e) => return Err(e).with_context(|| format!("creating {}", dir.display())),
            },
            Err(e) => return Err(e).with_context(|| format!("checking {}", dir.display())),
        }
    }
    let dest = root.join(rel);
    match fs::symlink_metadata(&dest) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(match write_once(&dest, content)? {
            Outcome::Created => FileOutcome::Created,
            Outcome::Unchanged => FileOutcome::Unchanged,
        }),
        Err(e) => Err(e).with_context(|| format!("checking {}", dest.display())),
        Ok(m) if !m.file_type().is_file() => {
            bail!("{rel} is not a regular file (symlink, directory or special file); Kortex left it untouched")
        }
        Ok(_) => {
            let current = fs::read(&dest).with_context(|| format!("reading {}", dest.display()))?;
            if current == content {
                return Ok(FileOutcome::Unchanged);
            }
            match last {
                Some(sha) if sha256_hex(&current) == sha => {
                    replace_note(&dest, &current, content)?;
                    Ok(FileOutcome::Replaced)
                }
                _ => bail!(
                    "{rel} was changed outside Kortex (its bytes differ from the version Kortex last published \
                     there); it was left untouched. Move your text to another note, then delete {rel} or restore \
                     it, and call knowledge_note_publish"
                ),
            }
        }
    }
}

/// Deterministic projection of one revision. User text is escaped where it
/// is not authored Markdown: YAML quoting for key and kind, [`md_escape`]
/// for the title and link labels. The body is the authored Markdown as is.
pub fn render_note(vault_name: &str, note: &Note, anchors: &[(Link, String)]) -> String {
    let r = &note.revision;
    let mut s = String::new();
    // `vault_name` is validated to [A-Za-z0-9._-].
    let _ = write!(
        s,
        "---\ngenerated_by: kortex\nkortex_vault: \"{vault_name}\"\nkortex_id: {}\nkortex_entity_kind: {}\n\
         kortex_revision: {}\nkortex_origin: {ORIGIN}\n",
        yaml_quote(&note.key),
        yaml_quote(&note.kind),
        r.revision
    );
    let _ = write!(s, "tags:\n  - {TAG_ADDITION}\n  - {TAG_NOTE}\n---\n\n");
    let _ = writeln!(s, "# {}\n", md_escape(&r.title));
    let _ = writeln!(
        s,
        "> [!note] Nota gestionada por Kortex (`knowledge_note_put`), revisión {}, escrita a pedido del \
         usuario; sin evidencia verificada.",
        r.revision
    );
    if !r.markdown.trim().is_empty() {
        s.push('\n');
        s.push_str(&r.markdown);
        if !r.markdown.ends_with('\n') {
            s.push('\n');
        }
    }
    if !anchors.is_empty() {
        let _ = writeln!(s, "\n## Relaciones\n");
        for (l, anchor) in anchors {
            let target = anchor.strip_suffix(".md").unwrap_or(anchor);
            let _ = writeln!(s, "- {} → [[{target}]] ({})", md_escape(&l.kind), md_escape(&l.to));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(archived: bool, links: Vec<Link>) -> Note {
        Note {
            key: "mat1/nota/\"x\"".into(),
            kind: "nota".into(),
            path: "Kortex/mat1/Notas/x.md".into(),
            latest: 2,
            archived,
            published_revision: None,
            published_sha256: None,
            revision: Revision {
                revision: 2,
                title: "[[Robo]] #tag\n---".into(),
                markdown: "Texto *propio* con [[Otra nota]].".into(),
                archived,
                links,
                origin: ORIGIN.into(),
                created_at: 0,
            },
        }
    }

    #[test]
    fn rendering_escapes_metadata_and_keeps_authored_markdown() {
        let l = Link { kind: "usa|x".into(), to: "mat1/p1".into() };
        let n = render_note("mat1", &note(false, vec![l.clone()]), &[(l, "Cursos/Parcial 1.md".into())]);
        assert!(n.contains("kortex_id: \"mat1/nota/\\\"x\\\"\"\nkortex_entity_kind: \"nota\"\nkortex_revision: 2\n"), "{n}");
        assert!(n.contains("tags:\n  - kortex/aporte\n  - kortex/nota\n---\n"), "{n}");
        assert!(n.contains("# \\[\\[Robo\\]\\] \\#tag ---\n"), "{n}");
        assert!(n.contains("\nTexto *propio* con [[Otra nota]].\n"), "{n}");
        assert!(n.contains("- usa\\|x → [[Cursos/Parcial 1]] (mat1/p1)\n"), "{n}");
        assert_eq!(n.matches("\n---\n").count(), 1, "{n}");
        assert_eq!(crate::knowledge_note::parse_frontmatter_ids(&n), Some(vec![Some("mat1/nota/\"x\"".into())]));

    }

    #[test]
    fn request_validation_and_defaults() {
        let req = |links: Vec<Link>| PutRequest {
            vault: "mat1".into(),
            key: "mat1/n".into(),
            links: Some(links),
            ..PutRequest::default()
        };
        let l = |k: &str, t: &str| Link { kind: k.into(), to: t.into() };
        assert!(validate(&req(vec![l("a", "mat1/x"), l("a", "mat1/x")])).unwrap_err().to_string().contains("duplicate"));
        assert!(validate(&req(vec![l("a", "mat1/n")])).unwrap_err().to_string().contains("itself"));
        assert!(validate(&req((0..=MAX_LINKS).map(|i| l("a", &format!("t{i}"))).collect())).is_err());
        assert!(check_markdown("a\r\nb").is_err() && check_markdown("a\n\tb").is_ok());
        assert!(check_markdown(&"x".repeat(MAX_MARKDOWN_BYTES + 1)).is_err());

        // As read from SQLite: links sorted by (kind, to).
        let base = note(false, vec![l("a", "mat1/x"), l("b", "mat1/y")]).revision;
        let keep = Desired::from(Some(&base), &PutRequest::default()).unwrap();
        assert_eq!(keep, Desired::of(&base));
        let archive = PutRequest { archived: Some(true), ..PutRequest::default() };
        assert!(Desired::from(Some(&base), &archive).unwrap().links.is_empty());
        let bad = PutRequest { archived: Some(true), links: Some(vec![l("a", "mat1/x")]), ..PutRequest::default() };
        assert!(Desired::from(Some(&base), &bad).is_err());
        let relinked = Desired::from(Some(&base), &req(vec![l("z", "mat1/z"), l("a", "mat1/a")])).unwrap();
        assert_eq!(relinked.links, vec![l("a", "mat1/a"), l("z", "mat1/z")]);
        assert!(Desired::from(None, &PutRequest::default()).is_err());
    }
}
