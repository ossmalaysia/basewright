use crate::backup::{key_text, Folder, Provider, Scratch, ARCHIVE_DB};
use crate::{backends, backup_cli, open_app, test_support};
use basewright_core::{handle, params};
use serde_json::json;
use std::{fs, path::Path};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests-fixtures/v0.0.18");
const CONTRACT: &str = include_str!("../tests-fixtures/v0.0.18/contract.yaml");

#[test]
fn v0_0_18_database_can_be_backed_up_and_written() {
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let db_path = tmp.0.join(ARCHIVE_DB);
    let contract_path = tmp.0.join("contract.yaml");
    fs::copy(Path::new(FIXTURE).join(ARCHIVE_DB), &db_path).unwrap();
    fs::copy(Path::new(FIXTURE).join("contract.yaml"), &contract_path).unwrap();
    let db_path = db_path.to_str().unwrap();
    let contract_path = contract_path.to_str().unwrap();

    // Back up the original schema before opening the app can refresh any indexes.
    let folder = Folder(tmp.0.join("backups"));
    let key = [19; 32];
    let args = [
        "--to".into(),
        format!("folder:{}", folder.0.display()),
        "--db".into(),
        db_path.into(),
        "--contract".into(),
        contract_path.into(),
        "--key".into(),
        key_text(&key),
    ];
    backup_cli::run(&args, false).unwrap();
    let archives = folder.list().unwrap();
    assert_eq!(archives.len(), 1);
    let archive = &archives[0].0;
    assert!(archive.starts_with("keelson-legacy-fixture-"), "{archive}");
    let restored = tmp.0.join("restored");
    crate::backup::restore(&folder.0.join(archive), &key, &restored).unwrap();

    let db = backends::open(db_path).unwrap();
    let vacuumed = tmp.0.join("vacuumed.db");
    db.execute("VACUUM INTO ?1", params![vacuumed.to_str().unwrap()])
        .unwrap();
    for copy in [restored.join(ARCHIVE_DB), vacuumed] {
        let copy = backends::open_reader(copy.to_str().unwrap()).unwrap();
        let count: i64 = copy
            .query_row("SELECT COUNT(*) FROM Item", params![], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 3);
    }

    // SQLite resolves function names and argument counts when compiling the
    // inserts, including expressions in indexes, CHECKs and generated columns.
    // This fixture has no triggers.
    let mut schema = db.prepare(
        "SELECT name, type FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT GLOB 'sqlite_*'",
    ).unwrap();
    let objects = schema
        .query_map(params![], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap();
    for object in objects {
        let (name, kind) = object.unwrap();
        let quoted = format!("\"{}\"", name.replace('"', "\"\""));
        let sql = if kind == "table" {
            format!("EXPLAIN INSERT INTO {quoted} DEFAULT VALUES")
        } else {
            format!("EXPLAIN SELECT * FROM {quoted}")
        };
        db.query_row(&sql, params![], |row| row.get::<_, i64>(0))
            .unwrap_or_else(|err| panic!("{sql}: {err}"));
    }
    drop(schema);
    drop(db);

    let app = open_app(contract_path, db_path).unwrap();
    let actor = test_support::root();
    let (_, inserted) = handle(
        &app.db,
        &app.contract,
        &actor,
        "POST",
        "/api/v1/records/Item",
        &json!({"code": "D04", "name": "Delta"}).to_string(),
    )
    .unwrap();
    assert_eq!(inserted["folded_name"], "delta");
    let (_, updated) = handle(
        &app.db,
        &app.contract,
        &actor,
        "PATCH",
        "/api/v1/records/Item/item-one",
        &json!({"code": "A11", "name": "Updated Alpha"}).to_string(),
    )
    .unwrap();
    assert_eq!(updated["folded_name"], "updated alpha");
    let count: i64 = app
        .db
        .query_row("SELECT COUNT(*) FROM Item", params![], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 4);
    let integrity: Vec<String> = app
        .db
        .prepare("PRAGMA integrity_check")
        .unwrap()
        .query_map(params![], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(integrity, ["ok"]);
}

#[test]
fn generated_schema_uses_rollback_compatible_function_names() {
    let (db, _) = test_support::open(CONTRACT);
    for name in ["kx_Item_code", "kx_Item_name", "kx_Item_folded_name"] {
        db.query_row(
            "SELECT name FROM sqlite_master WHERE name = ?1",
            params![name],
            |row| row.get::<_, String>(0),
        )
        .unwrap_or_else(|err| panic!("expected generated index {name}: {err}"));
    }
    // Include table definitions because generated columns can also call functions.
    let mut stmt = db
        .prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL")
        .unwrap();
    for sql in stmt
        .query_map(params![], |row| row.get::<_, String>(0))
        .unwrap()
    {
        let sql = sql.unwrap();
        let lower = sql.to_ascii_lowercase();
        for (paren, _) in lower.match_indices('(') {
            let name = lower[..paren]
                .trim_end()
                .trim_end_matches(['"', '`', ']'])
                .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap();
            assert!(
                !name.starts_with("basewright_"),
                "persisted schema uses {name}: {sql}"
            );
        }
    }
}
