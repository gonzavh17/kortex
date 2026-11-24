//! End-to-end PDF ingestion tests. Every `kortex` call is a separate process.
//!
//! Requires Poppler's `pdftotext` on PATH. Fixtures are tiny PDFs generated
//! by `common::pdf_bytes` (Helvetica, WinAnsiEncoding); no real coursework.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

use tempfile::TempDir;

mod common;
use common::pdf_bytes;

struct Env {
    data: TempDir,
    src: TempDir,
}

impl Env {
    fn new() -> Self {
        Env { data: TempDir::new().unwrap(), src: TempDir::new().unwrap() }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_kortex"));
        c.arg("--data-dir").arg(self.data.path()).args(args);
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "kortex {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn src(&self) -> &str {
        self.src.path().to_str().unwrap()
    }

    fn put(&self, rel: &str, bytes: &[u8]) {
        let p = self.src.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }
}

#[derive(Debug, PartialEq)]
enum Cite {
    Page(PathBuf, usize),
    Lines(PathBuf, usize, usize),
}

fn citations(out: &str) -> Vec<Cite> {
    out.lines()
        .filter(|l| l.starts_with('['))
        .map(|l| {
            let cite = l.split_once("] ").unwrap().1;
            if let Some((path, page)) = cite.rsplit_once("#page=") {
                Cite::Page(path.into(), page.parse().unwrap())
            } else {
                let (path, range) = cite.rsplit_once(':').unwrap();
                let (a, b) = range.split_once('-').unwrap();
                Cite::Lines(path.into(), a.parse().unwrap(), b.parse().unwrap())
            }
        })
        .collect()
}

fn canon(env: &Env, rel: &str) -> PathBuf {
    env.src.path().join(rel).canonicalize().unwrap()
}

/// Three pages; page 2 is empty and must not shift page 3's number.
fn apuntes() -> Vec<u8> {
    pdf_bytes(&[
        "Introduccion al calculo integral",
        "",
        "Ejercicio 5: integración por partes\nCalcular la integral de x por e a la x",
    ])
}

#[test]
fn pdf_cites_page_from_new_process_and_keeps_text_format() {
    let env = Env::new();
    env.put("guias/apuntes.pdf", &apuntes());
    env.put("notas.md", b"# Notas\n\nrepaso de integracion por partes\n");
    env.ok(&["vault", "create", "mat1"]);
    let out = env.ok(&["ingest", "mat1", env.src()]);
    assert!(out.contains("2 added, 0 updated, 0 unchanged"), "{out}");

    // New process: page cite for the PDF, line cite for Markdown.
    let out = env.ok(&["search", "mat1", "integracion", "partes"]);
    let cites = citations(&out);
    assert_eq!(cites.len(), 2, "{out}");
    assert!(cites.contains(&Cite::Page(canon(&env, "guias/apuntes.pdf"), 3)), "{out}");
    assert!(cites.contains(&Cite::Lines(canon(&env, "notas.md"), 1, 3)), "{out}");
    assert!(out.contains("Ejercicio 5: integración por partes"), "{out}");

    assert_eq!(
        citations(&env.ok(&["search", "mat1", "Introduccion"])),
        vec![Cite::Page(canon(&env, "guias/apuntes.pdf"), 1)]
    );
    // Terms on different pages never match the same chunk.
    assert_eq!(env.ok(&["search", "mat1", "Introduccion", "Ejercicio"]).trim(), "no results");
}

#[test]
fn pdf_reingest_is_idempotent_and_modification_replaces_chunks() {
    let env = Env::new();
    env.put("a.pdf", &apuntes());
    env.ok(&["vault", "create", "mat1"]);
    env.ok(&["ingest", "mat1", env.src()]);
    let before = env.ok(&["search", "mat1", "integral"]);

    let out = env.ok(&["ingest", "mat1", env.src()]);
    assert!(out.contains("0 added, 0 updated, 1 unchanged"), "{out}");
    assert!(out.contains("vault now has 1 sources, 2 chunks"), "{out}");
    assert_eq!(env.ok(&["search", "mat1", "integral"]), before);

    env.put("a.pdf", &pdf_bytes(&["", "Ejercicio 8: momento de inercia de una placa"]));
    let out = env.ok(&["ingest", "mat1", env.src()]);
    assert!(out.contains("0 added, 1 updated, 0 unchanged"), "{out}");
    assert!(out.contains("vault now has 1 sources, 1 chunks"), "{out}");
    assert_eq!(env.ok(&["search", "mat1", "partes"]).trim(), "no results");
    assert_eq!(
        citations(&env.ok(&["search", "mat1", "momento", "inercia"])),
        vec![Cite::Page(canon(&env, "a.pdf"), 2)]
    );
}

#[test]
fn pdf_without_text_or_broken_is_reported_and_ingestion_continues() {
    let env = Env::new();
    env.put("escaneado.pdf", &pdf_bytes(&["", ""]));
    env.put("roto.pdf", b"%PDF-1.4\nesto no es un pdf\n");
    env.put("bueno.pdf", &apuntes());
    env.put("notas.txt", b"texto plano sobre primitivas\n");
    env.ok(&["vault", "create", "mat1"]);

    let out = env.run(&["ingest", "mat1", env.src()]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let scanned = format!("error: {}: no extractable text in 2 page(s)", canon(&env, "escaneado.pdf").display());
    assert!(stderr.contains(&scanned), "{stderr}");
    let broken = format!("error: {}: ", canon(&env, "roto.pdf").display());
    assert!(stderr.contains(&broken), "{stderr}");
    assert!(stdout.contains("2 added, 0 updated, 0 unchanged, 0 excluded, 2 errors"), "{stdout}");

    assert_eq!(citations(&env.ok(&["search", "mat1", "partes"])).len(), 1);
    assert_eq!(citations(&env.ok(&["search", "mat1", "primitivas"])).len(), 1);
}

#[test]
fn missing_extractor_reports_path_and_cause() {
    let env = Env::new();
    env.put("a.pdf", &apuntes());
    env.put("notas.txt", b"primitivas\n");
    env.ok(&["vault", "create", "mat1"]);
    let out = env
        .cmd(&["ingest", "mat1", env.src()])
        .env("KORTEX_PDFTOTEXT", "/nonexistent/kortex-test-pdftotext")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    let expected = format!(
        "error: {}: PDF extractor `/nonexistent/kortex-test-pdftotext` not found",
        canon(&env, "a.pdf").display()
    );
    assert!(stderr.contains(&expected), "{stderr}");
    assert_eq!(citations(&env.ok(&["search", "mat1", "primitivas"])).len(), 1);
}

#[test]
fn pdf_ingestion_leaves_sources_untouched_and_respects_exclusions() {
    let env = Env::new();
    env.put("a.pdf", &apuntes());
    env.put("secrets/clave.pdf", &pdf_bytes(&["integral secreta"]));
    env.put("borradores/b.pdf", &pdf_bytes(&["integral en borrador"]));
    let snapshot = || -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
        ["a.pdf", "secrets/clave.pdf", "borradores/b.pdf"]
            .iter()
            .map(|r| {
                let p = env.src.path().join(r);
                (p.clone(), (fs::read(&p).unwrap(), fs::metadata(&p).unwrap().modified().unwrap()))
            })
            .collect()
    };
    let before = snapshot();
    env.ok(&["vault", "create", "mat1"]);
    env.ok(&["ingest", "mat1", env.src(), "--exclude", "borradores"]);
    assert_eq!(snapshot(), before);
    assert_eq!(fs::read_dir(env.src.path()).unwrap().count(), 3, "nothing created in source tree");
    // Only the non-excluded PDF matches (its pages 1 and 3 mention "integral").
    let a = canon(&env, "a.pdf");
    let mut cites = citations(&env.ok(&["search", "mat1", "integral"]));
    cites.sort_by_key(|c| match c {
        Cite::Page(_, p) => *p,
        Cite::Lines(..) => 0,
    });
    assert_eq!(cites, vec![Cite::Page(a.clone(), 1), Cite::Page(a, 3)]);
}

#[test]
fn pdf_excerpt_is_bounded() {
    let env = Env::new();
    // Long tokens (60 chars) on short lines that fit the page: a 48-token
    // FTS5 snippet would span ~1200 chars without the cap.
    let mut lines: Vec<String> = (0..20).map(|_| "alfa".repeat(15)).collect();
    lines.insert(10, "palabraclave".into());
    env.put("largo.pdf", &pdf_bytes(&[&lines.join("\n")]));
    env.ok(&["vault", "create", "mat1"]);
    env.ok(&["ingest", "mat1", env.src()]);
    let out = env.ok(&["search", "mat1", "palabraclave"]);
    let excerpt: String = out
        .lines()
        .skip(1)
        .take_while(|l| !l.is_empty())
        .map(|l| l.strip_prefix("    ").unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(excerpt.chars().count() <= kortex::store::MAX_EXCERPT_CHARS, "{out}");
    assert!(excerpt.contains("palabraclave"), "{out}");
}

/// Frozen copy of the schema shipped in the first slice (user_version = 1).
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

const V1_MD: &[u8] = b"# Derivadas\n\nla regla de la cadena\nderiva funciones compuestas\n";

/// Write vault `name` as the first slice left it: schema v1, WAL journal
/// (as `kortex vault create` set it), with `notas.md` indexed.
fn make_v1_vault(env: &Env, name: &str) -> PathBuf {
    let md_path = canon(env, "notas.md");
    let db = env.data.path().join("vaults").join(name).join("kortex.db");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    conn.execute_batch(V1_SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO sources (id, path, sha256, size_bytes, ingested_at) VALUES (1, ?1, ?2, ?3, 0)",
        rusqlite::params![
            md_path.to_str().unwrap(),
            kortex::ingest::sha256_hex(V1_MD),
            V1_MD.len() as i64
        ],
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO chunks (source_id, ordinal, start_line, end_line, text)
         VALUES (1, 0, 1, 1, '# Derivadas'),
                (1, 1, 3, 4, 'la regla de la cadena\nderiva funciones compuestas');
         PRAGMA user_version = 1;",
    )
    .unwrap();
    db
}

#[test]
fn first_slice_vault_opens_and_searches_without_reingest() {
    let env = Env::new();
    env.put("notas.md", V1_MD);
    let md_path = canon(&env, "notas.md");
    let db = make_v1_vault(&env, "viejo");

    // Search works directly, citing lines as before.
    assert_eq!(
        citations(&env.ok(&["search", "viejo", "regla", "cadena"])),
        vec![Cite::Lines(md_path.clone(), 3, 4)]
    );
    // The existing source is recognised as unchanged; a new PDF is added.
    env.put("a.pdf", &apuntes());
    let out = env.ok(&["ingest", "viejo", env.src()]);
    assert!(out.contains("1 added, 0 updated, 1 unchanged"), "{out}");
    assert_eq!(
        citations(&env.ok(&["search", "viejo", "partes"])),
        vec![Cite::Page(canon(&env, "a.pdf"), 3)]
    );
    let conn = rusqlite::Connection::open(&db).unwrap();
    let v: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(v, 4);
}

/// Regression: 12 processes opening a v1 vault at once used to race on the
/// migration and fail with `duplicate column name: page`.
#[test]
fn concurrent_first_open_of_v1_vault_migrates_once() {
    let env = Env::new();
    env.put("notas.md", V1_MD);
    let md_path = canon(&env, "notas.md");
    for round in 0..5 {
        let name = format!("viejo{round}");
        let db = make_v1_vault(&env, &name);
        let children: Vec<_> = (0..12)
            .map(|_| {
                env.cmd(&["search", &name, "regla", "cadena"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for child in children {
            let out = child.wait_with_output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "round {round}: {stderr}");
            assert_eq!(
                citations(&String::from_utf8_lossy(&out.stdout)),
                vec![Cite::Lines(md_path.clone(), 3, 4)],
                "round {round}"
            );
        }
        let conn = rusqlite::Connection::open(&db).unwrap();
        let v: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        let page_cols: i64 = conn
            .query_row("SELECT count(*) FROM pragma_table_info('chunks') WHERE name = 'page'", [], |r| r.get(0))
            .unwrap();
        let rows: (i64, i64) = conn
            .query_row(
                "SELECT (SELECT count(*) FROM sources), (SELECT count(*) FROM chunks WHERE page IS NULL)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((v, page_cols, rows), (4, 1, (1, 2)), "round {round}");
    }
}

/// Regression: the PDF used to be hashed from one read and extracted by
/// `pdftotext` from a second open of the path. A wrapper extractor swaps the
/// source file after Kortex hashed it and before Poppler runs; the index must
/// still describe the hashed bytes.
#[cfg(unix)]
#[test]
fn pdf_text_comes_from_the_hashed_bytes_even_if_source_changes() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let original = pdf_bytes(&["Ejercicio 4: cambio de variable"]);
    let replacement = pdf_bytes(&["texto de otro archivo reemplazado"]);
    env.put("guia.pdf", &original);
    let guia = canon(&env, "guia.pdf");

    let tools = TempDir::new().unwrap();
    let swap = tools.path().join("replacement.pdf");
    fs::write(&swap, &replacement).unwrap();
    let wrapper = tools.path().join("pdftotext-swap");
    fs::write(
        &wrapper,
        "#!/bin/sh\ncp \"$KORTEX_TEST_SWAP_FROM\" \"$KORTEX_TEST_SWAP_TO\" || exit 99\nexec pdftotext \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    env.ok(&["vault", "create", "mat1"]);
    // Retry only on ETXTBSY, a known race when executing a freshly written
    // script while other test threads fork; nothing was ingested in that case.
    let out = (0..5)
        .map(|_| {
            env.cmd(&["ingest", "mat1", env.src()])
                .env("KORTEX_PDFTOTEXT", &wrapper)
                .env("KORTEX_TEST_SWAP_FROM", &swap)
                .env("KORTEX_TEST_SWAP_TO", &guia)
                .output()
                .unwrap()
        })
        .find(|o| !String::from_utf8_lossy(&o.stderr).contains("Text file busy"))
        .expect("wrapper kept failing with ETXTBSY");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 added"));

    // The source really did change mid-ingest…
    assert_eq!(fs::read(&guia).unwrap(), replacement);
    // …yet hash and text both describe the bytes Kortex read.
    let db = env.data.path().join("vaults/mat1/kortex.db");
    let stored: String = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row("SELECT sha256 FROM sources WHERE path = ?1", [guia.to_str().unwrap()], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, kortex::ingest::sha256_hex(&original));
    assert_eq!(
        citations(&env.ok(&["search", "mat1", "cambio", "variable"])),
        vec![Cite::Page(guia.clone(), 1)]
    );
    assert_eq!(env.ok(&["search", "mat1", "reemplazado"]).trim(), "no results");

    // The next ingest sees the new hash and indexes the replacement.
    let out = env.ok(&["ingest", "mat1", env.src()]);
    assert!(out.contains("0 added, 1 updated"), "{out}");
    assert_eq!(
        citations(&env.ok(&["search", "mat1", "reemplazado"])),
        vec![Cite::Page(guia, 1)]
    );
    assert_eq!(env.ok(&["search", "mat1", "cambio", "variable"]).trim(), "no results");
}

/// A PDF and its text both larger than pipe buffers go through stdin/stdout
/// without blocking, and the last page keeps its number.
#[test]
fn large_pdf_via_stdin_keeps_all_pages() {
    let env = Env::new();
    let body: String = (0..40).map(|i| format!("linea {i} de relleno para ocupar espacio\n")).collect();
    let mut pages: Vec<String> = (0..150).map(|_| body.clone()).collect();
    pages[149].push_str("marcador final");
    let refs: Vec<&str> = pages.iter().map(String::as_str).collect();
    let pdf = pdf_bytes(&refs);
    assert!(pdf.len() > 256 * 1024);
    env.put("grande.pdf", &pdf);
    env.ok(&["vault", "create", "mat1"]);
    env.ok(&["ingest", "mat1", env.src()]);
    assert_eq!(
        citations(&env.ok(&["search", "mat1", "marcador"])),
        vec![Cite::Page(canon(&env, "grande.pdf"), 150)]
    );
}
