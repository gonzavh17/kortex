//! MCP over stdio, end to end: the vault is prepared with the CLI, then
//! `kortex mcp` runs as an independent process driven through its pipes.
//! Requires `pdftotext` (the fixture vault contains a PDF).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tempfile::TempDir;

mod common;
use common::{facturacion_pas, pdf_bytes};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: i64,
}

impl Mcp {
    /// Start `kortex mcp` with the data dir given by flag or by environment.
    fn start(data_dir: &Path, via_env: bool) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kortex"));
        cmd.env_remove("KORTEX_DATA_DIR");
        if via_env {
            cmd.env("KORTEX_DATA_DIR", data_dir);
        } else {
            cmd.arg("--data-dir").arg(data_dir);
        }
        let mut child = cmd
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Mcp { child, stdin, lines: rx, next_id: 0 }
    }

    fn send_raw(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    /// Next stdout line; every line must be a JSON-RPC message.
    fn recv(&self) -> Value {
        let line = self.lines.recv_timeout(TIMEOUT).expect("no reply from kortex mcp");
        let msg: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {line:?}"));
        assert_eq!(msg["jsonrpc"], "2.0", "{msg}");
        msg
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send_raw(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string());
        let reply = self.recv();
        assert_eq!(reply["id"], id, "reply out of order: {reply}");
        reply
    }

    fn notify(&mut self, method: &str) {
        self.send_raw(&json!({ "jsonrpc": "2.0", "method": method }).to_string());
    }

    /// `tools/call`, returning the tool result (must not be a protocol error).
    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let reply = self.request("tools/call", json!({ "name": tool, "arguments": arguments }));
        assert!(reply.get("error").is_none(), "unexpected protocol error: {reply}");
        reply["result"].clone()
    }

    fn initialize(&mut self) -> Value {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "kortex-test", "version": "0" },
            }),
        );
        self.notify("notifications/initialized");
        init
    }

    /// Close stdin, expect a clean exit, and return stderr.
    fn finish(mut self) -> String {
        drop(self.stdin.take());
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(start.elapsed() < TIMEOUT, "kortex mcp did not exit after stdin closed");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "kortex mcp exited with {status}");
        // Nothing else was written to stdout.
        if let Ok(line) = self.lines.recv_timeout(Duration::from_millis(200)) {
            panic!("unexpected stdout line after the session: {line:?}");
        }
        let mut stderr = String::new();
        self.child.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
        stderr
    }
}

fn kortex(data: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_kortex"))
        .env_remove("KORTEX_DATA_DIR")
        .arg("--data-dir")
        .arg(data)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "kortex {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

/// Vaults `mat1` (PDF + Markdown + 8 notes on "matrices") and empty `zeta`,
/// plus directories that are not valid vaults.
fn setup() -> (TempDir, TempDir) {
    let data = TempDir::new().unwrap();
    let src = TempDir::new().unwrap();
    put(
        src.path(),
        "guias/aplicaciones.pdf",
        &pdf_bytes(&[
            "Aplicaciones de la integral definida",
            "",
            "Ejercicio 8: Calcule su momento de inercia con respecto a un eje",
        ]),
    );
    put(
        src.path(),
        "notas.md",
        b"# Repaso\nintegrales inmediatas\n## Cadena\nla regla de la cadena\nderiva compuestas\n",
    );
    for i in 0..8 {
        put(src.path(), &format!("matrices/n{i}.md"), format!("nota {i} sobre matrices\n").as_bytes());
    }
    kortex(data.path(), &["vault", "create", "zeta"]);
    kortex(data.path(), &["vault", "create", "mat1"]);
    kortex(data.path(), &["ingest", "mat1", src.path().to_str().unwrap()]);
    let vaults = data.path().join("vaults");
    std::fs::create_dir_all(vaults.join("sin-db")).unwrap();
    std::fs::create_dir_all(vaults.join("bad name")).unwrap();
    std::fs::write(vaults.join("bad name/kortex.db"), b"").unwrap();
    (data, src)
}

fn canon(root: &Path, rel: &str) -> PathBuf {
    root.join(rel).canonicalize().unwrap()
}

/// Structured result, checked against its text copy and `isError: false`.
fn ok_result(result: &Value) -> &Value {
    assert_eq!(result["isError"], false, "{result}");
    let text = result["content"][0]["text"].as_str().unwrap();
    let structured = &result["structuredContent"];
    assert_eq!(&serde_json::from_str::<Value>(text).unwrap(), structured);
    structured
}

#[test]
fn mcp_session_over_stdio() {
    let (data, src) = setup();
    let pdf = canon(src.path(), "guias/aplicaciones.pdf");
    let md = canon(src.path(), "notas.md");
    let mut s = Mcp::start(data.path(), false);

    // Handshake.
    let init = s.initialize();
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(init["result"]["serverInfo"]["name"], "kortex");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    // The notification produced no reply: the next line answers the ping.
    assert_eq!(s.request("ping", json!({}))["result"], json!({}));

    // tools/list: exactly the read-only tools (no knowledge_add without a write binding).
    let list = s.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["list_vaults", "search", "knowledge_search", "knowledge_get", "knowledge_note_get"]);
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object");
        assert_eq!(t["annotations"]["readOnlyHint"], true);
    }
    assert_eq!(tools[1]["inputSchema"]["required"], json!(["vault", "query"]));

    // list_vaults: valid vaults only, sorted, and nothing else (no storage path).
    let r = s.call("list_vaults", json!({}));
    assert_eq!(ok_result(&r), &json!({ "vaults": ["mat1", "zeta"] }));
    assert!(!r.to_string().contains(data.path().to_str().unwrap()), "{r}");
    // Omitted `arguments` is the same as `{}`.
    let r = s.request("tools/call", json!({ "name": "list_vaults" }));
    assert_eq!(ok_result(&r["result"]), &json!({ "vaults": ["mat1", "zeta"] }));
    // Unexpected arguments, or `arguments` that is present but not an object.
    for args in [json!({ "unexpected": 1 }), Value::Null, json!([1]), json!("x")] {
        let r = s.request("tools/call", json!({ "name": "list_vaults", "arguments": args }));
        let r = &r["result"];
        assert_eq!(r["isError"], true, "{args}: {r}");
        let text = r["content"][0]["text"].as_str().unwrap();
        let expected = if args.is_object() { "unknown argument `unexpected`" } else { "`arguments` must be an object" };
        assert!(text.contains(expected), "{args}: {text}");
    }

    // search: PDF cited by page.
    let r = s.call("search", json!({ "vault": "mat1", "query": "momento de inercia" }));
    let out = ok_result(&r);
    assert_eq!(out["limit"], 5);
    let hits = out["results"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{out}");
    assert_eq!(hits[0]["path"], pdf.to_str().unwrap());
    assert_eq!(hits[0]["locator"], json!({ "type": "page", "page": 3 }));
    assert_eq!(hits[0]["citation"], format!("{}#page=3", pdf.display()));
    assert!(hits[0]["excerpt"].as_str().unwrap().contains("momento de inercia"));

    // search: Markdown cited by line range.
    let r = s.call("search", json!({ "vault": "mat1", "query": "regla cadena" }));
    let hits = ok_result(&r)["results"].clone();
    assert_eq!(hits.as_array().unwrap().len(), 1);
    assert_eq!(hits[0]["path"], md.to_str().unwrap());
    assert_eq!(hits[0]["locator"], json!({ "type": "lines", "start_line": 3, "end_line": 5 }));
    assert_eq!(hits[0]["citation"], format!("{}:3-5", md.display()));

    // Limit: default 5, explicit, and the maximum.
    for (limit, expected) in [(None, 5), (Some(2), 2), (Some(20), 8)] {
        let mut args = json!({ "vault": "mat1", "query": "matrices" });
        if let Some(l) = limit {
            args["limit"] = json!(l);
        }
        let r = s.call("search", args);
        let out = ok_result(&r);
        assert_eq!(out["results"].as_array().unwrap().len(), expected, "limit {limit:?}");
        assert_eq!(out["limit"], limit.unwrap_or(5));
    }

    // No matches: success with an empty list.
    let r = s.call("search", json!({ "vault": "mat1", "query": "inexistente" }));
    assert_eq!(ok_result(&r)["results"], json!([]));

    // Recoverable tool errors: isError, readable message, session continues.
    let cases = [
        (json!({ "vault": "mat1", "query": "x", "limit": 0 }), "`limit` must be an integer from 1 to 20"),
        (json!({ "vault": "mat1", "query": "x", "limit": 21 }), "`limit` must be an integer from 1 to 20"),
        (json!({ "vault": "mat1", "query": "x", "limit": "3" }), "`limit` must be an integer"),
        (json!({ "vault": "mat1", "query": "x", "limit": 2.5 }), "`limit` must be an integer"),
        (json!({ "vault": "mat1", "query": "x", "limit": null }), "`limit` must be an integer from 1 to 20"),
        (json!({ "vault": "mat1", "query": "é".repeat(513) }), "`query` must be at most 512 characters (got 513)"),
        (json!({ "vault": "mat1", "query": "x".repeat(12_000) }), "`query` must be at most 512 characters"),
        (json!({ "vault": "mat1" }), "`query` is required"),
        (json!({ "vault": "mat1", "query": "   " }), "`query` must not be empty"),
        (json!({ "query": "x" }), "`vault` is required"),
        (json!({ "vault": "nope", "query": "x" }), "vault \"nope\" not found"),
        (json!({ "vault": "../mat1", "query": "x" }), "invalid vault name"),
        (json!({ "vault": "mat1", "query": "x", "max": 3 }), "unknown argument `max`"),
        (json!([1, 2]), "`arguments` must be an object"),
    ];
    for (args, needle) in cases {
        let r = s.call("search", args.clone());
        assert_eq!(r["isError"], true, "{args}: {r}");
        assert!(r.get("structuredContent").is_none(), "{r}");
        let text = r["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(needle), "{args}: {text}");
        // Errors never echo the arguments, so a huge query gives a tiny reply.
        assert!(r.to_string().chars().count() < 400, "reply too large for {needle}");
    }
    // `arguments: null` is present but not an object.
    let r = s.request("tools/call", json!({ "name": "search", "arguments": null }));
    assert_eq!(r["result"]["isError"], true, "{r}");

    // A query exactly at the limit (Unicode chars, not bytes) is accepted.
    let r = s.call("search", json!({ "vault": "mat1", "query": "é".repeat(512) }));
    assert_eq!(ok_result(&r)["results"], json!([]));

    // Protocol errors are JSON-RPC errors, and also recoverable.
    let r = s.request("tools/call", json!({ "name": "ingest", "arguments": {} }));
    assert_eq!(r["error"]["code"], -32602, "{r}");
    let r = s.request("resources/list", json!({}));
    assert_eq!(r["error"]["code"], -32601, "{r}");
    s.send_raw("{ esto no es json");
    let r = s.recv();
    assert_eq!((r["id"].clone(), r["error"]["code"].clone()), (Value::Null, json!(-32700)), "{r}");

    // Still serving after all of the above.
    let r = s.call("search", json!({ "vault": "mat1", "query": "inercia", "limit": 1 }));
    assert_eq!(ok_result(&r)["results"][0]["locator"], json!({ "type": "page", "page": 3 }));
    let r = s.call("list_vaults", json!({}));
    assert_eq!(ok_result(&r), &json!({ "vaults": ["mat1", "zeta"] }));

    let stderr = s.finish();
    assert!(stderr.contains("kortex mcp: serving"), "{stderr}");
}

#[test]
fn legacy_code_vault_over_stdio() {
    let data = TempDir::new().unwrap();
    let src = TempDir::new().unwrap();
    put(src.path(), "delphi/Facturacion.PAS", &facturacion_pas());
    put(src.path(), "Program.cs", b"\xEF\xBB\xBFnamespace Legacy\r\n{\r\n    class CalcularIntereses {}\r\n}\r\n");
    put(src.path(), "bin/Generado.cs", b"class CalcularIntereses {}\n");
    kortex(data.path(), &["vault", "create", "legacy"]);
    let out = kortex(data.path(), &["ingest", "legacy", src.path().to_str().unwrap(), "--code"]);
    assert!(out.contains("2 added"), "{out}");
    let pas = canon(src.path(), "delphi/Facturacion.PAS");
    let cs = canon(src.path(), "Program.cs");

    let mut s = Mcp::start(data.path(), false);
    s.initialize();
    let r = s.call("search", json!({ "vault": "legacy", "query": "facturacion" }));
    let hits = ok_result(&r)["results"].clone();
    assert_eq!(hits.as_array().unwrap().len(), 1, "{hits}");
    assert_eq!(hits[0]["path"], pas.to_str().unwrap());
    assert_eq!(hits[0]["locator"], json!({ "type": "lines", "start_line": 22, "end_line": 26 }));
    assert_eq!(hits[0]["citation"], format!("{}:22-26", pas.display()));
    let excerpt = hits[0]["excerpt"].as_str().unwrap();
    assert!(excerpt.contains("{ Cálculo de facturación y descripción }"), "{excerpt}");
    assert!(excerpt.contains("{ Importe en € }"), "{excerpt}");

    // bin/ was skipped: one C# hit only.
    let r = s.call("search", json!({ "vault": "legacy", "query": "CalcularIntereses" }));
    let hits = ok_result(&r)["results"].clone();
    assert_eq!(hits.as_array().unwrap().len(), 1, "{hits}");
    assert_eq!(hits[0]["locator"], json!({ "type": "lines", "start_line": 1, "end_line": 4 }));
    assert_eq!(hits[0]["citation"], format!("{}:1-4", cs.display()));
    s.finish();
}

#[test]
fn list_vaults_on_empty_data_dir_from_env() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("sin-datos");
    let mut s = Mcp::start(&data, true);
    s.initialize();
    let r = s.call("list_vaults", json!({}));
    assert_eq!(ok_result(&r), &json!({ "vaults": [] }));
    let r = s.call("search", json!({ "vault": "mat1", "query": "x" }));
    assert_eq!(r["isError"], true);
    s.finish();
    assert!(!data.exists(), "MCP must not create the data directory");
}
