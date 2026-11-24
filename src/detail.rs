//! `kortex build --detail types`: one short note per C# type and per Delphi
//! unit and class, plus an index, under `Kortex/<vault>/Detalle/`.
//!
//! Inputs are the `.cs` and `.pas` sources of the current ingestion. Each
//! file is read again, checked against the SHA-256 stored in the index and
//! decoded exactly like ingestion did ([`crate::ingest::decode_code`]), so
//! every cited line is the indexed line. C# comes from the Tree-sitter syntax
//! tree ([`crate::csharp`]); Delphi from a small lexer ([`crate::delphi`]).
//!
//! Relations are only names resolved inside the indexed sources:
//! - C#: base types (`hereda de` / `implementa` / `extiende`), field and
//!   property types and `new T(...)`; looked up in the type's own nesting,
//!   its namespace and parents, then the file's `using` namespaces. A level
//!   with several candidates (after preferring the same project) is
//!   ambiguous and the relation is omitted; names not declared in the
//!   indexed sources (framework/SDK types) are omitted too.
//! - Delphi: `uses` entries and base classes whose name matches exactly one
//!   indexed unit / class (case-insensitive).
//!
//! Nothing about execution or call flow is inferred.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::build::{sanitize_name, unique_name, GroupInfo};
use crate::csharp::{self, Kind, RefKind, TypeRef};
use crate::delphi;
use crate::ingest::{decode_code, sha256_hex};
use crate::obsidian::{file_url, md_escape};
use crate::obsidian_map::{front_matter, plural, validate_title, PlannedNote, KORTEX_DIR, TAG_MAP};
use crate::store::Store;

pub const DETAIL_DIR: &str = "Detalle";
pub const TYPES_DIR: &str = "Tipos";
pub const UNITS_DIR: &str = "Unidades";
pub const INDEX_NOTE: &str = "Índice de tipos";

pub const TAG_CLASS: &str = "kortex/clase";
pub const TAG_TYPE: &str = "kortex/tipo";
pub const TAG_UNIT: &str = "kortex/unidad";

/// Color groups added for the detail notes (the index uses the map's tag).
pub const COLOR_GROUPS: [(&str, u32); 3] = [
    ("tag:#kortex/clase", 0xE57373),  // coral red: C# and Delphi classes
    ("tag:#kortex/tipo", 0x64B5F6),   // light blue: interfaces, structs, enums
    ("tag:#kortex/unidad", 0x81C784), // green: Delphi units
];

/// Relations listed per note; the rest are counted.
const MAX_RELATIONS: usize = 60;

#[derive(Debug, Default, Clone)]
pub struct DetailCounts {
    pub cs_types: usize,
    pub cs_classes: usize,
    pub delphi_units: usize,
    pub delphi_classes: usize,
    /// Distinct relations written as links.
    pub links: usize,
    /// References with several possible targets (omitted).
    pub ambiguous: usize,
    /// References to names not declared in the indexed sources (omitted).
    pub unresolved: usize,
    /// C# files where the parser recovered from syntax errors.
    pub syntax_errors: usize,
}

pub struct DetailPlan {
    pub dirs: Vec<String>,
    pub notes: Vec<PlannedNote>,
    pub counts: DetailCounts,
}

struct SrcFile {
    rel: PathBuf,
    abs: String,
    usings: Vec<String>,
}

type TypeKey = (usize, String, Vec<(String, usize)>, String, usize);

struct CsType {
    kind: Kind,
    name: String,
    type_params: Vec<String>,
    namespace: String,
    outer: Vec<(String, usize)>,
    group: usize,
    /// (file, start, end, partial)
    decls: Vec<(usize, usize, usize, bool)>,
    refs: Vec<(RefKind, TypeRef, usize)>,
}

struct PasUnit {
    file: usize,
    group: usize,
    name: String,
    line: usize,
    uses: Vec<(String, usize)>,
    classes: Vec<usize>,
}

struct PasClass {
    unit: usize,
    name: String,
    line: usize,
    bases: Vec<(String, usize)>,
}

enum Res {
    Found(usize),
    Ambiguous,
    NotFound,
}

struct Rel {
    label: &'static str,
    target: usize, // note index
    file: usize,
    line: usize,
    extra: usize,
}

/// Plan the detail notes. `groups` are the basic view's groups (every
/// source of this ingestion belongs to one); `reserved` are note names
/// already used by the basic view.
pub fn plan_detail(
    store: &Store,
    vault: &str,
    root: &Path,
    sources: &[String],
    groups: &[GroupInfo],
    reserved: &[String],
) -> Result<DetailPlan> {
    let group_of: HashMap<&Path, usize> = groups
        .iter()
        .enumerate()
        .flat_map(|(gi, g)| g.files.iter().map(move |f| (f.as_path(), gi)))
        .collect();
    let mut inputs: Vec<(PathBuf, &String, String)> = sources
        .iter()
        .filter_map(|s| {
            let rel = Path::new(s).strip_prefix(root).ok()?.to_path_buf();
            let ext = rel.extension()?.to_string_lossy().to_ascii_lowercase();
            matches!(ext.as_str(), "cs" | "pas").then_some((rel, s, ext))
        })
        .collect();
    inputs.sort();

    let mut counts = DetailCounts::default();
    let mut files: Vec<SrcFile> = Vec::new();
    let mut types: BTreeMap<TypeKey, CsType> = BTreeMap::new();
    let mut units: Vec<PasUnit> = Vec::new();
    let mut classes: Vec<PasClass> = Vec::new();
    let mut stale = Vec::new();
    for (rel, abs, ext) in inputs {
        let bytes = std::fs::read(abs).with_context(|| format!("reading {abs}"))?;
        if store.source_hash(abs)?.as_deref() != Some(sha256_hex(&bytes).as_str()) {
            stale.push(rel.display().to_string());
            continue;
        }
        let (text, _) = decode_code(&bytes, false).with_context(|| format!("decoding {abs}"))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let group = *group_of
            .get(rel.as_path())
            .with_context(|| format!("{} is not in any group of the view", rel.display()))?;
        let file = files.len();
        if ext == "cs" {
            let parsed = csharp::parse(text).with_context(|| format!("parsing {abs}"))?;
            counts.syntax_errors += usize::from(parsed.has_errors);
            files.push(SrcFile { rel, abs: abs.clone(), usings: parsed.usings });
            for d in parsed.decls {
                let key = (group, d.namespace.clone(), d.outer.clone(), d.name.clone(), d.type_params.len());
                let t = types.entry(key).or_insert_with(|| CsType {
                    kind: d.kind,
                    name: d.name.clone(),
                    type_params: d.type_params.clone(),
                    namespace: d.namespace.clone(),
                    outer: d.outer.clone(),
                    group,
                    decls: Vec::new(),
                    refs: Vec::new(),
                });
                t.decls.push((file, d.start_line, d.end_line, d.partial));
                t.refs.extend(d.refs.into_iter().map(|(k, r)| (k, r, file)));
            }
        } else {
            let u = delphi::parse(text);
            let stem = rel.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            files.push(SrcFile { rel, abs: abs.clone(), usings: Vec::new() });
            let ui = units.len();
            let mut cls = Vec::new();
            for c in u.classes {
                cls.push(classes.len());
                classes.push(PasClass { unit: ui, name: c.name, line: c.line, bases: c.bases });
            }
            units.push(PasUnit {
                file,
                group,
                name: u.name.unwrap_or(stem),
                line: u.line.max(1),
                uses: u.uses,
                classes: cls,
            });
        }
    }
    if !stale.is_empty() {
        bail!(
            "{} source file(s) changed since they were indexed ({}); rerun the same command so the \
             index and the detail notes describe the same bytes",
            stale.len(),
            stale.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
        );
    }
    let keys: Vec<TypeKey> = types.keys().cloned().collect();
    let types: Vec<CsType> = types.into_values().collect();
    let key_index: HashMap<&TypeKey, usize> = keys.iter().enumerate().map(|(i, k)| (k, i)).collect();

    // ---- note names: short, qualified only where they collide
    let gname = |g: usize| groups[g].name.as_str();
    let mut cands: Vec<[String; 3]> = Vec::new();
    for t in &types {
        let short = cs_display(t);
        let ns = if t.namespace.is_empty() { gname(t.group).to_string() } else { t.namespace.clone() };
        cands.push([short.clone(), format!("{short} ({ns})"), format!("{short} ({ns}, {})", gname(t.group))]);
    }
    for c in &classes {
        let u = &units[c.unit];
        cands.push([c.name.clone(), format!("{} ({})", c.name, u.name), format!("{} ({}, {})", c.name, u.name, gname(u.group))]);
    }
    for u in &units {
        cands.push([u.name.clone(), format!("{} (unidad)", u.name), format!("{} (unidad, {})", u.name, gname(u.group))]);
    }
    let mut taken: HashSet<String> = reserved.iter().map(|r| r.to_lowercase()).collect();
    taken.insert(INDEX_NOTE.to_lowercase());
    let names = assign_names(&cands, &mut taken);
    for n in &names {
        validate_title(n, "detail note name")?;
    }
    // Note index layout: [types..., delphi classes..., units...].
    let (nt, nc) = (types.len(), classes.len());
    let base = format!("{KORTEX_DIR}/{vault}");
    let det = format!("{base}/{DETAIL_DIR}");
    let index_target = format!("{det}/{INDEX_NOTE}");
    let target = |i: usize| {
        let dir = if i < nt + nc { TYPES_DIR } else { UNITS_DIR };
        format!("{det}/{dir}/{}", names[i])
    };
    let link = |i: usize| format!("[[{}|{}]]", target(i), names[i]);
    let map_link = format!("[[{base}/{vault}|{vault}]]");
    let index_link = format!("[[{index_target}|{INDEX_NOTE}]]");
    let group_link = |g: usize| format!("[[{}|{}]]", groups[g].target, groups[g].name);
    let cite = |file: usize, a: usize, b: Option<usize>| {
        let f = &files[file];
        let rel = f.rel.to_string_lossy();
        let text = match b {
            Some(b) => format!("{rel}:{a}-{b}"),
            None => format!("{rel}:{a}"),
        };
        format!("[{}]({})", md_escape(&text), file_url(&f.abs))
    };

    // ---- C# relations
    let mut by_name: HashMap<(&str, usize), Vec<usize>> = HashMap::new();
    for (i, t) in types.iter().enumerate() {
        by_name.entry((t.name.as_str(), t.type_params.len())).or_default().push(i);
    }
    let mut cs_rels: Vec<Vec<Rel>> = Vec::new();
    for (i, t) in types.iter().enumerate() {
        let mut found: Vec<Rel> = Vec::new();
        for (kind, r, file) in &t.refs {
            match resolve(&types, &by_name, i, r, &files[*file].usings) {
                Res::Found(j) if j == i => {}
                Res::Found(j) => {
                    let label = match kind {
                        RefKind::Base if t.kind == Kind::Interface => "extiende",
                        RefKind::Base if types[j].kind == Kind::Interface => "implementa",
                        RefKind::Base => "hereda de",
                        RefKind::Field => "campo",
                        RefKind::Property => "propiedad",
                        RefKind::New => "crea (new)",
                    };
                    found.push(Rel { label, target: j, file: *file, line: r.line, extra: 0 });
                }
                Res::Ambiguous => counts.ambiguous += 1,
                Res::NotFound => counts.unresolved += 1,
            }
        }
        cs_rels.push(dedupe(found, &files));
    }

    // ---- Delphi relations
    let mut units_by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, u) in units.iter().enumerate() {
        units_by_name.entry(u.name.to_lowercase()).or_default().push(i);
    }
    let mut classes_by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, c) in classes.iter().enumerate() {
        classes_by_name.entry(c.name.to_lowercase()).or_default().push(i);
    }
    let mut unit_uses: Vec<(Vec<Rel>, Vec<String>)> = Vec::new();
    for u in &units {
        let (mut found, mut unresolved) = (Vec::new(), Vec::new());
        for (name, line) in &u.uses {
            match units_by_name.get(&name.to_lowercase()).map(Vec::as_slice) {
                Some([j]) => found.push(Rel { label: "usa", target: nt + nc + j, file: u.file, line: *line, extra: 0 }),
                Some(_) => {
                    counts.ambiguous += 1;
                    unresolved.push(name.clone());
                }
                None => {
                    counts.unresolved += 1;
                    unresolved.push(name.clone());
                }
            }
        }
        unit_uses.push((dedupe(found, &files), unresolved));
    }
    let mut class_rels: Vec<Vec<Rel>> = Vec::new();
    for (ci, c) in classes.iter().enumerate() {
        let unit = &units[c.unit];
        let used: HashSet<usize> = unit_uses[c.unit].0.iter().map(|r| r.target - nt - nc).collect();
        let mut found = Vec::new();
        for (bi, (base_name, line)) in c.bases.iter().enumerate() {
            let short = base_name.rsplit('.').next().unwrap_or(base_name).to_lowercase();
            let all = classes_by_name.get(&short).cloned().unwrap_or_default();
            let pick = match all.as_slice() {
                [] => None,
                [j] => Some(*j),
                many => {
                    let same: Vec<usize> = many.iter().copied().filter(|&j| classes[j].unit == c.unit).collect();
                    let via: Vec<usize> = many.iter().copied().filter(|&j| used.contains(&classes[j].unit)).collect();
                    match (same.as_slice(), via.as_slice()) {
                        ([j], _) | ([], [j]) => Some(*j),
                        _ => {
                            counts.ambiguous += 1;
                            continue;
                        }
                    }
                }
            };
            match pick {
                Some(j) if j == ci => {}
                Some(j) => found.push(Rel {
                    label: if bi == 0 { "hereda de" } else { "implementa" },
                    target: nt + j,
                    file: unit.file,
                    line: *line,
                    extra: 0,
                }),
                None => counts.unresolved += 1,
            }
        }
        class_rels.push(dedupe(found, &files));
    }

    counts.cs_types = types.len();
    counts.cs_classes = types.iter().filter(|t| t.kind == Kind::Class).count();
    counts.delphi_units = units.len();
    counts.delphi_classes = classes.len();
    counts.links = cs_rels.iter().chain(&class_rels).map(Vec::len).sum::<usize>()
        + unit_uses.iter().map(|(r, _)| r.len()).sum::<usize>();

    let rel_lines = |s: &mut String, rels: &[Rel]| {
        let _ = writeln!(s, "## Relaciones\n");
        if rels.is_empty() {
            let _ = writeln!(s, "Sin relaciones resueltas dentro del índice.");
        }
        for r in rels.iter().take(MAX_RELATIONS) {
            let more = if r.extra > 0 { format!(" (+{} más)", r.extra) } else { String::new() };
            let _ = writeln!(s, "- {} {} · {}{more}", r.label, link(r.target), cite(r.file, r.line, None));
        }
        if rels.len() > MAX_RELATIONS {
            let _ = writeln!(s, "- … y {} relaciones más.", rels.len() - MAX_RELATIONS);
        }
    };

    let mut notes = Vec::new();

    // ---- index
    let mut s = front_matter(vault, "detail-index", vault, TAG_MAP);
    let _ = writeln!(s, "# {INDEX_NOTE}\n");
    let _ = writeln!(
        s,
        "> [!note] Generado por Kortex desde las fuentes C# y Delphi de esta ingesta (árbol sintáctico para C#,\n\
         > lexer para Delphi). Muestra declaraciones y relaciones resueltas sin ambigüedad dentro del índice;\n\
         > no describe flujos de ejecución. Mapa: {map_link}.\n"
    );
    let _ = writeln!(
        s,
        "{} {} C#, {} {} Delphi y {} {} Delphi.\n",
        types.len(),
        plural(types.len(), "tipo", "tipos"),
        units.len(),
        plural(units.len(), "unidad", "unidades"),
        classes.len(),
        plural(classes.len(), "clase", "clases"),
    );
    if types.is_empty() && units.is_empty() {
        let _ = writeln!(s, "No hay fuentes `.cs` ni `.pas` con declaraciones en esta ingesta.");
    }
    for (gi, g) in groups.iter().enumerate() {
        let ts: Vec<usize> = (0..nt).filter(|&i| types[i].group == gi).collect();
        let us: Vec<usize> = (0..units.len()).filter(|&i| units[i].group == gi).collect();
        if ts.is_empty() && us.is_empty() {
            continue;
        }
        let _ = writeln!(s, "## {}\n", md_escape(&g.name));
        let _ = writeln!(s, "Grupo: {}\n", group_link(gi));
        for i in ts {
            let t = &types[i];
            let ns = if t.namespace.is_empty() { String::new() } else { format!(" · {}", md_escape(&t.namespace)) };
            let _ = writeln!(s, "- {} · {}{ns}", link(i), kind_label(t.kind));
        }
        for ui in us {
            let _ = writeln!(s, "- {} · unidad Delphi", link(nt + nc + ui));
            for &ci in &units[ui].classes {
                let _ = writeln!(s, "  - {} · clase Delphi", link(nt + ci));
            }
        }
        s.push('\n');
    }
    notes.push(PlannedNote { rel: format!("{index_target}.md"), content: s.trim_end().to_string() + "\n" });

    // ---- C# types
    for (i, t) in types.iter().enumerate() {
        let tag = if t.kind == Kind::Class { TAG_CLASS } else { TAG_TYPE };
        let mut s = front_matter(vault, "type", vault, tag);
        let _ = writeln!(s, "# {}\n", md_escape(&names[i]));
        let mut label = kind_label(t.kind).to_string();
        label[..1].make_ascii_uppercase();
        let _ = writeln!(
            s,
            "> [!note] Generado por Kortex. {label} C# del grupo {} · {index_link}.\n",
            group_link(t.group)
        );
        let full = full_name(t);
        let _ = writeln!(s, "- Nombre completo: {}", md_escape(&full));
        let ns = if t.namespace.is_empty() { "(global)".to_string() } else { md_escape(&t.namespace) };
        let _ = writeln!(s, "- Espacio de nombres: {ns}");
        if let Some((oname, oarity)) = t.outer.last() {
            let okey = (t.group, t.namespace.clone(), t.outer[..t.outer.len() - 1].to_vec(), oname.clone(), *oarity);
            if let Some(&o) = key_index.get(&okey) {
                let _ = writeln!(s, "- Contenido en: {}", link(o));
            }
        }
        let _ = writeln!(s, "\n## Declaraciones\n");
        for &(file, a, b, partial) in &t.decls {
            let p = if partial { " · parcial" } else { "" };
            let _ = writeln!(s, "- {}{p}", cite(file, a, Some(b)));
        }
        s.push('\n');
        rel_lines(&mut s, &cs_rels[i]);
        notes.push(PlannedNote { rel: format!("{}.md", target(i)), content: s });
    }

    // ---- Delphi classes
    for (ci, c) in classes.iter().enumerate() {
        let u = &units[c.unit];
        let mut s = front_matter(vault, "type", vault, TAG_CLASS);
        let _ = writeln!(s, "# {}\n", md_escape(&names[nt + ci]));
        let _ = writeln!(
            s,
            "> [!note] Generado por Kortex. Clase Delphi de la unidad {} · grupo {} · {index_link}.\n",
            link(nt + nc + c.unit),
            group_link(u.group)
        );
        let _ = writeln!(s, "## Declaración\n\n- {}\n", cite(u.file, c.line, None));
        rel_lines(&mut s, &class_rels[ci]);
        notes.push(PlannedNote { rel: format!("{}.md", target(nt + ci)), content: s });
    }

    // ---- Delphi units
    for (ui, u) in units.iter().enumerate() {
        let i = nt + nc + ui;
        let mut s = front_matter(vault, "unit", vault, TAG_UNIT);
        let _ = writeln!(s, "# {}\n", md_escape(&names[i]));
        let _ = writeln!(
            s,
            "> [!note] Generado por Kortex. Unidad Delphi del grupo {} · {index_link}.\n",
            group_link(u.group)
        );
        let _ = writeln!(s, "Archivo: {}\n", cite(u.file, u.line, None));
        let _ = writeln!(s, "## Clases\n");
        if u.classes.is_empty() {
            let _ = writeln!(s, "Sin declaraciones de clase reconocidas.");
        }
        for &ci in &u.classes {
            let _ = writeln!(s, "- {} · {}", link(nt + ci), cite(u.file, classes[ci].line, None));
        }
        let (uses, unresolved) = &unit_uses[ui];
        let _ = writeln!(s, "\n## Usa\n");
        if uses.is_empty() {
            let _ = writeln!(s, "Sin unidades indexadas en `uses`.");
        }
        for r in uses {
            let _ = writeln!(s, "- {} · {}", link(r.target), cite(r.file, r.line, None));
        }
        if !unresolved.is_empty() {
            let list: Vec<String> = unresolved.iter().map(|n| md_escape(n)).collect();
            let _ = writeln!(s, "\nFuera del índice o ambiguas: {}.", list.join(", "));
        }
        notes.push(PlannedNote { rel: format!("{}.md", target(i)), content: s });
    }

    let mut dirs = vec![det.clone()];
    if nt + nc > 0 {
        dirs.push(format!("{det}/{TYPES_DIR}"));
    }
    if !units.is_empty() {
        dirs.push(format!("{det}/{UNITS_DIR}"));
    }
    Ok(DetailPlan { dirs, notes, counts })
}

fn kind_label(k: Kind) -> &'static str {
    match k {
        Kind::Class => "clase",
        Kind::Interface => "interfaz",
        Kind::Struct => "struct",
        Kind::Enum => "enum",
    }
}

/// `Outer.Name‹T›` — readable and safe as a note name.
fn cs_display(t: &CsType) -> String {
    let mut s: String = t.outer.iter().map(|(n, _)| format!("{n}.")).collect();
    s.push_str(&t.name);
    if !t.type_params.is_empty() {
        let _ = write!(s, "‹{}›", t.type_params.join(", "));
    }
    s
}

fn container(t: &CsType) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !t.namespace.is_empty() {
        parts.push(&t.namespace);
    }
    parts.extend(t.outer.iter().map(|(n, _)| n.as_str()));
    parts.join(".")
}

fn full_name(t: &CsType) -> String {
    let c = container(t);
    let own = if t.type_params.is_empty() {
        t.name.clone()
    } else {
        format!("{}<{}>", t.name, t.type_params.join(", "))
    };
    if c.is_empty() {
        own
    } else {
        format!("{c}.{own}")
    }
}

fn pick(c: Vec<usize>, types: &[CsType], group: usize) -> Res {
    match c.len() {
        0 => Res::NotFound,
        1 => Res::Found(c[0]),
        _ => {
            let same: Vec<usize> = c.into_iter().filter(|&i| types[i].group == group).collect();
            if same.len() == 1 {
                Res::Found(same[0])
            } else {
                Res::Ambiguous
            }
        }
    }
}

/// C#-like lookup of a written type name from inside `types[from]`.
fn resolve(
    types: &[CsType],
    by_name: &HashMap<(&str, usize), Vec<usize>>,
    from: usize,
    r: &TypeRef,
    usings: &[String],
) -> Res {
    let Some(cands) = by_name.get(&(r.name.as_str(), r.arity)) else { return Res::NotFound };
    let f = &types[from];
    let filter = |p: &dyn Fn(&CsType) -> bool| cands.iter().copied().filter(|&i| p(&types[i])).collect::<Vec<_>>();
    if let Some(q) = &r.qualifier {
        let q = q.strip_prefix("global::").unwrap_or(q);
        let dotted = format!(".{q}");
        return pick(filter(&|t| {
            let c = container(t);
            c == q || c.ends_with(&dotted)
        }), types, f.group);
    }
    // 1. Nested in this type or an enclosing one, then this namespace.
    let mut path = f.outer.clone();
    path.push((f.name.clone(), f.type_params.len()));
    for k in (0..=path.len()).rev() {
        let m = filter(&|t| t.namespace == f.namespace && t.outer == path[..k]);
        if !m.is_empty() {
            return pick(m, types, f.group);
        }
    }
    // 2. Enclosing namespaces, innermost first (down to the global one).
    let parts: Vec<&str> = if f.namespace.is_empty() { Vec::new() } else { f.namespace.split('.').collect() };
    for k in (0..parts.len()).rev() {
        let ns = parts[..k].join(".");
        let m = filter(&|t| t.namespace == ns && t.outer.is_empty());
        if !m.is_empty() {
            return pick(m, types, f.group);
        }
    }
    // 3. `using` namespaces of the file the reference is in. Two imported
    // namespaces declaring the name are ambiguous in C# too, so the
    // same-project preference only applies within one namespace.
    let m = filter(&|t| t.outer.is_empty() && usings.contains(&t.namespace));
    let namespaces: HashSet<&str> = m.iter().map(|&i| types[i].namespace.as_str()).collect();
    if namespaces.len() > 1 {
        return Res::Ambiguous;
    }
    pick(m, types, f.group)
}

/// One line per (relation, target): the first evidence (file order, line),
/// with the number of further occurrences.
fn dedupe(mut rels: Vec<Rel>, files: &[SrcFile]) -> Vec<Rel> {
    rels.sort_by(|a, b| (&files[a.file].rel, a.line).cmp(&(&files[b.file].rel, b.line)));
    let mut out: Vec<Rel> = Vec::new();
    for r in rels {
        match out.iter_mut().find(|o| o.label == r.label && o.target == r.target) {
            Some(o) => o.extra += 1,
            None => out.push(r),
        }
    }
    out
}

/// Pick, for each item, the first candidate name (short, then qualified)
/// that no other pending item at the same level and no reserved name uses
/// (ignoring case); leftovers get a numbered last candidate.
fn assign_names(cands: &[[String; 3]], taken: &mut HashSet<String>) -> Vec<String> {
    let cands: Vec<[String; 3]> = cands.iter().map(|c| c.clone().map(|s| sanitize_name(&s))).collect();
    let mut names: Vec<Option<String>> = vec![None; cands.len()];
    for level in 0..3 {
        let pending: Vec<usize> = (0..cands.len()).filter(|&i| names[i].is_none()).collect();
        let mut count: HashMap<String, usize> = HashMap::new();
        for &i in &pending {
            *count.entry(cands[i][level].to_lowercase()).or_default() += 1;
        }
        for &i in &pending {
            let c = &cands[i][level];
            let low = c.to_lowercase();
            if count[&low] == 1 && !taken.contains(&low) {
                taken.insert(low);
                names[i] = Some(c.clone());
            }
        }
    }
    names
        .into_iter()
        .enumerate()
        .map(|(i, n)| n.unwrap_or_else(|| unique_name(&cands[i][2], taken)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::chunk_text;

    /// A source whose bytes no longer match the indexed hash is never parsed.
    #[test]
    fn stale_sources_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("A.cs");
        std::fs::write(&file, "class A { }\n").unwrap();
        let key = file.to_string_lossy().into_owned();
        let mut store = Store::open(&root.join("k.db")).unwrap();
        let chunks = chunk_text("class A { }\n", false);
        store.upsert_source(&key, "0000", 12, &chunks).unwrap();
        let groups = [GroupInfo {
            dir: PathBuf::new(),
            name: "Raíz".into(),
            target: "Kortex/v/Grupos/Raíz".into(),
            project: false,
            files: vec![PathBuf::from("A.cs")],
        }];
        let err = plan_detail(&store, "v", &root, &[key.clone()], &groups, &[]).err().unwrap();
        assert!(format!("{err:#}").contains("changed since they were indexed (A.cs)"), "{err:#}");
        // With the real hash the same file is planned.
        store.upsert_source(&key, &sha256_hex(b"class A { }\n"), 12, &chunks).unwrap();
        let plan = plan_detail(&store, "v", &root, &[key], &groups, &[]).unwrap();
        assert_eq!(plan.counts.cs_types, 1);
        assert!(plan.notes.iter().any(|n| n.rel == "Kortex/v/Detalle/Tipos/A.md"));
    }

    #[test]
    fn names_qualify_only_on_collision() {
        let c = |a: &str, b: &str, c: &str| [a.to_string(), b.to_string(), c.to_string()];
        let mut taken: HashSet<String> = ["banco".to_string()].into();
        let got = assign_names(
            &[
                c("Cuenta", "Cuenta (Banco.Modelos)", "Cuenta (Banco.Modelos, Banco)"),
                c("Cuenta", "Cuenta (Facturas.Modelos)", "Cuenta (Facturas.Modelos, Facturas)"),
                c("Banco", "Banco (Banco)", "Banco (Banco, Banco)"),
                c("Cajero", "Cajero (X)", "Cajero (X, Y)"),
                c("Dup", "Dup (N)", "Dup (N, P)"),
                c("Dup", "Dup (N)", "Dup (N, P)"),
            ],
            &mut taken,
        );
        assert_eq!(
            got,
            [
                "Cuenta (Banco.Modelos)",
                "Cuenta (Facturas.Modelos)",
                "Banco (Banco)",
                "Cajero",
                "Dup (N, P)",
                "Dup (N, P) (2)",
            ]
        );
    }
}
