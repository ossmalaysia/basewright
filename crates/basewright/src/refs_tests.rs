//! `type: refs`: a list of links to records of one entity (an article's tags,
//! its related articles). Each id must exist; the order is kept and repeats
//! dropped; `?tags=<id>` finds the records that list it; labels name them; a
//! record still listed cannot be deleted; a `related:` section can go through it.
use crate::documents_tests::workspace;
use serde_json::{json, Value};

const BLOG: &str = r#"
basewright: 1
app: { name: blog, title: Blog }
roles:
  writer: { title: Writer }
entities:
  Tag:
    label: name
    fields:
      name: { type: text, required: true }
    related:
      articles: { title: Articles, entity: Article, via: tags }
    access:
      - { roles: [writer], allow: [all] }
  Article:
    label: title
    history: true
    fields:
      title: { type: text, required: true }
      tags: { type: refs, entity: Tag, max: 3 }
      see_also: { type: refs, entity: Article }
    access:
      - { roles: [writer], allow: [all] }
"#;

#[test]
fn a_refs_field_holds_a_list_of_links() {
    let mut t = workspace(BLOG);
    let k = t.admin.clone();
    let tag = |t: &mut crate::documents_tests::T, n: &str| t.json(&k, "POST", "/api/v1/records/Tag", json!({"name": n})).1["id"].as_str().unwrap().to_string();
    let (a, b, c, d) = (tag(&mut t, "STE"), tag(&mut t, "Writing"), tag(&mut t, "AI"), tag(&mut t, "Spare"));
    let (code, art) = t.json(&k, "POST", "/api/v1/records/Article", json!({"title": "One", "tags": [a, b, a]}));
    assert_eq!(code, 201, "{art}");
    assert_eq!(art["tags"], json!([a, b]), "order kept, repeat dropped");
    let id = art["id"].as_str().unwrap().to_string();

    // refusals: not a list, an id that does not exist, more than max
    for (body, want) in [(json!({"title": "x", "tags": a}), "list of record ids"), (json!({"title": "x", "tags": ["nope"]}), "existing Tag"), (json!({"title": "x", "tags": [a, b, c, d]}), "at most 3")] {
        let (code, e) = t.json(&k, "POST", "/api/v1/records/Article", body);
        assert_eq!(code, 422, "{e}");
        assert!(e["error"]["message"].as_str().unwrap().contains(want), "{want}: {e}");
    }

    // a second article; filters find records that list a tag, or none
    let (_, two) = t.json(&k, "POST", "/api/v1/records/Article", json!({"title": "Two", "tags": [b], "see_also": [id]}));
    let titles = |v: &Value| v["items"].as_array().unwrap().iter().map(|r| r["title"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(titles(&t.json(&k, "GET", &format!("/api/v1/records/Article?tags={a}"), Value::Null).1), vec!["One"]);
    let mut both = titles(&t.json(&k, "GET", &format!("/api/v1/records/Article?tags={b}"), Value::Null).1);
    both.sort();
    assert_eq!(both, vec!["One", "Two"]);
    assert!(titles(&t.json(&k, "GET", &format!("/api/v1/records/Article?tags={c}"), Value::Null).1).is_empty());

    // labels name every listed record
    let (_, l) = t.json(&k, "GET", &format!("/api/v1/records/Article/{id}?labels=1"), Value::Null);
    assert_eq!((l["_labels"]["Tag"][&a].as_str(), l["_labels"]["Tag"][&b].as_str()), (Some("STE"), Some("Writing")), "{l}");

    // the tag's page lists its articles
    let (code, rel) = t.json(&k, "GET", &format!("/api/v1/records/Tag/{b}/related"), Value::Null);
    assert_eq!(code, 200, "{rel}");
    assert_eq!(rel["sections"][0]["total"], 2, "{rel}");

    // a listed tag cannot be deleted; once no article lists it, it can
    let (code, e) = t.json(&k, "DELETE", &format!("/api/v1/records/Tag/{a}"), Value::Null);
    assert_eq!((code, e["error"]["code"].as_str()), (409, Some("in_use")), "{e}");
    let (code, _) = t.json(&k, "PATCH", &format!("/api/v1/records/Article/{id}"), json!({"tags": [b]}));
    assert_eq!(code, 200);
    assert!((200..300).contains(&t.json(&k, "DELETE", &format!("/api/v1/records/Tag/{a}"), Value::Null).0));
    let (code, art2) = t.json(&k, "PATCH", &format!("/api/v1/records/Article/{}", two["id"].as_str().unwrap()), json!({"tags": []}));
    assert_eq!((code, &art2["tags"]), (200, &json!([])));
    assert_eq!(titles(&t.json(&k, "GET", "/api/v1/records/Article?tags=", Value::Null).1), vec!["Two"]);
}

#[test]
fn refs_options_are_checked() {
    let bad = |from: &str, to: &str| basewright_core::changes::parse_and_check(&BLOG.replace(from, to)).err().map(|e| format!("{e:?}")).unwrap_or_default();
    assert!(bad("entity: Tag, max: 3", "entity: Nope").contains("refs to unknown entity"));
    assert!(bad("max: 3", "max: 0").contains("1 to 50"));
    assert!(bad("max: 3", "unique: true").contains("not for a refs field"));
}
