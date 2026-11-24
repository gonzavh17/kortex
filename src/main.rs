use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use kortex::ingest::{self, IngestOptions};
use kortex::{build, claude_mcp, knowledge, knowledge_note, mcp, obsidian, obsidian_link, obsidian_map, store, vault};

/// Kortex: local-first knowledge engine for AI agents.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Directory holding all vaults [default: OS user data dir, e.g. ~/.local/share/kortex]
    #[arg(long, global = true, env = "KORTEX_DATA_DIR", value_name = "DIR")]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage vaults
    Vault {
        #[command(subcommand)]
        command: VaultCommand,
    },
    /// Ingest .txt, .md and .pdf files from a folder (recursive, read-only)
    Ingest {
        /// Vault name
        vault: String,
        /// Folder to ingest
        path: PathBuf,
        /// Skip a file or directory (repeatable; relative to PATH unless absolute)
        #[arg(long, value_name = "PATH")]
        exclude: Vec<PathBuf>,
        /// Also ingest source code as text (.cs .csproj .sln .pas .dpr .dfm
        /// .scons .bpg; UTF-8, else Windows-1252) and skip bin/ and obj/
        #[arg(long)]
        code: bool,
    },
    /// Create or reuse a vault, ingest a folder into it (as `ingest`), and
    /// write an automatic path-based Obsidian view of what was ingested
    Build {
        /// Vault name (created if it does not exist)
        vault: String,
        /// Folder to ingest
        source: PathBuf,
        /// Obsidian folder for the generated notes (created if missing; must be outside SOURCE)
        #[arg(long, value_name = "OBSIDIAN_DIR")]
        obsidian: PathBuf,
        /// Skip a file or directory (repeatable; relative to SOURCE unless absolute)
        #[arg(long, value_name = "PATH")]
        exclude: Vec<PathBuf>,
        /// Also ingest source code (same as `ingest --code`)
        #[arg(long)]
        code: bool,
        /// Also set node/link sizes in .obsidian/graph.json (missing Kortex
        /// color groups are always added)
        #[arg(long)]
        style_graph: bool,
        /// Do not register the Kortex MCP server in Claude Code (user scope)
        #[arg(long)]
        no_mcp: bool,
        /// Also write detail notes: `types` = one note per C# type and per
        /// Delphi unit/class, plus an index (requires --code)
        #[arg(long, value_enum, value_name = "LEVEL", requires = "code")]
        detail: Option<DetailLevel>,
        /// Node and link size written by --style-graph [default: normal]
        #[arg(long, value_enum, value_name = "SIZE", requires = "style_graph")]
        graph_size: Option<GraphSizeArg>,
    },
    /// Search a vault and print cited excerpts
    Search {
        /// Vault name
        vault: String,
        /// Search terms (all must match)
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
        /// Maximum number of results
        #[arg(short = 'n', long, default_value_t = 10,
              value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// Serve vault search and knowledge reads over MCP on stdio (stdout:
    /// protocol only). Read-only unless --write-vault and --obsidian are given
    Mcp {
        /// Enable `knowledge_add` for this one vault (requires --obsidian)
        #[arg(long, value_name = "VAULT", requires = "obsidian")]
        write_vault: Option<String>,
        /// Root of the Obsidian vault (with a .obsidian folder) that receives
        /// the notes of `knowledge_add` (requires --write-vault)
        #[arg(long, value_name = "VAULT_DIR", requires = "write_vault")]
        obsidian: Option<PathBuf>,
    },
    /// Obsidian-compatible Markdown output
    Obsidian {
        #[command(subcommand)]
        command: ObsidianCommand,
    },
    /// Persisted knowledge: entities, relations and source evidence
    Knowledge {
        #[command(subcommand)]
        command: KnowledgeCommand,
    },
}

#[derive(Subcommand)]
enum KnowledgeCommand {
    /// Record a reviewed JSON batch in an existing vault, atomically.
    /// Sources must already be indexed (`kortex ingest`); nothing is ingested here.
    Import {
        /// Vault name
        vault: String,
        /// Batch JSON (entities, relations, evidence)
        #[arg(value_name = "BATCH.json")]
        batch: PathBuf,
    },
}

#[derive(Subcommand)]
enum ObsidianCommand {
    /// Write one generated note listing the vault's sources and quick links.
    /// Never overwrites: an existing file must already hold identical content.
    Export {
        /// Vault name
        vault: String,
        /// Note to create, e.g. ~/vaults/MAT1/Integrales.md (title = file name)
        #[arg(long, value_name = "NOTE.md")]
        output: PathBuf,
        /// Query whose first search hit becomes a quick link (repeatable)
        #[arg(long = "highlight", value_name = "QUERY")]
        highlights: Vec<String>,
    },
    /// Write linked map, topic and guide notes from a curated JSON recipe
    /// into <OUTPUT>/Kortex/<map title>/. Never overwrites existing notes.
    Graph {
        /// Vault name
        vault: String,
        /// Recipe JSON (map title, guides, topics with guide/page references)
        #[arg(long, value_name = "RECIPE.json")]
        map: PathBuf,
        /// Root folder of the Obsidian vault
        #[arg(long, value_name = "OBSIDIAN_VAULT")]
        output: PathBuf,
        /// Also set node/link sizes in .obsidian/graph.json (missing Kortex
        /// color groups are always added)
        #[arg(long)]
        style_graph: bool,
        /// Do not register the Kortex MCP server in Claude Code (user scope)
        #[arg(long)]
        no_mcp: bool,
    },
    /// Bind the existing map/topic/guide notes of a recipe to existing
    /// entities by inserting one `kortex_id` frontmatter line. Without
    /// --apply: print a JSON plan on stdout and write nothing
    LinkIds {
        /// Vault name (entities `<VAULT>/<recipe id>`)
        vault: String,
        /// Recipe JSON the notes were generated from
        #[arg(long, value_name = "RECIPE.json")]
        recipe: PathBuf,
        /// Root folder of the Obsidian vault
        #[arg(long, value_name = "OBSIDIAN_VAULT")]
        output: PathBuf,
        /// Existing entity key for the map note (e.g. mat1/curso)
        #[arg(long, value_name = "KEY")]
        map_key: String,
        /// Apply this reviewed plan (as printed by the dry run)
        #[arg(long, value_name = "PLAN.json")]
        apply: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum DetailLevel {
    /// One note per C# type and per Delphi unit and class
    Types,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum GraphSizeArg {
    /// Same sizes as `obsidian graph`
    Normal,
    /// Bigger nodes and links, for graphs with many notes
    Large,
}

#[derive(Subcommand)]
enum VaultCommand {
    /// Create a new empty vault
    Create { name: String },
    /// Migrate a vault to the current schema. With --dry-run: open it
    /// read-only, migrate an in-memory copy, print a JSON report, write nothing
    Migrate {
        name: String,
        /// Rehearse on an in-memory copy; the vault is never written
        #[arg(long)]
        dry_run: bool,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let data_dir = vault::resolve_data_dir(cli.data_dir)?;
    match cli.command {
        Command::Vault { command: VaultCommand::Create { name } } => {
            let dir = vault::create(&data_dir, &name)?;
            println!("created vault {name:?} at {}", dir.display());
        }
        Command::Vault { command: VaultCommand::Migrate { name, dry_run } } => {
            let db = vault::existing_db(&data_dir, &name)?;
            if dry_run {
                let p = store::preview_migration(&db)?;
                let tables: serde_json::Map<String, serde_json::Value> = p
                    .tables
                    .iter()
                    .map(|(t, before, after)| (t.to_string(), serde_json::json!({ "before": before, "after": after })))
                    .collect();
                let ok = p.integrity == "ok" && p.foreign_key_violations == 0;
                let report = serde_json::json!({
                    "vault": name,
                    "database": db.display().to_string(),
                    "dry_run": true,
                    "written": false,
                    "from_version": p.from_version,
                    "to_version": p.to_version,
                    "tables": tables,
                    "integrity_check": p.integrity,
                    "foreign_key_violations": p.foreign_key_violations,
                    "ok": ok,
                });
                println!("{}", serde_json::to_string_pretty(&report)?);
                eprintln!("dry run: the vault was opened read-only and migrated only in memory; nothing was written");
                if !ok {
                    return Ok(ExitCode::from(2));
                }
            } else {
                let from = store::Store::version_at(&db)?;
                vault::open(&data_dir, &name)?;
                let to = store::Store::version_at(&db)?;
                if from == to {
                    println!("vault {name:?} is already at schema version {to}; nothing was written");
                } else {
                    println!("migrated vault {name:?} from schema version {from} to {to}");
                }
            }
        }
        Command::Ingest { vault: name, path, exclude, code } => {
            let mut store = vault::open(&data_dir, &name)?;
            let r = ingest::ingest_dir(&mut store, &path, &IngestOptions { excludes: exclude, code })?;
            print_ingest(&name, &r, store.counts()?);
            if !r.errors.is_empty() {
                return Ok(ExitCode::from(2));
            }
        }
        Command::Build { vault: name, source, obsidian, exclude, code, style_graph, no_mcp, detail, graph_size } => {
            let paths = build::check_paths(&name, &source, &data_dir, &obsidian)?;
            let graph_size = match graph_size {
                Some(GraphSizeArg::Large) => build::GraphSize::Large,
                Some(GraphSizeArg::Normal) | None => build::GraphSize::Normal,
            };
            let opts = build::BuildOptions {
                excludes: exclude,
                code,
                style_graph,
                detail: matches!(detail, Some(DetailLevel::Types)),
                graph_size,
            };
            let r = build::run(&name, &paths, &opts)?;
            let vault_dir = vault::vault_dir(&paths.data_dir, &name);
            if r.vault_created {
                println!("created vault {name:?} at {}", vault_dir.display());
            } else {
                println!("using vault {name:?} at {}", vault_dir.display());
            }
            print_ingest(&name, &r.ingest, r.counts);
            match r.view {
                build::ViewState::Written(v) => {
                    println!(
                        "obsidian view of {name:?}: {} notes ({} projects, {} folder groups, {} sources) in {}",
                        v.published.notes.len(),
                        v.projects,
                        v.folders,
                        v.sources,
                        v.dir.display()
                    );
                    if let Some(d) = &v.detail {
                        println!(
                            "detail: {} C# types ({} classes), {} Delphi units, {} Delphi classes; {} links; \
                             omitted references: {} ambiguous, {} not in the index",
                            d.cs_types, d.cs_classes, d.delphi_units, d.delphi_classes, d.links, d.ambiguous, d.unresolved
                        );
                        if d.syntax_errors > 0 {
                            println!("detail: {} C# file(s) had syntax errors; unparsable parts were skipped", d.syntax_errors);
                        }
                    }
                    print_notes(&v.published.notes);
                    print_style(&v.published.style);
                    if !no_mcp {
                        register_mcp(&paths.data_dir);
                    }
                }
                build::ViewState::SkippedIngestErrors => {
                    println!(
                        "obsidian view of {name:?}: not written, because ingestion reported {} error(s). \
                         The index is updated for the other files. Fix or --exclude the files above \
                         and rerun the same command",
                        r.ingest.errors.len()
                    );
                    return Ok(ExitCode::from(2));
                }
                build::ViewState::Failed(e) => {
                    eprintln!("error: obsidian view not written: {e:#}");
                    eprintln!(
                        "note: the index of vault {name:?} is up to date (search and MCP already see it); \
                         only the Obsidian view is incomplete. Notes already present were kept. Resolve \
                         the problem above and rerun the same command: unchanged sources are not reindexed"
                    );
                    return Ok(ExitCode::FAILURE);
                }
            }
        }
        Command::Search { vault: name, query, limit } => {
            let store = vault::open(&data_dir, &name)?;
            let hits = store.search(&query.join(" "), limit as usize)?;
            if hits.is_empty() {
                println!("no results");
            }
            for (i, h) in hits.iter().enumerate() {
                println!("[{}] {}", i + 1, h.citation());
                for line in h.excerpt.lines() {
                    println!("    {line}");
                }
                println!();
            }
        }
        Command::Obsidian {
            command: ObsidianCommand::Export { vault: name, output, highlights },
        } => {
            let store = vault::open(&data_dir, &name)?;
            let r = obsidian::export(&store, &name, &output, &highlights)?;
            match r.outcome {
                obsidian::Outcome::Created => println!(
                    "created {} ({} sources, {} quick links)",
                    output.display(),
                    r.sources,
                    highlights.len()
                ),
                obsidian::Outcome::Unchanged => println!(
                    "unchanged: {} already has this exact content; nothing written",
                    output.display()
                ),
            }
            for q in &r.missing {
                println!("quick link {q:?}: no result in vault {name:?}");
            }
        }
        Command::Obsidian {
            command: ObsidianCommand::Graph { vault: name, map, output, style_graph, no_mcp },
        } => {
            let store = vault::open(&data_dir, &name)?;
            let r = obsidian_map::generate(&store, &name, &map, &output, style_graph)?;
            println!(
                "map {:?} from vault {name:?}: {} notes ({} topics, {} guides, {} topic-guide links) in {}",
                r.title,
                r.notes.len(),
                r.topics,
                r.guides,
                r.links.len(),
                output.display()
            );
            print_notes(&r.notes);
            for l in &r.links {
                let page = l.page.map(|p| format!(" (page {p})")).unwrap_or_default();
                println!("link      {:?} -> {:?}{page}", l.topic, l.guide);
            }
            print_style(&r.style);
            if !no_mcp {
                register_mcp(&data_dir);
            }
        }
        Command::Obsidian {
            command: ObsidianCommand::LinkIds { vault: name, recipe, output, map_key, apply },
        } => {
            let req = obsidian_link::Request {
                data_dir: &data_dir,
                vault: &name,
                recipe: &recipe,
                obsidian: &output,
                map_key: &map_key,
            };
            match apply {
                None => {
                    let r = obsidian_link::plan(&req)?;
                    println!("{}", serde_json::to_string_pretty(&r.plan)?);
                    eprintln!("dry run: nothing was written");
                    if !r.ready {
                        eprintln!(
                            "the plan has conflicts or entries awaiting confirmation; --apply refuses it \
                             until they are resolved (see \"conflicts\" and \"confirmed\")"
                        );
                        return Ok(ExitCode::from(2));
                    }
                    eprintln!("review the plan, save it outside the Obsidian vault, then rerun with --apply PLAN.json");
                }
                Some(plan) => {
                    let r = obsidian_link::apply(&req, &plan)?;
                    println!("{}", serde_json::to_string_pretty(&r.report)?);
                    if let Some(e) = r.error {
                        eprintln!("error: {e:#}");
                        eprintln!("note: the report above lists the notes written; rerun the same command to complete");
                        return Ok(ExitCode::FAILURE);
                    }
                }
            }
        }
        Command::Knowledge { command: KnowledgeCommand::Import { vault: name, batch } } => {
            let text = std::fs::read_to_string(&batch)
                .with_context(|| format!("reading batch {}", batch.display()))?;
            let parsed = knowledge::parse_batch_json(&text)
                .with_context(|| format!("invalid batch {}", batch.display()))?;
            let mut store = vault::open(&data_dir, &name)?;
            let r = store
                .record_knowledge(&parsed)
                .with_context(|| format!("batch {} rejected; no knowledge records were written", batch.display()))?;
            println!(
                "imported into {name:?}: {} registered ({} entities, {} relations, {} evidence), \
                 {} updated ({} entity titles, {} evidence reviews), {} unchanged",
                r.entities_added + r.relations_added + r.evidence_added,
                r.entities_added,
                r.relations_added,
                r.evidence_added,
                r.entities_updated + r.evidence_updated,
                r.entities_updated,
                r.evidence_updated,
                r.unchanged
            );
        }
        Command::Mcp { write_vault, obsidian } => {
            // stdout belongs to the protocol; diagnostics go to stderr.
            let server = match (write_vault, obsidian) {
                (Some(name), Some(dir)) => {
                    // Checked once, before serving: a bad binding never starts a server.
                    let binding = knowledge_note::WriteBinding::new(&data_dir, &name, &dir)
                        .context("kortex mcp: write binding rejected; the server was not started")?;
                    eprintln!(
                        "kortex mcp: knowledge_add enabled for vault {name:?}, notes in {}",
                        binding.obsidian().display()
                    );
                    mcp::Server::with_write(&data_dir, binding)
                }
                _ => mcp::Server::new(&data_dir),
            };
            eprintln!("kortex mcp: serving {} on stdio", data_dir.display());
            mcp::serve_server(&server, std::io::stdin().lock(), std::io::stdout().lock())?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn print_ingest(name: &str, r: &ingest::IngestReport, (sources, chunks): (u64, u64)) {
    for (p, msg) in &r.errors {
        eprintln!("error: {}: {msg}", p.display());
    }
    if r.windows_1252 > 0 {
        println!("code: {} file(s) not valid UTF-8, decoded as Windows-1252", r.windows_1252);
    }
    println!(
        "ingested into {name:?}: {} added, {} updated, {} unchanged, {} excluded, {} errors \
         ({} chunks written; vault now has {sources} sources, {chunks} chunks)",
        r.added, r.updated, r.unchanged, r.excluded, r.errors.len(), r.chunks_written
    );
}

fn print_notes(notes: &[(String, obsidian::Outcome)]) {
    for (rel, outcome) in notes {
        let status = match outcome {
            obsidian::Outcome::Created => "created",
            obsidian::Outcome::Unchanged => "unchanged",
        };
        println!("{status:9} {rel}");
    }
}

/// Runs only after a successful publication; never fails the command.
fn register_mcp(data_dir: &Path) {
    match claude_mcp::register(data_dir) {
        Ok(claude_mcp::Registration::Added(server)) => println!(
            "mcp: registered Kortex MCP server {server:?} in Claude Code (user scope); \
             new Claude Code sessions can use it"
        ),
        Ok(claude_mcp::Registration::Existing(server)) => println!(
            "mcp: Kortex MCP server {server:?} is already registered for this data directory \
             (Claude Code user scope)"
        ),
        Err(e) => eprintln!(
            "warning: Kortex MCP server not registered in Claude Code: {e:#}. The Obsidian view \
             was published; register it by hand (README, MCP server) or pass --no-mcp"
        ),
    }
}

fn print_style(style: &Option<(PathBuf, obsidian_map::StyleOutcome)>) {
    if let Some((path, outcome)) = style {
        let status = match outcome {
            obsidian_map::StyleOutcome::Created => "created",
            obsidian_map::StyleOutcome::Updated => "updated",
            obsidian_map::StyleOutcome::Unchanged => "unchanged",
        };
        println!("graph style {status}: {}", path.display());
    }
}
