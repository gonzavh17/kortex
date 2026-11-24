//! Knowledge Core v1, task 1: schema v3 and minimal persistence/query.
//!
//! Every vault and source lives in a temporary directory. PDFs are tiny
//! fixtures from `common::pdf_bytes` (requires Poppler's `pdftotext`).

use std::fs;
use std::path::PathBuf;

use kortex::ingest::{ingest_dir, sha256_hex, IngestOptions};
use kortex::knowledge::{
    Basis, BatchReport, EvidenceView, KnowledgeBatch, Locator, NewEntity, NewEvidence, RelationKey,
    Review, Support, Target,
};
use kortex::store::Store;
use tempfile::TempDir;

mod common;
use common::pdf_bytes;

struct Env {
    _dir: TempDir,
    src: PathBuf,
    db: PathBuf,
}

impl Env {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("src");
        fs::create_dir(&src).unwrap();
        let src = src.canonicalize().unwrap();
        let db = dir.path().join("kortex.db");
        Env { _dir: dir, src, db }
    }

    fn put(&self, rel: &str, bytes: &[u8]) {
        fs::write(self.src.join(rel), bytes).unwrap();
    }

    /// Source key as stored by ingestion (canonical absolute path).
    fn key(&self, rel: &str) -> String {
        self.src.join(rel).to_str().unwrap().to_owned()
    }

    fn hash(&self, rel: &str) -> String {
        sha256_hex(&fs::read(self.src.join(rel)).unwrap())
    }

    fn open(&self) -> Store {
        Store::open(&self.db).unwrap()
    }

    fn ingest(&self, store: &mut Store) -> kortex::ingest::IngestReport {
        let r = ingest_dir(store, &self.src, &IngestOptions::default()).unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        r
    }

    fn count(&self, table: &str) -> i64 {
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    fn kg_counts(&self) -> (i64, i64, i64) {
        (self.count("kg_entities"), self.count("kg_relations"), self.count("kg_evidence"))
    }
}

fn ent(key: &str, kind: &str, title: &str) -> NewEntity {
    NewEntity { key: key.into(), kind: kind.into(), title: title.into() }
}

fn rel(from: &str, kind: &str, to: &str) -> RelationKey {
    RelationKey::new(from, kind, to)
}

fn ev(target: Target, env: &Env, rel_path: &str, locator: Locator, basis: Basis, review: Review) -> NewEvidence {
    NewEvidence {
        target,
        source: env.key(rel_path),
        sha256: env.hash(rel_path),
        locator,
        basis,
        review,
    }
}

fn lines(start: usize, end: usize) -> Locator {
    Locator::Lines { start, end }
}

// ---------------------------------------------------------------- fixtures

const ARQ_MD: &[u8] = b"# Arquitectura\n\nEl servidor MCP usa el buscador SQLite FTS5.\nLas consultas son lexicas.\n";
const NOTAS_MD: &[u8] = b"# Notas\n\nmcp.rs llama a Store::search.\nStore::search consulta chunks_fts.\n";

fn regimen_pdf() -> Vec<u8> {
    pdf_bytes(&[
        "Regimen de cursada MAT1",
        "Temario tentativo\nUnidad 1 Limites\nUnidad 2 Derivadas\nPrimer parcial unidades 1 y 2",
    ])
}

fn parcial_pdf() -> Vec<u8> {
    pdf_bytes(&["Primer parcial MAT1", "Ejercicio 3\nCalcular la derivada de f compuesta"])
}

fn put_fixtures(env: &Env) {
    env.put("regimen.pdf", &regimen_pdf());
    env.put("parcial1.pdf", &parcial_pdf());
    env.put("arquitectura.md", ARQ_MD);
    env.put("notas.md", NOTAS_MD);
}

const P1: &str = "mat1/parcial-1";
const U1: &str = "mat1/unidad-1";
const U2: &str = "mat1/unidad-2";
const LIM: &str = "mat1/tema/limites";
const DER: &str = "mat1/tema/derivadas";
const EJ3: &str = "mat1/parcial-1/ejercicio-3";
const MCP: &str = "sw/servidor-mcp";
const FTS: &str = "sw/buscador-sqlite-fts5";

/// MAT1 map and the MCP/FTS5 claim, through the same batch API.
fn map_batch(env: &Env) -> KnowledgeBatch {
    let t = |k: &RelationKey| Target::Relation(k.clone());
    let covers_u2 = rel(P1, "covers", U2);
    let practices = rel(EJ3, "practices", DER);
    let assesses_u2 = rel(EJ3, "assesses", U2);
    let uses = rel(MCP, "uses", FTS);
    KnowledgeBatch {
        entities: vec![
            ent(P1, "exam", "Parcial 1"),
            ent(U1, "unit", "Unidad 1"),
            ent(U2, "unit", "Unidad 2"),
            ent(LIM, "topic", "Límites"),
            ent(DER, "topic", "Derivadas"),
            ent(EJ3, "exercise", "Ejercicio 3"),
            ent(MCP, "component", "Servidor MCP"),
            ent(FTS, "component", "Buscador SQLite/FTS5"),
        ],
        relations: vec![
            rel(P1, "covers", U1),
            covers_u2.clone(),
            rel(U1, "includes", LIM),
            rel(U2, "includes", LIM),
            rel(U2, "includes", DER),
            rel(EJ3, "part-of", P1),
            practices.clone(),
            // Cross-link outside any unit/exam tree, and a second relation
            // between the same pair of entities.
            assesses_u2.clone(),
            rel(EJ3, "applies", DER),
            uses.clone(),
            // Cross-domain link on the same model.
            rel(FTS, "indexes", P1),
        ],
        evidence: vec![
            // The syllabus declares a tentative scope.
            ev(t(&covers_u2), env, "regimen.pdf", Locator::Page(2), Basis::Declared, Review::Accepted),
            // The exercise is observed on page 2 of the real midterm.
            ev(Target::Entity(EJ3.into()), env, "parcial1.pdf", Locator::Page(2), Basis::Observed, Review::Accepted),
            ev(t(&practices), env, "parcial1.pdf", Locator::Page(2), Basis::Observed, Review::Pending),
            // Inference with a valid citation, even accepted by review.
            ev(t(&assesses_u2), env, "parcial1.pdf", Locator::Page(2), Basis::Inferred, Review::Accepted),
            // Software claim backed by lines of two documents.
            ev(t(&uses), env, "arquitectura.md", lines(3, 3), Basis::Declared, Review::Accepted),
            ev(t(&uses), env, "notas.md", lines(3, 4), Basis::Observed, Review::Accepted),
        ],
    }
}

fn setup() -> (Env, Store) {
    let env = Env::new();
    put_fixtures(&env);
    let mut store = env.open();
    env.ingest(&mut store);
    (env, store)
}

fn evidence_ids(store: &Store, target: &Target) -> Vec<i64> {
    store.evidence_for(target, EvidenceView::History).unwrap().iter().map(|e| e.id).collect()
}

// ------------------------------------------------------------- migrations

/// Frozen copy of schema v1 (as shipped).
const V1_SCHEMA: &str = r#"
CREATE TABLE sources (
    id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, sha256 TEXT NOT NULL,
    size_bytes INTEGER NOT NULL, ingested_at INTEGER NOT NULL);
CREATE TABLE chunks (
    id INTEGER PRIMARY KEY,
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL, start_line INTEGER NOT NULL, end_line INTEGER NOT NULL,
    text TEXT NOT NULL, UNIQUE (source_id, ordinal));
CREATE VIRTUAL TABLE chunks_fts USING fts5(
    text, content = 'chunks', content_rowid = 'id',
    tokenize = 'unicode61 remove_diacritics 2');
CREATE TRIGGER chunks_ai AFTER INSERT ON chunks BEGIN
    INSERT INTO chunks_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER chunks_ad AFTER DELETE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;
CREATE TRIGGER chunks_au AFTER UPDATE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, text) VALUES ('delete', old.id, old.text);
    INSERT INTO chunks_fts(rowid, text) VALUES (new.id, new.text);
END;
"#;

/// Frozen copy of the v2 migration (as shipped).
const V2_MIGRATION: &str =
    "ALTER TABLE chunks ADD COLUMN page INTEGER CHECK (page IS NULL OR page >= 1);";

/// Write a vault at `version` (1 or 2) with `arquitectura.md` indexed as two
/// chunks, plus (v2 only) a PDF chunk on page 2.
fn make_old_vault(env: &Env, version: i64) {
    env.put("arquitectura.md", ARQ_MD);
    let conn = rusqlite::Connection::open(&env.db).unwrap();
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    conn.execute_batch(V1_SCHEMA).unwrap();
    if version == 2 {
        conn.execute_batch(V2_MIGRATION).unwrap();
    }
    conn.execute(
        "INSERT INTO sources (id, path, sha256, size_bytes, ingested_at) VALUES (1, ?1, ?2, ?3, 0)",
        rusqlite::params![env.key("arquitectura.md"), env.hash("arquitectura.md"), ARQ_MD.len() as i64],
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO chunks (source_id, ordinal, start_line, end_line, text)
         VALUES (1, 0, 1, 1, '# Arquitectura'),
                (1, 1, 3, 4, 'El servidor MCP usa el buscador SQLite FTS5.\nLas consultas son lexicas.');",
    )
    .unwrap();
    if version == 2 {
        let pdf = parcial_pdf();
        env.put("parcial1.pdf", &pdf);
        conn.execute(
            "INSERT INTO sources (id, path, sha256, size_bytes, ingested_at) VALUES (2, ?1, ?2, ?3, 0)",
            rusqlite::params![env.key("parcial1.pdf"), sha256_hex(&pdf), pdf.len() as i64],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO chunks (source_id, ordinal, start_line, end_line, page, text)
             VALUES (2, 0, 1, 2, 2, 'Ejercicio 3\nCalcular la derivada de f compuesta');",
        )
        .unwrap();
    }
    conn.pragma_update(None, "user_version", version).unwrap();
}

#[test]
fn v1_and_v2_vaults_migrate_keep_search_and_persist_knowledge() {
    for version in [1, 2] {
        let env = Env::new();
        make_old_vault(&env, version);
        let arq = env.key("arquitectura.md");

        let mut store = env.open();
        // Search and citations are unchanged, without reingest.
        let hits = store.search("servidor FTS5", 10).unwrap();
        assert_eq!(hits.len(), 1, "v{version}");
        assert_eq!(hits[0].citation(), format!("{arq}:3-4"), "v{version}");
        if version == 2 {
            let hits = store.search("derivada compuesta", 10).unwrap();
            assert_eq!(hits[0].citation(), format!("{}#page=2", env.key("parcial1.pdf")));
        }

        let uses = rel(MCP, "uses", FTS);
        let mut batch = KnowledgeBatch {
            entities: vec![ent(MCP, "component", "Servidor MCP"), ent(FTS, "component", "FTS5")],
            relations: vec![uses.clone()],
            evidence: vec![ev(Target::Relation(uses.clone()), &env, "arquitectura.md", lines(3, 3), Basis::Declared, Review::Accepted)],
        };
        if version == 2 {
            batch.entities.push(ent(EJ3, "exercise", "Ejercicio 3"));
            batch.evidence.push(ev(Target::Entity(EJ3.into()), &env, "parcial1.pdf", Locator::Page(2), Basis::Observed, Review::Pending));
        }
        store.record_knowledge(&batch).unwrap();
        drop(store);

        // Reopen: schema current, old rows intact, knowledge recovered.
        let conn = rusqlite::Connection::open(&env.db).unwrap();
        let v: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(v, 4, "v{version}");
        drop(conn);
        assert_eq!(env.count("chunks"), if version == 2 { 3 } else { 2 });

        let mut store = env.open();
        assert_eq!(store.search("servidor FTS5", 10).unwrap()[0].citation(), format!("{arq}:3-4"));
        let r = store.relation(&uses).unwrap().unwrap();
        assert_eq!(r.support, Support { current: 1, accepted: 1, verified: 1 });
        let e = store.evidence_for(&Target::Relation(uses), EvidenceView::Current).unwrap();
        assert_eq!((e[0].source.as_str(), e[0].locator, e[0].current), (arq.as_str(), lines(3, 3), true));
        if version == 2 {
            let e = store.evidence_for(&Target::Entity(EJ3.into()), EvidenceView::Current).unwrap();
            assert_eq!(e[0].locator, Locator::Page(2));
        }
        // Ingestion still sees the migrated sources as unchanged.
        let report = ingest_dir(&mut store, &env.src, &IngestOptions::default()).unwrap();
        assert_eq!((report.added, report.updated), (0, 0), "v{version}");
    }
}

// -------------------------------------------------------- graph structure

#[test]
fn academic_and_software_maps_share_the_api() {
    let (env, mut store) = setup();
    store.record_knowledge(&map_batch(&env)).unwrap();

    let keys = |k: &str| -> Vec<RelationKey> {
        store.relations_of(k).unwrap().into_iter().map(|r| r.key).collect()
    };
    // One exam covers several units; a topic belongs to several units.
    // Order is by (from, kind, to) keys, not insertion.
    assert_eq!(
        keys(P1),
        vec![rel(P1, "covers", U1), rel(P1, "covers", U2), rel(EJ3, "part-of", P1), rel(FTS, "indexes", P1)]
    );
    assert_eq!(keys(LIM), vec![rel(U1, "includes", LIM), rel(U2, "includes", LIM)]);
    // Several relations between the same pair, plus a cross-link to a unit.
    assert_eq!(
        keys(EJ3),
        vec![
            rel(EJ3, "applies", DER),
            rel(EJ3, "assesses", U2),
            rel(EJ3, "part-of", P1),
            rel(EJ3, "practices", DER),
        ]
    );
    // Software, same API.
    assert_eq!(keys(MCP), vec![rel(MCP, "uses", FTS)]);
    let uses = store.relation(&rel(MCP, "uses", FTS)).unwrap().unwrap();
    assert_eq!(uses.support, Support { current: 2, accepted: 2, verified: 2 });

    // Declared (syllabus) vs observed (real exam) evidence keep their basis.
    let covers = store.evidence_for(&Target::Relation(rel(P1, "covers", U2)), EvidenceView::Current).unwrap();
    assert_eq!((covers.len(), covers[0].basis, covers[0].locator), (1, Basis::Declared, Locator::Page(2)));
    let ej = store.evidence_for(&Target::Entity(EJ3.into()), EvidenceView::Current).unwrap();
    assert_eq!((ej[0].basis, ej[0].source.clone()), (Basis::Observed, env.key("parcial1.pdf")));

    let e = store.entity(EJ3).unwrap().unwrap();
    assert_eq!((e.kind.as_str(), e.title.as_str(), e.support.verified), ("exercise", "Ejercicio 3", 1));
    assert!(store.entity("mat1/inexistente").unwrap().is_none());
    assert!(store.relations_of("mat1/inexistente").unwrap().is_empty());

    // Lexical search is unaffected.
    assert_eq!(store.search("derivada compuesta", 10).unwrap()[0].page, Some(2));
}

// ------------------------------------------------ identity and idempotency

#[test]
fn ids_are_stable_and_reimport_is_idempotent() {
    let (env, mut store) = setup();
    let batch = map_batch(&env);
    let first = store.record_knowledge(&batch).unwrap();
    assert_eq!(
        first,
        BatchReport { entities_added: 8, relations_added: 11, evidence_added: 6, ..Default::default() }
    );
    let uses = Target::Relation(rel(MCP, "uses", FTS));
    let ids = evidence_ids(&store, &uses);
    let before = env.kg_counts();

    // Same batch: nothing added, same ids.
    let again = store.record_knowledge(&batch).unwrap();
    assert_eq!(again, BatchReport { unchanged: 25, ..Default::default() });
    assert_eq!(env.kg_counts(), before);
    assert_eq!(evidence_ids(&store, &uses), ids);

    // Reordered batch with a retitled entity: keys and evidence ids hold.
    let mut reordered = batch.clone();
    reordered.entities.reverse();
    reordered.relations.reverse();
    reordered.evidence.reverse();
    reordered.entities.iter_mut().find(|e| e.key == MCP).unwrap().title = "MCP stdio server".into();
    let r = store.record_knowledge(&reordered).unwrap();
    assert_eq!((r.entities_updated, r.entities_added, r.relations_added, r.evidence_added), (1, 0, 0, 0));
    assert_eq!(env.kg_counts(), before);
    assert_eq!(store.entity(MCP).unwrap().unwrap().title, "MCP stdio server");
    assert_eq!(evidence_ids(&store, &uses), ids);

    // An explicit review change updates the row in place.
    let mut reviewed = KnowledgeBatch::default();
    reviewed.evidence.push(ev(
        Target::Relation(rel(EJ3, "practices", DER)),
        &env,
        "parcial1.pdf",
        Locator::Page(2),
        Basis::Observed,
        Review::Accepted,
    ));
    let practice_ids = evidence_ids(&store, &reviewed.evidence[0].target);
    assert_eq!(store.record_knowledge(&reviewed).unwrap().evidence_updated, 1);
    assert_eq!(evidence_ids(&store, &reviewed.evidence[0].target), practice_ids);
    assert_eq!(env.kg_counts(), before);

    // Survives close and reopen.
    drop(store);
    let store = env.open();
    assert_eq!(evidence_ids(&store, &uses), ids);
    assert_eq!(store.relations_of(P1).unwrap().len(), 4);
}

#[test]
fn invalid_batches_are_rejected_without_partial_writes() {
    let (env, mut store) = setup();
    store.record_knowledge(&map_batch(&env)).unwrap();
    let before = env.kg_counts();
    let uses = Target::Relation(rel(MCP, "uses", FTS));

    let page = |p| ev(Target::Entity(EJ3.into()), &env, "parcial1.pdf", Locator::Page(p), Basis::Observed, Review::Pending);
    let md = |loc| ev(uses.clone(), &env, "notas.md", loc, Basis::Observed, Review::Pending);
    let stale = NewEvidence { sha256: sha256_hex(b"otra revision"), ..md(lines(1, 1)) };
    let unindexed = NewEvidence { source: env.key("no-existe.md"), ..md(lines(1, 1)) };

    let cases: Vec<(&str, KnowledgeBatch)> = vec![
        ("page 9", KnowledgeBatch { evidence: vec![page(9)], ..Default::default() }),
        ("page 0", KnowledgeBatch { evidence: vec![page(0)], ..Default::default() }),
        ("line locator on a PDF", KnowledgeBatch {
            evidence: vec![NewEvidence { locator: lines(1, 1), ..page(1) }],
            ..Default::default()
        }),
        ("page on Markdown", KnowledgeBatch { evidence: vec![md(Locator::Page(1))], ..Default::default() }),
        ("lines beyond text", KnowledgeBatch { evidence: vec![md(lines(4, 5))], ..Default::default() }),
        ("line 0", KnowledgeBatch { evidence: vec![md(lines(0, 1))], ..Default::default() }),
        ("reversed range", KnowledgeBatch { evidence: vec![md(lines(3, 2))], ..Default::default() }),
        ("stale hash", KnowledgeBatch { evidence: vec![stale], ..Default::default() }),
        ("unindexed source", KnowledgeBatch { evidence: vec![unindexed], ..Default::default() }),
        ("unknown entity in relation", KnowledgeBatch {
            relations: vec![rel(P1, "covers", "mat1/unidad-9")],
            ..Default::default()
        }),
        ("unknown relation target", KnowledgeBatch {
            evidence: vec![NewEvidence { target: Target::Relation(rel(P1, "covers", LIM)), ..page(2) }],
            ..Default::default()
        }),
        ("kind change", KnowledgeBatch { entities: vec![ent(P1, "topic", "Parcial 1")], ..Default::default() }),
        ("empty key", KnowledgeBatch { entities: vec![ent("", "topic", "x")], ..Default::default() }),
        ("padded key", KnowledgeBatch { entities: vec![ent(" mat1/x", "topic", "x")], ..Default::default() }),
        ("blank title", KnowledgeBatch { entities: vec![ent("mat1/x", "topic", "  ")], ..Default::default() }),
    ];
    for (name, mut batch) in cases {
        // Valid new items first, so a non-atomic write would leave traces.
        batch.entities.insert(0, ent("mat1/tema/integrales", "topic", "Integrales"));
        batch.relations.insert(0, rel(U2, "includes", "mat1/tema/integrales"));
        batch.evidence.insert(0, md(lines(1, 1)));
        let err = store.record_knowledge(&batch).unwrap_err();
        assert_eq!(env.kg_counts(), before, "{name}: {err:#}");
        assert!(store.entity("mat1/tema/integrales").unwrap().is_none(), "{name}");
    }
    // The same valid prefix alone is accepted.
    let mut ok = KnowledgeBatch::default();
    ok.entities.push(ent("mat1/tema/integrales", "topic", "Integrales"));
    ok.relations.push(rel(U2, "includes", "mat1/tema/integrales"));
    ok.evidence.push(md(lines(4, 4)));
    store.record_knowledge(&ok).unwrap();
    assert_eq!(env.kg_counts(), (before.0 + 1, before.1 + 1, before.2 + 1));
}

#[test]
fn line_ranges_must_overlap_indexed_text() {
    let env = Env::new();
    // The heading splits the file; blank line 2 belongs to no chunk.
    env.put("huecos.md", b"Intro del componente\n\n# Detalle\nUsa SQLite FTS5.\n");
    let mut store = env.open();
    env.ingest(&mut store);
    let path = env.key("huecos.md");
    assert_eq!(store.search("intro", 10).unwrap()[0].citation(), format!("{path}:1-1"));
    assert_eq!(store.search("sqlite", 10).unwrap()[0].citation(), format!("{path}:3-4"));

    let base = KnowledgeBatch { entities: vec![ent(MCP, "component", "Servidor MCP")], ..Default::default() };
    store.record_knowledge(&base).unwrap();
    let cite = |loc| KnowledgeBatch {
        evidence: vec![ev(Target::Entity(MCP.into()), &env, "huecos.md", loc, Basis::Declared, Review::Pending)],
        ..Default::default()
    };

    // A range that falls entirely in the gap is rejected, and writes nothing.
    let err = store.record_knowledge(&cite(lines(2, 2))).unwrap_err();
    assert!(format!("{err:#}").contains("no indexed text"), "{err:#}");
    assert_eq!(env.count("kg_evidence"), 0);

    // Ranges touching a chunk, or spanning the gap across both, are accepted.
    for loc in [lines(1, 2), lines(2, 3), lines(1, 4), lines(4, 4)] {
        store.record_knowledge(&cite(loc)).unwrap();
    }
    let got: Vec<Locator> = store
        .evidence_for(&Target::Entity(MCP.into()), EvidenceView::Current)
        .unwrap()
        .iter()
        .map(|e| e.locator)
        .collect();
    assert_eq!(got, vec![lines(1, 2), lines(1, 4), lines(2, 3), lines(4, 4)]);
}

#[test]
fn relations_of_lists_self_link_once_with_both_directions() {
    let (env, mut store) = setup();
    let mut batch = map_batch(&env);
    batch.relations.push(rel(DER, "generalizes", DER));
    store.record_knowledge(&batch).unwrap();

    let keys: Vec<RelationKey> = store.relations_of(DER).unwrap().into_iter().map(|r| r.key).collect();
    // Outgoing self-link (once) plus incoming relations, ordered by keys.
    assert_eq!(
        keys,
        vec![
            rel(EJ3, "applies", DER),
            rel(EJ3, "practices", DER),
            rel(DER, "generalizes", DER),
            rel(U2, "includes", DER),
        ]
    );
    // Support is still attached per relation.
    let practices = store.relations_of(DER).unwrap().into_iter().find(|r| r.key == rel(EJ3, "practices", DER)).unwrap();
    assert_eq!(practices.support, Support { current: 1, accepted: 0, verified: 0 });
    assert!(store.relations_of("mat1/inexistente").unwrap().is_empty());
}

// ------------------------------------------- basis, review and currency

#[test]
fn inference_with_valid_citation_stays_an_inference() {
    let (env, mut store) = setup();
    store.record_knowledge(&map_batch(&env)).unwrap();
    let assesses = rel(EJ3, "assesses", U2);
    let e = store.evidence_for(&Target::Relation(assesses.clone()), EvidenceView::Current).unwrap();
    assert_eq!(e.len(), 1);
    // The citation resolves, the hash matches, and review accepted it...
    assert_eq!((e[0].current, e[0].review, e[0].sha256.clone()), (true, Review::Accepted, env.hash("parcial1.pdf")));
    // ...yet it is still an inference and never counts as verified.
    assert_eq!(e[0].basis, Basis::Inferred);
    let r = store.relation(&assesses).unwrap().unwrap();
    assert_eq!(r.support, Support { current: 1, accepted: 1, verified: 0 });
    // A current but unreviewed observation is not verified either.
    let practices = store.relation(&rel(EJ3, "practices", DER)).unwrap().unwrap();
    assert_eq!(practices.support, Support { current: 1, accepted: 0, verified: 0 });
}

#[test]
fn hash_change_retires_evidence_keeps_history_and_second_source() {
    let (env, mut store) = setup();
    store.record_knowledge(&map_batch(&env)).unwrap();
    let uses_key = rel(MCP, "uses", FTS);
    let uses = Target::Relation(uses_key.clone());
    let old_hash = env.hash("arquitectura.md");
    let ids = evidence_ids(&store, &uses);

    // A failed update (invalid UTF-8) is not a new revision: nothing changes.
    env.put("arquitectura.md", b"\xff\xfe roto");
    let r = ingest_dir(&mut store, &env.src, &IngestOptions::default()).unwrap();
    assert_eq!(r.errors.len(), 1);
    assert_eq!(store.evidence_for(&uses, EvidenceView::Current).unwrap().len(), 2);

    // A missing file is not a deletion either (out of scope: index unchanged).
    fs::remove_file(env.src.join("arquitectura.md")).unwrap();
    env.ingest(&mut store);
    assert_eq!(store.evidence_for(&uses, EvidenceView::Current).unwrap().len(), 2);

    // A successful reingest with new bytes (shorter than the cited range).
    env.put("arquitectura.md", b"# Arquitectura\n");
    assert_eq!(env.ingest(&mut store).updated, 1);

    let current = store.evidence_for(&uses, EvidenceView::Current).unwrap();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].source, env.key("notas.md"));
    let history = store.evidence_for(&uses, EvidenceView::History).unwrap();
    assert_eq!(history.iter().map(|e| e.id).collect::<Vec<_>>(), ids);
    let old = history.iter().find(|e| e.source == env.key("arquitectura.md")).unwrap();
    // Kept as recorded: old hash and locator, not re-resolved against new bytes.
    assert_eq!((old.current, old.sha256.as_str(), old.locator), (false, old_hash.as_str(), lines(3, 3)));
    assert_eq!((old.basis, old.review), (Basis::Declared, Review::Accepted));
    // The second, current and reviewed source keeps the relation supported.
    assert_eq!(store.relation(&uses_key).unwrap().unwrap().support, Support { current: 1, accepted: 1, verified: 1 });

    // Persisted across reopen.
    drop(store);
    let mut store = env.open();
    assert_eq!(store.evidence_for(&uses, EvidenceView::Current).unwrap().len(), 1);
    assert_eq!(store.evidence_for(&uses, EvidenceView::History).unwrap().len(), 2);

    // Replaying the old citation is refused; a fresh one can be recorded.
    let stale = NewEvidence { sha256: old_hash, ..ev(uses.clone(), &env, "arquitectura.md", lines(1, 1), Basis::Declared, Review::Accepted) };
    assert!(store.record_knowledge(&KnowledgeBatch { evidence: vec![stale], ..Default::default() }).is_err());

    // When the second source also changes, the relation stays listed but
    // has no current support; every row remains in the history.
    env.put("notas.md", b"# Notas\n\nreescrito\n");
    assert_eq!(env.ingest(&mut store).updated, 1);
    assert!(store.evidence_for(&uses, EvidenceView::Current).unwrap().is_empty());
    assert_eq!(store.evidence_for(&uses, EvidenceView::History).unwrap().len(), 2);
    assert_eq!(store.relation(&uses_key).unwrap().unwrap().support, Support::default());
    assert_eq!(store.relations_of(MCP).unwrap().len(), 1);
    assert_eq!(env.count("kg_evidence"), 6);
}
