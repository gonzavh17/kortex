//! Kortex: local-first knowledge engine for AI agents.
//!
//! Module boundaries:
//! - [`vault`]: data-directory resolution and named vault lifecycle.
//! - [`build`]: one-shot ingest + automatic path-based Obsidian view.
//! - [`claude_mcp`]: after publication, register `kortex mcp` in Claude Code's
//!   user scope through the official `claude mcp add` CLI (read-only config check).
//! - [`detail`]: optional per-type notes (`build --detail types`), from
//!   [`csharp`] (Tree-sitter syntax tree) and [`delphi`] (small lexer).
//! - [`chunk`]: deterministic, line-preserving text segmentation (pure).
//! - [`ingest`]: read-only folder discovery, exclusions, hashing.
//! - [`pdf`]: per-page PDF text extraction via Poppler's `pdftotext`.
//! - [`mcp`]: MCP server over stdio: read tools (`list_vaults`, `search`,
//!   `knowledge_search`, `knowledge_get`), plus `knowledge_add` only when
//!   bound with `--write-vault` and `--obsidian`.
//! - [`knowledge_note`]: that one write: binding checks, additions-only
//!   SQLite batch, and its Obsidian note (link target found by `kortex_id`).
//! - [`managed_note`]: `knowledge_note_get` / `_put` / `_publish` on the same
//!   binding: versioned Kortex-managed notes with typed links, archive, and
//!   conditional, serialized publication (schema v4).
//! - [`obsidian`]: one generated Markdown note (sources + quick links), never overwriting.
//! - [`obsidian_map`]: linked map/topic/guide notes and graph colors from a curated recipe.
//! - [`obsidian_link`]: `obsidian link-ids`: bind those existing notes to
//!   existing entities by inserting one `kortex_id` frontmatter line (reviewed plan).
//! - [`store`]: SQLite schema, transactional source replacement, FTS5 search.
//! - [`knowledge`]: entities, directed relations and hash-versioned evidence
//!   persisted in the vault (schema v3; v4 adds archive/retire state and
//!   managed notes); batch writes and reads by key.
//!
//! The CLI (`src/main.rs`) only parses arguments and prints results.

pub mod build;
pub mod chunk;
pub mod claude_mcp;
pub mod csharp;
pub mod delphi;
pub mod detail;
pub mod ingest;
pub mod knowledge;
pub mod knowledge_note;
pub mod managed_note;
pub mod mcp;
pub mod obsidian;
pub mod obsidian_link;
pub mod obsidian_map;
pub mod pdf;
pub mod store;
pub mod vault;
