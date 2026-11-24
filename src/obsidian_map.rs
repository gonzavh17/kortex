//! `kortex obsidian graph`: a small set of linked Obsidian notes built from a
//! curated JSON "recipe" and the vault index. Publishing also adds the
//! missing Kortex color groups to `.obsidian/graph.json`.
//!
//! The recipe holds every relation (which guide pages belong to which topic);
//! Kortex only resolves each guide to one indexed source, checks that every
//! cited page has indexed text, and renders. No original is read and no
//! relation is inferred. Output is deterministic.
//!
//! Layout inside the Obsidian vault (`--output`):
//! `Kortex/<map title>/<map title>.md`, `…/Temas/<topic>.md`, `…/Guías/<guide>.md`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};

use crate::obsidian::{check_existing, file_url, md_escape, write_once, Outcome};
use crate::store::Store;

pub const KORTEX_DIR: &str = "Kortex";
pub const TOPICS_DIR: &str = "Temas";
pub const GUIDES_DIR: &str = "Guías";

pub const TAG_MAP: &str = "kortex/mapa";
pub const TAG_TOPIC: &str = "kortex/tema";
pub const TAG_GUIDE: &str = "kortex/guia";

/// Graph color groups added to `.obsidian/graph.json` (if missing): (query, RGB).
pub const COLOR_GROUPS: [(&str, u32); 3] = [
    ("tag:#kortex/mapa", 0xB39DDB), // soft violet
    ("tag:#kortex/tema", 0x4DB6AC), // teal / aqua green
    ("tag:#kortex/guia", 0xFFB300), // amber
];
pub const NODE_SIZE_MULTIPLIER: f64 = 1.6;
pub const LINE_SIZE_MULTIPLIER: f64 = 1.4;

pub(crate) const MAX_RECIPE_BYTES: u64 = 1 << 20;
const MAX_ITEMS: usize = 200;
const MAX_REFS: usize = 50;
const MAX_TITLE_CHARS: usize = 120;
const MAX_ID_CHARS: usize = 64;

// ---------------------------------------------------------------- recipe

#[derive(Debug)]
pub struct Recipe {
    pub title: String,
    pub guides: Vec<GuideSpec>,
    pub topics: Vec<TopicSpec>,
}

#[derive(Debug)]
pub struct GuideSpec {
    pub id: String,
    pub title: String,
    /// Exact file name (no directories) of one indexed source.
    pub source: String,
}

#[derive(Debug)]
pub struct TopicSpec {
    pub id: String,
    pub title: String,
    pub refs: Vec<RefSpec>,
}

#[derive(Debug)]
pub struct RefSpec {
    /// Index into `Recipe::guides`.
    pub guide: usize,
    pub page: Option<usize>,
}

/// Parse and validate a recipe (structure only; see [`plan`] for the index
/// checks). Unknown keys are errors so typos cannot be silently ignored.
pub fn parse_recipe(text: &str) -> Result<Recipe> {
    let root: Value = serde_json::from_str(text).context("recipe is not valid JSON")?;
    let m = object(&root, "recipe", &["title", "guides", "topics"])?;
    let title = string(m, "title", "recipe")?;
    validate_title(&title, "title")?;

    let mut guides = Vec::new();
    let mut guide_ids: HashMap<String, usize> = HashMap::new();
    let mut guide_titles: HashMap<String, usize> = HashMap::new();
    let mut sources: HashMap<String, usize> = HashMap::new();
    for (i, g) in array(m, "guides", "recipe", MAX_ITEMS)?.iter().enumerate() {
        let at = format!("guides[{i}]");
        let gm = object(g, &at, &["id", "title", "source"])?;
        let id = string(gm, "id", &at)?;
        validate_id(&id, &format!("{at}.id"))?;
        if let Some(j) = guide_ids.insert(id.clone(), i) {
            bail!("{at}.id {id:?}: duplicate of guides[{j}].id");
        }
        let gtitle = string(gm, "title", &at)?;
        validate_title(&gtitle, &format!("{at}.title"))?;
        if let Some(j) = guide_titles.insert(gtitle.to_lowercase(), i) {
            bail!("{at}.title {gtitle:?}: duplicate note name (same as guides[{j}].title, ignoring case)");
        }
        let source = string(gm, "source", &at)?;
        if source.is_empty() || source.contains(['/', '\\', '\0']) || source == "." || source == ".." {
            bail!("{at}.source {source:?}: must be a plain file name, without directories");
        }
        if let Some(j) = sources.insert(source.clone(), i) {
            bail!("{at}.source {source:?}: already used by guides[{j}]");
        }
        guides.push(GuideSpec { id, title: gtitle, source });
    }

    let mut topics = Vec::new();
    let mut topic_ids: HashMap<String, usize> = HashMap::new();
    let mut topic_titles: HashMap<String, usize> = HashMap::new();
    let mut used = vec![false; guides.len()];
    for (i, t) in array(m, "topics", "recipe", MAX_ITEMS)?.iter().enumerate() {
        let at = format!("topics[{i}]");
        let tm = object(t, &at, &["id", "title", "refs"])?;
        let id = string(tm, "id", &at)?;
        validate_id(&id, &format!("{at}.id"))?;
        if let Some(j) = topic_ids.insert(id.clone(), i) {
            bail!("{at}.id {id:?}: duplicate of topics[{j}].id");
        }
        let ttitle = string(tm, "title", &at)?;
        validate_title(&ttitle, &format!("{at}.title"))?;
        if let Some(j) = topic_titles.insert(ttitle.to_lowercase(), i) {
            bail!("{at}.title {ttitle:?}: duplicate note name (same as topics[{j}].title, ignoring case)");
        }
        let mut refs = Vec::new();
        let mut seen = HashSet::new();
        for (k, r) in array(tm, "refs", &at, MAX_REFS)?.iter().enumerate() {
            let rat = format!("{at}.refs[{k}]");
            let rm = object(r, &rat, &["guide", "page"])?;
            let gid = string(rm, "guide", &rat)?;
            let guide = *guide_ids
                .get(&gid)
                .ok_or_else(|| anyhow!("{rat}.guide {gid:?}: unknown guide id"))?;
            let page = match rm.get("page") {
                None => None,
                Some(v) => Some(
                    v.as_u64()
                        .filter(|p| *p >= 1)
                        .ok_or_else(|| anyhow!("{rat}.page: must be an integer >= 1"))?
                        as usize,
                ),
            };
            if !seen.insert((guide, page)) {
                bail!("{rat}: duplicate reference to guide {gid:?}{}", page_suffix(page));
            }
            used[guide] = true;
            refs.push(RefSpec { guide, page });
        }
        topics.push(TopicSpec { id, title: ttitle, refs });
    }
    if let Some(i) = used.iter().position(|u| !u) {
        bail!("guides[{i}] ({:?}) is not used by any topic", guides[i].id);
    }
    Ok(Recipe { title, guides, topics })
}

fn object<'a>(v: &'a Value, at: &str, keys: &[&str]) -> Result<&'a Map<String, Value>> {
    let m = v.as_object().ok_or_else(|| anyhow!("{at}: expected an object"))?;
    if let Some(k) = m.keys().find(|k| !keys.contains(&k.as_str())) {
        bail!("{at}: unknown key {k:?} (allowed: {})", keys.join(", "));
    }
    Ok(m)
}

fn string(m: &Map<String, Value>, key: &str, at: &str) -> Result<String> {
    m.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("{at}.{key}: required string"))
}

fn array<'a>(m: &'a Map<String, Value>, key: &str, at: &str, max: usize) -> Result<&'a Vec<Value>> {
    let a = m
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("{at}.{key}: required array"))?;
    if a.is_empty() || a.len() > max {
        bail!("{at}.{key}: must have 1 to {max} entries");
    }
    Ok(a)
}

/// Internal identifiers: `[a-z0-9-]`, starting with a letter or digit.
fn validate_id(id: &str, at: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= MAX_ID_CHARS
        && !id.starts_with('-')
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        bail!("{at} {id:?}: use 1-{MAX_ID_CHARS} characters a-z, 0-9 or '-', not starting with '-'");
    }
    Ok(())
}

/// Titles become note file names and wikilink targets, so they must be safe
/// path components on every OS and inert inside `[[…|…]]` and YAML quotes.
pub(crate) fn validate_title(title: &str, at: &str) -> Result<()> {
    const FORBIDDEN: &str = "/\\:*?\"<>|#^[]%";
    let bad = title.trim() != title
        || title.is_empty()
        || title.chars().count() > MAX_TITLE_CHARS
        || title.starts_with('.')
        || title.ends_with('.')
        || title.chars().any(|c| c.is_control() || FORBIDDEN.contains(c));
    if bad {
        bail!(
            "{at} {title:?}: not a safe note name (1-{MAX_TITLE_CHARS} characters, no leading or \
             trailing space or '.', none of {FORBIDDEN} or control characters)"
        );
    }
    Ok(())
}

fn page_suffix(page: Option<usize>) -> String {
    page.map(|p| format!(" page {p}")).unwrap_or_default()
}

// ---------------------------------------------------------------- plan

/// One note to publish, with its path relative to the Obsidian vault.
pub struct PlannedNote {
    pub rel: String,
    pub content: String,
}

pub struct Link {
    pub topic: String,
    pub guide: String,
    pub page: Option<usize>,
}

pub struct Plan {
    pub title: String,
    /// Directories Kortex owns, relative to the vault, parents first.
    pub dirs: Vec<String>,
    pub notes: Vec<PlannedNote>,
    pub links: Vec<Link>,
}

/// Resolve the recipe against the index and render every note.
pub fn plan(store: &Store, vault: &str, recipe: &Recipe) -> Result<Plan> {
    let indexed = store.source_paths()?;
    let mut resolved = Vec::new(); // (path, pages)
    for (i, g) in recipe.guides.iter().enumerate() {
        let matches: Vec<&String> = indexed
            .iter()
            .filter(|p| Path::new(p).file_name().is_some_and(|n| n.to_string_lossy() == g.source))
            .collect();
        match matches.as_slice() {
            [] => bail!(
                "guides[{i}].source {:?}: no indexed source in vault {vault:?} has this exact file name",
                g.source
            ),
            [path] => resolved.push(((*path).clone(), store.source_pages(path)?)),
            many => bail!(
                "guides[{i}].source {:?}: ambiguous, {} indexed sources have this file name: {}",
                g.source,
                many.len(),
                many.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(", ")
            ),
        }
    }
    for (t, topic) in recipe.topics.iter().enumerate() {
        for (k, r) in topic.refs.iter().enumerate() {
            let Some(page) = r.page else { continue };
            let (_, pages) = &resolved[r.guide];
            let source = &recipe.guides[r.guide].source;
            if pages.is_empty() {
                bail!("topics[{t}].refs[{k}]: page {page} given, but {source:?} has no pages (not a PDF)");
            }
            if !pages.contains(&page) {
                let list: Vec<String> = pages.iter().map(usize::to_string).collect();
                bail!(
                    "topics[{t}].refs[{k}]: page {page} of {source:?} has no indexed text \
                     (indexed pages: {})",
                    list.join(", ")
                );
            }
        }
    }

    let base = format!("{KORTEX_DIR}/{}", recipe.title);
    let map_target = format!("{base}/{}", recipe.title);
    let topic_target = |t: &TopicSpec| format!("{base}/{TOPICS_DIR}/{}", t.title);
    let guide_target = |g: &GuideSpec| format!("{base}/{GUIDES_DIR}/{}", g.title);
    let wikilink = |target: &str, title: &str| format!("[[{target}|{title}]]");

    let mut notes = Vec::new();

    // Central map note: links every topic.
    let mut s = front_matter(vault, "map", &recipe.title, TAG_MAP);
    let _ = writeln!(s, "# {}\n", md_escape(&recipe.title));
    let _ = writeln!(
        s,
        "> [!note] Generado por Kortex desde el índice del vault `{vault}`; las relaciones vienen de la receta del mapa.\n"
    );
    let _ = writeln!(s, "## Temas\n");
    for t in &recipe.topics {
        let n = t.refs.iter().map(|r| r.guide).collect::<HashSet<_>>().len();
        let _ = writeln!(s, "- {}: {n} {}", wikilink(&topic_target(t), &t.title), plural(n, "guía", "guías"));
    }
    notes.push(PlannedNote { rel: format!("{map_target}.md"), content: s });

    // Topic notes: back to the map, out to each referenced guide page.
    let mut links = Vec::new();
    for t in &recipe.topics {
        let mut s = front_matter(vault, "topic", &recipe.title, TAG_TOPIC);
        let _ = writeln!(s, "# {}\n", md_escape(&t.title));
        let _ = writeln!(
            s,
            "> [!note] Generado por Kortex. Tema del mapa {}.\n",
            wikilink(&map_target, &recipe.title)
        );
        let _ = writeln!(s, "## Guías\n");
        for r in &t.refs {
            let g = &recipe.guides[r.guide];
            let url = file_url(&resolved[r.guide].0);
            let _ = writeln!(
                s,
                "- {}{} · [abrir original]({url})",
                wikilink(&guide_target(g), &g.title),
                page_label(r.page)
            );
            links.push(Link { topic: t.title.clone(), guide: g.title.clone(), page: r.page });
        }
        notes.push(PlannedNote { rel: format!("{}.md", topic_target(t)), content: s });
    }

    // Guide notes: one per guide, even when several topics cite it.
    for (gi, g) in recipe.guides.iter().enumerate() {
        let path = &resolved[gi].0;
        let mut s = front_matter(vault, "guide", &recipe.title, TAG_GUIDE);
        let _ = writeln!(s, "# {}\n", md_escape(&g.title));
        let _ = writeln!(
            s,
            "> [!note] Generado por Kortex. Guía del mapa {}.\n",
            md_escape(&recipe.title)
        );
        let _ = writeln!(s, "Archivo original: [{}]({})\n", md_escape(&g.source), file_url(path));
        let _ = writeln!(s, "## Temas\n");
        for t in &recipe.topics {
            for r in t.refs.iter().filter(|r| r.guide == gi) {
                let _ = writeln!(s, "- {}{}", wikilink(&topic_target(t), &t.title), page_label(r.page));
            }
        }
        notes.push(PlannedNote { rel: format!("{}.md", guide_target(g)), content: s });
    }

    let dirs = vec![
        KORTEX_DIR.to_string(),
        base.clone(),
        format!("{base}/{TOPICS_DIR}"),
        format!("{base}/{GUIDES_DIR}"),
    ];
    Ok(Plan { title: recipe.title.clone(), dirs, notes, links })
}

pub(crate) fn front_matter(vault: &str, kind: &str, map: &str, tag: &str) -> String {
    // `vault` is validated to [A-Za-z0-9._-]; `map` cannot contain '"' or '\'.
    format!(
        "---\ngenerated_by: kortex\nkortex_vault: \"{vault}\"\nkortex_kind: {kind}\n\
         kortex_map: \"{map}\"\ntags:\n  - {tag}\n---\n\n"
    )
}

fn page_label(page: Option<usize>) -> String {
    page.map(|p| format!(", página {p}")).unwrap_or_default()
}

pub(crate) fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 {
        one
    } else {
        many
    }
}

// ---------------------------------------------------------------- publish

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleOutcome {
    Created,
    Updated,
    Unchanged,
}

pub struct GraphReport {
    pub title: String,
    pub notes: Vec<(String, Outcome)>,
    pub topics: usize,
    pub guides: usize,
    pub links: Vec<Link>,
    pub style: Option<(PathBuf, StyleOutcome)>,
}

/// Validate everything first (recipe, index, destination, graph settings);
/// only then create missing notes and add the missing color groups to
/// `.obsidian/graph.json` (created if needed). `sizes` (`--style-graph`)
/// also sets the node/link size multipliers.
pub fn generate(store: &Store, vault: &str, recipe_path: &Path, output: &Path, sizes: bool) -> Result<GraphReport> {
    if !output.is_dir() {
        bail!("--output {} is not an existing directory (an Obsidian vault)", output.display());
    }
    let recipe = read_recipe(recipe_path)?;
    let plan = plan(store, vault, &recipe)?;
    let graph_style = GraphStyle { set_sizes: sizes, ..GraphStyle::new(&COLOR_GROUPS) };
    let published = publish(output, &plan, Some(&graph_style))?;
    Ok(GraphReport {
        title: plan.title,
        notes: published.notes,
        topics: recipe.topics.len(),
        guides: recipe.guides.len(),
        links: plan.links,
        style: published.style,
    })
}

/// What is merged into `.obsidian/graph.json`: color groups (added if their
/// query is missing) and, only if `set_sizes` (`--style-graph`), the
/// node/link size multipliers.
pub struct GraphStyle<'a> {
    pub groups: &'a [(&'a str, u32)],
    pub node_size: f64,
    pub line_size: f64,
    /// Write `node_size`/`line_size`; otherwise existing sizes are kept.
    pub set_sizes: bool,
}

impl<'a> GraphStyle<'a> {
    /// The given groups with the default sizes.
    pub fn new(groups: &'a [(&'a str, u32)]) -> Self {
        GraphStyle { groups, node_size: NODE_SIZE_MULTIPLIER, line_size: LINE_SIZE_MULTIPLIER, set_sizes: true }
    }

    /// The given groups only; sizes and every other setting are kept.
    pub fn colors(groups: &'a [(&'a str, u32)]) -> Self {
        GraphStyle { set_sizes: false, ..GraphStyle::new(groups) }
    }
}

pub struct Published {
    /// Every planned note with its outcome, in plan order.
    pub notes: Vec<(String, Outcome)>,
    pub style: Option<(PathBuf, StyleOutcome)>,
}

/// Publish a plan into the existing directory `output`. Everything is checked
/// first (folders are real directories, no note conflicts, graph settings
/// readable); only then are missing notes created and, if `style` is given,
/// those color groups merged into `.obsidian/graph.json` (the `.obsidian`
/// folder is created if missing; an existing non-directory or symlink is
/// refused).
pub fn publish(output: &Path, plan: &Plan, style: Option<&GraphStyle>) -> Result<Published> {
    let (pending, outcomes, style_plan) = prepare(output, plan, style)?;
    apply(output, plan, pending, outcomes, style_plan)
}

/// Every check [`publish`] makes before its first write, without writing:
/// folders are real directories, each note is missing or byte-identical,
/// and the graph settings are readable and mergeable. `publish` repeats
/// them, so a change in between is still caught.
pub fn check_publish(output: &Path, plan: &Plan, style: Option<&GraphStyle>) -> Result<()> {
    prepare(output, plan, style).map(|_| ())
}

type Prepared<'p> = (Vec<&'p PlannedNote>, Vec<(String, Outcome)>, Option<StylePlan>);

fn prepare<'p>(output: &Path, plan: &'p Plan, style: Option<&GraphStyle>) -> Result<Prepared<'p>> {
    // Our folders must be real directories (never symlinks out of the vault).
    for dir in &plan.dirs {
        let p = output.join(dir);
        match fs::symlink_metadata(&p) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("checking {}", p.display())),
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => bail!("{} exists but is not a directory (or is a symlink); nothing was written", p.display()),
        }
    }
    let mut pending = Vec::new();
    let mut outcomes = Vec::new();
    let mut conflicts = Vec::new();
    for note in &plan.notes {
        let dest = output.join(&note.rel);
        match check_existing(&dest, note.content.as_bytes())? {
            None => pending.push(note),
            Some(Ok(o)) => outcomes.push((note.rel.clone(), o)),
            // The same generated bytes plus only the `kortex_id` line that
            // `obsidian link-ids` inserts: unchanged, nothing to write.
            Some(Err(_)) if crate::obsidian_link::is_bound_copy(&dest, &note.content) => {
                outcomes.push((note.rel.clone(), Outcome::Unchanged))
            }
            Some(Err(e)) => conflicts.push(format!("{e:#}")),
        }
    }
    if !conflicts.is_empty() {
        bail!(
            "{} note(s) conflict; nothing was written:\n  {}",
            conflicts.len(),
            conflicts.join("\n  ")
        );
    }
    let style_plan = match style {
        Some(gs) => Some(plan_style(output, gs)?),
        None => None,
    };
    Ok((pending, outcomes, style_plan))
}

fn apply(
    output: &Path,
    plan: &Plan,
    pending: Vec<&PlannedNote>,
    mut outcomes: Vec<(String, Outcome)>,
    style_plan: Option<StylePlan>,
) -> Result<Published> {
    for dir in &plan.dirs {
        let p = output.join(dir);
        match fs::create_dir(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists && p.symlink_metadata()?.is_dir() => {}
            Err(e) => return Err(e).with_context(|| format!("creating {}", p.display())),
        }
    }
    for note in pending {
        let o = write_once(&output.join(&note.rel), note.content.as_bytes())?;
        outcomes.push((note.rel.clone(), o));
    }
    // Report in plan order.
    outcomes.sort_by_key(|(rel, _)| plan.notes.iter().position(|n| &n.rel == rel));
    let style = match style_plan {
        Some(sp) => Some((sp.path.clone(), apply_style(sp)?)),
        None => None,
    };
    Ok(Published { notes: outcomes, style })
}

fn read_recipe(path: &Path) -> Result<Recipe> {
    let meta = fs::metadata(path).with_context(|| format!("reading recipe {}", path.display()))?;
    if meta.len() > MAX_RECIPE_BYTES {
        bail!("recipe {} is larger than {MAX_RECIPE_BYTES} bytes", path.display());
    }
    let text = fs::read_to_string(path).with_context(|| format!("reading recipe {}", path.display()))?;
    parse_recipe(&text).with_context(|| format!("invalid recipe {}", path.display()))
}

// ---------------------------------------------------------------- graph style

struct StylePlan {
    path: PathBuf,
    /// Bytes read (None if the file did not exist), to detect concurrent edits.
    original: Option<Vec<u8>>,
    merged: Value,
    changed: bool,
    /// `.obsidian` did not exist when planned; created by [`apply_style`].
    create_dir: bool,
}

/// Read and merge `.obsidian/graph.json` without writing.
fn plan_style(output: &Path, style: &GraphStyle) -> Result<StylePlan> {
    let dir = output.join(".obsidian");
    let create_dir = match fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_dir() => false,
        Err(e) if e.kind() == ErrorKind::NotFound => true,
        Err(e) => return Err(e).with_context(|| format!("checking {}", dir.display())),
        Ok(_) => bail!(
            "{} exists but is not a directory (or is a symlink); Obsidian settings were left \
             untouched and nothing was written",
            dir.display()
        ),
    };
    let path = dir.join("graph.json");
    let (original, current) = match fs::symlink_metadata(&path) {
        _ if create_dir => (None, Map::new()),
        Err(e) if e.kind() == ErrorKind::NotFound => (None, Map::new()),
        Err(e) => return Err(e).with_context(|| format!("checking {}", path.display())),
        Ok(m) if m.file_type().is_file() => {
            let bytes = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            let value: Value = serde_json::from_slice(&bytes).map_err(|e| {
                anyhow!("{} is not valid JSON ({e}); it was left untouched", path.display())
            })?;
            let Value::Object(obj) = value else {
                bail!("{} is not a JSON object; it was left untouched", path.display());
            };
            (Some(bytes), obj)
        }
        Ok(_) => bail!("{} is not a regular file; it was left untouched", path.display()),
    };
    let merged = merge_style_with(current.clone(), style)
        .map_err(|e| anyhow!("{}: {e}; it was left untouched", path.display()))?;
    let changed = original.is_none() || merged != current;
    Ok(StylePlan { path, original, merged: Value::Object(merged), changed, create_dir })
}

/// Add Kortex color groups whose query is not present yet (an existing group
/// with the same query, possibly recoloured by the user, is kept as is), and
/// set node/line size. Every other key and group is preserved. This is the
/// `--style-graph` merge; publication without it uses [`GraphStyle::colors`].
pub fn merge_style(obj: Map<String, Value>) -> Result<Map<String, Value>> {
    merge_style_with(obj, &GraphStyle::new(&COLOR_GROUPS))
}

/// [`merge_style`] with given color groups and sizes. Only `colorGroups`
/// and, if `style.set_sizes`, `nodeSizeMultiplier` and `lineSizeMultiplier`
/// are touched; new groups go after existing ones, which keep their order.
pub fn merge_style_with(mut obj: Map<String, Value>, style: &GraphStyle) -> Result<Map<String, Value>> {
    let color_groups = style.groups;
    let mut groups = match obj.remove("colorGroups") {
        None => Vec::new(),
        Some(Value::Array(a)) => a,
        Some(_) => bail!("\"colorGroups\" is not an array"),
    };
    let present: HashSet<String> = groups
        .iter()
        .filter_map(|g| g.get("query").and_then(Value::as_str).map(str::to_owned))
        .collect();
    for &(query, rgb) in color_groups {
        if !present.contains(query) {
            groups.push(json!({ "query": query, "color": { "a": 1, "rgb": rgb } }));
        }
    }
    obj.insert("colorGroups".into(), Value::Array(groups));
    if style.set_sizes {
        obj.insert("nodeSizeMultiplier".into(), json!(style.node_size));
        obj.insert("lineSizeMultiplier".into(), json!(style.line_size));
    }
    Ok(obj)
}

/// Write the merged settings atomically (temporary file + rename), only if
/// something changed and the file was not modified since it was read.
fn apply_style(sp: StylePlan) -> Result<StyleOutcome> {
    if !sp.changed {
        return Ok(StyleOutcome::Unchanged);
    }
    let dir = sp.path.parent().expect("graph.json has a parent");
    if sp.create_dir {
        match fs::create_dir(dir) {
            Ok(()) => {}
            // Created meanwhile: still only a real directory is used.
            Err(e) if e.kind() == ErrorKind::AlreadyExists && dir.symlink_metadata()?.is_dir() => {}
            Err(e) => return Err(e).with_context(|| format!("creating {}", dir.display())),
        }
    }
    let mut tmp = tempfile::Builder::new()
        .prefix(".graph.json.")
        .suffix(".kortex.tmp")
        .tempfile_in(dir)
        .with_context(|| format!("creating temporary file in {}", dir.display()))?;
    let mut text = serde_json::to_string_pretty(&sp.merged)?;
    text.push('\n');
    tmp.write_all(text.as_bytes())
        .and_then(|()| tmp.as_file().sync_all())
        .with_context(|| format!("writing temporary file in {}", dir.display()))?;
    let now = match fs::read(&sp.path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("re-reading {}", sp.path.display())),
    };
    if now != sp.original {
        bail!(
            "{} changed while Kortex was updating it (is Obsidian open?); it was left as is. \
             Close the vault and retry",
            sp.path.display()
        );
    }
    match sp.original {
        None => {
            tmp.persist_noclobber(&sp.path)
                .map_err(|e| anyhow!(e.error).context(format!("creating {}", sp.path.display())))?;
            Ok(StyleOutcome::Created)
        }
        Some(_) => {
            tmp.persist(&sp.path)
                .map_err(|e| anyhow!(e.error).context(format!("replacing {}", sp.path.display())))?;
            Ok(StyleOutcome::Updated)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe(topics: &str) -> String {
        format!(
            r#"{{"title":"Mapa","guides":[{{"id":"a","title":"Guía A","source":"a.pdf"}}],"topics":{topics}}}"#
        )
    }

    #[test]
    fn titles_and_ids_are_validated() {
        for bad in ["", " x", "x ", ".x", "x.", "a/b", "a\\b", "a|b", "a#b", "a[b", "a:b", "a%b", "a\nb"] {
            assert!(validate_title(bad, "t").is_err(), "{bad:?}");
        }
        for ok in ["Integración por partes", "06 03 Integrales inmediatas, sustitución y partes"] {
            assert!(validate_title(ok, "t").is_ok(), "{ok:?}");
        }
        for bad in ["", "A", "a b", "-a", "a_b", "ñ"] {
            assert!(validate_id(bad, "id").is_err(), "{bad:?}");
        }
        assert!(validate_id("g-0603", "id").is_ok());
    }

    #[test]
    fn recipe_structure_errors() {
        let ok = recipe(r#"[{"id":"t","title":"T","refs":[{"guide":"a","page":1}]}]"#);
        assert!(parse_recipe(&ok).is_ok());
        let cases = [
            (r#"[{"id":"t","title":"T","refs":[{"guide":"z"}]}]"#, "unknown guide id"),
            (r#"[{"id":"t","title":"T","refs":[{"guide":"a","page":0}]}]"#, "integer >= 1"),
            (r#"[{"id":"t","title":"T","refs":[{"guide":"a","page":1},{"guide":"a","page":1}]}]"#, "duplicate reference"),
            (r#"[{"id":"t","title":"T","refs":[{"guide":"a"}],"extra":1}]"#, "unknown key"),
            (r#"[{"id":"t","title":"T","refs":[]}]"#, "1 to 50 entries"),
            (
                r#"[{"id":"t","title":"T","refs":[{"guide":"a"}]},{"id":"u","title":"t","refs":[{"guide":"a"}]}]"#,
                "duplicate note name",
            ),
        ];
        for (topics, needle) in cases {
            let err = format!("{:#}", parse_recipe(&recipe(topics)).unwrap_err());
            assert!(err.contains(needle), "{needle}: {err}");
        }
    }

    #[test]
    fn merge_style_keeps_foreign_and_customised_groups() {
        let current = json!({
            "colorGroups": [
                { "query": "path:Apuntes", "color": { "a": 1, "rgb": 255 } },
                { "query": "tag:#kortex/tema", "color": { "a": 1, "rgb": 123 } },
            ],
            "showTags": true,
        });
        let Value::Object(obj) = current else { unreachable!() };
        let merged = merge_style(obj).unwrap();
        let groups = merged["colorGroups"].as_array().unwrap();
        let queries: Vec<&str> = groups.iter().map(|g| g["query"].as_str().unwrap()).collect();
        assert_eq!(queries, ["path:Apuntes", "tag:#kortex/tema", "tag:#kortex/mapa", "tag:#kortex/guia"]);
        assert_eq!(groups[1]["color"]["rgb"], 123);
        assert_eq!(merged["showTags"], true);
        // Idempotent.
        assert_eq!(merge_style(merged.clone()).unwrap(), merged);
        assert!(merge_style(Map::from_iter([("colorGroups".to_string(), json!(1))])).is_err());
    }

    #[test]
    fn colors_only_merge_keeps_sizes_and_order() {
        let Value::Object(obj) = json!({
            "colorGroups": [{ "query": "tag:#kortex/guia", "color": { "a": 1, "rgb": 7 } }],
            "nodeSizeMultiplier": 3,
        }) else {
            unreachable!()
        };
        let merged = merge_style_with(obj, &GraphStyle::colors(&COLOR_GROUPS)).unwrap();
        let queries: Vec<&str> = merged["colorGroups"].as_array().unwrap().iter().map(|g| g["query"].as_str().unwrap()).collect();
        assert_eq!(queries, ["tag:#kortex/guia", "tag:#kortex/mapa", "tag:#kortex/tema"]);
        assert_eq!(merged["colorGroups"][0]["color"]["rgb"], 7);
        assert_eq!(merged["nodeSizeMultiplier"], 3);
        assert!(!merged.contains_key("lineSizeMultiplier"));
        assert_eq!(merge_style_with(merged.clone(), &GraphStyle::colors(&COLOR_GROUPS)).unwrap(), merged);
    }
}
