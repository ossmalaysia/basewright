//! Backups into a second R2 bucket, bound as `BACKUPS`. What goes in and what
//! comes next is the core's to say (`basewright_core::hosted_backup`); this
//! reads and writes the buckets.
use crate::{Workspace, FILES_BINDING};
use basewright_core::app_file::{tar_header, FILES};
use basewright_core::hosted_backup::{self as core, Kept, Step};
use basewright_core::http::Response as CoreResponse;
use futures_util::stream::{self, StreamExt, TryStreamExt};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use worker::*;

pub const BINDING: &str = "BACKUPS";
/// One alarm works this long on a backup, then lets automations have a turn.
const SLICE_MS: u64 = 20_000;
/// A request or an alarm may only reach the buckets so often; an app can be held to 1,000.
const SLICE_STEPS: usize = 200;
/// So many pieces of a download come from one request to the Durable Object.
const PIECES: usize = 200;
/// On the answer with some pieces: where the next ones begin, and the size of the whole file.
const NEXT: &str = "X-Backup-Next";
const SIZE: &str = "X-Backup-Size";
/// In the query of the requests for the pieces after the first.
const FROM: &str = "from";

type Fault = std::result::Result<(), String>;

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

async fn every_object(bucket: &Bucket, prefix: &str, facts: bool, mut f: impl FnMut(Object) -> Fault) -> Fault {
    let mut cursor: Option<String> = None;
    loop {
        let mut ask = bucket.list().prefix(prefix);
        if facts {
            ask = ask.include(vec![Include::CustomMetadata]);
        }
        if let Some(c) = cursor {
            ask = ask.cursor(c);
        }
        let page = ask.execute().await.map_err(text)?;
        page.objects().into_iter().try_for_each(&mut f)?;
        cursor = page.cursor().filter(|_| page.truncated());
        if cursor.is_none() {
            return Ok(());
        }
    }
}

async fn list(bucket: &Bucket) -> std::result::Result<Vec<Kept>, String> {
    let mut all = vec![];
    every_object(bucket, "manifests/", true, |o| {
        let facts = o.custom_metadata().map_err(text)?;
        let number = |k: &str| facts.get(k).and_then(|v| v.parse().ok()).unwrap_or(0);
        if let Some(name) = o.key().strip_prefix("manifests/").and_then(|n| n.strip_suffix(".json")) {
            all.push(Kept { name: name.into(), created_at: facts.get("created").cloned().unwrap_or_default(), size: number("size"), records: number("records"), files: number("files") });
        }
        Ok(())
    }).await?;
    Ok(all)
}

async fn bytes_of(bucket: &Bucket, key: &str) -> std::result::Result<Option<Vec<u8>>, String> {
    match bucket.get(key).execute().await.map_err(text)? {
        Some(o) => match o.body() {
            Some(b) => b.bytes().await.map(Some).map_err(text),
            None => Err(format!("{key} came without its bytes")),
        },
        None => Ok(None),
    }
}

impl Workspace {
    fn backups(&self) -> Option<Bucket> {
        self.env.bucket(BINDING).ok()
    }

    /// Asks the core with the database. Nothing is borrowed while a bucket is awaited.
    fn backup_core<T>(&self, f: impl FnOnce(&basewright_core::App) -> std::result::Result<T, String>) -> std::result::Result<T, String> {
        self.server.borrow().as_ref().ok_or("the workspace is not open".to_string()).and_then(|s| f(&s.app))
    }

    /// The core answers about backups from this list, because it can't wait for the bucket itself.
    pub async fn list_backups(&self, method: &str, path: &str, body: &[u8]) {
        let asks = method == "GET" && (path == core::PATH || path == core::DOWNLOAD_PATH)
            || path == "/mcp" && body.windows(13).any(|w| w == b"backup_status");
        let Some(bucket) = self.backups().filter(|_| asks) else { return };
        let found = list(&bucket).await;
        if let Err(e) = &found {
            console_error!("basewright: cannot list the backups: {}", e);
        }
        core::set_listed(found.map_err(|_| ()));
    }

    /// One slice of the backup that is due, if one is.
    pub async fn work_on_backup(&self) {
        let Some(bucket) = self.backups() else { return };
        let now = basewright_core::unix_millis();
        match self.backup_core(|a| core::start(&a.db, &a.contract, now)) {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => return console_error!("basewright: cannot start a backup: {}", e),
        }
        let until = now + SLICE_MS;
        for _ in 0..SLICE_STEPS {
            match self.backup_step(&bucket).await {
                Ok(true) if basewright_core::unix_millis() < until => {}
                Ok(_) => break,
                Err(e) => {
                    console_error!("basewright: backup failed, it is tried again: {}", e);
                    if let Err(e) = self.backup_core(|a| core::failed(&a.db, &e, basewright_core::unix_millis())) {
                        console_error!("basewright: could not note the failed backup: {}", e);
                    }
                    return;
                }
            }
        }
        if let Err(e) = self.backup_core(|a| core::rest(&a.db)) {
            console_error!("basewright: could not note the state of the backup: {}", e);
        }
    }

    /// Answers false when there is nothing to do.
    async fn backup_step(&self, bucket: &Bucket) -> std::result::Result<bool, String> {
        match self.backup_core(|a| core::step(&a.db, &a.contract, basewright_core::unix_millis()))? {
            Step::Idle => return Ok(false),
            Step::Put { key, bytes, then } => {
                bucket.put(key, bytes).execute().await.map_err(text)?;
                self.backup_core(|a| core::done(&a.db, then))?;
            }
            Step::Look => {
                let mut stored = HashMap::new();
                every_object(bucket, "files/", false, |o| {
                    stored.insert(o.key()["files/".len()..].to_string(), o.size() as i64);
                    Ok(())
                }).await?;
                self.backup_core(|a| core::looked(&a.db, &stored))?;
            }
            Step::Copy { id } => {
                let files = self.env.bucket(FILES_BINDING).map_err(text)?;
                let bytes = bytes_of(&files, &id).await?;
                let sound = self.backup_core(|a| core::sound(&a.db, &id, bytes.as_deref()))?;
                if let Some(bytes) = bytes.filter(|_| sound) {
                    bucket.put(format!("files/{id}"), bytes.clone()).execute().await.map_err(text)?;
                    self.backup_core(|a| core::copied(&a.db, &id, &bytes))?;
                } else {
                    console_error!("basewright: file {} is missing or damaged in the app's own storage, so the backup goes on without it", id);
                }
            }
            Step::Finish { key, bytes, facts } => {
                let beside = HashMap::from([("created", facts.created_at.clone()), ("size", facts.size.to_string()), ("records", facts.records.to_string()), ("files", facts.files.to_string())]
                    .map(|(k, v)| (k.to_string(), v)));
                bucket.put(key, bytes).custom_metadata(beside).execute().await.map_err(text)?;
                self.backup_core(|a| core::finished(&a.db, &facts, basewright_core::unix_millis()))?;
                console_log!("basewright: backup {} is done: {} records, {} files", facts.name, facts.records, facts.files);
                // The backup stands. What is too old goes now, or after the next one.
                if let Err(e) = self.remove_old_backups(bucket, &facts.name).await {
                    console_error!("basewright: could not remove old backups: {}", e);
                }
            }
        }
        Ok(true)
    }

    async fn remove_old_backups(&self, bucket: &Bucket, newest: &str) -> Fault {
        let all = list(bucket).await?;
        // a list without the backup that was just written can't be trusted
        if !all.iter().any(|k| k.name == newest) {
            return Err("the bucket does not list the new backup".into());
        }
        // another app's backups are not this one's to remove
        let owner = self.backup_core(|a| core::Owner::of(&a.db))?;
        let (own, others): (Vec<Kept>, Vec<Kept>) = all.into_iter().partition(|k| owner.made(&k.name));
        let stay = core::kept(&own);
        for k in own.iter().filter(|k| !stay.contains(&k.name)) {
            bucket.delete(format!("manifests/{}.json", k.name)).await.map_err(text)?;
        }
        // with them the pieces of a backup that was never finished
        let mut pieces = vec![];
        every_object(bucket, "backups/", false, |o| {
            if o.key().split('/').nth(1).is_some_and(|name| owner.made(name) && !stay.contains(name) && name <= newest) {
                pieces.push(o.key());
            }
            Ok(())
        }).await?;
        for some in pieces.chunks(1000) {
            bucket.delete_multiple(some.to_vec()).await.map_err(text)?;
        }
        // an app made from another's backup has the same files, so they stay while the other's backups do
        if !others.is_empty() {
            return Ok(());
        }
        let Some(oldest) = stay.iter().min() else { return Ok(()) };
        let ids = self.backup_core(|a| core::unneeded(&a.db, oldest))?;
        if !ids.is_empty() {
            self.backup_core(|a| core::forget(&a.db, &ids))?;
            bucket.delete_multiple(ids.iter().map(|id| format!("files/{id}")).collect()).await.map_err(text)?;
        }
        Ok(())
    }

    /// Some pieces of the `.basewright` file of a backup. The core has allowed
    /// it: `allowed` is its answer.
    pub async fn send_backup(&self, allowed: &CoreResponse, query: &str) -> Result<Response> {
        let facts: Value = serde_json::from_slice(&allowed.body)?;
        let from = query.split('&').find_map(|kv| kv.strip_prefix("from=")?.parse().ok()).unwrap_or(0);
        let made = async {
            let bucket = self.backups().ok_or("no bucket is bound as BACKUPS")?;
            pieces_of(&bucket, facts["name"].as_str().unwrap_or_default()).await.map(|p| (bucket, p))
        };
        let (bucket, pieces) = match made.await {
            Ok(made) => made,
            Err(e) => {
                console_error!("basewright: cannot read the backup: {}", e);
                return crate::json_error(500, "backup_unreadable", "This backup can't be read right now. Try again in a moment.");
            }
        };
        let size: u64 = pieces.iter().map(|p| 512 + p.size.div_ceil(512) * 512).sum::<u64>() + 1024;
        let (count, last) = (pieces.len(), from + PIECES >= pieces.len());
        let body = stream::iter(pieces.into_iter().skip(from).take(PIECES)).then(move |p| {
            let bucket = bucket.clone();
            async move { p.open(&bucket).await }
        }).try_flatten();
        let end = stream::iter(last.then(|| Ok(vec![0; 1024])));
        let mut answer = Response::from_stream(body.chain(end))?;
        let h = answer.headers_mut();
        for (k, v) in &allowed.headers {
            h.append(k, v)?;
        }
        h.set("Content-Type", "application/octet-stream")?;
        h.set("Content-Disposition", &format!("attachment; filename=\"{}\"", facts["file"].as_str().unwrap_or("app.basewright")))?;
        h.set(SIZE, &size.to_string())?;
        if !last {
            h.set(NEXT, &(from + PIECES).min(count).to_string())?;
        }
        Ok(answer)
    }
}

/// One member of the file, and the object that holds its bytes.
struct Piece {
    name: String,
    key: String,
    size: u64,
}

impl Piece {
    async fn open(self, bucket: &Bucket) -> Result<impl futures_util::Stream<Item = Result<Vec<u8>>>> {
        let lost = |why: &str| {
            console_error!("basewright: the backup's {} {}", self.key, why);
            Error::RustError(format!("{} {why}", self.key))
        };
        let object = bucket.get(&self.key).execute().await?.ok_or_else(|| lost("is missing"))?;
        // a file cut short here would only be noticed when someone needs it
        if object.size() != self.size {
            return Err(lost("has another size"));
        }
        let bytes = object.body().ok_or_else(|| lost("came without its bytes"))?.stream()?;
        let header = tar_header(&self.name, self.size).map_err(|e| lost(&e))?.to_vec();
        let padding = vec![0; (self.size.div_ceil(512) * 512 - self.size) as usize];
        Ok(stream::iter([Ok(header)]).chain(bytes).chain(stream::iter([Ok(padding)])))
    }
}

async fn pieces_of(bucket: &Bucket, name: &str) -> std::result::Result<Vec<Piece>, String> {
    let read = |key: String| async move { bytes_of(bucket, &key).await?.ok_or(format!("{key} is missing")) };
    let manifest_key = format!("manifests/{name}.json");
    let manifest = read(manifest_key.clone()).await?;
    let m: Value = serde_json::from_slice(&manifest).map_err(text)?;
    let size = |v: &Value| v.as_u64().ok_or("the manifest has no sizes".to_string());
    let mut out = vec![Piece { name: "contract.yaml".into(), key: format!("backups/{name}/contract.yaml"), size: size(&m["contract_size"])? }];
    let mut files = vec![];
    for (n, p) in m["parts"].as_array().into_iter().flatten().enumerate() {
        let part = format!("parts/{n:06}.jsonl");
        let key = format!("backups/{name}/{part}");
        if p["table"] == FILES {
            let lines = String::from_utf8(read(key.clone()).await?).map_err(text)?;
            for line in lines.lines().skip(1) {
                let row: Value = serde_json::from_str(line).map_err(text)?;
                let member = format!("files/{}", row[0].as_str().unwrap_or_default());
                files.push(Piece { key: member.clone(), name: member, size: size(&row[2])? });
            }
        }
        out.push(Piece { name: part, key, size: size(&p["size"])? });
    }
    // two files of the same name would be the same bytes twice
    let mut seen = HashSet::new();
    out.extend(files.into_iter().filter(|p| seen.insert(p.key.clone())));
    // last, so that a file that broke off is not taken for a whole one
    out.push(Piece { name: "manifest.json".into(), key: manifest_key, size: manifest.len() as u64 });
    Ok(out)
}

/// Does the query ask for later pieces? Only `whole_download` may: such a request is not in the audit log.
pub fn asks_for_pieces(url: &Url) -> bool {
    url.query_pairs().any(|(k, _)| k == FROM)
}

/// Puts a download together from as many requests to the Durable Object as it
/// takes: each may only read so many objects.
pub async fn whole_download(env: Env, again: Request, mut first: Response) -> Result<Response> {
    let next = |r: &Response| r.headers().get(NEXT).ok().flatten();
    let size = first.headers().get(SIZE)?.and_then(|s| s.parse::<u64>().ok());
    let headers = Headers::new();
    for (k, v) in first.headers().entries().filter(|(k, _)| !k.eq_ignore_ascii_case(NEXT) && !k.eq_ignore_ascii_case(SIZE)) {
        headers.append(&k, &v)?;
    }
    let Some(size) = size else { return Ok(first) };
    let (follow, body) = (next(&first), first.stream()?);
    let rest = stream::try_unfold(follow, move |at| {
        let (env, again) = (env.clone(), again.clone());
        async move {
            let Some(at) = at else { return Ok::<_, Error>(None) };
            let again = again?;
            let mut url = again.url()?;
            url.query_pairs_mut().append_pair(FROM, &at);
            let mut init = RequestInit::new();
            init.with_headers(again.headers().clone());
            let mut answer = crate::ask_workspace(&env, Request::new_with_init(url.as_str(), &init)?).await?;
            if answer.status_code() != 200 {
                return Err(Error::RustError(format!("the backup's pieces from {at} on: status {}", answer.status_code())));
            }
            Ok(Some((answer.stream()?, next(&answer))))
        }
    }).try_flatten();
    // the runtime sends a Content-Length only for a stream of its own kind, and ends the connection when it comes up short
    let fixed: worker_sys::FixedLengthStream = FixedLengthStream::wrap(body.chain(rest), size).into();
    Ok(Response::from_body(ResponseBody::Stream(fixed.readable()))?.with_headers(headers))
}
