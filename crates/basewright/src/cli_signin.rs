//! Interactive, short-lived sign-in sessions for container CLI providers.
use crate::cli_container::{self, Cli, Container, Docker};
use basewright_core::ApiErr;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EXPIRY: Duration = Duration::from_secs(15 * 60);
const CLAUDE_URL: &str = "https://claude.ai/oauth/authorize?";
const CODEX_URL: &str = "https://auth.openai.com/codex/device";
const OAUTH_PREFIX: &str = "sk-ant-oat";

pub(crate) fn is_oauth_token(value: &str) -> bool {
    value.starts_with(OAUTH_PREFIX)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Waiting,
    AwaitingCode,
    Verifying,
    SignedIn,
    Failed,
    TimedOut,
    Cancelled,
}

impl Phase {
    fn active(self) -> bool {
        matches!(self, Self::Waiting | Self::AwaitingCode | Self::Verifying)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::AwaitingCode => "awaiting_code",
            Self::Verifying => "verifying",
            Self::SignedIn => "signed_in",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
        }
    }
}

struct Session {
    phase: Phase,
    expires: Instant,
    running: bool,
    link: Option<String>,
    device_code: Option<String>,
    pasted_code: Option<String>,
    error: Option<String>,
}

impl Session {
    fn start(now: Instant) -> Self {
        Self {
            phase: Phase::Waiting,
            expires: now + EXPIRY,
            running: true,
            link: None,
            device_code: None,
            pasted_code: None,
            error: None,
        }
    }

    fn expire(&mut self, now: Instant) {
        if self.phase.active() && now >= self.expires {
            self.end(Phase::TimedOut);
        }
    }

    fn end(&mut self, phase: Phase) {
        self.phase = phase;
        self.link = None;
        self.device_code = None;
        self.pasted_code = None;
    }

    fn cancel(&mut self) {
        if self.phase.active() {
            self.end(Phase::Cancelled);
        }
    }

    fn prompt(&mut self, link: String, device_code: Option<String>) {
        if self.phase == Phase::Waiting {
            self.link = Some(link);
            self.device_code = device_code;
            self.phase = Phase::AwaitingCode;
        }
    }

    fn submit(&mut self, code: &str, now: Instant) -> Result<(), ApiErr> {
        self.expire(now);
        if self.phase != Phase::AwaitingCode {
            return Err(api_error(
                409,
                "not_waiting_for_code",
                "This sign-in is not waiting for a code.",
            ));
        }
        self.pasted_code = Some(code.to_string());
        self.link = None;
        self.phase = Phase::Verifying;
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct SignIns(Mutex<HashMap<String, Arc<Mutex<Session>>>>);

fn api_error(status: u16, kind: &'static str, message: &str) -> ApiErr {
    (status, kind, message.into(), None)
}

impl SignIns {
    fn session(&self, name: &str) -> Option<Arc<Mutex<Session>>> {
        self.0.lock().unwrap().get(name).cloned()
    }

    fn reserve(&self, name: &str, now: Instant) -> Result<Arc<Mutex<Session>>, ApiErr> {
        let mut sessions = self.0.lock().unwrap();
        if sessions
            .get(name)
            .is_some_and(|prior| prior.lock().unwrap().running)
        {
            return Err(api_error(
                409,
                "sign_in_running",
                "A sign-in is already in progress for this provider.",
            ));
        }
        let session = Arc::new(Mutex::new(Session::start(now)));
        sessions.insert(name.into(), session.clone());
        Ok(session)
    }

    pub(crate) fn start(
        &self,
        name: &str,
        cli: Cli,
        docker: Docker,
        home: PathBuf,
        save_token: impl FnOnce(&str) -> Result<(), String> + Send + 'static,
    ) -> Result<(), ApiErr> {
        let session = self.reserve(name, Instant::now())?;
        let worker = session.clone();
        let handle = std::thread::Builder::new()
            .name("cli-sign-in".into())
            .spawn(move || {
                let result = login(&worker, cli, &docker, &home);
                let mut state = worker.lock().unwrap();
                state.expire(Instant::now());
                if state.phase.active() {
                    let result = result.and_then(|credential| match credential {
                        Credential::Codex => Ok(()),
                        Credential::Claude(token) => save_token(&token),
                    });
                    match result {
                        Ok(()) => state.end(Phase::SignedIn),
                        Err(error) => {
                            state.end(Phase::Failed);
                            state.error = Some(error);
                        }
                    }
                }
                state.running = false;
            });
        if handle.is_err() {
            let mut state = session.lock().unwrap();
            state.end(Phase::Failed);
            state.running = false;
            return Err(api_error(
                500,
                "sign_in_failed",
                "Could not start the sign-in.",
            ));
        }
        Ok(())
    }

    pub(crate) fn cancel(&self, name: &str) {
        if let Some(session) = self.session(name) {
            session.lock().unwrap().cancel();
        }
    }

    pub(crate) fn code(&self, name: &str, cli: Cli, code: &str) -> Result<(), ApiErr> {
        if cli != Cli::Claude {
            return Err(api_error(
                409,
                "not_waiting_for_code",
                "Only Claude Code accepts a pasted sign-in code.",
            ));
        }
        if code.is_empty() || code.len() > 4096 || code.chars().any(char::is_control) {
            return Err((
                422,
                "invalid_code",
                "Paste the sign-in code shown in your browser.".into(),
                Some("code".into()),
            ));
        }
        let session = self
            .session(name)
            .ok_or_else(|| api_error(409, "not_waiting_for_code", "Start a sign-in first."))?;
        let result = session.lock().unwrap().submit(code, Instant::now());
        result
    }

    pub(crate) fn status(&self, name: &str, signed_in: impl FnOnce() -> bool) -> Value {
        if let Some(session) = self.session(name) {
            let mut state = session.lock().unwrap();
            state.expire(Instant::now());
            let signed_in = signed_in();
            let status = if state.phase == Phase::SignedIn && !signed_in {
                "not_signed_in"
            } else {
                state.phase.label()
            };
            return json!({
                "status": status, "signed_in": signed_in,
                "url": state.link, "code": state.device_code, "error": state.error,
            });
        }
        let signed_in = signed_in();
        json!({"status": if signed_in { "signed_in" } else { "not_signed_in" }, "signed_in": signed_in})
    }
}

enum Credential {
    Claude(String),
    Codex,
}

fn login(
    session: &Mutex<Session>,
    cli: Cli,
    docker: &Docker,
    home: &Path,
) -> Result<Credential, String> {
    if !session.lock().unwrap().phase.active() {
        return Err("Sign-in ended.".into());
    }
    docker.require_image()?;
    if !session.lock().unwrap().phase.active() {
        return Err("Sign-in ended.".into());
    }
    let name = cli_container::unique_name("login");
    let mut command = cli_container::signin_command(docker, cli, &name, home);
    let _container = Container::new(docker.clone(), name);
    let mut terminal = terminal::Terminal::spawn(&mut command, cli)?;
    let mut output = Vec::new();
    loop {
        let code = {
            let mut state = session.lock().unwrap();
            state.expire(Instant::now());
            if !state.phase.active() {
                return Err("Sign-in ended.".into());
            }
            state.pasted_code.take()
        };
        if let Some(code) = code {
            output.clear();
            terminal.send_code(&code)?;
        }
        let exited = terminal.exited()?;
        if terminal.read(&mut output)? || exited.is_some() {
            let readable = strip_ansi(&String::from_utf8_lossy(&output));
            {
                let mut state = session.lock().unwrap();
                if state.phase == Phase::Waiting {
                    match cli {
                        Cli::Claude => {
                            if let Some(link) = claude_link(&readable) {
                                state.prompt(link.into(), None);
                            }
                        }
                        Cli::Codex => {
                            if let Some((link, code)) = codex_prompt(&readable) {
                                state.prompt(link.into(), Some(code.into()));
                            }
                        }
                    }
                }
                if cli == Cli::Claude && state.phase == Phase::Verifying && exited != Some(false) {
                    if let Some(token) = claude_token(&readable, exited.is_some()) {
                        return Ok(Credential::Claude(token.into()));
                    }
                }
            }
            if let Some(success) = exited {
                return if success && cli == Cli::Codex && home.join("auth.json").is_file() {
                    Ok(Credential::Codex)
                } else {
                    // The CLI can print credentials and the pasted code. Its output stays private.
                    Err("The CLI sign-in failed. Start a new sign-in and try again.".into())
                };
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub(crate) fn strip_ansi(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.next() {
                Some('[') => {
                    chars.by_ref().find(|c| ('@'..='~').contains(c));
                }
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.next() == Some('\\')) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' => output.push('\n'),
            ch if !ch.is_control() || matches!(ch, '\n' | '\t') => output.push(ch),
            _ => {}
        }
    }
    output
}

fn claude_link(output: &str) -> Option<&str> {
    // Require the end of the URL so a partial read cannot publish a broken link.
    let link = &output[output.find(CLAUDE_URL)?..];
    let end = link.find(char::is_whitespace)?;
    (end > CLAUDE_URL.len()).then_some(&link[..end])
}

fn codex_prompt(output: &str) -> Option<(&str, &str)> {
    let tail =
        output[output.find(CODEX_URL)? + CODEX_URL.len()..].strip_prefix(char::is_whitespace)?;
    let code = tail.lines().map(str::trim).find(|line| {
        line.split_once('-').is_some_and(|(a, b)| {
            a.len() == 4
                && (4..=8).contains(&b.len())
                && a.bytes()
                    .chain(b.bytes())
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        })
    })?;
    // Wait for the terminal to finish printing the code.
    let at = tail.find(code)?;
    tail[at + code.len()..]
        .starts_with(char::is_whitespace)
        .then_some((CODEX_URL, code))
}

fn claude_token(output: &str, exited: bool) -> Option<&str> {
    let token = &output[output.rfind(OAUTH_PREFIX)?..];
    let end = token
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
        .or_else(|| exited.then_some(token.len()))?;
    (end > OAUTH_PREFIX.len() + 16).then_some(&token[..end])
}

#[cfg(unix)]
mod terminal {
    use super::Cli;
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::process::{Child, Command, Stdio};

    const FAILURE: &str = "Could not communicate with the CLI sign-in terminal.";
    const MAX_OUTPUT: usize = 256 * 1024;

    pub(super) struct Terminal {
        master: File,
        child: Child,
    }

    impl Terminal {
        pub(super) fn spawn(command: &mut Command, _cli: Cli) -> Result<Self, String> {
            let mut master = -1;
            let mut slave = -1;
            let mut size = libc::winsize {
                ws_row: 30,
                ws_col: 160,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // openpty transfers ownership of both file descriptors to the caller.
            let result = unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut size,
                )
            };
            if result != 0 {
                return Err(FAILURE.into());
            }
            let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
            for file in [&master, &slave] {
                if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                    return Err(FAILURE.into());
                }
            }
            // The outer terminal must not echo a pasted code. Docker also puts
            // its own terminal into raw mode for an interactive container.
            let mut settings = std::mem::MaybeUninit::<libc::termios>::uninit();
            let fd = slave.as_raw_fd();
            if unsafe { libc::tcgetattr(fd, settings.as_mut_ptr()) } != 0 {
                return Err(FAILURE.into());
            }
            let mut settings = unsafe { settings.assume_init() };
            settings.c_lflag &= !libc::ECHO;
            if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &settings) } != 0
                || unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0
            {
                return Err(FAILURE.into());
            }
            let stdio = || {
                slave
                    .try_clone()
                    .map(Stdio::from)
                    .map_err(|_| FAILURE.to_string())
            };
            command.stdin(stdio()?).stdout(stdio()?).stderr(slave);
            let child = command
                .spawn()
                .map_err(|_| super::cli_container::daemon_error());
            // Command retains its stdio handles across spawn. Close the parent's slave.
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            Ok(Self {
                master,
                child: child?,
            })
        }

        pub(super) fn exited(&mut self) -> Result<Option<bool>, String> {
            self.child
                .try_wait()
                .map(|status| status.map(|s| s.success()))
                .map_err(|_| FAILURE.into())
        }

        pub(super) fn send_code(&mut self, code: &str) -> Result<(), String> {
            self.master
                .write_all(format!("{code}\r").as_bytes())
                .map_err(|_| FAILURE.into())
        }

        pub(super) fn read(&mut self, output: &mut Vec<u8>) -> Result<bool, String> {
            let before = output.len();
            let mut bytes = [0; 4096];
            loop {
                match self.master.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(n) if output.len() + n <= MAX_OUTPUT => {
                        output.extend_from_slice(&bytes[..n])
                    }
                    Ok(_) => return Err("The CLI sign-in printed too much output.".into()),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    // Linux uses EIO when the last slave closes. Other systems return EOF.
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            || e.raw_os_error() == Some(libc::EIO) =>
                    {
                        break
                    }
                    Err(_) => return Err(FAILURE.into()),
                }
            }
            Ok(output.len() != before)
        }
    }

    impl Drop for Terminal {
        fn drop(&mut self) {
            if !matches!(self.child.try_wait(), Ok(Some(_))) {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }
}

#[cfg(not(unix))]
mod terminal {
    use super::Cli;
    use std::process::Command;

    pub(super) struct Terminal;

    impl Terminal {
        pub(super) fn spawn(_: &mut Command, _: Cli) -> Result<Self, String> {
            Err("Interactive CLI sign-in requires a Unix server.".into())
        }
        pub(super) fn exited(&mut self) -> Result<Option<bool>, String> {
            unreachable!()
        }
        pub(super) fn send_code(&mut self, _: &str) -> Result<(), String> {
            unreachable!()
        }
        pub(super) fn read(&mut self, _: &mut Vec<u8>) -> Result<bool, String> {
            unreachable!()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_device_code_and_claude_prompt_without_terminal_escapes() {
        let codex = "Follow these steps to sign in with ChatGPT using device code authorization:\n1. Open this link in your browser and sign in to your account\n   \x1b[36mhttps://auth.openai.com/codex/device\x1b[0m\n2. Enter this one-time code (expires in 15 minutes)\n   \x1b[1mBYER-818RV\x1b[0m\r\n";
        assert_eq!(
            codex_prompt(&strip_ansi(codex)),
            Some((CODEX_URL, "BYER-818RV"))
        );
        assert_eq!(codex_prompt(&strip_ansi(codex.trim_end())), None);
        let claude = "Browser didn't open? Use the URL below to sign in (c to copy)\n\x1b]8;;https://elsewhere.invalid\x07https://claude.ai/oauth/authorize?code=true&client_id=example&state=example\x1b]8;;\x07\nPaste code here if prompted >";
        assert_eq!(
            claude_link(&strip_ansi(claude)),
            Some("https://claude.ai/oauth/authorize?code=true&client_id=example&state=example")
        );
        let token = "sk-ant-oat01-fixture_only_1234567890";
        assert_eq!(
            claude_token(&format!("Token:\n{token}\n"), false),
            Some(token)
        );
        assert_eq!(claude_token(token, false), None);
    }

    #[test]
    fn sign_in_refuses_a_second_start_and_handles_submission_timeout_and_cancel() {
        let sessions = SignIns::default();
        let now = Instant::now();
        let session = sessions.reserve("one", now).unwrap();
        assert!(sessions.reserve("one", now).is_err());
        assert!(sessions.reserve("two", now).is_ok());
        {
            let mut state = session.lock().unwrap();
            assert_eq!(state.phase, Phase::Waiting);
            assert!(state.submit("early", now).is_err());
            state.prompt("https://claude.ai/oauth/authorize?code=true".into(), None);
            assert!(state.submit("pasted code", now).is_ok());
            assert!(state.submit("duplicate code", now).is_err());
            assert_eq!(state.pasted_code.take().as_deref(), Some("pasted code"));
            state.end(Phase::SignedIn);
            state.running = false;
        }
        assert_eq!(sessions.status("one", || true)["status"], "signed_in");
        let session = sessions.reserve("one", now).unwrap();
        session.lock().unwrap().expire(now + EXPIRY);
        assert_eq!(sessions.status("one", || false)["status"], "timed_out");
        sessions.cancel("two");
        assert_eq!(sessions.status("two", || false)["status"], "cancelled");
        assert!(
            sessions.reserve("two", now).is_err(),
            "cleanup is still running"
        );
    }
}
