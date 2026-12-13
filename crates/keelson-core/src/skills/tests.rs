use super::*;
use crate::auth::{Scope, Via};
use crate::db::{fail, Backend, Cell, Db, DbErr, Dialect, Param, Row};
use rusqlite::types::ValueRef;
use rusqlite::{params_from_iter, Connection, ToSql};

struct Sqlite(Connection);

impl Backend for Sqlite {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    fn execute(&self, sql: &str, params: &[Param]) -> Result<usize, DbErr> {
        self.0.execute(sql, params_from_iter(params.iter().map(sqlite_param))).or_else(fail)
    }

    fn execute_batch(&self, sql: &str) -> Result<(), DbErr> {
        self.0.execute_batch(sql).or_else(fail)
    }

    fn query(&self, sql: &str, params: &[Param]) -> Result<Vec<Row>, DbErr> {
        let mut stmt = self.0.prepare(sql).or_else(fail)?;
        let columns = stmt.column_count();
        let rows = stmt.query_map(params_from_iter(params.iter().map(sqlite_param)), |row| {
            let mut cells = Vec::with_capacity(columns);
            for i in 0..columns {
                cells.push(match row.get_ref(i)? {
                    ValueRef::Null | ValueRef::Blob(_) => Cell::Null,
                    ValueRef::Integer(value) => Cell::Int(value),
                    ValueRef::Real(value) => Cell::Real(value),
                    ValueRef::Text(value) => Cell::Text(String::from_utf8_lossy(value).into_owned()),
                });
            }
            Ok(Row(cells))
        }).or_else(fail)?;
        rows.collect::<rusqlite::Result<_>>().or_else(fail)
    }

    fn begin_read(&self) -> Result<(), DbErr> {
        self.execute_batch("BEGIN")
    }

    fn commit(&self) -> Result<(), DbErr> {
        self.execute_batch("COMMIT")
    }

    fn rollback(&self) -> Result<(), DbErr> {
        self.execute_batch("ROLLBACK")
    }
}

fn sqlite_param(param: &Param) -> &dyn ToSql {
    match param {
        Param::Null => &rusqlite::types::Null,
        Param::Int(value) => value,
        Param::Text(value) => value,
    }
}

const CONTRACT: &str = r#"
keelson: 1
app: { name: work, title: Work }
roles:
  ai_agent: { title: Agent }
  engineer: { title: Engineer }
  admin: { title: Admin }
entities:
  Playbook:
    skills: { name: slug, description: summary, body: steps, when: "status == 'PUBLISHED'" }
    card: { title: slug, subtitle: [summary] }
    fields:
      slug: { type: text, unique: true }
      summary: { type: text }
      steps: { type: text, format: markdown }
      status: { type: enum, values: [DRAFT, PUBLISHED, RETIRED] }
      audience: { type: enum, values: [MANAGERS, EVERYONE] }
    access:
      - { roles: [ai_agent], allow: [read], where: "status == 'PUBLISHED'" }
      - { roles: [ai_agent], allow: [create] }
      - { roles: [engineer], allow: [read], where: "status == 'PUBLISHED' && audience == 'EVERYONE'" }
      - { roles: [admin], allow: [read, create, update] }
"#;

const DESCRIPTION: &str = "Prepare: \"the team's report\"\nReview café totals.\u{85}\u{2028}\n---\n";
const BODY: &str = "# Steps\n\nCheck with José.";

fn actor(role: &str, scope: Scope) -> Actor {
    Actor {
        via: Via::Api, owner: None, client: None, name: role.into(), scope,
        roles: vec![role.into()], all_data: role == "admin", key: true,
    }
}

fn seed(app: &App, id: &str, slug: &str, status: &str, audience: &str, summary: &str, steps: &str) {
    let data = json!({ "slug": slug, "status": status, "audience": audience, "summary": summary, "steps": steps });
    app.db.execute("INSERT INTO Playbook (id, version, created_at, updated_at, data) VALUES (?1, 1, '', '', ?2)", params![id, data.to_string()]).unwrap();
}

fn app() -> App {
    let contract = crate::changes::parse_and_check(CONTRACT).unwrap();
    let db = Db::new(Box::new(Sqlite(Connection::open_in_memory().unwrap())));
    crate::ensure_tables(&db, &contract).unwrap();
    let app = App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
    for (name, status, audience) in [
        ("everyone", "PUBLISHED", "EVERYONE"), ("managers", "PUBLISHED", "MANAGERS"),
        ("draft", "DRAFT", "EVERYONE"), ("retired", "RETIRED", "EVERYONE"),
        ("Invalid--Name", "PUBLISHED", "EVERYONE"),
    ] {
        seed(&app, name, name, status, audience, DESCRIPTION, BODY);
    }
    app
}

fn rpc(app: &mut App, actor: &Actor, method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    crate::mcp::handle(app, actor, &json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })).unwrap()
}

fn refused(app: &mut App, actor: &Actor, uri: &str) {
    for method in ["skills/get", "resources/read"] {
        let got = rpc(app, actor, method, json!({"uri": uri}));
        assert_eq!(got, json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32602, "message": "No skill is served at this URI"}}), "{method}: {uri}");
    }
}

#[test]
fn discovery_advertises_only_configured_skills_and_resource_list_stays_guides_only() {
    let mut app = app();
    let actor = actor("engineer", Scope::Use);
    for method in ["initialize", "server/discover"] {
        let result = &rpc(&mut app, &actor, method, json!({}))["result"];
        assert!(result["capabilities"]["resources"].is_object());
        assert_eq!(result["capabilities"]["extensions"], json!({"io.modelcontextprotocol/skills": {}}));
        let guidance = result["instructions"].as_str().unwrap();
        assert!(guidance.contains("skills/list") && guidance.contains("list_records on Playbook for a compact index") && guidance.contains("get_record"));
    }
    let list = rpc(&mut app, &actor, "resources/list", json!({}));
    assert_eq!(list["result"]["resultType"], "complete");
    let resources = list["result"]["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0]["uri"], crate::guides::APP_URI);
    app.contract["entities"]["Playbook"].as_object_mut().unwrap().remove("skills");
    for method in ["initialize", "server/discover"] {
        let result = &rpc(&mut app, &actor, method, json!({}))["result"];
        assert!(result["capabilities"].get("extensions").is_none());
        assert!(!result["instructions"].as_str().unwrap().contains("skills/list"));
    }
    refused(&mut app, &actor, "skill://everyone/SKILL.md");
}

#[test]
fn manifest_matches_the_exact_markdown_bytes_and_frontmatter() {
    let mut app = app();
    let actor = actor("engineer", Scope::Use);
    let uri = "skill://everyone/SKILL.md";
    let read = rpc(&mut app, &actor, "resources/read", json!({ "uri": uri }));
    let text = read["result"]["contents"][0]["text"].as_str().unwrap();
    assert_eq!(read["result"], json!({
        "resultType": "complete", "ttlMs": 0, "cacheScope": "private",
        "contents": [{"uri": uri, "mimeType": "text/markdown", "text": text}],
    }));
    let (yaml, body) = text.strip_prefix("---\n").unwrap().split_once("\n---\n\n").unwrap();
    assert_eq!(body, BODY);
    let frontmatter: Value = serde_yaml::from_str(yaml).unwrap();
    assert_eq!(frontmatter, json!({"name": "everyone", "description": DESCRIPTION}));
    let entry = json!({
        "uri": uri, "frontmatter": frontmatter,
        "resources": [{"uri": uri, "digest": format!("sha256:{:x}", Sha256::digest(text.as_bytes())), "size": text.len()}],
    });
    assert_eq!(rpc(&mut app, &actor, "skills/list", json!({}))["result"], json!({
        "resultType": "complete", "ttlMs": 0, "cacheScope": "private", "skills": [entry],
    }));
    assert_eq!(rpc(&mut app, &actor, "skills/get", json!({ "uri": uri }))["result"], json!({
        "resultType": "complete", "ttlMs": 0, "cacheScope": "private", "skill": entry,
    }));
    assert_eq!(rpc(&mut app, &actor, "resources/read", json!({ "uri": uri })), read);
}

#[test]
fn list_and_direct_reads_apply_publication_and_record_access_at_every_scope() {
    let mut app = app();
    for (role, scope, expected) in [
        ("ai_agent", Scope::Use, vec!["everyone", "managers"]),
        ("engineer", Scope::Build, vec!["everyone"]),
        ("admin", Scope::Owner, vec!["everyone", "managers"]),
        ("outsider", Scope::Use, vec![]),
    ] {
        let actor = actor(role, scope);
        let list = rpc(&mut app, &actor, "skills/list", json!({}));
        let entries = list["result"]["skills"].as_array().unwrap();
        let names: Vec<_> = entries.iter().map(|e| e["frontmatter"]["name"].as_str().unwrap()).collect();
        assert_eq!(names, expected, "{role}");
        for name in ["everyone", "managers", "draft", "retired", "unknown", "Invalid--Name"] {
            let uri = format!("skill://{name}/SKILL.md");
            if expected.contains(&name) {
                let entry = entries.iter().find(|e| e["uri"] == uri).unwrap();
                assert_eq!(&rpc(&mut app, &actor, "skills/get", json!({"uri": uri}))["result"]["skill"], entry);
                assert_eq!(rpc(&mut app, &actor, "resources/read", json!({"uri": uri}))["result"]["contents"][0]["uri"], uri);
            } else {
                refused(&mut app, &actor, &uri);
            }
        }
    }
    // The parent record is still readable by an admin through the ordinary API.
    let admin = actor("admin", Scope::Owner);
    assert_eq!(crate::route(&mut app, &admin, "GET", "/api/v1/records/Playbook/draft", "").unwrap().1["status"], "DRAFT");
}

#[test]
fn any_hidden_mapped_field_blocks_listing_and_both_direct_reads() {
    let mut app = app();
    let actor = actor("engineer", Scope::Use);
    for key in ["slug", "summary", "steps"] {
        app.contract["entities"]["Playbook"]["fields"][key]["read"] = json!(["admin"]);
        let (_, record) = crate::route(&mut app, &actor, "GET", "/api/v1/records/Playbook/everyone", "").unwrap();
        assert!(record.get(key).is_none());
        assert!(access::contract_for(&app.contract, &actor)["entities"]["Playbook"].get("skills").is_none());
        assert_eq!(rpc(&mut app, &actor, "skills/list", json!({}))["result"]["skills"], json!([]));
        refused(&mut app, &actor, "skill://everyone/SKILL.md");
        app.contract["entities"]["Playbook"]["fields"][key].as_object_mut().unwrap().remove("read");
    }
}

#[test]
fn contract_rejects_invalid_mappings_and_publication_conditions() {
    let contract = crate::changes::parse_and_check(CONTRACT).unwrap();
    for (path, value, message) in [
        ("/skills", json!(true), "must be a map"),
        ("/skills/name", json!("summary"), "must have `unique: true`"),
        ("/skills/description", json!("status"), "must name a stored text field"),
        ("/skills/body", json!("missing"), "must name a stored text field"),
        ("/skills/when", json!(true), "must be an expression in quotes"),
        ("/skills/when", json!("status =="), "does not parse"),
        ("/skills/when", json!("missing == 'PUBLISHED'"), "not a field of Playbook"),
        ("/skills/when", json!("unknown(status)"), "unknown function"),
    ] {
        let mut bad = contract.clone();
        *bad["entities"]["Playbook"].pointer_mut(path).unwrap() = value;
        let errors = crate::check_contract(&bad);
        assert!(errors.iter().any(|e| e.contains(message)), "{errors:?}");
    }
    let mut bad = contract;
    bad["entities"]["Second"] = bad["entities"]["Playbook"].clone();
    assert!(crate::check_contract(&bad).iter().any(|e| e.contains("only one entity")));
}

#[test]
fn name_and_file_limits_and_yaml_scalar_types() {
    for bad in ["", "-start", "end-", "two--hyphens", "has space", "Ü", "dir/name", "INVALID"] {
        assert!(!valid_name(bad), "{bad}");
    }
    assert!(valid_name(&"x".repeat(64)));
    assert!(!valid_name(&"x".repeat(65)));
    let frontmatter = Frontmatter { name: "0123", description: "true" };
    let header = markdown(&frontmatter, "").unwrap();
    let yaml = header.strip_prefix("---\n").unwrap().split_once("\n---\n\n").unwrap().0;
    assert_eq!(serde_yaml::from_str::<Value>(yaml).unwrap(), json!({"name": "0123", "description": "true"}));
    assert_eq!(markdown(&frontmatter, &"x".repeat(MAX_BYTES - header.len())).unwrap().len(), MAX_BYTES);
    assert!(markdown(&frontmatter, &"x".repeat(MAX_BYTES - header.len() + 1)).is_none());
}

#[test]
fn duplicate_visible_legacy_records_leave_no_ambiguous_uri() {
    let mut app = app();
    let actor = actor("engineer", Scope::Use);
    seed(&app, "duplicate", "everyone", "PUBLISHED", "EVERYONE", DESCRIPTION, BODY);
    assert_eq!(rpc(&mut app, &actor, "skills/list", json!({}))["result"]["skills"], json!([]));
    refused(&mut app, &actor, "skill://everyone/SKILL.md");
    refused(&mut app, &actor, "skill://everyone/extra.md");
}

#[test]
fn publication_uses_access_where_bindings_even_for_admins() {
    let mut app = app();
    let admin = actor("admin", Scope::Owner);
    let skills = &mut app.contract["entities"]["Playbook"]["skills"];
    skills["when"] = json!("status == 'PUBLISHED' && user.via == 'mcp' && 'admin' in user.roles");
    assert!(crate::check_contract(&app.contract).is_empty());
    let uri = "skill://everyone/SKILL.md";
    assert_eq!(rpc(&mut app, &admin, "skills/get", json!({"uri": uri}))["result"]["skill"]["uri"], uri);
    refused(&mut app, &actor("engineer", Scope::Use), uri);
    app.contract["entities"]["Playbook"]["skills"].as_object_mut().unwrap().remove("when");
    let draft_uri = "skill://draft/SKILL.md";
    assert_eq!(rpc(&mut app, &admin, "skills/get", json!({"uri": draft_uri}))["result"]["skill"]["uri"], draft_uri);
    refused(&mut app, &actor("engineer", Scope::Use), draft_uri);
}
