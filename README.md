# Kortex

Local-first knowledge engine for AI agents. See [AGENTS.md](AGENTS.md) for goals and principles.

**Status: M1.** Ingest a local folder of `.txt`, `.md` and `.pdf` files (PDFs with
extractable text) into a named vault and search it from any later process. Results are
bounded excerpts cited by file path and line range, or by file path and page for PDFs.
The same vaults can be searched by agents (for example, Claude Code) through a read-only
MCP server on stdio (`kortex mcp`). For people, `kortex obsidian export` writes one
generated overview note into an Obsidian vault. OCR, formula reconstruction, ingestion
over MCP, and reading human notes back into Kortex are not implemented yet.

## Build

Requires Rust (stable) and a C compiler (SQLite is compiled in via `rusqlite`'s `bundled`
feature). PDF ingestion and the PDF tests also need Poppler's `pdftotext`.

```sh
cargo build --release
cargo test
```

The binary is `target/release/kortex`.

### PDF requirement: `pdftotext`

Kortex extracts PDF text locally by running Poppler's `pdftotext` (no network, no OCR).
To check that it's available:

```sh
pdftotext -v          # prints the Poppler version
```

To install it: `sudo dnf install poppler-utils` (Fedora), `sudo apt install poppler-utils`
(Debian/Ubuntu), or `brew install poppler` (macOS). To use a binary that isn't on `PATH`,
set `KORTEX_PDFTOTEXT=/path/to/pdftotext`. If it's missing, each PDF is reported like this
while `.txt`/`.md` files are still ingested (exit code `2`):

```
error: /abs/path/file.pdf: PDF extractor `pdftotext` not found: install Poppler's pdftotext (Fedora: poppler-utils, Debian/Ubuntu: poppler-utils, macOS: brew install poppler) or set KORTEX_PDFTOTEXT to its path
```

## Commands

All commands accept `--data-dir <DIR>` (or env `KORTEX_DATA_DIR`). Default:
`$XDG_DATA_HOME/kortex`, i.e. `~/.local/share/kortex` on Linux
(`~/Library/Application Support/kortex` on macOS, `%APPDATA%\kortex` on Windows).
Vault data is stored outside the repository by default. Keep custom data directories
separate from the original files.

| Command | Behaviour |
|---|---|
| `kortex vault create <NAME>` | Create an empty vault. Names: ASCII letters, digits, `-`, `_`, `.` (≤ 64 chars). Fails if it already exists. |
| `kortex vault migrate <NAME> [--dry-run]` | Migrate an existing vault to the current schema (any writing command does this too). `--dry-run` writes nothing: see [Migration rehearsal](#migration-rehearsal). |
| `kortex ingest <VAULT> <FOLDER> [--exclude <PATH>]... [--code]` | Recursively ingest `.txt`, `.md` and `.pdf` files, read-only. `--exclude` skips a file or directory and everything below it (relative to `FOLDER` unless absolute; repeatable). Excluding `FOLDER` itself (`--exclude .`, its absolute path, or an ancestor) skips the whole tree: nothing is read and the report shows `0 added, … 1 excluded`. `--code` also ingests legacy source code as text; see [Legacy source code](#legacy-source-code---code-opt-in). |
| `kortex build <VAULT> <SOURCE_DIR> --obsidian <OBSIDIAN_DIR> [--code] [--exclude <PATH>]... [--style-graph [--graph-size normal\|large]] [--detail types] [--no-mcp]` | One step: create the vault if missing (or reuse it), ingest `SOURCE_DIR` exactly like `ingest`, write an automatic, path-based linked view into `OBSIDIAN_DIR` (created if missing), add the missing graph color groups, and register the MCP server in Claude Code unless `--no-mcp`. See [Build](#build-ingest--obsidian-view-in-one-step). |
| `kortex search <VAULT> <TERMS>... [-n, --limit <N>]` | Print up to `N` (default 10, max 100) excerpts ranked by BM25. All terms must match; FTS operators are treated as literal text. Accents are folded (`derivacion` matches `derivación`). Each excerpt is capped at 400 characters (see below). |
| `kortex knowledge import <VAULT> <BATCH.json>` | Record a curated batch of entities, relations, and source evidence in an existing vault. See [Knowledge import](#knowledge-import). |

| `kortex obsidian export <VAULT> --output <NOTE.md> [--highlight <QUERY>]...` | Create one generated Markdown note: title from the file name, the vault's sources with `file://` links, and an optional quick link per `--highlight`. Never overwrites. See [Obsidian export](#obsidian-export). |
| `kortex obsidian graph <VAULT> --map <RECIPE.json> --output <OBSIDIAN_VAULT> [--style-graph] [--no-mcp]` | Create linked map, topic, and guide notes under `<OBSIDIAN_VAULT>/Kortex/<map title>/` from a curated recipe, add the missing graph color groups (`--style-graph` also sets sizes), and register the MCP server in Claude Code unless `--no-mcp`. Never overwrites notes. See [Obsidian graph](#obsidian-graph). |
| `kortex obsidian link-ids <VAULT> --recipe <RECIPE.json> --output <OBSIDIAN_VAULT> --map-key <KEY> [--apply <PLAN.json>]` | Bind the notes `obsidian graph` already wrote for a recipe to existing entities by inserting one `kortex_id` line into each note's frontmatter, so `knowledge_add` can link to them. Without `--apply`: print a JSON plan and write nothing. See [Obsidian link-ids](#obsidian-link-ids-bind-existing-notes-to-entities). |
| `kortex mcp [--write-vault <VAULT> --obsidian <OBSIDIAN_VAULT>]` | Serve search and knowledge reads over MCP on stdio until stdin closes. Uses the same `--data-dir` / `KORTEX_DATA_DIR` and vaults as the CLI. Read-only unless both options are given; then `knowledge_add` can add items to that one vault and its Obsidian notes. See [MCP server](#mcp-server). |

### Ingestion rules

- **Skipped by default:** hidden files and directories (`.git`, `.obsidian`, `.env`, …),
  directories named `node_modules`, `target`, `__pycache__`, `venv`, and any file **or
  directory** whose name contains `secret`, `credential`, `password` or `private_key`
  (case-insensitive). For example, all of `secrets/notes.md` is skipped. A matching
  directory is skipped together with its contents. These rules apply below `FOLDER`, not
  to `FOLDER` itself. Symlinks are not followed.
- **Identity and change detection:** each source is keyed by its canonical absolute path
  and stores the SHA-256 of its bytes. An unchanged hash means no write. A changed hash
  replaces all of that file's chunks and FTS rows in a single SQLite transaction.
- **Chunking (deterministic):** line-based. Every chunk records its 1-based inclusive
  `start_line`–`end_line` in the original file. In Markdown, headings outside code fences
  start a new chunk. Chunks close at a blank line once they reach about 800 chars and never
  exceed 1500 chars, unless a single line is longer.
- **PDFs:** each file is read once. Those bytes are hashed, and for a new or changed PDF
  (same hash rule as above) the same bytes go to `pdftotext -enc UTF-8 - -` on stdin;
  Poppler never opens the path. The stored hash and the indexed text therefore always
  describe the same content, even if the file changes during ingestion. The original
  path remains the citation. The output is split into pages on form feeds. Pages
  are numbered from 1, and empty pages keep their number, so a blank page 2 doesn't
  shift page 3. Each page is chunked on its own (plain-text rules), so a chunk never
  spans pages. An unchanged PDF is not re-extracted. Formulas keep their text but often
  lose their layout (fractions, exponents, integrals appear split across lines).
- **Errors:** unreadable or non-UTF-8 text files, PDFs that `pdftotext` can't read, and
  PDFs with no extractable text (`no extractable text in N page(s) (scanned or
  image-only PDF? OCR is not supported yet)`) are reported as `error: <path>: <reason>`
  on stderr. The other files are still ingested and the exit code is `2`.
- **Existing vaults:** schema v1, v2 and v3 vaults open and migrate to v4 in a single
  transaction without re-ingestion. Version 2 added PDF page citations. Version 3
  adds knowledge tables and preserves the existing text index. Version 4 is additive:
  nullable `archived_at` (entities) and `retired_at` (relations), a `managed` flag on
  relations (0 for every existing row), and the managed-note tables `kg_notes`,
  `kg_note_revisions` and `kg_note_links` (see
  [Managed notes](#managed-notes-knowledge_note_get--_put--_publish)). No existing row,
  index, trigger or FTS entry changes. The first command that opens a vault with this
  build migrates it, including the read-only `kortex mcp` (as before); `obsidian link-ids`
  can inspect v3 and v4 vaults without a migration. Rehearse first
  on a copy or with `--dry-run` (see [Migration rehearsal](#migration-rehearsal)).
  Concurrent first opens
  are safe: the migration takes SQLite's write lock up front (`BEGIN IMMEDIATE`) and
  re-reads the schema version under it, so only one process migrates and the others
  wait (up to 5 s) and then proceed. An up-to-date vault opens without taking the write
  lock. A vault from a newer Kortex is rejected.

### Migration rehearsal

```sh
kortex vault migrate mat1 --dry-run     # read-only; prints a JSON report, writes nothing
```

The vault database is opened read-only (no migration, no pragma that writes), copied
into memory with SQLite's online backup API (a consistent snapshot, WAL included), and
only that copy is migrated and checked. The report has `from_version`, `to_version`,
row counts `before`/`after` per table (`null` where a table doesn't exist yet),
`integrity_check` and `foreign_key_violations` of the migrated copy, `"written": false`,
and `"ok"`. The exit code is `2` when `ok` is false. A busy vault (another process
writing) may make the copy fail; rerun it. Nothing is written to disk, not even a
temporary copy.

Recommended order for a real vault: stop every Kortex process using it (MCP sessions
too), back up the vault folder (`kortex.db` and any `kortex.db-wal`), run the dry run,
then `kortex vault migrate <NAME>` (or any writing command). To rehearse on the backup
instead, point `--data-dir` at a copy of the data directory. There is no downgrade: a
v4 vault is refused by older builds; restore the backup to go back.

### Knowledge import

Run `kortex knowledge import <VAULT> <BATCH.json>` after indexing the sources with
`kortex ingest`. The command reads the supplied JSON file and records the batch
atomically. Repeating an unchanged batch keeps the same IDs and reports unchanged
records.

- `entities` contains objects with string fields `key`, `kind`, and `title`.
- `relations` contains objects with string fields `from`, `kind`, and `to`.
  The endpoints are entity keys. The ordered triple identifies the relation.
- `evidence` attaches to either an `entity` key or a `relation` triple. Each item
  includes the indexed absolute `source` path, its `sha256`, and a 1-based
  `page` or an inclusive `start_line` and `end_line` range. Set `basis` to
  `declared`, `observed`, or `inferred`, and `review` to `pending`, `accepted`,
  or `rejected`.

All three arrays are required and may be empty. Use unique keys within each JSON
object. An invalid citation or outdated hash rejects the entire batch. After a
successful re-ingest updates a source's hash, the previous evidence remains in
history. Inferred evidence retains its classification regardless of review. A batch
that would change the title of a Kortex-managed note is rejected (titles of managed
notes change only through a new revision).

### Legacy source code (`--code`, opt-in)

```sh
kortex vault create legado
kortex ingest legado ~/path/to/source-tree --code --exclude third_party
kortex search legado EmitirFactura
# [1] /abs/path/Facturacion.pas:22-26
sed -n '22,26p' /abs/path/Facturacion.pas      # verify the citation (after iconv if Windows-1252)
```

This is fragment search with citations only. There is no parsing, semantic analysis,
generated documentation or automatic relations between files.

- **Formats:** `.cs`, `.csproj`, `.sln` (C#/.NET), `.pas`, `.dpr`, `.dfm`, `.bpg` (Delphi)
  and `.scons`. Extensions match case-insensitively (`.PAS`, `.Cs`). Without `--code`
  these files are ignored, and only `.txt`/`.md`/`.pdf` are ingested, exactly as before.
- **Skipped:** with `--code`, directories named `bin` or `obj` (any case) are skipped
  with everything below them, including `.txt`/`.md` inside. The default rules still
  apply: hidden entries (`.vs`, `.git`), `node_modules`/`target`/…, sensitive names (a file
  such as `PasswordHelper.cs` is skipped too), and `--exclude`.
- **Encoding:** code files are decoded deterministically:
  1. A UTF-8 BOM means the file must be strict UTF-8, otherwise it is an error.
  2. Without a BOM, valid UTF-8 is used as is.
  3. Otherwise the file is decoded as **Windows-1252**, the usual encoding for old
     Delphi/C# sources on Spanish Windows. Every byte maps to one character, so `á`,
     `ñ` and `€` are kept and line numbers stay exact (CR/LF bytes are the same in both
     encodings). The five bytes Windows-1252 leaves undefined become the C1 control of
     the same value, as in the WHATWG decoder.

  The report prints `code: N file(s) not valid UTF-8, decoded as Windows-1252` when the
  fallback was used in that run. `.txt`/`.md` stay strict UTF-8 with or without `--code`.
  No dependency is involved: the table is 32 entries in `src/ingest.rs`.
- **Rejected as binary**, reported as `error: <path>: <reason>` (exit code `2`): any code
  file with NUL bytes, a UTF-16 BOM, or a `.dfm` with the binary form signature `TPF0`
  (convert it with Delphi's "Text DFM" option or `convert.exe`).
- **Same guarantees as text:** files are only read, the citation is the original path
  and `path:start-end` (CLI) / `locator: {"type":"lines",…}` (MCP), and the SHA-256
  is computed over the original bytes. Re-running changes nothing, and an edited file
  replaces its previous version in one transaction. The vault is searchable from any
  later process, through the CLI or `kortex mcp`.

### Output format

```
[1] /abs/path/to/file.md:5-7
    excerpt (≤ 48 tokens and ≤ 400 characters around the match, '…' marks truncation)

[2] /abs/path/to/guide.pdf#page=3
    excerpt (same bounds)
```

For PDFs, `#page=N` is the 1-based page in the PDF (the same fragment syntax PDF viewers
accept). It can be checked with `pdftotext -f 3 -l 3 guide.pdf -`.

Excerpt bounds: FTS5 picks up to 48 tokens around the match. Kortex then caps the
excerpt at **400 characters**, counted as Unicode scalar values and including any `…`
marks, so long tokens or runs of whitespace cannot inflate the output. When it trims,
it keeps the window centred on the first match. UTF-8 sequences are never split. The
citation (`path:start-end`) always refers to the full chunk, not just the excerpt.

`path:start-end` refers to lines in the original file, so you can verify it with
`sed -n '5,7p' /abs/path/to/file.md`.

## Demo

Uses a throwaway data directory so it doesn't touch your real vaults:

```sh
cargo build --release
export KORTEX_DATA_DIR="$(mktemp -d)"
K=./target/release/kortex

mkdir -p /tmp/kortex-demo/unidad1 /tmp/kortex-demo/borradores
printf '# Cálculo\n\n## Derivadas\n\nLa regla de la cadena deriva funciones compuestas.\n' > /tmp/kortex-demo/unidad1/derivadas.md
printf 'El teorema fundamental del cálculo conecta derivadas e integrales.\n' > /tmp/kortex-demo/integrales.txt
printf 'borrador sobre derivadas\n' > /tmp/kortex-demo/borradores/wip.md

# Process 1: create and ingest
$K vault create mat1
$K ingest mat1 /tmp/kortex-demo --exclude borradores

# Process 2: search (separate invocation, same vault)
$K search mat1 regla cadena
sed -n '3,5p' /tmp/kortex-demo/unidad1/derivadas.md    # verify the citation

# Re-ingest unchanged: 0 added, 0 updated, 2 unchanged
$K ingest mat1 /tmp/kortex-demo --exclude borradores

# Edit and re-ingest: new text found, old text gone
printf 'La serie de Taylor aproxima funciones.\n' > /tmp/kortex-demo/integrales.txt
$K ingest mat1 /tmp/kortex-demo --exclude borradores
$K search mat1 teorema      # no results
$K search mat1 Taylor -n 5
```

### PDF demo

With any folder of PDFs that have a text layer (for example, coursework guides; keep them
outside the repository):

```sh
$K vault create cursos
$K ingest cursos ~/path/to/pdfs        # N added …
$K ingest cursos ~/path/to/pdfs        # 0 added, 0 updated, N unchanged
$K search cursos integración por partes
# [1] /home/…/guia.pdf#page=3
pdftotext -f 3 -l 3 ~/path/to/pdfs/guia.pdf - | grep -i partes   # verify the page
```

## Build: ingest + Obsidian view in one step

```sh
kortex build legado ~/path/to/source-tree --obsidian ~/path/to/ObsidianVault \
  --code --exclude third_party --style-graph
```

A single invocation leaves the vault ready for `kortex search` / `kortex mcp`, and a
human view ready in Obsidian:

1. **Checks before writing anything.** The vault name must be valid (and usable as a
   note name), and `SOURCE_DIR` must exist. The data directory (`--data-dir` /
   `KORTEX_DATA_DIR` / default) and `OBSIDIAN_DIR` must be **outside** `SOURCE_DIR`.
   The same applies to every location `build` may write: `vaults/`, the vault folder,
   its `kortex.db`, `Kortex/<VAULT>/Grupos/`, `.obsidian/` and
   `.obsidian/graph.json`. Paths are resolved component by component the way the OS
   reaches them:
   - existing components follow symlinks;
   - `..` goes to the real parent;
   - after `..` leaves a missing part, the next existing component is resolved again,
     so `--obsidian /out/missing/../link-to-src` is rejected;
   - a dangling symlink is an error, never treated as a new file.

   Otherwise the command stops with `... is inside the source tree ...; Nothing was
   written`.
2. **Vault:** created in the data directory if missing, otherwise reused.
3. **Ingestion:** the same code as `kortex ingest`, with the same `--code` and
   `--exclude` rules and the same report line.
4. **View:** notes are generated from the sources **this run** indexed or found
   unchanged. Sources indexed earlier from another folder, excluded files and files
   that failed don't appear (they stay in the index, searchable as before).
5. **Graph colors:** the missing Kortex color groups are added to
   `.obsidian/graph.json` (see [Graph colors](#graph-colors-default-and---style-graph)).
6. **MCP:** only if the view was published, the data directory is registered in
   Claude Code (see [Automatic registration](#automatic-registration-in-claude-code)),
   unless `--no-mcp` is given.

Output (example):

```
created vault "legado" at /home/u/.local/share/kortex/vaults/legado
ingested into "legado": 9 added, 0 updated, 0 unchanged, 1 excluded, 0 errors (… chunks written; vault now has 9 sources, … chunks)
obsidian view of "legado": 5 notes (2 projects, 2 folder groups, 9 sources) in /home/u/ObsidianVault/Kortex/legado
created   Kortex/legado/legado.md
created   Kortex/legado/Grupos/Raíz.md
created   Kortex/legado/Grupos/Banco.md
…
graph style created: /home/u/ObsidianVault/.obsidian/graph.json
mcp: registered Kortex MCP server "kortex-3f9a…" in Claude Code (user scope); new Claude Code sessions can use it
```

### The automatic view

The view is deterministic and built **from paths only**. No recipe, parser or LLM is
involved:

- **Projects:** every folder holding an indexed `.csproj` or `.dpr` is a project. Each
  source goes to the deepest project folder that contains it, and the note is named
  after the project file (`Banco.csproj` → `Banco`).
- **Folders:** any other source is grouped by its top-level folder. Files directly in
  `SOURCE_DIR` go to `Raíz`. A tree without project files is therefore grouped by folder
  only.
- **Notes**, one per group and not one per file:
  - `Kortex/<VAULT>/<VAULT>.md` is the map. It links every group under "Proyectos" and
    "Carpetas", with file counts.
  - `Kortex/<VAULT>/Grupos/<group>.md` links back to the map. It shows the folder, the
    project descriptors, and up to 200 files as `file://` links to the originals
    (percent-encoded). More files are counted, not listed.
- **Names:** duplicate names get ` (2)`, ` (3)`, …; characters that are unsafe in a note
  name become `_`.
- **Tags:** `kortex/mapa`, `kortex/proyecto` and `kortex/carpeta`. Every successful run
  uses the same `graph.json` merge as `obsidian graph` (it keeps your settings, sizes and
  existing groups) to add these three color groups if missing. If `.obsidian/` doesn't
  exist, it is created. `--style-graph` also sets the node/link sizes.
- **What the map says:** the map states that it describes **organization by paths and
  project descriptors**. It doesn't describe execution relations, dependencies or code
  content. For content, search the vault (`kortex search`, MCP).

### Detail view (`--detail types`, opt-in)

```sh
kortex build legado ~/path/to/source-tree --obsidian ~/path/to/ObsidianVault \
  --code --detail types --style-graph --graph-size large
```

This adds one short note per C# type and per Delphi unit and class, written in the
same run and published with the same never-overwrite rules. It needs `--code`. The
basic map and group notes stay byte for byte the same with or without
`--detail`: the detail notes link to them, not the other way around (Obsidian's graph
and backlinks show the connection both ways).

```
Kortex/<VAULT>/Detalle/Índice de tipos.md      every type/unit, by group (tag kortex/mapa)
Kortex/<VAULT>/Detalle/Tipos/<type>.md         C# classes and Delphi classes (kortex/clase),
                                               C# interfaces, structs, enums (kortex/tipo)
Kortex/<VAULT>/Detalle/Unidades/<unit>.md      Delphi units (kortex/unidad)
```

- **Input:** only the `.cs` and `.pas` sources of this ingestion. Each file is read
  again and its bytes must match the SHA-256 stored in the index (otherwise:
  `N source file(s) changed since they were indexed …; rerun`, and no note is written).
  It is decoded exactly like ingestion (UTF-8, else Windows-1252), so every cited line
  is the indexed line.
- **C#**, parsed with Tree-sitter and the official `tree-sitter-c-sharp` grammar (no
  regular expressions):
  - Declarations of `class`, `interface`, `struct` and `enum`, with namespace (block or
    file-scoped), enclosing types, project (the basic view's group) and a 1-based line
    range.
  - Declarations inside comments and string literals are never found: they are
    different syntax nodes. Parts the parser couldn't recover are skipped and counted.
  - `partial` declarations of one type in one project become one note that cites every
    declaration.
- **Delphi**, read with a small case-insensitive lexer that skips `{…}`, `(*…*)`, `//`
  and strings:
  - One note per `.pas` unit: the unit line, its classes and its `uses`.
  - One note per class declaration, cited by its line. Forward declarations (`= class;`),
    `class of` and `class helper` are skipped.
- **Note names:** short (`Cuenta`, `Cajero.Registro`, `Repo‹T›`). They are qualified
  only when they would collide: `Cuenta (Banco.Modelos)` / `Cuenta (Facturas.Modelos)`,
  `Comun (unidad, Legacy)`. Names are unique in the whole view, and links use full
  paths.
- **Each note:** declarations with `path:lines` links to the originals, relations with
  file and line of the evidence, and links back to the index and to its group (and to
  its unit for Delphi classes, or its enclosing type for nested C# types). Methods get
  no notes, and code is not copied.
- **Graph style:** distinct color groups for map, projects, folders, classes, other
  types and units are added if missing, using the same merge as before (foreign
  groups and unrelated settings are kept). `--style-graph` also sets the sizes;
  `--graph-size large` (requires
  `--style-graph`) sets `nodeSizeMultiplier` 2.4 and `lineSizeMultiplier` 1.8 instead
  of 1.6 / 1.4. Nothing else in `graph.json` changes.

**Relations and resolver limits.** Only names written in the source are used. Nothing
is compiled or type-checked, and no execution or call flow is inferred.

- **C# relations:**
  - `hereda de`, `implementa` (the target is an interface) and `extiende` (between
    interfaces), from the base list.
  - `campo` and `propiedad`, from the declared types, including generic arguments and
    array/nullable element types.
  - `crea (new)`, from `new T(...)` in the type's body.
- **C# lookup**, roughly in the order C# uses:
  1. Types nested in the type or its enclosing types.
  2. The type's namespace, then its parent namespaces.
  3. The `using` namespaces of the file. Aliases and `using static` are ignored, and
     usings are collected per file, not per namespace block.
  4. Qualified names (`Banco.Modelos.Cuenta`) match by namespace suffix.
- **When a C# name is ambiguous:** if several types match at one level, a type in the
  same project wins. Two different imported namespaces declaring the name are
  ambiguous. Ambiguous references are omitted, and so are names not declared in the
  indexed sources (framework/SDK types).
- **What C# resolution doesn't know:** project references (`.csproj`), extension
  methods, `var` inference, method return/parameter types and records.
- **Delphi:** a `uses` entry links only to a unit name declared by exactly one indexed
  `.pas` (case-insensitive). Other entries are listed as text. Base classes link when
  the name matches one indexed class, or one in the same unit or in a resolved `uses`
  unit. Only class declarations are recognized: interfaces, records and `.dpr` files
  get no notes.
- **Counts:** the summary line counts links and omitted references:
  `detail: N C# types (…), N Delphi units, N Delphi classes; N links; omitted
  references: N ambiguous, N not in the index`.

### Reruns, conflicts and partial runs

- **Identical rerun:** `0 added, 0 updated, N unchanged`, every note `unchanged`, and the
  graph style `unchanged`. Nothing is duplicated or rewritten. Your own notes anywhere in
  `OBSIDIAN_DIR` are never touched.
- **A generated note that differs** (you edited it, or the sources changed so the view
  differs): the command fails with exit code `1`, lists the conflicting notes and writes
  none of them. The message explains that the index is already up to date, so search
  and MCP see the new state. To regenerate, move your edits to your own note, delete or
  rename `Kortex/<VAULT>/`, and rerun the same command; unchanged sources are not
  reindexed. The same message is shown for any other failure after ingestion (for
  example, an invalid `graph.json`, which is left byte for byte). No MCP registration
  is attempted after a failure.
- **Ingestion errors** (for example, a binary `.dfm`): the other files are indexed, **no
  note is written**, the output says
  `obsidian view of "<VAULT>": not written, because ingestion reported N error(s)`, and
  the exit code is `2`. Fix or `--exclude` the reported files and rerun. This avoids a
  partial view that would later conflict with the complete one.

## Obsidian export

```sh
kortex [--data-dir DIR] obsidian export <VAULT> --output <NOTE.md> [--highlight <QUERY>]...
```

The command writes **one** Markdown note built only from the vault index. It doesn't
reingest or open any source, and it doesn't add summaries, topics, or explanations.
The note contains:

The labels in the note are in Spanish, for its reader. The front-matter keys and the CLI
messages stay in English. The note contains:

- YAML front matter `generated_by: kortex` and `kortex_vault: "<VAULT>"`.
- A title derived from the file name (`Integrales.md` → `# Integrales`), followed by
  one line: `> [!note] Generado por Kortex desde el índice del vault \`<VAULT>\`.`
- **`## Accesos rápidos`:** one line per `--highlight`, in the order given, using the
  first result of the same search as `kortex search`. The page or line range is written
  in plain text next to the link, because external viewers may ignore page jumps:
  `- **momento de inercia**: [06 05 Aplicaciones …](file:///…/06%2005%20Aplicaciones….pdf), página 3`
  (or `líneas 3-5` for text/Markdown). A query with no match produces
  `- **<query>**: sin coincidencias en el vault \`<VAULT>\`` (and
  `quick link "<query>": no result …` on stdout), never a guessed reference. Each query
  must not be blank and is limited to 512 characters. The section is omitted when no
  `--highlight` is given.
- **`## Fuentes (N)`:** every indexed source, sorted by path, as `[file name without
  extension](file:///absolute/path)`.

The links are `file://` URLs to the originals, which can live outside the Obsidian
vault. Every UTF-8 byte except `A–Z a–z 0–9 - . _ ~ /` is percent-encoded, so spaces,
accents, `#`, `%`, `?`, brackets, and parentheses are safe: `guía #1.pdf` becomes
`gu%C3%ADa%20%231.pdf`. File names and queries are Markdown-escaped in link text.
Nothing is copied or modified: not the PDFs, `.obsidian/`, or other notes.

The output is reproducible: no timestamps, a stable order, and the same index state and
arguments always give the same bytes.

**Existing files are protected; there is no overwrite option:**

| Destination | Result |
|---|---|
| Does not exist | Created. The parent directory must already exist; Kortex doesn't create directories. |
| A regular file with exactly the bytes this export would write | `unchanged: … nothing written` (exit 0). The file and its mtime are untouched. |
| A regular file with anything else, such as an edited generated note or a human note | `error: … already exists with different content; … left untouched` (exit 1). |
| A symlink (even one pointing to identical content, or dangling), directory, FIFO, socket, or device | `error: … already exists and is not a regular file …` (exit 1). Kortex neither follows it nor opens it. |

To create the note, Kortex uses the `tempfile` crate:
1. It creates a temporary file in the destination directory with a hidden random name
   (`.<NOTE.md>.<random>.kortex.tmp`), using exclusive create (`O_EXCL`).
2. It writes the content and flushes it to disk.
3. It publishes the file with `persist_noclobber`, which atomically moves the file into
   place and fails if the destination already exists.

If publishing fails, Kortex removes only the temporary file this run created. Files from
other processes, even with similar names, are never deleted.
- **Concurrent exports to the same path:** exactly one creates it. The others report
  `unchanged` if their content is identical, or a conflict otherwise.
- **Interrupted run:** a reader never sees a partial note. If the process is killed
  mid-way, at most a hidden `.kortex.tmp` file may remain, and it is safe to delete.
- **Requirement:** the destination directory must be writable, and its file system
  must support `persist_noclobber`. Local file systems (ext4, btrfs, APFS, and NTFS) do.

To regenerate after re-ingesting, delete or rename the old note, or export to a new
name. Keep your own notes in separate files.

Example (Obsidian vault `~/vaults/MAT1`, Kortex vault `mat1`):

```sh
kortex obsidian export mat1 --output ~/vaults/MAT1/Integrales.md \
  --highlight "integración por partes" --highlight "momento de inercia"
```

## Obsidian graph

```sh
kortex [--data-dir DIR] obsidian graph <VAULT> --map <RECIPE.json> --output <OBSIDIAN_VAULT> [--style-graph] [--no-mcp]
```

This command writes a small set of linked notes for Obsidian's graph view. You curate
the relations (which guide pages belong to which topic) in a JSON recipe. Kortex then:
- resolves each guide to exactly one indexed source;
- checks every cited page against the index;
- renders the notes.

It doesn't read the originals, infer relations, or create a note per chunk.
`kortex obsidian export` is unchanged.

### Recipe

```json
{
  "title": "Project handbook",
  "guides": [
    { "id": "setup-guide", "title": "Setup guide", "source": "setup-guide.pdf" }
  ],
  "topics": [
    { "id": "installation", "title": "Installation", "refs": [{ "guide": "setup-guide", "page": 2 }] },
    { "id": "configuration", "title": "Configuration", "refs": [{ "guide": "setup-guide", "page": 3 }] }
  ]
}
```

A fuller example is in [`examples/project-handbook.json`](examples/project-handbook.json),
with two guides and two topics. The source names and page numbers are illustrative.
Before running the example commands, adapt the recipe to the files and pages indexed
in your vault.

- Only the keys shown above are allowed; any other key is an error. The recipe is
  limited to 1 MiB, 1–200 guides, 1–200 topics, and 1–50 `refs` per topic.
- **`id`:** 1–64 characters of `a-z`, `0-9`, or `-`. It is used only for references
  inside the recipe and must be unique among guides and among topics.
- **`title`:** used for the map, topic, and guide notes. It becomes a readable note file
  name and wikilink target, so it is limited to 1–120 characters, with no leading or
  trailing space or `.`, none of `/ \ : * ? " < > | # ^ [ ] %`, and no control
  characters. Titles must be unique among topics and among guides, ignoring case.
- **`source`:** the exact file name (no directories) of **exactly one** indexed source.
  No match is an error; several sources with that name is an *ambiguous* error that
  lists them. Two guides can't use the same source.
- **`refs`:** each is `{ "guide": <guide id>, "page": N }`. `page` is optional, but if
  given it must be a page of that PDF **with indexed text**; the error lists the
  indexed pages. A page on a `.txt`/`.md` source is an error. A topic can't repeat a
  reference, and every guide must be used by at least one topic.

### Generated notes

| Note | Path in the Obsidian vault | Tag / `kortex_kind` | Links to |
|---|---|---|---|
| Map | `Kortex/<map>/<map>.md` | `kortex/mapa` / `map` | every topic, with its guide count |
| Topic | `Kortex/<map>/Temas/<topic>.md` | `kortex/tema` / `topic` | the map, and each referenced guide with `, página N` and `[abrir original](file://…)` |
| Guide | `Kortex/<map>/Guías/<guide>.md` | `kortex/guia` / `guide` | each topic that cites it (with `, página N`), plus `Archivo original: [file](file://…)` |

- **Links:** every internal link is a wikilink with the full vault-relative path,
  `[[Kortex/<map>/Temas/<topic>|<topic>]]`, so it resolves even if other notes share a
  name.
- **Both directions:** map ↔ topic and topic ↔ guide are linked both ways. A guide cited
  by several topics has **one** note.
- **Original files:** `file://` URLs are percent-encoded like `obsidian export`. Pages
  appear as text, because external viewers may ignore page jumps.
- **Front matter:** `generated_by: kortex`, `kortex_vault`, `kortex_kind`, `kortex_map`,
  and `tags`.
- **Labels:** in Spanish (*Temas*, *Guías*, *página*, *Archivo original*).
- **Deterministic:** the output has no timestamps and follows the recipe's order.

### Safety and reruns

Kortex validates everything before it writes anything: the recipe, the index lookups,
the destination folders, every target note, and `.obsidian/graph.json`.
- **Folders:** `--output` must be an existing directory. `Kortex/`, `Kortex/<map>/`,
  `Temas/`, and `Guías/` are created if missing. An existing one that is a file or a
  symlink is refused.
- **Notes with identical bytes:** reported as `unchanged`, not written. A note that
  differs only by the one `kortex_id` line inserted by
  [`obsidian link-ids`](#obsidian-link-ids-bind-existing-notes-to-entities) counts as
  identical.
- **Notes with any other content** (an edited generated note, a human note, a symlink):
  conflict. All conflicts are listed, nothing is written, and existing files are left
  intact.
- **New notes:** created with the same atomic, never-overwrite mechanism as
  `obsidian export`.
- **Stale notes:** Kortex never deletes notes. If you drop a topic from the recipe, its
  old note stays until you remove it.

The command prints each note as `created` or `unchanged`, then each
`link "<topic>" -> "<guide>" (page N)`, the graph style outcome and the MCP
registration line (see [Automatic registration](#automatic-registration-in-claude-code)).

### Graph colors (default) and `--style-graph`

Of Obsidian's settings, `obsidian graph` and `build` touch only
`<OBSIDIAN_VAULT>/.obsidian/graph.json`. If `.obsidian/` is missing it is created;
if it is a file or a symlink, the run is refused before any note is written. Themes,
other `.obsidian/` files, graph plugins and your own notes are never touched.

- **Color groups (every run):** Kortex adds its groups to `colorGroups` (`{"query": …,
  "color": {"a": 1, "rgb": <integer>}}`), each only if no group with the same query
  exists yet. They go after your existing groups, so your groups keep their order
  (Obsidian uses the first matching group) and any group you recolored is kept as is.

  | Query | Color |
  |---|---|
  | `tag:#kortex/mapa` | `0xB39DDB`, soft violet |
  | `tag:#kortex/tema` | `0x4DB6AC`, aqua green |
  | `tag:#kortex/guia` | `0xFFB300`, amber |

- **Sizes (only with `--style-graph`):** it sets `nodeSizeMultiplier` to `1.6` and
  `lineSizeMultiplier` to `1.4` (`build --graph-size large`: 2.4 / 1.8). Without the
  flag, existing sizes are kept and none are added.
- **Everything else stays:** other keys and groups are kept. Keys may be reordered when
  the file is rewritten.
- **When it writes:** if nothing would change, nothing is written. Otherwise the file is
  replaced atomically, via a temporary file in `.obsidian/` and a rename. If the file
  changed since Kortex read it, Kortex aborts.
- **Invalid files:** invalid JSON, a non-object, a non-array `colorGroups`, or a
  non-regular file is reported and left byte for byte. No notes are published in that
  case.

To see the colors:
1. Close the vault in Obsidian, or quit Obsidian, so the app rereads `graph.json` and
   doesn't overwrite it with its in-memory settings.
2. Run the command (add `--style-graph` if you also want the sizes).
3. Reopen the **same** vault folder that you passed as `--output`.
4. Open the global graph: the *Open graph view* ribbon icon, or the command palette
   (`Ctrl/Cmd+P`), *Graph view: Open graph view*. A graph view that was already open
   keeps its in-memory settings until it is closed and opened again.

The map, topics, and guides appear in their group colors. To focus on them, type
`path:Kortex` in the graph's search box. To go back to Obsidian's defaults, delete the
Kortex groups in the graph settings (*Groups*), or `graph.json` while the vault is
closed; the next run adds the missing groups again.

The following command uses an existing Kortex vault named `demo`.

```sh
./target/debug/kortex --data-dir <DATA_DIR> obsidian graph demo \
  --map examples/project-handbook.json --output <OBSIDIAN_VAULT> --style-graph --no-mcp
```

## Obsidian link-ids: bind existing notes to entities

```sh
kortex [--data-dir DIR] obsidian link-ids <VAULT> --recipe <RECIPE.json> \
  --output <OBSIDIAN_VAULT> --map-key <KEY> [--apply <PLAN.json>]
```

Use this when a map was already published with `obsidian graph` and the same items
were recorded as entities with `kortex knowledge import`. The command marks each map,
topic and guide note with the key of its entity, by inserting **one** top-level line
into its frontmatter, right after `kortex_vault`:

```yaml
kortex_id: "demo/installation"
```

Nothing else in the note changes: not the body, your added text, CRLF line ends, other
notes, `.obsidian/`, the originals, or SQLite. A bound note is a valid `link_to` target
for `knowledge_add`, which is unchanged.

**Which key goes to which note.** Keys come from the recipe, never from file names or
titles alone:

| Recipe item | Entity key | Note |
|---|---|---|
| Map | `--map-key` (for example `demo/handbook`) | `Kortex/<map>/<map>.md` |
| Topic `id` | `<VAULT>/<id>` (for example `demo/installation`) | `Kortex/<map>/Temas/<topic>.md` |
| Guide `id` | `<VAULT>/<id>` (for example `demo/setup-guide`) | `Kortex/<map>/Guías/<guide>.md` |

For each item, the entity must exist and its title must equal the recipe title exactly.
The note at that path is compared with what `obsidian graph` would generate **now**
from the same recipe and index:

| Note | Status | `--apply` |
|---|---|---|
| Byte-identical to the generated note, or the generated note followed by text you added at the end; LF or consistent CRLF line ends | `bind` | inserts the line, keeps every other byte |
| Already has this `kortex_id` (inserted by this command or by hand) | `bound` | no-op |
| Generated frontmatter (`kortex_vault`, `kortex_kind`, `kortex_map`, tags) and heading match, but the body differs (edited inside, or the index changed since) | `confirm` | only after you set `"confirmed": true` on that entry of the reviewed plan |
| Anything else | `conflict` | refuses the whole plan |

Conflicts, with a message in the entry's `conflicts`: a missing note; a symlink, a
symlinked folder or a non-regular file on the path; a note with another or several
`kortex_id`; another note in the vault already claiming the key (each id marks one
note, so `knowledge_add` is never ambiguous); a key that two recipe items would share
(for example `--map-key demo/installation`); a note inside the data directory or inside
the folder of an indexed source; a missing entity; an entity whose title differs; a
human note or a note with edited frontmatter at the generated path. Kortex never
guesses: resolve a conflict by hand (move your text to your own note, fix the entity
with `knowledge import`, remove the duplicate id) and run the dry run again.

**Dry run (default).** Opens SQLite read-only (no migration; the vault must be at the
current schema) and writes nothing, in the vault, the data directory or anywhere else.
It prints the plan on stdout; save it **outside** the Obsidian vault and review it:

```sh
kortex obsidian link-ids demo --recipe examples/project-handbook.json \
  --output ~/Obsidian/Demo --map-key demo/handbook > /tmp/demo-link-plan.json
```

```json
{
  "format": "kortex-link-ids/1",
  "vault": "demo", "obsidian": "/home/me/Obsidian/Demo", "map_key": "demo/handbook",
  "database": "/home/me/.local/share/kortex/vaults/demo/kortex.db",
  "recipe": { "path": "examples/project-handbook.json", "title": "Project handbook", "sha256": "…" },
  "summary": { "bind": 4, "confirm": 0, "bound": 0, "conflict": 1 },
  "ready": false,
  "entries": [
    { "kind": "topic", "recipe_id": "installation", "key": "demo/installation",
      "title": "Installation", "path": "Kortex/Project handbook/Temas/Installation.md",
      "entity": { "kind": "topic", "title": "Installation" },
      "status": "bind",
      "evidence": "the note generated now from the recipe and the index, followed by 42 byte(s) of added text, which are kept",
      "old_sha256": "…", "new_sha256": "…",
      "insert_line": "kortex_id: \"demo/installation\"", "conflicts": [] }
  ],
  "warnings": []
}
```

`old_sha256` is the SHA-256 of the note now, `new_sha256` of the bytes `--apply` would
write. `warnings` lists notes whose `kortex_id` Kortex cannot read and notes whose
frontmatter is longer than 8 KiB (both are ignored, as by `knowledge_add`). The exit
code is `0` when the plan can be applied as is, and `2` when it has conflicts or
entries awaiting confirmation (the plan is still printed).

**Apply.** Pass the reviewed plan with the same arguments:

```sh
kortex obsidian link-ids demo --recipe examples/project-handbook.json \
  --output ~/Obsidian/Demo --map-key demo/handbook --apply /tmp/demo-link-plan.json
```

1. Everything is derived again. The plan must match: vault, SQLite path, canonical Obsidian root,
   recipe SHA-256, map key, and for every entry its kind, key, path, status and both
   hashes. Otherwise the plan is stale (`stale plan …; nothing was written`): run the
   dry run again. A plan edited to bind another path or key, to skip a conflict, or to
   approve an entry Kortex did not mark `confirm` is refused the same way.
2. All entries are checked before the first write. Any conflict or unconfirmed entry
   refuses the whole plan (`cannot be applied; nothing was written`, exit code `1`).
3. Each `bind`/`confirm` note is written through a temporary file in its folder and an
   atomic rename, keeping its permissions, and only if it still holds the bytes of
   `old_sha256` right before the rename. A note edited in between is left as is.
   `bound` notes are not touched.

The report on stdout lists each entry as `written`, `unchanged`, `failed` or `not
attempted`, with `old_sha256`, `new_sha256` and `insert_line`. If a write fails
(exit code `1`), the notes written before it stay bound and the rest are unchanged.
Rerun the same command with the same plan: bound notes are no-ops and the others are
written if they still hold their old bytes. To undo one note, delete its `insert_line`
from its frontmatter; the file then has `old_sha256` again. Repeating a fully applied
plan reports every entry `unchanged`.

**Afterwards.** `kortex obsidian graph` with the same recipe and index still reports
bound pristine notes as `unchanged`; notes with your edits still conflict, as before.
An agent can link new items to the bound notes with `knowledge_add`, for example
`link_to: "demo/installation"`.

## MCP server

`kortex mcp` lets an agent search existing vaults without rereading the sources.
Ingestion still happens with the CLI. The server opens vaults exactly as the CLI does,
reading each time a tool is called, so it sees what the CLI has ingested since.

**Transport:** JSON-RPC 2.0 over stdio, one message per line. stdout carries only
protocol messages; diagnostics go to stderr. The session ends when stdin is closed.

**Lifecycle:** `initialize` negotiates the protocol version. If the client asks for a
supported version (`2025-11-25`, `2025-06-18`, `2025-03-26`, `2024-11-05`), the server
uses it; otherwise it offers `2025-11-25`. The server advertises
`capabilities.tools` (`listChanged: false`). It also answers `ping`, ignores
notifications (`notifications/initialized`, …), and has no resources or prompts.

### Tools

`list_vaults`, `search`, `knowledge_search`, `knowledge_get` and `knowledge_note_get`
are read-only (`readOnlyHint: true`) and always listed.
`knowledge_add`, `knowledge_note_put` and `knowledge_note_publish` are listed and callable
only on a server started with a write binding (see
[Write binding](#write-binding-knowledge_add) and
[Managed notes](#managed-notes-knowledge_note_get--_put--_publish)).
Each successful result includes `structuredContent` and the same JSON as a text block
in `content`.

**`list_vaults`**: takes no arguments. `arguments` may be omitted or `{}`; any key gives
an error.

```json
{ "vaults": ["mat1", "zeta"] }
```

Lists the vault names in the data directory, sorted by byte order, without exposing
where vaults are stored. Only directories with a valid vault name that contain a vault
database count. A missing or empty data directory gives `"vaults": []`.

**`search`**: arguments:
- `vault`: string, required.
- `query`: string, required, not blank, **at most 512 characters**. Characters are
  counted as Unicode scalar values (the unit of JSON Schema `maxLength`), so 512 × `é`
  is accepted. The length is checked before searching.
- `limit`: integer 1–20, optional. The **default of 5** applies only when the key is
  absent; an explicit `null` is an error.

No other keys are accepted.

```json
{
  "vault": "mat1",
  "query": "momento de inercia",
  "limit": 5,
  "results": [
    {
      "path": "/abs/path/aplicaciones.pdf",
      "citation": "/abs/path/aplicaciones.pdf#page=3",
      "locator": { "type": "page", "page": 3 },
      "excerpt": "…Calcule su momento de inercia con respecto a un eje…"
    },
    {
      "path": "/abs/path/notas.md",
      "citation": "/abs/path/notas.md:3-5",
      "locator": { "type": "lines", "start_line": 3, "end_line": 5 },
      "excerpt": "…"
    }
  ]
}
```

It uses the same SQLite FTS5 search as `kortex search`: BM25 ranking, all terms must
match, accents are ignored. Each excerpt is capped at 400 characters, the same as in the
CLI. `path` is the original file. In `locator`, `page` (PDF) and
`start_line`/`end_line` (text/Markdown) are 1-based and inclusive. `citation` uses the
same format as the CLI. No matches gives `"results": []` with `isError: false`.

**`knowledge_search`**: arguments `vault` (string, required), `query` (string,
required, not blank, at most 512 characters) and `limit` (integer 1–20, default 5).
Finds entities recorded with `kortex knowledge import` (or `knowledge_add`) whose key
equals the query, or whose key or title contains it. Matching ignores ASCII case only
(`Integrales` finds `integrales`; `Á` and `á` differ). Results are ordered by exact
key, then key matches, then title matches, each by key. `truncated` is `true` when
more entities match than `limit`. Archived entities never match.

```json
{
  "vault": "mat1", "query": "parcial", "limit": 5, "truncated": false,
  "results": [
    { "key": "mat1/parcial-1", "kind": "exam", "title": "Parcial 1",
      "support": { "current": 1, "accepted": 1, "verified": 1 } }
  ]
}
```

**`knowledge_get`**: arguments `vault` and `key` (exact, required) and `limit`
(integer 1–20, default 5, applied to each section). An unknown key is an error.

```json
{
  "vault": "mat1", "limit": 5,
  "entity": { "key": "mat1/parcial-1", "kind": "exam", "title": "Parcial 1",
              "support": { "current": 1, "accepted": 1, "verified": 1 } },
  "evidence": { "truncated": false, "items": [
    { "id": 1, "path": "/abs/path/notas.md", "sha256": "…",
      "citation": "/abs/path/notas.md:3-3",
      "locator": { "type": "lines", "start_line": 3, "end_line": 3 },
      "basis": "declared", "review": "accepted", "current": true } ] },
  "outgoing": { "truncated": false, "items": [
    { "from": "mat1/parcial-1", "kind": "covers", "to": "mat1/unidad-2",
      "support": { "current": 0, "accepted": 0, "verified": 0 } } ] },
  "incoming": { "truncated": false, "items": [] }
}
```

- SQLite is the source of truth; every call reads it again.
- `evidence` lists only **current** evidence (its hash equals the source's indexed
  hash). After a successful reingest changes a source, its older evidence disappears
  from this list and from `support`; it is kept in the vault's history.
- `support` counts current evidence: `current` (not rejected), `accepted`, and
  `verified` (accepted and declared or observed; inferred evidence never counts).
  Nothing is verified unless `verified` is above 0.
- `outgoing` is ordered by relation kind then target, `incoming` by source then
  kind. A self-link appears in both. The tool never returns a whole graph: only the
  entity and its direct relations, each section bounded, with `truncated` set when it
  has more rows.
- Current graph only: relations retired by a managed note and relations with an
  archived end are not listed (their rows and evidence are kept). An archived entity
  can still be read by key: `entity.archived` is `true` (it is `false` otherwise).
- `entity.managed_note` indicates whether `knowledge_note_put` can edit the
  entity and its outgoing links.

### Write binding (`knowledge_add`)

A server can write only when it is started with both options:

```sh
kortex --data-dir <DATA_DIR> mcp --write-vault <VAULT> --obsidian <OBSIDIAN_VAULT>
```

- **Scope:** writes go only to `<VAULT>`. The versioned tool
  `knowledge_note_put` writes notes under `<OBSIDIAN_VAULT>/Kortex/<VAULT>/Notas/`.
  The compatibility tool `knowledge_add` writes under `Grafo/` and only merges
  missing color groups into `.obsidian/graph.json`. Paths never come from tool
  arguments. Use `knowledge_note_put` for new graph nodes whose links may change.
- **Checked once at start** (the server doesn't start otherwise, exit code 1): both
  options together (else a usage error, exit code 2), a valid and existing vault whose
  name is also a safe folder name, and an existing Obsidian vault root (canonicalized
  once) that contains a real `.obsidian` directory, not a symlink or file. Every write
  location must resolve inside that root, outside the data directory, and outside the
  folder of any indexed source. These location checks run again on every call, since
  sources can be ingested while the server runs.
- **Visibility:** the initialize `instructions` say which vault is writable and that
  `knowledge_add` must be called only after a direct user request. The tool has
  `readOnlyHint: false`, `destructiveHint: false`, `idempotentHint: true`. Without the
  options the tool is not listed, and calling it gives JSON-RPC error `-32602`.
- **No automatic registration:** `kortex build` and `kortex obsidian graph` still
  register only the read-only `… mcp` command in Claude Code. A writable server is
  configured by you, for example in a per-session config (see
  [Using it from Claude Code](#using-it-from-claude-code-one-session-no-permanent-config)).

**`knowledge_add`** arguments (no others accepted):
- `vault`: string, required, must equal `<VAULT>`.
- `key`, `kind`: strings, required, 1–256 bytes, no surrounding whitespace or control
  characters (the same rules as `knowledge import`).
- `title`: string, required, non-blank, at most 1024 characters.
- `link_to` and `relation_kind`: optional, **both or neither**. Adds the relation
  `key -relation_kind-> link_to`. `link_to` must be an existing entity, different from
  `key`.

```json
{ "vault": "mat1", "key": "mat1/tema/integrales", "kind": "topic",
  "title": "Integrales", "link_to": "mat1/parcial-1", "relation_kind": "part-of" }
```

```json
{
  "vault": "mat1", "key": "mat1/tema/integrales", "kind": "topic", "title": "Integrales",
  "entity": "added",
  "relation": { "from": "mat1/tema/integrales", "kind": "part-of", "to": "mat1/parcial-1",
                "status": "added", "support": { "current": 0, "accepted": 0, "verified": 0 } },
  "support": { "current": 0, "accepted": 0, "verified": 0 }, "verified": false,
  "note": { "path": "Kortex/mat1/Grafo/integrales-<hash>.md", "status": "created" },
  "link_note": "Cursos/Parcial 1.md",
  "graph_style": "updated"
}
```

What it does, in order. Any error before step 4 writes nothing:
1. **Validates** the arguments and SQLite state. An existing key must have the same
   kind and title (`knowledge_add` never retitles or retypes) and no source evidence.
   An existing relation with source evidence is refused too.
2. **Finds the `link_to` note:** the one `.md` file in the Obsidian vault whose
   frontmatter has `kortex_id` equal to `link_to`, written either plain
   (`kortex_id: mat1/parcial-1`) or quoted (`kortex_id: "mat1/parcial-1"`, as this tool
   writes). Only top-level keys in a frontmatter that starts the file and closes within
   its first 8 KiB are read. Hidden files and folders (`.obsidian`, `.trash`, …),
   symlinks and non-`.md` files are skipped. The lookup reads at most 50,000 notes.
   No match, several matches, or a path that can't be written safely inside `[[…]]`
   (`[ ] | # ^ \`) is an error.
3. **Checks the note** under `Kortex/<VAULT>/Grafo/`. Its filename uses the last
   segment of the key and the first 16 hex digits of its SHA-256. The file must be
   missing or hold exactly the bytes this call would write. An edited or human note at
   that path is a conflict, so human edits are kept. `graph.json` must be readable.
4. **Records** the entity and the relation in one SQLite transaction through the same
   validation as `knowledge import` (no evidence, additions only, checked
   again under the write lock). A relation that already exists is left as is.
5. **Publishes** the note without ever overwriting (temporary file + no-clobber
   rename) and adds only the `tag:#kortex/aporte` color group to `graph.json` (sizes,
   other groups and settings are kept).

The note has frontmatter `kortex_id` (the key, YAML-quoted), `kortex_vault`,
`kortex_entity_kind` and tag `kortex/aporte`. The body has the escaped title as a
heading, the key and kind, `Estado: sin evidencia verificada`, and, with a link,
`- <relation_kind> → [[<path of the link_to note>]] (<link_to>), sin evidencia
verificada`. The wikilink is relative to the vault root. All user text is escaped
(YAML quoting in the frontmatter, Markdown escaping in the body).

**Reruns and failures:** repeating a call with the same arguments reports
`unchanged` everywhere and writes nothing. If step 5 fails after the commit, the result
is a tool error that starts with `saved in SQLite but NOT published to Obsidian`, names
the key, and claims nothing for the note. Fix the cause and repeat the same call: the
SQLite part is a no-op and the missing note is written. A call whose note differs from
an existing one (for example the same key with a different `link_to`) is refused before
writing; add that relation another way. There is no delete, move, rename, evidence
declaration or review, arbitrary path, or batch import over MCP. Authored Markdown and
editable links are only for managed notes (next section).

**Workflow from Claude Code:** ask in plain words, e.g. *agregá "Integrales" al grafo
como tema, parte del Parcial 1*. The agent can use `knowledge_search` to find the
existing key (`mat1/parcial-1`), then call `knowledge_add` with the key, kind and title
you agreed on. The new note appears in Obsidian under `Kortex/mat1/Grafo/`, linked to
the `Parcial 1` note in the graph view (reopen the vault to see the new color group).

`knowledge_add` refuses keys of managed notes (use `knowledge_note_put`) and archived
`link_to` entities.

### Managed notes (`knowledge_note_get` / `_put` / `_publish`)

On the same write binding, an agent can keep **editable, versioned notes** that Kortex
owns: one entity in the vault's graph, with authored Markdown, several typed links to
other entities, and one Obsidian note under `<OBSIDIAN_VAULT>/Kortex/<VAULT>/Notas/`.
SQLite holds every revision; the Obsidian note shows the latest one. Legacy notes
(academic map notes, your own notes) can be link targets but are never edited, adopted
or replaced, and a new incoming link never changes their bytes.

**`knowledge_note_put`** (`readOnlyHint: false`, `destructiveHint: true`; no other
arguments accepted):
- `vault` (must be the bound vault), `key` (1–256 bytes, same rules as
  `knowledge import`).
- `expected_revision`: `0` creates; otherwise the note's **latest** revision (from
  `knowledge_note_get`). Anything else is refused as stale and writes nothing
  (`stale expected_revision N: note … is at revision M …`). Exception: repeating
  exactly the call that produced the latest revision (same `expected_revision`, same
  resulting content) is a no-op reported `unchanged`, so retrying after a lost reply
  is safe.
- `kind` (required to create; immutable afterwards), `title` (≤ 1024 characters),
  `markdown` (≤ 65,536 bytes, LF line ends, no control characters except tab):
  required to create; omitted on an update, they keep the latest revision's value.
- `links`: the **complete** outgoing list, at most 32 `{ "kind": …, "to": … }` with
  distinct pairs. Omitted on an update: unchanged. Each `to` must be an existing,
  non-archived entity other than the note itself, with a note in Obsidian: a managed
  note's own path, or else the one note whose frontmatter has that `kortex_id` (same
  lookup as `knowledge_add`). Pairs no longer listed are unlinked.
- `archived`: `true` archives, `false` restores (see below).

What a put does, in order:
1. Validates the arguments, the revision, every link target and, for a creation, that
   the key is new (no existing entity) and that no note in the Obsidian vault already
   has `kortex_id: <key>` and nothing exists at the note's path. Any refusal writes
   nothing.
2. Commits in one immediate SQLite transaction (the revision is checked again under the
   write lock): the entity (title kept in sync), one new immutable revision (title,
   Markdown, archive flag, link list, origin `user-requested`, timestamp), and the
   relation changes: new links are inserted (`managed = 1`) or reactivated; dropped
   ones get `retired_at` (rows and any evidence are kept). A relation that already
   exists outside the note (from `knowledge import`/`knowledge_add`) is never taken
   over: the put is refused. No evidence is written: the content is user-requested,
   never verified (`verified: false`, support unchanged).
3. Publishes (see below) and reports the result in `note`.

Result: `key`, `kind`, `title`, `revision`, `status` (`created`, `updated`,
`unchanged`), `archived`, `links`, `links_added`, `links_retired`, `origin`,
`verified: false`, and

```json
"note": { "path": "Kortex/mat1/Notas/repaso-<16 hex>.md", "status": "published",
          "revision": 3, "published_revision": 3, "file": "updated", "error": null }
```

The path comes from the key (last segment + first 16 hex digits of its SHA-256), is
fixed at creation and never changes with titles or revisions. No path, SQL or file
content is ever taken from tool arguments.

**Publication.** Under the SQLite write lock (so concurrent sessions publish one at a
time and an older revision can never overwrite a newer one), the **latest** revision is
rendered and written:
- missing file: created with the no-clobber publication of `obsidian export` (also when
  you deleted it by hand); identical bytes: `unchanged`;
- the exact bytes Kortex last published there (SHA-256 kept in `kg_notes`): replaced
  atomically (temporary file + rename, permissions kept), only if still unchanged right
  before the rename;
- anything else (your edit, a symlink, a non-regular file), or a link target note that
  can't be resolved: the file is left untouched, `note.status` is `pending`,
  `note.file` is `null`, and `note.error` starts with
  `saved in SQLite as revision N but NOT published to Obsidian: …`.

The tool call still succeeds after the commit (the new `revision` is needed for the
next put); check `note.status`. A process killed between the file write and the SQLite
record is completed by the next publication (identical bytes are recognized).
**`knowledge_note_publish`** (`vault`, `key`) retries from the latest SQLite state and
returns `revision` and the same `note` object. To resolve a conflict: move your text to
your own note, then delete the managed file or restore its last published bytes, and
call `knowledge_note_publish`. Kortex never reads Obsidian edits back into SQLite.

The note: frontmatter `kortex_id` (YAML-quoted key), `kortex_vault`,
`kortex_entity_kind`, `kortex_revision`, `kortex_origin: user-requested`, tags
`kortex/aporte` (the `knowledge_add` color group, if present) and `kortex/nota`;
the escaped title as heading; a callout saying it is managed by Kortex, user-requested
and without verified evidence; the authored Markdown as is; and `## Relaciones` with
one `- <kind> → [[<target note path>]] (<key>)` per link. `graph.json` is not touched.

**Archive and recovery.** `archived: true` (with `links` omitted or `[]`) is refused
while any active entity links to the note (the error lists them; unlink them first).
Otherwise it records a revision that retires the note's own relations, marks the entity
archived (left out of `knowledge_search` and of relations in `knowledge_get`), and
withdraws its Markdown from Obsidian after checking the last published fingerprint.
Every earlier revision stays readable in SQLite. `archived: false` with the wanted
`links` restores it as a new
revision (the same relation rows are reactivated) and republishes the full note.

**`knowledge_note_get`** (`vault`, `key`, optional `revision` ≥ 1; never writes, any
vault): `title`, `kind`, `revision`, `latest_revision`, `current`, `markdown`, the
`links` of that revision, `archived` (that revision), `entity_archived` (now),
`origin`, `created_at` (unix seconds), `verified: false`, and `note` (`path`, `status`
from the last recorded publication, `revision`, `published_revision`). Use
`knowledge_get` for relations and evidence. Keys that aren't managed notes are an
error.

**Workflow from Claude Code:** *creá una nota de repaso del Parcial 1 que enlace
Derivadas e Integrales*: the agent finds the keys with `knowledge_search`, calls
`knowledge_note_put` with `expected_revision: 0`, and later edits with the revision
returned by `knowledge_note_get`.

### Errors

The session keeps serving after any of these:

| Case | Response |
|---|---|
| Bad `search` arguments (missing/blank `query`, `query` over 512 characters, missing `vault`, `limit` not an integer from 1 to 20 including `null`, unknown key) | Tool result with `isError: true` and a short text message such as `error: \`limit\` must be an integer from 1 to 20`. Messages never echo the arguments. |
| Any argument to `list_vaults`, or `arguments` present but not an object (`null`, array, string) on either tool | Tool result with `isError: true`, e.g. `error: unknown argument \`unexpected\`; list_vaults takes no arguments` |
| Vault does not exist or name is invalid | Tool result with `isError: true`, e.g. `error: vault "nope" not found in …` |
| `knowledge_get` with an unknown key; bad `knowledge_search` / `knowledge_get` arguments | Tool result with `isError: true`, e.g. `error: entity "mat1/x" not found in vault "mat1"; use knowledge_search` |
| `knowledge_add` refused (other vault, invalid or changed entity, missing or ambiguous `link_to` note, note conflict) | Tool result with `isError: true`; nothing was written |
| `knowledge_add` saved in SQLite but the note failed | Tool result with `isError: true`: `error: saved in SQLite but NOT published to Obsidian: …`; repeat the same call |
| `knowledge_add` on a server without a write binding | JSON-RPC error `-32602` (`unknown tool: knowledge_add (this server is read-only; …)`) |
| `knowledge_note_put` refused (other vault, stale or unknown revision, changed kind, existing key or note, invalid or missing link target, archive with incoming links, limits) | Tool result with `isError: true`; nothing was written |
| `knowledge_note_put` / `knowledge_note_publish` saved but not published | Successful result with `note.status: "pending"` and `note.error`; resolve, then `knowledge_note_publish` |
| `knowledge_note_*` on a server without a write binding | JSON-RPC error `-32602` (`unknown tool: … (this server is read-only; …)`) |
| Unknown tool name, or `tools/call` without `name` | JSON-RPC error `-32602` |
| Unknown method | JSON-RPC error `-32601` |
| Line that is not JSON / not UTF-8 | JSON-RPC error `-32700`, `id: null` |
| Batch (array), missing `"jsonrpc": "2.0"`, null or non-scalar `id` | JSON-RPC error `-32600` |

### Automatic registration in Claude Code

After a **successful** `kortex build` or `kortex obsidian graph`, Kortex makes sure
Claude Code knows the local MCP server for the data directory it used. It runs the
official Claude Code CLI, never writes Claude's configuration itself, calls no model,
uses no network, and doesn't start a session:

```sh
claude mcp add --scope user --transport stdio <NAME> -- <ABS_KORTEX> --data-dir <ABS_DATA_DIR> mcp
```

- **Paths:** `<ABS_KORTEX>` is the canonical path of the `kortex` binary that is
  running, and `<ABS_DATA_DIR>` the canonical data directory. They are passed as
  separate arguments, so spaces are kept.
- **One server per data directory:** `list_vaults` exposes every vault in it, so later
  vaults in the same directory need no new entry. `<NAME>` is `kortex-` plus 12 hex
  characters of the SHA-256 of `<ABS_DATA_DIR>`, the same on every run.
- **Reruns:** before running `claude`, Kortex reads (never writes) the user-scope
  `mcpServers` in Claude Code's user config, `$CLAUDE_CONFIG_DIR/.claude.json` or else
  `~/.claude.json`. A stdio entry with an available `kortex` binary and `… mcp` for the same
  data directory (`--data-dir DIR`, `--data-dir=DIR`, `env.KORTEX_DATA_DIR`, or no
  directory when this is the default one) counts as registered, whatever its name (for
  example a manually added `kortex` or `kortex-mat1-parcial-1`). Then nothing is run:
  `mcp: Kortex MCP server "<name>" is already registered for this data directory`.
- **Conflicts and concurrent runs:** an existing entry named `<NAME>` that serves
  something else is left unchanged (warning). Concurrent runs target the same name; if
  `claude mcp add` fails because another run registered it first, the config is read
  again and the entry is reported as already registered.
- **Failures never fail the publication:** a missing `claude` on `PATH`, an unreadable
  or invalid config, a failing or hanging (60 s) `claude mcp add` only print
  `warning: Kortex MCP server not registered in Claude Code: <reason>` on stderr. The
  notes and `graph.json` stay published, and the exit code is unchanged. Kortex doesn't
  print the config's contents or `claude`'s output, only its exit status.
- **Opt out:** `--no-mcp` on `build` or `obsidian graph` skips all of this (Claude's
  config is not even read).
- **Scope and access:** user scope makes the server available to Claude Code in every
  project of this OS user. It is a local process started by Claude Code on demand,
  with read-only access (`list_vaults`, `search`, `knowledge_search`,
  `knowledge_get`) to the vaults in that data directory; nothing listens on the
  network. The registered command never has `--write-vault`. Remove it with
  `claude mcp remove --scope user <NAME>`.
- **Sessions:** Claude Code reads MCP servers when a session starts. Start a new
  session (or restart the running one) to see `<NAME>` in `/mcp`. If you move or
  rebuild `kortex` to another path, remove the entry and rerun, or add it by hand.

### Using it from Claude Code (one session, no permanent config)

Build the binary (`cargo build --release`, or use `target/debug/kortex` after
`cargo build`), ingest with the CLI, then put this in a file outside the repository, for
example `/tmp/kortex-mcp.json`. Use absolute paths:

```json
{
  "mcpServers": {
    "kortex": {
      "type": "stdio",
      "command": "/home/me/Dev/kortex/target/release/kortex",
      "args": ["--data-dir", "/home/me/.local/share/kortex", "mcp"]
    }
  }
}
```

Start a session that loads only this server:

```sh
claude --mcp-config /tmp/kortex-mcp.json --strict-mcp-config
```

Inside the session, `/mcp` should show `kortex` with the tools `list_vaults`,
`search`, `knowledge_search` and `knowledge_get`.

To let that session add items to one vault, give the write binding in `args` (absolute
paths; the Obsidian folder must already contain `.obsidian`):

```json
"args": ["--data-dir", "/home/me/.local/share/kortex", "mcp",
         "--write-vault", "mat1", "--obsidian", "/home/me/Obsidian/MAT1"]
```

The connected server then exposes `knowledge_add` in Claude Code. Remove both
options to go back to read-only.

To check the server by hand, without Claude:

```sh
printf '%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"manual","version":"0"}}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search","arguments":{"vault":"mat1","query":"momento de inercia"}}}' \
  | ./target/release/kortex --data-dir ~/.local/share/kortex mcp
```

## Layout

```
src/main.rs    CLI parsing and output only
src/mcp.rs     MCP server on stdio (read tools; knowledge_add only with a write binding)
src/knowledge_note.rs  knowledge_add: binding checks, kortex_id lookup, Grafo note
src/managed_note.rs  knowledge_note_get/_put/_publish: revisions, typed links, archive, conditional publication
src/obsidian.rs  one generated note: rendering, file:// URLs, never-overwrite write
src/obsidian_map.rs  recipe-driven map/topic/guide notes, graph.json color groups
src/obsidian_link.rs  `obsidian link-ids`: reviewed plan binding those notes to entities by kortex_id
examples/      sample recipe (project-handbook.json)
src/build.rs   `kortex build`: path checks, ingest, automatic path-based Obsidian view
src/claude_mcp.rs  post-publication `claude mcp add` (user scope), read-only config check
src/detail.rs  `build --detail types`: hash check, name resolution, per-type notes
src/csharp.rs  C# declarations and type references from the Tree-sitter syntax tree
src/delphi.rs  Delphi unit/uses/class lexer
src/vault.rs   data dir resolution, vault create/open/list
src/ingest.rs  read-only discovery, exclusions, hashing, dispatch by file type
src/pdf.rs     per-page PDF text extraction via pdftotext
src/chunk.rs   deterministic line-preserving chunking
src/store.rs   SQLite schema + migrations, transactional replace, FTS5 search
src/knowledge.rs  entities, relations, evidence, and JSON batch import
tests/cli.rs   end-to-end tests for .txt/.md (each command runs as a separate process)
tests/pdf.rs   end-to-end PDF tests (tiny PDFs generated in the test; needs pdftotext)
tests/code.rs  `ingest --code`: C#/Delphi line citations, Windows-1252, bin/obj, reruns
tests/knowledge_import.rs  CLI batch import, idempotency, validation, stale evidence
tests/build.rs `kortex build`: one-shot flow, map links, colors, reruns, rejected destinations
tests/build_detail.rs  `--detail types`: partial, ambiguity, comments/literals, inheritance, uses
tests/mcp.rs   MCP session against `kortex mcp` as a separate process (needs pdftotext)
tests/mcp_knowledge.rs  knowledge_search/get, write binding, knowledge_add reruns and conflicts
tests/mcp_notes.rs  managed notes: v3 vault + dry run, sessions, revisions, links, conflicts, archive
tests/obsidian.rs  Obsidian export: encoded links, locators, reproducibility, protection
tests/obsidian_graph.rs  Obsidian graph: links resolve both ways, validation, style merge
tests/obsidian_link.rs  link-ids: dry run, apply, reruns, stale/forged plans, conflicts, knowledge_add
tests/mcp_register.rs  MCP registration via a fake `claude` and a temporary config (Unix)
tests/common/  shared fixtures (minimal PDF builder, Windows-1252 Delphi unit)
```

## Known limitations (this slice)

- PDFs without a text layer (scans) are reported, not indexed: no OCR yet.
- PDF formulas lose their layout. Searching by words works; searching by formula
  shape doesn't.
- A PDF that changes after Kortex read it is indexed as it was read. The next ingest
  sees the new hash and replaces it.
- Files deleted or newly excluded after ingestion stay in the vault (no pruning yet).
- `kortex build` never updates a generated note in place: when the sources change, the
  old `Kortex/<VAULT>/` folder has to be removed by hand before the view can be
  regenerated.
- `.txt`/`.md` files that aren't UTF-8 are rejected, not transcoded. Only `--code`
  formats have the Windows-1252 fallback. UTF-16 code files are rejected. Other code
  pages (CP850, ISO-8859-15, …) are not detected: they are decoded as Windows-1252, so
  some non-ASCII letters may come out as different characters (line numbers stay exact).
- Search is lexical only (FTS5/BM25), with no stemming: `derivada` does not match `derivadas`.
- No JSON output yet. The text format above is the current interface.
- Managed notes are projected one way (SQLite → Obsidian). Edits made in Obsidian are
  never read back; they only block publication (`pending`) until resolved by hand. A
  `pending` state is detected when Kortex publishes; `knowledge_note_get` reports the
  last recorded state and doesn't inspect the file.
- A legacy link target note that is moved or renamed in Obsidian keeps resolving by its
  `kortex_id`, but the managed note's wikilink is only updated at its next publication.
  If the target's `kortex_id` is removed or duplicated, that publication stays
  `pending` until the lookup resolves again.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
