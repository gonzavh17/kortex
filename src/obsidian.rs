//! Export of one generated Markdown note for a human (e.g. in Obsidian).
//!
//! The note is derived only from the vault index: the list of indexed
//! sources and, optionally, the first search hit of each "highlight" query.
//! No source is reopened or re-extracted, and nothing is summarised or
//! inferred. The output is deterministic (no timestamps), so re-exporting
//! the same state produces the same bytes.
//!
//! Files are never overwritten: see [`write_once`].

use std::fmt::Write as _;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};

use crate::store::{SearchHit, Store, MAX_QUERY_CHARS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The note did not exist and was created.
    Created,
    /// The note already had exactly this content; nothing was written.
    Unchanged,
}

#[derive(Debug)]
pub struct ExportReport {
    pub outcome: Outcome,
    pub sources: usize,
    /// Highlight queries that found nothing (reported in the note too).
    pub missing: Vec<String>,
}

pub struct QuickLink {
    pub query: String,
    pub hit: Option<SearchHit>,
}

/// Render the note for `vault` and write it to `output` without ever
/// replacing existing content.
pub fn export(store: &Store, vault: &str, output: &Path, highlights: &[String]) -> Result<ExportReport> {
    let title = note_title(output)?;
    for q in highlights {
        if q.trim().is_empty() {
            bail!("--highlight must not be empty");
        }
        if q.chars().count() > MAX_QUERY_CHARS {
            bail!("--highlight must be at most {MAX_QUERY_CHARS} characters");
        }
    }
    let sources = store.source_paths()?;
    let links = highlights
        .iter()
        .map(|q| {
            Ok(QuickLink { query: q.clone(), hit: store.search(q, 1)?.into_iter().next() })
        })
        .collect::<Result<Vec<_>>>()?;
    let text = render(&title, vault, &sources, &links);
    let outcome = write_once(output, text.as_bytes())?;
    Ok(ExportReport {
        outcome,
        sources: sources.len(),
        missing: links.iter().filter(|l| l.hit.is_none()).map(|l| l.query.clone()).collect(),
    })
}

/// Title from the note's file name: `Integrales.md` → `Integrales`.
pub fn note_title(output: &Path) -> Result<String> {
    let is_md = output
        .extension()
        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("md"));
    let stem = output.file_stem().map(|s| s.to_string_lossy().trim().to_string());
    match stem {
        Some(stem) if is_md && !stem.is_empty() => Ok(stem),
        _ => bail!("--output must be a Markdown file name such as Integrales.md (got {})", output.display()),
    }
}

pub fn render(title: &str, vault: &str, sources: &[String], links: &[QuickLink]) -> String {
    let mut s = String::new();
    // Vault names are validated to [A-Za-z0-9._-], safe inside YAML quotes.
    let _ = writeln!(s, "---\ngenerated_by: kortex\nkortex_vault: \"{vault}\"\n---\n");
    let _ = writeln!(s, "# {}\n", md_escape(title));
    // Visible labels are Spanish (the note is for a Spanish-speaking reader);
    // metadata keys and CLI messages stay as they are.
    let _ = writeln!(s, "> [!note] Generado por Kortex desde el índice del vault `{vault}`.\n");
    if !links.is_empty() {
        let _ = writeln!(s, "## Accesos rápidos\n");
        for link in links {
            let query = md_escape(&link.query);
            match &link.hit {
                Some(hit) => {
                    let locator = match hit.page {
                        Some(page) => format!("página {page}"),
                        None => format!("líneas {}-{}", hit.start_line, hit.end_line),
                    };
                    let _ = writeln!(
                        s,
                        "- **{query}**: [{}]({}), {locator}",
                        md_escape(&source_title(&hit.path)),
                        file_url(&hit.path)
                    );
                }
                None => {
                    let _ = writeln!(s, "- **{query}**: sin coincidencias en el vault `{vault}`");
                }
            }
        }
        s.push('\n');
    }
    let _ = writeln!(s, "## Fuentes ({})\n", sources.len());
    if sources.is_empty() {
        let _ = writeln!(s, "Todavía no hay fuentes indexadas en este vault.");
    }
    for path in sources {
        let _ = writeln!(s, "- [{}]({})", md_escape(&source_title(path)), file_url(path));
    }
    s
}

/// File name without extension, e.g. `Guía 1.pdf` → `Guía 1`.
fn source_title(path: &str) -> String {
    let p = Path::new(path);
    p.file_stem()
        .or(p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

/// `file://` URL for an absolute path. Every UTF-8 byte outside
/// `A-Z a-z 0-9 - . _ ~ /` is percent-encoded, so spaces, accents, `#`, `%`,
/// `?`, parentheses and brackets cannot change the URL or break the
/// Markdown link.
pub fn file_url(path: &str) -> String {
    let mut url = String::from("file://");
    if !path.starts_with('/') {
        url.push('/');
    }
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            url.push(b as char);
        } else {
            let _ = write!(url, "%{b:02X}");
        }
    }
    url
}

/// Make arbitrary text (file names, queries) inert in Markdown/Obsidian:
/// control characters become spaces; formatting and link punctuation is
/// backslash-escaped.
pub fn md_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            out.push(' ');
        } else {
            if "\\`*_[]<>#|!~$%=^&{}".contains(c) {
                out.push('\\');
            }
            out.push(c);
        }
    }
    out
}

/// Create `dest` with `content`, or confirm it already holds exactly that.
///
/// - Missing: the content goes to a hidden temporary file that this call
///   creates (random name, exclusive create) in the same directory, is
///   flushed to disk, and is published with `persist_noclobber`, an atomic
///   publish that fails if `dest` exists. A concurrent creator is never
///   overwritten and a reader never sees a partial note. Only the temporary
///   file this call created is ever removed; same-named files of other
///   processes cannot be touched.
/// - Same bytes in a regular file: nothing is written.
/// - Anything else (edited note, human note, symlink, directory, special
///   file): conflict error, existing entry untouched.
pub fn write_once(dest: &Path, content: &[u8]) -> Result<Outcome> {
    let parent = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if !parent.is_dir() {
        bail!("output directory {} does not exist", parent.display());
    }
    if let Some(outcome) = check_existing(dest, content)? {
        return outcome;
    }

    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Dropping `tmp` (on any early return) deletes only the file it created.
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .suffix(".kortex.tmp")
        .tempfile_in(parent)
        .with_context(|| format!("creating temporary file in {}", parent.display()))?;
    tmp.write_all(content)
        .and_then(|()| tmp.as_file().sync_all())
        .with_context(|| format!("writing temporary file in {}", parent.display()))?;
    match tmp.persist_noclobber(dest) {
        Ok(_) => Ok(Outcome::Created),
        // `e.file` (our temporary) is dropped, and thereby removed, here.
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {
            // Someone created it between our check and our publish.
            check_existing(dest, content)?.unwrap_or_else(|| Err(conflict(dest)))
        }
        Err(e) => Err(e.error).with_context(|| format!("creating {}", dest.display())),
    }
}

/// `None` if `dest` does not exist; otherwise the final outcome. Only a
/// regular file is read; symlinks (even to identical content), directories
/// and special files (FIFOs, sockets, devices) are conflicts and are
/// neither followed nor opened.
pub(crate) fn check_existing(dest: &Path, content: &[u8]) -> Result<Option<Result<Outcome>>> {
    let meta = match fs::symlink_metadata(dest) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("checking {}", dest.display())),
        Ok(meta) => meta,
    };
    if !meta.file_type().is_file() {
        return Ok(Some(Err(anyhow!(
            "{} already exists and is not a regular file (symlink, directory or special file); \
             Kortex never overwrites or follows it, so it was left untouched",
            dest.display()
        ))));
    }
    Ok(Some(match fs::read(dest) {
        Ok(bytes) if bytes == content => Ok(Outcome::Unchanged),
        _ => Err(conflict(dest)),
    }))
}

fn conflict(dest: &Path) -> anyhow::Error {
    anyhow!(
        "{} already exists with different content; Kortex never overwrites existing files, \
         so it was left untouched. Keep it, or export to a new file name",
        dest.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_url_percent_encodes_unsafe_bytes() {
        assert_eq!(
            file_url("/home/u/guías/06 03 #1 100% (final) [a]?.pdf"),
            "file:///home/u/gu%C3%ADas/06%2003%20%231%20100%25%20%28final%29%20%5Ba%5D%3F.pdf"
        );
        assert_eq!(file_url("/a-b_c.d~e/f"), "file:///a-b_c.d~e/f");
    }

    #[test]
    fn md_escape_neutralises_markup() {
        assert_eq!(md_escape("notas [repaso] *x*"), "notas \\[repaso\\] \\*x\\*");
        assert_eq!(md_escape("a\nb\tc"), "a b c");
        assert_eq!(md_escape("integración por partes"), "integración por partes");
    }

    #[test]
    fn note_title_from_file_name() {
        assert_eq!(note_title(Path::new("/v/Integrales.md")).unwrap(), "Integrales");
        assert_eq!(note_title(Path::new("Guía 2.MD")).unwrap(), "Guía 2");
        assert!(note_title(Path::new("/v/notas.txt")).is_err());
        assert!(note_title(Path::new("/v/.md")).is_err());
    }

    #[test]
    fn write_once_creates_then_verifies_then_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("N.md");
        assert_eq!(write_once(&dest, b"uno").unwrap(), Outcome::Created);
        assert_eq!(write_once(&dest, b"uno").unwrap(), Outcome::Unchanged);
        assert!(write_once(&dest, b"dos").is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"uno");
        // No temporary files left behind.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(write_once(&dir.path().join("falta/N.md"), b"x").is_err());
    }

    #[test]
    fn foreign_temp_like_files_are_never_removed() {
        let dir = tempfile::tempdir().unwrap();
        // Files another process could own, named like our temporaries.
        let foreign = [".N.md.abc123.kortex.tmp", ".N.md.kortex-1-1.tmp"];
        for f in foreign {
            fs::write(dir.path().join(f), b"ajeno").unwrap();
        }
        let dest = dir.path().join("N.md");
        assert_eq!(write_once(&dest, b"uno").unwrap(), Outcome::Created);
        assert!(write_once(&dest, b"dos").is_err());
        for f in foreign {
            assert_eq!(fs::read(dir.path().join(f)).unwrap(), b"ajeno", "{f}");
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    /// Non-regular destinations are conflicts and are never followed or
    /// read, even when a symlink points at byte-identical content.
    #[cfg(unix)]
    #[test]
    fn non_regular_destinations_are_conflicts_without_following() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.md");
        fs::write(&target, b"uno").unwrap();
        let cases = [
            ("link.md", symlink(&target, dir.path().join("link.md"))),
            ("dangling.md", symlink(dir.path().join("missing.md"), dir.path().join("dangling.md"))),
            ("dir.md", fs::create_dir(dir.path().join("dir.md"))),
        ];
        for (name, made) in cases {
            made.unwrap();
            let err = write_once(&dir.path().join(name), b"uno").unwrap_err().to_string();
            assert!(err.contains("is not a regular file"), "{name}: {err}");
        }
        // A FIFO would block a plain read; it must be rejected without opening.
        let fifo = dir.path().join("fifo.md");
        let status = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success());
        let err = write_once(&fifo, b"uno").unwrap_err().to_string();
        assert!(err.contains("is not a regular file"), "{err}");

        // Everything is as it was: links still links, target untouched.
        assert!(fs::symlink_metadata(dir.path().join("link.md")).unwrap().file_type().is_symlink());
        assert!(fs::symlink_metadata(dir.path().join("dangling.md")).unwrap().file_type().is_symlink());
        assert!(!dir.path().join("missing.md").exists());
        assert_eq!(fs::read(&target).unwrap(), b"uno");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 5);
    }
}
