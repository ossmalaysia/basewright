//! Presentation only. Start with the permission-filtered metadata, and visit
//! existing names instead of sending a whole template dictionary to the client.
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
};

type Labels = BTreeMap<String, String>;

fn bundled(template: &str, lang: &str) -> Option<&'static str> {
    macro_rules! catalog {
        ($id:literal) => {
            match lang {
                "ms" => Some(include_str!(concat!(
                    "../../../templates/",
                    $id,
                    "/i18n/ms.json"
                ))),
                "zh-CN" => Some(include_str!(concat!(
                    "../../../templates/",
                    $id,
                    "/i18n/zh-CN.json"
                ))),
                _ => None,
            }
        };
    }
    match template {
        "distribution" => catalog!("distribution"),
        "hr" => catalog!("hr"),
        "crm" => catalog!("crm"),
        "accounting" => catalog!("accounting"),
        "wms" => catalog!("wms"),
        _ => None,
    }
}

/// The wording a contract gives its names, under the keys of the translation files.
/// A name without wording of its own is left out, and so is wording that only
/// repeats the name in words: people see the same either way.
fn wording(contract: &Value) -> Labels {
    fn each<'a>(parent: &'a Value, key: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
        parent[key].as_object().into_iter().flatten()
    }
    fn items(value: &Value) -> impl Iterator<Item = &Value> {
        value.as_array().into_iter().flatten()
    }
    let mut out = Labels::new();
    let mut add = |key: String, text: &Value| {
        let name = key.rsplit('.').next().unwrap_or_default();
        if let Some(text) = text.as_str().map(str::trim) {
            if text != crate::display::humanise(name) {
                out.insert(key, text.to_string());
            }
        }
    };
    add("app.title".into(), &contract["app"]["title"]);
    for (name, group) in each(contract, "menu_groups") {
        add(format!("group.{name}"), &group["title"]);
    }
    for (name, view) in each(contract, "views") {
        add(format!("view.{name}"), &view["label"]);
        add(format!("view.{name}.description"), &view["description"]);
        for tile in items(&view["tiles"]) {
            if let Some(target) = tile["view"].as_str() {
                add(format!("view.{name}.tile.{target}"), &tile["label"]);
            }
        }
    }
    for (entity, def) in each(contract, "entities") {
        add(format!("entity.{entity}"), &def["title"]);
        for source in ["fields", "computed"] {
            for (name, field) in each(def, source) {
                add(format!("field.{entity}.{name}"), &field["label"]);
            }
        }
        for t in items(&def["lifecycle"]["transitions"]) {
            if let Some(name) = t["name"].as_str() {
                add(format!("action.{entity}.{name}"), &t["title"]);
            }
        }
    }
    out
}

/// The template's own wording. Kept, because reading a large template takes time.
fn template_wording(template: &str) -> Arc<Labels> {
    static KEPT: Mutex<BTreeMap<String, Arc<Labels>>> = Mutex::new(BTreeMap::new());
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(labels) = kept.get(template) {
        return labels.clone();
    }
    let labels = Arc::new(
        crate::template_text(template)
            .and_then(|src| serde_yaml::from_str::<Value>(&src).ok())
            .map(|contract| wording(&contract))
            .unwrap_or_default(),
    );
    kept.insert(template.to_string(), labels.clone());
    labels
}

/// Puts the names in `meta` into `lang`. A template's translation belongs to the
/// template's wording: a name that this workspace's contract words differently stays
/// as its owner wrote it, unless the workspace has a translation file of its own.
pub fn localize(meta: &mut Value, contract: &Value, path: &str, lang: &str) {
    if !matches!(lang, "ms" | "zh-CN") {
        return;
    }
    let template = meta["app"]["name"].as_str().unwrap_or_default();
    let mut labels: Labels = bundled(template, lang)
        .and_then(|src| serde_json::from_str(src).ok())
        .unwrap_or_default();
    if !labels.is_empty() {
        let (theirs, ours) = (wording(contract), template_wording(template));
        labels.retain(|key, _| theirs.get(key) == ours.get(key));
    }
    // Optional workspace overrides beside contract.yaml. Both path segments are fixed.
    if let Some(dir) = Path::new(path).parent() {
        let file = dir.join("i18n").join(format!("{lang}.json"));
        if let Some(extra) = std::fs::read_to_string(file)
            .ok()
            .and_then(|src| serde_json::from_str::<Labels>(&src).ok())
        {
            labels.extend(extra);
        }
    }
    apply(meta, &labels);
}

fn apply(meta: &mut Value, labels: &Labels) {
    let set = |obj: &mut Value, key: &str, prop: &str| {
        if let Some(s) = labels.get(key).filter(|s| !s.trim().is_empty()) {
            obj[prop] = json!(s);
        }
    };
    fn menu(items: &mut Value, labels: &Labels) {
        for item in items.as_array_mut().into_iter().flatten() {
            for kind in ["group", "entity"] {
                if let Some(name) = item[kind].as_str() {
                    if let Some(s) = labels
                        .get(&format!("{kind}.{name}"))
                        .filter(|s| !s.trim().is_empty())
                    {
                        item["title"] = json!(s);
                    }
                }
            }
            if let Some(children) = item.get_mut("items") {
                menu(children, labels);
            }
        }
    }
    if let Some(app) = meta.get_mut("app") {
        set(app, "app.title", "title");
    }
    if let Some(items) = meta.get_mut("menu") {
        menu(items, labels);
    }
    for (name, view) in meta
        .get_mut("views")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flatten()
    {
        set(view, &format!("view.{name}"), "label");
        if view["description"].is_string() {
            set(view, &format!("view.{name}.description"), "description");
        }
        // Only name measures left in the caller's copy of the contract.
        if let Some(measures) = view["measures"].as_object() {
            let mut captions = json!({});
            for key in measures.keys() {
                set(&mut captions, &format!("view.{name}.measure.{key}"), key);
            }
            if captions.as_object().is_some_and(|m| !m.is_empty()) {
                view["measure_labels"] = captions;
            }
        }
        for tile in view
            .get_mut("tiles")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(target) = tile["view"].as_str() {
                set(tile, &format!("view.{name}.tile.{target}"), "label");
            }
        }
    }
    let mut enums = json!({});
    for (entity, def) in meta["entities"].as_object_mut().into_iter().flatten() {
        set(def, &format!("entity.{entity}"), "title");
        for source in ["fields", "computed"] {
            for (name, field) in def
                .get_mut(source)
                .and_then(Value::as_object_mut)
                .into_iter()
                .flatten()
            {
                set(field, &format!("field.{entity}.{name}"), "title");
                for name in field["values"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    set(&mut enums, &format!("enum.{name}"), name);
                }
            }
        }
        for t in def
            .pointer_mut("/lifecycle/transitions")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(name) = t["name"].as_str() {
                let key = format!("action.{entity}.{name}");
                set(t, &key, "title");
            }
        }
        for section in def
            .get_mut("sections")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(name) = section["title"].as_str() {
                let key = format!("section.{entity}.{name}");
                set(section, &key, "title");
            }
        }
    }
    meta["enum_labels"] = enums;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localized_metadata_keeps_keys_and_omits_hidden_labels() {
        for lang in ["ms", "zh-CN"] {
            for name in ["hr", "crm", "wms", "accounting"] {
                let _: Labels = serde_json::from_str(bundled(name, lang).unwrap()).unwrap();
            }
        }
        let mut m = json!({"app":{"name":"hr"},"entities":{"Employee":{"fields":{
            "name":{"title":"Full name"},"status":{"values":["Active"]},"custom":{"title":"Local field"}
        }}},"menu":[{"group":"People","items":[{"entity":"Employee"}]}]});
        let copy = m.clone();
        let contract = serde_yaml::from_str(&crate::template_text("hr").unwrap()).unwrap();
        localize(&mut m, &contract, "", "../ms");
        assert_eq!(copy, m);
        localize(&mut m, &contract, "", "zh-CN");
        assert_eq!(
            m["entities"]["Employee"]["fields"]["custom"]["title"],
            "Local field"
        );
        assert_eq!(
            m["entities"]["Employee"]["fields"]["status"]["values"],
            json!(["Active"])
        );
        assert_eq!(m["menu"][0]["items"][0]["title"], "员工");
        assert_eq!(m["enum_labels"], json!({"Active":"在职"}));
        assert!(!m.to_string().contains("hr_note"));
    }

    #[test]
    fn i18n_leaves_names_an_owner_changed_as_written() {
        let text = crate::template_text("crm").unwrap();
        let changed = text
            .replace("title: CRM", "title: Kedai Ali")
            .replace("label: Main phone", "label: Office line")
            .replace("employees: { type: number, label: Employees }", "employees: { type: number }")
            .replace("label: Open deal value", "label: Money on the table");
        let contract: Value = serde_yaml::from_str(&changed).unwrap();
        let mut meta = json!({
            "app": {"name": "crm", "title": "Kedai Ali"},
            "views": {"open_pipeline": {"label": "Money on the table"}, "weighted_pipeline": {"label": "Weighted open value"}},
            "entities": {"Company": {"title": "Company", "fields": {
                "phone": {"title": "Office line"}, "employees": {"title": "Employees"}, "website": {"title": "Website"},
                "industry": {"title": "Industry", "values": ["Retail"]}
            }}}
        });
        localize(&mut meta, &contract, "", "ms");
        assert_eq!(meta["app"]["title"], "Kedai Ali");
        assert_eq!(meta["views"]["open_pipeline"]["label"], "Money on the table");
        assert_ne!(meta["views"]["weighted_pipeline"]["label"], "Weighted open value");
        let company = &meta["entities"]["Company"];
        assert_eq!(company["title"], "Syarikat");
        assert_eq!(company["fields"]["phone"]["title"], "Office line");
        assert_eq!(company["fields"]["website"]["title"], "Laman web");
        assert_eq!(company["fields"]["employees"]["title"], "Bilangan pekerja");
        assert_eq!(meta["enum_labels"], json!({"Retail": "Runcit"}));

        // the workspace's own translation file still has the last word
        let dir = std::env::temp_dir().join(format!("basewright-i18n-{}", crate::new_id()));
        std::fs::create_dir_all(dir.join("i18n")).unwrap();
        std::fs::write(dir.join("i18n/ms.json"), r#"{"field.Company.phone":"Talian pejabat"}"#).unwrap();
        localize(&mut meta, &contract, dir.join("contract.yaml").to_str().unwrap(), "ms");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(meta["entities"]["Company"]["fields"]["phone"]["title"], "Talian pejabat");
        assert_eq!(meta["app"]["title"], "Kedai Ali");
    }

    #[test]
    fn i18n_a_workspace_fresh_from_a_template_keeps_every_translation() {
        for name in ["hr", "crm", "wms", "accounting", "distribution"] {
            let contract = crate::changes::parse_and_check(&crate::template_text(name).unwrap()).unwrap();
            assert!(!template_wording(name).is_empty(), "{name}");
            assert_eq!(wording(&contract), *template_wording(name), "{name}");
        }
    }

    #[test]
    fn i18n_dashboard_measures_use_only_visible_names() {
        let mut meta = json!({"views":{
            "net_profit":{"measures":{"profit":"sum(pl_amount)"}}
        }});
        for (lang, label) in [("ms", "Untung"), ("zh-CN", "利润")] {
            let dictionary = serde_json::from_str(bundled("accounting", lang).unwrap()).unwrap();
            apply(&mut meta, &dictionary);
            // The template also has a translation for postings, hidden in this fixture.
            assert_eq!(meta["views"]["net_profit"]["measure_labels"], json!({"profit":label}));
        }
    }

    #[test]
    fn i18n_dashboard_labels_follow_visible_tiles_by_view_name() {
        let mut meta = json!({"views":{"board":{"layout":"dashboard","tiles":[{"view":"deals"}]}}});
        apply(&mut meta, &serde_json::from_value(json!({"view.board":"Board","view.board.tile.deals":"Deals","view.board.tile.private":"Hidden"})).unwrap());
        assert_eq!(
            meta["views"]["board"]["tiles"],
            json!([{"view":"deals","label":"Deals"}])
        );
    }
}
