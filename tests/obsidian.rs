//! `kortex obsidian export` end to end: the vault is prepared with the CLI,
//! the note is written into a temporary "Obsidian vault" that also holds a
//! `.obsidian` folder and a human note. Requires `pdftotext` (PDF fixture).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

use tempfile::TempDir;

mod common;
use common::pdf_bytes;

const PDF_REL: &str = "guías/06 03 integral #1 100% (final).pdf";
const MD_REL: &str = "notas [repaso].md";
const PDF_TITLE: &str = r"06 03 integral \#1 100\% (final)";
const MD_TITLE: &str = r"notas \[repaso\]";

struct Env {
    data: TempDir,
    src: TempDir,
    obs: TempDir,
}

impl Env {
    fn new() -> Self {
        let env = Env {
            data: TempDir::new().unwrap(),
            src: TempDir::new().unwrap(),
            obs: TempDir::new().unwrap(),
        };
        put(
            env.src.path(),
            PDF_REL,
            &pdf_bytes(&["Integral indefinida", "", "Ejercicio 5: integración por partes"]),
        );
        put(env.src.path(), MD_REL, b"# Repaso\nuno\n## Cadena\nla regla de la cadena\nfin\n");
        put(env.obs.path(), ".obsidian/app.json", b"{\"theme\":\"dark\"}\n");
        put(env.obs.path(), "Mis notas.md", b"Notas humanas: no tocar.\n");
        env.ok(&["vault", "create", "mat1"]);
        env.ok(&["ingest", "mat1", env.src.path().to_str().unwrap()]);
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

    fn export_cmd(&self, output: &Path, highlights: &[&str]) -> Command {
        let mut c = self.cmd(&["obsidian", "export", "mat1", "--output"]);
        c.arg(output);
        for h in highlights {
            c.arg("--highlight").arg(h);
        }
        c
    }

    fn export(&self, output: &Path, highlights: &[&str]) -> Output {
        self.export_cmd(output, highlights).output().unwrap()
    }

    fn root(&self) -> String {
        let root = self.src.path().canonicalize().unwrap().to_str().unwrap().to_owned();
        // Keeps the expected URLs below literal: the temp prefix needs no encoding.
        assert!(root.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~/".contains(&b)), "{root}");
        root
    }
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

/// Every file under `root` with its bytes and mtime.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let m = fs::metadata(&p).unwrap().modified().unwrap();
                out.insert(p.clone(), (fs::read(&p).unwrap(), m));
            }
        }
    }
    out
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> =
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    v.sort();
    v
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

#[test]
fn export_lists_sources_with_encoded_links_and_visible_locators() {
    let env = Env::new();
    let src_before = snapshot(env.src.path());
    let obs_before = snapshot(env.obs.path());
    let note = env.obs.path().join("Integrales.md");

    let out = env.export(&note, &["integración por partes", "regla cadena", "inexistente"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("created"), "{}", stdout(&out));
    assert!(stdout(&out).contains("(2 sources, 3 quick links)"), "{}", stdout(&out));
    assert!(stdout(&out).contains("quick link \"inexistente\": no result in vault \"mat1\""));

    let text = fs::read_to_string(&note).unwrap();
    let root = env.root();
    let pdf_url = format!("file://{root}/gu%C3%ADas/06%2003%20integral%20%231%20100%25%20%28final%29.pdf");
    let md_url = format!("file://{root}/notas%20%5Brepaso%5D.md");

    // Identified as generated, titled after the file name.
    assert!(
        text.starts_with(
            "---\ngenerated_by: kortex\nkortex_vault: \"mat1\"\n---\n\n# Integrales\n\n\
             > [!note] Generado por Kortex desde el índice del vault `mat1`.\n\n## Accesos rápidos\n\n"
        ),
        "{text}"
    );
    // Quick links: first hit, explicit page / line range, honest miss.
    assert!(text.contains(&format!("- **integración por partes**: [{PDF_TITLE}]({pdf_url}), página 3\n")), "{text}");
    assert!(text.contains(&format!("- **regla cadena**: [{MD_TITLE}]({md_url}), líneas 3-5\n")), "{text}");
    assert!(text.contains("- **inexistente**: sin coincidencias en el vault `mat1`\n"), "{text}");
    // Stable source list, sorted by path.
    assert!(
        text.ends_with(&format!("## Fuentes (2)\n\n- [{PDF_TITLE}]({pdf_url})\n- [{MD_TITLE}]({md_url})\n")),
        "{text}"
    );
    // The links decode back to the exact original paths.
    for (url, rel) in [(&pdf_url, PDF_REL), (&md_url, MD_REL)] {
        let original = env.src.path().join(rel).canonicalize().unwrap();
        assert_eq!(percent_decode(url.strip_prefix("file://").unwrap()), original.to_str().unwrap());
    }

    // Sources, .obsidian and human notes untouched; only the note was added.
    assert_eq!(snapshot(env.src.path()), src_before);
    let mut obs_after = snapshot(env.obs.path());
    obs_after.remove(&note);
    assert_eq!(obs_after, obs_before);
    assert_eq!(names(env.obs.path()), [".obsidian", "Integrales.md", "Mis notas.md"]);
}

#[test]
fn reexport_is_reproducible_and_writes_nothing() {
    let env = Env::new();
    let note = env.obs.path().join("Integrales.md");
    let highlights = ["integración por partes", "regla cadena"];
    assert!(env.export(&note, &highlights).status.success());
    let bytes = fs::read(&note).unwrap();
    let mtime = fs::metadata(&note).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));

    let out = env.export(&note, &highlights);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("unchanged"), "{}", stdout(&out));
    assert_eq!(fs::read(&note).unwrap(), bytes);
    assert_eq!(fs::metadata(&note).unwrap().modified().unwrap(), mtime, "file was rewritten");

    // Same state, fresh location: byte-identical output, also via KORTEX_DATA_DIR.
    let other = TempDir::new().unwrap();
    let copy = other.path().join("Integrales.md");
    let out = Command::new(env!("CARGO_BIN_EXE_kortex"))
        .env("KORTEX_DATA_DIR", env.data.path())
        .args(["obsidian", "export", "mat1", "--output"])
        .arg(&copy)
        .args(["--highlight", highlights[0], "--highlight", highlights[1]])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fs::read(&copy).unwrap(), bytes);
}

#[test]
fn existing_different_content_is_never_overwritten() {
    let env = Env::new();
    let note = env.obs.path().join("Integrales.md");
    assert!(env.export(&note, &["regla cadena"]).status.success());

    // The person edited the generated note in Obsidian.
    let mut edited = fs::read(&note).unwrap();
    edited.extend_from_slice(b"\nMi comentario sobre la regla de la cadena.\n");
    fs::write(&note, &edited).unwrap();
    for highlights in [&["regla cadena"][..], &[][..], &["integración por partes"][..]] {
        let out = env.export(&note, highlights);
        assert!(!out.status.success(), "{highlights:?} overwrote an edited note");
        assert!(stderr(&out).contains("already exists with different content"), "{}", stderr(&out));
        assert_eq!(fs::read(&note).unwrap(), edited);
    }

    // A human note at the destination is just as protected.
    let human = env.obs.path().join("Mis notas.md");
    let out = env.export(&human, &[]);
    assert!(!out.status.success());
    assert_eq!(fs::read(&human).unwrap(), b"Notas humanas: no tocar.\n");

    // No temporary files left anywhere.
    assert_eq!(names(env.obs.path()), [".obsidian", "Integrales.md", "Mis notas.md"]);
}

/// A symlink at the destination is a conflict even if it points at a file
/// with exactly the generated bytes; neither the link nor its target change.
#[cfg(unix)]
#[test]
fn symlink_destination_is_a_conflict_and_is_not_followed() {
    let env = Env::new();
    let real = env.obs.path().join("Integrales.md");
    assert!(env.export(&real, &["regla cadena"]).status.success());
    let bytes = fs::read(&real).unwrap();
    let mtime = fs::metadata(&real).unwrap().modified().unwrap();

    let other = TempDir::new().unwrap();
    let link = other.path().join("Integrales.md");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let out = env.export(&link, &["regla cadena"]);
    assert!(!out.status.success(), "symlink accepted as an unchanged note");
    assert!(stderr(&out).contains("is not a regular file"), "{}", stderr(&out));
    assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(fs::read(&real).unwrap(), bytes);
    assert_eq!(fs::metadata(&real).unwrap().modified().unwrap(), mtime);
    assert_eq!(names(other.path()), ["Integrales.md"]);
}

#[test]
fn concurrent_exports_never_clobber_or_leave_partial_notes() {
    let env = Env::new();
    for round in 0..3 {
        let file = format!("Carrera{round}.md");
        let dest = env.obs.path().join(&file);
        let a = ["integración por partes"];
        let b = ["regla cadena"];
        // Reference renderings of both variants, in separate directories.
        let refs = TempDir::new().unwrap();
        let mut expected = Vec::new();
        for (i, h) in [&a, &b].iter().enumerate() {
            let p = refs.path().join(i.to_string()).join(&file);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            assert!(env.export(&p, &h[..]).status.success());
            expected.push(fs::read(&p).unwrap());
        }
        assert_ne!(expected[0], expected[1]);

        let children: Vec<_> = (0..8)
            .map(|i| {
                let h: &[&str] = if i % 2 == 0 { &a } else { &b };
                let child = env
                    .export_cmd(&dest, h)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                (i % 2, child)
            })
            .collect();
        let results: Vec<(usize, Output)> =
            children.into_iter().map(|(v, c)| (v, c.wait_with_output().unwrap())).collect();

        let final_bytes = fs::read(&dest).unwrap();
        let winner = expected.iter().position(|e| *e == final_bytes).expect("partial or mixed note");
        for (variant, out) in &results {
            if *variant == winner {
                assert!(out.status.success(), "round {round}: {}", stderr(out));
            } else {
                assert!(!out.status.success(), "round {round}: loser reported success");
                assert!(stderr(out).contains("already exists with different content"), "{}", stderr(out));
            }
        }
        assert!(!names(env.obs.path()).iter().any(|n| n.ends_with(".tmp")), "temp file left");
    }
}

#[test]
fn invalid_requests_fail_without_writing() {
    let env = Env::new();
    let before = snapshot(env.obs.path());
    let cases: [(PathBuf, Vec<&str>, &str, &str); 4] = [
        (env.obs.path().join("notas.txt"), vec![], "mat1", "must be a Markdown file name"),
        (env.obs.path().join("falta/Integrales.md"), vec![], "mat1", "does not exist"),
        (env.obs.path().join("Integrales.md"), vec!["   "], "mat1", "--highlight must not be empty"),
        (env.obs.path().join("Integrales.md"), vec![], "nope", "vault \"nope\" not found"),
    ];
    for (output, highlights, vault, needle) in cases {
        let mut c = env.cmd(&["obsidian", "export", vault, "--output"]);
        c.arg(&output);
        for h in &highlights {
            c.arg("--highlight").arg(h);
        }
        let out = c.output().unwrap();
        assert!(!out.status.success(), "{output:?}");
        assert!(stderr(&out).contains(needle), "{needle}: {}", stderr(&out));
    }
    assert_eq!(snapshot(env.obs.path()), before);
    assert!(!env.obs.path().join("falta").exists());
}
