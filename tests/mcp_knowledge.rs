//! Knowledge over MCP, end to end: `knowledge_search` / `knowledge_get` on a
//! read-only server, and `knowledge_add` on a server bound with
//! `--write-vault` + `--obsidian`. Vaults are prepared with the CLI and
//! `kortex mcp` runs as a separate process. All data is synthetic and
//! temporary (Markdown only; no PDF, so no `pdftotext` needed).

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use kortex::ingest::sha256_hex;
use serde_json::{json, Value};
use tempfile::TempDir;

const TIMEOUT: Duration = Duration::from_secs(10);

const P1: &str = "mat1/parcial-1";
const U2: &str = "mat1/unidad-2";
const INT: &str = "mat1/tema/integrales";

struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: i64,
}

impl Mcp {
    fn start(data: &Path, extra: &[&Path]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_kortex"))
            .env_remove("KORTEX_DATA_DIR")
            .arg("--data-dir")
            .arg(data)
            .arg("mcp")
            .args(extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut s = Mcp { child, stdin, lines: rx, next_id: 0 };
        s.request(
            "initialize",
            json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }),
        );
        s
    }

    fn writable(data: &Path, vault: &str, obsidian: &Path) -> Self {
        Self::start(data, &[Path::new("--write-vault"), Path::new(vault), Path::new("--obsidian"), obsidian])
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{}", json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).unwrap();
        stdin.flush().unwrap();
        let line = self.lines.recv_timeout(TIMEOUT).expect("no reply from kortex mcp");
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], id, "{reply}");
        reply
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let reply = self.request("tools/call", json!({ "name": tool, "arguments": arguments }));
        assert!(reply.get("error").is_none(), "unexpected protocol error: {reply}");
        reply["result"].clone()
    }

    fn ok(&mut self, tool: &str, arguments: Value) -> Value {
        let r = self.call(tool, arguments.clone());
        assert_eq!(r["isError"], false, "{tool} {arguments}: {r}");
        let text = r["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), r["structuredContent"]);
        r["structuredContent"].clone()
    }

    /// Tool error text (the call must fail as a tool result).
    fn err(&mut self, tool: &str, arguments: Value) -> String {
        let r = self.call(tool, arguments.clone());
        assert_eq!(r["isError"], true, "{tool} {arguments}: {r}");
        r["content"][0]["text"].as_str().unwrap().to_string()
    }

    fn finish(mut self) {
        drop(self.stdin.take());
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "kortex mcp exited with {status}");
                return;
            }
            assert!(start.elapsed() < TIMEOUT, "kortex mcp did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

struct Env {
    _root: TempDir,
    root: PathBuf,
    data: PathBuf,
    src: PathBuf,
    obs: PathBuf,
}

const GRAPH_JSON: &str = r#"{
  "colorGroups": [{ "query": "path:Apuntes", "color": { "a": 1, "rgb": 255 } }],
  "nodeSizeMultiplier": 3,
  "lineSizeMultiplier": 2,
  "showTags": true
}
"#;

impl Env {
    /// Vault `mat1` with two entities, one relation and one current, accepted
    /// evidence; empty vault `zeta`; an Obsidian vault with one human note
    /// carrying `kortex_id: mat1/parcial-1` (plain YAML), plus decoys that
    /// must be ignored (hidden folder, non-.md file, indented key).
    fn new() -> Self {
        let tmp = tempfile::Builder::new().prefix("kortex grafo ").tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (data, src, obs) = (root.join("datos"), root.join("fuentes"), root.join("Mi Obsidian"));
        for d in [&data, &src, &obs] {
            fs::create_dir(d).unwrap();
        }
        fs::write(src.join("notas.md"), "# Notas\n\nEl parcial 1 evalua la unidad 2.\n").unwrap();
        put(&obs, ".obsidian/graph.json", GRAPH_JSON);
        put(&obs, "Cursos/Parcial 1.md", "---\ntitle: Parcial 1\nkortex_id: mat1/parcial-1\n---\n\nNota humana.\n");
        put(&obs, ".trash/Viejo.md", "---\nkortex_id: mat1/parcial-1\n---\n");
        put(&obs, "Cursos/Parcial 1.txt", "---\nkortex_id: mat1/parcial-1\n---\n");
        put(&obs, "Cursos/Indentado.md", "---\nmeta:\n  kortex_id: mat1/parcial-1\n---\n");
        let env = Env { _root: tmp, root, data, src, obs };
        env.kortex_ok(&["vault", "create", "mat1"]);
        env.kortex_ok(&["vault", "create", "zeta"]);
        env.kortex_ok(&["ingest", "mat1", env.src.to_str().unwrap()]);
        let notas = env.src.join("notas.md");
        let batch = json!({
            "entities": [
                { "key": P1, "kind": "exam", "title": "Parcial 1" },
                { "key": U2, "kind": "unit", "title": "Unidad 2" },
            ],
            "relations": [{ "from": P1, "kind": "covers", "to": U2 }],
            "evidence": [{
                "entity": P1, "source": notas.to_str().unwrap(),
                "sha256": sha256_hex(&fs::read(&notas).unwrap()),
                "basis": "declared", "review": "accepted", "start_line": 3, "end_line": 3,
            }],
        });
        let path = env.root.join("lote.json");
        fs::write(&path, batch.to_string()).unwrap();
        env.kortex_ok(&["knowledge", "import", "mat1", path.to_str().unwrap()]);
        env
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

    fn kortex_ok(&self, args: &[&str]) -> String {
        let out = self.kortex(args);
        assert!(out.status.success(), "kortex {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn db(&self, vault: &str) -> rusqlite::Connection {
        rusqlite::Connection::open(self.data.join("vaults").join(vault).join("kortex.db")).unwrap()
    }

    /// (entities, relations, evidence) rows, with every id, for equality checks.
    fn kg(&self, vault: &str) -> (Vec<(i64, String, String, String)>, Vec<(i64, i64, String, i64)>, i64) {
        let c = self.db(vault);
        let mut e = c.prepare("SELECT id, key, kind, title FROM kg_entities ORDER BY id").unwrap();
        let ents = e
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let mut r = c.prepare("SELECT id, from_id, kind, to_id FROM kg_relations ORDER BY id").unwrap();
        let rels = r
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let ev = c.query_row("SELECT count(*) FROM kg_evidence", [], |r| r.get(0)).unwrap();
        (ents, rels, ev)
    }

    /// Every regular file under `dir` (hidden ones included), with its bytes.
    fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        walkdir::WalkDir::new(dir)
            .follow_links(false)
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.file_type().is_file())
            .map(|e| (e.path().strip_prefix(dir).unwrap().to_string_lossy().into_owned(), fs::read(e.path()).unwrap()))
            .collect()
    }

    fn note_rel(key: &str) -> String {
        let name = key.rsplit('/').next().unwrap();
        format!("Kortex/mat1/Grafo/{name}-{}.md", &sha256_hex(key.as_bytes())[..16])
    }
}

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn tool_names(s: &mut Mcp) -> Vec<String> {
    let list = s.request("tools/list", json!({}));
    list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
}

// ------------------------------------------------------------- read-only

#[test]
fn read_only_server_reads_knowledge_and_denies_writes() {
    let env = Env::new();
    let obs_before = Env::files(&env.obs);
    let kg_before = env.kg("mat1");
    let mut s = Mcp::start(&env.data, &[]);

    assert_eq!(tool_names(&mut s), ["list_vaults", "search", "knowledge_search", "knowledge_get", "knowledge_note_get"]);
    let list = s.request("tools/list", json!({}));
    for t in list["result"]["tools"].as_array().unwrap() {
        assert_eq!(t["annotations"]["readOnlyHint"], true, "{t}");
    }
    let init = s.request("initialize", json!({ "protocolVersion": "2025-11-25" }));
    assert!(!init["result"]["instructions"].as_str().unwrap().contains("WRITE ACCESS"));

    // knowledge_search: by exact key, by title, bounded with truncation.
    let out = s.ok("knowledge_search", json!({ "vault": "mat1", "query": P1 }));
    assert_eq!(out["results"][0]["key"], P1);
    assert_eq!(out["results"][0]["support"], json!({ "current": 1, "accepted": 1, "verified": 1 }));
    let out = s.ok("knowledge_search", json!({ "vault": "mat1", "query": "unidad 2" }));
    assert_eq!(out["results"].as_array().unwrap().len(), 1);
    assert_eq!((out["results"][0]["key"].clone(), out["truncated"].clone()), (json!(U2), json!(false)));
    let out = s.ok("knowledge_search", json!({ "vault": "mat1", "query": "mat1/", "limit": 1 }));
    assert_eq!((out["results"].as_array().unwrap().len(), out["truncated"].clone()), (1, json!(true)));
    assert_eq!(s.ok("knowledge_search", json!({ "vault": "mat1", "query": "nada" }))["results"], json!([]));

    // knowledge_get: entity, current evidence, both relation directions.
    let notas = env.src.join("notas.md");
    let out = s.ok("knowledge_get", json!({ "vault": "mat1", "key": P1 }));
    assert_eq!(out["entity"]["kind"], "exam");
    let ev = &out["evidence"]["items"][0];
    assert_eq!(ev["citation"], format!("{}:3-3", notas.display()));
    assert_eq!(ev["locator"], json!({ "type": "lines", "start_line": 3, "end_line": 3 }));
    assert_eq!((ev["basis"].clone(), ev["review"].clone(), ev["current"].clone()), (json!("declared"), json!("accepted"), json!(true)));
    assert_eq!(out["outgoing"]["items"], json!([{ "from": P1, "kind": "covers", "to": U2, "support": { "current": 0, "accepted": 0, "verified": 0 } }]));
    assert_eq!(out["incoming"], json!({ "items": [], "truncated": false }));
    let out = s.ok("knowledge_get", json!({ "vault": "mat1", "key": U2, "limit": 1 }));
    assert_eq!(out["incoming"]["items"][0]["from"], P1);
    assert_eq!(out["evidence"], json!({ "items": [], "truncated": false }));

    for (args, needle) in [
        (json!({ "vault": "mat1", "key": "mat1/nope" }), "not found"),
        (json!({ "vault": "mat1", "key": P1, "limit": 21 }), "`limit` must be an integer from 1 to 20"),
        (json!({ "vault": "mat1", "key": "x".repeat(300) }), "at most 256 bytes"),
        (json!({ "vault": "mat1" }), "`key` is required"),
        (json!({ "vault": "mat1", "key": P1, "depth": 2 }), "unknown argument `depth`"),
    ] {
        assert!(s.err("knowledge_get", args.clone()).contains(needle), "{args}");
    }
    assert!(s.err("knowledge_search", json!({ "vault": "mat1", "query": "  " })).contains("must not be empty"));

    // Writes are not available: protocol error, nothing touched.
    let r = s.request("tools/call", json!({ "name": "knowledge_add", "arguments": { "vault": "mat1", "key": INT, "kind": "topic", "title": "I" } }));
    assert_eq!(r["error"]["code"], -32602, "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("read-only"), "{r}");

    // A successful reingest with new bytes retires the evidence: never shown as current.
    fs::write(&notas, "# Notas\n\nreescrito\n").unwrap();
    env.kortex_ok(&["ingest", "mat1", env.src.to_str().unwrap()]);
    let out = s.ok("knowledge_get", json!({ "vault": "mat1", "key": P1 }));
    assert_eq!(out["evidence"]["items"], json!([]));
    assert_eq!(out["entity"]["support"], json!({ "current": 0, "accepted": 0, "verified": 0 }));
    s.finish();

    assert_eq!(Env::files(&env.obs), obs_before);
    assert_eq!(env.kg("mat1"), kg_before);
}

// ------------------------------------------------------------- binding

#[test]
fn write_binding_is_checked_before_serving() {
    let env = Env::new();
    let obs = env.obs.to_str().unwrap();
    // Both options or neither (clap usage error).
    for args in [vec!["mcp", "--write-vault", "mat1"], vec!["mcp", "--obsidian", obs]] {
        let out = env.kortex(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
    let plain = env.root.join("sin obsidian");
    fs::create_dir(&plain).unwrap();
    let fake = env.root.join("falso");
    fs::create_dir(&fake).unwrap();
    fs::write(fake.join(".obsidian"), "").unwrap();
    // A source folder made to look like an Obsidian vault.
    fs::create_dir(env.src.join(".obsidian")).unwrap();
    let cases = [
        ("nope", env.obs.clone(), "not found"),
        ("../mat1", env.obs.clone(), "invalid vault name"),
        ("mat1", env.root.join("no existe"), "not accessible"),
        ("mat1", plain, "not an Obsidian vault"),
        ("mat1", fake, "not a real directory"),
        ("mat1", env.src.clone(), "indexed source"),
        ("mat1", env.data.clone(), "not an Obsidian vault"),
    ];
    for (vault, dir, needle) in cases {
        let out = env.kortex(&["mcp", "--write-vault", vault, "--obsidian", dir.to_str().unwrap()]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{vault} {}: {stderr}", dir.display());
        assert!(stderr.contains(needle) && stderr.contains("not started"), "{needle}: {stderr}");
        assert!(out.stdout.is_empty());
    }
    // `.obsidian` as a symlink to a real directory is refused too.
    #[cfg(unix)]
    {
        let linked = env.root.join("enlazado");
        fs::create_dir(&linked).unwrap();
        std::os::unix::fs::symlink(env.obs.join(".obsidian"), linked.join(".obsidian")).unwrap();
        let out = env.kortex(&["mcp", "--write-vault", "mat1", "--obsidian", linked.to_str().unwrap()]);
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("not a real directory"));
    }
    assert!(!env.src.join("Kortex").exists());
    assert!(!env.obs.join("Kortex").exists());
}

// ------------------------------------------------------------- writes

#[test]
fn knowledge_add_writes_repeats_and_preserves() {
    let env = Env::new();
    #[cfg(unix)]
    std::os::unix::fs::symlink(env.obs.join("Cursos/Parcial 1.md"), env.obs.join("Cursos/Alias.md")).unwrap();
    let mut s = Mcp::writable(&env.data, "mat1", &env.obs);

    let list = s.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let add = tools.iter().find(|t| t["name"] == "knowledge_add").expect("knowledge_add listed");
    assert_eq!(
        add["annotations"],
        json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false })
    );
    // knowledge_add plus the three managed-note tools (tests/mcp_notes.rs).
    assert_eq!(tools.len(), 8);
    let init = s.request("initialize", json!({ "protocolVersion": "2025-11-25" }));
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("WRITE ACCESS") && instructions.contains("\"mat1\""), "{instructions}");
    assert!(!instructions.contains(env.obs.to_str().unwrap()), "no paths in instructions");

    let kg0 = env.kg("mat1");
    let files0 = Env::files(&env.obs);
    let add_int = json!({
        "vault": "mat1", "key": INT, "kind": "topic", "title": "Integrales *dobles* [repaso]",
        "link_to": P1, "relation_kind": "part-of",
    });

    // Rejected requests write nothing, in SQLite or in Obsidian.
    let with = |patch: Value| {
        let mut a = add_int.clone();
        for (k, v) in patch.as_object().unwrap() {
            if v.is_null() {
                a.as_object_mut().unwrap().remove(k);
            } else {
                a[k] = v.clone();
            }
        }
        a
    };
    let rejected = [
        (with(json!({ "vault": "zeta" })), "writes only to vault \"mat1\""),
        (with(json!({ "relation_kind": null })), "must be given together"),
        (with(json!({ "link_to": "mat1/nope" })), "does not exist"),
        (with(json!({ "link_to": U2 })), "no note in the Obsidian vault has `kortex_id: mat1/unidad-2`"),
        (with(json!({ "link_to": INT })), "another, existing entity"),
        (with(json!({ "key": " mat1/x" })), "invalid key"),
        (with(json!({ "title": "   " })), "`title` must be non-blank"),
        // U2 is a "unit"; add_int asks for kind "topic".
        (with(json!({ "key": U2, "title": "Unidad 2", "link_to": null, "relation_kind": null })), "already exists with kind"),
        (with(json!({ "key": P1, "kind": "exam", "title": "Parcial 1", "link_to": U2 })), "already has source evidence"),
        (with(json!({ "output": "/tmp/x.md" })), "unknown argument `output`"),
    ];
    for (args, needle) in &rejected {
        let text = s.err("knowledge_add", args.clone());
        assert!(text.contains(needle), "{needle}: {text}");
    }
    // A second note claiming the same kortex_id (quoted) makes the target ambiguous.
    put(&env.obs, "Otra/Copia.md", "---\nkortex_id: \"mat1/parcial-1\"\n---\n");
    assert!(s.err("knowledge_add", add_int.clone()).contains("ambiguous"));
    fs::remove_dir_all(env.obs.join("Otra")).unwrap();
    assert_eq!(env.kg("mat1"), kg0);
    assert_eq!(Env::files(&env.obs), files0);
    assert!(!env.obs.join("Kortex").exists());
    assert_eq!(env.kg("zeta").0.len(), 0);

    // The addition: new entity + relation, unverified, one note, one color group.
    let note = Env::note_rel(INT);
    let out = s.ok("knowledge_add", add_int.clone());
    assert_eq!(out["entity"], "added");
    assert_eq!(out["relation"]["status"], "added");
    assert_eq!((out["relation"]["from"].clone(), out["relation"]["to"].clone()), (json!(INT), json!(P1)));
    assert_eq!(out["verified"], false);
    assert_eq!(out["support"], json!({ "current": 0, "accepted": 0, "verified": 0 }));
    assert_eq!(out["note"], json!({ "path": note, "status": "created" }));
    assert_eq!(out["link_note"], "Cursos/Parcial 1.md");
    assert_eq!(out["graph_style"], "updated");

    let text = fs::read_to_string(env.obs.join(&note)).unwrap();
    assert!(text.starts_with("---\ngenerated_by: kortex\nkortex_vault: \"mat1\"\nkortex_id: \"mat1/tema/integrales\"\n"), "{text}");
    assert!(text.contains("tags:\n  - kortex/aporte\n---\n"), "{text}");
    assert!(text.contains("# Integrales \\*dobles\\* \\[repaso\\]\n"), "{text}");
    assert!(text.contains("- Estado: sin evidencia verificada\n"), "{text}");
    assert!(text.contains("- part-of → [[Cursos/Parcial 1]] (mat1/parcial-1), sin evidencia verificada\n"), "{text}");
    // Only the new note and graph.json changed; the human note is intact.
    let files1 = Env::files(&env.obs);
    let changed: Vec<&String> = files1.keys().filter(|k| files0.get(*k) != files1.get(*k)).collect();
    assert_eq!(changed, [".obsidian/graph.json", note.as_str()]);
    let graph: Value = serde_json::from_slice(&files1[".obsidian/graph.json"]).unwrap();
    let queries: Vec<&str> = graph["colorGroups"].as_array().unwrap().iter().map(|g| g["query"].as_str().unwrap()).collect();
    assert_eq!(queries, ["path:Apuntes", "tag:#kortex/aporte"]);
    assert_eq!((graph["nodeSizeMultiplier"].clone(), graph["lineSizeMultiplier"].clone(), graph["showTags"].clone()), (json!(3), json!(2), json!(true)));

    let kg1 = env.kg("mat1");
    assert_eq!((kg1.0.len(), kg1.1.len(), kg1.2), (kg0.0.len() + 1, kg0.1.len() + 1, kg0.2));
    let got = s.ok("knowledge_get", json!({ "vault": "mat1", "key": INT }));
    assert_eq!(got["outgoing"]["items"][0], json!({ "from": INT, "kind": "part-of", "to": P1, "support": { "current": 0, "accepted": 0, "verified": 0 } }));
    assert_eq!(got["evidence"]["items"], json!([]));
    let got = s.ok("knowledge_get", json!({ "vault": "mat1", "key": P1 }));
    assert_eq!(got["incoming"]["items"][0]["from"], INT);

    // Identical repeat: same ids, same bytes, everything unchanged.
    let out = s.ok("knowledge_add", add_int.clone());
    assert_eq!((out["entity"].clone(), out["relation"]["status"].clone()), (json!("unchanged"), json!("unchanged")));
    assert_eq!((out["note"]["status"].clone(), out["graph_style"].clone()), (json!("unchanged"), json!("unchanged")));
    assert_eq!(env.kg("mat1"), kg1);
    assert_eq!(Env::files(&env.obs), files1);

    // Same key with another title or kind: refused, nothing changes.
    assert!(s.err("knowledge_add", with(json!({ "title": "Otro título" }))).contains("never changes"));
    assert!(s.err("knowledge_add", with(json!({ "kind": "unit" }))).contains("already exists with kind"));
    assert_eq!(env.kg("mat1"), kg1);

    // Chained addition: the link target is the note written above (quoted kortex_id).
    const EJ: &str = "mat1/tema/integrales/ejercicio-1";
    let out = s.ok("knowledge_add", json!({ "vault": "mat1", "key": EJ, "kind": "exercise", "title": "Ejercicio 1", "link_to": INT, "relation_kind": "practices" }));
    assert_eq!(out["link_note"], note);
    let ej_text = fs::read_to_string(env.obs.join(Env::note_rel(EJ))).unwrap();
    let target = note.strip_suffix(".md").unwrap();
    assert!(ej_text.contains(&format!("- practices → [[{target}]] (mat1/tema/integrales)")), "{ej_text}");
    let kg2 = env.kg("mat1");
    let files2 = Env::files(&env.obs);

    // Human edits win: an edited note blocks the call before SQLite is touched.
    let edited = format!("{text}\nMi comentario.\n");
    fs::write(env.obs.join(&note), &edited).unwrap();
    let msg = s.err("knowledge_add", add_int.clone());
    assert!(msg.contains("conflict") && msg.contains("nothing was written"), "{msg}");
    let blocked = with(json!({ "link_to": U2, "relation_kind": "related" }));
    put(&env.obs, "Cursos/Unidad 2.md", "---\nkortex_id: mat1/unidad-2\n---\n");
    let msg = s.err("knowledge_add", blocked);
    assert!(msg.contains("conflict") && msg.contains("nothing was written"), "{msg}");
    assert_eq!(fs::read_to_string(env.obs.join(&note)).unwrap(), edited);
    // A human note already at a new key's path is never replaced either.
    const SER: &str = "mat1/tema/series";
    put(&env.obs, &Env::note_rel(SER), "nota humana\n");
    assert!(s.err("knowledge_add", json!({ "vault": "mat1", "key": SER, "kind": "topic", "title": "Series" })).contains("conflict"));
    assert_eq!(fs::read_to_string(env.obs.join(Env::note_rel(SER))).unwrap(), "nota humana\n");
    assert_eq!(env.kg("mat1"), kg2);
    let mut expected = files2.clone();
    expected.insert(note.clone(), edited.into_bytes());
    expected.insert("Cursos/Unidad 2.md".into(), b"---\nkortex_id: mat1/unidad-2\n---\n".to_vec());
    expected.insert(Env::note_rel(SER), b"nota humana\n".to_vec());
    assert_eq!(Env::files(&env.obs), expected);
    s.finish();
}

/// A publication failure after the SQLite commit is reported as such, and
/// the identical retry completes the note.
#[cfg(unix)]
#[test]
fn publication_failure_is_reported_and_retry_completes() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let grafo = env.obs.join("Kortex/mat1/Grafo");
    fs::create_dir_all(&grafo).unwrap();
    fs::set_permissions(&grafo, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(grafo.join("probe"), b"").is_ok() {
        // Running with privileges that ignore permissions: cannot simulate.
        let _ = fs::remove_file(grafo.join("probe"));
        fs::set_permissions(&grafo, fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipped: directory permissions are not enforced for this user");
        return;
    }
    let mut s = Mcp::writable(&env.data, "mat1", &env.obs);
    let args = json!({ "vault": "mat1", "key": INT, "kind": "topic", "title": "Integrales", "link_to": P1, "relation_kind": "part-of" });
    let msg = s.err("knowledge_add", args.clone());
    assert!(msg.contains("saved in SQLite but NOT published"), "{msg}");
    assert!(msg.contains(INT) && msg.contains("Retry knowledge_add"), "{msg}");
    assert!(!msg.contains("\"status\":\"created\""), "{msg}");
    assert!(!env.obs.join(Env::note_rel(INT)).exists());
    let kg = env.kg("mat1");
    assert!(kg.0.iter().any(|e| e.1 == INT));

    fs::set_permissions(&grafo, fs::Permissions::from_mode(0o755)).unwrap();
    let out = s.ok("knowledge_add", args);
    assert_eq!((out["entity"].clone(), out["relation"]["status"].clone()), (json!("unchanged"), json!("unchanged")));
    assert_eq!(out["note"]["status"], "created");
    assert_eq!(env.kg("mat1"), kg);
    s.finish();
}
