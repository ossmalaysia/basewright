//! What someone typed that Basewright doesn't know. It used to be dropped without a word: `update --chek`
//! updated, `serve --port=9000` answered on 8080, and `user add --db=other.db` wrote to ./basewright.db.

use basewright_core::strict::nearest;

/// Each command that reads its own options one by one: those with a value, then those without.
/// `import`, `export`, `connector` and `source` check theirs themselves.
const OPTIONS: &[(&str, &[&str], &[&str])] = &[
    ("dev", &["--template", "--contract", "--db", "--database-url", "--port", "--tunnel", "--cloudflared"], &["--trust-proxy"]),
    ("serve", &["--contract", "--db", "--database-url", "--host", "--port", "--public-url", "--tunnel", "--cloudflared"], &["--trust-proxy", "--production", "--dev"]),
    ("service", &["--name", "--dir", "--host", "--port", "--public-url", "--tunnel", "--cloudflared"], &["--trust-proxy"]),
    ("init", &["--template"], &[]),
    ("validate", &[], &[]),
    ("skills", &["--for"], &[]),
    ("claude-skill", &["--for"], &[]),
    ("user", &["--name", "--roles", "--role", "--password", "--contract", "--db", "--database-url"], &[]),
    ("key", &["--name", "--scope", "--roles", "--contract", "--db", "--database-url"], &[]),
    ("pull", &["--url", "--key", "--contract"], &["--force"]),
    ("diff", &["--url", "--key", "--contract", "--summary"], &[]),
    ("propose", &["--url", "--key", "--contract", "--summary"], &[]),
    ("test", &["--contract"], &["--json"]),
    ("automation", &["--contract", "--db", "--database-url", "--batch"], &["--json"]),
    ("asset", &["--contract", "--db", "--database-url"], &[]),
    ("remote-access", &["--contract", "--db", "--cloudflared", "--hostname", "--name", "--port"], &["--json"]),
    ("mcp", &["--contract", "--db", "--database-url", "--scope"], &[]),
    ("backup", BACKUP, &["--path-style"]),
    ("restore", BACKUP, &["--path-style"]),
    ("update", &["--version"], &["--check"]),
];
const BACKUP: &[&str] = &["--out", "--to", "--key", "--keep", "--contract", "--db", "--database-url", "--endpoint", "--region", "--bucket", "--account"];

/// Other commands, for a mistyped name.
const OTHERS: &[&str] = &["templates", "import", "export", "connector", "source", "help", "version"];

/// Started by a service, a schedule or an AI client, where nobody is there to type it again:
/// these say what they don't use and go on, as they always did.
const GO_ON: &[&str] = &["serve", "mcp", "backup"];

/// The first option that the command doesn't know, in words. Never its value: that can be a password or a key.
fn unknown(command: &str, rest: &[String]) -> Option<String> {
    let (_, valued, flags) = OPTIONS.iter().find(|(name, ..)| *name == command)?;
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        if valued.contains(&arg.as_str()) {
            args.next();
            continue;
        }
        if flags.contains(&arg.as_str()) {
            continue;
        }
        if !arg.starts_with('-') {
            if matches!(command, "serve" | "dev") {
                return Some(format!("`basewright {command}` takes options only. See `basewright help {command}`."));
            }
            continue;
        }
        let name = arg.split('=').next().unwrap_or_default();
        let serve = &OPTIONS[1];
        if command == "dev" && !valued.contains(&name) && (serve.1.contains(&name) || serve.2.contains(&name)) {
            return Some(format!("`basewright dev` has no `{name}`, only `basewright serve` has."));
        }
        return Some(match nearest(name, valued.iter().chain(*flags).copied()) {
            Some((0, _)) if flags.contains(&name) => format!("Write `{name}` alone, without `=`."),
            Some((0, _)) => format!("Write `{name} <value>` with a space, not with `=`."),
            Some((1..=2, close)) => format!("`basewright {command}` doesn't know `{name}`. Did you mean `{close}`?"),
            _ => format!("`basewright {command}` doesn't know `{name}`. See `basewright help {command}`."),
        });
    }
    None
}

/// Whether to stop here, before anything is written, so that the person can correct it.
pub fn stop(command: &str, rest: &[String]) -> bool {
    let Some(problem) = unknown(command, rest) else { return false };
    // `dev` stands in scripts too. It stops only while it would still write the first contract.yaml.
    let started = command == "dev" && std::path::Path::new(&crate::opt(rest, "--contract", "contract.yaml")).exists();
    if started || GO_ON.contains(&command) {
        eprintln!("warning: {problem} Going on without it.");
        return false;
    }
    eprintln!("error: {problem} Nothing was changed.");
    true
}

pub fn no_command(typed: &str) -> String {
    let names = OPTIONS.iter().map(|(name, ..)| *name).chain(OTHERS.iter().copied());
    match nearest(typed, names) {
        Some((..=2, close)) => format!("error: there is no command `{typed}`. Did you mean `basewright {close}`?"),
        _ => format!("error: there is no command `{typed}`. See them all with  basewright help"),
    }
}

/// `--port`, else what the environment says, else 8080. Kubernetes sets BASEWRIGHT_PORT to an address: that isn't a mistake of the person.
pub fn port(rest: &[String], fallback: Option<String>) -> u16 {
    let given = crate::opt(rest, "--port", "");
    if let Ok(port) = given.parse() {
        return port;
    }
    let port = fallback.and_then(|p| p.parse().ok()).unwrap_or(8080);
    if !given.is_empty() {
        eprintln!("warning: --port must be a number up to 65535. Using {port}.");
    }
    port
}

/// Why the server can't answer on this port, and what to do.
pub fn cannot_listen(host: &str, port: u16, command: &str, kind: Option<std::io::ErrorKind>, error: &str) -> String {
    let other = if port < 1024 { 8080 } else if port == u16::MAX { 8081 } else { port + 1 };
    let choose = format!("basewright {command} --port {other}");
    match kind {
        Some(std::io::ErrorKind::AddrInUse) => format!(
            "error: port {port} is in use on this computer.\n       If Basewright is running already, open http://localhost:{port}\n       To start this one beside it, choose another port:  {choose}"
        ),
        Some(std::io::ErrorKind::PermissionDenied) => format!("error: port {port} isn't allowed for this account or on this computer. Choose another:  {choose}"),
        _ => format!("error: cannot listen on {host}, port {port}: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn says_what_it_does_not_know_and_never_the_value() {
        for (line, words) in [
            ("update --chek", "Did you mean `--check`?"),
            ("serve --prot 9000", "Did you mean `--port`?"),
            ("serve --port=9000", "Write `--port <value>` with a space"),
            ("serve --trust-proxy=1", "Write `--trust-proxy` alone"),
            ("serve 9000", "takes options only"),
            ("dev crm", "takes options only"),
            ("dev --template=crm", "Write `--template <value>` with a space"),
            ("user add --name ali --password=Secret-1", "Write `--password <value>`"),
            ("user add --name ali --db=other.db", "Write `--db <value>`"),
            ("service install --database-url postgres://u:Secret-1@h/db", "doesn't know `--database-url`"),
            ("validate --contract other.yaml", "doesn't know `--contract`"),
            ("backup --to folder:/b --kep 5", "Did you mean `--keep`?"),
            ("init --verbose", "See `basewright help init`."),
            ("dev --host 0.0.0.0", "only `basewright serve` has"),
            ("dev --prot 9100", "Did you mean `--port`?"),
        ] {
            let all = args(line);
            let said = unknown(&all[0], &all[1..]).unwrap_or_else(|| panic!("{line}: nothing said"));
            assert!(said.contains(words), "{line}: {said}");
            assert!(!said.contains("Secret-1") && !said.contains("9000"), "{line}: {said}");
        }
    }

    #[test]
    fn the_first_contract_is_not_written_by_mistake_and_what_runs_goes_on() {
        assert!(stop("dev", &args("--template=crm --contract /nowhere/contract.yaml")));
        assert!(!stop("dev", &args("--host 0.0.0.0 --contract Cargo.toml")));
        assert!(stop("update", &args("--chek")));
        for command in ["serve --port=9000", "mcp --verbose", "backup --out /b --kep 5"] {
            let all = args(command);
            assert!(!stop(&all[0], &all[1..]), "{command}");
        }
    }

    /// Every option in the help of a command is one it takes, and a password may start with a dash.
    #[test]
    fn knows_everything_the_help_names() {
        for (command, valued, flags) in OPTIONS {
            let help = crate::help::command(command).unwrap_or_else(|| panic!("no help for {command}"));
            for line in help.lines().filter(|l| l.starts_with(&format!("basewright {command}")) || l.starts_with("              [")) {
                for word in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).filter(|w| w.starts_with("--")) {
                    assert!(valued.contains(&word) || flags.contains(&word), "{command} {word}");
                }
            }
        }
        assert_eq!(unknown("user", &args("add --name ali --password --Pass-1")), None);
        assert_eq!(unknown("asset", &args("put logo logo.png --db a.db")), None);
        assert_eq!(unknown("import", &args("--whatever")), None, "checks its own");
    }

    #[test]
    fn names_the_command_that_was_meant() {
        assert!(no_command("sevre").ends_with("Did you mean `basewright serve`?"));
        assert!(no_command("start").ends_with("basewright help"));
    }

    #[test]
    fn a_port_that_cannot_be_used_says_what_to_do() {
        let busy = cannot_listen("127.0.0.1", 8080, "serve", Some(ErrorKind::AddrInUse), "os error 98");
        assert!(busy.contains("open http://localhost:8080\n") && busy.ends_with("basewright serve --port 8081"), "{busy}");
        assert!(cannot_listen("127.0.0.1", 80, "dev", Some(ErrorKind::PermissionDenied), "").ends_with("basewright dev --port 8080"));
        assert!(cannot_listen("nowhere", 8080, "serve", None, "not found").contains("nowhere"));
        assert_eq!(port(&args("--port 9000"), Some("7000".into())), 9000);
        assert_eq!(port(&args("--port abc"), Some("7000".into())), 7000);
        assert_eq!(port(&[], Some("tcp://10.0.0.1:8080".into())), 8080);
    }
}
