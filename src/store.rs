//! SQLite persistence and FTS5 lexical search.

use std::path::Path;

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::chunk::Chunk;

pub const SCHEMA_VERSION: i64 = 4;

/// Ordered migrations: entry `i` upgrades a vault from version `i` to `i + 1`.
/// Shipped entries are frozen; change the schema only by appending.
const MIGRATIONS: &[&str] = &[SCHEMA_V1, SCHEMA_V2, SCHEMA_V3, SCHEMA_V4];

/// v4: Kortex-managed, versioned notes (see `managed_note.rs`). Purely
/// additive: new nullable/defaulted columns and new tables; no existing row,
/// index, trigger or FTS content changes.
///
/// - `kg_entities.archived_at` / `kg_relations.retired_at`: NULL while
///   active. Archiving or retiring never deletes a row, so evidence and
///   history stay attached; current reads filter them out.
/// - `kg_relations.managed`: 1 only for relations written from the explicit
///   link list of a managed note; every legacy relation is 0 and is never
///   retired by a note update.
/// - `kg_notes`: one row per managed entity: its fixed vault-relative note
///   path, latest revision, and what was last published there (revision and
///   SHA-256 of the exact bytes). `revision <> published_revision` is the
///   pending projection.
/// - `kg_note_revisions` / `kg_note_links`: every revision's authored title,
///   Markdown, archive flag and outgoing link list, immutable (triggers).
const SCHEMA_V4: &str = r#"
ALTER TABLE kg_entities ADD COLUMN archived_at INTEGER;
ALTER TABLE kg_relations ADD COLUMN retired_at INTEGER;
ALTER TABLE kg_relations ADD COLUMN managed INTEGER NOT NULL DEFAULT 0 CHECK (managed IN (0, 1));

CREATE TABLE kg_notes (
    entity_id          INTEGER PRIMARY KEY REFERENCES kg_entities(id),
    path               TEXT NOT NULL UNIQUE CHECK (path <> ''),
    revision           INTEGER NOT NULL CHECK (revision >= 1),
    published_revision INTEGER CHECK (published_revision IS NULL OR published_revision >= 1),
    published_sha256   TEXT,
    created_at         INTEGER NOT NULL
);

CREATE TABLE kg_note_revisions (
    entity_id  INTEGER NOT NULL REFERENCES kg_notes(entity_id),
    revision   INTEGER NOT NULL CHECK (revision >= 1),
    title      TEXT NOT NULL CHECK (title <> ''),
    markdown   TEXT NOT NULL,
    archived   INTEGER NOT NULL CHECK (archived IN (0, 1)),
    origin     TEXT NOT NULL CHECK (origin IN ('user-requested')),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (entity_id, revision)
) WITHOUT ROWID;

CREATE TABLE kg_note_links (
    entity_id INTEGER NOT NULL,
    revision  INTEGER NOT NULL,
    kind      TEXT NOT NULL CHECK (kind <> ''),
    to_id     INTEGER NOT NULL REFERENCES kg_entities(id),
    PRIMARY KEY (entity_id, revision, kind, to_id),
    FOREIGN KEY (entity_id, revision) REFERENCES kg_note_revisions(entity_id, revision)
) WITHOUT ROWID;

CREATE TRIGGER kg_note_revisions_no_update BEFORE UPDATE ON kg_note_revisions BEGIN
    SELECT RAISE(ABORT, 'note revisions are immutable');
END;
CREATE TRIGGER kg_note_revisions_no_delete BEFORE DELETE ON kg_note_revisions BEGIN
    SELECT RAISE(ABORT, 'note revisions are never deleted');
END;
CREATE TRIGGER kg_note_links_no_update BEFORE UPDATE ON kg_note_links BEGIN
    SELECT RAISE(ABORT, 'note revisions are immutable');
END;
CREATE TRIGGER kg_note_links_no_delete BEFORE DELETE ON kg_note_links BEGIN
    SELECT RAISE(ABORT, 'note revisions are never deleted');
END;
"#;

/// Tables counted by [`preview_migration`], in report order.
const PREVIEW_TABLES: [&str; 8] = [
    "sources",
    "chunks",
    "kg_entities",
    "kg_relations",
    "kg_evidence",
    "kg_notes",
    "kg_note_revisions",
    "kg_note_links",
];

/// What migrating a vault would do, computed on an in-memory copy.
#[derive(Debug, Clone)]
pub struct MigrationPreview {
    pub from_version: i64,
    pub to_version: i64,
    /// `(table, rows before, rows after)`; `None` where the table does not exist.
    pub tables: Vec<(&'static str, Option<i64>, Option<i64>)>,
    /// First row of `PRAGMA integrity_check` on the migrated copy (`ok`).
    pub integrity: String,
    /// Rows of `PRAGMA foreign_key_check` on the migrated copy.
    pub foreign_key_violations: usize,
}

/// v3: persisted knowledge (see `knowledge.rs`). Purely additive: existing
/// tables, rows, triggers and the FTS index are untouched.
///
/// - Entities are identified by a caller-chosen `key`, stable within the
///   vault and independent of title, insertion order or export path.
/// - A relation is a directed `(from, kind, to)` triple; it is its own
///   identity, so many-to-many, several kinds between one pair, and
///   cross-links need no hierarchy or single parent.
/// - Evidence attaches to exactly one entity or relation, cites an indexed
///   source at the revision hash it was recorded against, and locates either
///   a PDF page or a 1-based line range. `basis` (declared/observed/inferred)
///   and `review` are independent; currency is derived by comparing
///   `kg_evidence.sha256` with `sources.sha256`, never stored. Sources are
///   referenced without cascade, so evidence rows are never deleted by a
///   source change.
const SCHEMA_V3: &str = r#"
CREATE TABLE kg_entities (
    id    INTEGER PRIMARY KEY,
    key   TEXT NOT NULL UNIQUE CHECK (key <> ''),
    kind  TEXT NOT NULL CHECK (kind <> ''),
    title TEXT NOT NULL CHECK (title <> '')
);

CREATE TABLE kg_relations (
    id      INTEGER PRIMARY KEY,
    from_id INTEGER NOT NULL REFERENCES kg_entities(id),
    kind    TEXT NOT NULL CHECK (kind <> ''),
    to_id   INTEGER NOT NULL REFERENCES kg_entities(id),
    UNIQUE (from_id, kind, to_id)
);
CREATE INDEX kg_relations_to ON kg_relations(to_id);

CREATE TABLE kg_evidence (
    id          INTEGER PRIMARY KEY,
    entity_id   INTEGER REFERENCES kg_entities(id),
    relation_id INTEGER REFERENCES kg_relations(id),
    source_id   INTEGER NOT NULL REFERENCES sources(id),
    sha256      TEXT NOT NULL,             -- source revision the citation was resolved against
    page        INTEGER,                   -- 1-based PDF page, or NULL for a line range
    start_line  INTEGER,                   -- 1-based, inclusive
    end_line    INTEGER,                   -- 1-based, inclusive
    basis       TEXT NOT NULL CHECK (basis IN ('declared', 'observed', 'inferred')),
    review      TEXT NOT NULL CHECK (review IN ('pending', 'accepted', 'rejected')),
    recorded_at INTEGER NOT NULL,          -- unix seconds
    CHECK ((entity_id IS NULL) <> (relation_id IS NULL)),
    -- typeof() = 'integer' excludes NULL (so the CHECK is never NULL, which SQLite
    -- accepts) and TEXT/REAL values that SQLite's cross-type ordering would pass:
    -- exactly a positive page, or a complete positive line range.
    CHECK ((typeof(page) = 'integer' AND page >= 1 AND start_line IS NULL AND end_line IS NULL)
        OR (page IS NULL AND typeof(start_line) = 'integer' AND typeof(end_line) = 'integer'
            AND start_line >= 1 AND end_line >= start_line))
);
CREATE UNIQUE INDEX kg_evidence_identity ON kg_evidence (
    coalesce(entity_id, 0), coalesce(relation_id, 0), source_id, sha256,
    coalesce(page, 0), coalesce(start_line, 0), coalesce(end_line, 0), basis
);
CREATE INDEX kg_evidence_entity ON kg_evidence(entity_id) WHERE entity_id IS NOT NULL;
CREATE INDEX kg_evidence_relation ON kg_evidence(relation_id) WHERE relation_id IS NOT NULL;
CREATE INDEX kg_evidence_source ON kg_evidence(source_id);
"#;

/// v2: PDF page provenance. NULL for .txt/.md chunks.
const SCHEMA_V2: &str =
    "ALTER TABLE chunks ADD COLUMN page INTEGER CHECK (page IS NULL OR page >= 1);";

const SCHEMA_V1: &str = r#"
CREATE TABLE sources (
    id          INTEGER PRIMARY KEY,
    path        TEXT NOT NULL UNIQUE,      -- canonical absolute path
    sha256      TEXT NOT NULL,             -- hash of the raw file bytes
    size_bytes  INTEGER NOT NULL,
    ingested_at INTEGER NOT NULL           -- unix seconds
);

CREATE TABLE chunks (
    id         INTEGER PRIMARY KEY,
    source_id  INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    ordinal    INTEGER NOT NULL,
    start_line INTEGER NOT NULL,           -- 1-based, inclusive
    end_line   INTEGER NOT NULL,           -- 1-based, inclusive
    text       TEXT NOT NULL,
    UNIQUE (source_id, ordinal)
);

-- External-content FTS index over chunks.text, kept in sync by triggers.
CREATE VIRTUAL TABLE chunks_fts USING fts5(
    text,
    content = 'chunks',
    content_rowid = 'id',
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TRIGGER chunks_ai AFTER INSERT ON chunks BEGIN
    INSERT INTO chunks_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER chunks_ad AFTER DELETE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;
CREATE TRIGGER chunks_au AFTER UPDATE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, text) VALUES ('delete', old.id, old.text);
    INSERT INTO chunks_fts(rowid, text) VALUES (new.id, new.text);
END;
"#;

/// Tokens of context returned around a match (FTS5 caps this at 64).
const SNIPPET_TOKENS: i64 = 48;

/// Hard cap on a returned excerpt, in Unicode scalar values (`char`s),
/// including any `…` truncation marks. Long tokens or runs of whitespace can
/// make a 48-token FTS5 snippet arbitrarily large; this bounds it.
pub const MAX_EXCERPT_CHARS: usize = 400;

/// Longest query accepted by agent- and export-facing interfaces (MCP
/// `search`, `obsidian export --highlight`), in Unicode scalar values.
/// JSON Schema `maxLength` counts the same unit.
pub const MAX_QUERY_CHARS: usize = 512;

/// Private highlight markers passed to `snippet()` so the first match can be
/// located when trimming; they are always stripped from the output.
const MATCH_OPEN: char = '\u{2}';
const MATCH_CLOSE: char = '\u{3}';
const ELLIPSIS: char = '…';

pub struct Store {
    pub(crate) conn: Connection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Updated,
    Unchanged,
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub excerpt: String,
    pub score: f64,
    /// 1-based page for PDF sources; `None` means cite by line range.
    pub page: Option<usize>,
}

impl SearchHit {
    /// `path#page=N` for PDFs, `path:start-end` for text/Markdown.
    pub fn citation(&self) -> String {
        match self.page {
            Some(page) => format!("{}#page={page}", self.path),
            None => format!("{}:{}-{}", self.path, self.start_line, self.end_line),
        }
    }
}

impl Store {
    /// Open (and initialise if new) the database at `path`.
    pub fn open(path: &Path) -> Result<Self> {
        let mut conn = Connection::open(path)
            .with_context(|| format!("opening database {}", path.display()))?;
        // Set first so every later lock (pragmas, migration) waits instead of failing.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        migrate(&mut conn)?;
        Ok(Self { conn })
    }

    /// Schema version of an existing database, read without writing.
    pub fn version_at(path: &Path) -> Result<i64> {
        let conn = open_source_read_only(path)?;
        supported_version(&conn)
    }

    /// Open an existing knowledge vault for reading without migration.
    /// Versions 3 and 4 can be used to link IDs; older schemas lack entities.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("opening database {} read-only", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version = supported_version(&conn)?;
        if version < 3 {
            bail!(
                "vault schema version {version} has no knowledge tables; run `kortex vault migrate` first"
            );
        }
        for table in PREVIEW_TABLES.iter().take(if version == 3 { 5 } else { PREVIEW_TABLES.len() }) {
            let found: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [*table],
                |r| r.get(0),
            )?;
            if !found {
                bail!("vault database {} has no table {table}; it is not a valid Kortex vault", path.display());
            }
        }
        Ok(Self { conn })
    }

    pub fn source_hash(&self, path: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT sha256 FROM sources WHERE path = ?1", [path], |r| r.get(0))
            .optional()?)
    }

    /// Insert or replace a source and all its chunks atomically.
    ///
    /// If `sha256` matches the stored hash nothing is written. Otherwise the
    /// old chunks (and their FTS rows, via triggers) are deleted and the new
    /// ones inserted in a single transaction.
    pub fn upsert_source(
        &mut self,
        path: &str,
        sha256: &str,
        size_bytes: u64,
        chunks: &[Chunk],
    ) -> Result<Change> {
        let tx = self.conn.transaction()?;
        let existing: Option<(i64, String)> = tx
            .query_row("SELECT id, sha256 FROM sources WHERE path = ?1", [path], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let now = unix_now();

        let (source_id, change) = match existing {
            Some((_, ref h)) if h == sha256 => return Ok(Change::Unchanged),
            Some((id, _)) => {
                tx.execute("DELETE FROM chunks WHERE source_id = ?1", [id])?;
                tx.execute(
                    "UPDATE sources SET sha256 = ?1, size_bytes = ?2, ingested_at = ?3 WHERE id = ?4",
                    params![sha256, size_bytes as i64, now, id],
                )?;
                (id, Change::Updated)
            }
            None => {
                tx.execute(
                    "INSERT INTO sources (path, sha256, size_bytes, ingested_at) VALUES (?1, ?2, ?3, ?4)",
                    params![path, sha256, size_bytes as i64, now],
                )?;
                (tx.last_insert_rowid(), Change::Added)
            }
        };

        {
            let mut ins = tx.prepare(
                "INSERT INTO chunks (source_id, ordinal, start_line, end_line, page, text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for c in chunks {
                ins.execute(params![
                    source_id,
                    c.ordinal as i64,
                    c.start_line as i64,
                    c.end_line as i64,
                    c.page.map(|p| p as i64),
                    c.text
                ])?;
            }
        }
        tx.commit()?;
        Ok(change)
    }

    /// Lexical search. Every whitespace-separated term must match (implicit AND);
    /// FTS5 operators in user input are treated as literal text.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let Some(fts_query) = to_fts_query(query) else {
            return Ok(Vec::new());
        };
        let mut stmt = self.conn.prepare(
            "SELECT s.path, c.start_line, c.end_line,
                    snippet(chunks_fts, 0, ?4, ?5, '…', ?3), chunks_fts.rank, c.page
             FROM chunks_fts
             JOIN chunks c ON c.id = chunks_fts.rowid
             JOIN sources s ON s.id = c.source_id
             WHERE chunks_fts MATCH ?1
             ORDER BY chunks_fts.rank, c.id
             LIMIT ?2",
        )?;
        let open = MATCH_OPEN.to_string();
        let close = MATCH_CLOSE.to_string();
        let rows = stmt.query_map(params![fts_query, limit as i64, SNIPPET_TOKENS, open, close], |r| {
            Ok(SearchHit {
                path: r.get(0)?,
                start_line: r.get::<_, i64>(1)? as usize,
                end_line: r.get::<_, i64>(2)? as usize,
                excerpt: bound_excerpt(&r.get::<_, String>(3)?, MAX_EXCERPT_CHARS),
                score: -r.get::<_, f64>(4)?,
                page: r.get::<_, Option<i64>>(5)?.map(|p| p as usize),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Paths of all indexed sources, in byte order (SQLite BINARY collation).
    /// Reads only the index; no source file is opened.
    pub fn source_paths(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT path FROM sources ORDER BY path")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Distinct PDF pages with indexed text for the source at `path`, sorted.
    /// Empty for text/Markdown sources (and for unknown paths).
    pub fn source_pages(&self, path: &str) -> Result<Vec<usize>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT c.page FROM chunks c JOIN sources s ON s.id = c.source_id
             WHERE s.path = ?1 AND c.page IS NOT NULL ORDER BY c.page",
        )?;
        let rows = stmt.query_map([path], |r| r.get::<_, i64>(0))?;
        Ok(rows.map(|r| r.map(|p| p as usize)).collect::<rusqlite::Result<_>>()?)
    }

    pub fn counts(&self) -> Result<(u64, u64)> {
        let s: i64 = self.conn.query_row("SELECT count(*) FROM sources", [], |r| r.get(0))?;
        let c: i64 = self.conn.query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))?;
        Ok((s as u64, c as u64))
    }
}

/// Apply the pending migrations in one immediate transaction.
fn migrate(conn: &mut Connection) -> Result<()> {
    // Fast path: an up-to-date vault takes no write lock.
    if supported_version(conn)? < SCHEMA_VERSION {
        // Several processes may reach this point at once. Take the write
        // lock up front, then re-read the version under it: only the first
        // process migrates; the others find nothing pending.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = supported_version(&tx)?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            tx.execute_batch(sql)
                .with_context(|| format!("migrating vault schema to version {}", i + 1))?;
        }
        if version < SCHEMA_VERSION {
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        tx.commit()?;
    }
    Ok(())
}

fn open_source_read_only(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("opening database {} read-only", path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

/// Rehearse the migration of the database at `path` without writing it:
/// the database is opened read-only, copied into memory with SQLite's
/// online backup API (a consistent snapshot, WAL included), and only the
/// copy is migrated and checked. Nothing is written to disk.
pub fn preview_migration(path: &Path) -> Result<MigrationPreview> {
    let src = open_source_read_only(path)?;
    let mut mem = Connection::open_in_memory()?;
    // An in-memory destination must have the source's page size.
    let page_size: i64 = src.pragma_query_value(None, "page_size", |r| r.get(0))?;
    mem.pragma_update(None, "page_size", page_size)?;
    let copy = rusqlite::backup::Backup::new(&src, &mut mem)
        .with_context(|| format!("starting the in-memory copy of {}", path.display()))?;
    let state = copy.step(-1).with_context(|| format!("copying {} into memory", path.display()))?;
    drop(copy);
    if state != rusqlite::backup::StepResult::Done {
        bail!("SQLite copy did not finish ({state:?}); retry when the vault is idle");
    }
    drop(src);
    mem.pragma_update(None, "foreign_keys", true)?;
    let from_version = supported_version(&mem)?;
    let before = table_counts(&mem)?;
    migrate(&mut mem).context("the migration failed on the in-memory copy; the vault was not touched")?;
    let after = table_counts(&mem)?;
    let integrity: String = mem.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    let mut stmt = mem.prepare("PRAGMA foreign_key_check")?;
    let mut rows = stmt.query([])?;
    let mut foreign_key_violations = 0usize;
    while rows.next()?.is_some() {
        foreign_key_violations += 1;
    }
    let to_version = supported_version(&mem)?;
    let tables = PREVIEW_TABLES
        .iter()
        .zip(before.into_iter().zip(after))
        .map(|(t, (b, a))| (*t, b, a))
        .collect();
    Ok(MigrationPreview { from_version, to_version, tables, integrity, foreign_key_violations })
}

fn table_counts(conn: &Connection) -> Result<Vec<Option<i64>>> {
    PREVIEW_TABLES
        .iter()
        .map(|t| {
            let exists: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [t],
                |r| r.get(0),
            )?;
            if !exists {
                return Ok(None);
            }
            Ok(Some(conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0))?))
        })
        .collect()
}

fn supported_version(conn: &Connection) -> Result<i64> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if !(0..=SCHEMA_VERSION).contains(&version) {
        bail!("unsupported vault schema version {version} (this build supports up to {SCHEMA_VERSION})");
    }
    Ok(version)
}

/// Quote each term so user input cannot inject FTS5 syntax.
fn to_fts_query(query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split_whitespace()
        .filter(|t| t.chars().any(char::is_alphanumeric))
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

/// Strip highlight markers and cap the excerpt at `max` chars (marks included).
///
/// When trimming, the window is centred on the first highlighted match so the
/// matching text is retained; `…` is added on each side that was cut. Works on
/// `char`s, so UTF-8 sequences are never split (grapheme clusters may be).
fn bound_excerpt(marked: &str, max: usize) -> String {
    debug_assert!(max >= 3);
    let mut plain: Vec<char> = Vec::with_capacity(marked.len());
    let mut open_at: Option<usize> = None;
    let mut first: Option<(usize, usize)> = None;
    for c in marked.chars() {
        match c {
            MATCH_OPEN => {
                if first.is_none() {
                    open_at = Some(plain.len());
                }
            }
            MATCH_CLOSE => {
                if first.is_none() {
                    first = open_at.map(|s| (s, plain.len()));
                }
            }
            _ => plain.push(c),
        }
    }
    if plain.len() <= max {
        return plain.into_iter().collect();
    }
    // Reserve room for an ellipsis on both sides.
    let width = max - 2;
    let (m_start, m_end) = first.unwrap_or((0, 0));
    let m_len = (m_end - m_start).min(width);
    let start = m_start
        .saturating_sub((width - m_len) / 2)
        .min(plain.len() - width);
    let end = start + width;

    let mut out = String::with_capacity(max * 4);
    if start > 0 {
        out.push(ELLIPSIS);
    }
    out.extend(&plain[start..end]);
    if end < plain.len() {
        out.push(ELLIPSIS);
    }
    out
}

pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(text: &str, line: usize) -> Chunk {
        Chunk { ordinal: 0, start_line: line, end_line: line, page: None, text: text.into() }
    }

    #[test]
    fn migrates_v1_in_place_and_keeps_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("k.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.execute_batch(
                "INSERT INTO sources VALUES (1, '/old.md', 'h', 1, 0);
                 INSERT INTO chunks (source_id, ordinal, start_line, end_line, text)
                 VALUES (1, 0, 3, 4, 'texto heredado');
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let mut s = Store::open(&db).unwrap();
        let hits = s.search("heredado", 10).unwrap();
        assert_eq!((hits[0].start_line, hits[0].end_line, hits[0].page), (3, 4, None));
        let v: i64 = s.conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);

        let pdf_chunk = Chunk { page: Some(2), ..chunk("pagina nueva", 1) };
        s.upsert_source("/n.pdf", "h2", 1, &[pdf_chunk]).unwrap();
        assert_eq!(s.search("nueva", 10).unwrap()[0].page, Some(2));
        drop(s);
        // Reopening an up-to-date vault is a no-op.
        assert_eq!(Store::open(&db).unwrap().counts().unwrap(), (2, 2));
    }

    /// A v3 vault built from exactly the shipped v1–v3 migrations: the
    /// preview reports v3 → v4 on an in-memory copy and leaves the file byte
    /// for byte; opening then migrates additively, keeping every row and id.
    #[test]
    fn v3_preview_is_read_only_and_migration_is_additive() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("k.db");
        {
            let conn = Connection::open(&db).unwrap();
            for sql in &MIGRATIONS[..3] {
                conn.execute_batch(sql).unwrap();
            }
            conn.execute_batch(
                "INSERT INTO sources VALUES (1, '/a.md', 'h', 1, 0);
                 INSERT INTO chunks (source_id, ordinal, start_line, end_line, text)
                 VALUES (1, 0, 1, 1, 'texto heredado');
                 INSERT INTO kg_entities (id, key, kind, title) VALUES (1, 'a', 'k', 'A'), (2, 'b', 'k', 'B');
                 INSERT INTO kg_relations (id, from_id, kind, to_id) VALUES (1, 1, 'r', 2);
                 INSERT INTO kg_evidence (entity_id, source_id, sha256, start_line, end_line, basis, review, recorded_at)
                 VALUES (1, 1, 'h', 1, 1, 'declared', 'accepted', 0);
                 PRAGMA user_version = 3;",
            )
            .unwrap();
        }
        let bytes = std::fs::read(&db).unwrap();
        let p = preview_migration(&db).unwrap();
        assert_eq!((p.from_version, p.to_version), (3, SCHEMA_VERSION));
        assert_eq!((p.integrity.as_str(), p.foreign_key_violations), ("ok", 0));
        let row = |t: &str| p.tables.iter().find(|r| r.0 == t).map(|r| (r.1, r.2)).unwrap();
        assert_eq!(row("kg_relations"), (Some(1), Some(1)));
        assert_eq!(row("kg_evidence"), (Some(1), Some(1)));
        assert_eq!(row("kg_notes"), (None, Some(0)));
        assert_eq!(std::fs::read(&db).unwrap(), bytes);
        assert_eq!(Store::version_at(&db).unwrap(), 3);
        assert!(Store::open_read_only(&db).is_ok());
        assert_eq!(std::fs::read(&db).unwrap(), bytes);

        let s = Store::open(&db).unwrap();
        assert_eq!(Store::version_at(&db).unwrap(), SCHEMA_VERSION);
        let rel: (i64, i64, Option<i64>) = s
            .conn
            .query_row("SELECT id, managed, retired_at FROM kg_relations", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(rel, (1, 0, None));
        assert_eq!(s.search("heredado", 10).unwrap().len(), 1);
        assert_eq!(s.relations_of("a").unwrap().len(), 1);
        // Stored revisions can be neither rewritten nor deleted.
        s.conn
            .execute_batch(
                "INSERT INTO kg_notes VALUES (1, 'n.md', 1, NULL, NULL, 0);
                 INSERT INTO kg_note_revisions VALUES (1, 1, 'A', 'x', 0, 'user-requested', 0);",
            )
            .unwrap();
        assert!(s.conn.execute("UPDATE kg_note_revisions SET markdown = 'y'", []).is_err());
        assert!(s.conn.execute("DELETE FROM kg_note_revisions", []).is_err());
    }

    /// The v3 locator CHECK must be false (not NULL) for malformed rows, at
    /// the SQLite level, independently of the Rust validation.
    #[test]
    fn evidence_locator_check_rejects_partial_nulls() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("k.db")).unwrap();
        s.conn
            .execute_batch(
                "INSERT INTO sources VALUES (1, '/a.md', 'h', 1, 0);
                 INSERT INTO kg_entities (id, key, kind, title) VALUES (1, 'e', 'k', 'E');",
            )
            .unwrap();
        let insert = |page: Option<i64>, start: Option<i64>, end: Option<i64>| {
            s.conn.execute(
                "INSERT INTO kg_evidence (entity_id, source_id, sha256, page, start_line, end_line,
                                          basis, review, recorded_at)
                 VALUES (1, 1, 'h', ?1, ?2, ?3, 'declared', 'pending', 0)",
                params![page, start, end],
            )
        };
        for (page, start, end) in [
            (None, None, None),
            (None, Some(1), None),
            (None, None, Some(1)),
            (Some(0), None, None),
            (Some(1), Some(1), Some(1)),
            (None, Some(0), Some(1)),
            (None, Some(2), Some(1)),
        ] {
            let err = insert(page, start, end).unwrap_err();
            assert!(err.to_string().contains("CHECK constraint failed"), "{page:?} {start:?} {end:?}: {err}");
        }
        // Non-integer values: non-numeric text and a fractional real in each locator column.
        for (page, start, end) in [
            ("'x'", "NULL", "NULL"),
            ("1.5", "NULL", "NULL"),
            ("NULL", "'x'", "2"),
            ("NULL", "1.5", "2"),
            ("NULL", "1", "'x'"),
            ("NULL", "1", "2.5"),
        ] {
            let sql = format!(
                "INSERT INTO kg_evidence (entity_id, source_id, sha256, page, start_line, end_line,
                                          basis, review, recorded_at)
                 VALUES (1, 1, 'h', {page}, {start}, {end}, 'declared', 'pending', 0)"
            );
            let err = s.conn.execute(&sql, []).unwrap_err();
            assert!(err.to_string().contains("CHECK constraint failed"), "{page} {start} {end}: {err}");
        }
        let n: i64 = s.conn.query_row("SELECT count(*) FROM kg_evidence", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
        // Well-formed locators are accepted.
        insert(Some(1), None, None).unwrap();
        insert(None, Some(1), Some(1)).unwrap();
        insert(None, Some(1), Some(3)).unwrap();
    }

    #[test]
    fn rejects_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("k.db");
        Connection::open(&db).unwrap().pragma_update(None, "user_version", 99).unwrap();
        assert!(Store::open(&db).is_err());
    }

    #[test]
    fn replace_is_atomic_and_reindexes() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(&dir.path().join("k.db")).unwrap();
        assert_eq!(s.upsert_source("/a.md", "h1", 3, &[chunk("old banana", 1)]).unwrap(), Change::Added);
        assert_eq!(s.upsert_source("/a.md", "h1", 3, &[chunk("old banana", 1)]).unwrap(), Change::Unchanged);
        assert_eq!(s.search("banana", 10).unwrap().len(), 1);
        assert_eq!(s.upsert_source("/a.md", "h2", 3, &[chunk("new cherry", 2)]).unwrap(), Change::Updated);
        assert!(s.search("banana", 10).unwrap().is_empty());
        let hits = s.search("cherry", 10).unwrap();
        assert_eq!((hits.len(), hits[0].start_line), (1, 2));
        assert_eq!(s.counts().unwrap(), (1, 1));
    }

    #[test]
    fn query_syntax_is_literal() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(&dir.path().join("k.db")).unwrap();
        s.upsert_source("/a.md", "h", 1, &[chunk("x-ray AND \"quoted\" NEAR(", 1)]).unwrap();
        assert_eq!(s.search("x-ray", 10).unwrap().len(), 1);
        assert_eq!(s.search("AND NEAR(", 10).unwrap().len(), 1);
        assert_eq!(s.search("\"quoted", 10).unwrap().len(), 1);
        assert!(s.search("  -- ", 10).unwrap().is_empty());
    }

    #[test]
    fn diacritics_are_folded() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(&dir.path().join("k.db")).unwrap();
        s.upsert_source("/a.md", "h", 1, &[chunk("La derivación de funciones", 1)]).unwrap();
        assert_eq!(s.search("derivacion", 10).unwrap().len(), 1);
    }

    fn marked(before: &str, m: &str, after: &str) -> String {
        format!("{before}{MATCH_OPEN}{m}{MATCH_CLOSE}{after}")
    }

    #[test]
    fn excerpt_short_is_unchanged_without_markers() {
        assert_eq!(bound_excerpt(&marked("a ", "b", " c"), 10), "a b c");
    }

    #[test]
    fn excerpt_is_capped_unicode_safe_and_keeps_match() {
        let long = marked(&"ñandú ".repeat(200), "objetivo", &" é".repeat(500));
        let out = bound_excerpt(&long, MAX_EXCERPT_CHARS);
        assert_eq!(out.chars().count(), MAX_EXCERPT_CHARS);
        assert!(out.contains("objetivo"));
        assert!(out.starts_with(ELLIPSIS) && out.ends_with(ELLIPSIS));
        assert!(!out.contains(MATCH_OPEN) && !out.contains(MATCH_CLOSE));
    }

    #[test]
    fn excerpt_match_at_edges() {
        let start = bound_excerpt(&marked("", "inicio", &"x".repeat(1000)), 50);
        assert!(start.starts_with("inicio") && start.ends_with(ELLIPSIS));
        assert_eq!(start.chars().count(), 49); // only one mark needed
        let end = bound_excerpt(&marked(&"x".repeat(1000), "final", ""), 50);
        assert!(end.ends_with("final") && end.starts_with(ELLIPSIS));
        // A match longer than the budget is cut but still leads the window.
        let huge = bound_excerpt(&marked("pre ", &"m".repeat(1000), ""), 50);
        assert!(huge.chars().count() <= 50);
        assert!(huge.trim_start_matches(ELLIPSIS).starts_with('m'));
    }

    #[test]
    fn search_caps_excerpt_for_long_line() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(&dir.path().join("k.db")).unwrap();
        let line = format!(
            "{} {}palabraclave{} {}",
            "alfa".repeat(1000),
            " ".repeat(3000),
            " ".repeat(3000),
            "ñandú".repeat(1000)
        );
        s.upsert_source("/a.txt", "h", 1, &[chunk(&line, 7)]).unwrap();
        let hits = s.search("palabraclave", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].excerpt.chars().count() <= MAX_EXCERPT_CHARS);
        assert!(hits[0].excerpt.contains("palabraclave"));
        assert_eq!((hits[0].path.as_str(), hits[0].start_line, hits[0].end_line), ("/a.txt", 7, 7));
    }
}
