//! Exercise the embedded CMS template on a real SQLite database: the review flow,
//! what the website's key may read and write, and the event capacity rule.
use crate::{documents_tests::workspace, test_support::who};
use basewright_core::{auth::Scope, handle, template_list, template_text, users};
use serde_json::{json, Value};

#[test]
fn cms_template_reviews_before_publishing_and_limits_the_site_key() {
    let gallery = template_list();
    assert!(gallery["items"].as_array().unwrap().iter().any(|t| t["id"] == "cms" && t["title"] == "Company website"));
    let t = workspace(&template_text("cms").unwrap());
    let app = &t.s.app;
    let db = &app.db;
    users::ensure(db).unwrap();
    for n in ["pat", "wendy", "agent"] {
        users::create(db, n, "a long password 1", Scope::Use).unwrap();
    }
    let publisher = who("pat", &["publisher"]);
    let writer = who("wendy", &["writer"]);
    let ai = who("agent", &["ai_writer"]);
    let site = who("website", &["site"]);
    // the public forms (`forms:` contact, register) create entries as this role
    let forms = who("forms", &["site_forms"]);
    let call = |actor, method: &str, path: &str, data: Value| {
        handle(db, &app.contract, actor, method, &format!("/api/v1/records/{path}"), &data.to_string())
            .map(|(_, row)| row)
            .map_err(|e| (e.0, e.1.to_string(), e.2))
    };
    let create = |actor, entity: &str, data| call(actor, "POST", entity, data).unwrap_or_else(|e| panic!("{entity}: {e:?}"))["id"].as_str().unwrap().to_owned();
    let items = |actor, path: &str| call(actor, "GET", path, Value::Null).map(|r| r["items"].as_array().unwrap().len()).unwrap_or(0);

    // an AI writer drafts; it cannot approve or publish, and cannot edit once in review
    let a = create(&ai, "Article", json!({"title":"Plain rules", "slug":"plain-rules", "body":"One step per sentence.", "excerpt":"Short rules."}));
    let art = format!("Article/{a}");
    assert!(call(&ai, "PATCH", &art, json!({"status":"In review"})).is_err(), "review needs an SEO description");
    call(&ai, "PATCH", &art, json!({"meta_description":"Five rules for clearer manuals."})).unwrap();
    call(&ai, "PATCH", &art, json!({"status":"In review"})).unwrap();
    assert!(call(&ai, "PATCH", &art, json!({"title":"Changed"})).is_err());
    assert!(call(&ai, "PATCH", &art, json!({"status":"Approved"})).is_err());
    assert!(call(&writer, "PATCH", &art, json!({"status":"Approved"})).is_err());
    assert_eq!(items(&site, "Article"), 0, "nothing in review reaches the site");
    assert_eq!(call(&publisher, "PATCH", &art, json!({"status":"Approved"})).unwrap()["approved_by"], "pat");
    call(&publisher, "PATCH", &art, json!({"status":"Published"})).unwrap();
    assert_eq!(items(&site, "Article?slug=plain-rules"), 1);
    assert!(call(&site, "PATCH", &art, json!({"title":"Defaced"})).is_err(), "the site key only reads");

    // slugs: format and uniqueness
    assert!(call(&writer, "POST", "Article", json!({"title":"x", "slug":"Not A Slug"})).is_err());
    assert!(call(&writer, "POST", "Article", json!({"title":"x", "slug":"plain-rules"})).is_err());
    let made = call(&writer, "POST", "Article", json!({"title":"Plain Rules"})).unwrap();
    assert_eq!(made["slug"], "plain-rules-2", "an empty slug is made from the title");

    // history: each save of an article keeps what it changed
    let h = basewright_core::history::list(db, &app.contract, &publisher, "Article", &a, "").map_err(|e| e.1.to_string()).unwrap();
    assert_eq!(h["enabled"], true);
    assert!(h["items"].as_array().unwrap().iter().any(|i| i["changes"]["meta_description"]["to"] == "Five rules for clearer manuals."));

    // a page needs a section; sections of a page in review are frozen for writers
    let p = create(&writer, "Page", json!({"title":"Home", "slug":"home", "kind":"Home", "meta_description":"Home page"}));
    let page = format!("Page/{p}");
    assert!(call(&writer, "PATCH", &page, json!({"status":"In review"})).is_err());
    create(&writer, "Section", json!({"page":p, "kind":"Hero", "heading":"Hello"}));
    call(&writer, "PATCH", &page, json!({"status":"In review"})).unwrap();
    assert!(call(&writer, "POST", "Section", json!({"page":p, "kind":"Text"})).is_err());
    assert_eq!(items(&site, &format!("Section?page={p}")), 0);
    call(&publisher, "PATCH", &page, json!({"status":"Published"})).unwrap();
    assert_eq!(items(&site, &format!("Section?page={p}")), 1);

    // events: the registration form signs up only for open events, up to capacity; nobody on the site reads sign-ups back
    let e = create(&publisher, "Event", json!({"title":"Workshop", "slug":"workshop", "region":"Malaysia", "starts_at":"2030-02-10T09:00:00+08:00", "capacity":1, "summary":"A day of practice."}));
    assert!(call(&forms, "POST", "Registration", json!({"event":e, "name":"A", "email":"a@example.com"})).is_err(), "draft event");
    call(&publisher, "PATCH", &format!("Event/{e}"), json!({"status":"Open"})).unwrap();
    assert!(call(&site, "POST", "Registration", json!({"event":e, "name":"A", "email":"a@example.com"})).is_err(), "the site key only reads");
    create(&forms, "Registration", json!({"event":e, "name":"A", "email":"a@example.com"}));
    let full = call(&forms, "POST", "Registration", json!({"event":e, "name":"B", "email":"b@example.com"})).unwrap_err();
    assert!(full.1.contains("full") || full.2.contains("full"), "{full:?}");
    assert_eq!(items(&site, "Registration"), 0);
    assert_eq!(items(&ai, "Registration"), 0, "personal data stays away from the AI writer");
    assert_eq!(items(&publisher, "Registration"), 1);

    // enquiries: the contact form writes, nobody on the site reads
    assert!(call(&site, "POST", "Enquiry", json!({"name":"Dana", "email":"dana@example.com", "message":"Hello"})).is_err());
    create(&forms, "Enquiry", json!({"name":"Dana", "email":"dana@example.com", "message":"Hello"}));
    assert_eq!(items(&site, "Enquiry"), 0);
    assert_eq!(items(&forms, "Enquiry"), 0);
    assert_eq!(items(&writer, "Enquiry"), 1);
    assert!(app.contract["forms"]["contact"]["run_as"] == "site_forms" && app.contract["forms"]["register"]["entity"] == "Registration");

    // tags and related articles are lists of links
    let tag = create(&writer, "Tag", json!({"name":"Plain language"}));
    call(&publisher, "PATCH", &art, json!({"status":"Draft"})).unwrap();
    let with_tags = call(&writer, "PATCH", &art, json!({"tags":[tag], "related_articles":[made["id"]]})).unwrap();
    assert_eq!(with_tags["tags"], json!([tag]));
    assert!(call(&writer, "PATCH", &art, json!({"tags":["no-such-tag"]})).is_err());

    // the hub (wiki): pages under a parent keep the editor's order, and the search box finds every word
    let top = create(&writer, "WikiPage", json!({"title":"Writing rules", "summary":"Rules", "body":"All the rules."}));
    let a1 = create(&writer, "WikiPage", json!({"title":"Short sentences", "parent":top, "summary":"Length", "body":"Keep each instruction under 20 words."}));
    let a2 = create(&writer, "WikiPage", json!({"title":"One step each", "parent":top, "summary":"Steps", "body":"Torque the bolt in its own sentence."}));
    let pos = |id: &str| call(&writer, "GET", &format!("WikiPage/{id}"), Value::Null).unwrap()["position"].as_i64().unwrap();
    assert!(pos(&a1) < pos(&a2), "a new page goes last under its parent");
    basewright_core::order::move_record(db, &app.contract, &writer, "WikiPage", &a2, r#"{"to":"first"}"#).map_err(|e| e.2).unwrap();
    assert!(pos(&a2) < pos(&a1));
    let hits = basewright_core::search::run(db, &app.contract, &writer, "q=bolt%20torque&match=words&entity=WikiPage").map_err(|e| e.2).unwrap();
    assert_eq!(hits["items"][0]["id"], json!(a2));
    assert_eq!(hits["items"][0]["match"]["field"], "body");
    assert_eq!(items(&site, "WikiPage"), 0, "drafts stay off the site");

    // images list widths for responsive pages, and drafts can be previewed on the site
    for (ent, f) in [("Article", "cover"), ("Article", "body_images"), ("Page", "og_image"), ("Section", "image"), ("Event", "image"), ("WikiPage", "body_images")] {
        assert_eq!(app.contract["entities"][ent]["fields"][f]["sizes"], json!([480, 960, 1600]), "{ent}.{f}");
    }
    for ent in ["Article", "Page", "WikiPage"] {
        assert!(app.contract["entities"][ent]["preview"]["path"].as_str().unwrap().contains("{slug}"));
    }
}
