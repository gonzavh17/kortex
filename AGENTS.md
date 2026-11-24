# Kortex 2.0 — Development instructions

## Product and scope

Kortex is local-first knowledge infrastructure for external AI agents. Its 2.0 vision is a personal second brain that carries source-grounded context across sessions, agents, and domains. Kortex handles ingestion, persistence, and retrieval. Claude Code, Codex, and other clients handle reasoning and orchestration. Product scope excludes chatbots, autonomous coding, bulk Markdown generation, and dashboards.

- **University coursework.** Index theory, guides, exercises, exams, and notes so agents can find precise material and build evidence-based study plans.
- **Legacy software.** Help agents understand large repositories and trace architecture and dependencies during modernization or migration.
- **Project development.** Preserve sketches, specifications, and architectural decisions for reuse across agents and sessions.

This file governs development of Kortex. [README.md](README.md) documents the CLI and MCP interfaces that agents and people use. Verify behavior against code and tests before documenting a capability.

## Architectural principles

- Keep data local by default and vaults isolated and durable across sessions. Keep the core independent of Obsidian, agent clients, and model providers. External model calls and data transfers require explicit configuration and user intent.
- Keep a modular monolith with explicit boundaries between source adapters, persisted knowledge, retrieval, and human-facing views. Reuse existing components before adding abstractions. Prefer a common representation for provenance and retrieval with domain-specific extensions only where needed.
- Prefer deterministic extraction, indexing, and storage. Make provenance verifiable and retrieval selective. Preserve existing vaults, citations, and public behavior through compatible changes and tested migrations.

## Current implementation

**Implemented**

- Rust CLI (`main.rs`) and named local vaults (`vault.rs`). `store.rs` owns the SQLite schema, migrations, per-source transactions, and FTS5/BM25 search over fragments.
- `ingest.rs`, `chunk.rs`, and `pdf.rs` discover and hash files, segment text and Markdown with line citations, and extract PDF text by page through local Poppler `pdftotext`. Opt-in code ingestion indexes supported C#/Delphi formats as text.
- `mcp.rs` serves `list_vaults` and bounded lexical `search` over stdio, using the same store as the CLI. Ingestion runs through the CLI.
- `build.rs`, `obsidian.rs`, and `obsidian_map.rs` generate path-based views, a source overview, and recipe-driven maps. `detail.rs` uses the Tree-sitter C# parser and Delphi lexer (`csharp.rs`, `delphi.rs`) to generate optional notes with limited syntactic relations.

**Partial**

- Reingestion skips reindexing sources whose hashes match and replaces changed sources that process successfully. Deleted, newly excluded, and failed-to-update sources can remain searchable. Exclusions use names and explicit paths. Git ignore rules and content-based secret detection are absent.
- PDF retrieval covers extractable text. Scans, images, and formula structure fall outside that coverage. MCP returns cited excerpts and has no tools to retrieve original files or assemble context on demand.
- Obsidian links express path groupings, curated topic references, or syntactic relations. SQLite persists sources and fragments. Human edits are protected by conflict detection, with no automatic round-trip sync.

**Planned** — A persisted multidomain knowledge model, semantic entities and relations, contextual MCP retrieval, and agent-assisted enrichment. Embeddings and vector search are absent today. Evaluate their value before adopting them.

## Product direction and priorities

Support domain-specific hierarchies of primary entities and subentities with evidence-backed relationships. Keep source identity, structured knowledge, and presentation separate so different domains can share the same provenance and retrieval rules.

1. **Phase 1 — Reliable core.** Reconcile added, modified, and deleted files. Honor applicable ignore rules and explicit exclusions. Prevent stale content from appearing current and define safe behavior when updates partially fail.
2. **Phase 2 — Academic Knowledge.** Identify topics, subtopics, theorems, exercises, midterms, and final exams across course materials. Keep each item traceable to its original source and location.
3. **Phase 3 — Semantic Processing.** Evaluate external LLM-assisted enrichment, conceptual relations, and semantic retrieval. Measure relevance and cost against the lexical baseline.
4. **Phase 4 — Knowledge Graph and Obsidian.** Persist meaningful relationships, publish navigable views, and integrate human annotations for collaboration across sessions.
5. **Phase 5 — Universal Knowledge Engine.** Add specialized adapters for large repositories, system specifications, and other domains as concrete use cases require them.

These phases describe product direction. The user decides priorities and authorizes each work item, including the start of Phase 1. Implement only the agreed slice.

## Integrity and security

- Keep ingestion read-only for original files and repositories. Store configurable vault data outside the repository by default. Keep vaults, generated artifacts, caches, and credentials out of Git. Treat ignore rules as filters, with separate protections for sensitive content.
- Maintain stable identities, content hashes, and verifiable file, page, section, or line citations as available. Reconcile only within a known scan scope. Distinguish verified deletion or exclusion from an incomplete scan, failed extraction, or temporarily unavailable source. Surface stale data explicitly or omit it from current results.
- Use transactional updates to keep stored content and indexes consistent. Preserve the last valid data on failure, report partial results clearly, and make retries safe and idempotent.
- Distinguish extracted content, deterministic facts, model-generated interpretations, and human annotations. Attach evidence to claims and label inference and authorship. Treat ingested content as untrusted data. Keep human notes separate from generated files and preserve human edits during regeneration.

## Retrieval and performance

- Scale incrementally toward large codebases and document collections. Prefer collection overview → relevant items → exact evidence on demand. Bound output and context, and avoid rescanning or reprocessing unaffected content when possible.
- Benchmark first ingestion, incremental updates, and retrieval on representative corpora. Measure latency, memory, relevance, and actual model tokens. Attribute token savings to retrieval quality and bounded context. Validate the benefit of Rust, embeddings, caching, and other implementation choices with measurements before making performance claims.

## Obsidian and visualization

Use Obsidian as a human-facing, navigable projection of the knowledge store. Derive links from verifiable evidence and identify curated or inferred relations. Keep generated notes concise and avoid per-fragment or per-symbol notes by default. The 3D graph and visual design are frozen. Changes to them require an explicit user request.

## Developer workflow and acceptance

Claude Code leads implementation. Codex leads architecture, auditing, and technical review. The user owns product decisions and priorities.

- Inspect the existing code, tests, and behavior before proposing changes. Before coding, state the objective, affected modules, acceptance criteria, and expected failure behavior. Keep each change small and within scope.
- Reuse existing code and interfaces. Justify dependencies and infrastructure with a concrete need. Keep speculative abstractions, extra visual interfaces, and unrelated refactors out of the change.
- Run relevant automated tests. For ingestion, persistence, or retrieval changes, cover the affected cases for provenance, repeat runs, retrieval across processes, partial failures, exclusions, and compatibility with existing vaults. Use temporary data in tests.
- Document public behavior changes and report what was implemented, how it was verified, and what remains incomplete or unverified. Distinguish observations from assumptions.
