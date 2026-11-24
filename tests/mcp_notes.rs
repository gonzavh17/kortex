//! Kortex-managed notes end to end (`knowledge_note_get` / `_put` /
//! `_publish`): a v3 vault with legacy entities, relations and evidence,
//! three legacy Obsidian notes already bound by `kortex_id`, a migration dry
//! run, then several `kortex mcp` processes (two writable sessions and one
//! read-only). Everything is temporary and synthetic; Markdown only.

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

const P1: &str = "mat1/p1";
const DER: &str = "mat1/derivadas";
const INT: &str = "mat1/integrales";
const LONE: &str = "mat1/sin-nota";
const NOTE: &str = "mat1/nota/repaso";
const EJ: &str = "mat1/nota/ejercicio";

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

    fn writable(data: &Path, obsidian: &Path) -> Self {
        Self::start(data, &[Path::new("--write-vault"), Path::new("mat1"), Path::new("--obsidian"), obsidian])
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

    fn err(&mut self, tool: &str, arguments: Value) -> String {
        let r = self.call(tool, arguments.clone());
        assert_eq!(r["isError"], true, "{tool} {arguments}: {r}");
        r["content"][0]["text"].as_str().unwrap().to_string()
    }

    fn tool_names(&mut self) -> Vec<String> {
        let list = self.request("tools/list", json!({}));
        list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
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
    _tmp: TempDir,
    root: PathBuf,
    data: PathBuf,
    src: PathBuf,
    obs: PathBuf,
}

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn note_rel(key: &str) -> String {
    let name = key.rsplit('/').next().unwrap();
    format!("Kortex/mat1/Notas/{name}-{}.md", &sha256_hex(key.as_bytes())[..16])
}

fn keys(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|l| format!("{}>{}", l["kind"].as_str().unwrap(), l["to"].as_str().unwrap())).collect()
}

impl Env {
    /// Vault `mat1` at schema v3 with legacy entities, two relations and one
    /// accepted evidence; three legacy notes bound by `kortex_id` (plain,
    /// quoted generated-style, single-quoted), plus one entity with no note.
    fn new() -> Self {
        let tmp = tempfile::Builder::new().prefix("kortex notas ").tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (data, src, obs) = (root.join("datos"), root.join("fuentes"), root.join("Mi Obsidian"));
        for d in [&data, &src, &obs] {
            fs::create_dir(d).unwrap();
        }
        fs::write(src.join("notas.md"), "# Notas\n\nEl parcial 1 evalua derivadas e integrales.\n").unwrap();
        put(&obs, ".obsidian/app.json", "{}\n");
        put(&obs, "Cursos/Parcial 1.md", "---\ntitle: Parcial 1\nkortex_id: mat1/p1\n---\n\nNota humana.\n");
        put(
            &obs,
            "Kortex/Curso MAT1/Temas/Derivadas.md",
            "---\ngenerated_by: kortex\nkortex_vault: \"mat1\"\nkortex_id: \"mat1/derivadas\"\nkortex_kind: topic\n---\n\n# Derivadas\n",
        );
        put(&obs, "Apuntes/Integrales.md", "---\nkortex_id: 'mat1/integrales'\n---\n\n# Integrales\n");
        let env = Env { _tmp: tmp, root, data, src, obs };
        env.kortex_ok(&["vault", "create", "mat1"]);
        env.kortex_ok(&["ingest", "mat1", env.src.to_str().unwrap()]);
        let notas = env.src.join("notas.md");
        let batch = json!({
            "entities": [
                { "key": P1, "kind": "exam", "title": "Parcial 1" },
                { "key": DER, "kind": "topic", "title": "Derivadas" },
                { "key": INT, "kind": "topic", "title": "Integrales" },
                { "key": LONE, "kind": "topic", "title": "Sin nota" },
            ],
            "relations": [
                { "from": P1, "kind": "covers", "to": DER },
                { "from": P1, "kind": "covers", "to": INT },
            ],
            "evidence": [{
                "entity": P1, "source": notas.to_str().unwrap(),
                "sha256": sha256_hex(&fs::read(&notas).unwrap()),
                "basis": "declared", "review": "accepted", "start_line": 3, "end_line": 3,
            }],
        });
        let path = env.root.join("lote.json");
        fs::write(&path, batch.to_string()).unwrap();
        env.kortex_ok(&["knowledge", "import", "mat1", path.to_str().unwrap()]);
        env.downgrade_to_v3();
        env
    }

    /// Remove exactly what schema v4 added, giving the shape of a vault
    /// written by the previous release (with its data).
    fn downgrade_to_v3(&self) {
        let c = rusqlite::Connection::open(self.db_path()).unwrap();
        c.execute_batch(
            "DROP TABLE kg_note_links;
             DROP TABLE kg_note_revisions;
             DROP TABLE kg_notes;
             ALTER TABLE kg_relations DROP COLUMN managed;
             ALTER TABLE kg_relations DROP COLUMN retired_at;
             ALTER TABLE kg_entities DROP COLUMN archived_at;
             PRAGMA user_version = 3;",
        )
        .unwrap();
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

    fn db_path(&self) -> PathBuf {
        self.data.join("vaults/mat1/kortex.db")
    }

    fn read_only(&self) -> rusqlite::Connection {
        rusqlite::Connection::open_with_flags(self.db_path(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn user_version(&self) -> i64 {
        self.read_only().pragma_query_value(None, "user_version", |r| r.get(0)).unwrap()
    }

    fn rows(&self, queries: &[&str]) -> Vec<Vec<String>> {
        let c = self.read_only();
        queries
            .iter()
            .map(|sql| {
                let mut stmt = c.prepare(sql).unwrap();
                let rows: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
                rows
            })
            .collect()
    }

    /// Rows of the v3 tables (columns that exist in v3 and v4), ids included.
    fn legacy(&self) -> Vec<Vec<String>> {
        self.rows(&[
            "SELECT id || '|' || key || '|' || kind || '|' || title FROM kg_entities ORDER BY id",
            "SELECT id || '|' || from_id || '|' || kind || '|' || to_id FROM kg_relations ORDER BY id",
            "SELECT id || '|' || coalesce(entity_id, '') || '|' || source_id || '|' || sha256 || '|' || review
             FROM kg_evidence ORDER BY id",
            "SELECT id || '|' || path || '|' || sha256 FROM sources ORDER BY id",
        ])
    }

    /// Every knowledge and note row (v4), for "nothing changed" checks.
    fn state(&self) -> Vec<Vec<String>> {
        self.rows(&[
            "SELECT id || '|' || key || '|' || title || '|' || coalesce(archived_at, '-') FROM kg_entities ORDER BY id",
            "SELECT id || '|' || from_id || '|' || kind || '|' || to_id || '|' || managed || '|' || coalesce(retired_at, '-')
             FROM kg_relations ORDER BY id",
            "SELECT entity_id || '|' || path || '|' || revision || '|' || coalesce(published_revision, '-') || '|'
                    || coalesce(published_sha256, '-') FROM kg_notes ORDER BY entity_id",
            "SELECT entity_id || '|' || revision || '|' || title || '|' || markdown || '|' || archived
             FROM kg_note_revisions ORDER BY entity_id, revision",
            "SELECT entity_id || '|' || revision || '|' || kind || '|' || to_id FROM kg_note_links ORDER BY 1",
            "SELECT count(*) || '' FROM kg_evidence",
        ])
    }

    /// (managed, retired) of the relation `from -kind-> to`.
    fn relation(&self, from: &str, kind: &str, to: &str) -> Option<(i64, bool)> {
        use rusqlite::OptionalExtension;
        self.read_only()
            .query_row(
                "SELECT r.managed, r.retired_at IS NOT NULL FROM kg_relations r
                 JOIN kg_entities f ON f.id = r.from_id JOIN kg_entities t ON t.id = r.to_id
                 WHERE f.key = ?1 AND r.kind = ?2 AND t.key = ?3",
                [from, kind, to],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .unwrap()
    }

    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        walkdir::WalkDir::new(&self.obs)
            .follow_links(false)
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.file_type().is_file())
            .map(|e| (e.path().strip_prefix(&self.obs).unwrap().to_string_lossy().into_owned(), fs::read(e.path()).unwrap()))
            .collect()
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.obs.join(rel)).unwrap()
    }
}

#[test]
fn managed_notes_versions_links_archive_and_conflicts() {
    let env = Env::new();
    let db = env.db_path();
    assert_eq!(env.user_version(), 3);
    let legacy0 = env.legacy();

    // --- Migration dry run on the v3 vault: a report, nothing written.
    let db_bytes = fs::read(&db).unwrap();
    let out = env.kortex(&["vault", "migrate", "mat1", "--dry-run"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["from_version"], 3, "{report}");
    assert_eq!(report["to_version"], 4, "{report}");
    assert_eq!((report["ok"].clone(), report["written"].clone()), (json!(true), json!(false)), "{report}");
    assert_eq!(report["integrity_check"], "ok");
    assert_eq!(report["tables"]["kg_relations"], json!({ "before": 2, "after": 2 }));
    assert_eq!(report["tables"]["kg_evidence"], json!({ "before": 1, "after": 1 }));
    assert_eq!(report["tables"]["kg_notes"], json!({ "before": null, "after": 0 }));
    assert_eq!(fs::read(&db).unwrap(), db_bytes);
    assert_eq!(env.user_version(), 3);
    assert!(!env.kortex(&["vault", "migrate", "nope", "--dry-run"]).status.success());

    // --- A read-only server can read note revisions. It refuses both write tools.
    let mut ro = Mcp::start(&env.data, &[]);
    assert_eq!(ro.tool_names(), ["list_vaults", "search", "knowledge_search", "knowledge_get", "knowledge_note_get"]);
    for tool in ["knowledge_note_put", "knowledge_note_publish"] {
        let r = ro.request("tools/call", json!({ "name": tool, "arguments": { "vault": "mat1", "key": NOTE, "expected_revision": 0 } }));
        assert_eq!(r["error"]["code"], -32602, "{r}");
        assert!(r["error"]["message"].as_str().unwrap().contains("read-only"), "{r}");
    }
    assert_eq!(env.user_version(), 3);

    // --- Writable session A: the binding opens the vault, which migrates it additively.
    let mut a = Mcp::writable(&env.data, &env.obs);
    assert_eq!(env.user_version(), 4);
    assert_eq!(env.legacy(), legacy0);
    let names = a.tool_names();
    for t in ["knowledge_add", "knowledge_note_get", "knowledge_note_put", "knowledge_note_publish"] {
        assert!(names.iter().any(|n| n == t), "{names:?}");
    }
    let list = a.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let get_tool = tools.iter().find(|t| t["name"] == "knowledge_note_get").unwrap();
    assert_eq!(get_tool["annotations"]["readOnlyHint"], true);
    let put_tool = tools.iter().find(|t| t["name"] == "knowledge_note_put").unwrap();
    assert_eq!(put_tool["annotations"]["readOnlyHint"], false);
    let legacy = tools.iter().find(|t| t["name"] == "knowledge_add").unwrap();
    assert!(legacy["description"].as_str().unwrap().contains("Use knowledge_note_put for ordinary requests"));

    let state0 = env.state();
    let files0 = env.files();
    let path = note_rel(NOTE);
    let create = json!({
        "vault": "mat1", "key": NOTE, "expected_revision": 0, "kind": "study-note",
        "title": "Repaso del parcial 1", "markdown": "Ideas *clave* para el parcial.\n",
        "links": [
            { "kind": "reviews", "to": INT },
            { "kind": "prepares", "to": P1 },
            { "kind": "reviews", "to": DER },
        ],
    });
    let with = |base: &Value, patch: Value| {
        let mut args = base.clone();
        for (k, v) in patch.as_object().unwrap() {
            if v.is_null() {
                args.as_object_mut().unwrap().remove(k);
            } else {
                args[k] = v.clone();
            }
        }
        args
    };

    // --- Refusals write nothing, in SQLite or in Obsidian.
    let many: Vec<Value> = (0..33).map(|i| json!({ "kind": "k", "to": format!("mat1/x{i}") })).collect();
    let rejected = [
        (with(&create, json!({ "vault": "zeta" })), "writes only to vault \"mat1\""),
        (with(&create, json!({ "key": P1, "links": null })), "not a Kortex-managed note"),
        (with(&create, json!({ "expected_revision": 1 })), "create it with expected_revision 0"),
        (with(&create, json!({ "expected_revision": -1 })), "`expected_revision` must be an integer >= 0"),
        (with(&create, json!({ "links": [{ "kind": "x", "to": "mat1/nope" }] })), "\"mat1/nope\" does not exist"),
        (with(&create, json!({ "links": [{ "kind": "x", "to": NOTE }] })), "cannot link to itself"),
        (with(&create, json!({ "links": [{ "kind": "x", "to": LONE }] })), "no note in the Obsidian vault has `kortex_id: mat1/sin-nota`"),
        (with(&create, json!({ "links": many })), "(limit 32)"),
        (with(&create, json!({ "links": [{ "kind": "x", "to": P1, "path": "y" }] })), "unknown argument `path`"),
        (with(&create, json!({ "markdown": "x".repeat(64 * 1024 + 1) })), "at most 65536 bytes"),
        (with(&create, json!({ "markdown": "a\r\nb" })), "control character"),
        (with(&create, json!({ "kind": null })), "`kind` is required"),
        (with(&create, json!({ "archived": true })), "cannot be archived"),
        (with(&create, json!({ "path": "/tmp/x.md" })), "unknown argument `path`"),
    ];
    for (args, needle) in &rejected {
        let text = a.err("knowledge_note_put", args.clone());
        assert!(text.contains(needle), "{needle}: {text}");
    }
    // Another note already claiming the key is never adopted.
    put(&env.obs, "Otra/Copia.md", "---\nkortex_id: mat1/nota/repaso\n---\n");
    assert!(a.err("knowledge_note_put", create.clone()).contains("Otra/Copia.md already has `kortex_id: mat1/nota/repaso`"));
    fs::remove_dir_all(env.obs.join("Otra")).unwrap();
    assert!(a.err("knowledge_note_get", json!({ "vault": "mat1", "key": P1 })).contains("not a Kortex-managed note"));
    assert_eq!(env.state(), state0);
    assert_eq!(env.files(), files0);

    // --- Create, linked to the three legacy anchors.
    let out = a.ok("knowledge_note_put", create.clone());
    assert_eq!((out["status"].clone(), out["revision"].clone()), (json!("created"), json!(1)), "{out}");
    assert_eq!((out["origin"].clone(), out["verified"].clone()), (json!("user-requested"), json!(false)));
    assert_eq!(keys(&out["links"]), ["prepares>mat1/p1", "reviews>mat1/derivadas", "reviews>mat1/integrales"]);
    assert_eq!(keys(&out["links_added"]).len(), 3);
    assert_eq!(
        out["note"],
        json!({ "path": path, "status": "published", "revision": 1, "published_revision": 1, "file": "created", "error": null })
    );
    let text = env.read(&path);
    assert!(
        text.starts_with(
            "---\ngenerated_by: kortex\nkortex_vault: \"mat1\"\nkortex_id: \"mat1/nota/repaso\"\n\
             kortex_entity_kind: \"study-note\"\nkortex_revision: 1\nkortex_origin: user-requested\n\
             tags:\n  - kortex/aporte\n  - kortex/nota\n---\n"
        ),
        "{text}"
    );
    assert!(text.contains("# Repaso del parcial 1\n") && text.contains("\nIdeas *clave* para el parcial.\n"), "{text}");
    for line in [
        "- prepares → [[Cursos/Parcial 1]] (mat1/p1)\n",
        "- reviews → [[Kortex/Curso MAT1/Temas/Derivadas]] (mat1/derivadas)\n",
        "- reviews → [[Apuntes/Integrales]] (mat1/integrales)\n",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    let files1 = env.files();
    let changed: Vec<&String> = files1.keys().filter(|k| files0.get(*k) != files1.get(*k)).collect();
    assert_eq!(changed, [&path]);
    // The relations are ordinary graph edges, read with knowledge_get; no evidence.
    let got = a.ok("knowledge_get", json!({ "vault": "mat1", "key": NOTE }));
    assert_eq!(got["entity"]["managed_note"], true);
    assert_eq!(got["outgoing"]["items"].as_array().unwrap().len(), 3);
    assert_eq!(got["evidence"]["items"], json!([]));
    assert_eq!(got["entity"]["support"], json!({ "current": 0, "accepted": 0, "verified": 0 }));
    let got = a.ok("knowledge_get", json!({ "vault": "mat1", "key": P1 }));
    assert_eq!(got["entity"]["managed_note"], false);
    assert_eq!(got["incoming"]["items"][0]["from"], NOTE);
    assert_eq!(got["outgoing"]["items"].as_array().unwrap().len(), 2);

    // --- Session B (another process) edits revision 1: same key, same path.
    let mut b = Mcp::writable(&env.data, &env.obs);
    let v2 = json!({ "vault": "mat1", "key": NOTE, "expected_revision": 1, "markdown": "Ideas clave, versión 2.\n" });
    let out = b.ok("knowledge_note_put", v2.clone());
    assert_eq!((out["status"].clone(), out["revision"].clone()), (json!("updated"), json!(2)), "{out}");
    assert_eq!((out["links_added"].clone(), out["links_retired"].clone()), (json!([]), json!([])));
    assert_eq!((out["note"]["path"].clone(), out["note"]["file"].clone()), (json!(path), json!("updated")));
    let text2 = env.read(&path);
    assert!(text2.contains("kortex_revision: 2\n") && text2.contains("versión 2") && !text2.contains("*clave*"), "{text2}");
    assert_eq!(text2.matches("→ [[").count(), 3);
    let one = |sql: &str| env.rows(&[sql])[0].clone();
    assert_eq!(one("SELECT count(*) || '' FROM kg_entities WHERE key = 'mat1/nota/repaso'"), ["1"]);
    assert_eq!(one("SELECT count(*) || '|' || count(DISTINCT path) FROM kg_notes"), ["1|1"]);

    // --- Session A is now stale: refused, nothing written. Replaying B's call is a no-op.
    let state2 = env.state();
    let files2 = env.files();
    let msg = a.err("knowledge_note_put", with(&v2, json!({ "markdown": "otra cosa\n" })));
    assert!(msg.contains("stale expected_revision 1") && msg.contains("revision 2") && msg.contains("Nothing was written"), "{msg}");
    assert!(a.err("knowledge_note_put", with(&v2, json!({ "expected_revision": 7 }))).contains("stale"));
    assert!(a.err("knowledge_note_put", with(&create, json!({ "markdown": "otra\n" }))).contains("stale"));
    let out = a.ok("knowledge_note_put", v2.clone());
    assert_eq!((out["status"].clone(), out["revision"].clone()), (json!("unchanged"), json!(2)));
    assert_eq!(out["note"]["file"], "unchanged");
    // A changed kind is refused even with the right revision.
    assert!(a.err("knowledge_note_put", json!({ "vault": "mat1", "key": NOTE, "expected_revision": 2, "kind": "otro" })).contains("kind never changes"));
    assert_eq!(env.state(), state2);
    assert_eq!(env.files(), files2);

    // --- Unlink one target and retitle (revision 3): the edge is retired, not deleted.
    let out = a.ok(
        "knowledge_note_put",
        json!({ "vault": "mat1", "key": NOTE, "expected_revision": 2, "title": "Repaso parcial 1",
                "links": [{ "kind": "prepares", "to": P1 }, { "kind": "reviews", "to": DER }] }),
    );
    assert_eq!(out["revision"], 3);
    assert_eq!(keys(&out["links_retired"]), ["reviews>mat1/integrales"]);
    let text3 = env.read(&path);
    assert!(text3.contains("# Repaso parcial 1\n") && !text3.contains("[[Apuntes/Integrales]]"), "{text3}");
    assert_eq!(env.relation(NOTE, "reviews", INT), Some((1, true)));
    assert_eq!(env.relation(P1, "covers", INT), Some((0, false)));
    let got = a.ok("knowledge_get", json!({ "vault": "mat1", "key": INT }));
    assert_eq!(got["incoming"]["items"].as_array().unwrap().len(), 1, "{got}");
    assert_eq!(got["incoming"]["items"][0]["from"], P1);

    // --- History: exact earlier revisions stay readable.
    let r1 = b.ok("knowledge_note_get", json!({ "vault": "mat1", "key": NOTE, "revision": 1 }));
    assert_eq!((r1["markdown"].clone(), r1["title"].clone()), (json!("Ideas *clave* para el parcial.\n"), json!("Repaso del parcial 1")));
    assert_eq!((r1["current"].clone(), r1["latest_revision"].clone()), (json!(false), json!(3)));
    assert_eq!(keys(&r1["links"]).len(), 3);
    let latest = b.ok("knowledge_note_get", json!({ "vault": "mat1", "key": NOTE }));
    assert_eq!((latest["revision"].clone(), latest["current"].clone()), (json!(3), json!(true)));
    assert_eq!(keys(&latest["links"]), ["prepares>mat1/p1", "reviews>mat1/derivadas"]);
    assert_eq!(latest["origin"], "user-requested");
    assert_eq!(latest["note"]["status"], "published");
    assert!(b.err("knowledge_note_get", json!({ "vault": "mat1", "key": NOTE, "revision": 9 })).contains("no revision 9"));

    // --- A human edit makes the next publication pending; nothing is overwritten.
    let published3 = fs::read(env.obs.join(&path)).unwrap();
    let edited = format!("{text3}\nMi comentario a mano.\n");
    fs::write(env.obs.join(&path), &edited).unwrap();
    let out = a.ok("knowledge_note_put", json!({ "vault": "mat1", "key": NOTE, "expected_revision": 3, "markdown": "Versión 4.\n" }));
    assert_eq!(out["revision"], 4);
    let note = &out["note"];
    assert_eq!((note["status"].clone(), note["file"].clone(), note["published_revision"].clone()), (json!("pending"), Value::Null, json!(3)), "{out}");
    let error = note["error"].as_str().unwrap();
    assert!(error.contains("saved in SQLite as revision 4") && error.contains("changed outside Kortex"), "{error}");
    assert_eq!(env.read(&path), edited);
    let got = b.ok("knowledge_note_get", json!({ "vault": "mat1", "key": NOTE }));
    assert_eq!((got["markdown"].clone(), got["note"]["status"].clone()), (json!("Versión 4.\n"), json!("pending")));
    let out = b.ok("knowledge_note_publish", json!({ "vault": "mat1", "key": NOTE }));
    assert_eq!(out["note"]["status"], "pending");
    assert_eq!(env.read(&path), edited);

    // --- Fix (restore the published bytes) and retry: published from the latest SQLite state.
    fs::write(env.obs.join(&path), &published3).unwrap();
    let out = b.ok("knowledge_note_publish", json!({ "vault": "mat1", "key": NOTE }));
    assert_eq!(
        out["note"],
        json!({ "path": path, "status": "published", "revision": 4, "published_revision": 4, "file": "updated", "error": null })
    );
    let text4 = env.read(&path);
    assert!(text4.contains("Versión 4.") && text4.contains("kortex_revision: 4\n"), "{text4}");
    // A deleted note is written again; a published one is left as is.
    fs::remove_file(env.obs.join(&path)).unwrap();
    assert_eq!(a.ok("knowledge_note_publish", json!({ "vault": "mat1", "key": NOTE }))["note"]["file"], "created");
    assert_eq!(env.read(&path), text4);
    assert_eq!(a.ok("knowledge_note_publish", json!({ "vault": "mat1", "key": NOTE }))["note"]["file"], "unchanged");

    // --- Archive is refused while another active note links to this one.
    let out = a.ok(
        "knowledge_note_put",
        json!({ "vault": "mat1", "key": EJ, "expected_revision": 0, "kind": "exercise-note", "title": "Ejercicio de repaso",
                "markdown": "Resolver.\n", "links": [{ "kind": "practices", "to": NOTE }] }),
    );
    assert_eq!(out["note"]["status"], "published");
    let target = path.strip_suffix(".md").unwrap();
    assert!(env.read(&note_rel(EJ)).contains(&format!("- practices → [[{target}]] (mat1/nota/repaso)\n")));
    let state5 = env.state();
    let files5 = env.files();
    let archive = json!({ "vault": "mat1", "key": NOTE, "expected_revision": 4, "archived": true });
    let msg = a.err("knowledge_note_put", archive.clone());
    assert!(msg.contains("cannot be archived while active entities link to it") && msg.contains(EJ), "{msg}");
    assert!(a.err("knowledge_note_put", with(&archive, json!({ "links": [{ "kind": "prepares", "to": P1 }] }))).contains("no active links"));
    assert_eq!(env.state(), state5);
    assert_eq!(env.files(), files5);
    let out = a.ok("knowledge_note_put", json!({ "vault": "mat1", "key": EJ, "expected_revision": 1, "links": [] }));
    assert_eq!(keys(&out["links_retired"]), ["practices>mat1/nota/repaso"]);

    // --- Archive: hidden from current reads and Obsidian, history kept.
    let out = a.ok("knowledge_note_put", archive.clone());
    assert_eq!((out["revision"].clone(), out["archived"].clone(), out["links"].clone()), (json!(5), json!(true), json!([])));
    assert_eq!(keys(&out["links_retired"]), ["prepares>mat1/p1", "reviews>mat1/derivadas"]);
    assert_eq!(out["note"]["status"], "published");
    assert!(!env.obs.join(&path).exists(), "{path}");
    let found = a.ok("knowledge_search", json!({ "vault": "mat1", "query": "repaso" }));
    let found: Vec<&str> = found["results"].as_array().unwrap().iter().map(|e| e["key"].as_str().unwrap()).collect();
    assert_eq!(found, [EJ]);
    let got = a.ok("knowledge_get", json!({ "vault": "mat1", "key": P1 }));
    assert_eq!(got["incoming"]["items"], json!([]));
    assert_eq!(got["evidence"]["items"].as_array().unwrap().len(), 1);
    let got = a.ok("knowledge_get", json!({ "vault": "mat1", "key": NOTE }));
    assert_eq!((got["entity"]["archived"].clone(), got["outgoing"]["items"].clone()), (json!(true), json!([])));
    let r4 = b.ok("knowledge_note_get", json!({ "vault": "mat1", "key": NOTE, "revision": 4 }));
    assert_eq!((r4["markdown"].clone(), r4["entity_archived"].clone()), (json!("Versión 4.\n"), json!(true)));
    assert_eq!(keys(&r4["links"]).len(), 2);
    assert!(a.err("knowledge_note_put", json!({ "vault": "mat1", "key": EJ, "expected_revision": 2, "links": [{ "kind": "practices", "to": NOTE }] })).contains("archived"));
    assert!(a.err("knowledge_add", json!({ "vault": "mat1", "key": NOTE, "kind": "study-note", "title": "Repaso parcial 1" })).contains("managed note"));

    // --- Recover: the same relation rows come back (no duplicates), Markdown restored.
    let out = a.ok(
        "knowledge_note_put",
        json!({ "vault": "mat1", "key": NOTE, "expected_revision": 5, "archived": false,
                "links": [{ "kind": "prepares", "to": P1 }, { "kind": "reviews", "to": DER }] }),
    );
    assert_eq!((out["revision"].clone(), out["archived"].clone()), (json!(6), json!(false)));
    assert_eq!(keys(&out["links_added"]).len(), 2);
    let text6 = env.read(&path);
    assert!(text6.contains("Versión 4.") && text6.contains("[[Cursos/Parcial 1]]") && !text6.contains("archived"), "{text6}");
    let found = a.ok("knowledge_search", json!({ "vault": "mat1", "query": "repaso" }));
    assert_eq!(found["results"].as_array().unwrap().len(), 2);
    assert_eq!(env.relation(NOTE, "prepares", P1), Some((1, false)));
    // 2 legacy + 3 ever written by the note + 1 by the exercise.
    assert_eq!(one("SELECT count(*) || '' FROM kg_relations"), ["6"]);
    assert_eq!(one("SELECT count(*) || '' FROM kg_note_revisions WHERE entity_id = (SELECT id FROM kg_entities WHERE key = 'mat1/nota/repaso')"), ["6"]);

    // --- Legacy data untouched: every original row with its id, evidence still current.
    let now = env.legacy();
    for (table, rows) in legacy0.iter().enumerate() {
        for row in rows {
            assert!(now[table].contains(row), "legacy row {row} changed");
        }
    }
    assert_eq!(now[2], legacy0[2], "no evidence was added");
    let got = ro.ok("knowledge_get", json!({ "vault": "mat1", "key": P1 }));
    assert_eq!(got["entity"]["support"], json!({ "current": 1, "accepted": 1, "verified": 1 }));
    assert_eq!(got["outgoing"]["items"].as_array().unwrap().len(), 2);
    for rel in ["Cursos/Parcial 1.md", "Kortex/Curso MAT1/Temas/Derivadas.md", "Apuntes/Integrales.md"] {
        assert_eq!(env.files()[rel], files0[rel], "{rel}");
    }
    // An up-to-date vault: migrate reports nothing to do.
    assert!(env.kortex_ok(&["vault", "migrate", "mat1"]).contains("already at schema version 4"));

    a.finish();
    b.finish();
    ro.finish();
}
