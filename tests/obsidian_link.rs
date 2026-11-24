//! `kortex obsidian link-ids` end to end, on an MAT1-like setup: three
//! partials (Markdown guides), three topics and one map published by
//! `obsidian graph`, entities and relations recorded with `knowledge import`.
//! Covers the dry run, apply, repeats, stale and forged plans, partial
//! writes, conflicts, regeneration and `knowledge_add` through `kortex mcp`.
//! Everything is temporary; Markdown only (no `pdftotext` needed).

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use kortex::ingest::sha256_hex;
use serde_json::{json, Value};
use tempfile::TempDir;

const BASE: &str = "Kortex/Curso MAT1";
const MAP_KEY: &str = "mat1/curso";

struct Env {
    _tmp: TempDir,
    root: PathBuf,
    data: PathBuf,
    src: PathBuf,
    obs: PathBuf,
    recipe: PathBuf,
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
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

fn recipe() -> Value {
    json!({
        "title": "Curso MAT1",
        "guides": [
            { "id": "p1", "title": "Parcial 1", "source": "Parcial 1.md" },
            { "id": "p2", "title": "Parcial 2", "source": "Parcial 2.md" },
            { "id": "p3", "title": "Parcial 3", "source": "Parcial 3.md" }
        ],
        "topics": [
            { "id": "derivadas", "title": "Derivadas", "refs": [{ "guide": "p1" }] },
            { "id": "integrales", "title": "Integrales", "refs": [{ "guide": "p2" }, { "guide": "p1" }] },
            { "id": "series", "title": "Series", "refs": [{ "guide": "p3" }] }
        ]
    })
}

/// Paths and keys in plan order: map, topics, guides.
fn expected() -> Vec<(String, String)> {
    let mut v = vec![(MAP_KEY.to_string(), format!("{BASE}/Curso MAT1.md"))];
    for t in ["Derivadas", "Integrales", "Series"] {
        v.push((format!("mat1/{}", t.to_lowercase()), format!("{BASE}/Temas/{t}.md")));
    }
    for n in 1..=3 {
        v.push((format!("mat1/p{n}"), format!("{BASE}/Guías/Parcial {n}.md")));
    }
    v
}

/// `old` with the line link-ids inserts after `kortex_vault`.
fn bound(old: &[u8], key: &str, eol: &str) -> Vec<u8> {
    let marker = format!("kortex_vault: \"mat1\"{eol}");
    let i = old.windows(marker.len()).position(|w| w == marker.as_bytes()).unwrap() + marker.len();
    [&old[..i], format!("kortex_id: \"{key}\"{eol}").as_bytes(), &old[i..]].concat()
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::Builder::new().prefix("kortex link ").tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (data, src, obs) = (root.join("datos"), root.join("fuentes"), root.join("Mi Obsidian"));
        for d in [&data, &src, &obs, &root.join("planes")] {
            fs::create_dir(d).unwrap();
        }
        for (n, text) in [(1, "Derivadas y regla de la cadena."), (2, "Integración por partes."), (3, "Series de potencias.")] {
            put(&src, &format!("Parcial {n}.md"), format!("# Parcial {n}\n\n{text}\n").as_bytes());
        }
        put(&obs, ".obsidian/app.json", b"{}\n");
        put(&obs, "Apuntes/Mío.md", b"---\ntitle: Mio\n---\n\nNota humana.\n");
        let recipe_path = root.join("receta.json");
        fs::write(&recipe_path, serde_json::to_string_pretty(&recipe()).unwrap()).unwrap();
        let env = Env { _tmp: tmp, root, data, src, obs, recipe: recipe_path };
        env.ok(&["vault", "create", "mat1"]);
        env.ok(&["ingest", "mat1", s(&env.src)]);
        env.ok(&["obsidian", "graph", "mat1", "--no-mcp", "--map", s(&env.recipe), "--output", s(&env.obs)]);
        env.import(&env.batch());
        env
    }

    fn batch(&self) -> Value {
        let p1 = self.src.join("Parcial 1.md");
        let e = |key: &str, kind: &str, title: &str| json!({ "key": key, "kind": kind, "title": title });
        let r = |from: &str, kind: &str, to: &str| json!({ "from": from, "kind": kind, "to": to });
        json!({
            "entities": [
                e(MAP_KEY, "course", "Curso MAT1"),
                e("mat1/derivadas", "topic", "Derivadas"),
                e("mat1/integrales", "topic", "Integrales"),
                e("mat1/series", "topic", "Series"),
                e("mat1/p1", "exam", "Parcial 1"),
                e("mat1/p2", "exam", "Parcial 2"),
                e("mat1/p3", "exam", "Parcial 3"),
            ],
            "relations": [
                r(MAP_KEY, "includes", "mat1/derivadas"),
                r(MAP_KEY, "includes", "mat1/integrales"),
                r(MAP_KEY, "includes", "mat1/series"),
                r("mat1/p1", "covers", "mat1/derivadas"),
                r("mat1/p1", "covers", "mat1/integrales"),
                r("mat1/p2", "covers", "mat1/integrales"),
                r("mat1/p3", "covers", "mat1/series"),
            ],
            "evidence": [{
                "entity": "mat1/p1", "source": s(&p1), "sha256": sha256_hex(&fs::read(&p1).unwrap()),
                "basis": "declared", "review": "accepted", "start_line": 3, "end_line": 3,
            }],
        })
    }

    fn import(&self, batch: &Value) {
        let path = self.root.join("lote.json");
        fs::write(&path, batch.to_string()).unwrap();
        self.ok(&["knowledge", "import", "mat1", s(&path)]);
    }

    fn kortex(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kortex"))
            .env_remove("KORTEX_DATA_DIR")
            .arg("--data-dir")
            .arg(&self.data)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.kortex(args);
        assert!(out.status.success(), "kortex {args:?}: {}", stderr(&out));
        stdout(&out)
    }

    fn link(&self, map_key: &str, apply: Option<&Path>) -> Output {
        let mut args = vec!["obsidian", "link-ids", "mat1", "--recipe", s(&self.recipe), "--output", s(&self.obs)];
        args.extend(["--map-key", map_key]);
        if let Some(p) = apply {
            args.extend(["--apply", s(p)]);
        }
        self.kortex(&args)
    }

    /// Dry run: the plan and the process output.
    fn plan(&self, map_key: &str) -> (Value, Output) {
        let out = self.link(map_key, None);
        let plan = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", stderr(&out)));
        (plan, out)
    }

    /// Plans are kept outside the Obsidian vault.
    fn save(&self, name: &str, plan: &Value) -> PathBuf {
        let p = self.root.join("planes").join(name);
        fs::write(&p, serde_json::to_string_pretty(plan).unwrap()).unwrap();
        p
    }

    fn graph(&self) -> Output {
        self.kortex(&["obsidian", "graph", "mat1", "--no-mcp", "--map", s(&self.recipe), "--output", s(&self.obs)])
    }

    fn db_path(&self) -> PathBuf {
        self.data.join("vaults/mat1/kortex.db")
    }

    /// Every row of sources and knowledge tables, ids included.
    fn kg(&self) -> Vec<Vec<String>> {
        let c = rusqlite::Connection::open_with_flags(self.db_path(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        [
            "SELECT id || '|' || path || '|' || sha256 FROM sources ORDER BY id",
            "SELECT id || '|' || key || '|' || kind || '|' || title FROM kg_entities ORDER BY id",
            "SELECT id || '|' || from_id || '|' || kind || '|' || to_id FROM kg_relations ORDER BY id",
            "SELECT id || '|' || coalesce(entity_id, '') || '|' || coalesce(relation_id, '') || '|' || source_id
                    || '|' || sha256 || '|' || coalesce(start_line, '') || '|' || review || '|' || recorded_at
             FROM kg_evidence ORDER BY id",
        ]
        .iter()
        .map(|sql| {
            let mut stmt = c.prepare(sql).unwrap();
            let rows: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
            rows
        })
        .collect()
    }

    /// Every regular file under the Obsidian vault (hidden ones included).
    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        walkdir::WalkDir::new(&self.obs)
            .follow_links(false)
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.file_type().is_file())
            .map(|e| (e.path().strip_prefix(&self.obs).unwrap().to_string_lossy().into_owned(), fs::read(e.path()).unwrap()))
            .collect()
    }

    /// One `knowledge_add` call on a writable `kortex mcp` (separate process).
    fn knowledge_add(&self, arguments: Value) -> Value {
        let mut child = Command::new(env!("CARGO_BIN_EXE_kortex"))
            .env_remove("KORTEX_DATA_DIR")
            .arg("--data-dir")
            .arg(&self.data)
            .args(["mcp", "--write-vault", "mat1", "--obsidian"])
            .arg(&self.obs)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        {
            let mut stdin = child.stdin.take().unwrap();
            for m in [
                json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } } }),
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "knowledge_add", "arguments": arguments } }),
            ] {
                writeln!(stdin, "{m}").unwrap();
            }
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let reply = stdout(&out)
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|v| v["id"] == 2)
            .expect("reply to knowledge_add");
        reply["result"].clone()
    }
}

fn keys_and_paths(plan: &Value) -> Vec<(String, String)> {
    plan["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["key"].as_str().unwrap().to_string(), e["path"].as_str().unwrap().to_string()))
        .collect()
}

fn entry<'a>(plan: &'a Value, path: &str) -> &'a Value {
    plan["entries"].as_array().unwrap().iter().find(|e| e["path"] == path).unwrap()
}

// ------------------------------------------------------------- happy path

#[test]
fn dry_run_apply_repeat_regenerate_and_knowledge_add() {
    let env = Env::new();
    let files0 = env.files();
    let kg0 = env.kg();
    let db0 = fs::read(env.db_path()).unwrap();

    // Dry run: a complete plan, nothing written anywhere.
    let (plan, out) = env.plan(MAP_KEY);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("dry run: nothing was written"), "{}", stderr(&out));
    assert_eq!(plan["format"], "kortex-link-ids/1");
    assert_eq!(plan["obsidian"], s(&env.obs));
    assert_eq!(plan["map_key"], MAP_KEY);
    assert_eq!(plan["recipe"]["sha256"], sha256_hex(&fs::read(&env.recipe).unwrap()));
    assert_eq!(plan["summary"], json!({ "bind": 7, "confirm": 0, "bound": 0, "conflict": 0 }));
    assert_eq!(plan["ready"], true);
    assert_eq!(keys_and_paths(&plan), expected());
    for (key, path) in expected() {
        let e = entry(&plan, &path);
        assert_eq!(e["status"], "bind", "{e}");
        assert_eq!(e["old_sha256"], sha256_hex(&files0[&path]));
        assert_eq!(e["new_sha256"], sha256_hex(&bound(&files0[&path], &key, "\n")));
        assert_eq!(e["insert_line"], format!("kortex_id: \"{key}\""));
        assert!(e["evidence"].as_str().unwrap().contains("byte-identical"), "{e}");
        assert_eq!(e["conflicts"], json!([]));
    }
    assert_eq!(entry(&plan, &format!("{BASE}/Curso MAT1.md"))["entity"], json!({ "kind": "course", "title": "Curso MAT1" }));
    assert_eq!(entry(&plan, &format!("{BASE}/Temas/Series.md"))["recipe_id"], "series");
    assert_eq!(env.files(), files0, "the dry run wrote into the Obsidian vault");
    assert_eq!(fs::read(env.db_path()).unwrap(), db0, "the dry run changed the database file");
    assert_eq!(env.kg(), kg0);

    // Apply: exactly one line inserted per note; everything else intact.
    let plan_path = env.save("plan.json", &plan);
    let out = env.link(MAP_KEY, Some(&plan_path));
    assert!(out.status.success(), "{}", stderr(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((report["written"].clone(), report["error"].clone()), (json!(7), Value::Null));
    let files1 = env.files();
    assert_eq!(files1.keys().collect::<Vec<_>>(), files0.keys().collect::<Vec<_>>(), "no file added or removed");
    for (rel, bytes) in &files0 {
        match expected().into_iter().find(|(_, p)| p == rel) {
            Some((key, _)) => assert_eq!(files1[rel], bound(bytes, &key, "\n"), "{rel}"),
            None => assert_eq!(&files1[rel], bytes, "{rel} changed"),
        }
    }
    for r in report["entries"].as_array().unwrap() {
        assert_eq!(r["status"], "written", "{r}");
        assert_eq!(r["new_sha256"], sha256_hex(&files1[r["path"].as_str().unwrap()]));
    }
    assert_eq!(env.kg(), kg0, "SQLite changed");

    // Same plan again: no-op.
    let out = env.link(MAP_KEY, Some(&plan_path));
    assert!(out.status.success(), "{}", stderr(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["written"], 0);
    assert!(report["entries"].as_array().unwrap().iter().all(|r| r["status"] == "unchanged"), "{report}");
    assert_eq!(env.files(), files1);

    // A new dry run sees every note bound.
    let (plan2, out) = env.plan(MAP_KEY);
    assert!(out.status.success());
    assert_eq!(plan2["summary"], json!({ "bind": 0, "confirm": 0, "bound": 7, "conflict": 0 }));

    // Regenerating the map: pristine bound notes are unchanged, not conflicts.
    let out = env.graph();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).matches("\nunchanged ").count(), 7, "{}", stdout(&out));
    assert_eq!(env.files(), files1);

    // An agent links a new item to a bound note with the current knowledge_add.
    let r = env.knowledge_add(json!({
        "vault": "mat1", "key": "mat1/integrales/ejercicio-1", "kind": "exercise", "title": "Ejercicio 1",
        "link_to": "mat1/integrales", "relation_kind": "practices",
    }));
    assert_eq!(r["isError"], false, "{r}");
    let sc = &r["structuredContent"];
    assert_eq!(sc["link_note"], format!("{BASE}/Temas/Integrales.md"));
    assert_eq!((sc["entity"].clone(), sc["relation"]["status"].clone()), (json!("added"), json!("added")));
    let note = fs::read_to_string(env.obs.join(sc["note"]["path"].as_str().unwrap())).unwrap();
    assert!(note.contains(&format!("- practices → [[{BASE}/Temas/Integrales]] (mat1/integrales)")), "{note}");
    let kg1 = env.kg();
    assert_eq!(kg1[0], kg0[0]);
    assert_eq!(kg1[3], kg0[3]);
    assert_eq!((kg1[1].len(), kg1[2].len()), (kg0[1].len() + 1, kg0[2].len() + 1));
    assert!(kg1[1].starts_with(&kg0[1]) && kg1[2].starts_with(&kg0[2]), "existing rows changed");
    for (_, path) in expected() {
        assert_eq!(fs::read(env.obs.join(&path)).unwrap(), files1[&path], "{path}");
    }
}

// ------------------------------------------------------------- human text

#[test]
fn annotations_crlf_and_confirmed_entries_keep_their_bytes() {
    let env = Env::new();
    let integrales = format!("{BASE}/Temas/Integrales.md");
    let derivadas = format!("{BASE}/Temas/Derivadas.md");
    let p3 = format!("{BASE}/Guías/Parcial 3.md");
    let mut annotated = fs::read(env.obs.join(&integrales)).unwrap();
    annotated.extend_from_slice("\n## Mis notas\n\nRepasar partes [[Apuntes/Mío]].\n".as_bytes());
    fs::write(env.obs.join(&integrales), &annotated).unwrap();
    let crlf = fs::read_to_string(env.obs.join(&p3)).unwrap().replace('\n', "\r\n");
    fs::write(env.obs.join(&p3), &crlf).unwrap();
    let inside = fs::read_to_string(env.obs.join(&derivadas)).unwrap().replace("## Guías\n", "## Guías y apuntes\n");
    fs::write(env.obs.join(&derivadas), &inside).unwrap();
    let files0 = env.files();

    let (mut plan, out) = env.plan(MAP_KEY);
    assert_eq!(out.status.code(), Some(2), "awaiting confirmation: {}", stderr(&out));
    assert_eq!(plan["summary"], json!({ "bind": 6, "confirm": 1, "bound": 0, "conflict": 0 }));
    assert_eq!(plan["ready"], false);
    assert!(entry(&plan, &integrales)["evidence"].as_str().unwrap().contains("added text, which are kept"));
    assert!(entry(&plan, &p3)["evidence"].as_str().unwrap().contains("CRLF"));
    let d = entry(&plan, &derivadas);
    assert_eq!((d["status"].clone(), d["confirmed"].clone()), (json!("confirm"), json!(false)));

    // Unconfirmed: refused, nothing written.
    let path = env.save("plan.json", &plan);
    let out = env.link(MAP_KEY, Some(&path));
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("needs confirmation") && stderr(&out).contains("nothing was written"), "{}", stderr(&out));
    assert_eq!(env.files(), files0);

    // The operator confirms the reviewed entry.
    for e in plan["entries"].as_array_mut().unwrap() {
        if e["path"] == derivadas.as_str() {
            e["confirmed"] = json!(true);
        }
    }
    let path = env.save("plan-confirmado.json", &plan);
    let out = env.link(MAP_KEY, Some(&path));
    assert!(out.status.success(), "{}", stderr(&out));
    let files1 = env.files();
    assert_eq!(files1[&integrales], bound(&annotated, "mat1/integrales", "\n"));
    assert_eq!(files1[&p3], bound(crlf.as_bytes(), "mat1/p3", "\r\n"));
    assert_eq!(files1[&derivadas], bound(inside.as_bytes(), "mat1/derivadas", "\n"));
    assert!(files1[&integrales].ends_with("Repasar partes [[Apuntes/Mío]].\n".as_bytes()));

    // Edited notes still conflict on regeneration; pristine ones do not.
    let out = env.graph();
    assert!(!out.status.success());
    assert!(stderr(&out).contains("3 note(s) conflict; nothing was written"), "{}", stderr(&out));
    for rel in [&integrales, &derivadas, &p3] {
        assert!(stderr(&out).contains(rel.rsplit('/').next().unwrap()), "{rel}: {}", stderr(&out));
    }
    assert_eq!(env.files(), files1);
}

// ------------------------------------------------------------- stale plans

#[test]
fn stale_and_forged_plans_write_nothing() {
    let env = Env::new();
    let series = format!("{BASE}/Temas/Series.md");
    let (plan, _) = env.plan(MAP_KEY);
    let path = env.save("plan.json", &plan);

    // The note changes after the dry run.
    let mut edited = fs::read(env.obs.join(&series)).unwrap();
    edited.extend_from_slice(b"\nNueva nota.\n");
    fs::write(env.obs.join(&series), &edited).unwrap();
    let files0 = env.files();
    let out = env.link(MAP_KEY, Some(&path));
    assert_eq!(out.status.code(), Some(1));
    let se = stderr(&out);
    assert!(se.contains("Series.md: stale") && se.contains("nothing was written"), "{se}");
    assert!(out.stdout.is_empty());
    assert_eq!(env.files(), files0);

    // A fresh plan, then forged copies of it.
    let (plan, _) = env.plan(MAP_KEY);
    let forge = |f: &dyn Fn(&mut Value)| {
        let mut p = plan.clone();
        f(&mut p);
        p
    };
    let cases: Vec<(Value, &str, &str)> = vec![
        (forge(&|p| p["entries"][1]["path"] = json!("Apuntes/Mío.md")), MAP_KEY, "differs from what the recipe gives"),
        (forge(&|p| p["entries"][2]["key"] = json!("mat1/series")), MAP_KEY, "differs from what the recipe gives"),
        (forge(&|p| p["entries"][3]["new_sha256"] = json!("0".repeat(64))), MAP_KEY, "Series.md: stale"),
        (forge(&|p| p["entries"][4]["status"] = json!("confirm")), MAP_KEY, "Parcial 1.md: stale"),
        (forge(&|p| p["obsidian"] = json!("/otra/boveda")), MAP_KEY, "`obsidian`"),
        (forge(&|p| p["database"] = json!("/otra/boveda/kortex.db")), MAP_KEY, "`database`"),
        (forge(&|p| p["recipe"]["sha256"] = json!("x")), MAP_KEY, "recipe changed"),
        (forge(&|p| { p["entries"].as_array_mut().unwrap().pop(); }), MAP_KEY, "6 entries"),
        (plan.clone(), "mat1/p1", "`map_key`"),
        (forge(&|p| p["format"] = json!("otro")), MAP_KEY, "not a `kortex obsidian link-ids` plan"),
    ];
    for (i, (forged, key, needle)) in cases.iter().enumerate() {
        let path = env.save(&format!("forjado{i}.json"), forged);
        let out = env.link(key, Some(&path));
        assert_eq!(out.status.code(), Some(1), "case {i}");
        assert!(stderr(&out).contains(needle), "case {i}: {needle:?} in {}", stderr(&out));
        assert!(stderr(&out).contains("nothing was written"), "case {i}: {}", stderr(&out));
    }
    let bad = env.root.join("planes/roto.json");
    fs::write(&bad, "{ roto").unwrap();
    assert!(stderr(&env.link(MAP_KEY, Some(&bad))).contains("not valid JSON"));
    assert_eq!(env.files(), files0);

    // The fresh plan itself applies, keeping the added text.
    let path = env.save("fresco.json", &plan);
    assert!(env.link(MAP_KEY, Some(&path)).status.success());
    assert_eq!(fs::read(env.obs.join(&series)).unwrap(), bound(&edited, "mat1/series", "\n"));
}

/// A write failure after validation reports what was written; rerunning
/// the same plan completes the rest.
#[cfg(unix)]
#[test]
fn partial_apply_is_reported_and_rerun_completes() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let files0 = env.files();
    let (plan, _) = env.plan(MAP_KEY);
    let path = env.save("plan.json", &plan);
    let guides = env.obs.join(format!("{BASE}/Guías"));
    fs::set_permissions(&guides, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(guides.join("probe"), b"").is_ok() {
        let _ = fs::remove_file(guides.join("probe"));
        fs::set_permissions(&guides, fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipped: directory permissions are not enforced for this user");
        return;
    }
    let out = env.link(MAP_KEY, Some(&path));
    fs::set_permissions(&guides, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["written"], 4);
    let statuses: Vec<&str> = report["entries"].as_array().unwrap().iter().map(|r| r["status"].as_str().unwrap()).collect();
    assert_eq!(statuses, ["written", "written", "written", "written", "failed", "not attempted", "not attempted"]);
    assert!(report["error"].as_str().unwrap().contains("Parcial 1.md was not bound"), "{report}");
    let files1 = env.files();
    for (i, (key, rel)) in expected().into_iter().enumerate() {
        let want = if i < 4 { bound(&files0[&rel], &key, "\n") } else { files0[&rel].clone() };
        assert_eq!(files1[&rel], want, "{rel}");
    }
    assert_eq!(files1.len(), files0.len(), "temporary file left behind");

    let out = env.link(MAP_KEY, Some(&path));
    assert!(out.status.success(), "{}", stderr(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let statuses: Vec<&str> = report["entries"].as_array().unwrap().iter().map(|r| r["status"].as_str().unwrap()).collect();
    assert_eq!(statuses, ["unchanged", "unchanged", "unchanged", "unchanged", "written", "written", "written"]);
    for (key, rel) in expected() {
        assert_eq!(fs::read(env.obs.join(&rel)).unwrap(), bound(&files0[&rel], &key, "\n"), "{rel}");
    }
}

// ------------------------------------------------------------- conflicts

#[test]
fn conflicts_and_ambiguous_ids_block_apply() {
    let env = Env::new();
    let rel = |r: &str| format!("{BASE}/{r}.md");
    // Another note already claims a key.
    put(&env.obs, "Otra/Copia.md", b"---\nkortex_id: \"mat1/series\"\n---\n");
    // A foreign id on a generated note.
    let der = fs::read(env.obs.join(rel("Temas/Derivadas"))).unwrap();
    fs::write(env.obs.join(rel("Temas/Derivadas")), bound(&der, "mat1/otro", "\n")).unwrap();
    // A human note at a generated path.
    fs::write(env.obs.join(rel("Guías/Parcial 1")), "Nota humana en lugar de la guía.\n").unwrap();
    // A missing note.
    fs::remove_file(env.obs.join(rel("Guías/Parcial 3"))).unwrap();
    // A symlink at a generated path, to identical bytes outside the vault.
    #[cfg(unix)]
    {
        let p2 = env.obs.join(rel("Guías/Parcial 2"));
        fs::copy(&p2, env.root.join("copia.md")).unwrap();
        fs::remove_file(&p2).unwrap();
        std::os::unix::fs::symlink(env.root.join("copia.md"), &p2).unwrap();
    }
    // The entity was retitled in SQLite.
    env.import(&json!({ "entities": [{ "key": "mat1/integrales", "kind": "topic", "title": "Integración" }], "relations": [], "evidence": [] }));
    let files0 = env.files();
    let kg0 = env.kg();

    // A map key with no entity.
    let (plan, out) = env.plan("mat1/nada");
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("nothing was written"));
    let conflicts = |r: &str| entry(&plan, &rel(r))["conflicts"].to_string();
    let cases = [
        ("Curso MAT1", "entity \\\"mat1/nada\\\" does not exist"),
        ("Temas/Derivadas", "mat1/otro"),
        ("Temas/Integrales", "has title \\\"Integración\\\""),
        ("Temas/Series", "Otra/Copia.md already has `kortex_id: mat1/series`"),
        ("Guías/Parcial 1", "not the note `obsidian graph` generates"),
        ("Guías/Parcial 3", "does not exist; nothing to bind"),
    ];
    for (r, needle) in cases {
        assert!(conflicts(r).contains(needle), "{r}: {needle} in {}", conflicts(r));
        assert_eq!(entry(&plan, &rel(r))["status"], "conflict");
        assert_eq!(entry(&plan, &rel(r))["new_sha256"], Value::Null);
    }
    #[cfg(unix)]
    assert!(conflicts("Guías/Parcial 2").contains("is a symlink"), "{}", conflicts("Guías/Parcial 2"));
    assert_eq!(plan["summary"]["bind"], if cfg!(unix) { 0 } else { 1 });

    // A plan forged to say "bind" everywhere is still refused.
    let mut forged = plan.clone();
    for e in forged["entries"].as_array_mut().unwrap() {
        e["status"] = json!("bind");
        e["conflicts"] = json!([]);
    }
    let path = env.save("forjado.json", &forged);
    let out = env.link("mat1/nada", Some(&path));
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("cannot be applied; nothing was written"), "{}", stderr(&out));
    assert!(stderr(&out).contains("Series.md: conflict"), "{}", stderr(&out));

    // Two recipe items mapped to one key.
    let (plan, _) = env.plan("mat1/series");
    assert!(entry(&plan, &rel("Curso MAT1"))["conflicts"].to_string().contains("would mark 2 recipe items"));
    assert!(entry(&plan, &rel("Temas/Series"))["conflicts"].to_string().contains("would mark 2 recipe items"));

    assert_eq!(env.files(), files0);
    assert_eq!(env.kg(), kg0);
    #[cfg(unix)]
    assert!(fs::symlink_metadata(env.obs.join(rel("Guías/Parcial 2"))).unwrap().file_type().is_symlink());
}

/// Notes inside the folder of an indexed source are never edited.
#[test]
fn targets_inside_source_folders_are_refused() {
    let env = Env::new();
    put(&env.obs, "leeme.md", b"# Leeme\n\nIndexado desde la boveda.\n");
    env.ok(&["ingest", "mat1", s(&env.obs), "--exclude", "Kortex"]);
    let files0 = env.files();
    let (plan, out) = env.plan(MAP_KEY);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(plan["summary"]["conflict"], 7);
    for e in plan["entries"].as_array().unwrap() {
        assert!(e["conflicts"].to_string().contains("inside the folder of the indexed source"), "{e}");
    }
    let path = env.save("plan.json", &plan);
    assert_eq!(env.link(MAP_KEY, Some(&path)).status.code(), Some(1));
    assert_eq!(env.files(), files0);
}
