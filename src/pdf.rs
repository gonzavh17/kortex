//! PDF text extraction through Poppler's `pdftotext`, run locally as a
//! subprocess. No network access, no OCR.
//!
//! The extractor never opens the source file: it receives, on stdin, exactly
//! the bytes the caller already read and hashed, so the stored hash and the
//! indexed text always describe the same content.

use std::ffi::OsString;
use std::io::{self, ErrorKind, Write};
use std::process::{Command, ExitStatus, Stdio};

use anyhow::{bail, Context, Result};

/// Environment variable that overrides the `pdftotext` executable.
pub const PDFTOTEXT_ENV: &str = "KORTEX_PDFTOTEXT";

const FORM_FEED: char = '\x0C';

fn extractor() -> OsString {
    std::env::var_os(PDFTOTEXT_ENV)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "pdftotext".into())
}

/// Extract the text of every page of `pdf` (the file's bytes), in order:
/// element `i` is page `i + 1`. Pages without text are kept as empty
/// strings so numbering is preserved.
pub fn extract_pages(pdf: &[u8]) -> Result<Vec<String>> {
    let bin = extractor();
    let mut cmd = Command::new(&bin);
    // `-` as input reads the PDF from stdin; `-` as output writes to stdout.
    cmd.args(["-enc", "UTF-8", "-", "-"]);
    extract_with(cmd, &bin.to_string_lossy(), pdf)
}

fn extract_with(cmd: Command, name: &str, pdf: &[u8]) -> Result<Vec<String>> {
    let cap = match run_with_stdin(cmd, pdf) {
        Ok(cap) => cap,
        Err(e) if e.kind() == ErrorKind::NotFound => bail!(
            "PDF extractor `{name}` not found: install Poppler's pdftotext \
             (Fedora: poppler-utils, Debian/Ubuntu: poppler-utils, macOS: brew install poppler) \
             or set {PDFTOTEXT_ENV} to its path"
        ),
        Err(e) => return Err(e).with_context(|| format!("running `{name}`")),
    };
    // Checked before the stdin result: if Poppler gave up early, its own
    // diagnostic explains why, while our write only saw a broken pipe.
    if !cap.status.success() {
        let stderr = String::from_utf8_lossy(&cap.stderr);
        let detail = stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("no error output");
        bail!("pdftotext failed ({}): {detail}", cap.status);
    }
    if let Some(e) = cap.write_error {
        return Err(e).context("pdftotext exited before reading the whole PDF");
    }
    Ok(split_pages(&String::from_utf8_lossy(&cap.stdout)))
}

struct Captured {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    write_error: Option<io::Error>,
}

/// Run `cmd`, feeding `input` on stdin while collecting stdout and stderr.
///
/// A dedicated thread writes stdin; `wait_with_output` drains stdout and
/// stderr concurrently. Neither side can wait on a full pipe the other is
/// supposed to empty, so large inputs or outputs cannot deadlock.
fn run_with_stdin(mut cmd: Command, input: &[u8]) -> io::Result<Captured> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    std::thread::scope(|s| {
        let writer = s.spawn(move || {
            let result = stdin.write_all(input);
            drop(stdin); // EOF for the child
            result
        });
        let output = child.wait_with_output();
        let written = writer
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("stdin writer panicked")));
        let output = output?;
        Ok(Captured {
            status: output.status,
            stdout: output.stdout,
            stderr: output.stderr,
            write_error: written.err(),
        })
    })
}

/// `pdftotext` terminates every page with a form feed (U+000C), so the segment
/// after the last one is not a page.
pub fn split_pages(text: &str) -> Vec<String> {
    let mut pages: Vec<String> = text.split(FORM_FEED).map(str::to_owned).collect();
    if pages.last().is_some_and(|p| p.trim().is_empty()) {
        pages.pop();
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIG: usize = 4 << 20; // 4 MiB, far larger than any pipe buffer

    fn sh(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.args(["-c", script]);
        c
    }

    #[test]
    fn split_keeps_empty_pages_numbered() {
        assert_eq!(split_pages("uno\n\x0C\x0C tres\n\x0C"), vec!["uno\n", "", " tres\n"]);
        assert_eq!(split_pages("\x0C\x0C"), vec!["", ""]);
        assert_eq!(split_pages(""), Vec::<String>::new());
        assert_eq!(split_pages("sin salto"), vec!["sin salto"]);
    }

    #[test]
    fn early_exit_keeps_extractor_diagnostics() {
        // Exits without reading stdin: our write hits a broken pipe, but the
        // error must carry the extractor's own message, not EPIPE.
        let input = vec![b'x'; BIG];
        let err = extract_with(sh("echo 'Syntax Error: boom' >&2; exit 3"), "fake", &input)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Syntax Error: boom") && err.contains("exit status: 3"), "{err}");
    }

    #[test]
    fn large_stdin_and_stdout_do_not_deadlock() {
        // Writes 4 MiB to stdout *before* reading stdin, then reports how many
        // stdin bytes arrived: a sequential write-then-read would deadlock.
        let script = r"head -c 4194304 /dev/zero | tr '\000' a; printf '\f'; wc -c | tr -d ' \n'; printf '\f'";
        let input = vec![b'x'; BIG];
        let pages = extract_with(sh(script), "fake", &input).unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].len(), BIG);
        assert_eq!(pages[1], BIG.to_string(), "all input bytes reached the extractor");
    }
}
