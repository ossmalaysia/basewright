use super::*;
use crate::app_file::Sink;
use crate::auth;
use crate::db::test_sqlite::Sqlite;
use crate::files::FileStore;
use std::collections::BTreeMap;
use std::rc::Rc;

const APP: &str = "
app: {name: shop, title: Corner shop, timezone: \"+08:00\"}
entities:
  Customer:
    fields:
      name: {type: text, required: true}
      photo: {type: file}
  Order:
    fields:
      total: {type: money}
  Unused:
    fields:
      name: {type: text}
";
/// 29 December 2026, 13:00 in the app's time zone.
const NOW: u64 = 1_798_520_400_000;

#[derive(Default)]
struct Files(RefCell<BTreeMap<String, Vec<u8>>>);
impl FileStore for Files {
    fn put(&self, id: &str, bytes: &[u8]) -> Result<(), String> {
        self.0.borrow_mut().insert(id.into(), bytes.into());
        Ok(())
    }
    fn get(&self, id: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.0.borrow().get(id).cloned())
    }
    fn delete(&self, id: &str) -> Result<(), String> {
        self.0.borrow_mut().remove(id);
        Ok(())
    }
}

#[derive(Default)]
struct Members(BTreeMap<String, Vec<u8>>);
impl Sink for Members {
    fn member(&mut self, name: &str, bytes: &[u8]) -> Result<(), String> {
        self.0.insert(name.into(), bytes.into());
        Ok(())
    }
}

/// The second bucket, and the host that carries the steps out.
#[derive(Default)]
struct Bucket {
    objects: BTreeMap<String, Vec<u8>>,
    list: Vec<Kept>,
    copies: usize,
}
impl Bucket {
    /// Until nothing is due. `between` runs before each step is noted.
    fn work(&mut self, app: &App, files: &Files, now: u64, mut between: impl FnMut(&App, usize)) {
        assert!(start(&app.db, &app.contract, now).unwrap());
        for n in 0..10_000 {
            let step = step(&app.db, &app.contract, now).unwrap();
            between(app, n);
            match step {
                Step::Idle => return rest(&app.db).unwrap(),
                Step::Put { key, bytes, then } => {
                    self.objects.insert(key, bytes);
                    done(&app.db, then).unwrap();
                }
                Step::Look => looked(&app.db, &self.objects.iter().filter_map(|(k, v)| Some((k.strip_prefix("files/")?.to_string(), v.len() as i64))).collect()).unwrap(),
                Step::Copy { id } => {
                    self.copies += 1;
                    let bytes = files.get(&id).unwrap();
                    if sound(&app.db, &id, bytes.as_deref()).unwrap() {
                        let bytes = bytes.unwrap();
                        self.objects.insert(format!("files/{id}"), bytes.clone());
                        copied(&app.db, &id, &bytes).unwrap();
                    }
                }
                Step::Finish { key, bytes, facts } => {
                    self.objects.insert(key, bytes);
                    finished(&app.db, &facts, now + 5000).unwrap();
                    self.list.push(facts);
                }
            }
        }
        panic!("the backup never ends");
    }
    fn manifest(&self, name: &str) -> Value {
        serde_json::from_slice(&self.objects[&format!("manifests/{name}.json")]).unwrap()
    }
    /// The backup as the members of a `.basewright` file.
    fn members(&self, name: &str) -> BTreeMap<String, Vec<u8>> {
        let m = self.manifest(name);
        let mut out = BTreeMap::from([("manifest.json".to_string(), self.objects[&format!("manifests/{name}.json")].clone())]);
        out.insert("contract.yaml".into(), self.objects[&format!("backups/{name}/contract.yaml")].clone());
        for (n, p) in m["parts"].as_array().unwrap().iter().enumerate() {
            let bytes = &self.objects[&format!("backups/{name}/parts/{n:06}.jsonl")];
            assert_eq!((p["sha256"].as_str().unwrap(), p["size"].as_u64().unwrap()), (sha(bytes).as_str(), bytes.len() as u64));
            out.insert(format!("parts/{n:06}.jsonl"), bytes.clone());
        }
        for id in rows(&out, FILES).iter().map(|l| serde_json::from_str::<Value>(l).unwrap()[0].as_str().unwrap().to_string()) {
            out.insert(format!("files/{id}"), self.objects[&format!("files/{id}")].clone());
        }
        out
    }
}

/// All rows of a table in a file, whatever parts they are in.
fn rows(members: &BTreeMap<String, Vec<u8>>, table: &str) -> Vec<String> {
    let m: Value = serde_json::from_slice(&members["manifest.json"]).unwrap();
    m["parts"].as_array().unwrap().iter().enumerate().filter(|(_, p)| p["table"] == table)
        .flat_map(|(n, _)| std::str::from_utf8(&members[&format!("parts/{n:06}.jsonl")]).unwrap().lines().skip(1).map(String::from).collect::<Vec<_>>()).collect()
}

fn app(contract: Option<&str>) -> (App, Rc<Files>) {
    crate::set_time(Some(NOW));
    configure(Some(Settings { minute: 60, keep: 3 }));
    set_listed(Ok(vec![]));
    let db = Connection::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    for ensure in [changes::ensure, crate::users::ensure, auth::ensure, crate::oauth::ensure, crate::push::ensure] {
        ensure(&db).unwrap();
    }
    let parsed = contract.map_or(Value::Null, |y| changes::parse_and_check(y).unwrap());
    crate::ensure_tables(&db, &parsed).unwrap();
    if let Some(yaml) = contract {
        changes::record_version(&db, yaml, "ann", None, "first").unwrap();
        db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES ('ann', 'owner', '', 'secret', 1, 'then'), ('bob', 'use', '', 'x', 1, 'then')", []).unwrap();
    }
    let files = Rc::new(Files::default());
    (App { db, contract: parsed, contract_path: String::new(), files: Some(files.clone()), throttle: Default::default() }, files)
}

fn add(app: &App, entity: &str, id: &str, data: Value) {
    app.db.execute(&format!("INSERT INTO \"{entity}\" (id, data, version, created_at, updated_at) VALUES (?1, ?2, 1, 'then', 'then')"), params![id, data.to_string()]).unwrap();
}
fn attach(app: &App, files: &Files, id: &str, bytes: &[u8]) {
    app.db.execute("INSERT INTO _files (id, name, mime, size, sha256, uploaded_by, created_at, entity, record_id, field) VALUES (?1, 'a', 'text/plain', ?2, ?3, 'bob', 'then', 'Customer', 'c1', 'photo')", params![id, bytes.len(), sha(bytes)]).unwrap();
    files.put(id, bytes).unwrap();
}
fn shop() -> (App, Rc<Files>) {
    let (app, files) = app(Some(APP));
    for n in 1..=4500 {
        add(&app, "Customer", &format!("c{n}"), json!({"name": format!("Zoë \"{n}\"\u{2028}\n")}));
    }
    // each nearly a part of its own
    for n in 1..=3 {
        add(&app, "Order", &format!("o{n}"), json!({"total": n, "note": "x".repeat(700_000)}));
    }
    attach(&app, &files, "f1", b"one");
    attach(&app, &files, "f2", &[0, 255, 7]);
    (app, files)
}
fn exported(app: &App) -> BTreeMap<String, Vec<u8>> {
    let mut out = Members::default();
    app_file::export(app, &mut out).unwrap();
    out.0
}
fn leftovers(app: &App) -> i64 {
    app.db.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name GLOB '_backup_*' AND name NOT IN ('_backup_meta', '_backup_files') AND name NOT GLOB 'sqlite_*'", [], |r| r.get(0)).unwrap()
}

/// Everything in the file but the manifest's own name and times, and where one part ends.
fn assert_same(backup: &BTreeMap<String, Vec<u8>>, export: &BTreeMap<String, Vec<u8>>) {
    let m = |f: &BTreeMap<String, Vec<u8>>| serde_json::from_slice::<Value>(&f["manifest.json"]).unwrap();
    let (a, b) = (m(backup), m(export));
    for key in ["format", "format_version", "engine", "app", "contract_sha256", "records", "files", "largest_row", "people", "warnings"] {
        assert_eq!(a[key], b[key], "{key}");
    }
    let tables = |m: &Value| -> Vec<String> {
        let mut t: Vec<String> = m["parts"].as_array().unwrap().iter().map(|p| p["table"].as_str().unwrap().to_string()).collect();
        t.dedup();
        t
    };
    assert_eq!(tables(&a), tables(&b));
    for t in tables(&a) {
        assert!(rows(backup, &t) == rows(export, &t), "{t} differs");
    }
    let bytes = |f: &BTreeMap<String, Vec<u8>>| f.iter().filter(|(k, _)| k.starts_with("files/")).map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>();
    assert_eq!(bytes(backup), bytes(export));
}

#[test]
fn a_backup_is_the_app_at_the_moment_it_began_whatever_people_do_meanwhile() {
    let (app, files) = shop();
    let before = exported(&app);
    let mut bucket = Bucket::default();
    bucket.work(&app, &files, NOW, |app, n| {
        let run = |sql: &str| app.db.execute(sql, []).unwrap();
        // rows that were copied already and rows that still wait are changed, taken out and added,
        // and a new row takes the place of the last one, which SQLite then numbers the same
        run(&format!("UPDATE Customer SET data = '{{\"name\":\"changed {n}\"}}', version = version + 1 WHERE id IN ('c1', 'c{}', 'c4400')", n * 700 + 5));
        run(&format!("DELETE FROM Customer WHERE id IN ('c{}', 'c4500')", 4000 - n));
        run(&format!("INSERT INTO Customer (id, data) VALUES ('new{n}', '{{}}')"));
        run(&format!("INSERT INTO Customer (id, data) VALUES ('new{n}', '{{}}') ON CONFLICT (id) DO UPDATE SET version = 9"));
        run("UPDATE \"Order\" SET data = '{}'");
        run(&format!("INSERT INTO Unused (id, data) VALUES ('u{n}', '{{}}')"));
        run(&format!("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES ('p{n}', 'use', '', 'x', 1, 'now')"));
        run("UPDATE _users SET role = 'owner' WHERE name = 'bob'");
        run("UPDATE _files SET detached_at = 'now' WHERE id = 'f2'");
    });
    let name = &bucket.list[0].name;
    assert!(name.starts_with("2026-12-29T050000Z-"), "{name}");
    assert_same(&bucket.members(name), &before);
    let facts = &bucket.list[0];
    assert_eq!((facts.records, facts.files), (4503, 2));
    assert!(bucket.manifest(name)["parts"].as_array().unwrap().iter().filter(|p| p["table"] == "Order").count() == 3, "large rows get parts of their own");
    assert_eq!(leftovers(&app), 0);
    // and the app itself kept every change
    assert_eq!(app.db.query_row("SELECT version FROM Customer WHERE id = 'c4400'", [], |r| r.get::<_, i64>(0)).unwrap(), 1 + bucket.steps_seen(&app));
}
impl Bucket {
    fn steps_seen(&self, app: &App) -> i64 {
        app.db.query_row("SELECT COUNT(*) FROM Unused", [], |r| r.get(0)).unwrap()
    }
}

#[test]
fn a_backup_goes_into_an_empty_app() {
    let (from, files) = shop();
    let mut bucket = Bucket::default();
    bucket.work(&from, &files, NOW, |_, _| {});
    let members = bucket.members(&bucket.list[0].name);

    let (mut to, stored) = app(None);
    let call = |app: &mut App, method: &str, path: &str, body: &str| crate::route(app, &auth::dev_actor(), method, &format!("/api/v1/app-import{path}"), body).unwrap().1;
    let text = |name: &str| std::str::from_utf8(&members[name]).unwrap();
    call(&mut to, "POST", "", &json!({"manifest": bucket.manifest(&bucket.list[0].name), "contract": text("contract.yaml")}).to_string());
    for name in members.keys().filter(|n| n.starts_with("parts/")) {
        call(&mut to, "PUT", &format!("/parts/{}", name[6..12].parse::<usize>().unwrap()), text(name));
    }
    for (name, bytes) in members.iter().filter(|(n, _)| n.starts_with("files/")) {
        app_file::put_file(&to, &auth::dev_actor(), &name[6..], bytes).unwrap();
    }
    call(&mut to, "POST", "/finish", "");
    let (a, b) = (exported(&from), exported(&to));
    for t in ["Customer", "Order", "_files", FILES, "_contract_versions"] {
        assert!(rows(&a, t) == rows(&b, t), "{t} differs");
    }
    assert_eq!(*stored.0.borrow(), *files.0.borrow());
}

#[test]
fn one_that_broke_off_goes_on_and_a_failure_is_told() {
    let (app, files) = shop();
    let before = exported(&app);
    // the same piece comes again until it is noted, and a failure waits longer each time
    let mut now = NOW;
    let mut first = vec![];
    let mut bucket = Bucket::default();
    for (n, minutes) in [1, 5, 15, 30, 60, 60].into_iter().enumerate() {
        assert!(start(&app.db, &app.contract, now).unwrap());
        let Step::Put { key, bytes, then } = step(&app.db, &app.contract, now).unwrap() else { panic!("a piece") };
        if n == 0 {
            bucket.objects.insert(key, bytes);
            done(&app.db, then).unwrap();
        } else {
            first.push(bytes);
        }
        app.db.execute("DELETE FROM Customer WHERE id = ?1", params![format!("c{}", n + 1)]).unwrap();
        if n == 3 {
            // no word at all: the host crashed
            assert!(!start(&app.db, &app.contract, now).unwrap());
        } else {
            failed(&app.db, "no answer", now).unwrap();
        }
        assert!(!start(&app.db, &app.contract, now + minutes * 60_000 - 1).unwrap());
        now += minutes * 60_000;
        assert_eq!(next_due(&app.db, &app.contract), Some(now));
    }
    assert!(first.windows(2).all(|w| w[0] == w[1]));
    let told = |app: &App| -> Vec<(String, String)> {
        app.db.prepare("SELECT \"user\", title FROM _notifications ORDER BY created_at").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
    };
    assert_eq!(told(&app), [("ann".to_string(), "Backup failed".to_string())]);
    bucket.work(&app, &files, now, |_, _| {});
    assert_same(&bucket.members(&bucket.list[0].name), &before);
    assert_eq!(told(&app)[1].1, "Backups are working again");

    // a version of Basewright that comes in between begins anew, and so does the next day
    for change in ["UPDATE _backup_run SET engine = '0.0.1'", "UPDATE _backup_meta SET value = '1' WHERE key = 'next_at'"] {
        set(&app.db, "asked", 1).unwrap();
        let Step::Put { then, .. } = step(&app.db, &app.contract, now).unwrap() else { panic!("a piece") };
        let name = run(&app.db).unwrap().unwrap().name;
        app.db.execute(change, []).unwrap();
        step(&app.db, &app.contract, now).unwrap();
        assert_ne!(run(&app.db).unwrap().unwrap().name, name);
        assert!(done(&app.db, then).is_err(), "a late answer about the old one counts for nothing");
        bucket.work(&app, &files, now, |_, _| {});
    }
    assert_eq!(leftovers(&app), 0);
}

#[test]
fn files_are_copied_once_and_checked_each_time() {
    let (app, files) = shop();
    let mut bucket = Bucket::default();
    let mut day = NOW;
    let mut next = |bucket: &mut Bucket| {
        bucket.work(&app, &files, day, |_, _| {});
        day = next_due(&app.db, &app.contract).unwrap();
        std::mem::take(&mut bucket.copies)
    };
    assert_eq!((next(&mut bucket), next(&mut bucket)), (2, 0));
    // someone emptied the bucket, or it is another one now
    bucket.objects.retain(|k, _| k != "files/f1");
    bucket.objects.insert("files/f2".into(), b"cut".to_vec());
    bucket.objects.get_mut("files/f2").unwrap().pop();
    assert_eq!(next(&mut bucket), 2);
    assert_eq!(bucket.objects["files/f2"], [0, 255, 7]);

    // one that the app lost, and one whose bytes are not what was noted
    attach(&app, &files, "f3", b"three");
    attach(&app, &files, "f4", b"four");
    files.delete("f3").unwrap();
    files.put("f4", b"FOUR").unwrap();
    next(&mut bucket);
    let last = bucket.list.last().unwrap();
    let warnings = bucket.manifest(&last.name)["warnings"].to_string();
    assert!(warnings.contains("2 files could not be read") && warnings.contains("f3, f4"), "{warnings}");
    assert_eq!(last.files, 2);
    assert!(status(&app).unwrap()["status"]["last_error"].as_str().unwrap().starts_with("2 files are missing"));
    // when they are back, so is the backup of them
    files.put("f3", b"three").unwrap();
    files.put("f4", b"four").unwrap();
    assert_eq!(next(&mut bucket), 2);
    assert_eq!(status(&app).unwrap()["status"]["last_error"], Value::Null);

    // a file nobody attaches any more goes with the last backup that has it
    app.db.execute("UPDATE _files SET detached_at = 'now' WHERE id = 'f1'", []).unwrap();
    next(&mut bucket);
    let names: Vec<&str> = bucket.list.iter().map(|k| k.name.as_str()).collect();
    let with_it = names[names.len() - 2];
    assert!(unneeded(&app.db, with_it).unwrap().is_empty());
    assert_eq!(unneeded(&app.db, names[names.len() - 1]).unwrap(), ["f1"]);
    forget(&app.db, &["f1".into()]).unwrap();
    assert!(unneeded(&app.db, names[names.len() - 1]).unwrap().is_empty());
}

#[test]
fn a_crash_while_a_file_is_written_leaves_no_gap() {
    let (app, files) = shop();
    let mut bucket = Bucket::default();
    // up to the first file, which is checked but never arrives
    assert!(start(&app.db, &app.contract, NOW).unwrap());
    loop {
        match step(&app.db, &app.contract, NOW).unwrap() {
            Step::Put { key, bytes, then } => {
                bucket.objects.insert(key, bytes);
                done(&app.db, then).unwrap();
            }
            Step::Look => looked(&app.db, &HashMap::new()).unwrap(),
            Step::Copy { id } => {
                assert!(sound(&app.db, &id, files.get(&id).unwrap().as_deref()).unwrap());
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(!start(&app.db, &app.contract, NOW + 1000).unwrap());
    let again = next_due(&app.db, &app.contract).unwrap();
    bucket.work(&app, &files, again, |_, _| {});
    assert_eq!((bucket.list[0].files, bucket.copies), (2, 2));
    assert!(bucket.objects.contains_key("files/f1") && bucket.objects.contains_key("files/f2"));
}

#[test]
fn another_apps_backups_in_the_bucket_are_not_its_own() {
    let (old, old_files) = shop();
    let (new, new_files) = shop();
    let mut bucket = Bucket::default();
    bucket.work(&old, &old_files, NOW, |_, _| {});
    bucket.work(&new, &new_files, NOW + 3_600_000, |_, _| {});
    let (theirs, ours) = (bucket.list[0].name.clone(), bucket.list[1].name.clone());
    let owner = Owner::of(&new.db).unwrap();
    assert!(owner.made(&ours) && !owner.made(&theirs), "{ours} {theirs}");
    assert!(Owner::of(&old.db).unwrap().made(&theirs));
    assert!(!owner.made("2020-01-01T000000Z-aaaaaa"), "nor one from before names said whose they are");

    // an app that made backups before that knows them by their time, also one that was not finished
    unset(&old.db, "mark").unwrap();
    set(&old.db, "asked", 1).unwrap();
    step(&old.db, &old.contract, NOW + 7_200_000).unwrap();
    unset(&old.db, "mark").unwrap();
    let owner = Owner::of(&old.db).unwrap();
    let plain = |ms: u64| format!("{}-abcdef", moment(&crate::iso(ms)));
    assert!(owner.made(&plain(NOW)) && owner.made(&plain(NOW + 7_200_000)));
    assert!(!owner.made(&plain(NOW + 3_600_000)));
    assert_eq!(Owner::of(&old.db).unwrap().mark, owner.mark, "it stays");
}

#[test]
fn it_is_due_daily_in_the_apps_own_time() {
    let (app, files) = shop();
    assert_eq!(next_due(&app.db, &app.contract), Some(0), "the first at once");
    Bucket::default().work(&app, &files, NOW, |_, _| {});
    // 01:00 on the 30th in Malaysia
    assert_eq!(crate::iso(next_due(&app.db, &app.contract).unwrap()), "2026-12-29T17:00:00.000Z");
    let at = |now: i64, zone: &str, minute| crate::iso(next_slot(&json!({"app": {"timezone": zone}}), minute, now) as u64);
    let slot = 1_798_563_600_000; // that moment
    assert_eq!(at(slot - 1, "+08:00", 60), "2026-12-29T17:00:00.000Z");
    assert_eq!(at(slot, "+08:00", 60), "2026-12-30T17:00:00.000Z");
    assert_eq!(at(slot, "-05:00", 0), "2026-12-30T05:00:00.000Z");

    assert_eq!(next_due(&app.db, &Value::Null), None, "an app with nothing in it");
    configure(None);
    assert_eq!(next_due(&app.db, &app.contract), None);
    assert!(matches!(step(&app.db, &app.contract, u64::MAX / 2).unwrap(), Step::Idle));
}

#[test]
fn the_last_of_each_day_stays() {
    configure(Some(Settings { minute: 0, keep: 3 }));
    let all: Vec<Kept> = ["2026-12-25T17", "2026-12-26T17", "2026-12-27T09", "2026-12-27T17", "2026-12-29T01", "2026-12-29T02", "2026-12-29T03"].iter().map(|n| Kept { name: n.to_string(), ..Default::default() }).collect();
    let mut stay: Vec<String> = kept(&all).into_iter().collect();
    stay.sort();
    assert_eq!(stay, ["2026-12-26T17", "2026-12-27T17", "2026-12-29T01", "2026-12-29T02", "2026-12-29T03"]);
    assert!(kept(&[]).is_empty());
}

#[test]
fn settings_that_make_no_sense_are_said_and_not_used() {
    let load = |time: &str, keep: &str| {
        let said = Flag::new(0);
        let s = Settings::load(|k| Some(if k == "BASEWRIGHT_BACKUP_TIME" { time } else { keep }.to_string()), |_| said.set(said.get() + 1));
        (s.minute, s.keep, said.get())
    };
    assert_eq!(load("", ""), (60, 30, 0));
    assert_eq!(load("23:05", "7"), (1385, 7, 0));
    assert_eq!(load("24:00", "0"), (60, 30, 2));
    assert_eq!(load("one", "many"), (60, 30, 2));
}

#[test]
fn who_may_see_start_and_download() {
    let (mut app, files) = shop();
    let actor = |scope, key| Actor { scope, key, ..auth::dev_actor() };
    let (owner, build, user, key) = (actor(auth::Scope::Owner, false), actor(auth::Scope::Build, false), actor(auth::Scope::Use, false), actor(auth::Scope::Owner, true));
    let mut call = |who: &Actor, method: &str, path: &str| crate::route(&mut app, who, method, &format!("/api/v1/backups{path}"), "{}").map(|r| r.1).map_err(|e| (e.0, e.1));
    assert_eq!(call(&user, "GET", "").unwrap_err(), (403, "forbidden"));
    assert_eq!(call(&build, "GET", "").unwrap()["status"]["last_success"], Value::Null);
    assert_eq!(call(&build, "POST", "/run").unwrap_err(), (403, "forbidden"));
    assert!(!take_asked());
    assert_eq!(call(&owner, "PUT", "/settings").unwrap_err(), (409, "unavailable"));

    set_listed(Ok(vec![Kept { name: "2026-12-29T050000Z-abcdef".into(), ..Default::default() }]));
    let file = "/download?name=2026-12-29T050000Z-abcdef";
    assert_eq!(call(&owner, "GET", file).unwrap()["file"], "shop-2026-12-29T050000Z-abcdef.basewright");
    assert_eq!(call(&build, "GET", file).unwrap_err(), (403, "forbidden"));
    assert_eq!(call(&key, "GET", file).unwrap_err(), (403, "screen_only"));
    assert_eq!(call(&owner, "GET", "/download?name=../x").unwrap_err(), (404, "not_found"));
    call(&owner, "GET", &format!("{file}&from=200")).unwrap();
    for whole in ["&from=0", "&from=", "&from=x"] {
        call(&owner, "GET", &format!("{file}{whole}")).unwrap();
    }

    assert_eq!(call(&owner, "POST", "/run").unwrap(), json!({"started": true}));
    assert!(take_asked());
    let s = call(&owner, "GET", "").unwrap();
    assert_eq!((&s["running"], &s["backups"][0]["name"], &s["settings"]["time"]), (&json!(true), &json!("2026-12-29T050000Z-abcdef"), &json!("01:00")));
    let logged: i64 = app.db.query_row("SELECT COUNT(*) FROM _audit WHERE action = 'download a backup'", [], |r| r.get(0)).unwrap();
    assert_eq!(logged, 4, "once for each download, and not for its later pieces");
    let mut bucket = Bucket::default();
    bucket.work(&app, &files, NOW, |_, _| {});
    assert_eq!(bucket.list.len(), 1);
    assert_eq!(status(&app).unwrap()["running"], false);
    set_listed(Err(()));
    assert!(status(&app).unwrap()["list_error"].is_string());
}
