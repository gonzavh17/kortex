//! `kortex ingest --code`: legacy C#/Delphi sources as searchable text.
//! Every command is a separate process; fixtures are synthetic.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

mod common;
use common::facturacion_pas;

const PROGRAM_CS: &[u8] = b"\xEF\xBB\xBFusing System;\r\n\r\nnamespace Legacy\r\n{\r\n    public class Banco\r\n    {\r\n        public decimal CalcularIntereses(decimal monto) => monto * 0.05m;\r\n    }\r\n}\r\n";
const PROYECTO_DPR: &[u8] = b"program Proyecto;\n\nuses\n  Forms;\n\nbegin\n  IniciarProyecto;\nend.\n";

struct Env {
    data: TempDir,
    src: TempDir,
}

impl Env {
    fn new() -> Self {
        let env = Env { data: TempDir::new().unwrap(), src: TempDir::new().unwrap() };
        let s = env.src.path();
        put(s, "src/Program.cs", PROGRAM_CS);
        put(s, "src/App.csproj", b"<Project Sdk=\"Microsoft.NET.Sdk\">\n  <AssemblyName>BancoLegacy</AssemblyName>\n</Project>\n");
        put(s, "Legacy.sln", b"Microsoft Visual Studio Solution File, Format Version 12.00\nProject(\"App\") = \"BancoLegacy\"\nEndProject\n");
        put(s, "delphi/Proyecto.dpr", PROYECTO_DPR);
        put(s, "delphi/Facturacion.PAS", &facturacion_pas());
        put(s, "delphi/MainForm.dfm", b"object FormPrincipal: TFormPrincipal\n  Caption = 'Ventana principal'\nend\n");
        put(s, "delphi/Grupo.bpg", b"PROJECTS = Proyecto.exe\nProyecto.exe: Proyecto.dpr\n  $(DCC)\n");
        put(s, "build/SConstruct.scons", b"env = Environment()\nenv.Program('compilador_legado', ['main.c'])\n");
        put(s, "notes.txt", b"notas del sistema legado\n");
        // Build output and tooling: skipped with --code.
        put(s, "src/bin/Debug/Generado.cs", b"class CalcularIntereses {}\n");
        put(s, "src/bin/readme.txt", b"binarios compilados\n");
        put(s, "obj/Temp.cs", b"class IniciarProyecto {}\n");
        put(s, "delphi/Obj/Copia.pas", b"procedure EmitirFactura;\n");
        put(s, ".vs/Oculto.cs", b"class CalcularIntereses {}\n");
        // Explicitly excluded third-party code.
        put(s, "vendor/Externo.cs", b"class CalcularIntereses {}\n");
        env
    }

    fn kortex(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kortex"))
            .env_remove("KORTEX_DATA_DIR")
            .arg("--data-dir")
            .arg(self.data.path())
            .args(args)
            .output()
            .unwrap()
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

    fn ingest_code(&self, vault: &str) -> String {
        self.ok(&["ingest", vault, self.src(), "--code", "--exclude", "vendor"])
    }
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}

/// Parse `[n] /path:start-end` citation lines.
fn citations(out: &str) -> Vec<(PathBuf, usize, usize)> {
    out.lines()
        .filter(|l| l.starts_with('['))
        .map(|l| {
            let cite = l.split_once("] ").unwrap().1;
            let (path, range) = cite.rsplit_once(':').expect("line citation path:start-end");
            let (a, b) = range.split_once('-').unwrap();
            (PathBuf::from(path), a.parse().unwrap(), b.parse().unwrap())
        })
        .collect()
}

fn contents(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    walkdir(root)
}

fn walkdir(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walkdir(&p));
        } else {
            out.insert(p.clone(), fs::read(&p).unwrap());
        }
    }
    out
}

#[test]
fn code_flag_is_opt_in() {
    let env = Env::new();
    env.ok(&["vault", "create", "docs"]);
    let out = env.ok(&["ingest", "docs", env.src(), "--exclude", "vendor"]);
    // Only notes.txt and src/bin/readme.txt: bin/ is not special by default.
    assert!(out.contains("2 added, 0 updated, 0 unchanged, 2 excluded, 0 errors"), "{out}");
    assert!(!out.contains("Windows-1252"), "{out}");
    for q in ["CalcularIntereses", "IniciarProyecto", "EmitirFactura", "FormPrincipal"] {
        assert_eq!(env.ok(&["search", "docs", q]), "no results\n", "{q}");
    }
    let hits = citations(&env.ok(&["search", "docs", "binarios"]));
    assert_eq!(hits, [(env.path("src/bin/readme.txt"), 1, 1)]);
}

#[test]
fn csharp_and_delphi_cited_by_line() {
    let env = Env::new();
    let before = contents(env.src.path());
    env.ok(&["vault", "create", "legacy"]);
    let out = env.ingest_code("legacy");
    // 9 sources; excluded: .vs, delphi/Obj, obj, src/bin, vendor.
    assert!(out.contains("9 added, 0 updated, 0 unchanged, 5 excluded, 0 errors"), "{out}");
    assert!(out.contains("code: 1 file(s) not valid UTF-8, decoded as Windows-1252"), "{out}");

    let cases = [
        ("CalcularIntereses", "src/Program.cs", 1, 9),
        ("IniciarProyecto", "delphi/Proyecto.dpr", 1, 8),
        ("EmitirFactura", "delphi/Facturacion.PAS", 22, 26),
        ("FormPrincipal", "delphi/MainForm.dfm", 1, 3),
        ("Solution", "Legacy.sln", 1, 3),
        ("AssemblyName", "src/App.csproj", 1, 3),
        ("DCC", "delphi/Grupo.bpg", 1, 3),
        ("compilador_legado", "build/SConstruct.scons", 1, 2),
    ];
    // Exactly one hit each: the copies under bin/, obj/, Obj/, .vs/ and
    // vendor/ (same identifiers) were never indexed.
    for (q, rel, a, b) in cases {
        let out = env.ok(&["search", "legacy", q]);
        assert_eq!(citations(&out), [(env.path(rel), a, b)], "{q}: {out}");
    }

    // The cited lines of the original file hold the match (CRLF, BOM and
    // the Windows-1252 decoding do not shift line numbers).
    let pas = String::from_utf8_lossy(&fs::read(env.path("delphi/Facturacion.PAS")).unwrap()).into_owned();
    let lines: Vec<&str> = pas.lines().collect();
    assert_eq!(lines[23], "procedure EmitirFactura;");
    let cs = String::from_utf8(PROGRAM_CS.to_vec()).unwrap();
    assert!(cs.lines().nth(6).unwrap().contains("CalcularIntereses"));

    // Text files under bin/ are skipped too with --code.
    assert_eq!(env.ok(&["search", "legacy", "binarios"]), "no results\n");

    // Read-only, and the stored hash is the hash of the original bytes.
    assert_eq!(contents(env.src.path()), before);
    let store = kortex::vault::open(env.data.path(), "legacy").unwrap();
    for rel in ["delphi/Facturacion.PAS", "src/Program.cs"] {
        let p = env.path(rel);
        let raw = fs::read(&p).unwrap();
        assert_eq!(
            store.source_hash(p.to_str().unwrap()).unwrap().as_deref(),
            Some(kortex::ingest::sha256_hex(&raw).as_str()),
            "{rel}"
        );
    }
}

#[test]
fn windows_1252_code_keeps_accents() {
    let env = Env::new();
    env.ok(&["vault", "create", "legacy"]);
    env.ingest_code("legacy");
    let pas = env.path("delphi/Facturacion.PAS");
    // With and without accents (FTS folds diacritics).
    for q in ["facturación", "facturacion", "Cálculo", "descripcion"] {
        let out = env.ok(&["search", "legacy", q]);
        assert_eq!(citations(&out), [(pas.clone(), 22, 26)], "{q}: {out}");
        assert!(out.contains("{ Cálculo de facturación y descripción }"), "{out}");
        assert!(out.contains("{ Importe en € }"), "{out}");
        assert!(!out.contains('\u{FFFD}'), "{out}");
    }
}

#[test]
fn rerun_is_idempotent_and_edit_replaces() {
    let env = Env::new();
    env.ok(&["vault", "create", "legacy"]);
    env.ingest_code("legacy");
    let first: Vec<String> =
        ["CalcularIntereses", "EmitirFactura"].iter().map(|q| env.ok(&["search", "legacy", q])).collect();

    let out = env.ingest_code("legacy");
    assert!(out.contains("0 added, 0 updated, 9 unchanged, 5 excluded, 0 errors (0 chunks written; vault now has 9 sources"), "{out}");
    assert!(!out.contains("Windows-1252"), "unchanged files are not decoded again: {out}");
    let again: Vec<String> =
        ["CalcularIntereses", "EmitirFactura"].iter().map(|q| env.ok(&["search", "legacy", q])).collect();
    assert_eq!(first, again);

    // Edit one source: its previous version disappears, nothing duplicates.
    put(env.src.path(), "delphi/Proyecto.dpr", b"program Proyecto;\n\nbegin\n  ArrancarSistema;\nend.\n");
    let out = env.ingest_code("legacy");
    assert!(out.contains("0 added, 1 updated, 8 unchanged, 5 excluded, 0 errors"), "{out}");
    assert!(out.contains("vault now has 9 sources"), "{out}");
    assert_eq!(env.ok(&["search", "legacy", "IniciarProyecto"]), "no results\n");
    let dpr = env.path("delphi/Proyecto.dpr");
    assert_eq!(citations(&env.ok(&["search", "legacy", "ArrancarSistema"])), [(dpr, 1, 5)]);
    assert_eq!(env.ok(&["search", "legacy", "EmitirFactura"]), first[1]);
}

#[test]
fn binary_and_invalid_code_are_reported() {
    let env = Env { data: TempDir::new().unwrap(), src: TempDir::new().unwrap() };
    let s = env.src.path();
    put(s, "Binario.dfm", b"TPF0\x0dTFormPrincipal\x0cFormPrincipal\x00\x00");
    put(s, "Nul.cs", b"class Roto {}\0\0");
    put(s, "Utf16.cs", b"\xFF\xFEc\0l\0a\0s\0s\0");
    put(s, "BomRoto.pas", b"\xEF\xBB\xBFunit Roto; { a\xF1o }\n");
    put(s, "bad.txt", b"caf\xe9 en texto\n");
    put(s, "Bueno.pas", b"unit Bueno;\n");
    env.ok(&["vault", "create", "legacy"]);
    let out = env.kortex(&["ingest", "legacy", env.src(), "--code"]);
    assert_eq!(out.status.code(), Some(2));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stdout.contains("1 added, 0 updated, 0 unchanged, 0 excluded, 5 errors"), "{stdout}");
    for (file, msg) in [
        ("Binario.dfm", "binary DFM form (TPF0 signature)"),
        ("Nul.cs", "binary file (contains NUL bytes)"),
        ("Utf16.cs", "UTF-16 encoded file is not supported"),
        ("BomRoto.pas", "file has a UTF-8 BOM but is not valid UTF-8"),
        // .txt/.md keep strict UTF-8, with or without --code.
        ("bad.txt", "file is not valid UTF-8"),
    ] {
        let line = format!("{}: {msg}", env.path(file).display());
        assert!(stderr.contains(&line), "missing {line:?} in:\n{stderr}");
    }
    assert_eq!(citations(&env.ok(&["search", "legacy", "Bueno"])), [(env.path("Bueno.pas"), 1, 1)]);
}
