//! `kortex obsidian graph` end to end against a temporary index and a
//! temporary Obsidian vault. Requires `pdftotext` (PDF fixtures).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;

use serde_json::{json, Value};
use tempfile::TempDir;

mod common;
use common::pdf_bytes;

const BASE: &str = "Kortex/Mapa de prueba";

struct Env {
    data: TempDir,
    src: TempDir,
    obs: TempDir,
    recipes: TempDir,
}

impl Env {
    fn new() -> Self {
        let env = Env {
            data: TempDir::new().unwrap(),
            src: TempDir::new().unwrap(),
            obs: TempDir::new().unwrap(),
            recipes: TempDir::new().unwrap(),
        };
        let s = env.src.path();
        // Page 2 is empty: indexed pages are {1, 3}.
        put(s, "Guía A.pdf", &pdf_bytes(&["Introducción", "", "Ejercicio de partes"]));
        put(s, "Guía #2 (100%).pdf", &pdf_bytes(&["Sustitución trigonométrica"]));
        put(s, "notas.md", b"# Notas\ntexto\n");
        put(s, "dup/Repetida.pdf", &pdf_bytes(&["uno"]));
        put(s, "otra/Repetida.pdf", &pdf_bytes(&["dos"]));
        put(env.obs.path(), ".obsidian/app.json", b"{\"theme\":\"dark\"}\n");
        put(env.obs.path(), "Apunte.md", b"Apunte humano.\n");
        env.ok(&["vault", "create", "mat1"]);
        env.ok(&["ingest", "mat1", s.to_str().unwrap()]);
        env
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_kortex"));
        c.env_remove("KORTEX_DATA_DIR").arg("--data-dir").arg(self.data.path()).args(args);
        c
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.cmd(args).output().unwrap();
        assert!(out.status.success(), "kortex {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn recipe(&self, name: &str, recipe: &Value) -> PathBuf {
        let p = self.recipes.path().join(name);
        fs::write(&p, serde_json::to_string_pretty(recipe).unwrap()).unwrap();
        p
    }

    fn graph(&self, recipe: &Path, style: bool) -> Output {
        let mut c = self.cmd(&["obsidian", "graph", "mat1", "--no-mcp", "--map"]);
        c.arg(recipe).arg("--output").arg(self.obs.path());
        if style {
            c.arg("--style-graph");
        }
        c.output().unwrap()
    }

    fn root(&self) -> String {
        let root = self.src.path().canonicalize().unwrap().to_str().unwrap().to_owned();
        assert!(root.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~/".contains(&b)), "{root}");
        root
    }

    fn note(&self, rel: &str) -> String {
        fs::read_to_string(self.obs.path().join(format!("{BASE}/{rel}.md"))).unwrap()
    }
}

fn base_recipe() -> Value {
    json!({
        "title": "Mapa de prueba",
        "guides": [
            { "id": "ga", "title": "Guía A", "source": "Guía A.pdf" },
            { "id": "gb", "title": "Guía B", "source": "Guía #2 (100%).pdf" }
        ],
        "topics": [
            { "id": "t1", "title": "Integración por partes", "refs": [{ "guide": "ga", "page": 3 }] },
            { "id": "t2", "title": "Sustitución", "refs": [
                { "guide": "gb", "page": 1 }, { "guide": "ga", "page": 1 }
            ] }
        ]
    })
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<(Vec<u8>, SystemTime)>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.insert(p.clone(), None);
                stack.push(p);
            } else {
                let m = fs::metadata(&p).unwrap().modified().unwrap();
                out.insert(p.clone(), Some((fs::read(&p).unwrap(), m)));
            }
        }
    }
    out
}

/// Every generated note (vault-relative, without `.md`) and its wikilink targets.
fn wikilinks(obs: &Path) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![obs.join("Kortex")];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let rel = p.strip_prefix(obs).unwrap().to_str().unwrap();
            let rel = rel.strip_suffix(".md").expect("only notes are generated").to_owned();
            let text = fs::read_to_string(&p).unwrap();
            let mut targets = Vec::new();
            let mut rest = text.as_str();
            while let Some(start) = rest.find("[[") {
                let end = rest[start..].find("]]").unwrap() + start;
                let inner = &rest[start + 2..end];
                targets.push(inner.split('|').next().unwrap().to_owned());
                rest = &rest[end + 2..];
            }
            out.insert(rel, targets);
        }
    }
    out
}

#[test]
fn notes_link_both_ways_resolve_and_share_guides() {
    let env = Env::new();
    let obs_before = snapshot(env.obs.path());
    let recipe = env.recipe("mapa.json", &base_recipe());
    let out = env.graph(&recipe, false);
    assert!(out.status.success(), "{}", stderr(&out));
    let so = stdout(&out);
    assert!(so.contains("5 notes (2 topics, 2 guides, 3 topic-guide links)"), "{so}");
    assert_eq!(so.matches("\ncreated   ").count(), 5, "{so}");
    assert!(so.contains("link      \"Sustitución\" -> \"Guía A\" (page 1)"), "{so}");

    let map = format!("{BASE}/Mapa de prueba");
    let t1 = format!("{BASE}/Temas/Integración por partes");
    let t2 = format!("{BASE}/Temas/Sustitución");
    let ga = format!("{BASE}/Guías/Guía A");
    let gb = format!("{BASE}/Guías/Guía B");

    // Exactly one note per map/topic/guide; the shared guide is not duplicated.
    let links = wikilinks(env.obs.path());
    let notes: BTreeSet<&String> = links.keys().collect();
    assert_eq!(notes, BTreeSet::from([&map, &t1, &t2, &ga, &gb]));
    // Every wikilink resolves to a generated note.
    for (from, targets) in &links {
        for t in targets {
            assert!(env.obs.path().join(format!("{t}.md")).is_file(), "{from} -> {t} does not resolve");
        }
    }
    // Edges are exactly the recipe's relations, in both directions.
    let edges: BTreeSet<(String, String)> =
        links.iter().flat_map(|(f, ts)| ts.iter().map(move |t| (f.clone(), t.clone()))).collect();
    let e = |a: &String, b: &String| (a.clone(), b.clone());
    let expected = BTreeSet::from([
        e(&map, &t1), e(&map, &t2),
        e(&t1, &map), e(&t1, &ga),
        e(&t2, &map), e(&t2, &gb), e(&t2, &ga),
        e(&ga, &t1), e(&ga, &t2),
        e(&gb, &t2),
    ]);
    assert_eq!(edges, expected);

    // Pages and encoded original URLs.
    let root = env.root();
    let url_a = format!("file://{root}/Gu%C3%ADa%20A.pdf");
    let url_b = format!("file://{root}/Gu%C3%ADa%20%232%20%28100%25%29.pdf");
    let t2_note = env.note("Temas/Sustitución");
    assert!(t2_note.contains(&format!("- [[{gb}|Guía B]], página 1 · [abrir original]({url_b})\n")), "{t2_note}");
    assert!(t2_note.contains(&format!("- [[{ga}|Guía A]], página 1 · [abrir original]({url_a})\n")), "{t2_note}");
    let ga_note = env.note("Guías/Guía A");
    assert!(ga_note.contains(&format!("Archivo original: [Guía A.pdf]({url_a})\n")), "{ga_note}");
    assert!(ga_note.contains(&format!("- [[{t1}|Integración por partes]], página 3\n")), "{ga_note}");
    assert!(ga_note.contains(&format!("- [[{t2}|Sustitución]], página 1\n")), "{ga_note}");
    assert!(env.note("Guías/Guía B").contains(r"Archivo original: [Guía \#2 (100\%).pdf]("));
    let map_note = env.note("Mapa de prueba");
    assert!(map_note.contains(&format!("- [[{t2}|Sustitución]]: 2 guías\n")), "{map_note}");

    // Kind properties and tags distinguish the three note types.
    for (rel, kind, tag) in [
        ("Mapa de prueba", "map", "kortex/mapa"),
        ("Temas/Sustitución", "topic", "kortex/tema"),
        ("Guías/Guía A", "guide", "kortex/guia"),
    ] {
        let n = env.note(rel);
        assert!(n.starts_with("---\ngenerated_by: kortex\nkortex_vault: \"mat1\"\n"), "{n}");
        assert!(n.contains(&format!("kortex_kind: {kind}\nkortex_map: \"Mapa de prueba\"\ntags:\n  - {tag}\n---\n")), "{n}");
    }

    // Human note, other .obsidian settings and everything else untouched; by
    // default graph.json only gets the Kortex color groups, no sizes.
    let graph = env.obs.path().join(".obsidian/graph.json");
    let mut after = snapshot(env.obs.path());
    after.retain(|p, _| !p.starts_with(env.obs.path().join("Kortex")) && *p != graph);
    assert_eq!(after, obs_before);
    assert!(stdout(&out).contains("graph style created:"), "{so}");
    let g: Value = serde_json::from_slice(&fs::read(&graph).unwrap()).unwrap();
    let queries: Vec<&str> = g["colorGroups"].as_array().unwrap().iter().map(|c| c["query"].as_str().unwrap()).collect();
    assert_eq!(queries, ["tag:#kortex/mapa", "tag:#kortex/tema", "tag:#kortex/guia"]);
    assert_eq!(g.as_object().unwrap().len(), 1, "only colorGroups: {g}");
}

#[test]
fn rerun_is_idempotent_and_edited_notes_block_publishing() {
    let env = Env::new();
    let recipe = env.recipe("mapa.json", &base_recipe());
    assert!(env.graph(&recipe, false).status.success());
    let before = snapshot(env.obs.path());
    std::thread::sleep(std::time::Duration::from_millis(20));

    let out = env.graph(&recipe, false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).matches("\nunchanged ").count(), 5, "{}", stdout(&out));
    assert_eq!(snapshot(env.obs.path()), before, "rerun wrote something");

    // The person edits a topic note; another generated note is missing.
    let edited_path = env.obs.path().join(format!("{BASE}/Temas/Sustitución.md"));
    let mut edited = fs::read(&edited_path).unwrap();
    edited.extend_from_slice(b"\nMi resumen propio.\n");
    fs::write(&edited_path, &edited).unwrap();
    let missing = env.obs.path().join(format!("{BASE}/Guías/Guía B.md"));
    fs::remove_file(&missing).unwrap();

    let out = env.graph(&recipe, false);
    assert!(!out.status.success());
    let se = stderr(&out);
    assert!(se.contains("1 note(s) conflict; nothing was written"), "{se}");
    assert!(se.contains("Sustitución.md already exists with different content"), "{se}");
    assert_eq!(fs::read(&edited_path).unwrap(), edited);
    assert!(!missing.exists(), "published despite a conflict");
}

#[test]
fn invalid_recipes_fail_without_writing() {
    let env = Env::new();
    let before = snapshot(env.obs.path());
    let edit = |f: &dyn Fn(&mut Value)| {
        let mut r = base_recipe();
        f(&mut r);
        r
    };
    let cases: Vec<(Value, &str)> = vec![
        (edit(&|r| r["extra"] = json!(1)), "unknown key \"extra\""),
        (edit(&|r| r["guides"][0]["source"] = json!("Falta.pdf")), "no indexed source"),
        (edit(&|r| r["guides"][0]["source"] = json!("Repetida.pdf")), "ambiguous, 2 indexed sources"),
        (edit(&|r| r["guides"][0]["source"] = json!("../Guía A.pdf")), "plain file name"),
        (edit(&|r| r["guides"][1]["source"] = json!("Guía A.pdf")), "already used by guides[0]"),
        (edit(&|r| r["topics"][0]["refs"][0]["page"] = json!(2)), "page 2 of \"Guía A.pdf\" has no indexed text (indexed pages: 1, 3)"),
        (edit(&|r| r["topics"][0]["refs"][0]["page"] = json!(9)), "page 9"),
        (edit(&|r| { r["guides"][0]["source"] = json!("notas.md"); }), "not a PDF"),
        (edit(&|r| r["title"] = json!("../Fuera")), "not a safe note name"),
        (edit(&|r| r["topics"][0]["title"] = json!("Temas/Otro")), "not a safe note name"),
        (edit(&|r| r["guides"][1]["title"] = json!("guía a")), "duplicate note name"),
        (edit(&|r| r["topics"][1]["title"] = json!("INTEGRACIÓN POR PARTES")), "duplicate note name"),
        (edit(&|r| r["guides"][1]["id"] = json!("ga")), "duplicate of guides[0].id"),
        (edit(&|r| r["guides"][0]["id"] = json!("G A")), "use 1-64 characters"),
        (edit(&|r| r["topics"][0]["refs"][0]["guide"] = json!("zz")), "unknown guide id"),
        (edit(&|r| r["topics"][1]["refs"][1] = json!({ "guide": "gb", "page": 1 })), "duplicate reference"),
        (edit(&|r| r["topics"] = json!([{ "id": "t1", "title": "Solo", "refs": [{ "guide": "ga", "page": 1 }] }])), "is not used by any topic"),
    ];
    for (i, (recipe, needle)) in cases.iter().enumerate() {
        let path = env.recipe(&format!("bad{i}.json"), recipe);
        let out = env.graph(&path, true);
        assert!(!out.status.success(), "case {i} ({needle}) succeeded");
        assert!(stderr(&out).contains(needle), "case {i}: expected {needle:?} in {}", stderr(&out));
    }
    let not_json = env.recipes.path().join("roto.json");
    fs::write(&not_json, "{ roto").unwrap();
    let out = env.graph(&not_json, false);
    assert!(stderr(&out).contains("recipe is not valid JSON"), "{}", stderr(&out));
    // `Kortex` exists as a file: refused before writing.
    fs::write(env.obs.path().join("Kortex"), b"no soy carpeta").unwrap();
    let out = env.graph(&env.recipe("ok.json", &base_recipe()), false);
    assert!(stderr(&out).contains("is not a directory"), "{}", stderr(&out));
    fs::remove_file(env.obs.path().join("Kortex")).unwrap();

    assert_eq!(snapshot(env.obs.path()), before, "an invalid run wrote something");
}

#[cfg(unix)]
#[test]
fn symlinked_kortex_folder_is_refused() {
    let env = Env::new();
    let elsewhere = TempDir::new().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), env.obs.path().join("Kortex")).unwrap();
    let out = env.graph(&env.recipe("ok.json", &base_recipe()), false);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("is not a directory (or is a symlink)"), "{}", stderr(&out));
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}

#[test]
fn style_graph_merges_preserves_foreign_values_and_is_idempotent() {
    let env = Env::new();
    let graph = env.obs.path().join(".obsidian/graph.json");
    let app = env.obs.path().join(".obsidian/app.json");
    let app_before = fs::read(&app).unwrap();
    let user = json!({
        "colorGroups": [
            { "query": "path:Apuntes", "color": { "a": 1, "rgb": 255 } },
            { "query": "tag:#kortex/tema", "color": { "a": 1, "rgb": 123 } }
        ],
        "showTags": true,
        "scale": 0.5,
        "nodeSizeMultiplier": 1
    });
    fs::write(&graph, serde_json::to_string_pretty(&user).unwrap()).unwrap();
    let recipe = env.recipe("mapa.json", &base_recipe());

    let expected_groups = json!([
        { "query": "path:Apuntes", "color": { "a": 1, "rgb": 255 } },
        { "query": "tag:#kortex/tema", "color": { "a": 1, "rgb": 123 } },
        { "query": "tag:#kortex/mapa", "color": { "a": 1, "rgb": 0xB39DDB } },
        { "query": "tag:#kortex/guia", "color": { "a": 1, "rgb": 0xFFB300 } }
    ]);

    // Default: only the missing groups are appended (existing ones keep their
    // order and colors); sizes and every other setting are kept.
    let out = env.graph(&recipe, false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("graph style updated:"), "{}", stdout(&out));
    let g: Value = serde_json::from_slice(&fs::read(&graph).unwrap()).unwrap();
    assert_eq!(g["colorGroups"], expected_groups);
    assert_eq!((&g["showTags"], &g["scale"], &g["nodeSizeMultiplier"]), (&json!(true), &json!(0.5), &json!(1)));
    assert!(g.get("lineSizeMultiplier").is_none(), "{g}");
    let out = env.graph(&recipe, false);
    assert!(stdout(&out).contains("graph style unchanged:"), "{}", stdout(&out));

    // --style-graph: also the sizes.
    let out = env.graph(&recipe, true);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("graph style updated:"), "{}", stdout(&out));
    let g: Value = serde_json::from_slice(&fs::read(&graph).unwrap()).unwrap();
    assert_eq!(g["showTags"], true);
    assert_eq!(g["scale"], 0.5);
    assert_eq!(g["nodeSizeMultiplier"], 1.6);
    assert_eq!(g["lineSizeMultiplier"], 1.4);
    assert_eq!(g["colorGroups"], expected_groups);
    assert_eq!(fs::read(&app).unwrap(), app_before, "other Obsidian settings changed");
    let names: Vec<String> = fs::read_dir(env.obs.path().join(".obsidian"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names.len(), 2, "temporary file left: {names:?}");

    // Rerun: nothing written.
    let bytes = fs::read(&graph).unwrap();
    let mtime = fs::metadata(&graph).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let out = env.graph(&recipe, true);
    assert!(stdout(&out).contains("graph style unchanged:"), "{}", stdout(&out));
    assert_eq!(fs::read(&graph).unwrap(), bytes);
    assert_eq!(fs::metadata(&graph).unwrap().modified().unwrap(), mtime);
}

#[test]
fn style_graph_creates_defaults_and_keeps_invalid_json() {
    // No graph.json yet: created with the three Kortex groups.
    let env = Env::new();
    let recipe = env.recipe("mapa.json", &base_recipe());
    let out = env.graph(&recipe, true);
    assert!(stdout(&out).contains("graph style created:"), "{}", stdout(&out));
    let g: Value = serde_json::from_slice(&fs::read(env.obs.path().join(".obsidian/graph.json")).unwrap()).unwrap();
    let queries: Vec<&str> = g["colorGroups"].as_array().unwrap().iter().map(|c| c["query"].as_str().unwrap()).collect();
    assert_eq!(queries, ["tag:#kortex/mapa", "tag:#kortex/tema", "tag:#kortex/guia"]);
    assert_eq!(g["colorGroups"][1]["color"], json!({ "a": 1, "rgb": 0x4DB6AC }));

    // Invalid graph.json: reported, kept byte for byte, and no note published
    // (by default and with --style-graph).
    for style in [false, true] {
        let env = Env::new();
        let graph = env.obs.path().join(".obsidian/graph.json");
        fs::write(&graph, b"{ \"colorGroups\": [ roto").unwrap();
        let out = env.graph(&env.recipe("mapa.json", &base_recipe()), style);
        assert!(!out.status.success());
        assert!(stderr(&out).contains("is not valid JSON"), "{}", stderr(&out));
        assert_eq!(fs::read(&graph).unwrap(), b"{ \"colorGroups\": [ roto");
        assert!(!env.obs.path().join("Kortex").exists());
    }

    // No .obsidian folder: created, with the color groups only.
    let env = Env::new();
    fs::remove_dir_all(env.obs.path().join(".obsidian")).unwrap();
    let out = env.graph(&env.recipe("mapa.json", &base_recipe()), false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("graph style created:"), "{}", stdout(&out));
    let g: Value = serde_json::from_slice(&fs::read(env.obs.path().join(".obsidian/graph.json")).unwrap()).unwrap();
    assert_eq!(g["colorGroups"].as_array().unwrap().len(), 3);
    assert!(g.get("nodeSizeMultiplier").is_none(), "{g}");

    // A symlinked .obsidian is refused before any note is written.
    #[cfg(unix)]
    {
        let env = Env::new();
        let elsewhere = TempDir::new().unwrap();
        fs::remove_dir_all(env.obs.path().join(".obsidian")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), env.obs.path().join(".obsidian")).unwrap();
        let out = env.graph(&env.recipe("mapa.json", &base_recipe()), false);
        assert!(!out.status.success());
        assert!(stderr(&out).contains("is not a directory (or is a symlink)"), "{}", stderr(&out));
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        assert!(!env.obs.path().join("Kortex").exists());
    }
}

/// The shipped example parses, has no personal paths, and, against an index
/// holding files with exactly those names, yields five linked notes.
#[test]
fn shipped_example_recipe_is_generic_and_valid() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/project-handbook.json");
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("/home") && !text.contains("file:"), "personal path");
    let recipe = kortex::obsidian_map::parse_recipe(&text).unwrap();
    assert_eq!((recipe.guides.len(), recipe.topics.len()), (2, 2));

    let env = Env::new();
    let src = TempDir::new().unwrap();
    for g in &recipe.guides {
        put(src.path(), &g.source, &pdf_bytes(&["page one", "page two", "page three"]));
    }
    env.ok(&["vault", "create", "demo"]);
    env.ok(&["ingest", "demo", src.path().to_str().unwrap()]);
    let mut c = env.cmd(&["obsidian", "graph", "demo", "--no-mcp", "--map"]);
    let out = c.arg(&path).arg("--output").arg(env.obs.path()).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("5 notes (2 topics, 2 guides, 3 topic-guide links)"), "{}", stdout(&out));
    let configuration = fs::read_to_string(
        env.obs.path().join("Kortex/Project handbook/Temas/Configuration.md"),
    )
    .unwrap();
    assert!(
        configuration.contains("- [[Kortex/Project handbook/Guías/Setup guide|Setup guide]], página 3"),
        "{configuration}"
    );
}
