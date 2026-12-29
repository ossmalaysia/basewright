use super::*;
use std::cell::RefCell;
use std::path::Path;

thread_local! {
    static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

#[test]
fn a_warning_reaches_the_log_of_the_host() {
    let db = Connection::new(Box::new(db::test_sqlite::Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    let contract = json!({ "entities": { "Ghost": { "fields": { "code": { "type": "text", "unique": true } } } } });
    set_logger(|message| LOG.with(|lines| lines.borrow_mut().push(message.into())));
    ensure_indexes(&db, &contract);
    set_logger(|message| eprintln!("basewright: {message}"));
    let lines = LOG.with(|lines| lines.take());
    assert!(lines.iter().any(|line| line.starts_with("could not create index on Ghost.code: ")), "{lines:?}");
}

/// On Cloudflare `eprintln!` goes nowhere: only the host's log sink is kept.
#[test]
fn core_writes_only_to_the_log_of_the_host() {
    fn read(dir: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                read(&path, found);
            } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                let code = source.split("#[cfg(test)]\nmod ").next().unwrap();
                found.extend(code.lines().filter(|line| !line.trim().starts_with("//") && (line.contains("eprintln!") || line.contains("stderr()"))).map(|line| format!("{name}: {}", line.trim())));
            }
        }
    }
    let mut found = Vec::new();
    read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
    assert_eq!(found.len(), 1, "use log_diagnostic: {found:#?}");
    assert!(found[0].contains("basewright: {message}"), "{found:?}");
}
