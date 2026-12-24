//! `order:` on an entity: a hand-set order of records under each parent (wiki
//! pages). New records go last; `POST .../move` moves one among its siblings
//! through ordinary updates, numbering them again only when there is no gap.
use crate::documents_tests::{workspace, T};
use serde_json::{json, Value};

const WIKI: &str = r#"
basewright: 1
app: { name: wiki, title: Wiki }
roles:
  sales:   { title: Writer }
  manager: { title: Reader }
entities:
  Page:
    sort: position
    order: { field: position, within: parent }
    fields:
      title: { type: text, required: true }
      position: { type: number, index: true }
      parent: { type: ref, entity: Page }
    access:
      - { roles: [sales], allow: [all] }
      - { roles: [manager], allow: [read] }
"#;

fn page(t: &mut T, title: &str, parent: Option<&str>) -> String {
    let sales = t.sales.clone();
    let mut b = json!({"title": title});
    if let Some(p) = parent {
        b["parent"] = json!(p);
    }
    let (c, r) = t.json(&sales, "POST", "/api/v1/records/Page", b);
    assert_eq!(c, 201, "{r}");
    r["id"].as_str().unwrap().to_string()
}

fn titles(t: &mut T, parent: &str) -> Vec<String> {
    let sales = t.sales.clone();
    let (c, r) = t.json(&sales, "GET", &format!("/api/v1/records/Page?parent={parent}"), Value::Null);
    assert_eq!(c, 200, "{r}");
    r["items"].as_array().unwrap().iter().map(|p| p["title"].as_str().unwrap().to_string()).collect()
}

fn mv(t: &mut T, key: &str, id: &str, body: Value) -> (u16, Value) {
    t.json(key, "POST", &format!("/api/v1/records/Page/{id}/move"), body)
}

#[test]
fn pages_keep_a_hand_set_order_under_each_parent() {
    let mut t = workspace(WIKI);
    let sales = t.sales.clone();
    let root = page(&mut t, "Guide", None);
    let a = page(&mut t, "A", Some(&root));
    let b = page(&mut t, "B", Some(&root));
    let c = page(&mut t, "C", Some(&root));
    // new pages go last, numbered from the parent's siblings only
    assert_eq!(titles(&mut t, &root), ["A", "B", "C"]);
    let (_, rec) = t.json(&sales, "GET", &format!("/api/v1/records/Page/{a}"), Value::Null);
    assert_eq!(rec["position"], json!(10));

    let (code, r) = mv(&mut t, &sales, &c, json!({"to": "up"}));
    assert_eq!(code, 200, "{r}");
    assert_eq!(titles(&mut t, &root), ["A", "C", "B"]);
    assert_eq!(r["renumbered"], json!(false));
    mv(&mut t, &sales, &b, json!({"to": "first"}));
    assert_eq!(titles(&mut t, &root), ["B", "A", "C"]);
    mv(&mut t, &sales, &b, json!({"after": c}));
    assert_eq!(titles(&mut t, &root), ["A", "C", "B"]);
    mv(&mut t, &sales, &b, json!({"before": a}));
    assert_eq!(titles(&mut t, &root), ["B", "A", "C"]);
    // squeeze until there is no gap: the siblings are numbered again
    let mut renumbered = false;
    for _ in 0..4 {
        let (_, r) = mv(&mut t, &sales, &c, json!({"before": a}));
        renumbered |= r["renumbered"] == json!(true);
        let (_, r) = mv(&mut t, &sales, &a, json!({"before": c}));
        renumbered |= r["renumbered"] == json!(true);
    }
    assert!(renumbered);
    assert_eq!(titles(&mut t, &root), ["B", "A", "C"]);
    let (_, rec) = t.json(&sales, "GET", &format!("/api/v1/records/Page/{b}"), Value::Null);
    assert_eq!(rec["position"], json!(10));
    // the top of the list stays the top; the root page is alone at its level
    let (code, _) = mv(&mut t, &sales, &b, json!({"to": "up"}));
    assert_eq!(code, 200);
    assert_eq!(titles(&mut t, &root), ["B", "A", "C"]);
}

#[test]
fn moves_are_checked_like_updates() {
    let mut t = workspace(WIKI);
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    let root = page(&mut t, "Guide", None);
    let other = page(&mut t, "Other", None);
    let a = page(&mut t, "A", Some(&root));
    let b = page(&mut t, "B", Some(&root));
    let x = page(&mut t, "X", Some(&other));
    // a reader may not move
    assert_eq!(mv(&mut t, &manager, &b, json!({"to": "first"})).0, 403);
    assert_eq!(titles(&mut t, &root), ["A", "B"]);
    // only among siblings, and one instruction at a time
    assert_eq!(mv(&mut t, &sales, &a, json!({"before": x})).0, 422);
    assert_eq!(mv(&mut t, &sales, &a, json!({"to": "sideways"})).0, 400);
    assert_eq!(mv(&mut t, &sales, &a, json!({"before": a})).0, 400);
    assert_eq!(mv(&mut t, &sales, "0123456789abcdef012345", json!({"to": "up"})).0, 404);
}

#[test]
fn a_move_requires_readable_order_fields_on_every_sibling() {
    let contract = WIKI.replace(
        "- { roles: [manager], allow: [read] }",
        r#"- { roles: [manager], allow: [read], fields: [title, parent] }
      - { roles: [manager], allow: [read], where: "title != 'B'" }
      - { roles: [manager], allow: [update] }"#,
    );
    let mut t = workspace(&contract);
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    let parent = page(&mut t, "Guide", None);
    let a = page(&mut t, "A", Some(&parent));
    let b = page(&mut t, "B", Some(&parent));
    assert_eq!(mv(&mut t, &manager, &b, json!({"to": "first"})).0, 403);
    assert_eq!(mv(&mut t, &manager, &a, json!({"to": "last"})).0, 403);
    assert_eq!(titles(&mut t, &parent), ["A", "B"]);
    assert_eq!(mv(&mut t, &sales, &a, json!({"to": "last"})).0, 200);
    assert_eq!(titles(&mut t, &parent), ["B", "A"]);
}

#[test]
fn order_needs_a_number_field() {
    let bad = WIKI.replace("order: { field: position, within: parent }", "order: { field: title }");
    let err = format!("{:?}", basewright_core::changes::parse_and_check(&bad).unwrap_err());
    assert!(err.contains("must be a number field"), "{err}");
}
