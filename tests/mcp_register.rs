//! Default MCP registration after `build` / `obsidian graph`, against a fake
//! `claude` CLI. The real Claude Code is never run or read: every process
//! gets a cleared environment whose PATH holds only the fake (or nothing),
//! with temporary HOME and CLAUDE_CONFIG_DIR. Paths contain spaces.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::json;
use tempfile::TempDir;

use kortex::claude_mcp::server_name;

/// Logs its arguments; on success writes the user config the way a real
/// `claude mcp add` would (simplified: one entry, existing ones dropped).
const FAKE_CLAUDE: &str = r#"#!/bin/sh
for a in "$@"; do printf '%s\n' "$a" >> "$FAKE_CLAUDE_LOG"; done
printf '%s\n' '--end--' >> "$FAKE_CLAUDE_LOG"
if [ -n "$FAKE_CLAUDE_FAIL" ]; then
  echo "oauth token=fake-secret-123" >&2
  exit 3
fi
printf '{"mcpServers":{"%s":{"type":"stdio","command":"%s","args":["--data-dir","%s","mcp"],"env":{}}}}\n' "$7" "$9" "${11}" > "$CLAUDE_CONFIG_DIR/.claude.json"
"#;

struct Env {
    root: TempDir,
}

impl Env {
    fn new() -> Self {
        let env = Env { root: TempDir::new().unwrap() };
        let r = env.root.path();
        for d in ["bin con espacios", "fake", "vacío", "claude config", "home", "src"] {
            fs::create_dir_all(r.join(d)).unwrap();
        }
        fs::copy(env!("CARGO_BIN_EXE_kortex"), env.exe()).unwrap();
        fs::write(r.join("fake/claude"), FAKE_CLAUDE).unwrap();
        fs::set_permissions(r.join("fake/claude"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(r.join("src/notas.md"), "# Notas\n\ntexto de prueba\n").unwrap();
        env
    }

    fn exe(&self) -> PathBuf {
        self.root.path().join("bin con espacios/kortex")
    }
    fn data(&self) -> PathBuf {
        self.root.path().join("datos con espacios")
    }
    fn obsidian(&self) -> PathBuf {
        self.root.path().join("Obsidian vault")
    }
    fn config(&self) -> PathBuf {
        self.root.path().join("claude config/.claude.json")
    }
    fn log(&self) -> PathBuf {
        self.root.path().join("claude.log")
    }
    fn calls(&self) -> String {
        fs::read_to_string(self.log()).unwrap_or_default()
    }

    fn run(&self, args: &[&str], path_dir: &str, fail: bool) -> Output {
        let r = self.root.path();
        let mut c = Command::new(self.exe());
        c.env_clear()
            .env("PATH", r.join(path_dir))
            .env("HOME", r.join("home"))
            .env("CLAUDE_CONFIG_DIR", r.join("claude config"))
            .env("FAKE_CLAUDE_LOG", self.log())
            .arg("--data-dir")
            .arg(self.data())
            .args(args);
        if fail {
            c.env("FAKE_CLAUDE_FAIL", "1");
        }
        // A binary just copied may be briefly busy (ETXTBSY) if another
        // thread forked meanwhile.
        for _ in 0..50 {
            match c.output() {
                Err(e) if e.raw_os_error() == Some(26) => std::thread::sleep(std::time::Duration::from_millis(20)),
                o => return o.unwrap(),
            }
        }
        panic!("{} stayed busy", self.exe().display());
    }

    fn build(&self, extra: &[&str], path_dir: &str, fail: bool) -> Output {
        let src = self.root.path().join("src");
        let obs = self.obsidian();
        let mut args = vec!["build", "notas", src.to_str().unwrap(), "--obsidian", obs.to_str().unwrap()];
        args.extend_from_slice(extra);
        self.run(&args, path_dir, fail)
    }

    /// `obsidian graph` into the Obsidian folder of a previous `build`.
    fn graph(&self, extra: &[&str]) -> Output {
        let recipe = self.root.path().join("mapa con espacios.json");
        let r = json!({
            "title": "Mapa",
            "guides": [{ "id": "g", "title": "Notas", "source": "notas.md" }],
            "topics": [{ "id": "t", "title": "Tema", "refs": [{ "guide": "g" }] }]
        });
        fs::write(&recipe, r.to_string()).unwrap();
        let obs = self.obsidian();
        let mut args = vec!["obsidian", "graph", "notas", "--map", recipe.to_str().unwrap(), "--output", obs.to_str().unwrap()];
        args.extend_from_slice(extra);
        self.run(&args, "fake", false)
    }

    fn canonical_data(&self) -> PathBuf {
        self.data().canonicalize().unwrap()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn assert_ok(o: &Output) {
    assert!(o.status.success(), "{}\n{}", stdout(o), stderr(o));
}

fn write_config(path: &Path, servers: serde_json::Value) -> Vec<u8> {
    let bytes = serde_json::to_vec_pretty(&json!({ "mcpServers": servers, "oauthAccount": { "token": "fake-secret-123" } })).unwrap();
    fs::write(path, &bytes).unwrap();
    bytes
}

/// One test, so no other test thread forks while binaries are written.
#[test]
fn publication_registers_one_user_scope_server_per_data_dir() {
    // Fresh: one `claude mcp add` with absolute paths as separate arguments.
    let env = Env::new();
    let out = env.build(&[], "fake", false);
    assert_ok(&out);
    let data = env.canonical_data();
    let name = server_name(&data);
    assert!(
        stdout(&out).contains(&format!("mcp: registered Kortex MCP server {name:?} in Claude Code (user scope)")),
        "{}",
        stdout(&out)
    );
    let exe = env.exe().canonicalize().unwrap();
    let expected = [
        "mcp", "add", "--scope", "user", "--transport", "stdio", name.as_str(), "--",
        exe.to_str().unwrap(), "--data-dir", data.to_str().unwrap(), "mcp", "--end--",
    ]
    .map(|s| format!("{s}\n"))
    .concat();
    assert_eq!(env.calls(), expected);
    assert!(env.obsidian().join(".obsidian/graph.json").is_file());

    // Reruns of both workflows recognize it: no second call.
    let out = env.build(&[], "fake", false);
    assert_ok(&out);
    assert!(stdout(&out).contains(&format!("{name:?} is already registered for this data directory")), "{}", stdout(&out));
    let out = env.graph(&[]);
    assert_ok(&out);
    assert!(stdout(&out).contains("is already registered"), "{}", stdout(&out));
    assert_eq!(env.calls(), expected);

    // --no-mcp on both workflows: Claude is never looked for.
    let env = Env::new();
    for out in [env.build(&["--no-mcp"], "fake", false), env.graph(&["--no-mcp"])] {
        assert_ok(&out);
        assert!(!stdout(&out).contains("mcp:") && stderr(&out).is_empty(), "{}{}", stdout(&out), stderr(&out));
    }
    assert!(!env.log().exists());

    // A manually registered server for the same data directory (any name)
    // is reused; the config is only read.
    let env = Env::new();
    fs::create_dir_all(env.data()).unwrap();
    let d = env.canonical_data();
    let before = write_config(
        &env.config(),
        json!({
            "kortex-mat1-parcial-1": { "type": "stdio", "command": env.exe(), "args": ["--data-dir", d, "mcp"], "env": {} },
            "otro": { "type": "stdio", "command": "/elsewhere/kortex", "args": ["--data-dir", "/otros/datos", "mcp"] }
        }),
    );
    let out = env.build(&[], "fake", false);
    assert_ok(&out);
    assert!(stdout(&out).contains("\"kortex-mat1-parcial-1\" is already registered"), "{}", stdout(&out));
    assert!(!env.log().exists());
    assert_eq!(fs::read(env.config()).unwrap(), before);

    // The deterministic name taken by an unrelated server: left alone, warning.
    let env = Env::new();
    fs::create_dir_all(env.data()).unwrap();
    let mut taken = serde_json::Map::new();
    taken.insert(server_name(&env.canonical_data()), json!({ "type": "stdio", "command": "/x/otro-servidor", "args": [] }));
    let before = write_config(&env.config(), serde_json::Value::Object(taken));
    let out = env.build(&[], "fake", false);
    assert_ok(&out);
    assert!(stderr(&out).contains("warning: Kortex MCP server not registered"), "{}", stderr(&out));
    assert!(stderr(&out).contains("unrelated MCP server"), "{}", stderr(&out));
    assert!(!stderr(&out).contains("fake-secret"), "{}", stderr(&out));
    assert!(!env.log().exists());
    assert_eq!(fs::read(env.config()).unwrap(), before);

    // Unreadable config: warning without its contents, nothing run or changed.
    let env = Env::new();
    fs::write(env.config(), b"{ \"token\": \"fake-secret-123\", roto").unwrap();
    let out = env.build(&[], "fake", false);
    assert_ok(&out);
    assert!(stderr(&out).contains("is not a JSON object"), "{}", stderr(&out));
    assert!(!stderr(&out).contains("fake-secret"), "{}", stderr(&out));
    assert!(!env.log().exists());

    // No Claude CLI on PATH: published anyway, concise warning.
    let env = Env::new();
    let out = env.build(&[], "vacío", false);
    assert_ok(&out);
    assert!(stderr(&out).contains("Claude Code CLI `claude` not found on PATH"), "{}", stderr(&out));
    assert!(env.obsidian().join("Kortex/notas/notas.md").is_file());

    // Failing CLI: warning with the exit status only, never its output.
    let env = Env::new();
    let out = env.build(&[], "fake", true);
    assert_ok(&out);
    let se = stderr(&out);
    assert!(se.contains("`claude mcp add` failed (exit status: 3)"), "{se}");
    assert!(!se.contains("fake-secret"), "{se}");
    assert_eq!(env.calls().matches("--end--").count(), 1);
    assert!(!env.config().exists());

    // Failed publication (edited generated note): no registration attempt.
    let note = env.obsidian().join("Kortex/notas/notas.md");
    let edited = format!("{}\nMi nota.\n", fs::read_to_string(&note).unwrap());
    fs::write(&note, &edited).unwrap();
    let out = env.build(&[], "fake", true);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert_eq!(env.calls().matches("--end--").count(), 1);
    assert_eq!(fs::read_to_string(&note).unwrap(), edited);
}
