//! The macOS Seatbelt profile for a single CLI process and its children.
use std::path::Path;

#[cfg(target_os = "macos")]
use std::{path::PathBuf, process::Command};

#[cfg(target_os = "macos")]
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const INVALID_PATH: &str = "A path cannot be used in the CLI sandbox profile.";

pub(crate) fn enabled(setting: Option<&str>) -> bool {
    setting != Some("off")
}

enum SignIn<'a> {
    Own(&'a Path),
    ServerClaude(&'a Path),
}

fn profile_path(path: &Path) -> Result<&str, String> {
    path.to_str()
        .filter(|p| path.is_absolute() && !p.contains(['"', '\\', '\n', '\r', '\0']))
        .ok_or_else(|| INVALID_PATH.into())
}

fn regex_escape(path: &str) -> String {
    let mut escaped = String::new();
    for c in path.chars() {
        if ".^$*+?()[]{}|".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

fn profile(
    run_dir: &Path,
    install_root: &Path,
    server_port: Option<u16>,
    proxy: u16,
    sign_in: SignIn<'_>,
) -> Result<String, String> {
    let run = profile_path(run_dir)?;
    let install = profile_path(install_root)?;
    let run_regex = regex_escape(run);
    let server_network = server_port
        .map(|port| format!(r#" (remote tcp "localhost:{port}")"#))
        .unwrap_or_default();
    let sign_in = match sign_in {
        SignIn::Own(path) => {
            let home = profile_path(path)?;
            format!(r#"(allow file-read* file-write* (subpath "{home}"))"#)
        }
        SignIn::ServerClaude(path) => {
            let home = profile_path(path)?;
            let home_regex = regex_escape(home);
            // Claude Code replaces every character outside ASCII letters and digits with '-'.
            let project = run.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
            // Claude Code needs Keychain write access to save refreshed sign-in tokens.
            format!(
                r##"(allow file-read* file-write* (literal "{home}/.claude.json") (regex #"^{home_regex}/\.claude\.json\..*") (subpath "{home}/.claude/projects/{project}") (subpath "{home}/.claude/statsig") (subpath "{home}/.claude/todos") (subpath "{home}/.claude/session-env") (subpath "{home}/.claude/shell-snapshots") (subpath "{home}/.claude/debug") (subpath "{home}/.claude/telemetry") (subpath "{home}/Library/Keychains"))
(allow file-read* (literal "{home}/.claude") (literal "{home}/.claude/projects") (literal "{home}"))"##
            )
        }
    };
    Ok(format!(
        r##"(version 1)
(deny default)
(allow process-exec process-fork signal)
(allow sysctl-read)
(allow mach-lookup)
(allow ipc-posix-shm ipc-posix-sem)
(allow file-read-metadata)
(allow system-socket)
(allow file-read* (subpath "/usr") (subpath "/System") (subpath "/Library") (subpath "/bin") (subpath "/private/etc") (subpath "/private/var/db") (subpath "/opt/homebrew") (subpath "/dev") (literal "/") (literal "/etc") (literal "/var") (literal "/private") (literal "/tmp") (subpath "{install}"))
(allow file-read* file-write* (subpath "{run}") (subpath "/dev"))
(allow network-outbound{server_network} (remote tcp "localhost:{proxy}") (remote unix-socket (path-regex #"^{run_regex}/")))
(allow network-bind (local unix-socket (path-regex #"^{run_regex}/")))
(allow network-inbound (local unix-socket (path-regex #"^{run_regex}/")))
{sign_in}
"##
    ))
}

#[cfg(target_os = "macos")]
fn executable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    path.is_file()
        && std::ffi::CString::new(path.as_os_str().as_bytes())
            .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 })
}

#[cfg(target_os = "macos")]
fn resolve(program: &str) -> Result<PathBuf, String> {
    let path = Path::new(program);
    let candidate = if program.contains('/') {
        executable(path).then(|| path.to_path_buf())
    } else {
        let search = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
        std::env::split_paths(&search)
            .map(|dir| dir.join(program))
            .find(|path| executable(path))
    };
    candidate
        .and_then(|path| path.canonicalize().ok())
        .ok_or_else(|| {
            format!("`{program}` is not installed on this server, or not on the server's PATH")
        })
}

#[cfg(target_os = "macos")]
pub(crate) fn command(
    program: &str,
    dir: &Path,
    own_home: Option<&Path>,
    local_url: &str,
    proxy: u16,
) -> Result<Command, String> {
    if !executable(Path::new(SANDBOX_EXEC)) {
        return Err("The CLI sandbox needs /usr/bin/sandbox-exec on this server.".into());
    }
    let resolved = resolve(program)?;
    let install = resolved
        .parent()
        .and_then(Path::parent)
        .ok_or("Could not find the CLI install folder for the sandbox.")?;
    let server_home = std::env::home_dir();
    let broad_roots = [
        server_home
            .as_deref()
            .and_then(|path| path.canonicalize().ok()),
        std::env::temp_dir().canonicalize().ok(),
        Some(PathBuf::from("/private/var/folders")),
    ];
    if broad_roots
        .into_iter()
        .flatten()
        .any(|path| path.starts_with(install))
    {
        return Err("The CLI install folder is too broad for the sandbox.".into());
    }
    let canonical = |path: &Path| -> Result<PathBuf, String> {
        profile_path(path)?;
        path.canonicalize()
            .map_err(|_| "Could not resolve a folder for the CLI sandbox.".into())
    };
    let run = canonical(dir)?;
    let home = match own_home {
        Some(path) => canonical(path)?,
        None => canonical(
            &server_home.ok_or("Could not find this server's home folder for Claude Code.")?,
        )?,
    };
    let sign_in = if own_home.is_some() {
        SignIn::Own(&home)
    } else {
        SignIn::ServerClaude(&home)
    };
    let server_port = if local_url.is_empty() {
        None
    } else {
        Some(
            url::Url::parse(local_url)
                .ok()
                .and_then(|url| url.port_or_known_default())
                .ok_or("Could not find the server port for the CLI sandbox.")?,
        )
    };
    let mut command = Command::new(SANDBOX_EXEC);
    command
        .current_dir(dir)
        .arg("-p")
        .arg(profile(&run, install, server_port, proxy, sign_in)?)
        .arg(resolved);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_is_on_unless_turned_off() {
        assert!(enabled(None));
        assert!(enabled(Some("")));
        assert!(enabled(Some("on")));
        assert!(!enabled(Some("off")));
    }

    #[test]
    fn profile_grants_only_the_requested_config_and_paths() {
        let run = Path::new("/private/tmp/run.2+[test]");
        let install = Path::new("/opt/claude/2");
        let home = Path::new("/Users/test.home");
        let shared = profile(run, install, Some(8080), 54321, SignIn::ServerClaude(home)).unwrap();
        assert!(shared.contains(r#"(subpath "/private/tmp/run.2+[test]")"#));
        assert!(shared.contains(r#"(subpath "/opt/claude/2")"#));
        assert!(shared.contains(r#"(remote tcp "localhost:8080") (remote tcp "localhost:54321")"#));
        assert_eq!(
            shared
                .matches(r##"(path-regex #"^/private/tmp/run\.2\+\[test\]/")"##)
                .count(),
            3
        );
        assert!(!shared.contains("/private/var/folders"));
        assert!(shared.lines().any(|rule| {
            rule.starts_with("(allow file-read* file-write* ")
                && rule.contains(r#"(subpath "/Users/test.home/Library/Keychains")"#)
        }));
        let home_rules: Vec<_> = shared
            .split('"')
            .filter(|part| part.starts_with("/Users/test.home") || part.starts_with("^/Users"))
            .collect();
        assert_eq!(
            home_rules,
            [
                "/Users/test.home/.claude.json",
                r"^/Users/test\.home/\.claude\.json\..*",
                "/Users/test.home/.claude/projects/-private-tmp-run-2--test-",
                "/Users/test.home/.claude/statsig",
                "/Users/test.home/.claude/todos",
                "/Users/test.home/.claude/session-env",
                "/Users/test.home/.claude/shell-snapshots",
                "/Users/test.home/.claude/debug",
                "/Users/test.home/.claude/telemetry",
                "/Users/test.home/Library/Keychains",
                "/Users/test.home/.claude",
                "/Users/test.home/.claude/projects",
                "/Users/test.home",
            ]
        );
        let own = profile(
            run,
            install,
            None,
            54321,
            SignIn::Own(Path::new("/data/agents/cli/test/codex")),
        )
        .unwrap();
        assert!(own
            .contains(r#"(allow file-read* file-write* (subpath "/data/agents/cli/test/codex"))"#));
        assert!(!own.contains("/Users/"));
        assert!(!own.contains("Library/Keychains"));
    }

    #[test]
    fn profile_rejects_unsafe_paths() {
        let valid = Path::new("/valid");
        for path in ["/invalid\"path", "/invalid\\path", "/invalid\npath"] {
            let path = Path::new(path);
            assert_eq!(
                profile(path, valid, None, 8080, SignIn::Own(valid)).unwrap_err(),
                INVALID_PATH
            );
            assert_eq!(
                profile(valid, path, None, 8080, SignIn::Own(valid)).unwrap_err(),
                INVALID_PATH
            );
            assert_eq!(
                profile(valid, valid, None, 8080, SignIn::Own(path)).unwrap_err(),
                INVALID_PATH
            );
            assert_eq!(
                profile(valid, valid, None, 8080, SignIn::ServerClaude(path)).unwrap_err(),
                INVALID_PATH
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn wrapper_uses_the_real_binary_and_its_install_folder() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let base =
            std::env::temp_dir().join(format!("basewright-cli-path-{}", basewright_core::new_id()));
        let install = base.join("install");
        let bin = install.join("bin");
        let run = base.join("run");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir(&run).unwrap();
        let real = bin.join("cli");
        let alias = base.join("cli");
        std::fs::write(&real, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
        symlink(&real, &alias).unwrap();
        let cmd = command(
            alias.to_str().unwrap(),
            &run,
            Some(&run),
            "http://127.0.0.1:9000",
            9001,
        )
        .unwrap();
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(cmd.get_program(), SANDBOX_EXEC);
        assert_eq!(args[0], "-p");
        assert_eq!(args[2], real.canonicalize().unwrap());
        let profile = args[1].to_str().unwrap();
        assert!(profile.contains(install.canonicalize().unwrap().to_str().unwrap()));
        assert!(profile.contains(r#"(remote tcp "localhost:9000") (remote tcp "localhost:9001")"#));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn sandbox_denies_reads_outside_the_run_directory() {
        let base =
            std::env::temp_dir().join(format!("basewright-sandbox-{}", basewright_core::new_id()));
        let run = base.join("run");
        std::fs::create_dir_all(&run).unwrap();
        let outside = base.join("outside.txt");
        let inside = run.join("inside.txt");
        std::fs::write(&outside, "outside").unwrap();
        std::fs::write(&inside, "inside").unwrap();
        let profile = profile(
            &run.canonicalize().unwrap(),
            Path::new("/bin"),
            Some(8080),
            8081,
            SignIn::ServerClaude(&base.canonicalize().unwrap().join("home")),
        )
        .unwrap();
        let read = |path: &Path| {
            Command::new(SANDBOX_EXEC)
                .args(["-p", &profile, "/bin/cat"])
                .arg(path)
                .output()
                .unwrap()
        };
        let denied = read(&outside);
        let allowed = read(&inside);
        std::fs::remove_dir_all(&base).unwrap();
        assert!(
            allowed.status.success(),
            "sandboxed cat inside failed: {}",
            String::from_utf8_lossy(&allowed.stderr)
        );
        assert_eq!(allowed.stdout, b"inside");
        assert!(!denied.status.success());
    }
}
