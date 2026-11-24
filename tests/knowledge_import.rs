//! Knowledge Core v1, task 2: `kortex knowledge import <VAULT> <BATCH.json>`.
//!
//! Every `kortex` call is a separate OS process using the normal
//! `--data-dir` layout; results are checked through `Store`. All data is
//! synthetic and temporary; paths contain spaces and accents. The PDF is a
//! tiny fixture from `common::pdf_bytes` (requires Poppler's `pdftotext`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kortex::ingest::sha256_hex;
use kortex::knowledge::{EvidenceView, Locator, RelationKey, Support, Target};
use kortex::store::Store;
use serde_json::{json, Value};
use tempfile::TempDir;

mod common;
use common::pdf_bytes;

const MD: &str = "derivación compuesta.md";
const TXT: &str = "resumen ñandú.txt";
const PDF: &str = "parcial uno.pdf";

const DER: &str = "mat1/tema/derivadas";
const P1: &str = "mat1/parcial-1";
const EJ2: &str = "mat1/parcial-1/ejercicio-2";

struct Env {
    _root: TempDir,
    data: PathBuf,
    src: PathBuf,
    batches: PathBuf,
}

impl Env {
    fn new() -> Self {
        let root = tempfile::Builder::new().prefix("kortex importación ").tempdir().unwrap();
        let data = root.path().join("datos del vault");
        let src = root.path().join("Apuntes de cálculo");
        let batches = root.path().join("lotes revisados");
        for d in [&data, &src, &batches] {
            fs::create_dir(d).unwrap();
        }
        let src = src.canonicalize().unwrap();
        fs::write(src.join(MD), "# Derivadas\n\nLa regla de la cadena deriva funciones compuestas.\n").unwrap();
        fs::write(src.join(TXT), "Resumen\nla regla de la cadena también aparece acá\n").unwrap();
        fs::write(
            src.join(PDF),
            pdf_bytes(&["Primer parcial", "Ejercicio 2\nDerivar f compuesta con la regla de la cadena"]),
        )
        .unwrap();
        Env { _root: root, data, src, batches }
    }

    fn kortex(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kortex"))
            .arg("--data-dir")
            .arg(&self.data)
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.kortex(args);
        assert!(out.status.success(), "kortex {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// Run a command that must fail with exit code 1; returns stderr.
    fn fails(&self, args: &[&str]) -> String {
        let out = self.kortex(args);
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(1), "kortex {args:?} should fail: {stderr}");
        stderr
    }

    fn setup(&self) {
        self.ok(&["vault", "create", "mat1"]);
        self.ingest();
    }

    fn ingest(&self) -> String {
        self.ok(&["ingest", "mat1", self.src.to_str().unwrap()])
    }

    fn key(&self, rel: &str) -> String {
        self.src.join(rel).to_str().unwrap().to_owned()
    }

    fn hash(&self, rel: &str) -> String {
        sha256_hex(&fs::read(self.src.join(rel)).unwrap())
    }

    fn write_batch(&self, name: &str, batch: &Value) -> PathBuf {
        let p = self.batches.join(name);
        fs::write(&p, serde_json::to_string_pretty(batch).unwrap()).unwrap();
        p
    }

    fn import(&self, batch: &Path) -> Output {
        self.kortex(&["knowledge", "import", "mat1", batch.to_str().unwrap()])
    }

    fn db(&self) -> PathBuf {
        kortex::vault::db_path(&self.data, "mat1")
    }

    fn store(&self) -> Store {
        Store::open(&self.db()).unwrap()
    }

    /// Every row of the knowledge tables, for before/after comparison.
    fn dump(&self) -> Vec<String> {
        let conn = rusqlite::Connection::open(self.db()).unwrap();
        let mut out = Vec::new();
        for table in ["kg_entities", "kg_relations", "kg_evidence"] {
            let mut stmt = conn.prepare(&format!("SELECT * FROM {table} ORDER BY id")).unwrap();
            let n = stmt.column_count();
            let rows = stmt
                .query_map([], |r| {
                    let cols: Vec<String> = (0..n)
                        .map(|i| format!("{:?}", r.get::<_, rusqlite::types::Value>(i).unwrap()))
                        .collect();
                    Ok(format!("{table}: {}", cols.join(" | ")))
                })
                .unwrap();
            out.extend(rows.map(Result::unwrap));
        }
        out
    }
}

/// Evidence order: [0] Markdown lines, [1] text lines (second source),
/// [2] PDF page on a relation, [3] PDF page on an entity.
fn batch(env: &Env) -> Value {
    json!({
        "entities": [
            {"key": DER, "kind": "topic", "title": "Derivadas"},
            {"key": P1, "kind": "exam", "title": "Parcial 1"},
            {"key": EJ2, "kind": "exercise", "title": "Ejercicio 2"},
        ],
        "relations": [
            {"from": EJ2, "kind": "practices", "to": DER},
            {"from": P1, "kind": "includes", "to": EJ2},
        ],
        "evidence": [
            {"entity": DER, "source": env.key(MD), "sha256": env.hash(MD),
             "basis": "declared", "review": "accepted", "start_line": 3, "end_line": 3},
            {"entity": DER, "source": env.key(TXT), "sha256": env.hash(TXT),
             "basis": "declared", "review": "accepted", "start_line": 2, "end_line": 2},
            {"relation": {"from": EJ2, "kind": "practices", "to": DER},
             "source": env.key(PDF), "sha256": env.hash(PDF),
             "basis": "observed", "review": "pending", "page": 2},
            {"entity": EJ2, "source": env.key(PDF), "sha256": env.hash(PDF),
             "basis": "observed", "review": "accepted", "page": 2},
        ],
    })
}

fn stdout(out: &Output) -> String {
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout.clone()).unwrap()
}

/// `(path, start, end)` of each `[n] path:start-end` search line.
fn line_citations(out: &str) -> Vec<(String, usize, usize)> {
    out.lines()
        .filter(|l| l.starts_with('['))
        .filter_map(|l| {
            let (path, range) = l.split_once("] ")?.1.rsplit_once(':')?;
            let (a, b) = range.split_once('-')?;
            Some((path.to_owned(), a.parse().ok()?, b.parse().ok()?))
        })
        .collect()
}

#[test]
fn import_across_processes_is_idempotent_and_keeps_search_citations() {
    let env = Env::new();
    env.setup();
    let search_before = env.ok(&["search", "mat1", "regla", "cadena", "compuestas"]);

    let path = env.write_batch("lote MAT1 revisión.json", &batch(&env));
    let out = stdout(&env.import(&path));
    assert!(
        out.contains("9 registered (3 entities, 2 relations, 4 evidence), 0 updated (0 entity titles, 0 evidence reviews), 0 unchanged"),
        "{out}"
    );

    let store = env.store();
    let der = store.entity(DER).unwrap().unwrap();
    assert_eq!((der.kind.as_str(), der.title.as_str()), ("topic", "Derivadas"));
    assert_eq!(der.support, Support { current: 2, accepted: 2, verified: 2 });
    let practices = RelationKey::new(EJ2, "practices", DER);
    let r = store.relation(&practices).unwrap().unwrap();
    assert_eq!(r.support, Support { current: 1, accepted: 0, verified: 0 });
    let keys: Vec<_> = store.relations_of(EJ2).unwrap().into_iter().map(|r| r.key).collect();
    // Ordered by (from, kind, to): "mat1/parcial-1" sorts before ".../ejercicio-2".
    assert_eq!(keys, vec![RelationKey::new(P1, "includes", EJ2), practices.clone()]);
    let ev = store.evidence_for(&Target::Entity(DER.into()), EvidenceView::Current).unwrap();
    assert_eq!(ev.len(), 2);
    assert_eq!((ev[0].source.as_str(), ev[0].locator), (env.key(MD).as_str(), Locator::Lines { start: 3, end: 3 }));
    assert_eq!(ev[0].sha256, env.hash(MD));
    let ev_rel = store.evidence_for(&Target::Relation(practices.clone()), EvidenceView::Current).unwrap();
    assert_eq!((ev_rel.len(), ev_rel[0].locator), (1, Locator::Page(2)));
    let ids: Vec<i64> = ev.iter().map(|e| e.id).collect();
    drop(store);

    // Identical replay from another process: nothing new, same ids.
    let rows = env.dump();
    let out = stdout(&env.import(&path));
    assert!(out.contains("0 registered (0 entities, 0 relations, 0 evidence), 0 updated"), "{out}");
    assert!(out.contains("9 unchanged"), "{out}");
    assert_eq!(env.dump(), rows);
    let store = env.store();
    let ev = store.evidence_for(&Target::Entity(DER.into()), EvidenceView::Current).unwrap();
    assert_eq!(ev.iter().map(|e| e.id).collect::<Vec<_>>(), ids);
    drop(store);

    // A changed review decision is an update, not a new row.
    let mut reviewed = batch(&env);
    reviewed["evidence"][2]["review"] = json!("accepted");
    let out = stdout(&env.import(&env.write_batch("lote revisado.json", &reviewed)));
    assert!(out.contains("1 updated (0 entity titles, 1 evidence reviews), 8 unchanged"), "{out}");
    let s = env.store().relation(&practices).unwrap().unwrap().support;
    assert_eq!(s, Support { current: 1, accepted: 1, verified: 1 });
    assert_eq!(env.dump().len(), rows.len());

    // Search is untouched and still cites the line the evidence points to.
    let search_after = env.ok(&["search", "mat1", "regla", "cadena", "compuestas"]);
    assert_eq!(search_after, search_before);
    let cites = line_citations(&search_after);
    assert!(
        cites.iter().any(|(p, a, b)| *p == env.key(MD) && *a <= 3 && 3 <= *b),
        "{search_after}"
    );
}

#[test]
fn reingest_retires_old_evidence_and_stale_manifest_fails_atomically() {
    let env = Env::new();
    env.setup();
    let old = batch(&env);
    let old_path = env.write_batch("lote viejo.json", &old);
    stdout(&env.import(&old_path));
    let old_md_hash = env.hash(MD);

    fs::write(env.src.join(MD), "# Derivadas\n\nVersión revisada: la regla de la cadena.\nCon un ejemplo nuevo.\n")
        .unwrap();
    let out = env.ingest();
    assert!(out.contains("0 added, 1 updated, 2 unchanged"), "{out}");
    assert_ne!(env.hash(MD), old_md_hash);

    let store = env.store();
    let der = Target::Entity(DER.into());
    let current = store.evidence_for(&der, EvidenceView::Current).unwrap();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].source, env.key(TXT));
    let history = store.evidence_for(&der, EvidenceView::History).unwrap();
    assert_eq!(history.len(), 2);
    let old_md = history.iter().find(|e| e.source == env.key(MD)).unwrap();
    assert_eq!((old_md.current, old_md.sha256.as_str()), (false, old_md_hash.as_str()));
    // The confirmed second source keeps the entity supported.
    assert_eq!(store.entity(DER).unwrap().unwrap().support, Support { current: 1, accepted: 1, verified: 1 });
    drop(store);

    // Replaying the old manifest fails as a whole, from another process.
    let rows = env.dump();
    let err = String::from_utf8(env.import(&old_path).stderr).unwrap();
    let err2 = env.fails(&["knowledge", "import", "mat1", old_path.to_str().unwrap()]);
    assert_eq!(err, err2);
    assert!(err.contains("evidence[0]") && err.contains("resolve the citation again"), "{err}");
    assert!(err.contains("no knowledge records were written"), "{err}");
    assert_eq!(env.dump(), rows);

    // Valid new items ahead of the stale evidence are not written either.
    let mut mixed = old.clone();
    mixed["entities"].as_array_mut().unwrap().insert(0, json!({"key": "mat1/tema/integrales", "kind": "topic", "title": "Integrales"}));
    mixed["relations"].as_array_mut().unwrap().insert(0, json!({"from": P1, "kind": "covers", "to": "mat1/tema/integrales"}));
    mixed["evidence"][3]["review"] = json!("rejected");
    let err = env.fails(&["knowledge", "import", "mat1", env.write_batch("lote mixto.json", &mixed).to_str().unwrap()]);
    assert!(err.contains("resolve the citation again"), "{err}");
    assert_eq!(env.dump(), rows);
    assert!(env.store().entity("mat1/tema/integrales").unwrap().is_none());

    // A manifest resolved against the new revision is accepted; history stays.
    let mut fresh = old;
    fresh["evidence"][0]["sha256"] = json!(env.hash(MD));
    let out = stdout(&env.import(&env.write_batch("lote nuevo.json", &fresh)));
    assert!(out.contains("1 registered (0 entities, 0 relations, 1 evidence)"), "{out}");
    let store = env.store();
    assert_eq!(store.evidence_for(&der, EvidenceView::Current).unwrap().len(), 2);
    assert_eq!(store.evidence_for(&der, EvidenceView::History).unwrap().len(), 3);
}

#[test]
fn malformed_batches_are_rejected_with_diagnostics() {
    let env = Env::new();
    env.setup();
    let base = batch(&env);
    type Edit = Box<dyn Fn(&mut Value)>;
    let remove = |ptr: &'static str, key: &'static str| -> Edit {
        Box::new(move |v: &mut Value| {
            v.pointer_mut(ptr).unwrap().as_object_mut().unwrap().remove(key);
        })
    };
    let set = |ptr: &'static str, key: &'static str, val: Value| -> Edit {
        Box::new(move |v: &mut Value| {
            v.pointer_mut(ptr).unwrap()[key] = val.clone();
        })
    };
    let cases: Vec<(&str, Edit, &str)> = vec![
        ("page and lines", set("/evidence/0", "page", json!(1)), "evidence[0]: `page` cannot be combined"),
        ("page and start_line", set("/evidence/2", "start_line", json!(1)), "evidence[2]: `page` cannot be combined"),
        ("partial lines", remove("/evidence/1", "end_line"), "evidence[1]: a line locator needs both"),
        ("no locator", remove("/evidence/2", "page"), "evidence[2]: missing locator"),
        ("both targets", set("/evidence/0", "relation", json!({"from": EJ2, "kind": "practices", "to": DER})),
            "evidence[0]: has both `entity` and `relation`"),
        ("no target", remove("/evidence/2", "relation"), "evidence[2]: missing target"),
        ("unknown root key", set("", "notes", json!("x")), "batch: unknown key \"notes\""),
        ("unknown entity key", set("/entities/0", "parent", json!(P1)), "entities[0]: unknown key \"parent\""),
        ("unknown relation key", set("/relations/1", "weight", json!(1)), "relations[1]: unknown key \"weight\""),
        ("unknown evidence key", set("/evidence/3", "note", json!("x")), "evidence[3]: unknown key \"note\""),
        ("unknown key in target", set("/evidence/2/relation", "id", json!(1)), "evidence[2].relation: unknown key \"id\""),
        ("missing array", remove("", "relations"), "relations: required array is missing"),
        ("array of wrong type", set("", "entities", json!({})), "entities: expected an array"),
        ("item not an object", set("", "relations", json!([["a", "b", "c"]])), "relations[0]: expected an object"),
        ("title not a string", set("/entities/1", "title", json!(1)), "entities[1].title: expected a string"),
        ("missing key", remove("/entities/2", "kind"), "entities[2].kind: required string is missing"),
        ("entity not a string", set("/evidence/3", "entity", json!({"key": EJ2})), "evidence[3].entity: expected a string"),
        ("page as text", set("/evidence/2", "page", json!("2")), "evidence[2].page: expected a positive integer"),
        ("page zero", set("/evidence/2", "page", json!(0)), "evidence[2].page: expected a positive integer"),
        ("fractional page", set("/evidence/2", "page", json!(1.5)), "evidence[2].page: expected a positive integer"),
        ("page outside SQLite integer range", set("/evidence/2", "page", json!(u64::MAX)), "evidence[2].page: expected a positive integer"),
        ("negative line", set("/evidence/0", "start_line", json!(-1)), "evidence[0].start_line: expected a positive integer"),
        ("unknown basis", set("/evidence/0", "basis", json!("verified")), "evidence[0].basis (allowed: declared, observed, inferred)"),
        ("missing review", remove("/evidence/1", "review"), "evidence[1].review: required string is missing"),
        ("sha256 not a string", set("/evidence/1", "sha256", json!(null)), "evidence[1].sha256: expected a string"),
        ("relative source", set("/evidence/1", "source", json!("resumen ñandú.txt")), "evidence[1].source: expected the canonical absolute path"),
        // Structurally valid, rejected by the core with its own diagnostic.
        ("unknown entity", set("/evidence/3", "entity", json!("mat1/no-existe")), "unknown entity \"mat1/no-existe\""),
        ("source not indexed", set("/evidence/1", "source", json!(env.key("no indexado.txt"))), "is not indexed"),
    ];
    for (i, (name, edit, expected)) in cases.into_iter().enumerate() {
        let mut v = base.clone();
        edit(&mut v);
        let path = env.write_batch(&format!("caso {i} inválido.json"), &v);
        let err = env.fails(&["knowledge", "import", "mat1", path.to_str().unwrap()]);
        assert!(err.contains(expected), "{name}: {err}");
        assert!(env.dump().is_empty(), "{name}: partial write");
    }

    let raw = |name: &str, text: &str| {
        let p = env.batches.join(name);
        fs::write(&p, text).unwrap();
        env.fails(&["knowledge", "import", "mat1", p.to_str().unwrap()])
    };
    assert!(raw("no json.json", "{\"entities\": [").contains("batch is not valid JSON"));
    assert!(raw("raiz arreglo.json", "[]").contains("batch: expected an object"));
    let good = env.write_batch("lote válido.json", &base);
    let err = env.fails(&["knowledge", "import", "no-existe", good.to_str().unwrap()]);
    assert!(err.contains("vault \"no-existe\" not found"), "{err}");
    let missing = env.batches.join("falta.json");
    assert!(env.fails(&["knowledge", "import", "mat1", missing.to_str().unwrap()]).contains("reading batch"));
    assert!(env.dump().is_empty());
    assert!(!env.data.join("vaults/no-existe").exists());

    // The unmodified base batch imports, so each failure came from its edit.
    stdout(&env.import(&good));
    assert_eq!(env.dump().len(), 9);
    // Empty arrays are valid on their own.
    let empty = env.write_batch("lote vacío.json", &json!({"entities": [], "relations": [], "evidence": []}));
    assert!(stdout(&env.import(&empty)).contains("0 registered"));
}
