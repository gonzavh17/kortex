//! Deterministic, line-preserving segmentation of text into retrievable units.
//!
//! Rules (same input always yields the same chunks):
//! - Lines are split on `\n`; a trailing `\r` is dropped. Line numbers are 1-based.
//! - Blank lines at the start or end of a chunk are trimmed, so a chunk's
//!   `start_line..=end_line` always begins and ends on non-blank lines.
//! - Markdown: a heading line (outside fenced code) starts a new chunk.
//! - A blank line ends the chunk once it reaches `SOFT_CHARS`.
//! - A chunk never grows past `MAX_CHARS` unless a single line is longer.

pub const SOFT_CHARS: usize = 800;
pub const MAX_CHARS: usize = 1500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub ordinal: usize,
    /// Lines within the chunked text: the source file for .txt/.md, or the
    /// extracted text of `page` for PDFs.
    pub start_line: usize,
    pub end_line: usize,
    /// 1-based PDF page this chunk comes from; `None` for plain text sources.
    pub page: Option<usize>,
    pub text: String,
}

pub fn chunk_text(text: &str, markdown: bool) -> Vec<Chunk> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = Vec::new();
    // Pending lines of the current chunk: (line_no, line).
    let mut cur: Vec<(usize, &str)> = Vec::new();
    let mut cur_len = 0usize;
    let mut in_fence = false;

    for (i, raw) in text.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let n = i + 1;
        let blank = line.trim().is_empty();

        let fence = markdown && is_fence(line);
        let heading = markdown && !in_fence && !fence && is_heading(line);
        if fence {
            in_fence = !in_fence;
        }

        if !cur.is_empty() && (heading || cur_len + line.len() + 1 > MAX_CHARS) {
            flush(&mut out, &mut cur, &mut cur_len);
        }
        if cur.is_empty() && blank {
            continue;
        }
        cur_len += line.len() + 1;
        cur.push((n, line));

        if blank && cur_len >= SOFT_CHARS && !in_fence {
            flush(&mut out, &mut cur, &mut cur_len);
        }
    }
    flush(&mut out, &mut cur, &mut cur_len);
    out
}

fn flush(out: &mut Vec<Chunk>, cur: &mut Vec<(usize, &str)>, cur_len: &mut usize) {
    while cur.last().is_some_and(|(_, l)| l.trim().is_empty()) {
        cur.pop();
    }
    if let (Some(first), Some(last)) = (cur.first(), cur.last()) {
        out.push(Chunk {
            ordinal: out.len(),
            start_line: first.0,
            end_line: last.0,
            page: None,
            text: cur.iter().map(|(_, l)| *l).collect::<Vec<_>>().join("\n"),
        });
    }
    cur.clear();
    *cur_len = 0;
}

fn is_heading(line: &str) -> bool {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return false;
    }
    let rest = &line[indent..];
    let hashes = rest.len() - rest.trim_start_matches('#').len();
    (1..=6).contains(&hashes)
        && rest[hashes..].chars().next().is_none_or(|c| c == ' ' || c == '\t')
}

fn is_fence(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("```") || t.starts_with("~~~")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_line_ranges() {
        let text = "\n\nalpha\nbeta\n\n";
        let c = chunk_text(text, false);
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].start_line, c[0].end_line), (3, 4));
        assert_eq!(c[0].text, "alpha\nbeta");
    }

    #[test]
    fn markdown_headings_split_but_not_in_code() {
        let text = "# A\none\n```\n# not a heading\n```\n## B\ntwo\n";
        let c = chunk_text(text, true);
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].start_line, c[0].end_line), (1, 5));
        assert_eq!((c[1].start_line, c[1].end_line), (6, 7));
        // In plain text, '#' has no meaning.
        assert_eq!(chunk_text(text, false).len(), 1);
    }

    #[test]
    fn chunk_text_matches_source_lines() {
        let line = "x".repeat(100);
        let text: String = (0..60).map(|i| format!("{i} {line}\r\n")).collect();
        let lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
        let chunks = chunk_text(&text, false);
        assert!(chunks.len() > 1);
        for c in &chunks {
            assert!(c.text.len() <= MAX_CHARS);
            assert_eq!(c.text, lines[c.start_line - 1..c.end_line].join("\n"));
        }
        // Deterministic.
        assert_eq!(chunks, chunk_text(&text, false));
    }

    #[test]
    fn empty_input() {
        assert!(chunk_text("", true).is_empty());
        assert!(chunk_text("\n \n\t\n", true).is_empty());
    }
}
