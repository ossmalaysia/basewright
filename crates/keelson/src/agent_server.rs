//! Digital employees on the native server: the model providers' keys, the
//! calls to a model, and the runner that works through the queue. The rules
//! and the state are in keelson_core::agents.
//!
//! A provider is reached in one of three ways:
//! - `api`: this file calls the provider over HTTPS (the Anthropic Messages
//!   API, or any service that speaks OpenAI's chat completions) and Keelson
//!   runs the loop, one model call at a time.
//! - `claude_code` and `codex`: the command line installed on this server
//!   runs the loop. It gets no tools of its own, only Keelson's MCP server
//!   with a token that is the employee for the length of the run.
//!
//! Keys are kept in `<data dir>/agents/providers.json` (a private folder, the
//! file 0600 and written atomically) and are never returned.
use crate::remote_access;
use keelson_core::agents::{self, Step};
use keelson_core::App;
use serde_json::{json, Map, Value};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One model call may take this long.
const CHAT_TIMEOUT: Duration = Duration::from_secs(300);
/// A command line may work on one task this long.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(600);
/// The runner looks for due jobs this often when nothing wakes it.
pub const POLL: Duration = Duration::from_secs(10);
const ANTHROPIC_VERSION: &str = "2026-10-21";

struct Inner {
    dir: PathBuf,
    /// Where this server answers on this machine, for the command lines' way back.
    local_url: Mutex<String>,
    wake: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    secrets: Mutex<()>,
    /// Stand-in addresses for tests of the command-line modes.
    commands: Mutex<Map<String, Value>>,
}

#[derive(Clone)]
pub struct Manager(Arc<Inner>);

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max).collect::<String>()) }
}

impl Manager {
    pub fn new(contract: &str, db: &str) -> Manager {
        let data = remote_access::Paths::for_server(contract, db).dir;
        Manager(Arc::new(Inner { dir: data.join("agents"), local_url: Mutex::default(), wake: Mutex::default(), secrets: Mutex::default(), commands: Mutex::default() }))
    }

    pub fn set_local_url(&self, url: &str) {
        *self.0.local_url.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = url.trim_end_matches('/').to_string();
    }

    /// The program a mode runs. The server's operator may point at another
    /// one with `KEELSON_CLAUDE_BIN` / `KEELSON_CODEX_BIN`; it is never taken
    /// from a request.
    fn command(&self, mode: &str) -> String {
        if let Some(c) = self.0.commands.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(mode).and_then(Value::as_str) {
            return c.to_string();
        }
        let (var, default) = if mode == "codex" { ("KEELSON_CODEX_BIN", "codex") } else { ("KEELSON_CLAUDE_BIN", "claude") };
        std::env::var(var).ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| default.to_string())
    }

    #[cfg(test)]
    pub fn set_command(&self, mode: &str, program: &str) {
        self.0.commands.lock().unwrap().insert(mode.into(), json!(program));
    }

    fn secrets_path(&self) -> PathBuf {
        self.0.dir.join("providers.json")
    }

    fn read_secrets(&self) -> Map<String, Value> {
        std::fs::read_to_string(self.secrets_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn secret(&self, provider: &str) -> Option<String> {
        self.read_secrets().get(provider).and_then(Value::as_str).map(String::from)
    }

    /// Never show a key, whatever a provider or a command line echoes back.
    fn scrub(&self, provider: &str, text: &str) -> String {
        match self.secret(provider) {
            Some(k) if !k.is_empty() => text.replace(&k, "[key]"),
            _ => text.to_string(),
        }
    }

    // ---- api mode --------------------------------------------------------

    /// Ask the model once. `request`: `{system, messages, tools, model, max_tokens}`
    /// in Keelson's own shape; the answer is `{text, calls, usage: {in, out}, raw}`.
    pub fn chat(&self, provider: &Value, request: &Value) -> Result<Value, String> {
        let name = provider["name"].as_str().unwrap_or("");
        let key = self.secret(name);
        let base = provider["base_url"].as_str().unwrap_or("");
        let out = if provider["kind"] == "openai" { openai_chat(base, key.as_deref(), request) } else { anthropic_chat(base, key.as_deref(), request) };
        out.map_err(|e| self.scrub(name, &e))
    }

    // ---- command-line modes ----------------------------------------------

    /// Hand a task to Claude Code or Codex on this server and wait for it.
    /// `job`: `{run, system, prompt, model, token, session}`; the answer is
    /// `{text, session, usage: {in, out, cost}}`.
    pub fn delegate(&self, provider: &Value, job: &Value) -> Result<Value, String> {
        let name = provider["name"].as_str().unwrap_or("");
        let mode = provider["mode"].as_str().unwrap_or("");
        let url = self.0.local_url.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if url.is_empty() {
            return Err("This server has no address of its own for the command line to call back".into());
        }
        let run = job["run"].as_str().unwrap_or("run");
        // one private folder per run: nothing of the server's own files is in reach,
        // and a later answer from the manager resumes the same session from it
        let dir = self.0.dir.join("runs").join(run);
        remote_access::ensure_dir(&dir)?;
        let dir = std::path::absolute(dir).map_err(|e| format!("cannot resolve run directory: {e}"))?;
        let token = job["token"].as_str().unwrap_or("");
        let model = job["model"].as_str().unwrap_or("");
        let session = job["session"].as_str().filter(|s| !s.is_empty());
        let key = self.secret(name);
        let mut cmd = std::process::Command::new(self.command(mode));
        cmd.current_dir(&dir).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        let mut cleanup = vec![];
        let input = if mode == "codex" {
            for (k, v) in codex_config(&url) {
                cmd.arg("-c").arg(format!("{k}={v}"));
            }
            cmd.arg("exec");
            if let Some(s) = session {
                cmd.arg("resume").arg(s);
            }
            cmd.args(["--json", "--skip-git-repo-check"]);
            if !model.is_empty() {
                cmd.arg("-m").arg(model);
            }
            cmd.arg("-");
            cmd.env("KEELSON_AGENT_TOKEN", token);
            if let Some(k) = &key {
                cmd.env("CODEX_API_KEY", k);
            }
            // Codex has no separate place for instructions: they lead the task
            if session.is_some() { job["prompt"].as_str().unwrap_or("").to_string() } else { format!("{}\n\n# Your task\n\n{}", job["system"].as_str().unwrap_or(""), job["prompt"].as_str().unwrap_or("")) }
        } else {
            let (config, system) = (dir.join("mcp.json"), dir.join("system.txt"));
            remote_access::write_private(&config, &claude_mcp_config(&url, token).to_string())?;
            remote_access::write_private(&system, job["system"].as_str().unwrap_or(""))?;
            cmd.args(["-p", "--output-format", "json", "--strict-mcp-config", "--mcp-config"]).arg(&config)
                // none of its own tools (no shell, no files, no web): only Keelson's
                .args(["--tools", "", "--allowedTools", "mcp__keelson", "--system-prompt-file"]).arg(&system);
            if !model.is_empty() {
                cmd.arg("--model").arg(model);
            }
            if let Some(s) = session {
                cmd.arg("--resume").arg(s);
            }
            if let Some(k) = &key {
                cmd.env("ANTHROPIC_API_KEY", k);
            }
            cleanup.push(config);
            job["prompt"].as_str().unwrap_or("").to_string()
        };
        let out = run_command(cmd, &input, COMMAND_TIMEOUT);
        for f in cleanup {
            let _ = std::fs::remove_file(f);
        }
        let (stdout, stderr, ok) = out.map_err(|e| self.scrub(name, &e))?;
        let parsed = if mode == "codex" { parse_codex(&stdout) } else { parse_claude(&stdout) };
        match parsed {
            Ok(v) => Ok(v),
            Err(e) if e.is_empty() => Err(self.scrub(name, &format!("The command line {} and said: {}", if ok { "gave no answer" } else { "failed" }, clip(stderr.trim(), 400)))),
            Err(e) => Err(self.scrub(name, &e)),
        }
    }

    // ---- the runner ------------------------------------------------------

    /// Queue what is due, then work through the queue until it is empty.
    /// `lock`: taken around every database section, never around a model call.
    pub fn work(&self, app: &mut App, lock: Option<&crate::performance::WriteQueue>) -> Result<usize, keelson_core::ApiErr> {
        let mut done = 0;
        {
            let _w = lock.map(|l| l.lock("Digital employees"));
            keelson_core::set_clock(&app.contract);
            agents::tick(app)?;
        }
        loop {
            let claimed = {
                let _w = lock.map(|l| l.lock("Digital employees"));
                agents::claim(&app.db)?
            };
            let Some(run) = claimed else { return Ok(done) };
            done += 1;
            loop {
                let step = {
                    let _w = lock.map(|l| l.lock("Digital employees"));
                    keelson_core::set_clock(&app.contract);
                    agents::prepare(app, &run)?
                };
                match step {
                    Step::Chat { provider, request } => {
                        let reply = self.chat(&provider, &request);
                        let _w = lock.map(|l| l.lock("Digital employees"));
                        keelson_core::set_clock(&app.contract);
                        if !agents::record_chat(app, &run, reply)? {
                            break;
                        }
                    }
                    Step::Delegate { provider, job } => {
                        let outcome = self.delegate(&provider, &job);
                        let _w = lock.map(|l| l.lock("Digital employees"));
                        agents::record_delegate(app, &run, outcome)?;
                        break;
                    }
                    Step::Idle => break,
                }
            }
        }
    }

    /// The runner's wake-up line: `kick` sends on it.
    pub fn waker(&self) -> std::sync::mpsc::Receiver<()> {
        let (tx, rx) = std::sync::mpsc::channel();
        *self.0.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx);
        rx
    }
}

impl agents::Host for Manager {
    fn set_secret(&self, provider: &str, key: Option<&str>) -> Result<(), String> {
        let _one = self.0.secrets.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut all = self.read_secrets();
        match key {
            Some(k) => all.insert(provider.to_string(), json!(k)),
            None => all.remove(provider),
        };
        remote_access::write_private(&self.secrets_path(), &Value::Object(all).to_string()).map_err(|_| "cannot save the provider's key on this server".to_string())
    }

    fn has_secret(&self, provider: &str) -> bool {
        self.secret(provider).is_some_and(|k| !k.is_empty())
    }

    fn check(&self, provider: &Value) -> Result<Value, String> {
        let mode = provider["mode"].as_str().unwrap_or("");
        if mode == "api" {
            let request = json!({"system": "Reply with the single word OK.", "messages": [{"role": "user", "text": "Are you there?"}], "tools": [], "model": provider["model"], "max_tokens": 512});
            let reply = self.chat(provider, &request)?;
            return Ok(json!({"model": provider["model"], "said": clip(reply["text"].as_str().unwrap_or(""), 80)}));
        }
        // the command line is there; whether it is signed in shows on its first task
        let program = self.command(mode);
        let out = std::process::Command::new(&program).arg("--version").output().map_err(|_| format!("`{program}` is not installed on this server, or not on the server's PATH"))?;
        if !out.status.success() {
            return Err(format!("`{program} --version` failed on this server"));
        }
        Ok(json!({"command": program, "version": clip(String::from_utf8_lossy(&out.stdout).trim(), 80), "signed_in": self.has_secret(provider["name"].as_str().unwrap_or("")).then_some("with the saved key")}))
    }

    fn commands(&self) -> Value {
        let found = |mode: &str| std::process::Command::new(self.command(mode)).arg("--version").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success());
        json!({"claude_code": found("claude_code"), "codex": found("codex")})
    }

    fn kick(&self) {
        if let Some(tx) = self.0.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            let _ = tx.send(());
        }
    }
}

// ---- the two wire formats -------------------------------------------------

fn http() -> ureq::Agent {
    ureq::AgentBuilder::new().redirects(0).timeout_connect(Duration::from_secs(15)).timeout(CHAT_TIMEOUT).build()
}

fn post(url: &str, headers: &[(&str, String)], body: &Value) -> Result<Value, String> {
    let mut req = http().post(url).set("content-type", "application/json");
    for (k, v) in headers {
        req = req.set(k, v);
    }
    match req.send_json(body) {
        Ok(r) => r.into_json::<Value>().map_err(|_| "the provider's answer was not JSON".to_string()),
        Err(ureq::Error::Status(code, r)) => {
            let text = r.into_string().unwrap_or_default();
            let said = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["error"]["message"].as_str().or(v["error"].as_str()).or(v["message"].as_str()).map(String::from)).unwrap_or_else(|| clip(text.trim(), 200));
            Err(match code {
                401 | 403 => format!("the provider refused the key ({code}): {}", clip(&said, 200)),
                404 => format!("the provider does not know this address or model (404): {}", clip(&said, 200)),
                429 => format!("the provider's rate or spending limit was reached (429): {}", clip(&said, 200)),
                _ => format!("the provider answered {code}: {}", clip(&said, 300)),
            })
        }
        Err(ureq::Error::Transport(t)) => Err(format!("the provider could not be reached ({})", t.kind())),
    }
}

/// Keelson's conversation as Anthropic Messages. An assistant turn goes back
/// exactly as the API sent it (its thinking blocks included), which the
/// newest models require.
pub(crate) fn anthropic_body(request: &Value) -> Value {
    let mut messages: Vec<Value> = vec![];
    for m in request["messages"].as_array().into_iter().flatten() {
        match m["role"].as_str() {
            Some("assistant") => {
                let content = match m["raw"].as_array().filter(|_| m["raw_kind"] != "openai") {
                    Some(raw) if !raw.is_empty() => raw.clone(),
                    _ => {
                        let mut c = vec![];
                        if let Some(t) = m["text"].as_str().filter(|t| !t.is_empty()) {
                            c.push(json!({"type": "text", "text": t}));
                        }
                        for call in m["calls"].as_array().into_iter().flatten() {
                            c.push(json!({"type": "tool_use", "id": call["id"], "name": call["name"], "input": call.get("args").cloned().unwrap_or(json!({}))}));
                        }
                        c
                    }
                };
                messages.push(json!({"role": "assistant", "content": content}));
            }
            Some("tool") => {
                let block = json!({"type": "tool_result", "tool_use_id": m["id"], "content": m["text"].as_str().unwrap_or(""), "is_error": m["error"] == true});
                // every result of one turn goes back in one message
                match messages.last_mut().filter(|l| l["role"] == "user" && l["content"][0]["type"] == "tool_result") {
                    Some(last) => last["content"].as_array_mut().unwrap().push(block),
                    None => messages.push(json!({"role": "user", "content": [block]})),
                }
            }
            _ => messages.push(json!({"role": "user", "content": [{"type": "text", "text": m["text"].as_str().unwrap_or("")}]})),
        }
    }
    let mut body = json!({
        "model": request["model"], "max_tokens": request["max_tokens"].as_u64().unwrap_or(16000),
        "system": request["system"], "messages": messages,
        // the instructions and the conversation so far are read from the cache on the next step
        "cache_control": {"type": "ephemeral"},
    });
    let tools: Vec<Value> = request["tools"].as_array().into_iter().flatten().map(|t| json!({"name": t["name"], "description": t["description"], "input_schema": t["input_schema"]})).collect();
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    body
}

pub(crate) fn anthropic_reply(v: &Value) -> Result<Value, String> {
    let content = v["content"].as_array().cloned().unwrap_or_default();
    match v["stop_reason"].as_str() {
        Some("refusal") => return Err("the model declined this request".into()),
        Some("max_tokens") if content.iter().any(|b| b["type"] == "tool_use") => return Err("the model's answer was cut off in the middle of a tool call".into()),
        _ => {}
    }
    let text: Vec<&str> = content.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
    let calls: Vec<Value> = content.iter().filter(|b| b["type"] == "tool_use").map(|b| json!({"id": b["id"], "name": b["name"], "args": b["input"]})).collect();
    let u = &v["usage"];
    let n = |k: &str| u[k].as_i64().unwrap_or(0);
    Ok(json!({
        "text": text.join("\n"), "calls": calls, "raw": content, "raw_kind": "anthropic",
        "usage": {"in": n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens"), "out": n("output_tokens")},
    }))
}

fn anthropic_chat(base: &str, key: Option<&str>, request: &Value) -> Result<Value, String> {
    let key = key.filter(|k| !k.is_empty()).ok_or("this provider has no API key saved")?;
    let v = post(&format!("{base}/v1/messages"), &[("x-api-key", key.to_string()), ("anthropic-version", ANTHROPIC_VERSION.to_string())], &anthropic_body(request))?;
    anthropic_reply(&v)
}

/// Keelson's conversation as OpenAI chat completions, which most other
/// providers and local model servers also speak.
pub(crate) fn openai_body(request: &Value) -> Value {
    let mut messages = vec![json!({"role": "system", "content": request["system"]})];
    for m in request["messages"].as_array().into_iter().flatten() {
        match m["role"].as_str() {
            Some("assistant") => {
                let mut a = json!({"role": "assistant", "content": m["text"].as_str().filter(|t| !t.is_empty())});
                let calls: Vec<Value> = m["calls"].as_array().into_iter().flatten().map(|c| json!({"id": c["id"], "type": "function", "function": {"name": c["name"], "arguments": c.get("args").cloned().unwrap_or(json!({})).to_string()}})).collect();
                if !calls.is_empty() {
                    a["tool_calls"] = json!(calls);
                }
                messages.push(a);
            }
            Some("tool") => messages.push(json!({"role": "tool", "tool_call_id": m["id"], "content": m["text"].as_str().unwrap_or("")})),
            _ => messages.push(json!({"role": "user", "content": m["text"].as_str().unwrap_or("")})),
        }
    }
    let mut body = json!({"model": request["model"], "messages": messages});
    let tools: Vec<Value> = request["tools"].as_array().into_iter().flatten().map(|t| json!({"type": "function", "function": {"name": t["name"], "description": t["description"], "parameters": t["input_schema"]}})).collect();
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    body
}

pub(crate) fn openai_reply(v: &Value) -> Result<Value, String> {
    let choice = v["choices"].get(0).ok_or("the provider's answer had no choices")?;
    let m = &choice["message"];
    if let Some(r) = m["refusal"].as_str().filter(|r| !r.is_empty()) {
        return Err(format!("the model declined this request: {}", clip(r, 200)));
    }
    let mut calls = vec![];
    for c in m["tool_calls"].as_array().into_iter().flatten() {
        let raw = c["function"]["arguments"].as_str().unwrap_or("{}");
        let args: Value = serde_json::from_str(if raw.trim().is_empty() { "{}" } else { raw }).map_err(|_| "the model sent a tool call whose arguments were not valid JSON".to_string())?;
        calls.push(json!({"id": c["id"], "name": c["function"]["name"], "args": args}));
    }
    if choice["finish_reason"] == "length" && !calls.is_empty() {
        return Err("the model's answer was cut off in the middle of a tool call".into());
    }
    let n = |k: &str| v["usage"][k].as_i64().unwrap_or(0);
    Ok(json!({"text": m["content"].as_str().unwrap_or(""), "calls": calls, "raw_kind": "openai", "usage": {"in": n("prompt_tokens"), "out": n("completion_tokens")}}))
}

fn openai_chat(base: &str, key: Option<&str>, request: &Value) -> Result<Value, String> {
    // a model on this machine or network may need no key
    let headers: Vec<(&str, String)> = key.filter(|k| !k.is_empty()).map(|k| ("authorization", format!("Bearer {k}"))).into_iter().collect();
    let v = post(&format!("{base}/chat/completions"), &headers, &openai_body(request))?;
    openai_reply(&v)
}

// ---- the command lines ------------------------------------------------------

/// Claude Code's only MCP server for the run: Keelson, as the employee.
pub(crate) fn claude_mcp_config(url: &str, token: &str) -> Value {
    json!({"mcpServers": {"keelson": {"type": "http", "url": format!("{url}/mcp"), "headers": {"Authorization": format!("Bearer {token}")}}}})
}

/// Codex's settings for the run: Keelson's MCP server, its token read from
/// the environment, and its tools allowed without a prompt nobody could answer.
pub(crate) fn codex_config(url: &str) -> Vec<(&'static str, String)> {
    vec![
        ("mcp_servers.keelson.url", format!("\"{url}/mcp\"")),
        ("mcp_servers.keelson.bearer_token_env_var", "\"KEELSON_AGENT_TOKEN\"".into()),
        ("mcp_servers.keelson.default_tools_approval_mode", "\"approve\"".into()),
        ("mcp_servers.keelson.required", "true".into()),
    ]
}

/// `claude -p --output-format json` prints one object. An empty error means
/// there was nothing to read.
pub(crate) fn parse_claude(stdout: &str) -> Result<Value, String> {
    let v: Value = stdout.lines().rev().find_map(|l| serde_json::from_str::<Value>(l.trim()).ok().filter(|v| v["type"] == "result")).or_else(|| serde_json::from_str(stdout.trim()).ok()).ok_or_else(String::new)?;
    let said = v["result"].as_str().unwrap_or("").to_string();
    if v["is_error"] == true {
        return Err(format!("Claude Code could not do the task: {}", clip(&said, 400)));
    }
    let u = &v["usage"];
    let n = |k: &str| u[k].as_i64().unwrap_or(0);
    Ok(json!({
        "text": said, "session": v["session_id"],
        "usage": {"in": n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens"), "out": n("output_tokens"), "cost": v["total_cost_usd"]},
    }))
}

/// `codex exec --json` prints one event a line.
pub(crate) fn parse_codex(stdout: &str) -> Result<Value, String> {
    let (mut said, mut session, mut tin, mut tout, mut failed, mut seen) = (String::new(), Value::Null, 0i64, 0i64, None::<String>, false);
    for v in stdout.lines().filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok()) {
        seen = true;
        match v["type"].as_str() {
            Some("thread.started") => session = v["thread_id"].clone(),
            Some("item.completed") if v["item"]["type"] == "agent_message" => said = v["item"]["text"].as_str().unwrap_or("").to_string(),
            Some("turn.completed") => {
                tin += v["usage"]["input_tokens"].as_i64().unwrap_or(0);
                tout += v["usage"]["output_tokens"].as_i64().unwrap_or(0);
            }
            Some("turn.failed") => failed = Some(v["error"]["message"].as_str().unwrap_or("the turn failed").to_string()),
            Some("error") => failed = Some(v["message"].as_str().unwrap_or("an error").to_string()),
            _ => {}
        }
    }
    if let Some(e) = failed {
        return Err(format!("Codex could not do the task: {}", clip(&e, 400)));
    }
    if !seen {
        return Err(String::new());
    }
    Ok(json!({"text": said, "session": session, "usage": {"in": tin, "out": tout}}))
}

/// Runs a program with `input` on its standard input. `(stdout, stderr, succeeded)`.
fn run_command(mut cmd: std::process::Command, input: &str, limit: Duration) -> Result<(String, String, bool), String> {
    let program = cmd.get_program().to_string_lossy().to_string();
    let mut child = cmd.spawn().map_err(|_| format!("`{program}` is not installed on this server, or not on the server's PATH"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let text = input.to_string();
        std::thread::spawn(move || {
            let _ = stdin.write_all(text.as_bytes());
        });
    }
    let read = |pipe: Option<Box<dyn Read + Send>>| std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut p) = pipe {
            // what a run prints is bounded: a runaway program cannot fill the server's memory
            let _ = p.by_ref().take(8 * 1024 * 1024).read_to_string(&mut s);
            let _ = std::io::copy(&mut p, &mut std::io::sink());
        }
        s
    });
    let out = read(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = read(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if started.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("`{program}` was stopped after {} minutes without finishing", limit.as_secs() / 60));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("`{program}` could not be waited for: {e}")),
        }
    };
    Ok((out.join().unwrap_or_default(), err.join().unwrap_or_default(), status.success()))
}

/// Where the data folder of a run is, for tests.
#[cfg(test)]
pub(crate) fn run_dir(m: &Manager, run: &str) -> PathBuf {
    m.0.dir.join("runs").join(run)
}
