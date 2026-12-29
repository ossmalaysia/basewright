//! Digital employees on the native server: the model providers' keys, the
//! calls to a model, and the runner that works through the queue. The rules
//! and the state are in basewright_core::agents.
//!
//! A provider is reached in one of three ways:
//! - `api`: this file calls the provider over HTTPS (the Anthropic Messages
//!   API, or any service that speaks OpenAI's chat completions) and Basewright
//!   runs the loop, one model call at a time.
//! - `claude_code` and `codex`: the command line installed on this server
//!   runs the loop. It gets no tools of its own, only Basewright's MCP server
//!   with a token that is the employee for the length of the run.
//!
//! Keys are kept in `<data dir>/agents/providers.json` (a private folder, the
//! file 0600 and written atomically) and are never returned.
use crate::{cli_container::{self, Cli, Docker}, cli_proxy::Proxy, cli_signin::SignIns, remote_access};
use basewright_core::agents::chatgpt::{self, Access};
use basewright_core::agents::{self, wire, Step};
use basewright_core::App;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One model call may take this long.
const CHAT_TIMEOUT: Duration = Duration::from_secs(300);
/// A command line may work on one task this long.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(600);
const CLI_VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const CLAUDE_CHECK_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_MODEL_UNREADABLE: &str = "Could not read the default model.";
const DEFAULT_MODEL_UNWRITABLE: &str = "Could not save the default model.";
/// The runner looks for due jobs this often when nothing wakes it.
pub const POLL: Duration = Duration::from_secs(10);
const MODELS_TIMEOUT: Duration = Duration::from_secs(10);
const MODELS_TTL: Duration = Duration::from_secs(600);
const DOCKER_TTL: Duration = Duration::from_secs(30);
const NATIVE_LOGIN_UNAPPROVED: &str = "This provider uses this server's own command-line login, which an admin has not approved yet.";

const CLAUDE_LOCKDOWN: &[&str] = &[
    "--setting-sources", "",
    "--disable-slash-commands",
    "--no-chrome",
    "--settings", r#"{"disableAllHooks":true}"#,
];
const CODEX_LOCKDOWN_GLOBAL: &[&str] = &[
    "-a", "never",
    "--disable", "shell_tool",
    "--disable", "shell_snapshot",
    "--disable", "apps",
    "--disable", "plugins",
    "--disable", "multi_agent",
    "--disable", "hooks",
    "--disable", "memories",
    "--disable", "goals",
    "-c", r#"web_search="disabled""#,
    "-c", "project_doc_max_bytes=0",
];
const CODEX_LOCKDOWN_EXEC: &[&str] = &["--ignore-user-config", "--ignore-rules", "--sandbox", "read-only"];

struct CachedModels {
    provider: Value,
    until: Instant,
    result: Value,
}

struct DockerProbe {
    available: bool,
    image: bool,
    until: Instant,
}

#[derive(Default)]
struct DockerState {
    probe: Option<DockerProbe>,
    building: bool,
    error: Option<cli_container::BuildError>,
}

enum CliSignIn {
    ServerClaude,
    Own(PathBuf),
}

impl CliSignIn {
    fn home(&self) -> Option<&Path> {
        match self {
            Self::Own(path) => Some(path),
            Self::ServerClaude => None,
        }
    }
}

struct Inner {
    dir: PathBuf,
    /// Where this server answers on this machine, for the command lines' way back.
    local_url: Mutex<String>,
    wake: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    training_wake: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    secrets: Mutex<()>,
    /// Held while a ChatGPT sign-in is renewed.
    renewing: Mutex<()>,
    signins: SignIns,
    model_defaults: Mutex<()>,
    models: Mutex<HashMap<String, Arc<Mutex<Option<CachedModels>>>>>,
    docker: Mutex<DockerState>,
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
        Manager(Arc::new(Inner { dir: data.join("agents"), local_url: Mutex::default(), wake: Mutex::default(), training_wake: Mutex::default(), secrets: Mutex::default(), signins: SignIns::default(), renewing: Mutex::default(), model_defaults: Mutex::default(), models: Mutex::default(), docker: Mutex::default(), commands: Mutex::default() }))
    }

    pub fn set_local_url(&self, url: &str) {
        *self.0.local_url.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = url.trim_end_matches('/').to_string();
    }

    fn local_url(&self) -> String {
        self.0.local_url.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The program a mode runs. The server's operator may point at another
    /// one with `BASEWRIGHT_CLAUDE_BIN` / `BASEWRIGHT_CODEX_BIN`; it is never taken
    /// from a request.
    fn command(&self, mode: &str) -> String {
        if let Some(c) = self.0.commands.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(mode).and_then(Value::as_str) {
            return c.to_string();
        }
        let (var, default) = if mode == "codex" { ("BASEWRIGHT_CODEX_BIN", "codex") } else { ("BASEWRIGHT_CLAUDE_BIN", "claude") };
        basewright_core::env::get(var).filter(|v| !v.trim().is_empty()).unwrap_or_else(|| default.to_string())
    }

    #[cfg(test)]
    pub fn set_command(&self, mode: &str, program: &str) {
        // Stand-ins run outside Seatbelt so fixtures can record what they were sent.
        self.0.commands.lock().unwrap().insert(mode.into(), json!(program));
    }

    fn docker(&self) -> Docker {
        #[cfg(test)]
        if let Some(path) = self.0.commands.lock().unwrap().get("docker").and_then(Value::as_str) {
            return Docker::stand_in(path);
        }
        Docker::configured()
    }

    pub fn docker_status(&self) -> Value {
        let mut state = self.0.docker.lock().unwrap();
        if state.probe.as_ref().is_none_or(|probe| probe.until <= Instant::now()) {
            let docker = self.docker();
            let available = docker.daemon_running();
            let image = available && docker.has_image();
            state.probe = Some(DockerProbe { available, image, until: Instant::now() + DOCKER_TTL });
        }
        let probe = state.probe.as_ref().unwrap();
        let mut status = json!({"available": probe.available, "image": probe.image, "building": state.building});
        if let Some(error) = &state.error {
            status["error"] = json!(error.message);
            if let Some(details) = &error.details {
                status["details"] = json!(details);
            }
        }
        status
    }

    fn refresh_docker_on_failure(&self, error: &str) {
        if error == cli_container::DOCKER_DOWN {
            self.0.docker.lock().unwrap().probe = None;
        }
    }

    fn provider_sign_in(&self, mode: &str, name: &str, own_folder: bool) -> Result<CliSignIn, String> {
        if mode == "claude_code" && !own_folder {
            return Ok(CliSignIn::ServerClaude);
        }
        let mut components = Path::new(name).components();
        if !matches!(components.next(), Some(std::path::Component::Normal(n)) if n == name) || components.next().is_some() {
            return Err("The provider name cannot be used for a CLI sign-in folder.".into());
        }
        let dir = std::path::absolute(&self.0.dir).map_err(|_| "Could not resolve the CLI sign-in folder.")?;
        let cli = if mode == "codex" { "codex" } else { "claude" };
        Ok(CliSignIn::Own(dir.join("cli").join(name).join(cli)))
    }

    fn prepare_sign_in(&self, mode: &str, name: &str, own_folder: bool) -> Result<CliSignIn, String> {
        let sign_in = self.provider_sign_in(mode, name, own_folder)?;
        if let Some(home) = sign_in.home() {
            let root = home.ancestors().nth(2).unwrap();
            let provider = root.join(name);
            let create = || -> Result<(), String> {
                remote_access::ensure_dir(root.parent().unwrap())?;
                remote_access::ensure_dir(root)?;
                remote_access::ensure_dir(&provider)?;
                // A case-insensitive filesystem can map different provider IDs to the same directory.
                if !std::fs::read_dir(root).map_err(|e| e.to_string())?
                    .any(|entry| entry.is_ok_and(|entry| entry.file_name() == name))
                {
                    return Err("A different provider already uses this folder name.".into());
                }
                remote_access::ensure_dir(home)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
                }
                Ok(())
            };
            create().map_err(|e| format!("Could not prepare the CLI sign-in folder: {e}"))?;
        }
        Ok(sign_in)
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

    /// What to show the provider: its saved key, or a token of the person whose ChatGPT plan it is.
    fn key(&self, provider: &Value) -> Result<Option<String>, String> {
        let name = provider["name"].as_str().unwrap_or("");
        if provider["kind"] != chatgpt::KIND {
            return Ok(self.secret(name).filter(|k| !crate::cli_signin::is_oauth_token(k)));
        }
        // one at a time: a refresh token works once
        let _one = self.0.renewing.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let kept = self.secret(name);
        match chatgpt::access(provider, kept.as_deref()) {
            Access::Ready(token) => Ok(Some(token)),
            Access::Ended => Err(chatgpt::AGAIN.into()),
            Access::Renew(call) => {
                let (status, text) = agents::Host::post_form(self, &call)?;
                // the person may have signed out or changed something meanwhile
                let now = self.secret(name);
                if !chatgpt::same_sign_in(kept.as_deref(), now.as_deref()) {
                    return Err(chatgpt::AGAIN.into());
                }
                let (keep, token) = chatgpt::renewed(now.as_deref(), status, &text);
                if let Some(keep) = keep {
                    agents::Host::set_secret(self, name, Some(&keep))?;
                }
                token.map(Some)
            }
        }
    }

    fn container_signed_in(&self, mode: &str, name: &str) -> bool {
        if mode == "claude_code" {
            return self.secret(name).as_deref().is_some_and(crate::cli_signin::is_oauth_token);
        }
        self.provider_sign_in(mode, name, true).ok().and_then(|sign_in| {
            sign_in.home().map(|home| home.join("auth.json").is_file())
        }).unwrap_or(false)
    }

    fn model_defaults_path(&self) -> PathBuf {
        self.0.dir.join("model-defaults.json")
    }

    fn read_model_defaults(&self) -> Result<HashMap<String, String>, String> {
        match std::fs::read_to_string(self.model_defaults_path()) {
            Ok(text) => serde_json::from_str(&text).map_err(|_| DEFAULT_MODEL_UNREADABLE.into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
            Err(_) => Err(DEFAULT_MODEL_UNREADABLE.into()),
        }
    }

    fn set_detected_model(&self, provider: &str, model: Option<&str>) -> Result<(), String> {
        let _one = self.0.model_defaults.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut defaults = self.read_model_defaults()?;
        if defaults.get(provider).map(String::as_str) == model {
            return Ok(());
        }
        match model {
            Some(model) => defaults.insert(provider.to_string(), model.to_string()),
            None => defaults.remove(provider),
        };
        remote_access::write_private(&self.model_defaults_path(), &json!(defaults).to_string())
            .map_err(|_| DEFAULT_MODEL_UNWRITABLE.into())
    }

    /// Never show a key, whatever a provider or a command line echoes back.
    // ---- api mode --------------------------------------------------------

    /// Ask the model once. `request`: `{system, messages, tools, model, max_tokens}`
    /// in Basewright's own shape; the answer is `{text, calls, usage: {in, out}, raw}`.
    pub fn chat(&self, provider: &Value, request: &Value) -> Result<Value, String> {
        let key = self.key(provider)?;
        let (status, text) = post(&wire::chat(provider, key.as_deref(), request)?)?;
        wire::answered(provider, key.as_deref(), status, &text)
    }

    fn list_models(&self, provider: &Value) -> Result<Value, String> {
        let known: &[&str] = match provider["mode"].as_str() {
            Some("claude_code") => &["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2"],
            Some("codex") => &["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-luna"],
            _ => &[],
        };
        if !known.is_empty() {
            let models: Vec<_> = known.iter().map(|id| json!({"id": id, "label": id})).collect();
            return Ok(json!({"models": models, "source": "none"}));
        }
        if provider["mode"] != "api" {
            return Ok(json!({"models": [], "source": "none"}));
        }
        let key = self.key(provider)?;
        let models = wire::models(provider, key.as_deref(), get_models).map_err(|e| wire::scrub(key.as_deref(), &e))?;
        Ok(wire::models_shown(models, key.as_deref()))
    }

    // ---- command-line modes ----------------------------------------------

    /// Hand a task to Claude Code or Codex on this server and wait for it.
    /// `job`: `{run, system, prompt, model, effort, token, session, max_steps}`; the answer is
    /// `{text, session, usage: {in, out, cost}}`.
    pub fn delegate(&self, provider: &Value, job: &Value) -> Result<Value, String> {
        let name = provider["name"].as_str().unwrap_or("");
        let mode = provider["mode"].as_str().unwrap_or("");
        let url = self.local_url();
        let practice = job["practice"] == true;
        let token = job["token"].as_str().unwrap_or("");
        let in_container = provider["isolation"] == "container";
        if !in_container && provider["native_login_approved"] != true {
            return Err(NATIVE_LOGIN_UNAPPROVED.into());
        }
        if url.is_empty() && (in_container || !practice || !token.is_empty()) {
            return Err("This server has no address of its own for the command line to call back".into());
        }
        let run = job["run"].as_str().unwrap_or("run");
        // Practice starts outside workspace configuration and removes CLI inputs
        // when the subprocess exits. Live work keeps its resumable run directory.
        let scratch = practice.then(|| CliScratchDir::new("practice")).transpose()?;
        let dir = scratch.as_ref().map(|d| d.0.clone()).unwrap_or_else(|| self.0.dir.join("runs").join(run));
        remote_access::ensure_dir(&dir)?;
        let dir = std::path::absolute(dir).map_err(|e| format!("cannot resolve run directory: {e}"))?;
        let model = job["model"].as_str().unwrap_or("");
        let session = job["session"].as_str().filter(|s| !s.is_empty());
        let effort = wire::thinking_effort(job);
        let key = self.secret(name).filter(|key| {
            !key.is_empty() && (!crate::cli_signin::is_oauth_token(key) || (in_container && mode == "claude_code"))
        });
        let key = key.as_deref();
        let sign_in = self.prepare_sign_in(mode, name, in_container || key.is_some())?;
        let cli = Cli::from_mode(mode);
        let mut env = Vec::new();
        if cli == Cli::Codex || !practice {
            env.push(("BASEWRIGHT_AGENT_TOKEN", token));
        }
        if let Some(key) = key {
            let var = match cli {
                Cli::Codex => "CODEX_API_KEY",
                Cli::Claude if crate::cli_signin::is_oauth_token(key) => "CLAUDE_CODE_OAUTH_TOKEN",
                Cli::Claude => "ANTHROPIC_API_KEY",
            };
            env.push((var, key));
        }

        let container = in_container.then(|| cli_container::Run::start(self.docker(), cli, run, &url))
            .transpose().inspect_err(|error| self.refresh_docker_on_failure(error))?;
        let (mut cmd, mcp_url, proxy) = if let Some(container) = &container {
            let home = sign_in.home().ok_or("Could not prepare the CLI sign-in folder.")?;
            (container.command(cli, &dir, home, &env), container.mcp_base(), None)
        } else {
            let (mut cmd, proxy) = self.cli_command(mode, &dir, &sign_in, &url)?;
            cmd.current_dir(&dir).envs(env);
            (cmd, url, Some(proxy))
        };
        let mut cleanup = vec![];
        let input = if mode == "codex" {
            if practice {
                cmd.args(["-c", "mcp_servers={}"]);
            }
            if !token.is_empty() || !practice {
                for (k, v) in codex_config(&mcp_url) {
                    cmd.arg("-c").arg(format!("{k}={v}"));
                }
            }
            cmd.args(CODEX_LOCKDOWN_GLOBAL);
            if let Some(effort) = effort {
                cmd.arg("-c").arg(format!("model_reasoning_effort={effort}"));
            }
            cmd.arg("exec").args(CODEX_LOCKDOWN_EXEC);
            if practice {
                cmd.arg("--ephemeral");
            }
            if let Some(s) = session {
                cmd.arg("resume").arg(s);
            }
            cmd.args(["--json", "--skip-git-repo-check"]);
            if !model.is_empty() {
                cmd.arg("-m").arg(model);
            }
            cmd.arg("-");
            // Codex has no separate place for instructions: they lead the task
            if session.is_some() { job["prompt"].as_str().unwrap_or("").to_string() } else { format!("{}\n\n# Your task\n\n{}", job["system"].as_str().unwrap_or(""), job["prompt"].as_str().unwrap_or("")) }
        } else {
            let (config, system) = (dir.join("mcp.json"), dir.join("system.txt"));
            let mcp = if practice && token.is_empty() { json!({"mcpServers":{}}) } else { claude_mcp_config(&mcp_url, token) };
            remote_access::write_private(&system, job["system"].as_str().unwrap_or(""))?;
            remote_access::write_private(&config, &mcp.to_string())?;
            if let Some(container) = &container {
                let work = container.work();
                configure_claude(&mut cmd, Path::new(&format!("{work}/mcp.json")), Path::new(&format!("{work}/system.txt")));
            } else {
                configure_claude(&mut cmd, &config, &system);
            }
            if practice {
                cmd.arg("--no-session-persistence");
            }
            if let Some(limit) = job["max_steps"].as_i64() {
                cmd.arg("--max-turns").arg(limit.to_string());
            }
            if !token.is_empty() || !practice {
                cmd.args(["--allowedTools", "mcp__basewright"]);
            }
            if let Some(effort) = effort {
                cmd.args(["--effort", effort]);
            }
            if !model.is_empty() {
                cmd.arg("--model").arg(model);
            }
            if let Some(s) = session {
                cmd.arg("--resume").arg(s);
            }
            cleanup.push(config);
            job["prompt"].as_str().unwrap_or("").to_string()
        };
        let out = run_command(cmd, &input, COMMAND_TIMEOUT);
        let daemon_down = out.as_ref().map_or(true, |(_, _, ok)| !ok)
            && container.as_ref().is_some_and(|container| !container.daemon_running());
        drop(container);
        drop(proxy);
        for f in cleanup {
            let _ = std::fs::remove_file(f);
        }
        if daemon_down {
            self.refresh_docker_on_failure(cli_container::DOCKER_DOWN);
            return Err(cli_container::daemon_error());
        }
        let scrub = |s: &str| wire::scrub(Some(token), &wire::scrub(key, s));
        let (stdout, stderr, ok) = out.map_err(|e| scrub(&e))?;
        let stdout = scrub(&stdout);
        let parsed = if mode == "codex" { parse_codex(&stdout) } else { parse_claude(&stdout) };
        match parsed {
            Ok(mut v) => {
                wire::scrub_model(&mut v, &[key.map(|_| "[key]"), (!token.is_empty()).then_some("[key]")]);
                Ok(v)
            }
            Err(e) if e.is_empty() => {
                let action = if ok { "gave no answer" } else { "failed" };
                Err(format!("The command line {action} and said: {}", clip(scrub(stderr.trim()).as_str(), 400)))
            }
            Err(e) => Err(e),
        }
    }

    // ---- the runner ------------------------------------------------------

    /// Queue what is due, then work through the queue until it is empty.
    /// `lock`: taken around every database section, never around a model call.
    pub fn work(&self, app: &mut App, lock: Option<&crate::performance::WriteQueue>) -> Result<usize, basewright_core::ApiErr> {
        let mut done = 0;
        {
            let _w = lock.map(|l| l.lock("Digital employees"));
            basewright_core::set_clock(&app.contract);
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
                    basewright_core::set_clock(&app.contract);
                    agents::prepare(app, &run)?
                };
                match step {
                    Step::Chat { provider, request } => {
                        let reply = self.chat(&provider, &request);
                        let _w = lock.map(|l| l.lock("Digital employees"));
                        basewright_core::set_clock(&app.contract);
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

    pub fn training_waker(&self) -> std::sync::mpsc::Receiver<()> {
        let (tx, rx) = std::sync::mpsc::channel();
        *self.0.training_wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx);
        rx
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

    fn chatgpt(&self) -> Option<Value> {
        let set = |name: &str| basewright_core::env::get(name).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        (set("BASEWRIGHT_CHATGPT_SIGNIN")? == "1").then(|| json!({
            "auth": set("BASEWRIGHT_TEST_CHATGPT_AUTH_URL").unwrap_or_else(|| chatgpt::AUTH.into()),
            "api": set("BASEWRIGHT_TEST_CHATGPT_API_URL").unwrap_or_else(|| chatgpt::API.into()),
        }))
    }

    fn secret(&self, name: &str) -> Option<String> {
        Manager::secret(self, name)
    }

    fn post_form(&self, call: &chatgpt::FormCall) -> Result<(u16, String), String> {
        answer(http(MODELS_TIMEOUT).post(&call.url).set("content-type", "application/x-www-form-urlencoded").send_string(&call.form))
            .map_err(|_| "ChatGPT could not be reached. Try again".into())
    }

    fn has_secret(&self, provider: &str) -> bool {
        self.secret(provider).is_some_and(|k| !k.is_empty() && !crate::cli_signin::is_oauth_token(&k))
    }

    fn prepare_cli_sign_in(&self, mode: &str, name: &str, has_key: bool) -> Result<(), String> {
        self.prepare_sign_in(mode, name, has_key).map(|_| ())
    }

    fn cli_sign_in(&self, provider: &Value, has_key: bool) -> Option<Value> {
        let mode = provider["mode"].as_str()?;
        if !matches!(mode, "claude_code" | "codex") {
            return None;
        }
        let name = provider["name"].as_str()?;
        if provider["isolation"] == "container" {
            return Some(json!({"kind": "container", "signed_in": self.container_signed_in(mode, name)}));
        }
        Some(match self.provider_sign_in(mode, name, has_key).ok()? {
            CliSignIn::ServerClaude => json!({"kind": "server_claude_code"}),
            CliSignIn::Own(path) => {
                let mut detail = json!({"kind": "own", "path": path.to_string_lossy()});
                if mode == "codex" && !has_key {
                    let path = path.to_string_lossy();
                    let shell_path = if path.bytes().all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b)) {
                        path.into_owned()
                    } else {
                        format!("'{}'", path.replace('\'', "'\\''"))
                    };
                    detail["login"] = json!(format!("CODEX_HOME={shell_path} codex login"));
                }
                detail
            }
        })
    }

    fn cli_signin(&self, provider: &Value, action: agents::CliSignInAction<'_>) -> Result<Value, basewright_core::ApiErr> {
        use agents::CliSignInAction;
        let mode = provider["mode"].as_str().unwrap_or("");
        let name = provider["name"].as_str().unwrap_or("");
        let cli = Cli::from_mode(mode);
        let signins = &self.0.signins;
        match action {
            CliSignInAction::Start => {
                let home = self.prepare_sign_in(mode, name, true)
                    .and_then(|sign_in| sign_in.home().map(Path::to_path_buf).ok_or("Could not prepare the CLI sign-in folder.".into()))
                    .map_err(|e| (500, "state_unwritable", e, None))?;
                let (manager, provider) = (self.clone(), name.to_string());
                signins.start(name, cli, self.docker(), home, move |token| manager.set_secret(&provider, Some(token)))?;
            }
            CliSignInAction::Code(code) => signins.code(name, cli, code)?,
            CliSignInAction::Status => {}
            CliSignInAction::Cancel => signins.cancel(name),
        }
        Ok(signins.status(name, || self.container_signed_in(mode, name)))
    }

    fn cancel_cli_signin(&self, provider: &str) {
        self.0.signins.cancel(provider);
    }

    fn docker_status(&self) -> Value {
        Manager::docker_status(self)
    }

    fn build_docker_image(&self) -> Result<Value, basewright_core::ApiErr> {
        let mut state = self.0.docker.lock().unwrap();
        if !state.building {
            let manager = self.clone();
            let docker = self.docker();
            std::thread::Builder::new().name("cli-image-build".into()).spawn(move || {
                let result = docker.build_image(true);
                let mut state = manager.0.docker.lock().unwrap();
                state.building = false;
                state.error = result.err();
                state.probe = None;
            }).map_err(|_| (500, "build_unavailable", "Could not start the Docker image build.".into(), None))?;
            state.building = true;
            state.error = None;
        }
        Ok(json!({"building": true}))
    }

    fn check(&self, provider: &Value) -> Result<Value, String> {
        let mode = provider["mode"].as_str().unwrap_or("");
        if mode == "api" {
            let reply = self.chat(provider, &wire::check_request(provider))?;
            return Ok(wire::checked(provider, &reply));
        }
        let name = provider["name"].as_str().unwrap_or("");
        if provider["isolation"] == "container" {
            let cli = Cli::from_mode(mode);
            let version = self.docker().version(cli).inspect_err(|error| self.refresh_docker_on_failure(error))?;
            let sign_in = self.prepare_sign_in(mode, name, true)?;
            let home = sign_in.home().ok_or("Could not prepare the CLI sign-in folder.")?;
            let scratch = CliScratchDir::new("check")?;
            cli_container::Run::start(self.docker(), cli, "check", &self.local_url())
                .and_then(|run| run.check(cli, &scratch.0, home))
                .inspect_err(|error| self.refresh_docker_on_failure(error))?;
            return Ok(json!({
                "command": cli.program(), "version": clip(version.trim(), 80),
                "signed_in": self.container_signed_in(mode, name),
                "cli_sign_in": self.cli_sign_in(provider, self.has_secret(name)),
            }));
        }
        if provider["native_login_approved"] != true {
            return Err(NATIVE_LOGIN_UNAPPROVED.into());
        }
        let key = self.secret(name);
        let key = key.as_deref().filter(|k| !k.is_empty() && !crate::cli_signin::is_oauth_token(k));
        let program = self.command(mode);
        let sign_in = self.prepare_sign_in(mode, name, key.is_some())?;
        let (version, ok) = self.command_version(mode, Some(&sign_in)).map_err(|e| wire::scrub(key, &e))?;
        if !ok {
            return Err(wire::scrub(key, &format!("`{program} --version` failed on this server")));
        }
        let mut detail = json!({
            "command": wire::scrub(key, &program),
            "version": clip(&wire::scrub(key, version.trim()), 80),
            "signed_in": key.map(|_| "with the saved key"),
            "cli_sign_in": self.cli_sign_in(provider, key.is_some()),
        });
        if mode == "claude_code" {
            detail["default_model"] = Value::Null;
            match self.probe_claude_model(&sign_in, key).map_err(|e| wire::scrub(key, &e))? {
                Some(model) => {
                    detail["default_model"] = json!(model);
                    if self.set_detected_model(name, Some(&model)).is_ok() {
                        self.invalidate_models(name);
                    } else {
                        detail["note"] = json!(DEFAULT_MODEL_UNWRITABLE);
                    }
                }
                None => detail["note"] = json!(DEFAULT_MODEL_UNREADABLE),
            }
        }
        Ok(detail)
    }

    fn models(&self, provider: &Value) -> Result<Value, String> {
        let name = provider["name"].as_str().unwrap_or("");
        let entry = self.0.models.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(name.into()).or_default().clone();
        let mut entry = entry.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = entry.as_ref().filter(|c| c.until > Instant::now() && c.provider == *provider) {
            return Ok(cached.result.clone());
        }
        let mut result = self.list_models(provider)
            .unwrap_or_else(|error| json!({"models": [], "source": "none", "error": error}));
        result["default"] = json!(agents::effective_default_model(provider, Some(self)));
        *entry = Some(CachedModels { provider: provider.clone(), until: Instant::now() + MODELS_TTL, result: result.clone() });
        Ok(result)
    }

    fn detected_model(&self, provider: &str) -> Option<String> {
        self.read_model_defaults().ok()?.remove(provider)
    }

    fn clear_detected_model(&self, provider: &str) -> Result<(), String> {
        self.set_detected_model(provider, None)
    }

    fn invalidate_models(&self, provider: &str) {
        // An in-flight fetch can only fill the slot we just removed.
        self.0.models.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(provider);
    }

    fn commands(&self, providers: &[Value]) -> Value {
        let found = |mode: &str| self.command_version(mode, None).is_ok_and(|(_, ok)| ok);
        let status = self.docker_status();
        let docker = self.docker();
        let mut containers = Map::new();
        for mode in ["claude_code", "codex"] {
            if providers.iter().any(|p| p["mode"] == mode && p["isolation"] == "container") {
                let available = status["image"] == true && docker.version(Cli::from_mode(mode)).is_ok();
                containers.insert(mode.into(), json!(available));
            }
        }
        json!({"claude_code": found("claude_code"), "codex": found("codex"), "container": containers, "docker": status})
    }

    fn training_available(&self) -> bool {
        self.0.training_wake.lock().is_ok_and(|wake| wake.is_some())
    }

    fn kick_training(&self) {
        if let Some(tx) = self.0.training_wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            let _ = tx.send(());
        }
    }

    fn kick(&self) {
        if let Some(tx) = self.0.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            let _ = tx.send(());
        }
    }
}

// ---- web calls -------------------------------------------------------------

fn http(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new().redirects(0).timeout_connect(Duration::from_secs(15).min(timeout)).timeout(timeout).build()
}

/// The status and the text of an answer, also of a refusal.
fn answer(sent: Result<ureq::Response, ureq::Error>) -> Result<(u16, String), Option<ureq::ErrorKind>> {
    match sent {
        Ok(r) | Err(ureq::Error::Status(_, r)) => Ok((r.status(), r.into_string().map_err(|_| None)?)),
        Err(ureq::Error::Transport(t)) => Err(Some(t.kind())),
    }
}

fn post(call: &wire::Call) -> Result<(u16, String), String> {
    let mut req = http(CHAT_TIMEOUT).post(&call.url).set("content-type", "application/json");
    for (k, v) in &call.headers {
        req = req.set(k, v);
    }
    answer(req.send_json(&call.body)).map_err(|kind| match kind {
        Some(kind) => format!("the provider could not be reached ({kind})"),
        None => "the provider's answer could not be read".into(),
    })
}

fn get_models(url: &str, headers: &[(&'static str, String)]) -> Result<(u16, String), String> {
    let mut req = http(MODELS_TIMEOUT).get(url);
    for (k, v) in headers {
        req = req.set(k, v);
    }
    answer(req.call()).map_err(|_| "The provider could not be reached.".into())
}

// ---- the command lines ------------------------------------------------------

pub(crate) struct CliScratchDir(pub(crate) PathBuf);

impl CliScratchDir {
    pub(crate) fn new(purpose: &str) -> Result<Self, String> {
        let path = std::path::absolute(std::env::temp_dir()).map_err(|e| format!("cannot resolve temporary directory: {e}"))?
            .join(format!("basewright-{purpose}-{}", basewright_core::new_id()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path).map_err(|e| format!("Cannot make the {purpose} CLI directory: {e}"))?;
        Ok(Self(path))
    }
}

impl Drop for CliScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Manager {
    /// All CLI entry points share the sandbox, clean environment and per-process proxy.
    fn cli_command(&self, mode: &str, dir: &Path, sign_in: &CliSignIn, _url: &str) -> Result<(Command, Proxy), String> {
        let claude = mode != "codex";
        let program = self.command(mode);
        let tmp = dir.join("tmp");
        remote_access::ensure_dir(&tmp)?;
        let proxy = Proxy::start(claude)?;
        let mut cmd = Command::new(&program);
        #[cfg(target_os = "macos")]
        {
            let setting = std::env::var("BASEWRIGHT_CLI_SANDBOX").ok();
            #[cfg(test)]
            let stand_in = self.0.commands.lock().unwrap().contains_key(mode);
            #[cfg(not(test))]
            let stand_in = false;
            if crate::cli_sandbox::enabled(setting.as_deref()) && !stand_in {
                cmd = crate::cli_sandbox::command(&program, dir, sign_in.home(), _url, proxy.port())?;
            }
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.env_clear();
        for name in ["HOME", "USER", "LOGNAME", "PATH", "LANG", "LC_ALL", "TERM"] {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        cmd.env("TMPDIR", &tmp);
        if claude {
            cmd.env("CLAUDE_CODE_TMPDIR", &tmp);
        }
        if let Some(home) = sign_in.home() {
            cmd.env(if claude { "CLAUDE_CONFIG_DIR" } else { "CODEX_HOME" }, home);
        }
        proxy.configure(&mut cmd);
        Ok((cmd, proxy))
    }

    fn command_version(&self, mode: &str, sign_in: Option<&CliSignIn>) -> Result<(String, bool), String> {
        let scratch = CliScratchDir::new("cli-version")?;
        let config = scratch.0.join("config");
        if sign_in.is_none() {
            remote_access::ensure_dir(&config)?;
        }
        let temporary = CliSignIn::Own(config);
        let (mut cmd, _proxy) = self.cli_command(mode, &scratch.0, sign_in.unwrap_or(&temporary), &self.local_url())?;
        cmd.arg("--version");
        let (stdout, _, ok) = run_command(cmd, "", CLI_VERSION_TIMEOUT)?;
        Ok((stdout, ok))
    }

    fn probe_claude_model(&self, sign_in: &CliSignIn, key: Option<&str>) -> Result<Option<String>, String> {
        let scratch = CliScratchDir::new("claude-check")?;
        let dir = &scratch.0;
        let (mut cmd, _proxy) = self.cli_command("claude_code", dir, sign_in, &self.local_url())?;
        cmd.current_dir(dir);
        let (config, system) = (dir.join("mcp.json"), dir.join("system.txt"));
        remote_access::write_private(&config, r#"{"mcpServers":{}}"#)?;
        remote_access::write_private(&system, "Reply ok.")?;
        configure_claude(&mut cmd, &config, &system);
        if let Some(key) = key {
            cmd.env("ANTHROPIC_API_KEY", key);
        }
        let Ok((stdout, _, true)) = run_command(cmd, "reply ok", CLAUDE_CHECK_TIMEOUT) else {
            return Ok(None);
        };
        Ok(parse_claude_model(&stdout).filter(|model| !key.is_some_and(|key| model.contains(key))))
    }
}

fn configure_claude(cmd: &mut Command, config: &Path, system: &Path) {
    cmd.args(["-p", "--output-format", "json", "--strict-mcp-config", "--mcp-config"]).arg(config)
        .args(["--tools", "", "--system-prompt-file"]).arg(system).args(CLAUDE_LOCKDOWN);
}

/// Claude Code's only MCP server for the run: Basewright, as the employee.
pub(crate) fn claude_mcp_config(url: &str, token: &str) -> Value {
    json!({"mcpServers": {"basewright": {"type": "http", "url": format!("{url}/mcp"), "headers": {"Authorization": format!("Bearer {token}")}}}})
}

/// Codex's settings for the run: Basewright's MCP server, its token read from
/// the environment, and its tools allowed without a prompt nobody could answer.
pub(crate) fn codex_config(url: &str) -> Vec<(&'static str, String)> {
    vec![
        ("mcp_servers.basewright.url", format!("\"{url}/mcp\"")),
        ("mcp_servers.basewright.bearer_token_env_var", "\"BASEWRIGHT_AGENT_TOKEN\"".into()),
        ("mcp_servers.basewright.default_tools_approval_mode", "\"approve\"".into()),
        ("mcp_servers.basewright.required", "true".into()),
    ]
}

/// `claude -p --output-format json` prints one object.
fn claude_result(stdout: &str) -> Option<Value> {
    stdout.lines().rev().find_map(|l| serde_json::from_str::<Value>(l.trim()).ok().filter(|v| v["type"] == "result"))
        .or_else(|| serde_json::from_str(stdout.trim()).ok())
}

pub(crate) fn parse_claude_model(stdout: &str) -> Option<String> {
    let result = claude_result(stdout)?;
    claude_model(&result).map(String::from)
}

fn claude_model(result: &Value) -> Option<&str> {
    if result["is_error"] == true {
        return None;
    }
    let used = result["modelUsage"].as_object().and_then(|models| models.iter()
        .filter(|(id, _)| !id.trim().is_empty())
        .max_by_key(|(_, usage)| usage["outputTokens"].as_u64().unwrap_or(0))
        .map(|(id, _)| id.as_str()));
    used.or_else(|| result["model"].as_str().filter(|id| !id.trim().is_empty()))
}

/// An empty error means there was nothing to read.
pub(crate) fn parse_claude(stdout: &str) -> Result<Value, String> {
    let v = claude_result(stdout).ok_or_else(String::new)?;
    let said = v["result"].as_str().unwrap_or("").to_string();
    if v["is_error"] == true {
        return Err(format!("Claude Code could not do the task: {}", clip(&said, 400)));
    }
    let u = &v["usage"];
    let n = |k: &str| u[k].as_i64().unwrap_or(0);
    Ok(json!({
        "text": said, "session": v["session_id"], "model": claude_model(&v),
        "usage": {"in": n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens"), "out": n("output_tokens"), "cost": v["total_cost_usd"]},
    }))
}

/// `codex exec --json` prints one event a line.
pub(crate) fn parse_codex(stdout: &str) -> Result<Value, String> {
    let (mut said, mut session, mut tin, mut tout, mut failed, mut seen) = (String::new(), Value::Null, 0i64, 0i64, None::<String>, false);
    let (mut model, mut error) = (None, None::<String>);
    for v in stdout.lines().filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok()) {
        seen = true;
        if matches!(v["type"].as_str(), Some("thread.started" | "turn.started" | "turn.completed")) {
            if let Some(reported) = [&v["model"], &v["thread"]["model"], &v["turn"]["model"]].into_iter()
                .filter_map(Value::as_str).find(|m| !m.trim().is_empty()) {
                model = Some(reported.to_string());
            }
        }
        match v["type"].as_str() {
            Some("thread.started") => session = v["thread_id"].clone(),
            Some("item.completed") if v["item"]["type"] == "agent_message" => said = v["item"]["text"].as_str().unwrap_or("").to_string(),
            Some("turn.completed") => {
                tin += v["usage"]["input_tokens"].as_i64().unwrap_or(0);
                tout += v["usage"]["output_tokens"].as_i64().unwrap_or(0);
                // an `error` line before this was one Codex got over, such as a lost connection
                error = None;
            }
            Some("turn.failed") => failed = Some(v["error"]["message"].as_str().unwrap_or("the turn failed").to_string()),
            Some("error") => error = Some(v["message"].as_str().unwrap_or("an error").to_string()),
            _ => {}
        }
    }
    if let Some(e) = failed.or(error) {
        return Err(format!("Codex could not do the task: {}", clip(&e, 400)));
    }
    if !seen {
        return Err(String::new());
    }
    Ok(json!({"text": said, "session": session, "model": model, "usage": {"in": tin, "out": tout}}))
}

/// Runs a program with `input` on its standard input. `(stdout, stderr, succeeded)`.
pub(crate) fn run_command(mut cmd: std::process::Command, input: &str, limit: Duration) -> Result<(String, String, bool), String> {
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
                let seconds = limit.as_secs();
                let elapsed = if seconds < 60 { format!("{seconds} seconds") } else { format!("{} minutes", seconds / 60) };
                return Err(format!("`{program}` was stopped after {elapsed} without finishing"));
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
