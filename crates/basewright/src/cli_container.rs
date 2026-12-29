//! Docker resources used by CLI providers. The Docker client runs on the host.
use crate::agent_server::{run_command, CliScratchDir};
use crate::cli_proxy::Proxy;
use crate::cli_signin::strip_ansi;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

const IMAGE: &str = concat!("basewright-cli:", env!("CARGO_PKG_VERSION"));
const DOCKERFILE: &str = include_str!("../../../docker/cli/Dockerfile");
const RELAY: &str = include_str!("../../../docker/cli/relay.js");
const CHECK: &str = include_str!("../../../docker/cli/check.js");
const PACKAGE: &str = include_str!("../../../docker/cli/package.json");
const PACKAGE_LOCK: &str = include_str!("../../../docker/cli/package-lock.json");
/// The user in the image. Docker Desktop lets any user open a mounted folder.
const IMAGE_USER: &str = "10001:10001";
#[cfg(unix)]
const SOCKETS: &str = "/run/basewright";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const DOCKER_DOWN: &str = "Docker is not running on this server; start Docker Desktop or switch this provider to the sandbox.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cli {
    Claude,
    Codex,
}

impl Cli {
    pub(crate) fn from_mode(mode: &str) -> Self {
        if mode == "codex" {
            Self::Codex
        } else {
            Self::Claude
        }
    }

    pub(crate) fn program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    fn home(self) -> &'static str {
        match self {
            Self::Claude => "/home/agent/.claude",
            Self::Codex => "/home/agent/.codex",
        }
    }

    fn config_env(self) -> &'static str {
        match self {
            Self::Claude => "CLAUDE_CONFIG_DIR=/home/agent/.claude",
            Self::Codex => "CODEX_HOME=/home/agent/.codex",
        }
    }
}

fn docker_path(bin: &Path, current: Option<&OsStr>) -> OsString {
    let paths: Vec<_> = current.into_iter().flat_map(std::env::split_paths).collect();
    let resolved = if bin.components().count() == 1 && bin.is_relative() {
        paths.iter().map(|dir| dir.join(bin)).find(|file| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            }
            #[cfg(not(unix))]
            file.is_file()
        })
    } else {
        Some(bin.to_owned())
    };
    // Docker Desktop installs its credential helpers beside the symlink target.
    let real = resolved.as_ref().and_then(|path| path.canonicalize().ok());
    let mut dirs = Vec::new();
    for dir in [resolved, real].into_iter().flatten().filter_map(|p| p.parent().map(Path::to_owned)) {
        if dir.is_dir() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    for dir in paths {
        if dir.is_dir() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| current.unwrap_or_default().to_owned())
}

/// Docker Desktop gives a container the server's loopback address under a name and
/// opens mounted folders to every user. Docker Engine on Linux does neither: there
/// the container runs as the server's own user and connects through mounted sockets.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Sharing {
    user: String,
    sockets: bool,
    /// The daemon gives containers other user numbers; these must keep the real ones.
    host_users: bool,
}

impl Sharing {
    fn desktop() -> Self {
        Self { user: IMAGE_USER.into(), sockets: false, host_users: false }
    }

    #[cfg(target_os = "linux")]
    fn on_linux(info: &str, uid: u32, gid: u32) -> Self {
        if info.contains("Docker Desktop") {
            return Self::desktop();
        }
        // Rootless Docker runs as the server's user and calls that user 0 inside. On a server
        // run by root this is root too, with every capability dropped.
        let rootless = info.contains("name=rootless");
        let user = if rootless { "0:0".into() } else { format!("{uid}:{gid}") };
        Self { user, sockets: true, host_users: !rootless && info.contains("name=userns") }
    }

    fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["--user".into(), self.user.clone().into()];
        if self.host_users {
            args.push("--userns=host".into());
        }
        args
    }
}

pub(crate) struct BuildError {
    pub message: String,
    pub details: Option<String>,
}

impl From<String> for BuildError {
    fn from(message: String) -> Self {
        Self { message, details: None }
    }
}

fn build_message(log: &str) -> &'static str {
    let log = log.to_ascii_lowercase();
    if log.contains("error getting credentials") || log.contains("docker-credential") {
        "Could not build the container image: Docker could not reach its sign-in helper."
    } else if log.contains("toomanyrequests") || log.contains("rate limit") {
        "Could not build the container image: Docker Hub is limiting downloads; try again later."
    } else if log.contains("no space left") {
        "Could not build the container image: Docker is out of disk space."
    } else if ["dial tcp", "i/o timeout", "no such host", "tls handshake"].iter().any(|s| log.contains(s)) {
        "Could not build the container image: Docker could not download the base image."
    } else {
        "Could not build the container image."
    }
}

#[derive(Clone)]
pub(crate) struct Docker {
    bin: String,
    #[cfg(test)]
    fake_proxy: bool,
}

impl Docker {
    pub(crate) fn configured() -> Self {
        Self {
            bin: basewright_core::env::get("BASEWRIGHT_DOCKER_BIN")
                .filter(|bin| !bin.trim().is_empty())
                .unwrap_or_else(|| "docker".into()),
            #[cfg(test)]
            fake_proxy: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn stand_in(path: &str) -> Self {
        Self {
            bin: path.into(),
            fake_proxy: true,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.bin);
        let current = std::env::var_os("PATH");
        command.env("PATH", docker_path(Path::new(&self.bin), current.as_deref()));
        command
    }

    fn proxy(&self, cli: Cli) -> Result<Proxy, String> {
        // A fake daemon cannot connect to a host proxy. Keep socket coverage in cli_proxy's tests.
        #[cfg(test)]
        if self.fake_proxy {
            return Ok(Proxy::stand_in(12345));
        }
        Proxy::start(cli == Cli::Claude)
    }

    fn control(&self, args: &[&str]) -> Result<(String, String, bool), String> {
        let mut cmd = self.command();
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        run_command(cmd, "", CONTROL_TIMEOUT)
    }

    /// How containers of this daemon share folders and connections with the server.
    fn sharing(&self) -> Sharing {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            let info = self.control(&["info", "--format", "{{.OperatingSystem}} {{.SecurityOptions}}"])
                .map(|(info, _, _)| info).unwrap_or_default();
            // /proc/self belongs to the user this server runs as
            if let Ok(me) = std::fs::metadata("/proc/self") {
                return Sharing::on_linux(&info, me.uid(), me.gid());
            }
        }
        Sharing::desktop()
    }

    pub(crate) fn daemon_running(&self) -> bool {
        self.control(&["info", "--format", "{{.ServerVersion}}"])
            .is_ok_and(|(_, _, ok)| ok)
    }

    pub(crate) fn has_image(&self) -> bool {
        self.control(&["image", "inspect", IMAGE]).is_ok_and(|(_, _, ok)| ok)
    }

    pub(crate) fn require_image(&self) -> Result<(), String> {
        if self.has_image() {
            Ok(())
        } else if self.daemon_running() {
            Err(format!("The Docker image {IMAGE} is unavailable. Run `basewright cli-image build` on this server."))
        } else {
            Err(DOCKER_DOWN.into())
        }
    }

    fn setup(&self, args: &[&str], message: &str) -> Result<(), String> {
        if self.control(args).is_ok_and(|(_, _, ok)| ok) {
            return Ok(());
        }
        Err(if self.daemon_running() {
            message
        } else {
            DOCKER_DOWN
        }
        .into())
    }

    pub(crate) fn version(&self, cli: Cli) -> Result<String, String> {
        self.require_image()?;
        let name = unique_name("version");
        let _cleanup = Container::new(self.clone(), name.clone());
        match self.control(&[
            "run",
            "--rm",
            "--pull",
            "never",
            "--name",
            &name,
            IMAGE,
            cli.program(),
            "--version",
        ]) {
            Ok((stdout, _, true)) => Ok(stdout),
            _ if !self.daemon_running() => Err(DOCKER_DOWN.into()),
            _ => Err(format!(
                "Could not check {} in the Docker image {IMAGE}.",
                cli.program()
            )),
        }
    }

    pub(crate) fn build_image(&self, capture: bool) -> Result<(), BuildError> {
        if !self.daemon_running() {
            return Err(DOCKER_DOWN.to_string().into());
        }
        let context = CliScratchDir::new("cli-image")?;
        for (name, text) in [("Dockerfile", DOCKERFILE), ("relay.js", RELAY), ("check.js", CHECK), ("package.json", PACKAGE), ("package-lock.json", PACKAGE_LOCK)] {
            std::fs::write(context.0.join(name), text).map_err(|e| e.to_string())?;
        }
        let mut command = self.command();
        command.args(["build", "-t", IMAGE]).arg(&context.0);
        if !capture {
            return if command.status().map_err(|_| DOCKER_DOWN.to_string())?.success() {
                Ok(())
            } else {
                Err(format!("Could not build the Docker image {IMAGE}.").into())
            };
        }

        // Keep stdout and stderr in their original order and retain only the end.
        let (mut reader, writer) = io::pipe().map_err(|e| e.to_string())?;
        command.env("BUILDKIT_PROGRESS", "plain").stdin(Stdio::null())
            .stdout(writer.try_clone().map_err(|e| e.to_string())?).stderr(writer);
        let mut child = command.spawn().map_err(|_| DOCKER_DOWN.to_string())?;
        drop(command);
        const LOG_BYTES: usize = 16 * 1024;
        let mut tail = Vec::new();
        let mut chunk = [0; 4096];
        let read = loop {
            match reader.read(&mut chunk) {
                Ok(0) => break Ok(()),
                Ok(n) => {
                    tail.extend_from_slice(&chunk[..n]);
                    tail.drain(..tail.len().saturating_sub(LOG_BYTES));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => break Err(e),
            }
        };
        drop(reader);
        let status = child.wait().map_err(|e| e.to_string())?;
        read.map_err(|e| e.to_string())?;
        if status.success() {
            return Ok(());
        }
        let output = strip_ansi(&String::from_utf8_lossy(&tail).replace("\r\n", "\n"));
        let lines: Vec<_> = output.trim_end().lines().rev().take(40).collect();
        let detail = lines.into_iter().rev().collect::<Vec<_>>().join("\n");
        Err(BuildError {
            message: build_message(&output).into(),
            details: (!detail.is_empty()).then_some(detail),
        })
    }
}

pub(crate) fn image_command(args: &[String]) -> i32 {
    if !matches!(args, [action] if action == "build") {
        eprintln!("Usage: basewright cli-image build");
        return 1;
    }
    match Docker::configured().build_image(false) {
        Ok(()) => {
            println!("Built {IMAGE}");
            0
        }
        Err(e) => {
            eprintln!("{}", e.message);
            1
        }
    }
}

pub(crate) fn unique_name(run: &str) -> String {
    let short: String = run
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect();
    let id = basewright_core::new_id();
    format!("bw-{short}-{}", &id[12..])
}

pub(crate) struct Container {
    docker: Docker,
    name: String,
}

impl Container {
    pub(crate) fn new(docker: Docker, name: String) -> Self {
        Self { docker, name }
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let _ = self.docker.control(&["rm", "-f", &self.name]);
    }
}

pub(crate) struct Run {
    docker: Docker,
    network: String,
    outbound_network: String,
    gateway: String,
    name: String,
    proxy: Proxy,
    sharing: Sharing,
    #[cfg(unix)]
    sockets: Option<(crate::cli_proxy::Sockets, CliScratchDir)>,
    work: String,
}

impl Run {
    pub(crate) fn start(
        docker: Docker,
        cli: Cli,
        run: &str,
        portal_url: &str,
    ) -> Result<Self, String> {
        docker.require_image()?;
        let (portal_host, portal_port) = url::Url::parse(portal_url)
            .ok()
            .and_then(|url| Some((url.host_str()?.trim_matches(['[', ']']).to_owned(), url.port_or_known_default()?)))
            .ok_or("This server has no address of its own for the command line to call back")?;
        let proxy = docker.proxy(cli)?;
        let sharing = docker.sharing();
        #[cfg(unix)]
        let sockets = sharing.sockets.then(|| {
            let dir = CliScratchDir::new("relay")?;
            let sockets = crate::cli_proxy::Sockets::start(vec![
                (dir.0.join("portal.sock"), portal_host, portal_port),
                (dir.0.join("proxy.sock"), "127.0.0.1".into(), proxy.port()),
            ]);
            Ok::<_, String>((sockets.map_err(|e| format!("Could not open the CLI relay's sockets: {e}"))?, dir))
        }).transpose()?;
        #[cfg(not(unix))]
        let _ = portal_host;
        let name = unique_name(run);
        let resources = Self {
            docker,
            network: format!("{name}-net"),
            outbound_network: format!("{name}-out"),
            gateway: format!("{name}-gw"),
            name,
            proxy,
            sharing,
            #[cfg(unix)]
            sockets,
            work: format!("/work/{run}"),
        };
        resources.docker.setup(
            &["network", "create", "--internal", &resources.network],
            "Could not create the CLI's Docker network.",
        )?;
        resources.docker.setup(
            &["network", "create", &resources.outbound_network],
            "Could not create the CLI relay's outbound Docker network.",
        )?;
        let relay = relay_args(
            &resources.gateway,
            &resources.outbound_network,
            &resources.sharing,
            &resources.routes(portal_port),
        );
        let relay: Vec<_> = relay.iter().map(String::as_str).collect();
        resources
            .docker
            .setup(&relay, "Could not start the CLI's Docker relay.")?;
        resources.docker.setup(
            &["network", "connect", &resources.network, &resources.gateway],
            "Could not connect the Docker relay to the CLI's network.",
        )?;
        Ok(resources)
    }

    /// Where the relay sends the CLI's two connections, with the folder to mount for them.
    fn routes(&self, portal: u16) -> Routes {
        #[cfg(unix)]
        if let Some((_, dir)) = &self.sockets {
            return Routes {
                mount: Some(format!("{}:{SOCKETS}", dir.0.display())),
                portal: format!("{SOCKETS}/portal.sock"),
                proxy: format!("{SOCKETS}/proxy.sock"),
            };
        }
        Routes {
            mount: None,
            portal: format!("host.docker.internal:{portal}"),
            proxy: format!("host.docker.internal:{}", self.proxy.port()),
        }
    }

    /// Try, in the container a task gets, what every task needs.
    pub(crate) fn check(&self, cli: Cli, dir: &Path, config: &Path) -> Result<(), String> {
        let mut cmd = self.container(cli, dir, config, &[]);
        cmd.args([IMAGE, "node", "/opt/basewright/check.js", &self.gateway, &self.work, cli.home()]);
        let (said, _, ok) = run_command(cmd, "", CHECK_TIMEOUT)?;
        if ok {
            return Ok(());
        }
        Err(match said.trim() {
            "folders" => "The container cannot write to the folders Basewright shares with it.",
            "server" => "The container cannot reach this Basewright server.",
            "proxy" => "The container cannot reach the server's filtering proxy.",
            _ if !self.daemon_running() => DOCKER_DOWN,
            _ => "Could not try the container. Run `basewright cli-image build` on this server and check again.",
        }.into())
    }

    pub(crate) fn work(&self) -> &str {
        &self.work
    }

    pub(crate) fn mcp_base(&self) -> String {
        format!("http://{}:8480", self.gateway)
    }

    pub(crate) fn command(
        &self,
        cli: Cli,
        dir: &Path,
        config: &Path,
        env: &[(&str, &str)],
    ) -> Command {
        let mut cmd = self.container(cli, dir, config, env);
        cmd.args([IMAGE, cli.program()]);
        cmd
    }

    fn container(&self, cli: Cli, dir: &Path, config: &Path, env: &[(&str, &str)]) -> Command {
        let mut cmd = self.docker.command();
        cmd.args(run_args(
            &self.name,
            &self.network,
            &self.gateway,
            &self.work,
            &self.sharing,
            cli,
            dir,
            config,
        ));
        // Passing names alone keeps credential values out of the host argv.
        for (key, value) in env {
            cmd.args(["-e", key]).env(key, value);
        }
        cmd.current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    pub(crate) fn daemon_running(&self) -> bool {
        self.docker.daemon_running()
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.docker.control(&["rm", "-f", &self.name]);
        let _ = self.docker.control(&["rm", "-f", &self.gateway]);
        let _ = self.docker.control(&["network", "rm", &self.network]);
        let _ = self
            .docker
            .control(&["network", "rm", &self.outbound_network]);
        // Dropping proxy then shuts down its listener and active tunnels.
    }
}

pub(crate) fn daemon_error() -> String {
    DOCKER_DOWN.into()
}

struct Routes {
    mount: Option<String>,
    portal: String,
    proxy: String,
}

fn relay_args(gateway: &str, network: &str, sharing: &Sharing, routes: &Routes) -> Vec<String> {
    let mut args: Vec<String> = [
        "run",
        "-d",
        "--rm",
        "--pull",
        "never",
        "--name",
        gateway,
        "--network",
        network,
        "--read-only",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--memory",
        "64m",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    args.extend(sharing.args().into_iter().filter_map(|arg| arg.into_string().ok()));
    if let Some(mount) = &routes.mount {
        args.extend(["-v".into(), mount.clone()]);
    }
    args.extend([IMAGE, "node", "/opt/basewright/relay.js"].map(String::from));
    args.extend([format!("8480:{}", routes.portal), format!("3128:{}", routes.proxy)]);
    args
}

fn mount(source: &Path, target: &str) -> OsString {
    let mut result = source.as_os_str().to_owned();
    result.push(":");
    result.push(target);
    result
}

fn run_args(
    name: &str,
    network: &str,
    gateway: &str,
    work: &str,
    sharing: &Sharing,
    cli: Cli,
    dir: &Path,
    config: &Path,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "run",
        "--rm",
        "-i",
        "--pull",
        "never",
        "--name",
        name,
        "--network",
        network,
        "--read-only",
        "--tmpfs",
        "/tmp:rw,size=256m",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--pids-limit",
        "256",
        "--memory",
        "2g",
        "--cpus",
        "2",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    args.extend(sharing.args());
    args.extend(["-w".into(), work.into()]);
    args.extend([
        "-v".into(),
        mount(dir, work),
        "-v".into(),
        mount(config, cli.home()),
    ]);
    let proxy = format!("http://{gateway}:3128");
    for setting in [
        "HOME=/home/agent".into(),
        "TMPDIR=/tmp".into(),
        cli.config_env().into(),
        format!("NO_PROXY={gateway},localhost,127.0.0.1"),
        format!("no_proxy={gateway},localhost,127.0.0.1"),
        format!("HTTPS_PROXY={proxy}"),
        format!("HTTP_PROXY={proxy}"),
        format!("https_proxy={proxy}"),
        format!("http_proxy={proxy}"),
        format!("ALL_PROXY={proxy}"),
        format!("all_proxy={proxy}"),
    ] {
        args.extend(["-e".into(), OsString::from(setting)]);
    }
    args
}

pub(crate) fn signin_command(docker: &Docker, cli: Cli, name: &str, config: &Path) -> Command {
    let mut cmd = docker.command();
    cmd.args(["run", "--rm", "--pull", "never"]).args(docker.sharing().args());
    if cli == Cli::Claude {
        cmd.arg("-i");
    }
    cmd.args(["-t", "--name", name, "-v"])
        .arg(mount(config, cli.home()))
        .args(["-e", "HOME=/home/agent", "-e", cli.config_env(), IMAGE, cli.program()]);
    match cli {
        Cli::Claude => cmd.arg("setup-token"),
        Cli::Codex => cmd.args(["login", "--device-auth"]),
    };
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn docker_path_resolves_links_and_bare_names() {
        use std::os::unix::fs::symlink;
        let tmp = CliScratchDir::new("docker-path").unwrap();
        let bin = tmp.0.join("bin");
        let helpers = tmp.0.join("Docker Desktop");
        std::fs::create_dir(&bin).unwrap();
        std::fs::create_dir(&helpers).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let target = helpers.join("docker");
        std::fs::write(&target, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let helpers = helpers.canonicalize().unwrap();
        let link = bin.join("docker");
        symlink(target, &link).unwrap();
        let current = std::env::join_paths([&tmp.0, &bin, &helpers, &bin, &tmp.0.join("missing")]).unwrap();
        for path in [link.as_path(), Path::new("docker")] {
            assert_eq!(docker_path(path, Some(&current)), std::env::join_paths([&bin, &helpers, &tmp.0]).unwrap());
        }
        assert_eq!(docker_path(&tmp.0.join("missing/docker"), None), OsString::new());
    }

    #[test]
    fn classifies_build_failures() {
        for (markers, reason) in [
            (&["error getting credentials", "docker-credential-desktop"][..], "Docker could not reach its sign-in helper."),
            (&["toomanyrequests", "rate limit"], "Docker Hub is limiting downloads; try again later."),
            (&["no space left"], "Docker is out of disk space."),
            (&["dial tcp", "i/o timeout", "no such host", "TLS handshake"], "Docker could not download the base image."),
        ] {
            for marker in markers {
                assert_eq!(build_message(marker), format!("Could not build the container image: {reason}"));
            }
        }
        assert_eq!(build_message("unknown"), "Could not build the container image.");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn docker_engine_on_linux_gets_the_servers_user_and_sockets() {
        let engine = |info: &str, uid| Sharing::on_linux(info, uid, 1000);
        let plain = "Ubuntu 24.04 LTS [name=apparmor name=seccomp,profile=builtin]";
        assert_eq!(engine("Docker Desktop [name=seccomp]", 1000), Sharing::desktop());
        let mine = engine(plain, 1000);
        assert_eq!(mine, Sharing { user: "1000:1000".into(), sockets: true, host_users: false });
        assert_eq!(engine("Debian [name=rootless]", 1000).user, "0:0");
        assert_eq!(engine("Debian [name=userns]", 1000).args(), ["--user", "1000:1000", "--userns=host"]);
        let relay = relay_args("gw", "out", &mine, &Routes {
            mount: Some("/tmp/x:/run/basewright".into()), portal: "/run/basewright/portal.sock".into(), proxy: "/run/basewright/proxy.sock".into(),
        });
        assert_eq!(&relay[relay.len() - 9..], [
            "--user", "1000:1000", "-v", "/tmp/x:/run/basewright", IMAGE, "node", "/opt/basewright/relay.js",
            "8480:/run/basewright/portal.sock", "3128:/run/basewright/proxy.sock",
        ]);
    }

    #[test]
    fn relay_and_workload_arguments() {
        assert_eq!(
            relay_args("bw-gw", "bw-out", &Sharing::desktop(), &Routes {
                mount: None, portal: "host.docker.internal:8080".into(), proxy: "host.docker.internal:1234".into(),
            }),
            [
                "run",
                "-d",
                "--rm",
                "--pull",
                "never",
                "--name",
                "bw-gw",
                "--network",
                "bw-out",
                "--read-only",
                "--cap-drop",
                "ALL",
                "--security-opt",
                "no-new-privileges",
                "--memory",
                "64m",
                "--user",
                IMAGE_USER,
                IMAGE,
                "node",
                "/opt/basewright/relay.js",
                "8480:host.docker.internal:8080",
                "3128:host.docker.internal:1234",
            ]
        );
        for (cli, config_var, home) in [
            (
                Cli::Claude,
                "CLAUDE_CONFIG_DIR=/home/agent/.claude",
                "/home/agent/.claude",
            ),
            (
                Cli::Codex,
                "CODEX_HOME=/home/agent/.codex",
                "/home/agent/.codex",
            ),
        ] {
            let args = run_args(
                "bw-cli",
                "bw-net",
                "bw-gw",
                "/work/run",
                &Sharing::desktop(),
                cli,
                Path::new("/host/run"),
                Path::new("/host/provider"),
            );
            let args: Vec<_> = args.iter().map(|a| a.to_str().unwrap()).collect();
            assert_eq!(
                &args[..32],
                [
                    "run",
                    "--rm",
                    "-i",
                    "--pull",
                    "never",
                    "--name",
                    "bw-cli",
                    "--network",
                    "bw-net",
                    "--read-only",
                    "--tmpfs",
                    "/tmp:rw,size=256m",
                    "--cap-drop",
                    "ALL",
                    "--security-opt",
                    "no-new-privileges",
                    "--pids-limit",
                    "256",
                    "--memory",
                    "2g",
                    "--cpus",
                    "2",
                    "--user",
                    "10001:10001",
                    "-w",
                    "/work/run",
                    "-v",
                    "/host/run:/work/run",
                    "-v",
                    &format!("/host/provider:{home}"),
                    "-e",
                    "HOME=/home/agent",
                ]
            );
            for env in [
                config_var,
                "TMPDIR=/tmp",
                "NO_PROXY=bw-gw,localhost,127.0.0.1",
                "HTTPS_PROXY=http://bw-gw:3128",
                "HTTP_PROXY=http://bw-gw:3128",
            ] {
                assert!(args.windows(2).any(|pair| pair == ["-e", env]));
            }
            assert_eq!(args.iter().filter(|&&arg| arg == "-v").count(), 2);
            assert!(!args.contains(&"--privileged"));
            let signin = signin_command(
                &Docker::stand_in("docker"),
                cli,
                "bw-login",
                Path::new("/host/provider"),
            );
            let signin: Vec<_> = signin.get_args().map(|arg| arg.to_str().unwrap()).collect();
            assert_eq!(signin.contains(&"-i"), cli == Cli::Claude);
            assert!(signin.contains(&"-t") && signin.contains(&config_var));
            assert!(signin.contains(&format!("/host/provider:{home}").as_str()));
        }
    }
}
