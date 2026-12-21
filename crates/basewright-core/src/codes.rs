//! A short code made from a name: the `code:` option of a unique text field.
//!
//! ```yaml
//! customer_code: { type: text, unique: true, code: { from: name, length: 3, drop: [SDN, BHD] } }
//! ```
//!
//! On create, a code left empty is filled with the first free code for the
//! `from` field (`basewright_expr::exact_code_candidates`: initials, then more
//! letters, exactly `length` long, the trailing `drop` words left off; a taken
//! one gets 2, 3, ...). A code a person typed is kept as typed; when it is
//! taken, the refusal names the next free one for the record's name. The
//! length and the words are the contract's, so each app sets its own.
//!
//! `style: slug` makes a web address part instead (`code: { from: title, style: slug }`):
//! the name in lowercase ASCII letters and digits, words joined by `-`,
//! accents taken off, cut at a word boundary to at most `length` characters
//! (default 80, 10 to 200), the `drop` words left out wherever they are. A
//! taken slug gets `-2`, `-3`, ... A name with no letters or digits gives
//! nothing, and the field is left empty for the writer to fill.
use crate::db::Db as Connection;
use serde_json::{Map, Value};

/// The `code:` option of a field: (from, length, drop, slug style).
fn option(fdef: &Value) -> Option<(&str, usize, Vec<String>, bool)> {
    let c = fdef.get("code")?;
    let from = c.get("from")?.as_str()?;
    let slug = c.get("style").and_then(|s| s.as_str()) == Some("slug");
    let len = match c.get("length").and_then(|l| l.as_u64()) {
        Some(l) => l as usize,
        None if slug => SLUG_LENGTH,
        None => return None,
    };
    let drop = c.get("drop").and_then(|d| d.as_array()).map(|a| a.iter().filter_map(|w| w.as_str().map(String::from)).collect()).unwrap_or_default();
    Some((from, len, drop, slug))
}

const SLUG_LENGTH: usize = 80;
const SLUG_TRIES: usize = 50;

/// A letter without its accent, for the common Latin ones; anything else is kept as is.
fn plain(c: char) -> &'static str {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => "a",
        'æ' => "ae",
        'ç' | 'č' | 'ć' => "c",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' => "e",
        'ì' | 'í' | 'î' | 'ï' | 'ī' => "i",
        'ñ' | 'ń' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => "o",
        'ù' | 'ú' | 'û' | 'ü' | 'ū' => "u",
        'ý' | 'ÿ' => "y",
        'ß' => "ss",
        'š' | 'ś' => "s",
        'ž' | 'ź' | 'ż' => "z",
        'ł' => "l",
        _ => "",
    }
}

/// The slug for a name: lowercase words of ASCII letters and digits joined by `-`.
pub fn slug_of(name: &str, max: usize, drop: &[String]) -> String {
    let mut text = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            text.push(c);
        } else if c == '\'' || c == '\u{2019}' {
            // don't -> dont
        } else if !plain(c).is_empty() {
            text.push_str(plain(c));
        } else {
            text.push(' ');
        }
    }
    let dropped: Vec<String> = drop.iter().map(|w| w.to_lowercase()).collect();
    let mut out = String::new();
    for w in text.split_whitespace().filter(|w| !dropped.contains(&w.to_string())) {
        let next = if out.is_empty() { w.len() } else { out.len() + 1 + w.len() };
        if next > max {
            if out.is_empty() {
                out.push_str(&w[..max]);
            }
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(w);
    }
    out
}

/// The slugs tried in order: the slug, then `-2`, `-3`, ... within the length.
fn slug_candidates(name: &str, max: usize, drop: &[String]) -> Vec<String> {
    let base = slug_of(name, max, drop);
    if base.is_empty() {
        return vec![];
    }
    let mut out = vec![base.clone()];
    for n in 2..=SLUG_TRIES {
        let tail = format!("-{}", n);
        let mut b = slug_of(name, max.saturating_sub(tail.len()), drop);
        if b.is_empty() {
            b = base.chars().take(max.saturating_sub(tail.len())).collect();
        }
        out.push(format!("{}{}", b.trim_end_matches('-'), tail));
    }
    out
}

/// Contract checks for every `code:` option.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        for (fname, fdef) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
            let Some(c) = fdef.get("code") else { continue };
            let at = format!("{}.fields.{}.code", ename, fname);
            if !c.is_object() {
                errs.push(format!("{}: must be a map, e.g. {{ from: name, length: 3, drop: [SDN, BHD] }}", at));
                continue;
            }
            if fdef.get("type").and_then(|t| t.as_str()).unwrap_or("text") != "text" {
                errs.push(format!("{}: only a `text` field can be made into a code", at));
            }
            if fdef.get("unique").and_then(|u| u.as_bool()) != Some(true) {
                errs.push(format!("{}: mark {}.{} `unique: true`, so two records made at once cannot keep the same code", at, ename, fname));
            }
            if fdef.get("default").is_some() || fdef.get("numbering").is_some() {
                errs.push(format!("{}: a code field cannot also have a `default` or `numbering`", at));
            }
            match c.get("from").and_then(|f| f.as_str()) {
                None => errs.push(format!("{}.from: name the text field the code is made from, e.g. `from: name`", at)),
                Some(f) if f == fname => errs.push(format!("{}.from: the code cannot be made from itself", at)),
                Some(f) => match edef.pointer(&format!("/fields/{}", f)) {
                    Some(d) if d.get("type").and_then(|t| t.as_str()).unwrap_or("text") == "text" => {}
                    _ => errs.push(format!("{}.from: `{}` is not a stored text field of {}", at, f, ename)),
                },
            }
            let slug = match c.get("style") {
                None => false,
                Some(v) if v.as_str() == Some("slug") => true,
                Some(v) if v.as_str() == Some("code") => false,
                Some(_) => {
                    errs.push(format!("{}.style: `code` (the default: short capital codes) or `slug` (a web address part made from the name)", at));
                    false
                }
            };
            if slug {
                if c.get("length").is_some_and(|l| !l.as_u64().is_some_and(|l| (10..=200).contains(&l))) {
                    errs.push(format!("{}.length: for a slug, the longest it may be, a whole number from 10 to 200 (default 80)", at));
                }
            } else if !c.get("length").and_then(|l| l.as_u64()).is_some_and(|l| (2..=20).contains(&l)) {
                errs.push(format!("{}.length: a whole number from 2 to 20, the length of every code it makes", at));
            }
            if let Some(d) = c.get("drop") {
                if !d.as_array().is_some_and(|a| a.iter().all(|w| w.as_str().is_some_and(|s| !s.trim().is_empty() && s.chars().all(|ch| ch.is_ascii_alphanumeric())))) {
                    errs.push(format!("{}.drop: a list of words (letters and digits) left off the end of the name, e.g. [SDN, BHD]", at));
                }
            }
            for k in c.as_object().into_iter().flatten().map(|(k, _)| k) {
                if !["from", "length", "drop", "style"].contains(&k.as_str()) {
                    errs.push(format!("{}: `{}` is not an option; use from, length, drop and style", at, k));
                }
            }
        }
    }
    errs
}

/// The first free code for `name` under the field's option, or `None` when
/// the first tries are all taken.
fn first_free(db: &Connection, ent: &str, field: &str, name: &str, len: usize, drop: &[String], slug: bool) -> Option<String> {
    let tries = if slug { slug_candidates(name, len, drop) } else { basewright_expr::exact_code_candidates(name, len, drop) };
    if tries.is_empty() {
        return None;
    }
    let col = db.data_field(field);
    let marks: Vec<String> = (1..=tries.len()).map(|i| format!("?{}", i)).collect();
    let sql = format!("SELECT DISTINCT {} FROM \"{}\" WHERE {} IN ({})", col, ent, col, marks.join(", "));
    let params: Vec<crate::db::Param> = tries.iter().cloned().map(crate::db::Param::Text).collect();
    let taken: Vec<String> = match db.prepare(&sql) {
        Ok(mut st) => st.query_map(crate::db::Params(params), |r| r.get::<_, String>(0)).map(|rows| rows.flatten().collect()).unwrap_or_default(),
        Err(_) => return None,
    };
    tries.into_iter().find(|c| !taken.contains(c))
}

fn empty(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        _ => false,
    }
}

/// On create: fills each empty code field from its `from` field, before the
/// values are checked. Refused when every code tried for the name is taken.
pub fn fill(db: &Connection, ent: &str, edef: &Value, input: &mut Map<String, Value>) -> Result<(), crate::ApiErr> {
    for (fname, fdef) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
        let Some((from, len, drop, slug)) = option(fdef) else { continue };
        if !empty(input.get(fname)) {
            continue;
        }
        let Some(name) = input.get(from).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) else { continue };
        if slug && slug_of(name, len, &drop).is_empty() {
            continue; // nothing to make a slug from: the writer types one
        }
        match first_free(db, ent, fname, name, len, &drop, slug) {
            Some(code) => {
                input.insert(fname.clone(), Value::String(code));
            }
            None => {
                return Err((422, "no_free_code", format!("{}: every code tried for {} is taken; type a free one", crate::label(fname, fdef), name.trim()), Some(fname.clone())));
            }
        }
    }
    Ok(())
}

/// For a refusal on a taken code: " The next free code for <name> is XYZ."
pub fn next_free_note(db: &Connection, ent: &str, fname: &str, fdef: &Value, data: &Map<String, Value>) -> String {
    let Some((from, len, drop, slug)) = option(fdef) else { return String::new() };
    let Some(name) = data.get(from).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) else { return String::new() };
    match first_free(db, ent, fname, name, len, &drop, slug) {
        Some(c) => format!(". The next free code for {} is {}", name.trim(), c),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_contract_check_names_each_mistake() {
        let with = |f: Value| json!({"entities": {"Customer": {"fields": {"name": {"type": "text"}, "n": {"type": "number"}, "code": f}}}});
        assert!(check(&with(json!({"type": "text", "unique": true, "code": {"from": "name", "length": 3, "drop": ["SDN", "BHD"]}}))).is_empty());
        let errs = |f: Value| check(&with(f)).join("\n");
        assert!(errs(json!({"type": "text", "code": {"from": "name", "length": 3}})).contains("unique: true"));
        assert!(errs(json!({"type": "text", "unique": true, "code": {"from": "n", "length": 3}})).contains("not a stored text field"));
        assert!(errs(json!({"type": "text", "unique": true, "code": {"from": "name", "length": 1}})).contains("from 2 to 20"));
        assert!(errs(json!({"type": "text", "unique": true, "code": {"from": "name", "length": 3, "drop": ["SDN BHD"]}})).contains("drop"));
        assert!(errs(json!({"type": "text", "unique": true, "code": {"from": "name", "length": 3, "max": 4}})).contains("`max` is not an option"));
        assert!(errs(json!({"type": "number", "unique": true, "code": {"from": "name", "length": 3}})).contains("only a `text` field"));
        assert!(check(&with(json!({"type": "text", "unique": true, "code": {"from": "name", "style": "slug"}}))).is_empty());
        assert!(errs(json!({"type": "text", "unique": true, "code": {"from": "name", "style": "slug", "length": 5}})).contains("from 10 to 200"));
        assert!(errs(json!({"type": "text", "unique": true, "code": {"from": "name", "style": "kebab"}})).contains("`slug`"));
    }

    #[test]
    fn slugs_are_lowercase_words_cut_at_a_word() {
        assert_eq!(slug_of("Five Plain-English Rules for Manuals!", 80, &[]), "five-plain-english-rules-for-manuals");
        assert_eq!(slug_of("Café à la crème: don't panic", 80, &[]), "cafe-a-la-creme-dont-panic");
        assert_eq!(slug_of("The quick brown fox jumps", 15, &[]), "the-quick-brown");
        assert_eq!(slug_of("A guide to the S1000D standard", 80, &["a".into(), "the".into(), "to".into()]), "guide-s1000d-standard");
        assert_eq!(slug_of("简体中文", 80, &[]), "");
        assert_eq!(slug_of("Supercalifragilisticexpialidocious", 10, &[]), "supercalif");
        let c = slug_candidates("Plain rules", 80, &[]);
        assert_eq!(&c[..3], &["plain-rules".to_string(), "plain-rules-2".to_string(), "plain-rules-3".to_string()]);
        assert!(slug_candidates("abcdefghij klmnop", 12, &[]).iter().all(|s| s.len() <= 12));
    }
}
