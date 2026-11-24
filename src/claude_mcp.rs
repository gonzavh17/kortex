//! Register `kortex mcp` as a local stdio MCP server in Claude Code's user
//! scope, after a successful publication (`build`, `obsidian graph`).
//!
//! Kortex never writes Claude Code's configuration itself. It reads the user
//! config (`$CLAUDE_CONFIG_DIR/.claude.json`, else `~/.claude.json`) only to
//! find a Kortex stdio server already serving the same data directory, under
//! any name. Otherwise it runs the official CLI once:
//! `claude mcp add --scope user --transport stdio NAME -- KORTEX --data-dir DIR mcp`
//! with absolute, canonical `KORTEX` and `DIR` passed as separate arguments.
//! `NAME` is derived from `DIR` ([`server_name`]), so every run (also
//! concurrent ones) targets the same entry; an entry with that name that
//! serves something else is left alone. Nothing here calls a model, starts
//! a session or contacts the network.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde_json::{Map, Value};

use crate::ingest::sha256_hex;
use crate::vault;

/// Claude Code CLI, looked up on `PATH`.
pub const CLAUDE_PROGRAM: &str = "claude";
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registration {
    /// `claude mcp add` registered this new server name.
    Added(String),
    /// A server with this name already serves the data directory.
    Existing(String),
}

/// Deterministic server name for a canonical data directory.
pub fn server_name(data_dir: &Path) -> String {
    format!("kortex-{}", &sha256_hex(data_dir.as_os_str().as_encoded_bytes())[..12])
}

/// Claude Code's user config file, if a location can be determined.
pub fn config_path() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(dir) = var("CLAUDE_CONFIG_DIR") {
        return Some(dir.join(".claude.json"));
    }
    let home = if cfg!(windows) { var("USERPROFILE").or_else(|| var("HOME")) } else { var("HOME") };
    home.map(|h| h.join(".claude.json"))
}

/// Make sure one user-scope Kortex server serves `data_dir` (an existing
/// directory). Errors are short and never include the config's contents or
/// the CLI's output.
pub fn register(data_dir: &Path) -> Result<Registration> {
    let data_dir = data_dir
        .canonicalize()
        .map_err(|e| anyhow!("cannot resolve the data directory ({})", e.kind()))?;
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| anyhow!("cannot resolve the kortex executable ({})", e.kind()))?;
    let config = config_path()
        .ok_or_else(|| anyhow!("cannot locate Claude Code's user config (no CLAUDE_CONFIG_DIR or home directory)"))?;
    let name = server_name(&data_dir);
    if let Some(found) = find(&read_servers(&config)?, &name, &data_dir, &exe)? {
        return Ok(Registration::Existing(found));
    }
    match add(&name, &exe, &data_dir) {
        Ok(()) => Ok(Registration::Added(name)),
        Err(e) => {
            // A concurrent run may have registered the same name meanwhile.
            if let Ok(Some(found)) = read_servers(&config).and_then(|s| find(&s, &name, &data_dir, &exe)) {
                return Ok(Registration::Existing(found));
            }
            Err(e)
        }
    }
}

/// User-scope `mcpServers` of the config; a missing file means none.
fn read_servers(config: &Path) -> Result<Map<String, Value>> {
    let bytes = match std::fs::read(config) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => bail!("cannot read {} ({})", config.display(), e.kind()),
    };
    let Ok(Value::Object(mut root)) = serde_json::from_slice::<Value>(&bytes) else {
        bail!("{} is not a JSON object; it was not changed", config.display());
    };
    match root.remove("mcpServers") {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(m)) => Ok(m),
        Some(_) => bail!("\"mcpServers\" in {} is not an object; it was not changed", config.display()),
    }
}

/// The name of a server already serving `data_dir` (preferring `name`), or
/// an error if `name` is taken by an entry that does not.
fn find(servers: &Map<String, Value>, name: &str, data_dir: &Path, exe: &Path) -> Result<Option<String>> {
    if let Some(entry) = servers.get(name) {
        if serves(entry, data_dir, exe) {
            return Ok(Some(name.to_string()));
        }
        bail!("an unrelated MCP server named {name:?} already exists in Claude Code's user config; it was not changed");
    }
    Ok(servers.iter().find(|(_, e)| serves(e, data_dir, exe)).map(|(n, _)| n.clone()))
}

/// A stdio entry running a Kortex binary as `… mcp` on `data_dir`, given as
/// `--data-dir DIR`, `--data-dir=DIR`, `env.KORTEX_DATA_DIR`, or the default.
fn serves(entry: &Value, data_dir: &Path, exe: &Path) -> bool {
    let Some(e) = entry.as_object() else { return false };
    if e.get("type").is_some_and(|t| t != "stdio") {
        return false;
    }
    let Some(cmd) = e.get("command").and_then(Value::as_str) else { return false };
    let args: Vec<&str> = match e.get("args") {
        None => Vec::new(),
        Some(Value::Array(a)) => match a.iter().map(Value::as_str).collect::<Option<Vec<_>>>() {
            Some(v) => v,
            None => return false,
        },
        Some(_) => return false,
    };
    let dir = match args.as_slice() {
        ["mcp"] => None,
        ["--data-dir", dir, "mcp"] | ["mcp", "--data-dir", dir] => Some(*dir),
        [option, "mcp"] | ["mcp", option] => match option.strip_prefix("--data-dir=") {
            Some(dir) => Some(dir),
            None => return false,
        },
        _ => return false,
    };
    let env_dir = e.get("env").and_then(|v| v.get("KORTEX_DATA_DIR")).and_then(Value::as_str);
    let same_data = match dir.or(env_dir) {
        Some(d) => same_dir(Path::new(d), data_dir),
        None => vault::default_data_dir().is_ok_and(|d| same_dir(&d, data_dir)),
    };
    same_data && is_kortex_command(Path::new(cmd), exe)
}

fn is_kortex_command(command: &Path, exe: &Path) -> bool {
    if command.is_absolute() {
        return command.canonicalize().is_ok_and(|path| {
            path == exe
                || (path.is_file()
                    && command.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("kortex")))
        });
    }
    // Relative paths with directories do not work from arbitrary projects.
    // For a bare executable name, confirm that it resolves on this PATH.
    command.components().count() == 1
        && command.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("kortex"))
        && std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|dir| {
                let candidate = dir.join(command);
                dir.is_absolute()
                    && (candidate.is_file()
                        || (cfg!(windows) && candidate.with_extension("exe").is_file()))
            })
        })
}

fn same_dir(candidate: &Path, data_dir: &Path) -> bool {
    candidate.is_absolute() && candidate.canonicalize().unwrap_or_else(|_| candidate.to_path_buf()) == data_dir
}

/// Run `claude mcp add` without a shell, input or echoed output.
fn add(name: &str, exe: &Path, data_dir: &Path) -> Result<()> {
    let mut child = Command::new(CLAUDE_PROGRAM)
        .args(["mcp", "add", "--scope", "user", "--transport", "stdio", name, "--"])
        .arg(exe)
        .arg("--data-dir")
        .arg(data_dir)
        .arg("mcp")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => anyhow!("Claude Code CLI `{CLAUDE_PROGRAM}` not found on PATH"),
            k => anyhow!("cannot run `{CLAUDE_PROGRAM}` ({k})"),
        })?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => bail!("`{CLAUDE_PROGRAM} mcp add` failed ({status})"),
            Ok(None) if start.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("`{CLAUDE_PROGRAM} mcp add` did not finish within {} s", TIMEOUT.as_secs());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => bail!("waiting for `{CLAUDE_PROGRAM}` failed ({})", e.kind()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recognizes_kortex_servers_for_the_same_data_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().canonicalize().unwrap().join("datos con espacios");
        std::fs::create_dir(&data).unwrap();
        let other = tmp.path().canonicalize().unwrap();
        let exe = &std::env::current_exe().unwrap().canonicalize().unwrap();
        let installed = other.join("Kortex.exe");
        std::fs::write(&installed, b"fixture").unwrap();
        let d = data.to_str().unwrap();
        let o = other.to_str().unwrap();
        let yes = [
            json!({ "type": "stdio", "command": exe, "args": ["--data-dir", d, "mcp"] }),
            json!({ "command": exe, "args": ["mcp", format!("--data-dir={d}")], "env": {} }),
            json!({ "command": installed, "args": ["mcp"], "env": { "KORTEX_DATA_DIR": d } }),
            json!({ "command": exe, "args": ["--data-dir", format!("{d}/./"), "mcp"] }),
        ];
        let no = [
            json!({ "type": "http", "url": "https://example.invalid", "command": "kortex", "args": ["--data-dir", d, "mcp"] }),
            json!({ "command": exe, "args": ["--data-dir", o, "mcp"] }),
            json!({ "command": exe, "args": ["--data-dir", d, "search"] }),
            json!({ "command": other.join("missing/kortex"), "args": ["--data-dir", d, "mcp"] }),
            json!({ "command": exe, "args": ["--data-dir", "relativo", "mcp"] }),
            json!({ "command": exe, "args": ["--data-dir", d, 1, "mcp"] }),
            json!("kortex"),
        ];
        for e in &yes {
            assert!(serves(e, &data, exe), "{e}");
        }
        for e in &no {
            assert!(!serves(e, &data, exe), "{e}");
        }

        let name = server_name(&data);
        assert!(name.starts_with("kortex-") && name.len() == 19, "{name}");
        assert_eq!(server_name(&data), name, "deterministic");
        assert_ne!(server_name(&other), name);
        let mut servers = Map::new();
        servers.insert("kortex-mat1-parcial-1".into(), yes[0].clone());
        assert_eq!(find(&servers, &name, &data, exe).unwrap().as_deref(), Some("kortex-mat1-parcial-1"));
        servers.insert(name.clone(), no[1].clone());
        let err = find(&servers, &name, &data, exe).unwrap_err().to_string();
        assert!(err.contains("unrelated MCP server"), "{err}");
        assert_eq!(find(&Map::new(), &name, &data, exe).unwrap(), None);
    }
}
