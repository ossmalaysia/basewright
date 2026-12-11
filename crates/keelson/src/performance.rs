use keelson_core::{iso, performance::{self, Host, Label, Window}, unix_millis};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed}, mpsc, Arc, Mutex, MutexGuard, TryLockError, Weak};
use std::time::{Duration, Instant};

const SLOT: u64 = 5 * 60 * 1_000;
const HOUR: u64 = 12 * SLOT;
const WEEK: u64 = 7 * 24 * HOUR;
const LABELS: usize = 400;
const SLOW_CALLS: usize = 500;
const SLOW_US: u64 = 1_000_000;
const PENDING: usize = 4096;
const BUCKETS: usize = 120;

pub fn path(contract: &str, db: &str) -> PathBuf {
    crate::remote_access::Paths::for_server(contract, db).dir.join("performance.json")
}

pub fn micros(time: Duration) -> u64 { time.as_micros().min(u128::from(u64::MAX)) as u64 }
fn ms(us: u64) -> f64 { us as f64 / 1_000.0 }
fn slot(at: u64, width: u64) -> u64 { at / width * width }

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
        self.count = self.count.saturating_add(1);
        self.errors = self.errors.saturating_add(u64::from((500..600).contains(&sample.status)));
        self.queries = self.queries.saturating_add(sample.queries);
        let hits = &mut self.histogram[bucket(sample.times.total)];
        *hits = hits.saturating_add(1);
        for (i, us) in sample.times.values().into_iter().enumerate() {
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

    fn answer(&self, label: &Label, p95: u64) -> Value {
        let average = |us| ms(us) / self.count as f64;
        let [total, wait, core, database, held] = self.sum;
        json!({"label": label.name, "kind": label.kind, "entity": label.entity, "background": label.background,
            "count": self.count, "errors": self.errors, "p50": ms(self.percentile(50)), "p95": ms(p95), "max": ms(self.max[0]),
            "wait": average(wait), "database": average(database), "server_work": average(total.saturating_sub(wait).saturating_sub(database)),
            "core": average(core), "held": average(held), "queries": self.queries as f64 / self.count as f64})
    }
}

type Labels = HashMap<Label, Totals>;
type Slots = BTreeMap<u64, Arc<Labels>>;

fn bounded_label(labels: &Labels, label: Label) -> Label {
    // Leave room for overflow and for the background refresh even in a busy slot.
    let room = labels.len() < LABELS - 2 || (labels.len() == LABELS - 2 && labels.keys().any(|l| l.background));
    if room || label.background || labels.contains_key(&label) { label } else { Label::other() }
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
    activity: BTreeMap<u64, Activity>,
    slow: VecDeque<Call>,
}

impl History {
    fn new(since: u64, cores: usize, threads: usize) -> Self {
        Self { since, cores, threads, recent: BTreeMap::new(), hours: BTreeMap::new(), activity: BTreeMap::new(), slow: VecDeque::new() }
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
        let fine_cutoff = slot(now.saturating_sub(25 * HOUR), SLOT);
        while let Some((&at, _)) = self.recent.first_key_value().filter(|(at, _)| **at < fine_cutoff) {
            let Some(old) = self.recent.remove(&at) else { break };
            if at.saturating_add(SLOT) <= week_ago { continue; }
            let labels = Arc::make_mut(self.hours.entry(slot(at, HOUR)).or_default());
            let mut old: Vec<_> = old.iter().collect();
            old.sort_unstable_by_key(|(label, _)| *label);
            for (label, totals) in old {
                let label = bounded_label(labels, label.clone());
                labels.entry(label).or_default().merge(totals);
            }
        }
        self.hours.retain(|&at, _| at.saturating_add(HOUR) > week_ago);
    }

    fn answer(&self, now: u64, window: Window) -> Value {
        let span = match window { Window::Hour => HOUR, Window::Day => 24 * HOUR, Window::Week => WEEK };
        let from = now.saturating_sub(span);
        let mut totals: Labels = HashMap::new();
        let recent = self.recent.range(slot(from, SLOT)..=slot(now, SLOT));
        let hours = self.hours.range(slot(from, HOUR)..=slot(now, HOUR));
        for (_, labels) in recent.chain(hours.filter(|_| matches!(window, Window::Week))) {
            for (label, count) in labels.iter() {
                totals.entry(label.clone()).or_default().merge(count);
            }
        }
        let mut ranked: Vec<_> = totals.iter().filter(|(label, _)| !label.background)
            .map(|(label, total)| (total.percentile(95), label, total)).collect();
        ranked.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        let calls: Vec<_> = ranked.into_iter().take(100).map(|(p95, label, total)| total.answer(label, p95)).collect();
        let slow: Vec<_> = self.slow.iter().rev().filter(|c| (from..=now).contains(&c.at)).collect();
        json!({"available": true, "window": window.as_str(), "since": iso(self.since), "cores": self.cores, "threads": self.threads,
            "calls": calls, "slow_calls": slow.iter().take(100).map(|call| call.answer()).collect::<Vec<_>>(), "moments": self.moments(&slow)})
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
        "other" => "other", "rest" => "rest", "mcp" => "mcp", "view" => "view", "list" => "list",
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

fn save_slots(slots: &Slots) -> Value {
    Value::Array(slots.iter().map(|(at, labels)| {
        let labels: Vec<_> = labels.iter().map(|(label, t)| {
            let histogram: Vec<_> = t.histogram.iter().enumerate().filter(|(_, n)| **n != 0).collect();
            json!([save_label(label), t.count, t.errors, t.queries, t.sum, t.max, histogram])
        }).collect();
        json!([at, labels])
    }).collect())
}

fn read_slots(value: &Value, width: u64) -> Option<Slots> {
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
            Some((read_label(&row[0])?, totals))
        }).collect::<Option<Labels>>()?;
        Some((at, Arc::new(labels)))
    }).collect()
}

impl History {
    fn save(&self, path: &Path) -> Result<(), String> {
        let slow: Vec<_> = self.slow.iter().map(|call| {
            let s = &call.sample;
            json!([call.at, save_label(&s.label), s.status, s.times.values(), s.queries, s.holder, call.load])
        }).collect();
        let activity: Vec<_> = self.activity.iter().map(|(at, a)| json!([at, a.peak, a.load, a.threads_busy, a.machine_busy])).collect();
        let file = json!({"version": 1, "since": self.since, "cores": self.cores, "threads": self.threads,
            "recent": save_slots(&self.recent), "hours": save_slots(&self.hours), "slow": slow, "activity": activity});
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
        Some(Self { since: value["since"].as_u64()?, cores, threads, recent: read_slots(&value["recent"], SLOT)?,
            hours: read_slots(&value["hours"], HOUR)?, activity, slow: slow.into() })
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

struct State { history: History, pending: mpsc::Receiver<Pending> }

pub struct Store {
    path: PathBuf,
    state: Mutex<State>,
    pending: mpsc::SyncSender<Pending>,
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
            eprintln!("keelson: performance: {reason}; starting empty");
            History::new(now(), cores, threads)
        });
        history.cores = cores;
        history.threads = threads;
        history.expire(now());
        let (pending, rx) = mpsc::sync_channel(PENDING);
        Self { path, state: Mutex::new(State { history, pending: rx }), pending, active: 0.into(),
            load: f64::NAN.to_bits().into(), save_lock: Default::default(), now }
    }

    pub fn start(path: PathBuf, threads: usize) -> Arc<Self> {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let store = Arc::new(Self::new(path, cores, threads, unix_millis));
        store.sample();
        if let Ok(mut current) = SERVER.lock() { *current = Some(Arc::downgrade(&store)); }
        crate::tunnel::on_stop(stop_server);
        let weak = Arc::downgrade(&store);
        if let Err(e) = std::thread::Builder::new().name("keelson-performance".into()).spawn(move || {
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
                    store.update(|_| ());
                }
            }
        }) { eprintln!("keelson: performance: could not start sampler: {e}"); }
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
        self.update(|history| history.activity((self.now)(), self.active.load(Relaxed), load));
    }

    fn update<T>(&self, f: impl FnOnce(&mut History) -> T) -> Option<T> {
        let mut state = self.state.lock().ok()?;
        let State { history, pending } = &mut *state;
        for p in pending.try_iter().take(PENDING) {
            history.activity(p.started, p.started_active, None);
            history.record(p.at, p.sample, p.active, p.load);
        }
        history.expire((self.now)());
        Some(f(history))
    }

    fn save(&self) {
        let Ok(_save) = self.save_lock.lock() else { return; };
        if let Some(snapshot) = self.update(|history| history.clone()) {
            if let Err(e) = snapshot.save(&self.path) { eprintln!("keelson: performance: {e}"); }
        }
    }
}

impl Host for Store {
    fn status(&self, window: Window) -> Value {
        self.update(|history| history.clone()).map_or_else(performance::unavailable, |history| history.answer((self.now)(), window))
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
    lock: Mutex<()>,
    holder: std::sync::RwLock<String>,
    visible: AtomicBool,
    #[cfg(test)]
    waiting: AtomicUsize,
}

pub struct Writing<'a> {
    queue: &'a WriteQueue,
    _guard: MutexGuard<'a, ()>,
    since: Instant,
    pub wait: Duration,
    pub holder: Option<String>,
}

impl Drop for Writing<'_> {
    fn drop(&mut self) { self.queue.visible.store(false, Relaxed); }
}

impl Writing<'_> {
    pub fn held(&self) -> Duration { self.since.elapsed() }
}

impl WriteQueue {
    pub fn lock(&self, label: &str) -> Writing<'_> {
        let mut wait = Duration::ZERO;
        let mut holder = None;
        let guard = match self.lock.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => {
                let start = Instant::now();
                if let Ok(current) = self.holder.try_read() {
                    if self.visible.load(Relaxed) { holder = Some(current.clone()); }
                }
                #[cfg(test)]
                self.waiting.fetch_add(1, Relaxed);
                let guard = self.lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                #[cfg(test)]
                self.waiting.fetch_sub(1, Relaxed);
                wait = start.elapsed();
                guard
            }
        };
        let since = Instant::now();
        if let Ok(mut current) = self.holder.try_write() {
            current.clear();
            current.push_str(label);
            self.visible.store(true, Relaxed);
        }
        Writing { queue: self, _guard: guard, since, wait, holder }
    }

    #[cfg(test)]
    pub fn try_lock(&self) -> std::sync::TryLockResult<MutexGuard<'_, ()>> { self.lock.try_lock() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrate_tests::Dir;
    use keelson_core::{auth::{self, Scope}, http::{Request, Response, Server}};

    const NOW: u64 = 10_000 * HOUR + SLOT;
    fn now() -> u64 { NOW }
    fn sample(label: Label, total: u64) -> Sample {
        Sample { label, status: 200, times: Times { total, ..Default::default() }, queries: 0, holder: None }
    }
    fn list() -> Label { performance::label("GET", "/api/v1/records/Widget", None, &json!({"entities":{"Widget":{}}})).unwrap() }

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
        let before = history.answer(NOW, Window::Week);
        assert_eq!(before["calls"][0]["count"], 20);
        assert_eq!(before["calls"][0]["errors"], 1);
        assert_eq!(before["calls"][0]["wait"], 1.0);
        assert_eq!(before["calls"][0]["database"], 2.0);
        assert_eq!(before["calls"][0]["held"], 2.5);
        assert_eq!(before["calls"][0]["queries"], 2.0);
        assert_eq!(before["calls"][0]["max"], 1900.0);
        assert!((40.0..49.0).contains(&before["calls"][0]["p50"].as_f64().unwrap()));
        assert!((420.0..460.0).contains(&before["calls"][0]["p95"].as_f64().unwrap()));
        history.expire(NOW);
        assert!(history.recent.is_empty());
        assert_eq!(history.hours.len(), 1);
        assert_eq!(history.answer(NOW, Window::Week), before);
        assert_eq!(history.answer(NOW, Window::Day)["calls"], json!([]));
        let later = old + WEEK + HOUR;
        history.expire(later);
        assert!(history.hours.is_empty() && history.activity.is_empty() && history.slow.is_empty());
        assert_eq!(history.answer(later, Window::Week)["calls"], json!([]));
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
        let answer = history.answer(NOW, Window::Hour);
        assert_eq!(answer["calls"].as_array().unwrap().len(), 100);
        assert_eq!(answer["slow_calls"].as_array().unwrap().len(), 100);
        assert_eq!(answer["moments"][0]["count"], SLOW_CALLS);
        history.expire(NOW + 26 * HOUR);
        assert_eq!(history.hours.values().next().unwrap().len(), LABELS);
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
        let answer = history.answer(NOW, Window::Hour);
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
        assert_eq!(loaded.status(Window::Day), store.status(Window::Day));
        std::fs::write(&file, b"{\"version\":1, \"broken\":true}").unwrap();
        let empty = Store::new(file, 2, 4, now).status(Window::Day);
        assert_eq!(empty["since"], iso(NOW));
        assert_eq!(empty["calls"], json!([]));
        assert_eq!(empty["slow_calls"], json!([]));
        assert_eq!(path("test/contract.yaml", "data/test.db"), Path::new("data/performance.json"));
        assert_eq!(path("test/contract.yaml", "postgres://localhost/sample"), Path::new("test/performance.json"));
    }

    fn fixture(store: &Arc<Store>) -> Server {
        let yaml = "app: {name: example}\nentities:\n  Widget:\n    fields:\n      name: {type: text}\n";
        let (db, contract) = crate::test_support::open(yaml);
        auth::ensure(&db).unwrap();
        let app = keelson_core::App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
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
            request("GET", &format!("/api/v1/records/Widget/{}", keelson_core::path_encode(id)), Value::Null, &key),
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
        assert_eq!(answer["window"], "24h");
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
                finished.send(out.status).unwrap();
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while queue.waiting.load(Relaxed) == 0 && Instant::now() < deadline { std::thread::yield_now(); }
            assert_eq!(queue.waiting.load(Relaxed), 1);
            assert_eq!(reply.recv_timeout(Duration::from_millis(1050)), Err(mpsc::RecvTimeoutError::Timeout));
            drop(held);
            assert_eq!(reply.recv_timeout(Duration::from_secs(5)).unwrap(), 201);
        });
        let answer = store.status(Window::Hour);
        assert!(answer["calls"][0]["wait"].as_f64().unwrap() >= 1000.0);
        assert_eq!(answer["slow_calls"][0]["holder"], "Automation runner");
        assert_eq!(answer["moments"][0]["causes"], json!([{"kind":"waiting","holder":"Automation runner"}]));
    }
}
