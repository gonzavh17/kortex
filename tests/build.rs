//! `kortex build`: one invocation ingests a folder and publishes the
//! automatic Obsidian view. Every command is a separate process; all
//! fixtures are synthetic and live in temporary directories.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

mod common;
use common::facturacion_pas;

use kortex::obsidian::file_url;

const PROGRAM_CS: &[u8] = b"\xEF\xBB\xBFusing System;\r\n\r\nnamespace Banco\r\n{\r\n    public class Cuentas\r\n    {\r\n        public decimal CalcularIntereses(decimal monto) => monto * 0.05m;\r\n    }\r\n}\r\n";

struct Env {
    /// Holds the data dir (created by `build`, not here) and the Obsidian folder.
    out: TempDir,
    src: TempDir,
}

impl Env {
    fn new() -> Self {
        let env = Env { out: TempDir::new().unwrap(), src: TempDir::new().unwrap() };
        let s = env.src.path();
        put(s, "Banco/Banco.csproj", b"<Project Sdk=\"Microsoft.NET.Sdk\">\n  <AssemblyName>Banco</AssemblyName>\n</Project>\n");
        put(s, "Banco/Program.cs", PROGRAM_CS);
        put(s, "Banco/Modelos/Cuenta.cs", b"namespace Banco.Modelos { class Cuenta { decimal Saldo; } }\n");
        put(s, "Banco/bin/Debug/Gen.cs", b"class CalcularIntereses {}\n");
        put(s, "Facturacion/Facturacion.dpr", b"program Facturacion;\n\nbegin\n  EmitirFactura;\nend.\n");
        put(s, "Facturacion/Facturacion.PAS", &facturacion_pas());
        put(s, "Facturacion/MainForm.dfm", b"object FormPrincipal: TFormPrincipal\n  Caption = 'Facturas'\nend\n");
        put(s, "docs/Guía rápida.md", "# Guía rápida\n\nCómo compilar el sistema legado.\n".as_bytes());
        put(s, "README.txt", b"Sistema legado de banco y facturacion\n");
        put(s, "Legacy.sln", b"Microsoft Visual Studio Solution File, Format Version 12.00\n");
        env
    }

    fn data(&self) -> PathBuf {
        self.out.path().join("datos")
    }

    fn obsidian(&self) -> PathBuf {
        self.out.path().join("Vaults/Legado")
    }

    fn kortex_in(&self, data: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kortex"))
            .env_remove("KORTEX_DATA_DIR")
            .arg("--data-dir")
            .arg(data)
            .args(args)
            .output()
            .unwrap()
    }

    fn kortex(&self, args: &[&str]) -> Output {
        self.kortex_in(&self.data(), args)
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.kortex(args);
        assert!(out.status.success(), "kortex {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn src(&self) -> &str {
        self.src.path().to_str().unwrap()
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.src.path().join(rel).canonicalize().unwrap()
    }

    fn build(&self, extra: &[&str]) -> Output {
        let obs = self.obsidian();
        let mut args = vec!["build", "legado", self.src(), "--obsidian", obs.to_str().unwrap(), "--code", "--no-mcp"];
        args.extend_from_slice(extra);
        self.kortex(&args)
    }

    fn note(&self, rel: &str) -> String {
        fs::read_to_string(self.obsidian().join("Kortex/legado").join(rel)).unwrap()
    }
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    if !dir.exists() {
        return out;
    }
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(snapshot(&p));
        } else {
            out.insert(p.clone(), fs::read(&p).unwrap());
        }
    }
    out
}

/// Parse `[n] /path:start-end` citation lines.
fn citations(out: &str) -> Vec<(PathBuf, usize, usize)> {
    out.lines()
        .filter(|l| l.starts_with('['))
        .map(|l| {
            let cite = l.split_once("] ").unwrap().1;
            let (path, range) = cite.rsplit_once(':').unwrap();
            let (a, b) = range.split_once('-').unwrap();
            (PathBuf::from(path), a.parse().unwrap(), b.parse().unwrap())
        })
        .collect()
}

/// Targets of every `[[target|title]]` in `text`.
fn wikilinks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("[[") {
        let after = &rest[i + 2..];
        let end = after.find("]]").expect("unclosed wikilink");
        out.push(after[..end].split('|').next().unwrap().to_string());
        rest = &after[end + 2..];
    }
    out
}

#[test]
fn build_from_scratch_is_searchable_linked_styled_and_rerunnable() {
    let env = Env::new();
    let src_before = snapshot(env.src.path());
    assert!(!env.data().exists() && !env.obsidian().exists());

    // One invocation, no vault created beforehand (neither Kortex nor Obsidian).
    let out = env.build(&["--style-graph"]);
    let so = stdout(&out);
    assert!(out.status.success(), "{so}\n{}", stderr(&out));
    assert!(so.contains("created vault \"legado\""), "{so}");
    assert!(so.contains("9 added, 0 updated, 0 unchanged, 1 excluded, 0 errors"), "{so}");
    assert!(so.contains("code: 1 file(s) not valid UTF-8, decoded as Windows-1252"), "{so}");
    assert!(so.contains("obsidian view of \"legado\": 5 notes (2 projects, 2 folder groups, 9 sources)"), "{so}");
    for rel in ["legado.md", "Grupos/Raíz.md", "Grupos/Banco.md", "Grupos/Facturacion.md", "Grupos/docs.md"] {
        assert!(so.contains(&format!("created   Kortex/legado/{rel}")), "{rel}: {so}");
    }
    assert!(so.contains("graph style created"), "{so}");

    // Another process retrieves C# and Delphi with line citations.
    let hits = citations(&env.ok(&["search", "legado", "CalcularIntereses"]));
    assert_eq!(hits, [(env.path("Banco/Program.cs"), 1, 9)]);
    let found = env.ok(&["search", "legado", "descripción"]);
    assert_eq!(citations(&found), [(env.path("Facturacion/Facturacion.PAS"), 22, 26)]);
    assert!(found.contains("{ Cálculo de facturación y descripción }"), "{found}");

    // Map: two projects, two folder groups, every wikilink resolves, both ways.
    let obs = env.obsidian();
    let map = env.note("legado.md");
    assert!(map.contains("  - kortex/mapa"), "{map}");
    assert!(map.contains("organización por rutas y descriptores de proyecto"), "{map}");
    assert!(map.contains("No describe relaciones de ejecución"), "{map}");
    let groups = [
        "Kortex/legado/Grupos/Banco",
        "Kortex/legado/Grupos/Facturacion",
        "Kortex/legado/Grupos/Raíz",
        "Kortex/legado/Grupos/docs",
    ];
    let mut from_map = wikilinks(&map);
    from_map.sort();
    assert_eq!(from_map, groups);
    let (proj, folders) = map.split_once("## Carpetas").unwrap();
    assert!(proj.contains("|Banco]]") && proj.contains("|Facturacion]]"), "{map}");
    assert!(folders.contains("|Raíz]]") && folders.contains("|docs]]"), "{map}");
    for g in groups {
        let text = fs::read_to_string(obs.join(format!("{g}.md"))).unwrap();
        let links = wikilinks(&text);
        assert_eq!(links, ["Kortex/legado/legado"], "{g} links back to the map");
        for target in &links {
            assert!(obs.join(format!("{target}.md")).is_file(), "{target}");
        }
    }

    // Group notes: descriptor and encoded links to the originals.
    let banco = env.note("Grupos/Banco.md");
    assert!(banco.contains("  - kortex/proyecto"), "{banco}");
    assert!(banco.contains("## Descriptores de proyecto"), "{banco}");
    let csproj_url = file_url(env.path("Banco/Banco.csproj").to_str().unwrap());
    assert!(banco.contains(&format!("[Banco.csproj]({csproj_url})")), "{banco}");
    let cs_url = file_url(env.path("Banco/Program.cs").to_str().unwrap());
    assert!(banco.contains(&format!("({cs_url})")), "{banco}");
    assert!(banco.contains("## Archivos (3)"), "{banco}");
    assert!(!banco.contains("Gen.cs"), "bin/ was excluded: {banco}");
    let fact = env.note("Grupos/Facturacion.md");
    assert!(fact.contains("[Facturacion.dpr]("), "{fact}");
    let docs = env.note("Grupos/docs.md");
    assert!(docs.contains("  - kortex/carpeta"), "{docs}");
    let guia_url = file_url(env.path("docs/Guía rápida.md").to_str().unwrap());
    assert!(guia_url.contains("Gu%C3%ADa%20r%C3%A1pida.md"), "{guia_url}");
    assert!(docs.contains(&guia_url), "{docs}");
    let raiz = env.note("Grupos/Raíz.md");
    assert!(raiz.contains("[Legacy.sln](") && raiz.contains("[README.txt]("), "{raiz}");

    // Colors through the existing graph.json mechanism.
    let graph: Value = serde_json::from_slice(&fs::read(obs.join(".obsidian/graph.json")).unwrap()).unwrap();
    let queries: Vec<&str> =
        graph["colorGroups"].as_array().unwrap().iter().map(|g| g["query"].as_str().unwrap()).collect();
    assert_eq!(queries, ["tag:#kortex/mapa", "tag:#kortex/proyecto", "tag:#kortex/carpeta"]);
    assert_eq!(graph["nodeSizeMultiplier"], 1.6);

    // A human note next to the generated ones.
    fs::write(obs.join("Mis apuntes.md"), "Mi análisis del sistema.\n").unwrap();
    let obs_before = snapshot(&obs);
    let search_before = env.ok(&["search", "legado", "EmitirFactura"]);

    // Identical rerun: nothing duplicated, rewritten or lost.
    let out = env.build(&["--style-graph"]);
    let so = stdout(&out);
    assert!(out.status.success(), "{so}\n{}", stderr(&out));
    assert!(so.contains("using vault \"legado\""), "{so}");
    assert!(so.contains("0 added, 0 updated, 9 unchanged, 1 excluded, 0 errors (0 chunks written; vault now has 9 sources"), "{so}");
    assert_eq!(so.matches("unchanged Kortex/legado/").count(), 5, "{so}");
    assert!(so.contains("graph style unchanged"), "{so}");
    assert_eq!(snapshot(&obs), obs_before);
    assert_eq!(env.ok(&["search", "legado", "EmitirFactura"]), search_before);

    // An edited generated note is a visible conflict; its content is kept.
    let edited = format!("{banco}\nMi comentario sobre Banco.\n");
    fs::write(obs.join("Kortex/legado/Grupos/Banco.md"), &edited).unwrap();
    let out = env.build(&["--style-graph"]);
    assert_eq!(out.status.code(), Some(1));
    let se = stderr(&out);
    assert!(se.contains("already exists with different content"), "{se}");
    assert!(se.contains("the index of vault \"legado\" is up to date"), "{se}");
    assert!(se.contains("rerun the same command"), "{se}");
    assert_eq!(env.note("Grupos/Banco.md"), edited);
    assert_eq!(fs::read_to_string(obs.join("Mis apuntes.md")).unwrap(), "Mi análisis del sistema.\n");

    // Sources were only read.
    assert_eq!(snapshot(env.src.path()), src_before);
}

#[test]
fn map_shows_only_this_ingestion() {
    let env = Env::new();
    let other = TempDir::new().unwrap();
    put(other.path(), "Viejo/Viejo.csproj", b"<Project />\n");
    put(other.path(), "Viejo/Viejo.cs", b"class MetodoViejo {}\n");
    env.ok(&["vault", "create", "legado"]);
    env.ok(&["ingest", "legado", other.path().to_str().unwrap(), "--code"]);

    let out = env.build(&["--exclude", "Facturacion"]);
    let so = stdout(&out);
    assert!(out.status.success(), "{so}\n{}", stderr(&out));
    assert!(so.contains("using vault \"legado\""), "{so}");
    assert!(so.contains("6 added, 0 updated, 0 unchanged, 2 excluded"), "{so}");
    assert!(so.contains("vault now has 8 sources"), "{so}");
    assert!(so.contains("4 notes (1 projects, 2 folder groups, 6 sources)"), "{so}");

    let all: String = snapshot(&env.obsidian().join("Kortex")).values().map(|b| String::from_utf8_lossy(b).into_owned()).collect();
    for absent in ["Viejo", "Facturacion", "EmitirFactura", other.path().to_str().unwrap()] {
        assert!(!all.contains(absent), "{absent} must not appear in the view");
    }
    assert!(!env.obsidian().join("Kortex/legado/Grupos/Viejo.md").exists());
    // The earlier source is still indexed and searchable; it is just not in this map.
    assert_eq!(citations(&env.ok(&["search", "legado", "MetodoViejo"])).len(), 1);
    // Without --style-graph, .obsidian/graph.json is created with the color
    // groups only (no sizes), and nothing else in .obsidian.
    let settings = env.obsidian().join(".obsidian");
    assert_eq!(fs::read_dir(&settings).unwrap().count(), 1);
    let graph: Value = serde_json::from_slice(&fs::read(settings.join("graph.json")).unwrap()).unwrap();
    let queries: Vec<&str> =
        graph["colorGroups"].as_array().unwrap().iter().map(|g| g["query"].as_str().unwrap()).collect();
    assert_eq!(queries, ["tag:#kortex/mapa", "tag:#kortex/proyecto", "tag:#kortex/carpeta"]);
    assert_eq!(graph.as_object().unwrap().len(), 1, "{graph}");
}

#[test]
fn destinations_inside_the_source_are_rejected_before_writing() {
    let env = Env::new();
    let before = snapshot(env.src.path());
    let reject = |data: &Path, obs: &Path, needle: &str| {
        let out = env.kortex_in(data, &["build", "legado", env.src(), "--obsidian", obs.to_str().unwrap(), "--code", "--no-mcp"]);
        assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
        let se = stderr(&out);
        assert!(se.contains(needle) && se.contains("Nothing was written"), "{se}");
        assert_eq!(stdout(&out), "");
    };

    // New (not yet existing) Obsidian folder under the source.
    reject(&env.data(), &env.src.path().join("vista/nueva"), "is inside the source tree");
    assert!(!env.src.path().join("vista").exists());
    assert!(!env.data().exists(), "no vault created");

    // Through a symlink outside the source that points into it.
    #[cfg(unix)]
    {
        let link = env.out.path().join("enlace");
        std::os::unix::fs::symlink(env.src.path(), &link).unwrap();
        reject(&env.data(), &link.join("nueva"), "is inside the source tree");
        assert!(!env.src.path().join("nueva").exists());
    }

    // Data directory under the source (even a hidden one).
    let data_in_src = env.src.path().join(".kortex");
    reject(&data_in_src, &env.obsidian(), "data directory");
    assert!(!data_in_src.exists());
    assert!(!env.obsidian().exists());

    assert_eq!(snapshot(env.src.path()), before);
}

/// Regressions: output paths that only reach the source through symlinks in
/// the data directory, a `missing/../alias` Obsidian path, or the graph
/// settings folder. All are rejected before any database, note or settings
/// file is created, and the source tree is left exactly as it was.
#[cfg(unix)]
#[test]
fn symlinked_outputs_into_the_source_are_rejected() {
    use std::os::unix::fs::symlink;

    let env = Env::new();
    let before = snapshot(env.src.path());
    let out = env.out.path();
    let run = |data: &Path, obs: &Path, extra: &[&str]| {
        let mut args = vec!["build", "legado", env.src(), "--obsidian", obs.to_str().unwrap(), "--code", "--no-mcp"];
        args.extend_from_slice(extra);
        env.kortex_in(data, &args)
    };
    let rejected = |o: &Output, needle: &str| {
        assert_eq!(o.status.code(), Some(1), "{}", stdout(o));
        let se = stderr(o);
        assert!(se.contains(needle), "missing {needle:?} in {se}");
        assert!(se.contains("is inside the source tree") && se.contains("Nothing was written"), "{se}");
        assert_eq!(stdout(o), "", "nothing ingested");
    };

    // 1. DATA_DIR is outside, but DATA_DIR/vaults is a symlink to SOURCE.
    let data = out.join("datos-vaults");
    fs::create_dir(&data).unwrap();
    symlink(env.src.path(), data.join("vaults")).unwrap();
    rejected(&run(&data, &env.obsidian(), &[]), "the vaults directory");
    assert!(!env.src.path().join("legado").exists(), "no SOURCE/<vault>/kortex.db");

    // 1b. The vault folder is a symlink into SOURCE.
    let data = out.join("datos-vault");
    fs::create_dir_all(data.join("vaults")).unwrap();
    symlink(env.src.path().join("Banco"), data.join("vaults/legado")).unwrap();
    rejected(&run(&data, &env.obsidian(), &[]), "the vault directory");
    assert!(!env.src.path().join("Banco/kortex.db").exists());

    // 1c. kortex.db is a symlink into SOURCE (existing target) ...
    let data = out.join("datos-db");
    fs::create_dir_all(data.join("vaults/legado")).unwrap();
    symlink(env.path("README.txt"), data.join("vaults/legado/kortex.db")).unwrap();
    rejected(&run(&data, &env.obsidian(), &[]), "the vault database");
    // ... or dangling: never followed as if it were a new file.
    let data = out.join("datos-colgante");
    fs::create_dir_all(data.join("vaults/legado")).unwrap();
    symlink(env.src.path().join("nuevo.db"), data.join("vaults/legado/kortex.db")).unwrap();
    let o = run(&data, &env.obsidian(), &[]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("dangling symlink"), "{}", stderr(&o));
    assert!(!env.src.path().join("nuevo.db").exists());

    // 2. OUT=/outside/missing/../alias where alias -> SOURCE.
    symlink(env.src.path(), out.join("alias")).unwrap();
    let obs = out.join("missing/../alias");
    rejected(&run(&env.data(), &obs, &[]), "--obsidian");
    assert!(!env.src.path().join("Kortex").exists());
    assert!(!out.join("missing").exists());
    // Same through a deeper missing part, and for a new subfolder.
    rejected(&run(&env.data(), &out.join("a/b/../../alias/vista"), &[]), "--obsidian");
    assert!(!env.src.path().join("vista").exists());

    // 2b. Real Obsidian folder whose Kortex/ or .obsidian/ link into SOURCE.
    let obs = out.join("obs-kortex");
    fs::create_dir(&obs).unwrap();
    symlink(env.src.path().join("docs"), obs.join("Kortex")).unwrap();
    rejected(&run(&env.data(), &obs, &[]), "the generated notes folder");
    let obs = out.join("obs-estilo");
    fs::create_dir(&obs).unwrap();
    symlink(env.src.path().join("Facturacion"), obs.join(".obsidian")).unwrap();
    rejected(&run(&env.data(), &obs, &["--style-graph"]), "the Obsidian settings folder");
    assert!(!env.src.path().join("Facturacion/graph.json").exists());

    // Nothing was created anywhere: no vault, no view.
    assert!(!env.data().exists());
    assert!(!obs.join("Kortex").exists());
    assert_eq!(snapshot(env.src.path()), before);
}

#[test]
fn ingestion_errors_skip_the_view_and_a_retry_completes_it() {
    let env = Env::new();
    put(env.src.path(), "Facturacion/Binario.dfm", b"TPF0\x0dTFormPrincipal\x00\x00");
    let out = env.build(&[]);
    assert_eq!(out.status.code(), Some(2));
    let so = stdout(&out);
    assert!(so.contains("9 added, 0 updated, 0 unchanged, 1 excluded, 1 errors"), "{so}");
    assert!(so.contains("obsidian view of \"legado\": not written, because ingestion reported 1 error(s)"), "{so}");
    assert!(stderr(&out).contains("Binario.dfm: binary DFM form"), "{}", stderr(&out));
    assert!(!env.obsidian().exists(), "nothing written to Obsidian");
    // The index is usable meanwhile.
    assert_eq!(citations(&env.ok(&["search", "legado", "CalcularIntereses"])).len(), 1);

    // Retry with the file excluded: the index is reused and the view written.
    let out = env.build(&["--exclude", "Facturacion/Binario.dfm"]);
    let so = stdout(&out);
    assert!(out.status.success(), "{so}\n{}", stderr(&out));
    assert!(so.contains("0 added, 0 updated, 9 unchanged, 2 excluded, 0 errors"), "{so}");
    assert!(so.contains("5 notes (2 projects, 2 folder groups, 9 sources)"), "{so}");
    assert!(!env.note("Grupos/Facturacion.md").contains("Binario"));
}
