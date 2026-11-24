//! `kortex obsidian link-ids`: bind the map, topic and guide notes that
//! `obsidian graph` already wrote to entities already recorded in SQLite, by
//! inserting one top-level `kortex_id` line into each note's frontmatter. The
//! bound notes are then valid `link_to` targets for `knowledge_add`.
//!
//! - **Identity.** Keys come from the recipe: `<vault>/<topic or guide id>`,
//!   and `--map-key` for the map. Each must name an existing entity whose
//!   title is exactly the recipe title. The note is the one path
//!   [`obsidian_map::plan`] derives for the item, and its bytes must start
//!   with the bytes that plan renders now (text appended after them is
//!   kept; consistent CRLF line ends are accepted). Notes are never matched
//!   by file name or title alone.
//! - **Confirmation.** A note whose generated frontmatter and heading match
//!   but whose body differs is never bound on its own: the plan marks it
//!   `confirm`, and only `"confirmed": true` on that reviewed entry lets
//!   `--apply` bind it, at the same derived path, key and hashes.
//! - **Conflicts** block `--apply` entirely: missing notes, symlinks,
//!   non-regular files, a foreign or repeated `kortex_id`, another note
//!   already claiming the key, a key shared by two recipe items, targets
//!   inside the data directory or a source folder, a missing entity or a
//!   title mismatch.
//! - **Dry run** (default): SQLite opened read-only, nothing written; the
//!   plan is JSON for review.
//! - **Apply.** Everything is derived again and must match the reviewed
//!   plan (vault, Obsidian root, recipe hash, map key, every path, key,
//!   status and SHA-256 of old and intended bytes). Then each note is
//!   replaced atomically (temporary file + rename) only if it still holds
//!   the old bytes. Bound notes are no-ops, so rerunning a partly applied
//!   plan completes it. SQLite is never written.

use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::ingest::sha256_hex;
use crate::knowledge::check_name;
use crate::knowledge_note::{
    parse_frontmatter_ids, parse_yaml_scalar, scan_kortex_ids, yaml_quote, MAX_FRONTMATTER_BYTES,
};
use crate::obsidian::md_escape;
use crate::obsidian_map::{self, parse_recipe, GUIDES_DIR, KORTEX_DIR, MAX_RECIPE_BYTES, TOPICS_DIR};
use crate::vault;

/// `format` of every plan; `--apply` refuses anything else.
pub const PLAN_FORMAT: &str = "kortex-link-ids/1";
const MAX_NOTE_BYTES: u64 = 16 << 20;
const MAX_PLAN_BYTES: u64 = 8 << 20;

/// The command's arguments.
pub struct Request<'a> {
    pub data_dir: &'a Path,
    pub vault: &'a str,
    pub recipe: &'a Path,
    pub obsidian: &'a Path,
    pub map_key: &'a str,
}

pub struct DryRun {
    pub plan: Value,
    /// No conflict and nothing awaiting confirmation: `--apply` would accept it as is.
    pub ready: bool,
}

pub struct Applied {
    pub report: Value,
    /// A write failed after validation; `report` says what was written.
    pub error: Option<anyhow::Error>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Bind,
    Bound,
    Confirm,
    Conflict,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Bind => "bind",
            Status::Bound => "bound",
            Status::Confirm => "confirm",
            Status::Conflict => "conflict",
        }
    }
}

struct Entry {
    kind: &'static str,
    recipe_id: Option<String>,
    key: String,
    title: String,
    rel: String,
    /// (kind, title) of the SQLite entity.
    entity: Option<(String, String)>,
    status: Status,
    evidence: String,
    old: Option<Vec<u8>>,
    new: Option<Vec<u8>>,
    line: Option<String>,
    conflicts: Vec<String>,
}

struct Derived {
    root: PathBuf,
    root_str: String,
    database: String,
    recipe_sha: String,
    recipe_title: String,
    entries: Vec<Entry>,
    warnings: Vec<String>,
}

/// Dry run: derive and classify every note; nothing is written.
pub fn plan(req: &Request) -> Result<DryRun> {
    let d = derive(req)?;
    let count = |s: Status| d.entries.iter().filter(|e| e.status == s).count();
    let ready = count(Status::Conflict) == 0 && count(Status::Confirm) == 0;
    let plan = json!({
        "format": PLAN_FORMAT,
        "vault": req.vault,
        "database": d.database,
        "obsidian": d.root_str,
        "map_key": req.map_key,
        "recipe": { "path": req.recipe.display().to_string(), "title": d.recipe_title, "sha256": d.recipe_sha },
        "summary": {
            "bind": count(Status::Bind),
            "confirm": count(Status::Confirm),
            "bound": count(Status::Bound),
            "conflict": count(Status::Conflict),
        },
        "ready": ready,
        "entries": d.entries.iter().map(entry_json).collect::<Vec<_>>(),
        "warnings": d.warnings,
    });
    Ok(DryRun { plan, ready })
}

/// Apply a reviewed plan. `Err`: refused, nothing was written. `Ok` with
/// [`Applied::error`]: a write failed; the report lists what was written.
pub fn apply(req: &Request, plan_path: &Path) -> Result<Applied> {
    let reviewed = read_plan(plan_path)?;
    if reviewed.get("format") != Some(&json!(PLAN_FORMAT)) {
        bail!(
            "{} is not a `kortex obsidian link-ids` plan (format {PLAN_FORMAT:?}); nothing was written",
            plan_path.display()
        );
    }
    let d = derive(req)?;
    let stale = |what: String| {
        anyhow!(
            "stale plan {}: {what}; nothing was written. Run the dry run again and review the new plan",
            plan_path.display()
        )
    };
    let checks = [
        ("vault", json!(req.vault)),
        ("database", json!(d.database.as_str())),
        ("obsidian", json!(d.root_str.as_str())),
        ("map_key", json!(req.map_key)),
    ];
    for (k, want) in checks {
        let got = reviewed.get(k).cloned().unwrap_or(Value::Null);
        if got != want {
            return Err(stale(format!("`{k}` is {got}, but the command gives {want}")));
        }
    }
    if reviewed.pointer("/recipe/sha256") != Some(&json!(d.recipe_sha.as_str())) {
        return Err(stale("the recipe changed since the dry run".into()));
    }
    let planned = reviewed.get("entries").and_then(Value::as_array).ok_or_else(|| stale("no `entries` array".into()))?;
    if planned.len() != d.entries.len() {
        return Err(stale(format!("{} entries, but the recipe now gives {}", planned.len(), d.entries.len())));
    }

    let mut problems = Vec::new();
    for (p, e) in planned.iter().zip(&d.entries) {
        let s = |k: &str| p.get(k).and_then(Value::as_str);
        if s("kind") != Some(e.kind) || s("key") != Some(e.key.as_str()) || s("path") != Some(e.rel.as_str()) {
            return Err(stale(format!("the entry for {} ({}) differs from what the recipe gives now", e.rel, e.key)));
        }
        let old = e.old.as_deref().map(sha256_hex);
        let new = e.new.as_deref().map(sha256_hex);
        let hashes = s("old_sha256") == old.as_deref() && s("new_sha256") == new.as_deref();
        match e.status {
            Status::Bound => {}
            Status::Conflict => problems.push(format!("{}: conflict: {}", e.rel, e.conflicts.join("; "))),
            Status::Bind if s("status") == Some("bind") && hashes => {}
            Status::Confirm if s("status") == Some("confirm") && hashes => {
                if p.get("confirmed") != Some(&Value::Bool(true)) {
                    problems.push(format!(
                        "{}: needs confirmation ({}); set \"confirmed\": true on this entry after reviewing it",
                        e.rel, e.evidence
                    ));
                }
            }
            _ => problems.push(format!(
                "{}: stale: the plan says {:?} with old SHA-256 {}, but now it is {:?} with {} \
                 (the note or the index changed since the dry run)",
                e.rel,
                s("status").unwrap_or("?"),
                s("old_sha256").unwrap_or("none"),
                e.status.as_str(),
                old.as_deref().unwrap_or("none")
            )),
        }
    }
    if !problems.is_empty() {
        bail!(
            "plan {} cannot be applied; nothing was written:\n  {}",
            plan_path.display(),
            problems.join("\n  ")
        );
    }

    let mut results = Vec::new();
    let mut error: Option<anyhow::Error> = None;
    let mut written = 0usize;
    for e in &d.entries {
        let status = match e.status {
            _ if error.is_some() => "not attempted",
            Status::Bind | Status::Confirm => {
                let (old, new) = (e.old.as_deref().expect("classified"), e.new.as_deref().expect("classified"));
                match replace_note(&d.root.join(&e.rel), old, new) {
                    Ok(()) => {
                        written += 1;
                        "written"
                    }
                    Err(err) => {
                        error = Some(err.context(format!("{} was not bound", e.rel)));
                        "failed"
                    }
                }
            }
            _ => "unchanged",
        };
        results.push(json!({
            "path": e.rel, "key": e.key, "status": status,
            "old_sha256": hex(&e.old), "new_sha256": hex(&e.new), "insert_line": e.line,
        }));
    }
    let report = json!({
        "format": PLAN_FORMAT,
        "vault": req.vault,
        "database": d.database,
        "obsidian": d.root_str,
        "map_key": req.map_key,
        "written": written,
        "entries": results,
        "error": error.as_ref().map(|e| format!("{e:#}")),
        "recovery": "Rerun the same command with the same plan: bound notes are left as is and the others \
                     are written if they still hold their old bytes. To undo one written note, delete its \
                     `insert_line` from its frontmatter; the file then has `old_sha256` again.",
    });
    Ok(Applied { report, error })
}

/// The generated `content` with one `kortex_id: <scalar>` line inserted
/// where `link-ids` puts it, and nothing else: what `obsidian graph` treats
/// as unchanged. Symlinks and non-regular files never match.
pub(crate) fn is_bound_copy(dest: &Path, content: &str) -> bool {
    let Some(p) = id_insertion_point(content) else { return false };
    match fs::symlink_metadata(dest) {
        Ok(m) if m.file_type().is_file() && m.len() <= content.len() as u64 + 1024 => {}
        _ => return false,
    }
    let Ok(cur) = fs::read(dest) else { return false };
    let (head, tail) = content.as_bytes().split_at(p);
    if cur.len() <= content.len() || !cur.starts_with(head) || !cur.ends_with(tail) {
        return false;
    }
    let Ok(line) = std::str::from_utf8(&cur[p..cur.len() - tail.len()]) else { return false };
    let Some(line) = line.strip_suffix('\n') else { return false };
    !line.contains(['\n', '\r'])
        && line
            .strip_prefix("kortex_id: ")
            .and_then(parse_yaml_scalar)
            .is_some_and(|k| check_name("key", &k).is_ok())
}

/// Byte offset just after the `kortex_vault: "…"` line of a generated note
/// whose frontmatter has no `kortex_id`.
fn id_insertion_point(content: &str) -> Option<usize> {
    const HEAD: &str = "---\ngenerated_by: kortex\nkortex_vault: \"";
    let rest = content.strip_prefix(HEAD)?;
    let end = rest.find('"')?;
    if !rest[end..].starts_with("\"\n") || rest[..end].contains('\n') {
        return None;
    }
    parse_frontmatter_ids(content)?.is_empty().then_some(HEAD.len() + end + 2)
}

fn derive(req: &Request) -> Result<Derived> {
    vault::validate_name(req.vault)?;
    check_name("--map-key", req.map_key)?;
    let data_dir = req
        .data_dir
        .canonicalize()
        .with_context(|| format!("resolving the data directory {}", req.data_dir.display()))?;
    let db_path = vault::db_path(&data_dir, req.vault);
    let db_path = db_path.canonicalize().with_context(|| format!("resolving {}", db_path.display()))?;
    let database = db_path.to_str().ok_or_else(|| anyhow!("{} is not valid UTF-8", db_path.display()))?.to_owned();
    let store = vault::open_read_only(&data_dir, req.vault)?;
    let root = req
        .obsidian
        .canonicalize()
        .with_context(|| format!("--output {} is not accessible", req.obsidian.display()))?;
    if !root.is_dir() {
        bail!("--output {} is not a directory (an Obsidian vault)", root.display());
    }
    let root_str = root.to_str().ok_or_else(|| anyhow!("--output {} is not valid UTF-8", root.display()))?.to_owned();

    let meta = fs::metadata(req.recipe).with_context(|| format!("reading recipe {}", req.recipe.display()))?;
    if meta.len() > MAX_RECIPE_BYTES {
        bail!("recipe {} is larger than {MAX_RECIPE_BYTES} bytes", req.recipe.display());
    }
    let bytes = fs::read(req.recipe).with_context(|| format!("reading recipe {}", req.recipe.display()))?;
    let text = std::str::from_utf8(&bytes).map_err(|_| anyhow!("recipe {} is not UTF-8", req.recipe.display()))?;
    let recipe = parse_recipe(text).with_context(|| format!("invalid recipe {}", req.recipe.display()))?;
    // The independent comparison: exactly what `obsidian graph` writes now.
    let generated = obsidian_map::plan(&store, req.vault, &recipe)?;
    let sources = store.source_paths()?;
    let scan = scan_kortex_ids(&root)?;

    let base = format!("{KORTEX_DIR}/{}", recipe.title);
    let mut items = vec![("map", None, req.map_key.to_string(), recipe.title.clone(), format!("{base}/{}.md", recipe.title))];
    for t in &recipe.topics {
        let rel = format!("{base}/{TOPICS_DIR}/{}.md", t.title);
        items.push(("topic", Some(t.id.clone()), format!("{}/{}", req.vault, t.id), t.title.clone(), rel));
    }
    for g in &recipe.guides {
        let rel = format!("{base}/{GUIDES_DIR}/{}.md", g.title);
        items.push(("guide", Some(g.id.clone()), format!("{}/{}", req.vault, g.id), g.title.clone(), rel));
    }
    let mut uses: HashMap<String, usize> = HashMap::new();
    for item in &items {
        *uses.entry(item.2.clone()).or_default() += 1;
    }

    let mut entries = Vec::new();
    for (kind, recipe_id, key, title, rel) in items {
        let mut conflicts = Vec::new();
        if let Err(e) = check_name("key", &key) {
            conflicts.push(format!("{e:#}"));
        }
        let n = uses[&key];
        if n > 1 {
            conflicts.push(format!("key {key:?} would mark {n} recipe items; each note needs its own entity"));
        }
        let entity = store.entity(&key)?;
        match &entity {
            None => conflicts.push(format!(
                "entity {key:?} does not exist in vault {:?}; record it first (`kortex knowledge import`)",
                req.vault
            )),
            Some(e) if e.title != title => conflicts.push(format!(
                "entity {key:?} has title {:?}, but the recipe {kind} is titled {title:?}",
                e.title
            )),
            Some(_) => {}
        }
        for (other, ids) in &scan.notes {
            if *other != rel && ids.iter().any(|v| v.as_deref() == Some(key.as_str())) {
                conflicts.push(format!("{other} already has `kortex_id: {key}`; an id may mark only one note"));
            }
        }
        let content = generated
            .notes
            .iter()
            .find(|n| n.rel == rel)
            .map(|n| n.content.as_str())
            .ok_or_else(|| anyhow!("internal error: no generated note for {rel}"))?;

        let (mut status, mut evidence, mut change) = (Status::Conflict, String::new(), None);
        let old = match read_target(&root, &rel, &data_dir, &sources) {
            Err(msg) => {
                conflicts.push(msg);
                None
            }
            Ok(None) => {
                conflicts.push(format!("{rel} does not exist; nothing to bind (publish it with `kortex obsidian graph`)"));
                None
            }
            Ok(Some(cur)) => {
                match classify(&cur, content, &key, &title) {
                    Ok((s, ev, c)) => {
                        status = s;
                        evidence = ev;
                        change = c;
                    }
                    Err(msg) => conflicts.push(msg),
                }
                Some(cur)
            }
        };
        if !conflicts.is_empty() {
            status = Status::Conflict;
            change = None;
        }
        let (new, line) = match (status, change) {
            (Status::Bound, _) => (old.clone(), None),
            (_, Some((bytes, line))) => (Some(bytes), Some(line)),
            _ => (None, None),
        };
        entries.push(Entry {
            kind,
            recipe_id,
            key,
            title,
            rel,
            entity: entity.map(|e| (e.kind, e.title)),
            status,
            evidence,
            old,
            new,
            line,
            conflicts,
        });
    }

    let mut warnings = Vec::new();
    let unreadable: Vec<&str> =
        scan.notes.iter().filter(|(_, ids)| ids.iter().any(Option::is_none)).map(|(r, _)| r.as_str()).collect();
    if !unreadable.is_empty() {
        warnings.push(format!(
            "{} note(s) have a `kortex_id` Kortex cannot read (ignored here and by knowledge_add): {}",
            unreadable.len(),
            unreadable.iter().take(10).copied().collect::<Vec<_>>().join(", ")
        ));
    }
    if scan.unchecked > 0 {
        warnings.push(format!(
            "{} note(s) have frontmatter longer than {MAX_FRONTMATTER_BYTES} bytes and were not inspected for `kortex_id`",
            scan.unchecked
        ));
    }
    Ok(Derived { root, root_str, database, recipe_sha: sha256_hex(&bytes), recipe_title: recipe.title, entries, warnings })
}

type Change = Option<(Vec<u8>, String)>;

/// Compare the note's bytes with the generated ones. `Ok` gives the status,
/// the evidence and, for `bind`/`confirm`, the intended bytes and the
/// inserted line; `Err` is a conflict.
fn classify(cur: &[u8], generated: &str, key: &str, title: &str) -> std::result::Result<(Status, String, Change), String> {
    let line = format!("kortex_id: {}", yaml_quote(key));
    let fm_end = generated.find("\n---\n").map(|i| i + 5);
    if let (Some(p), Some(fm)) = (id_insertion_point(generated), fm_end) {
        for eol in ["\n", "\r\n"] {
            let conv = |s: &str| s.replace('\n', eol);
            let g = conv(generated);
            let g = g.as_bytes();
            let (p, fm) = (conv(&generated[..p]).len(), conv(&generated[..fm]).len());
            let ins = format!("{line}{eol}");
            let crlf = if eol == "\r\n" { " (CRLF line ends, kept)" } else { "" };
            if cur.starts_with(&[&g[..p], ins.as_bytes(), &g[p..fm]].concat()) {
                return Ok((Status::Bound, format!("already bound: generated frontmatter with this kortex_id{crlf}"), None));
            }
            let change = || Some(([&cur[..p], ins.as_bytes(), &cur[p..]].concat(), line.clone()));
            if cur.starts_with(g) {
                let extra = cur.len() - g.len();
                let evidence = if extra == 0 {
                    format!("byte-identical to the note generated now from the recipe and the index{crlf}")
                } else {
                    format!(
                        "the note generated now from the recipe and the index, followed by {extra} byte(s) \
                         of added text, which are kept{crlf}"
                    )
                };
                return Ok((Status::Bind, evidence, change()));
            }
            let heading = conv(&format!("\n# {}\n", md_escape(title)));
            if cur.starts_with(&g[..fm]) && cur[fm..].starts_with(heading.as_bytes()) {
                return Ok((
                    Status::Confirm,
                    format!(
                        "generated frontmatter (kortex_vault, kortex_kind, kortex_map, tags) and heading match, \
                         but the body differs from the note generated now (edited inside, or the index \
                         changed){crlf}"
                    ),
                    change(),
                ));
            }
        }
    }
    let text = String::from_utf8_lossy(cur);
    match parse_frontmatter_ids(&text) {
        Some(ids) if ids.len() == 1 && ids[0].as_deref() == Some(key) => {
            Ok((Status::Bound, "already has this kortex_id (not written by link-ids); left as is".into(), None))
        }
        Some(ids) if !ids.is_empty() => {
            let shown: Vec<String> =
                ids.iter().map(|v| v.as_deref().map_or("<unreadable>".to_string(), |s| format!("{s:?}"))).collect();
            Err(format!(
                "note has kortex_id {}, not exactly {key:?}; Kortex never replaces or adds a second id",
                shown.join(", ")
            ))
        }
        _ => Err(
            "not the note `obsidian graph` generates for this item: its frontmatter or heading differs (a human \
             note, edited frontmatter, or another map or vault); resolve it by hand"
                .into(),
        ),
    }
}

/// Bytes of the target note, `None` if missing. Every component below the
/// root must be a real directory, the note a regular file; it must not lie
/// in the data directory or in the folder of an indexed source.
fn read_target(root: &Path, rel: &str, data_dir: &Path, sources: &[String]) -> std::result::Result<Option<Vec<u8>>, String> {
    let parts: Vec<&str> = rel.split('/').collect();
    let mut path = root.to_path_buf();
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || *part == "." || *part == ".." {
            return Err(format!("{rel}: not a safe path inside the Obsidian vault"));
        }
        path.push(part);
        let last = i + 1 == parts.len();
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("checking {}: {e}", path.display())),
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!("{} is a symlink; Kortex never follows or edits symlinks", path.display()))
            }
            Ok(m) if !last && !m.is_dir() => return Err(format!("{} is not a directory", path.display())),
            Ok(m) if last && !m.is_file() => return Err(format!("{} is not a regular file", path.display())),
            Ok(m) if last && m.len() > MAX_NOTE_BYTES => {
                return Err(format!("{} is larger than {MAX_NOTE_BYTES} bytes", path.display()))
            }
            Ok(_) => {}
        }
    }
    if path.starts_with(data_dir) {
        return Err(format!("{rel} is inside the Kortex data directory {}", data_dir.display()));
    }
    if let Some(src) = sources.iter().find(|s| Path::new(s.as_str()).parent().is_some_and(|d| path.starts_with(d))) {
        return Err(format!("{rel} is inside the folder of the indexed source {src}; Kortex never writes into sources"));
    }
    fs::read(&path).map(Some).map_err(|e| format!("reading {}: {e}", path.display()))
}

/// Replace `path` atomically with `new`, only if it still holds `old`.
/// The file keeps its permissions; only the temporary file this call
/// created is ever removed.
pub(crate) fn replace_note(path: &Path, old: &[u8], new: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow!("{} has no parent directory", path.display()))?;
    if dir.canonicalize().as_deref().ok() != Some(dir) {
        bail!("{} is no longer the directory originally checked; left as is", dir.display());
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let regular = |p: &Path| fs::symlink_metadata(p).ok().filter(|m| m.file_type().is_file());
    let meta = regular(path).ok_or_else(|| anyhow!("{} is no longer a regular file; left as is", path.display()))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .suffix(".kortex.tmp")
        .tempfile_in(dir)
        .with_context(|| format!("creating temporary file in {}", dir.display()))?;
    tmp.write_all(new)
        .and_then(|()| tmp.as_file().set_permissions(meta.permissions()))
        .and_then(|()| tmp.as_file().sync_all())
        .with_context(|| format!("writing temporary file in {}", dir.display()))?;
    let unchanged = dir.canonicalize().as_deref().ok() == Some(dir)
        && regular(path).is_some()
        && fs::read(path).is_ok_and(|now| now == old);
    if !unchanged {
        bail!("{} changed after it was checked (is Obsidian open?); it was left as is", path.display());
    }
    tmp.persist(path).map_err(|e| anyhow!(e.error).context(format!("replacing {}", path.display())))?;
    Ok(())
}

fn read_plan(path: &Path) -> Result<Value> {
    let meta = fs::metadata(path).with_context(|| format!("reading plan {}", path.display()))?;
    if meta.len() > MAX_PLAN_BYTES {
        bail!("plan {} is larger than {MAX_PLAN_BYTES} bytes; nothing was written", path.display());
    }
    let text = fs::read_to_string(path).with_context(|| format!("reading plan {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("plan {} is not valid JSON; nothing was written", path.display()))
}

fn hex(bytes: &Option<Vec<u8>>) -> Value {
    bytes.as_deref().map_or(Value::Null, |b| Value::from(sha256_hex(b)))
}

fn entry_json(e: &Entry) -> Value {
    let mut v = json!({
        "kind": e.kind,
        "recipe_id": e.recipe_id,
        "key": e.key,
        "title": e.title,
        "path": e.rel,
        "entity": e.entity.as_ref().map(|(kind, title)| json!({ "kind": kind, "title": title })),
        "status": e.status.as_str(),
        "evidence": e.evidence,
        "old_sha256": hex(&e.old),
        "new_sha256": hex(&e.new),
        "insert_line": e.line,
        "conflicts": e.conflicts,
    });
    if e.status == Status::Confirm {
        v["confirmed"] = json!(false);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const GEN: &str = "---\ngenerated_by: kortex\nkortex_vault: \"mat1\"\nkortex_kind: topic\nkortex_map: \"M\"\n\
                       tags:\n  - kortex/tema\n---\n\n# Series\n\n> [!note] x\n\n## Guías\n\n- a\n";

    #[test]
    fn classify_binds_pristine_appended_and_crlf() {
        let (s, _, c) = classify(GEN.as_bytes(), GEN, "mat1/series", "Series").unwrap();
        assert_eq!(s, Status::Bind);
        let (new, line) = c.unwrap();
        assert_eq!(line, "kortex_id: \"mat1/series\"");
        let want = GEN.replace("kortex_vault: \"mat1\"\n", "kortex_vault: \"mat1\"\nkortex_id: \"mat1/series\"\n");
        assert_eq!(new, want.as_bytes());
        // Bound now: no change, and the exporter sees it as the same note.
        assert_eq!(classify(&new, GEN, "mat1/series", "Series").unwrap().0, Status::Bound);
        let p = id_insertion_point(GEN).unwrap();
        assert_eq!(&GEN[..p], "---\ngenerated_by: kortex\nkortex_vault: \"mat1\"\n");

        let appended = format!("{GEN}\nMis notas.\r\n");
        let (s, _, c) = classify(appended.as_bytes(), GEN, "mat1/series", "Series").unwrap();
        assert_eq!(s, Status::Bind);
        assert!(c.unwrap().0.ends_with(b"- a\n\nMis notas.\r\n"));

        let crlf = GEN.replace('\n', "\r\n");
        let (s, _, c) = classify(crlf.as_bytes(), GEN, "mat1/series", "Series").unwrap();
        assert_eq!(s, Status::Bind);
        let new = c.unwrap().0;
        assert_eq!(new, crlf.replace("\"mat1\"\r\n", "\"mat1\"\r\nkortex_id: \"mat1/series\"\r\n").as_bytes());
    }

    #[test]
    fn classify_confirms_or_refuses_differences() {
        let edited = GEN.replace("## Guías", "## Guías y apuntes");
        assert_eq!(classify(edited.as_bytes(), GEN, "mat1/series", "Series").unwrap().0, Status::Confirm);
        // Other heading, other frontmatter, foreign or repeated ids: conflicts.
        let retitled = GEN.replace("# Series", "# Otra");
        assert!(classify(retitled.as_bytes(), GEN, "mat1/series", "Series").is_err());
        let aliased = GEN.replace("tags:", "aliases: [x]\ntags:");
        assert!(classify(aliased.as_bytes(), GEN, "mat1/series", "Series").is_err());
        let foreign = GEN.replace("\"mat1\"\n", "\"mat1\"\nkortex_id: mat1/otro\n");
        assert!(classify(foreign.as_bytes(), GEN, "mat1/series", "Series").unwrap_err().contains("mat1/otro"));
        let twice = GEN.replace("\"mat1\"\n", "\"mat1\"\nkortex_id: mat1/series\nkortex_id: mat1/series\n");
        assert!(classify(twice.as_bytes(), GEN, "mat1/series", "Series").is_err());
        assert!(classify(b"Nota humana.\n", GEN, "mat1/series", "Series").is_err());
        // A hand-written id equal to the key: already bound, left as is.
        let by_hand = GEN.replace("tags:", "kortex_id: mat1/series\ntags:");
        assert_eq!(classify(by_hand.as_bytes(), GEN, "mat1/series", "Series").unwrap().0, Status::Bound);
    }

    #[test]
    fn bound_copy_accepts_only_one_id_line() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("n.md");
        let bound = GEN.replace("\"mat1\"\n", "\"mat1\"\nkortex_id: \"mat1/series\"\n");
        for (text, want) in [
            (bound.clone(), true),
            (GEN.replace("\"mat1\"\n", "\"mat1\"\nkortex_id: mat1/series\n"), true),
            (GEN.to_string(), false),
            (format!("{bound}extra\n"), false),
            (GEN.replace("\"mat1\"\n", "\"mat1\"\nkortex_id: [a]\n"), false),
            (GEN.replace("\"mat1\"\n", "\"mat1\"\nother: x\n"), false),
            (GEN.replace("\"mat1\"\n", "\"mat1\"\nkortex_id: a\nkortex_id: b\n"), false),
        ] {
            fs::write(&p, &text).unwrap();
            assert_eq!(is_bound_copy(&p, GEN), want, "{text}");
        }
        // Content that already has an id is never extended.
        let with_id = GEN.replace("tags:", "kortex_id: x\ntags:");
        assert!(id_insertion_point(&with_id).is_none());
    }
}
