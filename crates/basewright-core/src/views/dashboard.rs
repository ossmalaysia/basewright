use super::*;

fn check_period(v: &Value, at: &str, error: &mut impl FnMut(String)) {
    if let Some(value) = v.get("period") {
        if let Err(err) = periods::named(value.as_str().unwrap_or("")) {
            error(format!("{at}{}", err.2));
        }
    }
}

pub(super) fn check(c: &Value, name: &str, v: &Value, error: &mut impl FnMut(String)) {
    if !valid_name(name) {
        error("name must match [a-z][a-z0-9_]*".into());
    }
    for key in v.as_object().unwrap().keys() {
        if !crate::strict::setting_names("dashboard").any(|name| name == key) {
            error(format!(
                "dashboard: unknown key `{key}`. {}",
                crate::strict::setting_hint("dashboard", key)
            ));
        }
    }
    for key in ["label", "description"] {
        if v.get(key).is_some_and(|x| !x.is_string()) {
            error(format!("{key} must be text"));
        }
    }
    check_period(v, "", error);
    let Some(tiles) = v["tiles"]
        .as_array()
        .filter(|a| (1..=20).contains(&a.len()))
    else {
        error("a dashboard needs 1 to 20 tiles".into());
        return;
    };
    if v.get("filters").is_some_and(|x| {
        x.as_array()
            .is_none_or(|a| a.iter().any(|f| !f.is_string()))
    }) {
        error("filters must be a list of fields".into());
    }
    let filters = strings(v, "filters");
    if filters.iter().collect::<BTreeSet<_>>().len() != filters.len() {
        error("filters must be distinct".into());
    }
    let mut types = BTreeMap::new();
    for (i, tile) in tiles.iter().enumerate() {
        let at = format!("tiles[{i}]");
        let Some(obj) = tile.as_object() else {
            error(format!("{at} must be a map"));
            continue;
        };
        for key in obj.keys() {
            if !crate::strict::setting_names("tile").any(|name| name == key) {
                error(format!(
                    "{at}: unknown key `{key}`. {}",
                    crate::strict::setting_hint("tile", key)
                ));
            }
        }
        if tile
            .get("width")
            .is_some_and(|x| !matches!(x.as_u64(), Some(1..=4)))
        {
            error(format!("{at}.width must be an integer from 1 to 4"));
        }
        if tile.get("label").is_some_and(|x| !x.is_string()) {
            error(format!("{at}.label must be text"));
        }
        check_period(tile, &format!("{at}."), error);
        let name = tile["view"].as_str().unwrap_or("");
        if name.is_empty() {
            error(format!("{at}.view is required"));
            continue;
        }
        let Some(view) = c["views"].get(name) else {
            error(format!("{at}.view: unknown view `{name}`"));
            continue;
        };
        if matches!(view["layout"].as_str(), Some("calendar" | "dashboard")) {
            error(format!("{at}.view cannot be a calendar or dashboard"));
            continue;
        }
        if tile.get("period").is_some()
            && (view["date"].as_str().is_none() || strings(view, "filters").contains(&"period"))
        {
            error(format!(
                "{at}.period needs a view that accepts a date period"
            ));
        }
        let e = &c["entities"][view["on"].as_str().unwrap_or("")];
        for f in strings(view, "filters")
            .into_iter()
            .filter(|f| filters.contains(f))
        {
            let field = &e["fields"][f];
            let signature = match field["type"].as_str() {
                Some("enum") => (&field["type"], &field["values"]),
                Some("ref") => (&field["type"], &field["entity"]),
                _ => (&field["type"], &Value::Null),
            };
            if types
                .insert(f, signature)
                .is_some_and(|previous| previous != signature)
            {
                error(format!("filters: `{f}` must have the same type, enum values and linked entity on every tile"));
            }
        }
    }
    for f in filters {
        if matches!(f, "period" | "from" | "to" | "group" | "date") {
            error(format!("filters: `{f}` is reserved for dashboards"));
        } else if !types.contains_key(f) {
            error(format!("filters: no tile declares `{f}`"));
        }
    }
}

// Project before checking arguments so a hidden filter behaves like an unknown one.
pub(crate) fn visible(c: &Value, actor: &Actor, v: &Value) -> Option<Value> {
    let mut board = v.clone();
    let tiles = board["tiles"].as_array_mut()?;
    tiles.retain(|tile| {
        let Some(view) = tile["view"].as_str().and_then(|s| c["views"].get(s)) else {
            return false;
        };
        view["layout"] != "dashboard"
            && super::visible(c, actor, view).is_some_and(|hidden| {
                view["measures"]
                    .as_object()
                    .is_some_and(|m| m.keys().any(|key| !hidden.contains(key)))
            })
    });
    if tiles.is_empty() {
        return None;
    }
    let names = tiles.iter().filter_map(|tile| tile["view"].as_str());
    let filters = declared_filters(c, names);
    trim_filters(&mut board, &filters);
    Some(board)
}

fn declared_filters<'a, 'b>(
    c: &'a Value,
    names: impl Iterator<Item = &'b str>,
) -> BTreeSet<&'a str> {
    names
        .flat_map(|name| strings(&c["views"][name], "filters"))
        .collect()
}

fn trim_filters(board: &mut Value, declared: &BTreeSet<&str>) {
    let Some(items) = board
        .get_mut("filters")
        .and_then(Value::as_array_mut)
        .filter(|a| !a.is_empty())
    else {
        return;
    };
    items.retain(|f| f.as_str().is_some_and(|s| declared.contains(s)));
    if items.is_empty() {
        board.as_object_mut().unwrap().remove("filters");
    }
}

pub(crate) fn arguments(
    v: &Value,
    args: &Map<String, Value>,
) -> Result<Map<String, Value>, ApiErr> {
    let mut applied = Map::new();
    let filters = strings(v, "filters");
    for (key, value) in args {
        match key.as_str() {
            "period" => {}
            "from" | "to" => {
                calendar_date(value, key)?;
            }
            k if filters.contains(&k) => {
                scalar(value)?;
                applied.insert(key.clone(), value.clone());
            }
            _ => return Err(bad(format!("unknown argument `{key}`"))),
        }
    }
    if args
        .get("from")
        .zip(args.get("to"))
        .is_some_and(|(a, b)| a.as_str() > b.as_str())
    {
        return Err(bad("from must not be after to"));
    }
    Ok(applied)
}

fn follows_date(v: &Value, tile: &Value, named: bool) -> bool {
    !v["date"].is_null()
        && tile.get("period").is_none()
        && !(named && strings(v, "filters").contains(&"period"))
}

struct Tile {
    data: Value,
    follows_date: bool,
}

fn run_tile(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    tile: &Value,
    args: &Map<String, Value>,
    applied: &Map<String, Value>,
) -> Result<Option<Tile>, ApiErr> {
    let name = tile["view"].as_str().unwrap();
    let v = &c["views"][name];
    let filters = strings(v, "filters");
    let date = follows_date(v, tile, args.contains_key("period"));
    let mut pass = applied.clone();
    pass.retain(|field, _| filters.contains(&field.as_str()));
    if let Some(p) = tile.get("period") {
        pass.insert("period".into(), p.clone());
    } else if date {
        for key in ["period", "from", "to"] {
            if let Some(val) = args.get(key) {
                pass.insert(key.into(), val.clone());
            }
        }
    }
    let prepared = prepare(c, actor, v).ok_or_else(missing_view)?;
    let (_, chart, _) = &prepared;
    let result = run_prepared(db, c, actor, name, v, &Value::Object(pass), &prepared);
    let mut out = json!({
        "view":name,
        "label":tile["label"].as_str().or(v["label"].as_str()).unwrap_or(name),
        "width":tile["width"].as_u64().unwrap_or_else(||chart.tile_width()),
        "layout":chart.tile_layout()
    });

    match result {
        Ok(value) => {
            if value["measures"]
                .as_array()
                .is_some_and(|all| all.iter().all(|m| m["hidden"] == true))
            {
                return Ok(None);
            }
            out["result"] = value;
        }
        Err((404, _, _, _)) => return Ok(None),
        Err(e) if e.0 >= 500 || e.1 == "db_error" => return Err(read_error()),
        Err((_, code, message, _)) => out["error"] = json!({"code":code,"message":message}),
    }
    Ok(Some(Tile {
        data: out,
        follows_date: date,
    }))
}

fn finish_tiles(c: &Value, board: &mut Value, tiles: Vec<Tile>) -> Value {
    // Record grants may have removed the last tile accepting a filter.
    let names = tiles.iter().filter_map(|tile| tile.data["view"].as_str());
    let declared = declared_filters(c, names);
    trim_filters(board, &declared);
    let filters = strings(board, "filters");
    let mut results = Vec::with_capacity(tiles.len());
    for Tile {
        mut data,
        follows_date,
    } in tiles
    {
        let v = &c["views"][data["view"].as_str().unwrap()];
        let declared = strings(v, "filters");
        let mut skipped: Vec<_> = filters
            .iter()
            .copied()
            .filter(|f| !declared.contains(f))
            .collect();
        if !follows_date {
            skipped.push("date");
        }
        data["not_filtered_by"] = json!(skipped);
        results.push(data);
    }
    Value::Array(results)
}

pub(super) fn run(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    name: &str,
    mut board: Value,
    input: &Value,
) -> Result<Value, ApiErr> {
    let args = input
        .as_object()
        .ok_or_else(|| bad("arguments must be an object"))?;
    let applied = arguments(&board, args)?;
    let period = periods::requested(&board, args)?;
    // Named periods, comparisons, expressions and as_of all read this instant.
    struct Restore(Option<u64>, Option<basewright_engine::Clock>);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_time(self.0);
            basewright_engine::set_clock(self.1);
        }
    }
    let _restore = Restore(fixed_time(), basewright_engine::clock());
    set_time(Some(unix_millis()));
    set_clock(c);
    let mut range = args.clone();
    if let Some(p) = period {
        range.insert("period".into(), json!(p.name));
    }
    // A failed SQL statement aborts a PostgreSQL transaction. Only engine
    // refusals can be recovered from inside this snapshot.
    let mut tiles = vec![];
    db.read_snapshot(|| {
        for tile in board["tiles"].as_array().unwrap() {
            if let Some(item) = run_tile(db, c, actor, tile, &range, &applied)? {
                tiles.push(item);
            }
        }
        Ok::<_, ApiErr>(())
    })
    .map_err(|_| read_error())??;
    if tiles.is_empty() {
        return Err(missing_view());
    }
    let results = finish_tiles(c, &mut board, tiles);
    arguments(&board, args)?;
    let date = if period.is_some() || args.contains_key("from") || args.contains_key("to") {
        if let Some(p) = period {
            p.resolve(&mut range);
        }
        json!({"period":period.map(|p|p.name),"from":range.get("from"),"to":range.get("to")})
    } else {
        Value::Null
    };
    Ok(json!({
        "name":name,
        "label":board["label"].as_str().unwrap_or(name),
        "description":board["description"],
        "layout":"dashboard",
        "date":date,
        "filters_applied":applied,
        "as_of":now(),
        "timezone":c["app"].get("timezone").unwrap_or(&json!("+00:00")),
        "tiles":results
    }))
}
