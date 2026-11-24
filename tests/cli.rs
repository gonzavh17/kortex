//! End-to-end tests: every `kortex` invocation is a separate OS process, so
//! these also verify that state persists across processes.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;

use tempfile::TempDir;

struct Env {
    data: TempDir,
    src: TempDir,
}

impl Env {
    fn new() -> Self {
        let env = Env { data: TempDir::new().unwrap(), src: TempDir::new().unwrap() };
        let s = env.src.path();
        write(s, "intro.md", "# Introducción\n\nKortex indexa apuntes locales.\n\n## Derivadas\n\nLa regla de la cadena relaciona derivadas compuestas.\n");
        write(s, "sub/notes.txt", "primera línea\nel teorema fundamental del cálculo\nconecta integrales y derivadas\n");
        write(s, "sub/ignored.rs", "fn derivadas() {}\n");
        write(s, ".hidden/secret.md", "derivadas ocultas\n");
        write(s, "node_modules/pkg/readme.md", "derivadas en dependencias\n");
        write(s, "api_credentials.txt", "derivadas credenciales\n");
        write(s, "drafts/draft.md", "derivadas en borrador\n");
        env
    }

    fn kortex(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kortex"))
            .arg("--data-dir")
            .arg(self.data.path())
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.kortex(args);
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

    fn setup(&self) {
        self.ok(&["vault", "create", "mat1"]);
        self.ok(&["ingest", "mat1", self.src(), "--exclude", "drafts"]);
    }
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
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

fn snapshot(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
    walk(root)
        .into_iter()
        .map(|p| {
            let meta = fs::metadata(&p).unwrap();
            (p.clone(), (fs::read(&p).unwrap(), meta.modified().unwrap()))
        })
        .collect()
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() { out.extend(walk(&p)) } else { out.push(p) }
    }
    out
}

#[test]
fn search_from_another_process_returns_verifiable_citation() {
    let env = Env::new();
    env.setup();

    let out = env.ok(&["search", "mat1", "teorema", "fundamental"]);
    let cites = citations(&out);
    assert_eq!(cites.len(), 1, "{out}");
    let (path, start, end) = &cites[0];
    assert!(path.ends_with("sub/notes.txt"));
    assert!(path.is_absolute());
    // The cited line range in the original file contains the match.
    let original = fs::read_to_string(path).unwrap();
    let cited: Vec<&str> = original.lines().skip(start - 1).take(end - start + 1).collect();
    assert!(cited.join("\n").contains("teorema fundamental"), "{cited:?}");
    assert!(out.contains("teorema fundamental"));
}

#[test]
fn markdown_citation_points_to_section_lines() {
    let env = Env::new();
    env.setup();
    let cites = citations(&env.ok(&["search", "mat1", "regla", "cadena"]));
    assert_eq!(cites.len(), 1);
    assert!(cites[0].0.ends_with("intro.md"));
    assert_eq!((cites[0].1, cites[0].2), (5, 7));
}

#[test]
fn default_and_explicit_exclusions_are_applied() {
    let env = Env::new();
    env.setup();
    let out = env.ok(&["search", "mat1", "derivadas"]);
    let paths: Vec<_> = citations(&out).into_iter().map(|c| c.0).collect();
    assert_eq!(paths.len(), 2, "{out}");
    for p in &paths {
        let s = p.to_string_lossy();
        assert!(s.ends_with("intro.md") || s.ends_with("notes.txt"), "{s}");
    }
}

#[test]
fn reingest_unchanged_is_idempotent() {
    let env = Env::new();
    env.setup();
    let before = env.ok(&["search", "mat1", "derivadas"]);
    let out = env.ok(&["ingest", "mat1", env.src(), "--exclude", "drafts"]);
    assert!(out.contains("0 added, 0 updated, 2 unchanged"), "{out}");
    assert!(out.contains("vault now has 2 sources"), "{out}");
    assert_eq!(env.ok(&["search", "mat1", "derivadas"]), before);
}

#[test]
fn edited_file_replaces_old_text() {
    let env = Env::new();
    env.setup();
    assert_eq!(citations(&env.ok(&["search", "mat1", "teorema"])).len(), 1);

    write(env.src.path(), "sub/notes.txt", "primera línea\nla serie de Taylor aproxima funciones\n");
    let out = env.ok(&["ingest", "mat1", env.src(), "--exclude", "drafts"]);
    assert!(out.contains("0 added, 1 updated, 1 unchanged"), "{out}");

    assert_eq!(env.ok(&["search", "mat1", "teorema"]).trim(), "no results");
    let cites = citations(&env.ok(&["search", "mat1", "Taylor"]));
    assert_eq!(cites.len(), 1);
    assert_eq!((cites[0].1, cites[0].2), (1, 2));
}

#[test]
fn ingestion_does_not_modify_sources() {
    let env = Env::new();
    let before = snapshot(env.src.path());
    env.setup();
    env.ok(&["ingest", "mat1", env.src()]);
    assert_eq!(snapshot(env.src.path()), before);
    // Nothing was created inside the source tree either (checked by key set above).
}

#[test]
fn search_respects_limit() {
    let env = Env::new();
    for i in 0..15 {
        write(env.src.path(), &format!("many/n{i:02}.md"), &format!("nota {i} sobre matrices\n"));
    }
    env.setup();
    assert_eq!(citations(&env.ok(&["search", "mat1", "matrices"])).len(), 10, "default limit");
    assert_eq!(citations(&env.ok(&["search", "mat1", "matrices", "--limit", "3"])).len(), 3);
    assert_eq!(citations(&env.ok(&["search", "mat1", "-n", "50", "matrices"])).len(), 15);
    assert!(!env.kortex(&["search", "mat1", "matrices", "--limit", "0"]).status.success());
}

#[test]
fn read_errors_report_path_and_continue() {
    let env = Env::new();
    fs::write(env.src.path().join("bad.txt"), [0xff, 0xfe, 0x00, 0x80]).unwrap();
    env.ok(&["vault", "create", "mat1"]);
    let out = env.kortex(&["ingest", "mat1", env.src()]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("bad.txt") && stderr.contains("UTF-8"), "{stderr}");
    // Other files were still ingested.
    assert_eq!(citations(&env.ok(&["search", "mat1", "teorema"])).len(), 1);
}

#[test]
fn exclude_root_skips_whole_tree() {
    let env = Env::new();
    env.ok(&["vault", "create", "mat1"]);
    let abs_with_dot = format!("{}/.", env.src());
    let parent = env.src.path().parent().unwrap().to_str().unwrap().to_owned();
    for exclude in [".", env.src(), abs_with_dot.as_str(), parent.as_str()] {
        let out = env.ok(&["ingest", "mat1", env.src(), "--exclude", exclude]);
        assert!(out.contains("0 added, 0 updated, 0 unchanged, 1 excluded"), "{exclude}: {out}");
        assert!(out.contains("vault now has 0 sources"), "{exclude}: {out}");
    }
    assert_eq!(env.ok(&["search", "mat1", "derivadas"]).trim(), "no results");
}

#[test]
fn sensitive_directory_names_are_excluded() {
    let env = Env::new();
    write(env.src.path(), "secrets/notes.md", "zafiro clave del servidor\n");
    write(env.src.path(), "Passwords/lista.txt", "zafiro contraseñas\n");
    write(env.src.path(), "cursos/My_Private_Key_Backup/k.md", "zafiro privado\n");
    write(env.src.path(), "apuntes/notes.md", "zafiro en apuntes ordinarios\n");
    env.setup();

    let out = env.ok(&["search", "mat1", "zafiro"]);
    let cites = citations(&out);
    assert_eq!(cites.len(), 1, "{out}");
    assert!(cites[0].0.ends_with("apuntes/notes.md"), "{out}");
    // Content in other ordinary folders is still retrievable.
    assert_eq!(citations(&env.ok(&["search", "mat1", "teorema"])).len(), 1);
}

#[test]
fn long_line_excerpt_is_bounded_and_keeps_match() {
    let env = Env::new();
    let line = format!(
        "{} {}palabraclave{} {}",
        "alfa".repeat(1000),
        " ".repeat(3000),
        " ".repeat(3000),
        "ñandú".repeat(1000)
    );
    write(env.src.path(), "largo.txt", &format!("inicio\n{line}\n"));
    env.setup();

    let out = env.ok(&["search", "mat1", "palabraclave"]);
    let cites = citations(&out);
    assert_eq!(cites.len(), 1, "{out}");
    assert!(cites[0].0.ends_with("largo.txt"));
    assert_eq!((cites[0].1, cites[0].2), (2, 2));
    let excerpt: Vec<&str> = out
        .lines()
        .skip_while(|l| !l.starts_with('['))
        .skip(1)
        .take_while(|l| !l.is_empty())
        .map(|l| l.strip_prefix("    ").unwrap())
        .collect();
    let excerpt = excerpt.join("\n");
    assert!(excerpt.chars().count() <= kortex::store::MAX_EXCERPT_CHARS, "{}", excerpt.len());
    assert!(excerpt.contains("palabraclave"));
}

#[test]
fn vault_lifecycle_errors() {
    let env = Env::new();
    assert!(!env.kortex(&["search", "nope", "x"]).status.success());
    env.ok(&["vault", "create", "mat1"]);
    assert!(!env.kortex(&["vault", "create", "mat1"]).status.success());
    assert!(!env.kortex(&["vault", "create", "../escape"]).status.success());
    assert!(env.data.path().join("vaults/mat1").is_dir());
}
