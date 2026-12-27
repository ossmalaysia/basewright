//! The records a template can start with, such as a chart of accounts: the
//! `starter.jsonl` next to its contract, in the import format (import.rs).
//! The gallery loads them while it makes the workspace; `basewright import`
//! loads the same file by hand.
use crate::import::{self, Input};
use crate::{ApiErr, Connection};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub struct Starter {
    /// What they are, for a person choosing the template.
    title: String,
    records: Vec<Input>,
    /// Lines that are not JSON.
    broken: Vec<String>,
}

/// The starter records of template `id`. None when it has none, or when they
/// come with files: those need `basewright import --files-dir`.
pub fn of(id: &str, contract: &Value) -> Option<Starter> {
    let on_disk = std::path::Path::new("templates").join(id);
    // a contract on disk is not the one built in, whose records may not fit it
    if on_disk.join("contract.yaml").is_file() {
        return parse(None, contract, &std::fs::read_to_string(on_disk.join("starter.jsonl")).ok()?);
    }
    let accounts = "Chart of accounts and tax codes";
    let (title, text) = match id {
        "accounting" => (accounts, include_str!("../../../templates/accounting/starter.jsonl")),
        "distribution" => (accounts, include_str!("../../../templates/distribution/starter.jsonl")),
        "hr" => ("Sample departments", include_str!("../../../templates/hr/starter.jsonl")),
        _ => return None,
    };
    parse(Some(title), contract, text)
}

/// Without a `title`, they are called by their record types.
fn parse(title: Option<&str>, contract: &Value, text: &str) -> Option<Starter> {
    let (records, broken) = import::parse_lines(text);
    let has_files = |r: &Value| {
        let fields = &contract["entities"][r["entity"].as_str().unwrap_or("")]["fields"];
        r.get("documents").is_some() || r["data"].as_object().into_iter().flatten().any(|(name, v)| !v.is_null() && fields[name]["type"] == "file")
    };
    if (records.is_empty() && broken.is_empty()) || records.iter().any(|r| has_files(&r.record)) {
        return None;
    }
    let title = title.map(str::to_string).unwrap_or_else(|| {
        let types: BTreeSet<&str> = records.iter().filter_map(|r| r.record["entity"].as_str()).collect();
        types.into_iter().map(|e| contract["entities"][e]["title"].as_str().unwrap_or(e)).collect::<Vec<_>>().join(", ")
    });
    Some(Starter { title, records, broken })
}

impl Starter {
    /// For the list of templates.
    pub fn summary(&self) -> Value {
        json!({"title": self.title, "records": self.records.len()})
    }

    /// Loads them all, or answers why not. Run inside the transaction that
    /// makes the workspace, which a refusal undoes.
    pub fn load(self, db: &Connection, contract: &Value) -> Result<(), ApiErr> {
        const WITHOUT: &str = "The workspace can also start without its starter records.";
        // the request began before there was a contract, so without its time zone
        crate::set_clock(contract);
        // asked first, for the answer an app at its limit gives everywhere
        crate::limits::records(db, contract, self.records.len() as i64, true).map_err(|e| (e.0, e.1, format!("{} {WITHOUT}", e.2), e.3))?;
        let no_files = |path: &str| Err(format!("`{path}`: starter records cannot bring files"));
        let options = import::Options { check_refs: true, ..Default::default() };
        let problems = match import::run_inputs(db, contract, None, &no_files, self.records, self.broken, &options) {
            Ok(report) => report.dangling,
            Err(errors) => errors,
        };
        if !problems.is_empty() {
            let why = format!("The starter records could not be loaded: {}. {WITHOUT}", problems.join("; "));
            return Err((422, "starter_refused", why, Some("starter".into())));
        }
        // kept values that ensure_tables filled while there were no records
        crate::refresh_stored(db, contract);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{test_sqlite::Sqlite, Db};
    use crate::{changes, create_workspace, params};

    const CONTRACT: &str = r#"
app: { name: t, title: T }
entities:
  Group:
    title: Item group
    fields:
      name: { type: text, required: true }
      logo: { type: file }
  Item:
    fields:
      name: { type: text, unique: true }
      group: { type: ref, entity: Group }
    computed:
      label: { type: text, expr: "upper(name)", index: true }
"#;
    const GOOD: &str = r#"{"entity":"Group","id":"g","data":{"name":"Tools","logo":null}}
{"entity":"Item","id":"i","data":{"name":"Saw","group":"g"}}"#;

    fn new_db() -> Db {
        Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())))
    }

    fn setup(db: &Db) -> std::path::PathBuf {
        changes::ensure(db).unwrap();
        std::env::temp_dir().join(format!("basewright-starter-{}", crate::new_id())).join("contract.yaml")
    }

    fn starter(text: &str) -> Option<Starter> {
        parse(None, &changes::parse_and_check(CONTRACT).unwrap(), text)
    }

    #[test]
    fn records_with_files_are_not_offered() {
        assert_eq!(starter(GOOD).unwrap().summary(), json!({"title": "Item group, Item", "records": 2}));
        assert!(starter("").is_none());
        assert!(starter(r#"{"entity":"Group","id":"g","data":{"name":"Tools","logo":{"file":"a.png"}}}"#).is_none());
        assert!(starter(r#"{"entity":"Item","id":"i","data":{},"documents":{}}"#).is_none());
    }

    #[test]
    fn a_workspace_starts_with_all_of_them_or_not_at_all() {
        let db = new_db();
        let path = setup(&db);
        let at = path.to_str().unwrap();
        let bad = [
            ("{", "not valid JSON"),
            (r#"{"entity":"Item","id":"i","data":{"name":"Saw","group":"gone"}}"#, "gone"),
            (&format!("{GOOD}\n{}", r#"{"entity":"Item","id":"j","data":{"name":"Saw"}}"#), "name"),
        ];
        for (text, why) in bad {
            let e = crate::make_workspace(&db, at, "own", CONTRACT, starter(text)).unwrap_err();
            assert_eq!((e.0, e.1), (422, "starter_refused"), "{e:?}");
            assert!(e.2.contains(why), "{e:?}");
            assert_eq!(changes::current_version(&db), 0);
            assert!(!path.exists());
            let left: i64 = db.query_row("SELECT (SELECT COUNT(*) FROM \"Item\") + (SELECT COUNT(*) FROM \"Group\") + (SELECT COUNT(*) FROM _audit)", params![], |r| r.get(0)).unwrap();
            assert_eq!(left, 0, "{text}");
        }
        // over the limit on records, the answer is the one a save gets
        db.execute("INSERT INTO _limits (source, kind, max, issued, set_at) VALUES ('server', 'records', 1, 0, 'now')", params![]).unwrap();
        let e = crate::make_workspace(&db, at, "own", CONTRACT, starter(GOOD)).unwrap_err();
        assert_eq!((e.0, e.1, changes::current_version(&db), path.exists()), (403, "limit_reached", 0, false), "{e:?}");
        db.execute("DELETE FROM _limits", params![]).unwrap();
        // the same person can choose again
        crate::make_workspace(&db, at, "own", CONTRACT, starter(GOOD)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), CONTRACT);
        let item: String = db.query_row("SELECT json_extract(data, '$.group') || json_extract(data, '$.label') FROM \"Item\"", params![], |r| r.get(0)).unwrap();
        assert_eq!((item.as_str(), changes::current_version(&db)), ("gSAW", 1));
        // and never over one that is there
        let e = crate::make_workspace(&db, at, "own", CONTRACT, None).unwrap_err();
        assert_eq!((e.0, path.exists()), (409, true));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_request_says_whether_to_load_them() {
        let ask = |body: Value| {
            let db = new_db();
            let path = setup(&db);
            let made = create_workspace(&db, path.to_str().unwrap(), &body.to_string()).map_err(|e| (e.0, e.1));
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
            made.map(|_| db.query_row("SELECT COUNT(*) FROM \"Account\"", params![], |r| r.get::<_, i64>(0)).unwrap_or(-1))
        };
        assert_eq!(ask(json!({"template": "accounting", "starter": true})), Ok(47));
        assert_eq!(ask(json!({"template": "distribution", "starter": true})), Ok(47));
        assert_eq!(ask(json!({"template": "hr", "starter": true})), Ok(-1));
        assert_eq!(ask(json!({"template": "accounting", "starter": false})), Ok(0));
        assert_eq!(ask(json!({"template": "accounting"})), Ok(0));
        assert_eq!(ask(json!({"template": "crm", "starter": true})), Err((422, "no_starter_records")));
        assert_eq!(ask(json!({"template": "accounting", "starter": "yes"})), Err((422, "invalid_starter")));
    }
}
