use super::*;
const BAD: &str = include_str!("accepted-mistakes.yaml");
#[test]
fn fixture() {
    let c = crate::changes::parse_and_check(BAD).unwrap();
    let f = check(&c);
    assert_eq!(f.len(), 11, "{f:#?}");
    for (suffix, fix) in [
        ("fields.name", "required"),
        ("fields.name", "unique"),
        ("first_day.rollup", "earliest"),
        ("last_day.rollup", "latest"),
        ("is_ok.expr", "Approved"),
        ("silly.expr", "number"),
        ("quote_day.expr", "D MMM YYYY"),
        ("approve.guard", "in user.roles"),
        ("update.set.cost", "Rule.step"),
        ("do.update", "run_as"),
        ("do.update", "Session.cost"),
    ] {
        assert!(
            f.iter()
                .any(|item| item.at.ends_with(suffix) && item.message.contains(fix)),
            "{suffix} {fix}: {f:#?}"
        );
    }
    assert_eq!(validate(BAD).unwrap_err().len(), 11);
    assert!(f
        .iter()
        .all(|item| !item.key.is_empty() && item.message.starts_with(&item.at)));
    assert!(
        validate(&corrected()).is_ok(),
        "{:?}",
        validate(&corrected())
    );
}
#[test]
fn templates() {
    let mut errors = vec![];
    for id in crate::template_ids() {
        let c = crate::changes::parse_and_check(&crate::template_text(&id).unwrap()).unwrap();
        for f in check(&c) {
            errors.push(format!("{id}: {}", f.message));
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn docs_view_contracts() {
    for doc in [
        include_str!("../../../../docs/spec.md"),
        include_str!("../../../../docs/plans/view-layouts.md"),
        include_str!("../../../../skills/basewright/SKILL.md"),
    ] {
        let example = doc
            .split("```yaml\n")
            .filter_map(|block| block.split_once("```"))
            .map(|(yaml, _)| yaml)
            .find(|yaml| yaml.contains("layout: dashboard") && yaml.contains("entities:"))
            .unwrap();
        validate(example).unwrap();
    }
}

#[test]
fn repository_contracts() {
    corpus(false)
}
#[test]
fn documented_settings_are_allowed() {
    corpus(true)
}
// Classify a fenced sample once. Deeper names are always data until a
// schema reader explicitly crosses into another fixed options map.
fn settings_sample(mut sample: Value) -> Option<Value> {
    if !sample.is_object() {
        return None;
    }
    let has = |level| {
        settings::allowed(level)
            .1
            .split_whitespace()
            .any(|k| sample.get(k).is_some())
    };
    if has("contract") && sample.get("entity").is_none() {
        return Some(sample);
    }
    // A commands section is a command-schema example, with its own fields.
    if sample.get("commands").is_some() {
        return None;
    }
    if sample.get("run_as").is_some() && sample.get("do").is_some() {
        return Some(serde_json::json!({"automations":{"sample":sample}}));
    }
    let fragment = sample.get("fields").is_some_and(Value::is_object)
        || [
            "computed",
            "send",
            "source",
            "lifecycle",
            "documents",
            "access",
            "invariants",
            "create_from",
            "related",
            "calendar_push",
            "merge",
            "skills",
        ]
        .iter()
        .any(|k| sample.get(k).is_some());
    if fragment && (sample.get("entity").is_none() || sample["fields"].is_object()) {
        sample.as_object_mut()?.remove("entity");
        return Some(serde_json::json!({"entities":{"Sample":sample}}));
    }
    if sample.get("type").is_some()
        && [
            "required",
            "numbering",
            "fill_from",
            "filter_by",
            "part_of",
            "searchable",
            "input",
            "read",
            "write",
        ]
        .iter()
        .any(|k| sample.get(k).is_some())
    {
        return Some(serde_json::json!({"entities":{"Sample":{"fields":{"value":sample}}}}));
    }
    if sample.get("transitions").is_some() && sample.get("field").is_some() {
        return Some(serde_json::json!({"entities":{"Sample":{"lifecycle":sample}}}));
    }
    if sample.get("from").is_some() && sample.get("to").is_some() && sample.get("name").is_some() {
        return Some(
            serde_json::json!({"entities":{"Sample":{"lifecycle":{"transitions":[sample]}}}}),
        );
    }
    if sample.get("op").is_some() && sample.get("via").is_some() {
        return Some(
            serde_json::json!({"entities":{"Sample":{"computed":{"value":{"rollup":sample}}}}}),
        );
    }
    if sample.get("rollup").is_some()
        || sample.get("expr").is_some() && sample.get("type").is_some()
    {
        return Some(serde_json::json!({"entities":{"Sample":{"computed":{"value":sample}}}}));
    }
    None
}

fn corpus(settings_only: bool) {
    fn walk(
        settings_only: bool,
        dir: &std::path::Path,
        problems: &mut std::collections::BTreeSet<String>,
    ) {
        let paths = if dir.is_file() {
            vec![dir.to_owned()]
        } else {
            std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect()
        };
        for path in paths {
            if path.is_symlink() {
                continue;
            }
            if matches!(
                path.file_name().and_then(|n| n.to_str()),
                Some("migrate.md" | "basewright-port")
            ) {
                continue;
            }
            if path.is_dir() {
                walk(settings_only, &path, problems);
                continue;
            }
            let Some(ext) = path.extension().and_then(|x| x.to_str()) else {
                continue;
            };
            if !matches!(ext, "rs" | "md" | "yaml" | "yml") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let mut samples = vec![];
            match ext {
                "rs" => {
                    for chunk in text.split("r#\"").skip(1) {
                        if let Some((body, _)) = chunk.split_once("\"#") {
                            samples.push(body)
                        }
                    }
                }
                "md" => {
                    let mut chunks = text.split("```");
                    while let (Some(before), Some(chunk)) = (chunks.next(), chunks.next()) {
                        if before.lines().last() == Some("<!-- planned: not built yet -->") {
                            continue;
                        }
                        if let Some((language, body)) = chunk.split_once('\n') {
                            if matches!(language.trim(), "yaml" | "yml") {
                                samples.push(body)
                            }
                        }
                    }
                }
                _ => samples.push(&text),
            }
            for yaml in samples {
                if yaml == BAD {
                    assert_eq!(check(&serde_yaml::from_str(BAD).unwrap()).len(), 11);
                    continue;
                }
                if !settings_only && !yaml.contains("entities:") {
                    continue;
                }
                let Ok(mut v) = serde_yaml::from_str::<Value>(yaml) else {
                    continue;
                };
                if settings_only {
                    if ext == "rs"
                        && v.get("entities").is_some()
                        && crate::changes::parse_and_check(yaml).is_err()
                    {
                        continue;
                    }
                    let Some(fragment) = settings_sample(v) else {
                        continue;
                    };
                    v = fragment;
                    for f in check(&v)
                        .into_iter()
                        .filter(|f| f.key.contains(":setting:"))
                    {
                        problems.insert(format!("{}: {}", path.display(), f.message));
                    }
                    continue;
                }
                // Invalid samples in refusal tests deliberately violate structural rules.
                if !v["entities"].is_object() || crate::changes::parse_and_check(yaml).is_err() {
                    continue;
                }
                for f in check(&v) {
                    problems.insert(format!("{}: {}", path.display(), f.message));
                }
            }
        }
    }
    let mut problems = std::collections::BTreeSet::new();
    for dir in [
        "README.md",
        "docs",
        "crates",
        "examples",
        "templates",
        "skills",
        "scripts",
        "ui/fixtures",
    ] {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(dir);
        if dir.exists() {
            walk(settings_only, &dir, &mut problems)
        }
    }
    assert!(
        problems.is_empty(),
        "{}",
        problems.into_iter().collect::<Vec<_>>().join("\n")
    );
}

fn corrected() -> String {
    include_str!("corrected.yaml").to_owned()
}
#[test]
fn live_comparison() {
    use crate::{
        changes,
        db::{test_sqlite::Sqlite, Db},
    };
    let db = Db::new(Box::new(Sqlite(
        rusqlite::Connection::open_in_memory().unwrap(),
    )));
    changes::ensure(&db).unwrap();
    let live = crate::changes::parse_and_check(BAD).unwrap();
    crate::ensure_tables(&db, &live).unwrap();
    changes::sync_from_disk(&db, BAD).unwrap();
    let renamed = BAD.replace("title: Probe", "title: Revised");
    let report = changes::validate(&db, &live, &renamed, true).unwrap();
    assert_eq!(report["already_true"].as_array().unwrap().len(), 11);
    let worse = renamed.replace("name * 2", "note * 2");
    for error in [
        changes::validate(&db, &live, &worse, true).unwrap_err(),
        changes::propose(&db, &live, &worse, "Title", "admin", "ui").unwrap_err(),
    ] {
        assert_eq!((error.0, error.1), (422, "invalid_contract"));
        assert!(error.2.contains("silly"));
    }
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("bw-strict-{}.yaml", crate::new_id()));
    let path = file.to_str().unwrap();
    let old = changes::propose(&db, &live, &renamed, "Title", "admin", "ui").unwrap();
    db.execute(
        "UPDATE _changes SET yaml = ?1 WHERE id = ?2",
        crate::params![worse, strv(&old["id"])],
    )
    .unwrap();
    let err = changes::approve(&db, path, strv(&old["id"]), "admin").unwrap_err();
    assert_eq!(err.0, 422, "{err:?}");
    assert!(err.2.contains("silly"));
    // The rebase worker uses the same refusal as validation and records
    // its explanation on the stale change.
    crate::cases::set_scratch(|| {
        Ok(Db::new(Box::new(Sqlite(
            rusqlite::Connection::open_in_memory().map_err(|e| e.to_string())?,
        ))))
    });
    let bumped = BAD.replace("title: Staff", "title: Team");
    changes::sync_from_disk(&db, &bumped).unwrap();
    let id = strv(&old["id"]);
    crate::users::ensure(&db).unwrap();
    crate::auth::ensure(&db).unwrap();
    let prepared = changes::prepare_rebase(&db, id).unwrap().unwrap();
    assert!(changes::commit_rebase(&db, prepared).unwrap());
    let stale = changes::get(&db, id).unwrap();
    assert_eq!(stale["status"], "stale", "{stale}");
    assert!(strv(&stale["note"]).contains("silly"), "{stale}");
    let live = changes::parse_and_check(&bumped).unwrap();
    let fixed = changes::propose(&db, &live, &corrected(), "Fix", "admin", "ui").unwrap();
    let legacy = bumped.replace("type: money", "type: obsolete");
    assert!(changes::parse_and_check(&legacy).is_err());
    db.execute(
        "UPDATE _contract_versions SET yaml=?1 WHERE version=2",
        crate::params![legacy],
    )
    .unwrap();
    changes::approve(&db, path, strv(&fixed["id"]), "admin").unwrap();
    db.execute(
        "UPDATE _changes SET yaml = 'entities: [' WHERE id = ?1",
        crate::params![strv(&fixed["id"])],
    )
    .unwrap();
    assert_eq!(
        changes::approve(&db, path, strv(&fixed["id"]), "admin")
            .unwrap_err()
            .1,
        "not_pending"
    );
    changes::rollback(&db, path, 1, "admin").unwrap();
    assert_eq!(changes::current_yaml(&db).unwrap(), BAD);
    std::fs::remove_file(file).unwrap();
}

#[test]
fn expression_boundaries() {
    let mut c = crate::changes::parse_and_check(&corrected()).unwrap();
    let d = &mut c["entities"]["Booking"];
    d["fields"]["links"] = serde_json::json!({"type":"refs","entity":"Session"});
    d["fields"]["hours"] = serde_json::json!({"type":"number"});
    for src in [
        "name == ''",
        "hours == null",
        "name == null",
        "status in ['Approved', 'Closed']",
        "user.roles != null",
        "first_day < today()",
        "starts_with(first_day, '2026')",
        "unknown + 2 > 1",
        "unknown * 3 > 1",
        "if(true,'Approved','Draft') == 'Draft'",
        "min(links.cost) > 0",
        "if(true, null, hours) > 3",
        "name + '2' == name",
        "date(now(), '[D] MMM') != ''",
    ] {
        c["entities"]["Booking"]["computed"]["is_ok"]["expr"] = Value::String(src.into());
        assert!(check(&c).is_empty(), "{src}: {:?}", check(&c));
    }
    for src in [
        "hours == 'oops'",
        "name < 5",
        "lower(hours) == ''",
        "round(1,2,3) == 0",
        "'ghost' in user.roles",
        "status in ['Draft','Aproved']",
        "if(true, status, 'Draft') == 'Closedx'",
        "!hours",
        "date(now(), '[D]') == name",
        "hours && true",
        "count(Rule,step,3) == 1",
        "day == null && 2",
    ] {
        c["entities"]["Booking"]["computed"]["is_ok"]["expr"] = Value::String(src.into());
        assert!(!check(&c).is_empty(), "{src}");
    }
}

#[test]
fn settings_and_states() {
    let mut c = crate::changes::parse_and_check(&corrected()).unwrap();
    c["x-notes"] = serde_json::json!({"free":true});
    c["entities"]["Booking"]["fields"]["name"]["x_notes"] = true.into();
    assert!(check(&c).is_empty());
    let d = &mut c["entities"]["Booking"];
    d["fields"]["name"]["was"] = "old".into();
    d["fields"]["hours"] = serde_json::json!({"type":"number","default":true,"pattern":"[a]"});
    d["lifecycle"]["initial"] = serde_json::json!(["Draft", "Approved"]);
    d["lifecycle"]["states"] = serde_json::json!(["Draft", "Approved", "Closed", "Orphan"]);
    d["lifecycle"]["transitions"][0]["roles"] = serde_json::json!(["nobody"]);
    d["lifecycle"]["transitions"][0]["to"] = "Missing".into();
    d["lifecycle"]["transitions"][0]["guard"] = "name".into();
    d["computed"]["first_day"]["rollup"]["where"] = "booking.name * 2".into();
    d["computed"]["is_ok"]["expr"] = "2".into();
    d["fields"]["status"]["default"] = "Aproved".into();
    let findings = check(&c);
    for clue in [
        "was",
        "pattern",
        "initial",
        "No defined role",
        "Missing",
        "guard",
        "booking.name",
        "is_ok",
        "Aproved",
        "hours.default",
    ] {
        assert!(
            findings.iter().any(|f| f.message.contains(clue)),
            "{clue}: {findings:#?}"
        );
    }
}

#[test]
fn stable_keys() {
    let c = crate::changes::parse_and_check(BAD).unwrap();
    let mut moved = c.clone();
    moved["automations"]["fill_cost"]["do"]
        .as_array_mut()
        .unwrap()
        .insert(0, serde_json::json!({"notify":{"title":"Hi"}}));
    assert!(compare(&c, &moved).0.is_empty());
    let steps = moved["automations"]["fill_cost"]["do"]
        .as_array_mut()
        .unwrap();
    steps.push(steps.last().unwrap().clone());
    assert_eq!(compare(&c, &moved).0.len(), 3);
}

#[test]
fn large_contract() {
    let mut c = base();
    for i in 0..74 {
        let mut d = c["entities"]["Booking"].clone();
        d["computed"]["silly"]["expr"] = format!("len(name) * {i}").into();
        d["fields"]["parent"] = serde_json::json!({"type":"ref","entity":"Booking"});
        for day in ["first_day", "last_day"] {
            d["computed"][day]["rollup"]["via"] = format!("event{i}").into();
        }
        c["entities"]["Session"]["fields"][format!("event{i}")] =
            serde_json::json!({"type":"ref","entity":format!("Event{i}")});
        d["access"][0]["where"] = format!("parent.name != 'item{i}'").into();
        c["entities"][format!("Event{i}")] = d;
        let mut a = c["automations"]["fill_cost"].clone();
        a["if"] = format!("booking.name != 'skip{i}'").into();
        a["do"][0]["update"]["set"]["cost"] = format!("find(Rule, step, '{i}').days").into();
        c["automations"][format!("fill{i}")] = a;
    }
    let yaml = serde_yaml::to_string(&c).unwrap();
    let lines = yaml.lines().count();
    let parsed = serde_yaml::from_str::<Value>(&yaml).unwrap();
    assert!((6400..=6800).contains(&lines), "{lines}");
    let start = std::time::Instant::now();
    assert!(check(&parsed).is_empty());
    let elapsed = start.elapsed();
    eprintln!("linked contracts, {lines} lines: {elapsed:?}");
    if !cfg!(debug_assertions) {
        assert!(elapsed.as_millis() < 100)
    }
}

#[test]
fn validation_preserves_ordinary_errors_and_extensions() {
    let bad = BAD.replace("type: text,", "type: nonsense,");
    let errors = validate(&bad).unwrap_err();
    assert!(errors.iter().any(|s| s.contains("nonsense")), "{errors:?}");
    assert!(errors.iter().any(|s| s.contains("required")), "{errors:?}");
    let mut c = crate::changes::parse_and_check(&corrected()).unwrap();
    let step = &mut c["automations"]["fill_cost"]["do"][0];
    step["x_context"] = true.into();
    step["update"]["x-description"] = "Keep for later".into();
    let yaml = serde_yaml::to_string(&c).unwrap();
    assert!(validate(&yaml).is_ok(), "{:?}", validate(&yaml));
    assert!(validate("entities: [").is_err());
}

#[test]
fn role_and_write_boundaries() {
    let mut c = crate::changes::parse_and_check(&corrected()).unwrap();
    let auto = &mut c["automations"]["fill_cost"];
    auto["let"] = serde_json::json!({"n":"2"});
    auto["if"] = "n".into();
    auto["do"][0]["update"]["set"]["cost"] = "find(Rule, step, n).days".into();
    let found = check(&c);
    assert!(found.iter().any(|f| f.at.ends_with(".if")));
    assert!(found.iter().any(|f| f.message.contains("Rule.step")));
    let mut c = crate::changes::parse_and_check(&corrected()).unwrap();
    c["automations"]["fill_cost"]["do"] =
        serde_json::json!([{"move":"approve","record":"booking"}]);
    c["entities"]["Booking"]["lifecycle"]["transitions"][0]["roles"] = serde_json::json!(["staff"]);
    assert!(check(&c).iter().any(|f| f.at.ends_with(".move")));
    c["roles"]["manager"]["inherits"] = serde_json::json!(["staff"]);
    assert_eq!(check(&c), vec![]);
    c["entities"]["Booking"]["access"][0]["where"] = "status == 'Draft'".into();
    assert_eq!(check(&c), vec![]);
    c["automations"]["fill_cost"]["do"] =
        serde_json::json!([{"create":{"entity":"Booking","data":{"status":"'Aproved'"}}}]);
    assert!(check(&c).iter().any(|f| f.message.contains("Approved")));
}

#[test]
fn cli_collects_findings_before_refusing() {
    let errors = validate(BAD).unwrap_err();
    assert!(errors.iter().all(|m| m.contains(": ")));
    assert_eq!(
        validate(&corrected()).unwrap(),
        crate::changes::parse_and_check(&corrected()).unwrap()
    );
}

fn base() -> Value {
    serde_yaml::from_str(&corrected()).unwrap()
}

#[test]
fn no_gap_in_settings() {
    let mut gaps = vec![];
    for path in [
        "",
        "/app",
        "/roles/bot",
        "/entities/Booking",
        "/entities/Booking/fields/name",
        "/entities/Booking/computed/silly",
        "/entities/Booking/computed/first_day/rollup",
        "/entities/Booking/lifecycle",
        "/entities/Booking/lifecycle/transitions/0",
        "/entities/Booking/access/0",
        "/automations/fill_cost",
        "/automations/fill_cost/when",
        "/automations/fill_cost/do/0",
        "/automations/fill_cost/do/0/update",
    ] {
        let mut c = base();
        c.pointer_mut(path).unwrap()["zzunknown"] = 1.into();
        if !validate(&serde_yaml::to_string(&c).unwrap())
            .err()
            .unwrap_or_default()
            .iter()
            .any(|m| m.contains("zzunknown"))
        {
            gaps.push(path.to_string())
        }
    }
    // Walk fixed maps whose surrounding definitions need specialised
    // resources. Verify that the typo is the only strict setting error.
    for path in [
        "/connectors/mail",
        "/entities/Booking/skills",
        "/entities/Booking/invariants/0",
        "/entities/Booking/fields/name/numbering",
        "/entities/Booking/send",
        "/entities/Booking/send/recipients",
        "/entities/Booking/send/results",
        "/guarantees/0",
        "/entities/Booking/documents/doc/lines",
        "/entities/Booking/documents/doc/page",
        "/entities/Booking/lifecycle/transitions/0/creates/0",
        "/entities/Booking/lifecycle/transitions/0/creates/0/for_each",
        "/entities/Booking/merge/refuse/0",
        "/entities/Booking/merge/collapse/0",
    ] {
        let mut c = base();
        // Fill named parents without overwriting the actual entity or its
        // existing transition.
        let mut dest = &mut c;
        for component in path[1..].split('/') {
            if component == "0" {
                if !dest.is_array() {
                    *dest = serde_json::json!([{}]);
                }
                dest = &mut dest[0];
            } else {
                dest = &mut dest[component];
                if dest.is_null() {
                    *dest = serde_json::json!({});
                }
            }
        }
        assert!(check(&c).is_empty(), "{path}: {:?}", check(&c));
        c.pointer_mut(path).unwrap()["zzunknown"] = 1.into();
        assert!(
            check(&c).iter().any(|f| f.key.ends_with(":zzunknown")),
            "{path}"
        );
        assert!(
            validate(&serde_yaml::to_string(&c).unwrap())
                .unwrap_err()
                .iter()
                .any(|m| m.contains("zzunknown")),
            "{path}"
        );
    }
    // Exercise the engine-owned maps with the same extension-free unknown
    // key. Named fields and free payloads are intentionally absent.
    for (path, action) in [
        (
            "/create",
            serde_json::json!({"create":{"entity":"Booking","data":{"name":"'New'"}}}),
        ),
        (
            "/notify",
            serde_json::json!({"notify":{"to":"staff","title":"New"}}),
        ),
        (
            "/webhook",
            serde_json::json!({"webhook":{"to":"hook","fields":["name"]}}),
        ),
        (
            "/for_each",
            serde_json::json!({"for_each":{"entity":"Session","via":"booking","do":[{"update":{"set":{"cost":"1"}}}]}}),
        ),
    ] {
        let mut c = base();
        c["webhooks"] = serde_json::json!({"hook":{"url":"https://example.test"}});
        let auto = &mut c["automations"]["fill_cost"];
        auto["when"]["entity"] = "Booking".into();
        auto["do"] = serde_json::json!([action]);
        let clean = serde_yaml::to_string(&c).unwrap();
        assert!(validate(&clean).is_ok(), "{path}: {:?}", validate(&clean));
        c["automations"]["fill_cost"]["do"][0]
            .pointer_mut(path)
            .unwrap()["zzunknown"] = 1.into();
        if validate(&serde_yaml::to_string(&c).unwrap()).is_ok() {
            gaps.push(path.to_string())
        }
    }
    // Use structurally valid definitions for parser-owned options. Pick
    // one example per map, even where the declaration is optional.
    let mut tested = std::collections::BTreeSet::new();
    for id in crate::template_ids() {
        let yaml = crate::template_text(&id).unwrap();
        let c = crate::changes::parse_and_check(&yaml).unwrap();
        let mut probe = |level: &str, path: String, v: &Value| {
            if !v.is_object() || !tested.insert(level.to_owned()) {
                return;
            }
            let mut changed = c.clone();
            changed.pointer_mut(&path).unwrap()["zzunknown"] = 1.into();
            if validate(&serde_yaml::to_string(&changed).unwrap()).is_ok() {
                gaps.push(path.to_string())
            }
        };
        for key in [
            "views",
            "exports",
            "forms",
            "assets",
            "menu_groups",
            "webhooks",
        ] {
            for (id, v) in map(&c[key]) {
                let path = format!("/{key}/{id}");
                probe(key, path.clone(), v);
                for child in ["calendar", "schedule"] {
                    probe(child, format!("{path}/{child}"), &v[child]);
                }
            }
        }
        for (name, d) in map(&c["entities"]) {
            let path = format!("/entities/{name}");
            for key in [
                "card",
                "menu",
                "merge",
                "order",
                "preview",
                "calendar_push",
                "source",
            ] {
                probe(key, format!("{path}/{key}"), &d[key]);
            }
            for key in ["sections", "no_overlap"] {
                probe(key, format!("{path}/{key}/0"), &d[key][0]);
            }
            for key in ["create_from", "related", "documents"] {
                for (k, val) in map(&d[key]) {
                    probe(key, format!("{path}/{key}/{k}"), val);
                    for part in ["line", "layout_from"] {
                        probe(part, format!("{path}/{key}/{k}/{part}"), &val[part]);
                    }
                }
            }
            for (i, t) in list(&d["lifecycle"]["transitions"]).enumerate() {
                probe(
                    "approval",
                    format!("{path}/lifecycle/transitions/{i}/approval"),
                    &t["approval"],
                );
            }
        }
    }
    assert!(gaps.is_empty(), "{gaps:?}");
}

#[test]
fn settings_readers() {
    let mut c = base();
    for id in ["order", "page", "code"] {
        c["entities"]["Booking"]["fields"][id] = serde_json::json!({"type":"text"});
    }
    let d = &mut c["entities"]["Booking"];
    d["source"] = serde_json::json!({"known":{}});
    d["send"] = serde_json::json!({"cc_fields":[],"to_fields":[]});
    d["documents"] =
        serde_json::json!({"receipt":{"page":{"header":"Header","orientation":"portrait"}}});
    d["computed"]["first_day"]["rollup"]["store"] = true.into();
    d["lifecycle"]["transitions"][0]["name"] = "approve".into();
    c["exports"] = serde_json::json!({"report":{"schedule":"daily","header":true}});
    c["webhooks"] = serde_json::json!({"hook":{"url":"https://example.test"}});
    c["guarantees"] = serde_json::json!([{"only":{}}]);
    assert_eq!(check(&c), vec![]);
    c["app"]["id"] = "example".into();
    assert!(check(&c)
        .iter()
        .any(|f| f.message.contains("`id` is not a setting of the app")));
    c["app"].as_object_mut().unwrap().remove("id");
    let unsupported = "join as by map path trim column missing unmapped template immutable retain deprecated_alias";
    for k in unsupported.split_whitespace() {
        c["entities"]["Booking"]["fields"]["name"][k] = true.into();
        assert!(
            check(&c)
                .iter()
                .any(|f| f.message.contains(&format!("`{k}`"))),
            "{k}"
        );
    }
}

#[test]
fn lookup_lists() {
    let mut c = base();
    for (val, n) in [
        ("['a','b']", 0),
        ("addresses(booking.name)", 0),
        ("[2,3]", 1),
        ("true", 1),
    ] {
        c["automations"]["fill_cost"]["do"][0]["update"]["set"]["cost"] =
            format!("find(Rule, step, {val}).days").into();
        assert_eq!(check(&c).len(), n, "{val}: {:?}", check(&c));
    }
    c["automations"]["fill_cost"]["do"][0]["update"]["set"]["cost"] =
        "count(Booking, status, ['Draft','Aproved'])".into();
    assert!(check(&c).iter().any(|f| f.message.contains("Approved")));
    for (matches, issues) in [("[1,2]", 0), ("['bad']", 1), ("[true]", 1)] {
        c["automations"]["fill_cost"]["do"][0]["update"]["set"]["cost"] =
            format!("count(Rule, days, {matches})").into();
        assert_eq!(check(&c).len(), issues, "{matches}: {:?}", check(&c));
    }
}

#[test]
fn local_bindings() {
    let mut c = base();
    c["automations"]["fill_cost"] = serde_json::json!({
        "run_as":"manager","when":{"entity":"Booking","created":true},
        "let":{"cost":"'bad'","days":"'bad'"},
        "do":[
            {"for_each":{
                "entity":"Session","via":"booking","where":"cost > 0",
                "do":[{"update":{"set":{"cost":"cost * 2"}}}]
            }},
            {"update":{"set":{"note":"first(Rule, step, '2', days, 'days > 0').step"}}},
            {"update":{"set":{"name":"cost"}}}
        ]
    });
    assert_eq!(check(&c), vec![]);
    // The outer let is available again after both temporary bindings.
    c["automations"]["fill_cost"]["do"][2]["update"]["set"]["name"] = "cost * 2".into();
    assert_eq!(check(&c).len(), 1);
}

#[test]
fn display_and_moves() {
    let mut c = base();
    let d = &mut c["entities"]["Booking"];
    d["computed"]["silly"]["type"] = "text".into();
    d["computed"]["is_ok"]["type"] = "text".into();
    d["lifecycle"]["transitions"].as_array_mut().unwrap().pop();
    assert_eq!(check(&c), vec![]);
    // A stored text destination still rejects a numeric result.
    c["entities"]["Booking"]["fields"]["note"]["default"] = 2.into();
    assert_eq!(check(&c).len(), 1);
    c["entities"]["Booking"]["fields"]["note"]
        .as_object_mut()
        .unwrap()
        .remove("default");
    c["entities"]["Booking"]["lifecycle"]["transitions"][0]["from"] = "Draft".into();
    assert!(check(&c)
        .iter()
        .any(|f| f.message.contains("from: [Draft]")));
    let mut c = base();
    c["entities"]["Booking"]["access"][0]["allow"] = serde_json::json!(["read"]);
    c["automations"]["fill_cost"]["do"] =
        serde_json::json!([{"move":"approve","record":"booking"}]);
    assert!(check(&c).iter().any(|f| f.message.contains("update")));
}

#[test]
fn partial_fixes() {
    fn repair(old: &Value, new: &Value) {
        let (added, kept) = compare(old, new);
        assert!(
            added.is_empty() && kept.len() == 1 && check(old).len() == 2,
            "{:?} {added:?} {kept:?}",
            check(old)
        );
    }
    let mut c = base();
    c["entities"]["Session"]["fields"]["day"]["write"] = serde_json::json!(["manager"]);
    c["automations"]["fill_cost"]["run_as"] = "staff".into();
    c["automations"]["fill_cost"]["do"][0]["update"]["set"]["day"] = "today()".into();
    let mut fixed = c.clone();
    fixed["entities"]["Session"]["fields"]["day"]["write"] = serde_json::json!(["staff"]);
    repair(&c, &fixed);
    let mut c = base();
    c["entities"]["Booking"]["computed"]["first_day"]["rollup"] = serde_json::json!({"op":"min","entity":"Session","via":"booking","field":"day","wher":true});
    let mut fixed = c.clone();
    fixed["entities"]["Booking"]["computed"]["first_day"]["rollup"]
        .as_object_mut()
        .unwrap()
        .remove("wher");
    repair(&c, &fixed);
    let mut c = base();
    let guard = "/entities/Booking/lifecycle/transitions/0/guard";
    *c.pointer_mut(guard).unwrap() = "name * 2 > 0 && status == 'Aproved'".into();
    let mut fixed = c.clone();
    *fixed.pointer_mut(guard).unwrap() = "len(name) > 0 && status == 'Aproved'".into();
    repair(&c, &fixed);
    *fixed.pointer_mut(guard).unwrap() = "name * 2 > 0 && status == 'Approved'".into();
    repair(&c, &fixed);
    *fixed.pointer_mut(guard).unwrap() = "note * 2 > 0 && status == 'Approved'".into();
    assert_eq!(compare(&c, &fixed).0.len(), 1);
    for (group, expr) in [("invariants", "expr"), ("access", "where")] {
        let mut c = base();
        c["entities"]["Booking"][group] =
            serde_json::json!([{(expr):"name * 2 > 0 && status == 'Aproved'"}]);
        let mut fixed = c.clone();
        fixed["entities"]["Booking"][group][0][expr] =
            "len(name) > 0 && status == 'Aproved'".into();
        repair(&c, &fixed);
    }
}

#[test]
fn list_roles_and_hints() {
    let mut c = base();
    c["entities"]["Booking"]["lifecycle"]["transitions"][0]["guard"] =
        "user.roles in ['manager', 'ghost']".into();
    let f = check(&c);
    assert!(
        f.iter().any(|x| x
            .message
            .contains("'manager' in user.roles || 'ghost' in user.roles")
            && x.message.contains("roles:")),
        "{f:?}"
    );
    assert!(f.iter().any(|x| x.message.contains("undefined")));
    let mut valid = c.clone();
    valid["entities"]["Booking"]["lifecycle"]["transitions"][0]["guard"] =
        "'manager' in user.roles || 'staff' in user.roles".into();
    assert!(check(&valid).is_empty());
    c["entities"]["Booking"]["computed"]["is_ok"]["expr"] = "user.roles == 'manager'".into();
    assert!(check(&c)
        .iter()
        .any(|x| x.at.ends_with("is_ok.expr") && !x.message.contains("move")));
}

fn action_errors(action: Value) -> Vec<String> {
    let mut c = base();
    c["automations"]["fill_cost"]["do"][0] = action;
    crate::automations::check(&c)
}

#[test]
fn unknown_action_key_alone() {
    let errors = action_errors(serde_json::json!({"delete": true}));
    assert!(errors.iter().any(|e| e.ends_with("`delete` is not part of an action; each action is exactly one of update, move, create, notify, for_each or webhook")), "{errors:?}");
}

#[test]
fn unknown_action_key_beside_valid_kind() {
    for (action, hint) in [
        (
            serde_json::json!({"update": {}, "foo": 1}),
            "beside `update`: `if`)",
        ),
        (
            serde_json::json!({"move": "approve", "foo": 1}),
            "beside `move`: `record` and `if`)",
        ),
    ] {
        let errors = action_errors(action);
        assert!(
            errors
                .iter()
                .any(|e| e.contains("`foo` is not part of an action") && e.ends_with(hint)),
            "{errors:?}"
        );
    }
}

#[test]
fn two_action_kinds_keep_original_message() {
    let errors = action_errors(serde_json::json!({"update": {}, "create": {}}));
    assert!(errors.iter().any(|e| e == "automations.fill_cost.do[0]: each action is exactly one of update, move, create, notify, for_each or webhook"), "{errors:?}");
}

#[test]
fn action_annotations() {
    let mut c = base();
    c["webhooks"] = serde_json::json!({"hook":{"url":"https://example.test"}});
    c["automations"]["fill_cost"] = serde_json::json!({
        "x-note":1,"run_as":"manager","when":{"entity":"Booking","created":true,"x-note":1},"do":[
        {"x-note":1,"notify":{"x-note":1,"to":"staff","title":"Hello"}},
        {"x-note":1,"webhook":{"x-note":1,"to":"hook","fields":["name"]}},
        {"x-note":1,"for_each":{"x-note":1,"entity":"Session","via":"booking","do":[{"x-note":1,"update":{"x-note":1,"set":{"cost":"2"}}}]}}
    ]});
    let yaml = serde_yaml::to_string(&c).unwrap();
    let contract = validate(&yaml).unwrap();
    use crate::db::{test_sqlite::Sqlite, Db};
    let db = Db::new(Box::new(Sqlite(
        rusqlite::Connection::open_in_memory().unwrap(),
    )));
    crate::ensure_tables(&db, &contract).unwrap();
    for (entity, id, data) in [
        (
            "Booking",
            "one",
            serde_json::json!({"name":"Sample","status":"Draft"}),
        ),
        (
            "Session",
            "child",
            serde_json::json!({"booking":"one","cost":1}),
        ),
    ] {
        db.execute(
            &format!(
                "INSERT INTO {entity} (id,version,created_at,updated_at,data)
                VALUES (?1,1,'2026-01-01','2026-01-01',?2)"
            ),
            crate::params![id, data.to_string()],
        )
        .unwrap();
    }
    let mut app = crate::App {
        db,
        contract,
        contract_path: String::new(),
        throttle: Default::default(),
        files: None,
    };
    let result = crate::automations::run::try_run(&mut app, "fill_cost", "one", None).unwrap();
    assert_eq!(result["status"], "done", "{result}");
    assert!(
        result["linked_records"].to_string().contains("done"),
        "{result}"
    );
}

#[test]
fn any_shape_is_safe() {
    fn visit(c: &Value, v: &Value, path: &str) {
        for shape in serde_json::json!([null, 1, "text", [], {}, [[]]])
            .as_array()
            .unwrap()
        {
            let mut sample = c.clone();
            *sample.pointer_mut(path).unwrap() = shape.clone();
            check(&sample);
            compare(&sample, c);
            let _ = validate(&serde_yaml::to_string(&sample).unwrap());
        }
        for (k, x) in map(v) {
            visit(c, x, &format!("{path}/{k}"))
        }
        if let Some(x) = v.get(0) {
            visit(c, x, &format!("{path}/0"))
        }
    }
    let mut c = base();
    c["automations"]["fill_cost"]["do"][0]["for_each"] =
        serde_json::json!({"entity":"Session","do":[]});
    visit(&c, &c, "");
    for s in [
        "!".repeat(3000) + "true",
        "1+".repeat(1600) + "1",
        "old.".repeat(850) + "cost",
    ] {
        c["entities"]["Booking"]["computed"]["silly"]["expr"] = s.into();
        check(&c);
    }
    for name in basewright_expr::FUNCTIONS
        .iter()
        .chain(basewright_expr::LOOKUPS.iter())
    {
        for args in ["", "1,2,3,4,5,6,7,8"] {
            c["entities"]["Booking"]["computed"]["silly"]["expr"] =
                format!("{name}({args})").into();
            check(&c);
            let _ = validate(&serde_yaml::to_string(&c).unwrap());
        }
    }
}

#[test]
fn legacy_marker_and_move_description() {
    let mut c = base();
    c.as_object_mut().unwrap().remove("basewright");
    c["keelson"] = 1.into();
    c["entities"]["Booking"]["lifecycle"]["transitions"][0]["description"] =
        "Review before moving".into();
    assert_eq!(check(&c), vec![]);
    c["entities"]["Booking"]["skills"] = serde_json::json!({"extra_note":true});
    let findings = check(&c);
    assert_eq!(findings.len(), 1);
    assert!(findings[0].message.contains("of `skills`"));
    c["entities"]["Booking"]
        .as_object_mut()
        .unwrap()
        .remove("skills");
    c["keelsn"] = 1.into();
    let findings = check(&c);
    assert_eq!(findings.len(), 1);
    assert!(findings[0].message.contains("of the contract"));
    assert!(!findings[0].message.contains("keelson"));
}

#[test]
fn comma_in_flow_text() {
    for (yaml, key, hint) in [
        (
            "{type: date, label: Delivery date (first, final)}",
            "final)",
            "cut at a comma",
        ),
        (
            "{type: text, title: Sales rep, wide}",
            "wide",
            "cut at a comma",
        ),
        (
            "{type: text, label: Dates (first, second group)}",
            "second group)",
            "cut at a comma",
        ),
        (
            "{type: text, requierd: null}",
            "requierd",
            "Did you mean `required`?",
        ),
        ("{type: text, extra_note: keep}", "extra_note", "`x-`"),
    ] {
        let mut c = base();
        c["entities"]["Booking"]["fields"]["extra"] = serde_yaml::from_str(yaml).unwrap();
        let findings = check(&c);
        assert_eq!(findings.len(), 1, "{yaml}: {findings:?}");
        let message = &findings[0].message;
        assert!(
            message.contains(&format!("`{key}` is not a setting of a field")),
            "{message}"
        );
        assert!(message.contains(hint), "{message}");
        if hint == "cut at a comma" {
            assert!(message.contains(r#"label: "Delivery date (first, final)""#));
            assert!(!message.contains("x-"));
        }
    }
}

#[test]
fn numeric_calls_and_multiple_files() {
    let mut c = base();
    let d = &mut c["entities"]["Booking"];
    d["fields"]["photos"] = serde_json::json!({"type":"file","multiple":true});
    d["fields"]["due"] = serde_json::json!({"type":"date"});
    d["fields"]["by"] = serde_json::json!({"type":"date"});
    d["fields"]["n"] = serde_json::json!({"type":"number"});
    d["fields"]["title"] = serde_json::json!({"type":"text"});
    for (ty, expr) in [
        ("number", "max(n, 1)"),
        ("number", "len(photos)"),
        ("bool", "photos == null"),
        ("bool", "contains(photos, name)"),
    ] {
        c["entities"]["Booking"]["computed"]["probe"] = serde_json::json!({"type":ty,"expr":expr});
        assert_eq!(check(&c), vec![], "{expr}");
    }
    for (expr, hint) in [
        ("max(due, by)", "if(due > by, due, by)"),
        ("min(due, by)", "if(due < by, due, by)"),
        ("max(due, by, due)", "two dates at a time"),
        ("min([due, by])", "two dates at a time"),
        ("max(title, 1)", "`title` is text"),
        ("round(title)", "`title` is text"),
        ("abs(title)", "`title` is text"),
        ("round_ratio(title, 1, 2, 'up')", "`title` is text"),
    ] {
        c["entities"]["Booking"]["computed"]["probe"] =
            serde_json::json!({"type":"date","expr":expr});
        let findings = check(&c);
        assert_eq!(findings.len(), 1, "{expr}: {findings:?}");
        let message = &findings[0].message;
        assert!(message.contains(hint), "{message}");
        if expr.contains("due") {
            assert!(message.contains("only on numbers"), "{message}");
            assert_eq!(
                message.contains("if("),
                expr == "max(due, by)" || expr == "min(due, by)"
            );
        }
    }
}

#[test]
fn setting_owners() {
    for (level, owner) in [
        ("contract", "the contract"),
        ("external", "`external`"),
        ("identity", "an external identity"),
        ("app", "the app"),
        ("role", "a role"),
        ("entity", "an entity"),
        ("field", "a field"),
        ("computed field", "a computed field"),
        ("rollup", "a rollup"),
        ("invariant", "an invariant"),
        ("lifecycle", "a lifecycle"),
        ("transition", "a transition"),
        ("access rule", "an access rule"),
        ("numbering", "`numbering`"),
        ("creation", "`creates`"),
        ("creation loop", "`for_each` of `creates`"),
        ("connector", "a connector"),
        ("skills", "`skills`"),
        ("guarantee", "a guarantee"),
        ("merge refusal", "`merge.refuse`"),
        ("merge collapse", "`merge.collapse`"),
        ("sender", "`send`"),
        ("recipients", "`recipients`"),
        ("results", "`results`"),
        ("document lines", "`lines` of a document"),
        ("page", "`page` of a document"),
    ] {
        assert_eq!(settings::allowed(level).0, owner, "{level}");
    }
}

#[test]
fn option_and_setting_hints() {
    let mut c = base();
    c["entities"]["Booking"]["fields"]["progress"] = serde_json::json!({
        "type": "enum", "values": ["Open", "Done"], "default": "Cancelled", "extra_note": true
    });
    let findings = check(&c);
    assert_eq!(findings.len(), 2, "{findings:?}");
    let option = findings.iter().find(|f| f.at.ends_with(".default")).unwrap();
    assert!(option.message.ends_with("Choose one of the available options."));
    assert!(!option.message.contains("x-"));
    assert!(findings.iter().any(|f| f.message.contains("`extra_note`") && f.message.contains("`x-`")));
}

#[test]
fn mixed_invariant_results() {
    let mut c = base();
    let booking = &mut c["entities"]["Booking"];
    booking["fields"]["title"] = serde_json::json!({"type": "text"});
    booking["fields"]["cost"] = serde_json::json!({"type": "money"});
    booking["invariants"] = serde_json::json!([
        {"id": "leak", "expr": "coalesce(title, cost)"},
        {"id": "leak_cost", "expr": "coalesce(cost, title)"}
    ]);
    assert_eq!(check(&c), vec![]);
    c["entities"]["Booking"]["invariants"][0]["expr"] = "[title, cost]".into();
    let findings = check(&c);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(findings[0].at.contains("invariants.leak"));
}

#[test]
fn file_assignments_in_creates() {
    let mut c = base();
    let fields = serde_json::json!({
        "quote": {"type": "file"}, "photos": {"type": "file", "multiple": true}
    });
    c["entities"]["Doc"] = serde_json::json!({"fields": fields});
    let booking = &mut c["entities"]["Booking"];
    for (name, field) in map(&fields) {
        booking["fields"][name] = field.clone();
    }
    let path = "/entities/Booking/lifecycle/transitions/0/creates";
    c["entities"]["Booking"]["lifecycle"]["transitions"][0]["creates"] = serde_json::json!([
        {"entity": "Doc", "data": {"quote": "quote", "photos": "photos"}},
        {"entity": "Doc", "data": {"quote": "photos", "photos": "quote"}}
    ]);
    assert_eq!(check(&c), vec![]);
    c.pointer_mut(path).unwrap()[0]["data"]["quote"] = "name".into();
    let findings = check(&c);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(findings[0].at.ends_with("creates.Doc.data.quote"));
    c.pointer_mut(path).unwrap()[0]["data"]["quote"] = "quote".into();
    c["entities"]["Booking"]["computed"]["same"] =
        serde_json::json!({"type": "bool", "expr": "photos == quote"});
    assert_eq!(check(&c).len(), 1);
}

#[test]
fn external_settings_and_subject_paths() {
    let c = crate::changes::parse_and_check(r#"
app: { title: Entries }
external:
  subject_entity: Member
  identities:
    alias: code
    mailbox: { field: address, match: lower }
  access_flag: enabled
  exclude_where: "!enabled"
roles:
  guest: { external: true }
entities:
  Member:
    fields:
      code: { type: text }
      address: { type: text }
      enabled: { type: bool }
    access:
      - { roles: [guest], allow: [read], where: "id == user.subject", fields: [code] }
  Entry:
    fields:
      owner: { type: ref, entity: Member }
      token: { type: text, unique: true }
      published: { type: bool }
    access:
      - { roles: [guest], allow: [read], public: true, fields: [token] }
      - { roles: [guest], allow: [read], where: "token == user.subject", fields: [token] }
      - { roles: [guest], allow: [read], where: "owner == user.subject && owner.code == user.subject.code", fields: [owner, token] }
    skills: { name: token, description: token, body: token, when: "published && user.via == 'mcp' && 'guest' in user.roles" }
"#).unwrap();
    assert_eq!(check(&c), vec![]);
    for (path, typo) in [
        ("", "externl"),
        ("/roles/guest", "externl"),
        ("/entities/Entry/access/0", "publc"),
        ("/entities/Entry/skills", "whn"),
        ("/external", "exclude_wher"),
        ("/external/identities/mailbox", "mach"),
    ] {
        let mut bad = c.clone();
        bad.pointer_mut(path).unwrap()[typo] = true.into();
        let findings = check(&bad);
        assert_eq!(findings.len(), 1, "{path}: {findings:?}");
        assert!(findings[0].key.ends_with(&format!(":{typo}")));
    }
    for (path, field) in [
        ("/external/exclude_where", "address"),
        ("/entities/Entry/skills/when", "token"),
    ] {
        let mut bad = c.clone();
        *bad.pointer_mut(path).unwrap() = field.into();
        let findings = check(&bad);
        assert_eq!(findings.len(), 1, "{path}: {findings:?}");
        assert!(findings[0].at.ends_with(path.rsplit('/').next().unwrap()));
    }
}

#[test]
fn names_that_share_a_table() {
    let with = |names: &[&str]| {
        let mut contract = base();
        for name in names {
            contract["entities"][*name] = serde_json::json!({"fields": {"name": {"type": "text"}}});
        }
        contract
    };
    let found = |contract: &Value| check(contract).into_iter().map(|f| f.at).collect::<Vec<_>>();
    assert_eq!(found(&with(&["Parcel", "PARCELS"])), Vec::<String>::new());
    assert_eq!(found(&with(&["Parcel", "PARCEL"])).len(), 1);
    assert_eq!(found(&with(&["_users"])), ["entities._users"]);
    // an app that already has one goes on; a second one is refused
    let live = with(&["_notes"]);
    let mut title = live.clone();
    title["app"]["title"] = "Other".into();
    assert!(compare(&live, &title).0.is_empty());
    let mut more = live.clone();
    more["entities"]["_audit"] = live["entities"]["_notes"].clone();
    assert_eq!(compare(&live, &more).0.len(), 1);
}
