//! `basewright skills`: put the Basewright guides where an AI coding tool reads them
//! (AGENTS.md, GEMINI.md, Claude Code skills, Cursor rules), or print them.
//! The text is the one the MCP server serves (`basewright_core::guides`).
use basewright_core::guides;
use std::path::{Path, PathBuf};

pub const USAGE: &str = "usage: basewright skills install [--for all|agents|gemini|claude|cursor] [project dir]
       basewright skills print [basewright|port]";

const BEGIN: &str = "<!-- basewright:begin";
const END: &str = "<!-- basewright:end -->";
const LEGACY_BEGIN: &str = "<!-- keelson:begin";
const LEGACY_END: &str = "<!-- keelson:end -->";

/// Where each AI tool looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tool {
    /// AGENTS.md: Codex, Cursor, GitHub Copilot, Jules, Aider, Zed and others.
    Agents,
    Gemini,
    Claude,
    Cursor,
}

pub const ALL: [Tool; 4] = [Tool::Agents, Tool::Gemini, Tool::Claude, Tool::Cursor];

/// `--for`: one tool, a comma-separated list, or `all`.
pub fn parse_for(s: &str) -> Result<Vec<Tool>, String> {
    let mut out = vec![];
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let tools: &[Tool] = match part {
            "all" => &ALL,
            "agents" | "agents.md" | "codex" => &[Tool::Agents],
            "gemini" => &[Tool::Gemini],
            "claude" => &[Tool::Claude],
            "cursor" => &[Tool::Cursor],
            other => return Err(format!("unknown tool `{}` for --for (use all, agents, gemini, claude or cursor)", other)),
        };
        for t in tools {
            if !out.contains(t) {
                out.push(*t);
            }
        }
    }
    if out.is_empty() {
        return Err("--for needs a tool: all, agents, gemini, claude or cursor".into());
    }
    Ok(out)
}

/// The Basewright section of AGENTS.md / GEMINI.md. Those files are loaded in
/// full at the start of every session (and some tools cap their size), so the
/// section says when to read which guide and the guides sit beside it.
pub fn section() -> String {
    format!(
        "{} - written by `basewright skills install`; the text between these markers is replaced on the next install -->
## Basewright

This project's backend is Basewright: one contract file (`contract.yaml`) defines
the data, rules, roles and lifecycles, and the engine enforces them on REST,
MCP and its built-in screens. You do not write backend code; you edit the
contract.

Before working on it, read the guide that fits:

- Build or change the app (the contract, the local dev server, accounts and
  roles, front-end sign-in, running it, proposing a change to the live
  server): `.basewright/guides/basewright.md`
- Move an existing app and its data onto Basewright: `.basewright/guides/port.md`

The rule that shapes everything: change the contract freely on the local dev
server (`basewright dev`), but never apply a change to the real server. There you
only propose (`basewright propose`), and a person approves it in the Basewright UI.

When you add a field, give it the type and rules its value needs (enum, ref,
money, number, date, email, phone, url, bool or computed; required, unique,
read/write roles), not plain text by default. The build guide's section
\"Choosing a new field's type and rules\" says how.

The same guides: `basewright skills print basewright` or `basewright skills print port`,
or the MCP resources `{}` and `{}` of a connected Basewright server.
{}",
        BEGIN,
        guides::BUILD_URI,
        guides::PORT_URI,
        END
    )
}

/// `existing` with the Basewright section put in, or replaced where it already
/// is. Everything outside the markers is kept byte for byte.
pub fn upsert_section(existing: &str, section: &str) -> Result<String, String> {
    let begins: Vec<usize> = [BEGIN, LEGACY_BEGIN].into_iter().flat_map(|marker| existing.match_indices(marker).map(|(i, _)| i)).collect();
    let ends: Vec<_> = [END, LEGACY_END].into_iter().flat_map(|marker| existing.match_indices(marker)).collect();
    match (begins.as_slice(), ends.as_slice()) {
        ([], []) => {
            let mut out = existing.to_string();
            if !out.is_empty() {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push('\n');
            }
            out.push_str(section);
            out.push('\n');
            Ok(out)
        }
        ([b], [(e, marker)]) if b < e && existing[*b..].starts_with(if *marker == END { BEGIN } else { LEGACY_BEGIN }) => {
            Ok(format!("{}{}{}", &existing[..*b], section, &existing[e + marker.len()..]))
        }
        _ => Err("its Basewright markers are not one `<!-- basewright:begin ... -->` followed by one `<!-- basewright:end -->`; fix or remove them by hand, then run this again".into()),
    }
}

fn cursor_rule(raw: &str) -> String {
    format!("---\ndescription: {}\nglobs:\nalwaysApply: false\n---\n\n{}", guides::description(raw), guides::body(raw))
}

fn write(path: &Path, text: &str, done: &mut Vec<PathBuf>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {}", parent.display(), e))?;
    }
    std::fs::write(path, text).map_err(|e| format!("{}: {}", path.display(), e))?;
    done.push(path.to_path_buf());
    Ok(())
}

fn write_section(path: &Path, done: &mut Vec<PathBuf>) -> Result<(), String> {
    let existing = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {}", path.display(), e)),
    };
    let text = upsert_section(&existing, &section()).map_err(|e| format!("{}: {}", path.display(), e))?;
    write(path, &text, done)
}

/// Writes the guides for these tools into `dir`; returns the files written.
/// Files Basewright owns are replaced; AGENTS.md and GEMINI.md only have their
/// Basewright section replaced.
pub fn install(dir: &Path, tools: &[Tool]) -> Result<Vec<PathBuf>, String> {
    let mut done = vec![];
    if tools.iter().any(|t| matches!(t, Tool::Agents | Tool::Gemini)) {
        write(&dir.join(".basewright/guides/basewright.md"), guides::body(guides::BUILD), &mut done)?;
        write(&dir.join(".basewright/guides/port.md"), guides::body(guides::PORT), &mut done)?;
    }
    for t in tools {
        match t {
            Tool::Agents => write_section(&dir.join("AGENTS.md"), &mut done)?,
            Tool::Gemini => write_section(&dir.join("GEMINI.md"), &mut done)?,
            Tool::Claude => {
                write(&dir.join(".claude/skills/basewright/SKILL.md"), guides::BUILD, &mut done)?;
                write(&dir.join(".claude/skills/basewright-port/SKILL.md"), guides::PORT, &mut done)?;
            }
            Tool::Cursor => {
                write(&dir.join(".cursor/rules/basewright.mdc"), &cursor_rule(guides::BUILD), &mut done)?;
                write(&dir.join(".cursor/rules/basewright-port.mdc"), &cursor_rule(guides::PORT), &mut done)?;
            }
        }
    }
    Ok(done)
}

fn positional(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--for" {
            i += 2;
        } else if args[i].starts_with("--") {
            i += 1;
        } else {
            return Some(args[i].clone());
        }
    }
    None
}

/// `basewright skills install`, and `basewright claude-skill` (= `--for claude`).
pub fn install_cmd(args: &[String], default_for: &str) -> i32 {
    let which = args.iter().position(|a| a == "--for").map(|i| args.get(i + 1).cloned().unwrap_or_default()).unwrap_or_else(|| default_for.to_string());
    let tools = match parse_for(&which) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: {}\n{}", e, USAGE);
            return 2;
        }
    };
    let dir = positional(args).unwrap_or_else(|| ".".to_string());
    match install(Path::new(&dir), &tools) {
        Ok(files) => {
            for f in files {
                println!("wrote {}", f.display());
            }
            println!("Open this folder in your AI tool and describe the app you want.");
            0
        }
        Err(e) => {
            eprintln!("error: {}", e);
            1
        }
    }
}

pub fn main(rest: &[String]) -> i32 {
    match rest.first().map(|s| s.as_str()) {
        // all by default: whoever runs this rarely knows which AI tool will open the folder,
        // and every write is either a Basewright-owned file or a marked section
        Some("install") => install_cmd(&rest[1..], "all"),
        Some("print") => match guides::by_name(rest.get(1).map(|s| s.as_str()).unwrap_or("basewright")) {
            Some(g) => {
                print!("{}", guides::body(g));
                0
            }
            None => {
                eprintln!("error: no guide `{}` (basewright or port)\n{}", rest[1], USAGE);
                2
            }
        },
        _ => {
            eprintln!("{}", USAGE);
            2
        }
    }
}
