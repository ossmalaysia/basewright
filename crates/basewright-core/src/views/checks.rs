use super::*;

pub fn check(c: &Value) -> Vec<String> {
    let mut errors = vec![];
    let Some(views) = c.get("views") else {
        return errors;
    };
    let Some(views) = views.as_object() else {
        return vec!["views: must be a map".into()];
    };
    for (name, v) in views {
        match measures::parse(c, v, None) {
            Ok(parsed) => errors.extend(check_view(c, name, v, &BTreeSet::new(), &parsed, false)),
            Err(err) => errors.push(format!("views.{name}: {}", err.2)),
        }
    }
    errors
}

pub(super) fn check_view(
    c: &Value,
    name: &str,
    v: &Value,
    pins: &BTreeSet<String>,
    parsed: &[Measure],
    ad_hoc: bool,
) -> Vec<String> {
    let mut errors = vec![];
    let mut error = |s: String| errors.push(format!("views.{name}: {s}"));
    if !valid_name(name) {
        error("name must match [a-z][a-z0-9_]*".into());
    }
    let Some(obj) = v.as_object() else {
        error("must be a map".into());
        return errors;
    };
    for k in obj.keys() {
        if ![
            "label",
            "description",
            "on",
            "where",
            "date",
            "period",
            "compare",
            "filters",
            "group_by",
            "measures",
            "sort",
            "limit",
            "layout",
            "chart",
            "calendar",
        ]
        .contains(&k.as_str())
        {
            error(format!("unknown key `{k}`"));
        }
    }
    for k in ["label", "description", "where", "date", "sort"] {
        if v.get(k).is_some_and(|x| !x.is_string()) {
            error(format!("{k} must be text"));
        }
    }
    let Some(e) = v["on"].as_str().and_then(|s| c["entities"].get(s)) else {
        error("on must name an entity".into());
        return errors;
    };
    let expr = v["where"]
        .as_str()
        .and_then(|s| match basewright_expr::parse(s) {
            Ok(x) => {
                for p in basewright_expr::paths(&x) {
                    if p.len() != 1 || !own(e, &p[0]) {
                        error(format!("where: `{}` is not an own field", p.join(".")));
                    }
                }
                Some(x)
            }
            Err(x) => {
                error(format!("where: {x}"));
                None
            }
        });
    for k in ["filters", "group_by"] {
        if v.get(k).is_some_and(|x| {
            x.as_array()
                .is_none_or(|a| a.iter().any(|x| !x.is_string()))
        }) {
            error(format!("{k} must be a list of fields"));
        }
    }
    let groups = strings(v, "group_by");
    for g in &groups {
        if [
            "_other",
            "_groups",
            "_previous",
            "_change",
            "_compared",
            "_records",
            "_share",
            "_other_by",
        ]
        .contains(g)
        {
            error(format!("group_by: `{g}` is reserved for view results"));
        }
        if let Some((_, f)) = buckets::parse(g) {
            if !own(e, f) || !matches!(typ(e, f), Some("date" | "datetime")) {
                error(format!(
                    "group_by: `{g}` needs an own date or datetime field"
                ));
            }
        } else if g.contains('.') {
            if !stored_path_field(c, e, g).is_some_and(|d| d["type"] != "file") {
                error(format!(
                    "group_by: `{g}` needs one stored ref to a stored non-file field"
                ));
            }
        } else if !own(e, g) || typ(e, g) == Some("file") {
            error(format!(
                "group_by: `{g}` must be an own non-file field, a date bucket or one link"
            ));
        }
    }
    if let Some(f) = v["date"].as_str() {
        if !matches!(typ(e, f), Some("date" | "datetime")) {
            error(format!("date: `{f}` must be a date or datetime own field"));
        }
    }
    for f in strings(v, "filters") {
        if !e["fields"].get(f).is_some_and(|d| {
            matches!(
                d["type"].as_str(),
                Some("text" | "enum" | "ref" | "user" | "email" | "bool")
            )
        }) {
            error(format!(
                "filters: `{f}` must be a stored text, enum, ref, user, email or bool field"
            ));
        }
    }
    periods::check(v, &mut error);
    if let Err(message) = Chart::parse(c, v, parsed) {
        error(message);
    }
    if v["layout"] == "calendar" {
        check_calendar(c, e, v, &mut error);
        check_limit(v, &mut error);
        return errors;
    }
    if v.get("calendar").is_some() {
        error("calendar requires layout: calendar".into());
    }
    let measures = v["measures"].as_object();
    if measures.is_none_or(|m| m.is_empty()) {
        error("measures must contain at least one measure".into());
    }
    for m in measures.into_iter().flat_map(|map| map.keys()) {
        if !valid_name(m) {
            error(format!("measure `{m}` must match [a-z][a-z0-9_]*"));
        }
    }
    for m in parsed {
        if let Err(message) = m.check(e, &groups, pins, expr.as_ref(), ad_hoc) {
            error(format!("{} {message}", m.name));
        }
    }
    if let Some(s) = v["sort"].as_str() {
        let s = s.strip_prefix('-').unwrap_or(s);
        if !groups.contains(&s) && !measures.is_some_and(|m| m.contains_key(s)) {
            error(format!("sort: `{s}` is not a group entry or measure name"));
        }
    }
    check_limit(v, &mut error);
    errors
}

fn check_limit(v: &Value, error: &mut impl FnMut(String)) {
    if v.get("limit")
        .is_some_and(|n| !n.as_u64().is_some_and(|n| (1..=1000).contains(&n)))
    {
        error("limit must be 1..1000".into());
    }
}
