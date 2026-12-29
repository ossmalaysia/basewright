use super::*;
// Add a setting alongside its reader's level here. Named children and data
// maps are traversed only at the explicit boundaries below.
pub(super) fn allowed(level: &str) -> (&'static str, &'static str) {
    match level {
        // Ownership follows changes::parse_and_check and the public contract model.
        // The spec also documents format, layers and policies.
        // Contracts from before the rename used keelson as their version marker.
        "view" => ("a view", "label description on where date period compare filters group_by measures sort limit layout chart calendar"),
        "dashboard" => ("a dashboard", "label description layout period filters tiles"),
        "tile" => ("a tile", "view label width period"),
        "chart" => ("a chart", "show better stacked order columns"),
        "calendar" => ("a calendar", "date end lane colour_by label"),
        "contract" => ("the contract", "keelson basewright app roles entities automations assets connectors exports forms guarantees menu_groups views webhooks settings format layers policies external"),
        "external" => ("`external`", "subject_entity identities access_flag exclude_where"),
        "identity" => ("an external identity", "field match"),
        "app" => ("the app", "name title description version timezone theme_color labels currency currency_symbol"),
        "role" => ("a role", "title description inherits external"),
        // Entity metadata and fields: lib, display, files, agents, engine and ui/index.html.
        "entity" => ("an entity", "fields computed access calendar_push card create_from description documents file_kind history invariants label lifecycle list menu merge no_overlap order page_size preview related search sections send sort source title unique skills form"),
        "field" => ("a field", "type title label hint description required unique index searchable default values entity part_of max min pattern format currency read write numbering code fill_from filter_by public from accept images sizes max_mb multiple input was compute to reuse pii sensitive multiline readonly read_only computed"),
        "computed field" => ("a computed field", "type expr rollup title label hint description currency entity index unique read format values to images from"),
        // The virtual and materialised rollup readers use different options.
        "rollup" => ("a rollup", "entity via op field by where store min message"),
        "invariant" => ("an invariant", "id expr message"),
        "lifecycle" => ("a lifecycle", "field initial states terminal transitions lock_states lock_terminal"),
        "transition" => ("a transition", "name title description from to guard message roles set inputs approval creates suspend_user"),
        "access rule" => ("an access rule", "roles allow fields where id public"),
        "numbering" => ("`numbering`", "pattern on"),
        "creation" => ("`creates`", "entity data for_each"),
        "creation loop" => ("`for_each` of `creates`", "entity via where"),
        "connector" => ("a connector", "run_as"),
        "skills" => ("`skills`", "name description body when"),
        "guarantee" => ("a guarantee", "id says never only"),
        "merge refusal" => ("`merge.refuse`", "when message"),
        "merge collapse" => ("`merge.collapse`", "entity via key"),
        // connectors/sending/{contract,message}.rs and documents.rs.
        "sender" => ("`send`", "connector on for recipients results to_fields cc_fields"),
        "recipients" => ("`recipients`", "entity address kind"),
        "results" => ("`results`", "sent failed unknown"),
        "document lines" => ("`lines` of a document", "entity sort via"),
        "page" => ("`page` of a document", "footer margin size header orientation"),
        _ => panic!("missing settings for {level}"),
    }
}
pub(crate) fn extension(k: &str) -> bool {
    k.starts_with("x-") || k.starts_with("x_")
}
fn distance(a: &str, b: &str) -> usize {
    if a.len().abs_diff(b.len()) > 2 {
        return 3;
    }
    let mut row: Vec<_> = (0..=b.len()).collect();
    for (i, x) in a.bytes().enumerate() {
        let mut prev = i;
        row[0] = i + 1;
        for (j, y) in b.bytes().enumerate() {
            let old = row[j + 1];
            row[j + 1] = (prev + usize::from(x != y)).min(old.min(row[j]) + 1);
            prev = old;
        }
    }
    row[b.len()]
}
pub(super) fn suggest<'a>(k: &str, names: impl Iterator<Item = &'a str>) -> String {
    suggestion(nearest(k, names), "Choose one of the available options.")
}
pub fn nearest<'a>(k: &str, names: impl Iterator<Item = &'a str>) -> Option<(usize, &'a str)> {
    names.map(|n| (distance(k, n), n)).min()
}
fn suggestion(best: Option<(usize, &str)>, fallback: &str) -> String {
    match best {
        Some((0..=2, n)) => format!("Did you mean `{n}`?"),
        _ => fallback.into(),
    }
}
impl Scan<'_> {
    pub(super) fn settings(&mut self, v: &Value, at: &str, level: &str) {
        let (owner, names) = allowed(level);
        let at = if at.is_empty() { "contract" } else { at };
        for (k, val) in map(v) {
            if extension(k) {
                continue;
            }
            if !names.split_whitespace().any(|x| x == k) {
                if level == "field"
                    && matches!(k.as_str(), "required_if" | "show_if" | "visible_if")
                {
                    self.add(
                        at,
                        "ignored",
                        k,
                        format!(
                            "`{k}` is ignored on this field. Put the condition in an invariant."
                        ),
                    );
                    continue;
                }
                let best = nearest(
                    k,
                    names.split_whitespace().filter(|&name| name != "keelson"),
                );
                // Two edits can change half a short word, e.g. wide to code.
                let close =
                    best.is_some_and(|(d, name)| d <= 1 || d == 2 && k.len().max(name.len()) > 4);
                let hint = if val.is_null() && !close {
                    r#"This looks like the end of text cut at a comma. Put the whole text in quotes, for example `label: "Delivery date (first, final)"`."#.into()
                } else {
                    suggestion(best, "Choose a supported name or prefix this note with `x-`.")
                };
                self.add(
                    at,
                    "setting",
                    k,
                    format!("`{k}` is not a setting of {owner}. {hint}"),
                );
                continue;
            }
            let sub = if at == "contract" {
                k.clone()
            } else {
                format!("{at}.{k}")
            };
            // The outer maps have native key checks. These fixed children
            // are read separately and some layouts predate the block parser.
            if level == "entity" && k == "merge" {
                for (part, child) in [("refuse", "merge refusal"), ("collapse", "merge collapse")] {
                    for rule in list(&val[part]) {
                        self.settings(rule, &format!("{sub}.{part}"), child);
                    }
                }
            }
            if level == "entity" && k == "documents" {
                for (id, doc) in map(val) {
                    self.settings(
                        &doc["lines"],
                        &format!("{sub}.{id}.lines"),
                        "document lines",
                    );
                    // Block layouts already check every page option.
                    if doc.get("layout").is_none() {
                        self.settings(&doc["page"], &format!("{sub}.{id}.page"), "page");
                    }
                }
            }
            let child = match (level, k.as_str()) {
                ("contract", "external") => "external",
                ("contract", "app") => "app",
                ("entity", "send") => "sender",
                ("entity", "skills") => "skills",
                ("sender", "recipients") => "recipients",
                ("sender", "results") => "results",
                ("field", "numbering") => "numbering",
                ("creation", "for_each") => "creation loop",
                _ => "",
            };
            if !child.is_empty() {
                self.settings(val, &sub, child);
            }
            let named = match (level, k.as_str()) {
                ("external", "identities") => "identity",
                ("contract", "roles") => "role",
                ("contract", "connectors") => "connector",
                _ => "",
            };
            if !named.is_empty() {
                for (id, d) in map(val) {
                    self.settings(d, &format!("{sub}.{id}"), named)
                }
            }
            let repeat = match (level, k.as_str()) {
                ("transition", "creates") => "creation",
                ("contract", "guarantees") => "guarantee",
                _ => "",
            };
            if !repeat.is_empty() {
                for d in list(val) {
                    self.settings(d, &format!("{sub}.{}", strv(&d["id"])), repeat)
                }
            }
        }
    }
}
