//! One knowledge addition, asked for directly by the user through
//! `kortex mcp --write-vault VAULT --obsidian VAULT_DIR` (`knowledge_add`):
//! persisted in SQLite (the truth) and projected to one Obsidian note.
//!
//! - **Binding.** The vault and the Obsidian root are fixed when the server
//!   starts ([`WriteBinding::new`]); no path ever comes from a tool call.
//! - **Additions only.** One entity and at most one relation from it to an
//!   existing entity, through [`Store::record_additions`] (one transaction,
//!   schema unchanged). Nothing is deleted, renamed, retitled or reviewed;
//!   no evidence is declared, so the new item has no verified support.
//! - **Projection.** `Kortex/<vault>/Grafo/<name from key>-<hash>.md`, written
//!   with the existing no-clobber publication. An existing note must be
//!   byte-identical (checked before SQLite is touched), so human edits are
//!   never replaced. `.obsidian/graph.json` only gains the
//!   `tag:#kortex/aporte` color group.
//! - **Link target.** The note of `link_to` is found by its exact
//!   `kortex_id` in a bounded frontmatter prefix of the vault's `.md` files;
//!   missing or ambiguous targets are errors before anything is written.
//! - **Partial failure.** If publishing fails after the SQLite commit, the
//!   report says so; repeating the same call is an SQLite no-op that
//!   completes the note.

use std::fmt::Write as _;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use walkdir::WalkDir;

use crate::build::resolve_with_existing_prefix;
use crate::ingest::sha256_hex;
use crate::knowledge::{
    check_name, check_title, EvidenceView, KnowledgeBatch, NewEntity, RelationKey, Support, Target,
};
use crate::obsidian::{md_escape, Outcome};
use crate::obsidian_map::{self, validate_title, GraphStyle, Plan, PlannedNote, StyleOutcome, KORTEX_DIR};
use crate::store::Store;
use crate::vault;

/// Folder for added items, under `Kortex/<vault>/`.
pub const GRAPH_DIR: &str = "Grafo";
pub const TAG_ADDITION: &str = "kortex/aporte";
/// The only color group this projection adds to `.obsidian/graph.json`.
pub const COLOR_GROUPS: [(&str, u32); 1] = [("tag:#kortex/aporte", 0xF06292)]; // soft pink

/// Bytes read from the start of each note when looking for `kortex_id`.
pub const MAX_FRONTMATTER_BYTES: u64 = 8 * 1024;
/// Markdown files inspected per lookup; more is an error, not a partial answer.
pub const MAX_NOTES_SCANNED: usize = 50_000;
const MAX_DEPTH: usize = 32;
/// Characters that would break a `[[…]]` wikilink or change its meaning.
const WIKILINK_UNSAFE: &str = "[]|#^\\";

/// The vault and Obsidian root a writable server is bound to.
#[derive(Debug, Clone)]
pub struct WriteBinding {
    pub(crate) vault: String,
    /// Canonical root of the Obsidian vault.
    pub(crate) obsidian: PathBuf,
    /// Canonical data directory.
    pub(crate) data_dir: PathBuf,
}

/// What the caller asked to add.
#[derive(Debug, Clone)]
pub struct AddRequest {
    pub vault: String,
    pub key: String,
    pub kind: String,
    pub title: String,
    /// `(relation kind, existing entity key)`.
    pub link: Option<(String, String)>,
}

#[derive(Debug)]
pub struct AddReport {
    /// Path of the projected note, relative to the Obsidian root.
    pub note: String,
    pub entity_added: bool,
    pub support: Support,
    /// The relation, whether it was added now, and its support.
    pub relation: Option<(RelationKey, bool, Support)>,
    /// Note of the link target, relative to the Obsidian root.
    pub anchor: Option<String>,
    /// SQLite is committed either way; this is the Obsidian side.
    pub published: Result<(Outcome, Option<StyleOutcome>)>,
}

impl WriteBinding {
    /// Check the binding once, at server start: a valid, existing vault whose
    /// name is a safe folder name; an existing Obsidian vault root (a
    /// directory holding a real `.obsidian` directory, not a symlink); and
    /// write targets outside the data directory and the source folders.
    pub fn new(data_dir: &Path, vault_name: &str, obsidian: &Path) -> Result<Self> {
        vault::validate_name(vault_name)?;
        validate_title(vault_name, "--write-vault")
            .with_context(|| format!("vault name {vault_name:?} cannot be used as an Obsidian folder name"))?;
        let store = vault::open(data_dir, vault_name)?;
        let data_dir = data_dir
            .canonicalize()
            .with_context(|| format!("resolving the data directory {}", data_dir.display()))?;
        let root = obsidian
            .canonicalize()
            .with_context(|| format!("--obsidian {} is not accessible", obsidian.display()))?;
        if !root.is_dir() {
            bail!("--obsidian {} is not a directory", root.display());
        }
        let settings = root.join(".obsidian");
        match fs::symlink_metadata(&settings) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => bail!(
                "--obsidian {}: .obsidian is not a real directory (symlink or file); not an Obsidian vault",
                root.display()
            ),
            Err(e) if e.kind() == ErrorKind::NotFound => bail!(
                "--obsidian {} is not an Obsidian vault (no .obsidian folder); open it once in Obsidian first",
                root.display()
            ),
            Err(e) => return Err(e).with_context(|| format!("checking {}", settings.display())),
        }
        let binding = WriteBinding { vault: vault_name.to_string(), obsidian: root, data_dir };
        binding.check_targets(&store)?;
        Ok(binding)
    }

    pub fn vault(&self) -> &str {
        &self.vault
    }

    pub fn obsidian(&self) -> &Path {
        &self.obsidian
    }

    fn graph_dir_rel(&self) -> String {
        format!("{KORTEX_DIR}/{}/{GRAPH_DIR}", self.vault)
    }

    /// Every location a publication may create or write must resolve
    /// (symlinks included) inside the Obsidian root, outside the data
    /// directory, and outside the folder of every indexed source. Rechecked
    /// on each call, since sources can be ingested while the server runs.
    pub(crate) fn check_targets(&self, store: &Store) -> Result<()> {
        let kortex = self.obsidian.join(KORTEX_DIR);
        let settings = self.obsidian.join(".obsidian");
        let targets = [
            kortex.clone(),
            kortex.join(&self.vault),
            self.obsidian.join(self.graph_dir_rel()),
            self.obsidian.join(crate::managed_note::notes_dir_rel(&self.vault)),
            settings.clone(),
            settings.join("graph.json"),
        ];
        let sources = store.source_paths()?;
        for t in &targets {
            let real = resolve_with_existing_prefix(t).with_context(|| format!("resolving {}", t.display()))?;
            if !real.starts_with(&self.obsidian) {
                bail!("{} resolves outside the Obsidian vault ({}); nothing was written", t.display(), real.display());
            }
            if real.starts_with(&self.data_dir) || self.data_dir.starts_with(&real) {
                bail!(
                    "{} overlaps the Kortex data directory {}; nothing was written",
                    t.display(),
                    self.data_dir.display()
                );
            }
            if let Some(src) = sources
                .iter()
                .find(|s| Path::new(s.as_str()).parent().is_some_and(|parent| real.starts_with(parent)))
            {
                bail!(
                    "{} is inside the folder of the indexed source {src}; Kortex never writes into sources. \
                     Nothing was written",
                    t.display()
                );
            }
        }
        Ok(())
    }

    /// Validate everything (arguments, SQLite state, link target note,
    /// destination note and graph settings) without writing; then commit the
    /// additions to SQLite; then publish. An `Err` means nothing was
    /// written. After the commit, a publication failure is returned in
    /// [`AddReport::published`].
    pub fn add(&self, req: &AddRequest) -> Result<AddReport> {
        if req.vault != self.vault {
            bail!("this server writes only to vault {:?}; nothing was written", self.vault);
        }
        check_name("key", &req.key)?;
        check_name("kind", &req.kind)?;
        check_title(&req.title)?;
        if let Some((rel_kind, to)) = &req.link {
            check_name("relation_kind", rel_kind)?;
            check_name("link_to", to)?;
            if *to == req.key {
                bail!("`link_to` must name another, existing entity");
            }
        }
        let mut store = vault::open(&self.data_dir, &self.vault)?;
        self.check_targets(&store)?;

        // Early, readable refusals; the transaction re-checks kind and title.
        if store.is_managed_note(&req.key)? {
            bail!(
                "entity {:?} is a Kortex-managed note; change it with knowledge_note_put. Nothing was written",
                req.key
            );
        }
        if let Some(e) = store.entity(&req.key)? {
            if e.kind != req.kind || e.title != req.title {
                bail!(
                    "entity {:?} already exists with kind {:?} and title {:?}; knowledge_add never changes \
                     them. Nothing was written",
                    req.key,
                    e.kind,
                    e.title
                );
            }
            if store.evidence_for_bounded(&Target::Entity(req.key.clone()), EvidenceView::History, 0)?.more {
                bail!(
                    "entity {:?} already has source evidence; knowledge_add only projects new, unverified \
                     items. Use knowledge_get to read it. Nothing was written",
                    req.key
                );
            }
        }
        let (relation, anchor) = match &req.link {
            None => (None, None),
            Some((rel_kind, to)) => {
                if store.entity(to)?.is_none() {
                    bail!("`link_to` entity {to:?} does not exist in vault {:?}; nothing was written", self.vault);
                }
                if store.entity_archived(to)? {
                    bail!("`link_to` entity {to:?} is archived; nothing was written");
                }
                let rk = RelationKey::new(&req.key, rel_kind, to);
                if store.relation(&rk)?.is_some()
                    && store.evidence_for_bounded(&Target::Relation(rk.clone()), EvidenceView::History, 0)?.more
                {
                    bail!("relation {:?} -{rel_kind}-> {to:?} already has source evidence; nothing was written", req.key);
                }
                let anchor = find_anchor(&self.obsidian, to)?;
                (Some(rk), Some(anchor))
            }
        };

        let note = format!("{}/{}", self.graph_dir_rel(), note_filename(&req.key));
        let content = render_note(&self.vault, req, anchor.as_deref());
        let plan = Plan {
            title: req.title.clone(),
            dirs: vec![
                KORTEX_DIR.to_string(),
                format!("{KORTEX_DIR}/{}", self.vault),
                self.graph_dir_rel(),
            ],
            notes: vec![PlannedNote { rel: note.clone(), content }],
            links: Vec::new(),
        };
        let style = GraphStyle::colors(&COLOR_GROUPS);
        obsidian_map::check_publish(&self.obsidian, &plan, Some(&style))
            .context("the Obsidian note cannot be published; nothing was written")?;

        let batch = KnowledgeBatch {
            entities: vec![NewEntity { key: req.key.clone(), kind: req.kind.clone(), title: req.title.clone() }],
            relations: relation.iter().cloned().collect(),
            evidence: Vec::new(),
        };
        let report = store.record_additions(&batch).context("rejected; nothing was written")?;
        let readback = "saved in SQLite; confirmation could not be read. Retry the same addition to publish the note";
        let support = store.entity(&req.key).context(readback)?.map(|e| e.support).unwrap_or_default();
        let relation = match relation {
            Some(rk) => {
                let s = store.relation(&rk).context(readback)?.map(|r| r.support).unwrap_or_default();
                Some((rk, report.relations_added == 1, s))
            }
            None => None,
        };

        let published = obsidian_map::publish(&self.obsidian, &plan, Some(&style)).and_then(|p| {
            let outcome = p.notes.first().map(|(_, o)| *o).ok_or_else(|| anyhow!("no note was published"))?;
            Ok((outcome, p.style.map(|(_, s)| s)))
        });
        Ok(AddReport {
            note,
            entity_added: report.entities_added == 1,
            support,
            relation,
            anchor,
            published,
        })
    }
}

pub(crate) fn note_filename(key: &str) -> String {
    let label: String = key
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .chars()
        .take(40)
        .map(|c| if c.is_alphanumeric() || c == '-' { c } else { '-' })
        .collect();
    let label = label.trim_matches('-');
    let label = if label.is_empty() { "aporte" } else { label };
    format!("{label}-{}.md", &sha256_hex(key.as_bytes())[..16])
}

/// Deterministic note for one addition. All user text is escaped: YAML
/// double quotes in the frontmatter, [`md_escape`] in the body. The anchor
/// is a vault-relative path already checked by [`find_anchor`].
pub fn render_note(vault: &str, req: &AddRequest, anchor: Option<&str>) -> String {
    let mut s = String::new();
    // `vault` is validated to [A-Za-z0-9._-].
    let _ = write!(
        s,
        "---\ngenerated_by: kortex\nkortex_vault: \"{vault}\"\nkortex_id: {}\nkortex_entity_kind: {}\n\
         tags:\n  - {TAG_ADDITION}\n---\n\n",
        yaml_quote(&req.key),
        yaml_quote(&req.kind),
    );
    let _ = writeln!(s, "# {}\n", md_escape(&req.title));
    let _ = writeln!(
        s,
        "> [!note] Aporte agregado con Kortex (`knowledge_add`) a pedido del usuario.\n"
    );
    let _ = writeln!(s, "- Clave: {}", md_escape(&req.key));
    let _ = writeln!(s, "- Tipo: {}", md_escape(&req.kind));
    let _ = writeln!(s, "- Estado: sin evidencia verificada");
    if let (Some((rel_kind, to)), Some(anchor)) = (&req.link, anchor) {
        let target = anchor.strip_suffix(".md").unwrap_or(anchor);
        let _ = writeln!(s, "\n## Relaciones\n");
        let _ = writeln!(
            s,
            "- {} → [[{target}]] ({}), sin evidencia verificada",
            md_escape(rel_kind),
            md_escape(to)
        );
    }
    s
}

/// YAML double-quoted scalar: `"` and `\` escaped, control and line/format
/// separator characters as `\uXXXX`.
pub fn yaml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{FEFF}') => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The one note under `root` whose frontmatter has `kortex_id` equal to
/// `key`, as a `/`-separated path relative to `root`.
///
/// Walks only `.md` files, without following symlinks and skipping hidden
/// files and directories (`.obsidian`, `.trash`, …). Only the first
/// [`MAX_FRONTMATTER_BYTES`] of each file are read; the frontmatter must
/// start the file and close within them. Errors: no match, several notes
/// (or one note with several `kortex_id`) matching, a match whose path is
/// not safe inside a wikilink, an unreadable directory or file, or more than
/// [`MAX_NOTES_SCANNED`] notes.
pub fn find_anchor(root: &Path, key: &str) -> Result<String> {
    let scan = scan_kortex_ids(root).context("the `link_to` note was not resolved")?;
    anchor_in(&scan, key)
}

/// [`find_anchor`] on an existing scan, so several keys share one walk.
pub(crate) fn anchor_in(scan: &IdScan, key: &str) -> Result<String> {
    let unchecked = scan.unchecked;
    let mut found = Vec::new();
    let mut unparsed = 0usize;
    for (rel, ids) in &scan.notes {
        if ids.iter().any(|v| v.as_deref() == Some(key)) {
            if ids.len() > 1 {
                bail!("note {rel} has several `kortex_id` entries; the `link_to` note is ambiguous");
            }
            found.push(rel.clone());
        } else if ids.iter().any(Option::is_none) {
            unparsed += 1;
        }
    }
    match found.as_slice() {
        [] => {
            let mut hint = String::new();
            if unparsed > 0 {
                let _ = write!(hint, "; {unparsed} note(s) have a `kortex_id` Kortex could not read");
            }
            if unchecked > 0 {
                let _ = write!(
                    hint,
                    "; {unchecked} note(s) have frontmatter longer than {MAX_FRONTMATTER_BYTES} bytes, not inspected"
                );
            }
            bail!("no note in the Obsidian vault has `kortex_id: {key}` in its frontmatter{hint}; nothing was written")
        }
        [one] => {
            if one.chars().any(|c| c.is_control() || WIKILINK_UNSAFE.contains(c)) {
                bail!("note {one:?} cannot be linked safely (its path contains one of {WIKILINK_UNSAFE}); nothing was written");
            }
            Ok(one.clone())
        }
        many => {
            let shown: Vec<&str> = many.iter().take(5).map(String::as_str).collect();
            bail!(
                "{} notes have `kortex_id: {key}` ({}{}); the `link_to` note is ambiguous, nothing was written",
                many.len(),
                shown.join(", "),
                if many.len() > 5 { ", …" } else { "" }
            )
        }
    }
}

/// Every note under `root` whose frontmatter declares `kortex_id`.
pub(crate) struct IdScan {
    /// `/`-separated path relative to `root`, in walk order (by file name),
    /// and its `kortex_id` values (`None` for one that cannot be read).
    pub notes: Vec<(String, Vec<Option<String>>)>,
    /// Notes whose frontmatter does not close within [`MAX_FRONTMATTER_BYTES`].
    pub unchecked: usize,
}

/// The walk of [`find_anchor`]: `.md` files only, symlinks never followed,
/// hidden files and folders skipped, at most [`MAX_NOTES_SCANNED`] notes.
pub(crate) fn scan_kortex_ids(root: &Path) -> Result<IdScan> {
    let mut scan = IdScan { notes: Vec::new(), unchecked: 0 };
    let mut scanned = 0usize;
    let mut it = WalkDir::new(root).follow_links(false).max_depth(MAX_DEPTH).sort_by_file_name().into_iter();
    while let Some(entry) = it.next() {
        let entry = entry.context("reading the Obsidian vault while looking for `kortex_id` notes")?;
        if entry.depth() == 0 {
            continue;
        }
        let ft = entry.file_type();
        let name = entry.file_name().to_str();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if name.map_or(true, |n| n.starts_with('.')) {
                it.skip_current_dir();
            }
            continue;
        }
        let Some(name) = name else { continue };
        if !ft.is_file() || name.starts_with('.') || !name.ends_with(".md") {
            continue;
        }
        scanned += 1;
        if scanned > MAX_NOTES_SCANNED {
            bail!("the Obsidian vault has more than {MAX_NOTES_SCANNED} notes; the `kortex_id` lookup stopped");
        }
        match frontmatter_ids(entry.path())? {
            None => scan.unchecked += 1,
            Some(ids) if ids.is_empty() => {}
            Some(ids) => scan.notes.push((relative(root, entry.path())?, ids)),
        }
    }
    Ok(scan)
}

fn relative(root: &Path, path: &Path) -> Result<String> {
    let rel = path.strip_prefix(root).map_err(|_| anyhow!("{} is outside the vault", path.display()))?;
    let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
    parts
        .map(|p| p.join("/"))
        .ok_or_else(|| anyhow!("note path {} is not valid UTF-8", path.display()))
}

/// `kortex_id` values of the frontmatter (`None` for one that cannot be
/// read), or `None` if the frontmatter does not close within the bound.
/// A file without frontmatter has no ids.
fn frontmatter_ids(path: &Path) -> Result<Option<Vec<Option<String>>>> {
    let mut buf = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(MAX_FRONTMATTER_BYTES).read_to_end(&mut buf))
        .with_context(|| format!("reading {}", path.display()))?;
    let text = match std::str::from_utf8(&buf) {
        Ok(t) => t,
        // A multi-byte character cut by the bound, or a non-UTF-8 file.
        Err(e) => std::str::from_utf8(&buf[..e.valid_up_to()]).unwrap_or_default(),
    };
    // A file read to its end has no cut line: its last line is complete.
    if (buf.len() as u64) < MAX_FRONTMATTER_BYTES && !text.ends_with('\n') {
        return Ok(parse_frontmatter_ids(&format!("{text}\n")));
    }
    Ok(parse_frontmatter_ids(text))
}

/// See [`frontmatter_ids`]. Only top-level `kortex_id:` lines count.
pub fn parse_frontmatter_ids(text: &str) -> Option<Vec<Option<String>>> {
    let mut lines = text.split('\n');
    if lines.next().map(|l| l.trim_end_matches('\r')) != Some("---") {
        return Some(Vec::new());
    }
    let mut ids = Vec::new();
    let mut closed = false;
    // The last piece may be a line cut by the bound; it only counts if
    // followed by a newline, i.e. if it is not the last piece.
    let pieces: Vec<&str> = lines.collect();
    let complete = pieces.len().saturating_sub(1);
    for line in &pieces[..complete] {
        let line = line.trim_end_matches('\r');
        if line == "---" || line == "..." {
            closed = true;
            break;
        }
        if let Some(rest) = line.strip_prefix("kortex_id:") {
            if rest.is_empty() || rest.starts_with([' ', '\t']) {
                ids.push(parse_yaml_scalar(rest));
            }
        }
    }
    closed.then_some(ids)
}

/// The small YAML scalar subset used for `kortex_id`: double-quoted (as
/// written by [`yaml_quote`], plus `\/ \n \t`), single-quoted, or a plain
/// scalar such as `course/partial-1`. A trailing ` # comment` is allowed.
/// Anything else is `None` (unreadable, never guessed).
pub fn parse_yaml_scalar(raw: &str) -> Option<String> {
    let v = raw.trim_matches([' ', '\t']);
    let after = |rest: &str| {
        rest.is_empty() || (rest.starts_with([' ', '\t']) && rest.trim_start_matches([' ', '\t']).starts_with('#'))
    };
    if let Some(body) = v.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = body.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => return after(&body[i + 1..]).then_some(out),
                '\\' => match chars.next()?.1 {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'u' => {
                        let hex: String = (0..4).map(|_| chars.next().map(|(_, h)| h)).collect::<Option<_>>()?;
                        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    _ => return None,
                },
                c => out.push(c),
            }
        }
        return None;
    }
    if let Some(body) = v.strip_prefix('\'') {
        let mut out = String::new();
        let mut chars = body.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if c == '\'' {
                if chars.peek().map(|(_, n)| *n) == Some('\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    return after(&body[i + 1..]).then_some(out);
                }
            } else {
                out.push(c);
            }
        }
        return None;
    }
    let plain = match v.find(" #").or_else(|| v.find("\t#")) {
        Some(i) => v[..i].trim_end_matches([' ', '\t']),
        None => v,
    };
    let indicator = plain.starts_with(['[', ']', '{', '}', '&', '*', '!', '|', '>', '%', '@', '`', '#', ','])
        || plain.starts_with("- ")
        || plain.starts_with("? ")
        || plain.starts_with(": ")
        || plain == "-";
    if plain.is_empty() || indicator || plain.contains(": ") || plain.ends_with(':') {
        return None;
    }
    Some(plain.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_quote_round_trips() {
        for s in ["course/partial-1", "a \"b\" \\c", "x: y # z", "tab\there", "l\u{2028}s", "ñandú/ü"] {
            let q = yaml_quote(s);
            assert!(!q.contains('\n') && !q.contains('\u{2028}'), "{q}");
            assert_eq!(parse_yaml_scalar(&format!(" {q}")).as_deref(), Some(s), "{q}");
        }
    }

    #[test]
    fn scalar_subset() {
        let cases = [
            (" course/partial-1", Some("course/partial-1")),
            (" course/partial-1   # nota", Some("course/partial-1")),
            (" 'it''s'", Some("it's")),
            (" \"mat1/x\" # c", Some("mat1/x")),
            (" \"mat1/x\"tail", None),
            (" [a, b]", None),
            (" a: b", None),
            (" \"open", None),
            (" \"\\q\"", None),
            ("", None),
        ];
        for (raw, want) in cases {
            assert_eq!(parse_yaml_scalar(raw).as_deref(), want, "{raw:?}");
        }
    }

    #[test]
    fn frontmatter_ids_are_bounded_and_top_level() {
        let ids = |t: &str| parse_frontmatter_ids(t);
        assert_eq!(ids("# sin frontmatter\nkortex_id: a\n"), Some(vec![]));
        assert_eq!(ids("---\nkortex_id: a\n---\n"), Some(vec![Some("a".into())]));
        assert_eq!(ids("---\r\nkortex_id: \"a\"\r\n---\r\n"), Some(vec![Some("a".into())]));
        assert_eq!(ids("---\n  kortex_id: a\nkortex_idx: b\n---\n"), Some(vec![]));
        assert_eq!(ids("---\nkortex_id: a\nkortex_id: b\n---\n").unwrap().len(), 2);
        // Not closed within the prefix: not inspected.
        assert_eq!(ids("---\nkortex_id: a\n"), None);
        assert_eq!(ids("---\nkortex_id: a\n---"), None);
        // Body lines after the frontmatter are ignored.
        assert_eq!(ids("---\ntitle: x\n---\nkortex_id: a\n"), Some(vec![]));
    }

    #[test]
    fn note_escapes_user_text() {
        let req = AddRequest {
            vault: "mat1".into(),
            key: "mat1/\"x\"".into(),
            kind: "tema".into(),
            title: "[[Robo]] #tag\n---".into(),
            link: Some(("usa".into(), "mat1/y".into())),
        };
        let n = render_note("mat1", &req, Some("Kortex/mat1/Temas/Y.md"));
        assert!(n.contains("kortex_id: \"mat1/\\\"x\\\"\"\n"), "{n}");
        assert!(n.contains("# \\[\\[Robo\\]\\] \\#tag ---\n"), "{n}");
        assert!(n.contains("- usa → [[Kortex/mat1/Temas/Y]] (mat1/y), sin evidencia verificada\n"), "{n}");
        assert!(n.contains("tags:\n  - kortex/aporte\n"), "{n}");
        // The frontmatter closes exactly once, before the body.
        assert_eq!(n.matches("\n---\n").count(), 1, "{n}");
    }
}
