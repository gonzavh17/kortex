//! `kortex build`: one invocation that ingests a source folder into a vault
//! (same logic as `kortex ingest`) and publishes an automatic, path-based
//! Obsidian view of what that ingestion included.
//!
//! The view is deterministic and derived only from paths: folders holding an
//! indexed project file (`.csproj`, `.dpr`) are projects; every other source
//! is grouped by its top-level folder. No source is parsed, no relation
//! between files is inferred, and no model is called. Notes are published
//! with the never-overwrite rules of [`crate::obsidian_map::publish`], which
//! also adds the missing Kortex color groups to `.obsidian/graph.json`.
//!
//! Layout inside the Obsidian folder:
//! `Kortex/<vault>/<vault>.md` (map) and `Kortex/<vault>/Grupos/<group>.md`.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};

use crate::detail::{self, DetailCounts};
use crate::ingest::{self, IngestOptions, IngestReport};
use crate::store::Store;
use crate::obsidian::{file_url, md_escape};
use crate::obsidian_map::{self, front_matter, plural, validate_title, Plan, PlannedNote, Published, KORTEX_DIR, TAG_MAP};
use crate::vault;

pub const GROUPS_DIR: &str = "Grupos";
pub const TAG_PROJECT: &str = "kortex/proyecto";
pub const TAG_FOLDER: &str = "kortex/carpeta";

/// Indexed files whose folder is treated as a project (compared lowercase).
pub const PROJECT_EXTENSIONS: &[&str] = &["csproj", "dpr"];

/// Graph color groups added by `kortex build` when missing (same mechanism
/// and map color as `kortex obsidian graph`).
pub const COLOR_GROUPS: [(&str, u32); 3] = [
    ("tag:#kortex/mapa", 0xB39DDB),     // soft violet
    ("tag:#kortex/proyecto", 0x4DB6AC), // teal / aqua green
    ("tag:#kortex/carpeta", 0xFFB300),  // amber
];

/// Files listed per group note; the rest are counted, not listed.
pub const MAX_LISTED_FILES: usize = 200;
const MAX_NAME_CHARS: usize = 100;
const ROOT_GROUP: &str = "Raíz";

pub struct BuildOptions {
    pub excludes: Vec<PathBuf>,
    pub code: bool,
    /// Also set node/link sizes in `graph.json` (`--style-graph`). Missing
    /// color groups are added either way.
    pub style_graph: bool,
    /// Also write per-type notes (`--detail types`), see [`crate::detail`].
    pub detail: bool,
    pub graph_size: GraphSize,
}

/// Node/link sizes written by `--style-graph` (`--graph-size`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GraphSize {
    /// The same sizes as `obsidian graph` (1.6 / 1.4).
    #[default]
    Normal,
    /// Bigger nodes and links for large graphs (2.4 / 1.8).
    Large,
}

impl GraphSize {
    fn multipliers(self) -> (f64, f64) {
        match self {
            GraphSize::Normal => (obsidian_map::NODE_SIZE_MULTIPLIER, obsidian_map::LINE_SIZE_MULTIPLIER),
            GraphSize::Large => (2.4, 1.8),
        }
    }
}

/// Resolved locations, checked before anything is written.
#[derive(Debug)]
pub struct Paths {
    pub source: PathBuf,
    pub data_dir: PathBuf,
    pub obsidian: PathBuf,
}

pub enum ViewState {
    Written(ViewReport),
    /// Ingestion reported errors; no note was written.
    SkippedIngestErrors,
    /// The index is up to date but publishing the view failed.
    Failed(anyhow::Error),
}

pub struct ViewReport {
    /// `<obsidian>/Kortex/<vault>`.
    pub dir: PathBuf,
    pub projects: usize,
    pub folders: usize,
    pub sources: usize,
    pub published: Published,
    /// Present with `--detail types`.
    pub detail: Option<DetailCounts>,
}

pub struct BuildReport {
    pub vault_created: bool,
    pub ingest: IngestReport,
    /// Vault totals after ingestion: (sources, chunks).
    pub counts: (u64, u64),
    pub view: ViewState,
}

/// Validate the vault name and resolve the three locations without writing.
/// The data directory and the Obsidian folder must lie outside the source
/// tree; for paths that do not exist yet, the longest existing prefix is
/// resolved (following symlinks), so a link into the sources is caught too.
pub fn check_paths(name: &str, source: &Path, data_dir: &Path, obsidian: &Path) -> Result<Paths> {
    vault::validate_name(name)?;
    validate_title(name, "vault name")
        .with_context(|| format!("vault name {name:?} cannot be used as an Obsidian note name"))?;
    let source = source
        .canonicalize()
        .with_context(|| format!("cannot access {}", source.display()))?;
    if !source.is_dir() {
        bail!("{} is not a directory", source.display());
    }
    let data_dir = resolve_with_existing_prefix(data_dir).context("resolving the data directory")?;
    let obsidian = resolve_with_existing_prefix(obsidian).context("resolving --obsidian")?;
    if source.starts_with(obsidian.join(KORTEX_DIR)) {
        bail!(
            "the source tree {} is inside {}, where Kortex writes generated notes. Nothing was written",
            source.display(),
            obsidian.join(KORTEX_DIR).display()
        );
    }
    match fs::metadata(&obsidian) {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("checking {}", obsidian.display())),
        Ok(m) if m.is_dir() => {}
        Ok(_) => bail!("--obsidian {} exists and is not a directory. Nothing was written", obsidian.display()),
    }
    let paths = Paths { source, data_dir, obsidian };
    check_outputs(name, &paths, false)?;
    Ok(paths)
}

/// Every location `build` may create or write must resolve (symlinks and
/// `..` included, see [`resolve_with_existing_prefix`]) outside the source
/// tree: the data directory, `vaults/`, the vault folder and its database
/// file, the Obsidian folder, the generated notes folders (with `detail`,
/// also `Detalle/…`) and `.obsidian/graph.json`. Nothing is written here.
fn check_outputs(name: &str, paths: &Paths, detail: bool) -> Result<()> {
    let outside = |path: &Path, what: &str, hint: &str| -> Result<()> {
        let real = resolve_with_existing_prefix(path).with_context(|| format!("resolving {what} {}", path.display()))?;
        if real.starts_with(&paths.source) {
            let via = if real == path { String::new() } else { format!(" (it resolves to {})", real.display()) };
            bail!(
                "{what} {} is inside the source tree {}{via}; Kortex never writes into sources. \
                 {hint}. Nothing was written",
                path.display(),
                paths.source.display(),
            );
        }
        Ok(())
    };
    let data_hint = "Use a --data-dir (or KORTEX_DATA_DIR) outside it";
    outside(&paths.data_dir, "the Kortex data directory", data_hint)?;
    outside(&paths.data_dir.join("vaults"), "the vaults directory", data_hint)?;
    outside(&vault::vault_dir(&paths.data_dir, name), "the vault directory", data_hint)?;
    outside(&vault::db_path(&paths.data_dir, name), "the vault database", data_hint)?;
    let obs_hint = "Use an --obsidian folder outside it";
    outside(&paths.obsidian, "--obsidian", obs_hint)?;
    let kortex = paths.obsidian.join(KORTEX_DIR);
    outside(&kortex, "the generated notes folder", obs_hint)?;
    outside(&kortex.join(name), "the generated notes folder", obs_hint)?;
    outside(&kortex.join(name).join(GROUPS_DIR), "the generated notes folder", obs_hint)?;
    if detail {
        let det = kortex.join(name).join(detail::DETAIL_DIR);
        outside(&det, "the generated notes folder", obs_hint)?;
        outside(&det.join(detail::TYPES_DIR), "the generated notes folder", obs_hint)?;
        outside(&det.join(detail::UNITS_DIR), "the generated notes folder", obs_hint)?;
    }
    let settings = paths.obsidian.join(".obsidian");
    outside(&settings, "the Obsidian settings folder", obs_hint)?;
    outside(&settings.join("graph.json"), "the graph settings file", obs_hint)?;
    Ok(())
}

/// Absolute form of `p` as the OS would reach it, also when its tail does
/// not exist yet. Components are walked left to right: each existing one is
/// canonicalized (symlinks followed; a dangling symlink is an error, never
/// treated as a new file), a missing one is appended as is. `.` is skipped;
/// `..` drops the last missing component or, inside the existing part, goes
/// to the real parent. After leaving the missing part through `..`, the
/// next component is checked again, so `/out/missing/../alias` follows
/// `alias` if it is a symlink.
pub fn resolve_with_existing_prefix(p: &Path) -> Result<PathBuf> {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir()?.join(p) };
    let mut cur = PathBuf::new();
    // Trailing components of `cur` that do not exist; the rest is canonical.
    let mut missing = 0usize;
    for c in abs.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => cur.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // Canonical (or missing, hence not a symlink): the lexical
                // parent is the real parent.
                cur.pop();
                missing = missing.saturating_sub(1);
            }
            Component::Normal(part) => {
                let next = cur.join(part);
                if missing == 0 {
                    match fs::symlink_metadata(&next) {
                        Ok(_) => {
                            cur = next.canonicalize().with_context(|| {
                                format!("cannot resolve {} (dangling symlink?)", next.display())
                            })?;
                            continue;
                        }
                        Err(e) if e.kind() == ErrorKind::NotFound => {}
                        Err(e) => return Err(e).with_context(|| format!("checking {}", next.display())),
                    }
                }
                cur = next;
                missing += 1;
            }
        }
    }
    Ok(cur)
}

/// Ingest, then publish the view unless ingestion reported errors.
pub fn run(name: &str, paths: &Paths, opts: &BuildOptions) -> Result<BuildReport> {
    // Re-checked here (with the detail targets) so nothing is created inside
    // the sources even if the caller skipped [`check_paths`].
    check_outputs(name, paths, opts.detail)?;
    let (mut store, vault_created) = vault::open_or_create(&paths.data_dir, name)?;
    let ingest = ingest::ingest_dir(
        &mut store,
        &paths.source,
        &IngestOptions { excludes: opts.excludes.clone(), code: opts.code },
    )?;
    let counts = store.counts()?;
    let view = if !ingest.errors.is_empty() {
        // A partial view would later conflict with the complete one, so
        // nothing is written: fixing or excluding the files and rerunning
        // the same command is enough.
        ViewState::SkippedIngestErrors
    } else {
        match write_view(&store, name, paths, &ingest.sources, opts) {
            Ok(v) => ViewState::Written(v),
            Err(e) => ViewState::Failed(e),
        }
    };
    Ok(BuildReport { vault_created, ingest, counts, view })
}

fn write_view(store: &Store, name: &str, paths: &Paths, sources: &[String], opts: &BuildOptions) -> Result<ViewReport> {
    let mut view = plan_view(name, &paths.source, sources)?;
    // Detail notes are planned (sources re-hashed and parsed) before
    // anything is written, and published together with the basic view.
    let mut groups: Vec<(&str, u32)> = COLOR_GROUPS.to_vec();
    let detail = if opts.detail {
        let mut reserved: Vec<String> = view.groups.iter().map(|g| g.name.clone()).collect();
        reserved.push(name.to_string());
        let d = detail::plan_detail(store, name, &paths.source, sources, &view.groups, &reserved)?;
        view.plan.dirs.extend(d.dirs);
        view.plan.notes.extend(d.notes);
        groups.extend_from_slice(&detail::COLOR_GROUPS);
        Some(d.counts)
    } else {
        None
    };
    let (node_size, line_size) = opts.graph_size.multipliers();
    // Colors always; sizes only with `--style-graph`. `publish` validates
    // `.obsidian` (real directory, readable graph.json) and creates it if
    // missing, after the notes.
    let graph_style =
        obsidian_map::GraphStyle { groups: &groups, node_size, line_size, set_sizes: opts.style_graph };
    fs::create_dir_all(&paths.obsidian)
        .with_context(|| format!("creating {}", paths.obsidian.display()))?;
    let published = obsidian_map::publish(&paths.obsidian, &view.plan, Some(&graph_style))?;
    Ok(ViewReport {
        dir: paths.obsidian.join(KORTEX_DIR).join(name),
        projects: view.projects,
        folders: view.folders,
        sources: sources.len(),
        published,
        detail,
    })
}

// ---------------------------------------------------------------- view plan

pub struct ViewPlan {
    pub plan: Plan,
    pub projects: usize,
    pub folders: usize,
    /// The groups, in note order.
    pub groups: Vec<GroupInfo>,
}

/// A group of the basic view, for notes that link back to it.
#[derive(Debug, Clone)]
pub struct GroupInfo {
    /// Folder relative to the source root (`""` is the root).
    pub dir: PathBuf,
    pub name: String,
    /// Wikilink target of the group note (no `.md`).
    pub target: String,
    pub project: bool,
    /// Sources (relative paths) assigned to the group.
    pub files: Vec<PathBuf>,
}

struct Group {
    /// Folder relative to the source root (`""` is the root itself).
    dir: PathBuf,
    /// Project files directly in `dir` (empty for folder groups).
    descriptors: Vec<PathBuf>,
    files: Vec<PathBuf>,
    name: String,
}

/// Group `sources` (canonical paths under `root`) and render the notes.
pub fn plan_view(vault: &str, root: &Path, sources: &[String]) -> Result<ViewPlan> {
    let mut rels = sources
        .iter()
        .map(|s| {
            Path::new(s)
                .strip_prefix(root)
                .map(Path::to_path_buf)
                .map_err(|_| anyhow!("source {s} is not under {}", root.display()))
        })
        .collect::<Result<Vec<_>>>()?;
    rels.sort();

    let mut projects: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for r in rels.iter().filter(|r| is_project_file(r)) {
        projects.entry(parent(r)).or_default().push(r.clone());
    }
    let mut by_dir: BTreeMap<PathBuf, Group> = BTreeMap::new();
    for r in &rels {
        let parent = parent(r);
        // The deepest project folder containing the file, else its top folder.
        let dir = match parent.ancestors().find(|a| projects.contains_key(*a)) {
            Some(d) => d.to_path_buf(),
            None => top_folder(r),
        };
        by_dir
            .entry(dir.clone())
            .or_insert_with(|| Group {
                descriptors: projects.get(&dir).cloned().unwrap_or_default(),
                dir,
                files: Vec::new(),
                name: String::new(),
            })
            .files
            .push(r.clone());
    }
    let mut groups: Vec<Group> = by_dir.into_values().collect();
    let mut taken = HashSet::new();
    for g in &mut groups {
        let raw = match g.descriptors.first() {
            Some(d) => d.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            None if g.dir.as_os_str().is_empty() => ROOT_GROUP.to_string(),
            None => g.dir.iter().map(|c| c.to_string_lossy()).collect::<Vec<_>>().join(" - "),
        };
        g.name = unique_name(&sanitize_name(&raw), &mut taken);
        validate_title(&g.name, "group name")?;
    }

    let base = format!("{KORTEX_DIR}/{vault}");
    let map_target = format!("{base}/{vault}");
    let group_target = |g: &Group| format!("{base}/{GROUPS_DIR}/{}", g.name);
    let root_str = root.to_string_lossy();
    let abs_dir = |dir: &Path| {
        if dir.as_os_str().is_empty() {
            root_str.to_string()
        } else {
            root.join(dir).to_string_lossy().into_owned()
        }
    };
    let dir_label = |dir: &Path| {
        if dir.as_os_str().is_empty() {
            "raíz del origen".to_string()
        } else {
            md_escape(&dir.to_string_lossy())
        }
    };
    let (project_groups, folder_groups): (Vec<&Group>, Vec<&Group>) =
        groups.iter().partition(|g| !g.descriptors.is_empty());

    let mut notes = Vec::new();

    // Central map note.
    let mut s = front_matter(vault, "map", vault, TAG_MAP);
    let _ = writeln!(s, "# {}\n", md_escape(vault));
    let _ = writeln!(
        s,
        "> [!note] Generado por Kortex a partir de la ingesta de [{}]({}) en el vault `{vault}`.\n\
         > Este mapa describe la organización por rutas y descriptores de proyecto (`.csproj`, `.dpr`):\n\
         > agrupa los archivos por carpeta. No describe relaciones de ejecución, dependencias ni el\n\
         > contenido del código; para el contenido, buscá en el vault con `kortex search` o MCP.\n",
        md_escape(&root_str),
        file_url(&root_str)
    );
    let n = rels.len();
    let _ = writeln!(
        s,
        "{n} {} de esta ingesta en {} {}.\n",
        plural(n, "fuente", "fuentes"),
        groups.len(),
        plural(groups.len(), "grupo", "grupos")
    );
    let entry = |g: &Group| {
        let k = g.files.len();
        format!(
            "- [[{}|{}]]: {}, {k} {}",
            group_target(g),
            g.name,
            dir_label(&g.dir),
            plural(k, "archivo", "archivos")
        )
    };
    let _ = writeln!(s, "## Proyectos\n");
    if project_groups.is_empty() {
        let _ = writeln!(
            s,
            "No hay archivos de proyecto (`.csproj`, `.dpr`) entre las fuentes de esta ingesta; \
             las fuentes se agrupan por carpeta."
        );
    }
    for &g in &project_groups {
        let _ = writeln!(s, "{}", entry(g));
    }
    if !folder_groups.is_empty() {
        let _ = writeln!(s, "\n## Carpetas\n");
        for &g in &folder_groups {
            let _ = writeln!(s, "{}", entry(g));
        }
    }
    notes.push(PlannedNote { rel: format!("{map_target}.md"), content: s });

    // One note per group, linking back to the map and out to the originals.
    for g in &groups {
        let project = !g.descriptors.is_empty();
        let (kind, tag) = if project { ("project", TAG_PROJECT) } else { ("folder", TAG_FOLDER) };
        let mut s = front_matter(vault, kind, vault, tag);
        let _ = writeln!(s, "# {}\n", md_escape(&g.name));
        let how = if project {
            "archivos bajo la carpeta de un archivo de proyecto"
        } else if g.dir.as_os_str().is_empty() {
            "archivos sueltos en la raíz del origen, sin proyecto detectado"
        } else {
            "archivos bajo esta carpeta, sin proyecto detectado"
        };
        let _ = writeln!(
            s,
            "> [!note] Generado por Kortex. Grupo del mapa [[{map_target}|{vault}]], formado por ruta: {how}.\n\
             > No implica relaciones de ejecución ni dependencias.\n"
        );
        let dir = abs_dir(&g.dir);
        let _ = writeln!(s, "Carpeta: [{}]({})\n", dir_label(&g.dir), file_url(&dir));
        if project {
            let _ = writeln!(s, "## Descriptores de proyecto\n");
            for d in &g.descriptors {
                let _ = writeln!(s, "- {}", file_link(root, &g.dir, d));
            }
            s.push('\n');
        }
        let _ = writeln!(s, "## Archivos ({})\n", g.files.len());
        for f in g.files.iter().take(MAX_LISTED_FILES) {
            let _ = writeln!(s, "- {}", file_link(root, &g.dir, f));
        }
        if g.files.len() > MAX_LISTED_FILES {
            let _ = writeln!(
                s,
                "- … y {} archivos más; buscalos con `kortex search {vault} <términos>`.",
                g.files.len() - MAX_LISTED_FILES
            );
        }
        notes.push(PlannedNote { rel: format!("{}.md", group_target(g)), content: s });
    }

    let plan = Plan {
        title: vault.to_string(),
        dirs: vec![KORTEX_DIR.to_string(), base.clone(), format!("{base}/{GROUPS_DIR}")],
        notes,
        links: Vec::new(),
    };
    let infos = groups
        .iter()
        .map(|g| GroupInfo {
            dir: g.dir.clone(),
            name: g.name.clone(),
            target: group_target(g),
            project: !g.descriptors.is_empty(),
            files: g.files.clone(),
        })
        .collect();
    Ok(ViewPlan { plan, projects: project_groups.len(), folders: folder_groups.len(), groups: infos })
}

/// `[path relative to the group folder](file:// URL of the original)`.
fn file_link(root: &Path, group_dir: &Path, rel: &Path) -> String {
    let shown = rel.strip_prefix(group_dir).unwrap_or(rel);
    let abs = root.join(rel);
    format!("[{}]({})", md_escape(&shown.to_string_lossy()), file_url(&abs.to_string_lossy()))
}

fn is_project_file(rel: &Path) -> bool {
    rel.extension()
        .is_some_and(|e| PROJECT_EXTENSIONS.contains(&e.to_string_lossy().to_ascii_lowercase().as_str()))
}

fn parent(rel: &Path) -> PathBuf {
    rel.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// First folder of `rel`, or `""` for files directly in the root.
fn top_folder(rel: &Path) -> PathBuf {
    let mut it = rel.components();
    match (it.next(), it.next()) {
        (Some(first), Some(_)) => PathBuf::from(first.as_os_str()),
        _ => PathBuf::new(),
    }
}

/// Make a folder or project name a safe note name: forbidden and control
/// characters become `_`, surrounding spaces and dots are dropped.
pub(crate) fn sanitize_name(raw: &str) -> String {
    const FORBIDDEN: &str = "/\\:*?\"<>|#^[]%";
    let mut s: String = raw
        .chars()
        .map(|c| if c.is_control() || FORBIDDEN.contains(c) { '_' } else { c })
        .take(MAX_NAME_CHARS)
        .collect();
    loop {
        let t = s.trim().trim_matches('.');
        if t.len() == s.len() {
            break;
        }
        s = t.to_string();
    }
    if s.is_empty() {
        "Grupo".to_string()
    } else {
        s
    }
}

/// `name`, or `name (2)`, `name (3)`, … if already used (ignoring case).
pub(crate) fn unique_name(name: &str, taken: &mut HashSet<String>) -> String {
    let mut candidate = name.to_string();
    let mut k = 2;
    while !taken.insert(candidate.to_lowercase()) {
        candidate = format!("{name} ({k})");
        k += 1;
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(vp: &ViewPlan) -> Vec<String> {
        vp.plan.notes.iter().map(|n| n.rel.clone()).collect()
    }

    #[test]
    fn groups_by_deepest_project_then_top_folder() {
        let root = Path::new("/r");
        let src: Vec<String> = [
            "Banco/Banco.csproj",
            "Banco/Program.cs",
            "Banco/Modelos/Cuenta.cs",
            "Banco/Tools/Gen/Gen.csproj",
            "Banco/Tools/Gen/Main.cs",
            "delphi/app/App.DPR",
            "delphi/app/Main.pas",
            "delphi/README.md",
            "docs/a/b.md",
            "Legacy.sln",
        ]
        .iter()
        .map(|r| format!("/r/{r}"))
        .collect();
        let vp = plan_view("legado", root, &src).unwrap();
        assert_eq!((vp.projects, vp.folders), (3, 3));
        assert_eq!(
            names(&vp),
            [
                "Kortex/legado/legado.md",
                "Kortex/legado/Grupos/Raíz.md",
                "Kortex/legado/Grupos/Banco.md",
                "Kortex/legado/Grupos/Gen.md",
                "Kortex/legado/Grupos/delphi.md",
                "Kortex/legado/Grupos/App.md",
                "Kortex/legado/Grupos/docs.md",
            ]
        );
        let banco = &vp.plan.notes[2].content;
        assert!(banco.contains("## Archivos (3)"), "{banco}");
        assert!(banco.contains("[Modelos/Cuenta.cs](file:///r/Banco/Modelos/Cuenta.cs)"), "{banco}");
        assert!(!banco.contains("Main.cs"), "nested project has its own group");
        assert!(banco.contains("[[Kortex/legado/legado|legado]]"));
        // Deterministic.
        let again = plan_view("legado", root, &src).unwrap();
        let contents = |v: &ViewPlan| v.plan.notes.iter().map(|n| n.content.clone()).collect::<Vec<_>>();
        assert_eq!(contents(&vp), contents(&again));
    }

    #[test]
    fn names_are_safe_and_unique() {
        assert_eq!(sanitize_name(" .a:b[c]. "), "a_b_c_");
        assert_eq!(sanitize_name(". . "), "Grupo");
        let mut taken = HashSet::new();
        assert_eq!(unique_name("Banco", &mut taken), "Banco");
        assert_eq!(unique_name("banco", &mut taken), "banco (2)");
        assert_eq!(unique_name("BANCO", &mut taken), "BANCO (3)");
        // Two projects with the same stem in different folders.
        let src = vec!["/r/a/App.dpr".to_string(), "/r/b/App.dpr".to_string()];
        let vp = plan_view("v", Path::new("/r"), &src).unwrap();
        assert_eq!(names(&vp)[1..], ["Kortex/v/Grupos/App.md", "Kortex/v/Grupos/App (2).md"]);
    }

    #[test]
    fn resolves_missing_suffix_against_existing_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let got = resolve_with_existing_prefix(&tmp.path().join("nuevo/./x/../y")).unwrap();
        assert_eq!(got, base.join("nuevo/y"));
        #[cfg(unix)]
        {
            fs::create_dir(base.join("real")).unwrap();
            std::os::unix::fs::symlink(base.join("real"), base.join("enlace")).unwrap();
            let got = resolve_with_existing_prefix(&base.join("enlace/nuevo")).unwrap();
            assert_eq!(got, base.join("real/nuevo"));
            // Back out of a missing part with `..`: the next existing
            // component is resolved again, not appended as is.
            let got = resolve_with_existing_prefix(&base.join("falta/../enlace/x")).unwrap();
            assert_eq!(got, base.join("real/x"));
            let got = resolve_with_existing_prefix(&base.join("falta/otra/../../enlace")).unwrap();
            assert_eq!(got, base.join("real"));
            // `..` inside the existing part goes to the real parent.
            let got = resolve_with_existing_prefix(&base.join("enlace/../y")).unwrap();
            assert_eq!(got, base.join("y"));
            // Dangling symlinks are errors, not new paths.
            std::os::unix::fs::symlink(base.join("no-existe"), base.join("colgante")).unwrap();
            let err = resolve_with_existing_prefix(&base.join("colgante")).unwrap_err();
            assert!(format!("{err:#}").contains("dangling symlink"), "{err:#}");
            assert!(resolve_with_existing_prefix(&base.join("colgante/x")).is_err());
        }
    }
}
