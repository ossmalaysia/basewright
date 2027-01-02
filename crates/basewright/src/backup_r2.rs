//! Cloudflare's user-token setup API, and R2 over the Cloudflare REST API for
//! a signed-in owner. Only selected public fields leave here.
use crate::backup::{error, hex, matches_app, private_file, random, remap, Provider, Result};
use crate::backup_s3::{encode, response_text, upload_timeout, Credentials, Http, Limit, Response, DOWNLOAD, S3, REQUEST_TIMEOUT};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, BTreeSet}, fs::File, io::Read, path::Path};

pub fn token_url() -> String {
    let permissions = r#"[{"key":"workers_r2","type":"edit"},{"key":"account_settings","type":"read"}]"#;
    format!("https://dash.cloudflare.com/profile/api-tokens?permissionGroupKeys={}&accountId=%2A&zoneId=all&name=Basewright%20backups", encode(permissions))
}
pub fn credentials(id: &str, token: &str) -> Credentials {
    Credentials { access: id.into(), secret: hex(&Sha256::digest(token.as_bytes())) }
}
fn account(id: &str) -> Result<()> {
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(error("invalid Cloudflare account id")); }
    Ok(())
}
pub struct Cloudflare { base: String, token: String, http: Http }
impl Cloudflare {
    pub fn new(token: String) -> Self {
        Self { base: "https://api.cloudflare.com/client/v4".into(), token, http: Http::new() }
    }
    #[cfg(test)]
    pub fn stub(base: String, token: String, http: Http) -> Self { Self { base, token, http } }
    /// For a signed-in owner: an OAuth access token works where a user token does,
    /// except the user-token verify endpoint.
    pub fn signed_in(access: String) -> Self { Self::new(access) }
    fn request(&self, method: &str, path: &str, body: Option<Value>, step: &'static str) -> Result<Value> {
        if self.token.is_empty() || !self.token.bytes().all(|b| b.is_ascii_graphic()) { return Err(error("invalid Cloudflare token")); }
        let body = body.map(|v| v.to_string()).unwrap_or_default();
        let failed = "Cloudflare request failed; check token permissions";
        let response = self.http.send(method, &format!("{}{path}", self.base),
            &[("Authorization", &format!("Bearer {}", self.token)), ("Content-Type", "application/json")], body.as_bytes(), step, REQUEST_TIMEOUT)
            .map_err(|err| remap(err, failed))?;
        let status = response.status();
        if !(200..300).contains(&status) {
            return Err(rejected(response, if status >= 400 { failed } else { "Cloudflare request failed" }));
        }
        cloudflare_json(response, failed)
    }
    pub fn verify(&self) -> Result<String> {
        let value = self.request("GET", "/user/tokens/verify", None, "verify token")?;
        let result = &value["result"];
        if result["status"] != "active" { return Err(error("Cloudflare token is not active")); }
        let id = result["id"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| error("invalid Cloudflare token response"))?;
        Ok(id.into())
    }
    pub fn accounts(&self) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for page in 1.. {
            let value = self.request("GET", &format!("/accounts?per_page=50&page={page}"), None, "list accounts")?;
            let items = value["result"].as_array().ok_or_else(|| error("invalid Cloudflare accounts response"))?;
            for item in items {
                let id = field(item, "id")?;
                if !seen.insert(id.clone()) { return Err(error("invalid Cloudflare accounts pagination")); }
                out.push((id, field(item, "name")?));
            }
            if items.len() < 50 { break; }
        }
        Ok(out)
    }
    pub fn buckets(&self, id: &str) -> Result<Vec<String>> {
        account(id)?;
        let mut out = Vec::new();
        let mut cursor = String::new();
        let mut seen = BTreeSet::new();
        loop {
            let path = format!("/accounts/{id}/r2/buckets?per_page=1000{}", if cursor.is_empty() { String::new() } else { format!("&cursor={}", encode(&cursor)) });
            let value = self.request("GET", &path, None, "list buckets")?;
            for item in value["result"]["buckets"].as_array().ok_or_else(|| error("invalid Cloudflare buckets response"))? {
                out.push(field(item, "name")?);
            }
            cursor = value["result_info"]["cursor"].as_str().unwrap_or("").into();
            if cursor.is_empty() { break; }
            if !seen.insert(cursor.clone()) { return Err(error("invalid Cloudflare buckets pagination")); }
        }
        Ok(out)
    }
    pub fn create_bucket(&self, id: &str, name: &str) -> Result<()> {
        account(id)?;
        if !(3..=63).contains(&name.len()) || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || name.starts_with('-') || name.ends_with('-') { return Err(error("invalid R2 bucket name")); }
        let value = self.request("POST", &format!("/accounts/{id}/r2/buckets"), Some(json!({"name": name})), "create bucket")?;
        if value["result"]["name"] != name { return Err(error("invalid Cloudflare create bucket response")); }
        Ok(())
    }
    pub fn provider(&self, id: &str, bucket: String) -> Result<S3> {
        account(id)?;
        let token_id = self.verify()?;
        S3::new(format!("https://{id}.r2.cloudflarestorage.com"), "auto".into(), bucket, credentials(&token_id, &self.token), true)
    }
}
fn field(value: &Value, name: &str) -> Result<String> {
    value[name].as_str().map(String::from).ok_or_else(|| error("invalid Cloudflare response"))
}
fn cloudflare_errors(value: &Value) -> String {
    value["errors"].as_array().into_iter().flatten().take(8).map(|err| {
        let code = match &err["code"] { Value::Number(n) => n.to_string(), Value::String(s) => s.clone(), _ => String::new() };
        format!("{code} {}", err["message"].as_str().unwrap_or(""))
    }).collect::<Vec<_>>().join(" | ")
}
fn rejected(response: Response, message: &'static str) -> std::io::Error {
    response.reject(message, |text| serde_json::from_str(text).map_or_else(|_| String::new(), |value| cloudflare_errors(&value)))
}
fn cloudflare_json(response: Response, failed: &'static str) -> Result<Value> {
    let (info, text) = response.text()?;
    let value: Value = serde_json::from_str(&text).map_err(|_| info.rejected("invalid Cloudflare response", "invalid JSON"))?;
    if value["success"] != true { return Err(info.rejected(failed, &cloudflare_errors(&value))); }
    Ok(value)
}

const REST_PART_SIZE: u64 = 100 * 1000 * 1000;
struct Parts { count: u64, size: u64 }
impl Parts {
    fn parse(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text).ok()?;
        let (count, size, part_size) = (value["parts"].as_u64()?, value["size"].as_u64()?, value["part_size"].as_u64()?);
        (count > 0 && part_size > 0 && size.div_ceil(part_size) == count).then_some(Self { count, size })
    }
}
fn part_key(name: &str, part: u64) -> String { format!("{name}.part-{part:04}") }
fn part_base(key: &str) -> Option<&str> {
    let (name, part) = key.rsplit_once(".part-")?;
    let number = part.parse::<u64>().ok()?;
    (number > 0 && part == format!("{number:04}")).then_some(name)
}
/// Supplies a current access token, renewing (and saving) it when needed.
pub type Token = Box<dyn Fn() -> Result<String> + Send + Sync>;
/// R2 through `api.cloudflare.com` with a sign-in's access token: the S3 API
/// only accepts keys derived from an API token, which a sign-in does not have.
pub struct Rest { base: String, account: String, bucket: String, token: Token, http: Http, part_size: u64 }
impl Rest {
    pub fn new(account: String, bucket: String, token: Token) -> Result<Self> {
        Self::with(String::from("https://api.cloudflare.com/client/v4"), account, bucket, token, Http::new())
    }
    pub fn with(base: String, account: String, bucket: String, token: Token, http: Http) -> Result<Self> {
        self::account(&account)?;
        if !(3..=63).contains(&bucket.len()) || !bucket.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return Err(error("invalid R2 bucket name"));
        }
        Ok(Self { base, account, bucket, token, http, part_size: REST_PART_SIZE })
    }
    #[cfg(test)]
    pub fn with_part_size(mut self, size: u64) -> Self {
        assert!((1..=REST_PART_SIZE).contains(&size));
        self.part_size = size;
        self
    }
    fn url(&self, key: Option<&str>) -> String {
        let objects = format!("{}/accounts/{}/r2/buckets/{}/objects", self.base, self.account, self.bucket);
        match key { Some(k) => format!("{objects}/{}", encode(k)), None => objects }
    }
    fn request(&self, method: &str, url: &str, content_type: Option<&str>, body: &[u8], step: &'static str, limit: impl Into<Limit>) -> Result<Response> {
        let token = (self.token)()?;
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) { return Err(error("sign in to Cloudflare again")); }
        let auth = format!("Bearer {token}");
        let mut headers = vec![("Authorization", auth.as_str())];
        if let Some(t) = content_type { headers.push(("Content-Type", t)); }
        self.http.send(method, url, &headers, body, step, limit).map_err(|err| remap(err, "Cloudflare request failed"))
    }
    fn send(&self, method: &str, url: &str, content_type: Option<&str>, body: &[u8], step: &'static str, limit: impl Into<Limit>) -> Result<Response> {
        let response = self.request(method, url, content_type, body, step, limit)?;
        if !(200..300).contains(&response.status()) { return Err(rejected(response, "Cloudflare request failed")); }
        Ok(response)
    }
    fn object(&self, method: &str, name: &str, step: &'static str) -> Result<Option<Response>> {
        let limit = if method == "GET" { DOWNLOAD } else { REQUEST_TIMEOUT.into() };
        let response = self.request(method, &self.url(Some(name)), None, &[], step, limit)?;
        match response.status() {
            200..=299 => Ok(Some(response)),
            404 => Ok(None),
            _ => Err(rejected(response, "Cloudflare request failed")),
        }
    }
    fn upload(&self, name: &str, bytes: &[u8], step: &'static str) -> Result<()> {
        let response = self.send("PUT", &self.url(Some(name)), Some("application/octet-stream"), bytes, step, upload_timeout(bytes.len() as u64))?;
        let value = cloudflare_json(response, "Cloudflare request failed")?;
        if value["result"]["key"].as_str().is_some_and(|k| k != name) { return Err(error("invalid Cloudflare upload response")); }
        Ok(())
    }
    fn remove(&self, name: &str) -> Result<()> {
        if let Some(response) = self.object("DELETE", name, "delete")? { cloudflare_json(response, "Cloudflare request failed")?; }
        Ok(())
    }
    fn marker(&self, key: &str) -> Result<Option<Parts>> {
        let Some(response) = self.object("GET", key, "read parts marker")? else { return Ok(None); };
        Ok(Parts::parse(&response_text(response)?))
    }
    fn objects(&self, prefix: &str) -> Result<BTreeMap<String, u64>> {
        let mut out = BTreeMap::new();
        let mut cursor = String::new();
        let mut seen = BTreeSet::new();
        let mut base = format!("{}?per_page=1000", self.url(None));
        if !prefix.is_empty() { base.push_str(&format!("&prefix={}", encode(prefix))); }
        loop {
            let mut url = base.clone();
            if !cursor.is_empty() { url.push_str(&format!("&cursor={}", encode(&cursor))); }
            let value = cloudflare_json(self.send("GET", &url, None, &[], "list", REQUEST_TIMEOUT)?, "Cloudflare request failed")?;
            for item in value["result"].as_array().ok_or_else(|| error("invalid Cloudflare objects response"))? {
                out.insert(field(item, "key")?, item["size"].as_u64().ok_or_else(|| error("invalid Cloudflare objects response"))?);
            }
            if value["result_info"]["is_truncated"] != true { break; }
            cursor = value["result_info"]["cursor"].as_str().unwrap_or("").into();
            if cursor.is_empty() || !seen.insert(cursor.clone()) { return Err(error("invalid Cloudflare objects pagination")); }
        }
        Ok(out)
    }
    fn put_parts(&self, name: &str, mut file: File, size: u64) -> Result<()> {
        let part_size = self.part_size;
        let parts = size.div_ceil(part_size);
        let marker = json!({"parts":parts,"size":size,"part_size":part_size}).to_string();
        let marker_key = format!("{name}.parts");
        let mut uploaded = 0;
        let mut result = (|| {
            let mut bytes = vec![0; part_size as usize];
            let mut remaining = size;
            for part in 1..=parts {
                let len = remaining.min(part_size) as usize;
                file.read_exact(&mut bytes[..len]).map_err(|_| error("cannot read backup for upload"))?;
                self.upload(&part_key(name, part), &bytes[..len], "upload part")?;
                uploaded = part;
                remaining -= len as u64;
            }
            if file.read(&mut [0]).map_err(|_| error("cannot read backup for upload"))? != 0 { return Err(error("backup changed during upload")); }
            Ok(())
        })();
        if result.is_ok() {
            result = self.upload(&marker_key, marker.as_bytes(), "upload parts marker");
            // A failed response may follow a successful write. Keep the parts if the marker cannot be removed.
            if result.is_err() && self.remove(&marker_key).is_err() { return result; }
        }
        if result.is_err() {
            for part in 1..=uploaded { let _ = self.remove(&part_key(name, part)); }
        }
        result
    }
}
impl Provider for Rest {
    fn put(&self, name: &str, source: &Path) -> Result<()> {
        let mut file = File::open(source).map_err(|_| error("cannot read backup for upload"))?;
        let size = file.metadata().map_err(|_| error("cannot read backup size"))?.len();
        let app = crate::backup::strip_prefix(name)
            .and_then(|suffix| suffix.rsplitn(3, '-').nth(2))
            .filter(|app| !app.is_empty() && matches_app(name, app));
        let objects = if let Some(app) = app {
            let prefix = name.rsplitn(3, '-').nth(2).unwrap();
            let prefix = format!("{prefix}-");
            let objects = self.objects(&prefix)?;
            for key in objects.keys() {
                if let Some(base) = part_base(key) {
                    if base < name && matches_app(base, app) && !objects.contains_key(&format!("{base}.parts")) {
                        let _ = self.remove(key);
                    }
                }
            }
            objects
        } else {
            self.objects(name)?
        };
        if objects.contains_key(&format!("{name}.parts")) || (size > self.part_size && objects.contains_key(name)) {
            return Err(error("backup already exists"));
        }
        if size > self.part_size { return self.put_parts(name, file, size); }
        let mut bytes = Vec::new();
        Read::by_ref(&mut file).take(self.part_size + 1).read_to_end(&mut bytes).map_err(|_| error("cannot read backup for upload"))?;
        if bytes.len() as u64 != size { return Err(error("backup changed during upload")); }
        self.upload(name, &bytes, "upload")
    }
    fn list(&self) -> Result<Vec<(String, u64)>> {
        let objects = self.objects("")?;
        let mut out = Vec::new();
        for (key, size) in &objects {
            if let Some(name) = key.strip_suffix(".parts") {
                if objects.contains_key(name) { continue; }
                let Some(m) = self.marker(key)? else { continue; };
                let total = (1..=m.count).try_fold(0u64, |sum, part| sum.checked_add(*objects.get(&part_key(name, part))?));
                if total == Some(m.size) { out.push((name.into(), m.size)); }
            } else if part_base(key).is_none() {
                out.push((key.clone(), *size));
            }
        }
        out.sort();
        Ok(out)
    }
    fn get(&self, name: &str, dest: &Path) -> Result<()> {
        let response = self.object("GET", name, "read")?;
        let mut file = private_file(dest).map_err(|_| error("cannot create backup download"))?;
        let result = (|| {
            if let Some(response) = response { return response.download(&mut file); }
            let m = self.marker(&format!("{name}.parts"))?.ok_or_else(|| error("backup parts marker is missing or invalid"))?;
            for part in 1..=m.count {
                self.send("GET", &self.url(Some(&part_key(name, part))), None, &[], "read part", DOWNLOAD)?.download(&mut file)?;
            }
            if file.metadata()?.len() != m.size { return Err(error("backup parts size does not match marker")); }
            Ok(())
        })();
        drop(file);
        if result.is_err() { let _ = std::fs::remove_file(dest); }
        result
    }
    fn delete(&self, name: &str) -> Result<()> {
        let objects = self.objects(name)?;
        if objects.contains_key(name) { return self.remove(name); }
        let marker = format!("{name}.parts");
        if objects.contains_key(&marker) {
            for key in objects.keys().filter(|key| part_base(key) == Some(name)) { self.remove(key)?; }
            self.remove(&marker)?;
        }
        Ok(())
    }
    fn check(&self) -> Result<()> {
        let name = format!(".basewright-check-{}", hex(&random::<16>()?));
        self.upload(&name, b"Basewright backup check", "check upload").map_err(|err| remap(err, "cannot write to backup bucket"))?;
        let read = self.send("GET", &self.url(Some(&name)), None, &[], "check read", REQUEST_TIMEOUT).and_then(response_text);
        let delete = self.send("DELETE", &self.url(Some(&name)), None, &[], "delete", REQUEST_TIMEOUT)
            .and_then(|response| cloudflare_json(response, "Cloudflare request failed"));
        if read.map_err(|err| remap(err, "cannot read from backup bucket"))? != "Basewright backup check" {
            return Err(error("cannot read from backup bucket"));
        }
        delete.map(|_| ()).map_err(|err| remap(err, "cannot delete from backup bucket"))
    }
}
