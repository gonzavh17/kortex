//! Read-only discovery and ingestion of local text, Markdown and PDF folders,
//! plus legacy source code (C#, Delphi, build files) when opted in.
//!
//! Source files are only ever opened for reading, once each; PDFs reach
//! `pdftotext` through stdin, never by path. Nothing under the ingested root
//! is created, modified or deleted.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use walkdir::{DirEntry, WalkDir};

use crate::chunk::{chunk_text, Chunk};
use crate::pdf;
use crate::store::{Change, Store};

/// Directory names never descended into (in addition to hidden entries).
pub const DEFAULT_EXCLUDED_DIRS: &[&str] = &["node_modules", "target", "__pycache__", "venv"];

/// Case-insensitive substrings that mark a file or directory name as likely
/// sensitive. A matching directory is skipped together with everything below it.
pub const SENSITIVE_NAME_PARTS: &[&str] = &["secret", "credential", "password", "private_key"];

/// Source-code and project formats added by `--code` (compared lowercase).
pub const CODE_EXTENSIONS: &[&str] = &["cs", "csproj", "sln", "pas", "dpr", "dfm", "scons", "bpg"];

/// Build-output directories skipped only with `--code` (case-insensitive).
pub const CODE_EXCLUDED_DIRS: &[&str] = &["bin", "obj"];

#[derive(Debug, Default)]
pub struct IngestOptions {
    /// Paths to skip (file or directory, including everything below it).
    /// Relative paths are resolved against the ingested root.
    pub excludes: Vec<PathBuf>,
    /// Also ingest [`CODE_EXTENSIONS`] as text and skip [`CODE_EXCLUDED_DIRS`].
    pub code: bool,
}

#[derive(Debug, Default)]
pub struct IngestReport {
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub excluded: usize,
    pub chunks_written: usize,
    /// Code files (re)indexed in this run through the Windows-1252 fallback.
    pub windows_1252: usize,
    pub errors: Vec<(PathBuf, String)>,
    /// Source keys (canonical paths, as stored) this run indexed or found
    /// unchanged, in traversal order. Excluded and failed files are absent.
    pub sources: Vec<String>,
}

pub fn ingest_dir(store: &mut Store, root: &Path, opts: &IngestOptions) -> Result<IngestReport> {
    let root = root
        .canonicalize()
        .with_context(|| format!("cannot access {}", root.display()))?;
    if !root.is_dir() {
        bail!("{} is not a directory", root.display());
    }
    let excludes: Vec<PathBuf> = opts
        .excludes
        .iter()
        .map(|p| {
            let p = if p.is_absolute() { p.clone() } else { root.join(p) };
            p.canonicalize().unwrap_or(p)
        })
        .collect();

    let mut report = IngestReport::default();
    // `--exclude .`, the root's absolute path, or any ancestor of it covers
    // the whole tree: nothing is read.
    if excludes.iter().any(|x| root.starts_with(x)) {
        report.excluded = 1;
        return Ok(report);
    }
    // Sorted traversal keeps ingestion order (and thus row ids) reproducible.
    let walker = WalkDir::new(&root).follow_links(false).sort_by_file_name();
    let mut it = walker.into_iter();
    while let Some(entry) = it.next() {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                let path = e.path().map(Path::to_path_buf).unwrap_or_else(|| root.clone());
                report.errors.push((path, e.to_string()));
                continue;
            }
        };
        if entry.depth() > 0 && is_excluded(&entry, &excludes, opts.code) {
            report.excluded += 1;
            if entry.file_type().is_dir() {
                it.skip_current_dir();
            }
            continue;
        }
        if !entry.file_type().is_file() || !is_supported(entry.path(), opts.code) {
            continue;
        }
        match ingest_file(store, entry.path()) {
            Ok((change, n, fallback)) => {
                match change {
                    Change::Added => report.added += 1,
                    Change::Updated => report.updated += 1,
                    Change::Unchanged => report.unchanged += 1,
                }
                report.chunks_written += n;
                report.windows_1252 += usize::from(fallback);
                report.sources.push(entry.path().to_string_lossy().into_owned());
            }
            Err(e) => report.errors.push((entry.path().to_path_buf(), format!("{e:#}"))),
        }
    }
    Ok(report)
}

/// Returns the change, chunks written, and whether the Windows-1252
/// fallback decoded the file.
fn ingest_file(store: &mut Store, path: &Path) -> Result<(Change, usize, bool)> {
    // The file is read exactly once. Hashing, extraction and chunking all use
    // this capture, so the stored hash always matches the indexed text even
    // if the file changes meanwhile. `path` stays the source reference.
    let bytes = std::fs::read(path).context("read failed")?;
    let hash = sha256_hex(&bytes);
    let key = path.to_string_lossy();
    if store.source_hash(&key)?.as_deref() == Some(hash.as_str()) {
        return Ok((Change::Unchanged, 0, false));
    }
    // Extraction only runs for new or changed files (hash checked above).
    let ext = extension(path);
    let mut fallback = false;
    let chunks = match ext.as_deref() {
        Some("pdf") => pdf_chunks(&bytes)?,
        Some(e) if CODE_EXTENSIONS.contains(&e) => {
            let (text, cp1252) = decode_code(&bytes, e == "dfm")?;
            fallback = cp1252;
            chunk_text(&text, false)
        }
        ext => {
            let text = std::str::from_utf8(&bytes).context("file is not valid UTF-8")?;
            chunk_text(text, ext == Some("md"))
        }
    };
    let change = store.upsert_source(&key, &hash, bytes.len() as u64, &chunks)?;
    Ok((change, chunks.len(), fallback))
}

/// Decode a source-code file as text.
///
/// - Obvious binaries are rejected: UTF-16 BOMs, NUL bytes, and Delphi
///   binary form resources (`.dfm` starting with the `TPF0` signature).
/// - With a UTF-8 BOM the file must be strict UTF-8 (the BOM is a promise).
/// - Otherwise strict UTF-8 is tried first, then Windows-1252, which maps
///   every byte to exactly one character. Newline bytes are identical in
///   both encodings, so line numbers match the original file either way.
///
/// Returns the text and whether the Windows-1252 fallback was used.
pub fn decode_code(bytes: &[u8], dfm: bool) -> Result<(String, bool)> {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        bail!("UTF-16 encoded file is not supported (convert it to UTF-8 or Windows-1252)");
    }
    if dfm && bytes.starts_with(b"TPF0") {
        bail!("binary DFM form (TPF0 signature) is not supported; save the form as text DFM");
    }
    if bytes.contains(&0) {
        bail!("binary file (contains NUL bytes), not source text");
    }
    if let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        let text = std::str::from_utf8(rest).context("file has a UTF-8 BOM but is not valid UTF-8")?;
        return Ok((text.to_owned(), false));
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok((text.to_owned(), false)),
        Err(_) => Ok((bytes.iter().map(|&b| windows_1252_char(b)).collect(), true)),
    }
}

/// Windows-1252 code page (WHATWG table). The five bytes the code page
/// leaves undefined (0x81, 0x8D, 0x8F, 0x90, 0x9D) map to the C1 control of
/// the same value, as in the WHATWG decoder, so decoding never fails.
fn windows_1252_char(b: u8) -> char {
    const HIGH: [char; 32] = [
        '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
        '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
        '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
        '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
    ];
    match b {
        0x80..=0x9F => HIGH[usize::from(b - 0x80)],
        // ASCII and 0xA0..=0xFF coincide with Latin-1 / Unicode.
        _ => char::from(b),
    }
}

fn is_excluded(entry: &DirEntry, excludes: &[PathBuf], code: bool) -> bool {
    if excludes.iter().any(|x| entry.path().starts_with(x)) {
        return true;
    }
    let name = entry.file_name().to_string_lossy();
    if name.starts_with('.') {
        return true; // .git, .obsidian, .env, .ssh, ...
    }
    if entry.file_type().is_dir() && DEFAULT_EXCLUDED_DIRS.contains(&name.as_ref()) {
        return true;
    }
    if code
        && entry.file_type().is_dir()
        && CODE_EXCLUDED_DIRS.iter().any(|d| name.eq_ignore_ascii_case(d))
    {
        return true; // .NET build output (bin/, obj/, Bin/, OBJ/, ...)
    }
    // Applies to files and directories alike (e.g. `secrets/notes.md`).
    let lower = name.to_lowercase();
    SENSITIVE_NAME_PARTS.iter().any(|p| lower.contains(p))
}

fn extension(path: &Path) -> Option<String> {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase())
}

fn is_supported(path: &Path, code: bool) -> bool {
    match extension(path).as_deref() {
        Some("txt" | "md" | "pdf") => true,
        Some(e) => code && CODE_EXTENSIONS.contains(&e),
        None => false,
    }
}

/// Chunk each page separately so no chunk spans pages. Line numbers are
/// relative to the page's extracted text; citations use the page.
fn pdf_chunks(pdf_bytes: &[u8]) -> Result<Vec<Chunk>> {
    let pages = pdf::extract_pages(pdf_bytes)?;
    let mut chunks = Vec::new();
    for (i, text) in pages.iter().enumerate() {
        for mut c in chunk_text(text, false) {
            c.ordinal = chunks.len();
            c.page = Some(i + 1);
            chunks.push(c);
        }
    }
    if chunks.is_empty() {
        bail!(
            "no extractable text in {} page(s) (scanned or image-only PDF? OCR is not supported yet)",
            pages.len()
        );
    }
    Ok(chunks)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    Sha256::digest(bytes).iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_value() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn windows_1252_table() {
        let all: Vec<u8> = (0..=255).collect();
        let s: String = all.iter().map(|&b| windows_1252_char(b)).collect();
        assert_eq!(s.chars().count(), 256, "one char per byte");
        assert_eq!(windows_1252_char(b'\n'), '\n');
        assert_eq!(windows_1252_char(0x80), '€');
        assert_eq!(windows_1252_char(0x9F), 'Ÿ');
        assert_eq!(windows_1252_char(0x93), '“');
        assert_eq!(windows_1252_char(0x81), '\u{0081}');
        assert_eq!(windows_1252_char(0xA0), '\u{00A0}');
        assert_eq!(windows_1252_char(0xE1), 'á');
        assert_eq!(windows_1252_char(0xF1), 'ñ');
        assert_eq!(windows_1252_char(0xFF), 'ÿ');
    }

    #[test]
    fn decode_code_utf8_bom_and_fallback() {
        assert_eq!(decode_code("año\n".as_bytes(), false).unwrap(), ("año\n".into(), false));
        assert_eq!(decode_code(b"\xEF\xBB\xBFa\xC3\xB1o", false).unwrap(), ("año".into(), false));
        assert_eq!(decode_code(b"a\xF1o\r\n\x80 5", false).unwrap(), ("año\r\n€ 5".into(), true));
        // A text DFM is fine; `TPF0` only matters for .dfm.
        assert!(decode_code(b"object Form1: TForm1\nend\n", true).is_ok());
        assert!(decode_code(b"TPF0 en un comentario", false).is_ok());
    }

    #[test]
    fn decode_code_rejects_binary() {
        let err = |b: &[u8], dfm| format!("{:#}", decode_code(b, dfm).unwrap_err());
        assert!(err(b"TPF0\x0bTFormPrincipal", true).contains("binary DFM"));
        assert!(err(b"class A {}\0", false).contains("NUL"));
        assert!(err(b"\xFF\xFEc\0", false).contains("UTF-16"));
        assert!(err(b"\xEF\xBB\xBFa\xF1o", false).contains("UTF-8 BOM but is not valid UTF-8"));
    }
}
