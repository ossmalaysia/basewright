use super::*;
use crate::{auth::{Actor, Scope, Via}, db::{self, test_sqlite::Sqlite}, params, App};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{atomic::{AtomicI64, Ordering}, Arc, Mutex},
    time::Duration,
};

const NOW: i64 = 1_798_761_600_000; // 2027-01-01T00:00:00Z
const MIN: i64 = 60_000;
const DAY: i64 = 1440 * MIN;
const ACCOUNT: &str = "account";
const OWN: &str = "owner@example.com";
const OLD: &str = "first@example.com";
const NEW: &str = "second@example.com";
const EXTRA: &str = "extra@example.com";
const TITLE: &str = "Confidential workshop";
const NAME: &str = "training";
const CONTRACT: &str = r#"
app: {title: Training, timezone: '+08:00'}
entities:
  Booking:
    fields:
      title: {type: text}
      status: {type: enum, values: [HELD, CONFIRMED, CANCELLED]}
    computed:
      display: {type: text, expr: "title + ' (booking)'"}
  Session:
    fields:
      booking: {type: ref, entity: Booking}
      day: {type: date}
      starts: {type: text}
      ends: {type: text}
      trainer: {type: email}
      keep: {type: bool}
    calendar_push:
      calendar: training
      where: "booking.status in ['HELD', 'CONFIRMED']"
      keep_by_hand: keep
      event:
        title: booking.display
        date: day
        start_time: "if(starts == '', '09:00', starts)"
        end_time: "if(ends == '', '17:00', ends)"
        show_as: "if(booking.status == 'HELD', 'tentative', 'busy')"
        attendee: "if(booking.status == 'CONFIRMED', trainer, null)"
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Call {
    method: &'static str,
    account: String,
    calendar: String,
    argument: String,
}

#[derive(Clone, Debug)]
enum Fault {
    Unknown,
    LostReply,
    Refused,
    Failure { wait: Option<u64>, retry: bool },
}
impl Fault {
    fn answer<T>(&self) -> Outcome<T> {
        match self {
            Self::Unknown | Self::LostReply => Outcome::Unknown,
            Self::Refused => Outcome::SignInRefused,
            Self::Failure { wait, retry } => Outcome::NotDone { retryable: *retry, retry_after: wait.map(Duration::from_secs) },
        }
    }
}

type RemoteKey = (String, String, String);
#[derive(Default)]
struct FakeState {
    events: BTreeMap<RemoteKey, (String, RemoteEvent)>,
    calls: Vec<Call>,
    faults: VecDeque<(&'static str, Fault)>,
}

type CallHook = Mutex<Option<(&'static str, Box<dyn FnOnce() + Send>)>>;

struct Fake {
    db: PathBuf,
    app_title: String,
    state: Mutex<FakeState>,
    pause: Mutex<Option<(&'static str, std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    before: CallHook,
    after: CallHook,
}

impl Fake {
    fn perform<T>(&self, method: &'static str, to: Destination<'_>, argument: &str, action: impl FnOnce(&mut FakeState) -> Outcome<T>) -> Outcome<T> {
        Self::run_hook(&self.before, method);
        if to.allow_request.is_some_and(|allow| !allow()) {
            return Outcome::NotDone { retryable: true, retry_after: None };
        }
        // A second SQLite writer can acquire the lock during every call.
        rusqlite::Connection::open(&self.db).unwrap().execute_batch("BEGIN IMMEDIATE; ROLLBACK").unwrap();
        let mut s = self.state.lock().unwrap();
        s.calls.push(Call { method, account: to.account.id.clone(), calendar: to.calendar_id.into(), argument: argument.into() });
        let pause = self.pause.lock().unwrap().take();
        if let Some((which, entered, leave)) = pause {
            if which == method {
                entered.send(()).unwrap();
                leave.recv_timeout(Duration::from_secs(5)).unwrap();
            } else {
                *self.pause.lock().unwrap() = Some((which, entered, leave));
            }
        }
        let answer = match s.faults.front() {
            Some((next, _)) if *next == method => {
                let (_, fault) = s.faults.pop_front().unwrap();
                if matches!(fault, Fault::LostReply) { action(&mut s); }
                fault.answer()
            }
            _ => action(&mut s),
        };
        drop(s);
        Self::run_hook(&self.after, method);
        answer
    }
    fn run_hook(slot: &CallHook, method: &str) {
        let mut hook = slot.lock().unwrap();
        if hook.as_ref().is_some_and(|(which, _)| *which == method) {
            let (_, action) = hook.take().unwrap();
            drop(hook);
            action();
        }
    }
    fn fault(&self, method: &'static str, fault: Fault) {
        self.state.lock().unwrap().faults.push_back((method, fault));
    }
    fn calls(&self) -> Vec<Call> {
        std::mem::take(&mut self.state.lock().unwrap().calls)
    }
    fn edit(&self, calendar: &str, edit: impl FnOnce(&mut RemoteEvent)) {
        let mut state = self.state.lock().unwrap();
        let (_, event) = state.events.iter_mut().find(|((_, c, _), _)| c == calendar).unwrap().1;
        edit(event);
    }
    fn remove_by_hand(&self) { self.state.lock().unwrap().events.clear(); }
}

fn remote_key(to: Destination<'_>, id: &str) -> RemoteKey {
    (to.account.id.clone(), to.calendar_id.into(), id.into())
}

impl Provider for Fake {
    fn list_calendars(&self, account: &Account) -> Outcome<Vec<Choice>> {
        self.perform("list", Destination { account, calendar_id: "", allow_request: None }, "", |_| Outcome::Done(vec![
            Choice { id: "original".into(), name: "Original".into() },
            Choice { id: "new".into(), name: "New".into() },
        ]))
    }
    fn find_by_tag(&self, to: Destination<'_>, tag: &str) -> Outcome<Option<RemoteEvent>> {
        self.perform("find", to, tag, |s| Outcome::Done(s.events.iter()
            .find(|((a,c,_), (t,_))| a == &to.account.id && c == to.calendar_id && t == tag)
            .map(|(_, (_, e))| e.clone())))
    }
    fn get(&self, to: Destination<'_>, id: &str) -> Outcome<RemoteEvent> {
        self.perform("get", to, id, |s| s.events.get(&remote_key(to, id)).map(|(_, e)| Outcome::Done(e.clone())).unwrap_or(Outcome::Gone))
    }
    fn create(&self, to: Destination<'_>, tag: &str, transaction_id: &str, event: &Event, title: &str, _offset_min: i32) -> Outcome<RemoteEvent> {
        assert_eq!(title, self.app_title);
        self.perform("create", to, transaction_id, |s| {
            let remote = RemoteEvent { id: format!("event-{transaction_id}"), revision: None, event: event.clone(), guests: event.attendee.iter().map(Guest::new).collect() };
            assert!(s.events.insert(remote_key(to, &remote.id), (tag.into(), remote.clone())).is_none());
            Outcome::Done(remote)
        })
    }
    fn update(&self, to: Destination<'_>, id: &str, revision: Option<&str>, event: &Event, guests: &[Guest], _offset_min: i32) -> Outcome<()> {
        self.perform("update", to, id, |s| {
            let Some((_, old)) = s.events.get_mut(&remote_key(to, id)) else { return Outcome::Gone };
            if revision.is_some() && revision != old.revision.as_deref() { return Fault::Failure { wait: None, retry: true }.answer(); }
            old.event = event.clone();
            old.guests = guests.to_vec();
            Outcome::Done(())
        })
    }
    fn delete(&self, to: Destination<'_>, id: &str, revision: Option<&str>) -> Outcome<()> {
        self.perform("delete", to, id, |s| {
            let key = remote_key(to, id);
            let Some((_, old)) = s.events.get(&key) else { return Outcome::Gone };
            if revision.is_some() && revision != old.revision.as_deref() { return Fault::Failure { wait: None, retry: true }.answer(); }
            s.events.remove(&key);
            Outcome::Done(())
        })
    }
}

struct Host {
    store: SettingsStore,
    fake: Fake,
    clock: AtomicI64,
    identity: Mutex<String>,
}

impl service::Host for Host {
    fn settings(&self) -> &SettingsStore { &self.store }
    fn provider(&self) -> &dyn Provider { &self.fake }
    fn clock(&self) -> i64 { self.clock.load(Ordering::Relaxed) }
    fn sign_in(&self, _account: &Account, start: bool) -> Outcome<service::SignIn> {
        if start {
            Outcome::Done(service::SignIn::Pending { verification_uri: "https://sign-in.example".into(), user_code: "123456".into(), expires_at: self.clock() + MIN })
        } else {
            Outcome::Done(service::SignIn::Connected { user_id: self.identity.lock().unwrap().clone(), address: OWN.into() })
        }
    }
    fn remove_sign_in(&self, _account: &Account) -> Outcome<()> { Outcome::Done(()) }
}

struct Fixture {
    base: PathBuf,
    app: App,
    host: Arc<Host>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        service::set_host(None);
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn open(path: &Path, contract: Value) -> App {
    let sqlite = rusqlite::Connection::open(path).unwrap();
    sqlite.busy_timeout(Duration::from_millis(250)).unwrap();
    let db = db::Db::new(Box::new(Sqlite(sqlite)));
    crate::ensure_tables(&db, &contract).unwrap();
    crate::changes::ensure(&db).unwrap();
    crate::users::ensure(&db).unwrap();
    crate::auth::ensure(&db).unwrap();
    App { db, contract, contract_path: "contract.yaml".into(), throttle: Default::default(), files: None }
}

impl Fixture {
    fn new(production: bool) -> Self {
        Self::with_contract(production, crate::changes::parse_and_check(CONTRACT).unwrap())
    }

    fn with_contract(production: bool, contract: Value) -> Self {
        let base = std::env::temp_dir().join(format!("calendar-tests-{}", crate::new_id()));
        fs::create_dir_all(&base).unwrap();
        let db = base.join("app.sqlite");
        let app = open(&db, contract);
        crate::users::create(&app.db, "admin", "calendar-password", Scope::Owner).unwrap();
        let host = Arc::new(Host {
            store: SettingsStore::new(&base, production), fake: Fake {
                db, app_title: app.contract["app"]["title"].as_str().unwrap().into(),
                state: Default::default(), pause: Default::default(), before: Default::default(), after: Default::default(),
            },
            clock: AtomicI64::new(NOW), identity: Mutex::new("user".into()),
        });
        service::set_host(Some(host.clone()));
        let f = Self { base, app, host };
        f.configure(false);
        f
    }

    fn configure(&self, enabled: bool) {
        let mut settings = Settings::default();
        settings.accounts.insert(ACCOUNT.into(), Account { id: ACCOUNT.into(), provider: "fake".into(), user_id: Some("user".into()),
            address: Some(OWN.into()), signed_in: true, sign_in: Some("first".into()) });
        settings.calendars.insert(NAME.into(), Calendar { account: ACCOUNT.into(), calendar_id: "original".into(), calendar_name: None, enabled });
        self.settings(settings);
    }
    fn settings(&self, settings: Settings) {
        let _claim = self.host.store.claim_request().unwrap();
        self.host.store.edit(|current| { *current = settings; Ok(()) }).unwrap();
    }
    fn now(&self) -> i64 { self.host.clock.load(Ordering::Relaxed) }
    fn advance(&self, milliseconds: i64) { self.host.clock.fetch_add(milliseconds, Ordering::Relaxed); }
    fn fake(&self) -> &Fake { &self.host.fake }
    fn after_read(&self, method: &'static str, change: impl FnOnce(rusqlite::Connection) + Send + 'static) {
        let db = self.fake().db.clone();
        *self.fake().after.lock().unwrap() = Some((method, Box::new(move || change(rusqlite::Connection::open(db).unwrap()))));
    }
    fn tick(&self) {
        tick(&self.app, self.fake(), &self.host.store, || self.now()).unwrap();
    }
    fn row(&self, id: &str) -> storage::Tracked { storage::live(&self.app.db, "Session", id, NAME).unwrap().unwrap() }
    fn count(&self) -> i64 {
        self.app.db.query_row("SELECT COUNT(*) FROM _calendar_events", [], |r| r.get(0)).unwrap()
    }
    fn notice(&self, kind: &str) -> i64 {
        self.app.db.query_row("SELECT COUNT(*) FROM _notifications WHERE title = ?1", params![kind], |r| r.get(0)).unwrap()
    }
    fn put(&self, entity: &str, id: &str, data: Value) {
        self.app.db.execute(&format!("INSERT INTO \"{entity}\"(id,data,created_at,updated_at) VALUES(?1,?2,'2027-01-01','2027-01-01') ON CONFLICT(id) DO UPDATE SET data=excluded.data"),
            params![id,data.to_string()]).unwrap();
    }
    fn booking(&self, status: &str, title: &str) { self.put("Booking", "b", json!({"status":status,"title":title})); }
    fn session(&self, id: &str, trainer: &str) {
        self.put("Session", id, json!({"booking":"b","day":"2027-01-10","trainer":trainer}));
    }
    fn populate(&self, status: &str, trainer: &str) {
        self.booking(status, TITLE);
        self.session("s", trainer);
    }
    fn calls(&self, expected: &[&str]) {
        let calls = self.fake().calls();
        assert_eq!(calls.iter().map(|c| c.method).collect::<Vec<_>>(), expected, "{calls:?}");
    }
    fn resolve(&self, id: &str, how: Resolution) -> Result<Value, crate::ApiErr> {
        resolve(&self.app, self.fake(), &self.host.store, || self.now(), id, how)
    }
    fn path(&mut self, actor: &Actor, method: &str, path: &str, body: Value) -> Result<Value, crate::ApiErr> {
        crate::route(&mut self.app, actor, method, &format!("/api/v1/calendars{path}"), &body.to_string()).map(|(_, v)| v)
    }
}

/// The app was moved: its events are here, the account they were made with is not.
#[test]
fn a_moved_app_goes_on_with_its_events_once_the_same_calendar_is_chosen() {
    let mut f = Fixture::new(true);
    f.populate("CONFIRMED", OLD);
    f.configure(true);
    f.tick();
    f.calls(&["find", "create"]);
    let made = f.row("s").provider_id.clone();
    f.settings(Settings::default());
    f.booking("CONFIRMED", "Moved");
    f.tick();
    f.calls(&[]);

    // the same person signs in on the new app
    let mut settings = Settings::default();
    settings.accounts.insert("fresh".into(), Account { id: "fresh".into(), provider: "fake".into(), user_id: Some("user".into()),
        address: Some(OWN.into()), signed_in: true, sign_in: Some("second".into()) });
    f.settings(settings);
    {
        let mut state = f.fake().state.lock().unwrap();
        state.events = std::mem::take(&mut state.events).into_iter().map(|((_, c, id), e)| (("fresh".to_string(), c, id), e)).collect();
    }
    let owner = actor(Scope::Owner, Via::Screen, false);
    f.path(&owner, "PUT", "/training", json!({"account":"fresh","calendar_id":"new"})).unwrap();
    assert_eq!(f.row("s").account, ACCOUNT, "events on another calendar are not this one's");
    let set = f.path(&owner, "PUT", "/training", json!({"account":"fresh","calendar_id":"original"})).unwrap();
    assert_eq!(set["enabled"], false);
    assert_eq!(f.row("s").account, "fresh");
    f.fake().calls();
    f.tick();
    f.calls(&[]);
    f.path(&owner, "PUT", "/training", json!({"account":"fresh","calendar_id":"original","enabled":true})).unwrap();
    f.tick();
    f.calls(&["get", "update"]);
    assert_eq!((f.row("s").provider_id.clone(), f.count()), (made, 1));
    f.booking("CANCELLED", "Moved");
    f.tick();
    f.calls(&["get", "delete"]);
}

#[test]
fn settings_kept_by_the_host_are_claimed_once_and_published_whole() {
    #[derive(Default)]
    struct Memory(Mutex<Option<String>>);
    impl Place for Arc<Memory> {
        fn read(&self) -> Result<Option<String>, ()> { Ok(self.0.lock().unwrap().clone()) }
        fn write(&self, text: &str) -> Result<(), ()> { *self.0.lock().unwrap() = Some(text.into()); Ok(()) }
    }
    let memory = Arc::new(Memory::default());
    let store = SettingsStore::hosted(Box::new(memory.clone()), true);
    assert!(!store.enabled().unwrap());
    let claim = store.claim().unwrap().unwrap();
    assert!(store.claim().unwrap().is_none());
    assert_eq!(store.claim_request().err().unwrap().1, "busy");
    store.edit(|s| {
        s.calendars.insert(NAME.into(), Calendar { account: ACCOUNT.into(), calendar_id: "original".into(), calendar_name: None, enabled: true });
        Ok(())
    }).unwrap();
    drop(claim);
    assert!(store.claim().unwrap().is_some());
    assert!(store.enabled().unwrap());
    assert!(!SettingsStore::hosted(Box::new(memory.clone()), false).enabled().unwrap());
    *memory.0.lock().unwrap() = Some("broken".into());
    assert_eq!(store.load().unwrap_err().1, "calendar_settings");
}

#[test]
fn a_host_with_a_timer_knows_when_to_look_again() {
    let f = Fixture::new(true);
    f.populate("CONFIRMED", OLD);
    f.configure(true);
    assert_eq!(next_due(&f.app.db, f.now()), None);
    f.fake().fault("create", Fault::LostReply);
    f.tick();
    assert_eq!(next_due(&f.app.db, f.now()), Some(NOW + 30_000), "a write without an answer");
    f.advance(MIN);
    f.tick();
    assert_eq!(next_due(&f.app.db, f.now()), None);
    f.fake().fault("get", Fault::Failure { wait: Some(600), retry: true });
    f.booking("CONFIRMED", "Changed");
    f.tick();
    assert_eq!(next_due(&f.app.db, f.now()), Some(f.now() + 10 * MIN));
}

#[test]
fn blocks_off_non_production_unset_and_disconnected_without_changing_rows() {
    let mut f = Fixture::new(true);
    f.populate("CONFIRMED", OLD);
    f.tick();
    f.calls(&[]);
    assert_eq!(f.count(), 0);
    let status = f.path(&actor(Scope::Build, Via::Screen, false), "GET", "", json!({})).unwrap();
    assert_eq!(status["calendars"][0]["reason"], "The calendar is switched off");

    f.configure(true);
    f.tick();
    let previous = f.row("s").public();
    let prod_off = SettingsStore::new(&f.base, false);
    f.booking("CANCELLED", TITLE);
    f.advance(20 * DAY);
    tick(&f.app, f.fake(), &prod_off, || f.now()).unwrap();
    assert_eq!(f.row("s").public(), previous);
    f.calls(&["find", "create"]);

    let mut settings = f.host.store.load().unwrap();
    settings.accounts.get_mut(ACCOUNT).unwrap().signed_in = false;
    f.settings(settings.clone());
    f.tick();
    assert_eq!(f.row("s").public(), previous);
    settings.calendars.clear();
    f.settings(settings);
    f.tick();
    assert_eq!(f.row("s").public(), previous);
    let status = f.path(&actor(Scope::Build, Via::Screen, false), "GET", "", json!({})).unwrap();
    assert_eq!(status["unset"], json!([NAME]));
    f.calls(&[]);
}

#[test]
fn past_cancellations_finish_and_past_records_are_never_created() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.tick();
    f.calls(&["find", "create"]);
    assert_eq!(f.row("s").last_sent.unwrap().start, NOW + 9 * DAY + 60 * MIN);
    f.advance(15 * DAY);
    f.booking("CANCELLED", TITLE);
    f.tick();
    f.calls(&[]);
    assert_eq!(f.row("s").state, "finished");
    f.booking("CONFIRMED", TITLE);
    f.session("past", OLD);
    f.tick();
    f.calls(&[]);
    assert_eq!(f.count(), 1);
}

#[test]
fn rescheduling_after_the_event_ended_leaves_it_finished_and_explains_preview() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.tick();
    f.calls(&["find", "create"]);
    f.advance(15 * DAY);
    f.put("Session", "s", json!({"booking":"b","day":"2027-02-10","trainer":OLD}));
    let preview = || super::preview(&f.app, f.fake(), &f.host.store, || f.now(), NAME).unwrap();
    for _ in 0..2 {
        let item = preview()["items"][0].clone();
        assert_eq!(item["action"], "none");
        assert!(item["note"].as_str().unwrap().contains("The previous event already ended"));
        f.tick();
        f.calls(&[]);
        assert_eq!(f.row("s").state, "finished");
    }
}

#[test]
fn renaming_the_contract_calendar_leaves_its_events_and_creates_for_the_new_name() {
    let mut f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.tick();
    f.calls(&["find", "create"]);
    let mut settings = f.host.store.load().unwrap();
    settings.calendars.insert("workshops".into(), Calendar {
        account: ACCOUNT.into(), calendar_id: "new".into(), calendar_name: None, enabled: true,
    });
    f.settings(settings);
    f.app.contract["entities"]["Session"]["calendar_push"]["calendar"] = json!("workshops");
    f.tick();
    f.calls(&["find", "create"]);
    assert_eq!(f.row("s").state, "kept");
    let new = storage::live(&f.app.db, "Session", "s", "workshops").unwrap().unwrap();
    assert_eq!(new.calendar_id, "new");
    assert_ne!(new.provider_id, f.row("s").provider_id);
    assert_eq!(f.fake().state.lock().unwrap().events.len(), 2);
}

fn assert_calendar_push_report(db: &crate::Connection, old: &Value, new: &Value, expected: &str) {
    let report = crate::changes::report(db, old, new);
    let calendar_changes: Vec<_> = report["changes"].as_array().unwrap().iter()
        .filter(|change| change["kind"] == "calendar_push_changed")
        .map(|change| change["text"].as_str().unwrap())
        .collect();
    assert_eq!(calendar_changes, [expected]);
}

#[test]
fn report_shows_calendar_and_invitations_when_calendar_push_is_added() {
    let f = Fixture::new(true);
    let mut proposed = f.app.contract.clone();
    proposed["entities"]["Session"]["calendar_push"]["event"]["attendee"] = json!("trainer");
    let mut without_session = proposed.clone();
    without_session["entities"].as_object_mut().unwrap().shift_remove("Session");
    let mut without_push = proposed.clone();
    without_push["entities"]["Session"].as_object_mut().unwrap().shift_remove("calendar_push");

    for old in [&without_session, &without_push] {
        assert_calendar_push_report(&f.app.db, old, &proposed,
            "Push Session records to the calendar training and invite people (attendee: trainer)");
    }
    proposed["entities"]["Session"]["calendar_push"]["event"].as_object_mut().unwrap().shift_remove("attendee");
    for old in [&without_session, &without_push] {
        assert_calendar_push_report(&f.app.db, old, &proposed,
            "Push Session records to the calendar training without inviting anyone");
    }
}

#[test]
fn report_identifies_changed_calendar_push_settings() {
    let f = Fixture::new(true);
    let mut old = f.app.contract.clone();
    old["entities"]["Session"]["calendar_push"]["event"]["attendee"] = json!("trainer");
    let mut proposed = old.clone();
    proposed["entities"]["Session"]["calendar_push"]["event"]["attendee"] = json!("lower(trainer)");
    assert_calendar_push_report(&f.app.db, &old, &proposed,
        "Push Session records to the calendar training and invite people (attendee: lower(trainer)). Attendee changed from trainer to lower(trainer)");

    let mut proposed = old.clone();
    proposed["entities"]["Session"]["calendar_push"]["calendar"] = json!("workshops");
    assert_calendar_push_report(&f.app.db, &old, &proposed,
        "Push Session records to the calendar workshops and invite people (attendee: trainer). Calendar name changed from training to workshops");

    proposed["entities"]["Session"]["calendar_push"]["event"]["location"] = json!("'Room 1'");
    proposed["entities"]["Session"]["calendar_push"]["event"].as_object_mut().unwrap().shift_remove("attendee");
    assert_calendar_push_report(&f.app.db, &old, &proposed,
        "Push Session records to the calendar workshops without inviting anyone. Calendar name changed from training to workshops. Attendee removed (was trainer). Other calendar push settings changed");
}

#[test]
fn report_says_removed_entity_events_stay_and_worker_leaves_them_in_place() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.tick();
    f.calls(&["find", "create"]);

    let mut proposed = f.app.contract.clone();
    proposed["entities"].as_object_mut().unwrap().shift_remove("Session");
    assert_calendar_push_report(&f.app.db, &f.app.contract, &proposed,
        "Existing calendar events for Session records stay on the calendar training and are no longer managed");
    let yaml = serde_yaml::to_string(&proposed).unwrap();
    crate::changes::record_version(&f.app.db, &yaml, "admin", None, "remove Session").unwrap();

    f.tick();
    f.calls(&[]);
    assert_eq!(f.row("s").state, "kept");
    assert_eq!(f.fake().state.lock().unwrap().events.len(), 1);
}

#[test]
fn blank_location_is_none() {
    let mut f = Fixture::new(true);
    f.populate("CONFIRMED", OLD);
    for value in ["''", "'   '"] {
        f.app.contract["entities"]["Session"]["calendar_push"]["event"]["location"] = json!(value);
        let shown = super::preview(&f.app, f.fake(), &f.host.store, || f.now(), NAME).unwrap();
        assert_eq!(shown["items"][0]["action"], "create");
        assert!(shown["items"][0]["event"]["location"].is_null());
    }
}

#[test]
fn missing_or_blank_invitee_address_creates_without_attendees() {
    let f = Fixture::new(true);
    f.configure(true);
    f.booking("CONFIRMED", TITLE);
    f.put("Session", "missing", json!({"booking":"b","day":"2027-01-10"}));
    f.session("blank", "   ");
    f.tick();
    f.calls(&["find", "create", "find", "create"]);
    for id in ["missing", "blank"] {
        let row = f.row(id);
        assert_eq!(row.state, "synced");
        assert!(row.last_sent.unwrap().attendee.is_none());
    }
}

#[test]
fn kept_by_field_before_or_after_creation_and_kept_by_hand_stay_kept() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.put("Session", "s", json!({"booking":"b","day":"2027-01-10","keep":true}));
    f.tick();
    assert_eq!(f.count(), 0);
    f.calls(&[]);
    f.session("s", OLD);
    f.tick();
    f.calls(&["find", "create"]);
    f.put("Session", "s", json!({"booking":"b","day":"2027-01-10","keep":true}));
    f.tick();
    assert_eq!(f.row("s").state, "kept");
    f.session("s", OLD);
    f.booking("CANCELLED", TITLE);
    f.tick();
    f.calls(&[]);
    f.populate("CONFIRMED", OLD);
    f.session("another", OLD);
    f.fake().fault("find", Fault::Unknown);
    f.tick();
    f.calls(&["find"]);
    let id = f.row("another").id;
    assert_eq!(f.resolve(&id, Resolution::Keep).unwrap()["state"], "kept");
    f.advance(5 * MIN);
    f.tick();
    f.calls(&[]);
    f.session("existing", OLD);
    f.tick();
    f.calls(&["find", "create"]);
    assert_eq!(f.resolve(&f.row("existing").id, Resolution::Keep).unwrap()["state"], "kept");
    f.tick();
    f.calls(&[]);
}

#[test]
fn lost_reply_adopts_by_tag_and_restore_adopts_without_creating() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.fake().fault("create", Fault::LostReply);
    f.tick();
    f.calls(&["find", "create"]);
    assert_eq!(f.row("s").state, "creating");
    f.advance(30_000);
    f.tick();
    f.calls(&["find"]);
    let id = f.row("s").provider_id;
    assert!(id.is_some());
    f.app.db.execute("DELETE FROM _calendar_events", []).unwrap();
    f.tick();
    f.calls(&["find"]);
    assert_eq!(f.row("s").provider_id, id);
    assert_eq!(f.row("s").state, "attention");
}

#[test]
fn uncertain_creation_needs_two_spaced_empty_lookups_and_reuses_id() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.fake().fault("create", Fault::Unknown);
    f.tick();
    let calls = f.fake().calls();
    let transaction = &calls[1].argument;
    assert_eq!(calls[0].argument, "Session/s/training");
    assert_eq!(f.row("s").state, "creating");
    f.advance(30_000);
    f.tick();
    f.calls(&["find"]);
    f.advance(59_000);
    f.tick();
    f.calls(&[]);
    f.advance(1000);
    f.tick();
    let calls = f.fake().calls();
    assert_eq!(calls.iter().map(|c| c.method).collect::<Vec<_>>(), ["find","create"]);
    assert_eq!(&calls[1].argument, transaction);
    assert_eq!(f.row("s").state, "synced");
}

#[test]
fn unanswered_tag_lookup_never_creates_and_error_does_not_stop_other_records() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.put("Session", "bad", json!({"booking":"b","day":"2027-01-10","starts":"25:00","trainer":OLD}));
    f.fake().fault("find", Fault::Unknown);
    f.tick();
    f.calls(&["find"]);
    assert_eq!(f.row("bad").state, "error");
    assert!(f.row("bad").error.unwrap().contains("HH:MM"));
    assert_eq!(f.row("s").state, "error");
    f.advance(MIN);
    f.tick();
    f.calls(&["find","create"]);
    assert_eq!(f.row("s").state, "synced");
}

#[test]
fn a_lapsed_hold_with_an_extra_guest_needs_attention_and_refuses_stale_approval() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("HELD", OLD);
    f.tick();
    f.calls(&["find","create"]);
    f.fake().edit("original", |e| e.guests.push(Guest::new(EXTRA)));
    f.booking("CANCELLED", TITLE);
    f.tick();
    f.calls(&["get"]);
    let row = f.row("s");
    assert_eq!(row.attention_kind.as_deref(), Some("guests"));
    let id = row.public()["id"].as_str().unwrap().to_string();
    assert_eq!(f.notice("Calendar event needs attention"), 1);
    f.tick();
    f.calls(&[]);
    assert_eq!(f.notice("Calendar event needs attention"), 1);
    f.fake().edit("original", |e| e.guests.push(Guest::new(NEW)));
    assert_eq!(f.resolve(&id, Resolution::Approve).unwrap_err().1, "event_changed");
    f.calls(&["get"]);
    assert_eq!(f.resolve(&id, Resolution::Approve).unwrap_err().1, "event_changed");
    f.calls(&[]);
    let updated = f.row("s").public()["id"].as_str().unwrap().to_string();
    f.resolve(&updated, Resolution::Approve).unwrap();
    f.calls(&["get","delete"]);
    assert_eq!(f.resolve(&updated, Resolution::Keep).unwrap_err().1, "event_changed");
    assert_eq!(f.count(), 1);
}

#[test]
fn own_address_is_dropped_and_attendee_changes_replace_only_the_managed_guest() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", &OWN.to_ascii_uppercase());
    f.tick();
    f.calls(&["find","create"]);
    assert_eq!(f.row("s").attendee, None);
    f.fake().edit("original", |e| {
        assert!(e.guests.is_empty());
        e.guests.push(Guest::new(OWN));
    });
    f.session("s", OLD);
    f.tick();
    f.calls(&["get","update"]);
    f.session("s", NEW);
    f.tick();
    f.calls(&["get","update"]);
    let extra = Guest { address: EXTRA.into(), name: Some("Guest Name".into()), kind: Some("optional".into()) };
    f.fake().edit("original", |e| {
        assert_eq!(e.guests, [Guest::new(NEW)]);
        e.guests.push(extra.clone());
        e.event.start += MIN;
    });
    f.session("s", OLD);
    f.tick();
    f.calls(&["get"]);
    let row = f.row("s");
    assert_eq!(row.attention_kind.as_deref(), Some("guests"));
    let id = row.public()["id"].as_str().unwrap().to_string();
    f.booking("CONFIRMED", "Changed again");
    assert_eq!(f.resolve(&id, Resolution::Approve).unwrap_err().1, "event_changed");
    f.calls(&["get"]);
    let id = f.row("s").public()["id"].as_str().unwrap().to_string();
    let approved = f.resolve(&id, Resolution::Approve).unwrap();
    f.calls(&["get", "update"]);
    assert_eq!(approved["event"]["title"], "Changed again (booking)");
    f.fake().edit("original", |e| {
        assert_eq!(e.guests, [extra, Guest::new(OLD)]);
        assert_eq!(e.event.start, NOW + 9 * DAY + 60 * MIN);
    });
}

#[test]
fn daily_read_reports_hand_deleted_events_once_and_only_a_person_recreates() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.tick();
    f.calls(&["find","create"]);
    f.advance(DAY - 1);
    f.fake().remove_by_hand();
    f.tick();
    f.calls(&[]);
    f.advance(1);
    f.tick();
    f.calls(&["get"]);
    assert_eq!(f.row("s").attention_kind.as_deref(), Some("deleted"));
    assert_eq!(f.notice("Calendar event needs attention"), 1);
    f.booking("CONFIRMED", "Updated title");
    f.advance(DAY);
    f.tick();
    f.calls(&[]);
    let id = f.row("s").public()["id"].as_str().unwrap().to_string();
    let earlier = f.row("s").transaction_id;
    assert_eq!(f.resolve(&id, Resolution::Recreate).unwrap_err().1, "event_changed");
    f.calls(&[]);
    let id = f.row("s").public()["id"].as_str().unwrap().to_string();
    f.resolve(&id, Resolution::Recreate).unwrap();
    f.calls(&["find","create"]);
    assert_ne!(earlier, f.row("s").transaction_id);
    f.fake().remove_by_hand();
    f.booking("CANCELLED", TITLE);
    f.tick();
    f.calls(&["get"]);
    assert_eq!(f.count(), 1);
    assert!(storage::live(&f.app.db, "Session", "s", NAME).unwrap().is_none());
}

#[test]
fn repointing_turns_a_name_off_and_existing_events_stay_at_the_old_destination() {
    let mut f = Fixture::new(true);
    let owner = actor(Scope::Owner, Via::Screen, false);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.tick();
    f.calls(&["find","create"]);
    let result = f.path(&owner, "PUT", "/training", json!({"calendar_id":"new"})).unwrap();
    assert_eq!(result["enabled"], false);
    f.calls(&["list"]);
    f.booking("CONFIRMED", "Changed");
    f.session("second", NEW);
    f.tick();
    f.calls(&[]);
    f.path(&owner, "PUT", "/training", json!({"enabled":true,"account":ACCOUNT,"calendar_id":"new"})).unwrap();
    f.tick();
    let calls: Vec<_> = f.fake().calls().into_iter().map(|c| (c.method, c.calendar)).collect();
    assert_eq!(calls, [("get","original".into()),("update","original".into()),("find","new".into()),("create","new".into())]);
    assert_eq!(f.row("s").calendar_id, "original");
    assert_eq!(f.row("second").calendar_id, "new");
}

#[test]
fn retries_follow_schedule_and_retry_after_and_reset_on_a_changed_desired_event() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    for delay in [1,5,30,60,60] {
        f.fake().fault("create", Fault::Failure { wait: None, retry: true });
        f.tick();
        f.calls(&["find","create"]);
        assert_eq!(f.row("s").next_try, Some(f.now() + delay * MIN));
        f.advance(delay * MIN - 1);
        f.tick();
        f.calls(&[]);
        f.advance(1);
    }
    f.fake().fault("create", Fault::Failure { wait: None, retry: false });
    f.tick();
    f.calls(&["find","create"]);
    assert_eq!(f.row("s").next_try, Some(worker::NEVER));
    f.booking("CONFIRMED", "Changed");
    f.fake().fault("create", Fault::Failure { wait: Some(180), retry: true });
    f.tick();
    f.calls(&["find","create"]);
    assert_eq!(f.row("s").retry_after, Some(f.now() + 3 * MIN));
    f.booking("CONFIRMED", "Changed again");
    f.tick();
    f.calls(&[]);
    f.advance(3 * MIN);
    f.tick();
    f.calls(&["find","create"]);
    assert_eq!(f.row("s").state, "synced");
}

#[test]
fn twenty_writes_per_tick_and_deleted_records_and_removed_sections() {
    let mut f = Fixture::new(true);
    f.configure(true);
    f.booking("CONFIRMED", TITLE);
    for i in 1..=22 { f.session(&format!("{i:02}"), OLD); }
    f.tick();
    assert_eq!(f.fake().calls().iter().filter(|c| c.method == "create").count(), 20);
    f.tick();
    assert_eq!(f.fake().calls().iter().filter(|c| c.method == "create").count(), 2);
    f.app.db.execute("DELETE FROM Session WHERE id='01'", []).unwrap();
    f.tick();
    f.calls(&["get","delete"]);
    f.app.contract["entities"]["Session"].as_object_mut().unwrap().remove("calendar_push");
    f.tick();
    f.calls(&[]);
    assert_eq!(f.row("02").state, "kept");
    assert_eq!(f.count(), 22);
}

#[test]
fn refused_sign_in_stops_other_names_on_the_same_account_and_notifies_once_per_outage() {
    let mut f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.session("two", NEW);
    let mut settings = f.host.store.load().unwrap();
    settings.calendars.insert("training_two".into(), settings.calendars[NAME].clone());
    f.settings(settings);
    f.app.contract["entities"]["Second"] = f.app.contract["entities"]["Session"].clone();
    f.app.contract["entities"]["Second"]["calendar_push"]["calendar"] = "training_two".into();
    crate::ensure_tables(&f.app.db, &f.app.contract).unwrap();
    f.put("Second", "s", json!({"booking":"b","day":"2027-01-10","trainer":NEW}));
    f.fake().fault("find", Fault::Refused);
    f.tick();
    f.calls(&["find"]);
    assert_eq!(f.count(), 1);
    assert!(!f.host.store.load().unwrap().accounts[ACCOUNT].signed_in);
    assert_eq!(f.notice("Calendar sign-in stopped"), 1);
    f.tick();
    f.calls(&[]);
    assert_eq!(f.notice("Calendar sign-in stopped"), 1);
    let owner = actor(Scope::Owner, Via::Screen, false);
    f.path(&owner, "GET", "/accounts/account/connect", json!({})).unwrap();
    f.tick();
    assert_eq!(f.fake().calls().iter().filter(|c| c.method == "create").count(), 3);
    assert_eq!(f.notice("Calendar sign-in stopped"), 1);
}

#[test]
fn manual_send_and_resolve_share_the_ticks_claim_without_holding_a_database_lock() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    let run_paused = |method, race: &dyn Fn()| {
        let (entered, seen) = std::sync::mpsc::channel();
        let (leave, release) = std::sync::mpsc::channel();
        *f.fake().pause.lock().unwrap() = Some((method, entered, release));
        let contract = f.app.contract.clone();
        let host = f.host.clone();
        let join = std::thread::spawn(move || {
            let app = open(&host.fake.db, contract);
            tick(&app, &host.fake, &host.store, || host.clock.load(Ordering::Relaxed)).unwrap();
        });
        seen.recv_timeout(Duration::from_secs(5)).unwrap();
        race();
        leave.send(()).unwrap();
        join.join().unwrap();
    };
    let shown = preview(&f.app, f.fake(), &f.host.store, || f.now(), NAME).unwrap();
    let expected: Event = serde_json::from_value(shown["items"][0]["event"].clone()).unwrap();
    f.calls(&["find"]);
    let send = || send_one(&f.app, f.fake(), &f.host.store, || f.now(), NAME, "Session", "s", ACCOUNT, "original", expected.clone());
    run_paused("create", &|| assert_eq!(send().unwrap_err().1, "busy"));
    f.calls(&["find","create"]);
    f.booking("CANCELLED", TITLE);
    let id = f.row("s").id;
    run_paused("delete", &|| {
        assert_eq!(send().unwrap_err().1, "busy");
        assert_eq!(f.resolve(&id, Resolution::Keep).unwrap_err().1, "busy");
    });
    f.calls(&["get","delete"]);
    assert!(storage::live(&f.app.db, "Session", "s", NAME).unwrap().is_none());
    f.app.db.transaction(|| {
        assert_eq!(send().unwrap_err().1, "calendar_transaction");
        Ok::<_, ()>(())
    }).unwrap().unwrap();
    f.calls(&[]);
}

fn actor(scope: Scope, via: Via, key: bool) -> Actor {
    Actor { mailbox: None, send_from: None, external: None, via, key, scope, name: "test".into(), owner: None, client: None, roles: vec![], all_data: scope == Scope::Owner }
}

fn mcp_call(f: &mut Fixture, actor: &Actor, name: &str, arguments: Value) -> Result<Value, String> {
    let response = crate::mcp::handle(&mut f.app, actor, &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}})).unwrap();
    if let Some(error) = response["error"]["message"].as_str() { return Err(error.into()) }
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    if response["result"]["isError"] == true { Err(text.into()) } else { Ok(serde_json::from_str(text).unwrap()) }
}

#[test]
fn rest_screen_mcp_and_keys_enforce_the_calendar_permission_table() {
    let mut f = Fixture::new(true);
    let screen = actor(Scope::Owner, Via::Screen, false);
    let viewer = actor(Scope::Build, Via::Screen, false);
    let visitor = actor(Scope::Use, Via::Screen, false);
    let admin_mcp = Actor { all_data: true, ..actor(Scope::Build, Via::Mcp, false) };
    let owner_token = crate::auth::create(&f.app.db, "owner-key", Scope::Owner, &[]).unwrap();
    let owner_key = crate::auth::authenticate(&f.app.db, Some(&owner_token)).unwrap();
    let builder_token = crate::auth::create(&f.app.db, "build-key", Scope::Build, &[]).unwrap();
    let builder_key = crate::auth::authenticate(&f.app.db, Some(&builder_token)).unwrap();
    let use_token = crate::auth::create(&f.app.db, "use-key", Scope::Use, &[]).unwrap();
    let use_key = crate::auth::authenticate(&f.app.db, Some(&use_token)).unwrap();

    // Build status, and no access under Use scope.
    for a in [&viewer, &builder_key] { assert_eq!(f.path(a,"GET","",json!({})).unwrap()["available"],true); }
    for a in [&visitor, &use_key] { assert_eq!(f.path(a,"GET","",json!({})).unwrap_err().0,403); }
    assert!(mcp_call(&mut f,&viewer,"calendar_status",json!({})).is_ok());
    assert!(mcp_call(&mut f,&visitor,"calendar_status",json!({})).is_err());

    // Send is screen only and works while switched off. Admins see values.
    f.populate("CONFIRMED", OLD);
    let shown = f.path(&screen,"GET","/training/preview",json!({})).unwrap();
    f.calls(&["find"]);
    let target = json!({"entity":"Session","record":"s","account":shown["account"],"calendar_id":shown["calendar_id"],"expected_event":shown["items"][0]["event"]});
    for a in [&owner_key, &Actor { via: Via::Mcp, ..screen.clone() }, &Actor { via: Via::Screen, ..owner_key.clone() }] {
        assert_eq!(f.path(a,"POST","/training/send",target.clone()).unwrap_err().1,"screen_only");
    }
    assert_eq!(f.path(&viewer,"POST","/training/send",target.clone()).unwrap_err().1,"forbidden");
    assert_eq!(f.path(&screen,"POST","/training/send",target).unwrap()["state"],"synced");
    f.calls(&["find","create"]);
    for a in [&screen,&owner_key] {
        assert_eq!(f.path(a,"GET","/events?calendar=training&state=synced&limit=1&offset=0",json!({})).unwrap()["items"][0]["attendee"],OLD);
        assert_eq!(f.path(a,"GET","/training/preview",json!({})).unwrap()["items"][0]["event"]["attendee"],OLD);
    }
    for a in [&viewer,&builder_key] {
        for path in ["/events","/training/preview"] { assert_eq!(f.path(a,"GET",path,json!({})).unwrap_err().0,403); }
        assert!(mcp_call(&mut f,a,"calendar_events",json!({})).is_err());
        assert!(mcp_call(&mut f,a,"calendar_preview",json!({"name":NAME})).is_err());
    }
    assert_eq!(mcp_call(&mut f,&admin_mcp,"calendar_events",json!({"calendar":NAME})).unwrap()["total"],1);
    assert_eq!(mcp_call(&mut f,&admin_mcp,"calendar_preview",json!({"name":NAME})).unwrap()["items"][0]["action"],"none");

    // Account sign-in and removal require a screen owner.
    for (method,path) in [("POST","/accounts"),("POST","/accounts/account/connect"),("GET","/accounts/account/connect"),("DELETE","/accounts/account")] {
        assert_eq!(f.path(&viewer,method,path,json!({})).unwrap_err().1,"forbidden");
        assert_eq!(f.path(&owner_key,method,path,json!({})).unwrap_err().1,"screen_only");
        assert_eq!(f.path(&Actor { via:Via::Mcp,..screen.clone() },method,path,json!({})).unwrap_err().1,"screen_only");
    }
    let added = f.path(&screen,"POST","/accounts",json!({"provider":"fake"})).unwrap();
    let new_account = added["id"].as_str().unwrap();
    assert_eq!(added["state"],"pending");
    let path = format!("/accounts/{new_account}/connect");
    assert_eq!(f.path(&screen,"POST",&path,json!({})).unwrap()["state"],"pending");
    assert_eq!(f.path(&screen,"GET",&path,json!({})).unwrap()["state"],"connected");
    assert_eq!(f.path(&screen,"DELETE",&format!("/accounts/{new_account}"),json!({})).unwrap()["removed"],true);

    // An owner can set a name or turn it off from any surface. On is screen only.
    let options = json!({"account":ACCOUNT,"calendar_id":"new","enabled":false});
    assert!(f.path(&screen,"PUT","/screen",options.clone()).is_ok());
    assert!(f.path(&owner_key,"PUT","/key",options.clone()).is_ok());
    assert_eq!(f.path(&builder_key,"PUT","/key",options.clone()).unwrap_err().0,403);
    assert_eq!(f.path(&viewer,"DELETE","/screen",json!({})).unwrap_err().0,403);
    assert!(mcp_call(&mut f,&admin_mcp,"calendar_set",json!({"name":"screen","enabled":false})).is_err());
    assert!(mcp_call(&mut f,&owner_key,"calendar_set",json!({"name":"key","enabled":false})).is_ok());
    assert_eq!(mcp_call(&mut f,&owner_key,"calendar_choices",json!({"account":ACCOUNT})).unwrap()["items"].as_array().unwrap().len(),2);
    assert!(f.path(&screen,"PUT","/training",json!({"enabled":true,"account":ACCOUNT,"calendar_id":"original"})).is_ok());
    assert_eq!(f.path(&owner_key,"PUT","/training",json!({"enabled":true})).unwrap_err().1,"screen_only");
    assert_eq!(f.path(&viewer,"PUT","/training",json!({"enabled":true})).unwrap_err().1,"forbidden");
    assert!(mcp_call(&mut f,&owner_key,"calendar_set",json!({"name":NAME,"enabled":true})).unwrap_err().contains("Settings > Calendars"));
    assert!(mcp_call(&mut f,&admin_mcp,"calendar_remove",json!({"name":"key"})).is_err());
    assert!(mcp_call(&mut f,&owner_key,"calendar_remove",json!({"name":"key"})).is_ok());
    assert!(f.path(&owner_key,"DELETE","/screen",json!({})).is_ok());

    // Decisions can only be made by a signed-in admin on the screen.
    f.fake().edit("original", |e| e.guests.push(Guest::new(EXTRA)));
    f.booking("CONFIRMED","Changed");
    f.tick();
    let id = f.row("s").public()["id"].as_str().unwrap().to_string();
    let path = format!("/events/{id}/resolve");
    for action in ["keep","approve","recreate"] {
        assert_eq!(f.path(&viewer,"POST",&path,json!({"action":action})).unwrap_err().1,"forbidden");
        assert_eq!(f.path(&owner_key,"POST",&path,json!({"action":action})).unwrap_err().1,"screen_only");
        assert_eq!(f.path(&admin_mcp,"POST",&path,json!({"action":action})).unwrap_err().1,"screen_only");
    }
    assert_eq!(f.path(&screen,"POST",&path,json!({"action":"approve"})).unwrap()["state"],"synced");
    f.fake().remove_by_hand();
    f.advance(DAY);
    f.tick();
    let id = f.row("s").public()["id"].as_str().unwrap().to_string();
    assert_eq!(f.path(&screen,"POST",&format!("/events/{id}/resolve"),json!({"action":"recreate"})).unwrap()["state"],"synced");
    let id = f.row("s").id;
    assert_eq!(f.path(&screen,"POST",&format!("/events/{id}/resolve"),json!({"action":"keep"})).unwrap()["state"],"kept");
}

#[test]
fn status_privacy_unavailable_host_and_meta() {
    let mut f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.tick();
    f.fake().edit("original", |e| e.guests.push(Guest::new(EXTRA)));
    f.session("s", NEW);
    f.tick();
    let build = actor(Scope::Build, Via::Screen, false);
    let key = actor(Scope::Build, Via::Api, true);
    for a in [&build, &key] {
        let mut output = f.path(a,"GET","",json!({})).unwrap().to_string();
        assert!(output.contains("attention"));
        for (method,path) in [("GET","/events"),("GET","/training/preview"),("GET","/accounts/account/choices"),
            ("GET","/accounts/account/connect"),("POST","/training/send"),("POST","/events/s/resolve")] {
            output.push_str(&f.path(a,method,path,json!({})).unwrap_err().2);
        }
        for text in [TITLE, OWN, OLD, NEW, EXTRA] { assert!(!output.contains(text),"{output}"); }
        assert_eq!(crate::access::contract_for(&f.app.contract,a)["entities"]["Session"]["calendar_push"],json!({"calendar":NAME}));
    }
    let owner = actor(Scope::Owner, Via::Screen, false);
    let (_, meta) = crate::route(&mut f.app,&owner,"GET","/api/v1/meta","").unwrap();
    assert_eq!(meta["has_calendar_push"], true);
    assert_eq!(meta["entities"]["Session"]["calendar_push"]["event"]["title"],"booking.display");
    assert_eq!(mcp_call(&mut f,&owner,"describe_app",json!({})).unwrap(),meta);
    service::set_host(None);
    assert_eq!(f.path(&build,"GET","",json!({})).unwrap()["available"],false);
    for (method,path) in [("GET","/events"),("GET","/training/preview"),("GET","/accounts/account/choices"),
        ("GET","/accounts/account/connect"),("POST","/accounts"),("POST","/accounts/account/connect"),("DELETE","/accounts/account"),
        ("PUT","/training"),("DELETE","/training"),("POST","/training/send"),("POST","/events/s/resolve")] {
        let error = f.path(&owner,method,path,json!({})).unwrap_err();
        assert_eq!((error.0,error.1),(409,"unavailable"),"{method} {path}");
    }
    assert_eq!(mcp_call(&mut f,&owner,"calendar_status",json!({})).unwrap()["available"],false);
    assert!(mcp_call(&mut f,&owner,"calendar_events",json!({})).unwrap_err().contains("unavailable"));
}

#[test]
fn saving_a_calendar_uses_the_providers_name_and_keeps_it_private() {
    let mut f = Fixture::new(true);
    let owner = actor(Scope::Owner, Via::Screen, false);
    let builder = actor(Scope::Build, Via::Screen, false);
    let stored = serde_json::from_value::<Calendar>(json!({"account":ACCOUNT,"calendar_id":"original","enabled":false})).unwrap();
    assert_eq!(stored.calendar_name, None);
    let config = json!({"account":ACCOUNT,"calendar_id":"original","calendar_name":"Client supplied"});
    assert_eq!(f.path(&owner,"PUT","/training",config).unwrap()["calendar_name"], "Original");
    f.calls(&["list"]);
    f.path(&owner,"PUT","/training",json!({"enabled":true,"account":ACCOUNT,"calendar_id":"original"})).unwrap();
    f.calls(&[]);
    assert_eq!(f.path(&owner,"GET","",json!({})).unwrap()["calendars"][0]["calendar_name"], "Original");
    assert!(f.path(&builder,"GET","",json!({})).unwrap()["calendars"][0].get("calendar_name").is_none());
}

#[test]
fn sending_from_preview_refuses_a_changed_event_or_an_event_already_on_the_calendar() {
    let mut f = Fixture::new(true);
    let owner = actor(Scope::Owner, Via::Screen, false);
    f.populate("CONFIRMED", OLD);
    let preview = f.path(&owner,"GET","/training/preview",json!({})).unwrap();
    f.calls(&["find"]);
    let request = json!({"entity":"Session","record":"s","account":preview["account"],"calendar_id":preview["calendar_id"],"expected_event":preview["items"][0]["event"]});
    f.session("s", NEW);
    assert_eq!(f.path(&owner,"POST","/training/send",request.clone()).unwrap_err().1, "event_changed");
    f.calls(&[]);
    f.session("s", OLD);
    assert_eq!(f.path(&owner,"POST","/training/send",request.clone()).unwrap()["state"], "synced");
    f.calls(&["find","create"]);
    assert_eq!(f.path(&owner,"POST","/training/send",request).unwrap_err().1, "event_changed");
    f.calls(&[]);
}

#[test]
fn training_bookings_push_only_active_training_days() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../app/contract.yaml");
    let yaml = match fs::read_to_string(path) {
        Ok(yaml) => yaml,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => panic!("Read {path}: {e}"),
    };
    let mut f = Fixture::with_contract(true, crate::changes::parse_and_check(&yaml).unwrap());
    f.configure(true);
    f.put("Customer", "customer", json!({"name":"Example Works","customer_code":"EXW"}));
    f.put("Quotation", "quote", json!({"customer":"customer","status":"ISSUED"}));
    f.put("Trainer", "trainer", json!({"name":"Example Trainer","email":OLD,"kind":"STAFF"}));
    f.put("TrainingSession", "leave", json!({"trainer":"trainer","kind":"LEAVE","status":"ACTIVE","day":"2027-01-09","morning":"BOOKED"}));
    let admin = Actor { name: "admin".into(), roles: vec!["admin".into()], ..actor(Scope::Owner, Via::Screen, false) };
    for (id, day) in [("complete", "2027-01-10"), ("cancel", "2027-01-11"), ("release", "2027-01-12")] {
        f.put("TrainingBooking", id, json!({"title":TITLE,"customer":"customer","quotation":"quote","status":"HELD","mode":"VIRTUAL"}));
        f.put("TrainingSession", id, json!({"booking":id,"trainer":"trainer","kind":"TRAINING","status":"ACTIVE","day":day,"morning":"BOOKED"}));
        f.tick();
        f.calls(&["find","create"]);
        let row = storage::live(&f.app.db, "TrainingSession", id, NAME).unwrap().unwrap();
        let event = row.last_sent.unwrap();
        assert_eq!(event.title, format!("[Hold] {TITLE}"));
        assert_eq!(event.show_as, ShowAs::Tentative);
        assert_eq!(event.attendee.as_deref(), Some(OLD));
        let remote = f.fake().state.lock().unwrap();
        let key = (ACCOUNT.into(), "original".into(), row.provider_id.unwrap());
        assert_eq!(remote.events[&key].1.guests, [Guest::new(OLD)]);
        drop(remote);
        assert_eq!(event.location.as_deref(), Some("Online"));
        assert_eq!(event.end - event.start, 4 * 60 * MIN);
        let path = format!("/api/v1/records/TrainingBooking/{id}");
        crate::route(&mut f.app, &admin, "PATCH", &path, r#"{"status":"CONFIRMED"}"#).unwrap();
        f.tick();
        f.calls(&["get","update"]);
        let row = storage::live(&f.app.db, "TrainingSession", id, NAME).unwrap().unwrap();
        let event = row.last_sent.unwrap();
        assert_eq!(event.title, TITLE);
        assert_eq!(event.show_as, ShowAs::Busy);
        assert_eq!(event.attendee.as_deref(), Some(OLD));
        let remote = f.fake().state.lock().unwrap();
        let key = (ACCOUNT.into(), "original".into(), row.provider_id.clone().unwrap());
        assert_eq!(remote.events[&key].1.guests, [Guest::new(OLD)]);
        drop(remote);
        match id {
            "complete" => {
                crate::route(&mut f.app, &admin, "PATCH", &path, r#"{"status":"COMPLETED"}"#).unwrap();
                f.tick();
                f.calls(&[]);
                assert_eq!(storage::live(&f.app.db, "TrainingSession", id, NAME).unwrap().unwrap().provider_id, row.provider_id);
            }
            "cancel" => {
                crate::route(&mut f.app, &admin, "PATCH", &path, r#"{"status":"CANCELLED","cancel_reason":"Customer cancelled"}"#).unwrap();
                f.tick();
                f.calls(&["get","delete"]);
                assert!(storage::live(&f.app.db, "TrainingSession", id, NAME).unwrap().is_none());
            }
            "release" => {
                let session = format!("/api/v1/records/TrainingSession/{id}");
                crate::route(&mut f.app, &admin, "PATCH", &session, r#"{"status":"RELEASED"}"#).unwrap();
                f.tick();
                f.calls(&["get","delete"]);
                assert!(storage::live(&f.app.db, "TrainingSession", id, NAME).unwrap().is_none());
            }
            _ => unreachable!(),
        }
    }
    assert!(storage::live(&f.app.db, "TrainingSession", "leave", NAME).unwrap().is_none());

    f.put("Trainer", "partner", json!({"name":"Partner Trainer","email":NEW,"kind":"PARTNER"}));
    f.put("TrainingBooking", "partner", json!({"title":TITLE,"customer":"customer","quotation":"quote","status":"HELD","mode":"VIRTUAL"}));
    f.put("TrainingSession", "partner", json!({"booking":"partner","trainer":"partner","kind":"TRAINING","status":"ACTIVE","day":"2027-01-13","morning":"BOOKED"}));
    f.tick();
    f.calls(&["find","create"]);
    let row = storage::live(&f.app.db, "TrainingSession", "partner", NAME).unwrap().unwrap();
    assert_eq!(row.last_sent.unwrap().attendee, None);
    let key = (ACCOUNT.into(), "original".into(), row.provider_id.unwrap());
    assert!(f.fake().state.lock().unwrap().events[&key].1.guests.is_empty());

    crate::route(&mut f.app, &admin, "PATCH", "/api/v1/records/TrainingBooking/partner", r#"{"status":"CONFIRMED"}"#).unwrap();
    f.tick();
    f.calls(&["get","update"]);
    let row = storage::live(&f.app.db, "TrainingSession", "partner", NAME).unwrap().unwrap();
    assert_eq!(row.last_sent.unwrap().attendee.as_deref(), Some(NEW));
    assert_eq!(f.fake().state.lock().unwrap().events[&key].1.guests, [Guest::new(NEW)]);
}

#[test]
fn remove_requires_confirmation_and_sign_in_cannot_switch_users() {
    let mut f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.session("second", NEW);
    f.tick();
    let owner = actor(Scope::Owner, Via::Screen, false);
    for path in ["/training", "/accounts/account"] {
        let err = f.path(&owner,"DELETE",path,json!({})).unwrap_err();
        assert_eq!(err.1,"confirm_required");
        assert!(err.2.starts_with('2'));
    }
    *f.host.identity.lock().unwrap() = "someone-else".into();
    assert_eq!(f.path(&owner,"GET","/accounts/account/connect",json!({})).unwrap_err().1,"different_user");
    assert_eq!(f.host.store.load().unwrap().accounts[ACCOUNT].user_id.as_deref(),Some("user"));
    f.calls(&["find","create","find","create"]);
    assert_eq!(f.path(&owner,"DELETE","/accounts/account",json!({"confirm":true})).unwrap()["kept"],2);
    assert_eq!(f.row("s").state,"kept");
    assert_eq!(f.row("second").state,"kept");
    f.calls(&[]);
}

#[test]
fn contract_checks_the_shape_types_names_functions_and_link_depth() {
    let good = crate::changes::parse_and_check(CONTRACT).unwrap();
    let p = "/entities/Session/calendar_push";
    for (key, value, problem) in [
        ("", json!(true), "must be a map"),
        ("/calendar", json!("Training"), "lower-case"),
        ("/calendar", json!("2training"), "starting with a letter"),
        ("/calendar", json!("a".repeat(41)), "40"),
        ("/calendar", json!(true), "lower-case"),
        ("/foo", json!(true), "unknown key"),
        ("/event/foo", json!("trainer"), "unknown key"),
        ("/event", json!([]), "must be a map"),
        ("/where", json!(true), "must be an expression"),
        ("/where", json!("booking.status = 'HELD'"), "does not parse"),
        ("/where", json!("day"), "must return a bool"),
        ("/where", json!("find(Booking, title, 'x')"), "can be used only"),
        ("/where", json!("maybe(keep)"), "unknown function"),
        ("/where", json!("if(keep, true)"), "does not parse"),
        ("/event/title", json!(3), "must be an expression"),
        ("/event/title", json!("nonsense"), "is not a field"),
        ("/event/title", json!("booking.nonexistent"), "is not a field"),
        ("/event/title", json!("day.title"), "is not a link"),
        ("/event/title", json!("keep"), "must return text"),
        ("/event/title", json!("null"), "must return text"),
        ("/event/date", json!("keep"), "must return a date"),
        ("/event/start", json!("now()"), "optional start_time and end_time"),
        ("/event/end", json!("now()"), "optional start_time and end_time"),
        ("/event/location", json!("if(keep, 4, null)"), "must return text"),
        ("/event/attendee", json!("addresses(trainer)"), "must return text"),
        ("/keep_by_hand", json!("booking"), "stored bool"),
        ("/keep_by_hand", json!("computed_keep"), "stored bool"),
        ("/keep_by_hand", json!(true), "stored bool"),
    ] {
        let mut c = good.clone();
        if let Some(target) = c.pointer_mut(&format!("{p}{key}")) { *target = value; }
        else {
            let (parent,name) = key.rsplit_once('/').unwrap();
            c.pointer_mut(&format!("{p}{parent}")).unwrap()[name] = value;
        }
        let errors = crate::changes::parse_and_check(&serde_yaml::to_string(&c).unwrap()).unwrap_err().join("\n");
        assert!(errors.contains(problem), "{key}: {errors}");
    }
    for (keys, problem) in [
        (&["title"][..],"must be an expression"),
        (&["start_time"],"give both"),
        (&["end_time"],"give both"),
        (&["date"],"optional start_time and end_time"),
    ] {
        let mut c = good.clone();
        let event = c.pointer_mut(&format!("{p}/event")).unwrap().as_object_mut().unwrap();
        for key in keys { event.remove(*key); }
        assert!(crate::calendars::check(&c).join("\n").contains(problem));
    }
    let mut c = good.clone();
    c["entities"]["Session"]["source"] = json!({"connector":"microsoft365.mail"});
    assert!(crate::calendars::check(&c).join("\n").contains("cannot be used with source"));
    c["entities"]["Booking"]["fields"]["parent"] = json!({"type":"ref","entity":"Booking"});
    c.pointer_mut(p).unwrap()["event"]["title"] = format!("booking.{}title", "parent.".repeat(12)).into();
    assert!(crate::calendars::check(&c).join("\n").contains("lookup can follow at most"));
    let duplicate = CONTRACT.replace("    calendar_push:", "    calendar_push: {}\n    calendar_push:");
    assert!(crate::changes::parse_and_check(&duplicate).is_err());
}

#[test]
fn preview_is_read_only_and_timed_datetime_and_all_day_values_work() {
    let mut f = Fixture::new(true);
    f.populate("CONFIRMED", OLD);
    let settings = fs::read(f.base.join("connectors/calendars.settings.json")).unwrap();
    let preview = || super::preview(&f.app,f.fake(),&f.host.store,|| f.now(),NAME).unwrap();
    let shown = preview();
    assert_eq!(shown["items"][0]["action"],"create","{shown}");
    assert_eq!(shown["items"][0]["would_email"],json!([OLD]));
    assert_eq!(f.count(),0);
    assert_eq!(fs::read(f.base.join("connectors/calendars.settings.json")).unwrap(),settings);
    f.calls(&["find"]);
    f.app.contract["entities"]["Session"]["calendar_push"]["event"] = json!({"title":"booking.display","date":"day"});
    let all_day = super::preview(&f.app, f.fake(), &f.host.store, || f.now(), NAME).unwrap()["items"][0].clone();
    assert_eq!(all_day["event"]["all_day"],true);
    assert_eq!(all_day["event"]["start"],NOW+9*DAY);
    assert_eq!(all_day["event"]["end"],NOW+10*DAY);
    f.app.contract["entities"]["Session"]["calendar_push"]["event"] = json!({"title":"booking.display","start":"'2027-01-10T09:00:00+08:00'","location":"null"});
    let event = super::preview(&f.app, f.fake(), &f.host.store, || f.now(), NAME).unwrap()["items"][0].clone();
    assert_eq!(event["event"]["all_day"],false);
    assert_eq!(event["event"]["start"],NOW+9*DAY+60*MIN);
    assert_eq!(event["event"]["end"],NOW+9*DAY+90*MIN);
}

#[test]
fn native_http_host_is_available_to_browser_sessions_and_keys_with_their_own_scopes() {
    let f = Fixture::new(true);
    f.populate("CONFIRMED", OLD);
    let mut server = crate::http::Server::new(open(&f.host.fake.db, f.app.contract.clone()), "http://localhost", false, false);
    server.calendars = Some(f.host.clone());
    let session = crate::users::start_session(&server.app.db, "admin").unwrap();
    let bearer = crate::auth::create(&server.app.db, "owner-key", Scope::Owner, &[]).unwrap();
    let shown = preview(&f.app, f.fake(), &f.host.store, || f.now(), NAME).unwrap();
    f.calls(&["find"]);
    let send = |server: &mut crate::http::Server, credential| server.handle(&crate::http::Request {
        method: "POST".into(), path: "/api/v1/calendars/training/send".into(), query: String::new(),
        body: json!({"entity":"Session","record":"s","account":shown["account"],"calendar_id":shown["calendar_id"],"expected_event":shown["items"][0]["event"]}).to_string().into_bytes(),
        headers: vec![credential, ("Content-Type".into(),"application/json".into())],
        peer_loopback: true, peer_ip: Some("127.0.0.1".into()),
    });
    let refused = send(&mut server, ("Authorization".into(), format!("Bearer {bearer}")));
    assert_eq!(refused.status,403);
    assert_eq!(serde_json::from_slice::<Value>(&refused.body).unwrap()["error"]["code"],"screen_only");
    let result = send(&mut server, ("Cookie".into(), crate::users::set_cookie(&session, false)));
    assert_eq!(result.status,200);
    assert_eq!(serde_json::from_slice::<Value>(&result.body).unwrap()["state"],"synced");
    f.calls(&["find","create"]);
}

#[test]
fn missed_update_and_delete_replies_are_reconciled_before_another_write() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.tick();
    f.calls(&["find","create"]);
    f.booking("CONFIRMED", "Changed");
    f.fake().fault("update", Fault::LostReply);
    f.tick();
    f.calls(&["get","update"]);
    f.advance(MIN);
    f.tick();
    f.calls(&["get"]);
    assert_eq!(f.row("s").state,"synced");
    f.booking("CANCELLED", TITLE);
    f.fake().fault("delete", Fault::LostReply);
    f.tick();
    f.calls(&["get","delete"]);
    f.advance(MIN);
    f.tick();
    f.calls(&["get"]);
    assert!(storage::live(&f.app.db,"Session","s",NAME).unwrap().is_none());
}

#[test]
fn provider_reads_recheck_the_record_linked_values_and_live_contract() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.after_read("find", |db| {
        db.execute("UPDATE Booking SET data=?1 WHERE id='b'", [json!({"status":"CONFIRMED","title":"Changed during lookup"}).to_string()]).unwrap();
    });
    f.tick();
    f.calls(&["find"]);
    f.tick();
    f.calls(&["find", "create"]);

    f.booking("CANCELLED", TITLE);
    f.fake().remove_by_hand();
    f.after_read("get", |db| {
        db.execute("UPDATE Booking SET data=?1 WHERE id='b'", [json!({"status":"CONFIRMED","title":TITLE}).to_string()]).unwrap();
    });
    f.tick();
    f.calls(&["get"]);
    assert_eq!(f.row("s").state, "synced");
    f.tick();
    f.calls(&["get"]);
    assert_eq!(f.row("s").attention_kind.as_deref(), Some("deleted"));

    f.session("two", NEW);
    f.after_read("find", |db| {
        let yaml = CONTRACT.split("    calendar_push:").next().unwrap();
        db.execute("INSERT INTO _contract_versions(yaml) VALUES(?1)", [yaml]).unwrap();
    });
    f.tick();
    f.calls(&["find"]);
    f.tick();
    f.calls(&[]);
    assert_eq!(f.row("two").state, "kept");
}

#[test]
fn manual_approval_recreate_and_send_recheck_after_reading() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.tick();
    f.calls(&["find", "create"]);
    f.fake().edit("original", |remote| remote.guests.push(Guest::new(EXTRA)));
    f.booking("CONFIRMED", "Changed");
    f.tick();
    f.calls(&["get"]);
    let decision = f.row("s").public()["id"].as_str().unwrap().to_owned();
    let change_trainer = |db: rusqlite::Connection| {
        db.execute("UPDATE Session SET data=?1 WHERE id='s'", [json!({"booking":"b","day":"2027-01-10","trainer":NEW}).to_string()]).unwrap();
    };
    f.after_read("get", change_trainer);
    assert_eq!(f.resolve(&decision, Resolution::Approve).unwrap_err().1, "event_changed");
    f.calls(&["get"]);
    assert_eq!(f.row("s").public()["id"], decision);

    f.session("s", OLD);
    f.fake().remove_by_hand();
    assert_eq!(f.resolve(&decision, Resolution::Approve).unwrap_err().1, "event_changed");
    f.calls(&["get"]);
    let decision = f.row("s").public()["id"].as_str().unwrap().to_owned();
    f.after_read("find", change_trainer);
    assert_eq!(f.resolve(&decision, Resolution::Recreate).unwrap_err().1, "event_changed");
    f.calls(&["find"]);
    assert_eq!(f.row("s").public()["id"], decision);
    f.tick();
    f.calls(&[]);

    let f = Fixture::new(true);
    f.populate("CONFIRMED", OLD);
    let shown = preview(&f.app, f.fake(), &f.host.store, || f.now(), NAME).unwrap();
    f.calls(&["find"]);
    let event = serde_json::from_value(shown["items"][0]["event"].clone()).unwrap();
    f.after_read("find", change_trainer);
    assert_eq!(send_one(&f.app, f.fake(), &f.host.store, || f.now(), NAME, "Session", "s", ACCOUNT, "original", event).unwrap_err().1, "event_changed");
    f.calls(&["find"]);
}

#[test]
fn dispatch_rechecks_ends_after_provider_preparation() {
    for (method, end) in [("create", NOW + 9 * DAY + 9 * 60 * MIN), ("update", NOW + 9 * DAY + 2 * 60 * MIN),
        ("delete", NOW + 9 * DAY + 3 * 60 * MIN)] {
        let f = Fixture::new(true);
        f.configure(true);
        f.populate("CONFIRMED", OLD);
        if method != "create" {
            f.tick();
            f.calls(&["find", "create"]);
            if method == "delete" {
                f.fake().edit("original", |event| event.event.end = end);
                f.booking("CANCELLED", TITLE);
            } else {
                f.put("Session", "s", json!({"booking":"b","day":"2027-01-10","trainer":OLD,"ends":"10:00"}));
            }
        }
        let host = f.host.clone();
        *f.fake().before.lock().unwrap() = Some((method, Box::new(move || host.clock.store(end, Ordering::Relaxed))));
        f.tick();
        f.calls(&[if method == "create" { "find" } else { "get" }]);
        assert_eq!(f.now(), end);
    }
}

#[test]
fn stale_revisions_retry_the_read_and_unknown_attendee_types_need_attention() {
    for (method, status) in [("update", "CONFIRMED"), ("delete", "CANCELLED")] {
        let f = Fixture::new(true);
        f.configure(true);
        f.populate("CONFIRMED", OLD);
        f.tick();
        f.calls(&["find", "create"]);
        f.fake().edit("original", |remote| remote.revision = Some("old-revision".into()));
        f.booking(status, "Changed");
        let host = f.host.clone();
        *f.fake().before.lock().unwrap() = Some((method, Box::new(move || host.fake.edit("original", |remote| {
            remote.revision = Some("new-revision".into());
            remote.guests[0].kind = None;
        }))));
        f.tick();
        f.calls(&["get", method]);
        assert_eq!(f.row("s").state, "error");
        f.advance(MIN);
        f.tick();
        f.calls(&["get"]);
        assert_eq!(f.row("s").attention_kind.as_deref(), Some("guests"));
    }
}

#[test]
fn lost_hold_create_does_not_claim_a_guest_added_by_hand() {
    let f = Fixture::new(true);
    f.configure(true);
    f.populate("HELD", OLD);
    f.fake().fault("create", Fault::LostReply);
    f.tick();
    f.calls(&["find", "create"]);
    f.fake().edit("original", |remote| remote.guests.push(Guest::new(OLD)));
    f.booking("CONFIRMED", TITLE);
    f.tick();
    f.calls(&["find"]);
    assert_eq!(f.row("s").attendee, None);
    assert_eq!(f.row("s").attention_kind.as_deref(), Some("guests"));
    f.booking("CANCELLED", TITLE);
    f.tick();
    f.calls(&[]);
}

#[test]
fn removal_commits_kept_rows_before_publishing_settings() {
    let mut f = Fixture::new(true);
    f.configure(true);
    f.populate("CONFIRMED", OLD);
    f.tick();
    let owner = actor(Scope::Owner, Via::Screen, false);

    f.app.db.execute_batch("PRAGMA foreign_keys=ON;
        CREATE TABLE remove_parent(id INTEGER PRIMARY KEY);
        CREATE TABLE remove_child(parent INTEGER REFERENCES remove_parent(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER fail_keep AFTER UPDATE ON _calendar_events WHEN NEW.state='kept'
        BEGIN INSERT INTO remove_child VALUES(1); END;").unwrap();
    assert!(f.path(&owner, "DELETE", "/training", json!({"confirm":true})).is_err());
    assert_eq!(f.row("s").state, "synced");
    assert!(f.host.store.load().unwrap().calendars.contains_key(NAME));
    f.app.db.execute_batch("DROP TRIGGER fail_keep").unwrap();

    let lock = f.base.join("connectors/calendars.settings.publish.lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    assert_eq!(f.path(&owner, "DELETE", "/training", json!({"confirm":true})).unwrap_err().1, "calendar_settings");
    assert_eq!(f.row("s").state, "kept");
    assert!(f.host.store.load().unwrap().calendars.contains_key(NAME));
    fs::remove_dir(lock).unwrap();
    assert_eq!(f.path(&owner, "DELETE", "/training", json!({"confirm":true})).unwrap()["removed"], true);
}

#[test]
fn enabling_and_sending_require_the_preview_destination_in_production() {
    let mut f = Fixture::new(true);
    f.populate("CONFIRMED", OLD);
    let owner = actor(Scope::Owner, Via::Screen, false);
    let shown = f.path(&owner, "GET", "/training/preview", json!({})).unwrap();
    assert_eq!(shown["account"], ACCOUNT);
    assert_eq!(shown["calendar_id"], "original");
    let enable = json!({"enabled":true,"account":shown["account"],"calendar_id":shown["calendar_id"]});
    let send = json!({"entity":"Session","record":"s","account":shown["account"],"calendar_id":shown["calendar_id"],"expected_event":shown["items"][0]["event"]});
    assert_eq!(f.path(&owner, "PUT", "/training", json!({"enabled":true})).unwrap_err().0, 400);
    f.path(&owner, "PUT", "/training", json!({"calendar_id":"new"})).unwrap();
    f.calls(&["find", "list"]);
    for (method, path, request) in [("PUT", "/training", enable.clone()), ("POST", "/training/send", send)] {
        let error = f.path(&owner, method, path, request).unwrap_err();
        assert_eq!((error.0, error.1, error.2.as_str()), (409, "event_changed", "The calendar changed. Open the preview again."));
    }
    f.calls(&[]);
    assert!(!f.host.store.load().unwrap().calendars[NAME].enabled);
    let mut f = Fixture::new(false);
    assert_eq!(f.path(&owner, "PUT", "/training", enable).unwrap_err().0, 409);
    assert!(!f.host.store.load().unwrap().calendars[NAME].enabled);
}

#[test]
fn send_one_requires_the_event_and_only_allows_unfinished_creates() {
    let mut f = Fixture::new(true);
    f.populate("CONFIRMED", OLD);
    let owner = actor(Scope::Owner, Via::Screen, false);
    let shown = f.path(&owner, "GET", "/training/preview", json!({})).unwrap();
    f.calls(&["find"]);
    let mut send = json!({"entity":"Session","record":"s","account":ACCOUNT,"calendar_id":"original"});
    assert_eq!(f.path(&owner, "POST", "/training/send", send.clone()).unwrap_err().0, 400);
    f.calls(&[]);
    send["expected_event"] = shown["items"][0]["event"].clone();
    f.fake().fault("create", Fault::LostReply);
    assert_eq!(f.path(&owner, "POST", "/training/send", send.clone()).unwrap()["state"], "creating");
    f.calls(&["find", "create"]);
    assert_eq!(f.path(&owner, "POST", "/training/send", send.clone()).unwrap()["state"], "synced");
    f.calls(&["find"]);
    f.booking("CANCELLED", TITLE);
    assert_eq!(f.path(&owner, "POST", "/training/send", send.clone()).unwrap_err().1, "event_changed");
    f.calls(&[]);
    f.configure(true);
    f.tick();
    f.calls(&["get", "delete"]);
    f.booking("CONFIRMED", TITLE);
    assert_eq!(f.path(&owner, "POST", "/training/send", send).unwrap_err().1, "event_changed");
    f.calls(&[]);
}

#[test]
fn switch_off_interrupts_the_tick_and_survives_a_concurrent_settings_save() {
    let mut f = Fixture::new(true);
    let owner = actor(Scope::Owner, Via::Screen, false);
    f.populate("CONFIRMED", OLD);
    f.session("two", NEW);
    for method in ["find", "list"] {
        f.configure(true);
        let contract = f.app.contract.clone();
        let database = f.fake().db.clone();
        let screen = owner.clone();
        f.after_read(method, move |_| {
            let mut app = open(&database, contract);
            let put = |app: &mut App, body: Value| crate::route(app, &screen, "PUT", "/api/v1/calendars/training", &body.to_string());
            assert_eq!(put(&mut app, json!({"enabled":true,"account":ACCOUNT,"calendar_id":"original"})).unwrap_err().1, "busy");
            assert_eq!(put(&mut app, json!({"enabled":false})).unwrap().1["enabled"], false);
        });
        if method == "find" { f.tick(); }
        else {
            let reply = f.path(&owner, "PUT", "/training", json!({"calendar_id":"original"})).unwrap();
            assert_eq!(reply["calendar_name"], "Original");
            assert_eq!(reply["enabled"], false);
        }
        f.calls(&[method]);
        assert!(!f.host.store.load().unwrap().calendars[NAME].enabled);
    }
    assert_eq!(f.count(), 1);
}

#[test]
fn tick_provider_budget_resumes_at_later_rows() {
    let f = Fixture::new(true);
    f.configure(true);
    f.booking("CONFIRMED", TITLE);
    for i in 0..45 { f.session(&format!("{i:02}"), OLD); }
    for _ in 0..3 { f.tick(); }
    assert_eq!(f.fake().calls().iter().filter(|call| call.method == "create").count(), 45);
    f.advance(DAY);
    f.session("z", NEW);
    f.tick();
    let first = f.fake().calls();
    assert!(!first.is_empty() && first.len() <= 40);
    assert!(first.iter().all(|call| call.method == "get"));
    f.tick();
    let next = f.fake().calls();
    assert!(next.len() <= 40 && next.iter().any(|call| call.method == "create"));
    assert_eq!(f.row("z").state, "synced");
}

#[test]
fn calendar_preview_and_tracking_check_the_linked_record_field_grant() {
    let mut contract = crate::changes::parse_and_check(CONTRACT).unwrap();
    contract["roles"] = json!({"staff": {}});
    contract["entities"]["Booking"]["access"] = json!([
        {"roles":["staff"], "allow":["read"], "fields":["status"]},
        {"roles":["staff"], "allow":["read"], "where":"title == 'Open workshop'"},
    ]);
    let mut f = Fixture::with_contract(true, contract);
    f.populate("CONFIRMED", OLD);
    f.configure(true);
    f.tick();
    let reader = Actor { roles: vec!["staff".into()], all_data: false, scope: Scope::Owner,
        via: Via::Screen, ..crate::auth::dev_actor() };
    let preview = format!("/{NAME}/preview");
    assert_eq!(f.path(&reader, "GET", &preview, Value::Null).unwrap()["items"], json!([]));
    assert_eq!(f.path(&reader, "GET", "/events", Value::Null).unwrap()["total"], 0);
    assert_eq!(f.path(&reader, "GET", "", Value::Null).unwrap()["calendars"][0]["on_calendar"], 0);
    let tracked = f.row("s");
    let resolve = format!("/events/{}/resolve", tracked.id);
    let send = format!("/{NAME}/send");
    let payload = json!({"entity":"Session", "record":"s", "account":ACCOUNT,
        "calendar_id":"original", "expected_event":tracked.last_sent});
    f.calls(&["find", "create"]);
    assert_eq!(f.path(&reader, "POST", &send, payload).unwrap_err().0, 404);
    assert_eq!(f.path(&reader, "POST", &resolve, json!({"action":"keep"})).unwrap_err().0, 404);
    assert_eq!(f.row("s").state, "synced");
    f.calls(&[]);
    f.booking("CONFIRMED", "Open workshop");
    let item = f.path(&reader, "GET", &preview, Value::Null).unwrap();
    assert_eq!(item["items"][0]["event"]["title"], "Open workshop (booking)");
    assert_eq!(f.path(&reader, "GET", "/events", Value::Null).unwrap()["total"], 1);
}

#[test]
fn a_paused_app_leaves_the_calendar_alone_and_catches_up() {
    let f = Fixture::new(true);
    f.populate("CONFIRMED", OLD);
    f.configure(true);
    let pause = |on: i64| {
        f.app.db.execute("INSERT INTO _paused VALUES (1,?1,0) ON CONFLICT(singleton) DO UPDATE SET paused=?1", params![on]).unwrap();
    };
    pause(1);
    f.tick();
    f.calls(&[]);
    pause(0);
    f.tick();
    f.calls(&["find", "create"]);
}
