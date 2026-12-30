use basewright_core::{iso, performance::{self, Host, Label, Order, Query, Range, Screen, ScreenTiming, Sort, Window}, unix_millis};
use serde_json::{json, Value};
use std::{cmp::Ordering, collections::{BTreeMap, BTreeSet, HashMap, VecDeque}, ops::RangeInclusive};
use std::path::{Path, PathBuf};
use std::sync::{atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed}, mpsc, Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

const SLOT: u64 = 5 * 60 * 1_000;
const HOUR: u64 = 12 * SLOT;
const DAY: u64 = 24 * HOUR;
const KEPT_DAYS: u64 = 7;
const WEEK: u64 = KEPT_DAYS * DAY;
const LABELS: usize = 400;
const SLOW_CALLS: usize = 500;
const SLOW_US: u64 = 1_000_000;
const PENDING: usize = 4096;
const PENDING_SCREEN_BATCHES: usize = PENDING / performance::SCREEN_BATCH_LIMIT;
const BUCKETS: usize = 120;

pub fn path(contract: &str, db: &str) -> PathBuf {
    crate::remote_access::Paths::for_server(contract, db).dir.join("performance.json")
}

pub fn micros(time: Duration) -> u64 { time.as_micros().min(u128::from(u64::MAX)) as u64 }
fn ms(us: u64) -> f64 { us as f64 / 1_000.0 }
fn slot(at: u64, width: u64) -> u64 { at / width * width }
fn fine_cutoff(now: u64) -> u64 { slot(now.saturating_sub(25 * HOUR), SLOT) }

// Four buckets per doubling, with each bucket represented by its upper bound.
fn bucket(us: u64) -> usize {
    let power = us.max(4).ilog2() - 2;
    let quarter = (us >> power).saturating_sub(4);
    (4 * power as usize + quarter as usize).min(BUCKETS - 1)
}

#[derive(Clone, Copy, Default)]
pub struct Times {
    pub total: u64,
    pub wait: u64,
    pub core: u64,
    pub database: u64,
    pub held: u64,
}

impl Times {
    fn values(self) -> [u64; 5] { [self.total, self.wait, self.core, self.database, self.held] }
    fn from(values: [u64; 5]) -> Self {
        let [total, wait, core, database, held] = values;
        Self { total, wait, core, database, held }
    }
}

pub struct Sample {
    pub label: Label,
    pub status: u16,
    pub times: Times,
    pub queries: u64,
    pub holder: Option<String>,
}

#[derive(Clone)]
struct Call {
    at: u64,
    sample: Arc<Sample>,
    load: Option<f64>,
}

impl Call {
    fn answer(&self) -> Value {
        let s = &self.sample;
        json!({"at": iso(self.at), "label": s.label.name, "status": s.status, "total": ms(s.times.total),
            "wait": ms(s.times.wait), "core": ms(s.times.core), "database": ms(s.times.database), "held": ms(s.times.held),
            "queries": s.queries, "holder": s.holder, "load": self.load})
    }
}

#[derive(Clone)]
struct Totals {
    count: u64,
    errors: u64,
    queries: u64,
    histogram: [u32; BUCKETS],
    sum: [u64; 5],
    max: [u64; 5],
}

impl Default for Totals {
    fn default() -> Self {
        Self { count: 0, errors: 0, queries: 0, histogram: [0; BUCKETS], sum: [0; 5], max: [0; 5] }
    }
}

impl Totals {
    fn add(&mut self, sample: &Sample) {
        self.errors = self.errors.saturating_add(u64::from((500..600).contains(&sample.status)));
        self.queries = self.queries.saturating_add(sample.queries);
        self.add_times(sample.times.values());
    }

    fn add_times(&mut self, times: [u64; 5]) {
        self.count = self.count.saturating_add(1);
        let hits = &mut self.histogram[bucket(times[0])];
        *hits = hits.saturating_add(1);
        for (i, us) in times.into_iter().enumerate() {
            self.sum[i] = self.sum[i].saturating_add(us);
            self.max[i] = self.max[i].max(us);
        }
    }

    fn merge(&mut self, old: &Self) {
        self.count = self.count.saturating_add(old.count);
        self.errors = self.errors.saturating_add(old.errors);
        self.queries = self.queries.saturating_add(old.queries);
        for (hit, n) in self.histogram.iter_mut().zip(old.histogram) { *hit = hit.saturating_add(n); }
        for i in 0..self.sum.len() {
            self.sum[i] = self.sum[i].saturating_add(old.sum[i]);
            self.max[i] = self.max[i].max(old.max[i]);
        }
    }

    fn percentile(&self, percent: u64) -> u64 {
        let rank = self.count.saturating_mul(percent).div_ceil(100);
        let mut count = 0;
        for (i, n) in self.histogram.iter().enumerate() {
            count += u64::from(*n);
            if count >= rank && i < BUCKETS - 1 { return (((5 + (i % 4) as u64) << (i / 4)) - 1).min(self.max[0]); }
        }
        self.max[0]
    }

    fn answer(&self, label: &Label) -> Value {
        let average = |us| ms(us) / self.count as f64;
        let [total, wait, core, database, held] = self.sum;
        json!({"label": label.name, "kind": label.kind, "entity": label.entity, "background": label.background,
            "count": self.count, "errors": self.errors, "p50": ms(self.percentile(50)), "p95": ms(self.percentile(95)), "max": ms(self.max[0]),
            "wait": average(wait), "database": average(database), "server_work": average(total.saturating_sub(wait).saturating_sub(database)),
            "core": average(core), "held": average(held), "queries": self.queries as f64 / self.count as f64})
    }

    fn screen_answer(&self, (screen, name): &ScreenLabel) -> Value {
        let average = |us| ms(us) / self.count as f64;
        let [_, network, server, drawing, _] = self.sum;
        json!({"screen": screen.as_str(), "name": name, "count": self.count,
            "p50": ms(self.percentile(50)), "p95": ms(self.percentile(95)), "max": ms(self.max[0]),
            "network": average(network), "server": average(server), "drawing": average(drawing)})
    }
}

type ScreenLabel = (Screen, String);
type Labels<K = Label> = HashMap<K, Totals>;
type Slots<K = Label> = BTreeMap<u64, Arc<Labels<K>>>;

fn bounded_label(labels: &Labels, label: Label) -> Label {
    // Leave room for overflow and for the background refresh even in a busy slot.
    let room = labels.len() < LABELS - 2 || (labels.len() == LABELS - 2 && labels.keys().any(|l| l.background));
    if room || label.background || labels.contains_key(&label) { label } else { Label::other() }
}

fn bounded_screen(labels: &Labels<ScreenLabel>, label: ScreenLabel) -> Option<ScreenLabel> {
    (labels.len() < LABELS || labels.contains_key(&label)).then_some(label)
}

fn expire_slots<K: Clone + Ord + std::hash::Hash>(recent: &mut Slots<K>, hours: &mut Slots<K>, now: u64,
    bound: impl Fn(&Labels<K>, K) -> Option<K>) {
    let week_ago = now.saturating_sub(WEEK);
    let fine_cutoff = fine_cutoff(now);
    while let Some((&at, _)) = recent.first_key_value().filter(|(at, _)| **at < fine_cutoff) {
        let Some(old) = recent.remove(&at) else { break };
        if at.saturating_add(SLOT) <= week_ago { continue; }
        let labels = Arc::make_mut(hours.entry(slot(at, HOUR)).or_default());
        let mut old: Vec<_> = old.iter().collect();
        old.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        for (label, totals) in old {
            if let Some(label) = bound(labels, label.clone()) {
                labels.entry(label).or_default().merge(totals);
            }
        }
    }
    hours.retain(|&at, _| at.saturating_add(HOUR) > week_ago);
}

fn ranked<K: Clone + Ord + std::hash::Hash>(slots: (&Slots<K>, &Slots<K>), range: &RangeInclusive<i64>, cutoff: u64, query: Query,
    include: impl Fn(&K) -> bool, by_name: impl Fn(&K, &K) -> Ordering, answer: impl Fn(&Totals, &K) -> Value) -> Vec<Value> {
    if range.is_empty() { return Vec::new(); }
    let mut totals: Labels<K> = HashMap::new();
    let (recent, hours) = slots;
    let (from, to) = (*range.start() as u64, *range.end() as u64);
    let recent = recent.range(slot(from, SLOT)..=slot(to, SLOT));
    // Include each overlapping hourly slot in full. The hour containing the cutoff only
    // holds the samples already removed from recent, so its coverage ends at the cutoff.
    let hours = (from < cutoff).then(|| hours.range(slot(from, HOUR)..=slot(to.min(cutoff - 1), HOUR)));
    for (_, labels) in recent.chain(hours.into_iter().flatten()) {
        for (label, count) in labels.iter().filter(|(label, _)| include(label)) {
            totals.entry(label.clone()).or_default().merge(count);
        }
    }
    let mut ranked: Vec<_> = totals.iter().map(|(label, total)| {
        let value = match query.sort {
            Sort::Name => 0, Sort::Count => total.count, Sort::P50 => total.percentile(50),
            Sort::P95 => total.percentile(95), Sort::Max => total.max[0],
        };
        (value, label, total)
    }).collect();
    ranked.sort_unstable_by(|a, b| {
        let primary = if query.sort == Sort::Name { by_name(a.1, b.1) } else { a.0.cmp(&b.0) };
        let directed = if query.order == Order::Asc { primary } else { primary.reverse() };
        directed.then_with(|| by_name(a.1, b.1)).then_with(|| a.1.cmp(b.1))
    });
    ranked.into_iter().take(100).map(|(_, label, total)| answer(total, label)).collect()
}

#[derive(Clone, Default)]
struct Activity { peak: usize, load: Option<f64>, threads_busy: bool, machine_busy: bool }

#[derive(Clone)]
struct History {
    since: u64,
    cores: usize,
    threads: usize,
    recent: Slots,
    hours: Slots,
    recent_screens: Slots<ScreenLabel>,
    screen_hours: Slots<ScreenLabel>,
    activity: BTreeMap<u64, Activity>,
    slow: VecDeque<Call>,
}

impl History {
    fn new(since: u64, cores: usize, threads: usize) -> Self {
        Self { since, cores, threads, recent: BTreeMap::new(), hours: BTreeMap::new(),
            recent_screens: BTreeMap::new(), screen_hours: BTreeMap::new(), activity: BTreeMap::new(), slow: VecDeque::new() }
    }

    fn activity(&mut self, at: u64, peak: usize, load: Option<f64>) {
        let a = self.activity.entry(slot(at, SLOT)).or_default();
        a.peak = a.peak.max(peak);
        a.threads_busy |= peak >= self.threads;
        if let Some(load) = load {
            a.load = Some(a.load.map_or(load, |old| old.max(load)));
            a.machine_busy |= load >= self.cores as f64;
        }
    }

    fn record(&mut self, at: u64, mut sample: Sample, active: usize, load: Option<f64>) {
        if sample.status == 401 { return; }
        let labels = Arc::make_mut(self.recent.entry(slot(at, SLOT)).or_default());
        sample.label = bounded_label(labels, sample.label);
        labels.entry(sample.label.clone()).or_default().add(&sample);
        self.activity(at, active, load);
        if sample.times.total >= SLOW_US {
            let index = self.slow.partition_point(|call| call.at <= at);
            self.slow.insert(index, Call { at, sample: Arc::new(sample), load });
            if self.slow.len() > SLOW_CALLS { self.slow.pop_front(); }
        }
    }

    fn expire(&mut self, now: u64) {
        let week_ago = now.saturating_sub(WEEK);
        self.activity.retain(|&at, _| at.saturating_add(SLOT) > week_ago);
        self.slow.retain(|call| call.at >= week_ago);
        expire_slots(&mut self.recent, &mut self.hours, now, |labels, label| Some(bounded_label(labels, label)));
        expire_slots(&mut self.recent_screens, &mut self.screen_hours, now, bounded_screen);
    }

    fn record_screen(&mut self, at: u64, timing: ScreenTiming) {
        let labels = Arc::make_mut(self.recent_screens.entry(slot(at, SLOT)).or_default());
        let Some(label) = bounded_screen(labels, (timing.screen, timing.name)) else { return; };
        let times = [timing.total, timing.network, timing.server, timing.drawing, 0.0].map(|ms| (ms * 1000.0).round() as u64);
        labels.entry(label).or_default().add_times(times);
    }

    fn answer(&self, now: u64, query: Query) -> Value {
        let kept_from = now.saturating_sub(WEEK);
        let (from, to) = match query.range {
            Range::Kept => (kept_from as i64, now as i64),
            Range::Legacy(window) | Range::Rolling(window) => {
                let span = match window { Window::Hour => HOUR, Window::Day => DAY, Window::Week => WEEK };
                (now.saturating_sub(span) as i64, now as i64)
            }
            Range::Dates { from, to } => (from.unwrap_or(kept_from as i64), to.unwrap_or(now as i64)),
        };
        let from = from.max(kept_from as i64);
        let to = to.min(now as i64);
        let range = from..=to;
        let empty_range = from > to;
        let cutoff = fine_cutoff(now);
        let calls = ranked((&self.recent, &self.hours), &range, cutoff, query, |label| !label.background,
            |a, b| a.name.cmp(&b.name), Totals::answer);
        let screens = ranked((&self.recent_screens, &self.screen_hours), &range, cutoff, query, |_| true,
            |a, b| (a.0.as_str(), &a.1).cmp(&(b.0.as_str(), &b.1)), Totals::screen_answer);
        let slow: Vec<_> = self.slow.iter().rev().filter(|c| range.contains(&(c.at as i64))).collect();
        let mut answer = json!({"available": true, "since": iso(self.since), "cores": self.cores, "threads": self.threads,
            "from": iso(from.clamp(kept_from as i64, now as i64) as u64), "to": iso(to.clamp(kept_from as i64, now as i64) as u64),
            "kept_days": KEPT_DAYS, "empty_range": empty_range, "sort": query.sort.as_str(), "order": query.order.as_str(),
            "screens": screens, "calls": calls, "slow_calls": slow.iter().take(100).map(|call| call.answer()).collect::<Vec<_>>(), "moments": self.moments(&slow)});
        if let Range::Legacy(window) = query.range { answer["window"] = json!(window.as_str()); }
        answer
    }

    fn moments(&self, slow: &[&Call]) -> Vec<Value> {
        let mut moments = Vec::new();
        for calls in slow.chunk_by(|a, b| slot(a.at, SLOT) - slot(b.at, SLOT) <= SLOT).take(20) {
            let newest = calls[0].at;
            let oldest = calls[calls.len() - 1].at;
            let mut labels = BTreeSet::new();
            let mut causes = BTreeSet::new();
            for call in calls {
                let s = &call.sample;
                labels.insert(&s.label.name);
                let activity = self.activity.get(&slot(call.at, SLOT));
                let machine = activity.is_some_and(|a| a.machine_busy);
                let threads = activity.is_some_and(|a| a.threads_busy);
                let waiting = s.times.wait >= s.times.total.div_ceil(2);
                let database = s.times.database >= s.times.total.div_ceil(2);
                for (seen, cause, holder) in [(machine, "machine_busy", None), (threads, "threads_busy", None),
                    (waiting, "waiting", s.holder.as_deref()), (database, "database", None),
                    (!(machine || threads || waiting || database), "server_work", None)] {
                    if seen { causes.insert((cause, holder)); }
                }
            }
            let causes: Vec<_> = causes.into_iter().map(|(kind, holder)| json!({"kind": kind, "holder": holder})).collect();
            moments.push(json!({"from": iso(oldest), "to": iso(newest), "count": calls.len(), "labels": labels, "causes": causes}));
        }
        moments
    }
}

fn save_label(label: &Label) -> Value { json!([label.name, label.kind, label.entity, label.background]) }

fn read_label(value: &Value) -> Option<Label> {
    let kind = match value[1].as_str()? {
        "other" => "other", "rest" => "rest", "mcp" => "mcp", "view" => "view", "export" => "export", "list" => "list",
        "read" => "read", "create" => "create", "update" => "update", "delete" => "delete", _ => return None,
    };
    let name = value[0].as_str()?;
    let background = value[3].as_bool()?;
    if background != (name == "GET /api/v1/live") { return None; }
    Some(Label { name: name.into(), kind,
        entity: nullable(value.get(2)?, |v| v.as_str().map(str::to_owned))?, background })
}

fn nullable<T>(value: &Value, get: impl FnOnce(&Value) -> Option<T>) -> Option<Option<T>> {
    if value.is_null() { Some(None) } else { get(value).map(Some) }
}

fn numbers<const N: usize>(value: &Value) -> Option<[u64; N]> {
    let mut out = [0; N];
    let values = value.as_array()?.iter();
    if values.len() != N { return None; }
    for (n, v) in out.iter_mut().zip(values) { *n = v.as_u64()?; }
    Some(out)
}

fn save_slots<K>(slots: &Slots<K>, label_value: impl Fn(&K) -> Value) -> Value {
    Value::Array(slots.iter().map(|(at, labels)| {
        let labels: Vec<_> = labels.iter().map(|(label, t)| {
            let histogram: Vec<_> = t.histogram.iter().enumerate().filter(|(_, n)| **n != 0).collect();
            json!([label_value(label), t.count, t.errors, t.queries, t.sum, t.max, histogram])
        }).collect();
        json!([at, labels])
    }).collect())
}

fn read_slots<K: Eq + std::hash::Hash>(value: &Value, width: u64, read_key: impl Fn(&Value) -> Option<K>) -> Option<Slots<K>> {
    value.as_array()?.iter().map(|entry| {
        let at = entry[0].as_u64()?;
        let rows = entry[1].as_array()?;
        if at % width != 0 || rows.len() > LABELS { return None; }
        let labels = rows.iter().map(|row| {
            let mut histogram = [0; BUCKETS];
            for hit in row[6].as_array()? {
                let [bucket, count] = numbers(hit)?;
                *histogram.get_mut(usize::try_from(bucket).ok()?)? = u32::try_from(count).ok()?;
            }
            let totals = Totals { count: row[1].as_u64()?, errors: row[2].as_u64()?, queries: row[3].as_u64()?,
                sum: numbers(&row[4])?, max: numbers(&row[5])?, histogram };
            if totals.count == 0 || totals.errors > totals.count { return None; }
            Some((read_key(&row[0])?, totals))
        }).collect::<Option<Labels<K>>>()?;
        Some((at, Arc::new(labels)))
    }).collect()
}

fn save_screen((screen, name): &ScreenLabel) -> Value { json!([screen.as_str(), name]) }

fn read_screen(value: &Value) -> Option<ScreenLabel> {
    Some((Screen::parse(value[0].as_str()?)?, value[1].as_str()?.into()))
}

impl History {
    fn save(&self, path: &Path) -> Result<(), String> {
        let slow: Vec<_> = self.slow.iter().map(|call| {
            let s = &call.sample;
            json!([call.at, save_label(&s.label), s.status, s.times.values(), s.queries, s.holder, call.load])
        }).collect();
        let activity: Vec<_> = self.activity.iter().map(|(at, a)| json!([at, a.peak, a.load, a.threads_busy, a.machine_busy])).collect();
        let file = json!({"version": 1, "since": self.since, "cores": self.cores, "threads": self.threads,
            "recent": save_slots(&self.recent, save_label), "hours": save_slots(&self.hours, save_label), "slow": slow, "activity": activity,
            "screens": {"recent": save_slots(&self.recent_screens, save_screen), "hours": save_slots(&self.screen_hours, save_screen)}});
        crate::remote_access::write_private(path, &file.to_string())
    }

    fn read(value: &Value) -> Option<Self> {
        if value["version"].as_u64()? != 1 { return None; }
        let calls = value["slow"].as_array()?;
        if calls.len() > SLOW_CALLS { return None; }
        let mut slow = calls.iter().map(|row| {
            let sample = Sample { label: read_label(&row[1])?, status: row[2].as_u64()?.try_into().ok()?,
                times: Times::from(numbers(&row[3])?), queries: row[4].as_u64()?,
                holder: nullable(row.get(5)?, |v| v.as_str().map(str::to_owned))? };
            Some(Call { at: row[0].as_u64()?, sample: Arc::new(sample), load: nullable(row.get(6)?, Value::as_f64)? })
        }).collect::<Option<Vec<_>>>()?;
        slow.sort_by_key(|call| call.at);
        let activity = value["activity"].as_array()?.iter().map(|row| {
            let a = Activity { peak: row[1].as_u64()?.try_into().ok()?, load: nullable(row.get(2)?, Value::as_f64)?,
                threads_busy: row[3].as_bool()?, machine_busy: row[4].as_bool()? };
            Some((row[0].as_u64()?, a))
        }).collect::<Option<_>>()?;
        let cores = usize::try_from(value["cores"].as_u64()?).ok()?;
        let threads = usize::try_from(value["threads"].as_u64()?).ok()?;
        if cores == 0 || threads == 0 { return None; }
        let (recent_screens, screen_hours) = match value.get("screens") {
            Some(screens) => (read_slots(&screens["recent"], SLOT, read_screen)?, read_slots(&screens["hours"], HOUR, read_screen)?),
            None => (Slots::new(), Slots::new()),
        };
        Some(Self { since: value["since"].as_u64()?, cores, threads, recent: read_slots(&value["recent"], SLOT, read_label)?,
            hours: read_slots(&value["hours"], HOUR, read_label)?, recent_screens, screen_hours, activity, slow: slow.into() })
    }

    fn load(path: &Path) -> Result<Self, &'static str> {
        let read_error = |e: std::io::Error| match e.kind() {
            std::io::ErrorKind::NotFound => "no saved history", _ => "could not read saved history",
        };
        if !std::fs::symlink_metadata(path).map_err(read_error)?.is_file() { return Err("saved history is not a regular file"); }
        let text = std::fs::read_to_string(path).map_err(read_error)?;
        serde_json::from_str::<Value>(&text).ok().as_ref().and_then(Self::read).ok_or("saved history is damaged")
    }
}

struct Pending { at: u64, started: u64, started_active: usize, sample: Sample, active: usize, load: Option<f64> }
type PendingScreens = (u64, Vec<ScreenTiming>);

struct State { history: History, pending: mpsc::Receiver<Pending>, screens: mpsc::Receiver<PendingScreens> }

pub struct Store {
    path: PathBuf,
    state: Mutex<State>,
    pending: mpsc::SyncSender<Pending>,
    screens: mpsc::SyncSender<PendingScreens>,
    active: AtomicUsize,
    load: AtomicU64,
    save_lock: Mutex<()>,
    now: fn() -> u64,
}

pub struct Answering<'a> { store: &'a Store, started: u64, active: usize }

impl Drop for Answering<'_> {
    fn drop(&mut self) { self.store.active.fetch_sub(1, Relaxed); }
}

impl Answering<'_> {
    pub fn record(self, sample: Sample) {
        if sample.status == 401 { return; }
        let _ = self.store.pending.try_send(Pending { at: (self.store.now)(), started: self.started, started_active: self.active,
            sample, active: self.store.active.load(Relaxed), load: self.store.load() });
    }
}

static SERVER: Mutex<Option<Weak<Store>>> = Mutex::new(None);

pub fn stop_server() {
    let store = SERVER.lock().ok().and_then(|s| s.as_ref().and_then(Weak::upgrade));
    if let Some(store) = store { store.save(); }
}

impl Store {
    pub(crate) fn new(path: PathBuf, cores: usize, threads: usize, now: fn() -> u64) -> Self {
        let mut history = History::load(&path).unwrap_or_else(|reason| {
            eprintln!("basewright: performance: {reason}; starting empty");
            History::new(now(), cores, threads)
        });
        history.cores = cores;
        history.threads = threads;
        history.expire(now());
        let (pending, rx) = mpsc::sync_channel(PENDING);
        let (screens, screen_rx) = mpsc::sync_channel(PENDING_SCREEN_BATCHES);
        Self { path, state: Mutex::new(State { history, pending: rx, screens: screen_rx }), pending, screens, active: 0.into(),
            load: f64::NAN.to_bits().into(), save_lock: Default::default(), now }
    }

    pub fn start(path: PathBuf, threads: usize) -> Arc<Self> {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let store = Arc::new(Self::new(path, cores, threads, unix_millis));
        store.sample();
        if let Ok(mut current) = SERVER.lock() { *current = Some(Arc::downgrade(&store)); }
        crate::tunnel::on_stop(stop_server);
        let weak = Arc::downgrade(&store);
        if let Err(e) = std::thread::Builder::new().name("basewright-performance".into()).spawn(move || {
            let mut sample_at = Instant::now() + Duration::from_secs(60);
            let mut save_at = Instant::now() + Duration::from_secs(SLOT / 1000);
            loop {
                std::thread::sleep(Duration::from_millis(250));
                let Some(store) = weak.upgrade() else { break; };
                let now = Instant::now();
                if now >= sample_at {
                    store.sample();
                    sample_at = now + Duration::from_secs(60);
                }
                if now >= save_at {
                    store.save();
                    save_at = now + Duration::from_secs(SLOT / 1000);
                } else {
                    store.update(|_, _| ());
                }
            }
        }) { eprintln!("basewright: performance: could not start sampler: {e}"); }
        store
    }

    pub fn enter(&self) -> Answering<'_> {
        Answering { store: self, started: (self.now)(), active: self.active.fetch_add(1, Relaxed) + 1 }
    }

    fn load(&self) -> Option<f64> {
        let load = f64::from_bits(self.load.load(Relaxed));
        load.is_finite().then_some(load)
    }

    fn sample(&self) {
        let load = load_average();
        self.load.store(load.unwrap_or(f64::NAN).to_bits(), Relaxed);
        self.update(|history, now| history.activity(now, self.active.load(Relaxed), load));
    }

    fn update<T>(&self, f: impl FnOnce(&mut History, u64) -> T) -> Option<T> {
        let mut state = self.state.lock().ok()?;
        let State { history, pending, screens } = &mut *state;
        for p in pending.try_iter().take(PENDING) {
            history.activity(p.started, p.started_active, None);
            history.record(p.at, p.sample, p.active, p.load);
        }
        for (at, batch) in screens.try_iter().take(PENDING_SCREEN_BATCHES) {
            for timing in batch { history.record_screen(at, timing); }
        }
        let now = (self.now)();
        history.expire(now);
        Some(f(history, now))
    }

    fn save(&self) {
        let Ok(_save) = self.save_lock.lock() else { return; };
        if let Some(snapshot) = self.update(|history, _| history.clone()) {
            if let Err(e) = snapshot.save(&self.path) { eprintln!("basewright: performance: {e}"); }
        }
    }
}

impl Host for Store {
    fn status(&self, query: Query) -> Value {
        self.update(|history, now| (history.clone(), now))
            .map_or_else(performance::unavailable, |(history, now)| history.answer(now, query))
    }

    fn record_screens(&self, screens: Vec<ScreenTiming>) {
        let _ = self.screens.try_send(((self.now)(), screens));
    }
}

fn load_average() -> Option<f64> {
    #[cfg(unix)]
    {
        let mut load = 0.0;
        // SAFETY: getloadavg has room for the one value requested.
        (unsafe { libc::getloadavg(&mut load, 1) } == 1 && load.is_finite() && load >= 0.0).then_some(load)
    }
    #[cfg(not(unix))]
    None
}

#[derive(Default)]
pub struct WriteQueue {
    state: Mutex<WriteState>,
    ready: Condvar,
}

#[derive(Default)]
struct WriteState {
    next: u64,
    serving: u64,
    holder: Option<String>,
}

pub struct Writing<'a> {
    queue: &'a WriteQueue,
    since: Instant,
    pub wait: Duration,
    pub holder: Option<String>,
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        let mut state = self
            .queue
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.holder = None;
        state.serving += 1;
        if state.serving < state.next {
            self.queue.ready.notify_all();
        }
    }
}

impl Writing<'_> {
    pub fn held(&self) -> Duration { self.since.elapsed() }
}

impl WriteQueue {
    pub fn lock(&self, label: &str) -> Writing<'_> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Give every caller its place before waiting. A runner starting its
        // next slice must wait behind requests queued during its last slice.
        let ticket = state.next;
        state.next += 1;
        let (wait, holder) = if state.serving == ticket {
            (Duration::ZERO, None)
        } else {
            let start = Instant::now();
            let holder = state.holder.clone();
            state = self
                .ready
                .wait_while(state, |s| s.serving != ticket)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (start.elapsed(), holder)
        };
        state.holder = Some(label.into());
        Writing { queue: self, since: Instant::now(), wait, holder }
    }

    #[cfg(test)]
    pub fn try_lock(&self) -> Option<Writing<'_>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.next != state.serving {
            return None;
        }
        state.next += 1;
        state.holder = Some("Test request".into());
        Some(Writing { queue: self, since: Instant::now(), wait: Duration::ZERO, holder: None })
    }

    #[cfg(test)]
    fn waiting(&self) -> u64 {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.next - state.serving - u64::from(state.holder.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrate_tests::Dir;
    use basewright_core::{auth::{self, Scope}, http::{Request, Response, Server}};

    const NOW: u64 = 10_000 * HOUR + SLOT;
    fn now() -> u64 { NOW }
    fn sample(label: Label, total: u64) -> Sample {
        Sample { label, status: 200, times: Times { total, ..Default::default() }, queries: 0, holder: None }
    }
    fn list() -> Label { performance::label("GET", "/api/v1/records/Widget", None, &json!({"entities":{"Widget":{}}})).unwrap() }
    fn legacy(window: Window) -> Query { Query { range: Range::Legacy(window), ..Query::default() } }

    #[test]
    fn percentiles_merge_and_history_expires() {
        let mut history = History::new(NOW - WEEK, 4, 4);
        let old = slot(NOW - 26 * HOUR, HOUR);
        for i in 0..20 {
            let us = if i < 10 { 40_000 } else if i < 19 { 420_000 } else { 1_900_000 };
            let mut call = sample(list(), us);
            call.status = if i == 19 { 503 } else { 200 };
            call.times.wait = 1000;
            call.times.database = 2000;
            call.times.held = 2500;
            call.queries = 2;
            history.record(old + (i % 12) * SLOT, call, 1, Some(0.5));
        }
        let before = history.answer(NOW, legacy(Window::Week));
        assert_eq!(before["calls"][0]["count"], 20);
        assert_eq!(before["calls"][0]["errors"], 1);
        assert_eq!(before["calls"][0]["wait"], 1.0);
        assert_eq!(before["calls"][0]["database"], 2.0);
        assert_eq!(before["calls"][0]["held"], 2.5);
        assert_eq!(before["calls"][0]["queries"], 2.0);
        assert_eq!(before["calls"][0]["max"], 1900.0);
        assert_eq!(before["calls"][0]["p50"], 40.959);
        assert_eq!(before["calls"][0]["p95"], 458.751);
        history.expire(NOW);
        assert!(history.recent.is_empty());
        assert_eq!(history.hours.len(), 1);
        assert_eq!(history.answer(NOW, legacy(Window::Week)), before);
        assert_eq!(history.answer(NOW, legacy(Window::Day))["calls"], json!([]));
        let later = old + WEEK + HOUR;
        history.expire(later);
        assert!(history.hours.is_empty() && history.activity.is_empty() && history.slow.is_empty());
        assert_eq!(history.answer(later, legacy(Window::Week))["calls"], json!([]));
    }

    #[test]
    fn export_labels_survive_restart_and_hide_download_ids() {
        let c = json!({"exports":{"orders":{}}});
        for (method, path, expected) in [
            ("POST", "/api/v1/exports/orders", "POST /api/v1/exports/orders"),
            ("GET", "/api/v1/downloads/private", "GET /api/v1/downloads/:id"),
            ("POST", "/api/v1/downloads/private/cancel", "POST /api/v1/downloads/:id/cancel"),
            ("POST", "/api/v1/downloads/private/retry", "POST /api/v1/downloads/:id/retry"),
        ] {
            let label = performance::label(method, path, None, &c).unwrap();
            assert_eq!(label.name, expected);
            assert_eq!(read_label(&save_label(&label)), Some(label));
        }
    }

    #[test]
    fn labels_and_slow_calls_are_bounded() {
        let mut history = History::new(NOW - SLOT, 4, 4);
        for i in 0..(SLOW_CALLS + 15) {
            let name = format!("Widget{i}");
            let contract = json!({"entities": {(&name): {}}});
            let label = performance::label("GET", &format!("/api/v1/records/{name}"), None, &contract).unwrap();
            history.record(NOW - SLOT + i as u64, sample(label, SLOW_US), 2, None);
        }
        let live = performance::label("GET", "/api/v1/live", None, &Value::Null).unwrap();
        history.record(NOW - SLOT, sample(live, 5), 1, None);
        assert_eq!(history.recent[&(NOW - SLOT)].len(), LABELS);
        assert_eq!(history.recent[&(NOW - SLOT)][&Label::other()].count, (SLOW_CALLS + 17 - LABELS) as u64);
        assert_eq!(history.slow.len(), SLOW_CALLS);
        assert_eq!(history.slow[0].at, NOW - SLOT + 15);
        let answer = history.answer(NOW, legacy(Window::Hour));
        assert_eq!(answer["calls"].as_array().unwrap().len(), 100);
        assert_eq!(answer["slow_calls"].as_array().unwrap().len(), 100);
        assert_eq!(answer["moments"][0]["count"], SLOW_CALLS);
        history.expire(NOW + 26 * HOUR);
        assert_eq!(history.hours.values().next().unwrap().len(), LABELS);
    }

    #[test]
    fn screen_slots_fold_expire_and_keep_the_slowest_labels_first() {
        let mut history = History::new(NOW - WEEK, 2, 4);
        let old = slot(NOW - 26 * HOUR, HOUR);
        for i in 0..=LABELS {
            history.record_screen(old, ScreenTiming { screen: Screen::List, name: format!("Widget{i}"),
                total: i as f64, network: i as f64, server: 0.0, drawing: 0.0 });
        }
        assert_eq!(history.recent_screens[&old].len(), LABELS);
        let before = history.answer(NOW, legacy(Window::Week));
        assert_eq!(before["screens"].as_array().unwrap().len(), 100);
        assert_eq!(before["screens"][0]["max"], (LABELS - 1) as f64);
        let fastest = history.answer(NOW, Query { order: Order::Asc, ..Query::default() });
        assert_eq!(fastest["screens"].as_array().unwrap().len(), 100);
        assert_eq!(fastest["screens"][0]["max"], 0.0);
        assert_eq!(fastest["screens"][99]["max"], 99.0);
        assert_eq!(before["calls"], json!([]));
        assert_eq!(before["moments"], json!([]));
        history.expire(NOW);
        assert!(history.recent_screens.is_empty());
        assert_eq!(history.answer(NOW, legacy(Window::Week)), before);
        assert_eq!(history.answer(NOW, legacy(Window::Day))["screens"], json!([]));
        history.expire(old + WEEK + HOUR);
        assert!(history.screen_hours.is_empty());
    }

    #[test]
    fn ranges_use_fine_and_hourly_slots_once_at_the_merge_boundary() {
        let mut history = History::new(NOW - WEEK, 2, 4);
        let coarse = fine_cutoff(NOW) - SLOT;
        let fine = fine_cutoff(NOW);
        assert_eq!(slot(coarse, HOUR), slot(fine, HOUR));
        let past_week = slot(NOW - WEEK, HOUR) - SLOT;
        for at in [past_week, NOW - WEEK, coarse, fine, fine + SLOT] {
            history.record(at, sample(list(), SLOW_US), 1, None);
            history.record_screen(at, ScreenTiming { screen: Screen::List, name: "Widget".into(),
                total: 100.0, network: 0.0, server: 0.0, drawing: 0.0 });
        }
        history.expire(NOW);
        assert!(history.hours.contains_key(&slot(coarse, HOUR)) && history.recent.contains_key(&fine));
        let answer = |from: u64, to: u64| history.answer(NOW, Query {
            range: Range::Dates { from: Some(from as i64), to: Some(to as i64) }, ..Query::default()
        });
        for (from, to, count, slow_count) in [
            (fine, fine + SLOT, 2, 2),
            (coarse + 1, fine - 1, 1, 0), // include an overlapping hour at a partial edge
            (coarse, fine, 2, 2),
            (past_week, fine + SLOT, 4, 4),
        ] {
            let result = answer(from, to);
            assert_eq!(result["calls"][0]["count"], count);
            assert_eq!(result["screens"][0]["count"], count);
            assert_eq!(result["slow_calls"].as_array().unwrap().len(), slow_count);
            assert_eq!(result["from"], iso(from.max(NOW - WEEK)));
            assert_eq!(result["to"], iso(to));
            assert_eq!(result["kept_days"], 7);
        }
        for (from, to, edge) in [(past_week, past_week, NOW - WEEK), (NOW + SLOT, NOW + DAY, NOW)] {
            let result = answer(from, to);
            assert_eq!(result["empty_range"], true);
            assert_eq!(result["from"], iso(edge));
            assert_eq!(result["to"], iso(edge));
            for key in ["calls", "screens", "slow_calls", "moments"] { assert_eq!(result[key], json!([])); }
        }
    }

    #[test]
    fn rankings_sort_both_cards_by_each_column_and_keep_label_ties() {
        let mut history = History::new(NOW - SLOT, 2, 4);
        for (name, screen, groups) in [
            ("A", Screen::Record, [(19, 80), (1, 300), (0, 0)]),
            ("B", Screen::List, [(18, 20), (2, 200), (1, 275)]),
            ("C", Screen::List, [(17, 40), (2, 250), (0, 0)]),
        ] {
            for (count, time) in groups {
                for _ in 0..count {
                    let label = Label { name: name.into(), ..list() };
                    history.record(NOW, sample(label, time * 1000), 1, None);
                    history.record_screen(NOW, ScreenTiming { screen, name: name.into(), total: time as f64,
                        network: 0.0, server: 0.0, drawing: 0.0 });
                }
            }
        }
        let names = |answer: &Value, card: &str, key: &str| answer[card].as_array().unwrap().iter()
            .map(|row| row[key].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        for (sort, calls_asc, screens_asc) in [
            (Sort::Name, ["A", "B", "C"], ["B", "C", "A"]),
            (Sort::Count, ["C", "A", "B"], ["C", "A", "B"]),
            (Sort::P50, ["B", "C", "A"], ["B", "C", "A"]),
            (Sort::P95, ["A", "B", "C"], ["A", "B", "C"]),
            (Sort::Max, ["C", "B", "A"], ["C", "B", "A"]),
        ] {
            for order in [Order::Asc, Order::Desc] {
                let answer = history.answer(NOW, Query { sort, order, ..Query::default() });
                assert_eq!(answer["sort"], sort.as_str());
                assert_eq!(answer["order"], order.as_str());
                for (card, key, mut expected) in [("calls", "label", calls_asc), ("screens", "name", screens_asc)] {
                    if order == Order::Desc { expected.reverse(); }
                    assert_eq!(names(&answer, card, key), expected, "{sort:?} {order:?} {card}");
                }
            }
        }
        let mut ties = History::new(NOW - SLOT, 2, 4);
        for name in ["B", "A"] { ties.record(NOW, sample(Label { name: name.into(), ..list() }, 1000), 1, None); }
        for order in [Order::Asc, Order::Desc] {
            let answer = ties.answer(NOW, Query { sort: Sort::Count, order, ..Query::default() });
            assert_eq!(names(&answer, "calls", "label"), ["A", "B"]);
        }
    }

    #[test]
    fn moments_group_neighbouring_slots_and_use_observations() {
        let mut history = History::new(NOW - HOUR, 4, 3);
        let mut blocked = sample(list(), 2 * SLOW_US);
        blocked.times.wait = SLOW_US;
        blocked.holder = Some("Change updater".into());
        history.record(NOW - SLOT, blocked, 3, Some(4.0));
        let mut reading = sample(list(), 3 * SLOW_US);
        reading.times.database = 2 * SLOW_US;
        history.record(NOW, reading, 2, None);
        let live = performance::label("GET", "/api/v1/live", None, &Value::Null).unwrap();
        history.record(NOW - 3 * SLOT, sample(live, SLOW_US), 1, None);
        let answer = history.answer(NOW, legacy(Window::Hour));
        assert_eq!(answer["calls"].as_array().unwrap().len(), 1);
        assert_eq!(answer["moments"][0], json!({"from":iso(NOW - SLOT),"to":iso(NOW),"count":2,"labels":[list().name],"causes":[
            {"kind":"database","holder":null},{"kind":"machine_busy","holder":null},
            {"kind":"threads_busy","holder":null},{"kind":"waiting","holder":"Change updater"}]}));
        assert_eq!(answer["moments"][1]["causes"], json!([{"kind":"server_work","holder":null}]));
    }

    #[test]
    fn file_round_trip_and_recover_from_damage() {
        let dir = Dir::new("performance");
        let file = dir.0.join("performance.json");
        let store = Store::new(file.clone(), 2, 4, now);
        store.enter().record(sample(list(), SLOW_US));
        store.save();
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let loaded = Store::new(file.clone(), 2, 4, now);
        assert_eq!(loaded.status(legacy(Window::Day)), store.status(legacy(Window::Day)));
        std::fs::write(&file, b"{\"version\":1, \"broken\":true}").unwrap();
        let empty = Store::new(file, 2, 4, now).status(legacy(Window::Day));
        assert_eq!(empty["since"], iso(NOW));
        assert_eq!(empty["calls"], json!([]));
        assert_eq!(empty["slow_calls"], json!([]));
        assert_eq!(path("test/contract.yaml", "data/test.db"), Path::new("data/performance.json"));
        assert_eq!(path("test/contract.yaml", "postgres://localhost/sample"), Path::new("test/performance.json"));
    }

    fn fixture(store: &Arc<Store>) -> Server {
        let yaml = r#"
app: {name: example, timezone: "+08:00"}
entities:
  Widget:
    fields:
      name: {type: text}
      starts_on: {type: date}
views:
  schedule:
    on: Widget
    layout: calendar
    calendar: {date: starts_on, label: [name]}
  totals:
    on: Widget
    measures: {count: "count()"}
"#;
        let (db, contract) = crate::test_support::open(yaml);
        auth::ensure(&db).unwrap();
        let app = basewright_core::App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
        let mut server = Server::new(app, "", false, false);
        server.performance = Some(store.clone());
        server
    }
    fn request(method: &str, url: &str, body: Value, key: &str) -> Request {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        Request { method: method.into(), path: path.into(), query: query.into(), body: body.to_string().into_bytes(),
            headers: vec![("Authorization".into(), format!("Bearer {key}"))], peer_loopback: true, peer_ip: None }
    }
    fn run(server: &mut Server, req: &Request, store: &Store, queue: Option<&WriteQueue>) -> Response {
        crate::answer_in_core(req, server, queue, store, &crate::Runner::Inline, |_| unreachable!())
    }
    fn body(out: &Response) -> Value { serde_json::from_slice(&out.body).unwrap() }

    fn screen_entry(screen: &str, name: &str) -> Value {
        json!({"screen":screen, "name":name, "total":600.0, "network":210.0, "server":310.0, "drawing":80.0})
    }

    fn session(server: &Server, name: &str) -> String {
        use basewright_core::users;
        users::ensure(&server.app.db).unwrap();
        users::create(&server.app.db, name, "test-password", Scope::Use).unwrap();
        format!("{}={}", users::COOKIE, users::start_session(&server.app.db, name).unwrap())
    }

    fn screen_request(cookie: &str, data: Value) -> Request {
        let mut req = request("POST", performance::SCREENS_PATH, data, "");
        req.headers = vec![("Cookie".into(), cookie.into())];
        req
    }

    #[test]
    fn screen_reports_require_a_browser_session() {
        use sha2::{Digest, Sha256};
        let dir = Dir::new("performance-screen-auth");
        let store = Arc::new(Store::new(dir.0.join("performance.json"), 2, 4, now));
        let mut server = fixture(&store);
        let cookie = session(&server, "private-test-person");
        let report = json!({"screens":[screen_entry("list", "Widget")]});
        let mut req = screen_request(&cookie, report.clone());
        req.headers.clear();
        assert_eq!(run(&mut server, &req, &store, None).status, 401);
        server.dev = true;
        req.headers.push(("Host".into(), "localhost".into()));
        assert_eq!(run(&mut server, &req, &store, None).status, 401);
        server.dev = false;
        for scope in [Scope::Use, Scope::Build, Scope::Owner] {
            let key = auth::create(&server.app.db, scope.as_str(), scope, &[]).unwrap();
            let req = request("POST", performance::SCREENS_PATH, report.clone(), &key);
            assert_eq!(run(&mut server, &req, &store, None).status, 403, "{scope:?}");
        }
        basewright_core::oauth::ensure(&server.app.db).unwrap();
        let token = "kat_performance_test";
        let hash = crate::backup::hex(&Sha256::digest(token.as_bytes()));
        server.app.db.execute("INSERT INTO _oauth_tokens (hash, kind, actor, scope, expires) VALUES (?1, 'access', 'private-test-person', 'use', 9999999999)",
            basewright_core::params![hash]).unwrap();
        assert!(basewright_core::oauth::lookup(&server.app.db, token).is_some());
        let mut oauth = request("POST", performance::SCREENS_PATH, report.clone(), token);
        assert_eq!(run(&mut server, &oauth, &store, None).status, 403);
        oauth.headers.push(("Cookie".into(), cookie.clone()));
        assert_eq!(run(&mut server, &oauth, &store, None).status, 403);
        for (name, value) in [("Origin", "https://other.example"), ("Sec-Fetch-Site", "cross-site")] {
            let mut req = screen_request(&cookie, report.clone());
            req.headers.push((name.into(), value.into()));
            let out = run(&mut server, &req, &store, None);
            assert_eq!(out.status, 403);
            assert_eq!(body(&out)["error"]["code"], "cross_site");
        }
        assert_eq!(store.status(legacy(Window::Day))["screens"], json!([]));
        let queue = WriteQueue::default();
        let req = screen_request(&cookie, report);
        assert!(!crate::needs_write_queue(&req, None));
        let changes = |server: &Server| server.app.db.query_row("SELECT total_changes()", [], |row| row.get::<_, i64>(0)).unwrap();
        let before = changes(&server);
        let out = run(&mut server, &req, &store, Some(&queue));
        assert_eq!(out.status, 204);
        assert!(out.body.is_empty());
        assert_eq!(changes(&server), before);
        let mut read = request("GET", "/api/v1/performance", Value::Null, "");
        read.headers = req.headers.clone();
        assert_eq!(run(&mut server, &read, &store, None).status, 403);
        server.performance = None;
        let out = server.handle(&req);
        assert_eq!(out.status, 204);
        assert_eq!(store.status(legacy(Window::Day))["screens"][0]["count"], 1);
    }

    #[test]
    fn screen_reports_reject_bad_batches_before_recording_any_entries() {
        let dir = Dir::new("performance-screen-input");
        let store = Arc::new(Store::new(dir.0.join("performance.json"), 2, 4, now));
        let mut server = fixture(&store);
        let cookie = session(&server, "viewer");
        let valid = screen_entry("list", "Widget");
        let mut negative = valid.clone();
        negative["network"] = json!(-1);
        let mut wrong_kind = valid.clone();
        wrong_kind["screen"] = json!({"list":null});
        for bad in [json!({"screens": vec![valid.clone(); 21]}), json!([[valid.clone()]]), json!({"screens": {}}),
            json!({"screens": [["list", "Widget", 4, 1, 2, 1]]}), json!({"screens": [wrong_kind]}),
            json!({"screens": [valid.clone(), negative]}), json!({"screens": [screen_entry("wrong", "Widget")]}),
            json!({"screens": [{"screen":"list", "name":"Widget", "total":"slow"}]}),
            json!({"screens": [valid.clone()], "person":"extra"})] {
            let out = run(&mut server, &screen_request(&cookie, bad), &store, None);
            assert_eq!(out.status, 400);
            assert_eq!(body(&out)["error"]["code"], "bad_request");
        }
        let mut req = screen_request(&cookie, Value::Null);
        for number in ["1e309", "NaN", "Infinity"] {
            req.body = format!(r#"{{"screens":[{{"screen":"list","name":"Widget","total":{number},"network":0,"server":0,"drawing":0}}]}}"#).into_bytes();
            assert_eq!(run(&mut server, &req, &store, None).status, 400);
        }
        req.body = serde_json::to_vec(&json!({"screens":[valid]})).unwrap();
        req.body.resize(performance::SCREEN_BODY_LIMIT + 1, b' ');
        let out = run(&mut server, &req, &store, None);
        assert_eq!(out.status, 413);
        assert_eq!(body(&out)["error"]["code"], "too_large");
        // A bounded transport read may end in the middle of a UTF-8 character.
        *req.body.last_mut().unwrap() = 0xc3;
        assert_eq!(run(&mut server, &req, &store, None).status, 413);
        let status = store.status(legacy(Window::Day));
        assert_eq!(status["screens"], json!([]));
        assert_eq!(status["calls"], json!([]));
    }

    #[test]
    fn screen_reports_keep_only_known_names_and_clamped_aggregates() {
        let dir = Dir::new("performance-screen-history");
        let file = dir.0.join("performance.json");
        let store = Arc::new(Store::new(file.clone(), 2, 4, now));
        let mut server = fixture(&store);
        let person = "private-timing-person";
        let cookie = session(&server, person);
        let unknown = ["private-entity", "private-view", "private-page", "totals"];
        let req = |screens| screen_request(&cookie, json!({"screens":screens}));
        let mut clamped = screen_entry("list", "Widget");
        for field in ["total", "network", "server", "drawing"] { clamped[field] = json!(100_000); }
        let known = run(&mut server, &req(vec![clamped, screen_entry("record", "Widget"), screen_entry("new", "Widget"),
            screen_entry("calendar", "schedule"), screen_entry("page", "Audit")]), &store, None);
        let dropped = run(&mut server, &req(vec![screen_entry("list", unknown[0]), screen_entry("calendar", unknown[1]),
            screen_entry("page", unknown[2]), screen_entry("calendar", unknown[3])]), &store, None);
        assert_eq!((known.status, &known.body), (dropped.status, &dropped.body));
        assert_eq!(known.status, 204);
        assert!(known.body.is_empty());
        let key = auth::create(&server.app.db, "owner", Scope::Owner, &[]).unwrap();
        let answer = body(&run(&mut server, &request("GET", "/api/v1/performance", Value::Null, &key), &store, None));
        assert_eq!(answer["calls"], json!([]));
        assert_eq!(answer["screens"].as_array().unwrap().len(), 5);
        assert_eq!(answer["screens"][0], json!({"screen":"list", "name":"Widget", "count":1, "p50":60_000.0,
            "p95":60_000.0, "max":60_000.0, "network":60_000.0, "server":60_000.0, "drawing":60_000.0}));
        let mcp = body(&run(&mut server, &request("POST", "/mcp", json!({"id":1,"method":"tools/call",
            "params":{"name":"performance_status"}}), &key), &store, None));
        let result: Value = serde_json::from_str(mcp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(result["screens"], answer["screens"]);
        store.save();
        let saved = std::fs::read_to_string(&file).unwrap();
        let loaded = Store::new(file, 2, 4, now);
        assert_eq!(loaded.status(Query::default()), answer);
        for forbidden in unknown.into_iter().chain([person]) {
            assert!(!saved.contains(forbidden), "file kept {forbidden}");
            assert!(!answer.to_string().contains(forbidden), "answer exposed {forbidden}");
        }
    }

    #[test]
    fn step_one_performance_file_keeps_its_call_history() {
        let dir = Dir::new("performance-step-one");
        let file = dir.0.join("performance.json");
        let call_us = 250_000;
        let old = json!({"version":1, "since":NOW-SLOT, "cores":2, "threads":4, "activity":[], "slow":[], "hours":[],
            "recent":[[NOW, [[ ["GET /api/v1/records/Widget", "list", "Widget", false], 1, 0, 0,
                [call_us,0,call_us,0,0], [call_us,0,call_us,0,0], [[bucket(call_us),1]] ]]] ]});
        std::fs::write(&file, old.to_string()).unwrap();
        let store = Store::new(file, 2, 4, now);
        let status = store.status(legacy(Window::Day));
        assert_eq!(status["since"], iso(NOW-SLOT));
        assert_eq!(status["calls"][0]["label"], list().name);
        assert_eq!(status["calls"][0]["count"], 1);
        assert_eq!(status["calls"][0]["max"], 250.0);
        assert_eq!(status["screens"], json!([]));
    }

    #[test]
    fn server_timing_covers_api_responses_except_unauthorized_and_streams() {
        let dir = Dir::new("performance-header");
        let store = Arc::new(Store::new(dir.0.join("performance.json"), 2, 4, now));
        let mut server = fixture(&store);
        let key = auth::create(&server.app.db, "reader", Scope::Use, &[]).unwrap();
        for (path, credential, status, present) in [("/api/v1/whoami", key.as_str(), 200, true),
            ("/api/v1/whoami", "invalid", 401, false), ("/assets/icon.png", "", 200, false),
            (basewright_core::live::STREAM_PATH, key.as_str(), 200, false)] {
            let method = if path == basewright_core::live::STREAM_PATH { "HEAD" } else { "GET" };
            let out = run(&mut server, &request(method, path, Value::Null, credential), &store, None);
            assert_eq!(out.status, status, "{path}");
            let header = out.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("Server-Timing"));
            assert_eq!(header.is_some(), present, "{path}");
            if let Some((_, value)) = header {
                let ms = value.strip_prefix("app;dur=").unwrap();
                let (whole, fraction) = ms.split_once('.').unwrap();
                assert!(whole.parse::<u64>().is_ok() && fraction.len() == 1 && fraction.parse::<u8>().is_ok(), "{value}");
            }
        }
    }

    #[test]
    fn rest_and_mcp_are_owner_only() {
        let dir = Dir::new("performance-scopes");
        let store = Arc::new(Store::new(dir.0.join("performance.json"), 2, 4, now));
        let mut server = fixture(&store);
        for scope in [Scope::Use, Scope::Build, Scope::Owner] {
            let key = auth::create(&server.app.db, scope.as_str(), scope, &[]).unwrap();
            let list = run(&mut server, &request("POST", "/mcp", json!({"id":1,"method":"tools/list"}), &key), &store, None);
            let call = request("POST", "/mcp", json!({"id":2,"method":"tools/call","params":{"name":"performance_status","arguments":{"window":"7d"}}}), &key);
            assert!(!crate::needs_write_queue(&call, crate::parse_mcp(&call).as_ref()));
            let listed = body(&list)["result"]["tools"].as_array().unwrap().iter().any(|tool| tool["name"] == "performance_status");
            let rest = run(&mut server, &request("GET", "/api/v1/performance?window=7d", Value::Null, &key), &store, None);
            let mcp = body(&run(&mut server, &call, &store, None));
            assert_eq!(listed, scope == Scope::Owner);
            if scope == Scope::Owner {
                assert_eq!(rest.status, 200);
                let response = body(&rest);
                assert_eq!(response["available"], true);
                assert_eq!(response["window"], "7d");
                let tool: Value = serde_json::from_str(mcp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(tool, response);
                assert_eq!(run(&mut server, &request("GET", "/api/v1/performance?window=90d", Value::Null, &key), &store, None).status, 400);
            } else {
                assert_eq!(rest.status, 403);
                assert_eq!(mcp["error"]["code"], -32602);
            }
        }
    }

    #[test]
    fn rest_and_mcp_cover_the_same_inclusive_app_local_day() {
        let dir = Dir::new("performance-local-day");
        let store = Arc::new(Store::new(dir.0.join("performance.json"), 2, 4, now));
        let mut server = fixture(&store);
        let key = auth::create(&server.app.db, "owner", Scope::Owner, &[]).unwrap();
        let start = NOW - DAY - SLOT;
        let end = NOW - SLOT - 1;
        store.update(|history, _| {
            for (at, time) in [(start - 1, 4000), (start, 2000), (end, 1000), (end + 1, 3000)] {
                history.record(at, sample(list(), time * 1000), 1, None);
            }
        });
        let path = "/api/v1/performance?from=1971-02-21&to=1971-02-21&sort=max&order=asc";
        let rest = run(&mut server, &request("GET", path, Value::Null, &key), &store, None);
        assert_eq!(rest.status, 200);
        let answer = body(&rest);
        assert_eq!(answer["from"], "1971-02-20T16:00:00.000Z");
        assert_eq!(answer["to"], "1971-02-21T15:59:59.999Z");
        assert_eq!(answer["calls"][0]["count"], 2);
        assert_eq!(answer["calls"][0]["max"], 2000.0);
        assert_eq!(answer["slow_calls"].as_array().unwrap().len(), 2);
        assert_eq!(answer["sort"], "max");
        assert_eq!(answer["order"], "asc");
        let mcp = body(&run(&mut server, &request("POST", "/mcp", json!({"id":1,"method":"tools/call","params":{
            "name":"performance_status", "arguments":{"from":"1971-02-21","to":"1971-02-21","sort":"max","order":"asc"}
        }}), &key), &store, None));
        let tool: Value = serde_json::from_str(mcp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(tool, answer);
        for (period, span) in [("last-hour", HOUR), ("last-24-hours", DAY)] {
            let path = format!("/api/v1/performance?period={period}");
            let result = body(&run(&mut server, &request("GET", &path, Value::Null, &key), &store, None));
            assert_eq!(result["from"], iso(NOW - span));
            assert_eq!(result["to"], iso(NOW));
        }
    }

    #[test]
    fn sign_in_query_stays_out_of_errors_and_saved_timings() {
        let dir = Dir::new("performance-link");
        let file = dir.0.join("performance.json");
        let store = Arc::new(Store::new(file.clone(), 2, 1, now));
        let mut server = fixture(&store);
        server.links = basewright_core::users::links::Settings::load(|key| Some(match key {
            "BASEWRIGHT_LINK_KEY" => "a".repeat(32),
            "BASEWRIGHT_LINK_URL" | "BASEWRIGHT_PUBLIC_URL" => "https://example.com".into(),
            _ => return None,
        })).unwrap();
        let key = auth::create(&server.app.db, "admin", Scope::Owner, &[]).unwrap();
        let req = request("GET", "/auth/link?t=private-sign-in-query", Value::Null, "");
        let denied = run(&mut server, &req, &store, None);
        assert_eq!(denied.status, 403);
        let report = run(&mut server, &request("GET", "/api/v1/performance", Value::Null, &key), &store, None);
        assert_eq!(report.status, 200);
        store.save();
        for text in [format!("{:?}", denied.headers), String::from_utf8(denied.body).unwrap(),
                     String::from_utf8(report.body).unwrap(), std::fs::read_to_string(file).unwrap()] {
            assert!(!text.contains("private-sign-in-query"));
        }
    }

    #[test]
    fn records_and_search_never_leave_private_values_in_timings() {
        let dir = Dir::new("performance-requests");
        let file = dir.0.join("performance.json");
        let store = Arc::new(Store::new(file.clone(), 2, 1, now));
        let mut server = fixture(&store);
        let key = auth::create(&server.app.db, "owner", Scope::Owner, &[]).unwrap();
        let id = "private/record-1789";
        let term = "private-search-6934";
        crate::test_support::insert_raw(&server.app.db, "Widget", id, Some(&iso(NOW)), Some(&iso(NOW)), &json!({"name":term}).to_string());
        let cases = [
            request("GET", &format!("/api/v1/records/Widget/{}", basewright_core::path_encode(id)), Value::Null, &key),
            request("GET", &format!("/api/v1/search?q={term}"), Value::Null, &key),
            request("POST", "/mcp", json!({"id":id,"method":"tools/call","params":{"name":"list_records","arguments":{"entity":"Widget","q":term}}}), &key),
        ];
        let mut expected = Vec::new();
        for req in &cases {
            let queries = server.app.db.reads().queries;
            let time = server.app.db.time();
            let response = run(&mut server, req, &store, None);
            assert_eq!(response.status, 200);
            expected.push((server.app.db.reads().queries - queries, micros(server.app.db.time() - time)));
        }
        assert_eq!(run(&mut server, &request("GET", "/api/v1/records/Widget", Value::Null, "invalid"), &store, None).status, 401);
        let answer = body(&run(&mut server, &request("GET", "/api/v1/performance", Value::Null, &key), &store, None));
        assert_eq!(answer["from"], iso(NOW - WEEK));
        let rows = answer["calls"].as_array().unwrap();
        assert_eq!(rows.len(), cases.len());
        for (label, (queries, database)) in ["GET /api/v1/records/Widget/:id", "GET /api/v1/search", "MCP list_records Widget"].into_iter().zip(expected) {
            let row = rows.iter().find(|r| r["label"] == label).unwrap();
            assert!(queries > 0 && database > 0);
            assert_eq!(row["queries"], queries as f64);
            assert_eq!(row["database"], ms(database));
        }
        store.save();
        let saved = std::fs::read_to_string(file).unwrap();
        for text in [saved, answer.to_string()] {
            assert!(!text.contains(id) && !text.contains(term) && !text.contains("record-1789"));
        }
    }

    #[test]
    fn modern_mcp_tool_calls_are_recorded_under_the_tool_name() {
        let dir = Dir::new("performance-modern-mcp");
        let store = Arc::new(Store::new(dir.0.join("performance.json"), 2, 4, now));
        let mut server = fixture(&store);
        let key = auth::create(&server.app.db, "agent", Scope::Use, &[]).unwrap();
        let mut req = request("POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "list_records", "arguments": {"entity": "Widget"}, "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
            },
        }}), &key);
        req.headers.extend([
            ("MCP-Protocol-Version".into(), "2026-07-28".into()),
            ("Mcp-Method".into(), "tools/call".into()),
            ("Mcp-Name".into(), "list_records".into()),
        ]);
        let response = run(&mut server, &req, &store, None);
        assert_eq!(response.status, 200);
        let result = &body(&response)["result"];
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["isError"], false);
        let history = store.status(Query::default());
        assert_eq!(history["calls"][0]["label"], "MCP list_records Widget");
        assert_eq!(history["calls"][0]["count"], 1);
    }

    #[test]
    fn queue_wait_reports_the_holder_on_the_request() {
        let dir = Dir::new("performance-queue");
        let store = Arc::new(Store::new(dir.0.join("performance.json"), 2, 4, now));
        let queue = WriteQueue::default();
        let held = queue.lock("Automation runner");
        let (finished, reply) = mpsc::channel();
        std::thread::scope(|threads| {
            threads.spawn(|| {
                let mut server = fixture(&store);
                let key = auth::create(&server.app.db, "owner", Scope::Owner, &[]).unwrap();
                let req = request("POST", "/api/v1/records/Widget", json!({"name":"sample"}), &key);
                let out = run(&mut server, &req, &store, Some(&queue));
                let timing: f64 = out.headers.iter().find(|(name, _)| name == "Server-Timing").unwrap().1
                    .strip_prefix("app;dur=").unwrap().parse().unwrap();
                finished.send((out.status, timing)).unwrap();
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while queue.waiting() == 0 && Instant::now() < deadline { std::thread::yield_now(); }
            assert_eq!(queue.waiting(), 1);
            assert_eq!(reply.recv_timeout(Duration::from_millis(1050)), Err(mpsc::RecvTimeoutError::Timeout));
            drop(held);
            let (status, timing) = reply.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(status, 201);
            assert!(timing >= 1000.0, "Server-Timing omitted queue wait: {timing}");
        });
        let answer = store.status(legacy(Window::Hour));
        assert!(answer["calls"][0]["wait"].as_f64().unwrap() >= 1000.0);
        assert_eq!(answer["slow_calls"][0]["holder"], "Automation runner");
        assert_eq!(answer["moments"][0]["causes"], json!([{"kind":"waiting","holder":"Automation runner"}]));
    }

    #[test]
    fn only_change_create_validate_and_mcp_reads_skip_the_request_wide_queue() {
        for (method, path, needs_queue) in [
            ("POST", "/api/v1/changes", false),
            ("POST", "/api/v1/changes/validate", false),
            ("POST", "/api/v1/%63hanges/", false),
            ("POST", "/api/v1/changes/%76alidate/", false),
            ("POST", "/api/v1/changes/chg_test/approve", true),
            ("POST", "/api/v1/changes/chg_test/reject", true),
            ("POST", "/api/v1/changes/chg_test", true),
            ("PUT", "/api/v1/changes", true),
        ] {
            let req = request(method, path, Value::Null, "");
            assert_eq!(crate::needs_write_queue(&req, None), needs_queue, "{method} {path}");
        }
        for (name, needs_queue) in [("validate_change", false), ("propose_change", false), ("create_record", true),
            ("update_record", true), ("run_export", true), ("list_records", false), ("search_records", false), ("summarize", false)] {
            let req = request("POST", "/mcp", json!({"id":1,"method":"tools/call","params":{"name":name}}), "");
            assert_eq!(crate::needs_write_queue(&req, crate::parse_mcp(&req).as_ref()), needs_queue, "{name}");
        }
        for method in ["initialize", "tools/list", "notifications/initialized"] {
            let req = request("POST", "/mcp", json!({"id":1,"method":method}), "");
            assert!(!crate::needs_write_queue(&req, crate::parse_mcp(&req).as_ref()), "{method}");
        }
    }

    const CHANGE_CONTRACT: &str = "app: {name: example}\nentities:\n  Widget:\n    fields:\n      name: {type: text}\n";

    #[test]
    fn change_tests_leave_the_write_queue_free_and_propose_queues_its_commit() {
        use basewright_core::{cases, changes, params, users};

        let revised = format!("{CHANGE_CONTRACT}      note: {{type: text}}\n");
        let approved = CHANGE_CONTRACT.replace("name: example", "name: renamed");
        let timeout = Duration::from_secs(5);
        cases::set_scratch(crate::scratch_db);
        for (mcp, propose) in [(true, false), (true, true), (false, false), (false, true)] {
            let dir = Dir::new("change-queue");
            let store = Store::new(dir.path("performance.json"), 2, 4, now);
            let db_path = dir.s("basewright.db");
            let contract_path = dir.s("contract.yaml");
            let contract = changes::parse_and_check(CHANGE_CONTRACT).unwrap();
            let db = crate::open_db(&db_path).unwrap();
            basewright_core::ensure_tables(&db, &contract).unwrap();
            users::create(&db, "owner", "test password", Scope::Owner).unwrap();
            let key = auth::create(&db, "key", Scope::Owner, &[]).unwrap();
            let base = changes::record_version(&db, CHANGE_CONTRACT, "owner", None, "first").unwrap();
            let other = changes::propose(&db, &contract, &approved, "Rename", "owner", "api").unwrap();
            let approve_path = format!("/api/v1/changes/{}/approve", other["id"].as_str().unwrap());
            let server = || {
                let app = basewright_core::App { db: crate::backends::open(&db_path).unwrap(), contract: contract.clone(),
                    contract_path: contract_path.clone(), throttle: Default::default(), files: None };
                Server::new(app, "", false, true)
            };
            let total_changes = |server: &Server| server.app.db.query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0)).unwrap();
            let mut input = json!({"contract": revised, "base_version": base, "summary":"Keep a note"});
            let req = if mcp {
                changes::set_cases(&db, &[json!({
                    "name":"Create a widget", "when":{"create":{"entity":"Widget","data":{"name":"scratch"}}},
                    "expect":{"Widget":{"name":"scratch"},"count":{"Widget":1}}
                })]).unwrap();
                let name = if propose { "propose_change" } else { "validate_change" };
                request("POST", "/mcp", json!({"id":1,"method":"tools/call","params":{"name":name,"arguments":input}}), &key)
            } else {
                input["cases"] = json!([{
                    "name":"Create a widget", "when":{"create":{"entity":"Widget","data":{"name":"scratch","note":"checked"}}},
                    "expect":{"Widget":{"note":"checked"},"count":{"Widget":1}}
                }]);
                let path = if propose { "/api/v1/changes" } else { "/api/v1/changes/validate" };
                request("POST", path, input, &key)
            };
            let queue = WriteQueue::default();
            let out = std::thread::scope(|threads| {
                let (testing, started) = mpsc::channel();
                let (resume, paused) = mpsc::channel();
                let (finished, reply) = mpsc::channel();
                let (server, store, queue, req) = (&server, &store, &queue, &req);
                threads.spawn(move || {
                    let mut worker = server();
                    crate::BEFORE_SCRATCH.set(Some(Box::new(move || {
                        testing.send(()).unwrap();
                        paused.recv_timeout(timeout).unwrap();
                    })));
                    let before = total_changes(&worker);
                    let out = run(&mut worker, req, store, Some(queue));
                    if !propose {
                        assert_eq!(total_changes(&worker), before);
                    }
                    finished.send(out).unwrap();
                });
                started.recv_timeout(timeout).unwrap();
                let (written, result) = mpsc::channel();
                let approve = request("POST", &approve_path, json!({}), &key);
                threads.spawn(move || {
                    written.send(run(&mut server(), &approve, store, Some(queue))).unwrap();
                });
                let approval = result.recv_timeout(timeout).expect("approval finishes while the contract test is paused");
                assert_eq!(approval.status, 200, "{}", body(&approval));

                let held = queue.lock("Another writer");
                resume.send(()).unwrap();
                if propose {
                    let deadline = Instant::now() + timeout;
                    while queue.waiting() == 0 && Instant::now() < deadline {
                        std::thread::yield_now();
                    }
                    assert_eq!(queue.waiting(), 1, "proposal commit waits for the writer");
                    let pending: i64 = db.query_row("SELECT COUNT(*) FROM _changes WHERE status = 'proposed'", [], |r| r.get(0)).unwrap();
                    assert_eq!(pending, 0);
                    drop(held);
                }
                reply.recv_timeout(timeout).unwrap()
            });
            assert_eq!(out.status, if propose && !mcp { 201 } else { 200 }, "{}", body(&out));
            assert_eq!(out.headers.iter().any(|(name, _)| name == "Server-Timing"), !mcp);
            let value = body(&out);
            let value = if mcp {
                assert_eq!(value["result"]["isError"], false, "{value}");
                serde_json::from_str(value["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
            } else {
                value
            };
            let report = if propose { &value["report"] } else { &value };
            assert_eq!(report["tests"]["passed"], 1, "{report}");
            if propose {
                let id = value["id"].as_str().unwrap();
                assert_eq!(value["base_version"], base);
                assert_eq!(value["updating"], true);
                assert_eq!(changes::rebase_needed(&db).unwrap(), vec![(id.into(), base + 1)]);
                let audit: (String, String) = db.query_row("SELECT actor, surface FROM _audit WHERE entity = '_change' AND record_id = ?1 AND action = 'propose'",
                    params![id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
                assert_eq!(audit, ("key".into(), if mcp { "mcp" } else { "api" }.into()));
                let notification: (String, String) = db.query_row("SELECT title, body FROM _notifications WHERE id = ?1",
                    params![format!("{id}-owner")], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
                assert_eq!(notification, ("Contract change to review".into(), "Keep a note (proposed by key)".into()));

                crate::run_change_updater(&db, Some(&queue), &mut crate::ChangeUpdates::new(), changes::prepare_rebase_at);
                let rebased = changes::get(&db, id).unwrap();
                assert_eq!(rebased["base_version"], base + 1);
                assert_eq!(rebased["report"]["tests"]["passed"], 1);
            }
            let label = performance::label("POST", &req.path, crate::parse_mcp(&req).as_ref(), &contract).unwrap();
            let history = store.status(legacy(Window::Hour));
            let recorded = history["calls"].as_array().unwrap().iter().find(|call| call["label"] == label.name).unwrap();
            assert_eq!(recorded["held"].as_f64().unwrap() > 0.0, propose);
        }
    }

    #[test]
    fn change_validation_queues_schema_refresh_before_running_contract_tests() {
        use basewright_core::{cases, changes};

        let dir = Dir::new("change-schema-queue");
        let store = Store::new(dir.path("performance.json"), 2, 4, now);
        let db_path = dir.s("basewright.db");
        let db = crate::open_db(&db_path).unwrap();
        let contract = changes::parse_and_check(CHANGE_CONTRACT).unwrap();
        basewright_core::ensure_tables(&db, &contract).unwrap();
        changes::record_version(&db, CHANGE_CONTRACT, "owner", None, "first").unwrap();
        let key = auth::create(&db, "key", Scope::Owner, &[]).unwrap();
        let revised = format!("{CHANGE_CONTRACT}  Gadget:\n    fields:\n      name: {{type: text}}\n");
        let superseded = revised.replace("Gadget", "Superseded");
        let req = request("POST", "/api/v1/changes/validate", json!({"contract": revised, "cases":[{
            "name":"Create a gadget", "when":{"create":{"entity":"Gadget","data":{"name":"scratch"}}},
            "expect":{"count":{"Gadget":1}}
        }]}), &key);
        let queue = WriteQueue::default();
        let timeout = Duration::from_secs(5);
        cases::set_scratch(crate::scratch_db);
        std::thread::scope(|threads| {
            let (opened, ready) = mpsc::channel();
            let (start, wait) = mpsc::channel();
            let (testing, started) = mpsc::channel();
            let (resume, paused) = mpsc::channel();
            let (db_path, queue, store) = (&db_path, &queue, &store);
            threads.spawn(move || {
                let app = basewright_core::App { db: crate::backends::open(db_path).unwrap(), contract,
                    contract_path: String::new(), throttle: Default::default(), files: None };
                let mut server = Server::new(app, "", false, true);
                opened.send(()).unwrap();
                wait.recv_timeout(timeout).unwrap();
                crate::BEFORE_SCRATCH.set(Some(Box::new(move || {
                    testing.send(()).unwrap();
                    paused.recv_timeout(timeout).unwrap();
                })));
                let out = run(&mut server, &req, store, Some(queue));
                assert_eq!(out.status, 200);
                assert_eq!(body(&out)["tests"]["passed"], 1);
            });
            ready.recv_timeout(timeout).unwrap();
            let held = queue.lock("Another writer");
            changes::record_version(&db, &superseded, "owner", None, "second").unwrap();
            start.send(()).unwrap();
            let deadline = Instant::now() + timeout;
            while queue.waiting() == 0 && Instant::now() < deadline {
                std::thread::yield_now();
            }
            assert_eq!(queue.waiting(), 1, "schema refresh waits for the writer");
            let gadgets = || db.query_row("SELECT COUNT(*) FROM Gadget", [], |r| r.get::<_, i64>(0));
            assert!(gadgets().is_err());
            changes::record_version(&db, &revised, "owner", None, "third").unwrap();
            drop(held);
            started.recv_timeout(timeout).unwrap();
            assert_eq!(gadgets().unwrap(), 0);
            assert!(db.query_row("SELECT COUNT(*) FROM Superseded", [], |r| r.get::<_, i64>(0)).is_err());
            assert!(queue.try_lock().is_some(), "schema refresh releases the queue before tests");
            resume.send(()).unwrap();
        });
    }

    #[test]
    fn a_waiting_write_request_gets_in_between_automation_slices() {
        use basewright_core::params;

        let dir = Dir::new("automation-queue");
        let db_path = dir.s("workspace.db");
        let store = Store::new(dir.path("performance.json"), 2, 4, now);
        let queue = WriteQueue::default();
        let contract = json!({"app": {"name": "Queue test"}, "entities": {"Widget": {"fields": {"name": {"type": "text"}}}}});
        let db = crate::open_db(&db_path).unwrap();
        basewright_core::ensure_tables(&db, &contract).unwrap();
        let key = auth::create(&db, "owner", Scope::Owner, &[]).unwrap();
        let backlog = (crate::RUN_SLICE.0 * 3) as i64;
        // A backlog for a removed rule is cheap to seed. Each queued row
        // still needs to be visited and recorded as cancelled by the runner.
        db.execute(
            "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < ?1)
             INSERT INTO _automation_runs (id, automation, entity, record_id, \"trigger\", \"key\", due_at, status, root)
             SELECT 'run-' || n, 'removed', 'Widget', 'widget-' || n, 'created', 'key-' || n, 0, 'queued', 'root-' || n FROM seq",
            params![backlog],
        ).unwrap();
        db.execute_batch(
            "CREATE TABLE request_observed (completed INTEGER);
             CREATE TRIGGER observe_request AFTER INSERT ON Widget BEGIN
               INSERT INTO request_observed SELECT COUNT(*) FROM _automation_runs WHERE status = 'cancelled';
             END",
        ).unwrap();

        let server = || {
            let app = basewright_core::App { db: crate::backends::open(&db_path).unwrap(), contract: contract.clone(), contract_path: String::new(), throttle: Default::default(), files: None };
            Server::new(app, "", false, false)
        };
        let wait_for = |count| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while queue.waiting() < count && Instant::now() < deadline {
                std::thread::yield_now();
            }
            assert_eq!(queue.waiting(), count);
        };
        std::thread::scope(|threads| {
            // Put the runner and the write request in order before either
            // can proceed, then let them contend for the lock between slices.
            let held = queue.lock("Setup");
            threads.spawn(|| crate::run_automations(&mut server(), Some(&queue)));
            wait_for(1);
            let request = threads.spawn(|| {
                let req = request("POST", "/api/v1/records/Widget", json!({"name": "while running"}), &key);
                run(&mut server(), &req, &store, Some(&queue))
            });
            wait_for(2);
            drop(held);
            assert_eq!(request.join().unwrap().status, 201);
        });
        let at_write: i64 = db.query_row("SELECT completed FROM request_observed", params![], |r| r.get(0)).unwrap();
        assert!((1..=crate::RUN_SLICE.0 as i64).contains(&at_write), "the request saw {at_write} finished runs");
        let finished: i64 = db.query_row("SELECT COUNT(*) FROM _automation_runs WHERE status = 'cancelled'", params![], |r| r.get(0)).unwrap();
        assert_eq!(finished, backlog);
    }
}
