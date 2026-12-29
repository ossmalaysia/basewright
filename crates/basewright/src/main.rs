//! The native Basewright program: command line, socket loop, service mode and the
//! SQLite and PostgreSQL drivers. Everything else lives in `basewright-core`.

/// Like std's, but a line that nobody can read any more is dropped. Std's panics once
/// the terminal window is closed (or `| head` has ended): that would end the thread
/// that answers requests, or the one that stops the server. Tests keep std's, which cargo can hide.
#[cfg(not(test))]
macro_rules! eprintln {
    ($($text:tt)*) => {{
        let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("{}\n", format_args!($($text)*)));
    }};
}
/// See `eprintln!` above.
#[cfg(not(test))]
macro_rules! println {
    () => { print!("\n") };
    ($($text:tt)*) => { print!("{}\n", format_args!($($text)*)) };
}
/// See `eprintln!` above.
#[cfg(not(test))]
macro_rules! print {
    ($($text:tt)*) => {{
        let _ = std::io::Write::write_fmt(&mut std::io::stdout(), format_args!($($text)*));
    }};
}

#[cfg(test)]
#[path = "../../../scripts/list-bench/bridge.rs"]
mod list_bench_bridge;
#[cfg(test)]
mod ui_tests;
#[cfg(test)]
mod people_tests;
#[cfg(test)]
mod external_channels_tests;
#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod list_walk_tests;
#[cfg(test)]
mod view_tests;
#[cfg(test)]
mod view_scan_tests;
#[cfg(test)]
mod view_measure_tests;
#[cfg(test)]
mod view_period_tests;
#[cfg(test)]
mod view_layout_tests;
#[cfg(test)]
mod view_dashboard_tests;
#[cfg(test)] mod calendar_tests;
#[cfg(test)]
mod related_tests;
#[cfg(test)]
mod impact_tests;
#[cfg(test)]
mod changes_list_tests;
#[cfg(test)]
mod rebase_tests;
#[cfg(test)]
mod create_from_tests;
#[cfg(test)]
mod list_diff_tests;
#[cfg(test)]
mod approvals_tests;
#[cfg(test)]
mod assets_tests;
#[cfg(test)]
mod mcp_files_tests;
#[cfg(test)]
mod mcp_protocol_tests;
#[cfg(test)]
mod file_reuse_tests;
#[cfg(test)]
mod webhook_tests;
#[cfg(test)]
mod public_files_tests;
#[cfg(test)]
mod forms_tests;
#[cfg(test)]
mod preview_tests;
#[cfg(test)]
mod refs_tests;
#[cfg(test)]
mod media_sizes_tests;
#[cfg(test)]
mod order_tests;
#[cfg(test)]
mod upload_link_tests;
#[cfg(test)]
mod automation_tests;
#[cfg(test)]
mod display_tests;
#[cfg(test)]
mod documents_tests;
#[cfg(test)]
mod template_tests;
#[cfg(test)]
mod fill_from_tests;
#[cfg(test)]
mod ref_filter_tests;
#[cfg(test)]
mod labels_tests;
#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod barcode_tests;
#[cfg(test)]
mod default_now_tests;
#[cfg(test)]
mod rollup_tests;
#[cfg(test)]
mod stored_rollup_tests;
#[cfg(test)]
mod numbering_tests;
#[cfg(test)]
mod matches_tests;
#[cfg(test)]
mod unique_tests;
#[cfg(test)]
mod oauth_tests;
#[cfg(test)]
mod first_app_tests;
#[cfg(test)]
mod locked_tests;
#[cfg(test)]
mod label_links_tests;
#[cfg(test)]
mod automation_lines_tests;
#[cfg(test)]
mod automation_peer_tests;
#[cfg(test)]
mod move_creates_tests;
#[cfg(test)]
mod accounting_template_tests;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod cms_template_tests;
#[cfg(test)]
mod hr_template_tests;
#[cfg(test)]
mod wms_template_tests;
#[cfg(test)]
mod merge_tests;
#[cfg(test)]
mod lookup_tests;
#[cfg(test)]
mod access_links_tests;
#[cfg(test)]
mod parts_tests;
#[cfg(test)]
mod search_tests;
#[cfg(test)]
mod inbox_tests;
#[cfg(test)]
mod pwa_tests;
#[cfg(test)]
mod caching_tests;
mod agent_server;
mod cli_container;
mod cli_signin;
mod cli_proxy;
#[cfg(any(target_os = "macos", all(test, unix)))]
mod cli_sandbox;
#[cfg(test)]
mod agents_tests;
mod live_stream;
mod job_runner;
#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod push_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod limits_tests;
#[cfg(test)]
mod import_tests;
#[cfg(test)]
mod remote_access_tests;
#[cfg(test)]
mod remote_setup_tests;
#[cfg(test)]
mod migrate_tests;
#[cfg(test)]
mod kept_import_tests;
#[cfg(test)]
mod for_each_tests;
#[cfg(test)]
mod find_tests;
#[cfg(test)]
mod first_tests;
#[cfg(test)]
mod cases_tests;
#[cfg(test)]
mod guides_tests;
#[cfg(test)]
mod skills_tests;
mod backends;
mod backup;
mod backup_cli;
mod backup_server;
#[cfg(test)]
mod backup_server_tests;
mod backup_s3;
mod backup_r2;
mod signin;
mod wrangler;
#[cfg(test)]
mod signin_tests;
#[cfg(test)]
mod backup_provider_tests;
#[cfg(test)]
mod backup_tests;
#[cfg(test)]
mod legacy_storage_tests;
mod push_send;
mod webhook_send;
mod performance;
mod filestore;
mod help;
mod options;
mod connector_cli;
mod connector_m365;
mod connector_m365_calendar;
mod calendar_server;
mod connector_server;
#[cfg(test)]
mod connector_server_tests;
#[cfg(test)]
mod connector_signin_tests;
#[cfg(test)]
mod connector_m365_tests;
#[cfg(test)]
mod connector_tests;
#[cfg(test)]
mod send_tests;
#[cfg(test)]
mod worker_host_tests;
mod import_cli;
mod dec;
mod map;
mod migrate_cli;
mod app_export;
mod export_cli;
mod verify;
mod asset_cli;
mod service;
mod skills_cli;
mod source;
mod source_cli;
mod remote_access;
mod remote_access_cli;
mod tunnel;
mod update;

use basewright_core::auth::{self, Actor, Scope};
use basewright_core::db::Db as Connection;
use basewright_core::{changes, ensure_tables, mcp, oauth, set_ctx, template_ids, template_list, template_text, users, App};
use serde_json::{json, Value};


/// Where the data lives: `--database-url` / BASEWRIGHT_DATABASE_URL / DATABASE_URL
/// (PostgreSQL), otherwise the SQLite file given by `--db`.
fn database_target(rest: &[String], default_file: &str) -> String {
    let env = |k: &str| basewright_core::env::get(k).filter(|v| !v.is_empty());
    // An explicit flag always wins over the environment: `--database-url`, then
    // `--db`, then BASEWRIGHT_DATABASE_URL / DATABASE_URL, then the default file.
    // (A DATABASE_URL left in the shell must never redirect `--db local.db`.)
    if rest.iter().any(|a| a == "--database-url") {
        return opt(rest, "--database-url", "");
    }
    if rest.iter().any(|a| a == "--db") {
        return opt(rest, "--db", default_file);
    }
    env("BASEWRIGHT_DATABASE_URL").or_else(|| env("DATABASE_URL")).unwrap_or_else(|| default_database(std::path::Path::new(default_file)).to_string_lossy().into_owned())
}

/// Resolve a default SQLite location without moving an existing database.
fn default_database(path: &std::path::Path) -> std::path::PathBuf {
    let old_name = match path.file_name().and_then(|name| name.to_str()) {
        Some("basewright.db") => "keelson.db",
        Some("basewright-dev.db") => "keelson-dev.db",
        _ => return path.to_owned(),
    };
    if std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        let old = path.with_file_name(old_name);
        if old.is_file() {
            return old;
        }
    }
    path.to_owned()
}

/// An empty database in memory, for one contract test (`basewright_core::cases`).
pub fn scratch_db() -> Result<Connection, String> {
    #[cfg(test)]
    if let Some(before) = BEFORE_SCRATCH.with(std::cell::Cell::take) {
        before();
    }
    backends::open(":memory:").map_err(|e| e.to_string())
}

#[cfg(test)]
thread_local! {
    static BEFORE_SCRATCH: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

fn open_db(target: &str) -> Result<Connection, String> {
    let shown = if backends::is_postgres_url(target) { "the PostgreSQL database" } else { target };
    let db = backends::open(target).map_err(|e| format!("cannot open {}: {}", shown, e))?;
    auth::ensure(&db)?;
    oauth::ensure(&db)?;
    users::ensure(&db)?;
    changes::ensure(&db)?;
    // the Web Push key pair, made once (push_send.rs); only its public half is ever served
    push_send::ensure_keys(&db)?;
    Ok(db)
}

fn open_app(contract_path: &str, db_path: &str) -> Result<App, String> {
    let db = open_db(db_path)?;
    // With PostgreSQL the database is the source of truth for the contract, so a
    // server with no disk of its own (or a fresh copy of the image) comes back
    // with the app it had. The file is rewritten to match.
    let stored = if db.is_postgres() { changes::current_yaml(&db) } else { None };
    if let Some(yaml) = &stored {
        if std::fs::read_to_string(contract_path).ok().as_deref() != Some(yaml.as_str()) {
            if let Some(dir) = std::path::Path::new(contract_path).parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            std::fs::write(contract_path, yaml).map_err(|e| format!("cannot write {}: {}", contract_path, e))?;
            eprintln!("basewright: contract restored from the database (version {})", changes::current_version(&db));
        }
    }
    // No contract file yet = setup mode: the UI shows the template gallery.
    let from_db = stored.is_some();
    let text = if from_db {
        stored
    } else if std::path::Path::new(contract_path).exists() {
        Some(std::fs::read_to_string(contract_path).map_err(|e| format!("cannot read {}: {}", contract_path, e))?)
    } else {
        None
    };
    let contract = text.as_deref().map(changes::parse_and_check).transpose().map_err(|e| e.join("\n"))?.unwrap_or(Value::Null);
    if let Some(t) = text.as_deref().filter(|_| !from_db) {
        changes::sync_from_disk(&db, t)?;
    } else {
        ensure_tables(&db, &contract)?;
    }
    if text.is_some() {
        // contract tests in files beside it join those kept with it (same name: the file's wins)
        match local_cases(contract_path, &[]) {
            Ok(cases) if !cases.is_empty() => changes::merge_cases(&db, &cases).map_err(|e| e.2)?,
            Ok(_) => {}
            Err(e) => eprintln!("basewright: contract tests not loaded: {}", e),
        }
    }
    let files: Option<std::rc::Rc<dyn basewright_core::files::FileStore>> = Some(std::rc::Rc::new(filestore::LocalDir::new(db_path)));
    Ok(App { db, contract, contract_path: contract_path.to_string(), throttle: users::Throttle::default(), files })
}

fn validate_contract(path: &str) -> i32 {
    match std::fs::read_to_string(path)
        .map_err(|e| vec![format!("cannot read {}: {}", path, e)])
        .and_then(|text| basewright_core::strict::validate(&text))
    {
        Ok(c) => {
            for warning in basewright_core::related::warnings(&c) {
                eprintln!("warning: {}", warning);
            }
            println!("OK {}", path);
            0
        }
        Err(errors) => {
            for message in errors {
                eprintln!("error: {}", message);
            }
            1
        }
    }
}

#[cfg(test)]
#[test]
fn validate_exit_codes_for_strict_contracts() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../basewright-core/src/strict");
    assert_eq!(validate_contract(dir.join("accepted-mistakes.yaml").to_str().unwrap()), 1);
    assert_eq!(validate_contract(dir.join("corrected.yaml").to_str().unwrap()), 0);
}

fn warn_contract(contract: &Value) {
    let Ok(findings) = std::panic::catch_unwind(|| basewright_core::strict::check(contract)) else {
        eprintln!("warning: strict checks could not finish for this contract");
        return;
    };
    for f in findings.iter().take(20) {
        eprintln!("warning: {}", f.message.replace(['\n', '\r'], " "));
    }
    if findings.len() > 20 { eprintln!("warning: and {} more", findings.len() - 20); }
}

fn serve(contract_path: &str, db_path: &str, (host, port): (&str, u16), public_url: &str, dev: bool, remote: &tunnel::Remote, delivery: basewright_core::connectors::sending::Delivery) -> i32 {
    // refuse a tunnel in dev mode, and find cloudflared, before anything is opened
    let cloudflared = match tunnel::check(remote, dev, host).and_then(|_| remote.tunnel.as_ref().map(|_| tunnel::find_cloudflared(remote.cloudflared.as_deref())).transpose()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let app = match open_app(contract_path, db_path) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    warn_contract(&app.contract);
    let production = delivery.production && !dev;
    // Read and send with the same token store as Settings → Connectors.
    let connector_mgr = Box::leak(Box::new(connector_server::Manager::for_server_mode(contract_path, db_path, delivery, dev)));
    basewright_core::connectors::register_puller(connector_mgr.mail());
    basewright_core::connectors::sending::register_sender(connector_mgr.mail());
    let max_upload_mb: f64 = basewright_core::env::get("BASEWRIGHT_MAX_UPLOAD_MB").and_then(|v| v.trim().parse().ok()).filter(|n: &f64| *n > 0.0).unwrap_or(10.0);
    let max_upload = (max_upload_mb * 1024.0 * 1024.0) as u64;
    let server = match tiny_http::Server::http_with_handoff((host, port), basewright_core::live::STREAM_PATH, connection_limits(max_upload)) {
        Ok(s) => s,
        Err(e) => {
            let kind = e.downcast_ref::<std::io::Error>().map(std::io::Error::kind);
            eprintln!("{}", options::cannot_listen(host, port, if dev { "dev" } else { "serve" }, kind, &e.to_string()));
            return 1;
        }
    };
    let poll_seconds = basewright_core::live::poll_seconds(basewright_core::env::get("BASEWRIGHT_LIVE_POLL_SECONDS").as_deref(), |message| eprintln!("{message}"));
    let streams = match live_stream::Streams::start(db_path, Default::default()) {
        Ok(streams) => streams,
        Err(e) => {
            eprintln!("error: cannot start live watcher: {}", e);
            return 1;
        }
    };
    streams.install_shutdown();
    if app.contract.is_null() {
        println!("basewright: no contract at {} - open http://localhost:{} to build your app", contract_path, port);
    } else {
        println!("basewright serving {} on http://localhost:{}  (MCP: http://localhost:{}/mcp)", contract_path, port, port);
    }
    let postgres = app.db.is_postgres();
    // Several threads answer requests, each with its own database connection,
    // so one slow request does not hold up the rest. Each follows the contract
    // version in the database, so a change approved on one thread is live on
    // all of them at their next request. Dev mode keeps one thread: it reloads
    // the contract file between requests.
    let private_db = job_runner::private_db(db_path);
    let workers = if dev || private_db { 1 } else { worker_count() };
    let timings = performance::Store::start(performance::path(contract_path, db_path), workers);
    tunnel::install_signals();
    let mut core = basewright_core::http::Server::new(app, public_url, dev, postgres || workers > 1);
    core.links = basewright_core::users::links::Settings::load(|key| basewright_core::env::get(key))
        .unwrap_or_else(|why| { eprintln!("Sign-in links disabled: {why}"); None });
    if core.links.as_ref().is_some_and(|s| !s.home_configured()) && basewright_core::env::get("BASEWRIGHT_LINK_HOME").is_some() {
        eprintln!("BASEWRIGHT_LINK_HOME needs an HTTPS address (HTTP only on loopback)");
    }
    if let Err(why) = basewright_core::limits::configure(&core.app.db, core.links.is_some(), |key| basewright_core::env::get(key), |msg| eprintln!("{msg}")) {
        eprintln!("Could not set limits: {why}");
        return 1;
    }
    core.poll_seconds = poll_seconds;
    let app_title = basewright_core::first_app::host_title(basewright_core::env::get("BASEWRIGHT_APP_TITLE").as_deref());
    core.app_title = app_title.clone();
    core.defer_attachments = true;
    let downloads = filestore::LocalDir::new(db_path);
    app_export::set_source(contract_path, db_path);
    core.performance = Some(timings.clone());
    core.trust_proxy = remote.trust_proxy;
    // remote access: the saved settings (or --tunnel / BASEWRIGHT_TUNNEL), one manager for every thread
    let remote_mgr = remote_access::Manager::new(remote_access::Paths::for_server(contract_path, db_path), port, dev, host, remote, std::sync::Arc::new(remote_access::Ureq));
    core.remote_access = Some(remote_mgr.clone());
    let backup_mgr = backup_server::Manager::new(contract_path, db_path);
    core.backups = Some(backup_mgr.clone());
    backup_mgr.start();
    // connectors: settings, status, sync now, and the sync loop (connector_server.rs)
    core.connectors = Some(std::sync::Arc::new(connector_mgr.clone()));
    core.calendars = Some(connector_mgr.calendars());
    connector_mgr.start();
    // digital employees: model providers and the runner (agent_server.rs)
    let agent_mgr = agent_server::Manager::new(contract_path, db_path);
    // the command-line modes call back to this server on this machine
    let agent_port = server.server_addr().to_ip().map_or(port, |addr| addr.port());
    let agent_host = match host {
        "0.0.0.0" | "localhost" | "::" | "" => "127.0.0.1",
        "::1" => "localhost",
        _ => host,
    };
    agent_mgr.set_local_url(&format!("http://{agent_host}:{agent_port}"));
    core.agents = Some(std::sync::Arc::new(agent_mgr.clone()));
    if host == "0.0.0.0" {
        println!("basewright: other devices on this network can connect at http://<this computer's IP>:{}", port);
    }
    // Dev mode: the contract file is reloaded when it changes, and requests made
    // directly on this machine need no sign-in. For building and testing only.
    let mut dev_text = std::fs::read_to_string(contract_path).ok();
    if dev {
        println!("basewright: DEV MODE - {} is reloaded on every change, and requests from this machine need no sign-in.", contract_path);
        println!("         Do not use dev mode for real data or behind a tunnel.");
    }
    // Until the first account exists, the next person to open the UI creates
    // the admin. From this machine that needs nothing; from anywhere else it
    // needs the setup code, so a public address cannot be claimed by a stranger.
    // A service has no console, so the code is also kept in a file beside the database.
    let code_file = if backends::is_postgres_url(db_path) { std::path::Path::new(contract_path).parent() } else { std::path::Path::new(db_path).parent() }
        .map(|d| d.join("basewright-setup-code.txt"))
        .unwrap_or_else(|| "basewright-setup-code.txt".into());
    if !users::claimed(&core.app.db).unwrap_or(true) && !dev {
        let _ = std::fs::write(&code_file, format!("{}\n", core.setup_code));
        core.setup_code_file = Some(code_file.to_string_lossy().to_string());
        println!("basewright: no admin account yet. Create one with  basewright user add --name <you> --role owner");
        println!("         or open http://localhost:{} on this machine.", port);
        println!("         Creating it from another machine needs this setup code: {}", core.setup_code);
    } else {
        let _ = std::fs::remove_file(&code_file);
    }
    if postgres {
        println!("basewright: using PostgreSQL; {}", backends::postgres_security_note(db_path));
    }
    println!("{}", tunnel::exposure_summary(host, port, public_url, remote));
    {
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
    // Largest request body accepted, uploads included.
    let server = std::sync::Arc::new(server);
    // Requests that may write queue here, one at a time; reads stay in
    // parallel. SQLite takes one writer at a time anyway, and contending for
    // its file lock makes a loser sleep, retry and fail after the busy
    // timeout. On PostgreSQL the queue keeps the checks done inside a write
    // (such as `unique`, a count followed by the insert) from being overtaken
    // by another thread of this server.
    // The automation runner writes too, so outside dev mode there is always a queue.
    let write_lock: Option<std::sync::Arc<performance::WriteQueue>> = if dev { None } else { Some(Default::default()) };
    // Automations: dev mode runs queued work right after the request, so its
    // effects are there when the answer arrives; otherwise a runner thread
    // works every 30 seconds and whenever a request queued something.
    let runner = match &write_lock {
        Some(lock) => Runner::Kick(spawn_automation_runner(contract_path, db_path, lock.clone())),
        None => Runner::Inline,
    };
    let change_kick = write_lock.as_ref().map(|lock| spawn_change_updater(contract_path, db_path, lock.clone()));
    if !private_db {
        if let Err(e) = job_runner::start_training(db_path, agent_mgr.clone(), write_lock.clone()) {
            eprintln!("basewright: cannot start training worker: {e}");
        }
    }
    for n in 1..workers {
        let (server, contract_path, db_path, public_url, write_lock, runner) = (server.clone(), contract_path.to_string(), db_path.to_string(), public_url.to_string(), write_lock.clone(), runner.clone());
        let change_kick = change_kick.clone();
        let streams = streams.clone();
        let timings = timings.clone();
        // one setup code and one brute-force brake for the whole server
        let links = core.links.clone();
        let (setup_code, setup_code_file, throttle, mgr, gate) = (core.setup_code.clone(), core.setup_code_file.clone(), core.app.throttle.clone(), remote_mgr.clone(), core.gate.clone());
        // threads open their connections one at a time (PostgreSQL can trip
        // over simultaneous CREATE TABLE IF NOT EXISTS)
        let backup_mgr = backup_mgr.clone();
        let connector_mgr = connector_mgr.clone();
        let agent_mgr = agent_mgr.clone();
        let app_title = app_title.clone();
        let (opened_tx, opened_rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let app = match open_app(&contract_path, &db_path) {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("basewright: request thread {} could not start: {}", n, e);
                    let _ = opened_tx.send(());
                    return;
                }
            };
            let _ = opened_tx.send(());
            let mut worker = basewright_core::http::Server::new(app, &public_url, false, true);
            worker.poll_seconds = poll_seconds;
            worker.app_title = app_title;
            worker.defer_attachments = true;
            let downloads = filestore::LocalDir::new(&db_path);
            worker.links = links;
            worker.setup_code = setup_code;
            worker.setup_code_file = setup_code_file;
            worker.app.throttle = throttle;
            worker.remote_access = Some(mgr.clone());
            worker.gate = gate.clone();
            worker.backups = Some(backup_mgr);
            worker.calendars = Some(connector_mgr.calendars());
            worker.performance = Some(timings.clone());
            worker.connectors = Some(std::sync::Arc::new(connector_mgr));
            worker.agents = Some(std::sync::Arc::new(agent_mgr));
            while let Ok(req) = server.recv() {
                // a tunnel turned on in Settings names the client in its headers from now on
                worker.trust_proxy = mgr.trust_proxy();
                if answer(req, &mut worker, &downloads, max_upload, max_upload_mb, write_lock.as_deref(), &runner, &streams, &timings) {
                    if let Some(tx) = &change_kick { let _ = tx.try_send(()); }
                }
            }
        });
        let _ = opened_rx.recv();
    }
    if workers > 1 {
        println!("basewright: answering on {} threads (set BASEWRIGHT_WORKERS to change)", workers);
    }
    // Digital employees work on a thread and a connection of their own. A
    // private in-memory workspace has only its original connection, so none there.
    if !private_db {
        spawn_agent_runner(contract_path, db_path, write_lock.clone(), agent_mgr.clone());
    }
    // A private in-memory workspace must use its original connection.
    let _job_worker = if private_db {
        None
    } else {
        match job_runner::start(db_path, production) {
            Ok(worker) => Some(worker),
            Err(e) => {
                eprintln!("basewright: cannot start background job runner: {e}");
                return 1;
            }
        }
    };
    // the tunnel starts only once the server is listening and its threads are up
    let _ = cloudflared;
    remote_mgr.start();
    let ra = remote_mgr.status_value();
    if ra["source"] == "settings" {
        println!("basewright: remote access: {} tunnel from the saved settings ({}); change it in Settings > Remote access on this machine, or with `basewright remote-access`",
            ra["mode"].as_str().unwrap_or("off"), remote_mgr.paths.settings().display());
    }
    if ra["mode"] != "off" && !dev && !users::claimed(&core.app.db).unwrap_or(true) {
        println!("basewright: tunnel on and no admin account yet: create it on this machine before sharing the address");
    }
    // dev mode has no runner thread: it works through due runs (retries, runs
    // left from before a restart) when idle for a tick, or a tick has passed
    let tick = std::time::Duration::from_secs(30);
    let mut last_tick = std::time::Instant::now();
    let mut change_updates = ChangeUpdates::new();
    let mut inline_jobs = job_runner::Active::default();
    let mut inline_schedule = job_runner::Schedule::new(production);
    let mut last_job = std::time::Instant::now();
    loop {
        let next = if private_db { server.recv_timeout(job_runner::POLL) } else if dev { server.recv_timeout(tick) } else { server.recv().map(Some) };
        let Ok(next) = next else { break };
        if private_db && last_job.elapsed() >= job_runner::POLL {
            if let Err(code) = inline_jobs.tick(&core.app.db, &mut inline_schedule) {
                eprintln!("basewright: background job runner failed ({code})");
            }
            last_job = std::time::Instant::now();
        }
        if dev && last_tick.elapsed() >= tick {
            run_automations(&mut core, None);
            run_change_updater(&core.app.db, None, &mut change_updates, changes::prepare_rebase_at);
            last_tick = std::time::Instant::now();
        }
        let Some(req) = next else { continue };
        let mut reloaded = false;
        if dev {
            let now_text = std::fs::read_to_string(contract_path).ok();
            if now_text != dev_text {
                dev_text = now_text.clone();
                match now_text.as_deref().map(changes::parse_and_check) {
                    Some(Ok(c)) => match changes::sync_from_disk(&core.app.db, now_text.as_deref().unwrap_or("")) {
                        Ok(()) => {
                            warn_contract(&c);
                            core.app.contract = c;
                            core.dev_errors.clear();
                            reloaded = true;
                            eprintln!("basewright: contract reloaded (v{})", changes::current_version(&core.app.db));
                        }
                        Err(e) => core.dev_errors = vec![e],
                    },
                    Some(Err(errs)) => core.dev_errors = errs,
                    None => core.dev_errors = vec![format!("cannot read {}", contract_path)],
                }
                for e in &core.dev_errors {
                    eprintln!("basewright: contract NOT reloaded: {}", e);
                }
            }
        }
        core.trust_proxy = remote_mgr.trust_proxy();
        if answer(req, &mut core, &downloads, max_upload, max_upload_mb, write_lock.as_deref(), &runner, &streams, &timings) || reloaded {
            if let Some(tx) = &change_kick {
                let _ = tx.try_send(());
            } else {
                run_change_updater(&core.app.db, None, &mut change_updates, changes::prepare_rebase_at);
            }
        }
    }
    tunnel::stop();
    0
}

/// How much one client may take: see `tiny_http::Limits`. A body may be as
/// large as the largest that any address accepts; `answer` checks the exact cap.
fn connection_limits(max_upload: u64) -> tiny_http::Limits {
    let mut limits = tiny_http::Limits::default();
    let body = max_upload.max(basewright_core::assets::MAX_FONT_BYTES as u64).max(basewright_core::app_file::PIECE_MAX);
    limits.body = usize::try_from(body).unwrap_or(usize::MAX - 1);
    limits.bodies = limits.bodies.max(limits.body.saturating_mul(4));
    if let Some(files) = raise_open_files() {
        // a connection takes one; the database, files and live updates need the rest
        limits.connections = limits.connections.min((files.saturating_sub(128) / 2).max(32));
    }
    limits
}

/// Raises the number of files (and so connections) this process may have open
/// as far as the system lets it, and gives the number.
#[cfg(unix)]
fn raise_open_files() -> Option<usize> {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: both calls only read or fill the struct passed to them.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return None;
        }
        // macOS refuses more than OPEN_MAX (10240)
        let wanted = limit.rlim_max.min(10_240);
        if limit.rlim_cur < wanted {
            let raised = libc::rlimit { rlim_cur: wanted, rlim_max: limit.rlim_max };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &raised) == 0 {
                limit.rlim_cur = wanted;
            }
        }
    }
    usize::try_from(limit.rlim_cur).ok()
}

#[cfg(not(unix))]
fn raise_open_files() -> Option<usize> {
    None
}

/// How many threads answer requests: BASEWRIGHT_WORKERS, else one per processor up to 8.
fn worker_count() -> usize {
    basewright_core::env::get("BASEWRIGHT_WORKERS")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n >= 1)
        .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(8))
}

/// How queued automation runs get started after a request that queued some.
#[derive(Clone)]
enum Runner {
    /// Right away, on the request's own thread (dev mode).
    Inline,
    /// By waking the runner thread.
    Kick(std::sync::mpsc::Sender<()>),
}

/// Slices of at most this many runs, or about this many milliseconds, so a
/// long queue never holds the write lock for long.
const RUN_SLICE: (usize, u64) = (100, 200);

/// Runs due slices while they make progress, up to the pass limit.
fn run_automations(core: &mut basewright_core::http::Server, lock: Option<&performance::WriteQueue>) {
    for _ in 0..50 {
        let slice = {
            let _writing = lock.map(|l| l.lock("Automation runner"));
            core.run_automations(RUN_SLICE.0, RUN_SLICE.1)
        };
        if !slice.more || slice.progressed == 0 {
            break;
        }
    }
    // then the pushes the runs queued (and any due again), sent without holding the lock
    // one slice, bounded in time; the runner thread comes back every 30 seconds for the rest.
    // Without a lock this is `basewright dev` running on the request's own thread: keep it short there.
    push_send::deliver_for(&core.app.db, &push_send::Http, lock, if lock.is_some() { push_send::BUDGET_MS } else { 1_000 });
    // and the webhook deliveries the runs queued, the same way (webhook_send.rs)
    webhook_send::deliver_for(&core.app.db, &core.app.contract, &webhook_send::Http, lock, if lock.is_some() { webhook_send::BUDGET_MS } else { 1_000 });
}

/// The automation runner: its own connection, woken every 30 seconds and by
/// every request that queued a run, holding the same write lock as requests.
fn spawn_automation_runner(contract_path: &str, db_path: &str, lock: std::sync::Arc<performance::WriteQueue>) -> std::sync::mpsc::Sender<()> {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let (contract_path, db_path) = (contract_path.to_string(), db_path.to_string());
    std::thread::spawn(move || {
        let opened = {
            let _writing = lock.lock("Automation runner");
            open_app(&contract_path, &db_path)
        };
        let app = match opened {
            Ok(a) => a,
            Err(e) => return eprintln!("basewright: the automation runner could not start: {}", e),
        };
        let mut core = basewright_core::http::Server::new(app, "", false, true);
        loop {
            // runs left from before a restart are due at once
            run_automations(&mut core, Some(&lock));
            if let Err(std::sync::mpsc::RecvTimeoutError::Disconnected) = rx.recv_timeout(std::time::Duration::from_secs(30)) {
                return;
            }
            while rx.try_recv().is_ok() {}
        }
    });
    tx
}

/// The digital employees' runner: its own connection, woken every few seconds
/// and whenever someone hands over a task or answers a question. It holds the
/// write lock only around its database work, never while a model is thinking.
fn spawn_agent_runner(contract_path: &str, db_path: &str, lock: Option<std::sync::Arc<performance::WriteQueue>>, mgr: agent_server::Manager) {
    let (contract_path, db_path) = (contract_path.to_string(), db_path.to_string());
    let wake = mgr.waker();
    std::thread::Builder::new().name("basewright-employees".into()).spawn(move || {
        let opened = {
            let _writing = lock.as_ref().map(|l| l.lock("Digital employees"));
            open_app(&contract_path, &db_path)
        };
        let app = match opened {
            Ok(a) => a,
            Err(e) => return eprintln!("basewright: the digital employees' runner could not start: {}", e),
        };
        basewright_core::agents::set_host(Some(std::sync::Arc::new(mgr.clone())));
        let mut core = basewright_core::http::Server::new(app, "", false, true);
        let mut last_error = None;
        loop {
            core.follow_contract();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mgr.work(&mut core.app, lock.as_deref())));
            let error = match outcome {
                Ok(Ok(_)) => None,
                Ok(Err(e)) => Some(e.2),
                Err(_) => Some("a step panicked".to_string()),
            };
            // say a failure once, not every few seconds
            if error != last_error {
                if let Some(e) = &error {
                    eprintln!("basewright: the digital employees' runner failed ({e}), retrying");
                }
                last_error = error;
            }
            if let Err(std::sync::mpsc::RecvTimeoutError::Disconnected) = wake.recv_timeout(agent_server::POLL) {
                return;
            }
            while wake.try_recv().is_ok() {}
        }
    }).ok();
}

const CHANGE_TICK: std::time::Duration = std::time::Duration::from_secs(30);

struct ChangeUpdates {
    next_tick: std::time::Instant,
    errors: std::collections::HashSet<(String, i64)>,
    panics: std::collections::HashSet<(String, i64)>,
}

impl ChangeUpdates {
    fn new() -> Self {
        Self { next_tick: std::time::Instant::now() + CHANGE_TICK, errors: Default::default(), panics: Default::default() }
    }
}

fn run_change_updater(
    db: &Connection,
    lock: Option<&performance::WriteQueue>,
    state: &mut ChangeUpdates,
    prepare: impl Fn(&Connection, &str, i64) -> Result<Option<changes::Prepared>, basewright_core::ApiErr>,
) {
    loop {
        let now = std::time::Instant::now();
        if now >= state.next_tick {
            state.next_tick = now + CHANGE_TICK;
            state.errors.clear();
        }
        let waiting = match changes::rebase_needed(db) {
            Ok(waiting) => waiting,
            Err(e) => return eprintln!("basewright: change updater could not read waiting changes: {}", e.2),
        };
        if let Some((_, live)) = waiting.first() {
            state.panics.retain(|(_, v)| v == live);
        }
        let Some(key) = waiting.into_iter().find(|k| !state.errors.contains(k) && !state.panics.contains(k)) else { return };
        let (id, live) = (&key.0, key.1);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| prepare(db, id, live)));
        match result {
            Ok(Ok(Some(prepared))) => {
                let _writing = lock.map(|l| l.lock("Change updater"));
                if let Err(e) = changes::commit_rebase(db, prepared) {
                    eprintln!("basewright: change updater could not save {id} for v{live}: {}", e.2);
                    state.errors.insert(key);
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(e)) => {
                eprintln!("basewright: change updater could not prepare {id} for v{live}: {}", e.2);
                state.errors.insert(key);
            }
            Err(_) => {
                eprintln!("basewright: change updater panicked preparing {id} for v{live}");
                state.panics.insert(key);
            }
        }
    }
}

fn spawn_change_updater(contract_path: &str, db_path: &str, lock: std::sync::Arc<performance::WriteQueue>) -> std::sync::mpsc::SyncSender<()> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let (opened_tx, opened_rx) = std::sync::mpsc::channel();
    let (contract_path, db_path) = (contract_path.to_string(), db_path.to_string());
    let started = std::thread::Builder::new().name("change updater".into()).spawn(move || {
        let opened = {
            let _writing = lock.lock("Change updater");
            open_app(&contract_path, &db_path)
        };
        let _ = opened_tx.send(());
        let app = match opened {
            Ok(app) => app,
            Err(e) => return eprintln!("basewright: change updater could not open the app: {e}"),
        };
        let mut state = ChangeUpdates::new();
        loop {
            run_change_updater(&app.db, Some(&lock), &mut state, changes::prepare_rebase_at);
            let until_tick = state.next_tick.saturating_duration_since(std::time::Instant::now());
            if let Err(std::sync::mpsc::RecvTimeoutError::Disconnected) = rx.recv_timeout(until_tick) {
                return;
            }
        }
    });
    match started {
        Ok(_) => { let _ = opened_rx.recv(); }
        Err(e) => eprintln!("basewright: change updater could not start: {e}"),
    }
    tx
}

fn parse_mcp(request: &basewright_core::http::Request) -> Option<Value> {
    (request.method == "POST" && matches!(request.path.as_str(), "/mcp" | basewright_core::channels::MCP_PATH))
        .then(|| serde_json::from_slice(&request.body).unwrap_or(Value::Null))
}

fn prepares_change(request: &basewright_core::http::Request, message: Option<&Value>) -> bool {
    if request.method != "POST" {
        return false;
    }
    if request.path == "/mcp" {
        return matches!(message.and_then(basewright_core::performance::mcp_tool), Some("validate_change" | "propose_change"));
    }
    let Some(path) = request.path.strip_prefix("/api/") else { return false; };
    // Core routes decode each segment and accept trailing slashes.
    let mut parts = path.trim_end_matches('/').split('/').map(basewright_core::path_decode);
    parts.next().as_deref() == Some("v1") && parts.next().as_deref() == Some("changes")
        && matches!(parts.next().as_deref(), None | Some("validate")) && parts.next().is_none()
}

fn needs_write_queue(request: &basewright_core::http::Request, message: Option<&Value>) -> bool {
    if matches!(request.method.as_str(), "GET" | "HEAD") || request.path.starts_with("/api/v1/remote-access/")
        || request.path.starts_with("/api/v1/backups/")
        || (request.method == "POST" && request.path == basewright_core::performance::SCREENS_PATH)
        || prepares_change(request, message) { return false; }
    // MCP discovery and read-only tools are answered like GETs: an AI employee's
    // reads never wait behind (or hold up) other writes.
    if request.path == "/mcp" && message.is_some_and(basewright_core::mcp::reads_only) { return false; }
    // Calendar writes are serialized by the calendar settings claim. The
    // provider calls run between short SQLite writes on this worker's connection.
    let mut path = request.path.trim_matches('/').split('/').map(basewright_core::path_decode);
    if path.next().as_deref() == Some("api") && path.next().as_deref() == Some("v1")
        && path.next().as_deref() == Some("calendars") {
        return false;
    }
    // Native backups and calendar tools manage their own write serialization.
    // Performance status only reads the store.
    !matches!(message.and_then(basewright_core::performance::mcp_tool),
        Some("backup_now" | "performance_status" | "calendar_status" | "calendar_events" | "calendar_preview"
            | "calendar_choices" | "calendar_set" | "calendar_remove"))
}

fn server_timing(path: &str, status: u16, micros: u64) -> Option<String> {
    (status != 401 && path.starts_with("/api/v1/") && path != basewright_core::live::STREAM_PATH)
        .then(|| format!("app;dur={:.1}", micros as f64 / 1000.0))
}

#[derive(Default)]
struct WriteTiming {
    wait: u64,
    held: u64,
    holder: Option<String>,
}

struct TimedWrite<'a> {
    guard: performance::Writing<'a>,
    timing: &'a std::cell::RefCell<WriteTiming>,
}

impl basewright_core::WriteGuard for TimedWrite<'_> {}

impl Drop for TimedWrite<'_> {
    fn drop(&mut self) {
        let mut timing = self.timing.borrow_mut();
        timing.wait += performance::micros(self.guard.wait);
        timing.held += performance::micros(self.guard.held());
        if timing.holder.is_none() {
            timing.holder = self.guard.holder.take();
        }
    }
}

fn answer_in_core(request: &basewright_core::http::Request, core: &mut basewright_core::http::Server,
    queue: Option<&performance::WriteQueue>, timings: &performance::Store, runner: &Runner,
    mut accept: impl FnMut(basewright_core::live::Subscription) -> Result<(), basewright_core::ApiErr>,
) -> basewright_core::http::Response {
    if let Some(response) = basewright_core::agents::training::http(request) { return response; }
    use basewright_core::performance::label;
    use performance::micros;
    let start = std::time::Instant::now();
    let answering = timings.enter();
    let parse_start = std::time::Instant::now();
    let message = parse_mcp(request);
    let parse_time = parse_start.elapsed();
    let write_timing = std::cell::RefCell::new(WriteTiming::default());
    let mut queued_label = None;
    let writing = queue.filter(|_| needs_write_queue(request, message.as_ref())).map(|queue| {
        queued_label = label(&request.method, &request.path, message.as_ref(), &core.app.contract);
        TimedWrite { guard: queue.lock(queued_label.as_ref().map_or("other", |l| &l.name)), timing: &write_timing }
    });
    let db_time = core.app.db.time();
    let queries = core.app.db.reads().queries;
    let core_start = std::time::Instant::now();
    let mut response = if request.path == "/api/v1/live" || request.path == basewright_core::live::STREAM_PATH {
        core.handle_with_live(request, &mut accept)
    } else if let Some(queue) = queue.filter(|_| prepares_change(request, message.as_ref())) {
        queued_label = label(&request.method, &request.path, message.as_ref(), &core.app.contract);
        let lock = || -> Box<dyn basewright_core::WriteGuard + '_> {
            let guard = queue.lock(queued_label.as_ref().map_or("other", |l| &l.name));
            Box::new(TimedWrite { guard, timing: &write_timing })
        };
        core.handle_with_write_gate(request, message.as_ref(), &lock)
    } else if let Some(message) = &message {
        core.handle_with_mcp(request, message)
    } else {
        core.handle(request)
    };
    let mut core_time = core_start.elapsed() + parse_time;
    let waits_in_core = writing.is_none();
    drop(writing);
    let WriteTiming { wait, held, holder } = write_timing.into_inner();
    if waits_in_core {
        core_time = core_time.saturating_sub(std::time::Duration::from_micros(wait));
    }
    if basewright_core::automations::take_queued() {
        match runner {
            Runner::Inline => {
                let start = std::time::Instant::now();
                run_automations(core, None);
                core_time += start.elapsed();
            }
            Runner::Kick(tx) => { let _ = tx.send(()); }
        }
    }
    let total = micros(start.elapsed());
    if let Some(value) = server_timing(&request.path, response.status, total) {
        response.headers.push(("Server-Timing".into(), value));
    }
    if response.status != 401 {
        let label = queued_label.filter(|l| l.kind != "other")
            .or_else(|| label(&request.method, &request.path, message.as_ref(), &core.app.contract));
        if let Some(label) = label {
            let times = performance::Times { total, wait, held, core: micros(core_time), database: micros(core.app.db.time().saturating_sub(db_time)) };
            let queries = core.app.db.reads().queries.saturating_sub(queries);
            answering.record(performance::Sample { label, status: response.status, times, queries, holder });
        }
    }
    response
}

/// Answer one HTTP request with the core, refusing bodies over the upload cap.
/// A public form that asks for a Turnstile token: check the token with
/// Cloudflare here, outside the core, and mark the request when it is good.
/// A mark the client sent itself is always removed first.
fn form_turnstile(mut request: basewright_core::http::Request, core: &basewright_core::http::Server) -> basewright_core::http::Request {
    use basewright_core::forms;
    request.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(forms::VERIFIED_HEADER));
    let Some(env_name) = forms::turnstile_for(&core.app.contract, &request.method, &request.path) else { return request };
    let ctype = request.header("Content-Type").unwrap_or_default();
    let (Some(secret), Some(token)) = (basewright_core::env::get(env_name), forms::token(&request.body, &ctype)) else { return request };
    let (ip, _) = basewright_core::http::client_ip(&request, core.trust_proxy);
    let agent = ureq::AgentBuilder::new().timeout_connect(std::time::Duration::from_secs(5)).timeout(std::time::Duration::from_secs(10)).redirects(0).build();
    let good = agent.post(forms::SITEVERIFY_URL).set("Content-Type", "application/x-www-form-urlencoded")
        .send_string(&forms::siteverify_body(&secret, &token, ip.as_deref()))
        .ok().and_then(|r| r.into_string().ok()).map(|t| forms::siteverify_ok(&t)).unwrap_or(false);
    if good {
        let name = request.path[forms::PREFIX.len()..].to_string();
        request.headers.push((forms::VERIFIED_HEADER.to_string(), name));
    }
    request
}

fn answer(mut req: tiny_http::Request, core: &mut basewright_core::http::Server, downloads: &filestore::LocalDir, max_upload: u64, max_upload_mb: f64, write_lock: Option<&performance::WriteQueue>, runner: &Runner, streams: &std::sync::Arc<live_stream::Streams>, timings: &performance::Store) -> bool {
    // the same cap for an upload that arrives inside an MCP call (upload_file)
    basewright_core::files::set_upload_max(max_upload);
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').map(|(p, q)| (p.to_string(), q.to_string())).unwrap_or((url.clone(), String::new()));
    let practice = req.headers().iter().find(|h| h.field.equiv("Authorization"))
        .is_some_and(|h| basewright_core::agents::training::practice_bearer(h.value.as_str()).is_some());
    // a font asset may be larger than the cap (`assets::body_limit`)
    let limit = basewright_core::assets::body_limit(&core.app.contract, req.method().as_str(), &path, max_upload);
    let screen_report = req.method().as_str() == "POST" && path == basewright_core::performance::SCREENS_PATH;
    // The connection's own thread has read the body already (`connection_limits`).
    let mut body = req.take_body().unwrap_or_default();
    let too_big = if screen_report {
        // Keep only enough for the core to reject the size after authentication.
        body.truncate(basewright_core::performance::SCREEN_BODY_LIMIT + 1);
        false
    } else {
        req.body_length().is_some_and(|n| n as u64 > limit) || body.len() as u64 > limit
    };
    if too_big {
        let start = std::time::Instant::now();
        let answering = (!practice).then(|| timings.enter());
        let msg = basewright_core::assets::too_large_message(limit, max_upload, max_upload_mb);
        let mut resp = tiny_http::Response::from_data(json!({"error": {"code": "too_large", "message": msg, "field": null}}).to_string().into_bytes())
            .with_status_code(413)
            .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap());
        for (k, v) in basewright_core::http::security_headers(false) {
            if let Ok(h) = tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()) {
                resp = resp.with_header(h);
            }
        }
        let total = performance::micros(start.elapsed());
        if let Some(value) = server_timing(&path, 413, total).filter(|_| !practice) {
            resp = resp.with_header(tiny_http::Header::from_bytes(&b"Server-Timing"[..], value.as_bytes()).unwrap());
        }
        if let Some((answering, label)) = answering.zip(basewright_core::performance::label(req.method().as_str(), &path, None, &core.app.contract)) {
            let times = performance::Times { total, ..Default::default() };
            answering.record(performance::Sample { label, status: 413, times, queries: 0, holder: None });
        }
        let _ = req.respond(resp);
        return false;
    }
    let request = basewright_core::http::Request {
        method: req.method().as_str().to_string(),
        path,
        query,
        body,
        headers: req.headers().iter().map(|h| (h.field.as_str().to_string(), h.value.as_str().to_string())).collect(),
        // "this machine" = a direct loopback connection, not one relayed by a tunnel or proxy
        peer_loopback: req.remote_addr().map(|a| a.ip().is_loopback()).unwrap_or(false),
        peer_ip: req.remote_addr().map(|a| a.ip().to_canonical().to_string()),
    };
    let request = form_turnstile(request, core);
    let mut stream = None;
    let mut out = answer_in_core(&request, core, write_lock, timings, runner, |subscription| {
        stream = Some(streams.admit(subscription, req.take_handoff_socket())?);
        Ok(())
    });
    // A proposal can commit on an older base after an approval already woke the updater.
    let update_changes = !practice && (200..300).contains(&out.status) && request.method == "POST"
        && (matches!(request.path.as_str(), "/api/v1/changes" | "/mcp")
            || request.path.starts_with("/api/v1/changes/") || request.path.starts_with("/api/v1/versions/")
            || prepares_change(&request, None));
    if let Some(pending) = stream {
        pending.start(req, out);
        return update_changes;
    }
    // The core has checked who asks. Making the file takes a while, so it gets its own thread.
    if out.status == 200 && request.method == "GET" && request.path == basewright_core::app_file::EXPORT_PATH && request.query == basewright_core::app_file::DOWNLOAD {
        app_export::respond(req, out);
        return update_changes;
    }
    // a public image at one of its `sizes`: the kept copy, else scaled now and kept
    if let (Some(id), Some(w), 200) = (out.serve_file.as_deref(), out.serve_width, out.status) {
        match basewright_core::media::cached(downloads, id, &out.content_type, w) {
            Ok(bytes) => {
                out.body = bytes;
                out.serve_file = None;
            }
            Err(e) => eprintln!("basewright: could not read image {} to scale it: {}", id, e),
        }
    }
    let mut resp = tiny_http::Response::from_data(out.body)
        .with_status_code(out.status)
        .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], out.content_type.as_bytes()).unwrap());
    for (k, v) in out.headers {
        if let Ok(h) = tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()) {
            resp = resp.with_header(h);
        }
    }
    // Only the core can supply this id, after checking record and field access.
    if let Some(id) = out.serve_file.filter(|_| out.status == 200) {
        downloads.respond(req, resp, &id);
    } else {
        let _ = req.respond(resp);
    }
    update_changes
}

/// Runs every automation run that is due now on `app` (no lock: one process, one thread).
fn run_all_due(app: &basewright_core::App) {
    for _ in 0..50 {
        let slice = basewright_core::automations::run_due(app, RUN_SLICE.0, RUN_SLICE.1);
        if !slice.more || slice.progressed == 0 {
            break;
        }
    }
}

/// stdio MCP server for local clients (Claude Desktop, Claude Code).
fn mcp_stdio(contract_path: &str, db_path: &str, scope: Scope) -> i32 {
    use std::io::{BufRead, Write};
    let mut app = match open_app(contract_path, db_path) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    // a local tool on the server machine is trusted with the data, but still cannot approve
    let actor = Actor { mailbox: None, send_from: None, external: None, via: basewright_core::auth::Via::Mcp, client: None, owner: None, key: false, name: "stdio".to_string(), scope, roles: vec![], all_data: true };
    set_ctx("stdio", "mcp-stdio");
    // no request body limit here, but upload_file keeps to the same cap as the server
    let max_upload_mb: f64 = basewright_core::env::get("BASEWRIGHT_MAX_UPLOAD_MB").and_then(|v| v.trim().parse().ok()).filter(|n: &f64| *n > 0.0).unwrap_or(10.0);
    basewright_core::files::set_upload_max((max_upload_mb * 1024.0 * 1024.0) as u64);
    basewright_core::backups::set_host(Some(backup_server::Manager::new(contract_path, db_path)));
    let connectors = connector_server::Manager::new(contract_path, db_path);
    basewright_core::calendars::service::set_host(Some(connectors.calendars()));
    basewright_core::connectors::service::set_host(Some(std::sync::Arc::new(connectors)));
    // remote access: the status only, from the files the server keeps
    basewright_core::remote_access::set_host(Some(std::sync::Arc::new(remote_access::FromFiles(remote_access::Paths::for_server(contract_path, db_path)))));
    // runs left due from before (retries, or a server that was stopped)
    run_all_due(&app);
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        // another process (basewright serve) may have applied a change: reload
        if let Ok(text) = std::fs::read_to_string(contract_path) {
            if let Ok(c) = changes::parse_and_check(&text) {
                app.contract = c;
            }
        }
        let resp = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => mcp::handle(&mut app, &actor, &msg),
            Err(_) => Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}})),
        };
        // a write here may have queued automation runs: run them now, as dev mode does
        let _ = basewright_core::automations::take_queued();
        run_all_due(&app);
        if let Some(r) = resp {
            let _ = writeln!(stdout, "{}", r);
            let _ = stdout.flush();
        }
    }
    0
}

/// The case files `basewright test` and `propose` read: the files and folders
/// given, or else the `tests` folder beside the contract (`*.yaml`, `*.yml`).
fn local_cases(contract_path: &str, given: &[String]) -> Result<Vec<Value>, String> {
    let roots: Vec<std::path::PathBuf> = if given.is_empty() {
        vec![std::path::Path::new(contract_path).parent().map(|d| d.join("tests")).unwrap_or_else(|| "tests".into())]
    } else {
        given.iter().map(std::path::PathBuf::from).collect()
    };
    let mut files: Vec<std::path::PathBuf> = vec![];
    for r in roots {
        if r.is_dir() {
            let mut found: Vec<std::path::PathBuf> = std::fs::read_dir(&r).map_err(|e| format!("cannot read {}: {}", r.display(), e))?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "yaml" || x == "yml")).collect();
            found.sort();
            files.extend(found);
        } else if r.exists() {
            files.push(r);
        } else if !given.is_empty() {
            return Err(format!("no file or folder {}", r.display()));
        }
    }
    let mut out = vec![];
    for f in files {
        let text = std::fs::read_to_string(&f).map_err(|e| format!("cannot read {}: {}", f.display(), e))?;
        let cases = basewright_core::cases::parse(&text).map_err(|e| format!("{}: {}", f.display(), e))?;
        out.extend(cases);
    }
    let dup = basewright_core::cases::duplicates(&out);
    if !dup.is_empty() {
        return Err(format!("two contract tests have the same name: {} (each name once across the files)", dup.join(", ")));
    }
    Ok(out)
}

/// What `basewright pull` writes to `tests/server.yaml`: the server's cases that
/// no other local file has (a local file's case of the same name is kept as
/// it is), so the folder never holds one name twice.
fn pulled_cases(contract_path: &str, server: &[Value]) -> Vec<Value> {
    let dir = std::path::Path::new(contract_path).parent().map(|d| d.join("tests")).unwrap_or_else(|| "tests".into());
    let mut local: Vec<Value> = vec![];
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.file_name().is_some_and(|n| n == "server.yaml") || !p.extension().is_some_and(|x| x == "yaml" || x == "yml") {
            continue;
        }
        if let Ok(c) = std::fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|t| basewright_core::cases::parse(&t)) {
            local.extend(c);
        }
    }
    server.iter().filter(|c| !local.iter().any(|l| l.get("name") == c.get("name"))).cloned().collect()
}

/// `basewright test [files or folders] [--contract contract.yaml] [--json]`: the
/// contract tests, each in an empty database in memory. It opens no database
/// of the app's: no `--db`, no DATABASE_URL.
fn test_cmd(rest: &[String]) -> i32 {
    let contract_path = opt(rest, "--contract", "contract.yaml");
    let json_out = rest.iter().any(|a| a == "--json");
    let mut given: Vec<String> = vec![];
    let mut skip = false;
    for a in rest {
        if skip {
            skip = false;
        } else if a == "--contract" {
            skip = true;
        } else if !a.starts_with("--") {
            given.push(a.clone());
        }
    }
    let contract = match std::fs::read_to_string(&contract_path).map_err(|e| vec![format!("cannot read {}: {}", contract_path, e)]).and_then(|t| changes::parse_and_check(&t)) {
        Ok(c) => c,
        Err(errs) => {
            for e in errs {
                eprintln!("error: {}", e);
            }
            return 2;
        }
    };
    let cases = match local_cases(&contract_path, &given) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let out = basewright_core::cases::run_all(&contract, &cases);
    if json_out {
        println!("{}", out);
    } else {
        for r in out["results"].as_array().into_iter().flatten() {
            println!("{}", basewright_core::cases::words(r));
        }
        if cases.is_empty() {
            println!("no contract tests found (put them in tests/*.yaml beside {})", contract_path);
        }
        println!("\n{} passed, {} failed", out["passed"], out["failed"]);
    }
    if out["failed"].as_u64().unwrap_or(0) > 0 { 1 } else { 0 }
}

/// `basewright automation try <name> <record id>`: the dry run, on the app's
/// database, without loading the contract file into it. When the file
/// differs from the live contract, the file is tried as a proposed contract.
fn try_cmd(rest: &[String]) -> i32 {
    let (Some(name), Some(id)) = (rest.get(1).filter(|a| !a.starts_with("--")), rest.get(2).filter(|a| !a.starts_with("--"))) else {
        eprintln!("{}", help::command("automation").unwrap_or_default());
        return 2;
    };
    let contract_path = opt(rest, "--contract", "contract.yaml");
    let db = match open_db(&database_target(rest, "basewright.db")) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    let file = std::fs::read_to_string(&contract_path).ok();
    let live_yaml = changes::current_yaml(&db);
    let parse = |t: &str| changes::parse_and_check(t).map_err(|e| e.join("\n"));
    let (live, proposed) = match (&live_yaml, &file) {
        (Some(l), Some(f)) if l != f => (parse(l), Some(parse(f))),
        (Some(l), _) => (parse(l), None),
        (None, Some(f)) => (parse(f), None),
        (None, None) => (Err(format!("no contract: {} is missing and the database has none", contract_path)), None),
    };
    let (live, proposed) = match (live, proposed.transpose()) {
        (Ok(l), Ok(p)) => (l, p),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    if proposed.is_some() {
        println!("{} differs from the live contract: trying it as a proposed contract", contract_path);
    }
    let mut app = App { db, contract: live, contract_path: contract_path.clone(), throttle: users::Throttle::default(), files: None };
    set_ctx("local operator (cli)", "cli");
    match basewright_core::automations::run::try_run(&mut app, name, id, proposed) {
        Ok(out) if rest.iter().any(|a| a == "--json") => {
            println!("{}", out);
            0
        }
        Ok(out) => {
            println!("{}", basewright_core::cases::trace_words(&out));
            0
        }
        Err(e) => {
            eprintln!("error: {}", e.2);
            1
        }
    }
}

/// `basewright automation run-existing <name>`: a `created` automation, once on
/// the records made before it, a batch at a time, each batch run before the
/// next is queued (`automations::run_existing`).
fn automation_cmd(rest: &[String]) -> i32 {
    if rest.first().map(|s| s.as_str()) == Some("try") {
        return try_cmd(rest);
    }
    let name = rest.get(1).filter(|a| !a.starts_with("--")).cloned().unwrap_or_default();
    if rest.first().map(|s| s.as_str()) != Some("run-existing") || name.is_empty() {
        eprintln!("{}", help::command("automation").unwrap_or_default());
        return 2;
    }
    let app = match open_app(&opt(rest, "--contract", "contract.yaml"), &database_target(rest, "basewright.db")) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    let batch: i64 = opt(rest, "--batch", "200").parse().unwrap_or(200);
    let actor = Actor { mailbox: None, send_from: None, external: None, via: basewright_core::auth::Via::Api, client: None, owner: None, name: "local operator (cli)".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false };
    set_ctx(&actor.name, "cli");
    let mut after = String::new();
    loop {
        let body = json!({"after": after, "limit": batch});
        let out = match basewright_core::automations::run_existing(&app.db, &app.contract, &actor, &name, body.as_object().unwrap()) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("error: {}", e.2);
                return 1;
            }
        };
        // this batch's runs, before the next is queued
        run_all_due(&app);
        println!("{} records seen, {} runs queued", out["seen"], out["queued"]);
        match out["next"].as_str() {
            Some(n) if out["done"] != json!(true) => after = n.to_string(),
            _ => break,
        }
    }
    let def = basewright_core::automations::get(&app.contract, &name).cloned().unwrap_or(Value::Null);
    let runs = basewright_core::automations::existing_runs(&app.db, &name, &def);
    println!("runs of {} on existing records: {}", name, runs);
    0
}

/// Local account administration and lock-out recovery (needs access to the database file).
fn user_cmd(rest: &[String]) -> i32 {
    let sub = rest.first().map(|s| s.as_str()).unwrap_or("");
    if !matches!(sub, "add" | "list" | "set-roles" | "reset-password" | "remove") {
        eprintln!("{}", help::command("user").unwrap_or_default());
        return 2;
    }
    // `basewright user add ali` works as well as `--name ali`.
    let name = Some(opt(rest, "--name", "")).filter(|n| !n.is_empty()).or_else(|| rest.get(1).filter(|a| !a.starts_with("--")).cloned()).unwrap_or_default();
    if sub != "list" && name.trim().is_empty() {
        eprintln!("error: give the person's name, e.g.  basewright user {} --name ali", sub);
        return 2;
    }
    let app_roles: Vec<String> = opt(rest, "--roles", "").split(',').map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect();
    if matches!(sub, "add" | "set-roles") && !allow_internal_roles(rest, &app_roles) {
        return 2;
    }
    let role_arg = opt(rest, "--role", "use");
    let scope = Scope::parse(&role_arg);
    if sub == "add" && scope.is_none() {
        // The usual mix-up: a role from the contract given as Basewright access.
        let contract_roles = contract_role_names(rest).unwrap_or_default();
        if contract_roles.iter().any(|r| r == &role_arg) {
            eprintln!("error: `{}` is a role from contract.yaml: pass it as  --roles {}  (--role is Basewright access: use, build or owner)", role_arg, role_arg);
        } else {
            eprintln!("error: --role must be use, build or owner; roles from contract.yaml go in --roles");
        }
        return 2;
    }
    // Check app roles against the contract when it can be read (a missing file
    // means the contract lives elsewhere, e.g. --contract was not given).
    if let (true, Some(known)) = (matches!(sub, "add" | "set-roles") && !app_roles.is_empty(), contract_role_names(rest)) {
        let unknown: Vec<&str> = app_roles.iter().filter(|r| !known.contains(r)).map(|s| s.as_str()).collect();
        if !unknown.is_empty() {
            if known.is_empty() {
                eprintln!("error: contract.yaml defines no roles, so `{}` would do nothing. Add a roles: section first.", unknown.join(", "));
            } else {
                eprintln!("error: contract.yaml has no role {} (it has: {})", unknown.join(", "), known.join(", "));
            }
            return 2;
        }
    }
    let db_path = database_target(rest, "basewright.db");
    let db = match open_db(&db_path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    if let Err(e) = users::ensure(&db) {
        eprintln!("error: {}", e);
        return 1;
    }
    let password = |given: String| -> (String, bool) {
        if given.is_empty() {
            (format!("{}-{}", users::setup_code(), users::setup_code()), true)
        } else {
            (given, false)
        }
    };
    let done = |r: Result<(), String>, pw: &str, generated: bool, what: &str| -> i32 {
        match r {
            Ok(()) => {
                if generated {
                    println!("{}", pw);
                    eprintln!("{} `{}`. Temporary password printed above; change it after signing in.", what, name);
                } else {
                    eprintln!("{} `{}`.", what, name);
                }
                0
            }
            Err(e) => {
                eprintln!("error: {}", e);
                1
            }
        }
    };
    match rest.first().map(|s| s.as_str()) {
        Some("add") => {
            let role = scope.unwrap_or(Scope::Use);
            let (pw, generated) = password(opt(rest, "--password", ""));
            let r = users::create(&db, &name, &pw, role).and_then(|_| if app_roles.is_empty() { Ok(()) } else { users::set_roles(&db, &name, &app_roles) });
            let what = if app_roles.is_empty() { format!("created user ({})", role.as_str()) } else { format!("created user ({}, roles {})", role.as_str(), app_roles.join(",")) };
            done(r, &pw, generated, &what)
        }
        Some("reset-password") => {
            let (pw, generated) = password(opt(rest, "--password", ""));
            done(users::set_password(&db, &name, &pw), &pw, generated, "reset password for")
        }
        Some("list") => {
            for (n, role, _, roles) in users::list(&db) {
                println!("{:<24} {:<14} {}", n, if role == "owner" { "owner (admin)" } else { &role }, roles.join(","));
            }
            0
        }
        Some("set-roles") => done(users::set_roles(&db, &name, &app_roles), "", false, "set roles for"),
        Some("remove") => {
            let connector = connector_server::Manager::new(&opt(rest, "--contract", "contract.yaml"), &db_path);
            basewright_core::connectors::service::set_host(Some(std::sync::Arc::new(connector)));
            let result = users::remove(&db, &name);
            basewright_core::connectors::service::set_host(None);
            done(result, "", false, "removed user")
        }
        _ => 2,
    }
}

/// Role names declared in the contract (`--contract`, default contract.yaml):
/// None when the file cannot be read, an empty list when it has no roles.
fn contract_role_names(rest: &[String]) -> Option<Vec<String>> {
    let c = contract_for_roles(rest)?;
    Some(c["roles"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default())
}

fn contract_for_roles(rest: &[String]) -> Option<Value> {
    let path = opt(rest, "--contract", "contract.yaml");
    std::fs::read_to_string(&path).ok().and_then(|t| serde_yaml::from_str(&t).ok())
}

fn allow_internal_roles(rest: &[String], roles: &[String]) -> bool {
    let Some(contract) = contract_for_roles(rest) else { return true };
    if let Some(role) = roles.iter().find(|role| basewright_core::access::external_role(&contract, role)) {
        eprintln!("error: external role `{role}` can only be assigned to a channel");
        return false;
    }
    true
}

/// `basewright diff` / `basewright propose`: check a locally tested contract against
/// another Basewright server (e.g. production) and submit it there for approval.
fn remote_cmd(cmd: &str, rest: &[String]) -> i32 {
    let url = opt(rest, "--url", &basewright_core::env::get("BASEWRIGHT_URL").unwrap_or_default());
    let key = opt(rest, "--key", &basewright_core::env::get("BASEWRIGHT_API_KEY").unwrap_or_default());
    let path = opt(rest, "--contract", "contract.yaml");
    let summary = opt(rest, "--summary", "");
    if url.is_empty() || key.is_empty() {
        eprintln!("usage: basewright {} --url https://basewright.example.com --key <build key> [--contract contract.yaml]{}", cmd, if cmd == "propose" { " --summary \"what changes and why\"" } else { "" });
        eprintln!("       (--url and --key default to BASEWRIGHT_URL and BASEWRIGHT_API_KEY)");
        return 2;
    }
    if cmd == "propose" && summary.trim().is_empty() {
        eprintln!("error: --summary is required: one sentence the approver will read");
        return 2;
    }
    let yaml = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: cannot read {}: {}", path, e);
            return 1;
        }
    };
    if let Err(errs) = changes::parse_and_check(&yaml) {
        for e in errs {
            eprintln!("error: {}", e);
        }
        return 1;
    }
    let endpoint = format!("{}/api/v1/changes{}", url.trim_end_matches('/'), if cmd == "diff" { "/validate" } else { "" });
    // the contract tests beside it go with it: the server runs them on the proposed contract
    let mut payload = json!({"contract": yaml, "summary": summary});
    match local_cases(&path, &[]) {
        Ok(cases) if !cases.is_empty() => payload["cases"] = Value::Array(cases),
        Ok(_) => {}
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    }
    let resp = ureq::post(&endpoint).set("Authorization", &format!("Bearer {}", key)).send_json(payload);
    let body: Value = match resp {
        Ok(r) => r.into_json().unwrap_or(Value::Null),
        Err(ureq::Error::Status(code, r)) => {
            let b: Value = r.into_json().unwrap_or(Value::Null);
            eprintln!("error: {} refused it (HTTP {}): {}", url, code, b["error"]["message"].as_str().unwrap_or("no details"));
            return 1;
        }
        Err(e) => {
            eprintln!("error: cannot reach {}: {}", url, e);
            return 1;
        }
    };
    let report = if cmd == "diff" { &body } else { &body["report"] };
    if let Some(t) = report.get("tests").filter(|t| !t.is_null()) {
        println!("contract tests on the proposed contract: {} passed, {} failed", t["passed"], t["failed"]);
        for r in t["results"].as_array().into_iter().flatten().filter(|r| r["passed"] != json!(true)) {
            println!("{}", basewright_core::cases::words(r));
        }
    }
    for c in report["changes"].as_array().into_iter().flatten() {
        println!("  {}", c["text"].as_str().unwrap_or(""));
    }
    for i in report["impact"].as_array().into_iter().flatten() {
        println!("  ! {}", i.as_str().unwrap_or(""));
    }
    let already = report["already_true"].as_array().map(|a| a.len()).unwrap_or(0);
    if already > 0 {
        println!("already true on the live contract ({already}), not caused by this change:");
        for i in report["already_true"].as_array().into_iter().flatten() {
            println!("    {}", i.as_str().unwrap_or(""));
        }
    }
    println!("class: {}", report["class"].as_str().unwrap_or("?"));
    if cmd == "propose" {
        println!("proposed as {} - waiting for an admin to approve it at {}", body["id"].as_str().unwrap_or("?"), url);
    }
    0
}

fn key_cmd(rest: &[String]) -> i32 {
    if !matches!(rest.first().map(|s| s.as_str()), Some("create" | "list" | "revoke")) {
        eprintln!("{}", help::command("key").unwrap_or_default());
        return 2;
    }
    let db_path = database_target(rest, "basewright.db");
    let db = match open_db(&db_path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    if let Err(e) = auth::ensure(&db) {
        eprintln!("error: {}", e);
        return 1;
    }
    match rest.first().map(|s| s.as_str()) {
        Some("create") => {
            let name = opt(rest, "--name", "");
            let scope = match Scope::parse(&opt(rest, "--scope", "use")) {
                Some(s) => s,
                None => {
                    eprintln!("error: --scope must be use, build or owner");
                    return 2;
                }
            };
            let roles: Vec<String> = opt(rest, "--roles", "").split(',').map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect();
            if !allow_internal_roles(rest, &roles) {
                return 2;
            }
            match auth::create(&db, &name, scope, &roles) {
                Ok(key) => {
                    println!("{}", key);
                    eprintln!("created key `{}` with scope `{}`. Store it now: it is not shown again.", name, scope.as_str());
                    0
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    1
                }
            }
        }
        Some("list") => {
            let keys = auth::list(&db);
            if keys.is_empty() {
                println!("no API keys");
            }
            for (name, scope, _, roles) in keys {
                println!("{:<24} {:<8} {}", name, scope, roles.join(","));
            }
            0
        }
        Some("revoke") => {
            let name = rest.get(1).cloned().unwrap_or_default();
            if auth::revoke(&db, &name) > 0 {
                println!("revoked `{}`", name);
                0
            } else {
                eprintln!("error: no key named `{}`", name);
                1
            }
        }
        _ => 2,
    }
}

/// `serve` with its command-line options (also the entry point for service mode).
pub fn serve_from_args(rest: &[String]) -> i32 {
    // Flags win; environment variables are the fallback, for containers and
    // hosting platforms. PORT is the convention most platforms use.
    let env = |k: &str| basewright_core::env::get(k).filter(|v| !v.is_empty());
    let dir = env("BASEWRIGHT_DATA_DIR").map(std::path::PathBuf::from);
    let in_dir = |file: &str| dir.as_ref().map(|d| d.join(file).to_string_lossy().to_string()).unwrap_or_else(|| file.to_string());
    if let Some(d) = &dir {
        let _ = std::fs::create_dir_all(d);
    }
    let port = options::port(rest, env("BASEWRIGHT_PORT").or_else(|| env("PORT")));
    let remote = match tunnel::Remote::from_args(rest, env) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    serve(
        &opt(rest, "--contract", &in_dir("contract.yaml")),
        &database_target(rest, &in_dir("basewright.db")),
        (&opt(rest, "--host", &env("BASEWRIGHT_HOST").unwrap_or_else(|| "127.0.0.1".into())), port),
        &opt(rest, "--public-url", &env("BASEWRIGHT_PUBLIC_URL").unwrap_or_default()),
        rest.iter().any(|a| a == "--dev"),
        &remote,
        basewright_core::connectors::sending::Delivery {
            production: rest.iter().any(|a| a == "--production"),
            redirect: env("BASEWRIGHT_SEND_REDIRECT"),
        },
    )
}

fn opt(args: &[String], name: &str, default: &str) -> String {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| default.to_string())
}

/// Writes a new contract. One that is there already is only replaced with `force`.
fn write_contract(path: &std::path::Path, text: &str, force: bool) -> std::io::Result<()> {
    use std::io::Write;
    let mut how = std::fs::OpenOptions::new();
    how.write(true);
    if force { how.create(true).truncate(true) } else { how.create_new(true) };
    how.open(path)?.write_all(text.as_bytes())
}

fn positional(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i].starts_with("--") {
            i += 2;
        } else {
            return Some(args[i].clone());
        }
    }
    None
}

fn version_program_name(executable: &std::path::Path) -> &'static str {
    if executable.file_name().is_some_and(|name| name.to_string_lossy().to_ascii_lowercase().starts_with("keelson")) {
        "keelson"
    } else {
        "basewright"
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // contract tests run each case in an empty SQLite database in memory, never the app's
    basewright_core::cases::set_scratch(scratch_db);
    let rest = if args.is_empty() { &args[..] } else { &args[1..] };
    // Help never has side effects: `basewright serve --help` must not start a server.
    let first = args.first().map(|s| s.as_str()).unwrap_or("");
    if first == "help" || (help::wants_help(rest) && first != "service-run") {
        let topic = if first == "help" { rest.first().map(|s| s.as_str()).unwrap_or("") } else { first };
        match help::command(topic) {
            Some(text) => println!("{}", text),
            None => println!("{}", help::OVERVIEW),
        }
        std::process::exit(0);
    }
    let code = match args.first().map(|s| s.as_str()) {
        Some(command) if options::stop(command, rest) => 2,
        Some("init") => {
            let tpl = opt(rest, "--template", "crm");
            let force = rest.iter().any(|a| a == "--force");
            // `positional` takes the word after an option for its value
            let words: Vec<String> = rest.iter().filter(|a| *a != "--force").cloned().collect();
            let dir = positional(&words).unwrap_or_else(|| ".".to_string());
            let text = template_text(&tpl);
            match text {
                None => {
                    eprintln!("error: unknown template `{}` (available: {})", tpl, template_ids().join(", "));
                    1
                }
                Some(t) => {
                    let dest = std::path::Path::new(&dir).join("contract.yaml");
                    match std::fs::create_dir_all(&dir).and_then(|_| write_contract(&dest, &t, force)) {
                        Ok(()) => {
                            println!("created {}", dest.display());
                            0
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            eprintln!("error: {} already exists; pass --force to replace it", dest.display());
                            1
                        }
                        Err(e) => {
                            eprintln!("error: {}", e);
                            1
                        }
                    }
                }
            }
        }
        Some("templates") => {
            for t in template_list()["items"].as_array().unwrap() {
                println!("{:<10} {} - {}", t["id"].as_str().unwrap(), t["title"].as_str().unwrap(), t["description"].as_str().unwrap());
            }
            0
        }
        Some("validate") => {
            let p = positional(rest).unwrap_or_else(|| "contract.yaml".to_string());
            validate_contract(&p)
        }
        Some("--help" | "-h" | "help") => {
            println!("{}", help::OVERVIEW);
            0
        }
        Some("--version" | "-V" | "version") => {
            // Keelson updaters through 0.0.18 require this prefix from keelson[.exe].new.
            let executable = std::env::args_os().next()
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::current_exe().ok())
                .unwrap_or_default();
            println!("{} {}", version_program_name(&executable), env!("CARGO_PKG_VERSION"));
            0
        }
        Some("serve") => serve_from_args(rest),
        Some("cli-image") => cli_container::image_command(rest),
        Some("service") => service::main(rest),
        Some("update") => update::main(rest),
        #[cfg(windows)]
        Some("service-run") => service::run_as_windows_service(rest.first().map(|s| s.as_str()).unwrap_or("basewright")),
        Some("dev") => {
            // local build-and-test loop: template on first run, then live reload
            let contract = opt(rest, "--contract", "contract.yaml");
            if !std::path::Path::new(&contract).exists() {
                let tpl = opt(rest, "--template", "empty");
                match template_text(&tpl) {
                    Some(t) => {
                        let _ = std::fs::write(&contract, t);
                        println!("basewright: created {} from template `{}`", contract, tpl);
                    }
                    None => {
                        eprintln!("error: unknown template `{}` (available: {})", tpl, template_ids().join(", "));
                        std::process::exit(1);
                    }
                }
            }
            let port = options::port(rest, None);
            // a tunnel (flag or BASEWRIGHT_TUNNEL) is refused in dev mode by `serve`
            match tunnel::Remote::from_args(rest, |k| basewright_core::env::get(k).filter(|v| !v.is_empty())) {
                Ok(remote) => serve(&contract, &database_target(rest, "basewright-dev.db"), ("127.0.0.1", port), "", true, &remote, basewright_core::connectors::sending::Delivery { production: false, redirect: basewright_core::env::get("BASEWRIGHT_SEND_REDIRECT") }),
                Err(e) => {
                    eprintln!("error: {}", e);
                    2
                }
            }
        }
        Some(cmd @ ("propose" | "diff")) => remote_cmd(cmd, rest),
        Some("pull") => {
            // fetch another server's live contract, to start a change from what is really running
            let url = opt(rest, "--url", &basewright_core::env::get("BASEWRIGHT_URL").unwrap_or_default());
            let key = opt(rest, "--key", &basewright_core::env::get("BASEWRIGHT_API_KEY").unwrap_or_default());
            let out = opt(rest, "--contract", "contract.yaml");
            if url.is_empty() || key.is_empty() {
                eprintln!("usage: basewright pull --url https://basewright.example.com --key <build key> [--contract contract.yaml] [--force]");
                2
            } else if std::path::Path::new(&out).exists() && !rest.iter().any(|a| a == "--force") {
                eprintln!("error: {} already exists; pass --force to replace it", out);
                1
            } else {
                match ureq::get(&format!("{}/api/v1/contract", url.trim_end_matches('/'))).set("Authorization", &format!("Bearer {}", key)).call() {
                    Ok(r) => {
                        let b: Value = r.into_json().unwrap_or(Value::Null);
                        match b["contract"].as_str().filter(|c| !c.is_empty()).map(|c| std::fs::write(&out, c)) {
                            Some(Ok(())) => {
                                println!("wrote {} (live contract version {} from {})", out, b["version"], url);
                                // the server's contract tests, beside it
                                if let Some(all) = b["cases"].as_array().filter(|c| !c.is_empty()) {
                                    let cases = pulled_cases(&out, all);
                                    let dir = std::path::Path::new(&out).parent().map(|d| d.join("tests")).unwrap_or_else(|| "tests".into());
                                    let file = dir.join("server.yaml");
                                    match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, basewright_core::cases::to_yaml(&cases))) {
                                        Ok(()) => println!("wrote {} ({} of the server's {} contract tests; the others are in your own files)", file.display(), cases.len(), all.len()),
                                        Err(e) => eprintln!("warning: cannot write {}: {}", file.display(), e),
                                    }
                                }
                                0
                            }
                            Some(Err(e)) => {
                                eprintln!("error: cannot write {}: {}", out, e);
                                1
                            }
                            None => {
                                eprintln!("error: {} has no contract yet", url);
                                1
                            }
                        }
                    }
                    Err(ureq::Error::Status(code, r)) => {
                        let b: Value = r.into_json().unwrap_or(Value::Null);
                        eprintln!("error: {} refused it (HTTP {}): {}", url, code, b["error"]["message"].as_str().unwrap_or("no details"));
                        1
                    }
                    Err(e) => {
                        eprintln!("error: cannot reach {}: {}", url, e);
                        1
                    }
                }
            }
        }
        // the guides for AI coding tools; `claude-skill` is the older name for the Claude Code part
        Some("skills") => skills_cli::main(rest),
        Some("claude-skill") => skills_cli::install_cmd(rest, "claude"),
        Some("mcp") => match Scope::parse(&opt(rest, "--scope", "build")).filter(|s| *s != Scope::Owner) {
            Some(scope) => mcp_stdio(&opt(rest, "--contract", "contract.yaml"), &database_target(rest, "basewright.db"), scope),
            None => {
                eprintln!("error: --scope must be use or build (approval stays with a human owner)");
                2
            }
        },
        Some("restore") => backup_cli::main(rest, true),
        Some("backup") if rest.iter().any(|a| a == "--to") || rest.first().is_some_and(|a| a == "list" || a == "decrypt" || a == "check" || a == "r2") => backup_cli::main(rest, false),
        Some("backup") => {
            // A consistent copy of the database while the server keeps running, plus the contract.
            let env = |k: &str| basewright_core::env::get(k).filter(|v| !v.is_empty());
            let dir = env("BASEWRIGHT_DATA_DIR").unwrap_or_else(|| ".".into());
            let db_path = database_target(rest, &std::path::Path::new(&dir).join("basewright.db").to_string_lossy());
            let contract = opt(rest, "--contract", &std::path::Path::new(&dir).join("contract.yaml").to_string_lossy());
            let out = opt(rest, "--out", "");
            if out.is_empty() {
                eprintln!("usage: basewright backup --out <new folder> [--db basewright.db] [--contract contract.yaml]");
                2
            } else if default_database(&std::path::Path::new(&out).join("basewright.db")).exists() {
                eprintln!("error: {} already holds a backup; choose a new folder", out);
                1
            } else {
                // Keelson opens a plain backup folder using this filename by default.
                let dest = std::path::Path::new(&out).join(backup::ARCHIVE_DB);
                let result = std::fs::create_dir_all(&out)
                    .map_err(|e| e.to_string())
                    .and_then(|_| if backends::is_postgres_url(&db_path) || std::path::Path::new(&db_path).exists() { Ok(()) } else { Err(format!("no database at {}", db_path)) })
                    .and_then(|_| backends::open(&db_path).map_err(|e| e.to_string()))
                    .and_then(|db| db.backup_to(&dest.to_string_lossy()).map_err(|e| e.to_string()))
                    .and_then(|_| if std::path::Path::new(&contract).exists() { std::fs::copy(&contract, std::path::Path::new(&out).join("contract.yaml")).map(|_| ()).map_err(|e| e.to_string()) } else { Ok(()) })
                    .and_then(|_| {
                        let files = filestore::files_dir(&db_path);
                        if files.is_dir() { filestore::copy_dir(&files, &std::path::Path::new(&out).join("files")) } else { Ok(()) }
                    });
                match result {
                    Ok(()) => {
                        println!("backup written to {}", out);
                        0
                    }
                    Err(e) => {
                        eprintln!("error: {}", e);
                        1
                    }
                }
            }
        }
        Some("import") => import_cli::main(rest),
        Some("connector") => connector_cli::main(rest),
        Some("automation") => automation_cmd(rest),
        Some("test") => test_cmd(rest),
        Some("source") => source_cli::main(rest),
        Some("export") => export_cli::main(rest),
        Some("asset") => asset_cli::main(rest),
        Some("key") => key_cmd(rest),
        Some("user") => user_cmd(rest),
        Some("remote-access") => remote_access_cli::main(rest),
        Some(typed) => {
            eprintln!("{}", options::no_command(typed));
            2
        }
        None => {
            eprintln!("{}", help::OVERVIEW);
            2
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
#[test]
fn version_program_name_uses_executable_filename() {
    for (filename, expected) in [
        ("basewright", "basewright"),
        ("basewright.exe", "basewright"),
        ("keelson", "keelson"),
        ("keelson.new", "keelson"),
        ("keelson.exe.new", "keelson"),
        ("KEELSON.EXE", "keelson"),
    ] {
        assert_eq!(version_program_name(std::path::Path::new(filename)), expected, "{filename}");
    }
}

#[cfg(test)]
mod database_target_tests {
    use super::{database_target, default_database};
    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    #[test]
    fn uses_existing_legacy_default_database_in_place() {
        let tmp = crate::backup::Scratch::new(&std::env::temp_dir()).unwrap();
        let current = tmp.0.join("basewright.db");
        let legacy = tmp.0.join("keelson.db");
        assert_eq!(default_database(&current), current);
        let db = rusqlite::Connection::open(&legacy).unwrap();
        db.execute_batch("CREATE TABLE Existing (id INTEGER); INSERT INTO Existing VALUES (42);").unwrap();
        let selected = rusqlite::Connection::open(default_database(&current)).unwrap();
        assert_eq!(selected.query_row("SELECT id FROM Existing", [], |row| row.get::<_, i64>(0)).unwrap(), 42);
        assert!(!current.exists());
        rusqlite::Connection::open(&current).unwrap();
        assert_eq!(default_database(&current), current);
        assert!(legacy.is_file());
    }

    // one test, so the environment is not raced by a parallel test
    #[test]
    fn flags_win_over_the_environment() {
        let saved = ["BASEWRIGHT_DATABASE_URL", "KEELSON_DATABASE_URL", "DATABASE_URL"]
            .map(|name| (name, std::env::var_os(name)));
        for (name, _) in &saved { std::env::remove_var(name); }
        std::env::set_var("KEELSON_DATABASE_URL", "postgres://legacy/db");
        assert_eq!(database_target(&[], "basewright.db"), "postgres://legacy/db");
        std::env::set_var("BASEWRIGHT_DATABASE_URL", "postgres://env/db");
        assert_eq!(database_target(&a(&["--db", "local.db"]), "basewright.db"), "local.db", "an explicit --db is never redirected");
        assert_eq!(database_target(&a(&["--database-url", "postgres://flag/db", "--db", "x.db"]), "basewright.db"), "postgres://flag/db");
        assert_eq!(database_target(&a(&[]), "basewright.db"), "postgres://env/db", "no flag: the environment applies");
        std::env::remove_var("BASEWRIGHT_DATABASE_URL");
        std::env::remove_var("KEELSON_DATABASE_URL");
        assert_eq!(database_target(&a(&[]), "basewright.db"), "basewright.db");
        for (name, value) in saved {
            if let Some(value) = value { std::env::set_var(name, value); }
        }
    }
}
