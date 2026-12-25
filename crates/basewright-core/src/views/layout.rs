use super::*;

#[derive(Default, PartialEq, Clone, Copy)]
pub(super) enum Layout {
    #[default]
    Table,
    Calendar,
    Number,
    Bar,
    Line,
    Donut,
    Pivot,
}

use Layout::*;

#[derive(Default)]
pub(super) struct Chart {
    pub(super) layout: Layout,
    pub(super) entries: Vec<String>,
    pub(super) currencies: Vec<String>,
    show: Vec<String>,
    pub(super) order: BTreeMap<String, Vec<Value>>,
    pub(super) columns: Option<String>,
    options: Value,
}

pub(super) fn enum_values<'a>(c: &'a Value, view: &Value, group: &str) -> Option<&'a Vec<Value>> {
    let entity = &c["entities"][view["on"].as_str()?];
    stored_path_field(c, entity, group)
        .filter(|field| field["type"] == "enum")
        .and_then(|field| field["values"].as_array())
}

impl Chart {
    pub(super) fn tile_layout(&self) -> &'static str {
        match self.layout {
            Table => "table",
            Calendar => "calendar",
            Number => "number",
            Bar => "bar",
            Line => "line",
            Donut => "donut",
            Pivot => "pivot",
        }
    }

    pub(super) fn tile_width(&self) -> u64 {
        match self.layout {
            Layout::Number => 1,
            Layout::Table | Layout::Pivot => 4,
            _ => 2,
        }
    }

    pub(super) fn parse(c: &Value, v: &Value, measures: &[Measure]) -> Result<Self, String> {
        let (layout, keys): (_, &[&str]) = match v.get("layout") {
            None => (Table, &["order"]),
            Some(l) => match l.as_str() {
                Some("calendar") => (Calendar, &[]),
                Some("number") => (Number, &["show", "better"]),
                Some("bar") => (Bar, &["show", "stacked", "order", "better"]),
                Some("line") => (Line, &["show", "order", "better"]),
                Some("donut") => (Donut, &["show", "order"]),
                Some("pivot") => (Pivot, &["columns", "order", "show"]),
                _ => {
                    return Err("layout must be calendar, number, bar, line, donut or pivot".into())
                }
            },
        };
        let mut chart = Self {
            layout,
            ..Self::default()
        };
        if let Some(options) = v.get("chart") {
            let map = options.as_object().ok_or("chart must be a map")?;
            if layout == Calendar {
                return Err("chart is not allowed for a calendar".into());
            }
            for key in map.keys() {
                if !crate::strict::setting_names("chart").any(|name| name == key) {
                    return Err(format!(
                        "chart: unknown key `{key}`. {}",
                        crate::strict::setting_hint("chart", key)
                    ));
                }
                if !keys.contains(&key.as_str()) {
                    return Err(format!(
                        "chart.{key} is not allowed on a {}",
                        v["layout"].as_str().unwrap_or("table")
                    ));
                }
            }
            chart.options = options.clone();
        }
        if layout == Calendar {
            return Ok(chart);
        }
        let groups = strings(v, "group_by");
        for &g in &groups {
            if measures.iter().any(|m| m.currency_field() == Some(g)) {
                chart.currencies.push(g.into());
            } else {
                chart.entries.push(g.into());
            }
        }
        if layout != Table && groups.iter().collect::<BTreeSet<_>>().len() != groups.len() {
            return Err("group_by entries for a chart must be distinct".into());
        }
        chart.check_groups(&groups)?;
        chart.check_order(c, v, &groups)?;
        if layout != Table {
            chart.check_show(measures)?;
        }
        Ok(chart)
    }

    fn check_groups(&mut self, groups: &[&str]) -> Result<(), String> {
        let layout = self.layout;
        let n = self.entries.len();
        match layout {
            Number if n != 0 => return Err("number needs no groups".into()),
            Bar if !(1..=2).contains(&n) => return Err("bar needs one or two groups".into()),
            Line if !(1..=2).contains(&n) => return Err("line needs one or two groups".into()),
            Line if buckets::parse(&self.entries[0]).is_none() => {
                return Err("line needs a date bucket as its first group".into())
            }
            Donut if n != 1 => return Err("donut needs one group".into()),
            Pivot if !(2..=5).contains(&n) => return Err("pivot needs two to five groups".into()),
            _ => {}
        }
        let opts = &self.options;
        if layout == Pivot {
            let col = opts["columns"]
                .as_str()
                .ok_or("pivot requires chart.columns naming one group entry")?;
            if self.currencies.iter().any(|f| f == col) {
                return Err("chart.columns cannot be a currency field".into());
            }
            if !groups.contains(&col) {
                return Err(format!("chart.columns: `{col}` is not a group entry"));
            }
            self.columns = Some(col.into());
        }
        if opts
            .get("better")
            .is_some_and(|x| !matches!(x.as_str(), Some("up" | "down")))
        {
            return Err("chart.better must be up or down".into());
        }
        if opts.get("stacked").is_some_and(|x| !x.is_boolean()) {
            return Err("chart.stacked must be true or false".into());
        }
        if opts["stacked"] == true && n != 2 {
            return Err("chart.stacked needs two groups".into());
        }
        Ok(())
    }

    fn check_order(&mut self, c: &Value, v: &Value, groups: &[&str]) -> Result<(), String> {
        if let Some(order) = self.options.get("order") {
            for (key, values) in order.as_object().ok_or("chart.order must be a map")? {
                if !groups.contains(&key.as_str()) {
                    return Err(format!("chart.order: `{key}` is not a group entry"));
                }
                let values = values
                    .as_array()
                    .ok_or_else(|| format!("chart.order.{key} must be a list"))?;
                let choices = enum_values(c, v, key);
                let mut seen = BTreeSet::new();
                for x in values {
                    if x.is_array() || x.is_object() {
                        return Err(format!("chart.order.{key} needs scalar values"));
                    }
                    if !seen.insert(x.to_string()) {
                        return Err(format!("chart.order.{key}: repeated value {x}"));
                    }
                    if choices.is_some_and(|a| !a.contains(x)) {
                        return Err(format!("chart.order.{key}: unknown enum value {x}"));
                    }
                }
                self.order.insert(key.clone(), values.clone());
            }
        }
        Ok(())
    }

    fn check_show(&mut self, measures: &[Measure]) -> Result<(), String> {
        let opts = &self.options;
        let n = self.entries.len();
        let layout = self.layout;
        let names = match opts.get("show") {
            None => measures
                .first()
                .map(|m| vec![m.name.as_str()])
                .unwrap_or_default(),
            Some(Value::String(s)) => vec![s.as_str()],
            Some(Value::Array(a)) if !a.is_empty() => a
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()
                .ok_or("chart.show needs measure names")?,
            _ => return Err("chart.show needs a measure name or a non-empty list".into()),
        };
        if names.len() > 4 {
            return Err("chart.show allows at most four measures".into());
        }
        if layout == Number && names.len() > 1 {
            return Err("number shows one measure".into());
        }
        if matches!(layout, Bar | Line) && n == 2 && names.len() > 1 {
            return Err("a bar or line with two groups shows one measure".into());
        }
        let mut kind = None;
        for name in names {
            let m = measures
                .iter()
                .find(|m| m.name == name)
                .ok_or_else(|| format!("chart.show: unknown measure `{name}`"))?;
            if self.show.iter().any(|s| s == name) {
                return Err(format!("chart.show: repeated measure `{name}`"));
            }
            if kind.replace(m.kind()).is_some_and(|k| k != m.kind()) {
                return Err("chart.show measures must have the same type".into());
            }
            if layout == Donut && !m.stackable() {
                return Err("donut needs a count or sum measure".into());
            }
            if opts["stacked"] == true && !m.stackable() {
                return Err("chart.stacked needs a count or sum measure".into());
            }
            self.show.push(name.into());
        }
        Ok(())
    }

    pub(super) fn show_is_filtered(&self, hidden: &BTreeSet<String>) -> bool {
        self.options.get("show").is_some() && self.show.iter().any(|name| hidden.contains(name))
    }

    pub(super) fn shown(&self, hidden: &BTreeSet<String>) -> Vec<&str> {
        self.show
            .iter()
            .filter(|s| !hidden.contains(*s))
            .map(String::as_str)
            .collect()
    }
    pub(super) fn readable(&self, hidden: &BTreeSet<String>) -> bool {
        self.show.is_empty() || !self.shown(hidden).is_empty()
    }
    pub(super) fn metadata(&self, out: &mut Value, hidden: &BTreeSet<String>) {
        if !matches!(self.layout, Table | Calendar) {
            let name = self.tile_layout();
            out["layout"] = json!(name);
            out["chart"] = self.options.clone();
            if out["chart"].is_null() {
                out["chart"] = json!({})
            }
            out["chart"]["show"] = json!(self.shown(hidden));
            out["currency_fields"] = json!(self.currencies);
        } else if self.layout == Table && !self.options.is_null() {
            out["chart"] = self.options.clone()
        }
    }
}
